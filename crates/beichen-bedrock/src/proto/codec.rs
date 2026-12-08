//! Rolling versioned Bedrock protocol codec (`BedrockCodec`).
//!
//! Dispatches version-sensitive packet encoding/decoding cleanly across Bedrock protocol
//! revisions:
//! - [`PROTOCOL_944`] (`944`, Bedrock `26.10`)
//! - [`PROTOCOL_2225`] (`2225`, official BDS `1.26.66.1`, verified live via `bds_diff`)
//! - Future rolling versions via [`BedrockProtocolVersion::from_wire`].

use crate::proto::batch::RawBedrockPacket;
use crate::proto::io::{BedrockBlockPos, IoResult, Vec3f};
use crate::proto::packets::{
    decode_animate, decode_animate_v2225, decode_block_entity_data, decode_block_entity_data_v2225,
    decode_interact, decode_inventory_transaction, decode_inventory_transaction_v2225,
    decode_login, decode_mob_equipment_hotbar, decode_mob_equipment_hotbar_v2225,
    decode_player_action, decode_player_action_v2225, decode_player_auth_input,
    decode_player_auth_input_v2225, decode_resource_pack_client_response,
    decode_resource_pack_client_response_v2225, decode_text, decode_text_v2225, encode_actor_event,
    encode_actor_event_v2225, encode_add_actor, encode_add_actor_v2225, encode_add_item_actor,
    encode_add_item_actor_v2225, encode_add_player, encode_add_player_v2225, encode_animate,
    encode_animate_v2225, encode_available_commands, encode_available_commands_v2225,
    encode_biome_definition_list_raw, encode_block_entity_data, encode_block_entity_data_v2225,
    encode_boss_event_remove, encode_boss_event_remove_v2225, encode_boss_event_show,
    encode_boss_event_show_v2225, encode_container_open, encode_container_open_v2225,
    encode_crafting_data_empty, encode_crafting_data_empty_v2225, encode_creative_content_raw,
    encode_disconnect, encode_inventory_content, encode_inventory_content_v2225,
    encode_inventory_slot, encode_inventory_slot_v2225, encode_item_registry,
    encode_item_stack_response, encode_item_stack_response_v2225, encode_level_chunk,
    encode_level_chunk_v2225, encode_level_sound_event, encode_level_sound_event_v2225,
    encode_mob_armor_equipment, encode_mob_armor_equipment_v2225, encode_mob_equipment_window,
    encode_mob_equipment_window_v2225, encode_move_actor_delta, encode_move_actor_delta_v2225,
    encode_move_player, encode_move_player_v2225, encode_network_settings, encode_play_sound,
    encode_play_sound_v2225, encode_play_status, encode_player_list_add,
    encode_player_list_add_v2225, encode_player_list_remove, encode_player_list_remove_v2225,
    encode_resource_pack_client_response, encode_resource_pack_client_response_v2225,
    encode_resource_pack_stack, encode_resource_packs_info, encode_resource_packs_info_v2225,
    encode_server_to_client_handshake, encode_set_actor_data, encode_set_actor_data_v2225,
    encode_set_score, encode_set_score_v2225, encode_start_game, encode_start_game_v2225,
    encode_sub_chunk, encode_sub_chunk_v2225, encode_text, encode_text_v2225, encode_transfer,
    encode_transfer_v2225, encode_update_block, encode_update_block_v2225,
    encode_update_sub_chunk_blocks, encode_update_sub_chunk_blocks_v2225, AvailableCommandEntry,
    BedrockInventoryTx, BedrockItemStack, BedrockTextType, ItemRegistryEntry,
    ItemStackResponseEntry, LoginPacketData, MoveMode, PlayStatus, PlayerAuthInputData,
    PlayerListAddEntry, ResourcePackResponseStatus, ScoreEntry, SetActorDataPacket,
    StartGameParams, SubChunkBlockEntry, SubChunkEntry,
};
use mc_nbt::Compound;
use uuid::Uuid;

/// Bedrock `26.10` protocol number.
pub const PROTOCOL_944: i32 = 944;
/// Official BDS `1.26.66.1` live protocol number (verified against `bedrock_server.exe`).
pub const PROTOCOL_2225: i32 = 2225;

/// Supported Bedrock protocol family tiers for versioned wire dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BedrockProtocolVersion {
    /// Bedrock `1.21.120`–`26.10` (`859..=960`, canonical `944`).
    V944(i32),
    /// Bedrock `1.26.66+` (`2225+`, official BDS `1.26.66.1` live protocol `2225`).
    V2225(i32),
}

