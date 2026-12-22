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
use beichen_gameplay_world::WorldOps as _;
#[allow(unused_imports)]
use crate::mobs::*;
#[allow(unused_imports)]
use super::*;

/// `LivingEntity.aiStep` jump block (`LivingEntity`) +
/// `2615-2622`, `travelInAir` `2422-2445`) for store mobs.
///
/// The `moveRelative(getFrictionInfluencedSpeed(blockFriction), input)` term
/// and `jumpFromGround` are applied to the velocity here; the collision move,
/// gravity and friction tail are `mc_physics::step_living`, which reproduces
/// vanilla's `move` + `movementY -= gravity` + `* friction` tail exactly.
pub(crate) fn travel(server: &mut beichen_state::ServerState, eid: i32) {
    // Per-type movement overrides. Vanilla runs the custom move controls in
    // `Mob.serverAiStep` (before `travel`) and `Phantom.travel` replaces the
    // whole `travelInAir` branch; the port has no per-type control slot, so
    // both are applied from here, before the shared body reads its inputs.
    if let Some(name) = server.entity_of(eid).map(|e| match &e.data {
        EntData::Mob(mob) => mob.type_name(),
        _ => "",
    }) {
        match name {
            // `Slime.SlimeMoveControl.tick` (`Slime`).
            "minecraft:slime" | "minecraft:magma_cube" => slime::move_control_step(server, eid),
            // `SulfurCube.SulfurCubeMobMoveControl.tick`
            // (`SulfurCube`).
            "minecraft:sulfur_cube" => sulfur_cube::move_control_step(server, eid),
            // `Phantom.travel` (`Phantom`) — `travelFlying`, plus
            // the `PhantomMoveControl` (`Phantom`).
            "minecraft:phantom" => {
                phantom::travel_flying(server, eid);
                return;
            }
            // `Ghast.travel` (`Ghast`) — `travelFlying(input, 0.02F)`.
            "minecraft:ghast" => {
                ghast::travel_flying(server, eid);
                return;
            }
            // `HappyGhast.travel` (`HappyGhast`) — the same
            // gravity-free flying step. A harnessed body with a controlling
            // player turns with the rider (`tickRidden`) and the
            // client drives the motion (`travelRidden` zero-delta branch).
            "minecraft:happy_ghast" => {
                if happy_ghast::travel_rodden(server, eid) {
                    return;
                }
                happy_ghast::travel_flying(server, eid);
                return;
            }
            // `Vex.tick` sets `noPhysics` for the whole tick (`Vex`),
            // so `Entity.move` bypasses collisions (`VexMoveControl` runs
            // first).
            "minecraft:vex" => {
                illager::travel_vex(server, eid);
                return;
            }
            // `Shulker` has a zero delta movement and a no-op
            // `setDeltaMovement` (`Shulker`); the position snaps
            // to the block grid.
            "minecraft:shulker" => {
                shulker::travel_shulker(server, eid);
                return;
            }
            // `Squid.travel` (`Squid`): `move(SELF, getDeltaMovement())` with no
            // gravity or drag; GlowSquid inherits it (`GlowSquid`).
            "minecraft:squid" | "minecraft:glow_squid" => {
                water::squid_travel(server, eid);
                return;
            }
            // `Guardian.travelInWater` (`Guardian`) in water; on
            // land the generic `travelInAir` path below runs.
            "minecraft:guardian" | "minecraft:elder_guardian" => {
                guardian::travel_guardian(server, eid);
                if server
                    .entity_of(eid)
                    .map(|e| match &e.data {
                        EntData::Mob(mob) => mob.ai.state.in_water,
                        _ => false,
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
            // `WitherBoss.travel` (`WitherBoss` — plain `LivingEntity.travel`
            // with the FlyingMoveControl's deltaMovement; the flying step
            // applies the same gravity-free air drag the ghast uses).
            "minecraft:wither" => {
                wither::travel_flying(server, eid);
                return;
            }
            // `LivingEntity.travelRidden`
            // (`LivingEntity`) — a
            // horse-family mob with a controlling player
            // rider: `tickRidden` (rotation + jump
            // bookkeeping) and the client-authoritative
            // zero-delta branch (the rider is a live
            // client; the motion arrives via
            // `handle_move_vehicle`).
            "minecraft:horse"
            | "minecraft:donkey"
            | "minecraft:mule"
            | "minecraft:skeleton_horse"
            | "minecraft:zombie_horse"
            | "minecraft:llama"
            | "minecraft:trader_llama"
            | "minecraft:camel" | "minecraft:camel_husk" => {
                if horse::travel_rodden(server, eid) {
                    return;
                }
            }
            // `LivingEntity.travelRidden` (`LivingEntity`)
            // — a rod-steered pig/strider with a controlling player
            // rider: rotation + `steering.tickBoost()`, then the
            // client-authoritative zero-delta branch (motion arrives
            // via `handle_move_vehicle`); the ridden branch replaces
            // the AI travel (`LivingEntity`).
            "minecraft:pig" | "minecraft:strider" => {
                if steer::travel_rodden(server, eid) {
                    return;
                }
            }
            // `AbstractNautilus.tickRidden` (`AbstractNautilus`): a
            // saddled nautilus with a player rider turns with them; the jump is
            // client-simulated, so the zero-delta branch applies.
            "minecraft:nautilus" | "minecraft:zombie_nautilus" => {
                if nautilus::travel_rodden(server, eid) {
                    return;
                }
            }
            _ => {}
        }
    }
    if server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.no_ai))
    {
        return;
    }
    // `LivingEntity.travel` dispatches to `travelFallFlying` before the air
    // and fluid branches (`LivingEntity`), so a gliding mob
    // never runs the gravity/friction body below.
    let gliding = server
        .entity_of(eid)
        .map(|e| matches!(&e.data, EntData::Mob(m) if m.living.fall_flying))
        .unwrap_or(false);
    if gliding {
        // `travelFallFlying` handles the climbable arm itself (it stops the
        // flight and falls through to the air pass).
        if beichen_gameplay_world::glide::travel_fall_flying(server, eid) {
            return;
        }
    }
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
    let getter = beichen_world::chunk_map::CachedWorld4x4::new(world);
    let (gravity, step_height, half, omnidirectional, is_allay) = {
        let EntData::Mob(mob) = &mut e.data else { return };
        // The collision box is the mob's live `EntityDimensions` (`mob.dims()`:
        // baby scale, slime size, pose boxes), not the registry default.
        let (w, h) = mob.dims();
        (
            // `Entity.getGravity()` (`Entity`): `isNoGravity()
            // ? 0.0 : getDefaultGravity()`. `FlyingMoveControl` sets
            // `noGravity` for the whole move (`FlyingMoveControl`),
            // and `Vex.tick` does the same (`Vex`), so a flying mob in
            // a MOVE_TO must not fall.
            if mob.ai.state.no_gravity || (mob.type_name() == "minecraft:bat" && !mob.no_ai) {
                0.0
            } else {
                mob.living.attributes.value_of_now(&mc_rules::attributes::GRAVITY)
            },
            mob.living.attributes.value_of_now(&mc_rules::attributes::STEP_HEIGHT) as f32,
            Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0),
            matches!(mob.type_name(), "minecraft:bee" | "minecraft:parrot" | "minecraft:sulfur_cube"),
            mob.type_name() == "minecraft:allay",
        )
    };

    // --- `LivingEntity.aiStep` jump block ---------------------------------
    let (jumping, xxa, yya, zza, speed, in_water, in_lava, fluid_height, threshold, no_jump_delay) = {
        let EntData::Mob(mob) = &mut e.data else { return };
        let s = &mob.ai.state;
        (
            s.jumping,
            s.xxa,
            s.yya,
            s.zza,
            s.speed,
            s.in_water,
            s.in_lava,
            s.fluid_height,
            s.fluid_jump_threshold,
            mob.no_jump_delay,
        )
    };
    if no_jump_delay > 0 {
        if let EntData::Mob(mob) = &mut e.data {
            mob.no_jump_delay -= 1;
        }
    }
    if jumping {
        let in_water_and_has_fluid_height = in_water && fluid_height > 0.0;
        let (jump_power, cube_kind, cube_size) = {
            let EntData::Mob(mob) = &e.data else { return };
            // `getJumpPower()` = JUMP_STRENGTH * blockJumpFactor (1.0 for the
            // ported blocks) + jump-boost power.
            let mut p = mob
                .living
                .attributes
                .value_of_now(&mc_rules::attributes::JUMP_STRENGTH) as f32;
            if let Some(inst) = mob
                .living
                .effects
                .get(&health::effect_id("minecraft:jump_boost"))
            {
                p += 0.1 * (inst.amplifier as f32 + 1.0);
            }
            let cube_kind = cubemob::CubeKind::of(mob.type_name());
            let cube_size = mob.ai.state.slime_size;
            // `MagmaCube.jumpFromGround` (`MagmaCube`): `getJumpPower() + getSize() * 0.1F`.
            if let Some(kind) = cube_kind {
                p += kind.jump_power_bonus(cube_size);
            }
            (p, cube_kind, cube_size)
        };
        let mut jumped = false;
        let mut liquid_push = 0.0f64;
        let mut lava_vy = None;
        if !in_water_and_has_fluid_height || (e.on_ground && !(fluid_height > threshold)) {
            let lava_height = if in_lava && !in_water && e.on_ground {
                let feet_now = Vec3::new(e.pos.x, e.pos.y - half.y, e.pos.z);
                lava_fluid_height(&getter, feet_now, (half.x * 2.0) as f32)
            } else {
                0.0
            };
            if !in_lava || (e.on_ground && !(lava_height > threshold)) {
                if (e.on_ground || (in_water_and_has_fluid_height && fluid_height <= threshold))
                    && no_jump_delay == 0
                {
                    // `jumpFromGround` (`LivingEntity`): `delta.y = max(jumpPower, delta.y)`
                    // behind a `jumpPower > 1e-5` guard. The cube overrides set `delta.y = getJumpPower()`
                    // outright and have no guard (`AbstractCubeMob`, `MagmaCube`).
                    if cube_kind.is_some() {
                        e.vel.y = f64::from(jump_power);
                    } else if jump_power > 1.0e-5 {
                        e.vel.y = e.vel.y.max(f64::from(jump_power));
                    }
                    jumped = true;
                }
            } else {
                // `jumpInLiquid(LAVA)`: `MagmaCube` sets the vertical speed (`MagmaCube`);
                // every other kind takes the `LivingEntity.jumpInLiquid` +0.04 push.
                match cube_kind.and_then(|kind| kind.lava_jump_vy(cube_size)) {
                    Some(vy) => lava_vy = Some(vy),
                    None => liquid_push = 0.03999999910593033,
                }
            }
        } else {
            // `jumpInLiquid(WATER)`: the `LivingEntity` +0.04 push (`MagmaCube` keeps it, `MagmaCube`).
            liquid_push = 0.03999999910593033;
        }
        // `noJumpDelay = 10` follows `jumpFromGround` only (`LivingEntity`); the liquid
        // jumps leave it untouched.
        if jumped {
            if let EntData::Mob(mob) = &mut e.data {
                mob.no_jump_delay = 10;
            }
        }
        match lava_vy {
            Some(vy) => e.vel.y = vy,
            None => e.vel.y += liquid_push,
        }
    } else if let EntData::Mob(mob) = &mut e.data {
        mob.no_jump_delay = 0;
    }

    // --- `handleRelativeFrictionAndCalculateMovement` ----------------------
    let feet = Vec3::new(e.pos.x, e.pos.y - half.y, e.pos.z);
    // `travelInAir` (`LivingEntity`) passes the
    // `computeModifiedFriction(getFriction(), FRICTION_MODIFIER)` of the
    // below block to both `getFrictionInfluencedSpeed` and the drag tail.
    let block_friction = if e.on_ground {
        mc_physics::compute_modified_friction(
            getter
                .block_state(mc_physics::fluid::on_pos(feet, 0.500_001))
                .physics()
                .friction,
            1.0,
        )
    } else {
        1.0
    };
    // `travel` → `shouldTravelInFluid` (`LivingEntity`): a body in water that does not stand on
    // the fluid takes `travelInFluid` → `travelInWater` instead of the land/air friction below.
    // `isFalling` and `oldY` are read at the start of `travelInFluid`, before the input is added. The
    // water-walker attribute and the dolphins-grace drag are the mob's own.
    let lava_standable = matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:strider");
    let fluid_travel = in_water || (in_lava && !lava_standable);
    let water_travel = fluid_travel && in_water;
    let lava_travel = fluid_travel && !in_water;
    let is_falling_w = e.vel.y <= 0.0;
    let old_y = e.pos.y;
    let (ww, slow_w) = match &e.data {
        EntData::Mob(m) => (
            m.living.attributes.value_now("water_movement_efficiency") as f32,
            if m.living.effects.contains_key(&health::effect_id("minecraft:dolphins_grace")) {
                0.96f32
            } else {
                0.8f32
            },
        ),
        _ => (0.0f32, 0.8f32),
    };
    // `moveRelative(this.getFrictionInfluencedSpeed(blockFriction), input)`
    // (`LivingEntity`): the scale is `getFrictionInfluencedSpeed`
    //  — `0.21600002F / (blockFriction³)` above the `0.6` gate,
    // plain `getSpeed()` at or below it — and `getFlyingSpeed`
    // while airborne (`getSpeed() * 0.1F` only for a player-controlled mob,
    // whose travel is `travel_rodden` above; `0.02F` otherwise). The raw
    // movement speed must never be the air input: `AbstractCubeMob.setSize`
    // scales `MOVEMENT_SPEED` by size (`AbstractCubeMob`,
    // `0.2F + 0.1F * size`), so a size-4 cube's `0.6` would accelerate it to
    // several blocks per tick mid-fall — it flew off the `mob_fall` platform
    // before it could land.
    let speed_in = if fluid_travel {
        0.0
    } else if is_allay && !e.on_ground {
        speed as f64
    } else {
        mc_physics::friction_influenced_speed(e.on_ground, block_friction, speed, false) as f64
    };
    // `Entity.moveRelative` → `getInputVector(input, speed, yRot)`.
    let input = Vec3::new(xxa as f64, yya as f64, zza as f64);
    let len_sqr = input.x * input.x + input.y * input.y + input.z * input.z;
    if len_sqr >= 1.0e-7 {
        let scaled = if len_sqr > 1.0 {
            let len = len_sqr.sqrt();
            Vec3::new(input.x / len, input.y / len, input.z / len)
        } else {
            input
        };
        let (sx, sy, sz) = (scaled.x * speed_in, scaled.y * speed_in, scaled.z * speed_in);
        // `Entity.getInputVector` (`Entity`): `Mth.sin`/`Mth.cos` of the float product `yRot * 0.017453292F`.
        let rad = e.y_rot * 0.017_453_292_f32;
        let sin = f64::from(mc_rules::mth::sin(f64::from(rad)));
        let cos = f64::from(mc_rules::mth::cos(f64::from(rad)));
        e.vel.x += sx * cos - sz * sin;
        e.vel.y += sy;
        e.vel.z += sz * cos + sx * sin;
    }

    // --- `handleOnClimbable` (`LivingEntity`) --------------
    // Runs inside `handleRelativeFrictionAndCalculateMovement` between
    // `moveRelative` and the move: while on a climbable the horizontal
    // velocity is clamped to ±0.15, the drop to -0.15 and the fall distance
    // reset (so climbing never causes fall damage).
    let on_climbable = match &e.data {
        EntData::Mob(m) => match spider::on_climbable(m) {
            Some(climbing) => climbing,
            None => getter
                .block_state(BlockPos::new(
                    feet.x.floor() as i32,
                    feet.y.floor() as i32,
                    feet.z.floor() as i32,
                ))
                .is_in_tag("minecraft:climbable"),
        },
        _ => false,
    };
    if on_climbable && !fluid_travel {
        e.vel.x = e.vel.x.clamp(-0.15000000596046448, 0.15000000596046448);
        e.vel.z = e.vel.z.clamp(-0.15000000596046448, 0.15000000596046448);
        e.vel.y = e.vel.y.max(-0.15000000596046448);
        e.fall_distance = 0.0;
    }

    let mut kin = Kinematics {
        pos: e.pos,
        vel: e.vel,
        step_height,
        on_ground: e.on_ground,
        half,
        in_ground: false,
        tick_count: e.tick_count(),
        gravity_override: Some(gravity),
        acceleration_power: 0.0,
        water_inertia_override: None,
        no_physics: false,
        kind: StepKind::Living,
    };
    // `Strider.canStandOnFluid` returns true for lava (`Strider`):
    // lava source blocks then contribute their half-block collision shape
    // (`LiquidBlock`). All other mobs pass `false`.
    let can_stand_on_lava = matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:strider");
    // `Attributes.FRICTION_MODIFIER` / `Attributes.AIR_DRAG_MODIFIER`
    // (`Attributes`) — the per-entity values, passed as
    // `float` exactly like vanilla's `(float)getAttributeValue(...)` cast
    // (`LivingEntity`).
    let (friction_modifier, air_drag_modifier) = match &e.data {
        EntData::Mob(m) => (
            m.living.attributes.value_now("minecraft:friction_modifier") as f32,
            m.living.attributes.value_now("minecraft:air_drag_modifier") as f32,
        ),
        _ => (1.0, 1.0),
    };
    let mut bounced_flag = false;
    // `Entity.move` (`Entity`): a pending `stuckSpeedMultiplier`
    // (`makeStuckInBlock`, `Entity`) scales this move's delta
    // and clears.
    if e.stuck_speed_multiplier.x * e.stuck_speed_multiplier.x
        + e.stuck_speed_multiplier.y * e.stuck_speed_multiplier.y
        + e.stuck_speed_multiplier.z * e.stuck_speed_multiplier.z
        > 1.0e-7
    {
        let m = e.stuck_speed_multiplier;
        kin.vel = Vec3::new(kin.vel.x * m.x, kin.vel.y * m.y, kin.vel.z * m.z);
        e.stuck_speed_multiplier = Vec3::default();
    }
    let pre_vel = kin.vel;
    let r = if water_travel {
        mc_physics::step_travel_in_water(
            &mut kin,
            &getter,
            input,
            speed,
            e.y_rot,
            ww,
            e.on_ground,
            slow_w,
            on_climbable,
            gravity,
            is_falling_w,
            old_y,
        )
    } else if lava_travel {
        // `isInShallowFluid(LAVA)` (`LivingEntity`): the lava surface above the feet against the jump threshold.
        let shallow = lava_fluid_height(&getter, feet, (half.x * 2.0) as f32) <= threshold;
        mc_physics::step_travel_in_lava(&mut kin, &getter, input, e.y_rot, shallow, gravity, is_falling_w, old_y)
    } else {
        mc_physics::step_living_full(
            &mut kin,
            &getter,
            can_stand_on_lava,
            friction_modifier,
            air_drag_modifier,
            omnidirectional,
        )
    };
    // `Entity.move`'s `restituteMovementAfterCollisions` (`Entity`,
    // `808-855`): the 26.2 bounce, applied to the tick's move outcome before the
    // velocity is stored. `getOnPosLegacy()` (`Entity` =
    // `getOnPos(0.2)`) supplies the effect block; `isSuppressingBounce()`
    // (`Entity`) is the sneaking flag, which mobs never set.
    {
        let feet = Vec3::new(e.pos.x, e.pos.y - half.y, e.pos.z);
        let effect_pos = mc_physics::fluid::on_pos(feet, 0.2);
        let effect_state = getter.block_state(effect_pos);
        let coll = mc_physics::MoveCollisions::from_move(pre_vel, r.applied);
        if !fluid_travel && coll.should_restitute(pre_vel) {
            // The bounce reads `getDeltaMovement()` *after* `travelInAir`'s
            // tail (`LivingEntity`) and before `move`'s clip —
            // the tail applied to the tick's incoming intent, never the
            // pre-tail velocity (skipping gravity there inflates jump apexes).
            let air_drag = mc_physics::compute_modified_friction(0.91, air_drag_modifier);
            let block_friction = if e.on_ground {
                mc_physics::compute_modified_friction(
                    getter
                        .block_state(mc_physics::fluid::on_pos(feet, 0.500_001))
                        .physics()
                        .friction,
                    friction_modifier,
                )
            } else {
                1.0
            };
            let friction = block_friction * air_drag;
            // `verticalFriction = omnidirectionalAirMover() ? airDrag : …0.98…`
            // (`LivingEntity`), the same pick `step_living_full` makes.
            let vertical_friction = if omnidirectional {
                air_drag
            } else {
                mc_physics::compute_modified_friction(0.98, air_drag_modifier)
            };
            // Vanilla's order is `move` first and the gravity/drag tail
            // second: `handleRelativeFrictionAndCalculateMovement` returns
            // `getDeltaMovement()` after `Entity.move` ran
            // (`LivingEntity`), and only then does
            // `travelInAir` subtract gravity and scale
            // . `Entity.move`'s restitution
            // (`Entity`) therefore reads the tick's INTENT delta,
            // so `current` is `pre_vel`, and the tail is applied to the
            // restituted result below. Doing it the other way round (tail,
            // then restitution) stored exactly 0.0 on a landing tick where the
            // oracle prints `(0 - 0.08) * 0.98 = -0.0784000015258789`.
            //
            // With no vertical collision `after == pre_vel`, so this is
            // identical to the old `travel_tail_delta(pre_vel, ...)`.
            let current = pre_vel;
            let inp = mc_physics::BounceInput {
                suppressing_bounce: false,
                entity_bounciness: match &e.data {
                    EntData::Mob(m) => m.living.attributes.value_now("minecraft:bounciness"),
                    _ => 0.0,
                },
                gravity: gravity as f64,
                // `Entity.getAirDrag` (`LivingEntity`).
                air_drag: vertical_friction as f64,
                effect_block_restitution: effect_state.physics().bounce_restitution as f64,
                is_living: true,
                effect_block_suppresses: effect_state.is_in_tag("minecraft:suppresses_bounce"),
            };
            let (after, bounced) =
                mc_physics::restitute_movement_after_collisions(&inp, current, current, coll);
            // `travelInAir`'s tail on the restituted delta
            // (`LivingEntity`).
            kin.vel = mc_physics::travel_tail_delta(
                after,
                gravity as f64,
                friction,
                vertical_friction,
            );
            if bounced {
                bounced_flag = true;
            }
        }
    }
    // `Entity.move` (`Entity`): a move of at least one block whose sweep (up to 8 blocks along it) meets water
    // resets the fall distance (`ClipContext.Block.FALLDAMAGE_RESETTING`, `Fluid.WATER`), before `checkFallDamage` banks
    // the descent. A mob that falls into water and lands on the bottom in one move takes no fall damage.
    let applied = r.applied;
    let applied_len_sq = applied.x * applied.x + applied.y * applied.y + applied.z * applied.z;
    if e.fall_distance != 0.0 && applied_len_sq >= 1.0 {
        // `Entity.position()` is the feet (`Entity`); `e.pos` is the body centre, so the sweep starts at the feet.
        let feet = Vec3::new(e.pos.x, e.pos.y - half.y, e.pos.z);
        let len = applied_len_sq.sqrt();
        let check = len.min(8.0);
        let to = Vec3::new(
            feet.x + applied.x / len * check,
            feet.y + applied.y / len * check,
            feet.z + applied.z / len * check,
        );
        if mc_physics::clip_blocks(feet, to, &getter, mc_physics::ShapeMode::FallDamageResetting, mc_physics::FluidMode::Water)
            .is_some()
        {
            e.fall_distance = 0.0;
        }
    }
    e.pos = kin.pos;
    e.vel = kin.vel;
    // `LivingEntity.travelInFluid` → `floatInLiquidWhileRidden(FluidTags.ENTITY_FLOATABLE)`
    // (`LivingEntity`, 26.3): a rider-carrying mob that is in water
    // (`travelInFluid` runs only in a liquid) and whose `ENTITY_FLOATABLE` (water) height is
    // deeper than `getFluidJumpThreshold()` gets `+0.04` vertical. Lava holds no water height,
    // so the lava branch never floats. The tag gate is `CAN_FLOAT_WHILE_RIDDEN`
    // (`minecraft:can_float_while_ridden`, entity_type). The water height is the tick-start
    // state, not re-measured after the move.
    if in_water
        && fluid_height > threshold
        && !e.passengers.is_empty()
        && match &e.data {
            EntData::Mob(m) => mc_data::registry::protocol_id("minecraft:entity_type", m.type_name())
                .is_some_and(|id| {
                    mc_data::tags::contains("minecraft:entity_type", "minecraft:can_float_while_ridden", id as u16)
                }),
            _ => false,
        }
    {
        e.vel.y += 0.03999999910593033;
    }
    e.on_ground = r.on_ground;
    // `handleRelativeFrictionAndCalculateMovement`'s lift
    // (`LivingEntity`): pressing against a wall (or jumping)
    // while on a climbable replaces the vertical velocity with `0.2` before
    // the gravity/friction tail, so the tick's stored
    // velocity is `(0.2 - gravity) * 0.98`.
    if (r.flags.horizontal || jumping) && on_climbable {
        e.vel.y = (0.2 - gravity) * 0.98;
    }
    // `Entity.move`'s `horizontalCollision` write (`Entity`).
    if let EntData::Mob(mob) = &mut e.data {
        mob.horizontal_collision = r.flags.horizontal;
    }
    // `Entity.checkFallDamage` (`Entity`): first add this
    // tick's descent (`fallDistance -= ya` in f64 unless in water — the
    // landing tick's movement counts), then a grounded entity runs
    // `Block.fallOn` (`Block`) → `LivingEntity.causeFallDamage`
    // (`LivingEntity`) with the full distance and resets it
    // (`resetFallDistance`). The `on_climbable` branch above already zeroed
    // the distance, so climbing never damages.
    e.fall_distance = mc_rules::fall::accumulate_fall_distance(e.fall_distance, r.applied.y, in_water);
    let mut landing: Option<(f64, mc_data::block::BlockState, BlockPos)> = None;
    if r.on_ground {
        let fell = e.fall_distance;
        e.fall_distance = 0.0;
        if fell > 0.0 {
            // `getOnPosLegacy()` = the block 0.2 below the feet
            // (`Entity`); the store keeps centres.
            let feet_y = e.pos.y - half.y;
            let below = BlockPos::new(
                e.pos.x.floor() as i32,
                (feet_y - 0.20000000298023224).floor() as i32,
                e.pos.z.floor() as i32,
            );
            landing = Some((fell, getter.block_state(below), below));
        }
    }
    let fall = e.fall_distance;
    // `Entity.tickCount++` is NOT here: it belongs to
    // `ServerLevel.tickNonPassenger` (`ServerLevel`), which bumped it
    // before `tick()` — see the entry of [`tick_mob`].
    if let EntData::Mob(mob) = &mut e.data {
        mob.living.fall_distance = fall;
    }
    // Emission inputs, captured while the `entity_and_world_mut` split
    // borrow of `e`/`getter` is still live (it ends here).
    let emit_feet = e.feet_pos();
    let emit_no_vehicle = e.vehicle.is_none();
    let emit_effect_pos = mc_physics::fluid::on_pos(emit_feet, 0.2);
    let emit_effect = getter.block_state(emit_effect_pos);
    // `Entity.getMovementEmission` (`Entity:emitsSounds`): the `EVENTS` mobs (`Squid`, `Bat`, `Breeze`,
    // `Endermite`, `Silverfish`, `Guardian`) never play a step sound.
    let emit_sounds = match &e.data {
        EntData::Mob(m) => !matches!(
            m.type_name(),
            "minecraft:squid" | "minecraft:glow_squid" | "minecraft:bat" | "minecraft:breeze" | "minecraft:endermite"
                | "minecraft:silverfish" | "minecraft:guardian" | "minecraft:elder_guardian"
        ),
        _ => false,
    };
    // `Entity.isFlapping()` (`Entity`, overridden by Bat/Allay/
    // Bee/Parrot/EnderDragon/Phantom/Vex — `Chicken.isFlapping` is
    // fall-distance gated and not modelled).
    let emit_flapping = !r.on_ground
        && match &e.data {
            EntData::Mob(m) => matches!(
                m.type_name(),
                "minecraft:bat"
                    | "minecraft:allay"
                    | "minecraft:bee"
                    | "minecraft:parrot"
                    | "minecraft:phantom"
                    | "minecraft:vex"
            ),
            EntData::Dragon { .. } => true,
            _ => false,
        };
    if bounced_flag {
        // `gameEvent(GameEvent.BOUNCE)` + `syncPosition = true`
        // (`Entity`): `Entity.gameEvent(event)` posts at the
        // entity position with the entity as `Context.sourceEntity`
        // (`Entity`); the `ServerEntity.sendChanges` sync
        // flag is fully wired (`ServerEntity`).
        if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
            tr.sync_position = true;
        }
        let level = server.entity_level(eid);
        let feet = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or(Vec3::ZERO);
        use beichen_world::LevelAccess as _;
        server.level_ctx(level).game_event(
            beichen_world::game_event::GameEvent::BOUNCE,
            feet,
            beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
        );
    }
    // `Entity.applyMovementEmissionAndPlaySound` (`Entity`) —
    // the STEP vibration for this tick's move. Mobs are `MovementEmission`
    // `ALL` (default) or `EVENTS` (Bat/Endermite/Guardian/Breeze/Squid) —
    // never `NONE` (ItemEntity/PrimedTnt/FallingBlock/EndCrystal/Shulker,
    // which do not travel here) — so every mob reaching `travel` emits;
    // riders are excluded by the `!isPassenger()` gate (
    // `tick_riders` moves passengers outside `travel`). `isSwimming` is
    // pose-gated on `isSprinting()` (`Entity.updateSwimming`) and the mob
    // state carries no sprint/swim pose mirror, so the gate reads false
    // here (a sprinting swimmer's suppressed STEP is a documented gap).
    if emit_no_vehicle {
        struct StepEventCapture {
            events: [Option<(
                beichen_world::game_event::GameEvent,
                Vec3,
                beichen_world::game_event::GameEventCtx,
            )>; 2],
            len: usize,
        }
        impl beichen_world::LevelAccess for StepEventCapture {
            fn world(&self) -> &beichen_world::state::World { unreachable!("StepEventCapture::world") }
            fn world_mut(&mut self) -> &mut beichen_world::state::World { unreachable!("StepEventCapture::world_mut") }
            fn behaviors(&self) -> &beichen_world::blocks::BlockBehaviors { unreachable!("StepEventCapture::behaviors") }
            fn world_ticks(&self) -> &beichen_world::ticks::WorldTicks { unreachable!("StepEventCapture::world_ticks") }
            fn world_ticks_mut(&mut self) -> &mut beichen_world::ticks::WorldTicks { unreachable!("StepEventCapture::world_ticks_mut") }
            fn get_block(&self, _: BlockPos) -> mc_data::block::BlockState { unreachable!("StepEventCapture::get_block") }
            fn dimension(&self) -> &mc_protocol::Identifier { unreachable!("StepEventCapture::dimension") }
            fn dimension_name(&self) -> &str { unreachable!("StepEventCapture::dimension_name") }
            fn min_y(&self) -> i32 { unreachable!("StepEventCapture::min_y") }
            fn max_y(&self) -> i32 { unreachable!("StepEventCapture::max_y") }
            fn set_block(&mut self, _: BlockPos, _: mc_data::block::BlockState, _: u32) -> Option<mc_data::block::BlockState> { unreachable!("StepEventCapture::set_block") }
            fn destroy_block(&mut self, _: BlockPos, _: bool, _: Option<beichen_world::update::EntityId>) -> bool { unreachable!("StepEventCapture::destroy_block") }
            fn neighbor_queue(&mut self) -> &mut beichen_world::neighbor::NeighborQueue { unreachable!("StepEventCapture::neighbor_queue") }
            fn broadcast_level_event_at(&mut self, _: i32, _: BlockPos, _: i32) { unreachable!("StepEventCapture::broadcast_level_event_at") }
            fn broadcast_sound_at(&mut self, _: BlockPos, _: &'static str, _: f32, _: f32) { unreachable!("StepEventCapture::broadcast_sound_at") }
            fn broadcast_sound_vec(&mut self, _: Vec3, _: &'static str, _: f32, _: f32) { unreachable!("StepEventCapture::broadcast_sound_vec") }
            fn spawn_item_entity_at(&mut self, _: BlockPos, _: mc_protocol::item::ItemStack) { unreachable!("StepEventCapture::spawn_item_entity_at") }
            fn drop_item_stack_at(&mut self, _: BlockPos, _: mc_protocol::item::ItemStack) { unreachable!("StepEventCapture::drop_item_stack_at") }
            fn push_spawn_request(&mut self, _: beichen_world::spawn::EntitySpawnRequest) { unreachable!("StepEventCapture::push_spawn_request") }
            fn gamerule_int(&self, _: &str) -> i64 { unreachable!("StepEventCapture::gamerule_int") }
            fn difficulty(&self) -> &str { unreachable!("StepEventCapture::difficulty") }
            fn simulation_distance(&self) -> i32 { unreachable!("StepEventCapture::simulation_distance") }
            fn any_player(&self, _: &mut dyn FnMut(&beichen_world::access::PlayerProbe) -> bool) -> bool { unreachable!("StepEventCapture::any_player") }
            fn for_each_player_chunk(&self, _: &mut dyn FnMut(mc_data::math::ChunkPos)) { unreachable!("StepEventCapture::for_each_player_chunk") }
            fn game_event_source(&self, _: beichen_world::update::EntityId) -> Option<beichen_world::game_event::SourceFlags> { unreachable!("StepEventCapture::game_event_source") }
            fn entity_eid_by_uuid(&self, _: uuid::Uuid) -> Option<beichen_world::update::EntityId> { unreachable!("StepEventCapture::entity_eid_by_uuid") }
            fn game_event(
                &mut self,
                event: beichen_world::game_event::GameEvent,
                position: Vec3,
                ctx: beichen_world::game_event::GameEventCtx,
            ) {
                if self.len < self.events.len() {
                    self.events[self.len] = Some((event, position, ctx));
                    self.len += 1;
                }
            }
        }

        let level = server.entity_level(eid);
        let mut tracker = server.entity_of(eid).map(|e| e.step).unwrap_or_default();
        let mut capture = StepEventCapture {
            events: [None, None],
            len: 0,
        };
        let sounds = beichen_world::game_event::step_movement(
            &mut capture,
            &mut tracker,
            eid,
            emit_feet,
            r.applied,
            emit_effect,
            beichen_world::game_event::StepFlags {
                emits_sounds: emit_sounds,
                on_ground: r.on_ground,
                crouching: false,
                swimming: false,
                in_water,
                flapping: emit_flapping,
            },
        );
        if capture.len > 0 {
            use beichen_world::LevelAccess as _;
            let mut ctx = server.level_ctx(level);
            for slot in capture.events[..capture.len].iter().flatten() {
                ctx.game_event(slot.0, slot.1, slot.2);
            }
        }
        if let Some(e) = server.entity_of_mut(eid) {
            e.step = tracker;
        }
        if sounds.walk {
            step_sounds::play_mob_step_sound(server, eid, emit_effect_pos, emit_effect);
            step_sounds::play_mob_amethyst_chime(server, eid, emit_effect);
        }
        if sounds.swim {
            step_sounds::play_mob_swim_sound(server, eid);
        }
        if sounds.splash {
            step_sounds::play_mob_splash_sound(server, eid);
        }
    }
    if let Some((fell, land_on, below)) = landing {
        // `Entity.doCheckFallDamage` (`Entity`): `fallOn` runs first, farmland's trample among
        // them (`FarmlandBlock`), then `gameEvent(HIT_GROUND, this.position, Context.of(this, onState))`
        // .
        let level = server.entity_level(eid);
        let feet = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or(Vec3::ZERO);
        crate::entities::farmland_fall_on(server, level, below, fell, crate::entities::Lander::Entity(eid));
        cause_fall_damage_mob(server, eid, fell, land_on);
        use beichen_world::LevelAccess as _;
        server.level_ctx(level).game_event(
            beichen_world::game_event::GameEvent::HIT_GROUND,
            feet,
            beichen_world::game_event::GameEventCtx::of(Some(eid), Some(land_on)),
        );
    }
}

/// `Entity.checkFallDamage`'s ground branch → `Block.fallOn` for a store mob. Each `causeFallDamage` call the landing
/// block makes ([`mc_rules::fall::landing_events`]) runs [`cause_mob_fall`]; the landing sounds of `PowderSnowBlock.fallOn`
/// and `HoneyBlock.fallOn` play here too, the honey damage sound only when that call hurt.
pub fn cause_fall_damage_mob(server: &mut beichen_state::ServerState, eid: i32, fall_distance: f64, land_on: mc_data::block::BlockState) {
    use mc_rules::fall::LandingEvent;
    spawn_mob_landing_particles(server, eid, fall_distance, land_on);
    let mut damaged = false;
    for event in mc_rules::fall::landing_events(land_on, fall_distance, false) {
        match event {
            LandingEvent::CauseFallDamage { distance, modifier, source } => {
                damaged = cause_mob_fall(server, eid, distance, modifier, source, land_on);
            }
            LandingEvent::Sound(sound) => play_landing_sound(server, eid, sound, 1.0, 1.0),
            LandingEvent::SoundIfDamaged(sound) if damaged => play_landing_sound(server, eid, sound, 0.5, 0.75),
            LandingEvent::SoundIfDamaged(_) => {}
            LandingEvent::EntityEvent(id) => crate::entities::broadcast_entity_event(server, eid, id),
        }
    }
}

/// `LivingEntity.checkFallDamage` block-landing particle burst for store mobs,
/// matching the player path in `beichen-combat/src/health/vitals.rs`.
fn spawn_mob_landing_particles(
    server: &beichen_state::ServerState,
    eid: i32,
    fall: f64,
    land_on: mc_data::block::BlockState,
) {
    if fall <= 0.0 || land_on.0 == 0 {
        return;
    }
    let Some(e) = server.entity_of(eid) else { return };
    let EntData::Mob(mob) = &e.data else { return };
    let safe_fall = mob.living.attributes.value_now("safe_fall_distance").max(0.0);
    if fall <= safe_fall {
        return;
    }
    let count = (150.0 * (0.2 + fall / 15.0).min(2.5)) as i32;
    if count <= 0 {
        return;
    }
    let level = e.level;
    let feet = e.feet_pos();
    use mc_protocol::Encode;
    use mc_protocol::packets::play_clientbound_world as wp;
    let mut body = Vec::with_capacity(64);
    wp::LevelParticles::uniform(
        mc_protocol::metadata::ParticleOptions::named(
            "minecraft:block",
            mc_protocol::metadata::ParticleData::BlockState(land_on.0 as i32),
        ),
        feet.x,
        feet.y,
        feet.z,
        (0.0, 0.0, 0.0),
        0.15,
        count,
    )
    .encode(&mut body);
    let bytes = bytes::Bytes::from(body);
    for viewer in server.players().players.values() {
        if viewer.level != level {
            continue;
        }
        let (dx, dy, dz) = (viewer.pos.x - feet.x, viewer.pos.y - feet.y, viewer.pos.z - feet.z);
        if dx * dx + dy * dy + dz * dz <= 32.0 * 32.0 {
            viewer.conn.send_shared(wp::LevelParticles::ID, bytes.clone());
        }
    }
}

/// A `LandingEvent` sound: `big`/`small` are the landing entity's fall sounds, anything else is a sound id.
pub(crate) fn play_landing_sound(server: &mut beichen_state::ServerState, eid: i32, sound: &str, volume: f32, pitch: f32) {
    let name = match sound {
        "big" | "small" => {
            let hostile = server.entity_of(eid).is_some_and(|e| mc_data::entity::is_monster(e.kind.type_name()));
            match (hostile, sound == "big") {
                (true, true) => "minecraft:entity.hostile.big_fall",
                (true, false) => "minecraft:entity.hostile.small_fall",
                (false, true) => "minecraft:entity.generic.big_fall",
                (false, false) => "minecraft:entity.generic.small_fall",
            }
        }
        other => other,
    };
    interact::play_mob_sound(server, eid, name, volume, pitch);
}

/// `LivingEntity.causeFallDamage(distance, damageModifier, source)` for a store mob (`LivingEntity`) through
/// `mc_rules::fall::cause_fall_damage`: the `#fall_damage_immune` gate, `calculateFallDamage` with the mob's attributes,
/// and the per-type overrides that subtract after the base formula: `Frog` 5 (`Frog`), `Goat` 10
/// (`Goat`). The fall damage gamerule is player-only (`Player.isInvulnerableTo`), so mobs ignore it. No
/// ported mob carries a mace/wind-charge impulse context, so the impulse clamp is `None`. Returns whether it hurt.
pub(crate) fn cause_mob_fall(
    server: &mut beichen_state::ServerState,
    eid: i32,
    distance: f64,
    modifier: f32,
    source: &'static str,
    land_on: mc_data::block::BlockState,
) -> bool {
    // `AbstractHorse.causeFallDamage` (`AbstractHorse`) plays the
    // landing sound for any fall past one block, BEFORE the damage roll and
    // even when the damage comes out zero. `Llama.causeFallDamage`
    // (`Llama`) overrides the whole thing and plays no sound.
    let horse_land = {
        let Some(e) = server.entity_of(eid) else { return false };
        let ty = e.kind.type_name();
        let llama = matches!(ty, "minecraft:llama" | "minecraft:trader_llama");
        if llama || !beichen_gameplay_world::vehicle::is_horse_family(ty) || distance <= 1.0 {
            None
        } else {
            let baby = matches!(&e.data, EntData::Mob(m) if mob_is_baby(m));
            Some(if baby { "minecraft:entity.baby_horse.land" } else { "minecraft:entity.horse.land" })
        }
    };
    if let Some(sound) = horse_land {
        // `playSound(SoundEvents.HORSE_LAND, 0.4F, 1.0F)`.
        interact::play_mob_sound(server, eid, sound, 0.4, 1.0);
    }
    let llama_fall = {
        let Some(e) = server.entity_of(eid) else { return false };
        matches!(e.kind.type_name(), "minecraft:llama" | "minecraft:trader_llama")
    };
    // The passengers this fall has to reach (`getPassengers()`).
    let riders: Vec<i32> = server.entity_of(eid).map(|e| e.passengers.clone()).unwrap_or_default();
    let (name, safe, mult, immune, pos_y) = {
        let Some(e) = server.entity_of_mut(eid) else { return false };
        let EntData::Mob(mob) = &mut e.data else { return false };
        (
            mob.type_name(),
            mob.living.attributes.value("safe_fall_distance"),
            mob.living.attributes.value("fall_damage_multiplier"),
            // `is(EntityTypeTags.FALL_DAMAGE_IMMUNE)` (`LivingEntity`).
            mc_data::entity::EntityType::from_name(mob.type_name())
                .is_some_and(|t| mc_data::tags::contains("minecraft:entity_type", "fall_damage_immune", t.0)),
            e.pos.y,
        )
    };
    let damage = mc_rules::fall::cause_fall_damage(distance, pos_y, None, modifier, safe, mult, immune).0;
    let dmg = damage
        - match name {
            "minecraft:frog" => 5,
            "minecraft:goat" => 10,
            _ => 0,
        };
    if dmg <= 0 {
        // `Entity.causeFallDamage` (`Entity`): with no damage of
        // its own the entity still forwards the fall to its passengers, and the
        // llama's >= 6 gate lives in the damage branch below.
        if !llama_fall {
            propagate_fall_to_passengers(server, &riders, distance, modifier, source, land_on);
        }
        return false;
    }
    // `getFallDamageSound(dmg)` (`LivingEntity`): big above
    // 4 damage; `Monster` swaps in the hostile pair (`Monster`).
    let hostile = mc_data::entity::is_monster(name);
    let sound = match (hostile, dmg > 4) {
        (true, true) => "minecraft:entity.hostile.big_fall",
        (true, false) => "minecraft:entity.hostile.small_fall",
        (false, true) => "minecraft:entity.generic.big_fall",
        (false, false) => "minecraft:entity.generic.small_fall",
    };
    interact::play_mob_sound_default(server, eid, sound);
    // `playBlockFallSound` (`LivingEntity`): the landing
    // block's `SoundType.getFallSound()` at `volume * 0.5`, `pitch * 0.75`.
    // Per-type volume/pitch are not extracted (default 1.0).
    if !land_on.is_air() {
        if let Some(fall_sound) = block_fall_sound(land_on) {
            interact::play_mob_sound(server, eid, &fall_sound, 0.5, 0.75);
        }
    }
    // `this.hurt(damageSources().fall(), dmg)` with the call's source
    // (`stalagmite` on a stalagmite TIP, `PointedDripstoneBlock`).
    let src = beichen_combat::health::mk_simple_source(source);
    hurt_mob(server, eid, &src, dmg as f32, None);
    // `propagateFallToPassengers` (`Entity`): every passenger takes the
    // same call. `AbstractHorse.causeFallDamage` calls it right after its own `hurt`
    // (`AbstractHorse`); `Llama.causeFallDamage` calls it only inside its
    // `fallDistance >= 6.0` branch (`Llama`), which the guard above reached.
    propagate_fall_to_passengers(server, &riders, distance, modifier, source, land_on);
    true
}

/// `Entity.propagateFallToPassengers` (`Entity`): forward the vehicle's `causeFallDamage` arguments
/// (distance, damage modifier, source) to each passenger. A player passenger goes through the player fall path (armour,
/// feather falling, `fall_damage` gamerule); a mob passenger re-enters [`cause_mob_fall`], which is vanilla's virtual
/// dispatch on `passenger.causeFallDamage`.
pub(crate) fn propagate_fall_to_passengers(
    server: &mut beichen_state::ServerState,
    riders: &[i32],
    distance: f64,
    modifier: f32,
    source: &'static str,
    land_on: mc_data::block::BlockState,
) {
    for &p in riders {
        if server.players().players.contains_key(&p) {
            beichen_combat::health::hurt_player_cause(server, p, distance, modifier, source);
        } else if server.entity_of(p).is_some() {
            cause_mob_fall(server, p, distance, modifier, source, land_on);
        }
    }
}

/// `SoundType.getFallSound()` for `state`: `minecraft:block.<type>.fall`
/// when that event is registered (the extracted `SOUND_TYPES` names follow
/// the `SoundType` field names, which mostly match the event paths), else
/// stone's.
pub(crate) fn block_fall_sound(state: mc_data::block::BlockState) -> Option<String> {
    let ty = mc_data::block::sound_types().get(state.physics().sound_type as usize)?;
    let name = format!("minecraft:block.{ty}.fall");
    if mc_data::registry::protocol_id("minecraft:sound_event", &name).is_some() {
        Some(name)
    } else {
        Some("minecraft:block.stone.fall".to_string())
    }
}

