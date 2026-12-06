//! `WardenSpawnTracker` — `WardenSpawnTracker` (26.3).
//!
//! Per-player sculk-shrieker warning state: the warning level, the decay
//! counter and the increase cooldown. Vanilla keeps one tracker per
//! `ServerPlayer` (`ServerPlayer`), ticks it from `ServerPlayer.tick`
//!  and persists it as the `warden_spawn_tracker` player-NBT compound
//! (`ServerPlayer`).
//!
//! The sharing rule of [`try_warn_shared`] (`WardenSpawnTracker.tryWarn`,
//! ) is the whole ladder mechanic: one warn raises the *highest*
//! tracker among the participating players and copies the result onto every
//! participant, so the warning level is shared by everyone near the shrieker.

use mc_nbt::{Compound, Tag};

/// `WardenSpawnTracker.MAX_WARNING_LEVEL`.
pub const MAX_WARNING_LEVEL: i32 = 4;
/// `PLAYER_SEARCH_RADIUS` — `getNearbyPlayers`.
pub const PLAYER_SEARCH_RADIUS: f64 = 16.0;
/// `WARNING_CHECK_DIAMETER` — `hasNearbyWarden`'s box.
pub const WARNING_CHECK_DIAMETER: f64 = 48.0;
/// `DECREASE_WARNING_LEVEL_EVERY_INTERVAL` — the decay tick.
pub const DECREASE_WARNING_LEVEL_EVERY_INTERVAL: i32 = 12000;
/// `WARNING_LEVEL_INCREASE_COOLDOWN` — `increaseWarningLevel`.
pub const WARNING_LEVEL_INCREASE_COOLDOWN: i32 = 200;

/// The three persisted fields (`WardenSpawnTracker.CODEC`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WardenSpawnTracker {
    /// `ticksSinceLastWarning`.
    pub ticks_since_last_warning: i32,
    /// `warningLevel` — clamped 0..=4 (`setWarningLevel`).
    pub warning_level: i32,
    /// `cooldownTicks`.
    pub cooldown_ticks: i32,
}

impl WardenSpawnTracker {
    /// `new WardenSpawnTracker()`.
    pub fn new() -> Self {
        Self::default()
    }

    /// `WardenSpawnTracker.tick`: the decay (one warning level per
    /// 12000 quiet ticks) and the increase cooldown countdown.
    pub fn tick(&mut self) {
        if self.ticks_since_last_warning >= DECREASE_WARNING_LEVEL_EVERY_INTERVAL {
            self.decrease_warning_level();
            self.ticks_since_last_warning = 0;
        } else {
            self.ticks_since_last_warning += 1;
        }
        if self.cooldown_ticks > 0 {
            self.cooldown_ticks -= 1;
        }
    }

    /// `reset`.
    pub fn reset(&mut self) {
        self.ticks_since_last_warning = 0;
        self.warning_level = 0;
        self.cooldown_ticks = 0;
    }

    /// `onCooldown`.
    pub fn on_cooldown(&self) -> bool {
        self.cooldown_ticks > 0
    }

    /// `setWarningLevel` — `Mth.clamp(level, 0, 4)`.
    pub fn set_warning_level(&mut self, warning_level: i32) {
        self.warning_level = warning_level.clamp(0, MAX_WARNING_LEVEL);
    }

    /// `getWarningLevel`.
    pub fn get_warning_level(&self) -> i32 {
        self.warning_level
    }

    /// `increaseWarningLevel` — only off cooldown: resets the
    /// decay counter, arms the 200-tick cooldown and adds one level.
    pub fn increase_warning_level(&mut self) {
        if !self.on_cooldown() {
            self.ticks_since_last_warning = 0;
            self.cooldown_ticks = WARNING_LEVEL_INCREASE_COOLDOWN;
            self.set_warning_level(self.warning_level + 1);
        }
    }

    /// `decreaseWarningLevel`.
    pub fn decrease_warning_level(&mut self) {
        self.set_warning_level(self.warning_level - 1);
    }

    /// `copyData`.
    pub fn copy_data(&mut self, copy_from: &WardenSpawnTracker) {
        self.warning_level = copy_from.warning_level;
        self.cooldown_ticks = copy_from.cooldown_ticks;
        self.ticks_since_last_warning = copy_from.ticks_since_last_warning;
    }

    /// `loadAdditional`'s `read("warden_spawn_tracker", CODEC)`
    /// (`ServerPlayer`) — the compound is
    /// `{ticks_since_last_warning, warning_level, cooldown_ticks}`
    /// (`CODEC`); missing fields default to 0.
    pub fn from_nbt(tag: &Compound) -> Self {
        Self {
            ticks_since_last_warning: int_or(tag, "ticks_since_last_warning"),
            warning_level: int_or(tag, "warning_level"),
            cooldown_ticks: int_or(tag, "cooldown_ticks"),
        }
    }

