//! Runtime `BedrockMappings` loader (`./vanilla-data/bedrock/mappings.bin.zlib`) via `OnceLock`,
//! with deterministic `mc-data` fallback for unit tests and zero-asset environments.
//!
//! Binary archive format (`BCBM` v1, zlib-compressed):
//! - `magic: [u8; 4]` = `b"BCBM"`
//! - `format_version: u32 LE` = `1`
//! - `bedrock_protocol: i32 LE`
//! - `bedrock_version: u16 LE len + UTF-8`
//! - `java_protocol: i32 LE` (777)
//! - Section 1: `block_states_len: u32 LE`, then `block_states_len` entries of `(runtime_id: u32 LE, is_waterlogged: u8)`
//! - Section 2: `items_len: u32 LE`, then `(network_id: i16 LE, name: u16 len + UTF-8, block_runtime_id: i32 LE, component_based: u8)`
//! - Section 3: `entities_len: u32 LE`, then `u16 len + UTF-8`
//! - Section 4: `biomes_len: u32 LE`, then `u32 LE`
//! - Section 5: `sounds_len: u32 LE`, then `(java: u16 str, bedrock: u16 str)`
//! - Section 6: `particles_len: u32 LE`, then `(java: u16 str, bedrock: u16 str)`
//! - Section 7: `effects_len: u32 LE`, then `i32 LE`
//! - Section 8: `block_entities_len: u32 LE`, then `(java: u16 str, bedrock: u16 str)`
//! - Section 9: raw BDS blobs: `biome_definitions: u32 len + bytes`, `creative_content: u32 len + bytes`, `available_actor_identifiers: u32 len + bytes`

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{anyhow, bail, Result};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use mc_data::block::{Block, BlockState};
use mc_data::entity::EntityType;
use mc_data::item::Item;
use mc_nbt::Tag;
use mc_protocol::text::{Style, Text, TextArg, TextColor, TextContent};
use rustc_hash::FxHashMap;

use crate::proto::io::BedrockReader;
use crate::proto::nbt::bedrock_block_state_hash;
use crate::proto::packets::ItemRegistryEntry;

/// Magic header for BeichenMC Bedrock mapping archives (`mappings.bin.zlib`).
pub const MAPPINGS_MAGIC: &[u8; 4] = b"BCBM";
/// Current binary archive format version.
pub const MAPPINGS_FORMAT_VERSION: u32 = 1;

/// Player eye-height offset between Java (feet `y`) and Bedrock (`MovePlayer`/`StartGame` eye `y`).
pub const PLAYER_EYE_HEIGHT: f32 = 1.62;

/// One mapped Java `Item` -> Bedrock item descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockItemMapping {
    pub network_id: i16,
    pub name: String,
    pub block_runtime_id: i32,
    pub component_based: bool,
}

/// Global cached mapping tables loaded once via `OnceLock` from `./vanilla-data/bedrock/mappings.bin.zlib`
/// (with deterministic `mc-data` fallback when the archive is absent).
pub struct BedrockMappings {
    pub bedrock_protocol: i32,
    pub bedrock_version: String,
    pub java_protocol: i32,
    pub loaded_from_archive: bool,
    /// Indexed by Java `BlockState(u16)` -> `(bedrock_fnv1a_runtime_id, is_waterlogged)`.
    block_states: Vec<(u32, bool)>,
    /// Precomputed Bedrock air runtime ID.
    pub air_runtime_id: u32,
    /// Precomputed Bedrock water runtime ID (for waterlogged layer-1 subchunks).
    pub water_runtime_id: u32,
    /// Precomputed Bedrock stone runtime ID (fallback).
    pub stone_runtime_id: u32,
    /// `ItemRegistry` entries advertised to Bedrock clients during login.
    pub item_registry: Vec<ItemRegistryEntry>,
    /// Indexed by Java `Item(u16)` -> full Bedrock item mapping.
    java_items: Vec<BedrockItemMapping>,
    /// Indexed by Java `EntityType(u16)` -> Bedrock actor identifier.
    java_entities: Vec<String>,
    /// Indexed by Java `Biome` ID -> Bedrock biome ID (populated from biome list).
    java_biomes: Vec<u32>,
    /// Java biome name -> `(bedrock_name, bedrock_id)`.
    biomes_by_name: FxHashMap<String, (String, u32)>,
    /// Java sound identifier -> Bedrock sound identifier.
    sounds: FxHashMap<String, String>,
    /// Java particle identifier -> Bedrock particle identifier.
    particles: FxHashMap<String, String>,
    /// Indexed by Java `MobEffect` ID -> Bedrock effect ID.
    effects: Vec<i32>,
    /// Java effect identifier -> Bedrock effect ID.
    effects_by_name: FxHashMap<String, u32>,
    /// Java block entity identifier -> Bedrock block entity ID string (e.g. `"Sign"`, `"Chest"`).
    block_entities: FxHashMap<String, String>,
    /// Raw BDS `BiomeDefinitionList` packet body (empty if fallback).
    pub biome_definitions_blob: Vec<u8>,
    /// Raw BDS `CreativeContent` packet body (empty if fallback).
    pub creative_content_blob: Vec<u8>,
    /// Raw BDS `AvailableActorIdentifiers` packet body (empty if fallback).
    pub available_actor_identifiers_blob: Vec<u8>,
    /// O(1) Bedrock item identifier -> `(network_id, block_runtime_id)`.
    bedrock_items_by_name: FxHashMap<String, (i16, i32)>,
    /// O(1) Bedrock item `network_id` -> canonical Java 26.3 item identifier.
    bedrock_id_to_java_name: FxHashMap<i16, String>,
    /// O(1) BDS `CreativeItemNetworkID` -> `(network_id, count, metadata, block_runtime_id)`.
    creative_items_by_net_id: FxHashMap<u32, (i16, u16, u32, i32)>,
    /// Cached Bedrock `network_id` for `minecraft:shield` (`0` if absent).
    shield_network_id: i32,
}

static GLOBAL_MAPPINGS: OnceLock<Arc<BedrockMappings>> = OnceLock::new();
static GLOBAL_DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
static PROTOCOL_MAPPINGS: OnceLock<Mutex<FxHashMap<i32, Arc<BedrockMappings>>>> = OnceLock::new();

fn default_data_dir() -> PathBuf {
    mc_data::resolve_data_dir()
        .ok()
        .or_else(|| std::env::var_os("BEICHEN_DATA_DIR").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("./vanilla-data"))
}

