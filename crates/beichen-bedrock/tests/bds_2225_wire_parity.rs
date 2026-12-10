//! Byte-level wire parity test: encodes protocol 2225 (BDS 1.26.66.1) packets
//! using `beichen-bedrock` and feeds every raw packet body directly into
//! `gophertunnel`'s independent Go packet decoders (`tools/bedrock-bots --verify-packets`).

use std::path::PathBuf;
use std::process::Command;

use beichen_bedrock::auth::BedrockSkin;
use beichen_bedrock::bridge::tables::{VANILLA_TRIM_MATERIALS, VANILLA_TRIM_PATTERNS};
use beichen_bedrock::proto::batch::RawBedrockPacket;
use beichen_bedrock::proto::codec::{BedrockCodec, PROTOCOL_2225};
use beichen_bedrock::proto::io::{BedrockBlockPos, Vec2f, Vec3f};
use beichen_bedrock::proto::world_ui::{
    build_lodestone_tracking_nbt, BedrockEmote, BedrockMapDecoration, BedrockMapItemData,
    BedrockMapTrackedObject, AIM_ASSIST_ACTION_CLEAR, MAP_OBJECT_TYPE_BLOCK,
    POS_TRACK_BROADCAST_UPDATE,
};
use beichen_bedrock::proto::packets::{
    actor_data_key, actor_flags, actor_flags_ext, decode_command_request, decode_container_close,
    decode_item_stack_request, decode_modal_form_response, decode_network_stack_latency,
    decode_request_chunk_radius, decode_request_network_settings,
    decode_set_local_player_as_initialized, decode_sub_chunk_request,
    encode_available_actor_identifiers, encode_change_dimension, encode_chunk_radius_updated,
    encode_container_close, encode_container_set_data, encode_correct_player_move_prediction,
    encode_disconnect, encode_item_stack_request, encode_level_event, encode_mob_effect,
    encode_modal_form_request, encode_modal_form_response, encode_move_actor_absolute,
    encode_network_chunk_publisher_update, encode_player_enchant_options, encode_player_hotbar,
    encode_remove_actor, encode_remove_objective, encode_respawn, encode_set_actor_motion,
    encode_set_difficulty, encode_set_display_objective, encode_set_entity_link,
    encode_set_player_game_type, encode_set_time, encode_set_title, encode_take_item_actor,
    encode_update_abilities, encode_update_attributes, encode_update_trade, AbilityLayer,
    ActorDataValue, AvailableCommandEntry, BedrockAttribute, BedrockEnchantmentInstance,
    BedrockEnchantmentOption, BedrockItemStack, BedrockTextType, CorrectPlayerMovePredictionPacket,
    ItemRegistryEntry, ItemStackRequestAction, ItemStackRequestEntry, ItemStackResponseContainer,
    ItemStackResponseEntry, ItemStackResponseSlot, ItemStackResponseStatus, ModalFormResponseData,
    MoveMode, PlayStatus, PlayerListAddEntry, RecipeIngredientBrief, ScoreEntry, SetActorDataPacket,
    StackRequestSlotInfo, StartGameParams, SubChunkBlockEntry, SubChunkEntry, SubChunkOffset,
};
use mc_nbt::{Compound, Tag};
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

#[derive(Serialize)]
struct WirePacketCase {
    name: &'static str,
    packet_id: u32,
    direction: &'static str,
    hex_body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    expect: Option<serde_json::Value>,
}

fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn push_case(
    cases: &mut Vec<WirePacketCase>,
    name: &'static str,
    direction: &'static str,
    pkt: RawBedrockPacket,
) {
    cases.push(WirePacketCase {
        name,
        packet_id: pkt.id,
        direction,
        hex_body: to_hex(&pkt.body),
        expect: None,
    });
}

fn push_case_expect(
    cases: &mut Vec<WirePacketCase>,
    name: &'static str,
    direction: &'static str,
    pkt: RawBedrockPacket,
    expect: serde_json::Value,
) {
    cases.push(WirePacketCase {
        name,
        packet_id: pkt.id,
        direction,
        hex_body: to_hex(&pkt.body),
        expect: Some(expect),
    });
}

fn bedrock_bots_bin() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let exe_name = if cfg!(windows) {
        "bedrock-bots.exe"
    } else {
        "bedrock-bots"
    };
    manifest_dir
        .join("../../tools/bedrock-bots")
        .join(exe_name)
}

fn resolve_bedrock_bots_bin() -> Option<PathBuf> {
    let bin = bedrock_bots_bin();
    if bin.exists() {
        return Some(bin);
    }
    let require = std::env::var("BEICHEN_REQUIRE_WIRE_PARITY")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if require {
        panic!(
            "tools/bedrock-bots binary missing at {}; build with `go build -o bedrock-bots .`",
            bin.display()
        );
    }
    eprintln!(
        "skipping gophertunnel wire parity: {} not built (set BEICHEN_REQUIRE_WIRE_PARITY=1 to require)",
        bin.display()
    );
    None
}

