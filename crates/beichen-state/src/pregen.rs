//! Pure `/pregen` data types (`Shape`, `Selection`, `Walk`, `Lane`, `Task`,
//! `SavedTask`, `PregenTasks`) and properties persistence.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use mc_data::math::ChunkPos;

use crate::level::LevelId;

/// Occupied request-window allowance per selected generator thread, capped
/// by the shared pool width ([`worker_window`]). Multi-lane occupied tasks
/// split `window` evenly across lanes (`occupied_lane_cap`) so workers stay
/// pipelined without starving on per-tick round trips; fast mode uses
/// [`FAST_IN_FLIGHT`] and the pool's guard-band pregeneration dispatch instead.
pub const IN_FLIGHT_PER_THREAD: usize = 32;

/// Empty-server request window per world. Every lane stays in the window, so the pool always has a chunk
/// outside the guard band of the others to claim. A chunk holds its slot until its 3×3 has settled (decorated by
/// its neighbours), so the window must be well above the generator threads' frontier: at 100 the live walk of
/// 2026-11-23 had about 51 requests queued and four threads 72-77 % busy.
pub const FAST_IN_FLIGHT: usize = 256;

/// `unviewed_ticks` given to a released chunk. `World::tick` evicts a chunk whose count passes 200 and that no
/// view, ticket or pin holds, so the next sweep unloads it.
pub const RELEASED_UNVIEWED_TICKS: u32 = 200;

/// Whether `/pregen` may lift request/install/replay limits right now.
///
/// Always false when `fast_when_empty` is disabled or any client is still in
/// login/spawn preparation (`pending_spawns`, `pending_spawn_conns`, or an
/// authenticated connection that has not finished joining yet). Otherwise runs
/// at full speed while `online_players <= fast_max_players` (default `1`, so
/// a lone player on the server does not throttle pregeneration).
pub fn fast_mode_allowed(
    fast_when_empty: bool,
    fast_max_players: u32,
    online_players: usize,
    pending_spawns: usize,
    pending_spawn_conns: usize,
    authed_conns: usize,
) -> bool {
    if !fast_when_empty || pending_spawns > 0 || pending_spawn_conns > 0 {
        return false;
    }
    if authed_conns > online_players {
        return false;
    }
    online_players <= fast_max_players as usize
}

#[cfg(test)]
mod fast_mode_tests {
    use super::fast_mode_allowed;

    #[test]
    fn allows_lone_player_by_default_and_guards_joins_and_config_gap() {
        assert!(fast_mode_allowed(true, 1, 0, 0, 0, 0));
        assert!(fast_mode_allowed(true, 1, 1, 0, 0, 1));
        assert!(fast_mode_allowed(true, 1, 1, 0, 0, 0));
        assert!(!fast_mode_allowed(true, 1, 2, 0, 0, 2));
        assert!(!fast_mode_allowed(true, 1, 0, 0, 0, 1));
        assert!(!fast_mode_allowed(true, 1, 1, 0, 0, 2));
        assert!(!fast_mode_allowed(true, 1, 1, 1, 0, 1));
        assert!(!fast_mode_allowed(true, 1, 1, 0, 1, 1));
        assert!(!fast_mode_allowed(true, 0, 1, 0, 0, 1));
        assert!(fast_mode_allowed(true, 0, 0, 0, 0, 0));
        assert!(!fast_mode_allowed(false, 1, 0, 0, 0, 0));
    }
}

/// Time without a completed chunk, with requests in flight, after which [`advance`] logs the stuck requests once
/// ([`stall_report`]). A healthy walk completes a chunk every few milliseconds, so this fires only on a stall.
pub const STALL_REPORT_AFTER: Duration = Duration::from_secs(10);

/// Chunks per region edge: a region file holds 32×32 chunks.
pub const REGION_CHUNKS: i32 = 32;
/// Cells in one region (`REGION_CHUNKS²`).
pub const REGION_CELLS: usize = 1024;

