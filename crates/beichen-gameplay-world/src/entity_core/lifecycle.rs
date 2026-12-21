#![allow(unused_imports, dead_code)]
use bytes::Bytes;
use beichen_world::LevelAccess as _;
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
use mc_physics::AabbExt;
use mc_protocol::Encode;
use mc_protocol::item::{DataComponent, ItemStack, Slot, SoundEvent};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue, ParticleData, ParticleOptions};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_rules::consumables;
use mc_rules::damage::{self, DamageSource};
use mc_rules::effects::MobEffectInstance;
use mc_rules::explosion;
use mc_rules::projectile::{BREEZE_WIND_CHARGE_RADIUS, WIND_CHARGE_RADIUS};

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::{EntData, EntityKind, NonPlayerEntity, PhysicsWorld, ProjectileWorld, ThrowableKind};
use beichen_player::entity::{EntityTracker, TrackedEntity};
use beichen_state::level::LevelId;
use beichen_player::conn::ConnExt;
use beichen_state::ServerState;
use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use crate::level_ctx::LevelCtx;
use super::*;

/// Bukkit `SpawnReason.CUSTOM` equivalent — a plugin's own deliberate spawn
/// (`World.spawn(Location, Class)`); spawn vetoes that block natural or
/// command spawns exempt it (the UHC lobby's spawn veto does).
pub const SPAWN_REASON_CUSTOM: &str = "custom";

// ---------------------------------------------------------------------------
// Small math helpers (Aabb/Vec3 extensions mc-data doesn't expose)
// ---------------------------------------------------------------------------

/// `AABB.inflate(dx,dy,dz)`.
#[inline]
pub fn inflate(aabb: &Aabb, dx: f64, dy: f64, dz: f64) -> Aabb {
    Aabb::new(
        aabb.min_x - dx,
        aabb.min_y - dy,
        aabb.min_z - dz,
        aabb.max_x + dx,
        aabb.max_y + dy,
        aabb.max_z + dz,
    )
}

/// `AABB.inflate(d)` — uniform.
#[inline]
pub fn inflate_uniform(aabb: &Aabb, d: f64) -> Aabb {
    inflate(aabb, d, d, d)
}

/// `ChunkMap.TrackedEntity` range in blocks.
///
/// Vanilla (`KnobBase::Vanilla`): `EntityType.clientTrackingRange() * 16`
/// (`EntityType` builder; `tracking_range_for`), which
/// `ChunkMap.TrackedEntity.range` stores verbatim.
///
/// Spigot/Paper/Purpur (`TrackingRange.getEntityTrackingRange`,
/// `paper-server/src/main/java/org/spigotmc/TrackingRange` — the
/// 26.3 `org/spigotmc/TrackingRange.class` bytecode is the same method)
/// replaces it per **activation type**, in this order: a `ServerPlayer` →
/// `players`; an `EnderDragon` → `serverViewDistance << 4`
/// (`ChunkMap.setServerViewDistance` clamps to 2..32,
/// `ChunkMap`); RAIDER / MONSTER / FLYING_MONSTER → `monsters`;
/// WATER / VILLAGER / ANIMAL → `animals`; and `MISC` splits three ways —
/// `ItemFrame` / `Painting` / `ItemEntity` / `ExperienceOrb` → `misc`,
/// `Display` → `display`, everything else → `other`.
///
/// The percentage (`entity-broadcast-range-percentage`) is applied by
/// `MinecraftServer.getScaledTrackingDistance` (`DedicatedServer`)
/// inside `ChunkMap.TrackedEntity.getEffectiveRange`
/// (`ChunkMap`), after the passenger max: `pct * range / 100`
/// with integer truncation. Truncation is monotone, so folding it in here per
/// entity and taking the max across passengers later yields the same value.
pub fn tracking_range_for_knobs(knobs: &beichen_paper::Knobs, entity_type: &str) -> f64 {
    // `EntityType.clientTrackingRange() == 0` ⇒ never sent: `ChunkMap
    // .TrackedEntity` pairs only when `distanceSqr < range * range`, and
    // `Marker.getAddEntityPacket` throws with the comment "Markers should
    // never be sent" (`Marker`). `TrackingRange` returns that 0
    // unchanged (`if (defaultRange == 0) return defaultRange`), and no Spigot
    // category range may resurrect such a type.
    if beichen_player::entity::tracking_range_for(entity_type) == 0.0 {
        return 0.0;
    }
    if knobs.base == beichen_paper::KnobBase::Vanilla {
        return beichen_player::entity::tracking_range_for(entity_type);
    }
    use beichen_state::entity_util::ActivationType;
    let r = &knobs.spigot.entity_tracking_range;
    let blocks = if entity_type == "minecraft:player" {
        // `entity instanceof ServerPlayer` (`TrackingRange`).
        r.players
    } else if entity_type == "minecraft:ender_dragon" {
        // `entity instanceof EnderDragon` → `((ServerLevel) entity.level())
        // .getChunkSource().chunkMap.serverViewDistance << 4`
        // (`TrackingRange`).
        knobs.server.view_distance.clamp(2, 32) << 4
    } else {
        match beichen_state::entity_util::activation_type_for_type(entity_type) {
            // `case RAIDER: case MONSTER: case FLYING_MONSTER:`
            // (`TrackingRange`).
            ActivationType::Raider | ActivationType::Monster | ActivationType::FlyingMonster => {
                r.monsters
            }
            // `case WATER: case VILLAGER: case ANIMAL:` (`TrackingRange`).
            ActivationType::Water | ActivationType::Villager | ActivationType::Animal => r.animals,
            // `case MISC:` falls through to the three instanceof tests
            // (`TrackingRange`).
            ActivationType::Misc => match entity_type {
                "minecraft:item_frame" | "minecraft:glow_item_frame" | "minecraft:painting"
                | "minecraft:item" | "minecraft:experience_orb" => r.misc,
                "minecraft:block_display" | "minecraft:item_display" | "minecraft:text_display" => {
                    r.display
                }
                _ => r.other,
            },
        }
    };
    ((blocks as i64) * (knobs.server.entity_broadcast_range_percentage as i64) / 100) as f64
}

/// `Vec3` → containing `BlockPos` (`BlockPos.containing`).
#[inline]
pub fn block_pos_of(v: Vec3) -> BlockPos {
    BlockPos::new(v.x.floor() as i32, v.y.floor() as i32, v.z.floor() as i32)
}

/// `BlockPos` → center `Vec3` (`BlockPos.getCenter`).
#[inline]
pub fn block_center(p: BlockPos) -> Vec3 {
    Vec3::new(p.x as f64 + 0.5, p.y as f64 + 0.5, p.z as f64 + 0.5)
}

// ---------------------------------------------------------------------------
// Spawn / remove plumbing
// ---------------------------------------------------------------------------

/// `EntData` → `mc_physics::StepKind` (per-tick formula selector).
pub(super) fn step_kind_of(data: &EntData) -> mc_physics::StepKind {
    use mc_physics::StepKind;
    match data {
        EntData::Item { .. } => StepKind::Item,
        EntData::Orb { .. } => StepKind::ExperienceOrb,
        EntData::Arrow { .. } | EntData::Trident { .. } => StepKind::Arrow,
        EntData::Throwable { kind, .. } => match kind {
            ThrowableKind::ThrownPotion
            | ThrowableKind::LingeringPotion
            | ThrowableKind::ThrownExpBottle => StepKind::Potion,
            ThrowableKind::WindCharge | ThrowableKind::BreezeWindCharge => StepKind::WindCharge,
            _ => StepKind::Throwable,
        },
        EntData::Tnt { .. } => StepKind::Tnt,
        // `FallingBlock` has no dedicated formula in mc-physics; it falls
        // like `PrimedTnt` (gravity + `move` + drag) without the bounce.
        EntData::FallingBlock { .. } => StepKind::Tnt,
        EntData::Firework { .. } => StepKind::WindCharge,
        // Owns its tick (no physics) — the arm exists for match totality.
        EntData::AreaCloud { .. } => StepKind::Item,
        EntData::MinecartTnt { .. } => StepKind::MinecartOffRail,
        // Boats and carts own their whole tick (`tick_entity` short-circuits
        // them into `gameplay::vehicle`); the arms exist for totality.
        EntData::Boat(_) => StepKind::Item,
        EntData::Minecart(_) => StepKind::MinecartOffRail,
        // `ArmorStand extends LivingEntity`, so a gravity stand falls along
        // the `LivingEntity.travel` air path; a `NoGravity`/marker stand
        // never reaches the step (`tick_entity` short-circuits it).
        EntData::ArmorStand { .. } => StepKind::Living,
        // The knot is block-attached: no movement code ever runs
        // (`BlockAttachedEntity.move` discards on any delta,
        // `BlockAttachedEntity`); the arm is for totality.
        EntData::LeashKnot { .. } => StepKind::Item,
        // These short-circuit in `tick_entity` (they own their tick); the
        // arms only exist for match totality.
        EntData::Dragon(_) => StepKind::Living,
        EntData::Crystal(_) => StepKind::Item,
        EntData::DragonFireball { .. } | EntData::SmallFireball { .. } => StepKind::WindCharge,
        EntData::LargeFireball { .. } => StepKind::WindCharge,
        // `WitherSkull extends AbstractHurtingProjectile` — the fireball
        // module owns its whole tick (no gravity, own inertia); the kind is
        // for totality.
        EntData::WitherSkull { .. } => StepKind::WindCharge,
        // These short-circuit in `tick_entity` (own ticks; `EvokerFangs`
        // never moves, the bullet is `noPhysics`). Arms for totality only.
        EntData::EvokerFangs { .. } | EntData::ShulkerBullet { .. } => StepKind::Item,
        // The bobber owns its whole tick (`gameplay::fishing::tick_bobber` —
        // `FishingHook.tick`'s custom drag/water state machine); the arm
        // exists for match totality.
        EntData::FishingBobber { .. } => StepKind::Item,
        // The hanging family is block-attached: no gravity, no step
        // (`BlockAttachedEntity.move` kills on any delta); the arm
        // exists for match totality — the tick short-circuits above.
        EntData::ItemFrame { .. } | EntData::Painting { .. } => StepKind::Item,
        // `Cushion` is block-attached too: no gravity, no step (`BlockAttachedEntity.move`
        // discards on any delta, `BlockAttachedEntity`).
        EntData::Cushion { .. } => StepKind::Item,
        // The bolt owns its tick and never moves (`gameplay::lightning`).
        EntData::Lightning { .. } => StepKind::Item,
        // `Mannequin` is a `LivingEntity` with no AI: it
        // falls with gravity and can be pushed
        // (`Mannequin.aiStep` → `LivingEntity.tick` →
        // `travel`), but never moves on its own (and an
        // `immovable` mannequin is `isImmobile`,
        // `Mannequin`). The air/water
        // `LivingEntity.travel` formulas apply.
        EntData::Mannequin(_) => StepKind::Living,
        // `LlamaSpit.getDefaultGravity` = 0.06 with the `Projectile` 0.99
        // inertia (`LlamaSpit`) — the air throwable formula with
        // the gravity override below.
        EntData::LlamaSpit { .. } => StepKind::Throwable,
        // `Marker` never ticks and never moves (`Marker`), and
        // the spawner is `noPhysics`; both arms are for match totality.
        EntData::Marker | EntData::OminousItemSpawner { .. } => StepKind::Item,
        // The eye steers and moves itself (`gameplay::eye_of_ender`); the
        // arm exists for match totality.
        EntData::EyeOfEnder { .. } => StepKind::Item,
        // `Interaction.tick` is empty (`Interaction`); the
        // arm exists for match totality.
        EntData::Interaction { .. } => StepKind::Item,
        // Displays are data-only on the server (`Display.tick`'s body is
        // client-side apart from the vehicle check).
        EntData::Display { .. } => StepKind::Item,
        // `LivingEntity.travel`'s air branch — `Mob` has no swim/elytra yet
        // (M0). AI input is applied by `mobs::tick_mob` before the step.
        EntData::Mob(_) => StepKind::Living,
    }
}

