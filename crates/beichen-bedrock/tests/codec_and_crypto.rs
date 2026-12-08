//! Comprehensive unit & roundtrip tests for `beichen-bedrock`:
//! - P-384 ECDH + AES-256-CTR encrypted `0xFE` game batches
//! - Modern OIDC RS256 & ES384 `MultiplayerToken` + legacy ES384 chain verification
//! - Rolling versioned `BedrockCodec` (`944` & BDS `1.26.66.1` protocol `2225`)
//! - Full packet roundtrips (`PlayerAuthInput`, `ItemStackRequest`/`Response`, `PlayerList` with skins,
//!   `SetActorData`, `CorrectPlayerMovePrediction`, `SubChunkRequest`, `BlockEntityData`, `UpdateTrade`,
//!   `ModalFormResponse`, `NetworkStackLatency`, `Respawn`)
//! - Runtime `mappings.bin.zlib` archive loading

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use beichen_bedrock::auth::{
    build_oidc_es384_test_login_packet, parse_login_identity_full, BedrockSkin, JwkEntry,
    JwksKeySet, MOJANG_BEDROCK_ROOT_KEY_B64, MOJANG_OIDC_AUDIENCE, MOJANG_OIDC_ISSUER,
};
use beichen_bedrock::config::{BedrockAuthType, CompressionAlgo, GeyserConfig};
use beichen_bedrock::crypto::{
    client_complete_handshake, encode_spki_b64, generate_p384_secret_key,
    server_initiate_handshake,
};
use beichen_bedrock::forms::{CustomForm, FormResponse, ModalForm, SimpleForm};
use beichen_bedrock::mapping::BedrockMappings;
use beichen_bedrock::proto::batch::{
    decode_batch_with_cipher, encode_batch_with_cipher, RawBedrockPacket,
};
use beichen_bedrock::proto::codec::{BedrockCodec, BedrockProtocolVersion, PROTOCOL_2225, PROTOCOL_944};
use beichen_bedrock::proto::io::{BedrockBlockPos, BedrockReader, BedrockWriter, Vec2f, Vec3f};
use beichen_bedrock::proto::nbt::write_disk_nbt_compound;
use beichen_bedrock::proto::packets::{
    actor_data_key, actor_flags, actor_flags_ext, alloc_stack_network_id, decode_block_entity_data,
    decode_correct_player_move_prediction, decode_item_stack_request, decode_item_stack_response,
    decode_login, decode_modal_form_response, decode_network_stack_latency,
    decode_packet_violation_warning, decode_player_auth_input, decode_player_list, decode_respawn,
    decode_server_to_client_handshake, decode_set_actor_data, decode_sub_chunk_request,
    decode_update_trade_display_and_nbt, encode_block_entity_data, encode_byte_float,
    encode_client_to_server_handshake, encode_correct_player_move_prediction,
    encode_item_stack_request, encode_item_stack_response, encode_login,
    encode_modal_form_request, encode_modal_form_response, encode_network_stack_latency,
    encode_player_auth_input, encode_player_enchant_options, encode_player_hotbar,
    encode_player_list_add, encode_player_list_remove, encode_respawn,
    encode_server_to_client_handshake, encode_set_actor_data, encode_sub_chunk_request,
    encode_text, encode_update_trade, input_flags, ActorDataValue, BedrockEnchantmentInstance,
    BedrockEnchantmentOption, BedrockInventoryTx, BedrockItemStack, BedrockPlayerActionType,
    BedrockTextType, CorrectPlayerMovePredictionPacket, ItemStackRequestAction,
    ItemStackRequestEntry, ItemStackResponseContainer, ItemStackResponseEntry,
    ItemStackResponseSlot, ItemStackResponseStatus, ModalFormResponseData, PlayerAuthInputData,
    PlayerAuthItemInteraction, PlayerBlockAction, PlayerListAction, PlayerListAddEntry,
    RecipeIngredientBrief, SetActorDataPacket, StackRequestSlotInfo, SubChunkOffset,
    SubChunkRequestData, PKT_CLIENT_TO_SERVER_HANDSHAKE, PKT_PLAYER_ENCHANT_OPTIONS,
    PKT_PLAYER_HOTBAR, PKT_SERVER_TO_CLIENT_HANDSHAKE,
};
use mc_nbt::{Compound, Tag};
use uuid::Uuid;

