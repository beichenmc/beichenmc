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

// ---------------------------------------------------------------------------
// Per-tick entity processing
// ---------------------------------------------------------------------------

/// `ServerLevel.tick`'s `emptyTime` step (`ServerLevel`), once per
/// level per tick, ahead of the block-entity and entity phases. A level keeps
/// its dimension active while it holds a player (a `PLAYER_SIMULATION` ticket
/// at the player's chunk, `DistanceManager.addPlayer`) or a `/forceload`ed
/// chunk; see [`beichen_state::level::Level::keeps_dimension_active`].
pub fn empty_time_tick(server: &mut beichen_state::ServerState) {
    let now_tick = server.core().tick_count;
    for li in 0..server.worlds().levels.len() {
        let lid = server.worlds().levels[li].id;
        let has_players = server.players().players.values().any(|p| p.level == lid);
        let keeps = server.worlds().levels[li].keeps_dimension_active(has_players);
        let lvl = &mut server.worlds_mut().levels[li];
        lvl.empty_time_tick(keeps);
        lvl.fluid_regions.prune_expired(now_tick);
    }
}

/// Rebuild every level's simulation ticket snapshot before the phases that
/// read it (`DistanceManager.runAllUpdates`' ticket pass,
/// `DistanceManager`).
///
/// One pass per level per tick: each level's `PLAYER_SIMULATION` tickets are
/// stamped at the chunks of the players standing in it
/// (`DistanceManager.addPlayer`, `DistanceManager`), and the
/// level's `/forceload`, plugin-pin and dragon tickets come from the `World`.
/// When nothing moved, the snapshot's fingerprint matches and nothing is
/// rebuilt, so a quiet tick costs one pass over the players plus one set
/// fingerprint per ticket source — no per-entity or per-chunk distance math.
///
/// Registered in the `EMPTY_TIME` phase, ahead of the block/fluid tick
/// sections that were already queued this tick: the ticket map is read by the
/// entity loop, `LevelTicks.tickCheck`, the random-tick chunk walk and
/// `shouldTickBlocksAt`. A one-tick delay is harmless because the only
/// readers this tick are the *next* tick's scheduled-tick collection (which
/// runs before this phase), exactly like vanilla, where
/// `chunkSource.tick` collects scheduled ticks before `runAllUpdates` has
/// published a ticket change made later in the same tick.
pub fn refresh_ticket_levels(server: &mut beichen_state::ServerState) {
    let (core, worlds, players, _) = server.state_split_mut();
    let sim = core.config.simulation_distance;
    let runs_normally = core.tickrate.runs_normally();
    for level in &mut worlds.levels {
        let lid = level.id;
        if runs_normally {
            level.world.purge_stale_tickets();
        }
        level.world.refresh_tickets(
            players
                .players
                .values()
                .filter(|p| p.level == lid)
                .map(|p| p.chunk_pos()),
            sim,
        );
    }
}

/// `entityTickList` — drain `spawn_requests`, tick every non-player entity
/// (spawn order = insertion order), discard the dead.
///

/// Entity AABB from center `pos` + kind half-extents.
/// Seam for `tickThunder`'s entity-box scan (`findLightningTargetAround`).
pub fn entity_aabb_for_test(kind: EntityKind, pos: Vec3) -> Aabb {
    entity_aabb(kind, pos)
}

pub(super) fn entity_aabb(kind: EntityKind, pos: Vec3) -> Aabb {
    let (w, h) = kind.dims();
    Aabb::new(
        pos.x - w as f64 / 2.0,
        pos.y - h as f64 / 2.0,
        pos.z - w as f64 / 2.0,
        pos.x + w as f64 / 2.0,
        pos.y + h as f64 / 2.0,
        pos.z + w as f64 / 2.0,
    )
}

/// `Entity.tick` → per-kind tick (physics + behavior), then the on-fire bit.
/// Kinds whose own tick returns before `entity_base_tick` (boats, minecarts,
/// hangings, the End trio, ...) never reach that sync, so it runs here for them.
/// Mobs sync in `entity_base_tick` only: their `aiStep` ignites (`burnUndead`)
/// after `baseTick`, so vanilla queues the bit on the next tick.
/// `Entity.tick` for non-mob entities: per-kind tick (physics + behavior), then the on-fire bit.
/// Mob/dragon/crystal/fireball/fangs/shulker-bullet arms are dispatched by `beichen-server::gameplay::entities::tick_entity`.
pub fn tick_non_mob_entity(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    tick_entity_kind(server, eid, level);
    if !server
        .entity_of(eid)
        .is_some_and(|e| matches!(e.data, EntData::Mob(_)))
    {
        sync_on_fire_flag(server, eid);
    }
}

/// `ItemEntity.tick` (`ItemEntity`): while the item's deflated box intersects a
/// collision shape it moves without collision, pushed toward the closest open neighbour face.
/// `Some((axis, signed speed))` is `Entity.moveTowardsClosestSpace` (`Entity`),
/// which draws its one `nextFloat` from the item's own random stream.
pub fn item_no_physics_push_with<G: mc_physics::BlockGetter>(
    kin: &mc_physics::Kinematics,
    getter: &G,
    rng: &mut mc_random::GameRng,
) -> Option<(u8, f64)> {
    // `level.noCollision(this, getBoundingBox().deflate(1.0E-7))` (`ItemEntity`).
    let probe = kin.aabb().deflated(1.0e-7, 1.0e-7, 1.0e-7);
    if !mc_physics::box_collides(probe, getter, &[], None) {
        return None;
    }
    // `BlockPos.containing(x, y, z)` (`Entity`); the store keeps the box centre, so
    // the y vanilla passes (`(minY + maxY) / 2`) is `pos.y`.
    let pos = BlockPos::new(
        kin.pos.x.floor() as i32,
        kin.pos.y.floor() as i32,
        kin.pos.z.floor() as i32,
    );
    let delta = Vec3::new(
        kin.pos.x - pos.x as f64,
        kin.pos.y - pos.y as f64,
        kin.pos.z - pos.z as f64,
    );
    // The five candidates (`Entity`): `(direction, axis, positive)`.
    const CANDIDATES: [(u8, u8, bool); 5] = [
        (beichen_world::blocks::dir::NORTH, 2, false),
        (beichen_world::blocks::dir::SOUTH, 2, true),
        (beichen_world::blocks::dir::WEST, 0, false),
        (beichen_world::blocks::dir::EAST, 0, true),
        (beichen_world::blocks::dir::UP, 1, true),
    ];
    let mut closest_dir = beichen_world::blocks::dir::UP;
    let mut closest = f64::MAX;
    for &(d, axis, positive) in &CANDIDATES {
        let neighbor = beichen_world::blocks::connect::offset(pos, d);
        // `!isCollisionShapeFullBlock(level, neighborPos)` (`Entity`).
        if mc_physics::BlockGetter::block_state(getter, neighbor)
            .physics()
            .is_collision_shape_full_block
        {
            continue;
        }
        let v = match axis {
            0 => delta.x,
            1 => delta.y,
            _ => delta.z,
        };
        let oriented = if positive { 1.0 - v } else { v };
        if oriented < closest {
            closest = oriented;
            closest_dir = d;
        }
    }
    // `random.nextFloat() * 0.2F + 0.1F` (`Entity`) times the axis step
    // the 0.75x scale on the other axes is applied by the
    // physics step, after gravity.
    let speed = rng.next_f32() * 0.2 + 0.1;
    let (axis, step) = match closest_dir {
        beichen_world::blocks::dir::NORTH => (2, -1.0),
        beichen_world::blocks::dir::SOUTH => (2, 1.0),
        beichen_world::blocks::dir::WEST => (0, -1.0),
        beichen_world::blocks::dir::EAST => (0, 1.0),
        _ => (1, 1.0),
    };
    Some((axis, step * f64::from(speed)))
}

