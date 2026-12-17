//! Minecraft Bedrock Edition gameplay & handshake packet definitions (protocol `859..=944`,
//! Bedrock `1.21.120`–`26.10`) with clean wire encode/decode helpers.

use mc_nbt::Compound;
use uuid::Uuid;

use crate::proto::batch::RawBedrockPacket;
use crate::proto::io::{
    BedrockBlockPos, BedrockIoError, BedrockReader, BedrockWriter, IoResult, Vec2f, Vec3f,
};
use crate::proto::nbt::write_network_nbt_compound;

pub use crate::proto::entities::*;
pub use crate::proto::inventory::*;
pub use crate::proto::world_ui::*;

// --- Official Bedrock Packet IDs ---
pub const PKT_LOGIN: u32 = 0x01;
pub const PKT_PLAY_STATUS: u32 = 0x02;
pub const PKT_SERVER_TO_CLIENT_HANDSHAKE: u32 = 0x03;
pub const PKT_CLIENT_TO_SERVER_HANDSHAKE: u32 = 0x04;
pub const PKT_DISCONNECT: u32 = 0x05;
pub const PKT_RESOURCE_PACKS_INFO: u32 = 0x06;
pub const PKT_RESOURCE_PACK_STACK: u32 = 0x07;
pub const PKT_RESOURCE_PACK_CLIENT_RESPONSE: u32 = 0x08;
pub const PKT_TEXT: u32 = 0x09;
pub const PKT_SET_TIME: u32 = 0x0A;
pub const PKT_START_GAME: u32 = 0x0B;
pub const PKT_ADD_PLAYER: u32 = 0x0C;
pub const PKT_ADD_ACTOR: u32 = 0x0D;
pub const PKT_REMOVE_ACTOR: u32 = 0x0E;
pub const PKT_ADD_ITEM_ACTOR: u32 = 0x0F;
pub const PKT_TAKE_ITEM_ACTOR: u32 = 0x11;
pub const PKT_MOVE_ACTOR_ABSOLUTE: u32 = 0x12;
pub const PKT_MOVE_PLAYER: u32 = 0x13;
pub const PKT_RIDER_JUMP: u32 = 0x14;
pub const PKT_UPDATE_BLOCK: u32 = 0x15;
pub const PKT_LEVEL_EVENT: u32 = 0x19;
pub const PKT_ACTOR_EVENT: u32 = 0x1B;
pub const PKT_MOB_EFFECT: u32 = 0x1C;
pub const PKT_UPDATE_ATTRIBUTES: u32 = 0x1D;
pub const PKT_INVENTORY_TRANSACTION: u32 = 0x1E;
pub const PKT_MOB_EQUIPMENT: u32 = 0x1F;
pub const PKT_MOB_ARMOR_EQUIPMENT: u32 = 0x20;
pub const PKT_INTERACT: u32 = 0x21;
pub const PKT_PLAYER_ACTION: u32 = 0x24;
pub const PKT_SET_ACTOR_DATA: u32 = 0x27;
pub const PKT_SET_ACTOR_MOTION: u32 = 0x28;
pub const PKT_SET_ENTITY_LINK: u32 = 0x29;
pub const PKT_ANIMATE: u32 = 0x2C;
pub const PKT_RESPAWN: u32 = 0x2D;
pub const PKT_CONTAINER_OPEN: u32 = 0x2E;
pub const PKT_CONTAINER_CLOSE: u32 = 0x2F;
pub const PKT_PLAYER_HOTBAR: u32 = 0x30;
pub const PKT_INVENTORY_CONTENT: u32 = 0x31;
pub const PKT_INVENTORY_SLOT: u32 = 0x32;
pub const PKT_CONTAINER_SET_DATA: u32 = 0x33;
pub const PKT_CRAFTING_DATA: u32 = 0x34;
pub const PKT_BLOCK_ENTITY_DATA: u32 = 0x38;
pub const PKT_LEVEL_CHUNK: u32 = 0x3A;
pub const PKT_SET_DIFFICULTY: u32 = 0x3C;
pub const PKT_CHANGE_DIMENSION: u32 = 0x3D;
pub const PKT_SET_PLAYER_GAME_TYPE: u32 = 0x3E;
pub const PKT_PLAYER_LIST: u32 = 0x3F;
pub const PKT_CLIENTBOUND_MAP_ITEM_DATA: u32 = 0x43;
pub const PKT_REQUEST_CHUNK_RADIUS: u32 = 0x45;
pub const PKT_CHUNK_RADIUS_UPDATED: u32 = 0x46;
pub const PKT_BOSS_EVENT: u32 = 0x4A;
pub const PKT_AVAILABLE_COMMANDS: u32 = 0x4C;
pub const PKT_COMMAND_REQUEST: u32 = 0x4D;
pub const PKT_UPDATE_TRADE: u32 = 0x50;
pub const PKT_TRANSFER: u32 = 0x55;
pub const PKT_PLAY_SOUND: u32 = 0x56;
pub const PKT_SET_TITLE: u32 = 0x58;
pub const PKT_PLAYER_SKIN: u32 = 0x5D;
pub const PKT_MODAL_FORM_REQUEST: u32 = 0x64;
pub const PKT_MODAL_FORM_RESPONSE: u32 = 0x65;
pub const PKT_REMOVE_OBJECTIVE: u32 = 0x6A;
pub const PKT_SET_DISPLAY_OBJECTIVE: u32 = 0x6B;
pub const PKT_SET_SCORE: u32 = 0x6C;
pub const PKT_MOVE_ACTOR_DELTA: u32 = 0x6F;
pub const PKT_SET_LOCAL_PLAYER_AS_INITIALIZED: u32 = 0x71;
pub const PKT_NETWORK_STACK_LATENCY: u32 = 0x73;
pub const PKT_AVAILABLE_ACTOR_IDENTIFIERS: u32 = 0x77;
pub const PKT_NETWORK_CHUNK_PUBLISHER_UPDATE: u32 = 0x79;
pub const PKT_BIOME_DEFINITION_LIST: u32 = 0x7A;
pub const PKT_LEVEL_SOUND_EVENT: u32 = 0x7B;
pub const PKT_LECTERN_UPDATE: u32 = 0x7D;
pub const PKT_EMOTE: u32 = 0x8A;
pub const PKT_NETWORK_SETTINGS: u32 = 0x8F;
pub const PKT_PLAYER_AUTH_INPUT: u32 = 0x90;
pub const PKT_CREATIVE_CONTENT: u32 = 0x91;
pub const PKT_PLAYER_ENCHANT_OPTIONS: u32 = 0x92;
pub const PKT_ITEM_STACK_REQUEST: u32 = 0x93;
pub const PKT_ITEM_STACK_RESPONSE: u32 = 0x94;
pub const PKT_UPDATE_PLAYER_GAME_TYPE: u32 = 0x97;
pub const PKT_POSITION_TRACKING_DB_SERVER_BROADCAST: u32 = 0x99;
pub const PKT_POSITION_TRACKING_DB_CLIENT_REQUEST: u32 = 0x9A;
pub const PKT_PACKET_VIOLATION_WARNING: u32 = 0x9C;
pub const PKT_CORRECT_PLAYER_MOVE_PREDICTION: u32 = 0xA1;
pub const PKT_ITEM_REGISTRY: u32 = 0xA2;
pub const PKT_UPDATE_SUB_CHUNK_BLOCKS: u32 = 0xAC;
pub const PKT_SUB_CHUNK: u32 = 0xAE;
pub const PKT_SUB_CHUNK_REQUEST: u32 = 0xAF;
pub const PKT_CLIENT_START_ITEM_COOLDOWN: u32 = 0xB0;
pub const PKT_UPDATE_ABILITIES: u32 = 0xBB;
pub const PKT_REQUEST_NETWORK_SETTINGS: u32 = 0xC1;
pub const PKT_TRIM_DATA: u32 = 0x12E;
pub const PKT_CLIENTBOUND_CLOSE_FORM: u32 = 0x136;
pub const PKT_JIGSAW_STRUCTURE_DATA: u32 = 0x139;
pub const PKT_CLIENT_CAMERA_AIM_ASSIST: u32 = 0x141;
pub const PKT_CLIENT_MOVEMENT_PREDICTION_SYNC: u32 = 0x142;
pub const PKT_VOXEL_SHAPES: u32 = 0x151;
/// Bedrock `1.26.70` (`2259+`) Managed Chat packet (`IDChat = 361`).
pub const PKT_CHAT: u32 = 0x169;

