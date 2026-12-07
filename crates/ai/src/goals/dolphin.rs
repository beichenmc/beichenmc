//! Dolphin goals: `BreathAirGoal` (`Dolphin`), `TryFindLiquidGoal`
//! `MoveToItemGoal` (`Dolphin`, priority 7) and
//! `PlayWithItemsGoal` (`Dolphin`, priority 8), plus
//! `ItemGoal.drop` (`Dolphin`).
//!
//! Dropping is an `AiAction::DropMainHandItem` that the server drains, so the
//! goal never touches the world directly.

use mc_data::item::Item;
use crate::util::DefaultRandomPos;
use crate::world::is_water_state;
use mc_data::math::{Aabb, BlockPos, Vec3};

use crate::action::AiAction;
use crate::goal::{reduced_tick_delay, Flag, Flags, Goal, GoalCtx};
use crate::mth::{floor_f64, wrap_degrees};
use crate::pathfinder::PathComputationType;
use crate::targeting::TargetingConditions;
use crate::world::{entity_box, is_pathfindable, EntityRef, MobWorld};
use super::nearest_player;

/// `Dolphin.ALLOWED_ITEMS` (`Dolphin`): an `ItemEntity` with no pickup
/// delay that is alive and in water.
fn allowed_item(e: &EntityRef) -> bool {
    e.type_name == "minecraft:item" && !e.item_has_pickup_delay && e.is_alive && e.item_in_water
}

/// `Dolphin.MoveToItemGoal` search (`Dolphin`):
/// `getEntitiesOfClass(ItemEntity, getBoundingBox().inflate(8, 8, 8), ALLOWED_ITEMS)`.
/// `nearby_entities` takes a radius, so it is a superset; the exact box test
/// follows.
fn nearby_items(ctx: &GoalCtx<'_>) -> Vec<EntityRef> {
    let mob = &*ctx.mob;
    let hw = mob.bb_width as f64 * 0.5;
    let h = mob.bb_height as f64;
    let (x, y, z) = (mob.pos.x, mob.pos.y, mob.pos.z);
    let search = Aabb::new(
        x - hw - 8.0,
        y - 8.0,
        z - hw - 8.0,
        x + hw + 8.0,
        y + h + 8.0,
        z + hw + 8.0,
    );
    let range = (hw + 8.125) * std::f64::consts::SQRT_2 + h + 8.25;
    ctx.world
        .nearby_entities(mob.pos, range)
        .into_iter()
        .filter(|e| allowed_item(e) && entity_box(e).intersects(&search))
        .collect()
}

/// Block positions visited by `TryFindLiquidGoal.start` (`TryFindLiquidGoal`):
/// `BlockPos.betweenClosed(floor(x-2), floor(y-2), floor(z-2), floor(x+2), getBlockY(), floor(z+2))`.
/// Order is x fastest, then y, then z slowest (`core/BlockPos`).
fn liquid_scan(feet: Vec3) -> impl Iterator<Item = BlockPos> {
    let fx = floor_f64(feet.x);
    let fy = floor_f64(feet.y);
    let fz = floor_f64(feet.z);
    (fz - 2..=fz + 2).flat_map(move |z| {
        (fy - 2..=fy).flat_map(move |y| (fx - 2..=fx + 2).map(move |x| BlockPos::new(x, y, z)))
    })
}

/// `ItemGoal.drop` velocity (`Dolphin`), float arithmetic in
/// vanilla's order. `dir` and `pow2` are the two random draws.
fn drop_velocity(y_rot: f32, x_rot: f32, dir: f32, pow2: f32) -> Vec3 {
    use mc_worldgen::mth::{cos, sin};
    let pow = 0.3_f32;
    let yr = y_rot * 0.017453292_f32;
    let xr = x_rot * 0.017453292_f32;
    let vx = pow * -sin(yr as f64) * cos(xr as f64) + cos(dir as f64) * pow2;
    let vy = pow * sin(xr as f64) * 1.5_f32;
    let vz = pow * cos(yr as f64) * cos(xr as f64) + sin(dir as f64) * pow2;
    Vec3::new(vx as f64, vy as f64, vz as f64)
}

