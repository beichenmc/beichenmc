//! Built-in in-process multi-version Rust Limbo (Auth Limbo + Zero-Kick Reconnect Limbo).
//!
//! Speaks native `26.4 (778)` and routes through `beichen-via` automatically so
//! **every Minecraft client from 1.20.1 (763) through 26.4 (778)** enters a clean,
//! lightweight 1-chunk void Limbo with zero external NanoLimbo JVM process!

use std::net::IpAddr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use beichen_via::text::{write_normalized_text_ver, write_plain_text_ver};
use beichen_via::wire::{write_bitset_bytes, write_byte_array, write_str, write_varint};
use beichen_via::{
    build_all_vanilla_registries, translate_update_tags, ConfigClientbound, ConfigServerbound,
    Phase, PlayClientbound, PlayServerbound, ProtocolVersion, ViaMappings, ViaSession,
};
use mc_data::block::Block;
use mc_data::math::BlockPos;
use mc_nbt::Tag;
use mc_protocol::{Decode, Encode};
use tokio::sync::mpsc;

use beichen_auth::{
    AuthAccount, AuthConfig, LimboBossBarColor, LimboBossBarOverlay, PasswordLoginOutcome,
};
use beichen_bans::PunishmentType;
use mc_protocol::packets::play_clientbound_ui::{
    BossBarColor, BossBarOverlay, BossBarProperties, BossEvent,
};
use mc_protocol::packets::play_clientbound_world::{
    ChangeDifficulty, Difficulty, GlobalPos, RespawnData, SetDefaultSpawnPosition, SetHeldSlot,
};
use mc_protocol::Identifier;
use mc_protocol::text::Text;
use rand::Rng;
use uuid::Uuid;

use crate::config::LimboWorldStyle;
use crate::framing::McConn;
use crate::plhide::is_command_blocked_for;
use crate::state::{PlayerControl, ProxyState};

/// Backend -> proxy plugin-message channel used by UHC WASM (and other modes) to arm or
/// trigger Restart-Limbo directly (`ARM|<title>`, `ENTER|<title>`, `DISARM`).
pub const RESTART_LIMBO_CHANNEL: &str = "beichen:restart_limbo";

/// Visual world layout served inside the built-in Rust Limbo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimboWorldKind {
    /// Auth / verification empty void in Overworld.
    AuthVoid,
    /// Restart-Limbo floating sanctuary platform in `minecraft:the_end` starry void.
    RestartPlatform,
    /// Restart-Limbo empty void (configured via `limbo.restart-world = "void"`).
    RestartVoid,
}

/// Outcome of running Auth Limbo for an unauthenticated player.
/// Entry mode for `run_auth_limbo`.
pub enum AuthLimboMode {
    /// Standard password login or registration (plus TOTP if enabled on the account).
    FullAuth,
    /// Player already proved first factor (IP session resume or Mojang online-mode) and must verify TOTP 2FA.
    TotpVerifyOnly(AuthAccount),
    /// Player already authenticated and must complete mandatory TOTP 2FA enrollment.
    TotpEnrollOnly(AuthAccount),
}

pub enum AuthLimboResult {
    Authenticated(Box<AuthAccount>),
    ForceLoggedIn,
    Disconnected(String),
}

/// Outcome of running Reconnect Limbo while waiting for a restarting backend.
pub enum ReconnectLimboResult {
    BackendReady(String),
    SwitchRequested(String),
    Kicked(String),
    TimedOut,
    Disconnected,
}

/// Build and cache the `UpdateTags` packet for each supported `ProtocolVersion`.
///
/// Real vanilla `1.20.2–26.3` clients receive `ConfigClientbound::UpdateTags` before
/// `FinishConfiguration`; `1.20.1 (763)` clients receive `PlayClientbound::UpdateTags` right after
/// Play `Login` (stored via `deferred_play_update_tags`). Built once per version from
/// `mc_data::tags::ALL` and translated via `beichen-via::translate_update_tags`.
pub fn cached_limbo_update_tags(client_ver: ProtocolVersion) -> Option<(i32, Vec<u8>)> {
    type CachedPacket = (i32, Vec<u8>);
    static CACHE: OnceLock<Vec<Option<CachedPacket>>> = OnceLock::new();
    let table = CACHE.get_or_init(|| {
        let maps = ViaMappings::global();
        let all_tags: &[mc_data::tags::TagRegistry] = &mc_data::tags::ALL;

        let mut body_263 = Vec::with_capacity(128 * 1024);
        write_varint(&mut body_263, all_tags.len() as i32);
        for reg in all_tags {
            write_str(&mut body_263, reg.name);
            write_varint(&mut body_263, reg.tags.len() as i32);
            for &(tag_name, ids) in reg.tags {
                write_str(&mut body_263, tag_name);
                write_varint(&mut body_263, ids.len() as i32);
                for &id in ids {
                    write_varint(&mut body_263, id);
                }
            }
        }

        ProtocolVersion::ALL
            .iter()
            .map(|&ver| {
                let pkt_id = if ver.has_configuration_phase() {
                    maps.config_s2c(ver, ConfigClientbound::UpdateTags)?
                } else {
                    maps.play_s2c(ver, PlayClientbound::UpdateTags)?
                };
                if ver >= ProtocolVersion::V26_4 {
                    Some((pkt_id, body_263.clone()))
                } else {
                    let cfg_state =
                        beichen_via::config_phase::build_config_state_between(ProtocolVersion::V26_4, ver);
                    let mut r = body_263.as_slice();
                    let mut out = Vec::with_capacity(body_263.len());
                    translate_update_tags(&mut r, &mut out, ProtocolVersion::V26_4, ver, &cfg_state)
                        .ok()?;
                    Some((pkt_id, out))
                }
            })
            .collect()
    });

    table.get(client_ver.idx()).and_then(|entry| entry.clone())
}

/// Maximum byte length of a client `minecraft:brand` / `MC|Brand` payload cached across Limbo
/// and server switches (prevents session memory pinning via oversized custom payloads).
pub(crate) const MAX_CACHED_BRAND_BYTES: usize = 1024;

/// Returns true if `body` is a `CustomPayload` packet carrying `minecraft:brand` (or legacy `MC|Brand`)
/// within the safe cache bound.
pub(crate) fn is_minecraft_brand_payload(body: &[u8]) -> bool {
    if body.len() > MAX_CACHED_BRAND_BYTES {
        return false;
    }
    let mut r = body;
    matches!(
        beichen_via::wire::read_str(&mut r).as_deref(),
        Ok("minecraft:brand" | "MC|Brand")
    )
}

fn block_state_id_or(name: &str, fallback: i32) -> i32 {
    Block::from_name(name)
        .map(|b| b.default_state().0 as i32)
        .unwrap_or(fallback)
}

fn end_dimension_type_id() -> i32 {
    ViaMappings::global()
        .synced_registry(ProtocolVersion::V26_4, "minecraft:dimension_type")
        .and_then(|s| {
            s.entries
                .iter()
                .position(|(k, _)| k == "minecraft:the_end")
                .map(|i| i as i32)
        })
        .unwrap_or(2)
}

fn end_biome_id() -> i32 {
    ViaMappings::global()
        .synced_registry(ProtocolVersion::V26_4, "minecraft:worldgen/biome")
        .and_then(|s| {
            s.entries
                .iter()
                .position(|(k, _)| k == "minecraft:the_end" || k == "minecraft:the_void")
                .map(|i| i as i32)
        })
        .unwrap_or(0)
}

/// Build one 26.4 `LevelChunkWithLight` body for the 16-section `minecraft:the_end` Restart-Limbo
/// world. Chunk `(0, 0)` holds a lit 7x7 Beichen sanctuary platform at `y = 63` (section 3,
/// local `y = 15`); surrounding chunks `(-1..=1, -1..=1)` are lightweight empty End air chunks.
fn build_restart_end_chunk_264(cx: i32, cz: i32, with_platform: bool) -> Vec<u8> {
    let biome = end_biome_id();
    let mut b = Vec::with_capacity(if with_platform { 9 * 1024 } else { 384 });
    cx.encode(&mut b);
    cz.encode(&mut b);
    write_varint(&mut b, 0); // 0 heightmaps

    let mut sections = Vec::with_capacity(if with_platform { 2560 } else { 16 * 8 });
    for sec in 0..16usize {
        if with_platform && sec == 3 {
            // Section 3 covers y = 48..=63; platform sits at world y = 63 (local y = 15).
            let palette = [
                0i32, // 0: minecraft:air
                block_state_id_or("minecraft:obsidian", 1),
                block_state_id_or("minecraft:red_nether_bricks", 1),
                block_state_id_or("minecraft:polished_blackstone_bricks", 1),
                block_state_id_or("minecraft:sea_lantern", 1),
                block_state_id_or("minecraft:gold_block", 1),
            ];

            let mut words = [0u64; 256]; // 4096 entries @ 4 bpe = 16 entries/u64 -> 256 u64s
            let mut non_empty = 0i16;
            let local_y = 15usize;
            for z in 5usize..=11 {
                for x in 5usize..=11 {
                    let dx = x.abs_diff(8);
                    let dz = z.abs_diff(8);
                    let ring = dx.max(dz);
                    let pal_idx: u64 = if (dx == 0 && dz == 0) || (ring == 3 && dx == 3 && dz == 3) {
                        4 // center & outer corner beacons (sea_lantern)
                    } else if ring == 3 {
                        1 // obsidian outer rim
                    } else if ring == 2 && dx == 2 && dz == 2 {
                        5 // inner corner gold accents
                    } else if ring == 2 {
                        2 // red_nether_bricks crimson ring
                    } else {
                        3 // polished_blackstone_bricks inner floor
                    };
                    let idx = (local_y << 8) | (z << 4) | x;
                    words[idx / 16] |= pal_idx << ((idx % 16) * 4);
                    non_empty += 1;
                }
            }

            non_empty.encode(&mut sections); // non_empty_block_count = 49
            0i16.encode(&mut sections); // fluid_count = 0 (26.1+)
            sections.push(4u8); // bpe = 4 (indirect palette)
            write_varint(&mut sections, palette.len() as i32);
            for state_id in palette {
                write_varint(&mut sections, state_id);
            }
            // 26.3 omits `data_array_len` (Via adds it automatically for 1.21.4!)
            for w in words {
                (w as i64).encode(&mut sections);
            }
            sections.push(0u8); // biomes: single-valued
            write_varint(&mut sections, biome);
        } else {
            0i16.encode(&mut sections); // non_empty = 0
            0i16.encode(&mut sections); // fluid_count = 0 (26.1+)
            sections.push(0u8); // bpe = 0 (air)
            write_varint(&mut sections, 0);
            sections.push(0u8); // bpe = 0 (biome)
            write_varint(&mut sections, biome);
        }
    }

    write_byte_array(&mut b, &sections);
    write_varint(&mut b, 0); // 0 block entities

    // Light data (26.3 bytes BitSets):
    // In a 16-section End world, light section index = section + 1 (0..=17).
    // Light sections 4, 5, 6 (chunk sections 3, 4, 5 = y 48..95) get full blocklight 15
    // so the floating sanctuary island and players standing on it are crisply illuminated.
    // Mark every light section 0..=17 explicitly initialized (either lit or empty) so
    // Minecraft's ClientChunkCache / LevelLightEngine immediately treats the chunk as light-ready.
    const ALL_END_LIGHT_SECTIONS: u64 = (1u64 << 18) - 1;
    if with_platform {
        let block_mask: u64 = (1u64 << 4) | (1u64 << 5) | (1u64 << 6);
        let empty_block_mask: u64 = ALL_END_LIGHT_SECTIONS & !block_mask;
        write_bitset_bytes(&mut b, &[]); // sky_y_mask
        write_bitset_bytes(&mut b, &[block_mask]); // block_y_mask
        write_bitset_bytes(&mut b, &[ALL_END_LIGHT_SECTIONS]); // empty_sky_y_mask
        write_bitset_bytes(&mut b, &[empty_block_mask]); // empty_block_y_mask
        write_varint(&mut b, 0); // 0 sky light arrays
        write_varint(&mut b, 3); // 3 block light arrays
        let full_light = [0xFFu8; 2048];
        for _ in 0..3 {
            write_byte_array(&mut b, &full_light);
        }
    } else {
        write_bitset_bytes(&mut b, &[]); // sky_y_mask
        write_bitset_bytes(&mut b, &[]); // block_y_mask
        write_bitset_bytes(&mut b, &[ALL_END_LIGHT_SECTIONS]); // empty_sky_y_mask
        write_bitset_bytes(&mut b, &[ALL_END_LIGHT_SECTIONS]); // empty_block_y_mask
        write_varint(&mut b, 0);
        write_varint(&mut b, 0);
    }
    b
}