pub(super) fn tick_entity_kind(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    // `Entity.commonTick` (`Entity`): the temporary `invulnerableTime`
    // window counts down for every entity before its per-kind tick.
    if let Some(e) = server.entity_of_mut(eid) {
        if e.invulnerable_time > 0 {
            e.invulnerable_time -= 1;
        }
    }
    // `Entity.baseTick` bits every entity shares: `tickCount++` lives on
    // the store entry (`tick_count` field below); physics steps next.
    let (step_kind, stand_hold) = {
        let e = match server.entity_of(eid) {
            Some(e) => e,
            None => return,
        };
        // Mobs and End/mob projectiles are dispatched upstream in `entities::tick_entity`.
        match &e.data {
            EntData::Mob(_)
            | EntData::Dragon(_)
            | EntData::Crystal(_)
            | EntData::DragonFireball { .. }
            | EntData::SmallFireball { .. }
            | EntData::LargeFireball { .. }
            | EntData::WitherSkull { .. }
            | EntData::EvokerFangs { .. }
            | EntData::ShulkerBullet { .. } => return,
            EntData::Boat(_) => {
                crate::vehicle::boat::tick_boat(server, eid);
                mark_chunk_crossing(server, eid);
                return;
            }
            EntData::Minecart(_) | EntData::MinecartTnt { .. } => {
                crate::vehicle::minecart::tick_minecart(server, eid);
                // `MinecartSpawner.tick` → `ticker.run()`
                // (`MinecartSpawner`): the
                // `BaseSpawner` driver runs after the shared
                // cart physics tick.
                if crate::vehicle::minecart::is_spawner_cart(server, eid) {
                    crate::vehicle::minecart::tick_spawner_minecart(server, eid);
                }
                mark_chunk_crossing(server, eid);
                return;
            }
            // `AreaEffectCloud` sets `noPhysics` and its `tick()` never moves
            // (`AreaEffectCloud`): only `serverTick` runs. A
            // physics step would sink it into the floor and out of the
            // entities it should touch (and drop hologram stand-ins).
            EntData::AreaCloud { .. } => {
                tick_area_effect_cloud(server, eid);
                return;
            }
            // `FishingHook.tick` (`FishingHook`) — the state
            // machine (FLYING/HOOKED_IN_ENTITY/BOBBING) with its own drag,
            // water force and collision check.
            EntData::FishingBobber { .. } => {
                beichen_combat::fishing::tick_bobber(server, eid);
                mark_chunk_crossing(server, eid);
                return;
            }
            // `BlockAttachedEntity.tick` (`BlockAttachedEntity`):
            // `checkBelowWorld` + the 100-tick `survives()` gate, no
            // physics (`move` discards on any delta).
            EntData::ItemFrame { .. } | EntData::Painting { .. } => {
                crate::hanging::tick_hanging(server, eid);
                mark_chunk_crossing(server, eid);
                return;
            }
            // `Cushion` (`BlockAttachedEntity.tick`, + `Cushion.tickAtCheckInterval`
            // `Cushion`): the same no-physics block-attached tick.
            EntData::Cushion { .. } => {
                crate::cushion::tick_cushion(server, eid);
                mark_chunk_crossing(server, eid);
                return;
            }
            // `LightningBolt.tick` (`LightningBolt`).
            EntData::Lightning { .. } => {
                crate::lightning::tick_lightning(server, eid);
                return;
            }
            // `Marker.tick` is empty (`Marker`) — the entity does
            // nothing at all, not even `Entity.baseTick`.
            EntData::Marker => return,
            // `OminousItemSpawner.tick` (`OminousItemSpawner`):
            // `noPhysics`, so only the countdown runs.
            EntData::OminousItemSpawner { .. } => {
                beichen_combat::ominous::tick_spawner(server, eid);
                return;
            }
            // `EyeOfEnder.tick` (`EyeOfEnder`) — its own
            // collision-free flight.
            EntData::EyeOfEnder { .. } => {
                crate::eye_of_ender::tick_eye(server, eid);
                mark_chunk_crossing(server, eid);
                return;
            }
            // `Interaction.tick` is empty (`Interaction`).
            EntData::Interaction { .. } => return,
            // `Display.tick` (`Display`): the vehicle check is
            // the port's passenger bookkeeping; everything else is
            // client-side, and the override never calls `super.tick()`
            // (so no `baseTick` either).
            EntData::Display { .. } => return,
            EntData::ArmorStand { .. }
                if !server.level_knobs(level).paper_world.armor_stands_tick =>
            {
                return;
            }
            _ => {}
        }
        // `ArmorStand` has no AI or move input: a `NoGravity`/marker stand
        // skips the physics step entirely and stays exactly where it was
        // spawned (`ArmorStand` marker dimensions; the bridge
        // spawns invisible no-gravity markers). A gravity stand falls along
        // `LivingEntity.travel` (`step_kind_of` → `StepKind::Living`).
        let hold = match &e.data {
            EntData::ArmorStand { no_gravity, .. } => *no_gravity || e.no_gravity,
            _ => false,
        };
        (step_kind_of(&e.data), hold)
    };
    let raycast = matches!(
        step_kind,
        mc_physics::StepKind::Arrow
            | mc_physics::StepKind::Throwable
            | mc_physics::StepKind::Potion
            | mc_physics::StepKind::WindCharge
    );

    // --- physics ---
    // `Entity.baseTick` → `updateFluidInteraction` (`Entity`) runs before the tick's move for an item,
    // orb or other mover, so its currents add to the velocity moved below. An arrow or throwable runs `super.tick()`
    // after its move (`AbstractArrow`, `ThrowableProjectile`): its step applies the current itself.
    if !matches!(step_kind, mc_physics::StepKind::Arrow | mc_physics::StepKind::Throwable | mc_physics::StepKind::Potion) {
        crate::fluid_push::apply_store(server, eid);
    }
    let mut pre_pos = Vec3::default();
    let mut pre_vel = Vec3::default();
    // `Entity.horizontalCollision` of the previous move (the tracker holds it from the last tick).
    let last_horizontal_collision = server
        .players().tracker
        .tracked
        .get(&eid)
        .is_some_and(|t| t.horizontal_collision);
    // `ThrownTrident.tick`'s loyalty return (`ThrownTrident`) runs BEFORE `super.tick()`:
    // a returning trident sets `noPhysics` before this tick's move, so the first return tick
    // does not collide. Only in-flight tridents run it here; a stuck one runs it in `tick_arrow`
    // after the stuck continuation (`AbstractArrow.tick`).
    if !stand_hold
        && matches!(
            server.entity_of(eid).map(|e| &e.data),
            Some(EntData::Trident { in_ground: false, .. })
        )
    {
        beichen_combat::tridents::trident_loyalty(server, eid);
        if server.entity_of(eid).is_none_or(|e| e.removed) {
            return;
        }
    }
    // `ExperienceOrb.tick` (`ExperienceOrb`): the merge scan
    // runs BEFORE `followNearbyPlayer` and the move, on the tick's starting position. `tickCount`
    // (`Entity.commonTick`, `Entity`) is already incremented when vanilla reads it; the
    // store's count bumps after the step, so `+ 1` lands the lane on the same ticks.
    if matches!(step_kind, mc_physics::StepKind::ExperienceOrb) {
        let tick_count = server.entity_of(eid).map(|e| e.tick_count()).unwrap_or(0);
        if (tick_count + 1) % 20 == 1 {
            scan_orb_merges(server, eid, level);
            if server.entity_of(eid).is_none_or(|e| e.removed) {
                return;
            }
        }
    }
    let orb_attraction = if matches!(step_kind, mc_physics::StepKind::ExperienceOrb) {
        follow_nearby_orb_player(server, eid, level)
    } else {
        None
    };
    let result = if stand_hold {
        // No-gravity/marker stand: no gravity, no move — the position is
        // exactly the spawn position until the plugin moves it
        // (`ArmorStand.tick` only runs `Entity.baseTick`).
        let e = match server.entity_of_mut(eid) {
            Some(e) => e,
            None => return,
        };
        e.bump_tick();
        mc_physics::StepResult {
            rest_skip: false,
            applied: Vec3::default(),
            flags: Default::default(),
            on_ground: e.on_ground,
            block_hit: None,
            stuck_in_ground: false,
        }
    } else {
        // The level's world border, read before the entity borrow below (`clipIncludingBorder`).
        let border = server.entity_of(eid).map(|e| server.level(e.level).border.bounds());
        let Some((world, e)) = server.entity_and_world_mut(eid) else {
            return;
        };
        let getter = PhysicsWorld { world };
        // Tick-start snapshot for the arrow `stepMoveAndHit` entity segment
        // (`AbstractArrow.tick` reads `movement` + `position()` before the
        // move) — the hit test runs over the pre-step position.
        pre_pos = e.pos;
        pre_vel = e.vel;
        // `Entity.move` (`Entity`): a pending
        // `stuckSpeedMultiplier` (`makeStuckInBlock`,
        // `Entity`) scales this move's delta and clears. For falling blocks,
        // gravity (-0.04) applies BEFORE `Entity.move` multiplies by the cobweb
        // factor and zeroes deltaMovement afterwards (~-0.002/t in cobwebs).
        let mut falling_stuck = false;
        // Only non-raycast movers (`Entity.move`) apply `stuckSpeedMultiplier`; flying
        // projectiles raycast with `ShapeMode::Collider` (skipping cobwebs) and never
        // slow down inside stuck blocks.
        if e.stuck_speed_multiplier.x * e.stuck_speed_multiplier.x
            + e.stuck_speed_multiplier.y * e.stuck_speed_multiplier.y
            + e.stuck_speed_multiplier.z * e.stuck_speed_multiplier.z
            > 1.0e-7
        {
            let m = e.stuck_speed_multiplier;
            e.stuck_speed_multiplier = Vec3::default();
            if !raycast {
                if matches!(&e.data, EntData::FallingBlock { .. }) && !e.no_gravity {
                    e.vel.y -= 0.04;
                    falling_stuck = true;
                }
                e.vel = Vec3::new(e.vel.x * m.x, e.vel.y * m.y, e.vel.z * m.z);
            }
        }
        // Rebuild kinematics from the store entry each tick (store is the
        // source of truth; `Kinematics` is a transient stepping view).
        let mut kin = mc_physics::Kinematics {
            pos: e.pos,
            vel: e.vel,
            step_height: 0.0,
            on_ground: e.on_ground,
            half: mc_physics::Kinematics::default_half_extents(e.kind.type_name()),
            in_ground: matches!(
                &e.data,
                EntData::Arrow {
                    in_ground: true,
                    ..
                } | EntData::Trident {
                    in_ground: true,
                    ..
                }
            ),
            tick_count: e.tick_count(),
            // `Entity.getGravity()`: `isNoGravity() ? 0.0 : getDefaultGravity()` for every kind.
            gravity_override: match &e.data {
                _ if e.no_gravity || falling_stuck => Some(0.0),
                EntData::Throwable {
                    kind: ThrowableKind::ThrownExpBottle,
                    ..
                } => Some(0.07),
                EntData::Throwable {
                    kind: ThrowableKind::ThrownPotion | ThrowableKind::LingeringPotion,
                    ..
                } => Some(0.05),
                // `LlamaSpit.getDefaultGravity()` (`LlamaSpit`).
                EntData::LlamaSpit { .. } => Some(0.06),
                _ => None,
            },
            // `accelerationPower` of the hurting projectile (only wind charges load one, from NBT).
            acceleration_power: match &e.data {
                EntData::Throwable { accel, .. } => *accel,
                _ => 0.0,
            },
            water_inertia_override: match &e.data {
                EntData::Trident { .. } => Some(0.99),
                _ => None,
            },
            // `ThrownTrident.setNoPhysics(true)` on the loyalty return (`ThrownTrident`).
            no_physics: matches!(
                &e.data,
                EntData::Trident {
                    no_physics: true,
                    ..
                }
            ),
            kind: step_kind,
        };
        // `ItemEntity.tick` (`ItemEntity`): an item whose deflated box intersects a
        // collision shape moves without collision. The push-out velocity is drawn from the
        // item's own random here; `step_item_push_out` applies it after gravity and skips the
        // move's collision.
        let item_push = if matches!(&e.data, EntData::Item { .. }) {
            item_no_physics_push_with(&kin, &getter, &mut e.random)
        } else {
            None
        };
        // `ItemEntity.tick`'s lane (`ItemEntity`): `tickCount + getId()`, with `tickCount` already bumped by this
        // tick's `commonTick` (`Entity`); `bump_tick` runs after the step, so the stored count is one behind.
        let item_lane = e.tick_count() + 1 + eid;
        // `FireworkRocketEntity.tick`'s free-flight acceleration (`FireworkRocketEntity`), applied before
        // the move: horizontal x1.15 (x1.0 after a horizontal collision on the last move), then +0.04 y. A shot rocket
        // (`shotAtAngle`) and an attached one skip it.
        if let EntData::Firework {
            attached: None,
            shot_at_angle: false,
            ..
        } = &e.data
        {
            let h = if last_horizontal_collision { 1.0 } else { 1.15 };
            kin.vel = Vec3::new(kin.vel.x * h, kin.vel.y + 0.04, kin.vel.z * h);
        }
        // `clipIncludingBorder` is a projectile clip (`ProjectileUtil.getHitResult*`, `AbstractArrow`):
        // only projectiles read the level's border, every other move keeps the plain getter.
        let projectile_border = border.filter(|_| {
            matches!(
                &e.data,
                EntData::Arrow { .. }
                    | EntData::Trident { .. }
                    | EntData::Throwable { .. }
                    | EntData::Firework { .. }
                    | EntData::LlamaSpit { .. }
            )
        });
        let item_pre_pos = kin.pos;
        let mut item_requested = None;
        let r = if raycast {
            match projectile_border {
                Some(border) => mc_physics::step_raycast(&mut kin, &ProjectileWorld { world: getter.world, border }),
                None => mc_physics::step_raycast(&mut kin, &getter),
            }
        } else if matches!(step_kind, mc_physics::StepKind::MinecartOffRail) {
            kin.apply_gravity();
            mc_physics::step_minecart_off_rail(&mut kin, &getter, 0.4)
        } else if let Some(push) = item_push {
            mc_physics::step_item_push_out(&mut kin, &getter, push, item_lane)
        } else if matches!(&e.data, EntData::Item { .. }) {
            mc_physics::step_item_lane_recording(&mut kin, &getter, item_lane, &mut item_requested)
        } else if matches!(step_kind, mc_physics::StepKind::ExperienceOrb) {
            mc_physics::kinematics::step_orb(&mut kin, &getter, orb_attraction)
        } else if let Some(border) = projectile_border {
            mc_physics::step_move(&mut kin, &ProjectileWorld { world: getter.world, border })
        } else {
            mc_physics::step_move(&mut kin, &getter)
        };
        // The move this tick recorded for an item's lava replay (`Entity.finalMovementsThisTick`, `Entity`).
        if matches!(&e.data, EntData::Item { .. }) && !r.rest_skip {
            e.record_item_move((item_pre_pos, kin.pos, item_requested));
        }
        e.pos = kin.pos;
        e.vel = if falling_stuck { Vec3::ZERO } else { kin.vel };
        e.on_ground = r.on_ground;
        e.bump_tick();
        r
    };

    // `Entity.baseTick` + `applyEffectsFromBlocks` (fire/lava/cactus) +
    // `checkBelowWorld`. O(1) per entity: AABB is a handful of cells.
    entity_base_tick(server, eid, &result);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }

    // Tracker dirty on chunk crossing (pairing re-eval).
    mark_chunk_crossing(server, eid);

    // --- per-kind behavior ---
    let kind_tag = {
        let e = match server.entity_of(eid) {
            Some(e) => e,
            None => return,
        };
        match &e.data {
            EntData::Item { .. } => 0u8,
            EntData::Orb { .. } => 1,
            EntData::Arrow { .. } => 2,
            EntData::Trident { .. } => 3,
            EntData::Throwable { .. } => 4,
            EntData::Tnt { .. } => 5,
            EntData::FallingBlock { .. } => 6,
            EntData::Firework { .. } => 7,
            // The cloud returns before this dispatch (own tick, no physics).
            EntData::AreaCloud { .. } => return,
            // `MinecartTNT extends AbstractMinecart`: owns its tick above, like every cart.
            EntData::MinecartTnt { .. } => return,
            // `LlamaSpit.tick` (`LlamaSpit`).
            EntData::LlamaSpit { .. } => 10,
            // ArmorStand: physics only (held or gravity fall); no behavior
            // tick (`ArmorStand` has no `tick` override beyond
            // `LivingEntity`'s — no AI, no goals).
            EntData::ArmorStand { .. } => return,
            // The knot owns its tick: `BlockAttachedEntity.tick` +
            // `LeashFenceKnotEntity.survives` (`BlockAttachedEntity`,
            // `LeashFenceKnotEntity`).
            EntData::LeashKnot { .. } => {
                crate::leash::tick_knot(server, eid);
                return;
            }
            // The bobber owns its tick (`gameplay::fishing::tick_bobber`);
            // unreachable (the short-circuit above returns first).
            EntData::FishingBobber { .. } => return,
            // The hanging family returns before this dispatch too (own
            // tick above).
            EntData::ItemFrame { .. } | EntData::Painting { .. } => return,
            // The cushion returns before this dispatch too (own tick above).
            EntData::Cushion { .. } => return,
            // The marker owns nothing (empty tick, never tracked) and the
            // ominous spawner counts down in its short-circuit arm above;
            // both return before this dispatch.
            EntData::Marker | EntData::OminousItemSpawner { .. } => return,
            // The eye returns before this dispatch too (own tick above).
            EntData::EyeOfEnder { .. } => return,
            EntData::Interaction { .. } => return,
            EntData::Display { .. } => return,
            // The bolt returns before this dispatch (own tick above).
            EntData::Lightning { .. } => return,
            // Mobs return before this dispatch (`tick_mob`).
            EntData::Mob(_) => return,
            // Boats/minecarts own their tick as well (`vehicle` short-circuit
            // above); the arm exists for match totality.
            EntData::Boat(_) | EntData::Minecart(_) => return,
            // The End trio returns before this dispatch too (own ticks).
            EntData::Dragon(_)
            | EntData::Crystal(_)
            | EntData::DragonFireball { .. }
            | EntData::SmallFireball { .. }
            | EntData::LargeFireball { .. }
            | EntData::WitherSkull { .. }
            | EntData::EvokerFangs { .. }
            | EntData::ShulkerBullet { .. } => return,
            // The mannequin is a `Living`-stepped entity with
            // no behavior tick (`Mannequin.aiStep` →
            // `LivingEntity.tick` → `travel`; no AI, no goals).
            EntData::Mannequin(_) => return,
        }
    };
    // `Entity.horizontalCollision`/`verticalCollision` of this tick's move:
    // `ServerEntity.isFullPrecisionEncodingRequired` reads them for item entities
    // (ServerEntity). Falling blocks and `PrimedTnt` also set
    // `requiresPrecisePosition` from them (FallingBlockEntity,
    // PrimedTnt); `MinecartTNT` does not, so kind 9 is excluded.
    if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
        tr.horizontal_collision = result.flags.horizontal;
        tr.vertical_collision = result.flags.vertical;
        if matches!(kind_tag, 5 | 6) {
            tr.requires_precise_position = result.flags.horizontal || result.flags.vertical;
        }
    }
    match kind_tag {
        0 => tick_item(server, eid, level, pre_pos),
        1 => tick_orb(server, eid, level),
        2 => tick_arrow(server, eid, level, &result, false, pre_pos, pre_vel),
        3 => tick_arrow(server, eid, level, &result, true, pre_pos, pre_vel),
        4 => tick_throwable(server, eid, &result, pre_pos),
        5 => tick_tnt(server, eid, level),
        6 => tick_falling_block(server, eid, &result),
        7 => tick_firework(server, eid, pre_pos, pre_vel, &result),
        // `MinecartTnt` owns its tick (`vehicle::minecart::tick_minecart`) and never reaches here.
        10 => tick_llama_spit(server, eid, pre_pos, pre_vel, &result),
        _ => {}
    }
}

