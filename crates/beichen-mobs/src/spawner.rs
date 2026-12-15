//! `SpawnerBlockEntity.serverTick` — the mob-spawner driver (M5).
//!
//! Port of `BaseSpawner` driven from
//! the per-level `World.spawners` list (`beichen_world::spawner`), plus
//! the block-event half of `delay()` (`SpawnerBlockEntity.broadcastEvent`
//! → `level.blockEvent(pos, Blocks.SPAWNER, 1, 0)`).
//!
//! Registered as a `BLOCK_ENTITIES` system when `Feature::Spawners` is on
//! (`Server::build_systems`); the list is drained/restored exactly like
//! `gameplay::furnace::tick` and liveness is one `block_state` read.
//!
//! The client half (`ClientboundBlockEntityDataPacket` for the rotating
//! display entity) is sent from the mutation paths that change the spawner
//! (`spawn egg` → [`send_spawner_update_packet`]); `SpawnerBlockEntity`
//! update tags strip `SpawnPotentials` (`getUpdateTag`).

use beichen_world::access::PlayerProbe;
use beichen_world::gamerules;
use beichen_world::spawner::Spawner;
use mc_data::entity::EntityType;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_nbt::{Compound, Tag};
use mc_protocol::Encode;

use crate::entities::{step_actor, with_step_actor};
use beichen_state::level::LevelId;
use beichen_player::conn::ConnExt;
use beichen_gameplay_world::WorldOps as _;

/// `Level.tickBlockEntities` for `SpawnerBlockEntity` (`Feature::Spawners`).
pub fn tick(server: &mut beichen_state::ServerState) {
    // `Level.isSpawnerBlockEnabled()` — `GameRules.SPAWNER_BLOCKS_WORK`.
    if !gamerules::get_bool(&server.core().gamerules, gamerules::rules::SPAWNER_BLOCKS_WORK) {
        return;
    }
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        // `Level.tickBlockEntities` runs inside `ServerLevel.tick`'s
        // `emptyTime < 300` gate (`ServerLevel`).
        if !server.worlds().levels[i].entities_tick()
            || server.worlds().levels[i].world.spawners.is_empty()
        {
            continue;
        }
        let spawner_rate = server.level_knobs(id).paper_world.tick_rates.mob_spawner;
        if spawner_rate <= 0 {
            continue;
        }
        // Paper's configurable spawner tick rate: a counting-down spawner only
        // wakes every `spawner_rate` ticks and then subtracts the whole
        // stride from its delay (so the average spawn cadence is unchanged),
        // while a spawner whose delay has run out retries every tick.
        let off_stride = spawner_rate > 1
            && server.worlds().levels[i].world_ticks.game_time() % spawner_rate as i64 != 0;
        // `DistanceManager`-style probe snapshot (same shape `level_ctx`
        // builds): world simulation reads position + spectator/alive/creative.
        let probes: Vec<PlayerProbe> = server
            .players().players
            .values()
            .filter(|p| p.level == id)
            .map(|p| PlayerProbe {
                eid: p.eid,
                pos: p.pos,
                chunk: p.chunk_pos(),
                spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
                creative: p.gamemode == beichen_player::GAMEMODE_CREATIVE,
                alive: !p.dead,
                sneaking: (p.shared_flag_bits & beichen_player::shared_flags::SHIFT) != 0,
                open_chest: None,
            })
            .collect();
        // `Level.random` — every spawner draw (delay, spawn pos, light test,
        // yaw) comes off this stream (`BaseSpawner.serverTick` uses
        // `level.getRandom()` / `level.random`).
        let mut random = server.worlds().levels[i].world_ticks.random;
        let mut spawners = std::mem::take(&mut server.worlds_mut().levels[i].world.spawners);
        let mut dead = Vec::new();
        for (j, (pos, s)) in spawners.iter_mut().enumerate() {
            if off_stride && s.spawn_delay > 0 {
                continue;
            }
            if !server.worlds().levels[i].world.should_tick_block_entity_at(*pos) {
                continue;
            }
            // Liveness: the block must still be a spawner (`LevelChunk
            // .setBlockState` drops the BE — our `sync_be_lists` removes the
            // list entry, this is the belt-and-braces read for chunk edits
            // that bypass it).
            if server.worlds().levels[i].world.block_state(*pos).block().name() != "minecraft:spawner" {
                dead.push(j);
                continue;
            }
            if server_tick(server, id, *pos, s, &probes, &mut random, spawner_rate) {
                persist(server, id, *pos, s);
            }
        }
        for j in dead.into_iter().rev() {
            spawners.swap_remove(j);
        }
        server.worlds_mut().levels[i].world.spawners = spawners;
        server.worlds_mut().levels[i].world_ticks.random = random;
    }
}