/// `PlayStatus` codes (`0x02`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum PlayStatus {
    LoginSuccess = 0,
    FailedClientOutdated = 1,
    FailedServerOutdated = 2,
    PlayerSpawn = 3,
}

impl PlayStatus {
    pub fn from_i32(v: i32) -> Option<Self> {
        match v {
            0 => Some(Self::LoginSuccess),
            1 => Some(Self::FailedClientOutdated),
            2 => Some(Self::FailedServerOutdated),
            3 => Some(Self::PlayerSpawn),
            _ => None,
        }
    }
}

/// `ResourcePackClientResponse` status values (`0x08`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ResourcePackResponseStatus {
    Refused = 1,
    SendPacks = 2,
    HaveAllPacks = 3,
    Completed = 4,
}

impl ResourcePackResponseStatus {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Refused),
            2 => Some(Self::SendPacks),
            3 => Some(Self::HaveAllPacks),
            4 => Some(Self::Completed),
            _ => None,
        }
    }
}

/// Bedrock `TextPacket` types (`0x09`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum BedrockTextType {
    Raw = 0,
    Chat = 1,
    Translation = 2,
    Popup = 3,
    JukeboxPopup = 4,
    Tip = 5,
    System = 6,
    Whisper = 7,
    Announcement = 8,
}

impl BedrockTextType {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Raw,
            1 => Self::Chat,
            2 => Self::Translation,
            3 => Self::Popup,
            4 => Self::JukeboxPopup,
            5 => Self::Tip,
            6 => Self::System,
            7 => Self::Whisper,
            8 => Self::Announcement,
            _ => Self::Raw,
        }
    }
}

/// Bedrock `MovePlayer` mode (`0x13`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MoveMode {
    Normal = 0,
    Reset = 1,
    Teleport = 2,
    Pitch = 3,
}

/// One Bedrock attribute (`UpdateAttributes`, `0x1D`).
#[derive(Debug, Clone, PartialEq)]
pub struct BedrockAttribute {
    pub name: String,
    pub min: f32,
    pub max: f32,
    pub value: f32,
    pub default_value: f32,
}

/// One Bedrock item stack (compact network item representation).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BedrockItemStack {
    pub network_id: i32,
    pub count: u16,
    pub metadata: u32,
    pub block_runtime_id: i32,
    pub extra_data: Vec<u8>,
}

impl BedrockItemStack {
    pub fn air() -> Self {
        Self::default()
    }

    pub fn encode(&self, w: &mut BedrockWriter) {
        w.write_var_i32(self.network_id);
        if self.network_id == 0 {
            return;
        }
        w.write_u16_le(self.count);
        w.write_var_u32(self.metadata);
        w.write_bool(false); // has_stack_id = false
        w.write_var_i32(self.block_runtime_id);
        w.write_bytes(&self.extra_data);
    }

    pub fn decode(r: &mut BedrockReader<'_>) -> IoResult<Self> {
        let network_id = r.read_var_i32()?;
        if network_id == 0 {
            return Ok(Self::air());
        }
        let count = r.read_u16_le()?;
        let metadata = r.read_var_u32()?;
        let has_stack_id = r.read_bool()?;
        if has_stack_id {
            let _ = r.read_var_i32()?;
        }
        let block_runtime_id = r.read_var_i32()?;
        let extra_data = r.read_bytes(65536)?.to_vec();
        Ok(Self {
            network_id,
            count,
            metadata,
            block_runtime_id,
            extra_data,
        })
    }
}

/// Bedrock `StartGame` parameters (`0x0B`).
#[derive(Debug, Clone)]
pub struct StartGameParams {
    pub entity_unique_id: i64,
    pub entity_runtime_id: u64,
    pub player_gamemode: i32,
    pub player_position: Vec3f,
    pub pitch: f32,
    pub yaw: f32,
    pub seed: u64,
    pub dimension: i32,
    pub generator: i32,
    pub world_gamemode: i32,
    pub difficulty: i32,
    pub spawn_pos: BedrockBlockPos,
    pub level_id: String,
    pub level_name: String,
    pub game_version: String,
    pub show_coordinates: bool,
    pub block_network_ids_hashed: bool,
}

/// Bedrock `PlayerAuthInput` (`0x90`) input-data bitflags (`2225` ordinals).
pub mod input_flags {
    pub const ASCEND: u64 = 1 << 0;
    pub const DESCEND: u64 = 1 << 1;
    pub const NORTH_JUMP: u64 = 1 << 2;
    pub const JUMP_DOWN: u64 = 1 << 3;
    pub const SPRINT_DOWN: u64 = 1 << 4;
    pub const CHANGE_HEIGHT: u64 = 1 << 5;
    pub const JUMPING: u64 = 1 << 6;
    pub const SNEAKING: u64 = 1 << 8;
    pub const SPRINTING: u64 = 1 << 20;
    pub const START_SPRINTING: u64 = 1 << 25;
    pub const STOP_SPRINTING: u64 = 1 << 26;
    pub const START_SNEAKING: u64 = 1 << 27;
    pub const STOP_SNEAKING: u64 = 1 << 28;
    pub const START_SWIMMING: u64 = 1 << 29;
    pub const STOP_SWIMMING: u64 = 1 << 30;
    pub const START_JUMPING: u64 = 1 << 31;
    pub const START_GLIDING: u64 = 1 << 32;
    pub const STOP_GLIDING: u64 = 1 << 33;
    pub const PERFORM_ITEM_INTERACTION: u64 = 1 << 34;
    pub const PERFORM_BLOCK_ACTIONS: u64 = 1 << 35;
    pub const PERFORM_ITEM_STACK_REQUEST: u64 = 1 << 36;
    pub const START_CRAWLING: u64 = 1 << 40;
    pub const STOP_CRAWLING: u64 = 1 << 41;
    pub const START_FLYING: u64 = 1 << 42;
    pub const STOP_FLYING: u64 = 1 << 43;
    pub const HORIZONTAL_COLLISION: u64 = 1 << 49;
    pub const VERTICAL_COLLISION: u64 = 1 << 50;
    pub const START_USING_ITEM: u64 = 1 << 53;
}

/// Inline item interaction inside `PlayerAuthInput` when `PERFORM_ITEM_INTERACTION` is set.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerAuthItemInteraction {
    pub action_type: u32,
    pub block_pos: BedrockBlockPos,
    pub face: i32,
    pub hotbar_slot: i32,
    pub held_item: BedrockItemStack,
    pub player_pos: Vec3f,
    pub click_pos: Vec3f,
    pub block_runtime_id: u32,
}

/// One block action inside `PlayerAuthInput` when `PERFORM_BLOCK_ACTIONS` is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerBlockAction {
    pub action_type: i32,
    pub pos: Option<BedrockBlockPos>,
    pub face: i32,
}

/// One Bedrock `PlayerAuthInput` (`0x90`) parsed frame (full modern layout).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayerAuthInputData {
    pub pitch: f32,
    pub yaw: f32,
    pub position: Vec3f,
    pub move_vec: Vec2f,
    pub head_yaw: f32,
    pub input_flags: u64,
    /// Upper flag bits (bits 64..127) for BDS `2225+` 66-flag `InputData` bitset.
    pub input_flags_ext: u64,
    pub input_mode: u32,
    pub play_mode: u32,
    pub interaction_model: u32,
    pub interact_rot: Vec2f,
    pub tick: u64,
    pub delta: Vec3f,
    pub item_interaction: Option<PlayerAuthItemInteraction>,
    pub item_stack_request: Option<ItemStackRequestEntry>,
    pub block_actions: Vec<PlayerBlockAction>,
    pub analog_move_vec: Vec2f,
    pub camera_orientation: Vec3f,
    pub raw_move_vec: Vec2f,
}