/// `ItemGoal.dropItem` (`Dolphin`) and `drop` (`Dolphin`).
/// Returns false, with no random draws, when the mouth is empty. Otherwise it
/// draws the direction and then `pow2`, pushes the drop, and clears the hand.
/// The server clears the equipment slot when it drains `DropMainHandItem`.
fn drop_item(ctx: &mut GoalCtx<'_>) -> bool {
    if ctx.mob.main_hand == Item::AIR {
        return false;
    }
    let dir = ctx.random.next_float() * 6.2831855_f32;
    let pow2 = 0.02_f32 * ctx.random.next_float();
    let vel = drop_velocity(ctx.mob.y_rot, ctx.mob.x_rot, dir, pow2);
    // `yHandPos = getEyeY() - 0.30000001192092896` (`Dolphin`).
    let pos = Vec3::new(
        ctx.mob.pos.x,
        ctx.eye_y() - 0.30000001192092896,
        ctx.mob.pos.z,
    );
    ctx.actions.push(AiAction::DropMainHandItem { pos, vel });
    ctx.mob.main_hand = Item::AIR;
    true
}

/// `BlockPos.neighborColumn(x, startY, z, endY)` (`core/BlockPos`):
/// the centre column, then north, east, south and west, each swept from
/// `startY` to `endY` inclusive. Column steps are `(dx, dz)` = `(0,0)`,
/// `(0,-1)`, `(1,0)`, `(0,1)`, `(-1,0)`.
fn neighbor_column(start: BlockPos, end_y: i32) -> impl Iterator<Item = BlockPos> {
    const COLUMNS: [(i32, i32); 5] = [(0, 0), (0, -1), (1, 0), (0, 1), (-1, 0)];
    let step = if end_y > start.y { 1 } else { -1 };
    let height = (end_y - start.y).abs() + 1;
    COLUMNS.into_iter().flat_map(move |(dx, dz)| {
        (0..height).map(move |i| BlockPos::new(start.x + dx, start.y + i * step, start.z + dz))
    })
}

/// `Entity.getInputVector` (`Entity`): the input scaled by
/// `speed`, normalised first when longer than one, then rotated by the yaw.
/// A squared input length under `1e-7` gives zero.
pub fn input_vector(input: Vec3, speed: f32, y_rot: f32) -> Vec3 {
    use mc_worldgen::mth::{cos, sin};
    let length_sq = input.x * input.x + input.y * input.y + input.z * input.z;
    if length_sq < 1.0E-7 {
        return Vec3::new(0.0, 0.0, 0.0);
    }
    let unit = if length_sq > 1.0 {
        let d = length_sq.sqrt();
        Vec3::new(input.x / d, input.y / d, input.z / d)
    } else {
        input
    };
    let speed = speed as f64;
    let (mx, my, mz) = (unit.x * speed, unit.y * speed, unit.z * speed);
    let yr = (y_rot * 0.017453292_f32) as f64;
    let s = f64::from(sin(yr));
    let c = f64::from(cos(yr));
    Vec3::new(mx * c - mz * s, my, mz * c + mx * s)
}

/// `BreathAirGoal.givesAir` (`BreathAirGoal`): no fluid, or a
/// bubble column, and pathable on land.
fn gives_air(world: &dyn MobWorld, pos: BlockPos) -> bool {
    let state = world.block_state(pos);
    (!state.physics().has_fluid || state.block().name() == "minecraft:bubble_column")
        && is_pathfindable(state, PathComputationType::Land)
}

