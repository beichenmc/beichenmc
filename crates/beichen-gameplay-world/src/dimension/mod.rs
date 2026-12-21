//! Cross-level player movement — `ServerPlayer.teleport(TeleportTransition)`
//! (`ServerPlayer`) plus the shared bookkeeping pieces
//! `PlayerList.respawn` (`PlayerList`) needs.
//!
//! `Server::cross_level_flush` drains `CrossLevelOp::MovePlayer` through
//! [`Server::change_level`] instead of dropping the op, and
//! `gameplay::health::respawn` uses [`Server::detach_player_from_level`] /
//! [`Server::attach_player_to_level`] for deaths that respawn into another
//! dimension. Same-level moves stay on `Server::teleport_player`.

pub mod portal;

use bytes::Bytes;
use mc_data::math::{ChunkPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::Encode;

use beichen_state::level::LevelId;
use beichen_player::conn::ConnExt;
use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use beichen_player::chunk_stream::TrackingView;

/// `ServerPlayer.teleport(TeleportTransition)` — the cross-level path with
/// no relative flags: `y_rot`/`x_rot` are absolute.
pub fn change_level(server: &mut beichen_state::ServerState, eid: i32, to: LevelId, pos: Vec3, y_rot: f32, x_rot: f32) {
    change_level_with(server, eid, to, pos, y_rot, x_rot, 0);
}

/// `ServerPlayer.teleport(TeleportTransition)` with the transition's
/// `relatives()` (`ServerPlayer`). `y_rot`/`x_rot` are the
/// transition's own values, which the `ClientboundPlayerPositionPacket`
/// carries verbatim; the server state takes `calculateAbsolute` in
/// `teleport_player_with`. Same-level destinations fall through to it.
pub fn change_level_with(
    server: &mut beichen_state::ServerState,
    eid: i32,
    to: LevelId,
    pos: Vec3,
    y_rot: f32,
    x_rot: f32,
    relatives: i32,
) {
    let from = server.player_level(eid);
    if from == to {
        server.teleport_player_with(eid, to, pos, y_rot, x_rot, relatives);
        return;
    }
    let (conn, gamemode, previous_gamemode, portal_cooldown, old_pos) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        (p.conn.clone(), p.gamemode, p.previous_gamemode, p.portal_cooldown, p.pos)
    };
    // Clear the chunk sender and bind it to `to` BEFORE emitting `Respawn` so
    // no old-dimension chunk can ever be sent after the client switches world height.
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.chunk_sender.clear_for_dimension_change(to.0);
    }
    // `ClientboundRespawnPacket(this.createCommonSpawnInfo(newLevel), (byte)3)`
    // — flags 3 = keep attribute modifiers + entity data (the client
    // keeps the player model across the dimension switch).
    let (dimension, spec, _seed_hash) = {
        let l = server.level(to);
        (l.dimension.clone(), l.spec, server.client_seed_hash())
    };
    conn.send(wp::Respawn::ID, &wp::Respawn {
        common: wp::CommonPlayerSpawnInfo {
            dimension_type: spec.dimension_type,
            dimension: dimension.clone(),
            game_type: wp::GameType(gamemode),
            previous_game_type: previous_gamemode.map(wp::GameType),
            is_flat: to == LevelId::OVERWORLD && server.core().config.is_flat_world(),
            // `Player.lastDeathLocation` (`Player`) rides every
            // respawn, including a dimension change.
            last_death_location: server
                .players().players
                .get(&eid)
                .and_then(|p| p.last_death_location.clone()),
            portal_cooldown,
            sea_level: spec.sea_level,
        },
        data_to_keep: wp::Respawn::KEEP_ATTRIBUTE_MODIFIERS | wp::Respawn::KEEP_ENTITY_DATA,
    });
    // `ClientboundChangeDifficultyPacket(levelData.getDifficulty(), …)`
    // — difficulty is server-global here (`ServerLevel.getGameRules`
    // reads the server's), so this re-sends the current one.
    conn.send(wp::ChangeDifficulty::ID, &wp::ChangeDifficulty {
        difficulty: wp::Difficulty(server.core().config.difficulty_id()),
        locked: false,
    });
    // `playerList.sendPlayerPermissionLevel(this)`
    server.send_permission_level(eid);
    // `oldLevel.removePlayerImmediately(this, CHANGED_DIMENSION)` → `Player.remove` (`Player`): the cursor and
    // 2x2 grid go back to the inventory, and an open menu closes in the old level (`doCloseContainer` → `removed` →
    // `stopOpen`, before `setServerLevel`). No ContainerClose goes out: the Respawn above resets the client's screen.
    // Viewers get `remove_entities`; the new level re-pairs from scratch.
    crate::inventory::remove_player_menus(server, eid);
    detach_player_from_level(server, eid);
    // `if (lastDimension == OVERWORLD && newLevel == NETHER)
    //      this.enteredNetherPosition = this.position()` — captured at
    // the OLD position, before the move.
    let to_nether = {
        let d = &server.level(to).dimension;
        d.namespace == "minecraft" && d.path == "the_nether"
    };
    {
        server.mob_ai_players_changed();
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        if from == LevelId::OVERWORLD && to_nether {
            p.entered_nether_position = Some(old_pos);
        }
        // `this.setServerLevel(newLevel)`
        p.level = to;
        server.level_mut(from).player_order.shift_remove(&eid);
        server.level_mut(to).player_order.insert(eid);
        // `Entity.changeDimension` → `newLevel.resetEmptyTime()` (`Entity`).
        server.level_mut(to).reset_empty_time();
        // `ServerLevel.onTrackingEnd` / `onTrackingStart` → `updateSleepingPlayerList`
        // on the level it left and the one it entered (ServerLevel).
        crate::sleep::update_sleeping_player_list(server, from);
        // `Entity.removeAfterChangingDimensions` (`Entity`)
        // plus the new level's tracking start.
        crate::waypoints::on_dimension_change(server, eid, from, to);
        crate::sleep::update_sleeping_player_list(server, to);
    }
    // `this.connection.teleport(…)` + `resetPosition()` — same-level
    // path now that `p.level == to`: pos/yaw/pitch, teleport ack,
    // tracker codec base, `check_chunk_crossing`.
    server.teleport_player_with(eid, to, pos, y_rot, x_rot, relatives);
    // `ServerPlayer.triggerDimensionChangeTriggers` (after the move into the new level).
    let (from_dim, to_dim) = (server.level(from).dimension.clone(), server.level(to).dimension.clone());
    crate::advancements::dimension_changed(server, eid, &from_dim, &to_dim);
    // `oldKey == NETHER && newKey == OVERWORLD && enteredNetherPosition != null`
    // → `NETHER_TRAVEL` with the recorded position (`ServerPlayer`).
    let nether = |d: &mc_protocol::Identifier| d.namespace == "minecraft" && d.path == "the_nether";
    let overworld = |d: &mc_protocol::Identifier| d.namespace == "minecraft" && d.path == "overworld";
    if nether(&from_dim) && overworld(&to_dim) {
        let start = server.players().players.get(&eid).and_then(|p| p.entered_nether_position);
        if let Some(start) = start {
            crate::advancements::nether_travelled(server, eid, [start.x, start.y, start.z]);
        }
    }
    // `if (newKey != Level.NETHER) this.enteredNetherPosition = null;`.
    if !nether(&to_dim) {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.entered_nether_position = None;
        }
    }
    // `newLevel.addDuringTeleport(this)` — tracking view restart. Vanilla reads
    // `chunkPosition()` after `connection.teleport` has set the arrival position
    // (`ServerPlayer`), so the view centres on `pos`,
    // not on the position the player left.
    let center = ChunkPos::new((pos.x.floor() as i32) >> 4, (pos.z.floor() as i32) >> 4);
    attach_player_to_level(server, eid, to, center);
    // `this.stopUsingItem()`
    beichen_combat::health::stop_using_item(server, eid);
    // `ClientboundPlayerAbilitiesPacket`
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.update_abilities();
    }
    // `playerList.sendLevelInfo(this, newLevel)`
    send_level_info(server, eid, to, y_rot, x_rot);
    // `playerList.sendAllPlayerInfo(this)` — inventory menu contents,
    // `resetSentInfo` (lastSentHealth/Food/Exp = -1 → our explicit
    // syncs below) and the held-slot packet.
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.sync_inventory();
    }
    let held = server.players().players.get(&eid).map(|p| p.inventory.selected).unwrap_or(0);
    conn.send(wp::SetHeldSlot::ID, &wp::SetHeldSlot { slot: held });
    // `playerList.sendActivePlayerEffects(this)`
    if let Some(p) = server.players().players.get(&eid) {
        if !p.effects.is_empty() {
            let effects: Vec<_> = p
                .effects
                .values()
                .map(|instance| wp::UpdateMobEffect {
                    effect: instance.effect as i32,
                    entity_id: eid,
                    amplifier: instance.amplifier,
                    duration_ticks: instance.duration,
                    ambient: instance.ambient,
                    visible: instance.visible,
                    show_icon: instance.show_icon,
                    blend: false,
                })
                .collect();
            for pkt in effects {
                conn.send(wp::UpdateMobEffect::ID, &pkt);
            }
        }
    }
    // `ServerPlayer.sendPostEffects` on the level change (`ServerPlayer`).
    beichen_combat::post_effects::send(server, eid);
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.sync_health();
        p.sync_xp();
    }
    // `PlayerChangedWorldEvent` (`LogEvents.onDimensionChange`,
    // `LogEvents`) fires once the move applied — the player
    // already reads `player.getWorld()` as the new level
    // (`DimensionLogService.onDimensionChange`).
    if server.listens(beichen_state::hooks::EventKind::DimensionChange) {
        let mut g = server.take_game_slot();
        if let Some(mode) = g.as_mut() {
            mode.on_dimension_change(server.as_host_ops_mut(), eid, from, to);
        }
        let _ = server.swap_game_slot(g);
    }
}