/// Tracker dirty on chunk crossing (pairing re-eval) — shared by the generic
/// entity path and the mob path.
pub fn mark_chunk_crossing(server: &mut beichen_state::ServerState, eid: i32) {
    let cp = chunk_pos_of(server.entity_of(eid).map(|e| e.pos).unwrap_or_default());
    let tr_cp = server
        .players().tracker
        .tracked
        .get(&eid)
        .map(|t| t.last_chunk)
        .unwrap_or(cp);
    if cp != tr_cp {
        server.players_mut().tracker.mark_dirty(eid);
        if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
            tr.last_chunk = cp;
        }
    }
}

/// Chunk position of a center position.
pub(super) fn chunk_pos_of(pos: Vec3) -> mc_data::math::ChunkPos {
    mc_data::math::ChunkPos::new(pos.x.floor() as i32 >> 4, pos.z.floor() as i32 >> 4)
}

pub(super) fn default_rocket_stack() -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name("minecraft:firework_rocket")
            .unwrap_or(mc_data::item::Item::AIR),
        count: 1,
        patch: Default::default(),
    }
}

pub(super) fn lingering_cloud_data(
    effects: Vec<MobEffectInstance>,
    radius: f32,
    duration: i32,
    owner: Option<i32>,
) -> EntData {
    let p = consumables::lingering_cloud_params();
    EntData::AreaCloud {
        effects,
        radius,
        duration,
        age: 0,
        owner,
        wait_time: p.wait_time,
        reapplication_delay: consumables::cloud::REAPPLICATION_DELAY,
        radius_on_use: p.radius_on_use,
        radius_per_tick: p.radius_per_tick,
        duration_on_use: 0,
        victims: Vec::new(),
        // `DATA_WAITING` starts false and `serverTick` sets it from
        // `tickCount < waitTime` on the first tick (`AreaEffectCloud`).
        waiting: false,
        custom_particle: None,
    }
}

pub(super) fn mk_env_source(name: &str) -> DamageSource<'static> {
    beichen_combat::health::mk_simple_source(name)
}

/// `Entity.fireImmune` for store entries: primed TNT is fire-immune;
/// items consult `ItemStack.canBeHurtBy(inFire)` (`ItemEntity`);
/// mobs read their `EntityType.Builder.fireImmune()` flag (blaze, ghast,
/// magma cube, strider, zoglin, zombified piglin, wither skeleton, …).
pub(super) fn entity_fire_immune(e: &beichen_player::entity::store::NonPlayerEntity) -> bool {
    match &e.data {
        EntData::Tnt { .. } | EntData::AreaCloud { .. } => true,
        EntData::Item { stack, .. } => {
            !mk_env_source("minecraft:in_fire").item_can_be_hurt_by(stack.item)
        }
        EntData::Mob(mob) => mob_fire_immune(mob.type_name()),
        _ => false,
    }
}

/// `EntityType.fireImmune()` from the generated entity table.
pub fn mob_fire_immune(type_name: &str) -> bool {
    mc_data::entity::EntityType::from_name(type_name).is_some_and(|t| t.record().fire_immune)
}

/// `Entity.baseTick` fire + `checkBelowWorld` + `applyEffectsFromBlocks`
/// lava/fire/cactus. Per-entity O(1): the AABB covers a handful of cells.
/// Lava contact is a move-time effect (`LavaFluid.entityInside` →
/// `lavaIgnite`/`lavaHurt`), so it fires on the first ticked tick.
///
/// `gameplay::mobs` calls this with a zero-movement `StepResult` (mobs keep
/// their fall distance in `LivingState.fall_distance`, updated by their own
/// travel step).
///
/// Vanilla: `Entity` (fire ticks, `checkBelowWorld`),
/// `LavaFluid` (`lavaIgnite` + `lavaHurt`),
/// `BaseFireBlock`, `CactusBlock`.
/// Pure narrow `Entity.checkBelowWorld` (`Entity`): emits a
/// deferred `OutOfWorld` removal into `effects` without borrowing `Server`.
#[inline]
pub fn check_below_world(
    level: LevelId,
    min_y: i32,
    e: &mut NonPlayerEntity,
    effects: &mut beichen_state::effects::EffectQueue,
) -> bool {
    if e.feet_pos().y < min_y as f64 - 64.0 {
        e.removed = true;
        effects.push_removal(level, e.eid, beichen_player::entity::store::RemovalCause::OutOfWorld);
        return true;
    }
    false
}

