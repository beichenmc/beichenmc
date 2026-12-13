//! `PanicGoal`, `RandomStrollGoal`, `WaterAvoidingRandomStrollGoal`.
//! `goal* Java`.

use mc_data::math::{BlockPos, Vec3};

use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::util::{AirAndWaterRandomPos, DefaultRandomPos, HoverRandomPos, LandRandomPos};
use crate::brain_animal::random_swimmable_pos;

/// Lazy Manhattan-order visitor (`BlockPos.withinManhattan`) — stops immediately
/// when `predicate` returns `true` with zero heap allocation.
#[inline]
pub fn find_within_manhattan(
    origin: BlockPos,
    reach_x: i32,
    reach_y: i32,
    reach_z: i32,
    mut predicate: impl FnMut(BlockPos) -> bool,
) -> Option<BlockPos> {
    let max_depth = reach_x + reach_y + reach_z;
    let mut depth = 0;
    while depth <= max_depth {
        let max_x = reach_x.min(depth);
        let mut x = -max_x;
        while x <= max_x {
            let max_y = reach_y.min(depth - x.abs());
            let mut y = -max_y;
            while y <= max_y {
                let z = depth - x.abs() - y.abs();
                if z <= reach_z {
                    let p1 = BlockPos::new(origin.x + x, origin.y + y, origin.z + z);
                    if predicate(p1) {
                        return Some(p1);
                    }
                    if z != 0 {
                        let p2 = BlockPos::new(origin.x + x, origin.y + y, origin.z - z);
                        if predicate(p2) {
                            return Some(p2);
                        }
                    }
                }
                y += 1;
            }
            x += 1;
        }
        depth += 1;
    }
    None
}

/// `BlockPos.withinManhattan` — `BlockPos` (increasing Manhattan
/// depth; within a depth, x ascending then y ascending, each with the +z and
/// mirrored -z position).
#[allow(dead_code)]
pub fn within_manhattan(origin: BlockPos, reach_x: i32, reach_y: i32, reach_z: i32) -> Vec<BlockPos> {
    let mut out = Vec::new();
    let _ = find_within_manhattan(origin, reach_x, reach_y, reach_z, |pos| {
        out.push(pos);
        false
    });
    out
}

/// `BlockPos.findClosestMatch` — `BlockPos`.
pub fn find_closest_match(
    start_pos: BlockPos,
    horizontal_search_radius: i32,
    vertical_search_radius: i32,
    predicate: impl Fn(BlockPos) -> bool,
) -> Option<BlockPos> {
    find_within_manhattan(
        start_pos,
        horizontal_search_radius,
        vertical_search_radius,
        horizontal_search_radius,
        predicate,
    )
}

/// `PanicGoal` — `PanicGoal`.
pub struct PanicGoal {
    speed_modifier: f64,
    pos_x: f64,
    pos_y: f64,
    pos_z: f64,
    is_running: bool,
}

impl PanicGoal {
    /// `PanicGoal.WATER_CHECK_DISTANCE_VERTICAL` — `PanicGoal`.
    pub const WATER_CHECK_DISTANCE_VERTICAL: i32 = 1;

    pub fn new(speed_modifier: f64) -> Self {
        Self {
            speed_modifier,
            pos_x: 0.0,
            pos_y: 0.0,
            pos_z: 0.0,
            is_running: false,
        }
    }

    /// `PanicGoal.shouldPanic` — `PanicGoal`.
    fn should_panic(ctx: &GoalCtx<'_>) -> bool {
        ctx.mob.last_damage_panics
    }

    /// `PanicGoal.findRandomPosition` — `PanicGoal`.
    fn find_random_position(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let pos = DefaultRandomPos::get_pos(ctx.mob, ctx.world, ctx.random, 5, 4);
        let Some(pos) = pos else {
            return false;
        };
        self.pos_x = pos.x;
        self.pos_y = pos.y;
        self.pos_z = pos.z;
        true
    }

    pub fn is_running(&self) -> bool {
        self.is_running
    }