/// One Bedrock `SetScore` (`0x6C`) score entry.
#[derive(Debug, Clone)]
pub struct ScoreEntry {
    pub scoreboard_id: i64,
    pub objective_name: String,
    pub score: i32,
    pub custom_name: String,
}

/// One Bedrock `ItemRegistry` (`0xA2`) item entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRegistryEntry {
    pub name: String,
    pub runtime_id: i16,
    pub component_based: bool,
    /// Bedrock `ItemEntryVersion`: `0` = Legacy, `1` = DataDriven, `2` = None (modern default).
    pub version: i32,
}

/// Bedrock `PlayerAction` (`0x24`) action types (`2225` ordinals).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum BedrockPlayerActionType {
    StartBreak = 0,
    AbortBreak = 1,
    StopBreak = 2,
    Respawn = 7,
    Jump = 8,
    StartSprint = 9,
    StopSprint = 10,
    StartSneak = 11,
    StopSneak = 12,
    CreativePlayerDestroyBlock = 13,
    DimensionChangeAck = 14,
    StartGlide = 15,
    StopGlide = 16,
    CrackBreak = 18,
    PredictDestroyBlock = 26,
    ContinueDestroyBlock = 27,
    StartItemUseOn = 28,
    StopItemUseOn = 29,
}

/// One inventory action inside a Bedrock `InventoryTransaction` (`0x1E`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockInventoryAction {
    /// `0` = Container, `2` = World (e.g. Q-drop), `3` = Creative, `99999` = TODO.
    pub source_type: u32,
    pub window_id: i32,
    pub source_flags: u32,
    pub inventory_slot: u32,
    pub old_item: BedrockItemStack,
    pub new_item: BedrockItemStack,
}

/// Simplified `InventoryTransaction` (`0x1E`) C2S payload.
#[derive(Debug, Clone, PartialEq)]
pub enum BedrockInventoryTx {
    Normal,
    NormalActions {
        legacy_request_id: i32,
        actions: Vec<BedrockInventoryAction>,
    },
    ItemUse {
        action_type: u32,
        block_pos: BedrockBlockPos,
        face: i32,
        hotbar_slot: i32,
        click_pos: Vec3f,
    },
    ItemUseOnEntity {
        entity_runtime_id: u64,
        action_type: u32, // 0 = interact, 1 = attack
        hotbar_slot: i32,
    },
    ItemRelease {
        action_type: u32,
        hotbar_slot: i32,
    },
}

/// Encode a rotational angle in degrees into a Bedrock `ByteFloat` (`0..=255`, wrapping modulo `360°`).
#[inline]
pub fn encode_byte_float(angle_deg: f32) -> u8 {
    ((angle_deg.rem_euclid(360.0) * (256.0 / 360.0)).round() as u16 & 0xFF) as u8
}

// ============================================================================
// Encoders (Server -> Bedrock Client)
// ============================================================================

pub fn encode_network_settings(
    compression_threshold: u16,
    compression_algo: u16,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(16);
    w.write_u16_le(compression_threshold);
    w.write_u16_le(compression_algo);
    w.write_bool(false); // client_throttle_enabled
    w.write_u8(0); // client_throttle_threshold
    w.write_f32_le(0.0); // client_throttle_scalar
    RawBedrockPacket::new(PKT_NETWORK_SETTINGS, w.into_bytes())
}

/// Encode `NetworkSettings` (`0x8F`) for Bedrock `1.26.70+` (`2259+`), appending
/// `sctp_recovery_profile` (`0 = Default`, `1 = Fast`, `2 = Balanced`).
pub fn encode_network_settings_v2259(
    compression_threshold: u16,
    compression_algo: u16,
    sctp_recovery_profile: u8,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(17);
    w.write_u16_le(compression_threshold);
    w.write_u16_le(compression_algo);
    w.write_bool(false); // client_throttle_enabled
    w.write_u8(0); // client_throttle_threshold
    w.write_f32_le(0.0); // client_throttle_scalar
    w.write_u8(sctp_recovery_profile);
    RawBedrockPacket::new(PKT_NETWORK_SETTINGS, w.into_bytes())
}

/// Encode Bedrock `1.26.70+` (`2259+`) `Chat` (`0x169`) packet (`IDChat = 361`).
pub fn encode_chat_v2259(
    key_id: &str,
    sender_id: &str,
    message_id: &str,
    scan_text: &str,
    redacted_text: &str,
    author_name: &str,
    signature: &str,
) -> RawBedrockPacket {
    let cap = key_id.len()
        + sender_id.len()
        + message_id.len()
        + scan_text.len()
        + redacted_text.len()
        + author_name.len()
        + signature.len()
        + 16;
    let mut w = BedrockWriter::with_capacity(cap);
    w.write_string(key_id);
    w.write_string(sender_id);
    w.write_string(message_id);
    w.write_string(scan_text);
    w.write_string(redacted_text);
    w.write_string(author_name);
    w.write_string(signature);
    RawBedrockPacket::new(PKT_CHAT, w.into_bytes())
}

/// Decode Bedrock `1.26.70+` (`2259+`) `Chat` (`0x169`) packet, returning `(author_name, scan_text)`.
pub fn decode_chat_v2259(body: &[u8]) -> IoResult<(String, String)> {
    let mut r = BedrockReader::new(body);
    let _key_id = r.read_string(256)?;
    let _sender_id = r.read_string(256)?;
    let _message_id = r.read_string(256)?;
    let scan_text = r.read_string(4096)?;
    let _redacted_text = r.read_string(4096)?;
    let author_name = r.read_string(256)?;
    let _signature = r.read_string(4096)?;
    Ok((author_name, scan_text))
}

pub fn encode_play_status(status: PlayStatus) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(4);
    w.write_i32_be(status as i32);
    RawBedrockPacket::new(PKT_PLAY_STATUS, w.into_bytes())
}

pub fn encode_disconnect(reason: &str) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(reason.len() + 16);
    w.write_var_i32(0); // DisconnectFailReason::Unknown
    w.write_var_u32(0); // message_skipped selector = 0 (show disconnect screen)
    w.write_string(reason);
    w.write_string(reason); // filtered_message (1.21.20+)
    RawBedrockPacket::new(PKT_DISCONNECT, w.into_bytes())
}

pub fn encode_resource_packs_info() -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(32);
    w.write_bool(false); // must_accept
    w.write_bool(false); // has_addons
    w.write_bool(false); // has_scripts
    w.write_bool(false); // force_disable_vibrant_visuals
    w.write_uuid(Uuid::nil()); // world_template_uuid
    w.write_string(""); // world_template_version
    w.write_u16_le(0); // resource_pack_count
    RawBedrockPacket::new(PKT_RESOURCE_PACKS_INFO, w.into_bytes())
}

pub fn encode_resource_pack_stack(game_version: &str) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(48);
    w.write_bool(false); // must_accept
    w.write_var_u32(0); // resource_pack_stack count
    w.write_string(game_version);
    w.write_u32_le(0); // experiments count
    w.write_bool(false); // experiments_previously_toggled
    w.write_bool(false); // has_editor_packs
    RawBedrockPacket::new(PKT_RESOURCE_PACK_STACK, w.into_bytes())
}