    /// `output.store("warden_spawn_tracker", CODEC, …)`
    /// (`ServerPlayer`) — the codec always writes all three
    /// `optionalAlwaysPresentFieldOf` fields.
    pub fn to_nbt(&self) -> Compound {
        let mut tag = Compound::new();
        tag.insert("ticks_since_last_warning", Tag::Int(self.ticks_since_last_warning));
        tag.insert("warning_level", Tag::Int(self.warning_level));
        tag.insert("cooldown_ticks", Tag::Int(self.cooldown_ticks));
        tag
    }
}

fn int_or(tag: &Compound, key: &str) -> i32 {
    match tag.get(key) {
        Some(Tag::Int(i)) => *i,
        _ => 0,
    }
}

/// `WardenSpawnTracker.tryWarn`'s sharing rule over *snapshots*
/// of the participating trackers (the nearby players + the trigger player —
/// `getNearbyPlayers` + `players.add(triggerPlayer)`).
///
/// Returns `None` exactly when vanilla returns `OptionalInt.empty()`: some
/// participant is on cooldown or there is no tracker at all
/// . On success the *highest* tracker is increased and the result
/// is returned as the shared state every participant receives (
/// `copyData`); ties pick the same final state whichever of the equal
/// trackers is chosen, because every participant receives the copy.
pub fn try_warn_shared(participants: &[WardenSpawnTracker]) -> Option<WardenSpawnTracker> {
    if participants.is_empty() || participants.iter().any(|t| t.on_cooldown()) {
        return None;
    }
    let mut shared = *participants
        .iter()
        .max_by_key(|t| t.warning_level)?;
    shared.increase_warning_level();
    Some(shared)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn increase_arms_cooldown_and_clamps_at_max() {
        let mut t = WardenSpawnTracker::new();
        for level in 1..=MAX_WARNING_LEVEL {
            t.increase_warning_level();
            assert_eq!(t.get_warning_level(), level);
            assert_eq!(t.cooldown_ticks, WARNING_LEVEL_INCREASE_COOLDOWN);
            // On cooldown the increase is a no-op.
            t.increase_warning_level();
            assert_eq!(t.get_warning_level(), level);
            t.cooldown_ticks = 0;
        }
        // Clamped at MAX_WARNING_LEVEL (`setWarningLevel`).
        t.cooldown_ticks = 0;
        t.increase_warning_level();
        assert_eq!(t.get_warning_level(), MAX_WARNING_LEVEL);
    }

    #[test]
    fn tick_counts_down_and_decays_every_12000() {
        let mut t = WardenSpawnTracker::new();
        t.set_warning_level(3);
        t.cooldown_ticks = 2;
        for _ in 0..2 {
            t.tick();
        }
        assert_eq!(t.cooldown_ticks, 0);
        // `tick` bumps the decay counter every tick.
        for _ in 0..(DECREASE_WARNING_LEVEL_EVERY_INTERVAL - 2) {
            t.tick();
        }
        assert_eq!(t.get_warning_level(), 3);
        // The counter hit the interval: one level down, counter reset.
        t.tick();
        assert_eq!(t.get_warning_level(), 2);
        assert_eq!(t.ticks_since_last_warning, 0);
    }

    #[test]
    fn try_warn_shared_shares_the_highest_tracker() {
        let mut a = WardenSpawnTracker::new();
        let mut b = WardenSpawnTracker::new();
        b.set_warning_level(2);
        // The highest tracker (b, 2) rises to 3 and that state is what every
        // participant receives (`copyData`).
        let shared = try_warn_shared(&[a, b]).expect("warn");
        assert_eq!(shared.get_warning_level(), 3);
        assert!(shared.on_cooldown());
        a.copy_data(&shared);
        b.copy_data(&shared);
        assert_eq!(a, b);
        assert_eq!(a.get_warning_level(), 3);
        // Any cooldown blocks the warn.
        let c = WardenSpawnTracker::new();
        assert_eq!(try_warn_shared(&[a, c]), None);
        assert_eq!(c.get_warning_level(), 0);
        assert_eq!(try_warn_shared(&[]), None);
    }

    #[test]
    fn nbt_round_trip() {
        let mut t = WardenSpawnTracker::new();
        t.ticks_since_last_warning = 70;
        t.set_warning_level(2);
        t.cooldown_ticks = 11;
        let tag = t.to_nbt();
        assert_eq!(WardenSpawnTracker::from_nbt(&tag), t);
        // Missing fields default to 0 (`CODEC`'s `optionalAlwaysPresentFieldOf`).
        assert_eq!(WardenSpawnTracker::from_nbt(&Compound::new()), WardenSpawnTracker::new());
    }
}