fn run_gophertunnel_verify(cases: &[WirePacketCase]) -> Option<serde_json::Value> {
    let bin = resolve_bedrock_bots_bin()?;

    let tmp_path = std::env::temp_dir().join(format!(
        "beichen-bds2225-wire-parity-{}-{}.json",
        std::process::id(),
        cases.len()
    ));
    let json = serde_json::to_string_pretty(cases).expect("serialize wire cases");
    std::fs::write(&tmp_path, &json).expect("write temp wire cases");

    let output = Command::new(&bin)
        .arg("--verify-packets")
        .arg(&tmp_path)
        .output()
        .expect("run bedrock-bots --verify-packets");
    let _ = std::fs::remove_file(&tmp_path);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    println!("{stdout}");
    if !stderr.is_empty() {
        eprintln!("{stderr}");
    }
    Some(serde_json::from_str(&stdout).expect("parse gophertunnel WireVerifyReport JSON"))
}

#[test]
fn beichen_bedrock_v2225_packets_decode_cleanly_in_gophertunnel() {
    let codec = BedrockCodec::for_protocol(PROTOCOL_2225).expect("v2225 codec");
    let mut cases = Vec::new();

    // 1. Handshake & login control packets
    push_case(
        &mut cases,
        "NetworkSettings",
        "s2c",
        codec.encode_network_settings(64, 0),
    );
    push_case(
        &mut cases,
        "PlayStatus",
        "s2c",
        codec.encode_play_status(PlayStatus::PlayerSpawn),
    );
    push_case(
        &mut cases,
        "ServerToClientHandshake",
        "s2c",
        codec.encode_server_to_client_handshake("eyJhbGciOiJFUzM4NCJ9.e30.sig"),
    );
    push_case(
        &mut cases,
        "ResourcePacksInfo",
        "s2c",
        codec.encode_resource_packs_info(),
    );
    push_case(
        &mut cases,
        "ResourcePackStack",
        "s2c",
        codec.encode_resource_pack_stack("1.26.66"),
    );

    // 2. StartGame + registries + recipes (odd Y=65 catches UBlockPos corruption!)
    push_case_expect(
        &mut cases,
        "StartGame",
        "s2c",
        codec.encode_start_game(&StartGameParams {
            entity_unique_id: 1,
            entity_runtime_id: 1,
            player_gamemode: 0,
            player_position: Vec3f::new(0.5, 65.62, 0.5),
            pitch: 0.0,
            yaw: 0.0,
            seed: 12345,
            dimension: 0,
            generator: 1,
            world_gamemode: 0,
            difficulty: 1,
            spawn_pos: BedrockBlockPos { x: 0, y: 65, z: -3 },
            level_id: "beichen".to_string(),
            level_name: "BeichenMC".to_string(),
            game_version: "1.26.66".to_string(),
            show_coordinates: true,
            block_network_ids_hashed: true,
        }),
        json!({"world_spawn_y": 65}),
    );
    push_case(
        &mut cases,
        "ItemRegistry",
        "s2c",
        codec.encode_item_registry(&[
            ItemRegistryEntry {
                name: "minecraft:stone".to_string(),
                runtime_id: 1,
                component_based: false,
                version: 2,
            },
            ItemRegistryEntry {
                name: "minecraft:diamond_sword".to_string(),
                runtime_id: 317,
                component_based: false,
                version: 0,
            },
        ]),
    );
    push_case(
        &mut cases,
        "CraftingData",
        "s2c",
        codec.encode_crafting_data_empty(true),
    );

    // Load real BDS blobs if vanilla-data/bedrock/mappings.bin.zlib is present locally.
    let mappings_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../vanilla-data/bedrock/mappings.bin.zlib");
    if let Ok(raw_archive) = std::fs::read(&mappings_path) {
        if let Ok(maps) = beichen_bedrock::mapping::BedrockMappings::decode_archive(&raw_archive) {
            if !maps.item_registry.is_empty() {
                push_case(
                    &mut cases,
                    "ItemRegistry_LiveBdsArchive",
                    "s2c",
                    codec.encode_item_registry(&maps.item_registry),
                );
            }
            if !maps.biome_definitions_blob.is_empty() {
                push_case(
                    &mut cases,
                    "BiomeDefinitionList",
                    "s2c",
                    codec.encode_biome_definition_list(&maps.biome_definitions_blob),
                );
            }
            if !maps.creative_content_blob.is_empty() {
                push_case(
                    &mut cases,
                    "CreativeContent",
                    "s2c",
                    codec.encode_creative_content(&maps.creative_content_blob),
                );
            }
            if !maps.available_actor_identifiers_blob.is_empty() {
                push_case(
                    &mut cases,
                    "AvailableActorIdentifiers",
                    "s2c",
                    encode_available_actor_identifiers(&maps.available_actor_identifiers_blob),
                );
            }
        }
    }

    // 3. Chunks & blocks (routed through codec with odd/negative Y and multi-entry SubChunk)
    push_case(
        &mut cases,
        "LevelChunk",
        "s2c",
        codec.encode_level_chunk(0, 0, 0, 1, &[9, 1, 0, 0x01, 0x00, 0x00]),
    );
    push_case_expect(
        &mut cases,
        "SubChunk_MultiEntry",
        "s2c",
        codec.encode_sub_chunk(
            0,
            BedrockBlockPos { x: 1, y: -4, z: 2 },
            &[
                SubChunkEntry {
                    offset: SubChunkOffset {
                        dx: 0,
                        dy: 0,
                        dz: 0,
                    },
                    result: 1, // Success with non-air payload
                    payload: vec![9, 1, 0, 0x01, 0x00, 0x00],
                    height_map_type: 0,
                },
                SubChunkEntry {
                    offset: SubChunkOffset {
                        dx: 0,
                        dy: 1,
                        dz: 0,
                    },
                    result: 6, // SuccessAllAir
                    payload: Vec::new(),
                    height_map_type: 0,
                },
            ],
        ),
        json!({"dimension": 0, "entries": 2}),
    );
    push_case(
        &mut cases,
        "UpdateBlock",
        "s2c",
        codec.encode_update_block(BedrockBlockPos { x: 1, y: 65, z: -2 }, 42, 3, 0),
    );
    push_case_expect(
        &mut cases,
        "UpdateSubChunkBlocks",
        "s2c",
        codec.encode_update_sub_chunk_blocks(
            BedrockBlockPos { x: 0, y: 65, z: -2 },
            &[SubChunkBlockEntry {
                pos: BedrockBlockPos { x: 1, y: 65, z: -1 },
                runtime_id: 42,
                flags: 3,
                synced_update_entity_unique_id: 0,
                synced_update_type: 0,
            }],
            &[],
        ),
        json!({"y": 65, "first_block_y": 65, "blocks_count": 1}),
    );
    let mut be_nbt = Compound::new();
    be_nbt.insert("id".to_string(), Tag::String("Chest".to_string()));
    be_nbt.insert("x".to_string(), Tag::Int(2));
    be_nbt.insert("y".to_string(), Tag::Int(-12));
    be_nbt.insert("z".to_string(), Tag::Int(5));
    push_case_expect(
        &mut cases,
        "BlockEntityData",
        "s2c",
        codec.encode_block_entity_data(BedrockBlockPos { x: 2, y: -12, z: 5 }, &be_nbt),
        json!({"x": 2, "y": -12, "z": 5, "nbt_id": "Chest"}),
    );

    // 4. Entity data (non-empty metadata), movement correction, inventory, UI, forms, HUD
    let mut actor_data = SetActorDataPacket::with_flags(
        11,
        actor_flags::SNEAKING | actor_flags::SPRINTING,
        actor_flags_ext::BLOCKING,
        1,
    );
    actor_data
        .metadata
        .push((actor_data_key::AIR_SUPPLY, ActorDataValue::Short(300)));
    actor_data
        .metadata
        .push((actor_data_key::NAMETAG, ActorDataValue::String("Hero".into())));
    push_case(
        &mut cases,
        "SetActorData",
        "s2c",
        codec.encode_set_actor_data(&actor_data),
    );
    push_case(
        &mut cases,
        "CorrectPlayerMovePrediction",
        "s2c",
        encode_correct_player_move_prediction(&CorrectPlayerMovePredictionPacket {
            prediction_type: 0,
            position: Vec3f::new(0.5, 65.62, 0.5),
            delta: Vec3f::ZERO,
            rotation: Vec2f { x: 0.0, y: 0.0 },
            vehicle_angular_velocity: None,
            on_ground: true,
            tick: 5,
        }),
    );
    push_case(
        &mut cases,
        "ItemStackResponse",
        "s2c",
        codec.encode_item_stack_response(&[ItemStackResponseEntry {
            status: ItemStackResponseStatus::Ok,
            request_id: 1,
            containers: Vec::new(),
        }]),
    );
    push_case(
        &mut cases,
        "ModalFormRequest",
        "s2c",
        encode_modal_form_request(
            1,
            r#"{"type":"form","title":"Menu","content":"Pick","buttons":[{"text":"Play"}]}"#,
        ),
    );
    push_case(
        &mut cases,
        "ModalFormResponse",
        "c2s",
        encode_modal_form_response(&ModalFormResponseData {
            form_id: 1,
            response_json: Some("0".to_string()),
            cancel_reason: None,
        }),
    );
    push_case(
        &mut cases,
        "SetDisplayObjective",
        "s2c",
        encode_set_display_objective("sidebar", "kills", "Kills"),
    );

    let Some(parsed) = run_gophertunnel_verify(&cases) else {
        return;
    };
    let failed = parsed["failed"].as_u64().unwrap_or(1);
    let total = parsed["total"].as_u64().unwrap_or(0);
    assert!(total >= 19, "expected >=19 packet cases, got {total}");
    assert_eq!(
        failed, 0,
        "gophertunnel protocol 2225 wire parity failures detected:\n{parsed}"
    );
}