/// The saved walk order: region by region, row by row (see [`Walk`]). Other
/// patterns (`concentric`, `top_down`, …) walk in other orders, so a file that names one is not resumed here.
pub const WALK_PATTERN: &str = "region";

/// Largest radius a task covers, in blocks (30000 blocks is 1875 chunks a side in the square). It keeps the one-time
/// chunk count of a walk bounded and the chunk coordinates far inside `i32`.
pub const MAX_RADIUS: i32 = 30_000;
/// Largest centre coordinate, in blocks: the world border's own limit (`Input.isPastWorldLimit`).
pub const MAX_CENTER: f64 = 29_999_984.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Square,
    Circle,
}

impl Shape {
    pub fn parse(word: &str) -> Option<Shape> {
        match word {
            "square" => Some(Shape::Square),
            "circle" => Some(Shape::Circle),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Shape::Square => "square",
            Shape::Circle => "circle",
        }
    }
}

/// The server-wide selection, changed by `world`, `shape`, `center` and
/// `radius`, and overwritten by the arguments of `start`. `radius` is in blocks; 0 is unset.
#[derive(Clone, Copy, Debug)]
pub struct Selection {
    pub level: LevelId,
    pub shape: Shape,
    pub center_x: f64,
    pub center_z: f64,
    pub radius: i32,
}

impl Default for Selection {
    fn default() -> Self {
        Self { level: LevelId::OVERWORLD, shape: Shape::Square, center_x: 0.0, center_z: 0.0, radius: 0 }
    }
}

/// The chunks of a selection in pregeneration order: region by region (32×32 chunks, region `x` outer and `z`
/// inner), row by row inside a region, so the generator works one region at a time. A slot is one cell of
/// the region grid; [`Walk::at`] answers `None` for a cell outside the shape.
pub struct Walk {
    pub shape: Shape,
    pub center_x: f64,
    pub center_z: f64,
    pub radius: f64,
    pub min_cx: i32,
    pub max_cx: i32,
    pub min_cz: i32,
    pub max_cz: i32,
    pub region_x0: i32,
    pub region_z0: i32,
    pub regions_z: usize,
    pub slots: usize,
    /// Cursor used by the single-lane [`Walk::advance`], which the walk-order
    /// tests exercise; production code walks [`Lane`] ranges over `at`.
    #[allow(dead_code)]
    pub next: usize,
}

impl Walk {
    pub fn new(sel: Selection) -> Walk {
        let radius = f64::from(sel.radius);
        let min_cx = ((sel.center_x - radius) / 16.0).floor() as i32;
        let max_cx = ((sel.center_x + radius) / 16.0).floor() as i32;
        let min_cz = ((sel.center_z - radius) / 16.0).floor() as i32;
        let max_cz = ((sel.center_z + radius) / 16.0).floor() as i32;
        let region_x0 = min_cx.div_euclid(REGION_CHUNKS);
        let region_z0 = min_cz.div_euclid(REGION_CHUNKS);
        let regions_x = (max_cx.div_euclid(REGION_CHUNKS) - region_x0 + 1) as usize;
        let regions_z = (max_cz.div_euclid(REGION_CHUNKS) - region_z0 + 1) as usize;
        Walk {
            shape: sel.shape,
            center_x: sel.center_x,
            center_z: sel.center_z,
            radius,
            min_cx,
            max_cx,
            min_cz,
            max_cz,
            region_x0,
            region_z0,
            regions_z,
            slots: regions_x * regions_z * REGION_CELLS,
            next: 0,
        }
    }

