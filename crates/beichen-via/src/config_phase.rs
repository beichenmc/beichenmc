//! Configuration-phase protocol translator (`SelectKnownPacks`, `RegistryData`, `UpdateTags`,
//! `ResourcePack`/`ResourcePackPush`, `ClientInformation`, dialogs, `CodeOfConduct`, `PostEffects`)
//! for protocols `763 (1.20.1) ..= 777 (26.3)`.
//!
//! Also provides legacy `RegistryCodec` NBT synthesis/parsing for `1.20.1 (763)` (embedded in Play
//! `Login`) and `1.20.2..=1.20.4 (764..=765)` (single `RegistryData` compound packet).

use mc_nbt::{Compound, List, Tag};
use mc_protocol::Encode;
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use crate::generated::{ConfigClientbound, ConfigServerbound, ProtocolVersion, RegistryKind};
use crate::mappings::ViaMappings;
use crate::wire::*;

/// Per-connection Configuration-phase state maintained across `RegistryData` and `SelectKnownPacks`.
#[derive(Debug, Default)]
pub struct ConfigState {
    /// Whether the client replied with `minecraft:core:<client_ver>` in `SelectKnownPacks`.
    pub client_accepted_core_pack: bool,
    /// Dynamic `backend_id -> client_id` maps for synced registries (notably `worldgen/biome`, `dimension_type`, `damage_type`).
    /// Entries removed in `client_ver` are mapped to a safe semantic fallback ID for Play packets.
    pub dynamic_maps: FxHashMap<String, Vec<i32>>,
    /// Strict `backend_id -> client_id` maps where entries absent in `client_ver` stay `-1`
    /// so `UpdateTags` and item enchantment lists cleanly omit removed entries instead of injecting fallback IDs.
    pub tag_dynamic_maps: FxHashMap<String, Vec<i32>>,
    /// Backend `dimension_type` registry ID -> block height (e.g. 384 for overworld, 256 for nether/end).
    pub dimension_heights: FxHashMap<i32, usize>,
    /// Backend `dimension_type` registry ID -> canonical key (e.g. `"minecraft:overworld"`), used when
    /// translating `766+` numeric `dimension_type` <-> `763..=765` string `dimension_type`.
    pub dimension_id_to_name: FxHashMap<i32, String>,
    /// Client `dimension_type` canonical key -> numeric registry ID (used when upgrading `763..=765` -> `766+`).
    pub dimension_name_to_id: FxHashMap<String, i32>,
    /// Synced registry names already forwarded to the client during this Configuration cycle.
    pub registries_sent: FxHashSet<String>,
    /// Synthetic serverbound Configuration packets the proxy must send back to the backend
    /// (e.g. empty `ServerboundSelectKnownPacks` when a `<=1.20.4` client cannot answer it).
    pub pending_backend_packets: Vec<(i32, Vec<u8>)>,
    /// For `1.20.1 (763)` clients (no Configuration phase): translated `UpdateTags` body buffered
    /// during virtual Configuration so Play `Login` can immediately emit it as `PlayClientbound::UpdateTags`.
    pub deferred_play_update_tags: Option<Vec<u8>>,
}

impl ConfigState {
    pub fn reset(&mut self) {
        self.client_accepted_core_pack = false;
        self.dynamic_maps.clear();
        self.tag_dynamic_maps.clear();
        self.dimension_heights.clear();
        self.dimension_id_to_name.clear();
        self.dimension_name_to_id.clear();
        self.registries_sent.clear();
        self.pending_backend_packets.clear();
        self.deferred_play_update_tags = None;
    }

    /// Resolve a backend `dimension_type` numeric ID to its canonical identifier string (for `<=1.20.4`).
    pub fn dimension_name_for_id(&self, backend_ver: ProtocolVersion, id: i32) -> String {
        if let Some(nm) = self.dimension_id_to_name.get(&id) {
            return nm.clone();
        }
        ViaMappings::global()
            .synced_registry(backend_ver, "minecraft:dimension_type")
            .and_then(|spec| spec.entries.get(id.max(0) as usize))
            .map(|(k, _)| k.clone())
            .unwrap_or_else(|| "minecraft:overworld".to_owned())
    }

    /// Resolve a `dimension_type` identifier string (from `<=1.20.4`) to its numeric registry ID in `dst`.
    pub fn dimension_id_for_name(&self, dst: ProtocolVersion, name: &str) -> i32 {
        let key = canonical_reg_name(name);
        if let Some(&id) = self.dimension_name_to_id.get(&key) {
            return id;
        }
        ViaMappings::global()
            .synced_registry(dst, "minecraft:dimension_type")
            .and_then(|spec| spec.entries.iter().position(|(k, _)| k == &key))
            .map(|i| i as i32)
            .unwrap_or(0)
    }

    pub fn section_count_for_dim_name(&self, ver: ProtocolVersion, dim_key: &str) -> usize {
        ViaMappings::global()
            .dimension_height(ver, dim_key)
            .map(|h| (h / 16).max(1))
            .unwrap_or(24)
    }