#[test]
fn encrypted_batch_roundtrip_over_ecdh_handshake() {
    let client_sk = generate_p384_secret_key();
    let client_spki_b64 = encode_spki_b64(&client_sk.public_key()).unwrap();

    // Server emits ServerToClientHandshake (0x03)
    let mut server_bundle = server_initiate_handshake(&client_spki_b64).unwrap();
    let s2c_pkt = encode_server_to_client_handshake(&server_bundle.handshake_jwt);
    assert_eq!(s2c_pkt.id, PKT_SERVER_TO_CLIENT_HANDSHAKE);

    // Client decodes 0x03, completes ECDH, sends ClientToServerHandshake (0x04)
    let decoded_jwt = decode_server_to_client_handshake(&s2c_pkt.body).unwrap();
    let mut client_cipher = client_complete_handshake(&client_sk, &decoded_jwt).unwrap();
    let c2s_pkt = encode_client_to_server_handshake();
    assert_eq!(c2s_pkt.id, PKT_CLIENT_TO_SERVER_HANDSHAKE);
    assert!(c2s_pkt.body.is_empty());

    // Exchange encrypted Zlib + Snappy + Uncompressed batches
    for algo in [CompressionAlgo::Zlib, CompressionAlgo::Snappy, CompressionAlgo::None] {
        let pkt = encode_text(BedrockTextType::System, "", "Encrypted hello from BeichenMC!");
        let wire = encode_batch_with_cipher(
            &[pkt.clone()],
            true,
            algo,
            1,
            Some(&mut server_bundle.cipher),
        )
        .unwrap();
        let decoded = decode_batch_with_cipher(&wire, true, Some(&mut client_cipher)).unwrap();
        assert_eq!(decoded, vec![pkt]);
    }

    // Tampered encrypted batch must fail checksum
    let mut bad = encode_batch_with_cipher(
        &[RawBedrockPacket::new(0x0A, vec![1, 2, 3])],
        true,
        CompressionAlgo::None,
        256,
        Some(&mut server_bundle.cipher),
    )
    .unwrap();
    let last = bad.len() - 1;
    bad[last] ^= 0xFF;
    assert!(decode_batch_with_cipher(&bad, true, Some(&mut client_cipher)).is_err());
}

