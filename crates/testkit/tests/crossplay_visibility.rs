//! Crossplay visibility, MOTD ping, Floodgate/OIDC identity, P-384 ECDH encryption,
//! and Java <-> Bedrock chat parity.

use beichen_bedrock::auth::{
    build_oidc_es384_test_login_packet, parse_login_identity_full,
};
use beichen_bedrock::config::{BedrockAuthType, CompressionAlgo, GeyserConfig};
use beichen_bedrock::crypto::{client_complete_handshake, server_initiate_handshake};
use beichen_bedrock::proto::batch::{
    decode_batch_with_cipher, encode_batch_with_cipher, RawBedrockPacket,
};
use beichen_bedrock::proto::codec::PROTOCOL_2225;
use beichen_bedrock::proto::packets::{
    decode_login, encode_text, BedrockTextType, PKT_BIOME_DEFINITION_LIST, PKT_CREATIVE_CONTENT,
    PKT_ITEM_REGISTRY, PKT_LEVEL_CHUNK, PKT_PLAY_STATUS, PKT_START_GAME, PKT_TEXT,
};
use beichen_testkit::{BedrockBridge, FakeBedrockClient, FakeClient, TestServer};

#[test]
fn raknet_motd_ping_reports_beichen_banner() {
    let srv = TestServer::new().expect("boot test server");
    let bridge = BedrockBridge::start_for(&srv).expect("start bedrock bridge");
    let motd = FakeBedrockClient::ping(&srv, bridge.raknet_addr).expect("raknet ping");
    assert!(
        motd.starts_with("MCPE;BeichenMC Crossplay QA;"),
        "unexpected MOTD: {motd}"
    );
    bridge.shutdown(&srv);
}

#[test]
fn oidc_es384_login_and_ecdh_aes256_ctr_batch_roundtrip_protocol_2225() {
    let (login_pkt, jwks, client_sk) =
        build_oidc_es384_test_login_packet(PROTOCOL_2225, "OidcHero", "2535400000099001");
    let login_data = decode_login(&login_pkt.body).expect("decode Login");
    assert_eq!(login_data.protocol_version, PROTOCOL_2225);

    let cfg = GeyserConfig {
        auth_type: BedrockAuthType::Online,
        ..GeyserConfig::default()
    };
    let identity = parse_login_identity_full(&login_data, &cfg, "", Some(&jwks))
        .expect("OIDC ES384 login must verify cleanly");
    assert!(identity.authenticated_via_oidc);
    assert_eq!(identity.bedrock_name, "OidcHero");
    assert_eq!(identity.xuid, "2535400000099001");
    assert!(
        !identity.client_public_key_b64.is_empty(),
        "OIDC identity must carry client P-384 public key"
    );

    // Full P-384 ECDH + ES384 ServerToClientHandshake -> AES-256-CTR continuous stream roundtrip
    let mut srv_bundle =
        server_initiate_handshake(&identity.client_public_key_b64).expect("server handshake");
    let mut cli_cipher = client_complete_handshake(&client_sk, &srv_bundle.handshake_jwt)
        .expect("client handshake");

    let sample = encode_text(BedrockTextType::Chat, "OidcHero", "encrypted hello");
    let wire = encode_batch_with_cipher(
        &[sample.clone()],
        true,
        CompressionAlgo::Zlib,
        64,
        Some(&mut srv_bundle.cipher),
    )
    .expect("encrypt server batch");
    let decoded = decode_batch_with_cipher(&wire, true, Some(&mut cli_cipher))
        .expect("decrypt client batch");
    assert_eq!(decoded, vec![sample]);
    let _ = RawBedrockPacket::new(PKT_TEXT, Vec::new());
}