/// `BaseSpawner.serverTick` (`BaseSpawner`) for one spawner.
/// Returns true when the stored state changed structurally (a `delay()`
/// ran or the attempt path ran), i.e. the BE compound should be refreshed.
fn server_tick(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    s: &mut Spawner,
    probes: &[PlayerProbe],
    random: &mut mc_random::LegacyRandomSource,
    tick_stride: i32,
) -> bool {
    // `if (this.isNearPlayer(level, pos) && level.isSpawnerBlockEnabled())`
    // (`BaseSpawner`); `isNearPlayer` centers on the block
    // (`pos.getX() + 0.5`, `BaseSpawner`).
    if !beichen_world::spawner::has_nearby_alive_player(
        pos.x as f64 + 0.5,
        pos.y as f64 + 0.5,
        pos.z as f64 + 0.5,
        s.required_player_range as i32,
        probes,
    ) {
        return false;
    }
    if s.spawn_delay == -1 {
        // `if (this.spawnDelay == -1) this.delay(level, pos)`.
        s.delay(random);
        broadcast_event_1(server, level, pos);
    }
    if s.spawn_delay > 0 {
        // `if (this.spawnDelay > 0) { this.spawnDelay--; }`, or the whole
        // stride under a Paper tick rate above 1 (see `countdown_step`). The
        // decrement is part of the live state; the BE compound refresh is
        // deferred to `delay()`/attempt ticks (vanilla never `setChanged`s
        // the countdown either — the chunk save carries the live value).
        s.spawn_delay = countdown_step(s.spawn_delay, tick_stride);
        return false;
    }

    let mut delay_requested = false;
    'attempts: for _c in 0..s.spawn_count.max(0) {
        // `getOrCreateNextSpawnData(level, random, pos)`.
        let (name, entity_nbt, rules, no_config) = {
            let sd = s.get_or_create_next(random);
            let Some(name) = sd.entity_id().map(str::to_string) else {
                // `entityType.isEmpty()` → delay + return.
                delay_requested = true;
                break 'attempts;
            };
            (name, sd.entity.clone(), sd.rules, sd.has_no_configuration())
        };
        let Some(type_id) = mc_data::registry::protocol_id("minecraft:entity_type", &name) else {
            // `EntityType.by(input)` empty → the same delay path.
            delay_requested = true;
            break 'attempts;
        };
        let type_id = type_id as u16;
        // `Vec3 spawnPos = input.read("Pos", …).orElseGet(() -> new Vec3(
        //   pos.getX() + (random.nextDouble() - random.nextDouble()) * spawnRange + 0.5,
        //   pos.getY() + random.nextInt(3) - 1,
        //   pos.getZ() + (random.nextDouble() - random.nextDouble()) * spawnRange + 0.5))`
        // (`BaseSpawner`).
        let spawn_pos = read_spawn_pos(&entity_nbt).unwrap_or_else(|| {
            Vec3::new(
                pos.x as f64
                    + (random.next_double() - random.next_double()) * s.spawn_range as f64
                    + 0.5,
                pos.y as f64 + random.next_int_bound(3) as f64 - 1.0,
                pos.z as f64
                    + (random.next_double() - random.next_double()) * s.spawn_range as f64
                    + 0.5,
            )
        });
        // `if (level.noCollision(type.getSpawnAABB(spawnPos.x, y, z)))`
        // .
        if !crate::spawning::no_collision(
            server,
            level,
            crate::spawning::spawn_aabb(type_id, spawn_pos.x, spawn_pos.y, spawn_pos.z),
        ) {
            continue;
        }
        let spawn_block_pos = BlockPos::new(
            spawn_pos.x.floor() as i32,
            spawn_pos.y.floor() as i32,
            spawn_pos.z.floor() as i32,
        );
        // Custom spawn rules or `SpawnPlacements.checkSpawnRules(type, level,
        // SPAWNER, spawnBlockPos, level.getRandom())`.
        match rules {
            Some(r) => {
                // `!entityType.get().getCategory().isFriendly() &&
                // level.getDifficulty() == PEACEFUL` → continue.
                if !crate::spawning::category_is_friendly(type_id)
                    && crate::spawning::difficulty_is_peaceful(server)
                {
                    continue;
                }
                let bl = crate::spawning::block_light(server, level, spawn_block_pos);
                let sky = crate::spawning::effective_sky_brightness(
                    server,
                    level,
                    spawn_block_pos,
                );
                if !r.is_valid_position(bl, sky) {
                    continue;
                }
            }
            None => {
                if !crate::spawning::spawner_check_spawn_rules(
                    server,
                    level,
                    type_id,
                    spawn_block_pos,
                    random,
                ) {
                    continue;
                }
            }
        }
        // `int nearBy = level.getEntities(EntityTypeTest.forExactClass(
        // entity.getClass()), AABB(pos…pos+1).inflate(spawnRange),
        // NO_SPECTATORS).size()`.
        let rec = EntityType(type_id).record();
        let half_h = rec.height as f64 / 2.0;
        let d = s.spawn_range as f64;
        let near_box = Aabb::new(
            pos.x as f64 - d,
            pos.y as f64 - d,
            pos.z as f64 - d,
            pos.x as f64 + 1.0 + d,
            pos.y as f64 + 1.0 + d,
            pos.z as f64 + 1.0 + d,
        );
        let mut nearby_eids = Vec::new();
        server.level_mut(level).entities.nearby_entity_eids(near_box, &mut nearby_eids);
        let mut near_by = 0i32;
        let store = &server.level(level).entities;
        for other_eid in nearby_eids {
            let Some(e) = store.get(other_eid) else { continue };
            if e.removed || e.kind.type_name() != name {
                // `forExactClass` — exact type match.
                continue;
            }
            let feet = Vec3::new(e.pos.x, e.pos.y - half_h, e.pos.z);
            if near_box.intersects(&crate::spawning::spawn_aabb(
                type_id, feet.x, feet.y, feet.z,
            )) {
                near_by += 1;
            }
        }
        if near_by >= s.max_nearby_entities as i32 {
            // `if (nearBy >= this.maxNearbyEntities) { delay; return; }`
            // .
            delay_requested = true;
            break 'attempts;
        }
        // `entity.snapTo(entity.getX(), entity.getY(), entity.getZ(),
        // random.nextFloat() * 360.0F, 0.0F)` — drawn before the
        // tryAdd.
        let yaw = random.next_float() * 360.0;
        // `if (entity instanceof Mob mob)`: instance `checkSpawnRules(level,
        // SPAWNER)` (skipped under custom rules) `|| !mob
        // .checkSpawnObstruction(level)` → continue.
        if (rules.is_none()
            && !crate::spawning::mob_instance_check_spawn_rules(
                server,
                level,
                type_id,
                spawn_block_pos,
            ))
            || !crate::spawning::check_spawn_obstruction(server, level, type_id, spawn_pos)
        {
            continue;
        }
        // `EntityType.loadEntityRecursive(input, level, SPAWNER, snapTo)` +
        // `tryAddFreshEntityWithPassengers`: a null load or a
        // failed add both run `delay` + return. `finalizeSpawn` only fires
        // for a bare `{id}` compound.
        let Some(eid) = crate::mobs::spawn_mob_from_spawner(
            server,
            level,
            &entity_nbt,
            &name,
            spawn_pos,
            yaw,
            no_config,
        ) else {
            delay_requested = true;
            break 'attempts;
        };
        // `level.levelEvent(2004, pos, 0)` (`BaseSpawner`),
        // `level.gameEvent(entity, ENTITY_PLACE, spawnBlockPos)`;
        // `spawnAnim()` is a no-op for the ported families.
        server.effects_mut().push_level_event(level, 2004, pos, 0, None);
        use beichen_world::LevelAccess as _;
        server.level_ctx(level).game_event_at(
            beichen_world::game_event::GameEvent::ENTITY_PLACE,
            spawn_block_pos,
            beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
        );
        delay_requested = true;
    }
    if delay_requested {
        // `if (delay) this.delay(level, pos)`.
        s.delay(random);
        broadcast_event_1(server, level, pos);
    }
    true
}

/// One countdown step of `spawnDelay`: vanilla subtracts 1 per tick; with a
/// Paper spawner tick rate `stride > 1` the spawner only runs every `stride`
/// ticks, so it subtracts the whole stride (never below 0, so the next run
/// attempts the spawn instead of re-arming through the `-1` path).
fn countdown_step(delay: i16, stride: i32) -> i16 {
    let step = stride.clamp(1, i16::MAX as i32) as i16;
    delay.saturating_sub(step).max(0)
}

/// `input.read("Pos", Vec3.CODEC)` — the optional saved spawn position
/// (`BaseSpawner`): a `List` of three doubles.
pub fn read_spawn_pos(nbt: &Compound) -> Option<Vec3> {
    let list = match nbt.get("Pos") {
        Some(Tag::List(l)) => l,
        _ => return None,
    };
    let mut it = list.iter();
    let x = it.next()?.as_f64()?;
    let y = it.next()?.as_f64()?;
    let z = it.next()?.as_f64()?;
    Some(Vec3::new(x, y, z))
}

/// `SpawnerBlockEntity.broadcastEvent(level, pos, 1)` — `level.blockEvent(
/// pos, Blocks.SPAWNER, 1, 0)`: the client resets its `spawnDelay` display
/// (`BaseSpawner.onEventTriggered`).
fn broadcast_event_1(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let block = server.level(level).world.block_state(pos).block();
    beichen_gameplay_world::containers::broadcast_block_event(server, level, pos, 1, 0, block);
}

/// Write the live spawner state back into the stored BE compound (`BaseSpawner
/// .save`, `BaseSpawner`); the next chunk save carries it.
fn persist(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, s: &Spawner) {
    let world = &mut server.level_mut(level).world;
    let mut nbt = world.block_entity(pos).cloned().unwrap_or_else(|| {
        let mut c = Compound::new();
        c.put_str("id", "minecraft:mob_spawner");
        c.put_int("x", pos.x);
        c.put_int("y", pos.y);
        c.put_int("z", pos.z);
        c
    });
    s.to_nbt(&mut nbt);
    world.set_block_entity(pos, nbt);
}

/// `SpawnerBlockEntity.getUpdatePacket` (`SpawnerBlockEntity`) as
/// `Level.sendBlockUpdated(pos, state, state, 260)` sends it: the full save
/// minus `SpawnPotentials` in a `ClientboundBlockEntityDataPacket`. Sent
/// when a spawn egg retargets the spawner (`SpawnEggItem.useOn`) so the
/// client's rotating display swaps entity; the edit marker below rides the
/// block-update flush.
pub fn send_spawner_update_packet(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let world = &mut server.level_mut(level).world;
    let Some(s) = world.spawner_mut(pos).cloned() else { return };
    let mut nbt = world.block_entity(pos).cloned().unwrap_or_default();
    s.update_tag(&mut nbt);
    global_broadcast(server, level, pos, nbt);
}

