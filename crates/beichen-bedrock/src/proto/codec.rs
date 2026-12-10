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
    decode_chat_v2259, decode_emote, decode_interact, decode_inventory_transaction,
    decode_inventory_transaction_v2225,
    decode_lectern_update, decode_login, decode_mob_equipment_hotbar,
    decode_mob_equipment_hotbar_v2225, decode_player_action, decode_player_action_v2225,
    decode_player_auth_input, decode_player_auth_input_v2225,
    decode_position_tracking_db_client_request, decode_resource_pack_client_response,
    decode_resource_pack_client_response_v2225, decode_text, decode_text_v2225, decode_text_v2259,
    encode_actor_event,
    encode_actor_event_v2225, encode_add_actor, encode_add_actor_v2225, encode_add_item_actor,
    encode_add_item_actor_v2225, encode_add_player, encode_add_player_v2225, encode_animate,
    encode_animate_v2225, encode_available_commands, encode_available_commands_v2225,
    encode_biome_definition_list_raw, encode_block_entity_data, encode_block_entity_data_v2225,
    encode_boss_event_remove, encode_boss_event_remove_v2225, encode_boss_event_show,
    encode_boss_event_show_v2225, encode_client_camera_aim_assist,
    encode_client_start_item_cooldown, encode_clientbound_close_form,
    encode_clientbound_map_item_data_v2225, encode_container_open, encode_container_open_v2225,
    encode_crafting_data_empty, encode_crafting_data_empty_v2225, encode_creative_content_raw,
    encode_disconnect, encode_emote, encode_inventory_content, encode_inventory_content_v2225,
    encode_inventory_content_v2225_tracked, encode_inventory_slot, encode_inventory_slot_v2225,
    encode_inventory_slot_v2225_tracked, encode_item_registry, encode_item_stack_response,
    encode_item_stack_response_v2225, encode_level_chunk, encode_level_chunk_v2225,
    encode_level_event, encode_level_sound_event, encode_level_sound_event_v2225,
    encode_mob_armor_equipment, encode_mob_armor_equipment_v2225, encode_mob_equipment_window,
    encode_mob_equipment_window_v2225, encode_move_actor_delta, encode_move_actor_delta_v2225,
    encode_move_player, encode_move_player_v2225, encode_network_settings,
    encode_network_settings_v2259, encode_play_sound, encode_play_sound_v2225,
    encode_play_sound_v2259, encode_play_status, encode_player_list_add,
    encode_player_list_add_v2225, encode_player_list_remove, encode_player_list_remove_v2225,
    encode_player_skin, encode_player_skin_v2225, encode_position_tracking_db_server_broadcast,
    encode_resource_pack_client_response, encode_resource_pack_client_response_v2225,
    encode_resource_pack_stack, encode_resource_packs_info, encode_resource_packs_info_v2225,
    encode_server_to_client_handshake, encode_set_actor_data, encode_set_actor_data_v2225,
    encode_set_score, encode_set_score_v2225, encode_start_game, encode_start_game_v2225,
    encode_sub_chunk, encode_sub_chunk_v2225, encode_text, encode_text_v2225, encode_text_v2259,
    encode_transfer, encode_transfer_v2225, encode_transfer_v2259, encode_trim_data,
    encode_update_block, encode_update_block_v2225,
    encode_update_sub_chunk_blocks, encode_update_sub_chunk_blocks_v2225, AvailableCommandEntry,
    BedrockEmote, BedrockInventoryTx, BedrockItemStack, BedrockLecternUpdate, BedrockMapItemData,
    BedrockTextType, ItemRegistryEntry, ItemStackResponseEntry, LoginPacketData, MoveMode,
    PlayStatus, PlayerAuthInputData, PlayerListAddEntry, ResourcePackResponseStatus, ScoreEntry,
    SetActorDataPacket, StartGameParams, SubChunkBlockEntry, SubChunkEntry, TrimMaterial,
    TrimPattern,
};
use crate::proto::spec::{
    CanonicalActorEvent, CanonicalLevelEvent, ProtocolSpec, SPEC_2225, SPEC_2259, SPEC_944,
};
use mc_nbt::Compound;
use uuid::Uuid;

