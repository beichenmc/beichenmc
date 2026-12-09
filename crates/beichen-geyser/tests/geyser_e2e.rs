//! Comprehensive unit + live end-to-end integration tests for `beichen-geyser`.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use beichen_geyser::auth::{
    build_signed_test_login_packet, floodgate_uuid_from_xuid, make_java_username,
};
use beichen_geyser::chunk::translate_java_chunk_to_bedrock;
use beichen_geyser::config::{
    BedrockAuthType, CompressionAlgo, GeyserConfig, JavaForwardingMode, SignalingConfig,
    TransportMode,
};
use beichen_geyser::mapping::{java_text_to_bedrock_legacy, BedrockMappings, PLAYER_EYE_HEIGHT};
use beichen_geyser::nethernet::framing::{
    encode_stun_binding_response, parse_stun_binding_request, parse_stun_xor_mapped_address,
    segment_nethernet_message, NetherNetReassembler, STUN_BINDING_REQUEST, STUN_MAGIC_COOKIE,
};
use beichen_geyser::proto::batch::{decode_batch, encode_batch, RawBedrockPacket};
use beichen_geyser::proto::io::{BedrockReader, BedrockWriter, Vec2f, Vec3f};
use beichen_geyser::proto::nbt::{
    bedrock_block_state_hash, read_network_nbt_compound, write_network_nbt_compound,
};
use beichen_geyser::proto::packets::{
    encode_command_request, encode_player_auth_input, encode_request_network_settings,
    encode_resource_pack_client_response, encode_text, input_flags, BedrockTextType,
    PlayerAuthInputData, ResourcePackResponseStatus, PKT_ADD_ACTOR, PKT_BIOME_DEFINITION_LIST,
    PKT_CREATIVE_CONTENT, PKT_ITEM_REGISTRY, PKT_LEVEL_CHUNK, PKT_MOVE_PLAYER,
    PKT_NETWORK_SETTINGS, PKT_PLAY_STATUS, PKT_RESOURCE_PACKS_INFO, PKT_RESOURCE_PACK_STACK,
    PKT_START_GAME, PKT_TEXT, PKT_UPDATE_ATTRIBUTES, PKT_UPDATE_BLOCK,
};
use beichen_geyser::raknet::client::RakNetTestClient;
use beichen_geyser::raknet::codec::{
    decode_ack_or_nack, decode_frame_set, encode_ack_or_nack, encode_frame_set, Frame, FrameSet,
    Reliability, SplitInfo, ID_ACK,
};
use beichen_geyser::RunningGeyser;
use bytes::Bytes;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use hmac::{Hmac, Mac};
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_data::packets::{configuration, login, play};
use mc_nbt::{Compound, Tag};
use mc_protocol::packets::play_clientbound_ui as jui;
use mc_protocol::packets::play_clientbound_world as jw;
use mc_protocol::packets::play_serverbound as jsb;
use mc_protocol::text::{Text, TextColor};
use mc_protocol::{Angle, Identifier};
use mc_protocol::{Decode, Encode, VarInt};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

#[test]
fn raknet_frameset_and_ack_roundtrip() {
    let fs = FrameSet {
        sequence_number: 0x01_0203,
        frames: vec![Frame {
            reliability: Reliability::ReliableOrdered,
            reliable_index: Some(42),
            sequenced_index: None,
            ordered_index: Some(7),
            order_channel: 0,
            split: Some(SplitInfo {
                count: 3,
                id: 9,
                index: 1,
            }),
            payload: vec![0xDE, 0xAD, 0xBE, 0xEF],
        }],
    };
    let wire = encode_frame_set(&fs);
    assert_eq!(decode_frame_set(&wire).unwrap(), fs);

    let ack_wire = encode_ack_or_nack(ID_ACK, vec![1, 2, 3, 7, 10, 11]);
    let ranges = decode_ack_or_nack(&ack_wire).unwrap();
    assert_eq!(ranges.len(), 3);
    assert_eq!((ranges[0].start, ranges[0].end), (1, 3));
    assert_eq!((ranges[1].start, ranges[1].end), (7, 7));
    assert_eq!((ranges[2].start, ranges[2].end), (10, 11));
}

#[test]
fn bedrock_batch_uncompressed_zlib_and_snappy_roundtrip() {
    let pkts = vec![
        RawBedrockPacket::new(0x09, vec![1, 2, 3, 4, 5]),
        RawBedrockPacket::new(0x3A, vec![0xAA; 1024]),
    ];

    // Pre-compression batch
    let raw = encode_batch(&pkts, false, CompressionAlgo::None, 0).unwrap();
    assert_eq!(decode_batch(&raw, false).unwrap(), pkts);

    // Zlib raw deflate
    let zlib = encode_batch(&pkts, true, CompressionAlgo::Zlib, 1).unwrap();
    assert_eq!(zlib[1], 0x00);
    assert_eq!(decode_batch(&zlib, true).unwrap(), pkts);

    // Snappy
    let snappy = encode_batch(&pkts, true, CompressionAlgo::Snappy, 1).unwrap();
    assert_eq!(snappy[1], 0x01);
    assert_eq!(decode_batch(&snappy, true).unwrap(), pkts);

    // Uncompressed (below threshold)
    let none = encode_batch(&pkts, true, CompressionAlgo::Zlib, 65000).unwrap();
    assert_eq!(none[1], 0xFF);
    assert_eq!(decode_batch(&none, true).unwrap(), pkts);
}