/// Pre-encoded & Via-translated 3x3 chunk batch (`ChunkBatchStart` + 9 End chunks + `ChunkBatchFinished`)
/// for the Restart-Limbo floating sanctuary world, cached once per `ProtocolVersion` (`763..=778`).
/// Entering Restart-Limbo costs O(1) slice clone with zero per-player chunk packing or Via work!
pub fn cached_restart_platform_chunks(client_ver: ProtocolVersion) -> Vec<(i32, Vec<u8>)> {
    type CachedBatch = Vec<(i32, Vec<u8>)>;
    static CACHE: OnceLock<Vec<CachedBatch>> = OnceLock::new();
    let table = CACHE.get_or_init(|| {
        let maps = ViaMappings::global();
        let end_dim = end_dimension_type_id();
        let start_id = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::ChunkBatchStart);
        let chunk_id = maps
            .play_s2c(ProtocolVersion::V26_4, PlayClientbound::LevelChunkWithLight)
            .expect("26.4 LevelChunkWithLight id");
        let fin_id = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::ChunkBatchFinished);

        let mut raw_264: Vec<(i32, Vec<u8>)> = Vec::with_capacity(11);
        if let Some(id) = start_id {
            raw_264.push((id, Vec::new()));
        }
        for cz in -1..=1 {
            for cx in -1..=1 {
                raw_264.push((
                    chunk_id,
                    build_restart_end_chunk_264(cx, cz, cx == 0 && cz == 0),
                ));
            }
        }
        if let Some(id) = fin_id {
            let mut fb = Vec::with_capacity(4);
            write_varint(&mut fb, 9);
            raw_264.push((id, fb));
        }

        ProtocolVersion::ALL
            .iter()
            .map(|&ver| {
                if ver >= ProtocolVersion::V26_4 {
                    return raw_264.clone();
                }
                let mut via = ViaSession::new(ver, ProtocolVersion::V26_4);
                via.config = beichen_via::config_phase::build_config_state_between(
                    ProtocolVersion::V26_4,
                    ver,
                );
                via.play.current_sections = via.config.section_count_for_dim(end_dim);
                let mut out = Vec::with_capacity(raw_264.len());
                for (id, body) in &raw_264 {
                    if let Ok(pkts) = via.translate_clientbound(Phase::Play, *id, body) {
                        out.extend(pkts);
                    }
                }
                out
            })
            .collect()
    });

    table.get(client_ver.idx()).cloned().unwrap_or_default()
}

fn overworld_dimension_type_id() -> i32 {
    ViaMappings::global()
        .synced_registry(ProtocolVersion::V26_4, "minecraft:dimension_type")
        .and_then(|s| {
            s.entries
                .iter()
                .position(|(k, _)| k == "minecraft:overworld")
                .map(|i| i as i32)
        })
        .unwrap_or(0)
}

/// Build one 26.4 `LevelChunkWithLight` body for a 24-section Overworld void chunk, with all
/// 26 light sections (`0..=25`) explicitly marked empty-initialized so `LevelLightEngine` marks the
/// chunk light-ready immediately.
///
/// Chunks `(-1..=0, -1..=0)` carry an invisible 3x3 `minecraft:barrier` safety pad at `y = 63`
/// (section 7, local `y = 15`) beneath spawn `(0.5, 64.0, 0.5)` so clients that ignore or reset
/// `flying` abilities while typing `/login` cannot fall into the void.
fn build_void_overworld_chunk_264(cx: i32, cz: i32) -> Vec<u8> {
    const ALL_OW_LIGHT_SECTIONS: u64 = (1u64 << 26) - 1;
    const PAD_SECTION: usize = 7; // y = 48..=63 in Overworld (min_y = -64)
    const PAD_LOCAL_Y: usize = 15; // world y = 63

    let mut barrier_cells: Vec<(usize, usize)> = Vec::new();
    if (-1..=0).contains(&cx) && (-1..=0).contains(&cz) {
        for wz in -1..=1i32 {
            if wz.div_euclid(16) != cz {
                continue;
            }
            for wx in -1..=1i32 {
                if wx.div_euclid(16) != cx {
                    continue;
                }
                barrier_cells.push((wx.rem_euclid(16) as usize, wz.rem_euclid(16) as usize));
            }
        }
    }

    let mut b = Vec::with_capacity(if barrier_cells.is_empty() { 384 } else { 2560 });
    cx.encode(&mut b);
    cz.encode(&mut b);
    write_varint(&mut b, 0); // 0 heightmaps
    let mut sections = Vec::with_capacity(if barrier_cells.is_empty() { 24 * 8 } else { 24 * 8 + 2080 });
    for sec in 0..24usize {
        if sec == PAD_SECTION && !barrier_cells.is_empty() {
            let palette = [
                0i32, // 0: minecraft:air
                block_state_id_or("minecraft:barrier", 1),
            ];
            let mut words = [0u64; 256]; // 4096 entries @ 4 bpe = 16 entries/u64 -> 256 u64s
            for &(lx, lz) in &barrier_cells {
                let idx = (PAD_LOCAL_Y << 8) | (lz << 4) | lx;
                words[idx / 16] |= 1u64 << ((idx % 16) * 4);
            }
            (barrier_cells.len() as i16).encode(&mut sections); // non_empty_block_count
            0i16.encode(&mut sections); // fluid_count = 0 (26.1+)
            sections.push(4u8); // bpe = 4 (indirect palette)
            write_varint(&mut sections, palette.len() as i32);
            for state_id in palette {
                write_varint(&mut sections, state_id);
            }
            for w in words {
                (w as i64).encode(&mut sections);
            }
            sections.push(0); // bpe = 0 (single-valued biome 0)
            write_varint(&mut sections, 0);
        } else {
            0i16.encode(&mut sections); // non_empty = 0
            0i16.encode(&mut sections); // fluid_count = 0 (26.1+)
            sections.push(0); // bpe = 0 (single-valued air)
            write_varint(&mut sections, 0);
            sections.push(0); // bpe = 0 (single-valued biome 0)
            write_varint(&mut sections, 0);
        }
    }
    write_byte_array(&mut b, &sections);
    write_varint(&mut b, 0); // 0 block entities
    write_bitset_bytes(&mut b, &[]); // sky_y_mask
    write_bitset_bytes(&mut b, &[]); // block_y_mask
    write_bitset_bytes(&mut b, &[ALL_OW_LIGHT_SECTIONS]); // empty_sky_y_mask
    write_bitset_bytes(&mut b, &[ALL_OW_LIGHT_SECTIONS]); // empty_block_y_mask
    write_varint(&mut b, 0); // 0 sky arrays
    write_varint(&mut b, 0); // 0 block arrays
    b
}

/// Pre-encoded & Via-translated 3x3 Overworld void chunk batch (`ChunkBatchStart` + 9 empty chunks
/// `(-1..=1, -1..=1)` + `ChunkBatchFinished(9)`), cached once per `ProtocolVersion` (`763..=778`).
/// Sending all 8 neighbors around `(0, 0)` ensures vanilla `RenderSection.hasAllNeighbors()` is
/// true on frame 1 so Minecraft 1.21.9–26.4 never stalls on `"Loading terrain..."`!
pub fn cached_auth_void_chunks(client_ver: ProtocolVersion) -> Vec<(i32, Vec<u8>)> {
    type CachedBatch = Vec<(i32, Vec<u8>)>;
    static CACHE: OnceLock<Vec<CachedBatch>> = OnceLock::new();
    let table = CACHE.get_or_init(|| {
        let maps = ViaMappings::global();
        let ow_dim = overworld_dimension_type_id();
        let start_id = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::ChunkBatchStart);
        let chunk_id = maps
            .play_s2c(ProtocolVersion::V26_4, PlayClientbound::LevelChunkWithLight)
            .expect("26.4 LevelChunkWithLight id");
        let fin_id = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::ChunkBatchFinished);

        let mut raw_264: Vec<(i32, Vec<u8>)> = Vec::with_capacity(11);
        if let Some(id) = start_id {
            raw_264.push((id, Vec::new()));
        }
        for cz in -1..=1 {
            for cx in -1..=1 {
                raw_264.push((chunk_id, build_void_overworld_chunk_264(cx, cz)));
            }
        }
        if let Some(id) = fin_id {
            let mut fb = Vec::with_capacity(4);
            write_varint(&mut fb, 9);
            raw_264.push((id, fb));
        }

        ProtocolVersion::ALL
            .iter()
            .map(|&ver| {
                if ver >= ProtocolVersion::V26_4 {
                    return raw_264.clone();
                }
                let mut via = ViaSession::new(ver, ProtocolVersion::V26_4);
                via.config = beichen_via::config_phase::build_config_state_between(
                    ProtocolVersion::V26_4,
                    ver,
                );
                via.play.current_sections = via.config.section_count_for_dim(ow_dim);
                let mut out = Vec::with_capacity(raw_264.len());
                for (id, body) in &raw_264 {
                    if let Ok(pkts) = via.translate_clientbound(Phase::Play, *id, body) {
                        out.extend(pkts);
                    }
                }
                out
            })
            .collect()
    });

    table.get(client_ver.idx()).cloned().unwrap_or_default()
}

/// Complete Configuration phase for our in-process Limbo (works for ALL 769..=777 clients!).
/// Assumes client is currently in `Configuration` phase (either right after `LoginAcknowledged`,
/// or right after `StartConfiguration` + `ConfigurationAcknowledged`).
/// Captures any client `minecraft:brand` `CustomPayload` sent during Limbo Configuration into
/// `cached_brand` so it can be replayed to the real backend after leaving Limbo.
/// Maximum entries accepted in client `SelectKnownPacks` (prevents pre-auth CPU DoS).
const MAX_KNOWN_PACKS: usize = 64;

/// Strictly parse client `SelectKnownPacks` body without unbounded loops or ignored EOF errors.
pub(crate) fn parse_select_known_packs(body: &[u8], expected_pack_ver: &str) -> Result<bool> {
    let mut r = body;
    let n = beichen_via::wire::read_varint(&mut r)
        .map_err(|e| anyhow::anyhow!("malformed SelectKnownPacks count: {e}"))?;
    if n < 0 {
        bail!("negative SelectKnownPacks count {n}");
    }
    let count = n as usize;
    if count > MAX_KNOWN_PACKS || count > r.len() {
        bail!("excessive SelectKnownPacks count {count}");
    }
    let mut accepted = false;
    for _ in 0..count {
        let ns = beichen_via::wire::read_str(&mut r)
            .map_err(|e| anyhow::anyhow!("truncated SelectKnownPacks namespace: {e}"))?;
        let id = beichen_via::wire::read_str(&mut r)
            .map_err(|e| anyhow::anyhow!("truncated SelectKnownPacks id: {e}"))?;
        let ver = beichen_via::wire::read_str(&mut r)
            .map_err(|e| anyhow::anyhow!("truncated SelectKnownPacks version: {e}"))?;
        if ns == "minecraft" && id == "core" && ver == expected_pack_ver {
            accepted = true;
        }
    }
    Ok(accepted)
}

/// Encode the 26.4 `PlayClientbound::Login` body for Limbo (translated via `beichen-via` for <= 26.3).
pub(crate) fn build_limbo_login_body_264(dim_name: &str, dim_id: i32, sea_level: i32) -> Vec<u8> {
    let mut b = Vec::with_capacity(128);
    1i32.encode(&mut b); // player_id = 1
    false.encode(&mut b); // hardcore
    write_varint(&mut b, 1);
    write_str(&mut b, dim_name);
    write_varint(&mut b, 1); // max_players
    write_varint(&mut b, 2); // view_distance
    write_varint(&mut b, 2); // simulation_distance
    false.encode(&mut b); // reduced_debug_info
    true.encode(&mut b); // enable_respawn_screen
    false.encode(&mut b); // do_limited_crafting
    // CommonPlayerSpawnInfo (26.4: omits hashed_seed and is_debug)
    write_varint(&mut b, dim_id);
    write_str(&mut b, dim_name);
    write_varint(&mut b, 2); // Adventure gamemode
    write_varint(&mut b, 0); // previous = None
    true.encode(&mut b); // is_flat
    false.encode(&mut b); // no death pos
    write_varint(&mut b, 0); // portal cooldown
    write_varint(&mut b, sea_level);
    false.encode(&mut b); // online_mode (26.2+)
    false.encode(&mut b); // enforces_secure_chat
    b
}

/// Encode the 26.4 `PlayClientbound::PlayerAbilities` body for Limbo.
///
/// Platform worlds keep players grounded and invulnerable; void worlds enable
/// `invulnerable | flying | allow_flying` with `fly_speed = 0.0` so players stay put above
/// the invisible barrier safety pad even while entering credentials.
pub(crate) fn build_limbo_player_abilities_264(use_platform: bool) -> Vec<u8> {
    let mut b = Vec::with_capacity(9);
    if use_platform {
        0x01u8.encode(&mut b); // invulnerable (walkable sanctuary island)
        0.05f32.encode(&mut b); // fly_speed
    } else {
        (0x01u8 | 0x02u8 | 0x04u8).encode(&mut b); // invulnerable | flying | allow_flying
        0.0f32.encode(&mut b); // fly_speed = 0
    }
    0.1f32.encode(&mut b); // walk_speed
    b
}

/// Maximum accepted size of a cached `ClientInformation` body (valid packets are ~20 bytes).
const MAX_CACHED_CLIENT_INFO_BYTES: usize = 256;

/// Save the client's raw `ClientInformation` payload (tagged with `ver`) so it can be
/// replayed verbatim or translated across Auth Limbo, Restart-Limbo, and backend switches.
#[inline]
pub(crate) fn cache_client_info(
    cached: &mut Option<(ProtocolVersion, Vec<u8>)>,
    ver: ProtocolVersion,
    body: &[u8],
) {
    if body.len() <= MAX_CACHED_CLIENT_INFO_BYTES {
        *cached = Some((ver, body.to_vec()));
    }
}

