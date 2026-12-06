//! `Raider` / `PatrollingMonster` goals (the illager family's shared AI).
//!
//! Vanilla anchors (26.1.2): `Raider.HoldGroundAttackGoal`
//! (`Raider`) and `PatrollingMonster.LongDistancePatrolGoal`
//! (`PatrollingMonster`).
//!
//! Vanilla anchors (26.2) for the raid goals: `PathfindToRaidGoal`
//! (`PathfindToRaidGoal`), `Raider.ObtainRaidLeaderBannerGoal`
//! (`Raider`), `Raider.RaiderCelebration`
//! (`Raider`) and `Raider.RaiderMoveThroughVillageGoal`
//! (`Raider`).
//!
//! Documented deviations:
//! - `ObtainRaidLeaderBannerGoal`'s banner filter (`Raider.ALLOWED_ITEMS`,
//!   `Raider`) also rejects items with pickup delay; the port's
//!   `EntityRef` carries no pickup-delay field, so it filters on alive + the
//!   white-banner item only.
//! - `RaiderMoveThroughVillageGoal` gets its HOME POIs from
//!   [`crate::world::MobWorld::home_pois`] (a server-resolved section
//!   cache) instead of the POI manager; the sphere filter and the shuffled
//!   pick run here with the mob's RNG.
//! - `PatrollingMonster.finalizeSpawn`'s patrol-leader roll/banner is applied
//!   by the server's `finalize_spawn` (`gameplay::spawning`), not here.

use std::collections::HashMap;

use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};

use crate::action::AiAction;
use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::pathfinder::Path;
use crate::util::DefaultRandomPos;
use crate::world::PathMob;

/// `Raider.HoldGroundAttackGoal` — `Raider`.
///
/// Holds position when a patrolling raider has a target it cannot see or
/// reach: itself only looks and shouts, it does not path. When the goal
/// stops (the target came into the radius and `setAggressive(true)` ran, or
/// the goal was superseded) every nearby raider takes the target and the
/// aggressive flag.
pub struct HoldGroundAttackGoal {
    hostile_radius_sqr: f32,
}

impl HoldGroundAttackGoal {
    /// `new Raider.HoldGroundAttackGoal(mob, hostileRadius)`
    /// (`Raider`).
    pub fn new(hostile_radius: f32) -> Self {
        Self { hostile_radius_sqr: hostile_radius * hostile_radius }
    }

    /// `Raider.HoldGroundAttackGoal.tick`'s ambient-sound roll
    /// (`Raider`): `mob.playAmbientSound()` at 1/50.
    fn ambient_sound(mob: &PathMob) -> Option<&'static str> {
        Some(match mc_data::entity::EntityType(mob.type_id).name() {
            "minecraft:vindicator" => "minecraft:entity.vindicator.ambient",
            "minecraft:pillager" => "minecraft:entity.pillager.ambient",
            "minecraft:evoker" => "minecraft:entity.evoker.ambient",
            "minecraft:illusioner" => "minecraft:entity.illusioner.ambient",
            _ => return None,
        })
    }
}