#[test]
fn beichen_bedrock_v2225_entity_hud_text_and_extended_packets_parity() {
    let codec = BedrockCodec::for_protocol(PROTOCOL_2225).expect("v2225 codec");
    let mut cases = Vec::new();

    let skin = BedrockSkin {
        skin_id: "beichen-qa-skin".to_string(),
        skin_image_width: 64,
        skin_image_height: 64,
        skin_data: vec![0xFF; 64 * 64 * 4],
        skin_resource_patch: r#"{"geometry":{"default":"geometry.humanoid.custom"}}"#.to_string(),
        ..BedrockSkin::default()
    };
    push_case(
        &mut cases,
        "PlayerList",
        "s2c",
        codec.encode_player_list_add(&[PlayerListAddEntry {
            uuid: Uuid::new_v4(),
            entity_unique_id: 10,
            username: "JavaHero".to_string(),
            xuid: String::new(),
            platform_chat_id: String::new(),
            build_platform: 7,
            skin,
            is_teacher: false,
            is_host: false,
            is_sub_client: false,
            color: 0xFFFF_FFFF,
        }]),
    );
    push_case(
        &mut cases,
        "AddPlayer",
        "s2c",
        codec.encode_add_player(
            Uuid::new_v4(),
            "JavaHero",
            10,
            Vec3f::new(0.5, 64.0, 0.5),
            Vec3f::ZERO,
            0.0,
            0.0,
            0.0,
            &BedrockItemStack::air(),
        ),
    );
    push_case(
        &mut cases,
        "AddActor",
        "s2c",
        codec.encode_add_actor(
            11,
            11,
            "minecraft:zombie",
            Vec3f::new(4.5, 64.0, 4.5),
            Vec3f::ZERO,
            0.0,
            0.0,
            0.0,
        ),
    );
    push_case(
        &mut cases,
        "SetScore",
        "s2c",
        codec.encode_set_score(
            false,
            &[ScoreEntry {
                scoreboard_id: 1,
                objective_name: "kills".to_string(),
                score: 5,
                custom_name: "JavaHero".to_string(),
            }],
        ),
    );
    push_case_expect(
        &mut cases,
        "BossEvent",
        "s2c",
        codec.encode_boss_event_show(99, "Dragon", 0.75, 5),
        json!({"boss_entity_unique_id": 99, "event_type": 0}),
    );
    push_case_expect(
        &mut cases,
        "BossEventRemove",
        "s2c",
        codec.encode_boss_event_remove(99),
        json!({"boss_entity_unique_id": 99, "event_type": 2}),
    );
    push_case_expect(
        &mut cases,
        "Text",
        "s2c",
        codec.encode_text(BedrockTextType::Raw, "", "hello bedrock"),
        json!({"message": "hello bedrock"}),
    );
    push_case_expect(
        &mut cases,
        "TextEmpty",
        "s2c",
        codec.encode_text(BedrockTextType::Raw, "", ""),
        json!({"message": " "}),
    );

    // All extended protocol-2225 packets
    push_case(
        &mut cases,
        "MovePlayer",
        "s2c",
        codec.encode_move_player(
            10,
            Vec3f::new(1.0, 65.62, 2.0),
            0.0,
            90.0,
            90.0,
            MoveMode::Normal,
            true,
            5,
        ),
    );
    push_case_expect(
        &mut cases,
        "MoveActorDelta_Yaw270",
        "s2c",
        codec.encode_move_actor_delta(
            11,
            0x3F,
            Vec3f::new(1.0, 65.0, 2.0),
            15.0,
            270.0,
            270.0,
            true,
            6,
        ),
        json!({"yaw": 270.0, "head_yaw": 270.0}),
    );
    push_case(&mut cases, "Animate", "s2c", codec.encode_animate(1, 10));
    push_case(
        &mut cases,
        "ActorEvent",
        "s2c",
        codec.encode_actor_event(10, 2, 0),
    );
    push_case_expect(
        &mut cases,
        "PlaySound",
        "s2c",
        codec.encode_play_sound("random.pop", Vec3f::new(1.0, 65.0, -2.0), 1.0, 1.0),
        json!({"y": 65.0, "loop_count": 0}),
    );
    push_case(
        &mut cases,
        "LevelSoundEvent",
        "s2c",
        codec.encode_level_sound_event(
            42,
            "hit",
            Vec3f::new(1.0, 65.0, 2.0),
            -1,
            "minecraft:player",
            false,
            false,
            -1,
        ),
    );
    push_case(
        &mut cases,
        "Transfer",
        "s2c",
        codec.encode_transfer("127.0.0.1", 19132),
    );
    push_case(
        &mut cases,
        "AvailableCommands",
        "s2c",
        codec.encode_available_commands(&[AvailableCommandEntry {
            name: "Uhc".to_string(),
            description: "UHC control".to_string(),
            flags: 0,
            permission_level: 0,
        }]),
    );
    let stone_item = BedrockItemStack {
        network_id: 1,
        count: 16,
        metadata: 0,
        block_runtime_id: 0,
        extra_data: Vec::new(),
    };
    let shield_id = beichen_bedrock::mapping::BedrockMappings::global()
        .item_registry
        .iter()
        .find(|e| e.name == "minecraft:shield")
        .map(|e| i32::from(e.runtime_id))
        .unwrap_or(355);
    let shield_item = BedrockItemStack {
        network_id: shield_id,
        count: 1,
        metadata: 0,
        block_runtime_id: 0,
        extra_data: Vec::new(),
    };
    push_case(
        &mut cases,
        "InventoryContent",
        "s2c",
        codec.encode_inventory_content(0, &[BedrockItemStack::air(), stone_item.clone(), shield_item.clone()]),
    );
    push_case(
        &mut cases,
        "InventorySlot",
        "s2c",
        codec.encode_inventory_slot(0, 1, &stone_item),
    );
    push_case(
        &mut cases,
        "AddItemActor",
        "s2c",
        codec.encode_add_item_actor(
            20,
            20,
            &stone_item,
            Vec3f::new(0.0, 65.0, 0.0),
            Vec3f::ZERO,
            false,
        ),
    );
    push_case_expect(
        &mut cases,
        "MobEquipment",
        "s2c",
        codec.encode_mob_equipment(10, &stone_item, 0, 0),
        json!({"window_id": 0, "item_network_id": 1}),
    );
    push_case_expect(
        &mut cases,
        "MobEquipment_Offhand",
        "s2c",
        codec.encode_mob_equipment_window(10, &shield_item, 0, 0, 119),
        json!({"window_id": 119, "item_network_id": shield_id}),
    );
    push_case(
        &mut cases,
        "MobArmorEquipment",
        "s2c",
        codec.encode_mob_armor_equipment(
            10,
            &BedrockItemStack::air(),
            &BedrockItemStack::air(),
            &BedrockItemStack::air(),
            &BedrockItemStack::air(),
            &BedrockItemStack::air(),
        ),
    );
    push_case(
        &mut cases,
        "PlayerHotBar",
        "s2c",
        encode_player_hotbar(3, 0, true),
    );
    push_case(
        &mut cases,
        "PlayerEnchantOptions",
        "s2c",
        encode_player_enchant_options(&[BedrockEnchantmentOption {
            cost: 5,
            slot: 1,
            equip_enchantments: vec![BedrockEnchantmentInstance {
                enchant_type: 9,
                level: 1,
            }],
            held_enchantments: Vec::new(),
            self_enchantments: Vec::new(),
            name: "sharpness".to_string(),
            recipe_network_id: 1,
        }]),
    );

    let Some(parsed) = run_gophertunnel_verify(&cases) else {
        return;
    };
    let failed = parsed["failed"].as_u64().unwrap_or(1);
    assert_eq!(
        failed, 0,
        "gophertunnel protocol 2225 entity/hud/text/extended parity failures:\n{parsed}"
    );
}

