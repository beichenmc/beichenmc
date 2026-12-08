//! Additional Bedrock Edition handshake, world/chunk, movement prediction, command, and form packets.

use mc_nbt::Compound;

use crate::proto::batch::RawBedrockPacket;
use crate::proto::io::{BedrockBlockPos, BedrockIoError, BedrockReader, BedrockWriter, IoResult, Vec2f, Vec3f};
use crate::proto::nbt::{read_network_nbt_compound, write_network_nbt_compound};
use crate::proto::packets::{
    PKT_AVAILABLE_ACTOR_IDENTIFIERS, PKT_AVAILABLE_COMMANDS, PKT_BIOME_DEFINITION_LIST,
    PKT_BLOCK_ENTITY_DATA, PKT_CLIENT_TO_SERVER_HANDSHAKE, PKT_CORRECT_PLAYER_MOVE_PREDICTION,
    PKT_CRAFTING_DATA, PKT_CREATIVE_CONTENT, PKT_JIGSAW_STRUCTURE_DATA, PKT_LEVEL_EVENT,
    PKT_LEVEL_SOUND_EVENT, PKT_MODAL_FORM_RESPONSE, PKT_NETWORK_STACK_LATENCY,
    PKT_SERVER_TO_CLIENT_HANDSHAKE, PKT_SET_LOCAL_PLAYER_AS_INITIALIZED, PKT_SUB_CHUNK,
    PKT_SUB_CHUNK_REQUEST, PKT_UPDATE_SUB_CHUNK_BLOCKS, PKT_VOXEL_SHAPES,
};

// ============================================================================
// Encryption Handshake (0x03 / 0x04) & Latency / Init
// ============================================================================

/// Encode `ServerToClientHandshake` (`0x03`) carrying the ES384-signed salt JWT.
pub fn encode_server_to_client_handshake(jwt: &str) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(jwt.len() + 8);
    w.write_string(jwt);
    RawBedrockPacket::new(PKT_SERVER_TO_CLIENT_HANDSHAKE, w.into_bytes())
}

/// Decode `ServerToClientHandshake` (`0x03`) -> JWT string.
pub fn decode_server_to_client_handshake(body: &[u8]) -> IoResult<String> {
    let mut r = BedrockReader::new(body);
    r.read_string(32768)
}

/// Encode `ClientToServerHandshake` (`0x04`) — empty body, enables encryption on wire.
pub fn encode_client_to_server_handshake() -> RawBedrockPacket {
    RawBedrockPacket::new(PKT_CLIENT_TO_SERVER_HANDSHAKE, Vec::new())
}

/// Encode `SetLocalPlayerAsInitialized` (`0x71`).
pub fn encode_set_local_player_as_initialized(runtime_id: u64) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(10);
    w.write_var_u64(runtime_id);
    RawBedrockPacket::new(PKT_SET_LOCAL_PLAYER_AS_INITIALIZED, w.into_bytes())
}

/// Decode `SetLocalPlayerAsInitialized` (`0x71`).
pub fn decode_set_local_player_as_initialized(body: &[u8]) -> IoResult<u64> {
    let mut r = BedrockReader::new(body);
    r.read_var_u64()
}

/// Encode `NetworkStackLatency` (`0x73`) — used for RTT measurement and chunk/ack sync.
pub fn encode_network_stack_latency(timestamp: u64, from_server: bool) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(10);
    w.write_u64_le(timestamp);
    w.write_bool(from_server);
    RawBedrockPacket::new(PKT_NETWORK_STACK_LATENCY, w.into_bytes())
}

/// Decode `NetworkStackLatency` (`0x73`) -> `(timestamp, from_server)`.
pub fn decode_network_stack_latency(body: &[u8]) -> IoResult<(u64, bool)> {
    let mut r = BedrockReader::new(body);
    let ts = r.read_u64_le()?;
    let from_server = r.read_bool().unwrap_or(false);
    Ok((ts, from_server))
}

// ============================================================================
// Raw BDS Registry Blobs & CraftingData
// ============================================================================

/// Encode `BiomeDefinitionList` (`0x7A`) from a pre-extracted BDS blob (or empty if slice is empty).
pub fn encode_biome_definition_list_raw(raw_blob: &[u8]) -> RawBedrockPacket {
    if raw_blob.is_empty() {
        crate::proto::packets::encode_biome_definition_list()
    } else {
        RawBedrockPacket::new(PKT_BIOME_DEFINITION_LIST, raw_blob.to_vec())
    }
}

/// Encode `CreativeContent` (`0x91`) from a pre-extracted BDS blob (or empty if slice is empty).
pub fn encode_creative_content_raw(raw_blob: &[u8]) -> RawBedrockPacket {
    if raw_blob.is_empty() {
        crate::proto::packets::encode_creative_content()
    } else {
        RawBedrockPacket::new(PKT_CREATIVE_CONTENT, raw_blob.to_vec())
    }
}

/// Encode `AvailableActorIdentifiers` (`0x77`) from a pre-extracted BDS NBT blob (or minimal empty compound).
pub fn encode_available_actor_identifiers(raw_blob: &[u8]) -> RawBedrockPacket {
    if !raw_blob.is_empty() {
        return RawBedrockPacket::new(PKT_AVAILABLE_ACTOR_IDENTIFIERS, raw_blob.to_vec());
    }
    let mut w = BedrockWriter::with_capacity(16);
    write_network_nbt_compound(&mut w, "", &Compound::new());
    RawBedrockPacket::new(PKT_AVAILABLE_ACTOR_IDENTIFIERS, w.into_bytes())
}

/// Encode `LevelChunk` (`0x3A`) for BDS `1.26.66.1` (`2225+`, verified against `gophertunnel@v1.63`):
/// `ChunkPos(2xVarInt32)` + `Dimension(VarInt32)` + `SubChunkCount(VarUInt32)` + `SubChunkLimit(Optional<VarInt32>)`
/// + `CacheEnabled(bool)` + `BlobHashes(VarUInt32)` + `RawPayload(ByteSlice)` + `ClientBiomeUpdate(bool)`.
pub fn encode_level_chunk_v2225(
    chunk_x: i32,
    chunk_z: i32,
    dimension: i32,
    sub_chunk_count: u32,
    sub_chunk_limit: Option<i32>,
    payload: &[u8],
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(payload.len() + 32);
    w.write_var_i32(chunk_x);
    w.write_var_i32(chunk_z);
    w.write_var_i32(dimension);
    w.write_var_u32(sub_chunk_count);
    match sub_chunk_limit {
        Some(limit) => {
            w.write_bool(true);
            w.write_var_i32(limit);
        }
        None => w.write_bool(false),
    }
    w.write_bool(false); // cache_enabled
    w.write_var_u32(0); // blob_hashes count
    w.write_bytes(payload);
    w.write_bool(false); // client_biome_update
    RawBedrockPacket::new(crate::proto::packets::PKT_LEVEL_CHUNK, w.into_bytes())
}

/// Encode `UpdateBlock` (`0x15`) for BDS `1.26.66.1` (`2225+`): all 3 `BlockPos` coords are ZigZag `VarInt32`.
pub fn encode_update_block_v2225(
    pos: BedrockBlockPos,
    block_runtime_id: u32,
    flags: u32,
    layer: u32,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(24);
    w.write_s_block_pos(pos);
    w.write_var_u32(block_runtime_id);
    w.write_var_u32(flags);
    w.write_var_u32(layer);
    RawBedrockPacket::new(crate::proto::packets::PKT_UPDATE_BLOCK, w.into_bytes())
}

/// Encode `CraftingData` (`0x34`) — minimal empty or clear-recipes sync packet (protocol 944).
pub fn encode_crafting_data_empty(clear_recipes: bool) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(16);
    w.write_var_u32(0); // recipes count
    w.write_var_u32(0); // potion type recipes count
    w.write_var_u32(0); // potion container change recipes count
    w.write_var_u32(0); // material reducers count
    w.write_bool(clear_recipes);
    RawBedrockPacket::new(PKT_CRAFTING_DATA, w.into_bytes())
}

/// Encode `CraftingData` (`0x34`) for BDS `1.26.66.1` (`2225+`):
/// 8 typed recipe `VarUInt32` slices + potion/material slices + `clear_recipes`.
pub fn encode_crafting_data_empty_v2225(clear_recipes: bool) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(16);
    for _ in 0..8 {
        w.write_var_u32(0);
    }
    w.write_var_u32(0); // potion type recipes
    w.write_var_u32(0); // potion container change recipes
    w.write_var_u32(0); // material reducers
    w.write_bool(clear_recipes);
    RawBedrockPacket::new(PKT_CRAFTING_DATA, w.into_bytes())
}

