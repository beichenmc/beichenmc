//! `pvp` fleet scenario: paired players in legit melee range on the
//! preloaded spawn platform, trading real melee hits.
//!
//! Layout: players are paired by index — (Fleet000, Fleet001), (Fleet002,
//! Fleet003), … — partners 1.6 blocks apart on [`TestServer::setup_platform`]'s
//! flat stone platform (feet at y = 201, x/z in -15..=15), facing each other,
//! grounded, survival, full health/food. The grid (8 columns × 16 rows)
//! holds up to 128 pairs, so every fleet size up to N = 200 fits on the
//! platform the server already preloads at spawn.
//!
//! Swing cadence: a pair swings on the ticks where `(t + pair) %
//! SWING_PERIOD_TICKS == 0`, both directions, Attack-then-Punch through
//! `beichen_server::gameplay::combat::{handle_attack, handle_punch}` — the
//! exact handlers the Attack/Punch packets dispatch to. 12 ticks clears
//! both the full attack-strength recharge (fist delay 5 ticks) and the
//! damage invulnerability window (cooldown is written as 20 and swallows
//! weaker-or-equal hits while it is above 10), so each counted swing is a
//! legit full-strength hit instead of a spam tick the victim's
//! invulnerability window absorbs. Staggering by pair index spreads the
//! swings evenly across ticks instead of spiking every 12th tick.
//!
//! `step_with_profile` runs no server ticks and sends no packets of its own: before a
//! pair's swing it re-pins both players to their prepare spots (undoing any
//! knockback drift from the tick the dispatcher ran in between), zeroes
//! their velocity, grounds them, faces them at each other, and tops their
//! health back to full so nobody dies during the load. It then measures
//! each victim's health around `handle_attack` and returns the number of
//! swings that dealt positive damage — evidence from the server's own
//! health values, never a count of swings issued.
//!
//! It also holds one `beichen_net::defer_flushes()` scope for the whole
//! step (never one per pair) and drops it before returning: in
//! production `Server::tick` defers flushes for the whole tick and
//! flushes once at tick end, but this step runs before `s.tick()`, so
//! without the scope every attack/punch frame would wake its writer
//! immediately, per event. The scope batches this pre-tick traffic the
//! same way and flushes it once, before `s.tick()` opens its own tick
//! scope. The flush lands in the step's total (its residual, see
//! [`StepProfile`]), not in the sustain/handler brackets.
//!
//! Requirements: `prepare` runs after every player has entered play and
//! finished client loading (the dispatcher guarantees this), so the
//! teleports it issues are settled before the measured window. Names are
//! exactly `Fleet{i:03}` (zero-based) for `i in 0..n`; an odd `n` leaves
//! the last player unpaired on the platform.

use anyhow::{Result, ensure};
use beichen_server::gameplay::combat;
use mc_data::math::Vec3;
use std::time::Instant;

/// Feet height on `setup_platform`'s stone layer (y = 200).
const FEET_Y: f64 = 201.0;
/// Partner separation along +x: inside legit interaction range (3.0) with
/// margin, outside the overlapping-hitboxes case.
const PARTNER_DX: f64 = 1.6;
/// Platform grid: pair columns step 4 blocks in x (a pair spans 1.6), rows
/// step 2 blocks in z across the -15..=15 platform.
const GRID_COLS: usize = 8;
const GRID_X0: f64 = -14.0;
const GRID_PITCH_X: f64 = 4.0;
const GRID_Z0: f64 = -14.5;
const GRID_PITCH_Z: f64 = 2.0;
const MAX_PAIRS: usize = 128;
/// See the module docs: past the invulnerability window (>10 of 20) and the
/// fist's 5-tick full-strength recharge.
const SWING_PERIOD_TICKS: u32 = 12;
const MAX_HEALTH: f32 = 20.0;

fn player_name(i: usize) -> String {
    format!("Fleet{i:03}")
}

/// The west partner's spot for `pair`, and the east partner's (+x).
/// Returns `(west_x, east_x, z)`; feet y is always [`FEET_Y`].
fn pair_spots(pair: usize) -> Result<(f64, f64, f64)> {
    ensure!(
        pair < MAX_PAIRS,
        "pvp pair {pair} exceeds the platform grid ({MAX_PAIRS} pairs)"
    );
    let col = pair % GRID_COLS;
    let row = pair / GRID_COLS;
    let west_x = GRID_X0 + GRID_PITCH_X * col as f64;
    let z = GRID_Z0 + GRID_PITCH_Z * row as f64;
    Ok((west_x, west_x + PARTNER_DX, z))
}

/// Yaw facing along +x is -90 (east); facing -x is +90 (west) — the
/// convention the combat tests use for a target standing at +x.
fn yaw_facing(partner_east: bool) -> f32 {
    if partner_east { -90.0 } else { 90.0 }
}