/// `BreathAirGoal.findAirPosition` (`BreathAirGoal`): steer the
/// navigation to the first air cell in the neighbour columns, one block above
/// it. When none is found, the target is 8 blocks straight up.
fn find_air_position(ctx: &mut GoalCtx<'_>) {
    let x = floor_f64(ctx.mob.pos.x);
    let y = floor_f64(ctx.mob.pos.y);
    let z = floor_f64(ctx.mob.pos.z);
    let world = ctx.world;
    let dest = neighbor_column(BlockPos::new(x, y, z), y + 8)
        .find(|p| gives_air(world, *p))
        .unwrap_or_else(|| BlockPos::new(x, y + 8, z));
    ctx.nav.move_to_xyz(
        ctx.world,
        ctx.mob,
        dest.x as f64,
        (dest.y + 1) as f64,
        dest.z as f64,
        1.0,
    );
}

/// `BreathAirGoal` (`Dolphin`, priority 0, registered before
/// `TryFindLiquidGoal`). Runs while the air counter is below 140
/// (`BreathAirGoal`) and steers the mob toward air.
///
/// `BreathAirGoal`'s `tick` is `moveRelative(0.02F, input)` then `mob.move(MoverType.SELF, dm)` (`BreathAirGoal`),
/// emitted as `AiAction::MoveRelativeSelf`, the same ordering the follow-ridden goal uses.
#[derive(Default)]
pub struct BreathAirGoal;

impl BreathAirGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for BreathAirGoal {
    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }

    /// `BreathAirGoal.canUse` (`BreathAirGoal`). The default
    /// `canContinueToUse` is `canUse` (`BreathAirGoal`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.air_supply < 140
    }

    /// `BreathAirGoal.isInterruptable` (`BreathAirGoal`).
    fn is_interruptable(&self) -> bool {
        false
    }

    /// `BreathAirGoal.start` (`BreathAirGoal`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.stop();
        find_air_position(ctx);
    }

    /// `BreathAirGoal.tick` (`BreathAirGoal`): `findAirPosition`, then `moveRelative(0.02F, input)` and
    /// `move(SELF, dm)`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        find_air_position(ctx);
        ctx.actions.push(AiAction::MoveRelativeSelf {
            speed: 0.02,
            input: Vec3::new(ctx.mob.xxa as f64, ctx.mob.yya as f64, ctx.mob.zza as f64),
        });
    }
}

/// `TryFindLiquidGoal` (`Dolphin`, `FluidTags.DOLPHIN_TRIES_TO_FIND`
/// = water, `FluidTagsProvider`). `canUse`: on the ground and not in
/// water (`TryFindLiquidGoal`). `start`: steer to the first water
/// block in the scan, if any (`TryFindLiquidGoal`).
#[derive(Default)]
pub struct TryFindLiquidGoal;

impl TryFindLiquidGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for TryFindLiquidGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let feet = BlockPos::new(
            floor_f64(ctx.mob.pos.x),
            floor_f64(ctx.mob.pos.y),
            floor_f64(ctx.mob.pos.z),
        );
        ctx.mob.on_ground && !ctx.world.is_water(feet)
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        let found = liquid_scan(ctx.mob.pos).find(|p| ctx.world.is_water(*p));
        if let Some(p) = found {
            ctx.controls
                .move_control_mut()
                .set_wanted_position(p.x as f64, p.y as f64, p.z as f64, 1.0);
        }
    }
}

/// `Dolphin.MoveToItemGoal` (`Dolphin`).
#[derive(Default)]
pub struct DolphinMoveToItemGoal {
    /// `cooldown` (`Dolphin`): `tickCount` before which the goal is
    /// off. Set in `stop` to `tickCount + nextInt(100)` after a drop.
    cooldown: i32,
}

/// `1.2000000476837158` (`Dolphin`), the item-chase speed.
const DOLPHIN_ITEM_SPEED: f64 = 1.2000000476837158;

