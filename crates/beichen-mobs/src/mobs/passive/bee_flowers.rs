//! The bee's flower goals (`Bee`): `BeePollinateGoal` (priority 4),
//! `BeeGoToKnownFlowerGoal` (priority 6), `BeeGrowCropGoal` (priority 7) and
//! the flower validity check (`ValidateFlowerGoal`, run from [`super::bee::pre_tick`]).
//!
//! Nectar: a bee that pollinates for more than 400 successful ticks gains nectar when the goal stops
//! (`BeePollinateGoal.stop`, `Bee`). A bee with nectar grows crops below it while its
//! hive is valid (`BeeGrowCropGoal`), at most ten times per trip (`numCropsGrownSincePollination`).
//!
//! Not modelled: the pollination and bee-pollinate sounds (no sound action) and cave vines (their
//! bonemeal step).

use std::collections::HashMap;

use mc_ai::util::{AirAndWaterRandomPos, HoverRandomPos, ManhattanBox};
use mc_ai::{AiAction, Flag, Flags, Goal, GoalCtx};
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};

use mc_ai::goal::reduced_tick_delay as reduced_delay;

use crate::mobs::bee::closer_than;

/// `BeePollinateGoal.MIN_POLLINATION_TICKS` is the `successfulPollinatingTicks > 400` test
/// (`hasPollinatedLongEnough`, `Bee`).
const POLLINATED_LONG_ENOUGH: i32 = 400;
/// `MAX_POLLINATING_TICKS` (`Bee`).
const MAX_POLLINATING_TICKS: i32 = 600;
/// `ARRIVAL_THRESHOLD` (`Bee`).
const ARRIVAL_THRESHOLD: f64 = 0.1;
/// `POSITION_CHANGE_CHANCE` (`Bee`): the 1-in-25 hover re-pick.
const POSITION_CHANGE_CHANCE: i32 = 25;
/// `SPEED_MODIFIER` (`Bee`).
const POLLINATE_SPEED: f64 = 0.349_999_994_039_535_5;
/// `HOVER_HEIGHT_WITHIN_FLOWER` (`Bee`).
const HOVER_HEIGHT: f64 = 0.600_000_023_841_857_9;
/// `HOVER_POS_OFFSET` (`Bee`): the random hover offset, as a half-width.
const HOVER_POS_OFFSET: f32 = 0.333_333_34;
/// `FLOWER_SEARCH_RADIUS` (`Bee`).
const FLOWER_SEARCH_RADIUS: i32 = 5;
/// The unreachable-flower memory (`findNearbyFlower`, `Bee`).
const UNREACHABLE_FLOWER_TICKS: i64 = 600;
/// `BeeGoToKnownFlowerGoal.MAX_TRAVELLING_TICKS` (`Bee`).
const MAX_FLOWER_TRAVELLING_TICKS: i32 = 2400;
/// `BeeGrowCropGoal.GROW_CHANCE` (`Bee`).
const GROW_CHANCE: i32 = 30;
/// The crops a bee grows per trip (`BeeGrowCropGoal.canBeeUse`, `Bee`).
const MAX_CROPS_GROWN: i32 = 10;

/// `BlockState.getValueOrElse(WATERLOGGED, false)` and `Bee.attractsBees` (`Bee`): a
/// `#minecraft:bee_attractive` block that is not waterlogged, and a sunflower only by its upper half.
pub fn attracts_bees(state: BlockState) -> bool {
    if !state.is_in_tag("minecraft:bee_attractive") {
        return false;
    }
    if state.property("waterlogged") == Some("true") {
        return false;
    }
    if state.block().name() == "minecraft:sunflower" {
        return state.property("half") == Some("upper");
    }
    true
}

/// `Vec3.atBottomCenterOf(pos)` (`Bee`).
fn bottom_centre(pos: BlockPos) -> Vec3 {
    Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5)
}

fn dist(a: Vec3, b: Vec3) -> f64 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2) + (a.z - b.z).powi(2)).sqrt()
}

/// `Bee.setWantedPos` (`Bee`): the flying move control at the hover speed.
fn set_wanted_pos(ctx: &mut GoalCtx<'_>, pos: Vec3) {
    if let Some(flying) = ctx.controls.flying_move_control.as_mut() {
        flying.inner.set_wanted_position(pos.x, pos.y, pos.z, POLLINATE_SPEED);
    }
}