impl Goal for HoldGroundAttackGoal {
    /// `Raider.HoldGroundAttackGoal.canUse` (`Raider`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let last_hurt_by_player = ctx
            .mob
            .last_hurt_by_mob
            .as_ref()
            .map(|e| e.is_player)
            .unwrap_or(false);
        // `this.mob.getCurrentRaid() == null` (`Raider`).
        !ctx.mob.has_raid
            && ctx.mob.patrolling
            && ctx.mob.target.is_some()
            && !ctx.mob.aggressive
            && !last_hurt_by_player
    }

    /// `Raider.HoldGroundAttackGoal.start` (`Raider`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.stop();
        if let Some(target) = ctx.mob.target {
            ctx.actions.push(AiAction::RaiderShout { target: target.id, aggressive: false });
        }
    }

    /// `Raider.HoldGroundAttackGoal.stop` (`Raider`).
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some(target) = ctx.mob.target {
            ctx.actions.push(AiAction::RaiderShout { target: target.id, aggressive: true });
            ctx.set_aggressive(true);
        }
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `Raider.HoldGroundAttackGoal.tick` (`Raider`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(target) = ctx.mob.target.clone() else { return };
        if ctx.mob.distance_to_sqr_ref(&target) > self.hostile_radius_sqr as f64 {
            ctx.controls.look_control.set_look_at_target(&target, 30.0, 30.0);
            if ctx.random.next_int(50) == 0 {
                if let Some(name) = Self::ambient_sound(ctx.mob) {
                    ctx.actions.push(AiAction::MobSoundVoice { name });
                }
            }
        } else {
            ctx.set_aggressive(true);
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}

/// `PatrollingMonster.LongDistancePatrolGoal` — `PatrollingMonster`.
///
/// Registered at priority 4 for every patrolling monster
/// (`PatrollingMonster.registerGoals`, speeds `0.7`/`0.595`).
pub struct LongDistancePatrolGoal {
    speed_modifier: f64,
    leader_speed_modifier: f64,
    cooldown_until: i64,
}

impl LongDistancePatrolGoal {
    /// `new LongDistancePatrolGoal(mob, speedModifier, leaderSpeedModifier)`.
    pub fn new(speed_modifier: f64, leader_speed_modifier: f64) -> Self {
        Self { speed_modifier, leader_speed_modifier, cooldown_until: -1 }
    }

    /// `PatrollingMonster.findPatrolTarget` (`PatrollingMonster`).
    fn find_patrol_target(ctx: &mut GoalCtx<'_>) {
        let pos = ctx.mob.block_position();
        ctx.mob.patrol_target = Some(BlockPos::new(
            pos.x - 500 + ctx.random.next_int(1000),
            pos.y,
            pos.z - 500 + ctx.random.next_int(1000),
        ));
        ctx.mob.patrolling = true;
    }

    /// `PatrollingMonster.moveRandomly` (`PatrollingMonster`).
    fn move_randomly(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let pos = ctx.mob.block_position();
        let x = pos.x - 8 + ctx.random.next_int(16);
        let z = pos.z - 8 + ctx.random.next_int(16);
        let y = ctx.world.motion_blocking_height(x, z);
        ctx.nav
            .move_to_xyz(ctx.world, ctx.mob, x as f64, y as f64, z as f64, self.speed_modifier)
    }

    /// The `PatrollingMonster.class` companions scan
    /// (`PatrollingMonster`): patrolling monsters with
    /// `canJoinPatrol()` inside `bb.inflate(16.0)`.
    fn companions(ctx: &GoalCtx<'_>) -> Vec<crate::world::EntityRef> {
        let origin = ctx.mob.pos;
        ctx.world
            .entities_in_box(origin, 16.0, 16.0, 16.0)
            .into_iter()
            .filter(|e| {
                e.id != ctx.mob.eid
                    && is_patrolling_monster(&e.type_name)
                    && e.is_alive
            })
            .collect()
    }
}

/// The `Raider` class family (`Raider`) — the `#minecraft:raiders`
/// entity-type tag (`data/minecraft/tags/entity_type/raiders.json`):
/// evoker, pillager, ravager, vindicator, illusioner, witch.
pub fn is_raider_type(type_name: &str) -> bool {
    matches!(
        type_name,
        "minecraft:vindicator"
            | "minecraft:pillager"
            | "minecraft:evoker"
            | "minecraft:illusioner"
            | "minecraft:witch"
            | "minecraft:ravager"
    )
}

/// `EntityType` names of the `PatrollingMonster` subclasses (vindicator,
/// pillager, evoker, illusioner).
pub fn is_patrolling_monster(type_name: &str) -> bool {
    matches!(
        type_name,
        "minecraft:vindicator"
            | "minecraft:pillager"
            | "minecraft:evoker"
            | "minecraft:illusioner"
    )
}

impl Goal for LongDistancePatrolGoal {
    /// `LongDistancePatrolGoal.canUse` (`PatrollingMonster`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let on_cooldown = ctx.world.game_time() < self.cooldown_until;
        ctx.mob.patrolling
            && ctx.mob.target.is_none()
            && !ctx.mob.has_controlling_passenger
            && ctx.mob.patrol_target.is_some()
            && !on_cooldown
    }

    /// `LongDistancePatrolGoal.tick` (`PatrollingMonster`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if !ctx.nav.is_done() {
            return;
        }
        let patrol_leader = ctx.mob.patrol_leader;
        let companions = Self::companions(ctx);
        if ctx.mob.patrolling && companions.is_empty() {
            // `mob.setPatrolling(false)`.
            ctx.mob.patrolling = false;
            return;
        }
        let Some(patrol_target) = ctx.mob.patrol_target else { return };
        let mob_pos = ctx.mob.pos;
        let target_center = Vec3::new(
            patrol_target.x as f64 + 0.5,
            patrol_target.y as f64,
            patrol_target.z as f64 + 0.5,
        );
        let center_dist = {
            let dx = mob_pos.x - target_center.x;
            let dy = mob_pos.y - target_center.y;
            let dz = mob_pos.z - target_center.z;
            (dx * dx + dy * dy + dz * dz).sqrt()
        };
        if patrol_leader && center_dist < 10.0 {
            Self::find_patrol_target(ctx);
            return;
        }
        // `Vec3 longDistanceTarget = Vec3.atBottomCenterOf(patrolTarget)`;
        // `longDistanceTarget = self.subtract(longDistanceTarget).yRot(90)
        //  .scale(0.4).add(longDistanceTarget)`.
        let long_distance_target = {
            let distance = Vec3::new(
                mob_pos.x - target_center.x,
                mob_pos.y - target_center.y,
                mob_pos.z - target_center.z,
            );
            // `Vec3.yRot(90)`: cos 0, sin 1 → (z, y, -x).
            let rotated = Vec3::new(distance.z, distance.y, -distance.x);
            Vec3::new(
                rotated.x * 0.4 + target_center.x,
                rotated.y * 0.4 + target_center.y,
                rotated.z * 0.4 + target_center.z,
            )
        };
        // `moveTarget = longDistanceTarget.subtract(self).normalize()
        //  .scale(10.0).add(self)`.
        let delta = Vec3::new(
            long_distance_target.x - mob_pos.x,
            long_distance_target.y - mob_pos.y,
            long_distance_target.z - mob_pos.z,
        );
        let len = (delta.x * delta.x + delta.y * delta.y + delta.z * delta.z).sqrt();
        let move_target = if len > 1.0e-7 {
            Vec3::new(
                delta.x / len * 10.0 + mob_pos.x,
                delta.y / len * 10.0 + mob_pos.y,
                delta.z / len * 10.0 + mob_pos.z,
            )
        } else {
            mob_pos
        };
        let mut path_target = BlockPos::new(
            move_target.x.floor() as i32,
            move_target.y.floor() as i32,
            move_target.z.floor() as i32,
        );
        path_target.y = ctx.world.motion_blocking_height(path_target.x, path_target.z);
        let speed = if patrol_leader { self.leader_speed_modifier } else { self.speed_modifier };
        let moved = ctx.nav.move_to_xyz(
            ctx.world,
            ctx.mob,
            path_target.x as f64,
            path_target.y as f64,
            path_target.z as f64,
            speed,
        );
        if !moved {
            self.move_randomly(ctx);
            self.cooldown_until = ctx.world.game_time() + 200;
        } else if patrol_leader {
            ctx.actions.push(AiAction::SetPatrolTargetNearby { pos: path_target });
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `Vindicator.VindicatorJohnnyAttackGoal` (`Vindicator`):
/// `NearestAttackableTargetGoal<LivingEntity>(mob, LivingEntity.class, 0,
/// true, true, (target, level) -> target.attackable())` gated on `isJohnny`.
pub struct JohnnyAttackGoal {
    inner: crate::goals::NearestAttackableTargetGoal,
}

impl JohnnyAttackGoal {
    pub fn new() -> Self {
        Self {
            inner: crate::goals::NearestAttackableTargetGoal::with_interval(
                crate::goals::TargetKind::Any,
                0,
                true,
                true,
            )
            // `LivingEntity.attackable()`: any living entity except
            // creative/spectator players.
            .with_selector(|e| !(e.is_player && (e.is_creative || e.is_spectator))),
        }
    }
}

impl Goal for JohnnyAttackGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.johnny && self.inner.can_use(ctx)
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_continue_to_use(ctx)
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.start(ctx);
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
    }

    fn flags(&self) -> Flags {
        self.inner.flags()
    }
}