impl DolphinMoveToItemGoal {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Goal for DolphinMoveToItemGoal {
    fn flags(&self) -> Flags {
        Flags::MOVE
    }

    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if self.cooldown > ctx.mob.tick_count {
            return false;
        }
        !nearby_items(ctx).is_empty()
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some(item) = nearby_items(ctx).first() {
            ctx.nav
                .move_to_entity(ctx.world, ctx.mob, item, DOLPHIN_ITEM_SPEED);
            ctx.actions.push(AiAction::MobSound {
                name: "minecraft:entity.dolphin.play",
                volume: 1.0,
                pitch: 1.0,
            });
        }
        self.cooldown = 0;
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some(item) = nearby_items(ctx).first() {
            ctx.nav
                .move_to_entity(ctx.world, ctx.mob, item, DOLPHIN_ITEM_SPEED);
        }
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        if drop_item(ctx) {
            self.cooldown = ctx.mob.tick_count + ctx.random.next_int(100);
        }
    }
}

/// `Dolphin.PlayWithItemsGoal` (`Dolphin`): runs while the mouth
/// holds an item, and drops it on `stop` and each `tick`.
#[derive(Default)]
pub struct DolphinPlayWithItemsGoal;

impl DolphinPlayWithItemsGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for DolphinPlayWithItemsGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.main_hand != Item::AIR
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        drop_item(ctx);
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        drop_item(ctx);
    }
}

/// `Dolphin.SWIM_WITH_PLAYER_TARGETING` (`Dolphin`): `forNonCombat().range(10.0)
/// .ignoreLineOfSight()`.
fn swim_with_player_targeting() -> TargetingConditions {
    TargetingConditions::for_non_combat().range(10.0).ignore_line_of_sight()
}

/// `Dolphin.DolphinSwimWithPlayerGoal` (`Dolphin`, priority 2 at `Dolphin`,
/// speed 4.0). Swims toward the nearest swimming player within 10 blocks and grants them
/// `DOLPHINS_GRACE` for 100 ticks on start and on each 1-in-6 tick while they swim.
///
/// Divergence: vanilla rolls the 1-in-6 on `player.level().getRandom()`; the goal has only
/// the mob's stream (`GoalCtx::random`), so the roll draws from the dolphin's RNG.
pub struct DolphinSwimWithPlayerGoal {
    speed_modifier: f64,
    /// `player` (`Dolphin`), the nearest player found by `canUse`.
    player: Option<i32>,
}

impl DolphinSwimWithPlayerGoal {
    pub fn new(speed_modifier: f64) -> Self {
        Self {
            speed_modifier,
            player: None,
        }
    }
}

/// `MobEffects.DOLPHINS_GRACE` for `100` ticks (`Dolphin`).
fn dolphins_grace(target: i32) -> AiAction {
    AiAction::AddEffect {
        target: Some(target),
        effect: "minecraft:dolphins_grace",
        duration: 100,
        amplifier: 0,
    }
}

impl Goal for DolphinSwimWithPlayerGoal {
    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }

    /// `DolphinSwimWithPlayerGoal.canUse` (`Dolphin`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let origin = ctx.eye_y_vec();
        let found = nearest_player(ctx, &swim_with_player_targeting(), origin, |_| true);
        self.player = found.map(|p| p.id);
        let Some(id) = self.player else {
            return false;
        };
        ctx.world.player_is_swimming(id) && ctx.target().map(|t| t.id) != Some(id)
    }

    /// `DolphinSwimWithPlayerGoal.canContinueToUse` (`Dolphin`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(id) = self.player else {
            return false;
        };
        let Some(player) = ctx.world.entity_ref(id) else {
            return false;
        };
        ctx.world.player_is_swimming(id)
            && ctx.mob.distance_to_sqr_xyz(player.pos.x, player.pos.y, player.pos.z) < 256.0
    }

    /// `DolphinSwimWithPlayerGoal.start` (`Dolphin`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some(id) = self.player {
            ctx.actions.push(dolphins_grace(id));
        }
    }

    /// `DolphinSwimWithPlayerGoal.stop` (`Dolphin`).
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.player = None;
        ctx.nav.stop();
    }

    /// `DolphinSwimWithPlayerGoal.tick` (`Dolphin`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(id) = self.player else {
            return;
        };
        let Some(player) = ctx.world.entity_ref(id) else {
            return;
        };
        ctx.controls.look_control.set_look_at_target(
            &player,
            ctx.mob.max_head_y_rot + 20.0,
            ctx.mob.max_head_x_rot,
        );
        if ctx.mob.distance_to_sqr_xyz(player.pos.x, player.pos.y, player.pos.z) < 6.25 {
            ctx.nav.stop();
        } else {
            ctx.nav
                .move_to_entity(ctx.world, ctx.mob, &player, self.speed_modifier);
        }
        if ctx.world.player_is_swimming(id) && ctx.random.next_int(6) == 0 {
            ctx.actions.push(dolphins_grace(id));
        }
    }
}

