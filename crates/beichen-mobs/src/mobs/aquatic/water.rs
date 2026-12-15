//! Water-mob family — `squid`, `glow_squid`, `dolphin`, `cod`, `salmon`,
//! `tropical_fish`, `pufferfish` (plus the bucketable `axolotl`'s bucket
//! hooks) (`{squid,dolphin,fish,axolotl}`).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`. This module
//! additionally owns the shared `Bucketable` seam (`bucket_item_for`,
//! `pickup_sound`, `empty_sound`, `save_to_bucket_tag`,
//! `load_from_bucket_tag`) that `interact::try_bucket` (capture) and
//! `buckets::spawn_from_bucket` (release) drive.
//!
//! Documented omissions:
//! - Squid's `SquidRandomMovementGoal`/`SquidFleeGoal` are ported (`goals/squid.rs`,
//!   `Squid`); the tentacle cycle, body eases and ink spray are
//!   `squid_post_travel` / `squid_travel` / `squid_spawn_ink` below. Divergences: the
//!   `tentacleSpeed` constructor draw happens on the first tick (the constructor has no
//!   entity RNG, as the armadillo's `scuteTime`), the `checkFallDamage` of the squid's
//!   `move(SELF)` is not modelled, and the `BUBBLE` flee particle is a server no-op
//!   (`Level.addParticle`, `Level`).
//! - Dolphin goals (`register_goals`): `BreathAirGoal` (priority 0, `Dolphin`) and
//!   `TryFindLiquidGoal` (priority 0, `Dolphin`; `DOLPHIN_TRIES_TO_FIND` holds
//!   `minecraft:water`) without the mid-tick `move(SELF)` (divergence noted on
//!   `goals/dolphin.rs`); `DolphinSwimWithPlayerGoal` (priority 2, `Dolphin`);
//!   `DolphinJumpGoal` (priority 5, `Dolphin`); the item goals (`goals/dolphin.rs`:
//!   `DolphinMoveToItemGoal` at priority 7, `DolphinPlayWithItemsGoal` at priority 8, the
//!   `Dolphin.ItemGoal.drop` velocity; `Dolphin`); `DolphinSwimToTreasureGoal`
//!   (priority 1, `goals/dolphin.rs`, `DOLPHIN_LOCATED` hook); the `FollowPlayerRiddenEntityGoal`
//!   pair for boats and nautilus (priority 8, `goals/follow_ridden.rs`, `Dolphin`).
//!   `RandomSwimmingGoal` (priority 4) is ported.
//! - Dolphin moistness and dry-out (`Dolphin`) run in `dolphin_pre_tick`.
//! - Dolphin item pickup is the generic empty-main-hand `Mob.pickUpItem`
//!   (`water::dolphin_pick_up_item`). A non-empty hand never replaces its item
//!   (`Mob.compareWeapons` is not ported), and armor is never routed to its
//!   slot (`getEquipmentSlotForItem`; no equippable data in the item model).
//! - Pufferfish: `PufferfishPuffGoal` (`goals/fish.rs`, priority 1) sets the
//!   inflate counter, `pufferfish_pre_tick` runs the puff cycle (`Pufferfish`),
//!   and `pufferfish_post_travel` stings mobs (`touch`) and players (`playerTouch`)
//!   (`Pufferfish`). Divergences: `doTeamsAllowDamage` is always true (no team
//!   model), the mob sting's `TargetingConditions` test is the scary-type check only (range,
//!   line of sight and visibility are not applied to the store scan), and the player sting's
//!   pickup box is the port's player box (`beichen_player::movement::player_box`).
//!   The puff resize keeps the feet in place (`Entity.refreshDimensions`).
//! - Squid's tentacle-rotation entity event (19) is broadcast from the tentacle cycle
//!   (`Squid`); the client-side handler is not a server concern.
//! - Bucket data: `Glowing` (no glowing flag on the entity record) and the
//!   axolotl `HuntingCooldown` brain memory are not carried through a bucket.

use mc_ai::goals::{
    AvoidEntityGoal, BreathAirGoal, DolphinJumpGoal, DolphinMoveToItemGoal, DolphinPlayWithItemsGoal,
    DolphinSwimWithPlayerGoal, HurtByTargetGoal, LookAtPlayerGoal, MeleeAttackGoal,
    PanicGoal, PufferfishPuffGoal, RandomLookAroundGoal, RandomStrollGoal, SquidFleeGoal, SquidRandomMovementGoal,
    TryFindLiquidGoal,
};
use mc_ai::{AiAction, RandomSource};
use mc_data::math::Vec3;

use beichen_player::entity::living::{MobData, MobVariant, SquidMotion};
use beichen_player::entity::store::EntData;
use crate::mobs::interact::InteractionResult;
use crate::mobs::visit_store_mobs_in_box;
use beichen_player::conn::ConnExt;
use crate::host::MobOps as _;

/// `EntityType` protocol id for `minecraft:<name>`.
fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// `X.registerGoals()` for the family.
pub fn register_goals(name: &str, mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    match name {
        // `Squid.registerGoals` (`Squid`); GlowSquid inherits it (`GlowSquid`).
        "minecraft:squid" | "minecraft:glow_squid" => {
            goals.add_goal(0, Box::new(SquidRandomMovementGoal::new()));
            goals.add_goal(1, Box::new(SquidFleeGoal::new()));
        }
        // `Dolphin.registerGoals` (`Dolphin`) — the ported subset.
        "minecraft:dolphin" => {
            goals.add_goal(0, Box::new(BreathAirGoal::new()));
            goals.add_goal(0, Box::new(TryFindLiquidGoal::new()));
            // `Dolphin.registerGoals`: `DolphinSwimToTreasureGoal` at priority 1 (`Dolphin`).
            goals.add_goal(1, Box::new(mc_ai::goals::DolphinSwimToTreasureGoal::new()));
            goals.add_goal(2, Box::new(DolphinSwimWithPlayerGoal::new(4.0)));
            // `RandomSwimmingGoal(this, 1.0, 10)` (`Dolphin`).
            goals.add_goal(4, Box::new(mc_ai::goals::RandomStrollGoal::swimming(1.0, 10)));
            goals.add_goal(4, Box::new(RandomLookAroundGoal::new()));
            goals.add_goal(5, Box::new(LookAtPlayerGoal::new(6.0)));
            goals.add_goal(5, Box::new(DolphinJumpGoal::new(10)));
            goals.add_goal(6, Box::new(MeleeAttackGoal::new(1.2, true)));
            goals.add_goal(
                9,
                Box::new(AvoidEntityGoal::new(type_id("minecraft:guardian"), 8.0, 1.0, 1.0)),
            );
            targets.add_goal(
                1,
                Box::new(
                    HurtByTargetGoal::new(vec![type_id("minecraft:guardian")])
                        .set_alert_others(None),
                ),
            );
            goals.add_goal(7, Box::new(DolphinMoveToItemGoal::new()));
            goals.add_goal(8, Box::new(DolphinPlayWithItemsGoal::new()));
            // `FollowPlayerRiddenEntityGoal(this, AbstractBoat.class)` and `(…, AbstractNautilus.class)`
            // at priority 8 (`Dolphin`).
            goals.add_goal(8, Box::new(mc_ai::goals::FollowPlayerRiddenEntityGoal::new(mc_ai::goals::RiddenKind::Boat)));
            goals.add_goal(8, Box::new(mc_ai::goals::FollowPlayerRiddenEntityGoal::new(mc_ai::goals::RiddenKind::Nautilus)));
        }
        // `AbstractFish.registerGoals` (`AbstractFish`); Pufferfish then adds
        // `PufferfishPuffGoal` at priority 1 (`Pufferfish`).
        "minecraft:cod" | "minecraft:salmon" | "minecraft:tropical_fish" | "minecraft:pufferfish" => {
            goals.add_goal(0, Box::new(PanicGoal::new(1.25)));
            // `AvoidEntityGoal<>(this, Player.class, 8.0F, 1.6, 1.4, EntitySelector.NO_SPECTATORS)` (`AbstractFish`):
            // the selector excludes spectators only, so creative players are avoided.
            goals.add_goal(
                2,
                Box::new(
                    AvoidEntityGoal::new(type_id("minecraft:player"), 8.0, 1.6, 1.4)
                        .with_predicates(|_, _| true, |e| !e.is_spectator),
                ),
            );
            // `new AbstractFish.FishSwimGoal(this)` (`AbstractFish`, `RandomSwimmingGoal(fish, 1.0, 40)`).
            goals.add_goal(4, Box::new(RandomStrollGoal::swimming(1.0, 40)));
            if name == "minecraft:pufferfish" {
                goals.add_goal(1, Box::new(PufferfishPuffGoal::new()));
            }
        }
        _ => {}
    }
}