/// Bedrock `26.10` protocol number.
pub const PROTOCOL_944: i32 = 944;
/// Official BDS `1.26.66.1` live protocol number (verified against `bedrock_server.exe`).
pub const PROTOCOL_2225: i32 = 2225;
/// Bedrock `1.26.70` live protocol number.
pub const PROTOCOL_2259: i32 = 2259;

/// Supported Bedrock protocol family tiers for versioned wire dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BedrockProtocolVersion {
    /// Bedrock `1.21.120`–`26.10` (`800..=1000`, canonical `944`).
    V944(i32),
    /// Bedrock `1.26.60`–`1.26.66` (`2000..=2258`, canonical `2225`).
    V2225(i32),
    /// Bedrock `1.26.70+` (`2259+`, canonical `2259`).
    V2259(i32),
}

impl BedrockProtocolVersion {
    /// Resolve a negotiated client wire protocol number into a codec family.
    pub fn from_wire(protocol: i32) -> Option<Self> {
        let spec = ProtocolSpec::for_protocol(protocol)?;
        match spec.protocol {
            PROTOCOL_2259 => Some(Self::V2259(protocol)),
            PROTOCOL_2225 => Some(Self::V2225(protocol)),
            _ => Some(Self::V944(protocol)),
        }
    }

    /// Declarative rolling [`ProtocolSpec`] describing this protocol family's wire flags
    /// and bidirectional enum mappings.
    #[inline]
    pub const fn spec(self) -> &'static ProtocolSpec {
        match self {
            Self::V944(_) => &SPEC_944,
            Self::V2225(_) => &SPEC_2225,
            Self::V2259(_) => &SPEC_2259,
        }
    }

    /// Raw integer protocol number sent on the wire.
    pub fn wire_protocol(self) -> i32 {
        match self {
            Self::V944(p) | Self::V2225(p) | Self::V2259(p) => p,
        }
    }

    /// Default human-readable game version string for this protocol family.
    pub fn default_game_version(self) -> &'static str {
        self.spec().default_game_version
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

    /// Declarative rolling [`ProtocolSpec`] active for this codec instance.
    #[inline]
    pub const fn spec(&self) -> &'static ProtocolSpec {
        self.version.spec()
    }

    pub fn wire_protocol(&self) -> i32 {
        self.version.wire_protocol()
    }

    pub fn encode_network_settings(
        &self,
        compression_threshold: u16,
        compression_algo: u16,
    ) -> RawBedrockPacket {
        if self.spec().network_settings_sctp_profile {
            // `1` = SCTPRecoveryProfileFast (matching 1.26.70 / 2259 defaults).
            encode_network_settings_v2259(compression_threshold, compression_algo, 1)
        } else {
            encode_network_settings(compression_threshold, compression_algo)
        }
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
        if self.spec().cereal_v2225_text {
            encode_resource_packs_info_v2225()
        } else {
            encode_resource_packs_info()
        }
    }

    pub fn encode_resource_pack_stack(&self, game_version: &str) -> RawBedrockPacket {
        let ver = if game_version.is_empty() {
            self.spec().default_game_version
        } else {
            game_version
        };
        encode_resource_pack_stack(ver)
    }

    pub fn decode_resource_pack_client_response(
        &self,
        body: &[u8],
    ) -> IoResult<ResourcePackResponseStatus> {
        if self.spec().cereal_v2225_text {
            decode_resource_pack_client_response_v2225(body)
        } else {
            decode_resource_pack_client_response(body)
        }
    }

    pub fn encode_resource_pack_client_response(
        &self,
        status: ResourcePackResponseStatus,
    ) -> RawBedrockPacket {
        if self.spec().cereal_v2225_text {
            encode_resource_pack_client_response_v2225(status)
        } else {
            encode_resource_pack_client_response(status)
        }
    }

    pub fn encode_start_game(&self, params: &StartGameParams) -> RawBedrockPacket {
        if self.spec().signed_block_pos {
            encode_start_game_v2225(params)
        } else {
            encode_start_game(params)
        }
    }

    pub fn encode_crafting_data_empty(&self, clear_recipes: bool) -> RawBedrockPacket {
        if self.spec().cereal_v2225_item_registry {
            encode_crafting_data_empty_v2225(clear_recipes)
        } else {
            encode_crafting_data_empty(clear_recipes)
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
        if self.spec().signed_block_pos {
            encode_level_chunk_v2225(chunk_x, chunk_z, dimension, sub_chunk_count, None, payload)
        } else {
            encode_level_chunk(chunk_x, chunk_z, dimension, sub_chunk_count, payload)
        }
    }

    pub fn encode_update_block(
        &self,
        pos: BedrockBlockPos,
        block_runtime_id: u32,
        flags: u32,
        layer: u32,
    ) -> RawBedrockPacket {
        if self.spec().signed_block_pos {
            encode_update_block_v2225(pos, block_runtime_id, flags, layer)
        } else {
            encode_update_block(pos, block_runtime_id, flags, layer)
        }
    }

    pub fn encode_sub_chunk(
        &self,
        dimension: i32,
        base_position: BedrockBlockPos,
        entries: &[SubChunkEntry],
    ) -> RawBedrockPacket {
        if self.spec().signed_block_pos {
            encode_sub_chunk_v2225(dimension, base_position, entries)
        } else {
            encode_sub_chunk(dimension, base_position, entries)
        }
    }

    pub fn encode_update_sub_chunk_blocks(
        &self,
        sub_chunk_origin: BedrockBlockPos,
        standard_blocks: &[SubChunkBlockEntry],
        extra_blocks: &[SubChunkBlockEntry],
    ) -> RawBedrockPacket {
        if self.spec().signed_block_pos {
            encode_update_sub_chunk_blocks_v2225(sub_chunk_origin, standard_blocks, extra_blocks)
        } else {
            encode_update_sub_chunk_blocks(sub_chunk_origin, standard_blocks, extra_blocks)
        }
    }

    pub fn encode_block_entity_data(
        &self,
        pos: BedrockBlockPos,
        nbt: &Compound,
    ) -> RawBedrockPacket {
        if self.spec().signed_block_pos {
            encode_block_entity_data_v2225(pos, nbt)
        } else {
            encode_block_entity_data(pos, nbt)
        }
    }

    pub fn decode_block_entity_data(&self, body: &[u8]) -> IoResult<(BedrockBlockPos, Compound)> {
        if self.spec().signed_block_pos {
            decode_block_entity_data_v2225(body)
        } else {
            decode_block_entity_data(body)
        }
    }

    pub fn encode_player_list_add(&self, entries: &[PlayerListAddEntry]) -> RawBedrockPacket {
        if self.spec().cereal_v2225_player_list {
            encode_player_list_add_v2225(entries)
        } else {
            encode_player_list_add(entries)
        }
    }

    pub fn encode_player_list_remove(&self, uuids: &[Uuid]) -> RawBedrockPacket {
        if self.spec().cereal_v2225_player_list {
            encode_player_list_remove_v2225(uuids)
        } else {
            encode_player_list_remove(uuids)
        }
    }

    pub fn encode_player_skin(&self, uuid: Uuid, skin: &crate::auth::BedrockSkin) -> RawBedrockPacket {
        if self.spec().cereal_v2225_player_list {
            encode_player_skin_v2225(uuid, skin)
        } else {
            encode_player_skin(uuid, skin)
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
        if self.spec().cereal_v2225_item_registry {
            encode_add_player_v2225(
                uuid, username, runtime_id, pos, vel, pitch, yaw, head_yaw, held_item,
            )
        } else {
            encode_add_player(
                uuid, username, runtime_id, pos, vel, pitch, yaw, head_yaw, held_item,
            )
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
        if self.spec().cereal_v2225_player_list {
            encode_add_actor_v2225(
                unique_id, runtime_id, entity_type, pos, vel, pitch, yaw, head_yaw,
            )
        } else {
            encode_add_actor(
                unique_id, runtime_id, entity_type, pos, vel, pitch, yaw, head_yaw,
            )
        }
    }

    pub fn encode_set_actor_data(&self, pkt: &SetActorDataPacket) -> RawBedrockPacket {
        if self.spec().cereal_v2225_player_list {
            encode_set_actor_data_v2225(pkt)
        } else {
            encode_set_actor_data(pkt)
        }
    }

    pub fn encode_set_score(&self, remove: bool, entries: &[ScoreEntry]) -> RawBedrockPacket {
        if self.spec().cereal_v2225_text {
            encode_set_score_v2225(remove, entries)
        } else {
            encode_set_score(remove, entries)
        }
    }

    pub fn encode_boss_event_show(
        &self,
        boss_id: i64,
        title: &str,
        health_pct: f32,
        color: u32,
    ) -> RawBedrockPacket {
        if self.spec().cereal_v2225_text {
            encode_boss_event_show_v2225(boss_id, title, health_pct, color as u8)
        } else {
            encode_boss_event_show(boss_id, title, health_pct, color)
        }
    }

    pub fn encode_boss_event_remove(&self, boss_id: i64) -> RawBedrockPacket {
        if self.spec().cereal_v2225_text {
            encode_boss_event_remove_v2225(boss_id)
        } else {
            encode_boss_event_remove(boss_id)
        }
    }

    pub fn encode_text(
        &self,
        text_type: BedrockTextType,
        source: &str,
        message: &str,
    ) -> RawBedrockPacket {
        if self.spec().text_queue_flag {
            encode_text_v2259(text_type, source, message)
        } else if self.spec().cereal_v2225_text {
            encode_text_v2225(text_type, source, message)
        } else {
            encode_text(text_type, source, message)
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
        if self.spec().cereal_v2225_player_list {
            encode_move_player_v2225(
                runtime_id, pos, pitch, yaw, head_yaw, mode, on_ground, tick,
            )
        } else {
            encode_move_player(runtime_id, pos, pitch, yaw, head_yaw, mode, on_ground, tick)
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
        if self.spec().cereal_v2225_player_list {
            encode_move_actor_delta_v2225(
                runtime_id, flags, pos, pitch, yaw, head_yaw, on_ground, tick,
            )
        } else {
            encode_move_actor_delta(runtime_id, flags, pos, pitch, yaw, head_yaw)
        }
    }

    pub fn encode_animate(&self, action: i32, runtime_id: u64) -> RawBedrockPacket {
        if self.spec().cereal_v2225_player_list {
            encode_animate_v2225(action as u8, runtime_id)
        } else {
            encode_animate(action, runtime_id)
        }
    }

    pub fn encode_actor_event(
        &self,
        runtime_id: u64,
        event_id: u8,
        data: i32,
    ) -> RawBedrockPacket {
        if self.spec().actor_event_fire_at_pos {
            encode_actor_event_v2225(runtime_id, event_id, data)
        } else {
            encode_actor_event(runtime_id, event_id, data)
        }
    }

    /// Encode a canonical internal IR [`CanonicalActorEvent`] using this protocol's
    /// [`ProtocolSpec::actor_events`] bidirectional `EnumMap`. Returns `None` if the
    /// event is unsupported on this protocol revision.
    pub fn encode_canonical_actor_event(
        &self,
        runtime_id: u64,
        event: CanonicalActorEvent,
        data: i32,
    ) -> Option<RawBedrockPacket> {
        let wire_id = self.spec().actor_events.to_wire(event)?;
        Some(self.encode_actor_event(runtime_id, wire_id, data))
    }

    /// Encode a canonical internal IR [`CanonicalLevelEvent`] using this protocol's
    /// [`ProtocolSpec::level_events`] bidirectional `EnumMap`.
    pub fn encode_canonical_level_event(
        &self,
        event: CanonicalLevelEvent,
        pos: Vec3f,
        data: i32,
    ) -> Option<RawBedrockPacket> {
        let wire_id = self.spec().level_events.to_wire(event)?;
        Some(encode_level_event(wire_id, pos, data))
    }

    pub fn encode_play_sound(
        &self,
        sound_name: &str,
        pos: Vec3f,
        volume: f32,
        pitch: f32,
    ) -> RawBedrockPacket {
        if self.spec().play_sound_attach_options {
            encode_play_sound_v2259(sound_name, pos, volume, pitch)
        } else if self.spec().signed_block_pos {
            encode_play_sound_v2225(sound_name, pos, volume, pitch)
        } else {
            encode_play_sound(sound_name, pos, volume, pitch)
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
        if self.spec().actor_event_fire_at_pos {
            encode_level_sound_event_v2225(
                sound_type_v2225,
                pos,
                extra_data,
                entity_type,
                is_baby_mob,
                disable_relative_volume,
                actor_unique_id,
            )
        } else {
            encode_level_sound_event(
                sound_id_v944,
                pos,
                extra_data,
                entity_type,
                is_baby_mob,
                disable_relative_volume,
                actor_unique_id,
            )
        }
    }

    pub fn encode_transfer(&self, address: &str, port: u16) -> RawBedrockPacket {
        if self.spec().transfer_ui_options {
            encode_transfer_v2259(address, port)
        } else if self.spec().cereal_v2225_text {
            encode_transfer_v2225(address, port)
        } else {
            encode_transfer(address, port)
        }
    }

    pub fn encode_available_commands(
        &self,
        commands: &[AvailableCommandEntry],
    ) -> RawBedrockPacket {
        if self.spec().cereal_v2225_text {
            encode_available_commands_v2225(commands)
        } else {
            encode_available_commands(commands)
        }
    }

    pub fn encode_inventory_content(
        &self,
        window_id: u32,
        items: &[BedrockItemStack],
    ) -> RawBedrockPacket {
        if self.spec().cereal_v2225_item_registry {
            encode_inventory_content_v2225(window_id, items)
        } else {
            encode_inventory_content(window_id, items)
        }
    }

    pub fn encode_inventory_content_tracked(
        &self,
        window_id: u32,
        items: &[BedrockItemStack],
        emitted: &mut Vec<(u32, u32, i32)>,
    ) -> RawBedrockPacket {
        if self.spec().cereal_v2225_item_registry {
            encode_inventory_content_v2225_tracked(window_id, items, emitted)
        } else {
            encode_inventory_content(window_id, items)
        }
    }

    pub fn encode_inventory_slot(
        &self,
        window_id: u32,
        slot: u32,
        item: &BedrockItemStack,
    ) -> RawBedrockPacket {
        if self.spec().cereal_v2225_item_registry {
            encode_inventory_slot_v2225(window_id, slot, item)
        } else {
            encode_inventory_slot(window_id, slot, item)
        }
    }

    pub fn encode_inventory_slot_tracked(
        &self,
        window_id: u32,
        slot: u32,
        item: &BedrockItemStack,
        emitted: &mut Vec<(u32, u32, i32)>,
    ) -> RawBedrockPacket {
        if self.spec().cereal_v2225_item_registry {
            encode_inventory_slot_v2225_tracked(window_id, slot, item, emitted)
        } else {
            encode_inventory_slot(window_id, slot, item)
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
        if self.spec().cereal_v2225_item_registry {
            encode_add_item_actor_v2225(unique_id, runtime_id, item, pos, vel, from_fishing)
        } else {
            encode_add_item_actor(unique_id, runtime_id, item, pos, vel, from_fishing)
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
        if self.spec().cereal_v2225_item_registry {
            encode_mob_equipment_window_v2225(
                runtime_id,
                item,
                inventory_slot,
                hotbar_slot,
                window_id,
            )
        } else {
            encode_mob_equipment_window(
                runtime_id,
                item,
                inventory_slot,
                hotbar_slot,
                window_id,
            )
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
        if self.spec().cereal_v2225_item_registry {
            encode_mob_armor_equipment_v2225(
                runtime_id, helmet, chestplate, leggings, boots, body,
            )
        } else {
            encode_mob_armor_equipment(runtime_id, helmet, chestplate, leggings, boots, body)
        }
    }

    pub fn decode_login(&self, body: &[u8]) -> IoResult<LoginPacketData> {
        decode_login(body)
    }

    pub fn decode_player_auth_input(&self, body: &[u8]) -> IoResult<PlayerAuthInputData> {
        if self.spec().signed_block_pos {
            decode_player_auth_input_v2225(body)
        } else {
            decode_player_auth_input(body)
        }
    }

    pub fn decode_text(&self, body: &[u8]) -> IoResult<(BedrockTextType, String, String)> {
        if self.spec().text_queue_flag {
            decode_text_v2259(body)
        } else if self.spec().cereal_v2225_text {
            decode_text_v2225(body)
        } else {
            decode_text(body)
        }
    }

    /// Decode Bedrock `1.26.70+` (`2259+`) Managed `Chat` (`0x169`) packet into `(author_name, scan_text)`.
    pub fn decode_chat(&self, body: &[u8]) -> IoResult<(String, String)> {
        decode_chat_v2259(body)
    }

    pub fn decode_mob_equipment_hotbar(&self, body: &[u8]) -> IoResult<u8> {
        if self.spec().cereal_v2225_item_registry {
            decode_mob_equipment_hotbar_v2225(body)
        } else {
            decode_mob_equipment_hotbar(body)
        }
    }

    pub fn decode_player_action(&self, body: &[u8]) -> IoResult<(u64, i32, BedrockBlockPos, i32)> {
        if self.spec().signed_block_pos {
            decode_player_action_v2225(body)
        } else {
            decode_player_action(body)
        }
    }

    pub fn encode_item_stack_response(
        &self,
        responses: &[ItemStackResponseEntry],
    ) -> RawBedrockPacket {
        if self.spec().cereal_v2225_item_registry {
            encode_item_stack_response_v2225(responses)
        } else {
            encode_item_stack_response(responses)
        }
    }

    pub fn encode_container_open(
        &self,
        window_id: u8,
        container_type: u8,
        pos: BedrockBlockPos,
        target_entity_unique_id: i64,
    ) -> RawBedrockPacket {
        if self.spec().signed_block_pos {
            encode_container_open_v2225(window_id, container_type, pos, target_entity_unique_id)
        } else {
            encode_container_open(window_id, container_type, pos, target_entity_unique_id)
        }
    }

    pub fn decode_interact(&self, body: &[u8]) -> IoResult<(u8, u64)> {
        decode_interact(body)
    }

    pub fn decode_animate(&self, body: &[u8]) -> IoResult<(u8, u64)> {
        if self.spec().cereal_v2225_player_list {
            decode_animate_v2225(body)
        } else {
            decode_animate(body)
        }
    }

    pub fn decode_inventory_transaction(&self, body: &[u8]) -> IoResult<BedrockInventoryTx> {
        if self.spec().cereal_v2225_item_registry {
            decode_inventory_transaction_v2225(body)
        } else {
            decode_inventory_transaction(body)
        }
    }

    pub fn encode_trim_data(
        &self,
        patterns: &[TrimPattern],
        materials: &[TrimMaterial],
    ) -> RawBedrockPacket {
        encode_trim_data(patterns, materials)
    }

    pub fn encode_client_start_item_cooldown(
        &self,
        category: &str,
        duration_ticks: i32,
    ) -> RawBedrockPacket {
        encode_client_start_item_cooldown(category, duration_ticks)
    }

    pub fn encode_client_camera_aim_assist(
        &self,
        preset_id: &str,
        action: u8,
        allow_aim_assist: bool,
    ) -> RawBedrockPacket {
        encode_client_camera_aim_assist(preset_id, action, allow_aim_assist)
    }

    pub fn encode_close_form(&self) -> RawBedrockPacket {
        encode_clientbound_close_form()
    }

    pub fn encode_map_item_data(&self, data: &BedrockMapItemData<'_>) -> RawBedrockPacket {
        // Both protocols currently emit the Cereal optional-field map payload; `cereal_v2225_map_optional`
        // gates future layout divergence when adding a legacy or `2259+` map serializer.
        let _ = self.spec().cereal_v2225_map_optional;
        encode_clientbound_map_item_data_v2225(data)
    }

    pub fn encode_position_tracking_db_broadcast(
        &self,
        action: u8,
        tracking_id: i32,
        payload: &Compound,
    ) -> RawBedrockPacket {
        encode_position_tracking_db_server_broadcast(action, tracking_id, payload)
    }

    pub fn decode_position_tracking_db_client_request(
        &self,
        body: &[u8],
    ) -> IoResult<(u8, i32)> {
        decode_position_tracking_db_client_request(body)
    }

    pub fn decode_lectern_update(&self, body: &[u8]) -> IoResult<BedrockLecternUpdate> {
        let mut parsed = decode_lectern_update(body)?;
        if !self.spec().lectern_has_drop_book {
            parsed.drop_book = false;
        }
        Ok(parsed)
    }

    pub fn encode_emote(&self, emote: &BedrockEmote) -> RawBedrockPacket {
        encode_emote(emote)
    }

    pub fn decode_emote(&self, body: &[u8]) -> IoResult<BedrockEmote> {
        decode_emote(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::tables::{VANILLA_TRIM_MATERIALS, VANILLA_TRIM_PATTERNS};
    use crate::proto::packets::{
        build_lodestone_tracking_nbt, AIM_ASSIST_ACTION_CLEAR, EMOTE_FLAG_SERVER_SIDE,
        PKT_CLIENTBOUND_CLOSE_FORM, PKT_CLIENTBOUND_MAP_ITEM_DATA, PKT_CLIENT_CAMERA_AIM_ASSIST,
        PKT_CLIENT_START_ITEM_COOLDOWN, PKT_EMOTE, PKT_POSITION_TRACKING_DB_SERVER_BROADCAST,
        PKT_TRIM_DATA, POS_TRACK_BROADCAST_UPDATE,
    };

    #[test]
    fn codec_v2225_wrappers_emit_expected_packet_ids() {
        let codec = BedrockCodec::for_protocol(PROTOCOL_2225).unwrap();
        let trim_pkt = codec.encode_trim_data(VANILLA_TRIM_PATTERNS, VANILLA_TRIM_MATERIALS);
        assert_eq!(trim_pkt.id, PKT_TRIM_DATA);
        assert!(!trim_pkt.body.is_empty());

        let cd_pkt = codec.encode_client_start_item_cooldown("shield", 100);
        assert_eq!(cd_pkt.id, PKT_CLIENT_START_ITEM_COOLDOWN);

        let aim_pkt = codec.encode_client_camera_aim_assist("", AIM_ASSIST_ACTION_CLEAR, false);
        assert_eq!(aim_pkt.id, PKT_CLIENT_CAMERA_AIM_ASSIST);

        let cf_pkt = codec.encode_close_form();
        assert_eq!(cf_pkt.id, PKT_CLIENTBOUND_CLOSE_FORM);
        assert!(cf_pkt.body.is_empty());

        let map_pkt = codec.encode_map_item_data(&BedrockMapItemData {
            map_id: 1,
            dimension: 0,
            locked: false,
            origin: BedrockBlockPos::new(0, 0, 0),
            maps_included_in: None,
            scale: Some(0),
            tracked_objects: None,
            decorations: None,
            width: None,
            height: None,
            x_offset: None,
            y_offset: None,
            pixels_rgba: None,
        });
        assert_eq!(map_pkt.id, PKT_CLIENTBOUND_MAP_ITEM_DATA);

        let nbt = build_lodestone_tracking_nbt(1, 0, Some([10, 64, -20]));
        let pos_pkt = codec.encode_position_tracking_db_broadcast(
            POS_TRACK_BROADCAST_UPDATE,
            1,
            &nbt,
        );
        assert_eq!(pos_pkt.id, PKT_POSITION_TRACKING_DB_SERVER_BROADCAST);

        let emote = BedrockEmote {
            entity_runtime_id: 7,
            emote_id: "test-emote".to_string(),
            emote_length: 40,
            xuid: "12345".to_string(),
            platform_id: String::new(),
            flags: EMOTE_FLAG_SERVER_SIDE,
        };
        let emote_pkt = codec.encode_emote(&emote);
        assert_eq!(emote_pkt.id, PKT_EMOTE);
        assert_eq!(codec.decode_emote(&emote_pkt.body).unwrap(), emote);
    }

    #[test]
    fn codec_spec_capability_dispatch_differs_cleanly_between_944_and_2225() {
        let c944 = BedrockCodec::for_protocol(PROTOCOL_944).unwrap();
        let c2225 = BedrockCodec::for_protocol(PROTOCOL_2225).unwrap();

        assert_eq!(c944.spec().protocol, PROTOCOL_944);
        assert_eq!(c2225.spec().protocol, PROTOCOL_2225);
        assert!(!c944.spec().actor_event_fire_at_pos);
        assert!(c2225.spec().actor_event_fire_at_pos);
        assert!(c944.spec().lectern_has_drop_book);
        assert!(!c2225.spec().lectern_has_drop_book);

        // Canonical ActorEvent encodes trailing fire_at_pos bool on 2225 but not 944.
        let hurt_944 = c944
            .encode_canonical_actor_event(10, CanonicalActorEvent::Hurt, 0)
            .expect("Hurt supported on 944");
        let hurt_2225 = c2225
            .encode_canonical_actor_event(10, CanonicalActorEvent::Hurt, 0)
            .expect("Hurt supported on 2225");
        assert_eq!(hurt_2225.body.len(), hurt_944.body.len() + 1);
        assert_eq!(*hurt_2225.body.last().unwrap(), 0);

        // Newer 2225-only actor event is absent on 944 and present on 2225.
        assert!(c944
            .encode_canonical_actor_event(10, CanonicalActorEvent::HurtWithoutReceivingDamage, 0)
            .is_none());
        assert!(c2225
            .encode_canonical_actor_event(10, CanonicalActorEvent::HurtWithoutReceivingDamage, 0)
            .is_some());

        // LecternUpdate honors `lectern_has_drop_book`.
        let mut lw = crate::proto::io::BedrockWriter::with_capacity(16);
        lw.write_u8(1);
        lw.write_u8(5);
        lw.write_s_block_pos(BedrockBlockPos::new(1, 64, -2));
        lw.write_bool(true);
        assert!(c944.decode_lectern_update(lw.as_slice()).unwrap().drop_book);
        assert!(!c2225.decode_lectern_update(lw.as_slice()).unwrap().drop_book);
    }

    #[test]
    fn codec_v2259_protocol_delta_differs_cleanly_from_2225() {
        let c2225 = BedrockCodec::for_protocol(PROTOCOL_2225).unwrap();
        let c2259 = BedrockCodec::for_protocol(PROTOCOL_2259).unwrap();

        assert_eq!(c2259.spec().protocol, PROTOCOL_2259);
        assert_eq!(c2259.spec().default_game_version, "1.26.70");

        // NetworkSettings: +1 byte SCTPRecoveryProfile (1 = Fast)
        let ns_2225 = c2225.encode_network_settings(256, 0);
        let ns_2259 = c2259.encode_network_settings(256, 0);
        assert_eq!(ns_2259.body.len(), ns_2225.body.len() + 1);
        assert_eq!(*ns_2259.body.last().unwrap(), 1);

        // Text: category 2 (JukeboxPopup) carries +1 byte Queue bool; Chat stays same length
        let pop_2225 = c2225.encode_text(BedrockTextType::JukeboxPopup, "", "hello");
        let pop_2259 = c2259.encode_text(BedrockTextType::JukeboxPopup, "", "hello");
        assert_eq!(pop_2259.body.len(), pop_2225.body.len() + 1);
        let (_, _, decoded_pop) = c2259.decode_text(&pop_2259.body).unwrap();
        assert_eq!(decoded_pop, "hello");

        let chat_2225 = c2225.encode_text(BedrockTextType::Chat, "Steve", "hi");
        let chat_2259 = c2259.encode_text(BedrockTextType::Chat, "Steve", "hi");
        assert_eq!(chat_2259.body.len(), chat_2225.body.len());

        // PlaySound: +2 trailing Optional presence bytes (StartDelaySeconds, AttachOptions)
        let snd_2225 = c2225.encode_play_sound("random.click", Vec3f::new(1.0, 64.0, 2.0), 1.0, 1.0);
        let snd_2259 = c2259.encode_play_sound("random.click", Vec3f::new(1.0, 64.0, 2.0), 1.0, 1.0);
        assert_eq!(snd_2259.body.len(), snd_2225.body.len() + 2);
        assert!(snd_2259.body.ends_with(&[0, 0]));

        // Transfer: +1 trailing Optional byte (UIOptions)
        let tr_2225 = c2225.encode_transfer("127.0.0.1", 19132);
        let tr_2259 = c2259.encode_transfer("127.0.0.1", 19132);
        assert_eq!(tr_2259.body.len(), tr_2225.body.len() + 1);
        assert_eq!(*tr_2259.body.last().unwrap(), 0);

        // Managed Chat (`0x169`): roundtrips author + scan_text cleanly and rejects truncated input
        let chat_pkt = crate::proto::packets::encode_chat_v2259(
            "key-1",
            "xuid-42",
            "msg-7",
            "hello 1.26.70",
            "hello 1.26.70",
            "Steve",
            "sig-bytes",
        );
        assert_eq!(chat_pkt.id, crate::proto::packets::PKT_CHAT);
        let (author, text) = c2259.decode_chat(&chat_pkt.body).unwrap();
        assert_eq!(author, "Steve");
        assert_eq!(text, "hello 1.26.70");
        assert!(c2259.decode_chat(&[0x01]).is_err());
    }
}
