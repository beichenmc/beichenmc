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
    // Build 2 Java 26.4 sections: section 0 = single-valued stone (state id 1), section 1 = single-valued air (0).
    let mut java_sections = Vec::new();
    for state_id in [1i32, 0i32] {
        // non_empty_block_count: i16 + 26.1+ fluid_count: i16
        (if state_id == 0 { 0i16 } else { 4096i16 }).encode(&mut java_sections);
        0i16.encode(&mut java_sections);
        // blocks PalettedContainer (bpe=0 single-valued)
        0u8.encode(&mut java_sections);
        VarInt(state_id).encode(&mut java_sections);
        // biomes PalettedContainer (bpe=0 single-valued = plains)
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

#[test]
fn java_26_4_chunk_mixed_biomes_waterlogged_direct_palette_and_block_entities() {
    if !mc_data::is_initialized() {
        let _ = mc_data::init_from_env();
    }
    let maps = BedrockMappings::global();
    // Pick a waterlogged block state and a high block state id (> 32767) for 16-bit direct palette testing.
    let seagrass_state = mc_data::block::Block::from_name("minecraft:seagrass")
        .unwrap()
        .default_state()
        .0 as i32;
    let high_state_id = (mc_data::block::BlockState::count() - 1) as i32;
    assert!(
        high_state_id > 32767,
        "26.4 must have >32767 states so 16-bit direct palette is exercised (got {high_state_id})"
    );
    let ice_caves_id = mc_data::synced::biome_id("minecraft:ice_caves").unwrap() as i32;
    let desert_id = mc_data::synced::biome_id("minecraft:desert").unwrap() as i32;
    assert_eq!(maps.java_biome_id_to_bedrock(ice_caves_id as u32), 140);
    assert_eq!(maps.java_biome_id_to_bedrock(desert_id as u32), 2);

    // Build a 1-section 26.4 chunk using:
    // - 16-bit direct block palette containing seagrass (waterlogged) at idx 0 and high_state_id at idx 1
    // - 1-bit indirect 4096-entry biome palette mixing ice_caves and desert
    let mut sec = Vec::new();
    2i16.encode(&mut sec); // non_empty_block_count
    1i16.encode(&mut sec); // fluid_count (26.1+)
    // Direct 16-bit block container (4 entries per u64 -> 1024 longs)
    16u8.encode(&mut sec);
    for long_i in 0..1024usize {
        let word = if long_i == 0 {
            (seagrass_state as u64) | ((high_state_id as u64) << 16)
        } else {
            0u64
        };
        word.encode(&mut sec);
    }
    // Indirect 1-bit 4096-entry biome container (64 entries per u64 -> 64 longs)
    1u8.encode(&mut sec);
    VarInt(2).encode(&mut sec);
    VarInt(ice_caves_id).encode(&mut sec);
    VarInt(desert_id).encode(&mut sec);
    for long_i in 0..64usize {
        // Alternate 0 (ice_caves) and 1 (desert) in first word, all 0 in rest
        let word = if long_i == 0 { 0xAAAA_AAAA_AAAA_AAAAu64 } else { 0u64 };
        word.encode(&mut sec);
    }

    // Wrap into a full LevelChunkWithLight packet with 1 Sign block entity at local (2, 65, 3) in chunk (1, -2)
    let mut chunk_data = Vec::new();
    VarInt(0).encode(&mut chunk_data); // 0 heightmaps
    VarInt(sec.len() as i32).encode(&mut chunk_data);
    chunk_data.extend_from_slice(&sec);
    VarInt(1).encode(&mut chunk_data); // 1 block entity
    let sign_type = mc_data::registry::protocol_id("minecraft:block_entity_type", "minecraft:sign")
        .unwrap_or(0);
    (((2u8) << 4) | 3u8).encode(&mut chunk_data); // packed_xz
    65i16.encode(&mut chunk_data); // y
    VarInt(sign_type).encode(&mut chunk_data);
    let mut be_tag = Compound::new();
    be_tag.insert("is_waxed".to_string(), Tag::Byte(1));
    mc_protocol::nbt_helpers::write_tag(&Tag::Compound(be_tag), &mut chunk_data);

    let chunk_pkt = jw::LevelChunkWithLight {
        x: 1,
        z: -2,
        data: Bytes::from(chunk_data),
    };
    let mut body = Vec::new();
    chunk_pkt.encode(&mut body);

    let cfg = GeyserConfig::default();
    let ident = beichen_geyser::auth::BedrockIdentity {
        bedrock_name: "ChunkTester".into(),
        java_username: "B_ChunkTester".into(),
        java_uuid: floodgate_uuid_from_xuid("2535400000000000").unwrap(),
        xuid: "2535400000000000".into(),
        device_os: 7,
        current_input_mode: 1,
        language_code: "en_US".into(),
        game_version: "1.26.66".into(),
        skin_id: "Standard_Steve".into(),
        skin: beichen_geyser::auth::BedrockSkin::default_steve(),
        client_public_key_b64: String::new(),
        authenticated_via_oidc: false,
    };
    let mut tr = beichen_geyser::translator::SessionTranslator::new(ident, &cfg);
    tr.encoder.section_count = 1;
    tr.encoder.min_section_y = -4;

    let res = tr.on_java_packet(play::clientbound::LEVEL_CHUNK_WITH_LIGHT, &body);
    assert_eq!(res.to_bedrock.len(), 1);
    assert_eq!(res.to_bedrock[0].id, PKT_LEVEL_CHUNK);

    // Inspect decoded LevelChunk payload: sub_chunk_count=1, num_storages=2 (waterlogged!),
    // mixed paletted biome storage (header != 0x01, containing 140 and 2), border=0, trailing Sign NBT.
    let mut br = BedrockReader::new(&res.to_bedrock[0].body);
    let _cx = br.read_var_i32().unwrap();
    let _cz = br.read_var_i32().unwrap();
    let _dim = br.read_var_i32().unwrap();
    let sub_count = br.read_var_u32().unwrap();
    assert_eq!(sub_count, 1);
    let _has_limit = br.read_bool().unwrap();
    let _cache = br.read_bool().unwrap();
    let _blob_hashes = br.read_var_u32().unwrap();
    let payload = br.read_bytes(1024 * 1024).unwrap();

    let mut pr = BedrockReader::new(payload);
    assert_eq!(pr.read_u8().unwrap(), 9, "subchunk version 9");
    assert_eq!(pr.read_u8().unwrap(), 2, "waterlogged section must emit 2 storage layers");
    assert_eq!(pr.read_u8().unwrap() as i8, -4);

    // Helper to skip/read one Bedrock paletted storage and return its palette values.
    let read_pal = |r: &mut BedrockReader<'_>| -> Vec<i32> {
        let hdr = r.read_u8().unwrap();
        let bpb = hdr >> 1;
        if bpb == 0 {
            return vec![r.read_var_i32().unwrap()];
        }
        let per_word = 32usize / usize::from(bpb);
        let words = 4096usize.div_ceil(per_word);
        for _ in 0..words {
            let _ = r.read_u32_le().unwrap();
        }
        let pal_len = r.read_var_i32().unwrap() as usize;
        (0..pal_len).map(|_| r.read_var_i32().unwrap()).collect()
    };
    let layer0_pal = read_pal(&mut pr);
    assert!(
        layer0_pal.contains(&(maps.java_block_state_to_bedrock(high_state_id) as i32)),
        "16-bit direct palette high block state must survive translation"
    );
    let layer1_pal = read_pal(&mut pr);
    assert!(
        layer1_pal.contains(&(maps.water_runtime_id as i32)),
        "layer 1 must carry water runtime id for seagrass"
    );
    let biome_pal = read_pal(&mut pr);
    assert!(
        biome_pal.contains(&140) && biome_pal.contains(&2),
        "mixed 26.4 biome storage must contain mapped ice_caves (140) and desert (2), got {biome_pal:?}"
    );
    assert_eq!(pr.read_u8().unwrap(), 0, "border count byte");
    let (_root_name, be_nbt) = read_network_nbt_compound(&mut pr).expect("trailing Sign BE NBT");
    assert_eq!(be_nbt.get("id"), Some(&Tag::String("Sign".into())));
    assert_eq!(be_nbt.get("x"), Some(&Tag::Int(18))); // 1 * 16 + 2
    assert_eq!(be_nbt.get("y"), Some(&Tag::Int(65)));
    assert_eq!(be_nbt.get("z"), Some(&Tag::Int(-29))); // -2 * 16 + 3
}