/// `Dolphin.TOTAL_AIR_SUPPLY` (`Dolphin`), also the `getMaxAirSupply`
/// override (`Dolphin`).
pub const DOLPHIN_MAX_AIR_SUPPLY: i32 = 4800;

/// `Dolphin.finalizeSpawn` (`Dolphin`): the air starts full.
pub fn dolphin_finalize_spawn(mob: &mut MobData) {
    mob.living.air_supply = DOLPHIN_MAX_AIR_SUPPLY;
}

/// `Entity.isEyeInFluid(FluidTags.WATER)` as `LivingEntity.baseTick` tests it (`LivingEntity`): the eye at
/// inside the water of the mob's live box (`mc_physics::eye_in_fluid`, the same test the drowning pass uses).
fn dolphin_eye_in_water(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    let EntData::Mob(mob) = &e.data else { return false };
    let (w, h) = mob.dims();
    let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
    let eye = Vec3::new(feet.x, feet.y + mob.eye_height() as f64, feet.z);
    let aabb = mc_data::math::Aabb::new(
        feet.x - w as f64 / 2.0,
        feet.y,
        feet.z - w as f64 / 2.0,
        feet.x + w as f64 / 2.0,
        feet.y + h as f64,
        feet.z + w as f64 / 2.0,
    );
    let world = &server.level(e.level).world;
    mc_physics::eye_in_fluid(aabb, eye, &beichen_player::entity::store::PhysicsWorld { world }, Some(mc_physics::FluidKind::Water))
}

/// Whether the dolphin's eye is inside a bubble column (`LivingEntity.baseTick`'s `BUBBLE_COLUMN` test), read at
/// `BlockPos.containing(getX, getEyeY, getZ)`.
fn dolphin_eye_in_bubble_column(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    let EntData::Mob(mob) = &e.data else { return false };
    let (_, h) = mob.dims();
    let eye_y = e.pos.y - h as f64 / 2.0 + mob.eye_height() as f64;
    let cell = mc_data::math::BlockPos::new(e.pos.x.floor() as i32, eye_y.floor() as i32, e.pos.z.floor() as i32);
    server.level(e.level).world.block_state(cell).block().name() == "minecraft:bubble_column"
}

/// `LivingEntity.baseTick`'s air branch (`LivingEntity`) with the dolphin's `increaseAirSupply`, its max
/// (`Dolphin`). A dolphin is not in the `can_breathe_under_water` tag (vanilla 26.3), so with its eye in the
/// water it drains one air a tick (the mob's `decreaseAirSupply`), and at -20 the air drops to 0 and it takes 2.0 `drown`
/// damage. Water breathing stops the drain. Out of the water, or with a bubble column at the eye, the air
/// refills to max. `AgeableWaterCreature.handleAirSupply` is the dolphin's no-op (`Dolphin`),
/// so only this base branch runs.
fn dolphin_air_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let in_water = dolphin_eye_in_water(server, eid) && !dolphin_eye_in_bubble_column(server, eid);
    let (air, water_breathing) = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => (
            mob.living.air_supply,
            mob.living.effects.contains_key(&beichen_combat::health::effect_id("minecraft:water_breathing")),
        ),
        _ => return,
    };
    let (new_air, drowns) = if in_water && !water_breathing {
        if air - 1 <= -20 { (0, true) } else { (air - 1, false) }
    } else {
        (DOLPHIN_MAX_AIR_SUPPLY, false)
    };
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        mob.living.air_supply = new_air;
    }
    if drowns {
        // `hurtServer(serverLevel, this.damageSources().drown(), 2.0F)` (`LivingEntity`).
        let src = beichen_combat::health::mk_simple_source("minecraft:drown");
        crate::mobs::hurt_mob(server, eid, &src, 2.0, None);
    }
}

/// `Dolphin.tick` (`Dolphin`): a NoAI dolphin's air is pinned to max
/// (`Dolphin.handleAirSupply` is a no-op, and `increaseAirSupply`
/// returns the max). Otherwise the moistness counter (`Dolphin`):
/// a dolphin in water or rain resets it to 2400; out of it, the counter drops by one, and at
/// 0 or below the dolphin takes 1.0 `dryOut` damage. A dry dolphin on the ground hops
/// : a random sideways nudge, `0.5` up, a random yaw, and off the ground.
pub fn dolphin_pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let no_ai = match server.entity_of_mut(eid).map(|e| &mut e.data) {
        Some(EntData::Mob(mob)) if mob.no_ai => {
            mob.living.air_supply = DOLPHIN_MAX_AIR_SUPPLY;
            true
        }
        Some(EntData::Mob(_)) => false,
        _ => return,
    };
    if no_ai {
        return;
    }
    // `LivingEntity.baseTick`'s air branch (`LivingEntity`), see [`dolphin_air_tick`].
    dolphin_air_tick(server, eid);
    // `isInWaterOrRain()`, read before the counter is written (`Dolphin`).
    let wet = crate::mobs::in_water_or_rain(server, eid);
    let Some(e) = server.entity_of(eid) else { return };
    let on_ground = e.on_ground;
    let moistness = match &e.data {
        EntData::Mob(mob) => match &mob.variant {
            MobVariant::Dolphin { moistness, .. } => *moistness,
            _ => return,
        },
        _ => return,
    };
    // `setMoisntessLevel(2400)` when wet; otherwise `- 1`, then `hurt(dryOut)` at 0 or below,
    // then the ground hop (`Dolphin`).
    let (next, dry_out, hop) = if wet {
        (2400, false, false)
    } else {
        let next = moistness - 1;
        (next, next <= 0, on_ground)
    };
    if let Some(e) = server.entity_of_mut(eid) {
        let mut changed = false;
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Dolphin { moistness, .. } = &mut mob.variant {
                if *moistness != next {
                    *moistness = next;
                    changed = true;
                }
            }
        }
        if changed {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                19,
                mc_protocol::metadata::EntityDataValue::Int(next),
            ));
        }
    }
    if dry_out {
        let src = beichen_combat::health::mk_simple_source("minecraft:dry_out");
        crate::mobs::hurt_mob(server, eid, &src, 1.0, None);
    }
    if hop {
        // `(random.nextFloat() * 2 - 1) * 0.2`, then the z nudge, then `setYRot(random * 360)`.
        let (dx, dz, yaw) = match server.entity_random(eid) {
            Some(rng) => {
                let dx = (rng.next_f32() * 2.0 - 1.0) * 0.2;
                let dz = (rng.next_f32() * 2.0 - 1.0) * 0.2;
                let yaw = rng.next_f32() * 360.0;
                (dx, dz, yaw)
            }
            None => return,
        };
        if let Some(e) = server.entity_of_mut(eid) {
            e.vel.x += f64::from(dx);
            e.vel.y += 0.5;
            e.vel.z += f64::from(dz);
            e.y_rot = yaw;
            e.on_ground = false;
        }
    }
}