    /// Whether the chunk `(cx, cz)` belongs to the shape. pregeneration shapes are block shapes; a chunk belongs when
    /// its 16×16 footprint meets the shape, so the area covers the whole radius.
    pub fn contains(&self, cx: i32, cz: i32) -> bool {
        if cx < self.min_cx || cx > self.max_cx || cz < self.min_cz || cz > self.max_cz {
            return false;
        }
        let x0 = f64::from(cx * 16);
        let z0 = f64::from(cz * 16);
        let x1 = x0 + 15.0;
        let z1 = z0 + 15.0;
        match self.shape {
            Shape::Square => {
                x1 >= self.center_x - self.radius
                    && x0 <= self.center_x + self.radius
                    && z1 >= self.center_z - self.radius
                    && z0 <= self.center_z + self.radius
            }
            Shape::Circle => {
                // The footprint point nearest the centre decides.
                let dx = self.center_x.clamp(x0, x1) - self.center_x;
                let dz = self.center_z.clamp(z0, z1) - self.center_z;
                dx * dx + dz * dz <= self.radius * self.radius
            }
        }
    }

    /// The chunk of grid cell `slot`, when it belongs to the shape.
    pub fn at(&self, slot: usize) -> Option<ChunkPos> {
        let region = slot / REGION_CELLS;
        let cell = slot % REGION_CELLS;
        let rx = self.region_x0 + (region / self.regions_z) as i32;
        let rz = self.region_z0 + (region % self.regions_z) as i32;
        let cx = rx * REGION_CHUNKS + (cell / REGION_CHUNKS as usize) as i32;
        let cz = rz * REGION_CHUNKS + (cell % REGION_CHUNKS as usize) as i32;
        self.contains(cx, cz).then(|| ChunkPos::new(cx, cz))
    }

    /// Number of chunks in the shape.
    pub fn total(&self) -> u64 {
        (0..self.slots).filter(|&slot| self.at(slot).is_some()).count() as u64
    }

    /// The grid cell of the walk's `n`-th chunk (0-based), or `slots` when the walk has no chunk after the
    /// first `n`: the inverse of [`Walk::ordinal_at`] on a chunk boundary. The saved `chunks` key is a chunk
    /// count (the earlier builds and the pre-lanes walk wrote the same), so a resume turns that count back
    /// into the first cell to walk; the cells before it are the finished chunks.
    pub fn slot_at_ordinal(&self, n: u64) -> usize {
        let mut seen = 0;
        for slot in 0..self.slots {
            if self.at(slot).is_some() {
                if seen == n {
                    return slot;
                }
                seen += 1;
            }
        }
        self.slots
    }

    /// The number of the walk's chunks in the cells before `slot`: a task's lane cursors live in cell space,
    /// and its saved `chunks` key is this count, so a saved file and a resumed walk agree on where the task
    /// stands.
    pub fn ordinal_at(&self, slot: usize) -> u64 {
        (0..slot.min(self.slots)).filter(|&s| self.at(s).is_some()).count() as u64
    }

    /// Number of valid walk chunks inside the half-open slot interval `[start, end)`.
    pub fn count_in_range(&self, start: usize, end: usize) -> u64 {
        let lo = start.min(self.slots);
        let hi = end.min(self.slots);
        if lo >= hi {
            return 0;
        }
        (lo..hi).filter(|&s| self.at(s).is_some()).count() as u64
    }

    /// The next chunk in order; `None` once the walk is exhausted. Only the
    /// Walk a whole `Walk` linearly (tests use this; runtime tasks use [`Lane`]s).
    pub fn advance(&mut self) -> Option<ChunkPos> {
        while self.next < self.slots {
            let slot = self.next;
            self.next += 1;
            if let Some(pos) = self.at(slot) {
                return Some(pos);
            }
        }
        None
    }
    /// The grid-cell index of `pos` (inverse of [`Walk::at`] for a cell that
    /// belongs to the covered region grid).
    pub fn slot_of(&self, pos: ChunkPos) -> usize {
        let rx = pos.x.div_euclid(REGION_CHUNKS) - self.region_x0;
        let rz = pos.z.div_euclid(REGION_CHUNKS) - self.region_z0;
        let cell_x = pos.x.rem_euclid(REGION_CHUNKS) as usize;
        let cell_z = pos.z.rem_euclid(REGION_CHUNKS) as usize;
        (rx as usize * self.regions_z + rz as usize) * REGION_CELLS + cell_x * REGION_CHUNKS as usize + cell_z
    }
}

