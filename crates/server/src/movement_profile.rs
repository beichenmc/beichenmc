//! Movement/events subphase timers for the fleet-bench perf gate.
//!
//! Counters live in fixed thread-local slots (no hashing, no allocation on
//! the measured path). They accumulate on whichever thread runs the timed
//! code — in production the single 20 TPS tick thread — so [`take`] must be
//! called on that same thread to see the tick thread's totals; it returns
//! `(name, calls, cumulative_ns)` per slot and resets every slot it reports.

/// Slot indices into the fixed counter array / [`NAMES`].
pub const DECODE: usize = 0;
pub const PUMP_TOTAL: usize = 1;
pub const TICK_BATCH: usize = 2;
pub const MOVE_TOTAL: usize = 3;
pub const GATE: usize = 4;
pub const PHYSICS_COLLIDE: usize = 5;
pub const PHYSICS_VALIDATE: usize = 6;
pub const FLUIDS: usize = 7;
pub const EFFECTS_STEP: usize = 8;
pub const MOVE_STATS: usize = 9;
pub const CHUNK_CROSS: usize = 10;
pub const ANTICHEAT: usize = 11;
pub const TICK_PHYSICS: usize = 12;

/// Number of fixed slots.
pub const SLOTS_N: usize = 13;

// Slot meanings, in index order:
// - `decode`: `ServerboundPlay::decode` in `Server::route_packet` (all play
//   packets; the fleet bench is overwhelmingly move packets).
// - `pump_total`: whole `Server::pump_events` drain, incl. the tick-batch
//   flush and profiler-viewer drain at its tail.
// - `tick_batch`: `Server::flush_tick_batch` body after the empty check
//   (the host `on_tick_batch` call plus rollback teleports).
// - `move_total`: whole `play::move_player`, every early return included
//   (the guard drops as the function returns).
// - `gate`: `move_player` validation before physics — invalid/second-pos/
//   awaiting/rider/moved-too-quickly checks, the `MoveAllowed` event gate,
//   and the `pose_at` trial-pose computation.
// - `physics_collide`: entity-collider gather + sneak backoff + the
//   `mc_physics::collide` swept-box pass.
// - `physics_validate`: `validate_move` residual + `collides_with_anything_new`
//   + the lazy `box_collides` old-box probe (fail-only path).
// - `fluids`: accepted-move fluid/cobweb/climbable scan
//   (`scan_player_fluid_and_cobweb` and friends) plus the gated
//   `no_blocks_around_player` flight check.
// - `effects_step`: the `Entity.move` side-effect tail — HIT_GROUND/STEP/
//   SPLASH/FLAP/SWIM game events, `step_movement_deferred`, step sounds.
// - `move_stats`: `checkMovementStatistics` exhaustion block (feet/eye
//   fluid re-reads + `cause_exhaustion`).
// - `chunk_cross`: `check_move_tracking`/`check_chunk_crossing` tracker
//   dirty-marking (timed inside `server.rs`) plus block-crossing
//   `waypoints::on_move` (timed at the call site in `play.rs`).
// - `anticheat`: `anticheat_bridge::check_move` only.
// - `tick_physics`: `Server::player_do_tick_physics` (server-side gravity/
//   friction/vertical collide per player per tick; the bot path when no
//   client move packet drives the player).
#[cfg(feature = "fleet-profile")]
static NAMES: [&str; SLOTS_N] = [
    "decode",
    "pump_total",
    "tick_batch",
    "move_total",
    "gate",
    "physics_collide",
    "physics_validate",
    "fluids",
    "effects_step",
    "move_stats",
    "chunk_cross",
    "anticheat",
    "tick_physics",
];

#[cfg(feature = "fleet-profile")]
thread_local! {
    static SLOTS: [std::cell::Cell<(u64, u64)>; SLOTS_N] =
        const { [const { std::cell::Cell::new((0, 0)) }; SLOTS_N] };
}

#[cfg(feature = "fleet-profile")]
fn record(slot: usize, start: std::time::Instant) {
    let ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    SLOTS.with(|s| {
        let (calls, elapsed) = s[slot].get();
        s[slot].set((calls + 1, elapsed + ns));
    });
}

/// RAII subphase timer. Construct at phase entry; it records into its slot
/// on drop (function exit, `return`, or explicit [`Guard::stop`]), so early
/// returns inside the phase are still timed. With `fleet-profile` off this
/// is a zero-size no-op and the call sites compile away.
pub struct Guard {
    #[cfg(feature = "fleet-profile")]
    slot: usize,
    #[cfg(feature = "fleet-profile")]
    start: std::time::Instant,
    #[cfg(not(feature = "fleet-profile"))]
    _off: (),
}

impl Guard {
    #[inline(always)]
    pub fn new(slot: usize) -> Self {
        #[cfg(feature = "fleet-profile")]
        {
            Self {
                slot,
                start: std::time::Instant::now(),
            }
        }
        #[cfg(not(feature = "fleet-profile"))]
        {
            let _ = slot;
            Self { _off: () }
        }
    }

    /// Record the phase now instead of at drop.
    #[inline(always)]
    pub fn stop(self) {
        drop(self);
    }
}

#[cfg(feature = "fleet-profile")]
impl Drop for Guard {
    fn drop(&mut self) {
        record(self.slot, self.start);
    }
}

/// Drain every slot: returns `(name, calls, cumulative_wall_ns)` in slot
/// order and resets all counters. Call on the tick thread (the thread the
/// guards ran on); other threads see only their own zeros.
#[cfg(feature = "fleet-profile")]
pub fn take() -> Vec<(&'static str, u64, u64)> {
    SLOTS.with(|s| {
        NAMES
            .iter()
            .zip(s.iter())
            .map(|(&name, slot)| {
                let (calls, ns) = slot.take();
                (name, calls, ns)
            })
            .collect()
    })
}
