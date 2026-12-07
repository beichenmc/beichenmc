//! `DoorInteractGoal`, `OpenDoorGoal`, `BreakDoorGoal`, `MoveToBlockGoal`,
//! `RemoveBlockGoal`.
//! `goal* Java`.

use mc_data::block::Block;
use mc_data::math::BlockPos;

use crate::action::AiAction;
use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::util::GoalUtils;

/// `DoorBlock.isWoodenDoor(LevelReader, BlockPos)` — `DoorBlock`.
pub fn is_wooden_door(ctx: &GoalCtx<'_>, pos: BlockPos) -> bool {
    let state = ctx.world.block_state(pos);
    state.is_in_tag("minecraft:wooden_doors")
}

/// `DoorBlock` `OPEN` property read — `DoorInteractGoal.isOpen`.
fn is_open(ctx: &GoalCtx<'_>, pos: BlockPos) -> bool {
    ctx.world.block_state(pos).property("open") == Some("true")
}

/// `DoorInteractGoal` — `DoorInteractGoal`.
pub struct DoorInteractGoal {
    pub door_pos: BlockPos,
    pub has_door: bool,
    passed: bool,
    door_open_dir_x: f32,
    door_open_dir_z: f32,
}

impl DoorInteractGoal {
    pub fn new() -> Self {
        Self {
            door_pos: BlockPos::ZERO,
            has_door: false,
            passed: false,
            door_open_dir_x: 0.0,
            door_open_dir_z: 0.0,
        }
    }

    /// `DoorInteractGoal.isOpen` — `DoorInteractGoal`.
    pub fn is_open(&mut self, ctx: &GoalCtx<'_>) -> bool {
        if !self.has_door {
            return false;
        }
        if !is_wooden_door(ctx, self.door_pos) {
            self.has_door = false;
            return false;
        }
        is_open(ctx, self.door_pos)
    }

    /// `DoorInteractGoal.setOpen` — `DoorInteractGoal`.
    pub fn set_open(&mut self, ctx: &mut GoalCtx<'_>, open: bool) {
        if self.has_door && is_wooden_door(ctx, self.door_pos) {
            ctx.actions.push(AiAction::SetDoorOpen {
                pos: self.door_pos,
                open,
            });
        }
    }

    /// `DoorInteractGoal.canUse` — `DoorInteractGoal`.
    pub fn door_can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if !GoalUtils::has_ground_path_navigation(ctx.nav) {
            return false;
        }
        if !ctx.mob.horizontal_collision {
            return false;
        }
        let Some(path) = ctx.nav.path.as_ref() else {
            return false;
        };
        if path.is_done() {
            return false;
        }
        let limit = (path.next_node_index() + 2).min(path.node_count());
        for i in 0..limit {
            let node = path.get_node(i);
            self.door_pos = BlockPos::new(node.x, node.y + 1, node.z);
            if ctx.mob.distance_to_sqr_xyz(
                self.door_pos.x as f64,
                ctx.mob.pos.y,
                self.door_pos.z as f64,
            ) > 2.25
            {
                continue;
            }
            self.has_door = is_wooden_door(ctx, self.door_pos);
            if self.has_door {
                return true;
            }
        }
        self.door_pos = BlockPos::new(
            ctx.mob.block_position().x,
            ctx.mob.block_position().y + 1,
            ctx.mob.block_position().z,
        );
        self.has_door = is_wooden_door(ctx, self.door_pos);
        self.has_door
    }

    /// `DoorInteractGoal.canContinueToUse` — `DoorInteractGoal`.
    pub fn door_can_continue_to_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
        !self.passed
    }

    /// `DoorInteractGoal.start` — `DoorInteractGoal`.
    pub fn door_start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.passed = false;
        self.door_open_dir_x = (self.door_pos.x as f64 + 0.5 - ctx.mob.pos.x) as f32;
        self.door_open_dir_z = (self.door_pos.z as f64 + 0.5 - ctx.mob.pos.z) as f32;
    }

    /// The pass-through fields at their field defaults (`passed` false, the open direction zero). `OpenDoorGoal.start`
    /// does not call `super.start()` (`OpenDoorGoal`), so its `DoorInteractGoal` state is never written in
    /// vanilla, and `tick`'s dot product stays 0: only the 20-tick timeout closes the door, not a pass-through.
    pub fn reset_pass_through(&mut self) {
        self.passed = false;
        self.door_open_dir_x = 0.0;
        self.door_open_dir_z = 0.0;
    }

    /// `DoorInteractGoal.tick` — `DoorInteractGoal`.
    pub fn door_tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let new_door_dir_x = (self.door_pos.x as f64 + 0.5 - ctx.mob.pos.x) as f32;
        let new_door_dir_z = (self.door_pos.z as f64 + 0.5 - ctx.mob.pos.z) as f32;
        let dot = self.door_open_dir_x * new_door_dir_x + self.door_open_dir_z * new_door_dir_z;
        if dot < 0.0 {
            self.passed = true;
        }
    }
}

