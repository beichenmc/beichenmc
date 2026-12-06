//! Potent sulfur geyser block entities — the server half of
//! `PotentSulfurBlockEntity`
//! (26.2): the `BLOCK_ENTITIES` tickers
//! (`PotentSulfurBlockEntity`) that `PotentSulfurBlock.getTicker`
//! arms per `state` (`PotentSulfurBlock`).
//!
//! Wet-state machine, source-block scan and BE storage live in
//! `beichen_world::potent_sulfur`; this module owns the entity work the
//! world sim cannot reach: the eruption launch (`LAUNCH_ENTITY_TICKER`,
//! ), the noxious-gas nausea effect
//! (`SERVER_NAUSEA_EFFECT_TICKER`) and the countdown state
//! machine (`SERVER_WAITING_COUNTDOWN_TICKER`).
//!
//! Client-side visuals (the `CLIENT_*` tickers' `GEYSER`/`NOXIOUS_GAS_CLOUD`
//! particles and `playLocalSound` plume loops, plus
//! `PotentSulfurBlock.animateTick`'s `SULFUR_BUBBLES` ambience,
//! `PotentSulfurBlock`) run on the vanilla client from the
//! chunk's block-entity entry — the port sends those in the chunk packet
//! (`mc_world::packet`) and phase-corrects the plume with the
//! `ClientboundBlockEventPacket` queued by `beichen_world::potent_sulfur
//! ::on_place`. The `gameEvent(BLOCK_ACTIVATE/BLOCK_DEACTIVATE)` halves
//!  have no system in this port (beehive convention).

use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use beichen_world::access::LevelAccess;
use beichen_world::blocks;
use beichen_world::potent_sulfur as ps;
use beichen_world::potent_sulfur::{PotentSulfurState, GEYSER_LAUNCH_FORCE};
use mc_data::math::{Aabb, BlockPos, Vec3};

use beichen_player::entity::store::EntData;
use beichen_state::level::LevelId;

/// `PotentSulfurBlockEntity.EFFECT_PREDICATE` —
/// `EntitySelector.NO_SPECTATORS.and(ENTITY_STILL_ALIVE)`
/// (`EntitySelector`): `Entity.isAlive` = `!isRemoved()`
/// (`Entity`), `LivingEntity.isAlive` = `!isRemoved() &&
/// health > 0` (`LivingEntity`).
fn is_target(eid: i32, server: &beichen_state::ServerState) -> bool {
    if let Some(p) = server.players().players.get(&eid) {
        return p.gamemode != beichen_player::GAMEMODE_SPECTATOR && p.health > 0.0;
    }
    match server.entity_of(eid) {
        Some(e) => {
            !e.removed
                && match &e.data {
                    EntData::Mob(mob) => !mob.living.is_dead_or_dying(),
                    _ => true,
                }
        }
        None => false,
    }
}

/// `Player` hitbox (`EntityDimensions.PLAYER` = 0.6 x 1.8) from the feet.
fn player_aabb(pos: Vec3) -> Aabb {
    Aabb::new(pos.x - 0.3, pos.y, pos.z - 0.3, pos.x + 0.3, pos.y + 1.8, pos.z + 0.3)
}

/// The entity's `Entity.getDeltaMovement` + `Entity.fallDistance` read.
fn motion_of(server: &beichen_state::ServerState, eid: i32) -> (Vec3, f64) {
    if let Some(p) = server.players().players.get(&eid) {
        return (p.delta, p.fall_distance);
    }
    match server.entity_of(eid) {
        Some(e) => (e.vel, e.fall_distance),
        None => (Vec3::ZERO, 0.0),
    }
}

/// `Entity.checkFallDistanceAccumulation` (`Entity`): a
/// rising entity whose fall distance grew past 1.0 has it clamped to 1.0.
fn check_fall_distance_accumulation(server: &mut beichen_state::ServerState, eid: i32) {
    let (vel, fall) = motion_of(server, eid);
    if vel.y <= -0.5 || fall <= 1.0 {
        return;
    }
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.fall_distance = 1.0;
    } else if let Some(e) = server.entity_of_mut(eid) {
        e.fall_distance = 1.0;
    }
}

