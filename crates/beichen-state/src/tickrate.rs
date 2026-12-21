//! `ServerTickRateManager` + `TickRateManager` — the `/tick` controller
//! (`TickRateManager`,
//! `ServerTickRateManager`).
//!
//! Two halves:
//! * the *pace* ([`pace_nanos`]) the tick loop sleeps against — the target
//!   tick rate in nanoseconds per tick, `1e9 / tickrate` rounded like
//!   `TickRateManager.setTickRate` (`TickRateManager`);
//! * *freeze* / *step* / *sprint*, which decide whether a tick runs its game
//!   elements at all and whether the loop waits between ticks.
//!
//! The default state (`tickrate = 20`, not frozen, not stepping, not
//! sprinting) must be byte-identical to the pre-`/tick` loop: `runs_normally`
//! is true, `pace_nanos` is 50 ms and `check_should_sprint_this_tick` returns
//! false, so the pacing code takes the same branch it always did.

use std::time::Duration;

use mc_protocol::packets::play_clientbound_ui as up;

use crate::domains::{PlayerSet, ServerCore, WorldSet};

/// `TimeUtil.NANOSECONDS_PER_SECOND` (`TimeUtil`).
pub const NANOS_PER_SECOND: f64 = 1_000_000_000.0;
/// `TimeUtil.MILLISECONDS_PER_SECOND`.
pub const MILLIS_PER_SECOND: f64 = 1000.0;
/// `TimeUtil.NANOSECONDS_PER_MILLISECOND`.
pub const NANOS_PER_MILLI: f64 = 1_000_000.0;
/// `TickRateManager.MIN_TICKRATE` (`TickRateManager`).
pub const MIN_TICKRATE: f32 = 1.0;

/// `TickRateManager` + the sprint half of `ServerTickRateManager`.
#[derive(Debug, Clone, Copy)]
pub struct TickRateManager {
    /// `TickRateManager.tickrate` — 20 by default, never below [`MIN_TICKRATE`].
    pub tickrate: f32,
    /// `TickRateManager.nanosecondsPerTick` — derived from `tickrate`.
    pub nanoseconds_per_tick: i64,
    /// `TickRateManager.frozenTicksToRun` — the `/tick step <n>` counter.
    pub frozen_ticks_to_run: i32,
    /// `TickRateManager.runGameElements` — refreshed by [`Self::tick`].
    pub run_game_elements: bool,
    /// `TickRateManager.isFrozen`.
    pub is_frozen: bool,
    /// `ServerTickRateManager.remainingSprintTicks`.
    pub remaining_sprint_ticks: i64,
    /// `ServerTickRateManager.sprintTickStartTime` (`System.nanoTime()`).
    pub sprint_tick_start: i64,
    /// `ServerTickRateManager.sprintTimeSpend`.
    pub sprint_time_spend: i64,
    /// `ServerTickRateManager.scheduledCurrentSprintTicks`.
    pub scheduled_current_sprint_ticks: i64,
    /// `ServerTickRateManager.previousIsFrozen` — restored when a sprint ends.
    pub previous_is_frozen: bool,
}

impl Default for TickRateManager {
    fn default() -> Self {
        Self {
            tickrate: 20.0,
            nanoseconds_per_tick: (NANOS_PER_SECOND / 20.0) as i64,
            frozen_ticks_to_run: 0,
            run_game_elements: true,
            is_frozen: false,
            remaining_sprint_ticks: 0,
            sprint_tick_start: 0,
            sprint_time_spend: 0,
            scheduled_current_sprint_ticks: 0,
            previous_is_frozen: false,
        }
    }
}

impl TickRateManager {
    /// `TickRateManager.setTickRate` (`TickRateManager`): clamp to
    /// [`MIN_TICKRATE`] and derive `nanosecondsPerTick`.
    pub fn set_tick_rate(&mut self, rate: f32) {
        self.tickrate = rate.max(MIN_TICKRATE);
        self.nanoseconds_per_tick = (NANOS_PER_SECOND / self.tickrate as f64) as i64;
    }

    /// `TickRateManager.millisecondsPerTick`.
    pub fn milliseconds_per_tick(&self) -> f32 {
        self.nanoseconds_per_tick as f32 / NANOS_PER_MILLI as f32
    }

    /// `TickRateManager.runsNormally`.
    pub fn runs_normally(&self) -> bool {
        self.run_game_elements
    }