/// `Mob.wantsToPickUp` (`Mob`) → `canHoldItem` (`Mob`,
/// always true) with the empty-hand case of `canReplaceCurrentItem`
/// (`Mob`). An occupied hand never replaces its item here:
/// `compareWeapons` is not ported.
pub fn dolphin_wants_to_pick_up(mob: &MobData) -> bool {
    mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].is_empty()
}

/// `Mob.pickUpItem` (`Mob`) → `equipItemIfPossible`
/// (`Mob`) into an empty main hand. `MAINHAND` has no count limit
/// (`EquipmentSlot`), so the whole stack moves, and the pickup
/// sets `persistenceRequired` (`Mob`).
pub fn dolphin_pick_up_item(server: &mut beichen_state::ServerState, eid: i32, item_eid: i32) {
    let Some(stack) = server.entity_of(item_eid).and_then(|e| match &e.data {
        EntData::Item { stack, .. } => Some(stack.clone()),
        _ => None,
    }) else {
        return;
    };
    if stack.is_empty() {
        return;
    }
    if !beichen_gameplay_world::entity_events::pickup_allowed(server, eid, item_eid) {
        return;
    }
    let thrower = beichen_gameplay_world::advancements::item_thrower(server, item_eid);
    {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let slot = beichen_player::entity::living::SLOT_MAINHAND;
        if !mob.living.equipment[slot].is_empty() {
            return;
        }
        mob.living.equipment[slot] = stack.clone();
        mob.persistence_required = true;
    }
    beichen_gameplay_world::advancements::item_picked_up(server, eid, &stack, thrower);
    crate::entities::remove_entity_with_cause(server, item_eid, beichen_player::entity::store::RemovalCause::Pickup);
    crate::mobs::broadcast_mob_equipment(server, eid);
}

/// The `customServerAiStep` extras for the family. The squid's tail is
/// [`squid_post_travel`] (it runs after `travel`, see there), the fish have no
/// per-type server step, and the dolphin's work is in `dolphin_pre_tick`.
pub fn custom_server_ai_step(
    _mob: &mut MobData,
    _actions: &mut Vec<AiAction>,
    _rng: &mut impl RandomSource,
) {
}

/// `Squid.travel` (`Squid`): `move(MoverType.SELF, getDeltaMovement())`,
/// with no gravity and no drag, so the velocity the tail set last tick carries the squid.
/// Only the step-up height comes from the attributes (`LivingEntity.maxUpStep`).
pub fn squid_travel(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
    let getter = crate::mobs::PhysicsWorld { world };
    let (half, step_height) = {
        let EntData::Mob(mob) = &mut e.data else { return };
        let (w, h) = mob.dims();
        (
            Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0),
            mob.living.attributes.value("step_height") as f32,
        )
    };
    let mut kin = mc_physics::Kinematics {
        pos: e.pos,
        vel: e.vel,
        step_height,
        on_ground: e.on_ground,
        half,
        in_ground: false,
        tick_count: e.tick_count(),
        gravity_override: None,
        acceleration_power: 0.0,
        water_inertia_override: None,
        no_physics: false,
        kind: mc_physics::StepKind::Living,
    };
    let r = mc_physics::step_self_move(&mut kin, &getter);
    e.pos = kin.pos;
    e.vel = kin.vel;
    e.on_ground = r.on_ground;
    if let EntData::Mob(mob) = &mut e.data {
        // `Entity.move`'s `horizontalCollision` write (`Entity`).
        mob.horizontal_collision = r.flags.horizontal;
    }
}

/// Squid tentacle RNG draws go through the entity's own stream (`this.random`).
fn squid_next_f32(server: &mut beichen_state::ServerState, eid: i32) -> f32 {
    server.entity_random(eid).map(|r| r.next_f32()).unwrap_or(0.0)
}

/// `LivingEntity.getVoicePitch` (`LivingEntity`) with the baby branch
/// (`1.5F` base for a baby). The shared `voice_pitch` helper has no baby branch.
fn squid_voice_pitch(server: &mut beichen_state::ServerState, eid: i32, baby: bool) -> f32 {
    let base = if baby { 1.5_f32 } else { 1.0_f32 };
    let a = squid_next_f32(server, eid);
    let b = squid_next_f32(server, eid);
    (a - b) * 0.2_f32 + base
}