/// `Server::spawn_entity` / block-originated spawn implementation —
/// allocates the tracker record + store entry in `level`, marks the new
/// entity dirty so the next `entity_sync_tick` pairs it with every in-range
/// viewer. Returns the new network eid.
///
/// `pos` is the entity's *center* (the `Kinematics` convention): callers
/// that think in vanilla feet-positions should add `half.y`.
pub fn spawn_entity(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    data: EntData,
    pos: Vec3,
    vel: Vec3,
    y_rot: f32,
    x_rot: f32,
    owner: Option<i32>,
) -> i32 {
    let kind = data.kind();
    let eid = server.alloc_eid();
    let eid = spawn_entity_reserved(server, level, eid, data, pos, vel, y_rot, x_rot, owner);
    // `Projectile.tick`'s first-tick arm (`Projectile`):
    // `gameEvent(PROJECTILE_SHOOT, this.getOwner())` — `Entity.gameEvent
    // (event, sourceEntity)` posts at the projectile position with the
    // owner as `Context.sourceEntity` (`Entity`). The port
    // fires it at spawn (a fresh projectile's first tick is its spawn
    // tick); a projectile loaded from chunk NBT does not re-fire (vanilla's
    // transient `hasBeenShot` would).
    if matches!(
        kind,
        beichen_player::entity::store::EntityKind::Arrow
            | beichen_player::entity::store::EntityKind::SpectralArrow
            | beichen_player::entity::store::EntityKind::Trident
            | beichen_player::entity::store::EntityKind::Snowball
            | beichen_player::entity::store::EntityKind::IceBall
            | beichen_player::entity::store::EntityKind::Egg
            | beichen_player::entity::store::EntityKind::EnderPearl
            | beichen_player::entity::store::EntityKind::ThrownPotion
            | beichen_player::entity::store::EntityKind::LingeringPotion
            | beichen_player::entity::store::EntityKind::ThrownExpBottle
            | beichen_player::entity::store::EntityKind::WindCharge
            | beichen_player::entity::store::EntityKind::DragonFireball
            | beichen_player::entity::store::EntityKind::SmallFireball
            | beichen_player::entity::store::EntityKind::LargeFireball
            | beichen_player::entity::store::EntityKind::ShulkerBullet
            | beichen_player::entity::store::EntityKind::WitherSkull
            | beichen_player::entity::store::EntityKind::BreezeWindCharge
    ) {
        let at = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or(pos);
        use beichen_world::LevelAccess as _;
        server.level_ctx(level).game_event(
            beichen_world::game_event::GameEvent::PROJECTILE_SHOOT,
            at,
            beichen_world::game_event::GameEventCtx::of_source(owner),
        );
    }
    notify_projectile_launch(server, eid, owner);
    eid
}

/// `ProjectileLaunchEvent` for a player-owned projectile (Paper; observe-only). Only a kind whose
/// vanilla class extends `Projectile` fires it; a firework rocket does not (`FireworkRocketEntity`).
/// A non-player owner (a mob's arrow) fires nothing.
pub(super) fn notify_projectile_launch(server: &mut beichen_state::ServerState, eid: i32, owner: Option<i32>) {
    use beichen_player::entity::store::EntityKind as K;
    let shooter = owner.filter(|o| server.players().players.contains_key(o));
    if shooter.is_none() && server.services.replay.runs.is_empty() { return; }
    let Some(e) = server.entity_of(eid) else { return };
    let projectile = matches!(
        e.kind,
        K::Arrow
            | K::SpectralArrow
            | K::Trident
            | K::Snowball
            | K::Egg
            | K::EnderPearl
            | K::ThrownPotion
            | K::LingeringPotion
            | K::ThrownExpBottle
            | K::WindCharge
            | K::BreezeWindCharge
            | K::SmallFireball
            | K::LargeFireball
            | K::DragonFireball
            | K::WitherSkull
            | K::ShulkerBullet
            | K::LlamaSpit
            | K::FishingBobber
    );
    if !projectile { return; }
    let kind = e.kind.type_name();
    beichen_state::replay::actions::projectile(server, eid, true, None, None);
    let Some(shooter) = shooter else { return };
    if !server.listens(beichen_state::hooks::EventKind::ProjectileLaunch) { return; }
    let mut g = server.take_game_slot();
    if let Some(g) = g.as_mut() {
        g.on_projectile_launch(server.as_host_ops_mut(), eid, shooter, kind);
    }
    let _ = server.swap_game_slot(g);
}

/// `spawn_entity` with a caller-reserved eid (the plugin host allocates the
/// eid itself so `entity.spawn` can return it synchronously).
#[allow(clippy::too_many_arguments)]
pub fn spawn_entity_reserved(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    eid: i32,
    data: EntData,
    pos: Vec3,
    vel: Vec3,
    y_rot: f32,
    x_rot: f32,
    owner: Option<i32>,
) -> i32 {
    let kind = data.kind();
    let range = tracking_range_for_knobs(server.level_knobs(level), kind.type_name());
    let rng_base = server.rng_base();
    let owner_uuid = owner.and_then(|o| {
        server
            .players()
            .players
            .get(&o)
            .map(|p| p.identity.uuid)
            .or_else(|| server.entity_of(o).map(|oe| oe.uuid))
    });
    let (_, worlds, players, _) = server.state_split_mut();
    spawn_entity_parts(
        &mut worlds.levels[level.0 as usize].entities,
        &mut players.tracker,
        eid,
        level,
        data,
        pos,
        vel,
        y_rot,
        x_rot,
        owner,
        range,
        rng_base,
    );
    if let Some(u) = owner_uuid {
        if let Some(e) = worlds.levels[level.0 as usize].entities.get_mut(eid) {
            e.owner_uuid = Some(Box::new(u));
        }
    }
    // `ChunkMap.addEntity` → `TrackedEntity.updatePlayers` (ChunkMap:
    // 1158-1169): the viewers are paired right at the spawn, so the pairing
    // bundle precedes whatever the spawner sends next (`GiveCommand`: drop,
    // then the pickup sound, then `broadcastChanges`). The tick's
    // `sendChanges` then only sees the entity's movement.
    let threshold = server.play_threshold();
    server.reeval_entity_viewers(eid, threshold);
    eid
}

