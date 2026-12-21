//! Bee — `Bee`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! The hive interplay, in vanilla's terms:
//! - `Bee.BeeEnterHiveGoal` (`Bee`, priority 1) is [`BeeEnterHiveGoal`]: a bee within
//!   two blocks of its hive that `wantsToEnterHive` enters it through `BeehiveBlockEntity.addOccupant`
//!   (`gameplay::beehive::enter_hive`). A full hive drops the bee's `hive_pos`.
//! - `Bee.BeeLocateHiveGoal` (`Bee`, priority 5) is [`BeeLocateHiveGoal`]: a bee with no
//!   hive that wants one looks for a bee home with room within 20 blocks. The POI search runs on the
//!   host (`BeeLocateHive`), since it loads chunks.
//! - `Bee.BeeGoToHiveGoal` (`Bee`, priority 5) is [`BeeGoToHiveGoal`]: it paths to the
//!   hive on the bee's flying navigation, gives up after 2400 travelling ticks or a stall, and
//!   blacklists the hive it gave up on.
//! - `Bee.wantsToEnterHive` (`Bee`) is [`wants_to_enter_hive`]. Its inputs come from the
//!   bee's persisted fields (snapshotted into `PathMob.species` by [`fill_species`]) and from the
//!   world (the hive's fire, the `BEES_STAY_IN_HIVE` attribute).
//! - The tiredness counter (`ticksWithoutNectarSinceExitingHive`, `Bee`) counts every
//!   tick a bee has no nectar; past 3600 the bee wants its hive (`isTiredOfLookingForNectar`).
//! - The validity check (`ValidateHiveGoal`) runs each tick here: a hive whose block is gone is
//!   dropped (`Bee`), so the check's cadence differs from vanilla's 20-40 tick cooldown.
//!
//! Pollination is in `bee_flowers.rs` (`BeePollinateGoal` and the flower goals, `Bee`), so a bee
//! gains nectar. The hive trip is driven by tiredness, rain or the evening (`BEES_STAY_IN_HIVE`), and by
//! an emergency release; the hive's occupant list and release are `gameplay::beehive`.
//!
//! The attack path is the neutral-anger one (`gameplay::mobs::neutral`): a player's hit sets the bee's
//! target (`BeeHurtByOtherGoal`, `Bee`), `NeutralMob.updatePersistentAnger` records it
//! as the persistent anger target with a 400..=780 tick timer (`Bee`), and `BeeAttackGoal`
//! (`Bee`) flies the bee in while `isAngry() && !hasStung()`. The sting is
//! [`on_melee_hit_sting`] (`Bee.doHurtTarget`, `Bee`): a stinger and poison on the target,
//! `HasStung`, then `stopBeingAngry`. That flag starts the bee's own death countdown in [`pre_tick`]
//! (`customServerAiStep`, `Bee`), so a bee that stings dies within 1205 ticks.

use beichen_world::poi::{Occupancy, PoiTypeDef};
use mc_ai::goal::reduced_tick_delay;
use mc_ai::goals::MeleeAttackGoal;
use mc_ai::pathfinder::Path;
use mc_ai::util::AirRandomPos;
use mc_ai::world::BeeView;
use mc_ai::{AiAction, Flag, Flags, Goal, GoalCtx, PathMob};
use crate::mobs::bee_flowers;
use mc_data::math::{BlockPos, Vec3};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use beichen_gameplay_world::WorldOps as _;

/// `Bee` `isTiredOfLookingForNectar`: `ticksWithoutNectarSinceExitingHive > 3600`.
const TIRED_TICKS: i32 = 3600;
/// `Bee.dropHive` / `BeeLocateHiveGoal.start`: the ticks before the bee looks for a hive again.
const LOCATE_COOLDOWN: i32 = 200;
/// `BeeLocateHiveGoal.findNearbyHivesWithSpace`: the POI search radius (`getInRange(..., 20, ...)`).
const LOCATE_RADIUS: i32 = 20;
/// `BeeGoToHiveGoal.MAX_BLACKLISTED_TARGETS`.
const MAX_BLACKLISTED: usize = 3;
/// `BeeGoToHiveGoal.MAX_TRAVELLING_TICKS` (`adjustedTickDelay(2400)`).
const MAX_TRAVELLING_TICKS: i32 = 2400;
/// `BeeGoToHiveGoal.TICKS_BEFORE_HIVE_DROP`: a path that does not change for this long drops the hive.
const TICKS_BEFORE_HIVE_DROP: i32 = 60;
/// `Bee.STING_DEATH_COUNTDOWN` (`Bee`): the scale of the stung bee's death roll.
const STING_DEATH_COUNTDOWN: i32 = 1200;
/// `Bee.isTooFarAway` (`Bee`): `!closerThan(targetPos, 48)`.
const TOO_FAR_BLOCKS: i32 = 48;
/// `Bee.closerThan(hive, 16)`: the hive is near enough to path to it directly.
const DIRECT_PATH_BLOCKS: i32 = 16;
/// `AirRandomPos.getPosTowards`'s `maxXzRadiansFromDir` (`0.3141592741012573`).
const MAX_XZ_RADIANS: f64 = 0.314_159_274_101_257_3;