pub fn encode_start_game(p: &StartGameParams) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(512);
    w.write_var_i64(p.entity_unique_id);
    w.write_var_u64(p.entity_runtime_id);
    w.write_var_i32(p.player_gamemode);
    w.write_vec3f(p.player_position);
    w.write_f32_le(p.pitch);
    w.write_f32_le(p.yaw);

    // LevelSettings
    w.write_u64_le(p.seed);
    w.write_i16_le(0); // spawn_biome_type
    w.write_string("plains"); // user_defined_biome_name
    w.write_var_i32(p.dimension);
    w.write_var_i32(p.generator);
    w.write_var_i32(p.world_gamemode);
    w.write_bool(false); // hardcore
    w.write_var_i32(p.difficulty);
    w.write_u_block_pos(p.spawn_pos);
    w.write_bool(true); // achievements_disabled
    w.write_var_i32(0); // editor_world_type
    w.write_bool(false); // created_in_editor
    w.write_bool(false); // exported_from_editor
    w.write_var_i32(-1); // day_cycle_stop_time (-1 = unlocked normal day/night cycle)
    w.write_var_i32(0); // edu_edition_offer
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
    w.write_var_i32(1); // default_player_permission = Member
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
    w.write_string(&p.game_version);
    w.write_i32_le(16); // limited_world_width
    w.write_i32_le(16); // limited_world_depth
    w.write_bool(false); // new_nether
    w.write_string(""); // edu_shared_uri button
    w.write_string(""); // edu_shared_uri link
    w.write_bool(false); // force_experimental_gameplay
    w.write_u8(0); // chat_restriction_level
    w.write_bool(false); // disable_player_interactions
    w.write_string(""); // server_id
    w.write_string(""); // world_id
    w.write_string(""); // scenario_id
    w.write_string(""); // owner_id

    // Continue StartGame
    w.write_string(&p.level_id);
    w.write_string(&p.level_name);
    w.write_string(""); // template_content_identity
    w.write_bool(false); // is_trial
    // PlayerMovementSettings
    w.write_var_i32(40); // rewind_history_size (40 ticks = 2.0 s rewind window)
    w.write_bool(true); // server_authoritative_block_breaking
    w.write_i64_le(0); // current_tick
    w.write_var_i32(0); // enchantment_seed
    w.write_var_u32(0); // custom_blocks count
    w.write_string(""); // multiplayer_correlation_id
    w.write_bool(true); // server_authoritative_inventory
    w.write_string(&p.game_version);
    // Empty root NBT property_data
    write_network_nbt_compound(&mut w, "", &Compound::new());
    w.write_u64_le(0); // block_registry_checksum
    w.write_uuid(Uuid::nil()); // world_template_id
    w.write_bool(false); // client_side_generation
    w.write_bool(p.block_network_ids_hashed);
    w.write_bool(false); // server_authoritative_sound

    RawBedrockPacket::new(PKT_START_GAME, w.into_bytes())
}

pub fn encode_biome_definition_list() -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(32);
    // Modern Bedrock 1.21.80+ BiomeDefinitionList (empty definition list + string list)
    w.write_var_u32(0); // biome definitions count
    w.write_var_u32(0); // string table count
    RawBedrockPacket::new(PKT_BIOME_DEFINITION_LIST, w.into_bytes())
}

pub fn encode_creative_content() -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(8);
    w.write_var_u32(0); // groups
    w.write_var_u32(0); // items
    RawBedrockPacket::new(PKT_CREATIVE_CONTENT, w.into_bytes())
}

pub fn encode_item_registry(entries: &[ItemRegistryEntry]) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(entries.len() * 24 + 8);
    w.write_var_u32(entries.len() as u32);
    let empty_nbt = Compound::new();
    for e in entries {
        w.write_string(&e.name);
        w.write_i16_le(e.runtime_id);
        w.write_bool(e.component_based);
        w.write_var_i32(e.version);
        write_network_nbt_compound(&mut w, "", &empty_nbt);
    }
    RawBedrockPacket::new(PKT_ITEM_REGISTRY, w.into_bytes())
}

pub fn encode_level_chunk(
    chunk_x: i32,
    chunk_z: i32,
    dimension: i32,
    sub_chunk_count: u32,
    payload: &[u8],
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(payload.len() + 24);
    w.write_var_i32(chunk_x);
    w.write_var_i32(chunk_z);
    w.write_var_i32(dimension);
    w.write_var_u32(sub_chunk_count);
    w.write_bool(false); // cache_enabled
    w.write_bytes(payload);
    RawBedrockPacket::new(PKT_LEVEL_CHUNK, w.into_bytes())
}

pub fn encode_network_chunk_publisher_update(
    pos: BedrockBlockPos,
    radius_blocks: u32,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(24);
    w.write_s_block_pos(pos);
    w.write_var_u32(radius_blocks);
    w.write_u32_le(0); // saved_chunks count
    RawBedrockPacket::new(PKT_NETWORK_CHUNK_PUBLISHER_UPDATE, w.into_bytes())
}

pub fn encode_chunk_radius_updated(radius: i32) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(8);
    w.write_var_i32(radius);
    RawBedrockPacket::new(PKT_CHUNK_RADIUS_UPDATED, w.into_bytes())
}

pub fn encode_update_block(
    pos: BedrockBlockPos,
    block_runtime_id: u32,
    flags: u32,
    layer: u32,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(24);
    w.write_u_block_pos(pos);
    w.write_var_u32(block_runtime_id);
    w.write_var_u32(flags);
    w.write_var_u32(layer);
    RawBedrockPacket::new(PKT_UPDATE_BLOCK, w.into_bytes())
}

#[allow(clippy::too_many_arguments)]
pub fn encode_move_player(
    runtime_id: u64,
    pos: Vec3f,
    pitch: f32,
    yaw: f32,
    head_yaw: f32,
    mode: MoveMode,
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
    if mode == MoveMode::Teleport {
        w.write_i32_le(0); // teleportation_cause
        w.write_i32_le(0); // source_entity_type
    }
    w.write_var_u64(tick);
    RawBedrockPacket::new(PKT_MOVE_PLAYER, w.into_bytes())
}

#[allow(clippy::too_many_arguments)]
pub fn encode_add_player(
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
    held_item.encode(&mut w);
    w.write_var_i32(0); // game_type
    w.write_var_u32(0); // metadata count
    w.write_var_u32(0); // int properties
    w.write_var_u32(0); // float properties
    // AbilityData (minimal member abilities)
    w.write_i64_le(runtime_id as i64);
    w.write_u8(1); // player_permission = Member
    w.write_u8(0); // command_permission = Normal
    w.write_u8(0); // ability_layers = 0
    w.write_var_u32(0); // entity links
    w.write_string(""); // device_id
    w.write_i32_le(0); // build_platform
    RawBedrockPacket::new(PKT_ADD_PLAYER, w.into_bytes())
}

#[allow(clippy::too_many_arguments)]
pub fn encode_add_actor(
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
    RawBedrockPacket::new(PKT_ADD_ACTOR, w.into_bytes())
}

pub fn encode_remove_actor(unique_id: i64) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(10);
    w.write_var_i64(unique_id);
    RawBedrockPacket::new(PKT_REMOVE_ACTOR, w.into_bytes())
}

pub fn encode_move_actor_absolute(
    runtime_id: u64,
    pos: Vec3f,
    pitch: f32,
    yaw: f32,
    head_yaw: f32,
    on_ground: bool,
    teleport: bool,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(32);
    w.write_var_u64(runtime_id);
    let mut flags = 0u8;
    if on_ground {
        flags |= 0x01;
    }
    if teleport {
        flags |= 0x02;
    }
    w.write_u8(flags);
    w.write_vec3f(pos);
    w.write_u8(encode_byte_float(pitch));
    w.write_u8(encode_byte_float(yaw));
    w.write_u8(encode_byte_float(head_yaw));
    RawBedrockPacket::new(PKT_MOVE_ACTOR_ABSOLUTE, w.into_bytes())
}

pub fn encode_set_actor_motion(runtime_id: u64, vel: Vec3f, tick: u64) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(28);
    w.write_var_u64(runtime_id);
    w.write_vec3f(vel);
    w.write_var_u64(tick);
    RawBedrockPacket::new(PKT_SET_ACTOR_MOTION, w.into_bytes())
}