#[test]
fn bedrock_network_nbt_and_fnv1a_block_hash() {
    let mut root = Compound::new();
    root.insert("name".to_string(), Tag::String("minecraft:stone".to_string()));
    root.insert("count".to_string(), Tag::Int(-42));
    root.insert("big".to_string(), Tag::Long(987_654_321_000));
    root.insert("ratio".to_string(), Tag::Float(1.5));

    let mut w = BedrockWriter::with_capacity(64);
    write_network_nbt_compound(&mut w, "", &root);
    let mut r = BedrockReader::new(w.as_slice());
    let (name, decoded) = read_network_nbt_compound(&mut r).unwrap();
    assert_eq!(name, "");
    assert_eq!(decoded, root);

    assert_eq!(bedrock_block_state_hash("minecraft:unknown", &[]), -2);
    assert_ne!(
        bedrock_block_state_hash("minecraft:air", &[]),
        bedrock_block_state_hash("minecraft:stone", &[])
    );
}

#[test]
fn floodgate_uuid_username_and_text_conversion() {
    let uuid = floodgate_uuid_from_xuid("2535400000000000").unwrap();
    assert_eq!(uuid.to_string(), "00000000-0000-0000-0009-01eed05d1000");

    assert_eq!(make_java_username("Cool Player", "B_", "_"), "B_Cool_Player");
    assert_eq!(
        make_java_username("VeryLongBedrockGamertag123", "B_", "_").len(),
        16
    );

    let mut txt = Text::literal("Hello ")
        .color(TextColor::Named("gold", 0xffaa00))
        .bold();
    txt.extra.push(Text::literal("Bedrock").color(TextColor::Rgb(0x55ff55)));
    let legacy = java_text_to_bedrock_legacy(&txt);
    assert!(legacy.contains("§6§lHello "));
    assert!(legacy.contains("§aBedrock"));
}

#[test]
fn nethernet_segmentation_and_stun_binding_roundtrip() {
    let big: Vec<u8> = (0..25_123).map(|i| (i % 251) as u8).collect();
    let segs = segment_nethernet_message(&big);
    assert_eq!(segs.len(), 3);
    assert_eq!(segs[0][0], 2);
    assert_eq!(segs[1][0], 1);
    assert_eq!(segs[2][0], 0);

    let mut reasm = NetherNetReassembler::default();
    assert!(reasm.push(&segs[0]).unwrap().is_none());
    assert!(reasm.push(&segs[1]).unwrap().is_none());
    let full = reasm.push(&segs[2]).unwrap().unwrap();
    assert_eq!(full, big);

    // STUN Binding Request -> Response
    let tx_id = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    let mut req = Vec::new();
    req.extend_from_slice(&STUN_BINDING_REQUEST.to_be_bytes());
    req.extend_from_slice(&0u16.to_be_bytes());
    req.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    req.extend_from_slice(&tx_id);
    let parsed = parse_stun_binding_request(&req).unwrap();
    assert_eq!(parsed.transaction_id, tx_id);

    let mapped = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42)), 54321);
    let resp = encode_stun_binding_response(&tx_id, mapped, Some("test-ice-password"));
    assert_eq!(parse_stun_xor_mapped_address(&resp), Some(mapped));
}

#[test]
fn java_chunk_sections_translate_to_bedrock_v9_subchunks() {
    // Build 2 Java sections: section 0 = single-valued stone (state id 1), section 1 = single-valued air (0).
    let mut java_sections = Vec::new();
    for state_id in [1i32, 0i32] {
        // non_empty_block_count: i16
        (if state_id == 0 { 0i16 } else { 4096i16 }).encode(&mut java_sections);
        // blocks PalettedContainer (bpe=0 single-valued)
        0u8.encode(&mut java_sections);
        VarInt(state_id).encode(&mut java_sections);
        // biomes PalettedContainer (bpe=0 single-valued = plains 1)
        0u8.encode(&mut java_sections);
        VarInt(1).encode(&mut java_sections);
    }

    let encoded = translate_java_chunk_to_bedrock(&java_sections, 2, -4).unwrap();
    // Trailing all-air section is trimmed, leaving 1 subchunk!
    assert_eq!(encoded.sub_chunk_count, 1);
    assert_eq!(encoded.payload[0], 9); // Bedrock subchunk v9
    assert_eq!(encoded.payload[1], 1); // 1 storage layer
    assert_eq!(encoded.payload[2] as i8, -4); // min_section_y
    assert_eq!(encoded.payload[3], 0x01); // single-valued network palette
    let maps = BedrockMappings::global();
    assert_ne!(maps.java_block_state_to_bedrock(1), maps.air_runtime_id);
}