    /// `PanicGoal.lookForWater` — `PanicGoal`.
    fn look_for_water(ctx: &GoalCtx<'_>, xz_dist: i32) -> Option<BlockPos> {
        let mob_position = ctx.mob.block_position();
        if !ctx.world.block_state(mob_position).with_collision_shape_at(mob_position.x, mob_position.z, |shape| shape.is_empty()) {
            return None;
        }
        find_closest_match(mob_position, xz_dist, Self::WATER_CHECK_DISTANCE_VERTICAL, |pos| {
            ctx.world.is_water(pos)
        })
    }
}

impl Goal for PanicGoal {
    /// `PanicGoal.canUse` — `PanicGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if !Self::should_panic(ctx) {
            return false;
        }
        if ctx.mob.is_on_fire {
            if let Some(block_pos) = Self::look_for_water(ctx, 5) {
                self.pos_x = block_pos.x as f64;
                self.pos_y = block_pos.y as f64;
                self.pos_z = block_pos.z as f64;
                return true;
            }
        }
        self.find_random_position(ctx)
    }

    /// `PanicGoal.start` — `PanicGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav
            .move_to_xyz(ctx.world, ctx.mob, self.pos_x, self.pos_y, self.pos_z, self.speed_modifier);
        self.is_running = true;
    }

    /// `PanicGoal.stop` — `PanicGoal`.
    fn stop(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.is_running = false;
    }

    /// `PanicGoal.canContinueToUse` — `PanicGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !ctx.nav.is_done()
    }

    /// `PathfinderMob.isPanicking` (`PathfinderMob`) matches on the
    /// goal class, not its state.
    fn is_panic_goal(&self) -> bool {
        true
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `RandomStrollGoal` — `RandomStrollGoal`.
pub struct RandomStrollGoal {
    pub wanted_x: f64,
    pub wanted_y: f64,
    pub wanted_z: f64,
    speed_modifier: f64,
    interval: i32,
    pub force_trigger: bool,
    check_no_action_time: bool,
    kind: StrollKind,
}

/// `WaterAvoidingRandomStrollGoal` overrides `getPosition` only; the port keeps
/// both variants in one struct.
#[derive(Clone, Copy)]
enum StrollKind {
    Plain,
    /// `RandomSwimmingGoal.getPosition` (`RandomSwimmingGoal`).
    Swimmable,
    WaterAvoiding { probability: f32 },
    /// `WaterAvoidingRandomFlyingGoal` (`WaterAvoidingRandomFlyingGoal`)
    /// — `getPosition` is overridden WHOLESALE, so neither the water probe nor
    /// the `probability` draw of `WaterAvoidingRandomStrollGoal.getPosition`
    /// (`WaterAvoidingRandomStrollGoal`) runs.
    Flying,
    /// `Parrot.ParrotWanderGoal` (`Parrot`) over
    /// `WaterAvoidingRandomFlyingGoal` (`WaterAvoidingRandomFlyingGoal`).
    ParrotFlying { probability: f32 },
}

/// `WaterAvoidingRandomFlyingGoal.getPosition` (`WaterAvoidingRandomFlyingGoal`):
/// `HoverRandomPos.getPos(mob, 8, 7, dirX, dirZ, PI/2, 3, 1)`, else
/// `AirAndWaterRandomPos.getPos(mob, 8, 4, -2, dirX, dirZ, PI/2)`.
fn flying_position(ctx: &mut GoalCtx<'_>) -> Option<Vec3> {
    // `Entity.getViewVector(0.0F)` (`WaterAvoidingRandomFlyingGoal`) = `calculateViewVector(xRot, yRot)`.
    let view = mc_rules::projectile::calculate_view_vector(ctx.mob.x_rot, ctx.mob.y_rot);
    let (dx, dz) = (view.x, view.z);
    const HALF_PI: f64 = 1.5707963705062866;
    HoverRandomPos::get_pos(ctx.mob, ctx.world, ctx.random, 8, 7, dx, dz, HALF_PI, 3, 1)
        .or_else(|| {
            AirAndWaterRandomPos::get_pos(ctx.mob, ctx.world, ctx.random, 8, 4, -2, dx, dz, HALF_PI)
        })
}

/// `ParrotWanderGoal.getTreePos` (`Parrot`): the first block in
/// the `-3..=+3 / -6..=+6 / -3..=+3` box whose BELOW is leaves or a log and
/// which is itself empty with an empty block above — a perch.
fn parrot_tree_pos(mob: &crate::world::PathMob, world: &dyn crate::world::MobWorld) -> Option<Vec3> {
    let mob_pos = BlockPos::new(
        mob.pos.x.floor() as i32,
        mob.pos.y.floor() as i32,
        mob.pos.z.floor() as i32,
    );
    let (x0, y0, z0) = (
        (mob.pos.x - 3.0).floor() as i32,
        (mob.pos.y - 6.0).floor() as i32,
        (mob.pos.z - 3.0).floor() as i32,
    );
    let (x1, y1, z1) = (
        (mob.pos.x + 3.0).floor() as i32,
        (mob.pos.y + 6.0).floor() as i32,
        (mob.pos.z + 3.0).floor() as i32,
    );
    for x in x0..=x1 {
        for y in y0..=y1 {
            for z in z0..=z1 {
                let pos = BlockPos::new(x, y, z);
                if pos == mob_pos {
                    continue;
                }
                let below = BlockPos::new(x, y - 1, z);
                let state = world.block_state(below);
                let block = state.block();
                let can_sit_on =
                    block.is_in_tag("minecraft:logs") || block.is_in_tag("minecraft:leaves");
                if can_sit_on
                    && world.block_state(pos).is_air()
                    && world.block_state(BlockPos::new(x, y + 1, z)).is_air()
                {
                    // `Vec3.atBottomCenterOf(pos)`.
                    return Some(Vec3 { x: x as f64 + 0.5, y: y as f64, z: z as f64 + 0.5 });
                }
            }
        }
    }
    None
}

impl RandomStrollGoal {
    /// `RandomStrollGoal.DEFAULT_INTERVAL` — `RandomStrollGoal`.
    pub const DEFAULT_INTERVAL: i32 = 120;

    pub fn new(speed_modifier: f64, interval: i32, check_no_action_time: bool) -> Self {
        Self {
            wanted_x: 0.0,
            wanted_y: 0.0,
            wanted_z: 0.0,
            speed_modifier,
            interval,
            force_trigger: false,
            check_no_action_time,
            kind: StrollKind::Plain,
        }
    }

    /// `new RandomSwimmingGoal(mob, speedModifier, interval)` (`RandomSwimmingGoal`):
    /// a `RandomStrollGoal` whose `getPosition` is `BehaviorUtils.getRandomSwimmablePos(mob, 10, 7)`.
    pub fn swimming(speed_modifier: f64, interval: i32) -> Self {
        Self {
            kind: StrollKind::Swimmable,
            ..Self::new(speed_modifier, interval, true)
        }
    }

    /// `new WaterAvoidingRandomStrollGoal(mob, speedModifier)` —
    /// `WaterAvoidingRandomStrollGoal` (`PROBABILITY = 0.001F`).
    pub fn water_avoiding(speed_modifier: f64, probability: f32) -> Self {
        Self {
            kind: StrollKind::WaterAvoiding { probability },
            ..Self::new(speed_modifier, Self::DEFAULT_INTERVAL, true)
        }
    }

    /// `ParrotWanderGoal` (`Parrot`) — the parrot's own wander:
    /// `WaterAvoidingRandomFlyingGoal.getPosition` unless the water/`probability`
    /// reshuffle picks a tree to perch on.
    ///
    /// The draws are in vanilla's order: the water probe first, then
    /// `nextFloat() < probability`; `getTreePos` only runs on the second branch.
    pub fn parrot_flying(probability: f32) -> Self {
        Self {
            kind: StrollKind::ParrotFlying { probability },
            ..Self::new(1.0, Self::DEFAULT_INTERVAL, true)
        }
    }

    /// `new WaterAvoidingRandomFlyingGoal(mob, speedModifier)`
    /// (`WaterAvoidingRandomFlyingGoal`) — the inherited
    /// `WaterAvoidingRandomStrollGoal(mob, speedModifier)` constructor, so the
    /// `120` interval and the `checkNoActionTime` gate are the stroll's own
    /// (`RandomStrollGoal`). Only `getPosition` differs.
    pub fn water_avoiding_flying(speed_modifier: f64) -> Self {
        Self {
            kind: StrollKind::Flying,
            ..Self::new(speed_modifier, Self::DEFAULT_INTERVAL, true)
        }
    }

    /// `RandomStrollGoal.getPosition` (+ the water-avoiding override) —
    /// `RandomStrollGoal`, `WaterAvoidingRandomStrollGoal`.
    fn get_position(&mut self, ctx: &mut GoalCtx<'_>) -> Option<Vec3> {
        match self.kind {
            StrollKind::Plain => DefaultRandomPos::get_pos(ctx.mob, ctx.world, ctx.random, 10, 7),
            StrollKind::Swimmable => random_swimmable_pos(ctx.mob, ctx.world, ctx.random, 10, 7),
            StrollKind::WaterAvoiding { probability } => {
                if ctx.mob.in_water {
                    let pos = LandRandomPos::get_pos(ctx.mob, ctx.world, ctx.random, 15, 7);
                    return pos.or_else(|| DefaultRandomPos::get_pos(ctx.mob, ctx.world, ctx.random, 10, 7));
                }
                if ctx.random.next_float() >= probability {
                    LandRandomPos::get_pos(ctx.mob, ctx.world, ctx.random, 10, 7)
                } else {
                    DefaultRandomPos::get_pos(ctx.mob, ctx.world, ctx.random, 10, 7)
                }
            }
            StrollKind::Flying => {
                // `WaterAvoidingRandomFlyingGoal.getPosition`
                // (`WaterAvoidingRandomFlyingGoal`): no water probe,
                // no `probability` draw — `HoverRandomPos(8, 7, …, PI/2, 3, 1)`
                // else `AirAndWaterRandomPos(8, 4, -2, …)`.
                flying_position(ctx)
            }
            StrollKind::ParrotFlying { probability } => {
                // `ParrotWanderGoal.getPosition` (`Parrot`):
                //   if (isInWater()) pos = LandRandomPos.getPos(this.mob, 15, 15);
                //   if (getRandom().nextFloat() >= this.probability) pos = getTreePos();
                //   return pos == null ? super.getPosition() : pos;
                let mut pos = if ctx.mob.in_water {
                    LandRandomPos::get_pos(ctx.mob, ctx.world, ctx.random, 15, 15)
                } else {
                    None
                };
                if ctx.random.next_float() >= probability {
                    pos = parrot_tree_pos(ctx.mob, ctx.world);
                }
                pos.or_else(|| flying_position(ctx))
            }
        }
    }

    /// `RandomStrollGoal.trigger` — `RandomStrollGoal`.
    pub fn trigger(&mut self) {
        self.force_trigger = true;
    }

    /// `RandomStrollGoal.setInterval` — `RandomStrollGoal`.
    pub fn set_interval(&mut self, interval: i32) {
        self.interval = interval;
    }
}

impl Goal for RandomStrollGoal {
    /// `RandomStrollGoal.canUse` — `RandomStrollGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.has_controlling_passenger {
            return false;
        }
        if !self.force_trigger {
            if self.check_no_action_time && ctx.mob.no_action_time >= 100 {
                return false;
            }
            let bound = crate::goal::reduced_tick_delay(self.interval);
            if ctx.random.next_int(bound) != 0 {
                return false;
            }
        }
        let Some(pos) = self.get_position(ctx) else {
            return false;
        };
        self.wanted_x = pos.x;
        self.wanted_y = pos.y;
        self.wanted_z = pos.z;
        self.force_trigger = false;
        true
    }

    /// `RandomStrollGoal.canContinueToUse` — `RandomStrollGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !ctx.nav.is_done() && !ctx.mob.has_controlling_passenger
    }

    /// `RandomStrollGoal.start` — `RandomStrollGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.move_to_xyz(
            ctx.world,
            ctx.mob,
            self.wanted_x,
            self.wanted_y,
            self.wanted_z,
            self.speed_modifier,
        );
    }

    /// `RandomStrollGoal.stop` — `RandomStrollGoal`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.stop();
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `WaterAvoidingRandomStrollGoal` — `WaterAvoidingRandomStrollGoal`
/// (the port keeps both stroll variants in [`RandomStrollGoal`]).
pub type WaterAvoidingRandomStrollGoal = RandomStrollGoal;

