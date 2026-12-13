//! Terrain workloads for the `fleet` benchmark: `uhc`, `scatter`, `spread`,
//! `waves`, `gen`.
//!
//! Groups of up to 25 players share pads spaced eight chunks apart.
//! UHC walking comes from the TCP clients. Scatter starts them together
//! and moves the whole fleet in one tick to clustered destinations
//! (the control). `spread` is the same one-tick mass teleport, but to one
//! distinct, non-overlapping grid cell per player. `waves` repeats the
//! clustered scatter every 100 ticks, each wave to a disjoint set of
//! clusters. Generation moves convoys across new terrain without loading
//! their destinations ahead of time.
//!
//! `spread`/`waves` are scoped to the caller's safe cap of 100 players
//! (enforced by the dispatcher, not here); the position helpers below
//! stay total past the cap so their layouts remain well-defined.

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

/// Feet height on every platform/pad built here (stone top is y200).
const FEET_Y: f64 = 201.0;
/// Frontier advance per measured tick on `gen`, blocks.
const GEN_STEP: f64 = 2.0;
/// Players per convoy on `gen`.
const GEN_CONVOY: usize = 20;
/// z spacing between `gen` convoys, blocks (view footprints stay disjoint).
const GEN_CONVOY_SPACING: i32 = 96;
/// Grid spacing for `spread`, blocks in both axes. 96 blocks is 6 chunks,
/// wider than the 5×5-chunk view footprint at view distance 2, so no two
/// `spread` destinations share a view chunk (mirrors `GEN_CONVOY_SPACING`).
const SPREAD_SPACING: i32 = 96;
/// Columns in the `spread` grid. 10×10 cells cover the 100-player cap.
const SPREAD_COLS: usize = 10;
/// Ticks between `waves` mass teleports: waves land at t=0, 100, 200, …
const WAVE_PERIOD: u32 = 100;

/// Resident (completed) chunk count in the overworld — the delivered side
/// of the chunk evidence pair.
pub fn resident(s: &TestServer) -> usize {
    s.server.overworld().world.chunks.len()
}

/// Chunks requested but not yet resident — the in-flight side.
pub fn loading(s: &TestServer) -> usize {
    s.server.overworld().world.loading.len()
}

fn player_name(i: usize) -> String {
    format!("Fleet{i:03}")
}

/// Number of distributed clusters for `n` players: groups of ≤25, at least
/// 3 when `n` allows, at most 8 (the OOM bound — see module docs).
fn group_count(n: usize) -> usize {
    n.div_ceil(25).clamp(3, 8).min(n)
}

/// Centre chunk of cluster `g` on the 8-chunk grid (see module docs).
fn cluster_chunk(g: usize) -> (i32, i32) {
    let col = (g % 4) as i32;
    let row = (g / 4) as i32;
    ((col - 1) * 8, row * 8 - 4)
}

/// Deterministic slot position (feet) of player `i` in its cluster:
/// 5×5 grid, 3-block spacing, around the centre chunk's middle block.
/// Group sizes are ≤25 for n ≤ 200, so slots stay inside the pad.
fn slot_pos(i: usize, n: usize) -> (f64, f64, f64) {
    let g_count = group_count(n);
    let (cx, cz) = cluster_chunk(i % g_count);
    let slot = i / g_count;
    let dx = ((slot % 5) as i32 - 2) * 3;
    let dz = ((slot / 5) as i32 - 2) * 3;
    (
        f64::from(cx * 16 + 8) + 0.5 + f64::from(dx),
        FEET_Y,
        f64::from(cz * 16 + 8) + 0.5 + f64::from(dz),
    )
}

/// (`spread`) Distinct destination of player `i`: a fixed `SPREAD_COLS`-
/// wide grid at `SPREAD_SPACING` in both axes, offset one cell east/south
/// of the origin pad so no destination lands on or in it. Independent of
/// fleet size: player `i` always gets cell `i`, and distinct cells are
/// ≥`SPREAD_SPACING` blocks apart (no shared position, chunk, or view).
fn spread_pos(i: usize) -> (f64, f64, f64) {
    let col = (i % SPREAD_COLS) as i32;
    let row = (i / SPREAD_COLS) as i32;
    (
        8.5 + f64::from(SPREAD_SPACING) * f64::from(col + 1),
        FEET_Y,
        8.5 + f64::from(SPREAD_SPACING) * f64::from(row + 1),
    )
}