impl Default for DoorInteractGoal {
    fn default() -> Self {
        Self::new()
    }
}

/// `OpenDoorGoal` — `OpenDoorGoal`.
pub struct OpenDoorGoal {
    door: DoorInteractGoal,
    close_door: bool,
    forget_time: i32,
}

impl OpenDoorGoal {
    pub fn new(close_door_after: bool) -> Self {
        Self {
            door: DoorInteractGoal::new(),
            close_door: close_door_after,
            forget_time: 0,
        }
    }
}

impl Goal for OpenDoorGoal {
    /// `DoorInteractGoal.canUse` — `DoorInteractGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.door.door_can_use(ctx)
    }

    /// `OpenDoorGoal.canContinueToUse` — `OpenDoorGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.close_door && self.forget_time > 0 && self.door.door_can_continue_to_use(ctx)
    }

    /// `OpenDoorGoal.start` — `OpenDoorGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.forget_time = 20;
        self.door.reset_pass_through();
        self.door.set_open(ctx, true);
    }

    /// `OpenDoorGoal.stop` — `OpenDoorGoal`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.door.set_open(ctx, false);
    }

    /// `OpenDoorGoal.tick` — `OpenDoorGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.forget_time -= 1;
        self.door.door_tick(ctx);
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn flags(&self) -> Flags {
        Flags::new(&[])
    }
}

/// `BreakDoorGoal` — `BreakDoorGoal`.
pub struct BreakDoorGoal {
    door: DoorInteractGoal,
    valid_difficulties: ValidDifficulties,
    pub break_time: i32,
    pub last_break_progress: i32,
    door_break_time: i32,
}

/// `Predicate<Difficulty>` — the vanilla call site is either
/// `BreakDoorGoal::isHarderThanEasy` (`Zombie.canBreakDoors`) or a custom check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidDifficulties {
    HarderThanEasy,
    /// `Zombie.DOOR_BREAKING_PREDICATE` (`Zombie`):
    /// `difficulty == Difficulty.HARD`.
    HardOnly,
    /// `Vindicator.DOOR_BREAKING_PREDICATE` (`Vindicator`):
    /// `difficulty == Difficulty.NORMAL || difficulty == Difficulty.HARD`.
    NormalOrHard,
    Always,
}

impl ValidDifficulties {
    fn test(self, difficulty: crate::world::Difficulty) -> bool {
        match self {
            ValidDifficulties::HarderThanEasy => difficulty.id() > crate::world::Difficulty::Easy.id(),
            ValidDifficulties::HardOnly => difficulty.id() == crate::world::Difficulty::Hard.id(),
            ValidDifficulties::NormalOrHard => {
                difficulty.id() == crate::world::Difficulty::Normal.id()
                    || difficulty.id() == crate::world::Difficulty::Hard.id()
            }
            ValidDifficulties::Always => true,
        }
    }
}

