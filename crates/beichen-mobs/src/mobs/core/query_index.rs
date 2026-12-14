//! Per-tick spatial index behind `MobWorld::nearby_entities` and
//! `entities_in_box`: the bounded lookup vanilla does through
//! `LevelEntityGetter.get(AABB)` (`LevelEntityGetter`) over the
//! `EntitySectionStorage` section grid.
//!
//! The grid is the activation grid (`mobs::act_cell`, 64-block cells). A query
//! walks only the cells its square overlaps and reads the entries bucketed
//! there, so its cost is O(entities in those cells), not O(players + snapshot
//! mobs). The walk allocates nothing: candidate keys go into a buffer the index
//! keeps between queries, and the caller's output vector is the only
//! allocation.
//!
//! Result order is the old full scan's, exactly: indexed players first in
//! player-map order, then snapshot mobs in snapshot order. The sensors' stable
//! nearest-first sorts and the first-minimum pickers (`nearest_entity`,
//! `FollowParentGoal`) depend on it, so the keys are sorted before the walk
//! emits anything.
//!
//! Mobs are indexed from the per-tick snapshot, exactly as the old scan read
//! them. Players are indexed by the feet position they had when the player half
//! was built. The owner rebuilds that half before any query whenever a player
//! moved, revived, died, changed level, or joined/left
//! (`mobs::MobAiScratch::player_epoch` and the player count), so a query never
//! answers from a stale player position. Player data (health, armour, effects)
//! is read live through the caller's `player` lookup.

use std::cell::RefCell;

use mc_ai::EntityRef;
use mc_data::math::Vec3;

use crate::mobs::act_cell;

/// Grid cell `(x, z)`.
pub type Cell = (i32, i32);

/// Cells a query walks one by one. A wider square (a pathological range) scans
/// the whole index instead, as the activation pass's linear fallback does.
const MAX_WALKED_CELLS: i64 = 256;

/// Key bit marking a snapshot mob; a clear bit marks an indexed player.
const MOB_KEY: u64 = 1 << 32;
/// Key bit marking a pushable vehicle (boat or minecart) in the vehicle index.
const VEH_KEY: u64 = 1 << 33;

struct IndexedPlayer {
    eid: i32,
    x: f64,
    z: f64,
    alive: bool,
}

/// Grid cell of a feet position on the fine 8-block pushing grid (`floor(x) >> 3`).
fn push_cell_of(pos: Vec3) -> Cell {
    (push_cell(pos.x), push_cell(pos.z))
}

#[inline]
fn push_cell(coord: f64) -> i32 {
    (coord.floor() as i32) >> 3
}

struct IndexedVehicle {
    eid: i32,
    x: f64,
    z: f64,
}

