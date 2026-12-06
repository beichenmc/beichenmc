//! Vanilla goals — `goal**`.
//!
//! Every goal is a 1:1 port of the Java class named in its doc comment; the
//! shared plumbing is:
//!
//! * [`GoalCtx`] gives a goal the mob body, world view, navigation, controls,
//!   action queue and RNG.
//! * [`AiAction`] carries the entity/level mutations the server must apply
//!   after the tick (`MobWorld` is `&self`, so goals cannot mutate the world).

mod attacks;
mod caravan;
mod follow_ridden;
mod charge;
mod dolphin;
mod doors;
pub mod fox;
mod eatblock;
mod fish;
mod ghast;
mod golem_village;
mod guardian;
mod look;
mod misc;
mod monster;
mod raider;
mod restrict;
mod shulker;
mod spear;
mod spells;
mod stroll;
mod squid;
mod swell;
mod targets;
mod tempt;
mod trade;
mod vex;

pub use attacks::{LeapAtTargetGoal, MeleeAttackGoal, RangedAttackGoal, RangedBowAttackGoal, RangedCrossbowAttackGoal, RangedKind, ZombieAttackGoal};
pub use squid::{SquidFleeGoal, SquidRandomMovementGoal};
pub use caravan::LlamaFollowCaravanGoal;
pub use charge::{attack_target_conditions, ChargeAttackGoal};
pub use doors::{
    BreakDoorGoal, DoorInteractGoal, MoveToBlockGoal, OpenDoorGoal, RaiderOpenDoorGoal,
    RemoveBlockGoal, ValidDifficulties, VindicatorBreakDoorGoal,
};
pub use dolphin::input_vector;
pub use follow_ridden::{FollowPlayerRiddenEntityGoal, RiddenKind};
pub use dolphin::{
    BreathAirGoal, DolphinJumpGoal, DolphinMoveToItemGoal, DolphinPlayWithItemsGoal,
    DolphinSwimToTreasureGoal, DolphinSwimWithPlayerGoal, TryFindLiquidGoal,
};
pub use eatblock::EatBlockGoal;
pub use fish::{pufferfish_scary, type_is_scary_for_pufferfish, PufferfishPuffGoal};
pub use ghast::{GhastLookGoal, GhastShootFireballGoal, RandomFloatAroundGoal};
pub use golem_village::{
    closest_section_to_village, DefendVillageTargetGoal, GolemRandomStrollInVillageGoal,
    MoveBackToVillageGoal, OfferFlowerGoal, OFFER_TICKS,
};
pub use guardian::GuardianAttackGoal;
pub use look::{LookAtPlayerGoal, RandomLookAroundGoal};
pub use misc::{BreedGoal, FloatGoal, FollowParentGoal, PandaSneezeGoal};
pub use monster::{
    BlazeAttackGoal, EndermanFreezeWhenLookedAt, PHANTOM_PHASE_CIRCLE, PHANTOM_PHASE_SWOOP,
    PhantomAttackPlayerTargetGoal, PhantomAttackStrategyGoal, PhantomCircleAroundAnchorGoal,
    PhantomSweepAttackGoal, SlimeAttackGoal, SlimeFloatGoal, SlimeKeepOnJumpingGoal,
    SlimeRandomDirectionGoal, SulfurCubeSearchForItemsGoal, SulfurCubeTemptGoal,
};
pub use restrict::{AvoidEntityGoal, FleeSunGoal, MoveTowardsRestrictionGoal, RestrictSunGoal};
pub use raider::{
    is_patrolling_monster, is_raider_type, HoldGroundAttackGoal, JohnnyAttackGoal,
    LongDistancePatrolGoal, ObtainRaidLeaderBannerGoal, PathfindToRaidGoal, RaiderCelebration,
    RaiderMoveThroughVillageGoal,
};
pub use spear::SpearUseGoal;
pub use shulker::{ShulkerAttackGoal, ShulkerPeekGoal};
pub use spells::{
    SPELL_BLINDNESS, SPELL_DISAPPEAR, SPELL_FANGS, SPELL_NONE, SPELL_SUMMON_VEX, SPELL_WOLOLO,
    Spell, SpellcasterCastingSpellGoal, SpellcasterUseSpellGoal,
};
pub use vex::{VexChargeAttackGoal, VexCopyOwnerTargetGoal, VexRandomMoveGoal};
pub use stroll::{PanicGoal, RandomStrollGoal, StrollThroughVillageGoal, WaterAvoidingRandomStrollGoal};
pub use swell::SwellGoal;
pub use targets::{
    HurtByTargetGoal, NearestAttackableTargetGoal, NearestAttackableWitchTargetGoal,
    NearestHealableRaiderTargetGoal, BeeHurtByOtherGoal, OwnerHurtByTargetGoal, OwnerHurtTargetGoal,
    OwnerTargetRule, PolarBearHurtByTargetGoal, TargetKind, owner_target_wanted,
};
pub use tempt::TemptGoal;
pub use trade::{InteractGoal, LookAtTradingPlayerGoal, TradeWithPlayerGoal, UseItemGoal};