/// `Level.tickBlockEntities` for `TrialSpawnerBlockEntity` — the
/// `TrialSpawner.tickServer` driver (`TrialSpawner`),
/// registered under the same `Feature::Spawners` gate as the base spawner.
pub fn trial_tick(server: &mut beichen_state::ServerState) {
    if !gamerules::get_bool(&server.core().gamerules, gamerules::rules::SPAWNER_BLOCKS_WORK) {
        return;
    }
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        // `Level.tickBlockEntities` runs inside `ServerLevel.tick`'s
        // `emptyTime < 300` gate (`ServerLevel`).
        if !server.worlds().levels[i].entities_tick()
            || server.worlds().levels[i].world.trial_spawners.is_empty()
        {
            continue;
        }
        // `PlayerDetector.NO_CREATIVE_PLAYERS` input snapshot
        // (`PlayerDetector`).
        let players: Vec<TrialPlayer> = server
            .players().players
            .values()
            .filter(|p| p.level == id)
            .map(|p| TrialPlayer {
                uuid: p.identity.uuid,
                feet: p.pos,
                eye: Vec3::new(p.pos.x, p.pos.y + beichen_player::pose_eye_height(p.pose), p.pos.z),
                creative: p.gamemode == beichen_player::GAMEMODE_CREATIVE,
                spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
                alive: !p.dead,
            })
            .collect();
        let mut random = server.worlds().levels[i].world_ticks.random;
        let mut list = std::mem::take(&mut server.worlds_mut().levels[i].world.trial_spawners);
        let mut dead = Vec::new();
        for (j, (pos, ts)) in list.iter_mut().enumerate() {
            if !server.worlds().levels[i].world.should_tick_block_entity_at(*pos) {
                continue;
            }
            let state = server.worlds().levels[i].world.block_state(*pos);
            if state.block().name() != "minecraft:trial_spawner" {
                dead.push(j);
                continue;
            }
            if trial_server_tick(server, id, *pos, ts, &players, &mut random) {
                persist_trial(server, id, *pos, ts);
            }
        }
        for j in dead.into_iter().rev() {
            list.swap_remove(j);
        }
        server.worlds_mut().levels[i].world.trial_spawners = list;
        server.worlds_mut().levels[i].world_ticks.random = random;
    }
}

/// One player as `PlayerDetector.NO_CREATIVE_PLAYERS` sees them.
struct TrialPlayer {
    uuid: uuid::Uuid,
    /// Feet position (`Player.blockPosition()` is derived from it).
    feet: Vec3,
    /// `Player.getEyePosition()`.
    eye: Vec3,
    creative: bool,
    spectator: bool,
    alive: bool,
}

/// `TrialSpawner.tickServer` (`TrialSpawner`) for one spawner.
/// Returns true when the persisted state or the block state changed.
fn trial_server_tick(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    ts: &mut beichen_world::trial_spawner::TrialSpawner,
    players: &[TrialPlayer],
    random: &mut mc_random::LegacyRandomSource,
) -> bool {
    let game_time = server.level(level).world_ticks.game_time();
    let state = server.level(level).world.block_state(pos);
    // `isOminous = blockState.getValue(OMINOUS)` (`TrialSpawnerBlockEntity`
    // `getState`/`tickServer(…, isOminous)`). The flag is read from the block; detection
    // (`trial_try_detect_players`) is what sets it.
    ts.is_ominous = beichen_world::blocks::prop(state, "ominous") == Some("true");
    let mut changed = false;
    // `this.data.currentMobs.removeIf(id -> shouldMobBeUntracked(...))`
    // (`TrialSpawner`).
    let before = ts.data.current_mobs.len();
    ts.data
        .current_mobs
        .retain(|u| trial_mob_tracked(server, level, pos, *u));
    if ts.data.current_mobs.len() != before {
        ts.data.next_mob_spawns_at =
            game_time + ts.active_config().ticks_between_spawn as i64;
        changed = true;
    }
    let current = beichen_world::blocks::prop(state, "trial_spawner_state")
        .and_then(beichen_world::trial_spawner::TrialSpawnerState::from_name)
        .unwrap_or(beichen_world::trial_spawner::TrialSpawnerState::Inactive);
    let next = trial_next_state(server, level, pos, ts, current, players, random, game_time);
    if next != current {
        set_trial_spawner_state(server, level, pos, ts, next);
        changed = true;
    }
    changed
}