pub fn entity_base_tick(server: &mut beichen_state::ServerState, eid: i32, result: &mc_physics::StepResult) {
    let level = server.entity_level(eid);
    let below_world = {
        let li = level.0 as usize;
        let (_, worlds, _, effects) = server.state_split_mut();
        let lvl = &mut worlds.levels[li];
        let min_y = lvl.spec.min_y;
        let Some(e) = lvl.entities.get_mut(eid) else {
            return;
        };
        check_below_world(level, min_y, e, effects)
    };
    if below_world {
        server.flush_removal_causes();
        return;
    }
    let (kind, pos, first_tick) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        (e.kind, e.pos, e.first_tick)
    };

    // `Entity.checkFallDamage` (`Entity`): add this tick's
    // descent (`(float) ya`) first, then a grounded entity lands with the
    // full distance and resets — here only minecart TNT consumes it
    // (`MinecartTNT`).
    let mut minecart_fall_explode: Option<f64> = None;
    // The landed fall distance, for the block's `fallOn` (see below).
    let mut landed_fall = 0.0f64;
    let mut landed = false;
    // `Entity.updateFluidInteraction` (`Entity`) resets the fall distance every tick the box touches water:
    // a minecart runs it after its move (`AbstractMinecart`), an item or boat in `baseTick`. Mobs keep their count
    // in `LivingState`, and a falling block never runs it (`FallingBlockEntity.tick` skips `baseTick`).
    let water_now = !matches!(server.entity_of(eid).map(|e| &e.data), Some(EntData::Mob(_) | EntData::FallingBlock { .. }))
        && mc_physics::is_in_water(entity_aabb(kind, pos), &PhysicsWorld { world: &server.level(level).world });
    {
        let Some(e) = server.entity_of_mut(eid) else {
            return;
        };
        // `Entity.checkFallDamage` accumulation (`Entity`), through the rules path with its `(float)` cast.
        e.fall_distance = if water_now {
            0.0
        } else {
            mc_rules::fall::accumulate_fall_distance(e.fall_distance, result.applied.y, false)
        };
        if result.on_ground {
            landed = true;
            landed_fall = e.fall_distance;
            if matches!(e.data, EntData::MinecartTnt { .. })
                && e.fall_distance >= explosion::TNT_MINECART_FALL_THRESHOLD
            {
                minecart_fall_explode = Some(e.fall_distance / 10.0);
            }
            e.fall_distance = 0.0;
        }
        e.first_tick = false;
    }
    // `Entity.checkFallDamage`'s `onState.getBlock().fallOn(...)`
    // (`Entity`) for the one block class that overrides it,
    // `TurtleEggBlock` (`TurtleEggBlock`, a 1/3 break roll that a
    // Zombie never triggers).
    if landed && landed_fall > 0.0 {
        turtle_egg_fall_on(server, eid, landed_fall);
        // `Block.fallOn` of the block under the feet (`getOnPosLegacy`, `Entity`): farmland's trample.
        // A mob's landing is handled in `mobs::mod` (its fall distance is zero here), so this runs once per landing.
        let feet = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or(pos);
        let on_pos = BlockPos::new(feet.x.floor() as i32, (feet.y - 0.2).floor() as i32, feet.z.floor() as i32);
        farmland_fall_on(server, level, on_pos, landed_fall, Lander::Entity(eid));
    }
    // `Entity.baseTick`'s leash pass (`Entity`) — every
    // `Leashable` entity (mobs, boats) runs `Leashable.tickLeash` here; the
    // pass early-returns for everything else.
    crate::leash::tick_leash(server, eid);
    if let Some(power) = minecart_fall_explode {
        explode_minecart_tnt(server, eid, power * power);
        return;
    }

    let aabb = entity_aabb(kind, pos);
    // `Entity.checkInsideBlocks`'s `isPrecise` (`Entity`):
    // `movedFar || deflatedBoundingBoxAtTarget.intersects(blockIntersection)`
    // — `movedFar` is the move segment longer than `Mth.square(0.9999900000002526)`
    // and the target box deflated by `9.999999747378752E-6`. The
    // scan below walks exactly that deflated box's cells, so the
    // intersection term holds for every visited cell.
    let moved_far = {
        let a = result.applied;
        a.x * a.x + a.y * a.y + a.z * a.z > 0.9999900000002526 * 0.9999900000002526
    };
    let deflated = Aabb::new(
        aabb.min_x + 1.0e-5,
        aabb.min_y + 1.0e-5,
        aabb.min_z + 1.0e-5,
        aabb.max_x - 1.0e-5,
        aabb.max_y - 1.0e-5,
        aabb.max_z - 1.0e-5,
    );
    let mut in_lava = false;
    let mut in_fire = false;
    let mut in_cactus = false;
    // `BlockState.entityInside` for the three `Portal` block classes
    // (`NetherPortalBlock`, `EndPortalBlock`,
    // `EndGatewayBlock`): collected here and consumed by
    // `entity_portal_tick` right after the scan, mirroring vanilla's
    // `InsideBlockEffectApplier` order (the effects run after the walk).
    let mut portal_cells: Vec<(beichen_player::PortalKind, BlockPos)> = Vec::new();
    let mut ravaged: Option<Vec<BlockPos>> = None;
    let mut lily_pads: Option<Vec<BlockPos>> = None;
    let is_boat = kind.is_boat();
    let mut powder: Vec<BlockPos> = Vec::new();
    let mut berries: Vec<BlockPos> = Vec::new();
    let mut webs: Vec<BlockPos> = Vec::new();
    let mut roses: Vec<BlockPos> = Vec::new();
    let mut strings: Vec<BlockPos> = Vec::new();
    let mut buttons: Vec<BlockPos> = Vec::new();
    let mut detectors: Vec<BlockPos> = Vec::new();
    let mut plates: Vec<BlockPos> = Vec::new();
    let mut hoppers: Vec<BlockPos> = Vec::new();
    let x0 = aabb.min_x.floor() as i32;
    let x1 = (aabb.max_x - 1.0e-7).floor() as i32;
    let y0 = aabb.min_y.floor() as i32;
    let y1 = (aabb.max_y - 1.0e-7).floor() as i32;
    let z0 = aabb.min_z.floor() as i32;
    let z1 = (aabb.max_z - 1.0e-7).floor() as i32;
    // `Entity.baseTick` clears `isInPowderSnow` ahead of the inside-block
    // scan; `PowderSnowBlock.entityInside` sets it again for this tick.
    // Later readers this tick (the freezing section below and the subclass
    // conversion trackers in `post_travel`) must see this tick's value, so
    // the clear lives here and not in the freezing section.
    if let Some(e) = server.entity_of_mut(eid) {
        e.is_in_powder_snow = false;
    }
    for x in x0..=x1 {
        for y in y0..=y1 {
            for z in z0..=z1 {
                let pos = BlockPos::new(x, y, z);
                let state = server.level(level).world.block_state(pos);
                match state.block().name() {
                    "minecraft:lava" => in_lava = true,
                    "minecraft:fire" | "minecraft:soul_fire" => in_fire = true,
                    "minecraft:cactus" => in_cactus = true,
                    // `BigDripleafBlock.entityInside`
                    // (`BigDripleafBlock`): a grounded entity
                    // standing on the leaf starts the tilt machine at
                    // UNSTABLE (`canEntityTilt`).
                    "minecraft:big_dripleaf" => {
                        let (feet_y, on_ground) = server
                            .entity_of(eid)
                            .map(|e| (e.feet_pos().y, e.on_ground))
                            .unwrap_or((0.0, false));
                        beichen_world::blocks::misc::big_dripleaf_entity_tilt(
                            &mut server.level_ctx(level),
                            BlockPos::new(x, y, z),
                            feet_y,
                            on_ground,
                        );
                    }
                    // `BubbleColumnBlock.entityInside` (`BubbleColumnBlock`).
                    "minecraft:bubble_column" => {
                        let cell = Aabb::new(
                            x as f64,
                            y as f64,
                            z as f64,
                            x as f64 + 1.0,
                            y as f64 + 1.0,
                            z as f64 + 1.0,
                        );
                        let is_precise = moved_far || deflated.intersects(&cell);
                        bubble_column_entity_inside(
                            server,
                            eid,
                            BlockPos::new(x, y, z),
                            is_precise,
                        );
                    }
                    // `HoneyBlock.entityInside` (`HoneyBlock`):
                    // the sticky slide (`isSlidingDown`/`doSlideMovement`,
                    // ).
                    "minecraft:honey_block" => {
                        honey_block_entity_inside(
                            server,
                            eid,
                            BlockPos::new(x, y, z),
                            aabb.max_x - aabb.min_x,
                        );
                    }
                    // `PowderSnowBlock.entityInside`
                    // (`PowderSnowBlock`) — the effects run
                    // after the scan (vanilla queues them through
                    // `InsideBlockEffectApplier.applyAndClear`,
                    // `InsideBlockEffectApplier`).
                    "minecraft:powder_snow" => {
                        powder.push(BlockPos::new(x, y, z));
                    }
                    // `SweetBerryBushBlock.entityInside`
                    // (`SweetBerryBushBlock`): collected for
                    // the post-scan stuck + thorn damage.
                    "minecraft:sweet_berry_bush" => {
                        berries.push(BlockPos::new(x, y, z));
                    }
                    // `BasePressurePlateBlock.entityInside` (`BasePressurePlateBlock:entityInside`): every pressure
                    // plate (wooden, stone, weighted) runs `checkPressed` after the scan, once it is unpowered.
                    n if beichen_world::blocks::misc::is_pressure_plate_name(n) => {
                        plates.push(BlockPos::new(x, y, z));
                    }
                    // `DetectorRailBlock.entityInside` (`DetectorRailBlock:entityInside`): an unpowered
                    // detector rail runs `checkPressed` after the scan.
                    "minecraft:detector_rail" => {
                        detectors.push(BlockPos::new(x, y, z));
                    }
                    // `HopperBlock.entityInside` (`HopperBlock`): an item entity
                    // inside the hopper block is pulled in after the scan.
                    "minecraft:hopper" => {
                        hoppers.push(BlockPos::new(x, y, z));
                    }
                    // `TripWireBlock.entityInside` (`TripWireBlock:entityInside`): checked
                    // after the scan, through the tripwire state machine.
                    "minecraft:tripwire" => {
                        strings.push(BlockPos::new(x, y, z));
                    }
                    // `ButtonBlock.entityInside` (`ButtonBlock:entityInside`): the arrow
                    // press, after the scan.
                    n if beichen_world::blocks::misc::button_arrow_activated(n) => {
                        buttons.push(BlockPos::new(x, y, z));
                    }
                    // `WebBlock.entityInside` (`WebBlock`): the
                    // cobweb `makeStuckInBlock` multiplier (WEAVING swaps
                    // the row).
                    "minecraft:cobweb" => {
                        webs.push(BlockPos::new(x, y, z));
                    }
                    // `WitherRoseBlock.entityInside`
                    // (`WitherRoseBlock`): a living entity that
                    // is not immune to the `wither` source gains the
                    // `WITHER` effect (`getBeeInteractionEffect`,
                    // 40 ticks) outside PEACEFUL.
                    "minecraft:wither_rose" => {
                        roses.push(BlockPos::new(x, y, z));
                    }
                    // `PitcherCropBlock.entityInside`
                    // (`PitcherCropBlock`): a ravager under
                    // `mobGriefing` destroys the crop — vanilla queues it
                    // through `InsideBlockEffectApplier` (applied after the
                    // scan), so the destroy runs below.
                    // `NetherPortalBlock.entityInside` /
                    // `EndPortalBlock.entityInside` /
                    // `EndGatewayBlock.entityInside`: the block only
                    // calls `entity.setAsInsidePortal(this, pos)`; the
                    // `canUsePortal` gate lives in `entity_portal_tick`. The
                    // shape test is vanilla's `getEntityInsideCollisionShape`
                    // (`Entity`), which runs before
                    // `entityInside` ever does.
                    "minecraft:nether_portal"
                    | "minecraft:end_portal"
                    | "minecraft:end_gateway" => {
                        // `state.getEntityInsideCollisionShape(...)` then
                        // `collidedWithShapeMovingFrom` (`Entity`):
                        // the block's shape, not the whole cell, decides.
                        if let Some((kind, shape)) =
                            crate::dimension::portal::portal_cell_shape(state, pos)
                            && shape.intersects(&aabb)
                        {
                            portal_cells.push((kind, pos));
                        }
                    }
                    "minecraft:pitcher_crop" => {
                        if kind.type_name() == "minecraft:ravager"
                            && beichen_world::gamerules::get_bool(
                                &server.core().gamerules,
                                beichen_world::gamerules::rules::MOB_GRIEFING,
                            )
                        {
                            ravaged
                                .get_or_insert_with(Vec::new)
                                .push(BlockPos::new(x, y, z));
                        }
                    }
                    "minecraft:lily_pad" => {
                        if is_boat {
                            lily_pads
                                .get_or_insert_with(Vec::new)
                                .push(BlockPos::new(x, y, z));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    // `Entity.baseTick` → `handlePortal` (`Entity`) — the
    // non-player half of the same per-tick portal sequence `players_tick`
    // runs for a player (`dimension::portal::portal_tick`). It runs where
    // vanilla runs it: inside `baseTick`, before this tick's block effects
    // land, with the portal cells the scan just found.
    crate::dimension::portal::entity_portal_tick(server, eid, &portal_cells);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    // `PitcherCropBlock.entityInside` (`PitcherCropBlock`):
    // `level.destroyBlock(pos, true, entity)` per overlapped crop cell.
    if let Some(cells) = ravaged {
        for p in cells {
            beichen_world::LevelAccess::destroy_block(
                &mut server.level_ctx(level),
                p,
                true,
                Some(eid),
            );
        }
    }
    // `WaterLilyBlock.entityInside`: boats destroy overlapped lily pads with drops.
    if let Some(cells) = lily_pads {
        let mut ctx = server.level_ctx(level);
        for p in cells {
            beichen_world::LevelAccess::destroy_block(&mut ctx, p, true, Some(eid));
        }
    }
    // `TripWireBlock.entityInside` → `checkPressed(level, pos, List.of(entity))` (`TripWireBlock`) only
    // presses for an entity that is not `isIgnoringBlockTriggers()`: bats, markers, marker armor stands,
    // displays, interactions and ominous item spawners never trip a string.
    if !strings.is_empty() && !server.entity_of(eid).is_some_and(|e| beichen_state::level::ignores_block_triggers(&e.data)) {
        for pos in strings {
            beichen_world::blocks::tripwire::string_entity_inside(&mut server.level_ctx(level), pos);
        }
    }
    for pos in buttons {
        beichen_world::blocks::misc::button_entity_inside(&mut server.level_ctx(level), pos);
    }
    for pos in detectors {
        beichen_world::blocks::rails::detector_entity_inside(&mut server.level_ctx(level), pos);
    }
    // `BasePressurePlateBlock.entityInside` (`BasePressurePlateBlock:entityInside`), in scan order. One level
    // context serves the whole scan instead of one per plate.
    if !plates.is_empty() {
        let mut ctx = server.level_ctx(level);
        for pos in plates {
            beichen_world::blocks::misc::pressure_plate_entity_inside(&mut ctx, pos, Some(eid));
        }
    }
    for pos in hoppers {
        crate::hopper::entity_inside(server, level, pos, eid, &aabb);
    }
    // `PowderSnowBlock.entityInside` (`PowderSnowBlock`).
    if !powder.is_empty() {
        powder_snow_entity_inside(server, eid, level, &powder);
    }
    // `SweetBerryBushBlock.entityInside` (`SweetBerryBushBlock`).
    if !berries.is_empty() {
        sweet_berry_entity_inside(server, eid, level, &berries);
    }
    // `WebBlock.entityInside` (`WebBlock`).
    if !webs.is_empty() {
        cobweb_entity_inside(server, eid, level, &webs);
    }
    // `WitherRoseBlock.entityInside` (`WitherRoseBlock`).
    if !roses.is_empty() {
        wither_rose_entity_inside(server, eid, level);
    }
    // `applyEffectsFromBlocks` (lavaIgnite/lavaHurt) runs during the move,
    // *after* `baseTick` cleared `firstTick`, so lava contact damages on the
    // entity's first ticked tick. Only the on-fire skip below uses the
    // `!firstTick`-gated `Entity.isInLava` (`Entity`).
    let in_lava_while_fire_ticks = !first_tick && in_lava;

    let fire_immune = server
        .entity_of(eid)
        .map(entity_fire_immune)
        .unwrap_or(true);

    // `Entity.baseTick` remaining-fire (`Entity`) runs *before*
    // the move-time block effects: 1 onFire every 20 ticks while not in lava.
    let remaining = server
        .entity_of(eid)
        .map(|e| e.remaining_fire_ticks)
        .unwrap_or(0);
    if remaining > 0 {
        if fire_immune {
            if let Some(e) = server.entity_of_mut(eid) {
                e.remaining_fire_ticks = 0;
            }
        } else if server.mob_in_rain( eid) {
            // `Entity.move`'s rain extinguish (`Entity`):
            // `if (isInRain()) clearFire();` — `isInRain` is `isRainingAt` at
            // the feet block OR at the bounding box's top cell
            // and the extinguish sound follows
            // .
            if let Some(e) = server.entity_of_mut(eid) {
                e.remaining_fire_ticks = 0;
            }
            mob_fire_extinguished_sound(server, eid);
        } else {
            if remaining % 20 == 0 && !in_lava_while_fire_ticks {
                hurt_by_environment(server, eid, "minecraft:on_fire", 1.0);
                if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
                    return;
                }
            }
            if let Some(e) = server.entity_of_mut(eid) {
                e.remaining_fire_ticks = remaining - 1;
            }
        }
    }
    // `Entity.applyEffectsFromBlocks` reads `wasOnFire = isOnFire()` (`Entity`)
    // after `baseTick` and before the collector's effects.
    let was_on_fire = server
        .entity_of(eid)
        .is_some_and(|e| e.remaining_fire_ticks > 0);

    // `LavaFluid.entityInside` (`LavaFluid`) runs for a lava cell the box crosses on a move above its surface
    // (`checkInsideBlocks` → `collidedWithFluid`, `Entity`), not for any lava cell the box
    // overlaps. An item replays the segment it last recorded (`item_lava_contact`): a resting skip reuses the last move.
    let lava_contact = if kind == EntityKind::Item {
        let segment = server.entity_of(eid).and_then(|e| e.item_last_move.as_deref().copied());
        mc_physics::fluid::item_lava_contact(&PhysicsWorld { world: &server.level(level).world }, aabb, pos, segment)
    } else {
        mc_physics::fluid::lava_contact_moving(
            &PhysicsWorld { world: &server.level(level).world },
            aabb,
            Vec3::new(pos.x - result.applied.x, pos.y - result.applied.y, pos.z - result.applied.z),
            pos,
        )
    };
    if lava_contact && !fire_immune {
        // `Entity.lavaIgnite` (`Entity`): 15 seconds.
        if let Some(e) = server.entity_of_mut(eid) {
            if e.remaining_fire_ticks < 300 {
                e.remaining_fire_ticks = 300;
            }
        }
        // `Entity.lavaHurt` (`Entity`): 4 lava damage.
        hurt_by_environment(server, eid, "minecraft:lava", 4.0);
        if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
            return;
        }
    }
    if in_fire && !fire_immune {
        // `BaseFireBlock.fireIgnite` (`BaseFireBlock`): 8 seconds.
        if let Some(e) = server.entity_of_mut(eid) {
            if e.remaining_fire_ticks < 160 {
                e.remaining_fire_ticks = 160;
            }
        }
        hurt_by_environment(server, eid, "minecraft:in_fire", 1.0);
        if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
            return;
        }
    }
    // `WaterFluid.entityInside` (`WaterFluid`) and `LayeredCauldronBlock.entityInside`
    // (`LayeredCauldronBlock`) → `EXTINGUISH` (`InsideBlockEffectType`) → `clearFire`
    // (`Entity`): any water the box touches, or a water or powder-snow cauldron cell it reaches. A burning
    // entity in such a cauldron lowers its fill level first. The collector applies it after the lava and fire ignites
    // (enum order, `InsideBlockEffectType`).
    let burning = server.entity_of(eid).is_some_and(|e| e.remaining_fire_ticks > 0);
    let in_cauldron = crate::cauldron::layered_cauldron_inside(server, level, aabb, burning);
    if burning
        && (in_cauldron
            || mc_physics::is_in_water(
                aabb,
                &PhysicsWorld {
                    world: &server.level(level).world,
                },
            ))
        && let Some(e) = server.entity_of_mut(eid)
    {
        e.remaining_fire_ticks = e.remaining_fire_ticks.min(0);
    }
    // `Entity.applyEffectsFromBlocks` (`Entity`): `wasOnFire && !isOnFire()`
    // plays the extinguish sound.
    if was_on_fire
        && server
            .entity_of(eid)
            .is_some_and(|e| e.remaining_fire_ticks <= 0)
    {
        mob_fire_extinguished_sound(server, eid);
    }
    // `Entity.baseTick`'s `setSharedFlagOnFire` (`Entity`) for the
    // fire state this tick set: index 0 goes out only when bit 0 changed.
    sync_on_fire_flag(server, eid);
    if in_cactus {
        hurt_by_environment(server, eid, "minecraft:cactus", 1.0);
    }
    // `MagmaBlock.stepOn` (`MagmaBlock`) over
    // `applyEffectsFromBlocks` (`Entity`): a grounded living
    // entity over `getOnPosLegacy()`'s cell (`getOnPos(0.2F)`
    // = feet - 0.2) takes 1.0 `hot_floor` damage unless it is
    // `isSteppingCarefully` (`Entity.isShiftKeyDown`, — mobs
    // never shift). `instanceof LivingEntity` gates the target; the
    // fire-immune skip is vanilla `Entity.isInvulnerableTo` (`hot_floor` is
    // `#minecraft:is_fire`).
    if result.on_ground
        && matches!(kind, EntityKind::Mob(_) | EntityKind::EnderDragon)
        && !fire_immune
    {
        let (fx, fy, fz) = server
            .entity_of(eid)
            .map(|e| (e.pos.x, e.feet_pos().y, e.pos.z))
            .unwrap_or((0.0, 0.0, 0.0));
        let on_pos = BlockPos::new(
            fx.floor() as i32,
            (fy - 0.2).floor() as i32,
            fz.floor() as i32,
        );
        if server.level(level).world.block_state(on_pos).block().name() == "minecraft:magma_block" {
            hurt_by_environment(server, eid, "minecraft:hot_floor", 1.0);
            if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
                return;
            }
        }
    }
    // `LivingEntity.aiStep`'s freezing section (`LivingEntity`)
    // — living entities only (the section lives in `aiStep`).
    if matches!(
        kind,
        EntityKind::Mob(_)
            | EntityKind::ArmorStand
            | EntityKind::Mannequin
            | EntityKind::EnderDragon
    ) {
        freeze_tick_non_player(server, eid);
    }
}

/// `Entity.playEntityOnFireExtinguishedSound` (`Entity`) for a
/// store mob: `getSoundSource()` at the feet (`Monster` is HOSTILE,
/// `Monster`; the base `Entity` is NEUTRAL, `Entity`),
/// volume 0.7, pitch `1.6 + (rand - rand) * 0.4` on the mob's own random.
pub(super) fn mob_fire_extinguished_sound(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else {
        return;
    };
    let pos = e.feet_pos();
    let source = entity_sound_source(server, eid);
    let pitch = match server.entity_random(eid) {
        Some(rng) => mc_rules::projectile::extinguish_pitch(rng),
        None => 1.6,
    };
    // The pitch draw above runs first, so a skipped sound still advances the entity's stream as vanilla does.
    if let Some(level) = server.tracked_entity_level(eid) {
        broadcast_sound(
            server,
            level,
            "minecraft:entity.generic.extinguish_fire",
            pos,
            source,
            0.7,
            pitch,
        );
    }
}

/// `Entity.baseTick`'s `setSharedFlagOnFire(remainingFireTicks > 0)`
/// (`Entity`) for a store entity. `SynchedEntityData.set` queues the
/// base byte only when bit 0 changes, so index 0 goes out only when the bit differs
/// from the last one queued (`fire_bit_sent`). Players sync in `health::tick_env`.
pub fn sync_on_fire_flag(server: &mut beichen_state::ServerState, eid: i32) {
    let (fire, mob, sent) = match server.entity_of(eid) {
        Some(e) => (
            e.remaining_fire_ticks > 0,
            matches!(e.data, EntData::Mob(_)),
            e.fire_bit_sent,
        ),
        None => return,
    };
    if fire == sent {
        return;
    }
    if mob {
        server.push_mob_shared_flags_meta( eid);
        return;
    }
    // The base slot 0 is `base_meta`'s on-fire byte for every non-mob kind
    // (`store.rs` `base_meta`); only that slot is built.
    let Some(e) = server.entity_of_mut(eid) else {
        return;
    };
    if let Some(value) = e.meta_value_at(0) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(0, value));
    }
    e.fire_bit_sent = fire;
}

