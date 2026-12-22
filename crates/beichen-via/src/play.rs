//! Bidirectional Login & Play packet translators across protocols 763 (1.20.1) ..= 777 (26.3).

use mc_protocol::{DecodeError, Encode};
use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::chunks::{
    translate_block_entity_data, translate_block_event, translate_block_update,
    translate_chunks_biomes, translate_level_chunk_with_light_with_min_y,
    translate_level_event_packets, translate_light_update, translate_section_blocks_update,
};
use crate::commands::translate_commands;
use crate::config_phase::{
    build_legacy_registry_codec_nbt, translate_client_information, translate_update_tags,
    ConfigState,
};
use crate::generated::{
    LoginClientbound, LoginServerbound, PlayClientbound, PlayServerbound, ProtocolVersion,
    RegistryKind,
};
use crate::items::{
    translate_hashed_slot, translate_hashed_to_slot, translate_item_template_or_slot_with_cfg,
    translate_merchant_offers_with_cfg, translate_recipe_display_with_cfg,
    translate_slot_display_with_cfg, translate_slot_to_hashed, translate_slot_with_cfg,
    translate_slot_with_view, translate_untrusted_slot_with_view, SlotForm,
};
use crate::mappings::{Direction, Phase, ViaMappings};
use crate::metadata::translate_set_entity_data_with_cfg;
use crate::particles::{translate_particle_split_with_cfg, translate_particle_with_cfg};
use crate::wire::*;

#[inline]
fn read_container_id(r: &mut &[u8], ver: ProtocolVersion) -> WireResult<i32> {
    if ver >= ProtocolVersion::V1_21_2 {
        read_varint(r)
    } else {
        Ok(read_i8(r)? as i32)
    }
}

#[inline]
fn write_container_id(out: &mut Vec<u8>, ver: ProtocolVersion, cid: i32) {
    if ver >= ProtocolVersion::V1_21_2 {
        write_varint(out, cid);
    } else {
        (cid as i8).encode(out);
    }
}

#[inline]
fn read_container_id_u8(r: &mut &[u8], ver: ProtocolVersion) -> WireResult<i32> {
    if ver >= ProtocolVersion::V1_21_2 {
        read_varint(r)
    } else {
        Ok(read_u8(r)? as i32)
    }
}

#[inline]
fn write_container_id_u8(out: &mut Vec<u8>, ver: ProtocolVersion, cid: i32) {
    if ver >= ProtocolVersion::V1_21_2 {
        write_varint(out, cid);
    } else {
        (cid as u8).encode(out);
    }
}

/// Per-connection Play-phase tracking state needed for accurate stateful translations.
#[derive(Debug, Default)]
pub struct PlayState {
    pub player_entity_id: i32,
    pub current_dimension: String,
    pub current_sections: usize,
    /// Minimum Y coordinate of the current dimension (e.g. -64 for overworld, 0 for nether/end).
    pub current_min_y: i32,
    /// `entity_id -> entity_type_name` (in backend's protocol namespace, e.g. `"minecraft:player"`).
    pub entity_types: FxHashMap<i32, String>,
    /// Pending clientbound teleports `teleport_id -> (x, y, z, yaw, pitch)` for 26.3 `AcceptTeleportation`.
    pub pending_teleports: FxHashMap<i32, (f64, f64, f64, f32, f32)>,
    /// Position already carried by an upgraded teleport ACK. Only the
    /// immediately following legacy position-and-look may be its echo.
    pub teleport_echo: Option<(f64, f64, f64, f32, f32)>,
    /// Last known player position/rotation `(x, y, z, yaw, pitch)`.
    pub player_pos: (f64, f64, f64, f32, f32),
    /// Monotonic `globalIndex` counter when upgrading `1.21.4 -> 1.21.5+` `PlayerChat`.
    pub chat_global_index: i32,
    /// Active non-inventory container opened by the backend: `(container_id, menu_name)` in
    /// backend's `minecraft:menu` namespace (e.g. `"minecraft:brewing_stand"`). Used to clamp
    /// `ContainerSetData` properties for older clients whose menu has fewer `DataSlot`s.
    pub open_container: Option<(i32, String)>,
    /// Whether a legacy (`<=1.20.4`) negative `jump_boost` amplifier is currently emulated via a
    /// `jump_strength` attribute modifier on `>=1.20.5` clients.
    pub neg_jump_boost_active: bool,
    /// Suppresses the companion `Swing(MAIN_HAND)` sent by `<=26.2` clients right after
    /// `Interact`/`UseItem`/`UseItemOn`/`PlayerAction` so it never synthesizes a
    /// spurious `26.3+` `Punch` that resets `attack_strength_ticks`. The backend
    /// already broadcasts those swings itself (`interact_swing`/`swing_for_use`),
    /// and its swing-state gate refuses a second broadcast in the same window.
    pub suppress_next_main_swing: bool,
    /// Set by an `Attack` / `Interact(mode=ATTACK)` from a `<=26.2` client: the
    /// companion `Swing(MAIN_HAND)` sent right after it must still become a
    /// `26.3+` `Punch`, because the backend's melee-attack path never swings
    /// itself — the `Punch` handler (`handle_punch` -> `swing_animate`) is the
    /// only swing broadcast for a landed attack, mirroring a native 26.3+
    /// client (which sends its punch right after the attack packet).
    pub forward_next_main_swing: bool,
    /// True while a `<=26.2` client is actively mining a block (`START_DESTROY_BLOCK` .. `ABORT`/`STOP`),
    /// suppressing periodic mining swings from becoming `26.3+` `Punch` packets.
    pub is_mining: bool,
    /// Monotonic last chat/command timestamp (epoch ms) sent to `<=1.20.4` servers so unsigned
    /// commands synthesized from `>=1.20.5` clients never trigger "out-of-order chat" kicks.
    pub last_chat_timestamp_ms: i64,
    /// Player's current gamemode (`0` = survival, `1` = creative, `2` = adventure, `3` = spectator),
    /// tracked from `Login`, `Respawn`, and `GameEvent(CHANGE_GAME_MODE = 3)` so `<=1.21.11`
    /// spectator left-clicks (`Interact(mode=1)`) route to `SpectatorAction` / `SpectateEntity`.
    pub gamemode: u8,
    /// True after a `>=1.21.4` backend sends `Login`/`Respawn` to a `<=1.21.3`
    /// client that never sends `ServerboundPlayerLoadedPacket`. Cleared once a
    /// synthetic `PlayerLoaded` is prepended on the client's first post-spawn
    /// teleport ack, movement, or world-interaction packet.
    pub needs_synthetic_player_loaded: bool,
    /// Latest `state_id` seen on `window_id = 0` (`ContainerSetSlot` / `ContainerSetContent`),
    /// echoed back on synthetic creative `ContainerSetSlot` ACKs for `<=1.21.1` clients.
    pub last_window0_state_id: i32,
    /// Synthetic serverbound Play packets queued for the backend (e.g. `ChunkBatchReceived`
    /// ACKs for `<1.20.2` clients).
    pub pending_backend_packets: Vec<(i32, Vec<u8>)>,
    /// Synthetic clientbound Play packets queued for the client (e.g. creative `ContainerSetSlot`
    /// echoes for `<=1.21.1` clients).
    pub pending_client_packets: Vec<(i32, Vec<u8>)>,
}

impl PlayState {
    pub fn reset(&mut self) {
        self.player_entity_id = 0;
        self.current_dimension = "minecraft:overworld".to_owned();
        self.current_sections = 24;
        self.current_min_y = -64;
        self.entity_types.clear();
        self.pending_teleports.clear();
        self.teleport_echo = None;
        self.player_pos = (0.0, 64.0, 0.0, 0.0, 0.0);
        self.chat_global_index = 0;
        self.open_container = None;
        self.neg_jump_boost_active = false;
        self.suppress_next_main_swing = false;
        self.forward_next_main_swing = false;
        self.is_mining = false;
        self.last_chat_timestamp_ms = 0;
        self.gamemode = 0;
        self.needs_synthetic_player_loaded = false;
        self.last_window0_state_id = 0;
        self.pending_backend_packets.clear();
        self.pending_client_packets.clear();
    }

    pub fn sections(&self) -> usize {
        if self.current_sections == 0 { 24 } else { self.current_sections }
    }

    pub fn min_y(&self) -> i32 {
        if self.current_sections == 0 { -64 } else { self.current_min_y }
    }
}

/// Compute a monotonic epoch-millisecond timestamp for `<=1.20.4` signed command packets
/// synthesized from `>=1.20.5` clients, preventing "out-of-order chat" kicks when the
/// client clock lags behind the server or when an unsigned command follows a signed chat message.
fn next_monotonic_chat_timestamp(play: &mut PlayState, client_ts: i64) -> i64 {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let ts = now_ms.max(client_ts).max(play.last_chat_timestamp_ms);
    play.last_chat_timestamp_ms = ts;
    ts
}

/// Maximum number of `ContainerData` slots a client at `dst` allocates for `menu_name`,
/// for menus whose data-slot count grew across protocol versions.
fn container_data_slot_cap(menu_name: &str, dst: ProtocolVersion) -> Option<i16> {
    let bare = menu_name.strip_prefix("minecraft:").unwrap_or(menu_name);
    match bare {
        // 26.3 added `totalBrewTime` (2) and `totalFuel` (3); 1.20.1..=26.2 only have `brewTime` (0) and `fuel` (1).
        "brewing_stand" if dst < ProtocolVersion::V26_3 => Some(2),
        // 1.21.2 added `hasRecipeError` (0); 1.20.1..=1.21.1 have no data slots on `SmithingMenu`.
        "smithing" if dst < ProtocolVersion::V1_21_2 => Some(0),
        _ => None,
    }
}

/// Translate one Login-phase clientbound packet (`backend -> client`).
/// True when translating strictly between Minecraft `26.4 (778)` and `26.4.1 (779)`.
/// Packet IDs and formats are identical except serverbound `SetGameRule`.
#[inline]
const fn is_26_4_patch_pair(a: ProtocolVersion, b: ProtocolVersion) -> bool {
    matches!(
        (a, b),
        (ProtocolVersion::V26_4, ProtocolVersion::V26_4_1)
            | (ProtocolVersion::V26_4_1, ProtocolVersion::V26_4)
    )
}

/// Ordered `minecraft:game_rule` registry keys for Minecraft `26.4.1` (protocol `779`).
const GAME_RULES_26_4_1: &[&str] = &[
    "advance_time",
    "advance_weather",
    "allow_entering_nether_using_portals",
    "block_drops",
    "block_explosion_drop_decay",
    "command_blocks_work",
    "command_block_output",
    "drowning_damage",
    "elytra_movement_check",
    "ender_pearls_vanish_on_death",
    "entity_drops",
    "fall_damage",
    "fire_damage",
    "fire_spread_radius_around_player",
    "forgive_dead_players",
    "freeze_damage",
    "global_sound_events",
    "immediate_respawn",
    "keep_inventory",
    "lava_source_conversion",
    "limited_crafting",
    "locator_bar",
    "log_admin_commands",
    "max_block_modifications",
    "max_command_forks",
    "max_command_sequence_length",
    "max_entity_cramming",
    "max_minecart_speed",
    "max_snow_accumulation_height",
    "mob_drops",
    "mob_explosion_drop_decay",
    "mob_griefing",
    "natural_health_regeneration",
    "player_movement_check",
    "players_nether_portal_creative_delay",
    "players_nether_portal_default_delay",
    "players_sleeping_percentage",
    "projectiles_can_break_blocks",
    "pvp",
    "raids",
    "random_tick_speed",
    "reduced_debug_info",
    "respawn_radius",
    "send_command_feedback",
    "show_advancement_messages",
    "show_death_messages",
    "spawner_blocks_work",
    "spawn_mobs",
    "spawn_monsters",
    "spawn_patrols",
    "spawn_phantoms",
    "spawn_wandering_traders",
    "spawn_wardens",
    "spectators_generate_chunks",
    "spread_vines",
    "tnt_explodes",
    "tnt_explosion_drop_decay",
    "universal_anger",
    "water_source_conversion",
];

/// Maximum entries in one `26.4.1 (779)` `ServerboundSetGameRulePacket` (`ByteBufCodecs.list(256)`).
const MAX_GAME_RULES_26_4_1: usize = 256;
/// Maximum UTF-16 code units in one `26.4.1 (779)` game-rule value string.
const MAX_GAME_RULE_VALUE_LEN_26_4_1: usize = 64;
/// Maximum UTF-16 code units in a `26.4.1 (779)` `minecraft:mod_list` mod identifier.
const MAX_MOD_LIST_MOD_ID_26_4_1: usize = 256;
/// Maximum UTF-16 code units in a `26.4.1 (779)` `minecraft:mod_list` property identifier.
const MAX_MOD_LIST_PROP_ID_26_4_1: usize = 64;

/// Returns `true` when `body` is a `minecraft:mod_list` custom payload (`minecraft:mod_list`,
/// `:mod_list`, or `mod_list`) whose mod identifier exceeds 256 UTF-16 code units or property
/// identifier exceeds 64 UTF-16 code units — limits tightened in Minecraft `26.4.1 (779)` where
/// an overlong identifier causes the server to fail decode and close the connection.
pub(crate) fn mod_list_exceeds_779_caps(body: &[u8]) -> bool {
    let mut r = body;
    let Ok(channel) = read_str(&mut r) else {
        return false;
    };
    if !matches!(channel.as_str(), "minecraft:mod_list" | ":mod_list" | "mod_list") {
        return false;
    }
    let Ok(mod_count) = read_count(&mut r, 8192) else {
        return false;
    };
    for _ in 0..mod_count {
        let Ok(mod_id) = read_str(&mut r) else {
            return false;
        };
        if mod_id.encode_utf16().count() > MAX_MOD_LIST_MOD_ID_26_4_1 {
            return true;
        }
        let Ok(prop_count) = read_count(&mut r, 32) else {
            return false;
        };
        for _ in 0..prop_count {
            let Ok(prop_id) = read_str(&mut r) else {
                return false;
            };
            if prop_id.encode_utf16().count() > MAX_MOD_LIST_PROP_ID_26_4_1 {
                return true;
            }
            if read_str(&mut r).is_err() {
                return false;
            }
        }
    }
    false
}