#[test]
fn oidc_rs256_multiplayer_token_and_client_data_verification() {
    use p384::ecdsa::signature::Signer as EcSigner;
    use p384::ecdsa::{Signature as P384Sig, SigningKey as P384Sk};
    use rsa::pkcs1v15::SigningKey as RsaSk;
    use rsa::signature::{RandomizedSigner, SignatureEncoding};
    use rsa::traits::PublicKeyParts;
    use rsa::RsaPrivateKey;
    use sha2::Sha256;

    // Generate a 2048-bit RSA test issuer key for RS256 OIDC verification
    let mut rsa_rng = rsa::rand_core::OsRng;
    let rsa_priv = RsaPrivateKey::new(&mut rsa_rng, 2048).expect("rsa keygen");
    let rsa_pub = rsa_priv.to_public_key();
    let n_b64 = URL_SAFE_NO_PAD.encode(rsa_pub.n().to_bytes_be());
    let e_b64 = URL_SAFE_NO_PAD.encode(rsa_pub.e().to_bytes_be());

    let client_sk = generate_p384_secret_key();
    let client_spki_b64 = encode_spki_b64(&client_sk.public_key()).unwrap();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;

    let hdr = serde_json::json!({ "alg": "RS256", "kid": "mojang-rs256-test" });
    let payload = serde_json::json!({
        "iss": MOJANG_OIDC_ISSUER,
        "aud": MOJANG_OIDC_AUDIENCE,
        "nbf": now_secs - 30,
        "exp": now_secs + 3600,
        "xid": "2535400000009999",
        "xname": "RsaOidcHero",
        "cpk": client_spki_b64,
    });
    let h_b64 = URL_SAFE_NO_PAD.encode(hdr.to_string().as_bytes());
    let p_b64 = URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes());
    let signing_input = format!("{h_b64}.{p_b64}");
    let rsa_signer = RsaSk::<Sha256>::new(rsa_priv);
    let rsa_sig = rsa_signer.sign_with_rng(&mut rsa_rng, signing_input.as_bytes());
    let token_jwt = format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(rsa_sig.to_bytes())
    );

    let outer_json = serde_json::json!({
        "AuthenticationType": 0,
        "Certificate": "",
        "Token": token_jwt,
    })
    .to_string();

    let cd_hdr = serde_json::json!({ "alg": "ES384", "x5u": client_spki_b64 });
    let cd_payload = serde_json::json!({
        "DeviceOS": 1,
        "CurrentInputMode": 2,
        "LanguageCode": "es_ES",
        "GameVersion": "1.26.66",
        "SkinId": "Mobile_Skin",
        "SkinData": STANDARD.encode([0x11u8; 16]),
        "SkinImageWidth": 2,
        "SkinImageHeight": 2,
        "PersonaSkin": true,
    });
    let cd_h = URL_SAFE_NO_PAD.encode(cd_hdr.to_string().as_bytes());
    let cd_p = URL_SAFE_NO_PAD.encode(cd_payload.to_string().as_bytes());
    let cd_in = format!("{cd_h}.{cd_p}");
    let cd_sig: P384Sig = P384Sk::from(&client_sk).sign(cd_in.as_bytes());
    let cd_jwt = format!("{cd_in}.{}", URL_SAFE_NO_PAD.encode(cd_sig.to_bytes()));

    let jwks = JwksKeySet {
        keys: vec![JwkEntry {
            kty: "RSA".into(),
            kid: "mojang-rs256-test".into(),
            alg: "RS256".into(),
            crv: String::new(),
            n: n_b64,
            e: e_b64,
            x: String::new(),
            y: String::new(),
            x5u: String::new(),
        }],
    };

    let raw = encode_login(PROTOCOL_2225, &outer_json, &cd_jwt);
    let login = decode_login(&raw.body).unwrap();
    let cfg = GeyserConfig {
        auth_type: BedrockAuthType::Online,
        ..GeyserConfig::default()
    };
    let id =
        parse_login_identity_full(&login, &cfg, MOJANG_BEDROCK_ROOT_KEY_B64, Some(&jwks)).unwrap();
    assert!(id.authenticated_via_oidc);
    assert_eq!(id.bedrock_name, "RsaOidcHero");
    assert_eq!(id.java_username, "B_RsaOidcHero");
    assert_eq!(id.device_os, 1);
    assert_eq!(id.current_input_mode, 2);
    assert!(id.skin.persona_skin);
    assert_eq!(id.skin.skin_data.len(), 16);

    // Also verify ES384 OIDC helper
    let (raw2, jwks2, _) =
        build_oidc_es384_test_login_packet(PROTOCOL_2225, "EsOidc", "2535400000008888");
    let login2 = decode_login(&raw2.body).unwrap();
    let id2 =
        parse_login_identity_full(&login2, &cfg, MOJANG_BEDROCK_ROOT_KEY_B64, Some(&jwks2))
            .unwrap();
    assert_eq!(id2.bedrock_name, "EsOidc");
}

#[test]
fn rolling_codec_dispatches_944_and_bds_2225() {
    let c944 = BedrockCodec::for_protocol(PROTOCOL_944).expect("944 supported");
    assert_eq!(c944.version(), BedrockProtocolVersion::V944(944));
    assert_eq!(c944.version().default_game_version(), "26.10");

    let c2225 = BedrockCodec::for_protocol(PROTOCOL_2225).expect("2225 supported");
    assert_eq!(c2225.version(), BedrockProtocolVersion::V2225(2225));
    assert_eq!(c2225.version().default_game_version(), "1.26.66");

    assert!(BedrockCodec::for_protocol(100).is_none());
}

