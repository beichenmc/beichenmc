//! Bedrock Edition entity, player-list (with full `BedrockSkin`), actor metadata (`SetActorData`),
//! abilities, effects, links, and respawn packets.

use mc_nbt::Compound;
use uuid::Uuid;

use crate::auth::BedrockSkin;
use crate::proto::batch::RawBedrockPacket;
use crate::proto::io::{BedrockBlockPos, BedrockIoError, BedrockReader, BedrockWriter, IoResult, Vec3f};
use crate::proto::nbt::{read_network_nbt_compound, write_network_nbt_compound};
use crate::proto::packets::{
    BedrockItemStack, PKT_ADD_ITEM_ACTOR, PKT_MOB_EFFECT, PKT_MOVE_ACTOR_DELTA, PKT_PLAYER_LIST,
    PKT_PLAYER_SKIN, PKT_RESPAWN, PKT_SET_ACTOR_DATA, PKT_SET_ENTITY_LINK, PKT_TAKE_ITEM_ACTOR,
    PKT_UPDATE_ABILITIES,
};

// ============================================================================
// PlayerList (0x3F) with full BedrockSkin
// ============================================================================

/// One entry in `PlayerList` (`0x3F`) Add action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerListAddEntry {
    pub uuid: Uuid,
    pub entity_unique_id: i64,
    pub username: String,
    pub xuid: String,
    pub platform_chat_id: String,
    pub build_platform: i32,
    pub skin: BedrockSkin,
    pub is_teacher: bool,
    pub is_host: bool,
    pub is_sub_client: bool,
    pub color: u32,
}

/// Encode `Skin` matching BDS `1.26.66.1` (protocol `2225`):
/// `PlayFabID` lives on `PlayerListEntry` instead of `Skin`, `ArmSize` is `u8` (`0`=slim, `1`=wide),
/// `SkinColour` is big-endian ARGB `u32`, slices use `VarUInt32` counts, and trailing `Trusted` +
/// `ProfileHash` strings follow `OverrideAppearance`.
pub(crate) fn write_skin_bytes_v2225(w: &mut BedrockWriter, skin: &BedrockSkin) {
    let fallback;
    let skin = if skin.skin_image_width == 0
        || skin.skin_image_height == 0
        || (skin.skin_image_width as usize)
            .saturating_mul(skin.skin_image_height as usize)
            .saturating_mul(4)
            != skin.skin_data.len()
    {
        fallback = BedrockSkin::default_steve();
        &fallback
    } else {
        skin
    };
    let (cape_w, cape_h, cape_data): (u32, u32, &[u8]) = if (skin.cape_image_width as usize)
        .saturating_mul(skin.cape_image_height as usize)
        .saturating_mul(4)
        == skin.cape_data.len()
    {
        (skin.cape_image_width, skin.cape_image_height, &skin.cape_data)
    } else {
        (0, 0, &[])
    };

    let resource_patch: &str = if skin.skin_resource_patch.trim_start().starts_with('{')
        && serde_json::from_str::<serde_json::Value>(&skin.skin_resource_patch).is_ok()
    {
        &skin.skin_resource_patch
    } else if skin.arm_size.eq_ignore_ascii_case("slim") {
        r#"{"geometry":{"default":"geometry.humanoid.customSlim"}}"#
    } else {
        r#"{"geometry":{"default":"geometry.humanoid.custom"}}"#
    };
    let geometry_data: &str = if skin.skin_geometry_data.trim_start().starts_with('{')
        && serde_json::from_str::<serde_json::Value>(&skin.skin_geometry_data).is_ok()
    {
        &skin.skin_geometry_data
    } else {
        "{}"
    };
    let geometry_version: &str = if skin.skin_geometry_version.is_empty() {
        "0.0.0"
    } else {
        &skin.skin_geometry_version
    };

    let skin_id: &str = if skin.skin_id.is_empty() {
        "Standard_Steve"
    } else {
        &skin.skin_id
    };
    w.write_string(skin_id);
    w.write_string(resource_patch);
    w.write_u32_le(skin.skin_image_width);
    w.write_u32_le(skin.skin_image_height);
    w.write_bytes(&skin.skin_data);
    w.write_var_u32(0); // animations count
    w.write_u32_le(cape_w);
    w.write_u32_le(cape_h);
    w.write_bytes(cape_data);
    w.write_string(geometry_data);
    w.write_string(geometry_version);
    w.write_string(&skin.skin_animation_data);
    w.write_string(if cape_data.is_empty() { "" } else { &skin.cape_id });
    w.write_string(skin_id); // full_id
    let arm_size_byte: u8 = if skin.arm_size.eq_ignore_ascii_case("slim") {
        0
    } else {
        1
    };
    w.write_u8(arm_size_byte);
    w.write_raw(&0xFFFF_FFFFu32.to_be_bytes()); // skin_colour (non-null BEARGB)
    w.write_var_u32(0); // persona_pieces count
    w.write_var_u32(0); // piece_tint_colours count
    w.write_bool(false); // premium_skin
    w.write_bool(false); // persona_skin (must be false when persona_pieces == 0)
    w.write_bool(skin.cape_on_classic_skin && !cape_data.is_empty());
    w.write_bool(true); // primary_user
    w.write_bool(false); // override_appearance
    w.write_string("true"); // trusted (lowercase matches BDS 1.26.66.1)
    w.write_string(""); // profile_hash
}

