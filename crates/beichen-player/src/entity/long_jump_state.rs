//! The `LongJumpToRandomPos` behaviour state, owned by the entity so the mob
//! data (which `beichen-player` defines) can carry it:
//!
//! - `jumpCandidates` / `notPrefferedJumpCandidates` / `currentlyWantingPreferredOnes`
//!   (`LongJumpToRandomPos`,
//!   `LongJumpToPreferredBlock`),
//! - `initialPosition`, `chosenJump`, `findJumpTries`, `prepareJumpStart`
//!   (`LongJumpToRandomPos`),
//! - the `LONG_JUMP_MID_JUMP` and `LONG_JUMP_COOLDOWN_TICKS` memories
//!   (`MemoryModuleType`).
//!
//! The behaviour itself (candidate sampling, the vector solver and the
//! mid-jump landing) lives in `beichen-server`'s
//! `gameplay::mobs::long_jump`, which ports
//! `LongJumpToRandomPos`/`LongJumpToPreferredBlock`/`LongJumpMidJump`/
//! `LongJumpUtil`; this module only holds the memory the server mutates.

/// `LongJumpToRandomPos.PossibleJump` — the target cell and its
/// `Mth.ceil(mobPos.distSqr(pos))` weight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PossibleJump {
    pub target: mc_data::math::BlockPos,
    pub weight: i32,
}

/// Vanilla keeps both `LONG_JUMP_COOLDOWN_TICKS` (a `CountDownCooldownTicks`
/// memory) and the behaviour's own fields on the brain's `LongJumpToRandomPos`
/// instance. The port keeps them together here.
#[derive(Clone, Debug)]
pub struct LongJumpState {
    pub candidates: Vec<PossibleJump>,
    pub not_preferred: Vec<PossibleJump>,
    pub want_preferred: bool,
    pub initial_position: Option<mc_data::math::Vec3>,
    pub chosen: Option<mc_data::math::Vec3>,
    pub tries: i32,
    pub prepare_start: i64,
    pub mid_jump: bool,
    /// `< 0` = the memory is absent (`MemoryStatus.VALUE_ABSENT`), so a jump
    /// may start.
    pub cooldown: i32,
}

impl Default for LongJumpState {
    fn default() -> Self {
        Self {
            candidates: Vec::new(),
            not_preferred: Vec::new(),
            want_preferred: false,
            initial_position: None,
            chosen: None,
            tries: 0,
            prepare_start: 0,
            mid_jump: false,
            cooldown: -1,
        }
    }
}

impl LongJumpState {
    /// `CountDownCooldownTicks` (`CountDownCooldownTicks`): a present
    /// memory counts down and is erased when the count reaches zero, so a
    /// stored `0` is already absent on the read side.
    pub fn tick_cooldown(&mut self) {
        if self.cooldown > 0 {
            self.cooldown -= 1;
        }
        if self.cooldown == 0 {
            self.cooldown = -1;
        }
    }

    /// `LONG_JUMP_COOLDOWN_TICKS` present ⇔ no jump may start. `0` is erased
    /// by `CountDownCooldownTicks`, so only a positive count blocks a jump.
    pub fn cooling_down(&self) -> bool {
        self.cooldown > 0
    }
}