/// `Squid.aiStep`'s tail (`Squid`), the part after `super.aiStep()`. In
/// vanilla `LivingEntity.aiStep` ends with `travel` (`LivingEntity`), so
/// the tentacle cycle and the body motion run after this tick's movement. The tick
/// order is `mob_ai_step` (goals), `travel`, then this.
///
/// The `tentacleSpeed` constructor draw (`Squid`) is taken on the first tick
/// (the constructor has no entity RNG; see [`SquidMotion::tentacle_speed`]).
pub fn squid_post_travel(server: &mut beichen_state::ServerState, eid: i32) {
    let (in_water, mut motion, mut vel, y_rot, no_gravity, levitation) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let motion = match mob.variant {
            MobVariant::Squid { motion, .. } | MobVariant::GlowSquid { motion, .. } => motion,
            _ => return,
        };
        let levitation = mob
            .living
            .effects
            .get(&beichen_combat::health::effect_id("minecraft:levitation"))
            .map(|inst| inst.amplifier);
        (mob.ai.state.in_water, motion, e.vel, e.y_rot, e.no_gravity, levitation)
    };
    if motion.tentacle_speed < 0.0 {
        // `1.0F / (this.random.nextFloat() + 1.0F) * 0.2F` (`Squid`).
        motion.tentacle_speed = 1.0_f32 / (squid_next_f32(server, eid) + 1.0_f32) * 0.2_f32;
    }
    motion.x_body_rot_o = motion.x_body_rot;
    motion.z_body_rot_o = motion.z_body_rot;
    motion.y_body_rot_o = y_rot;
    motion.old_tentacle_movement = motion.tentacle_movement;
    motion.old_tentacle_angle = motion.tentacle_angle;
    motion.tentacle_movement += motion.tentacle_speed;
    // `if (this.tentacleMovement > 6.283185307179586)` (`Squid`), the float
    // promoted to double; the server branch wraps and rerolls.
    if f64::from(motion.tentacle_movement) > 6.283185307179586 {
        motion.tentacle_movement -= 6.2831855_f32;
        let roll = server
            .entity_random(eid)
            .map(|r| r.next_int(10))
            .unwrap_or(1);
        if roll == 0 {
            motion.tentacle_speed = 1.0_f32 / (squid_next_f32(server, eid) + 1.0_f32) * 0.2_f32;
        }
        crate::entities::broadcast_entity_event(server, eid, 19);
    }
    let mut new_y_rot = y_rot;
    if in_water {
        if motion.tentacle_movement < 3.1415927_f32 {
            let scale = motion.tentacle_movement / 3.1415927_f32;
            motion.tentacle_angle = mc_worldgen::mth::sin(f64::from(scale * scale * 3.1415927_f32))
                * 3.1415927_f32
                * 0.25_f32;
            if scale > 0.75_f32 {
                // `if (isLocalInstanceAuthoritative()) setDeltaMovement(movementVector)`.
                vel = motion.movement_vector;
                motion.rotate_speed = 1.0_f32;
            } else {
                motion.rotate_speed *= 0.8_f32;
            }
        } else {
            motion.tentacle_angle = 0.0_f32;
            vel = mc_data::math::Vec3::new(vel.x * 0.9, vel.y * 0.9, vel.z * 0.9);
            motion.rotate_speed *= 0.99_f32;
        }
        let horizontal = (vel.x * vel.x + vel.z * vel.z).sqrt();
        // `this.yBodyRot += (-(float)Mth.atan2(movement.x, movement.z) * 57.295776F - yBodyRot) * 0.1F`
        // (`Squid`); `setYRot(yBodyRot)` writes the yaw back.
        let yaw_target = -(mc_ai::mth::atan2(vel.x, vel.z) as f32) * 57.295776_f32;
        new_y_rot = y_rot + (yaw_target - y_rot) * 0.1_f32;
        motion.z_body_rot += 3.1415927_f32 * motion.rotate_speed * 1.5_f32;
        let pitch_target = -(mc_ai::mth::atan2(horizontal, vel.y) as f32) * 57.295776_f32;
        motion.x_body_rot += (pitch_target - motion.x_body_rot) * 0.1_f32;
    } else {
        motion.tentacle_angle = mc_worldgen::mth::sin(f64::from(motion.tentacle_movement)).abs()
            * 3.1415927_f32
            * 0.25_f32;
        // Server branch (`Squid`): gravity, or the levitation lift, then air drag.
        let yd = match levitation {
            Some(amplifier) => 0.05 * f64::from(amplifier + 1),
            None => {
                let gravity = if no_gravity { 0.0 } else { 0.08 };
                vel.y - gravity
            }
        };
        vel = mc_data::math::Vec3::new(0.0, yd * f64::from(0.98_f32), 0.0);
        motion.x_body_rot += (-90.0_f32 - motion.x_body_rot) * 0.02_f32;
    }
    let Some(e) = server.entity_of_mut(eid) else { return };
    e.vel = vel;
    if in_water {
        e.y_rot = new_y_rot;
    }
    if let EntData::Mob(mob) = &mut e.data
        && let MobVariant::Squid { motion: m, .. } | MobVariant::GlowSquid { motion: m, .. } =
            &mut mob.variant
    {
        *m = motion;
        tick_glow(e);
    }
}

/// The serial and fused post-travel paths each own exactly one countdown
/// per step. Only a change to the timer dirties the client's glow metadata.
pub(crate) fn tick_glow(e: &mut beichen_player::entity::store::NonPlayerEntity) {
    if let EntData::Mob(mob) = &mut e.data
        && let MobVariant::GlowSquid { dark_ticks, .. } = &mut mob.variant
        && *dark_ticks > 0
    {
        *dark_ticks -= 1;
        let remaining = *dark_ticks;
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            18, mc_protocol::metadata::EntityDataValue::Int(remaining),
        ));
    }
}

/// `Squid.rotateVector` (`Squid`): `xRot(xBodyRotO)` then `yRot(-yBodyRotO)`
/// in degrees, with `Vec3.xRot`/`yRot` (`Vec3`).
fn squid_rotate_vector(motion: &SquidMotion, v: Vec3) -> Vec3 {
    let rx = motion.x_body_rot_o * 0.017453292_f32;
    let (cx, sx) = (mc_worldgen::mth::cos(f64::from(rx)), mc_worldgen::mth::sin(f64::from(rx)));
    let (x, y, z) = (v.x, v.y * f64::from(cx) + v.z * f64::from(sx), v.z * f64::from(cx) - v.y * f64::from(sx));
    let ry = -motion.y_body_rot_o * 0.017453292_f32;
    let (cy, sy) = (mc_worldgen::mth::cos(f64::from(ry)), mc_worldgen::mth::sin(f64::from(ry)));
    Vec3::new(x * f64::from(cy) + z * f64::from(sy), y, z * f64::from(cy) - x * f64::from(sy))
}

/// `Squid.hurtServer` (`Squid`): once `super.hurtServer` has landed and the
/// squid has a last attacker, `spawnInk` (`Squid`) runs: the squirt sound at
/// `getSoundVolume()` 0.4 and the voice pitch (`LivingEntity.makeSound`,
/// `LivingEntity`), then 30 ink particles (`squid_ink`, or `glow_squid_ink` for a glow squid) around it.
pub fn squid_spawn_ink(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((feet, motion, baby, glow)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => match mob.variant {
            MobVariant::Squid { motion, .. } => Some((e.feet_pos(), motion, crate::mobs::mob_is_baby(mob), false)),
            MobVariant::GlowSquid { motion, .. } => Some((e.feet_pos(), motion, crate::mobs::mob_is_baby(mob), true)),
            _ => None,
        },
        _ => None,
    }) else {
        return;
    };
    // `GlowSquid.getSquirtSound` (`GlowSquid`) and `getInkParticle` (`ParticleTypes.GLOW_SQUID_INK`);
    // the squid keeps `SQUID_SQUIRT` and `SQUID_INK`.
    let (squirt, ink) = if glow {
        ("minecraft:entity.glow_squid.squirt", "minecraft:glow_squid_ink")
    } else {
        ("minecraft:entity.squid.squirt", "minecraft:squid_ink")
    };
    let pitch = squid_voice_pitch(server, eid, baby);
    crate::mobs::interact::play_mob_sound(server, eid, squirt, 0.4, pitch);
    let base = squid_rotate_vector(&motion, Vec3::new(0.0, -1.0, 0.0));
    let pos = Vec3::new(base.x + feet.x, base.y + feet.y, base.z + feet.z);
    let level = server.entity_level(eid);
    let particle = mc_protocol::metadata::ParticleOptions::named(ink, mc_protocol::metadata::ParticleData::None);
    for _ in 0..30 {
        // `new Vec3(nextFloat() * 0.6 - 0.3, -1.0, nextFloat() * 0.6 - 0.3)` (`Squid`).
        let dx = f64::from(squid_next_f32(server, eid)) * 0.6 - 0.3;
        let dz = f64::from(squid_next_f32(server, eid)) * 0.6 - 0.3;
        let dir = squid_rotate_vector(&motion, Vec3::new(dx, -1.0, dz));
        let ink_offset_scale = if baby { 0.1_f32 } else { 0.3_f32 };
        // `dir.scale(inkPosOffsetScale + nextFloat() * 2.0F)` (`Squid`), float.
        let scale = ink_offset_scale + squid_next_f32(server, eid) * 2.0_f32;
        let offset = Vec3::new(dir.x * f64::from(scale), dir.y * f64::from(scale), dir.z * f64::from(scale));
        // `ServerLevel.sendParticles(SQUID_INK, x, y + 0.5, z, 0, dx, dy, dz, 0.1)` (`Squid`).
        crate::entities::send_particles_at(
            server,
            level,
            Vec3::new(pos.x, pos.y + 0.5, pos.z),
            particle.clone(),
            0,
            offset,
            0.1_f32,
            false,
            None,
        );
    }
}