/// Encode `ResourcePacksInfo` (`0x06`) for BDS `1.26.66.1` (`2225+`):
/// `TexturePacks` count is `VarUInt32` (not `u16_le`).
pub fn encode_resource_packs_info_v2225() -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(32);
    w.write_bool(false); // must_accept
    w.write_bool(false); // has_addons
    w.write_bool(false); // has_scripts
    w.write_bool(false); // force_disable_vibrant_visuals
    w.write_uuid(uuid::Uuid::nil()); // world_template_uuid
    w.write_string(""); // world_template_version
    w.write_var_u32(0); // texture_packs count (VarUInt32 in 2225+)
    RawBedrockPacket::new(crate::proto::packets::PKT_RESOURCE_PACKS_INFO, w.into_bytes())
}

/// Encode `JigsawStructureData` (`0x139` / `313`) required before `StartGame` on Bedrock `1.26.60+`.
/// Emits a Network LE-NBT root compound with four empty `TAG_COMPOUND` lists matching BDS/gophertunnel:
/// `processors`, `template_pools`, `jigsaws`, and `structure_sets`.
pub fn encode_jigsaw_structure_data_empty() -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(96);
    w.write_u8(10); // TAG_COMPOUND root
    w.write_string(""); // empty root name
    for key in ["processors", "template_pools", "jigsaws", "structure_sets"] {
        w.write_u8(9); // TAG_LIST
        w.write_string(key);
        w.write_u8(10); // element type = TAG_COMPOUND
        w.write_var_i32(0); // length = 0
    }
    w.write_u8(0); // TAG_END
    RawBedrockPacket::new(PKT_JIGSAW_STRUCTURE_DATA, w.into_bytes())
}

/// Encode empty `VoxelShapes` (`0x151` / `337`) required before `StartGame` on Bedrock `1.26.60+`.
pub fn encode_voxel_shapes_empty() -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(8);
    w.write_var_u32(0); // shapes count
    w.write_var_u32(0); // name_map count
    w.write_u16_le(0); // custom_shape_count
    RawBedrockPacket::new(PKT_VOXEL_SHAPES, w.into_bytes())
}

/// Encode `StartGame` (`0x0B`) for BDS `1.26.66.1` (`2225+`) with exact verified wire deltas.
pub fn encode_start_game_v2225(p: &crate::proto::packets::StartGameParams) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(512);
    w.write_var_i64(p.entity_unique_id);
    w.write_var_u64(p.entity_runtime_id);
    w.write_var_i32(p.player_gamemode);
    w.write_vec3f(p.player_position);
    w.write_f32_le(p.pitch);
    w.write_f32_le(p.yaw);

    // LevelSettings (BDS 2225)
    w.write_u64_le(p.seed);
    w.write_i16_le(0); // spawn_biome_type
    w.write_string("plains"); // user_defined_biome_name
    w.write_var_i32(p.dimension);
    w.write_var_i32(p.generator);
    w.write_var_i32(p.world_gamemode);
    w.write_bool(false); // hardcore
    w.write_var_i32(p.difficulty);
    w.write_s_block_pos(p.spawn_pos);
    w.write_bool(false); // achievements_disabled
    w.write_var_i32(0); // editor_world_type
    w.write_bool(false); // created_in_editor
    w.write_bool(false); // exported_from_editor
    w.write_i8(0); // editor_level_migration_version (NEW in 2225)
    w.write_var_i32(0); // day_cycle_stop_time
    w.write_var_u32(0); // edu_edition_offer (VarUInt32 in 2225)
    w.write_bool(false); // edu_features_enabled
    w.write_string(""); // edu_product_uuid
    w.write_f32_le(0.0); // rain_level
    w.write_f32_le(0.0); // lightning_level
    w.write_bool(false); // confirmed_platform_locked
    w.write_bool(true); // multiplayer_game
    w.write_bool(true); // broadcast_to_lan
    w.write_var_i32(4); // xbl_broadcast_mode
    w.write_var_i32(4); // platform_broadcast_mode
    w.write_bool(true); // commands_enabled
    w.write_bool(false); // texture_packs_required

    // GameRules (showcoordinates)
    w.write_var_u32(1);
    w.write_string("showcoordinates");
    w.write_bool(true); // editable
    w.write_var_u32(1); // type = bool
    w.write_bool(p.show_coordinates);

    w.write_u32_le(0); // experiments count
    w.write_bool(false); // experiments_previously_toggled
    w.write_bool(false); // bonus_chest
    w.write_bool(false); // start_with_map
    w.write_u8(1); // default_player_permission = Member (u8 in 2225)
    w.write_i32_le(4); // server_chunk_tick_range
    w.write_bool(false); // locked_behavior_pack
    w.write_bool(false); // locked_resource_pack
    w.write_bool(false); // from_locked_world_template
    w.write_bool(false); // msa_gamertags_only
    w.write_bool(false); // from_world_template
    w.write_bool(false); // world_template_option_locked
    w.write_bool(false); // only_spawn_v1_villagers
    w.write_bool(false); // persona_disabled
    w.write_bool(false); // custom_skins_disabled
    w.write_bool(false); // emote_chat_muted
    w.write_string("*"); // base_game_version (matches BDS 1.26.66.1)
    w.write_i32_le(16); // limited_world_width
    w.write_i32_le(16); // limited_world_depth
    w.write_bool(false); // new_nether
    w.write_string(""); // edu_shared_uri button
    w.write_string(""); // edu_shared_uri link
    w.write_bool(false); // force_experimental_gameplay Optional<bool> = None (2225)
    w.write_u8(0); // chat_restriction_level
    w.write_bool(false); // disable_player_interactions
    w.write_var_i32(0); // server_editor_connection_policy (NEW in 2225)
    w.write_bool(false); // allow_anonymous_block_drops_in_editor_worlds (NEW in 2225)

    // Continue StartGame
    w.write_string(&p.level_id);
    w.write_string(&p.level_name);
    w.write_string(""); // template_content_identity
    w.write_bool(false); // is_trial
    // PlayerMovementSettings
    w.write_var_i32(0); // rewind_history_size
    w.write_bool(true); // server_authoritative_block_breaking
    w.write_i64_le(0); // current_tick
    w.write_var_i32(0); // enchantment_seed
    w.write_var_u32(0); // custom_blocks count
    w.write_string(""); // multiplayer_correlation_id
    w.write_bool(true); // server_authoritative_inventory
    w.write_string(&p.game_version); // game_version
    write_network_nbt_compound(&mut w, "", &Compound::new());
    w.write_u64_le(0); // block_registry_checksum
    w.write_uuid(uuid::Uuid::nil()); // world_template_id
    w.write_bool(false); // client_side_generation
    w.write_bool(p.block_network_ids_hashed);
    w.write_bool(false); // server_authoritative_sound
    // BDS 2225 trailing fields: Optional<ServerJoinInformation>, then ServerID, ScenarioID, WorldID, OwnerID
    w.write_bool(false); // server_join_information = None
    w.write_string(""); // server_id
    w.write_string(""); // scenario_id
    w.write_string(""); // world_id
    w.write_string(""); // owner_id

    RawBedrockPacket::new(crate::proto::packets::PKT_START_GAME, w.into_bytes())
}

/// Decode Bedrock `2225+` `ItemInstance` (`i16_le` network_id, `u16_le` count, `VarUInt32` meta,
/// `bool` has_stack_id + optional `VarInt32`, `VarUInt32` block_rid, `ByteSlice` user_data).
pub fn decode_item_instance_v2225(
    r: &mut BedrockReader<'_>,
) -> IoResult<crate::proto::packets::BedrockItemStack> {
    let network_id = i32::from(r.read_i16_le()?);
    let count = r.read_u16_le()?;
    let metadata = r.read_var_u32()?;
    let has_stack_id = r.read_bool()?;
    if has_stack_id {
        let _ = r.read_var_i32()?;
    }
    let block_runtime_id = r.read_var_u32()? as i32;
    let extra_data = r.read_bytes(65536)?.to_vec();
    Ok(crate::proto::packets::BedrockItemStack {
        network_id,
        count,
        metadata,
        block_runtime_id,
        extra_data,
    })
}

fn read_inventory_actions_v2225(
    r: &mut BedrockReader<'_>,
) -> IoResult<Vec<crate::proto::packets::BedrockInventoryAction>> {
    let count = r.read_var_u32()? as usize;
    if count > 128 {
        return Err(BedrockIoError::LengthLimit(count, 128));
    }
    let mut actions = Vec::with_capacity(count);
    for _ in 0..count {
        let source_type = r.read_var_u32()?;
        let window_id = if r.read_bool()? {
            i32::from(r.read_i8()?)
        } else {
            0
        };
        let source_flags = if r.read_bool()? {
            r.read_var_u32()?
        } else {
            0
        };
        let inventory_slot = r.read_var_u32()?;
        let old_item = decode_item_instance_v2225(r)?;
        let new_item = decode_item_instance_v2225(r)?;
        actions.push(crate::proto::packets::BedrockInventoryAction {
            source_type,
            window_id,
            source_flags,
            inventory_slot,
            old_item,
            new_item,
        });
    }
    Ok(actions)
}

