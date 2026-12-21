//! Zero-drop live hot-restart orchestration inside `beichen-server`.
//!
//! Splits startup into a world-independent Standby phase ([`StandbyBoot`]) and
//! an exclusive world-attach/adoption phase ([`adopt_hot_players`]), plus the
//! Worker A quiesce/snapshot/flush helpers ([`prepare_for_handoff_quiesce`],
//! [`drain_inbound_into_quiesced`], [`capture_snapshot`], [`flush_worlds_for_handoff`]).

use anyhow::bail;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use beichen_hot_restart::{
    BossBarUuidEntry, Cfb8HalfSnapshot, ChunkSenderSnapshot, ClientInfoSnapshot, ConnHandoffMeta,
    HANDOFF_SCHEMA_V1, HandshakeSnapshot, HandoffSnapshotV1, KeepAliveSnapshot,
    MetaShadowSnapshot, PlayerHandoffSnapshot, PluginHotState, ProfilePropertySnapshot,
    ProfileSnapshot, ServerCoreSnapshot, TickRateSnapshot, Tier2ChunkSnapshot,
    Tier2EntityTreeSnapshot, Tier2LevelOverlay, Tier2RawEntityChunk, Tier2WorldOverlay,
    Tier2WorldTicksState, TrackingViewSnapshot, UiShadowSnapshot, UuidBytes,
};
use beichen_net::{
    AdoptedPlayConn, Cfb8HalfState, ConnHandle, ConnId, Handshake, NetEvent, PrewarmedOnlineAuth,
    Profile, QuiescedPlayConn,
};
use beichen_player::chunk_stream::TrackingView;
use beichen_player::conn::{ConnExt, KeepAliveState};
use beichen_player::entity::TrackedEntity;
use beichen_player::{ClientOptions, MetaShadow, Player};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::item::ProfileProperty;
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;
use mc_protocol::{Encode, VarInt};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use crate::config::{Config, OpsFile};
use crate::domains::DbSlot;
use crate::features::{FeatureSet, Profile as ServerProfile};
use crate::level::LevelId;
use crate::server::Server;

/// World-independent runtime artifacts prepared during Standby Boot while the
/// previous worker continues ticking uninterrupted (0 ms player freeze).
///
/// INVARIANT: Nothing in `StandbyBoot` opens any world directory, region file,
/// `level.dat`, `playerdata/`, or `data/*.dat`.
pub struct StandbyBoot {
    pub config: Config,
    pub profile: ServerProfile,
    pub features: FeatureSet,
    pub knobs: beichen_paper::Knobs,
    pub ops: OpsFile,
    pub plugin_prewarm: Option<beichen_state::hooks::PluginPrewarmHandle>,
    pub db_slot: DbSlot,
    pub prewarmed_online: Option<PrewarmedOnlineAuth>,
    pub tier2: crate::tier2::Tier2Pool,
}

impl StandbyBoot {
    /// Prepare every world-independent subsystem ahead of takeover.
    pub fn prepare(
        mut config: Config,
        db_slot: DbSlot,
        prewarmed_online: Option<PrewarmedOnlineAuth>,
    ) -> anyhow::Result<Self> {
        beichen_state::register_trim_allocator(crate::trim_allocator);
        beichen_state::register_host_ops_caster(
            |s| Server::from_state(s),
            |s| Server::from_state_mut(s),
        );
        beichen_combat::register_upcalls(&crate::combat_host::COMBAT_UPCALLS);
        beichen_gameplay_world::register_upcalls(&crate::world_host::WORLD_UPCALLS);
        beichen_mobs::register_upcalls(&crate::mob_host::MOB_UPCALLS);
        beichen_world::item_components::install_loot_component_decoder();
        mc_loot::set_smelting_lookup(|stack| {
            beichen_menu::cooking::find_cooking(
                beichen_menu::cooking::CookingKind::Smelting,
                stack,
            )
            .map(|r| r.assemble())
        });

        let mut profile = ServerProfile::load(
            &config.profiles_dir,
            &config.profile,
            config.settings_file.as_deref(),
        )?;
        let features = profile.features;
        if config.settings_file.is_none() {
            for (key, value) in &profile.server_props_seed {
                config
                    .apply_server_property(key, value)
                    .map_err(|e| anyhow::anyhow!("server-properties {key}: {e}"))?;
            }
        }
        profile.world.seed = config.world_seed(profile.world.seed);
        let mut knobs = profile.knobs.clone();
        crate::features::fill_knobs_server_from_config(&mut knobs, &config);
        for world_knobs in profile.world_knobs.values_mut() {
            crate::features::fill_knobs_server_from_config(world_knobs, &config);
        }

        let plugin_prewarm = crate::boot_plugins::spawn_prewarm(&config, &features);
        let ops = OpsFile::load(&config.ops_file);

        // World-local pack selection is deferred until exclusive attachment.
        // Initialize Tier 2 intra-tick worker pool during Standby so spawning worker
        // threads never sits inside Worker B's freeze window.
        let tier2 = crate::tier2::Tier2Pool::from_settings(&knobs.beichen.threading);

        // Installation joins this handle and takes ownership of the compiled
        // artifacts. Joining and discarding them here would compile twice.

        Ok(Self {
            config,
            profile,
            features,
            knobs,
            ops,
            plugin_prewarm,
            db_slot,
            prewarmed_online,
            tier2,
        })
    }
}

/// Current wall-clock UNIX timestamp in milliseconds.
pub fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Phase 2A (Worker A, tick thread, while writers are still live):
/// - Show gold action-bar notice to all players,
/// - Close open non-player containers/GUIs safely so cursor/crafting items return,
/// - Flush deferred packet batches into connection writer channels,
/// - Disable plugins cleanly so guest persistent state flushes to storage,
/// - Trigger `NetShared::handoff_quiesce` so listeners pause and Play tasks drain & reunite.
pub fn prepare_for_handoff_quiesce(server: &mut Server) {
    let notice = up::SystemChat {
        content: Text::literal("Restarting... back in a moment").named("gold"),
        overlay: true,
    };
    let eids: Vec<i32> = server.0.players.players.keys().copied().collect();
    for &eid in &eids {
        crate::gameplay::inventory::close_open_menu_for_replace(&mut server.0, eid);
        if let Some(p) = server.0.players.players.get(&eid) {
            p.conn.send(up::SystemChat::ID, &notice);
        }
    }
    beichen_net::flush_deferred();

    // Phase 4: invoke optional `beichenmc:hot-restart@0.1.0` `on-hot-save()` hooks
    // while plugins and live players are still active, before `on-disable`.
    server.0.services.game.adopt_parked();
    if let Some(mut game) = server.0.services.game.take().into_inner() {
        let saved = match beichen_fault::recoverable(|| game.on_hot_save(server)) {
            Ok(states) => states,
            Err(msg) => {
                tracing::error!("on_hot_save panicked; continuing without saved plugin state: {msg}");
                Vec::new()
            }
        };
        server.0.services.game.set(game);
        #[cfg(feature = "wasm-plugins")]
        let saved = beichen_plugin_bridge::sanitize_plugin_hot_states(saved);
        server.0.services.pending_plugin_hot_states = saved;
    }

    // Disable plugins/modes cleanly with players still online (no quit events fired).
    crate::tick::run_stop_hooks(server);
    server.set_listen_mask(crate::gameplay::EventMask::EMPTY);
    server.set_native_listen_mask(crate::gameplay::EventMask::EMPTY);
    beichen_net::flush_deferred();

    for level in &mut server.0.worlds.levels {
        level.world.persist_block_entities();
    }
    // Signal accept loops & Play connection tasks to quiesce without sending TCP FIN.
    server.0.services.net.handoff_quiesce.cancel();
}

/// Phase 2B (Worker A, after Tokio readers have stopped):
/// Drain any residual `NetEvent::Packet` from `parked_events` (events buffered
/// during `wait_until_next_tick`) and `inbound_rx` right before readers paused,
/// and prepend `[VarInt(id) || body]` onto that connection's `pending_frames`
/// so Worker B processes every packet in exact FIFO order.
pub fn drain_inbound_into_quiesced(server: &mut Server, quiesced: &mut [QuiescedPlayConn]) {
    let mut by_conn: FxHashMap<ConnId, Vec<Vec<u8>>> = FxHashMap::default();
    let mut push_event = |ev: NetEvent| {
        if let NetEvent::Packet { conn, id, body, .. } = ev {
            let mut raw = Vec::with_capacity(5 + body.len());
            VarInt(id).encode(&mut raw);
            raw.extend_from_slice(&body);
            by_conn.entry(conn).or_default().push(raw);
        }
    };
    while let Some(ev) = server.0.services.parked_events.pop_front() {
        push_event(ev);
    }
    while let Ok(ev) = server.0.services.inbound_rx.try_recv() {
        push_event(ev);
    }
    for q in quiesced.iter_mut() {
        if let Some(mut earlier) = by_conn.remove(&q.id) {
            earlier.append(&mut q.pending_frames);
            q.pending_frames = earlier;
        }
    }
    // Finish any in-flight entity chunk reads before snapshotting live EntityStore.
    server.drain_entity_loads(Duration::from_millis(250));
}