/// `Pufferfish.tick` (`Pufferfish`), the part ahead of `super.tick()`: a live fish
/// that runs AI inflates while `inflateCounter` runs (small to mid at once, mid to full once
/// the counter passes 40) and deflates after it stops (full to mid past 60 ticks of
/// `deflateTimer`, mid to small past 100). Each step plays its blow sound (`makeSound`).
pub fn pufferfish_pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((mut puff, mut inflate, mut deflate)) = pufferfish_state(server, eid) else {
        return;
    };
    if inflate > 0 {
        if puff == 0 {
            pufferfish_make_sound(server, eid, "minecraft:entity.puffer_fish.blow_up");
            puff = 1;
        } else if inflate > 40 && puff == 1 {
            pufferfish_make_sound(server, eid, "minecraft:entity.puffer_fish.blow_up");
            puff = 2;
        }
        inflate += 1;
    } else if puff != 0 {
        if deflate > 60 && puff == 2 {
            pufferfish_make_sound(server, eid, "minecraft:entity.puffer_fish.blow_out");
            puff = 1;
        } else if deflate > 100 && puff == 1 {
            pufferfish_make_sound(server, eid, "minecraft:entity.puffer_fish.blow_out");
            puff = 0;
        }
        deflate += 1;
    }
    pufferfish_store(server, eid, puff, inflate, deflate);
}

/// `(puffState, inflateCounter, deflateTimer)` of a live fish with AI (`Pufferfish.tick`'s
/// `isAlive() && isEffectiveAi()`, `Pufferfish`).
fn pufferfish_state(server: &beichen_state::ServerState, eid: i32) -> Option<(i32, i32, i32)> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(m) = &e.data else {
        return None;
    };
    if m.no_ai || m.living.health <= 0.0 {
        return None;
    }
    match m.variant {
        MobVariant::Pufferfish { puff, inflate_counter, deflate_timer, .. } => {
            Some((puff, inflate_counter, deflate_timer))
        }
        _ => None,
    }
}

fn pufferfish_store(server: &mut beichen_state::ServerState, eid: i32, puff: i32, inflate: i32, deflate: i32) {
    let Some(e) = server.entity_of_mut(eid) else {
        return;
    };
    let EntData::Mob(m) = &mut e.data else {
        return;
    };
    let (_, old_h) = m.dims();
    if let MobVariant::Pufferfish { puff: p, inflate_counter, deflate_timer, .. } = &mut m.variant {
        *p = puff;
        *inflate_counter = inflate;
        *deflate_timer = deflate;
    }
    let (_, new_h) = m.dims();
    // `Entity.refreshDimensions` keeps the feet where they are (the box rebuilds from
    // `position()`), so the box centre moves by half of the height change.
    e.pos.y += f64::from(new_h - old_h) / 2.0;
}

/// `LivingEntity.makeSound` (`LivingEntity`) for a fish: volume 1.0 and the voice
/// pitch (`getVoicePitch`, base 1.0 since a fish is never a baby).
fn pufferfish_make_sound(server: &mut beichen_state::ServerState, eid: i32, sound: &str) {
    let pitch = crate::mobs::voice_pitch(server, eid);
    crate::mobs::interact::play_mob_sound(server, eid, sound, 1.0, pitch);
}

/// The entity box at `feet` (`Entity.getBoundingBox`): width `w`, height `h`.
pub fn feet_box(feet: Vec3, w: f64, h: f64) -> mc_data::math::Aabb {
    mc_data::math::Aabb::new(
        feet.x - w / 2.0,
        feet.y,
        feet.z - w / 2.0,
        feet.x + w / 2.0,
        feet.y + h,
        feet.z + w / 2.0,
    )
}

/// `DamageSources.mobAttack(pufferfish)` (`Pufferfish`): a living, non-player
/// attacker standing at the fish's position.
fn pufferfish_attack_source(feet: Vec3) -> mc_rules::damage::DamageSource<'static> {
    let mut src = beichen_combat::health::mk_simple_source("minecraft:mob_attack");
    src.direct_position = Some((feet.x, feet.y, feet.z));
    src.causing_is_living_non_player = true;
    src
}

/// `new MobEffectInstance(MobEffects.POISON, 60 * puffState, 0)` (`Pufferfish`),
/// applied to a victim after a landed sting.
fn pufferfish_poison(server: &mut beichen_state::ServerState, target: i32, puff: i32) {
    let Some(def) = mc_rules::effects::MobEffect::from_name("minecraft:poison") else {
        return;
    };
    crate::mobs::apply_effect_to(
        server,
        target,
        mc_rules::effects::MobEffectInstance {
            effect: def.id,
            duration: 60 * puff,
            amplifier: 0,
            ambient: false,
            visible: true,
            show_icon: true,
            hidden: Vec::new(),
        },
    );
}