impl BedrockProtocolVersion {
    /// Resolve a negotiated client wire protocol number into a codec family.
    pub fn from_wire(protocol: i32) -> Option<Self> {
        if (800..=1000).contains(&protocol) {
            Some(Self::V944(protocol))
        } else if (2000..=3000).contains(&protocol) {
            Some(Self::V2225(protocol))
        } else {
            None
        }
    }

    /// Raw integer protocol number sent on the wire.
    pub fn wire_protocol(self) -> i32 {
        match self {
            Self::V944(p) | Self::V2225(p) => p,
        }
    }

    /// Default human-readable game version string for this protocol family.
    pub fn default_game_version(self) -> &'static str {
        match self {
            Self::V944(_) => "26.10",
            Self::V2225(_) => "1.26.66",
        }
    }

    /// Whether this protocol family uses modern OIDC `MultiplayerToken` (`818+`).
    pub fn supports_oidc_login(self) -> bool {
        true
    }
}

/// Rolling versioned Bedrock packet encoder/decoder bound to a negotiated protocol version.
#[derive(Debug, Clone, Copy)]
pub struct BedrockCodec {
    version: BedrockProtocolVersion,
}

impl BedrockCodec {
    pub fn new(version: BedrockProtocolVersion) -> Self {
        Self { version }
    }

    pub fn for_protocol(protocol: i32) -> Option<Self> {
        BedrockProtocolVersion::from_wire(protocol).map(Self::new)
    }

    pub fn version(&self) -> BedrockProtocolVersion {
        self.version
    }

    pub fn wire_protocol(&self) -> i32 {
        self.version.wire_protocol()
    }

    pub fn encode_network_settings(
        &self,
        compression_threshold: u16,
        compression_algo: u16,
    ) -> RawBedrockPacket {
        encode_network_settings(compression_threshold, compression_algo)
    }

    pub fn encode_server_to_client_handshake(&self, jwt: &str) -> RawBedrockPacket {
        encode_server_to_client_handshake(jwt)
    }

    pub fn encode_play_status(&self, status: PlayStatus) -> RawBedrockPacket {
        encode_play_status(status)
    }

    pub fn encode_disconnect(&self, reason: &str) -> RawBedrockPacket {
        encode_disconnect(reason)
    }

