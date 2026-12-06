//! Skeleton family — `skeleton`, `stray`, `bogged`, `wither_skeleton`
//! (`skeleton* Java`).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! Documented omissions:
//! - `reassessWeaponGoal` (`AbstractSkeleton`) removes and
//!   re-adds the bow/melee goal pair. `mc-ai`'s `GoalSelector` only removes
//!   goals by id through a live `GoalCtx`, so the port instead registers
//!   *both* goals at priority 4 in vanilla's order: the bow goal's `canUse`
//!   requires a bow in the weapon hand, so it wins whenever a bow is held and
//!   the melee goal covers everything else. The equip-time re-evaluation
//!   (weapon swap after spawn) is missing.
//! - `populateDefaultEquipmentEnchantments` (`AbstractSkeleton`) —
//!   needs the enchantment systems.
//! - The Halloween head roll (`AbstractSkeleton`,
//!   `SpecialDates.isHalloween`) — a real-date behavior; not ported.
//! - `Skeleton`'s powder-snow → stray conversion is ported
//!   ([`freezing_tick`]); the class's `isShaking()` flag is client-side only, so
//!   the port emits the synched `DATA_STRAY_CONVERSION_ID` boolean instead
//!   (`Skeleton`).
//! - `Bogged` shearing (`Bogged`) — needs player-interaction
//!   hooks; the `sheared` metadata flag exists.

use mc_ai::goals::{
    AvoidEntityGoal, FleeSunGoal, HurtByTargetGoal, LookAtPlayerGoal, MeleeAttackGoal,
    NearestAttackableTargetGoal, RandomLookAroundGoal, RangedBowAttackGoal, RestrictSunGoal,
    TargetKind, WaterAvoidingRandomStrollGoal,
};
use mc_data::item::Item;
use mc_protocol::item::ItemStack;

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;

/// `EntityType` protocol id for `minecraft:<name>`.
fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// `AbstractSkeleton.registerGoals` (`AbstractSkeleton`) +
/// `WitherSkeleton.registerGoals` (`WitherSkeleton`).
///
/// `hard` picks the bow attack interval (`getHardAttackInterval` /
/// `getAttackInterval`, `AbstractSkeleton`, overridden by
/// `Bogged`), read at spawn like vanilla's
/// `reassessWeaponGoal`.
pub fn register_goals(name: &str, mob: &mut MobData, hard: bool) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    let (hard_interval, normal_interval) = if name == "minecraft:bogged" || name == "minecraft:parched"
    {
        // `Bogged`/`Parched` override the skeleton attack intervals
        // (`AbstractSkeleton.getHardAttackInterval` 50 / `getAttackInterval`
        // 70; `Parched`).
        (50, 70)
    } else {
        (20, 40)
    };
    let bow_interval = if hard { hard_interval } else { normal_interval };
    // WitherSkeleton's extra target goal runs before `super.registerGoals`
    // in vanilla; goal order inside a priority only matters for ties, and no
    // other priority-3 target goal targets piglins.
    if name == "minecraft:wither_skeleton" {
        targets.add_goal(
            3,
            Box::new(NearestAttackableTargetGoal::new(
                TargetKind::TypeId(type_id("minecraft:piglin")),
                true,
            )),
        );
    }
    goals.add_goal(2, Box::new(RestrictSunGoal::new()));
    goals.add_goal(3, Box::new(FleeSunGoal::new(1.0)));
    goals.add_goal(
        3,
        Box::new(AvoidEntityGoal::new(
            type_id("minecraft:wolf"),
            6.0,
            1.0,
            1.2,
        )),
    );
    // `reassessWeaponGoal`'s bow branch (`AbstractSkeleton`).
    goals.add_goal(4, Box::new(RangedBowAttackGoal::new(1.0, bow_interval, 15.0)));
    // ... and its melee branch, active whenever no bow is held.
    goals.add_goal(4, Box::new(SkeletonMeleeGoal::new(1.2)));
    goals.add_goal(
        5,
        Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 0.001)),
    );
    goals.add_goal(6, Box::new(LookAtPlayerGoal::new(8.0)));
    goals.add_goal(6, Box::new(RandomLookAroundGoal::new()));
    targets.add_goal(1, Box::new(HurtByTargetGoal::new(Vec::new())));
    targets.add_goal(
        2,
        Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)),
    );
    targets.add_goal(
        3,
        Box::new(NearestAttackableTargetGoal::new(
            TargetKind::TypeId(type_id("minecraft:iron_golem")),
            true,
        )),
    );
    targets.add_goal(
        3,
        Box::new(
            NearestAttackableTargetGoal::with_interval(
                TargetKind::TypeId(type_id("minecraft:turtle")),
                10,
                true,
                false,
            )
            .with_selector(|e| e.age < 0),
        ),
    );
}