impl BreakDoorGoal {
    /// `BreakDoorGoal.DEFAULT_DOOR_BREAK_TIME` — `BreakDoorGoal`.
    pub const DEFAULT_DOOR_BREAK_TIME: i32 = 240;

    pub fn new(valid_difficulties: ValidDifficulties) -> Self {
        Self {
            door: DoorInteractGoal::new(),
            valid_difficulties,
            break_time: 0,
            last_break_progress: -1,
            door_break_time: -1,
        }
    }

    /// `BreakDoorGoal.getDoorBreakTime` — `BreakDoorGoal`.
    pub fn get_door_break_time(&self) -> i32 {
        Self::DEFAULT_DOOR_BREAK_TIME.max(self.door_break_time)
    }
}

impl Goal for BreakDoorGoal {
    /// `BreakDoorGoal.canUse` — `BreakDoorGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if !self.door.door_can_use(ctx) {
            return false;
        }
        if !ctx.world.mob_griefing() {
            return false;
        }
        self.valid_difficulties.test(ctx.world.difficulty()) && !self.door.is_open(ctx)
    }

    /// `BreakDoorGoal.start` — `BreakDoorGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.door.door_start(ctx);
        self.break_time = 0;
    }

    /// `BreakDoorGoal.canContinueToUse` — `BreakDoorGoal`: `doorPos.closerToCenterThan(mob.position(), 2.0)`, the
    /// distance from the door block's centre (`Vec3i.distToCenterSqr`, `Vec3i`) to the mob's feet.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let door_pos = self.door.door_pos;
        let centre = mc_data::math::Vec3::new(
            f64::from(door_pos.x) + 0.5,
            f64::from(door_pos.y) + 0.5,
            f64::from(door_pos.z) + 0.5,
        );
        self.break_time <= self.get_door_break_time()
            && !self.door.is_open(ctx)
            && ctx.mob.distance_to_sqr_vec(centre) < 4.0
            && self.valid_difficulties.test(ctx.world.difficulty())
    }

    /// `BreakDoorGoal.stop` — `BreakDoorGoal`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        // `level.destroyBlockProgress(id, pos, -1)` is the client crack overlay;
        // not part of the deferred action set.
        let _ = ctx;
    }

    /// `BreakDoorGoal.tick` — `BreakDoorGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.door.door_tick(ctx);
        if ctx.random.next_int(20) == 0 && !ctx.mob.swinging {
            ctx.swing(crate::action::Hand::MainHand);
        }

        self.break_time += 1;
        let progress = (self.break_time as f32 / self.get_door_break_time() as f32 * 10.0) as i32;
        if progress != self.last_break_progress {
            self.last_break_progress = progress;
        }

        if self.break_time == self.get_door_break_time()
            && self.valid_difficulties.test(ctx.world.difficulty())
        {
            ctx.actions.push(AiAction::BreakBlock(self.door.door_pos));
        }
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn flags(&self) -> Flags {
        Flags::new(&[])
    }
}

/// `MoveToBlockGoal` — `MoveToBlockGoal`.
pub struct MoveToBlockGoal {
    pub speed_modifier: f64,
    pub next_start_tick: i32,
    pub try_ticks: i32,
    pub max_stay_ticks: i32,
    pub block_pos: BlockPos,
    reached_target: bool,
    search_range: i32,
    vertical_search_range: i32,
    vertical_search_start: i32,
    /// `MoveToBlockGoal.acceptedDistance` (`1.0` in the base; `FoxEatBerriesGoal` overrides it to `2.0`).
    accepted: f64,
    /// The `shouldRecalculatePath` period in ticks (`40` in the base; `FoxEatBerriesGoal` uses `100`).
    recalc_interval: i32,
}