/// Build the complete Tier 1 [`HandoffSnapshotV1`] from Worker A's quiesced `Server`
/// and reunited [`QuiescedPlayConn`] list.
pub fn capture_snapshot(
    server: &Server,
    quiesced: &[QuiescedPlayConn],
    generation: u64,
    freeze_start_unix_ms: u64,
) -> HandoffSnapshotV1 {
    let now_ms = server.millis();
    let conn_map: FxHashMap<ConnId, &QuiescedPlayConn> =
        quiesced.iter().map(|q| (q.id, q)).collect();

    // Collect displayed objective names (slots 0..19, deduped), team names, and bossbar UUIDs.
    let mut objective_names = Vec::new();
    for slot in 0..19 {
        if let Some(name) = server.0.players.scoreboard.display_slot(slot)
            && !objective_names.iter().any(|n: &String| n == name)
        {
            objective_names.push(name.to_owned());
        }
    }
    let team_names = server.0.players.scoreboard.team_names();
    let mut custom_bossbar_uuids = Vec::with_capacity(server.0.players.custom_bossbars.bars.len());
    let mut all_bossbar_uuids: Vec<UuidBytes> = Vec::new();
    for b in &server.0.players.custom_bossbars.bars {
        custom_bossbar_uuids.push(BossBarUuidEntry {
            id: b.id.to_string(),
            uuid: b.bar.id.into(),
        });
        all_bossbar_uuids.push(b.bar.id.into());
    }
    for bar in server.0.players.wither_bars.values() {
        all_bossbar_uuids.push(bar.id.into());
    }

    let mut players = Vec::with_capacity(quiesced.len());
    for (&eid, p) in &server.0.players.players {
        let Some(q) = conn_map.get(&p.conn_id).copied() else {
            // No quiesced Java connection (Bedrock, timed-out, or otherwise
            // omitted): not carried live, so its `.dat` must be persisted
            // by `flush_worlds_in_place` under BOTH tiers.
            if !p.is_bot {
                tracing::warn!(
                    eid,
                    player = %p.identity.name,
                    "player omitted from handoff snapshot (no quiesced conn); \
                     relying on flush-time playerdata save"
                );
            }
            continue;
        };

        // Partition currently tracked entities visible to this player into
        // other online players (pre-seeded on Worker B) vs non-player entities
        // (reconciled via one RemoveEntities batch in Tier 1).
        let mut tracked_non_player_eids = Vec::new();
        let mut seen_player_eids = Vec::new();
        for te in server.0.players.tracker.tracked.values() {
            if te.eid != eid && te.seen_by.contains(&eid) {
                if te.is_player {
                    seen_player_eids.push(te.eid);
                } else {
                    tracked_non_player_eids.push(te.eid);
                }
            }
        }

        let age = |sent| now_ms.saturating_sub(sent).max(0);

        players.push(PlayerHandoffSnapshot {
            conn: ConnHandoffMeta {
                conn_id: q.id,
                addr: q.addr,
                compression_threshold: q.compression_threshold,
                enc_cipher: q.enc_cipher.map(|c| Cfb8HalfSnapshot {
                    key: c.key,
                    iv: c.iv,
                }),
                dec_cipher: q.dec_cipher.map(|c| Cfb8HalfSnapshot {
                    key: c.key,
                    iv: c.iv,
                }),
                unread_decrypted: q.unread_decrypted.clone(),
                pending_frames: q.pending_frames.clone(),
                recv_play: q.recv_play,
                sent_wire_bytes: q.sent_wire_bytes,
            },
            eid,
            level_id: p.level.0,
            profile: ProfileSnapshot {
                uuid: p.identity.uuid.into(),
                name: p.identity.name.clone(),
                properties: p
                    .identity
                    .properties
                    .iter()
                    .map(|prop| ProfilePropertySnapshot {
                        name: prop.name.clone(),
                        value: prop.value.clone(),
                        signature: prop.signature.clone(),
                    })
                    .collect(),
                address: p.identity.address,
            },
            client_info: ClientInfoSnapshot {
                locale: p.locale.clone(),
                view_distance: p.client_options.view_distance,
                chat_visibility: p.client_options.chat_visibility,
                chat_colors: p.client_options.chat_colors,
                skin_parts: p.model_customisation,
                main_hand: p.main_hand,
                text_filtering: p.client_options.text_filtering,
                allows_listing: p.client_options.allows_listing,
                particle_status: p.client_options.particle_status,
            },
            brand: p.brand.clone(),
            handshake: HandshakeSnapshot {
                host: p.handshake.host.clone(),
                port: p.handshake.port,
                protocol_version: p.handshake.protocol_version,
            },
            plugin_channels: p.plugin_channels.iter().cloned().collect(),
            op_level: p.op_level,
            pos: [p.pos.x, p.pos.y, p.pos.z],
            y_rot: p.y_rot,
            x_rot: p.x_rot,
            on_ground: p.on_ground,
            delta: [p.delta.x, p.delta.y, p.delta.z],
            expected_dist: [p.expected_dist.x, p.expected_dist.y, p.expected_dist.z],
            first_good: [p.first_good.x, p.first_good.y, p.first_good.z],
            last_good: [p.last_good.x, p.last_good.y, p.last_good.z],
            gamemode: p.gamemode,
            previous_gamemode: p.previous_gamemode,
            is_flying: p.is_flying,
            may_fly: p.may_fly,
            fly_speed: p.fly_speed,
            awaiting_teleport: p.awaiting_teleport,
            awaiting_pos: p.awaiting_pos.map(|v| [v.x, v.y, v.z]),
            awaiting_teleport_time: p.awaiting_teleport_time,
            client_loaded: p.client_loaded,
            waiting_for_respawn: p.waiting_for_respawn,
            dead: p.dead,
            next_chat_index: p.next_chat_index,
            container_counter: p.container_counter,
            tick_count: p.tick_count,
            block_changed_ack_pending: p.block_changed_ack_pending,
            game_ticks: p.game_ticks,
            destroying: p.destroying.map(|b| [b.x, b.y, b.z]),
            destroy_start_tick: p.destroy_start_tick,
            delayed_destroy: p
                .delayed_destroy
                .map(|(b, tick)| ([b.x, b.y, b.z], tick)),
            last_sent_destroy_state: p.last_sent_destroy_state,
            destroy_direction: p.destroy_direction,
            shared_flag_bits: p.shared_flag_bits,
            pose: p.pose,
            forced_pose: p.forced_pose,
            living_flags: p.living_flags,
            last_sent_health: p.last_sent_health,
            last_sent_food: p.last_sent_food,
            last_sent_sat_zero: p.last_sent_sat_zero,
            meta_shadow: MetaShadowSnapshot {
                flags: p.meta_shadow.flags,
                living_flags: p.meta_shadow.living_flags,
                pose: p.meta_shadow.pose,
                health: p.meta_shadow.health,
                absorption: p.meta_shadow.absorption,
                air: p.meta_shadow.air,
                sent: p.meta_shadow.sent,
            },
            effect_particles_shadow: p.effect_particles_shadow.clone(),
            chunk_sender: ChunkSenderSnapshot {
                view: p.chunk_sender.view.map(|v| TrackingViewSnapshot {
                    center_x: v.center.x,
                    center_z: v.center.z,
                    view_distance: v.view_distance,
                }),
                seen: p.chunk_sender.seen.iter().map(|c| (c.x, c.z)).collect(),
                pending: p.chunk_sender.pending_positions(),
                desired_chunks_per_tick: p.chunk_sender.desired_chunks_per_tick(),
                batch_quota: p.chunk_sender.batch_quota(),
                unacknowledged_batches: p.chunk_sender.unacknowledged_batches(),
                max_unacknowledged_batches: p.chunk_sender.max_unacknowledged_batches(),
                view_loads: p.view_loads,
            },
            keepalive: KeepAliveSnapshot {
                challenges: p.keepalive.pending_challenges().map(|entry| {
                    entry.map(|(id, sent)| (id, age(sent)))
                }),
                last_sent_age_ms: (p.keepalive.last_sent_ms != 0).then(|| age(p.keepalive.last_sent_ms)),
                latency: p.keepalive.latency,
                idle_ticks: p.keepalive.idle_ticks,
            },
            item_cooldowns: p
                .item_cooldowns
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect(),
            attack_strength_ticks: p.attack_strength_ticks,
            hidden_entities: p.hidden_entities.iter().copied().collect(),
            hidden_tab_entries: p.hidden_tab_entries.iter().copied().collect(),
            hidden_by_default: p.hidden_by_default,
            hidden_command_paths: p.hidden_command_paths.clone(),
            tracked_non_player_eids,
            seen_player_eids,
            ac_ping_seq: p.ac_ping_seq,
            ac_pending_pings: p.ac_pending_pings.iter().copied().collect(),
            vehicle_eid: p.vehicle,
            playerdata_nbt: server.encode_player_data_for_handoff(eid),
        });
    }

    let tier2_world_overlay = capture_tier2_world_overlay(server);

    HandoffSnapshotV1 {
        schema_version: HANDOFF_SCHEMA_V1,
        protocol_version: mc_data::PROTOCOL_VERSION,
        generation,
        freeze_start_unix_ms,
        core: ServerCoreSnapshot {
            tick_count: server.0.core.tick_count,
            next_eid: server.0.core.next_eid,
            next_conn_id: server.0.services.net.next_conn_id(),
            rng_seed: server.0.core.rng_seed,
            rng_base: server.0.core.rng_base,
            rng_counter: server.0.core.rng_counter.get(),
            sound_seed_counter: server.0.core.sound_seed_counter.get(),
            weather_rain: server.0.core.weather_rain,
            weather_thunder: server.0.core.weather_thunder,
            tickrate: TickRateSnapshot {
                tick_rate: server.0.core.tickrate.tickrate,
                frozen: server.0.core.tickrate.is_frozen,
                sprint_ticks_remaining: server.0.core.tickrate.remaining_sprint_ticks,
            },
        },
        players,
        custom_bossbar_uuids,
        ui_shadow: UiShadowSnapshot {
            objective_names,
            team_names,
            bossbar_uuids: all_bossbar_uuids,
        },
        hidden_by_default: server
            .0
            .players
            .hidden_by_default
            .iter()
            .copied()
            .map(Into::into)
            .collect(),
        tier2_world_overlay,
        plugin_states: server
            .0
            .services
            .pending_plugin_hot_states
            .iter()
            .map(|(plugin_id, state)| PluginHotState {
                plugin_id: plugin_id.clone(),
                state: state.clone(),
            })
            .collect(),
    }
}