/// `TrialSpawnerState.tickAndGetNext` (`TrialSpawnerState`).
fn trial_next_state(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    ts: &mut beichen_world::trial_spawner::TrialSpawner,
    current: beichen_world::trial_spawner::TrialSpawnerState,
    players: &[TrialPlayer],
    random: &mut mc_random::LegacyRandomSource,
    game_time: i64,
) -> beichen_world::trial_spawner::TrialSpawnerState {
    use beichen_world::trial_spawner::TrialSpawnerState as S;
    match current {
        S::Inactive => {
            // `data.getOrCreateDisplayEntity(trialSpawner, level,
            // WAITING_FOR_PLAYERS) == null ? this : WAITING_FOR_PLAYERS` —
            // non-null iff the spawn data carries an entity id.
            if trial_has_spawn_data(ts, random) {
                S::WaitingForPlayers
            } else {
                S::Inactive
            }
        }
        S::WaitingForPlayers => {
            if !trial_can_spawn_in_level(server) {
                ts.data.reset_statistics();
                S::WaitingForPlayers
            } else if !trial_has_mob_to_spawn(ts, random) {
                S::Inactive
            } else {
                trial_try_detect_players(server, level, pos, ts, players, game_time);
                if ts.data.detected_players.is_empty() {
                    S::WaitingForPlayers
                } else {
                    S::Active
                }
            }
        }
        S::Active => {
            if !trial_can_spawn_in_level(server) {
                ts.data.reset_statistics();
                return S::WaitingForPlayers;
            }
            if !trial_has_mob_to_spawn(ts, random) {
                return S::Inactive;
            }
            let additional_players = ts.data.count_additional_players();
            trial_try_detect_players(server, level, pos, ts, players, game_time);
            // `if (trialSpawner.isOminous()) spawnOminousOminousItemSpawner(...)`
            // (`TrialSpawnerState`), read after detection may have set the flag.
            if ts.is_ominous {
                spawn_ominous_item(server, level, pos, ts, players, random, game_time);
            }
            if ts
                .data
                .has_finished_spawning_all_mobs(ts.active_config(), additional_players)
            {
                if ts.data.have_all_current_mobs_died() {
                    // `cooldownEndsAt = gameTime + getTargetCooldownLength()`.
                    ts.data.cooldown_ends_at =
                        game_time + ts.target_cooldown_length as i64;
                    ts.data.total_mobs_spawned = 0;
                    ts.data.next_mob_spawns_at = 0;
                    S::WaitingForRewardEjection
                } else {
                    S::Active
                }
            } else {
                let ticks_between_spawn = ts.active_config().ticks_between_spawn as i64;
                let ready = ts
                    .data
                    .is_ready_to_spawn_next_mob(game_time, ts.active_config(), additional_players);
                if ready {
                    match trial_spawn_mob(server, level, pos, ts, random) {
                        Some(uuid) => {
                            ts.data.current_mobs.push(uuid);
                            ts.data.total_mobs_spawned += 1;
                            ts.data.next_mob_spawns_at = game_time + ticks_between_spawn;
                            if !ts.active_config().spawn_potentials.is_empty() {
                                let potentials = ts.active_config().spawn_potentials.clone();
                                let drawn =
                                    beichen_world::spawner::draw_potential(&potentials, random);
                                if let Some(d) = drawn {
                                    ts.data.next_spawn_data = Some(d);
                                    // `markUpdated` (`TrialSpawnerState`), inside `ifPresent`.
                                    send_trial_spawner_update_packet(server, level, pos, ts);
                                }
                            }
                        }
                        None => {}
                    }
                }
                S::Active
            }
        }
        S::WaitingForRewardEjection => {
            if ts
                .data
                .is_ready_to_open_shutter(game_time, ts.target_cooldown_length)
            {
                // Latch the first ejection grid time strictly after this
                // tick (`isReadyToEjectItems`'s 30-tick grid from the
                // cooldown start) in `next_mob_spawns_at`, which the
                // ejection states do not otherwise use. Per-tick this
                // ejects on exactly the vanilla grid times; a tick the
                // block entity does not run can no longer skip a grid
                // point and delay the reward by a whole cycle.
                ts.data.next_mob_spawns_at = trial_next_ejection_at(game_time, ts);
                S::EjectingReward
            } else {
                S::WaitingForRewardEjection
            }
        }
        S::EjectingReward => {
            // A spawner reloaded mid-ejection carries no latched grid;
            // arm the next grid time strictly after this tick.
            if ts.data.next_mob_spawns_at == 0 && ts.data.cooldown_ends_at != 0 {
                ts.data.next_mob_spawns_at = trial_next_ejection_at(game_time, ts);
                return S::EjectingReward;
            }
            let ready = if ts.data.next_mob_spawns_at != 0 {
                game_time >= ts.data.next_mob_spawns_at
            } else {
                ts.data
                    .is_ready_to_eject_items(game_time, ts.target_cooldown_length)
            };
            if !ready {
                return S::EjectingReward;
            }
            if ts.data.detected_players.is_empty() {
                ts.data.ejecting_loot_table = None;
                ts.data.next_mob_spawns_at = 0;
                return S::Cooldown;
            }
            if ts.data.next_mob_spawns_at != 0 {
                ts.data.next_mob_spawns_at += 30;
            }
            if ts.data.ejecting_loot_table.is_none() {
                // `config.lootTablesToEject().getRandom(random)`
                // (`TrialSpawnerState`).
                let tables = ts.active_config().loot_tables_to_eject.clone();
                ts.data.ejecting_loot_table = draw_loot_table(&tables, random);
            }
            if let Some(table) = ts.data.ejecting_loot_table.clone() {
                // `trialSpawner.ejectReward(level, pos, table)`
                // (`TrialSpawner`).
                eject_reward(server, level, pos, &table, random);
            }
            if !ts.data.detected_players.is_empty() {
                ts.data.detected_players.remove(0);
            }
            S::EjectingReward
        }
        S::Cooldown => {
            trial_try_detect_players(server, level, pos, ts, players, game_time);
            if !ts.data.detected_players.is_empty() {
                ts.data.total_mobs_spawned = 0;
                ts.data.next_mob_spawns_at = 0;
                S::Active
            } else if ts.data.is_cooldown_finished(game_time) {
                // `trialSpawner.removeOminous(level, pos)` (`TrialSpawnerState`).
                remove_ominous(server, level, pos, ts);
                ts.data.reset();
                S::WaitingForPlayers
            } else {
                S::Cooldown
            }
        }
    }
}

/// The first `isReadyToEjectItems` grid time strictly after `game_time`:
/// the cooldown start plus whole `TIME_BETWEEN_EACH_EJECTION` (30) steps.
/// Latched into `next_mob_spawns_at` on entering EJECTING_REWARD (see
/// `trial_next_state`) so a missed tick cannot skip the ejection.
fn trial_next_ejection_at(game_time: i64, ts: &beichen_world::trial_spawner::TrialSpawner) -> i64 {
    let started = ts.data.cooldown_ends_at - ts.target_cooldown_length as i64;
    let elapsed = (game_time - started).max(0);
    started + (elapsed / 30 + 1) * 30
}

/// `TrialSpawner.canSpawnInLevel` (`TrialSpawner`).
fn trial_can_spawn_in_level(server: &beichen_state::ServerState) -> bool {
    if !gamerules::get_bool(&server.core().gamerules, gamerules::rules::SPAWNER_BLOCKS_WORK) {
        return false;
    }
    if crate::spawning::difficulty_is_peaceful(server) {
        return false;
    }
    gamerules::get_bool(&server.core().gamerules, "spawn_mobs")
}

/// `data.getOrCreateNextSpawnData(...).getEntityToSpawn().getString("id")`
/// presence (`TrialSpawnerStateData`).
fn trial_has_spawn_data(
    ts: &mut beichen_world::trial_spawner::TrialSpawner,
    random: &mut mc_random::LegacyRandomSource,
) -> bool {
    if ts.data.next_spawn_data.is_none() {
        let potentials = ts.active_config().spawn_potentials.clone();
        ts.data.get_or_create_next_spawn_data(&potentials, random);
    }
    ts.data
        .next_spawn_data
        .as_ref()
        .and_then(|d| d.entity_id())
        .is_some()
}

/// `data.hasMobToSpawn` (`TrialSpawnerStateData`).
fn trial_has_mob_to_spawn(
    ts: &mut beichen_world::trial_spawner::TrialSpawner,
    random: &mut mc_random::LegacyRandomSource,
) -> bool {
    trial_has_spawn_data(ts, random) || !ts.active_config().spawn_potentials.is_empty()
}

/// `shouldMobBeUntracked` (`TrialSpawner`): the mob must exist,
/// be alive, live in this level and stay within 47 blocks of the spawner.
fn trial_mob_tracked(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos, id: uuid::Uuid) -> bool {
    let Some(e) = server.level(level).entities.iter().find(|e| e.uuid == id) else {
        return false;
    };
    if e.removed {
        return false;
    }
    let d = (e.pos.x.floor() as i32 - pos.x) as f64;
    let d2 = (e.pos.y.floor() as i32 - pos.y) as f64;
    let d3 = (e.pos.z.floor() as i32 - pos.z) as f64;
    d * d + d2 * d2 + d3 * d3 <= beichen_world::trial_spawner::MAX_MOB_TRACKING_DISTANCE_SQR
}