/// Dolphin's `getMotionDirection()` (`Entity.getDirection` → `Direction.fromYRot`,
/// `Entity`, `Direction`): the cardinal step of the nearest
/// yaw quarter, `from2DDataValue(floor(yRot / 90 + 0.5) & 3)` over SOUTH, WEST, NORTH, EAST.
fn motion_step(y_rot: f32) -> (i32, i32) {
    match floor_f64(f64::from(y_rot) / 90.0 + 0.5) & 3 {
        0 => (0, 1),
        1 => (-1, 0),
        2 => (0, -1),
        _ => (1, 0),
    }
}

/// `Mth.rotLerp(a, from, to)` (`Mth`).
fn rot_lerp(a: f32, from: f32, to: f32) -> f32 {
    from + a * wrap_degrees(to - from)
}

/// `DolphinJumpGoal` (`Dolphin`, priority 5, interval 10). Launches the dolphin out of
/// the water when the three-block run ahead is clear water and air (`DolphinJumpGoal`),
/// then keeps its pitch following the velocity.
pub struct DolphinJumpGoal {
    /// `interval = reducedTickDelay(interval)` (`DolphinJumpGoal`).
    interval: i32,
    /// `breached` (`DolphinJumpGoal`): the dolphin has been in water at its feet.
    breached: bool,
}

/// `DolphinJumpGoal.STEPS_TO_CHECK` (`DolphinJumpGoal`).
const DOLPHIN_JUMP_STEPS: [i32; 6] = [0, 1, 4, 5, 6, 7];

impl DolphinJumpGoal {
    pub fn new(interval: i32) -> Self {
        Self {
            interval: reduced_tick_delay(interval),
            breached: false,
        }
    }
}

/// `DolphinJumpGoal.waterIsClear` (`DolphinJumpGoal`): water and not a
/// `#blocks_dolphin_jump` block at `dolphinPos + step * currentStep`.
fn jump_water_is_clear(world: &dyn MobWorld, feet: BlockPos, step: (i32, i32), i: i32) -> bool {
    let next = BlockPos::new(feet.x + step.0 * i, feet.y, feet.z + step.1 * i);
    world.is_water(next) && !world.block_state(next).is_in_tag("minecraft:blocks_dolphin_jump")
}

/// `DolphinJumpGoal.surfaceIsClear` (`DolphinJumpGoal`): air one and two blocks up.
fn jump_surface_is_clear(world: &dyn MobWorld, feet: BlockPos, step: (i32, i32), i: i32) -> bool {
    let x = feet.x + step.0 * i;
    let z = feet.z + step.1 * i;
    world.is_air(BlockPos::new(x, feet.y + 1, z)) && world.is_air(BlockPos::new(x, feet.y + 2, z))
}

