#[allow(unused_imports)]
use rustc_hash::FxHashMap;

#[allow(unused_imports)]
use mc_ai::brain::{MemoryModuleType, MemoryValue};
#[allow(unused_imports)]
use mc_ai::{AiAction, Difficulty as AiDifficulty, EntityRef, GoalCtx, MobWorld, PathMob, RandomSource};
#[allow(unused_imports)]
use mc_data::math::{Aabb, BlockPos, Vec3};
#[allow(unused_imports)]
use mc_loot::{
    base_experience_reward, DamageSourceInfo, EntityEquipment, EntityFlagsState,
    EntityInfo, EquippedItem, LootContext,
};
#[allow(unused_imports)]
use mc_physics::{BlockGetter, Kinematics, StepKind};
#[allow(unused_imports)]
use mc_protocol::item::ItemStack;
#[allow(unused_imports)]
use mc_rules::damage::{self, ArmorPiece, DamageSource, HurtInput};
#[allow(unused_imports)]
use mc_rules::effects::{self, EffectTickCtx, TickAction, TickOutcome};
#[allow(unused_imports)]
use mc_rules::enchant;
#[allow(unused_imports)]
use rand::Rng;

#[allow(unused_imports)]
use beichen_combat::health::{self, McRand};
#[allow(unused_imports)]
use beichen_player::Player;
#[allow(unused_imports)]
use beichen_player::conn::ConnExt;
#[allow(unused_imports)]
use beichen_player::entity::living::{MobData, MobVariant};
#[allow(unused_imports)]
use beichen_player::entity::nbt::{EntityLoad, entity_from_nbt};
#[allow(unused_imports)]
use beichen_player::entity::store::{EntData, NonPlayerEntity, PhysicsWorld};
#[allow(unused_imports)]
use beichen_state::features::Feature;
#[allow(unused_imports)]
use beichen_state::level::{Level, LevelId};
#[allow(unused_imports)]
use beichen_state::misc_state::SoundSource;
#[allow(unused_imports)]
use beichen_world::LevelAccess as _;

#[allow(unused_imports)]
use crate::entities::{self, broadcast_entity_event, broadcast_sound};
#[allow(unused_imports)]
use beichen_state::ServerState;
#[allow(unused_imports)]
use crate::mobs::*;
#[allow(unused_imports)]
use super::*;

// ---------------------------------------------------------------------------
// M1: sun burning (`Mob.burnUndead`)
// ---------------------------------------------------------------------------

/// `EntityTypeTags.BURN_IN_DAYLIGHT` — `[zombie, zombie_villager, drowned,
/// skeleton, stray, bogged, wither_skeleton, phantom]` (the tag file); husk
/// and zombified_piglin are *not* in it (`Mob.aiStep` only calls
/// `burnUndead` for tagged types, `Mob`).
pub(crate) const BURN_IN_DAYLIGHT: &[&str] = &[
    "minecraft:zombie",
    "minecraft:frostbite",
    "minecraft:zombie_villager",
    "minecraft:drowned",
    "minecraft:skeleton",
    "minecraft:stray",
    "minecraft:bogged",
    "minecraft:wither_skeleton",
];

/// `Mob.burnUndead` (`Mob`): under the sun, a head-slot item
/// takes `random.nextInt(2)` damage (and breaks off) instead; without one the
/// mob ignites for 8 seconds.
///
/// `LivingEntity.aiStep`'s water sensitivity (`LivingEntity`):
///
/// ```java
/// if (this.level() instanceof ServerLevel serverLevel && this.isSensitiveToWater()
///       && this.isInWaterOrRain()) {
///    this.hurtServer(serverLevel, this.damageSources().drown(), 1.0F);
/// }
/// ```
///
/// It is the LAST statement of `aiStep`, after `travel` and `pushEntities`, so
/// the port runs it in the `post_travel` epilogue against the entity's
/// post-move position. `isSensitiveToWater()` is true for exactly four vanilla
/// types: `Enderman`, `Blaze`, `Strider` and
/// `SnowGolem`.
pub(crate) fn water_sensitivity(server: &mut beichen_state::ServerState, eid: i32) {
    if !is_sensitive_to_water(server, eid) {
        return;
    }
    // `Entity.isInWaterOrRain()` (`Entity`):
    // `isInWater() || isInRain()`.
    if !in_water_or_rain(server, eid) {
        return;
    }
    // `hurtServer(serverLevel, this.damageSources().drown(), 1.0F)`.
    let src = beichen_combat::health::mk_simple_source("minecraft:drown");
    hurt_mob(server, eid, &src, 1.0, None);
}

pub(crate) fn sun_burn(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, pos, h) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        if !BURN_IN_DAYLIGHT.contains(&mob.type_name()) || mob.living.dead || mob.living.health <= 0.0 {
            return;
        }
        (e.level, e.pos, mob.dims().1 as f64)
    };
    let feet = Vec3::new(pos.x, pos.y - h / 2.0, pos.z);
    if !is_sun_burn_tick(server, eid, level, feet, h) {
        return;
    }
    let head = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        mob.living.equipment[beichen_player::entity::living::SLOT_HEAD].clone()
    };
    if head.is_empty() {
        // `igniteForSeconds(8.0F)` (`Entity`): 8 * 20 ticks.
        if let Some(e) = server.entity_of_mut(eid) {
            e.remaining_fire_ticks = e.remaining_fire_ticks.max(160);
        }
        return;
    }
    // `if (sunBlocker.isDamageableItem())` (`Mob`): vanilla
    // draws `random.nextInt(2)` only for a damageable head item, then
    // `hurtAndBreak` (`ItemStack`), on the mob's own
    // `Entity.random` stream.
    if !beichen_menu::is_damageable(&head) {
        return;
    }
    let dmg = server
        .entity_random(eid)
        .map(|rng| rng.next_int(2))
        .unwrap_or(0);
    hurt_mob_equipment(server, eid, beichen_player::entity::living::SLOT_HEAD, dmg);
}