/// Encode `PlayerSkin` (`0x5D`) for legacy `944` clients.
pub fn encode_player_skin(uuid: Uuid, skin: &BedrockSkin) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(skin.skin_data.len() + 256);
    w.write_uuid(uuid);
    write_skin(&mut w, skin);
    w.write_string(""); // new_skin_name
    w.write_string(""); // old_skin_name
    w.write_bool(true); // trusted_skin
    RawBedrockPacket::new(PKT_PLAYER_SKIN, w.into_bytes())
}

/// Encode `PlayerSkin` (`0x5D`) for BDS `2225+` clients (`UUID | Skin | NewSkinName | OldSkinName`).
pub fn encode_player_skin_v2225(uuid: Uuid, skin: &BedrockSkin) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(skin.skin_data.len() + 256);
    w.write_uuid(uuid);
    write_skin_bytes_v2225(&mut w, skin);
    w.write_string(""); // new_skin_name
    w.write_string(""); // old_skin_name
    RawBedrockPacket::new(PKT_PLAYER_SKIN, w.into_bytes())
}

fn write_skin(w: &mut BedrockWriter, skin: &BedrockSkin) {
    w.write_string(&skin.skin_id);
    w.write_string(&skin.play_fab_id);
    w.write_string(&skin.skin_resource_patch);
    w.write_u32_le(skin.skin_image_width);
    w.write_u32_le(skin.skin_image_height);
    w.write_bytes(&skin.skin_data);
    w.write_u32_le(0); // animations count
    w.write_u32_le(skin.cape_image_width);
    w.write_u32_le(skin.cape_image_height);
    w.write_bytes(&skin.cape_data);
    w.write_string(&skin.skin_geometry_data);
    w.write_string(&skin.skin_geometry_version);
    w.write_string(&skin.skin_animation_data);
    w.write_string(&skin.cape_id);
    w.write_string(&skin.skin_id); // full_id
    w.write_string(&skin.arm_size);
    w.write_string(&skin.skin_color);
    w.write_u32_le(0); // persona_pieces count
    w.write_u32_le(0); // piece_tint_colors count
    w.write_bool(skin.premium_skin);
    w.write_bool(skin.persona_skin);
    w.write_bool(skin.cape_on_classic_skin);
    w.write_bool(true); // primary_user
    w.write_bool(false); // overriding_player_appearance
}