    pub fn encode_resource_packs_info(&self) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_resource_packs_info(),
            BedrockProtocolVersion::V2225(_) => encode_resource_packs_info_v2225(),
        }
    }

    pub fn encode_resource_pack_stack(&self, game_version: &str) -> RawBedrockPacket {
        let ver = if game_version.is_empty() {
            self.version.default_game_version()
        } else {
            game_version
        };
        encode_resource_pack_stack(ver)
    }

    pub fn decode_resource_pack_client_response(
        &self,
        body: &[u8],
    ) -> IoResult<ResourcePackResponseStatus> {
        match self.version {
            BedrockProtocolVersion::V944(_) => decode_resource_pack_client_response(body),
            BedrockProtocolVersion::V2225(_) => decode_resource_pack_client_response_v2225(body),
        }
    }

    pub fn encode_resource_pack_client_response(
        &self,
        status: ResourcePackResponseStatus,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_resource_pack_client_response(status),
            BedrockProtocolVersion::V2225(_) => encode_resource_pack_client_response_v2225(status),
        }
    }

    pub fn encode_start_game(&self, params: &StartGameParams) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_start_game(params),
            BedrockProtocolVersion::V2225(_) => encode_start_game_v2225(params),
        }
    }

    pub fn encode_crafting_data_empty(&self, clear_recipes: bool) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_crafting_data_empty(clear_recipes),
            BedrockProtocolVersion::V2225(_) => encode_crafting_data_empty_v2225(clear_recipes),
        }
    }

    pub fn encode_item_registry(&self, entries: &[ItemRegistryEntry]) -> RawBedrockPacket {
        encode_item_registry(entries)
    }

    pub fn encode_biome_definition_list(&self, raw_blob: &[u8]) -> RawBedrockPacket {
        encode_biome_definition_list_raw(raw_blob)
    }

    pub fn encode_creative_content(&self, raw_blob: &[u8]) -> RawBedrockPacket {
        encode_creative_content_raw(raw_blob)
    }

    pub fn encode_level_chunk(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        dimension: i32,
        sub_chunk_count: u32,
        payload: &[u8],
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => {
                encode_level_chunk(chunk_x, chunk_z, dimension, sub_chunk_count, payload)
            }
            BedrockProtocolVersion::V2225(_) => encode_level_chunk_v2225(
                chunk_x,
                chunk_z,
                dimension,
                sub_chunk_count,
                None,
                payload,
            ),
        }
    }

    pub fn encode_update_block(
        &self,
        pos: BedrockBlockPos,
        block_runtime_id: u32,
        flags: u32,
        layer: u32,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => {
                encode_update_block(pos, block_runtime_id, flags, layer)
            }
            BedrockProtocolVersion::V2225(_) => {
                encode_update_block_v2225(pos, block_runtime_id, flags, layer)
            }
        }
    }

    pub fn encode_sub_chunk(
        &self,
        dimension: i32,
        base_position: BedrockBlockPos,
        entries: &[SubChunkEntry],
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_sub_chunk(dimension, base_position, entries),
            BedrockProtocolVersion::V2225(_) => {
                encode_sub_chunk_v2225(dimension, base_position, entries)
            }
        }
    }

    pub fn encode_update_sub_chunk_blocks(
        &self,
        sub_chunk_origin: BedrockBlockPos,
        standard_blocks: &[SubChunkBlockEntry],
        extra_blocks: &[SubChunkBlockEntry],
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => {
                encode_update_sub_chunk_blocks(sub_chunk_origin, standard_blocks, extra_blocks)
            }
            BedrockProtocolVersion::V2225(_) => encode_update_sub_chunk_blocks_v2225(
                sub_chunk_origin,
                standard_blocks,
                extra_blocks,
            ),
        }
    }

    pub fn encode_block_entity_data(
        &self,
        pos: BedrockBlockPos,
        nbt: &Compound,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_block_entity_data(pos, nbt),
            BedrockProtocolVersion::V2225(_) => encode_block_entity_data_v2225(pos, nbt),
        }
    }

    pub fn decode_block_entity_data(&self, body: &[u8]) -> IoResult<(BedrockBlockPos, Compound)> {
        match self.version {
            BedrockProtocolVersion::V944(_) => decode_block_entity_data(body),
            BedrockProtocolVersion::V2225(_) => decode_block_entity_data_v2225(body),
        }
    }

    pub fn encode_player_list_add(&self, entries: &[PlayerListAddEntry]) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_player_list_add(entries),
            BedrockProtocolVersion::V2225(_) => encode_player_list_add_v2225(entries),
        }
    }

    pub fn encode_player_list_remove(&self, uuids: &[Uuid]) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_player_list_remove(uuids),
            BedrockProtocolVersion::V2225(_) => encode_player_list_remove_v2225(uuids),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn encode_add_player(
        &self,
        uuid: Uuid,
        username: &str,
        runtime_id: u64,
        pos: Vec3f,
        vel: Vec3f,
        pitch: f32,
        yaw: f32,
        head_yaw: f32,
        held_item: &BedrockItemStack,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_add_player(
                uuid, username, runtime_id, pos, vel, pitch, yaw, head_yaw, held_item,
            ),
            BedrockProtocolVersion::V2225(_) => encode_add_player_v2225(
                uuid, username, runtime_id, pos, vel, pitch, yaw, head_yaw, held_item,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn encode_add_actor(
        &self,
        unique_id: i64,
        runtime_id: u64,
        entity_type: &str,
        pos: Vec3f,
        vel: Vec3f,
        pitch: f32,
        yaw: f32,
        head_yaw: f32,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_add_actor(
                unique_id, runtime_id, entity_type, pos, vel, pitch, yaw, head_yaw,
            ),
            BedrockProtocolVersion::V2225(_) => encode_add_actor_v2225(
                unique_id, runtime_id, entity_type, pos, vel, pitch, yaw, head_yaw,
            ),
        }
    }

    pub fn encode_set_actor_data(&self, pkt: &SetActorDataPacket) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_set_actor_data(pkt),
            BedrockProtocolVersion::V2225(_) => encode_set_actor_data_v2225(pkt),
        }
    }

    pub fn encode_set_score(&self, remove: bool, entries: &[ScoreEntry]) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_set_score(remove, entries),
            BedrockProtocolVersion::V2225(_) => encode_set_score_v2225(remove, entries),
        }
    }

    pub fn encode_boss_event_show(
        &self,
        boss_id: i64,
        title: &str,
        health_pct: f32,
        color: u32,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => {
                encode_boss_event_show(boss_id, title, health_pct, color)
            }
            BedrockProtocolVersion::V2225(_) => {
                encode_boss_event_show_v2225(boss_id, title, health_pct, color as u8)
            }
        }
    }

    pub fn encode_boss_event_remove(&self, boss_id: i64) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_boss_event_remove(boss_id),
            BedrockProtocolVersion::V2225(_) => encode_boss_event_remove_v2225(boss_id),
        }
    }

    pub fn encode_text(
        &self,
        text_type: BedrockTextType,
        source: &str,
        message: &str,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_text(text_type, source, message),
            BedrockProtocolVersion::V2225(_) => encode_text_v2225(text_type, source, message),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn encode_move_player(
        &self,
        runtime_id: u64,
        pos: Vec3f,
        pitch: f32,
        yaw: f32,
        head_yaw: f32,
        mode: MoveMode,
        on_ground: bool,
        tick: u64,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => {
                encode_move_player(runtime_id, pos, pitch, yaw, head_yaw, mode, on_ground, tick)
            }
            BedrockProtocolVersion::V2225(_) => encode_move_player_v2225(
                runtime_id, pos, pitch, yaw, head_yaw, mode, on_ground, tick,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn encode_move_actor_delta(
        &self,
        runtime_id: u64,
        flags: u16,
        pos: Vec3f,
        pitch: f32,
        yaw: f32,
        head_yaw: f32,
        on_ground: bool,
        tick: u64,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => {
                encode_move_actor_delta(runtime_id, flags, pos, pitch, yaw, head_yaw)
            }
            BedrockProtocolVersion::V2225(_) => encode_move_actor_delta_v2225(
                runtime_id, flags, pos, pitch, yaw, head_yaw, on_ground, tick,
            ),
        }
    }

    pub fn encode_animate(&self, action: i32, runtime_id: u64) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_animate(action, runtime_id),
            BedrockProtocolVersion::V2225(_) => encode_animate_v2225(action as u8, runtime_id),
        }
    }

    pub fn encode_actor_event(
        &self,
        runtime_id: u64,
        event_id: u8,
        data: i32,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_actor_event(runtime_id, event_id, data),
            BedrockProtocolVersion::V2225(_) => {
                encode_actor_event_v2225(runtime_id, event_id, data)
            }
        }
    }

    pub fn encode_play_sound(
        &self,
        sound_name: &str,
        pos: Vec3f,
        volume: f32,
        pitch: f32,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_play_sound(sound_name, pos, volume, pitch),
            BedrockProtocolVersion::V2225(_) => {
                encode_play_sound_v2225(sound_name, pos, volume, pitch)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn encode_level_sound_event(
        &self,
        sound_id_v944: u32,
        sound_type_v2225: &str,
        pos: Vec3f,
        extra_data: i32,
        entity_type: &str,
        is_baby_mob: bool,
        disable_relative_volume: bool,
        actor_unique_id: i64,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_level_sound_event(
                sound_id_v944,
                pos,
                extra_data,
                entity_type,
                is_baby_mob,
                disable_relative_volume,
                actor_unique_id,
            ),
            BedrockProtocolVersion::V2225(_) => encode_level_sound_event_v2225(
                sound_type_v2225,
                pos,
                extra_data,
                entity_type,
                is_baby_mob,
                disable_relative_volume,
                actor_unique_id,
            ),
        }
    }

    pub fn encode_transfer(&self, address: &str, port: u16) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_transfer(address, port),
            BedrockProtocolVersion::V2225(_) => encode_transfer_v2225(address, port),
        }
    }

    pub fn encode_available_commands(
        &self,
        commands: &[AvailableCommandEntry],
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_available_commands(commands),
            BedrockProtocolVersion::V2225(_) => encode_available_commands_v2225(commands),
        }
    }

    pub fn encode_inventory_content(
        &self,
        window_id: u32,
        items: &[BedrockItemStack],
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_inventory_content(window_id, items),
            BedrockProtocolVersion::V2225(_) => encode_inventory_content_v2225(window_id, items),
        }
    }

    pub fn encode_inventory_slot(
        &self,
        window_id: u32,
        slot: u32,
        item: &BedrockItemStack,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_inventory_slot(window_id, slot, item),
            BedrockProtocolVersion::V2225(_) => encode_inventory_slot_v2225(window_id, slot, item),
        }
    }

    pub fn encode_add_item_actor(
        &self,
        unique_id: i64,
        runtime_id: u64,
        item: &BedrockItemStack,
        pos: Vec3f,
        vel: Vec3f,
        from_fishing: bool,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => {
                encode_add_item_actor(unique_id, runtime_id, item, pos, vel, from_fishing)
            }
            BedrockProtocolVersion::V2225(_) => {
                encode_add_item_actor_v2225(unique_id, runtime_id, item, pos, vel, from_fishing)
            }
        }
    }

    pub fn encode_mob_equipment_window(
        &self,
        runtime_id: u64,
        item: &BedrockItemStack,
        inventory_slot: u8,
        hotbar_slot: u8,
        window_id: u8,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_mob_equipment_window(
                runtime_id,
                item,
                inventory_slot,
                hotbar_slot,
                window_id,
            ),
            BedrockProtocolVersion::V2225(_) => encode_mob_equipment_window_v2225(
                runtime_id,
                item,
                inventory_slot,
                hotbar_slot,
                window_id,
            ),
        }
    }

    pub fn encode_mob_equipment(
        &self,
        runtime_id: u64,
        item: &BedrockItemStack,
        inventory_slot: u8,
        hotbar_slot: u8,
    ) -> RawBedrockPacket {
        self.encode_mob_equipment_window(runtime_id, item, inventory_slot, hotbar_slot, 0)
    }

    pub fn encode_mob_armor_equipment(
        &self,
        runtime_id: u64,
        helmet: &BedrockItemStack,
        chestplate: &BedrockItemStack,
        leggings: &BedrockItemStack,
        boots: &BedrockItemStack,
        body: &BedrockItemStack,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => {
                encode_mob_armor_equipment(runtime_id, helmet, chestplate, leggings, boots, body)
            }
            BedrockProtocolVersion::V2225(_) => encode_mob_armor_equipment_v2225(
                runtime_id, helmet, chestplate, leggings, boots, body,
            ),
        }
    }

    pub fn decode_login(&self, body: &[u8]) -> IoResult<LoginPacketData> {
        decode_login(body)
    }

    pub fn decode_player_auth_input(&self, body: &[u8]) -> IoResult<PlayerAuthInputData> {
        match self.version {
            BedrockProtocolVersion::V944(_) => decode_player_auth_input(body),
            BedrockProtocolVersion::V2225(_) => decode_player_auth_input_v2225(body),
        }
    }

    pub fn decode_text(&self, body: &[u8]) -> IoResult<(BedrockTextType, String, String)> {
        match self.version {
            BedrockProtocolVersion::V944(_) => decode_text(body),
            BedrockProtocolVersion::V2225(_) => decode_text_v2225(body),
        }
    }

    pub fn decode_mob_equipment_hotbar(&self, body: &[u8]) -> IoResult<u8> {
        match self.version {
            BedrockProtocolVersion::V944(_) => decode_mob_equipment_hotbar(body),
            BedrockProtocolVersion::V2225(_) => decode_mob_equipment_hotbar_v2225(body),
        }
    }

    pub fn decode_player_action(&self, body: &[u8]) -> IoResult<(u64, i32, BedrockBlockPos, i32)> {
        match self.version {
            BedrockProtocolVersion::V944(_) => decode_player_action(body),
            BedrockProtocolVersion::V2225(_) => decode_player_action_v2225(body),
        }
    }

    pub fn encode_item_stack_response(
        &self,
        responses: &[ItemStackResponseEntry],
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => encode_item_stack_response(responses),
            BedrockProtocolVersion::V2225(_) => encode_item_stack_response_v2225(responses),
        }
    }

    pub fn encode_container_open(
        &self,
        window_id: u8,
        container_type: u8,
        pos: BedrockBlockPos,
        target_entity_unique_id: i64,
    ) -> RawBedrockPacket {
        match self.version {
            BedrockProtocolVersion::V944(_) => {
                encode_container_open(window_id, container_type, pos, target_entity_unique_id)
            }
            BedrockProtocolVersion::V2225(_) => {
                encode_container_open_v2225(window_id, container_type, pos, target_entity_unique_id)
            }
        }
    }

    pub fn decode_interact(&self, body: &[u8]) -> IoResult<(u8, u64)> {
        decode_interact(body)
    }

    pub fn decode_animate(&self, body: &[u8]) -> IoResult<(u8, u64)> {
        match self.version {
            BedrockProtocolVersion::V944(_) => decode_animate(body),
            BedrockProtocolVersion::V2225(_) => decode_animate_v2225(body),
        }
    }

    pub fn decode_inventory_transaction(&self, body: &[u8]) -> IoResult<BedrockInventoryTx> {
        match self.version {
            BedrockProtocolVersion::V944(_) => decode_inventory_transaction(body),
            BedrockProtocolVersion::V2225(_) => decode_inventory_transaction_v2225(body),
        }
    }
}