/// `PlayerList.sendLevelInfo(player, level)` (`PlayerList`): border
/// init, clock full sync, default spawn position, the weather trio while the level
/// rains (`START_RAINING` and the live rain and thunder levels, `ClientboundGameEventPacket`
/// 1, 7, 8), and the `LEVEL_CHUNKS_LOAD_START` sentinel (`GameEvent 13`). A client
/// joining mid-storm therefore starts with the storm; a clear level sends no weather.
pub fn send_level_info(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, yaw: f32, pitch: f32) {
    let Some(p) = server.players().players.get(&eid) else { return };
    let conn = p.conn.clone();
    let border = server.level(level).border.initialize_packet();
    let (spawn, dimension) = {
        let l = server.level(level);
        (l.world.level_dat.spawn, l.dimension.clone())
    };
    conn.send(mc_protocol::packets::play_clientbound_ui::InitializeBorder::ID, &border);
    conn.send(wp::SetTime::ID, &wp::SetTime {
        game_time: server.world_age_wire(),
        clocks: server.clock_updates_full(),
    });
    conn.send(wp::SetDefaultSpawnPosition::ID, &wp::SetDefaultSpawnPosition {
        respawn: wp::RespawnData {
            global_pos: wp::GlobalPos { dimension, pos: spawn },
            yaw,
            pitch,
        },
    });
    // `PlayerList.sendLevelInfo` (`PlayerList`): the weather trio
    // (`START_RAINING`, then the live rain and thunder levels) goes out only while
    // the level rains, ahead of `LEVEL_CHUNKS_LOAD_START`. A clear level sends no
    // weather packet at all; a `STOP_RAINING` here is traffic vanilla never sends.
    let (raining, rain_level, thunder_level) = {
        let l = server.level(level);
        (l.world.weather.raining, l.world.rain_level, l.world.thunder_level)
    };
    if raining {
        conn.send(wp::GameEvent::ID, &wp::GameEvent { event: 1, param: 0.0 });
        conn.send(wp::GameEvent::ID, &wp::GameEvent { event: 7, param: rain_level });
        conn.send(wp::GameEvent::ID, &wp::GameEvent { event: 8, param: thunder_level });
    }
    conn.send(wp::GameEvent::ID, &wp::GameEvent { event: 13, param: 0.0 });
}