/// `Bee.wantsToEnterHive` (`Bee`): not on a stay-out countdown, not stung, not angry,
/// not pollinating (pollination is not ported, so never), has nectar or is tired of looking for it
/// or the environment keeps bees in (`BEES_STAY_IN_HIVE`), and the hive is not near fire.
pub fn wants_to_enter_hive(bee: &BeeView, bees_stay: bool, near_fire: bool) -> bool {
    bee.cannot_enter_hive_ticks <= 0
        && !bee.has_stung
        && !bee.angry
        && (bee.has_nectar || bee.ticks_without_nectar > TIRED_TICKS || bees_stay)
        && !near_fire
}

/// `BlockPos.closerToCenterThan(pos, d)`: the distance from the block's centre to `pos` is under `d`.
fn closer_to_center_than(block: BlockPos, pos: Vec3, d: f64) -> bool {
    let dx = block.x as f64 + 0.5 - pos.x;
    let dy = block.y as f64 + 0.5 - pos.y;
    let dz = block.z as f64 + 0.5 - pos.z;
    dx * dx + dy * dy + dz * dz < d * d
}

/// `BlockPos.closerThan(other, d)`: the block-to-block distance under `d` (`Bee.closerThan`).
pub fn closer_than(a: BlockPos, b: BlockPos, d: i32) -> bool {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz < d * d
}

/// `BlockPos.distSqr` as the sort key of `findNearbyHivesWithSpace`.
fn dist_sq(a: BlockPos, b: BlockPos) -> i64 {
    let (dx, dy, dz) = ((a.x - b.x) as i64, (a.y - b.y) as i64, (a.z - b.z) as i64);
    dx * dx + dy * dy + dz * dz
}

/// `BeeLocateHiveGoal.start` (`Bee`): from the candidate hives (nearest first, those
/// with room), the first one not blacklisted; when every candidate is blacklisted the blacklist is
/// cleared and the nearest is taken. `None` when there are no candidates. The `bool` is whether the
/// blacklist is cleared.
pub fn pick_hive(candidates: &[BlockPos], blacklist: &[BlockPos]) -> Option<(BlockPos, bool)> {
    if let Some(p) = candidates.iter().find(|p| !blacklist.contains(p)) {
        return Some((*p, false));
    }
    candidates.first().map(|p| (*p, true))
}

/// The bee's hive state as a goal reads it, from its persisted variant. `None` for a non-bee.
/// `game_time` decides `Bee.isAngry()` (`NeutralMob.isAngry`, `NeutralMob`).
pub fn species_view(mob: &MobData, game_time: i64) -> Option<BeeView> {
    let MobVariant::Bee {
        has_nectar,
        has_stung,
        cannot_enter_hive_ticks,
        ticks_since_pollination,
        hive_pos,
        anger_end_time,
        locate_hive_cooldown,
        flower_pos,
        flower_cooldown,
        crops_grown_since_pollination,
        ..
    } = &mob.variant
    else {
        return None;
    };
    Some(BeeView {
        hive_pos: *hive_pos,
        has_nectar: *has_nectar,
        has_stung: *has_stung,
        cannot_enter_hive_ticks: *cannot_enter_hive_ticks,
        ticks_without_nectar: *ticks_since_pollination,
        angry: *anger_end_time > game_time,
        locate_cooldown: *locate_hive_cooldown,
        flower_pos: *flower_pos,
        flower_cooldown: *flower_cooldown,
        crops_grown: *crops_grown_since_pollination,
    })
}

/// Snapshots a bee's hive state into `state.species.bee` (`PathMob.species`), before the goal pass.
/// Goals never write it; they push `AiAction`s the host applies to the variant.
pub fn fill_species(state: &mut PathMob, mob: &MobData, game_time: i64) {
    state.species.bee = species_view(mob, game_time);
}

/// Applies a bee's hive `AiAction` to its persisted variant or to the level: `Bee.setHivePos`,
/// `BeehiveBlockEntity.addOccupant` ([`crate::beehive::enter_hive`]), the hive search
/// ([`locate_hive`]), and `Bee.dropHive` ([`drop_hive`]).
pub fn apply_action(server: &mut beichen_state::ServerState, eid: i32, action: &AiAction) {
    match *action {
        AiAction::SetBeeHivePos(pos) => {
            if let Some(MobVariant::Bee { hive_pos, .. }) = bee_variant_mut(server, eid) {
                *hive_pos = pos;
            }
        }
        AiAction::BeeEnterHive { hive } => {
            crate::beehive::enter_hive(server, eid, hive);
        }
        AiAction::BeeLocateHive => locate_hive(server, eid),
        AiAction::BeeDropHive { blacklist } => drop_hive(server, eid, blacklist),
        // `Bee.setSavedFlowerPos` / `dropFlower` (`Bee`).
        AiAction::BeeSetFlower(pos) => {
            if let Some(MobVariant::Bee { flower_pos, flower_cooldown, .. }) = bee_variant_mut(server, eid) {
                *flower_pos = pos;
                if pos.is_none() {
                    *flower_cooldown = 40;
                }
            }
        }
        AiAction::BeeFlowerCooldown(value) => {
            if let Some(MobVariant::Bee { flower_cooldown, .. }) = bee_variant_mut(server, eid) {
                *flower_cooldown = value;
            }
        }
        // `Bee.setHasNectar` (`Bee`): gaining nectar resets the tiredness count.
        AiAction::BeeSetHasNectar(value) => {
            if let Some(MobVariant::Bee { has_nectar, ticks_since_pollination, .. }) = bee_variant_mut(server, eid) {
                *has_nectar = value;
                if value {
                    *ticks_since_pollination = 0;
                }
            }
        }
        AiAction::BeeResetTicksWithoutNectar => {
            if let Some(MobVariant::Bee { ticks_since_pollination, .. }) = bee_variant_mut(server, eid) {
                *ticks_since_pollination = 0;
            }
        }
        AiAction::BeeCropGrown => {
            if let Some(MobVariant::Bee { crops_grown_since_pollination, .. }) = bee_variant_mut(server, eid) {
                *crops_grown_since_pollination += 1;
            }
        }
        // `BeeGrowCropGoal`'s `Level.setBlockAndUpdate` (`Bee`).
        AiAction::SetBlockState { pos, state } => {
            use beichen_world::LevelAccess as _;
            let level = server.entity_level(eid);
            server.level_ctx(level).set_block(pos, state, beichen_world::update::flags::UPDATE_ALL);
        }
        _ => {}
    }
}