#[test]
fn java_and_bedrock_join_and_exchange_chat() {
    let mut srv = TestServer::new().expect("boot test server");
    let mut java = FakeClient::connect(&mut srv, "JavaHero");
    assert!(java.joined, "Java client failed to join: {:?}", java.kicked);
    let (bridge, mut bedrock) =
        FakeBedrockClient::join_single(&mut srv, "BedrockPal", "2535400000001001")
            .expect("join bedrock client");
    // Pump ticks so off-thread chunk framing flushes initial LevelChunk (0x3A) packets.
    bedrock.pump(&mut srv, 15).expect("pump initial chunks");

    // Verify Bedrock received all core spawn/registry packets.
    for required in [
        PKT_START_GAME,
        PKT_BIOME_DEFINITION_LIST,
        PKT_CREATIVE_CONTENT,
        PKT_ITEM_REGISTRY,
        PKT_PLAY_STATUS,
        PKT_LEVEL_CHUNK,
    ] {
        assert!(
            bedrock.has_packet(required),
            "Bedrock client missing packet 0x{required:02X}; seen={:?}",
            bedrock.seen_ids
        );
    }

    // Verify both players are online on the authoritative Java server.
    assert!(
        srv.server.players.conn_eid.len() >= 2,
        "expected >=2 players (Java + Bedrock), got {}",
        srv.server.players.conn_eid.len()
    );

    // Java sees Bedrock peer!
    java.sync(&mut srv, 5);
    assert!(
        java.sees("B_BedrockPal").is_some(),
        "Java client does not see Bedrock peer B_BedrockPal: {:?}",
        java.players
    );

    // Java sends chat + server broadcasts system chat -> Bedrock receives PKT_TEXT.
    bedrock.clear_inbox();
    java.chat_send(&mut srv, "hello from java");
    srv.cmd("tellraw @a \"hello from server\"");
    for _ in 0..25 {
        bedrock.pump(&mut srv, 1).expect("pump ticks");
        if bedrock.has_packet(PKT_TEXT) {
            break;
        }
        let _ = bedrock.drain_once(&srv, std::time::Duration::from_millis(25));
        if bedrock.has_packet(PKT_TEXT) {
            break;
        }
    }
    assert!(
        bedrock.has_packet(PKT_TEXT),
        "Bedrock did not receive Text packet from chat broadcast; inbox_ids={:?}",
        bedrock.inbox.iter().map(|p| p.id).collect::<Vec<_>>()
    );

    // Bedrock sends chat -> server processes without disconnecting either client.
    bedrock
        .send_chat(&srv, "hello from bedrock")
        .expect("send bedrock chat");
    bedrock.pump(&mut srv, 10).expect("pump ticks");
    assert!(srv.server.players.conn_eid.len() >= 2);

    bedrock.disconnect(&srv);
    bridge.shutdown(&srv);
}