fn skip_inventory_actions_v2225(r: &mut BedrockReader<'_>) -> IoResult<()> {
    let _ = read_inventory_actions_v2225(r)?;
    Ok(())
}

/// Decode `PlayerAuthInput` (`0x90`) for BDS `1.26.66.1` (`2225+`):
/// `InputFlagList` (`VarUInt32` count + `VarInt32` flag IDs), ZigZag `VarInt32` `InteractionModel`,
/// and 5 explicit `Optional<T>` booleans matching `gophertunnel@v1.63.1`.
pub fn decode_player_auth_input_v2225(
    body: &[u8],
) -> IoResult<crate::proto::packets::PlayerAuthInputData> {
    use crate::proto::packets::{
        ItemStackRequestEntry, PlayerAuthInputData, PlayerAuthItemInteraction, PlayerBlockAction,
    };

    let mut r = BedrockReader::new(body);
    let pitch = r.read_f32_le()?;
    let yaw = r.read_f32_le()?;
    let position = r.read_vec3f()?;
    let move_vec = r.read_vec2f()?;
    let head_yaw = r.read_f32_le()?;

    // InputFlagList: VarUInt32 count + count * ZigZag VarInt32 flag IDs (0..66).
    let flag_count = r.read_var_u32()? as usize;
    if flag_count > 128 {
        return Err(BedrockIoError::LengthLimit(flag_count, 128));
    }
    let mut input_flags = 0u64;
    let mut input_flags_ext = 0u64;
    for _ in 0..flag_count {
        let id = r.read_var_i32()?;
        if (0..64).contains(&id) {
            input_flags |= 1u64 << (id as u32);
        } else if (64..128).contains(&id) {
            input_flags_ext |= 1u64 << ((id - 64) as u32);
        }
    }

    let input_mode = r.read_var_u32()?;
    let play_mode = r.read_var_u32()?;
    let interaction_model = r.read_var_i32()? as u32;
    let interact_rot = Vec2f {
        x: r.read_f32_le()?,
        y: r.read_f32_le()?,
    };
    let tick = r.read_var_u64()?;
    let delta = r.read_vec3f()?;

    // 1. Optional<UseItemTransactionData> (PlayerInventoryAction)
    let mut item_interaction = None;
    if r.remaining() > 0 && r.read_bool()? {
        let _legacy_req_id = r.read_var_i32()?;
        if r.read_bool()? {
            let count = r.read_var_u32()? as usize;
            if count > 64 {
                return Err(BedrockIoError::LengthLimit(count, 64));
            }
            for _ in 0..count {
                let _cid = r.read_u8()?;
                let _slots = r.read_bytes(256)?;
            }
        }
        skip_inventory_actions_v2225(&mut r)?;
        let action_type = r.read_var_i32()? as u32;
        let _trigger_type = r.read_u8()?;
        let block_pos = r.read_s_block_pos()?;
        let face = i32::from(r.read_u8()?);
        let hotbar_slot = r.read_var_i32()?;
        let _hand = r.read_u8()?;
        let held_item = decode_item_instance_v2225(&mut r)?;
        let player_pos = r.read_vec3f()?;
        let click_pos = r.read_vec3f()?;
        let block_runtime_id = r.read_var_u32()?;
        let _client_prediction = r.read_u8()?;
        let _client_cooldown_state = r.read_u8()?;
        item_interaction = Some(PlayerAuthItemInteraction {
            action_type,
            block_pos,
            face,
            hotbar_slot,
            held_item,
            player_pos,
            click_pos,
            block_runtime_id,
        });
    }

    // 2. Optional<ItemStackRequest>
    let mut item_stack_request = None;
    if r.remaining() > 0 && r.read_bool()? {
        item_stack_request = Some(ItemStackRequestEntry::decode(&mut r)?);
    }

    // 3. Optional<Slice<PlayerBlockAction>>
    let mut block_actions = Vec::new();
    if r.remaining() > 0 && r.read_bool()? {
        let count = r.read_var_u32()? as usize;
        if count > 64 {
            return Err(BedrockIoError::LengthLimit(count, 64));
        }
        for _ in 0..count {
            let action_type = r.read_var_i32()?;
            let pos = r.read_s_block_pos()?;
            let face = r.read_var_i32()?;
            block_actions.push(PlayerBlockAction {
                action_type,
                pos: Some(pos),
                face,
            });
        }
    }

    // 4. Optional<Vec2f> VehicleRotation
    if r.remaining() > 0 && r.read_bool()? {
        let _veh_rot = r.read_vec2f()?;
    }

    // 5. Optional<ActorUniqueID> ClientPredictedVehicle
    if r.remaining() > 0 && r.read_bool()? {
        let _veh_id = r.read_var_i64()?;
    }

    let analog_move_vec = if r.remaining() >= 8 {
        r.read_vec2f().unwrap_or_default()
    } else {
        Vec2f::default()
    };
    let camera_orientation = if r.remaining() >= 12 {
        r.read_vec3f().unwrap_or(Vec3f::ZERO)
    } else {
        Vec3f::ZERO
    };
    let raw_move_vec = if r.remaining() >= 8 {
        r.read_vec2f().unwrap_or_default()
    } else {
        Vec2f::default()
    };

    Ok(PlayerAuthInputData {
        pitch,
        yaw,
        position,
        move_vec,
        head_yaw,
        input_flags,
        input_flags_ext,
        input_mode,
        play_mode,
        interaction_model,
        interact_rot,
        tick,
        delta,
        item_interaction,
        item_stack_request,
        block_actions,
        analog_move_vec,
        camera_orientation,
        raw_move_vec,
    })
}

/// Decode `MobEquipment` (`0x1F`) hotbar slot for BDS `2225+` (`ItemInstance` wire format).
pub fn decode_mob_equipment_hotbar_v2225(body: &[u8]) -> IoResult<u8> {
    let mut r = BedrockReader::new(body);
    let _runtime_id = r.read_var_u64()?;
    let _item = decode_item_instance_v2225(&mut r)?;
    let _inv_slot = r.read_u8()?;
    let hotbar_slot = r.read_u8()?;
    Ok(hotbar_slot)
}

/// Decode `PlayerAction` (`0x24`) for BDS `2225+` (`BlockPos` is 3x ZigZag `VarInt32`).
pub fn decode_player_action_v2225(body: &[u8]) -> IoResult<(u64, i32, BedrockBlockPos, i32)> {
    let mut r = BedrockReader::new(body);
    let runtime_id = r.read_var_u64()?;
    let action = r.read_var_i32()?;
    let pos = r.read_s_block_pos()?;
    let _result_pos = r.read_s_block_pos()?;
    let face = r.read_var_i32()?;
    Ok((runtime_id, action, pos, face))
}

/// Decode `InventoryTransaction` (`0x1E`) for BDS `2225+` (`Optional` legacy slots,
/// `InventoryAction` with `ItemInstance`, and `2225` `UseItem` / `UseItemOnEntity` / `ReleaseItem`).
pub fn decode_inventory_transaction_v2225(
    body: &[u8],
) -> IoResult<crate::proto::packets::BedrockInventoryTx> {
    use crate::proto::packets::BedrockInventoryTx;
    let mut r = BedrockReader::new(body);
    let legacy_request_id = r.read_var_i32()?;
    if r.read_bool()? {
        let count = r.read_var_u32()? as usize;
        if count > 64 {
            return Err(BedrockIoError::LengthLimit(count, 64));
        }
        for _ in 0..count {
            let _cid = r.read_u8()?;
            let _slots = r.read_bytes(256)?;
        }
    }
    let tx_type = r.read_var_u32()?;
    let actions = read_inventory_actions_v2225(&mut r)?;

    match tx_type {
        2 => {
            // UseItemTransactionData
            let action_type = r.read_var_i32()? as u32;
            let _trigger_type = r.read_u8()?;
            let block_pos = r.read_s_block_pos()?;
            let face = i32::from(r.read_u8()?);
            let hotbar_slot = r.read_var_i32()?;
            let _hand = r.read_u8()?;
            let _held = decode_item_instance_v2225(&mut r)?;
            let _player_pos = r.read_vec3f()?;
            let click_pos = r.read_vec3f()?;
            Ok(BedrockInventoryTx::ItemUse {
                action_type,
                block_pos,
                face,
                hotbar_slot,
                click_pos,
            })
        }
        3 => {
            // UseItemOnEntityTransactionData
            let entity_runtime_id = r.read_var_u64()?;
            let action_type = r.read_var_i32()? as u32;
            let hotbar_slot = r.read_var_i32()?;
            Ok(BedrockInventoryTx::ItemUseOnEntity {
                entity_runtime_id,
                action_type,
                hotbar_slot,
            })
        }
        4 => {
            // ReleaseItemTransactionData
            let action_type = r.read_var_i32()? as u32;
            let hotbar_slot = r.read_var_i32()?;
            Ok(BedrockInventoryTx::ItemRelease {
                action_type,
                hotbar_slot,
            })
        }
        0 if !actions.is_empty() => Ok(BedrockInventoryTx::NormalActions {
            legacy_request_id,
            actions,
        }),
        _ => Ok(BedrockInventoryTx::Normal),
    }
}