/// `Bee.registerGoals` (`Bee`): the attack goal at 0, the hive goals at their vanilla
/// priorities (enter 1, locate and go-to-hive 5), the flower goals (pollinate 4, known flower 6, grow
/// crops 7), and the two anger-driven target goals (hurt-by 1, become-angry-at-player 2). `BreedGoal`,
/// `TemptGoal`, `FollowParentGoal` and `FloatGoal` are not ported.
pub fn register_goals(mob: &mut MobData) {
    // `Bee` ctor (`Bee`):
    // `this.moveControl = new FlyingMoveControl<>(this, 20, true)`.
    mob.ai.controls.flying_move_control =
        Some(mc_ai::control::FlyingMoveControl::new(20, true));
    // `this.goalSelector.addGoal(0, new Bee.BeeAttackGoal(this, 1.399999976158142, true))`
    // (`Bee`).
    mob.ai.goals.add_goal(0, Box::new(BeeAttackGoal::new()));
    mob.ai.goals.add_goal(1, Box::new(BeeEnterHiveGoal));
    mob.ai.goals.add_goal(5, Box::new(BeeLocateHiveGoal));
    mob.ai.goals.add_goal(5, Box::new(BeeGoToHiveGoal::default()));
    // `this.goalSelector.addGoal(4, this.beePollinateGoal)`, `addGoal(6, goToKnownFlowerGoal)`,
    // `addGoal(7, new Bee.BeeGrowCropGoal())` (`Bee`).
    mob.ai.goals.add_goal(4, Box::new(crate::mobs::bee_flowers::BeePollinateGoal::default()));
    mob.ai.goals.add_goal(6, Box::new(crate::mobs::bee_flowers::BeeGoToKnownFlowerGoal::default()));
    mob.ai.goals.add_goal(7, Box::new(crate::mobs::bee_flowers::BeeGrowCropGoal));
    mob.ai.goals.add_goal(8, Box::new(crate::mobs::bee_flowers::BeeWanderGoal));
    // `this.targetSelector.addGoal(1, new Bee.BeeHurtByOtherGoal(this).setAlertOthers())` (`Bee`).
    mob.ai.targets.add_goal(1, Box::new(mc_ai::goals::BeeHurtByOtherGoal::new()));
    // `Bee.BeeBecomeAngryTargetGoal` (`Bee`): a player the bee is angry at.
    mob.ai.targets.add_goal(
        2,
        Box::new(
            mc_ai::goals::NearestAttackableTargetGoal::with_interval(
                mc_ai::goals::TargetKind::Player,
                10,
                true,
                false,
            )
            .with_neutral_anger(),
        ),
    );
}

/// `Bee.BeeAttackGoal` (`Bee`, priority 0 at `Bee`): a `MeleeAttackGoal` at speed
/// 1.4 that follows its target even when it cannot see it, gated on the bee being angry with its stinger
/// still in place. `MeleeAttackGoal.checkAndPerformAttack` calls `Mob.doHurtTarget`, whose bee tail
/// (the stinger, the poison and `setHasStung`) is the server's [`on_melee_hit_sting`].
struct BeeAttackGoal {
    inner: MeleeAttackGoal,
}

impl BeeAttackGoal {
    /// `new Bee.BeeAttackGoal(this, 1.399999976158142, true)` (`Bee`).
    fn new() -> Self {
        Self { inner: MeleeAttackGoal::new(1.4, true) }
    }

    /// `Bee.this.isAngry() && !Bee.this.hasStung()` (`Bee`).
    fn wants_to_sting(ctx: &GoalCtx<'_>) -> bool {
        ctx.mob.species.bee.is_some_and(|bee| bee.angry && !bee.has_stung)
    }
}

impl Goal for BeeAttackGoal {
    /// `BeeAttackGoal.canUse` (`Bee`): `super.canUse() && isAngry() && !hasStung()`. The
    /// super call runs first, as in vanilla, so its can-use cooldown and path cache advance even when
    /// the anger gate then refuses.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_use(ctx) && Self::wants_to_sting(ctx)
    }

    /// `BeeAttackGoal.canContinueToUse` (`Bee`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_continue_to_use(ctx) && Self::wants_to_sting(ctx)
    }

    fn is_interruptable(&self) -> bool {
        self.inner.is_interruptable()
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.start(ctx);
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
    }

    fn requires_update_every_tick(&self) -> bool {
        self.inner.requires_update_every_tick()
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.tick(ctx);
    }

    /// `BeeAttackGoal` adds no flags: the `MOVE|LOOK` pair is `MeleeAttackGoal`'s.
    fn flags(&self) -> Flags {
        self.inner.flags()
    }
}