use mc_data::item::Item;
use mc_data::math::Vec3;

use crate::goal::GoalCtx;
use crate::targeting::TargetingConditions;
use crate::world::{Difficulty, EntityRef};

/// `Items.<name>` lookup for goal item checks.
pub(crate) fn vanilla_item(name: &str) -> Item {
    Item::from_name(name).unwrap_or_else(|| panic!("unknown vanilla item {name}"))
}

/// Snapshot of the goal's own mob, for `TargetingConditions` targeting.
pub(crate) fn entity_ref_of(ctx: &GoalCtx<'_>) -> EntityRef {
    EntityRef {
        id: ctx.mob.eid,
        pos: ctx.mob.pos,
        eye_y: ctx.mob.eye_y(),
        is_player: false,
        is_alive: true,
        can_be_seen_by_anyone: true,
        can_be_seen_as_enemy: true,
        invisible: false,
        visibility_percent: 1.0,
        mob_visibility: None,
        is_spectator: false,
        is_allied: false,
        cat_resting: false,
        llama_strength: None,
        type_id: ctx.mob.type_id,
        tame: None,
        type_name: "",
        health: 1.0,
        is_creative: false,
        discrete: false,
        has_last_hurt_mob: false,
        target_id: ctx.mob.target.as_ref().map(|t| t.id),
        main_hand: ctx.mob.main_hand,
        off_hand: ctx.mob.off_hand,
        armor: [Item::AIR; 4],
        x_rot: ctx.mob.x_rot,
        y_rot: ctx.mob.y_rot,
        age: ctx.mob.age,
        is_baby: ctx.mob.is_baby,
        is_in_love: ctx.mob.is_in_love,
        is_panicking: ctx.mob.is_panicking,
        hoglin_can_be_hunted: false,
        item: None,
        can_attack: true,
        bb_width: ctx.mob.bb_width,
        bb_height: ctx.mob.bb_height,
        sheep_blue: false,
        item_has_pickup_delay: false,
        item_in_water: false,
    }
}

/// Protocol ids of the entity types the `canAttack` overrides name, resolved once.
struct CanAttackIds {
    ghast: i32,
    creeper: i32,
    iron_golem: i32,
    villager: i32,
    wandering_trader: i32,
    dolphin: i32,
    breeze: i32,
    ender_dragon: i32,
    pillager: i32,
    vindicator: i32,
    evoker: i32,
    illusioner: i32,
    warden: i32,
    armor_stand: i32,
}

static CAN_ATTACK_IDS: std::sync::LazyLock<CanAttackIds> = std::sync::LazyLock::new(|| {
    let id = |name: &str| mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(-1);
    CanAttackIds {
        ghast: id("minecraft:ghast"),
        creeper: id("minecraft:creeper"),
        iron_golem: id("minecraft:iron_golem"),
        villager: id("minecraft:villager"),
        wandering_trader: id("minecraft:wandering_trader"),
        dolphin: id("minecraft:dolphin"),
        breeze: id("minecraft:breeze"),
        ender_dragon: id("minecraft:ender_dragon"),
        pillager: id("minecraft:pillager"),
        vindicator: id("minecraft:vindicator"),
        evoker: id("minecraft:evoker"),
        illusioner: id("minecraft:illusioner"),
        warden: id("minecraft:warden"),
        armor_stand: id("minecraft:armor_stand"),
    }
});