#[test]
fn full_item_stack_request_and_response_roundtrip() {
    let slot_a = StackRequestSlotInfo {
        container_id: 27,
        dynamic_id: None,
        slot: 0,
        stack_network_id: 101,
    };
    let slot_b = StackRequestSlotInfo {
        container_id: 58,
        dynamic_id: Some(7),
        slot: 0,
        stack_network_id: 0,
    };
    let reqs = vec![ItemStackRequestEntry {
        request_id: 42,
        actions: vec![
            ItemStackRequestAction::Take {
                count: 16,
                source: slot_a.clone(),
                destination: slot_b.clone(),
            },
            ItemStackRequestAction::Place {
                count: 8,
                source: slot_b.clone(),
                destination: slot_a.clone(),
            },
            ItemStackRequestAction::Swap {
                source: slot_a.clone(),
                destination: slot_b.clone(),
            },
            ItemStackRequestAction::Drop {
                count: 1,
                source: slot_a.clone(),
                randomly: false,
            },
            ItemStackRequestAction::Destroy {
                count: 1,
                source: slot_a.clone(),
            },
            ItemStackRequestAction::Consume {
                count: 1,
                source: slot_a.clone(),
            },
            ItemStackRequestAction::Create { results_slot: 0 },
            ItemStackRequestAction::BeaconPayment {
                primary_effect: 1,
                secondary_effect: 10,
            },
            ItemStackRequestAction::MineBlock {
                hotbar_slot: 0,
                predicted_durability: 250,
                stack_network_id: 101,
            },
            ItemStackRequestAction::CraftRecipe {
                recipe_network_id: 55,
                times_crafted: 2,
            },
            ItemStackRequestAction::CraftRecipeAuto {
                recipe_network_id: 56,
                times_crafted: 1,
                ingredients: vec![RecipeIngredientBrief {
                    descriptor_type: 1,
                    item_name: "minecraft:oak_planks".into(),
                    item_id: beichen_bedrock::mapping::BedrockMappings::global()
                        .item_registry
                        .iter()
                        .find(|e| e.name == "minecraft:oak_planks")
                        .map(|e| e.runtime_id)
                        .unwrap_or(5),
                    aux_value: 0,
                    count: 4,
                }],
            },
            ItemStackRequestAction::CraftCreative {
                creative_item_network_id: 12,
                times_crafted: 1,
            },
            ItemStackRequestAction::CraftRecipeOptional {
                recipe_network_id: 77,
                filter_string_index: 0,
            },
            ItemStackRequestAction::CraftGrindstone {
                recipe_network_id: 88,
                times_crafted: 1,
                cost: 3,
            },
            ItemStackRequestAction::CraftLoom {
                pattern_id: "bo".into(),
                times_crafted: 1,
            },
            ItemStackRequestAction::CraftReserved {
                reserved_id: "reserved:test".into(),
                times_crafted: 1,
            },
            ItemStackRequestAction::CraftNonImplemented,
            ItemStackRequestAction::LabTableCombine,
            ItemStackRequestAction::CraftResultsDeprecated {
                result_items: vec![BedrockItemStack {
                    network_id: beichen_bedrock::mapping::BedrockMappings::global()
                        .item_registry
                        .iter()
                        .find(|e| e.name == "minecraft:oak_planks")
                        .map(|e| i32::from(e.runtime_id))
                        .unwrap_or(0),
                    count: 4,
                    metadata: 0,
                    block_runtime_id: 1234,
                    extra_data: vec![],
                }],
                times_crafted: 1,
            },
        ],
        filter_strings: vec!["Excalibur".into()],
        filter_cause: 0,
    }];

    let pkt = encode_item_stack_request(&reqs);
    let decoded = decode_item_stack_request(&pkt.body).unwrap();
    assert_eq!(decoded, reqs);

    let resps = vec![ItemStackResponseEntry {
        status: ItemStackResponseStatus::Ok,
        request_id: 42,
        containers: vec![ItemStackResponseContainer {
            container_id: 27,
            dynamic_id: None,
            slots: vec![ItemStackResponseSlot {
                slot: 0,
                hotbar_slot: 0,
                count: 48,
                stack_network_id: 102,
                custom_name: "Excalibur".into(),
                filtered_custom_name: "Excalibur".into(),
                durability_correction: 0,
            }],
        }],
    }];
    let resp_pkt = encode_item_stack_response(&resps);
    let resp_dec = decode_item_stack_response(&resp_pkt.body).unwrap();
    assert_eq!(resp_dec, resps);
}

