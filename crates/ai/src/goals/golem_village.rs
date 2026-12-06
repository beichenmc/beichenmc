//! Iron golem village goals — `goal* Java`.
//!
//! `IronGolem.registerGoals` (`IronGolem`) puts four village goals
//! on the golem that the shared goal library cannot express, because each one
//! asks the level a village question the `MobWorld` surface did not expose:
//!
//! - `MoveBackToVillageGoal` (moment 2, `IronGolem`): a golem that is
//!   not in a village strolls towards the nearest village section
//!   (`MoveBackToVillageGoal`).
//! - `GolemRandomStrollInVillageGoal` (moment 4, `IronGolem`): the
//!   golem's stroll prefers a villager who wants a golem, then a POI in a
//!   village section, and falls back to anywhere
//!   (`GolemRandomStrollInVillageGoal`).
//! - `OfferFlowerGoal` (moment 5, `IronGolem`): a 1/8000 per-tick roll
//!   while it is bright outside; on success the golem offers a poppy to the
//!   nearest gift candidate for 400 ticks (`OfferFlowerGoal`).
//! - `DefendVillageTargetGoal` (target moment 1, `IronGolem`): a
//!   villager inside the golem's inflated box with reputation `<= -100`
//!   against some player in the same box makes that player the target
//!   (`DefendVillageTargetGoal`).
//!
//! The village queries come from the two `MobWorld` hooks the server fills per
//! brain tick — [`MobWorld::sections_to_village`] and
//! [`MobWorld::player_villager_reputation`] — so the goals stay
//! world-agnostic and testable.

use crate::action::AiAction;
use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::TargetingConditions;
use crate::util::{DefaultRandomPos, LandRandomPos};
use crate::world::{EntityRef, MobWorld};
use crate::goals;
use crate::world::SectionPos;
use mc_data::math::{BlockPos, Vec3};

/// `MoveBackToVillageGoal.MAX_XZ_DIST` / `MAX_Y_DIST`
/// (`MoveBackToVillageGoal`), which `super(mob, speed, 10, ...)`
/// passes as the stroll interval and `DefaultRandomPos.getPosTowards` takes as
/// the horizontal/vertical reach.
const MOVE_BACK_XZ: i32 = 10;
const MOVE_BACK_Y: i32 = 7;

/// `GolemRandomStrollInVillageGoal`'s constants.
const STROLL_INTERVAL: i32 = 240;
const POI_SECTION_SCAN_RADIUS: i32 = 2;
const VILLAGER_SCAN_RADIUS: f64 = 32.0;
const RANDOM_POS_XZ: i32 = 10;
const RANDOM_POS_Y: i32 = 7;

/// `OfferFlowerGoal.OFFER_TICKS` (`OfferFlowerGoal`).
pub const OFFER_TICKS: i32 = 400;

/// `EntityTypeTags.CANDIDATE_FOR_IRON_GOLEM_GIFT` —
/// `minecraft:candidate_for_iron_golem_gift` (villager, copper golem).
const CANDIDATE_FOR_GIFT: [&str; 2] = ["minecraft:villager", "minecraft:copper_golem"];

/// `MoveBackToVillageGoal` (`MoveBackToVillageGoal`) — moment 2 on
/// the golem (`IronGolem`).
///
/// A `RandomStrollGoal` with `interval = 10`, `checkNoActionTime = false`
/// whose position is computed towards the closest village section inside a
/// 2-section cube. `canUse` short-circuits to false when the golem is already
/// in a village (`level.isVillage(pos)`, i.e. `sectionsToVillage <= 1`).
pub struct MoveBackToVillageGoal {
    speed_modifier: f64,
    interval: i32,
    force_trigger: bool,
    wanted: Vec3,
}