// --- Helper for mock Java 26.3 backend in E2E test ---
async fn java_read_pkt(stream: &mut TcpStream, comp_on: bool) -> (i32, Vec<u8>) {
    let mut len = 0i32;
    for shift in (0..35).step_by(7) {
        let b = stream.read_u8().await.unwrap();
        len |= i32::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            break;
        }
    }
    let mut buf = vec![0u8; len as usize];
    stream.read_exact(&mut buf).await.unwrap();
    let raw = if comp_on {
        let mut r = buf.as_slice();
        let dlen = VarInt::decode(&mut r).unwrap().0;
        if dlen == 0 {
            r.to_vec()
        } else {
            let mut dec = ZlibDecoder::new(r);
            let mut out = Vec::new();
            dec.read_to_end(&mut out).unwrap();
            out
        }
    } else {
        buf
    };
    let mut r = raw.as_slice();
    let id = VarInt::decode(&mut r).unwrap().0;
    (id, r.to_vec())
}

async fn java_write_pkt(stream: &mut TcpStream, comp_threshold: i32, id: i32, body: &[u8]) {
    let mut payload = Vec::new();
    VarInt(id).encode(&mut payload);
    payload.extend_from_slice(body);
    let frame = if comp_threshold >= 0 {
        let mut inner = Vec::new();
        if payload.len() >= comp_threshold as usize {
            VarInt(payload.len() as i32).encode(&mut inner);
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(&payload).unwrap();
            inner.extend_from_slice(&enc.finish().unwrap());
        } else {
            VarInt(0).encode(&mut inner);
            inner.extend_from_slice(&payload);
        }
        inner
    } else {
        payload
    };
    let mut out = Vec::new();
    VarInt(frame.len() as i32).encode(&mut out);
    out.extend_from_slice(&frame);
    stream.write_all(&out).await.unwrap();
}