/// Build the platform, place every player in its pair spot grounded and
/// facing its partner (the unpaired last player of an odd `n` stands alone
/// where its partner would be), survival, full health and food.
pub fn prepare(s: &mut beichen_testkit::TestServer, n: usize) -> Result<()> {
    ensure!(n >= 2, "pvp needs at least 2 players, got {n}");
    let pairs = n / 2;
    ensure!(
        pairs <= MAX_PAIRS,
        "pvp pairs {pairs} exceeds the platform grid ({MAX_PAIRS} pairs)"
    );
    // Fail fast, before building anything: every named player must already
    // be in play. `health` answers NaN for an absent player instead of
    // panicking like the eid/player accessors.
    for i in 0..n {
        let name = player_name(i);
        ensure!(
            s.health(&name).is_finite(),
            "pvp player {name} is not in play yet"
        );
    }

    s.setup_platform();
    // Nothing else may hurt or shove the fixtures while they swing.
    s.cmd("gamerule spawn_mobs false");

    for i in 0..n {
        let name = player_name(i);
        let (west_x, east_x, z) = pair_spots(i / 2)?;
        let east = i % 2 == 1;
        let x = if east { east_x } else { west_x };
        s.tp(&name, x, FEET_Y, z);
        let p = s.player_mut(&name);
        p.gamemode = beichen_player::GAMEMODE_SURVIVAL;
        p.on_ground = true;
        p.delta = Vec3::default();
        p.x_rot = 0.0;
        p.y_rot = yaw_facing(east);
        p.health = MAX_HEALTH;
        s.set_food(&name, 20, 20.0);

        // The settle applied the teleport server-side; confirm the player
        // really stands in its spot before trusting the pairing.
        let pos = s.player(&name).pos;
        ensure!(
            (pos.x - x).abs() < 0.01 && (pos.y - FEET_Y).abs() < 0.01 && (pos.z - z).abs() < 0.01,
            "pvp player {name} landed at ({}, {}, {}), expected ({x}, {FEET_Y}, {z})",
            pos.x,
            pos.y,
            pos.z
        );
    }
    Ok(())
}

/// Per-call `step_with_profile` bracket timings (opt-in; all zero when profiling is off).
/// Wall is monotonic time; CPU is the calling thread's on-CPU time
/// (`beichen_profiler::thread_cpu_ns`, `CLOCK_THREAD_CPUTIME_ID`), so
/// wall minus CPU inside a segment is time that thread spent off-CPU
/// (blocked or descheduled), not running either segment. The residual is
/// whatever the bracketed sustain/repin and handler segments do not cover:
/// skipped-pair iteration, name/`pair_spots` lookups, the entry/exit
/// checks, and the once-per-step deferred flush dropped after the last
/// handler bracket (see the module docs). Segments are disjoint
/// sub-intervals of the total on one thread,
/// so each residual saturates at zero rather than wrapping if a clock read
/// ever disagreed.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepProfile {
    pub sustain_wall_ns: u64,
    pub handler_wall_ns: u64,
    pub total_wall_ns: u64,
    pub sustain_cpu_ns: u64,
    pub handler_cpu_ns: u64,
    pub total_cpu_ns: u64,
}

impl StepProfile {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn residual_wall_ns(&self) -> u64 {
        self.total_wall_ns
            .saturating_sub(self.sustain_wall_ns.saturating_add(self.handler_wall_ns))
    }

    pub fn residual_cpu_ns(&self) -> u64 {
        self.total_cpu_ns
            .saturating_sub(self.sustain_cpu_ns.saturating_add(self.handler_cpu_ns))
    }
}

/// Segment clock marks: no clock is read at all when profiling is off.
fn segment_start(profiling: bool) -> (Option<Instant>, u64) {
    if profiling {
        (Some(Instant::now()), beichen_profiler::thread_cpu_ns())
    } else {
        (None, 0)
    }
}

