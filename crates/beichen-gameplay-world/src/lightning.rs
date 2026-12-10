//! `LightningBolt` (`LightningBolt`) — the strike entity's 2-tick
//! life, the fire it starts, the lightning rod it powers and the
//! `thunderHit` pass over nearby entities (charged creepers included).
//!
//! Vanilla anchors:
//! - `LightningBolt` ctor: `life = 2`, `seed = random.nextLong()`,
//!   `flashes = random.nextInt(3) + 1`.
//! - `LightningBolt.tick`.
//! - `LightningBolt.spawnFire`.
//! - `LightningBolt.powerLightningRod` +
//!   `LightningRodBlock.onLightningStrike`.
//! - `Entity.thunderHit` (`Entity`) → `hurtServer(lightningBolt, 5.0F)`;
//!   `Creeper.thunderHit` (`Creeper`).

use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use beichen_player::entity::store::EntData;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_rules::damage::DamageSource;

use beichen_state::level::LevelId;
use beichen_world::LevelAccess as _;

/// `DAMAGE_RADIUS` (`LightningBolt`).
const DAMAGE_RADIUS: f64 = 3.0;
/// `Entity.thunderHit`'s damage (`Entity`).
const LIGHTNING_DAMAGE: f32 = 5.0;

/// `ServerLevel.spawnLightning` / `/summon lightning_bolt`: a bolt whose
/// own tick runs the strike. `visual_only` is the
/// `ServerLevel.spawnLightning(visualOnly)` flag (the bolt exists for
/// the client effect and does no damage).
pub fn spawn_lightning(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    visual_only: bool,
    cause: Option<i32>,
) -> i32 {
    let eid = crate::entities::spawn_entity(
        server,
        level,
        EntData::Lightning {
            life: 2,
            visual_only,
            flashes: 1,
            seed: 0,
            cause,
            hit_entities: Vec::new(),
            blocks_set_on_fire: 0,
        },
        pos,
        Vec3::default(),
        0.0,
        0.0,
        cause,
    );
    // Vanilla seeds the bolt's own `this.random` once in the ctor
    // (`LightningBolt`: `seed = random.nextLong()`,
    // `flashes = random.nextInt(3) + 1`) and draws the flash roll from it
    // . The port draws these from the bolt's own `Entity.random`
    // stream (`entity_random_stream(rng_base, eid)` — the same identity
    // derivation as before, so the pinned outcomes replay exactly), which
    // is stable under load where the shared `Server::game_rng()` monotone
    // stream is not.
    let mut bolt_draws = server.entity_random(eid).map(|rng| {
        let seed = rng.next_u64() as i64;
        let flashes = rng.next_int(3) + 1;
        (seed, flashes)
    });
    let Some((seed, flashes)) = bolt_draws.take() else { return eid };
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Lightning { seed: s, flashes: f, .. } = &mut e.data {
            *s = seed;
            *f = flashes;
        }
    }
    eid
}