thread_local! {
    /// Test-support override of the [`entity_random_stream`] key: `Some(n)`
    /// means "the next spawned entity's stream is index `n`, then `n+1`, …"
    /// instead of the entity id. `None` (production, always) keys by eid.
    /// Set by [`pin_entity_streams`] and cleared by [`unpin_entity_streams`].
    static ENTITY_STREAM_KEY: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// The entity's own `Entity.random` stream (`Entity`): vanilla
/// seeds `RandomSource.create()` from entropy (non-deterministic across
/// runs), the port seeds it from the resolved server base seed and the eid
/// so every draw a seeded server takes for this entity replays exactly.
/// This is the same identity derivation the lightning/eye flake fixes used
/// (`GameRng::stream(rng_base, eid)`), so their pinned outcomes replay
/// unchanged on the shared stream model.
///
/// The eid is not stable across runs of the SAME test: it is
/// `Entity.entityCounter`, so every entity the async entity-chunk reads and
/// the natural-spawn pass happen to create during boot shifts it, and a
/// goal-gated draw (`NearestAttackableTargetGoal.canUse`'s
/// `nextInt(10) != 0`, `NearestAttackableTargetGoal`) then
/// fires on a different tick every run — the gate's `zombie_walk_speed` and
/// `zombie_baby_speed` lottery. [`pin_entity_streams`] removes the eid from
/// the derivation for tests; production never calls it.
pub fn entity_random_stream(rng_base: u64, eid: i32) -> mc_random::GameRng {
    let index = ENTITY_STREAM_KEY.with(|k| match k.get() {
        Some(next) => {
            k.set(Some(next.wrapping_add(1)));
            next
        }
        None => eid as u64,
    });
    mc_random::GameRng::stream(rng_base, index)
}

/// Test-support: key every subsequent [`entity_random_stream`] by a
/// per-thread spawn COUNTER instead of the entity id, starting at 0. An
/// entity a test spawns then replays the same `Entity.random` draws
/// whatever eids boot handed out, so a goal-gated outcome is no longer a
/// per-boot lottery. Call it at a point where the test owns the spawn
/// sequence (the testkit platform preamble does, after it has settled the
/// boot entity population); [`reset_entity_stream_counter`] restarts at 0
/// again.
///
/// Production never calls this: with no pin the derivation is exactly
/// `GameRng::stream(rng_base, eid)`, as before. The counter is thread-local
/// because one thread owns each `Server` (its tick thread), so parallel
/// tests do not share it.
pub fn pin_entity_streams() {
    ENTITY_STREAM_KEY.with(|k| k.set(Some(0)));
}

/// Restart the [`pin_entity_streams`] counter at 0 — the per-entity analogue
/// of `Server::reset_game_rng`: a measured window then hands the same stream
/// indices to the same spawns however many entities the async chunk reads
/// and the natural-spawn pass created during setup. A no-op when no pin is
/// armed, so a production server that calls `reset_game_rng`-shaped test
/// helpers keeps today's eid derivation.
pub fn reset_entity_stream_counter() {
    ENTITY_STREAM_KEY.with(|k| {
        if k.get().is_some() {
            k.set(Some(0));
        }
    });
}

/// Undo [`pin_entity_streams`]: go back to keying the per-entity stream by
/// the entity id (the production derivation).
pub fn unpin_entity_streams() {
    ENTITY_STREAM_KEY.with(|k| k.set(None));
}

/// Draw from a live entity's own `Entity.random` stream while also needing
/// `&mut Server` (interleaved world reads): the stream is parked for the
/// duration of `f` and always restored, so no draw position is ever lost.
pub fn with_entity_random<R>(
    server: &mut beichen_state::ServerState,
    eid: i32,
    f: impl FnOnce(&mut beichen_state::ServerState, &mut mc_random::GameRng) -> R,
) -> R {
    let parked = mc_random::GameRng::from_seed(0);
    let mut rng = match server.entity_random(eid) {
        Some(r) => std::mem::replace(r, parked),
        None => parked,
    };
    let out = f(server, &mut rng);
    if let Some(r) = server.entity_random(eid) {
        *r = rng;
    }
    out
}

/// Spawn an entity whose vanilla constructor draws from `this.random`
/// before `addFreshEntity` (`ItemEntity`,
/// `AbstractArrow`, `Projectile`,
/// `FireworkRocketEntity`): `build` runs those rolls on the
/// entity's own [`entity_random_stream`] and returns the payload, motion
/// and rotations they produce. The spawned entity then CONTINUES that
/// stream (vanilla's ctor advances `this.random`), so its later tick draws
/// are never a replay of the ctor rolls.
pub fn spawn_entity_built(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    owner: Option<i32>,
    pos: Vec3,
    build: impl FnOnce(&mut mc_random::GameRng) -> (EntData, Vec3, f32, f32),
) -> i32 {
    let eid = server.alloc_eid();
    let mut random = entity_random_stream(server.rng_base(), eid);
    let (data, vel, y_rot, x_rot) = build(&mut random);
    spawn_entity_reserved(server, level, eid, data, pos, vel, y_rot, x_rot, owner);
    if let Some(e) = server.entity_of_mut(eid) {
        e.random = random;
    }
    notify_projectile_launch(server, eid, owner);
    eid
}

/// Store/tracker insert half of [`spawn_entity`] — takes the level's store
/// and the tracker directly so `LevelCtx` (which owns disjoint borrows and
/// no `&mut Server`) can spawn block-originated drops too. `rng_base` seeds
/// the entity's own [`entity_random_stream`].
pub fn spawn_entity_parts(
    store: &mut beichen_player::entity::store::EntityStore,
    tracker: &mut EntityTracker,
    eid: i32,
    level: LevelId,
    data: EntData,
    pos: Vec3,
    vel: Vec3,
    y_rot: f32,
    x_rot: f32,
    owner: Option<i32>,
    range: f64,
    rng_base: u64,
) {
    let kind = data.kind();
    let type_name = kind.type_name();
    let type_id = mc_data::registry::protocol_id("minecraft:entity_type", type_name).unwrap_or(0);
    // NOTE: per-tick `Kinematics` is rebuilt from the store entry inside
    // `tick_entity` (store is the source of truth — gravity overrides for
    // thrown potion 0.05 / xp bottle 0.07 live in the tick path).
    let mut ent = NonPlayerEntity {
        item_last_move: None,
        eid,
        uuid: uuid::Uuid::new_v4(),
        kind,
        data,
        random: entity_random_stream(rng_base, eid),
        pos,
        vel,
        level,
        y_rot,
        x_rot,
        on_ground: false,
        owner,
        owner_uuid: None,
        left_owner: false,
        last_deflected_by: None,
        acceleration_power: beichen_player::entity::store::INITIAL_ACCELERATION_POWER,
        passengers: Vec::new(),
        passenger_save_order: Vec::new(),
        vehicle: None,
        meta_dirty: Vec::new(),
        meta_rev: 0,
        removed: false,
        spawn_data: 0,
        tick_count: 0,
        remaining_fire_ticks: 0,
        fire_bit_sent: false,
        ticks_frozen: 0,
        is_in_powder_snow: false,
        stuck_speed_multiplier: Vec3::default(),
        first_tick: true,
        last_known_speed: Vec3::default(),
        last_known_position: None,
        recent_kinetic_enemies: Default::default(),
        fall_distance: 0.0,
        step: beichen_world::game_event::StepTracker::default(),
        experience_consumed: false,
        custom_name: None,
        custom_name_visible: false,
        silent: false,
        no_gravity: false,
        glowing: false,
        collidable: true,
        permanently_invulnerable: false,
        invulnerable_time: 0,
        portal_cooldown: 0,
        portal_process: None,
        tags: Vec::new(),
        check_interval: 0,
    };
    ent.spawn_data = kind.spawn_data_default(owner);
    // Firework spawn data carries the firework item id? No — vanilla
    // `getAddEntityPacket` data for fireworks is the shooter id + 1
    // (`spawn_data_default` above); falling blocks carry the block state id.
    if let EntData::FallingBlock { state, .. } = &ent.data {
        ent.spawn_data = *state as i32;
    }
    // `FishingHook.getAddEntityPacket` (`FishingHook`):
    // `owner == null ? this.getId() : owner.getId()` — the self-id fallback
    // needs the eid, which only this function knows.
    if matches!(kind, EntityKind::FishingBobber) {
        ent.spawn_data = owner.unwrap_or(eid);
    }
    // `ItemFrame`/`Painting.getAddEntityPacket(this, direction.get3DDataValue(),
    // this.getPos())` (`ItemFrame`, `Painting`):
    // the packet's data field is the facing, and the position is the
    // *attach cell* corner.
    if let EntData::ItemFrame { .. } | EntData::Painting { .. } = &ent.data {
        ent.spawn_data = match &ent.data {
            EntData::ItemFrame { facing, .. } | EntData::Painting { facing, .. } => *facing as i32,
            _ => 0,
        };
    }
    // An `ArmorStand`'s `NoGravity` knob is also the base `Entity` flag —
    // keep the store field in sync (`full_meta`'s index 5 and the NBT
    // writer read it for every other kind; the stand's tick hold reads
    // either).
    if let EntData::ArmorStand {
        no_gravity: true, ..
    } = &ent.data
    {
        ent.no_gravity = true;
    }
    // `SynchedEntityData.isDirty()` is raised by the constructor's and
    // `finalizeSpawn`'s `set` calls (e.g. `LivingEntity`'s health,
    // `ItemEntity`): the first `sendChanges` after spawn re-sends those
    // slots as `set_entity_data` (`ServerEntity`,
    // `sendDirtyEntityData` → `packDirty`), right after the pairing bundle.
    ent.meta_dirty = ent.spawn_dirty_meta();
    // `ServerEntity` constructor inputs (ServerEntity): the wire
    // position is the feet, the head rotation is the entity's `yHeadRot`
    // (a mob's AI head yaw; 0 for entities without a separate head rotation),
    // and `trackDelta` comes from the type (`EntityType.trackDeltas`).
    let y_head = beichen_player::entity::head_yaw_of(&ent.data);
    let (feet, on_ground, vel, y_rot_now, x_rot_now) =
        (ent.feet_pos(), ent.on_ground, ent.vel, ent.y_rot, ent.x_rot);
    // `LivingEntity` → `SteppedInterpolationHandler.create` (`LivingEntity`, server side:
    // `SteppedInterpolationTracker`); every other entity keeps the `NO_OP` tracker.
    let living = ent.data.is_living();
    store.insert(ent);
    let mut te = TrackedEntity::new(eid, type_id, type_name, pos, level);
    te.range = range;
    if living {
        te.enable_stepped();
    }
    te.init_from_entity(
        feet,
        y_rot_now,
        x_rot_now,
        y_head,
        on_ground,
        vel,
        tracks_deltas(type_name),
    );
    tracker.tracked.insert(eid, te);
    tracker.mark_dirty(eid);
    tracker.mark_riders_dirty(eid);
}

/// `Mob.convertTo` (`Mob`) removes
/// the old client entity and pairs the converted type. This port retains the
/// server eid, but recreates ALL tracker state, never just its type field.
/// Normal pairing supplies metadata, attributes, equipment, riders and leash
/// (`ServerEntity`).
pub fn retrack_type(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let name = e.kind.type_name();
    let type_id = mc_data::registry::protocol_id("minecraft:entity_type", name).expect("entity type");
    let mut tracked = TrackedEntity::new(eid, type_id, name, e.feet_pos(), e.level);
    tracked.range = tracking_range_for_knobs(server.entity_knobs(eid), name);
    if e.data.is_living() {
        tracked.enable_stepped();
    }
    tracked.init_from_entity(
        e.feet_pos(),
        e.y_rot,
        e.x_rot,
        beichen_player::entity::head_yaw_of(&e.data),
        e.on_ground,
        e.vel,
        tracks_deltas(name),
    );
    let old = server.players_mut().tracker.tracked.insert(eid, tracked);
    if let Some(old) = old
        && !old.seen_by.is_empty()
    {
        let mut body = Vec::with_capacity(8);
        wp::RemoveEntities { entity_ids: vec![eid] }.encode(&mut body);
        let body = Bytes::from(body);
        for cid in old.seen_by {
            if let Some(p) = server.players().players.get(&cid) {
                p.conn.send_shared(wp::RemoveEntities::ID, body.clone());
            }
        }
    }
    server.players_mut().tracker.mark_dirty(eid);
    // `Mob.convertTo` builds a NEW entity (`Mob`): its
    // `SynchedEntityData` starts over, so the dirty set is the fresh entity's
    // again (`ServerEntity` captures the pairing snapshot,
    //  flushes the dirty set). Keeping the old queue would flush
    // slots of the pre-conversion type (the zombie's drowned-conversion byte
    // has no meaning on a drowned's layout).
    if let Some(e) = server.entity_of_mut(eid) {
        e.meta_dirty = e.spawn_dirty_meta();
        e.meta_rev += 1;
    }
    // Re-pair immediately: subsequent conversion callbacks can broadcast
    // metadata/effects, and must never address the old client-side type.
    server.reeval_entity_viewers(eid, server.play_threshold());
}

/// `EntityType.trackDeltas()` (26.3 `EntityType`): the builder's
/// `dontTrackDeltas()` flag, read from the generated entity data. These types
/// never send `set_entity_motion` from `sendChanges`. Names the data does not
/// know keep the default (`true`).
pub(super) fn tracks_deltas(type_name: &str) -> bool {
    beichen_player::entity::track_deltas_for(type_name)
}



/// `EntityType.loadEntityRecursive` for a vehicle with a `Passengers` list: add `loaded` under the next
/// id of `eids`, then each rider (`riders`, recursively) under its own id, mounted on the entity above
/// it (`Entity.startRiding`'s link: the rider's `vehicle` and the vehicle's `passengers`). The
/// riders are placed by the tick's rider pass (`passengers::tick_riders`). Team keys of the tree
/// are pushed to `team_joins` in tree order. Returns the top entity's id, or `None` when
/// `addEntityUuid` refuses the root (`PersistentEntitySectionManager`).
///
/// A refused ROOT is discarded with its whole tree, as `loadEntitiesRecursive` drops the
/// `addEntity` failure (`EntityStorage.loadEntities`). A refused PASSENGER stays attached in
/// vanilla (`EntityType.loadEntityRecursive` attaches it before the level insert, and
/// `ServerLevelAccessor.addFreshEntityWithPassengers` adds each node separately), so
/// its original compound is retained in the vehicle's `passenger_save_order` and written back by
/// `entity_tree_to_nbt` (`Entity`) instead of entering the live store.
///
/// `is_player_uuid` answers for the level's online players: `ServerLevel.addPlayer` registers them in the
/// level's `knownUuids` (`entityManager.addNewEntity`), so `addEntityUuid` refuses their UUID like any live one
/// (see [`online_player_uuid_in_level`]).
pub fn add_loaded_tree_with_goals(
    store: &mut beichen_player::entity::store::EntityStore,
    tracker: &mut EntityTracker,
    eids: &mut (impl Iterator<Item = i32> + ?Sized),
    level: LevelId,
    loaded: beichen_player::entity::nbt::LoadedEntity,
    team: Option<String>,
    riders: Vec<beichen_player::entity::nbt::RiderLoad>,
    knobs: &beichen_paper::Knobs,
    rng_base: u64,
    team_joins: &mut Vec<(String, String)>,
    is_player_uuid: &dyn Fn(uuid::Uuid) -> bool,
    register_mob_goals: fn(&mut beichen_player::entity::living::MobData, bool),
) -> Option<i32> {
    if store.uuid_loaded(loaded.uuid) || is_player_uuid(loaded.uuid) {
        tracing::warn!(
            "dropping duplicate UUID {} (PersistentEntitySectionManager.addEntityUuid)",
            loaded.uuid
        );
        return None;
    }
    let eid = eids.next().expect("one id per entity of the tree");
    let entry = loaded.uuid.to_string();
    // The preflight above makes a refusal here unreachable; it still never builds tracker state for one.
    add_loaded_entity_with_goals(store, tracker, eid, level, loaded, knobs, rng_base, register_mob_goals)?;
    if let Some(team) = team {
        team_joins.push((entry, team));
    }
    for rider in riders {
        let beichen_player::entity::nbt::RiderLoad {
            entity,
            team,
            riders,
            raw,
        } = rider;
        let rider_uuid = entity.uuid;
        match add_loaded_tree_with_goals(
            store,
            tracker,
            eids,
            level,
            entity,
            team,
            riders,
            knobs,
            rng_base,
            team_joins,
            is_player_uuid,
            register_mob_goals,
        ) {
            Some(rider_eid) => {
                if let Some(r) = store.get_mut(rider_eid) {
                    r.vehicle = Some(eid);
                }
                if let Some(v) = store.get_mut(eid) {
                    v.passengers.push(rider_eid);
                    v.passenger_save_order
                        .push(beichen_player::entity::store::PassengerSave::Live(rider_eid));
                }
            }
            None => {
                tracing::warn!(
                    "dropping duplicate UUID {rider_uuid} of a Passenger; retaining its raw NBT (PersistentEntitySectionManager.addEntityUuid)"
                );
                if let Some(v) = store.get_mut(eid) {
                    v.passenger_save_order
                        .push(beichen_player::entity::store::PassengerSave::Raw(raw));
                }
            }
        }
    }
    Some(eid)
}

/// `ServerLevel.tryAddFreshEntityWithPassengers`'s preflight
/// (`ServerLevel`): any UUID in the whole tree already loaded in
/// the store, or held by an online player of the level, refuses the command
/// before a single entity is inserted.
pub fn loaded_tree_has_live_uuid(
    store: &beichen_player::entity::store::EntityStore,
    is_player_uuid: &dyn Fn(uuid::Uuid) -> bool,
    loaded: &beichen_player::entity::nbt::LoadedEntity,
    riders: &[beichen_player::entity::nbt::RiderLoad],
) -> bool {
    store.uuid_loaded(loaded.uuid)
        || is_player_uuid(loaded.uuid)
        || riders
            .iter()
            .any(|rider| loaded_tree_has_live_uuid(store, is_player_uuid, &rider.entity, &rider.riders))
}

/// Whether `uuid` belongs to a player online in `level`: the part of the level's `knownUuids`
/// (`PersistentEntitySectionManager`) that the non-player `EntityStore` does not hold,
/// since `ServerLevel.addPlayer` adds players through `entityManager.addNewEntity`. `knownUuids`
/// is per level, so a player in another level does not count. One hash lookup via
/// `Server::player_uuid_index`.
pub fn online_player_uuid_in_level(
    index: &rustc_hash::FxHashMap<uuid::Uuid, i32>,
    players: &rustc_hash::FxHashMap<i32, beichen_player::Player>,
    level: LevelId,
    uuid: uuid::Uuid,
) -> bool {
    index.get(&uuid).and_then(|eid| players.get(eid)).is_some_and(|p| p.level == level)
}

/// `ServerLevel.addEntity` for an entity deserialized from the world's
/// `entities/` region files (`PersistentEntitySectionManager.addEntity`
/// with `loaded = true`): the store entry keeps the stored UUID and the
/// saved `Entity` state, so the tracker always pairs the restored entity.
/// Returns the eid it was inserted under, or `None` when the store refuses the UUID (it already holds one:
/// `PersistentEntitySectionManager.addEntityUuid`). A refusal leaves no tracker entry behind: the
/// callers treat it as a failed add (`BaseSpawner`, `tryAddFreshEntityWithPassengers` false).
///
/// `EntityType.create` runs the type constructor (`registerGoals`) before the
/// stored state is loaded onto the fresh instance; the NBT loader builds the
/// mob body directly, so the goal set is registered here (`Mob` constructor →
/// `registerGoals`, e.g. `AbstractCow.registerGoals` `AbstractCow`)
/// — without it every stored animal is goal-less and never moves (`S1`:
/// 'braindead' arena sheep/cows).
pub fn add_loaded_entity_with_goals(
    store: &mut beichen_player::entity::store::EntityStore,
    tracker: &mut EntityTracker,
    eid: i32,
    level: LevelId,
    loaded: beichen_player::entity::nbt::LoadedEntity,
    knobs: &beichen_paper::Knobs,
    rng_base: u64,
    register_mob_goals: fn(&mut beichen_player::entity::living::MobData, bool),
) -> Option<i32> {
    let beichen_player::entity::nbt::LoadedEntity {
        uuid,
        data,
        pos,
        vel,
        y_rot,
        x_rot,
        on_ground,
        fire,
        ticks_frozen,
        fall_distance,
        custom_name,
        custom_name_visible,
        silent,
        no_gravity,
        glowing,
        owner_uuid,
        permanently_invulnerable,
        invulnerable_time,
        portal_cooldown,
        tags,
        first_tick,
        acceleration_power,
    } = loaded;
    let mut data = data;
    // `EntityType.create` → the type constructor runs `registerGoals` on a
    // fresh instance; the NBT loader skips the constructor, so restore the
    // goal set here (see the doc comment above). `hard` mirrors
    // `Config.difficulty`, which the boot path fills from `knobs.server`.
    if let EntData::Mob(mob) = &mut data {
        register_mob_goals(
            mob,
            matches!(knobs.server.difficulty, beichen_paper::Difficulty::Hard),
        );
    }
    let kind = data.kind();
    let type_name = kind.type_name();
    let type_id = mc_data::registry::protocol_id("minecraft:entity_type", type_name).unwrap_or(0);
    let range = tracking_range_for_knobs(knobs, type_name);
    let mut ent = NonPlayerEntity {
        item_last_move: None,
        eid,
        uuid,
        kind,
        data,
        random: entity_random_stream(rng_base, eid),
        pos,
        vel,
        level,
        y_rot,
        x_rot,
        on_ground,
        owner: None,
        owner_uuid: owner_uuid.map(Box::new),
        left_owner: false,
        last_deflected_by: None,
        acceleration_power,
        passengers: Vec::new(),
        passenger_save_order: Vec::new(),
        vehicle: None,
        meta_dirty: Vec::new(),
        meta_rev: 0,
        removed: false,
        spawn_data: 0,
        tick_count: 0,
        // `remainingFireTicks` / `firstTick` from the stored state
        // (`Entity.load`: `firstTick` stays true only for world-gen
        // entities; loaded ones keep ticking normally).
        remaining_fire_ticks: fire,
        // The spawn packet's base byte already carries the bit when burning (`full_meta` index 0).
        fire_bit_sent: fire > 0,
        ticks_frozen,
        is_in_powder_snow: false,
        stuck_speed_multiplier: Vec3::default(),
        first_tick,
        last_known_speed: Vec3::default(),
        last_known_position: None,
        recent_kinetic_enemies: Default::default(),
        fall_distance,
        step: beichen_world::game_event::StepTracker::default(),
        experience_consumed: false,
        custom_name: custom_name.map(Box::new),
        custom_name_visible,
        silent,
        no_gravity,
        glowing,
        collidable: true,
        permanently_invulnerable,
        invulnerable_time,
        portal_cooldown,
        portal_process: None,
        tags,
        check_interval: 0,
    };
    ent.spawn_data = kind.spawn_data_default(ent.owner);
    if let EntData::FallingBlock { state, .. } = &ent.data {
        ent.spawn_data = *state as i32;
    }
    if let EntData::ItemFrame { facing, .. } | EntData::Painting { facing, .. } = &ent.data {
        ent.spawn_data = *facing as i32;
    }
    // `Entity.load` runs the same synched setters a constructor does —
    // `setAirSupply`/`setCustomName`/`setSilent`/`setNoGravity`
    // (`Entity`), then `LivingEntity.readAdditionalSaveData`'s
    // `setHealth` (`LivingEntity`), `Mob`'s `setLeftHanded`/`setNoAi`
    // (`Mob`) and each type's own loader — so a restored entity
    // enters its tracker with those slots dirty, exactly like a fresh spawn
    // (`ServerEntity` re-sends them on the first `sendChanges`
    // after the pairing bundle). `/summon … {nbt}` and chunk-region loads both
    // come through here.
    ent.meta_dirty = ent.spawn_dirty_meta();
    let living = ent.data.is_living();
    // `ServerEntity` constructor state (ServerEntity): the base, the last-sent rotations and
    // `wasOnGround` start from the entity as it is when it is added.
    let (feet, on_ground, vel, y_rot_now, x_rot_now) =
        (ent.feet_pos(), ent.on_ground, ent.vel, ent.y_rot, ent.x_rot);
    let y_head = beichen_player::entity::head_yaw_of(&ent.data);
    store.try_insert(ent).ok()?;
    let mut te = TrackedEntity::new(eid, type_id, type_name, pos, level);
    te.range = range;
    te.init_from_entity(
        feet,
        y_rot_now,
        x_rot_now,
        y_head,
        on_ground,
        vel,
        tracks_deltas(type_name),
    );
    if living {
        te.enable_stepped();
    }
    tracker.tracked.insert(eid, te);
    tracker.mark_dirty(eid);
    tracker.mark_riders_dirty(eid);
    Some(eid)
}

/// `Block.popResource` on a `LevelCtx` — the `LevelAccess::spawn_item_entity_at` body.
/// `pos` is the block CENTRE `(x+0.5, y+0.5, z+0.5)`; the scatter ([`pop_resource_scatter`],
/// `Level.random`) is applied to it, and the item is spawned at that point as vanilla's
/// `ItemEntity(level, x, y, z, stack)` is. Returns the new eid.
pub fn spawn_item_entity_ctx(
    ctx: &mut crate::level_ctx::LevelCtx<'_>,
    pos: Vec3,
    stack: ItemStack,
) -> Option<i32> {
    // `popResource` draws the scatter before it checks the stack.
    let scatter = pop_resource_scatter(&mut ctx.world_ticks_mut().random);
    if stack.count <= 0 || !ctx.sim().gamerule_bool(beichen_world::gamerules::rules::BLOCK_DROPS) {
        return None;
    }
    let center = Vec3::new(pos.x + scatter.x, pos.y + scatter.y, pos.z + scatter.z);
    spawn_popped_item_ctx(ctx, center, stack)
}

/// `Entity.spawnAtLocation(level, stack)` (`Entity`): `new ItemEntity(level, getX(),
/// getY(), getZ(), stack)` at the FEET position, no scatter, pickup delay 10. The popped
/// throw still comes from the item's own random.
pub fn spawn_item_at_location_ctx(
    ctx: &mut crate::level_ctx::LevelCtx<'_>,
    feet: Vec3,
    stack: ItemStack,
) -> Option<i32> {
    if stack.count <= 0 {
        return None;
    }
    let half_y = mc_physics::Kinematics::default_half_extents("minecraft:item").y;
    spawn_popped_item_ctx(
        ctx,
        Vec3::new(feet.x, feet.y + half_y, feet.z),
        stack,
    )
}

/// The `ItemEntity` store insert shared by the `LevelCtx` spawns: `center` is the physics centre. The constructor's
/// velocity pair is drawn on the item's stream; `thrown` replaces it (`setDeltaMovement` after the 5-arg constructor,
/// `Containers`). When an `EventKind::ItemSpawn` listener is registered, defers to `effects.spawns` so the hook can
/// run with full `&mut ServerState` host access (including overflow drops).
pub(super) fn spawn_item_ctx(
    ctx: &mut crate::level_ctx::LevelCtx<'_>,
    center: Vec3,
    stack: ItemStack,
    pickup_delay: i32,
    thrown: Option<Vec3>,
) -> Option<i32> {
    if ctx
        .game
        .as_deref()
        .is_some_and(|g| g.listens().has(beichen_state::hooks::EventKind::ItemSpawn))
    {
        if stack.count > 0 {
            let level = ctx.level.id;
            ctx.effects
                .spawns
                .push(beichen_state::effects::SpawnEntityEffect {
                    level,
                    kind: beichen_state::effects::SpawnEntityKind::ItemSpawned {
                        center,
                        stack,
                        pickup_delay,
                        thrown,
                    },
                });
        }
        return None;
    }
    let (lvl, sim, next_eid, tracker) = ctx.spawn_ctx_parts();
    let eid = *next_eid;
    *next_eid += 1;
    let level = lvl.id;
    let rng_base = lvl.world_ticks.game_seed();
    // The item's own stream: bob, yaw, constructor velocity (`popped_item_rolls`).
    let mut random = entity_random_stream(rng_base, eid);
    let (item_yaw, ctor_vel) = popped_item_rolls(&mut random);
    let vel = thrown.unwrap_or(ctor_vel);
    spawn_entity_parts(
        &mut lvl.entities,
        tracker,
        eid,
        level,
        EntData::Item {
            stack,
            pickup_delay,
            age: 0,
            thrower: None,
            target: None,
            health: beichen_player::entity::store::ITEM_DEFAULT_HEALTH,
        },
        center,
        vel,
        item_yaw,
        0.0,
        None,
        tracking_range_for_knobs(sim.knobs, "minecraft:item"),
        rng_base,
    );
    if let Some(e) = lvl.entities.get_mut(eid) {
        e.random = random;
    }
    Some(eid)
}

/// [`spawn_item_ctx`] for `Block.popResource` and `ItemEntity.setDefaultPickUpDelay` (pickup delay 10).
pub(super) fn spawn_popped_item_ctx(
    ctx: &mut crate::level_ctx::LevelCtx<'_>,
    center: Vec3,
    stack: ItemStack,
) -> Option<i32> {
    spawn_item_ctx(ctx, center, stack, 10, None)
}

/// `Containers.dropItemStack(level, x, y, z, stack)` (`Containers`) at the raw block coordinates: the spot is a
/// random point in the block's floor cell, and each part of `split(nextInt(21) + 10)` is thrown with a triangle velocity
/// from the level random. No scatter and no pickup delay (a bare `ItemEntity` constructor).
pub fn drop_item_stack_ctx(
    ctx: &mut crate::level_ctx::LevelCtx<'_>,
    x: i32,
    y: i32,
    z: i32,
    mut stack: ItemStack,
) {
    // `centerRange = 1.0 - size` and `halfSize = size / 2` with the item width 0.25 (`Containers`).
    let xo = f64::from(x) + ctx.world_ticks_mut().random.next_double() * 0.75 + 0.125;
    let yo = f64::from(y) + ctx.world_ticks_mut().random.next_double() * 0.75;
    let zo = f64::from(z) + ctx.world_ticks_mut().random.next_double() * 0.75 + 0.125;
    let half_y = mc_physics::Kinematics::default_half_extents("minecraft:item").y;
    while stack.count > 0 {
        let amount = ctx.world_ticks_mut().random.next_int_bound(21) + 10;
        let part_count = amount.min(stack.count);
        stack.count -= part_count;
        let part = ItemStack { count: part_count, ..stack.clone() };
        // `triangle(mean, spread) = mean + spread * (nextDouble() - nextDouble())` (`RandomSource`).
        let mut triangle = |mean: f64| {
            let random = &mut ctx.world_ticks_mut().random;
            let a = random.next_double();
            let b = random.next_double();
            mean + 0.11485000171139836 * (a - b)
        };
        let vx = triangle(0.0);
        let vy = triangle(0.2);
        let vz = triangle(0.0);
        spawn_item_ctx(
            ctx,
            Vec3::new(xo, yo + half_y, zo),
            part,
            0,
            Some(Vec3::new(vx, vy, vz)),
        );
    }
}

/// `TrackedEntity` lookup by eid for non-player entities.
pub fn tracker_for(server: &beichen_state::ServerState, eid: i32) -> Option<&TrackedEntity> {
    server.players().tracker.tracked.get(&eid)
}

/// `Entity.setPose` (`Entity`) — sets the synced `DATA_POSE`
/// (`Entity`, index 6: `Entity` owns 0-7 in define order). Players
/// keep the pose on `Player.pose` (flushed by `Server::player_tick` through
/// `meta_dirty`); non-players queue the metadata diff for `sendChanges`.
/// Returns `false` when the eid is neither.
pub fn set_pose(server: &mut beichen_state::ServerState, eid: i32, pose_id: i32) -> bool {
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.pose = pose_id;
        p.meta_dirty = true;
        return true;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(EntityDataItem::new(6, EntityDataValue::Pose(pose_id)));
        return true;
    }
    false
}