pub fn encode_update_attributes(
    runtime_id: u64,
    attrs: &[BedrockAttribute],
    tick: u64,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(attrs.len() * 48 + 16);
    w.write_var_u64(runtime_id);
    w.write_var_u32(attrs.len() as u32);
    for a in attrs {
        w.write_f32_le(a.min);
        w.write_f32_le(a.max);
        w.write_f32_le(a.value);
        w.write_f32_le(a.min); // default_min
        w.write_f32_le(a.max); // default_max
        w.write_f32_le(a.default_value);
        w.write_string(&a.name);
        w.write_var_u32(0); // modifiers count
    }
    w.write_var_u64(tick);
    RawBedrockPacket::new(PKT_UPDATE_ATTRIBUTES, w.into_bytes())
}

pub fn encode_animate(action: i32, runtime_id: u64) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(16);
    w.write_var_i32(action);
    w.write_var_u64(runtime_id);
    RawBedrockPacket::new(PKT_ANIMATE, w.into_bytes())
}

pub fn encode_actor_event(runtime_id: u64, event_id: u8, data: i32) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(16);
    w.write_var_u64(runtime_id);
    w.write_u8(event_id);
    w.write_var_i32(data);
    RawBedrockPacket::new(PKT_ACTOR_EVENT, w.into_bytes())
}

pub fn encode_text(text_type: BedrockTextType, source: &str, message: &str) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(source.len() + message.len() + 24);
    w.write_u8(text_type as u8);
    w.write_bool(false); // needs_translation
    match text_type {
        BedrockTextType::Chat | BedrockTextType::Whisper | BedrockTextType::Announcement => {
            w.write_string(source);
            w.write_string(message);
        }
        BedrockTextType::Translation | BedrockTextType::Popup | BedrockTextType::JukeboxPopup => {
            w.write_string(message);
            w.write_var_u32(0); // parameters
        }
        _ => {
            w.write_string(message);
        }
    }
    w.write_string(""); // xuid
    w.write_string(""); // platform_chat_id
    w.write_string(""); // filtered_message
    RawBedrockPacket::new(PKT_TEXT, w.into_bytes())
}

pub fn encode_set_time(time: i32) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(8);
    w.write_var_i32(time);
    RawBedrockPacket::new(PKT_SET_TIME, w.into_bytes())
}

pub fn encode_set_difficulty(difficulty: u32) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(8);
    w.write_var_u32(difficulty);
    RawBedrockPacket::new(PKT_SET_DIFFICULTY, w.into_bytes())
}

pub fn encode_set_player_game_type(gamemode: i32) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(8);
    w.write_var_i32(gamemode);
    RawBedrockPacket::new(PKT_SET_PLAYER_GAME_TYPE, w.into_bytes())
}

pub fn encode_change_dimension(dimension: i32, pos: Vec3f, respawn: bool) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(24);
    w.write_var_i32(dimension);
    w.write_vec3f(pos);
    w.write_bool(respawn);
    w.write_bool(false); // has_loading_screen_id
    RawBedrockPacket::new(PKT_CHANGE_DIMENSION, w.into_bytes())
}

pub fn encode_set_title(
    title_type: i32,
    text: &str,
    fade_in: i32,
    stay: i32,
    fade_out: i32,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(text.len() + 32);
    w.write_var_i32(title_type);
    w.write_string(text);
    w.write_var_i32(fade_in);
    w.write_var_i32(stay);
    w.write_var_i32(fade_out);
    w.write_string(""); // xuid
    w.write_string(""); // platform_online_id
    w.write_string(""); // filtered_title
    RawBedrockPacket::new(PKT_SET_TITLE, w.into_bytes())
}

pub fn encode_set_display_objective(
    display_slot: &str,
    objective_name: &str,
    display_name: &str,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(64);
    w.write_string(display_slot);
    w.write_string(objective_name);
    w.write_string(display_name);
    w.write_string("dummy");
    w.write_var_i32(1); // descending
    RawBedrockPacket::new(PKT_SET_DISPLAY_OBJECTIVE, w.into_bytes())
}

pub fn encode_remove_objective(objective_name: &str) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(objective_name.len() + 4);
    w.write_string(objective_name);
    RawBedrockPacket::new(PKT_REMOVE_OBJECTIVE, w.into_bytes())
}

pub fn encode_set_score(remove: bool, entries: &[ScoreEntry]) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(entries.len() * 32 + 8);
    w.write_u8(if remove { 1 } else { 0 });
    w.write_var_u32(entries.len() as u32);
    for e in entries {
        w.write_var_i64(e.scoreboard_id);
        w.write_string(&e.objective_name);
        w.write_i32_le(e.score);
        if !remove {
            w.write_u8(3); // FakePlayer
            w.write_string(&e.custom_name);
        }
    }
    RawBedrockPacket::new(PKT_SET_SCORE, w.into_bytes())
}

pub fn encode_boss_event_show(
    boss_id: i64,
    title: &str,
    health_pct: f32,
    color: u32,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(title.len() + 40);
    w.write_var_i64(boss_id);
    w.write_var_u32(0); // Show
    w.write_string(title);
    w.write_string(title); // filtered_name
    w.write_f32_le(health_pct);
    w.write_i16_le(0); // darken_screen
    w.write_var_u32(color);
    w.write_var_u32(0); // overlay
    RawBedrockPacket::new(PKT_BOSS_EVENT, w.into_bytes())
}

pub fn encode_boss_event_remove(boss_id: i64) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(16);
    w.write_var_i64(boss_id);
    w.write_var_u32(2); // Hide
    RawBedrockPacket::new(PKT_BOSS_EVENT, w.into_bytes())
}

pub fn encode_inventory_content(window_id: u32, items: &[BedrockItemStack]) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(items.len() * 12 + 16);
    w.write_var_u32(window_id);
    w.write_var_u32(items.len() as u32);
    for item in items {
        item.encode(&mut w);
    }
    // Dynamic container size / storage item (1.21.30+)
    w.write_var_u32(0); // container_name_id
    BedrockItemStack::air().encode(&mut w);
    RawBedrockPacket::new(PKT_INVENTORY_CONTENT, w.into_bytes())
}

pub fn encode_inventory_slot(
    window_id: u32,
    slot: u32,
    item: &BedrockItemStack,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(32);
    w.write_var_u32(window_id);
    w.write_var_u32(slot);
    w.write_var_u32(0); // container_name_id
    BedrockItemStack::air().encode(&mut w); // storage_item
    item.encode(&mut w);
    RawBedrockPacket::new(PKT_INVENTORY_SLOT, w.into_bytes())
}

pub fn encode_mob_equipment_window(
    runtime_id: u64,
    item: &BedrockItemStack,
    inventory_slot: u8,
    hotbar_slot: u8,
    window_id: u8,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(32);
    w.write_var_u64(runtime_id);
    item.encode(&mut w);
    w.write_u8(inventory_slot);
    w.write_u8(hotbar_slot);
    w.write_u8(window_id);
    RawBedrockPacket::new(PKT_MOB_EQUIPMENT, w.into_bytes())
}

pub fn encode_mob_equipment(
    runtime_id: u64,
    item: &BedrockItemStack,
    inventory_slot: u8,
    hotbar_slot: u8,
) -> RawBedrockPacket {
    encode_mob_equipment_window(runtime_id, item, inventory_slot, hotbar_slot, 0)
}

pub fn encode_play_sound(
    sound_name: &str,
    pos: Vec3f,
    volume: f32,
    pitch: f32,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(sound_name.len() + 32);
    w.write_string(sound_name);
    // PlaySound coordinates are multiplied by 8 as block coords.
    w.write_u_block_pos(BedrockBlockPos::new(
        (pos.x * 8.0) as i32,
        (pos.y * 8.0) as i32,
        (pos.z * 8.0) as i32,
    ));
    w.write_f32_le(volume);
    w.write_f32_le(pitch);
    RawBedrockPacket::new(PKT_PLAY_SOUND, w.into_bytes())
}

pub fn encode_modal_form_request(form_id: u32, form_json: &str) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(form_json.len() + 8);
    w.write_var_u32(form_id);
    w.write_string(form_json);
    RawBedrockPacket::new(PKT_MODAL_FORM_REQUEST, w.into_bytes())
}