/// First measured tick when every spread destination reached each stage.
/// `tracked` means the server sent the center chunk, not a client ACK.
#[cfg(feature = "fleet-profile")]
pub(super) struct SpreadProgress {
    pending: Vec<(i32, mc_data::math::ChunkPos)>,
    resident: Option<u32>,
    ticking: Option<u32>,
    tracked: Option<u32>,
}

#[cfg(feature = "fleet-profile")]
impl SpreadProgress {
    pub(super) fn new(s: &TestServer, n: usize) -> anyhow::Result<Self> {
        let mut pending = Vec::with_capacity(n);
        for i in 0..n {
            let id = s.server.find_player(&player_name(i))
                .ok_or_else(|| anyhow::anyhow!("spread player {i} missing"))?;
            let (x, _, z) = spread_pos(i);
            pending.push((
                id,
                mc_data::math::ChunkPos::new((x.floor() as i32) >> 4, (z.floor() as i32) >> 4),
            ));
        }
        Ok(Self { pending, resident: None, ticking: None, tracked: None })
    }

    pub(super) fn observe(&mut self, s: &TestServer, tick: u32) {
        if self.pending.is_empty() {
            return;
        }
        let world = &s.server.overworld().world;
        let mut resident = true;
        let mut ticking = true;
        self.pending.retain(|&(id, cp)| {
            if !world.is_loaded(cp) {
                resident = false;
                ticking = false;
                return true;
            }
            if !world.is_ticking(cp) {
                ticking = false;
                return true;
            }
            !s.server.players.players.get(&id).is_some_and(|p| p.is_chunk_tracked(cp))
        });
        if resident {
            self.resident.get_or_insert(tick);
        }
        if ticking {
            self.ticking.get_or_insert(tick);
        }
        if self.pending.is_empty() {
            self.tracked = Some(tick);
        }
    }

    pub(super) fn report(&self) -> serde_json::Value {
        serde_json::json!({
            "resident_tick": self.resident, "ticking_tick": self.ticking,
            "tracked_tick": self.tracked, "pending_centers": self.pending.len(),
        })
    }
}

/// (`waves`) Clustered-scatter destination of player `i` in wave `wave`:
/// the `slot_pos` 5×5-in-cluster layout, but cluster rows continue past
/// the wave-0 band (`rows_per_wave` rows per wave) instead of wrapping,
/// so successive waves land on disjoint cluster sets that never reuse an
/// earlier wave's slots. Wave 0 is exactly `slot_pos(i, n)`.
fn wave_pos(i: usize, n: usize, wave: u32) -> (f64, f64, f64) {
    let g_count = group_count(n);
    let g = i % g_count;
    let (col, row_in_wave) = ((g % 4) as i32, (g / 4) as i32);
    let rows_per_wave = ((g_count + 3) / 4) as i32;
    let row = row_in_wave + wave as i32 * rows_per_wave;
    let (cx, cz) = ((col - 1) * 8, row * 8 - 4);
    let slot = i / g_count;
    let dx = ((slot % 5) as i32 - 2) * 3;
    let dz = ((slot / 5) as i32 - 2) * 3;
    (
        f64::from(cx * 16 + 8) + 0.5 + f64::from(dx),
        FEET_Y,
        f64::from(cz * 16 + 8) + 0.5 + f64::from(dz),
    )
}

/// (`waves`) Wave index firing at tick `t`, if `t` is a wave boundary.
fn wave_at(t: u32) -> Option<u32> {
    (t % WAVE_PERIOD == 0).then_some(t / WAVE_PERIOD)
}

/// (`waves`) Wave index of the last teleport issued over `ticks` measured
/// ticks (`t` ran `0..ticks`), or `None` if no tick ran yet.
fn final_wave(ticks: u32) -> Option<u32> {
    ticks.checked_sub(1).map(|last| last / WAVE_PERIOD)
}

/// Dense origin slot for `scatter`/`spread`/`waves` stacked start: 16
/// columns of 2-block spacing around chunk (0,0)'s middle block; fits
/// in the origin pad.
fn origin_pos(i: usize) -> (f64, f64, f64) {
    let col = (i % 16) as i32 - 8;
    let row = (i / 16) as i32 - 7;
    (
        8.5 + f64::from(col) * 2.0,
        FEET_Y,
        8.5 + f64::from(row) * 2.0,
    )
}

/// (`gen`) Convoy + position of player `i` at frontier tick `t`.
fn gen_pos(i: usize, n: usize, t: u32) -> (f64, f64, f64) {
    let convoys = n.div_ceil(GEN_CONVOY).max(1);
    let convoy = i % convoys;
    let idx = i / convoys;
    let anchor_z =
        convoy as i32 * GEN_CONVOY_SPACING - ((convoys as i32 - 1) * GEN_CONVOY_SPACING) / 2;
    let z = anchor_z + (idx as i32 - 9) * 2;
    (8.5 + f64::from(t) * GEN_STEP, FEET_Y, f64::from(z) + 0.5)
}