impl Goal for DolphinJumpGoal {
    /// `JumpGoal` (`JumpGoal`): `MOVE` and `JUMP`.
    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Jump])
    }

    /// `DolphinJumpGoal.canUse` (`DolphinJumpGoal`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.random.next_int(self.interval) != 0 {
            return false;
        }
        let step = motion_step(ctx.mob.y_rot);
        let feet = BlockPos::new(
            floor_f64(ctx.mob.pos.x),
            floor_f64(ctx.mob.pos.y),
            floor_f64(ctx.mob.pos.z),
        );
        DOLPHIN_JUMP_STEPS.iter().all(|&i| {
            jump_water_is_clear(ctx.world, feet, step, i) && jump_surface_is_clear(ctx.world, feet, step, i)
        })
    }

    /// `DolphinJumpGoal.canContinueToUse` (`DolphinJumpGoal`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let yd = ctx.mob.delta_movement.y;
        (!(yd * yd < 0.029999999329447746)
            || ctx.mob.x_rot == 0.0
            || !(ctx.mob.x_rot.abs() < 10.0)
            || !ctx.mob.in_water)
            && !ctx.mob.on_ground
    }

    /// `DolphinJumpGoal.isInterruptable` (`DolphinJumpGoal`).
    fn is_interruptable(&self) -> bool {
        false
    }

    /// `DolphinJumpGoal.start` (`DolphinJumpGoal`): the launch velocity along the
    /// motion direction, then the navigation stops.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        let (sx, sz) = motion_step(ctx.mob.y_rot);
        let d = ctx.mob.delta_movement;
        ctx.mob.delta_movement = Vec3::new(
            d.x + f64::from(sx) * 0.6,
            d.y + 0.7,
            d.z + f64::from(sz) * 0.6,
        );
        ctx.nav.stop();
    }

    /// `DolphinJumpGoal.stop` (`DolphinJumpGoal`).
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.mob.x_rot = 0.0;
    }

    /// `DolphinJumpGoal.tick` (`DolphinJumpGoal`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let already_breached = self.breached;
        if !already_breached {
            let feet = BlockPos::new(
                floor_f64(ctx.mob.pos.x),
                floor_f64(ctx.mob.pos.y),
                floor_f64(ctx.mob.pos.z),
            );
            self.breached = ctx.world.is_water(feet);
        }
        if self.breached && !already_breached {
            // `playSound(SoundEvents.DOLPHIN_JUMP, 1.0F, 1.0F)` (`DolphinJumpGoal`).
            ctx.actions.push(AiAction::MobSound {
                name: "minecraft:entity.dolphin.jump",
                volume: 1.0,
                pitch: 1.0,
            });
        }
        let m = ctx.mob.delta_movement;
        if m.y * m.y < 0.029999999329447746 && ctx.mob.x_rot != 0.0 {
            ctx.mob.x_rot = rot_lerp(0.2, ctx.mob.x_rot, 0.0);
        } else if (m.x * m.x + m.y * m.y + m.z * m.z).sqrt() > 9.999999747378752E-6 {
            // `Math.atan2(-movement.y, horizontalDistance) * 57.2957763671875`.
            let horizontal = (m.x * m.x + m.z * m.z).sqrt();
            let rotation = (-m.y).atan2(horizontal) * 57.2957763671875;
            ctx.mob.x_rot = rotation as f32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liquid_scan_matches_vanilla_between_closed_order() {
        let pos: Vec<BlockPos> = liquid_scan(Vec3::new(0.5, 64.0, 0.5)).collect();
        // 5 (x) * 3 (y) * 5 (z) positions; y is floor(y)-2..=floor(y).
        assert_eq!(pos.len(), 75);
        assert_eq!(pos[0], BlockPos::new(-2, 62, -2));
        assert_eq!(pos[4], BlockPos::new(2, 62, -2));
        assert_eq!(pos[5], BlockPos::new(-2, 63, -2));
        assert_eq!(pos[15], BlockPos::new(-2, 62, -1));
        assert_eq!(pos[74], BlockPos::new(2, 64, 2));
    }

    #[test]
    fn drop_velocity_at_zero_rotation_matches_formula() {
        // yRot = xRot = 0: vx = 0.3*-0*1 + cos(0)*pow2 = pow2; vy = 0; vz = 0.3.
        let v = drop_velocity(0.0, 0.0, 0.0, 0.02);
        assert!((v.x - 0.02).abs() < 1e-6, "vx = {}", v.x);
        assert!(v.y.abs() < 1e-6, "vy = {}", v.y);
        assert!((v.z - 0.3).abs() < 1e-6, "vz = {}", v.z);
    }

    #[test]
    fn neighbor_column_visits_centre_then_nesw_bottom_up() {
        // `BlockPos.neighborColumn` (`BlockPos`): centre, then
        // north, east, south, west; each column from startY to endY inclusive.
        let pos: Vec<BlockPos> = neighbor_column(BlockPos::new(0, 10, 0), 18).collect();
        assert_eq!(pos.len(), 45);
        assert_eq!(pos[0], BlockPos::new(0, 10, 0));
        assert_eq!(pos[8], BlockPos::new(0, 18, 0));
        assert_eq!(pos[9], BlockPos::new(0, 10, -1));
        assert_eq!(pos[18], BlockPos::new(1, 10, 0));
        assert_eq!(pos[27], BlockPos::new(0, 10, 1));
        assert_eq!(pos[36], BlockPos::new(-1, 10, 0));
        assert_eq!(pos[44], BlockPos::new(-1, 18, 0));
    }

    #[test]
    fn input_vector_rotates_by_yaw_and_zero_input_is_zero() {
        let zero = input_vector(Vec3::new(0.0, 0.0, 0.0), 0.02, 0.0);
        assert!(zero.x == 0.0 && zero.y == 0.0 && zero.z == 0.0);
        // yRot 0: forward (+z) stays +z. yRot 90: x = -mz * sin(90) = -0.02.
        let fwd = input_vector(Vec3::new(0.0, 0.0, 1.0), 0.02, 0.0);
        assert!((fwd.z - 0.02).abs() < 1e-6 && fwd.x.abs() < 1e-6);
        let side = input_vector(Vec3::new(0.0, 0.0, 1.0), 0.02, 90.0);
        assert!((side.x + 0.02).abs() < 1e-6, "x = {}", side.x);
        assert!(side.z.abs() < 1e-6, "z = {}", side.z);
    }
}