fn can_attack_ids() -> &'static CanAttackIds {
    &CAN_ATTACK_IDS
}

/// The attacker fields `canAttack` reads: its entity type, whether it is a baby, whether an iron golem was
/// player-built, and its tamed owner's entity id (`TamableAnimal.isOwnedBy`, `TamableAnimal`). The server
/// passes them from the live mob, so a target set before the first body sync is judged too.
#[derive(Clone, Copy, Debug)]
pub struct AttackerFlags {
    pub type_id: u16,
    pub is_baby: bool,
    pub player_created: bool,
    pub owner_eid: Option<i32>,
}

/// `attacker.canAttack(target)` for the mob described by `attacker` (`LivingEntity.canAttack`, `LivingEntity`,
/// with `Mob.canAttack`, `Mob`, and each class override that calls `super.canAttack`). `peaceful` is the
/// level's difficulty. Used by the targeting goals (`TargetGoal.canAttack`) and by `Mob.asValidTarget`
/// (`Mob`), the write path that stores a target.
pub fn mob_can_attack(attacker: AttackerFlags, peaceful: bool, target: &EntityRef) -> bool {
    let ids = can_attack_ids();
    let ty = attacker.type_id as i32;
    let target_ty = target.type_id as i32;
    // `EnderDragon.canAttack` (`EnderDragon`) replaces `LivingEntity.canAttack` outright.
    if ty == ids.ender_dragon {
        return target.can_be_seen_as_enemy;
    }
    // `Warden.canAttack` → `canTargetEntity` (`Warden`) replaces the chain too: no peaceful
    // rule, but no creative or spectator player, no allied entity, no armor stand or warden, and a live, visible target
    // (`canBeSeenAsEnemy` covers `!isInvulnerable` and `isAlive`). The world-border test is not modelled here.
    if ty == ids.warden {
        return !(target.is_player && (target.is_creative || target.is_spectator))
            && !target.is_allied
            && target_ty != ids.armor_stand
            && target_ty != ids.warden
            && target.can_be_seen_as_enemy;
    }
    // `Mob.canAttack` (`Mob`): a ghast is never a target.
    if target_ty == ids.ghast {
        return false;
    }
    // `LivingEntity.canAttack` (`LivingEntity`).
    if target.is_player && peaceful {
        return false;
    }
    if !target.can_be_seen_as_enemy {
        return false;
    }
    // `TamableAnimal.canAttack` (`TamableAnimal`): never the owner.
    if attacker.owner_eid.is_some_and(|owner| owner == target.id) {
        return false;
    }
    if ty == ids.iron_golem {
        // `IronGolem.canAttack` (`IronGolem`): a player-built golem never hits a player; no creepers.
        if attacker.player_created && target.is_player {
            return false;
        }
        if target_ty == ids.creeper {
            return false;
        }
    } else if ty == ids.dolphin {
        // `Dolphin.canAttack` (`Dolphin`): a baby dolphin attacks nothing.
        if attacker.is_baby {
            return false;
        }
    } else if ty == ids.pillager || ty == ids.vindicator || ty == ids.evoker || ty == ids.illusioner {
        // `AbstractIllager.canAttack` (`AbstractIllager`): a baby villager is spared.
        if (target_ty == ids.villager || target_ty == ids.wandering_trader) && target.is_baby {
            return false;
        }
    } else if ty == ids.breeze {
        // `Breeze.canAttack` (`Breeze`): only players and iron golems.
        if !(target.is_player || target_ty == ids.iron_golem) {
            return false;
        }
    }
    true
}

