//! Thin runtime bridge connecting `beichen-anticheat` (MIT engine-native core) and an optional
//! `beichenmc:anticheat@0.1.0` WASM behavioral guest (e.g. `beichen-sentinel`) to `beichen-server`.
//!
//! Keeps anticheat wiring completely modular so `server.rs`, `play.rs`, and `gameplay/*` only hold
//! 1-3 line hook calls. Defaults to `Mode::Shadow` (configurable in `server.toml` `[anticheat]` or
//! live via `/anticheat mode <off|shadow|alert|mitigate>`).

#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::Arc;

use beichen_anticheat::blocks::{BlockBreakInput, BlockPlaceInput};
use beichen_anticheat::combat::AttackCheckInput;
use beichen_anticheat::config::{ClientPhysicsTier, ClientVersionProfile, Mode};
use beichen_anticheat::engine::{Action, PlayerPolicyOverride, ViolationEvent};
use beichen_anticheat::movement::{
    ClientMove, DeclaredInput, PlayerContext, VehicleMoveInput, player_aabb,
};
use beichen_anticheat::timing::TcpTelemetry;
use beichen_anticheat::xray::{SectionNeighbors, write_obfuscated_section_network};
use beichen_anticheat::{
    CheckKind, EntityId, ImpulseKind, PlayerId, TargetInfo, ViewerInfo, ViewerRelation,
    VisibilityDecision,
};
#[cfg(test)]
use beichen_net::config::AnticheatServerConfig;
use beichen_player::ConnExt as _;
use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_physics::BlockGetter;
use mc_protocol::Encode as _;
use mc_protocol::item::{EquipmentSlot, ItemStack, Slot};
use mc_protocol::metadata::{EntityDataItem as DataItem, EntityDataValue as DataValue};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;

pub use beichen_state::anticheat::{
    ALERT_COOLDOWN_US, AcCombatSample, AcDecoySpec, AcEnforcementMode, AcGuestAction,
    AcHostViolation, AcNetTelemetry, AcOreSample, AcPlayerPolicy, ActiveDecoy, AnticheatGuestSink,
    AnticheatRuntime, COMBAT_BATCH_FLUSH_TICKS, COMBAT_BATCH_MAX, DECOY_EID_BASE, RECENT_LOG_CAP,
    TargetMotionTrack, parse_mode,
};

use crate::entity::store::PhysicsWorld;
use crate::player::{self, Player};
use crate::server::Server;

/// Load an optional `beichenmc:anticheat@0.1.0` WASM/CWASM guest component from `path`.
pub fn load_guest_wasm(rt: &mut AnticheatRuntime, path: &Path) -> anyhow::Result<()> {
    crate::boot_plugins::load_guest_wasm(rt, path)
}

/// Load an optional `beichenmc:anticheat@0.1.0` WASM guest component from raw bytes.
pub fn load_guest_wasm_bytes(rt: &mut AnticheatRuntime, wasm: &[u8]) -> anyhow::Result<()> {
    crate::boot_plugins::load_guest_wasm_bytes(rt, wasm)
}

/// Load `BEICHEN_SENTINEL_WASM` from the environment if set (called at `Server::new`).
pub fn load_env_guest(rt: &mut AnticheatRuntime) {
    crate::boot_plugins::load_env_guest(rt);
}

/// Install or remove the zero-copy inline Anti-Xray section wire encoder on every loaded level.
pub fn sync_world_xray_encoders(server: &mut Server) {
    let enabled = server.0.services.anticheat.engine.config.enabled
        && server.0.services.anticheat.engine.config.xray.obfuscate;
    let encoder: Option<Arc<mc_world::packet::SectionWireEncoder>> = if enabled {
        let table = server.0.services.anticheat.engine.ore_table_arc();
        Some(Arc::new(move |sections, idx, out| {
            let Some(sec) = sections[idx].as_deref() else {
                return;
            };
            let neg_y = idx
                .checked_sub(1)
                .and_then(|i| sections.get(i))
                .and_then(|s| s.as_deref());
            let pos_y = sections.get(idx + 1).and_then(|s| s.as_deref());
            let neighbors = SectionNeighbors {
                neg_x: None,
                pos_x: None,
                neg_y,
                pos_y,
                neg_z: None,
                pos_z: None,
            };
            write_obfuscated_section_network(sec, neighbors, &table, out);
        }))
    } else {
        None
    };
    let bedrock_obfuscator: Option<Arc<mc_world::SectionBlockObfuscator>> = if enabled {
        let table = server.0.services.anticheat.engine.ore_table_arc();
        Some(Arc::new(move |_sections, _idx, yzx| {
            beichen_anticheat::xray::obfuscate_yzx_slice(yzx, &table) > 0
        }))
    } else {
        None
    };
    for lvl in &mut server.0.worlds.levels {
        lvl.world.set_section_encoder(encoder.clone());
        lvl.world.set_bedrock_obfuscator(bedrock_obfuscator.clone());
    }
}

/// Register a joining player in the anticheat engine.
pub fn on_player_join(server: &mut Server, eid: i32) {
    let Some((pos, on_ground, proto, uuid, name, is_native_bedrock, is_bedrock_touch)) = server.0
        .players.players
        .get(&eid)
        .map(|p| {
            (
                p.pos,
                p.on_ground,
                p.handshake.protocol_version,
                p.identity.uuid,
                p.identity.name.clone(),
                p.conn.is_bedrock(),
                p.conn.bedrock_meta().is_some_and(|m| m.input_mode == 2),
            )
        })
    else {
        return;
    };
    server.0.services.telemetry.network().upsert_player(uuid, name);
    // Register engine state + version tier even while the engine is
    // disabled (mode off -> on live): players who joined during Off
    // are tracked the moment it is enabled. Evaluation itself skips
    // all work while disabled (submit/flush/evaluate early-return).
    let pid = PlayerId(eid as u64);
    server.0.services.anticheat.engine.add_player(pid, pos, on_ground);
    // Seed initial version tier from native Bedrock protocol or Floodgate UUID convention
    // (high 64 bits == 0) until signed `beichen:client_meta` arrives from the proxy.
    let is_bedrock = is_native_bedrock || ((uuid.as_u128() >> 64) == 0 && uuid != uuid::Uuid::nil());
    let profile = ClientVersionProfile::from_client_with_input(
        proto,
        mc_data::PROTOCOL_VERSION,
        is_bedrock,
        is_bedrock_touch,
    );
    server.0.services.anticheat.engine.set_player_version(pid, profile);
    sync_guest_net_telemetry(server, eid);
}

/// Remove a disconnecting player from the anticheat engine and notify any WASM guest.
pub fn on_player_quit(server: &mut Server, eid: i32) {
    let pid = PlayerId(eid as u64);
    let uuid = server.0.players.players.get(&eid).map(|p| p.identity.uuid);
    if let Some(u) = uuid {
        server.0.services.telemetry.network().remove_player(&u);
    }
    let uuid_str = uuid.map(|u| u.to_string());
    server.0.services.anticheat.engine.remove_player(pid);
    server.0.services.anticheat.engine.remove_entity(EntityId(eid));
    server.0.services.anticheat.alert_throttle.retain(|(p, _), _| *p != pid);
    server.0.services.anticheat.last_rot.remove(&pid);
    server.0.services.anticheat.last_ore_tick.remove(&pid);
    server.0.services.anticheat.seen_player_input.remove(&pid);
    server.0.services.anticheat.target_motion.remove(&eid);
    server.0.services.anticheat.decoys.retain(|(v, _), _| *v != eid);
    server.0.services.anticheat.decoy_by_eid.retain(|(v, _), _| *v != eid);
    if let Some(uuid) = uuid_str
        && let Some(guest) = server.0.services.anticheat.guest.as_deref_mut()
    {
        guest.on_player_quit(&uuid);
    }
}

/// Remove a despawned/killed non-player entity from the lag-compensation history (`MH-050`).
pub fn on_entity_removed(server: &mut Server, eid: i32) {
    server.0.services.anticheat.engine.remove_entity(EntityId(eid));
    server.0.services.anticheat.target_motion.remove(&eid);
}

/// Process an HMAC-SHA256-authenticated `beichen:tcp_info` edge telemetry frame from the proxy.
pub fn on_tcp_info_payload(server: &mut Server, eid: i32, payload: &[u8]) {
    if server.0.services.anticheat.tcp_info_secret.is_empty() {
        return;
    }
    let Some(sample) =
        beichen_net::decode_and_verify_tcp_info(payload, &server.0.services.anticheat.tcp_info_secret)
    else {
        tracing::debug!("dropped unauthenticated beichen:tcp_info payload from eid={eid}");
        return;
    };
    if let Some(p) = server.0.players.players.get_mut(&eid) {
        p.edge_tcp_telemetry = Some(sample);
        let uuid = p.identity.uuid;
        let name = p.identity.name.clone();
        server.0.services.telemetry.network().record_tcp_sample(
            uuid,
            &name,
            beichen_telemetry::TcpInfoSample {
                rtt_us: sample.rtt_us,
                rttvar_us: sample.rttvar_us,
                min_rtt_us: sample.min_rtt_us,
                total_retrans: sample.total_retrans,
                lost: sample.lost,
                retrans: sample.retrans,
                ..Default::default()
            },
        );
    }
    sync_guest_net_telemetry(server, eid);
}

/// Process an HMAC-SHA256-authenticated `beichen:client_meta` frame from the proxy
/// carrying the real client protocol version and Bedrock flag for multi-version
/// physics tolerances (`1.20–26.3` / Geyser).
pub fn on_client_meta_payload(server: &mut Server, eid: i32, payload: &[u8]) {
    if server.0.services.anticheat.tcp_info_secret.is_empty() {
        return;
    }
    let Some(meta) =
        beichen_net::decode_and_verify_client_meta(payload, &server.0.services.anticheat.tcp_info_secret)
    else {
        tracing::debug!("dropped unauthenticated beichen:client_meta payload from eid={eid}");
        return;
    };
    let pid = PlayerId(eid as u64);
    // A Java (non-Bedrock) meta frame must never downgrade an already-established
    // Bedrock profile (native Bedrock listener, or an authenticated Geyser
    // attestation on this connection): platform cannot change mid-connection,
    // and silently replacing the Bedrock tier with a Java one would both loosen
    // the wrong invariants and reset movement confidence. Genuine Bedrock
    // senders attest `is_bedrock = true`, which still applies below.
    if !meta.is_bedrock
        && server.0.services.anticheat.engine.player_version(pid).tier == ClientPhysicsTier::Bedrock
    {
        tracing::debug!(
            "ignored Java beichen:client_meta downgrade for eid={eid} (Bedrock profile preserved)"
        );
        return;
    }
    if let Some(p) = server.0.players.players.get_mut(&eid) {
        p.edge_client_meta = Some(meta);
    }
    let profile = ClientVersionProfile::from_client(
        meta.protocol_version,
        mc_data::PROTOCOL_VERSION,
        meta.is_bedrock,
    );
    server
        .0
        .services
        .anticheat
        .engine
        .set_player_version(pid, profile);
}