async fn enter_limbo_play(
    client: &mut McConn,
    client_ver: ProtocolVersion,
    brand: &str,
    apply_blindness: bool,
    cached_brand: &mut Option<Vec<u8>>,
    cached_client_info: &mut Option<(ProtocolVersion, Vec<u8>)>,
    world: LimboWorldKind,
    initial_teleport_id: i32,
) -> Result<ViaSession> {
    let maps = ViaMappings::global();
    let cp_c2s = maps.config_c2s(client_ver, ConfigServerbound::CustomPayload);
    let ci_c2s = maps.config_c2s(client_ver, ConfigServerbound::ClientInformation);
    let mut via = ViaSession::new(client_ver, ProtocolVersion::V26_4);
    via.config =
        beichen_via::config_phase::build_config_state_between(ProtocolVersion::V26_4, client_ver);

    if client_ver.has_configuration_phase() {
        // 1. Send `minecraft:brand` custom payload + `UpdateEnabledFeatures(["minecraft:vanilla"])`
        let mut init_batch: Vec<(i32, Vec<u8>)> = Vec::with_capacity(3);
        if let Some(cp_id) = maps.config_s2c(client_ver, ConfigClientbound::CustomPayload) {
            let mut body = Vec::new();
            write_str(&mut body, "minecraft:brand");
            write_str(&mut body, brand);
            init_batch.push((cp_id, body));
        }
        if let Some(feat_id) = maps.config_s2c(client_ver, ConfigClientbound::UpdateEnabledFeatures) {
            let mut body = Vec::with_capacity(32);
            write_varint(&mut body, 1);
            write_str(&mut body, "minecraft:vanilla");
            init_batch.push((feat_id, body));
        }

        // 2. Offer client's exact vanilla known pack so vanilla 1.20.5+ clients skip heavy NBT,
        //    and mineflayer/empty-pack/1.20.2-1.20.4 clients receive our embedded exact vanilla NBT!
        let mut client_accepted_pack = false;
        let skp_offered =
            if let Some(skp_s2c) = maps.config_s2c(client_ver, ConfigClientbound::SelectKnownPacks) {
                let mut body = Vec::new();
                write_varint(&mut body, 1);
                write_str(&mut body, "minecraft");
                write_str(&mut body, "core");
                write_str(&mut body, client_ver.pack_version());
                init_batch.push((skp_s2c, body));
                true
            } else {
                false
            };
        if !init_batch.is_empty() {
            client.write_packets_batch(&init_batch).await?;
        }

        if skp_offered {
            let skp_c2s = maps.config_c2s(client_ver, ConfigServerbound::SelectKnownPacks);
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    bail!("timeout waiting for Limbo SelectKnownPacks ({client_ver})");
                }
                let pkt = match tokio::time::timeout(rem, client.read_packet()).await {
                    Ok(Ok(Some(p))) => p,
                    Ok(Ok(None)) => {
                        bail!("client disconnected during Limbo SelectKnownPacks ({client_ver})")
                    }
                    Ok(Err(e)) => {
                        bail!("read error during Limbo SelectKnownPacks ({client_ver}): {e}")
                    }
                    Err(_) => bail!("timeout waiting for Limbo SelectKnownPacks ({client_ver})"),
                };
                if Some(pkt.id) == cp_c2s && is_minecraft_brand_payload(&pkt.body) {
                    *cached_brand = Some(pkt.body.to_vec());
                } else if Some(pkt.id) == ci_c2s {
                    cache_client_info(cached_client_info, client_ver, &pkt.body);
                } else if Some(pkt.id) == skp_c2s {
                    client_accepted_pack =
                        parse_select_known_packs(&pkt.body, client_ver.pack_version())?;
                    break;
                }
            }
        }

        // 3. Send exact vanilla registries + UpdateTags + FinishConfiguration for `client_ver`!
        let mut batch = build_all_vanilla_registries(client_ver, client_accepted_pack);
        let n_registries = batch.len();
        if let Some(tags_pkt) = cached_limbo_update_tags(client_ver) {
            batch.push(tags_pkt);
        }
        if let Some(fin_id) = maps.config_s2c(client_ver, ConfigClientbound::FinishConfiguration) {
            batch.push((fin_id, Vec::new()));
        }
        client.write_packets_batch(&batch).await?;

        // 4. Wait for client's `FinishConfiguration` ack
        let fin_c2s = maps.config_c2s(client_ver, ConfigServerbound::FinishConfiguration);
        let fin_wait_start = Instant::now();
        let deadline = fin_wait_start + Duration::from_secs(15);
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                bail!("timeout waiting for Limbo FinishConfiguration ack ({client_ver})");
            }
            let pkt = match tokio::time::timeout(rem, client.read_packet()).await {
                Ok(Ok(Some(p))) => p,
                Ok(Ok(None)) => {
                    tracing::debug!(
                        version = %client_ver,
                        client_accepted_pack,
                        n_registries,
                        elapsed_ms = fin_wait_start.elapsed().as_millis() as u64,
                        "client closed connection waiting for Limbo FinishConfiguration"
                    );
                    bail!(
                        "client disconnected waiting for Limbo FinishConfiguration ({client_ver}, known_pack={client_accepted_pack})"
                    )
                }
                Ok(Err(e)) => {
                    bail!("read error waiting for Limbo FinishConfiguration ({client_ver}): {e}")
                }
                Err(_) => bail!("timeout waiting for Limbo FinishConfiguration ack ({client_ver})"),
            };
            if Some(pkt.id) == cp_c2s && is_minecraft_brand_payload(&pkt.body) {
                *cached_brand = Some(pkt.body.to_vec());
            } else if Some(pkt.id) == ci_c2s {
                cache_client_info(cached_client_info, client_ver, &pkt.body);
            } else if Some(pkt.id) == fin_c2s {
                break;
            }
        }
    } else {
        // 1.20.1 (proto 763): no Configuration phase! Attach cached UpdateTags so Play `Login`
        // translation immediately emits Play `UpdateTags` right after `Login` (with embedded codec).
        if let Some((_, tags_body)) = cached_limbo_update_tags(client_ver) {
            via.config.deferred_play_update_tags = Some(tags_body);
        }
    }

    // 5. Enter Play following vanilla `PlayerList.placeNewPlayer` exact order so 1.21.9–26.3's
    //    `LevelLoadingScreen` / `LevelLoadStatusManager` dismisses `"Loading terrain..."` on frame 1:
    //    Login -> ChangeDifficulty -> PlayerAbilities -> SetHeldSlot -> SetDefaultSpawnPosition ->
    //    PlayerPosition -> GameEvent(13) -> SetChunkCacheCenter(0,0) -> 3x3 chunks -> SetHealth.
    let use_platform = world == LimboWorldKind::RestartPlatform;
    let (dim_name, dim_id, sea_level, spawn_block, spawn_pos) = if use_platform {
        (
            "minecraft:the_end",
            end_dimension_type_id(),
            0i32,
            BlockPos::new(8, 64, 8),
            (8.5f64, 64.0f64, 8.5f64),
        )
    } else {
        (
            "minecraft:overworld",
            overworld_dimension_type_id(),
            63i32,
            BlockPos::new(0, 64, 0),
            (0.5f64, 64.0f64, 0.5f64),
        )
    };
    via.play.current_dimension = dim_name.to_owned();
    via.play.current_sections = via.config.section_count_for_dim(dim_id);
    let mut pre_chunk_264: Vec<(i32, Vec<u8>)> = Vec::with_capacity(8);
    let mut post_chunk_264: Vec<(i32, Vec<u8>)> = Vec::with_capacity(2);

    // 5a. Login (26.4 format, translated by `via` to any `client_ver`!)
    {
        let id = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::Login).unwrap();
        pre_chunk_264.push((id, build_limbo_login_body_264(dim_name, dim_id, sea_level)));
    }

    // 5b. ChangeDifficulty (Peaceful, locked)
    if let Some(id) = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::ChangeDifficulty) {
        let mut b = Vec::with_capacity(4);
        ChangeDifficulty {
            difficulty: Difficulty(0),
            locked: true,
        }
        .encode(&mut b);
        pre_chunk_264.push((id, b));
    }

    // 5c. PlayerAbilities: grounded & invulnerable on platform, or hovering in void Limbo
    {
        let id = maps
            .play_s2c(ProtocolVersion::V26_4, PlayClientbound::PlayerAbilities)
            .unwrap();
        pre_chunk_264.push((id, build_limbo_player_abilities_264(use_platform)));
    }

    // 5d. SetHeldSlot(0)
    if let Some(id) = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::SetHeldSlot) {
        let mut b = Vec::with_capacity(2);
        SetHeldSlot { slot: 0 }.encode(&mut b);
        pre_chunk_264.push((id, b));
    }

    // 5e. SetDefaultSpawnPosition (required ahead of PlayerPosition/chunks on modern clients)
    if let Some(id) = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::SetDefaultSpawnPosition)
    {
        let mut b = Vec::with_capacity(40);
        SetDefaultSpawnPosition {
            respawn: RespawnData {
                global_pos: GlobalPos {
                    dimension: Identifier::vanilla(dim_name.strip_prefix("minecraft:").unwrap_or(dim_name)),
                    pos: spawn_block,
                },
                yaw: 0.0,
                pitch: 0.0,
            },
        }
        .encode(&mut b);
        pre_chunk_264.push((id, b));
    }

    // 5f. PlayerPosition BEFORE GameEvent(13) and chunks so LevelLoadStatusManager tracks chunk (0,0) at y=64
    {
        let (sx, sy, sz) = spawn_pos;
        let id = maps
            .play_s2c(ProtocolVersion::V26_4, PlayClientbound::PlayerPosition)
            .unwrap();
        let mut b = Vec::with_capacity(64);
        write_varint(&mut b, initial_teleport_id);
        sx.encode(&mut b);
        sy.encode(&mut b);
        sz.encode(&mut b);
        0.0f64.encode(&mut b);
        0.0f64.encode(&mut b);
        0.0f64.encode(&mut b);
        0.0f32.encode(&mut b);
        0.0f32.encode(&mut b);
        0i32.encode(&mut b); // relative flags
        pre_chunk_264.push((id, b));
    }

    // 5g. GameEvent(13 = START_WAITING_FOR_LEVEL_CHUNKS)
    {
        let id = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::GameEvent).unwrap();
        let mut b = Vec::with_capacity(5);
        13u8.encode(&mut b);
        0.0f32.encode(&mut b);
        pre_chunk_264.push((id, b));
    }

    // 5h. SetChunkCacheCenter(0, 0)
    {
        let id = maps
            .play_s2c(ProtocolVersion::V26_4, PlayClientbound::SetChunkCacheCenter)
            .unwrap();
        let mut b = Vec::new();
        write_varint(&mut b, 0);
        write_varint(&mut b, 0);
        pre_chunk_264.push((id, b));
    }

    // 5i. SetHealth (20 HP, 20 food, 5.0 sat) — sent after the cached 3x3 chunk batch
    {
        if let Some(id) = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::SetHealth) {
            let mut b = Vec::with_capacity(12);
            20.0f32.encode(&mut b);
            write_varint(&mut b, 20);
            5.0f32.encode(&mut b);
            post_chunk_264.push((id, b));
        }
    }

    // 5j. Optional AuthMe `applyBlindEffect` (`minecraft:blindness` = 14 in 26.4, mapped by `beichen-via`!)
    if apply_blindness
        && let Some(id) = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::UpdateMobEffect)
    {
        let mut b = Vec::with_capacity(16);
        write_varint(&mut b, 1); // entity_id = 1 (matches Login player_id)
        write_varint(&mut b, 14); // minecraft:blindness
        write_varint(&mut b, 0); // amplifier = 0
        write_varint(&mut b, -1); // infinite duration while in Auth Limbo
        0u8.encode(&mut b); // flags = 0 (no particles, no HUD icon)
        post_chunk_264.push((id, b));
    }

    // Translate Play setup packets through `via`, splice cached 3x3 chunk batch, and flush in one batch!
    let mut out_batch = Vec::with_capacity(pre_chunk_264.len() + post_chunk_264.len() + 11);
    for (id, body) in pre_chunk_264 {
        let translated = via.translate_clientbound(Phase::Play, id, &body)?;
        out_batch.extend(translated);
    }
    if use_platform {
        out_batch.extend(cached_restart_platform_chunks(client_ver));
    } else {
        out_batch.extend(cached_auth_void_chunks(client_ver));
    }
    for (id, body) in post_chunk_264 {
        let translated = via.translate_clientbound(Phase::Play, id, &body)?;
        out_batch.extend(translated);
    }
    client.write_packets_batch(&out_batch).await?;

    Ok(via)
}

pub(crate) fn encode_system_chat_packet(
    state: &ProxyState,
    client_ver: ProtocolVersion,
    text: &str,
) -> Option<(i32, Vec<u8>)> {
    let maps = ViaMappings::global();
    let id = maps.play_s2c(client_ver, PlayClientbound::SystemChat)?;
    let branded = state.brand_text(text);
    let mut body = Vec::with_capacity(branded.len() + 16);
    write_plain_text_ver(&mut body, &branded, client_ver);
    false.encode(&mut body); // overlay = false
    Some((id, body))
}

pub(crate) fn encode_formatted_system_chat_packet(
    state: &ProxyState,
    client_ver: ProtocolVersion,
    formatted_text: &str,
) -> Option<(i32, Vec<u8>)> {
    let maps = ViaMappings::global();
    let id = maps.play_s2c(client_ver, PlayClientbound::SystemChat)?;
    let branded = state.brand_text(formatted_text);
    let tag = crate::status::formatted_text_to_nbt(&branded);
    let mut body = Vec::with_capacity(branded.len() + 32);
    write_normalized_text_ver(&mut body, &tag, client_ver);
    false.encode(&mut body); // overlay = false
    Some((id, body))
}

pub(crate) fn encode_raw_json_system_chat_packet(
    client_ver: ProtocolVersion,
    raw_json: &str,
) -> Option<(i32, Vec<u8>)> {
    let maps = ViaMappings::global();
    let id = maps.play_s2c(client_ver, PlayClientbound::SystemChat)?;
    let tag = match serde_json::from_str::<serde_json::Value>(raw_json) {
        Ok(val) => mc_nbt::json_to_nbt(&val),
        Err(_) => Tag::String(raw_json.to_owned()),
    };
    let mut body = Vec::with_capacity(raw_json.len() + 32);
    write_normalized_text_ver(&mut body, &tag, client_ver);
    false.encode(&mut body); // overlay = false
    Some((id, body))
}