/// `Entity.setRemoved` (`Entity`):
/// retain the reason until the end-of-tick store removal consumes the entry.
pub fn mark_removed(server: &mut beichen_state::ServerState, eid: i32, cause: beichen_player::entity::store::RemovalCause) {
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
        let level = e.level;
        server.level_mut(level).entities.set_removal_cause(eid, cause);
    }
}

/// Set the lifecycle cause, then use the ordinary removal path.
pub fn remove_entity_with_cause(
    server: &mut beichen_state::ServerState,
    eid: i32,
    cause: beichen_player::entity::store::RemovalCause,
) {
    let level = server.entity_level(eid);
    server.level_mut(level).entities.set_removal_cause(eid, cause);
    let should_destroy = !matches!(
        cause,
        beichen_player::entity::store::RemovalCause::Unload
            | beichen_player::entity::store::RemovalCause::DimensionChange
    );
    remove_entity_inner(server, eid, should_destroy);
    server.ac_on_entity_removed( eid);
}

/// Deliver store notifications outside host calls, avoiding guest re-entry.
pub fn drain_removal_events(server: &mut beichen_state::ServerState) {
    if !server.listens(beichen_state::hooks::EventKind::EntityRemove) || !server.has_game() {
        return;
    }
    for i in 0..server.worlds().levels.len() {
        while let Some((eid, cause)) = server.worlds_mut().levels[i].entities.pop_removal() {
            let mut game = server.take_game_slot();
            if let Some(game) = game.as_mut() {
                game.on_entity_remove(server.as_host_ops_mut(), eid, cause);
            }
            let _ = server.swap_game_slot(game);
        }
    }
}