/// Handle a `ServerboundPlay::KeepAlive` RTT answer against edge kernel `TCP_INFO` (`PingSpoof`).
pub fn on_keepalive_pong(server: &mut Server, eid: i32, latency_ms: i32) {
    if !server.0.services.anticheat.engine.config.enabled || latency_ms < 0 {
        return;
    }
    let Some((player_name, uuid, tcp)) = server.0
        .players.players
        .get(&eid)
        .map(|p| (p.identity.name.clone(), p.identity.uuid, player_tcp_telemetry(p)))
    else {
        return;
    };
    let ts_us = server.0.services.anticheat.now_us();
    let pid = PlayerId(eid as u64);
    let pong_rtt_us = (latency_ms as u64).saturating_mul(1_000);
    if let Some(ev) = server.0
        .services.anticheat
        .engine
        .on_pong(pid, pong_rtt_us, tcp, server.0.core.tick_count, ts_us)
    {
        dispatch_events(server, eid, uuid, &player_name, &[ev], ts_us);
    }
    sync_guest_net_telemetry(server, eid);
}

/// Send a monotonic `ClientboundPing(tx_id)` transaction barrier to `eid` and return `Some(tx_id)`.
fn send_ac_ping(server: &mut Server, eid: i32) -> Option<i32> {
    let tick = server.0.core.tick_count;
    let p = server.0.players.players.get_mut(&eid)?;
    p.ac_ping_seq = p.ac_ping_seq.wrapping_add(1);
    if p.ac_ping_seq == 0 {
        p.ac_ping_seq = 1;
    }
    let tx_id = p.ac_ping_seq;
    if p.ac_pending_pings.len() >= 32 {
        p.ac_pending_pings.pop_front();
    }
    p.ac_pending_pings.push_back((tx_id, tick));
    p.conn.send(wp::Ping::ID, &wp::Ping { id: tx_id });
    Some(tx_id)
}

/// Process a `ServerboundPlay::Pong(tx_id)` transaction barrier acknowledgement.
pub fn on_player_pong(server: &mut Server, eid: i32, tx_id: i32) {
    let matched = if let Some(p) = server.0.players.players.get_mut(&eid) {
        if let Some(idx) = p.ac_pending_pings.iter().position(|&(id, _)| id == tx_id) {
            for _ in 0..=idx {
                p.ac_pending_pings.pop_front();
            }
            true
        } else {
            false
        }
    } else {
        false
    };
    if matched {
        let tick = server.0.core.tick_count;
        server.0
            .services.anticheat
            .engine
            .ack_transaction(PlayerId(eid as u64), tx_id, tick);
    }
}

/// Inform movement verifier of an authoritative server teleport.
pub fn on_player_teleport(server: &mut Server, eid: i32, pos: Vec3) {
    server.0
        .services.anticheat
        .engine
        .push_teleport(PlayerId(eid as u64), pos);
}

/// Confirm a server teleport when `ServerboundAcceptTeleportation` arrives.
pub fn on_player_teleport_ack(server: &mut Server, eid: i32, pos: Vec3) {
    let Some((level, pose, scale)) = server
        .0
        .players
        .players
        .get(&eid)
        .map(|p| (p.level, p.pose, p.scale()))
    else {
        return;
    };
    let half = pose_half_extents_scaled(pose, scale);
    let box_at = player_aabb(pos, half);
    let getter = PhysicsWorld {
        world: &server.0.worlds.levels[level.0 as usize].world,
    };
    let (_, down_flags) = mc_physics::collide(
        box_at,
        Vec3::new(0.0, -0.05, 0.0),
        0.0,
        false,
        &getter,
        &[],
        Some(mc_physics::EntityCtx::moving(pos.y, false)),
    );
    server.0
        .services.anticheat
        .engine
        .ack_teleport(PlayerId(eid as u64), pos, down_flags.on_ground);
}

/// Note an active attached firework rocket boost on an Elytra-gliding player.
pub fn on_player_firework_boost(server: &mut Server, eid: i32) {
    server.0
        .services.anticheat
        .engine
        .record_firework_boost(PlayerId(eid as u64), 4);
}

/// Note a canceled/rolled-back Elytra firework rocket or mid-flight glide cancel
/// (Bedrock 6-tick rollback grace).
pub fn on_firework_cancel(server: &mut Server, eid: i32) {
    server.0
        .services.anticheat
        .engine
        .record_firework_cancel(PlayerId(eid as u64), 6);
}

/// Record a Riptide trident spin-attack launch (20-tick Bedrock movement grace).
pub fn on_riptide_launch(server: &mut Server, eid: i32) {
    server.0
        .services.anticheat
        .engine
        .record_riptide_launch(PlayerId(eid as u64));
}

/// Record a server Wind Charge impulse for Bedrock vertical/horizontal envelope tracking.
pub fn on_wind_charge_impulse(server: &mut Server, eid: i32, vel: Vec3) {
    let tick = server.0.core.tick_count;
    server.0
        .services.anticheat
        .engine
        .record_wind_charge_impulse(PlayerId(eid as u64), vel, tick);
}

/// Notify anticheat of a dimension change (resets anchor + arms Bedrock 5-tick abstention).
pub fn on_dimension_change(server: &mut Server, eid: i32, spawn_pos: Vec3, on_ground: bool) {
    server.0
        .services.anticheat
        .engine
        .notify_dimension_change(PlayerId(eid as u64), spawn_pos, on_ground);
}

/// Notify anticheat of a gamemode change (arms Bedrock 5-tick abstention).
pub fn on_gamemode_change(server: &mut Server, eid: i32) {
    server.0
        .services.anticheat
        .engine
        .notify_gamemode_change(PlayerId(eid as u64));
}

/// Notify anticheat of a mount/dismount transition (arms Bedrock 5-tick abstention).
pub fn on_mount_change(server: &mut Server, eid: i32) {
    server.0
        .services.anticheat
        .engine
        .notify_mount_change(PlayerId(eid as u64));
}

/// Inform movement verifier of an authoritative server velocity / knockback impulse,
/// pinning it with a monotonic `ClientboundPing` transaction barrier when active.
pub fn on_player_velocity(server: &mut Server, eid: i32, vel: Vec3) {
    let tick = server.0.core.tick_count;
    let is_bedrock = server
        .0
        .players
        .players
        .get(&eid)
        .is_some_and(|p| p.conn.is_bedrock());
    let tx_id = if server.0.services.anticheat.engine.config.enabled && !is_bedrock {
        send_ac_ping(server, eid)
    } else {
        None
    };
    server.0
        .services.anticheat
        .engine
        .push_velocity_tx(PlayerId(eid as u64), vel, tick, tx_id);
}

/// Inform movement verifier of an additive explosion knockback delta (`ClientboundExplodePacket`,
/// `MH-053` / `MH-037`), pinned by a monotonic `ClientboundPing` transaction barrier for Java
/// and routed through Bedrock's Wind Charge / explosion impulse envelope for Bedrock clients.
pub fn on_player_explosion_velocity(server: &mut Server, eid: i32, vel: Vec3) {
    let tick = server.0.core.tick_count;
    let is_bedrock = server
        .0
        .players
        .players
        .get(&eid)
        .is_some_and(|p| p.conn.is_bedrock());
    if is_bedrock {
        server.0
            .services.anticheat
            .engine
            .record_wind_charge_impulse(PlayerId(eid as u64), vel, tick);
    } else {
        let tx_id = if server.0.services.anticheat.engine.config.enabled {
            send_ac_ping(server, eid)
        } else {
            None
        };
        server.0
            .services.anticheat
            .engine
            .push_explosion_velocity_tx(PlayerId(eid as u64), vel, tick, tx_id);
    }
    record_acoustic(server, eid, ImpulseKind::Explosion);
}

/// Record an acoustic / combat impulse for native Anti-ESP reveal hysteresis.
pub fn record_acoustic(server: &mut Server, eid: i32, kind: ImpulseKind) {
    if !server.0.services.anticheat.engine.config.enabled || !server.0.services.anticheat.engine.config.antiesp.enabled {
        return;
    }
    let Some(pos) = server.0.players.players.get(&eid).map(|p| p.pos) else {
        return;
    };
    let tick = server.0.core.tick_count;
    server.0
        .services.anticheat
        .engine
        .record_acoustic_impulse(PlayerId(eid as u64), pos, kind, tick);
}

/// Compute `ViewerRelation` (Spectator / Teammate / Enemy) for native Anti-ESP.
fn viewer_relation(server: &Server, viewer: &Player, target: &Player) -> ViewerRelation {
    if viewer.gamemode == player::GAMEMODE_SPECTATOR {
        return ViewerRelation::Spectator;
    }
    let vt = server.0.players.scoreboard.team_of(&viewer.identity.name);
    let tt = server.0.players.scoreboard.team_of(&target.identity.name);
    if vt.is_some() && vt == tt {
        return ViewerRelation::Teammate;
    }
    ViewerRelation::Enemy
}

/// Fast O(1) check (no raycast) returning `(redact_health, redact_equipment)` for live
/// `SetEntityData` / `SetEquipment` fan-out from `target_eid` to `viewer_eid`.
pub fn viewer_gets_redacted(server: &Server, viewer_eid: i32, target_eid: i32) -> (bool, bool) {
    let cfg = &server.0.services.anticheat.engine.config;
    if viewer_eid == target_eid || !cfg.enabled || !cfg.antiesp.enabled {
        return (false, false);
    }
    let (Some(v), Some(t)) = (server.0.players.players.get(&viewer_eid), server.0.players.players.get(&target_eid)) else {
        return (false, false);
    };
    if matches!(viewer_relation(server, v, t), ViewerRelation::Enemy) {
        (cfg.antiesp.redact_enemy_health, cfg.antiesp.redact_enemy_equipment)
    } else {
        (false, false)
    }
}

/// Evaluate native LOS + acoustic Anti-ESP visibility for a `(viewer_eid, target_eid)` player pair.
pub fn check_player_visibility(
    server: &mut Server,
    viewer_eid: i32,
    target_eid: i32,
) -> VisibilityDecision {
    if viewer_eid == target_eid
        || !server.0.services.anticheat.engine.config.enabled
        || !server.0.services.anticheat.engine.config.antiesp.enabled
    {
        return VisibilityDecision::Visible {
            redact_equipment: false,
            redact_health: false,
        };
    }
    let (Some(v), Some(t)) = (server.0.players.players.get(&viewer_eid), server.0.players.players.get(&target_eid)) else {
        return VisibilityDecision::Visible {
            redact_equipment: false,
            redact_health: false,
        };
    };
    if v.level != t.level {
        return VisibilityDecision::Hidden;
    }
    let relation = viewer_relation(server, v, t);
    let level = v.level;
    let viewer = ViewerInfo {
        id: PlayerId(viewer_eid as u64),
        eye: Vec3::new(v.pos.x, v.pos.y + v.eye_height(), v.pos.z),
        relation,
    };
    let target = TargetInfo {
        id: PlayerId(target_eid as u64),
        aabb: player_aabb(t.pos, pose_half_extents_scaled(t.pose, t.scale())),
    };
    let tick = server.0.core.tick_count;
    let getter = PhysicsWorld {
        world: &server.0.worlds.levels[level.0 as usize].world,
    };
    server.0
        .services.anticheat
        .engine
        .check_visibility(viewer, target, &getter, tick)
}