/// `EntityTypeTags.NOT_AFFECTED_BY_GEYSERS` — the
/// `minecraft:not_affected_by_geysers` entity-type tag (26.2 ships just the
/// ender dragon). Players are never in it.
fn not_affected_by_geysers(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    mc_data::entity::EntityType::from_name(e.kind.type_name())
        .is_some_and(|ty| mc_data::tags::contains("minecraft:entity_type", "not_affected_by_geysers", ty.0))
}

/// `Entity.isPassenger` (`Entity` area) — a ridden entity takes no
/// impulse of its own.
fn is_passenger(server: &beichen_state::ServerState, eid: i32) -> bool {
    if server.players().players.contains_key(&eid) {
        return crate::passengers::vehicle_of(server, eid).is_some();
    }
    server.entity_of(eid).is_some_and(|e| e.vehicle.is_some())
}

/// `LAUNCH_ENTITY_TICKER`'s `addDeltaMovement(new Vec3(0, 0.2, 0))`
/// (`PotentSulfurBlockEntity`, 26.3). 26.2 also set `needsSync`
/// 26.3 sets no sync flag at all, for players or otherwise. A
/// player is `dontTrackDeltas` (`EntityTypes`), so the only
/// packet that could carry the new motion is the `syncVelocity` tail
/// (`ServerEntity`), which nothing sets here. The player's
/// `hurt_marked` + `defer_motion` path is therefore dropped; the non-player
/// path already needed no flag.
fn apply_launch_impulse(server: &mut beichen_state::ServerState, eid: i32) {
    if server.players().players.contains_key(&eid) {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.delta.y += GEYSER_LAUNCH_FORCE;
        }
    } else if let Some(e) = server.entity_of_mut(eid) {
        e.vel.y += GEYSER_LAUNCH_FORCE;
    }
}

/// `LAUNCH_ENTITY_TICKER`: the box
/// `new AABB(pos.above()).expandTowards(0, geyserForceHeight - 1, 0)` over
/// the unobstructed column, `checkFallDistanceAccumulation` on every
/// target, and the `GEYSER_LAUNCH_FORCE` upward impulse on those below
/// `GEYSER_BASE_LAUNCH_SPEED + waterBlocks * 0.1` upward speed that are
/// simulating movement (always, server-side), not flying players, not
/// passengers and not in the geyser-immune tag.
pub fn launch_entities(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let Some(source) = scan(server, level, pos) else { return };
    let water_blocks = ps::water_blocks_between(pos, source);
    let force = {
        let ctx = server.level_ctx(level);
        ps::get_unobstructed_block_count(&ctx, BlockPos::new(pos.x, pos.y + 1, pos.z), water_blocks)
    };
    // `new AABB(pos.above())` grown upward by `geyserForceHeight - 1`.
    let box_ = Aabb::new(
        pos.x as f64,
        pos.y as f64 + 1.0,
        pos.z as f64,
        pos.x as f64 + 1.0,
        pos.y as f64 + 1.0 + f64::from(force),
        pos.z as f64 + 1.0,
    );
    let mut hits: Vec<i32> = Vec::new();
    for (eid, _aabb) in boxes_in(server, level, box_) {
        if is_target(eid, server) {
            hits.push(eid);
        }
    }
    for eid in hits {
        check_fall_distance_accumulation(server, eid);
        let flying_player = server.players().players.get(&eid).is_some_and(|p| p.is_flying);
        let (vel, _) = motion_of(server, eid);
        if flying_player
            || is_passenger(server, eid)
            || not_affected_by_geysers(server, eid)
            || vel.y >= ps::launch_speed_cap(water_blocks)
        {
            continue;
        }
        apply_launch_impulse(server, eid);
    }
}