/// `Bee.BeeEnterHiveGoal` (`Bee`): within two blocks of its hive, a bee that wants in
/// enters it while the hive has room. A full hive drops the bee's `hive_pos` (`Bee`).
struct BeeEnterHiveGoal;

impl Goal for BeeEnterHiveGoal {
    /// `BeeEnterHiveGoal.canBeeUse`: the bee has a hive, is within two blocks of its centre, wants in,
    /// and the hive exists. A full hive drops the bee's `hive_pos`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(bee) = ctx.mob.species.bee else { return false };
        let Some(hive) = bee.hive_pos else { return false };
        if !closer_to_center_than(hive, ctx.mob.pos, 2.0) {
            return false;
        }
        let bees_stay = ctx.world.bees_stay_in_hive(ctx.mob.block_position());
        let Some(hive_view) = ctx.world.hive_view(hive) else { return false };
        if !wants_to_enter_hive(&bee, bees_stay, hive_view.near_fire) {
            return false;
        }
        if hive_view.full {
            ctx.actions.push(AiAction::SetBeeHivePos(None));
            return false;
        }
        true
    }

    /// `BeeEnterHiveGoal.canBeeContinueToUse` is false: entering is one step.
    fn can_continue_to_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
        false
    }

    /// `BeeEnterHiveGoal.start`: `beehiveBlockEntity.addOccupant(bee)`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some(hive) = ctx.mob.species.bee.and_then(|b| b.hive_pos) {
            ctx.actions.push(AiAction::BeeEnterHive { hive });
        }
    }
}

/// `Bee.BeeLocateHiveGoal` (`Bee`): a bee with no hive, its locate cooldown spent, and
/// that wants in looks for one. The search itself is [`locate_hive`], applied by the host.
struct BeeLocateHiveGoal;

impl Goal for BeeLocateHiveGoal {
    /// `BeeLocateHiveGoal.canBeeUse`: `remainingCooldownBeforeLocatingNewHive == 0 && !hasHive() &&
    /// wantsToEnterHive()`. A bee with no hive has no hive to be near fire, so that input is false.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(bee) = ctx.mob.species.bee else { return false };
        if bee.locate_cooldown != 0 || bee.hive_pos.is_some() {
            return false;
        }
        wants_to_enter_hive(&bee, ctx.world.bees_stay_in_hive(ctx.mob.block_position()), false)
    }

    /// `BeeLocateHiveGoal.canBeeContinueToUse` is false: the search is one step.
    fn can_continue_to_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
        false
    }

    /// `BeeLocateHiveGoal.start`: the search, on the host.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::BeeLocateHive);
    }
}

/// `Bee.BeeGoToHiveGoal` (`Bee`): path to the hive while the bee wants in, the hive is
/// within 48 blocks, and the bee has not arrived. The travel counter, the stall counter and the path
/// the bee last followed belong to this goal, as they do in vanilla.
#[derive(Default)]
struct BeeGoToHiveGoal {
    travelling_ticks: i32,
    ticks_stuck: i32,
    last_path: Option<Path>,
}

impl BeeGoToHiveGoal {
    /// `BeeGoToHiveGoal.canBeeUse`: a hive within 48 blocks, the bee wants in, it has not arrived, and
    /// the hive block is still a beehive (`BlockTags.BEEHIVES`).
    fn hive_wanted(ctx: &GoalCtx<'_>) -> Option<BlockPos> {
        let bee = ctx.mob.species.bee?;
        let hive = bee.hive_pos?;
        let bee_block = ctx.mob.block_position();
        if !closer_than(hive, bee_block, TOO_FAR_BLOCKS) {
            return None;
        }
        if has_reached(ctx, hive) {
            return None;
        }
        if !ctx.world.block_state(hive).is_in_tag("minecraft:beehives") {
            return None;
        }
        let bees_stay = ctx.world.bees_stay_in_hive(bee_block);
        let near_fire = ctx.world.hive_view(hive).is_some_and(|v| v.near_fire);
        wants_to_enter_hive(&bee, bees_stay, near_fire).then_some(hive)
    }

    /// `BeeGoToHiveGoal.dropAndBlacklistHive` / `dropHive`: the hive is forgotten (the host applies it).
    fn drop_hive(ctx: &mut GoalCtx<'_>, blacklist: bool) {
        ctx.actions.push(AiAction::BeeDropHive { blacklist });
    }

    /// `BeeGoToHiveGoal.pathfindDirectlyTowards` (`Bee`): path to the hive's block with
    /// the `closeEnough` accuracy (1 within 3 blocks, else 2) at speed 1.0. `true` when the path reaches.
    fn pathfind_directly_towards(ctx: &mut GoalCtx<'_>, hive: BlockPos) -> bool {
        let bee_block = ctx.mob.block_position();
        let close_enough = if closer_than(hive, bee_block, 3) { 1 } else { 2 };
        ctx.nav.set_max_visited_nodes_multiplier(10.0);
        ctx.nav.move_to_xyz_within(
            ctx.world,
            ctx.mob,
            hive.x as f64,
            hive.y as f64,
            hive.z as f64,
            close_enough,
            1.0,
        );
        ctx.nav.path.as_ref().is_some_and(|p| p.can_reach())
    }
}