/// Queue a plain-text SystemChat message non-blockingly into `client.write_buf`
/// (rewriting brand prefix automatically). Wire bytes match [`send_system_chat`].
pub fn enqueue_system_chat(
    state: &ProxyState,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    text: &str,
) {
    if let Some((id, body)) = encode_system_chat_packet(state, client_ver, text) {
        client.enqueue_packet(id, &body);
    }
}

/// Queue a formatted (legacy `&`/`§` and/or MiniMessage) SystemChat message
/// non-blockingly into `client.write_buf` (branding before formatting).
/// Wire bytes match [`send_formatted_system_chat`].
pub fn enqueue_formatted_system_chat(
    state: &ProxyState,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    formatted_text: &str,
) {
    if let Some((id, body)) = encode_formatted_system_chat_packet(state, client_ver, formatted_text) {
        client.enqueue_packet(id, &body);
    }
}

/// Queue a raw Minecraft JSON text component as a `SystemChat` packet
/// non-blockingly into `client.write_buf`. Wire bytes match [`send_raw_json_system_chat`].
pub fn enqueue_raw_json_system_chat(
    client: &mut McConn,
    client_ver: ProtocolVersion,
    raw_json: &str,
) {
    if let Some((id, body)) = encode_raw_json_system_chat_packet(client_ver, raw_json) {
        client.enqueue_packet(id, &body);
    }
}

/// Send a plain-text SystemChat message in `client_ver` (rewriting brand prefix automatically).
pub async fn send_system_chat(
    state: &ProxyState,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    text: &str,
) -> Result<()> {
    if let Some((id, body)) = encode_system_chat_packet(state, client_ver, text) {
        client.write_packet(id, &body).await?;
    }
    Ok(())
}

/// Send a formatted (legacy `&`/`§` and/or MiniMessage) SystemChat message in `client_ver`
/// (branding before formatting; JSON for `1.20.1..=1.20.2`, Network NBT for `1.20.3..=26.3`).
pub async fn send_formatted_system_chat(
    state: &ProxyState,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    formatted_text: &str,
) -> Result<()> {
    if let Some((id, body)) = encode_formatted_system_chat_packet(state, client_ver, formatted_text) {
        client.write_packet(id, &body).await?;
    }
    Ok(())
}

/// Send a raw Minecraft JSON text component (e.g. from BungeeCord `MessageRaw`) as a
/// `SystemChat` packet in `client_ver`, preserving full colors, styles, and click/hover events!
pub async fn send_raw_json_system_chat(
    client: &mut McConn,
    client_ver: ProtocolVersion,
    raw_json: &str,
) -> Result<()> {
    if let Some((id, body)) = encode_raw_json_system_chat_packet(client_ver, raw_json) {
        client.write_packet(id, &body).await?;
    }
    Ok(())
}

/// Send Title + Subtitle in `client_ver` (rewriting brand prefix automatically).
pub async fn send_title(
    state: &ProxyState,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    title: &str,
    subtitle: &str,
) -> Result<()> {
    let maps = ViaMappings::global();
    let mut batch = Vec::new();
    if let Some(id) = maps.play_s2c(client_ver, PlayClientbound::SetTitlesAnimation) {
        let mut b = Vec::with_capacity(12);
        10i32.encode(&mut b);
        200i32.encode(&mut b);
        20i32.encode(&mut b);
        batch.push((id, b));
    }
    if let Some(id) = maps.play_s2c(client_ver, PlayClientbound::SetTitleText) {
        let mut b = Vec::new();
        write_plain_text_ver(&mut b, &state.brand_text(title), client_ver);
        batch.push((id, b));
    }
    if let Some(id) = maps.play_s2c(client_ver, PlayClientbound::SetSubtitleText) {
        let mut b = Vec::new();
        write_plain_text_ver(&mut b, &state.brand_text(subtitle), client_ver);
        batch.push((id, b));
    }
    client.write_packets_batch(&batch).await
}

/// Send formatted (`&`/`§` or MiniMessage) Title + Subtitle with explicit timings across 1.20.1..=26.3.
#[allow(clippy::too_many_arguments)]
async fn send_formatted_title(
    state: &ProxyState,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    title: &str,
    subtitle: &str,
    fade_in: i32,
    stay: i32,
    fade_out: i32,
) -> Result<()> {
    let maps = ViaMappings::global();
    let mut batch = Vec::with_capacity(3);
    if let Some(id) = maps.play_s2c(client_ver, PlayClientbound::SetTitlesAnimation) {
        let mut b = Vec::with_capacity(12);
        fade_in.encode(&mut b);
        stay.encode(&mut b);
        fade_out.encode(&mut b);
        batch.push((id, b));
    }
    if let Some(id) = maps.play_s2c(client_ver, PlayClientbound::SetTitleText) {
        let tag = crate::status::formatted_text_to_nbt(&state.brand_text(title));
        let mut b = Vec::with_capacity(64);
        write_normalized_text_ver(&mut b, &tag, client_ver);
        batch.push((id, b));
    }
    if let Some(id) = maps.play_s2c(client_ver, PlayClientbound::SetSubtitleText) {
        let tag = crate::status::formatted_text_to_nbt(&state.brand_text(subtitle));
        let mut b = Vec::with_capacity(64);
        write_normalized_text_ver(&mut b, &tag, client_ver);
        batch.push((id, b));
    }
    client.write_packets_batch(&batch).await
}

/// Update only the subtitle without restarting title fade-in (zero flicker during live countdowns).
async fn send_formatted_subtitle_only(
    state: &ProxyState,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    subtitle: &str,
) -> Result<()> {
    let maps = ViaMappings::global();
    if let Some(id) = maps.play_s2c(client_ver, PlayClientbound::SetSubtitleText) {
        let tag = crate::status::formatted_text_to_nbt(&state.brand_text(subtitle));
        let mut b = Vec::with_capacity(64);
        write_normalized_text_ver(&mut b, &tag, client_ver);
        client.write_packet(id, &b).await?;
    }
    Ok(())
}

/// Clear active Title/Subtitle cleanly before leaving Restart-Limbo.
async fn send_clear_titles(
    client: &mut McConn,
    client_ver: ProtocolVersion,
    reset: bool,
) -> Result<()> {
    let maps = ViaMappings::global();
    if let Some(id) = maps.play_s2c(client_ver, PlayClientbound::ClearTitles) {
        let mut b = Vec::with_capacity(1);
        reset.encode(&mut b);
        let _ = client.write_packet(id, &b).await;
    }
    Ok(())
}

/// Teleport a Restart-Limbo player safely back onto the floating sanctuary platform if they walk off.
async fn send_limbo_teleport(
    via: &mut ViaSession,
    client: &mut McConn,
    teleport_id: i32,
    x: f64,
    y: f64,
    z: f64,
) -> Result<()> {
    let maps = ViaMappings::global();
    if let Some(id_264) = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::PlayerPosition) {
        let mut b = Vec::with_capacity(64);
        write_varint(&mut b, teleport_id);
        x.encode(&mut b);
        y.encode(&mut b);
        z.encode(&mut b);
        0.0f64.encode(&mut b);
        0.0f64.encode(&mut b);
        0.0f64.encode(&mut b);
        0.0f32.encode(&mut b);
        0.0f32.encode(&mut b);
        0i32.encode(&mut b);
        let translated = via.translate_clientbound(Phase::Play, id_264, &b)?;
        client.write_packets_batch(&translated).await?;
    }
    Ok(())
}

/// Send `ClientboundStartConfiguration` to transition a Play client back to Configuration,
/// and await `ServerboundConfigurationAcknowledged`.
///
/// For `1.20.1 (proto 763)` (which has no Configuration phase), this is a clean no-op: the client
/// remains in Play and resets directly upon receiving the next backend's `Login` packet!
pub async fn transition_play_to_config(
    client: &mut McConn,
    client_ver: ProtocolVersion,
) -> Result<()> {
    if !client_ver.has_configuration_phase() {
        return Ok(());
    }
    let maps = ViaMappings::global();
    let start_id = maps
        .play_s2c(client_ver, PlayClientbound::StartConfiguration)
        .ok_or_else(|| anyhow::anyhow!("missing StartConfiguration id"))?;
    let ack_id = maps
        .play_c2s(client_ver, PlayServerbound::ConfigurationAcknowledged)
        .ok_or_else(|| anyhow::anyhow!("missing ConfigurationAcknowledged id"))?;

    client.write_packet(start_id, &[]).await?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            bail!("timeout waiting for ConfigurationAcknowledged ({client_ver})");
        }
        let pkt = match tokio::time::timeout(rem, client.read_packet()).await {
            Ok(Ok(Some(p))) => p,
            Ok(Ok(None)) => bail!("client disconnected while transitioning Play -> Configuration ({client_ver})"),
            Ok(Err(e)) => bail!("read error while transitioning Play -> Configuration ({client_ver}): {e}"),
            Err(_) => bail!("timeout waiting for ConfigurationAcknowledged ({client_ver})"),
        };
        if pkt.id == ack_id {
            return Ok(());
        }
    }
}

fn map_bossbar_color(c: LimboBossBarColor) -> BossBarColor {
    match c {
        LimboBossBarColor::Pink => BossBarColor::Pink,
        LimboBossBarColor::Blue => BossBarColor::Blue,
        LimboBossBarColor::Red => BossBarColor::Red,
        LimboBossBarColor::Green => BossBarColor::Green,
        LimboBossBarColor::Yellow => BossBarColor::Yellow,
        LimboBossBarColor::Purple => BossBarColor::Purple,
        LimboBossBarColor::White => BossBarColor::White,
    }
}

fn map_bossbar_overlay(o: LimboBossBarOverlay) -> BossBarOverlay {
    match o {
        LimboBossBarOverlay::Progress => BossBarOverlay::Progress,
        LimboBossBarOverlay::Notched6 => BossBarOverlay::Notched6,
        LimboBossBarOverlay::Notched10 => BossBarOverlay::Notched10,
        LimboBossBarOverlay::Notched12 => BossBarOverlay::Notched12,
        LimboBossBarOverlay::Notched20 => BossBarOverlay::Notched20,
    }
}

fn bossbar_text(formatted: &str, client_ver: ProtocolVersion) -> Text {
    let mut tag = crate::status::formatted_text_to_nbt(formatted);
    beichen_via::text::normalize_text_tag_for(&mut tag, client_ver);
    Text::from_nbt(&tag).unwrap_or_else(|_| Text::literal(formatted))
}

async fn send_bossbar_add(
    client: &mut McConn,
    client_ver: ProtocolVersion,
    bar_id: Uuid,
    title: &str,
    progress: f32,
    color: LimboBossBarColor,
    overlay: LimboBossBarOverlay,
) -> Result<()> {
    let maps = ViaMappings::global();
    if let Some(id_264) = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::BossEvent) {
        let pkt = BossEvent::add(
            bar_id,
            bossbar_text(title, ProtocolVersion::V26_4),
            progress.clamp(0.0, 1.0),
            map_bossbar_color(color),
            map_bossbar_overlay(overlay),
            BossBarProperties::default(),
        );
        let mut body = Vec::with_capacity(96);
        pkt.encode(&mut body);
        let mut via = ViaSession::new(client_ver, ProtocolVersion::V26_4);
        let translated = via.translate_clientbound(Phase::Play, id_264, &body)?;
        client.write_packets_batch(&translated).await?;
    }
    Ok(())
}

async fn send_bossbar_update(
    client: &mut McConn,
    client_ver: ProtocolVersion,
    bar_id: Uuid,
    title: &str,
    progress: f32,
) -> Result<()> {
    let maps = ViaMappings::global();
    if let Some(id_264) = maps.play_s2c(ProtocolVersion::V26_4, PlayClientbound::BossEvent) {
        let mut p_body = Vec::with_capacity(24);
        BossEvent::update_progress(bar_id, progress.clamp(0.0, 1.0)).encode(&mut p_body);
        let mut n_body = Vec::with_capacity(96);
        BossEvent::update_name(bar_id, bossbar_text(title, ProtocolVersion::V26_4)).encode(&mut n_body);
        let mut via = ViaSession::new(client_ver, ProtocolVersion::V26_4);
        let mut batch = via.translate_clientbound(Phase::Play, id_264, &p_body)?;
        batch.extend(via.translate_clientbound(Phase::Play, id_264, &n_body)?);
        client.write_packets_batch(&batch).await?;
    }
    Ok(())
}

async fn send_bossbar_remove(
    client: &mut McConn,
    client_ver: ProtocolVersion,
    bar_id: Uuid,
) -> Result<()> {
    let maps = ViaMappings::global();
    if let Some(id) = maps.play_s2c(client_ver, PlayClientbound::BossEvent) {
        let mut body = Vec::with_capacity(20);
        BossEvent::remove(bar_id).encode(&mut body);
        let _ = client.write_packet(id, &body).await;
    }
    Ok(())
}