/// `Dolphin.DolphinSwimToTreasureGoal` (`Dolphin`): priority 1,
/// not interruptible. Runs after the dolphin has been fed fish (`gotFish`) and has
/// enough air; it swims toward the nearest `#minecraft:dolphin_located` structure
/// (`findNearestMapStructure`, radius 50, `Dolphin`) and stops when it is
/// within four blocks of it or no structure exists.
pub struct DolphinSwimToTreasureGoal {
    stuck: bool,
}

impl DolphinSwimToTreasureGoal {
    pub fn new() -> Self {
        Self { stuck: false }
    }
}

/// `BlockPos.containing(x, y, z).closerToCenterThan(pos, dist)`: the centre of the block
/// at (`x`, `y`, `z`) is strictly closer than `dist` to `pos`.
fn block_centre_within(x: i32, y: i32, z: i32, pos: Vec3, dist: f64) -> bool {
    let dx = x as f64 + 0.5 - pos.x;
    let dy = y as f64 + 0.5 - pos.y;
    let dz = z as f64 + 0.5 - pos.z;
    dx * dx + dy * dy + dz * dz < dist * dist
}

/// `Dolphin.treasurePos` is within four blocks of the dolphin (`Dolphin`).
fn at_treasure(treasure: BlockPos, mob: &crate::world::PathMob) -> bool {
    block_centre_within(treasure.x, mob.pos.y.floor() as i32, treasure.z, mob.pos, 4.0)
}