/// `TurtleEggBlock.fallOn` (`TurtleEggBlock`) from the generic
/// landing path: the block under the feet rolls 1/3 to break an egg. Gated on
/// `canDestroyEgg`: a Turtle/Bat never breaks one, any other
/// living mob needs `mobGriefing`.
pub(super) fn turtle_egg_fall_on(server: &mut beichen_state::ServerState, eid: i32, fall_distance: f64) {
    if fall_distance <= 0.0 {
        return;
    }
    let Some(e) = server.entity_of(eid) else {
        return;
    };
    let level = e.level;
    let feet = e.feet_pos();
    let on_pos = BlockPos::new(
        feet.x.floor() as i32,
        (feet.y - 0.2).floor() as i32,
        feet.z.floor() as i32,
    );
    let state = server.level(level).world.block_state(on_pos);
    if state.block().name() != "minecraft:turtle_egg" {
        return;
    }
    let breaker = match e.kind {
        EntityKind::Mob(_) => {
            let name = e.kind.type_name();
            if matches!(name, "minecraft:turtle" | "minecraft:bat") {
                return;
            }
            beichen_world::blocks::turtle_egg::EggBreaker::Living {
                zombie: name == "minecraft:zombie",
            }
        }
        _ => return,
    };
    beichen_world::blocks::turtle_egg::fall_on(&mut server.level_ctx(level), on_pos, state, breaker);
}

/// The entity that lands on farmland (`FarmlandBlock.fallOn`): a player, or a store entity (a mob or armor stand is living).
#[derive(Clone, Copy, Debug)]
pub enum Lander {
    Player(i32),
    Entity(i32),
}

/// `FarmlandBlock.fallOn` (`FarmlandBlock`) for `lander` landing with `fall_distance` on `pos`, before its
/// `causeFallDamage`. Vanilla draws the trample roll on every `fallOn` in a server level, whatever the entity, so the
/// landing paths call this for every landing on farmland; [`mc_rules::fall::farmland_trampled`] decides.
pub fn farmland_fall_on(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, fall_distance: f64, lander: Lander) {
    use beichen_world::LevelAccess as _;
    if server.level(level).world.block_state(pos).block().name() != "minecraft:farmland" {
        return;
    }
    let roll = server.level_ctx(level).world_ticks_mut().random.next_float();
    let (eid, living, can_trample, width, height) = match lander {
        Lander::Player(eid) => {
            let Some(p) = server.players().players.get(&eid) else { return };
            // `Player` dimensions: 0.6 wide, 1.8 tall, 1.5 while crouching (`Player`, `Pose.CROUCHING`).
            let height = if p.is_crouching() { 1.5 } else { 1.8 };
            let protected = under_spawn_protection(server, level, pos, eid);
            (eid, true, !protected, 0.6_f32, height)
        }
        Lander::Entity(eid) => {
            let Some(e) = server.entity_of(eid) else { return };
            let (w, h) = match &e.data {
                EntData::Mob(m) => m.dims(),
                _ => e.kind.dims(),
            };
            let griefing = beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::MOB_GRIEFING);
            (eid, e.data.is_living(), griefing, w, h)
        }
    };
    if mc_rules::fall::farmland_trampled(roll, fall_distance, living, can_trample, width, height) {
        turn_to_base_block(server, level, pos, eid);
    }
}

/// `FarmlandBlock.turnToBaseBlock` (`FarmlandBlock`): `Block.pushEntitiesUp` (`Block`), the block
/// change to dirt (`setBlockAndUpdate`, flags 3), then `gameEvent(BLOCK_CHANGE, pos, Context.of(source, newState))`.
pub(super) fn turn_to_base_block(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, source: i32) {
    use beichen_world::LevelAccess as _;
    push_entities_up_from_farmland(server, level, pos);
    let dirt = mc_data::block::Block::from_name("minecraft:dirt")
        .expect("minecraft:dirt is in the block table")
        .default_state();
    let flags = beichen_world::update::flags::UPDATE_NEIGHBORS | beichen_world::update::flags::UPDATE_CLIENTS;
    let mut ctx = server.level_ctx(level);
    ctx.set_block(pos, dirt, flags);
    ctx.game_event(
        beichen_world::game_event::GameEvent::BLOCK_CHANGE,
        Vec3::new(f64::from(pos.x) + 0.5, f64::from(pos.y) + 0.5, f64::from(pos.z) + 0.5),
        beichen_world::game_event::GameEventCtx::of(Some(source), Some(dirt)),
    );
}

/// `Block.pushEntitiesUp` (`Block`) for the farmland → dirt change. The shape difference is the top 1/16 of
/// the block (`FarmlandBlock`: `Block.column(16, 0, 15)` against a full dirt cube). Every entity whose box meets
/// that slab's bounds is teleported up by `1 + offset`, `offset` being `Shapes.collide(Y, box.move(0, 1, 0), slab, -1)`:
/// its feet end on the slab top, `pos.y + 1`, and an entity already above it stays.
pub(super) fn push_entities_up_from_farmland(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let (x0, x1) = (f64::from(pos.x), f64::from(pos.x) + 1.0);
    let (z0, z1) = (f64::from(pos.z), f64::from(pos.z) + 1.0);
    let (y0, y1) = (f64::from(pos.y) + 15.0 / 16.0, f64::from(pos.y) + 1.0);
    let meets = |b: &mc_data::math::Aabb| b.min_x < x1 && b.max_x > x0 && b.min_y < y1 && b.max_y > y0 && b.min_z < z1 && b.max_z > z0;
    let lift = |feet: f64| if feet >= f64::from(pos.y) { f64::from(pos.y) + 1.0 - feet } else { 1.0 };
    let mut players = Vec::new();
    for (&eid, p) in server.players().players.iter() {
        if server.player_level(eid) == level {
            let b = crate::piston_entities::player_box(p.pos);
            if meets(&b) {
                players.push((eid, lift(b.min_y)));
            }
        }
    }
    for (eid, dy) in players {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.pos.y += dy;
        }
    }
    let mut mobs = Vec::new();
    for e in server.level(level).entities.iter() {
        let b = crate::piston_entities::store_box(e);
        if meets(&b) {
            mobs.push((e.eid, lift(b.min_y)));
        }
    }
    for (eid, dy) in mobs {
        if let Some(e) = server.entity_of_mut(eid) {
            e.pos.y += dy;
        }
    }
}

/// `MinecraftServer.isUnderSpawnProtection` on a dedicated server (`DedicatedServer`): the respawn
/// dimension only, an op list that is not empty, a player who is not on it, a positive `spawn-protection` radius, and a
/// Chebyshev distance from the spawn no greater than the radius.
pub(super) fn under_spawn_protection(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos, eid: i32) -> bool {
    if level != LevelId::OVERWORLD || server.core().ops.ops.is_empty() {
        return false;
    }
    let Some(p) = server.players().players.get(&eid) else { return false };
    if server.core().ops.level_of(&p.identity.uuid, &p.identity.name) > 0 {
        return false;
    }
    let radius = server.core().knobs.server.spawn_protection;
    if radius <= 0 {
        return false;
    }
    let spawn = server.level(level).world.level_dat.spawn;
    (pos.x - spawn.x).abs().max((pos.z - spawn.z).abs()) <= radius
}

/// `PowderSnowBlock.entityInside` (`PowderSnowBlock`) over the
/// `InsideBlockEffectApplier` step collector
/// (`InsideBlockEffectApplier`): per overlapped cell one
/// `runBefore(EXTINGUISH, …)` destroy check, then the *deduplicated*
/// `FREEZE` and `EXTINGUISH` effects (`InsideBlockEffectType`,
/// applied in enum order).
pub(super) fn powder_snow_entity_inside(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, cells: &[BlockPos]) {
    let (type_name, is_living, on_fire, feet) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        (
            e.kind.type_name(),
            matches!(
                e.kind,
                EntityKind::Mob(_)
                    | EntityKind::ArmorStand
                    | EntityKind::Mannequin
                    | EntityKind::EnderDragon
            ),
            e.remaining_fire_ticks > 0,
            e.feet_pos(),
        )
    };
    // `Entity.getInBlockState` (`Entity`): the block at the
    // entity's `blockPosition()` (the feet cell).
    let feet_cell = BlockPos::new(
        feet.x.floor() as i32,
        feet.y.floor() as i32,
        feet.z.floor() as i32,
    );
    let in_block_powder = server
        .level(level)
        .world
        .block_state(feet_cell)
        .block()
        .name()
        == "minecraft:powder_snow";
    // `Entity.makeStuckInBlock` (`Entity`): `resetFallDistance`
    // plus the `stuckSpeedMultiplier` consumed by the next `Entity.move`
    // (`Entity`). The gate is
    // `!(entity instanceof LivingEntity) || entity.getInBlockState().is(this)`
    // (`PowderSnowBlock`); `stuck_modifiers` is the shared
    // `entityInside` multiplier table.
    if let Some(mult) = mc_physics::stuck_modifiers(
        server.level(level).world.block_state(cells[0]),
        false,
        !is_living || in_block_powder,
    ) {
        if let Some(e) = server.entity_of_mut(eid) {
            e.fall_distance = 0.0;
            e.stuck_speed_multiplier = mult;
        }
    }
    // `runBefore(EXTINGUISH, …)` (`PowderSnowBlock`): a burning
    // entity destroys each overlapped powder snow cell
    // (`level.destroyBlock(pos, false)` — no drops) when `MOB_GRIEFING` is
    // on; the `instanceof Player` escape hatch and `Entity.mayInteract`
    // (base `true`, `Entity`) are player-side.
    if on_fire
        && beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::MOB_GRIEFING,
        )
    {
        for p in cells {
            beichen_world::LevelAccess::destroy_block(
                &mut server.level_ctx(level),
                *p,
                false,
                None,
            );
        }
    }
    let can_freeze = entity_can_freeze(&type_name)
        && !server.entity_of(eid).is_some_and(|e| match &e.data {
            EntData::Mob(m) => {
                beichen_state::entity_util::has_freeze_immune_wearable(&m.living.equipment)
            }
            _ => false,
        });
    // `InsideBlockEffectType.FREEZE` (`InsideBlockEffectType`):
    // `setIsInPowderSnow(true)` plus one tick of buildup while `canFreeze`
    // (`Math.min(getTicksRequiredToFreeze(), … + 1)`).
    if let Some(e) = server.entity_of_mut(eid) {
        e.is_in_powder_snow = true;
        if can_freeze {
            e.ticks_frozen = (e.ticks_frozen + 1).min(BASE_TICKS_REQUIRED_TO_FREEZE);
        }
        // `InsideBlockEffectType.EXTINGUISH` = `Entity.clearFire`.
        e.remaining_fire_ticks = 0;
    }
}