fn read_skin(r: &mut BedrockReader<'_>) -> IoResult<BedrockSkin> {
    let skin_id = r.read_string(512)?;
    let play_fab_id = r.read_string(256)?;
    let skin_resource_patch = r.read_string(65536)?;
    let skin_image_width = r.read_u32_le()?;
    let skin_image_height = r.read_u32_le()?;
    let skin_data = r.read_bytes(1024 * 1024)?.to_vec();
    let anim_count = r.read_u32_le()? as usize;
    for _ in 0..anim_count.min(32) {
        let _w = r.read_u32_le()?;
        let _h = r.read_u32_le()?;
        let _data = r.read_bytes(1024 * 1024)?;
        let _type = r.read_u32_le()?;
        let _frames = r.read_f32_le()?;
        let _expr = r.read_u32_le()?;
    }
    let cape_image_width = r.read_u32_le()?;
    let cape_image_height = r.read_u32_le()?;
    let cape_data = r.read_bytes(512 * 1024)?.to_vec();
    let skin_geometry_data = r.read_string(256 * 1024)?;
    let skin_geometry_version = r.read_string(64)?;
    let skin_animation_data = r.read_string(65536)?;
    let cape_id = r.read_string(256)?;
    let _full_id = r.read_string(512)?;
    let arm_size = r.read_string(64)?;
    let skin_color = r.read_string(64)?;
    let piece_count = r.read_u32_le()? as usize;
    for _ in 0..piece_count.min(64) {
        let _ = r.read_string(256)?;
        let _ = r.read_string(256)?;
        let _ = r.read_string(256)?;
        let _ = r.read_bool()?;
        let _ = r.read_string(256)?;
    }
    let tint_count = r.read_u32_le()? as usize;
    for _ in 0..tint_count.min(64) {
        let _ = r.read_string(256)?;
        let c_cnt = r.read_u32_le()? as usize;
        for _ in 0..c_cnt.min(16) {
            let _ = r.read_string(64)?;
        }
    }
    let premium_skin = r.read_bool()?;
    let persona_skin = r.read_bool()?;
    let cape_on_classic_skin = r.read_bool()?;
    let _primary_user = r.read_bool()?;
    let _overriding = r.read_bool()?;

    Ok(BedrockSkin {
        skin_id,
        play_fab_id,
        skin_resource_patch,
        skin_image_width,
        skin_image_height,
        skin_data,
        cape_id,
        cape_image_width,
        cape_image_height,
        cape_data,
        skin_geometry_data,
        skin_geometry_version,
        skin_animation_data,
        persona_skin,
        premium_skin,
        cape_on_classic_skin,
        arm_size,
        skin_color,
    })
}

/// Encode `PlayerList` (`0x3F`) Add action with full skins and `trusted_skins` trailing array.
pub fn encode_player_list_add(entries: &[PlayerListAddEntry]) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(entries.len() * 512 + 16);
    w.write_u8(0); // Action::Add
    w.write_var_u32(entries.len() as u32);
    for e in entries {
        w.write_uuid(e.uuid);
        w.write_var_i64(e.entity_unique_id);
        w.write_string(&e.username);
        w.write_string(&e.xuid);
        w.write_string(&e.platform_chat_id);
        w.write_i32_le(e.build_platform);
        write_skin(&mut w, &e.skin);
        w.write_bool(e.is_teacher);
        w.write_bool(e.is_host);
        w.write_bool(e.is_sub_client);
        w.write_u32_le(e.color);
    }
    for _ in entries {
        w.write_bool(true); // verified/trusted skin flag
    }
    RawBedrockPacket::new(PKT_PLAYER_LIST, w.into_bytes())
}

/// Encode `PlayerList` (`0x3F`) Remove action.
pub fn encode_player_list_remove(uuids: &[Uuid]) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(uuids.len() * 16 + 8);
    w.write_u8(1); // Action::Remove
    w.write_var_u32(uuids.len() as u32);
    for &u in uuids {
        w.write_uuid(u);
    }
    RawBedrockPacket::new(PKT_PLAYER_LIST, w.into_bytes())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerListAction {
    Add(Vec<PlayerListAddEntry>),
    Remove(Vec<Uuid>),
}