/// `LightningBolt.tick`. The bolt owns its whole tick (no
/// physics: it never moves — `super.tick()`'s `baseTick` is the only
/// entity-level work and its fire/air effects are meaningless over the
/// bolt's 2-tick life).
pub fn tick_lightning(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, pos, mut life, visual_only, mut flashes, mut seed, cause) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Lightning { life, visual_only, flashes, seed, cause, .. } = &e.data else {
            return;
        };
        (e.level, e.pos, *life, *visual_only, *flashes, *seed, *cause)
    };

    // `blocksSetOnFire` accumulates both `spawnFire` calls this tick
    // (`LightningBolt`); read by the lightning predicate.
    let mut fired = 0;
    if life == 2 {
        // `Difficulty.NORMAL || Difficulty.HARD` → `spawnFire(4)`.
        // `Difficulty.NORMAL || Difficulty.HARD` (`LightningBolt`);
        // `Config::difficulty_id` is the same 0..3 ordinal the join
        // packet uses.
        if server.core().config.difficulty_id() >= 2 {
            fired += spawn_fire(server, level, eid, pos, 4, visual_only);
        }
        power_lightning_rod(server, level, pos);
        // `clearCopperOnLightningStrike(level, getStrikePosition())` (`LightningBolt`).
        let strike = block_pos_of(pos);
        clear_copper_on_lightning_strike(server, level, strike);
        // `this.gameEvent(GameEvent.LIGHTNING_STRIKE)` (`LightningBolt`)
        // — after `powerLightningRod` and `clearCopperOnLightningStrike`;
        // `Entity.gameEvent(event)` uses the bolt as both source and origin
        // (`Entity`).
        server.level_ctx(level).game_event(
            beichen_world::game_event::GameEvent::LIGHTNING_STRIKE,
            pos,
            beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
        );
    }

    life -= 1;
    if life < 0 {
        if flashes == 0 {
            // `views = level.getEntities(this, AABB(x-15, y-15, z-15,
            // x+15, y+6+15, z+15), e -> e.isAlive() && !hitEntities.contains(e))`
            // and every player within 256 blocks fires `LIGHTNING_STRIKE`
            // (`LightningBolt`).
            lightning_strike(server, level, pos, eid);
            // `this.discard()` — a plain removal (the client drops the
            // bolt when the removal packet arrives).
            if let Some(e) = server.entity_of_mut(eid) {
                e.removed = true;
            }
            return;
        }
        // `this.random.nextInt(10)` (`LightningBolt`): the bolt's own
        // entity random, the stream that drew its seed and flashes at spawn.
        let Some(bolt) = server.entity_random(eid) else { return };
        let bound = bolt.next_int(10);
        if life < -bound {
            flashes -= 1;
            life = 1;
            // `this.seed = this.random.nextLong()`.
            seed = bolt.next_u64() as i64;
            fired += spawn_fire(server, level, eid, pos, 0, visual_only);
        }
    }

    if life >= 0 && !visual_only {
        // The 3-wide, 6-tall damage box.
        let box_ = Aabb::new(
            pos.x - DAMAGE_RADIUS,
            pos.y - DAMAGE_RADIUS,
            pos.z - DAMAGE_RADIUS,
            pos.x + DAMAGE_RADIUS,
            pos.y + 6.0 + DAMAGE_RADIUS,
            pos.z + DAMAGE_RADIUS,
        );
        let struck = thunder_hit_entities(server, level, &box_, pos, eid);
        // `if (this.cause != null) CHANNELED_LIGHTNING.trigger(this.cause, entities)`
        // (`LightningBolt`).
        if let Some(cause) = cause
            && server.players().players.contains_key(&cause)
        {
            crate::advancements::channeled_lightning(server, cause, &struck);
        }
    }

    // Write the strike's own state back.
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Lightning {
            life: l,
            flashes: f,
            seed: s,
            hit_entities,
            blocks_set_on_fire,
            ..
        } = &mut e.data
        {
            *l = life;
            *f = flashes;
            *s = seed;
            *blocks_set_on_fire += fired;
            let _ = hit_entities;
        }
    }
}

/// `spawnFire(additionalSources)`: the fire at the strike
/// block plus `additionalSources` random neighbours in a 3x3x3 box,
/// gated by `canSpreadFireAround` and `BaseFireBlock.canSurvive`.
fn spawn_fire(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    eid: i32,
    pos: Vec3,
    additional_sources: i32,
    visual_only: bool,
) -> i32 {
    // `if (!this.visualOnly && this.level() instanceof ServerLevel level)`
    // (`LightningBolt`) — the flash half calls `spawnFire(0)`
    // outside the difficulty gate, so the visual-only check must live
    // here, not at the call sites.
    if visual_only {
        return 0;
    }
    // `BlockPos var7 = this.blockPosition();` (`LightningBolt`) —
    // the bolt's own block, i.e. `floor(x/y/z)` of the entity position
    // (`Entity`, `setPosRaw`). It is **not**
    // `getStrikePosition()`: that step-down exists only for
    // `powerLightningRod` and `clearCopperOnLightningStrike`
    // . The difference is one block: a bolt summoned at y 203.0 lights
    // y 203 here and would have lit y 202 with the strike position — and a rod
    // at y 201 under the bolt is powered through the strike position, so both
    // cells matter. Oracle probe (`lightning_fire_position_probe.js`, 100
    // strikes per difficulty, block under the bolt air over grass): fire
    // landed at `blockPosition()` 100/100 on NORMAL, never at the strike
    // position.
    let at = block_pos_of_floor(pos);
    if !beichen_world::fire::can_spread_fire_around(&server.level_ctx(level), at) {
        return 0;
    }
    let mut set_on_fire = 0;
    if try_place_fire(server, level, at) {
        set_on_fire += 1;
    }
    for _ in 0..additional_sources {
        // `this.random.nextInt(3) - 1` per axis (`LightningBolt`): the
        // bolt's own entity random, not the shared game stream.
        let Some(rng) = server.entity_random(eid) else { break };
        let nearby = BlockPos::new(
            at.x + rng.next_int(3) - 1,
            at.y + rng.next_int(3) - 1,
            at.z + rng.next_int(3) - 1,
        );
        if try_place_fire(server, level, nearby) {
            set_on_fire += 1;
        }
    }
    set_on_fire
}

