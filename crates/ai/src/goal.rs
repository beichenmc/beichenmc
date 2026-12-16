//! `Goal`, `WrappedGoal`, `GoalSelector`.
//! Vanilla `{Goal,WrappedGoal,GoalSelector}`.

use std::cell::RefCell;

use mc_data::math::Vec3;

use crate::action::{AiAction, Hand, HeldItem};
use crate::control::Controls;
use crate::mth;
use crate::navigation::PathNavigation;
use crate::random::RandomSource;
use crate::sensing::Sensing;
use crate::world::{EntityRef, MobWorld, PathMob};

/// Everything a goal may touch for one call.
///
/// Vanilla goals hold the `Mob` (and reach the level, navigation, controls and
/// RNG through it). `mc-ai` keeps the mob body, world view, navigation and
/// controls as separate borrows, and defers entity/level mutations as
/// [`AiAction`]s because [`MobWorld`] is `&self`.
pub struct GoalCtx<'a> {
    pub mob: &'a mut PathMob,
    pub world: &'a dyn MobWorld,
    pub nav: &'a mut PathNavigation,
    pub controls: &'a mut Controls,
    pub actions: &'a mut Vec<AiAction>,
    pub random: &'a mut dyn RandomSource,
    /// Per-tick `Sensing` line-of-sight cache (mirrors vanilla `Mob.getSensing()`).
    /// `None` only in standalone unit tests that construct `GoalCtx` manually.
    pub sensing: Option<&'a RefCell<Sensing>>,
}

impl<'a> GoalCtx<'a> {
    /// `Entity.getEyeY()`.
    pub fn eye_y(&self) -> f64 {
        self.mob.eye_y()
    }

    /// `Mob.getTarget()` re-resolved against the live world; falls back to the
    /// [`PathMob::target`] snapshot when the world cannot resolve the id.
    /// `Mob.getTarget` (`Mob`): the stored target through `asValidTarget`, so a target
    /// that went creative/spectator or died disappears on the next read without needing a fresh
    /// `setTarget` (`Mob`). The goal family's own `canAttack` gate covers the rest.
    pub fn target(&self) -> Option<EntityRef> {
        let t = self.mob.target.as_ref()?;
        let live = self.live(t);
        if !live.is_alive || (live.is_player && (live.is_creative || live.is_spectator)) {
            return None;
        }
        Some(live)
    }

    /// Live snapshot of an entity the goal already holds. When the world cannot resolve the id the
    /// held snapshot stands, except for a player who left the level: that snapshot is the player's
    /// last position here, alive and in reach, and a mob acting on it hit the player in whatever
    /// level they were. Vanilla cannot: `LivingEntity.hasLineOfSight` is `false` across levels
    /// (`LivingEntity`), which closes `MeleeAttackGoal.canPerformAttack` and every
    /// ranged goal, and a logged-out player is removed (`isAlive()` false). Such a player reads as
    /// not alive here, so every goal lets go of it on its next read. Vanilla keeps the target of a
    /// player in another level until `TargetGoal`'s unseen ticks run out (`TargetGoal`);
    /// it can do nothing with it meanwhile.
    pub fn live(&self, e: &EntityRef) -> EntityRef {
        match self.world.entity_ref(e.id) {
            Some(live) => live,
            None if e.is_player && self.world.player_left_level(e.id) => EntityRef { is_alive: false, ..*e },
            None => *e,
        }
    }