pub fn decode_player_list(body: &[u8]) -> IoResult<PlayerListAction> {
    let mut r = BedrockReader::new(body);
    let action = r.read_u8()?;
    let count = r.read_var_u32()? as usize;
    if count > 512 {
        return Err(BedrockIoError::LengthLimit(count, 512));
    }
    match action {
        0 => {
            let mut entries = Vec::with_capacity(count);
            for _ in 0..count {
                let uuid = r.read_uuid()?;
                let entity_unique_id = r.read_var_i64()?;
                let username = r.read_string(256)?;
                let xuid = r.read_string(64)?;
                let platform_chat_id = r.read_string(128)?;
                let build_platform = r.read_i32_le()?;
                let skin = read_skin(&mut r)?;
                let is_teacher = r.read_bool()?;
                let is_host = r.read_bool()?;
                let is_sub_client = r.read_bool()?;
                let color = r.read_u32_le()?;
                entries.push(PlayerListAddEntry {
                    uuid,
                    entity_unique_id,
                    username,
                    xuid,
                    platform_chat_id,
                    build_platform,
                    skin,
                    is_teacher,
                    is_host,
                    is_sub_client,
                    color,
                });
            }
            for _ in 0..count {
                let _trusted = r.read_bool().unwrap_or(true);
            }
            Ok(PlayerListAction::Add(entries))
        }
        1 => {
            let mut uuids = Vec::with_capacity(count);
            for _ in 0..count {
                uuids.push(r.read_uuid()?);
            }
            Ok(PlayerListAction::Remove(uuids))
        }
        _ => Err(BedrockIoError::Invalid("unknown PlayerList action")),
    }
}

// ============================================================================
// SetActorData (0x27) full entity metadata dictionary + flags u64 / flags2 u64
// ============================================================================

/// Common Bedrock `SetActorData` metadata keys.
pub mod actor_data_key {
    pub const FLAGS: u32 = 0;
    pub const STRUCTURAL_INTEGRITY: u32 = 1;
    pub const VARIANT: u32 = 2;
    pub const COLOR_INDEX: u32 = 3;
    pub const NAMETAG: u32 = 4;
    pub const OWNER_EID: u32 = 5;
    pub const AIR_SUPPLY: u32 = 7;
    pub const POTION_COLOR: u32 = 8;
    pub const SWELL: u32 = 19;
    pub const OLD_SWELL: u32 = 20;
    pub const SWELL_DIRECTION: u32 = 21;
    pub const USING_ITEM: u32 = 25;
    pub const SCALE: u32 = 38;
    pub const AIR_SUPPLY_MAX: u32 = 42;
    pub const BOUNDING_BOX_WIDTH: u32 = 53;
    pub const BOUNDING_BOX_HEIGHT: u32 = 54;
    pub const FUSE_TIME: u32 = 55;
    pub const ALWAYS_SHOW_NAMETAG: u32 = 81;
    pub const SCORE_TAG: u32 = 84;
    pub const FLAGS_EXTENDED: u32 = 92;
    pub const FREEZING_EFFECT_STRENGTH: u32 = 120;
}

/// Common Bedrock entity flag bits (key `0` = low 64 bits, key `92` = high 64 bits).
pub mod actor_flags {
    pub const ON_FIRE: u64 = 1 << 0;
    pub const SNEAKING: u64 = 1 << 1;
    pub const RIDING: u64 = 1 << 2;
    pub const SPRINTING: u64 = 1 << 3;
    pub const USING_ITEM: u64 = 1 << 4;
    pub const INVISIBLE: u64 = 1 << 5;
    pub const POWERED: u64 = 1 << 9;
    pub const IGNITED: u64 = 1 << 10;
    pub const BABY: u64 = 1 << 11;
    pub const CAN_SHOW_NAMETAG: u64 = 1 << 14;
    pub const ALWAYS_SHOW_NAMETAG: u64 = 1 << 15;
    pub const NO_AI: u64 = 1 << 16;
    pub const SILENT: u64 = 1 << 17;
    pub const SITTING: u64 = 1 << 24;
    pub const TAMED: u64 = 1 << 28;
    pub const SHEARED: u64 = 1 << 31;
    pub const GLIDING: u64 = 1 << 32;
    pub const BREATHING: u64 = 1 << 35;
    pub const HAS_COLLISION: u64 = 1 << 48;
    pub const HAS_GRAVITY: u64 = 1 << 49;
    pub const SWIMMING: u64 = 1 << 57;
}