/// One swing exchange per pair whose turn this tick is: re-pin, sustain,
/// then each partner attacks the other through the real packet handlers.
/// Returns how many swings dealt positive damage, measured as each
/// victim's health drop across `handle_attack`.
///
/// Opt-in bracket timings go into a caller-owned (reusable, never
/// allocated per call) [`StepProfile`]; with `None` no clock is read.
///
/// One deferred-flush scope spans the whole step and is dropped
/// (flushing once) before the total is taken, so the flush cost is in
/// the reported wall/CPU totals. On an early `?` exit the scope's
/// `Drop` flushes instead, so no deferred frames leak past this call.
pub fn step_with_profile(
    s: &mut beichen_testkit::TestServer,
    n: usize,
    t: u32,
    profile: Option<&mut StepProfile>,
) -> Result<usize> {
    // One scope for the whole step (see module docs), not one per pair:
    // every pair's attack/punch frames batch into one writer wake per
    // connection, flushed by the drop before the total below — or by
    // RAII on an early `?` exit, never leaked into the next `s.tick()`.
    let flush_scope = beichen_net::defer_flushes();
    let profiling = profile.is_some();
    let mut prof = profile;
    if let Some(p) = prof.as_deref_mut() {
        p.clear();
    }
    let step_start = segment_start(profiling);
    ensure!(n >= 2, "pvp needs at least 2 players, got {n}");
    let pairs = n / 2;
    let mut damaging_hits = 0usize;

    for pair in 0..pairs {
        if (t as usize + pair) % SWING_PERIOD_TICKS as usize != 0 {
            continue;
        }
        let a_idx = 2 * pair;
        let names = [player_name(a_idx), player_name(a_idx + 1)];
        let (west_x, east_x, z) = pair_spots(pair)?;

        // Sustain first (a death here means something else is hurting the
        // fixtures — fail loudly instead of counting a corpse's swings),
        // then re-pin both partners to their grounded prepare spots.
        let seg_start = segment_start(profiling);
        for (side, name) in names.iter().enumerate() {
            let health = s.health(name);
            ensure!(
                health.is_finite(),
                "pvp player {name} left play during the run"
            );
            ensure!(
                health > 0.0,
                "pvp player {name} died despite health sustain (health {health})"
            );
            let x = if side == 1 { east_x } else { west_x };
            let p = s.player_mut(name);
            if p.health < MAX_HEALTH {
                p.health = MAX_HEALTH;
            }
            p.pos = Vec3::new(x, FEET_Y, z);
            p.delta = Vec3::default();
            p.on_ground = true;
            p.x_rot = 0.0;
            p.y_rot = yaw_facing(side == 1);
        }
        if let Some(p) = prof.as_deref_mut() {
            if let Some(t0) = seg_start.0 {
                p.sustain_wall_ns += t0.elapsed().as_nanos() as u64;
            }
            p.sustain_cpu_ns += beichen_profiler::thread_cpu_ns().saturating_sub(seg_start.1);
        }

        let seg_start = segment_start(profiling);
        let eids = [s.eid(&names[0]), s.eid(&names[1])];
        for dir in 0..2 {
            let (attacker, victim) = (eids[dir], eids[1 - dir]);
            let victim_name = &names[1 - dir];
            let before = s.health(victim_name);
            // Attack, then Punch — the vanilla client's order; `handle_attack`
            // is the handler the Attack packet reaches after its range and
            // loaded/spectator gates, and Punch replays the swing animation
            // and resets the attack-strength ticker.
            combat::handle_attack(&mut s.server, attacker, victim);
            combat::handle_punch(&mut s.server, attacker);
            if s.health(victim_name) < before {
                damaging_hits += 1;
            }
        }
        if let Some(p) = prof.as_deref_mut() {
            if let Some(t0) = seg_start.0 {
                p.handler_wall_ns += t0.elapsed().as_nanos() as u64;
            }
            p.handler_cpu_ns += beichen_profiler::thread_cpu_ns().saturating_sub(seg_start.1);
        }
    }
    // Drop before totalling so the flush cost is inside
    // total_wall/total_cpu (hence the residual), not after return.
    drop(flush_scope);
    if let Some(p) = prof.as_deref_mut() {
        if let Some(t0) = step_start.0 {
            p.total_wall_ns = t0.elapsed().as_nanos() as u64;
        }
        p.total_cpu_ns = beichen_profiler::thread_cpu_ns().saturating_sub(step_start.1);
    }
    Ok(damaging_hits)
}

#[cfg(test)]
mod tests {
    use super::StepProfile;

    #[test]
    fn residual_is_total_minus_bracketed_segments() {
        let p = StepProfile {
            sustain_wall_ns: 30,
            handler_wall_ns: 50,
            total_wall_ns: 100,
            sustain_cpu_ns: 20,
            handler_cpu_ns: 40,
            total_cpu_ns: 90,
        };
        assert_eq!(p.residual_wall_ns(), 20);
        assert_eq!(p.residual_cpu_ns(), 30);
    }

    #[test]
    fn residual_saturates_when_segments_cover_total() {
        let exact = StepProfile {
            sustain_wall_ns: 40,
            handler_wall_ns: 60,
            total_wall_ns: 100,
            ..StepProfile::default()
        };
        assert_eq!(exact.residual_wall_ns(), 0);
        let over = StepProfile {
            sustain_wall_ns: 80,
            handler_wall_ns: 80,
            total_wall_ns: 100,
            sustain_cpu_ns: u64::MAX,
            handler_cpu_ns: 1,
            total_cpu_ns: 10,
        };
        assert_eq!(over.residual_wall_ns(), 0);
        assert_eq!(over.residual_cpu_ns(), 0);
        assert_eq!(StepProfile::default().residual_wall_ns(), 0);
    }
}