/// `oldLevel.removePlayerImmediately(player, CHANGED_DIMENSION)` — every
/// tracker that saw the entity gets `remove_entities(eid)` and the
/// pairing set is cleared (the destination level re-pairs on the next
/// `entity_sync_tick`).
pub fn detach_player_from_level(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) else { return };
    if tr.seen_by.is_empty() {
        return;
    }
    let viewers: Vec<i32> = tr.seen_by.iter().copied().collect();
    tr.seen_by.clear();
    let mut body = Vec::with_capacity(8);
    wp::RemoveEntities { entity_ids: vec![eid] }.encode(&mut body);
    let bytes = Bytes::from(body);
    for cid in viewers {
        if let Some(p) = server.players().players.get(&cid) {
            p.conn.send_shared(wp::RemoveEntities::ID, bytes.clone());
        }
    }
}

/// `newLevel.addDuringTeleport(player)` + `ChunkMap` re-track: the
/// client dropped its chunk cache on the `Respawn` packet, so the
/// chunk sender restarts with an empty `seen`/`pending` and the whole
/// new tracking view is requested + queued
/// (`ClientboundSetChunkCacheCenterPacket` first).
pub fn attach_player_to_level(server: &mut beichen_state::ServerState, eid: i32, to: LevelId, center: ChunkPos) {
    let (core, worlds, players, _) = server.state_split_mut();
    // On respawn (same or cross dimension), ClientboundRespawn clears the
    // client's entity list. Drop stale viewer->entity pairings so the tracker
    // re-sends AddEntity for every nearby entity on the next sync tick.
    if let Some(seeing) = players.entity_sync.viewer_seeing.remove(&eid) {
        for sub_eid in seeing {
            if let Some(tr) = players.tracker.tracked.get_mut(&sub_eid)
                && tr.seen_by.remove(&eid)
            {
                players.entity_sync.dec_expected_seen(sub_eid);
            }
        }
    }
    players.tracker.mark_viewer_dirty(eid);
    let Some(p) = players.players.get_mut(&eid) else { return };
    let vd = p.view.view_distance;
    p.view.center = center;
    p.chunk_sender.reset_for_level_change(to.0, center, vd);
    let conn = p.conn.clone();
    conn.send(wp::SetChunkCacheCenter::ID, &wp::SetChunkCacheCenter { x: center.x, z: center.z });
    let view = p.view;
    let mut enters: Vec<ChunkPos> = Vec::new();
    TrackingView::difference(None, view, |c| enters.push(c), |_| {});
    // Nearest-first requests, as on the move path (server.rs): a fresh
    // dimension's view loads and promotes roughly distance-ordered,
    // like vanilla's `ChunkTaskPriorityQueue` spread.
    enters.sort_by_key(|pos| {
        let dx = (pos.x - center.x) as i64;
        let dz = (pos.z - center.z) as i64;
        dx * dx + dz * dz
    });
    let spectators_load = beichen_state::level::spectators_load_chunks(&core.gamerules, &core.knobs);
    let loads = beichen_player::chunk_stream::view_loads_chunks(p.gamemode, spectators_load);
    let level = &mut worlds.levels[to.0 as usize];
    for c in &enters {
        if loads {
            level.world.request_load(*c);
        }
        // Only a ready chunk is marked (`ChunkMap.markChunkPendingToSend`, ChunkMap).
        if level.world.is_sendable(*c) {
            p.chunk_sender.mark_pending(*c);
        }
    }
    let pos = p.pos;
    if let Some(tr) = players.tracker.tracked.get_mut(&eid) {
        tr.level = to;
        tr.codec.set_base(pos);
        tr.teleport_delay = 401;
        tr.needs_sync = true;
    }
}
