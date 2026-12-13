//! Server side of the `flight` fleet scenario: fast spectator flight over
//! the real TCP client -> proxy -> engine path (the translated/native
//! counterpart of the in-process diagnostic in `examples/flight.rs`).
//!
//! Layout: flyer `i` starts settled at `start_pos(i, view)` on its own
//! lane (lanes are `(2*view+3)` chunks apart, so no two flyers' views can
//! share a chunk), in spectator mode at y=220. It holds still through
//! join and warmup (the client starts moving only on `START`), flies the
//! out-and-back route the client drives, then holds at the start point.
//! The measured window is ticked by the dispatcher exactly like every
//! other case; this module adds the pre-`START` placement, the
//! end-of-window missing-chunk snapshot, a bounded post-window drain
//! (catch-up) and the returned-to-start verification. Chunk load/send
//! rates and view/sim distances are applied by the dispatcher from the
//! environment before any client joins (see `fleet.rs`), so comparing
//! rate profiles is a pure env change between runs.
//!
//! Delivery evidence here is exact: a chunk counts as delivered only
//! when the server's own sender marks it `seen` for that player (sent
//! and not forgotten). The client-side held-set in its `STOP` JSON is
//! the independent cross-check.

use beichen_testkit::TestServer;
use mc_data::math::ChunkPos;
use std::time::{Duration, Instant};

/// Cruise altitude (feet), matching `examples/flight.rs`: high above
/// terrain so flight never collides with the world it is loading.
pub const FLY_Y: f64 = 220.0;
/// Route start x for every lane.
pub const START_X: f64 = 0.5;

fn player_name(i: usize) -> String {
    format!("Fleet{i:03}")
}

/// Lane spacing in blocks: the full view width `(2*view+1)` chunks plus
/// the sender's extra edge column on each side, so lanes never share a
/// view chunk at the configured view distance.
fn lane_spacing(view: i32) -> f64 {
    f64::from((2 * view + 3) * 16)
}

/// Settled route start (feet) of flyer `i`: x=0.5, z on its own lane.
pub fn start_pos(i: usize, view: i32) -> (f64, f64, f64) {
    (START_X, FLY_Y, 0.5 + f64::from(i as i32) * lane_spacing(view))
}

/// Place `n` flyers in spectator mode on their lanes. Runs before the
/// measured window; the initial view fills through the normal
/// join/warmup ticket path (no synchronous chunk ensures, so the
/// measured flight starts from a settled but naturally loaded view).
pub fn prepare(s: &mut TestServer, n: usize, view: i32) -> anyhow::Result<()> {
    anyhow::ensure!(n >= 1, "flight prepare: n must be >= 1, got {n}");
    anyhow::ensure!(view >= 2, "flight prepare: view must be >= 2, got {view}");
    for i in 0..n {
        let name = player_name(i);
        let out = s.cmd(&format!("gamemode spectator {name}"));
        let low = out.to_ascii_lowercase();
        anyhow::ensure!(
            !low.contains("error") && !low.contains("unknown"),
            "flight prepare: gamemode spectator {name} failed: {out}"
        );
        let (x, y, z) = start_pos(i, view);
        s.tp(&name, x, y, z);
    }
    Ok(())
}

/// Missing-chunk snapshot over every flyer's tracked view, split the
/// same way `examples/flight.rs` splits it: ready-but-unsent (resident
/// and sendable, still queued behind the send rate / batch ACKs) versus
/// still loading (not yet sendable). `seen` is the delivered side.
pub fn missing_stats(s: &TestServer, n: usize, view: i32) -> serde_json::Value {
    let world = &s.server.overworld().world;
    let (mut total, mut seen, mut ready_unsent, mut still_loading, mut pending_loads) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    for i in 0..n {
        let p = s.player(&player_name(i));
        pending_loads += p.chunk_sender.pending_loads.len() as u64;
        let sender_seen = &p.chunk_sender;
        p.view.for_each(|pos: ChunkPos| {
            total += 1;
            if sender_seen.seen.contains(&pos) {
                seen += 1;
            } else if world.is_sendable(pos) {
                ready_unsent += 1;
            } else {
                still_loading += 1;
            }
        });
    }
    serde_json::json!({
        "players": n,
        "view_distance": view,
        "view_chunks": total,
        "seen": seen,
        "missing": total - seen,
        "ready_unsent": ready_unsent,
        "still_loading": still_loading,
        "pending_loads": pending_loads,
    })
}

fn view_complete(s: &TestServer, n: usize) -> bool {
    (0..n).all(|i| {
        let p = s.player(&player_name(i));
        let mut complete = true;
        p.view.for_each(|pos: ChunkPos| {
            complete &= p.chunk_sender.seen.contains(&pos);
        });
        complete
    })
}

/// Tick (paced like the measured loop) until every flyer's view is fully
/// delivered or `cap_ticks` runs out. Clients stay connected and keep
/// ACKing batches, so this is the genuine catch-up phase: it starts
/// only after the measured window ends, so its ticks never enter the
/// reported tick percentiles. Returns `(ticks_used, complete)`.
pub fn drain(s: &mut TestServer, n: usize, cap_ticks: u32, period: Duration) -> (u32, bool) {
    let mut used = 0u32;
    while used < cap_ticks && !view_complete(s, n) {
        let t0 = Instant::now();
        s.tick();
        used += 1;
        if let Some(remaining) = period.checked_sub(t0.elapsed()) {
            std::thread::sleep(remaining);
        }
    }
    (used, view_complete(s, n))
}

/// Every flyer must be back at its route start (the client flies the
/// return leg to the exact start point, then holds). A flyer found
/// mid-route means the measured window ended before the route finished
/// (raise the tick count or lower `BEICHEN_FLEET_FLIGHT_LEGS_TICKS`) —
/// the failure names the first offender and its actual position.
pub fn verify_return(s: &TestServer, n: usize, view: i32) -> anyhow::Result<()> {
    for i in 0..n {
        let (x, y, z) = start_pos(i, view);
        let p = s.player(&player_name(i));
        anyhow::ensure!(
            (p.pos.x - x).abs() < 0.01 && (p.pos.y - y).abs() < 0.01 && (p.pos.z - z).abs() < 0.01,
            "flight: flyer {i} not back at start ({x}, {y}, {z}), pos=({:.3}, {:.3}, {:.3}); \
             if it is mid-route the measured window was too short for the configured legs",
            p.pos.x,
            p.pos.y,
            p.pos.z
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanes_are_disjoint_at_flight_view() {
        // View 9: lanes (2*9+3)*16 = 336 blocks apart, wider than the
        // 19-chunk (304-block) view plus edge columns on both sides.
        assert_eq!(lane_spacing(9), 336.0);
        for i in 0..8 {
            let (_, _, z0) = start_pos(i, 9);
            let (_, _, z1) = start_pos(i + 1, 9);
            assert_eq!(z1 - z0, 336.0, "lane {i} spacing");
            // No shared chunk row between neighbouring lane centres.
            assert!((z0 / 16.0).floor() + 10.0 < (z1 / 16.0).floor() - 10.0,
                "lane {i} views overlap");
        }
        assert_eq!(start_pos(0, 9), (0.5, 220.0, 0.5));
        assert_eq!(start_pos(1, 9), (0.5, 220.0, 336.5));
    }
}