// ============================================================================
// SubChunks, Block Updates, Block Entities, Level Events & Sounds
// ============================================================================

/// One relative sub-chunk offset `(dx, dy, dz)` inside `SubChunkRequest` (`0xAF`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubChunkOffset {
    pub dx: i8,
    pub dy: i8,
    pub dz: i8,
}

/// Decoded `SubChunkRequest` (`0xAF`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubChunkRequestData {
    pub dimension: i32,
    pub base_position: BedrockBlockPos,
    pub offsets: Vec<SubChunkOffset>,
}

pub fn encode_sub_chunk_request(req: &SubChunkRequestData) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(req.offsets.len() * 3 + 24);
    w.write_var_i32(req.dimension);
    w.write_var_u32(req.offsets.len() as u32);
    for o in &req.offsets {
        w.write_i8(o.dx);
        w.write_i8(o.dy);
        w.write_i8(o.dz);
    }
    w.write_i32_le(req.base_position.x);
    w.write_i32_le(req.base_position.y);
    w.write_i32_le(req.base_position.z);
    RawBedrockPacket::new(PKT_SUB_CHUNK_REQUEST, w.into_bytes())
}

pub fn decode_sub_chunk_request(body: &[u8]) -> IoResult<SubChunkRequestData> {
    let mut r = BedrockReader::new(body);
    let dimension = r.read_var_i32()?;
    let count = r.read_var_u32()? as usize;
    if count > 4096 {
        return Err(BedrockIoError::LengthLimit(count, 4096));
    }
    let mut offsets = Vec::with_capacity(count);
    for _ in 0..count {
        offsets.push(SubChunkOffset {
            dx: r.read_i8()?,
            dy: r.read_i8()?,
            dz: r.read_i8()?,
        });
    }
    let base_position = BedrockBlockPos {
        x: r.read_i32_le()?,
        y: r.read_i32_le()?,
        z: r.read_i32_le()?,
    };
    Ok(SubChunkRequestData {
        dimension,
        base_position,
        offsets,
    })
}

/// One entry in `SubChunk` (`0xAE`) response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubChunkEntry {
    pub offset: SubChunkOffset,
    /// 1 = Success, 2 = ChunkNotFound, 3 = InvalidDimension, 4 = PlayerNotFound, 6 = SuccessAllAir
    pub result: u8,
    pub payload: Vec<u8>,
    /// 0 = NoData, 1 = HasData, 2 = TooHigh, 3 = TooLow, 4 = AllCopied
    pub height_map_type: u8,
}

pub fn encode_sub_chunk(
    dimension: i32,
    base_position: BedrockBlockPos,
    entries: &[SubChunkEntry],
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(entries.len() * 64 + 32);
    w.write_bool(false); // cache_enabled
    w.write_var_i32(dimension);
    w.write_s_block_pos(base_position);
    w.write_u32_le(entries.len() as u32);
    for e in entries {
        w.write_i8(e.offset.dx);
        w.write_i8(e.offset.dy);
        w.write_i8(e.offset.dz);
        w.write_u8(e.result);
        if e.result != 6 {
            w.write_bytes(&e.payload);
        }
        w.write_u8(e.height_map_type);
        w.write_u8(0); // render_height_map_type = NoData
    }
    RawBedrockPacket::new(PKT_SUB_CHUNK, w.into_bytes())
}

/// Encode `SubChunk` (`0xAE`) for BDS `2225+`:
/// `SubChunkPos` (`3× i32_le`), `VarUInt32` entry count, and per-entry explicit
/// `Optional<ByteSlice>` raw payload, `Optional<HeightMap>` data, `Optional<HeightMap>` render data,
/// and `Optional<u64_le>` blob hash.
pub fn encode_sub_chunk_v2225(
    dimension: i32,
    base_position: BedrockBlockPos,
    entries: &[SubChunkEntry],
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(entries.len() * 64 + 32);
    w.write_bool(false); // cache_enabled
    w.write_var_i32(dimension);
    w.write_i32_le(base_position.x);
    w.write_i32_le(base_position.y);
    w.write_i32_le(base_position.z);
    w.write_var_u32(entries.len() as u32);
    for e in entries {
        w.write_i8(e.offset.dx);
        w.write_i8(e.offset.dy);
        w.write_i8(e.offset.dz);
        w.write_u8(e.result);
        if e.result != 6 && !e.payload.is_empty() {
            w.write_bool(true);
            w.write_bytes(&e.payload);
        } else {
            w.write_bool(false);
        }
        w.write_u8(e.height_map_type);
        w.write_bool(false); // height_map_data = None
        w.write_u8(0); // render_height_map_type = NoData
        w.write_bool(false); // render_height_map_data = None
        w.write_bool(false); // blob_hash = None
    }
    RawBedrockPacket::new(PKT_SUB_CHUNK, w.into_bytes())
}

/// One block entry inside `UpdateSubChunkBlocks` (`0xAC`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubChunkBlockEntry {
    pub pos: BedrockBlockPos,
    pub runtime_id: u32,
    pub flags: u32,
    pub synced_update_entity_unique_id: u64,
    pub synced_update_type: u32,
}

/// Encode `UpdateSubChunkBlocks` (`0xAC`).
pub fn encode_update_sub_chunk_blocks(
    sub_chunk_origin: BedrockBlockPos,
    standard_blocks: &[SubChunkBlockEntry],
    extra_blocks: &[SubChunkBlockEntry],
) -> RawBedrockPacket {
    let mut w =
        BedrockWriter::with_capacity((standard_blocks.len() + extra_blocks.len()) * 16 + 24);
    w.write_u_block_pos(sub_chunk_origin);
    w.write_var_u32(standard_blocks.len() as u32);
    for b in standard_blocks {
        w.write_u_block_pos(b.pos);
        w.write_var_u32(b.runtime_id);
        w.write_var_u32(b.flags);
        w.write_var_u64(b.synced_update_entity_unique_id);
        w.write_var_u32(b.synced_update_type);
    }
    w.write_var_u32(extra_blocks.len() as u32);
    for b in extra_blocks {
        w.write_u_block_pos(b.pos);
        w.write_var_u32(b.runtime_id);
        w.write_var_u32(b.flags);
        w.write_var_u64(b.synced_update_entity_unique_id);
        w.write_var_u32(b.synced_update_type);
    }
    RawBedrockPacket::new(PKT_UPDATE_SUB_CHUNK_BLOCKS, w.into_bytes())
}

/// Encode `UpdateSubChunkBlocks` (`0xAC`) for BDS `2225+` (`BlockPos` is 3x ZigZag `VarInt32`).
pub fn encode_update_sub_chunk_blocks_v2225(
    sub_chunk_origin: BedrockBlockPos,
    standard_blocks: &[SubChunkBlockEntry],
    extra_blocks: &[SubChunkBlockEntry],
) -> RawBedrockPacket {
    let mut w =
        BedrockWriter::with_capacity((standard_blocks.len() + extra_blocks.len()) * 16 + 24);
    w.write_s_block_pos(sub_chunk_origin);
    w.write_var_u32(standard_blocks.len() as u32);
    for b in standard_blocks {
        w.write_s_block_pos(b.pos);
        w.write_var_u32(b.runtime_id);
        w.write_var_u32(b.flags);
        w.write_var_u64(b.synced_update_entity_unique_id);
        w.write_var_u32(b.synced_update_type);
    }
    w.write_var_u32(extra_blocks.len() as u32);
    for b in extra_blocks {
        w.write_s_block_pos(b.pos);
        w.write_var_u32(b.runtime_id);
        w.write_var_u32(b.flags);
        w.write_var_u64(b.synced_update_entity_unique_id);
        w.write_var_u32(b.synced_update_type);
    }
    RawBedrockPacket::new(PKT_UPDATE_SUB_CHUNK_BLOCKS, w.into_bytes())
}

/// Encode `BlockEntityData` (`0x38`).
pub fn encode_block_entity_data(pos: BedrockBlockPos, nbt: &Compound) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(64);
    w.write_u_block_pos(pos);
    write_network_nbt_compound(&mut w, "", nbt);
    RawBedrockPacket::new(PKT_BLOCK_ENTITY_DATA, w.into_bytes())
}

/// Decode `BlockEntityData` (`0x38`).
pub fn decode_block_entity_data(body: &[u8]) -> IoResult<(BedrockBlockPos, Compound)> {
    let mut r = BedrockReader::new(body);
    let pos = r.read_u_block_pos()?;
    let (_, nbt) = read_network_nbt_compound(&mut r)?;
    Ok((pos, nbt))
}