/// `AbstractSkeleton.meleeGoal` (`AbstractSkeleton`): a
/// `MeleeAttackGoal(this, 1.2, false)` that also toggles the aggressive flag.
struct SkeletonMeleeGoal {
    inner: MeleeAttackGoal,
}

impl SkeletonMeleeGoal {
    fn new(speed_modifier: f64) -> Self {
        Self {
            inner: MeleeAttackGoal::new(speed_modifier, false),
        }
    }
}

impl mc_ai::Goal for SkeletonMeleeGoal {
    fn can_use(&mut self, ctx: &mut mc_ai::GoalCtx<'_>) -> bool {
        self.inner.can_use(ctx)
    }
    fn can_continue_to_use(&mut self, ctx: &mut mc_ai::GoalCtx<'_>) -> bool {
        self.inner.can_continue_to_use(ctx)
    }
    fn start(&mut self, ctx: &mut mc_ai::GoalCtx<'_>) {
        self.inner.start(ctx);
        ctx.set_aggressive(true);
    }
    fn stop(&mut self, ctx: &mut mc_ai::GoalCtx<'_>) {
        self.inner.stop(ctx);
        ctx.set_aggressive(false);
    }
    fn tick(&mut self, ctx: &mut mc_ai::GoalCtx<'_>) {
        self.inner.tick(ctx);
    }
    fn requires_update_every_tick(&self) -> bool {
        true
    }
    fn flags(&self) -> mc_ai::Flags {
        self.inner.flags()
    }
}

/// `WitherSkeleton.populateDefaultEquipmentSlots` (`WitherSkeleton`)
/// — a stone sword instead of the inherited bow.
pub fn populate_wither_equipment_slots(mob: &mut MobData) {
    if let Some(sword) = Item::from_name("minecraft:stone_sword") {
        mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = ItemStack {
            item: sword,
            count: 1,
            patch: Default::default(),
        };
    }
}

/// `WitherSkeleton.finalizeSpawn` (`WitherSkeleton`):
/// `ATTACK_DAMAGE` base becomes 4.0.
pub fn wither_finalize_spawn(mob: &mut MobData) {
    mob.living
        .attributes
        .ensure(&mc_rules::attributes::ATTACK_DAMAGE)
        .set_base_value(4.0);
}

/// `WitherSkeleton.doHurtTarget` (`WitherSkeleton`): a successful
/// hit adds Wither for 200 ticks.
pub fn on_melee_hit_wither(server: &mut beichen_state::ServerState, target: i32) {
    let Some(wither) = mc_rules::effects::MobEffect::from_name("minecraft:wither") else {
        return;
    };
    let instance = mc_rules::effects::MobEffectInstance::new(wither, 200);
    // `health::apply_effect` only reaches players; mobs use the mob path
    // (`LivingEntity.addEffect` vs `ServerPlayer.addEffect`).
    if server.players().players.contains_key(&target) {
        beichen_combat::health::apply_effect(server, target, instance);
    } else {
        crate::mobs::apply_effect_mob(server, target, instance);
    }
}

// ---------------------------------------------------------------------------
// `Skeleton.freezingTracker` — the 26.3 `ConversionTracker` (`ConversionTracker`)
// ---------------------------------------------------------------------------

/// `Skeleton.freezingTracker`'s arguments
/// (`Skeleton`, 26.3):
/// `"FreezingTime"` builds up over 140 ticks before `"StrayConversionTime"`
/// (300 ticks) runs out; `isAfflicted` is `this.isInPowderSnow` and the
/// conversion sound is `1048`.
pub const FREEZING_AFFLICTION_TICKS: i32 = 140;
pub const FREEZING_CONVERSION_TICKS: i32 = 300;
pub const STRAY_CONVERSION_SOUND: i32 = 1048;

