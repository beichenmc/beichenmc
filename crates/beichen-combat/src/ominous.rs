//! `OminousItemSpawner` (`OminousItemSpawner`) — the trial-chamber
//! item shower: a no-physics entity that pops its stack (as an item or
//! as the projectile that carries it) after `spawn_item_after_ticks`.
//!
//! Vanilla anchors:
//! - `create`: `spawnItemAfterTicks = random.nextIntBetweenInclusive(60, 120)`.
//! - `tickServer`: the about-to-spawn sound at
//!   `tickCount == spawnItemAfterTicks - TICKS_BEFORE_ABOUT_TO_SPAWN_SOUND`
//!   (36), then `spawnItem()` + `kill`.
//! - `spawnItem`: a `ProjectileItem` stack becomes its
//!   projectile (shot DOWN with the item's dispense power/uncertainty,
//!   owner = the spawner), anything else an `ItemEntity`;
//!   `levelEvent(3021, pos, 1)` then the stack clears.
//! - `ProjectileItem.DispenseConfig` (`ProjectileItem`,
//!   ): default power 1.1 / uncertainty 6.0 with the per-item
//!   overrides below.

use beichen_player::entity::store::{EntData, ThrowableKind};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

use beichen_state::level::LevelId;
use beichen_state::ServerState;
use crate::host::CombatOps as _;
use beichen_state::misc_state::SoundSource;

/// `TICKS_BEFORE_ABOUT_TO_SPAWN_SOUND`.
pub const TICKS_BEFORE_ABOUT_TO_SPAWN_SOUND: i64 = 36;

/// `OminousItemSpawner.create(level, item)`.
pub fn create(server: &mut ServerState, level: LevelId, pos: Vec3, item: ItemStack) -> i32 {
    // `random.nextIntBetweenInclusive(60, 120)` = `nextInt(61) + 60`.
    let after = (server.game_rng().next_int(61) + 60) as i64;
    spawn_with_delay(server, level, pos, item, after)
}

/// `OminousItemSpawner` with its `spawnItemAfterTicks` already drawn. The trial
/// spawner draws the delay from the level random (`OminousItemSpawner.create`
/// reads `level.getRandom()` there), so it passes the value in.
pub fn spawn_with_delay(
    server: &mut ServerState,
    level: LevelId,
    pos: Vec3,
    item: ItemStack,
    after: i64,
) -> i32 {
    server.spawn_entity(
        level,
        EntData::OminousItemSpawner {
            item: Some(item),
            spawn_item_after_ticks: after,
        },
        pos,
        Vec3::default(),
        0.0,
        0.0,
        None,
    )
}

/// `OminousItemSpawner.tick`'s server half. The timing uses the
/// entity's own `tickCount` (the port's `tick_count`), never a wall-tick
/// offset from the spawn command.
pub fn tick_spawner(server: &mut ServerState, eid: i32) {
    let (level, pos, ticks, after) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::OminousItemSpawner { spawn_item_after_ticks, .. } = &e.data else {
            return;
        };
        (e.level, e.pos, e.tick_count() as i64, *spawn_item_after_ticks)
    };
    if ticks == after - TICKS_BEFORE_ABOUT_TO_SPAWN_SOUND {
        server.broadcast_sound(
            level,
            "minecraft:block.trial_spawner.about_to_spawn_item",
            pos,
            SoundSource::Neutral,
            1.0,
            1.0,
        );
    }
    if ticks < after {
        if let Some(e) = server.entity_of_mut(eid) {
            e.bump_tick();
        }
        return;
    }
    let item = match server.entity_of_mut(eid) {
        Some(e) => match &mut e.data {
            EntData::OminousItemSpawner { item, .. } => item.take(),
            _ => None,
        },
        None => return,
    };
    spawn_item(server, level, eid, pos, item);
    // `this.kill(level)` — a plain discard (the spawner never drops).
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
}