/// A contiguous share of a task's walk, one per generator thread. Each lane is issued in walk order
/// (adjacent chunks, like the old sequential walk), and the lanes cover disjoint regions, so the pool's
/// threads build separate staircases instead of tail-following one another (measured: 3 of 4 threads
/// parked in `ensure_inner`'s condvar during a 4-thread `/pregen` with a single walk). With one thread
/// there is exactly one lane, which is the old sequential walk. Lane count must equal the thread count:
/// an earlier version cut the walk into up to 32 lanes (window-derived) and issued them round-robin, so a
/// single generator saw every consecutive issue non-adjacent (4095 of 4095 steps; 127 for the sequential
/// walk) and ran 8x slower (0.43 vs ~3.7 cps, 2026-11-16).
pub struct Lane {
    /// First cell of this lane (for ownership of outstanding requests).
    pub start: usize,
    /// First cell not yet issued.
    pub next: usize,
    /// One past the last cell of the lane.
    pub end: usize,
}


/// One pregeneration task: a [`Walk`] over one world plus its window of requests in flight.
#[doc(hidden)]
pub struct Task {
    pub level: LevelId,
    pub world_name: String,
    /// The selection the walk was built from; the saved task records it.
    pub sel: Selection,
    pub walk: Walk,
    pub total: u64,
    /// Chunks stored or released so far.
    pub processed: u64,
    /// Requested and not yet stored or released.
    pub in_flight: Vec<ChunkPos>,
    /// Requests lost before their chunk was stored or resident (evicted in flight); asked again first.
    pub retry: Vec<ChunkPos>,
    /// Occupied-mode maximum of `in_flight`.
    pub window: usize,
    pub paused: bool,
    /// The walk has no chunk left to request.
    pub exhausted: bool,
    /// The walk's remaining cells, split into contiguous shares so the
    /// in-flight window spans disjoint generation frontiers (see [`Lane`]).
    pub lanes: Vec<Lane>,
    /// Round-robin cursor over `lanes` for the next issue.
    pub lane_idx: usize,
    /// Unpaused time: the basis of the rate, ETA and total time.
    pub active: Duration,
    pub last_tick: Instant,
    /// The player who ran `/pregen start` (Chunky's `GenerationTask.owner`,
    /// `GenerationTask`): the interval progress line is
    /// echoed to them while they are online. `None` for console/RCON starts.
    pub owner: Option<String>,
    pub last_report: Instant,
    pub current: ChunkPos,
    /// `processed` and when it last changed: [`advance`] dumps the stuck requests once after
    /// [`STALL_REPORT_AFTER`] without progress while requests are in flight.
    pub progress_at: (u64, Instant),
    pub stall_reported: bool,
}

impl Task {
    /// A task over `sel` with an occupied `window`. `done` of its walk's chunks are already finished
    /// (the `chunks` key [`SavedTask`] records): the walk continues at the cell of the first chunk after
    /// them, and those cells are split into lanes, so a resumed task never skips a chunk. `active` is the
    /// time it has run.
    pub fn new(sel: Selection, world_name: String, window: usize, threads: usize, done: u64, active: Duration) -> Task {
        let walk = Walk::new(sel);
        let total = walk.total().max(1);
        let base = walk.slot_at_ordinal(done);
        let remaining = walk.slots - base;
        // One lane per generator thread (see [`Lane`]); a lane never gets fewer than one cell.
        let lane_count = threads.clamp(1, remaining.max(1));
        let mut lanes = Vec::with_capacity(lane_count);
        for i in 0..lane_count {
            let next = base + remaining * i / lane_count;
            let end = base + remaining * (i + 1) / lane_count;
            if next < end {
                lanes.push(Lane { start: next, next, end });
            }
        }
        if lanes.is_empty() {
            lanes.push(Lane { start: base, next: base, end: base });
        }
        let now = Instant::now();
        Task {
            level: sel.level,
            world_name,
            sel,
            walk,
            total,
            processed: done,
            in_flight: Vec::with_capacity(window.max(FAST_IN_FLIGHT)),
            retry: Vec::new(),
            window,
            paused: false,
            exhausted: false,
            lanes,
            lane_idx: 0,
            active,
            last_tick: now,
            owner: None,
            last_report: now,
            current: ChunkPos::new(0, 0),
            progress_at: (done, now),
            stall_reported: false,
        }
    }

