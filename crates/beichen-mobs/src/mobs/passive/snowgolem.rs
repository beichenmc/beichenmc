//! Snow golem — `SnowGolem`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! Documented omissions:
//! - The `SNOW_GOLEM_MELTS` check reads the dimension and biome layers of the environment
//!   attributes (`beichen_world::environment`); the timeline layer has no such track.

use mc_ai::goals::{
    LookAtPlayerGoal, NearestAttackableTargetGoal, RandomLookAroundGoal, RangedAttackGoal,
    RangedKind, TargetKind, WaterAvoidingRandomStrollGoal,
};
use mc_ai::EntityRef;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::{EntData, ThrowableKind};
use crate::entities::{self, broadcast_sound};
use beichen_state::misc_state::SoundSource;

/// `SnowGolem.registerGoals` (`SnowGolem`).
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    // `new RangedAttackGoal(this, 1.25, 20, 10.0F)` — a snowball
    // (`SnowGolem.performRangedAttack`).
    goals.add_goal(
        1,
        Box::new(RangedAttackGoal::new(RangedKind::Snowball, 1.25, 20, 10.0)),
    );
    goals.add_goal(
        2,
        Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 1.0000001e-5)),
    );
    goals.add_goal(3, Box::new(LookAtPlayerGoal::new(6.0)));
    goals.add_goal(4, Box::new(RandomLookAroundGoal::new()));
    // `NearestAttackableTargetGoal<>(this, Mob.class, 10, true, false,
    // (target, level) -> target instanceof Enemy)` (`SnowGolem`).
    // The mob category stands in for the `Enemy` interface (`monster`).
    targets.add_goal(
        1,
        Box::new(
            NearestAttackableTargetGoal::with_interval(TargetKind::Any, 10, true, false)
                .with_selector(is_enemy),
        ),
    );
}

/// `target instanceof Enemy` — the `monster` mob category (`EntityType`
/// category table).
fn is_enemy(e: &EntityRef) -> bool {
    mc_data::entity::EntityType(e.type_id).record().category == "monster"
}

/// `SnowGolem` eye height (`entities.json` `snow_golem.eye_height`, 1.7): the
/// snowball launch point (`getEyeY()`) and the shear drop point
/// (`getEyeHeight()`, `SnowGolem.shear`, `SnowGolem`).
pub const EYE_HEIGHT: f64 = 1.7;

/// `SnowGolem.performRangedAttack` (`SnowGolem`): a snowball
/// with `shoot(xd, yd + sqrt(xd²+zd²) * 0.2 - projectile.getY(), zd, 1.6F,
/// 12.0F)` from `eyeY - 0.1`.
pub fn throw_snowball(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let Some((eye, level)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let h = mob.dims().1 as f64;
        let eye = Vec3::new(e.pos.x, e.pos.y - h / 2.0 + EYE_HEIGHT, e.pos.z);
        Some((eye, e.level))
    }) else {
        return;
    };
    let Some(t) = crate::mobs::resolve_entity_ref(server, target) else { return };
    let xd = t.pos.x - eye.x;
    // `target.getEyeY() - 1.1`.
    let yd = t.eye_y - 1.1;
    let zd = t.pos.z - eye.z;
    let yo = (xd * xd + zd * zd).sqrt() * 0.20000000298023224;
    // `shoot(xd, yd + yo - projectile.getY(), zd, 1.6F, 12.0F)` — the
    // projectile spawns at `eyeY - 0.1`.
    let dir_y = yd + yo - (eye.y - 0.1);
    let stack = ItemStack {
        item: mc_data::item::Item::from_name("minecraft:snowball").unwrap_or(mc_data::item::Item::AIR),
        count: 1,
        patch: Default::default(),
    };
    // The store keeps the physics centre (the snowball's half-height 0.125).
    let spawn = Vec3::new(eye.x, eye.y - 0.1 + 0.125, eye.z);
    // `this.rangedAttackUncertainty(serverLevel)` (`SnowGolem`,
    // 26.3: a constant 12.0, replacing the inlined literal).
    let uncertainty = crate::mobs::ranged_attack_uncertainty(server, "minecraft:snow_golem");
    // The snowball's own `Entity.random` stream carries the launch spread
    // (`Projectile.getMovementToShoot`, `Projectile`); the
    // spawned snowball continues that stream (`spawn_entity_built`).
    entities::spawn_entity_built(server, level, Some(eid), spawn, |rng| {
        let vel = crate::mobs::shoot_direction(
            xd,
            dir_y,
            zd,
            1.6,
            uncertainty,
            rng,
        );
        let (yaw, pitch) = crate::mobs::velocity_rotations(vel);
        (
            EntData::Throwable { kind: ThrowableKind::Snowball, owner: Some(eid), life: 0, stack, accel: 0.0 },
            vel,
            yaw,
            pitch,
        )
    });
    // `SnowGolem.performRangedAttack`'s shoot sound (`SnowGolem`) —
    // the golem's own `getRandom()`.
    let pitch = server
        .entity_random(eid)
        .map(|rng| 0.4 / (rng.next_f32() * 0.4 + 0.8))
        .unwrap_or(0.5);
    broadcast_sound(server, level, "minecraft:entity.snow_golem.shoot", eye, SoundSource::Neutral, 1.0, pitch);
}