/// `StrollThroughVillageGoal` (`StrollThroughVillageGoal`): at night (`canUse` refuses a bright sky,
/// ) a mob within six sections of a village section (`isCloseToVillage(pos, 6)`, `ServerLevel`)
/// walks to a land position within 15 blocks (`LandRandomPos.getPos(mob, 15, 7, -sectionsToVillage)`), the
/// best of ten by how close its section is to the village. A 1-in-`reducedTickDelay(interval)` roll gates the search
/// . `tick` walks on, and when the path is done and the target is still more than 10 blocks off, steps 10
/// blocks toward it, or wanders at random when that move fails (`moveRandomly`).
pub struct StrollThroughVillageGoal {
    interval: i32,
    wanted: Option<BlockPos>,
}

impl StrollThroughVillageGoal {
    /// `StrollThroughVillageGoal(mob, interval)`: `interval` is `reducedTickDelay`ed.
    pub fn new(interval: i32) -> Self {
        Self { interval: crate::goal::reduced_tick_delay(interval), wanted: None }
    }

    /// `moveRandomly`: a heightmap position 8 blocks around the mob, moved to at speed 1.0.
    fn move_randomly(ctx: &mut GoalCtx<'_>) {
        let base = BlockPos::new(ctx.mob.pos.x.floor() as i32, ctx.mob.pos.y.floor() as i32, ctx.mob.pos.z.floor() as i32);
        let x = base.x - 8 + ctx.random.next_int(16);
        let z = base.z - 8 + ctx.random.next_int(16);
        let y = ctx.world.motion_blocking_height(x, z);
        ctx.nav.move_to_xyz(ctx.world, ctx.mob, x as f64, y as f64, z as f64, 1.0);
    }
}