/// `Pufferfish.aiStep` (`Pufferfish`) after `super.aiStep()`: a puffed fish
/// (`puffState > 0`) stings each live mob whose box meets its box grown by 0.3 and that is not
/// in `#not_scary_for_pufferfish` (`getEntitiesOfClass(Mob.class, …, TARGETING_CONDITIONS)`,
/// `touch`), and each player whose pickup box (`inflate(1.0, 0.5, 1.0)`) meets the
/// fish (`Player.aiStep` → `Pufferfish.playerTouch`). Both stings are gated on
/// `doTeamsAllowDamage` (`entities::do_teams_allow_damage`: a team with friendly fire off).
pub fn pufferfish_post_travel(server: &mut beichen_state::ServerState, eid: i32) {
    let (puff, feet, w, h, silent) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        let EntData::Mob(m) = &e.data else {
            return;
        };
        let MobVariant::Pufferfish { puff, .. } = m.variant else {
            return;
        };
        if m.living.health <= 0.0 {
            return;
        }
        let (w, h) = m.dims();
        (puff, e.feet_pos(), f64::from(w), f64::from(h), e.silent)
    };
    if puff <= 0 {
        return;
    }
    let fish = feet_box(feet, w, h);
    let level = server.entity_level(eid);
    let mob_search = mc_data::math::Aabb::new(
        fish.min_x - 0.3,
        fish.min_y - 0.3,
        fish.min_z - 0.3,
        fish.max_x + 0.3,
        fish.max_y + 0.3,
        fish.max_z + 0.3,
    );
    // `getEntitiesOfClass(Mob.class, box, …)` (`Pufferfish`): the store's mob index over the
    // search box (cell-coarse), then the exact box test and the scary-type filter below.
    let mut candidates = Vec::new();
    visit_store_mobs_in_box(
        server,
        level,
        Vec3::new(mob_search.min_x, mob_search.min_y, mob_search.min_z),
        Vec3::new(mob_search.max_x, mob_search.max_y, mob_search.max_z),
        |t| candidates.push(t),
    );
    let victims: Vec<i32> = candidates
        .into_iter()
        .filter(|&t| t != eid)
        .filter_map(|t| {
            let e = server.entity_of(t)?;
            if e.removed {
                return None;
            }
            match &e.data {
                EntData::Mob(m) if m.living.health > 0.0 && mc_ai::goals::type_is_scary_for_pufferfish(m.type_id()) => {
                    let (tw, th) = m.dims();
                    feet_box(e.feet_pos(), f64::from(tw), f64::from(th))
                        .intersects(&mob_search)
                        .then_some(t)
                }
                _ => None,
            }
        })
        .collect();
    for target in victims {
        // `Pufferfish.touch` (`Pufferfish`): `if (doTeamsAllowDamage(mob))` — a team with
        // friendly fire off protects its members from the sting.
        if !crate::entities::do_teams_allow_damage(server, eid, target) {
            continue;
        }
        // `mob.hurtServer(level, mobAttack(this), 1 + puffState)`; a landed hit adds the poison and
        // plays `PUFFER_FISH_STING` at 1.0/1.0 (`Pufferfish`).
        let source = pufferfish_attack_source(feet);
        if crate::mobs::hurt_mob(server, target, &source, (1 + puff) as f32, Some(eid)) {
            pufferfish_poison(server, target, puff);
            crate::mobs::interact::play_mob_sound(server, eid, "minecraft:entity.puffer_fish.sting", 1.0, 1.0);
        }
    }
    let mut players = std::mem::take(&mut server.mob_ai_mut().player_touches);
    crate::mobs::find_nearby_player(
        server, level,
        (fish.min_x - 1.301, fish.min_z - 1.301),
        (fish.max_x + 1.301, fish.max_z + 1.301),
        |p, _| {
            if !p.dead && p.gamemode != beichen_player::GAMEMODE_SPECTATOR {
                let pb = beichen_player::movement::player_box(p.pose, p.pos);
                if mc_data::math::Aabb::new(
                    pb.min_x - 1.0, pb.min_y - 0.5, pb.min_z - 1.0,
                    pb.max_x + 1.0, pb.max_y + 0.5, pb.max_z + 1.0,
                ).intersects(&fish) {
                    players.push(p.eid);
                }
            }
            None::<()>
        },
    );
    for &pid in &players {
        // `Pufferfish.playerTouch` (`Pufferfish`): `if (doTeamsAllowDamage(player))`.
        if !crate::entities::do_teams_allow_damage(server, eid, pid) {
            continue;
        }
        // `Pufferfish.playerTouch` (`Pufferfish`): `hurtServer`, then the game event
        // (`PUFFER_FISH_STING`, id 9) unless the fish is silent, then the poison.
        let source = pufferfish_attack_source(feet);
        if beichen_combat::health::hurt_player_full(server, pid, source, (1 + puff) as f32, None, Some(eid))
            .is_some()
        {
            if !silent
                && let Some(p) = server.players().players.get(&pid)
            {
                p.conn.send(
                    mc_protocol::packets::play_clientbound_world::GameEvent::ID,
                    &mc_protocol::packets::play_clientbound_world::GameEvent { event: 9, param: 0.0 },
                );
            }
            pufferfish_poison(server, pid, puff);
        }
    }
    players.clear();
    server.mob_ai_mut().player_touches = players;
}

/// Water mobs: a dolphin takes fish food (`Dolphin.mobInteract`); every other water mob falls
/// through to the held-item fallback (`Bucketable`).
pub fn mob_interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> InteractionResult {
    // `Dolphin.mobInteract` (`Dolphin`): fish food sets `gotFish` and is consumed.
    if dolphin_feed(server, player_id, eid, hand) {
        return InteractionResult::Success;
    }
    InteractionResult::Pass
}

/// `Dolphin.mobInteract` (`Dolphin`): an `ItemTags.FISHES` item in hand is eaten
/// (`DOLPHIN_EAT` plays) and consumed. A baby that `canAgeUp` (`AgeableMob`,
/// `isBaby && !isAgeLocked`) takes it as food: `ageUp(getSpeedUpSecondsWhenFeeding(-age), true)`
/// (`AgeableMob`). Any other dolphin sets `gotFish`.
fn dolphin_feed(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let (is_dolphin, can_age_up, age) = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => (matches!(m.variant, MobVariant::Dolphin { .. }), m.can_age_up(), m.age),
        _ => (false, false, 0),
    };
    if !is_dolphin {
        return false;
    }
    let held = crate::mobs::interact::held_stack(server, player_id, hand);
    if held.count <= 0 || !item_in_fishes_tag(held.item.name()) {
        return false;
    }
    crate::mobs::interact::play_mob_sound_default(server, eid, "minecraft:entity.dolphin.eat");
    if can_age_up {
        // `getSpeedUpSecondsWhenFeeding(int)`: `ticksUntilAdult / 20 * 0.1F`, truncated to int.
        let seconds = ((-age / 20) as f32 * 0.1) as i32;
        if let Some(m) = crate::mobs::interact::mob_mut(server, eid) {
            crate::mobs::age_up(m, seconds.max(0), true);
        }
    } else if let Some(e) = server.entity_of_mut(eid) {
        let mut changed = false;
        if let EntData::Mob(m) = &mut e.data
            && let MobVariant::Dolphin { got_fish, .. } = &mut m.variant
            && !*got_fish
        {
            *got_fish = true;
            changed = true;
        }
        if changed {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                18,
                mc_protocol::metadata::EntityDataValue::Boolean(true),
            ));
        }
    }
    crate::mobs::interact::use_player_item(server, player_id, hand);
    true
}

/// `WaterAnimal.handleAirSupply` (`WaterAnimal` / `AgeableWaterCreature`):
/// fish, squids, glow squids, and tadpoles hold 300 air in water and drain
/// 1/tick out of water, taking 2 `drown` damage every 20 drained ticks.
pub fn water_animal_air_supply_tick(server: &mut beichen_state::ServerState, eid: i32) {
    const WATER_ANIMAL_MAX_AIR: i32 = 300;
    let Some((in_water, dead, no_ai)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => Some((mob.ai.state.in_water, mob.living.dead, mob.no_ai)),
        _ => None,
    }) else {
        return;
    };
    if dead || no_ai {
        return;
    }
    let mut hurt = false;
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if in_water {
                mob.living.air_supply = WATER_ANIMAL_MAX_AIR;
            } else {
                mob.living.air_supply -= 1;
                if mob.living.air_supply <= -20 {
                    mob.living.air_supply = 0;
                    hurt = true;
                }
            }
        }
    }
    if hurt {
        let src = beichen_combat::health::mk_simple_source("minecraft:drown");
        crate::mobs::hurt_mob(server, eid, &src, 2.0, None);
    }
}