/// `SnowGolem.aiStep`'s block half (`SnowGolem`): place snow in
/// the four cells around the golem's feet when they are air and the snow can
/// survive, MOB_GRIEFING gated. The melting check comes first (`SnowGolem`).
///
/// The golem's `isSensitiveToWater` (`SnowGolem`) drown damage is not
/// here: `LivingEntity.aiStep`'s single site (`LivingEntity`)
/// applies it, through the shared `water_sensitivity` step.
pub fn post_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, feet) = {
        let Some(e) = server.entity_of(eid) else { return };
        (e.level, e.feet_pos())
    };
    // `SnowGolem.aiStep` (`SnowGolem`): `SNOW_GOLEM_MELTS` at the golem's position,
    // the biome's override or else the dimension's value, → `hurtServer(onFire, 1.0)`.
    // Cached at level construction: a per-tick `to_string()` here would allocate
    // for every snow golem every tick.
    let dimension = &server.level(level).dimension_name;
    // `Level.getBiome(this.position())`: the block the position falls in (`BlockPos.containing`).
    let block = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    let biome = crate::spawning::biome_name_at(server, level, block);
    if beichen_world::environment::positional_bool(dimension, biome, "snow_golem_melts", false) {
        let src = beichen_combat::health::mk_simple_source("minecraft:on_fire");
        crate::mobs::hurt_mob(server, eid, &src, 1.0, None);
        if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
            return;
        }
        // `SnowGolem.aiStep` is if/else-if: a melting golem burns this tick
        // instead of trailing snow.
        return;
    }
    let mob_griefing = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_GRIEFING,
    );
    if !mob_griefing {
        return;
    }
    let Some(snow) = mc_data::block::Block::from_name("minecraft:snow") else { return };
    let snow_state = snow.default_state();
    // Feet come from `feet_pos()` (the mob's own dims half-height, the same
    // derivation that centred the store pos): a hard-coded 0.95 literal sits
    // 1.2e-8 above f64(1.9f32)/2, so a golem standing exactly on a block
    // boundary floored its feet into the support block below and never
    // trailed snow.
    let yy = feet.y.floor() as i32;
    for i in 0..4 {
        let xx = ((feet.x + ((i % 2 * 2 - 1) as f64) * 0.25).floor()) as i32;
        let zz = ((feet.z + (((i / 2) % 2 * 2 - 1) as f64) * 0.25).floor()) as i32;
        let snow_pos = BlockPos::new(xx, yy, zz);
        let below = BlockPos::new(xx, yy - 1, zz);
        let world = &server.level(level).world;
        if !world.block_state(snow_pos).is_air() {
            continue;
        }
        // `SnowLayerBlock.canSurvive` (`SnowLayerBlock`): the block below
        // must not be in `#cannot_support_snow_layer` (ice, packed ice, …)
        // — checked before placing, since a layer set here would not pop
        // until a neighbour changed. The sturdy-face half stays
        // approximated with "below is not air" (the port has no
        // `isFaceSturdy` on the world).
        let below_state = world.block_state(below);
        if below_state.is_air()
            || below_state.block().is_in_tag("minecraft:cannot_support_snow_layer")
        {
            continue;
        }
        server.set_block(
            level,
            snow_pos,
            snow_state,
            beichen_world::update::flags::UPDATE_ALL,
        );
    }
}

/// `SnowGolem.hasPumpkin` (`SnowGolem`): the shear gate for
/// `interact::try_shear_snow_golem`.
pub fn has_pumpkin(mob: &MobData) -> bool {
    matches!(mob.variant, MobVariant::SnowGolem { pumpkin: true })
}