/// `TrialSpawnerStateData.tryDetectPlayers` (`TrialSpawnerStateData`):
/// detection is throttled to `(pos.asLong() + gameTime) % 20 == 0`. A spawner outside
/// COOLDOWN, or a non-ominous one in COOLDOWN, reads the line-of-sight players; a
/// bad-omen or trial-omen player among them makes the spawner ominous
/// (`applyOminous`), which re-arms even a COOLDOWN spawner. The first detected player
/// needs line of sight, later ones only range, and any new player pushes
/// `nextMobSpawnsAt` out by at least 40 ticks.
fn trial_try_detect_players(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    ts: &mut beichen_world::trial_spawner::TrialSpawner,
    players: &[TrialPlayer],
    game_time: i64,
) {
    use beichen_world::trial_spawner::TrialSpawnerState as S;
    let throttled =
        (beichen_world::trial_spawner::packed_block_pos(pos) + game_time) % 20 != 0;
    if throttled {
        return;
    }
    let state = trial_state_of(server, level, pos);
    // `(!COOLDOWN || !isOminous)`: an ominous spawner in COOLDOWN does not scan.
    if state == S::Cooldown && ts.is_ominous {
        return;
    }
    let in_line_of_sight = trial_detect_players(server, level, pos, ts, players, true);
    // `!isOminous && !inLineOfSightPlayers.isEmpty()` → `findPlayerWithOminousEffect`.
    let mut became_ominous = false;
    if !ts.is_ominous {
        if let Some((uuid, bad_omen)) = find_player_with_ominous_effect(server, &in_line_of_sight) {
            if bad_omen {
                transform_bad_omen_into_trial_omen(server, uuid);
            }
            // `level.levelEvent(3020, BlockPos.containing(player.getEyePosition()), 0)`, then `applyOminous`
            // (`TrialSpawner.applyOminous`): both are the found player's doing, so that player is their actor.
            let actor = player_eid(server, uuid);
            if let Some(p) = players.iter().find(|p| p.uuid == uuid) {
                let eye = BlockPos::new(
                    p.eye.x.floor() as i32,
                    p.eye.y.floor() as i32,
                    p.eye.z.floor() as i32,
                );
                with_step_actor(server, actor, |server| server.broadcast_level_event_at(level, 3020, eye, 0));
            }
            with_step_actor(server, actor, |server| apply_ominous(server, level, pos, ts));
            became_ominous = true;
        }
    }
    // `!COOLDOWN || becameOminous` gates the add.
    if state != S::Cooldown || became_ominous {
        let found = if ts.data.detected_players.is_empty() {
            in_line_of_sight
        } else {
            trial_detect_players(server, level, pos, ts, players, false)
        };
        let mut newly = Vec::new();
        for id in found {
            if !ts.data.detected_players.contains(&id) {
                ts.data.detected_players.push(id);
                newly.push(id);
            }
        }
        if !newly.is_empty() {
            ts.data.next_mob_spawns_at = (game_time + 40).max(ts.data.next_mob_spawns_at);
            if !became_ominous {
                let event = if ts.is_ominous { 3019 } else { 3013 };
                let count = ts.data.detected_players.len() as i32;
                let actor = step_actor(server, newly.iter());
                with_step_actor(server, actor, |server| server.broadcast_level_event_at(level, event, pos, count));
            }
        }
    }
}

/// `TrialSpawnerStateData.findPlayerWithOminousEffect` (`TrialSpawnerStateData`):
/// a trial-omen player wins at once; otherwise the last bad-omen player in sight.
fn find_player_with_ominous_effect(
    server: &beichen_state::ServerState,
    uuids: &[uuid::Uuid],
) -> Option<(uuid::Uuid, bool)> {
    let mut bad_omen = None;
    for uuid in uuids {
        let Some(eid) = player_eid(server, *uuid) else { continue };
        if player_has_effect(server, eid, "minecraft:trial_omen") {
            return Some((*uuid, false));
        }
        if player_has_effect(server, eid, "minecraft:bad_omen") {
            bad_omen = Some(*uuid);
        }
    }
    bad_omen.map(|uuid| (uuid, true))
}

/// `TrialSpawnerStateData.transformBadOmenIntoTrialOmen` (`TrialSpawnerStateData`):
/// the bad omen is replaced by a trial omen one level up, lasting 18000 ticks per level.
fn transform_bad_omen_into_trial_omen(server: &mut beichen_state::ServerState, uuid: uuid::Uuid) {
    let Some(eid) = player_eid(server, uuid) else { return };
    let amplifier = server
        .players().players
        .get(&eid)
        .and_then(|p| {
            p.effects
                .values()
                .find(|i| i.effect_data().name == "minecraft:bad_omen")
        })
        .map(|i| i.amplifier);
    let Some(amplifier) = amplifier else { return };
    let duration = 18000 * (amplifier + 1);
    let bad_omen_id = mc_rules::effects::MobEffect::from_name("minecraft:bad_omen")
        .map(|e| e.id)
        .unwrap_or(0);
    beichen_combat::health::remove_effect(server, eid, bad_omen_id);
    if let Some(trial) = mc_rules::effects::MobEffect::from_name("minecraft:trial_omen") {
        beichen_combat::health::apply_effect(
            server,
            eid,
            mc_rules::effects::MobEffectInstance::with_details(trial, duration, 0, false, true, true),
        );
    }
}

/// `TrialSpawner.applyOminous` (`TrialSpawner`): the block turns ominous,
/// the `3020` event fires, and the normal wave is cleared by
/// `resetAfterBecomingOminous`.
fn apply_ominous(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    ts: &mut beichen_world::trial_spawner::TrialSpawner,
) {
    set_trial_spawner_ominous(server, level, pos, true);
    server.broadcast_level_event_at(level, 3020, pos, 1);
    ts.is_ominous = true;
    reset_after_becoming_ominous(server, level, pos, ts);
}

/// `TrialSpawner.removeOminous` (`TrialSpawner`).
fn remove_ominous(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    ts: &mut beichen_world::trial_spawner::TrialSpawner,
) {
    set_trial_spawner_ominous(server, level, pos, false);
    ts.is_ominous = false;
}

/// `setBlockAndUpdate(pos, state.setValue(TrialSpawnerBlock.OMINOUS, on))`.
fn set_trial_spawner_ominous(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, on: bool) {
    let old = server.level(level).world.block_state(pos);
    let state = beichen_world::blocks::set(old, "ominous", if on { "true" } else { "false" });
    server.set_block(level, pos, state, beichen_world::update::flags::UPDATE_ALL);
}

/// `TrialSpawnerStateData.resetAfterBecomingOminous` (`TrialSpawnerStateData`): each
/// tracked mob is discarded with a `3012` flame, then the next spawn and the item-shower
/// cooldown restart on the ominous config. `Mob.dropPreservedEquipment` is not ported.
fn reset_after_becoming_ominous(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    ts: &mut beichen_world::trial_spawner::TrialSpawner,
) {
    let game_time = server.level(level).world_ticks.game_time();
    for uuid in ts.data.current_mobs.clone() {
        let Some((eid, block)) = entity_by_uuid(server, level, uuid) else { continue };
        server.broadcast_level_event_at(level, 3012, block, 0);
        crate::entities::remove_entity(server, eid);
    }
    let ominous = ts.ominous_config.value();
    if !ominous.spawn_potentials.is_empty() {
        ts.data.next_spawn_data = None;
    }
    let next_spawn = game_time + ominous.ticks_between_spawn as i64;
    let next_item = game_time + ominous.ticks_between_item_spawners();
    ts.data.total_mobs_spawned = 0;
    ts.data.current_mobs.clear();
    ts.data.next_mob_spawns_at = next_spawn;
    send_trial_spawner_update_packet(server, level, pos, ts);
    ts.data.cooldown_ends_at = next_item;
}

/// `TrialSpawnerState.spawnOminousOminousItemSpawner` (`TrialSpawnerState`):
/// while ominous, an item from the dispensing table drops above a tracked mob or a
/// nearby player, at most once per `ticksBetweenItemSpawners`.
fn spawn_ominous_item(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    ts: &mut beichen_world::trial_spawner::TrialSpawner,
    players: &[TrialPlayer],
    random: &mut mc_random::LegacyRandomSource,
    game_time: i64,
) {
    ensure_dispensing_items(server, level, pos, ts);
    let Some(item) = ts
        .data
        .dispensing
        .as_deref()
        .and_then(|drops| draw_weighted_item(drops, random))
    else {
        return;
    };
    // `timeToSpawnItemSpawner`: `gameTime >= cooldownEndsAt`.
    if game_time < ts.data.cooldown_ends_at {
        return;
    }
    let Some(spawn_at) = ominous_spawn_position(server, level, pos, ts, players, random) else {
        return;
    };
    // `OminousItemSpawner.create` draws `nextIntBetweenInclusive(60, 120)` from the level random.
    let after = (random.next_int_bound(61) + 60) as i64;
    beichen_combat::ominous::spawn_with_delay(server, level, spawn_at, item, after);
    // `(nextFloat() - nextFloat()) * 0.2F + 1.0F`, left operand first.
    let first = random.next_float();
    let second = random.next_float();
    let pitch = (first - second) * 0.2 + 1.0;
    let block_center = Vec3::new(
        spawn_at.x.floor() + 0.5,
        spawn_at.y.floor() + 0.5,
        spawn_at.z.floor() + 0.5,
    );
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:block.trial_spawner.spawn_item_begin",
        block_center,
        crate::entities::SoundSource::Blocks,
        1.0,
        pitch,
    );
    ts.data.cooldown_ends_at = game_time + ts.ominous_config.value().ticks_between_item_spawners();
}