/// Whether the item `name` is in `#minecraft:fishes` (`ItemTags.FISHES`).
fn item_in_fishes_tag(name: &str) -> bool {
    let Some(id) = mc_data::registry::protocol_id("minecraft:item", name) else { return false };
    mc_data::tags::get("minecraft:item", "minecraft:fishes").is_some_and(|ids| ids.contains(&id))
}

/// `Bucketable.getBucketItemStack()` (`Bucketable`): the filled
/// bucket item per bucketable type (`Items`, the tadpole's
/// `TADPOLE_BUCKET`).
pub fn bucket_item_for(name: &str) -> Option<&'static str> {
    match name {
        "minecraft:cod" => Some("minecraft:cod_bucket"),
        "minecraft:salmon" => Some("minecraft:salmon_bucket"),
        "minecraft:tropical_fish" => Some("minecraft:tropical_fish_bucket"),
        "minecraft:pufferfish" => Some("minecraft:pufferfish_bucket"),
        "minecraft:axolotl" => Some("minecraft:axolotl_bucket"),
        "minecraft:tadpole" => Some("minecraft:tadpole_bucket"),
        // `SulfurCube.getBucketItemStack` (`SulfurCube`).
        "minecraft:sulfur_cube" => Some("minecraft:sulfur_cube_bucket"),
        _ => None,
    }
}

/// `Bucketable.getPickupSound()` (`AbstractFish`,
/// `Axolotl`, `Tadpole`,
/// `SulfurCube.getPickupSound` `SulfurCube`).
pub fn pickup_sound(name: &str) -> &'static str {
    match name {
        "minecraft:axolotl" => "minecraft:item.bucket.fill_axolotl",
        "minecraft:tadpole" => "minecraft:item.bucket.fill_tadpole",
        "minecraft:sulfur_cube" => "minecraft:item.bucket.fill_sulfur_cube",
        _ => "minecraft:item.bucket.fill_fish",
    }
}

/// `MobBucketItem`'s `emptySound` per bucket item (`Items`,
/// keyed by the BUCKET the player holds): the sound
/// `MobBucketItem.playEmptySound` plays when the mob is released.
pub fn empty_sound(bucket: &str) -> &'static str {
    match bucket {
        "minecraft:axolotl_bucket" => "minecraft:item.bucket.empty_axolotl",
        "minecraft:tadpole_bucket" => "minecraft:item.bucket.empty_tadpole",
        "minecraft:sulfur_cube_bucket" => "minecraft:item.bucket.empty_sulfur_cube",
        _ => "minecraft:item.bucket.empty_fish",
    }
}

/// `Bucketable.saveToBucketTag` (`Bucketable`) for a live mob:
/// the `BUCKET_ENTITY_DATA` compound (`Bucketable.saveDefaultDataToBucketTag`
/// keys, `Bucketable`, plus the per-type `Age`/`AgeLocked` of
/// `Tadpole.saveToBucketTag` `Tadpole` and
/// `Axolotl.saveToBucketTag` `Axolotl`). The variant components ([`save_variant_components`]) and the
/// bucket's `CUSTOM_NAME` are copied by the caller; the axolotl `HuntingCooldown` (no brain-memory model) is not written.
/// `None` for a non-bucketable mob.
pub fn save_to_bucket_tag(server: &beichen_state::ServerState, eid: i32) -> Option<mc_nbt::Compound> {
    let name = crate::mobs::interact::mob_name(server, eid)?;
    bucket_item_for(name)?;
    let mob = crate::mobs::interact::mob_ref(server, eid)?;
    let e = server.entity_of(eid)?;
    let mut tag = mc_nbt::Compound::new();
    if mob.no_ai {
        tag.insert("NoAI", mc_nbt::Tag::Byte(1));
    }
    if e.silent {
        tag.insert("Silent", mc_nbt::Tag::Byte(1));
    }
    if e.no_gravity {
        tag.insert("NoGravity", mc_nbt::Tag::Byte(1));
    }
    if e.permanently_invulnerable {
        tag.insert("Invulnerable", mc_nbt::Tag::Byte(1));
    }
    if mob.persistence_required {
        tag.insert("PersistenceRequired", mc_nbt::Tag::Byte(1));
    }
    tag.insert("Health", mc_nbt::Tag::Float(mob.living.health));
    if name == "minecraft:tadpole" || name == "minecraft:axolotl" {
        tag.insert("Age", mc_nbt::Tag::Int(mob.age));
        tag.insert("AgeLocked", mc_nbt::Tag::Byte(mob.age_locked as i8));
    }
    // `SulfurCube.saveToBucketTag` (`SulfurCube`): lowercase
    // `age`/`age_locked` keys on top of the `Bucketable` defaults.
    if name == "minecraft:sulfur_cube" {
        tag.insert("age", mc_nbt::Tag::Int(mob.age));
        tag.insert("age_locked", mc_nbt::Tag::Byte(mob.age_locked as i8));
    }
    Some(tag)
}

/// `Bucketable.loadFromBucketTag` (`Bucketable`, the default keys
/// plus the per-type `Age`/`AgeLocked` of `Tadpole` and
/// `Axolotl`) applied to a freshly created mob. The released
/// mob's `setFromBucket(true)` is `AbstractFish`/`Axolotl`'s `FROM_BUCKET`
/// flag (`AbstractFish`), set by the caller.
pub fn load_from_bucket_tag(server: &mut beichen_state::ServerState, eid: i32, tag: &mc_nbt::Compound) {
    let name = crate::mobs::interact::mob_name(server, eid).unwrap_or("");
    let flag = |key: &str| tag.get_byte(key).is_some_and(|b| b != 0);
    let no_ai = flag("NoAI");
    let silent = flag("Silent");
    let no_gravity = flag("NoGravity");
    let invulnerable = flag("Invulnerable");
    let persistence = flag("PersistenceRequired");
    let health = match tag.get("Health") {
        Some(mc_nbt::Tag::Float(h)) => Some(*h),
        _ => None,
    };
    let age = tag.get_int("Age");
    let age_locked = flag("AgeLocked");
    if let Some(e) = server.entity_of_mut(eid) {
        e.silent = silent;
        e.no_gravity = no_gravity;
        e.permanently_invulnerable = invulnerable;
        if let beichen_player::entity::store::EntData::Mob(m) = &mut e.data {
            m.no_ai = no_ai;
            // `loadDefaultDataFromBucketTag` only ever SETS the persistence
            // flag (`Bucketable`), never clears it.
            if persistence {
                m.persistence_required = true;
            }
            if let Some(h) = health {
                // `Bucketable.loadDefaultDataFromBucketTag` (`Bucketable`)
                // calls `LivingEntity.setHealth(tag Health)`, which clamps
                // to `[0, getMaxHealth()]` (`LivingEntity`, `Mth.clamp`):
                // a pufferfish bucket carrying Health 7.0 releases at 3.0.
                // The bound is the mob's live `max_health` attribute, so a
                // customised max is honoured rather than the type default.
                // Written as comparisons (not `f32::clamp`) to mirror
                // `Mth.clamp` exactly: NaN propagates, and a negative
                // custom max cannot panic.
                let max_health = m.living.max_health();
                m.living.health = if h < 0.0 {
                    0.0
                } else if h > max_health {
                    max_health
                } else {
                    h
                };
            }
            match name {
                // `Axolotl.loadFromBucketTag` (`Axolotl`):
                // `setAge(tag.getIntOr("Age", 0))` always applies.
                "minecraft:axolotl" => {
                    m.age = age.unwrap_or(0);
                    m.age_locked = age_locked;
                }
                // `Tadpole.loadFromBucketTag` (`Tadpole`):
                // `tag.getInt("Age").ifPresent(this::setAge)` keeps the
                // current age when the tag lacks one.
                "minecraft:tadpole" => {
                    if let Some(a) = age {
                        m.age = a;
                    }
                    m.age_locked = age_locked;
                }
                // `SulfurCube.loadFromBucketTag` (`SulfurCube`):
                // `setAge(tag.getIntOr("age", 0))` / `setAgeLocked(...)` —
                // lowercase keys, defaults applied unconditionally.
                "minecraft:sulfur_cube" => {
                    m.age = tag.get_int("age").unwrap_or(0);
                    m.age_locked = flag("age_locked");
                }
                _ => {}
            }
        }
    }
}