/// `BeePollinateGoal` (`Bee`).
#[derive(Default)]
pub struct BeePollinateGoal {
    successful_ticks: i32,
    pollinating_ticks: i32,
    pollinating: bool,
    hover_pos: Option<Vec3>,
    /// `unreachableFlowerCache`: flower position → the game time it is unreachable until.
    unreachable: HashMap<(i32, i32, i32), i64>,
}

impl BeePollinateGoal {
    fn raining(ctx: &GoalCtx<'_>) -> bool {
        ctx.world.is_raining()
    }

    /// `findNearbyFlower` (`Bee`): the first attractive flower in the 5-block Manhattan
    /// box that the bee can path to with reach 1. Flowers that failed are kept for 600 ticks.
    fn find_nearby_flower(&mut self, ctx: &mut GoalCtx<'_>) -> Option<BlockPos> {
        let now = ctx.world.game_time();
        let bee_block = ctx.mob.block_position();
        let mut next_cache = HashMap::new();
        let mut found = None;
        for pos in ManhattanBox::new(bee_block, FLOWER_SEARCH_RADIUS, FLOWER_SEARCH_RADIUS, FLOWER_SEARCH_RADIUS) {
            if !attracts_bees(ctx.world.block_state(pos)) {
                continue;
            }
            let key = (pos.x, pos.y, pos.z);
            let until = self.unreachable.get(&key).copied().unwrap_or(i64::MIN);
            if now < until {
                next_cache.insert(key, until);
                continue;
            }
            let reachable = ctx.nav.create_path(ctx.world, ctx.mob, pos, 1).is_some_and(|p| p.can_reach());
            if reachable {
                found = Some(pos);
                break;
            }
            next_cache.insert(key, now + UNREACHABLE_FLOWER_TICKS);
        }
        self.unreachable = next_cache;
        found
    }
}