/// Encode `BlockEntityData` (`0x38`) for BDS `2225+` (`BlockPos` is 3x ZigZag `VarInt32`).
pub fn encode_block_entity_data_v2225(pos: BedrockBlockPos, nbt: &Compound) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(64);
    w.write_s_block_pos(pos);
    write_network_nbt_compound(&mut w, "", nbt);
    RawBedrockPacket::new(PKT_BLOCK_ENTITY_DATA, w.into_bytes())
}

/// Decode `BlockEntityData` (`0x38`) for BDS `2225+` (`BlockPos` is 3x ZigZag `VarInt32`).
pub fn decode_block_entity_data_v2225(body: &[u8]) -> IoResult<(BedrockBlockPos, Compound)> {
    let mut r = BedrockReader::new(body);
    let pos = r.read_s_block_pos()?;
    let (_, nbt) = read_network_nbt_compound(&mut r)?;
    Ok((pos, nbt))
}

/// Decoded `PacketViolationWarning` (`0x9C`) sent by Bedrock clients on malformed S2C packets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacketViolationWarningData {
    pub violation_type: i32,
    pub severity: i32,
    pub packet_id: i32,
    pub context: String,
}

/// Decode `PacketViolationWarning` (`0x9C`).
pub fn decode_packet_violation_warning(body: &[u8]) -> IoResult<PacketViolationWarningData> {
    let mut r = BedrockReader::new(body);
    let violation_type = r.read_var_i32()?;
    let severity = r.read_var_i32()?;
    let packet_id = r.read_var_i32()?;
    let context = r.read_string(4096)?;
    Ok(PacketViolationWarningData {
        violation_type,
        severity,
        packet_id,
        context,
    })
}

/// Encode `LevelEvent` (`0x19`) — particles, block break cracks, weather, world effects.
pub fn encode_level_event(event_id: i32, pos: Vec3f, data: i32) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(24);
    w.write_var_i32(event_id);
    w.write_vec3f(pos);
    w.write_var_i32(data);
    RawBedrockPacket::new(PKT_LEVEL_EVENT, w.into_bytes())
}

/// Encode `LevelSoundEvent` (`0x7B`).
#[allow(clippy::too_many_arguments)]
pub fn encode_level_sound_event(
    sound_id: u32,
    pos: Vec3f,
    extra_data: i32,
    entity_type: &str,
    is_baby_mob: bool,
    disable_relative_volume: bool,
    actor_unique_id: i64,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(entity_type.len() + 36);
    w.write_var_u32(sound_id);
    w.write_vec3f(pos);
    w.write_var_i32(extra_data);
    w.write_string(entity_type);
    w.write_bool(is_baby_mob);
    w.write_bool(disable_relative_volume);
    w.write_i64_le(actor_unique_id);
    RawBedrockPacket::new(PKT_LEVEL_SOUND_EVENT, w.into_bytes())
}

// ============================================================================
// Movement Correction (0xA1)
// ============================================================================

/// `CorrectPlayerMovePrediction` (`0xA1`) packet sent on server anticheat/collision rollback.
#[derive(Debug, Clone, PartialEq)]
pub struct CorrectPlayerMovePredictionPacket {
    /// 0 = Player, 1 = Vehicle
    pub prediction_type: u8,
    pub position: Vec3f,
    pub delta: Vec3f,
    pub rotation: Vec2f,
    pub vehicle_angular_velocity: Option<f32>,
    pub on_ground: bool,
    pub tick: u64,
}

pub fn encode_correct_player_move_prediction(
    p: &CorrectPlayerMovePredictionPacket,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(48);
    w.write_u8(p.prediction_type);
    w.write_vec3f(p.position);
    w.write_vec3f(p.delta);
    w.write_vec2f(p.rotation);
    match p.vehicle_angular_velocity {
        Some(v) => {
            w.write_bool(true);
            w.write_f32_le(v);
        }
        None => w.write_bool(false),
    }
    w.write_bool(p.on_ground);
    w.write_var_u64(p.tick);
    RawBedrockPacket::new(PKT_CORRECT_PLAYER_MOVE_PREDICTION, w.into_bytes())
}

pub fn decode_correct_player_move_prediction(
    body: &[u8],
) -> IoResult<CorrectPlayerMovePredictionPacket> {
    let mut r = BedrockReader::new(body);
    let prediction_type = r.read_u8()?;
    let position = r.read_vec3f()?;
    let delta = r.read_vec3f()?;
    let rotation = r.read_vec2f()?;
    let vehicle_angular_velocity = if r.read_bool()? {
        Some(r.read_f32_le()?)
    } else {
        None
    };
    let on_ground = r.read_bool()?;
    let tick = r.read_var_u64()?;
    Ok(CorrectPlayerMovePredictionPacket {
        prediction_type,
        position,
        delta,
        rotation,
        vehicle_angular_velocity,
        on_ground,
        tick,
    })
}

// ============================================================================
// AvailableCommands (0x4C) & ModalFormResponse (0x65)
// ============================================================================

/// Brief command descriptor for `AvailableCommands` (`0x4C`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableCommandEntry {
    pub name: String,
    pub description: String,
    pub flags: u16,
    pub permission_level: u8,
}

/// Encode `AvailableCommands` (`0x4C`) for slash-command tab completion on Bedrock clients.
pub fn encode_available_commands(commands: &[AvailableCommandEntry]) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(commands.len() * 32 + 32);
    w.write_var_u32(0); // enum_values
    w.write_var_u32(0); // chained_subcommand_values
    w.write_var_u32(0); // suffixes
    w.write_var_u32(0); // enums
    w.write_var_u32(0); // chained_subcommands
    w.write_var_u32(commands.len() as u32);
    for cmd in commands {
        w.write_string(&cmd.name.to_ascii_lowercase());
        w.write_string(&cmd.description);
        w.write_u16_le(cmd.flags);
        w.write_u8(cmd.permission_level);
        w.write_i32_le(-1); // aliases enum index = none
        w.write_var_u32(0); // chained_subcommand_indices
        // 1 empty overload so Bedrock allows executing `/cmd <args...>`
        w.write_var_u32(1);
        w.write_bool(false); // is_chaining
        w.write_var_u32(0); // params count
    }
    w.write_var_u32(0); // dynamic_enums
    w.write_var_u32(0); // enum_constraints
    RawBedrockPacket::new(PKT_AVAILABLE_COMMANDS, w.into_bytes())
}

/// Decoded `ModalFormResponse` (`0x65`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModalFormResponseData {
    pub form_id: u32,
    pub response_json: Option<String>,
    /// Cancel reason (`0` = UserClosed, `1` = UserBusy) if `response_json` is `None`.
    pub cancel_reason: Option<u8>,
}

pub fn encode_modal_form_response(resp: &ModalFormResponseData) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(32);
    w.write_var_u32(resp.form_id);
    match &resp.response_json {
        Some(json) => {
            w.write_bool(true);
            w.write_string(json);
        }
        None => w.write_bool(false),
    }
    match resp.cancel_reason {
        Some(reason) => {
            w.write_bool(true);
            w.write_u8(reason);
        }
        None => w.write_bool(false),
    }
    RawBedrockPacket::new(PKT_MODAL_FORM_RESPONSE, w.into_bytes())
}

pub fn decode_modal_form_response(body: &[u8]) -> IoResult<ModalFormResponseData> {
    let mut r = BedrockReader::new(body);
    let form_id = r.read_var_u32()?;
    let response_json = if r.read_bool()? {
        Some(r.read_string(65536)?)
    } else {
        None
    };
    let cancel_reason = if r.remaining() > 0 && r.read_bool()? {
        Some(r.read_u8()?)
    } else {
        None
    };
    Ok(ModalFormResponseData {
        form_id,
        response_json,
        cancel_reason,
    })
}

// ============================================================================
// BDS 1.26.66.1 (Protocol 2225) Verified Wire Encoders (gophertunnel v1.63.1)
// ============================================================================

/// Map deprecated/invalid Bedrock `BuildPlatform` values (`0`, `5` GearVR, `6` HoloLens,
/// `7` UWP Win10 retired by GDK, `10` TVOS, `14` Windows Phone) to `8` (`Win32` / GDK) so
/// Bedrock `1.26.65+` Cereal validation never rejects `PlayerList` / `AddPlayer`.
#[inline]
fn sanitize_build_platform_v2225(platform: i32) -> i32 {
    match platform {
        1 | 2 | 3 | 4 | 8 | 9 | 11 | 12 | 13 | 15 => platform,
        _ => 8,
    }
}