/// `Skeleton.tick`'s `freezingTracker.tick()` (`Skeleton`, 26.3).
/// `isAfflicted` is `this.isInPowderSnow`, which the port carries on the store
/// entity (`NonPlayerEntity::is_in_powder_snow`, written by
/// `PowderSnowBlock.entityInside`). `Skeleton.canFreeze()` is false
/// (`Skeleton`), so a skeleton takes no freeze damage while it
/// converts — which is why this never had a `freeze` hurt hook.
pub fn freezing_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let (in_powder_snow, alive, no_ai) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        if !matches!(mob.variant, MobVariant::Skeleton) {
            return;
        }
        (e.is_in_powder_snow, !mob.living.is_dead_or_dying(), mob.no_ai)
    };
    if !alive || no_ai {
        return;
    }
    let converting = is_freeze_converting(server, eid);
    if !in_powder_snow {
        // `else { this.afflictionTime = -1; this.setConverting(false); }`
        // (`ConversionTracker`).
        if let Some(e) = server.entity_of_mut(eid)
            && let EntData::Mob(mob) = &mut e.data
        {
            mob.affliction_time = -1;
            mob.converting = false;
            mob.conversion_time = -1;
        }
        if converting {
            set_freeze_converting(server, eid, false);
        }
        return;
    }
    if converting {
        // `this.conversionTime--; if (this.conversionTime < 0)
        // this.doConversion(serverLevel)` (`ConversionTracker`).
        let left = {
            let Some(e) = server.entity_of_mut(eid) else { return };
            let EntData::Mob(mob) = &mut e.data else { return };
            mob.conversion_time -= 1;
            mob.conversion_time
        };
        if left < 0 {
            finish_freeze_conversion(server, eid);
        }
        return;
    }
    // `this.afflictionTime++; if (>= totalAfflictionTime)
    // this.startConversion(totalConversionTime)`.
    let started = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        mob.affliction_time = mob.affliction_time.saturating_add(1).max(0);
        if mob.affliction_time >= FREEZING_AFFLICTION_TICKS {
            mob.converting = true;
            mob.conversion_time = FREEZING_CONVERSION_TICKS;
            true
        } else {
            false
        }
    };
    if started {
        set_freeze_converting(server, eid, true);
    }
}

/// `Skeleton.isShaking()`/`ConversionTracker.isConverting()` — the synched
/// `DATA_STRAY_CONVERSION_ID` boolean (`Skeleton`), metadata 16.
fn is_freeze_converting(server: &beichen_state::ServerState, eid: i32) -> bool {
    server
        .entity_of(eid)
        .map(|e| match &e.data {
            EntData::Mob(mob) => mob.converting,
            _ => false,
        })
        .unwrap_or(false)
}

/// `ConversionTracker.setConverting` — the synched write.
fn set_freeze_converting(server: &mut beichen_state::ServerState, eid: i32, converting: bool) {
    use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(EntityDataItem::new(16, EntityDataValue::Boolean(converting)));
    }
}

/// `ConversionTracker.doConversion` (`ConversionTracker`, 26.3):
/// `convertTo(EntityTypes.STRAY, ConversionParams.single(this, true, true),
/// …)`, then the `1048` level event when the converted mob is not silent.
fn finish_freeze_conversion(server: &mut beichen_state::ServerState, eid: i32) {
    let pos = server.entity_of(eid).map(|e| e.pos);
    let level = server.entity_level(eid);
    crate::mobs::convert_mob(server, eid, "minecraft:stray", true, true, 0);
    let silent = server.entity_of(eid).map(|e| e.silent).unwrap_or(true);
    if !silent
        && let Some(pos) = pos
    {
        let block = mc_data::math::BlockPos::new(
            pos.x.floor() as i32,
            pos.y.floor() as i32,
            pos.z.floor() as i32,
        );
        server.broadcast_level_event_at(level, STRAY_CONVERSION_SOUND, block, 0);
    }
}