/// Collect exact original EIDs of a live non-player entity tree in the exact
/// recursive preorder used by `entity_tree_to_nbt` / `riders_from_nbt`.
fn collect_tree_eids_preorder(
    e: &beichen_player::entity::store::NonPlayerEntity,
    store: &beichen_player::entity::store::EntityStore,
    out: &mut Vec<i32>,
) {
    out.push(e.eid);
    let mut written = Vec::new();
    for entry in &e.passenger_save_order {
        if let beichen_player::entity::store::PassengerSave::Live(id) = entry
            && e.passengers.contains(id)
            && let Some(child) = store.get(*id)
        {
            collect_tree_eids_preorder(child, store, out);
            written.push(*id);
        }
    }
    for &id in &e.passengers {
        if !written.contains(&id)
            && let Some(child) = store.get(id)
        {
            collect_tree_eids_preorder(child, store, out);
        }
    }
}

/// Capture all resident loaded chunks (with baked scheduled ticks), live non-player
/// entity trees (preserving exact EIDs and `EntityTracker.seen_by` viewer sets),
/// unmodelled raw entities, and `WorldTicks` scalar clocks for Tier 2 `memfd` handoff.
fn capture_tier2_world_overlay(server: &Server) -> Option<Tier2WorldOverlay> {
    let online_players: FxHashSet<i32> = server.0.players.players.keys().copied().collect();
    let mut levels = Vec::with_capacity(server.0.worlds.levels.len());

    for level in &server.0.worlds.levels {
        let (game_time, rand_value, sub_tick, game_seed, game_index) =
            level.world_ticks.snapshot_scalars();
        let ticks = Tier2WorldTicksState {
            game_time,
            rand_value,
            sub_tick,
            game_seed,
            game_index,
        };

        // Collect chunk positions that must stay resident immediately on Tick 1:
        // player-viewed chunks, 3x3 around every online player, and entity-bearing chunks.
        let mut hot_chunks: FxHashSet<ChunkPos> = FxHashSet::default();
        for p in server.0.players.players.values() {
            if p.level == level.id {
                hot_chunks.extend(p.chunk_sender.seen.iter());
                let pcx = (p.pos.x.floor() as i32) >> 4;
                let pcz = (p.pos.z.floor() as i32) >> 4;
                for dx in -1..=1 {
                    for dz in -1..=1 {
                        hot_chunks.insert(ChunkPos::new(pcx + dx, pcz + dz));
                    }
                }
            }
        }
        for e in level.entities.iter() {
            if !e.removed {
                let feet = e.feet_pos();
                hot_chunks.insert(ChunkPos::new(
                    feet.x.floor() as i32 >> 4,
                    feet.z.floor() as i32 >> 4,
                ));
            }
        }
        hot_chunks.extend(level.persistence.raw.keys().copied());

        // 1. Collect dirty, scheduled-tick, player-viewed, or entity-bearing resident
        //    chunks and stream-encode their Anvil NBT in parallel (zero Chunk::clone,
        //    zero intermediate Compound DOM tree).
        struct ChunkWork<'a> {
            pos: ChunkPos,
            chunk: &'a mc_world::Chunk,
            saved_blocks: Vec<mc_world::chunk::SavedTick>,
            saved_fluids: Vec<mc_world::chunk::SavedTick>,
            dirty: bool,
            in_halo: bool,
            unviewed_ticks: u32,
            entities_loaded: bool,
            entity_empty: bool,
        }
        let mut work: Vec<ChunkWork<'_>> = Vec::with_capacity(hot_chunks.len().min(level.world.chunks.len()));
        for (&pos, lc) in level.world.chunks.iter() {
            if lc.chunk.replaceable {
                continue;
            }
            let dirty = lc.chunk.is_dirty();
            let mut saved_blocks = lc.chunk.block_ticks.clone();
            let mut saved_fluids = lc.chunk.fluid_ticks.clone();
            level
                .world_ticks
                .append_saved_ticks_into(pos, &mut saved_blocks, &mut saved_fluids);
            let has_ticks = !saved_blocks.is_empty() || !saved_fluids.is_empty();
            if !dirty && !has_ticks && !hot_chunks.contains(&pos) {
                continue;
            }
            work.push(ChunkWork {
                pos,
                chunk: &lc.chunk,
                saved_blocks,
                saved_fluids,
                dirty,
                in_halo: lc.in_halo,
                unviewed_ticks: lc.unviewed_ticks,
                entities_loaded: level.world.entities_loaded(pos),
                entity_empty: level.world.entity_empty.contains(&pos),
            });
        }

        let encode_one = |w: ChunkWork<'_>| -> Option<Tier2ChunkSnapshot> {
            let mut nbt_bytes = Vec::with_capacity(8192);
            mc_world::write_chunk_nbt_bytes_with_ticks(
                w.chunk,
                &w.saved_blocks,
                &w.saved_fluids,
                &mut nbt_bytes,
            )
            .ok()?;
            Some(Tier2ChunkSnapshot {
                cx: w.pos.x,
                cz: w.pos.z,
                nbt_bytes,
                dirty: w.dirty,
                in_halo: w.in_halo,
                unviewed_ticks: w.unviewed_ticks,
                entities_loaded: w.entities_loaded,
                entity_empty: w.entity_empty,
            })
        };
        let chunks: Option<Vec<_>> = if work.len() > 4 {
            work.into_par_iter().map(encode_one).collect()
        } else {
            work.into_iter().map(encode_one).collect()
        };
        let Some(chunks) = chunks else {
            tracing::error!("live chunk encode failed; falling back to a full disk flush");
            return None;
        };

        // 2. Collect every live root non-player entity tree with its exact original EIDs
        //    and per-entity online-player viewer sets.
        let mut entity_trees = Vec::new();
        for e in level.entities.iter() {
            if e.removed {
                continue;
            }
            if e.vehicle.is_some_and(|v| level.entities.get(v).is_some()) {
                continue;
            }
            let mut eids_preorder = Vec::new();
            collect_tree_eids_preorder(e, &level.entities, &mut eids_preorder);
            let tag = beichen_player::entity::nbt::entity_tree_to_nbt(e, &|id| {
                level.entities.get(id)
            });
            let mut nbt_bytes = Vec::new();
            if mc_nbt::write_named("", &tag, &mut nbt_bytes).is_err() {
                // Never emit a partial Tier 2 overlay: fall back to the
                // Tier 1 full disk flush, which persists this entity.
                tracing::error!("live entity tree encode failed; falling back to a full disk flush");
                return None;
            }
            let mut tracked_viewers = Vec::new();
            for &eid in &eids_preorder {
                if let Some(te) = server.0.players.tracker.tracked.get(&eid) {
                    let viewers: Vec<i32> = te
                        .seen_by
                        .iter()
                        .copied()
                        .filter(|v| online_players.contains(v))
                        .collect();
                    if !viewers.is_empty() {
                        tracked_viewers.push((eid, viewers));
                    }
                }
            }
            let feet = e.feet_pos();
            let cp = ChunkPos::new(feet.x.floor() as i32 >> 4, feet.z.floor() as i32 >> 4);
            entity_trees.push(Tier2EntityTreeSnapshot {
                chunk_x: cp.x,
                chunk_z: cp.z,
                eids_preorder,
                nbt_bytes,
                tracked_viewers,
            });
        }

        // 3. Preserve unmodelled raw entity compounds per chunk verbatim.
        let mut raw_entity_chunks = Vec::with_capacity(level.persistence.raw.len());
        for (&pos, compounds) in &level.persistence.raw {
            if compounds.is_empty() {
                continue;
            }
            let mut compounds_nbt = Vec::with_capacity(compounds.len());
            for comp in compounds {
                let mut buf = Vec::new();
                if mc_nbt::write_named("", comp, &mut buf).is_err() {
                    tracing::error!("raw entity encode failed; falling back to a full disk flush");
                    return None;
                }
                compounds_nbt.push(buf);
            }
            if !compounds_nbt.is_empty() {
                raw_entity_chunks.push(Tier2RawEntityChunk {
                    cx: pos.x,
                    cz: pos.z,
                    compounds_nbt,
                });
            }
        }

        levels.push(Tier2LevelOverlay {
            level_id: level.id.0,
            dimension: level.dimension_name.clone(),
            ticks,
            chunks,
            entity_trees,
            raw_entity_chunks,
        });
    }

    Some(Tier2WorldOverlay { levels })
}