    pub fn biome_map(&self) -> &[i32] {
        self.dynamic_maps
            .get("minecraft:worldgen/biome")
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Strict dynamic mapping (`None` if the entry was dropped in `client_ver`, `Some(backend_id)` if registry was not remapped).
    pub fn map_dynamic_strict(&self, reg_name: &str, backend_id: i32) -> Option<i32> {
        if backend_id < 0 {
            return None;
        }
        let Some(v) = self.tag_dynamic_maps.get(reg_name) else {
            return Some(backend_id);
        };
        let mapped = *v.get(backend_id as usize)?;
        (mapped >= 0).then_some(mapped)
    }

    pub fn map_dynamic(&self, reg_name: &str, backend_id: i32) -> i32 {
        if backend_id < 0 {
            return 0;
        }
        self.dynamic_maps
            .get(reg_name)
            .and_then(|v| v.get(backend_id as usize).copied())
            .map(|m| m.max(0))
            .unwrap_or(backend_id)
    }

    pub fn section_count_for_dim(&self, backend_dim_type_id: i32) -> usize {
        self.dimension_heights
            .get(&backend_dim_type_id)
            .map(|h| (*h / 16).max(1))
            .unwrap_or(24)
    }
}

/// Normalize a registry identifier to always include `minecraft:` when unqualified.
fn canonical_reg_name(raw: &str) -> String {
    if raw.contains(':') {
        raw.to_owned()
    } else {
        format!("minecraft:{raw}")
    }
}

/// All vanilla `minecraft:core` pack version strings accepted by clients speaking `ver`.
/// Multi-release protocols (e.g. 772 = 1.21.7/1.21.8, 773 = 1.21.9/1.21.10, 775 = 26.1/26.1.1/26.1.2)
/// offer every matching version so clients never fall back to full NBT unnecessarily.
fn core_pack_versions(ver: ProtocolVersion) -> &'static [&'static str] {
    match ver {
        ProtocolVersion::V1_20_5 => &["1.20.6", "1.20.5"],
        ProtocolVersion::V1_21 => &["1.21.1", "1.21"],
        ProtocolVersion::V1_21_2 => &["1.21.3", "1.21.2"],
        ProtocolVersion::V1_21_7 => &["1.21.8", "1.21.7"],
        ProtocolVersion::V1_21_9 => &["1.21.10", "1.21.9"],
        ProtocolVersion::V26_1 => &["26.1.2", "26.1.1", "26.1"],
        _ => std::slice::from_ref(match ver {
            ProtocolVersion::V1_20 => &"1.20.1",
            ProtocolVersion::V1_20_2 => &"1.20.2",
            ProtocolVersion::V1_20_3 => &"1.20.4",
            ProtocolVersion::V1_21_4 => &"1.21.4",
            ProtocolVersion::V1_21_5 => &"1.21.5",
            ProtocolVersion::V1_21_6 => &"1.21.6",
            ProtocolVersion::V1_21_11 => &"1.21.11",
            ProtocolVersion::V26_2 => &"26.2",
            ProtocolVersion::V26_3 => &"26.3",
            _ => unreachable!(),
        }),
    }
}

/// Build the legacy combined `RegistryCodec` NBT compound required by `1.20.1 (763)` (inside Play
/// `Login`) and `1.20.2..=1.20.4 (764..=765)` (inside the single Configuration `RegistryData` packet).
pub fn build_legacy_registry_codec_nbt(ver: ProtocolVersion) -> Tag {
    let maps = ViaMappings::global();
    let mut root = Compound::new();
    for spec in maps.synced_registries(ver) {
        let mut reg_comp = Compound::new();
        reg_comp.put_str("type", spec.name.as_str());
        let mut entries = Vec::with_capacity(spec.entries.len());
        for (idx, (key, _)) in spec.entries.iter().enumerate() {
            let mut entry = Compound::new();
            entry.put_str("name", key.as_str());
            entry.put_int("id", idx as i32);
            if let Some(elem) = maps.synced_entry_nbt(ver, &spec.name, key) {
                entry.insert("element", elem);
            } else {
                entry.insert("element", Tag::Compound(Compound::new()));
            }
            entries.push(Tag::Compound(entry));
        }
        reg_comp.insert("value", Tag::List(List(entries)));
        root.insert(spec.name.clone(), Tag::Compound(reg_comp));
    }
    Tag::Compound(root)
}