/// `LightningBolt.clearCopperOnLightningStrike` (`LightningBolt`): a struck weathering copper block
/// is set back to its unaffected stage (`WeatheringCopper.getFirst`), then 3-5 random walks of 1-8 steps clean
/// neighbouring copper one stage each (`randomWalkCleaningCopper`). Waxed copper is walked from too but
/// is not itself changed. Every draw is the level random's (`level.getRandom()`).
fn clear_copper_on_lightning_strike(server: &mut beichen_state::ServerState, level: LevelId, struck: BlockPos) {
    let state = server.level_ctx(level).get_block(struck);
    let name = state.block().name();
    let weathering = beichen_world::blocks::misc::weathering_stage_of(name).is_some();
    let waxed = beichen_world::blocks::misc::wax_off_name(name).is_some();
    if !weathering && !waxed {
        return;
    }
    if let Some(first) = beichen_world::blocks::misc::weathering_first_name(name).filter(|_| weathering) {
        set_named_block(server, level, struck, first, &state.properties());
    }
    let strikes = server.level_mut(level).world_ticks.random.next_int_bound(3) + 3;
    for _ in 0..strikes {
        let steps = server.level_mut(level).world_ticks.random.next_int_bound(8) + 1;
        let mut work = struck;
        for _ in 0..steps {
            match clean_random_copper_neighbour(server, level, work) {
                Some(next) => work = next,
                None => break,
            }
        }
    }
}