#[test]
fn native_bedrock_2225_ecdh_direct_crossplay_e2e() {
    use beichen_bedrock::proto::inventory::{
        encode_item_stack_request, ItemStackRequestAction, ItemStackRequestEntry,
        StackRequestSlotInfo,
    };
    use beichen_bedrock::proto::packets::{
        PKT_ITEM_STACK_RESPONSE, PKT_MODAL_FORM_REQUEST,
    };
    use beichen_server::net::BedrockOutboundEvent;

    let mut srv = TestServer::new().expect("boot test server");
    let listener = srv
        .start_bedrock_listener()
        .expect("start native Bedrock listener");
    assert_ne!(listener.udp_addr.port(), 0);
    assert!(listener.signaling_addr.is_some());

    // 1. Connect a Java 26.3 client alongside a DIRECT native protocol 2225 Bedrock client (zero proxy!)
    let mut java = FakeClient::connect(&mut srv, "JavaDirect");
    assert!(java.joined, "Java client failed to join: {:?}", java.kicked);

    let (mut bedrock, _) = FakeBedrockClient::connect_native(
        &mut srv,
        listener.udp_addr,
        PROTOCOL_2225,
        "NativeBedrock",
        "2535400000077777",
    )
    .expect("direct native protocol 2225 Bedrock connect");

    // Verify P-384 ECDH + AES-256-CTR encryption is active on the native RakNet session!
    assert!(
        bedrock.encryption.enabled,
        "native RakNet session must negotiate P-384 ECDH + AES-256-CTR encryption"
    );

    // 2. Pump ticks so direct ChunkIo LevelChunk (0x3A) packets finish streaming cleanly.
    bedrock.pump(&mut srv, 12).expect("pump initial chunks");
    for required in [
        PKT_START_GAME,
        PKT_BIOME_DEFINITION_LIST,
        PKT_CREATIVE_CONTENT,
        PKT_ITEM_REGISTRY,
        PKT_PLAY_STATUS,
        PKT_LEVEL_CHUNK,
    ] {
        assert!(
            bedrock.has_packet(required),
            "native Bedrock client missing packet 0x{required:02X}; seen={:?}",
            bedrock.seen_ids
        );
    }

    // 3. Java sees native Bedrock peer online!
    java.sync(&mut srv, 1);
    let _ = bedrock.drain_once(&srv, std::time::Duration::from_millis(50));
    assert!(
        java.sees("B_NativeBedrock").is_some(),
        "Java client does not see native Bedrock peer B_NativeBedrock: {:?}",
        java.players
    );

    // 4. Move via PlayerAuthInput & run /offhand + chat!
    let mut auth = beichen_bedrock::proto::packets::PlayerAuthInputData::default();
    auth.position = beichen_bedrock::proto::io::Vec3f::new(1.0, 65.62, 1.0);
    auth.tick = 1;
    bedrock
        .send_auth_input(&srv, &auth)
        .expect("send PlayerAuthInput");
    bedrock.clear_inbox();
    java.chat_send(&mut srv, "native hello");
    srv.cmd("tellraw @a \"native server hello\"");
    bedrock.send_command(&srv, "/offhand").expect("send /offhand");
    for _ in 0..25 {
        bedrock.pump(&mut srv, 1).expect("pump chat & move");
        if bedrock.has_packet(PKT_TEXT) {
            break;
        }
        let _ = bedrock.drain_once(&srv, std::time::Duration::from_millis(25));
        if bedrock.has_packet(PKT_TEXT) {
            break;
        }
    }
    assert!(
        bedrock.has_packet(PKT_TEXT),
        "native Bedrock client did not receive PKT_TEXT; inbox_ids={:?} online={} seen={:?}",
        bedrock.inbox.iter().map(|p| p.id).collect::<Vec<_>>(),
        srv.server.players.conn_eid.len(),
        bedrock.seen_ids,
    );

    // 5. Execute native atomic ItemStackRequest directly on beichen-menu!
    let swap_req = encode_item_stack_request(&[ItemStackRequestEntry {
        request_id: 99,
        actions: vec![ItemStackRequestAction::Swap {
            source: StackRequestSlotInfo {
                container_id: 27, // Hotbar
                dynamic_id: None,
                slot: 0,
                stack_network_id: 0,
            },
            destination: StackRequestSlotInfo {
                container_id: 27, // Hotbar
                dynamic_id: None,
                slot: 1,
                stack_network_id: 0,
            },
        }],
        filter_strings: Vec::new(),
        filter_cause: 0,
    }]);
    bedrock
        .send_packet(&srv, swap_req)
        .expect("send ItemStackRequest");
    for _ in 0..20 {
        bedrock.pump(&mut srv, 1).expect("pump ItemStackResponse");
        if bedrock.has_packet(PKT_ITEM_STACK_RESPONSE) {
            break;
        }
        let _ = bedrock.drain_once(&srv, std::time::Duration::from_millis(25));
        if bedrock.has_packet(PKT_ITEM_STACK_RESPONSE) {
            break;
        }
    }
    assert!(
        bedrock.has_packet(PKT_ITEM_STACK_RESPONSE),
        "native Bedrock client did not receive ItemStackResponse (0x94); seen={:?}",
        bedrock.seen_ids
    );

    // 6. Send native ModalFormRequest to the Bedrock player and verify delivery!
    let bedrock_eid = srv
        .server
        .find_player("B_NativeBedrock")
        .expect("find B_NativeBedrock");
    srv.server
        .players
        .players
        .get(&bedrock_eid)
        .expect("bedrock player")
        .conn
        .send_bedrock(BedrockOutboundEvent::ModalFormRequest {
            form_id: 7,
            form_json: r#"{"type":"form","title":"Hi","content":"Native","buttons":[{"text":"OK"}]}"#
                .into(),
        });
    for _ in 0..20 {
        bedrock.pump(&mut srv, 1).expect("pump ModalFormRequest");
        if bedrock.has_packet(PKT_MODAL_FORM_REQUEST) {
            break;
        }
        let _ = bedrock.drain_once(&srv, std::time::Duration::from_millis(25));
        if bedrock.has_packet(PKT_MODAL_FORM_REQUEST) {
            break;
        }
    }
    assert!(
        bedrock.has_packet(PKT_MODAL_FORM_REQUEST),
        "native Bedrock client did not receive ModalFormRequest (0x64); seen={:?}",
        bedrock.seen_ids
    );

    // 7. Verify clean Bedrock disconnect removes B_NativeBedrock from the server promptly.
    bedrock.disconnect(&srv);
    for _ in 0..25 {
        srv.tick();
        if srv.server.players.conn_eid.len() == 1 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    assert_eq!(
        srv.server.players.conn_eid.len(),
        1,
        "native Bedrock player should cleanly leave after RakNet disconnect"
    );
    srv.rt().block_on(listener.shutdown());
}