/// `TrialSpawnerState.calculatePositionToSpawnSpawner` and `calculatePositionAbove`
/// (`TrialSpawnerState`): the eligible entity is a tracked mob or a
/// detected player inside the spawner's range; the item lands one block below the
/// first block hit by a ray up from the entity, which must not be solid.
fn ominous_spawn_position(
    server: &beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    ts: &beichen_world::trial_spawner::TrialSpawner,
    players: &[TrialPlayer],
    random: &mut mc_random::LegacyRandomSource,
) -> Option<Vec3> {
    let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    let range = ts.required_player_range as f64;
    let within = |p: Vec3| {
        let dx = p.x - center.x;
        let dy = p.y - center.y;
        let dz = p.z - center.z;
        dx * dx + dy * dy + dz * dz <= range * range
    };
    // `Player.getBbHeight()` standing (1.8); a pose-aware height is not tracked here.
    const PLAYER_HEIGHT: f64 = 1.8;
    let near_players: Vec<(Vec3, f64)> = ts
        .data
        .detected_players
        .iter()
        .filter_map(|u| players.iter().find(|p| p.uuid == *u))
        .filter(|p| !p.creative && !p.spectator && p.alive && within(p.feet))
        .map(|p| (p.feet, PLAYER_HEIGHT))
        .collect();
    if near_players.is_empty() {
        return None;
    }
    let near_mobs: Vec<(Vec3, f64)> = ts
        .data
        .current_mobs
        .iter()
        .filter_map(|u| {
            server
                .level(level)
                .entities
                .iter()
                .find(|e| e.uuid == *u && !e.removed)
        })
        .filter(|e| within(e.pos))
        .map(|e| (e.pos, e.kind.dims().1 as f64))
        .collect();
    let eligible = if random.next_boolean() { near_mobs } else { near_players };
    if eligible.is_empty() {
        return None;
    }
    let (entity_pos, height) = if eligible.len() == 1 {
        eligible[0]
    } else {
        eligible[random.next_int_bound(eligible.len() as i32) as usize]
    };
    // `entity.getBbHeight() + 2.0F + level.getRandom().nextInt(4)`, in float.
    let offset = (height as f32 + 2.0 + random.next_int_bound(4) as f32) as f64;
    let try_pos = Vec3::new(entity_pos.x, entity_pos.y + offset, entity_pos.z);
    let getter = beichen_player::entity::store::PhysicsWorld {
        world: &server.level(level).world,
    };
    let hit = match mc_physics::clip_blocks(
        entity_pos,
        try_pos,
        &getter,
        mc_physics::ShapeMode::Outline,
        mc_physics::FluidMode::None,
    ) {
        Some(hit) => hit.pos,
        // A miss reports the block containing the end point.
        None => BlockPos::new(
            try_pos.x.floor() as i32,
            try_pos.y.floor() as i32,
            try_pos.z.floor() as i32,
        ),
    };
    // `Vec3.atCenterOf(hit).relative(DOWN, 1.0)`: the block one below the hit.
    let below = BlockPos::new(hit.x, hit.y - 1, hit.z);
    let below_box = mc_data::math::Aabb::new(
        below.x as f64,
        below.y as f64,
        below.z as f64,
        below.x as f64 + 1.0,
        below.y as f64 + 1.0,
        below.z as f64 + 1.0,
    );
    if mc_physics::collide::box_collides(below_box, &getter, &[], None) {
        return None;
    }
    Some(Vec3::new(hit.x as f64 + 0.5, hit.y as f64 - 0.5, hit.z as f64 + 0.5))
}

/// `TrialSpawnerStateData.getDispensingItems` (`TrialSpawnerStateData`): the
/// `itemsToDropWhenOminous` table rolled once with the seed `level.getSeed() +
/// lowResolutionPosition.asLong()`, each stack weighted by its count. Filled into the
/// spawner's cache while non-empty, as vanilla caches `dispensing`; the caller borrows it.
fn ensure_dispensing_items(
    server: &beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    ts: &mut beichen_world::trial_spawner::TrialSpawner,
) {
    if ts.data.dispensing.is_some() {
        return;
    }
    let table_name = ts.active_config().items_to_drop_when_ominous.clone();
    // `lowResolutionPosition` (`TrialSpawnerStateData`): floor(x/30), floor(y/20), floor(z/30).
    let low = BlockPos::new(
        (pos.x as f32 / 30.0).floor() as i32,
        (pos.y as f32 / 20.0).floor() as i32,
        (pos.z as f32 / 30.0).floor() as i32,
    );
    let seed = server
        .level(level)
        .world
        .level_dat
        .seed
        .wrapping_add(beichen_world::trial_spawner::packed_block_pos(low));
    let tables = server.core().loot_tables.clone();
    let Some(loot) = tables.get(&table_name) else { return };
    let enchantments = server.core().enchantments.clone();
    let lc = mc_loot::LootContext {
        item_modifiers: Some(&server.core().item_modifiers),
        predicates: Some(&server.core().predicates),
        raining: Some(server.core().weather_rain),
        thundering: Some(server.core().weather_thunder),
        day_time: Some(server.level(level).world.level_dat.time_of_day),
        ..Default::default()
    };
    // `RandomSource.create(seed)` (`LootContext.Builder.withOptionalRandomSeed`).
    let mut rng = mc_random::LegacyRandomSource::new(seed);
    let drops = mc_loot::eval_table_with_tables_and_enchantments(
        loot,
        &lc,
        Some(&tables),
        &enchantments,
        &mut LegacyLootRng(&mut rng),
    );
    if drops.is_empty() {
        return;
    }
    let weighted: Vec<(mc_protocol::item::ItemStack, i32)> = drops
        .into_iter()
        .map(|stack| {
            let weight = stack.count;
            let mut one = stack;
            one.count = 1;
            (one, weight)
        })
        .collect();
    ts.data.dispensing = Some(weighted);
}

/// `WeightedList.getRandom` (`WeightedList`): an empty list draws nothing; otherwise
/// `nextInt(totalWeight)` selects the entry whose cumulative weight range holds the roll.
fn draw_weighted_item(
    entries: &[(mc_protocol::item::ItemStack, i32)],
    random: &mut mc_random::LegacyRandomSource,
) -> Option<mc_protocol::item::ItemStack> {
    let total: i32 = entries.iter().map(|(_, w)| *w).sum();
    if entries.is_empty() || total <= 0 {
        return None;
    }
    let mut roll = random.next_int_bound(total);
    for (item, weight) in entries {
        if roll < *weight {
            return Some(item.clone());
        }
        roll -= *weight;
    }
    None
}

fn player_eid(server: &beichen_state::ServerState, uuid: uuid::Uuid) -> Option<i32> {
    server
        .players().players
        .iter()
        .find(|(_, p)| p.identity.uuid == uuid)
        .map(|(eid, _)| *eid)
}

fn player_has_effect(server: &beichen_state::ServerState, eid: i32, name: &str) -> bool {
    server
        .players().players
        .get(&eid)
        .is_some_and(|p| p.effects.values().any(|i| i.effect_data().name == name))
}