/// Apply Anti-ESP health/absorption metadata redaction to an enemy player's metadata items.
pub fn redact_player_metadata(items: &mut Vec<DataItem>, decision: VisibilityDecision) {
    let VisibilityDecision::Visible { redact_health: true, .. } = decision else {
        return;
    };
    for item in items.iter_mut() {
        if item.index == beichen_player::meta::HEALTH {
            item.value = DataValue::Float(20.0);
        } else if item.index == beichen_player::meta::ABSORPTION {
            item.value = DataValue::Float(0.0);
        }
    }
}

/// Apply Anti-ESP equipment redaction (hide offhand totem/gapple, strip armor enchant glint/durability/trims).
pub fn redact_equipment_entries(entries: &mut Vec<wp::EquipmentEntry>, decision: VisibilityDecision) {
    let VisibilityDecision::Visible {
        redact_equipment: true,
        ..
    } = decision
    else {
        return;
    };
    entries.retain(|e| e.slot != EquipmentSlot::OffHand);
    for entry in entries.iter_mut() {
        if matches!(
            entry.slot,
            EquipmentSlot::Feet | EquipmentSlot::Legs | EquipmentSlot::Chest | EquipmentSlot::Head
        ) {
            if let Some(stack) = &entry.stack.0 {
                // Keep only base item identity (no enchantments/damage/trims) so armor tier remains visible.
                entry.stack = Slot(Some(ItemStack {
                    item: stack.item,
                    count: 1,
                    patch: Default::default(),
                }));
            }
        }
    }
}

/// Record end-of-tick bounding boxes (pose-accurate) into the 40-tick lag-comp ring buffer,
/// update strafe-reversal tracking, expire client-only decoys, and flush batched combat samples.
pub fn record_tick_poses(server: &mut Server) {
    if !server.0.services.anticheat.engine.config.enabled || server.0.players.players.is_empty() {
        return;
    }
    let tick = server.0.core.tick_count;
    for (&eid, p) in &server.0.players.players {
        let half = pose_half_extents_scaled(p.pose, p.scale());
        let aabb = player_aabb(p.pos, half);
        server.0
            .services.anticheat
            .engine
            .record_entity_pose(EntityId(eid), tick, aabb);

        // Update strafe-reversal tracker for combat telemetry.
        let track = server.0
            .services.anticheat
            .target_motion
            .entry(eid)
            .or_insert(TargetMotionTrack {
                last_pos: p.pos,
                last_heading_deg: None,
                last_reversal_tick: None,
                last_strafe_delta_deg: 0.0,
            });
        let dx = p.pos.x - track.last_pos.x;
        let dz = p.pos.z - track.last_pos.z;
        track.last_pos = p.pos;
        if dx * dx + dz * dz > 0.0025 {
            let heading = dz.atan2(dx).to_degrees() as f32;
            if let Some(prev_h) = track.last_heading_deg {
                let mut diff = (heading - prev_h) % 360.0;
                if diff > 180.0 {
                    diff -= 360.0;
                } else if diff < -180.0 {
                    diff += 360.0;
                }
                track.last_strafe_delta_deg = diff;
                if diff.abs() >= 35.0 {
                    track.last_reversal_tick = Some(tick);
                }
            }
            track.last_heading_deg = Some(heading);
        }
    }
    // DM2 + FM7: only record lag-comp poses for mobs within 16 blocks of at least one
    // online player, reusing thread-local scratch buffers so every tick allocates zero Vecs/sets.
    thread_local! {
        static PLAYER_BOXES: std::cell::RefCell<Vec<(beichen_world::LevelId, Aabb)>> =
            const { std::cell::RefCell::new(Vec::new()) };
        static RECORDED_MOBS: std::cell::RefCell<rustc_hash::FxHashSet<i32>> =
            std::cell::RefCell::new(rustc_hash::FxHashSet::default());
        static NEARBY_EIDS: std::cell::RefCell<Vec<i32>> =
            const { std::cell::RefCell::new(Vec::new()) };
        static EXPIRED_DECOYS: std::cell::RefCell<Vec<(i32, u32, i32)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    PLAYER_BOXES.with(|pb_cell| {
        RECORDED_MOBS.with(|rm_cell| {
            NEARBY_EIDS.with(|ne_cell| {
                let mut player_boxes = pb_cell.borrow_mut();
                let mut recorded_mobs = rm_cell.borrow_mut();
                let mut nearby = ne_cell.borrow_mut();
                player_boxes.clear();
                recorded_mobs.clear();
                for p in server.0.players.players.values() {
                    player_boxes.push((
                        p.level,
                        Aabb::new(
                            p.pos.x - 16.0,
                            p.pos.y - 16.0,
                            p.pos.z - 16.0,
                            p.pos.x + 16.0,
                            p.pos.y + 16.0,
                            p.pos.z + 16.0,
                        ),
                    ));
                }
                for &(lvl_id, area) in player_boxes.iter() {
                    let entities = &mut server.0.worlds.levels[lvl_id.0 as usize].entities;
                    if entities.is_empty() {
                        continue;
                    }
                    nearby.clear();
                    entities.nearby_entity_eids(area, &mut nearby);
                    for &eid in nearby.iter() {
                        if !recorded_mobs.insert(eid) {
                            continue;
                        }
                        let Some(ent) = entities.get(eid) else {
                            continue;
                        };
                        if ent.removed {
                            continue;
                        }
                        if !ent.kind.is_mob() && ent.kind != crate::entity::store::EntityKind::EnderDragon {
                            continue;
                        }
                        let half = mc_physics::Kinematics::default_half_extents(ent.kind.type_name());
                        let (hw, h) = if ent.kind == crate::entity::store::EntityKind::EnderDragon {
                            (8.0, 8.0)
                        } else {
                            (half.x.max(0.3), (half.y * 2.0).max(0.6))
                        };
                        let aabb = Aabb::new(
                            ent.pos.x - hw,
                            ent.pos.y,
                            ent.pos.z - hw,
                            ent.pos.x + hw,
                            ent.pos.y + h,
                            ent.pos.z + hw,
                        );
                        server
                            .0
                            .services
                            .anticheat
                            .engine
                            .record_entity_pose(EntityId(ent.eid), tick, aabb);
                    }
                }
                if nearby.capacity() > 1024 {
                    nearby.clear();
                    nearby.shrink_to(256);
                }
                if player_boxes.capacity() > 512 {
                    player_boxes.clear();
                    player_boxes.shrink_to(128);
                }
                if recorded_mobs.capacity() > 1024 {
                    recorded_mobs.clear();
                    recorded_mobs.shrink_to(256);
                }
            });
        });
    });
    if tick % 40 == 0 {
        server
            .0
            .services
            .anticheat
            .engine
            .prune_stale_entities(tick, 45);
    }

    // Expire client-only decoys cleanly.
    if !server.0.services.anticheat.decoys.is_empty() {
        EXPIRED_DECOYS.with(|ed_cell| {
            let mut expired = ed_cell.borrow_mut();
            expired.clear();
            for (&(viewer_eid, decoy_id), d) in &server.0.services.anticheat.decoys {
                if tick >= d.expires_tick {
                    expired.push((viewer_eid, decoy_id, d.synthetic_eid));
                }
            }
            for &(viewer_eid, decoy_id, synth_eid) in expired.iter() {
                server.0.services.anticheat.decoys.remove(&(viewer_eid, decoy_id));
                server.0.services.anticheat.decoy_by_eid.remove(&(viewer_eid, synth_eid));
                if let Some(p) = server.0.players.players.get(&viewer_eid) {
                    p.conn.send(
                        wp::RemoveEntities::ID,
                        &wp::RemoveEntities {
                            entity_ids: vec![synth_eid],
                        },
                    );
                }
            }
            expired.clear();
        });
    }

    // Flush batched combat samples to the guest sink periodically (never per-tick unbatched).
    if !server.0.services.anticheat.combat_batch.is_empty()
        && (tick.saturating_sub(server.0.services.anticheat.last_combat_flush_tick) >= COMBAT_BATCH_FLUSH_TICKS
            || server.0.services.anticheat.combat_batch.len() >= COMBAT_BATCH_MAX)
    {
        flush_combat_batch_to_guest(server);
    }
}

fn player_tcp_telemetry(p: &Player) -> Option<TcpTelemetry> {
    let e = p.edge_tcp_telemetry?;
    Some(TcpTelemetry {
        rtt_us: e.rtt_us,
        rttvar_us: e.rttvar_us,
        total_retrans: e.total_retrans,
        last_ack_age_us: (e.last_ack_age_us != u32::MAX).then_some(u64::from(e.last_ack_age_us)),
    })
}

fn sync_guest_net_telemetry(server: &mut Server, eid: i32) {
    if server.0.services.anticheat.guest.is_none() {
        return;
    }
    let Some((uuid, tel)) = server.0.players.players.get(&eid).map(|p| {
        let e = p.edge_tcp_telemetry;
        let pong_rtt_us = (p.keepalive.latency.max(0) as u32).saturating_mul(1_000);
        (
            p.identity.uuid.to_string(),
            AcNetTelemetry {
                kernel_rtt_us: e.map(|x| x.rtt_us),
                kernel_min_rtt_us: e.map(|x| x.min_rtt_us),
                kernel_rttvar_us: e.map(|x| x.rttvar_us),
                kernel_total_retrans: e.map_or(0, |x| x.total_retrans),
                kernel_last_ack_age_us: e.and_then(|x| {
                    (x.last_ack_age_us != u32::MAX).then_some(x.last_ack_age_us)
                }),
                pong_rtt_us,
                client_brand: p.brand.clone(),
            },
        )
    }) else {
        return;
    };
    if let Some(guest) = server.0.services.anticheat.guest.as_deref_mut() {
        guest.set_net_telemetry(uuid, tel);
    }
}

#[inline]
fn is_ac_modeled_speed_modifier(id: &str) -> bool {
    let bare = id.strip_prefix("minecraft:").unwrap_or(id);
    matches!(bare, "sprinting" | "effect.speed" | "effect.slowness")
}

#[inline]
fn effect_level_by_id(p: &Player, id: u16) -> u8 {
    p.effects
        .get(&id)
        .map(|inst| (inst.amplifier.max(0) as u8).saturating_add(1))
        .unwrap_or(0)
}

struct AcEffectIds {
    speed: u16,
    slowness: u16,
    jump_boost: u16,
    levitation: u16,
    slow_falling: u16,
    dolphins_grace: u16,
    weaving: u16,
}

#[inline]
fn ac_effect_ids() -> &'static AcEffectIds {
    static IDS: std::sync::OnceLock<AcEffectIds> = std::sync::OnceLock::new();
    IDS.get_or_init(|| AcEffectIds {
        speed: crate::gameplay::health::effect_id("minecraft:speed"),
        slowness: crate::gameplay::health::effect_id("minecraft:slowness"),
        jump_boost: crate::gameplay::health::effect_id("minecraft:jump_boost"),
        levitation: crate::gameplay::health::effect_id("minecraft:levitation"),
        slow_falling: crate::gameplay::health::effect_id("minecraft:slow_falling"),
        dolphins_grace: crate::gameplay::health::effect_id("minecraft:dolphins_grace"),
        weaving: crate::gameplay::health::effect_id("minecraft:weaving"),
    })
}