/// `spawnItem`.
fn spawn_item(
    server: &mut ServerState,
    level: LevelId,
    spawner: i32,
    pos: Vec3,
    item: Option<ItemStack>,
) {
    let Some(stack) = item else { return };
    if stack.count <= 0 {
        return;
    }
    if let Some((kind, power, uncertainty)) = projectile_for(stack.item.name()) {
        // `ProjectileItem.asProjectile(level, this.position(), item,
        // Direction.DOWN)` + `spawnProjectileUsingShoot(..., 0, -1, 0,
        // power, uncertainty)`: the shooter is the spawner itself, which
        // is not moving, so the momentum term is zero. (The per-item
        // `positionFunction` nudges the spawn point a fraction of a block;
        // the shower is spawned at the spawner's own centre here.)
        let vel = mc_rules::projectile::movement_to_shoot(
            Vec3::new(0.0, -1.0, 0.0),
            power,
            uncertainty,
            &mut server.game_rng(),
        );
        let data = match kind {
            ProjectileKind::Arrow { spectral } => EntData::Arrow {
                base_damage: 2.0,
                crit: false,
                pickup: 0,
                life: 0,
                in_ground: false,
                in_ground_time: 0,
                in_block_state: None,
                pierce: 0,
                owner: None,
                spectral,
                potion: None,
                potion_scale: 1.0,
                fired_from_weapon: None,
                pierced_killed: Vec::new(),
                pickup_item: None,
            },
            ProjectileKind::Throwable(t) => EntData::Throwable {
                kind: t,
                stack: stack.clone(),
                owner: None,
                life: 0,
             accel: 0.0,},
            // A dispensed fire charge is a `SmallFireball`
            // (`FireChargeItem.asProjectile`).
            ProjectileKind::FireCharge => EntData::SmallFireball { owner: None, life: 0 },
        };
        let spawned = server.spawn_entity(
            level,
            data,
            pos,
            vel,
            0.0,
            0.0,
            Some(spawner),
        );
        // `projectile.setOwner(this)` — `spawn_entity`'s owner argument is
        // the store's owner field, which is the spawner here; the
        // ownerless-in-save case is the same shape as the other
        // block-originated projectiles.
        let _ = spawned;
    } else {
        // `new ItemEntity(level, getX(), getY(), getZ(), item)` (`OminousItemSpawner`): the spawner's
        // FEET, the constructor's velocity, no pickup delay (0).
        let feet = server.entity_of(spawner).map(|e| e.feet_pos()).unwrap_or(pos);
        server.spawn_item_ctor(level, feet, 0, stack);
    }
    // `level.levelEvent(3021, this.blockPosition(), 1)` — the shower's
    // sound/particles event.
    server.broadcast_level_event_at(
        level,
        3021,
        BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32),
        1,
    );
}

/// The projectile a stack becomes (`ProjectileItem` implementors the port
/// models).
enum ProjectileKind {
    Arrow { spectral: bool },
    Throwable(ThrowableKind),
    FireCharge,
}

/// `OminousItemSpawner.spawnProjectile`'s `projectileItem` switch:
/// `(kind, power, uncertainty)` from `ProjectileItem.DispenseConfig`
/// (`ProjectileItem` default 1.1/6.0; per-item overrides in
/// `ThrowablePotionItem`, `ExperienceBottleItem`,
/// `WindChargeItem`, `FireChargeItem`).
fn projectile_for(name: &str) -> Option<(ProjectileKind, f32, f32)> {
    Some(match name {
        "minecraft:arrow" => (ProjectileKind::Arrow { spectral: false }, 1.1, 6.0),
        "minecraft:spectral_arrow" => (ProjectileKind::Arrow { spectral: true }, 1.1, 6.0),
        "minecraft:snowball" => (ProjectileKind::Throwable(ThrowableKind::Snowball), 1.1, 6.0),
        "minecraft:egg" => (ProjectileKind::Throwable(ThrowableKind::Egg), 1.1, 6.0),
        "minecraft:ender_pearl" => {
            (ProjectileKind::Throwable(ThrowableKind::EnderPearl), 1.1, 6.0)
        }
        // `ThrowablePotionItem.asProjectile` picks the class per item
        // (`LingeringPotionItem`); the spawner's dispense config is
        // the potion one for both (`ThrowablePotionItem.createDispenseConfig`).
        "minecraft:splash_potion" => (
            ProjectileKind::Throwable(ThrowableKind::ThrownPotion),
            1.375,
            3.0,
        ),
        "minecraft:lingering_potion" => (
            ProjectileKind::Throwable(ThrowableKind::LingeringPotion),
            1.375,
            3.0,
        ),
        "minecraft:experience_bottle" => (
            ProjectileKind::Throwable(ThrowableKind::ThrownExpBottle),
            1.375,
            3.0,
        ),
        "minecraft:wind_charge" => (
            ProjectileKind::Throwable(ThrowableKind::WindCharge),
            1.0,
            6.6666665,
        ),
        "minecraft:fire_charge" => (ProjectileKind::FireCharge, 1.0, 6.6666665),
        _ => return None,
    })
}