/// `PathfindToRaidGoal` — `PathfindToRaidGoal`.
///
/// Registered at priority 3 by `Raider.registerGoals`
/// (`Raider`). While the raid is active and the raider is outside
/// the village it strolls toward the raid center and recruits nearby idle
/// raiders every 20 ticks.
pub struct PathfindToRaidGoal {
    recruitment_tick: i32,
}

impl PathfindToRaidGoal {
    pub fn new() -> Self {
        Self { recruitment_tick: 0 }
    }
}

impl Default for PathfindToRaidGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for PathfindToRaidGoal {
    /// `PathfindToRaidGoal.canUse`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.target.is_none()
            && !ctx.mob.has_controlling_passenger
            && ctx.mob.raid_active
            && !ctx.mob.raid_over
            && !ctx.mob.raid_in_village
    }

    /// `PathfindToRaidGoal.canContinueToUse`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.raid_active && !ctx.mob.raid_over && !ctx.mob.raid_in_village
    }

    /// `PathfindToRaidGoal.tick`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if !ctx.mob.raid_active {
            return;
        }
        // `if (this.mob.tickCount > this.recruitmentTick)`.
        if ctx.mob.tick_count > self.recruitment_tick {
            self.recruitment_tick = ctx.mob.tick_count + 20;
            ctx.actions.push(AiAction::RecruitRaidNearby);
        }
        // `if (!this.mob.isPathFinding())`.
        if !ctx.nav.is_done() {
            return;
        }
        let Some(center) = ctx.mob.raid_center else { return };
        let center_vec = Vec3::new(
            center.x as f64 + 0.5,
            center.y as f64,
            center.z as f64 + 0.5,
        );
        if let Some(pos) = DefaultRandomPos::get_pos_towards(
            ctx.mob,
            ctx.world,
            ctx.random,
            15,
            4,
            center_vec,
            1.5707963705062866,
        ) {
            ctx.nav
                .move_to_xyz(ctx.world, ctx.mob, pos.x, pos.y, pos.z, 1.0);
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `Raider.RaiderMoveThroughVillageGoal` — `Raider`.
///
/// Registered at priority 4 (`Raider`) with speed 1.05 and
/// `distanceToPoi = 1`. Walks from HOME to HOME through the village while a
/// raid is active, remembering the last three visited POIs.
pub struct RaiderMoveThroughVillageGoal {
    speed_modifier: f64,
    distance_to_poi: i32,
    poi_pos: BlockPos,
    visited: Vec<BlockPos>,
    stuck: bool,
}

impl RaiderMoveThroughVillageGoal {
    pub fn new(speed_modifier: f64, distance_to_poi: i32) -> Self {
        Self {
            speed_modifier,
            distance_to_poi,
            poi_pos: BlockPos::ZERO,
            visited: Vec::new(),
            stuck: false,
        }
    }

    /// `Raider.RaiderMoveThroughVillageGoal.isValidRaid` (`Raider`).
    fn is_valid_raid(ctx: &GoalCtx<'_>) -> bool {
        ctx.mob.raid_active && !ctx.mob.raid_over
    }

    /// `Raider.RaiderMoveThroughVillageGoal.hasSuitablePoi` (`Raider`):
    /// `poiManager.getRandom(HOME, this::hasNotVisited, ANY, pos, 48, random)`
    /// over the server-resolved HOME list, reproducing `getInRange`'s sphere
    /// test and `Util.toShuffledList`'s Fisher-Yates order.
    fn has_suitable_poi(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        // No HOME POI near the raider's section: skip the allocation.
        if ctx.world.home_pois().is_empty() {
            return false;
        }
        let pos = ctx.mob.block_position();
        let radius_sqr = 48.0 * 48.0;
        let mut candidates: Vec<BlockPos> = ctx
            .world
            .home_pois()
            .iter()
            .copied()
            .filter(|p| {
                let dx = (p.x - pos.x) as f64;
                let dy = (p.y - pos.y) as f64;
                let dz = (p.z - pos.z) as f64;
                dx * dx + dy * dy + dz * dz <= radius_sqr
            })
            .collect();
        for i in (1..candidates.len()).rev() {
            let j = ctx.random.next_int((i + 1) as i32) as usize;
            candidates.swap(i, j);
        }
        let Some(p) = candidates
            .into_iter()
            .find(|p| self.has_not_visited(p))
        else {
            return false;
        };
        self.poi_pos = p;
        true
    }

    /// `Raider.RaiderMoveThroughVillageGoal.hasNotVisited` (`Raider`): a POI is
    /// eligible unless it is one of the last visited ones.
    fn has_not_visited(&self, poi: &BlockPos) -> bool {
        !self.visited.contains(poi)
    }

    /// `Raider.RaiderMoveThroughVillageGoal.updateVisited` (`Raider`).
    fn update_visited(&mut self) {
        if self.visited.len() > 2 {
            self.visited.remove(0);
        }
    }

    /// `BlockPos.closerToCenterThan(position, distance)`.
    fn poi_closer_than(poi: BlockPos, mob: &PathMob, distance: f64) -> bool {
        mob.distance_to_sqr_xyz(poi.x as f64 + 0.5, poi.y as f64 + 0.5, poi.z as f64 + 0.5)
            < distance * distance
    }
}

impl Goal for RaiderMoveThroughVillageGoal {
    /// `RaiderMoveThroughVillageGoal.canUse`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.update_visited();
        Self::is_valid_raid(ctx) && self.has_suitable_poi(ctx) && ctx.mob.target.is_none()
    }

    /// `RaiderMoveThroughVillageGoal.canContinueToUse`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.nav.is_done() {
            return false;
        }
        ctx.mob.target.is_none()
            && !Self::poi_closer_than(
                self.poi_pos,
                ctx.mob,
                ctx.mob.bb_width as f64 + self.distance_to_poi as f64,
            )
            && !self.stuck
    }

    /// `RaiderMoveThroughVillageGoal.stop`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        if Self::poi_closer_than(self.poi_pos, ctx.mob, self.distance_to_poi as f64) {
            self.visited.push(self.poi_pos);
        }
    }

    /// `RaiderMoveThroughVillageGoal.start`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.mob.no_action_time = 0;
        ctx.nav.move_to_xyz(
            ctx.world,
            ctx.mob,
            self.poi_pos.x as f64,
            self.poi_pos.y as f64,
            self.poi_pos.z as f64,
            self.speed_modifier,
        );
        self.stuck = false;
    }

    /// `RaiderMoveThroughVillageGoal.tick`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if !ctx.nav.is_done() {
            return;
        }
        let poi_vec = Vec3::new(
            self.poi_pos.x as f64 + 0.5,
            self.poi_pos.y as f64,
            self.poi_pos.z as f64 + 0.5,
        );
        let next = DefaultRandomPos::get_pos_towards(
            ctx.mob,
            ctx.world,
            ctx.random,
            16,
            7,
            poi_vec,
            0.3141592741012573,
        )
        .or_else(|| {
            DefaultRandomPos::get_pos_towards(
                ctx.mob,
                ctx.world,
                ctx.random,
                8,
                7,
                poi_vec,
                1.5707963705062866,
            )
        });
        match next {
            Some(pos) => {
                ctx.nav.move_to_xyz(
                    ctx.world,
                    ctx.mob,
                    pos.x,
                    pos.y,
                    pos.z,
                    self.speed_modifier,
                );
            }
            None => self.stuck = true,
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `Raider.ObtainRaidLeaderBannerGoal` — `Raider`.
///
/// Registered at priority 1 (`Raider`). Paths to a dropped ominous
/// banner (`white_banner`) inside the follow range and picks it up; the
/// pickup half runs through [`AiAction::PickUpRaidBanner`] because the goal
/// cannot mutate the item entity or the raid's leader map.
pub struct ObtainRaidLeaderBannerGoal {
    /// `Int2LongOpenHashMap unreachableBannerCache` — banner id → game time.
    unreachable: HashMap<i32, i64>,
    path: Option<Path>,
    pursued: Option<i32>,
}

impl ObtainRaidLeaderBannerGoal {
    pub fn new() -> Self {
        Self {
            unreachable: HashMap::new(),
            path: None,
            pursued: None,
        }
    }

    /// `Raider.ALLOWED_ITEMS` (`Raider`).
    fn allowed(item: Option<Item>, is_alive: bool) -> bool {
        is_alive && item == Item::from_name("minecraft:white_banner")
    }

    /// `ObtainRaidLeaderBannerGoal.cannotPickUpBanner`.
    fn cannot_pick_up_banner(ctx: &GoalCtx<'_>) -> bool {
        if !ctx.mob.raid_active {
            return true;
        }
        if ctx.mob.raid_over {
            return true;
        }
        // `canBeLeader()` — `PatrollingMonster.canBeLeader` returns true and
        // no `Raider` subclass overrides it (`PatrollingMonster`).
        if ctx.mob.head_item == Item::from_name("minecraft:white_banner").unwrap_or(Item::AIR) {
            return true;
        }
        // `leader != null && leader.isAlive()`.
        ctx.mob.raid_has_live_leader
    }
}

impl Default for ObtainRaidLeaderBannerGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for ObtainRaidLeaderBannerGoal {
    /// `ObtainRaidLeaderBannerGoal.canUse`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if Self::cannot_pick_up_banner(ctx) {
            return false;
        }
        let follow_range = ctx.mob.follow_range;
        let banners: Vec<crate::world::EntityRef> = ctx
            .world
            .entities_in_box(ctx.mob.pos, follow_range, 8.0, follow_range)
            .into_iter()
            .filter(|e| e.type_name == "minecraft:item" && Self::allowed(e.item, e.is_alive))
            .collect();
        let mut temp: HashMap<i32, i64> = HashMap::new();
        let now = ctx.world.game_time();
        for banner in banners {
            let until = self.unreachable.get(&banner.id).copied().unwrap_or(i64::MIN);
            if now < until {
                temp.insert(banner.id, until);
                continue;
            }
            let path = ctx.nav.create_path_to_entity(ctx.world, ctx.mob, &banner, 1);
            if let Some(path) = path {
                if path.can_reach() {
                    self.path = Some(path);
                    self.pursued = Some(banner.id);
                    return true;
                }
            }
            temp.insert(banner.id, now + 600);
        }
        self.unreachable = temp;
        false
    }

    /// `ObtainRaidLeaderBannerGoal.canContinueToUse`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let (Some(path), Some(id)) = (self.path.as_ref(), self.pursued) else {
            return false;
        };
        if ctx.world.entity_ref(id).is_none() {
            return false;
        }
        // Java holds the same `Path` object the navigation advances, so the
        // goal's `isDone()` is the navigation's; the port holds a clone, so
        // it reads the navigation's own copy (`GoalCtx::nav`).
        if path.is_done() || ctx.nav.is_done() {
            return false;
        }
        !Self::cannot_pick_up_banner(ctx)
    }

    /// `ObtainRaidLeaderBannerGoal.start`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        let path = self.path.clone();
        ctx.nav.move_to(ctx.world, ctx.mob, path, 1.149999976158142);
    }

    /// `ObtainRaidLeaderBannerGoal.tick`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(id) = self.pursued else { return };
        let Some(item) = ctx.world.entity_ref(id) else { return };
        if item.distance_to_sqr(ctx.mob.pos) < 1.414 * 1.414 {
            ctx.actions.push(AiAction::PickUpRaidBanner { item: id });
        }
    }

    /// `ObtainRaidLeaderBannerGoal.stop`.
    fn stop(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.path = None;
        self.pursued = None;
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `Raider.RaiderCelebration` — `Raider`.
///
/// Registered at priority 5 (`Raider`). Runs while the raider's raid
/// is lost and the mob has no target: sets the celebrating metadata, plays
/// the type's celebrate sound at 1/50 (the goal does not require an every-tick
/// update, so `adjustedTickDelay(100)` halves to 50) and hops at 1/25.
pub struct RaiderCelebration {
    celebrating: bool,
}

impl RaiderCelebration {
    pub fn new() -> Self {
        Self { celebrating: false }
    }

    fn set_celebrating(&mut self, ctx: &mut GoalCtx<'_>, celebrating: bool) {
        if self.celebrating != celebrating {
            self.celebrating = celebrating;
            ctx.mob.celebrating = celebrating;
            ctx.actions.push(AiAction::SetCelebrating(celebrating));
        }
    }

    /// `Raider.getCelebrateSound()` per raider type.
    fn celebrate_sound(mob: &PathMob) -> Option<&'static str> {
        Some(match mc_data::entity::EntityType(mob.type_id).name() {
            "minecraft:vindicator" => "minecraft:entity.vindicator.celebrate",
            "minecraft:pillager" => "minecraft:entity.pillager.celebrate",
            "minecraft:evoker" => "minecraft:entity.evoker.celebrate",
            "minecraft:illusioner" => "minecraft:entity.illusioner.ambient",
            "minecraft:witch" => "minecraft:entity.witch.celebrate",
            "minecraft:ravager" => "minecraft:entity.ravager.celebrate",
            _ => return None,
        })
    }
}

impl Default for RaiderCelebration {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for RaiderCelebration {
    /// `RaiderCelebration.canUse`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.has_raid && ctx.mob.target.is_none() && ctx.mob.raid_loss
    }

    /// `RaiderCelebration.start`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.set_celebrating(ctx, true);
    }

    /// `RaiderCelebration.stop`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.set_celebrating(ctx, false);
    }

    /// `RaiderCelebration.tick`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if ctx.random.next_int(50) == 0 {
            if let Some(name) = Self::celebrate_sound(ctx.mob) {
                ctx.actions.push(AiAction::MobSound {
                    name,
                    volume: 1.0,
                    pitch: 1.0,
                });
            }
        }
        if !ctx.mob.is_passenger && ctx.random.next_int(25) == 0 {
            ctx.controls.jump_control.jump();
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}