fn pose_half_extents_scaled(pose: i32, scale: f64) -> Vec3 {
    let base = pose_half_extents(pose);
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(player::MIN_SCALE, player::MAX_SCALE)
    } else {
        1.0
    };
    Vec3::new(base.x * s, base.y * s, base.z * s)
}

fn pose_half_extents(pose: i32) -> Vec3 {
    match pose {
        player::pose::CROUCHING => Vec3::new(0.3, 0.75, 0.3),
        player::pose::SWIMMING | player::pose::SPIN_ATTACK | player::pose::FALL_FLYING => {
            Vec3::new(0.3, 0.3, 0.3)
        }
        player::pose::SLEEPING => Vec3::new(0.1, 0.1, 0.1),
        _ => Vec3::new(0.3, 0.9, 0.3),
    }
}

/// Declared-input source for the exact-input path. `None` until a REAL
/// on-foot `ServerboundPlayerInput` arrived (`p.declared_input` gated by
/// `has_seen_player_input` so pre-1.21.2 translated clients that only emit
/// vehicle steering never poison on-foot movement): passing a fabricated
/// all-zero input before that made the engine expect no movement at all from
/// a legitimately moving player. Sprint commands never write `p.declared_input`
/// (they write `input_sprint`, the actual sprinting state), so the declared
/// sprint key cannot be overwritten by `START_SPRINTING`/`STOP_SPRINTING`.
/// Bedrock has no `PlayerInput` packet: its per-tick `PlayerAuthInput` live
/// flags are the first real input (the engine strips them for the Bedrock tier).
fn declared_input_of(p: &Player, has_seen_on_foot_input: bool) -> Option<DeclaredInput> {
    if has_seen_on_foot_input
        && let Some(d) = p.declared_input
    {
        return Some(DeclaredInput {
            forward: d.forward,
            backward: d.backward,
            left: d.left,
            right: d.right,
            jump: d.jump,
            shift: d.shift,
            sprint: d.sprint,
        });
    }
    if p.conn.is_bedrock() {
        return Some(DeclaredInput {
            forward: p.input_forward,
            backward: p.input_backward,
            left: p.input_left,
            right: p.input_right,
            jump: p.input_jump,
            shift: p.input_shift,
            sprint: p.input_sprint,
        });
    }
    None
}

/// Resolve `minecraft:use_effects` (`speed_multiplier`, `can_sprint`) for an actively used stack,
/// honoring per-stack `DataComponent::UseEffects` overrides before falling back to item defaults
/// and vanilla `(0.2, false)`.
fn item_use_effects(stack: &ItemStack) -> (f32, bool) {
    if let Some(mc_protocol::item::DataComponent::UseEffects {
        can_sprint,
        speed_multiplier,
        ..
    }) = stack.patch.get(mc_data::components::USE_EFFECTS)
    {
        return (speed_multiplier.clamp(0.0, 1.0), *can_sprint);
    }
    if stack.patch.removed().contains(&mc_data::components::USE_EFFECTS) {
        return (0.2, false);
    }
    if let Some(mc_nbt::Tag::Compound(c)) = beichen_menu::defaults::for_item(stack.item)
        .patch
        .get("minecraft:use_effects")
    {
        let ue = mc_rules::consumables::parse_use_effects(c);
        return (ue.speed_multiplier.clamp(0.0, 1.0), ue.can_sprint);
    }
    (0.2, false)
}

/// Capture `(using_item, speed_multiplier, can_sprint)` for a movement packet snapshot.
pub(crate) fn snapshot_use_item(p: &Player) -> (bool, f32, bool) {
    let hand_slot = if p.use_item_hand == 1 {
        45
    } else {
        36 + (p.inventory.selected as usize).min(8)
    };
    let held_item = p
        .inventory
        .slots
        .get(hand_slot)
        .and_then(|s| s.0.as_ref())
        .map(|s| s.item);
    match p.use_item_stack.as_ref() {
        Some(s)
            if p.use_item_duration > 0
                && held_item == Some(s.item)
                && s.item.name() != "minecraft:ender_eye"
                && !crate::gameplay::spear::is_kinetic_weapon(s) =>
        {
            let (mult, can_sprint) = item_use_effects(s);
            if mult >= 0.999 && can_sprint {
                (false, 1.0, true)
            } else {
                (true, mult, can_sprint)
            }
        }
        _ => (false, 0.2, false),
    }
}

fn build_player_context(
    p: &mut Player,
    pose_id: i32,
    extra_boxes: Vec<Aabb>,
    has_seen_player_input: bool,
    declared_input_snap: Option<player::movement::PlayerDeclaredInput>,
    use_item_snap: (bool, f32, bool),
) -> PlayerContext {
    let may_fly = p
        .may_fly
        .unwrap_or(p.gamemode == player::GAMEMODE_CREATIVE || p.gamemode == player::GAMEMODE_SPECTATOR);
    let fall_flying = crate::gameplay::glide::player_is_fall_flying(p);
    // Prefer kernel RTT when present; before first KeepAlive completes assume 100ms (2 ticks).
    let rtt_ticks = if let Some(edge) = p.edge_tcp_telemetry {
        (edge.rtt_us / 50_000).max(1)
    } else if p.keepalive.latency <= 0 {
        2
    } else {
        (p.keepalive.latency as u32) / 50
    };
    let depth_strider = (p.attributes.value("water_movement_efficiency") * 3.0)
        .round()
        .clamp(0.0, 3.0) as u8;
    let swift_sneak = ((p.attributes.value("sneaking_speed") - 0.3) / 0.15)
        .round()
        .clamp(0.0, 5.0) as u8;
    let step_height = {
        let sh = p.attributes.value("step_height") as f32;
        if sh.is_finite() && sh >= 0.0 { sh } else { 0.6 }
    };
    // Only items that actually slow or restrict movement count for NoSlow
    // (excludes 0-duration items like ender_eye, kinetic weapons like spears, items with
    // `use_effects { speed_multiplier: 1.0, can_sprint: true }`, and stale `use_item_stack`
    // entries whose hand slot was already cleared/replaced by a plugin).
    let (using_item, use_item_speed_multiplier, use_item_can_sprint) = use_item_snap;
    let entity_push = p.expected_dist.x.abs() > 1.0e-6 || p.expected_dist.z.abs() > 1.0e-6;
    // Protocol 775 `ServerboundPlayerInput` only after a real on-foot input
    // packet (see `declared_input_of`); `None` keeps the engine on its grid
    // search so pre-1.21.2 translated clients never get an all-false input.
    let declared_input = if has_seen_player_input {
        declared_input_snap.map(|d| DeclaredInput {
            forward: d.forward,
            backward: d.backward,
            left: d.left,
            right: d.right,
            jump: d.jump,
            shift: d.shift,
            sprint: d.sprint,
        })
    } else if p.conn.is_bedrock() {
        declared_input_of(p, false)
    } else {
        None
    };
    let base_speed = {
        let bs = match p.attributes.get("movement_speed") {
            Some(inst) => {
                let mut base = inst.base_value();
                let mut add_mul_base = 0.0;
                let mut mul_total = 1.0;
                for m in inst.modifiers() {
                    if is_ac_modeled_speed_modifier(&m.id) {
                        continue;
                    }
                    match m.operation {
                        mc_rules::attributes::ModifierOp::AddValue => base += m.amount,
                        mc_rules::attributes::ModifierOp::AddMultipliedBase => {
                            add_mul_base += m.amount;
                        }
                        mc_rules::attributes::ModifierOp::AddMultipliedTotal => {
                            mul_total *= 1.0 + m.amount;
                        }
                    }
                }
                ((base + base * add_mul_base) * mul_total) as f32
            }
            None => p.attributes.base_value("movement_speed") as f32,
        };
        if bs > 0.0 && bs.is_finite() { bs } else { 0.1 }
    };
    let gravity = {
        let g = p.attributes.value("gravity");
        if g.is_finite() && g >= 0.0 { g } else { 0.08 }
    };
    let jump_strength = {
        let j = p.attributes.value("jump_strength");
        if j.is_finite() && j >= 0.0 { j } else { 0.42 }
    };
    let (speed_level, slowness_level, jump_boost_level, levitation_level, slow_falling, dolphins_grace, weaving) =
        if p.effects.is_empty() {
            (0, 0, 0, 0, false, false, false)
        } else {
            let ids = ac_effect_ids();
            (
                effect_level_by_id(p, ids.speed),
                effect_level_by_id(p, ids.slowness),
                effect_level_by_id(p, ids.jump_boost),
                effect_level_by_id(p, ids.levitation),
                effect_level_by_id(p, ids.slow_falling) > 0,
                effect_level_by_id(p, ids.dolphins_grace) > 0,
                effect_level_by_id(p, ids.weaving) > 0,
            )
        };
    PlayerContext {
        base_speed,
        speed_level,
        slowness_level,
        jump_boost_level,
        levitation_level,
        slow_falling,
        dolphins_grace,
        weaving,
        depth_strider,
        swift_sneak,
        using_item,
        use_item_speed_multiplier,
        use_item_can_sprint,
        may_fly,
        flying: p.is_flying || p.gamemode == player::GAMEMODE_SPECTATOR,
        spectator: p.gamemode == player::GAMEMODE_SPECTATOR || p.dead,
        fly_speed: p.fly_speed,
        fall_flying,
        in_vehicle: p.vehicle.is_some(),
        entity_push,
        step_height,
        // The trial pose the server validated this move with, not the
        // last synced pose: a crawl/swim transition must predict with
        // the box that actually moved.
        half_extents: pose_half_extents_scaled(pose_id, p.scale()),
        extra_boxes,
        rtt_ticks,
        declared_input,
        // Riptide spin-attack grace window (engine keys its post-impulse
        // abstention off the 0 -> positive edge).
        riptide_ticks: p.auto_spin_attack_ticks.max(0) as u32,
        // Authoritative level index: the engine abstains one tick on a
        // 0 -> N dimension change instead of flagging the transition.
        dimension_id: p.level.0 as i32,
        gravity,
        jump_strength,
        swimming: p.pose == player::pose::SWIMMING
            || (p.shared_flag_bits & player::shared_flags::SWIMMING) != 0,
        can_walk_on_powder_snow: player::can_walk_on_powder_snow(p),
        ..PlayerContext::default()
    }
}

/// Movement-check world adapter: the `CachedWorld4x4` hot path for
/// resident chunks, with lossless [`beichen_world::World::block_state`]
/// semantics on a hot miss. The fallback covers frozen (cold-tier)
/// chunks, unloaded chunks, and outside-build-height positions exactly
/// like `World::block_state` (and the `PhysicsWorld` getter built on
/// it); hot hits never allocate. The underlying cached reader keeps
/// its hot-only semantics for movement physics — only this anticheat
/// adapter resolves the cold tier.
struct AnticheatMovementWorld<'a> {
    cached: beichen_world::state::CachedWorld4x4<'a>,
}