/// `randomStepCleaningCopper` (`LightningBolt`): the first of ten `BlockPos.randomInCube(.., 1)`
/// candidates (`randomBetweenClosed`: x, y, z each one `nextInt(3)`) that is weathering copper loses one stage when
/// it has a previous one, and fires `WORLD_EVENT 3002` on itself.
fn clean_random_copper_neighbour(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<BlockPos> {
    for _ in 0..10 {
        let rng = &mut server.level_mut(level).world_ticks.random;
        let candidate = BlockPos::new(
            pos.x - 1 + rng.next_int_bound(3),
            pos.y - 1 + rng.next_int_bound(3),
            pos.z - 1 + rng.next_int_bound(3),
        );
        let state = server.level_ctx(level).get_block(candidate);
        if beichen_world::blocks::misc::weathering_stage_of(state.block().name()).is_none() {
            continue;
        }
        if let Some(previous) = beichen_world::blocks::misc::weathering_previous_name(state.block().name()) {
            set_named_block(server, level, candidate, previous, &state.properties());
        }
        server.level_ctx(level).broadcast_level_event_at(3002, candidate, -1);
        return Some(candidate);
    }
    None
}

/// `level.setBlockAndUpdate(pos, state)` for a block by name, keeping the properties of the state it replaces.
fn set_named_block(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, name: &str, props: &[(&str, &str)]) {
    let Some(state) = mc_data::block::state_from_name_and_props(name, props) else { return };
    server.level_ctx(level).set_block(pos, state, beichen_world::update::flags::UPDATE_ALL);
}

/// `BaseFireBlock.getState(...)` + `canSurvive` + `setBlockAndUpdate`.
fn try_place_fire(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    if !server.level(level).world.block_state(pos).is_air() {
        return false;
    }
    let fire = beichen_world::fire::state_for_position(&mut server.level_ctx(level), pos);
    if fire.is_air()
        || !beichen_world::blocks::can_survive_state(&mut server.level_ctx(level), fire, pos)
    {
        return false;
    }
    server.set_block(
        level,
        pos,
        fire,
        beichen_world::update::flags::UPDATE_ALL | beichen_world::update::flags::UPDATE_IMMEDIATE,
    );
    true
}

/// `Entity.blockPosition()` (`Entity`, assigned in `setPosRaw`
/// ): `floor` of the entity position with no epsilon. This is
/// what `LightningBolt.spawnFire` uses.
fn block_pos_of_floor(pos: Vec3) -> BlockPos {
    BlockPos::new(
        pos.x.floor() as i32,
        pos.y.floor() as i32,
        pos.z.floor() as i32,
    )
}

/// `LightningBolt.getStrikePosition`: the block position of
/// the bolt's position nudged down by 1e-6. Used by `powerLightningRod`
///  and `clearCopperOnLightningStrike` only — never by
/// `spawnFire`.
fn block_pos_of(pos: Vec3) -> BlockPos {
    BlockPos::new(
        pos.x.floor() as i32,
        (pos.y - 1.0e-6).floor() as i32,
        pos.z.floor() as i32,
    )
}

/// `powerLightningRod`: a rod under the strike turns on for
/// 8 ticks (`LightningRodBlock.onLightningStrike` → the scheduled reset
/// lives in `blocks::tick_scheduled`'s `Rod` arm).
fn power_lightning_rod(server: &mut beichen_state::ServerState, level: LevelId, pos: Vec3) {
    let strike = block_pos_of(pos);
    let state = server.level(level).world.block_state(strike);
    if state.block().name() != "minecraft:lightning_rod" {
        return;
    }
    if state.property("powered") == Some("true") {
        return;
    }
    let powered = beichen_world::blocks::set(state, "powered", "true");
    server.set_block(level, strike, powered, beichen_world::update::flags::UPDATE_ALL);
    beichen_world::blocks::schedule_tick(
        &mut server.level_ctx(level),
        strike,
        powered.block(),
        8,
    );
}

/// The `Entity.thunderHit` pass (`LightningBolt`): while
/// `life >= 0` EVERY tick (the initial two and every flash reset) re-runs
/// the scan over all alive entities in the box — `hitEntities`
/// only filters the LIGHTNING_STRIKE advancement viewers, it does
/// NOT skip strikes. Mobs take the 5.0 lightning damage (a creeper
/// additionally charges, `Creeper.thunderHit`), players take it through
/// the player pipeline, dropped items are destroyed
/// (`ItemEntity.hurtServer` unless the stack is damage-resistant). The
/// victim's i-frame eats repeat hits inside the window (`LivingEntity:
/// 1217-1221` — `damage <= lastHurt` drops, so the trident's 8.0 first
/// blocks the bolt's 5.0); the flash re-passes land it once the window
/// decays, which is exactly the channeling-then-bolt damage sequence.
fn thunder_hit_entities(server: &mut beichen_state::ServerState, level: LevelId, box_: &Aabb, pos: Vec3, bolt: i32) -> Vec<i32> {
    let src = beichen_combat::health::mk_simple_source("minecraft:lightning_bolt");
    let mut struck: Vec<i32> = Vec::new();
    {
        let lvl = server.level(level);
        for e in lvl.entities.iter() {
            if e.removed || e.eid == bolt {
                continue;
            }
            let aabb = crate::vehicle::entity_aabb_of(e.kind, e.pos);
            if aabb.intersects(box_) {
                struck.push(e.eid);
            }
        }
        for p in server.players().players.values() {
            if p.eid == bolt || p.level != level {
                continue;
            }
            let aabb = beichen_combat::health::player_hitbox(p.pos);
            if aabb.intersects(box_) {
                struck.push(p.eid);
            }
        }
    }
    // Record the struck set on the bolt (`hitEntities.addAll`) —
    // deduped, and only read by the advancement viewers filter.
    if !struck.is_empty() {
        if let Some(e) = server.entity_of_mut(bolt) {
            if let EntData::Lightning { hit_entities, .. } = &mut e.data {
                for &eid in &struck {
                    if !hit_entities.contains(&eid) {
                        hit_entities.push(eid);
                    }
                }
            }
        }
    }
    for &eid in &struck {
        let Some(e) = server.entity_of(eid) else {
            // A player: `Player.hurtServer` with the lightning source.
            if server.players().players.contains_key(&eid) {
                beichen_combat::health::hurt_player(server, eid, src.clone(), LIGHTNING_DAMAGE, None);
            }
            continue;
        };
        match &e.data {
            EntData::Mob(_) => {
                let bolt_uuid = server.entity_of(bolt).map(|b| b.uuid);
                if server.lightning_mob_convert(eid, bolt_uuid) {
                    continue;
                }
                server.hurt_mob(eid, &src, LIGHTNING_DAMAGE, None);
            }
            EntData::Item { .. } => {
                // `Entity.thunderHit` → `hurtServer(lightningBolt, 5.0)` →
                // `ItemEntity.hurtServer` (`ItemEntity`): an invulnerable stack
                // survives the bolt (`isInvulnerableToBase`, `Entity`), a
                // damage-resistant one only when the type is in its tag (`canBeHurtBy`; lightning
                // is not fire), and the item dies once its health is spent, running
                // `getItem().onDestroyed(this)` first so a bundle or shulker box spills its
                // contents instead of vanishing with them.
                let _ = crate::entities::hurt_item_entity(server, eid, &src, None, LIGHTNING_DAMAGE);
            }
            // `Cushion.thunderHit` (`Cushion`): killed and dropped.
            EntData::Cushion { .. } => {
                crate::cushion::thunder_hit(server, eid, bolt);
            }
            _ => {
                // Remaining kinds (arrows, boats, minecarts, displays,
                // decorations) keep their `hurtServer` behaviour in
                // vanilla; none of them is modelled for lightning here.
            }
        }
    }
    let _ = pos;
    struck
}

/// `LightningBolt.tick`'s flash-end branch (`LightningBolt`): the
/// alive entities within ±15 blocks (`y-15 .. y+6+15`) that this bolt has not
/// struck yet, and every player within 256 blocks, fire `LIGHTNING_STRIKE`.
fn lightning_strike(server: &mut beichen_state::ServerState, level: LevelId, pos: Vec3, bolt: i32) {
    let already: Vec<i32> = match server.entity_of(bolt).map(|e| &e.data) {
        Some(EntData::Lightning { hit_entities, .. }) => hit_entities.clone(),
        _ => Vec::new(),
    };
    let box_ = Aabb::new(
        pos.x - 15.0,
        pos.y - 15.0,
        pos.z - 15.0,
        pos.x + 15.0,
        pos.y + 6.0 + 15.0,
        pos.z + 15.0,
    );
    let mut viewers: Vec<i32> = Vec::new();
    {
        let lvl = server.level(level);
        for e in lvl.entities.iter() {
            if e.removed || e.eid == bolt || already.contains(&e.eid) {
                continue;
            }
            let alive = !matches!(&e.data, EntData::Mob(m) if m.living.dead || m.living.is_dead_or_dying());
            let aabb = crate::vehicle::entity_aabb_of(e.kind, e.pos);
            if alive && aabb.intersects(&box_) {
                viewers.push(e.eid);
            }
        }
        for p in server.players().players.values() {
            if p.eid == bolt || p.level != level || p.dead || already.contains(&p.eid) {
                continue;
            }
            let aabb = beichen_combat::health::player_hitbox(p.pos);
            if aabb.intersects(&box_) {
                viewers.push(p.eid);
            }
        }
    }
    // `getPlayers(p -> p.distanceTo(this) < 256.0F)`.
    let players: Vec<i32> = server
        .players().players
        .values()
        .filter(|p| p.level == level && !p.dead)
        .filter(|p| {
            let dx = p.pos.x - pos.x;
            let dy = p.pos.y - pos.y;
            let dz = p.pos.z - pos.z;
            (dx * dx + dy * dy + dz * dz).sqrt() < 256.0
        })
        .map(|p| p.eid)
        .collect();
    for p in players {
        crate::advancements::lightning_struck(server, p, bolt, &viewers);
    }
}

/// `/summon lightning_bolt` without NBT — a bolt at the command position.
pub fn debug_spawn(server: &mut beichen_state::ServerState, level: LevelId, pos: Vec3, cause: Option<i32>) -> i32 {
    spawn_lightning(server, level, pos, false, cause)
}

/// The lightning damage source (`DamageTypes.LIGHTNING_BOLT`, `DamageTypes`).
pub fn damage_source<'a>() -> DamageSource<'a> {
    beichen_combat::health::mk_simple_source("minecraft:lightning_bolt")
}