#[test]
fn beichen_bedrock_v2225_extended_gameplay_packets_parity() {
    let codec = BedrockCodec::for_protocol(PROTOCOL_2225).expect("v2225 codec");
    let mut cases = Vec::new();
    let pos = Vec3f::new(1.5, 65.0, -2.5);
    let bpos = BedrockBlockPos { x: 1, y: 65, z: -2 };

    // Extended gameplay packets verified byte-for-byte with 0 trailing bytes in gophertunnel@v1.63.1.
    push_case(&mut cases, "TakeItemActor", "s2c", encode_take_item_actor(20, 1));
    push_case(&mut cases, "RemoveActor", "s2c", encode_remove_actor(20));
    push_case_expect(
        &mut cases,
        "MoveActorAbsolute_Yaw270",
        "s2c",
        encode_move_actor_absolute(11, pos, 15.0, 270.0, 270.0, true, false),
        json!({"yaw": 270.0, "head_yaw": 270.0}),
    );
    push_case(&mut cases, "SetActorMotion", "s2c", encode_set_actor_motion(1, Vec3f::new(0.1, 0.4, 0.0), 10));
    push_case(&mut cases, "MobEffect", "s2c", encode_mob_effect(1, 1, 1, 0, true, 200, 10, false));
    push_case(&mut cases, "SetEntityLink", "s2c", encode_set_entity_link(11, 1, 1, true, false, 0.0));
    push_case(
        &mut cases,
        "UpdateAttributes",
        "s2c",
        encode_update_attributes(
            1,
            &[BedrockAttribute {
                name: "minecraft:health".to_string(),
                min: 0.0,
                max: 20.0,
                value: 18.0,
                default_value: 20.0,
            }],
            10,
        ),
    );
    push_case(&mut cases, "UpdateAbilities", "s2c", encode_update_abilities(1, 1, 0, &[AbilityLayer::default()]));
    push_case_expect(
        &mut cases,
        "ContainerOpen",
        "s2c",
        codec.encode_container_open(1, 0, bpos, -1),
        json!({"y": 65}),
    );
    push_case(&mut cases, "ContainerOpenInventory", "s2c", codec.encode_container_open(0, 0xFF, bpos, 1));
    push_case(&mut cases, "ContainerClose", "s2c", encode_container_close(1, 0, true));
    push_case(&mut cases, "ContainerSetData", "s2c", encode_container_set_data(1, 0, 100));
    push_case(&mut cases, "ItemStackRequest", "c2s", encode_item_stack_request(&[ItemStackRequestEntry {
        request_id: 1,
        actions: Vec::new(),
        filter_strings: Vec::new(),
        filter_cause: 0,
    }]));
    let planks_id = beichen_bedrock::mapping::BedrockMappings::global()
        .item_registry
        .iter()
        .find(|e| e.name == "minecraft:oak_planks")
        .map(|e| i32::from(e.runtime_id))
        .unwrap_or(5);
    push_case(
        &mut cases,
        "ItemStackRequest_Crafting2225",
        "c2s",
        encode_item_stack_request(&[ItemStackRequestEntry {
            request_id: 2,
            actions: vec![
                ItemStackRequestAction::CraftRecipe {
                    recipe_network_id: 1,
                    times_crafted: 1,
                },
                ItemStackRequestAction::CraftRecipeAuto {
                    recipe_network_id: 1,
                    times_crafted: 1,
                    ingredients: vec![RecipeIngredientBrief {
                        descriptor_type: 1,
                        item_name: "minecraft:oak_log".into(),
                        item_id: 0,
                        aux_value: 0,
                        count: 1,
                    }],
                },
                ItemStackRequestAction::CraftGrindstone {
                    recipe_network_id: 2,
                    times_crafted: 1,
                    cost: 0,
                },
                ItemStackRequestAction::CraftReserved {
                    reserved_id: "test".into(),
                    times_crafted: 1,
                },
                ItemStackRequestAction::CraftNonImplemented,
                ItemStackRequestAction::CraftResultsDeprecated {
                    result_items: vec![BedrockItemStack {
                        network_id: planks_id,
                        count: 4,
                        metadata: 0,
                        block_runtime_id: 0,
                        extra_data: Vec::new(),
                    }],
                    times_crafted: 1,
                },
                ItemStackRequestAction::Consume {
                    count: 1,
                    source: StackRequestSlotInfo {
                        container_id: 13,
                        dynamic_id: None,
                        slot: 28,
                        stack_network_id: 1,
                    },
                },
            ],
            filter_strings: Vec::new(),
            filter_cause: 0,
        }]),
    );
    push_case(
        &mut cases,
        "ItemStackResponse_Ok",
        "s2c",
        codec.encode_item_stack_response(&[ItemStackResponseEntry {
            status: ItemStackResponseStatus::Ok,
            request_id: 7,
            containers: vec![
                ItemStackResponseContainer {
                    container_id: 28, // Hotbar
                    dynamic_id: None,
                    slots: vec![ItemStackResponseSlot {
                        slot: 0,
                        hotbar_slot: 0,
                        count: 0,
                        stack_network_id: 0,
                        custom_name: String::new(),
                        filtered_custom_name: String::new(),
                        durability_correction: 0,
                    }],
                },
                ItemStackResponseContainer {
                    container_id: 59, // Cursor
                    dynamic_id: None,
                    slots: vec![ItemStackResponseSlot {
                        slot: 0,
                        hotbar_slot: 0,
                        count: 4,
                        stack_network_id: 101,
                        custom_name: String::new(),
                        filtered_custom_name: String::new(),
                        durability_correction: 0,
                    }],
                },
            ],
        }]),
    );
    push_case(
        &mut cases,
        "ItemStackResponse_Error",
        "s2c",
        codec.encode_item_stack_response(&[ItemStackResponseEntry {
            status: ItemStackResponseStatus::Error,
            request_id: 8,
            containers: Vec::new(),
        }]),
    );
    push_case(&mut cases, "ChunkRadiusUpdated", "s2c", encode_chunk_radius_updated(8));
    push_case(&mut cases, "NetworkChunkPublisherUpdate", "s2c", encode_network_chunk_publisher_update(bpos, 128));
    push_case(&mut cases, "ChangeDimension", "s2c", encode_change_dimension(1, pos, false));
    push_case(&mut cases, "SetPlayerGameType", "s2c", encode_set_player_game_type(0));
    push_case(&mut cases, "SetTime", "s2c", encode_set_time(6000));
    push_case(&mut cases, "SetDifficulty", "s2c", encode_set_difficulty(2));
    push_case(&mut cases, "SetTitle", "s2c", encode_set_title(2, "Hello", 10, 40, 10));
    push_case(&mut cases, "RemoveObjective", "s2c", encode_remove_objective("kills"));
    push_case(&mut cases, "LevelEvent", "s2c", encode_level_event(3001, pos, 0));
    push_case(&mut cases, "Disconnect", "s2c", encode_disconnect("bye"));
    push_case(&mut cases, "Respawn", "s2c", encode_respawn(pos, 1, 1));
    push_case(&mut cases, "UpdateTrade", "s2c", encode_update_trade(1, 15, 0, 1, 11, 1, "Villager", true, false, &Compound::new()));
    // Phase 1B/1C & Phase 2 protocol 2225 wire parity packets
    push_case(
        &mut cases,
        "TrimData",
        "s2c",
        codec.encode_trim_data(VANILLA_TRIM_PATTERNS, VANILLA_TRIM_MATERIALS),
    );
    push_case(
        &mut cases,
        "ClientStartItemCooldown",
        "s2c",
        codec.encode_client_start_item_cooldown("shield", 100),
    );
    push_case(
        &mut cases,
        "ClientCameraAimAssist",
        "s2c",
        codec.encode_client_camera_aim_assist("", AIM_ASSIST_ACTION_CLEAR, false),
    );
    push_case(
        &mut cases,
        "ClientBoundCloseForm",
        "s2c",
        beichen_bedrock::forms::encode_close_form(),
    );
    let map_ids = [42i64];
    let tracked = [BedrockMapTrackedObject {
        object_type: MAP_OBJECT_TYPE_BLOCK,
        entity_unique_id: None,
        block_pos: Some(bpos),
    }];
    let decos = [BedrockMapDecoration {
        deco_type: 0,
        rotation: 4,
        x: 64,
        y: 64,
        label: "Spawn".to_string(),
        rgba: [255, 255, 255, 255],
    }];
    let pixels = [[10, 20, 30, 255], [40, 50, 60, 255], [70, 80, 90, 255], [100, 110, 120, 255]];
    push_case(
        &mut cases,
        "ClientBoundMapItemData",
        "s2c",
        codec.encode_map_item_data(&BedrockMapItemData {
            map_id: 42,
            dimension: 0,
            locked: false,
            origin: bpos,
            maps_included_in: Some(&map_ids),
            scale: Some(1),
            tracked_objects: Some(&tracked),
            decorations: Some(&decos),
            width: Some(2),
            height: Some(2),
            x_offset: Some(0),
            y_offset: Some(0),
            pixels_rgba: Some(&pixels),
        }),
    );
    let lodestone_nbt = build_lodestone_tracking_nbt(7, 0, Some([10, 65, -3]));
    push_case(
        &mut cases,
        "PositionTrackingDBServerBroadcast",
        "s2c",
        codec.encode_position_tracking_db_broadcast(POS_TRACK_BROADCAST_UPDATE, 7, &lodestone_nbt),
    );
    push_case(
        &mut cases,
        "Emote",
        "s2c",
        codec.encode_emote(&BedrockEmote {
            entity_runtime_id: 1,
            emote_id: "4c8ae710-df2e-47cd-814d-cc7bf21a3d67".to_string(),
            emote_length: 80,
            xuid: "2535400000000001".to_string(),
            platform_id: String::new(),
            flags: 0,
        }),
    );
    push_case(
        &mut cases,
        "UpdatePlayerGameType",
        "s2c",
        beichen_bedrock::proto::packets::encode_update_player_game_type(1, 1, 42),
    );
    push_case(
        &mut cases,
        "PlayerSkin",
        "s2c",
        codec.encode_player_skin(Uuid::from_u128(42), &BedrockSkin::default_steve()),
    );

    let Some(parsed) = run_gophertunnel_verify(&cases) else {
        return;
    };
    let failed = parsed["failed"].as_u64().unwrap_or(1);
    assert_eq!(
        failed, 0,
        "gophertunnel protocol 2225 extended gameplay parity failures:\n{parsed}"
    );
}