    /// Add independent frontiers on entering empty-server mode, up to the
    /// configured generator pool width. Split only unissued cells: requests
    /// already in flight keep their lane.
    pub fn expand_lanes(&mut self, threads: usize) {
        while self.lanes.len() < threads {
            let Some((index, remaining)) = self.lanes.iter().enumerate()
                .map(|(i, lane)| (i, lane.end - lane.next))
                .max_by_key(|&(_, remaining)| remaining)
            else { break };
            if remaining < 2 {
                break;
            }
            let lane = &mut self.lanes[index];
            let split = lane.next + remaining / 2;
            let end = lane.end;
            lane.end = split;
            self.lanes.push(Lane { start: split, next: split, end });
        }
    }

    /// Round-robin over spatially separate lanes. Occupied operation splits
    /// `self.window` evenly across lanes (`occupied_lane_cap`) so multi-lane
    /// tasks keep worker threads pipelined instead of stalling at 1 chunk/lane;
    /// fast operation issues from every lane, and the pool's guard-band dispatch
    /// keeps the frontiers from waiting on one another.
    pub fn next_pos(&mut self, fast: bool) -> Option<ChunkPos> {
        let n = self.lanes.len();
        let cap = self.occupied_lane_cap();
        for _ in 0..n {
            let i = self.lane_idx % n;
            self.lane_idx = (self.lane_idx + 1) % n;
            if !fast && n > 1 && self.lane_in_flight(i) >= cap {
                continue;
            }
            let lane = &mut self.lanes[i];
            while lane.next < lane.end {
                let slot = lane.next;
                lane.next += 1;
                if let Some(pos) = self.walk.at(slot) {
                    return Some(pos);
                }
            }
        }
        None
    }

    /// Maximum outstanding chunks allowed per lane in occupied mode (`fast == false`).
    pub fn occupied_lane_cap(&self) -> usize {
        (self.window / self.lanes.len().max(1)).max(1)
    }

    /// Count of outstanding requests in lane `i`.
    pub fn lane_in_flight(&self, i: usize) -> usize {
        let lane = &self.lanes[i];
        self.in_flight
            .iter()
            .chain(self.retry.iter())
            .filter(|pos| {
                let slot = self.walk.slot_of(**pos);
                slot >= lane.start && slot < lane.end
            })
            .count()
    }

    /// Any outstanding request in lane `i`. After a fast-mode exit the last
    /// issued chunk may finish before an earlier chunk's replay.
    pub fn lane_busy(&self, i: usize) -> bool {
        self.lane_in_flight(i) > 0
    }

    /// Every lane has issued its last cell.
    pub fn walk_done(&self) -> bool {
        self.lanes.iter().all(|l| l.next >= l.end)
    }