impl Goal for DolphinSwimToTreasureGoal {
    fn is_interruptable(&self) -> bool {
        false
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }

    /// `canUse` (`Dolphin`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !ctx.world.dolphin_disable_treasure_searching()
            && ctx.mob.dolphin_got_fish
            && ctx.mob.air_supply >= 100
    }

    /// `canContinueToUse` (`Dolphin`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(treasure) = ctx.mob.dolphin_treasure_pos else { return false };
        !at_treasure(treasure, ctx.mob) && !self.stuck && ctx.mob.air_supply >= 100
    }

    /// `start` (`Dolphin`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.stuck = false;
        ctx.nav.stop();
        let from = BlockPos::new(
            ctx.mob.pos.x.floor() as i32,
            ctx.mob.pos.y.floor() as i32,
            ctx.mob.pos.z.floor() as i32,
        );
        match ctx.world.nearest_map_structure("#minecraft:dolphin_located", from, 50) {
            Some(treasure) => {
                ctx.mob.dolphin_treasure_pos = Some(treasure);
                // `level.broadcastEntityEvent(this.dolphin, (byte)38)` (`Dolphin`).
                ctx.actions.push(AiAction::EntityEvent(38));
            }
            None => self.stuck = true,
        }
    }

    /// `stop` (`Dolphin`): clears `gotFish` once the treasure is reached,
    /// unreachable, or missing. `treasurePos` itself stays set.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        let done = match ctx.mob.dolphin_treasure_pos {
            None => true,
            Some(treasure) => at_treasure(treasure, ctx.mob) || self.stuck,
        };
        if done {
            ctx.mob.dolphin_got_fish = false;
            ctx.actions.push(AiAction::DolphinSetGotFish(false));
        }
    }

    /// `tick` (`Dolphin`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(treasure) = ctx.mob.dolphin_treasure_pos else { return };
        let close_to_next = ctx
            .nav
            .target_pos
            .is_some_and(|t| block_centre_within(t.x, t.y, t.z, ctx.mob.pos, 12.0));
        if !(close_to_next || ctx.nav.is_done()) {
            return;
        }
        let target = Vec3::new(treasure.x as f64 + 0.5, treasure.y as f64 + 0.5, treasure.z as f64 + 0.5);
        let mut next = DefaultRandomPos::get_pos_towards(
            ctx.mob,
            ctx.world,
            ctx.random,
            16,
            1,
            target,
            0.39269909262657166,
        );
        if next.is_none() {
            next = DefaultRandomPos::get_pos_towards(
                ctx.mob,
                ctx.world,
                ctx.random,
                8,
                4,
                target,
                1.5707963705062866,
            );
        }
        if let Some(n) = next {
            let cell = BlockPos::new(n.x.floor() as i32, n.y.floor() as i32, n.z.floor() as i32);
            // `!getFluidState(next).is(WATER) || !getBlockState(next).isPathfindable(WATER)`.
            let water = is_water_state(ctx.world.block_state(cell));
            if !water || !ctx.world.is_pathfindable(cell, crate::pathfinder::PathComputationType::Water) {
                next = DefaultRandomPos::get_pos_towards(
                    ctx.mob,
                    ctx.world,
                    ctx.random,
                    8,
                    5,
                    target,
                    1.5707963705062866,
                );
            }
        }
        let Some(n) = next else {
            self.stuck = true;
            return;
        };
        ctx.controls.look_control.set_look_at(n.x, n.y, n.z, ctx.mob.max_head_y_rot + 20.0, ctx.mob.max_head_x_rot);
        ctx.nav.move_to_xyz(ctx.world, ctx.mob, n.x, n.y, n.z, 1.3);
        if ctx.random.next_int(self.adjusted_tick_delay(80)) == 0 {
            ctx.actions.push(AiAction::EntityEvent(38));
        }
    }
}