/// The live entity tracked by a trial spawner (`level.getEntity(uuid)`) and its block position.
fn entity_by_uuid(server: &beichen_state::ServerState, level: LevelId, uuid: uuid::Uuid) -> Option<(i32, BlockPos)> {
    server
        .level(level)
        .entities
        .iter()
        .find(|e| e.uuid == uuid && !e.removed)
        .map(|e| {
            (
                e.eid,
                BlockPos::new(e.pos.x.floor() as i32, e.pos.y.floor() as i32, e.pos.z.floor() as i32),
            )
        })
}

/// `PlayerDetector.NO_CREATIVE_PLAYERS` (`PlayerDetector`): players
/// whose block position is `closerThan(pos, requiredPlayerRange)`, not
/// creative/spectator, optionally with line of sight.
fn trial_detect_players(
    server: &beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    ts: &beichen_world::trial_spawner::TrialSpawner,
    players: &[TrialPlayer],
    require_line_of_sight: bool,
) -> Vec<uuid::Uuid> {
    let range = ts.required_player_range;
    players
        .iter()
        .filter(|p| {
            if !p.alive || p.creative || p.spectator {
                return false;
            }
            // `BlockPos.closerThan(pos, range)` = `distSqr < Mth.square(range)`
            // (`Vec3i`): a sphere, not the cube of the three axes.
            let dx = (p.feet.x.floor() as i32 - pos.x) as f64;
            let dy = (p.feet.y.floor() as i32 - pos.y) as f64;
            let dz = (p.feet.z.floor() as i32 - pos.z) as f64;
            let r = range as f64;
            dx * dx + dy * dy + dz * dz < r * r
        })
        .filter(|p| !require_line_of_sight || trial_in_line_of_sight(server, level, pos, p.eye))
        .map(|p| p.uuid)
        .collect()
}

/// `PlayerDetector.inLineOfSight` (`PlayerDetector`): a visual ray
/// from `pos.getCenter()` to the eye, hit-free or hitting the spawner's own
/// block (`ShapeMode::Outline` stands in for `ClipContext.Block.VISUAL`).
fn trial_in_line_of_sight(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos, eye: Vec3) -> bool {
    let origin = Vec3::new(
        pos.x as f64 + 0.5,
        pos.y as f64 + 0.5,
        pos.z as f64 + 0.5,
    );
    let world = &server.level(level).world;
    let getter = beichen_player::entity::store::PhysicsWorld { world };
    match mc_physics::clip_blocks(
        eye,
        origin,
        &getter,
        mc_physics::ShapeMode::Outline,
        mc_physics::FluidMode::None,
    ) {
        None => true,
        Some(hit) => hit.pos == pos,
    }
}

/// `TrialSpawner.spawnMob` (`TrialSpawner`).
fn trial_spawn_mob(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    ts: &mut beichen_world::trial_spawner::TrialSpawner,
    random: &mut mc_random::LegacyRandomSource,
) -> Option<uuid::Uuid> {
    let (spawn_range, potentials) = {
        let cfg = ts.active_config();
        (cfg.spawn_range, cfg.spawn_potentials.clone())
    };
    let (name, entity_nbt, no_config, equipment) = {
        let sd = ts
            .data
            .get_or_create_next_spawn_data(&potentials, random)
            .clone();
        let Some(name) = sd.entity_id().map(str::to_string) else {
            return None;
        };
        // `SpawnData.getEquipment()` (`SpawnData`): the `equipment` key the spawn data carries.
        let equipment = sd
            .extra
            .get_compound("equipment")
            .and_then(crate::mobs::equipment::read_equipment_table);
        (name, sd.entity.clone(), sd.has_no_configuration(), equipment)
    };
    let Some(type_id) = mc_data::registry::protocol_id("minecraft:entity_type", &name) else {
        return None;
    };
    let type_id = type_id as u16;
    let spawn_pos = read_spawn_pos(&entity_nbt).unwrap_or_else(|| {
        Vec3::new(
            pos.x as f64 + (random.next_double() - random.next_double()) * spawn_range as f64 + 0.5,
            pos.y as f64 + random.next_int_bound(3) as f64 - 1.0,
            pos.z as f64 + (random.next_double() - random.next_double()) * spawn_range as f64 + 0.5,
        )
    });
    if !crate::spawning::no_collision(
        server,
        level,
        crate::spawning::spawn_aabb(type_id, spawn_pos.x, spawn_pos.y, spawn_pos.z),
    ) {
        return None;
    }
    if !trial_in_line_of_sight(
        server,
        level,
        pos,
        Vec3::new(spawn_pos.x, spawn_pos.y, spawn_pos.z),
    ) {
        return None;
    }
    let spawn_block_pos = BlockPos::new(
        spawn_pos.x.floor() as i32,
        spawn_pos.y.floor() as i32,
        spawn_pos.z.floor() as i32,
    );
    if !crate::spawning::trial_check_spawn_rules(
        server,
        level,
        type_id,
        spawn_block_pos,
        random,
    ) {
        return None;
    }
    let yaw = random.next_float() * 360.0;
    // `if (entity instanceof Mob mob) { if (!mob.checkSpawnObstruction(level)) return Optional.empty(); … }`
    // — the obstruction test runs BEFORE `tryAddFreshEntityWithPassengers`
    // (`TrialSpawner` precede), so an obstructed attempt never reaches
    // the add: no entity id, no tracking packet, no `CreatureSpawn` event. Adding first and
    // removing afterwards (the old order) let the seam and the tracker see the mob.
    if !crate::spawning::check_spawn_obstruction(server, level, type_id, spawn_pos) {
        return None;
    }
    let eid = crate::mobs::spawn_mob_from_trial_spawner(
        server,
        level,
        &entity_nbt,
        &name,
        spawn_pos,
        yaw,
        no_config,
    )?;
    // `nextSpawnData.getEquipment().ifPresent(mob::equip)` (`TrialSpawner`), after the finalize and the
    // persistence flag: the table rolls and sets the slots and drop chances.
    if let Some((table, chances)) = equipment {
        crate::mobs::equipment::equip_from_table(server, eid, &table, chances);
    }
    server.entity_of(eid).map(|e| e.uuid)
}

/// `LootRng` over the level's `LegacyRandomSource` (`level.getRandom()`),
/// the stream `TrialSpawner.ejectReward`'s `LootParams` pulls from
/// (`LootContext.getRandom()` → `level.random` when no seed is set).
pub struct LegacyLootRng<'a>(pub &'a mut mc_random::LegacyRandomSource);

impl mc_loot::LootRng for LegacyLootRng<'_> {
    fn next_f32(&mut self) -> f32 {
        self.0.next_float()
    }
    fn next_i32(&mut self, bound: i32) -> i32 {
        if bound <= 0 { 0 } else { self.0.next_int_bound(bound) }
    }
    fn next_bool(&mut self) -> bool {
        self.0.next_boolean()
    }
}