fn resolve_versioned_archive_path_only(data_dir: &Path, protocol: i32) -> Option<PathBuf> {
    let versioned_name = format!("mappings_{protocol}.bin.zlib");
    let candidates = [
        data_dir.join("bedrock").join(&versioned_name),
        data_dir.join(&versioned_name),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

/// Resolve the Bedrock mapping archive path for `protocol` under `data_dir`.
///
/// Search order:
/// 1. `<data_dir>/bedrock/mappings_<protocol>.bin.zlib`
/// 2. `<data_dir>/mappings_<protocol>.bin.zlib`
/// 3. `<data_dir>/bedrock/mappings.bin.zlib`
/// 4. `<data_dir>/mappings.bin.zlib`
pub fn resolve_archive_path_for_protocol(data_dir: &Path, protocol: i32) -> Option<PathBuf> {
    if let Some(versioned) = resolve_versioned_archive_path_only(data_dir, protocol) {
        return Some(versioned);
    }
    let fallbacks = [
        data_dir.join("bedrock").join("mappings.bin.zlib"),
        data_dir.join("mappings.bin.zlib"),
    ];
    fallbacks.into_iter().find(|p| p.is_file())
}

impl BedrockMappings {
    /// Resolve a versioned mapping archive for `protocol` under `data_dir`, falling back to
    /// unversioned `mappings.bin.zlib`.
    pub fn resolve_archive_path_for_protocol(data_dir: &Path, protocol: i32) -> Option<PathBuf> {
        resolve_archive_path_for_protocol(data_dir, protocol)
    }

    /// Load a `BedrockMappings` instance for `protocol` from `data_dir`, preferring
    /// `mappings_<protocol>.bin.zlib` and falling back to `mappings.bin.zlib`.
    pub fn load_for_protocol(data_dir: &Path, protocol: i32) -> Result<Self> {
        let path = resolve_archive_path_for_protocol(data_dir, protocol).ok_or_else(|| {
            anyhow!(
                "no Bedrock mappings archive found for protocol {protocol} under {} (checked bedrock/mappings_{protocol}.bin.zlib, mappings_{protocol}.bin.zlib, bedrock/mappings.bin.zlib, mappings.bin.zlib)",
                data_dir.display()
            )
        })?;
        Self::load_from_archive(&path)
    }

    fn init_global_arc_from_data_dir(data_dir: &Path) -> &'static Arc<Self> {
        let _ = GLOBAL_DATA_DIR.set(data_dir.to_path_buf());
        GLOBAL_MAPPINGS.get_or_init(|| {
            let latest_proto = crate::proto::spec::ProtocolSpec::latest().protocol;
            if let Some(archive) = resolve_archive_path_for_protocol(data_dir, latest_proto) {
                match Self::load_from_archive(&archive) {
                    Ok(m) => {
                        tracing::info!(
                            path = %archive.display(),
                            protocol = m.bedrock_protocol,
                            version = %m.bedrock_version,
                            blocks = m.block_states.len(),
                            items = m.item_registry.len(),
                            "loaded Bedrock mappings archive"
                        );
                        return Arc::new(m);
                    }
                    Err(e) => {
                        tracing::warn!(
                            path = %archive.display(),
                            err = %e,
                            "failed to load Bedrock mappings archive; falling back to mc-data synthesis"
                        );
                    }
                }
            }
            Arc::new(Self::build_fallback())
        })
    }

    fn global_arc() -> &'static Arc<Self> {
        if let Some(existing) = GLOBAL_MAPPINGS.get() {
            return existing;
        }
        let dir = default_data_dir();
        Self::init_global_arc_from_data_dir(&dir)
    }

    /// Initialize the global mappings table from a specific data directory
    /// (`<data_dir>/bedrock/mappings_<latest>.bin.zlib` or `<data_dir>/bedrock/mappings.bin.zlib`).
    /// Safe to call before `global()`; falls back cleanly if no archive exists.
    pub fn init_from_data_dir(data_dir: &Path) -> &'static Self {
        Self::init_global_arc_from_data_dir(data_dir).as_ref()
    }

    /// Return the global `BedrockMappings` instance, auto-discovering via
    /// `mc_data::resolve_data_dir()`, `$BEICHEN_DATA_DIR/bedrock/mappings.bin.zlib`,
    /// or `./vanilla-data/bedrock/mappings.bin.zlib` on first access, or falling
    /// back to deterministic `mc-data` synthesis.
    pub fn global() -> &'static Self {
        Self::global_arc().as_ref()
    }

    /// Process-wide per-protocol cached [`BedrockMappings`] lookup.
    ///
    /// Loads `mappings_<protocol>.bin.zlib` next to the global data directory when present;
    /// otherwise shares the cached `Arc` from [`Self::global`].
    pub fn for_protocol(protocol: i32) -> Arc<Self> {
        let cache = PROTOCOL_MAPPINGS.get_or_init(|| Mutex::new(FxHashMap::default()));
        {
            let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(found) = guard.get(&protocol) {
                return Arc::clone(found);
            }
        }

        let global_arc = Self::global_arc();
        let data_dir = GLOBAL_DATA_DIR
            .get()
            .cloned()
            .unwrap_or_else(default_data_dir);

        let loaded = if let Some(versioned) = resolve_versioned_archive_path_only(&data_dir, protocol)
        {
            match Self::load_from_archive(&versioned) {
                Ok(m) => {
                    tracing::info!(
                        path = %versioned.display(),
                        requested_protocol = protocol,
                        archive_protocol = m.bedrock_protocol,
                        version = %m.bedrock_version,
                        "loaded protocol-versioned Bedrock mappings archive"
                    );
                    Arc::new(m)
                }
                Err(e) => {
                    tracing::warn!(
                        path = %versioned.display(),
                        requested_protocol = protocol,
                        err = %e,
                        "failed to load protocol-versioned Bedrock mappings archive; falling back to global archive"
                    );
                    Arc::clone(global_arc)
                }
            }
        } else {
            Arc::clone(global_arc)
        };

        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(guard.entry(protocol).or_insert(loaded))
    }

    /// Load a `BedrockMappings` instance directly from a `mappings.bin.zlib` file.
    pub fn load_from_archive(path: &Path) -> Result<Self> {
        let compressed = std::fs::read(path)
            .map_err(|e| anyhow!("failed to read {}: {e}", path.display()))?;
        Self::decode_archive(&compressed)
    }

    /// Decode a zlib-compressed `BCBM` binary archive into [`BedrockMappings`].
    pub fn decode_archive(compressed: &[u8]) -> Result<Self> {
        let mut dec = ZlibDecoder::new(compressed);
        let mut raw = Vec::new();
        dec.read_to_end(&mut raw)
            .map_err(|e| anyhow!("zlib decompression failed for mappings archive: {e}"))?;
        let mut cur = &raw[..];

        let magic = read_exact_slice(&mut cur, 4)?;
        if magic != MAPPINGS_MAGIC {
            bail!("invalid Bedrock mappings archive magic (expected BCBM)");
        }
        let format_version = read_u32_le(&mut cur)?;
        if format_version != MAPPINGS_FORMAT_VERSION {
            bail!(
                "unsupported Bedrock mappings archive version {format_version} (expected {MAPPINGS_FORMAT_VERSION})"
            );
        }
        let bedrock_protocol = read_i32_le(&mut cur)?;
        let bedrock_version = read_str_u16(&mut cur)?;
        let java_protocol = read_i32_le(&mut cur)?;
        if java_protocol != mc_data::PROTOCOL_VERSION {
            bail!(
                "stale Bedrock mappings archive: archive java_protocol={java_protocol} != running protocol {} (regenerate with `extract-bedrock --accept-eula --force`)",
                mc_data::PROTOCOL_VERSION
            );
        }

        let block_count = read_u32_le(&mut cur)? as usize;
        let mc_data_ready = mc_data::is_initialized() || mc_data::init_from_env().is_ok();
        if mc_data_ready && block_count != BlockState::count() {
            bail!(
                "stale Bedrock mappings archive: block_states count {block_count} != running BlockState::count() {} (regenerate with `extract-bedrock --accept-eula --force`)",
                BlockState::count()
            );
        }
        let mut block_states = Vec::with_capacity(block_count.min(262_144));
        for _ in 0..block_count {
            let rid = read_u32_le(&mut cur)?;
            let flags = read_u8(&mut cur)?;
            block_states.push((rid, (flags & 1) != 0));
        }
        apply_canonical_bedrock_block_overrides(&mut block_states);

        // Section 3: JavaItems: count * (network_id: i16, block_runtime_id: i32, component_based: u8, name: String)
        let item_count = read_u32_le(&mut cur)? as usize;
        let mut java_items = Vec::with_capacity(item_count.min(32_768));
        for _ in 0..item_count {
            let network_id = read_i16_le(&mut cur)?;
            let block_runtime_id = read_i32_le(&mut cur)?;
            let component_based = read_u8(&mut cur)? != 0;
            let name = read_str_u16(&mut cur)?;
            java_items.push(BedrockItemMapping {
                network_id,
                name,
                block_runtime_id,
                component_based,
            });
        }

        // Section 4: ItemRegistry (full BDS 0xA2 table): count * (name: String, runtime_id: i16, component_based: u8, version: i32)
        let reg_count = read_u32_le(&mut cur)? as usize;
        let mut item_registry = Vec::with_capacity(reg_count.min(32_768));
        for _ in 0..reg_count {
            let name = read_str_u16(&mut cur)?;
            let runtime_id = read_i16_le(&mut cur)?;
            let component_based = read_u8(&mut cur)? != 0;
            let version = read_i32_le(&mut cur)?;
            item_registry.push(ItemRegistryEntry {
                name,
                runtime_id,
                component_based,
                version,
            });
        }

        // Section 4: ItemRegistry (deduplicate by name, keeping the first occurrence so
        // offline-extracted archives never expose conflicting runtime_ids for shared names
        // like minecraft:bed, minecraft:banner, or 26.4 fallback blocks).
        let mut seen_reg_names = rustc_hash::FxHashSet::default();
        item_registry.retain(|e| seen_reg_names.insert(e.name.clone()));

        // Section 5: Entities
        let entity_count = read_u32_le(&mut cur)? as usize;
        let mut java_entities = Vec::with_capacity(entity_count.min(4096));
        for _ in 0..entity_count {
            java_entities.push(read_str_u16(&mut cur)?);
        }

        // Section 6: Biomes: count * (java_name: String, bedrock_name: String, bedrock_id: u32)
        let biome_count = read_u32_le(&mut cur)? as usize;
        let mut raw_biomes = Vec::with_capacity(biome_count.min(1024));
        let mut biomes_by_name = FxHashMap::default();
        for _ in 0..biome_count {
            let java_name = read_str_u16(&mut cur)?;
            let bedrock_name = read_str_u16(&mut cur)?;
            let bedrock_id = read_u32_le(&mut cur)?;
            raw_biomes.push(bedrock_id);
            biomes_by_name.insert(java_name, (bedrock_name, bedrock_id));
        }
        // Repair 26.4 `minecraft:ice_caves` on older archives where it defaulted to plains (1).
        biomes_by_name
            .entry("minecraft:ice_caves".to_string())
            .and_modify(|(bname, bid)| {
                if *bid == 1 {
                    *bname = "minecraft:ice_plains_spikes".to_string();
                    *bid = 140;
                }
            })
            .or_insert_with(|| ("minecraft:ice_plains_spikes".to_string(), 140));
        // Index `java_biomes` strictly by the running synced `minecraft:worldgen/biome`
        // registry order (never by archive iteration order), resolving each entry by name.
        let java_biomes = if mc_data_ready {
            if let Some(reg) = mc_data::synced::ALL
                .iter()
                .find(|r| r.name == "minecraft:worldgen/biome")
            {
                reg.entries
                    .iter()
                    .map(|name| {
                        biomes_by_name
                            .get(*name)
                            .map(|&(_, id)| id)
                            .unwrap_or_else(|| java_biome_to_bedrock(name))
                    })
                    .collect()
            } else {
                raw_biomes
            }
        } else {
            raw_biomes
        };

        // Section 7: Sounds
        let sound_count = read_u32_le(&mut cur)? as usize;
        let mut sounds = FxHashMap::default();
        for _ in 0..sound_count {
            let k = read_str_u16(&mut cur)?;
            let v = read_str_u16(&mut cur)?;
            sounds.insert(k, v);
        }

        // Section 8: Particles
        let particle_count = read_u32_le(&mut cur)? as usize;
        let mut particles = FxHashMap::default();
        for _ in 0..particle_count {
            let k = read_str_u16(&mut cur)?;
            let v = read_str_u16(&mut cur)?;
            particles.insert(k, v);
        }

        // Section 9: MobEffects: count * (java_name: String, bedrock_id: u32)
        let effect_count = read_u32_le(&mut cur)? as usize;
        let mut effects = Vec::with_capacity(effect_count.min(512));
        let mut effects_by_name = FxHashMap::default();
        for _ in 0..effect_count {
            let java_name = read_str_u16(&mut cur)?;
            let bedrock_id = read_u32_le(&mut cur)?;
            effects.push(bedrock_id as i32);
            effects_by_name.insert(java_name, bedrock_id);
        }

        // Section 10: BlockEntities
        let be_count = read_u32_le(&mut cur)? as usize;
        let mut block_entities = FxHashMap::default();
        for _ in 0..be_count {
            let k = read_str_u16(&mut cur)?;
            let v = read_str_u16(&mut cur)?;
            block_entities.insert(k, v);
        }

        // Section 11: Raw BDS packet body blobs
        let biome_definitions_blob = read_blob_u32(&mut cur)?;
        let creative_content_blob = read_blob_u32(&mut cur)?;
        let available_actor_identifiers_blob = read_blob_u32(&mut cur)?;

        // Parse embedded BDS CreativeContent blob (protocol 2225) to obtain canonical
        // BDS `block_runtime_id` values and creative item lookup table.
        let (creative_items_by_net_id, creative_brid_by_nid) =
            parse_creative_content_blob(&creative_content_blob).unwrap_or_default();

        // Repair known historical Java->Bedrock item name mismatches on older archives
        // and overlay canonical BDS `block_runtime_id`s from `CreativeContent`.
        overlay_creative_and_repair_items(
            &mut java_items,
            &item_registry,
            &creative_brid_by_nid,
        );

        let (bedrock_items_by_name, bedrock_id_to_java_name, shield_network_id) =
            build_item_indexes(&item_registry, &java_items, &creative_brid_by_nid);

        let air_runtime_id = bedrock_block_state_hash("minecraft:air", &[]) as u32;
        let water_runtime_id =
            bedrock_block_state_hash("minecraft:water", &[("liquid_depth", Tag::Int(0))]) as u32;
        let stone_runtime_id = bedrock_block_state_hash("minecraft:stone", &[]) as u32;

        Ok(Self {
            bedrock_protocol,
            bedrock_version,
            java_protocol,
            loaded_from_archive: true,
            block_states,
            air_runtime_id,
            water_runtime_id,
            stone_runtime_id,
            item_registry,
            java_items,
            java_entities,
            java_biomes,
            biomes_by_name,
            sounds,
            particles,
            effects,
            effects_by_name,
            block_entities,
            biome_definitions_blob,
            creative_content_blob,
            available_actor_identifiers_blob,
            bedrock_items_by_name,
            bedrock_id_to_java_name,
            creative_items_by_net_id,
            shield_network_id,
        })
    }

    /// Encode this `BedrockMappings` instance into a zlib-compressed `BCBM` binary archive
    /// (matching the exact `BCBM` v1 schema produced by `beichen-vanilla-extract extract-bedrock`).
    pub fn encode_archive(&self) -> Result<Vec<u8>> {
        let mut buf = Vec::with_capacity(64 * 1024);
        buf.extend_from_slice(MAPPINGS_MAGIC);
        buf.extend_from_slice(&MAPPINGS_FORMAT_VERSION.to_le_bytes());
        buf.extend_from_slice(&self.bedrock_protocol.to_le_bytes());
        write_str_u16(&mut buf, &self.bedrock_version);
        buf.extend_from_slice(&self.java_protocol.to_le_bytes());

        // BlockStates
        buf.extend_from_slice(&(self.block_states.len() as u32).to_le_bytes());
        for &(rid, wl) in &self.block_states {
            buf.extend_from_slice(&rid.to_le_bytes());
            buf.push(u8::from(wl));
        }

        // JavaItems
        buf.extend_from_slice(&(self.java_items.len() as u32).to_le_bytes());
        for it in &self.java_items {
            buf.extend_from_slice(&it.network_id.to_le_bytes());
            buf.extend_from_slice(&it.block_runtime_id.to_le_bytes());
            buf.push(u8::from(it.component_based));
            write_str_u16(&mut buf, &it.name);
        }

        // ItemRegistry
        buf.extend_from_slice(&(self.item_registry.len() as u32).to_le_bytes());
        for reg in &self.item_registry {
            write_str_u16(&mut buf, &reg.name);
            buf.extend_from_slice(&reg.runtime_id.to_le_bytes());
            buf.push(u8::from(reg.component_based));
            buf.extend_from_slice(&reg.version.to_le_bytes());
        }

        // Entities
        buf.extend_from_slice(&(self.java_entities.len() as u32).to_le_bytes());
        for e in &self.java_entities {
            write_str_u16(&mut buf, e);
        }

        // Biomes (deterministic order: synced Java biome registry order first, then sorted extras)
        let mut ordered_biomes: Vec<(&String, &(String, u32))> = Vec::with_capacity(self.biomes_by_name.len());
        let mut emitted_biomes = rustc_hash::FxHashSet::default();
        if mc_data::is_initialized() || mc_data::init_from_env().is_ok() {
            if let Some(reg) = mc_data::synced::ALL
                .iter()
                .find(|r| r.name == "minecraft:worldgen/biome")
            {
                for name in reg.entries {
                    if let Some((k, v)) = self.biomes_by_name.get_key_value(*name) {
                        ordered_biomes.push((k, v));
                        emitted_biomes.insert(k.as_str());
                    }
                }
            }
        }
        let mut extra_biomes: Vec<(&String, &(String, u32))> = self
            .biomes_by_name
            .iter()
            .filter(|(k, _)| !emitted_biomes.contains(k.as_str()))
            .collect();
        extra_biomes.sort_by(|a, b| a.0.cmp(b.0));
        ordered_biomes.extend(extra_biomes);
        buf.extend_from_slice(&(ordered_biomes.len() as u32).to_le_bytes());
        for (java_name, (bedrock_name, bedrock_id)) in ordered_biomes {
            write_str_u16(&mut buf, java_name);
            write_str_u16(&mut buf, bedrock_name);
            buf.extend_from_slice(&bedrock_id.to_le_bytes());
        }

        // Sounds
        buf.extend_from_slice(&(self.sounds.len() as u32).to_le_bytes());
        for (k, v) in &self.sounds {
            write_str_u16(&mut buf, k);
            write_str_u16(&mut buf, v);
        }

        // Particles
        buf.extend_from_slice(&(self.particles.len() as u32).to_le_bytes());
        for (k, v) in &self.particles {
            write_str_u16(&mut buf, k);
            write_str_u16(&mut buf, v);
        }

        // MobEffects
        buf.extend_from_slice(&(self.effects_by_name.len() as u32).to_le_bytes());
        for (java_name, &bedrock_id) in &self.effects_by_name {
            write_str_u16(&mut buf, java_name);
            buf.extend_from_slice(&bedrock_id.to_le_bytes());
        }

        // BlockEntities
        buf.extend_from_slice(&(self.block_entities.len() as u32).to_le_bytes());
        for (k, v) in &self.block_entities {
            write_str_u16(&mut buf, k);
            write_str_u16(&mut buf, v);
        }

        // Raw BDS blobs
        write_blob_u32(&mut buf, &self.biome_definitions_blob);
        write_blob_u32(&mut buf, &self.creative_content_blob);
        write_blob_u32(&mut buf, &self.available_actor_identifiers_blob);

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&buf)?;
        Ok(enc.finish()?)
    }

    /// Build deterministic fallback mappings directly from `mc-data` when `mappings.bin.zlib`
    /// is not present on disk (e.g., unit tests).
    pub fn build_fallback() -> Self {
        let air_runtime_id = bedrock_block_state_hash("minecraft:air", &[]) as u32;
        let water_runtime_id =
            bedrock_block_state_hash("minecraft:water", &[("liquid_depth", Tag::Int(0))]) as u32;
        let stone_runtime_id = bedrock_block_state_hash("minecraft:stone", &[]) as u32;

        let total_states = BlockState::count();
        let mut block_states = vec![(stone_runtime_id, false); total_states];
        for (id, slot) in block_states.iter_mut().enumerate() {
            let bs = BlockState(id as u16);
            if let Some((rid, wl)) = canonical_bedrock_block_override(bs) {
                *slot = (rid, wl);
            } else {
                let java_name = bs.block().name();
                let bedrock_name = map_java_block_name(java_name);
                let rid = bedrock_block_state_hash(bedrock_name, &[]) as u32;
                *slot = (rid, false);
            }
        }

        let total_items = Item::count();
        let mut item_registry = Vec::with_capacity(total_items);
        let mut fallback_by_name: FxHashMap<String, i16> = FxHashMap::default();
        let mut java_items = Vec::with_capacity(total_items);
        for id in 0..total_items {
            let item = Item(id as u16);
            let java_name = item.name();
            let name = map_java_item_name(java_name).to_string();
            let runtime_id = if id == 0 {
                0i16
            } else if let Some(&existing) = fallback_by_name.get(&name) {
                existing
            } else {
                let assigned = id as i16;
                fallback_by_name.insert(name.clone(), assigned);
                item_registry.push(ItemRegistryEntry {
                    name: name.clone(),
                    runtime_id: assigned,
                    component_based: false,
                    version: 2, // ItemEntryVersionNone
                });
                assigned
            };
            let block_runtime_id = if id == 0 || is_bedrock_item_form_block(java_name) {
                0
            } else if Block::from_name(java_name).is_some() {
                bedrock_block_state_hash(map_java_block_name(java_name), &[]) as i32
            } else {
                0
            };
            java_items.push(BedrockItemMapping {
                network_id: runtime_id,
                name,
                block_runtime_id,
                component_based: false,
            });
        }

        let empty_creative_brid = FxHashMap::default();
        let (bedrock_items_by_name, bedrock_id_to_java_name, shield_network_id) =
            build_item_indexes(&item_registry, &java_items, &empty_creative_brid);

        let total_entities = EntityType::count();
        let mut java_entities = Vec::with_capacity(total_entities);
        for id in 0..total_entities {
            let et = EntityType(id as u16);
            java_entities.push(map_java_entity_name(et.name()).to_string());
        }

        let mut block_entities = FxHashMap::default();
        for (j, b) in [
            ("minecraft:sign", "Sign"),
            ("minecraft:hanging_sign", "HangingSign"),
            ("minecraft:chest", "Chest"),
            ("minecraft:trapped_chest", "Chest"),
            ("minecraft:ender_chest", "EnderChest"),
            ("minecraft:barrel", "Barrel"),
            ("minecraft:shulker_box", "ShulkerBox"),
            ("minecraft:furnace", "Furnace"),
            ("minecraft:blast_furnace", "BlastFurnace"),
            ("minecraft:smoker", "Smoker"),
            ("minecraft:banner", "Banner"),
            ("minecraft:skull", "Skull"),
            ("minecraft:mob_spawner", "MobSpawner"),
            ("minecraft:campfire", "Campfire"),
            ("minecraft:enchanting_table", "EnchantTable"),
            ("minecraft:beacon", "Beacon"),
            ("minecraft:bed", "Bed"),
            ("minecraft:lectern", "Lectern"),
            ("minecraft:jukebox", "Jukebox"),
        ] {
            block_entities.insert(j.to_string(), b.to_string());
        }

        let mut java_biomes = Vec::new();
        let mut biomes_by_name = FxHashMap::default();
        if let Some(reg) = mc_data::synced::ALL
            .iter()
            .find(|r| r.name == "minecraft:worldgen/biome")
        {
            java_biomes.reserve(reg.entries.len());
            for name in reg.entries {
                let bid = java_biome_to_bedrock(name);
                java_biomes.push(bid);
                biomes_by_name.insert((*name).to_string(), ((*name).to_string(), bid));
            }
        }

        Self {
            bedrock_protocol: crate::proto::codec::PROTOCOL_2225,
            bedrock_version: "1.26.66".to_string(),
            java_protocol: mc_data::PROTOCOL_VERSION,
            loaded_from_archive: false,
            block_states,
            air_runtime_id,
            water_runtime_id,
            stone_runtime_id,
            item_registry,
            java_items,
            java_entities,
            java_biomes,
            biomes_by_name,
            sounds: FxHashMap::default(),
            particles: FxHashMap::default(),
            effects: Vec::new(),
            effects_by_name: FxHashMap::default(),
            block_entities,
            biome_definitions_blob: Vec::new(),
            creative_content_blob: Vec::new(),
            available_actor_identifiers_blob: Vec::new(),
            bedrock_items_by_name,
            bedrock_id_to_java_name,
            creative_items_by_net_id: FxHashMap::default(),
            shield_network_id,
        }
    }

    /// O(1) lookup: Java 26.3 global block-state ID -> `(bedrock_runtime_id, is_waterlogged)`.
    #[inline]
    pub fn java_block_state_to_bedrock_full(&self, java_state_id: i32) -> (u32, bool) {
        self.block_states
            .get(java_state_id as usize)
            .copied()
            .unwrap_or((self.stone_runtime_id, false))
    }

    /// O(1) lookup: Java 26.3 global block-state ID -> Bedrock FNV-1a runtime ID.
    #[inline]
    pub fn java_block_state_to_bedrock(&self, java_state_id: i32) -> u32 {
        self.java_block_state_to_bedrock_full(java_state_id).0
    }

    /// O(1) lookup: Java 26.3 item ID -> Bedrock network item ID (`i32`).
    #[inline]
    pub fn java_item_to_bedrock(&self, java_item_id: i32) -> i32 {
        self.java_items
            .get(java_item_id as usize)
            .map_or(0, |m| i32::from(m.network_id))
    }

    /// O(1) lookup: Java 26.3 item ID -> full [`BedrockItemMapping`].
    #[inline]
    pub fn java_item_entry(&self, java_item_id: i32) -> Option<&BedrockItemMapping> {
        self.java_items.get(java_item_id as usize)
    }

    /// O(1) lookup: Bedrock item identifier (e.g. `"minecraft:crafting_table"`) ->
    /// `(network_id, block_runtime_id)`.
    #[inline]
    pub fn bedrock_item_by_name(&self, name: &str) -> Option<(i16, i32)> {
        self.bedrock_items_by_name.get(name).copied()
    }

    /// O(1) reverse lookup: Bedrock item `network_id` -> canonical Java 26.3 item name.
    #[inline]
    pub fn java_item_name_by_bedrock_id(&self, network_id: i16) -> Option<&str> {
        self.bedrock_id_to_java_name
            .get(&network_id)
            .map(String::as_str)
    }

    /// O(1) lookup: BDS `CreativeItemNetworkID` -> `(network_id, count, metadata, block_runtime_id)`.
    #[inline]
    pub fn creative_item_by_net_id(&self, creative_net_id: u32) -> Option<(i16, u16, u32, i32)> {
        self.creative_items_by_net_id.get(&creative_net_id).copied()
    }

    /// Cached Bedrock `network_id` for `minecraft:shield` (`0` if absent).
    #[inline]
    pub fn shield_network_id(&self) -> i32 {
        self.shield_network_id
    }

    /// O(1) lookup: Java 26.3 entity type ID -> Bedrock actor identifier string.
    #[inline]
    pub fn java_entity_to_bedrock(&self, java_entity_type: i32) -> &str {
        self.java_entities
            .get(java_entity_type as usize)
            .map(String::as_str)
            .unwrap_or("minecraft:pig")
    }

    /// O(1) lookup: Java biome numeric ID -> Bedrock biome ID.
    #[inline]
    pub fn java_biome_id_to_bedrock(&self, java_biome_id: u32) -> u32 {
        self.java_biomes
            .get(java_biome_id as usize)
            .copied()
            .unwrap_or(1)
    }

    /// Lookup Java biome registry name -> Bedrock biome ID.
    #[inline]
    pub fn java_biome_name_to_bedrock(&self, java_name: &str) -> u32 {
        self.biomes_by_name
            .get(java_name)
            .map(|&(_, id)| id)
            .unwrap_or_else(|| java_biome_to_bedrock(java_name))
    }

    /// Lookup Java mob effect registry name -> Bedrock effect ID.
    #[inline]
    pub fn java_effect_name_to_bedrock(&self, java_name: &str) -> Option<u32> {
        self.effects_by_name.get(java_name).copied()
    }

    /// Lookup Java sound identifier -> Bedrock sound identifier.
    #[inline]
    pub fn java_sound_to_bedrock<'a>(&'a self, java_sound: &'a str) -> &'a str {
        if let Some(s) = self.sounds.get(java_sound) {
            return s.as_str();
        }
        let bare = java_sound.strip_prefix("minecraft:").unwrap_or(java_sound);
        if let Some(s) = self.sounds.get(bare) {
            return s.as_str();
        }
        match bare {
            "entity.generic.explode" => "random.explode",
            "entity.creeper.primed" => "random.fuse",
            "entity.creeper.hurt" => "mob.creeper.say",
            "entity.creeper.death" => "mob.creeper.death",
            "entity.item.pickup" => "random.pop",
            "entity.experience_orb.pickup" => "random.orb",
            "entity.player.hurt"
            | "entity.player.hurt_drown"
            | "entity.player.hurt_on_fire"
            | "entity.player.hurt_freeze"
            | "entity.player.death" => "damage.hit",
            "entity.player.levelup" => "random.levelup",
            "entity.chicken.ambient" => "mob.chicken.say",
            "entity.chicken.hurt" => "mob.chicken.hurt",
            "entity.chicken.step" => "mob.chicken.step",
            "entity.zombie.ambient" => "mob.zombie.say",
            "entity.zombie.hurt" => "mob.zombie.hurt",
            "entity.zombie.death" => "mob.zombie.death",
            "entity.skeleton.ambient" => "mob.skeleton.say",
            "entity.skeleton.hurt" => "mob.skeleton.hurt",
            "entity.skeleton.death" => "mob.skeleton.death",
            "entity.spider.ambient" => "mob.spider.say",
            "entity.spider.death" => "mob.spider.death",
            "entity.sheep.ambient" => "mob.sheep.say",
            "entity.cow.ambient" => "mob.cow.say",
            "entity.pig.ambient" => "mob.pig.say",
            "block.grass.break" | "block.azalea_leaves.break" | "block.cherry_leaves.break" => "dig.grass",
            "block.wood.break" => "dig.wood",
            "block.stone.break" => "dig.stone",
            "block.gravel.break" | "block.rooted_dirt.break" => "dig.gravel",
            "block.sand.break" => "dig.sand",
            "block.snow.break" => "dig.snow",
            "block.glass.break" => "random.glass",
            "block.chest.open" => "random.chestopen",
            "block.chest.close" => "random.chestclosed",
            _ => java_sound,
        }
    }

    /// Lookup Java particle identifier -> Bedrock particle identifier.
    #[inline]
    pub fn java_particle_to_bedrock<'a>(&'a self, java_particle: &'a str) -> &'a str {
        self.particles
            .get(java_particle)
            .map(String::as_str)
            .unwrap_or(java_particle)
    }

    /// Lookup Java `MobEffect` ID -> Bedrock effect ID (1-based).
    #[inline]
    pub fn java_effect_to_bedrock(&self, java_effect_id: i32) -> i32 {
        self.effects
            .get(java_effect_id as usize)
            .copied()
            .unwrap_or(java_effect_id + 1)
    }

    /// Lookup Java block entity identifier -> Bedrock block entity ID string.
    #[inline]
    pub fn java_block_entity_to_bedrock(&self, java_be: &str) -> Option<&str> {
        self.block_entities.get(java_be).map(String::as_str)
    }
}