    /// `TickRateManager.isSteppingForward` (`TickRateManager`).
    pub fn is_stepping_forward(&self) -> bool {
        self.frozen_ticks_to_run > 0
    }

    /// `ServerTickRateManager.isSprinting` (`ServerTickRateManager`).
    pub fn is_sprinting(&self) -> bool {
        self.scheduled_current_sprint_ticks > 0
    }

    /// `TickRateManager.tick` (`TickRateManager`): game elements run
    /// unless frozen, minus the step budget.
    pub fn tick(&mut self) {
        self.run_game_elements = !self.is_frozen || self.frozen_ticks_to_run > 0;
        if self.frozen_ticks_to_run > 0 {
            self.frozen_ticks_to_run -= 1;
        }
    }

    /// `TickRateManager.isEntityFrozen(entity)` (`TickRateManager`):
    /// players always tick; an entity carrying a player passenger does too.
    pub fn is_entity_frozen(&self, player_passengers: usize) -> bool {
        !self.runs_normally() && player_passengers == 0
    }

    /// The pace the loop sleeps against. With the defaults this is exactly the
    /// loop's historical 50 ms.
    pub fn pace(&self) -> Duration {
        Duration::from_nanos(self.nanoseconds_per_tick.max(0) as u64)
    }

    /// `ServerTickRateManager.stepGameIfPaused` (`ServerTickRateManager`).
    pub fn step_game_if_paused(&mut self, ticks: i32) -> bool {
        if !self.is_frozen {
            return false;
        }
        self.frozen_ticks_to_run = ticks;
        true
    }

    /// `ServerTickRateManager.stopStepping` (`ServerTickRateManager`).
    pub fn stop_stepping(&mut self) -> bool {
        if self.frozen_ticks_to_run > 0 {
            self.frozen_ticks_to_run = 0;
            true
        } else {
            false
        }
    }

    /// `ServerTickRateManager.requestGameToSprint`
    /// (`ServerTickRateManager`). Returns whether an earlier sprint
    /// was interrupted (the `commands.tick.sprint.stop.success` case).
    pub fn request_game_to_sprint(&mut self, time: i32) -> bool {
        let interrupted = self.remaining_sprint_ticks > 0;
        self.sprint_time_spend = 0;
        self.scheduled_current_sprint_ticks = time as i64;
        self.remaining_sprint_ticks = time as i64;
        self.previous_is_frozen = self.is_frozen;
        self.is_frozen = false;
        interrupted
    }

    /// `ServerTickRateManager.checkShouldSprintThisTick`
    /// (`ServerTickRateManager`): a sprint tick runs without
    /// waiting and with its own clock.
    pub fn check_should_sprint_this_tick(&mut self) -> bool {
        if !self.run_game_elements {
            return false;
        }
        if self.remaining_sprint_ticks > 0 {
            self.sprint_tick_start = now_nanos();
            self.remaining_sprint_ticks -= 1;
            true
        } else {
            // The caller runs `finishTickSprint` (it needs `&mut Server` for
            // the report line and the autosave-interval update).
            false
        }
    }

    /// `ServerTickRateManager.endTickWork`.
    pub fn end_tick_work(&mut self) {
        self.sprint_time_spend += now_nanos() - self.sprint_tick_start;
    }

    /// The `commands.tick.sprint.report` numbers
    /// (`ServerTickRateManager.finishTickSprint`): `(ticks per second,
    /// milliseconds per tick)`.
    pub fn sprint_report(&self) -> (i64, f64) {
        let completed = self.scheduled_current_sprint_ticks - self.remaining_sprint_ticks;
        let milliseconds_to_complete = self.sprint_time_spend.max(1) as f64 / NANOS_PER_MILLI;
        let ticks_per_second = (MILLIS_PER_SECOND * completed as f64 / milliseconds_to_complete) as i64;
        let ms_per_tick = if completed == 0 {
            self.milliseconds_per_tick() as f64
        } else {
            milliseconds_to_complete / completed as f64
        };
        (ticks_per_second, ms_per_tick)
    }

    /// Reset the sprint counters (`finishTickSprint`'s tail).
    pub fn clear_sprint(&mut self) {
        self.scheduled_current_sprint_ticks = 0;
        self.sprint_time_spend = 0;
        self.remaining_sprint_ticks = 0;
    }
}