    /// `Mob.setTarget` + deferred write-back for the real entity. The action is
    /// queued on every call, as vanilla's virtual `setTarget` is: the enderman
    /// override's bookkeeping (`targetChangeTime`, `DATA_STARED_AT`,
    /// `DATA_CREEPY`, `Enderman`) runs whether or not the stored
    /// target changes — `TargetGoal.stop` clears the stare flags even while the
    /// mob's target was never set (`TargetGoal`).
    pub fn set_target(&mut self, target: Option<&EntityRef>) {
        // `Creeper.setTarget` (`Creeper`) returns before `super.setTarget`: a goat is
        // refused and the target stays as it was, so the snapshot must not take it either.
        if target.is_some_and(|t| t.type_name == "minecraft:goat")
            && mc_data::entity::EntityType(self.mob.type_id).name() == "minecraft:creeper"
        {
            return;
        }
        let id = target.map(|t| t.id);
        let prev_id = self.mob.target.as_ref().map(|t| t.id);
        let acquired = id.is_some() && prev_id != id;
        if acquired {
            // `EndermanLookForPlayerGoal.tick`'s pending arm (`Enderman`): the tick the
            // pending player becomes the target skips the stare/teleport arm, so the server stamps
            // the acquisition for its post-tick (`Mob.setTarget` itself is also re-invoked every
            // `canContinueToUse`, `TargetGoal`, which is not an acquisition).
            self.mob.target_acquired_tick = self.mob.tick_count;
        }
        self.mob.target = target.copied();
        // Diff-guard `AiAction::SetTarget`: `TargetGoalBase::can_continue_to_use`
        // re-asserts an unchanged target every 2 ticks. Skipping the redundant
        // action keeps aggroed mobs in fused parallel Pass 2 instead of spilling
        // into single-threaded Join, while still emitting for species whose
        // `setTarget` override carries per-call side effects even when unchanged
        // (`Enderman`, `ZombifiedPiglin`, and `Fox` clearing `defending` on `None`).
        let always_emit = matches!(
            mc_data::entity::EntityType(self.mob.type_id).name(),
            "minecraft:enderman" | "minecraft:zombified_piglin"
        ) || (id.is_none()
            && mc_data::entity::EntityType(self.mob.type_id).name() == "minecraft:fox");
        if prev_id != id || always_emit {
            self.actions.push(AiAction::SetTarget(id));
        }
    }

    /// `Mob.canAttack(LivingEntity)`: alive, not the same entity, no ally, and
    /// (for players) not creative/spectator (`Mob`).
    pub fn can_attack(&self, target: &EntityRef) -> bool {
        target.is_alive
            && target.id != self.mob.eid
            && !self.mob.is_allied_with(target)
            && !(target.is_player && (target.is_creative || target.is_spectator))
    }

    /// `Sensing.hasLineOfSight(LivingEntity)` — `Sensing`, evaluated
    /// against the world's clip (the per-tick `Sensing` cache lives in
    /// [`crate::MobAi`] and is not reachable from a goal in this port).
    /// `LivingEntity.hasLineOfSight` — `LivingEntity`: eye to eye,
    /// `false` beyond 128 blocks.
    pub fn has_line_of_sight(&self, target: &EntityRef) -> bool {
        // `Ravager.hasLineOfSight` (`Ravager`): a stunned or
        // roaring Ravager sees nothing.
        if self.mob.line_of_sight_blocked {
            return false;
        }
        let from = self.eye_y_vec();
        let to = Vec3::new(target.pos.x, target.eye_y, target.pos.z);
        let dx = to.x - from.x;
        let dy = to.y - from.y;
        let dz = to.z - from.z;
        if dx * dx + dy * dy + dz * dz > 128.0 * 128.0 {
            return false;
        }
        if let Some(sensing) = self.sensing {
            sensing
                .borrow_mut()
                .has_line_of_sight(self.world, from, to, target.id)
        } else {
            self.world.has_line_of_sight(from, to)
        }
    }

    pub fn eye_y_vec(&self) -> Vec3 {
        Vec3::new(self.mob.pos.x, self.mob.eye_y(), self.mob.pos.z)
    }

    /// `Mob.setAggressive` — `Mob` (`DATA_MOB_FLAGS_ID` bit 4); the
    /// action is only queued on a change (`SynchedEntityData.set` no-ops on
    /// equal values).
    pub fn set_aggressive(&mut self, aggressive: bool) {
        if self.mob.aggressive != aggressive {
            self.mob.aggressive = aggressive;
            self.actions.push(AiAction::SetAggressive(aggressive));
        }
    }

    /// `Mob.swingForAttack(hand)` (`Mob`, 26.3) —
    /// `LivingEntity.swing(hand, item.getAttackAnimation(), false)`.
    pub fn swing(&mut self, _hand: Hand) {
        self.mob.swinging = true;
        self.actions.push(AiAction::Swing);
    }

    /// `LivingEntity.startUsingItem(hand)` (`LivingEntity`):
    /// a no-op when the hand holds nothing or the mob is already using an
    /// item (`!itemStack.isEmpty() && !this.isUsingItem()`).
    pub fn start_using_item(&mut self, hand: Hand) {
        let held = match hand {
            Hand::MainHand => self.mob.main_hand,
            Hand::OffHand => self.mob.off_hand,
        };
        if held == mc_data::item::Item::AIR || self.mob.is_using_item {
            return;
        }
        self.mob.is_using_item = true;
        self.mob.use_item_ticks = 0;
        self.mob.use_item_hand = hand;
        self.mob.use_item = held;
        self.actions.push(AiAction::StartUsingItem(hand));
    }