    /// The number of the walk's chunks before the earliest unfinished one: the `chunks` key a paused task
    /// records. With lanes the earliest unfinished chunk is the smallest lane cursor, or an in-flight or
    /// retry chunk behind it; its walk ordinal is the count, so a resume starts at exactly that chunk and
    /// neither skips one nor redoes a stored one. A chunk stored out of order sits after the count and is
    /// re-probed on resume — the region file answers without a generation, costing only the load.
    /// Build a resumed task directly from saved per-lane unfinished slot ranges `(next, end)`.
    /// Preserves every lane's exact progress across pauses/restarts instead of rolling back to
    /// `min(lane.next)` (which otherwise halves progress with 2 lanes or drops to 1/N with N lanes).
    pub fn from_saved_lanes(
        sel: Selection,
        world_name: String,
        window: usize,
        threads: usize,
        saved_ranges: &[(usize, usize)],
        active: Duration,
    ) -> Option<Task> {
        let walk = Walk::new(sel);
        let total = walk.total().max(1);
        let mut ranges: Vec<(usize, usize)> = saved_ranges.to_vec();
        for &(next, end) in &ranges {
            if next > end || end > walk.slots {
                return None;
            }
        }
        ranges.sort_unstable_by_key(|&(next, _)| next);
        for pair in ranges.windows(2) {
            if pair[0].1 > pair[1].0 {
                return None;
            }
        }
        let mut lanes: Vec<Lane> = ranges
            .into_iter()
            .filter(|&(next, end)| next < end)
            .map(|(next, end)| Lane { start: next, next, end })
            .collect();
        let remaining: u64 = lanes.iter().map(|l| walk.count_in_range(l.next, l.end)).sum();
        let done = walk.total().saturating_sub(remaining);
        let exhausted = lanes.is_empty();
        if lanes.is_empty() {
            lanes.push(Lane { start: walk.slots, next: walk.slots, end: walk.slots });
        }
        let now = Instant::now();
        let mut task = Task {
            level: sel.level,
            world_name,
            sel,
            walk,
            total,
            processed: done,
            in_flight: Vec::with_capacity(window.max(FAST_IN_FLIGHT)),
            retry: Vec::new(),
            window,
            paused: false,
            exhausted,
            lanes,
            lane_idx: 0,
            active,
            last_tick: now,
            owner: None,
            last_report: now,
            current: ChunkPos::new(0, 0),
            progress_at: (done, now),
            stall_reported: false,
        };
        if !exhausted && threads > task.lanes.len() {
            task.expand_lanes(threads);
        }
        Some(task)
    }

    /// Per-lane unfinished slot intervals `(cursor, end)`, rolling each lane's cursor back behind
    /// any still-in-flight or retry chunk in that lane so a resume neither skips unfinished chunks
    /// nor throws away completed work in other lanes.
    pub fn saved_lanes(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::with_capacity(self.lanes.len());
        for lane in &self.lanes {
            let mut cursor = lane.next.clamp(lane.start, lane.end);
            for pos in self.in_flight.iter().chain(self.retry.iter()) {
                let slot = self.walk.slot_of(*pos);
                if slot >= lane.start && slot < lane.end {
                    cursor = cursor.min(slot);
                }
            }
            if cursor < lane.end {
                out.push((cursor, lane.end));
            }
        }
        out.sort_unstable_by_key(|&(next, _)| next);
        out
    }

    pub fn resume_point(&self) -> u64 {
        let mut earliest = self.lanes.iter().map(|l| l.next).min().unwrap_or(self.walk.slots);
        for pos in self.in_flight.iter().chain(self.retry.iter()) {
            earliest = earliest.min(self.walk.slot_of(*pos));
        }
        self.walk.ordinal_at(earliest)
    }

    /// Move the report clock back, so the next `advance` sees
    /// `progress-interval-seconds` elapsed and emits the line. The
    /// wall-clock cadence otherwise cannot be driven by testkit ticks
    /// (`Instant`, not ticks, backs `report_every`).
    #[doc(hidden)]
    pub fn rewind_report(&mut self, back: Duration) {
        self.last_report = self.last_report.checked_sub(back).unwrap_or_else(Instant::now);
    }