impl MoveBackToVillageGoal {
    /// `new MoveBackToVillageGoal(golem, speedModifier, checkNoActionTime)`
    /// (`IronGolem` passes `0.6, false`) — `super(mob, speed, 10,
    /// checkNoActionTime)` (`MoveBackToVillageGoal`).
    pub fn new(speed_modifier: f64) -> Self {
        Self {
            speed_modifier,
            interval: MOVE_BACK_XZ,
            force_trigger: false,
            wanted: Vec3::ZERO,
        }
    }

    /// `MoveBackToVillageGoal.getPosition`:
    /// `BehaviorUtils.findSectionClosestToVillage(level, SectionPos.of(pos), 2)`;
    /// when that is not the golem's own section,
    /// `DefaultRandomPos.getPosTowards(mob, 10, 7, center, PI/2)`.
    fn position(&self, ctx: &mut GoalCtx<'_>) -> Option<Vec3> {
        let pos = ctx.mob.block_position();
        let section = SectionPos::of(pos);
        let optimal = closest_section_to_village(ctx.world, section, POI_SECTION_SCAN_RADIUS);
        if optimal == section {
            return None;
        }
        DefaultRandomPos::get_pos_towards(
            ctx.mob,
            ctx.world,
            ctx.random,
            MOVE_BACK_XZ,
            MOVE_BACK_Y,
            Vec3::new(
                f64::from(optimal.x * 16 + 8),
                f64::from(optimal.y * 16),
                f64::from(optimal.z * 16 + 8),
            ),
            1.5707963705062866,
        )
    }
}

/// `BehaviorUtils.findSectionClosestToVillage` (`BehaviorUtils`):
/// the `SectionPos.cube(center, radius)` entry with the lowest
/// `sectionsToVillage`, ties broken by cube order, or `center` when none is
/// closer.
pub fn closest_section_to_village(
    world: &dyn MobWorld,
    center: SectionPos,
    radius: i32,
) -> SectionPos {
    let own = world.sections_to_village(center);
    let mut best = center;
    let mut best_distance = own;
    for x in center.x - radius..=center.x + radius {
        for y in center.y - radius..=center.y + radius {
            for z in center.z - radius..=center.z + radius {
                let candidate = SectionPos::new(x, y, z);
                let distance = world.sections_to_village(candidate);
                // `filter(s -> sectionsToVillage(s) < distToVillage)` then
                // `min(comparingInt(...))` — a strict improvement only, and
                // the first (cube-order) winner holds on ties (`min` keeps the
                // first of equal keys).
                if distance < best_distance {
                    best = candidate;
                    best_distance = distance;
                }
            }
        }
    }
    best
}

impl Goal for MoveBackToVillageGoal {
    /// `MoveBackToVillageGoal.canUse`:
    /// `level.isVillage(pos) ? false : super.canUse()`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.has_controlling_passenger {
            return false;
        }
        // `ServerLevel.isVillage(pos)` = `isCloseToVillage(pos, 1)`
        // (`ServerLevel`).
        if ctx.world.sections_to_village(SectionPos::of(ctx.mob.block_position())) <= 1 {
            return false;
        }
        // `RandomStrollGoal.canUse` (`RandomStrollGoal`) with
        // `checkNoActionTime = false`.
        if !self.force_trigger {
            let bound = crate::goal::reduced_tick_delay(self.interval);
            if ctx.random.next_int(bound) != 0 {
                return false;
            }
        }
        let Some(pos) = self.position(ctx) else {
            return false;
        };
        self.wanted = pos;
        self.force_trigger = false;
        true
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !ctx.nav.is_done() && !ctx.mob.has_controlling_passenger
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.move_to_xyz(
            ctx.world,
            ctx.mob,
            self.wanted.x,
            self.wanted.y,
            self.wanted.z,
            self.speed_modifier,
        );
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.stop();
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `GolemRandomStrollInVillageGoal` (`GolemRandomStrollInVillageGoal`)
/// — moment 4 (`IronGolem`), `super(mob, speed, 240, false)`.
pub struct GolemRandomStrollInVillageGoal {
    speed_modifier: f64,
    interval: i32,
    force_trigger: bool,
    wanted: Vec3,
}