    /// `LivingEntity.stopUsingItem()` (`LivingEntity`). Only the
    /// using bit clears; the hand of the last start is carried in the action.
    pub fn stop_using_item(&mut self) {
        self.mob.is_using_item = false;
        self.mob.use_item_ticks = 0;
        self.actions.push(AiAction::StopUsingItem(self.mob.use_item_hand));
    }

    /// `Mob.setItemSlot(EquipmentSlot.MAINHAND, stack)` — `UseItemGoal.start`
    /// (`UseItemGoal`) and its `stop` clear. The body
    /// mirror updates now so `isInvisible`/item readers inside the same tick
    /// see the new hand, and the server writes the real slot when it drains
    /// the action.
    pub fn set_main_hand(&mut self, held: HeldItem) {
        self.mob.main_hand = held.item();
        self.actions.push(AiAction::SetMainHand(held));
    }

    /// `PathNavigation.isDone()`.
    pub fn nav_done(&self) -> bool {
        self.nav.is_done()
    }
}

impl PathMob {
    /// `Entity.isAlliedTo(Entity)` — team check; teams are not modelled yet, so
    /// only the snapshot flag is consulted.
    pub fn is_allied_with(&self, target: &EntityRef) -> bool {
        target.is_allied
    }
}

/// `Goal.Flag` — `Goal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Flag {
    Move = 0,
    Look = 1,
    Jump = 2,
    Target = 3,
}

impl Flag {
    pub const ALL: [Flag; 4] = [Flag::Move, Flag::Look, Flag::Jump, Flag::Target];
}

/// Bitset of `Goal.Flag`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags(u8);

impl Flags {
    pub const NONE: Flags = Flags(0);
    pub const MOVE: Flags = Flags(1 << 0);
    pub const LOOK: Flags = Flags(1 << 1);
    pub const JUMP: Flags = Flags(1 << 2);
    pub const TARGET: Flags = Flags(1 << 3);

    pub fn new(flags: &[Flag]) -> Self {
        let mut s = 0u8;
        for f in flags {
            s |= 1 << *f as u8;
        }
        Flags(s)
    }

    pub fn contains(self, f: Flag) -> bool {
        self.0 & (1 << f as u8) != 0
    }

    pub fn intersects(self, other: Flags) -> bool {
        self.0 & other.0 != 0
    }

    pub fn iter(self) -> impl Iterator<Item = Flag> {
        Flag::ALL.into_iter().filter(move |f| self.contains(*f))
    }
}

/// `Goal` — `Goal`.
pub trait Goal: Send + Sync {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool;
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.can_use(ctx)
    }
    fn is_interruptable(&self) -> bool {
        true
    }
    fn start(&mut self, _ctx: &mut GoalCtx<'_>) {}
    fn stop(&mut self, _ctx: &mut GoalCtx<'_>) {}
    fn requires_update_every_tick(&self) -> bool {
        false
    }
    /// `Goal.tick` — `Goal`.
    fn tick(&mut self, _ctx: &mut GoalCtx<'_>) {}
    /// `PathfinderMob.isPanicking` support (`PathfinderMob`): true
    /// only for `PanicGoal`, whose `isRunning` the caller ORs over the
    /// selector's running goals.
    fn is_panic_goal(&self) -> bool {
        false
    }
    /// The vanilla class name of this goal, for tests and diagnostics that must tell two goals of one priority apart.
    /// Empty for the goals that do not name themselves.
    fn class_name(&self) -> &'static str {
        ""
    }
    fn flags(&self) -> Flags {
        Flags::NONE
    }

    /// `Goal.adjustedTickDelay` — `Goal`.
    fn adjusted_tick_delay(&self, ticks: i32) -> i32 {
        if self.requires_update_every_tick() {
            ticks
        } else {
            reduced_tick_delay(ticks)
        }
    }
}

/// `Goal.reducedTickDelay` — `Goal`.
pub fn reduced_tick_delay(ticks: i32) -> i32 {
    mth::positive_ceil_div(ticks, 2)
}

/// `WrappedGoal` — `WrappedGoal`.
/// Caches immutable goal metadata (`flags`, `interruptable`, `every_tick`, `is_panic`)
/// inline so `GoalSelector::tick` avoids vtable dispatch and `Box<dyn Goal>` derefs on
/// flag-blocked or non-running goals.
pub struct WrappedGoal {
    pub goal: Box<dyn Goal>,
    pub priority: i32,
    pub running: bool,
    flags: Flags,
    interruptable: bool,
    every_tick: bool,
    is_panic: bool,
    id: u32,
}

impl WrappedGoal {
    pub fn new(priority: i32, goal: Box<dyn Goal>, id: u32) -> Self {
        let flags = goal.flags();
        let interruptable = goal.is_interruptable();
        let every_tick = goal.requires_update_every_tick();
        let is_panic = goal.is_panic_goal();
        Self {
            goal,
            priority,
            running: false,
            flags,
            interruptable,
            every_tick,
            is_panic,
            id,
        }
    }

    /// `WrappedGoal.canBeReplacedBy` — `WrappedGoal`.
    #[inline]
    pub fn can_be_replaced_by(&self, other: &WrappedGoal) -> bool {
        self.interruptable && other.priority < self.priority
    }

    #[inline]
    pub fn flags(&self) -> Flags {
        self.flags
    }

    pub fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if !self.running {
            self.running = true;
            self.goal.start(ctx);
        }
    }

    pub fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        if self.running {
            self.running = false;
            self.goal.stop(ctx);
        }
    }

    pub fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.goal.tick(ctx);
    }
}