/// `ServerTickRateManager.checkShouldSprintThisTick` for the tick loop: a
/// sprint tick runs with no wait. When the scheduled ticks are exhausted the
/// loop's next iteration runs [`finish_sprint`] instead
/// (`ServerTickRateManager.finishTickSprint`).
pub fn sprint_this_tick(core: &mut ServerCore, worlds: &mut WorldSet, players: &PlayerSet) -> bool {
    if !core.tickrate.run_game_elements {
        return false;
    }
    if core.tickrate.check_should_sprint_this_tick() {
        return true;
    }
    finish_sprint(core, worlds, players);
    false
}

/// `ServerTickRateManager.checkShouldSprintThisTick`'s else branch:
/// `finishTickSprint` (`ServerTickRateManager`) — report the sprint
/// to the console, clear it, restore the previous freeze and re-derive the
/// autosave interval.
fn finish_sprint(core: &mut ServerCore, worlds: &mut WorldSet, players: &PlayerSet) {
    if !core.tickrate.is_sprinting() || core.tickrate.scheduled_current_sprint_ticks == 0 {
        return;
    }
    let (ticks_per_second, ms_per_tick) = core.tickrate.sprint_report();
    core.tickrate.clear_sprint();
    let frozen = core.tickrate.previous_is_frozen;
    core.tickrate.is_frozen = frozen;
    on_tick_rate_changed(core, worlds);
    broadcast_state(players, &core.tickrate);
    let line = mc_protocol::text::Text::translatable_with(
        "commands.tick.sprint.report",
        vec![
            mc_protocol::text::Text::literal(ticks_per_second.to_string()),
            mc_protocol::text::Text::literal(format!("{ms_per_tick:.2}")),
        ],
    );
    players.broadcast_system_chat(line);
}

/// True when the game-element systems of `phase` are skipped while the server
/// is frozen. Vanilla gates each of these under
/// `tickRateManager.runsNormally()`:
/// * world border + weather (`ServerLevel`);
/// * the day clock (`tickTime`, `ServerLevel`);
/// * scheduled block/fluid ticks (`tickPending`);
/// * raids, block events and the `emptyTime`
///   increment;
/// * random ticks + natural spawning (`ServerChunkCache`);
/// * block entities (`Level.tickBlockEntities`, `Level`).
///
/// Players, connections, chunk io and the packet flushes always run, as they
/// do in `MinecraftServer.tickChildren`.
pub fn frozen_skips(phase: u8) -> bool {
    use crate::tick_phase::phase;
    matches!(
        phase,
        phase::FUNCTIONS
            | phase::WORLD_BORDER
            | phase::SCHEDULED_TICKS
            | phase::RANDOM_TICKS
            | phase::BLOCK_EVENTS
            | phase::NATURAL_SPAWN
            | phase::BLOCK_ENTITIES
            | phase::EMPTY_TIME
    )
}

fn now_nanos() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// `ServerTickRateManager.updateStateToClients`: `ClientboundTickingStatePacket`
/// to everyone (`PlayerList.broadcastAll`).
pub fn broadcast_state(players: &PlayerSet, m: &TickRateManager) {
    use beichen_player::conn::ConnExt;
    let pkt = up::TickingState { tick_rate: m.tickrate, frozen: m.is_frozen };
    for p in players.players.values() {
        p.conn.send(up::TickingState::ID, &pkt);
    }
}

/// `ServerTickRateManager.updateStepTicks`: `ClientboundTickingStepPacket` to everyone.
pub fn broadcast_step(players: &PlayerSet, m: &TickRateManager) {
    use beichen_player::conn::ConnExt;
    let pkt = up::TickingStep { tick_steps: m.frozen_ticks_to_run };
    for p in players.players.values() {
        p.conn.send(up::TickingStep::ID, &pkt);
    }
}

/// `ServerTickRateManager.updateJoiningPlayer`
/// (`ServerTickRateManager`): both packets on join, so a client
/// that joins a frozen server freezes too.
pub fn send_to_joining_player(conn: &beichen_net::ConnHandle, m: &TickRateManager) {
    use beichen_player::conn::ConnExt;
    conn.send(up::TickingState::ID, &up::TickingState { tick_rate: m.tickrate, frozen: m.is_frozen });
    conn.send(up::TickingStep::ID, &up::TickingStep { tick_steps: m.frozen_ticks_to_run });
}