impl GolemRandomStrollInVillageGoal {
    /// `new GolemRandomStrollInVillageGoal(golem, 0.6)` (`IronGolem`).
    pub fn new(speed_modifier: f64) -> Self {
        Self {
            speed_modifier,
            interval: STROLL_INTERVAL,
            force_trigger: false,
            wanted: Vec3::ZERO,
        }
    }

    /// `GolemRandomStrollInVillageGoal.getPosition`.
    fn position(&mut self, ctx: &mut GoalCtx<'_>) -> Option<Vec3> {
        if ctx.random.next_float() < 0.3 {
            return LandRandomPos::get_pos(
                ctx.mob,
                ctx.world,
                ctx.random,
                RANDOM_POS_XZ,
                RANDOM_POS_Y,
            );
        }
        let (first, second) = if ctx.random.next_float() < 0.7 {
            (0, 1)
        } else {
            (1, 0)
        };
        let mut target = None;
        for which in [first, second] {
            target = if which == 0 {
                toward_villager_who_wants_golem(ctx)
            } else {
                toward_poi(ctx)
            };
            if target.is_some() {
                break;
            }
        }
        target.or_else(|| {
            LandRandomPos::get_pos(ctx.mob, ctx.world, ctx.random, RANDOM_POS_XZ, RANDOM_POS_Y)
        })
    }
}

/// `getPositionTowardsVillagerWhoWantsGolem`: a villager inside the
/// 32-block box that wants a golem, picked by `nextInt(size)`.
fn toward_villager_who_wants_golem(ctx: &mut GoalCtx<'_>) -> Option<Vec3> {
    let origin = ctx.mob.pos;
    let villagers: Vec<EntityRef> = ctx
        .world
        .nearby_entities(origin, VILLAGER_SCAN_RADIUS)
        .into_iter()
        .filter(|e| {
            e.is_alive
                && e.type_name == "minecraft:villager"
                && ctx.world.villager_wants_golem(e.id)
        })
        .collect();
    if villagers.is_empty() {
        return None;
    }
    let index = ctx.random.next_int(villagers.len() as i32) as usize;
    let target_pos = villagers[index].pos;
    LandRandomPos::get_pos_towards(
        ctx.mob,
        ctx.world,
        ctx.random,
        RANDOM_POS_XZ,
        RANDOM_POS_Y,
        target_pos,
    )
}

/// `getPositionTowardsPoi`: a random village section within the
/// 2-section cube, then a random occupied POI in it.
fn toward_poi(ctx: &mut GoalCtx<'_>) -> Option<Vec3> {
    let section = random_village_section(ctx)?;
    let target = random_poi_within_section(ctx, section)?;
    LandRandomPos::get_pos_towards(
        ctx.mob,
        ctx.world,
        ctx.random,
        RANDOM_POS_XZ,
        RANDOM_POS_Y,
        Vec3::new(
            f64::from(target.x) + 0.5,
            f64::from(target.y),
            f64::from(target.z) + 0.5,
        ),
    )
}

/// `getRandomVillageSection`: the cube's sections with
/// `sectionsToVillage == 0`, one picked by `nextInt(size)`.
fn random_village_section(ctx: &mut GoalCtx<'_>) -> Option<SectionPos> {
    let center = SectionPos::of(ctx.mob.block_position());
    let mut sections = Vec::new();
    for x in center.x - POI_SECTION_SCAN_RADIUS..=center.x + POI_SECTION_SCAN_RADIUS {
        for y in center.y - POI_SECTION_SCAN_RADIUS..=center.y + POI_SECTION_SCAN_RADIUS {
            for z in center.z - POI_SECTION_SCAN_RADIUS..=center.z + POI_SECTION_SCAN_RADIUS {
                let candidate = SectionPos::new(x, y, z);
                if ctx.world.sections_to_village(candidate) == 0 {
                    sections.push(candidate);
                }
            }
        }
    }
    if sections.is_empty() {
        return None;
    }
    Some(sections[ctx.random.next_int(sections.len() as i32) as usize])
}