    /// `Tarea en curso para …` line (pregeneration `task_update`).
    pub fn update_line(&self) -> String {
        let secs = self.active.as_secs_f64();
        let rate = if secs > 0.0 { self.processed as f64 / secs } else { 0.0 };
        let shown = self.processed.min(self.total);
        let remaining = self.total.saturating_sub(shown) as f64;
        let eta = if rate > 0.0 { (remaining / rate) as u64 } else { 0 };
        format!(
            "Tarea en curso para {}. Procesados: {} chunks ({:.2}%), ETA: {}, Ritmo: {:.2} cps, Actual: {}, {}",
            self.world_name,
            shown,
            percent(shown, self.total),
            hms(eta),
            rate,
            self.current.x,
            self.current.z,
        )
    }

    /// `Tarea terminada para …` line (pregeneration `task_done`).
    pub fn done_line(&self) -> String {
        format!(
            "Tarea terminada para {}. Procesados: {} chunks (100.00%), Tiempo total: {}",
            self.world_name,
            self.processed.min(self.total),
            hms(self.active.as_secs()),
        )
    }
}


pub fn percent(processed: u64, total: u64) -> f64 {
    if total == 0 {
        return 100.0;
    }
    processed as f64 * 100.0 / total as f64
}

/// Active duration as `h:mm:ss` (minutes and seconds padded).
pub fn hms(total_secs: u64) -> String {
    format!("{}:{:02}:{:02}", total_secs / 3600, (total_secs % 3600) / 60, total_secs % 60)
}

/// A saved task: the world, whether the task was
/// cancelled, its selection, the walk's pattern, the number of the walk's chunks already finished (the
/// `chunks` key, in the file every earlier build wrote; a resume starts at that chunk, so it neither skips
/// unfinished work nor redoes finished work) and the active time in milliseconds.
#[derive(Debug, PartialEq)]
pub struct SavedTask {
    pub world: String,
    pub cancelled: bool,
    pub center_x: f64,
    pub center_z: f64,
    pub radius: i32,
    pub shape: Shape,
    pub chunks: u64,
    /// Optional per-lane unfinished `(next, end)` walk-slot intervals (`lanes=a-b,c-d`).
    /// Absent in legacy files (falls back to `chunks`).
    pub lanes: Option<Vec<(usize, usize)>>,
    pub time_ms: u64,
    /// The `/pregen start` owner (`Task::owner`); optional, files without the
    /// key are console-started tasks.
    pub owner: Option<String>,
}

impl SavedTask {
    /// One `key=value` line per key, with the characters Java `Properties.store` escapes written as escapes.
    pub fn encode(&self) -> String {
        let owner = self.owner.as_deref().map_or_else(String::new, |name| format!("owner={}\n", escape(name)));
        let lanes = match &self.lanes {
            Some(lanes) => {
                let mut s = String::from("lanes=");
                for (i, &(next, end)) in lanes.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    use std::fmt::Write as _;
                    let _ = write!(s, "{next}-{end}");
                }
                s.push('\n');
                s
            }
            None => String::new(),
        };
        format!(
            "world={}\ncancelled={}\ncenter-x={}\ncenter-z={}\nradius={}\nshape={}\npattern={WALK_PATTERN}\nchunks={}\ntime={}\n{lanes}{owner}",
            escape(&self.world),
            self.cancelled,
            self.center_x,
            self.center_z,
            self.radius,
            self.shape.name(),
            self.chunks,
            self.time_ms,
        )
    }

    /// Parse a saved task. A file that lacks a key, does not parse, or walks in another pattern is an error.
    pub fn decode(text: &str) -> Result<SavedTask, String> {
        let map = parse_properties(text);
        let shape = text_of(&map, "shape")?;
        let pattern = text_of(&map, "pattern")?;
        if pattern != WALK_PATTERN {
            return Err(format!("pattern {pattern} is not {WALK_PATTERN}"));
        }
        let lanes = match map.get("lanes") {
            None => None,
            Some(raw) if raw.trim().is_empty() => Some(Vec::new()),
            Some(raw) => {
                let mut parsed = Vec::new();
                for part in raw.split(',') {
                    let (a, b) = part
                        .trim()
                        .split_once('-')
                        .ok_or_else(|| format!("lanes entry is not start-end: {part}"))?;
                    let next = a.parse::<usize>().map_err(|_| format!("lanes start is not a number: {a}"))?;
                    let end = b.parse::<usize>().map_err(|_| format!("lanes end is not a number: {b}"))?;
                    parsed.push((next, end));
                }
                Some(parsed)
            }
        };
        Ok(SavedTask {
            world: text_of(&map, "world")?,
            cancelled: map.get("cancelled").is_some_and(|v| v.as_str() == "true"),
            center_x: number(&map, "center-x")?,
            center_z: number(&map, "center-z")?,
            radius: number(&map, "radius")?,
            shape: Shape::parse(&shape).ok_or_else(|| format!("unknown shape {shape}"))?,
            chunks: number(&map, "chunks")?,
            lanes,
            time_ms: number(&map, "time")?,
            owner: map.get("owner").filter(|v| !v.is_empty()).cloned(),
        })
    }
}