#[test]
fn geyser_translator_handles_item_stack_request_and_embedded_auth_input() {
    use beichen_geyser::proto::inventory::{
        encode_item_stack_request, ItemStackRequestAction, ItemStackRequestEntry,
        StackRequestSlotInfo,
    };
    use beichen_geyser::proto::packets::{PKT_ITEM_STACK_RESPONSE};

    let cfg = GeyserConfig::default();
    let ident = beichen_geyser::auth::BedrockIdentity {
        bedrock_name: "InvTester".into(),
        java_username: "B_InvTester".into(),
        java_uuid: floodgate_uuid_from_xuid("2535400000000000").unwrap(),
        xuid: "2535400000000000".into(),
        device_os: 7,
        current_input_mode: 1,
        language_code: "en_US".into(),
        game_version: "1.26.66".into(),
        skin_id: "Standard_Steve".into(),
        skin: beichen_geyser::auth::BedrockSkin::default_steve(),
        client_public_key_b64: String::new(),
        authenticated_via_oidc: false,
    };
    let mut tr = beichen_geyser::translator::SessionTranslator::new(ident, &cfg);

    // 1. Standalone ItemStackRequest: Take inventory slot 9 -> cursor (59), then Drop 1 from cursor, then CraftRecipe.
    let reqs = vec![
        ItemStackRequestEntry {
            request_id: 101,
            actions: vec![ItemStackRequestAction::Take {
                count: 1,
                source: StackRequestSlotInfo {
                    container_id: 29, // Inventory
                    dynamic_id: None,
                    slot: 9,
                    stack_network_id: 1,
                },
                destination: StackRequestSlotInfo {
                    container_id: 59, // Cursor
                    dynamic_id: None,
                    slot: 0,
                    stack_network_id: 0,
                },
            }],
            filter_strings: Vec::new(),
            filter_cause: 0,
        },
        ItemStackRequestEntry {
            request_id: 102,
            actions: vec![
                ItemStackRequestAction::Drop {
                    count: 1,
                    source: StackRequestSlotInfo {
                        container_id: 59,
                        dynamic_id: None,
                        slot: 0,
                        stack_network_id: 1,
                    },
                    randomly: false,
                },
                ItemStackRequestAction::CraftRecipe {
                    recipe_network_id: 42,
                    times_crafted: 1,
                },
            ],
            filter_strings: Vec::new(),
            filter_cause: 0,
        },
    ];
    let pkt = encode_item_stack_request(&reqs);
    let out = tr.on_bedrock_packet(&pkt);
    assert_eq!(out.to_java.len(), 3, "expected Take click + Drop click + PlaceRecipe");
    assert_eq!(out.to_java[0].id, play::serverbound::CONTAINER_CLICK);
    let mut r0 = out.to_java[0].body.as_slice();
    let click0 = jsb::ContainerClick::decode(&mut r0).unwrap();
    assert_eq!(click0.container_id, 0);
    assert_eq!(click0.slot_num, 9);
    assert_eq!(click0.container_input, 0); // PICKUP
    assert_eq!(out.to_java[1].id, play::serverbound::CONTAINER_CLICK);
    let mut r1 = out.to_java[1].body.as_slice();
    let click1 = jsb::ContainerClick::decode(&mut r1).unwrap();
    assert_eq!(click1.slot_num, -999);
    assert_eq!(out.to_java[2].id, play::serverbound::PLACE_RECIPE);
    assert_eq!(out.to_bedrock.len(), 1);
    assert_eq!(out.to_bedrock[0].id, PKT_ITEM_STACK_RESPONSE);

    // 2. PlayerAuthInput with embedded ItemStackRequest (Swap hotbar 0 with inventory slot 10)
    let embedded = ItemStackRequestEntry {
        request_id: 103,
        actions: vec![ItemStackRequestAction::Swap {
            source: StackRequestSlotInfo {
                container_id: 29,
                dynamic_id: None,
                slot: 10,
                stack_network_id: 2,
            },
            destination: StackRequestSlotInfo {
                container_id: 28, // Hotbar
                dynamic_id: None,
                slot: 0,
                stack_network_id: 3,
            },
        }],
        filter_strings: Vec::new(),
        filter_cause: 0,
    };
    let auth_body = {
        let mut w = BedrockWriter::with_capacity(128);
        w.write_f32_le(0.0); // pitch
        w.write_f32_le(0.0); // yaw
        w.write_vec3f(Vec3f::new(0.0, 65.62, 0.0));
        w.write_vec2f(Vec2f::default());
        w.write_f32_le(0.0); // head_yaw
        // Protocol 2225 InputFlagList (0 flags needed because Optionals carry explicit bools)
        w.write_var_u32(0);
        w.write_var_u32(1); // input_mode
        w.write_var_u32(0); // play_mode
        w.write_var_i32(2); // interaction_model
        w.write_f32_le(0.0); // interact_rot.x
        w.write_f32_le(0.0); // interact_rot.y
        w.write_var_u64(5); // tick
        w.write_vec3f(Vec3f::ZERO); // delta
        w.write_bool(false); // Optional<UseItemTransactionData> = None
        w.write_bool(true); // Optional<ItemStackRequest> = Some
        embedded.encode(&mut w);
        w.write_bool(false); // Optional<Slice<PlayerBlockAction>> = None
        w.into_bytes()
    };
    let auth_pkt = RawBedrockPacket::new(
        beichen_geyser::proto::packets::PKT_PLAYER_AUTH_INPUT,
        auth_body,
    );
    let auth_out = tr.on_bedrock_packet(&auth_pkt);
    assert!(
        auth_out
            .to_java
            .iter()
            .any(|p| p.id == play::serverbound::CONTAINER_CLICK),
        "PlayerAuthInput-embedded ItemStackRequest must emit Java ContainerClick"
    );
    assert!(
        auth_out
            .to_bedrock
            .iter()
            .any(|p| p.id == PKT_ITEM_STACK_RESPONSE),
        "PlayerAuthInput-embedded ItemStackRequest must emit Bedrock ItemStackResponse"
    );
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

        // Chunk with 1 non-empty stone section (Java 26.4 format: non_empty + fluid_count + blocks + biomes)
        let mut chunk_data = Vec::new();
        VarInt(0).encode(&mut chunk_data); // 0 heightmaps
        let mut sec = Vec::new();
        4096i16.encode(&mut sec); // non_empty_block_count
        0i16.encode(&mut sec); // fluid_count (26.1+)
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

#[tokio::test]
async fn geyser_oidc_login_verifies_via_jwks_and_raknet_empty_cpk_fails_closed() {
    use std::sync::Arc;
    use beichen_geyser::auth::{
        build_oidc_es384_test_login_packet, build_test_login_packet, JwksCache,
    };
    use beichen_geyser::proto::packets::PKT_DISCONNECT;

    // Minimal Java backend listener (accepts Login + Configuration + Play JoinGame so OIDC client reaches Play).
    let java_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let java_addr = java_listener.local_addr().unwrap();
    let (login_tx, mut login_rx) = tokio::sync::mpsc::unbounded_channel::<(String, Uuid)>();

    let backend = tokio::spawn(async move {
        let Ok((mut s, _)) = java_listener.accept().await else {
            return;
        };
        // Handshake
        let (_hid, _hbody) = java_read_pkt(&mut s, false).await;
        // Login Hello
        let (lid, lbody) = java_read_pkt(&mut s, false).await;
        assert_eq!(lid, login::serverbound::HELLO);
        let mut r = lbody.as_slice();
        let uname = mc_protocol::read_utf8(&mut r, 16).unwrap();
        let uuid = Uuid::decode(&mut r).unwrap();
        let _ = login_tx.send((uname.clone(), uuid));

        // LoginFinished (26.4 format: uuid + username + props(0) + uuid + options(0))
        let mut lf = Vec::new();
        uuid.encode(&mut lf);
        mc_protocol::write_utf8(&mut lf, &uname, 16);
        VarInt(0).encode(&mut lf);
        uuid.encode(&mut lf);
        0u8.encode(&mut lf);
        java_write_pkt(&mut s, -1, login::clientbound::LOGIN_FINISHED, &lf).await;
        let (ack_id, _) = java_read_pkt(&mut s, false).await;
        assert_eq!(ack_id, login::serverbound::LOGIN_ACKNOWLEDGED);

        // Configuration: receive ClientInformation, send FinishConfiguration
        let (ci_id, _) = java_read_pkt(&mut s, false).await;
        assert_eq!(ci_id, configuration::serverbound::CLIENT_INFORMATION);
        java_write_pkt(&mut s, -1, configuration::clientbound::FINISH_CONFIGURATION, &[]).await;
        let (fin_id, _) = java_read_pkt(&mut s, false).await;
        assert_eq!(fin_id, configuration::serverbound::FINISH_CONFIGURATION);

        // Play JoinGame (minimal)
        let login_pkt = jw::Login {
            player_id: 42,
            hardcore: false,
            levels: vec![Identifier::new("minecraft", "overworld")],
            max_players: 20,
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
        let mut jg = Vec::new();
        login_pkt.encode(&mut jg);
        java_write_pkt(&mut s, -1, play::clientbound::LOGIN, &jg).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    });

    // 1. P1-6: Floodgate + OIDC MultiplayerToken over RakNet succeeds when JWKS is supplied!
    let (oidc_login, jwks, client_sk) =
        build_oidc_es384_test_login_packet(2225, "OidcE2eUser", "2535400000004242");
    let oidc_cfg = GeyserConfig {
        enabled: true,
        bind: "127.0.0.1:0".to_string(),
        transport: TransportMode::RakNet,
        java_backend: java_addr.to_string(),
        forwarding_mode: JavaForwardingMode::None,
        auth_type: BedrockAuthType::Floodgate,
        compression: CompressionAlgo::Zlib,
        compression_threshold: 64,
        ..GeyserConfig::default()
    };
    let running = RunningGeyser::start_with_jwks(oidc_cfg, Arc::new(JwksCache::from_static(jwks)))
        .await
        .unwrap();
    let raknet_addr = running.raknet_addr.unwrap();

    let mut client = RakNetTestClient::connect(raknet_addr).await.unwrap();
    let rns = encode_batch(
        &[encode_request_network_settings(2225)],
        false,
        CompressionAlgo::None,
        0,
    )
    .unwrap();
    client.send_reliable(rns).await.unwrap();
    let _ns = client.recv_payload(Duration::from_secs(2)).await.unwrap();

    let login_batch = encode_batch(&[oidc_login], true, CompressionAlgo::Zlib, 64).unwrap();
    client.send_reliable(login_batch).await.unwrap();

    // Complete P-384 ECDH handshake over RakNet
    let hs_raw = client.recv_payload(Duration::from_secs(2)).await.unwrap();
    let hs_pkts = decode_batch(&hs_raw, true).unwrap();
    assert_eq!(
        hs_pkts[0].id,
        beichen_geyser::proto::packets::PKT_SERVER_TO_CLIENT_HANDSHAKE
    );
    let hs_jwt =
        beichen_geyser::proto::packets::decode_server_to_client_handshake(&hs_pkts[0].body)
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

    // Receive ResourcePacksInfo -> HaveAllPacks -> Completed -> backend sees OIDC player!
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
    assert!(saw_rp_info, "OIDC client must complete ECDH and receive ResourcePacksInfo");

    let have_all = beichen_geyser::proto::batch::encode_batch_with_cipher(
        &[beichen_geyser::proto::packets::encode_resource_pack_client_response_v2225(
            ResourcePackResponseStatus::HaveAllPacks,
        )],
        true,
        CompressionAlgo::Zlib,
        64,
        Some(&mut client_cipher),
    )
    .unwrap();
    client.send_reliable(have_all).await.unwrap();
    let _stack = client.recv_payload(Duration::from_secs(2)).await.unwrap();
    let done = beichen_geyser::proto::batch::encode_batch_with_cipher(
        &[beichen_geyser::proto::packets::encode_resource_pack_client_response_v2225(
            ResourcePackResponseStatus::Completed,
        )],
        true,
        CompressionAlgo::Zlib,
        64,
        Some(&mut client_cipher),
    )
    .unwrap();
    client.send_reliable(done).await.unwrap();

    let (java_name, _) = tokio::time::timeout(Duration::from_secs(3), login_rx.recv())
        .await
        .expect("OIDC login timed out reaching backend")
        .expect("backend channel closed");
    assert_eq!(java_name, "B_OidcE2eUser");

    client.disconnect().await;
    running.shutdown().await;
    let _ = backend.await;

    // 2. P1-7: Offline RakNet login with empty client public key MUST fail closed (Disconnect, no plaintext LoginSuccess)!
    let offline_cfg = GeyserConfig {
        enabled: true,
        bind: "127.0.0.1:0".to_string(),
        transport: TransportMode::RakNet,
        java_backend: java_addr.to_string(),
        forwarding_mode: JavaForwardingMode::None,
        auth_type: BedrockAuthType::Offline,
        compression: CompressionAlgo::Zlib,
        compression_threshold: 64,
        ..GeyserConfig::default()
    };
    let offline_running = RunningGeyser::start(offline_cfg).await.unwrap();
    let mut bad_client = RakNetTestClient::connect(offline_running.raknet_addr.unwrap())
        .await
        .unwrap();
    let rns2 = encode_batch(
        &[encode_request_network_settings(2225)],
        false,
        CompressionAlgo::None,
        0,
    )
    .unwrap();
    bad_client.send_reliable(rns2).await.unwrap();
    let _ns2 = bad_client.recv_payload(Duration::from_secs(2)).await.unwrap();

    let empty_cpk_login =
        build_test_login_packet(2225, "NoKeyPlayer", "2535400000000001", Uuid::new_v4());
    let bad_batch = encode_batch(&[empty_cpk_login], true, CompressionAlgo::Zlib, 64).unwrap();
    bad_client.send_reliable(bad_batch).await.unwrap();

    let reply = bad_client.recv_payload(Duration::from_secs(2)).await.unwrap();
    let pkts = decode_batch(&reply, true).unwrap();
    assert!(
        pkts.iter().any(|p| p.id == PKT_DISCONNECT),
        "empty-CPK RakNet login must fail closed with PKT_DISCONNECT, got {:?}",
        pkts.iter().map(|p| p.id).collect::<Vec<_>>()
    );
    assert!(
        !pkts.iter().any(|p| p.id == PKT_RESOURCE_PACKS_INFO || p.id == PKT_PLAY_STATUS),
        "empty-CPK RakNet login must never fall back to plaintext PlayStatus/ResourcePacksInfo"
    );

    offline_running.shutdown().await;
}

#[test]
fn v2259_managed_chat_and_protocol_delta_translation() {
    use beichen_geyser::proto::codec::PROTOCOL_2259;
    use beichen_geyser::proto::packets::encode_chat_v2259;
    use beichen_geyser::translator::SessionTranslator;

    let ident = beichen_geyser::auth::BedrockIdentity {
        bedrock_name: "Bedrock12670".to_string(),
        java_username: "B_Bedrock12670".to_string(),
        java_uuid: floodgate_uuid_from_xuid("2535400000002259").unwrap(),
        xuid: "2535400000002259".to_string(),
        device_os: 7,
        current_input_mode: 1,
        language_code: "en_US".to_string(),
        game_version: "1.26.70".to_string(),
        skin_id: "Standard_Steve".to_string(),
        skin: beichen_geyser::auth::BedrockSkin::default_steve(),
        client_public_key_b64: String::new(),
        authenticated_via_oidc: false,
    };
    let mut cfg = GeyserConfig::default();
    cfg.protocol_version = PROTOCOL_2259;
    cfg.game_version = "1.26.70".to_string();

    let mut tr = SessionTranslator::new(ident, &cfg);
    assert_eq!(tr.encoder.codec.wire_protocol(), PROTOCOL_2259);
    assert_eq!(tr.encoder.codec.version().default_game_version(), "1.26.70");

    // 1. Managed Chat (`PKT_CHAT` 0x169) plain message -> Java serverbound `Chat`
    let chat_pkt = encode_chat_v2259(
        "k1",
        "2535400000002259",
        "m1",
        "hello from 1.26.70",
        "hello from 1.26.70",
        "Bedrock12670",
        "sig",
    );
    let out = tr.on_bedrock_packet(&chat_pkt);
    assert_eq!(out.to_java.len(), 1);
    assert_eq!(out.to_java[0].id, play::serverbound::CHAT);
    let mut slice = out.to_java[0].body.as_slice();
    let decoded_chat = jsb::Chat::decode(&mut slice).expect("decode Java Chat");
    assert_eq!(decoded_chat.message, "hello from 1.26.70");

    // 2. Managed Chat (`PKT_CHAT` 0x169) slash command -> Java serverbound `ChatCommand`
    let cmd_pkt = encode_chat_v2259(
        "k1",
        "2535400000002259",
        "m2",
        "/spawn",
        "/spawn",
        "Bedrock12670",
        "sig",
    );
    let out_cmd = tr.on_bedrock_packet(&cmd_pkt);
    assert_eq!(out_cmd.to_java.len(), 1);
    assert_eq!(out_cmd.to_java[0].id, play::serverbound::CHAT_COMMAND);
    let mut slice = out_cmd.to_java[0].body.as_slice();
    let decoded_cmd = jsb::ChatCommand::decode(&mut slice).expect("decode Java ChatCommand");
    assert_eq!(decoded_cmd.command, "spawn");

    // 3. Empty or bare-slash Managed Chat is safely ignored
    let empty_pkt = encode_chat_v2259("k1", "s1", "m3", "", "", "Bedrock12670", "sig");
    assert!(tr.on_bedrock_packet(&empty_pkt).to_java.is_empty());
    let slash_only = encode_chat_v2259("k1", "s1", "m4", "/", "/", "Bedrock12670", "sig");
    assert!(tr.on_bedrock_packet(&slash_only).to_java.is_empty());
}

#[test]
fn item_stack_request_uses_protocol_versioned_container_enums_for_944_and_2259() {
    use beichen_geyser::proto::codec::{PROTOCOL_2259, PROTOCOL_944};
    use beichen_geyser::proto::inventory::{
        encode_item_stack_request, ItemStackRequestAction, ItemStackRequestEntry,
        StackRequestSlotInfo,
    };
    use beichen_geyser::proto::spec::{CanonicalContainerEnum, ProtocolSpec};
    use beichen_geyser::translator::SessionTranslator;

    let make_translator = |proto: i32| {
        let ident = beichen_geyser::auth::BedrockIdentity {
            bedrock_name: format!("Player{proto}"),
            java_username: format!("B_Player{proto}"),
            java_uuid: floodgate_uuid_from_xuid("2535400000009999").unwrap(),
            xuid: "2535400000009999".to_string(),
            device_os: 7,
            current_input_mode: 1,
            language_code: "en_US".to_string(),
            game_version: ProtocolSpec::for_protocol(proto)
                .unwrap()
                .default_game_version
                .to_string(),
            skin_id: "Standard_Steve".to_string(),
            skin: beichen_geyser::auth::BedrockSkin::default_steve(),
            client_public_key_b64: String::new(),
            authenticated_via_oidc: false,
        };
        SessionTranslator::with_protocol(ident, &GeyserConfig::default(), proto)
    };

    for proto in [PROTOCOL_944, PROTOCOL_2259] {
        let spec = ProtocolSpec::for_protocol(proto).unwrap();
        let cursor = spec
            .container_enums
            .to_wire(CanonicalContainerEnum::Cursor)
            .unwrap();
        let hotbar = spec
            .container_enums
            .to_wire(CanonicalContainerEnum::Hotbar)
            .unwrap();
        let inv = spec
            .container_enums
            .to_wire(CanonicalContainerEnum::Inventory)
            .unwrap();
        let offhand = spec
            .container_enums
            .to_wire(CanonicalContainerEnum::Offhand)
            .unwrap();

        let mut tr = make_translator(proto);
        // 1. Take from hotbar slot 2 -> cursor, drop 1 from cursor, swap inventory slot 10 with hotbar slot 1, move offhand -> cursor.
        let reqs = vec![
            ItemStackRequestEntry {
                request_id: 1,
                actions: vec![
                    ItemStackRequestAction::Take {
                        count: 16,
                        source: StackRequestSlotInfo {
                            container_id: hotbar,
                            dynamic_id: None,
                            slot: 2,
                            stack_network_id: 1,
                        },
                        destination: StackRequestSlotInfo {
                            container_id: cursor,
                            dynamic_id: None,
                            slot: 0,
                            stack_network_id: 0,
                        },
                    },
                    ItemStackRequestAction::Drop {
                        count: 1,
                        source: StackRequestSlotInfo {
                            container_id: cursor,
                            dynamic_id: None,
                            slot: 0,
                            stack_network_id: 1,
                        },
                        randomly: false,
                    },
                    ItemStackRequestAction::Swap {
                        source: StackRequestSlotInfo {
                            container_id: inv,
                            dynamic_id: None,
                            slot: 10,
                            stack_network_id: 2,
                        },
                        destination: StackRequestSlotInfo {
                            container_id: hotbar,
                            dynamic_id: None,
                            slot: 1,
                            stack_network_id: 3,
                        },
                    },
                    ItemStackRequestAction::Take {
                        count: 1,
                        source: StackRequestSlotInfo {
                            container_id: offhand,
                            dynamic_id: None,
                            slot: 0,
                            stack_network_id: 4,
                        },
                        destination: StackRequestSlotInfo {
                            container_id: cursor,
                            dynamic_id: None,
                            slot: 0,
                            stack_network_id: 0,
                        },
                    },
                ],
                filter_strings: Vec::new(),
                filter_cause: 0,
            },
        ];
        let pkt = encode_item_stack_request(&reqs);
        let out = tr.on_bedrock_packet(&pkt);
        assert_eq!(
            out.to_java.len(),
            4,
            "proto {proto} must translate all 4 ItemStackRequest actions"
        );

        let clicks: Vec<jsb::ContainerClick> = out
            .to_java
            .iter()
            .map(|j| {
                assert_eq!(j.id, play::serverbound::CONTAINER_CLICK);
                let mut r = j.body.as_slice();
                jsb::ContainerClick::decode(&mut r).expect("decode ContainerClick")
            })
            .collect();

        // Take hotbar slot 2 -> Java slot 38 (36 + 2), PICKUP (0)
        assert_eq!((clicks[0].container_id, clicks[0].slot_num, clicks[0].container_input), (0, 38, 0));
        // Drop 1 from cursor -> Java slot -999, button 1, PICKUP (0)
        assert_eq!((clicks[1].container_id, clicks[1].slot_num, clicks[1].button_num, clicks[1].container_input), (0, -999, 1, 0));
        // Swap inv slot 10 with hotbar slot 1 -> Java slot 10, button 1, SWAP (2)
        assert_eq!((clicks[2].container_id, clicks[2].slot_num, clicks[2].button_num, clicks[2].container_input), (0, 10, 1, 2));
        // Take offhand -> Java slot 45, PICKUP (0)
        assert_eq!((clicks[3].container_id, clicks[3].slot_num, clicks[3].container_input), (0, 45, 0));
    }
}

#[test]
fn translator_handles_embedded_block_actions_item_interaction_input_glide_punch_dim_ack_and_lodestone()
{
    use beichen_geyser::proto::batch::RawBedrockPacket;
    use beichen_geyser::proto::codec::PROTOCOL_944;
    use beichen_geyser::proto::io::{BedrockBlockPos, BedrockWriter};
    use beichen_geyser::proto::packets::{
        encode_animate, BedrockItemStack, PlayerAuthItemInteraction, PlayerBlockAction,
        PKT_CONTAINER_OPEN, PKT_MOVE_PLAYER, PKT_PLAYER_ACTION, PKT_PLAY_STATUS,
        PKT_POSITION_TRACKING_DB_CLIENT_REQUEST, PKT_POSITION_TRACKING_DB_SERVER_BROADCAST,
    };
    use beichen_geyser::translator::SessionTranslator;

    let ident = beichen_geyser::auth::BedrockIdentity {
        bedrock_name: "GameplayTester".to_string(),
        java_username: "B_GameplayTester".to_string(),
        java_uuid: floodgate_uuid_from_xuid("2535400000004321").unwrap(),
        xuid: "2535400000004321".to_string(),
        device_os: 7,
        current_input_mode: 1,
        language_code: "en_US".to_string(),
        game_version: "26.10".to_string(),
        skin_id: "Standard_Steve".to_string(),
        skin: beichen_geyser::auth::BedrockSkin::default_steve(),
        client_public_key_b64: String::new(),
        authenticated_via_oidc: false,
    };
    let mut tr = SessionTranslator::with_protocol(ident, &GeyserConfig::default(), PROTOCOL_944);

    // 1. PlayerAuthInput with HORIZONTAL_COLLISION, SNEAKING, START_GLIDING, embedded item_interaction, and block_actions.
    let auth_pkt = encode_player_auth_input(&PlayerAuthInputData {
        pitch: 10.0,
        yaw: 45.0,
        position: Vec3f::new(10.5, 64.0 + PLAYER_EYE_HEIGHT, 20.5),
        move_vec: Vec2f { x: 0.0, y: 1.0 },
        head_yaw: 45.0,
        input_flags: input_flags::HORIZONTAL_COLLISION
            | input_flags::VERTICAL_COLLISION
            | input_flags::START_SNEAKING
            | input_flags::SNEAKING
            | input_flags::START_GLIDING
            | input_flags::PERFORM_ITEM_INTERACTION
            | input_flags::PERFORM_BLOCK_ACTIONS,
        tick: 42,
        delta: Vec3f::ZERO,
        item_interaction: Some(PlayerAuthItemInteraction {
            action_type: 0,
            block_pos: BedrockBlockPos::new(11, 64, 21),
            face: 1,
            hotbar_slot: 0,
            held_item: BedrockItemStack::air(),
            player_pos: Vec3f::new(10.5, 64.0 + PLAYER_EYE_HEIGHT, 20.5),
            click_pos: Vec3f::new(0.5, 1.0, 0.5),
            block_runtime_id: 0,
        }),
        block_actions: vec![
            PlayerBlockAction {
                action_type: 0, // StartBreak
                pos: Some(BedrockBlockPos::new(12, 64, 22)),
                face: 2,
            },
            PlayerBlockAction {
                action_type: 2, // StopBreak
                pos: Some(BedrockBlockPos::new(12, 64, 22)),
                face: 2,
            },
        ],
        ..Default::default()
    });
    let out = tr.on_bedrock_packet(&auth_pkt);
    let ids: Vec<i32> = out.to_java.iter().map(|p| p.id).collect();
    assert!(ids.contains(&play::serverbound::MOVE_PLAYER_POS_ROT));
    assert!(ids.contains(&play::serverbound::PLAYER_INPUT));
    assert!(ids.contains(&play::serverbound::PLAYER_COMMAND));
    assert!(ids.contains(&play::serverbound::USE_ITEM_ON));
    assert!(ids.contains(&play::serverbound::PLAYER_ACTION));
    assert!(ids.contains(&play::serverbound::CLIENT_TICK_END));

    // Verify MovePlayerPosRot.horizontal_collision == true
    let mv_pkt = out
        .to_java
        .iter()
        .find(|p| p.id == play::serverbound::MOVE_PLAYER_POS_ROT)
        .unwrap();
    let mut r = mv_pkt.body.as_slice();
    let mv = jsb::MovePlayerPosRot::decode(&mut r).unwrap();
    assert!(mv.horizontal_collision);
    assert!(mv.on_ground);

    // Verify PlayerInput carries forward=true & shift=true
    let pi_pkt = out
        .to_java
        .iter()
        .find(|p| p.id == play::serverbound::PLAYER_INPUT)
        .unwrap();
    let mut r = pi_pkt.body.as_slice();
    let pi = jsb::PlayerInput::decode(&mut r).unwrap();
    assert!(pi.forward && pi.shift);

    // Verify START_GLIDING -> PlayerCommand(START_FALL_FLYING = 6)
    let pc_pkt = out
        .to_java
        .iter()
        .find(|p| p.id == play::serverbound::PLAYER_COMMAND)
        .unwrap();
    let mut r = pc_pkt.body.as_slice();
    let pc = jsb::PlayerCommand::decode(&mut r).unwrap();
    assert_eq!(pc.action, 6);

    // Verify embedded block_actions emitted StartBreak(0) and StopBreak(3)
    let block_acts: Vec<jsb::PlayerAction> = out
        .to_java
        .iter()
        .filter(|p| p.id == play::serverbound::PLAYER_ACTION)
        .map(|p| {
            let mut r = p.body.as_slice();
            jsb::PlayerAction::decode(&mut r).unwrap()
        })
        .collect();
    assert_eq!(block_acts.len(), 2);
    assert_eq!(block_acts[0].action, 0);
    assert_eq!(block_acts[1].action, 3);

    // Verify set_last_interacted_block(11, 64, 21) was recorded by opening a Java chest screen
    let mut open_body = Vec::new();
    jw::OpenScreen {
        container_id: 2,
        menu_type: 2, // generic_9x3 chest
        title: Text::literal("Chest"),
    }
    .encode(&mut open_body);
    let open_out = tr.on_java_packet(play::clientbound::OPEN_SCREEN, &open_body);
    let co_pkt = open_out
        .to_bedrock
        .iter()
        .find(|p| p.id == PKT_CONTAINER_OPEN)
        .expect("ContainerOpen emitted");
    // ContainerOpen v944 layout: u8 window_id | u8 type | u_block_pos
    let mut cr = beichen_geyser::proto::io::BedrockReader::new(&co_pkt.body);
    let _wid = cr.read_u8().unwrap();
    let _cty = cr.read_u8().unwrap();
    let cpos = cr.read_u_block_pos().unwrap();
    assert_eq!(cpos, BedrockBlockPos::new(11, 64, 21));

    // 2. PKT_ANIMATE (action 1 = SwingArm) -> Java js::PUNCH
    let swing = encode_animate(1, 1);
    let swing_out = tr.on_bedrock_packet(&swing);
    assert_eq!(swing_out.to_java.len(), 1);
    assert_eq!(swing_out.to_java[0].id, play::serverbound::PUNCH);

    // 3. PKT_POSITION_TRACKING_DB_CLIENT_REQUEST -> PKT_POSITION_TRACKING_DB_SERVER_BROADCAST
    let mut tw = BedrockWriter::with_capacity(16);
    tw.write_u8(0);
    tw.write_var_i32(77);
    let track_req = RawBedrockPacket::new(PKT_POSITION_TRACKING_DB_CLIENT_REQUEST, tw.into_bytes());
    let track_out = tr.on_bedrock_packet(&track_req);
    assert_eq!(track_out.to_bedrock.len(), 1);
    assert_eq!(
        track_out.to_bedrock[0].id,
        PKT_POSITION_TRACKING_DB_SERVER_BROADCAST
    );

    // 4. Cross-dimension Respawn + PlayerPosition -> held until PKT_PLAYER_ACTION(DimensionChangeAck=14)
    let mut respawn_body = Vec::new();
    jw::Respawn {
        common: jw::CommonPlayerSpawnInfo {
            dimension_type: 1,
            dimension: Identifier::new("minecraft", "the_nether"),
            game_type: jw::GameType(0),
            previous_game_type: None,
            is_flat: false,
            last_death_location: None,
            portal_cooldown: 0,
            sea_level: 32,
        },
        data_to_keep: 0x03,
    }
    .encode(&mut respawn_body);
    let _ = tr.on_java_packet(play::clientbound::RESPAWN, &respawn_body);
    let mut pos_body = Vec::new();
    jw::PlayerPosition {
        teleport_id: 9,
        change: jw::PositionMoveRotation {
            pos: Vec3::new(5.0, 70.0, -5.0),
            delta: Vec3::ZERO,
            y_rot: 0.0,
            x_rot: 0.0,
        },
        relatives: jw::Relatives(0),
    }
    .encode(&mut pos_body);
    let _ = tr.on_java_packet(play::clientbound::PLAYER_POSITION, &pos_body);

    let mut paw = BedrockWriter::with_capacity(32);
    paw.write_var_u64(1);
    paw.write_var_i32(14); // DimensionChangeAck
    paw.write_u_block_pos(BedrockBlockPos::new(0, 0, 0));
    paw.write_u_block_pos(BedrockBlockPos::new(0, 0, 0));
    paw.write_var_i32(0);
    let dim_ack_pkt = RawBedrockPacket::new(PKT_PLAYER_ACTION, paw.into_bytes());
    let dim_ack_out = tr.on_bedrock_packet(&dim_ack_pkt);
    assert!(
        dim_ack_out.to_bedrock.iter().any(|p| p.id == PKT_PLAY_STATUS),
        "DimensionChangeAck(14) must emit PlayStatus::PlayerSpawn"
    );
    assert!(
        dim_ack_out.to_bedrock.iter().any(|p| p.id == PKT_MOVE_PLAYER),
        "DimensionChangeAck(14) must emit MovePlayer(Teleport)"
    );
}

#[tokio::test]
async fn v2259_raknet_handshake_negotiates_sctp_profile_and_1_26_70_game_version() {
    use beichen_geyser::proto::codec::PROTOCOL_2259;
    use beichen_geyser::proto::packets::{
        encode_client_to_server_handshake, encode_resource_pack_client_response_v2225,
        PKT_SERVER_TO_CLIENT_HANDSHAKE,
    };

    // Start RunningGeyser with default config (pinned at 2225 / "1.26.66") and connect a 2259 ("1.26.70") client!
    let (login_pkt, test_root_key, client_sk) =
        beichen_geyser::auth::build_signed_test_login_packet_with_key(
            PROTOCOL_2259,
            "Client12670",
            "2535400000002259",
            Uuid::new_v4(),
        );
    let geyser_cfg = GeyserConfig {
        enabled: true,
        bind: "127.0.0.1:0".to_string(),
        transport: TransportMode::RakNet,
        java_backend: "127.0.0.1:1".to_string(), // Handshake stops before Java connect
        forwarding_mode: JavaForwardingMode::None,
        auth_type: BedrockAuthType::Floodgate,
        compression: CompressionAlgo::Zlib,
        compression_threshold: 64,
        test_root_key_b64: Some(test_root_key),
        ..GeyserConfig::default()
    };
    let running = RunningGeyser::start(geyser_cfg).await.unwrap();
    let mut client = RakNetTestClient::connect(running.raknet_addr.unwrap())
        .await
        .unwrap();

    // 1. RequestNetworkSettings(2259) -> NetworkSettings must carry trailing SCTP recovery profile byte `1`.
    let rns = encode_batch(
        &[encode_request_network_settings(PROTOCOL_2259)],
        false,
        CompressionAlgo::None,
        0,
    )
    .unwrap();
    client.send_reliable(rns).await.unwrap();
    let ns_raw = client.recv_payload(Duration::from_secs(2)).await.unwrap();
    let ns_pkts = decode_batch(&ns_raw, false).unwrap();
    assert_eq!(ns_pkts[0].id, PKT_NETWORK_SETTINGS);
    assert_eq!(
        ns_pkts[0].body.last().copied(),
        Some(1),
        "protocol 2259 NetworkSettings must include trailing SCTPRecoveryProfileFast (1)"
    );

    // 2. Login(2259) -> ECDH handshake -> ResourcePacksInfo -> HaveAllPacks -> ResourcePackStack("1.26.70")
    let login_batch = encode_batch(&[login_pkt], true, CompressionAlgo::Zlib, 64).unwrap();
    client.send_reliable(login_batch).await.unwrap();

    let hs_raw = client.recv_payload(Duration::from_secs(2)).await.unwrap();
    let hs_pkts = decode_batch(&hs_raw, true).unwrap();
    let hs_pkt = hs_pkts
        .iter()
        .find(|p| p.id == PKT_SERVER_TO_CLIENT_HANDSHAKE)
        .expect("ServerToClientHandshake");
    let mut hr = beichen_geyser::proto::io::BedrockReader::new(&hs_pkt.body);
    let hs_jwt = hr.read_string(8192).unwrap();
    let mut client_cipher =
        beichen_geyser::crypto::client_complete_handshake(&client_sk, &hs_jwt).unwrap();

    let c2s_hs = beichen_geyser::proto::batch::encode_batch_with_cipher(
        &[encode_client_to_server_handshake()],
        true,
        CompressionAlgo::Zlib,
        64,
        Some(&mut client_cipher),
    )
    .unwrap();
    client.send_reliable(c2s_hs).await.unwrap();

    let mut saw_rp_info = false;
    for _ in 0..4 {
        let raw = client.recv_payload(Duration::from_secs(2)).await.unwrap();
        let pkts = beichen_geyser::proto::batch::decode_batch_with_cipher(
            &raw,
            true,
            Some(&mut client_cipher),
        )
        .unwrap();
        if pkts.iter().any(|p| p.id == PKT_RESOURCE_PACKS_INFO) {
            saw_rp_info = true;
            break;
        }
    }
    assert!(saw_rp_info);

    let have_all = beichen_geyser::proto::batch::encode_batch_with_cipher(
        &[encode_resource_pack_client_response_v2225(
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
    let stack_pkt = stack_pkts
        .iter()
        .find(|p| p.id == PKT_RESOURCE_PACK_STACK)
        .expect("ResourcePackStack");
    let stack_str = String::from_utf8_lossy(&stack_pkt.body);
    assert!(
        stack_str.contains("1.26.70"),
        "protocol 2259 ResourcePackStack must advertise negotiated game version 1.26.70, got {stack_str:?}"
    );

    client.disconnect().await;
    running.shutdown().await;
}

#[test]
fn translator_handles_interact_respawn_sign_lectern_latency_emote_and_aim_assist() {
    use beichen_geyser::proto::entities::encode_respawn;
    use beichen_geyser::proto::io::{BedrockBlockPos, BedrockWriter, Vec3f};
    use beichen_geyser::proto::packets::{
        PKT_CLIENT_CAMERA_AIM_ASSIST, PKT_CONTAINER_OPEN, PKT_INTERACT, PKT_LECTERN_UPDATE,
        PKT_NETWORK_STACK_LATENCY, PKT_PACKET_VIOLATION_WARNING,
    };
    use beichen_geyser::proto::world_ui::{
        decode_network_stack_latency, encode_block_entity_data_v2225, encode_emote,
        encode_network_stack_latency, BedrockEmote,
    };
    use beichen_geyser::translator::SessionTranslator;
    use mc_nbt::{Compound, Tag};

    let mut ident = beichen_geyser::auth::BedrockIdentity {
        bedrock_name: "TouchPlayer".to_string(),
        java_username: "B_TouchPlayer".to_string(),
        java_uuid: floodgate_uuid_from_xuid("2535400000007777").unwrap(),
        xuid: "2535400000007777".to_string(),
        device_os: 1,
        current_input_mode: 2, // Touch
        language_code: "en_US".to_string(),
        game_version: "1.26.70".to_string(),
        skin_id: "Standard_Steve".to_string(),
        skin: beichen_geyser::auth::BedrockSkin::default_steve(),
        client_public_key_b64: String::new(),
        authenticated_via_oidc: false,
    };
    let mut cfg = GeyserConfig::default();
    cfg.disable_aim_assist = true;
    cfg.emote_offhand_swap = true;

    let mut tr = SessionTranslator::new(ident.clone(), &cfg);
    tr.encoder.player_entity_id = 42;
    tr.encoder.pos_x = 12.0;
    tr.encoder.pos_y = 65.0;
    tr.encoder.pos_z = -4.0;

    // 1. disable_aim_assist emits ClientCameraAimAssist on Java LOGIN.
    let login_out = tr.on_java_packet(play::clientbound::LOGIN, &[]);
    assert!(
        login_out
            .to_bedrock
            .iter()
            .any(|p| p.id == PKT_CLIENT_CAMERA_AIM_ASSIST),
        "disable_aim_assist=true must emit ClientCameraAimAssist on LOGIN"
    );

    // 2. PKT_INTERACT action 6 (OpenInventory) replies with ContainerOpen(window=0, type=0xFF).
    let mut w_open = BedrockWriter::with_capacity(16);
    w_open.write_u8(6);
    w_open.write_var_u64(42);
    let open_out = tr.on_bedrock_packet(&RawBedrockPacket::new(PKT_INTERACT, w_open.into_bytes()));
    assert_eq!(open_out.to_bedrock.len(), 1);
    assert_eq!(open_out.to_bedrock[0].id, PKT_CONTAINER_OPEN);
    assert_eq!(open_out.to_bedrock[0].body[0], 0);
    assert_eq!(open_out.to_bedrock[0].body[1], 0xFF);

    // 3. PKT_INTERACT action 3 (LeaveVehicle) emits PlayerInput { shift: true }.
    let mut w_leave = BedrockWriter::with_capacity(16);
    w_leave.write_u8(3);
    w_leave.write_var_u64(99);
    let leave_out =
        tr.on_bedrock_packet(&RawBedrockPacket::new(PKT_INTERACT, w_leave.into_bytes()));
    assert_eq!(leave_out.to_java.len(), 1);
    assert_eq!(leave_out.to_java[0].id, play::serverbound::PLAYER_INPUT);
    let mut s = leave_out.to_java[0].body.as_slice();
    let pinp = jsb::PlayerInput::decode(&mut s).unwrap();
    assert!(pinp.shift);

    // 4. PKT_RESPAWN state=2 -> ClientCommand { action: 0 } (Perform Respawn); state=0 ignored.
    let respawn_ready = encode_respawn(Vec3f::new(0.0, 64.0, 0.0), 2, 42);
    let r_out = tr.on_bedrock_packet(&respawn_ready);
    assert_eq!(r_out.to_java.len(), 1);
    assert_eq!(r_out.to_java[0].id, play::serverbound::CLIENT_COMMAND);
    let mut s = r_out.to_java[0].body.as_slice();
    let cmd = jsb::ClientCommand::decode(&mut s).unwrap();
    assert_eq!(cmd.action, 0);
    let respawn_search = encode_respawn(Vec3f::new(0.0, 64.0, 0.0), 0, 42);
    assert!(tr.on_bedrock_packet(&respawn_search).to_java.is_empty());

    // 5. PKT_BLOCK_ENTITY_DATA for Sign (front + back text) -> two SignUpdate packets (slot 1 & 0).
    let mut sign_nbt = Compound::new();
    sign_nbt.insert("id", Tag::String("Sign".to_string()));
    let mut front = Compound::new();
    front.insert("Text", Tag::String("Hello\nBedrock\r\nLine3\nLine4\nIgnored".to_string()));
    sign_nbt.insert("FrontText", Tag::Compound(front));
    let mut back = Compound::new();
    back.insert("Text", Tag::String("BackLine1\nBackLine2".to_string()));
    sign_nbt.insert("BackText", Tag::Compound(back));
    let be_pkt = encode_block_entity_data_v2225(BedrockBlockPos::new(10, 70, -5), &sign_nbt);
    let sign_out = tr.on_bedrock_packet(&be_pkt);
    assert_eq!(sign_out.to_java.len(), 2);
    assert_eq!(sign_out.to_java[0].id, play::serverbound::SIGN_UPDATE);
    assert_eq!(sign_out.to_java[1].id, play::serverbound::SIGN_UPDATE);
    let mut s0 = sign_out.to_java[0].body.as_slice();
    let su_front = jsb::SignUpdate::decode(&mut s0).unwrap();
    assert_eq!(su_front.slot, 1);
    assert_eq!(su_front.lines, ["Hello", "Bedrock", "Line3", "Line4"]);
    let mut s1 = sign_out.to_java[1].body.as_slice();
    let su_back = jsb::SignUpdate::decode(&mut s1).unwrap();
    assert_eq!(su_back.slot, 0);
    assert_eq!(su_back.lines, ["BackLine1", "BackLine2", "", ""]);

    // 6. PKT_LECTERN_UPDATE -> ContainerButtonClick (100 + page, or 3 for drop_book).
    let _ = tr.encoder.encode_open_container_override(
        7,
        25, // Lectern
        BedrockBlockPos::new(1, 64, 1),
        -1,
        1,
        17,
    );
    let mut w_lec = BedrockWriter::with_capacity(16);
    w_lec.write_u8(4);
    w_lec.write_u8(10);
    w_lec.write_s_block_pos(BedrockBlockPos::new(1, 64, 1));
    let lec_out =
        tr.on_bedrock_packet(&RawBedrockPacket::new(PKT_LECTERN_UPDATE, w_lec.into_bytes()));
    assert_eq!(lec_out.to_java.len(), 1);
    assert_eq!(
        lec_out.to_java[0].id,
        play::serverbound::CONTAINER_BUTTON_CLICK
    );
    let mut sl = lec_out.to_java[0].body.as_slice();
    let btn = jsb::ContainerButtonClick::decode(&mut sl).unwrap();
    assert_eq!(btn.container_id, 7);
    assert_eq!(btn.button_id, 104);

    // Protocol 944 carries the trailing `drop_book: bool` -> Java BUTTON_TAKE_BOOK (3).
    let mut tr944 = SessionTranslator::with_protocol(
        ident.clone(),
        &cfg,
        beichen_geyser::proto::codec::PROTOCOL_944,
    );
    let _ = tr944.encoder.encode_open_container_override(
        7,
        25, // Lectern
        BedrockBlockPos::new(1, 64, 1),
        -1,
        1,
        17,
    );
    let mut w_take = BedrockWriter::with_capacity(16);
    w_take.write_u8(0);
    w_take.write_u8(10);
    w_take.write_s_block_pos(BedrockBlockPos::new(1, 64, 1));
    w_take.write_bool(true);
    let take_out =
        tr944.on_bedrock_packet(&RawBedrockPacket::new(PKT_LECTERN_UPDATE, w_take.into_bytes()));
    let mut sl = take_out.to_java[0].body.as_slice();
    let take_btn = jsb::ContainerButtonClick::decode(&mut sl).unwrap();
    assert_eq!(take_btn.button_id, 3);

    // 7. PKT_NETWORK_STACK_LATENCY client echo (from_server=false).
    let lat_pkt = encode_network_stack_latency(123_456_789, false);
    let lat_out = tr.on_bedrock_packet(&lat_pkt);
    assert_eq!(lat_out.to_bedrock.len(), 1);
    assert_eq!(lat_out.to_bedrock[0].id, PKT_NETWORK_STACK_LATENCY);
    assert_eq!(
        decode_network_stack_latency(&lat_out.to_bedrock[0].body).unwrap(),
        (123_456_789, false)
    );

    // 8. PKT_EMOTE on Touch triggers SWAP_ITEM_WITH_OFFHAND (action=8); Mouse/KB does not.
    let emote_pkt = encode_emote(&BedrockEmote {
        entity_runtime_id: 42,
        emote_id: "test-emote".to_string(),
        emote_length: 40,
        xuid: "2535400000007777".to_string(),
        platform_id: String::new(),
        flags: 0,
    });
    let emote_out = tr.on_bedrock_packet(&emote_pkt);
    assert_eq!(emote_out.to_java.len(), 1);
    assert_eq!(emote_out.to_java[0].id, play::serverbound::PLAYER_ACTION);
    let mut se = emote_out.to_java[0].body.as_slice();
    let pa = jsb::PlayerAction::decode(&mut se).unwrap();
    assert_eq!(pa.action, 8);

    ident.current_input_mode = 1; // Mouse/KB
    let mut tr_kb = SessionTranslator::new(ident, &cfg);
    assert!(tr_kb.on_bedrock_packet(&emote_pkt).to_java.is_empty());

    // 9. PKT_PACKET_VIOLATION_WARNING is safely decoded without panic or bogus Java output.
    let mut w_viol = BedrockWriter::with_capacity(24);
    w_viol.write_var_i32(0);
    w_viol.write_var_i32(1);
    w_viol.write_var_i32(0x38);
    w_viol.write_string("test-context");
    let v_out = tr.on_bedrock_packet(&RawBedrockPacket::new(
        PKT_PACKET_VIOLATION_WARNING,
        w_viol.into_bytes(),
    ));
    assert!(v_out.to_java.is_empty());
}

#[test]
fn translator_item_stack_request_workstations_enchant_trade_anvil_and_grindstone() {
    use beichen_geyser::proto::inventory::{
        decode_item_stack_response, encode_item_stack_request, ItemStackRequestAction,
        ItemStackRequestEntry, ItemStackResponseStatus,
    };
    use beichen_geyser::proto::io::BedrockBlockPos;
    use beichen_geyser::translator::SessionTranslator;

    let ident = beichen_geyser::auth::BedrockIdentity {
        bedrock_name: "CraftPlayer".to_string(),
        java_username: "B_CraftPlayer".to_string(),
        java_uuid: floodgate_uuid_from_xuid("2535400000008888").unwrap(),
        xuid: "2535400000008888".to_string(),
        device_os: 7,
        current_input_mode: 1,
        language_code: "en_US".to_string(),
        game_version: "1.26.70".to_string(),
        skin_id: "Standard_Steve".to_string(),
        skin: beichen_geyser::auth::BedrockSkin::default_steve(),
        client_public_key_b64: String::new(),
        authenticated_via_oidc: false,
    };
    let mut tr = SessionTranslator::new(ident, &GeyserConfig::default());

    // 1. Enchanting Table (type=3): CraftRecipeOptional recipe_network_id=2 -> ContainerButtonClick(button=1)
    let _ = tr.encoder.encode_open_container_override(
        3,
        3,
        BedrockBlockPos::new(0, 64, 0),
        -1,
        2,
        13,
    );
    let enc_req = encode_item_stack_request(&[ItemStackRequestEntry {
        request_id: 10,
        actions: vec![ItemStackRequestAction::CraftRecipeOptional {
            recipe_network_id: 2,
            filter_string_index: -1,
        }],
        filter_strings: Vec::new(),
        filter_cause: 0,
    }]);
    let enc_out = tr.on_bedrock_packet(&enc_req);
    assert_eq!(enc_out.to_java.len(), 1);
    assert_eq!(
        enc_out.to_java[0].id,
        play::serverbound::CONTAINER_BUTTON_CLICK
    );
    let mut s = enc_out.to_java[0].body.as_slice();
    let btn = jsb::ContainerButtonClick::decode(&mut s).unwrap();
    assert_eq!(btn.container_id, 3);
    assert_eq!(btn.button_id, 1);

    // 2. Merchant / Trading (type=15): CraftRecipe recipe_network_id=3 -> SelectTrade(item=2)
    let _ = tr.encoder.encode_open_container_override(
        4,
        15,
        BedrockBlockPos::new(0, 64, 0),
        99,
        3,
        19,
    );
    let trade_req = encode_item_stack_request(&[ItemStackRequestEntry {
        request_id: 11,
        actions: vec![ItemStackRequestAction::CraftRecipe {
            recipe_network_id: 3,
            times_crafted: 1,
        }],
        filter_strings: Vec::new(),
        filter_cause: 0,
    }]);
    let trade_out = tr.on_bedrock_packet(&trade_req);
    assert_eq!(trade_out.to_java.len(), 1);
    assert_eq!(trade_out.to_java[0].id, play::serverbound::SELECT_TRADE);
    let mut s = trade_out.to_java[0].body.as_slice();
    let sel = jsb::SelectTrade::decode(&mut s).unwrap();
    assert_eq!(sel.item, 2);

    // 3. Anvil (type=5): CraftRecipeOptional filter_string_index=0 -> RenameItem("Excalibur")
    let _ = tr.encoder.encode_open_container_override(
        5,
        5,
        BedrockBlockPos::new(0, 64, 0),
        -1,
        3,
        9,
    );
    let anvil_req = encode_item_stack_request(&[ItemStackRequestEntry {
        request_id: 12,
        actions: vec![ItemStackRequestAction::CraftRecipeOptional {
            recipe_network_id: 0,
            filter_string_index: 0,
        }],
        filter_strings: vec!["Excalibur".to_string()],
        filter_cause: 0,
    }]);
    let anvil_out = tr.on_bedrock_packet(&anvil_req);
    assert_eq!(anvil_out.to_java.len(), 1);
    assert_eq!(anvil_out.to_java[0].id, play::serverbound::RENAME_ITEM);
    let mut s = anvil_out.to_java[0].body.as_slice();
    let ren = jsb::RenameItem::decode(&mut s).unwrap();
    assert_eq!(ren.name, "Excalibur");

    // 4. Grindstone & Loom craft markers return ItemStackResponseStatus::Ok.
    let gs_req = encode_item_stack_request(&[ItemStackRequestEntry {
        request_id: 13,
        actions: vec![
            ItemStackRequestAction::CraftGrindstone {
                recipe_network_id: 0,
                times_crafted: 1,
                cost: 0,
            },
            ItemStackRequestAction::CraftLoom {
                pattern_id: "cre".to_string(),
                times_crafted: 1,
            },
        ],
        filter_strings: Vec::new(),
        filter_cause: 0,
    }]);
    let gs_out = tr.on_bedrock_packet(&gs_req);
    let resps = decode_item_stack_response(&gs_out.to_bedrock[0].body).unwrap();
    assert_eq!(resps.len(), 1);
    assert_eq!(resps[0].status, ItemStackResponseStatus::Ok);
}

#[test]
fn translator_handles_rider_jump_flight_swimming_and_stop_sleeping() {
    use beichen_geyser::proto::io::{BedrockBlockPos, BedrockWriter, Vec2f, Vec3f};
    use beichen_geyser::proto::packets::{
        encode_rider_jump, PKT_PLAYER_ACTION, PKT_PLAYER_AUTH_INPUT,
    };
    use beichen_geyser::translator::SessionTranslator;
    use mc_data::packets::play;
    use mc_protocol::packets::play_serverbound as jsb;
    use mc_protocol::Decode;

    let ident = beichen_geyser::auth::BedrockIdentity {
        bedrock_name: "RiderFlySwim".to_string(),
        java_username: "B_RiderFlySwim".to_string(),
        java_uuid: floodgate_uuid_from_xuid("2535400000008811").unwrap(),
        xuid: "2535400000008811".to_string(),
        device_os: 7,
        current_input_mode: 1,
        language_code: "en_US".to_string(),
        game_version: "1.26.66".to_string(),
        skin_id: "Standard_Steve".to_string(),
        skin: beichen_geyser::auth::BedrockSkin::default_steve(),
        client_public_key_b64: String::new(),
        authenticated_via_oidc: false,
    };
    let mut tr = SessionTranslator::new(ident, &GeyserConfig::default());
    tr.encoder.player_entity_id = 42;

    // 1. RiderJump (0x14): > 0 -> START_RIDING_JUMP(3), 0 -> STOP_RIDING_JUMP(4)
    let out_jump = tr.on_bedrock_packet(&encode_rider_jump(85));
    assert_eq!(out_jump.to_java.len(), 1);
    assert_eq!(out_jump.to_java[0].id, play::serverbound::PLAYER_COMMAND);
    let mut s = out_jump.to_java[0].body.as_slice();
    let cmd = jsb::PlayerCommand::decode(&mut s).unwrap();
    assert_eq!(cmd.id, 42);
    assert_eq!(cmd.action, 3);
    assert_eq!(cmd.data, 85);

    let out_stop = tr.on_bedrock_packet(&encode_rider_jump(0));
    assert_eq!(out_stop.to_java.len(), 1);
    let mut s = out_stop.to_java[0].body.as_slice();
    let cmd = jsb::PlayerCommand::decode(&mut s).unwrap();
    assert_eq!(cmd.action, 4);
    assert_eq!(cmd.data, 0);

    // Helper to build a minimal v2225 PlayerAuthInput packet with given input flag bit indices.
    let make_auth_input = |flag_bits: &[i32], tick: u64| {
        let mut w = BedrockWriter::with_capacity(64);
        w.write_f32_le(0.0); // pitch
        w.write_f32_le(0.0); // yaw
        w.write_vec3f(Vec3f::new(0.0, 65.62, 0.0));
        w.write_vec2f(Vec2f { x: 0.0, y: 1.0 });
        w.write_f32_le(0.0); // head_yaw
        w.write_var_u32(flag_bits.len() as u32);
        for &bit in flag_bits {
            w.write_var_i32(bit);
        }
        w.write_var_u32(1); // input_mode
        w.write_var_u32(0); // play_mode
        w.write_var_i32(2); // interaction_model
        w.write_vec2f(Vec2f { x: 0.0, y: 0.0 }); // interact_rot
        w.write_var_u64(tick);
        w.write_vec3f(Vec3f::ZERO);
        for _ in 0..5 {
            w.write_bool(false); // optional interaction/stack/block_actions/vehicle_rot/predicted_veh
        }
        w.write_vec2f(Vec2f { x: 0.0, y: 1.0 });
        w.write_vec3f(Vec3f::new(0.0, 0.0, 1.0));
        w.write_vec2f(Vec2f { x: 0.0, y: 1.0 });
        RawBedrockPacket::new(PKT_PLAYER_AUTH_INPUT, w.into_bytes())
    };

    // 2. PlayerAuthInput START_FLYING (42) -> PLAYER_ABILITIES(is_flying=true), duplicate ignored, STOP_FLYING (43) -> false
    let out_fly = tr.on_bedrock_packet(&make_auth_input(&[42], 1));
    let fly_pkts: Vec<_> = out_fly
        .to_java
        .iter()
        .filter(|p| p.id == play::serverbound::PLAYER_ABILITIES)
        .collect();
    assert_eq!(fly_pkts.len(), 1);
    let mut s = fly_pkts[0].body.as_slice();
    assert!(jsb::PlayerAbilities::decode(&mut s).unwrap().is_flying);

    let out_fly_dup = tr.on_bedrock_packet(&make_auth_input(&[42], 2));
    assert!(out_fly_dup
        .to_java
        .iter()
        .all(|p| p.id != play::serverbound::PLAYER_ABILITIES));

    let out_unfly = tr.on_bedrock_packet(&make_auth_input(&[43], 3));
    let unfly_pkts: Vec<_> = out_unfly
        .to_java
        .iter()
        .filter(|p| p.id == play::serverbound::PLAYER_ABILITIES)
        .collect();
    assert_eq!(unfly_pkts.len(), 1);
    let mut s = unfly_pkts[0].body.as_slice();
    assert!(!jsb::PlayerAbilities::decode(&mut s).unwrap().is_flying);

    // 3. PlayerAuthInput START_SWIMMING (29) / STOP_SWIMMING (30) -> PLAYER_COMMAND START_SPRINTING(1) / STOP_SPRINTING(2)
    let out_swim = tr.on_bedrock_packet(&make_auth_input(&[29], 4));
    let swim_cmd = out_swim
        .to_java
        .iter()
        .find(|p| p.id == play::serverbound::PLAYER_COMMAND)
        .expect("START_SWIMMING emits PLAYER_COMMAND");
    let mut s = swim_cmd.body.as_slice();
    assert_eq!(jsb::PlayerCommand::decode(&mut s).unwrap().action, 1);

    let out_unswim = tr.on_bedrock_packet(&make_auth_input(&[30], 5));
    let unswim_cmd = out_unswim
        .to_java
        .iter()
        .find(|p| p.id == play::serverbound::PLAYER_COMMAND)
        .expect("STOP_SWIMMING emits PLAYER_COMMAND");
    let mut s = unswim_cmd.body.as_slice();
    assert_eq!(jsb::PlayerCommand::decode(&mut s).unwrap().action, 2);

    // 4. PKT_PLAYER_ACTION StopSleeping(6) -> PLAYER_COMMAND STOP_SLEEPING(0)
    let mut w = BedrockWriter::with_capacity(24);
    w.write_var_u64(42);
    w.write_var_i32(6); // StopSleeping
    w.write_s_block_pos(BedrockBlockPos::new(1, 64, 2));
    w.write_s_block_pos(BedrockBlockPos::new(1, 64, 2));
    w.write_var_i32(0);
    let out_wake = tr.on_bedrock_packet(&RawBedrockPacket::new(PKT_PLAYER_ACTION, w.into_bytes()));
    assert_eq!(out_wake.to_java.len(), 1);
    assert_eq!(out_wake.to_java[0].id, play::serverbound::PLAYER_COMMAND);
    let mut s = out_wake.to_java[0].body.as_slice();
    let wake_cmd = jsb::PlayerCommand::decode(&mut s).unwrap();
    assert_eq!(wake_cmd.id, 42);
    assert_eq!(wake_cmd.action, 0);
}