/// Extended Bedrock entity flag bits stored in key `92` (`actor_data_key::FLAGS_EXTENDED`, bits `64..127`).
pub mod actor_flags_ext {
    /// Bit `72` (`EntityDataFlagBlocking`) -> bit `8` in `FLAGS_EXTENDED`.
    pub const BLOCKING: u64 = 1 << 8;
}

#[derive(Debug, Clone, PartialEq)]
pub enum ActorDataValue {
    Byte(i8),
    Short(i16),
    Int(i32),
    Float(f32),
    String(String),
    Compound(Compound),
    BlockPos(BedrockBlockPos),
    Long(i64),
    Vec3f(Vec3f),
}

impl ActorDataValue {
    pub fn encode(&self, w: &mut BedrockWriter) {
        match self {
            Self::Byte(v) => {
                w.write_var_u32(0);
                w.write_i8(*v);
            }
            Self::Short(v) => {
                w.write_var_u32(1);
                w.write_i16_le(*v);
            }
            Self::Int(v) => {
                w.write_var_u32(2);
                w.write_var_i32(*v);
            }
            Self::Float(v) => {
                w.write_var_u32(3);
                w.write_f32_le(*v);
            }
            Self::String(s) => {
                w.write_var_u32(4);
                w.write_string(s);
            }
            Self::Compound(c) => {
                w.write_var_u32(5);
                write_network_nbt_compound(w, "", c);
            }
            Self::BlockPos(p) => {
                w.write_var_u32(6);
                w.write_s_block_pos(*p);
            }
            Self::Long(v) => {
                w.write_var_u32(7);
                w.write_var_i64(*v);
            }
            Self::Vec3f(v) => {
                w.write_var_u32(8);
                w.write_vec3f(*v);
            }
        }
    }

    /// Encode in BDS `1.26.40+` (`2225`) Cereal `EntityMetadata` format:
    /// `VarUInt32(data_type)` selector followed by `u8(data_type)` legacy tag and payload.
    pub fn encode_v2225(&self, w: &mut BedrockWriter) {
        let write_ty = |w: &mut BedrockWriter, ty: u32| {
            w.write_var_u32(ty);
            w.write_u8(ty as u8);
        };
        match self {
            Self::Byte(v) => {
                write_ty(w, 0);
                w.write_i8(*v);
            }
            Self::Short(v) => {
                write_ty(w, 1);
                w.write_i16_le(*v);
            }
            Self::Int(v) => {
                write_ty(w, 2);
                w.write_var_i32(*v);
            }
            Self::Float(v) => {
                write_ty(w, 3);
                w.write_f32_le(*v);
            }
            Self::String(s) => {
                write_ty(w, 4);
                w.write_string(s);
            }
            Self::Compound(c) => {
                write_ty(w, 5);
                write_network_nbt_compound(w, "", c);
            }
            Self::BlockPos(p) => {
                write_ty(w, 6);
                w.write_s_block_pos(*p);
            }
            Self::Long(v) => {
                write_ty(w, 7);
                w.write_var_i64(*v);
            }
            Self::Vec3f(v) => {
                write_ty(w, 8);
                w.write_vec3f(*v);
            }
        }
    }

    pub fn decode(r: &mut BedrockReader<'_>) -> IoResult<Self> {
        let ty = r.read_var_u32()?;
        Self::decode_with_type(ty, r)
    }

    pub fn decode_v2225(r: &mut BedrockReader<'_>) -> IoResult<Self> {
        let ty = r.read_var_u32()?;
        let legacy = r.read_u8()?;
        if u32::from(legacy) != ty {
            return Err(BedrockIoError::Invalid("ActorDataValue Cereal selector mismatch"));
        }
        Self::decode_with_type(ty, r)
    }

