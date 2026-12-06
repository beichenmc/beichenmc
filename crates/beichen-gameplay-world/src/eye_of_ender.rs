//! `EyeOfEnder` (`EyeOfEnder`) — the thrown eye of ender: a straight
//! steered flight toward the located stronghold and an 80-tick life that
//! either drops the eye back or pops it.
//!
//! Vanilla anchors:
//! - `EnderEyeItem.use` (`EnderEyeItem`): the POV frame check,
//!   `findNearestMapStructure(StructureTags.EYE_OF_ENDER_LOCATED, pos, 100,
//!   false)`, the `EyeOfEnder` spawn at `getY(0.5)`, `setItem`,
//!   `signalTo(atLowerCornerOf(pos))`, the launch sound and the consume.
//! - `EyeOfEnder.signalTo` + `tick` +
//!   `updateDeltaMovement`.
//! - `ServerLevel.findNearestMapStructure` → `maps::locate::find_nearest_map_structure`
//!   (the ring path of `ChunkGenerator.getNearestGeneratedStructure`).

use beichen_player::entity::store::EntData;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::item::ItemStack;

use crate::maps::locate;
use beichen_state::entity_util::InteractionResult;
use beichen_state::level::LevelId;
use beichen_state::misc_state::SoundSource;

/// `EnderEyeItem.use`'s search radius (chunks).
const EYE_SEARCH_RADIUS: i32 = 100;
/// `EyeOfEnder` life cap.
const EYE_LIFE: i32 = 80;

/// `StructureTags.EYE_OF_ENDER_LOCATED` (`data/minecraft/tags/worldgen/structure`).
const EYE_OF_ENDER_LOCATED: &str = "#minecraft:eye_of_ender_located";
/// `EnderEyeItem.use` (`EnderEyeItem`) — the throw. Returns
/// `SuccessServer` when the eye is thrown (SERVER_ONLY, so the swing
/// echoes to the thrower) and `Consume` when no stronghold is within 100
/// chunks (the eye stays in hand, no swing). An end-portal-frame POV hit
/// is `PASS` and is handled by `items::use_on` before this runs.
pub fn throw_eye(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    hand: u8,
    stack: &ItemStack,
) -> InteractionResult {
    let (level, pos, origin) = {
        let Some(p) = server.players().players.get(&player_id) else { return InteractionResult::Consume };
        (p.level, p.pos, BlockPos::new(p.pos.x.floor() as i32, p.pos.y.floor() as i32, p.pos.z.floor() as i32))
    };
    // `this.getPlayerPOVHitResult(level, player, ClipContext.Fluid.NONE)` —
    // a BLOCK hit on an end-portal frame PASSes (the frame gets the eye
    // through `useOn`, which ran first).
    // `player.startUsingItem(hand)` (`EnderEyeItem`) runs before the search, so the
    // use starts on CONSUME too. The duration is 0, so the use stays active until release.
    beichen_combat::health::start_using_item(server, player_id, hand);

    // `findNearestMapStructure(StructureTags.EYE_OF_ENDER_LOCATED, player.blockPosition(), 100, false)`.
    // `createReference` is false: the search takes no reference, so no start is marked.
    let located = {
        let Some(generator) = server.worlds().levels[level.0 as usize].world.generator.as_ref() else {
            // `InteractionResult.CONSUME` — no generator, no structure to find.
            return InteractionResult::Consume;
        };
        locate::find_nearest_map_structure(
            generator,
            &|_: ChunkPos, _: &str| false,
            origin,
            EYE_OF_ENDER_LOCATED,
            EYE_SEARCH_RADIUS,
            false,
        )
    };
    let Some(located) = located else {
        // `InteractionResult.CONSUME` — the click is swallowed and the eye
        // stays in hand.
        return InteractionResult::Consume;
    };
    let target = located.pos;
    // `new EyeOfEnder(level, player.getX(), player.getY(0.5), player.getZ())`
    // — vanilla's `position()` is the box BOTTOM (`Entity.getY(progress)` =
    // `position.y + bbHeight * progress`, `Entity`: feet +
    // 0.9); the store keeps the CENTER, so add the eye's half-height (0.25
    // box).
    let spawn = Vec3::new(pos.x, pos.y + 0.9 + 0.125, pos.z);
    let eid = crate::entities::spawn_entity(
        server,
        level,
        EntData::EyeOfEnder {
            item: Some(ItemStack { item: stack.item, count: 1, patch: stack.patch.clone() }),
            life: 0,
            target: None,
            survive_after_death: true,
        },
        spawn,
        Vec3::default(),
        0.0,
        0.0,
        Some(player_id),
    );
    // `eyeOfEnder.signalTo(Vec3.atLowerCornerOf(nearestMapFeature))`.
    signal_to(server, eid, Vec3::new(target.x as f64, target.y as f64, target.z as f64));
    // `playSound(..., ENDER_EYE_LAUNCH, NEUTRAL, 1.0F, lerp(random, 0.33, 0.5))`.
    let pitch = {
        let mut rng = server.game_rng();
        let f = rng.next_f32();
        0.33 + (0.5 - 0.33) * f
    };
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:entity.ender_eye.launch",
        spawn,
        SoundSource::Neutral,
        1.0,
        pitch,
    );
    // `CriteriaTriggers.USED_ENDER_EYE.trigger(this, nearestMapFeature)` (`EnderEyeItem`).
    // `UsedEnderEyeTrigger.trigger` computes the SQUARED horizontal distance from the player to
    // the feature (`UsedEnderEyeTrigger`); the criterion's `distance` bounds are
    // squared by `MinMaxBounds.Doubles.matchesSqr` (`MinMaxBounds`).
    let dx = pos.x - f64::from(target.x);
    let dz = pos.z - f64::from(target.z);
    crate::advancements::used_ender_eye(server, player_id, dx * dx + dz * dz);
    // `itemStack.consume(1, player)`.
    crate::items::consume_one(server, player_id, hand);
    InteractionResult::SuccessServer
}