/// Encode `PlayerList` (`0x3F`) Add action for BDS `2225+`:
/// No top-level ActionType or trailing trusted_skins; per-entry `variant=1`, `legacy_action=0`,
/// `PlayFabID` after `XUID`, and `PlayerColour` as big-endian `u32`.
pub fn encode_player_list_add_v2225(
    entries: &[crate::proto::entities::PlayerListAddEntry],
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(entries.len() * 512 + 16);
    w.write_var_u32(entries.len() as u32);
    for e in entries {
        w.write_var_u32(1); // variant = Add
        w.write_u8(0); // legacy_action = Add
        w.write_uuid(e.uuid);
        w.write_var_i64(e.entity_unique_id);
        w.write_string(&e.username);
        w.write_string(&e.xuid);
        w.write_string(&e.skin.play_fab_id); // PlayFabID (NEW in 2225)
        w.write_string(&e.platform_chat_id);
        w.write_i32_le(sanitize_build_platform_v2225(e.build_platform));
        crate::proto::entities::write_skin_bytes_v2225(&mut w, &e.skin);
        w.write_bool(e.is_teacher);
        w.write_bool(e.is_host);
        w.write_bool(e.is_sub_client);
        w.write_raw(&e.color.to_be_bytes()); // PlayerColour: u32_be
    }
    RawBedrockPacket::new(crate::proto::packets::PKT_PLAYER_LIST, w.into_bytes())
}

/// Encode `PlayerList` (`0x3F`) Remove action for BDS `2225+`.
pub fn encode_player_list_remove_v2225(uuids: &[uuid::Uuid]) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(uuids.len() * 20 + 8);
    w.write_var_u32(uuids.len() as u32);
    for &u in uuids {
        w.write_var_u32(0); // variant = Remove
        w.write_u8(1); // legacy_action = Remove
        w.write_uuid(u);
    }
    RawBedrockPacket::new(crate::proto::packets::PKT_PLAYER_LIST, w.into_bytes())
}

/// Encode `AddPlayer` (`0x0C`) for BDS `2225+` (includes `PassengerOfBlock: Optional = None`).
#[allow(clippy::too_many_arguments)]
pub fn encode_add_player_v2225(
    uuid: uuid::Uuid,
    username: &str,
    runtime_id: u64,
    pos: Vec3f,
    vel: Vec3f,
    pitch: f32,
    yaw: f32,
    head_yaw: f32,
    held_item: &crate::proto::packets::BedrockItemStack,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(128);
    w.write_uuid(uuid);
    w.write_string(username);
    w.write_var_u64(runtime_id);
    w.write_string(""); // platform_chat_id
    w.write_vec3f(pos);
    w.write_vec3f(vel);
    w.write_f32_le(pitch);
    w.write_f32_le(yaw);
    w.write_f32_le(head_yaw);
    encode_item_instance_v2225(held_item, &mut w);
    w.write_var_i32(0); // game_type
    w.write_var_u32(0); // metadata count
    w.write_var_u32(0); // int properties
    w.write_var_u32(0); // float properties
    w.write_i64_le(runtime_id as i64);
    w.write_u8(1); // player_permission = Member
    w.write_u8(0); // command_permission = Normal
    w.write_var_u32(0); // ability_layers = 0 (VarUInt32 in 2225)
    w.write_var_u32(0); // entity links
    w.write_bool(false); // passenger_of_block = None (NEW in 2225)
    w.write_string(""); // device_id
    w.write_i32_le(8); // build_platform = Win32 / GDK (7 UWP Win10 deprecated in 1.26.65)
    RawBedrockPacket::new(crate::proto::packets::PKT_ADD_PLAYER, w.into_bytes())
}

/// Encode `AddActor` (`0x0D`) for BDS `2225+` (includes trailing `PassengerOfBlock: Optional = None`).
#[allow(clippy::too_many_arguments)]
pub fn encode_add_actor_v2225(
    unique_id: i64,
    runtime_id: u64,
    entity_type: &str,
    pos: Vec3f,
    vel: Vec3f,
    pitch: f32,
    yaw: f32,
    head_yaw: f32,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(96);
    w.write_var_i64(unique_id);
    w.write_var_u64(runtime_id);
    w.write_string(entity_type);
    w.write_vec3f(pos);
    w.write_vec3f(vel);
    w.write_f32_le(pitch);
    w.write_f32_le(yaw);
    w.write_f32_le(head_yaw);
    w.write_f32_le(yaw); // body_yaw
    w.write_var_u32(0); // attributes
    w.write_var_u32(0); // metadata
    w.write_var_u32(0); // int properties
    w.write_var_u32(0); // float properties
    w.write_var_u32(0); // entity links
    w.write_bool(false); // passenger_of_block = None (NEW in 2225)
    RawBedrockPacket::new(crate::proto::packets::PKT_ADD_ACTOR, w.into_bytes())
}

/// Encode `SetScore` (`0x6C`) for BDS `2225+` (per-entry variant + typeName discriminated union).
pub fn encode_set_score_v2225(
    remove: bool,
    entries: &[crate::proto::packets::ScoreEntry],
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(entries.len() * 48 + 8);
    w.write_var_u32(entries.len() as u32);
    for e in entries {
        if remove {
            w.write_var_u32(0); // ScoreboardIdentityRemove
            w.write_string("remove");
            w.write_var_i64(e.scoreboard_id);
            if e.objective_name.is_empty() {
                w.write_bool(false);
            } else {
                w.write_bool(true);
                w.write_string(&e.objective_name);
            }
        } else {
            w.write_var_u32(3); // ScoreboardIdentityFakePlayer
            w.write_string("changefakeplayer");
            w.write_var_i64(e.scoreboard_id);
            w.write_string(&e.objective_name);
            w.write_i32_le(e.score);
            w.write_string(&e.custom_name);
        }
    }
    RawBedrockPacket::new(crate::proto::packets::PKT_SET_SCORE, w.into_bytes())
}

/// Encode `BossEvent` (`0x4A`) Show for BDS `2225+` (`EventType: u8`, no `DarkenScreen`, `Colour`/`Overlay: u8`).
pub fn encode_boss_event_show_v2225(
    boss_id: i64,
    title: &str,
    health_pct: f32,
    color: u8,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(title.len() + 32);
    w.write_var_i64(boss_id);
    w.write_u8(0); // EventType::Show
    w.write_string(title);
    w.write_string(title); // filtered_boss_bar_title
    w.write_f32_le(health_pct);
    w.write_u8(color);
    w.write_u8(0); // overlay
    RawBedrockPacket::new(crate::proto::packets::PKT_BOSS_EVENT, w.into_bytes())
}

/// Encode `BossEvent` (`0x4A`) Hide for BDS `2225+` (`EventType: u8` + all 5 mandatory trailing fields).
pub fn encode_boss_event_remove_v2225(boss_id: i64) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(24);
    w.write_var_i64(boss_id);
    w.write_u8(2); // EventType::Hide
    w.write_string(""); // boss_bar_title
    w.write_string(""); // filtered_boss_bar_title
    w.write_f32_le(0.0); // health_percentage
    w.write_u8(0); // colour
    w.write_u8(0); // overlay
    RawBedrockPacket::new(crate::proto::packets::PKT_BOSS_EVENT, w.into_bytes())
}

/// Encode `Text` (`0x09`) for BDS `2225+`:
/// `NeedsTranslation: bool` + `CategoryType: u8` + `TextType: u8` + body + `XUID` + `PlatformChatID` + `Optional<FilteredMessage>`.
pub fn encode_text_v2225(
    text_type: crate::proto::packets::BedrockTextType,
    source: &str,
    message: &str,
) -> RawBedrockPacket {
    use crate::proto::packets::BedrockTextType;
    // Bedrock 2225 rejects empty Text.Message strings at decode time.
    let message = if message.is_empty() { " " } else { message };
    let mut w = BedrockWriter::with_capacity(source.len() + message.len() + 24);
    w.write_bool(false); // needs_translation
    let category: u8 = match text_type {
        BedrockTextType::Chat | BedrockTextType::Whisper | BedrockTextType::Announcement => 1,
        BedrockTextType::Translation | BedrockTextType::Popup | BedrockTextType::JukeboxPopup => 2,
        _ => 0,
    };
    w.write_u8(category);
    w.write_u8(text_type as u8);
    match category {
        1 => {
            w.write_string(source);
            w.write_string(message);
        }
        2 => {
            w.write_string(message);
            w.write_var_u32(0); // parameters
        }
        _ => {
            w.write_string(message);
        }
    }
    w.write_string(""); // xuid
    w.write_string(""); // platform_chat_id
    w.write_bool(false); // filtered_message = None (Optional<String>)
    RawBedrockPacket::new(crate::proto::packets::PKT_TEXT, w.into_bytes())
}