/// `hasReachedTarget` (`Bee`): within two blocks, or the followed path ends on the hive.
fn has_reached(ctx: &GoalCtx<'_>, hive: BlockPos) -> bool {
    if closer_than(hive, ctx.mob.block_position(), 2) {
        return true;
    }
    ctx.nav.path.as_ref().is_some_and(|p| p.target == hive && p.can_reach() && p.is_done())
}

/// `BeeGoToHiveGoal.pathfindRandomlyTowards` (`Bee`): a far hive (16 blocks or more) is
/// approached one random air point at a time, toward its bottom centre.
pub fn pathfind_randomly_towards(ctx: &mut GoalCtx<'_>, hive: BlockPos) {
    let target = Vec3::new(hive.x as f64 + 0.5, hive.y as f64, hive.z as f64 + 0.5);
    let bee_block = ctx.mob.block_position();
    let y_delta = target.y as i32 - bee_block.y;
    let y_adjust = if y_delta > 2 {
        4
    } else if y_delta < -2 {
        -4
    } else {
        0
    };
    let mut xz_dist = 6;
    let mut y_dist = 8;
    let manhattan = (bee_block.x - hive.x).abs() + (bee_block.y - hive.y).abs() + (bee_block.z - hive.z).abs();
    if manhattan < 15 {
        xz_dist = manhattan / 2;
        y_dist = manhattan / 2;
    }
    if let Some(next) = AirRandomPos::get_pos_towards(
        ctx.mob,
        ctx.world,
        ctx.random,
        xz_dist,
        y_dist,
        y_adjust,
        target,
        MAX_XZ_RADIANS,
    ) {
        ctx.nav.set_max_visited_nodes_multiplier(0.5);
        ctx.nav.move_to_xyz(ctx.world, ctx.mob, next.x, next.y, next.z, 1.0);
    }
}

impl Goal for BeeGoToHiveGoal {
    /// `BeeGoToHiveGoal.canBeeUse`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        Self::hive_wanted(ctx).is_some()
    }

    /// `BeeGoToHiveGoal.canBeeContinueToUse` is `canBeeUse`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        Self::hive_wanted(ctx).is_some()
    }

    /// `BeeGoToHiveGoal.start`: the counters restart.
    fn start(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.travelling_ticks = 0;
        self.ticks_stuck = 0;
    }

    /// `BeeGoToHiveGoal.stop`: the counters restart and the navigation stops.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.travelling_ticks = 0;
        self.ticks_stuck = 0;
        ctx.nav.stop();
        ctx.nav.reset_max_visited_nodes_multiplier();
    }

    /// `BeeGoToHiveGoal.tick` (`Bee`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(hive) = ctx.mob.species.bee.and_then(|b| b.hive_pos) else { return };
        self.travelling_ticks += 1;
        if self.travelling_ticks > reduced_tick_delay(MAX_TRAVELLING_TICKS) {
            Self::drop_hive(ctx, true);
            return;
        }
        if ctx.nav.is_in_progress() {
            return;
        }
        let bee_block = ctx.mob.block_position();
        if !closer_than(hive, bee_block, DIRECT_PATH_BLOCKS) {
            if closer_than(hive, bee_block, TOO_FAR_BLOCKS) {
                pathfind_randomly_towards(ctx, hive);
            } else {
                Self::drop_hive(ctx, false);
            }
            return;
        }
        if !Self::pathfind_directly_towards(ctx, hive) {
            Self::drop_hive(ctx, true);
            return;
        }
        let stuck = match (ctx.nav.path.as_ref(), self.last_path.as_ref()) {
            (Some(current), Some(last)) => current.same_as(Some(last)),
            _ => false,
        };
        if stuck {
            self.ticks_stuck += 1;
            if self.ticks_stuck > TICKS_BEFORE_HIVE_DROP {
                Self::drop_hive(ctx, false);
                self.ticks_stuck = 0;
            }
        } else {
            self.last_path = ctx.nav.path.clone();
        }
    }

    /// `BeeGoToHiveGoal` is a `MOVE` goal (`Bee`).
    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `BeehiveBlockEntity`-free search: the nearest bee home with room within [`LOCATE_RADIUS`] blocks
/// (`BeeLocateHiveGoal.findNearbyHivesWithSpace`), then [`pick_hive`]. The cooldown is set first, as
/// `start()` does (`Bee`).
pub fn locate_hive(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let level = e.level;
    let bee_block = BlockPos::new(e.pos.x.floor() as i32, e.pos.y.floor() as i32, e.pos.z.floor() as i32);
    let blacklist = match bee_variant_mut(server, eid) {
        Some(MobVariant::Bee { locate_hive_cooldown, hive_blacklist, .. }) => {
            *locate_hive_cooldown = LOCATE_COOLDOWN;
            hive_blacklist.clone()
        }
        _ => return,
    };
    let candidates: Vec<BlockPos> = {
        let lvl = server.level_mut(level);
        let is_bee_home = |t: &'static PoiTypeDef| t.name == "minecraft:beehive" || t.name == "minecraft:bee_nest";
        let mut found: Vec<BlockPos> = lvl
            .poi
            .get_in_range(is_bee_home, bee_block, LOCATE_RADIUS, Occupancy::Any)
            .into_iter()
            .map(|(p, _)| p)
            .filter(|p| lvl.world.beehive(*p).is_some_and(|h| !h.is_full()))
            .collect();
        found.sort_by_key(|p| dist_sq(*p, bee_block));
        found
    };
    let Some((hive, clear)) = pick_hive(&candidates, &blacklist) else { return };
    if let Some(MobVariant::Bee { hive_pos, hive_blacklist, .. }) = bee_variant_mut(server, eid) {
        *hive_pos = Some(hive);
        if clear {
            hive_blacklist.clear();
        }
    }
}