async fn handle_limbo_auth_failure(
    state: &Arc<ProxyState>,
    auth_cfg: &AuthConfig,
    username: &str,
    ip: IpAddr,
) -> Option<String> {
    let ip = ip.to_canonical();
    let ban_dur = state.auth.record_auth_failure(ip)?;
    state
        .metrics
        .auth_bruteforce_bans
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let secs = ban_dur.as_secs().max(1);
    tracing::warn!(
        player = %username,
        ip = %ip,
        secs,
        "brute-force threshold hit: IP temporarily blocked"
    );
    if auth_cfg.bruteforce_persist_to_bans && state.bans.enabled() && state.bans.is_ready() {
        // Synthetic non-player name so victim usernames are NEVER locked out across IPs!
        let _ = state
            .bans
            .punish(
                "[bruteforce]",
                &ip.to_string(),
                "BeichenAuth",
                PunishmentType::TempIpBan,
                Some(ban_dur.as_millis() as i64),
                &format!(
                    "Demasiados intentos fallidos de inicio de sesión (Brute-force: {username})"
                ),
                None,
                true,
            )
            .await;
    }
    Some(format!(
        "&c&l北辰 &8» &cDemasiados intentos fallidos\n&7IP bloqueada temporalmente (&e{secs}s&7). / Too many failed attempts; blocked for &e{secs}s&7."
    ))
}

fn format_limbo_bossbar_title(
    is_registered: bool,
    needs_totp_code: bool,
    needs_totp_enroll: bool,
    remaining_secs: u64,
) -> String {
    if needs_totp_enroll {
        format!("&6&l⏱ &fConfigura 2FA obligatorio (&e{remaining_secs}s&f)")
    } else if needs_totp_code {
        format!("&6&l⏱ &fVerifica tu 2FA con /2fa (&e{remaining_secs}s&f)")
    } else if is_registered {
        format!("&c&l⏱ &fInicia sesión con /login (&e{remaining_secs}s&f)")
    } else {
        format!("&c&l⏱ &fRegístrate con /register (&e{remaining_secs}s&f)")
    }
}

/// Park an unauthenticated player in Auth Limbo until they `/register` or `/login`
/// (and `/2fa <code>` or mandatory `/2fa setup` + `/2fa confirm` if required), or an admin runs
/// `/beichenauth forcelogin`. On success, leaves the client cleanly in **Configuration** phase!
#[allow(clippy::too_many_arguments)]
pub async fn run_auth_limbo(
    state: &Arc<ProxyState>,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    username: &str,
    ip: IpAddr,
    require_totp_enrollment: bool,
    mode: AuthLimboMode,
    mut ctrl_rx: Option<&mut mpsc::UnboundedReceiver<PlayerControl>>,
    cached_brand: &mut Option<Vec<u8>>,
    cached_client_info: &mut Option<(ProtocolVersion, Vec<u8>)>,
) -> Result<AuthLimboResult> {
    use std::sync::atomic::Ordering::Relaxed;

    let Some((fl_session_id, mut forcelogin_rx)) = state.try_register_limbo_forcelogin(username)
    else {
        return Ok(AuthLimboResult::Disconnected(
            "&c&l北辰 &8» &cSesión activa\n&7Ya hay una sesión de autenticación activa para esta cuenta. / Another login session is already active."
                .to_owned(),
        ));
    };
    struct ForceLoginGuard<'a> {
        state: &'a Arc<ProxyState>,
        user: &'a str,
        session_id: u64,
    }
    impl Drop for ForceLoginGuard<'_> {
        fn drop(&mut self) {
            self.state
                .unregister_limbo_forcelogin(self.user, self.session_id);
        }
    }
    let _fl_guard = ForceLoginGuard {
        state,
        user: username,
        session_id: fl_session_id,
    };

    state.metrics.limbo_auth_entries.fetch_add(1, Relaxed);

    let auth_cfg = state.auth.config();
    let brand = state.config.read().limbo.brand.clone();
    let _via = enter_limbo_play(
        client,
        client_ver,
        &brand,
        auth_cfg.limbo_blindness,
        cached_brand,
        cached_client_info,
        LimboWorldKind::AuthVoid,
        1,
    )
    .await?;

    let (mut pending_totp_acc, mut pending_totp_enroll) = match mode {
        AuthLimboMode::FullAuth => (None, None),
        AuthLimboMode::TotpVerifyOnly(acc) => (Some(acc), None),
        AuthLimboMode::TotpEnrollOnly(acc) => (None, Some(acc)),
    };

    let is_registered = pending_totp_acc.is_some()
        || pending_totp_enroll.is_some()
        || state.auth.store().get_by_name(username).await?.is_some();

    tracing::info!(
        player = %username,
        version = %client_ver,
        registered = is_registered,
        bossbar = auth_cfg.limbo_bossbar_enabled,
        "entered Auth Limbo"
    );

    let reg_prompt = if auth_cfg.register_require_confirm {
        "&6[北辰] &7Regístrate con &e/register <contraseña> <contraseña> &8(&7EN: &e/register <password> <password>&8)"
    } else {
        "&6[北辰] &7Regístrate con &e/register <contraseña> &8(&7EN: &e/register <password>&8)"
    };
    let login_prompt =
        "&6[北辰] &7Bienvenido de nuevo. Inicia sesión con &e/login <contraseña> &8(&7EN: &e/login <password>&8)";
    let enroll_prompt =
        "&e[北辰] &7Tu rango requiere &62FA obligatorio&7. Ejecuta &e/2fa setup &7y luego &e/2fa confirm <código 6 dígitos>&7.";

    if pending_totp_enroll.is_some() {
        send_formatted_title(
            state,
            client,
            client_ver,
            "&6&l北辰 &8» &e2FA Obligatorio",
            "&7Usa &e/2fa setup",
            10,
            200,
            20,
        )
        .await?;
        send_formatted_system_chat(state, client, client_ver, enroll_prompt).await?;
    } else if pending_totp_acc.is_some() {
        state.metrics.auth_totp_challenges.fetch_add(1, Relaxed);
        send_formatted_title(
            state,
            client,
            client_ver,
            "&6&l北辰 &8» &e2FA",
            "&7Usa &e/2fa <código>",
            10,
            200,
            20,
        )
        .await?;
        send_formatted_system_chat(
            state,
            client,
            client_ver,
            "&6[北辰] &7Introduce tu código 2FA con &e/2fa <código 6 dígitos> &8(&7EN: &e/2fa <code>&8)",
        )
        .await?;
    } else if is_registered {
        send_formatted_title(
            state,
            client,
            client_ver,
            "&e&l北辰 &8» &fAuth",
            "&7Usa &e/login <contraseña>",
            10,
            200,
            20,
        )
        .await?;
        send_formatted_system_chat(state, client, client_ver, login_prompt).await?;
    } else {
        send_formatted_title(
            state,
            client,
            client_ver,
            "&e&l北辰 &8» &fAuth",
            if auth_cfg.register_require_confirm {
                "&7Usa &e/register <pass> <pass>"
            } else {
                "&7Usa &e/register <pass>"
            },
            10,
            200,
            20,
        )
        .await?;
        send_formatted_system_chat(state, client, client_ver, reg_prompt).await?;
    }

    let timeout_secs = auth_cfg.auth_timeout_secs.max(15);
    let bossbar_id = auth_cfg.limbo_bossbar_enabled.then(Uuid::new_v4);
    if let Some(bar_id) = bossbar_id {
        let title = format_limbo_bossbar_title(
            is_registered,
            pending_totp_acc.is_some(),
            pending_totp_enroll.is_some(),
            timeout_secs,
        );
        send_bossbar_add(
            client,
            client_ver,
            bar_id,
            &title,
            1.0,
            auth_cfg.limbo_bossbar_color,
            auth_cfg.limbo_bossbar_overlay,
        )
        .await?;
    }

    let maps = ViaMappings::global();
    let cmd_id = maps.play_c2s(client_ver, PlayServerbound::ChatCommand);
    let signed_cmd_id = maps.play_c2s(client_ver, PlayServerbound::ChatCommandSigned);
    let ci_play_id = maps.play_c2s(client_ver, PlayServerbound::ClientInformation);
    let keepalive_s2c = maps.play_s2c(client_ver, PlayClientbound::KeepAlive);

    let entered_at = Instant::now();
    let max_attempts = auth_cfg.max_login_attempts.max(1);
    let reminder_secs = auth_cfg.reminder_interval_secs.max(3);
    let deadline = entered_at + Duration::from_secs(timeout_secs);
    let quick_delay = Duration::from_millis(auth_cfg.quick_commands_delay_ms);

    let mut attempts = 0u32;

    let mut ka_interval = tokio::time::interval(Duration::from_secs(10));
    let mut remind_interval = tokio::time::interval(Duration::from_secs(reminder_secs));
    let mut bossbar_interval = tokio::time::interval(Duration::from_secs(1));
    ka_interval.tick().await;
    remind_interval.tick().await;
    bossbar_interval.tick().await;

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            if let Some(bar_id) = bossbar_id {
                send_bossbar_remove(client, client_ver, bar_id).await?;
            }
            return Ok(AuthLimboResult::Disconnected(
                "&c&l北辰 &8» &cTiempo agotado\n&7Tiempo de espera para inicio de sesión excedido. / Authentication timed out."
                    .to_owned(),
            ));
        }

        tokio::select! {
            res = &mut forcelogin_rx => {
                match res {
                    Ok(token) if token == fl_session_id => {
                        if let Some(bar_id) = bossbar_id {
                            send_bossbar_remove(client, client_ver, bar_id).await?;
                        }
                        send_formatted_system_chat(state, client, client_ver, "&a[北辰] &7Autenticado por un administrador. Conectando...").await?;
                        transition_play_to_config(client, client_ver).await?;
                        return Ok(AuthLimboResult::ForceLoggedIn);
                    }
                    _ => {
                        if let Some(bar_id) = bossbar_id {
                            let _ = send_bossbar_remove(client, client_ver, bar_id).await;
                        }
                        return Ok(AuthLimboResult::Disconnected(
                            "&c&l北辰 &8» &cSesión cancelada\n&7Sesión de autenticación cancelada. Vuelve a conectar. / Authentication session cancelled."
                                .to_owned(),
                        ));
                    }
                }
            }
            ctrl_opt = async {
                match ctrl_rx.as_deref_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(PlayerControl::Kick(reason)) = ctrl_opt {
                    if let Some(bar_id) = bossbar_id {
                        let _ = send_bossbar_remove(client, client_ver, bar_id).await;
                    }
                    return Ok(AuthLimboResult::Disconnected(reason));
                }
            }
            _ = ka_interval.tick() => {
                if let Some(kid) = keepalive_s2c {
                    let mut b = Vec::with_capacity(8);
                    1i64.encode(&mut b);
                    let _ = client.write_packet(kid, &b).await;
                }
            }
            _ = bossbar_interval.tick(), if bossbar_id.is_some() => {
                if let Some(bar_id) = bossbar_id {
                    let rem_secs = deadline.saturating_duration_since(Instant::now()).as_secs();
                    let progress = (rem_secs as f32 / timeout_secs as f32).clamp(0.0, 1.0);
                    let title = format_limbo_bossbar_title(
                        is_registered,
                        pending_totp_acc.is_some(),
                        pending_totp_enroll.is_some(),
                        rem_secs,
                    );
                    let _ = send_bossbar_update(client, client_ver, bar_id, &title, progress).await;
                }
            }
            _ = remind_interval.tick() => {
                let msg = if pending_totp_enroll.is_some() {
                    enroll_prompt
                } else if pending_totp_acc.is_some() {
                    "&6[北辰] &7Introduce tu código 2FA con &e/2fa <código 6 dígitos> &8(&7EN: &e/2fa <code>&8)"
                } else if is_registered {
                    login_prompt
                } else {
                    reg_prompt
                };
                let _ = send_formatted_system_chat(state, client, client_ver, msg).await;
            }
            pkt_res = tokio::time::timeout(remaining, client.read_packet()) => {
                let pkt = match pkt_res {
                    Ok(Ok(Some(p))) => p,
                    Ok(Ok(None)) => {
                        tracing::warn!(
                            player = %username,
                            version = %client_ver,
                            elapsed_ms = entered_at.elapsed().as_millis() as u64,
                            "client closed connection in Auth Limbo (EOF)"
                        );
                        return Ok(AuthLimboResult::Disconnected("Disconnected during auth.".to_owned()));
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(
                            player = %username,
                            version = %client_ver,
                            elapsed_ms = entered_at.elapsed().as_millis() as u64,
                            err = %e,
                            "client read error in Auth Limbo"
                        );
                        return Ok(AuthLimboResult::Disconnected("Disconnected during auth.".to_owned()));
                    }
                    Err(_) => {
                        tracing::warn!(
                            player = %username,
                            version = %client_ver,
                            elapsed_ms = entered_at.elapsed().as_millis() as u64,
                            "Auth Limbo timed out waiting for authentication"
                        );
                        return Ok(AuthLimboResult::Disconnected(
                            "&c&l北辰 &8» &cTiempo agotado\n&7Tiempo de espera para inicio de sesión excedido. / Authentication timed out."
                                .to_owned(),
                        ));
                    }
                };

                if Some(pkt.id) == ci_play_id {
                    cache_client_info(cached_client_info, client_ver, &pkt.body);
                    continue;
                }

                if Some(pkt.id) == cmd_id || Some(pkt.id) == signed_cmd_id {
                    if !quick_delay.is_zero() && Instant::now().duration_since(entered_at) < quick_delay {
                        return Ok(AuthLimboResult::Disconnected(
                            "&c&l北辰 &8» &cDemasiado rápido\n&7Comandos demasiado rápidos tras conectar. Vuelve a entrar.".to_owned(),
                        ));
                    }

                    let mut r = pkt.body.as_ref();
                    let Ok(cmd_line) = beichen_via::wire::read_str(&mut r) else { continue };
                    let parts: Vec<&str> = cmd_line.split_whitespace().collect();
                    let Some(&root) = parts.first() else { continue };
                    let root_lc = root.to_ascii_lowercase();

                    // Mandatory staff 2FA enrollment right inside Auth Limbo!
                    if let Some(acc) = pending_totp_enroll.clone() {
                        if matches!(root_lc.as_str(), "2fa" | "totp") {
                            let sub = parts.get(1).copied().unwrap_or("help").to_ascii_lowercase();
                            if matches!(sub.as_str(), "setup" | "add" | "enable" | "confirm" | "verify") {
                                match state.auth.handle_totp_command(&acc.nickname, &parts[1..]).await {
                                    Ok(lines) => {
                                        for line in lines {
                                            send_formatted_system_chat(state, client, client_ver, &line).await?;
                                        }
                                        if let Ok(Some(updated)) = state.auth.store().get_by_name(&acc.nickname).await
                                            && updated.has_totp()
                                        {
                                            if let Some(bar_id) = bossbar_id {
                                                send_bossbar_remove(client, client_ver, bar_id).await?;
                                            }
                                            send_formatted_system_chat(state, client, client_ver, "&a[北辰] &7¡2FA configurado! Conectando...").await?;
                                            transition_play_to_config(client, client_ver).await?;
                                            return Ok(AuthLimboResult::Authenticated(Box::new(updated)));
                                        }
                                    }
                                    Err(e) => {
                                        send_formatted_system_chat(state, client, client_ver, &format!("&c[北辰] &7{e}")).await?;
                                    }
                                }
                            } else {
                                send_formatted_system_chat(state, client, client_ver, enroll_prompt).await?;
                            }
                        } else {
                            send_formatted_system_chat(state, client, client_ver, enroll_prompt).await?;
                        }
                        continue;
                    }

                    // If we are waiting for a 2FA TOTP code after password succeeded:
                    if let Some(acc) = pending_totp_acc.clone() {
                        if matches!(root_lc.as_str(), "2fa" | "totp" | "code") {
                            let Some(&code) = parts.get(1) else {
                                send_formatted_system_chat(state, client, client_ver, "&cUso &8» &7&o/2fa <código 6 dígitos>").await?;
                                continue;
                            };
                            match state.auth.verify_totp_login(acc, code, ip).await? {
                                Some(verified) => {
                                    state.metrics.auth_cracked_logins.fetch_add(1, Relaxed);
                                    if let Some(bar_id) = bossbar_id {
                                        send_bossbar_remove(client, client_ver, bar_id).await?;
                                    }
                                    send_formatted_system_chat(state, client, client_ver, "&a[北辰] &7¡2FA verificado! Conectando...").await?;
                                    transition_play_to_config(client, client_ver).await?;
                                    return Ok(AuthLimboResult::Authenticated(Box::new(verified)));
                                }
                                None => {
                                    if let Some(bf_kick) =
                                        handle_limbo_auth_failure(state, &auth_cfg, username, ip).await
                                    {
                                        return Ok(AuthLimboResult::Disconnected(bf_kick));
                                    }
                                    attempts += 1;
                                    if auth_cfg.kick_on_wrong_password || attempts >= max_attempts {
                                        return Ok(AuthLimboResult::Disconnected(
                                            "&c&l北辰 &8» &cCódigo 2FA incorrecto\n&7Invalid 2FA code.".to_owned(),
                                        ));
                                    }
                                    send_formatted_system_chat(
                                        state,
                                        client,
                                        client_ver,
                                        &format!("&c[北辰] &7Código 2FA incorrecto &8(&e{attempts}&7/&e{max_attempts}&8)."),
                                    ).await?;
                                }
                            }
                        } else {
                            send_formatted_system_chat(state, client, client_ver, "&6[北辰] &7Introduce tu código 2FA con &e/2fa <código>&7.").await?;
                        }
                        continue;
                    }

                    match root_lc.as_str() {
                        "register" | "reg" => {
                            if auth_cfg.register_require_confirm {
                                if parts.len() < 3 {
                                    send_formatted_system_chat(state, client, client_ver, "&cUso &8» &7&o/register <contraseña> <contraseña>").await?;
                                    continue;
                                }
                                if parts[1] != parts[2] {
                                    send_formatted_system_chat(state, client, client_ver, "&c[北辰] &7Las contraseñas no coinciden / Passwords do not match.").await?;
                                    continue;
                                }
                            } else if parts.len() < 2 {
                                send_formatted_system_chat(state, client, client_ver, "&cUso &8» &7&o/register <contraseña>").await?;
                                continue;
                            }
                            match state.auth.register_cracked(username, parts[1], ip, false).await {
                                Ok(rec) => {
                                    state.metrics.auth_cracked_logins.fetch_add(1, Relaxed);
                                    if require_totp_enrollment && !rec.has_totp() {
                                        pending_totp_enroll = Some(rec);
                                        send_formatted_title(state, client, client_ver, "&6&l北辰 &8» &e2FA Obligatorio", "&7Usa &e/2fa setup", 10, 200, 20).await?;
                                        send_formatted_system_chat(state, client, client_ver, enroll_prompt).await?;
                                    } else {
                                        if let Some(bar_id) = bossbar_id {
                                            send_bossbar_remove(client, client_ver, bar_id).await?;
                                        }
                                        send_formatted_system_chat(state, client, client_ver, "&a[北辰] &7¡Registrado! Conectando al servidor...").await?;
                                        tracing::info!(
                                            player = %username,
                                            version = %client_ver,
                                            elapsed_ms = entered_at.elapsed().as_millis() as u64,
                                            action = "register",
                                            "Auth Limbo succeeded; transitioning to backend"
                                        );
                                        transition_play_to_config(client, client_ver).await?;
                                        return Ok(AuthLimboResult::Authenticated(Box::new(rec)));
                                    }
                                }
                                Err(e) => {
                                    send_formatted_system_chat(state, client, client_ver, &format!("&c[北辰] &7{e}")).await?;
                                }
                            }
                        }
                        "login" | "l" | "log" => {
                            if parts.len() < 2 {
                                send_formatted_system_chat(state, client, client_ver, "&cUso &8» &7&o/login <contraseña>").await?;
                                continue;
                            }
                            match state.auth.verify_password_login(username, parts[1], ip).await? {
                                PasswordLoginOutcome::Authenticated(rec) => {
                                    state.metrics.auth_cracked_logins.fetch_add(1, Relaxed);
                                    if require_totp_enrollment && !rec.has_totp() {
                                        pending_totp_enroll = Some(rec);
                                        send_formatted_title(state, client, client_ver, "&6&l北辰 &8» &e2FA Obligatorio", "&7Usa &e/2fa setup", 10, 200, 20).await?;
                                        send_formatted_system_chat(state, client, client_ver, enroll_prompt).await?;
                                    } else {
                                        if let Some(bar_id) = bossbar_id {
                                            send_bossbar_remove(client, client_ver, bar_id).await?;
                                        }
                                        send_formatted_system_chat(state, client, client_ver, "&a[北辰] &7¡Sesión iniciada! Conectando...").await?;
                                        tracing::info!(
                                            player = %username,
                                            version = %client_ver,
                                            elapsed_ms = entered_at.elapsed().as_millis() as u64,
                                            action = "login",
                                            "Auth Limbo succeeded; transitioning to backend"
                                        );
                                        transition_play_to_config(client, client_ver).await?;
                                        return Ok(AuthLimboResult::Authenticated(Box::new(rec)));
                                    }
                                }
                                PasswordLoginOutcome::NeedsTotp(acc) => {
                                    state.metrics.auth_totp_challenges.fetch_add(1, Relaxed);
                                    pending_totp_acc = Some(acc);
                                    send_formatted_title(state, client, client_ver, "&6&l北辰 &8» &e2FA", "&7Usa &e/2fa <código>", 10, 200, 20).await?;
                                    send_formatted_system_chat(
                                        state,
                                        client,
                                        client_ver,
                                        "&a[北辰] &7Contraseña correcta. Introduce tu código de autenticador con &e/2fa <código 6 dígitos>&7.",
                                    ).await?;
                                }
                                PasswordLoginOutcome::InvalidPassword => {
                                    if let Some(bf_kick) =
                                        handle_limbo_auth_failure(state, &auth_cfg, username, ip).await
                                    {
                                        return Ok(AuthLimboResult::Disconnected(bf_kick));
                                    }
                                    attempts += 1;
                                    if auth_cfg.kick_on_wrong_password || attempts >= max_attempts {
                                        return Ok(AuthLimboResult::Disconnected(
                                            "&c&l北辰 &8» &cContraseña incorrecta\n&7Wrong password.".to_owned(),
                                        ));
                                    }
                                    send_formatted_system_chat(
                                        state,
                                        client,
                                        client_ver,
                                        &format!("&c[北辰] &7Contraseña incorrecta &8(&e{attempts}&7/&e{max_attempts}&8)."),
                                    ).await?;
                                }
                            }
                        }
                        _ => {
                            send_formatted_system_chat(
                                state,
                                client,
                                client_ver,
                                if is_registered { login_prompt } else { reg_prompt },
                            ).await?;
                        }
                    }
                }
            }
        }
    }
}