/// `MinecraftServer.computeNextAutosaveInterval` (`MinecraftServer`)
/// applied through `onTickRateChanged`: a faster effective tick
/// rate may shorten the pending autosave.
pub fn on_tick_rate_changed(core: &mut ServerCore, worlds: &mut WorldSet) {
    let ticks_per_second = if core.tickrate.is_sprinting() {
        let estimated = core.stats.average_tick_nanos() + 1;
        NANOS_PER_SECOND as f32 / estimated as f32
    } else {
        core.tickrate.tickrate
    };
    let interval = ((ticks_per_second * 300.0) as i32).max(100) as u32;
    for level in &mut worlds.levels {
        if interval < level.world.autosave_ticks {
            level.world.autosave_ticks = interval;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With no `/tick` command the pace is the loop's historical 50 ms and the
    /// game runs normally: the default behaviour is unchanged.
    #[test]
    fn default_state_matches_the_fixed_fifty_millisecond_pace() {
        let mut m = TickRateManager::default();
        assert_eq!(m.pace(), Duration::from_millis(50));
        assert!(m.runs_normally());
        assert!(!m.is_frozen);
        assert!(!m.is_sprinting());
        assert!(!m.is_stepping_forward());
        assert!(!m.check_should_sprint_this_tick());
        // A default tick keeps `runGameElements` and never touches the step budget.
        m.tick();
        assert!(m.runs_normally());
        assert_eq!(m.frozen_ticks_to_run, 0);
    }

    /// `TickRateManager.setTickRate` clamps to 1 and derives the nanosecond pace.
    #[test]
    fn set_tick_rate_clamps_and_derives_the_pace() {
        let mut m = TickRateManager::default();
        m.set_tick_rate(2.0);
        assert_eq!(m.pace(), Duration::from_millis(500));
        assert_eq!(m.tickrate, 2.0);
        m.set_tick_rate(0.5);
        assert_eq!(m.tickrate, 1.0);
        assert_eq!(m.pace(), Duration::from_secs(1));
        m.set_tick_rate(20.0);
        assert_eq!(m.pace(), Duration::from_millis(50));
    }

    /// Freeze stops the game elements; `step` gives exactly `n` of them back,
    /// and a player is never frozen while an entity without a player rider is.
    #[test]
    fn freeze_and_step_gate_the_game_elements() {
        let mut m = TickRateManager::default();
        m.is_frozen = true;
        m.tick();
        assert!(!m.runs_normally());
        assert!(m.is_entity_frozen(0));
        assert!(!m.is_entity_frozen(1));
        assert!(m.step_game_if_paused(3));
        for _ in 0..3 {
            m.tick();
            assert!(m.runs_normally());
        }
        m.tick();
        assert!(!m.runs_normally());
        assert!(m.stop_stepping() || !m.is_stepping_forward());
        // Stepping is only accepted while frozen.
        m.is_frozen = false;
        assert!(!m.step_game_if_paused(1));
    }

    /// Sprint runs `time` ticks back to back, ignores the freeze for its
    /// duration and restores it at the end.
    #[test]
    fn sprint_runs_the_scheduled_ticks_and_restores_the_freeze() {
        let mut m = TickRateManager::default();
        m.is_frozen = true;
        m.run_game_elements = false;
        assert!(!m.request_game_to_sprint(5));
        assert!(!m.is_frozen);
        assert!(m.is_sprinting());
        // A sprint tick requires game elements, which `tick` restores.
        m.tick();
        let mut fired = 0;
        for _ in 0..5 {
            assert!(m.check_should_sprint_this_tick());
            m.end_tick_work();
            m.tick();
            fired += 1;
        }
        assert_eq!(fired, 5);
        // `isSprinting` reads `scheduledCurrentSprintTicks`, which
        // `finishTickSprint` resets: the exhausted schedule still reports a
        // sprint until that runs, and the next check refuses to sprint.
        assert!(m.is_sprinting());
        assert!(!m.check_should_sprint_this_tick());
        // `finishTickSprint` reads the report before clearing the schedule.
        let (tps, ms) = m.sprint_report();
        assert!(tps > 0, "{tps}");
        assert!(ms >= 0.0, "{ms}");
        m.clear_sprint();
        assert!(!m.is_sprinting());
        assert!(m.previous_is_frozen);
    }
}