pub fn encode_transfer(address: &str, port: u16) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(address.len() + 8);
    w.write_string(address);
    w.write_u16_le(port);
    w.write_bool(false); // reload_world
    RawBedrockPacket::new(PKT_TRANSFER, w.into_bytes())
}

// ============================================================================
// Decoders (Bedrock Client -> Server) & Client Test Encoders
// ============================================================================

pub fn decode_request_network_settings(body: &[u8]) -> IoResult<i32> {
    let mut r = BedrockReader::new(body);
    r.read_i32_be()
}

pub fn encode_request_network_settings(protocol_version: i32) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(4);
    w.write_i32_be(protocol_version);
    RawBedrockPacket::new(PKT_REQUEST_NETWORK_SETTINGS, w.into_bytes())
}

/// Decoded `Login` (`0x01`) packet: protocol version + raw connection request payload.
#[derive(Debug, Clone)]
pub struct LoginPacketData {
    pub protocol_version: i32,
    pub chain_json: String,
    pub client_data_jwt: String,
}

pub fn decode_login(body: &[u8]) -> IoResult<LoginPacketData> {
    const MAX_LOGIN_PAYLOAD: usize = 8 * 1024 * 1024;
    const MAX_CHAIN_JSON: usize = 1024 * 1024;
    const MAX_CLIENT_DATA_JWT: usize = 8 * 1024 * 1024;

    let mut r = BedrockReader::new(body);
    let protocol_version = r.read_i32_be()?;
    let payload = r.read_bytes(MAX_LOGIN_PAYLOAD)?;
    let mut pr = BedrockReader::new(payload);
    let chain_len = pr.read_u32_le()? as usize;
    if chain_len > MAX_CHAIN_JSON {
        return Err(BedrockIoError::LengthLimit(chain_len, MAX_CHAIN_JSON));
    }
    let chain_bytes = pr.read_exact(chain_len)?;
    let chain_json = std::str::from_utf8(chain_bytes)
        .map_err(|_| BedrockIoError::InvalidUtf8)?
        .to_owned();
    let cd_len = pr.read_u32_le()? as usize;
    if cd_len > MAX_CLIENT_DATA_JWT {
        return Err(BedrockIoError::LengthLimit(cd_len, MAX_CLIENT_DATA_JWT));
    }
    let cd_bytes = pr.read_exact(cd_len)?;
    let client_data_jwt = std::str::from_utf8(cd_bytes)
        .map_err(|_| BedrockIoError::InvalidUtf8)?
        .to_owned();
    Ok(LoginPacketData {
        protocol_version,
        chain_json,
        client_data_jwt,
    })
}

pub fn encode_login(
    protocol_version: i32,
    chain_json: &str,
    client_data_jwt: &str,
) -> RawBedrockPacket {
    let mut inner = BedrockWriter::with_capacity(chain_json.len() + client_data_jwt.len() + 16);
    inner.write_u32_le(chain_json.len() as u32);
    inner.write_raw(chain_json.as_bytes());
    inner.write_u32_le(client_data_jwt.len() as u32);
    inner.write_raw(client_data_jwt.as_bytes());
    let mut w = BedrockWriter::with_capacity(inner.as_slice().len() + 12);
    w.write_i32_be(protocol_version);
    w.write_bytes(inner.as_slice());
    RawBedrockPacket::new(PKT_LOGIN, w.into_bytes())
}

pub fn decode_resource_pack_client_response(
    body: &[u8],
) -> IoResult<ResourcePackResponseStatus> {
    let mut r = BedrockReader::new(body);
    let st = r.read_u8()?;
    ResourcePackResponseStatus::from_u8(st)
        .ok_or(BedrockIoError::Invalid("unknown resource pack response status"))
}

/// Protocol `2225` (BDS `1.26.66.1`) `ResourcePackClientResponse` (`0x08`):
/// `Response` is 0-indexed `VarUInt32` (`0=cancel`, `1=downloading`, `2=downloadingfinished`,
/// `3=resourcepackstackfinished`) followed by the enum name string.
pub fn decode_resource_pack_client_response_v2225(
    body: &[u8],
) -> IoResult<ResourcePackResponseStatus> {
    let mut r = BedrockReader::new(body);
    let st = r.read_var_u32()?;
    let _name = r.read_string(64).ok();
    match st {
        0 => Ok(ResourcePackResponseStatus::Refused),
        1 => Ok(ResourcePackResponseStatus::SendPacks),
        2 => Ok(ResourcePackResponseStatus::HaveAllPacks),
        3 => Ok(ResourcePackResponseStatus::Completed),
        _ => Err(BedrockIoError::Invalid(
            "unknown v2225 resource pack response status",
        )),
    }
}

pub fn encode_resource_pack_client_response(
    status: ResourcePackResponseStatus,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(4);
    w.write_u8(status as u8);
    w.write_u16_le(0); // pack_ids count
    RawBedrockPacket::new(PKT_RESOURCE_PACK_CLIENT_RESPONSE, w.into_bytes())
}

pub fn encode_resource_pack_client_response_v2225(
    status: ResourcePackResponseStatus,
) -> RawBedrockPacket {
    let (id, name) = match status {
        ResourcePackResponseStatus::Refused => (0u32, "cancel"),
        ResourcePackResponseStatus::SendPacks => (1u32, "downloading"),
        ResourcePackResponseStatus::HaveAllPacks => (2u32, "downloadingfinished"),
        ResourcePackResponseStatus::Completed => (3u32, "resourcepackstackfinished"),
    };
    let mut w = BedrockWriter::with_capacity(32);
    w.write_var_u32(id);
    w.write_string(name);
    if status == ResourcePackResponseStatus::SendPacks {
        w.write_var_u32(0); // packs_to_download
    }
    RawBedrockPacket::new(PKT_RESOURCE_PACK_CLIENT_RESPONSE, w.into_bytes())
}