fn fill(
    s: &mut TestServer,
    x0: i32,
    y0: i32,
    z0: i32,
    x1: i32,
    y1: i32,
    z1: i32,
    block: &str,
) -> anyhow::Result<()> {
    let out = s.cmd(&format!("fill {x0} {y0} {z0} {x1} {y1} {z1} {block}"));
    let low = out.to_ascii_lowercase();
    anyhow::ensure!(
        !low.contains("error") && !low.contains("unknown"),
        "fill {x0} {y0} {z0} {x1} {y1} {z1} {block} failed: {out}"
    );
    Ok(())
}

/// Bedrock y199 / stone y200 / cleared air 201..=204 over one rectangle.
fn platform(s: &mut TestServer, x0: i32, z0: i32, x1: i32, z1: i32) -> anyhow::Result<()> {
    fill(s, x0, 199, z0, x1, 199, z1, "minecraft:bedrock")?;
    fill(s, x0, 200, z0, x1, 200, z1, "minecraft:stone")?;
    fill(s, x0, 201, z0, x1, 204, z1, "minecraft:air")
}

fn forceload(s: &mut TestServer, x0: i32, z0: i32, x1: i32, z1: i32) -> anyhow::Result<()> {
    let out = s.cmd(&format!("forceload add {x0} {z0} {x1} {z1}"));
    let low = out.to_ascii_lowercase();
    anyhow::ensure!(
        !low.contains("error") && !low.contains("unknown"),
        "forceload {x0} {z0} {x1} {z1} failed: {out}"
    );
    Ok(())
}

/// Settled teleport for `prepare` (applies immediately via the test seam,
/// consumes no ticks; the client ACK races harmlessly behind it).
fn place(s: &mut TestServer, name: &str, pos: (f64, f64, f64)) {
    s.tp(name, pos.0, pos.1, pos.2);
}

/// Queued teleport for `step`: runs inside the next (measured) tick, so the
/// teleport + view recompute it triggers are timed, and chunk requests it
/// causes stream async. No tick, no ACK wait, no sync generation here.
fn queue_tp(s: &TestServer, name: &str, pos: (f64, f64, f64)) {
    s.queue_console(&format!(
        "tp {name} {name_x:.1} {name_y:.1} {name_z:.1}",
        name_x = pos.0,
        name_y = pos.1,
        name_z = pos.2
    ));
}

/// Place `n` players (`Fleet000`…) for `case` — see module docs for the
/// layouts. Runs before the measured window; may tick while ensuring
/// chunks/presence. Errors name the first missing player / failed command.
pub fn prepare(s: &mut beichen_testkit::TestServer, n: usize, case: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        matches!(case, "uhc" | "scatter" | "spread" | "waves" | "gen"),
        "terrain prepare: unknown case {case:?} (want uhc|scatter|spread|waves|gen)"
    );
    anyhow::ensure!(n >= 1, "terrain prepare: n must be >= 1, got {n}");

    // The dispatcher already waited for every player to load.
    for i in 0..n {
        let name = player_name(i);
        // Creative: gen players fall between frontier teleports, and nobody
        // should die to a fall or a stray mob during the measured window.
        s.cmd(&format!("gamemode creative {name}"));
    }

    match case {
        "uhc" => {
            let g_count = group_count(n);
            for g in 0..g_count {
                let (cx, cz) = cluster_chunk(g);
                let (bx, bz) = (cx * 16 + 8, cz * 16 + 8);
                // 3×3 chunks resident + pinned, then a 48×48 platform over
                // exactly those chunks for the walk patrols.
                s.ensure_chunks(BlockPos::new(bx, 200, bz), 1);
                platform(s, bx - 24, bz - 24, bx + 23, bz + 23)?;
                forceload(
                    s,
                    (cx - 1) * 16,
                    (cz - 1) * 16,
                    (cx + 1) * 16 + 15,
                    (cz + 1) * 16 + 15,
                )?;
            }
            for i in 0..n {
                place(s, &player_name(i), slot_pos(i, n));
            }
        }
        "scatter" | "spread" | "waves" => {
            // Origin pad (everyone stacked here until t==0).
            s.ensure_chunks(BlockPos::new(8, 200, 8), 1);
            platform(s, -8, -8, 24, 24)?;
            forceload(s, -16, -16, 31, 31)?;
            // No destination tickets before the scatter/spread/waves. Even
            // preloading one centre chunk can stall setup or mask the
            // actual cold-view cost, so destinations get no platform, no
            // forceload, and no synchronous chunk ensure here.
            for i in 0..n {
                place(s, &player_name(i), origin_pos(i));
            }
        }
        "gen" => {
            // No ensures/fills: the frontier area must stay ungenerated.
            // Creative players tolerate falling to the surface between
            // teleports; settled placement only fixes the start frontier.
            for i in 0..n {
                place(s, &player_name(i), gen_pos(i, n, 0));
            }
        }
        _ => unreachable!("case validated above"),
    }
    Ok(())
}