/// The variant components `saveToBucketTag` copies onto the bucket: `Axolotl.saveToBucketTag` copies
/// `AXOLOTL_VARIANT` (`Axolotl`), `Salmon.saveToBucketTag` `SALMON_SIZE` (`Salmon`),
/// `TropicalFish.saveToBucketTag` the pattern and both colors (`TropicalFish`; the packed variant is
/// `pattern & 0xFFFF | baseColor << 16 | patternColor << 24`, `TropicalFish`).
pub fn save_variant_components(mob: &MobData, bucket: &mut mc_protocol::item::ItemStack) {
    use mc_protocol::item::DataComponent;
    match &mob.variant {
        MobVariant::Axolotl { variant, .. } => {
            bucket.patch.set(mc_data::components::AXOLOTL_VARIANT, DataComponent::VariantId(*variant));
        }
        MobVariant::Salmon { size, .. } => {
            bucket.patch.set(mc_data::components::SALMON_SIZE, DataComponent::VariantId(*size));
        }
        MobVariant::TropicalFish { variant, .. } => {
            bucket.patch.set(mc_data::components::TROPICAL_FISH_PATTERN, DataComponent::VariantId(variant & 0xFFFF));
            bucket.patch.set(mc_data::components::TROPICAL_FISH_BASE_COLOR, DataComponent::DyeColorValue((variant >> 16) & 0xFF));
            bucket.patch.set(mc_data::components::TROPICAL_FISH_PATTERN_COLOR, DataComponent::DyeColorValue((variant >> 24) & 0xFF));
        }
        _ => {}
    }
}

/// `Axolotl/Salmon/TropicalFish.applyImplicitComponents` (`Axolotl`, `Salmon`,
/// `TropicalFish`) from the bucket stack, run by `EntityType.createDefaultStackConfig` before the
/// bucket tag loads (`MobBucketItem.spawn`, `MobBucketItem`). Absent components change nothing.
pub fn apply_variant_components(mob: &mut MobData, stack: &mc_protocol::item::ItemStack) {
    use mc_protocol::item::DataComponent;
    let id = |name: &str| match stack.patch.get_named(name) {
        Some(DataComponent::VariantId(v)) | Some(DataComponent::DyeColorValue(v)) => Some(*v),
        _ => None,
    };
    match &mut mob.variant {
        MobVariant::Axolotl { variant, .. } => {
            if let Some(v) = id("axolotl/variant") {
                *variant = v;
            }
        }
        MobVariant::Salmon { size, .. } => {
            if let Some(v) = id("salmon/size") {
                *size = v;
            }
        }
        MobVariant::TropicalFish { variant, .. } => {
            let mut pattern = *variant & 0xFFFF;
            let mut base = (*variant >> 16) & 0xFF;
            let mut pattern_color = (*variant >> 24) & 0xFF;
            if let Some(v) = id("tropical_fish/pattern") {
                pattern = v & 0xFFFF;
            }
            if let Some(v) = id("tropical_fish/base_color") {
                base = v & 0xFF;
            }
            if let Some(v) = id("tropical_fish/pattern_color") {
                pattern_color = v & 0xFF;
            }
            *variant = pattern | base << 16 | pattern_color << 24;
        }
        _ => {}
    }
}

/// `Bucketable.setFromBucket(true)` on a fresh bucket release
/// (`AbstractFish.setFromBucket` `AbstractFish`,
/// `Axolotl.setFromBucket`). `Tadpole.setFromBucket` is a no-op and
/// `Tadpole.fromBucket()` is constant `true` (`Tadpole`).
pub fn set_from_bucket(mob: &mut MobData) {
    match &mut mob.variant {
        MobVariant::Cod { from_bucket, .. }
        | MobVariant::Salmon { from_bucket, .. }
        | MobVariant::TropicalFish { from_bucket, .. }
        | MobVariant::Pufferfish { from_bucket, .. }
        | MobVariant::Axolotl { from_bucket, .. }
        // `SulfurCube.setFromBucket` (`SulfurCube`).
        | MobVariant::SulfurCube { from_bucket, .. } => *from_bucket = true,
        _ => {}
    }
}

/// `X.getBreedOffspring` type for the family (`Squid`/`GlowSquid`/`Dolphin`
/// are `AgeableWaterCreature`s; the fish are not ageable and do not breed).
pub fn offspring_type(name: &str) -> Option<&'static str> {
    match name {
        "minecraft:squid" => Some("minecraft:squid"),
        "minecraft:glow_squid" => Some("minecraft:glow_squid"),
        "minecraft:dolphin" => Some("minecraft:dolphin"),
        _ => None,
    }
}

#[cfg(test)]
mod fish_goal_tests {
    use super::register_goals;
    use beichen_player::entity::living::MobData;

    /// `AbstractFish.registerGoals` (`AbstractFish`): PanicGoal at 0, AvoidEntityGoal at 2 and FishSwimGoal at
    /// 4, and no FloatGoal (`WaterAnimal` adds no goals, so no float goal enters the set).
    #[test]
    fn cod_has_panic_avoid_and_swim_and_no_float_goal() {
        let mut mob = MobData::new("minecraft:cod").expect("cod");
        register_goals("minecraft:cod", &mut mob);
        let at = |p: i32| mob.ai.goals.available.iter().filter(|g| g.priority == p).count();
        assert_eq!(at(0), 1, "PanicGoal only at priority 0: AbstractFish adds no FloatGoal");
        assert_eq!(at(2), 1, "AvoidEntityGoal at priority 2 (AbstractFish)");
        assert_eq!(at(4), 1, "FishSwimGoal at priority 4 (AbstractFish)");
        assert_eq!(mob.ai.goals.available.len(), 3, "exactly Panic, Avoid and FishSwim");
    }
}