/// `Entity.discard` — remove the entity, un-pairing every viewer with a
/// `remove_entities` packet (vanilla `ServerEntity.removePairing` sends it
/// to `seenBy`; we encode once and fan out).
pub fn remove_entity(server: &mut beichen_state::ServerState, eid: i32) {
    remove_entity_inner(server, eid, true);
}

pub(super) fn remove_entity_inner(server: &mut beichen_state::ServerState, eid: i32, should_destroy: bool) {
    // `AbstractBoat.remove` (`AbstractBoat`): a destroyed
    // leashed boat drops its leash only when `reason.shouldDestroy()` (never on
    // `Unload` or `DimensionChange`).
    // `FishingHook.remove`/`onClientRemoval` (`FishingHook`) →
    // `updateOwnerInfo(null)`: clear `Player.fishing` for the bobber's owner.
    if let Some(owner) = server.entity_of(eid).and_then(|e| e.owner) {
        if matches!(
            server.entity_of(eid).map(|e| &e.data),
            Some(EntData::FishingBobber { .. })
        ) {
            beichen_combat::fishing::on_removed(server, eid, Some(owner));
        }
    }
    let had_leash = should_destroy
        && server
            .entity_of(eid)
            .map(|e| {
                matches!(&e.data, EntData::Boat(_)) && crate::leash::leash_of(e).is_some()
            })
            .unwrap_or(false);
    if had_leash {
        crate::leash::drop_leash(server, eid, true);
    }
    // `Entity.setRemoved` (`Entity`): the removal reason is set first (`Entity`), then
    // `getPassengers().forEach(Entity::stopRiding)` runs for every removal reason, before the entity leaves its level.
    // Each rider takes `dismount_from` (dismount spot, the dismount game event, `SetPassengers` to the trackers and the
    // rider) while this entity is still tracked, since the broadcast reads the vehicle's trackers. A rider of a removed
    // vehicle takes the removed branch of `LivingEntity.dismountVehicle` (`dismount::location_for`).
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
    crate::passengers::eject_passengers(server, eid);
    let Some(tr) = server.players_mut().tracker.tracked.remove(&eid) else {
        return;
    };
    // `Entity.remove` → `setRemoved` (`Entity`): take the entity off its own vehicle before the
    // store entry disappears (a dangling eid would leak the seat forever — eids are never reused, but the vehicle's
    // list would stay "full").
    let vehicle = server
        .level(tr.level)
        .entities
        .get(eid)
        .and_then(|e| e.vehicle);
    server.level_mut(tr.level).entities.remove(eid);
    if let Some(vehicle) = vehicle {
        let still_there = if let Some(v) = server.entity_of_mut(vehicle) {
            v.passengers.retain(|&x| x != eid);
            true
        } else if let Some(vp) = server.players_mut().players.get_mut(&vehicle) {
            vp.passengers.retain(|&x| x != eid);
            true
        } else {
            false
        };
        server.players_mut().tracker.mark_riders_dirty(vehicle);
        if still_there {
            // The passenger left the vehicle alive: re-broadcast its list.
            crate::passengers::broadcast_set_passengers(server, vehicle, Some(eid));
        }
    }
    server.players_mut().tracker.dirty.remove(&eid);
    if tr.seen_by.is_empty() {
        return;
    }
    let mut body = Vec::with_capacity(8);
    wp::RemoveEntities {
        entity_ids: vec![eid],
    }
    .encode(&mut body);
    let bytes = Bytes::from(body);
    for cid in tr.seen_by {
        if let Some(p) = server.players().players.get(&cid) {
            p.conn.send_shared(wp::RemoveEntities::ID, bytes.clone());
        }
    }
}