impl MoveToBlockGoal {
    /// `MoveToBlockGoal.GIVE_UP_TICKS` / `STAY_TICKS` / `INTERVAL_TICKS`.
    pub const GIVE_UP_TICKS: i32 = 1200;
    pub const STAY_TICKS: i32 = 1200;
    pub const INTERVAL_TICKS: i32 = 200;

    pub fn new(speed_modifier: f64, search_range: i32, vertical_search_range: i32) -> Self {
        Self {
            speed_modifier,
            next_start_tick: 0,
            try_ticks: 0,
            max_stay_ticks: 0,
            block_pos: BlockPos::ZERO,
            reached_target: false,
            search_range,
            vertical_search_range,
            vertical_search_start: 0,
            accepted: 1.0,
            recalc_interval: 40,
        }
    }

    /// `MoveToBlockGoal.verticalSearchStart`, set by the subclass (`CatLieOnBedGoal` uses -2, the base 0).
    pub fn with_vertical_search_start(mut self, start: i32) -> Self {
        self.vertical_search_start = start;
        self
    }

    /// A subclass's `acceptedDistance` override (`FoxEatBerriesGoal.acceptedDistance`, `Fox`).
    pub fn with_accepted_distance(mut self, distance: f64) -> Self {
        self.accepted = distance;
        self
    }

    /// A subclass's `shouldRecalculatePath` period (`FoxEatBerriesGoal`: `tryTicks % 100`, `Fox`).
    pub fn with_recalc_interval(mut self, ticks: i32) -> Self {
        self.recalc_interval = ticks;
        self
    }

    /// `MoveToBlockGoal.nextStartTick` — `MoveToBlockGoal`.
    pub fn next_start_tick(&mut self, ctx: &mut GoalCtx<'_>) -> i32 {
        crate::goal::reduced_tick_delay(
            Self::INTERVAL_TICKS + ctx.random.next_int(Self::INTERVAL_TICKS),
        )
    }

    /// `MoveToBlockGoal.moveMobToBlock` — `MoveToBlockGoal`.
    pub fn move_mob_to_block(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.move_to_xyz(
            ctx.world,
            ctx.mob,
            self.block_pos.x as f64 + 0.5,
            self.block_pos.y as f64 + 1.0,
            self.block_pos.z as f64 + 0.5,
            self.speed_modifier,
        );
    }

    /// `MoveToBlockGoal.acceptedDistance` — `MoveToBlockGoal`.
    pub fn accepted_distance(&self) -> f64 {
        self.accepted
    }

    /// `MoveToBlockGoal.getMoveToTarget` — `MoveToBlockGoal`.
    pub fn get_move_to_target(&self) -> BlockPos {
        BlockPos::new(self.block_pos.x, self.block_pos.y + 1, self.block_pos.z)
    }

    /// `MoveToBlockGoal.shouldRecalculatePath` — `MoveToBlockGoal`.
    pub fn should_recalculate_path(&self) -> bool {
        self.try_ticks % self.recalc_interval == 0
    }

    /// `MoveToBlockGoal.isReachedTarget` — `MoveToBlockGoal`.
    pub fn is_reached_target(&self) -> bool {
        self.reached_target
    }