/// Populate `ConfigState` dynamic maps from a legacy combined `RegistryCodec` NBT compound
/// received from a `763..=765` backend, and return per-registry `RegistryData` packets if `client_ver >= 766`.
pub fn ingest_legacy_registry_codec(
    codec_tag: &Tag,
    backend_ver: ProtocolVersion,
    client_ver: ProtocolVersion,
    state: &mut ConfigState,
) -> Vec<(i32, Vec<u8>)> {
    let maps = ViaMappings::global();
    let mut out_packets = Vec::new();
    let reg_pkt_id = maps.config_s2c(client_ver, ConfigClientbound::RegistryData);
    let Tag::Compound(root) = codec_tag else {
        return out_packets;
    };

    for (raw_reg, reg_val) in root.iter() {
        let reg_name = canonical_reg_name(raw_reg);
        let Tag::Compound(rc) = reg_val else {
            continue;
        };
        let Some(Tag::List(entries)) = rc.get("value") else {
            continue;
        };

        // Parse `(id, key, element)` sorted by numeric id
        let mut parsed: Vec<(i32, String, Option<Tag>)> = Vec::with_capacity(entries.0.len());
        for item in &entries.0 {
            if let Tag::Compound(ec) = item {
                let id = ec.get_int("id").unwrap_or(parsed.len() as i32);
                let key = canonical_reg_name(ec.get_str("name").unwrap_or(""));
                let elem = ec.get("element").cloned();
                if reg_name == "minecraft:dimension_type" {
                    let h = elem
                        .as_ref()
                        .and_then(|t| t.as_compound())
                        .and_then(|c| c.get_int("height"))
                        .filter(|&h| h > 0)
                        .map(|h| h as usize)
                        .or_else(|| maps.dimension_height(backend_ver, &key))
                        .unwrap_or(384);
                    state.dimension_heights.insert(id, h);
                    state.dimension_id_to_name.insert(id, key.clone());
                }
                parsed.push((id, key, elem));
            }
        }
        parsed.sort_by_key(|(id, _, _)| *id);

        let Some(client_spec) = maps.synced_registry(client_ver, &reg_name) else {
            continue;
        };
        let mut client_idx_by_key: FxHashMap<&str, i32> = FxHashMap::default();
        for (i, (k, _)) in client_spec.entries.iter().enumerate() {
            client_idx_by_key.insert(k.as_str(), i as i32);
            if reg_name == "minecraft:dimension_type" {
                state.dimension_name_to_id.insert(k.clone(), i as i32);
            }
        }

        let max_id = parsed.iter().map(|(id, _, _)| *id).max().unwrap_or(-1);
        let len = (max_id + 1).max(0) as usize;
        let mut id_map = vec![-1i32; len];
        for (bid, key, _) in &parsed {
            if *bid >= 0 && (*bid as usize) < len {
                if let Some(&cid) = client_idx_by_key.get(key.as_str()) {
                    id_map[*bid as usize] = cid;
                }
            }
        }
        state.tag_dynamic_maps.insert(reg_name.clone(), id_map.clone());
        let fallback = client_idx_by_key
            .get("minecraft:plains")
            .or_else(|| client_idx_by_key.get("minecraft:generic"))
            .or_else(|| client_idx_by_key.get("minecraft:overworld"))
            .copied()
            .unwrap_or(0);
        for slot in &mut id_map {
            if *slot < 0 {
                *slot = fallback;
            }
        }
        state.dynamic_maps.insert(reg_name.clone(), id_map);

        if client_ver >= ProtocolVersion::V1_20_5
            && let Some(pkt_id) = reg_pkt_id
        {
            let mut body = Vec::with_capacity(512);
            write_str(&mut body, &reg_name);
            write_varint(&mut body, client_spec.entries.len() as i32);
            for (k, _) in &client_spec.entries {
                write_str(&mut body, k);
                if state.client_accepted_core_pack {
                    write_bool(&mut body, false);
                } else if let Some(tag) = maps.synced_entry_nbt(client_ver, &reg_name, k) {
                    write_bool(&mut body, true);
                    write_nbt(&mut body, &tag);
                } else {
                    write_bool(&mut body, false);
                }
            }
            state.registries_sent.insert(reg_name);
            out_packets.push((pkt_id, body));
        }
    }
    out_packets
}

/// Translate `ClientboundSelectKnownPacks` (`backend -> client`):
/// Rewrite `minecraft:core:<backend_ver>` to `minecraft:core:<client_ver>` so the client can match its own built-in pack.
pub fn translate_s2c_select_known_packs(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    client_ver: ProtocolVersion,
) -> WireResult<()> {
    let n = read_count(r, 4096)?;
    let core_vers = core_pack_versions(client_ver);
    let mut packs = Vec::with_capacity(bounded_cap(n, r.len(), 3).max(core_vers.len()));
    let mut saw_core = false;
    for _ in 0..n {
        let ns = read_str(r)?;
        let id = read_str(r)?;
        let ver = read_str(r)?;
        if ns == "minecraft" && id == "core" {
            if !saw_core {
                saw_core = true;
                for &cv in core_vers {
                    packs.push(("minecraft".to_owned(), "core".to_owned(), cv.to_owned()));
                }
            }
        } else {
            packs.push((ns, id, ver));
        }
    }
    if !saw_core {
        for &cv in core_vers {
            packs.push(("minecraft".to_owned(), "core".to_owned(), cv.to_owned()));
        }
    }
    write_varint(out, packs.len() as i32);
    for (ns, id, ver) in packs {
        write_str(out, &ns);
        write_str(out, &id);
        write_str(out, &ver);
    }
    Ok(())
}

/// Translate `ServerboundSelectKnownPacks` (`client -> backend`):
/// Record whether the client accepted its native `minecraft:core` pack, and reply to the backend
/// with `minecraft:core:<backend_ver>` stripped (empty pack list) so the backend always sends
/// full registry entries (including custom server entries) when versions differ.
pub fn translate_c2s_select_known_packs(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    client_ver: ProtocolVersion,
    state: &mut ConfigState,
) -> WireResult<()> {
    let n = read_count(r, 1024)?;
    let core_vers = core_pack_versions(client_ver);
    let mut accepted_core = false;
    for _ in 0..n {
        let ns = read_str(r)?;
        let id = read_str(r)?;
        let ver = read_str(r)?;
        if ns == "minecraft" && id == "core" && core_vers.contains(&ver.as_str()) {
            accepted_core = true;
        }
    }
    state.client_accepted_core_pack = accepted_core;
    // Send empty known_packs to backend so it transmits full registry data when cross-version.
    write_varint(out, 0);
    Ok(())
}