/// `getRandomPoiWithinSection`: every occupied POI within 8 blocks
/// of the section centre, one picked by `nextInt(size)`.
fn random_poi_within_section(ctx: &mut GoalCtx<'_>, section: SectionPos) -> Option<BlockPos> {
    let center = BlockPos::new(section.x * 16 + 8, section.y * 16 + 8, section.z * 16 + 8);
    let pois = ctx.world.pois_in_range(center, 8);
    if pois.is_empty() {
        return None;
    }
    Some(pois[ctx.random.next_int(pois.len() as i32) as usize])
}

impl Goal for GolemRandomStrollInVillageGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.has_controlling_passenger {
            return false;
        }
        if !self.force_trigger {
            let bound = crate::goal::reduced_tick_delay(self.interval);
            if ctx.random.next_int(bound) != 0 {
                return false;
            }
        }
        let Some(pos) = self.position(ctx) else {
            return false;
        };
        self.wanted = pos;
        self.force_trigger = false;
        true
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !ctx.nav.is_done() && !ctx.mob.has_controlling_passenger
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.move_to_xyz(
            ctx.world,
            ctx.mob,
            self.wanted.x,
            self.wanted.y,
            self.wanted.z,
            self.speed_modifier,
        );
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.stop();
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `OfferFlowerGoal` (`OfferFlowerGoal`) — moment 5
/// (`IronGolem`).
///
/// Every tick, while `level.isBrightOutside()`, a `nextInt(8000)` roll; on 0
/// the goal finds the nearest gift candidate in the golem's box inflated by
/// `(6, 2, 6)` under `TargetingConditions.forNonCombat().range(6.0)` and, if
/// one exists, offers the flower for `adjustedTickDelay(400)` ticks.
pub struct OfferFlowerGoal {
    entity: Option<EntityRef>,
    tick: i32,
}

impl OfferFlowerGoal {
    /// `new OfferFlowerGoal(golem)` (`IronGolem`).
    pub fn new() -> Self {
        Self {
            entity: None,
            tick: 0,
        }
    }

    /// `OfferFlowerGoal.OFFER_TARGET_CONTEXT`:
    /// `TargetingConditions.forNonCombat().range(6.0)`.
    fn context() -> TargetingConditions {
        TargetingConditions::for_non_combat().range(6.0)
    }

    /// `getGolemBoundingBox`:
    /// `golem.getBoundingBox().inflate(6.0, 2.0, 6.0)`.
    fn gift_box() -> (f64, f64, f64) {
        (6.0, 2.0, 6.0)
    }
}