/// `TrialSpawner.ejectReward` (`TrialSpawner`): roll the
/// ejection table with an EMPTY `LootContext`, then `DefaultDispenseItemBehavior
/// .spawnItem(level, item, 2, Direction.UP, Vec3.atBottomCenterOf(pos)
/// .relative(UP, 1.2))` per drop, and fire level event 3014 when anything
/// dropped.
fn eject_reward(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    table: &str,
    random: &mut mc_random::LegacyRandomSource,
) {
    let tables = server.core().loot_tables.clone();
    let Some(loot) = tables.get(table) else { return };
    let enchantments = server.core().enchantments.clone();
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(level).world.level_dat.time_of_day;
    let drops = match tables.named_random_sequence(table) {
        Some(key) => {
            let mut stream = server.take_loot_stream(level, Some(key.as_str()));
            let lc = mc_loot::LootContext {
                item_modifiers: Some(&server.core().item_modifiers),
                predicates: Some(&server.core().predicates),
                raining: Some(raining),
                thundering: Some(thundering),
                day_time: Some(day_time),
                ..Default::default()
            };
            let drops = mc_loot::eval_table_with_tables_and_enchantments(
                loot,
                &lc,
                Some(&tables),
                &enchantments,
                &mut stream.rng(),
            );
            server.put_loot_stream(level, stream);
            drops
        }
        None => {
            let lc = mc_loot::LootContext {
                item_modifiers: Some(&server.core().item_modifiers),
                predicates: Some(&server.core().predicates),
                raining: Some(raining),
                thundering: Some(thundering),
                day_time: Some(day_time),
                ..Default::default()
            };
            mc_loot::eval_table_with_tables_and_enchantments(
                loot,
                &lc,
                Some(&tables),
                &enchantments,
                &mut LegacyLootRng(random),
            )
        }
    };
    if drops.is_empty() {
        return;
    }
    // `Vec3.atBottomCenterOf(pos).relative(Direction.UP, 1.2)` is the FEET
    // position the item entity spawns at (`spawnItem` subtracts 0.125 along
    // the Y axis before constructing it).
    let origin = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 1.2, pos.z as f64 + 0.5);
    for stack in drops {
        if stack.is_empty() {
            continue;
        }
        // `spawnItem(…, 2, Direction.UP, …)`: `pow = nextDouble()*0.1 + 0.2`,
        // velocity `triangle(0, 0.0172275*2)` horizontally (UP has stepX/Z 0)
        // and `triangle(0.2, 0.0172275*2)` vertically.
        let pow = random.next_double() * 0.1 + 0.2;
        let _ = pow; // UP has no horizontal step, so `pow` never reaches the velocity.
        let vx = triangle(random, 0.0, 0.0172275 * 2.0);
        let vy = triangle(random, 0.2, 0.0172275 * 2.0);
        let vz = triangle(random, 0.0, 0.0172275 * 2.0);
        crate::entities::spawn_item_entity_exact_with_delay(
            server,
            level,
            Vec3::new(origin.x, origin.y - 0.125, origin.z),
            Vec3::new(vx, vy, vz),
            stack,
            10,
        );
    }
    server.effects_mut().push_level_event(level, 3014, pos, 0, None);
}

/// `RandomSource.triangle(mean, spread)` (`util/RandomSource`).
fn triangle(random: &mut mc_random::LegacyRandomSource, mean: f64, spread: f64) -> f64 {
    mean + spread * (random.next_double() - random.next_double())
}

/// `WeightedList.getRandom` over the ejection tables.
fn draw_loot_table(
    tables: &[(String, i32)],
    random: &mut mc_random::LegacyRandomSource,
) -> Option<String> {
    let total: i64 = tables.iter().map(|(_, w)| (*w).max(0) as i64).sum();
    if total <= 0 {
        return None;
    }
    let mut roll = random.next_int_bound(total as i32);
    for (id, w) in tables {
        let w = (*w).max(0);
        if roll < w {
            return Some(id.clone());
        }
        roll -= w;
    }
    tables.last().map(|(id, _)| id.clone())
}

/// `Level.getBlockState(pos).getValue(TRIAL_SPAWNER_STATE)`.
fn trial_state_of(
    server: &beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
) -> beichen_world::trial_spawner::TrialSpawnerState {
    let state = server.level(level).world.block_state(pos);
    beichen_world::blocks::prop(state, "trial_spawner_state")
        .and_then(beichen_world::trial_spawner::TrialSpawnerState::from_name)
        .unwrap_or(beichen_world::trial_spawner::TrialSpawnerState::Inactive)
}

/// `TrialSpawnerBlockEntity.setState` (`TrialSpawnerBlockEntity`): `setChanged` and
/// `level.setBlockAndUpdate(pos, state.setValue(TRIAL_SPAWNER_STATE, state))`. The block-entity
/// update tag goes out after the write, as the chunk broadcast of that block update does.
fn set_trial_spawner_state(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    ts: &beichen_world::trial_spawner::TrialSpawner,
    next: beichen_world::trial_spawner::TrialSpawnerState,
) {
    let old = server.level(level).world.block_state(pos);
    let state = beichen_world::blocks::set(old, "trial_spawner_state", next.name());
    server.set_block(
        level,
        pos,
        state,
        beichen_world::update::flags::UPDATE_ALL | beichen_world::update::flags::UPDATE_IMMEDIATE,
    );
    send_trial_spawner_update_packet(server, level, pos, ts);
}

/// `TrialSpawnerBlockEntity.markUpdated` (`TrialSpawnerBlockEntity`): `setChanged`,
/// then `level.sendBlockUpdated(pos, state, state, 3)`, which sends the block-entity update tag
/// (`TrialSpawnerBlockEntity.getUpdateTag` → `TrialSpawnerStateData.getUpdateTag(state)`,
/// `TrialSpawnerStateData`). The caller passes the spawner it holds: `trial_tick` takes
/// the level's spawner list out of the world while it ticks, so a lookup by position finds nothing.
pub fn send_trial_spawner_update_packet(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    ts: &beichen_world::trial_spawner::TrialSpawner,
) {
    let state = trial_state_of(server, level, pos);
    // `getUpdateTag` builds a fresh compound (`TrialSpawnerStateData`): only the
    // spawn data and, while ACTIVE, `next_mob_spawns_at`. The stored block-entity compound is not
    // part of it.
    let mut nbt = Compound::new();
    ts.update_tag(state, &mut nbt);
    global_broadcast(server, level, pos, nbt);
}

/// Write the live trial-spawner state back into the stored BE compound
/// (`TrialSpawner.store`, `TrialSpawner`).
fn persist_trial(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    ts: &beichen_world::trial_spawner::TrialSpawner,
) {
    let world = &mut server.level_mut(level).world;
    let mut nbt = world.block_entity(pos).cloned().unwrap_or_else(|| {
        let mut c = Compound::new();
        c.put_str("id", "minecraft:trial_spawner");
        c.put_int("x", pos.x);
        c.put_int("y", pos.y);
        c.put_int("z", pos.z);
        c
    });
    ts.store_to_nbt(&mut nbt);
    world.set_block_entity(pos, nbt);
}

pub fn global_broadcast(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, nbt: Compound) {
    use mc_protocol::packets::play_clientbound_world as wp;
    let Some((entity_type, tag)) = beichen_gameplay_world::blocks::block_entity_update(server, level, pos, &nbt) else {
        return;
    };
    let mut body = Vec::with_capacity(64);
    wp::BlockEntityData { pos, entity_type, tag }
    .encode(&mut body);
    let bytes = bytes::Bytes::from(body);
    let cp = mc_data::math::ChunkPos::new(pos.x >> 4, pos.z >> 4);
    for p in server.players().players.values() {
        if p.level == level && p.is_chunk_tracked(cp) {
            p.conn.send_shared(wp::BlockEntityData::ID, bytes.clone());
        }
    }
}

#[cfg(test)]
mod spawner_cadence_tests {
    use super::countdown_step;

    #[test]
    fn vanilla_stride_counts_down_one_per_tick() {
        assert_eq!(countdown_step(20, 1), 19);
        assert_eq!(countdown_step(1, 1), 0);
    }

    #[test]
    fn paper_stride_subtracts_the_whole_stride_without_going_negative() {
        // A spawner ticked every 4 ticks keeps the vanilla average cadence.
        assert_eq!(countdown_step(200, 4), 196);
        assert_eq!(countdown_step(3, 4), 0);
        let mut d = 200i16;
        let mut runs = 0;
        while d > 0 {
            d = countdown_step(d, 4);
            runs += 1;
        }
        assert_eq!(runs, 50, "200 ticks of delay at stride 4 = 50 spawner runs");
    }

    #[test]
    fn degenerate_strides_are_clamped() {
        assert_eq!(countdown_step(10, 0), 9);
        assert_eq!(countdown_step(10, i32::MAX), 0);
    }
}