#[test]
fn full_player_auth_input_player_list_set_actor_data_and_misc_roundtrips() {
    // 1. PlayerAuthInput with inline item interaction + block actions + vectors
    let auth_in = PlayerAuthInputData {
        pitch: 12.5,
        yaw: 90.0,
        position: Vec3f::new(10.0, 65.62, -4.0),
        move_vec: Vec2f { x: 0.5, y: 1.0 },
        head_yaw: 91.0,
        input_flags: input_flags::SPRINTING
            | input_flags::START_SNEAKING
            | input_flags::PERFORM_ITEM_INTERACTION
            | input_flags::PERFORM_BLOCK_ACTIONS,
        input_flags_ext: 0,
        input_mode: 1,
        play_mode: 0,
        interaction_model: 2,
        interact_rot: Vec2f { x: 12.5, y: 90.0 },
        tick: 500,
        delta: Vec3f::new(0.1, 0.0, -0.2),
        item_interaction: Some(PlayerAuthItemInteraction {
            action_type: 0,
            block_pos: BedrockBlockPos::new(10, 64, -3),
            face: 1,
            hotbar_slot: 2,
            held_item: BedrockItemStack {
                network_id: 1,
                count: 64,
                metadata: 0,
                block_runtime_id: 99,
                extra_data: vec![],
            },
            player_pos: Vec3f::new(10.0, 65.62, -4.0),
            click_pos: Vec3f::new(0.5, 1.0, 0.5),
            block_runtime_id: 99,
        }),
        item_stack_request: None,
        block_actions: vec![PlayerBlockAction {
            action_type: 0,
            pos: Some(BedrockBlockPos::new(10, 64, -3)),
            face: 1,
        }],
        analog_move_vec: Vec2f { x: 0.5, y: 1.0 },
        camera_orientation: Vec3f::new(0.0, 0.0, 1.0),
        raw_move_vec: Vec2f { x: 0.5, y: 1.0 },
    };
    let auth_pkt = encode_player_auth_input(&auth_in);
    let auth_dec = decode_player_auth_input(&auth_pkt.body).unwrap();
    assert_eq!(auth_dec, auth_in);

    // 2. CorrectPlayerMovePrediction
    let corr = CorrectPlayerMovePredictionPacket {
        prediction_type: 0,
        position: Vec3f::new(10.0, 65.62, -4.0),
        delta: Vec3f::ZERO,
        rotation: Vec2f { x: 0.0, y: 90.0 },
        vehicle_angular_velocity: None,
        on_ground: true,
        tick: 500,
    };
    assert_eq!(
        decode_correct_player_move_prediction(&encode_correct_player_move_prediction(&corr).body)
            .unwrap(),
        corr
    );

    // 3. PlayerList with full BedrockSkin (Add & Remove)
    let u = Uuid::new_v4();
    let add_entry = PlayerListAddEntry {
        uuid: u,
        entity_unique_id: 7,
        username: "B_Steve".into(),
        xuid: "2535400000000001".into(),
        platform_chat_id: String::new(),
        build_platform: 7,
        skin: BedrockSkin::default_steve(),
        is_teacher: false,
        is_host: false,
        is_sub_client: false,
        color: 0xFFFF_FFFF,
    };
    let pl_add = encode_player_list_add(&[add_entry.clone()]);
    assert_eq!(
        decode_player_list(&pl_add.body).unwrap(),
        PlayerListAction::Add(vec![add_entry])
    );
    let pl_rem = encode_player_list_remove(&[u]);
    assert_eq!(
        decode_player_list(&pl_rem.body).unwrap(),
        PlayerListAction::Remove(vec![u])
    );

    // 4. SetActorData (full dictionary + flags/flags2)
    let mut actor_data = SetActorDataPacket::with_flags(
        7,
        actor_flags::SNEAKING,
        actor_flags_ext::BLOCKING | (1 << 3),
        501,
    );
    actor_data
        .metadata
        .push((actor_data_key::NAMETAG, ActorDataValue::String("Hero".into())));
    actor_data
        .metadata
        .push((actor_data_key::SCALE, ActorDataValue::Float(1.0)));
    let sad_pkt = encode_set_actor_data(&actor_data);
    assert_eq!(decode_set_actor_data(&sad_pkt.body).unwrap(), actor_data);

    // 5. SubChunkRequest, BlockEntityData, UpdateTrade, NetworkStackLatency, Respawn, ModalFormResponse
    let scr = SubChunkRequestData {
        dimension: 0,
        base_position: BedrockBlockPos::new(0, 4, 0),
        offsets: vec![SubChunkOffset { dx: 0, dy: 0, dz: 0 }],
    };
    assert_eq!(
        decode_sub_chunk_request(&encode_sub_chunk_request(&scr).body).unwrap(),
        scr
    );

    let mut be_nbt = Compound::new();
    be_nbt.insert("id", Tag::String("Sign".into()));
    let be_pkt = encode_block_entity_data(BedrockBlockPos::new(1, 64, 2), &be_nbt);
    let (be_pos, be_dec) = decode_block_entity_data(&be_pkt.body).unwrap();
    assert_eq!(be_pos, BedrockBlockPos::new(1, 64, 2));
    assert_eq!(be_dec.get("id"), Some(&Tag::String("Sign".into())));

    let mut trade_nbt = Compound::new();
    trade_nbt.insert("Tier", Tag::Int(1));
    let trade_pkt = encode_update_trade(1, 15, 0, 1, 99, 1, "Librarian", true, false, &trade_nbt);
    let (tw, tname, tnbt) = decode_update_trade_display_and_nbt(&trade_pkt.body).unwrap();
    assert_eq!((tw, tname.as_str()), (1, "Librarian"));
    assert_eq!(tnbt.get("Tier"), Some(&Tag::Int(1)));

    let lat_pkt = encode_network_stack_latency(123_456_789, true);
    assert_eq!(
        decode_network_stack_latency(&lat_pkt.body).unwrap(),
        (123_456_789, true)
    );

    let resp_pkt = encode_respawn(Vec3f::new(0.0, 64.0, 0.0), 1, 7);
    assert_eq!(
        decode_respawn(&resp_pkt.body).unwrap(),
        (Vec3f::new(0.0, 64.0, 0.0), 1, 7)
    );

    let _form_req = encode_modal_form_request(1, &SimpleForm::new("T", "C").button("OK").to_json());
    let _modal_json = ModalForm::new("Confirm", "Go?", "Yes", "No").to_json();
    let _custom_json = CustomForm::new("Cfg").toggle("On", true).to_json();
    let mf_resp = ModalFormResponseData {
        form_id: 1,
        response_json: Some("0".into()),
        cancel_reason: None,
    };
    let mf_dec = decode_modal_form_response(&encode_modal_form_response(&mf_resp).body).unwrap();
    assert_eq!(mf_dec, mf_resp);
    assert_eq!(
        FormResponse::parse(mf_dec.response_json.as_deref()).unwrap(),
        FormResponse::Simple(0)
    );

    // 6. Mappings fallback sanity
    let maps = BedrockMappings::global();
    assert_ne!(maps.air_runtime_id, maps.stone_runtime_id);
    assert_ne!(maps.water_runtime_id, maps.air_runtime_id);
}