/// Phase 2C (Worker A): release exclusive disk ownership before Worker B opens
/// the world directory, WITHOUT disconnecting any live player.
///
/// - Under **Tier 2** (`tier2_active == true`): live chunks and live entities
///   travel in `memfd`, eliminating synchronous `.mca`/entity-file writes from
///   the freeze window (queued `ChunkIo` jobs drain via `shutdown()`), and only
///   lightweight world `.dat` metadata/POI flush here. Player data, however, is
///   FULLY saved for every player in the live map: snapshot players carry live
///   `playerdata_nbt` in `memfd`, but Bedrock players, timed-out Java players,
///   and any other player omitted from the snapshot (no quiesced conn in
///   `capture_snapshot`) exist *only* in this map — a stats/advancements-only
///   flush would silently lose their `.dat` changes since the last autosave.
/// - Under **Tier 1** (`tier2_active == false`): full synchronous `save_all()`.
pub fn flush_worlds_in_place(server: &mut Server, tier2_active: bool) {
    if tier2_active {
        server.save_all_players();
        server.save_world_metadata_only();
    } else {
        for level in &mut server.0.worlds.levels {
            level.queue_live_entity_reads_for_save();
        }
        server.save_all();
    }
    for l in server.0.worlds.levels.drain(..) {
        l.world.io.shutdown();
    }
    beichen_world::fswriter::drain();
}

/// Consuming wrapper around [`flush_worlds_in_place`] used by `beichenmc` worker exit.
pub fn flush_worlds_for_handoff(mut server: Server, tier2_active: bool) {
    flush_worlds_in_place(&mut server, tier2_active);
}

/// Convert received `(conn_id -> std::net::TcpStream)` + [`HandoffSnapshotV1`] into
/// [`AdoptedPlayConn`] records for `NetShared::prepare_adopted_conns`.
pub fn build_adopted_conns(
    snapshot: &HandoffSnapshotV1,
    mut streams: HashMap<u64, std::net::TcpStream>,
) -> Vec<AdoptedPlayConn> {
    let mut out = Vec::with_capacity(snapshot.players.len());
    for ps in &snapshot.players {
        let Some(stream) = streams.remove(&ps.conn.conn_id) else {
            tracing::warn!(
                conn_id = ps.conn.conn_id,
                player = %ps.profile.name,
                "missing TCP stream FD for player in handoff bundle; skipping"
            );
            continue;
        };
        out.push(AdoptedPlayConn {
            id: ps.conn.conn_id,
            addr: ps.conn.addr,
            uuid: ps.profile.uuid.into(),
            name: ps.profile.name.clone(),
            stream,
            compression_threshold: ps.conn.compression_threshold,
            enc_cipher: ps.conn.enc_cipher.map(|c| Cfb8HalfState {
                key: c.key,
                iv: c.iv,
            }),
            dec_cipher: ps.conn.dec_cipher.map(|c| Cfb8HalfState {
                key: c.key,
                iv: c.iv,
            }),
            unread_decrypted: ps.conn.unread_decrypted.clone(),
            pending_frames: ps.conn.pending_frames.clone(),
            recv_play: ps.conn.recv_play,
            sent_wire_bytes: ps.conn.sent_wire_bytes,
        });
    }
    out
}