/// Send a packet to every tracker of `eid` (and the entity itself when it's
/// a player — callers pass `include_self=false` for non-player entities).
pub fn send_entity_packet_to_trackers(
    server: &beichen_state::ServerState,
    eid: i32,
    packet_id: i32,
    body: Bytes,
    include_self: bool,
) {
    // `sendToTrackingPlayersAndSelf` (`ChunkMap.TrackedEntity`) always reaches
    // the entity's OWN connection when it is a player — players are not in
    // `tracker.tracked` (their traffic rides `player_tick` and the viewer list),
    // so an early return here silently dropped the self half. That is why a
    // player hurt by a direction-less source (splash potion's magic damage) got
    // no `set_entity_motion` at all.
    let mut fanout = beichen_net::PacketFanout::new(packet_id, body);
    if let Some(tr) = server.players().tracker.tracked.get(&eid) {
        for &cid in &tr.seen_by {
            if let Some(p) = server.players().players.get(&cid) {
                fanout.send(&p.conn);
            }
        }
    }
    if include_self && let Some(p) = server.players().players.get(&eid) {
        fanout.send(&p.conn);
    }
}

/// `LivingEntity.take` (`LivingEntity`) sends
/// `TakeItemEntity` to every tracker of the taken entity. Vanilla only sends this for an
/// item, arrow or experience orb; the port passes the collector's id too, so a tracker that
/// cannot see the collector must be skipped: a vanilla client resolves an unknown collector
/// id to its own player (`ClientPacketListener.handleTakeItemEntity`), which makes the orb or
/// item appear to fly into that viewer. Plugin hiding (`Player#hideEntity`) is the per-viewer
/// source of truth, matching the pairing `can_track` already enforces for entity traffic.
pub fn send_take_item_entity_to_trackers(
    server: &beichen_state::ServerState,
    item_eid: i32,
    player_eid: i32,
    amount: i32,
) {
    let mut body = Vec::with_capacity(16);
    wp::TakeItemEntity {
        item_id: item_eid,
        player_id: player_eid,
        amount,
    }
    .encode(&mut body);
    let body = Bytes::from(body);
    if let Some(tr) = server.players().tracker.tracked.get(&item_eid) {
        for &cid in &tr.seen_by {
            if let Some(p) = server.players().players.get(&cid)
                && !p.hides_entity(player_eid)
            {
                p.conn.send_shared(wp::TakeItemEntity::ID, body.clone());
            }
        }
    }
}

/// `broadcastEntityEvent` — `entity_event` to trackers (vanilla
/// `ServerEntity.broadcast` — goes to seenBy *and* the entity itself when
/// it's a player, e.g. hurt animation `2`).
/// `ServerLevel.sendParticles(ParticleOptions, x, y, z, count, xDist, yDist,
/// zDist, speed, overrideLimiter)` (`ServerLevel`,
/// 26.3): one `ClientboundLevelParticlesPacket`, encoded once, to every player in
/// `level` whose block centre is closer than 32 blocks — 512 when
/// `override_limiter` is set (`ServerLevel`). `actor` is the
/// entity the burst belongs to (the sweep's attacker); a viewer that hid it is
/// skipped, as for its entity and sound packets. Returns how many players
/// received it.
///
/// Shared by `/particle` (`ParticleCommand.sendParticles`,
/// `ParticleCommand`) and the plugin API's `spawn-particle`, so
/// the two cannot drift.
#[allow(clippy::too_many_arguments)]
pub fn send_particles_at(
    server: &beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    particle: mc_protocol::metadata::ParticleOptions,
    count: i32,
    offset: Vec3,
    speed: f32,
    override_limiter: bool,
    actor: Option<i32>,
) -> usize {
    send_particles_within(
        server,
        level,
        pos,
        particle,
        count,
        offset,
        speed,
        override_limiter,
        if override_limiter { 512.0 } else { 32.0 },
        actor,
    )
}

/// `ParticleBuilder.receivers(radius)` (Paper): [`send_particles_at`] with the recipient radius
/// named by the caller instead of the 32/512 of the packet flag. The packet's `overrideLimiter`
/// is still `override_limiter`.
#[allow(clippy::too_many_arguments)]
pub fn send_particles_within(
    server: &beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    particle: mc_protocol::metadata::ParticleOptions,
    count: i32,
    offset: Vec3,
    speed: f32,
    override_limiter: bool,
    radius: f64,
    actor: Option<i32>,
) -> usize {
    let particle_id = particle.particle_type;
    let mut replay_seen = 0u64;
    let range = radius;
    let mut body = Vec::with_capacity(64);
    wp::LevelParticles {
        override_limiter,
        ..wp::LevelParticles::uniform(
            particle,
            pos.x,
            pos.y,
            pos.z,
            (offset.x as f32, offset.y as f32, offset.z as f32),
            speed,
            count,
        )
    }
    .encode(&mut body);
    let mut fanout = beichen_net::PacketFanout::new(wp::LevelParticles::ID, Bytes::from(body));
    let mut sent = 0usize;
    for p in server.players().players.values() {
        if p.level != level || actor.is_some_and(|a| p.hides_entity(a)) {
            continue;
        }
        // `Vec3i.distToCenterSqr` against the player's block position
        // (`blockPosition()`).
        let dx = p.pos.x.floor() + 0.5 - pos.x;
        let dy = p.pos.y.floor() + 0.5 - pos.y;
        let dz = p.pos.z.floor() + 0.5 - pos.z;
        if dx * dx + dy * dy + dz * dz >= range * range {
            continue;
        }
        fanout.send(&p.conn);
        if !server.services.replay.runs.is_empty() {
            beichen_state::replay::FidelityState::particle(
                server, p, &mut replay_seen, actor, pos, particle_id, count, offset, speed,
            );
        }
        sent += 1;
    }
    sent
}

pub fn broadcast_entity_event(server: &beichen_state::ServerState, eid: i32, event_id: u8) {
    let mut body = Vec::with_capacity(8);
    wp::EntityEvent {
        entity_id: eid,
        event_id,
    }
    .encode(&mut body);
    send_entity_packet_to_trackers(server, eid, wp::EntityEvent::ID, Bytes::from(body), true);
}

/// `broadcast` a `damage_event` for `eid` (vanilla `broadcastDamageEvent`
/// — ServerPlayer's own packet + `sendToTrackingPlayers`).
#[allow(clippy::too_many_arguments)]
pub fn broadcast_damage_event(
    server: &beichen_state::ServerState,
    eid: i32,
    source_type: &mc_rules::damage::DamageType,
    causing: Option<i32>,
    direct: Option<i32>,
    source_position: Option<Vec3>,
) {
    let mut body = Vec::with_capacity(32);
    wp::DamageEvent {
        entity_id: eid,
        // The packet carries the `holderRegistry` damage-type id — the
        // NETWORK (synced-registry) index, not the static-registry index
        // (`DamageType.id`, which `damage::damage_type` resolves). The two
        // orders differ (synced is datapack-sorted; e.g. magic is 27
        // network vs 28 static), so resolve through the synced lookup here
        // (vanilla `ClientboundDamageEventPacket` writes the holder).
        source_type: mc_data::synced::entry_id("minecraft:damage_type", source_type.name)
            .map(|i| i as i32)
            .unwrap_or(source_type.id as i32),
        source_cause_id: causing.unwrap_or(-1),
        source_direct_id: direct.unwrap_or(-1),
        source_position,
    }
    .encode(&mut body);
    send_entity_packet_to_trackers(server, eid, wp::DamageEvent::ID, Bytes::from(body), true);
}

/// `hurt_animation` to trackers (`yaw` = `getHurtDir()` — the attack yaw
/// or `0`).
pub fn broadcast_hurt_animation(server: &beichen_state::ServerState, eid: i32, yaw: f32) {
    let mut body = Vec::with_capacity(8);
    wp::HurtAnimation { id: eid, yaw }.encode(&mut body);
    send_entity_packet_to_trackers(server, eid, wp::HurtAnimation::ID, Bytes::from(body), false);
}

/// `SoundSource` (`SoundSource`), in declaration
/// order: that order IS the wire ordinal (`ClientboundSoundPacket`/
/// `ClientboundSoundEntityPacket` write the enum id, `SoundSource.CODEC`), so
/// the discriminants here are the protocol values and MUST NOT be reordered.
///
/// Every sound send names its source with this type instead of a number: the
/// vanilla source is a property of the *call site* (a block sound is `BLOCKS`,
/// an entity's own sound is its `getSoundSource()`), and a stray ordinal is
/// exactly how the item-pickup sound was sent as `WEATHER` (row 24 of the
/// 2026-11-14 audit).
pub use beichen_state::misc_state::SoundSource;

/// `Entity.getSoundSource()` for a live entity id: players `PLAYERS`
/// (`Player`), item entities and experience orbs `AMBIENT`
/// (`ItemEntity`, `ExperienceOrb`), a lightning bolt
/// `WEATHER` (`LightningBolt`), a mob by its type
/// ([`SoundSource::of_entity_type`]) plus `Rabbit`'s evil variant, which is
/// `HOSTILE` while the tame ones are `NEUTRAL` (`Rabbit`, variant
/// id 99 = `EVIL`), and `NEUTRAL` for anything else.
/// Pure `Entity.getSoundSource()` on a store entity without borrowing `Server`.
pub fn entity_sound_source_of(e: &NonPlayerEntity) -> SoundSource {
    match &e.data {
        EntData::Item { .. } | EntData::Orb { .. } => SoundSource::Ambient,
        EntData::Lightning { .. } => SoundSource::Weather,
        // `EnderDragon` is not a `Monster` (it is `Boss implements Enemy`) and
        // overrides `getSoundSource()` to `HOSTILE` (`EnderDragon`).
        EntData::Dragon(_) => SoundSource::Hostile,
        EntData::Mob(mob) => {
            if matches!(mob.variant, MobVariant::Rabbit { variant: 99, .. }) {
                SoundSource::Hostile
            } else {
                SoundSource::of_entity_type(mob.type_name())
            }
        }
        _ => SoundSource::Neutral,
    }
}

pub fn entity_sound_source(server: &beichen_state::ServerState, eid: i32) -> SoundSource {
    if server.players().players.contains_key(&eid) {
        return SoundSource::Players;
    }
    server
        .entity_of(eid)
        .map(entity_sound_source_of)
        .unwrap_or(SoundSource::Neutral)
}

/// Play a positional sound in the source's level. `ServerLevel.playSeededSound`
/// (`ServerLevel`) passes its dimension and the sound's range to
/// `PlayerList.broadcast` (`PlayerList`).
pub fn broadcast_sound(
    server: &beichen_state::ServerState,
    level: LevelId,
    name: &str,
    pos: Vec3,
    source: SoundSource,
    volume: f32,
    pitch: f32,
) {
    broadcast_actor_sound(server, level, name, pos, source, volume, pitch, server.level(level).acting);
}

/// `broadcast_sound` narrowed to `viewers`: the list a guest answered for `container-open`
/// (`None`: no narrowing).
#[allow(clippy::too_many_arguments)]
pub fn broadcast_sound_viewers(
    server: &beichen_state::ServerState,
    level: LevelId,
    name: &str,
    pos: Vec3,
    source: SoundSource,
    volume: f32,
    pitch: f32,
    viewers: Option<&[i32]>,
) {
    broadcast_sound_filtered(server, level, name, pos, source, volume, pitch, None, viewers, None);
}

/// `broadcast_sound` for a sound a player's action made (`Level::acting`, or a vibration's source): a viewer that
/// hides `actor` hears none of it; every other viewer hears it as `broadcast_sound` sends it.
#[allow(clippy::too_many_arguments)]
pub fn broadcast_actor_sound(
    server: &beichen_state::ServerState,
    level: LevelId,
    name: &str,
    pos: Vec3,
    source: SoundSource,
    volume: f32,
    pitch: f32,
    actor: Option<i32>,
) {
    broadcast_sound_filtered(server, level, name, pos, source, volume, pitch, None, None, actor);
}