#[test]
fn protocol_2225_audit_fixes_unit_tests() {
    // 1. ByteFloat wrapping (no saturation at 127 for >= 180 deg)
    assert_eq!(encode_byte_float(0.0), 0);
    assert_eq!(encode_byte_float(90.0), 64);
    assert_eq!(encode_byte_float(180.0), 128);
    assert_eq!(encode_byte_float(270.0), 192);
    assert_eq!(encode_byte_float(-90.0), 192);
    assert_eq!(encode_byte_float(360.0), 0);

    // 2. Disk LE-NBT writer (u16_le string lengths, fixed i32_le/i64_le, i32_le list/array lengths)
    let mut c = Compound::new();
    c.insert("id", Tag::String("Chest".into()));
    c.insert("x", Tag::Int(65));
    c.insert("ts", Tag::Long(0x0102_0304_0506_0708));
    c.insert("arr", Tag::IntArray(vec![1, -2]));
    c.insert("larr", Tag::LongArray(vec![9]));
    c.insert("list", Tag::List(vec![Tag::Byte(7), Tag::Byte(8)].into()));
    let mut w = BedrockWriter::with_capacity(128);
    write_disk_nbt_compound(&mut w, "", &c);
    let bytes = w.into_bytes();
    assert_eq!(bytes[0], 10); // TAG_Compound
    assert_eq!(&bytes[1..3], &0u16.to_le_bytes()); // root name u16_le = 0
    assert_eq!(*bytes.last().unwrap(), 0); // TAG_End
    let needle = [5u8, 0u8, b'C', b'h', b'e', b's', b't'];
    assert!(
        bytes.windows(needle.len()).any(|win| win == needle),
        "expected u16_le length-prefixed Disk LE-NBT string 'Chest'"
    );
    let x_needle = [3u8, 1u8, 0u8, b'x', 65u8, 0, 0, 0];
    assert!(
        bytes.windows(x_needle.len()).any(|win| win == x_needle),
        "expected fixed i32_le for Disk LE-NBT TAG_Int"
    );

    // 3. BlockEntityData v2225 signed BlockPos roundtrip at odd & negative Y
    let codec2225 = BedrockCodec::for_protocol(PROTOCOL_2225).unwrap();
    for pos in [
        BedrockBlockPos::new(2, 65, -3),
        BedrockBlockPos::new(-10, -12, 7),
    ] {
        let mut be = Compound::new();
        be.insert("id", Tag::String("Sign".into()));
        let pkt = codec2225.encode_block_entity_data(pos, &be);
        let (dec_pos, dec_nbt) = codec2225.decode_block_entity_data(&pkt.body).unwrap();
        assert_eq!(dec_pos, pos);
        assert_eq!(dec_nbt.get("id"), Some(&Tag::String("Sign".into())));
    }

    // 4. PacketViolationWarning (0x9C) decoder
    let mut pw = BedrockWriter::with_capacity(32);
    pw.write_var_i32(0); // MalformedPacket
    pw.write_var_i32(2); // TerminateConnection
    pw.write_var_i32(0x38); // BlockEntityData
    pw.write_string("bad pos");
    let pvw = decode_packet_violation_warning(&pw.into_bytes()).unwrap();
    assert_eq!(pvw.violation_type, 0);
    assert_eq!(pvw.severity, 2);
    assert_eq!(pvw.packet_id, 0x38);
    assert_eq!(pvw.context, "bad pos");

    // 5. Monotonic alloc_stack_network_id
    let id1 = alloc_stack_network_id();
    let id2 = alloc_stack_network_id();
    assert!(id1 >= 1 && id2 > id1);

    // 6. InventoryTransaction v2225 NormalActions (Q-drop)
    let mut txw = BedrockWriter::with_capacity(128);
    txw.write_var_i32(0); // legacy_request_id
    txw.write_bool(false); // has_legacy_slots = false
    txw.write_var_u32(0); // tx_type = Normal
    txw.write_var_u32(2); // 2 actions
    // Action 1: World drop (SourceType=2, WindowID=None, SourceFlags=Some(0), slot=0, old=air, new=stone*1)
    txw.write_var_u32(2);
    txw.write_bool(false);
    txw.write_bool(true);
    txw.write_var_u32(0);
    txw.write_var_u32(0);
    beichen_bedrock::proto::world_ui::encode_item_instance_v2225(&BedrockItemStack::air(), &mut txw);
    beichen_bedrock::proto::world_ui::encode_item_instance_v2225(
        &BedrockItemStack {
            network_id: 1,
            count: 1,
            metadata: 0,
            block_runtime_id: 0,
            extra_data: Vec::new(),
        },
        &mut txw,
    );
    // Action 2: Container slot 3 (SourceType=0, WindowID=Some(0), SourceFlags=None, slot=3, old=stone*1, new=air)
    txw.write_var_u32(0);
    txw.write_bool(true);
    txw.write_i8(0);
    txw.write_bool(false);
    txw.write_var_u32(3);
    beichen_bedrock::proto::world_ui::encode_item_instance_v2225(
        &BedrockItemStack {
            network_id: 1,
            count: 1,
            metadata: 0,
            block_runtime_id: 0,
            extra_data: Vec::new(),
        },
        &mut txw,
    );
    beichen_bedrock::proto::world_ui::encode_item_instance_v2225(&BedrockItemStack::air(), &mut txw);

    let decoded_tx = codec2225.decode_inventory_transaction(&txw.into_bytes()).unwrap();
    match decoded_tx {
        BedrockInventoryTx::NormalActions {
            legacy_request_id,
            actions,
        } => {
            assert_eq!(legacy_request_id, 0);
            assert_eq!(actions.len(), 2);
            assert_eq!(actions[0].source_type, 2);
            assert_eq!(actions[0].new_item.network_id, 1);
            assert_eq!(actions[1].source_type, 0);
            assert_eq!(actions[1].window_id, 0);
            assert_eq!(actions[1].inventory_slot, 3);
            assert_eq!(actions[1].old_item.network_id, 1);
            assert_eq!(actions[1].new_item.network_id, 0);
        }
        other => panic!("expected NormalActions, got {other:?}"),
    }

    // 7. Text empty-message guard in v2225
    let empty_text = codec2225.encode_text(BedrockTextType::Raw, "", "");
    let (_, _, msg) = codec2225.decode_text(&empty_text.body).unwrap();
    assert_eq!(msg, " ");

    // 8. Verified 2225 input_flags & BedrockPlayerActionType ordinals
    assert_eq!(input_flags::SPRINT_DOWN, 1 << 4);
    assert_eq!(input_flags::SNEAKING, 1 << 8);
    assert_eq!(input_flags::SPRINTING, 1 << 20);
    assert_eq!(input_flags::START_CRAWLING, 1 << 40);
    assert_eq!(input_flags::START_FLYING, 1 << 42);
    assert_eq!(input_flags::START_USING_ITEM, 1 << 53);
    assert_eq!(BedrockPlayerActionType::CrackBreak as i32, 18);
    assert_eq!(BedrockPlayerActionType::PredictDestroyBlock as i32, 26);
    assert_eq!(BedrockPlayerActionType::ContinueDestroyBlock as i32, 27);
    assert_eq!(BedrockPlayerActionType::StartItemUseOn as i32, 28);
    assert_eq!(BedrockPlayerActionType::StopItemUseOn as i32, 29);

    // 9. Animate V944 vs V2225 decode dispatch
    let codec944 = BedrockCodec::for_protocol(PROTOCOL_944).unwrap();
    let mut aw944 = BedrockWriter::with_capacity(16);
    aw944.write_var_i32(1); // ZigZag VarInt32(1) = 0x02
    aw944.write_var_u64(42);
    assert_eq!(codec944.decode_animate(&aw944.into_bytes()).unwrap(), (1, 42));
    let mut aw2225 = BedrockWriter::with_capacity(16);
    aw2225.write_u8(1);
    aw2225.write_var_u64(42);
    assert_eq!(codec2225.decode_animate(&aw2225.into_bytes()).unwrap(), (1, 42));

    // 10. PlayerHotBar (0x30) & PlayerEnchantOptions (0x92) smoke checks
    let hb = encode_player_hotbar(4, 0, true);
    assert_eq!(hb.id, PKT_PLAYER_HOTBAR);
    let mut hbr = BedrockReader::new(&hb.body);
    assert_eq!(hbr.read_var_u32().unwrap(), 4);
    assert_eq!(hbr.read_u8().unwrap(), 0);
    assert!(hbr.read_bool().unwrap());

    let eo = encode_player_enchant_options(&[BedrockEnchantmentOption {
        cost: 7,
        slot: 1,
        equip_enchantments: vec![BedrockEnchantmentInstance {
            enchant_type: 9,
            level: 2,
        }],
        held_enchantments: Vec::new(),
        self_enchantments: Vec::new(),
        name: "sharpness".into(),
        recipe_network_id: 1,
    }]);
    assert_eq!(eo.id, PKT_PLAYER_ENCHANT_OPTIONS);
    assert!(!eo.body.is_empty());
}