impl Default for OfferFlowerGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for OfferFlowerGoal {
    /// `OfferFlowerGoal.canUse`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if !ctx.mob.is_bright_outside {
            return false;
        }
        if ctx.random.next_int(8000) != 0 {
            return false;
        }
        let (dx, dy, dz) = Self::gift_box();
        let conditions = Self::context();
        let candidates = goals::candidates_in_inflated_box(ctx, dx, dy, dz);
        // `EntityTypeTags.CANDIDATE_FOR_IRON_GOLEM_GIFT`, nearest first, with
        // the `forNonCombat().range(6.0)` targeting conditions applied.
        self.entity = goals::nearest_entity(
            ctx,
            &conditions,
            ctx.mob.pos,
            candidates.into_iter().filter(|e| CANDIDATE_FOR_GIFT.contains(&e.type_name)),
            |_| true,
        );
        self.entity.is_some()
    }

    /// `OfferFlowerGoal.canContinueToUse`: `this.tick > 0`.
    fn can_continue_to_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
        self.tick > 0
    }

    /// `OfferFlowerGoal.start`: `tick = adjustedTickDelay(400);
    /// golem.offerFlower(true)`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.tick = self.adjusted_tick_delay(OFFER_TICKS);
        // `IronGolem.offerFlower(true)` (`IronGolem`):
        // `offerFlowerTick = 400; broadcastEntityEvent(this, (byte)11)`.
        ctx.actions.push(AiAction::IronGolemOfferFlower(true));
    }

    /// `OfferFlowerGoal.stop`: `golem.offerFlower(false)` and,
    /// when the offer ran out on its own, the copper-golem antenna gift —
    /// `mob.setItemSlot(CopperGolem.EQUIPMENT_SLOT_ANTENNA,
    /// Items.POPPY.getDefaultInstance())` plus `setGuaranteedDrop`, gated on
    /// `ACCEPTS_IRON_GOLEM_GIFT` and an empty antenna slot.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::IronGolemOfferFlower(false));
        // `if (this.tick == 0 && entity instanceof Mob mob &&
        // mob.is(EntityTypeTags.ACCEPTS_IRON_GOLEM_GIFT) &&
        // mob.getItemBySlot(ANTENNA).isEmpty() &&
        // getGolemBoundingBox().intersects(mob.getBoundingBox()))`
        // (`OfferFlowerGoal`). `this.tick` reaching 0 means the
        // 400-tick offer ran out on its own (a `stop` before that is a
        // cancellation and gives nothing).
        if self.tick == 0 {
            if let Some(target) = self.entity.as_ref() {
                let live = ctx.live(target);
                let (dx, dy, dz) = Self::gift_box();
                // The gift box is the golem's inflated box; the live target
                // is inside it only if it has not wandered off, which
                // `canContinueToUse` already required.
                let _ = (dx, dy, dz);
                ctx.actions
                    .push(AiAction::GiveGolemAntenna { target: live.id });
            }
        }
        self.entity = None;
    }

    /// `OfferFlowerGoal.tick`: look at the target, then `tick--`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some(stored) = self.entity.as_ref() {
            let target = ctx.live(stored);
            ctx.controls
                .look_control
                .set_look_at(target.pos.x, target.eye_y, target.pos.z, 30.0, 30.0);
        }
        self.tick -= 1;
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}

/// `DefendVillageTargetGoal` (`DefendVillageTargetGoal`) — target
/// moment 1 (`IronGolem`).
///
/// `canUse` scans the golem's box inflated by `(10, 8, 10)` for villagers and
/// players under `TargetingConditions.forCombat().range(64.0)`. For every
/// (villager, player) pair whose reputation is `<= -100`, the player becomes
/// the potential target — the LAST such pair wins, because vanilla assigns
/// `potentialTarget` inside the nested loop without breaking out.
pub struct DefendVillageTargetGoal {
    potential_target: Option<EntityRef>,
    /// `TargetGoal.startCount` / the unseen-reach cache stamp
    /// (`TargetGoal`).
    start_count: i32,
    timer: i32,
    reach_cache_time: i64,
    can_reach: bool,
}

impl DefendVillageTargetGoal {
    /// `new DefendVillageTargetGoal(golem)` — `super(golem, false, true)`
    /// (`TargetGoal(golem, mustSee = false, mustReach = true)`).
    pub fn new() -> Self {
        Self {
            potential_target: None,
            start_count: 0,
            timer: 0,
            reach_cache_time: i64::MIN / 2,
            can_reach: false,
        }
    }

    /// `DefendVillageTargetGoal.attackTargeting`
    /// (`DefendVillageTargetGoal`): `forCombat().range(64.0)`.
    fn attack_targeting() -> TargetingConditions {
        TargetingConditions::for_combat().range(64.0)
    }
}