    /// `MoveToBlockGoal.findNearestBlock` — `MoveToBlockGoal`.
    pub fn find_nearest_block(
        &mut self,
        ctx: &mut GoalCtx<'_>,
        mut is_valid: impl FnMut(&GoalCtx<'_>, BlockPos) -> bool,
    ) -> bool {
        let horizontal_search = self.search_range;
        let vertical_search = self.vertical_search_range;
        let mob_pos = ctx.mob.block_position();
        let mut y = self.vertical_search_start;
        while y <= vertical_search {
            let mut r = 0;
            while r < horizontal_search {
                let mut x = 0;
                while x <= r {
                    let mut z = if x < r && x > -r { r } else { 0 };
                    while z <= r {
                        let pos = BlockPos::new(mob_pos.x + x, mob_pos.y + y - 1, mob_pos.z + z);
                        if ctx.mob.is_within_home_block(pos) && is_valid(ctx, pos) {
                            self.block_pos = pos;
                            return true;
                        }
                        z = if z > 0 { -z } else { 1 - z };
                    }
                    x = if x > 0 { -x } else { 1 - x };
                }
                r += 1;
            }
            y = if y > 0 { -y } else { 1 - y };
        }
        false
    }

    /// `MoveToBlockGoal.canContinueToUse` — `MoveToBlockGoal`.
    pub fn base_can_continue_to_use(
        &mut self,
        ctx: &mut GoalCtx<'_>,
        is_valid: impl Fn(&GoalCtx<'_>, BlockPos) -> bool,
    ) -> bool {
        self.try_ticks >= -self.max_stay_ticks
            && self.try_ticks <= Self::GIVE_UP_TICKS
            && is_valid(ctx, self.block_pos)
    }

    /// `MoveToBlockGoal.canUse` — `MoveToBlockGoal`.
    pub fn base_can_use(
        &mut self,
        ctx: &mut GoalCtx<'_>,
        mut is_valid: impl FnMut(&GoalCtx<'_>, BlockPos) -> bool,
    ) -> bool {
        if self.next_start_tick > 0 {
            self.next_start_tick -= 1;
            return false;
        }
        self.next_start_tick = self.next_start_tick(ctx);
        self.find_nearest_block(ctx, &mut is_valid)
    }

    /// `MoveToBlockGoal.start` — `MoveToBlockGoal`.
    pub fn base_start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.move_mob_to_block(ctx);
        self.try_ticks = 0;
        let inner = ctx.random.next_int(Self::STAY_TICKS);
        self.max_stay_ticks = ctx.random.next_int(inner + Self::STAY_TICKS) + Self::STAY_TICKS;
    }

    /// `MoveToBlockGoal.tick` — `MoveToBlockGoal`.
    pub fn base_tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let move_to_target = self.get_move_to_target();
        if ctx.mob.distance_to_sqr_vec(crate::mth::at_bottom_center(
            move_to_target.x,
            move_to_target.y,
            move_to_target.z,
        )) >= self.accepted_distance() * self.accepted_distance()
        {
            self.reached_target = false;
            self.try_ticks += 1;
            if self.should_recalculate_path() {
                ctx.nav.move_to_xyz(
                    ctx.world,
                    ctx.mob,
                    move_to_target.x as f64 + 0.5,
                    move_to_target.y as f64,
                    move_to_target.z as f64 + 0.5,
                    self.speed_modifier,
                );
            }
        } else {
            self.reached_target = true;
            self.try_ticks -= 1;
        }
    }

    /// `MoveToBlockGoal.getFlags()` — `MoveToBlockGoal`.
    pub fn base_flags() -> Flags {
        Flags::new(&[Flag::Move, Flag::Jump])
    }
}

/// `RemoveBlockGoal` — `RemoveBlockGoal` (turtle/silverfish egg eating).
pub struct RemoveBlockGoal {
    base: MoveToBlockGoal,
    block_to_remove: Block,
    ticks_since_reached_goal: i32,
}

impl RemoveBlockGoal {
    /// `RemoveBlockGoal.WAIT_AFTER_BLOCK_FOUND` — `RemoveBlockGoal`.
    pub const WAIT_AFTER_BLOCK_FOUND: i32 = 20;

    pub fn new(block_to_remove: Block, speed_modifier: f64, vertical_search_range: i32) -> Self {
        Self {
            base: MoveToBlockGoal::new(speed_modifier, 24, vertical_search_range),
            block_to_remove,
            ticks_since_reached_goal: 0,
        }
    }