// Per-thread scratch buffer for spatial index candidate keys: avoids per-query
// heap allocation AND keeps `MobQueryIndex: Sync` for Tier 2 parallel workers.
thread_local! {
    static QUERY_KEYS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

/// Per-level, per-tick spatial index over the query candidates.
#[derive(Default)]
pub struct MobQueryIndex {
    /// `players.len()` and `MobAiScratch::player_epoch` when the player half
    /// was built.
    players_len: usize,
    players_epoch: u64,
    /// The player key is the position in this vector, in player-map order.
    players: Vec<IndexedPlayer>,
    /// `(cell, key)`, sorted by cell then key (64-block activation grid).
    player_cells: Vec<(Cell, u32)>,
    /// `(cell, snapshot index)`, sorted by cell then index (64-block activation grid).
    mob_cells: Vec<(Cell, u32)>,
    /// `(cell, key)`, sorted by cell then key (8-block fine grid for pushing).
    push_player_cells: Vec<(Cell, u32)>,
    /// `(cell, snapshot index)`, sorted by cell then index (8-block fine grid for pushing/item-pickup).
    push_mob_cells: Vec<(Cell, u32)>,
    /// `(eid, snapshot index)`, sorted: `MobWorld::entity_ref`.
    mob_eids: Vec<(i32, u32)>,
    /// Pushable boats and minecarts in the level, indexed for `collect_eids`.
    vehicles: Vec<IndexedVehicle>,
    /// `(cell, vehicle index)`, sorted by cell then index.
    vehicle_cells: Vec<(Cell, u32)>,
}

const _: () = {
    fn assert_sync<T: Sync>() {}
    let _ = assert_sync::<MobQueryIndex>;
};

impl MobQueryIndex {
    /// Whether the player half still describes `players_len` players at
    /// `epoch`.
    pub fn players_current(&self, players_len: usize, epoch: u64) -> bool {
        self.players_len == players_len && self.players_epoch == epoch
    }

    /// Rebuilds the player half from `(eid, feet position)` pairs in
    /// player-map order.
    pub fn rebuild_players(
        &mut self,
        players_len: usize,
        epoch: u64,
        players: impl Iterator<Item = (i32, Vec3, bool)>,
    ) {
        self.players_len = players_len;
        self.players_epoch = epoch;
        self.players.clear();
        self.player_cells.clear();
        self.push_player_cells.clear();
        for (eid, pos, alive) in players {
            let key = self.players.len() as u32;
            self.players.push(IndexedPlayer { eid, x: pos.x, z: pos.z, alive });
            self.player_cells.push((cell_of(pos), key));
            self.push_player_cells.push((push_cell_of(pos), key));
        }
        self.player_cells.sort_unstable();
        self.push_player_cells.sort_unstable();
    }

    /// Rebuilds the mob half from the tick's snapshot (mobs and items alike,
    /// as the old scan saw them).
    pub fn rebuild_mobs(&mut self, mobs: &[EntityRef]) {
        self.mob_cells.clear();
        self.push_mob_cells.clear();
        self.mob_eids.clear();
        self.mob_cells.reserve(mobs.len());
        self.push_mob_cells.reserve(mobs.len());
        self.mob_eids.reserve(mobs.len());
        for (i, e) in mobs.iter().enumerate() {
            let key = i as u32;
            self.mob_cells.push((cell_of(e.pos), key));
            self.push_mob_cells.push((push_cell_of(e.pos), key));
            self.mob_eids.push((e.id, key));
        }
        self.mob_cells.sort_unstable();
        self.push_mob_cells.sort_unstable();
        self.mob_eids.sort_unstable();
    }

    /// Parallel [`Self::rebuild_mobs`]: builds and sorts the 3 independent
    /// index arrays (`mob_cells`, `push_mob_cells`, `mob_eids`) concurrently
    /// across `pool`, preserving 100% identical sorted contents.
    pub fn rebuild_mobs_parallel(
        &mut self,
        mobs: &[EntityRef],
        pool: &beichen_world::fork_join::ForkJoinPool,
    ) {
        if mobs.len() < 512 || pool.num_threads() <= 1 {
            self.rebuild_mobs(mobs);
            return;
        }
        let mob_cells_slot = std::sync::Mutex::new(std::mem::take(&mut self.mob_cells));
        let push_cells_slot = std::sync::Mutex::new(std::mem::take(&mut self.push_mob_cells));
        let mob_eids_slot = std::sync::Mutex::new(std::mem::take(&mut self.mob_eids));
        pool.for_each_index(3, |task_idx| match task_idx {
            0 => {
                let mut v = mob_cells_slot.lock().unwrap_or_else(|e| e.into_inner());
                v.clear();
                v.reserve(mobs.len());
                for (i, e) in mobs.iter().enumerate() {
                    v.push((cell_of(e.pos), i as u32));
                }
                v.sort_unstable();
            }
            1 => {
                let mut v = push_cells_slot.lock().unwrap_or_else(|e| e.into_inner());
                v.clear();
                v.reserve(mobs.len());
                for (i, e) in mobs.iter().enumerate() {
                    v.push((push_cell_of(e.pos), i as u32));
                }
                v.sort_unstable();
            }
            _ => {
                let mut v = mob_eids_slot.lock().unwrap_or_else(|e| e.into_inner());
                v.clear();
                v.reserve(mobs.len());
                for (i, e) in mobs.iter().enumerate() {
                    v.push((e.id, i as u32));
                }
                v.sort_unstable();
            }
        });
        self.mob_cells = mob_cells_slot.into_inner().unwrap_or_else(|e| e.into_inner());
        self.push_mob_cells = push_cells_slot.into_inner().unwrap_or_else(|e| e.into_inner());
        self.mob_eids = mob_eids_slot.into_inner().unwrap_or_else(|e| e.into_inner());
    }

    /// Rebuilds the pushable-vehicle cells (boats and minecarts) alongside the
    /// mob snapshot so entity pushing and `maxEntityCramming` see them in O(cell).
    pub fn rebuild_vehicles(&mut self, items: &[(i32, f64, f64)]) {
        self.vehicles.clear();
        self.vehicle_cells.clear();
        for &(eid, x, z) in items {
            let key = self.vehicles.len() as u32;
            self.vehicles.push(IndexedVehicle { eid, x, z });
            self.vehicle_cells.push((push_cell_of(Vec3::new(x, 0.0, z)), key));
        }
        self.vehicle_cells.sort_unstable();
    }

    /// Snapshot index of the first mob with `id` (`snapshot.iter().find`).
    pub fn mob_index(&self, id: i32) -> Option<usize> {
        let at = self.mob_eids.partition_point(|&(eid, _)| eid < id);
        match self.mob_eids.get(at) {
            Some(&(eid, idx)) if eid == id => Some(idx as usize),
            _ => None,
        }
    }

    /// The entities inside the x/z square `[lo, hi]` that pass `keep`, in the
    /// old scan's order. Players come from `player` (live record, `None` when
    /// the player is gone, dead or in another level); a mob must be alive to
    /// be kept, as the old scan required.
    pub fn collect(
        &self,
        (lo_x, lo_z): (f64, f64),
        (hi_x, hi_z): (f64, f64),
        mobs: &[EntityRef],
        player: impl Fn(i32) -> Option<EntityRef>,
        keep: impl Fn(&EntityRef) -> bool,
        out: &mut Vec<EntityRef>,
    ) {
        // Use the fine 8×8 grid (`push_mob_cells` / `push_player_cells`) for local
        // AI queries (`<= 48×48` blocks, >99% of `entities_in_box` / `nearby_entities`),
        // cutting candidate `EntityRef` scans by 15–30× vs the coarse 64×64 grid while
        // preserving exact sorted player-first / snapshot-order output.
        let p_x0 = push_cell(lo_x);
        let p_x1 = push_cell(hi_x);
        let p_z0 = push_cell(lo_z);
        let p_z1 = push_cell(hi_z);
        let use_fine = (p_x1 - p_x0) <= 6 && (p_z1 - p_z0) <= 6;
        let (p_cells, m_cells, window) = if use_fine {
            (&self.push_player_cells, &self.push_mob_cells, (p_x0, p_x1, p_z0, p_z1))
        } else {
            (
                &self.player_cells,
                &self.mob_cells,
                (act_cell(lo_x), act_cell(hi_x), act_cell(lo_z), act_cell(hi_z)),
            )
        };
        QUERY_KEYS.with(|cell| {
            let mut keys = cell.borrow_mut();
            keys.clear();
            walk(p_cells, window, |key| keys.push(u64::from(key)));
            walk(m_cells, window, |key| keys.push(MOB_KEY | u64::from(key)));
            if window.0 != window.1 || window.2 != window.3 {
                keys.sort_unstable();
            }
            for &key in keys.iter() {
                if key & MOB_KEY == 0 {
                    let Some(p) = self.players.get(key as usize).filter(|p| p.alive) else { continue };
                    if let Some(e) = player(p.eid) {
                        if keep(&e) {
                            out.push(e);
                        }
                    }
                } else if let Some(e) = mobs.get((key & !MOB_KEY) as usize) {
                    if e.is_alive && keep(e) {
                        out.push(*e);
                    }
                }
            }
        });
    }

    /// Eids of every indexed entry whose cell overlaps the square
    /// `[lo..hi]`, in index order, appended to `out`.
    ///
    /// This is the spatial narrowing WITHOUT the snapshot: the caller resolves
    /// each eid against the live store and box-tests the real entity. Used by
    /// entity pushing, which holds `&mut Server` and therefore cannot borrow
    /// the `EntityRef` snapshot `collect` reads. Cost is O(entries in the
    /// walked cells) plus the sort, exactly like `collect`.
    ///
    /// `mobs` is the snapshot slice the index was built from. It is read but
    /// never copied: the caller used to hand over a `Vec<(i32, Vec3)>` it had
    /// just built from the whole snapshot, once per living entity AND once per
    /// player every tick — O(entities²) clones per tick, which the wave85
    /// profile showed inside `tick_entities`.
    pub fn collect_eids(
        &self,
        (lo_x, lo_z): (f64, f64),
        (hi_x, hi_z): (f64, f64),
        mobs: &[EntityRef],
        out: &mut Vec<i32>,
    ) {
        // The snapshot is built once per level per tick, so a mob that moved
        // since can sit a block or two off its indexed position; MARGIN keeps
        // this a narrowing without dropping a real neighbour.
        const MARGIN: f64 = 4.0;
        let min_x = lo_x - MARGIN;
        let max_x = hi_x + MARGIN;
        let min_z = lo_z - MARGIN;
        let max_z = hi_z + MARGIN;
        let window = (push_cell(min_x), push_cell(max_x), push_cell(min_z), push_cell(max_z));
        let in_margin = |x: f64, z: f64| x >= min_x && x <= max_x && z >= min_z && z <= max_z;
        if window.0 == window.1 && window.2 == window.3 {
            // Single cell: `walk` emits each half already in ascending key order.
            walk(&self.push_player_cells, window, |key| {
                if let Some(p) = self.players.get(key as usize).filter(|p| p.alive && in_margin(p.x, p.z)) {
                    out.push(p.eid);
                }
            });
            walk(&self.push_mob_cells, window, |key| {
                if let Some(e) = mobs.get(key as usize).filter(|e| in_margin(e.pos.x, e.pos.z)) {
                    out.push(e.id);
                }
            });
            walk(&self.vehicle_cells, window, |key| {
                if let Some(v) = self.vehicles.get(key as usize).filter(|v| in_margin(v.x, v.z)) {
                    out.push(v.eid);
                }
            });
            return;
        }
        QUERY_KEYS.with(|cell| {
            let mut keys = cell.borrow_mut();
            keys.clear();
            walk(&self.push_player_cells, window, |key| {
                if self.players.get(key as usize).is_some_and(|p| p.alive && in_margin(p.x, p.z)) {
                    keys.push(u64::from(key));
                }
            });
            walk(&self.push_mob_cells, window, |key| {
                if mobs.get(key as usize).is_some_and(|e| in_margin(e.pos.x, e.pos.z)) {
                    keys.push(MOB_KEY | u64::from(key));
                }
            });
            walk(&self.vehicle_cells, window, |key| {
                if self.vehicles.get(key as usize).is_some_and(|v| in_margin(v.x, v.z)) {
                    keys.push(VEH_KEY | u64::from(key));
                }
            });
            keys.sort_unstable();
            for &key in keys.iter() {
                if key & VEH_KEY != 0 {
                    if let Some(v) = self.vehicles.get((key & !VEH_KEY) as usize) {
                        out.push(v.eid);
                    }
                } else if key & MOB_KEY == 0 {
                    if let Some(p) = self.players.get(key as usize) {
                        out.push(p.eid);
                    }
                } else if let Some(e) = mobs.get((key & !MOB_KEY) as usize) {
                    out.push(e.id);
                }
            }
        });
    }

    /// Allocation-free, lock-free, sort-free exact push overlap check for Tier 2
    /// Pass 1: returns `true` iff any other live player, snapshot mob's AABB, or
    /// nearby pushable vehicle intersects/overlaps `my_box`.
    #[allow(dead_code)]
    pub fn has_overlapping_push_candidate(
        &self,
        self_eid: i32,
        my_box: mc_data::math::Aabb,
        mobs: &[EntityRef],
        players: &rustc_hash::FxHashMap<i32, beichen_player::Player>,
    ) -> bool {
        const MARGIN: f64 = 2.5;
        let window = (
            push_cell(my_box.min_x - MARGIN),
            push_cell(my_box.max_x + MARGIN),
            push_cell(my_box.min_z - MARGIN),
            push_cell(my_box.max_z + MARGIN),
        );
        let mut hit = false;
        walk(&self.push_player_cells, window, |key| {
            if hit {
                return;
            }
            if let Some(ip) = self.players.get(key as usize)
                && ip.alive
                && ip.eid != self_eid
                && let Some(p) = players.get(&ip.eid)
                && !p.dead
                && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                && beichen_combat::health::player_hitbox(p.pos).intersects(&my_box)
            {
                hit = true;
            }
        });
        if hit {
            return true;
        }
        walk(&self.push_mob_cells, window, |key| {
            if hit {
                return;
            }
            if let Some(o) = mobs.get(key as usize) {
                if o.id == self_eid || !o.is_alive {
                    return;
                }
                if o.pos.x < my_box.min_x - MARGIN
                    || o.pos.x > my_box.max_x + MARGIN
                    || o.pos.z < my_box.min_z - MARGIN
                    || o.pos.z > my_box.max_z + MARGIN
                    || o.pos.y >= my_box.max_y
                {
                    return;
                }
                let rec = mc_data::entity::EntityType(o.type_id).record();
                let ohw = o.bb_width.max(rec.width) as f64 * 0.5;
                let oh = o.bb_height.max(rec.height) as f64;
                let ob = mc_data::math::Aabb::new(
                    o.pos.x - ohw,
                    o.pos.y,
                    o.pos.z - ohw,
                    o.pos.x + ohw,
                    o.pos.y + oh,
                    o.pos.z + ohw,
                );
                if ob.intersects(&my_box) {
                    hit = true;
                }
            }
        });
        if hit {
            return true;
        }
        walk(&self.vehicle_cells, window, |key| {
            if hit {
                return;
            }
            if let Some(v) = self.vehicles.get(key as usize)
                && v.eid != self_eid
                && v.x >= my_box.min_x - MARGIN
                && v.x <= my_box.max_x + MARGIN
                && v.z >= my_box.min_z - MARGIN
                && v.z <= my_box.max_z + MARGIN
            {
                hit = true;
            }
        });
        hit
    }

    /// [`Self::collect_eids`] over the mob half only: the snapshot mobs whose cells overlap the box, within the same
    /// margin. Players are not read, so a caller that only needs mobs does not pay for the player half's rebuild, which
    /// every accepted player move invalidates.
    pub fn collect_mob_eids(
        &self,
        (lo_x, lo_z): (f64, f64),
        (hi_x, hi_z): (f64, f64),
        mobs: &[EntityRef],
        out: &mut Vec<i32>,
    ) {
        const MARGIN: f64 = 4.0;
        let min_x = lo_x - MARGIN;
        let max_x = hi_x + MARGIN;
        let min_z = lo_z - MARGIN;
        let max_z = hi_z + MARGIN;
        let window = (push_cell(min_x), push_cell(max_x), push_cell(min_z), push_cell(max_z));
        let in_margin = |x: f64, z: f64| x >= min_x && x <= max_x && z >= min_z && z <= max_z;
        if window.0 == window.1 && window.2 == window.3 {
            walk(&self.push_mob_cells, window, |key| {
                if let Some(e) = mobs.get(key as usize).filter(|e| in_margin(e.pos.x, e.pos.z)) {
                    out.push(e.id);
                }
            });
            return;
        }
        QUERY_KEYS.with(|cell| {
            let mut keys = cell.borrow_mut();
            keys.clear();
            walk(&self.push_mob_cells, window, |key| {
                if mobs.get(key as usize).is_some_and(|e| in_margin(e.pos.x, e.pos.z)) {
                    keys.push(u64::from(key));
                }
            });
            keys.sort_unstable();
            for &key in keys.iter() {
                if let Some(e) = mobs.get(key as usize) {
                    out.push(e.id);
                }
            }
        });
    }

    /// Check players in the exact player-map order, including dead players. Reject positions outside
    /// the x/z bounds before resolving the large live player records; only matching keys are sorted.
    pub fn find_player<R>(
        &self,
        (lo_x, lo_z): (f64, f64),
        (hi_x, hi_z): (f64, f64),
        mut visit: impl FnMut(i32, f64, f64) -> Option<R>,
    ) -> Option<R> {
        let window = (act_cell(lo_x), act_cell(hi_x), act_cell(lo_z), act_cell(hi_z));
        let overlaps = |p: &IndexedPlayer| p.x >= lo_x && p.x <= hi_x && p.z >= lo_z && p.z <= hi_z;
        // A rank bitset emits up to 128 players in map order without collecting or sorting keys.
        if self.players.len() <= u128::BITS as usize {
            let mut ranks = 0u128;
            walk(&self.player_cells, window, |key| {
                if overlaps(&self.players[key as usize]) {
                    ranks |= 1u128 << key;
                }
            });
            while ranks != 0 {
                let p = &self.players[ranks.trailing_zeros() as usize];
                ranks &= ranks - 1;
                if let Some(out) = visit(p.eid, p.x, p.z) {
                    return Some(out);
                }
            }
            return None;
        }
        QUERY_KEYS.with(|cell| {
            let mut keys = cell.borrow_mut();
            keys.clear();
            walk(&self.player_cells, window, |key| {
                let p = &self.players[key as usize];
                if overlaps(p) {
                    keys.push(u64::from(key));
                }
            });
            if window.0 != window.1 || window.2 != window.3 {
                keys.sort_unstable();
            }
            keys.iter().find_map(|&key| {
                let p = &self.players[key as usize];
                visit(p.eid, p.x, p.z)
            })
        })
    }

    /// Visit every indexed player inside `[lo..hi]` in exact player-map order.
    pub fn visit_players(
        &self,
        (lo_x, lo_z): (f64, f64),
        (hi_x, hi_z): (f64, f64),
        mut visit: impl FnMut(i32, f64, f64),
    ) {
        self.find_player((lo_x, lo_z), (hi_x, hi_z), |eid, x, z| {
            visit(eid, x, z);
            None::<()>
        });
    }

    /// Candidates the last [`MobQueryIndex::collect`] inspected (test probe).
    #[cfg(test)]
    fn last_candidates(&self) -> usize {
        QUERY_KEYS.with(|cell| cell.borrow().len())
    }
}

/// Grid cell of a feet position.
fn cell_of(pos: Vec3) -> Cell {
    (act_cell(pos.x), act_cell(pos.z))
}

/// Visits the key of every entry whose cell lies in the inclusive `window`
/// `(x0, x1, z0, z1)`.
fn walk(cells: &[(Cell, u32)], (x0, x1, z0, z1): (i32, i32, i32, i32), mut visit: impl FnMut(u32)) {
    let span_x = i64::from(x1).saturating_sub(i64::from(x0)).saturating_add(1);
    let span_z = i64::from(z1).saturating_sub(i64::from(z0)).saturating_add(1);
    if span_x.saturating_mul(span_z) > MAX_WALKED_CELLS {
        for &((x, z), key) in cells {
            if (x0..=x1).contains(&x) && (z0..=z1).contains(&z) {
                visit(key);
            }
        }
        return;
    }
    // Cells are sorted lexicographically by `(x, z)`, so one binary search per
    // `x` column to `(x, z0)` followed by a linear scan up to `(x, z1)` avoids
    // `span_z` redundant binary searches across the full table.
    for x in x0..=x1 {
        let start = cells.partition_point(|&(c, _)| c < (x, z0));
        for &(c, key) in &cells[start..] {
            if c.0 != x || c.1 > z1 {
                break;
            }
            visit(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::item::Item;

    /// Deterministic xorshift stream: the worlds are random but reproducible.
    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn unit(&mut self) -> f64 {
            (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
        }
        fn span(&mut self, lo: f64, hi: f64) -> f64 {
            lo + (hi - lo) * self.unit()
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next_u64() % n as u64) as usize
        }
    }

    /// A snapshot-shaped entity at `pos`, as `ensure_mob_snapshot` builds it.
    fn entity(id: i32, pos: Vec3, alive: bool) -> EntityRef {
        EntityRef {
            id,
            pos,
            eye_y: pos.y + 0.5,
            is_player: false,
            is_alive: alive,
            can_be_seen_by_anyone: true,
            can_be_seen_as_enemy: true,
            invisible: false,
            visibility_percent: 1.0,
            mob_visibility: None,
            is_spectator: false,
            is_allied: false,
            cat_resting: false,
            llama_strength: None,
            type_id: 1,
            tame: None,
            type_name: "minecraft:zombie",
            health: 20.0,
            is_creative: false,
            discrete: false,
            has_last_hurt_mob: false,
            target_id: None,
            main_hand: Item::AIR,
            off_hand: Item::AIR,
            armor: [Item::AIR; 4],
            x_rot: 0.0,
            y_rot: 0.0,
            age: 0,
            is_baby: false,
            is_in_love: false,
            is_panicking: false,
            hoglin_can_be_hunted: false,
            item: None,
            can_attack: true,
            bb_width: 0.6,
            bb_height: 1.95,
            sheep_blue: false,
            item_has_pickup_delay: false,
            item_in_water: false,
        }
    }

    /// One random level: players in map order (some dead or foreign, which the
    /// index and the live lookup both drop) and a snapshot. Positions cluster
    /// so cells are shared.
    struct World {
        players: Vec<(i32, EntityRef, bool)>,
        mobs: Vec<EntityRef>,
    }

    fn random_point(rng: &mut Rng, spread: f64) -> Vec3 {
        Vec3::new(rng.span(-spread, spread), rng.span(-30.0, 90.0), rng.span(-spread, spread))
    }

    fn random_world(rng: &mut Rng) -> World {
        let spread = [40.0, 300.0, 3000.0][rng.below(3)];
        let n_players = rng.below(40);
        let players = (0..n_players)
            .map(|i| {
                let eid = 10_000 + i as i32;
                let live = rng.below(7) != 0;
                (eid, player_ref(eid, random_point(rng, spread)), live)
            })
            .collect();
        let n_mobs = rng.below(260);
        let mobs = (0..n_mobs)
            .map(|i| entity(i as i32 + 1, random_point(rng, spread), rng.below(9) != 0))
            .collect();
        World { players, mobs }
    }

    fn player_ref(eid: i32, pos: Vec3) -> EntityRef {
        EntityRef { is_player: true, type_name: "minecraft:player", ..entity(eid, pos, true) }
    }

    /// The old full scan in shape: players (map order, live ones only), then
    /// alive mobs; `keep` is the caller's extra filter.
    fn reference(world: &World, mut keep: impl FnMut(&EntityRef) -> bool) -> Vec<EntityRef> {
        let mut out = Vec::new();
        for (_, e, live) in &world.players {
            if *live && keep(e) {
                out.push(*e);
            }
        }
        for e in &world.mobs {
            if e.is_alive && keep(e) {
                out.push(*e);
            }
        }
        out
    }

    fn build(world: &World) -> MobQueryIndex {
        let mut index = MobQueryIndex::default();
        let players = world.players.iter().map(|(eid, e, live)| (*eid, e.pos, *live));
        index.rebuild_players(world.players.len(), 0, players);
        index.rebuild_mobs(&world.mobs);
        index
    }

    /// Live lookup as the owner supplies it: only live players resolve.
    fn lookup(world: &World) -> impl Fn(i32) -> Option<EntityRef> + '_ {
        move |eid| world.players.iter().find(|(id, _, _)| *id == eid).filter(|(_, _, l)| *l).map(|(_, e, _)| *e)
    }

    fn same(a: &[EntityRef], b: &[EntityRef]) -> bool {
        a.len() == b.len()
            && a.iter().zip(b).all(|(x, y)| {
                x.id == y.id
                    && x.is_player == y.is_player
                    && x.pos.x.to_bits() == y.pos.x.to_bits()
                    && x.pos.y.to_bits() == y.pos.y.to_bits()
                    && x.pos.z.to_bits() == y.pos.z.to_bits()
            })
    }

    /// `nearby_entities(origin, range)`: the sphere test on feet positions.
    #[test]
    fn nearby_matches_full_scan_on_random_worlds() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let ranges = [0.0, 0.5, 8.0, 16.0, 24.0, 48.0, 64.0, 80.0, 130.0, 300.0, 1.0e6];
        for _ in 0..60 {
            let world = random_world(&mut rng);
            let index = build(&world);
            let live = lookup(&world);
            for _ in 0..40 {
                let origin = Vec3::new(rng.span(-300.0, 300.0), rng.span(-30.0, 90.0), rng.span(-300.0, 300.0));
                let range = ranges[rng.below(ranges.len())];
                let r2 = range * range;
                let want = reference(&world, |e| e.distance_to_sqr(origin) <= r2);
                let mut got = Vec::new();
                index.collect(
                    (origin.x - range.abs(), origin.z - range.abs()),
                    (origin.x + range.abs(), origin.z + range.abs()),
                    &world.mobs,
                    &live,
                    |e| e.distance_to_sqr(origin) <= r2,
                    &mut got,
                );
                assert!(same(&got, &want), "range {range} origin {origin:?}: {} vs {}", got.len(), want.len());
            }
        }
    }

    /// `entities_in_box`: the trait default's sphere gate (`r = |d|`) and box
    /// test, over the square the box overlaps.
    #[test]
    fn entities_in_box_matches_sphere_then_box() {
        let mut rng = Rng(0xD1B5_4A32_D192_ED03);
        for _ in 0..60 {
            let world = random_world(&mut rng);
            let index = build(&world);
            let live = lookup(&world);
            for _ in 0..40 {
                let c = Vec3::new(rng.span(-300.0, 300.0), rng.span(-30.0, 90.0), rng.span(-300.0, 300.0));
                let d = [0.0, 1.0, 3.5, 16.0, 24.0, 64.0][rng.below(6)];
                let (dx, dy, dz) = (d, d * 0.5, d + rng.span(0.0, 4.0));
                let r = (dx * dx + dy * dy + dz * dz).sqrt();
                let r2 = r * r;
                let in_box = |e: &EntityRef| {
                    (e.pos.x - c.x).abs() <= dx && (e.pos.y - c.y).abs() <= dy && (e.pos.z - c.z).abs() <= dz
                };
                let want = reference(&world, |e| e.distance_to_sqr(c) <= r2 && in_box(e));
                let mut got = Vec::new();
                index.collect(
                    (c.x - dx, c.z - dz),
                    (c.x + dx, c.z + dz),
                    &world.mobs,
                    &live,
                    |e| e.distance_to_sqr(c) <= r2 && in_box(e),
                    &mut got,
                );
                assert!(same(&got, &want), "box {dx},{dy},{dz} at {c:?}: {} vs {}", got.len(), want.len());
            }
        }
    }

    /// A small query inspects only the entries bucketed in its own cells: the
    /// candidate count equals the brute-force count over those cells and stays
    /// far below the level's population.
    #[test]
    fn small_query_inspects_only_its_cells() {
        let mut rng = Rng(0x2545_F491_4F6C_DD1D);
        let mut mobs = Vec::new();
        for i in 0..6000 {
            let p = Vec3::new(rng.span(-4000.0, 4000.0), 64.0, rng.span(-4000.0, 4000.0));
            mobs.push(entity(i + 1, p, true));
        }
        let world = World { players: Vec::new(), mobs };
        let index = build(&world);
        let live = lookup(&world);
        for _ in 0..200 {
            let c = Vec3::new(rng.span(-4000.0, 4000.0), 64.0, rng.span(-4000.0, 4000.0));
            // Small query (span 48 <= 48) uses the fine 8x8 push grid.
            let range = 24.0;
            let (px0, px1) = (push_cell(c.x - range), push_cell(c.x + range));
            let (pz0, pz1) = (push_cell(c.z - range), push_cell(c.z + range));
            let expected_fine = world
                .mobs
                .iter()
                .filter(|e| {
                    (px0..=px1).contains(&push_cell(e.pos.x))
                        && (pz0..=pz1).contains(&push_cell(e.pos.z))
                })
                .count();
            let mut got = Vec::new();
            index.collect((c.x - range, c.z - range), (c.x + range, c.z + range), &world.mobs, &live, |_| true, &mut got);
            assert_eq!(index.last_candidates(), expected_fine);
            assert!(expected_fine * 20 < world.mobs.len(), "fixture must be sparse: {expected_fine}");

            // Larger query (span 80 > 48) uses the coarse 64x64 grid.
            let wide = 40.0;
            let (x0, x1) = (act_cell(c.x - wide), act_cell(c.x + wide));
            let (z0, z1) = (act_cell(c.z - wide), act_cell(c.z + wide));
            let expected_coarse = world
                .mobs
                .iter()
                .filter(|e| (x0..=x1).contains(&act_cell(e.pos.x)) && (z0..=z1).contains(&act_cell(e.pos.z)))
                .count();
            got.clear();
            index.collect((c.x - wide, c.z - wide), (c.x + wide, c.z + wide), &world.mobs, &live, |_| true, &mut got);
            assert_eq!(index.last_candidates(), expected_coarse);
            assert!(expected_coarse * 20 < world.mobs.len(), "fixture must be sparse: {expected_coarse}");
        }
    }

    /// `entity_ref`: the first snapshot entry with the id, as `iter().find`.
    #[test]
    fn mob_index_matches_first_find() {
        let mut rng = Rng(0xA076_1D64_78BD_642F);
        for _ in 0..40 {
            let mut world = random_world(&mut rng);
            // Duplicate ids on purpose: the first one must win.
            if world.mobs.len() > 3 {
                let dup = world.mobs[0];
                world.mobs.push(EntityRef { pos: Vec3::new(9.0, 9.0, 9.0), ..dup });
            }
            let index = build(&world);
            for id in -2..(world.mobs.len() as i32 + 3) {
                let want = world.mobs.iter().position(|e| e.id == id);
                assert_eq!(index.mob_index(id), want, "id {id}");
            }
        }
    }

    /// The player half is stale exactly when the player count or the epoch
    /// moved since it was built.
    #[test]
    fn player_half_staleness_follows_count_and_epoch() {
        let mut index = MobQueryIndex::default();
        index.rebuild_players(3, 7, std::iter::empty());
        assert!(index.players_current(3, 7));
        assert!(!index.players_current(4, 7));
        assert!(!index.players_current(3, 8));
    }

    #[test]
    fn bounded_player_lookup_matches_map_order_across_cells() {
        let mut index = MobQueryIndex::default();
        let players = [
            (19, Vec3::new(0.25, 0.0, 0.0), false),
            (13, Vec3::new(12.0, 0.0, 0.0), true),
            (11, Vec3::new(-0.25, 0.0, 0.0), true),
        ];
        for filler in [0, 65, 130] {
            index.rebuild_players(
                players.len() + filler, 0,
                players.into_iter().chain((0..filler).map(|i| {
                    (100 + i as i32, Vec3::new(200.0 + i as f64, 0.0, 0.0), true)
                })),
            );
            let mut walked = Vec::new();
            let first = index.find_player((-1.0, -1.0), (1.0, 1.0), |eid, _, _| {
                walked.push(eid);
                (eid == 11).then_some(eid)
            });
            assert_eq!(walked, [19, 11]);
            assert_eq!(first, Some(11));
        }
    }

    /// A pathological box walks the whole index and still answers exactly.
    #[test]
    fn huge_window_matches_full_scan() {
        let mut rng = Rng(0xE703_7ED1_A0B4_28DB);
        let world = random_world(&mut rng);
        let index = build(&world);
        let live = lookup(&world);
        let want = reference(&world, |_| true);
        let mut got = Vec::new();
        index.collect((-1.0e12, -1.0e12), (1.0e12, 1.0e12), &world.mobs, &live, |_| true, &mut got);
        assert!(same(&got, &want));
    }
}