/// `ItemStack.getAttackAnimation()` (`ItemStack`, 26.3): the
/// held main-hand stack's `swing_animation` component, or
/// `SwingAnimation.DEFAULT` (WHACK, 6 ticks) when it has none.
pub(crate) fn held_swing_animation(server: &beichen_state::ServerState, eid: i32) -> (i32, i32) {
    use mc_protocol::packets::play_clientbound_world::{
        SWING_ANIMATION_DEFAULT_DURATION, SWING_ANIMATION_WHACK,
    };
    let stack = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => Some(mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].clone()),
        _ => None,
    });
    let Some(stack) = stack else {
        return (SWING_ANIMATION_WHACK, SWING_ANIMATION_DEFAULT_DURATION);
    };
    match stack.patch.get_named("swing_animation") {
        Some(mc_protocol::item::DataComponent::SwingAnimation { animation, duration }) => {
            (*animation, *duration)
        }
        _ => (SWING_ANIMATION_WHACK, SWING_ANIMATION_DEFAULT_DURATION),
    }
}

/// `LivingEntity.swing(hand, animation, sendToSwingingEntity = false)`'s
/// `ServerLevel` broadcast (`LivingEntity`, 26.3). The swing
/// starts only when the mob's `SwingState.startIfAble` accepts the modified
/// duration (`LivingEntity`; `getModifiedSwingDuration`,
/// `LivingEntity`); a refused swing posts nothing. An accepted
/// swing posts a `ClientboundSwingAnimationPacket` to the entity's trackers (a store
/// mob never needs the self-copy, `sendToSwingingEntity = false`).
/// `hand` is the `InteractionHand` ordinal (0 main, 1 off-hand).
pub(crate) fn swing_animation_packet(server: &mut beichen_state::ServerState, eid: i32, hand: i32, (animation, duration): (i32, i32)) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let modified = beichen_combat::combat::modified_swing_duration(&mob.living.effects, duration);
    if !mob.living.swing_state.start_if_able(modified) {
        return;
    }
    let mut body = Vec::with_capacity(8);
    mc_protocol::Encode::encode(
        &mc_protocol::packets::play_clientbound_world::SwingAnimation {
            entity_id: eid,
            hand,
            animation,
            duration,
        },
        &mut body,
    );
    server.broadcast_to_trackers(
        eid,
        mc_protocol::packets::play_clientbound_world::SwingAnimation::ID,
        bytes::Bytes::from(body),
        false,
    );
}

/// `Mob.isSunBurnTick` (`Mob`):
/// `MONSTERS_BURN` at the mob's position && `getLightLevelDependentMagicValue() > 0.5`
/// && `random.nextFloat() * 30 < (br - 0.4) * 2` && not in water/rain/powder
/// snow && `level.canSeeSky(eye pos)` — the roll is `this.random`, the mob's
/// own `Entity.random` stream (`Mob`). `MONSTERS_BURN` is set only by
/// the `day` timeline, which only `#in_overworld` dimension types run: in the
/// End (and the UHC lobby, an End-typed level) it keeps its default, false, so
/// undead never burn there (playtest 2026-11-13).
pub(crate) fn is_sun_burn_tick(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, feet: Vec3, height: f64) -> bool {
    if !server.level(level).spec.day_timeline {
        return false;
    }
    let day_time = server.level(level).world.level_dat.time_of_day;
    if !monsters_burn(day_time) {
        return false;
    }
    let eye = Vec3::new(feet.x, feet.y + height * 0.85, feet.z);
    let eye_pos = BlockPos::new(
        eye.x.floor() as i32,
        eye.y.floor() as i32,
        eye.z.floor() as i32,
    );
    let br = light_level_dependent_magic_value(&server.level(level).world, eye_pos);
    if br <= 0.5 {
        return false;
    }
    let sun_roll = server.entity_random(eid).map(|rng| rng.next_f32());
    if sun_roll.map_or(true, |r| r * 30.0 >= ((br - 0.4) * 2.0) as f32) {
        return false;
    }
    // `isInWaterOrRain || isInPowderSnow || wasInPowderSnow` (powder snow is
    // not modelled; water/rain come from the block + weather state).
    let in_water = mc_ai::world::is_water_state(
        server.level(level).world.block_state(BlockPos::new(
            feet.x.floor() as i32,
            feet.y.floor() as i32,
            feet.z.floor() as i32,
        )),
    );
    if in_water || (server.core().weather_rain && world_can_see_sky(&server.level(level).world, eye_pos)) {
        return false;
    }
    world_can_see_sky(&server.level(level).world, eye_pos)
}

/// `Timelines` `minecraft:monsters_burn` (`data/minecraft/timeline/day.json`
/// keyframes 12542 = false, 23460 = true on the 24000-tick overworld day,
/// OR-composed, default false): the burn window is everything outside
/// `[12542, 23460)`.
pub(crate) fn monsters_burn(day_time: i64) -> bool {
    beichen_world::environment::day_bool("gameplay/monsters_burn", day_time, false)
}