impl<'a> AnticheatMovementWorld<'a> {
    #[inline]
    fn new(world: &'a beichen_world::World) -> Self {
        Self {
            cached: beichen_world::state::CachedWorld4x4::new(world),
        }
    }
}

impl BlockGetter for AnticheatMovementWorld<'_> {
    #[inline]
    fn block_state(&self, pos: BlockPos) -> BlockState {
        if let Some(state) = self.cached.hot_block_state(pos) {
            return state;
        }
        self.cached.world().block_state(pos)
    }

    #[inline]
    fn moving_piston_shapes(&self, pos: BlockPos) -> Option<Vec<Aabb>> {
        <beichen_world::state::CachedWorld4x4<'_> as BlockGetter>::moving_piston_shapes(
            &self.cached, pos,
        )
    }

    #[inline]
    fn has_moving_pistons(&self) -> bool {
        <beichen_world::state::CachedWorld4x4<'_> as BlockGetter>::has_moving_pistons(&self.cached)
    }

    #[inline]
    fn collision_border(&self) -> Option<mc_physics::BorderBox> {
        <beichen_world::state::CachedWorld4x4<'_> as BlockGetter>::collision_border(&self.cached)
    }
}

/// Submit one accepted movement packet to the anticheat, synchronized to
/// client-tick boundaries. Modern Java clients (they send
/// `ClientTickEnd`) buffer their positional move until that boundary —
/// one engine feed per client tick, with the tick's `PlayerInput`
/// transitions already applied — except when the engine may set back
/// this player right now (`may_setback`, per-check gating), where
/// positional moves evaluate immediately so no setback (or movement
/// plugin effect gated on it) is ever delayed. Legacy and Bedrock
/// clients evaluate immediately, as before. Status-only packets are
/// dropped here; rotation/status-only packets never advance movement
/// prediction (see `evaluate_pending_move` gating). Returns
/// `Some(setback_pos)` ONLY in `Mode::Mitigate` when a movement
/// setback fires.
pub fn submit_move(
    server: &mut Server,
    eid: i32,
    mv: player::movement::AcPendingMove,
) -> Option<Vec3> {
    if !server.0.services.anticheat.engine.config.enabled {
        return None;
    }
    let modern = server
        .0
        .players
        .players
        .get(&eid)
        .map(|p| p.ac_seen_client_tick_end && !p.conn.is_bedrock())?;
    // Per-check mitigation gating: deferral is only safe when no check
    // for this player may set back right now.
    let may_setback = server
        .0
        .services
        .anticheat
        .engine
        .may_setback(PlayerId(eid as u64));
    let defer = player::movement::ac_should_defer_positional(modern, may_setback);

    // Status-only packets carry neither position nor rotation: nothing
    // to buffer, nothing to feed, and they never flush a buffered
    // positional move (ancillary packet within the same client tick).
    if !mv.has_pos && !mv.has_rot {
        return None;
    }
    // Rotation-only arriving after a buffered positional move (same
    // client tick): fold the fresh rotation into the pending snapshot
    // and keep the position pending until tick end, so declared keys
    // arriving late within the tick still apply to its evaluation.
    let pending_is_positional = server
        .0
        .players
        .players
        .get(&eid)
        .is_some_and(|p| p.ac_pending_move.as_ref().is_some_and(|pend| pend.has_pos));
    if !mv.has_pos && mv.has_rot && pending_is_positional {
        if let Some(pend) = server
            .0
            .players
            .players
            .get_mut(&eid)
            .and_then(|p| p.ac_pending_move.as_mut())
        {
            pend.y_rot = mv.y_rot;
            pend.x_rot = mv.x_rot;
            pend.has_rot = true;
        }
        return None;
    }
    // A positional arrival flushes any withheld pending from an
    // earlier client tick first, in order — at the latest on this
    // movement packet.
    let stale_setback = if mv.has_pos {
        server
            .0
            .players
            .players
            .get_mut(&eid)
            .and_then(|p| p.take_ac_pending_move())
            .and_then(|stale| evaluate_pending_move(server, eid, stale))
    } else {
        None
    };
    if defer {
        if let Some(p) = server.0.players.players.get_mut(&eid) {
            // Superseded rotation-only pending is dropped unevaluated:
            // one rotation sample per client tick, the latest.
            p.store_ac_pending_move(mv);
        }
        return stale_setback;
    }
    if !mv.has_pos {
        // Immediate rotation evaluation supersedes any buffered
        // rotation-only pending (a positional pending was merged or
        // flushed above, never dropped here).
        if let Some(p) = server.0.players.players.get_mut(&eid) {
            let _ = p.take_ac_pending_move();
        }
    }
    let now_setback = evaluate_pending_move(server, eid, mv);
    now_setback.or(stale_setback)
}

/// Flush the buffered anticheat move at a `ClientTickEnd` boundary.
/// Returns `Some(setback_pos)` ONLY in `Mode::Mitigate`.
pub fn flush_pending_move(server: &mut Server, eid: i32) -> Option<Vec3> {
    let mv = server
        .0
        .players
        .players
        .get_mut(&eid)
        .and_then(|p| p.take_ac_pending_move())?;
    evaluate_pending_move(server, eid, mv)
}

pub use beichen_anticheat::engine::MovementSample;

/// Evaluated movement samples, oldest first, without copying the history ring.
pub fn movement_history(server: &Server, eid: i32) -> Option<&std::collections::VecDeque<MovementSample>> {
    Some(server.0.services.anticheat.engine.player(PlayerId(eid as u64))?.movement_history())
}

/// Evaluate one movement packet snapshot against `beichen-anticheat`.
/// Only a packet that carried a position feeds movement prediction,
/// and only a packet that carried a rotation feeds the rotation
/// check — status-only packets (and the unchanged rotation they used
/// to re-sample) can no longer advance either. The server-tick field
/// and packet timestamp are the packet-time captures, so deferred
/// evaluation preserves knockback timing exactly.
fn evaluate_pending_move(
    server: &mut Server,
    eid: i32,
    mv: player::movement::AcPendingMove,
) -> Option<Vec3> {
    if !server.0.services.anticheat.engine.config.enabled {
        return None;
    }
    let pid = PlayerId(eid as u64);
    let has_seen_input = server.0.services.anticheat.seen_player_input.contains(&pid);
    let (level, uuid, client_move, ctx, tcp, sprint_moved) = {
        let p = server.0.players.players.get_mut(&eid)?;
        // Stale pending — a teleport ack is outstanding or the level
        // switched since capture — never processes.
        if player::movement::ac_pending_is_stale(&mv, p.level, p.awaiting_pos.is_some()) {
            return None;
        }
        if p.gamemode == player::GAMEMODE_SPECTATOR || p.dead {
            if mv.has_pos {
                server
                    .0
                    .services
                    .anticheat
                    .engine
                    .reset_player(pid, mv.pos, mv.on_ground);
            }
            return None;
        }
        let dx = mv.pos.x - mv.prev_pos.x;
        let dz = mv.pos.z - mv.prev_pos.z;
        let sprint_moved = mv.has_pos && mv.sprinting && (dx * dx + dz * dz) > 0.0225;
        let cm = ClientMove {
            pos: mv.pos,
            y_rot: mv.y_rot,
            x_rot: mv.x_rot,
            on_ground: mv.on_ground,
            sprinting: mv.sprinting,
            sneaking: mv.sneaking,
            tick: mv.tick,
        };
        let level = p.level;
        let uuid = p.identity.uuid;
        let tcp = player_tcp_telemetry(p);
        // Full context (attributes, effects, entity boxes) is built
        // ONLY for positional moves — rotation/status-only evaluation
        // must not pay for it. The entity boxes are the snapshot play.rs
        // captured from the accepted move's physics sweep, never a
        // second collider query here.
        let ctx = if mv.has_pos {
            Some(build_player_context(
                p,
                mv.pose_id,
                mv.extra_boxes,
                has_seen_input,
                mv.declared_input,
                mv.use_item,
            ))
        } else {
            None
        };
        (level, uuid, cm, ctx, tcp, sprint_moved)
    };

    if sprint_moved {
        record_acoustic(server, eid, ImpulseKind::FootstepSprint);
    }

    let ts_us = mv.ts_us;
    let mut events = Vec::new();
    if mv.has_pos {
        let mut ctx = ctx.expect("positional moves build a PlayerContext");
        events = {
            // Each input hypothesis reads the same immutable neighborhood. Keep
            // the 4x4 cache local to this packet (with lossless cold-tier fallback)
            // so the next packet sees all intervening world edits.
            let getter = AnticheatMovementWorld::new(
                &server.0.worlds.levels[level.0 as usize].world,
            );
            server
                .0
                .services
                .anticheat
                .engine
                .on_move(pid, &getter, &client_move, &ctx, ts_us, tcp)
        };
        if ctx.extra_boxes.capacity() != 0
            && let Some(p) = server.0.players.players.get_mut(&eid)
            && ctx.extra_boxes.capacity() > p.ac_move_colliders.capacity()
        {
            ctx.extra_boxes.clear();
            p.ac_move_colliders = ctx.extra_boxes;
        }
    }
    if mv.has_rot {
        if let Some(rot_ev) = server
            .0
            .services
            .anticheat
            .engine
            .on_rotation(pid, mv.y_rot, mv.x_rot, mv.tick, ts_us)
        {
            events.push(rot_ev);
        }
    }

    let mut setback = None;
    for ev in &events {
        if let Action::Setback(back) = ev.action {
            setback = Some(back);
        }
    }
    if !events.is_empty() {
        let player_name = server
            .0
            .players
            .players
            .get(&eid)
            .map(|p| p.identity.name.clone())
            .unwrap_or_default();
        dispatch_events(server, eid, uuid, &player_name, &events, ts_us);
    }
    setback
}