/// `GoalSelector` — `GoalSelector`.
pub struct GoalSelector {
    /// `lockedFlags` — EnumMap.
    locked: [Option<u32>; 4],
    /// Insertion-ordered `ObjectLinkedOpenHashSet`.
    pub available: Vec<WrappedGoal>,
    disabled: Flags,
    next_id: u32,
    /// Paper `GoalSelector.curRate` (`0005-Entity-Activation-Range-2.0.patch`'s
    /// `GoalSelector` hunk) — the 1-in-3 gate for `inactiveTick`.
    cur_rate: i64,
}

impl GoalSelector {
    pub fn new() -> Self {
        Self {
            locked: [None; 4],
            available: Vec::new(),
            disabled: Flags::NONE,
            next_id: 1,
            cur_rate: 0,
        }
    }

    /// `GoalSelector.addGoal` — `GoalSelector`.
    pub fn add_goal(&mut self, prio: i32, goal: Box<dyn Goal>) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.available.push(WrappedGoal::new(prio, goal, id));
        id
    }

    /// `GoalSelector.inactiveTick()` — `0005-Entity-Activation-Range-2.0.patch`:
    /// `this.curRate++; return this.curRate % 3 == 0;` — true every third
    /// call, gating `Mob.inactiveTick`'s `tick()`.
    pub fn inactive_tick(&mut self) -> bool {
        self.cur_rate += 1;
        self.cur_rate % 3 == 0
    }

    /// `GoalSelector.hasTasks()` — `0005-...patch`: is any goal running?
    /// (`GoalSelector` hunk; used by `Mob.inactiveTick`'s immunity arm
    /// via `checkEntityImmunities` → `mob.targetSelector.hasTasks()`.)
    pub fn has_tasks(&self) -> bool {
        self.available.iter().any(|g| g.running)
    }

    /// `GoalSelector.removeGoal` — `GoalSelector`: a running goal is
    /// stopped (its side effects run) before it is dropped.
    pub fn remove_goal_id(&mut self, id: u32, ctx: &mut GoalCtx<'_>) {
        for g in &mut self.available {
            if g.id == id && g.running {
                g.stop(ctx);
            }
        }
        self.available.retain(|g| g.id != id);
    }

    fn goal_contains_any_flags(goal: &WrappedGoal, disabled: Flags) -> bool {
        goal.flags().intersects(disabled)
    }

    fn can_be_replaced_for_all_flags(&self, goal_idx: usize, locked: &[Option<usize>; 4]) -> bool {
        let flags = self.available[goal_idx].flags();
        for f in Flag::ALL {
            if !flags.contains(f) {
                continue;
            }
            if let Some(li) = locked[f as usize] {
                if !self.available[li].can_be_replaced_by(&self.available[goal_idx]) {
                    return false;
                }
            }
        }
        true
    }

    /// `GoalSelector.tick` — `GoalSelector`.
    pub fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        // goalCleanup
        let disabled = self.disabled;
        for i in 0..self.available.len() {
            let should_stop = {
                let g = &mut self.available[i];
                g.running
                    && (Self::goal_contains_any_flags(g, disabled)
                        || !g.goal.can_continue_to_use(ctx))
            };
            if should_stop {
                self.available[i].stop(ctx);
            }
        }
        // Resolve the four stable ids once, not once per candidate and flag.
        // `available` is public and callers may reorder it between ticks, so
        // keep indices local to this pass instead of caching them on the selector.
        let mut locked = [None; 4];
        for (i, goal) in self.available.iter().enumerate() {
            if goal.running {
                for f in Flag::ALL {
                    if self.locked[f as usize] == Some(goal.id) {
                        locked[f as usize] = Some(i);
                    }
                }
            }
        }
        for f in Flag::ALL {
            if locked[f as usize].is_none() {
                self.locked[f as usize] = None;
            }
        }

        // goalUpdate
        let n = self.available.len();
        for i in 0..n {
            if self.available[i].running {
                continue;
            }
            if Self::goal_contains_any_flags(&self.available[i], self.disabled) {
                continue;
            }
            if !self.can_be_replaced_for_all_flags(i, &locked) {
                continue;
            }
            if !self.available[i].goal.can_use(ctx) {
                continue;
            }
            let flags = self.available[i].flags();
            let new_id = self.available[i].id;
            for f in Flag::ALL {
                if !flags.contains(f) {
                    continue;
                }
                if let Some(ci) = locked[f as usize] {
                    self.available[ci].stop(ctx);
                }
                self.locked[f as usize] = Some(new_id);
                locked[f as usize] = Some(i);
            }
            self.available[i].start(ctx);
        }

        self.tick_running_goals(true, ctx);
    }

    /// `GoalSelector.tickRunningGoals` — `GoalSelector`.
    pub fn tick_running_goals(&mut self, force_all: bool, ctx: &mut GoalCtx<'_>) {
        for g in &mut self.available {
            if g.running && (force_all || g.every_tick) {
                g.tick(ctx);
            }
        }
    }

    /// `Mob.serverAiStep` selector cadence — `Mob`.
    /// Odd `(tickCount + id)` ticks only tick running goals that require every
    /// tick.
    pub fn server_ai_step(&mut self, tick_count: i32, entity_id: i32, ctx: &mut GoalCtx<'_>) {
        let id_based = tick_count.wrapping_add(entity_id);
        if id_based % 2 != 0 && tick_count > 1 {
            self.tick_running_goals(false, ctx);
        } else {
            self.tick(ctx);
        }
    }

    /// `disabledFlags` (`GoalSelector`) — the mask
    /// `setControlFlag`/`updateControlFlags` writes
    /// (`Mob`, `Ravager`).
    pub fn disabled_flags(&self) -> Flags {
        self.disabled
    }

    /// `Goal.Flag` is enabled (i.e. not in `disabledFlags`).
    pub fn flag_enabled(&self, f: Flag) -> bool {
        !self.disabled.contains(f)
    }

    pub fn disable_flag(&mut self, f: Flag) {
        self.disabled = Flags(self.disabled.0 | (1 << f as u8));
    }

    pub fn enable_flag(&mut self, f: Flag) {
        self.disabled = Flags(self.disabled.0 & !(1 << f as u8));
    }

    pub fn set_flag(&mut self, f: Flag, enabled: bool) {
        if enabled {
            self.enable_flag(f);
        } else {
            self.disable_flag(f);
        }
    }

    pub fn is_running(&self, id: u32) -> bool {
        self.available
            .iter()
            .find(|g| g.id == id)
            .map(|g| g.running)
            .unwrap_or(false)
    }

    /// `PathfinderMob.isPanicking` (`PathfinderMob`): any running
    /// goal is a `PanicGoal`.
    #[inline]
    pub fn is_panicking(&self) -> bool {
        self.available
            .iter()
            .any(|g| g.running && g.is_panic)
    }
}

impl Default for GoalSelector {
    fn default() -> Self {
        Self::new()
    }
}

/// Test double.
pub struct TestGoal {
    pub flags: Flags,
    pub can_use: bool,
    pub can_continue: bool,
    pub interruptable: bool,
    pub every_tick: bool,
    pub started: u32,
    pub stopped: u32,
    pub ticked: u32,
}

impl TestGoal {
    pub fn new(flags: Flags) -> Self {
        Self {
            flags,
            can_use: true,
            can_continue: true,
            interruptable: true,
            every_tick: false,
            started: 0,
            stopped: 0,
            ticked: 0,
        }
    }
}

impl Goal for TestGoal {
    fn can_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
        self.can_use
    }
    fn can_continue_to_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
        self.can_continue
    }
    fn is_interruptable(&self) -> bool {
        self.interruptable
    }
    fn start(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.started += 1;
    }
    fn stop(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.stopped += 1;
    }
    fn requires_update_every_tick(&self) -> bool {
        self.every_tick
    }
    fn tick(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.ticked += 1;
    }
    fn flags(&self) -> Flags {
        self.flags
    }
}