/// The value of `key` in a parsed properties file.
pub fn text_of(map: &HashMap<String, String>, key: &str) -> Result<String, String> {
    map.get(key).cloned().ok_or_else(|| format!("no {key} key"))
}

/// The number under `key` in a parsed properties file.
pub fn number<T: std::str::FromStr>(map: &HashMap<String, String>, key: &str) -> Result<T, String> {
    let raw = text_of(map, key)?;
    raw.parse::<T>()
        .map_err(|_| format!("{key} is not a number: {raw}"))
}

/// The keys of a Java `.properties` file: `key=value`, `key:value` or `key value` per line, `#` and `!` comment
/// lines, backslash escapes. The task writer does not emit continuation lines.
pub fn parse_properties(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with(['#', '!']) {
            continue;
        }
        let end = key_end(line);
        let rest = line[end..].trim_start();
        let value = rest.strip_prefix(['=', ':']).unwrap_or(rest).trim_start();
        out.insert(unescape(&line[..end]), unescape(value));
    }
    out
}

/// Byte index where the key of a properties line ends: the first unescaped `=`, `:` or whitespace.
pub fn key_end(line: &str) -> usize {
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '=' || c == ':' || c.is_whitespace() {
            return i;
        }
    }
    line.len()
}

/// `raw` with the characters Java `Properties` escapes written as backslash escapes.
pub fn escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '\\' | '=' | ':' | '#' | '!' | ' ' => {
                out.push('\\');
                out.push(c);
            }
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{c}' => out.push_str("\\f"),
            _ => out.push(c),
        }
    }
    out
}

/// Undo [`escape`], and read `\uXXXX` as Java does.
pub fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('f') => out.push('\u{c}'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    Some(decoded) => out.push(decoded),
                    None => {
                        out.push_str("\\u");
                        out.push_str(&hex);
                    }
                }
            }
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}


/// The `/pregen` state of the server: the selection and the running tasks.
#[derive(Default)]
pub struct PregenTasks {
    pub selection: Selection,
    pub tasks: Vec<Task>,
    /// Set by the first tick after boot, which migrates and optionally resumes saved tasks.
    pub booted: bool,
    pub configured: bool,
    pub next_task: usize,
}

impl PregenTasks {
    /// Only a running task may relax its world's install/replay budgets.
    pub fn running_in(&self, level: LevelId) -> bool {
        self.tasks.iter().any(|task| task.level == level && !task.paused)
    }

    /// The running tasks, for tests that drive the report cadence (testkit's
    /// `pregen_report` asserts a `rewind_report` makes the next tick emit).
    #[doc(hidden)]
    pub fn tasks_mut(&mut self) -> &mut [Task] {
        &mut self.tasks
    }
}

impl Drop for PregenTasks {
    /// Server shutdown stops every task. Chunks already stored stay stored.
    fn drop(&mut self) {
        for task in &self.tasks {
            tracing::info!("[Pregen] Task stopped for {}.", task.world_name);
        }
    }
}