/// Evaluate a melee attack packet against `beichen-anticheat` (and decoy hits for WASM guests).
/// Returns `false` when `Action::CancelAttack`, a silent reach clamp, or a decoy hit cancels the hit.
pub fn check_attack(server: &mut Server, attacker_eid: i32, target_eid: i32) -> bool {
    // Intercept attacks on client-only Sentinel decoys before real combat logic runs!
    if let Some(decoy_id) = server.0
        .services.anticheat
        .decoy_by_eid
        .remove(&(attacker_eid, target_eid))
    {
        server.0.services.anticheat.decoys.remove(&(attacker_eid, decoy_id));
        if let Some(p) = server.0.players.players.get(&attacker_eid) {
            let uuid = p.identity.uuid.to_string();
            p.conn.send(
                wp::RemoveEntities::ID,
                &wp::RemoveEntities {
                    entity_ids: vec![target_eid],
                },
            );
            let tick = server.0.core.tick_count;
            if let Some(guest) = server.0.services.anticheat.guest.as_deref_mut() {
                guest.on_decoy_hit(&uuid, decoy_id, tick);
            }
            drain_guest_actions(server);
        }
        return false;
    }

    if !server.0.services.anticheat.engine.config.enabled {
        return true;
    }
    record_acoustic(server, attacker_eid, ImpulseKind::MeleeSwing);

    let (level, player_name, uuid, input, alt_eye, input_flags, kernel_rtt_us) = {
        let Some(p) = server.0.players.players.get(&attacker_eid) else {
            return true;
        };
        let scale = p.scale();
        let eye_h = player::pose_eye_height_scaled(p.pose, scale);
        let alt_eye = if p.input_shift && p.pose == player::pose::STANDING {
            Some(Vec3::new(
                p.pos.x,
                p.pos.y + player::pose_eye_height_scaled(player::pose::CROUCHING, scale),
                p.pos.z,
            ))
        } else if !p.input_shift && p.pose == player::pose::CROUCHING {
            Some(Vec3::new(
                p.pos.x,
                p.pos.y + player::pose_eye_height_scaled(player::pose::STANDING, scale),
                p.pos.z,
            ))
        } else {
            None
        };
        let pong_rtt_us = if p.keepalive.latency <= 0 {
            100_000
        } else {
            (p.keepalive.latency as u64).saturating_mul(1_000)
        };
        // Hard-cap Backtrack by kernel TCP_INFO RTT when available (`min(pong, kernel)`).
        let kernel_rtt_us = p.edge_tcp_telemetry.map(|e| e.rtt_us);
        let rtt_us = match kernel_rtt_us {
            Some(krtt) if krtt > 0 => pong_rtt_us.min(u64::from(krtt).max(20_000)),
            _ => pong_rtt_us,
        };
        let creative = p.gamemode == player::GAMEMODE_CREATIVE;
        let attr_reach = p.attributes.value_now("entity_interaction_range");
        let mut max_reach = if attr_reach.is_finite() && attr_reach > 0.0 {
            Some(attr_reach)
        } else {
            None
        };
        // Respect MC 26.4 piercing weapons (e.g. spears) whose `AttackRange` exceeds base 3.0b.
        if let Some(stack) = p
            .inventory
            .slots
            .get(p.inventory.selected_flat())
            .and_then(|s| s.0.as_ref())
            && crate::gameplay::spear::is_piercing_weapon(stack)
        {
            let defaults = beichen_menu::defaults::for_item(stack.item);
            let comps = mc_rules::spear::SpearComponents::resolve(Some(&defaults.patch), None);
            let range = comps.range_with(attr_reach.max(3.0) as f32);
            let spear_reach =
                f64::from(range.effective_max_range(true, creative)) + f64::from(range.hitbox_margin);
            if spear_reach.is_finite() && spear_reach > 0.0 {
                max_reach = Some(max_reach.map_or(spear_reach, |r| r.max(spear_reach)));
            }
        }
        let inp = AttackCheckInput {
            attacker_eye: Vec3::new(p.pos.x, p.pos.y + eye_h, p.pos.z),
            y_rot: p.y_rot,
            x_rot: p.x_rot,
            tick: server.0.core.tick_count,
            creative,
            rtt_us,
            max_reach,
        };
        (
            p.level,
            p.identity.name.clone(),
            p.identity.uuid,
            inp,
            alt_eye,
            declared_input_of(
                p,
                server
                    .0
                    .services
                    .anticheat
                    .seen_player_input
                    .contains(&PlayerId(attacker_eid as u64)),
            )
            .map_or(0, DeclaredInput::bitmask),
            kernel_rtt_us,
        )
    };

    let ts_us = server.0.services.anticheat.now_us();
    let pid = PlayerId(attacker_eid as u64);
    let (mut events, metrics, silent_cancel) = {
        let getter = PhysicsWorld {
            world: &server.0.worlds.levels[level.0 as usize].world,
        };
        server.0.services.anticheat.engine.on_attack_with_alt_eye(
            pid,
            EntityId(target_eid),
            &getter,
            &input,
            alt_eye,
            ts_us,
        )
    };
    if let Some(click_ev) = server.0
        .services.anticheat
        .engine
        .on_click(pid, server.0.core.tick_count, ts_us)
    {
        events.push(click_ev);
    }

    // Queue one compact batched combat sample for the optional anticheat guest sink.
    if server.0.services.anticheat.has_guest()
        && let Some(m) = metrics
    {
        let (prev_y, prev_x) = server.0
            .services.anticheat
            .last_rot
            .insert(pid, (input.y_rot, input.x_rot))
            .unwrap_or((input.y_rot, input.x_rot));
        let (strafe_delta, ms_since_rev) = server.0
            .services.anticheat
            .target_motion
            .get(&target_eid)
            .map_or((0.0, u32::MAX), |tr| {
                let ms = tr
                    .last_reversal_tick
                    .map_or(u32::MAX, |rt| (input.tick.saturating_sub(rt) as u32).saturating_mul(50));
                (tr.last_strafe_delta_deg, ms)
            });
        let kb_ratio = server.0
            .services.anticheat
            .engine
            .take_last_kb_ratio(pid)
            .unwrap_or(f32::NAN);
        server.0.services.anticheat.combat_batch.push(AcCombatSample {
            attacker: uuid.to_string(),
            target: target_eid,
            tick: input.tick,
            timestamp_us: ts_us,
            hit_distance: m.min_dist,
            aim_offset_deg: m.aim_offset_deg,
            yaw_delta_deg: input.y_rot - prev_y,
            pitch_delta_deg: input.x_rot - prev_x,
            target_strafe_delta_deg: strafe_delta,
            ms_since_reversal: ms_since_rev,
            input_flags,
            kb_ratio,
            kernel_rtt_us,
        });
        if server.0.services.anticheat.combat_batch.len() >= COMBAT_BATCH_MAX {
            flush_combat_batch_to_guest(server);
        }
    }

    let mut allow = !silent_cancel;
    for ev in &events {
        if matches!(ev.action, Action::CancelAttack) {
            allow = false;
        }
    }
    if !events.is_empty() {
        dispatch_events(server, attacker_eid, uuid, &player_name, &events, ts_us);
    }
    allow
}

/// Evaluate a `ServerboundMoveVehicle` packet against BoatFly / BoatSpeed (`MH-062`).
pub fn check_vehicle_move(
    server: &mut Server,
    eid: i32,
    vehicle_eid: i32,
    prev_feet: Vec3,
    new_feet: Vec3,
    on_ground: bool,
) -> Option<Vec3> {
    if !server.0.services.anticheat.engine.config.enabled {
        return None;
    }
    let (level, player_name, uuid, input) = {
        let Some(p) = server.0.players.players.get(&eid) else {
            return None;
        };
        let Some(v) = server.entity_of(vehicle_eid) else {
            return None;
        };
        let half = mc_physics::Kinematics::default_half_extents(v.kind.type_name());
        let tname = v.kind.type_name();
        let is_boat = matches!(v.kind, crate::entity::store::EntityKind::Boat(_))
            || tname.ends_with("_boat")
            || tname.ends_with("_raft");
        let vehicle_floats = is_boat || tname == "minecraft:strider";
        let can_fly = tname == "minecraft:happy_ghast"
            || server.0.core.config.allow_flight
            || v.no_gravity;
        (
            p.level,
            p.identity.name.clone(),
            p.identity.uuid,
            VehicleMoveInput {
                prev_pos: prev_feet,
                pos: new_feet,
                half_extents: half,
                on_ground,
                vehicle_floats,
                is_boat,
                can_fly,
                tick: server.0.core.tick_count,
            },
        )
    };
    let ts_us = server.0.services.anticheat.now_us();
    let pid = PlayerId(eid as u64);
    let events = {
        let getter = PhysicsWorld {
            world: &server.0.worlds.levels[level.0 as usize].world,
        };
        server.0
            .services.anticheat
            .engine
            .on_vehicle_move(pid, &getter, &input, ts_us)
    };
    let mut setback = None;
    for ev in &events {
        if let Action::Setback(back) = ev.action {
            setback = Some(back);
        }
    }
    if !events.is_empty() {
        dispatch_events(server, eid, uuid, &player_name, &events, ts_us);
    }
    setback
}

/// Evaluate a block placement against Scaffold / Ghost-Place / FastPlace (`MH-063`).
pub fn check_block_place(
    server: &mut Server,
    eid: i32,
    clicked_pos: BlockPos,
    placed_pos: BlockPos,
    face: u8,
) -> bool {
    if !server.0.services.anticheat.engine.config.enabled {
        return true;
    }
    record_acoustic(server, eid, ImpulseKind::BlockBreakPlace);
    let (level, player_name, uuid, input) = {
        let Some(p) = server.0.players.players.get(&eid) else {
            return true;
        };
        let eye_h = p.eye_height();
        let block_reach = p.attributes.value_now("block_interaction_range");
        let max_reach = if block_reach.is_finite() && block_reach > 0.0 {
            Some(block_reach)
        } else {
            None
        };
        (
            p.level,
            p.identity.name.clone(),
            p.identity.uuid,
            BlockPlaceInput {
                eye: Vec3::new(p.pos.x, p.pos.y + eye_h, p.pos.z),
                y_rot: p.y_rot,
                x_rot: p.x_rot,
                clicked_pos,
                placed_pos,
                face,
                creative: p.gamemode == player::GAMEMODE_CREATIVE,
                tick: server.0.core.tick_count,
                max_reach,
            },
        )
    };
    let ts_us = server.0.services.anticheat.now_us();
    let pid = PlayerId(eid as u64);
    let events = {
        let getter = PhysicsWorld {
            world: &server.0.worlds.levels[level.0 as usize].world,
        };
        server.0
            .services.anticheat
            .engine
            .on_block_place(pid, &getter, &input, ts_us)
    };
    let mut allow = true;
    for ev in &events {
        if matches!(ev.action, Action::CancelBlock) {
            allow = false;
        }
    }
    if !events.is_empty() {
        dispatch_events(server, eid, uuid, &player_name, &events, ts_us);
    }
    allow
}

/// Evaluate a block break / premature STOP against Nuker / FastBreak / Reach / Wall (`MH-096`).
pub fn check_block_break(
    server: &mut Server,
    eid: i32,
    pos: BlockPos,
    instant_break: bool,
    expected_ticks: f32,
    elapsed_ticks: u64,
) -> bool {
    if !server.0.services.anticheat.engine.config.enabled {
        return true;
    }
    let (level, player_name, uuid, input) = {
        let Some(p) = server.0.players.players.get(&eid) else {
            return true;
        };
        let eye_h = p.eye_height();
        let block_reach = p.attributes.value_now("block_interaction_range");
        let max_reach = if block_reach.is_finite() && block_reach > 0.0 {
            Some(block_reach)
        } else {
            None
        };
        (
            p.level,
            p.identity.name.clone(),
            p.identity.uuid,
            BlockBreakInput {
                eye: Vec3::new(p.pos.x, p.pos.y + eye_h, p.pos.z),
                y_rot: p.y_rot,
                x_rot: p.x_rot,
                pos,
                creative: p.gamemode == player::GAMEMODE_CREATIVE,
                instant_break,
                expected_ticks,
                elapsed_ticks,
                tick: server.0.core.tick_count,
                max_reach,
            },
        )
    };
    let ts_us = server.0.services.anticheat.now_us();
    let pid = PlayerId(eid as u64);
    let events = {
        let getter = PhysicsWorld {
            world: &server.0.worlds.levels[level.0 as usize].world,
        };
        server.0
            .services.anticheat
            .engine
            .on_block_break_check(pid, &getter, &input, ts_us)
    };
    let mut allow = true;
    for ev in &events {
        if matches!(ev.action, Action::CancelBlock) {
            allow = false;
        }
    }
    if !events.is_empty() {
        dispatch_events(server, eid, uuid, &player_name, &events, ts_us);
    }
    allow
}

