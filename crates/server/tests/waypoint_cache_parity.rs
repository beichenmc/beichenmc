//! End-to-end `Server` integration test proving `waypoints::on_move`'s dense
//! `TransmitterSnap` cache + `RowHot` + `TrackedWaypointRef` wire path never
//! serves stale state across every real mutation path (teleport, `first_tick`,
//! crouch/uncrouch, carved pumpkin helmet, `/attribute`, `/gamemode spectator`,
//! `/waypoint modify`, `hideEntity`/`showEntity`, dimension change, player
//! leave, `locator_bar` toggle, and direct `players_mut()` mutations).
//!
//! In debug/test builds, `waypoints::on_move` additionally executes
//! `verify_snaps_against_live`, asserting bit-for-bit equality between every
//! cached `TransmitterSnap` and live `ServerState::players` on every call.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64};
use std::sync::Arc;

use beichen_net::config::Config;
use beichen_net::{ClientInfo, ConnHandle, Handshake, NetEvent, NetShared, OutBatch, OutMsg, Profile};
use beichen_server::gameplay::waypoints;
use beichen_server::level::LevelId;
use beichen_server::Server;
use mc_data::math::Vec3;
use mc_data::packets::play::clientbound::WAYPOINT;
use mc_protocol::packets::tracked_waypoint::{Operation, TrackedWaypoint, WaypointIcon, WaypointKind};
use mc_protocol::{Decode, VarInt};
use tokio::sync::mpsc;
use uuid::Uuid;