/// Translate `ClientboundRegistryData` (`backend -> client`).
/// Returns `Ok(true)` if the packet should be forwarded to the client, `Ok(false)` if filtered out.
pub fn translate_s2c_registry_data(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    backend_ver: ProtocolVersion,
    client_ver: ProtocolVersion,
    state: &mut ConfigState,
) -> WireResult<bool> {
    let maps = ViaMappings::global();
    let raw_reg = read_str(r)?;
    let reg_name = canonical_reg_name(&raw_reg);
    let n = read_count(r, 65536)?;

    // Parse all backend entries
    let mut backend_entries: Vec<(String, Option<Tag>)> =
        Vec::with_capacity(bounded_cap(n, r.len(), 2));
    for idx in 0..n {
        let key = canonical_reg_name(&read_str(r)?);
        let nbt = if read_bool(r)? {
            Some(read_nbt(r)?)
        } else {
            None
        };
        if reg_name == "minecraft:dimension_type" {
            let height = nbt
                .as_ref()
                .and_then(|t| match t {
                    Tag::Compound(c) => match c.get("height") {
                        Some(Tag::Int(h)) if *h > 0 => Some(*h as usize),
                        _ => None,
                    },
                    _ => None,
                })
                .or_else(|| maps.dimension_height(backend_ver, &key))
                .unwrap_or(384);
            state.dimension_heights.insert(idx as i32, height);
            state.dimension_id_to_name.insert(idx as i32, key.clone());
        }
        backend_entries.push((key, nbt));
    }

    // Drop registries unknown to `client_ver`
    let Some(client_spec) = maps.synced_registry(client_ver, &reg_name) else {
        return Ok(false);
    };

    // If `client_ver <= 1.20.4` (legacy single-codec or embedded-in-Login), record exact ID maps
    // against `client_ver`'s canonical vanilla synced registry order and suppress per-registry packets!
    if client_ver <= ProtocolVersion::V1_20_3 {
        let mut client_idx_by_key: FxHashMap<&str, i32> = FxHashMap::default();
        for (i, (k, _)) in client_spec.entries.iter().enumerate() {
            client_idx_by_key.insert(k.as_str(), i as i32);
            if reg_name == "minecraft:dimension_type" {
                state.dimension_name_to_id.insert(k.clone(), i as i32);
            }
        }
        let mut id_map: Vec<i32> = backend_entries
            .iter()
            .map(|(k, _)| client_idx_by_key.get(k.as_str()).copied().unwrap_or(-1))
            .collect();
        state.tag_dynamic_maps.insert(reg_name.clone(), id_map.clone());
        let fallback = client_idx_by_key
            .get("minecraft:plains")
            .or_else(|| client_idx_by_key.get("minecraft:generic"))
            .or_else(|| client_idx_by_key.get("minecraft:overworld"))
            .copied()
            .unwrap_or(0);
        let dripstone = client_idx_by_key
            .get("minecraft:dripstone_caves")
            .copied()
            .unwrap_or(fallback);
        for (i, slot) in id_map.iter_mut().enumerate() {
            if *slot < 0 {
                *slot = if backend_entries[i].0 == "minecraft:sulfur_caves" {
                    dripstone
                } else {
                    fallback
                };
            }
        }
        state.dynamic_maps.insert(reg_name, id_map);
        return Ok(false);
    }

    state.registries_sent.insert(reg_name.clone());

    let mut client_entries: Vec<(String, Option<Tag>)> = Vec::with_capacity(backend_entries.len());
    let mut id_map: Vec<i32> = Vec::with_capacity(backend_entries.len());
    let mut fallback_idx_for_client: i32 = 0;

    // Pick a nice fallback entry index for biome/damage_type/etc. if needed
    let mut key_to_client_idx: FxHashMap<String, i32> = FxHashMap::default();

    for (key, backend_nbt) in &backend_entries {
        if client_spec.key_to_pool.contains_key(key) {
            let cid = client_entries.len() as i32;
            key_to_client_idx.insert(key.clone(), cid);
            if reg_name == "minecraft:dimension_type" {
                state.dimension_name_to_id.insert(key.clone(), cid);
            }
            if key == "minecraft:plains" || key == "minecraft:generic" || key == "minecraft:overworld" {
                fallback_idx_for_client = cid;
            }
            let payload = if state.client_accepted_core_pack {
                None
            } else {
                maps.synced_entry_nbt(client_ver, &reg_name, key)
                    .or_else(|| backend_nbt.clone())
            };
            client_entries.push((key.clone(), payload));
            id_map.push(cid);
        } else if is_vanilla_only_newer_entry(maps, backend_ver, &reg_name, key) {
            // Entry exists in vanilla `backend_ver` (e.g. `minecraft:sulfur_caves` biome in 26.2+)
            // but not in vanilla `client_ver`: map to a safe existing client entry ID!
            id_map.push(-1); // resolved right below once all entries are indexed
        } else {
            // Custom server entry (non-vanilla namespace or custom datapack entry): keep it!
            let cid = client_entries.len() as i32;
            key_to_client_idx.insert(key.clone(), cid);
            let payload = backend_nbt
                .clone()
                .or_else(|| maps.synced_entry_nbt(client_ver, &reg_name, &client_spec.entries[0].0));
            client_entries.push((key.clone(), payload));
            id_map.push(cid);
        }
    }

    // If client_ver is newer than backend_ver, append any vanilla entries required by client_ver
    // that the older backend didn't send (e.g., new biomes/damage_types/painting_variants).
    if client_ver > backend_ver {
        for (vkey, _) in &client_spec.entries {
            if !key_to_client_idx.contains_key(vkey) {
                let cid = client_entries.len() as i32;
                key_to_client_idx.insert(vkey.clone(), cid);
                let payload = if state.client_accepted_core_pack {
                    None
                } else {
                    maps.synced_entry_nbt(client_ver, &reg_name, vkey)
                };
                client_entries.push((vkey.clone(), payload));
            }
        }
    }

    // Ensure non-empty registry (some registries validate nonEmpty on older clients)
    if client_entries.is_empty() {
        for (vkey, _) in &client_spec.entries {
            let payload = if state.client_accepted_core_pack {
                None
            } else {
                maps.synced_entry_nbt(client_ver, &reg_name, vkey)
            };
            client_entries.push((vkey.clone(), payload));
        }
    }

    // Preserve strict `-1` map for `UpdateTags` and item enchantments before applying fallbacks
    state.tag_dynamic_maps.insert(reg_name.clone(), id_map.clone());

    // Resolve any `-1` entries to their semantic fallback for Play packets (chunks, damage events)
    let dripstone_cid = key_to_client_idx
        .get("minecraft:dripstone_caves")
        .copied()
        .unwrap_or(fallback_idx_for_client);
    for (i, slot) in id_map.iter_mut().enumerate() {
        if *slot < 0 {
            let key = &backend_entries[i].0;
            *slot = if key == "minecraft:sulfur_caves" {
                dripstone_cid
            } else {
                fallback_idx_for_client
            };
        }
    }
    state.dynamic_maps.insert(reg_name.clone(), id_map);

    // Encode translated `ClientboundRegistryData`
    write_str(out, &reg_name);
    write_varint(out, client_entries.len() as i32);
    for (k, nbt) in client_entries {
        write_str(out, &k);
        match nbt {
            Some(tag) => {
                write_bool(out, true);
                try_write_nbt(out, &tag)?;
            }
            None => write_bool(out, false),
        }
    }
    Ok(true)
}