/// `EyeOfEnder.signalTo(target)`.
pub fn signal_to(server: &mut beichen_state::ServerState, eid: i32, target: Vec3) {
    let Some(pos) = server.entity_of(eid).map(|e| e.pos) else { return };
    let delta = Vec3::new(target.x - pos.x, target.y - pos.y, target.z - pos.z);
    let horizontal = (delta.x * delta.x + delta.z * delta.z).sqrt();
    // `this.random.nextInt(5) > 0` (`EyeOfEnder`) — the entity's own
    // random, its stream's first draw (the same identity derivation the
    // per-eid flake fix used, so the pinned drop/poof outcomes replay
    // unchanged) and stable under load where the shared `Server::game_rng()`
    // monotone stream is not.
    let survive = server
        .entity_random(eid)
        .map(|rng| rng.next_int(5) > 0)
        .unwrap_or(true);
    let goal = if horizontal > 12.0 {
        // `position().add(delta.x / horizontalDistance * 12.0, 8.0,
        // delta.z / horizontalDistance * 12.0)`.
        Vec3::new(
            pos.x + delta.x / horizontal * 12.0,
            pos.y + 8.0,
            pos.z + delta.z / horizontal * 12.0,
        )
    } else {
        target
    };
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::EyeOfEnder { target, life, survive_after_death, .. } = &mut e.data {
            *target = Some(goal);
            *life = 0;
            *survive_after_death = survive;
        }
    }
}