// ============================================================================
// Binary Archive Helpers
// ============================================================================

fn read_exact_slice<'a>(cur: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    if cur.len() < len {
        bail!("unexpected EOF in Bedrock mappings archive");
    }
    let (head, tail) = cur.split_at(len);
    *cur = tail;
    Ok(head)
}

fn read_u8(cur: &mut &[u8]) -> Result<u8> {
    Ok(read_exact_slice(cur, 1)?[0])
}

fn read_i16_le(cur: &mut &[u8]) -> Result<i16> {
    let b = read_exact_slice(cur, 2)?;
    Ok(i16::from_le_bytes([b[0], b[1]]))
}

fn read_u16_le(cur: &mut &[u8]) -> Result<u16> {
    let b = read_exact_slice(cur, 2)?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn read_i32_le(cur: &mut &[u8]) -> Result<i32> {
    let b = read_exact_slice(cur, 4)?;
    Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u32_le(cur: &mut &[u8]) -> Result<u32> {
    let b = read_exact_slice(cur, 4)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_str_u16(cur: &mut &[u8]) -> Result<String> {
    let len = read_u16_le(cur)? as usize;
    let raw = read_exact_slice(cur, len)?;
    std::str::from_utf8(raw)
        .map(str::to_owned)
        .map_err(|_| anyhow!("invalid UTF-8 string in Bedrock mappings archive"))
}

fn read_blob_u32(cur: &mut &[u8]) -> Result<Vec<u8>> {
    let len = read_u32_le(cur)? as usize;
    if len > 16 * 1024 * 1024 {
        bail!("Bedrock mappings blob length {len} exceeds 16 MiB cap");
    }
    Ok(read_exact_slice(cur, len)?.to_vec())
}

fn write_str_u16(buf: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    buf.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
    buf.extend_from_slice(bytes);
}

fn write_blob_u32(buf: &mut Vec<u8>, blob: &[u8]) {
    buf.extend_from_slice(&(blob.len() as u32).to_le_bytes());
    buf.extend_from_slice(blob);
}

// ============================================================================
// CreativeContent Parsing & O(1) Item Indexes
// ============================================================================

/// Parse a raw BDS `1.26.66+` (`2225`) `CreativeContent` packet body into:
/// - `creative_items_by_net_id`: `CreativeItemNetworkID -> (network_id, count, metadata, block_runtime_id)`
/// - `creative_brid_by_nid`: `network_id -> canonical BDS block_runtime_id` (preferring `metadata == 0`)
///
/// Returns `None` gracefully if the blob is empty or malformed (e.g. synthetic test blobs).
fn parse_creative_content_blob(
    blob: &[u8],
) -> Option<(
    FxHashMap<u32, (i16, u16, u32, i32)>,
    FxHashMap<i16, i32>,
)> {
    if blob.len() < 2 {
        return None;
    }
    let mut r = BedrockReader::new(blob);
    let group_count = r.read_var_u32().ok()? as usize;
    if group_count > 16_384 {
        return None;
    }
    for _ in 0..group_count {
        let _category = r.read_u8().ok()?;
        let _name = r.read_bytes(4096).ok()?;
        // CreativeGroup.Icon (protocol.ItemStack — always reads all 5 fields in 2225)
        let _nid = r.read_var_i32().ok()?;
        let _count = r.read_u16_le().ok()?;
        let _meta = r.read_var_u32().ok()?;
        let _brid = r.read_var_i32().ok()?;
        let _extra = r.read_bytes(65_536).ok()?;
    }

    let item_count = r.read_var_u32().ok()? as usize;
    if item_count > 65_536 {
        return None;
    }
    let mut by_creative_net_id: FxHashMap<u32, (i16, u16, u32, i32)> =
        FxHashMap::with_capacity_and_hasher(item_count, Default::default());
    let mut brid_by_nid: FxHashMap<i16, (u32, i32)> =
        FxHashMap::with_capacity_and_hasher(item_count, Default::default());

    for _ in 0..item_count {
        let creative_net_id = r.read_var_u32().ok()?;
        let network_id = r.read_var_i32().ok()? as i16;
        let count = r.read_u16_le().ok()?;
        let metadata = r.read_var_u32().ok()?;
        let block_runtime_id = r.read_var_i32().ok()?;
        let _extra = r.read_bytes(65_536).ok()?;
        let _group_index = r.read_var_u32().ok()?;

        by_creative_net_id.insert(
            creative_net_id,
            (network_id, count, metadata, block_runtime_id),
        );
        // Prefer metadata == 0 when a single network_id has multiple creative variants.
        match brid_by_nid.get_mut(&network_id) {
            None => {
                brid_by_nid.insert(network_id, (metadata, block_runtime_id));
            }
            Some((prev_meta, prev_brid)) if *prev_meta != 0 && metadata == 0 => {
                *prev_meta = 0;
                *prev_brid = block_runtime_id;
            }
            _ => {}
        }
    }

    let canonical_brid: FxHashMap<i16, i32> = brid_by_nid
        .into_iter()
        .map(|(nid, (_, brid))| (nid, brid))
        .collect();
    Some((by_creative_net_id, canonical_brid))
}

/// Overlay canonical BDS `block_runtime_id`s from `CreativeContent` onto `java_items`
/// and repair known historical Java->Bedrock item name mismatches on older archives
/// (`nether_brick`, `stone_stairs`, `straw_bed`, `*_sign`).
fn overlay_creative_and_repair_items(
    java_items: &mut [BedrockItemMapping],
    item_registry: &[ItemRegistryEntry],
    creative_brid_by_nid: &FxHashMap<i16, i32>,
) {
    let mc_data_ready = mc_data::is_initialized() || mc_data::init_from_env().is_ok();
    let reg_by_name: FxHashMap<&str, &ItemRegistryEntry> = item_registry
        .iter()
        .map(|e| (e.name.as_str(), e))
        .collect();

    let item_count = if mc_data_ready { Item::count() } else { 0 };
    for (idx, ji) in java_items.iter_mut().enumerate() {
        if idx == 0 {
            ji.network_id = 0;
            ji.block_runtime_id = 0;
            continue;
        }
        if mc_data_ready && idx < item_count {
            let jname = Item(idx as u16).name();
            let repair_target: Option<&str> = match jname {
                "minecraft:nether_brick" if ji.name == "minecraft:nether_brick" => {
                    Some("minecraft:netherbrick")
                }
                "minecraft:stone_stairs" if ji.name == "minecraft:stone_stairs" => {
                    Some("minecraft:normal_stone_stairs")
                }
                "minecraft:straw_bed" if ji.name == "minecraft:bed" => {
                    Some("minecraft:straw_bed")
                }
                "minecraft:ice_ball" if ji.name != "minecraft:snowball" => {
                    Some("minecraft:snowball")
                }
                "minecraft:snow_bricks" => Some("minecraft:snow"),
                "minecraft:snow_brick_slab" => Some("minecraft:quartz_slab"),
                "minecraft:snow_brick_stairs" => Some("minecraft:quartz_stairs"),
                "minecraft:snow_brick_wall" => Some("minecraft:diorite_wall"),
                "minecraft:packed_ice_bricks" | "minecraft:chiseled_packed_ice" => {
                    Some("minecraft:packed_ice")
                }
                "minecraft:packed_ice_brick_slab" => Some("minecraft:prismarine_brick_slab"),
                "minecraft:packed_ice_brick_stairs" => Some("minecraft:prismarine_bricks_stairs"),
                "minecraft:packed_ice_brick_wall" => Some("minecraft:prismarine_wall"),
                "minecraft:brittle_ice" => Some("minecraft:frosted_ice"),
                "minecraft:ice_crystal" => Some("minecraft:amethyst_cluster"),
                "minecraft:icicle" => Some("minecraft:pointed_dripstone"),
                "minecraft:calcite_pillar" => Some("minecraft:quartz_pillar"),
                "minecraft:calcite_slab" => Some("minecraft:diorite_slab"),
                "minecraft:calcite_stairs" => Some("minecraft:diorite_stairs"),
                "minecraft:calcite_wall"
                | "minecraft:polished_calcite_wall"
                | "minecraft:polished_calcite_brick_wall" => Some("minecraft:diorite_wall"),
                "minecraft:polished_calcite" | "minecraft:polished_calcite_bricks" => {
                    Some("minecraft:calcite")
                }
                "minecraft:polished_calcite_slab" | "minecraft:polished_calcite_brick_slab" => {
                    Some("minecraft:polished_diorite_slab")
                }
                "minecraft:polished_calcite_stairs"
                | "minecraft:polished_calcite_brick_stairs" => {
                    Some("minecraft:polished_diorite_stairs")
                }
                "minecraft:chiseled_soulshale" => Some("minecraft:soul_soil"),
                other
                    if other.ends_with("_sign")
                        && !other.ends_with("_hanging_sign")
                        && (ji.name == "minecraft:standing_sign"
                            || ji.name.ends_with("_standing_sign")) =>
                {
                    Some(other)
                }
                _ => None,
            };
            if let Some(target_name) = repair_target
                && let Some(reg) = reg_by_name.get(target_name)
            {
                ji.network_id = reg.runtime_id;
                ji.component_based = reg.component_based;
                ji.name = reg.name.clone();
            } else if let Some(reg) = reg_by_name.get(ji.name.as_str())
                && ji.network_id != reg.runtime_id
            {
                ji.network_id = reg.runtime_id;
                ji.component_based = reg.component_based;
            }
        }
        if let Some(&canonical_brid) = creative_brid_by_nid.get(&ji.network_id) {
            ji.block_runtime_id = canonical_brid;
        }
    }
}

/// Build O(1) Bedrock item lookup tables from `item_registry`, `java_items`, and
/// parsed `CreativeContent` canonical `block_runtime_id`s.
fn build_item_indexes(
    item_registry: &[ItemRegistryEntry],
    java_items: &[BedrockItemMapping],
    creative_brid_by_nid: &FxHashMap<i16, i32>,
) -> (FxHashMap<String, (i16, i32)>, FxHashMap<i16, String>, i32) {
    let mut by_name: FxHashMap<String, (i16, i32)> =
        FxHashMap::with_capacity_and_hasher(item_registry.len(), Default::default());
    for entry in item_registry {
        let brid = creative_brid_by_nid
            .get(&entry.runtime_id)
            .copied()
            .unwrap_or(0);
        by_name.insert(entry.name.clone(), (entry.runtime_id, brid));
    }
    // Fill non-creative block items (barrier, command_block, structure_block, fallback mode)
    // from `java_items` when `creative_content` had no entry for them.
    // Never insert unmapped Java items that are absent from a populated `item_registry`
    // (otherwise Bedrock receives recipes referencing unknown item names, decoding their
    // ingredients as empty and displaying a phantom `1x Stone` crafting output!).
    let registry_populated = !item_registry.is_empty();
    for ji in java_items {
        if ji.network_id == 0 {
            continue;
        }
        if let Some(slot) = by_name.get_mut(&ji.name) {
            if slot.1 == 0 && ji.block_runtime_id != 0 && !creative_brid_by_nid.contains_key(&ji.network_id) {
                slot.1 = ji.block_runtime_id;
            }
        } else if !registry_populated {
            by_name.insert(ji.name.clone(), (ji.network_id, ji.block_runtime_id));
        }
    }

    let mut id_to_java: FxHashMap<i16, String> =
        FxHashMap::with_capacity_and_hasher(java_items.len(), Default::default());
    let mc_data_ready = mc_data::is_initialized() || mc_data::init_from_env().is_ok();
    if mc_data_ready {
        let item_count = Item::count();
        for (idx, ji) in java_items.iter().enumerate().take(item_count) {
            if idx == 0 || ji.network_id == 0 {
                continue;
            }
            // Skip fallback Java items that are not registered under `ji.name` in BDS `ItemRegistry`
            // (e.g. newer Java items that defaulted to `network_id = 1` stone in an older archive)
            // so they never hijack reverse lookups like `1 -> "minecraft:stone"`.
            if registry_populated
                && by_name
                    .get(&ji.name)
                    .is_none_or(|&(reg_nid, _)| reg_nid != ji.network_id)
            {
                continue;
            }
            let jname = Item(idx as u16).name();
            let prefer_new = match id_to_java.get(&ji.network_id) {
                None => true,
                Some(prev) => {
                    (jname == ji.name && prev.as_str() != ji.name)
                        || (ji.name == "minecraft:bed" && jname == "minecraft:white_bed")
                        || (ji.name == "minecraft:banner" && jname == "minecraft:white_banner")
                }
            };
            if prefer_new {
                id_to_java.insert(ji.network_id, jname.to_owned());
            }
        }
    }
    for entry in item_registry {
        id_to_java
            .entry(entry.runtime_id)
            .or_insert_with(|| entry.name.clone());
    }

    let shield_network_id = by_name
        .get("minecraft:shield")
        .map_or(0, |&(nid, _)| i32::from(nid));

    (by_name, id_to_java, shield_network_id)
}

/// Returns `true` for Java blocks whose Bedrock inventory representation is an item
/// (`block_runtime_id == 0`), used by deterministic fallback construction when no BDS
/// `CreativeContent` blob is loaded.
fn is_bedrock_item_form_block(java_name: &str) -> bool {
    let short = java_name.strip_prefix("minecraft:").unwrap_or(java_name);
    short.ends_with("_door")
        || short.ends_with("_bed")
        || (short.ends_with("_sign") && !short.ends_with("_hanging_sign"))
        || short.ends_with("_banner")
        || matches!(
            short,
            "air"
                | "hopper"
                | "repeater"
                | "comparator"
                | "cauldron"
                | "brewing_stand"
                | "cake"
                | "sugar_cane"
                | "kelp"
                | "flower_pot"
                | "campfire"
                | "soul_campfire"
                | "chain"
                | "iron_chain"
                | "nether_sprouts"
                | "item_frame"
                | "glow_item_frame"
        )
}

/// Return Bedrock item metadata/aux value for Java items that share a single Bedrock item ID
/// distinguished by color aux value (colored `*_bed` except `straw_bed`: `0..=15`;
/// colored `*_banner`: `15..=0`).
pub fn bedrock_item_color_meta(java_item_name: &str) -> Option<u32> {
    let short = java_item_name
        .strip_prefix("minecraft:")
        .unwrap_or(java_item_name);
    if short == "straw_bed" {
        return None;
    }
    if let Some(color) = short.strip_suffix("_bed") {
        return bedrock_wool_color_index(color);
    }
    if let Some(color) = short.strip_suffix("_banner") {
        return bedrock_wool_color_index(color).map(|idx| 15 - idx);
    }
    None
}

fn bedrock_wool_color_index(color: &str) -> Option<u32> {
    match color {
        "white" => Some(0),
        "orange" => Some(1),
        "magenta" => Some(2),
        "light_blue" => Some(3),
        "yellow" => Some(4),
        "lime" => Some(5),
        "pink" => Some(6),
        "gray" => Some(7),
        "light_gray" => Some(8),
        "cyan" => Some(9),
        "purple" => Some(10),
        "blue" => Some(11),
        "brown" => Some(12),
        "green" => Some(13),
        "red" => Some(14),
        "black" => Some(15),
        _ => None,
    }
}

// ============================================================================
// Name / Biome / Text Conversion Helpers
// ============================================================================

/// Normalize Java 26.3 block registry names where Bedrock uses a different identifier.
pub fn map_java_block_name(java: &str) -> &str {
    match java {
        "minecraft:cave_air" | "minecraft:void_air" => "minecraft:air",
        "minecraft:snow_block" => "minecraft:snow",
        "minecraft:snow" => "minecraft:snow_layer",
        "minecraft:terracotta" => "minecraft:hardened_clay",
        "minecraft:nether_bricks" => "minecraft:nether_brick",
        "minecraft:bricks" => "minecraft:brick_block",
        "minecraft:cobweb" => "minecraft:web",
        "minecraft:note_block" => "minecraft:noteblock",
        "minecraft:spawner" => "minecraft:mob_spawner",
        "minecraft:end_stone_bricks" => "minecraft:end_bricks",
        "minecraft:cobblestone_stairs" => "minecraft:stone_stairs",
        "minecraft:stone_stairs" => "minecraft:normal_stone_stairs",
        "minecraft:stone_slab" => "minecraft:normal_stone_slab",
        "minecraft:oak_door" => "minecraft:wooden_door",
        "minecraft:oak_button" => "minecraft:wooden_button",
        "minecraft:oak_pressure_plate" => "minecraft:wooden_pressure_plate",
        "minecraft:oak_trapdoor" => "minecraft:trapdoor",
        "minecraft:oak_fence_gate" => "minecraft:fence_gate",
        "minecraft:stonecutter" => "minecraft:stonecutter_block",
        "minecraft:shulker_box" => "minecraft:undyed_shulker_box",
        "minecraft:magma_block" => "minecraft:magma",
        "minecraft:red_nether_bricks" => "minecraft:red_nether_brick",
        "minecraft:slime_block" => "minecraft:slime",
        "minecraft:jack_o_lantern" => "minecraft:lit_pumpkin",
        "minecraft:melon" => "minecraft:melon_block",
        "minecraft:lily_pad" => "minecraft:waterlily",
        "minecraft:sugar_cane" => "minecraft:reeds",
        "minecraft:dead_bush" => "minecraft:deadbush",
        "minecraft:tall_grass" => "minecraft:tallgrass",
        "minecraft:poppy" => "minecraft:red_flower",
        "minecraft:dandelion" => "minecraft:yellow_flower",
        "minecraft:piston_head" => "minecraft:piston_arm_collision",
        "minecraft:moving_piston" => "minecraft:moving_block",
        "minecraft:light" => "minecraft:light_block_15",
        "minecraft:powered_rail" => "minecraft:golden_rail",
        "minecraft:nether_quartz_ore" => "minecraft:quartz_ore",
        "minecraft:repeater" => "minecraft:unpowered_repeater",
        "minecraft:comparator" => "minecraft:unpowered_comparator",
        "minecraft:waxed_copper_block" => "minecraft:waxed_copper",
        "minecraft:infested_stone" => "minecraft:monster_egg",
        "minecraft:petrified_oak_slab" => "minecraft:oak_slab",
        "minecraft:tripwire" => "minecraft:trip_wire",
        "minecraft:wall_torch" => "minecraft:torch",
        "minecraft:soul_wall_torch" => "minecraft:soul_torch",
        "minecraft:redstone_wall_torch" => "minecraft:redstone_torch",
        "minecraft:copper_wall_torch" => "minecraft:copper_torch",
        // Java 26.4 blocks -> shape-preserving BDS 1.26.66 equivalents.
        "minecraft:snow_bricks" => "minecraft:snow",
        "minecraft:snow_brick_slab" => "minecraft:quartz_slab",
        "minecraft:snow_brick_stairs" => "minecraft:quartz_stairs",
        "minecraft:snow_brick_wall" => "minecraft:diorite_wall",
        "minecraft:packed_ice_bricks" | "minecraft:chiseled_packed_ice" => "minecraft:packed_ice",
        "minecraft:packed_ice_brick_slab" => "minecraft:prismarine_brick_slab",
        "minecraft:packed_ice_brick_stairs" => "minecraft:prismarine_bricks_stairs",
        "minecraft:packed_ice_brick_wall" => "minecraft:prismarine_wall",
        "minecraft:brittle_ice" => "minecraft:frosted_ice",
        "minecraft:ice_crystal" => "minecraft:amethyst_cluster",
        "minecraft:icicle" => "minecraft:pointed_dripstone",
        "minecraft:calcite_pillar" => "minecraft:quartz_pillar",
        "minecraft:calcite_slab" => "minecraft:diorite_slab",
        "minecraft:calcite_stairs" => "minecraft:diorite_stairs",
        "minecraft:calcite_wall"
        | "minecraft:polished_calcite_wall"
        | "minecraft:polished_calcite_brick_wall" => "minecraft:diorite_wall",
        "minecraft:polished_calcite" | "minecraft:polished_calcite_bricks" => "minecraft:calcite",
        "minecraft:polished_calcite_slab" | "minecraft:polished_calcite_brick_slab" => {
            "minecraft:polished_diorite_slab"
        }
        "minecraft:polished_calcite_stairs" | "minecraft:polished_calcite_brick_stairs" => {
            "minecraft:polished_diorite_stairs"
        }
        "minecraft:chiseled_soulshale" => "minecraft:soul_soil",
        s if s.starts_with("minecraft:potted_") => "minecraft:flower_pot",
        other => other,
    }
}

/// Normalize Java 26.3 item names to Bedrock item identifiers.
pub fn map_java_item_name(java: &str) -> &str {
    match java {
        "minecraft:nether_brick" => "minecraft:netherbrick",
        "minecraft:stone_stairs" => "minecraft:normal_stone_stairs",
        "minecraft:straw_bed" => "minecraft:straw_bed",
        "minecraft:oak_boat" => "minecraft:oak_boat",
        "minecraft:totem_of_undying" => "minecraft:totem_of_undying",
        "minecraft:ice_ball" => "minecraft:snowball",
        other if other.ends_with("_bed") => "minecraft:bed",
        other if other.ends_with("_banner") => "minecraft:banner",
        other => map_java_block_name(other),
    }
}

/// Normalize Java 26.3 entity type names to Bedrock actor identifiers.
///
/// Maps Java-only / renamed entity identifiers to their Bedrock equivalents and
/// passes matching `minecraft:*` identifiers through directly.
pub fn map_java_entity_name(java: &str) -> &str {
    match java {
        "minecraft:experience_orb" => "minecraft:xp_orb",
        "minecraft:experience_bottle" => "minecraft:xp_bottle",
        "minecraft:eye_of_ender" => "minecraft:eye_of_ender_signal",
        "minecraft:firework_rocket" => "minecraft:fireworks_rocket",
        "minecraft:fishing_bobber" => "minecraft:fishing_hook",
        "minecraft:item_frame" => "minecraft:frame",
        "minecraft:glow_item_frame" => "minecraft:glow_frame",
        "minecraft:potion" | "minecraft:splash_potion" => "minecraft:splash_potion",
        "minecraft:lingering_potion" => "minecraft:lingering_potion",
        "minecraft:spectral_arrow" => "minecraft:arrow",
        "minecraft:end_crystal" => "minecraft:ender_crystal",
        "minecraft:zombified_piglin" => "minecraft:zombie_pigman",
        "minecraft:villager" => "minecraft:villager_v2",
        "minecraft:zombie_villager" => "minecraft:zombie_villager_v2",
        "minecraft:evoker" => "minecraft:evocation_illager",
        "minecraft:evoker_fangs" => "minecraft:evocation_fang",
        "minecraft:trident" => "minecraft:thrown_trident",
        "minecraft:wind_charge" => "minecraft:wind_charge_projectile",
        "minecraft:breeze_wind_charge" => "minecraft:breeze_wind_charge_projectile",
        "minecraft:spawner_minecart" | "minecraft:furnace_minecart" => "minecraft:minecart",
        "minecraft:oak_boat"
        | "minecraft:spruce_boat"
        | "minecraft:birch_boat"
        | "minecraft:jungle_boat"
        | "minecraft:acacia_boat"
        | "minecraft:dark_oak_boat"
        | "minecraft:mangrove_boat"
        | "minecraft:cherry_boat"
        | "minecraft:pale_oak_boat"
        | "minecraft:bamboo_raft" => "minecraft:boat",
        "minecraft:oak_chest_boat"
        | "minecraft:spruce_chest_boat"
        | "minecraft:birch_chest_boat"
        | "minecraft:jungle_chest_boat"
        | "minecraft:acacia_chest_boat"
        | "minecraft:dark_oak_chest_boat"
        | "minecraft:mangrove_chest_boat"
        | "minecraft:cherry_chest_boat"
        | "minecraft:pale_oak_chest_boat"
        | "minecraft:bamboo_chest_raft" => "minecraft:chest_boat",
        "minecraft:giant" => "minecraft:zombie",
        "minecraft:illusioner" => "minecraft:evocation_illager",
        "minecraft:block_display"
        | "minecraft:item_display"
        | "minecraft:text_display"
        | "minecraft:interaction"
        | "minecraft:marker" => "minecraft:armor_stand",
        "minecraft:ominous_item_spawner" => "minecraft:item",
        "minecraft:frostbite" => "minecraft:stray",
        "minecraft:ice_ball" => "minecraft:snowball",
        other => other,
    }
}

/// Map Java dimension identifier (`minecraft:overworld`, `minecraft:the_nether`, `minecraft:the_end`)
/// to Bedrock dimension ID (`0`, `1`, `2`).
pub fn java_dimension_to_bedrock(dim: &str) -> i32 {
    match dim {
        "minecraft:the_nether" => 1,
        "minecraft:the_end" => 2,
        _ => 0,
    }
}

/// Map Java biome registry name to Bedrock legacy integer biome ID.
pub fn java_biome_to_bedrock(name: &str) -> u32 {
    match name {
        "minecraft:ocean" => 0,
        "minecraft:plains" => 1,
        "minecraft:desert" => 2,
        "minecraft:windswept_hills" => 3,
        "minecraft:forest" => 4,
        "minecraft:taiga" => 5,
        "minecraft:swamp" => 6,
        "minecraft:river" => 7,
        "minecraft:nether_wastes" => 8,
        "minecraft:the_end" => 9,
        "minecraft:snowy_plains" => 12,
        "minecraft:beach" => 16,
        "minecraft:jungle" => 21,
        "minecraft:birch_forest" => 27,
        "minecraft:dark_forest" => 29,
        "minecraft:savanna" => 35,
        "minecraft:badlands" => 37,
        "minecraft:ice_spikes" | "minecraft:ice_caves" => 140,
        "minecraft:meadow" => 186,
        _ => 1,
    }
}

/// Convert a Java 26.3 `mc_protocol::text::Text` into Bedrock legacy `§` text,
/// resolving `Translatable` components against runtime-loaded `mc_data::lang::en_us`
/// with `%s` / `%1$s` / `%%` placeholder substitution (falling back cleanly to
/// `fallback` or the raw key if lang data is unavailable).
pub fn java_text_to_bedrock_legacy(text: &Text) -> String {
    let mut out = String::new();
    render_text_component(text, &mut out, "", 0);
    out
}

fn push_style_codes(style: &Style, buf: &mut String) {
    if let Some(color) = style.color
        && let Some(code) = text_color_to_legacy(color)
    {
        buf.push('§');
        buf.push(code);
    }
    if style.bold == Some(true) {
        buf.push_str("§l");
    }
    if style.italic == Some(true) {
        buf.push_str("§o");
    }
    if style.underlined == Some(true) {
        buf.push_str("§n");
    }
    if style.strikethrough == Some(true) {
        buf.push_str("§m");
    }
    if style.obfuscated == Some(true) {
        buf.push_str("§k");
    }
}

fn text_color_to_legacy(color: TextColor) -> Option<char> {
    match color {
        TextColor::Named(name, _) => color_name_to_legacy(name),
        TextColor::Rgb(rgb) => nearest_legacy_rgb(
            ((rgb >> 16) & 0xFF) as i32,
            ((rgb >> 8) & 0xFF) as i32,
            (rgb & 0xFF) as i32,
        ),
    }
}

fn lookup_lang_template(key: &str) -> Option<&'static str> {
    if mc_data::is_initialized() || mc_data::init_from_env().is_ok() {
        mc_data::lang::en_us(key)
    } else {
        None
    }
}

fn render_text_component(text: &Text, out: &mut String, inherited_style: &str, depth: usize) {
    if depth > 32 {
        return;
    }
    let mut own_style = String::new();
    push_style_codes(&text.style, &mut own_style);
    out.push_str(&own_style);

    let effective_style = if own_style.is_empty() {
        inherited_style.to_owned()
    } else {
        format!("{inherited_style}{own_style}")
    };

    match &text.content {
        TextContent::Text(s) => out.push_str(s),
        TextContent::Translatable {
            key,
            fallback,
            args,
        } => {
            let template = lookup_lang_template(key)
                .or(fallback.as_deref())
                .unwrap_or(key.as_str());
            let rendered_args: Vec<String> = args
                .iter()
                .map(|arg| render_text_arg(arg, &effective_style, depth + 1))
                .collect();
            format_legacy_translation(template, &rendered_args, &effective_style, out);
        }
        TextContent::Keybind(k) => out.push_str(k),
        TextContent::Score { value: Some(v), .. } => out.push_str(v),
        TextContent::ObjectSprite {
            fallback: Some(fb), ..
        }
        | TextContent::ObjectPlayer {
            fallback: Some(fb), ..
        } => render_text_component(fb, out, &effective_style, depth + 1),
        TextContent::Raw(c) => render_nbt_text(&Tag::Compound(c.clone()), out, depth + 1),
        _ => {}
    }

    for sibling in &text.extra {
        render_text_component(sibling, out, &effective_style, depth + 1);
    }
}

fn render_text_arg(arg: &TextArg, inherited_style: &str, depth: usize) -> String {
    match arg {
        TextArg::Component(t) => {
            let mut s = String::new();
            render_text_component(t, &mut s, inherited_style, depth);
            s
        }
        TextArg::Primitive(tag) => match tag {
            Tag::String(s) => s.clone(),
            Tag::Byte(v) => v.to_string(),
            Tag::Short(v) => v.to_string(),
            Tag::Int(v) => v.to_string(),
            Tag::Long(v) => v.to_string(),
            Tag::Float(v) => v.to_string(),
            Tag::Double(v) => v.to_string(),
            _ => String::new(),
        },
    }
}

fn format_legacy_translation(
    template: &str,
    args: &[String],
    parent_style: &str,
    out: &mut String,
) {
    let mut rest = template;
    let mut next_idx = 0usize;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if let Some(tail) = after.strip_prefix('%') {
            out.push('%');
            rest = tail;
            continue;
        }
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        let (explicit_pos, tail) = if digits > 0 && after.as_bytes().get(digits) == Some(&b'$') {
            (after[..digits].parse::<usize>().ok(), &after[digits + 1..])
        } else {
            (None, after)
        };
        if let Some(after_s) = tail.strip_prefix('s') {
            let arg_idx = match explicit_pos {
                Some(pos) if pos >= 1 => pos - 1,
                Some(_) => {
                    out.push('%');
                    rest = after;
                    continue;
                }
                None => {
                    let i = next_idx;
                    next_idx += 1;
                    i
                }
            };
            if let Some(arg) = args.get(arg_idx) {
                out.push_str(arg);
                if arg.contains('§') && !parent_style.is_empty() {
                    out.push_str("§r");
                    out.push_str(parent_style);
                }
            }
            rest = after_s;
        } else {
            out.push('%');
            rest = after;
        }
    }
    out.push_str(rest);
}

fn render_nbt_text(tag: &Tag, out: &mut String, depth: usize) {
    if depth > 32 {
        return;
    }
    match tag {
        Tag::String(s) => out.push_str(s),
        Tag::List(items) => {
            for item in &items.0 {
                render_nbt_text(item, out, depth + 1);
            }
        }
        Tag::Compound(c) => {
            if let Some(Tag::String(col)) = c.get("color")
                && let Some(code) = color_name_to_legacy(col)
            {
                out.push('§');
                out.push(code);
            }
            if matches!(c.get("bold"), Some(Tag::Byte(1))) {
                out.push_str("§l");
            }
            if matches!(c.get("italic"), Some(Tag::Byte(1))) {
                out.push_str("§o");
            }
            if matches!(c.get("underlined"), Some(Tag::Byte(1))) {
                out.push_str("§n");
            }
            if matches!(c.get("strikethrough"), Some(Tag::Byte(1))) {
                out.push_str("§m");
            }
            if matches!(c.get("obfuscated"), Some(Tag::Byte(1))) {
                out.push_str("§k");
            }
            if let Some(Tag::String(t)) = c.get("text") {
                out.push_str(t);
            } else if let Some(Tag::String(key)) = c.get("translate") {
                let template = lookup_lang_template(key)
                    .or_else(|| match c.get("fallback") {
                        Some(Tag::String(fb)) => Some(fb.as_str()),
                        _ => None,
                    })
                    .unwrap_or(key.as_str());
                let mut args = Vec::new();
                if let Some(Tag::List(with)) = c.get("with") {
                    for w in &with.0 {
                        let mut s = String::new();
                        render_nbt_text(w, &mut s, depth + 1);
                        args.push(s);
                    }
                }
                format_legacy_translation(template, &args, "", out);
            }
            if let Some(extra) = c.get("extra") {
                render_nbt_text(extra, out, depth + 1);
            }
        }
        Tag::Byte(v) => out.push_str(&v.to_string()),
        Tag::Short(v) => out.push_str(&v.to_string()),
        Tag::Int(v) => out.push_str(&v.to_string()),
        Tag::Long(v) => out.push_str(&v.to_string()),
        Tag::Float(v) => out.push_str(&v.to_string()),
        Tag::Double(v) => out.push_str(&v.to_string()),
        _ => {}
    }
}

fn color_name_to_legacy(color: &str) -> Option<char> {
    match color {
        "black" => Some('0'),
        "dark_blue" => Some('1'),
        "dark_green" => Some('2'),
        "dark_aqua" => Some('3'),
        "dark_red" => Some('4'),
        "dark_purple" => Some('5'),
        "gold" => Some('6'),
        "gray" => Some('7'),
        "dark_gray" => Some('8'),
        "blue" => Some('9'),
        "green" => Some('a'),
        "aqua" => Some('b'),
        "red" => Some('c'),
        "light_purple" => Some('d'),
        "yellow" => Some('e'),
        "white" => Some('f'),
        hex if hex.starts_with('#') && hex.len() == 7 => nearest_legacy_hex(&hex[1..]),
        _ => None,
    }
}

fn nearest_legacy_hex(hex: &str) -> Option<char> {
    let r = u8::from_str_radix(&hex[0..2], 16).ok()? as i32;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()? as i32;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()? as i32;
    nearest_legacy_rgb(r, g, b)
}

fn nearest_legacy_rgb(r: i32, g: i32, b: i32) -> Option<char> {
    const PALETTE: [(char, i32, i32, i32); 16] = [
        ('0', 0, 0, 0),
        ('1', 0, 0, 170),
        ('2', 0, 170, 0),
        ('3', 0, 170, 170),
        ('4', 170, 0, 0),
        ('5', 170, 0, 170),
        ('6', 255, 170, 0),
        ('7', 170, 170, 170),
        ('8', 85, 85, 85),
        ('9', 85, 85, 255),
        ('a', 85, 255, 85),
        ('b', 85, 255, 255),
        ('c', 255, 85, 85),
        ('d', 255, 85, 255),
        ('e', 255, 255, 85),
        ('f', 255, 255, 255),
    ];
    PALETTE
        .iter()
        .min_by_key(|&&(_, pr, pg, pb)| (r - pr).pow(2) + (g - pg).pow(2) + (b - pb).pow(2))
        .map(|&(c, _, _, _)| c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mappings_archive_roundtrips_with_blobs_and_waterlogging() {
        let mut m = BedrockMappings::build_fallback();
        m.bedrock_protocol = 2225;
        m.bedrock_version = "1.26.66".to_string();
        if let Some(first) = m.block_states.first_mut() {
            first.1 = true;
        }
        if let Some(first_item) = m.item_registry.first_mut() {
            first_item.version = 1;
        }
        m.sounds
            .insert("minecraft:entity.player.hurt".into(), "game.player.hurt".into());
        m.particles
            .insert("minecraft:flame".into(), "minecraft:basic_flame_particle".into());
        m.biome_definitions_blob = vec![1, 2, 3, 4];
        m.creative_content_blob = vec![5, 6];
        m.available_actor_identifiers_blob = vec![7, 8, 9];

        let encoded = m.encode_archive().expect("encode archive");
        let decoded = BedrockMappings::decode_archive(&encoded).expect("decode archive");
        assert!(decoded.loaded_from_archive);
        assert_eq!(decoded.bedrock_protocol, 2225);
        assert_eq!(decoded.bedrock_version, "1.26.66");
        assert!(decoded.java_block_state_to_bedrock_full(0).1);
        assert_eq!(
            decoded.java_sound_to_bedrock("minecraft:entity.player.hurt"),
            "game.player.hurt"
        );
        assert_eq!(
            decoded.java_particle_to_bedrock("minecraft:flame"),
            "minecraft:basic_flame_particle"
        );
        assert_eq!(decoded.biome_definitions_blob, vec![1, 2, 3, 4]);
        assert_eq!(decoded.creative_content_blob, vec![5, 6]);
        assert_eq!(decoded.available_actor_identifiers_blob, vec![7, 8, 9]);
        assert_eq!(decoded.item_registry[0].version, 1);
        assert_eq!(decoded.item_registry[1].version, 2);
    }

    #[test]
    fn fallback_mappings_assign_nonzero_block_runtime_ids_for_block_items() {
        let m = BedrockMappings::build_fallback();
        for name in [
            "minecraft:crafting_table",
            "minecraft:oak_planks",
            "minecraft:chest",
            "minecraft:furnace",
            "minecraft:torch",
            "minecraft:stone",
        ] {
            let item = Item::from_name(name).expect(name);
            let entry = m.java_item_entry(i32::from(item.0)).expect(name);
            assert_ne!(
                entry.block_runtime_id, 0,
                "fallback {name} must have non-zero block_runtime_id"
            );
            let (nid, brid) = m.bedrock_item_by_name(&entry.name).expect(name);
            assert_eq!(nid, entry.network_id);
            assert_eq!(brid, entry.block_runtime_id);
        }
        assert_ne!(m.shield_network_id(), 0);
    }

    #[test]
    fn creative_content_overlay_and_lookups_match_live_bds_archive() {
        let maps = BedrockMappings::global();
        if !maps.loaded_from_archive {
            return;
        }
        // Offline-extracted archives (built without a live BDS probe capture) have a placeholder
        // 0-item `creative_content_blob` and synthetic Java-indexed `item_registry` IDs. Verify all
        // offline archive invariants first, then assert live-BDS CreativeContent IDs only when
        // the archive actually carries parsed live BDS CreativeContent items.
        let has_live_creative = !maps.creative_items_by_net_id.is_empty();
        for (java_name, expected_live_brid, expect_nonzero_offline) in [
            ("minecraft:crafting_table", 1752181952i32, true),
            ("minecraft:oak_planks", 1921718966i32, true),
            ("minecraft:chest", -1132117234i32, true),
            ("minecraft:furnace", -831469991i32, true),
            ("minecraft:torch", -1188029192i32, true),
            ("minecraft:cobblestone_stairs", -1029516991i32, true),
            ("minecraft:stone_stairs", 1084683854i32, true),
            ("minecraft:oak_door", 0i32, false),
            ("minecraft:nether_brick", 0i32, false),
            ("minecraft:oak_sign", 0i32, false),
        ] {
            let item = Item::from_name(java_name).expect(java_name);
            let entry = maps.java_item_entry(i32::from(item.0)).expect(java_name);
            assert_ne!(entry.network_id, 0, "{java_name} must have non-zero network_id");
            if has_live_creative {
                assert_eq!(
                    entry.block_runtime_id, expected_live_brid,
                    "wrong block_runtime_id for {java_name} (mapped to {} nid={})",
                    entry.name, entry.network_id
                );
            } else if expect_nonzero_offline {
                assert_ne!(
                    entry.block_runtime_id, 0,
                    "offline archive block item {java_name} must have non-zero block_runtime_id"
                );
            }
            let (nid, brid) = maps.bedrock_item_by_name(&entry.name).expect(java_name);
            assert_eq!(nid, entry.network_id);
            assert_eq!(brid, entry.block_runtime_id);
        }

        // Verify BDS ItemRegistry preserves non-zero entry version (0=Legacy, 1=DataDriven, 2=None)
        // and has no duplicate names.
        assert!(
            maps.item_registry.iter().any(|e| e.version != 0),
            "expected ItemRegistry entries to preserve non-zero version values"
        );
        let unique_names: rustc_hash::FxHashSet<&str> =
            maps.item_registry.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            unique_names.len(),
            maps.item_registry.len(),
            "ItemRegistry must not contain duplicate item names"
        );
        assert_ne!(maps.shield_network_id(), 0);

        if !has_live_creative {
            return;
        }

        // Live BDS CreativeContent & ItemRegistry exact ID assertions.
        let (ct_nid, ct_brid) = maps
            .bedrock_item_by_name("minecraft:crafting_table")
            .expect("crafting_table");
        assert_eq!(ct_nid, 58);
        assert_eq!(ct_brid, 1752181952);
        assert_eq!(
            maps.java_item_name_by_bedrock_id(ct_nid),
            Some("minecraft:crafting_table")
        );
        assert_eq!(
            maps.java_item_name_by_bedrock_id(67),
            Some("minecraft:cobblestone_stairs")
        );
        assert_eq!(maps.shield_network_id(), 358);
        let creative_ct = maps
            .creative_item_by_net_id(1439)
            .expect("creative crafting_table");
        assert_eq!(creative_ct.0, 58);
        assert_eq!(creative_ct.3, 1752181952);
    }

    #[test]
    fn creative_content_overlay_applies_canonical_brids_and_deduplicates_registry() {
        if !mc_data::is_initialized() {
            let _ = mc_data::init_from_env();
        }
        let mut m = BedrockMappings::build_fallback();
        let furnace_item = Item::from_name("minecraft:furnace").expect("furnace");
        let furnace_nid = m
            .java_item_entry(i32::from(furnace_item.0))
            .expect("furnace entry")
            .network_id;
        let door_item = Item::from_name("minecraft:oak_door").expect("oak_door");
        let door_nid = m
            .java_item_entry(i32::from(door_item.0))
            .expect("door entry")
            .network_id;

        // Inject a duplicate registry entry for `minecraft:bed` with a conflicting runtime_id
        // (simulating an older offline-extracted archive) to verify decode_archive repairs it.
        let white_bed = Item::from_name("minecraft:white_bed").expect("white_bed");
        let red_bed = Item::from_name("minecraft:red_bed").expect("red_bed");
        let white_bed_nid = m.java_items[usize::from(white_bed.0)].network_id;
        let conflicting_nid = white_bed_nid.wrapping_add(999);
        m.item_registry.push(ItemRegistryEntry {
            name: "minecraft:bed".to_string(),
            runtime_id: conflicting_nid,
            component_based: false,
            version: 2,
        });
        m.java_items[usize::from(red_bed.0)].network_id = conflicting_nid;

        // Build a valid protocol-2225 CreativeContent blob overriding furnace -> -831469991
        // and oak_door -> 0 (item-form block with zero block_runtime_id).
        let mut w = crate::proto::io::BedrockWriter::with_capacity(64);
        w.write_var_u32(0); // 0 groups
        w.write_var_u32(2); // 2 creative items
        // Item 1: furnace with canonical BDS creative block_runtime_id -831469991
        w.write_var_u32(100); // creative_net_id
        w.write_var_i32(i32::from(furnace_nid));
        w.write_u16_le(1); // count
        w.write_var_u32(0); // metadata
        w.write_var_i32(-831469991); // canonical BDS furnace block_runtime_id
        w.write_bytes(&[]); // extra
        w.write_var_u32(0); // group_index
        // Item 2: oak_door with block_runtime_id 0
        w.write_var_u32(101);
        w.write_var_i32(i32::from(door_nid));
        w.write_u16_le(1);
        w.write_var_u32(0);
        w.write_var_i32(0);
        w.write_bytes(&[]);
        w.write_var_u32(0);
        m.creative_content_blob = w.into_bytes();

        let encoded = m.encode_archive().expect("encode synthetic archive");
        let decoded = BedrockMappings::decode_archive(&encoded).expect("decode synthetic archive");

        // CreativeContent overlay applied canonical block_runtime_ids
        assert_eq!(
            decoded
                .java_item_entry(i32::from(furnace_item.0))
                .unwrap()
                .block_runtime_id,
            -831469991
        );
        assert_eq!(
            decoded
                .java_item_entry(i32::from(door_item.0))
                .unwrap()
                .block_runtime_id,
            0
        );
        assert_eq!(
            decoded.creative_item_by_net_id(100),
            Some((furnace_nid, 1, 0, -831469991))
        );

        // Duplicate registry entry was deduplicated and red_bed was canonicalized to white_bed's nid
        assert_eq!(
            decoded.java_item_entry(i32::from(red_bed.0)).unwrap().network_id,
            white_bed_nid
        );
        assert_eq!(
            decoded.bedrock_item_by_name("minecraft:bed").map(|(nid, _)| nid),
            Some(white_bed_nid)
        );
    }

    #[test]
    fn translatable_text_formats_with_en_us_and_args() {
        let txt = Text {
            content: TextContent::Translatable {
                key: "commands.give.success.single".to_string(),
                fallback: Some("Gave %s %s to %s".to_string()),
                args: vec![
                    TextArg::Primitive(Tag::Int(4)),
                    TextArg::Component(Box::new(
                        Text::literal("Oak Planks").color(TextColor::Named("aqua", 0x55ffff)),
                    )),
                    TextArg::Component(Box::new(Text::literal("Steve"))),
                ],
            },
            style: Style {
                color: Some(TextColor::Named("yellow", 0xffff55)),
                ..Style::default()
            },
            extra: Vec::new(),
        };
        let rendered = java_text_to_bedrock_legacy(&txt);
        assert_eq!(rendered, "§eGave 4 §bOak Planks§r§e to Steve");

        // Positional placeholders (%2$s %1$s) and literal %%
        let pos = Text {
            content: TextContent::Translatable {
                key: "custom.missing.key".to_string(),
                fallback: Some("100%% %2$s before %1$s".to_string()),
                args: vec![
                    TextArg::Component(Box::new(Text::literal("first"))),
                    TextArg::Component(Box::new(Text::literal("second"))),
                ],
            },
            style: Style::default(),
            extra: Vec::new(),
        };
        assert_eq!(java_text_to_bedrock_legacy(&pos), "100% second before first");
    }

    #[test]
    fn maps_renamed_blocks_and_potted_plants() {
        assert_eq!(map_java_block_name("minecraft:piston_head"), "minecraft:piston_arm_collision");
        assert_eq!(map_java_block_name("minecraft:moving_piston"), "minecraft:moving_block");
        assert_eq!(map_java_block_name("minecraft:powered_rail"), "minecraft:golden_rail");
        assert_eq!(map_java_block_name("minecraft:nether_quartz_ore"), "minecraft:quartz_ore");
        assert_eq!(map_java_block_name("minecraft:repeater"), "minecraft:unpowered_repeater");
        assert_eq!(map_java_block_name("minecraft:comparator"), "minecraft:unpowered_comparator");
        assert_eq!(map_java_block_name("minecraft:wall_torch"), "minecraft:torch");
        assert_eq!(map_java_block_name("minecraft:potted_poppy"), "minecraft:flower_pot");
    }

    #[test]
    fn maps_renamed_and_passthrough_entities() {
        assert_eq!(map_java_entity_name("minecraft:experience_orb"), "minecraft:xp_orb");
        assert_eq!(map_java_entity_name("minecraft:villager"), "minecraft:villager_v2");
        assert_eq!(map_java_entity_name("minecraft:zombie_villager"), "minecraft:zombie_villager_v2");
        assert_eq!(map_java_entity_name("minecraft:evoker"), "minecraft:evocation_illager");
        assert_eq!(map_java_entity_name("minecraft:evoker_fangs"), "minecraft:evocation_fang");
        assert_eq!(map_java_entity_name("minecraft:trident"), "minecraft:thrown_trident");
        assert_eq!(map_java_entity_name("minecraft:wind_charge"), "minecraft:wind_charge_projectile");
        assert_eq!(map_java_entity_name("minecraft:oak_boat"), "minecraft:boat");
        assert_eq!(map_java_entity_name("minecraft:cherry_chest_boat"), "minecraft:chest_boat");
        assert_eq!(map_java_entity_name("minecraft:text_display"), "minecraft:armor_stand");
        for name in ["minecraft:warden", "minecraft:breeze", "minecraft:allay", "minecraft:happy_ghast"] {
            assert_eq!(map_java_entity_name(name), name);
        }
    }

    #[test]
    fn resolve_and_load_archive_path_prefers_versioned_then_falls_back() {
        let unique = format!(
            "beichen-bedrock-ver-map-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let root = std::env::temp_dir().join(unique);
        let bedrock_dir = root.join("bedrock");
        std::fs::create_dir_all(&bedrock_dir).expect("create temp bedrock dir");

        // Empty directory resolves to None and load_for_protocol fails cleanly.
        assert_eq!(resolve_archive_path_for_protocol(&root, 2225), None);
        assert!(BedrockMappings::load_for_protocol(&root, 2225).is_err());

        // Encode two distinct synthetic archives: unversioned (944) and versioned (2225).
        let mut m_default = BedrockMappings::build_fallback();
        m_default.bedrock_protocol = 944;
        m_default.bedrock_version = "26.10".to_string();
        let bytes_default = m_default.encode_archive().expect("encode default archive");

        let mut m_v2225 = BedrockMappings::build_fallback();
        m_v2225.bedrock_protocol = 2225;
        m_v2225.bedrock_version = "1.26.66".to_string();
        let bytes_v2225 = m_v2225.encode_archive().expect("encode v2225 archive");

        // 1. Only root `mappings.bin.zlib` present -> resolves to it.
        let root_unver = root.join("mappings.bin.zlib");
        std::fs::write(&root_unver, &bytes_default).expect("write root fallback");
        assert_eq!(
            resolve_archive_path_for_protocol(&root, 2225),
            Some(root_unver.clone())
        );

        // 2. `bedrock/mappings.bin.zlib` beats root `mappings.bin.zlib` when versioned is absent.
        let sub_unver = bedrock_dir.join("mappings.bin.zlib");
        std::fs::write(&sub_unver, &bytes_default).expect("write bedrock fallback");
        assert_eq!(
            resolve_archive_path_for_protocol(&root, 2225),
            Some(sub_unver.clone())
        );
        let loaded_fallback =
            BedrockMappings::load_for_protocol(&root, 2225).expect("load fallback");
        assert_eq!(loaded_fallback.bedrock_protocol, 944);

        // 3. Root `mappings_2225.bin.zlib` beats unversioned `bedrock/mappings.bin.zlib`.
        let root_v2225 = root.join("mappings_2225.bin.zlib");
        std::fs::write(&root_v2225, &bytes_v2225).expect("write root versioned");
        assert_eq!(
            resolve_archive_path_for_protocol(&root, 2225),
            Some(root_v2225.clone())
        );
        // Other protocol (944) still falls back cleanly to `bedrock/mappings.bin.zlib`.
        assert_eq!(
            resolve_archive_path_for_protocol(&root, 944),
            Some(sub_unver.clone())
        );

        // 4. `bedrock/mappings_2225.bin.zlib` has highest priority.
        let sub_v2225 = bedrock_dir.join("mappings_2225.bin.zlib");
        std::fs::write(&sub_v2225, &bytes_v2225).expect("write bedrock versioned");
        assert_eq!(
            BedrockMappings::resolve_archive_path_for_protocol(&root, 2225),
            Some(sub_v2225.clone())
        );
        let loaded_v2225 =
            BedrockMappings::load_for_protocol(&root, 2225).expect("load v2225");
        assert_eq!(loaded_v2225.bedrock_protocol, 2225);
        assert_eq!(loaded_v2225.bedrock_version, "1.26.66");

        // 5. Process-wide cached `for_protocol` returns identical Arc on repeat queries.
        let a = BedrockMappings::for_protocol(2225);
        let b = BedrockMappings::for_protocol(2225);
        assert!(Arc::ptr_eq(&a, &b));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn implicitly_waterlogged_underwater_blocks_emit_layer1_water() {
        if !mc_data::is_initialized() {
            let _ = mc_data::init_from_env();
        }
        let maps = BedrockMappings::global();
        let expected_seagrass = bedrock_block_state_hash(
            "minecraft:seagrass",
            &[("sea_grass_type", Tag::String("default".to_string()))],
        ) as u32;
        let expected_kelp = bedrock_block_state_hash(
            "minecraft:kelp",
            &[("kelp_age", Tag::Int(0))],
        ) as u32;
        for name in [
            "minecraft:seagrass",
            "minecraft:tall_seagrass",
            "minecraft:kelp",
            "minecraft:kelp_plant",
            "minecraft:bubble_column",
        ] {
            let blk = Block::from_name(name).unwrap_or_else(|| panic!("missing block {name}"));
            let (rid, waterlogged) = maps.java_block_state_to_bedrock_full(i32::from(blk.default_state().0));
            assert!(
                waterlogged,
                "expected {name} to be waterlogged for Bedrock Layer-1 water"
            );
            if name == "minecraft:seagrass" {
                assert_eq!(rid, expected_seagrass, "seagrass must carry sea_grass_type=default");
            } else if name == "minecraft:kelp_plant" {
                assert_eq!(rid, expected_kelp, "kelp_plant must carry kelp_age=0");
            }
        }
    }

    #[test]
    fn segmentable_floor_foliage_hashes_match_bds_states_and_stone_id_stays_canonical() {
        if !mc_data::is_initialized() {
            let _ = mc_data::init_from_env();
        }
        let maps = BedrockMappings::global();
        assert_eq!(
            maps.java_item_name_by_bedrock_id(1),
            Some("minecraft:stone"),
            "Bedrock network_id=1 must always reverse-map to minecraft:stone"
        );
        for (name, expected_default_south_rid) in [
            ("minecraft:leaf_litter", -2092212228i32 as u32),
            ("minecraft:pink_petals", 450783541i32 as u32),
            ("minecraft:wildflowers", -390925247i32 as u32),
        ] {
            let blk = Block::from_name(name).unwrap_or_else(|| panic!("missing block {name}"));
            let south_one = blk
                .states()
                .map(BlockState)
                .find(|bs| {
                    bs.property("facing") == Some("south")
                        && bs
                            .property("segment_amount")
                            .or_else(|| bs.property("flower_amount"))
                            == Some("1")
                })
                .unwrap_or_else(|| panic!("missing south/1 state for {name}"));
            let (rid, waterlogged) = maps.java_block_state_to_bedrock_full(i32::from(south_one.0));
            assert!(!waterlogged);
            assert_eq!(
                rid, expected_default_south_rid,
                "{name} south/1 must match canonical BDS FNV1a hash"
            );
        }
    }

    #[test]
    fn v26_4_blocks_items_entities_biomes_and_stale_archive_guard() {
        if !mc_data::is_initialized() {
            let _ = mc_data::init_from_env();
        }
        let maps = BedrockMappings::global();

        // 1. All 25 new Java 26.4 blocks map to non-stone BDS 1.26.66 equivalents (both blocks & items).
        let stone_item_id = Item::from_name("minecraft:stone").unwrap().0;
        let stone_nid = maps.java_item_entry(i32::from(stone_item_id)).unwrap().network_id;
        for name in [
            "minecraft:snow_bricks",
            "minecraft:snow_brick_slab",
            "minecraft:snow_brick_stairs",
            "minecraft:snow_brick_wall",
            "minecraft:packed_ice_bricks",
            "minecraft:packed_ice_brick_slab",
            "minecraft:packed_ice_brick_stairs",
            "minecraft:packed_ice_brick_wall",
            "minecraft:chiseled_packed_ice",
            "minecraft:brittle_ice",
            "minecraft:ice_crystal",
            "minecraft:icicle",
            "minecraft:calcite_pillar",
            "minecraft:calcite_slab",
            "minecraft:calcite_stairs",
            "minecraft:calcite_wall",
            "minecraft:polished_calcite",
            "minecraft:polished_calcite_slab",
            "minecraft:polished_calcite_stairs",
            "minecraft:polished_calcite_wall",
            "minecraft:polished_calcite_bricks",
            "minecraft:polished_calcite_brick_slab",
            "minecraft:polished_calcite_brick_stairs",
            "minecraft:polished_calcite_brick_wall",
            "minecraft:chiseled_soulshale",
        ] {
            let blk = Block::from_name(name).unwrap_or_else(|| panic!("missing 26.4 block {name}"));
            let rid = maps.java_block_state_to_bedrock(i32::from(blk.default_state().0));
            assert_ne!(rid, maps.stone_runtime_id, "{name} block must not fall back to stone");
            let it = Item::from_name(name).unwrap_or_else(|| panic!("missing 26.4 item {name}"));
            let entry = maps.java_item_entry(i32::from(it.0)).expect(name);
            assert_ne!(
                entry.network_id, stone_nid,
                "{name} item must not fall back to stone (got {:?})",
                entry
            );
        }
        // `ice_ball` item maps to snowball (never stone)
        let ice_ball = Item::from_name("minecraft:ice_ball").unwrap();
        let ib_entry = maps.java_item_entry(i32::from(ice_ball.0)).unwrap();
        assert_eq!(ib_entry.name, "minecraft:snowball");

        // 2. Fallback entity helper maps frostbite & ice_ball
        assert_eq!(map_java_entity_name("minecraft:frostbite"), "minecraft:stray");
        assert_eq!(map_java_entity_name("minecraft:ice_ball"), "minecraft:snowball");

        // 3. `ice_caves` maps to ice_plains_spikes (140) both by name AND by synced Java biome id
        let ice_caves_id = mc_data::synced::biome_id("minecraft:ice_caves").unwrap();
        assert_eq!(maps.java_biome_name_to_bedrock("minecraft:ice_caves"), 140);
        assert_eq!(maps.java_biome_id_to_bedrock(u32::from(ice_caves_id)), 140);
        let desert_id = mc_data::synced::biome_id("minecraft:desert").unwrap();
        assert_eq!(maps.java_biome_id_to_bedrock(u32::from(desert_id)), 2);

        // 4. Stale archive guard rejects mismatched java_protocol and mismatched block_states count
        let mut stale_proto = BedrockMappings::build_fallback();
        stale_proto.java_protocol = mc_data::PROTOCOL_VERSION - 1;
        let bytes = stale_proto.encode_archive().unwrap();
        assert!(
            BedrockMappings::decode_archive(&bytes).is_err(),
            "stale java_protocol archive must be rejected"
        );
        let mut stale_blocks = BedrockMappings::build_fallback();
        stale_blocks.block_states.pop();
        let bytes2 = stale_blocks.encode_archive().unwrap();
        assert!(
            BedrockMappings::decode_archive(&bytes2).is_err(),
            "mismatched block_states count archive must be rejected"
        );
    }
}

/// Canonical runtime Bedrock blockstate overrides covering:
/// 1. Java-only implicitly waterlogged underwater blocks (`seagrass`, `tall_seagrass`, `kelp`,
///    `kelp_plant`, `bubble_column`) requiring explicit Bedrock Layer-1 water + state tags;
/// 2. Segmentable floor foliage (`leaf_litter`, `pink_petals`, `wildflowers`) whose Bedrock
///    palette requires `growth: Int(0..=3)` + `minecraft:cardinal_direction` (without which
///    Bedrock rejects the hash and renders invisible air).
fn canonical_bedrock_block_override(bs: BlockState) -> Option<(u32, bool)> {
    match bs.block().name() {
        "minecraft:seagrass" => {
            let rid = bedrock_block_state_hash(
                "minecraft:seagrass",
                &[("sea_grass_type", Tag::String("default".to_string()))],
            ) as u32;
            Some((rid, true))
        }
        "minecraft:tall_seagrass" => {
            let kind = if bs.property("half") == Some("upper") {
                "double_top"
            } else {
                "double_bot"
            };
            let rid = bedrock_block_state_hash(
                "minecraft:seagrass",
                &[("sea_grass_type", Tag::String(kind.to_string()))],
            ) as u32;
            Some((rid, true))
        }
        "minecraft:kelp" => {
            let age = bs
                .property("age")
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(0)
                .clamp(0, 25);
            let rid = bedrock_block_state_hash(
                "minecraft:kelp",
                &[("kelp_age", Tag::Int(age))],
            ) as u32;
            Some((rid, true))
        }
        "minecraft:kelp_plant" => {
            let rid = bedrock_block_state_hash(
                "minecraft:kelp",
                &[("kelp_age", Tag::Int(0))],
            ) as u32;
            Some((rid, true))
        }
        "minecraft:bubble_column" => {
            let drag = i8::from(bs.property("drag") == Some("true"));
            let rid = bedrock_block_state_hash(
                "minecraft:bubble_column",
                &[("drag_down", Tag::Byte(drag))],
            ) as u32;
            Some((rid, true))
        }
        bname @ ("minecraft:leaf_litter" | "minecraft:pink_petals" | "minecraft:wildflowers") => {
            let amount = bs
                .property("segment_amount")
                .or_else(|| bs.property("flower_amount"))
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(1)
                .clamp(1, 4);
            let facing = match bs.property("facing") {
                Some(f @ ("north" | "south" | "east" | "west")) => f,
                _ => "south",
            };
            let rid = bedrock_block_state_hash(
                bname,
                &[
                    ("growth", Tag::Int(amount - 1)),
                    ("minecraft:cardinal_direction", Tag::String(facing.to_string())),
                ],
            ) as u32;
            Some((rid, false))
        }
        // Java 26.4 blocks -> shape-preserving BDS 1.26.66 runtime hashes with full state conversion
        // so both freshly extracted archives and older archives map every state accurately.
        "minecraft:snow_bricks" => Some((bedrock_block_state_hash("minecraft:snow", &[]) as u32, false)),
        "minecraft:packed_ice_bricks" | "minecraft:chiseled_packed_ice" => {
            Some((bedrock_block_state_hash("minecraft:packed_ice", &[]) as u32, false))
        }
        "minecraft:polished_calcite" | "minecraft:polished_calcite_bricks" => {
            Some((bedrock_block_state_hash("minecraft:calcite", &[]) as u32, false))
        }
        "minecraft:chiseled_soulshale" => {
            Some((bedrock_block_state_hash("minecraft:soul_soil", &[]) as u32, false))
        }
        "minecraft:brittle_ice" => {
            let age = bs
                .property("age")
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(0)
                .clamp(0, 3);
            let rid = bedrock_block_state_hash("minecraft:frosted_ice", &[("age", Tag::Int(age))]) as u32;
            Some((rid, false))
        }
        "minecraft:ice_crystal" => {
            let wl = bs.property("waterlogged") == Some("true");
            let face = bs.property("facing").unwrap_or("up");
            let rid = bedrock_block_state_hash(
                "minecraft:amethyst_cluster",
                &[("minecraft:block_face", Tag::String(face.to_string()))],
            ) as u32;
            Some((rid, wl))
        }
        "minecraft:icicle" => {
            let wl = bs.property("waterlogged") == Some("true");
            let thick = match bs.property("thickness").unwrap_or("tip") {
                "tip_merge" => "merge",
                other => other,
            };
            let hanging = i8::from(bs.property("vertical_direction") == Some("down"));
            let rid = bedrock_block_state_hash(
                "minecraft:pointed_dripstone",
                &[
                    ("dripstone_thickness", Tag::String(thick.to_string())),
                    ("hanging", Tag::Byte(hanging)),
                ],
            ) as u32;
            Some((rid, wl))
        }
        "minecraft:calcite_pillar" => {
            let axis = bs.property("axis").unwrap_or("y");
            let rid = bedrock_block_state_hash(
                "minecraft:quartz_pillar",
                &[("pillar_axis", Tag::String(axis.to_string()))],
            ) as u32;
            Some((rid, false))
        }
        bname @ ("minecraft:snow_brick_slab"
        | "minecraft:packed_ice_brick_slab"
        | "minecraft:calcite_slab"
        | "minecraft:polished_calcite_slab"
        | "minecraft:polished_calcite_brick_slab") => {
            let wl = bs.property("waterlogged") == Some("true");
            let ty = bs.property("type").unwrap_or("bottom");
            let is_double = ty == "double";
            let vhalf = if ty == "top" { "top" } else { "bottom" };
            let target = match (bname, is_double) {
                ("minecraft:snow_brick_slab", false) => "minecraft:quartz_slab",
                ("minecraft:snow_brick_slab", true) => "minecraft:quartz_double_slab",
                ("minecraft:packed_ice_brick_slab", false) => "minecraft:prismarine_brick_slab",
                ("minecraft:packed_ice_brick_slab", true) => "minecraft:prismarine_brick_double_slab",
                ("minecraft:calcite_slab", false) => "minecraft:diorite_slab",
                ("minecraft:calcite_slab", true) => "minecraft:diorite_double_slab",
                (_, false) => "minecraft:polished_diorite_slab",
                (_, true) => "minecraft:polished_diorite_double_slab",
            };
            let rid = bedrock_block_state_hash(
                target,
                &[("minecraft:vertical_half", Tag::String(vhalf.to_string()))],
            ) as u32;
            Some((rid, wl))
        }
        bname @ ("minecraft:snow_brick_stairs"
        | "minecraft:packed_ice_brick_stairs"
        | "minecraft:calcite_stairs"
        | "minecraft:polished_calcite_stairs"
        | "minecraft:polished_calcite_brick_stairs") => {
            let wl = bs.property("waterlogged") == Some("true");
            let target = map_java_block_name(bname);
            let dir = match bs.property("facing").unwrap_or("east") {
                "east" => 0,
                "west" => 1,
                "south" => 2,
                "north" => 3,
                _ => 0,
            };
            let upside_down = i8::from(bs.property("half") == Some("top"));
            let corner = match bs.property("shape").unwrap_or("straight") {
                "inner_left" => "inner_left",
                "inner_right" => "inner_right",
                "outer_left" => "outer_left",
                "outer_right" => "outer_right",
                _ => "none",
            };
            let rid = bedrock_block_state_hash(
                target,
                &[
                    ("minecraft:corner", Tag::String(corner.to_string())),
                    ("upside_down_bit", Tag::Byte(upside_down)),
                    ("weirdo_direction", Tag::Int(dir)),
                ],
            ) as u32;
            Some((rid, wl))
        }
        bname @ ("minecraft:snow_brick_wall"
        | "minecraft:packed_ice_brick_wall"
        | "minecraft:calcite_wall"
        | "minecraft:polished_calcite_wall"
        | "minecraft:polished_calcite_brick_wall") => {
            let wl = bs.property("waterlogged") == Some("true");
            let target = map_java_block_name(bname);
            let conn = |k: &str| match bs.property(k).unwrap_or("none") {
                "low" => "short",
                "tall" => "tall",
                _ => "none",
            };
            let post = i8::from(bs.property("up") != Some("false"));
            let rid = bedrock_block_state_hash(
                target,
                &[
                    ("wall_connection_type_east", Tag::String(conn("east").to_string())),
                    ("wall_connection_type_north", Tag::String(conn("north").to_string())),
                    ("wall_connection_type_south", Tag::String(conn("south").to_string())),
                    ("wall_connection_type_west", Tag::String(conn("west").to_string())),
                    ("wall_post_bit", Tag::Byte(post)),
                ],
            ) as u32;
            Some((rid, wl))
        }
        _ => None,
    }
}

fn apply_canonical_bedrock_block_overrides(block_states: &mut [(u32, bool)]) {
    if !mc_data::is_initialized() && mc_data::init_from_env().is_err() {
        return;
    }
    let count = BlockState::count().min(block_states.len());
    for (id, slot) in block_states.iter_mut().enumerate().take(count) {
        if let Some(mapped) = canonical_bedrock_block_override(BlockState(id as u16)) {
            *slot = mapped;
        }
    }
}