pub fn decode_player_auth_input(body: &[u8]) -> IoResult<PlayerAuthInputData> {
    let mut r = BedrockReader::new(body);
    let pitch = r.read_f32_le()?;
    let yaw = r.read_f32_le()?;
    let position = r.read_vec3f()?;
    let move_vec = r.read_vec2f()?;
    let head_yaw = r.read_f32_le()?;
    let input_flags = r.read_var_u64()?;
    let input_mode = r.read_var_u32()?;
    let play_mode = r.read_var_u32()?;
    let interaction_model = r.read_var_u32()?;
    let interact_rot = Vec2f {
        x: r.read_f32_le().unwrap_or(0.0),
        y: r.read_f32_le().unwrap_or(0.0),
    };
    let tick = r.read_var_u64().unwrap_or(0);
    let delta = r.read_vec3f().unwrap_or(Vec3f::ZERO);

    let mut item_interaction = None;
    if (input_flags & input_flags::PERFORM_ITEM_INTERACTION) != 0 && r.remaining() > 0 {
        let legacy_req_id = r.read_var_i32()?;
        if legacy_req_id != 0 {
            let count = r.read_var_u32()?;
            for _ in 0..count.min(64) {
                let _cid = r.read_u8()?;
                let _slots = r.read_bytes(256)?;
            }
        }
        let act_count = r.read_var_u32()?;
        for _ in 0..act_count.min(64) {
            let src_type = r.read_var_u32()?;
            match src_type {
                0 | 3 | 99999 => {
                    let _ = r.read_var_i32()?;
                }
                2 => {
                    let _ = r.read_var_u32()?;
                }
                _ => {}
            }
            let _slot = r.read_var_u32()?;
            let _old = BedrockItemStack::decode(&mut r)?;
            let _new = BedrockItemStack::decode(&mut r)?;
        }
        let action_type = r.read_var_u32()?;
        let _trigger_type = r.read_var_u32()?;
        let block_pos = r.read_u_block_pos()?;
        let face = r.read_var_i32()?;
        let hotbar_slot = r.read_var_i32()?;
        let held_item = BedrockItemStack::decode(&mut r)?;
        let player_pos = r.read_vec3f()?;
        let click_pos = r.read_vec3f()?;
        let block_runtime_id = r.read_var_u32()?;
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

    let mut item_stack_request = None;
    if (input_flags & input_flags::PERFORM_ITEM_STACK_REQUEST) != 0 && r.remaining() > 0 {
        item_stack_request = Some(ItemStackRequestEntry::decode(&mut r)?);
    }

    let mut block_actions = Vec::new();
    if (input_flags & input_flags::PERFORM_BLOCK_ACTIONS) != 0 && r.remaining() > 0 {
        let count = r.read_var_i32()?.clamp(0, 64) as usize;
        for _ in 0..count {
            let action_type = r.read_var_i32()?;
            let pos = Some(r.read_s_block_pos()?);
            let face = r.read_var_i32()?;
            block_actions.push(PlayerBlockAction {
                action_type,
                pos,
                face,
            });
        }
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
        input_flags_ext: 0,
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

pub fn encode_player_auth_input(d: &PlayerAuthInputData) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(96);
    w.write_f32_le(d.pitch);
    w.write_f32_le(d.yaw);
    w.write_vec3f(d.position);
    w.write_vec2f(d.move_vec);
    w.write_f32_le(d.head_yaw);
    let mut flags = d.input_flags;
    if d.item_interaction.is_some() {
        flags |= input_flags::PERFORM_ITEM_INTERACTION;
    }
    if d.item_stack_request.is_some() {
        flags |= input_flags::PERFORM_ITEM_STACK_REQUEST;
    }
    if !d.block_actions.is_empty() {
        flags |= input_flags::PERFORM_BLOCK_ACTIONS;
    }
    w.write_var_u64(flags);
    w.write_var_u32(d.input_mode);
    w.write_var_u32(d.play_mode);
    w.write_var_u32(d.interaction_model);
    w.write_vec2f(d.interact_rot);
    w.write_var_u64(d.tick);
    w.write_vec3f(d.delta);
    if let Some(ref ii) = d.item_interaction {
        w.write_var_i32(0); // legacy_req_id
        w.write_var_u32(0); // actions count
        w.write_var_u32(ii.action_type);
        w.write_var_u32(0); // trigger_type
        w.write_u_block_pos(ii.block_pos);
        w.write_var_i32(ii.face);
        w.write_var_i32(ii.hotbar_slot);
        ii.held_item.encode(&mut w);
        w.write_vec3f(ii.player_pos);
        w.write_vec3f(ii.click_pos);
        w.write_var_u32(ii.block_runtime_id);
    }
    if let Some(ref req) = d.item_stack_request {
        req.encode(&mut w);
    }
    if !d.block_actions.is_empty() {
        w.write_var_i32(d.block_actions.len() as i32);
        for ba in &d.block_actions {
            w.write_var_i32(ba.action_type);
            if let Some(pos) = ba.pos {
                w.write_s_block_pos(pos);
                w.write_var_i32(ba.face);
            }
        }
    }
    w.write_vec2f(d.analog_move_vec);
    w.write_vec3f(d.camera_orientation);
    w.write_vec2f(d.raw_move_vec);
    RawBedrockPacket::new(PKT_PLAYER_AUTH_INPUT, w.into_bytes())
}

pub fn decode_text(body: &[u8]) -> IoResult<(BedrockTextType, String, String)> {
    let mut r = BedrockReader::new(body);
    let t = BedrockTextType::from_u8(r.read_u8()?);
    let _needs_translation = r.read_bool()?;
    let (source, message) = match t {
        BedrockTextType::Chat | BedrockTextType::Whisper | BedrockTextType::Announcement => {
            let src = r.read_string(256)?;
            let msg = r.read_string(4096)?;
            (src, msg)
        }
        _ => (String::new(), r.read_string(4096)?),
    };
    Ok((t, source, message))
}

pub fn decode_command_request(body: &[u8]) -> IoResult<String> {
    let mut r = BedrockReader::new(body);
    r.read_string(2048)
}

pub fn encode_command_request(command: &str) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(command.len() + 32);
    w.write_string(command);
    w.write_var_u32(0); // origin = Player
    w.write_uuid(Uuid::nil());
    w.write_string(""); // request_id
    w.write_bool(false); // internal
    w.write_var_i32(0); // version
    RawBedrockPacket::new(PKT_COMMAND_REQUEST, w.into_bytes())
}

pub fn decode_request_chunk_radius(body: &[u8]) -> IoResult<i32> {
    let mut r = BedrockReader::new(body);
    r.read_var_i32()
}

/// Encode `RiderJump` / `PassengerJump` (`0x14`) carrying the mount jump strength (`0..=100`).
pub fn encode_rider_jump(jump_strength: i32) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(5);
    w.write_var_i32(jump_strength);
    RawBedrockPacket::new(PKT_RIDER_JUMP, w.into_bytes())
}

/// Decode `RiderJump` / `PassengerJump` (`0x14`) -> `jump_strength`.
pub fn decode_rider_jump(body: &[u8]) -> IoResult<i32> {
    let mut r = BedrockReader::new(body);
    r.read_var_i32()
}

pub fn decode_player_action(body: &[u8]) -> IoResult<(u64, i32, BedrockBlockPos, i32)> {
    let mut r = BedrockReader::new(body);
    let runtime_id = r.read_var_u64()?;
    let action = r.read_var_i32()?;
    let pos = r.read_u_block_pos()?;
    let _result_pos = r.read_u_block_pos().unwrap_or(pos);
    let face = r.read_var_i32().unwrap_or(0);
    Ok((runtime_id, action, pos, face))
}

pub fn decode_mob_equipment_hotbar(body: &[u8]) -> IoResult<u8> {
    let mut r = BedrockReader::new(body);
    let _runtime_id = r.read_var_u64()?;
    let _item = BedrockItemStack::decode(&mut r)?;
    let _inv_slot = r.read_u8()?;
    let hotbar_slot = r.read_u8()?;
    Ok(hotbar_slot)
}

pub fn decode_inventory_transaction(body: &[u8]) -> IoResult<BedrockInventoryTx> {
    let mut r = BedrockReader::new(body);
    let legacy_req_id = r.read_var_i32()?;
    if legacy_req_id != 0 {
        let count = r.read_var_u32()?;
        for _ in 0..count.min(64) {
            let _cid = r.read_u8()?;
            let _slots = r.read_bytes(256)?;
        }
    }
    let tx_type = r.read_var_u32()?;
    let action_count = r.read_var_u32()?.min(128) as usize;
    let mut actions = Vec::with_capacity(action_count);
    for _ in 0..action_count {
        let source_type = r.read_var_u32()?;
        let mut window_id = 0i32;
        let mut source_flags = 0u32;
        match source_type {
            0 => {
                window_id = r.read_var_i32()?;
            }
            2 => {
                source_flags = r.read_var_u32()?;
            }
            3 | 99999 => {
                window_id = r.read_var_i32()?;
            }
            _ => {}
        }
        let inventory_slot = r.read_var_u32()?;
        let old_item = BedrockItemStack::decode(&mut r)?;
        let new_item = BedrockItemStack::decode(&mut r)?;
        actions.push(BedrockInventoryAction {
            source_type,
            window_id,
            source_flags,
            inventory_slot,
            old_item,
            new_item,
        });
    }

    match tx_type {
        2 => {
            // ItemUse
            let action_type = r.read_var_u32()?;
            let _trigger_type = r.read_var_u32().unwrap_or(0);
            let block_pos = r.read_u_block_pos()?;
            let face = r.read_var_i32()?;
            let hotbar_slot = r.read_var_i32()?;
            let _held = BedrockItemStack::decode(&mut r)?;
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
            // ItemUseOnEntity
            let entity_runtime_id = r.read_var_u64()?;
            let action_type = r.read_var_u32()?;
            let hotbar_slot = r.read_var_i32()?;
            Ok(BedrockInventoryTx::ItemUseOnEntity {
                entity_runtime_id,
                action_type,
                hotbar_slot,
            })
        }
        4 => {
            // ItemRelease
            let action_type = r.read_var_u32()?;
            let hotbar_slot = r.read_var_i32()?;
            Ok(BedrockInventoryTx::ItemRelease {
                action_type,
                hotbar_slot,
            })
        }
        0 if !actions.is_empty() => Ok(BedrockInventoryTx::NormalActions {
            legacy_request_id: legacy_req_id,
            actions,
        }),
        _ => Ok(BedrockInventoryTx::Normal),
    }
}