/// Sonar-style in-process Limbo bot-verification challenge (works for ALL 769..=777 clients!).
///
/// Enters void Limbo (which sends `SelectKnownPacks` -> `RegistryData` -> `FinishConfiguration` ->
/// `Login` -> `LevelChunkWithLight` -> `PlayerPosition(teleport_id = 1)`), sends a `KeepAlive`
/// challenge token, and verifies the client replies with BOTH:
/// 1. `AcceptTeleportation(1)` matching our exact teleport ID, AND
/// 2. Matching `KeepAlive` echo OR a real `MovePlayerPos` / `MovePlayerPosRot` tick packet!
///
/// On success, caches the IP as verified and transitions the client cleanly back to **Configuration** phase!
pub async fn run_bot_verify_limbo(
    state: &Arc<ProxyState>,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    ip: IpAddr,
    cached_brand: &mut Option<Vec<u8>>,
    cached_client_info: &mut Option<(ProtocolVersion, Vec<u8>)>,
) -> Result<bool> {
    let brand = state.config.read().limbo.brand.clone();
    let (expected_tp_id, ka_token): (i32, i64) = {
        let mut rng = rand::rng();
        (rng.random_range(1000..=i32::MAX), rng.random())
    };
    let _via = enter_limbo_play(
        client,
        client_ver,
        &brand,
        false,
        cached_brand,
        cached_client_info,
        LimboWorldKind::AuthVoid,
        expected_tp_id,
    )
    .await?;

    send_formatted_title(
        state,
        client,
        client_ver,
        "&e&lVerificando...",
        "&7Anti-Bot",
        10,
        200,
        20,
    )
    .await?;

    let maps = ViaMappings::global();
    if let Some(ka_s2c) = maps.play_s2c(client_ver, PlayClientbound::KeepAlive) {
        let mut kb = Vec::with_capacity(8);
        ka_token.encode(&mut kb);
        client.write_packet(ka_s2c, &kb).await?;
    }

    let accept_tp_c2s = maps.play_c2s(client_ver, PlayServerbound::AcceptTeleportation);
    let ka_c2s = maps.play_c2s(client_ver, PlayServerbound::KeepAlive);
    let move_pos_c2s = maps.play_c2s(client_ver, PlayServerbound::MovePlayerPos);
    let move_posrot_c2s = maps.play_c2s(client_ver, PlayServerbound::MovePlayerPosRot);

    let deadline = Instant::now() + state.firewall.verify_timeout();
    let mut saw_tp_ack = false;
    let mut saw_keepalive = false;

    while !(saw_tp_ack && saw_keepalive) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(false);
        }
        let Ok(Ok(Some(pkt))) = tokio::time::timeout(remaining, client.read_packet()).await else {
            return Ok(false);
        };
        if Some(pkt.id) == accept_tp_c2s {
            let mut r = pkt.body.as_ref();
            if beichen_via::wire::read_varint(&mut r).ok() == Some(expected_tp_id) {
                saw_tp_ack = true;
            }
        } else if Some(pkt.id) == ka_c2s {
            let mut r = pkt.body.as_ref();
            if beichen_via::wire::read_i64(&mut r).ok() == Some(ka_token) {
                saw_keepalive = true;
            }
        } else if Some(pkt.id) == move_pos_c2s || Some(pkt.id) == move_posrot_c2s {
            // Validate finite coordinates near spawn; move packets alone never substitute for KeepAlive!
            let mut r = pkt.body.as_ref();
            let (Ok(x), Ok(y), Ok(z)) = (
                f64::decode(&mut r),
                f64::decode(&mut r),
                f64::decode(&mut r),
            ) else {
                return Ok(false);
            };
            if !x.is_finite()
                || !y.is_finite()
                || !z.is_finite()
                || (x - 0.5).abs() > 32.0
                || (z - 0.5).abs() > 32.0
                || !(-64.0..=256.0).contains(&y)
            {
                return Ok(false);
            }
        }
    }

    state.firewall.mark_verified(ip);
    transition_play_to_config(client, client_ver).await?;
    Ok(true)
}