    fn decode_with_type(ty: u32, r: &mut BedrockReader<'_>) -> IoResult<Self> {
        match ty {
            0 => Ok(Self::Byte(r.read_i8()?)),
            1 => Ok(Self::Short(r.read_i16_le()?)),
            2 => Ok(Self::Int(r.read_var_i32()?)),
            3 => Ok(Self::Float(r.read_f32_le()?)),
            4 => Ok(Self::String(r.read_string(4096)?)),
            5 => Ok(Self::Compound(read_network_nbt_compound(r)?.1)),
            6 => Ok(Self::BlockPos(r.read_s_block_pos()?)),
            7 => Ok(Self::Long(r.read_var_i64()?)),
            8 => Ok(Self::Vec3f(r.read_vec3f()?)),
            _ => Err(BedrockIoError::Invalid("unknown ActorDataValue type")),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SetActorDataPacket {
    pub runtime_id: u64,
    pub metadata: Vec<(u32, ActorDataValue)>,
    pub int_properties: Vec<(u32, i32)>,
    pub float_properties: Vec<(u32, f32)>,
    pub tick: u64,
}

impl SetActorDataPacket {
    /// Helper to attach `flags` (key 0) and optional `flags2` (key 92).
    pub fn with_flags(runtime_id: u64, flags: u64, flags2: u64, tick: u64) -> Self {
        let mut metadata = vec![(actor_data_key::FLAGS, ActorDataValue::Long(flags as i64))];
        if flags2 != 0 {
            metadata.push((
                actor_data_key::FLAGS_EXTENDED,
                ActorDataValue::Long(flags2 as i64),
            ));
        }
        Self {
            runtime_id,
            metadata,
            int_properties: Vec::new(),
            float_properties: Vec::new(),
            tick,
        }
    }
}

pub fn encode_set_actor_data(pkt: &SetActorDataPacket) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(pkt.metadata.len() * 16 + 24);
    w.write_var_u64(pkt.runtime_id);
    w.write_var_u32(pkt.metadata.len() as u32);
    for (key, val) in &pkt.metadata {
        w.write_var_u32(*key);
        val.encode(&mut w);
    }
    w.write_var_u32(pkt.int_properties.len() as u32);
    for &(idx, val) in &pkt.int_properties {
        w.write_var_u32(idx);
        w.write_var_i32(val);
    }
    w.write_var_u32(pkt.float_properties.len() as u32);
    for &(idx, val) in &pkt.float_properties {
        w.write_var_u32(idx);
        w.write_f32_le(val);
    }
    w.write_var_u64(pkt.tick);
    RawBedrockPacket::new(PKT_SET_ACTOR_DATA, w.into_bytes())
}

pub fn encode_set_actor_data_v2225(pkt: &SetActorDataPacket) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(pkt.metadata.len() * 16 + 24);
    w.write_var_u64(pkt.runtime_id);
    let mut sorted: Vec<&(u32, ActorDataValue)> = pkt.metadata.iter().collect();
    sorted.sort_by_key(|(k, _)| *k);
    w.write_var_u32(sorted.len() as u32);
    for (key, val) in sorted {
        w.write_var_u32(*key);
        val.encode_v2225(&mut w);
    }
    w.write_var_u32(pkt.int_properties.len() as u32);
    for &(idx, val) in &pkt.int_properties {
        w.write_var_u32(idx);
        w.write_var_i32(val);
    }
    w.write_var_u32(pkt.float_properties.len() as u32);
    for &(idx, val) in &pkt.float_properties {
        w.write_var_u32(idx);
        w.write_f32_le(val);
    }
    w.write_var_u64(pkt.tick);
    RawBedrockPacket::new(PKT_SET_ACTOR_DATA, w.into_bytes())
}

pub fn decode_set_actor_data(body: &[u8]) -> IoResult<SetActorDataPacket> {
    let mut r = BedrockReader::new(body);
    let runtime_id = r.read_var_u64()?;
    let m_count = r.read_var_u32()? as usize;
    if m_count > 256 {
        return Err(BedrockIoError::LengthLimit(m_count, 256));
    }
    let mut metadata = Vec::with_capacity(m_count);
    for _ in 0..m_count {
        let key = r.read_var_u32()?;
        let val = ActorDataValue::decode(&mut r)?;
        metadata.push((key, val));
    }
    let i_count = r.read_var_u32()? as usize;
    let mut int_properties = Vec::with_capacity(i_count.min(64));
    for _ in 0..i_count.min(128) {
        int_properties.push((r.read_var_u32()?, r.read_var_i32()?));
    }
    let f_count = r.read_var_u32()? as usize;
    let mut float_properties = Vec::with_capacity(f_count.min(64));
    for _ in 0..f_count.min(128) {
        float_properties.push((r.read_var_u32()?, r.read_f32_le()?));
    }
    let tick = r.read_var_u64()?;
    Ok(SetActorDataPacket {
        runtime_id,
        metadata,
        int_properties,
        float_properties,
        tick,
    })
}

pub fn decode_set_actor_data_v2225(body: &[u8]) -> IoResult<SetActorDataPacket> {
    let mut r = BedrockReader::new(body);
    let runtime_id = r.read_var_u64()?;
    let m_count = r.read_var_u32()? as usize;
    if m_count > 256 {
        return Err(BedrockIoError::LengthLimit(m_count, 256));
    }
    let mut metadata = Vec::with_capacity(m_count);
    for _ in 0..m_count {
        let key = r.read_var_u32()?;
        let val = ActorDataValue::decode_v2225(&mut r)?;
        metadata.push((key, val));
    }
    let i_count = r.read_var_u32()? as usize;
    let mut int_properties = Vec::with_capacity(i_count.min(64));
    for _ in 0..i_count.min(128) {
        int_properties.push((r.read_var_u32()?, r.read_var_i32()?));
    }
    let f_count = r.read_var_u32()? as usize;
    let mut float_properties = Vec::with_capacity(f_count.min(64));
    for _ in 0..f_count.min(128) {
        float_properties.push((r.read_var_u32()?, r.read_f32_le()?));
    }
    let tick = r.read_var_u64()?;
    Ok(SetActorDataPacket {
        runtime_id,
        metadata,
        int_properties,
        float_properties,
        tick,
    })
}

// ============================================================================
// Item Actors, Delta Move, Effects, Links, Abilities, Respawn
// ============================================================================

/// Encode `AddItemActor` (`0x0F`).
pub fn encode_add_item_actor(
    unique_id: i64,
    runtime_id: u64,
    item: &BedrockItemStack,
    pos: Vec3f,
    vel: Vec3f,
    from_fishing: bool,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(64);
    w.write_var_i64(unique_id);
    w.write_var_u64(runtime_id);
    item.encode(&mut w);
    w.write_vec3f(pos);
    w.write_vec3f(vel);
    w.write_var_u32(0); // metadata count
    w.write_bool(from_fishing);
    RawBedrockPacket::new(PKT_ADD_ITEM_ACTOR, w.into_bytes())
}

/// Encode `TakeItemActor` (`0x11`).
pub fn encode_take_item_actor(item_runtime_id: u64, taker_runtime_id: u64) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(16);
    w.write_var_u64(item_runtime_id);
    w.write_var_u64(taker_runtime_id);
    RawBedrockPacket::new(PKT_TAKE_ITEM_ACTOR, w.into_bytes())
}

