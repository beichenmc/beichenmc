//! Configuration-phase protocol translator (`SelectKnownPacks`, `RegistryData`, `UpdateTags`,
//! `ResourcePack`/`ResourcePackPush`, `ClientInformation`, dialogs, `CodeOfConduct`, `PostEffects`)
//! for protocols `763 (1.20.1) ..= 778 (26.4)`.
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
    /// `minecraft:core:<ver>` packs offered by the backend in `ClientboundSelectKnownPacks`,
    /// echoed back when the client accepts its own `minecraft:core:<client_ver>` pack so the
    /// backend omits untouched vanilla registry NBT while still sending pack-new/replaced data.
    pub backend_core_packs: Vec<(String, String, String)>,
    /// Dynamic `backend_id -> client_id` maps for synced registries (notably `worldgen/biome`, `dimension_type`, `damage_type`).
    /// Entries removed in `client_ver` are mapped to a safe semantic fallback ID for Play packets.
    pub dynamic_maps: FxHashMap<String, Vec<i32>>,
    /// Strict `backend_id -> client_id` maps where entries absent in `client_ver` stay `-1`
    /// so `UpdateTags` and item enchantment lists cleanly omit removed entries instead of injecting fallback IDs.
    pub tag_dynamic_maps: FxHashMap<String, Vec<i32>>,
    /// Inverse `client_id -> backend_id` maps derived from strict `tag_dynamic_maps` so serverbound
    /// slots (`SetCreativeModeSlot`, `ContainerClick`) map client-synced registry IDs back cleanly.
    pub inverse_dynamic_maps: FxHashMap<String, Vec<i32>>,
    /// Backend `dimension_type` registry ID -> block height (e.g. 384 for overworld, 256 for nether/end).
    pub dimension_heights: FxHashMap<i32, usize>,
    /// Backend `dimension_type` registry ID -> minimum Y coordinate (e.g. -64 for overworld, 0 for nether/end).
    pub dimension_min_ys: FxHashMap<i32, i32>,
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
        self.backend_core_packs.clear();
        self.dynamic_maps.clear();
        self.tag_dynamic_maps.clear();
        self.inverse_dynamic_maps.clear();
        self.dimension_heights.clear();
        self.dimension_min_ys.clear();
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

    pub fn min_y_for_dim_name(&self, ver: ProtocolVersion, dim_key: &str) -> i32 {
        ViaMappings::global()
            .dimension_min_y(ver, dim_key)
            .unwrap_or_else(|| {
                if self.section_count_for_dim_name(ver, dim_key) >= 24 {
                    -64
                } else {
                    0
                }
            })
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

    /// Record a strict `backend_id -> client_id` dynamic registry map and precompute its exact
    /// inverse (`client_id -> backend_id`, skipping `-1` unmapped entries) for C2S slot translation.
    pub fn record_tag_dynamic_map(&mut self, reg_name: String, id_map: Vec<i32>) {
        let max_cid = id_map.iter().copied().filter(|&c| c >= 0).max();
        let mut inv = match max_cid {
            Some(m) if (m as usize) < 1_048_576 => vec![-1i32; m as usize + 1],
            _ => Vec::new(),
        };
        for (bid, &cid) in id_map.iter().enumerate() {
            if cid >= 0 && (cid as usize) < inv.len() && inv[cid as usize] < 0 {
                inv[cid as usize] = bid as i32;
            }
        }
        self.inverse_dynamic_maps.insert(reg_name.clone(), inv);
        self.tag_dynamic_maps.insert(reg_name, id_map);
    }

    /// Strict inverse dynamic mapping (`client_id -> backend_id`), returning `None` if the client ID
    /// is unmapped or out of range, or `Some(client_id)` if the registry was not remapped.
    pub fn unmap_dynamic_strict(&self, reg_name: &str, client_id: i32) -> Option<i32> {
        if client_id < 0 {
            return None;
        }
        let Some(v) = self.inverse_dynamic_maps.get(reg_name) else {
            return Some(client_id);
        };
        let mapped = *v.get(client_id as usize)?;
        (mapped >= 0).then_some(mapped)
    }

    /// Inverse dynamic mapping (`client_id -> backend_id`), clamping unmapped entries to `0`.
    pub fn unmap_dynamic(&self, reg_name: &str, client_id: i32) -> i32 {
        if client_id < 0 {
            return 0;
        }
        let Some(v) = self.inverse_dynamic_maps.get(reg_name) else {
            return client_id;
        };
        v.get(client_id as usize)
            .copied()
            .map(|m| m.max(0))
            .unwrap_or(0)
    }

    pub fn map_dynamic(&self, reg_name: &str, backend_id: i32) -> i32 {
        if backend_id < 0 {
            return 0;
        }
        let Some(v) = self.dynamic_maps.get(reg_name) else {
            return backend_id;
        };
        v.get(backend_id as usize)
            .copied()
            .map(|m| m.max(0))
            .unwrap_or(0)
    }

    pub fn section_count_for_dim(&self, backend_dim_type_id: i32) -> usize {
        self.dimension_heights
            .get(&backend_dim_type_id)
            .map(|h| (*h / 16).max(1))
            .unwrap_or(24)
    }

    pub fn min_y_for_dim(&self, backend_dim_type_id: i32) -> i32 {
        self.dimension_min_ys
            .get(&backend_dim_type_id)
            .copied()
            .unwrap_or_else(|| {
                if self.section_count_for_dim(backend_dim_type_id) >= 24 {
                    -64
                } else {
                    0
                }
            })
    }
}

/// Zero-allocation directional view over [`ConfigState`] dynamic registry maps.
#[derive(Clone, Copy)]
pub struct DynamicMapView<'a> {
    cfg: &'a ConfigState,
    reverse: bool,
}

impl<'a> DynamicMapView<'a> {
    #[inline]
    pub fn forward(cfg: &'a ConfigState) -> Self {
        Self { cfg, reverse: false }
    }

    #[inline]
    pub fn reverse(cfg: &'a ConfigState) -> Self {
        Self { cfg, reverse: true }
    }