impl Goal for BeePollinateGoal {
    /// `BeePollinateGoal.canBeeUse` (`Bee`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(bee) = ctx.mob.species.bee else { return false };
        if bee.flower_cooldown > 0 || bee.has_nectar || Self::raining(ctx) {
            return false;
        }
        match self.find_nearby_flower(ctx) {
            Some(pos) => {
                ctx.actions.push(AiAction::BeeSetFlower(Some(pos)));
                ctx.nav.move_to_xyz(ctx.world, ctx.mob, pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5, 1.2);
                true
            }
            None => {
                // `remainingCooldownBeforeLocatingNewFlower = Mth.nextInt(random, 20, 60)`.
                let cooldown = 20 + ctx.random.next_int(40);
                ctx.actions.push(AiAction::BeeFlowerCooldown(cooldown));
                false
            }
        }
    }

    /// `BeePollinateGoal.canBeeContinueToUse` (`Bee`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if !self.pollinating {
            return false;
        }
        if ctx.mob.species.bee.and_then(|b| b.flower_pos).is_none() {
            return false;
        }
        if Self::raining(ctx) {
            return false;
        }
        if self.successful_ticks > POLLINATED_LONG_ENOUGH {
            ctx.random.next_float() < 0.2
        } else {
            true
        }
    }

    /// `BeePollinateGoal.start` (`Bee`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.successful_ticks = 0;
        self.pollinating_ticks = 0;
        self.pollinating = true;
        ctx.actions.push(AiAction::BeeResetTicksWithoutNectar);
    }

    /// `BeePollinateGoal.stop` (`Bee`): nectar after a long enough visit, then the
    /// flower search cools down for 200 ticks.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        if self.successful_ticks > POLLINATED_LONG_ENOUGH {
            ctx.actions.push(AiAction::BeeSetHasNectar(true));
        }
        self.pollinating = false;
        ctx.nav.stop();
        ctx.actions.push(AiAction::BeeFlowerCooldown(200));
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `BeePollinateGoal.tick` (`Bee`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(flower) = ctx.mob.species.bee.and_then(|b| b.flower_pos) else { return };
        self.pollinating_ticks += 1;
        if self.pollinating_ticks > MAX_POLLINATING_TICKS {
            // `Bee.dropFlower` then `remainingCooldownBeforeLocatingNewFlower = 200`.
            ctx.actions.push(AiAction::BeeSetFlower(None));
            ctx.actions.push(AiAction::BeeFlowerCooldown(200));
            self.pollinating = false;
            return;
        }
        let centre = bottom_centre(flower);
        let flower_pos = Vec3::new(centre.x, centre.y + HOVER_HEIGHT, centre.z);
        let pos = ctx.mob.pos;
        if dist(flower_pos, pos) > 1.0 {
            self.hover_pos = Some(flower_pos);
            if let Some(hover) = self.hover_pos {
                set_wanted_pos(ctx, hover);
            }
            return;
        }
        let hover = *self.hover_pos.get_or_insert(flower_pos);
        let arrived = dist(pos, hover) <= ARRIVAL_THRESHOLD;
        let mut should_set_wanted = true;
        if arrived {
            if ctx.random.next_int(POSITION_CHANGE_CHANCE) == 0 {
                let dx = ((ctx.random.next_float() * 2.0 - 1.0) * HOVER_POS_OFFSET) as f64;
                let dz = ((ctx.random.next_float() * 2.0 - 1.0) * HOVER_POS_OFFSET) as f64;
                self.hover_pos = Some(Vec3::new(flower_pos.x + dx, flower_pos.y, flower_pos.z + dz));
                ctx.nav.stop();
            } else {
                should_set_wanted = false;
            }
            ctx.controls.look_control.set_look_at(
                flower_pos.x,
                flower_pos.y,
                flower_pos.z,
                ctx.mob.max_head_y_rot,
                ctx.mob.max_head_x_rot,
            );
        }
        if should_set_wanted {
            if let Some(h) = self.hover_pos {
                set_wanted_pos(ctx, h);
            }
        }
        self.successful_ticks += 1;
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `BeeGoToKnownFlowerGoal` (`Bee`): a bee with a saved flower that has gone a long time
/// without nectar flies back to it, when it has no hive.
#[derive(Default)]
pub struct BeeGoToKnownFlowerGoal {
    travelling_ticks: i32,
}

impl BeeGoToKnownFlowerGoal {
    fn wanted(ctx: &GoalCtx<'_>) -> Option<BlockPos> {
        let bee = ctx.mob.species.bee?;
        let flower = bee.flower_pos?;
        let wants = bee.ticks_without_nectar > 600;
        (bee.hive_pos.is_none() && wants && !closer_than(flower, ctx.mob.block_position(), 2)).then_some(flower)
    }
}

impl Goal for BeeGoToKnownFlowerGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        Self::wanted(ctx).is_some()
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        Self::wanted(ctx).is_some()
    }

    fn start(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.travelling_ticks = 0;
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.travelling_ticks = 0;
        ctx.nav.stop();
        ctx.nav.reset_max_visited_nodes_multiplier();
    }

    /// `BeeGoToKnownFlowerGoal.tick` (`Bee`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(flower) = ctx.mob.species.bee.and_then(|b| b.flower_pos) else { return };
        self.travelling_ticks += 1;
        if self.travelling_ticks > reduced_delay(MAX_FLOWER_TRAVELLING_TICKS) {
            ctx.actions.push(AiAction::BeeSetFlower(None));
        } else if !ctx.nav.is_in_progress() {
            if !closer_than(flower, ctx.mob.block_position(), 48) {
                ctx.actions.push(AiAction::BeeSetFlower(None));
            } else {
                crate::mobs::bee::pathfind_randomly_towards(ctx, flower);
            }
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `BeeGrowCropGoal` (`Bee`): a bee with nectar and a valid hive pollinates the crops
/// under it, one growth step per successful roll, up to ten per trip.
/// `Bee.BeeWanderGoal` (priority 8): keeps an idle bee flying in the air
/// instead of dropping to the ground with `no_gravity = false`. Picks a target
/// 1..=3 blocks above solid ground via `HoverRandomPos` (falling back to
/// `AirAndWaterRandomPos`), steered toward the bee's hive when far away.
pub struct BeeWanderGoal;

impl BeeWanderGoal {
    const MAX_DISTANCE_FROM_HIVE: i32 = 22;
    const HALF_PI: f64 = 1.5707963705062866;

    fn find_pos(ctx: &mut GoalCtx<'_>) -> Option<Vec3> {
        let (dx, dz) = match ctx.mob.species.bee.and_then(|b| b.hive_pos) {
            Some(hive)
                if !closer_than(hive, ctx.mob.block_position(), Self::MAX_DISTANCE_FROM_HIVE)
                    && closer_than(hive, ctx.mob.block_position(), 48) =>
            {
                let x = hive.x as f64 + 0.5 - ctx.mob.pos.x;
                let z = hive.z as f64 + 0.5 - ctx.mob.pos.z;
                let len = (x * x + z * z).sqrt();
                if len > 1.0e-6 { (x / len, z / len) } else { (1.0, 0.0) }
            }
            _ => {
                let view = mc_rules::projectile::calculate_view_vector(ctx.mob.x_rot, ctx.mob.y_rot);
                (view.x, view.z)
            }
        };
        HoverRandomPos::get_pos(ctx.mob, ctx.world, ctx.random, 8, 7, dx, dz, Self::HALF_PI, 3, 1)
            .or_else(|| {
                AirAndWaterRandomPos::get_pos(ctx.mob, ctx.world, ctx.random, 8, 4, -2, dx, dz, Self::HALF_PI)
            })
    }
}

impl Goal for BeeWanderGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.nav.is_done() && ctx.random.next_int(10) == 0
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.nav.is_in_progress()
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some(pos) = Self::find_pos(ctx) {
            ctx.nav.move_to_xyz(ctx.world, ctx.mob, pos.x, pos.y, pos.z, 1.0);
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

#[derive(Default)]
pub struct BeeGrowCropGoal;

impl BeeGrowCropGoal {
    fn wanted(ctx: &mut GoalCtx<'_>) -> bool {
        let Some(bee) = ctx.mob.species.bee else { return false };
        if bee.crops_grown >= MAX_CROPS_GROWN {
            return false;
        }
        if ctx.random.next_float() < 0.3 {
            return false;
        }
        let hive_valid = bee.hive_pos.is_some_and(|h| ctx.world.block_state(h).is_in_tag("minecraft:beehives"));
        bee.has_nectar && hive_valid
    }
}

/// The next growth state of a bee-growable block (`BeeGrowCropGoal.tick`, `Bee`): a
/// crop's `age` (wheat, carrots and potatoes to 7, beetroots to 3), a stem's `age` below 7, and a
/// sweet berry bush's `age` below 3.
pub fn grown_state(state: BlockState) -> Option<BlockState> {
    let name = state.block().name();
    let age: i32 = state.property("age")?.parse().ok()?;
    let max = if mc_data::tags::block_contains("minecraft:crops", state.block().0) {
        if name == "minecraft:beetroots" { 3 } else { 7 }
    } else if name == "minecraft:pumpkin_stem" || name == "minecraft:melon_stem" {
        7
    } else if name == "minecraft:sweet_berry_bush" {
        3
    } else {
        return None;
    };
    if age >= max {
        return None;
    }
    let next = (age + 1).to_string();
    mc_data::block::state_from_name_and_props(name, &[("age", next.as_str())])
}

impl Goal for BeeGrowCropGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        Self::wanted(ctx)
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        Self::wanted(ctx)
    }

    /// `BeeGrowCropGoal.tick` (`Bee`): every `adjustedTickDelay(30)` ticks on average,
    /// the blocks one and two below the bee are grown.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if ctx.random.next_int(reduced_delay(GROW_CHANCE)) != 0 {
            return;
        }
        let bee_block = ctx.mob.block_position();
        for i in 1..=2 {
            let pos = BlockPos::new(bee_block.x, bee_block.y - i, bee_block.z);
            let state = ctx.world.block_state(pos);
            if !state.is_in_tag("minecraft:bee_growables") {
                continue;
            }
            if let Some(next) = grown_state(state) {
                ctx.actions.push(AiAction::SetBlockState { pos, state: next });
                ctx.actions.push(AiAction::BeeCropGrown);
            }
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[])
    }
}