/// The targeter's `canAttack(target)` (`TargetingConditions.test`, `TargetGoal`). The tamed owner is found
/// through the world by UUID (`MobWorld::owner_eid`).
pub(crate) fn can_attack_target(ctx: &GoalCtx<'_>, target: &EntityRef) -> bool {
    let owner_eid = ctx.mob.species.tamable.and_then(|t| t.owner).and_then(|u| ctx.world.owner_eid(u));
    let attacker = AttackerFlags {
        type_id: ctx.mob.type_id,
        is_baby: ctx.mob.is_baby,
        player_created: ctx.mob.player_created,
        owner_eid,
    };
    mob_can_attack(attacker, ctx.world.difficulty() == Difficulty::Peaceful, target)
}

/// Per-candidate targeter view (`TargetingConditions.test` reads
/// `targeter.canAttack(target)` and `targeter.isAlliedTo(target)`).
pub fn targeter_for(ctx: &GoalCtx<'_>, target: &EntityRef) -> EntityRef {
    let mut t = entity_ref_of(ctx);
    t.can_attack = can_attack_target(ctx, target);
    t.is_allied = target.is_allied;
    t
}

pub(crate) fn difficulty_peaceful(ctx: &GoalCtx<'_>) -> bool {
    ctx.world.difficulty() == Difficulty::Peaceful
}

/// `ServerLevel.getNearestPlayer(TargetingConditions, Entity, x, y, z)`.
pub(crate) fn nearest_player(
    ctx: &GoalCtx<'_>,
    cond: &TargetingConditions,
    origin: Vec3,
    filter: impl Fn(&EntityRef) -> bool,
) -> Option<EntityRef> {
    // Visibility is clamped to [0, 10] (LivingEntity.getVisibilityPercent).
    // TargetingConditions itself has no distance limit when range <= 0.
    let range = if cond.range > 0.0 {
        (cond.range * if cond.test_invisible { 10.0 } else { 1.0 }).max(2.0)
    } else {
        f64::INFINITY
    };
    let mut best: Option<(f64, EntityRef)> = None;
    let peaceful = difficulty_peaceful(ctx);
    ctx.world.for_each_player(ctx.mob.pos, range, &mut |e| {
        if !filter(e) {
            return;
        }
        let d = dist_sqr(origin, e.pos);
        if best.as_ref().is_some_and(|(bd, _)| d >= *bd) {
            return;
        }
        let targeter = targeter_for(ctx, e);
        // Check cheap range/attack/visibility gates before running a block raycast for line-of-sight.
        if !cond.test(Some(&targeter), e, peaceful, true) {
            return;
        }
        if cond.check_line_of_sight && !ctx.has_line_of_sight(e) {
            return;
        }
        best = Some((d, *e));
    });
    best.map(|(_, e)| e)
}

/// `ServerLevel.getNearestEntity(List, TargetingConditions, LivingEntity, x, y, z)`.
    /// `TargetGoal.canReach` — `TargetGoal`, for goals that keep
/// their own cache (the iron golem's `DefendVillageTargetGoal`).
pub(crate) fn can_reach_path(ctx: &mut GoalCtx<'_>, target: &EntityRef) -> bool {
    let path = ctx
        .nav
        .create_path_to_entity(ctx.world, ctx.mob, target, 0);
    let Some(path) = path else {
        return false;
    };
    let Some(last) = path.end_node() else {
        return false;
    };
    let target_pos = target.block_pos();
    let xx = (last.x - target_pos.x) as f64;
    let zz = (last.z - target_pos.z) as f64;
    xx * xx + zz * zz <= 2.25
}

pub fn nearest_entity(
    ctx: &GoalCtx<'_>,
    cond: &TargetingConditions,
    origin: Vec3,
    candidates: impl IntoIterator<Item = EntityRef>,
    filter: impl Fn(&EntityRef) -> bool,
) -> Option<EntityRef> {
    let mut best: Option<(f64, EntityRef)> = None;
    let peaceful = difficulty_peaceful(ctx);
    for e in candidates {
        if !filter(&e) {
            continue;
        }
        let d = dist_sqr(origin, e.pos);
        if best.as_ref().is_some_and(|(bd, _)| d >= *bd) {
            continue;
        }
        let targeter = targeter_for(ctx, &e);
        if !cond.test(Some(&targeter), &e, peaceful, true) {
            continue;
        }
        if cond.check_line_of_sight && !ctx.has_line_of_sight(&e) {
            continue;
        }
        best = Some((d, e));
    }
    best.map(|(_, e)| e)
}