    #[inline]
    pub fn raw(self) -> &'a ConfigState {
        self.cfg
    }

    #[inline]
    pub fn map_dynamic(self, reg_name: &str, id: i32) -> i32 {
        if self.reverse {
            self.cfg.unmap_dynamic(reg_name, id)
        } else {
            self.cfg.map_dynamic(reg_name, id)
        }
    }

    #[inline]
    pub fn map_dynamic_strict(self, reg_name: &str, id: i32) -> Option<i32> {
        if self.reverse {
            self.cfg.unmap_dynamic_strict(reg_name, id)
        } else {
            self.cfg.map_dynamic_strict(reg_name, id)
        }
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
        ProtocolVersion::V26_4 | ProtocolVersion::V26_4_1 => &["26.4.1", "26.4"],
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
                    let min_y = elem
                        .as_ref()
                        .and_then(|t| t.as_compound())
                        .and_then(|c| c.get_int("min_y"))
                        .or_else(|| maps.dimension_min_y(backend_ver, &key))
                        .unwrap_or(if h >= 384 { -64 } else { 0 });
                    state.dimension_heights.insert(id, h);
                    state.dimension_min_ys.insert(id, min_y);
                    state.dimension_id_to_name.insert(id, key.clone());
                }
                parsed.push((id, key, elem));
            }
        }
        parsed.sort_by_key(|(id, _, _)| *id);

        let Some(client_spec) = maps.synced_registry(client_ver, &reg_name) else {
            continue;
        };
        let mut client_idx_by_key: FxHashMap<String, i32> = FxHashMap::default();
        let mut client_entries: Vec<(String, Option<Tag>)> =
            Vec::with_capacity(client_spec.entries.len());
        for (i, (k, _)) in client_spec.entries.iter().enumerate() {
            client_idx_by_key.insert(k.clone(), i as i32);
            if reg_name == "minecraft:dimension_type" {
                state.dimension_name_to_id.insert(k.clone(), i as i32);
            }
            if client_ver >= ProtocolVersion::V1_20_5 {
                let payload = if state.client_accepted_core_pack {
                    None
                } else {
                    maps.synced_entry_nbt(client_ver, &reg_name, k)
                };
                client_entries.push((k.clone(), payload));
            }
        }

        // Preserve and sanitize custom server entries (non-vanilla or custom datapack entries)
        // when upgrading a `<= 1.20.4` backend registry codec to a `>= 1.20.5` client.
        if client_ver >= ProtocolVersion::V1_20_5 {
            for (_bid, key, elem) in &parsed {
                if key.is_empty()
                    || client_idx_by_key.contains_key(key.as_str())
                    || is_vanilla_only_newer_entry(maps, backend_ver, &reg_name, key)
                {
                    continue;
                }
                let cid = client_entries.len() as i32;
                client_idx_by_key.insert(key.clone(), cid);
                if reg_name == "minecraft:dimension_type" {
                    state.dimension_name_to_id.insert(key.clone(), cid);
                }
                let payload = match elem.clone() {
                    Some(mut tag) => {
                        if backend_ver != client_ver {
                            sanitize_registry_entry_nbt(&reg_name, &mut tag, backend_ver, client_ver);
                        }
                        Some(tag)
                    }
                    None => client_spec
                        .entries
                        .first()
                        .and_then(|(k, _)| maps.synced_entry_nbt(client_ver, &reg_name, k)),
                };
                client_entries.push((key.clone(), payload));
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
        state.record_tag_dynamic_map(reg_name.clone(), id_map.clone());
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
            write_varint(&mut body, client_entries.len() as i32);
            for (k, nbt_opt) in &client_entries {
                write_str(&mut body, k);
                if let Some(tag) = nbt_opt {
                    write_bool(&mut body, true);
                    write_nbt(&mut body, tag);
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
    translate_s2c_select_known_packs_inner(r, out, client_ver, None)
}

fn translate_s2c_select_known_packs_inner(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    client_ver: ProtocolVersion,
    mut state: Option<&mut ConfigState>,
) -> WireResult<()> {
    let n = read_count(r, 4096)?;
    let core_vers = core_pack_versions(client_ver);
    let mut packs = Vec::with_capacity(bounded_cap(n, r.len(), 3).max(core_vers.len()));
    let mut saw_core = false;
    if let Some(st) = state.as_deref_mut() {
        st.backend_core_packs.clear();
    }
    for _ in 0..n {
        let ns = read_str(r)?;
        let id = read_str(r)?;
        let ver = read_str(r)?;
        if ns == "minecraft" && id == "core" {
            if let Some(st) = state.as_deref_mut() {
                st.backend_core_packs.push((ns, id, ver));
            }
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
/// Record whether the client accepted its native `minecraft:core` pack. When accepted, echo back
/// the backend's offered `minecraft:core:<backend_ver>` pack(s) so the backend omits untouched
/// vanilla registry NBT (while still transmitting pack-new and pack-replaced entries).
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
    if accepted_core && !state.backend_core_packs.is_empty() {
        write_varint(out, state.backend_core_packs.len() as i32);
        for (ns, id, ver) in &state.backend_core_packs {
            write_str(out, ns);
            write_str(out, id);
            write_str(out, ver);
        }
    } else {
        // Client did not accept core pack (or backend offered none): request full registry data.
        write_varint(out, 0);
    }
    Ok(())
}

/// Compare a server-sent `NETWORK_CODEC` NBT tag (`btag`) against `beichen-via`'s full JSON-derived
/// vanilla reference (`vanilla_tag`).
///
/// Vanilla's `NETWORK_CODEC` strips server-only fields (e.g., `spawn_conditions`, `natural_mob_spawns`,
/// `snow_golem_melts`) and uses typed NBT primitives (`Byte`/`Short`/`IntArray`/`Float`) where JSON
/// stores numbers/arrays. Every field present in `btag` must exist and match numerically/structurally
/// in `vanilla_tag`; any extra or modified field marks the entry as datapack-replaced.
fn nbt_matches_vanilla_subset(btag: &Tag, vanilla_tag: &Tag) -> bool {
    match (btag, vanilla_tag) {
        (Tag::End, Tag::End) => true,
        (Tag::String(a), Tag::String(b)) => a == b || canonical_reg_name(a) == canonical_reg_name(b),
        (
            Tag::Byte(_) | Tag::Short(_) | Tag::Int(_) | Tag::Long(_) | Tag::Float(_) | Tag::Double(_),
            Tag::Byte(_) | Tag::Short(_) | Tag::Int(_) | Tag::Long(_) | Tag::Float(_) | Tag::Double(_),
        ) => {
            if let (Some(ai), Some(bi)) = (tag_as_i64(btag), tag_as_i64(vanilla_tag)) {
                ai == bi
            } else if let (Some(af), Some(bf)) = (btag.as_f64(), vanilla_tag.as_f64()) {
                (af - bf).abs() <= 1e-5 * af.abs().max(bf.abs()).max(1.0)
            } else {
                false
            }
        }
        (Tag::Compound(bc), Tag::Compound(vc)) => {
            for (k, bv) in bc.iter() {
                let Some(vv) = vc.get(k) else {
                    return false;
                };
                if !nbt_matches_vanilla_subset(bv, vv) {
                    return false;
                }
            }
            true
        }
        (Tag::List(bl), Tag::List(vl)) => {
            bl.0.len() == vl.0.len()
                && bl
                    .0
                    .iter()
                    .zip(vl.0.iter())
                    .all(|(b, v)| nbt_matches_vanilla_subset(b, v))
        }
        (Tag::IntArray(ba), Tag::List(vl)) => {
            ba.len() == vl.0.len()
                && ba
                    .iter()
                    .zip(vl.0.iter())
                    .all(|(&b, v)| tag_as_i64(v) == Some(i64::from(b)))
        }
        (Tag::ByteArray(ba), Tag::List(vl)) => {
            ba.len() == vl.0.len()
                && ba
                    .iter()
                    .zip(vl.0.iter())
                    .all(|(&b, v)| tag_as_i64(v) == Some(i64::from(b)))
        }
        (Tag::LongArray(ba), Tag::List(vl)) => {
            ba.len() == vl.0.len()
                && ba
                    .iter()
                    .zip(vl.0.iter())
                    .all(|(&b, v)| tag_as_i64(v) == Some(b))
        }
        (Tag::IntArray(a), Tag::IntArray(b)) => a == b,
        (Tag::ByteArray(a), Tag::ByteArray(b)) => a == b,
        (Tag::LongArray(a), Tag::LongArray(b)) => a == b,
        _ => btag == vanilla_tag,
    }
}

#[inline]
fn tag_as_i64(t: &Tag) -> Option<i64> {
    match *t {
        Tag::Byte(v) => Some(i64::from(v)),
        Tag::Short(v) => Some(i64::from(v)),
        Tag::Int(v) => Some(i64::from(v)),
        Tag::Long(v) => Some(v),
        _ => None,
    }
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
            let min_y = nbt
                .as_ref()
                .and_then(|t| match t {
                    Tag::Compound(c) => match c.get("min_y") {
                        Some(Tag::Int(y)) => Some(*y),
                        Some(Tag::Short(y)) => Some(i32::from(*y)),
                        Some(Tag::Byte(y)) => Some(i32::from(*y)),
                        _ => None,
                    },
                    _ => None,
                })
                .or_else(|| maps.dimension_min_y(backend_ver, &key))
                .unwrap_or(if height >= 384 { -64 } else { 0 });
            state.dimension_heights.insert(idx as i32, height);
            state.dimension_min_ys.insert(idx as i32, min_y);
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
        state.record_tag_dynamic_map(reg_name.clone(), id_map.clone());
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
        let ice_fallback = client_idx_by_key
            .get("minecraft:ice_spikes")
            .or_else(|| client_idx_by_key.get("minecraft:frozen_peaks"))
            .copied()
            .unwrap_or(fallback);
        for (i, slot) in id_map.iter_mut().enumerate() {
            if *slot < 0 {
                *slot = match backend_entries[i].0.as_str() {
                    "minecraft:sulfur_caves" => dripstone,
                    "minecraft:ice_caves" => ice_fallback,
                    _ => fallback,
                };
            }
            if reg_name == "minecraft:dimension_type" {
                state
                    .dimension_name_to_id
                    .entry(backend_entries[i].0.clone())
                    .or_insert(*slot);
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
            let pack_replaced = backend_nbt.as_ref().is_some_and(|btag| {
                maps.synced_entry_nbt(backend_ver, &reg_name, key)
                    .as_ref()
                    .is_none_or(|vanilla_tag| !nbt_matches_vanilla_subset(btag, vanilla_tag))
            });
            let payload = if pack_replaced {
                backend_nbt.clone().map(|mut tag| {
                    if backend_ver != client_ver {
                        sanitize_registry_entry_nbt(&reg_name, &mut tag, backend_ver, client_ver);
                    }
                    tag
                })
            } else if state.client_accepted_core_pack {
                None
            } else {
                maps.synced_entry_nbt(client_ver, &reg_name, key).or_else(|| {
                    backend_nbt.clone().map(|mut tag| {
                        if backend_ver != client_ver {
                            sanitize_registry_entry_nbt(&reg_name, &mut tag, backend_ver, client_ver);
                        }
                        tag
                    })
                })
            };
            client_entries.push((key.clone(), payload));
            id_map.push(cid);
        } else if is_vanilla_only_newer_entry(maps, backend_ver, &reg_name, key) {
            // Entry exists in vanilla `backend_ver` (e.g. `minecraft:sulfur_caves` biome in 26.2+)
            // but not in vanilla `client_ver`: map to a safe existing client entry ID!
            id_map.push(-1); // resolved right below once all entries are indexed
        } else {
            // Custom server entry (non-vanilla namespace or custom datapack entry): keep and
            // translate/sanitize its NBT schema for `client_ver`!
            let cid = client_entries.len() as i32;
            key_to_client_idx.insert(key.clone(), cid);
            if reg_name == "minecraft:dimension_type" {
                state.dimension_name_to_id.insert(key.clone(), cid);
            }
            let payload = match backend_nbt.clone() {
                Some(mut tag) => {
                    if backend_ver != client_ver {
                        sanitize_registry_entry_nbt(&reg_name, &mut tag, backend_ver, client_ver);
                    }
                    Some(tag)
                }
                None => maps.synced_entry_nbt(client_ver, &reg_name, &client_spec.entries[0].0),
            };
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
    state.record_tag_dynamic_map(reg_name.clone(), id_map.clone());

    // Resolve any `-1` entries to their semantic fallback for Play packets (chunks, damage events)
    let dripstone_cid = key_to_client_idx
        .get("minecraft:dripstone_caves")
        .copied()
        .unwrap_or(fallback_idx_for_client);
    let ice_cid = key_to_client_idx
        .get("minecraft:ice_spikes")
        .or_else(|| key_to_client_idx.get("minecraft:frozen_peaks"))
        .copied()
        .unwrap_or(fallback_idx_for_client);
    for (i, slot) in id_map.iter_mut().enumerate() {
        if *slot < 0 {
            *slot = match backend_entries[i].0.as_str() {
                "minecraft:sulfur_caves" => dripstone_cid,
                "minecraft:ice_caves" => ice_cid,
                _ => fallback_idx_for_client,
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

/// Build a `ConfigState` mapping `V26_4` synced registries into `client_ver` synced registries
/// (for Limbo's `UpdateTags` and Play packet translation). Entries absent in `client_ver` map
/// to `-1` so `translate_update_tags` cleanly omits them while `map_dynamic` clamps to `0`.
pub fn build_limbo_config_state(client_ver: ProtocolVersion) -> ConfigState {
    build_config_state_between(ProtocolVersion::V26_4, client_ver)
}

/// Build a `ConfigState` mapping `src_ver` synced registries into `client_ver` synced registries.
pub fn build_config_state_between(
    src_ver: ProtocolVersion,
    client_ver: ProtocolVersion,
) -> ConfigState {
    let maps = ViaMappings::global();
    let mut state = ConfigState::default();

    for spec_src in maps.synced_registries(src_ver) {
        if spec_src.name == "minecraft:dimension_type" {
            for (idx, (key, _)) in spec_src.entries.iter().enumerate() {
                if let Some(h) = maps.dimension_height(src_ver, key) {
                    state.dimension_heights.insert(idx as i32, h);
                }
                if let Some(y) = maps.dimension_min_y(src_ver, key) {
                    state.dimension_min_ys.insert(idx as i32, y);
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
        state.record_tag_dynamic_map(spec_src.name.clone(), map.clone());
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
                } else if reg_name == "minecraft:fluid" {
                    // 26.4 removed `flowing_water` (1) and `flowing_lava` (3):
                    //   <=26.3: 0=empty, 1=flowing_water, 2=water, 3=flowing_lava, 4=lava
                    //   >=26.4: 0=empty, 1=water, 2=lava
                    if backend_ver >= ProtocolVersion::V26_4 && client_ver < ProtocolVersion::V26_4 {
                        match id {
                            0 => mapped_ids.push(0),
                            1 => {
                                mapped_ids.push(1);
                                mapped_ids.push(2);
                            }
                            2 => {
                                mapped_ids.push(3);
                                mapped_ids.push(4);
                            }
                            _ => {}
                        }
                    } else if backend_ver < ProtocolVersion::V26_4 && client_ver >= ProtocolVersion::V26_4 {
                        let mapped = match id {
                            0 => Some(0),
                            1 | 2 => Some(1),
                            3 | 4 => Some(2),
                            _ => None,
                        };
                        if let Some(m) = mapped && !mapped_ids.contains(&m) {
                            mapped_ids.push(m);
                        }
                    } else {
                        mapped_ids.push(id);
                    }
                } else if reg_name == "minecraft:point_of_interest_type" {
                    // 26.4 swapped `test_instance` (19 <-> 20) and `lightning_rod` (20 <-> 19).
                    if (backend_ver >= ProtocolVersion::V26_4) != (client_ver >= ProtocolVersion::V26_4) {
                        mapped_ids.push(match id {
                            19 => 20,
                            20 => 19,
                            other => other,
                        });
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

    // Synthesize legacy tags removed in newer protocols so older clients (`1.21.4..=1.21.10`, etc.)
    // do not fail `handleConfigurationFinished()` when their local `minecraft:core` pack references
    // tags dropped or renamed by a newer backend (`1.21.11+` / `26.x`).
    if backend_ver > client_ver {
        synthesize_legacy_tags(maps, client_ver, &mut kept_regs);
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

fn ensure_legacy_tag(tags: &mut Vec<(String, Vec<i32>)>, canonical_tag: &str, ids: Vec<i32>) {
    if !tags.iter().any(|(name, _)| canonical_reg_name(name) == canonical_tag) {
        tags.push((canonical_tag.to_owned(), ids));
    }
}

fn resolve_static_tag_ids(
    maps: &ViaMappings,
    kind: RegistryKind,
    ver: ProtocolVersion,
    names: &[&str],
) -> Vec<i32> {
    names
        .iter()
        .filter_map(|name| maps.registry_id_by_name(kind, ver, name))
        .collect()
}

fn resolve_biome_tag_ids(maps: &ViaMappings, ver: ProtocolVersion, names: &[&str]) -> Vec<i32> {
    let Some(spec) = maps.synced_registry(ver, "minecraft:worldgen/biome") else {
        return Vec::new();
    };
    names
        .iter()
        .filter_map(|name| {
            let full = canonical_reg_name(name);
            spec.entries
                .iter()
                .position(|(k, _)| k == &full)
                .map(|idx| idx as i32)
        })
        .collect()
}

fn synthesize_legacy_tags(
    maps: &ViaMappings,
    client_ver: ProtocolVersion,
    kept_regs: &mut [(String, Vec<(String, Vec<i32>)>)],
) {
    for (reg_name, tags) in kept_regs.iter_mut() {
        match reg_name.as_str() {
            "minecraft:item" => {
                // `1.21.11` split `#minecraft:enchantable/sword` into `enchantable/melee_weapon` +
                // `enchantable/sweeping`. Vanilla `1.21..=1.21.10` enchantments strictly require it.
                if client_ver < ProtocolVersion::V1_21_11 {
                    let sword_ids = tags
                        .iter()
                        .find(|(n, _)| {
                            matches!(
                                canonical_reg_name(n).as_str(),
                                "minecraft:enchantable/melee_weapon"
                                    | "minecraft:enchantable/sweeping"
                                    | "minecraft:swords"
                            )
                        })
                        .map(|(_, ids)| ids.clone())
                        .unwrap_or_else(|| {
                            resolve_static_tag_ids(
                                maps,
                                RegistryKind::Item,
                                client_ver,
                                &[
                                    "minecraft:wooden_sword",
                                    "minecraft:stone_sword",
                                    "minecraft:copper_sword",
                                    "minecraft:iron_sword",
                                    "minecraft:golden_sword",
                                    "minecraft:diamond_sword",
                                    "minecraft:netherite_sword",
                                ],
                            )
                        });
                    ensure_legacy_tag(tags, "minecraft:enchantable/sword", sword_ids);
                }

                // `#minecraft:dyeable` & `#minecraft:brewing_fuel` migrated to data components in newer releases.
                let dyeable_ids = resolve_static_tag_ids(
                    maps,
                    RegistryKind::Item,
                    client_ver,
                    &[
                        "minecraft:leather_helmet",
                        "minecraft:leather_chestplate",
                        "minecraft:leather_leggings",
                        "minecraft:leather_boots",
                        "minecraft:leather_horse_armor",
                        "minecraft:wolf_armor",
                    ],
                );
                ensure_legacy_tag(tags, "minecraft:dyeable", dyeable_ids);

                let fuel_ids = resolve_static_tag_ids(
                    maps,
                    RegistryKind::Item,
                    client_ver,
                    &["minecraft:blaze_powder"],
                );
                ensure_legacy_tag(tags, "minecraft:brewing_fuel", fuel_ids);

                // `1.21` (`767`) removed `#minecraft:music_discs`.
                if client_ver <= ProtocolVersion::V1_20_5 {
                    let mut disc_ids = tags
                        .iter()
                        .find(|(n, _)| canonical_reg_name(n) == "minecraft:creeper_drop_music_discs")
                        .map(|(_, ids)| ids.clone())
                        .unwrap_or_else(|| {
                            resolve_static_tag_ids(
                                maps,
                                RegistryKind::Item,
                                client_ver,
                                &[
                                    "minecraft:music_disc_13",
                                    "minecraft:music_disc_cat",
                                    "minecraft:music_disc_blocks",
                                    "minecraft:music_disc_chirp",
                                    "minecraft:music_disc_far",
                                    "minecraft:music_disc_mall",
                                    "minecraft:music_disc_mellohi",
                                    "minecraft:music_disc_stal",
                                    "minecraft:music_disc_strad",
                                    "minecraft:music_disc_ward",
                                    "minecraft:music_disc_11",
                                    "minecraft:music_disc_wait",
                                ],
                            )
                        });
                    for extra in resolve_static_tag_ids(
                        maps,
                        RegistryKind::Item,
                        client_ver,
                        &[
                            "minecraft:music_disc_otherside",
                            "minecraft:music_disc_5",
                            "minecraft:music_disc_pigstep",
                            "minecraft:music_disc_relic",
                        ],
                    ) {
                        if !disc_ids.contains(&extra) {
                            disc_ids.push(extra);
                        }
                    }
                    ensure_legacy_tag(tags, "minecraft:music_discs", disc_ids);
                }

                // `1.21.4` (`769`) removed `#minecraft:tall_flowers`.
                if client_ver <= ProtocolVersion::V1_21_2 {
                    let tall_flower_ids = resolve_static_tag_ids(
                        maps,
                        RegistryKind::Item,
                        client_ver,
                        &[
                            "minecraft:sunflower",
                            "minecraft:lilac",
                            "minecraft:peony",
                            "minecraft:rose_bush",
                            "minecraft:pitcher_plant",
                        ],
                    );
                    ensure_legacy_tag(tags, "minecraft:tall_flowers", tall_flower_ids);
                }
            }
            "minecraft:block" => {
                // `26.1` (`775`) renamed `#minecraft:bamboo_plantable_on` -> `#minecraft:supports_bamboo`
                // and `#minecraft:mushroom_grow_block` -> `#minecraft:overrides_mushroom_light_requirement`.
                if client_ver <= ProtocolVersion::V1_21_11 {
                    let mut bamboo_ids = tags
                        .iter()
                        .find(|(n, _)| canonical_reg_name(n) == "minecraft:supports_bamboo")
                        .map(|(_, ids)| ids.clone())
                        .unwrap_or_else(|| {
                            resolve_static_tag_ids(
                                maps,
                                RegistryKind::Block,
                                client_ver,
                                &[
                                    "minecraft:sand",
                                    "minecraft:red_sand",
                                    "minecraft:dirt",
                                    "minecraft:coarse_dirt",
                                    "minecraft:podzol",
                                    "minecraft:rooted_dirt",
                                    "minecraft:grass_block",
                                    "minecraft:mycelium",
                                    "minecraft:mud",
                                    "minecraft:moss_block",
                                    "minecraft:pale_moss_block",
                                    "minecraft:gravel",
                                    "minecraft:suspicious_sand",
                                    "minecraft:suspicious_gravel",
                                    "minecraft:muddy_mangrove_roots",
                                ],
                            )
                        });
                    for extra in resolve_static_tag_ids(
                        maps,
                        RegistryKind::Block,
                        client_ver,
                        &["minecraft:bamboo", "minecraft:bamboo_sapling"],
                    ) {
                        if !bamboo_ids.contains(&extra) {
                            bamboo_ids.push(extra);
                        }
                    }
                    ensure_legacy_tag(tags, "minecraft:bamboo_plantable_on", bamboo_ids);

                    let mushroom_ids = tags
                        .iter()
                        .find(|(n, _)| {
                            canonical_reg_name(n) == "minecraft:overrides_mushroom_light_requirement"
                        })
                        .map(|(_, ids)| ids.clone())
                        .unwrap_or_else(|| {
                            resolve_static_tag_ids(
                                maps,
                                RegistryKind::Block,
                                client_ver,
                                &[
                                    "minecraft:mycelium",
                                    "minecraft:podzol",
                                    "minecraft:crimson_nylium",
                                    "minecraft:warped_nylium",
                                ],
                            )
                        });
                    ensure_legacy_tag(tags, "minecraft:mushroom_grow_block", mushroom_ids);
                }

                // `1.21.5` renamed `#minecraft:dead_bush_may_place_on` -> `#minecraft:dry_vegetation_may_place_on`.
                if client_ver <= ProtocolVersion::V1_21_4 {
                    let dead_bush_ids = tags
                        .iter()
                        .find(|(n, _)| {
                            canonical_reg_name(n) == "minecraft:dry_vegetation_may_place_on"
                        })
                        .map(|(_, ids)| ids.clone())
                        .unwrap_or_else(|| {
                            resolve_static_tag_ids(
                                maps,
                                RegistryKind::Block,
                                client_ver,
                                &[
                                    "minecraft:sand",
                                    "minecraft:red_sand",
                                    "minecraft:suspicious_sand",
                                    "minecraft:dirt",
                                    "minecraft:coarse_dirt",
                                    "minecraft:podzol",
                                    "minecraft:rooted_dirt",
                                    "minecraft:mud",
                                    "minecraft:terracotta",
                                    "minecraft:white_terracotta",
                                    "minecraft:orange_terracotta",
                                    "minecraft:magenta_terracotta",
                                    "minecraft:light_blue_terracotta",
                                    "minecraft:yellow_terracotta",
                                    "minecraft:lime_terracotta",
                                    "minecraft:pink_terracotta",
                                    "minecraft:gray_terracotta",
                                    "minecraft:light_gray_terracotta",
                                    "minecraft:cyan_terracotta",
                                    "minecraft:purple_terracotta",
                                    "minecraft:blue_terracotta",
                                    "minecraft:brown_terracotta",
                                    "minecraft:green_terracotta",
                                    "minecraft:red_terracotta",
                                    "minecraft:black_terracotta",
                                ],
                            )
                        });
                    ensure_legacy_tag(tags, "minecraft:dead_bush_may_place_on", dead_bush_ids);
                }
            }
            "minecraft:worldgen/biome" => {
                // `1.21.11` migrated 5 biome tags into Environment Attributes.
                if client_ver < ProtocolVersion::V1_21_11 {
                    ensure_legacy_tag(
                        tags,
                        "minecraft:has_closer_water_fog",
                        resolve_biome_tag_ids(
                            maps,
                            client_ver,
                            &["minecraft:swamp", "minecraft:mangrove_swamp"],
                        ),
                    );
                    ensure_legacy_tag(
                        tags,
                        "minecraft:increased_fire_burnout",
                        resolve_biome_tag_ids(
                            maps,
                            client_ver,
                            &[
                                "minecraft:jungle",
                                "minecraft:sparse_jungle",
                                "minecraft:bamboo_jungle",
                                "minecraft:swamp",
                                "minecraft:mangrove_swamp",
                                "minecraft:mushroom_fields",
                            ],
                        ),
                    );
                    ensure_legacy_tag(
                        tags,
                        "minecraft:plays_underwater_music",
                        resolve_biome_tag_ids(
                            maps,
                            client_ver,
                            &[
                                "minecraft:ocean",
                                "minecraft:deep_ocean",
                                "minecraft:cold_ocean",
                                "minecraft:deep_cold_ocean",
                                "minecraft:frozen_ocean",
                                "minecraft:deep_frozen_ocean",
                                "minecraft:lukewarm_ocean",
                                "minecraft:deep_lukewarm_ocean",
                                "minecraft:warm_ocean",
                                "minecraft:river",
                                "minecraft:frozen_river",
                            ],
                        ),
                    );
                    ensure_legacy_tag(
                        tags,
                        "minecraft:snow_golem_melts",
                        resolve_biome_tag_ids(
                            maps,
                            client_ver,
                            &[
                                "minecraft:badlands",
                                "minecraft:eroded_badlands",
                                "minecraft:wooded_badlands",
                                "minecraft:desert",
                                "minecraft:savanna",
                                "minecraft:savanna_plateau",
                                "minecraft:windswept_savanna",
                                "minecraft:nether_wastes",
                                "minecraft:soul_sand_valley",
                                "minecraft:crimson_forest",
                                "minecraft:warped_forest",
                                "minecraft:basalt_deltas",
                            ],
                        ),
                    );
                    ensure_legacy_tag(
                        tags,
                        "minecraft:without_patrol_spawns",
                        resolve_biome_tag_ids(maps, client_ver, &["minecraft:mushroom_fields"]),
                    );
                }
            }
            _ => {}
        }
    }
}

/// Translate one Configuration-phase clientbound packet (`backend -> client`).
pub fn translate_config_clientbound(
    raw_id: i32,
    body: &[u8],
    backend_ver: ProtocolVersion,
    client_ver: ProtocolVersion,
    state: &mut ConfigState,
) -> WireResult<Vec<(i32, Vec<u8>)>> {
    if matches!(
        (backend_ver, client_ver),
        (ProtocolVersion::V26_4, ProtocolVersion::V26_4_1)
            | (ProtocolVersion::V26_4_1, ProtocolVersion::V26_4)
    ) {
        return Ok(vec![(raw_id, body.to_vec())]);
    }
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
        // Backend (`1.21.9+`) sends `CodeOfConduct` to a `<=1.21.8` client that lacks it:
        // auto-queue unit `AcceptCodeOfConduct` back to the backend so Configuration does not stall.
        ConfigClientbound::CodeOfConduct if client_ver < ProtocolVersion::V1_21_9 => {
            if let Some(acc_c2s) = maps.config_c2s(backend_ver, ConfigServerbound::AcceptCodeOfConduct) {
                state.pending_backend_packets.push((acc_c2s, Vec::new()));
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
            translate_s2c_select_known_packs_inner(&mut r, &mut out, client_ver, Some(state))?;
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
        ConfigClientbound::ServerLinks => {
            if !crate::text::needs_text_rewrite(backend_ver, client_ver) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let mut out = Vec::with_capacity(body.len() + 16);
            translate_server_links(&mut r, &mut out, backend_ver, client_ver)?;
            Ok(vec![(dst_id, out)])
        }
        ConfigClientbound::ShowDialog => {
            if !crate::text::needs_text_rewrite(backend_ver, client_ver) {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let mut tag = read_nbt(&mut r)?;
            sanitize_dialog_nbt(&mut tag, backend_ver, client_ver, 0);
            let mut out = Vec::with_capacity(body.len() + 16);
            try_write_nbt(&mut out, &tag)?;
            Ok(vec![(dst_id, out)])
        }
        ConfigClientbound::Transfer => {
            let src_264 = backend_ver >= ProtocolVersion::V26_4;
            let dst_264 = client_ver >= ProtocolVersion::V26_4;
            if src_264 == dst_264 {
                return Ok(vec![(dst_id, body.to_vec())]);
            }
            let mut out = Vec::with_capacity(body.len() + 8);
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
                write_varint(&mut out, 0); // empty properties map
            }
            Ok(vec![(dst_id, out)])
        }
        ConfigClientbound::Commands => {
            if client_ver < ProtocolVersion::V26_4 {
                return Ok(Vec::new());
            }
            let mut out = Vec::with_capacity(body.len());
            crate::commands::translate_commands(&mut r, &mut out, backend_ver, client_ver)?;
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
    if matches!(
        (client_ver, backend_ver),
        (ProtocolVersion::V26_4, ProtocolVersion::V26_4_1)
            | (ProtocolVersion::V26_4_1, ProtocolVersion::V26_4)
    ) {
        if client_ver < backend_ver
            && maps.raw_to_canonical(
                crate::Phase::Configuration,
                crate::Direction::Serverbound,
                client_ver,
                raw_id,
            ) == Some(ConfigServerbound::CustomPayload as u16)
            && crate::play::mod_list_exceeds_779_caps(body)
        {
            return Ok(Vec::new());
        }
        return Ok(vec![(raw_id, body.to_vec())]);
    }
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
        ConfigServerbound::CustomPayload => {
            if client_ver < ProtocolVersion::V26_4_1
                && backend_ver >= ProtocolVersion::V26_4_1
                && crate::play::mod_list_exceeds_779_caps(body)
            {
                return Ok(Vec::new());
            }
            Ok(vec![(dst_id, body.to_vec())])
        }
        _ => Ok(vec![(dst_id, body.to_vec())]),
    }
}

// ============================================================================
// Custom RegistryData NBT Schema Sanitization (`1.20.1 ..= 26.3`)
// ============================================================================

const MAX_REG_NBT_DEPTH: usize = 32;

/// Translate and sanitize a custom synced-registry entry NBT compound from `src` to `dst`
/// so custom server/datapack entries (`dimension_type`, `worldgen/biome`, `timeline`,
/// `enchantment`, `painting_variant`, `wolf_variant`, `wolf_sound_variant`, trims, etc.)
/// decode cleanly across all supported protocol versions (`1.20.1 ..= 26.3`).
pub fn sanitize_registry_entry_nbt(
    reg_name: &str,
    tag: &mut Tag,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) {
    if src == dst {
        return;
    }
    let Tag::Compound(root) = tag else {
        return;
    };
    let canon = canonical_reg_name(reg_name);
    match canon.as_str() {
        "minecraft:dimension_type" => sanitize_dimension_type(root, src, dst),
        "minecraft:worldgen/biome" => sanitize_biome(root, src, dst),
        "minecraft:timeline" => sanitize_timeline(root, src, dst),
        "minecraft:enchantment" => sanitize_enchantment(root, src, dst),
        "minecraft:dialog" => sanitize_dialog_compound(root, src, dst, 0),
        "minecraft:painting_variant" => sanitize_painting_variant(root, src, dst),
        "minecraft:jukebox_song" => {
            if let Some(desc) = root.get_mut("description") {
                crate::text::translate_text_tag(desc, src, dst);
            }
        }
        "minecraft:trim_material" => sanitize_trim_material(root, src, dst),
        "minecraft:trim_pattern" => sanitize_trim_pattern(root, src, dst),
        "minecraft:wolf_variant" => sanitize_wolf_variant(root, src, dst),
        "minecraft:wolf_sound_variant" => sanitize_wolf_sound_variant(root, src, dst),
        "minecraft:cat_variant"
        | "minecraft:chicken_variant"
        | "minecraft:cow_variant"
        | "minecraft:pig_variant"
        | "minecraft:frog_variant"
        | "minecraft:zombie_nautilus_variant" => {
            if dst < ProtocolVersion::V26_1 {
                root.remove("baby_asset_id");
            } else if !root.contains_key("baby_asset_id")
                && let Some(asset) = root.get_str("asset_id").map(str::to_owned)
            {
                root.put_str("baby_asset_id", asset);
            }
        }
        _ => {}
    }
}

/// Translate `ServerLinks` (`ConfigClientbound::ServerLinks` & `PlayClientbound::ServerLinks`).
pub(crate) fn translate_server_links(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    let n = read_count(r, 1024)?;
    write_varint(out, n as i32);
    for _ in 0..n {
        let is_builtin = read_bool(r)?;
        write_bool(out, is_builtin);
        if is_builtin {
            write_varint(out, read_varint(r)?);
        } else {
            crate::text::copy_text_nbt(r, out, src, dst)?;
        }
        copy_str(r, out)?; // url
    }
    Ok(())
}

/// Sanitize a `Dialog` NBT tree (`ConfigClientbound::ShowDialog`, `PlayClientbound::ShowDialog`,
/// and `minecraft:dialog` `RegistryData`) so embedded text components (e.g. `1.21.9+` `object`
/// components) and nested item stacks decode cleanly on `1.21.6..=1.21.8` clients.
pub(crate) fn sanitize_dialog_nbt(
    tag: &mut Tag,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    depth: usize,
) {
    if depth >= MAX_REG_NBT_DEPTH {
        return;
    }
    match tag {
        Tag::Compound(c) => sanitize_dialog_compound(c, src, dst, depth),
        Tag::List(list) => {
            for item in &mut list.0 {
                sanitize_dialog_nbt(item, src, dst, depth + 1);
            }
        }
        _ => {}
    }
}

fn sanitize_dialog_compound(
    c: &mut Compound,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    depth: usize,
) {
    if depth >= MAX_REG_NBT_DEPTH {
        return;
    }
    for text_key in ["title", "external_title", "label", "tooltip", "contents"] {
        if let Some(t) = c.get_mut(text_key) {
            crate::text::translate_text_tag(t, src, dst);
        }
    }
    if let Some(desc) = c.get_mut("description") {
        match desc {
            Tag::Compound(dc) if dc.contains_key("contents") => {
                sanitize_dialog_compound(dc, src, dst, depth + 1);
            }
            other => crate::text::translate_text_tag(other, src, dst),
        }
    }
    if let Some(Tag::Compound(item)) = c.get_mut("item")
        && let Some(raw_id) = item.get_str("id").map(str::to_owned)
    {
        let maps = ViaMappings::global();
        let canon = canonical_reg_name(&raw_id);
        if maps.registry_id_by_name(RegistryKind::Item, dst, &canon).is_none() {
            let mapped = maps
                .registry_id_by_name(RegistryKind::Item, src, &canon)
                .and_then(|sid| maps.map_registry(RegistryKind::Item, src, dst, sid))
                .and_then(|did| maps.registry_name(RegistryKind::Item, dst, did))
                .unwrap_or("minecraft:stone");
            item.put_str("id", mapped);
        }
        if dst < src {
            item.remove("components");
        }
    }
    for key in ["body", "inputs", "actions", "action", "exit_action", "yes", "no", "dialogs"] {
        if let Some(v) = c.get_mut(key) {
            sanitize_dialog_nbt(v, src, dst, depth + 1);
        }
    }
}

fn tag_bool(t: &Tag) -> Option<bool> {
    match t {
        Tag::Byte(b) => Some(*b != 0),
        Tag::Int(i) => Some(*i != 0),
        _ => None,
    }
}

fn parse_color_int(t: &Tag) -> Option<i32> {
    match t {
        Tag::Int(v) => Some(*v & 0x00FF_FFFF),
        Tag::Long(v) => Some((*v as i32) & 0x00FF_FFFF),
        Tag::String(s) => {
            let hex = s.trim().strip_prefix('#')?;
            if hex.len() == 6 {
                u32::from_str_radix(hex, 16).ok().map(|v| (v & 0x00FF_FFFF) as i32)
            } else if hex.len() == 8 {
                u32::from_str_radix(hex, 16).ok().map(|v| (v & 0x00FF_FFFF) as i32)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn format_rgb_hex(rgb: i32) -> String {
    format!("#{:06x}", (rgb as u32) & 0x00FF_FFFF)
}

fn unwrap_attr_value(t: &Tag) -> &Tag {
    if let Tag::Compound(c) = t
        && let Some(arg) = c.get("argument")
    {
        return arg;
    }
    t
}

fn is_env_attr_supported(key: &str, dst: ProtocolVersion) -> bool {
    let bare = key.strip_prefix("minecraft:").unwrap_or(key);
    match bare {
        "visual/ambient_light_color" => dst >= ProtocolVersion::V26_1,
        "gameplay/straw_bed_rule"
        | "gameplay/creature_world_gen_spawn_probability"
        | "gameplay/natural_mob_spawns" => dst >= ProtocolVersion::V26_3,
        "visual/has_sky_occluder" => dst >= ProtocolVersion::V26_4,
        _ => true,
    }
}

/// Sanitize an `attributes` or timeline `tracks` compound containing environment attributes.
fn sanitize_environment_attributes(
    attrs: &mut Compound,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) {
    let unsupported: Vec<String> = attrs
        .keys()
        .filter(|k| !is_env_attr_supported(k, dst))
        .cloned()
        .collect();
    for k in unsupported {
        attrs.remove(&k);
    }

    for (key, val) in attrs.iter_mut() {
        let bare = key.strip_prefix("minecraft:").unwrap_or(key);
        match bare {
            "gameplay/bed_rule" => sanitize_bed_rule_value(val, src, dst),
            "visual/ambient_particles" | "visual/default_dripstone_particle" => {
                sanitize_nbt_particles(val, src, dst, 0);
            }
            _ => {
                // Timeline tracks or custom attributes may also hold particle payloads in keyframes.
                sanitize_nbt_particles(val, src, dst, 0);
            }
        }
    }
}

fn sanitize_bed_rule_value(val: &mut Tag, src: ProtocolVersion, dst: ProtocolVersion) {
    let Tag::Compound(c) = val else {
        return;
    };
    if let Some(arg) = c.get_mut("argument") {
        sanitize_bed_rule_value(arg, src, dst);
        return;
    }
    if let Some(Tag::List(kfs)) = c.get_mut("keyframes") {
        for kf in &mut kfs.0 {
            if let Tag::Compound(kc) = kf
                && let Some(v) = kc.get_mut("value")
            {
                sanitize_bed_rule_value(v, src, dst);
            }
        }
        return;
    }
    if src >= ProtocolVersion::V26_3 && dst < ProtocolVersion::V26_3 {
        if let Some(v) = c.remove("destroy_on_use") {
            c.insert("explodes", v);
        }
        c.remove("destroy_on_leave");
    } else if src < ProtocolVersion::V26_3 && dst >= ProtocolVersion::V26_3
        && let Some(v) = c.remove("explodes")
    {
        c.insert("destroy_on_use", v);
    }
    if let Some(err) = c.get_mut("error_message") {
        crate::text::translate_text_tag(err, src, dst);
    }
}

/// Recursively sanitize NBT particle options (`{type: "minecraft:...", ...}`), block states,
/// and item references inside registry NBT (biomes, dimension attributes, timelines, enchantments).
fn sanitize_nbt_particles(
    tag: &mut Tag,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    depth: usize,
) {
    if depth >= MAX_REG_NBT_DEPTH {
        return;
    }
    let maps = ViaMappings::global();
    match tag {
        Tag::Compound(c) => {
            if let Some(raw_ty) = c.get_str("type").map(str::to_owned) {
                let canon_ty = canonical_reg_name(&raw_ty);
                if maps
                    .registry_id_by_name(RegistryKind::ParticleType, src, &canon_ty)
                    .is_some()
                    || matches!(
                        canon_ty.as_str(),
                        "minecraft:red_poplar_leaves"
                            | "minecraft:orange_poplar_leaves"
                            | "minecraft:yellow_poplar_leaves"
                    )
                {
                    sanitize_single_particle_compound(c, &canon_ty, src, dst);
                }
            }
            for (_, v) in c.iter_mut() {
                sanitize_nbt_particles(v, src, dst, depth + 1);
            }
        }
        Tag::List(list) => {
            for item in &mut list.0 {
                sanitize_nbt_particles(item, src, dst, depth + 1);
            }
        }
        _ => {}
    }
}

fn sanitize_single_particle_compound(
    c: &mut Compound,
    canon_ty: &str,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) {
    let maps = ViaMappings::global();
    // 26.3 poplar leaf particles -> tinted_leaves (1.21.5..=26.2) / cherry_leaves (<=1.21.4)
    if src >= ProtocolVersion::V26_3 && dst < ProtocolVersion::V26_3 {
        let leaf_color: Option<i32> = match canon_ty {
            "minecraft:red_poplar_leaves" => Some(0xFF_B83227u32 as i32),
            "minecraft:orange_poplar_leaves" => Some(0xFF_E07A22u32 as i32),
            "minecraft:yellow_poplar_leaves" => Some(0xFF_E5C138u32 as i32),
            _ => None,
        };
        if let Some(argb) = leaf_color {
            if dst >= ProtocolVersion::V1_21_5 {
                c.put_str("type", "minecraft:tinted_leaves");
                c.put_int("color", argb);
            } else {
                c.put_str("type", "minecraft:cherry_leaves");
                c.remove("color");
            }
            return;
        }
    }

    // Check if the particle type exists in `dst`; if not, remap via registry table or fall back to ash.
    if maps
        .registry_id_by_name(RegistryKind::ParticleType, dst, canon_ty)
        .is_none()
    {
        let mapped_name = maps
            .registry_id_by_name(RegistryKind::ParticleType, src, canon_ty)
            .and_then(|sid| maps.map_registry(RegistryKind::ParticleType, src, dst, sid))
            .and_then(|did| maps.registry_name(RegistryKind::ParticleType, dst, did))
            .map(str::to_owned);
        if let Some(name) = mapped_name {
            c.put_str("type", name);
        } else {
            c.put_str("type", "minecraft:ash");
            for field in [
                "block_state",
                "item",
                "color",
                "scale",
                "power",
                "duration",
                "destination",
                "arrival_in_ticks",
                "roll",
                "target",
                "from_color",
                "to_color",
                "delay",
            ] {
                c.remove(field);
            }
            return;
        }
    }

    // Sanitize block_state payload on block-bearing particles so unknown blocks/properties don't fail decode.
    if let Some(bs) = c.get_mut("block_state") {
        sanitize_nbt_block_state(bs, src, dst);
    }
    if let Some(it) = c.get_mut("item") {
        sanitize_nbt_item_ref(it, src, dst);
    }
}

fn sanitize_nbt_block_state(bs: &mut Tag, src: ProtocolVersion, dst: ProtocolVersion) {
    let maps = ViaMappings::global();
    match bs {
        Tag::String(name) => {
            let canon = canonical_reg_name(name);
            if maps.registry_id_by_name(RegistryKind::Block, dst, &canon).is_none() {
                let mapped = maps
                    .registry_id_by_name(RegistryKind::Block, src, &canon)
                    .and_then(|sid| maps.map_registry(RegistryKind::Block, src, dst, sid))
                    .and_then(|did| maps.registry_name(RegistryKind::Block, dst, did))
                    .unwrap_or("minecraft:stone");
                *name = mapped.to_owned();
            }
        }
        Tag::Compound(c) => {
            if let Some(raw_name) = c.get_str("Name").map(str::to_owned) {
                let canon = canonical_reg_name(&raw_name);
                if maps.registry_id_by_name(RegistryKind::Block, dst, &canon).is_none() {
                    let mapped = maps
                        .registry_id_by_name(RegistryKind::Block, src, &canon)
                        .and_then(|sid| maps.map_registry(RegistryKind::Block, src, dst, sid))
                        .and_then(|did| maps.registry_name(RegistryKind::Block, dst, did))
                        .unwrap_or("minecraft:stone");
                    c.put_str("Name", mapped);
                    c.remove("Properties");
                }
            }
        }
        _ => {}
    }
}

fn sanitize_nbt_item_ref(it: &mut Tag, src: ProtocolVersion, dst: ProtocolVersion) {
    let maps = ViaMappings::global();
    match it {
        Tag::String(name) => {
            let canon = canonical_reg_name(name);
            if maps.registry_id_by_name(RegistryKind::Item, dst, &canon).is_none() {
                let mapped = maps
                    .registry_id_by_name(RegistryKind::Item, src, &canon)
                    .and_then(|sid| maps.map_registry(RegistryKind::Item, src, dst, sid))
                    .and_then(|did| maps.registry_name(RegistryKind::Item, dst, did))
                    .unwrap_or("minecraft:stone");
                *name = mapped.to_owned();
            }
        }
        Tag::Compound(c) => {
            if let Some(raw_id) = c.get_str("id").map(str::to_owned) {
                let canon = canonical_reg_name(&raw_id);
                if maps.registry_id_by_name(RegistryKind::Item, dst, &canon).is_none() {
                    let mapped = maps
                        .registry_id_by_name(RegistryKind::Item, src, &canon)
                        .and_then(|sid| maps.map_registry(RegistryKind::Item, src, dst, sid))
                        .and_then(|did| maps.registry_name(RegistryKind::Item, dst, did))
                        .unwrap_or("minecraft:stone");
                    c.put_str("id", mapped);
                }
            }
        }
        _ => {}
    }
}

fn sanitize_dimension_type(root: &mut Compound, src: ProtocolVersion, dst: ProtocolVersion) {
    let src_env = src >= ProtocolVersion::V1_21_11;
    let dst_env = dst >= ProtocolVersion::V1_21_11;

    match (src_env, dst_env) {
        (true, false) => {
            // Downgrade 1.21.11+ environment-attribute schema -> <=1.21.10 flat fields
            let skybox = root.get_str("skybox").unwrap_or("overworld").to_owned();
            let has_fixed_time = root.get("has_fixed_time").and_then(tag_bool).unwrap_or(false);
            let attrs = root.remove("attributes");
            let attrs_c = attrs.as_ref().and_then(Tag::as_compound);

            let bed_works = attrs_c
                .and_then(|a| a.get("minecraft:gameplay/bed_rule"))
                .map(unwrap_attr_value)
                .and_then(Tag::as_compound)
                .and_then(|b| b.get_str("can_sleep"))
                .map(|s| s != "never")
                .unwrap_or(skybox != "none" && skybox != "end");
            let respawn_anchor_works = attrs_c
                .and_then(|a| a.get("minecraft:gameplay/respawn_anchor_works"))
                .map(unwrap_attr_value)
                .and_then(tag_bool)
                .unwrap_or(false);
            let ultrawarm = attrs_c
                .and_then(|a| a.get("minecraft:gameplay/water_evaporates"))
                .map(unwrap_attr_value)
                .and_then(tag_bool)
                .unwrap_or(false);
            let piglin_safe = attrs_c
                .and_then(|a| a.get("minecraft:gameplay/piglins_zombify"))
                .map(unwrap_attr_value)
                .and_then(tag_bool)
                .map(|z| !z)
                .unwrap_or(false);
            let has_raids = attrs_c
                .and_then(|a| a.get("minecraft:gameplay/can_start_raid"))
                .map(unwrap_attr_value)
                .and_then(tag_bool)
                .unwrap_or(true);
            let cloud_height = attrs_c
                .and_then(|a| a.get("minecraft:visual/cloud_height"))
                .map(unwrap_attr_value)
                .and_then(Tag::as_f64)
                .map(|v| v.round() as i32);

            let effects = match skybox.as_str() {
                "none" => "minecraft:the_nether",
                "end" => "minecraft:the_end",
                _ => "minecraft:overworld",
            };
            root.put_str("effects", effects);
            root.put_byte("natural", i8::from(!has_fixed_time));
            root.put_byte("bed_works", i8::from(bed_works));
            root.put_byte("respawn_anchor_works", i8::from(respawn_anchor_works));
            root.put_byte("ultrawarm", i8::from(ultrawarm));
            root.put_byte("piglin_safe", i8::from(piglin_safe));
            root.put_byte("has_raids", i8::from(has_raids));
            if has_fixed_time {
                let ft = if skybox == "none" { 18000i64 } else { 6000i64 };
                root.put_long("fixed_time", ft);
            }
            if dst >= ProtocolVersion::V1_21_6
                && let Some(ch) = cloud_height
            {
                root.put_int("cloud_height", ch);
            }
            for k in [
                "skybox",
                "cardinal_light",
                "has_fixed_time",
                "timelines",
                "default_clock",
                "has_ender_dragon_fight",
            ] {
                root.remove(k);
            }
        }
        (false, true) => {
            // Upgrade <=1.21.10 flat dimension_type -> 1.21.11+ environment-attribute schema
            let effects = root
                .remove("effects")
                .and_then(|t| t.as_str().map(str::to_owned))
                .unwrap_or_else(|| "minecraft:overworld".to_owned());
            let bed_works = root.remove("bed_works").and_then(|t| tag_bool(&t)).unwrap_or(true);
            let respawn_anchor = root
                .remove("respawn_anchor_works")
                .and_then(|t| tag_bool(&t))
                .unwrap_or(false);
            let ultrawarm = root.remove("ultrawarm").and_then(|t| tag_bool(&t)).unwrap_or(false);
            let piglin_safe = root.remove("piglin_safe").and_then(|t| tag_bool(&t)).unwrap_or(false);
            let has_raids = root.remove("has_raids").and_then(|t| tag_bool(&t)).unwrap_or(true);
            let _natural = root.remove("natural");
            let had_fixed_time = root.remove("fixed_time").is_some();
            let cloud_height = root.remove("cloud_height").and_then(|t| t.as_f64());

            let (skybox, cardinal_light, timelines) = match effects.as_str() {
                "minecraft:the_nether" => (Some("none"), Some("nether"), "#minecraft:in_nether"),
                "minecraft:the_end" => (Some("end"), None, "#minecraft:in_end"),
                _ => (None, None, "#minecraft:in_overworld"),
            };
            if let Some(sb) = skybox {
                root.put_str("skybox", sb);
            }
            if let Some(cl) = cardinal_light {
                root.put_str("cardinal_light", cl);
            }
            if had_fixed_time {
                root.put_byte("has_fixed_time", 1);
            }
            if !root.contains_key("timelines") {
                root.put_str("timelines", timelines);
            }

            let mut attrs = Compound::new();
            let mut bed_rule = Compound::new();
            if bed_works {
                bed_rule.put_str("can_set_spawn", "always");
                bed_rule.put_str("can_sleep", "when_dark");
            } else {
                bed_rule.put_str("can_set_spawn", "never");
                bed_rule.put_str("can_sleep", "never");
                if dst >= ProtocolVersion::V26_3 {
                    bed_rule.put_byte("destroy_on_use", 1);
                } else {
                    bed_rule.put_byte("explodes", 1);
                }
            }
            attrs.insert("minecraft:gameplay/bed_rule", Tag::Compound(bed_rule));
            attrs.put_byte("minecraft:gameplay/respawn_anchor_works", i8::from(respawn_anchor));
            if ultrawarm {
                attrs.put_byte("minecraft:gameplay/water_evaporates", 1);
                attrs.put_byte("minecraft:gameplay/fast_lava", 1);
                attrs.put_byte("minecraft:gameplay/snow_golem_melts", 1);
            }
            if piglin_safe {
                attrs.put_byte("minecraft:gameplay/piglins_zombify", 0);
            }
            if !has_raids {
                attrs.put_byte("minecraft:gameplay/can_start_raid", 0);
            }
            if let Some(ch) = cloud_height {
                attrs.put_float("minecraft:visual/cloud_height", ch as f32);
            }
            root.insert("attributes", Tag::Compound(attrs));

            if dst >= ProtocolVersion::V26_1 {
                let is_end = skybox == Some("end");
                root.put_byte("has_ender_dragon_fight", i8::from(is_end));
                if skybox != Some("none") {
                    root.put_str(
                        "default_clock",
                        if is_end { "minecraft:the_end" } else { "minecraft:overworld" },
                    );
                }
            }
        }
        (true, true) => {
            if let Some(Tag::Compound(attrs)) = root.get_mut("attributes") {
                sanitize_environment_attributes(attrs, src, dst);
            }
            if dst < ProtocolVersion::V26_1 {
                root.remove("default_clock");
                root.remove("has_ender_dragon_fight");
            } else if src < ProtocolVersion::V26_1 {
                let skybox = root.get_str("skybox").unwrap_or("overworld");
                let is_end = skybox == "end";
                let is_none = skybox == "none";
                if !root.contains_key("has_ender_dragon_fight") {
                    root.put_byte("has_ender_dragon_fight", i8::from(is_end));
                }
                if !is_none && !root.contains_key("default_clock") {
                    root.put_str(
                        "default_clock",
                        if is_end { "minecraft:the_end" } else { "minecraft:overworld" },
                    );
                }
            }
        }
        (false, false) => {
            if dst < ProtocolVersion::V1_21_6 {
                root.remove("cloud_height");
            }
        }
    }
    // Coerce core dimension_type numeric fields to vanilla DFU `NbtOps` types
    // (`TAG_Int` / `TAG_Float` / `TAG_Double`) so strict decoders never reject
    // narrowed `Byte`/`Short` tags on custom or fallback entries.
    for int_key in ["height", "logical_height", "min_y", "monster_spawn_block_light_limit"] {
        let coerced = match root.get(int_key) {
            Some(Tag::Byte(v)) => Some(i32::from(*v)),
            Some(Tag::Short(v)) => Some(i32::from(*v)),
            Some(Tag::Long(v)) => i32::try_from(*v).ok(),
            _ => None,
        };
        if let Some(i) = coerced {
            root.put_int(int_key, i);
        }
    }
    if let Some(v) = root.get("ambient_light").and_then(Tag::as_f64)
        && !matches!(root.get("ambient_light"), Some(Tag::Float(_)))
    {
        root.put_float("ambient_light", v as f32);
    }
    if let Some(v) = root.get("coordinate_scale").and_then(Tag::as_f64)
        && !matches!(root.get("coordinate_scale"), Some(Tag::Double(_)))
    {
        root.put_double("coordinate_scale", v);
    }
}

fn sanitize_biome(root: &mut Compound, src: ProtocolVersion, dst: ProtocolVersion) {
    let src_env = src >= ProtocolVersion::V1_21_11;
    let dst_env = dst >= ProtocolVersion::V1_21_11;

    match (src_env, dst_env) {
        (true, false) => {
            let attrs = root.remove("attributes");
            let attrs_c = attrs.as_ref().and_then(Tag::as_compound);

            if src >= ProtocolVersion::V26_3
                && let Some(prob) = attrs_c
                    .and_then(|a| a.get("minecraft:gameplay/creature_world_gen_spawn_probability"))
                    .map(unwrap_attr_value)
                    .and_then(Tag::as_f64)
            {
                root.put_float("creature_spawn_probability", prob as f32);
            }

            let fog = attrs_c
                .and_then(|a| a.get("minecraft:visual/fog_color"))
                .map(unwrap_attr_value)
                .and_then(parse_color_int)
                .unwrap_or(12638463);
            let sky = attrs_c
                .and_then(|a| a.get("minecraft:visual/sky_color"))
                .map(unwrap_attr_value)
                .and_then(parse_color_int)
                .unwrap_or(7907327);
            let water_fog = attrs_c
                .and_then(|a| a.get("minecraft:visual/water_fog_color"))
                .map(unwrap_attr_value)
                .and_then(parse_color_int)
                .unwrap_or(329011);

            if !matches!(root.get("effects"), Some(Tag::Compound(_))) {
                root.insert("effects", Tag::Compound(Compound::new()));
            }
            if let Some(Tag::Compound(eff)) = root.get_mut("effects") {
                // 1.21.11+ encodes biome effect colors as `#rrggbb` hex strings (`ExtraCodecs.STRING_RGB_COLOR`),
                // whereas <=1.21.10 (`1.21.6`) strictly requires `TAG_Int` RGB integers!
                for color_key in ["water_color", "grass_color", "foliage_color", "dry_foliage_color"] {
                    if let Some(existing) = eff.get(color_key)
                        && !matches!(existing, Tag::Int(_))
                        && let Some(rgb) = parse_color_int(existing)
                    {
                        eff.put_int(color_key, rgb);
                    }
                }
                if !eff.contains_key("water_color") {
                    eff.put_int("water_color", 4159204);
                }
                eff.put_int("fog_color", fog);
                eff.put_int("sky_color", sky);
                eff.put_int("water_fog_color", water_fog);

                if dst < ProtocolVersion::V1_21_5 {
                    eff.remove("dry_foliage_color");
                }
                if dst >= ProtocolVersion::V1_21_4
                    && let Some(vol) = attrs_c
                        .and_then(|a| a.get("minecraft:audio/music_volume"))
                        .map(unwrap_attr_value)
                        .and_then(Tag::as_f64)
                {
                    eff.put_float("music_volume", vol as f32);
                }
                if let Some(Tag::Compound(amb)) = attrs_c
                    .and_then(|a| a.get("minecraft:audio/ambient_sounds"))
                    .map(unwrap_attr_value)
                {
                    if let Some(l) = amb.get("loop") {
                        eff.insert("ambient_sound", l.clone());
                    }
                    if let Some(m) = amb.get("mood") {
                        eff.insert("mood_sound", m.clone());
                    }
                    if let Some(Tag::List(adds)) = amb.get("additions")
                        && let Some(first) = adds.0.first()
                    {
                        eff.insert("additions_sound", first.clone());
                    }
                }
                if let Some(Tag::Compound(bg)) = attrs_c
                    .and_then(|a| a.get("minecraft:audio/background_music"))
                    .map(unwrap_attr_value)
                    && let Some(def_music) = bg.get("default")
                {
                    if dst >= ProtocolVersion::V1_21_4 {
                        let mut entry = Compound::new();
                        entry.insert("data", def_music.clone());
                        entry.put_int("weight", 1);
                        eff.insert("music", Tag::List(List(vec![Tag::Compound(entry)])));
                    } else {
                        eff.insert("music", def_music.clone());
                    }
                }
                if let Some(Tag::List(parts)) = attrs_c
                    .and_then(|a| a.get("minecraft:visual/ambient_particles"))
                    .map(unwrap_attr_value)
                    && let Some(Tag::Compound(first)) = parts.0.first()
                    && let Some(mut p) = first.get("particle").cloned()
                {
                    sanitize_nbt_particles(&mut p, src, dst, 0);
                    let mut pcomp = Compound::new();
                    pcomp.insert("options", p);
                    pcomp.put_float(
                        "probability",
                        first.get("probability").and_then(Tag::as_f64).unwrap_or(0.01) as f32,
                    );
                    eff.insert("particle", Tag::Compound(pcomp));
                }
            }
        }
        (false, true) => {
            let mut attrs = Compound::new();
            if let Some(Tag::Compound(eff)) = root.get_mut("effects") {
                if let Some(fog) = eff.remove("fog_color").and_then(|t| parse_color_int(&t)) {
                    attrs.put_str("minecraft:visual/fog_color", format_rgb_hex(fog));
                }
                if let Some(sky) = eff.remove("sky_color").and_then(|t| parse_color_int(&t)) {
                    attrs.put_str("minecraft:visual/sky_color", format_rgb_hex(sky));
                }
                if let Some(wf) = eff.remove("water_fog_color").and_then(|t| parse_color_int(&t)) {
                    attrs.put_str("minecraft:visual/water_fog_color", format_rgb_hex(wf));
                }
                if let Some(vol) = eff.remove("music_volume") {
                    attrs.insert("minecraft:audio/music_volume", vol);
                }
                let mut amb = Compound::new();
                if let Some(s) = eff.remove("ambient_sound") {
                    amb.insert("loop", s);
                }
                if let Some(m) = eff.remove("mood_sound") {
                    amb.insert("mood", m);
                }
                if let Some(a) = eff.remove("additions_sound") {
                    amb.insert("additions", Tag::List(List(vec![a])));
                }
                if !amb.is_empty() {
                    attrs.insert("minecraft:audio/ambient_sounds", Tag::Compound(amb));
                }
                if let Some(music) = eff.remove("music") {
                    let single = match music {
                        Tag::List(mut list) => list
                            .0
                            .drain(..)
                            .next()
                            .and_then(|t| match t {
                                Tag::Compound(mut mc) => mc.remove("data"),
                                _ => None,
                            }),
                        other => Some(other),
                    };
                    if let Some(m) = single {
                        let mut bg = Compound::new();
                        bg.insert("default", m);
                        attrs.insert("minecraft:audio/background_music", Tag::Compound(bg));
                    }
                }
                if let Some(Tag::Compound(mut p)) = eff.remove("particle")
                    && let Some(mut opts) = p.remove("options")
                {
                    sanitize_nbt_particles(&mut opts, src, dst, 0);
                    let mut entry = Compound::new();
                    entry.insert("particle", opts);
                    entry.put_float(
                        "probability",
                        p.get("probability").and_then(Tag::as_f64).unwrap_or(0.01) as f32,
                    );
                    attrs.insert(
                        "minecraft:visual/ambient_particles",
                        Tag::List(List(vec![Tag::Compound(entry)])),
                    );
                }
                if !eff.contains_key("water_color") {
                    eff.put_int("water_color", 4159204);
                }
            }
            if dst >= ProtocolVersion::V26_3
                && let Some(prob) = root.remove("creature_spawn_probability")
            {
                attrs.insert("minecraft:gameplay/creature_world_gen_spawn_probability", prob);
            }
            if !attrs.is_empty() {
                root.insert("attributes", Tag::Compound(attrs));
            }
        }
        (true, true) => {
            if src >= ProtocolVersion::V26_3 && dst < ProtocolVersion::V26_3 {
                if let Some(Tag::Compound(attrs)) = root.get_mut("attributes")
                    && let Some(prob) =
                        attrs.remove("minecraft:gameplay/creature_world_gen_spawn_probability")
                    && let Some(f) = unwrap_attr_value(&prob).as_f64()
                {
                    root.put_float("creature_spawn_probability", f as f32);
                }
            } else if src < ProtocolVersion::V26_3 && dst >= ProtocolVersion::V26_3
                && let Some(prob) = root.remove("creature_spawn_probability")
            {
                if !matches!(root.get("attributes"), Some(Tag::Compound(_))) {
                    root.insert("attributes", Tag::Compound(Compound::new()));
                }
                if let Some(Tag::Compound(attrs)) = root.get_mut("attributes") {
                    attrs.insert("minecraft:gameplay/creature_world_gen_spawn_probability", prob);
                }
            }
            if let Some(Tag::Compound(attrs)) = root.get_mut("attributes") {
                sanitize_environment_attributes(attrs, src, dst);
            }
        }
        (false, false) => {
            if let Some(Tag::Compound(eff)) = root.get_mut("effects") {
                if dst < ProtocolVersion::V1_21_5 {
                    eff.remove("dry_foliage_color");
                }
                if dst < ProtocolVersion::V1_21_4 {
                    eff.remove("music_volume");
                    if let Some(Tag::List(mut list)) = eff.remove("music")
                        && let Some(Tag::Compound(mut first)) = list.0.drain(..).next()
                        && let Some(data) = first.remove("data")
                    {
                        eff.insert("music", data);
                    }
                } else if src < ProtocolVersion::V1_21_4
                    && let Some(Tag::Compound(single)) = eff.remove("music")
                {
                    let mut entry = Compound::new();
                    entry.insert("data", Tag::Compound(single));
                    entry.put_int("weight", 1);
                    eff.insert("music", Tag::List(List(vec![Tag::Compound(entry)])));
                }
                if let Some(p) = eff.get_mut("particle") {
                    sanitize_nbt_particles(p, src, dst, 0);
                }
            }
        }
    }
}

fn sanitize_timeline(root: &mut Compound, src: ProtocolVersion, dst: ProtocolVersion) {
    if dst < ProtocolVersion::V26_1 {
        root.remove("clock");
        root.remove("time_markers");
    } else if !root.contains_key("clock") {
        root.put_str("clock", "minecraft:overworld");
    }
    if let Some(Tag::Compound(tracks)) = root.get_mut("tracks") {
        sanitize_environment_attributes(tracks, src, dst);
    }
}

fn sanitize_enchantment(root: &mut Compound, src: ProtocolVersion, dst: ProtocolVersion) {
    if let Some(desc) = root.get_mut("description") {
        crate::text::translate_text_tag(desc, src, dst);
    }
    if let Some(effects) = root.get_mut("effects") {
        sanitize_enchantment_tree(effects, src, dst, 0);
    }
}

fn sanitize_enchantment_tree(
    tag: &mut Tag,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    depth: usize,
) {
    if depth >= MAX_REG_NBT_DEPTH {
        return;
    }
    match tag {
        Tag::Compound(c) => {
            // Fix null/missing `predicate` on `minecraft:entity_properties` conditions (26.2 -> 26.1)
            if let Some(cond) = c.get_str("condition") {
                let canon = canonical_reg_name(cond);
                if canon == "minecraft:entity_properties"
                    && !matches!(c.get("predicate"), Some(Tag::Compound(_)))
                {
                    c.insert("predicate", Tag::Compound(Compound::new()));
                }
            }
            // Strip 26.3+ `enchantment_active_check` / unknown predicate tags on older clients
            if dst < ProtocolVersion::V26_3
                && let Some(Tag::Compound(pred)) = c.get_mut("predicate")
            {
                pred.remove("components");
                pred.remove("predicates");
            }
            if let Some(raw_ty) = c.get_str("type").map(str::to_owned) {
                let canon_ty = canonical_reg_name(&raw_ty);
                if ViaMappings::global()
                    .registry_id_by_name(RegistryKind::ParticleType, src, &canon_ty)
                    .is_some()
                    || matches!(
                        canon_ty.as_str(),
                        "minecraft:red_poplar_leaves"
                            | "minecraft:orange_poplar_leaves"
                            | "minecraft:yellow_poplar_leaves"
                    )
                {
                    sanitize_single_particle_compound(c, &canon_ty, src, dst);
                }
            }
            for (_, v) in c.iter_mut() {
                sanitize_enchantment_tree(v, src, dst, depth + 1);
            }
        }
        Tag::List(list) => {
            if dst < ProtocolVersion::V26_3 {
                list.0.retain(|el| {
                    let Some(c) = el.as_compound() else {
                        return true;
                    };
                    if let Some(cond) = c.get_str("condition") {
                        let canon = canonical_reg_name(cond);
                        if canon == "minecraft:enchantment_active_check" {
                            return false;
                        }
                    }
                    true
                });
            }
            for item in &mut list.0 {
                sanitize_enchantment_tree(item, src, dst, depth + 1);
            }
        }
        _ => {}
    }
}

fn sanitize_painting_variant(root: &mut Compound, src: ProtocolVersion, dst: ProtocolVersion) {
    if dst < ProtocolVersion::V1_21_2 {
        root.remove("title");
        root.remove("author");
    } else {
        if let Some(t) = root.get_mut("title") {
            crate::text::translate_text_tag(t, src, dst);
        }
        if let Some(a) = root.get_mut("author") {
            crate::text::translate_text_tag(a, src, dst);
        }
    }
}

fn sanitize_trim_material(root: &mut Compound, src: ProtocolVersion, dst: ProtocolVersion) {
    if let Some(desc) = root.get_mut("description") {
        crate::text::translate_text_tag(desc, src, dst);
    }
    if src >= ProtocolVersion::V26_3 && dst < ProtocolVersion::V26_3 {
        if let Some(pal) = root.remove("palette_id")
            && !root.contains_key("asset_name")
            && let Some(s) = pal.as_str()
        {
            let name = s.rsplit('/').next().unwrap_or(s);
            root.put_str("asset_name", name);
        }
    } else if src < ProtocolVersion::V26_3 && dst >= ProtocolVersion::V26_3 {
        if let Some(an) = root.remove("asset_name")
            && !root.contains_key("palette_id")
            && let Some(s) = an.as_str()
        {
            root.put_str("palette_id", format!("minecraft:trims/color_palettes/{s}"));
        }
        root.remove("override_armor_assets");
        root.remove("override_armor_materials");
        root.remove("item_model_index");
        root.remove("ingredient");
    }
    if dst >= ProtocolVersion::V1_21_5 {
        root.remove("ingredient");
    } else if !root.contains_key("ingredient") {
        root.put_str("ingredient", "minecraft:iron_ingot");
    }
    if dst < ProtocolVersion::V1_21_4 {
        if let Some(ov) = root.remove("override_armor_assets") {
            root.insert("override_armor_materials", ov);
        }
        if !root.contains_key("item_model_index") {
            root.put_float("item_model_index", 0.2);
        }
    } else if dst < ProtocolVersion::V26_3 {
        root.remove("item_model_index");
        if let Some(ov) = root.remove("override_armor_materials") {
            root.insert("override_armor_assets", ov);
        }
    }
}

fn sanitize_trim_pattern(root: &mut Compound, src: ProtocolVersion, dst: ProtocolVersion) {
    if let Some(desc) = root.get_mut("description") {
        crate::text::translate_text_tag(desc, src, dst);
    }
    if dst < ProtocolVersion::V1_20_2 {
        root.remove("decal");
    } else if !root.contains_key("decal") {
        root.put_byte("decal", 0);
    }
    if dst >= ProtocolVersion::V1_21_5 {
        root.remove("template_item");
    } else if !root.contains_key("template_item") {
        root.put_str("template_item", "minecraft:coast_armor_trim_smithing_template");
    }
}

fn sanitize_wolf_variant(root: &mut Compound, src: ProtocolVersion, dst: ProtocolVersion) {
    let src_assets = src >= ProtocolVersion::V1_21_5;
    let dst_assets = dst >= ProtocolVersion::V1_21_5;
    if src_assets && !dst_assets {
        if let Some(Tag::Compound(assets)) = root.remove("assets") {
            root.put_str("wild_texture", assets.get_str("wild").unwrap_or("minecraft:entity/wolf/wolf"));
            root.put_str("tame_texture", assets.get_str("tame").unwrap_or("minecraft:entity/wolf/wolf_tame"));
            root.put_str("angry_texture", assets.get_str("angry").unwrap_or("minecraft:entity/wolf/wolf_angry"));
        }
        root.remove("baby_assets");
        root.remove("spawn_conditions");
        if !root.contains_key("biomes") {
            root.put_str("biomes", "minecraft:taiga");
        }
    } else if !src_assets && dst_assets {
        let mut assets = Compound::new();
        assets.put_str(
            "wild",
            root.remove("wild_texture")
                .and_then(|t| t.as_str().map(str::to_owned))
                .unwrap_or_else(|| "minecraft:entity/wolf/wolf".to_owned()),
        );
        assets.put_str(
            "tame",
            root.remove("tame_texture")
                .and_then(|t| t.as_str().map(str::to_owned))
                .unwrap_or_else(|| "minecraft:entity/wolf/wolf_tame".to_owned()),
        );
        assets.put_str(
            "angry",
            root.remove("angry_texture")
                .and_then(|t| t.as_str().map(str::to_owned))
                .unwrap_or_else(|| "minecraft:entity/wolf/wolf_angry".to_owned()),
        );
        root.remove("biomes");
        if dst >= ProtocolVersion::V26_1 {
            root.insert("baby_assets", Tag::Compound(assets.clone()));
        }
        root.insert("assets", Tag::Compound(assets));
        root.insert("spawn_conditions", Tag::List(List::new()));
    } else if dst_assets {
        if dst < ProtocolVersion::V26_1 {
            root.remove("baby_assets");
        } else if !root.contains_key("baby_assets")
            && let Some(assets) = root.get("assets").cloned()
        {
            root.insert("baby_assets", assets);
        }
    }
}

fn sanitize_wolf_sound_variant(root: &mut Compound, src: ProtocolVersion, dst: ProtocolVersion) {
    const KEYS: [&str; 6] = [
        "ambient_sound",
        "death_sound",
        "growl_sound",
        "hurt_sound",
        "pant_sound",
        "whine_sound",
    ];
    let src_nested = src >= ProtocolVersion::V26_1;
    let dst_nested = dst >= ProtocolVersion::V26_1;
    if src_nested && !dst_nested {
        if let Some(Tag::Compound(mut adult)) = root.remove("adult_sounds") {
            for k in KEYS {
                if let Some(v) = adult.remove(k) {
                    root.insert(k, v);
                }
            }
        }
        root.remove("baby_sounds");
    } else if !src_nested && dst_nested {
        let mut adult = Compound::new();
        for k in KEYS {
            if let Some(v) = root.remove(k) {
                adult.insert(k, v);
            }
        }
        root.insert("baby_sounds", Tag::Compound(adult.clone()));
        root.insert("adult_sounds", Tag::Compound(adult));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_registry_data_sanitizes_dimension_biome_timeline_enchantment_and_variants() {
        if ViaMappings::try_multi_version().is_err() {
            return;
        }

        // 1. Custom 26.3 dimension_type -> 1.21.11 and -> 1.21.9, and 1.21.9 -> 26.3
        let mut dim_263 = Compound::new();
        dim_263.put_int("height", 384);
        dim_263.put_int("min_y", -64);
        dim_263.put_int("logical_height", 384);
        dim_263.put_str("skybox", "none");
        dim_263.put_byte("has_fixed_time", 1);
        dim_263.put_str("default_clock", "minecraft:overworld");
        dim_263.put_byte("has_ender_dragon_fight", 0);
        let mut attrs = Compound::new();
        attrs.put_str("minecraft:visual/ambient_light_color", "#302821");
        attrs.put_byte("minecraft:gameplay/respawn_anchor_works", 1);
        attrs.put_byte("minecraft:gameplay/water_evaporates", 1);
        attrs.put_byte("minecraft:gameplay/piglins_zombify", 0);
        let mut bed_rule = Compound::new();
        bed_rule.put_str("can_sleep", "never");
        bed_rule.put_str("can_set_spawn", "never");
        bed_rule.put_byte("destroy_on_use", 1);
        attrs.insert("minecraft:gameplay/bed_rule", Tag::Compound(bed_rule));
        attrs.insert("minecraft:gameplay/straw_bed_rule", Tag::Compound(Compound::new()));
        dim_263.insert("attributes", Tag::Compound(attrs));

        // Wire round-trip via translate_s2c_registry_data (26.3 -> 1.21.11)
        let mut raw_body = Vec::new();
        write_str(&mut raw_body, "minecraft:dimension_type");
        write_varint(&mut raw_body, 1);
        write_str(&mut raw_body, "custom:inferno");
        write_bool(&mut raw_body, true);
        write_nbt(&mut raw_body, &Tag::Compound(dim_263.clone()));

        let mut cfg = ConfigState::default();
        let mut out_12111 = Vec::new();
        let mut r = raw_body.as_slice();
        assert!(translate_s2c_registry_data(
            &mut r,
            &mut out_12111,
            ProtocolVersion::V26_3,
            ProtocolVersion::V1_21_11,
            &mut cfg,
        )
        .unwrap());
        assert_eq!(cfg.dimension_name_to_id.get("custom:inferno"), Some(&0));

        let mut rr = out_12111.as_slice();
        assert_eq!(read_str(&mut rr).unwrap(), "minecraft:dimension_type");
        assert_eq!(read_varint(&mut rr).unwrap(), 1);
        assert_eq!(read_str(&mut rr).unwrap(), "custom:inferno");
        assert!(read_bool(&mut rr).unwrap());
        let Tag::Compound(c12111) = read_nbt(&mut rr).unwrap() else {
            panic!("expected compound");
        };
        assert!(!c12111.contains_key("default_clock"));
        assert!(!c12111.contains_key("has_ender_dragon_fight"));
        let a12111 = c12111.get("attributes").unwrap().as_compound().unwrap();
        assert!(!a12111.contains_key("minecraft:visual/ambient_light_color"));
        assert!(!a12111.contains_key("minecraft:gameplay/straw_bed_rule"));
        let br12111 = a12111.get("minecraft:gameplay/bed_rule").unwrap().as_compound().unwrap();
        assert_eq!(br12111.get_byte("explodes"), Some(1));
        assert!(!br12111.contains_key("destroy_on_use"));

        // Downgrade 26.3 -> 1.21.9 (pre-environment-attributes)
        let mut t1219 = Tag::Compound(dim_263);
        sanitize_registry_entry_nbt(
            "minecraft:dimension_type",
            &mut t1219,
            ProtocolVersion::V26_3,
            ProtocolVersion::V1_21_9,
        );
        let c1219 = t1219.as_compound().unwrap();
        assert!(!c1219.contains_key("attributes"));
        assert_eq!(c1219.get_str("effects"), Some("minecraft:the_nether"));
        assert_eq!(c1219.get_byte("respawn_anchor_works"), Some(1));
        assert_eq!(c1219.get_byte("ultrawarm"), Some(1));
        assert_eq!(c1219.get_byte("piglin_safe"), Some(1));
        assert_eq!(c1219.get_byte("bed_works"), Some(0));
        assert_eq!(c1219.get_long("fixed_time"), Some(18000));

        // Upgrade 1.21.9 -> 26.3
        sanitize_registry_entry_nbt(
            "minecraft:dimension_type",
            &mut t1219,
            ProtocolVersion::V1_21_9,
            ProtocolVersion::V26_3,
        );
        let c_up = t1219.as_compound().unwrap();
        assert_eq!(c_up.get_str("skybox"), Some("none"));
        assert_eq!(c_up.get_byte("has_ender_dragon_fight"), Some(0));
        let br_up = c_up
            .get("attributes")
            .unwrap()
            .as_compound()
            .unwrap()
            .get("minecraft:gameplay/bed_rule")
            .unwrap()
            .as_compound()
            .unwrap();
        assert_eq!(br_up.get_byte("destroy_on_use"), Some(1));

        // 2. Custom 26.3 biome with poplar leaves particle & 26.3 attributes -> 26.2 and 1.21.4
        let mut biome = Compound::new();
        let mut b_eff = Compound::new();
        b_eff.put_int("water_color", 4159204);
        b_eff.put_int("dry_foliage_color", 123456);
        biome.insert("effects", Tag::Compound(b_eff));
        let mut b_attrs = Compound::new();
        b_attrs.put_str("minecraft:visual/fog_color", "#c0d8ff");
        b_attrs.put_str("minecraft:visual/sky_color", "#78a7ff");
        b_attrs.put_float("minecraft:gameplay/creature_world_gen_spawn_probability", 0.25);
        b_attrs.put_byte("minecraft:gameplay/natural_mob_spawns", 1);
        let mut p_opt = Compound::new();
        p_opt.put_str("type", "minecraft:red_poplar_leaves");
        let mut p_entry = Compound::new();
        p_entry.insert("particle", Tag::Compound(p_opt));
        p_entry.put_float("probability", 0.05);
        b_attrs.insert(
            "minecraft:visual/ambient_particles",
            Tag::List(List(vec![Tag::Compound(p_entry)])),
        );
        biome.insert("attributes", Tag::Compound(b_attrs));

        let mut b_262 = Tag::Compound(biome.clone());
        sanitize_registry_entry_nbt(
            "minecraft:worldgen/biome",
            &mut b_262,
            ProtocolVersion::V26_3,
            ProtocolVersion::V26_2,
        );
        let bc262 = b_262.as_compound().unwrap();
        assert_eq!(bc262.get_float("creature_spawn_probability"), Some(0.25));
        let ba262 = bc262.get("attributes").unwrap().as_compound().unwrap();
        assert!(!ba262.contains_key("minecraft:gameplay/natural_mob_spawns"));
        let p262 = ba262
            .get("minecraft:visual/ambient_particles")
            .unwrap()
            .as_list()
            .unwrap()
            .get_compound(0)
            .unwrap()
            .get("particle")
            .unwrap()
            .as_compound()
            .unwrap();
        assert_eq!(p262.get_str("type"), Some("minecraft:tinted_leaves"));
        assert!(p262.get_int("color").is_some());

        let mut b_1214 = Tag::Compound(biome);
        sanitize_registry_entry_nbt(
            "minecraft:worldgen/biome",
            &mut b_1214,
            ProtocolVersion::V26_3,
            ProtocolVersion::V1_21_4,
        );
        let bc1214 = b_1214.as_compound().unwrap();
        assert!(!bc1214.contains_key("attributes"));
        let eff1214 = bc1214.get("effects").unwrap().as_compound().unwrap();
        assert!(!eff1214.contains_key("dry_foliage_color"));
        assert_eq!(eff1214.get_int("fog_color"), Some(0x00C0_D8FF));
        let p1214 = eff1214
            .get("particle")
            .unwrap()
            .as_compound()
            .unwrap()
            .get("options")
            .unwrap()
            .as_compound()
            .unwrap();
        assert_eq!(p1214.get_str("type"), Some("minecraft:cherry_leaves"));

        // 3. Custom 26.3 timeline -> 1.21.11 (strips clock/time_markers/26.1+ tracks, translates track particles)
        let mut tl = Compound::new();
        tl.put_str("clock", "minecraft:overworld");
        tl.insert("time_markers", Tag::Compound(Compound::new()));
        let mut tracks = Compound::new();
        tracks.insert("minecraft:visual/ambient_light_color", Tag::Compound(Compound::new()));
        let mut kf_val = Compound::new();
        kf_val.put_str("type", "minecraft:orange_poplar_leaves");
        let mut kf = Compound::new();
        kf.put_int("ticks", 0);
        kf.insert("value", Tag::Compound(kf_val));
        let mut pt_track = Compound::new();
        pt_track.insert("keyframes", Tag::List(List(vec![Tag::Compound(kf)])));
        tracks.insert("minecraft:visual/default_dripstone_particle", Tag::Compound(pt_track));
        tl.insert("tracks", Tag::Compound(tracks));

        let mut tl_tag = Tag::Compound(tl);
        sanitize_registry_entry_nbt(
            "minecraft:timeline",
            &mut tl_tag,
            ProtocolVersion::V26_3,
            ProtocolVersion::V1_21_11,
        );
        let tlc = tl_tag.as_compound().unwrap();
        assert!(!tlc.contains_key("clock"));
        assert!(!tlc.contains_key("time_markers"));
        let tr = tlc.get("tracks").unwrap().as_compound().unwrap();
        assert!(!tr.contains_key("minecraft:visual/ambient_light_color"));
        let kfv = tr
            .get("minecraft:visual/default_dripstone_particle")
            .unwrap()
            .as_compound()
            .unwrap()
            .get("keyframes")
            .unwrap()
            .as_list()
            .unwrap()
            .get_compound(0)
            .unwrap()
            .get("value")
            .unwrap()
            .as_compound()
            .unwrap();
        assert_eq!(kfv.get_str("type"), Some("minecraft:tinted_leaves"));

        // 4. Custom 26.3 enchantment -> 1.21.4 (repairs missing entity_properties predicate, drops active_check)
        let mut ench = Compound::new();
        let mut desc = Compound::new();
        desc.put_str("text", "Custom");
        let mut click = Compound::new();
        click.put_str("action", "run_command");
        click.put_str("command", "/say hi");
        desc.insert("click_event", Tag::Compound(click));
        ench.insert("description", Tag::Compound(desc));
        let mut cond1 = Compound::new();
        cond1.put_str("condition", "minecraft:entity_properties");
        let mut cond2 = Compound::new();
        cond2.put_str("condition", "minecraft:enchantment_active_check");
        let mut effects = Compound::new();
        effects.insert(
            "minecraft:tick",
            Tag::List(List(vec![Tag::Compound(cond1), Tag::Compound(cond2)])),
        );
        ench.insert("effects", Tag::Compound(effects));
        let mut ench_tag = Tag::Compound(ench);
        sanitize_registry_entry_nbt(
            "minecraft:enchantment",
            &mut ench_tag,
            ProtocolVersion::V26_3,
            ProtocolVersion::V1_21_4,
        );
        let ec = ench_tag.as_compound().unwrap();
        assert!(ec.get("description").unwrap().as_compound().unwrap().contains_key("clickEvent"));
        let tick_list = ec
            .get("effects")
            .unwrap()
            .as_compound()
            .unwrap()
            .get("minecraft:tick")
            .unwrap()
            .as_list()
            .unwrap();
        assert_eq!(tick_list.len(), 1);
        assert!(tick_list.get_compound(0).unwrap().get("predicate").unwrap().as_compound().is_some());

        // 5. Custom wolf_sound_variant 26.3 <-> 1.21.11
        let mut ws = Compound::new();
        let mut adult = Compound::new();
        adult.put_str("ambient_sound", "minecraft:entity.wolf.ambient");
        adult.put_str("death_sound", "minecraft:entity.wolf.death");
        adult.put_str("growl_sound", "minecraft:entity.wolf.growl");
        adult.put_str("hurt_sound", "minecraft:entity.wolf.hurt");
        adult.put_str("pant_sound", "minecraft:entity.wolf.pant");
        adult.put_str("whine_sound", "minecraft:entity.wolf.whine");
        ws.insert("adult_sounds", Tag::Compound(adult.clone()));
        ws.insert("baby_sounds", Tag::Compound(adult));
        let mut ws_tag = Tag::Compound(ws);
        sanitize_registry_entry_nbt(
            "minecraft:wolf_sound_variant",
            &mut ws_tag,
            ProtocolVersion::V26_3,
            ProtocolVersion::V1_21_11,
        );
        assert_eq!(
            ws_tag.as_compound().unwrap().get_str("ambient_sound"),
            Some("minecraft:entity.wolf.ambient")
        );
        assert!(!ws_tag.as_compound().unwrap().contains_key("adult_sounds"));
    }

    #[test]
    fn pack_replaced_vanilla_biome_is_preserved_and_legacy_custom_dimension_mapped() {
        // Ensure ViaMappings::global() is initialized (skip gracefully if vanilla-data absent).
        if std::env::var_os("BEICHEN_DATA_DIR").is_none() {
            return;
        }
        // Build a synthetic RegistryData for `minecraft:worldgen/biome` where `minecraft:plains`
        // has pack-replaced temperature 2.0f (instead of vanilla 0.8f).
        let mut plains_override = Compound::new();
        plains_override.insert("has_precipitation", Tag::Byte(0));
        plains_override.insert("temperature", Tag::Float(2.0));
        plains_override.insert("downfall", Tag::Float(0.0));
        let mut effects = Compound::new();
        effects.put_str("water_color", "#3f76e4");
        plains_override.insert("effects", Tag::Compound(effects));

        let mut body = Vec::new();
        write_str(&mut body, "minecraft:worldgen/biome");
        write_varint(&mut body, 1);
        write_str(&mut body, "minecraft:plains");
        body.push(1);
        write_nbt(&mut body, &Tag::Compound(plains_override));

        // Even when `client_accepted_core_pack == true`, a pack-replaced vanilla biome
        // must carry its sanitized override data instead of None or vanilla 0.8f.
        let mut state = ConfigState {
            client_accepted_core_pack: true,
            ..Default::default()
        };
        let mut out = Vec::new();
        let mut slice = body.as_slice();
        let forward = translate_s2c_registry_data(
            &mut slice,
            &mut out,
            ProtocolVersion::V26_4,
            ProtocolVersion::V26_3,
            &mut state,
        )
        .expect("translate 778->777");
        assert!(forward);

        let mut r = out.as_slice();
        let reg = read_str(&mut r).unwrap();
        assert_eq!(reg, "minecraft:worldgen/biome");
        let count = read_varint(&mut r).unwrap();
        assert_eq!(count, 1);
        let key = read_str(&mut r).unwrap();
        assert_eq!(key, "minecraft:plains");
        assert_eq!(r[0], 1, "pack-replaced plains must carry NBT payload");
        r = &r[1..];
        let tag = read_nbt(&mut r).unwrap();
        assert_eq!(tag.as_compound().unwrap().get("temperature"), Some(&Tag::Float(2.0)));

        // Legacy 1.20.3 path must register custom dimension keys in `dimension_name_to_id`.
        let mut dim_body = Vec::new();
        write_str(&mut dim_body, "minecraft:dimension_type");
        write_varint(&mut dim_body, 2);
        write_str(&mut dim_body, "minecraft:overworld");
        dim_body.push(0);
        write_str(&mut dim_body, "custom:sky_realm");
        dim_body.push(0);
        let mut legacy_state = ConfigState::default();
        let mut legacy_out = Vec::new();
        let mut dim_slice = dim_body.as_slice();
        let fwd_legacy = translate_s2c_registry_data(
            &mut dim_slice,
            &mut legacy_out,
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_20_3,
            &mut legacy_state,
        )
        .expect("translate legacy dim");
        assert!(!fwd_legacy);
        assert!(
            legacy_state.dimension_name_to_id.contains_key("custom:sky_realm"),
            "legacy dimension_name_to_id must map custom dimensions"
        );
    }

    #[test]
    fn vanilla_26_4_registries_omit_nbt_when_1_21_11_accepts_core_pack() {
        if std::env::var_os("BEICHEN_DATA_DIR").is_none() {
            return;
        }
        let maps = ViaMappings::global();

        // 1. SelectKnownPacks round-trip: backend offers `minecraft:core:26.4`, client accepts
        // `minecraft:core:1.21.11`, and proxy echoes `minecraft:core:26.4` back to backend.
        let mut s2c_in = Vec::new();
        write_varint(&mut s2c_in, 1);
        write_str(&mut s2c_in, "minecraft");
        write_str(&mut s2c_in, "core");
        write_str(&mut s2c_in, "26.4");
        let mut s2c_out = Vec::new();
        let mut state = ConfigState::default();
        translate_s2c_select_known_packs_inner(
            &mut s2c_in.as_slice(),
            &mut s2c_out,
            ProtocolVersion::V1_21_11,
            Some(&mut state),
        )
        .unwrap();
        assert_eq!(
            state.backend_core_packs,
            vec![("minecraft".to_owned(), "core".to_owned(), "26.4".to_owned())]
        );

        let mut c2s_in = Vec::new();
        write_varint(&mut c2s_in, 1);
        write_str(&mut c2s_in, "minecraft");
        write_str(&mut c2s_in, "core");
        write_str(&mut c2s_in, "1.21.11");
        let mut c2s_out = Vec::new();
        translate_c2s_select_known_packs(
            &mut c2s_in.as_slice(),
            &mut c2s_out,
            ProtocolVersion::V1_21_11,
            &mut state,
        )
        .unwrap();
        assert!(state.client_accepted_core_pack);
        let mut cr = c2s_out.as_slice();
        assert_eq!(read_varint(&mut cr).unwrap(), 1);
        assert_eq!(read_str(&mut cr).unwrap(), "minecraft");
        assert_eq!(read_str(&mut cr).unwrap(), "core");
        assert_eq!(read_str(&mut cr).unwrap(), "26.4");

        // 2. Even if a backend sends full 26.4 NETWORK_CODEC NBT for untouched vanilla entries,
        // none of the vanilla 26.4 synced entries may be falsely marked `pack_replaced`.
        for reg in *mc_data::synced::ALL {
            let mut body = Vec::new();
            write_str(&mut body, reg.name);
            write_varint(&mut body, reg.entries.len() as i32);
            for (k, snbt) in reg.entries.iter().zip(reg.data.iter()) {
                write_str(&mut body, k);
                if snbt.is_empty() {
                    body.push(0);
                } else {
                    let bt = mc_nbt::snbt::parse(snbt).unwrap();
                    body.push(1);
                    write_nbt(&mut body, &bt);
                    let vt = maps.synced_entry_nbt(ProtocolVersion::V26_4, reg.name, k);
                    assert!(
                        vt.as_ref().is_some_and(|v| nbt_matches_vanilla_subset(&bt, v)),
                        "vanilla 26.4 entry {}/{k} falsely flagged as pack_replaced",
                        reg.name
                    );
                }
            }
            let mut reg_state = ConfigState {
                client_accepted_core_pack: true,
                ..Default::default()
            };
            let mut out = Vec::new();
            let fwd = translate_s2c_registry_data(
                &mut body.as_slice(),
                &mut out,
                ProtocolVersion::V26_4,
                ProtocolVersion::V1_21_11,
                &mut reg_state,
            )
            .unwrap();
            if fwd {
                let mut r = out.as_slice();
                let _ = read_str(&mut r).unwrap();
                let count = read_varint(&mut r).unwrap();
                for _ in 0..count {
                    let k = read_str(&mut r).unwrap();
                    let has_data = read_bool(&mut r).unwrap();
                    assert!(
                        !has_data,
                        "untouched vanilla {}/{k} must omit NBT when 1.21.11 accepted core pack",
                        reg.name
                    );
                }
            }
        }
    }

    #[test]
    fn map_dynamic_clamps_out_of_bounds_backend_id_to_zero() {
        let mut cfg = ConfigState::default();
        cfg.dynamic_maps
            .insert("minecraft:damage_type".to_owned(), vec![2, 0, -1]);
        assert_eq!(cfg.map_dynamic("minecraft:damage_type", 0), 2);
        assert_eq!(cfg.map_dynamic("minecraft:damage_type", 1), 0);
        // Dropped entry (-1) clamps to 0
        assert_eq!(cfg.map_dynamic("minecraft:damage_type", 2), 0);
        // Out-of-bounds backend ID must clamp to 0 instead of leaking raw ID 99
        assert_eq!(cfg.map_dynamic("minecraft:damage_type", 99), 0);
        assert_eq!(cfg.map_dynamic("minecraft:damage_type", -5), 0);
        // Unmapped registry passes through unchanged
        assert_eq!(cfg.map_dynamic("minecraft:untracked", 7), 7);
    }

    #[test]
    fn core_pack_versions_includes_26_4_1_and_26_4() {
        let vers = core_pack_versions(ProtocolVersion::V26_4);
        assert!(vers.contains(&"26.4.1"));
        assert!(vers.contains(&"26.4"));
    }
}