fn is_vanilla_only_newer_entry(
    maps: &ViaMappings,
    backend_ver: ProtocolVersion,
    reg_name: &str,
    entry_key: &str,
) -> bool {
    maps.synced_registry(backend_ver, reg_name)
        .map(|spec| spec.key_to_pool.contains_key(entry_key))
        .unwrap_or(false)
}

/// Build any missing synced `RegistryData` packets required by `client_ver` that an older `backend_ver`
/// never sent before `FinishConfiguration` (ViaVersion forward path: `client_ver > backend_ver`,
/// or legacy combined `RegistryCodec` for `1.20.2..=1.20.4`).
pub fn build_missing_registries_before_finish(
    client_ver: ProtocolVersion,
    state: &mut ConfigState,
) -> Vec<(i32, Vec<u8>)> {
    let maps = ViaMappings::global();
    let Some(reg_pkt_id) = maps.config_s2c(client_ver, ConfigClientbound::RegistryData) else {
        return Vec::new();
    };
    if !client_ver.has_configuration_phase() {
        return Vec::new();
    }
    if client_ver <= ProtocolVersion::V1_20_3 {
        if state.registries_sent.contains("__legacy_codec__") {
            return Vec::new();
        }
        state.registries_sent.insert("__legacy_codec__".to_owned());
        let codec = build_legacy_registry_codec_nbt(client_ver);
        let mut body = Vec::with_capacity(16 * 1024);
        write_nbt(&mut body, &codec);
        return vec![(reg_pkt_id, body)];
    }
    let mut extra = Vec::new();
    for spec in maps.synced_registries(client_ver) {
        if state.registries_sent.contains(&spec.name) {
            continue;
        }
        let mut body = Vec::with_capacity(256);
        write_str(&mut body, &spec.name);
        write_varint(&mut body, spec.entries.len() as i32);
        for (key, _) in &spec.entries {
            write_str(&mut body, key);
            if state.client_accepted_core_pack {
                write_bool(&mut body, false);
            } else if let Some(tag) = maps.synced_entry_nbt(client_ver, &spec.name, key) {
                write_bool(&mut body, true);
                write_nbt(&mut body, &tag);
            } else {
                write_bool(&mut body, false);
            }
        }
        state.registries_sent.insert(spec.name.clone());
        extra.push((reg_pkt_id, body));
    }
    extra
}

/// Build a `ConfigState` mapping `V26_3` synced registries into `client_ver` synced registries
/// (for Limbo's `UpdateTags` and Play packet translation). Entries absent in `client_ver` map
/// to `-1` so `translate_update_tags` cleanly omits them while `map_dynamic` clamps to `0`.
pub fn build_limbo_config_state(client_ver: ProtocolVersion) -> ConfigState {
    let maps = ViaMappings::global();
    let mut state = ConfigState::default();

    for spec_src in maps.synced_registries(ProtocolVersion::V26_3) {
        if spec_src.name == "minecraft:dimension_type" {
            for (idx, (key, _)) in spec_src.entries.iter().enumerate() {
                if let Some(h) = maps.dimension_height(ProtocolVersion::V26_3, key) {
                    state.dimension_heights.insert(idx as i32, h);
                }
                state.dimension_id_to_name.insert(idx as i32, key.clone());
            }
        }
        let Some(spec_dst) = maps.synced_registry(client_ver, &spec_src.name) else {
            continue;
        };
        let mut dst_index: FxHashMap<&str, i32> =
            FxHashMap::with_capacity_and_hasher(spec_dst.entries.len(), Default::default());
        for (i, (k, _)) in spec_dst.entries.iter().enumerate() {
            dst_index.insert(k.as_str(), i as i32);
            if spec_src.name == "minecraft:dimension_type" {
                state.dimension_name_to_id.insert(k.clone(), i as i32);
            }
        }
        let map: Vec<i32> = spec_src
            .entries
            .iter()
            .map(|(k, _)| dst_index.get(k.as_str()).copied().unwrap_or(-1))
            .collect();
        state.tag_dynamic_maps.insert(spec_src.name.clone(), map.clone());
        state.dynamic_maps.insert(spec_src.name.clone(), map);
    }

    state
}