/// `SweetBerryBushBlock.entityInside` (`SweetBerryBushBlock`)
/// for non-players: a living non-fox/non-bee entity sticks
/// (`makeStuckInBlock(0.8, 0.75, 0.8)`, `Entity` — the shared
/// `stuck_modifiers` row) and takes 1.0 `sweet_berry_bush` damage while
/// moving (`|dx| >= 0.003 || |dz| >= 0.003`) inside a bush of
/// `AGE != 0`. The per-tick movement proxy is `Entity.vel` (the mob travel
/// delta — same convention as the honey slide).
pub(super) fn sweet_berry_entity_inside(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, cells: &[BlockPos]) {
    let (type_name, is_living, vel, age) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        let living = matches!(
            e.kind,
            EntityKind::Mob(_)
                | EntityKind::ArmorStand
                | EntityKind::Mannequin
                | EntityKind::EnderDragon
        );
        let age = server
            .level(level)
            .world
            .block_state(cells[0])
            .property("age")
            .and_then(|a| a.parse::<u32>().ok())
            .unwrap_or(0);
        (e.kind.type_name(), living, e.vel, age)
    };
    // `entity instanceof LivingEntity && !entity.is(EntityTypes.FOX) &&
    // !entity.is(EntityTypes.BEE)`.
    if !is_living || matches!(type_name, "minecraft:fox" | "minecraft:bee") {
        return;
    }
    // `entity.makeStuckInBlock(state, (0.8, 0.75, 0.8))`.
    if let Some(mult) =
        mc_physics::stuck_modifiers(server.level(level).world.block_state(cells[0]), false, true)
    {
        if let Some(e) = server.entity_of_mut(eid) {
            e.fall_distance = 0.0;
            e.stuck_speed_multiplier = mult;
        }
    }
    // `state.getValue(AGE) != 0` + the movement threshold.
    if age == 0 || (vel.x.abs() < 0.003000000026077032 && vel.z.abs() < 0.003000000026077032) {
        return;
    }
    if vel.x * vel.x + vel.z * vel.z <= 0.0 {
        return;
    }
    hurt_by_environment(server, eid, "minecraft:sweet_berry_bush", 1.0);
}

/// `WebBlock.entityInside` (`WebBlock`) for non-players:
/// `entity.makeStuckInBlock(state, (0.25, 0.05, 0.25))` — `(0.5, 0.25, 0.5)`
/// for a living entity under the `WEAVING` effect (`MobEffects.WEAVING`).
/// No other effect: the multiplier and its `resetFallDistance`
/// (`Entity`) are the whole class.
pub(super) fn cobweb_entity_inside(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, cells: &[BlockPos]) {
    let weaving = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        match &e.data {
            // `Spider.makeStuckInBlock`: spiders and cave spiders are immune to cobwebs.
            EntData::Mob(m)
                if matches!(m.variant, MobVariant::Spider { .. } | MobVariant::CaveSpider { .. }) =>
            {
                return;
            }
            // Flying projectiles bypass cobweb slowdown in vanilla (empty collider shape, no `Entity.move`).
            EntData::Arrow { .. }
            | EntData::Trident { .. }
            | EntData::Throwable { .. }
            | EntData::Firework { .. }
            | EntData::LlamaSpit { .. } => return,
            EntData::Mob(m) => m
                .living
                .effects
                .contains_key(&beichen_combat::health::effect_id("minecraft:weaving")),
            _ => false,
        }
    };
    if let Some(mult) = mc_physics::stuck_modifiers(
        server.level(level).world.block_state(cells[0]),
        weaving,
        true,
    ) {
        if let Some(e) = server.entity_of_mut(eid) {
            e.fall_distance = 0.0;
            e.stuck_speed_multiplier = mult;
        }
    }
}

/// `WitherRoseBlock.entityInside` (`WitherRoseBlock`) for
/// non-players: outside PEACEFUL a living entity gains
/// `getBeeInteractionEffect` ( = the `WITHER` effect for 40 ticks)
/// unless it is immune to the `wither` source (`isInvulnerableTo` — the
/// wither boss; `apply_effect_mob`'s `canBeAffected` covers the rest).
pub(super) fn wither_rose_entity_inside(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    if server.core().config.difficulty == "peaceful" {
        return;
    }
    let (is_living, type_name) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        (
            matches!(
                e.kind,
                EntityKind::Mob(_)
                    | EntityKind::ArmorStand
                    | EntityKind::Mannequin
                    | EntityKind::EnderDragon
            ),
            e.kind.type_name(),
        )
    };
    if !is_living || type_name == "minecraft:wither" {
        return;
    }
    let _ = level;
    let effect =
        mc_rules::effects::MobEffect::from_name("minecraft:wither").expect("wither effect");
    server.apply_effect_mob(
        eid,
        mc_rules::effects::MobEffectInstance::new(effect, 40),
    );
}

/// `BASE_TICKS_REQUIRED_TO_FREEZE` (`Entity`).
pub const BASE_TICKS_REQUIRED_TO_FREEZE: i32 = 140;

/// `Entity.canFreeze` (`Entity`): not in
/// `freeze_immune_entity_types`. `LivingEntity.canFreeze`
/// (`LivingEntity`) adds the spectator and
/// `freeze_immune_wearables` gates on top for players
/// (`health::player_can_freeze`).
pub fn entity_can_freeze(type_name: &str) -> bool {
    let id = mc_data::registry::protocol_id("minecraft:entity_type", type_name).unwrap_or(0) as u16;
    !mc_data::tags::contains("minecraft:entity_type", "immune_to_freezing", id)
}

/// The `LivingEntity.aiStep` freezing math (`LivingEntity`):
/// thaw 2 per tick while `!isInPowderSnow || !canFreeze`, and "take 1.0
/// `freeze` damage now" every `FREEZE_HURT_FREQUENCY` (40, `Entity`)
/// ticks while `isFullyFrozen` (`ticksFrozen >= BASE_TICKS_REQUIRED_TO_FREEZE`,
/// `Entity`) and `canFreeze`.
pub fn freezing_step(
    ticks_frozen: i32,
    in_powder_snow: bool,
    can_freeze: bool,
    tick_count: i32,
) -> (i32, bool) {
    let mut ticks = ticks_frozen;
    if !in_powder_snow || !can_freeze {
        ticks = (ticks - 2).max(0);
    }
    let hurt = tick_count % 40 == 0 && ticks >= BASE_TICKS_REQUIRED_TO_FREEZE && can_freeze;
    (ticks, hurt)
}

/// The non-player `LivingEntity.aiStep` freezing section
/// (`LivingEntity`): the `isInPowderSnow` flag is this
/// tick's scan result; it is cleared at the top of the next
/// `Entity.baseTick` scan (`Entity`), not here, so subclass tick
/// trackers running later this tick still read this tick's value.
pub(super) fn freeze_tick_non_player(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let freezing = match &e.data {
        EntData::Mob(m) => m.living.effects.get(&mc_rules::effects::FREEZING),
        _ => None,
    };
    if e.ticks_frozen == 0 && !e.is_in_powder_snow && freezing.is_none() {
        return;
    }
    let can_freeze = entity_can_freeze(e.kind.type_name())
        && !match &e.data {
            EntData::Mob(m) => {
                beichen_state::entity_util::has_freeze_immune_wearable(&m.living.equipment)
            }
            _ => false,
        };
    let (ticks, hurt) = beichen_state::entity_util::mob_freezing_step(
        e.ticks_frozen, e.is_in_powder_snow, can_freeze, e.tick_count(), freezing,
    );
    let changed = e.ticks_frozen != ticks;
    if let Some(e) = server.entity_of_mut(eid) {
        e.ticks_frozen = ticks;
        if changed {
            // The `ticks frozen` synched value (`Entity`, id 7).
            e.push_meta(EntityDataItem::new(7, EntityDataValue::Int(ticks)));
        }
    }
    if hurt {
        hurt_by_environment(server, eid, "minecraft:freeze", 1.0);
    }
}

/// `HoneyBlock.entityInside` (`HoneyBlock`): an entity sliding
/// down the side of the honey column (`isSlidingDown`) gets
/// `doSlideMovement` (the delta-movement throttle) and
/// `resetFallDistance`. `maybeDoSlideEffects` plays
/// `block.honey_block.slide` on a 1/5 `Level.getRandom()` roll for living
/// entities, minecarts, primed TNT and boats (`doesEntityDoHoneyBlock
/// SlideEffects`). `maybeDoSlideAchievement` (
/// `CriteriaTriggers.HONEY_BLOCK_SLIDE`) is an advancement trigger — not
/// modelled; `broadcastEntityEvent` 53/54 are client-side particle cues.
pub(super) fn honey_block_entity_inside(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos, bb_width: f64) {
    let level = server.entity_level(eid);
    let (feet_y, x, z, on_ground, vel, effects) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        (
            e.feet_pos().y,
            e.pos.x,
            e.pos.z,
            e.on_ground,
            e.vel,
            matches!(
                e.data,
                EntData::Mob(_)
                    | EntData::Minecart(_)
                    | EntData::MinecartTnt { .. }
                    | EntData::Tnt { .. }
                    | EntData::Boat(_)
            ),
        )
    };
    if !beichen_world::blocks::misc::honey_is_sliding_down(
        pos, feet_y, x, z, on_ground, vel.y, bb_width,
    ) {
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel = beichen_world::blocks::misc::honey_slide_velocity(vel);
        // `entity.resetFallDistance()` (`HoneyBlock`).
        e.fall_distance = 0.0;
    }
    if !effects {
        return;
    }
    // `random.nextInt(5) == 0` off `Level.getRandom()`.
    if server.level_mut(level).world_ticks.random.next_int_bound(5) != 0 {
        return;
    }
    if let Some(at) = server.entity_of(eid).map(|e| e.pos) {
        broadcast_sound(server, level, "minecraft:block.honey_block.slide", at, SoundSource::Neutral, 1.0, 1.0);
    }
}

/// `Entity.isInLava` (`Entity`) for a store entity: the fluid AABB test over the
/// entity's own box. `ServerPlayer.trackEnteredOrExitedLavaOnVehicle` reads it on the ridden
/// vehicle (`ServerPlayer`).
pub fn entity_in_lava(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else {
        return false;
    };
    let (w, h) = e.kind.dims();
    let aabb = mc_data::math::Aabb::new(
        e.pos.x - w as f64 / 2.0,
        e.pos.y - h as f64 / 2.0,
        e.pos.z - w as f64 / 2.0,
        e.pos.x + w as f64 / 2.0,
        e.pos.y + h as f64 / 2.0,
        e.pos.z + w as f64 / 2.0,
    );
    let world = &server.level(e.level).world;
    mc_physics::is_in_lava(aabb, &PhysicsWorld { world })
}

/// `BubbleColumnBlock.entityInside` (`BubbleColumnBlock`): the
/// `isPrecise` gate, then `onAboveBubbleColumn` when the cell above has no
/// collision shape and no fluid (`nothingAbove`), else
/// `onInsideBubbleColumn`.
pub(super) fn bubble_column_entity_inside(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos, is_precise: bool) {
    if !is_precise {
        return;
    }
    let level = server.entity_level(eid);
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    let above_state = server.level(level).world.block_state(above);
    // `stateAbove.getCollisionShape(level, pos).isEmpty() && stateAbove
    // .getFluidState().isEmpty()` (`BubbleColumnBlock`) — the
    // generated per-state collision AABBs and the fluid table.
    let nothing_above =
        above_state.collision_shape().is_empty() && !above_state.physics().has_fluid;
    let drag_down = server.level(level).world.block_state(pos).property("drag") == Some("true");
    if nothing_above {
        // `AbstractBoat.onAboveBubbleColumn` (`AbstractBoat`)
        // overrides the shared handler: it arms the 60-tick `bubbleTime`
        // countdown that `tickBubbleColumn` later turns into the 2.7 (player
        // aboard) / 0.6 launch or the -0.7 drag-down + eject, and does NOT
        // apply the generic velocity bump. Without this the boat's
        // `bubble_time` was never armed, so a soul-sand column did nothing to
        // a boat.
        let is_boat = server
            .entity_of(eid)
            .map(|e| e.kind.is_boat())
            .unwrap_or(false);
        if is_boat {
            crate::vehicle::boat::on_above_bubble_column(server, eid, drag_down);
        } else {
            // `Entity.handleOnAboveBubbleColumn` (26.3 `Entity`): the
            // y rewrite runs only when `canSimulateMovement()`.
            if can_simulate_movement(server, eid) {
                if let Some(e) = server.entity_of_mut(eid) {
                    let y = above_bubble_column_y(e.vel.y, drag_down);
                    e.vel = Vec3::new(e.vel.x, y, e.vel.z);
                }
            }
            send_bubble_column_particles(server, level, pos);
        }
    } else {
        // `Entity.handleOnInsideBubbleColumn` (26.3 `Entity`) and the
        // `resetFallDistance` that follows it. The y rewrite is gated by
        // `canSimulateMovement()` the same way.
        let simulate = can_simulate_movement(server, eid);
        if let Some(e) = server.entity_of_mut(eid) {
            if simulate {
                let y = inside_bubble_column_y(e.vel.y, drag_down);
                e.vel = Vec3::new(e.vel.x, y, e.vel.z);
            }
            e.fall_distance = 0.0;
        }
    }
}

/// `Entity.handleOnAboveBubbleColumn`'s y-motion rewrite
/// (`Entity`) — shared with the player path.
pub fn above_bubble_column_y(y: f64, drag_down: bool) -> f64 {
    if drag_down {
        (y - 0.03).max(-0.9)
    } else {
        (y + 0.1).min(1.8)
    }
}

/// `Entity.handleOnInsideBubbleColumn`'s y-motion rewrite
/// (`Entity`) — shared with the player path.
pub fn inside_bubble_column_y(y: f64, drag_down: bool) -> f64 {
    if drag_down {
        (y - 0.03).max(-0.3)
    } else {
        (y + 0.06).min(0.7)
    }
}