/// Post-break hook: records acoustic impulse, reveals any orthogonal hidden Anti-Xray ores to
/// viewers, updates `XrayTunnel`, and forwards ore breaks to `beichenmc:anticheat@0.1.0` WASM guest.
pub fn on_block_broken(server: &mut Server, eid: i32, pos: BlockPos, broken_state: BlockState) {
    if !server.0.services.anticheat.engine.config.enabled {
        return;
    }
    record_acoustic(server, eid, ImpulseKind::BlockBreakPlace);

    let Some((level, player_name, uuid, yaw, pitch)) = server.0.players.players.get(&eid).map(|p| {
        (
            p.level,
            p.identity.name.clone(),
            p.identity.uuid,
            p.y_rot,
            p.x_rot,
        )
    }) else {
        return;
    };

    const DIRS: [(i32, i32, i32); 6] = [
        (1, 0, 0),
        (-1, 0, 0),
        (0, 1, 0),
        (0, -1, 0),
        (0, 0, 1),
        (0, 0, -1),
    ];

    let table = server.0.services.anticheat.engine.ore_table_arc();
    // Check whether the broken block had any transparent neighbor (ignoring the now-air broken cell).
    let mut was_exposed = false;
    let mut reveal_neighbors = Vec::new();
    {
        let world = &server.0.worlds.levels[level.0 as usize].world;
        for (dx, dy, dz) in DIRS {
            let npos = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
            let nstate = world.block_state(npos);
            if table.is_transparent(nstate) {
                was_exposed = true;
            }
            if server.0.services.anticheat.engine.config.xray.obfuscate && table.is_hidden_id(nstate.0) {
                reveal_neighbors.push(npos);
            }
        }
    }
    for npos in reveal_neighbors {
        crate::gameplay::blocks::sync_block(server, level, npos);
    }

    let ts_us = server.0.services.anticheat.now_us();
    let tick = server.0.core.tick_count;
    let pid = PlayerId(eid as u64);
    if let Some(ev) =
        server.0
            .services.anticheat
            .engine
            .on_block_break(pid, pos, broken_state, was_exposed, tick, ts_us)
    {
        dispatch_events(server, eid, uuid, &player_name, &[ev], ts_us);
    }

    if server.0.services.anticheat.has_guest() && table.is_hidden_id(broken_state.0) {
        let ticks_since = server.0
            .services.anticheat
            .last_ore_tick
            .insert(pid, tick)
            .map_or(u32::MAX, |prev| tick.saturating_sub(prev) as u32);
        let sample = AcOreSample {
            player: uuid.to_string(),
            ore_block: broken_state.block().name().to_string(),
            x: pos.x,
            y: pos.y,
            z: pos.z,
            face_exposed: was_exposed,
            light_level: 0,
            ticks_since_last_ore: ticks_since,
            yaw_deg: yaw,
            pitch_deg: pitch,
            tick,
        };
        if let Some(guest) = server.0.services.anticheat.guest.as_deref_mut() {
            guest.on_ore_mined(&sample);
        }
        drain_guest_actions(server);
    }
}

/// Unified event dispatcher: records counters, stamps `.bcr` 3D replay markers (even in `Shadow`),
/// emits throttled OP alerts, and forwards sparse host violations to the WASM guest.
fn dispatch_events(
    server: &mut Server,
    eid: i32,
    uuid: uuid::Uuid,
    player_name: &str,
    events: &[ViolationEvent],
    ts_us: u64,
) {
    let pid = PlayerId(eid as u64);
    let (kernel_rtt_us, pong_rtt_us) = server.0.players.players.get(&eid).map_or((None, 0), |p| {
        (
            p.edge_tcp_telemetry.map(|e| e.rtt_us),
            (p.keepalive.latency.max(0) as u32).saturating_mul(1_000),
        )
    });

    for ev in events {
        let mut line = server.0.services.anticheat.record_event(player_name, ev);
        let diag_suffix = if matches!(ev.check, CheckKind::Spider | CheckKind::Fly)
            && !matches!(ev.action, Action::LogOnly)
        {
            server
                .0
                .services
                .anticheat
                .engine
                .player(pid)
                .and_then(|p| p.movement.last_diag())
                .map(|d| {
                    format!(
                        " pos=({:.2},{:.2},{:.2}) vel_y={:.4} below={} sup={} self_g={} cli_g={} decl={:?} pce={:?} xboxes={}",
                        d.pos.x,
                        d.pos.y,
                        d.pos.z,
                        d.vel_y,
                        d.block_below,
                        d.support,
                        d.self_g,
                        d.cli_g,
                        d.declared_input.map(DeclaredInput::bitmask),
                        d.pending_combined_edge,
                        d.extra_boxes
                    )
                })
        } else {
            None
        };
        if let Some(ref suffix) = diag_suffix {
            line.push_str(suffix);
            if let Some(last) = server.0.services.anticheat.recent_alerts.back_mut() {
                last.push_str(suffix);
            }
        }

        // Stamp 3D `.bcr` replay bookmark unconditionally (including `Mode::Shadow`).
        let marker_kind = format!("ac:{}", ev.check.name());
        let marker_label = format!(
            "{player_name} {} vl={:.1} exp={:.2} act={:.2}",
            ev.check.name(),
            ev.vl,
            ev.evidence.expected,
            ev.evidence.actual
        );
        crate::replay::record_anticheat_marker(server, Some(uuid), &marker_kind, &marker_label);

        match ev.action {
            Action::LogOnly => tracing::debug!("{line}"),
            Action::Alert
            | Action::FlagXray
            | Action::Setback(_)
            | Action::CancelAttack
            | Action::CancelBlock => {
                emit_throttled_alert(server, pid, ev.check, ts_us, &line);
            }
        }

        if let Some(guest) = server.0.services.anticheat.guest.as_deref_mut() {
            let host_ev = AcHostViolation {
                player: uuid.to_string(),
                check: ev.check.name().to_string(),
                vl: ev.vl,
                severity: ev.severity,
                expected: ev.evidence.expected,
                actual: ev.evidence.actual,
                pos: ev.evidence.pos,
                tick: ev.tick,
                timestamp_us: ev.timestamp_us,
                kernel_rtt_us,
                pong_rtt_us,
                note: match diag_suffix {
                    Some(ref suffix) => format!("{}{suffix}", ev.evidence.note),
                    None => ev.evidence.note.to_string(),
                },
            };
            guest.on_host_violation(&host_ev);
        }
    }
    drain_guest_actions(server);
}

fn flush_combat_batch_to_guest(server: &mut Server) {
    let batch = std::mem::take(&mut server.0.services.anticheat.combat_batch);
    server.0.services.anticheat.last_combat_flush_tick = server.0.core.tick_count;
    if batch.is_empty() {
        return;
    }
    if let Some(guest) = server.0.services.anticheat.guest.as_deref_mut() {
        guest.on_combat_batch(&batch);
    }
    drain_guest_actions(server);
}

fn drain_guest_actions(server: &mut Server) {
    let actions = match server.0.services.anticheat.guest.as_deref_mut() {
        Some(guest) => guest.drain_actions(),
        None => return,
    };
    if actions.is_empty() {
        return;
    }
    let tick = server.0.core.tick_count;
    for action in actions {
        match action {
            AcGuestAction::SetPlayerPolicy {
                player_uuid,
                policy,
            } => {
                if let Some(eid) = player_eid_by_uuid_str(server, &player_uuid) {
                    let mode = match policy.mode {
                        AcEnforcementMode::Off => Some(Mode::Off),
                        AcEnforcementMode::Shadow => Some(Mode::Shadow),
                        AcEnforcementMode::Alert => Some(Mode::Alert),
                        AcEnforcementMode::Mitigate => Some(Mode::Mitigate),
                    };
                    server.0.services.anticheat.engine.set_player_policy(
                        PlayerId(eid as u64),
                        PlayerPolicyOverride {
                            mode,
                            exemption_mask: policy.exemption_mask,
                            exemption_until_tick: policy.exemption_until_tick,
                            silent_reach_clamp: policy.silent_reach_clamp,
                            silent_damage_scale: policy.silent_damage_scale,
                        },
                    );
                }
            }
            AcGuestAction::SpawnDecoy {
                viewer_uuid,
                decoy_id,
                spec,
            } => {
                if let Some(viewer_eid) = player_eid_by_uuid_str(server, &viewer_uuid) {
                    let synth_eid = DECOY_EID_BASE.wrapping_add(decoy_id as i32);
                    let pos = Vec3::new(spec.pos.x, spec.pos.y, spec.pos.z);
                    if let Some(p) = server.0.players.players.get(&viewer_eid) {
                        let entity_type = mc_data::registry::protocol_id(
                            "minecraft:entity_type",
                            "minecraft:armor_stand",
                        )
                        .unwrap_or(0);
                        let add = crate::entity::encode_add_entity(
                            synth_eid,
                            uuid::Uuid::new_v4(),
                            entity_type,
                            pos,
                            spec.yaw_deg,
                            spec.pitch_deg,
                            spec.yaw_deg,
                            0,
                            Vec3::ZERO,
                        );
                        let threshold = server.play_threshold();
                        if spec.invisible {
                            let items = vec![DataItem {
                                index: beichen_player::meta::SHARED_FLAGS,
                                value: DataValue::Byte(0x20),
                            }];
                            let mut mbody = Vec::with_capacity(16);
                            mc_protocol::VarInt(synth_eid).encode(&mut mbody);
                            mc_protocol::metadata::encode_packed(&items, &mut mbody);
                            // Bundle `AddEntity` + `SetEntityData(INVISIBLE)` atomically so the client
                            // applies invisibility in the same tick and never flashes a visible armor stand.
                            let delim = crate::net::frame_one(wp::BundleDelimiter::ID, &[], threshold);
                            p.conn.send_frame(&delim);
                            p.conn.send_frame(&crate::net::frame_one(
                                wp::AddEntity::ID,
                                &add,
                                threshold,
                            ));
                            p.conn.send_frame(&crate::net::frame_one(
                                wp::SetEntityData::ID,
                                &mbody,
                                threshold,
                            ));
                            p.conn.send_frame(&delim);
                        } else {
                            p.conn.send_frame(&crate::net::frame_one(
                                wp::AddEntity::ID,
                                &add,
                                threshold,
                            ));
                        }
                    }
                    let expires_tick = tick.saturating_add(u64::from(spec.ttl_ticks.max(1)));
                    server.0.services.anticheat.decoys.insert(
                        (viewer_eid, decoy_id),
                        ActiveDecoy {
                            synthetic_eid: synth_eid,
                            expires_tick,
                        },
                    );
                    server.0
                        .services.anticheat
                        .decoy_by_eid
                        .insert((viewer_eid, synth_eid), decoy_id);
                }
            }
            AcGuestAction::DespawnDecoy {
                viewer_uuid,
                decoy_id,
            } => {
                if let Some(viewer_eid) = player_eid_by_uuid_str(server, &viewer_uuid)
                    && let Some(active) = server.0.services.anticheat.decoys.remove(&(viewer_eid, decoy_id))
                {
                    server.0
                        .services.anticheat
                        .decoy_by_eid
                        .remove(&(viewer_eid, active.synthetic_eid));
                    if let Some(p) = server.0.players.players.get(&viewer_eid) {
                        p.conn.send(
                            wp::RemoveEntities::ID,
                            &wp::RemoveEntities {
                                entity_ids: vec![active.synthetic_eid],
                            },
                        );
                    }
                }
            }
            AcGuestAction::PushReplayMarker { kind, label } => {
                crate::replay::record_anticheat_marker(server, None, &kind, &label);
            }
            AcGuestAction::EmitAlert {
                player_uuid,
                score,
                summary,
            } => {
                let line = format!("[Sentinel] {player_uuid} score={score:.1} [{summary}]");
                tracing::warn!("{line}");
                if server.0.services.anticheat.recent_alerts.len() >= RECENT_LOG_CAP {
                    server.0.services.anticheat.recent_alerts.pop_front();
                }
                server.0.services.anticheat.recent_alerts.push_back(line.clone());
                notify_ops(server, &line);
            }
            AcGuestAction::RecordEnforcement {
                player_uuid,
                score,
                reason,
            } => {
                let line = format!(
                    "[Sentinel] QUEUED ENFORCEMENT player={player_uuid} score={score:.1} reason={reason}"
                );
                tracing::warn!("{line}");
                notify_ops(server, &line);
                server.0
                    .services.anticheat
                    .pending_enforcements
                    .push((player_uuid, score, reason));
            }
        }
    }
}