/// `Bee.dropHive` (`Bee`): forget the hive and restart the locate cooldown at 200. With
/// `blacklist` (`GoToHiveGoal.dropAndBlacklistHive`) the hive first joins the three-entry blacklist.
pub fn drop_hive(server: &mut beichen_state::ServerState, eid: i32, blacklist: bool) {
    if let Some(MobVariant::Bee { hive_pos, locate_hive_cooldown, hive_blacklist, .. }) =
        bee_variant_mut(server, eid)
    {
        if blacklist {
            if let Some(h) = *hive_pos {
                hive_blacklist.push(h);
                while hive_blacklist.len() > MAX_BLACKLISTED {
                    hive_blacklist.remove(0);
                }
            }
        }
        *hive_pos = None;
        *locate_hive_cooldown = LOCATE_COOLDOWN;
    }
}

/// The bee's position and hive state at the start of its tick; `None` for a non-bee.
fn bee_snapshot(server: &beichen_state::ServerState, eid: i32) -> Option<(Vec3, BeeView)> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let game_time = server.level(e.level).world_ticks.game_time();
    Some((e.pos, species_view(mob, game_time)?))
}

/// `ValidateFlowerGoal.start` (`Bee`): a saved flower that no longer attracts bees
/// is dropped, with the flower-search cooldown (`dropFlower`, `Bee`). Vanilla checks on
/// a 20-40 tick cooldown; this checks every 20 ticks.
fn validate_flower(server: &mut beichen_state::ServerState, eid: i32, flower: Option<BlockPos>) {
    let Some(flower) = flower else { return };
    if server.core().tick_count % 20 != 0 {
        return;
    }
    let level = server.entity_level(eid);
    let Some(state) = server.level(level).world.loaded_block_state(flower) else { return };
    if bee_flowers::attracts_bees(state) {
        return;
    }
    let cooldown = server.entity_random(eid).map(|r| 20 + r.next_int(40)).unwrap_or(40);
    if let Some(MobVariant::Bee { flower_pos, flower_cooldown, .. }) = bee_variant_mut(server, eid) {
        *flower_pos = None;
        *flower_cooldown = cooldown;
    }
}

/// The bee's variant, mutably; `None` for a non-bee.
pub fn bee_variant_mut(server: &mut beichen_state::ServerState, eid: i32) -> Option<&mut MobVariant> {
    match &mut server.entity_of_mut(eid)?.data {
        EntData::Mob(mob) if matches!(mob.variant, MobVariant::Bee { .. }) => Some(&mut mob.variant),
        _ => None,
    }
}

/// `Bee.doHurtTarget` (`Bee`) after a landed sting: a living target gains a stinger
/// (`livingTarget.setStingerCount(getStingerCount() + 1)`), the difficulty's poison (10 s on
/// normal, 18 s on hard, amplifier 0), `setHasStung(true)` (which resends the flags byte),
/// `stopBeingAngry()` (`NeutralMob`) and the sting sound (`SoundSource.NEUTRAL`
/// through `Entity.playSound`). The countdown to the bee's own death starts on the next tick
/// (`Bee.customServerAiStep`, `Bee`).
pub fn on_melee_hit_sting(server: &mut beichen_state::ServerState, bee: i32, target: i32) {
    let stingers = crate::entities::stuck_count(server, target, crate::entities::StuckKind::Stinger);
    crate::entities::set_stuck_count(
        server,
        target,
        crate::entities::StuckKind::Stinger,
        stingers + 1,
    );
    let poison_time = match server.core().config.difficulty.as_str() {
        "normal" => 10,
        "hard" => 18,
        _ => 0,
    };
    if poison_time > 0 {
        if let Some(poison) = mc_rules::effects::MobEffect::from_name("minecraft:poison") {
            let instance = mc_rules::effects::MobEffectInstance::new(poison, poison_time * 20);
            crate::mobs::apply_effect_to(server, target, instance);
        }
    }
    // `setHasStung(true)` (`Bee`) clears the roll on the same tick: `Bee.aiStep`'s
    // `shouldRoll` needs `!hasStung()`, and the sting lands inside `serverAiStep`, before `aiStep`
    // writes bit 1 back (`Bee`).
    let flags = match bee_variant_mut(server, bee) {
        Some(MobVariant::Bee { has_stung, has_nectar, rolling, .. }) => {
            *has_stung = true;
            *rolling = false;
            Some(beichen_player::entity::living::bee_flags_byte(*rolling, *has_stung, *has_nectar))
        }
        _ => None,
    };
    if let Some(flags) = flags {
        let pos = server.entity_of(bee).map(|e| e.pos).unwrap_or_default();
        if let Some(e) = server.entity_of_mut(bee) {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                18,
                mc_protocol::metadata::EntityDataValue::Byte(flags),
            ));
        }
        crate::entities::broadcast_sound(
            server,
            server.entity_level(bee),
            "minecraft:entity.bee.sting",
            pos,
            crate::entities::SoundSource::Neutral,
            1.0,
            1.0,
        );
    }
    // `Bee.doHurtTarget` (`Bee`): `this.stopBeingAngry()` — a bee has one sting per anger, so
    // the end time, the persistent target, the last-hurt-by and the live target all clear at once.
    crate::mobs::neutral::stop_being_angry(server, bee);
}