#[tokio::test]
async fn full_raknet_bedrock_and_nethernet_signaling_e2e() {
    let fwd_secret = "beichen-geyser-test-secret";

    // 1. Start mock Java 26.3 backend verifying Velocity Modern forwarding + full Play exchange.
    let java_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let java_addr = java_listener.local_addr().unwrap();

    let (java_events_tx, mut java_events_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    let backend_task = tokio::spawn(async move {
        let (mut s, _) = java_listener.accept().await.unwrap();
        // Handshake
        let (hid, _hbody) = java_read_pkt(&mut s, false).await;
        assert_eq!(hid, 0);
        // Login Hello
        let (lid, mut lbody) = java_read_pkt(&mut s, false).await;
        assert_eq!(lid, login::serverbound::HELLO);
        let mut lr = lbody.as_slice();
        let hello_name = mc_protocol::read_utf8(&mut lr, 16).unwrap();
        assert_eq!(hello_name, "B_Cool_Player");

        // Send Velocity Modern CustomQuery
        let mut q = Vec::new();
        VarInt(77).encode(&mut q);
        mc_protocol::write_utf8(&mut q, "velocity:player_info", 256);
        java_write_pkt(&mut s, -1, login::clientbound::CUSTOM_QUERY, &q).await;

        let (aid, abody) = java_read_pkt(&mut s, false).await;
        assert_eq!(aid, login::serverbound::CUSTOM_QUERY_ANSWER);
        let mut ar = abody.as_slice();
        assert_eq!(VarInt::decode(&mut ar).unwrap().0, 77);
        assert!(bool::decode(&mut ar).unwrap());
        let sig = &ar[..32];
        let payload = &ar[32..];
        let mut mac = Hmac::<Sha256>::new_from_slice(fwd_secret.as_bytes()).unwrap();
        mac.update(payload);
        assert_eq!(mac.finalize().into_bytes().as_slice(), sig);
        let mut pr = payload;
        assert_eq!(VarInt::decode(&mut pr).unwrap().0, 1);
        let _ip = mc_protocol::read_utf8(&mut pr, 64).unwrap();
        let fwd_uuid = Uuid::decode(&mut pr).unwrap();
        let fwd_name = mc_protocol::read_utf8(&mut pr, 16).unwrap();
        assert_eq!(fwd_uuid.to_string(), "00000000-0000-0000-0009-01eed05d1000");
        assert_eq!(fwd_name, "B_Cool_Player");
        let _ = java_events_tx.send(format!("LOGIN:{fwd_name}:{fwd_uuid}"));

        // Stage Java zlib compression (threshold = 64) under 26.4 deferred options protocol
        let mut comp = Vec::new();
        VarInt(64).encode(&mut comp);
        java_write_pkt(&mut s, -1, login::clientbound::SETUP_COMPRESSION, &comp).await;

        // Send LoginFinished (still uncompressed; carries session_id + FLAG_COMPRESSION)
        let mut fin = Vec::new();
        fwd_uuid.encode(&mut fin);
        mc_protocol::write_utf8(&mut fin, &fwd_name, 16);
        VarInt(0).encode(&mut fin);
        Uuid::new_v4().encode(&mut fin);
        mc_protocol::packets::login::connection_options::FLAG_COMPRESSION.encode(&mut fin);
        java_write_pkt(&mut s, -1, login::clientbound::LOGIN_FINISHED, &fin).await;

        let (ack_id, _) = java_read_pkt(&mut s, false).await;
        assert_eq!(ack_id, login::serverbound::LOGIN_ACKNOWLEDGED);

        // Configuration: receive ClientInformation, send FinishConfiguration
        let (ci_id, _) = java_read_pkt(&mut s, true).await;
        assert_eq!(ci_id, configuration::serverbound::CLIENT_INFORMATION);
        java_write_pkt(&mut s, 64, configuration::clientbound::FINISH_CONFIGURATION, &[]).await;
        let (fc_id, _) = java_read_pkt(&mut s, true).await;
        assert_eq!(fc_id, configuration::serverbound::FINISH_CONFIGURATION);

        // Play phase! Send Login, PlayerPosition, LevelChunkWithLight, BlockUpdate, AddEntity, SetHealth, SystemChat
        let login_pkt = jw::Login {
            player_id: 42,
            hardcore: false,
            levels: vec![Identifier::new("minecraft", "overworld")],
            max_players: 100,
            chunk_radius: 8,
            simulation_distance: 8,
            reduced_debug_info: false,
            show_death_screen: true,
            do_limited_crafting: false,
            common: jw::CommonPlayerSpawnInfo {
                dimension_type: 0,
                dimension: Identifier::new("minecraft", "overworld"),
                game_type: jw::GameType(0),
                previous_game_type: None,
                is_flat: false,
                last_death_location: None,
                portal_cooldown: 0,
                sea_level: 63,
            },
            online_mode: false,
            enforces_secure_chat: false,
        };
        let mut body = Vec::new();
        login_pkt.encode(&mut body);
        java_write_pkt(&mut s, 64, play::clientbound::LOGIN, &body).await;

        let pos_pkt = jw::PlayerPosition {
            teleport_id: 5,
            change: jw::PositionMoveRotation {
                pos: Vec3::new(10.0, 64.0, -5.0),
                delta: Vec3::ZERO,
                y_rot: 90.0,
                x_rot: 15.0,
            },
            relatives: jw::Relatives(0),
        };
        body.clear();
        pos_pkt.encode(&mut body);
        java_write_pkt(&mut s, 64, play::clientbound::PLAYER_POSITION, &body).await;

        // Chunk with 1 non-empty stone section
        let mut chunk_data = Vec::new();
        VarInt(0).encode(&mut chunk_data); // 0 heightmaps
        let mut sec = Vec::new();
        4096i16.encode(&mut sec);
        0u8.encode(&mut sec);
        VarInt(1).encode(&mut sec);
        0u8.encode(&mut sec);
        VarInt(1).encode(&mut sec);
        VarInt(sec.len() as i32).encode(&mut chunk_data);
        chunk_data.extend_from_slice(&sec);
        VarInt(0).encode(&mut chunk_data); // 0 block entities
        let chunk_pkt = jw::LevelChunkWithLight {
            x: 0,
            z: 0,
            data: Bytes::from(chunk_data),
        };
        body.clear();
        chunk_pkt.encode(&mut body);
        java_write_pkt(&mut s, 64, play::clientbound::LEVEL_CHUNK_WITH_LIGHT, &body).await;

        // BlockUpdate
        let bu = jw::BlockUpdate {
            pos: BlockPos::new(10, 63, -5),
            state: BlockState(1),
        };
        body.clear();
        bu.encode(&mut body);
        java_write_pkt(&mut s, 64, play::clientbound::BLOCK_UPDATE, &body).await;

        // AddEntity (zombie)
        let zombie_type = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:zombie").unwrap_or(1);
        let ae = jw::AddEntity {
            id: 99,
            uuid: Uuid::new_v4(),
            entity_type: zombie_type,
            x: 12.0,
            y: 64.0,
            z: -5.0,
            movement: Vec3::ZERO,
            x_rot: Angle(0),
            y_rot: Angle(0),
            y_head_rot: Angle(0),
            data: 0,
        };
        body.clear();
        ae.encode(&mut body);
        java_write_pkt(&mut s, 64, play::clientbound::ADD_ENTITY, &body).await;

        // SetHealth + SystemChat
        let sh = jw::SetHealth {
            health: 18.0,
            food: 16,
            saturation: 4.0,
        };
        body.clear();
        sh.encode(&mut body);
        java_write_pkt(&mut s, 64, play::clientbound::SET_HEALTH, &body).await;

        let sc = jui::SystemChat {
            content: Text::literal("Welcome Bedrock!").color(TextColor::Named("green", 0x55ff55)),
            overlay: false,
        };
        body.clear();
        sc.encode(&mut body);
        java_write_pkt(&mut s, 64, play::clientbound::SYSTEM_CHAT, &body).await;

        // Read clientbound-translated Java C2S packets until we see AcceptTeleportation, MovePlayerPosRot, Chat, and ChatCommand!
        for _ in 0..20 {
            let Ok((pid, pbody)) =
                tokio::time::timeout(Duration::from_secs(3), java_read_pkt(&mut s, true)).await
            else {
                break;
            };
            let mut pr = pbody.as_slice();
            match pid {
                x if x == play::serverbound::ACCEPT_TELEPORTATION => {
                    let tp = jsb::AcceptTeleportation::decode(&mut pr).unwrap();
                    let _ = java_events_tx.send(format!("TP_ACK:{}", tp.id));
                }
                x if x == play::serverbound::MOVE_PLAYER_POS_ROT => {
                    let mv = jsb::MovePlayerPosRot::decode(&mut pr).unwrap();
                    let _ = java_events_tx.send(format!(
                        "MOVE:{:.1},{:.2},{:.1}",
                        mv.x, mv.y, mv.z
                    ));
                }
                x if x == play::serverbound::PLAYER_COMMAND => {
                    let pc = jsb::PlayerCommand::decode(&mut pr).unwrap();
                    let _ = java_events_tx.send(format!("PCMD:{}", pc.action));
                }
                x if x == play::serverbound::CHAT => {
                    let ch = jsb::Chat::decode(&mut pr).unwrap();
                    let _ = java_events_tx.send(format!("CHAT:{}", ch.message));
                }
                x if x == play::serverbound::CHAT_COMMAND => {
                    let cmd = jsb::ChatCommand::decode(&mut pr).unwrap();
                    let _ = java_events_tx.send(format!("CMD:{}", cmd.command));
                    break;
                }
                _ => {}
            }
        }
        lbody.clear();
    });

    // 2. Start RunningGeyser in `Both` mode (RakNet UDP + NetherNet builtin HTTP signaling TCP)!
    let (login_pkt, test_root_key, client_sk) =
        beichen_geyser::auth::build_signed_test_login_packet_with_key(
            944,
            "Cool Player",
            "2535400000000000",
            Uuid::new_v4(),
        );
    let geyser_cfg = GeyserConfig {
        enabled: true,
        bind: "127.0.0.1:0".to_string(),
        transport: TransportMode::Both,
        signaling: SignalingConfig {
            mode: "builtin".to_string(),
            advertise_addresses: vec!["127.0.0.1".to_string()],
            http_bind: Some("127.0.0.1:0".to_string()),
            ..SignalingConfig::default()
        },
        java_backend: java_addr.to_string(),
        forwarding_mode: JavaForwardingMode::Modern,
        forwarding_secret: Some(fwd_secret.to_string()),
        auth_type: BedrockAuthType::Floodgate,
        username_prefix: "B_".to_string(),
        replace_spaces: "_".to_string(),
        motd_line1: "BeichenMC Test".to_string(),
        motd_line2: "Rust Geyser".to_string(),
        compression: CompressionAlgo::Zlib,
        compression_threshold: 64,
        test_root_key_b64: Some(test_root_key),
        ..GeyserConfig::default()
    };

    let running = RunningGeyser::start(geyser_cfg).await.unwrap();
    let raknet_addr = running.raknet_addr.unwrap();
    let signaling_addr = running.signaling_addr.unwrap();

    // 3. Test NetherNet Built-in HTTP Signaling (GET status + POST CONNECTREQUEST -> SDP Answer)
    {
        let mut http = TcpStream::connect(signaling_addr).await.unwrap();
        http.write_all(b"GET /status HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut resp = Vec::new();
        http.read_to_end(&mut resp).await.unwrap();
        let text = String::from_utf8_lossy(&resp);
        assert!(text.contains("200 OK") && text.contains("BeichenMC Test"));

        let mut http2 = TcpStream::connect(signaling_addr).await.unwrap();
        let offer_body = "CONNECTREQUEST 98765 v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\n";
        let req = format!(
            "POST /signal HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{offer_body}",
            offer_body.len()
        );
        http2.write_all(req.as_bytes()).await.unwrap();
        let mut resp2 = Vec::new();
        http2.read_to_end(&mut resp2).await.unwrap();
        let text2 = String::from_utf8_lossy(&resp2);
        assert!(
            text2.contains("CONNECTRESPONSE 98765")
                && text2.contains("a=ice-ufrag:")
                && text2.contains("a=fingerprint:sha-256")
                && text2.contains("typ host"),
            "unexpected NetherNet SDP answer: {text2}"
        );
    }

    // 4. Test RakNet v11 UnconnectedPing MOTD
    let motd = RakNetTestClient::ping(raknet_addr).await.unwrap();
    assert!(
        motd.starts_with("MCPE;BeichenMC Test;2225;1.26.66;"),
        "unexpected RakNet MOTD: {motd}"
    );

    // 5. Connect full synthetic RakNet v11 + Bedrock 26.10 client!
    let mut client = RakNetTestClient::connect(raknet_addr).await.unwrap();

    // RequestNetworkSettings (uncompressed pre-settings batch)
    let rns = encode_batch(
        &[encode_request_network_settings(944)],
        false,
        CompressionAlgo::None,
        0,
    )
    .unwrap();
    client.send_reliable(rns).await.unwrap();
    let ns_raw = client.recv_payload(Duration::from_secs(2)).await.unwrap();
    let ns_pkts = decode_batch(&ns_raw, false).unwrap();
    assert_eq!(ns_pkts[0].id, PKT_NETWORK_SETTINGS);

    // Login (now compressed & ES384-signed!)
    let login_batch = encode_batch(&[login_pkt], true, CompressionAlgo::Zlib, 64).unwrap();
    client.send_reliable(login_batch).await.unwrap();

    // Expect ServerToClientHandshake (0x03) -> complete P-384 ECDH + AES-256-CTR -> send ClientToServerHandshake (0x04)
    let hs_raw = client.recv_payload(Duration::from_secs(2)).await.unwrap();
    let hs_pkts = decode_batch(&hs_raw, true).unwrap();
    assert_eq!(
        hs_pkts[0].id,
        beichen_geyser::proto::packets::PKT_SERVER_TO_CLIENT_HANDSHAKE
    );
    let hs_jwt = beichen_geyser::proto::packets::decode_server_to_client_handshake(&hs_pkts[0].body)
        .unwrap();
    let mut client_cipher =
        beichen_geyser::crypto::client_complete_handshake(&client_sk, &hs_jwt).unwrap();
    let c2s_hs = beichen_geyser::proto::batch::encode_batch_with_cipher(
        &[beichen_geyser::proto::packets::encode_client_to_server_handshake()],
        true,
        CompressionAlgo::Zlib,
        64,
        Some(&mut client_cipher),
    )
    .unwrap();
    client.send_reliable(c2s_hs).await.unwrap();

    // Expect PlayStatus(LoginSuccess) + ResourcePacksInfo (now AES-256-CTR encrypted!)
    let mut saw_rp_info = false;
    for _ in 0..4 {
        let b = client.recv_payload(Duration::from_secs(2)).await.unwrap();
        for p in beichen_geyser::proto::batch::decode_batch_with_cipher(
            &b,
            true,
            Some(&mut client_cipher),
        )
        .unwrap()
        {
            if p.id == PKT_RESOURCE_PACKS_INFO {
                saw_rp_info = true;
            }
        }
        if saw_rp_info {
            break;
        }
    }
    assert!(saw_rp_info, "must receive ResourcePacksInfo");

    // Respond HaveAllPacks -> expect ResourcePackStack -> respond Completed (encrypted)
    let have_all = beichen_geyser::proto::batch::encode_batch_with_cipher(
        &[encode_resource_pack_client_response(
            ResourcePackResponseStatus::HaveAllPacks,
        )],
        true,
        CompressionAlgo::Zlib,
        64,
        Some(&mut client_cipher),
    )
    .unwrap();
    client.send_reliable(have_all).await.unwrap();

    let stack_raw = client.recv_payload(Duration::from_secs(2)).await.unwrap();
    let stack_pkts = beichen_geyser::proto::batch::decode_batch_with_cipher(
        &stack_raw,
        true,
        Some(&mut client_cipher),
    )
    .unwrap();
    assert!(stack_pkts.iter().any(|p| p.id == PKT_RESOURCE_PACK_STACK));

    let completed = beichen_geyser::proto::batch::encode_batch_with_cipher(
        &[encode_resource_pack_client_response(
            ResourcePackResponseStatus::Completed,
        )],
        true,
        CompressionAlgo::Zlib,
        64,
        Some(&mut client_cipher),
    )
    .unwrap();
    client.send_reliable(completed).await.unwrap();

    // 6. Receive translated Java Play packets on Bedrock (AES-256-CTR encrypted)!
    let mut seen_ids = std::collections::HashSet::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        if let Ok(raw) = client.recv_payload(Duration::from_millis(250)).await {
            for p in beichen_geyser::proto::batch::decode_batch_with_cipher(
                &raw,
                true,
                Some(&mut client_cipher),
            )
            .unwrap()
            {
                seen_ids.insert(p.id);
            }
        }
        if seen_ids.contains(&PKT_START_GAME)
            && seen_ids.contains(&PKT_LEVEL_CHUNK)
            && seen_ids.contains(&PKT_UPDATE_BLOCK)
            && seen_ids.contains(&PKT_ADD_ACTOR)
            && seen_ids.contains(&PKT_UPDATE_ATTRIBUTES)
            && seen_ids.contains(&PKT_TEXT)
        {
            break;
        }
    }

    for required in [
        PKT_START_GAME,
        PKT_BIOME_DEFINITION_LIST,
        PKT_CREATIVE_CONTENT,
        PKT_ITEM_REGISTRY,
        PKT_PLAY_STATUS,
        PKT_MOVE_PLAYER,
        PKT_LEVEL_CHUNK,
        PKT_UPDATE_BLOCK,
        PKT_ADD_ACTOR,
        PKT_UPDATE_ATTRIBUTES,
        PKT_TEXT,
    ] {
        assert!(
            seen_ids.contains(&required),
            "Bedrock client missing packet 0x{required:02X}; saw: {seen_ids:?}"
        );
    }

    // 7. Send Bedrock PlayerAuthInput (movement + sprint) + Chat + CommandRequest -> verify Java receives them!
    let c2s_batch = beichen_geyser::proto::batch::encode_batch_with_cipher(
        &[
            encode_player_auth_input(&PlayerAuthInputData {
                pitch: 5.0,
                yaw: 180.0,
                position: Vec3f::new(15.5, 65.0 + PLAYER_EYE_HEIGHT, -3.5),
                move_vec: Vec2f { x: 0.0, y: 1.0 },
                head_yaw: 180.0,
                input_flags: input_flags::START_SPRINTING | input_flags::SPRINTING,
                input_mode: 1,
                play_mode: 0,
                interaction_model: 0,
                tick: 10,
                delta: Vec3f::ZERO,
                ..Default::default()
            }),
            encode_text(BedrockTextType::Chat, "Cool Player", "hola desde bedrock"),
            encode_command_request("/uhc status"),
        ],
        true,
        CompressionAlgo::Zlib,
        64,
        Some(&mut client_cipher),
    )
    .unwrap();
    client.send_reliable(c2s_batch).await.unwrap();

    backend_task.await.unwrap();

    let mut events = Vec::new();
    while let Ok(ev) = java_events_rx.try_recv() {
        events.push(ev);
    }
    assert!(events.contains(&"LOGIN:B_Cool_Player:00000000-0000-0000-0009-01eed05d1000".to_string()));
    assert!(events.contains(&"TP_ACK:5".to_string()));
    assert!(events.contains(&"MOVE:15.5,65.00,-3.5".to_string()), "events: {events:?}");
    assert!(events.contains(&"PCMD:1".to_string()), "events: {events:?}");
    assert!(events.contains(&"CHAT:hola desde bedrock".to_string()), "events: {events:?}");
    assert!(events.contains(&"CMD:uhc status".to_string()), "events: {events:?}");

    client.disconnect().await;
    running.shutdown().await;
}

#[tokio::test]
async fn full_nethernet_webrtc_to_java_26_3_e2e() {
    use beichen_geyser::nethernet::webrtc::{is_webrtc_udp, NetherNetTestClient};

    // Quick demux unit checks: STUN & DTLS -> true; RakNet UnconnectedPing / FrameSet / ACK -> false.
    let mut stun_pkt = [0u8; 20];
    stun_pkt[1] = 0x01;
    stun_pkt[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    assert!(is_webrtc_udp(&stun_pkt));
    let mut dtls_pkt = [0u8; 16];
    dtls_pkt[0] = 22; // DTLS handshake record
    assert!(is_webrtc_udp(&dtls_pkt));
    assert!(!is_webrtc_udp(&[0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    assert!(!is_webrtc_udp(&[0x84, 0, 0, 0, 0x60, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0xFE]));
    assert!(!is_webrtc_udp(&[0xC0, 0, 1, 1, 0, 0, 0]));

    // 1. Mock Java 26.3 backend (offline/none forwarding, verifies full Bedrock->Java flow over WebRTC!)
    let java_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let java_addr = java_listener.local_addr().unwrap();
    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    let backend = tokio::spawn(async move {
        let (mut s, _) = java_listener.accept().await.unwrap();
        let (hid, _) = java_read_pkt(&mut s, false).await;
        assert_eq!(hid, 0);
        let (lid, lbody) = java_read_pkt(&mut s, false).await;
        assert_eq!(lid, login::serverbound::HELLO);
        let mut lr = lbody.as_slice();
        let name = mc_protocol::read_utf8(&mut lr, 16).unwrap();
        let uuid = Uuid::decode(&mut lr).unwrap();
        assert_eq!(name, "B_Nether_User");
        let _ = ev_tx.send(format!("WEBRTC_LOGIN:{name}:{uuid}"));

        // LoginFinished -> LoginAcknowledged -> Configuration -> Play
        let mut fin = Vec::new();
        uuid.encode(&mut fin);
        mc_protocol::write_utf8(&mut fin, &name, 16);
        VarInt(0).encode(&mut fin);
        Uuid::new_v4().encode(&mut fin);
        0u8.encode(&mut fin);
        java_write_pkt(&mut s, -1, login::clientbound::LOGIN_FINISHED, &fin).await;
        assert_eq!(java_read_pkt(&mut s, false).await.0, login::serverbound::LOGIN_ACKNOWLEDGED);
        assert_eq!(java_read_pkt(&mut s, false).await.0, configuration::serverbound::CLIENT_INFORMATION);
        java_write_pkt(&mut s, -1, configuration::clientbound::FINISH_CONFIGURATION, &[]).await;
        assert_eq!(
            java_read_pkt(&mut s, false).await.0,
            configuration::serverbound::FINISH_CONFIGURATION
        );

        let login_pkt = jw::Login {
            player_id: 7,
            hardcore: false,
            levels: vec![Identifier::new("minecraft", "overworld")],
            max_players: 100,
            chunk_radius: 6,
            simulation_distance: 6,
            reduced_debug_info: false,
            show_death_screen: true,
            do_limited_crafting: false,
            common: jw::CommonPlayerSpawnInfo {
                dimension_type: 0,
                dimension: Identifier::new("minecraft", "overworld"),
                game_type: jw::GameType(0),
                previous_game_type: None,
                is_flat: false,
                last_death_location: None,
                portal_cooldown: 0,
                sea_level: 63,
            },
            online_mode: false,
            enforces_secure_chat: false,
        };
        let mut body = Vec::new();
        login_pkt.encode(&mut body);
        java_write_pkt(&mut s, -1, play::clientbound::LOGIN, &body).await;

        let sc = jui::SystemChat {
            content: Text::literal("Hello over WebRTC!").color(TextColor::Named("gold", 0xffaa00)),
            overlay: false,
        };
        body.clear();
        sc.encode(&mut body);
        java_write_pkt(&mut s, -1, play::clientbound::SYSTEM_CHAT, &body).await;

        // Wait for Bedrock client's Chat & CommandRequest arriving via WebRTC ReliableDataChannel!
        for _ in 0..10 {
            let Ok((pid, pbody)) =
                tokio::time::timeout(Duration::from_secs(5), java_read_pkt(&mut s, false)).await
            else {
                break;
            };
            let mut pr = pbody.as_slice();
            match pid {
                x if x == play::serverbound::CHAT => {
                    let ch = jsb::Chat::decode(&mut pr).unwrap();
                    let _ = ev_tx.send(format!("WEBRTC_CHAT:{}", ch.message));
                }
                x if x == play::serverbound::CHAT_COMMAND => {
                    let cmd = jsb::ChatCommand::decode(&mut pr).unwrap();
                    let _ = ev_tx.send(format!("WEBRTC_CMD:{}", cmd.command));
                    break;
                }
                _ => {}
            }
        }
    });

    // 2. Start RunningGeyser in `Both` mode (shared UDP socket demuxing RakNet + WebRTC!)
    let (login_pkt, test_root_key) =
        build_signed_test_login_packet(944, "Nether User", "2535400000000000", Uuid::new_v4());
    let geyser_cfg = GeyserConfig {
        enabled: true,
        bind: "127.0.0.1:0".to_string(),
        transport: TransportMode::Both,
        signaling: SignalingConfig {
            mode: "builtin".to_string(),
            advertise_addresses: vec!["127.0.0.1".to_string()],
            http_bind: Some("127.0.0.1:0".to_string()),
            ..SignalingConfig::default()
        },
        java_backend: java_addr.to_string(),
        forwarding_mode: JavaForwardingMode::None,
        auth_type: BedrockAuthType::Floodgate,
        username_prefix: "B_".to_string(),
        replace_spaces: "_".to_string(),
        compression: CompressionAlgo::Snappy,
        compression_threshold: 64,
        test_root_key_b64: Some(test_root_key),
        ..GeyserConfig::default()
    };

    let running = RunningGeyser::start(geyser_cfg).await.unwrap();
    let sig_addr = running.signaling_addr.unwrap();

    // 3. Connect real str0m WebRTC client over HTTP signaling + localhost UDP (ICE + DTLS + SCTP!)
    let mut rtc_client = NetherNetTestClient::connect(sig_addr, 424242)
        .await
        .expect("real WebRTC ICE+DTLS+SCTP DataChannel handshake");

    // 4. Speak Bedrock 26.10 over ReliableDataChannel (with Snappy compression!)
    let rns = encode_batch(
        &[encode_request_network_settings(944)],
        false,
        CompressionAlgo::None,
        0,
    )
    .unwrap();
    rtc_client.send_bedrock(&rns).await.unwrap();
    let ns_raw = rtc_client.recv_bedrock(Duration::from_secs(3)).await.unwrap();
    assert_eq!(decode_batch(&ns_raw, false).unwrap()[0].id, PKT_NETWORK_SETTINGS);

    let login_b = encode_batch(&[login_pkt], true, CompressionAlgo::Snappy, 64).unwrap();
    rtc_client.send_bedrock(&login_b).await.unwrap();

    let mut saw_rp = false;
    for _ in 0..4 {
        let raw = rtc_client.recv_bedrock(Duration::from_secs(3)).await.unwrap();
        if decode_batch(&raw, true)
            .unwrap()
            .iter()
            .any(|p| p.id == PKT_RESOURCE_PACKS_INFO)
        {
            saw_rp = true;
            break;
        }
    }
    assert!(saw_rp);

    let have_all = encode_batch(
        &[encode_resource_pack_client_response(
            ResourcePackResponseStatus::HaveAllPacks,
        )],
        true,
        CompressionAlgo::Snappy,
        64,
    )
    .unwrap();
    rtc_client.send_bedrock(&have_all).await.unwrap();
    let stack = rtc_client.recv_bedrock(Duration::from_secs(3)).await.unwrap();
    assert!(decode_batch(&stack, true)
        .unwrap()
        .iter()
        .any(|p| p.id == PKT_RESOURCE_PACK_STACK));

    let done = encode_batch(
        &[encode_resource_pack_client_response(
            ResourcePackResponseStatus::Completed,
        )],
        true,
        CompressionAlgo::Snappy,
        64,
    )
    .unwrap();
    rtc_client.send_bedrock(&done).await.unwrap();

    // Receive StartGame + Text over real WebRTC SCTP!
    let mut seen = std::collections::HashSet::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(raw) = rtc_client.recv_bedrock(Duration::from_millis(250)).await {
            for p in decode_batch(&raw, true).unwrap() {
                seen.insert(p.id);
            }
        }
        if seen.contains(&PKT_START_GAME) && seen.contains(&PKT_TEXT) {
            break;
        }
    }
    assert!(seen.contains(&PKT_START_GAME), "missing StartGame over WebRTC: {seen:?}");
    assert!(seen.contains(&PKT_TEXT), "missing SystemChat Text over WebRTC: {seen:?}");

    // Send chat + command over real WebRTC -> verify Java 26.3 backend receives both!
    let c2s = encode_batch(
        &[
            encode_text(BedrockTextType::Chat, "Nether User", "webrtc works!"),
            encode_command_request("/voicechat status"),
        ],
        true,
        CompressionAlgo::Snappy,
        64,
    )
    .unwrap();
    rtc_client.send_bedrock(&c2s).await.unwrap();

    backend.await.unwrap();

    let mut events = Vec::new();
    while let Ok(ev) = ev_rx.try_recv() {
        events.push(ev);
    }
    assert!(events.contains(&"WEBRTC_LOGIN:B_Nether_User:00000000-0000-0000-0009-01eed05d1000".to_string()));
    assert!(events.contains(&"WEBRTC_CHAT:webrtc works!".to_string()));
    assert!(events.contains(&"WEBRTC_CMD:voicechat status".to_string()));

    running.shutdown().await;
}