/// Build ALL vanilla `RegistryData` packets for `ver` (used by the built-in multi-version Rust Limbo!).
///
/// - `1.20.1 (763)`: returns empty (codec is embedded directly inside Play `Login`).
/// - `1.20.2..=1.20.4 (764..=765)`: returns the single combined `RegistryCodec` NBT packet.
/// - `1.20.5..=26.3 (766..=777)`: returns one per-registry `RegistryData` packet per synced registry.
pub fn build_all_vanilla_registries(ver: ProtocolVersion, use_known_pack: bool) -> Vec<(i32, Vec<u8>)> {
    if !ver.has_configuration_phase() {
        return Vec::new();
    }
    let maps = ViaMappings::global();
    let Some(reg_pkt_id) = maps.config_s2c(ver, ConfigClientbound::RegistryData) else {
        return Vec::new();
    };
    if ver <= ProtocolVersion::V1_20_3 {
        let codec = build_legacy_registry_codec_nbt(ver);
        let mut body = Vec::with_capacity(16 * 1024);
        write_nbt(&mut body, &codec);
        return vec![(reg_pkt_id, body)];
    }
    let mut out = Vec::new();
    for spec in maps.synced_registries(ver) {
        let mut body = Vec::with_capacity(512);
        write_str(&mut body, &spec.name);
        write_varint(&mut body, spec.entries.len() as i32);
        for (key, _) in &spec.entries {
            write_str(&mut body, key);
            if use_known_pack {
                write_bool(&mut body, false);
            } else if let Some(tag) = maps.synced_entry_nbt(ver, &spec.name, key) {
                write_bool(&mut body, true);
                write_nbt(&mut body, &tag);
            } else {
                write_bool(&mut body, false);
            }
        }
        out.push((reg_pkt_id, body));
    }
    out
}

/// Translate `UpdateTags` (shared between Configuration and Play!).
/// Filters registries unknown to `client_ver` and remaps numeric IDs inside every tag.
pub fn translate_update_tags(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    backend_ver: ProtocolVersion,
    client_ver: ProtocolVersion,
    state: &ConfigState,
) -> WireResult<()> {
    let maps = ViaMappings::global();
    let n_regs = read_count(r, 4096)?;
    type TagList = Vec<(String, Vec<i32>)>;
    let mut kept_regs: Vec<(String, TagList)> =
        Vec::with_capacity(bounded_cap(n_regs, r.len(), 2));

    for _ in 0..n_regs {
        let raw_reg = read_str(r)?;
        let reg_name = canonical_reg_name(&raw_reg);
        let n_tags = read_count(r, 65536)?;

        let static_kind = RegistryKind::from_name(&reg_name);
        let is_known_synced = maps.synced_registry(client_ver, &reg_name).is_some();
        let is_always_valid = matches!(
            reg_name.as_str(),
            "minecraft:block"
                | "minecraft:item"
                | "minecraft:fluid"
                | "minecraft:entity_type"
                | "minecraft:game_event"
                | "minecraft:point_of_interest_type"
        );
        // Filter static registries whose tags were introduced in later versions.
        let is_valid_static = static_kind.is_some()
            && (reg_name != "minecraft:potion" || client_ver >= ProtocolVersion::V26_3)
            && (reg_name != "minecraft:enchantment" || client_ver >= ProtocolVersion::V1_21)
            && (reg_name != "minecraft:data_component_type" || client_ver >= ProtocolVersion::V1_20_5)
            && (reg_name != "minecraft:map_decoration_type" || client_ver >= ProtocolVersion::V1_20_5);
        let keep_reg = is_always_valid || is_known_synced || is_valid_static;

        let mut tags = if keep_reg {
            Vec::with_capacity(bounded_cap(n_tags, r.len(), 2))
        } else {
            Vec::new()
        };

        for _ in 0..n_tags {
            let tag_name = read_str(r)?;
            let n_ids = read_count(r, 65536)?;
            let mut mapped_ids = if keep_reg {
                Vec::with_capacity(bounded_cap(n_ids, r.len(), 1))
            } else {
                Vec::new()
            };
            for _ in 0..n_ids {
                let id = read_varint(r)?;
                if !keep_reg {
                    continue;
                }
                if reg_name == "minecraft:game_event" {
                    // `minecraft:bounce` was inserted at protocol ID 9 in 26.3, shifting IDs >= 9.
                    if backend_ver >= ProtocolVersion::V26_3 && client_ver < ProtocolVersion::V26_3 {
                        if id == 9 {
                            continue;
                        }
                        mapped_ids.push(if id > 9 { id - 1 } else { id });
                    } else if backend_ver < ProtocolVersion::V26_3 && client_ver >= ProtocolVersion::V26_3 {
                        mapped_ids.push(if id >= 9 { id + 1 } else { id });
                    } else {
                        mapped_ids.push(id);
                    }
                } else if let Some(dyn_map) = state
                    .tag_dynamic_maps
                    .get(&reg_name)
                    .or_else(|| state.dynamic_maps.get(&reg_name))
                {
                    if id >= 0
                        && let Some(&m) = dyn_map.get(id as usize)
                        && m >= 0
                    {
                        mapped_ids.push(m);
                    }
                } else if let Some(kind) = static_kind {
                    if let Some(m) = maps.map_registry(kind, backend_ver, client_ver, id) {
                        mapped_ids.push(m);
                    }
                } else {
                    mapped_ids.push(id);
                }
            }
            if keep_reg {
                tags.push((tag_name, mapped_ids));
            }
        }
        if keep_reg {
            kept_regs.push((reg_name, tags));
        }
    }

    write_varint(out, kept_regs.len() as i32);
    for (reg_name, tags) in kept_regs {
        write_str(out, &reg_name);
        write_varint(out, tags.len() as i32);
        for (tag_name, ids) in tags {
            write_str(out, &tag_name);
            write_varint(out, ids.len() as i32);
            for id in ids {
                write_varint(out, id);
            }
        }
    }
    Ok(())
}