impl Goal for StrollThroughVillageGoal {
    /// `StrollThroughVillageGoal.canUse`, in vanilla's order.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.has_controlling_passenger || ctx.mob.is_bright_outside {
            return false;
        }
        if ctx.random.next_int(self.interval) != 0 {
            return false;
        }
        let world = ctx.world;
        let here = BlockPos::new(ctx.mob.pos.x.floor() as i32, ctx.mob.pos.y.floor() as i32, ctx.mob.pos.z.floor() as i32);
        if world.sections_to_village(crate::world::SectionPos::of(here)) > 6 {
            return false;
        }
        let land = LandRandomPos::get_pos_weighted(ctx.mob, world, ctx.random, 15, 7, |p| {
            -(world.sections_to_village(crate::world::SectionPos::of(p)) as f64)
        });
        self.wanted = land.map(|v| BlockPos::new(v.x.floor() as i32, v.y.floor() as i32, v.z.floor() as i32));
        self.wanted.is_some()
    }

    /// `StrollThroughVillageGoal.canContinueToUse`: a wanted position, a path still running, and the
    /// navigation aimed at that position.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.wanted.is_some() && !ctx.nav.is_done() && ctx.nav.target_pos == self.wanted
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }

    /// `StrollThroughVillageGoal.tick`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(wanted) = self.wanted else { return };
        if !ctx.nav.is_done() || crate::brain::closer_to_center_than(wanted, ctx.mob.pos, 10.0) {
            return;
        }
        // `longDistanceTarget = atBottomCenterOf(wantedPos)`, pulled 40% of the way from the mob's position to it.
        let me = ctx.mob.pos;
        let long = Vec3::new(wanted.x as f64 + 0.5, wanted.y as f64, wanted.z as f64 + 0.5);
        let target = Vec3::new(
            long.x + (me.x - long.x) * 0.4,
            long.y + (me.y - long.y) * 0.4,
            long.z + (me.z - long.z) * 0.4,
        );
        // `moveTarget = (target - self).normalize() * 10 + self` (a zero vector normalizes to zero).
        let (dx, dy, dz) = (target.x - me.x, target.y - me.y, target.z - me.z);
        let len = (dx * dx + dy * dy + dz * dz).sqrt();
        let scale = if len > 0.0 { 10.0 / len } else { 0.0 };
        let move_target = Vec3::new(me.x + dx * scale, me.y + dy * scale, me.z + dz * scale);
        let path = BlockPos::new(move_target.x.floor() as i32, move_target.y.floor() as i32, move_target.z.floor() as i32);
        let y = ctx.world.motion_blocking_height(path.x, path.z);
        if !ctx.nav.move_to_xyz(ctx.world, ctx.mob, path.x as f64, y as f64, path.z as f64, 1.0) {
            Self::move_randomly(ctx);
        }
    }
}