fn translate_set_game_rule_26_4_patch(
    body: &[u8],
    src: ProtocolVersion,
) -> WireResult<Vec<Vec<u8>>> {
    let mut r = body;
    let count = read_varint(&mut r)?;
    if count < 0 || (count as usize) > r.len() {
        return Err(DecodeError::Other(format!(
            "invalid SetGameRule entry count: {count}"
        )));
    }
    if src == ProtocolVersion::V26_4_1 {
        // 26.4.1 (VarInt id, String value) -> 26.4 (String key, String value)
        let mut keys: Vec<(&'static str, String)> = Vec::with_capacity((count as usize).min(128));
        for _ in 0..count {
            let id = read_varint(&mut r)?;
            let value = read_str(&mut r)?;
            if let Ok(idx) = usize::try_from(id)
                && let Some(&key) = GAME_RULES_26_4_1.get(idx)
            {
                keys.push((key, value));
            }
        }
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(body.len() + keys.len() * 24);
        write_varint(&mut out, keys.len() as i32);
        for (key, value) in keys {
            let mut full = String::with_capacity(10 + key.len());
            full.push_str("minecraft:");
            full.push_str(key);
            write_str(&mut out, &full);
            write_str(&mut out, &value);
        }
        Ok(vec![out])
    } else {
        // <=26.4 (String key, String value) -> 26.4.1 (VarInt id, String value),
        // dropping unknown keys and values >64 UTF-16 units and splitting past 256 entries.
        let mut mapped: Vec<(usize, String)> = Vec::with_capacity((count as usize).min(128));
        for _ in 0..count {
            let raw_key = read_str(&mut r)?;
            let value = read_str(&mut r)?;
            let bare = match raw_key.split_once(':') {
                Some(("" | "minecraft", path)) => path,
                Some(_) => continue,
                None => raw_key.as_str(),
            };
            if value.encode_utf16().count() > MAX_GAME_RULE_VALUE_LEN_26_4_1 {
                continue;
            }
            if let Some(id) = GAME_RULES_26_4_1.iter().position(|&k| k == bare) {
                mapped.push((id, value));
            }
        }
        if mapped.is_empty() {
            return Ok(Vec::new());
        }
        let mut packets = Vec::with_capacity(mapped.len().div_ceil(MAX_GAME_RULES_26_4_1));
        for chunk in mapped.chunks(MAX_GAME_RULES_26_4_1) {
            let mut out = Vec::with_capacity(16 + chunk.len() * 8);
            write_varint(&mut out, chunk.len() as i32);
            for (id, value) in chunk {
                write_varint(&mut out, *id as i32);
                write_str(&mut out, value);
            }
            packets.push(out);
        }
        Ok(packets)
    }
}

pub fn translate_login_clientbound(
    raw_id: i32,
    body: &[u8],
    backend_ver: ProtocolVersion,
    client_ver: ProtocolVersion,
) -> WireResult<Vec<(i32, Vec<u8>)>> {
    if is_26_4_patch_pair(backend_ver, client_ver) {
        return Ok(vec![(raw_id, body.to_vec())]);
    }
    let maps = ViaMappings::global();
    let Some(canon_u16) =
        maps.raw_to_canonical(Phase::Login, Direction::Clientbound, backend_ver, raw_id)
    else {
        return Ok(Vec::new());
    };
    let Some(canon) = LoginClientbound::from_u16(canon_u16) else {
        return Ok(Vec::new());
    };
    let Some(dst_id) = maps.login_s2c(client_ver, canon) else {
        return Ok(Vec::new());
    };

    match canon {
        LoginClientbound::Hello => {
            let src_auth = backend_ver >= ProtocolVersion::V1_20_5;
            let dst_auth = client_ver >= ProtocolVersion::V1_20_5;
            if src_auth == dst_auth {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let mut r = body;
            let mut out = Vec::with_capacity(body.len() + 1);
            copy_str(&mut r, &mut out)?; // server_id
            copy_byte_array(&mut r, &mut out)?; // public_key
            copy_byte_array(&mut r, &mut out)?; // verify_token
            let should_auth = if src_auth { read_bool(&mut r)? } else { true };
            if dst_auth {
                write_bool(&mut out, should_auth);
            }
            Ok(vec![(dst_id, out)])
        }
        LoginClientbound::LoginFinished => {
            let src_strict = matches!(backend_ver, ProtocolVersion::V1_20_5 | ProtocolVersion::V1_21);
            let dst_strict = matches!(client_ver, ProtocolVersion::V1_20_5 | ProtocolVersion::V1_21);
            let src_has_sid = backend_ver >= ProtocolVersion::V26_2;
            let dst_has_sid = client_ver >= ProtocolVersion::V26_2;
            let src_has_opts = backend_ver >= ProtocolVersion::V26_4;
            let dst_has_opts = client_ver >= ProtocolVersion::V26_4;
            if src_strict == dst_strict && src_has_sid == dst_has_sid && src_has_opts == dst_has_opts {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let mut r = body;
            let mut out = Vec::with_capacity(body.len() + 17);
            // GameProfile: UUID + username + properties
            let uuid = read_uuid(&mut r)?;
            uuid.encode(&mut out);
            copy_str(&mut r, &mut out)?;
            let n = read_count(&mut r, 64)?;
            write_varint(&mut out, n as i32);
            for _ in 0..n {
                copy_str(&mut r, &mut out)?;
                copy_str(&mut r, &mut out)?;
                let hs = read_bool(&mut r)?;
                write_bool(&mut out, hs);
                if hs {
                    copy_str(&mut r, &mut out)?;
                }
            }
            let strict = if src_strict && !r.is_empty() {
                read_bool(&mut r)?
            } else {
                false
            };
            let sid = if src_has_sid && r.len() >= 16 {
                Some(read_uuid(&mut r)?)
            } else {
                None
            };
            let opts = if src_has_opts && !r.is_empty() {
                read_u8(&mut r)?
            } else {
                0
            };
            if dst_strict {
                write_bool(&mut out, strict);
            }
            if dst_has_sid {
                sid.unwrap_or_else(Uuid::new_v4).encode(&mut out);
            }
            if dst_has_opts {
                out.push(opts);
            }
            Ok(vec![(dst_id, out)])
        }
        _ => Ok(vec![(dst_id, body.to_vec())]),
    }
}

/// Translate one Login-phase serverbound packet (`client -> backend`).
pub fn translate_login_serverbound(
    raw_id: i32,
    body: &[u8],
    client_ver: ProtocolVersion,
    backend_ver: ProtocolVersion,
) -> WireResult<Vec<(i32, Vec<u8>)>> {
    if is_26_4_patch_pair(client_ver, backend_ver) {
        return Ok(vec![(raw_id, body.to_vec())]);
    }
    let maps = ViaMappings::global();
    let Some(canon_u16) =
        maps.raw_to_canonical(Phase::Login, Direction::Serverbound, client_ver, raw_id)
    else {
        return Ok(Vec::new());
    };
    let Some(canon) = LoginServerbound::from_u16(canon_u16) else {
        return Ok(Vec::new());
    };
    let Some(dst_id) = maps.login_c2s(backend_ver, canon) else {
        return Ok(Vec::new());
    };
    match canon {
        LoginServerbound::Hello => {
            let src_opt = client_ver == ProtocolVersion::V1_20;
            let dst_opt = backend_ver == ProtocolVersion::V1_20;
            if src_opt == dst_opt {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let mut r = body;
            let mut out = Vec::with_capacity(body.len() + 17);
            let name = read_str(&mut r)?;
            let uuid = if src_opt {
                if read_bool(&mut r)? {
                    read_uuid(&mut r)?
                } else {
                    Uuid::new_v3(&Uuid::NAMESPACE_OID, format!("OfflinePlayer:{name}").as_bytes())
                }
            } else {
                read_uuid(&mut r)?
            };
            write_str(&mut out, &name);
            if dst_opt {
                write_bool(&mut out, true);
            }
            uuid.encode(&mut out);
            Ok(vec![(dst_id, out)])
        }
        _ => Ok(vec![(dst_id, body.to_vec())]),
    }
}

/// Translate one Play-phase clientbound packet (`backend -> client`).
pub fn translate_play_clientbound(
    raw_id: i32,
    body: &[u8],
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: &mut ConfigState,
    play: &mut PlayState,
) -> WireResult<Vec<(i32, Vec<u8>)>> {
    if is_26_4_patch_pair(src, dst) {
        return Ok(vec![(raw_id, body.to_vec())]);
    }
    let maps = ViaMappings::global();
    let Some(canon_u16) = maps.raw_to_canonical(Phase::Play, Direction::Clientbound, src, raw_id)
    else {
        return Ok(Vec::new());
    };
    let Some(canon) = PlayClientbound::from_u16(canon_u16) else {
        return Ok(Vec::new());
    };

    // `<1.20.2` (`763`) clients predate chunk batching (`ChunkBatchStart`/`ChunkBatchFinished`).
    // Drop both and synthesize `ChunkBatchReceived(9.0f32)` back to `>=1.20.2` backends so
    // `ChunkSender` never stalls for `ACK_STALL_RECOVERY_TICKS` (10 s) on every batch.
    if src >= ProtocolVersion::V1_20_2 && dst < ProtocolVersion::V1_20_2 {
        if canon == PlayClientbound::ChunkBatchStart {
            return Ok(Vec::new());
        }
        if canon == PlayClientbound::ChunkBatchFinished {
            if let Some(ack_id) = maps.play_c2s(src, PlayServerbound::ChunkBatchReceived) {
                play.pending_backend_packets
                    .push((ack_id, 9.0f32.to_be_bytes().to_vec()));
            }
            return Ok(Vec::new());
        }
    }

    // Special cross-named packets before checking target ID!
    match canon {
        // 1.21.4 AddExperienceOrb <-> 1.21.5+ AddEntity(experience_orb)
        PlayClientbound::AddExperienceOrb if dst >= ProtocolVersion::V1_21_5 => {
            let mut r = body;
            let eid = read_varint(&mut r)?;
            let x = read_f64(&mut r)?;
            let y = read_f64(&mut r)?;
            let z = read_f64(&mut r)?;
            let val = read_i16(&mut r)?;
            let Some(add_id) = maps.play_s2c(dst, PlayClientbound::AddEntity) else {
                return Ok(Vec::new());
            };
            let Some(xp_type) = maps
                .registry_id_by_name(RegistryKind::EntityType, dst, "minecraft:experience_orb")
            else {
                return Ok(Vec::new());
            };
            play.entity_types.insert(eid, "minecraft:experience_orb".to_owned());
            let mut out = Vec::with_capacity(64);
            write_varint(&mut out, eid);
            Uuid::new_v4().encode(&mut out);
            write_varint(&mut out, xp_type);
            x.encode(&mut out);
            y.encode(&mut out);
            z.encode(&mut out);
            if dst >= ProtocolVersion::V1_21_9 {
                write_lp_vec3(&mut out, [0.0, 0.0, 0.0]);
                0i8.encode(&mut out);
                0i8.encode(&mut out);
                0i8.encode(&mut out);
                write_varint(&mut out, val as i32);
            } else {
                0i8.encode(&mut out);
                0i8.encode(&mut out);
                0i8.encode(&mut out);
                write_varint(&mut out, val as i32);
                write_vec3i16_velocity(&mut out, [0.0, 0.0, 0.0]);
            }
            return Ok(vec![(add_id, out)]);
        }
        // 26.3 SwingAnimation -> <=26.2 Animate(SWING_MAIN_HAND / SWING_OFF_HAND)
        PlayClientbound::SwingAnimation if dst < ProtocolVersion::V26_3 => {
            let mut r = body;
            let eid = read_varint(&mut r)?;
            let hand = read_varint(&mut r)?;
            let anim = if !r.is_empty() { read_varint(&mut r)? } else { 1 };
            let _dur = if !r.is_empty() { read_varint(&mut r)? } else { 6 };
            // `SWING_ANIMATION_NONE` (0) plays no swing on <=26.2 clients.
            if anim == 0 {
                return Ok(Vec::new());
            }
            let Some(anim_id) = maps.play_s2c(dst, PlayClientbound::Animate) else {
                return Ok(Vec::new());
            };
            let mut out = Vec::with_capacity(8);
            write_varint(&mut out, eid);
            (if hand == 0 { 0u8 } else { 3u8 }).encode(&mut out);
            return Ok(vec![(anim_id, out)]);
        }
        // 26.3+ AddTransientBlock -> <=26.2 BlockUpdate, or remap block state across 26.3 <-> 26.4
        PlayClientbound::AddTransientBlock => {
            let target_id = if dst < ProtocolVersion::V26_3 {
                maps.play_s2c(dst, PlayClientbound::BlockUpdate)
            } else {
                maps.play_s2c(dst, PlayClientbound::AddTransientBlock)
            };
            let Some(bu_id) = target_id else {
                return Ok(Vec::new());
            };
            let mut r = body;
            let mut out = Vec::with_capacity(16);
            translate_block_update(&mut r, &mut out, src, dst)?;
            return Ok(vec![(bu_id, out)]);
        }
        // 26.4 AddEntityMotion -> <=26.3 additive Explode knockback (local player) or SetEntityMotion (other entities)
        PlayClientbound::AddEntityMotion if dst < ProtocolVersion::V26_4 => {
            let mut r = body;
            let eid = read_varint(&mut r)?;
            let impulse = read_lp_vec3(&mut r)?;
            if eid == play.player_entity_id
                && let Some(exp_id) = maps.play_s2c(dst, PlayClientbound::Explode)
            {
                // `Explode` with `playerKnockback = Some(impulse)` applies `player.addDeltaMovement(impulse)`
                // on `1.20.1..=26.3` clients (preserving existing jump/sprint velocity for Wind Charges & TNT),
                // while placing the dummy explosion at `y = -10000.0` with silent sound and radius `0.0`.
                let mut out = Vec::with_capacity(64);
                0.0f64.encode(&mut out);
                (-10_000.0f64).encode(&mut out);
                0.0f64.encode(&mut out);
                let part_id = maps
                    .registry_id_by_name(RegistryKind::ParticleType, dst, "minecraft:poof")
                    .or_else(|| maps.registry_id_by_name(RegistryKind::ParticleType, dst, "minecraft:cloud"))
                    .unwrap_or(0);
                if dst <= ProtocolVersion::V1_21 {
                    0.0f32.encode(&mut out); // radius
                    write_varint(&mut out, 0); // affected_blocks
                    (impulse[0] as f32).encode(&mut out);
                    (impulse[1] as f32).encode(&mut out);
                    (impulse[2] as f32).encode(&mut out);
                    if dst >= ProtocolVersion::V1_20_3 {
                        write_varint(&mut out, 0); // block_interaction = KEEP
                        write_varint(&mut out, part_id); // small particle
                        write_varint(&mut out, part_id); // large particle
                        if dst == ProtocolVersion::V1_20_3 {
                            write_str(&mut out, "minecraft:intentionally_empty");
                            write_bool(&mut out, false);
                        } else {
                            write_dummy_explode_sound_holder(&mut out, dst);
                        }
                    }
                } else {
                    if dst >= ProtocolVersion::V1_21_9 {
                        0.0f32.encode(&mut out); // radius
                        0i32.encode(&mut out); // block_count
                    }
                    write_bool(&mut out, true); // has_knockback
                    impulse[0].encode(&mut out);
                    impulse[1].encode(&mut out);
                    impulse[2].encode(&mut out);
                    write_varint(&mut out, part_id); // particle
                    write_dummy_explode_sound_holder(&mut out, dst);
                    if dst >= ProtocolVersion::V1_21_9 {
                        write_varint(&mut out, 0); // block_particles
                    }
                    if dst >= ProtocolVersion::V26_3 {
                        write_bool(&mut out, false); // play_sound = false
                    }
                }
                return Ok(vec![(exp_id, out)]);
            }
            if let Some(sem_id) = maps.play_s2c(dst, PlayClientbound::SetEntityMotion) {
                let mut out = Vec::with_capacity(24);
                write_varint(&mut out, eid);
                if dst >= ProtocolVersion::V1_21_9 {
                    write_lp_vec3(&mut out, impulse);
                } else {
                    write_vec3i16_velocity(&mut out, impulse);
                }
                return Ok(vec![(sem_id, out)]);
            }
            return Ok(Vec::new());
        }
        // 1.20.1 AddPlayer -> 1.20.2+ AddEntity(minecraft:player)
        PlayClientbound::AddPlayer if dst >= ProtocolVersion::V1_20_2 => {
            let mut r = body;
            let eid = read_varint(&mut r)?;
            let uuid = read_uuid(&mut r)?;
            let x = read_f64(&mut r)?;
            let y = read_f64(&mut r)?;
            let z = read_f64(&mut r)?;
            let yaw = read_i8(&mut r)?;
            let pitch = read_i8(&mut r)?;
            let Some(add_id) = maps.play_s2c(dst, PlayClientbound::AddEntity) else {
                return Ok(Vec::new());
            };
            let Some(player_et) = maps
                .registry_id_by_name(RegistryKind::EntityType, dst, "minecraft:player")
            else {
                return Ok(Vec::new());
            };
            play.entity_types.insert(eid, "minecraft:player".to_owned());
            let mut out = Vec::with_capacity(64);
            write_varint(&mut out, eid);
            uuid.encode(&mut out);
            write_varint(&mut out, player_et);
            x.encode(&mut out);
            y.encode(&mut out);
            z.encode(&mut out);
            if dst >= ProtocolVersion::V1_21_9 {
                write_lp_vec3(&mut out, [0.0, 0.0, 0.0]);
                pitch.encode(&mut out);
                yaw.encode(&mut out);
                yaw.encode(&mut out);
                write_varint(&mut out, 0);
            } else {
                pitch.encode(&mut out);
                yaw.encode(&mut out);
                yaw.encode(&mut out);
                write_varint(&mut out, 0);
                write_vec3i16_velocity(&mut out, [0.0, 0.0, 0.0]);
            }
            return Ok(vec![(add_id, out)]);
        }
        // 1.21.2+ EntityPositionSync -> <=1.21.1 TeleportEntity
        PlayClientbound::EntityPositionSync if dst <= ProtocolVersion::V1_21 => {
            let Some(tp_id) = maps.play_s2c(dst, PlayClientbound::TeleportEntity) else {
                return Ok(Vec::new());
            };
            let mut r = body;
            let eid = read_varint(&mut r)?;
            let (x, y, z, yaw, pitch, head_yaw, on_ground) = if src >= ProtocolVersion::V26_3 {
                let path = read_position_path_wire(&mut r, src)?;
                let (x, y, z) = path.end_position();
                let yaw = read_f32(&mut r)?;
                let pitch = read_f32(&mut r)?;
                let head_yaw = if src >= ProtocolVersion::V26_4 {
                    read_f32(&mut r)?
                } else {
                    yaw
                };
                (x, y, z, yaw, pitch, head_yaw, read_bool(&mut r)?)
            } else {
                let x = read_f64(&mut r)?;
                let y = read_f64(&mut r)?;
                let z = read_f64(&mut r)?;
                let _dx = read_f64(&mut r)?;
                let _dy = read_f64(&mut r)?;
                let _dz = read_f64(&mut r)?;
                let yaw = read_f32(&mut r)?;
                let pitch = read_f32(&mut r)?;
                (x, y, z, yaw, pitch, yaw, read_bool(&mut r)?)
            };
            let mut out = Vec::with_capacity(32);
            write_varint(&mut out, eid);
            x.encode(&mut out);
            y.encode(&mut out);
            z.encode(&mut out);
            pack_angle_byte(yaw).encode(&mut out);
            pack_angle_byte(pitch).encode(&mut out);
            write_bool(&mut out, on_ground);
            let mut packets = vec![(tp_id, out)];
            push_translated_rotate_head(
                &mut packets,
                maps,
                dst,
                eid,
                yaw,
                head_yaw,
                src >= ProtocolVersion::V26_4 && dst < ProtocolVersion::V26_4,
            );
            return Ok(packets);
        }
        // 1.21.2+ MoveMinecartAlongTrack -> <=1.21.1 TeleportEntity + SetEntityMotion
        PlayClientbound::MoveMinecartAlongTrack if dst <= ProtocolVersion::V1_21 => {
            let mut r = body;
            let eid = read_varint(&mut r)?;
            let count = read_count(&mut r, 256)?;
            let mut last_step = None;
            for _ in 0..count {
                let x = read_f64(&mut r)?;
                let y = read_f64(&mut r)?;
                let z = read_f64(&mut r)?;
                let vx = read_f64(&mut r)?;
                let vy = read_f64(&mut r)?;
                let vz = read_f64(&mut r)?;
                let y_rot = read_i8(&mut r)?;
                let x_rot = read_i8(&mut r)?;
                let _weight = read_f32(&mut r)?;
                last_step = Some((x, y, z, [vx, vy, vz], y_rot, x_rot));
            }
            let Some((x, y, z, vel, y_rot, x_rot)) = last_step else {
                return Ok(Vec::new());
            };
            let mut packets = Vec::with_capacity(2);
            if let Some(tp_id) = maps.play_s2c(dst, PlayClientbound::TeleportEntity) {
                let mut tp = Vec::with_capacity(32);
                write_varint(&mut tp, eid);
                x.encode(&mut tp);
                y.encode(&mut tp);
                z.encode(&mut tp);
                y_rot.encode(&mut tp);
                x_rot.encode(&mut tp);
                write_bool(&mut tp, true);
                packets.push((tp_id, tp));
            }
            if let Some(sem_id) = maps.play_s2c(dst, PlayClientbound::SetEntityMotion) {
                let mut sem = Vec::with_capacity(16);
                write_varint(&mut sem, eid);
                write_vec3i16_velocity(&mut sem, vel);
                packets.push((sem_id, sem));
            }
            return Ok(packets);
        }
        // 1.21.2+ SetPlayerInventory -> <=1.21.1 ContainerSetSlot(window = -2, state = 0, slot, item)
        PlayClientbound::SetPlayerInventory if dst <= ProtocolVersion::V1_21 => {
            let Some(ss_id) = maps.play_s2c(dst, PlayClientbound::ContainerSetSlot) else {
                return Ok(Vec::new());
            };
            let mut r = body;
            let slot = read_varint(&mut r)?;
            let mut out = Vec::with_capacity(body.len() + 8);
            (-2i8).encode(&mut out); // player inventory container
            write_varint(&mut out, 0); // state_id
            (slot as i16).encode(&mut out);
            translate_slot_with_cfg(&mut r, &mut out, src, dst, Some(cfg))?;
            return Ok(vec![(ss_id, out)]);
        }
        // 1.21.2+ SetCursorItem -> <=1.21.1 ContainerSetSlot(window = -1, state = 0, slot = -1, item)
        PlayClientbound::SetCursorItem if dst <= ProtocolVersion::V1_21 => {
            let Some(ss_id) = maps.play_s2c(dst, PlayClientbound::ContainerSetSlot) else {
                return Ok(Vec::new());
            };
            let mut r = body;
            let mut out = Vec::with_capacity(body.len() + 8);
            (-1i8).encode(&mut out); // cursor
            write_varint(&mut out, 0); // state_id
            (-1i16).encode(&mut out);
            translate_slot_with_cfg(&mut r, &mut out, src, dst, Some(cfg))?;
            return Ok(vec![(ss_id, out)]);
        }
        // 1.20.3+ ResourcePackPush -> 1.20.1..=1.20.2 ResourcePack
        PlayClientbound::ResourcePackPush if dst <= ProtocolVersion::V1_20_2 => {
            let Some(rp_id) = maps.play_s2c(dst, PlayClientbound::ResourcePack) else {
                return Ok(Vec::new());
            };
            let mut r = body;
            let _uuid = read_uuid(&mut r)?;
            let mut out = Vec::with_capacity(body.len());
            copy_str(&mut r, &mut out)?;
            copy_str(&mut r, &mut out)?;
            write_bool(&mut out, read_bool(&mut r)?);
            crate::text::copy_opt_text_nbt(&mut r, &mut out, src, dst)?;
            return Ok(vec![(rp_id, out)]);
        }
        // 1.20.1..=1.20.2 ResourcePack -> 1.20.3+ ResourcePackPush
        PlayClientbound::ResourcePack if dst >= ProtocolVersion::V1_20_3 => {
            let Some(push_id) = maps.play_s2c(dst, PlayClientbound::ResourcePackPush) else {
                return Ok(Vec::new());
            };
            let mut r = body;
            let url = read_str(&mut r)?;
            let hash = read_str(&mut r)?;
            let forced = read_bool(&mut r)?;
            let mut out = Vec::with_capacity(body.len() + 16);
            Uuid::new_v3(&Uuid::NAMESPACE_URL, url.as_bytes()).encode(&mut out);
            write_str(&mut out, &url);
            write_str(&mut out, &hash);
            write_bool(&mut out, forced);
            crate::text::copy_opt_text_nbt(&mut r, &mut out, src, dst)?;
            return Ok(vec![(push_id, out)]);
        }
        // 1.20.3+ ResetScore -> 1.20.1..=1.20.2 SetScore(action=1 REMOVE)
        PlayClientbound::ResetScore if dst <= ProtocolVersion::V1_20_2 => {
            let Some(ss_id) = maps.play_s2c(dst, PlayClientbound::SetScore) else {
                return Ok(Vec::new());
            };
            let mut r = body;
            let entity = read_str(&mut r)?;
            let objective = if read_bool(&mut r)? {
                read_str(&mut r)?
            } else {
                String::new()
            };
            let mut out = Vec::with_capacity(body.len() + 4);
            write_str(&mut out, &entity);
            write_varint(&mut out, 1); // REMOVE
            write_str(&mut out, &objective);
            return Ok(vec![(ss_id, out)]);
        }
        // HorseScreenOpen (<=1.21.10) <-> MountScreenOpen (>=1.21.11) — handle container_id u8 vs VarInt!
        PlayClientbound::HorseScreenOpen if dst >= ProtocolVersion::V1_21_11 => {
            play.open_container = None;
            if let Some(id) = maps.play_s2c(dst, PlayClientbound::MountScreenOpen) {
                let mut r = body;
                let mut out = Vec::with_capacity(body.len() + 4);
                let cid = read_container_id_u8(&mut r, src)?;
                write_container_id_u8(&mut out, dst, cid);
                out.extend_from_slice(r);
                return Ok(vec![(id, out)]);
            }
            return Ok(Vec::new());
        }
        PlayClientbound::MountScreenOpen if dst < ProtocolVersion::V1_21_11 => {
            play.open_container = None;
            if let Some(id) = maps.play_s2c(dst, PlayClientbound::HorseScreenOpen) {
                let mut r = body;
                let mut out = Vec::with_capacity(body.len() + 4);
                let cid = read_container_id_u8(&mut r, src)?;
                write_container_id_u8(&mut out, dst, cid);
                out.extend_from_slice(r);
                return Ok(vec![(id, out)]);
            }
            return Ok(Vec::new());
        }
        _ => {}
    }

    // Drop packets that don't exist in `dst`
    let Some(dst_id) = maps.play_s2c(dst, canon) else {
        return Ok(Vec::new());
    };

    let mut r = body;
    let mut out = Vec::with_capacity(body.len() + 32);

    match canon {
        PlayClientbound::SetBorderLerpSize => {
            if (src >= ProtocolVersion::V1_21_11) == (dst >= ProtocolVersion::V1_21_11) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let old_size = read_f64(&mut r)?;
            let new_size = read_f64(&mut r)?;
            let lerp_time = read_varlong(&mut r)?;
            old_size.encode(&mut out);
            new_size.encode(&mut out);
            write_varlong(&mut out, translate_border_lerp_time(src, dst, lerp_time));
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::InitializeBorder => {
            if (src >= ProtocolVersion::V1_21_11) == (dst >= ProtocolVersion::V1_21_11) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let center_x = read_f64(&mut r)?;
            let center_z = read_f64(&mut r)?;
            let old_size = read_f64(&mut r)?;
            let new_size = read_f64(&mut r)?;
            let lerp_time = read_varlong(&mut r)?;
            let absolute_max_size = read_varint(&mut r)?;
            let warning_blocks = read_varint(&mut r)?;
            let warning_time = read_varint(&mut r)?;
            center_x.encode(&mut out);
            center_z.encode(&mut out);
            old_size.encode(&mut out);
            new_size.encode(&mut out);
            write_varlong(&mut out, translate_border_lerp_time(src, dst, lerp_time));
            write_varint(&mut out, absolute_max_size);
            write_varint(&mut out, warning_blocks);
            write_varint(&mut out, warning_time);
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::Login => {
            let player_eid = read_i32(&mut r)?;
            play.player_entity_id = player_eid;
            play.entity_types.clear();
            play.entity_types.insert(player_eid, "minecraft:player".to_owned());
            play.pending_teleports.clear();
            play.teleport_echo = None;
            play.open_container = None;
            play.neg_jump_boost_active = false;
            play.suppress_next_main_swing = false;
            play.forward_next_main_swing = false;
            play.is_mining = false;
            play.needs_synthetic_player_loaded =
                src >= ProtocolVersion::V1_21_4 && dst < ProtocolVersion::V1_21_4;

            // Decode source Login across 763 / 764..=765 / 766..=767 / 768..=775 / 776..=777
            let hardcore = read_bool(&mut r)?;
            let (
                worlds,
                max_players,
                view_distance,
                simulation_distance,
                reduced_debug,
                respawn_screen,
                limited_crafting,
                spawn,
                online_mode,
                enforces_secure,
            ) = if src == ProtocolVersion::V1_20 {
                let gm = read_u8(&mut r)? as i32;
                let prev_raw = read_i8(&mut r)?;
                let prev_gm = if prev_raw < 0 { None } else { Some(prev_raw as i32) };
                let n_lvl = read_count(&mut r, 4096)?;
                let mut worlds = Vec::with_capacity(bounded_cap(n_lvl, r.len(), 2));
                for _ in 0..n_lvl {
                    worlds.push(read_str(&mut r)?);
                }
                let codec = read_nbt_ver(&mut r, src)?;
                let _ = crate::config_phase::ingest_legacy_registry_codec(&codec, src, dst, cfg);
                let dim_type_name = read_str(&mut r)?;
                let dim_name = read_str(&mut r)?;
                let hashed_seed = read_i64(&mut r)?;
                let max_players = read_varint(&mut r)?;
                let view_distance = read_varint(&mut r)?;
                let simulation_distance = read_varint(&mut r)?;
                let reduced_debug = read_bool(&mut r)?;
                let respawn_screen = read_bool(&mut r)?;
                let is_debug = read_bool(&mut r)?;
                let is_flat = read_bool(&mut r)?;
                let death = if read_bool(&mut r)? {
                    Some((read_str(&mut r)?, read_i64(&mut r)?))
                } else {
                    None
                };
                let portal_cooldown = read_varint(&mut r)?;
                play.current_dimension = dim_name.clone();
                play.current_sections = cfg.section_count_for_dim_name(src, &dim_type_name);
                play.current_min_y = cfg.min_y_for_dim_name(src, &dim_type_name);
                let spawn = CommonSpawnInfo {
                    dim_type_id: cfg.dimension_id_for_name(dst, &dim_type_name),
                    dim_type_name,
                    dim_name,
                    hashed_seed,
                    gamemode: gm,
                    prev_gamemode: prev_gm,
                    is_debug,
                    is_flat,
                    death,
                    portal_cooldown,
                    sea_level: 63,
                };
                (
                    worlds,
                    max_players,
                    view_distance,
                    simulation_distance,
                    reduced_debug,
                    respawn_screen,
                    false,
                    spawn,
                    false,
                    false,
                )
            } else {
                let n_lvl = read_count(&mut r, 4096)?;
                let mut worlds = Vec::with_capacity(bounded_cap(n_lvl, r.len(), 2));
                for _ in 0..n_lvl {
                    worlds.push(read_str(&mut r)?);
                }
                let max_players = read_varint(&mut r)?;
                let view_distance = read_varint(&mut r)?;
                let simulation_distance = read_varint(&mut r)?;
                let reduced_debug = read_bool(&mut r)?;
                let respawn_screen = read_bool(&mut r)?;
                let limited_crafting = read_bool(&mut r)?;
                let spawn = read_common_spawn_info(&mut r, src, dst, cfg, play)?;
                let online_mode = if src >= ProtocolVersion::V26_2 {
                    read_bool(&mut r)?
                } else {
                    false
                };
                let enforces_secure = if src >= ProtocolVersion::V1_20_5 {
                    read_bool(&mut r)?
                } else {
                    false
                };
                (
                    worlds,
                    max_players,
                    view_distance,
                    simulation_distance,
                    reduced_debug,
                    respawn_screen,
                    limited_crafting,
                    spawn,
                    online_mode,
                    enforces_secure,
                )
            };

            play.gamemode = spawn.gamemode.clamp(0, 3) as u8;

            // Encode target Login
            player_eid.encode(&mut out);
            write_bool(&mut out, hardcore);
            if dst == ProtocolVersion::V1_20 {
                (spawn.gamemode as u8).encode(&mut out);
                spawn.prev_gamemode.map_or(-1i8, |v| v as i8).encode(&mut out);
                write_varint(&mut out, worlds.len() as i32);
                for w in &worlds {
                    write_str(&mut out, w);
                }
                let codec = build_legacy_registry_codec_nbt(ProtocolVersion::V1_20);
                try_write_nbt_ver(&mut out, &codec, dst)?;
                write_str(&mut out, &spawn.dim_type_name);
                write_str(&mut out, &spawn.dim_name);
                spawn.hashed_seed.encode(&mut out);
                write_varint(&mut out, max_players);
                write_varint(&mut out, view_distance);
                write_varint(&mut out, simulation_distance);
                write_bool(&mut out, reduced_debug);
                write_bool(&mut out, respawn_screen);
                write_bool(&mut out, spawn.is_debug);
                write_bool(&mut out, spawn.is_flat);
                write_bool(&mut out, spawn.death.is_some());
                if let Some((ref ddim, dpos)) = spawn.death {
                    write_str(&mut out, ddim);
                    dpos.encode(&mut out);
                }
                write_varint(&mut out, spawn.portal_cooldown);

                let mut pkts = vec![(dst_id, out)];
                // Emit buffered Configuration UpdateTags right after Play Login for 1.20.1 clients!
                if let Some(ref tags_body) = cfg.deferred_play_update_tags
                    && let Some(tags_id) = maps.play_s2c(dst, PlayClientbound::UpdateTags)
                {
                    pkts.push((tags_id, tags_body.clone()));
                }
                return Ok(pkts);
            }

            write_varint(&mut out, worlds.len() as i32);
            for w in &worlds {
                write_str(&mut out, w);
            }
            write_varint(&mut out, max_players);
            write_varint(&mut out, view_distance);
            write_varint(&mut out, simulation_distance);
            write_bool(&mut out, reduced_debug);
            write_bool(&mut out, respawn_screen);
            write_bool(&mut out, limited_crafting);
            write_common_spawn_info(&mut out, dst, &spawn)?;
            if dst >= ProtocolVersion::V26_2 {
                write_bool(&mut out, online_mode);
            }
            if dst >= ProtocolVersion::V1_20_5 {
                write_bool(&mut out, enforces_secure);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::Respawn => {
            play.entity_types.clear();
            play.entity_types
                .insert(play.player_entity_id, "minecraft:player".to_owned());
            play.pending_teleports.clear();
            play.teleport_echo = None;
            play.open_container = None;
            play.neg_jump_boost_active = false;
            play.suppress_next_main_swing = false;
            play.forward_next_main_swing = false;
            play.is_mining = false;
            play.needs_synthetic_player_loaded =
                src >= ProtocolVersion::V1_21_4 && dst < ProtocolVersion::V1_21_4;
            let (spawn, data_to_keep) = if src == ProtocolVersion::V1_20 {
                let dim_type_name = read_str(&mut r)?;
                let dim_name = read_str(&mut r)?;
                let hashed_seed = read_i64(&mut r)?;
                let gamemode = read_u8(&mut r)? as i32;
                let prev_raw = read_i8(&mut r)?;
                let prev_gamemode = if prev_raw < 0 { None } else { Some(prev_raw as i32) };
                let is_debug = read_bool(&mut r)?;
                let is_flat = read_bool(&mut r)?;
                let data_to_keep = read_u8(&mut r)?;
                let death = if read_bool(&mut r)? {
                    Some((read_str(&mut r)?, read_i64(&mut r)?))
                } else {
                    None
                };
                let portal_cooldown = read_varint(&mut r)?;
                play.current_dimension = dim_name.clone();
                play.current_sections = cfg.section_count_for_dim_name(src, &dim_type_name);
                play.current_min_y = cfg.min_y_for_dim_name(src, &dim_type_name);
                (
                    CommonSpawnInfo {
                        dim_type_id: cfg.dimension_id_for_name(dst, &dim_type_name),
                        dim_type_name,
                        dim_name,
                        hashed_seed,
                        gamemode,
                        prev_gamemode,
                        is_debug,
                        is_flat,
                        death,
                        portal_cooldown,
                        sea_level: 63,
                    },
                    data_to_keep,
                )
            } else {
                let spawn = read_common_spawn_info(&mut r, src, dst, cfg, play)?;
                let data_to_keep = read_u8(&mut r)?;
                (spawn, data_to_keep)
            };
            play.gamemode = spawn.gamemode.clamp(0, 3) as u8;

            if dst == ProtocolVersion::V1_20 {
                write_str(&mut out, &spawn.dim_type_name);
                write_str(&mut out, &spawn.dim_name);
                spawn.hashed_seed.encode(&mut out);
                (spawn.gamemode as u8).encode(&mut out);
                spawn.prev_gamemode.map_or(-1i8, |v| v as i8).encode(&mut out);
                write_bool(&mut out, spawn.is_debug);
                write_bool(&mut out, spawn.is_flat);
                data_to_keep.encode(&mut out);
                write_bool(&mut out, spawn.death.is_some());
                if let Some((ref ddim, dpos)) = spawn.death {
                    write_str(&mut out, ddim);
                    dpos.encode(&mut out);
                }
                write_varint(&mut out, spawn.portal_cooldown);
            } else {
                write_common_spawn_info(&mut out, dst, &spawn)?;
                data_to_keep.encode(&mut out);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::ForgetLevelChunk => {
            let src_763 = src == ProtocolVersion::V1_20;
            let dst_763 = dst == ProtocolVersion::V1_20;
            if src_763 == dst_763 {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            // 1.20.1: (chunk_x: i32, chunk_z: i32) <-> 1.20.2+: (chunk_z: i32, chunk_x: i32)
            let a = read_i32(&mut r)?;
            let b = read_i32(&mut r)?;
            b.encode(&mut out);
            a.encode(&mut out);
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::LevelChunkWithLight => {
            translate_level_chunk_with_light_with_min_y(
                &mut r,
                &mut out,
                src,
                dst,
                play.sections(),
                play.min_y(),
                cfg.biome_map(),
            )?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::LightUpdate => {
            translate_light_update(&mut r, &mut out, src, dst)?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::ChunksBiomes => {
            translate_chunks_biomes(&mut r, &mut out, src, dst, cfg.biome_map())?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::BlockUpdate => {
            translate_block_update(&mut r, &mut out, src, dst)?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::SectionBlocksUpdate => {
            translate_section_blocks_update(&mut r, &mut out, src, dst)?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::BlockEvent => {
            if translate_block_event(&mut r, &mut out, src, dst)? {
                Ok(vec![(dst_id, out)])
            } else {
                Ok(Vec::new())
            }
        }

        PlayClientbound::BlockEntityData => {
            if translate_block_entity_data(&mut r, &mut out, src, dst)? {
                Ok(vec![(dst_id, out)])
            } else {
                Ok(Vec::new())
            }
        }

        PlayClientbound::LevelEvent => {
            let bodies = translate_level_event_packets(&mut r, src, dst, Some(cfg))?;
            Ok(bodies.into_iter().map(|b| (dst_id, b)).collect())
        }

        PlayClientbound::GameEvent => {
            if !body.is_empty() && body[0] == 3 && body.len() >= 5 {
                let gm = f32::from_be_bytes([body[1], body[2], body[3], body[4]]);
                if gm.is_finite() {
                    play.gamemode = (gm.round() as i32).clamp(0, 3) as u8;
                }
            }
            if src == dst || body.is_empty() {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let event = body[0];
            // Event 13 (`LEVEL_CHUNKS_LOAD_START`) was added in 1.20.3 (765).
            if event == 13 && dst <= ProtocolVersion::V1_20_2 {
                return Ok(Vec::new());
            }
            Ok(vec![(dst_id, body.to_vec())])
        }

        PlayClientbound::AddEntity => {
            let eid = read_varint(&mut r)?;
            let uuid = read_uuid(&mut r)?;
            let src_et = read_varint(&mut r)?;
            let x = read_f64(&mut r)?;
            let y = read_f64(&mut r)?;
            let z = read_f64(&mut r)?;

            let (vel, pitch, yaw, head_yaw, mut data) = if src >= ProtocolVersion::V1_21_9 {
                let vel = read_lp_vec3(&mut r)?;
                let pitch = read_i8(&mut r)?;
                let yaw = read_i8(&mut r)?;
                let head_yaw = read_i8(&mut r)?;
                let data = read_varint(&mut r)?;
                (vel, pitch, yaw, head_yaw, data)
            } else {
                let pitch = read_i8(&mut r)?;
                let yaw = read_i8(&mut r)?;
                let head_yaw = read_i8(&mut r)?;
                let data = read_varint(&mut r)?;
                let vel = read_vec3i16_velocity(&mut r)?;
                (vel, pitch, yaw, head_yaw, data)
            };

            let et_name = maps
                .registry_name(RegistryKind::EntityType, src, src_et)
                .unwrap_or("minecraft:pig");
            const MAX_TRACKED_ENTITIES: usize = 65_536;
            if play.entity_types.len() < MAX_TRACKED_ENTITIES || play.entity_types.contains_key(&eid) {
                play.entity_types.insert(eid, et_name.to_owned());
            }

            // 1.20.2+ AddEntity(player) -> 1.20.1 AddPlayer (+ RotateHead so players don't spawn facing south)
            if dst == ProtocolVersion::V1_20
                && et_name == "minecraft:player"
                && let Some(ap_id) = maps.play_s2c(dst, PlayClientbound::AddPlayer)
            {
                write_varint(&mut out, eid);
                uuid.encode(&mut out);
                x.encode(&mut out);
                y.encode(&mut out);
                z.encode(&mut out);
                yaw.encode(&mut out);
                pitch.encode(&mut out);
                let mut pkts = vec![(ap_id, out)];
                if head_yaw != yaw
                    && let Some(rh_id) = maps.play_s2c(dst, PlayClientbound::RotateHead)
                {
                    let mut rh = Vec::with_capacity(6);
                    write_varint(&mut rh, eid);
                    head_yaw.encode(&mut rh);
                    pkts.push((rh_id, rh));
                }
                return Ok(pkts);
            }

            // 1.21.5+ AddEntity(experience_orb) -> <=1.21.4 AddExperienceOrb!
            if dst <= ProtocolVersion::V1_21_4
                && et_name == "minecraft:experience_orb"
                && let Some(orb_id) = maps.play_s2c(dst, PlayClientbound::AddExperienceOrb)
            {
                write_varint(&mut out, eid);
                x.encode(&mut out);
                y.encode(&mut out);
                z.encode(&mut out);
                (data as i16).encode(&mut out);
                return Ok(vec![(orb_id, out)]);
            }

            if et_name == "minecraft:falling_block" {
                data = maps.map_block_state(src, dst, data);
            }

            let Some(dst_et) = maps.map_registry(RegistryKind::EntityType, src, dst, src_et) else {
                play.entity_types.remove(&eid);
                return Ok(Vec::new());
            };

            write_varint(&mut out, eid);
            uuid.encode(&mut out);
            write_varint(&mut out, dst_et);
            x.encode(&mut out);
            y.encode(&mut out);
            z.encode(&mut out);
            if dst >= ProtocolVersion::V1_21_9 {
                write_lp_vec3(&mut out, vel);
                pitch.encode(&mut out);
                yaw.encode(&mut out);
                head_yaw.encode(&mut out);
                write_varint(&mut out, data);
            } else {
                pitch.encode(&mut out);
                yaw.encode(&mut out);
                head_yaw.encode(&mut out);
                write_varint(&mut out, data);
                write_vec3i16_velocity(&mut out, vel);
            }
            let mut pkts = vec![(dst_id, out)];
            // Downgraded `cushion` (`<= 26.2`) / `ominous_item_spawner` (`<= 1.20.4`) -> `armor_stand`:
            // immediately set `INVISIBLE (0x20)` (index 0) and `MARKER (0x10)` (index 15) so clients
            // never render visible upright armor stands in world structures.
            if dst < src
                && matches!(et_name, "minecraft:cushion" | "minecraft:ominous_item_spawner")
                && maps.registry_id_by_name(RegistryKind::EntityType, dst, et_name).is_none()
                && let Some(meta_id) = maps.play_s2c(dst, PlayClientbound::SetEntityData)
            {
                let mut m_out = Vec::with_capacity(12);
                write_varint(&mut m_out, eid);
                // Byte serializer ID is `0` across all versions 1.20.1..=26.4.
                m_out.push(0); // Entity.DATA_SHARED_FLAGS_ID
                write_varint(&mut m_out, 0); // Serializer::Byte
                m_out.push(0x20); // FLAG_INVISIBLE
                m_out.push(15); // ArmorStand.DATA_CLIENT_FLAGS
                write_varint(&mut m_out, 0); // Serializer::Byte
                m_out.push(0x10); // CLIENT_FLAG_MARKER
                m_out.push(0xFF); // terminator
                pkts.push((meta_id, m_out));
            }
            Ok(pkts)
        }

        PlayClientbound::RemoveEntities => {
            let n = read_count(&mut r, 65536)?;
            for _ in 0..n {
                let eid = read_varint(&mut r)?;
                play.entity_types.remove(&eid);
            }
            Ok(vec![(dst_id, body.to_vec())])
        }

        PlayClientbound::SetEntityMotion => {
            if (src >= ProtocolVersion::V1_21_9) == (dst >= ProtocolVersion::V1_21_9) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let eid = read_varint(&mut r)?;
            write_varint(&mut out, eid);
            let vel = if src >= ProtocolVersion::V1_21_9 {
                read_lp_vec3(&mut r)?
            } else {
                read_vec3i16_velocity(&mut r)?
            };
            if dst >= ProtocolVersion::V1_21_9 {
                write_lp_vec3(&mut out, vel);
            } else {
                write_vec3i16_velocity(&mut out, vel);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::MoveEntityPos => {
            if (src >= ProtocolVersion::V26_3) == (dst >= ProtocolVersion::V26_3)
                && (src >= ProtocolVersion::V26_4) == (dst >= ProtocolVersion::V26_4)
            {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let eid = read_varint(&mut r)?;
            let (delta, on_ground) = read_move_delta(&mut r, src)?;
            write_varint(&mut out, eid);
            write_move_delta(&mut out, dst, &delta, on_ground);
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::MoveEntityPosRot => {
            if (src >= ProtocolVersion::V26_3) == (dst >= ProtocolVersion::V26_3)
                && (src >= ProtocolVersion::V26_4) == (dst >= ProtocolVersion::V26_4)
            {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let eid = read_varint(&mut r)?;
            let (delta, yaw, pitch, on_ground) = if src >= ProtocolVersion::V26_3 {
                let (delta, og) = read_move_delta(&mut r, src)?;
                let yaw = read_i8(&mut r)?;
                let pitch = read_i8(&mut r)?;
                (delta, yaw, pitch, og)
            } else {
                let xa = read_i16(&mut r)?;
                let ya = read_i16(&mut r)?;
                let za = read_i16(&mut r)?;
                let yaw = read_i8(&mut r)?;
                let pitch = read_i8(&mut r)?;
                let og = read_bool(&mut r)?;
                (VecDeltaWire::Linear { xa, ya, za }, yaw, pitch, og)
            };
            write_varint(&mut out, eid);
            if dst >= ProtocolVersion::V26_3 {
                write_move_delta(&mut out, dst, &delta, on_ground);
                yaw.encode(&mut out);
                pitch.encode(&mut out);
            } else {
                let (xa, ya, za) = delta.total_delta();
                xa.encode(&mut out);
                ya.encode(&mut out);
                za.encode(&mut out);
                yaw.encode(&mut out);
                pitch.encode(&mut out);
                write_bool(&mut out, on_ground);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::MoveEntityRot => {
            if (src >= ProtocolVersion::V26_3) == (dst >= ProtocolVersion::V26_3) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let eid = read_varint(&mut r)?;
            let (yaw, pitch, on_ground) = if src >= ProtocolVersion::V26_3 {
                let og = read_bool(&mut r)?;
                let yaw = read_i8(&mut r)?;
                let pitch = read_i8(&mut r)?;
                (yaw, pitch, og)
            } else {
                let yaw = read_i8(&mut r)?;
                let pitch = read_i8(&mut r)?;
                let og = read_bool(&mut r)?;
                (yaw, pitch, og)
            };
            write_varint(&mut out, eid);
            if dst >= ProtocolVersion::V26_3 {
                write_bool(&mut out, on_ground);
                yaw.encode(&mut out);
                pitch.encode(&mut out);
            } else {
                yaw.encode(&mut out);
                pitch.encode(&mut out);
                write_bool(&mut out, on_ground);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::EntityPositionSync => {
            if (src >= ProtocolVersion::V26_3) == (dst >= ProtocolVersion::V26_3)
                && (src >= ProtocolVersion::V26_4) == (dst >= ProtocolVersion::V26_4)
            {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let eid = read_varint(&mut r)?;
            let (path, dx, dy, dz, yaw, pitch, head_yaw, on_ground) = if src >= ProtocolVersion::V26_3 {
                let path = read_position_path_wire(&mut r, src)?;
                let yaw = read_f32(&mut r)?;
                let pitch = read_f32(&mut r)?;
                let head_yaw = if src >= ProtocolVersion::V26_4 {
                    read_f32(&mut r)?
                } else {
                    yaw
                };
                let og = read_bool(&mut r)?;
                (path, 0.0, 0.0, 0.0, yaw, pitch, head_yaw, og)
            } else {
                let x = read_f64(&mut r)?;
                let y = read_f64(&mut r)?;
                let z = read_f64(&mut r)?;
                let dx = read_f64(&mut r)?;
                let dy = read_f64(&mut r)?;
                let dz = read_f64(&mut r)?;
                let yaw = read_f32(&mut r)?;
                let pitch = read_f32(&mut r)?;
                let og = read_bool(&mut r)?;
                (PositionPathWire::Linear { x, y, z }, dx, dy, dz, yaw, pitch, yaw, og)
            };
            let (x, y, z) = path.end_position();
            write_varint(&mut out, eid);
            if dst >= ProtocolVersion::V26_3 {
                write_position_path_wire(&mut out, dst, &path);
                yaw.encode(&mut out);
                pitch.encode(&mut out);
                if dst >= ProtocolVersion::V26_4 {
                    head_yaw.encode(&mut out);
                }
                write_bool(&mut out, on_ground);
            } else {
                x.encode(&mut out);
                y.encode(&mut out);
                z.encode(&mut out);
                dx.encode(&mut out);
                dy.encode(&mut out);
                dz.encode(&mut out);
                yaw.encode(&mut out);
                pitch.encode(&mut out);
                write_bool(&mut out, on_ground);
            }
            let mut packets = vec![(dst_id, out)];
            push_translated_rotate_head(
                &mut packets,
                maps,
                dst,
                eid,
                yaw,
                head_yaw,
                src >= ProtocolVersion::V26_4 && dst < ProtocolVersion::V26_4,
            );
            Ok(packets)
        }

        PlayClientbound::SetEntityData => {
            let mut peek = body;
            let eid = read_varint(&mut peek).unwrap_or(0);
            let et_name = play.entity_types.get(&eid).map(String::as_str);
            translate_set_entity_data_with_cfg(&mut r, &mut out, src, dst, et_name, Some(cfg))?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::TeleportEntity => {
            let src_new = src >= ProtocolVersion::V1_21_2;
            let dst_new = dst >= ProtocolVersion::V1_21_2;
            if src_new == dst_new {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let eid = read_varint(&mut r)?;
            write_varint(&mut out, eid);
            if src_new {
                // 1.21.2+ (x,y,z, dx,dy,dz, yaw: f32, pitch: f32, flags: i32, on_ground) -> <=1.21.1
                let x = read_f64(&mut r)?;
                let y = read_f64(&mut r)?;
                let z = read_f64(&mut r)?;
                let _dx = read_f64(&mut r)?;
                let _dy = read_f64(&mut r)?;
                let _dz = read_f64(&mut r)?;
                let yaw = read_f32(&mut r)?;
                let pitch = read_f32(&mut r)?;
                let _flags = read_i32(&mut r)?;
                let og = read_bool(&mut r)?;
                x.encode(&mut out);
                y.encode(&mut out);
                z.encode(&mut out);
                pack_angle_byte(yaw).encode(&mut out);
                pack_angle_byte(pitch).encode(&mut out);
                write_bool(&mut out, og);
            } else {
                // <=1.21.1 (x,y,z, yaw: i8, pitch: i8, on_ground) -> 1.21.2+
                let x = read_f64(&mut r)?;
                let y = read_f64(&mut r)?;
                let z = read_f64(&mut r)?;
                let yaw = read_i8(&mut r)? as f32 * 360.0 / 256.0;
                let pitch = read_i8(&mut r)? as f32 * 360.0 / 256.0;
                let og = read_bool(&mut r)?;
                x.encode(&mut out);
                y.encode(&mut out);
                z.encode(&mut out);
                0.0f64.encode(&mut out);
                0.0f64.encode(&mut out);
                0.0f64.encode(&mut out);
                yaw.encode(&mut out);
                pitch.encode(&mut out);
                0i32.encode(&mut out); // absolute flags
                write_bool(&mut out, og);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::UpdateAttributes => {
            let eid = read_varint(&mut r)?;
            let n = read_count(&mut r, 4096)?;
            type AttrMod = (Option<Uuid>, String, f64, i8);
            let mut kept: Vec<(i32, String, f64, Vec<AttrMod>)> =
                Vec::with_capacity(bounded_cap(n, r.len(), 10));
            for _ in 0..n {
                let src_aid_opt = if src <= ProtocolVersion::V1_20_3 {
                    let aname = read_str(&mut r)?;
                    maps.registry_id_by_name(RegistryKind::Attribute, src, &aname)
                } else {
                    Some(read_varint(&mut r)?)
                };
                let base = read_f64(&mut r)?;
                let nm = read_count(&mut r, 4096)?;
                let mut mods = Vec::with_capacity(bounded_cap(nm, r.len(), 10));
                for _ in 0..nm {
                    let (uopt, mid) = if src <= ProtocolVersion::V1_20_5 {
                        let u = read_uuid(&mut r)?;
                        (Some(u), format!("beichen:mod_{}", u.simple()))
                    } else {
                        (None, read_str(&mut r)?)
                    };
                    let amt = read_f64(&mut r)?;
                    let op = read_i8(&mut r)?;
                    mods.push((uopt, mid, amt, op));
                }
                if let Some(mapped) = src_aid_opt
                    .and_then(|aid| maps.map_registry(RegistryKind::Attribute, src, dst, aid))
                {
                    let dst_name = maps
                        .registry_name(RegistryKind::Attribute, dst, mapped)
                        .unwrap_or("minecraft:generic.max_health")
                        .to_owned();
                    kept.push((mapped, dst_name, base, mods));
                }
            }
            if kept.is_empty() && n > 0 {
                return Ok(Vec::new());
            }
            write_varint(&mut out, eid);
            write_varint(&mut out, kept.len() as i32);
            for (aid, aname, base, mods) in kept {
                if dst <= ProtocolVersion::V1_20_3 {
                    write_str(&mut out, &aname);
                } else {
                    write_varint(&mut out, aid);
                }
                base.encode(&mut out);
                write_varint(&mut out, mods.len() as i32);
                for (uopt, mid, amt, op) in mods {
                    if dst <= ProtocolVersion::V1_20_5 {
                        let u = uopt
                            .or_else(|| {
                                mid.strip_prefix("beichen:mod_")
                                    .and_then(|hex| Uuid::parse_str(hex).ok())
                            })
                            .unwrap_or_else(|| Uuid::new_v3(&Uuid::NAMESPACE_OID, mid.as_bytes()));
                        u.encode(&mut out);
                    } else {
                        write_str(&mut out, &mid);
                    }
                    amt.encode(&mut out);
                    op.encode(&mut out);
                }
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::Animate => {
            if (src >= ProtocolVersion::V26_3) == (dst >= ProtocolVersion::V26_3) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let eid = read_varint(&mut r)?;
            let act = read_u8(&mut r)?;
            if src >= ProtocolVersion::V26_3 {
                // 26.3 -> <=26.2: 0=WAKE_UP->2, 1=CRIT->4, 2=MAGIC_CRIT->5
                let mapped = match act {
                    0 => 2u8,
                    1 => 4u8,
                    2 => 5u8,
                    _ => return Ok(Vec::new()),
                };
                write_varint(&mut out, eid);
                mapped.encode(&mut out);
                Ok(vec![(dst_id, out)])
            } else {
                // <=26.2 -> 26.3: 0/3 -> SwingAnimation, 2->0, 4->1, 5->2
                match act {
                    0 | 3 => {
                        if let Some(sw_id) = maps.play_s2c(dst, PlayClientbound::SwingAnimation) {
                            write_varint(&mut out, eid);
                            write_varint(&mut out, if act == 0 { 0 } else { 1 });
                            write_varint(&mut out, 1); // WHACK
                            write_varint(&mut out, 6);
                            return Ok(vec![(sw_id, out)]);
                        }
                        Ok(Vec::new())
                    }
                    2 => {
                        write_varint(&mut out, eid);
                        0u8.encode(&mut out);
                        Ok(vec![(dst_id, out)])
                    }
                    4 => {
                        write_varint(&mut out, eid);
                        1u8.encode(&mut out);
                        Ok(vec![(dst_id, out)])
                    }
                    5 => {
                        write_varint(&mut out, eid);
                        2u8.encode(&mut out);
                        Ok(vec![(dst_id, out)])
                    }
                    _ => Ok(Vec::new()),
                }
            }
        }

        PlayClientbound::LevelParticles => {
            // Decode into unified representation across 763..=765 / 766..=768 / 769..=776 / 777
            let (
                dst_part_id,
                dst_part_extra,
                long_dist,
                always_show,
                x,
                y,
                z,
                ox,
                oy,
                oz,
                vx,
                vy,
                vz,
                count,
                rand_ty,
            ) = if src >= ProtocolVersion::V26_3 {
                let src_pid = read_varint(&mut r)?;
                let (dpid, extra) = translate_particle_split_with_cfg(src_pid, &mut r, src, dst, Some(cfg))?;
                let long_dist = read_bool(&mut r)?;
                let always_show = read_bool(&mut r)?;
                let x = read_f64(&mut r)?;
                let y = read_f64(&mut r)?;
                let z = read_f64(&mut r)?;
                let ox = read_f32(&mut r)?;
                let oy = read_f32(&mut r)?;
                let oz = read_f32(&mut r)?;
                let vx = read_f32(&mut r)?;
                let vy = read_f32(&mut r)?;
                let vz = read_f32(&mut r)?;
                let count = read_varint(&mut r)?;
                let rand_ty = read_varint(&mut r)?;
                (dpid, extra, long_dist, always_show, x, y, z, ox, oy, oz, vx, vy, vz, count, rand_ty)
            } else if src <= ProtocolVersion::V1_20_3 {
                let src_pid = read_varint(&mut r)?;
                let long_dist = read_bool(&mut r)?;
                let x = read_f64(&mut r)?;
                let y = read_f64(&mut r)?;
                let z = read_f64(&mut r)?;
                let ox = read_f32(&mut r)?;
                let oy = read_f32(&mut r)?;
                let oz = read_f32(&mut r)?;
                let speed = read_f32(&mut r)?;
                let count = read_i32(&mut r)?;
                let (dpid, extra) = translate_particle_split_with_cfg(src_pid, &mut r, src, dst, Some(cfg))?;
                (dpid, extra, long_dist, false, x, y, z, ox, oy, oz, speed, speed, speed, count, 0)
            } else {
                let long_dist = read_bool(&mut r)?;
                let always_show = if src >= ProtocolVersion::V1_21_4 {
                    read_bool(&mut r)?
                } else {
                    false
                };
                let x = read_f64(&mut r)?;
                let y = read_f64(&mut r)?;
                let z = read_f64(&mut r)?;
                let ox = read_f32(&mut r)?;
                let oy = read_f32(&mut r)?;
                let oz = read_f32(&mut r)?;
                let speed = read_f32(&mut r)?;
                let count = read_i32(&mut r)?;
                let src_pid = read_varint(&mut r)?;
                let (dpid, extra) = translate_particle_split_with_cfg(src_pid, &mut r, src, dst, Some(cfg))?;
                (dpid, extra, long_dist, always_show, x, y, z, ox, oy, oz, speed, speed, speed, count, 0)
            };

            if dst >= ProtocolVersion::V26_3 {
                write_varint(&mut out, dst_part_id);
                out.extend_from_slice(&dst_part_extra);
                write_bool(&mut out, long_dist);
                write_bool(&mut out, always_show);
                x.encode(&mut out);
                y.encode(&mut out);
                z.encode(&mut out);
                ox.encode(&mut out);
                oy.encode(&mut out);
                oz.encode(&mut out);
                vx.encode(&mut out);
                vy.encode(&mut out);
                vz.encode(&mut out);
                write_varint(&mut out, count);
                write_varint(&mut out, rand_ty);
            } else if dst <= ProtocolVersion::V1_20_3 {
                write_varint(&mut out, dst_part_id);
                write_bool(&mut out, long_dist);
                x.encode(&mut out);
                y.encode(&mut out);
                z.encode(&mut out);
                ox.encode(&mut out);
                oy.encode(&mut out);
                oz.encode(&mut out);
                vx.max(vy).max(vz).encode(&mut out);
                count.encode(&mut out);
                out.extend_from_slice(&dst_part_extra);
            } else {
                write_bool(&mut out, long_dist);
                if dst >= ProtocolVersion::V1_21_4 {
                    write_bool(&mut out, always_show);
                }
                x.encode(&mut out);
                y.encode(&mut out);
                z.encode(&mut out);
                ox.encode(&mut out);
                oy.encode(&mut out);
                oz.encode(&mut out);
                vx.max(vy).max(vz).encode(&mut out);
                count.encode(&mut out);
                write_varint(&mut out, dst_part_id);
                out.extend_from_slice(&dst_part_extra);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::Explode => {
            let x = read_f64(&mut r)?;
            let y = read_f64(&mut r)?;
            let z = read_f64(&mut r)?;

            let mut radius = 4.0f32;
            let mut block_count = 0i32;
            let mut affected_blocks: Vec<[i8; 3]> = Vec::new();
            let mut kb: Option<(f64, f64, f64)> = None;
            let mut block_interaction = 1i32; // DESTROY
            let mut small_part_out = Vec::new();
            let mut large_part_out = Vec::new();
            let mut sound_out = Vec::new();
            let mut bp_out = Vec::new();
            let mut bp_count = 0i32;
            let mut play_sound = true;

            if src <= ProtocolVersion::V1_21 {
                radius = read_f32(&mut r)?;
                let nb = read_count(&mut r, 65536)?;
                block_count = nb as i32;
                affected_blocks.reserve(bounded_cap(nb, r.len(), 3));
                for _ in 0..nb {
                    affected_blocks.push([read_i8(&mut r)?, read_i8(&mut r)?, read_i8(&mut r)?]);
                }
                let kx = read_f32(&mut r)? as f64;
                let ky = read_f32(&mut r)? as f64;
                let kz = read_f32(&mut r)? as f64;
                if kx != 0.0 || ky != 0.0 || kz != 0.0 {
                    kb = Some((kx, ky, kz));
                }
                if src >= ProtocolVersion::V1_20_3 {
                    block_interaction = read_varint(&mut r)?;
                    translate_particle_with_cfg(&mut r, &mut small_part_out, src, dst, Some(cfg))?;
                    translate_particle_with_cfg(&mut r, &mut large_part_out, src, dst, Some(cfg))?;
                    if src == ProtocolVersion::V1_20_3 {
                        // 1.20.4 encodes SoundEvent inline (`Identifier + Option<f32>`), without holder prefix!
                        let sname = read_str(&mut r)?;
                        let has_range = read_bool(&mut r)?;
                        let range = if has_range { Some(read_f32(&mut r)?) } else { None };
                        if dst == ProtocolVersion::V1_20_3 {
                            write_str(&mut sound_out, &sname);
                            write_bool(&mut sound_out, has_range);
                            if let Some(rv) = range {
                                rv.encode(&mut sound_out);
                            }
                        } else if dst >= ProtocolVersion::V1_20_5 {
                            write_varint(&mut sound_out, 0);
                            write_str(&mut sound_out, &sname);
                            write_bool(&mut sound_out, has_range);
                            if let Some(rv) = range {
                                rv.encode(&mut sound_out);
                            }
                        }
                    } else if dst == ProtocolVersion::V1_20_3 {
                        let raw_s = read_varint(&mut r)?;
                        if raw_s == 0 {
                            copy_str(&mut r, &mut sound_out)?;
                            let hr = read_bool(&mut r)?;
                            write_bool(&mut sound_out, hr);
                            if hr {
                                copy_bytes(&mut r, &mut sound_out, 4)?;
                            }
                        } else {
                            write_str(&mut sound_out, "minecraft:entity.generic.explode");
                            write_bool(&mut sound_out, false);
                        }
                    } else {
                        let _ = try_translate_sound_holder(&mut r, &mut sound_out, src, dst)?;
                    }
                }
            } else {
                if src >= ProtocolVersion::V1_21_9 {
                    radius = read_f32(&mut r)?;
                    block_count = read_i32(&mut r)?;
                }
                if src < ProtocolVersion::V26_4 && read_bool(&mut r)? {
                    kb = Some((read_f64(&mut r)?, read_f64(&mut r)?, read_f64(&mut r)?));
                }
                let has_part = if src >= ProtocolVersion::V26_4 {
                    read_bool(&mut r)?
                } else {
                    true
                };
                if has_part {
                    translate_particle_with_cfg(&mut r, &mut small_part_out, src, dst, Some(cfg))?;
                    large_part_out = small_part_out.clone();
                }
                let has_sound = if src >= ProtocolVersion::V26_4 {
                    read_bool(&mut r)?
                } else {
                    true
                };
                if has_sound {
                    if dst == ProtocolVersion::V1_20_3 {
                        let raw_s = read_varint(&mut r)?;
                        if raw_s == 0 {
                            copy_str(&mut r, &mut sound_out)?;
                            let hr = read_bool(&mut r)?;
                            write_bool(&mut sound_out, hr);
                            if hr {
                                copy_bytes(&mut r, &mut sound_out, 4)?;
                            }
                        } else {
                            write_str(&mut sound_out, "minecraft:entity.generic.explode");
                            write_bool(&mut sound_out, false);
                        }
                    } else {
                        let _ = try_translate_sound_holder(&mut r, &mut sound_out, src, dst)?;
                    }
                }
                if src >= ProtocolVersion::V1_21_9 {
                    let n = read_count(&mut r, 1024)?;
                    bp_count = n as i32;
                    for _ in 0..n {
                        translate_particle_with_cfg(&mut r, &mut bp_out, src, dst, Some(cfg))?;
                        copy_bytes(&mut r, &mut bp_out, 8)?;
                        write_varint(&mut bp_out, read_varint(&mut r)?);
                    }
                }
                if src >= ProtocolVersion::V26_4 {
                    play_sound = has_sound;
                } else if src >= ProtocolVersion::V26_3 {
                    play_sound = read_bool(&mut r)?;
                }
            }

            // Default explosion particle / sound when upgrading from 1.20.1..=1.20.2 or 26.4 optional None -> <=26.3
            let had_part = !small_part_out.is_empty();
            let had_sound = !sound_out.is_empty();
            if small_part_out.is_empty() && dst >= ProtocolVersion::V1_20_3 && dst < ProtocolVersion::V26_4 {
                let pid = maps
                    .registry_id_by_name(RegistryKind::ParticleType, dst, "minecraft:explosion")
                    .or_else(|| maps.registry_id_by_name(RegistryKind::ParticleType, dst, "minecraft:cloud"))
                    .unwrap_or(0);
                write_varint(&mut small_part_out, pid);
                large_part_out = small_part_out.clone();
            }
            if sound_out.is_empty() && dst >= ProtocolVersion::V1_20_3 && dst < ProtocolVersion::V26_4 {
                if dst == ProtocolVersion::V1_20_3 {
                    write_str(&mut sound_out, "minecraft:entity.generic.explode");
                    write_bool(&mut sound_out, false);
                } else {
                    write_sound_holder_named_or_inline(
                        &mut sound_out,
                        dst,
                        "minecraft:entity.generic.explode",
                    );
                }
            }

            x.encode(&mut out);
            y.encode(&mut out);
            z.encode(&mut out);
            if dst <= ProtocolVersion::V1_21 {
                radius.encode(&mut out);
                write_varint(&mut out, affected_blocks.len() as i32);
                for [bx, by, bz] in affected_blocks {
                    bx.encode(&mut out);
                    by.encode(&mut out);
                    bz.encode(&mut out);
                }
                let (kx, ky, kz) = kb.unwrap_or((0.0, 0.0, 0.0));
                (kx as f32).encode(&mut out);
                (ky as f32).encode(&mut out);
                (kz as f32).encode(&mut out);
                if dst >= ProtocolVersion::V1_20_3 {
                    write_varint(&mut out, block_interaction);
                    out.extend_from_slice(&small_part_out);
                    out.extend_from_slice(&large_part_out);
                    out.extend_from_slice(&sound_out);
                }
            } else {
                if dst >= ProtocolVersion::V1_21_9 {
                    radius.encode(&mut out);
                    block_count.encode(&mut out);
                }
                if dst < ProtocolVersion::V26_4 {
                    write_bool(&mut out, kb.is_some());
                    if let Some((kx, ky, kz)) = kb {
                        kx.encode(&mut out);
                        ky.encode(&mut out);
                        kz.encode(&mut out);
                    }
                    out.extend_from_slice(&small_part_out);
                    out.extend_from_slice(&sound_out);
                } else {
                    if had_part {
                        write_bool(&mut out, true);
                        out.extend_from_slice(&small_part_out);
                    } else {
                        write_bool(&mut out, false);
                    }
                    if play_sound && had_sound {
                        write_bool(&mut out, true);
                        out.extend_from_slice(&sound_out);
                    } else {
                        write_bool(&mut out, false);
                    }
                }
                if dst >= ProtocolVersion::V1_21_9 {
                    write_varint(&mut out, bp_count);
                    out.extend_from_slice(&bp_out);
                }
                if dst >= ProtocolVersion::V26_3 && dst < ProtocolVersion::V26_4 {
                    write_bool(&mut out, play_sound);
                }
            }
            let mut pkts = vec![(dst_id, out)];
            // On <=26.3 -> 26.4, forward explosion player knockback via AddEntityMotion!
            if dst >= ProtocolVersion::V26_4
                && let Some((kx, ky, kz)) = kb
                && let Some(aem_id) = maps.play_s2c(dst, PlayClientbound::AddEntityMotion)
            {
                let mut m_out = Vec::with_capacity(16);
                write_varint(&mut m_out, play.player_entity_id);
                write_lp_vec3(&mut m_out, [kx, ky, kz]);
                pkts.push((aem_id, m_out));
            }
            Ok(pkts)
        }

        PlayClientbound::Transfer => {
            let src_264 = src >= ProtocolVersion::V26_4;
            let dst_264 = dst >= ProtocolVersion::V26_4;
            if src_264 == dst_264 {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            copy_str(&mut r, &mut out)?;
            write_varint(&mut out, read_varint(&mut r)?);
            if src_264 {
                let n = read_count(&mut r, 1024)?;
                for _ in 0..n {
                    let _ = read_str(&mut r)?;
                    let _ = read_str(&mut r)?;
                }
            }
            if dst_264 {
                write_varint(&mut out, 0);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::Sound => {
            if !try_translate_sound_holder(&mut r, &mut out, src, dst)? {
                return Ok(Vec::new());
            }
            if dst <= ProtocolVersion::V1_21_5 {
                let source = read_varint(&mut r)?;
                write_varint(&mut out, if !(0..10).contains(&source) { 0 } else { source });
            }
            out.extend_from_slice(r);
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::SoundEntity => {
            if !try_translate_sound_holder(&mut r, &mut out, src, dst)? {
                return Ok(Vec::new());
            }
            if dst <= ProtocolVersion::V1_21_5 {
                let source = read_varint(&mut r)?;
                write_varint(&mut out, if !(0..10).contains(&source) { 0 } else { source });
            }
            out.extend_from_slice(r);
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::StopSound => {
            let flags = read_u8(&mut r)?;
            out.push(flags);
            if flags & 0x01 != 0 {
                let source = read_varint(&mut r)?;
                let clamped = if dst <= ProtocolVersion::V1_21_5 && !(0..10).contains(&source) {
                    0
                } else {
                    source
                };
                write_varint(&mut out, clamped);
            }
            if flags & 0x02 != 0 {
                let name = read_str(&mut r)?;
                let mapped = crate::wire::remap_inline_sound_name(&name, src, dst);
                write_str(&mut out, &mapped);
            }
            out.extend_from_slice(r);
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::SetPlayerTeam => {
            translate_set_player_team(&mut r, &mut out, src, dst)?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::SetTime => {
            let src_mode = if src >= ProtocolVersion::V26_1 {
                2
            } else if src >= ProtocolVersion::V1_21_2 {
                1
            } else {
                0
            };
            let dst_mode = if dst >= ProtocolVersion::V26_1 {
                2
            } else if dst >= ProtocolVersion::V1_21_2 {
                1
            } else {
                0
            };
            if src_mode == dst_mode {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let game_time = read_i64(&mut r)?;
            let (day_time, tick) = match src_mode {
                2 => {
                    let n = read_count(&mut r, 256)?;
                    let mut overworld_clock: Option<(i64, bool)> = None;
                    for _ in 0..n {
                        let cid = read_varint(&mut r)?;
                        let total = read_varlong(&mut r)?;
                        let _partial = read_f32(&mut r)?;
                        let rate = read_f32(&mut r)?;
                        if cid == 0 {
                            overworld_clock = Some((total, rate != 0.0));
                        }
                    }
                    // Empty clock-map heartbeats (or non-overworld clock IDs) must NOT overwrite
                    // `<= 1.21.11` day_time with `0` (morning) — drop so client time advances smoothly!
                    let Some(clock) = overworld_clock else {
                        return Ok(Vec::new());
                    };
                    clock
                }
                1 => (read_i64(&mut r)?, read_bool(&mut r)?),
                _ => {
                    let raw = read_i64(&mut r)?;
                    if raw < 0 {
                        (raw.saturating_neg(), false)
                    } else {
                        (raw, true)
                    }
                }
            };
            game_time.encode(&mut out);
            match dst_mode {
                2 => {
                    write_varint(&mut out, 1);
                    write_varint(&mut out, 0);
                    write_varlong(&mut out, day_time.saturating_abs());
                    0.0f32.encode(&mut out);
                    (if tick { 1.0f32 } else { 0.0f32 }).encode(&mut out);
                }
                1 => {
                    day_time.saturating_abs().encode(&mut out);
                    write_bool(&mut out, tick);
                }
                _ => {
                    let v = if tick {
                        day_time.saturating_abs()
                    } else {
                        let abs = day_time.saturating_abs();
                        if abs == 0 { -1 } else { -abs }
                    };
                    v.encode(&mut out);
                }
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::SetDefaultSpawnPosition => {
            let src_rd = src >= ProtocolVersion::V1_21_9;
            let dst_rd = dst >= ProtocolVersion::V1_21_9;
            if src_rd == dst_rd {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            if src_rd {
                let _dim = read_str(&mut r)?;
                copy_bytes(&mut r, &mut out, 8)?; // pos
                copy_bytes(&mut r, &mut out, 4)?; // yaw -> angle
                let _pitch = read_f32(&mut r)?;
            } else {
                let dim = if play.current_dimension.is_empty() {
                    "minecraft:overworld"
                } else {
                    &play.current_dimension
                };
                write_str(&mut out, dim);
                copy_bytes(&mut r, &mut out, 8)?; // pos
                copy_bytes(&mut r, &mut out, 4)?; // angle -> yaw
                0.0f32.encode(&mut out); // pitch
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::PlayerRotation => {
            let src_rel = src >= ProtocolVersion::V1_21_9;
            let dst_rel = dst >= ProtocolVersion::V1_21_9;
            if src_rel == dst_rel {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            if src_rel {
                let yaw = read_f32(&mut r)?;
                let _ry = read_bool(&mut r)?;
                let pitch = read_f32(&mut r)?;
                let _rp = read_bool(&mut r)?;
                yaw.encode(&mut out);
                pitch.encode(&mut out);
            } else {
                let yaw = read_f32(&mut r)?;
                let pitch = read_f32(&mut r)?;
                yaw.encode(&mut out);
                write_bool(&mut out, false);
                pitch.encode(&mut out);
                write_bool(&mut out, false);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::PlayerPosition => {
            let src_new = src >= ProtocolVersion::V1_21_2;
            let dst_new = dst >= ProtocolVersion::V1_21_2;
            let (tid, x, y, z, dx, dy, dz, yaw, pitch, rel) = if src_new {
                let tid = read_varint(&mut r)?;
                let x = read_f64(&mut r)?;
                let y = read_f64(&mut r)?;
                let z = read_f64(&mut r)?;
                let dx = read_f64(&mut r)?;
                let dy = read_f64(&mut r)?;
                let dz = read_f64(&mut r)?;
                let yaw = read_f32(&mut r)?;
                let pitch = read_f32(&mut r)?;
                let rel = read_i32(&mut r)?;
                (tid, x, y, z, dx, dy, dz, yaw, pitch, rel)
            } else {
                let x = read_f64(&mut r)?;
                let y = read_f64(&mut r)?;
                let z = read_f64(&mut r)?;
                let yaw = read_f32(&mut r)?;
                let pitch = read_f32(&mut r)?;
                let rel = read_i8(&mut r)? as i32;
                let tid = read_varint(&mut r)?;
                (tid, x, y, z, 0.0, 0.0, 0.0, yaw, pitch, rel)
            };

            // Track pending teleport coords for <=26.2 -> 26.3 `AcceptTeleportation`!
            let (px, py, pz, pyaw, ppitch) = play.player_pos;
            let nx = if rel & 1 != 0 { px + x } else { x };
            let ny = if rel & 2 != 0 { py + y } else { y };
            let nz = if rel & 4 != 0 { pz + z } else { z };
            let (nyaw, npitch) = if src_new {
                (
                    if rel & 8 != 0 { pyaw + yaw } else { yaw },
                    if rel & 16 != 0 { ppitch + pitch } else { pitch },
                )
            } else {
                // In <=1.21.1 bit 3 (0x08) = Y_ROT (yaw), bit 4 (0x10) = X_ROT (pitch) — same bits!
                (
                    if rel & 8 != 0 { pyaw + yaw } else { yaw },
                    if rel & 16 != 0 { ppitch + pitch } else { pitch },
                )
            };
            if play.pending_teleports.len() > 64 {
                play.pending_teleports.clear();
            }
            play.pending_teleports.insert(tid, (nx, ny, nz, nyaw, npitch));
            play.player_pos = (nx, ny, nz, nyaw, npitch);

            if src_new == dst_new {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            if dst_new {
                write_varint(&mut out, tid);
                x.encode(&mut out);
                y.encode(&mut out);
                z.encode(&mut out);
                dx.encode(&mut out);
                dy.encode(&mut out);
                dz.encode(&mut out);
                yaw.encode(&mut out);
                pitch.encode(&mut out);
                (rel & 0x1F).encode(&mut out);
            } else {
                x.encode(&mut out);
                y.encode(&mut out);
                z.encode(&mut out);
                yaw.encode(&mut out);
                pitch.encode(&mut out);
                ((rel & 0x1F) as i8).encode(&mut out);
                write_varint(&mut out, tid);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::ChangeDifficulty => {
            let src_vi = src >= ProtocolVersion::V1_21_6;
            let dst_vi = dst >= ProtocolVersion::V1_21_6;
            if src_vi == dst_vi {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let diff = if src_vi { read_varint(&mut r)? } else { read_u8(&mut r)? as i32 };
            let locked = read_bool(&mut r)?;
            if dst_vi {
                write_varint(&mut out, diff);
            } else {
                (diff as u8).encode(&mut out);
            }
            write_bool(&mut out, locked);
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::PlayerChat => {
            let src_g = src >= ProtocolVersion::V1_21_5;
            let dst_g = dst >= ProtocolVersion::V1_21_5;
            let src_ct_holder = src >= ProtocolVersion::V1_21;
            let dst_ct_holder = dst >= ProtocolVersion::V1_21;
            let src_bs_bytes = src >= ProtocolVersion::V26_3;
            let dst_bs_bytes = dst >= ProtocolVersion::V26_3;
            let bs_diff = src_bs_bytes != dst_bs_bytes;
            let text_diff = crate::text::needs_text_rewrite(src, dst);
            if src_g == dst_g && src_ct_holder == dst_ct_holder && !text_diff && !bs_diff {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            if src_g {
                let _global_idx = read_varint(&mut r)?;
            }
            if dst_g {
                write_varint(&mut out, play.chat_global_index);
                play.chat_global_index = play.chat_global_index.wrapping_add(1);
            }
            if src_ct_holder == dst_ct_holder && !text_diff && !bs_diff {
                out.extend_from_slice(r);
                return Ok(vec![(dst_id, out)]);
            }
            // sender: UUID, index: VarInt
            copy_bytes(&mut r, &mut out, 16)?;
            write_varint(&mut out, read_varint(&mut r)?);
            // signature: Option<[u8; 256]>
            let has_sig = read_bool(&mut r)?;
            write_bool(&mut out, has_sig);
            if has_sig {
                copy_bytes(&mut r, &mut out, 256)?;
            }
            // body: content + timestamp + salt + last_seen
            copy_str(&mut r, &mut out)?;
            copy_bytes(&mut r, &mut out, 16)?; // timestamp + salt
            let n_prev = read_count(&mut r, 64)?;
            write_varint(&mut out, n_prev as i32);
            for _ in 0..n_prev {
                let id_p1 = read_varint(&mut r)?;
                write_varint(&mut out, id_p1);
                if id_p1 == 0 {
                    copy_bytes(&mut r, &mut out, 256)?;
                }
            }
            // unsigned_content: Option<Text>
            crate::text::copy_opt_text_nbt(&mut r, &mut out, src, dst)?;
            // filter_mask
            let fty = read_varint(&mut r)?;
            write_varint(&mut out, fty);
            if fty == 2 {
                let words = if src_bs_bytes {
                    read_bitset_bytes(&mut r)?
                } else {
                    read_bitset_longs(&mut r)?
                };
                if dst_bs_bytes {
                    write_bitset_bytes(&mut out, &words);
                } else {
                    write_bitset_longs(&mut out, &words);
                }
            }
            // ChatType.Bound
            translate_chat_type_bound(&mut r, &mut out, src, dst)?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::ContainerSetSlot => {
            let cid = read_container_id(&mut r, src)?;
            write_container_id(&mut out, dst, cid);
            let state_id = read_varint(&mut r)?;
            if cid == 0 {
                play.last_window0_state_id = state_id;
            }
            write_varint(&mut out, state_id);
            copy_bytes(&mut r, &mut out, 2)?; // slot i16
            translate_slot_with_cfg(&mut r, &mut out, src, dst, Some(cfg))?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::ContainerSetContent => {
            let cid = read_container_id_u8(&mut r, src)?;
            write_container_id_u8(&mut out, dst, cid);
            let state_id = read_varint(&mut r)?;
            if cid == 0 {
                play.last_window0_state_id = state_id;
            }
            write_varint(&mut out, state_id);
            let n = read_count(&mut r, 4096)?;
            write_varint(&mut out, n as i32);
            for _ in 0..n {
                translate_slot_with_cfg(&mut r, &mut out, src, dst, Some(cfg))?;
            }
            translate_slot_with_cfg(&mut r, &mut out, src, dst, Some(cfg))?; // carried item
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::ContainerSetData => {
            let cid = read_container_id_u8(&mut r, src)?;
            let property = read_i16(&mut r)?;
            let mut value = read_i16(&mut r)?;
            if let Some((open_cid, menu_name)) = play.open_container.as_ref()
                && *open_cid == cid
                && let Some(max_slots) = container_data_slot_cap(menu_name, dst)
                && (property < 0 || property >= max_slots)
            {
                return Ok(Vec::new());
            }
            // `EnchantmentMenu` data slots 4..=6 carry the clue enchantment
            // id in the sender's `minecraft:enchantment` id space (synced
            // index on 767+, static registry id on <=766), which the client
            // resolves in its own space. Forwarding the backend value
            // verbatim makes older clients preview a different enchantment
            // than the button applies (applied item components are remapped
            // by name in `items`), so remap the clue by registry name; an
            // enchantment the client version does not know clears the clue
            // (-1) instead of naming a wrong one.
            if src != dst
                && (4..=6).contains(&property)
                && value >= 0
                && play.open_container.as_ref().is_some_and(|(open_cid, menu_name)| {
                    *open_cid == cid
                        && menu_name.strip_prefix("minecraft:").unwrap_or(menu_name) == "enchantment"
                })
            {
                value = crate::legacy_items::resolve_enchantment_name(&maps, src, i32::from(value), Some(cfg))
                    .and_then(|name| crate::legacy_items::resolve_enchantment_id(&maps, dst, &name, Some(cfg)))
                    .and_then(|id| i16::try_from(id).ok())
                    .unwrap_or(-1);
            }
            write_container_id_u8(&mut out, dst, cid);
            property.encode(&mut out);
            value.encode(&mut out);
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::ContainerClose => {
            let cid = read_container_id_u8(&mut r, src)?;
            if play.open_container.as_ref().is_some_and(|(open_cid, _)| *open_cid == cid) {
                play.open_container = None;
            }
            write_container_id_u8(&mut out, dst, cid);
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::HorseScreenOpen | PlayClientbound::MountScreenOpen => {
            play.open_container = None;
            if (src >= ProtocolVersion::V1_21_2) == (dst >= ProtocolVersion::V1_21_2) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let cid = read_container_id_u8(&mut r, src)?;
            write_container_id_u8(&mut out, dst, cid);
            out.extend_from_slice(r);
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::SetHeldSlot => {
            let src_vi = src >= ProtocolVersion::V1_21_4;
            let dst_vi = dst >= ProtocolVersion::V1_21_4;
            if src_vi == dst_vi {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let slot = if src_vi { read_varint(&mut r)? } else { read_i8(&mut r)? as i32 };
            if dst_vi {
                write_varint(&mut out, slot);
            } else {
                (slot as i8).encode(&mut out);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::Cooldown => {
            let src_str = src >= ProtocolVersion::V1_21_2;
            let dst_str = dst >= ProtocolVersion::V1_21_2;
            match (src_str, dst_str) {
                (true, true) => Ok(vec![(dst_id, body.to_vec())]),
                (false, false) => {
                    let iid = read_varint(&mut r)?;
                    let ticks = read_varint(&mut r)?;
                    let Some(mapped) = maps.map_registry(RegistryKind::Item, src, dst, iid) else {
                        return Ok(Vec::new());
                    };
                    write_varint(&mut out, mapped);
                    write_varint(&mut out, ticks);
                    Ok(vec![(dst_id, out)])
                }
                (false, true) => {
                    let iid = read_varint(&mut r)?;
                    let ticks = read_varint(&mut r)?;
                    let name = maps
                        .registry_name(RegistryKind::Item, src, iid)
                        .unwrap_or("minecraft:ender_pearl");
                    write_str(&mut out, name);
                    write_varint(&mut out, ticks);
                    Ok(vec![(dst_id, out)])
                }
                (true, false) => {
                    let group = read_str(&mut r)?;
                    let ticks = read_varint(&mut r)?;
                    if let Some(iid) = maps.registry_id_by_name(RegistryKind::Item, dst, &group) {
                        write_varint(&mut out, iid);
                        write_varint(&mut out, ticks);
                        Ok(vec![(dst_id, out)])
                    } else {
                        Ok(Vec::new())
                    }
                }
            }
        }

        PlayClientbound::SetPlayerInventory => {
            write_varint(&mut out, read_varint(&mut r)?); // slot
            translate_slot_with_cfg(&mut r, &mut out, src, dst, Some(cfg))?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::SetCursorItem => {
            translate_slot_with_cfg(&mut r, &mut out, src, dst, Some(cfg))?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::SetEquipment => {
            let eid = read_varint(&mut r)?;
            let et_name = play.entity_types.get(&eid).map(String::as_str);
            let max_slot: u8 = if dst <= ProtocolVersion::V1_20_3 {
                5 // Mainhand..=Head only (`Body` = 6 added in 1.20.5)
            } else if dst <= ProtocolVersion::V1_21_4 {
                6 // Mainhand..=Body (`Saddle` = 7 added in 1.21.5)
            } else {
                7
            };
            let mut kept: Vec<(u8, Vec<u8>)> = Vec::with_capacity(8);
            loop {
                let slot_byte = read_u8(&mut r)?;
                let slot_id = slot_byte & 0x7F;
                let has_more = (slot_byte & 0x80) != 0;
                let mut slot_buf = Vec::with_capacity(16);
                translate_slot_with_cfg(&mut r, &mut slot_buf, src, dst, Some(cfg))?;
                let is_empty_slot = slot_buf == [0];
                let drop_unused_empty = is_empty_slot
                    && et_name.is_some_and(|et| match slot_id {
                        6 => !entity_supports_body_equipment(et),
                        7 => !entity_supports_saddle_equipment(et),
                        _ => false,
                    });
                if slot_id <= max_slot && !drop_unused_empty {
                    kept.push((slot_id, slot_buf));
                }
                if !has_more {
                    break;
                }
            }
            if kept.is_empty() {
                return Ok(Vec::new());
            }
            write_varint(&mut out, eid);
            let last = kept.len() - 1;
            for (i, (slot_id, slot_buf)) in kept.into_iter().enumerate() {
                out.push(if i < last { slot_id | 0x80 } else { slot_id });
                out.extend_from_slice(&slot_buf);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::MerchantOffers => {
            translate_merchant_offers_with_cfg(&mut r, &mut out, src, dst, Some(cfg))?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::UpdateAdvancements => {
            translate_update_advancements(&mut r, &mut out, src, dst, Some(cfg))?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::RecipeBookAdd => {
            let n = read_count(&mut r, 65536)?;
            write_varint(&mut out, n as i32);
            for _ in 0..n {
                write_varint(&mut out, read_varint(&mut r)?); // recipe_id
                translate_recipe_display_with_cfg(&mut r, &mut out, src, dst, Some(cfg))?;
                write_varint(&mut out, read_varint(&mut r)?); // group_id (optvarint)
                let cat = read_varint(&mut r)?;
                // `minecraft:recipe_book_category` has 13 vanilla entries (`0..=12`) across 1.21.2..=26.4;
                // clamp out-of-range categories to `3` (`crafting_misc`).
                let mapped_cat = if (0..=12).contains(&cat) { cat } else { 3 };
                write_varint(&mut out, mapped_cat); // category
                let has_ing = read_bool(&mut r)?;
                write_bool(&mut out, has_ing);
                if has_ing {
                    let ni = read_count(&mut r, 1024)?;
                    write_varint(&mut out, ni as i32);
                    for _ in 0..ni {
                        translate_id_set(&mut r, &mut out, src, dst, Some(RegistryKind::Item))?;
                    }
                }
                copy_bytes(&mut r, &mut out, 1)?; // flags
            }
            write_bool(&mut out, read_bool(&mut r)?); // replace
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::UpdateRecipes => {
            let src_new = src >= ProtocolVersion::V1_21_2;
            let dst_new = dst >= ProtocolVersion::V1_21_2;
            if src_new != dst_new {
                // Legacy full recipe list (<=1.21.1) and modern property_sets+stonecutter (>=1.21.2)
                // have incompatible wire formats; emit a valid empty UpdateRecipes packet so the client
                // stays cleanly in sync without a DecoderException.
                if dst_new {
                    write_varint(&mut out, 0); // 0 property sets
                    write_varint(&mut out, 0); // 0 stonecutter recipes
                } else {
                    write_varint(&mut out, 0); // 0 legacy recipes
                }
                return Ok(vec![(dst_id, out)]);
            }
            if !src_new {
                // Both <= 1.21.1: pass through if same data-component era, else send empty
                if src.has_data_components() == dst.has_data_components() && src == dst {
                    return Ok(vec![(dst_id, body.to_vec())]);
                }
                write_varint(&mut out, 0);
                return Ok(vec![(dst_id, out)]);
            }
            // property_sets: Vec<(Identifier, Vec<VarInt item_id>)>
            let n_sets = read_count(&mut r, 65536)?;
            write_varint(&mut out, n_sets as i32);
            for _ in 0..n_sets {
                copy_str(&mut r, &mut out)?;
                let ni = read_count(&mut r, 65536)?;
                let mut mapped = Vec::with_capacity(bounded_cap(ni, r.len(), 1));
                for _ in 0..ni {
                    let iid = read_varint(&mut r)?;
                    if let Some(m) = maps.map_registry(RegistryKind::Item, src, dst, iid) {
                        mapped.push(m);
                    }
                }
                write_varint(&mut out, mapped.len() as i32);
                for m in mapped {
                    write_varint(&mut out, m);
                }
            }
            // stonecutter_recipes: Vec<(IDSet<Item>, SlotDisplay)>
            let n_sc = read_count(&mut r, 65536)?;
            write_varint(&mut out, n_sc as i32);
            for _ in 0..n_sc {
                translate_id_set(&mut r, &mut out, src, dst, Some(RegistryKind::Item))?;
                translate_slot_display_with_cfg(&mut r, &mut out, src, dst, Some(cfg))?;
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::PlaceGhostRecipe => {
            let src_new = src >= ProtocolVersion::V1_21_2;
            let dst_new = dst >= ProtocolVersion::V1_21_2;
            if src_new != dst_new {
                return Ok(Vec::new());
            }
            if !src_new {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            write_varint(&mut out, read_varint(&mut r)?);
            translate_recipe_display_with_cfg(&mut r, &mut out, src, dst, Some(cfg))?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::OpenScreen => {
            let cid = read_varint(&mut r)?;
            let menu = read_varint(&mut r)?;
            let Some(mapped) = maps.map_registry(RegistryKind::Menu, src, dst, menu) else {
                return Ok(Vec::new());
            };
            let menu_name = maps.registry_name(RegistryKind::Menu, src, menu).unwrap_or("");
            play.open_container = Some((cid, menu_name.to_owned()));
            write_varint(&mut out, cid); // container_id
            write_varint(&mut out, mapped);
            crate::text::copy_text_nbt(&mut r, &mut out, src, dst)?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::UpdateMobEffect => {
            let eid = read_varint(&mut r)?;
            let eff = read_varint(&mut r)?;
            let src_eff_name = maps.registry_name(RegistryKind::MobEffect, src, eff).unwrap_or("");
            let Some(mapped) = maps.map_registry(RegistryKind::MobEffect, src, dst, eff) else {
                return Ok(Vec::new());
            };
            let src_old = src <= ProtocolVersion::V1_20_3;
            let dst_old = dst <= ProtocolVersion::V1_20_3;
            if src_old == dst_old {
                write_varint(&mut out, eid);
                write_varint(&mut out, mapped);
                if !src_old {
                    out.extend_from_slice(r);
                } else {
                    copy_bytes(&mut r, &mut out, 1)?; // amplifier: i8
                    write_varint(&mut out, read_varint(&mut r)?); // duration
                    copy_bytes(&mut r, &mut out, 1)?; // flags
                    let hf = read_bool(&mut r)?;
                    write_bool(&mut out, hf);
                    if hf {
                        copy_nbt_ver(&mut r, &mut out, src, dst)?;
                    }
                }
                return Ok(vec![(dst_id, out)]);
            } else if src_old {
                let amp_i8 = read_i8(&mut r)?;
                let dur = read_varint(&mut r)?;
                let flags = read_u8(&mut r)?;
                if read_bool(&mut r)? {
                    let _ = read_nbt_ver(&mut r, src)?;
                }
                // Emulate legacy (<=1.20.4) negative jump_boost via `jump_strength` attribute modifier
                // on >=1.20.5 clients so amp -128..-1 reduces/blocks jumping instead of launching high.
                if src_eff_name == "minecraft:jump_boost"
                    && amp_i8 < 0
                    && eid == play.player_entity_id
                    && let Some(pkt) = build_neg_jump_boost_attr_pkt(maps, dst, eid, Some(amp_i8))
                {
                    play.neg_jump_boost_active = true;
                    return Ok(vec![pkt]);
                }
                write_varint(&mut out, eid);
                write_varint(&mut out, mapped);
                write_varint(&mut out, (amp_i8 as u8) as i32);
                write_varint(&mut out, dur);
                flags.encode(&mut out);
                return Ok(vec![(dst_id, out)]);
            } else {
                let amp = read_varint(&mut r)?;
                let dur = read_varint(&mut r)?;
                let flags = read_u8(&mut r)?;
                write_varint(&mut out, eid);
                write_varint(&mut out, mapped);
                (amp.clamp(0, 255) as u8 as i8).encode(&mut out);
                write_varint(&mut out, dur);
                flags.encode(&mut out);
                write_bool(&mut out, false); // no factor_data
                return Ok(vec![(dst_id, out)]);
            }
        }

        PlayClientbound::RemoveMobEffect => {
            let eid = read_varint(&mut r)?;
            let eff = read_varint(&mut r)?;
            let src_eff_name = maps.registry_name(RegistryKind::MobEffect, src, eff).unwrap_or("");
            let Some(mapped) = maps.map_registry(RegistryKind::MobEffect, src, dst, eff) else {
                return Ok(Vec::new());
            };
            write_varint(&mut out, eid);
            write_varint(&mut out, mapped);
            let mut pkts = vec![(dst_id, out)];
            if src <= ProtocolVersion::V1_20_3
                && dst >= ProtocolVersion::V1_20_5
                && src_eff_name == "minecraft:jump_boost"
                && eid == play.player_entity_id
                && play.neg_jump_boost_active
            {
                play.neg_jump_boost_active = false;
                if let Some(pkt) = build_neg_jump_boost_attr_pkt(maps, dst, eid, None) {
                    pkts.push(pkt);
                }
            }
            Ok(pkts)
        }

        PlayClientbound::DamageEvent => {
            write_varint(&mut out, read_varint(&mut r)?); // entity_id
            let dt = read_varint(&mut r)?;
            let mapped = cfg.map_dynamic("minecraft:damage_type", dt);
            write_varint(&mut out, mapped);
            out.extend_from_slice(r);
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::AwardStats => {
            let n = read_count(&mut r, 65536)?;
            let mut kept = Vec::with_capacity(bounded_cap(n, r.len(), 3));
            for _ in 0..n {
                let cat = read_varint(&mut r)?;
                let stat = read_varint(&mut r)?;
                let val = read_varint(&mut r)?;
                let mapped_stat = match cat {
                    0 => maps.map_registry(RegistryKind::Block, src, dst, stat),
                    1..=5 => maps.map_registry(RegistryKind::Item, src, dst, stat),
                    6 | 7 => maps.map_registry(RegistryKind::EntityType, src, dst, stat),
                    8 => maps.map_registry(RegistryKind::CustomStat, src, dst, stat),
                    _ => Some(stat),
                };
                if let Some(ms) = mapped_stat {
                    kept.push((cat, ms, val));
                }
            }
            write_varint(&mut out, kept.len() as i32);
            for (c, s, v) in kept {
                write_varint(&mut out, c);
                write_varint(&mut out, s);
                write_varint(&mut out, v);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::Commands => {
            translate_commands(&mut r, &mut out, src, dst)?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::UpdateTags => {
            translate_update_tags(&mut r, &mut out, src, dst, cfg)?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::MapItemData => {
            write_varint(&mut out, read_varint(&mut r)?); // map_id
            copy_bytes(&mut r, &mut out, 2)?; // scale, locked
            let has_icons = read_bool(&mut r)?;
            write_bool(&mut out, has_icons);
            if has_icons {
                let n = read_count(&mut r, 4096)?;
                let mut icons = Vec::with_capacity(bounded_cap(n, r.len(), 5));
                for _ in 0..n {
                    let ty = read_varint(&mut r)?;
                    let x = read_i8(&mut r)?;
                    let z = read_i8(&mut r)?;
                    let rot = read_i8(&mut r)?;
                    let mut dn = Vec::new();
                    crate::text::copy_opt_text_nbt(&mut r, &mut dn, src, dst)?;
                    let mapped_ty = if src >= ProtocolVersion::V1_20_5 && dst >= ProtocolVersion::V1_20_5 {
                        // Fall back unknown newer map decorations (e.g. 26.3 explorer icons) to `target_x` (ID 4).
                        Some(
                            maps.map_registry(RegistryKind::MapDecorationType, src, dst, ty)
                                .unwrap_or(4),
                        )
                    } else if dst <= ProtocolVersion::V1_20_3 {
                        // 1.20.1..=1.20.4 icons 0..=33 match 1.20.5+ IDs 0..=33; newer icons fall back to `target_x` (4).
                        Some(if (0..=33).contains(&ty) { ty } else { 4 })
                    } else {
                        Some(ty.max(0))
                    };
                    if let Some(mty) = mapped_ty {
                        icons.push((mty, x, z, rot, dn));
                    }
                }
                write_varint(&mut out, icons.len() as i32);
                for (ty, x, z, rot, dn) in icons {
                    write_varint(&mut out, ty);
                    x.encode(&mut out);
                    z.encode(&mut out);
                    rot.encode(&mut out);
                    out.extend_from_slice(&dn);
                }
            }
            out.extend_from_slice(r);
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::SystemChat => {
            if !crate::text::needs_text_rewrite(src, dst) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            crate::text::copy_text_nbt(&mut r, &mut out, src, dst)?;
            out.extend_from_slice(r); // overlay: bool
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::DisguisedChat => {
            let src_holder = src >= ProtocolVersion::V1_21;
            let dst_holder = dst >= ProtocolVersion::V1_21;
            if !crate::text::needs_text_rewrite(src, dst) && src_holder == dst_holder {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            crate::text::copy_text_nbt(&mut r, &mut out, src, dst)?; // message
            translate_chat_type_bound(&mut r, &mut out, src, dst)?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::SetActionBarText
        | PlayClientbound::SetTitleText
        | PlayClientbound::SetSubtitleText
        | PlayClientbound::Disconnect => {
            if !crate::text::needs_text_rewrite(src, dst) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            crate::text::copy_text_nbt(&mut r, &mut out, src, dst)?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::PlayerCombatKill => {
            if !crate::text::needs_text_rewrite(src, dst) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            write_varint(&mut out, read_varint(&mut r)?); // player_id
            crate::text::copy_text_nbt(&mut r, &mut out, src, dst)?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::CommandSuggestions => {
            if !crate::text::needs_text_rewrite(src, dst) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            write_varint(&mut out, read_varint(&mut r)?); // id
            write_varint(&mut out, read_varint(&mut r)?); // start
            write_varint(&mut out, read_varint(&mut r)?); // length
            let n = read_count(&mut r, 65536)?;
            write_varint(&mut out, n as i32);
            for _ in 0..n {
                copy_str(&mut r, &mut out)?;
                crate::text::copy_opt_text_nbt(&mut r, &mut out, src, dst)?;
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::TabList => {
            if !crate::text::needs_text_rewrite(src, dst) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            crate::text::copy_text_nbt(&mut r, &mut out, src, dst)?; // header
            crate::text::copy_text_nbt(&mut r, &mut out, src, dst)?; // footer
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::BossEvent => {
            if !crate::text::needs_text_rewrite(src, dst) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            copy_bytes(&mut r, &mut out, 16)?; // uuid
            let op = read_varint(&mut r)?;
            write_varint(&mut out, op);
            if op == 0 || op == 3 {
                // Add (0) & UpdateName (3) begin with Text component
                crate::text::copy_text_nbt(&mut r, &mut out, src, dst)?;
            }
            out.extend_from_slice(r);
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::SetDisplayObjective => {
            let src_i8 = src == ProtocolVersion::V1_20;
            let dst_i8 = dst == ProtocolVersion::V1_20;
            if src_i8 == dst_i8 {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let pos = if src_i8 { read_i8(&mut r)? as i32 } else { read_varint(&mut r)? };
            if dst_i8 {
                (pos as i8).encode(&mut out);
            } else {
                write_varint(&mut out, pos);
            }
            copy_str(&mut r, &mut out)?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::SetObjective => {
            let src_nf = src >= ProtocolVersion::V1_20_3;
            let dst_nf = dst >= ProtocolVersion::V1_20_3;
            if !crate::text::needs_text_rewrite(src, dst) && src_nf == dst_nf {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            copy_str(&mut r, &mut out)?; // objective_name
            let mode = read_u8(&mut r)?;
            out.push(mode);
            if mode == 0 || mode == 2 {
                crate::text::copy_text_nbt(&mut r, &mut out, src, dst)?; // display_name
                write_varint(&mut out, read_varint(&mut r)?); // render_type
                let mut nf_buf = Vec::new();
                if src_nf {
                    translate_opt_number_format(&mut r, &mut nf_buf, src, dst)?;
                }
                if dst_nf {
                    if nf_buf.is_empty() {
                        write_bool(&mut out, false);
                    } else {
                        out.extend_from_slice(&nf_buf);
                    }
                }
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::SetScore => {
            let src_new = src >= ProtocolVersion::V1_20_3;
            let dst_new = dst >= ProtocolVersion::V1_20_3;
            if src_new && dst_new && !crate::text::needs_text_rewrite(src, dst) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            if !src_new && !dst_new {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            if !src_new {
                // 1.20.1..=1.20.2 -> 1.20.3+
                let entity = read_str(&mut r)?;
                let action = read_varint(&mut r)?;
                let objective = read_str(&mut r)?;
                if action == 1 {
                    if let Some(rs_id) = maps.play_s2c(dst, PlayClientbound::ResetScore) {
                        write_str(&mut out, &entity);
                        write_bool(&mut out, !objective.is_empty());
                        if !objective.is_empty() {
                            write_str(&mut out, &objective);
                        }
                        return Ok(vec![(rs_id, out)]);
                    }
                    return Ok(Vec::new());
                }
                let val = read_varint(&mut r)?;
                write_str(&mut out, &entity);
                write_str(&mut out, &objective);
                write_varint(&mut out, val);
                write_bool(&mut out, false); // no display_name
                write_bool(&mut out, false); // no number_format
                Ok(vec![(dst_id, out)])
            } else {
                // 1.20.3+ -> <=1.20.2 or 1.20.3+ (text rewrite)
                let entity = read_str(&mut r)?;
                let objective = read_str(&mut r)?;
                let val = read_varint(&mut r)?;
                let mut disp_buf = Vec::new();
                crate::text::copy_opt_text_nbt(&mut r, &mut disp_buf, src, dst)?;
                let mut nf_buf = Vec::new();
                translate_opt_number_format(&mut r, &mut nf_buf, src, dst)?;
                if !dst_new {
                    write_str(&mut out, &entity);
                    write_varint(&mut out, 0); // CREATE/UPDATE
                    write_str(&mut out, &objective);
                    write_varint(&mut out, val);
                } else {
                    write_str(&mut out, &entity);
                    write_str(&mut out, &objective);
                    write_varint(&mut out, val);
                    out.extend_from_slice(&disp_buf);
                    out.extend_from_slice(&nf_buf);
                }
                Ok(vec![(dst_id, out)])
            }
        }

        PlayClientbound::PlayerInfoUpdate => {
            let need_filter = (src >= ProtocolVersion::V1_21_2 && dst <= ProtocolVersion::V1_21)
                || (src >= ProtocolVersion::V1_21_4 && dst <= ProtocolVersion::V1_21_2);
            if !need_filter && !crate::text::needs_text_rewrite(src, dst) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let src_mask = read_u8(&mut r)?;
            let dst_mask = if dst <= ProtocolVersion::V1_21 {
                src_mask & 0x3F
            } else if dst == ProtocolVersion::V1_21_2 {
                src_mask & 0x7F
            } else {
                src_mask
            };
            if dst_mask == 0 {
                return Ok(Vec::new());
            }
            out.push(dst_mask);
            let n = read_count(&mut r, 4096)?;
            write_varint(&mut out, n as i32);
            for _ in 0..n {
                copy_bytes(&mut r, &mut out, 16)?; // uuid
                if src_mask & 0x01 != 0 {
                    // ADD_PLAYER
                    copy_str(&mut r, &mut out)?;
                    let np = read_count(&mut r, 64)?;
                    write_varint(&mut out, np as i32);
                    for _ in 0..np {
                        copy_str(&mut r, &mut out)?;
                        copy_str(&mut r, &mut out)?;
                        let hs = read_bool(&mut r)?;
                        write_bool(&mut out, hs);
                        if hs {
                            copy_str(&mut r, &mut out)?;
                        }
                    }
                }
                if src_mask & 0x02 != 0 {
                    // INITIALIZE_CHAT
                    let has_chat = read_bool(&mut r)?;
                    write_bool(&mut out, has_chat);
                    if has_chat {
                        copy_bytes(&mut r, &mut out, 16 + 8)?; // session_id + expiry
                        copy_byte_array(&mut r, &mut out)?; // pubkey
                        copy_byte_array(&mut r, &mut out)?; // sig
                    }
                }
                if src_mask & 0x04 != 0 {
                    // UPDATE_GAME_MODE
                    write_varint(&mut out, read_varint(&mut r)?);
                }
                if src_mask & 0x08 != 0 {
                    // UPDATE_LISTED
                    write_bool(&mut out, read_bool(&mut r)?);
                }
                if src_mask & 0x10 != 0 {
                    // UPDATE_LATENCY
                    write_varint(&mut out, read_varint(&mut r)?);
                }
                if src_mask & 0x20 != 0 {
                    // UPDATE_DISPLAY_NAME
                    crate::text::copy_opt_text_nbt(&mut r, &mut out, src, dst)?;
                }
                if src_mask & 0x40 != 0 {
                    // UPDATE_LIST_ORDER (1.21.2+)
                    let ord = read_varint(&mut r)?;
                    if dst_mask & 0x40 != 0 {
                        write_varint(&mut out, ord);
                    }
                }
                if src_mask & 0x80 != 0 {
                    // UPDATE_HAT (1.21.4+)
                    let hat = read_bool(&mut r)?;
                    if dst_mask & 0x80 != 0 {
                        write_bool(&mut out, hat);
                    }
                }
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::ServerData => {
            let src_esc = src <= ProtocolVersion::V1_20_3;
            let dst_esc = dst <= ProtocolVersion::V1_20_3;
            if src_esc == dst_esc && !crate::text::needs_text_rewrite(src, dst) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            crate::text::copy_text_nbt(&mut r, &mut out, src, dst)?; // motd
            let has_icon = read_bool(&mut r)?;
            write_bool(&mut out, has_icon);
            if has_icon {
                copy_byte_array(&mut r, &mut out)?;
            }
            let esc = if src_esc { read_bool(&mut r)? } else { false };
            if dst_esc {
                write_bool(&mut out, esc);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::ProjectilePower => {
            let src_vec = src == ProtocolVersion::V1_20_5;
            let dst_vec = dst == ProtocolVersion::V1_20_5;
            if src_vec == dst_vec {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            write_varint(&mut out, read_varint(&mut r)?);
            if src_vec {
                let x = read_f64(&mut r)?;
                let y = read_f64(&mut r)?;
                let z = read_f64(&mut r)?;
                (x * x + y * y + z * z).sqrt().encode(&mut out);
            } else {
                let p = read_f64(&mut r)?;
                p.encode(&mut out);
                0.0f64.encode(&mut out);
                0.0f64.encode(&mut out);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::TagQuery => {
            if src.has_nameless_nbt() == dst.has_nameless_nbt() {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            write_varint(&mut out, read_varint(&mut r)?);
            copy_nbt_ver(&mut r, &mut out, src, dst)?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::ServerLinks => {
            if !crate::text::needs_text_rewrite(src, dst) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            crate::config_phase::translate_server_links(&mut r, &mut out, src, dst)?;
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::ShowDialog => {
            let h = read_varint(&mut r)?;
            if h == 0 {
                write_varint(&mut out, 0);
                if crate::text::needs_text_rewrite(src, dst) {
                    let mut tag = read_nbt(&mut r)?;
                    crate::config_phase::sanitize_dialog_nbt(&mut tag, src, dst, 0);
                    try_write_nbt(&mut out, &tag)?;
                } else {
                    copy_nbt(&mut r, &mut out)?;
                }
            } else {
                let mapped = cfg.map_dynamic("minecraft:dialog", h - 1);
                write_varint(&mut out, mapped.saturating_add(1).max(1));
            }
            Ok(vec![(dst_id, out)])
        }

        PlayClientbound::ResourcePackPush => {
            if !crate::text::needs_text_rewrite(src, dst) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            copy_bytes(&mut r, &mut out, 16)?;
            copy_str(&mut r, &mut out)?;
            copy_str(&mut r, &mut out)?;
            write_bool(&mut out, read_bool(&mut r)?);
            crate::text::copy_opt_text_nbt(&mut r, &mut out, src, dst)?;
            Ok(vec![(dst_id, out)])
        }

        // Everything else has identical wire body across 763..=777: zero-decode packet-ID remap!
        _ => Ok(vec![(dst_id, body.to_vec())]),
    }
}

/// Translate one Play-phase serverbound packet (`client -> backend`).
pub fn translate_play_serverbound(
    raw_id: i32,
    body: &[u8],
    src: ProtocolVersion,
    dst: ProtocolVersion,
    play: &mut PlayState,
) -> WireResult<Vec<(i32, Vec<u8>)>> {
    let empty_cfg = ConfigState::default();
    translate_play_serverbound_with_cfg(raw_id, body, src, dst, &empty_cfg, play)
}

/// Translate one Play-phase serverbound packet (`client -> backend`) with access to the session's
/// synced `ConfigState` for inverse dynamic registry remapping on C2S slots.
pub fn translate_play_serverbound_with_cfg(
    raw_id: i32,
    body: &[u8],
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: &ConfigState,
    play: &mut PlayState,
) -> WireResult<Vec<(i32, Vec<u8>)>> {
    let maps = ViaMappings::global();
    let Some(canon_u16) = maps.raw_to_canonical(Phase::Play, Direction::Serverbound, src, raw_id)
    else {
        return Ok(Vec::new());
    };
    let Some(canon) = PlayServerbound::from_u16(canon_u16) else {
        return Ok(Vec::new());
    };

    if is_26_4_patch_pair(src, dst) {
        if canon == PlayServerbound::SetGameRule {
            return Ok(translate_set_game_rule_26_4_patch(body, src)?
                .into_iter()
                .map(|b| (raw_id, b))
                .collect());
        }
        if src < dst && canon == PlayServerbound::CustomPayload && mod_list_exceeds_779_caps(body) {
            return Ok(Vec::new());
        }
        return Ok(vec![(raw_id, body.to_vec())]);
    }

    // `1.21.4 (769)+` servers ignore `PlayerAction` (dig, drop, swap-offhand,
    // release-use, stab) for up to 60 ticks after `Login`/`Respawn` until
    // `ServerboundPlayerLoadedPacket` arrives. Synthesize one ahead of the
    // first post-spawn world packet from `<=1.21.3` clients.
    let prepend_player_loaded = play.needs_synthetic_player_loaded
        && src < ProtocolVersion::V1_21_4
        && dst >= ProtocolVersion::V1_21_4
        && matches!(
            canon,
            PlayServerbound::AcceptTeleportation
                | PlayServerbound::MovePlayerPos
                | PlayServerbound::MovePlayerPosRot
                | PlayServerbound::MovePlayerRot
                | PlayServerbound::MovePlayerStatusOnly
                | PlayServerbound::PlayerAction
                | PlayServerbound::UseItem
                | PlayServerbound::UseItemOn
                | PlayServerbound::Attack
                | PlayServerbound::Interact
                | PlayServerbound::ContainerClick
        );
    let synthetic_pl = if prepend_player_loaded {
        play.needs_synthetic_player_loaded = false;
        maps.play_c2s(dst, PlayServerbound::PlayerLoaded)
    } else {
        None
    };

    let translated = translate_play_serverbound_inner(maps, canon, body, src, dst, cfg, play)?;
    if let Some(pl_id) = synthetic_pl {
        let mut out = Vec::with_capacity(translated.len() + 1);
        out.push((pl_id, Vec::new()));
        out.extend(translated);
        Ok(out)
    } else {
        Ok(translated)
    }
}

fn translate_play_serverbound_inner(
    maps: &ViaMappings,
    canon: PlayServerbound,
    body: &[u8],
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: &ConfigState,
    play: &mut PlayState,
) -> WireResult<Vec<(i32, Vec<u8>)>> {
    let teleport_echo = play.teleport_echo.take();

    let mut r = body;
    let mut out = Vec::with_capacity(body.len() + 32);

    // Track non-punch actions from <=26.2 clients so their companion `Swing` packets
    // (block place, item/rod/bucket use, entity interact, block mining) never
    // synthesize a spurious 26.3+ `Punch` that resets `attack_strength_ticks`.
    // Attacks are the exception: the backend's melee path never swings itself,
    // so the companion swing is forwarded as the native client's own punch
    // (see `forward_next_main_swing`).
    if src < ProtocolVersion::V26_3 && dst >= ProtocolVersion::V26_3 {
        match canon {
            PlayServerbound::Attack => {
                play.forward_next_main_swing = true;
                play.suppress_next_main_swing = false;
            }
            PlayServerbound::Interact => {
                // `<=1.21.11` wire: `target | mode | …`; mode 1 is ATTACK (or spectator click in gamemode 3).
                // (26.1+ clients send attacks as the separate `Attack` packet.)
                let mut peek = body;
                let _ = read_varint(&mut peek);
                if src < ProtocolVersion::V26_1 && matches!(read_varint(&mut peek), Ok(1)) {
                    if play.gamemode == 3 {
                        play.suppress_next_main_swing = true;
                        play.forward_next_main_swing = false;
                    } else {
                        play.forward_next_main_swing = true;
                        play.suppress_next_main_swing = false;
                    }
                } else {
                    play.suppress_next_main_swing = true;
                }
            }
            PlayServerbound::UseItemOn | PlayServerbound::UseItem => {
                play.suppress_next_main_swing = true;
            }
            PlayServerbound::PlayerAction => {
                let mut peek = body;
                if let Ok(action) = read_varint(&mut peek) {
                    match action {
                        0 => {
                            // START_DESTROY_BLOCK
                            play.is_mining = true;
                            play.suppress_next_main_swing = true;
                        }
                        1 | 2 => {
                            // ABORT_DESTROY_BLOCK | STOP_DESTROY_BLOCK
                            play.is_mining = false;
                            play.suppress_next_main_swing = true;
                        }
                        _ => {
                            play.suppress_next_main_swing = true;
                        }
                    }
                }
            }
            PlayServerbound::ClientTickEnd
            | PlayServerbound::MovePlayerPos
            | PlayServerbound::MovePlayerPosRot
            | PlayServerbound::MovePlayerRot
            | PlayServerbound::MovePlayerStatusOnly => {
                play.suppress_next_main_swing = false;
                play.forward_next_main_swing = false;
            }
            _ => {}
        }
    }

    // Special cross-named / split serverbound packets before standard ID lookup!
    match canon {
        // Swing (<=26.2) <-> Punch (26.3+)
        PlayServerbound::Swing if dst >= ProtocolVersion::V26_3 => {
            let hand = read_varint(&mut r)?;
            if hand != 0 {
                // `Punch` is main-hand only; offhand swings never trigger a punch.
                return Ok(Vec::new());
            }
            if play.forward_next_main_swing {
                play.forward_next_main_swing = false;
                if let Some(pid) = maps.play_c2s(dst, PlayServerbound::Punch) {
                    return Ok(vec![(pid, Vec::new())]);
                }
                return Ok(Vec::new());
            }
            if play.suppress_next_main_swing {
                play.suppress_next_main_swing = false;
                return Ok(Vec::new());
            }
            if play.is_mining {
                return Ok(Vec::new());
            }
            if let Some(pid) = maps.play_c2s(dst, PlayServerbound::Punch) {
                return Ok(vec![(pid, Vec::new())]);
            }
            return Ok(Vec::new());
        }
        PlayServerbound::Punch if dst < ProtocolVersion::V26_3 => {
            if let Some(sid) = maps.play_c2s(dst, PlayServerbound::Swing) {
                write_varint(&mut out, 0); // MAIN_HAND
                return Ok(vec![(sid, out)]);
            }
            return Ok(Vec::new());
        }
        // Attack (26.1+) -> Interact(mode=1) (<=1.21.11)
        PlayServerbound::Attack if dst < ProtocolVersion::V26_1 => {
            let target = read_varint(&mut r)?;
            if let Some(iid) = maps.play_c2s(dst, PlayServerbound::Interact) {
                write_varint(&mut out, target);
                write_varint(&mut out, 1); // ATTACK
                write_bool(&mut out, false);
                return Ok(vec![(iid, out)]);
            }
            return Ok(Vec::new());
        }
        // Interact (<=1.21.11) <-> Attack + Interact (26.1+)
        PlayServerbound::Interact if (src >= ProtocolVersion::V26_1) != (dst >= ProtocolVersion::V26_1) => {
            if src < ProtocolVersion::V26_1 {
                // <=1.21.11 -> 26.1+
                let target = read_varint(&mut r)?;
                let mode = read_varint(&mut r)?;
                match mode {
                    1 => {
                        // Attack (or Spectator left-click on <=1.21.11, which has no separate
                        // SpectateEntity / SpectatorAction packet).
                        let _sneaking = read_bool(&mut r)?;
                        if play.gamemode == 3 {
                            if dst >= ProtocolVersion::V26_2 {
                                let wire = target
                                    .checked_add(1)
                                    .filter(|&v| v > 0)
                                    .ok_or(DecodeError::InvalidLength {
                                        len: target,
                                        max: i32::MAX - 1,
                                    })?;
                                if let Some(sid) = maps.play_c2s(dst, PlayServerbound::SpectatorAction) {
                                    write_varint(&mut out, wire); // OptionalVarInt
                                    return Ok(vec![(sid, out)]);
                                }
                            } else if let Some(sid) = maps.play_c2s(dst, PlayServerbound::SpectateEntity) {
                                write_varint(&mut out, target);
                                return Ok(vec![(sid, out)]);
                            }
                            return Ok(Vec::new());
                        }
                        if let Some(aid) = maps.play_c2s(dst, PlayServerbound::Attack) {
                            write_varint(&mut out, target);
                            return Ok(vec![(aid, out)]);
                        }
                        return Ok(Vec::new());
                    }
                    0 => {
                        let hand = read_varint(&mut r)?;
                        let sneaking = read_bool(&mut r)?;
                        if let Some(iid) = maps.play_c2s(dst, PlayServerbound::Interact) {
                            write_varint(&mut out, target);
                            write_varint(&mut out, hand);
                            write_lp_vec3(&mut out, [0.0, 0.0, 0.0]);
                            write_bool(&mut out, sneaking);
                            return Ok(vec![(iid, out)]);
                        }
                        return Ok(Vec::new());
                    }
                    2 => {
                        let x = read_f32(&mut r)? as f64;
                        let y = read_f32(&mut r)? as f64;
                        let z = read_f32(&mut r)? as f64;
                        let hand = read_varint(&mut r)?;
                        let sneaking = read_bool(&mut r)?;
                        // Pre-26.1 clients send INTERACT_AT followed by INTERACT on a single
                        // right-click; only armor stands consume the click position via interactAt.
                        if play
                            .entity_types
                            .get(&target)
                            .is_some_and(|t| t != "minecraft:armor_stand")
                        {
                            return Ok(Vec::new());
                        }
                        if let Some(iid) = maps.play_c2s(dst, PlayServerbound::Interact) {
                            write_varint(&mut out, target);
                            write_varint(&mut out, hand);
                            write_lp_vec3(&mut out, [x, y, z]);
                            write_bool(&mut out, sneaking);
                            return Ok(vec![(iid, out)]);
                        }
                        return Ok(Vec::new());
                    }
                    _ => return Ok(Vec::new()),
                }
            } else {
                // 26.1+ -> <=1.21.11
                let target = read_varint(&mut r)?;
                let hand = read_varint(&mut r)?;
                let loc = read_lp_vec3(&mut r)?;
                let sneaking = read_bool(&mut r)?;
                if let Some(iid) = maps.play_c2s(dst, PlayServerbound::Interact) {
                    write_varint(&mut out, target);
                    if loc == [0.0, 0.0, 0.0] {
                        write_varint(&mut out, 0); // INTERACT
                    } else {
                        write_varint(&mut out, 2); // INTERACT_AT
                        (loc[0] as f32).encode(&mut out);
                        (loc[1] as f32).encode(&mut out);
                        (loc[2] as f32).encode(&mut out);
                    }
                    write_varint(&mut out, hand);
                    write_bool(&mut out, sneaking);
                    return Ok(vec![(iid, out)]);
                }
                return Ok(Vec::new());
            }
        }
        // SpectateEntity (26.1) <-> SpectatorAction (26.2+)
        PlayServerbound::SpectateEntity if dst >= ProtocolVersion::V26_2 => {
            let eid = read_varint(&mut r)?;
            let wire = eid
                .checked_add(1)
                .filter(|&v| v > 0)
                .ok_or(DecodeError::InvalidLength { len: eid, max: i32::MAX - 1 })?;
            if let Some(sid) = maps.play_c2s(dst, PlayServerbound::SpectatorAction) {
                write_varint(&mut out, wire); // OptionalVarInt
                return Ok(vec![(sid, out)]);
            }
            return Ok(Vec::new());
        }
        PlayServerbound::SpectatorAction if dst == ProtocolVersion::V26_1 => {
            let opt = read_varint(&mut r)?;
            if opt > 0
                && let Some(sid) = maps.play_c2s(dst, PlayServerbound::SpectateEntity)
            {
                write_varint(&mut out, opt - 1);
                return Ok(vec![(sid, out)]);
            }
            return Ok(Vec::new());
        }
        // ChatCommandSigned (1.20.5+) -> ChatCommand (1.20.1..=1.20.4)
        PlayServerbound::ChatCommandSigned if dst <= ProtocolVersion::V1_20_3 => {
            if let Some(cid) = maps.play_c2s(dst, PlayServerbound::ChatCommand) {
                let cmd = read_str(&mut r)?;
                let client_ts = read_i64(&mut r).unwrap_or(0);
                let ts = next_monotonic_chat_timestamp(play, client_ts);
                write_str(&mut out, &cmd);
                ts.encode(&mut out); // monotonic timestamp
                0i64.encode(&mut out); // salt
                write_varint(&mut out, 0); // 0 arg signatures
                write_varint(&mut out, 0); // last_seen offset
                out.extend_from_slice(&[0u8; 3]); // acknowledged bitset
                return Ok(vec![(cid, out)]);
            }
            return Ok(Vec::new());
        }
        // PlayerInput: <=1.21.1 (sideways: f32, forward: f32, flags: u8) <-> >=1.21.2 (input_flags: u8)
        PlayServerbound::PlayerInput
            if (src >= ProtocolVersion::V1_21_2) != (dst >= ProtocolVersion::V1_21_2) =>
        {
            if let Some(pid) = maps.play_c2s(dst, PlayServerbound::PlayerInput) {
                if src >= ProtocolVersion::V1_21_2 {
                    let flags = read_u8(&mut r)?;
                    let sideways: f32 = if flags & 0x04 != 0 {
                        1.0
                    } else if flags & 0x08 != 0 {
                        -1.0
                    } else {
                        0.0
                    };
                    let forward: f32 = if flags & 0x01 != 0 {
                        1.0
                    } else if flags & 0x02 != 0 {
                        -1.0
                    } else {
                        0.0
                    };
                    let mut sv_flags = 0u8;
                    if flags & 0x10 != 0 {
                        sv_flags |= 0x01;
                    }
                    if flags & 0x20 != 0 {
                        sv_flags |= 0x02;
                    }
                    sideways.encode(&mut out);
                    forward.encode(&mut out);
                    sv_flags.encode(&mut out);
                } else {
                    let sideways = read_f32(&mut r)?;
                    let forward = read_f32(&mut r)?;
                    let sv_flags = read_u8(&mut r)?;
                    let mut flags = 0u8;
                    if forward > 0.0 {
                        flags |= 0x01;
                    } else if forward < 0.0 {
                        flags |= 0x02;
                    }
                    if sideways > 0.0 {
                        flags |= 0x04;
                    } else if sideways < 0.0 {
                        flags |= 0x08;
                    }
                    if sv_flags & 0x01 != 0 {
                        flags |= 0x10;
                    }
                    if sv_flags & 0x02 != 0 {
                        flags |= 0x20;
                    }
                    flags.encode(&mut out);
                }
                return Ok(vec![(pid, out)]);
            }
            return Ok(Vec::new());
        }
        _ => {}
    }

    let Some(dst_id) = maps.play_c2s(dst, canon) else {
        return Ok(Vec::new());
    };

    match canon {
        PlayServerbound::MovePlayerPos => {
            let mut pr = body;
            if let (Ok(x), Ok(y), Ok(z)) = (read_f64(&mut pr), read_f64(&mut pr), read_f64(&mut pr)) {
                play.player_pos.0 = x;
                play.player_pos.1 = y;
                play.player_pos.2 = z;
            }
            let mut b = body.to_vec();
            if src >= ProtocolVersion::V1_21_2 && dst <= ProtocolVersion::V1_21
                && let Some(last) = b.last_mut()
            {
                *last &= 0x01;
            }
            let mut pkts = vec![(dst_id, b)];
            if src < ProtocolVersion::V1_21_2 && dst >= ProtocolVersion::V1_21_2
                && let Some(cte_id) = maps.play_c2s(dst, PlayServerbound::ClientTickEnd)
            {
                pkts.push((cte_id, Vec::new()));
            }
            Ok(pkts)
        }

        PlayServerbound::MovePlayerPosRot => {
            let mut pr = body;
            if let (Ok(x), Ok(y), Ok(z), Ok(yaw), Ok(pitch)) = (
                read_f64(&mut pr),
                read_f64(&mut pr),
                read_f64(&mut pr),
                read_f32(&mut pr),
                read_f32(&mut pr),
            ) {
                // Before 26.3 the client confirms a teleport with an ID,
                // then echoes its position separately. We already folded
                // that exact sample into the ACK. Counting it as movement
                // can kick a player on two teleports in one client tick.
                // Keep changed coordinates, rotation, flags and malformed
                // packets on the ordinary backend validation path.
                if pr == [0] && teleport_echo == Some((x, y, z, yaw, pitch)) {
                    return Ok(Vec::new());
                }
                play.player_pos = (x, y, z, yaw, pitch);
            }
            let mut b = body.to_vec();
            if src >= ProtocolVersion::V1_21_2 && dst <= ProtocolVersion::V1_21
                && let Some(last) = b.last_mut()
            {
                *last &= 0x01;
            }
            let mut pkts = vec![(dst_id, b)];
            if src < ProtocolVersion::V1_21_2 && dst >= ProtocolVersion::V1_21_2
                && let Some(cte_id) = maps.play_c2s(dst, PlayServerbound::ClientTickEnd)
            {
                pkts.push((cte_id, Vec::new()));
            }
            Ok(pkts)
        }

        PlayServerbound::MovePlayerRot => {
            let mut pr = body;
            if let (Ok(yaw), Ok(pitch)) = (read_f32(&mut pr), read_f32(&mut pr)) {
                play.player_pos.3 = yaw;
                play.player_pos.4 = pitch;
            }
            let mut b = body.to_vec();
            if src >= ProtocolVersion::V1_21_2 && dst <= ProtocolVersion::V1_21
                && let Some(last) = b.last_mut()
            {
                *last &= 0x01;
            }
            let mut pkts = vec![(dst_id, b)];
            if src < ProtocolVersion::V1_21_2 && dst >= ProtocolVersion::V1_21_2
                && let Some(cte_id) = maps.play_c2s(dst, PlayServerbound::ClientTickEnd)
            {
                pkts.push((cte_id, Vec::new()));
            }
            Ok(pkts)
        }

        PlayServerbound::MovePlayerStatusOnly => {
            let mut b = body.to_vec();
            if src >= ProtocolVersion::V1_21_2 && dst <= ProtocolVersion::V1_21
                && let Some(last) = b.last_mut()
            {
                *last &= 0x01;
            }
            let mut pkts = vec![(dst_id, b)];
            if src < ProtocolVersion::V1_21_2 && dst >= ProtocolVersion::V1_21_2
                && let Some(cte_id) = maps.play_c2s(dst, PlayServerbound::ClientTickEnd)
            {
                pkts.push((cte_id, Vec::new()));
            }
            Ok(pkts)
        }

        PlayServerbound::MoveVehicle => {
            let src_og = src >= ProtocolVersion::V1_21_4;
            let dst_og = dst >= ProtocolVersion::V1_21_4;
            if src_og == dst_og {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            copy_bytes(&mut r, &mut out, 8 * 3 + 4 * 2)?; // x,y,z,yaw,pitch
            let og = if src_og { read_bool(&mut r)? } else { false };
            if dst_og {
                write_bool(&mut out, og);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::UseItemOn => {
            let src_wb = src >= ProtocolVersion::V1_21_2;
            let dst_wb = dst >= ProtocolVersion::V1_21_2;
            if src_wb == dst_wb {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            write_varint(&mut out, read_varint(&mut r)?); // hand
            copy_bytes(&mut r, &mut out, 8)?; // pos
            write_varint(&mut out, read_varint(&mut r)?); // direction
            copy_bytes(&mut r, &mut out, 12 + 1)?; // cursor x,y,z + inside_block
            let wb = if src_wb { read_bool(&mut r)? } else { false };
            if dst_wb {
                write_bool(&mut out, wb);
            }
            write_varint(&mut out, read_varint(&mut r)?); // sequence
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::UseItem => {
            let src_rot = src >= ProtocolVersion::V1_21;
            let dst_rot = dst >= ProtocolVersion::V1_21;
            if src_rot {
                let mut probe = body;
                let _hand = read_varint(&mut probe)?;
                let _sequence = read_varint(&mut probe)?;
                if let (Ok(yaw), Ok(pitch)) = (read_f32(&mut probe), read_f32(&mut probe)) {
                    play.player_pos.3 = yaw;
                    play.player_pos.4 = pitch;
                }
            }
            if src_rot == dst_rot {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            write_varint(&mut out, read_varint(&mut r)?); // hand
            write_varint(&mut out, read_varint(&mut r)?); // sequence
            let (yaw, pitch) = if src_rot {
                (read_f32(&mut r)?, read_f32(&mut r)?)
            } else {
                (play.player_pos.3, play.player_pos.4)
            };
            if dst_rot {
                yaw.encode(&mut out);
                pitch.encode(&mut out);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::ClientInformation => {
            translate_client_information(&mut r, &mut out, src, dst)?;
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::ResourcePack => {
            let src_uuid = src >= ProtocolVersion::V1_20_3;
            let dst_uuid = dst >= ProtocolVersion::V1_20_3;
            if src_uuid == dst_uuid {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let uuid = if src_uuid { read_uuid(&mut r)? } else { Uuid::nil() };
            let status = read_varint(&mut r)?;
            if dst_uuid {
                uuid.encode(&mut out);
            }
            write_varint(&mut out, status);
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::SetGameRule => {
            if (src >= ProtocolVersion::V26_4_1) == (dst >= ProtocolVersion::V26_4_1) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            Ok(translate_set_game_rule_26_4_patch(body, src)?
                .into_iter()
                .map(|b| (dst_id, b))
                .collect())
        }

        PlayServerbound::SetJigsawBlock => {
            let src_pri = src >= ProtocolVersion::V1_20_3;
            let dst_pri = dst >= ProtocolVersion::V1_20_3;
            if src_pri == dst_pri {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            copy_bytes(&mut r, &mut out, 8)?; // pos
            copy_str(&mut r, &mut out)?; // name
            copy_str(&mut r, &mut out)?; // target
            copy_str(&mut r, &mut out)?; // pool
            copy_str(&mut r, &mut out)?; // final_state
            copy_str(&mut r, &mut out)?; // joint
            let (sp, pp) = if src_pri {
                (read_varint(&mut r)?, read_varint(&mut r)?)
            } else {
                (0, 0)
            };
            if dst_pri {
                write_varint(&mut out, sp);
                write_varint(&mut out, pp);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::ContainerClose => {
            let cid = read_container_id_u8(&mut r, src)?;
            if play.open_container.as_ref().is_some_and(|(open_cid, _)| *open_cid == cid) {
                play.open_container = None;
            }
            if (src >= ProtocolVersion::V1_21_2) == (dst >= ProtocolVersion::V1_21_2) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            write_container_id_u8(&mut out, dst, cid);
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::PlaceRecipe | PlayServerbound::RecipeBookSeenRecipe => {
            if (src >= ProtocolVersion::V1_21_2) != (dst >= ProtocolVersion::V1_21_2) {
                return Ok(Vec::new());
            }
            Ok(vec![(dst_id, body.to_vec())])
        }

        PlayServerbound::ChatCommand => {
            let src_signed = src <= ProtocolVersion::V1_20_3;
            let dst_signed = dst <= ProtocolVersion::V1_20_3;
            if src_signed == dst_signed {
                if dst_signed {
                    let mut peek = body;
                    if read_str(&mut peek).is_ok()
                        && let Ok(client_ts) = read_i64(&mut peek)
                    {
                        play.last_chat_timestamp_ms = play.last_chat_timestamp_ms.max(client_ts);
                    }
                }
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let cmd = read_str(&mut r)?;
            write_str(&mut out, &cmd);
            if dst_signed {
                let ts = next_monotonic_chat_timestamp(play, 0);
                ts.encode(&mut out); // monotonic timestamp
                0i64.encode(&mut out); // salt
                write_varint(&mut out, 0); // arg signatures
                write_varint(&mut out, 0); // offset
                out.extend_from_slice(&[0u8; 3]); // acknowledged
            }
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::AcceptTeleportation => {
            let tid = read_varint(&mut r)?;
            let src_coords = src >= ProtocolVersion::V26_3;
            let dst_coords = dst >= ProtocolVersion::V26_3;
            let tracked = play.pending_teleports.remove(&tid);
            let coords = if src_coords {
                (
                    read_f64(&mut r)?,
                    read_f64(&mut r)?,
                    read_f64(&mut r)?,
                    read_f32(&mut r)?,
                    read_f32(&mut r)?,
                )
            } else {
                if dst_coords && src >= ProtocolVersion::V1_21_2 && r.is_empty() {
                    play.teleport_echo = tracked;
                }
                tracked.unwrap_or(play.player_pos)
            };
            play.player_pos = coords;
            write_varint(&mut out, tid);
            if dst_coords {
                coords.0.encode(&mut out);
                coords.1.encode(&mut out);
                coords.2.encode(&mut out);
                coords.3.encode(&mut out);
                coords.4.encode(&mut out);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::PlayerAction => {
            let src_tier = if src >= ProtocolVersion::V26_4 {
                2u8
            } else if src >= ProtocolVersion::V26_3 {
                1u8
            } else {
                0u8
            };
            let dst_tier = if dst >= ProtocolVersion::V26_4 {
                2u8
            } else if dst >= ProtocolVersion::V26_3 {
                1u8
            } else {
                0u8
            };
            if src_tier == dst_tier {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let act = read_varint(&mut r)?;
            // Normalize to 26.3 ordinals (0..=8), then encode to dst_tier:
            //   <=26.2: 0=START, 1=ABORT, 2=STOP, 3=DROP_ALL, 4=DROP, 5=RELEASE, 6=SWAP, 7=STAB
            //   26.3:   0=START, 1=CHANGE_DIR, 2=ABORT, 3=STOP, 4=DROP_ALL, 5=DROP, 6=RELEASE, 7=SWAP, 8=STAB
            //   26.4:   0=START, 1=CHANGE_DIR, 2=ABORT, 3=STOP, 4=DROP_ALL, 5=DROP, 6=RELEASE, 7=CANCEL_USE, 8=SWAP, 9=STAB
            let norm_263 = match src_tier {
                0 => match act {
                    0 => 0,
                    n if n >= 1 => n
                        .checked_add(1)
                        .ok_or(DecodeError::InvalidLength { len: n, max: i32::MAX - 1 })?,
                    other => other,
                },
                1 => act,
                _ => match act {
                    0..=6 => act,
                    7 => 6, // CANCEL_USE_ITEM -> RELEASE_USE_ITEM on <=26.3
                    n if n >= 8 => n - 1,
                    other => other,
                },
            };
            let mapped = match dst_tier {
                0 => match norm_263 {
                    0 => 0,
                    1 => return Ok(Vec::new()), // drop CHANGE_DESTROY_DIRECTION
                    n if n >= 2 => n - 1,
                    other => other,
                },
                1 => norm_263,
                _ => match norm_263 {
                    0..=6 => norm_263,
                    n if n >= 7 => n
                        .checked_add(1)
                        .ok_or(DecodeError::InvalidLength { len: n, max: i32::MAX - 1 })?,
                    other => other,
                },
            };
            write_varint(&mut out, mapped);
            out.extend_from_slice(r);
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::PlayerCommand => {
            let src_old = src <= ProtocolVersion::V1_21_5;
            let dst_old = dst <= ProtocolVersion::V1_21_5;
            if src_old == dst_old {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let eid = read_varint(&mut r)?;
            let act = read_varint(&mut r)?;
            let jump = read_varint(&mut r)?;
            let mapped = if src_old {
                // 1.21.4/1.21.5 -> 1.21.6+: drop 0/1 (sneak), shift 2..=8 -> 0..=6
                if act < 2 {
                    return Ok(Vec::new());
                }
                act - 2
            } else {
                // 1.21.6+ -> 1.21.4/1.21.5: shift 0..=6 -> 2..=8
                act.checked_add(2)
                    .ok_or(DecodeError::InvalidLength { len: act, max: i32::MAX - 2 })?
            };
            write_varint(&mut out, eid);
            write_varint(&mut out, mapped);
            write_varint(&mut out, jump);
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::ContainerClick => {
            let cid = read_container_id_u8(&mut r, src)?;
            write_container_id_u8(&mut out, dst, cid);
            write_varint(&mut out, read_varint(&mut r)?); // state_id
            copy_bytes(&mut r, &mut out, 3)?; // slot: i16, button: i8
            write_varint(&mut out, read_varint(&mut r)?); // mode
            let n = read_count(&mut r, 512)?;
            write_varint(&mut out, n as i32);
            let src_hashed = src >= ProtocolVersion::V1_21_5;
            let dst_hashed = dst >= ProtocolVersion::V1_21_5;
            let rev_cfg = crate::config_phase::DynamicMapView::reverse(cfg);
            for _ in 0..n {
                copy_bytes(&mut r, &mut out, 2)?; // slot i16
                match (src_hashed, dst_hashed) {
                    (false, false) => translate_slot_with_view(&mut r, &mut out, src, dst, Some(rev_cfg))?,
                    (true, true) => translate_hashed_slot(&mut r, &mut out, src, dst)?,
                    (false, true) => translate_slot_to_hashed(&mut r, &mut out, src, dst)?,
                    (true, false) => translate_hashed_to_slot(&mut r, &mut out, src, dst)?,
                }
            }
            match (src_hashed, dst_hashed) {
                (false, false) => translate_slot_with_view(&mut r, &mut out, src, dst, Some(rev_cfg))?,
                (true, true) => translate_hashed_slot(&mut r, &mut out, src, dst)?,
                (false, true) => translate_slot_to_hashed(&mut r, &mut out, src, dst)?,
                (true, false) => translate_hashed_to_slot(&mut r, &mut out, src, dst)?,
            }
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::SetCreativeModeSlot => {
            let slot_num = read_i16(&mut r)?;
            let client_slot_bytes = r;
            slot_num.encode(&mut out);
            let rev_cfg = crate::config_phase::DynamicMapView::reverse(cfg);
            translate_untrusted_slot_with_view(&mut r, &mut out, src, dst, Some(rev_cfg))?;
            if !r.is_empty() {
                return Err(DecodeError::Other(format!(
                    "beichen-via: trailing {} bytes in SetCreativeModeSlot",
                    r.len()
                )));
            }
            // Vanilla `<=1.21.1` expects a `ContainerSetSlot` echo for creative writes to
            // inventory slots `1..=45`; `>=1.21.2` servers suppress the echo via `force_remote`.
            if src < ProtocolVersion::V1_21_2
                && dst >= ProtocolVersion::V1_21_2
                && play.gamemode == 1
                && (1..=45).contains(&slot_num)
                && let Some(ss_id) = maps.play_s2c(src, PlayClientbound::ContainerSetSlot)
            {
                let mut echo = Vec::with_capacity(client_slot_bytes.len() + 8);
                write_container_id(&mut echo, src, 0);
                write_varint(&mut echo, play.last_window0_state_id);
                slot_num.encode(&mut echo);
                echo.extend_from_slice(client_slot_bytes);
                play.pending_client_packets.push((ss_id, echo));
            }
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::Chat | PlayServerbound::ChatCommandSigned => {
            if dst <= ProtocolVersion::V1_20_3 {
                let mut peek = body;
                if read_str(&mut peek).is_ok()
                    && let Ok(client_ts) = read_i64(&mut peek)
                {
                    play.last_chat_timestamp_ms = play.last_chat_timestamp_ms.max(client_ts);
                }
            }
            let src_cs = src >= ProtocolVersion::V1_21_5;
            let dst_cs = dst >= ProtocolVersion::V1_21_5;
            if src_cs == dst_cs {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            if src_cs {
                // Strip trailing checksum byte
                if !body.is_empty() {
                    out.extend_from_slice(&body[..body.len() - 1]);
                }
            } else {
                // Append checksum = 0 (unsigned / unchecked)
                out.extend_from_slice(body);
                out.push(0);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::ChangeDifficulty => {
            let src_vi = src >= ProtocolVersion::V1_21_6;
            let dst_vi = dst >= ProtocolVersion::V1_21_6;
            if src_vi == dst_vi {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let diff = if src_vi { read_varint(&mut r)? } else { read_u8(&mut r)? as i32 };
            if dst_vi {
                write_varint(&mut out, diff);
            } else {
                (diff as u8).encode(&mut out);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::ContainerButtonClick => {
            let src_cid_vi = src >= ProtocolVersion::V1_21_2;
            let dst_cid_vi = dst >= ProtocolVersion::V1_21_2;
            let src_btn_i8 = src <= ProtocolVersion::V1_20_5;
            let dst_btn_i8 = dst <= ProtocolVersion::V1_20_5;
            if src_cid_vi == dst_cid_vi && src_btn_i8 == dst_btn_i8 {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let cid = read_container_id(&mut r, src)?;
            write_container_id(&mut out, dst, cid);
            let btn = if src_btn_i8 { read_i8(&mut r)? as i32 } else { read_varint(&mut r)? };
            if dst_btn_i8 {
                (btn as i8).encode(&mut out);
            } else {
                write_varint(&mut out, btn);
            }
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::SignUpdate => {
            let src_263 = src >= ProtocolVersion::V26_3;
            let dst_263 = dst >= ProtocolVersion::V26_3;
            if src_263 == dst_263 {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            // BlockPos: i64
            copy_bytes(&mut r, &mut out, 8)?;
            if !src_263 {
                // <=26.2 (`pos | is_front: bool | 4*String`) -> >=26.3 (`pos | 4*String | VarInt SignTextSlot`)
                let is_front = read_bool(&mut r)?;
                for _ in 0..4 {
                    copy_str(&mut r, &mut out)?;
                }
                write_varint(&mut out, if is_front { 1 } else { 0 });
            } else {
                // >=26.3 (`pos | 4*String | VarInt SignTextSlot`) -> <=26.2 (`pos | is_front: bool | 4*String`)
                let lines = [
                    read_str(&mut r)?,
                    read_str(&mut r)?,
                    read_str(&mut r)?,
                    read_str(&mut r)?,
                ];
                let slot = read_varint(&mut r)?;
                write_bool(&mut out, slot != 0);
                for line in lines {
                    write_str(&mut out, &line);
                }
            }
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::SetBeacon => {
            if src == dst {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            for _ in 0..2 {
                if read_bool(&mut r)? {
                    let eff = read_varint(&mut r)?;
                    if let Some(mapped) = maps.map_registry(RegistryKind::MobEffect, src, dst, eff) {
                        write_bool(&mut out, true);
                        write_varint(&mut out, mapped);
                    } else {
                        write_bool(&mut out, false);
                    }
                } else {
                    write_bool(&mut out, false);
                }
            }
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::ClientCommand => {
            let act = read_varint(&mut r)?;
            if dst < ProtocolVersion::V26_1 && act >= 2 {
                return Ok(Vec::new());
            }
            write_varint(&mut out, act);
            Ok(vec![(dst_id, out)])
        }

        PlayServerbound::CustomPayload => {
            if src < ProtocolVersion::V26_4_1
                && dst >= ProtocolVersion::V26_4_1
                && mod_list_exceeds_779_caps(body)
            {
                return Ok(Vec::new());
            }
            Ok(vec![(dst_id, body.to_vec())])
        }

        // Everything else has identical wire body across 763..=777: zero-decode packet-ID remap!
        _ => Ok(vec![(dst_id, body.to_vec())]),
    }
}

struct CommonSpawnInfo {
    dim_type_id: i32,
    dim_type_name: String,
    dim_name: String,
    hashed_seed: i64,
    gamemode: i32,
    prev_gamemode: Option<i32>,
    is_debug: bool,
    is_flat: bool,
    death: Option<(String, i64)>,
    portal_cooldown: i32,
    sea_level: i32,
}

fn read_common_spawn_info(
    r: &mut &[u8],
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: &ConfigState,
    play: &mut PlayState,
) -> WireResult<CommonSpawnInfo> {
    let (dim_type_id, dim_type_name) = if src <= ProtocolVersion::V1_20_3 {
        let nm = read_str(r)?;
        play.current_sections = cfg.section_count_for_dim_name(src, &nm);
        play.current_min_y = cfg.min_y_for_dim_name(src, &nm);
        let id = cfg.dimension_id_for_name(dst, &nm);
        (id, nm)
    } else {
        let backend_dim_type = read_varint(r)?;
        play.current_sections = cfg.section_count_for_dim(backend_dim_type);
        play.current_min_y = cfg.min_y_for_dim(backend_dim_type);
        let nm = cfg.dimension_name_for_id(src, backend_dim_type);
        let client_dim_type = cfg.map_dynamic("minecraft:dimension_type", backend_dim_type);
        (client_dim_type, nm)
    };

    let dim_name = read_str(r)?;
    play.current_dimension = dim_name.clone();
    let hashed_seed = if src < ProtocolVersion::V26_4 {
        read_i64(r)?
    } else {
        0
    };

    let (gamemode, prev_gamemode): (i32, Option<i32>) = if src >= ProtocolVersion::V26_3 {
        let g = read_varint(r)?;
        let pg_raw = read_varint(r)?;
        let pg = if pg_raw == 0 {
            None
        } else {
            Some(
                pg_raw
                    .checked_sub(1)
                    .filter(|&v| v >= 0)
                    .ok_or(DecodeError::InvalidLength { len: pg_raw, max: i32::MAX })?,
            )
        };
        (g, pg)
    } else {
        let g = read_u8(r)? as i32;
        let pg_raw = read_i8(r)?;
        let pg = if pg_raw < 0 { None } else { Some(pg_raw as i32) };
        (g, pg)
    };

    let is_debug = if src < ProtocolVersion::V26_4 {
        read_bool(r)?
    } else {
        false
    };
    let is_flat = read_bool(r)?;
    let death = if read_bool(r)? {
        Some((read_str(r)?, read_i64(r)?))
    } else {
        None
    };
    let portal_cooldown = read_varint(r)?;
    let sea_level = if src >= ProtocolVersion::V1_21_2 {
        read_varint(r)?
    } else {
        63
    };
    Ok(CommonSpawnInfo {
        dim_type_id,
        dim_type_name,
        dim_name,
        hashed_seed,
        gamemode,
        prev_gamemode,
        is_debug,
        is_flat,
        death,
        portal_cooldown,
        sea_level,
    })
}

fn write_common_spawn_info(
    out: &mut Vec<u8>,
    dst: ProtocolVersion,
    info: &CommonSpawnInfo,
) -> WireResult<()> {
    if dst <= ProtocolVersion::V1_20_3 {
        write_str(out, &info.dim_type_name);
    } else {
        write_varint(out, info.dim_type_id);
    }
    write_str(out, &info.dim_name);
    if dst < ProtocolVersion::V26_4 {
        info.hashed_seed.encode(out);
    }
    if dst >= ProtocolVersion::V26_3 {
        write_varint(out, info.gamemode);
        let wire_pg = match info.prev_gamemode {
            None => 0,
            Some(v) => v
                .checked_add(1)
                .ok_or(DecodeError::InvalidLength { len: v, max: i32::MAX - 1 })?,
        };
        write_varint(out, wire_pg);
    } else {
        (info.gamemode as u8).encode(out);
        info.prev_gamemode.map_or(-1i8, |v| v as i8).encode(out);
    }
    if dst < ProtocolVersion::V26_4 {
        write_bool(out, info.is_debug);
    }
    write_bool(out, info.is_flat);
    write_bool(out, info.death.is_some());
    if let Some((ref ddim, dpos)) = info.death {
        write_str(out, ddim);
        dpos.encode(out);
    }
    write_varint(out, info.portal_cooldown);
    if dst >= ProtocolVersion::V1_21_2 {
        write_varint(out, info.sea_level);
    }
    Ok(())
}

fn translate_chat_type_bound(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    let src_holder = src >= ProtocolVersion::V1_21;
    let dst_holder = dst >= ProtocolVersion::V1_21;
    let raw = read_varint(r)?;
    match (src_holder, dst_holder) {
        (true, true) => {
            write_varint(out, raw);
            if raw == 0 {
                // Rare inline ChatType: copy chat + narration decorations (both versions are >= 1.21 NBT)
                out.extend_from_slice(r);
                *r = &[];
                return Ok(());
            }
        }
        (false, false) => {
            write_varint(out, raw);
        }
        (true, false) => {
            if raw == 0 {
                // Inline ChatType (2 decorations: translation_key, params, style NBT)
                for _ in 0..2 {
                    let _tk = read_str(r)?;
                    let np = read_count(r, 16)?;
                    for _ in 0..np {
                        let _ = read_varint(r)?;
                    }
                    let _style = read_nbt(r)?;
                }
                write_varint(out, 0);
            } else {
                write_varint(out, (raw - 1).max(0));
            }
        }
        (false, true) => {
            write_varint(out, raw.saturating_add(1).max(1));
        }
    }
    crate::text::copy_text_nbt(r, out, src, dst)?; // sender_name
    crate::text::copy_opt_text_nbt(r, out, src, dst)?; // target_name
    Ok(())
}

fn write_dummy_explode_sound_holder(out: &mut Vec<u8>, dst: ProtocolVersion) {
    let maps = ViaMappings::global();
    if maps
        .registry_id_by_name(RegistryKind::SoundEvent, dst, "minecraft:intentionally_empty")
        .is_some()
    {
        write_sound_holder_named_or_inline(out, dst, "minecraft:intentionally_empty");
    } else if maps
        .registry_id_by_name(RegistryKind::SoundEvent, dst, "minecraft:entity.generic.explode")
        .is_some()
    {
        write_sound_holder_named_or_inline(out, dst, "minecraft:entity.generic.explode");
    } else {
        write_sound_holder_named_or_inline(out, dst, "minecraft:intentionally_empty");
    }
}

fn entity_supports_body_equipment(et: &str) -> bool {
    let short = et.strip_prefix("minecraft:").unwrap_or(et);
    matches!(
        short,
        "wolf"
            | "horse"
            | "donkey"
            | "mule"
            | "skeleton_horse"
            | "zombie_horse"
            | "llama"
            | "trader_llama"
            | "happy_ghast"
            | "nautilus"
            | "zombie_nautilus"
    )
}

fn entity_supports_saddle_equipment(et: &str) -> bool {
    let short = et.strip_prefix("minecraft:").unwrap_or(et);
    matches!(
        short,
        "pig"
            | "strider"
            | "horse"
            | "donkey"
            | "mule"
            | "skeleton_horse"
            | "zombie_horse"
            | "camel"
            | "camel_husk"
            | "happy_ghast"
            | "nautilus"
            | "zombie_nautilus"
    )
}

fn translate_opt_number_format(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    let present = read_bool(r)?;
    write_bool(out, present);
    if !present {
        return Ok(());
    }
    let kind = read_varint(r)?;
    write_varint(out, kind);
    match kind {
        0 => {} // Blank
        1 => {
            // Styled: NBT compound
            if crate::text::needs_text_rewrite(src, dst) {
                let mut tag = read_nbt(r)?;
                crate::text::translate_text_tag(&mut tag, src, dst);
                try_write_nbt(out, &tag)?;
            } else {
                copy_nbt(r, out)?;
            }
        }
        2 => {
            // Fixed: Text component
            crate::text::copy_text_nbt(r, out, src, dst)?;
        }
        _ => {}
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PositionStepWire {
    x: f64,
    y: f64,
    z: f64,
    ticks: i32,
}

#[derive(Debug, Clone, PartialEq)]
enum PositionPathWire {
    Linear { x: f64, y: f64, z: f64 },
    Stepped { steps: Vec<PositionStepWire>, start_immediately: bool },
}

impl PositionPathWire {
    fn end_position(&self) -> (f64, f64, f64) {
        match self {
            Self::Linear { x, y, z } => (*x, *y, *z),
            Self::Stepped { steps, .. } => steps
                .last()
                .map_or((0.0, 0.0, 0.0), |s| (s.x, s.y, s.z)),
        }
    }
}

/// Convert world-border lerp durations across the 1.21.11 wire-unit boundary:
/// 1.21.10 and older use milliseconds, while 1.21.11 through 26.x use ticks.
fn translate_border_lerp_time(src: ProtocolVersion, dst: ProtocolVersion, lerp_time: i64) -> i64 {
    let src_ticks = src >= ProtocolVersion::V1_21_11;
    let dst_ticks = dst >= ProtocolVersion::V1_21_11;
    if src_ticks == dst_ticks {
        lerp_time
    } else if src_ticks {
        lerp_time.saturating_mul(50).min(i64::MAX)
    } else {
        lerp_time / 50
    }
}

fn read_position_path_wire(r: &mut &[u8], ver: ProtocolVersion) -> WireResult<PositionPathWire> {
    let kind = read_varint(r)?;
    if kind != 1 {
        return Ok(PositionPathWire::Linear {
            x: read_f64(r)?,
            y: read_f64(r)?,
            z: read_f64(r)?,
        });
    }
    let n = read_count(r, 4096)?;
    if n > r.len() / 25 {
        return Err(DecodeError::TooManyElements(n, r.len() / 25));
    }
    let mut steps = Vec::with_capacity(n);
    for _ in 0..n {
        steps.push(PositionStepWire {
            x: read_f64(r)?,
            y: read_f64(r)?,
            z: read_f64(r)?,
            ticks: read_varint(r)?,
        });
    }
    // 26.4 `PositionPath.Stepped` writes `startImmediately` after the steps.
    let start_immediately = ver >= ProtocolVersion::V26_4 && read_bool(r)?;
    Ok(PositionPathWire::Stepped { steps, start_immediately })
}

fn write_position_path_wire(out: &mut Vec<u8>, ver: ProtocolVersion, path: &PositionPathWire) {
    match path {
        PositionPathWire::Linear { x, y, z } => {
            write_varint(out, 0);
            x.encode(out);
            y.encode(out);
            z.encode(out);
        }
        PositionPathWire::Stepped { steps, start_immediately } => {
            write_varint(out, 1);
            write_varint(out, steps.len() as i32);
            for step in steps {
                step.x.encode(out);
                step.y.encode(out);
                step.z.encode(out);
                write_varint(out, step.ticks);
            }
            if ver >= ProtocolVersion::V26_4 {
                write_bool(out, *start_immediately);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VecDeltaStepWire {
    ticks: i32,
    xa: i16,
    ya: i16,
    za: i16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum VecDeltaWire {
    Linear { xa: i16, ya: i16, za: i16 },
    Stepped { steps: Vec<VecDeltaStepWire>, start_immediately: bool },
}

impl VecDeltaWire {
    fn total_delta(&self) -> (i16, i16, i16) {
        match self {
            Self::Linear { xa, ya, za } => (*xa, *ya, *za),
            Self::Stepped { steps, .. } => {
                let mut sx: i32 = 0;
                let mut sy: i32 = 0;
                let mut sz: i32 = 0;
                for step in steps {
                    sx = sx.saturating_add(step.xa as i32);
                    sy = sy.saturating_add(step.ya as i32);
                    sz = sz.saturating_add(step.za as i32);
                }
                (
                    sx.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                    sy.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                    sz.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                )
            }
        }
    }
}

fn read_move_delta(r: &mut &[u8], ver: ProtocolVersion) -> WireResult<(VecDeltaWire, bool)> {
    if ver >= ProtocolVersion::V26_3 {
        let props = read_varint(r)?;
        let on_ground = (props & 1) != 0;
        let step_count = ((props as u32) >> 1) as i32;
        if step_count < 0 || step_count > 1024 {
            return Err(DecodeError::InvalidLength { len: step_count, max: 1024 });
        }
        if step_count == 0 {
            let xa = read_i16(r)?;
            let ya = read_i16(r)?;
            let za = read_i16(r)?;
            Ok((VecDeltaWire::Linear { xa, ya, za }, on_ground))
        } else {
            // 26.4 `VecDelta.Stepped` writes `startImmediately` before the steps;
            // 26.3 has the same stepped entries without that flag.
            let start_immediately = ver >= ProtocolVersion::V26_4 && read_bool(r)?;
            if (step_count as usize) > r.len() / 7 {
                return Err(DecodeError::TooManyElements(step_count as usize, r.len() / 7));
            }
            let mut steps = Vec::with_capacity(step_count as usize);
            for _ in 0..step_count {
                steps.push(VecDeltaStepWire {
                    ticks: read_varint(r)?,
                    xa: read_i16(r)?,
                    ya: read_i16(r)?,
                    za: read_i16(r)?,
                });
            }
            Ok((VecDeltaWire::Stepped { steps, start_immediately }, on_ground))
        }
    } else {
        let xa = read_i16(r)?;
        let ya = read_i16(r)?;
        let za = read_i16(r)?;
        let og = read_bool(r)?;
        Ok((VecDeltaWire::Linear { xa, ya, za }, og))
    }
}

/// Pack a float yaw to the vanilla protocol byte angle.
#[inline]
fn pack_angle_byte(angle: f32) -> i8 {
    ((angle * 256.0 / 360.0).floor() as i32) as i8
}

/// Emit `RotateHead` after a translated sync/teleport packet when the target
/// protocol has no `yHeadRot` field in that packet. A 26.4 source forces the
/// packet even when body and head yaw currently agree: the backend regards the
/// sync as having delivered the head rotation, while pre-26.4 clients cannot
/// see that field and otherwise keep a stale head yaw.
fn push_translated_rotate_head(
    packets: &mut Vec<(i32, Vec<u8>)>,
    maps: &ViaMappings,
    dst: ProtocolVersion,
    eid: i32,
    yaw: f32,
    head_yaw: f32,
    force: bool,
) {
    let head = pack_angle_byte(head_yaw);
    if !force && head == pack_angle_byte(yaw) {
        return;
    }
    let Some(id) = maps.play_s2c(dst, PlayClientbound::RotateHead) else {
        return;
    };
    let mut body = Vec::with_capacity(6);
    write_varint(&mut body, eid);
    head.encode(&mut body);
    packets.push((id, body));
}

fn write_move_delta(out: &mut Vec<u8>, ver: ProtocolVersion, delta: &VecDeltaWire, on_ground: bool) {
    if ver >= ProtocolVersion::V26_3 {
        if let VecDeltaWire::Stepped { steps, start_immediately } = delta
            && !steps.is_empty()
        {
            write_varint(out, i32::from(on_ground) | ((steps.len() as i32) << 1));
            if ver >= ProtocolVersion::V26_4 {
                write_bool(out, *start_immediately);
            }
            for step in steps {
                write_varint(out, step.ticks);
                step.xa.encode(out);
                step.ya.encode(out);
                step.za.encode(out);
            }
            return;
        }
        let (xa, ya, za) = delta.total_delta();
        write_varint(out, i32::from(on_ground)); // step_count = 0 (Linear)
        xa.encode(out);
        ya.encode(out);
        za.encode(out);
    } else {
        let (xa, ya, za) = delta.total_delta();
        xa.encode(out);
        ya.encode(out);
        za.encode(out);
        write_bool(out, on_ground);
    }
}

fn vis_str_to_id(s: &str) -> i32 {
    match s {
        "never" => 1,
        "hideForOtherTeams" => 2,
        "hideForOwnTeam" => 3,
        _ => 0,
    }
}
fn vis_id_to_str(id: i32) -> &'static str {
    match id {
        1 => "never",
        2 => "hideForOtherTeams",
        3 => "hideForOwnTeam",
        _ => "always",
    }
}
fn coll_str_to_id(s: &str) -> i32 {
    match s {
        "never" => 1,
        "pushOtherTeams" => 2,
        "pushOwnTeam" => 3,
        _ => 0,
    }
}
fn coll_id_to_str(id: i32) -> &'static str {
    match id {
        1 => "never",
        2 => "pushOtherTeams",
        3 => "pushOwnTeam",
        _ => "always",
    }
}

fn translate_set_player_team(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    copy_str(r, out)?; // team name
    let mode = read_i8(r)?;
    mode.encode(out);

    if mode == 0 || mode == 2 {
        let mut display = Vec::new();
        let mut prefix = Vec::new();
        let mut suffix = Vec::new();
        let (options, vis, coll, color_opt): (i8, i32, i32, Option<i32>);

        if src >= ProtocolVersion::V26_2 {
            crate::text::copy_text_nbt(r, &mut display, src, dst)?;
            crate::text::copy_text_nbt(r, &mut prefix, src, dst)?;
            crate::text::copy_text_nbt(r, &mut suffix, src, dst)?;
            vis = read_varint(r)?;
            coll = read_varint(r)?;
            color_opt = if read_bool(r)? { Some(read_varint(r)?) } else { None };
            options = read_i8(r)?;
        } else {
            crate::text::copy_text_nbt(r, &mut display, src, dst)?;
            options = read_i8(r)?;
            vis = if src <= ProtocolVersion::V1_21_4 {
                vis_str_to_id(&read_str(r)?)
            } else {
                read_varint(r)?
            };
            coll = if src <= ProtocolVersion::V1_21_4 {
                coll_str_to_id(&read_str(r)?)
            } else {
                read_varint(r)?
            };
            let fmt = read_varint(r)?;
            color_opt = if (0..=15).contains(&fmt) { Some(fmt) } else { None };
            crate::text::copy_text_nbt(r, &mut prefix, src, dst)?;
            crate::text::copy_text_nbt(r, &mut suffix, src, dst)?;
        }

        if dst >= ProtocolVersion::V26_2 {
            out.extend_from_slice(&display);
            out.extend_from_slice(&prefix);
            out.extend_from_slice(&suffix);
            write_varint(out, vis);
            write_varint(out, coll);
            write_bool(out, color_opt.is_some());
            if let Some(c) = color_opt {
                write_varint(out, c);
            }
            options.encode(out);
        } else {
            out.extend_from_slice(&display);
            options.encode(out);
            if dst <= ProtocolVersion::V1_21_4 {
                write_str(out, vis_id_to_str(vis));
                write_str(out, coll_id_to_str(coll));
            } else {
                write_varint(out, vis);
                write_varint(out, coll);
            }
            write_varint(out, color_opt.unwrap_or(21)); // 21 = RESET
            out.extend_from_slice(&prefix);
            out.extend_from_slice(&suffix);
        }
    }

    if mode == 0 || mode == 3 || mode == 4 {
        // Players list
        out.extend_from_slice(r);
    }
    Ok(())
}

fn translate_update_advancements(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    write_bool(out, read_bool(r)?); // reset
    let n_added = read_count(r, 4096)?;
    write_varint(out, n_added as i32);

    let sf = if src >= ProtocolVersion::V26_1 { SlotForm::ItemStackTemplate } else { SlotForm::Slot };
    let df = if dst >= ProtocolVersion::V26_1 { SlotForm::ItemStackTemplate } else { SlotForm::Slot };

    for _ in 0..n_added {
        copy_str(r, out)?; // advancement id
        let has_parent = read_bool(r)?;
        write_bool(out, has_parent);
        if has_parent {
            copy_str(r, out)?;
        }

        // Read display data
        let has_display = read_bool(r)?;
        let mut disp_buf = Vec::new();
        let mut disp_xy = (0.0f32, 0.0f32);
        if has_display {
            crate::text::copy_text_nbt(r, &mut disp_buf, src, dst)?; // title
            crate::text::copy_text_nbt(r, &mut disp_buf, src, dst)?; // description
            translate_item_template_or_slot_with_cfg(r, &mut disp_buf, src, dst, sf, df, cfg)?; // icon
            write_varint(&mut disp_buf, read_varint(r)?); // frame_type
            let flags = read_i32(r)?;
            flags.encode(&mut disp_buf);
            if flags & 0x01 != 0 {
                copy_str(r, &mut disp_buf)?;
            }
            if src < ProtocolVersion::V26_3 {
                disp_xy = (read_f32(r)?, read_f32(r)?);
            }
        }

        // Legacy 1.20.1 (763) carries a `criteria` map (string keys, empty values on the wire)
        // between `displayData` and `requirements`.
        if src == ProtocolVersion::V1_20 {
            let n_crit = read_count(r, 4096)?;
            for _ in 0..n_crit {
                let _ = read_str(r)?;
            }
        }

        // Requirements + sends_telemetry (1.20 / 763+)
        let mut req_buf = Vec::new();
        let nr = read_count(r, 4096)?;
        let mut criteria: Vec<String> = Vec::new();
        let mut seen_criteria = rustc_hash::FxHashSet::default();
        write_varint(&mut req_buf, nr as i32);
        for _ in 0..nr {
            let nc = read_count(r, 4096)?;
            write_varint(&mut req_buf, nc as i32);
            for _ in 0..nc {
                let crit = read_str(r)?;
                if dst == ProtocolVersion::V1_20 && seen_criteria.insert(crit.clone()) {
                    criteria.push(crit.clone());
                }
                write_str(&mut req_buf, &crit);
            }
        }
        let sends_telemetry = if src >= ProtocolVersion::V1_20 {
            read_bool(r)?
        } else {
            false
        };
        if dst >= ProtocolVersion::V1_20 {
            write_bool(&mut req_buf, sends_telemetry);
        }

        if src >= ProtocolVersion::V26_3 {
            disp_xy = (read_f32(r)?, read_f32(r)?);
        }

        write_bool(out, has_display);
        if has_display {
            out.extend_from_slice(&disp_buf);
            if dst < ProtocolVersion::V26_3 {
                disp_xy.0.encode(out);
                disp_xy.1.encode(out);
            }
        }
        if dst == ProtocolVersion::V1_20 {
            write_varint(out, criteria.len() as i32);
            for crit in &criteria {
                write_str(out, crit);
            }
        }
        out.extend_from_slice(&req_buf);
        if dst >= ProtocolVersion::V26_3 {
            disp_xy.0.encode(out);
            disp_xy.1.encode(out);
        }
    }

    // Removed identifiers
    let n_rem = read_count(r, 4096)?;
    write_varint(out, n_rem as i32);
    for _ in 0..n_rem {
        copy_str(r, out)?;
    }

    // Progress map
    let n_prog = read_count(r, 4096)?;
    write_varint(out, n_prog as i32);
    for _ in 0..n_prog {
        copy_str(r, out)?;
        let n_crit = read_count(r, 4096)?;
        write_varint(out, n_crit as i32);
        for _ in 0..n_crit {
            copy_str(r, out)?;
            let done = read_bool(r)?;
            write_bool(out, done);
            if done {
                copy_bytes(r, out, 8)?;
            }
        }
    }

    let show = if src >= ProtocolVersion::V1_21_5 {
        read_bool(r)?
    } else {
        true
    };
    if dst >= ProtocolVersion::V1_21_5 {
        write_bool(out, show);
    }
    Ok(())
}

/// Build an `UpdateAttributes` packet adjusting `jump_strength` to emulate legacy (`<=1.20.4`)
/// negative `jump_boost` amplifiers (`-128..=-1`) on `>=1.20.5` clients, or restoring the base
/// `0.42` jump strength with no modifiers when `amp_i8` is `None`.
fn build_neg_jump_boost_attr_pkt(
    maps: &ViaMappings,
    dst: ProtocolVersion,
    eid: i32,
    amp_i8: Option<i8>,
) -> Option<(i32, Vec<u8>)> {
    let pkt_id = maps.play_s2c(dst, PlayClientbound::UpdateAttributes)?;
    let attr_id = maps
        .registry_id_by_name(RegistryKind::Attribute, dst, "minecraft:jump_strength")
        .or_else(|| {
            maps.registry_id_by_name(RegistryKind::Attribute, dst, "minecraft:generic.jump_strength")
        })?;
    let mut out = Vec::with_capacity(64);
    write_varint(&mut out, eid);
    write_varint(&mut out, 1); // 1 attribute
    write_varint(&mut out, attr_id);
    0.42f64.encode(&mut out); // vanilla default player jump_strength
    match amp_i8 {
        Some(amp) => {
            // In <=1.20.4, jump_boost adds `0.1 * (amp + 1)` to base jump velocity `0.42`.
            // Emulate via `ADD_MULTIPLIED_TOTAL` (op = 2) clamped to `[-1.0, 0.0]`.
            let mult = (((amp as f64) + 1.0) * 0.1 / 0.42).clamp(-1.0, 0.0);
            write_varint(&mut out, 1); // 1 modifier
            let mod_id = "beichen:legacy_neg_jump_boost";
            if dst <= ProtocolVersion::V1_20_5 {
                Uuid::new_v3(&Uuid::NAMESPACE_OID, mod_id.as_bytes()).encode(&mut out);
            } else {
                write_str(&mut out, mod_id);
            }
            mult.encode(&mut out);
            2i8.encode(&mut out); // ADD_MULTIPLIED_TOTAL
        }
        None => {
            write_varint(&mut out, 0); // clear modifiers
        }
    }
    Some((pkt_id, out))
}

#[cfg(test)]
mod play_translation_tests {
    use super::*;

    fn translate_s2c(
        canon: PlayClientbound,
        body: &[u8],
        src: ProtocolVersion,
        dst: ProtocolVersion,
    ) -> Vec<(i32, Vec<u8>)> {
        let maps = ViaMappings::global();
        let raw_id = maps.play_s2c(src, canon).expect("source packet id");
        let mut cfg = ConfigState::default();
        let mut play = PlayState::default();
        translate_play_clientbound(raw_id, body, src, dst, &mut cfg, &mut play)
            .expect("packet translation")
    }

    fn linear_position_sync(eid: i32, yaw: f32, head_yaw: f32) -> Vec<u8> {
        let mut body = Vec::new();
        write_varint(&mut body, eid);
        write_varint(&mut body, 0); // Linear PositionPath
        1.0f64.encode(&mut body);
        64.0f64.encode(&mut body);
        (-2.0f64).encode(&mut body);
        yaw.encode(&mut body);
        15.0f32.encode(&mut body);
        head_yaw.encode(&mut body);
        write_bool(&mut body, true);
        body
    }

    #[test]
    fn rotate_head_is_forced_for_26_4_position_sync_on_pre_26_4_clients() {
        let maps = ViaMappings::global();
        let body = linear_position_sync(42, 30.0, 30.0);
        for dst in [ProtocolVersion::V1_21_11, ProtocolVersion::V26_3] {
            let out = translate_s2c(
                PlayClientbound::EntityPositionSync,
                &body,
                ProtocolVersion::V26_4,
                dst,
            );
            assert_eq!(out.len(), 2, "26.4 -> {dst} must append RotateHead even when yaw == head_yaw");
            assert_eq!(
                out[1].0,
                maps.play_s2c(dst, PlayClientbound::RotateHead).expect("RotateHead id")
            );
            let mut r = out[1].1.as_slice();
            assert_eq!(read_varint(&mut r).unwrap(), 42);
            assert_eq!(read_i8(&mut r).unwrap(), pack_angle_byte(30.0));
            assert!(r.is_empty());
        }
    }

    fn border_lerp_body(lerp_time: i64) -> Vec<u8> {
        let mut body = Vec::new();
        100.0f64.encode(&mut body);
        50.0f64.encode(&mut body);
        write_varlong(&mut body, lerp_time);
        body
    }

    fn initialize_border_body(lerp_time: i64) -> Vec<u8> {
        let mut body = Vec::new();
        8.0f64.encode(&mut body);
        (-4.0f64).encode(&mut body);
        100.0f64.encode(&mut body);
        50.0f64.encode(&mut body);
        write_varlong(&mut body, lerp_time);
        write_varint(&mut body, 60_000_000);
        write_varint(&mut body, 5);
        write_varint(&mut body, 300);
        body
    }

    #[test]
    fn border_lerp_time_translates_ticks_across_1_21_11_boundary() {
        for canon in [PlayClientbound::SetBorderLerpSize, PlayClientbound::InitializeBorder] {
            let make = if canon == PlayClientbound::SetBorderLerpSize {
                border_lerp_body
            } else {
                initialize_border_body
            };

            let same_units = translate_s2c(canon, &make(40), ProtocolVersion::V26_4, ProtocolVersion::V1_21_11);
            let mut r = same_units[0].1.as_slice();
            if canon == PlayClientbound::InitializeBorder {
                let _ = (read_f64(&mut r).unwrap(), read_f64(&mut r).unwrap());
            }
            let _ = (read_f64(&mut r).unwrap(), read_f64(&mut r).unwrap());
            assert_eq!(read_varlong(&mut r).unwrap(), 40, "1.21.11 already uses ticks");

            let older = translate_s2c(canon, &make(40), ProtocolVersion::V26_4, ProtocolVersion::V1_21_7);
            let mut r = older[0].1.as_slice();
            if canon == PlayClientbound::InitializeBorder {
                let _ = (read_f64(&mut r).unwrap(), read_f64(&mut r).unwrap());
            }
            let _ = (read_f64(&mut r).unwrap(), read_f64(&mut r).unwrap());
            assert_eq!(read_varlong(&mut r).unwrap(), 2_000, "1.21.8 uses milliseconds");

            let reverse = translate_s2c(canon, &make(2_000), ProtocolVersion::V1_21_7, ProtocolVersion::V26_4);
            let mut r = reverse[0].1.as_slice();
            if canon == PlayClientbound::InitializeBorder {
                let _ = (read_f64(&mut r).unwrap(), read_f64(&mut r).unwrap());
            }
            let _ = (read_f64(&mut r).unwrap(), read_f64(&mut r).unwrap());
            assert_eq!(read_varlong(&mut r).unwrap(), 40, "milliseconds convert back to ticks");
        }
    }

    #[test]
    fn stepped_movement_is_preserved_for_26_3_clients() {
        let mut sync = Vec::new();
        write_varint(&mut sync, 42);
        write_varint(&mut sync, 1); // PositionPath::Stepped
        write_varint(&mut sync, 2);
        for (x, y, z, ticks) in [
            (1.0f64, 64.0f64, -2.0f64, 0i32),
            (3.5f64, 65.0f64, 4.5f64, 2i32),
        ] {
            x.encode(&mut sync);
            y.encode(&mut sync);
            z.encode(&mut sync);
            write_varint(&mut sync, ticks);
        }
        write_bool(&mut sync, true); // 26.4-only trailing start_immediately
        30.0f32.encode(&mut sync);
        15.0f32.encode(&mut sync);
        30.0f32.encode(&mut sync);
        write_bool(&mut sync, true);

        let out = translate_s2c(
            PlayClientbound::EntityPositionSync,
            &sync,
            ProtocolVersion::V26_4,
            ProtocolVersion::V26_3,
        );
        assert_eq!(out.len(), 2, "position sync plus forced RotateHead");
        let mut r = out[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 42);
        assert_eq!(read_varint(&mut r).unwrap(), 1, "26.3 keeps PositionPath::Stepped");
        assert_eq!(read_varint(&mut r).unwrap(), 2);
        for (x, y, z, ticks) in [
            (1.0f64, 64.0f64, -2.0f64, 0i32),
            (3.5f64, 65.0f64, 4.5f64, 2i32),
        ] {
            assert_eq!(read_f64(&mut r).unwrap(), x);
            assert_eq!(read_f64(&mut r).unwrap(), y);
            assert_eq!(read_f64(&mut r).unwrap(), z);
            assert_eq!(read_varint(&mut r).unwrap(), ticks);
        }
        assert_eq!(read_f32(&mut r).unwrap(), 30.0);
        assert_eq!(read_f32(&mut r).unwrap(), 15.0);
        assert!(read_bool(&mut r).unwrap());
        assert!(r.is_empty(), "26.3 PositionPath must not carry start_immediately");

        let mut mv = Vec::new();
        write_varint(&mut mv, 7);
        write_varint(&mut mv, 5); // on_ground=true | 2 steps << 1
        write_bool(&mut mv, true); // 26.4-only leading start_immediately
        for (ticks, xa, ya, za) in [(1i32, 100i16, -20i16, 10i16), (2, 50, 0, -10)] {
            write_varint(&mut mv, ticks);
            xa.encode(&mut mv);
            ya.encode(&mut mv);
            za.encode(&mut mv);
        }
        64i8.encode(&mut mv);
        (-64i8).encode(&mut mv);

        let out = translate_s2c(
            PlayClientbound::MoveEntityPosRot,
            &mv,
            ProtocolVersion::V26_4,
            ProtocolVersion::V26_3,
        );
        let mut r = out[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 7);
        assert_eq!(read_varint(&mut r).unwrap(), 5, "26.3 keeps both stepped VecDelta entries");
        for (ticks, xa, ya, za) in [(1i32, 100i16, -20i16, 10i16), (2, 50, 0, -10)] {
            assert_eq!(read_varint(&mut r).unwrap(), ticks);
            assert_eq!(read_i16(&mut r).unwrap(), xa);
            assert_eq!(read_i16(&mut r).unwrap(), ya);
            assert_eq!(read_i16(&mut r).unwrap(), za);
        }
        assert_eq!(read_i8(&mut r).unwrap(), 64);
        assert_eq!(read_i8(&mut r).unwrap(), -64);
        assert!(r.is_empty(), "26.3 VecDelta must not carry start_immediately");

        // Older destinations still receive the flattened forms: the final absolute
        // PositionPath endpoint and the sum of the relative VecDelta steps.
        let flat = translate_s2c(
            PlayClientbound::EntityPositionSync,
            &sync,
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
        );
        let mut r = flat[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 42);
        assert_eq!(read_f64(&mut r).unwrap(), 3.5);
        assert_eq!(read_f64(&mut r).unwrap(), 65.0);
        assert_eq!(read_f64(&mut r).unwrap(), 4.5);

        let flat_move = translate_s2c(
            PlayClientbound::MoveEntityPosRot,
            &mv,
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
        );
        let mut r = flat_move[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 7);
        assert_eq!(read_i16(&mut r).unwrap(), 150);
        assert_eq!(read_i16(&mut r).unwrap(), -20);
        assert_eq!(read_i16(&mut r).unwrap(), 0);
    }

    #[test]
    fn c2_legacy_spectator_left_click_routes_to_spectator_action() {
        let maps = ViaMappings::global();
        let mut cfg = ConfigState::default();
        let mut play = PlayState::default();

        // 1. Backend switches player to Spectator via GameEvent(CHANGE_GAME_MODE = 3, param = 3.0).
        let ge_id = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::GameEvent).unwrap();
        let mut ge_body = vec![3u8];
        ge_body.extend_from_slice(&3.0f32.to_be_bytes());
        translate_play_clientbound(
            ge_id,
            &ge_body,
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
            &mut cfg,
            &mut play,
        )
        .expect("game event");
        assert_eq!(play.gamemode, 3, "PlayState tracks Spectator gamemode");

        // 2. 1.21.11 spectator left-clicks entity 42 -> Interact(target=42, mode=1, sneaking=false).
        let interact_id = maps
            .play_c2s(ProtocolVersion::V1_21_11, PlayServerbound::Interact)
            .unwrap();
        let mut body = Vec::new();
        write_varint(&mut body, 42);
        write_varint(&mut body, 1); // ATTACK
        write_bool(&mut body, false);

        let out = translate_play_serverbound(
            interact_id,
            &body,
            ProtocolVersion::V1_21_11,
            ProtocolVersion::V26_4,
            &mut play,
        )
        .expect("translate spectator click to 26.4");
        assert_eq!(out.len(), 1);
        let spec_action_id = maps
            .play_c2s(ProtocolVersion::V26_4, PlayServerbound::SpectatorAction)
            .unwrap();
        assert_eq!(out[0].0, spec_action_id, "must emit SpectatorAction, not Attack");
        let mut r = out[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 43, "OptionalVarInt(42 + 1)");
        assert!(play.suppress_next_main_swing);
        assert!(!play.forward_next_main_swing);

        // 3. Same click toward 26.1 backend emits SpectateEntity(42).
        let out_261 = translate_play_serverbound(
            interact_id,
            &body,
            ProtocolVersion::V1_21_11,
            ProtocolVersion::V26_1,
            &mut play,
        )
        .expect("translate spectator click to 26.1");
        assert_eq!(out_261.len(), 1);
        let spec_ent_id = maps
            .play_c2s(ProtocolVersion::V26_1, PlayServerbound::SpectateEntity)
            .unwrap();
        assert_eq!(out_261[0].0, spec_ent_id);
        let mut r = out_261[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 42);

        // 4. Switching back to Survival via GameEvent(3, 0.0) restores Attack translation.
        let mut ge_surv = vec![3u8];
        ge_surv.extend_from_slice(&0.0f32.to_be_bytes());
        translate_play_clientbound(
            ge_id,
            &ge_surv,
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
            &mut cfg,
            &mut play,
        )
        .expect("survival game event");
        assert_eq!(play.gamemode, 0);

        let out_atk = translate_play_serverbound(
            interact_id,
            &body,
            ProtocolVersion::V1_21_11,
            ProtocolVersion::V26_4,
            &mut play,
        )
        .expect("translate survival attack");
        let atk_id = maps
            .play_c2s(ProtocolVersion::V26_4, PlayServerbound::Attack)
            .unwrap();
        assert_eq!(out_atk[0].0, atk_id);
        assert!(play.forward_next_main_swing);
    }

    #[test]
    fn interact_at_is_dropped_for_non_armor_stand_entities_into_26_4() {
        let maps = ViaMappings::global();
        let mut play = PlayState::default();
        play.entity_types.insert(10, "minecraft:horse".into());
        play.entity_types.insert(20, "minecraft:armor_stand".into());

        let interact_id = maps
            .play_c2s(ProtocolVersion::V1_21_11, PlayServerbound::Interact)
            .unwrap();
        let encode_interact_at = |target: i32| {
            let mut body = Vec::new();
            write_varint(&mut body, target);
            write_varint(&mut body, 2); // INTERACT_AT
            0.1f32.encode(&mut body);
            1.2f32.encode(&mut body);
            0.1f32.encode(&mut body);
            write_varint(&mut body, 0); // MAIN_HAND
            write_bool(&mut body, false);
            body
        };
        let encode_interact = |target: i32| {
            let mut body = Vec::new();
            write_varint(&mut body, target);
            write_varint(&mut body, 0); // INTERACT
            write_varint(&mut body, 0); // MAIN_HAND
            write_bool(&mut body, false);
            body
        };

        let horse_at = translate_play_serverbound(
            interact_id,
            &encode_interact_at(10),
            ProtocolVersion::V1_21_11,
            ProtocolVersion::V26_4,
            &mut play,
        )
        .expect("translate horse interact_at");
        assert!(
            horse_at.is_empty(),
            "1.21.11 INTERACT_AT on a horse must be dropped so a single right-click does not fire Interact twice"
        );

        let horse_use = translate_play_serverbound(
            interact_id,
            &encode_interact(10),
            ProtocolVersion::V1_21_11,
            ProtocolVersion::V26_4,
            &mut play,
        )
        .expect("translate horse interact");
        assert_eq!(horse_use.len(), 1);

        let stand_at = translate_play_serverbound(
            interact_id,
            &encode_interact_at(20),
            ProtocolVersion::V1_21_11,
            ProtocolVersion::V26_4,
            &mut play,
        )
        .expect("translate armor stand interact_at");
        assert_eq!(
            stand_at.len(),
            1,
            "armor stand must keep INTERACT_AT click location"
        );
    }

    #[test]
    fn explode_and_add_entity_motion_use_reference_sound_holder() {
        let maps = ViaMappings::global();
        let explode_12111 = maps
            .registry_id_by_name(
                RegistryKind::SoundEvent,
                ProtocolVersion::V1_21_11,
                "minecraft:entity.generic.explode",
            )
            .expect("1.21.11 sound registry must contain entity.generic.explode");
        let wind_burst_12111 = maps
            .registry_id_by_name(
                RegistryKind::SoundEvent,
                ProtocolVersion::V1_21_11,
                "minecraft:entity.breeze.wind_burst",
            )
            .expect("1.21.11 sound registry must contain entity.breeze.wind_burst");
        let intentionally_empty_12111 = maps.registry_id_by_name(
            RegistryKind::SoundEvent,
            ProtocolVersion::V1_21_11,
            "minecraft:intentionally_empty",
        );
        let expected_dummy_sound_wire = intentionally_empty_12111
            .unwrap_or(explode_12111)
            .checked_add(1)
            .unwrap();

        // 1. AddEntityMotion (26.4 -> 1.21.11) emits Explode with Holder::Reference sound at y = -10000.0
        let aem_id = maps
            .play_s2c(ProtocolVersion::V26_4, PlayClientbound::AddEntityMotion)
            .unwrap();
        let exp_12111_id = maps
            .play_s2c(ProtocolVersion::V1_21_11, PlayClientbound::Explode)
            .unwrap();
        let mut aem = Vec::new();
        write_varint(&mut aem, 99);
        write_lp_vec3(&mut aem, [0.25, 1.2, -0.5]);

        let mut cfg = ConfigState::default();
        let mut play = PlayState {
            player_entity_id: 99,
            ..PlayState::default()
        };
        let out = translate_play_clientbound(
            aem_id,
            &aem,
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
            &mut cfg,
            &mut play,
        )
        .expect("AddEntityMotion -> Explode");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, exp_12111_id);
        let mut r = out[0].1.as_slice();
        assert_eq!(read_f64(&mut r).unwrap(), 0.0);
        assert_eq!(read_f64(&mut r).unwrap(), -10_000.0);
        assert_eq!(read_f64(&mut r).unwrap(), 0.0);
        assert_eq!(read_f32(&mut r).unwrap(), 0.0); // radius
        assert_eq!(read_i32(&mut r).unwrap(), 0); // block_count
        assert!(read_bool(&mut r).unwrap()); // has_knockback
        let _kx = read_f64(&mut r).unwrap();
        let ky = read_f64(&mut r).unwrap();
        let _kz = read_f64(&mut r).unwrap();
        assert!(ky > 1.0, "vertical knockback preserved");
        let _part_id = read_varint(&mut r).unwrap();
        let sound_wire = read_varint(&mut r).unwrap();
        assert_eq!(
            sound_wire, expected_dummy_sound_wire,
            "AddEntityMotion -> Explode must emit compact Holder::Reference sound"
        );
        assert_eq!(read_varint(&mut r).unwrap(), 0); // block_particles
        assert!(r.is_empty());

        // 2. Explode (26.4 -> 1.21.11) with no particle & no sound uses Holder::Reference fallback.
        let exp_264_id = maps
            .play_s2c(ProtocolVersion::V26_4, PlayClientbound::Explode)
            .unwrap();
        let mut exp_empty = Vec::new();
        1.0f64.encode(&mut exp_empty);
        64.0f64.encode(&mut exp_empty);
        2.0f64.encode(&mut exp_empty);
        2.0f32.encode(&mut exp_empty); // radius
        0i32.encode(&mut exp_empty); // block_count
        write_bool(&mut exp_empty, false); // has_part
        write_bool(&mut exp_empty, false); // has_sound
        write_varint(&mut exp_empty, 0); // block_particles

        let out_fallback = translate_play_clientbound(
            exp_264_id,
            &exp_empty,
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
            &mut cfg,
            &mut play,
        )
        .expect("Explode default fallback");
        assert_eq!(out_fallback.len(), 1);
        assert_eq!(out_fallback[0].0, exp_12111_id);
        let mut r = out_fallback[0].1.as_slice();
        let _ = (
            read_f64(&mut r).unwrap(),
            read_f64(&mut r).unwrap(),
            read_f64(&mut r).unwrap(),
            read_f32(&mut r).unwrap(),
            read_i32(&mut r).unwrap(),
        );
        assert!(!read_bool(&mut r).unwrap()); // has_knockback
        let _ = read_varint(&mut r).unwrap(); // particle
        assert_eq!(read_varint(&mut r).unwrap(), explode_12111 + 1);
        assert_eq!(read_varint(&mut r).unwrap(), 0); // block_particles
        assert!(r.is_empty());

        // 3. Inline vanilla sound without fixed_range promotes to Holder::Reference.
        let mut exp_inline = Vec::new();
        0.0f64.encode(&mut exp_inline);
        64.0f64.encode(&mut exp_inline);
        0.0f64.encode(&mut exp_inline);
        1.0f32.encode(&mut exp_inline); // radius
        0i32.encode(&mut exp_inline); // block_count
        write_bool(&mut exp_inline, false); // has_part
        write_bool(&mut exp_inline, true); // has_sound
        write_varint(&mut exp_inline, 0); // inline
        write_str(&mut exp_inline, "minecraft:entity.breeze.wind_burst");
        write_bool(&mut exp_inline, false); // no fixed_range
        write_varint(&mut exp_inline, 0); // block_particles

        let out_inline = translate_play_clientbound(
            exp_264_id,
            &exp_inline,
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
            &mut cfg,
            &mut play,
        )
        .expect("Explode inline wind_burst");
        let mut r = out_inline[0].1.as_slice();
        let _ = (
            read_f64(&mut r).unwrap(),
            read_f64(&mut r).unwrap(),
            read_f64(&mut r).unwrap(),
            read_f32(&mut r).unwrap(),
            read_i32(&mut r).unwrap(),
        );
        assert!(!read_bool(&mut r).unwrap());
        let _ = read_varint(&mut r).unwrap();
        assert_eq!(read_varint(&mut r).unwrap(), wind_burst_12111 + 1);
        assert_eq!(read_varint(&mut r).unwrap(), 0);
        assert!(r.is_empty());

        // 4. Inline vanilla sound WITH fixed_range stays inline; custom namespace stays inline.
        let mut exp_fixed_range = Vec::new();
        0.0f64.encode(&mut exp_fixed_range);
        64.0f64.encode(&mut exp_fixed_range);
        0.0f64.encode(&mut exp_fixed_range);
        1.0f32.encode(&mut exp_fixed_range);
        0i32.encode(&mut exp_fixed_range);
        write_bool(&mut exp_fixed_range, false);
        write_bool(&mut exp_fixed_range, true);
        write_varint(&mut exp_fixed_range, 0);
        write_str(&mut exp_fixed_range, "minecraft:entity.generic.explode");
        write_bool(&mut exp_fixed_range, true);
        32.0f32.encode(&mut exp_fixed_range);
        write_varint(&mut exp_fixed_range, 0);

        let out_fr = translate_play_clientbound(
            exp_264_id,
            &exp_fixed_range,
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
            &mut cfg,
            &mut play,
        )
        .expect("Explode inline fixed_range");
        let mut r = out_fr[0].1.as_slice();
        let _ = (
            read_f64(&mut r).unwrap(),
            read_f64(&mut r).unwrap(),
            read_f64(&mut r).unwrap(),
            read_f32(&mut r).unwrap(),
            read_i32(&mut r).unwrap(),
        );
        assert!(!read_bool(&mut r).unwrap());
        let _ = read_varint(&mut r).unwrap();
        assert_eq!(read_varint(&mut r).unwrap(), 0);
        assert_eq!(read_str(&mut r).unwrap(), "minecraft:entity.generic.explode");
        assert!(read_bool(&mut r).unwrap());
        assert_eq!(read_f32(&mut r).unwrap(), 32.0);
        assert_eq!(read_varint(&mut r).unwrap(), 0);
        assert!(r.is_empty());

        let mut custom_buf = Vec::new();
        write_varint(&mut custom_buf, 0);
        write_str(&mut custom_buf, "custom:boom");
        write_bool(&mut custom_buf, false);
        let mut cr = custom_buf.as_slice();
        let mut cout = Vec::new();
        assert!(try_translate_sound_holder(
            &mut cr,
            &mut cout,
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
        )
        .unwrap());
        let mut cor = cout.as_slice();
        assert_eq!(read_varint(&mut cor).unwrap(), 0);
        assert_eq!(read_str(&mut cor).unwrap(), "custom:boom");
        assert!(!read_bool(&mut cor).unwrap());
        assert!(cor.is_empty());
    }

    #[test]
    fn set_equipment_strips_empty_body_and_saddle_for_non_mounts() {
        let maps = ViaMappings::global();
        let eq_264_id = maps
            .play_s2c(ProtocolVersion::V26_4, PlayClientbound::SetEquipment)
            .unwrap();
        let eq_12111_id = maps
            .play_s2c(ProtocolVersion::V1_21_11, PlayClientbound::SetEquipment)
            .unwrap();
        let stone_id = maps
            .registry_id_by_name(RegistryKind::Item, ProtocolVersion::V26_4, "minecraft:stone")
            .expect("stone item id");

        let encode_empty_slot = |buf: &mut Vec<u8>| buf.push(0);
        let encode_stone_slot = |buf: &mut Vec<u8>| {
            write_varint(buf, 1); // count
            write_varint(buf, stone_id);
            write_varint(buf, 0); // added components
            write_varint(buf, 0); // removed components
        };
        let encode_packet = |eid: i32, entries: &[(u8, bool)]| {
            let mut body = Vec::new();
            write_varint(&mut body, eid);
            for (i, &(slot, nonempty)) in entries.iter().enumerate() {
                body.push(if i + 1 < entries.len() { slot | 0x80 } else { slot });
                if nonempty {
                    encode_stone_slot(&mut body);
                } else {
                    encode_empty_slot(&mut body);
                }
            }
            body
        };
        let decode_slot_ids = |mut r: &[u8]| -> (i32, Vec<(u8, bool)>) {
            let eid = read_varint(&mut r).unwrap();
            let mut out = Vec::new();
            loop {
                let b = read_u8(&mut r).unwrap();
                let more = (b & 0x80) != 0;
                let slot = b & 0x7F;
                let count = read_varint(&mut r).unwrap();
                if count > 0 {
                    let _item = read_varint(&mut r).unwrap();
                    let _add = read_varint(&mut r).unwrap();
                    let _rem = read_varint(&mut r).unwrap();
                }
                out.push((slot, more));
                if !more {
                    break;
                }
            }
            assert!(r.is_empty());
            (eid, out)
        };

        let mut cfg = ConfigState::default();
        let mut play = PlayState::default();
        play.entity_types.insert(1, "minecraft:villager".into());
        play.entity_types.insert(2, "minecraft:armor_stand".into());
        play.entity_types.insert(3, "minecraft:wolf".into());
        play.entity_types.insert(4, "minecraft:pig".into());
        play.entity_types.insert(5, "minecraft:horse".into());

        // Villager: keep MainHand(0) + Head(5), drop empty Body(6) + Saddle(7), clear 0x80 on Head(5).
        let out = translate_play_clientbound(
            eq_264_id,
            &encode_packet(1, &[(0, false), (5, true), (6, false), (7, false)]),
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
            &mut cfg,
            &mut play,
        )
        .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, eq_12111_id);
        let (eid, slots) = decode_slot_ids(&out[0].1);
        assert_eq!(eid, 1);
        assert_eq!(slots, vec![(0, true), (5, false)]);

        // Armor stand with only empty Body + Saddle: packet dropped completely.
        let out = translate_play_clientbound(
            eq_264_id,
            &encode_packet(2, &[(6, false), (7, false)]),
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
            &mut cfg,
            &mut play,
        )
        .unwrap();
        assert!(out.is_empty());

        // Wolf: keeps empty Body(6), drops empty Saddle(7).
        let out = translate_play_clientbound(
            eq_264_id,
            &encode_packet(3, &[(6, false), (7, false)]),
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
            &mut cfg,
            &mut play,
        )
        .unwrap();
        assert_eq!(decode_slot_ids(&out[0].1).1, vec![(6, false)]);

        // Pig: drops empty Body(6), keeps empty Saddle(7).
        let out = translate_play_clientbound(
            eq_264_id,
            &encode_packet(4, &[(6, false), (7, false)]),
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
            &mut cfg,
            &mut play,
        )
        .unwrap();
        assert_eq!(decode_slot_ids(&out[0].1).1, vec![(7, false)]);

        // Horse: keeps both empty Body(6) and Saddle(7).
        let out = translate_play_clientbound(
            eq_264_id,
            &encode_packet(5, &[(6, false), (7, false)]),
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
            &mut cfg,
            &mut play,
        )
        .unwrap();
        assert_eq!(decode_slot_ids(&out[0].1).1, vec![(6, true), (7, false)]);

        // Villager with non-empty Body(6) and Saddle(7): preserved.
        let out = translate_play_clientbound(
            eq_264_id,
            &encode_packet(1, &[(6, true), (7, true)]),
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
            &mut cfg,
            &mut play,
        )
        .unwrap();
        assert_eq!(decode_slot_ids(&out[0].1).1, vec![(6, true), (7, false)]);

        // Untracked entity with empty Body(6) and Saddle(7): preserved.
        let out = translate_play_clientbound(
            eq_264_id,
            &encode_packet(999, &[(6, false), (7, false)]),
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_11,
            &mut cfg,
            &mut play,
        )
        .unwrap();
        assert_eq!(decode_slot_ids(&out[0].1).1, vec![(6, true), (7, false)]);
    }

    #[test]
    fn set_objective_number_format_roundtrip_26_4_1_to_1_21_11() {
        use mc_nbt::Tag;
        let maps = ViaMappings::global();
        let obj_src = maps
            .play_s2c(ProtocolVersion::V26_4_1, PlayClientbound::SetObjective)
            .unwrap();
        let obj_dst = maps
            .play_s2c(ProtocolVersion::V1_21_11, PlayClientbound::SetObjective)
            .unwrap();

        let make_pkt = |nf_bytes: &[u8]| {
            let mut body = Vec::new();
            write_str(&mut body, "hp");
            body.push(0); // mode = CREATE
            try_write_nbt(&mut body, &Tag::String("HP".into())).unwrap();
            write_varint(&mut body, 0); // render_type = INTEGER
            body.extend_from_slice(nf_bytes);
            body
        };

        let mut styled_compound = mc_nbt::Compound::new();
        styled_compound.insert("color", Tag::String("red".into()));
        let mut styled_nf = vec![1u8, 1u8]; // present=true, kind=1(Styled)
        try_write_nbt(&mut styled_nf, &Tag::Compound(styled_compound.clone())).unwrap();

        let mut fixed_nf = vec![1u8, 2u8]; // present=true, kind=2(Fixed)
        try_write_nbt(&mut fixed_nf, &Tag::String("❤".into())).unwrap();

        let cases: Vec<(&str, Vec<u8>, Option<i32>)> = vec![
            ("none", vec![0u8], None),
            ("blank", vec![1u8, 0u8], Some(0)),
            ("styled", styled_nf, Some(1)),
            ("fixed", fixed_nf, Some(2)),
        ];

        let mut cfg = ConfigState::default();
        let mut play = PlayState::default();
        for (label, nf, expected_kind) in cases {
            let out = translate_play_clientbound(
                obj_src,
                &make_pkt(&nf),
                ProtocolVersion::V26_4_1,
                ProtocolVersion::V1_21_11,
                &mut cfg,
                &mut play,
            )
            .unwrap_or_else(|e| panic!("SetObjective {label}: {e}"));
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].0, obj_dst);
            let mut r = out[0].1.as_slice();
            assert_eq!(read_str(&mut r).unwrap(), "hp");
            assert_eq!(read_u8(&mut r).unwrap(), 0);
            assert_eq!(read_nbt(&mut r).unwrap(), Tag::String("HP".into()));
            assert_eq!(read_varint(&mut r).unwrap(), 0);
            let present = read_bool(&mut r).unwrap();
            match expected_kind {
                None => assert!(!present, "{label}: expected absent NumberFormat"),
                Some(k) => {
                    assert!(present, "{label}: expected present NumberFormat");
                    assert_eq!(read_varint(&mut r).unwrap(), k);
                    if k == 1 {
                        assert_eq!(
                            read_nbt(&mut r).unwrap(),
                            Tag::Compound(styled_compound.clone())
                        );
                    } else if k == 2 {
                        assert_eq!(read_nbt(&mut r).unwrap(), Tag::String("❤".into()));
                    }
                }
            }
            assert!(r.is_empty(), "{label}: trailing bytes in SetObjective");
        }
    }

    #[test]
    fn set_entity_data_player_and_cushion_26_4_1_to_26_2() {
        use mc_nbt::Tag;
        let maps = ViaMappings::global();
        let data_src = maps
            .play_s2c(ProtocolVersion::V26_4_1, PlayClientbound::SetEntityData)
            .unwrap();
        let data_dst = maps
            .play_s2c(ProtocolVersion::V26_2, PlayClientbound::SetEntityData)
            .unwrap();

        let mut cfg = ConfigState::default();
        let mut play = PlayState::default();
        play.entity_types.insert(10, "minecraft:player".into());
        play.entity_types.insert(20, "minecraft:cushion".into());

        // Player metadata (26.4.1 SER_777 -> 26.2 SER_775_776)
        let mut pbody = Vec::new();
        write_varint(&mut pbody, 10);
        // index 2: OptionalComponent (ser 6)
        pbody.push(2);
        write_varint(&mut pbody, 6);
        write_bool(&mut pbody, true);
        try_write_nbt(&mut pbody, &Tag::String("Steve".into())).unwrap();
        // index 6: Pose (ser 20)
        pbody.push(6);
        write_varint(&mut pbody, 20);
        write_varint(&mut pbody, 0); // STANDING
        // index 15: HumanoidArm (ser 42)
        pbody.push(15);
        write_varint(&mut pbody, 42);
        write_varint(&mut pbody, 1); // RIGHT
        // index 16: Byte skin parts (ser 0)
        pbody.push(16);
        write_varint(&mut pbody, 0);
        pbody.push(0x7F);
        // index 17: Float absorption (ser 3)
        pbody.push(17);
        write_varint(&mut pbody, 3);
        4.0f32.encode(&mut pbody);
        // index 18: Int score (ser 1)
        pbody.push(18);
        write_varint(&mut pbody, 1);
        write_varint(&mut pbody, 123);
        pbody.push(0xFF);

        let pout = translate_play_clientbound(
            data_src,
            &pbody,
            ProtocolVersion::V26_4_1,
            ProtocolVersion::V26_2,
            &mut cfg,
            &mut play,
        )
        .expect("Player SetEntityData 26.4.1 -> 26.2");
        assert_eq!(pout.len(), 1);
        assert_eq!(pout[0].0, data_dst);
        let mut r = pout[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 10);
        assert_eq!(read_u8(&mut r).unwrap(), 2);
        assert_eq!(read_varint(&mut r).unwrap(), 6);
        assert!(read_bool(&mut r).unwrap());
        assert_eq!(read_nbt(&mut r).unwrap(), Tag::String("Steve".into()));
        assert_eq!(read_u8(&mut r).unwrap(), 6);
        assert_eq!(read_varint(&mut r).unwrap(), 20);
        assert_eq!(read_varint(&mut r).unwrap(), 0);
        assert_eq!(read_u8(&mut r).unwrap(), 15);
        assert_eq!(read_varint(&mut r).unwrap(), 42);
        assert_eq!(read_varint(&mut r).unwrap(), 1);
        assert_eq!(read_u8(&mut r).unwrap(), 16);
        assert_eq!(read_varint(&mut r).unwrap(), 0);
        assert_eq!(read_u8(&mut r).unwrap(), 0x7F);
        assert_eq!(read_u8(&mut r).unwrap(), 17);
        assert_eq!(read_varint(&mut r).unwrap(), 3);
        assert_eq!(read_f32(&mut r).unwrap(), 4.0);
        assert_eq!(read_u8(&mut r).unwrap(), 18);
        assert_eq!(read_varint(&mut r).unwrap(), 1);
        assert_eq!(read_varint(&mut r).unwrap(), 123);
        assert_eq!(read_u8(&mut r).unwrap(), 0xFF);
        assert!(r.is_empty());

        // Cushion metadata: DyeColor (ser 43, index 8) must be dropped for 26.2.
        let mut cbody = Vec::new();
        write_varint(&mut cbody, 20);
        cbody.push(0);
        write_varint(&mut cbody, 0); // Byte flags
        cbody.push(0x00);
        cbody.push(8);
        write_varint(&mut cbody, 43); // DyeColor (26.3+ only)
        write_varint(&mut cbody, 14); // red
        cbody.push(0xFF);

        let cout = translate_play_clientbound(
            data_src,
            &cbody,
            ProtocolVersion::V26_4_1,
            ProtocolVersion::V26_2,
            &mut cfg,
            &mut play,
        )
        .expect("cushion SetEntityData 26.4.1 -> 26.2");
        assert_eq!(cout.len(), 1);
        assert_eq!(cout[0].0, data_dst);
        let mut r = cout[0].1.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 20);
        assert_eq!(read_u8(&mut r).unwrap(), 0);
        assert_eq!(read_varint(&mut r).unwrap(), 0);
        assert_eq!(read_u8(&mut r).unwrap(), 0x20); // invisible flag forced on fallback armor_stand
        assert_eq!(read_u8(&mut r).unwrap(), 15); // ArmorStand.DATA_CLIENT_FLAGS
        assert_eq!(read_varint(&mut r).unwrap(), 0); // Serializer::Byte
        assert_eq!(read_u8(&mut r).unwrap(), 0x10); // CLIENT_FLAG_MARKER
        assert_eq!(read_u8(&mut r).unwrap(), 0xFF);
        assert!(r.is_empty());
    }
}