/// Decode `Text` (`0x09`) for BDS `2225+`:
/// `NeedsTranslation: bool` + `CategoryType: u8` + `TextType: u8` + body + `XUID` + `PlatformChatID` + `Optional<FilteredMessage>`.
pub fn decode_text_v2225(
    body: &[u8],
) -> IoResult<(crate::proto::packets::BedrockTextType, String, String)> {
    use crate::proto::packets::BedrockTextType;
    let mut r = BedrockReader::new(body);
    let _needs_translation = r.read_bool()?;
    let category = r.read_u8()?;
    let text_type = BedrockTextType::from_u8(r.read_u8()?);
    let (source, message) = match category {
        1 => {
            let src = r.read_string(256)?;
            let msg = r.read_string(4096)?;
            (src, msg)
        }
        2 => {
            let msg = r.read_string(4096)?;
            let p_count = r.read_var_u32()? as usize;
            for _ in 0..p_count.min(32) {
                let _ = r.read_string(512)?;
            }
            (String::new(), msg)
        }
        _ => (String::new(), r.read_string(4096)?),
    };
    Ok((text_type, source, message))
}

/// Decode `Interact` (`0x21`): returns `(action_type, target_entity_runtime_id)`.
/// Action `6` (`InteractActionOpenInventory`) requests the server to send `ContainerOpen` for the player's inventory.
pub fn decode_interact(body: &[u8]) -> IoResult<(u8, u64)> {
    let mut r = BedrockReader::new(body);
    let action_type = r.read_u8()?;
    let target_runtime_id = r.read_var_u64()?;
    Ok((action_type, target_runtime_id))
}

/// Decode `Animate` (`0x2C`): returns `(action_type, entity_runtime_id)`.
/// Action `1` = `SwingArm`.
pub fn decode_animate_v2225(body: &[u8]) -> IoResult<(u8, u64)> {
    let mut r = BedrockReader::new(body);
    let action = r.read_u8()?;
    let runtime_id = r.read_var_u64()?;
    Ok((action, runtime_id))
}

/// Encode `ContainerOpen` (`0x2E`) for BDS `2225+` (`ContainerPosition` is ZigZag `BlockPos`, 3x `VarInt32`).
pub fn encode_container_open_v2225(
    window_id: u8,
    container_type: u8,
    pos: BedrockBlockPos,
    target_entity_unique_id: i64,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(24);
    w.write_u8(window_id);
    w.write_u8(container_type);
    w.write_s_block_pos(pos);
    w.write_var_i64(target_entity_unique_id);
    RawBedrockPacket::new(crate::proto::packets::PKT_CONTAINER_OPEN, w.into_bytes())
}

/// Encode Bedrock `2225+` `ItemInstance` (`i16_le` network_id, always writes count/meta/has_stack_id/block_rid/user_data).
pub fn encode_item_instance_v2225(
    item: &crate::proto::packets::BedrockItemStack,
    w: &mut BedrockWriter,
) {
    encode_item_instance_v2225_with_net_id(item, 0, w);
}

/// Cached `minecraft:shield` network ID from `BedrockMappings::global().item_registry`.
fn shield_network_id_v2225() -> Option<i32> {
    static SHIELD_ID: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    *SHIELD_ID.get_or_init(|| {
        crate::mapping::BedrockMappings::global()
            .item_registry
            .iter()
            .find(|e| e.name == "minecraft:shield")
            .map(|e| i32::from(e.runtime_id))
    })
}

/// Map a Bedrock inventory `window_id` to its canonical `2225` `FullContainerName.ContainerID`.
#[inline]
fn full_container_id_for_window(window_id: u32) -> u8 {
    match window_id {
        0 => 12,   // ContainerCombinedHotBarAndInventory
        119 => 34, // ContainerOffhand
        120 => 6,  // ContainerArmor
        124 => 59, // ContainerCursor
        _ => 7,    // ContainerLevelEntity (open chest/furnace/container)
    }
}

/// Encode Bedrock `2225+` `ItemInstance` with an explicit optional `stack_network_id`
/// (non-zero for server-authoritative inventory slots so `ItemStackRequest` can move them).
pub fn encode_item_instance_v2225_with_net_id(
    item: &crate::proto::packets::BedrockItemStack,
    stack_network_id: i32,
    w: &mut BedrockWriter,
) {
    w.write_i16_le(item.network_id as i16);
    w.write_u16_le(item.count);
    w.write_var_u32(item.metadata);
    if item.network_id != 0 && stack_network_id != 0 {
        w.write_bool(true);
        w.write_var_i32(stack_network_id);
    } else {
        w.write_bool(false);
    }
    w.write_var_u32(item.block_runtime_id as u32);
    if item.network_id == 0 {
        w.write_var_u32(0); // empty user_data
    } else if !item.extra_data.is_empty() {
        w.write_bytes(&item.extra_data);
    } else if Some(item.network_id) == shield_network_id_v2225() {
        // Canonical empty ItemUserData for minecraft:shield:
        // i16(0) nbt_len + u32(0) can_place_on + u32(0) can_destroy + i64(0) blocking_tick.
        w.write_bytes(&[0u8; 18]);
    } else {
        // Canonical empty ItemUserData:
        // i16(0) nbt_len + u32(0) can_place_on + u32(0) can_destroy.
        w.write_bytes(&[0u8; 10]);
    }
}

/// Encode `MovePlayer` (`0x13`) for BDS `2225+` (`TeleportData` is `Optional` before `Tick`).
#[allow(clippy::too_many_arguments)]
pub fn encode_move_player_v2225(
    runtime_id: u64,
    pos: Vec3f,
    pitch: f32,
    yaw: f32,
    head_yaw: f32,
    mode: crate::proto::packets::MoveMode,
    on_ground: bool,
    tick: u64,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(48);
    w.write_var_u64(runtime_id);
    w.write_vec3f(pos);
    w.write_f32_le(pitch);
    w.write_f32_le(yaw);
    w.write_f32_le(head_yaw);
    w.write_u8(mode as u8);
    w.write_bool(on_ground);
    w.write_var_u64(0); // riding_runtime_id
    if mode == crate::proto::packets::MoveMode::Teleport {
        w.write_bool(true);
        w.write_i32_le(0); // teleportation_cause
        w.write_i32_le(0); // source_entity_type
    } else {
        w.write_bool(false);
    }
    w.write_var_u64(tick);
    RawBedrockPacket::new(crate::proto::packets::PKT_MOVE_PLAYER, w.into_bytes())
}

/// Encode `MoveActorDelta` (`0x6F`) for BDS `2225+` (6 `Optional` fields + 4 bools + `Ticks`).
#[allow(clippy::too_many_arguments)]
pub fn encode_move_actor_delta_v2225(
    runtime_id: u64,
    flags: u16,
    pos: Vec3f,
    pitch: f32,
    yaw: f32,
    head_yaw: f32,
    on_ground: bool,
    tick: u64,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(40);
    w.write_var_u64(runtime_id);
    if (flags & 0x01) != 0 {
        w.write_bool(true);
        w.write_f32_le(pos.x);
    } else {
        w.write_bool(false);
    }
    if (flags & 0x02) != 0 {
        w.write_bool(true);
        w.write_f32_le(pos.y);
    } else {
        w.write_bool(false);
    }
    if (flags & 0x04) != 0 {
        w.write_bool(true);
        w.write_f32_le(pos.z);
    } else {
        w.write_bool(false);
    }
    if (flags & 0x08) != 0 {
        w.write_bool(true);
        w.write_u8(crate::proto::packets::encode_byte_float(pitch));
    } else {
        w.write_bool(false);
    }
    if (flags & 0x10) != 0 {
        w.write_bool(true);
        w.write_u8(crate::proto::packets::encode_byte_float(yaw));
    } else {
        w.write_bool(false);
    }
    if (flags & 0x20) != 0 {
        w.write_bool(true);
        w.write_u8(crate::proto::packets::encode_byte_float(head_yaw));
    } else {
        w.write_bool(false);
    }
    w.write_bool(on_ground);
    w.write_bool(false); // force_move
    w.write_bool(false); // force_move_local_entity
    w.write_bool(false); // force_completion
    w.write_var_u64(tick);
    RawBedrockPacket::new(crate::proto::packets::PKT_MOVE_ACTOR_DELTA, w.into_bytes())
}

/// Encode `Animate` (`0x2C`) for BDS `2225+` (`ActionType: u8`, `Data: f32_le`, `HasSwingSource: bool`, `Hand: u8`).
pub fn encode_animate_v2225(action: u8, runtime_id: u64) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(20);
    w.write_u8(action);
    w.write_var_u64(runtime_id);
    w.write_f32_le(0.0); // data
    w.write_bool(false); // has_swing_source
    w.write_u8(0); // hand
    RawBedrockPacket::new(crate::proto::packets::PKT_ANIMATE, w.into_bytes())
}

/// Encode `ActorEvent` (`0x1B`) for BDS `2225+` (trailing `FireAtPosition: Optional<Vec3f>`).
pub fn encode_actor_event_v2225(runtime_id: u64, event_id: u8, data: i32) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(18);
    w.write_var_u64(runtime_id);
    w.write_u8(event_id);
    w.write_var_i32(data);
    w.write_bool(false); // fire_at_position = None
    RawBedrockPacket::new(crate::proto::packets::PKT_ACTOR_EVENT, w.into_bytes())
}