fn player_eid_by_uuid_str(server: &Server, uuid_str: &str) -> Option<i32> {
    let parsed = uuid::Uuid::parse_str(uuid_str).ok()?;
    server.0.players.player_uuid_index.get(&parsed).copied()
}

fn emit_throttled_alert(
    server: &mut Server,
    pid: PlayerId,
    check: CheckKind,
    now_us: u64,
    line: &str,
) {
    let Some(suppressed) = server.0.services.anticheat.take_alert_budget(pid, check, now_us) else {
        tracing::debug!("{line}");
        return;
    };
    if suppressed > 0 {
        let with_count = format!("{line} (+{suppressed} suppressed)");
        tracing::warn!("{with_count}");
        notify_ops(server, &with_count);
    } else {
        tracing::warn!("{line}");
        notify_ops(server, line);
    }
}

fn notify_ops(server: &Server, line: &str) {
    use mc_protocol::packets::play_clientbound_ui as up;
    let msg = Text::literal(line);
    for p in server.0.players.players.values() {
        if server.0.core.ops.level_of(&p.identity.uuid, &p.identity.name) >= 2 {
            p.conn.send(
                up::SystemChat::ID,
                &up::SystemChat {
                    content: msg.clone(),
                    overlay: false,
                },
            );
        }
    }
}

/// Format `/anticheat status` including live `beichen-telemetry` tick percentiles and subsystem state.
pub fn format_status(server: &Server) -> String {
    let ac = &server.0.services.anticheat;
    let snap = server.0.services.telemetry.ticks().snapshot();
    let p50_ms = snap.total_ns.p50 as f64 / 1_000_000.0;
    let p99_ms = snap.total_ns.p99 as f64 / 1_000_000.0;
    let mut top: Vec<(&'static str, u64)> = CheckKind::ALL
        .iter()
        .filter_map(|&c| {
            let n = ac.flags_by_check[c.index()];
            (n > 0).then_some((c.name(), n))
        })
        .collect();
    top.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    let summary = if top.is_empty() {
        "none".to_string()
    } else {
        top.into_iter()
            .take(5)
            .map(|(k, n)| format!("{k}={n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "Anticheat: mode={} | antiesp={} | xray={} | guest={} | tracked={} | flags={} ({}) | tick p50={:.2}ms p99={:.2}ms",
        ac.mode_name(),
        ac.engine.config.antiesp.enabled,
        ac.engine.config.xray.obfuscate,
        ac.has_guest(),
        server.0.players.players.len(),
        ac.total_flags,
        summary,
        p50_ms,
        p99_ms,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alert_throttle_rate_limits_and_reports_suppressed_count() {
        let mut rt = AnticheatRuntime::from_server_config(&AnticheatServerConfig {
            enabled: true,
            mode: "alert".to_string(),
            ..Default::default()
        });
        let pid = PlayerId(1);
        assert_eq!(rt.take_alert_budget(pid, CheckKind::Speed, 1_000_000), Some(0));
        assert_eq!(rt.take_alert_budget(pid, CheckKind::Speed, 1_050_000), None);
        assert_eq!(rt.take_alert_budget(pid, CheckKind::Speed, 1_100_000), None);
        assert_eq!(rt.take_alert_budget(pid, CheckKind::Fly, 1_100_000), Some(0));
        assert_eq!(rt.take_alert_budget(pid, CheckKind::Speed, 3_000_000), Some(2));
    }

    #[test]
    fn metadata_and_equipment_redaction_strips_health_offhand_and_enchants() {
        let vis = VisibilityDecision::Visible {
            redact_equipment: true,
            redact_health: true,
        };
        let mut meta = vec![
            DataItem {
                index: beichen_player::meta::HEALTH,
                value: DataValue::Float(4.5),
            },
            DataItem {
                index: beichen_player::meta::ABSORPTION,
                value: DataValue::Float(8.0),
            },
        ];
        redact_player_metadata(&mut meta, vis);
        assert!(matches!(meta[0].value, DataValue::Float(v) if (v - 20.0).abs() < 1e-6));
        assert!(matches!(meta[1].value, DataValue::Float(v) if v.abs() < 1e-6));

        let totem = mc_data::item::Item::from_name("minecraft:totem_of_undying").unwrap();
        let chest = mc_data::item::Item::from_name("minecraft:diamond_chestplate").unwrap();
        let mut entries = vec![
            wp::EquipmentEntry {
                slot: EquipmentSlot::OffHand,
                stack: Slot(Some(ItemStack {
                    item: totem,
                    count: 1,
                    patch: Default::default(),
                })),
            },
            wp::EquipmentEntry {
                slot: EquipmentSlot::Chest,
                stack: Slot(Some(ItemStack {
                    item: chest,
                    count: 1,
                    patch: Default::default(),
                })),
            },
        ];
        redact_equipment_entries(&mut entries, vis);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].slot, EquipmentSlot::Chest);
    }

    /// The movement adapter must see the same blocks as `World::block_state`
    /// (the getter behind `PhysicsWorld`) on all three tiers: a resident
    /// (hot) chunk, a chunk swept into the frozen cold tier, and an
    /// unloaded chunk — plus outside-build-height positions. The plain
    /// cached reader keeps its hot-only semantics (air on the frozen
    /// chunk), so the lossless behavior lives only in this adapter.
    #[test]
    fn movement_world_adapter_matches_world_on_hot_swept_cold_and_unloaded() {
        use mc_data::math::ChunkPos;
        use mc_physics::BlockGetter as _;
        use mc_world::chunk::HeightRange;

        let dir = std::env::temp_dir().join(format!(
            "beichen-ac-movement-world-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut world = beichen_world::World::open_at(
            dir.clone(),
            false,
            None,
            1,
            HeightRange::OVERWORLD,
            false,
        )
        .expect("open_at world");

        let stone = mc_data::block::Block::from_name("minecraft:stone")
            .unwrap()
            .default_state();
        let hot_cp = ChunkPos::new(0, 0);
        let cold_cp = ChunkPos::new(14, 0);
        for cp in [hot_cp, cold_cp] {
            let block_pos = BlockPos::new(cp.x * 16 + 3, 64, cp.z * 16 + 7);
            let mut chunk = mc_world::Chunk::new(cp, HeightRange::OVERWORLD);
            let _ = chunk.set_block(block_pos, stone);
            chunk.light_correct = true;
            chunk.set_dirty(false);
            world.chunks.insert(
                cp,
                beichen_world::LoadedChunk {
                    chunk,
                    unviewed_ticks: 0,
                    status: beichen_world::state::ChunkStatus::Full,
                    in_halo: false,
                },
            );
        }

        // Freeze via the sweep: the guard around the origin keeps the hot
        // chunk resident while the far chunk is swept into the cold tier.
        world.refresh_tickets([hot_cp].into_iter(), 4);
        assert_eq!(world.sweep_cold_chunks(16), 1, "only the far chunk freezes");
        assert!(world.chunks.contains_key(&hot_cp), "hot chunk stays resident");
        assert!(
            !world.chunks.contains_key(&cold_cp) && world.cold_chunks.contains(cold_cp),
            "far chunk is frozen in the cold tier"
        );

        let hot_pos = BlockPos::new(hot_cp.x * 16 + 3, 64, hot_cp.z * 16 + 7);
        let cold_pos = BlockPos::new(cold_cp.x * 16 + 3, 64, cold_cp.z * 16 + 7);
        let unloaded_pos = BlockPos::new(2 * 16 + 3, 64, 2 * 16 + 7);
        let outside = [
            BlockPos::new(hot_pos.x, -100, hot_pos.z),
            BlockPos::new(cold_pos.x, 400, cold_pos.z),
        ];

        let adapter = AnticheatMovementWorld::new(&world);
        let cached = beichen_world::state::CachedWorld4x4::new(&world);

        // Hot tier: adapter and cached reader both serve the resident block.
        assert_eq!(adapter.block_state(hot_pos), stone);
        assert_eq!(cached.block_state(hot_pos), stone);

        // Frozen tier: the cached reader still reports air (unchanged
        // physics semantics) while the adapter resolves the cold chunk.
        assert_eq!(cached.block_state(cold_pos), BlockState::AIR);
        assert_eq!(adapter.block_state(cold_pos), stone);

        // Unloaded and outside-build-height: air, matching `World`.
        assert_eq!(adapter.block_state(unloaded_pos), BlockState::AIR);
        for pos in outside {
            assert_eq!(adapter.block_state(pos), BlockState::AIR, "outside at {pos:?}");
        }

        // Parity with `World::block_state` across every probed position.
        for pos in [hot_pos, cold_pos, unloaded_pos, outside[0], outside[1]] {
            assert_eq!(
                adapter.block_state(pos),
                world.block_state(pos),
                "adapter diverges from World at {pos:?}"
            );
        }

        drop(adapter);
        drop(cached);
        drop(world);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