pub fn decode_animate(body: &[u8]) -> IoResult<(u8, u64)> {
    let mut r = BedrockReader::new(body);
    let action = r.read_var_i32()? as u8;
    let runtime_id = r.read_var_u64()?;
    Ok((action, runtime_id))
}

pub fn decode_container_close(body: &[u8]) -> IoResult<u8> {
    let mut r = BedrockReader::new(body);
    r.read_u8()
}

/// Decode full `ContainerClose` (`0x2F`): `(window_id, container_type, server_initiated)`.
pub fn decode_container_close_full(body: &[u8]) -> IoResult<(u8, u8, bool)> {
    let mut r = BedrockReader::new(body);
    let win = r.read_u8()?;
    let ctype = if r.remaining() > 0 { r.read_u8()? } else { 0xFF };
    let server_side = if r.remaining() > 0 { r.read_bool()? } else { false };
    Ok((win, ctype, server_side))
}

/// Encode `UpdatePlayerGameType` (`0x97`, ID 151) stamped with `PlayerInputTick` for movement rewind.
pub fn encode_update_player_game_type(
    game_type: i32,
    player_unique_id: i64,
    tick: u64,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(24);
    w.write_var_i32(game_type);
    w.write_var_i64(player_unique_id);
    w.write_var_u64(tick);
    RawBedrockPacket::new(PKT_UPDATE_PLAYER_GAME_TYPE, w.into_bytes())
}

/// Decoded `ClientMovementPredictionSync` (`0x142`, ID 322) diagnostic snapshot sent by retail
/// Bedrock clients after movement corrections so server logs can pinpoint attribute/bbox/flag drift.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientMovementPredictionSyncData {
    pub actor_flags_low: u64,
    pub actor_flags_high: u64,
    pub bounding_box_scale: f32,
    pub bounding_box_width: f32,
    pub bounding_box_height: f32,
    pub movement_speed: f32,
    pub underwater_movement_speed: f32,
    pub lava_movement_speed: f32,
    pub jump_strength: f32,
    pub health: f32,
    pub hunger: f32,
    pub friction_modifier: f32,
    pub bounciness: f32,
    pub air_drag_modifier: f32,
    pub entity_unique_id: i64,
    pub flying: bool,
}

/// Decode `ClientMovementPredictionSync` (`0x142`, ID 322).
pub fn decode_client_movement_prediction_sync(
    body: &[u8],
) -> IoResult<ClientMovementPredictionSyncData> {
    let mut r = BedrockReader::new(body);
    // Bitset wire encoding: unsigned LEB128 (7 bits/byte with 0x80 continuation), up to ~128+ bits.
    let mut low = 0u64;
    let mut high = 0u64;
    let mut shift = 0u32;
    for _ in 0..24 {
        let b = r.read_u8()?;
        let chunk = u64::from(b & 0x7F);
        if shift < 64 {
            low |= chunk << shift;
            if shift + 7 > 64 {
                high |= chunk >> (64 - shift);
            }
        } else if shift < 128 {
            high |= chunk << (shift - 64);
        }
        shift += 7;
        if (b & 0x80) == 0 {
            break;
        }
    }
    Ok(ClientMovementPredictionSyncData {
        actor_flags_low: low,
        actor_flags_high: high,
        bounding_box_scale: r.read_f32_le()?,
        bounding_box_width: r.read_f32_le()?,
        bounding_box_height: r.read_f32_le()?,
        movement_speed: r.read_f32_le()?,
        underwater_movement_speed: r.read_f32_le()?,
        lava_movement_speed: r.read_f32_le()?,
        jump_strength: r.read_f32_le()?,
        health: r.read_f32_le()?,
        hunger: r.read_f32_le()?,
        friction_modifier: r.read_f32_le()?,
        bounciness: r.read_f32_le()?,
        air_drag_modifier: r.read_f32_le()?,
        entity_unique_id: r.read_var_i64()?,
        flying: r.read_bool()?,
    })
}

#[cfg(test)]
mod legacy_tests {
    use super::*;

    #[test]
    fn legacy_player_auth_input_reads_pos_and_face_for_stop_and_continue_break() {
        let mut w = BedrockWriter::default();
        w.write_f32_le(0.0); // pitch
        w.write_f32_le(0.0); // yaw
        w.write_vec3f(Vec3f::new(1.0, 64.0, 2.0));
        w.write_vec2f(Vec2f::default());
        w.write_f32_le(0.0); // head_yaw
        w.write_var_u64(input_flags::PERFORM_BLOCK_ACTIONS);
        w.write_var_u32(1); // input_mode
        w.write_var_u32(0); // play_mode
        w.write_var_u32(0); // interaction_model
        w.write_vec2f(Vec2f::default()); // interact_rot
        w.write_var_u64(10); // tick
        w.write_vec3f(Vec3f::ZERO);
        // 2 block actions: StopBreak(2) and ContinueDestroyBlock(27)
        w.write_var_i32(2);
        w.write_var_i32(BedrockPlayerActionType::StopBreak as i32);
        w.write_s_block_pos(BedrockBlockPos::new(10, 65, -3));
        w.write_var_i32(1);
        w.write_var_i32(BedrockPlayerActionType::ContinueDestroyBlock as i32);
        w.write_s_block_pos(BedrockBlockPos::new(11, 66, -4));
        w.write_var_i32(4);

        let parsed = decode_player_auth_input(&w.into_bytes()).expect("decode legacy auth input");
        assert_eq!(parsed.block_actions.len(), 2);
        assert_eq!(parsed.block_actions[0].action_type, BedrockPlayerActionType::StopBreak as i32);
        assert_eq!(parsed.block_actions[0].pos, Some(BedrockBlockPos::new(10, 65, -3)));
        assert_eq!(parsed.block_actions[0].face, 1);
        assert_eq!(
            parsed.block_actions[1].action_type,
            BedrockPlayerActionType::ContinueDestroyBlock as i32
        );
        assert_eq!(parsed.block_actions[1].pos, Some(BedrockBlockPos::new(11, 66, -4)));
        assert_eq!(parsed.block_actions[1].face, 4);
    }

    #[test]
    fn legacy_inventory_transaction_collects_normal_actions() {
        let mut w = BedrockWriter::default();
        w.write_var_i32(77); // legacy_req_id != 0
        w.write_var_u32(0); // changed slots count
        w.write_var_u32(0); // tx_type = Normal
        w.write_var_u32(1); // action_count = 1
        w.write_var_u32(2); // source_type = World (Q-drop)
        w.write_var_u32(0); // source_flags
        w.write_var_u32(0); // slot
        BedrockItemStack::air().encode(&mut w);
        BedrockItemStack {
            network_id: 1,
            count: 3,
            metadata: 0,
            block_runtime_id: 0,
            extra_data: Vec::new(),
        }
        .encode(&mut w);

        match decode_inventory_transaction(&w.into_bytes()).expect("decode legacy tx") {
            BedrockInventoryTx::NormalActions {
                legacy_request_id,
                actions,
            } => {
                assert_eq!(legacy_request_id, 77);
                assert_eq!(actions.len(), 1);
                assert_eq!(actions[0].source_type, 2);
                assert_eq!(actions[0].new_item.network_id, 1);
                assert_eq!(actions[0].new_item.count, 3);
            }
            other => panic!("expected NormalActions, got {other:?}"),
        }
    }
}