/// Encode `PlaySound` (`0x56`) for BDS `2225+` (trailing `LoopCount`, `BypassListenerRangeCheck`, `Handle`, `PlaybackPositionSeconds`).
pub fn encode_play_sound_v2225(
    sound_name: &str,
    pos: Vec3f,
    volume: f32,
    pitch: f32,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(sound_name.len() + 40);
    w.write_string(sound_name);
    w.write_s_block_pos(BedrockBlockPos::new(
        (pos.x * 8.0) as i32,
        (pos.y * 8.0) as i32,
        (pos.z * 8.0) as i32,
    ));
    w.write_f32_le(volume);
    w.write_f32_le(pitch);
    w.write_var_i32(-1); // loop_count (-1 = no looping)
    w.write_bool(false); // bypass_listener_range_check
    w.write_bool(false); // handle = None
    w.write_bool(false); // playback_position_seconds = None
    RawBedrockPacket::new(crate::proto::packets::PKT_PLAY_SOUND, w.into_bytes())
}

/// Encode `LevelSoundEvent` (`0x7B`) for BDS `2225+` (`SoundType: String` + trailing `FireAtPosition: Optional<Vec3f>`).
#[allow(clippy::too_many_arguments)]
pub fn encode_level_sound_event_v2225(
    sound_type: &str,
    pos: Vec3f,
    extra_data: i32,
    entity_type: &str,
    is_baby_mob: bool,
    disable_relative_volume: bool,
    actor_unique_id: i64,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(sound_type.len() + entity_type.len() + 40);
    w.write_string(sound_type);
    w.write_vec3f(pos);
    w.write_var_i32(extra_data);
    w.write_string(entity_type);
    w.write_bool(is_baby_mob);
    w.write_bool(disable_relative_volume);
    w.write_i64_le(actor_unique_id);
    w.write_bool(false); // fire_at_position = None
    RawBedrockPacket::new(PKT_LEVEL_SOUND_EVENT, w.into_bytes())
}

/// Encode `Transfer` (`0x55`) for BDS `2225+` (trailing `GatheringJoinInfo: Optional = None`).
pub fn encode_transfer_v2225(address: &str, port: u16) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(address.len() + 10);
    w.write_string(address);
    w.write_u16_le(port);
    w.write_bool(false); // reload_world
    w.write_bool(false); // gathering_join_info = None
    RawBedrockPacket::new(crate::proto::packets::PKT_TRANSFER, w.into_bytes())
}

/// Encode `AvailableCommands` (`0x4C`) for BDS `2225+` (`PermissionLevel: String`).
pub fn encode_available_commands_v2225(commands: &[AvailableCommandEntry]) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(commands.len() * 40 + 32);
    w.write_var_u32(0); // enum_values
    w.write_var_u32(0); // chained_subcommand_values
    w.write_var_u32(0); // suffixes
    w.write_var_u32(0); // enums
    w.write_var_u32(0); // chained_subcommands
    w.write_var_u32(commands.len() as u32);
    for cmd in commands {
        w.write_string(&cmd.name.to_ascii_lowercase());
        w.write_string(&cmd.description);
        w.write_u16_le(cmd.flags);
        let perm_str = match cmd.permission_level {
            0 => "any",
            1 => "gamedirectors",
            2 => "admin",
            3 => "host",
            4 => "owner",
            _ => "internal",
        };
        w.write_string(perm_str);
        w.write_i32_le(-1); // aliases enum index = none
        w.write_var_u32(0); // chained_subcommand_indices
        w.write_var_u32(1); // 1 empty overload
        w.write_bool(false); // is_chaining
        w.write_var_u32(0); // params count
    }
    w.write_var_u32(0); // dynamic_enums
    w.write_var_u32(0); // enum_constraints
    RawBedrockPacket::new(PKT_AVAILABLE_COMMANDS, w.into_bytes())
}

/// Encode `InventoryContent` (`0x31`) for BDS `2225+` (`ItemInstance` + `FullContainerName`).
pub fn encode_inventory_content_v2225(
    window_id: u32,
    items: &[crate::proto::packets::BedrockItemStack],
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(items.len() * 14 + 24);
    w.write_var_u32(window_id);
    w.write_var_u32(items.len() as u32);
    for item in items {
        let net_id = if item.network_id != 0 {
            crate::proto::inventory::alloc_stack_network_id()
        } else {
            0
        };
        encode_item_instance_v2225_with_net_id(item, net_id, &mut w);
    }
    // FullContainerName: container_id(u8) + dynamic_id(Optional<u32_le>)
    w.write_u8(full_container_id_for_window(window_id));
    w.write_bool(false);
    // StorageItem: ItemInstance
    encode_item_instance_v2225(&crate::proto::packets::BedrockItemStack::air(), &mut w);
    RawBedrockPacket::new(crate::proto::packets::PKT_INVENTORY_CONTENT, w.into_bytes())
}

/// Encode `InventorySlot` (`0x32`) for BDS `2225+` (`Optional<FullContainerName>` + `Optional<ItemInstance>` + `ItemInstance`).
pub fn encode_inventory_slot_v2225(
    window_id: u32,
    slot: u32,
    item: &crate::proto::packets::BedrockItemStack,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(32);
    w.write_var_u32(window_id);
    w.write_var_u32(slot);
    w.write_bool(true); // container = Some(FullContainerName)
    w.write_u8(full_container_id_for_window(window_id));
    w.write_bool(false); // dynamic_id = None
    w.write_bool(false); // storage_item = None
    let net_id = if item.network_id != 0 {
        crate::proto::inventory::alloc_stack_network_id()
    } else {
        0
    };
    encode_item_instance_v2225_with_net_id(item, net_id, &mut w);
    RawBedrockPacket::new(crate::proto::packets::PKT_INVENTORY_SLOT, w.into_bytes())
}

/// Encode `AddItemActor` (`0x0F`) for BDS `2225+` (uses `ItemInstance`).
pub fn encode_add_item_actor_v2225(
    unique_id: i64,
    runtime_id: u64,
    item: &crate::proto::packets::BedrockItemStack,
    pos: Vec3f,
    vel: Vec3f,
    from_fishing: bool,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(64);
    w.write_var_i64(unique_id);
    w.write_var_u64(runtime_id);
    encode_item_instance_v2225(item, &mut w);
    w.write_vec3f(pos);
    w.write_vec3f(vel);
    w.write_var_u32(0); // metadata count
    w.write_bool(from_fishing);
    RawBedrockPacket::new(crate::proto::packets::PKT_ADD_ITEM_ACTOR, w.into_bytes())
}

/// Encode `MobEquipment` (`0x1F`) for BDS `2225+` with explicit `window_id`
/// (`0` = Inventory/mainhand, `119` = Offhand).
pub fn encode_mob_equipment_window_v2225(
    runtime_id: u64,
    item: &crate::proto::packets::BedrockItemStack,
    inventory_slot: u8,
    hotbar_slot: u8,
    window_id: u8,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(32);
    w.write_var_u64(runtime_id);
    encode_item_instance_v2225(item, &mut w);
    w.write_u8(inventory_slot);
    w.write_u8(hotbar_slot);
    w.write_u8(window_id);
    RawBedrockPacket::new(crate::proto::packets::PKT_MOB_EQUIPMENT, w.into_bytes())
}

/// Encode `MobEquipment` (`0x1F`) for BDS `2225+` (uses `ItemInstance`, window `0`).
pub fn encode_mob_equipment_v2225(
    runtime_id: u64,
    item: &crate::proto::packets::BedrockItemStack,
    inventory_slot: u8,
    hotbar_slot: u8,
) -> RawBedrockPacket {
    encode_mob_equipment_window_v2225(runtime_id, item, inventory_slot, hotbar_slot, 0)
}

/// Encode `MobArmorEquipment` (`0x20`) for BDS `2225+` (uses `ItemInstance` for all 5 slots).
pub fn encode_mob_armor_equipment_v2225(
    runtime_id: u64,
    helmet: &crate::proto::packets::BedrockItemStack,
    chestplate: &crate::proto::packets::BedrockItemStack,
    leggings: &crate::proto::packets::BedrockItemStack,
    boots: &crate::proto::packets::BedrockItemStack,
    body: &crate::proto::packets::BedrockItemStack,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(80);
    w.write_var_u64(runtime_id);
    encode_item_instance_v2225(helmet, &mut w);
    encode_item_instance_v2225(chestplate, &mut w);
    encode_item_instance_v2225(leggings, &mut w);
    encode_item_instance_v2225(boots, &mut w);
    encode_item_instance_v2225(body, &mut w);
    RawBedrockPacket::new(crate::proto::packets::PKT_MOB_ARMOR_EQUIPMENT, w.into_bytes())
}