/// `Level.playSound(except, pos, sound, source, volume, pitch)`: the sound to
/// every player but `except` (`ServerLevel` → `PlayerList.broadcast(except, …)`).
/// The excluded player is also the source, so viewers hiding that player hear nothing.
#[allow(clippy::too_many_arguments)]
pub fn broadcast_sound_except(
    server: &beichen_state::ServerState,
    level: LevelId,
    except: i32,
    name: &str,
    pos: Vec3,
    source: SoundSource,
    volume: f32,
    pitch: f32,
) {
    broadcast_sound_filtered(
        server,
        level,
        name,
        pos,
        source,
        volume,
        pitch,
        Some(except),
        None,
        Some(except),
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn broadcast_sound_filtered(
    server: &beichen_state::ServerState,
    level: LevelId,
    name: &str,
    pos: Vec3,
    source: SoundSource,
    volume: f32,
    pitch: f32,
    except: Option<i32>,
    viewers: Option<&[i32]>,
    actor: Option<i32>,
) {
    let seed = server.next_sound_seed();
    let mut replay_seen = 0u64;
    let mut body = Vec::with_capacity(32);
    wp::Sound {
        sound: SoundEvent::named(name),
        source: source.ordinal(),
        x: (pos.x * 8.0) as i32,
        y: (pos.y * 8.0) as i32,
        z: (pos.z * 8.0) as i32,
        volume,
        pitch,
        seed,
    }
    .encode(&mut body);
    let mut fanout = beichen_net::PacketFanout::new(wp::Sound::ID, Bytes::from(body));
    let range = (volume.max(1.0) * 16.0) as f64;
    for (&eid, p) in server.players().players.iter() {
        if p.level != level || except == Some(eid) || viewers.is_some_and(|v| !v.contains(&eid)) || actor.is_some_and(|a| p.hides_entity(a)) {
            continue;
        }
        let dx = p.pos.x - pos.x;
        let dy = p.pos.y - pos.y;
        let dz = p.pos.z - pos.z;
        // `ChunkMap.TrackedEntity.seenBy` pairs only when
        // `player.distanceToSqr(entity) < range * range` — STRICT, which is
        // what makes a 0-range type (`Marker`) truly never sent.
        if dx * dx + dy * dy + dz * dz < range * range {
            fanout.send(&p.conn);
            if viewers.is_none() && !server.services.replay.runs.is_empty() {
                beichen_state::replay::FidelityState::sound(
                    server, p, &mut replay_seen, actor, pos, name, volume, pitch, seed,
                );
            }
        }
    }
}

/// `Level.playSound(except, Entity sourceEntity, …)` (`Level`) → `ServerLevel.playSeededSound`
/// (`ServerLevel`): a sound whose source is an ENTITY rides `ClientboundSoundEntityPacket`
/// (`entity_sound_effect`), which follows the entity on the client, not `ClientboundSoundPacket` at a fixed
/// position. Audience and range are the position variant's (`seenBy`, strict `< range²`), in `eid`'s level.
pub fn broadcast_entity_sound(
    server: &beichen_state::ServerState,
    eid: i32,
    name: &str,
    source: SoundSource,
    volume: f32,
    pitch: f32,
) {
    broadcast_entity_sound_filtered(server, eid, None, name, source, volume, pitch);
}

/// `broadcast_entity_sound` with an except: `Level.playSound(except, sourceEntity, …)` (`Level`) →
/// `PlayerList.broadcast(except, …)` (`ServerLevel`), which skips the except player. The horn is
/// the player's own sound (`InstrumentItem`): the player's client plays it.
pub fn broadcast_entity_sound_except(
    server: &beichen_state::ServerState,
    eid: i32,
    except: i32,
    name: &str,
    source: SoundSource,
    volume: f32,
    pitch: f32,
) {
    broadcast_entity_sound_filtered(server, eid, Some(except), name, source, volume, pitch);
}

pub(super) fn broadcast_entity_sound_filtered(
    server: &beichen_state::ServerState,
    eid: i32,
    except: Option<i32>,
    name: &str,
    source: SoundSource,
    volume: f32,
    pitch: f32,
) {
    // The source entity's level and position: a player (`Entity.getX/Y/Z`) or a store entity such as a
    // thrown trident (the `sourceEntity` of `TridentItem`).
    let (level, origin) = match server.players().players.get(&eid) {
        Some(p) => (p.level, p.pos),
        None => {
            let Some(e) = server.entity_of(eid) else { return };
            (server.entity_level(eid), e.feet_pos())
        }
    };
    let seed = server.next_sound_seed();
    let mut replay_seen = 0u64;
    let mut body = Vec::with_capacity(32);
    wp::SoundEntity {
        sound: SoundEvent::named(name),
        source: source.ordinal(),
        entity_id: eid,
        volume,
        pitch,
        seed,
    }
    .encode(&mut body);
    let mut fanout = beichen_net::PacketFanout::new(wp::SoundEntity::ID, Bytes::from(body));
    let range = (volume.max(1.0) * 16.0) as f64;
    for p in server.players().players.values() {
        // A viewer that hid the source (`hide-entity`: a vanished player) hears none of its sounds either.
        if p.level != level || except == Some(p.eid) || p.hides_entity(eid) {
            continue;
        }
        let (dx, dy, dz) = (p.pos.x - origin.x, p.pos.y - origin.y, p.pos.z - origin.z);
        if dx * dx + dy * dy + dz * dz < range * range {
            fanout.send(&p.conn);
            if !server.services.replay.runs.is_empty() {
                beichen_state::replay::FidelityState::sound(
                    server, p, &mut replay_seen, Some(eid), origin, name, volume, pitch, seed,
                );
            }
        }
    }
}


// ---------------------------------------------------------------------------
// sendChanges pass for non-player entities
// ---------------------------------------------------------------------------

/// `ServerEntity.sendChanges` for every non-player entity — called from
/// `Server::entity_sync_tick` after the player pass. (The sync pass in
/// `server.rs` already drives `send_changes` for every tracked entity
/// including non-players; this is kept for explicit per-tick metadata
/// pushes — currently a no-op since `drain_meta_opt` flows through the
/// main pass.)
pub fn sync_pass(_server: &mut beichen_state::ServerState) {}

// (no re-export: callers use `beichen_player::entity::store::EntityStore` directly.)

/// Debug `/summon`-style spawn used by `command/entity_cmds.rs` and tests:
/// parse `<arrow|tnt|item|firework>` + pos + optional motion.
pub fn debug_summon(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    what: &str,
    pos: Vec3,
    motion: Option<Vec3>,
    owner: Option<i32>,
) -> Option<i32> {
    // The command passes the raw (already lowercased) type name; a
    // namespaced `minecraft:x` is the same type as `x` for every arm
    // below (`SummonCommand` resolves the argument through
    // `Registries.ENTITY_TYPE`).
    if let Some(bare) = what.strip_prefix("minecraft:") {
        return debug_summon(server, level, bare, pos, motion, owner);
    }
    let vel = motion.unwrap_or_default();
    // `Vec3` carries floats (no `Eq`) — compare fields for the zero default.
    let has_motion = vel.x != 0.0 || vel.y != 0.0 || vel.z != 0.0;
    let flat_vel = if has_motion {
        vel
    } else {
        Vec3::new(0.0, 0.0, 1.5)
    };
    let rise_vel = if has_motion {
        vel
    } else {
        Vec3::new(0.0, 0.5, 0.0)
    };
    match what {
        "arrow" => Some(spawn_entity(
            server,
            level,
            EntData::Arrow {
                base_damage: 2.0,
                crit: false,
                pickup: 0,
                life: 0,
                in_ground: false,
                in_ground_time: 0,
                in_block_state: None,
                pierce: 0,
                owner,
                spectral: false,
                potion: None,
                potion_scale: 1.0,
                fired_from_weapon: None,
                pierced_killed: Vec::new(),
                pickup_item: None,
            },
            pos,
            flat_vel,
            0.0,
            0.0,
            owner,
        )),
        "spectral_arrow" | "spectral" => Some(spawn_entity(
            server,
            level,
            EntData::Arrow {
                base_damage: 2.0,
                crit: false,
                pickup: 0,
                life: 0,
                in_ground: false,
                in_ground_time: 0,
                in_block_state: None,
                pierce: 0,
                owner,
                spectral: true,
                potion: None,
                potion_scale: 1.0,
                fired_from_weapon: None,
                pierced_killed: Vec::new(),
                pickup_item: None,
            },
            pos,
            flat_vel,
            0.0,
            0.0,
            owner,
        )),
        "tnt" => Some(spawn_entity(
            server,
            level,
            EntData::Tnt { fuse: 80, owner },
            tnt_store_center(pos),
            vel,
            0.0,
            0.0,
            owner,
        )),
        "item" => {
            // `SummonCommand` places at the given coords with zero motion
            // (`EntityType.create` + `moveTo`); do not use `popResource` scatter.
            //
            // `SummonCommand.createEntity` calls `e.snapTo(pos.x, pos.y,
            // pos.z, …)` (`SummonCommand`) and `snapTo` →
            // `setPosRaw` + `reapplyPosition` (`Entity`), so the
            // command position is the entity's FEET: the box
            // `EntityDimensions.makeBoundingBox` builds from it is
            // `[y, y + height]` (`EntityDimensions`). The store
            // keeps the physics CENTRE (`EntityStore::feet_pos` subtracts the
            // half height), so the item is spawned half its height up — the
            // same conversion `spawn_item_entity_exact` and the NBT branch
            // (`summon_from_nbt`) already do. Passing `pos` straight through
            // put `/summon item 2 201 0`'s box at `[200.875, 201.125]`,
            // i.e. 0.125 inside the stone floor.
            let item =
                mc_data::item::Item::from_name("minecraft:stone").unwrap_or(mc_data::item::Item(1));
            let half_y = mc_physics::Kinematics::default_half_extents("minecraft:item").y;
            Some(spawn_entity(
                server,
                level,
                EntData::Item {
                    stack: ItemStack {
                        item,
                        count: 1,
                        patch: Default::default(),
                    },
                    pickup_delay: 10,
                    age: 0,
                    thrower: None,
                    target: None,
                    health: beichen_player::entity::store::ITEM_DEFAULT_HEALTH,
                },
                Vec3::new(pos.x, pos.y + half_y, pos.z),
                vel,
                0.0,
                0.0,
                None,
            ))
        }
        "firework" | "firework_rocket" => Some(spawn_entity(
            server,
            level,
            EntData::Firework {
                life: 0,
                lifetime: 20,
                owner,
                attached: None,
                stack: default_rocket_stack(),
                shot_at_angle: false,
            },
            pos,
            rise_vel,
            0.0,
            0.0,
            owner,
        )),
        "orb" | "xp" | "experience_orb" => Some(spawn_experience_orb(server, level, pos, 10)),
        "snowball" => Some(spawn_entity(
            server,
            level,
            EntData::Throwable {
                kind: ThrowableKind::Snowball,
                owner,
                life: 0,
                stack: ItemStack {
                    item: mc_data::item::Item::from_name("minecraft:snowball")
                        .unwrap_or(mc_data::item::Item::AIR),
                    count: 1,
                    patch: Default::default(),
                },
                accel: 0.0,
            },
            pos,
            flat_vel,
            0.0,
            0.0,
            owner,
        )),
        "pearl" | "ender_pearl" => Some(spawn_entity(
            server,
            level,
            EntData::Throwable {
                kind: ThrowableKind::EnderPearl,
                owner,
                life: 0,
                stack: ItemStack {
                    item: mc_data::item::Item::from_name("minecraft:ender_pearl")
                        .unwrap_or(mc_data::item::Item::AIR),
                    count: 1,
                    patch: Default::default(),
                },
                accel: 0.0,
            },
            pos,
            flat_vel,
            0.0,
            0.0,
            owner,
        )),
        "potion" => Some(spawn_entity(
            server,
            level,
            EntData::Throwable {
                kind: ThrowableKind::ThrownPotion,
                owner,
                life: 0,
                stack: ItemStack {
                    item: mc_data::item::Item::from_name("minecraft:splash_potion")
                        .unwrap_or(mc_data::item::Item::AIR),
                    count: 1,
                    patch: Default::default(),
                },
                accel: 0.0,
            },
            pos,
            flat_vel,
            0.0,
            0.0,
            owner,
        )),
        "wind" | "wind_charge" => Some(spawn_entity(
            server,
            level,
            EntData::Throwable {
                kind: ThrowableKind::WindCharge,
                owner,
                life: 0,
                stack: ItemStack {
                    item: mc_data::item::Item::from_name("minecraft:wind_charge")
                        .unwrap_or(mc_data::item::Item::AIR),
                    count: 1,
                    patch: Default::default(),
                },
                accel: 0.0,
            },
            pos,
            flat_vel,
            0.0,
            0.0,
            owner,
        )),
        "falling" | "falling_block" => {
            let state = mc_data::block::Block::from_name("minecraft:sand")
                .map(|b| b.default_state())
                .unwrap_or(mc_data::block::BlockState::AIR);
            Some(spawn_entity(
                server,
                level,
                EntData::FallingBlock {
                    state: state.0,
                    fall_damage_per_dist: 2.0,
                    max_damage: 40,
                    drop_item: true,
                    hurt_entities: true,
                    cancel_drop: false,
                    fall_distance: 0.0,
                    owner,
                },
                pos,
                vel,
                0.0,
                0.0,
                owner,
            ))
        }
        "minecart" => {
            let half_y = mc_physics::Kinematics::default_half_extents("minecraft:minecart").y;
            Some(spawn_entity(
                server,
                level,
                EntData::Minecart(Box::new(
                    beichen_player::entity::vehicle::MinecartData::new("minecraft:minecart")
                        .expect("minecart data"),
                )),
                Vec3::new(pos.x, pos.y + half_y, pos.z),
                vel,
                0.0,
                0.0,
                owner,
            ))
        }
        "minecart_tnt" | "tnt_minecart" => {
            let half_y = mc_physics::Kinematics::default_half_extents("minecraft:tnt_minecart").y;
            Some(spawn_entity(
                server,
                level,
                EntData::MinecartTnt {
                    cart: Box::new(beichen_player::entity::vehicle::MinecartData::tnt()),
                    fuse: 80,
                    owner,
                },
                Vec3::new(pos.x, pos.y + half_y, pos.z),
                vel,
                0.0,
                0.0,
                owner,
            ))
        }
        // `FishingHook` (debug): vanilla `/summon` yields an ownerless hook
        // that discards on its first tick (`FishingHook`), so
        // the debug arm binds the command source player as the owner — the
        // same convention `debug_summon`'s projectile arms use.
        "fishing_bobber" | "bobber" => Some(beichen_combat::fishing::debug_spawn(
            server, level, pos, owner,
        )),
        // The hanging family: `/summon item_frame` etc. place the entity
        // against the block the given position sits in (the debug arm has
        // no clicked face, so it faces SOUTH like
        // `new ItemFrame(level, pos, Direction.SOUTH)`). NBT summons go
        // through `summon_from_nbt` instead.
        "item_frame" | "glow_item_frame" => {
            let cell = block_pos_of(pos);
            let data = EntData::ItemFrame {
                glow: what == "glow_item_frame",
                block_pos: cell,
                facing: beichen_world::blocks::dir::SOUTH,
                item: None,
                rotation: 0,
                invisible: false,
                fixed: false,
                drop_chance: 1.0,
            };
            let center = beichen_player::entity::hanging::center_of(
                &beichen_player::entity::hanging::box_of(&data),
            );
            Some(spawn_entity(
                server, level, data, center, vel, 0.0, 0.0, owner,
            ))
        }
        "block_display" => Some(spawn_entity(
            server,
            level,
            EntData::Display {
                kind: Box::new(beichen_player::entity::store::DisplayKind::Block(
                    mc_data::block::Block::from_name("minecraft:stone")
                        .map(|b| b.default_state())
                        .unwrap_or(mc_data::block::BlockState::AIR),
                )),
                translation: [0.0, 0.0, 0.0],
                scale: [1.0, 1.0, 1.0],
                right_rotation: [0.0, 0.0, 0.0, 1.0],
                left_rotation: [0.0, 0.0, 0.0, 1.0],
                billboard: 0,
                brightness: -1,
                view_range: 1.0,
                shadow_radius: 0.0,
                shadow_strength: 1.0,
                width: 0.0,
                height: 0.0,
                glow_color: -1,
                pos_rot_interpolation_duration: 0,
                interpolation_start: 0,
                interpolation_duration: 0,
            },
            pos,
            Vec3::default(),
            0.0,
            0.0,
            owner,
        )),
        "item_display" => Some(spawn_entity(
            server,
            level,
            EntData::Display {
                kind: Box::new(beichen_player::entity::store::DisplayKind::Item(None, 0)),
                translation: [0.0, 0.0, 0.0],
                scale: [1.0, 1.0, 1.0],
                right_rotation: [0.0, 0.0, 0.0, 1.0],
                left_rotation: [0.0, 0.0, 0.0, 1.0],
                billboard: 0,
                brightness: -1,
                view_range: 1.0,
                shadow_radius: 0.0,
                shadow_strength: 1.0,
                width: 0.0,
                height: 0.0,
                glow_color: -1,
                pos_rot_interpolation_duration: 0,
                interpolation_start: 0,
                interpolation_duration: 0,
            },
            pos,
            Vec3::default(),
            0.0,
            0.0,
            owner,
        )),
        "text_display" => Some(spawn_entity(
            server,
            level,
            EntData::Display {
                kind: Box::new(beichen_player::entity::store::DisplayKind::Text {
                    text: None,
                    line_width: 200,
                    background: 1073741824,
                    text_opacity: -1,
                    style_flags: 1,
                }),
                translation: [0.0, 0.0, 0.0],
                scale: [1.0, 1.0, 1.0],
                right_rotation: [0.0, 0.0, 0.0, 1.0],
                left_rotation: [0.0, 0.0, 0.0, 1.0],
                billboard: 0,
                brightness: -1,
                view_range: 1.0,
                shadow_radius: 0.0,
                shadow_strength: 1.0,
                width: 0.0,
                height: 0.0,
                glow_color: -1,
                pos_rot_interpolation_duration: 0,
                interpolation_start: 0,
                interpolation_duration: 0,
            },
            pos,
            Vec3::default(),
            0.0,
            0.0,
            owner,
        )),
        // `/summon interaction` — the plugin-facing hitbox; width/height/
        // response come from NBT when given.
        "interaction" => Some(spawn_entity(
            server,
            level,
            EntData::Interaction {
                width: 1.0,
                height: 1.0,
                response: false,
                attack: None,
                interaction: None,
            },
            pos,
            Vec3::default(),
            0.0,
            0.0,
            owner,
        )),
        // `/summon eye_of_ender` — the flight is its own (`signalTo` is
        // only called by the item throw), so a summoned eye flies on the
        // given motion.
        "eye_of_ender" => Some(crate::eye_of_ender::debug_spawn(
            server, level, pos, flat_vel,
        )),
        // `/summon marker` — a 0x0 bookkeeping entity (never sent to
        // clients; tracking range 0).
        "marker" => Some(spawn_entity(
            server,
            level,
            EntData::Marker,
            pos,
            Vec3::default(),
            0.0,
            0.0,
            owner,
        )),
        // `/summon ominous_item_spawner` — created empty; the item comes
        // from NBT (`/summon … {item:{id:"minecraft:arrow",count:1}}`).
        "ominous_item_spawner" => Some(spawn_entity(
            server,
            level,
            EntData::OminousItemSpawner {
                item: None,
                spawn_item_after_ticks: 0,
            },
            pos,
            Vec3::default(),
            0.0,
            0.0,
            owner,
        )),
        // `/summon llama_spit` — a spit needs an owner to damage anything
        // (`LlamaSpit.onHitEntity` reads `getOwner()`), so the command
        // source player is bound like the other projectile debug arms.
        "llama_spit" => Some(spawn_entity(
            server,
            level,
            EntData::LlamaSpit { owner, life: 0 },
            pos,
            flat_vel,
            0.0,
            0.0,
            owner,
        )),
        // `/summon lightning_bolt` (`LightningBolt` has no save data; the
        // bolt strikes where it is spawned).
        "lightning_bolt" | "lightning" => Some(crate::lightning::debug_spawn(
            server, level, pos, owner,
        )),
        "painting" => {
            let cell = block_pos_of(pos);
            let data = EntData::Painting {
                block_pos: cell,
                facing: beichen_world::blocks::dir::SOUTH,
                variant: 0,
            };
            let center = beichen_player::entity::hanging::center_of(
                &beichen_player::entity::hanging::box_of(&data),
            );
            Some(spawn_entity(
                server, level, data, center, vel, 0.0, 0.0, owner,
            ))
        }
        // Living mobs (`SummonCommand` without NBT → `finalizeSpawn`): every
        // type `MobData::new` models, bare or namespaced; anything else is
        // an unknown summon type. The reason is `/summon`'s Bukkit one
        // (`SpawnReason.COMMAND`), which the UHC lobby's spawn veto does not
        // exempt (`LobbyWorldService.onCreatureSpawn`) — a
        // `"natural"` reason here would let a lobby summon land that Java
        // refuses. `debug_summon`'s own callers (tests, the item/projectile
        // arms) are not `/summon`; `command::entity_cmds::spawn_plain` calls
        // this only for the `/summon` and `execute summon` paths, so the
        // reason is the command one for both.
        _ => server.summon_mob_with_reason( level, what, pos, "command"),
    }
}

/// All live non-player eids (for tests/debug).
pub fn live_eids(server: &beichen_state::ServerState) -> Vec<i32> {
    let mut out = Vec::new();
    for l in server.worlds().levels.iter() {
        out.extend(l.entities.eids());
    }
    out
}

/// Backward-compat alias: some callers name the module-level spawn
/// `spawn_item` — route to `spawn_item_entity`.
pub fn spawn_item(server: &mut beichen_state::ServerState, level: LevelId, pos: Vec3, stack: ItemStack) -> Option<i32> {
    spawn_item_entity(server, level, pos, stack)
}

// (tail — no marker imports; `entity`, `FxHashSet`, `VarInt` intentionally
// unimported: `send_changes` takes the set by reference via the sync pass.)