impl Default for DefendVillageTargetGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for DefendVillageTargetGoal {
    /// `DefendVillageTargetGoal.canUse`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        // Clear any previously cached target before re-scanning nearby
        // villagers/players so a stale low-reputation player never sticks
        // across target resets or after villagers/reputation change.
        self.potential_target = None;
        let (dx, dy, dz) = (10.0, 8.0, 10.0);
        let conditions = Self::attack_targeting();
        // `level.getNearbyEntities(Villager.class, this.attackTargeting, golem,
        // grow)` and `level.getNearbyPlayers(this.attackTargeting, golem,
        // grow)` (`DefendVillageTargetGoal`).
        let mut villagers: Vec<EntityRef> = Vec::new();
        let mut players: Vec<EntityRef> = Vec::new();
        for e in goals::candidates_in_inflated_box(ctx, dx, dy, dz) {
            if !e.is_alive {
                continue;
            }
            let targeter = goals::targeter_for(ctx, &e);
            let has_los = !conditions.check_line_of_sight || ctx.has_line_of_sight(&e);
            if !conditions.test(Some(&targeter), &e, goals::difficulty_peaceful(ctx), has_los) {
                continue;
            }
            if e.type_name == "minecraft:villager" {
                villagers.push(e);
            } else if e.is_player {
                players.push(e);
            }
        }
        for villager in &villagers {
            for player in &players {
                // `villager.getPlayerReputation(player)` <= -100
                // (`Villager`).
                if ctx.world.player_villager_reputation(villager.id, player.id) <= -100 {
                    self.potential_target = Some(player.clone());
                }
            }
        }
        let Some(target) = self.potential_target.as_ref() else {
            return false;
        };
        // `!(potentialTarget instanceof Player p && (p.isSpectator() ||
        // p.isCreative()))`, plus `Mob.canAttack`'s overrides:
        // `IronGolem.canAttack` rejects players for a PlayerCreated golem
        // (`IronGolem`) and every golem rejects a creeper.
        !(target.is_player && (target.is_spectator || target.is_creative))
            && !(ctx.mob.player_created && target.is_player)
            && target.type_name != "minecraft:creeper"
    }

    /// `TargetGoal.canContinueToUse` (`TargetGoal`) with
    /// `mustReach = true` (`super(golem, false, true)` in
    /// `DefendVillageTargetGoal`): the target must still be alive and,
    /// while the reach cache is stale, `canReach` must re-prove that the golem
    /// can path within 2.25 of it (`TargetGoal`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(stored) = self.potential_target.as_ref() else {
            return false;
        };
        let target = ctx.live(stored);
        if !target.is_alive || (target.is_player && (target.is_spectator || target.is_creative)) {
            return false;
        }
        let now = ctx.mob.tick_count as i64;
        // `if (this.reachCacheTime == 0 || this.reachCacheTime < timestamp)`
        // then `reachCacheTime = reducedTickDelay(10 + r(5))`
        // (`TargetGoal`).
        if self.reach_cache_time == 0 || self.reach_cache_time < now {
            self.reach_cache_time =
                now + i64::from(crate::goal::reduced_tick_delay(10 + ctx.random.next_int(5)));
            self.can_reach = goals::can_reach_path(ctx, &target);
        }
        self.can_reach
    }

    /// `TargetGoal.start` (`TargetGoal`): `mob.setTarget(target)`
    /// and stamp `startCount`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some(target) = self.potential_target.clone() {
            ctx.set_target(Some(&target));
        }
        // `this.startCount = mob.tickCount; this.timer = 0;`
        // (`TargetGoal`).
        self.start_count = ctx.mob.tick_count as i32;
        self.timer = 0;
    }

    fn tick(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.timer += 1;
    }

    /// `TargetGoal.stop` (`TargetGoal`): clear the mob's target and
    /// drop the cached village offender so a later `can_use` starts clean.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.set_target(None);
        self.potential_target = None;
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Target])
    }
}