/// The bee's per-tick counters: the tiredness count (`Bee`), the stay-out countdown,
/// and the locate cooldown (`Bee.tick` runs it down, `Bee`).
fn store_counters(server: &mut beichen_state::ServerState, eid: i32, ticks_without_nectar: i32, stay_out: i32, locate: i32) {
    if let Some(MobVariant::Bee { ticks_since_pollination, cannot_enter_hive_ticks, locate_hive_cooldown, .. }) =
        bee_variant_mut(server, eid)
    {
        *ticks_since_pollination = ticks_without_nectar;
        *cannot_enter_hive_ticks = stay_out;
        *locate_hive_cooldown = locate;
    }
}

/// `Bee.aiStep`'s `shouldRoll` (`Bee`): `isAngry() && !hasStung() && target != null &&
/// target.distanceToSqr(this) < 4.0`.
fn wants_to_roll(angry: bool, has_stung: bool, target_distance_sqr: Option<f64>) -> bool {
    angry && !has_stung && target_distance_sqr.is_some_and(|d| d < 4.0)
}

/// `Bee.customServerAiStep`'s sting countdown (`Bee`): a stung bee counts `timeSinceSting`
/// up every tick, and on every fifth tick a `random.nextInt(clamp(1200 - timeSinceSting, 1, 1200))` roll
/// that comes up zero kills it (`hurtServer(damageSources().generic(), getHealth())`). The counter is
/// plain, unsaved state (`Bee`).
fn sting_death_tick(server: &mut beichen_state::ServerState, eid: i32, has_stung: bool) {
    if !has_stung {
        return;
    }
    let ticks = match bee_variant_mut(server, eid) {
        Some(MobVariant::Bee { time_since_sting, .. }) => {
            *time_since_sting += 1;
            *time_since_sting
        }
        _ => return,
    };
    if ticks % 5 != 0 {
        return;
    }
    let bound = (STING_DEATH_COUNTDOWN - ticks).clamp(1, STING_DEATH_COUNTDOWN);
    if server.entity_random(eid).map(|r| r.next_int(bound)).unwrap_or(1) != 0 {
        return;
    }
    let Some(health) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => Some(mob.living.health),
        _ => None,
    }) else {
        return;
    };
    let source = beichen_combat::health::mk_simple_source("minecraft:generic");
    crate::mobs::hurt_mob(server, eid, &source, health, None);
}