/// `Entity.canSimulateMovement` on the server (26.3 `Entity`):
/// false only when a player controls the entity as its controlling passenger
/// (`Player.isClientAuthoritative`, `Player`). The rider rule
/// per type mirrors the `travel_rodden` dispatch in `mobs/mod.rs`. A boat keeps
/// the default `AUTHORITATIVE_SIDE` (no override), and its controlling passenger
/// is the first passenger when that passenger is a player
/// (`AbstractBoat`). Projectiles, XP orbs, falling blocks and
/// players keep simulating.
pub fn can_simulate_movement(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else {
        return true;
    };
    if matches!(e.data, EntData::Boat(_)) {
        return !e
            .passengers
            .first()
            .is_some_and(|p| server.players().players.contains_key(p));
    }
    let rider = match e.kind.type_name() {
        "minecraft:horse"
        | "minecraft:donkey"
        | "minecraft:mule"
        | "minecraft:skeleton_horse"
        | "minecraft:zombie_horse"
        | "minecraft:llama"
        | "minecraft:trader_llama"
        | "minecraft:camel"
        | "minecraft:camel_husk"
        | "minecraft:pig"
        | "minecraft:strider" => server.controlling_mob_player(eid),
        _ => None,
    };
    rider.is_none()
}

/// `Entity.sendBubbleColumnParticles` (`Entity`): two rounds
/// of one SPLASH and one BUBBLE at the top of the column cell.
pub fn send_bubble_column_particles(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) {
    for _ in 0..2 {
        let mut rng = server.game_rng();
        for (particle, dist, speed) in [
            ("minecraft:splash", Vec3::new(0.0, 0.0, 0.0), 1.0),
            ("minecraft:bubble", Vec3::new(0.0, 0.01, 0.0), 0.2),
        ] {
            let at = Vec3::new(
                pos.x as f64 + rng.next_f64(),
                pos.y as f64 + 1.0,
                pos.z as f64 + rng.next_f64(),
            );
            beichen_combat::fishing::send_particles(server, level, particle, at, 1, dist, speed);
        }
    }
}

/// `Projectile.hitTargetOrDeflectSelf` (`Projectile`):
/// an actual non-deflected collision, before the per-kind hit mutates/removes it.
pub fn notify_projectile_impact(server: &mut beichen_state::ServerState, eid: i32, entity: Option<i32>, block: Option<BlockPos>) {
    beichen_state::replay::actions::projectile(server, eid, false, entity, block);
    if !server.listens(beichen_state::hooks::EventKind::ProjectileImpact) {
        return;
    }
    let Some(projectile) = server.entity_of(eid) else { return };
    let owner = projectile.owner;
    let mut game = server.take_game_slot();
    if let Some(game) = game.as_mut() {
        game.on_projectile_impact(server.as_host_ops_mut(), eid, owner, entity, block);
    }
    let _ = server.swap_game_slot(game);
}

/// `Projectile.onHit`'s `PROJECTILE_LAND` pair (`Projectile`):
/// the ENTITY arm posts at `hitResult.getLocation()` with `Context.of(this,
/// null)` — the port posts at the projectile position at impact
/// (the exact `EntityHitResult` point is not threaded into the per-kind
/// hit fns) — and the BLOCK arm at `target` with `Context.of(this,
/// getBlockState(target))`.
pub fn projectile_land(server: &mut beichen_state::ServerState, eid: i32, entity: Option<i32>, block: Option<BlockPos>) {
    notify_projectile_impact(server, eid, entity, block);
    let level = server.entity_level(eid);
    let at = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
    use beichen_world::LevelAccess as _;
    match block {
        Some(b) => {
            let st = server.level(level).world.block_state(b);
            server.level_ctx(level).game_event_at(
                beichen_world::game_event::GameEvent::PROJECTILE_LAND,
                b,
                beichen_world::game_event::GameEventCtx::of(Some(eid), Some(st)),
            );
        }
        None => {
            server.level_ctx(level).game_event(
                beichen_world::game_event::GameEvent::PROJECTILE_LAND,
                at,
                beichen_world::game_event::GameEventCtx::of(Some(eid), None),
            );
        }
    }
}

pub fn hurt_by_environment(server: &mut beichen_state::ServerState, eid: i32, ty: &str, amount: f32) {
    let src = mk_env_source(ty);
    let kind = match server.entity_of(eid) {
        Some(e) => e.kind,
        None => return,
    };
    match kind {
        EntityKind::Item => {
            let _ = hurt_item_entity(server, eid, &src, None, amount);
        }
        EntityKind::ExperienceOrb => {
            let _ = hurt_orb_entity(server, eid, &src, amount);
        }
        EntityKind::TntMinecart => {
            hurt_minecart_tnt(server, eid, &src, None, None);
        }
        // `VehicleEntity.hurtServer` for boats/carts (lava/fire/cactus).
        EntityKind::Boat(_) => {
            crate::vehicle::boat::hurt_boat(server, eid, amount, false);
        }
        EntityKind::Minecart(_) => {
            crate::vehicle::minecart::hurt_minecart(server, eid, amount, false, None);
        }
        // `LivingEntity.hurtServer` — mobs route through the full damage
        // pipeline (`gameplay::mobs::hurt_mob`).
        EntityKind::Mob(_) => {
            server.hurt_mob( eid, &src, amount, None);
        }
        // `EnderDragon.hurt` / `EndCrystal.hurtServer`.
        EntityKind::EnderDragon => {
            server.hurt_dragon( eid, None, &src, amount, None);
        }
        EntityKind::EndCrystal => {
            server.hurt_crystal( eid, &src, amount, None);
        }
        // `ArmorStand.hurtServer` (`ArmorStand`): fire and the
        // burn tick reach it through the `ignites_`/`burns_armor_stands` tags.
        EntityKind::ArmorStand => {
            hurt_armor_stand(server, eid, &src, None);
        }
        _ => {}
    }
}

/// `ItemEntity.hurtServer` (`ItemEntity`). `causing` is `source.getEntity()` as an id: its
/// creative-player status exempts the stack from invulnerability (`Entity.isInvulnerableToBase`,
/// `Entity`, `!source.isCreativePlayer()`).
pub fn hurt_item_entity(
    server: &mut beichen_state::ServerState,
    eid: i32,
    source: &DamageSource<'_>,
    causing: Option<i32>,
    damage: f32,
) -> bool {
    // `ItemEntity.hurtServer` → `isInvulnerableToBase` (`ItemEntity`,
    // `Entity`): a temporarily or permanently invulnerable stack refuses every hit that does
    // not bypass invulnerability (`#bypasses_invulnerability`), unless the causer is a creative player.
    // Fire and lava are not exempt.
    let creative = crate::hanging::creative_player(server, causing);
    if server.entity_of(eid).is_some_and(|e| e.is_invulnerable())
        && !source.ty.is("bypasses_invulnerability")
        && !creative
    {
        return false;
    }
    // `if (!level.getGameRules().get(MOB_GRIEFING) && source.getEntity() instanceof Mob) return false;`
    // (`ItemEntity`): with mob griefing off, a mob's blast or attack does not hurt an item.
    if !beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::MOB_GRIEFING)
        && causing
            .and_then(|c| server.entity_of(c))
            .is_some_and(|e| matches!(e.data, EntData::Mob(_)))
    {
        return false;
    }
    {
        let Some(e) = server.entity_of(eid) else {
            return false;
        };
        let EntData::Item { stack, .. } = &e.data else {
            return false;
        };
        if !source.item_can_be_hurt_by(stack.item) {
            return false;
        }
    }
    // `EntityDamageEvent` (CraftBukkit `ItemEntity.hurtServer` patch): fired
    // once the item accepts the source, before the health write.
    if server.listens(beichen_state::hooks::EventKind::EntityDamage) {
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| {
                g.on_entity_damage(server.as_host_ops_mut(),
                    eid,
                    "minecraft:item",
                    source.ty.name,
                    None,
                    None,
                    &mut 0.0,
                )
            })
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            return false;
        }
    }
    let Some(e) = server.entity_of_mut(eid) else {
        return false;
    };
    let EntData::Item { health, .. } = &mut e.data else {
        return false;
    };
    *health = (*health as f32 - damage) as i32;
    if *health <= 0 {
        // `this.getItem().onDestroyed(this)` (`ItemEntity`) runs before the discard: a destroyed item
        // spills its container contents (a bundle's items).
        item_on_destroyed(server, eid);
        mark_removed(server, eid, beichen_player::entity::store::RemovalCause::Death);
    }
    true
}

/// `ArmorStand.hurtServer` (`ArmorStand`). `causing` is
/// `source.getEntity()`. Returns vanilla's `hurtServer` result. Explosions,
/// fire, the burn tick and projectiles reach it through their damage-type
/// tags; the damage amount plays no part (vanilla never reads it).
pub fn hurt_armor_stand(
    server: &mut beichen_state::ServerState,
    eid: i32,
    source: &DamageSource<'_>,
    causing: Option<i32>,
) -> bool {
    let (removed, invisible, marker) = match server.entity_of(eid) {
        Some(e) => match &e.data {
            EntData::ArmorStand {
                invisible, marker, ..
            } => (e.removed, *invisible, *marker),
            _ => return false,
        },
        None => return false,
    };
    // `if (this.isRemoved()) return false` (`ArmorStand`).
    if removed {
        return false;
    }
    // `!MOB_GRIEFING && source.getEntity() instanceof Mob`.
    if crate::hanging::mob_griefing_denies(server, causing) {
        return false;
    }
    // `BYPASSES_INVULNERABILITY` kills outright and reports no hurt.
    if source.is("bypasses_invulnerability") {
        armor_stand_kill(server, eid, causing);
        return false;
    }
    // `isInvulnerableTo(level, source) || invisible || isMarker()`.
    // `Entity.isInvulnerableToBase` (`Entity`) for a source that
    // does not bypass: an invulnerable stand takes nothing unless the causer is
    // a creative player. A stand wears no equipment, so
    // `EnchantmentHelper.isImmuneToDamage` (`LivingEntity`) is
    // always false.
    let creative = crate::hanging::creative_player(server, causing);
    let invulnerable = server.entity_of(eid).is_some_and(|e| e.is_invulnerable());
    if (invulnerable && !creative) || invisible || marker {
        return false;
    }
    // `IS_EXPLOSION` breaks the stand and reports no hurt.
    if source.is("is_explosion") {
        armor_stand_broken_by_anything(server, eid);
        armor_stand_kill(server, eid, causing);
        return false;
    }
    // `IGNITES_ARMOR_STANDS`: a burning stand takes 0.15, an
    // unlit one catches fire for 5 seconds.
    if source.is("ignites_armor_stands") {
        if server
            .entity_of(eid)
            .is_some_and(|e| e.remaining_fire_ticks > 0)
        {
            armor_stand_cause_damage(server, eid, causing, 0.15);
        } else {
            server.ignite_entity_seconds( eid, 5.0);
        }
        return false;
    }
    // `BURNS_ARMOR_STANDS && getHealth() > 0.5`.
    if source.is("burns_armor_stands") && armor_stand_health(server, eid) > 0.5 {
        armor_stand_cause_damage(server, eid, causing, 4.0);
        return false;
    }
    // : only these sources can break the stand, and a player
    // without `mayBuild` cannot.
    let allow_incremental = source.is("can_break_armor_stand");
    let should_kill = source.is("always_kills_armor_stands");
    if !allow_incremental && !should_kill {
        return false;
    }
    if let Some(p) = causing.filter(|c| server.players().players.contains_key(c)) {
        if !crate::blocks::may_build(server, p) {
            return false;
        }
    }
    // `source.isCreativePlayer()` breaks it at once, with no item.
    if creative {
        armor_stand_play_broken_sound(server, eid);
        armor_stand_break_particles(server, eid);
        armor_stand_kill(server, eid, causing);
        return true;
    }
    let level = server.entity_level(eid);
    let time = server.level(level).world_ticks.game_time();
    // `time - lastHit > 5L && !shouldKill`: the first hit only
    // plays the hit sound; a second hit within 5 ticks breaks the stand.
    let last_hit = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::ArmorStand { last_hit, .. }) => *last_hit,
        _ => 0,
    };
    if time - last_hit > 5 && !should_kill {
        // `level.broadcastEntityEvent(this, (byte)32)`: the client plays
        // `ARMOR_STAND_HIT` on receipt (`ArmorStand.handleEntityEvent`).
        broadcast_entity_event(server, eid, 32);
        if let Some(e) = server.entity_of(eid) {
            let pos = e.feet_pos();
            armor_stand_game_event(
                server,
                level,
                pos,
                beichen_world::game_event::GameEvent::ENTITY_DAMAGE,
                causing,
            );
        }
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::ArmorStand { last_hit, .. } = &mut e.data {
                *last_hit = time;
            }
        }
    } else {
        armor_stand_broken_by_player(server, eid);
        armor_stand_break_particles(server, eid);
        armor_stand_kill(server, eid, causing);
    }
    true
}

/// `ArmorStand.causeDamage` (`ArmorStand`): a hit that leaves the
/// stand at or below half a heart breaks it; otherwise the health drops and
/// `ENTITY_DAMAGE` posts from the causer.
pub(super) fn armor_stand_cause_damage(server: &mut beichen_state::ServerState, eid: i32, causing: Option<i32>, dmg: f32) {
    let health = armor_stand_health(server, eid) - dmg;
    if health <= 0.5 {
        armor_stand_broken_by_anything(server, eid);
        armor_stand_kill(server, eid, causing);
    } else {
        armor_stand_set_health(server, eid, health);
        let Some(pos) = server.entity_of(eid).map(|e| e.feet_pos()) else {
            return;
        };
        let level = server.entity_level(eid);
        armor_stand_game_event(
            server,
            level,
            pos,
            beichen_world::game_event::GameEvent::ENTITY_DAMAGE,
            causing,
        );
    }
}