/// Phase 3 (Worker B, after exclusive `World::open_at` and plugin `on-enable`):
/// Restore `ServerCore`, `CustomBossEvents` UUIDs, and all adopted live Play players
/// directly without sending `Login`, `Respawn`, or `GameEvent 13`.
///
/// # Errors
/// A corrupt Tier 2 overlay (terrain, raw entities, or entity trees that
/// fail decode/validation) is rejected *before any mutation* of `server`:
/// the caller must treat this as a failed takeover (reject + exit) rather
/// than acknowledging a partial adoption to Worker A / the supervisor.
pub fn adopt_hot_players(
    server: &mut Server,
    snapshot: &HandoffSnapshotV1,
    handles: FxHashMap<ConnId, Arc<ConnHandle>>,
    elapsed_ms: u64,
) -> anyhow::Result<()> {
    // 0. Validate + pre-decode the ENTIRE Tier 2 overlay read-only, before
    //    restoring core clocks, inserting players, or touching any level:
    //    a corrupt overlay fails closed here with zero mutation.
    let prepared_tier2 = snapshot
        .tier2_world_overlay
        .as_ref()
        .map(|overlay| prepare_tier2_world_overlay(server, overlay, &snapshot.players))
        .transpose()?;

    // 1. Restore ServerCore clocks, IDs, RNG streams, weather, and tickrate.
    server.0.core.tick_count = snapshot.core.tick_count;
    server.0.core.next_eid = server.0.core.next_eid.max(snapshot.core.next_eid);
    server.0.core.rng_seed = snapshot.core.rng_seed;
    server.0.core.rng_base = snapshot.core.rng_base;
    server.0.core.rng_counter.set(snapshot.core.rng_counter);
    server
        .0
        .core
        .sound_seed_counter
        .set(snapshot.core.sound_seed_counter);
    server.0.core.weather_rain = snapshot.core.weather_rain;
    server.0.core.weather_thunder = snapshot.core.weather_thunder;
    server
        .0
        .core
        .tickrate
        .set_tick_rate(snapshot.core.tickrate.tick_rate);
    server.0.core.tickrate.is_frozen = snapshot.core.tickrate.frozen;
    server.0.core.tickrate.run_game_elements = !snapshot.core.tickrate.frozen;
    server.0.core.tickrate.remaining_sprint_ticks = snapshot.core.tickrate.sprint_ticks_remaining;

    server.0.players.hidden_by_default = snapshot
        .hidden_by_default
        .iter()
        .copied()
        .map(Into::into)
        .collect();

    // 2. Preserve CustomBossEvents UUIDs so reloaded bossbars match client HUDs.
    let saved_bar_uuids: HashMap<&str, Uuid> = snapshot
        .custom_bossbar_uuids
        .iter()
        .map(|e| (e.id.as_str(), Uuid::from(e.uuid)))
        .collect();
    for bar in &mut server.0.players.custom_bossbars.bars {
        let key = bar.id.to_string();
        if let Some(&uuid) = saved_bar_uuids.get(key.as_str()) {
            bar.bar.id = uuid;
        }
    }

    let now_ms = server.millis();
    let world_dir = server.overworld().world.dir.clone();
    let player_type_id =
        mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:player").unwrap_or(88);

    // 3. Reconstruct every adopted Player and register into all Server indices quietly.
    let mut chunks_to_warm: FxHashMap<u8, FxHashSet<ChunkPos>> = FxHashMap::default();
    let mut adopted_eids: Vec<i32> = Vec::with_capacity(snapshot.players.len());

    for ps in &snapshot.players {
        let Some(conn) = handles.get(&ps.conn.conn_id).cloned() else {
            continue;
        };
        let eid = ps.eid;
        let uuid: Uuid = ps.profile.uuid.into();
        let level_idx = (ps.level_id as usize).min(server.0.worlds.levels.len().saturating_sub(1));
        let level_id = LevelId(level_idx as u8);

        let pd = ps
            .playerdata_nbt
            .as_deref()
            .and_then(|bytes| mc_nbt::read_named(bytes).ok())
            .map(|(_, root)| {
                beichen_world::playerdata::decode_player_data_root(&world_dir, &uuid, root)
            })
            .unwrap_or_else(|| {
                beichen_world::playerdata::load_player_data(&world_dir, &uuid)
                    .unwrap_or_else(|_| beichen_world::playerdata::PlayerData::empty())
            });
        let saved = beichen_player::save::read(&pd.root);
        let stats = beichen_world::stats::ServerStatsCounter::read(&world_dir, &uuid);

        let pos = Vec3::new(ps.pos[0], ps.pos[1], ps.pos[2]);
        let view = ps
            .chunk_sender
            .view
            .map(|v| TrackingView {
                center: ChunkPos::new(v.center_x, v.center_z),
                view_distance: v.view_distance,
            })
            .unwrap_or(TrackingView {
                center: ChunkPos::new((pos.x.floor() as i32) >> 4, (pos.z.floor() as i32) >> 4),
                view_distance: server.0.core.config.view_distance.max(2),
            });

        let mut chunk_sender = beichen_player::ChunkSender::default();
        let seen_chunks: Vec<ChunkPos> = ps
            .chunk_sender
            .seen
            .iter()
            .map(|&(cx, cz)| ChunkPos::new(cx, cz))
            .collect();
        let pending_chunks: Vec<ChunkPos> = ps
            .chunk_sender
            .pending
            .iter()
            .map(|&(cx, cz)| ChunkPos::new(cx, cz))
            .collect();
        {
            let entry = chunks_to_warm.entry(level_id.0).or_default();
            for &cp in &seen_chunks {
                entry.insert(cp);
            }
            entry.insert(ChunkPos::new(
                (pos.x.floor() as i32) >> 4,
                (pos.z.floor() as i32) >> 4,
            ));
        }
        chunk_sender.restore_handoff_state(
            level_id.0,
            Some(view),
            seen_chunks,
            pending_chunks,
            ps.chunk_sender.desired_chunks_per_tick,
            ps.chunk_sender.batch_quota,
            ps.chunk_sender.unacknowledged_batches,
            ps.chunk_sender.max_unacknowledged_batches,
        );

        let identity = Profile {
            uuid,
            name: ps.profile.name.clone(),
            properties: ps
                .profile
                .properties
                .iter()
                .map(|prop| ProfileProperty {
                    name: prop.name.clone(),
                    value: prop.value.clone(),
                    signature: prop.signature.clone(),
                })
                .collect(),
            address: ps.profile.address,
        };
        let mut random = mc_random::GameRng::stream(
            server.0.core.rng_base,
            0x504C_4159_u64 ^ (eid as u64),
        );
        let enchantment_seed = random.next_int(i32::MAX);

        let mut keepalive = KeepAliveState::default();
        for (id, age) in ps.keepalive.challenges.into_iter().flatten() {
            keepalive.record_sent(id, now_ms.saturating_sub(age));
        }
        keepalive.last_sent_ms = ps.keepalive.last_sent_age_ms.map_or(0, |age| now_ms.saturating_sub(age));
        keepalive.latency = ps.keepalive.latency;
        keepalive.idle_ticks = ps.keepalive.idle_ticks;

        let mut player = Player {
            conn,
            identity,
            is_bot: false,
            bot_input: Default::default(),
            bot_jump_cooldown: 0,
            conn_id: ps.conn.conn_id,
            eid,
            random,
            level: level_id,
            last_death_location: None,
            pos,
            y_rot: ps.y_rot,
            x_rot: ps.x_rot,
            on_ground: ps.on_ground,
            horizontal_collision: false,
            delta: Vec3::new(ps.delta[0], ps.delta[1], ps.delta[2]),
            expected_dist: Vec3::new(
                ps.expected_dist[0],
                ps.expected_dist[1],
                ps.expected_dist[2],
            ),
            is_flying: ps.is_flying,
            may_fly: ps.may_fly,
            fly_speed: ps.fly_speed,
            awaiting_teleport: ps.awaiting_teleport,
            awaiting_pos: ps.awaiting_pos.map(|v| Vec3::new(v[0], v[1], v[2])),
            awaiting_teleport_time: ps.awaiting_teleport_time,
            first_good: Vec3::new(ps.first_good[0], ps.first_good[1], ps.first_good[2]),
            last_good: Vec3::new(ps.last_good[0], ps.last_good[1], ps.last_good[2]),
            client_loaded: ps.client_loaded,
            waiting_for_respawn: ps.waiting_for_respawn,
            respawn_chunk_wait: None,
            client_load_timeout: 0,
            burp_delay_ticks: 0,
            burp_pitch: 1.0,
            next_chat_index: ps.next_chat_index,
            received_move_packet_count: 0,
            received_position_this_tick: false,
            known_move_packet_count: 0,
            step_contact_dy: 0.0,
            gamemode: ps.gamemode,
            previous_gamemode: ps.previous_gamemode,
            requested_view_distance: i32::from(ps.client_info.view_distance),
            view,
            chunk_sender,
            view_loads: ps.chunk_sender.view_loads,
            keepalive,
            last_action: Instant::now(),
            inventory: crate::pd_slots::pd_to_inventory(&pd.inventory),
            ender_items: {
                let mut arr: [mc_protocol::item::Slot; 27] =
                    std::array::from_fn(|_| mc_protocol::item::Slot(None));
                for (i, s) in pd.ender_items.iter().cloned().enumerate().take(27) {
                    arr[i] = s;
                }
                arr
            },
            post_effects: Vec::new(),
            post_effects_dirty: false,
            shared_flag_bits: ps.shared_flag_bits,
            pose: ps.pose,
            forced_pose: ps.forced_pose,
            health: 20.0,
            food: 20,
            saturation: 5.0,
            last_sent_health: ps.last_sent_health,
            last_sent_food: ps.last_sent_food,
            last_sent_sat_zero: ps.last_sent_sat_zero,
            xp_progress: 0.0,
            xp_level: 0,
            xp_total: 0,
            score: 0,
            last_teleport_relatives: 0,
            hurt_marked: false,
            velocity_sync: false,
            fall_distance: 0.0,
            step: Default::default(),
            experience_consumed: false,
            input_shift: false,
            first_tick: false,
            locator_icon: Default::default(),
            waypoint_remake: false,
            last_use_on: None,
            input_sprint: false,
            input_forward: false,
            input_backward: false,
            input_left: false,
            input_right: false,
            input_jump: false,
            declared_input: None,
            ac_pending_move: None,
            ac_move_colliders: Vec::new(),
            ac_seen_client_tick_end: false,
            last_vehicle: None,
            vehicle_first_good: Vec3::default(),
            vehicle_last_good: Vec3::default(),
            vehicle_position_last_reset_at: 0,
            active_location: Vec::new(),
            attr_inputs: None,
            last_block_pos: Some(BlockPos::new(
                pos.x.floor() as i32,
                pos.y.floor() as i32,
                pos.z.floor() as i32,
            )),
            client_is_floating: false,
            above_ground_tick_count: 0,
            client_vehicle_is_floating: false,
            above_ground_vehicle_tick_count: 0,
            vehicle: None,
            passengers: Vec::new(),
            boarding_cooldown: 0,
            chat_spam_count: 0,
            command_spam_count: 0,
            drop_throttle: beichen_player::conn::TickThrottler::new(20, 1480),
            locale: ps.client_info.locale.clone(),
            model_customisation: ps.client_info.skin_parts,
            main_hand: ps.client_info.main_hand,
            brand: ps.brand.clone(),
            client_options: ClientOptions {
                view_distance: ps.client_info.view_distance,
                chat_visibility: ps.client_info.chat_visibility,
                chat_colors: ps.client_info.chat_colors,
                text_filtering: ps.client_info.text_filtering,
                allows_listing: ps.client_info.allows_listing,
                particle_status: ps.client_info.particle_status,
            },
            plugin_channels: ps.plugin_channels.iter().cloned().collect::<BTreeSet<_>>(),
            handshake: Handshake {
                host: ps.handshake.host.clone(),
                port: ps.handshake.port,
                protocol_version: ps.handshake.protocol_version,
            },
            hidden_entities: ps.hidden_entities.iter().copied().collect(),
            hidden_tab_entries: ps.hidden_tab_entries.iter().copied().collect(),
            skin_hidden: false,
            skin_mask_bypass: false,
            hidden_by_default: ps.hidden_by_default,
            container_silent_viewers: None,
            hidden_command_paths: ps.hidden_command_paths.clone(),
            last_sent_tick: server.0.core.tick_count,
            moved_chunk: false,
            op_level: ps.op_level,
            perms: None,
            meta_dirty: false,
            meta_shadow: MetaShadow {
                flags: ps.meta_shadow.flags,
                living_flags: ps.meta_shadow.living_flags,
                pose: ps.meta_shadow.pose,
                health: ps.meta_shadow.health,
                absorption: ps.meta_shadow.absorption,
                air: ps.meta_shadow.air,
                sent: ps.meta_shadow.sent,
            },
            equipment_dirty: false,
            equipment_changed: [false; 6],
            last_equipment: Default::default(),
            open_menu: None,
            container_counter: ps.container_counter,
            enchantment_seed,
            effects: mc_rules::effects::EffectMap::new(),
            raid_omen_position: None,
            attributes: mc_rules::attributes::AttributeMap::player(),
            food_data: mc_rules::food::FoodData::default(),
            exhaustion: 0.0,
            absorption: 0.0,
            dead: ps.dead,
            disconnected: false,
            tick_count: ps.tick_count,
            damage_cooldown_time: 0,
            stuck: Default::default(),
            last_hurt: 0.0,
            air_supply: 300,
            drowning_ticks: 0,
            effect_particles_shadow: ps.effect_particles_shadow.clone(),
            crystal_sound_intensity: 0.0,
            last_crystal_sound_tick: 0,
            fire_ticks: 0,
            ticks_frozen: 0,
            is_in_powder_snow: false,
            stuck_speed_multiplier: Vec3::default(),
            xp_pickup_delay: 0,
            game_ticks: ps.game_ticks,
            destroying: ps.destroying.map(|b| BlockPos::new(b[0], b[1], b[2])),
            destroy_start_tick: ps.destroy_start_tick,
            delayed_destroy: ps
                .delayed_destroy
                .map(|(b, tick)| (BlockPos::new(b[0], b[1], b[2]), tick)),
            last_sent_destroy_state: ps.last_sent_destroy_state,
            destroy_direction: ps.destroy_direction,
            xp_dirty: false,
            last_level_up_tick: 0,
            pending_level_up_volume: None,
            meta_queue: Vec::new(),
            last_fall_distance: 0.0,
            last_hurt_fall_distance: 0.0,
            combat: Default::default(),
            last_hurt_by_mob: None,
            last_hurt_mob: None,
            last_damage: None,
            last_climbable: None,
            craft_grid: Default::default(),
            craft_result: Default::default(),
            respawn_point: None,
            sleeping_pos: None,
            sleep_timer: 0,
            stats,
            use_item_stack: None,
            living_flags: ps.living_flags,
            use_item_hand: 0,
            use_item_remaining: 0,
            block_changed_ack_pending: ps.block_changed_ack_pending,
            item_cooldowns: ps.item_cooldowns.iter().cloned().collect(),
            attack_strength_ticks: ps.attack_strength_ticks,
            swing_state: Default::default(),
            auto_spin_attack_ticks: 0,
            auto_spin_attack_dmg: 0.0,
            auto_spin_attack_stack: None,
            impulse_impact: beichen_player::entity::nbt::read_vec3(
                pd.root.get("current_explosion_impact_pos"),
            )
            .filter(|v| v.x.is_finite() && v.y.is_finite() && v.z.is_finite()),
            impulse_grace: pd.root.get_int("current_impulse_context_reset_grace_time").unwrap_or(0),
            auto_spin_prev_pos: pos,
            fall_fly_ticks: 0,
            camera: None,
            last_known_speed: Vec3::default(),
            last_known_position: Some(pos),
            recent_kinetic_enemies: HashMap::new(),
            last_mainhand_item: None,
            use_item_duration: 0,
            portal_cooldown: 0,
            portal_process: None,
            seen_credits: false,
            won_game: false,
            spawn_extra_particles_on_fall: false,
            edge_tcp_telemetry: None,
            edge_client_meta: None,
            ac_ping_seq: ps.ac_ping_seq,
            ac_pending_pings: ps.ac_pending_pings.iter().copied().collect::<VecDeque<_>>(),
            fishing: None,
            health_score: None,
            entered_nether_position: None,
            starting_to_fall_position: None,
            entered_lava_on_vehicle_position: None,
            current_explosion_impact_pos: beichen_player::entity::nbt::read_vec3(
                pd.root.get("last_explosion_impact_pos"),
            ),
            current_explosion_cause: None,
            levitation_start_pos: None,
            levitation_start_time: 0,
            warden_spawn_tracker: pd
                .root
                .get_compound("warden_spawn_tracker")
                .map(beichen_player::warden_spawn_tracker::WardenSpawnTracker::from_nbt)
                .unwrap_or_default(),
            shoulder_entity_left: pd.root.get_compound("ShoulderEntityLeft").cloned(),
            shoulder_entity_right: pd.root.get_compound("ShoulderEntityRight").cloned(),
            time_entity_sat_on_shoulder: 0,
            tablist_name: None,
            chat_name: None,
            advancement_name: None,
            advancement_guest: None,
            tags: pd
                .root
                .get_list("Tags")
                .map(|l| {
                    l.iter()
                        .filter_map(|t| t.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        };

        // Apply persisted survival data (health, food, xp, effects, attributes, etc.)
        // then re-assert exact live spatial/protocol fields from the handoff snapshot.
        beichen_player::save::apply(&saved, &mut player);
        player.pos = pos;
        player.y_rot = ps.y_rot;
        player.x_rot = ps.x_rot;
        player.on_ground = ps.on_ground;
        player.delta = Vec3::new(ps.delta[0], ps.delta[1], ps.delta[2]);
        player.expected_dist = Vec3::new(
            ps.expected_dist[0],
            ps.expected_dist[1],
            ps.expected_dist[2],
        );
        player.first_good = Vec3::new(ps.first_good[0], ps.first_good[1], ps.first_good[2]);
        player.last_good = Vec3::new(ps.last_good[0], ps.last_good[1], ps.last_good[2]);
        player.gamemode = ps.gamemode;
        player.previous_gamemode = ps.previous_gamemode;
        player.is_flying = ps.is_flying;
        player.may_fly = ps.may_fly;
        player.fly_speed = ps.fly_speed;
        player.shared_flag_bits = ps.shared_flag_bits;
        player.pose = ps.pose;
        player.living_flags = ps.living_flags;
        player.dead = ps.dead;

        // Register TrackedEntity for this online player.
        let mut tracked =
            TrackedEntity::new(eid, player_type_id, "minecraft:player", pos, level_id);
        tracked.range = crate::gameplay::entities::tracking_range_for_knobs(
            server.level_knobs(level_id),
            "minecraft:player",
        );
        tracked.enable_stepped();
        tracked.init_from_entity(
            player.pos,
            player.y_rot,
            player.x_rot,
            player.y_rot,
            player.on_ground,
            player.delta,
            beichen_player::entity::track_deltas_for("minecraft:player"),
        );
        server.0.players.tracker.tracked.insert(eid, tracked);
        server.0.players.conn_eid.insert(ps.conn.conn_id, eid);
        server.0.players.player_uuid_index.insert(uuid, eid);
        crate::server::index_player_name(
            &mut server.0.players.player_name_index,
            &player.identity.name,
            eid,
        );
        server.0.players.players.insert(eid, player);
        server.level_mut(level_id).player_order.insert(eid);

        crate::anticheat_bridge::on_player_join(server, eid);
        crate::gameplay::waypoints::on_join(server, eid);
        crate::gameplay::advancements::on_join(server, eid, None, &pd.root);
        crate::gameplay::player_persist::load(server, eid, &pd.root);

        // Sync inventory slots cleanly in case a closed container returned items before quiesce.
        if let Some(p) = server.0.players.players.get_mut(&eid) {
            p.sync_inventory();
        }
        adopted_eids.push(eid);
    }

    // 4. Pre-seed player-to-player EntityTracker `seen_by` sets so Tick 1 does not
    //    re-send duplicate `AddEntity` packets for already-visible online players.
    for ps in &snapshot.players {
        let viewer_eid = ps.eid;
        if !server.0.players.players.contains_key(&viewer_eid) {
            continue;
        }
        for &subject_eid in &ps.seen_player_eids {
            if let Some(te) = server.0.players.tracker.tracked.get_mut(&subject_eid)
                && te.is_player
            {
                if te.seen_by.insert(viewer_eid) {
                    server.0.players.entity_sync.record_pair(viewer_eid, subject_eid);
                }
            }
        }
    }

    // 5. Phase 3 Tier 2: install live chunks, WorldTicks, and live non-player entity
    //    trees directly from `memfd` with exact original EIDs and pre-seeded tracker
    //    viewer sets (eliminating disk reloads and non-player entity blink!).
    let mut preserved_non_player_eids: FxHashSet<i32> = FxHashSet::default();
    let tier2_used = if let Some(prepared_levels) = prepared_tier2 {
        restore_tier2_world_overlay(server, prepared_levels, &mut preserved_non_player_eids)?;
        // Re-link any players mounted on a preserved non-player vehicle.
        for ps in &snapshot.players {
            let Some(veh_eid) = ps.vehicle_eid else {
                continue;
            };
            let level_idx =
                (ps.level_id as usize).min(server.0.worlds.levels.len().saturating_sub(1));
            if let Some(veh) = server.0.worlds.levels[level_idx].entities.get_mut(veh_eid) {
                if !veh.passengers.contains(&ps.eid) {
                    veh.passengers.push(ps.eid);
                }
                if let Some(p) = server.0.players.players.get_mut(&ps.eid) {
                    p.vehicle = Some(veh_eid);
                }
            }
        }
        true
    } else {
        false
    };

    // Synchronously warm any chunks in players' `ChunkSender.seen` sets not already
    // resident (under Tier 2 this is 0 chunks -> instant no-op).
    warm_adopted_chunks(server, &chunks_to_warm, Duration::from_secs(2));

    // 6. Emit minimal client reconciliation batch per adopted player (zero Login/Respawn!):
    //    - Under Tier 2: zero `RemoveEntities` for preserved non-player entities;
    //      under Tier 1 (or any entity that failed decode): one `RemoveEntities` batch.
    //    - Scoreboard/Team/Bossbar remove-then-resync diff,
    //    - Fresh Brigadier command tree,
    //    - Green action bar confirming seamless takeover + elapsed freeze time.
    let preserved_bar_uuids: FxHashSet<Uuid> = server
        .0
        .players
        .custom_bossbars
        .bars
        .iter()
        .map(|b| b.bar.id)
        .collect();
    let back_notice = up::SystemChat {
        content: Text::literal(format!("Back! (restart took {elapsed_ms} ms)")).named("green"),
        overlay: true,
    };

    for ps in &snapshot.players {
        let eid = ps.eid;
        let Some(conn) = server.0.players.players.get(&eid).map(|p| p.conn.clone()) else {
            continue;
        };

        let missing_eids: Vec<i32> = ps
            .tracked_non_player_eids
            .iter()
            .copied()
            .filter(|id| !preserved_non_player_eids.contains(id))
            .collect();
        if !missing_eids.is_empty() {
            conn.send(
                wp::RemoveEntities::ID,
                &wp::RemoveEntities {
                    entity_ids: missing_eids,
                },
            );
        }
        server.0.players.tracker.viewer_dirty.insert(eid);

        // Clear prior scoreboard objectives & teams atomically before replaying current state.
        for obj in &snapshot.ui_shadow.objective_names {
            conn.send(up::SetObjective::ID, &up::SetObjective::remove(obj.clone()));
        }
        for team in &snapshot.ui_shadow.team_names {
            conn.send(
                up::SetPlayerTeam::ID,
                &up::SetPlayerTeam::Remove { name: team.clone() },
            );
        }
        crate::scoreboard::send_join_state(server, eid);

        // Remove any bossbar UUIDs that were not preserved (e.g. plugin/wither bars).
        for &old_uuid_bytes in &snapshot.ui_shadow.bossbar_uuids {
            let old_uuid: Uuid = old_uuid_bytes.into();
            if !preserved_bar_uuids.contains(&old_uuid) {
                conn.send(up::BossEvent::ID, &up::BossEvent::remove(old_uuid));
            }
        }

        // Refresh op level + command tree in case plugins/config changed commands.
        if let Some(p) = server.0.players.players.get(&eid) {
            server.emit_permission_level(p);
        }

        // Refresh client time & confirm seamless handoff on action bar.
        conn.send(up::SystemChat::ID, &back_notice);
    }

    // 7. Phase 4: restore optional `beichenmc:hot-restart@0.1.0` plugin state blobs
    //    now that players, worlds, and entities are live.
    if !snapshot.plugin_states.is_empty() {
        let pairs: Vec<(String, Vec<u8>)> = snapshot
            .plugin_states
            .iter()
            .map(|ps| (ps.plugin_id.clone(), ps.state.clone()))
            .collect();
        #[cfg(feature = "wasm-plugins")]
        let pairs = beichen_plugin_bridge::sanitize_plugin_hot_states(pairs);
        server.0.services.game.adopt_parked();
        if let Some(mut game) = server.0.services.game.take().into_inner() {
            if let Err(msg) = beichen_fault::recoverable(|| game.on_hot_restore(server, &pairs)) {
                tracing::error!("on_hot_restore panicked: {msg}");
            }
            server.0.services.game.set(game);
        }
    }

    // 8. Schedule non-blocking background persistence on Worker B after resuming so
    //    dirty Tier 2 chunks, entities, and playerdata flush cleanly off the freeze path.
    if tier2_used {
        for level in &mut server.0.worlds.levels {
            level.world.queue_dirty(&level.world_ticks);
            level.begin_entity_autosave();
        }
        for &eid in &adopted_eids {
            server.0.players.player_autosave.push_back(eid);
        }
    }

    server.0.services.telemetry.hot_restart().record_success(
        snapshot.generation,
        elapsed_ms,
        adopted_eids.len(),
        preserved_non_player_eids.len(),
    );

    beichen_net::flush_deferred();
    server.mob_ai_players_changed();
    server.0.invalidate_waypoint_transmitters();
    tracing::info!(
        adopted = adopted_eids.len(),
        preserved_entities = preserved_non_player_eids.len(),
        restored_plugin_states = snapshot.plugin_states.len(),
        tier2 = tier2_used,
        elapsed_ms,
        generation = snapshot.generation,
        "adopted live Play players from hot-restart handoff"
    );
    Ok(())
}

/// A fully decoded+validated Tier 2 level, ready to apply with no further
/// fallible decoding. Produced by [`prepare_tier2_world_overlay`] read-only.
struct PreparedTier2Level {
    idx: usize,
    lid: LevelId,
    ticks: Tier2WorldTicksState,
    chunks: Vec<PreparedTier2Chunk>,
    raw_entity_chunks: Vec<(ChunkPos, Vec<mc_nbt::Compound>)>,
    entity_trees: Vec<PreparedTier2Tree>,
}

struct PreparedTier2Chunk {
    chunk: mc_world::Chunk,
    dirty: bool,
    in_halo: bool,
    unviewed_ticks: u32,
    entities_loaded: bool,
    entity_empty: bool,
}

struct PreparedTier2Tree {
    eids_preorder: Vec<i32>,
    loaded: beichen_player::entity::nbt::LoadedEntity,
    team: Option<String>,
    riders: Vec<beichen_player::entity::nbt::RiderLoad>,
    tracked_viewers: Vec<(i32, Vec<i32>)>,
}

fn collect_rider_uuids(
    riders: &[beichen_player::entity::nbt::RiderLoad],
    out: &mut Vec<Uuid>,
) {
    for rider in riders {
        out.push(rider.entity.uuid);
        collect_rider_uuids(&rider.riders, out);
    }
}

/// Validate and pre-decode an entire Tier 2 overlay WITHOUT mutating
/// `server`. Any corrupt chunk (terrain), raw-entity compound, or entity
/// tree — decode failure, coordinate/range mismatch, duplicate chunk/eid/
/// uuid, eid/uuid collision with adopted players or live store entries,
/// tracked-viewer referencing an eid outside its tree, or an entity count
/// that does not match the decoded tree — is an error, so adoption fails
/// closed before a single clock, chunk, or entity is installed. (The
/// previous restore path decoded chunks with `expect` inside rayon and
/// silently skipped corrupt raw compounds / entity trees.)
fn prepare_tier2_world_overlay(
    server: &Server,
    overlay: &Tier2WorldOverlay,
    snapshot_players: &[PlayerHandoffSnapshot],
) -> anyhow::Result<Vec<PreparedTier2Level>> {
    let player_eids: FxHashSet<i32> = snapshot_players.iter().map(|p| p.eid).collect();
    let player_uuids: FxHashSet<(u8, Uuid)> = snapshot_players
        .iter()
        .map(|p| (p.level_id, Uuid::from(p.profile.uuid)))
        .collect();
    let mut seen_levels: FxHashSet<u8> = FxHashSet::default();
    let mut seen_entity_eids: FxHashSet<i32> = FxHashSet::default();
    let mut seen_entity_uuids: FxHashSet<Uuid> = FxHashSet::default();
    let mut prepared = Vec::with_capacity(overlay.levels.len());

    for lvl in &overlay.levels {
        let idx = lvl.level_id as usize;
        let Some(level) = server.0.worlds.levels.get(idx) else {
            bail!("tier2 overlay references unknown level {}", lvl.level_id);
        };
        if !seen_levels.insert(lvl.level_id) {
            bail!("tier2 overlay has duplicate level {}", lvl.level_id);
        }
        if level.dimension_name != lvl.dimension {
            bail!(
                "tier2 overlay dimension mismatch for level {}: snapshot {}, server {}",
                lvl.level_id,
                lvl.dimension,
                level.dimension_name
            );
        }
        let lid = level.id;
        let range = level.world.range;

        // Terrain: decode every chunk (in parallel, errors not panics) and
        // verify coordinates + height range before anything is installed.
        let decode_one = |c: &Tier2ChunkSnapshot| -> anyhow::Result<PreparedTier2Chunk> {
            let chunk = mc_world::chunk_from_nbt_bytes(&c.nbt_bytes, range)
                .map_err(|e| {
                    anyhow::anyhow!("tier2 chunk ({}, {}) corrupt: {e}", c.cx, c.cz)
                })?
                .ok_or_else(|| {
                    anyhow::anyhow!("tier2 chunk ({}, {}) missing from handoff", c.cx, c.cz)
                })?;
            if chunk.pos != ChunkPos::new(c.cx, c.cz) {
                bail!(
                    "tier2 chunk coordinate mismatch: snapshot ({}, {}), decoded {:?}",
                    c.cx,
                    c.cz,
                    chunk.pos
                );
            }
            if chunk.range != range || chunk.sections.len() != range.section_count() {
                bail!(
                    "tier2 chunk ({}, {}) height range mismatch with level {}",
                    c.cx,
                    c.cz,
                    lvl.level_id
                );
            }
            Ok(PreparedTier2Chunk {
                chunk,
                dirty: c.dirty,
                in_halo: c.in_halo,
                unviewed_ticks: c.unviewed_ticks,
                entities_loaded: c.entities_loaded,
                entity_empty: c.entity_empty,
            })
        };
        let decoded_chunks: Vec<PreparedTier2Chunk> = if lvl.chunks.len() > 4 {
            lvl.chunks
                .par_iter()
                .map(decode_one)
                .collect::<anyhow::Result<Vec<_>>>()?
        } else {
            lvl.chunks
                .iter()
                .map(decode_one)
                .collect::<anyhow::Result<Vec<_>>>()?
        };
        let mut seen_chunks: FxHashSet<ChunkPos> = FxHashSet::default();
        for c in &decoded_chunks {
            if !seen_chunks.insert(c.chunk.pos) {
                bail!(
                    "tier2 overlay has duplicate chunk {:?} in level {}",
                    c.chunk.pos,
                    lvl.level_id
                );
            }
        }

        // Raw entities: every compound must decode; corrupt bytes are an
        // error, never a silent skip.
        let mut raw_prepared: Vec<(ChunkPos, Vec<mc_nbt::Compound>)> =
            Vec::with_capacity(lvl.raw_entity_chunks.len());
        let mut seen_raw: FxHashSet<ChunkPos> = FxHashSet::default();
        for raw in &lvl.raw_entity_chunks {
            let pos = ChunkPos::new(raw.cx, raw.cz);
            if !seen_raw.insert(pos) {
                bail!("tier2 overlay has duplicate raw-entity chunk {pos:?}");
            }
            let mut compounds = Vec::with_capacity(raw.compounds_nbt.len());
            for bytes in &raw.compounds_nbt {
                let (_, comp) = mc_nbt::read_named(bytes).map_err(|e| {
                    anyhow::anyhow!("tier2 raw entity compound in chunk {pos:?} corrupt: {e}")
                })?;
                compounds.push(comp);
            }
            raw_prepared.push((pos, compounds));
        }

        // Entity trees: decode root + riders, require the exact preserved
        // EIDs to match the decoded tree, and reject eid/uuid collisions
        // read-only (the refusal conditions of `add_loaded_tree`).
        let mut trees = Vec::with_capacity(lvl.entity_trees.len());
        for tree in &lvl.entity_trees {
            let (_, tag) = mc_nbt::read_named(&tree.nbt_bytes).map_err(|e| {
                anyhow::anyhow!("tier2 entity tree (root eid {:?}) corrupt: {e}", tree.eids_preorder.first())
            })?;
            let team = tag.get_str("Team").map(str::to_string);
            let loaded = match beichen_player::entity::nbt::entity_from_nbt(&tag) {
                beichen_player::entity::nbt::EntityLoad::Live(loaded) => *loaded,
                beichen_player::entity::nbt::EntityLoad::Opaque => {
                    bail!("tier2 entity tree root eid {:?} is not a live entity (opaque)", tree.eids_preorder.first());
                }
                beichen_player::entity::nbt::EntityLoad::Discard => {
                    bail!("tier2 entity tree root eid {:?} is discardable on load", tree.eids_preorder.first());
                }
            };
            let riders = beichen_player::entity::nbt::riders_from_nbt(&tag);
            let expected_count = 1 + beichen_player::entity::nbt::rider_tree_len(&riders);
            if tree.eids_preorder.is_empty() || expected_count != tree.eids_preorder.len() {
                bail!(
                    "tier2 entity tree eid count mismatch: snapshot {}, decoded {expected_count}",
                    tree.eids_preorder.len()
                );
            }
            for &eid in &tree.eids_preorder {
                if eid <= 0 || eid == i32::MAX {
                    bail!("tier2 entity tree carries invalid eid {eid}");
                }
                if !seen_entity_eids.insert(eid) {
                    bail!("tier2 overlay has duplicate entity eid {eid}");
                }
                if player_eids.contains(&eid) {
                    bail!("tier2 entity eid {eid} collides with an adopted player");
                }
                if level.entities.get(eid).is_some() {
                    bail!("tier2 entity eid {eid} already exists in level {}", lvl.level_id);
                }
            }
            let tree_eids: FxHashSet<i32> = tree.eids_preorder.iter().copied().collect();
            for (eid, _) in &tree.tracked_viewers {
                if !tree_eids.contains(eid) {
                    bail!("tier2 tracked viewer references eid {eid} outside its entity tree");
                }
            }
            let mut uuids = vec![loaded.uuid];
            collect_rider_uuids(&riders, &mut uuids);
            for uuid in uuids {
                if !seen_entity_uuids.insert(uuid) {
                    bail!("tier2 overlay has duplicate entity uuid {uuid}");
                }
                if level.entities.uuid_loaded(uuid) {
                    bail!("tier2 entity uuid {uuid} already loaded in level {}", lvl.level_id);
                }
                if player_uuids.contains(&(lvl.level_id, uuid)) {
                    bail!("tier2 entity uuid {uuid} belongs to an adopted player in level {}", lvl.level_id);
                }
            }
            trees.push(PreparedTier2Tree {
                eids_preorder: tree.eids_preorder.clone(),
                loaded,
                team,
                riders,
                tracked_viewers: tree.tracked_viewers.clone(),
            });
        }

        prepared.push(PreparedTier2Level {
            idx,
            lid,
            ticks: lvl.ticks,
            chunks: decoded_chunks,
            raw_entity_chunks: raw_prepared,
            entity_trees: trees,
        });
    }
    Ok(prepared)
}

/// Restore Phase 3 Tier 2 live chunks, scheduled ticks, unmodelled raw entities,
/// and live non-player entity trees (preserving exact original EIDs and pre-seeding
/// `EntityTracker.seen_by` so clients see zero entity blink). `prepared_levels`
/// comes from [`prepare_tier2_world_overlay`], so no decoding remains that
/// could fail here; a refusal by `add_loaded_tree` (unreachable after
/// validation) is still reported as an error rather than silently skipped.
fn restore_tier2_world_overlay(
    server: &mut Server,
    prepared_levels: Vec<PreparedTier2Level>,
    preserved_non_player_eids: &mut FxHashSet<i32>,
) -> anyhow::Result<()> {
    let mut team_joins: Vec<(String, String)> = Vec::new();
    let online_players: FxHashSet<i32> = server.0.players.players.keys().copied().collect();

    for lvl in prepared_levels {
        let idx = lvl.idx;
        let lid = lvl.lid;

        // 1. Restore WorldTicks scalar clocks BEFORE installing chunks so relative
        //    tick delays unpack against the exact same game_time.
        server.0.worlds.levels[idx].world_ticks.restore_scalars(
            lvl.ticks.game_time,
            lvl.ticks.rand_value,
            lvl.ticks.sub_tick,
            lvl.ticks.game_seed,
            lvl.ticks.game_index,
        );

        // 2. Install pre-validated chunks live into World (decoded and
        //    coordinate/range-checked in `prepare_tier2_world_overlay`).
        {
            let level = &mut server.0.worlds.levels[idx];
            for prepared_chunk in lvl.chunks {
                let PreparedTier2Chunk {
                    chunk,
                    dirty,
                    in_halo,
                    unviewed_ticks,
                    entities_loaded,
                    entity_empty,
                } = prepared_chunk;
                level.world.install_handoff_chunk(
                    chunk,
                    dirty,
                    in_halo,
                    unviewed_ticks,
                    entities_loaded,
                    entity_empty,
                    &mut level.world_ticks,
                );
            }
        }

        // 3. Restore unmodelled raw entity compounds per chunk (pre-validated).
        for (pos, compounds) in lvl.raw_entity_chunks {
            if !compounds.is_empty() {
                server.0.worlds.levels[idx]
                    .persistence
                    .raw
                    .insert(pos, compounds);
            }
        }

        // 4. Restore every live non-player entity tree with its exact original EIDs
        //    and pre-seed `EntityTracker.seen_by` for online viewers.
        let mut added_any = false;
        let mut refused_root_eid: Option<i32> = None;
        {
            let (core, worlds, players, _, _) = server.split_mut();
            let lk = crate::level::knobs_of_level(&core.level_knobs, &core.knobs, lid);
            let is_player_uuid = |uuid| {
                crate::gameplay::entities::online_player_uuid_in_level(
                    &players.player_uuid_index,
                    &players.players,
                    lid,
                    uuid,
                )
            };
            let level = &mut worlds.levels[idx];
            for tree in lvl.entity_trees {
                let PreparedTier2Tree {
                    eids_preorder,
                    loaded,
                    team,
                    riders,
                    tracked_viewers,
                } = tree;
                let mut exact_iter = eids_preorder.iter().copied();
                let root_eid = eids_preorder.first().copied();
                let root_opt = crate::gameplay::entities::add_loaded_tree(
                    &mut level.entities,
                    &mut players.tracker,
                    &mut exact_iter,
                    lid,
                    loaded,
                    team,
                    riders,
                    lk,
                    level.world_ticks.game_seed(),
                    &mut team_joins,
                    &is_player_uuid,
                );
                match root_opt {
                    Some(_root_eid) => {
                        added_any = true;
                        for &eid in &eids_preorder {
                            core.next_eid = core.next_eid.max(eid + 1);
                            preserved_non_player_eids.insert(eid);
                        }
                        for (eid, viewers) in &tracked_viewers {
                            if let Some(te) = players.tracker.tracked.get_mut(eid) {
                                for &viewer in viewers {
                                    if online_players.contains(&viewer) {
                                        if te.seen_by.insert(viewer) {
                                            players.entity_sync.record_pair(viewer, *eid);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    None => {
                        refused_root_eid = root_eid;
                        break;
                    }
                }
            }
            if added_any
                && let Some(raids) = level.raids.as_mut()
            {
                raids.mark_needs_member_rebuild();
            }
        }
        if let Some(eid) = refused_root_eid {
            bail!("tier2 entity tree root eid {eid} refused by entity store despite validation");
        }
    }

    for (entry, team) in team_joins {
        crate::scoreboard::join_loaded_entity(server, &entry, &team);
    }
    Ok(())
}

/// Queue and wait (bounded by `budget`) for chunks currently visible to adopted
/// players to become resident in each `Level`.
fn warm_adopted_chunks(
    server: &mut Server,
    chunks_to_warm: &FxHashMap<u8, FxHashSet<ChunkPos>>,
    budget: Duration,
) {
    let mut total_requested = 0usize;
    for (&lid_u8, set) in chunks_to_warm {
        let Some(level) = server.0.worlds.levels.get_mut(lid_u8 as usize) else {
            continue;
        };
        for &cp in set {
            if level.world.chunk(cp).is_none() {
                level.world.request_load(cp);
                total_requested += 1;
            }
        }
    }
    if total_requested == 0 {
        return;
    }

    let deadline = Instant::now() + budget;
    loop {
        let mut all_loaded = true;
        for (&lid_u8, set) in chunks_to_warm {
            let idx = lid_u8 as usize;
            if idx >= server.0.worlds.levels.len() {
                continue;
            }
            let level_id = server.0.worlds.levels[idx].id;
            let resps = server.0.worlds.levels[idx].world.io.drain();
            for resp in resps {
                let ready = server.0.worlds.levels[idx].world.on_io_resp(resp);
                for rc in ready {
                    if let Some(payload) = rc.entities {
                        server.instantiate_entity_chunk(level_id, rc.pos, payload);
                    }
                }
            }
            if set.iter().any(|&cp| server.0.worlds.levels[idx].world.chunk(cp).is_none()) {
                all_loaded = false;
            }
        }
        if all_loaded || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}