/// `mob.getBoundingBox().inflate(expand)` candidate list.
pub(crate) fn candidates_in_bounding_box(ctx: &GoalCtx<'_>, expand: f64) -> Vec<EntityRef> {
    candidates_in_inflated_box(ctx, expand, expand, expand)
}

/// `mob.getBoundingBox().inflate(dx, dy, dz)` candidate list.
pub(crate) fn candidates_in_inflated_box(
    ctx: &GoalCtx<'_>,
    dx: f64,
    dy: f64,
    dz: f64,
) -> Vec<EntityRef> {
    let hw = ctx.mob.bb_width as f64 * 0.5;
    let center = Vec3::new(
        ctx.mob.pos.x,
        ctx.mob.pos.y + ctx.mob.bb_height as f64 * 0.5,
        ctx.mob.pos.z,
    );
    candidates_in_box(
        ctx,
        center,
        hw + dx,
        ctx.mob.bb_height as f64 * 0.5 + dy,
        hw + dz,
    )
}

/// `mob.getBoundingBox().inflate(dx, dy, dz)` candidate list.
pub(crate) fn candidates_in_box(
    ctx: &GoalCtx<'_>,
    center: Vec3,
    dx: f64,
    dy: f64,
    dz: f64,
) -> Vec<EntityRef> {
    ctx.world.entities_in_box(center, dx, dy, dz)
}

/// `Vec3.distanceToSqr(Vec3)`.
fn dist_sqr(a: Vec3, b: Vec3) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    let dz = a.z - b.z;
    dx * dx + dy * dy + dz * dz
}

/// `TargetGoal` — `TargetGoal`.
pub struct TargetGoalBase {
    pub must_see: bool,
    pub must_reach: bool,
    /// 0 empty, 1 can reach, 2 cannot reach (`TargetGoal`).
    reach_cache: i32,
    reach_cache_time: i32,
    unseen_ticks: i32,
    pub target_mob: Option<EntityRef>,
    pub unseen_memory_ticks: i32,
    /// `TargetGoal.getFollowDistance` overrides in the subclasses
    /// (`Llama.LlamaAttackWolfGoal` multiplies by 0.25, `Llama`;
    /// `PolarBear.PolarBearAttackPlayersGoal` by 0.5, `PolarBear`).
    /// Vanilla re-reads the virtual method from `getTargetConditions`,
    /// `getTargetSearchArea` and `canContinueToUse`, so every one of those
    /// paths must see the same scaled value.
    follow_distance_scale: f64,
}

impl TargetGoalBase {
    pub fn new(must_see: bool, must_reach: bool) -> Self {
        Self {
            must_see,
            must_reach,
            reach_cache: 0,
            reach_cache_time: 0,
            unseen_ticks: 0,
            target_mob: None,
            unseen_memory_ticks: 60,
            follow_distance_scale: 1.0,
        }
    }