/// Count only players who actually reached the requested destination, not
/// console commands issued. Check outside the measured interval.
pub fn verify_destinations(s: &TestServer, n: usize, case: &str, ticks: u32) -> anyhow::Result<()> {
    for i in 0..n {
        let (x, _, z) = match case {
            "scatter" => slot_pos(i, n),
            "spread" => {
                if ticks == 0 {
                    origin_pos(i)
                } else {
                    spread_pos(i)
                }
            }
            "waves" => match final_wave(ticks) {
                Some(wave) => wave_pos(i, n, wave),
                None => origin_pos(i),
            },
            "gen" => gen_pos(i, n, ticks - 1),
            _ => return Ok(()),
        };
        let p = s.player(&player_name(i));
        anyhow::ensure!(
            (p.pos.x - x).abs() < 0.01 && (p.pos.z - z).abs() < 0.01,
            "{case}: player {i} did not reach ({x}, {z}), pos={:?}",
            p.pos
        );
    }
    Ok(())
}

/// Advance the workload one measured tick; returns how many players were
/// walked/teleported this tick (see module docs for the per-case meaning).
/// Never ticks the server and never forces chunk generation.
pub fn step(
    s: &mut beichen_testkit::TestServer,
    n: usize,
    case: &str,
    t: u32,
) -> anyhow::Result<usize> {
    anyhow::ensure!(
        matches!(case, "uhc" | "scatter" | "spread" | "waves" | "gen"),
        "terrain step: unknown case {case:?} (want uhc|scatter|spread|waves|gen)"
    );
    anyhow::ensure!(n >= 1, "terrain step: n must be >= 1, got {n}");

    match case {
        "uhc" => Ok(0),
        "scatter" => {
            if t != 0 {
                return Ok(0);
            }
            // Mass simultaneous scatter: every teleport queued before the
            // tick, so the whole fleet lands (and its views re-ticket) in
            // one measured tick. Destination chunks load asynchronously.
            for i in 0..n {
                let name = player_name(i);
                anyhow::ensure!(
                    s.server.find_player(&name).is_some(),
                    "terrain step scatter: player {name} not present"
                );
                queue_tp(s, &name, slot_pos(i, n));
            }
            Ok(n)
        }
        "spread" => {
            if t != 0 {
                return Ok(0);
            }
            // Same one-tick mass teleport as `scatter`, but each player
            // gets its own grid cell: no shared destination chunk or view.
            // Destination chunks load asynchronously (no sync ticket here).
            for i in 0..n {
                let name = player_name(i);
                anyhow::ensure!(
                    s.server.find_player(&name).is_some(),
                    "terrain step spread: player {name} not present"
                );
                queue_tp(s, &name, spread_pos(i));
            }
            Ok(n)
        }
        "waves" => {
            // Repeated clustered scatter: at each wave boundary the whole
            // fleet re-teleports to that wave's disjoint cluster set in
            // one measured tick. Other ticks issue nothing.
            let Some(wave) = wave_at(t) else {
                return Ok(0);
            };
            for i in 0..n {
                let name = player_name(i);
                anyhow::ensure!(
                    s.server.find_player(&name).is_some(),
                    "terrain step waves: player {name} not present"
                );
                queue_tp(s, &name, wave_pos(i, n, wave));
            }
            Ok(n)
        }
        "gen" => {
            // Frontier sweep: teleport every player GEN_STEP blocks further
            // into ungenerated terrain. The new view chunks are requested
            // by the normal ticket/stream path inside the tick and filled
            // by worldgen workers — nothing here generates synchronously.
            for i in 0..n {
                let name = player_name(i);
                anyhow::ensure!(
                    s.server.find_player(&name).is_some(),
                    "terrain step gen: player {name} not present"
                );
                queue_tp(s, &name, gen_pos(i, n, t));
            }
            Ok(n)
        }
        _ => unreachable!("case validated above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn xz(pos: (f64, f64, f64)) -> (i64, i64) {
        // Positions are exact .5 fractions; scale to integers to compare.
        ((pos.0 * 2.0) as i64, (pos.2 * 2.0) as i64)
    }

    #[test]
    fn spread_cells_are_distinct_and_non_overlapping() {
        // Every fleet size up to (and past) the cap: no two destinations
        // coincide, and the closest pair is still a full grid spacing
        // apart in at least one axis (disjoint chunks and views).
        for n in [1usize, 2, 10, 11, 99, 100, 101] {
            let cells: Vec<_> = (0..n).map(|i| xz(spread_pos(i))).collect();
            let unique: HashSet<_> = cells.iter().copied().collect();
            assert_eq!(unique.len(), n, "n={n}: duplicate spread cell");
            for (a, b) in cells.iter().zip(&cells[1..]) {
                // Adjacent indices share a row (dx=spacing) or wrap rows.
                let dx = (a.0 - b.0).abs();
                let dz = (a.1 - b.1).abs();
                assert!(
                    dx == 2 * i64::from(SPREAD_SPACING) || dz >= 2 * i64::from(SPREAD_SPACING),
                    "n={n}: neighbouring cells {a:?} {b:?} closer than one spacing"
                );
            }
            for i in 0..n {
                for j in i + 1..n {
                    let (ax, _, az) = spread_pos(i);
                    let (bx, _, bz) = spread_pos(j);
                    assert!(
                        (ax - bx).abs() >= f64::from(SPREAD_SPACING)
                            || (az - bz).abs() >= f64::from(SPREAD_SPACING),
                        "n={n}: cells {i} and {j} overlap"
                    );
                }
            }
        }
    }

    #[test]
    fn spread_grid_edges_and_origin_clearance() {
        assert_eq!(spread_pos(0), (104.5, FEET_Y, 104.5));
        assert_eq!(spread_pos(9), (968.5, FEET_Y, 104.5), "last column, row 0");
        assert_eq!(spread_pos(10), (104.5, FEET_Y, 200.5), "wraps to row 1");
        assert_eq!(spread_pos(99), (968.5, FEET_Y, 968.5), "cap corner (100th)");
        // The 101st player continues to a fresh row rather than colliding.
        assert_eq!(spread_pos(100), (104.5, FEET_Y, 1064.5));
        // No destination sits on the origin pad (x,z in -8..=24).
        for i in 0..100 {
            let (x, _, z) = spread_pos(i);
            assert!(
                x > 24.0 && z > 24.0,
                "cell {i} inside origin pad: ({x}, {z})"
            );
        }
        // No two destinations share a chunk.
        let chunks: HashSet<_> = (0..100)
            .map(|i| {
                let (x, _, z) = spread_pos(i);
                ((x / 16.0).floor() as i32, (z / 16.0).floor() as i32)
            })
            .collect();
        assert_eq!(chunks.len(), 100);
    }

    #[test]
    fn wave_zero_matches_clustered_scatter() {
        for n in [1usize, 3, 25, 50, 100] {
            for i in 0..n {
                assert_eq!(wave_pos(i, n, 0), slot_pos(i, n), "n={n} i={i}");
            }
        }
    }

    #[test]
    fn waves_are_disjoint_and_distinct_within_a_wave() {
        for n in [1usize, 3, 25, 100] {
            let mut seen: HashSet<(i64, i64)> = HashSet::new();
            for wave in 0..4u32 {
                let cells: HashSet<_> = (0..n).map(|i| xz(wave_pos(i, n, wave))).collect();
                assert_eq!(cells.len(), n, "n={n} wave={wave}: duplicate slot");
                for cell in &cells {
                    assert!(
                        seen.insert(*cell),
                        "n={n} wave={wave}: cell {cell:?} reused by an earlier wave"
                    );
                }
            }
        }
    }

    #[test]
    fn wave_boundaries_and_final_wave_edges() {
        assert_eq!(wave_at(0), Some(0));
        assert_eq!(wave_at(1), None);
        assert_eq!(wave_at(99), None);
        assert_eq!(wave_at(100), Some(1));
        assert_eq!(wave_at(101), None);
        assert_eq!(wave_at(200), Some(2));

        assert_eq!(final_wave(0), None, "no measured tick ran");
        assert_eq!(final_wave(1), Some(0));
        assert_eq!(final_wave(100), Some(0), "only t=0 fired");
        assert_eq!(final_wave(101), Some(1));
        assert_eq!(final_wave(200), Some(1));
        assert_eq!(final_wave(201), Some(2));
        assert_eq!(final_wave(250), Some(2));
    }
}