/// Zero-kick Restart-Limbo world: catches players whenever a backend restarts, crashes, or drops
/// (or is mid-restart on initial join), places them on the lightweight starry sanctuary island
/// with a persistent title (e.g. `Reiniciando servidor UHC...`), subscribes to the shared O(1)
/// backend readiness probe, and staggers reconnection back in **Configuration** phase once ready!
#[allow(clippy::too_many_arguments)]
pub async fn run_reconnect_limbo(
    state: &Arc<ProxyState>,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    uuid: Uuid,
    username: &str,
    target_server: &str,
    target_addr: &str,
    disconnect_reason: &str,
    already_in_config: bool,
    title_override: Option<&str>,
    deadline: Instant,
    ctrl_rx: &mut mpsc::UnboundedReceiver<PlayerControl>,
    cached_brand: &mut Option<Vec<u8>>,
    cached_client_info: &mut Option<(ProtocolVersion, Vec<u8>)>,
) -> Result<ReconnectLimboResult> {
    state
        .metrics
        .limbo_reconnect_catches
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    if !already_in_config {
        // Client is currently in Play on the dead/restarting backend -> transition to Configuration!
        transition_play_to_config(client, client_ver).await?;
    }

    let (
        brand,
        poll_ms,
        min_wait_ms,
        ready_delay_ms,
        batch_size,
        batch_interval_ms,
        world_style,
        title_fmt,
    ) = {
        let cfg = state.config.read();
        (
            cfg.limbo.brand.clone(),
            cfg.limbo.reconnect_poll_ms.max(100),
            cfg.limbo.reconnect_min_wait_ms,
            cfg.limbo.reconnect_ready_delay_ms,
            cfg.limbo.reconnect_batch_size.max(1),
            cfg.limbo.reconnect_batch_interval_ms,
            cfg.limbo.restart_world,
            cfg.limbo.title_for_restart(target_server, title_override),
        )
    };
    let world_kind = match world_style {
        LimboWorldStyle::Platform => LimboWorldKind::RestartPlatform,
        LimboWorldStyle::Void => LimboWorldKind::RestartVoid,
    };
    let mut via = enter_limbo_play(
        client,
        client_ver,
        &brand,
        false,
        cached_brand,
        cached_client_info,
        world_kind,
        1,
    )
    .await?;

    let entered_at = Instant::now();
    let total_wait_secs = deadline
        .saturating_duration_since(entered_at)
        .as_secs()
        .max(1);
    let min_ready_at = entered_at + Duration::from_millis(min_wait_ms);

    // Subscribe to the single shared O(1) readiness probe for `target_server`.
    let mut probe_sub = state.reconnect_probes.subscribe(
        target_server,
        target_addr,
        poll_ms,
        ready_delay_ms,
    );

    tracing::info!(
        server = %target_server,
        version = %client_ver,
        world = ?world_kind,
        waiters = probe_sub.waiter_count(),
        reason = %disconnect_reason,
        "entered Restart-Limbo"
    );

    // Persistent title (`stay = 72_000` ticks = 1 hour -> never fades during long restarts!)
    send_formatted_title(
        state,
        client,
        client_ver,
        &title_fmt,
        "&7Esperando reconexión automática...",
        10,
        72_000,
        10,
    )
    .await?;

    let bossbar_id = Uuid::new_v4();
    let initial_bar = format!("&c&l⏳ &fEsperando a &e{target_server} &7(0s)");
    send_bossbar_add(
        client,
        client_ver,
        bossbar_id,
        &initial_bar,
        1.0,
        LimboBossBarColor::Red,
        LimboBossBarOverlay::Progress,
    )
    .await?;

    let chat_notice = format!(
        "&c[北辰] &fEl servidor &e{target_server} &fse está reiniciando. No cierres el juego — te reconectaremos automáticamente."
    );
    send_formatted_system_chat(state, client, client_ver, &chat_notice).await?;

    let maps = ViaMappings::global();
    let cmd_id = maps.play_c2s(client_ver, PlayServerbound::ChatCommand);
    let signed_cmd_id = maps.play_c2s(client_ver, PlayServerbound::ChatCommandSigned);
    let ci_play_id = maps.play_c2s(client_ver, PlayServerbound::ClientInformation);
    let move_pos_id = maps.play_c2s(client_ver, PlayServerbound::MovePlayerPos);
    let move_posrot_id = maps.play_c2s(client_ver, PlayServerbound::MovePlayerPosRot);
    let keepalive_s2c = maps.play_s2c(client_ver, PlayClientbound::KeepAlive);

    let mut ui_tick = tokio::time::interval(Duration::from_secs(1));
    let mut ka_tick = tokio::time::interval(Duration::from_secs(10));
    ui_tick.tick().await;
    ka_tick.tick().await;

    let min_ready_sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(min_ready_at));
    tokio::pin!(min_ready_sleep);
    let mut min_wait_elapsed = min_wait_ms == 0;
    let mut next_tp_id = 2i32;
    let mut ka_seq = 2i64;

    loop {
        if Instant::now() >= deadline {
            send_bossbar_remove(client, client_ver, bossbar_id).await?;
            send_clear_titles(client, client_ver, true).await?;
            return Ok(ReconnectLimboResult::TimedOut);
        }

        // Fast check: if min_wait already passed and the shared probe currently reports ready,
        // execute staggered handoff immediately!
        if min_wait_elapsed && probe_sub.ready_rx.borrow().is_some() {
            let slot = probe_sub.claim_stagger_slot();
            let wave = slot / (batch_size as u64);
            let wave_delay = Duration::from_millis(wave.saturating_mul(batch_interval_ms));

            let _ = send_formatted_subtitle_only(
                state,
                client,
                client_ver,
                "&a&l¡Servidor listo! &fReconectando...",
            )
            .await;
            let _ = send_bossbar_update(
                client,
                client_ver,
                bossbar_id,
                &format!("&a&l✔ &f¡{target_server} en línea! Reconectando..."),
                1.0,
            )
            .await;

            if !wave_delay.is_zero() {
                let stagger_end = tokio::time::sleep(wave_delay);
                tokio::pin!(stagger_end);
                loop {
                    tokio::select! {
                        _ = &mut stagger_end => break,
                        Some(ctrl) = ctrl_rx.recv() => {
                            if let Some(res) = handle_limbo_control(state, client, client_ver, bossbar_id, ctrl).await? {
                                return Ok(res);
                            }
                        }
                        pkt = client.read_packet() => {
                            let Some(pkt) = pkt? else {
                                return Ok(ReconnectLimboResult::Disconnected);
                            };
                            if Some(pkt.id) == ci_play_id {
                                cache_client_info(cached_client_info, client_ver, &pkt.body);
                            }
                        }
                    }
                }
            }

            let ready_chat = format!(
                "&a[北辰] &f¡&e{target_server} &festá en línea! Reconectando..."
            );
            let _ = send_formatted_system_chat(state, client, client_ver, &ready_chat).await;
            send_bossbar_remove(client, client_ver, bossbar_id).await?;
            send_clear_titles(client, client_ver, true).await?;
            transition_play_to_config(client, client_ver).await?;
            return Ok(ReconnectLimboResult::BackendReady(target_server.to_owned()));
        }

        tokio::select! {
            _ = &mut min_ready_sleep, if !min_wait_elapsed => {
                min_wait_elapsed = true;
            }
            changed = probe_sub.ready_rx.changed() => {
                if changed.is_err() {
                    // Re-subscribe if the probe sender closed unexpectedly
                    probe_sub = state.reconnect_probes.subscribe(
                        target_server,
                        target_addr,
                        poll_ms,
                        ready_delay_ms,
                    );
                }
            }
            Some(ctrl) = ctrl_rx.recv() => {
                if let Some(res) = handle_limbo_control(state, client, client_ver, bossbar_id, ctrl).await? {
                    return Ok(res);
                }
            }
            _ = ui_tick.tick() => {
                let elapsed = entered_at.elapsed().as_secs();
                let rem = deadline.saturating_duration_since(Instant::now()).as_secs();
                let dots = match elapsed % 3 {
                    0 => ".",
                    1 => "..",
                    _ => "...",
                };
                let subtitle = format!("&7Reconectando automáticamente{dots} &e({elapsed}s)");
                let _ = send_formatted_subtitle_only(state, client, client_ver, &subtitle).await;
                let progress = (rem as f32 / total_wait_secs as f32).clamp(0.0, 1.0);
                let bar_title = format!("&c&l⏳ &fEsperando a &e{target_server} &7({elapsed}s)");
                let _ = send_bossbar_update(client, client_ver, bossbar_id, &bar_title, progress).await;
            }
            _ = ka_tick.tick() => {
                if let Some(kid) = keepalive_s2c {
                    ka_seq += 1;
                    let mut b = Vec::with_capacity(8);
                    ka_seq.encode(&mut b);
                    let _ = client.write_packet(kid, &b).await;
                }
            }
            pkt = client.read_packet() => {
                let Some(pkt) = pkt? else {
                    tracing::info!(
                        server = %target_server,
                        version = %client_ver,
                        elapsed_secs = entered_at.elapsed().as_secs(),
                        "client closed connection while waiting in Restart-Limbo"
                    );
                    return Ok(ReconnectLimboResult::Disconnected);
                };
                if Some(pkt.id) == ci_play_id {
                    cache_client_info(cached_client_info, client_ver, &pkt.body);
                    continue;
                }
                if world_kind == LimboWorldKind::RestartPlatform
                    && (Some(pkt.id) == move_pos_id || Some(pkt.id) == move_posrot_id)
                {
                    let mut r = pkt.body.as_ref();
                    if f64::decode(&mut r).is_ok()
                        && let Ok(y) = f64::decode(&mut r)
                        && y < 54.0
                    {
                        next_tp_id += 1;
                        let _ = send_limbo_teleport(&mut via, client, next_tp_id, 8.5, 64.0, 8.5).await;
                    }
                } else if Some(pkt.id) == cmd_id || Some(pkt.id) == signed_cmd_id {
                    let mut r = pkt.body.as_ref();
                    if let Ok(line) = beichen_via::wire::read_str(&mut r) {
                        let plhide_cfg = state.config.read().plhide.clone();
                        if plhide_cfg.enabled
                            && !state
                                .perms
                                .has_permission(uuid, username, &plhide_cfg.bypass_permission)
                            && is_command_blocked_for(
                                &line,
                                &plhide_cfg,
                                &state.perms.user_groups(uuid, username),
                            )
                        {
                            let _ = send_formatted_system_chat(
                                state,
                                client,
                                client_ver,
                                "&cUnknown or incomplete command.",
                            )
                            .await;
                            continue;
                        }
                        let parts: Vec<&str> = line.split_whitespace().collect();
                        let root = parts.first().copied().unwrap_or("").to_ascii_lowercase();
                        match root.as_str() {
                            "server" => {
                                if !state.perms.has_any_permission(
                                    uuid,
                                    username,
                                    &["velocity.command.server", "beichen.proxy.server"],
                                ) {
                                    let _ = send_formatted_system_chat(
                                        state,
                                        client,
                                        client_ver,
                                        "&c[北辰] &7No tienes permiso para &e/server&7.",
                                    )
                                    .await;
                                    continue;
                                }
                                if let Some(&srv) = parts.get(1) {
                                    let exists = state
                                        .config
                                        .read()
                                        .servers
                                        .backends
                                        .keys()
                                        .find(|k| k.eq_ignore_ascii_case(srv))
                                        .cloned();
                                    if let Some(exact) = exists {
                                        send_bossbar_remove(client, client_ver, bossbar_id).await?;
                                        send_clear_titles(client, client_ver, true).await?;
                                        transition_play_to_config(client, client_ver).await?;
                                        return Ok(ReconnectLimboResult::SwitchRequested(exact));
                                    }
                                    let _ = send_formatted_system_chat(
                                        state,
                                        client,
                                        client_ver,
                                        &format!("&c[北辰] &7Servidor &e{srv} &7no encontrado."),
                                    )
                                    .await;
                                }
                            }
                            "hub" | "lobby" => {
                                if !state
                                    .perms
                                    .has_any_permission(uuid, username, &["beichen.proxy.hub"])
                                {
                                    let _ = send_formatted_system_chat(
                                        state,
                                        client,
                                        client_ver,
                                        "&c[北辰] &7No tienes permiso para &e/hub&7.",
                                    )
                                    .await;
                                    continue;
                                }
                                let fallback = {
                                    let cfg = state.config.read();
                                    cfg.servers
                                        .try_order
                                        .iter()
                                        .find(|s| !s.eq_ignore_ascii_case(target_server))
                                        .cloned()
                                };
                                if let Some(srv) = fallback {
                                    send_bossbar_remove(client, client_ver, bossbar_id).await?;
                                    send_clear_titles(client, client_ver, true).await?;
                                    transition_play_to_config(client, client_ver).await?;
                                    return Ok(ReconnectLimboResult::SwitchRequested(srv));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }
}

async fn handle_limbo_control(
    state: &Arc<ProxyState>,
    client: &mut McConn,
    client_ver: ProtocolVersion,
    bossbar_id: Uuid,
    ctrl: PlayerControl,
) -> Result<Option<ReconnectLimboResult>> {
    match ctrl {
        PlayerControl::Kick(reason) => {
            send_bossbar_remove(client, client_ver, bossbar_id).await?;
            send_clear_titles(client, client_ver, true).await?;
            Ok(Some(ReconnectLimboResult::Kicked(reason)))
        }
        PlayerControl::SwitchServer(srv) => {
            send_bossbar_remove(client, client_ver, bossbar_id).await?;
            send_clear_titles(client, client_ver, true).await?;
            transition_play_to_config(client, client_ver).await?;
            Ok(Some(ReconnectLimboResult::SwitchRequested(srv)))
        }
        PlayerControl::SendSystemChat(msg) => {
            let _ = send_system_chat(state, client, client_ver, &msg).await;
            Ok(None)
        }
        PlayerControl::SendFormattedChat(msg) => {
            let _ = send_formatted_system_chat(state, client, client_ver, &msg).await;
            Ok(None)
        }
        PlayerControl::SendRawJsonChat(raw) => {
            let _ = send_raw_json_system_chat(client, client_ver, &raw).await;
            Ok(None)
        }
        PlayerControl::LogoutToLimbo
        | PlayerControl::RefreshSkin(_)
        | PlayerControl::ForwardPluginMessage { .. } => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beichen_via::wire::{read_str, read_varint};

    #[test]
    fn limbo_update_tags_valid_for_all_15_versions() {
        let Ok(maps) = ViaMappings::try_multi_version() else {
            eprintln!("skipping limbo_update_tags_valid_for_all_15_versions: via/mappings.bin.zlib not present");
            return;
        };
        for ver in ProtocolVersion::ALL {
            let (pkt_id, body) = cached_limbo_update_tags(ver)
                .unwrap_or_else(|| panic!("missing UpdateTags for {ver}"));
            let expected_id = if ver.has_configuration_phase() {
                maps.config_s2c(ver, ConfigClientbound::UpdateTags)
            } else {
                maps.play_s2c(ver, PlayClientbound::UpdateTags)
            };
            assert_eq!(Some(pkt_id), expected_id, "{ver}: wrong UpdateTags packet id");
            let mut r = body.as_slice();
            let n_regs = read_varint(&mut r).expect("reg count") as usize;
            assert!(
                n_regs >= 5,
                "{ver}: expected >= 5 tag registries, got {n_regs}"
            );
            let mut saw_block = false;
            let mut saw_fluid = false;
            let mut saw_biome = false;
            for _ in 0..n_regs {
                let reg_name = read_str(&mut r).expect("reg name");
                if reg_name == "minecraft:block" {
                    saw_block = true;
                } else if reg_name == "minecraft:fluid" {
                    saw_fluid = true;
                } else if reg_name == "minecraft:worldgen/biome" {
                    saw_biome = true;
                }
                let synced_len = maps
                    .synced_registry(ver, &reg_name)
                    .map(|s| s.entries.len() as i32);
                let n_tags = read_varint(&mut r).expect("tag count") as usize;
                for _ in 0..n_tags {
                    let _tag_name = read_str(&mut r).expect("tag name");
                    let n_ids = read_varint(&mut r).expect("id count") as usize;
                    for _ in 0..n_ids {
                        let id = read_varint(&mut r).expect("entry id");
                        assert!(id >= 0, "{ver} {reg_name}: negative tag id {id}");
                        if let Some(max_len) = synced_len {
                            assert!(
                                id < max_len,
                                "{ver} {reg_name}: tag id {id} >= registry len {max_len}"
                            );
                        }
                    }
                }
            }
            assert!(r.is_empty(), "{ver}: trailing bytes in UpdateTags");
            assert!(saw_block && saw_fluid && saw_biome, "{ver}: missing core tags");
        }
    }

    #[test]
    fn select_known_packs_rejects_dos_counts_and_truncated_entries() {
        let mut dos = Vec::new();
        write_varint(&mut dos, i32::MAX);
        assert!(parse_select_known_packs(&dos, "1.21.4").is_err());

        let mut neg = Vec::new();
        write_varint(&mut neg, -1);
        assert!(parse_select_known_packs(&neg, "1.21.4").is_err());

        let mut big = Vec::new();
        write_varint(&mut big, 65);
        big.extend_from_slice(&[0u8; 256]);
        assert!(parse_select_known_packs(&big, "1.21.4").is_err());

        let mut trunc = Vec::new();
        write_varint(&mut trunc, 1);
        assert!(parse_select_known_packs(&trunc, "1.21.4").is_err());

        let mut ok = Vec::new();
        write_varint(&mut ok, 1);
        write_str(&mut ok, "minecraft");
        write_str(&mut ok, "core");
        write_str(&mut ok, "26.3");
        assert!(parse_select_known_packs(&ok, "26.3").unwrap());
        assert!(!parse_select_known_packs(&ok, "1.21.4").unwrap());
    }

    #[test]
    fn recognizes_minecraft_brand_custom_payload() {
        let mut brand = Vec::new();
        write_str(&mut brand, "minecraft:brand");
        write_str(&mut brand, "fabric");
        assert!(is_minecraft_brand_payload(&brand));

        let mut legacy = Vec::new();
        write_str(&mut legacy, "MC|Brand");
        write_str(&mut legacy, "vanilla");
        assert!(is_minecraft_brand_payload(&legacy));

        let mut other = Vec::new();
        write_str(&mut other, "minecraft:register");
        other.extend_from_slice(b"fabric:test");
        assert!(!is_minecraft_brand_payload(&other));
        assert!(!is_minecraft_brand_payload(&[]));

        // Oversized brand payloads must not be cached in session memory
        let mut huge = Vec::new();
        write_str(&mut huge, "minecraft:brand");
        huge.extend(std::iter::repeat_n(b'x', MAX_CACHED_BRAND_BYTES));
        assert!(!is_minecraft_brand_payload(&huge));
    }

    #[test]
    fn limbo_login_264_decodes_natively_and_translates_to_all_versions() {
        use mc_protocol::packets::play_clientbound_world::Login;

        let body = build_limbo_login_body_264("minecraft:overworld", 0, 63);
        let mut r = body.as_slice();
        let decoded = Login::decode(&mut r).expect("26.4 Limbo Login must decode cleanly");
        assert!(r.is_empty(), "trailing bytes after 26.4 Limbo Login");
        assert_eq!(decoded.player_id, 1);
        assert_eq!(decoded.common.dimension.to_string(), "minecraft:overworld");
        assert_eq!(decoded.common.sea_level, 63);
        assert!(!decoded.enforces_secure_chat);

        let Ok(maps) = ViaMappings::try_multi_version() else {
            return;
        };
        let login_id_264 = maps
            .play_s2c(ProtocolVersion::V26_4, PlayClientbound::Login)
            .expect("26.4 Login id");
        for ver in ProtocolVersion::ALL {
            let mut via = ViaSession::new(ver, ProtocolVersion::V26_4);
            via.config = beichen_via::config_phase::build_config_state_between(
                ProtocolVersion::V26_4,
                ver,
            );
            let translated = via
                .translate_clientbound(Phase::Play, login_id_264, &body)
                .unwrap_or_else(|e| panic!("failed translating 26.4 Limbo Login to {ver}: {e}"));
            assert!(
                !translated.is_empty(),
                "{ver}: expected at least 1 translated Login packet"
            );
        }
    }

    #[test]
    fn restart_platform_chunks_valid_for_all_15_versions() {
        let Ok(maps) = ViaMappings::try_multi_version() else {
            eprintln!("skipping restart_platform_chunks_valid_for_all_15_versions: via/mappings.bin.zlib not present");
            return;
        };
        for ver in ProtocolVersion::ALL {
            let pkts = cached_restart_platform_chunks(ver);
            let chunk_id = maps.play_s2c(ver, PlayClientbound::LevelChunkWithLight).unwrap();
            let (chunks_slice, center_idx) = if ver >= ProtocolVersion::V1_20_2 {
                let start_id = maps.play_s2c(ver, PlayClientbound::ChunkBatchStart).unwrap();
                let fin_id = maps.play_s2c(ver, PlayClientbound::ChunkBatchFinished).unwrap();
                assert_eq!(pkts.len(), 11, "{ver}: expected Start + 9 chunks + Finished");
                assert_eq!(pkts[0].0, start_id, "{ver}: first packet must be ChunkBatchStart");
                assert_eq!(pkts[10].0, fin_id, "{ver}: last packet must be ChunkBatchFinished");
                (&pkts[1..10], 4usize)
            } else {
                // 1.20.1 (proto 763) predates ChunkBatchStart / ChunkBatchFinished
                assert_eq!(pkts.len(), 9, "{ver}: expected 9 chunks");
                (&pkts[..], 4usize)
            };
            for (i, (id, body)) in chunks_slice.iter().enumerate() {
                assert_eq!(*id, chunk_id, "{ver}: chunk {i} wrong packet id");
                assert!(body.len() >= 100, "{ver}: chunk {i} unexpectedly short ({})", body.len());
            }
            // Center chunk (cx=0, cz=0) holds the 7x7 platform + 3 light arrays
            assert!(
                chunks_slice[center_idx].1.len() > 7_000,
                "{ver}: center platform chunk should contain palette + 3 light sections, got {} B",
                chunks_slice[center_idx].1.len()
            );

            // Also verify Auth void chunks for all 15 versions (including barrier safety pad in center chunk)
            let auth_pkts = cached_auth_void_chunks(ver);
            let auth_chunks = if ver >= ProtocolVersion::V1_20_2 {
                assert_eq!(auth_pkts.len(), 11, "{ver}: auth void chunk count");
                &auth_pkts[1..10]
            } else {
                assert_eq!(auth_pkts.len(), 9, "{ver}: auth void chunk count");
                &auth_pkts[..]
            };
            assert!(
                auth_chunks[center_idx].1.len() > 2_000,
                "{ver}: center auth void chunk should carry barrier safety pad, got {} B",
                auth_chunks[center_idx].1.len()
            );
        }
    }

    #[test]
    fn auth_void_limbo_sets_flying_abilities_and_barrier_pad() {
        let void_ab = build_limbo_player_abilities_264(false);
        assert_eq!(void_ab.len(), 9);
        assert_eq!(void_ab[0], 0x01 | 0x02 | 0x04);
        assert_eq!(f32::from_be_bytes(void_ab[1..5].try_into().unwrap()), 0.0);
        assert_eq!(f32::from_be_bytes(void_ab[5..9].try_into().unwrap()), 0.1);

        let plat_ab = build_limbo_player_abilities_264(true);
        assert_eq!(plat_ab.len(), 9);
        assert_eq!(plat_ab[0], 0x01);
        assert_eq!(f32::from_be_bytes(plat_ab[1..5].try_into().unwrap()), 0.05);
        assert_eq!(f32::from_be_bytes(plat_ab[5..9].try_into().unwrap()), 0.1);

        let barrier_state = block_state_id_or("minecraft:barrier", -1);
        assert!(barrier_state > 0, "minecraft:barrier must exist in mc_data");

        let mut total_barriers = 0usize;
        for cz in -1..=1 {
            for cx in -1..=1 {
                let body = build_void_overworld_chunk_264(cx, cz);
                let mut r = body.as_slice();
                assert_eq!(i32::decode(&mut r).unwrap(), cx);
                assert_eq!(i32::decode(&mut r).unwrap(), cz);
                assert_eq!(read_varint(&mut r).unwrap(), 0); // heightmaps
                let sec_len = read_varint(&mut r).unwrap() as usize;
                let (sec_bytes, _rest) = r.split_at(sec_len);
                let mut sr = sec_bytes;
                let expected_non_empty = match (cx, cz) {
                    (0, 0) => 4,
                    (-1, 0) | (0, -1) => 2,
                    (-1, -1) => 1,
                    _ => 0,
                };
                for sec in 0..24usize {
                    let non_empty = i16::decode(&mut sr).unwrap();
                    let fluid = i16::decode(&mut sr).unwrap();
                    assert_eq!(fluid, 0);
                    let bpe = u8::decode(&mut sr).unwrap();
                    if sec == 7 && expected_non_empty > 0 {
                        assert_eq!(non_empty, expected_non_empty, "chunk ({cx},{cz}) sec 7");
                        assert_eq!(bpe, 4);
                        let pal_len = read_varint(&mut sr).unwrap();
                        assert_eq!(pal_len, 2);
                        assert_eq!(read_varint(&mut sr).unwrap(), 0);
                        assert_eq!(read_varint(&mut sr).unwrap(), barrier_state);
                        let mut words = [0u64; 256];
                        for w in &mut words {
                            *w = i64::decode(&mut sr).unwrap() as u64;
                        }
                        for wz in -1..=1i32 {
                            for wx in -1..=1i32 {
                                if wx.div_euclid(16) == cx && wz.div_euclid(16) == cz {
                                    let lx = wx.rem_euclid(16) as usize;
                                    let lz = wz.rem_euclid(16) as usize;
                                    let idx = (15 << 8) | (lz << 4) | lx;
                                    let pal_idx = (words[idx / 16] >> ((idx % 16) * 4)) & 0xF;
                                    assert_eq!(
                                        pal_idx, 1,
                                        "expected barrier at world ({wx}, 63, {wz}) in chunk ({cx},{cz})"
                                    );
                                    total_barriers += 1;
                                }
                            }
                        }
                    } else {
                        assert_eq!(non_empty, 0, "chunk ({cx},{cz}) sec {sec} must be empty");
                        assert_eq!(bpe, 0);
                        assert_eq!(read_varint(&mut sr).unwrap(), 0);
                    }
                    // biome palette (single-valued 0)
                    assert_eq!(u8::decode(&mut sr).unwrap(), 0);
                    assert_eq!(read_varint(&mut sr).unwrap(), 0);
                }
                assert!(sr.is_empty(), "chunk ({cx},{cz}): trailing section bytes");
            }
        }
        assert_eq!(total_barriers, 9, "3x3 barrier pad must cover exactly 9 blocks");
    }

    #[test]
    fn restart_limbo_title_resolution_precedence() {
        let mut cfg = crate::config::LimboConfig::default();
        assert_eq!(
            cfg.title_for_restart("uhc", None),
            "&c&lReiniciando servidor UHC..."
        );
        assert_eq!(
            cfg.title_for_restart("main", None),
            "&c&lReiniciando servidor UHC..."
        );
        assert_eq!(
            cfg.title_for_restart("meetups", None),
            "&c&lReiniciando servidor..."
        );
        cfg.restart_titles
            .insert("uhc".to_owned(), "&6Custom Config Title".to_owned());
        assert_eq!(cfg.title_for_restart("uhc", None), "&6Custom Config Title");
        // Dynamic UHC WASM plugin-message override wins over static config
        assert_eq!(
            cfg.title_for_restart("uhc", Some("&c&lReiniciando servidor UHC...")),
            "&c&lReiniciando servidor UHC..."
        );
    }
}