/// The per-tick hive bookkeeping: the counters, and the validity of the recorded hive. The approach
/// and the entry are the goals.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    crate::mobs::neutral::update_persistent_anger(server, eid, false);
    // `ResetUniversalAngerTargetGoal(this, true)` (`Bee`).
    crate::mobs::neutral::reset_universal_anger(server, eid, true);
    let Some((pos, bee)) = bee_snapshot(server, eid) else { return };
    // `Bee.aiStep` (`Bee`): an angry, un-stung bee whose target is within two blocks rolls
    // (`setRolling`, `DATA_FLAGS_ID` bit 1) — the client's dive pose. Plain, unsaved state, so the
    // client only learns it from this push.
    let target_dist_sqr = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => mob.ai.state.target.as_ref().map(|t| {
            let (dx, dy, dz) = (t.pos.x - pos.x, t.pos.y - pos.y, t.pos.z - pos.z);
            dx * dx + dy * dy + dz * dz
        }),
        _ => None,
    });
    let should_roll = wants_to_roll(bee.angry, bee.has_stung, target_dist_sqr);
    if let Some(MobVariant::Bee { rolling, has_stung, has_nectar, .. }) = bee_variant_mut(server, eid) {
        if *rolling != should_roll {
            *rolling = should_roll;
            // Bit 1 is the only bit this write can move, so the flags byte really changed and
            // `SynchedEntityData.set` dirties slot 18 exactly once (`Bee`).
            let flags = beichen_player::entity::living::bee_flags_byte(*rolling, *has_stung, *has_nectar);
            let item = mc_protocol::metadata::EntityDataItem::new(
                18,
                mc_protocol::metadata::EntityDataValue::Byte(flags),
            );
            if let Some(e) = server.entity_of_mut(eid) {
                e.push_meta(item);
            }
        }
    }
    // `Bee.aiStep` (`Bee`): a bee with no nectar counts one more tick toward tiredness.
    let ticks_without_nectar =
        if bee.has_nectar { bee.ticks_without_nectar } else { bee.ticks_without_nectar + 1 };
    // The stay-out countdown runs down by one a tick (`Bee` sets it).
    let stay_out = if bee.cannot_enter_hive_ticks > 0 {
        bee.cannot_enter_hive_ticks - 1
    } else {
        bee.cannot_enter_hive_ticks
    };
    let locate = if bee.locate_cooldown > 0 { bee.locate_cooldown - 1 } else { bee.locate_cooldown };
    store_counters(server, eid, ticks_without_nectar, stay_out, locate);
    // `Bee.customServerAiStep` (`Bee`): the stung bee's death countdown.
    sting_death_tick(server, eid, bee.has_stung);
    // `Bee.tick` (`Bee`): `remainingCooldownBeforeLocatingNewFlower` runs down by one each tick. The pollinate
    // goal reads it from the snapshot (`BeePollinateGoal.canBeeUse`), so without this it never reaches zero.
    if let Some(MobVariant::Bee { flower_cooldown, .. }) = bee_variant_mut(server, eid) {
        if *flower_cooldown > 0 {
            *flower_cooldown -= 1;
        }
    }
    validate_flower(server, eid, bee.flower_pos);
    let Some(hive) = bee.hive_pos else { return };
    let level = server.entity_level(eid);
    let Some(state) = server.level(level).world.loaded_block_state(hive) else { return };
    if !state.is_in_tag("minecraft:beehives") {
        // `ValidateHiveGoal` (`Bee`): the hive is gone, so `dropHive` (`Bee`).
        drop_hive(server, eid, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bee(has_nectar: bool, ticks: i32, stay: i32) -> BeeView {
        BeeView {
            hive_pos: Some(BlockPos::new(0, 201, 0)),
            has_nectar,
            has_stung: false,
            cannot_enter_hive_ticks: stay,
            ticks_without_nectar: ticks,
            angry: false,
            locate_cooldown: 0,
            flower_pos: None,
            flower_cooldown: 0,
            crops_grown: 0,
        }
    }

    /// `Bee.wantsToEnterHive`: nectar, tiredness past 3600, or the environment keeps the bee in
    /// wants in; a stay-out, a stinger, an angry bee, or a hive near fire refuse.
    #[test]
    fn wants_to_enter_follows_the_vanilla_gates() {
        assert!(wants_to_enter_hive(&bee(true, 0, 0), false, false), "nectar");
        assert!(wants_to_enter_hive(&bee(false, 3601, 0), false, false), "tired past 3600");
        assert!(!wants_to_enter_hive(&bee(false, 3600, 0), false, false), "3600 is not past it");
        assert!(wants_to_enter_hive(&bee(false, 0, 0), true, false), "BEES_STAY_IN_HIVE");
        assert!(!wants_to_enter_hive(&bee(true, 0, 1), false, false), "a stay-out countdown");
        assert!(!wants_to_enter_hive(&bee(true, 0, 0), false, true), "a hive near fire");
        let stung = BeeView { has_stung: true, ..bee(true, 0, 0) };
        assert!(!wants_to_enter_hive(&stung, false, false), "a stung bee");
        let angry = BeeView { angry: true, ..bee(true, 0, 0) };
        assert!(!wants_to_enter_hive(&angry, false, false), "an angry bee");
    }

    /// `Bee.aiStep`'s `shouldRoll` (`Bee`): angry, un-stung, and the target within two
    /// blocks (`distanceToSqr < 4.0`). A stung or calm bee never rolls, and neither does a bee with no
    /// target.
    #[test]
    fn a_bee_rolls_only_when_angry_unstung_and_close_to_its_target() {
        assert!(wants_to_roll(true, false, Some(3.99)));
        assert!(!wants_to_roll(true, false, Some(4.0)), "4.0 is not within two blocks");
        assert!(!wants_to_roll(true, false, None), "no target, no roll");
        assert!(!wants_to_roll(true, true, Some(0.25)), "a stung bee does not roll");
        assert!(!wants_to_roll(false, false, Some(0.25)), "a calm bee does not roll");
    }

    /// `BlockPos.closerToCenterThan`: the hive's centre is (0.5, 201.5, 0.5); two blocks is the reach.
    #[test]
    fn a_bee_enters_within_two_blocks_of_the_hive_centre() {
        let hive = BlockPos::new(0, 201, 0);
        assert!(closer_to_center_than(hive, Vec3::new(0.5, 201.5, 2.4), 2.0));
        assert!(!closer_to_center_than(hive, Vec3::new(0.5, 201.5, 2.6), 2.0));
    }

    /// `Bee.isTooFarAway` is `!closerThan(pos, 48)`: 47 blocks is near, 48 is too far.
    #[test]
    fn a_hive_48_blocks_away_is_too_far() {
        let hive = BlockPos::new(0, 201, 0);
        assert!(closer_than(hive, BlockPos::new(47, 201, 0), TOO_FAR_BLOCKS));
        assert!(!closer_than(hive, BlockPos::new(48, 201, 0), TOO_FAR_BLOCKS));
    }

    /// `BeeLocateHiveGoal.start`: the nearest hive not blacklisted; with all blacklisted, the nearest and
    /// the blacklist clears; no candidates, nothing.
    #[test]
    fn the_locate_goal_skips_blacklisted_hives_and_clears_when_all_are_listed() {
        let a = BlockPos::new(1, 64, 0);
        let b = BlockPos::new(5, 64, 0);
        assert_eq!(pick_hive(&[a, b], &[]), Some((a, false)));
        assert_eq!(pick_hive(&[a, b], &[a]), Some((b, false)), "the nearest not listed");
        assert_eq!(pick_hive(&[a, b], &[a, b]), Some((a, true)), "all listed: the nearest, and clear");
        assert_eq!(pick_hive(&[], &[a]), None);
    }
}