/// `ArmorStand.brokenByPlayer` (`ArmorStand`): the stand item,
/// carrying the stand's custom name, pops at its block, then the break runs.
pub(super) fn armor_stand_broken_by_player(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else {
        return;
    };
    let feet = e.feet_pos();
    let level = e.level;
    let name = e.custom_name.clone();
    // `Block.popResource(this.level(), this.blockPosition(), result)`.
    let block = BlockPos::new(
        feet.x.floor() as i32,
        feet.y.floor() as i32,
        feet.z.floor() as i32,
    );
    let stack = crate::hanging::named_item_stack("minecraft:armor_stand", name.as_deref());
    server.spawn_item_entity_at(level, block, stack);
    armor_stand_broken_by_anything(server, eid);
}

/// `ArmorStand.brokenByAnything` (`ArmorStand`): the break sound,
/// then `dropAllDeathLoot` and the equipment pop. Nothing else drops: the
/// `entities/armor_stand` loot table has no pools
/// (`data/minecraft/loot_table/entities/armor_stand.json`), the xp reward is 0,
/// and `dropEquipment` and `dropCustomDeathLoot` are empty
/// (`LivingEntity`). The equipment loop has nothing to
/// pop because the port keeps no equipment on a stand.
pub(super) fn armor_stand_broken_by_anything(server: &mut beichen_state::ServerState, eid: i32) {
    armor_stand_play_broken_sound(server, eid);
    // `for (EquipmentSlot slot : EquipmentSlot.VALUES)`: `equipment.set(slot, EMPTY)`, then
    // `popResource(blockPosition().above(), stack)` unless `PREVENT_EQUIPMENT_DROP` (`ArmorStand`).
    let Some(e) = server.entity_of_mut(eid) else {
        return;
    };
    let level = e.level;
    let feet = e.feet_pos();
    let above = BlockPos::new(
        feet.x.floor() as i32,
        feet.y.floor() as i32 + 1,
        feet.z.floor() as i32,
    );
    let taken: Vec<ItemStack> = match &mut e.data {
        EntData::ArmorStand { equipment, .. } => equipment
            .iter_mut()
            .map(|s| std::mem::replace(s, beichen_world::items_nbt::empty_stack()))
            .collect(),
        _ => return,
    };
    for stack in taken {
        if stack.is_empty() || beichen_combat::health::prevents_equipment_drop(&stack) {
            continue;
        }
        server.spawn_item_entity_at(level, above, stack);
    }
}

/// `ArmorStand.playBrokenSound` (`ArmorStand`): a sound to every
/// player (`playSound(null, …)`) in the stand's `getSoundSource()`, which is
/// `NEUTRAL` (`Entity`; `SoundSource.NEUTRAL` is ordinal 6).
pub(super) fn armor_stand_play_broken_sound(server: &beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else {
        return;
    };
    broadcast_sound(
        server,
        e.level,
        "minecraft:entity.armor_stand.break",
        e.feet_pos(),
        SoundSource::Neutral,
        1.0,
        1.0,
    );
}

/// `ArmorStand.showBreakingParticles` (`ArmorStand`): ten
/// oak-plank block particles at body height (`getY(0.6666…)`), spread by a
/// quarter of the box, speed 0.05.
pub(super) fn armor_stand_break_particles(server: &beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else {
        return;
    };
    let level = e.level;
    let feet = e.feet_pos();
    let (w, h) = e.kind.dims();
    let planks = mc_data::block::Block::from_name("minecraft:oak_planks")
        .map(|b| b.default_state().0 as i32)
        .unwrap_or(0);
    let spread = w / 4.0;
    send_particles_at(
        server,
        level,
        Vec3::new(feet.x, feet.y + h as f64 * 0.6666666666666666, feet.z),
        ParticleOptions::named("minecraft:block", ParticleData::BlockState(planks)),
        10,
        Vec3::new(spread as f64, (h / 4.0) as f64, spread as f64),
        0.05,
        false,
        None,
    );
}

/// `ArmorStand.kill(level, attributedTo)` (`ArmorStand`):
/// `remove(KILLED)`, then `ENTITY_DIE` from `attributedTo`, or from the stand.
pub(super) fn armor_stand_kill(server: &mut beichen_state::ServerState, eid: i32, attributed_to: Option<i32>) {
    let level = server.entity_level(eid);
    let Some(e) = server.entity_of_mut(eid) else {
        return;
    };
    e.removed = true;
    let pos = e.feet_pos();
    armor_stand_game_event(
        server,
        level,
        pos,
        beichen_world::game_event::GameEvent::ENTITY_DIE,
        Some(attributed_to.unwrap_or(eid)),
    );
}

/// `Entity.gameEvent(event, cause)` at `pos` (`Entity`).
pub(super) fn armor_stand_game_event(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: Vec3,
    event: beichen_world::game_event::GameEvent,
    source: Option<i32>,
) {
    use beichen_world::LevelAccess as _;
    server.level_ctx(level).game_event(
        event,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(source),
    );
}

/// `LivingEntity.getHealth` (`LivingEntity`).
pub(super) fn armor_stand_health(server: &beichen_state::ServerState, eid: i32) -> f32 {
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::ArmorStand { health, .. }) => *health,
        _ => 0.0,
    }
}

/// `LivingEntity.setHealth` (`LivingEntity`): clamped to
/// `[0, max]`, written to the synched health (index 9).
pub(super) fn armor_stand_set_health(server: &mut beichen_state::ServerState, eid: i32, health: f32) {
    let Some(e) = server.entity_of_mut(eid) else {
        return;
    };
    let EntData::ArmorStand { health: stored, .. } = &mut e.data else {
        return;
    };
    *stored = health.clamp(0.0, beichen_player::entity::store::ARMOR_STAND_MAX_HEALTH);
    let value = *stored;
    e.push_meta(EntityDataItem::new(9, EntityDataValue::Float(value)));
}

/// `ItemStack.onDestroyed(ItemEntity)` (`ItemStack`) →
/// `Item.onDestroyed` (`Item`): `BundleItem.onDestroyed`
/// (`BundleItem`) clears `bundle_contents` and re-spawns every
/// entry as its own `ItemEntity` at the dying entity's position
/// (`ItemUtils.onContainerDestroyed`, `ItemUtils`).
/// `BlockItem.onDestroyed` (`BlockItem`) is the other override: a block item (a shulker
/// box) clears `minecraft:container` and re-spawns its non-empty entries the same way, so a
/// destroyed shulker box item entity (lava, fire, an explosion, lightning cactus...) spills its
/// 27 slots instead of vaporizing them.
pub fn item_on_destroyed(server: &mut beichen_state::ServerState, eid: i32) {
    use beichen_menu::container_component::{self, ContainerKind};
    let Some(e) = server.entity_of(eid) else {
        return;
    };
    let EntData::Item { stack, .. } = &e.data else {
        return;
    };
    let mut items: Vec<ItemStack> = beichen_menu::bundle::contents_of(stack)
        .unwrap_or_default()
        .iter()
        .map(beichen_menu::bundle::template_to_stack)
        .collect();
    // `BlockItem.onDestroyed`: `entity.getItem().set(CONTAINER, EMPTY)` returns the previous value;
    // `nonEmptyItemsCopy()` drops the holes. Only a `BlockItem` runs it (`Item.onDestroyed` is a no-op).
    let block_container = beichen_world::blocks::place::block_for_item(stack.item).is_some();
    if block_container {
        items.extend(
            container_component::items(stack, ContainerKind::Container)
                .into_iter()
                .filter(|s| !s.is_empty()),
        );
    }
    if items.is_empty() {
        return;
    }
    let (level, feet) = (e.level, e.feet_pos());
    // `entity.getItem().set(DataComponents.BUNDLE_CONTENTS / CONTAINER, EMPTY)` — the
    // dying stack no longer carries the contents (it is discarded anyway).
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Item { stack, .. } = &mut e.data {
            beichen_menu::bundle::set_contents(stack, &[]);
            if block_container {
                stack.patch.clear_named("container");
            }
        }
    }
    // `new ItemEntity(level, entity.getX(), entity.getY(), entity.getZ(), item)` per entry
    // (`ItemUtils.onContainerDestroyed`, `ItemUtils`): the bare constructor, pickup delay 0.
    for item in items {
        spawn_item_ctor(server, level, feet, 0, item);
    }
}

/// `ExperienceOrb.hurtServer` (`ExperienceOrb`).
pub fn hurt_orb_entity(
    server: &mut beichen_state::ServerState,
    eid: i32,
    source: &DamageSource<'_>,
    damage: f32,
) -> bool {
    let _ = source;
    let Some(e) = server.entity_of_mut(eid) else {
        return false;
    };
    let EntData::Orb { health, .. } = &mut e.data else {
        return false;
    };
    *health = (*health as f32 - damage) as i32;
    if *health <= 0 {
        mark_removed(server, eid, beichen_player::entity::store::RemovalCause::Death);
    }
    true
}

/// `MinecartTNT.hurtServer` + `destroy` ignition (`MinecartTNT`).
/// `flaming_speed_sq` is `Some` for an on-fire projectile (instant explode).
///
/// `flaming_owner` is the flaming arrow's owner (`abstractArrow.getOwner()`): the blast's damage source is
/// `explosion(this, owner)` (`MinecartTNT`), so a player's flame arrow makes the blast player-caused
/// (`gamerule pvp`, team `friendlyFire`). Ignored unless `flaming_speed_sq` is set.
pub fn hurt_minecart_tnt(
    server: &mut beichen_state::ServerState,
    eid: i32,
    source: &DamageSource<'_>,
    flaming_speed_sq: Option<f64>,
    flaming_owner: Option<i32>,
) {
    if let Some(speed_sq) = flaming_speed_sq {
        explode_minecart_tnt_owned(server, eid, speed_sq, flaming_owner);
        return;
    }
    if source.is("is_fire") || source.is("is_explosion") {
        prime_minecart_tnt(server, eid, true);
    }
}

pub fn prime_minecart_tnt(server: &mut beichen_state::ServerState, eid: i32, short_fuse: bool) {
    if !beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::TNT_EXPLODES,
    ) {
        return;
    }
    let pos;
    let mut fuse_rng = server.game_rng();
    {
        let Some(e) = server.entity_of_mut(eid) else {
            return;
        };
        let EntData::MinecartTnt { fuse, .. } = &mut e.data else {
            return;
        };
        if *fuse >= 0 {
            return;
        }
        // `primeFuse` sets 80, then `destroy` overwrites with rand(20)+rand(20)
        // when the source ignites TNT (`MinecartTNT`).
        *fuse = if short_fuse {
            use rand::Rng;
            fuse_rng.random_range(0..explosion::TNT_MINECART_DESTROY_FUSE_MAX)
                + fuse_rng.random_range(0..explosion::TNT_MINECART_DESTROY_FUSE_MAX)
        } else {
            explosion::TNT_MINECART_FUSE
        };
        pos = e.pos;
    }
    // `MinecartTNT.primeFuse` (`vehicle/minecart/MinecartTNT`,
    // 26.2) — the raw `(byte)70` primes the fuse client-side (26.1.2 used
    // `(byte)10`/`EAT_GRASS`; the event was remapped, `MinecartTNT`).
    broadcast_entity_event(server, eid, 70);
    if let Some(level) = server.tracked_entity_level(eid) {
        broadcast_sound(server, level, "minecraft:entity.tnt.primed", pos, SoundSource::Blocks, 1.0, 1.0);
    }
}

pub(super) fn explode_minecart_tnt(server: &mut beichen_state::ServerState, eid: i32, speed_sqr: f64) {
    let owner = server.entity_of(eid).and_then(|e| e.owner);
    explode_minecart_tnt_owned(server, eid, speed_sqr, owner);
}

/// `MinecartTNT.explode(damageSource, speedSqr)` with an explicit blast owner (the causing entity of the blast's damage
/// source).
pub(super) fn explode_minecart_tnt_owned(server: &mut beichen_state::ServerState, eid: i32, speed_sqr: f64, owner: Option<i32>) {
    let level = server.entity_level(eid);
    let pos = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        e.pos
    };
    if !beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::TNT_EXPLODES,
    ) {
        mark_removed(server, eid, beichen_player::entity::store::RemovalCause::Explode);
        return;
    }
    // `MinecartTNT.explode` (`MinecartTNT`): power =
    // base + speedFactor * rand * 1.5 * min(sqrt(speedSqr), 5).
    let speed = speed_sqr.sqrt().min(explosion::TNT_MINECART_SPEED_CAP);
    let mut rng = server.game_rng();
    use rand::Rng;
    let power = explosion::TNT_MINECART_POWER_BASE
        + explosion::TNT_MINECART_SPEED_FACTOR * rng.random::<f32>() * 1.5 * speed as f32;
    let drop_decay = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::TNT_EXPLOSION_DROP_DECAY,
    );
    let interaction =
        explosion::block_interaction(explosion::ExplosionInteraction::Tnt, drop_decay);
    // `MinecartTNT.explode` (`MinecartTNT`) blasts through an
    // entity-based calculator: while the cart is primed (`fuse >= 0`) its
    // block hook spares rails and the blocks under them (zero resistance,
    // never blown up); an unprimed cart (fall/collision/flaming detonation)
    // keeps the plain TNT calculator and destroys rails like any blast.
    let primed = matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::MinecartTnt { fuse, .. }) if *fuse >= 0
    );
    let calc = if primed {
        explosion::TNT_MINECART_CALCULATOR
    } else {
        explosion::TNT_CALCULATOR
    };
    explode_at_owned_with(
        server,
        level,
        pos,
        power,
        "minecraft:explosion",
        interaction,
        Some(eid),
        owner,
        false,
        calc,
    );
    mark_removed(server, eid, beichen_player::entity::store::RemovalCause::Explode);
}