    /// `TargetGoal.canContinueToUse` — `TargetGoal`. The `targetMob` fallback is re-read
    /// through [`GoalCtx::live`] like the mob's own target, and a non-player `targetMob` that is gone from the world
    /// (unloaded with its chunk or discarded: `MobWorld::mob_removed`) is not alive either: `canAttack` ends in
    /// `canBeSeenByAnyone` → `isAlive()` = `!isRemoved()` (`LivingEntity`, `Entity`),
    /// so the goal ends instead of living on as the frozen snapshot taken when it started. Only this copy is
    /// checked: it is the one reference kept across ticks (the snapshot is rebuilt every tick, so a target set
    /// this tick from a mob spawned after the snapshot is never misread).
    pub fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let target = ctx.target().or_else(|| {
            self.target_mob
                .as_ref()
                .filter(|t| t.is_player || !ctx.world.mob_removed(t.id))
                .map(|t| ctx.live(t))
                .filter(|t| t.is_alive)
        });
        let Some(target) = target else {
            return false;
        };
        if !can_attack_target(ctx, &target) {
            return false;
        }
        // `TargetGoal.canContinueToUse`'s team refusal (`TargetGoal`, `mobTeam == targetTeam`): the pair-accurate
        // `is_allied` (`Entity.isAlliedTo`) contains the same-team case and the owner and illager rules that act on it.
        if target.is_allied {
            return false;
        }
        let within = self.follow_distance_scaled(ctx);
        if ctx.mob.distance_to_sqr_ref(&target) > within * within {
            return false;
        }
        if self.must_see {
            if ctx.has_line_of_sight(&target) {
                self.unseen_ticks = 0;
            } else {
                self.unseen_ticks += 1;
                if self.unseen_ticks > crate::goal::reduced_tick_delay(self.unseen_memory_ticks) {
                    return false;
                }
            }
        }
        ctx.set_target(Some(&target));
        true
    }

    /// `TargetGoal.getFollowDistance` — `TargetGoal`.
    pub fn follow_distance(ctx: &GoalCtx<'_>) -> f64 {
        ctx.mob.follow_range
    }

    /// The virtual `getFollowDistance()` after the subclass override:
    /// `super.getFollowDistance() * scale`.
    pub fn follow_distance_scaled(&self, ctx: &GoalCtx<'_>) -> f64 {
        Self::follow_distance(ctx) * self.follow_distance_scale
    }

    /// Subclass `getFollowDistance()` overrides (`Llama`,
    /// `PolarBear`).
    pub fn with_follow_distance_scale(mut self, scale: f64) -> Self {
        self.follow_distance_scale = scale;
        self
    }

    /// `TargetGoal.start` — `TargetGoal`.
    pub fn start(&mut self) {
        self.reach_cache = 0;
        self.reach_cache_time = 0;
        self.unseen_ticks = 0;
    }

    /// `TargetGoal.stop` — `TargetGoal`.
    pub fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.set_target(None);
        self.target_mob = None;
    }

    /// `TargetGoal.canAttack` — `TargetGoal`.
    pub fn can_attack(
        &mut self,
        ctx: &mut GoalCtx<'_>,
        target: Option<&EntityRef>,
        conditions: &TargetingConditions,
    ) -> bool {
        let Some(target) = target else {
            return false;
        };
        let targeter = targeter_for(ctx, target);
        let has_los = if conditions.check_line_of_sight {
            ctx.has_line_of_sight(target)
        } else {
            true
        };
        if !conditions.test(Some(&targeter), target, difficulty_peaceful(ctx), has_los) {
            return false;
        }
        if !ctx.mob.is_within_home_block(target.block_pos()) {
            return false;
        }
        if self.must_reach {
            self.reach_cache_time -= 1;
            if self.reach_cache_time <= 0 {
                self.reach_cache = 0;
            }
            if self.reach_cache == 0 {
                self.reach_cache = if self.can_reach(ctx, target) { 1 } else { 2 };
            }
            if self.reach_cache == 2 {
                return false;
            }
        }
        true
    }

    /// `TargetGoal.canReach` — `TargetGoal`.
    fn can_reach(&mut self, ctx: &mut GoalCtx<'_>, target: &EntityRef) -> bool {
        self.reach_cache_time = crate::goal::reduced_tick_delay(10 + ctx.random.next_int(5));
        let path = ctx
            .nav
            .create_path_to_entity(ctx.world, ctx.mob, target, 0);
        let Some(path) = path else {
            return false;
        };
        let Some(last) = path.end_node() else {
            return false;
        };
        let target_pos = target.block_pos();
        let xx = (last.x - target_pos.x) as f64;
        let zz = (last.z - target_pos.z) as f64;
        xx * xx + zz * zz <= 2.25
    }

    /// `TargetGoal.setUnseenMemoryTicks` — `TargetGoal`.
    pub fn set_unseen_memory_ticks(&mut self, ticks: i32) -> &mut Self {
        self.unseen_memory_ticks = ticks;
        self
    }
}