/// Encode `MoveActorDelta` (`0x6F`).
#[allow(clippy::too_many_arguments)]
pub fn encode_move_actor_delta(
    runtime_id: u64,
    flags: u16,
    pos: Vec3f,
    pitch: f32,
    yaw: f32,
    head_yaw: f32,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(32);
    w.write_var_u64(runtime_id);
    w.write_u16_le(flags);
    if (flags & 0x01) != 0 {
        w.write_f32_le(pos.x);
    }
    if (flags & 0x02) != 0 {
        w.write_f32_le(pos.y);
    }
    if (flags & 0x04) != 0 {
        w.write_f32_le(pos.z);
    }
    if (flags & 0x08) != 0 {
        w.write_u8(crate::proto::packets::encode_byte_float(pitch));
    }
    if (flags & 0x10) != 0 {
        w.write_u8(crate::proto::packets::encode_byte_float(yaw));
    }
    if (flags & 0x20) != 0 {
        w.write_u8(crate::proto::packets::encode_byte_float(head_yaw));
    }
    RawBedrockPacket::new(PKT_MOVE_ACTOR_DELTA, w.into_bytes())
}

/// Encode `MobEffect` (`0x1C`).
#[allow(clippy::too_many_arguments)]
pub fn encode_mob_effect(
    runtime_id: u64,
    event_id: u8, // 1=Add, 2=Modify, 3=Remove
    effect_id: i32,
    amplifier: i32,
    particles: bool,
    duration_ticks: i32,
    tick: u64,
    ambient: bool,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(32);
    w.write_var_u64(runtime_id);
    w.write_u8(event_id);
    w.write_var_i32(effect_id);
    w.write_var_i32(amplifier);
    w.write_bool(particles);
    w.write_var_i32(duration_ticks);
    w.write_var_u64(tick);
    w.write_bool(ambient);
    RawBedrockPacket::new(PKT_MOB_EFFECT, w.into_bytes())
}