/// `SERVER_NAUSEA_EFFECT_TICKER`: every
/// `EFFECT_APPLICATION_FREQUENCY_TICKS` (10) the living entities in
/// `new AABB(source).inflate(2.5, 0.0, 2.5)` whose eye cell
/// `canBeReachedByNoxiousGas` reaches get nausea
/// (`applyNauseaEffect`).
pub fn nausea_effect_tick(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, game_time: i64) {
    if game_time % ps::EFFECT_APPLICATION_FREQUENCY_TICKS != 0 {
        return;
    }
    let Some(source) = scan(server, level, pos) else { return };
    // `new AABB(sourcePos).inflate(2.5, 0.0, 2.5)`.
    let (sx, sy, sz) = (source.x as f64, source.y as f64, source.z as f64);
    let box_ = Aabb::new(sx - 2.5, sy, sz - 2.5, sx + 3.5, sy + 1.0, sz + 3.5);
    let mut hits: Vec<(i32, Vec3)> = Vec::new();
    for (eid, _aabb) in boxes_in(server, level, box_) {
        if !is_target(eid, server) {
            continue;
        }
        // `getNearbyLivingEntities` is `LivingEntity.class` —
        // players and mobs only.
        let eye = if let Some(p) = server.players().players.get(&eid) {
            Vec3::new(p.pos.x, p.pos.y + beichen_player::pose_eye_height(p.pose), p.pos.z)
        } else {
            match server.entity_of(eid).filter(|e| matches!(e.data, EntData::Mob(_))) {
                Some(e) => {
                    let height = mc_data::entity::EntityType::from_name(e.kind.type_name())
                        .map(|t| f64::from(t.record().eye_height))
                        .unwrap_or(1.62);
                    let feet = e.feet_pos();
                    Vec3::new(feet.x, feet.y + height, feet.z)
                }
                None => continue,
            }
        };
        hits.push((eid, eye));
    }
    for (eid, eye) in hits {
        let reached = {
            let ctx = server.level_ctx(level);
            ps::can_be_reached_by_noxious_gas(&ctx, source, eye)
        };
        if !reached {
            continue;
        }
        // `applyNauseaEffect`:
        // `new MobEffectInstance(MobEffects.NAUSEA, 80, 0, true, true)`.
        if let Some(nausea) = mc_rules::effects::MobEffect::from_name("minecraft:nausea") {
            let inst = mc_rules::effects::MobEffectInstance::with_details(nausea, 80, 0, true, true, true);
            if server.players().players.contains_key(&eid) {
                beichen_combat::health::apply_effect(server, eid, inst);
            } else {
                server.apply_effect_mob( eid, inst);
            }
        }
    }
}

/// `SERVER_WAITING_COUNTDOWN_TICKER` (`PotentSulfurBlockEntity`):
/// every 20 ticks with a source block above, re-arm the countdown
/// (`next_waiting_countdown`) when it ran out, tick it down, and flip
/// `DORMANT ⇄ ERUPTING` at zero (`level.setBlock(pos, …, 3)`), firing the
/// `BLOCK_DEACTIVATE` game event back to `DORMANT`.
pub fn waiting_countdown_tick(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, game_time: i64) {
    if game_time % 20 != 0 {
        return;
    }
    let Some(source) = scan(server, level, pos) else { return };
    let water_blocks = ps::water_blocks_between(pos, source);
    let Some(state) = geyser_state(server, level, pos) else { return };
    let mut countdown = match server.level(level).world.potent_sulfur(pos) {
        Some(ps_be) => ps_be.waiting_countdown,
        None => return,
    };
    if countdown <= 0 {
        let seed = server.level(level).world.level_dat.seed;
        let mut rng = ps::geyser_positional(seed, pos);
        countdown = ps::next_waiting_countdown(state, water_blocks, &mut rng);
    }
    if countdown > 0 {
        countdown -= 1;
    }
    if let Some(ps_be) = server.level_mut(level).world.potent_sulfur_mut(pos) {
        ps_be.waiting_countdown = countdown;
    }
    if countdown != 0 {
        return;
    }
    let next = ps::state_after_countdown(state);
    let block_state = server.level(level).world.block_state(pos);
    let written = blocks::set(block_state, "potent_sulfur_state", next.as_str());
    server.level_ctx(level).set_block(pos, written, 3);
    if next == PotentSulfurState::Dormant {
        // `level.gameEvent(BLOCK_DEACTIVATE, pos, Context.of(state))`
        // (`PotentSulfurBlockEntity`).
        use beichen_world::LevelAccess as _;
        server.level_ctx(level).game_event_at(
            beichen_world::game_event::GameEvent::BLOCK_DEACTIVATE,
            pos,
            beichen_world::game_event::GameEventCtx::of_state(Some(block_state)),
        );
    }
}