/// `EyeOfEnder.tick`. The eye never collides: `super.tick()`
/// (`Entity.baseTick`) plus a direct `setPos(position + delta)`.
pub fn tick_eye(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, pos, mut vel, target, mut life, survive, item) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::EyeOfEnder { item, life, target, survive_after_death } = &e.data else {
            return;
        };
        (
            e.level,
            e.pos,
            e.vel,
            *target,
            *life,
            *survive_after_death,
            item.clone(),
        )
    };
    let new_pos = Vec3::new(pos.x + vel.x, pos.y + vel.y, pos.z + vel.z);
    if let Some(t) = target {
        vel = update_delta_movement(vel, new_pos, t);
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel = vel;
        e.pos = new_pos;
        // `Entity.baseTick` bumps `tickCount` (`Entity`); the
        // custom ticks own their whole tick, so they bump it themselves.
        e.bump_tick();
    }
    // `Entity.baseTick` (fire, `checkBelowWorld`) — the eye has no physics
    // step, so the step result is the empty one.
    let empty = mc_physics::StepResult {
        rest_skip: false,
        applied: Vec3::default(),
        flags: Default::default(),
        on_ground: false,
        block_hit: None,
        stuck_in_ground: false,
    };
    crate::entities::entity_base_tick(server, eid, &empty);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }
    life += 1;
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::EyeOfEnder { life: l, .. } = &mut e.data {
            *l = life;
        }
    }
    if life > EYE_LIFE {
        crate::entities::broadcast_sound(
            server,
            level,
            "minecraft:entity.ender_eye.death",
            new_pos,
            SoundSource::Neutral,
            1.0,
            1.0,
        );
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
        if survive {
            // `EyeOfEnder`: `new ItemEntity(level, getX(), getY(), getZ(), getItem())` added as is (a
            // bare constructor, pickup delay 0), at the eye's FEET (the store keeps the physics centre).
            if let Some(stack) = item {
                let half = mc_physics::Kinematics::default_half_extents("minecraft:eye_of_ender").y;
                let feet = Vec3::new(new_pos.x, new_pos.y - half, new_pos.z);
                crate::entities::spawn_item_ctor(server, level, feet, 0, stack);
            }
        } else {
            // `level.levelEvent(2003, this.blockPosition(), 0)` — the poof.
            server.broadcast_level_event_at(
                level,
                2003,
                BlockPos::new(
                    new_pos.x.floor() as i32,
                    new_pos.y.floor() as i32,
                    new_pos.z.floor() as i32,
                ),
                0,
            );
        }
    }
}

/// `EyeOfEnder.updateDeltaMovement`.
fn update_delta_movement(old: Vec3, position: Vec3, target: Vec3) -> Vec3 {
    let horizontal_delta = Vec3::new(target.x - position.x, 0.0, target.z - position.z);
    let horizontal_length = (horizontal_delta.x * horizontal_delta.x
        + horizontal_delta.z * horizontal_delta.z)
        .sqrt();
    let old_horizontal = (old.x * old.x + old.z * old.z).sqrt();
    // `Mth.lerp(0.0025, oldMovement.horizontalDistance(), horizontalLength)`.
    let mut wanted_speed = old_horizontal + (horizontal_length - old_horizontal) * 0.0025;
    let mut movement_y = old.y;
    if horizontal_length < 1.0 {
        wanted_speed *= 0.8;
        movement_y *= 0.8;
    }
    // `position.y - oldMovement.y < target.y ? 1.0 : -1.0`.
    let wanted_movement_y = if position.y - old.y < target.y { 1.0 } else { -1.0 };
    let scale = if horizontal_length == 0.0 {
        0.0
    } else {
        wanted_speed / horizontal_length
    };
    Vec3::new(
        horizontal_delta.x * scale,
        movement_y + (wanted_movement_y - movement_y) * 0.015,
        horizontal_delta.z * scale,
    )
}

/// `/summon eye_of_ender` — no target, so it flies on its raw velocity
/// (vanilla's `EyeOfEnder` without `signalTo`).
pub fn debug_spawn(server: &mut beichen_state::ServerState, level: LevelId, pos: Vec3, vel: Vec3) -> i32 {
    crate::entities::spawn_entity(
        server,
        level,
        EntData::EyeOfEnder {
            item: Some(ItemStack {
                item: mc_data::item::Item::from_name("minecraft:ender_eye")
                    .unwrap_or(mc_data::item::Item::AIR),
                count: 1,
                patch: Default::default(),
            }),
            life: 0,
            target: None,
            survive_after_death: true,
        },
        pos,
        vel,
        0.0,
        0.0,
        None,
    )
}