fn from_hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

#[test]
fn beichen_bedrock_v2225_c2s_gophertunnel_decode_parity() {
    let Some(bin) = resolve_bedrock_bots_bin() else {
        return;
    };
    let output = Command::new(&bin)
        .arg("--emit-c2s-vectors")
        .output()
        .expect("run bedrock-bots --emit-c2s-vectors");
    assert!(
        output.status.success(),
        "--emit-c2s-vectors failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let vecs: Vec<serde_json::Value> =
        serde_json::from_str(&stdout).expect("parse C2S vectors JSON");
    assert!(vecs.len() >= 19, "expected >=19 C2S vectors, got {}", vecs.len());

    let codec = BedrockCodec::for_protocol(PROTOCOL_2225).expect("v2225 codec");
    let mut passed = 0usize;
    let mut failures = Vec::new();

    for v in &vecs {
        let name = v["name"].as_str().unwrap_or("?");
        let raw = from_hex(v["hex_body"].as_str().unwrap_or(""));
        let res: Result<(), String> = match name {
            "RequestNetworkSettings" => decode_request_network_settings(&raw)
                .map(|p| assert_eq!(p, PROTOCOL_2225))
                .map_err(|e| format!("{e}")),
            "ResourcePackClientResponse" => codec
                .decode_resource_pack_client_response(&raw)
                .map(|st| {
                    assert_eq!(
                        st,
                        beichen_bedrock::proto::packets::ResourcePackResponseStatus::Completed
                    )
                })
                .map_err(|e| format!("{e}")),
            "PlayerAuthInput_MoveSprint" => codec
                .decode_player_auth_input(&raw)
                .map(|a| {
                    assert_eq!(a.tick, 42, "PlayerAuthInput_MoveSprint tick mismatch");
                    assert!(
                        (a.delta.z - 0.28).abs() < 1e-4,
                        "PlayerAuthInput_MoveSprint delta mismatch: {:?}",
                        a.delta
                    );
                    assert_ne!(
                        a.input_flags & (1u64 << 20),
                        0,
                        "expected Sprinting bit (20) set in InputFlagList"
                    );
                })
                .map_err(|e| format!("{e}")),
            "PlayerAuthInput_BlockActions" => codec
                .decode_player_auth_input(&raw)
                .map(|a| {
                    assert_eq!(a.tick, 43, "PlayerAuthInput_BlockActions tick mismatch");
                    assert_eq!(a.block_actions.len(), 1);
                    assert_eq!(a.block_actions[0].action_type, 0);
                    assert_eq!(a.block_actions[0].pos, Some(BedrockBlockPos::new(10, 63, -3)));
                    assert_eq!(a.block_actions[0].face, 1);
                })
                .map_err(|e| format!("{e}")),
            "Text_Chat" => codec
                .decode_text(&raw)
                .map(|(_, src, msg)| {
                    assert_eq!(src, "BeichenBot");
                    assert_eq!(msg, "hello from bedrock 2225");
                })
                .map_err(|e| format!("{e}")),
            "CommandRequest" => decode_command_request(&raw)
                .map(|cmd| assert_eq!(cmd, "/list"))
                .map_err(|e| format!("{e}")),
            "PlayerAction_StartBreak" => codec
                .decode_player_action(&raw)
                .map(|(rid, act, pos, face)| {
                    assert_eq!(rid, 1);
                    assert_eq!(act, 0);
                    assert_eq!(pos, BedrockBlockPos::new(10, 63, -3));
                    assert_eq!(face, 1);
                })
                .map_err(|e| format!("{e}")),
            "PlayerAction_DimensionChangeDone" => codec
                .decode_player_action(&raw)
                .map(|_| ())
                .map_err(|e| format!("{e}")),
            "InventoryTransaction_Attack" => codec
                .decode_inventory_transaction(&raw)
                .map(|tx| match tx {
                    beichen_bedrock::proto::packets::BedrockInventoryTx::ItemUseOnEntity {
                        entity_runtime_id,
                        action_type,
                        hotbar_slot,
                    } => {
                        assert_eq!(entity_runtime_id, 11);
                        assert_eq!(action_type, 1);
                        assert_eq!(hotbar_slot, 0);
                    }
                    other => panic!("expected ItemUseOnEntity, got {other:?}"),
                })
                .map_err(|e| format!("{e}")),
            "InventoryTransaction_UseItemOn" => codec
                .decode_inventory_transaction(&raw)
                .map(|tx| match tx {
                    beichen_bedrock::proto::packets::BedrockInventoryTx::ItemUse {
                        action_type,
                        block_pos,
                        face,
                        hotbar_slot,
                        ..
                    } => {
                        assert_eq!(action_type, 0);
                        assert_eq!(block_pos, BedrockBlockPos::new(10, 63, -3));
                        assert_eq!(face, 1);
                        assert_eq!(hotbar_slot, 0);
                    }
                    other => panic!("expected ItemUse, got {other:?}"),
                })
                .map_err(|e| format!("{e}")),
            "ItemStackRequest" => decode_item_stack_request(&raw)
                .map(|reqs| assert_eq!(reqs.len(), 4))
                .map_err(|e| format!("{e}")),
            "MobEquipment" => codec
                .decode_mob_equipment_hotbar(&raw)
                .map(|slot| assert_eq!(slot, 0))
                .map_err(|e| format!("{e}")),
            "ContainerClose" => decode_container_close(&raw)
                .map(|w| assert_eq!(w, 1))
                .map_err(|e| format!("{e}")),
            "RequestChunkRadius" => decode_request_chunk_radius(&raw)
                .map(|r| assert_eq!(r, 8))
                .map_err(|e| format!("{e}")),
            "SubChunkRequest" => decode_sub_chunk_request(&raw)
                .map(|req| assert_eq!(req.offsets.len(), 2))
                .map_err(|e| format!("{e}")),
            "ModalFormResponse_Submit" => decode_modal_form_response(&raw)
                .map(|m| {
                    assert_eq!(m.form_id, 1);
                    assert_eq!(m.response_json.as_deref(), Some("0"));
                })
                .map_err(|e| format!("{e}")),
            "ModalFormResponse_Cancel" => decode_modal_form_response(&raw)
                .map(|m| {
                    assert_eq!(m.form_id, 2);
                    assert!(m.response_json.is_none());
                })
                .map_err(|e| format!("{e}")),
            "SetLocalPlayerAsInitialized" => decode_set_local_player_as_initialized(&raw)
                .map(|id| assert_eq!(id, 1))
                .map_err(|e| format!("{e}")),
            "NetworkStackLatency" => decode_network_stack_latency(&raw)
                .map(|(ts, _)| assert_eq!(ts, 123456789))
                .map_err(|e| format!("{e}")),
            other => Err(format!("unhandled C2S vector {other}")),
        };
        match res {
            Ok(()) => passed += 1,
            Err(e) => failures.push(format!("{name} ({}B): {e}", raw.len())),
        }
    }
    assert_eq!(passed, 19, "expected all 19 C2S vectors to pass");
    assert!(
        failures.is_empty(),
        "C2S decode failures against real gophertunnel v2225 vectors:\n{}",
        failures.join("\n")
    );
}