/// `PotentSulfurBlockEntity.findNoxiousGasSourceBlock` over
/// the host's block reads.
fn scan(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<BlockPos> {
    let ctx = server.level_ctx(level);
    ps::find_noxious_gas_source_block(&ctx, pos)
}

/// The BE's `state` when the cell is still a potent-sulfur block.
fn geyser_state(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<PotentSulfurState> {
    let state = server.level(level).world.block_state(pos);
    (state.block().name() == "minecraft:potent_sulfur").then(|| ps::sulfur_state(state))
}

/// Every non-removed entity in `level` whose AABB intersects `area` — the
/// store entities (queried via the level's spatial `NearbyEntities` grid,
/// preserving store order) plus the live players (`level.getEntitiesOfClass`
/// union).
fn boxes_in(server: &mut beichen_state::ServerState, level: LevelId, area: Aabb) -> Vec<(i32, Aabb)> {
    let mut out = Vec::new();
    let eids = server.level_mut(level).entities.nearby_entity_eids_in_order(area);
    let store = &server.level(level).entities;
    for eid in eids {
        let Some(e) = store.get(eid) else { continue };
        if e.removed {
            continue;
        }
        let aabb = crate::vehicle::entity_aabb_of(e.kind, e.pos);
        if aabb.intersects(&area) {
            out.push((e.eid, aabb));
        }
    }
    for (&pid, p) in server.players().players.iter() {
        if p.level != level || p.health <= 0.0 {
            continue;
        }
        let aabb = player_aabb(p.pos);
        if aabb.intersects(&area) {
            out.push((pid, aabb));
        }
    }
    out
}

/// `Level.tickBlockEntities` for potent sulfur — the `BLOCK_ENTITIES` phase
/// (`PotentSulfurBlock.getTicker`, `PotentSulfurBlock`):
/// `DRY` has no ticker; `WET` runs the nausea effect; `DORMANT` runs the
/// countdown then the nausea effect; `ERUPTING` runs the launch then the
/// countdown; `CONTINUOUS` runs the launch only.
pub fn tick(server: &mut beichen_state::ServerState) {
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        // `ServerLevel.tick`'s `emptyTime < 300` gate, as the other BE hosts.
        if !server.worlds().levels[i].entities_tick() {
            continue;
        }
        let game_time = server.worlds().levels[i].world_ticks.game_time();
        let n = server.worlds().levels[i].world.potent_sulfurs.len();
        for j in 0..n {
            let pos = match server.worlds().levels[i].world.potent_sulfurs.get(j) {
                Some((p, _)) => *p,
                None => break,
            };
            if !server.worlds().levels[i].world.should_tick_block_entity_at(pos) {
                continue;
            }
            let state = server.worlds().levels[i].world.block_state(pos);
            if state.block().name() != "minecraft:potent_sulfur" {
                continue;
            }
            match ps::sulfur_state(state) {
                PotentSulfurState::Dry => {}
                PotentSulfurState::Wet => nausea_effect_tick(server, id, pos, game_time),
                PotentSulfurState::Dormant => {
                    waiting_countdown_tick(server, id, pos, game_time);
                    nausea_effect_tick(server, id, pos, game_time);
                }
                PotentSulfurState::Erupting => {
                    launch_entities(server, id, pos);
                    waiting_countdown_tick(server, id, pos, game_time);
                }
                PotentSulfurState::Continuous => launch_entities(server, id, pos),
            }
        }
    }
}