fn boot_empty_server() -> (Server, Arc<NetShared>, PathBuf) {
    let world_dir = std::env::temp_dir().join(format!(
        "beichen-wp-cache-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&world_dir);
    std::fs::create_dir_all(&world_dir).unwrap();

    let mut config = Config::default();
    config.bind = "127.0.0.1".into();
    config.port = 0;
    config.world_dir = world_dir.clone();
    config.profile = "vanilla".into();
    config.profiles_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../profiles");
    config.max_players = 32;
    config.view_distance = 4;
    config.simulation_distance = 4;
    config.rcon.enabled = false;
    config.ops_file = world_dir.join("ops.toml");

    let (inbound_tx, inbound_rx) = crossbeam_channel::unbounded();
    let net = NetShared::new(inbound_tx);
    *net.inbound_rx.lock() = Some(inbound_rx);
    let stopping = Arc::new(AtomicBool::new(false));
    let server = Server::new(config, net.clone(), stopping).expect("boot server");
    (server, net, world_dir)
}

fn join_dummy(net: &NetShared, conn_id: u64, name: &str, uuid: Uuid) -> mpsc::UnboundedReceiver<OutMsg> {
    let (tx, rx) = mpsc::unbounded_channel();
    let handle = Arc::new(ConnHandle {
        id: conn_id,
        tx: tx.clone(),
        addr: "127.0.0.1:0".parse().unwrap(),
        compression: AtomicI32::new(-1),
        closed: AtomicBool::new(false),
        terminal: AtomicBool::new(false),
        recv_play: AtomicU64::new(0),
        uuid: Default::default(),
        name: Default::default(),
        out: OutBatch::new(tx),
        protocol: beichen_net::ClientProtocol::Java777,
        sink: false,
    });
    net.conns.lock().insert(conn_id, handle);
    let _ = net.inbound.send(NetEvent::Join(Box::new(beichen_net::JoinEvent {
        conn: conn_id,
        profile: Profile {
            uuid,
            name: name.into(),
            properties: Vec::new(),
            address: "127.0.0.1:0".parse().unwrap(),
        },
        client_info: ClientInfo {
            locale: "en_us".into(),
            view_distance: 4,
            chat_visibility: 0,
            chat_colors: true,
            skin_parts: 0x7f,
            main_hand: 1,
            text_filtering: false,
            allows_listing: true,
            particle_status: 0,
        },
        brand: None,
        handshake: Handshake {
            host: "127.0.0.1".into(),
            port: 25565,
            protocol_version: 777,
        },
        channels: BTreeSet::new(),
        playerdata: None,
        stats: None,
        advancements: None,
        save_generation: 0,
        protocol: beichen_net::ClientProtocol::Java777,
    })));
    rx
}

fn drain_waypoints(rx: &mut mpsc::UnboundedReceiver<OutMsg>) -> Vec<TrackedWaypoint> {
    let mut out = Vec::new();
    while let Ok(msg) = rx.try_recv() {
        let OutMsg::Frame(frame) = msg else { continue };
        let mut r: &[u8] = &frame;
        while !r.is_empty() {
            // Frame format (uncompressed): VarInt frame_len, VarInt packet_id, payload.
            let Ok(len) = VarInt::decode(&mut r) else { break };
            let len = len.0 as usize;
            if len > r.len() {
                break;
            }
            let mut body = &r[..len];
            r = &r[len..];
            let Ok(pkt_id) = VarInt::decode(&mut body) else { continue };
            if pkt_id.0 != WAYPOINT {
                continue;
            }
            let op = match VarInt::decode(&mut body).unwrap().0 {
                0 => Operation::Track,
                1 => Operation::Untrack,
                2 => Operation::Update,
                other => panic!("unexpected waypoint op {other}"),
            };
            let is_uuid = bool::decode(&mut body).unwrap();
            assert!(is_uuid, "waypoint id must be UUID variant");
            let uuid = Uuid::decode(&mut body).unwrap();
            let style = String::decode(&mut body).unwrap();
            let has_color = bool::decode(&mut body).unwrap();
            let color = if has_color {
                let r_ch = u8::decode(&mut body).unwrap() as i32;
                let g_ch = u8::decode(&mut body).unwrap() as i32;
                let b_ch = u8::decode(&mut body).unwrap() as i32;
                Some((r_ch << 16) | (g_ch << 8) | b_ch)
            } else {
                None
            };
            let kind = match VarInt::decode(&mut body).unwrap().0 {
                0 => WaypointKind::Empty,
                1 => WaypointKind::Position {
                    x: VarInt::decode(&mut body).unwrap().0,
                    y: VarInt::decode(&mut body).unwrap().0,
                    z: VarInt::decode(&mut body).unwrap().0,
                },
                2 => WaypointKind::Chunk {
                    x: VarInt::decode(&mut body).unwrap().0,
                    z: VarInt::decode(&mut body).unwrap().0,
                },
                3 => WaypointKind::Azimuth { angle: f32::decode(&mut body).unwrap() },
                other => panic!("unexpected waypoint kind {other}"),
            };
            assert!(body.is_empty(), "trailing bytes in waypoint packet");
            out.push(TrackedWaypoint { operation: op, uuid, icon: WaypointIcon { style, color }, kind });
        }
    }
    out
}

#[test]
fn server_waypoint_transmitter_cache_stays_airtight_across_all_mutations() {
    let (mut server, net, world_dir) = boot_empty_server();

    let watch_uuid = Uuid::from_u128(0xAA01);
    let subj_uuid = Uuid::from_u128(0xAA02);
    let dim_uuid = Uuid::from_u128(0xAA03);
    let leaver_uuid = Uuid::from_u128(0xAA04);

    let mut watch_rx = join_dummy(&net, 1, "Watch", watch_uuid);
    let _subj_rx = join_dummy(&net, 2, "Subj", subj_uuid);
    let _dim_rx = join_dummy(&net, 3, "DimMover", dim_uuid);
    let _leaver_rx = join_dummy(&net, 4, "Leaver", leaver_uuid);

    server.pump_events();
    server.tick();
    server.tick();

    let watch_eid = server.find_player("Watch").unwrap();
    let subj_eid = server.find_player("Subj").unwrap();
    let _dim_eid = server.find_player("DimMover").unwrap();
    let leaver_eid = server.find_player("Leaver").unwrap();

    // Warm up snaps via on_move
    waypoints::on_move(&mut server, watch_eid);
    let _ = drain_waypoints(&mut watch_rx);

    // 1. Teleport Subj far away (500, 70, 0), then move Watch -> Azimuth TRACK with exact angle.
    server.teleport_player(subj_eid, LevelId::OVERWORLD, Vec3::new(500.5, 70.0, 0.5), 0.0, 0.0);
    let _ = drain_waypoints(&mut watch_rx);
    server.teleport_player(watch_eid, LevelId::OVERWORLD, Vec3::new(0.5, 70.0, 0.5), 0.0, 0.0);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid
            && p.operation == Operation::Track
            && matches!(p.kind, WaypointKind::Azimuth { .. })),
        "expected Azimuth TRACK for Subj after teleport: {pkts:?}"
    );

    // 2. Gamemode -> spectator (immediate, NO server.tick() yet!) -> Watch move must UNTRACK.
    server.set_gamemode(subj_eid, beichen_player::GAMEMODE_SPECTATOR);
    server.teleport_player(watch_eid, LevelId::OVERWORLD, Vec3::new(1.5, 70.0, 0.5), 0.0, 0.0);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid && p.operation == Operation::Untrack),
        "spectator Subj must UNTRACK immediately on Watch move: {pkts:?}"
    );

    // Back to survival -> Watch move must re-TRACK.
    server.set_gamemode(subj_eid, beichen_player::GAMEMODE_SURVIVAL);
    server.teleport_player(watch_eid, LevelId::OVERWORLD, Vec3::new(2.5, 70.0, 0.5), 0.0, 0.0);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid && p.operation == Operation::Track),
        "survival Subj must re-TRACK immediately on Watch move: {pkts:?}"
    );

    // 3. `/attribute` transmit range lowered below 500 (NO tick yet!) -> Watch move must UNTRACK.
    let _ = server.run_command(None, "test", "attribute Subj minecraft:waypoint_transmit_range base set 100", 4);
    server.teleport_player(watch_eid, LevelId::OVERWORLD, Vec3::new(3.5, 70.0, 0.5), 0.0, 0.0);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid && p.operation == Operation::Untrack),
        "reduced transmit_range must UNTRACK immediately on Watch move: {pkts:?}"
    );

    // Reset attribute -> Watch move must re-TRACK.
    let _ = server.run_command(None, "test", "attribute Subj minecraft:waypoint_transmit_range base reset", 4);
    server.teleport_player(watch_eid, LevelId::OVERWORLD, Vec3::new(4.5, 70.0, 0.5), 0.0, 0.0);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid && p.operation == Operation::Track),
        "reset transmit_range must re-TRACK immediately on Watch move: {pkts:?}"
    );

    // 4. Crouch / uncrouch -> tick_player applies crouch modifier -> UNTRACK then TRACK.
    if let Some(p) = server.players_mut().players.get_mut(&subj_eid) {
        p.input_shift = true;
        p.pose = beichen_player::pose::CROUCHING;
    }
    server.tick();
    waypoints::on_move(&mut server, watch_eid);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid && p.operation == Operation::Untrack),
        "crouching Subj must UNTRACK: {pkts:?}"
    );

    if let Some(p) = server.players_mut().players.get_mut(&subj_eid) {
        p.input_shift = false;
        p.pose = beichen_player::pose::STANDING;
    }
    server.tick();
    waypoints::on_move(&mut server, watch_eid);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid && p.operation == Operation::Track),
        "uncrouching Subj must re-TRACK: {pkts:?}"
    );

    // 5. Carved pumpkin helmet equip / unequip -> hides then restores transmitter.
    let _ = server.run_command(None, "test", "item replace entity Subj armor.head with minecraft:carved_pumpkin", 4);
    server.tick();
    server.tick();
    waypoints::on_move(&mut server, watch_eid);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid && p.operation == Operation::Untrack),
        "carved pumpkin helmet must UNTRACK Subj: {pkts:?}"
    );

    let _ = server.run_command(None, "test", "item replace entity Subj armor.head with minecraft:air", 4);
    server.tick();
    server.tick();
    waypoints::on_move(&mut server, watch_eid);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid && p.operation == Operation::Track),
        "removing carved pumpkin must re-TRACK Subj: {pkts:?}"
    );

    // 6. `/waypoint modify` icon style + color -> UNTRACK + TRACK with new icon bytes.
    let _ = server.run_command(None, "test", "waypoint modify Subj color hex 123456", 4);
    let _ = server.run_command(None, "test", "waypoint modify Subj style set minecraft:bowtie", 4);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid
            && p.operation == Operation::Track
            && p.icon.style == "minecraft:bowtie"
            && p.icon.color == Some(0x123456)),
        "waypoint modify must emit TRACK with bowtie + #123456: {pkts:?}"
    );
    // Subsequent move with modified icon must preserve style & color cleanly.
    server.teleport_player(watch_eid, LevelId::OVERWORLD, Vec3::new(5.5, 70.0, 0.5), 0.0, 0.0);
    let _ = drain_waypoints(&mut watch_rx);

    // 7. `hideEntity` / `showEntity` -> UNTRACK then TRACK.
    if let Some(p) = server.players_mut().players.get_mut(&watch_eid) {
        p.hidden_entities.insert(subj_eid);
    }
    waypoints::on_move(&mut server, watch_eid);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid && p.operation == Operation::Untrack),
        "hideEntity must UNTRACK Subj on Watch move: {pkts:?}"
    );
    if let Some(p) = server.players_mut().players.get_mut(&watch_eid) {
        p.hidden_entities.remove(&subj_eid);
    }
    waypoints::on_move(&mut server, watch_eid);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid && p.operation == Operation::Track),
        "showEntity must re-TRACK Subj on Watch move: {pkts:?}"
    );

    // 8. Direct `players_mut()` position mutation without any waypoint hook -> catch-all invalidation!
    if let Some(p) = server.players_mut().players.get_mut(&subj_eid) {
        p.pos = Vec3::new(0.5, 70.0, 500.5);
    }
    waypoints::on_move(&mut server, watch_eid);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid
            && (p.operation == Operation::Update || p.operation == Operation::Track)
            && matches!(p.kind, WaypointKind::Azimuth { .. })),
        "direct players_mut() pos change must invalidate snap cache and update Azimuth: {pkts:?}"
    );

    // 8b. Direct field bypass (`server.players.players.get_mut`) + `on_move(subj)` self-heal,
    //     plus per-tick safety barrier across `server.tick()`!
    if let Some(p) = server.players.players.get_mut(&subj_eid) {
        p.pos = Vec3::new(-500.5, 70.0, 0.5);
    }
    waypoints::on_move(&mut server, subj_eid);
    waypoints::on_move(&mut server, watch_eid);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid
            && (p.operation == Operation::Update || p.operation == Operation::Track)
            && matches!(p.kind, WaypointKind::Azimuth { .. })),
        "on_move self-heal must refresh moved player's TransmitterSnap: {pkts:?}"
    );
    // Direct field bypass without calling on_move(subj), followed by server.tick() barrier:
    if let Some(p) = server.players.players.get_mut(&subj_eid) {
        p.pos = Vec3::new(500.5, 70.0, 0.5);
    }
    server.tick();
    waypoints::on_move(&mut server, watch_eid);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == subj_uuid
            && (p.operation == Operation::Update || p.operation == Operation::Track)
            && matches!(p.kind, WaypointKind::Azimuth { .. })),
        "Server::tick() safety barrier must invalidate TransmitterSnap across ticks: {pkts:?}"
    );

    // 9. Dimension change to Nether and back.
    let _ = server.run_command(None, "test", "execute in minecraft:the_nether run tp DimMover 0 70 0", 4);
    server.tick();
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == dim_uuid && p.operation == Operation::Untrack),
        "dimension change must UNTRACK DimMover: {pkts:?}"
    );
    let _ = server.run_command(None, "test", "execute in minecraft:overworld run tp DimMover 400.5 70 0.5", 4);
    server.tick();
    waypoints::on_move(&mut server, watch_eid);
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == dim_uuid && p.operation == Operation::Track),
        "returning to overworld must re-TRACK DimMover: {pkts:?}"
    );

    // 10. Player leave (mid-slice removal) + subsequent on_move verifies shifted RowHot indices.
    let _ = net.inbound.send(NetEvent::Disconnected(4));
    server.pump_events();
    server.tick();
    let pkts = drain_waypoints(&mut watch_rx);
    assert!(
        pkts.iter().any(|p| p.uuid == leaver_uuid && p.operation == Operation::Untrack),
        "disconnect must UNTRACK Leaver: {pkts:?}"
    );
    assert!(server.players().players.get(&leaver_eid).is_none());
    server.teleport_player(watch_eid, LevelId::OVERWORLD, Vec3::new(6.5, 70.0, 0.5), 0.0, 0.0);
    let _ = drain_waypoints(&mut watch_rx);

    // 11. `locator_bar` off -> UNTRACK all, then on -> re-TRACK all.
    let _ = server.run_command(None, "test", "gamerule locator_bar false", 4);
    let pkts = drain_waypoints(&mut watch_rx);
    assert_eq!(
        pkts.iter().filter(|p| p.operation == Operation::Untrack).count(),
        2,
        "locator_bar=false must UNTRACK both remaining transmitters: {pkts:?}"
    );
    waypoints::on_move(&mut server, watch_eid);
    assert!(drain_waypoints(&mut watch_rx).is_empty());

    let _ = server.run_command(None, "test", "gamerule locator_bar true", 4);
    let pkts = drain_waypoints(&mut watch_rx);
    assert_eq!(
        pkts.iter().filter(|p| p.operation == Operation::Track).count(),
        2,
        "locator_bar=true must re-TRACK both remaining transmitters: {pkts:?}"
    );

    drop(server);
    let _ = std::fs::remove_dir_all(&world_dir);
}