/// Encode `SetEntityLink` (`0x29`).
pub fn encode_set_entity_link(
    ridden_unique_id: i64,
    rider_unique_id: i64,
    link_type: u8, // 0=Remove, 1=Rider, 2=Passenger
    immediate: bool,
    rider_initiated: bool,
    vehicle_angular_velocity: f32,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(28);
    w.write_var_i64(ridden_unique_id);
    w.write_var_i64(rider_unique_id);
    w.write_u8(link_type);
    w.write_bool(immediate);
    w.write_bool(rider_initiated);
    w.write_f32_le(vehicle_angular_velocity);
    RawBedrockPacket::new(PKT_SET_ENTITY_LINK, w.into_bytes())
}

/// One ability layer for `UpdateAbilities` (`0xBB`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AbilityLayer {
    pub layer_type: u16, // 1 = Base
    pub abilities_set: u32,
    pub ability_values: u32,
    pub fly_speed: f32,
    pub vertical_fly_speed: f32,
    pub walk_speed: f32,
}

impl Default for AbilityLayer {
    fn default() -> Self {
        Self {
            layer_type: 1,
            abilities_set: 0x000F_FFFF,
            // build, mine, doors_and_switches, open_containers, attack_players, attack_mobs, fly_speed, walk_speed
            ability_values: (1 << 0)
                | (1 << 1)
                | (1 << 2)
                | (1 << 3)
                | (1 << 4)
                | (1 << 5)
                | (1 << 13)
                | (1 << 14),
            fly_speed: 0.05,
            vertical_fly_speed: 1.0,
            walk_speed: 0.1,
        }
    }
}

/// Encode `UpdateAbilities` (`0xBB`).
pub fn encode_update_abilities(
    entity_unique_id: i64,
    player_permission: u8,
    command_permission: u8,
    layers: &[AbilityLayer],
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(layers.len() * 24 + 16);
    w.write_i64_le(entity_unique_id);
    w.write_u8(player_permission);
    w.write_u8(command_permission);
    w.write_var_u32(layers.len() as u32);
    for l in layers {
        w.write_u16_le(l.layer_type);
        w.write_u32_le(l.abilities_set);
        w.write_u32_le(l.ability_values);
        w.write_f32_le(l.fly_speed);
        w.write_f32_le(l.vertical_fly_speed);
        w.write_f32_le(l.walk_speed);
    }
    RawBedrockPacket::new(PKT_UPDATE_ABILITIES, w.into_bytes())
}

/// Encode `Respawn` (`0x2D`).
pub fn encode_respawn(pos: Vec3f, state: u8, runtime_id: u64) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(24);
    w.write_vec3f(pos);
    w.write_u8(state); // 0=Search, 1=ReadyToSpawn, 2=ClientReadyToSpawn
    w.write_var_u64(runtime_id);
    RawBedrockPacket::new(PKT_RESPAWN, w.into_bytes())
}

/// Decode `Respawn` (`0x2D`).
pub fn decode_respawn(body: &[u8]) -> IoResult<(Vec3f, u8, u64)> {
    let mut r = BedrockReader::new(body);
    let pos = r.read_vec3f()?;
    let state = r.read_u8()?;
    let runtime_id = r.read_var_u64()?;
    Ok((pos, state, runtime_id))
}