/// Translate one Configuration-phase clientbound packet (`backend -> client`).
pub fn translate_config_clientbound(
    raw_id: i32,
    body: &[u8],
    backend_ver: ProtocolVersion,
    client_ver: ProtocolVersion,
    state: &mut ConfigState,
) -> WireResult<Vec<(i32, Vec<u8>)>> {
    let maps = ViaMappings::global();
    let Some(canon_u16) = maps.raw_to_canonical(
        crate::Phase::Configuration,
        crate::Direction::Clientbound,
        backend_ver,
        raw_id,
    ) else {
        return Ok(Vec::new());
    };
    let Some(canon) = ConfigClientbound::from_u16(canon_u16) else {
        return Ok(Vec::new());
    };

    // Handle cross-version packets that don't have a direct same-named target ID first!
    let mut r = body;
    match canon {
        // Backend (`766+`) sends `SelectKnownPacks` to a `<=1.20.4` client that lacks it:
        // auto-queue an empty `ServerboundSelectKnownPacks` reply back to the backend so it sends full registries!
        ConfigClientbound::SelectKnownPacks if client_ver <= ProtocolVersion::V1_20_3 => {
            if let Some(skp_c2s) = maps.config_c2s(backend_ver, ConfigServerbound::SelectKnownPacks) {
                state.pending_backend_packets.push((skp_c2s, vec![0u8]));
            }
            return Ok(Vec::new());
        }
        // `ResourcePackPush` (765+) -> `ResourcePack` (764)
        ConfigClientbound::ResourcePackPush if client_ver == ProtocolVersion::V1_20_2 => {
            let Some(rp_id) = maps.config_s2c(client_ver, ConfigClientbound::ResourcePack) else {
                return Ok(Vec::new());
            };
            let _uuid = read_uuid(&mut r)?;
            let mut out = Vec::with_capacity(body.len());
            copy_str(&mut r, &mut out)?; // url
            copy_str(&mut r, &mut out)?; // hash
            write_bool(&mut out, read_bool(&mut r)?); // forced
            crate::text::copy_opt_text_nbt(&mut r, &mut out, backend_ver, client_ver)?;
            return Ok(vec![(rp_id, out)]);
        }
        // `ResourcePack` (764) -> `ResourcePackPush` (765+)
        ConfigClientbound::ResourcePack if client_ver >= ProtocolVersion::V1_20_3 => {
            let Some(push_id) = maps.config_s2c(client_ver, ConfigClientbound::ResourcePackPush) else {
                return Ok(Vec::new());
            };
            let url = read_str(&mut r)?;
            let hash = read_str(&mut r)?;
            let forced = read_bool(&mut r)?;
            let mut out = Vec::with_capacity(body.len() + 16);
            Uuid::new_v3(&Uuid::NAMESPACE_URL, url.as_bytes()).encode(&mut out);
            write_str(&mut out, &url);
            write_str(&mut out, &hash);
            write_bool(&mut out, forced);
            crate::text::copy_opt_text_nbt(&mut r, &mut out, backend_ver, client_ver)?;
            return Ok(vec![(push_id, out)]);
        }
        _ => {}
    }

    // Virtual Configuration absorption when `client_ver == V1_20 (763)` (no Configuration phase):
    if !client_ver.has_configuration_phase() {
        match canon {
            ConfigClientbound::RegistryData => {
                if backend_ver <= ProtocolVersion::V1_20_3 {
                    let codec = read_nbt(&mut r)?;
                    let _ = ingest_legacy_registry_codec(&codec, backend_ver, client_ver, state);
                } else {
                    let mut sink = Vec::new();
                    let _ = translate_s2c_registry_data(
                        &mut r,
                        &mut sink,
                        backend_ver,
                        client_ver,
                        state,
                    )?;
                }
            }
            ConfigClientbound::UpdateTags => {
                let mut out = Vec::with_capacity(body.len());
                translate_update_tags(&mut r, &mut out, backend_ver, client_ver, state)?;
                state.deferred_play_update_tags = Some(out);
            }
            ConfigClientbound::FinishConfiguration => {
                if let Some(fin_c2s) = maps.config_c2s(backend_ver, ConfigServerbound::FinishConfiguration) {
                    state.pending_backend_packets.push((fin_c2s, Vec::new()));
                }
            }
            ConfigClientbound::Ping => {
                if let Some(pong_c2s) = maps.config_c2s(backend_ver, ConfigServerbound::Pong) {
                    state.pending_backend_packets.push((pong_c2s, body.to_vec()));
                }
            }
            ConfigClientbound::KeepAlive => {
                if let Some(ka_c2s) = maps.config_c2s(backend_ver, ConfigServerbound::KeepAlive) {
                    state.pending_backend_packets.push((ka_c2s, body.to_vec()));
                }
            }
            _ => {}
        }
        return Ok(Vec::new());
    }

    // Drop packets that don't exist in `client_ver` (e.g. PostEffects on <=26.2, CodeOfConduct on <=1.21.8, Dialogs on <=1.21.5)
    let Some(dst_id) = maps.config_s2c(client_ver, canon) else {
        return Ok(Vec::new());
    };

    match canon {
        ConfigClientbound::SelectKnownPacks => {
            let mut out = Vec::with_capacity(64);
            translate_s2c_select_known_packs(&mut r, &mut out, client_ver)?;
            Ok(vec![(dst_id, out)])
        }
        ConfigClientbound::RegistryData => {
            if backend_ver <= ProtocolVersion::V1_20_3 {
                let codec = read_nbt(&mut r)?;
                if client_ver <= ProtocolVersion::V1_20_3 {
                    let _ = ingest_legacy_registry_codec(&codec, backend_ver, client_ver, state);
                    state.registries_sent.insert("__legacy_codec__".to_owned());
                    Ok(vec![(dst_id, body.to_vec())])
                } else {
                    Ok(ingest_legacy_registry_codec(&codec, backend_ver, client_ver, state))
                }
            } else {
                let mut out = Vec::with_capacity(body.len());
                if translate_s2c_registry_data(&mut r, &mut out, backend_ver, client_ver, state)? {
                    Ok(vec![(dst_id, out)])
                } else {
                    Ok(Vec::new())
                }
            }
        }
        ConfigClientbound::UpdateTags => {
            let mut out = Vec::with_capacity(body.len());
            translate_update_tags(&mut r, &mut out, backend_ver, client_ver, state)?;
            Ok(vec![(dst_id, out)])
        }
        ConfigClientbound::Disconnect => {
            if crate::text::needs_text_rewrite(backend_ver, client_ver) {
                let mut out = Vec::with_capacity(body.len() + 16);
                crate::text::copy_text_nbt(&mut r, &mut out, backend_ver, client_ver)?;
                Ok(vec![(dst_id, out)])
            } else {
                Ok(vec![(dst_id, body.to_vec())])
            }
        }
        ConfigClientbound::ResourcePackPush => {
            if !crate::text::needs_text_rewrite(backend_ver, client_ver) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let mut out = Vec::with_capacity(body.len() + 16);
            copy_bytes(&mut r, &mut out, 16)?; // uuid
            copy_str(&mut r, &mut out)?; // url
            copy_str(&mut r, &mut out)?; // hash
            write_bool(&mut out, read_bool(&mut r)?); // forced
            crate::text::copy_opt_text_nbt(&mut r, &mut out, backend_ver, client_ver)?;
            Ok(vec![(dst_id, out)])
        }
        ConfigClientbound::FinishConfiguration => {
            // Synthesize any required `client_ver` synced registries (or legacy RegistryCodec for 764..=765)
            let mut packets = if client_ver != backend_ver {
                build_missing_registries_before_finish(client_ver, state)
            } else {
                Vec::new()
            };
            packets.push((dst_id, body.to_vec()));
            Ok(packets)
        }
        _ => Ok(vec![(dst_id, body.to_vec())]),
    }
}