    /// `RemoveBlockGoal.getPosWithBlock` — `RemoveBlockGoal`.
    fn get_pos_with_block(&self, ctx: &GoalCtx<'_>, pos: BlockPos) -> Option<BlockPos> {
        let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
        let west = BlockPos::new(pos.x - 1, pos.y, pos.z);
        let east = BlockPos::new(pos.x + 1, pos.y, pos.z);
        let north = BlockPos::new(pos.x, pos.y, pos.z - 1);
        let south = BlockPos::new(pos.x, pos.y, pos.z + 1);
        let below_below = BlockPos::new(pos.x, pos.y - 2, pos.z);
        for p in [pos, below, west, east, north, south, below_below] {
            if ctx.world.block_state(p).block() == self.block_to_remove {
                return Some(p);
            }
        }
        None
    }

    /// `RemoveBlockGoal.isValidTarget` — `RemoveBlockGoal`.
    pub fn is_valid_target(ctx: &GoalCtx<'_>, block_to_remove: Block, pos: BlockPos) -> bool {
        let state = ctx.world.block_state(pos);
        if state.block() != block_to_remove {
            return false;
        }
        let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
        let above2 = BlockPos::new(pos.x, pos.y + 2, pos.z);
        ctx.world.is_air(above) && ctx.world.is_air(above2)
    }
}

impl Goal for RemoveBlockGoal {
    /// `RemoveBlockGoal.canUse` — `RemoveBlockGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if !ctx.world.mob_griefing() {
            return false;
        }
        if self.block_to_remove.name() == "minecraft:turtle_egg"
            && !ctx.world.zombies_target_turtle_eggs()
        {
            return false;
        }
        if self.base.next_start_tick > 0 {
            self.base.next_start_tick -= 1;
            return false;
        }
        let block_to_remove = self.block_to_remove;
        if self
            .base
            .find_nearest_block(ctx, |ctx, pos| Self::is_valid_target(ctx, block_to_remove, pos))
        {
            self.base.next_start_tick = crate::goal::reduced_tick_delay(Self::WAIT_AFTER_BLOCK_FOUND);
            return true;
        }
        self.base.next_start_tick = self.base.next_start_tick(ctx);
        false
    }

    /// `MoveToBlockGoal.canContinueToUse` — `MoveToBlockGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let block_to_remove = self.block_to_remove;
        self.base
            .base_can_continue_to_use(ctx, |ctx, pos| Self::is_valid_target(ctx, block_to_remove, pos))
    }

    /// `RemoveBlockGoal.start` — `RemoveBlockGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.base.base_start(ctx);
        self.ticks_since_reached_goal = 0;
    }

    /// `RemoveBlockGoal.stop` — `RemoveBlockGoal`.
    fn stop(&mut self, _ctx: &mut GoalCtx<'_>) {
        // `removerMob.fallDistance = 1.0` — no fall-distance field on `PathMob`.
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `RemoveBlockGoal.tick` — `RemoveBlockGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.base.base_tick(ctx);
        let mob_pos = ctx.mob.block_position();
        let eat_pos = self.get_pos_with_block(ctx, mob_pos);
        if self.base.is_reached_target() {
            if let Some(eat_pos) = eat_pos {
                if self.ticks_since_reached_goal > 0 {
                    // `sendParticles(ITEM, ..)` is client-only cosmetics.
                    let movement = ctx.mob.delta_movement;
                    ctx.mob.delta_movement = mc_data::math::Vec3::new(movement.x, 0.3, movement.z);
                }

                if self.ticks_since_reached_goal % 2 == 0 {
                    let movement = ctx.mob.delta_movement;
                    ctx.mob.delta_movement = mc_data::math::Vec3::new(movement.x, -0.3, movement.z);
                }

                if self.ticks_since_reached_goal > 60 {
                    ctx.actions.push(AiAction::BreakBlock(eat_pos));
                }

                self.ticks_since_reached_goal += 1;
            }
        }
    }

    fn flags(&self) -> Flags {
        MoveToBlockGoal::base_flags()
    }
}

/// `AbstractIllager.RaiderOpenDoorGoal` (`AbstractIllager`) — an
/// `OpenDoorGoal(mob, false)` whose `canUse` also requires
/// `Raider.hasActiveRaid()` (`Raider`):
/// `!this.mob.getNavigation().getPath().isDone() && this.mob.horizontalCollision
/// && door && hasActiveRaid`.
///
/// `hasActiveRaid` reads [`PathMob::raid_active`], the `Raid.isActive()` half
/// of the server's `RaidSnapshot` (`sync_mob_body`).
pub struct RaiderOpenDoorGoal {
    door: OpenDoorGoal,
}

impl RaiderOpenDoorGoal {
    /// `new RaiderOpenDoorGoal(this)` — `AbstractIllager`.
    pub fn new() -> Self {
        Self { door: OpenDoorGoal::new(false) }
    }
}

impl Default for RaiderOpenDoorGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for RaiderOpenDoorGoal {
    /// `RaiderOpenDoorGoal.canUse` (`AbstractIllager`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.raid_active && self.door.can_use(ctx)
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.door.can_continue_to_use(ctx)
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.door.start(ctx);
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.door.stop(ctx);
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.door.tick(ctx);
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn flags(&self) -> Flags {
        Flags::new(&[])
    }
}

/// `Vindicator.VindicatorBreakDoorGoal` (`Vindicator`) — a
/// `BreakDoorGoal(mob, 6, DOOR_BREAKING_PREDICATE)` (`Vindicator`,
/// predicate = `NORMAL || HARD`) that additionally gates both
/// `canUse` and `canContinueToUse` on `vindicator.hasActiveRaid()`
/// (`Raider`), and whose `canUse` rolls
/// `random.nextInt(reducedTickDelay(10)) == 0` first and whose
/// `start` clears `noActionTime`. `setFlags(MOVE)`
///  — the port's `BreakDoorGoal` already requires no flags, so the
/// MOVE flag is set here.
pub struct VindicatorBreakDoorGoal {
    door: BreakDoorGoal,
}

impl VindicatorBreakDoorGoal {
    /// `new VindicatorBreakDoorGoal(this)` — `Vindicator`. The
    /// `super(mob, 6, predicate)` `doorBreakTime` of 6 is dominated by
    /// `BreakDoorGoal.getDoorBreakTime`'s 240-tick floor
    /// (`BreakDoorGoal`), which is also what the unset `-1` gives, so
    /// the port's plain constructor is exact.
    pub fn new() -> Self {
        Self { door: BreakDoorGoal::new(ValidDifficulties::NormalOrHard) }
    }
}

impl Default for VindicatorBreakDoorGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for VindicatorBreakDoorGoal {
    /// `VindicatorBreakDoorGoal.canUse` (`Vindicator`):
    /// `hasActiveRaid() && random.nextInt(reducedTickDelay(10)) == 0 &&
    /// super.canUse()`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if !ctx.mob.raid_active {
            return false;
        }
        if ctx.random.next_int(crate::goal::reduced_tick_delay(10)) != 0 {
            return false;
        }
        self.door.can_use(ctx)
    }

    /// `VindicatorBreakDoorGoal.canContinueToUse` (`Vindicator`):
    /// `vindicator.hasActiveRaid() && super.canContinueToUse()`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.raid_active && self.door.can_continue_to_use(ctx)
    }

    /// `VindicatorBreakDoorGoal.start` (`Vindicator`): `super`
    /// then `mob.setNoActionTime(0)`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.door.start(ctx);
        ctx.mob.no_action_time = 0;
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.door.stop(ctx);
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.door.tick(ctx);
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `this.setFlags(EnumSet.of(Goal.Flag.MOVE))` (`Vindicator`).
    fn flags(&self) -> Flags {
        Flags::MOVE
    }
}