/// Translate `ClientInformation` body (shared between Configuration & Play C2S) across `763..=777`.
/// `1.21.2 (768)` added trailing `particle_status: VarInt`.
pub fn translate_client_information(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    let src_ps = src >= ProtocolVersion::V1_21_2;
    let dst_ps = dst >= ProtocolVersion::V1_21_2;
    if src_ps == dst_ps {
        out.extend_from_slice(r);
        return Ok(());
    }
    copy_str(r, out)?; // locale
    copy_bytes(r, out, 1)?; // view_distance
    write_varint(out, read_varint(r)?); // chat_mode
    copy_bytes(r, out, 2)?; // chat_colors, skin_parts
    write_varint(out, read_varint(r)?); // main_hand
    copy_bytes(r, out, 2)?; // text_filtering, allows_listing
    let ps = if src_ps { read_varint(r)? } else { 0 };
    if dst_ps {
        write_varint(out, ps);
    }
    Ok(())
}

/// Translate one Configuration-phase serverbound packet (`client -> backend`).
pub fn translate_config_serverbound(
    raw_id: i32,
    body: &[u8],
    client_ver: ProtocolVersion,
    backend_ver: ProtocolVersion,
    state: &mut ConfigState,
) -> WireResult<Vec<(i32, Vec<u8>)>> {
    let maps = ViaMappings::global();
    let Some(canon_u16) = maps.raw_to_canonical(
        crate::Phase::Configuration,
        crate::Direction::Serverbound,
        client_ver,
        raw_id,
    ) else {
        return Ok(Vec::new());
    };
    let Some(canon) = ConfigServerbound::from_u16(canon_u16) else {
        return Ok(Vec::new());
    };
    let Some(dst_id) = maps.config_c2s(backend_ver, canon) else {
        return Ok(Vec::new());
    };

    let mut r = body;
    match canon {
        ConfigServerbound::SelectKnownPacks => {
            let mut out = Vec::with_capacity(16);
            translate_c2s_select_known_packs(&mut r, &mut out, client_ver, state)?;
            Ok(vec![(dst_id, out)])
        }
        ConfigServerbound::ClientInformation => {
            let mut out = Vec::with_capacity(body.len() + 4);
            translate_client_information(&mut r, &mut out, client_ver, backend_ver)?;
            Ok(vec![(dst_id, out)])
        }
        ConfigServerbound::ResourcePack => {
            let src_uuid = client_ver >= ProtocolVersion::V1_20_3;
            let dst_uuid = backend_ver >= ProtocolVersion::V1_20_3;
            if src_uuid == dst_uuid {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let mut out = Vec::with_capacity(24);
            let uuid = if src_uuid { read_uuid(&mut r)? } else { Uuid::nil() };
            let status = read_varint(&mut r)?;
            if dst_uuid {
                uuid.encode(&mut out);
            }
            write_varint(&mut out, status);
            Ok(vec![(dst_id, out)])
        }
        _ => Ok(vec![(dst_id, body.to_vec())]),
    }
}
