//! Runtime-overridable registry set (W11 datapack terrain packs).
//!
//! The compile-time tables (`synced::ALL`, `tags::ALL`, the embedded
//! worldgen JSON under `crates/worldgen/assets`) stay the default.
//! A profile's `[world] datapacks` or `beichen-pregen --datapack <dir>`
//! builds a `RegistrySet` that overlays the packs'
//! `data/<ns>/**` documents on top of the vanilla base — the
//! `RegistryDataLoader`/`RegistryFileCodec` semantics the vanilla
//! server applies when datapacks are installed:
//!
//! * entries the pack replaces keep their registry *slot* — the id
//!   list is the sorted union of vanilla and pack ids, ordered by
//!   `Identifier.compareTo` (path, then namespace;
//!   `vanilla-reference`),
//!   which is the order `RegistryLoadTask.registerElements`
//!   (`ResourceManagerRegistryLoadTask`) registers in;
//! * `worldgen/**`, `dimension`, `dimension_type` and `tags/**`
//!   documents from every pack are merged in pack order (later
//!   packs win per id);
//! * `structure` documents carry `.nbt` template files, collected
//!   separately ([`RegistrySet::template_nbt`]);
//! * biome tags are merged (`TagLoader` semantics: entries append
//!   unless the tag says `"replace": true`, `#ns:tag` references
//!   expand transitively) and resolved to the overlaid biome ids so
//!   generation and the client `UpdateTags` packet agree;
//! * the *synced* overlay ([`RegistrySet::synced`]) covers
//!   `minecraft:worldgen/biome` and `minecraft:dimension_type`:
//!   entries unchanged from vanilla keep their SNBT verbatim;
//!   pack-new or pack-replaced entries are encoded from the pack
//!   JSON with the registry's *network* codec shape
//!   (`Biome.NETWORK_CODEC`, `DimensionType.NETWORK_CODEC` —
//!   `vanilla-reference:46`,
//!   `dimension/DimensionType`), the same NBT the vanilla
//!   server puts in `ClientboundRegistryDataPacket` for an entry
//!   whose pack the client did not acknowledge
//!   (`RegistrySynchronization.packRegistry` →
//!   `PackedRegistryEntry.data`).
//!
//! The base (vanilla) JSON for the worldgen layers comes from the
//!
//! [`RegistrySet::load`] takes a `base` callback
//! `(layer) -> Vec<(id, json)>` instead of depending on the worldgen
//! crate. [`RegistrySet::vanilla`] needs no base: it is the pure
//! static-table copy for the default (no datapacks) path.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use mc_nbt::snbt::to_snbt;
use mc_nbt::{Compound, Tag};
use rustc_hash::FxHashMap;
use serde_json::Value;

/// A JSON layer merged from the packs. Keyed by the document's
/// registry-relative path inside `data/<ns>/` (e.g. `"worldgen/biome"`,
/// `"dimension"`, `"dimension_type"`); the inner map is id → document.
pub type LayerMap = BTreeMap<String, FxHashMap<String, String>>;

/// `.nbt` structure templates: id → bytes (pack order: later packs
/// replace earlier ones per id).
pub type NbtMap = FxHashMap<String, Vec<u8>>;

/// A merged biome tag: ordered element id list plus the `replace`
/// flag (`TagLoader` semantics — `data/<ns>/tags/<registry>/<tag>.json`).
#[derive(Clone, Debug, Default)]
pub struct MergedTag {
    /// `"replace": true` — the pack's list *replaces* the base
    /// instead of appending to it.
    pub replace: bool,
    /// Resolved element ids, in file order (the order vanilla
    /// `TagLoader` binds them in).
    pub ids: Vec<u16>,
}

/// The runtime-overridable registry set.
pub struct RegistrySet {
    /// Merged JSON layers (pack-applied on top of the vanilla base
    /// supplied by the caller of [`Self::load`]).
    layers: LayerMap,
    /// Pack `.nbt` structure templates (`data/<ns>/structure/*.nbt`).
    nbt: NbtMap,
    /// Biome tags merged across packs, keyed `"<ns>:<tag>"`.
    biome_tags: FxHashMap<String, MergedTag>,
    /// The synced registry overlay (biome + dimension_type), in
    /// configuration-phase send order — the sorted-by-`Identifier`
    /// union of vanilla and pack entries.
    synced: Vec<OwnedSyncedRegistry>,
    /// `synced` index by registry name.
    synced_by_name: FxHashMap<&'static str, usize>,
    /// Biome id ↔ name over the overlaid registry.
    biome_names: Vec<String>,
    /// Pack ids that were applied, in order (diagnostics).
    packs: Vec<String>,
}

/// One owned synced registry (the overlay's dynamic twin of
/// `synced::SyncedRegistry`, whose fields are `'static` slices).
pub struct OwnedSyncedRegistry {
    /// Registry key, e.g. `"minecraft:worldgen/biome"`.
    pub name: &'static str,
    /// Entry names in the exact order sent on the wire.
    pub entries: Vec<String>,
    /// Per-entry element data (parallel to `entries`): SNBT of the
    /// encoded element as sent in `ClientboundRegistryDataPacket`,
    /// or `""` for entries whose data vanilla omits.
    pub data: Vec<String>,
}

impl RegistrySet {
    /// The compile-time default: the static synced registries and
    /// tags, empty worldgen layers (callers fall back to the
    /// embedded assets when a layer is absent). Every lookup behaves
    /// exactly like the pre-W11 statics.
    pub fn vanilla() -> Self {
        let mut synced_by_name = FxHashMap::default();
        for (i, reg) in crate::synced::ALL.iter().enumerate() {
            synced_by_name.insert(reg.name, i);
        }
        let synced: Vec<OwnedSyncedRegistry> = crate::synced::ALL
            .iter()
            .map(|r| OwnedSyncedRegistry {
                name: r.name,
                entries: r.entries.iter().map(|s| s.to_string()).collect(),
                data: r.data.iter().map(|s| s.to_string()).collect(),
            })
            .collect();
        let biome_names = biome_names_of(&synced);
        Self {
            layers: LayerMap::default(),
            nbt: NbtMap::default(),
            biome_tags: FxHashMap::default(),
            synced,
            synced_by_name,
            biome_names,
            packs: Vec::new(),
        }
    }

    /// Build the overlay from `packs` (directories, applied in order —
    /// later packs win per id, like datapack priority). `base(layer)`
    /// supplies the vanilla JSON documents of each worldgen layer the
    /// packs may touch (`"worldgen/biome"`, `"dimension"`, …); it is
    /// consulted once per layer, lazily, and only when a pack actually
    /// provides that layer.
    ///
    /// Layers outside [`PACK_LAYERS`] are ignored — a terrain pack's
    /// loot tables and advancements do not belong to the worldgen
    /// registry space.
    pub fn load(
        packs: &[PathBuf],
        base: impl Fn(&str) -> Vec<(String, String)>,
    ) -> Result<Self, String> {
        let mut this = Self::vanilla();
        this.packs = packs
            .iter()
            .map(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.to_string_lossy().into_owned())
            })
            .collect();
        // `(layer, id, json-or-none)` collected per pack, plus `.nbt`
        // templates; later packs overwrite per id.
        let mut docs: FxHashMap<String, FxHashMap<String, Option<String>>> =
            FxHashMap::default();
        for pack in packs {
            let data = pack.join("data");
            let Ok(namespaces) = std::fs::read_dir(&data) else {
                return Err(format!("datapack {}: no data/ directory", pack.display()));
            };
            for ns in namespaces.flatten() {
                let ns_path = ns.path();
                let ns_name = ns.file_name().to_string_lossy().into_owned();
                for layer in PACK_LAYERS {
                    let dir = ns_path.join(layer);
                    if !dir.is_dir() {
                        continue;
                    }
                    collect_documents(&dir, &ns_name, layer, &mut docs)?;
                }
                // Vanilla's template directory is `data/<ns>/structure/` (`.nbt`),
                // not a worldgen layer (`StructureTemplateManager`).
                collect_templates(&ns_path.join("structure"), &ns_name, &mut this.nbt)?;
            }
        }
        // Merge each layer over its vanilla base (pack order: later
        // packs replace earlier entries per id). Every pack layer gets its
        // base, even when no pack carries a document for it: an overlay of a
        // structure-only pack must still resolve the vanilla `worldgen/noise`
        // table (the density compiler's `unknown noise` panic).
        let mut layers: Vec<String> = PACK_LAYERS.iter().map(|l| (*l).to_string()).collect();
        for layer in docs.keys() {
            if !layers.contains(layer) {
                layers.push(layer.clone());
            }
        }
        for layer in &layers {
            let mut merged: FxHashMap<String, String> = FxHashMap::default();
            for (id, json) in base(layer) {
                merged.insert(id, json);
            }
            if let Some(ids) = docs.get(layer) {
                for (id, doc) in ids {
                    if let Some(doc) = doc {
                        merged.insert(id.clone(), doc.clone());
                    }
                }
            }
            this.layers.insert(layer.clone(), merged);
        }
        // The synced overlay (biome + dimension_type) over the
        // merged worldgen/biome + dimension_type layers — built
        // before the biome tags so tag resolution sees the
        // overlaid biome ids (pack biomes included).
        this.build_synced();
        // Biome tags: base from the static table, then pack merges.
        this.merge_biome_tags(packs)?;
        Ok(this)
    }

    /// The packs applied, in order (diagnostics).
    pub fn packs(&self) -> &[String] {
        &self.packs
    }

    /// One merged JSON document by layer + id (`"worldgen/biome"`,
    /// `"terralith:sakura_valley"`), `None` when neither the packs
    /// nor the vanilla base provide it.
    pub fn json(&self, layer: &str, id: &str) -> Option<&str> {
        self.layers.get(layer).and_then(|m| m.get(id)).map(|s| s.as_str())
    }

    /// Every id of `layer` (sorted by path-then-namespace, the
    /// registry file-walk order).
    pub fn layer_ids(&self, layer: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .layers
            .get(layer)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        out.sort_by(|a, b| compare_identifier(a, b));
        out
    }

    /// Pack `.nbt` structure template by id
    /// (`"minecraft:village/plains/town_centers"`), `None` when no
    /// pack carries it (embedded assets cover vanilla).
    pub fn template_nbt(&self, id: &str) -> Option<&[u8]> {
        self.nbt.get(id).map(Vec::as_slice)
    }

    /// Every pack `.nbt` structure template id, sorted (`Identifier` order).
    pub fn template_ids(&self) -> Vec<String> {
        let mut out: Vec<String> = self.nbt.keys().cloned().collect();
        out.sort_by(|a, b| compare_identifier(a, b));
        out
    }

    /// Merged biome tag by `"<ns>:<tag>"` (bare names are
    /// `minecraft:<tag>`), ids over the overlaid biome registry.
    pub fn biome_tag(&self, tag: &str) -> Option<&[u16]> {
        let key = if tag.contains(':') {
            tag.to_string()
        } else {
            format!("minecraft:{tag}")
        };
        self.biome_tags.get(&key).map(|t| t.ids.as_slice())
    }

    /// Every merged biome tag (`"<ns>:<tag>"` → overlaid ids), name-sorted —
    /// the `UpdateTags` payload for the `minecraft:worldgen/biome` registry
    /// when packs are applied.
    pub fn biome_tags(&self) -> Vec<(String, Vec<u16>)> {
        let mut out: Vec<(String, Vec<u16>)> = self
            .biome_tags
            .iter()
            .map(|(name, tag)| (name.clone(), tag.ids.clone()))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// The synced registries in configuration-phase send order —
    /// the runtime replacement for `mc_data::synced::ALL`.
    pub fn synced(&self) -> &[OwnedSyncedRegistry] {
        &self.synced
    }

    /// The synced registry by name (`"minecraft:worldgen/biome"`),
    /// `None` when the overlay dropped it (never for the two
    /// terrain registries).
    pub fn synced_registry(&self, name: &str) -> Option<&OwnedSyncedRegistry> {
        self.synced_by_name.get(name).map(|&i| &self.synced[i])
    }

    /// Index of `entry` in the overlaid `minecraft:worldgen/biome`
    /// registry (`synced::biome_id` over the overlay).
    pub fn biome_id(&self, name: &str) -> Option<u16> {
        let name = if name.contains(':') {
            name.to_string()
        } else {
            format!("minecraft:{name}")
        };
        self.synced_registry("minecraft:worldgen/biome")
            .and_then(|r| r.entries.iter().position(|e| *e == name))
            .map(|i| i as u16)
    }

    /// Registry name of an overlaid biome index (`synced` reverse
    /// lookup); out-of-range returns `None`.
    pub fn biome_name(&self, id: u16) -> Option<&str> {
        self.biome_names.get(id as usize).map(|s| s.as_str())
    }

    /// Every overlaid biome name, in registry (network) order.
    pub fn biome_names(&self) -> &[String] {
        &self.biome_names
    }

    /// Build the synced overlay: the sorted union of vanilla and
    /// pack entries for the two terrain registries, with pack-new /
    /// pack-replaced entries encoded from the pack JSON via the
    /// registry's network codec shape.
    fn build_synced(&mut self) {
        for name in SYNCED_OVERLAY_REGISTRIES {
            let Some(vanilla) = crate::synced::ALL.iter().find(|r| r.name == *name) else {
                continue;
            };
            // Pack documents for this registry (from its layer).
            let layer = synced_layer(name);
            let Some(pack_docs) = self.layers.get(layer) else {
                continue;
            };
            // Sorted union by Identifier order (path, then namespace).
            let mut union: Vec<String> = vanilla
                .entries
                .iter()
                .map(|s| s.to_string())
                .chain(pack_docs.keys().cloned())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            union.sort_by(|a, b| compare_identifier(a, b));
            let mut entries: Vec<String> = Vec::with_capacity(union.len());
            let mut data: Vec<String> = Vec::with_capacity(union.len());
            for id in union {
                entries.push(id.clone());
                let snbt = match pack_docs.get(&id) {
                    // Vanilla entry, untouched by every pack: the
                    // stored SNBT, verbatim.
                    None => vanilla
                        .entries
                        .iter()
                        .position(|e| *e == id)
                        .and_then(|i| vanilla.data.get(i))
                        .map(|s| s.to_string())
                        .unwrap_or_default(),
                    // Pack document (new or replacing vanilla): encode
                    // with the registry's network codec shape.
                    Some(doc) => encode_network_snbt(name, doc),
                };
                data.push(snbt);
            }
            let pos = self
                .synced
                .iter()
                .position(|r| r.name == *name)
                .expect("synced overlay registry missing");
            self.synced[pos] = OwnedSyncedRegistry {
                name: vanilla.name,
                entries,
                data,
            };
            self.synced_by_name.insert(vanilla.name, pos);
        }
        self.biome_names = biome_names_of(&self.synced);
    }

    /// Merge biome tags from every pack over the static base.
    fn merge_biome_tags(&mut self, packs: &[PathBuf]) -> Result<(), String> {
        // `(replace, ids)` per tag, in file order: the static table
        // first, then every pack's `data/<ns>/tags/worldgen/biome/*.json`.
        let mut raw: FxHashMap<String, (bool, Vec<String>)> = FxHashMap::default();
        // The static table's ids are biome ids in the *static* id space;
        // the overlaid registry renumbers (pack biomes join the union), so
        // rebind them by NAME and let `biome_id` below map them to the
        // overlaid ids (element names resolve there; a raw numeric id
        // would fail that lookup and drop the tag's entries).
        let static_biome_names: &[&str] = crate::synced::ALL
            .iter()
            .find(|r| r.name == "minecraft:worldgen/biome")
            .map(|r| r.entries)
            .unwrap_or(&[]);
        if let Some(base) = crate::tags::registry("minecraft:worldgen/biome") {
            for (tag, ids) in base {
                let mut names: Vec<String> = Vec::with_capacity(ids.len());
                for id in ids.iter() {
                    let index = usize::try_from(*id)
                        .map_err(|_| format!("static biome tag {tag}: negative id {id}"))?;
                    let name = static_biome_names.get(index).ok_or_else(|| {
                        format!("static biome tag {tag}: biome id {id} out of range")
                    })?;
                    names.push(name.to_string());
                }
                raw.insert(tag.to_string(), (false, names));
            }
        }
        for pack in packs {
            let dir = pack.join("data");
            let Ok(namespaces) = std::fs::read_dir(&dir) else {
                continue;
            };
            for ns in namespaces.flatten() {
                let tag_dir = ns.path().join("tags").join("worldgen").join("biome");
                if !tag_dir.is_dir() {
                    continue;
                }
                let ns_name = ns.file_name().to_string_lossy().into_owned();
                // Tags may be nested (`tags/worldgen/biome/has_structure/x.json`
                // → `#ns:has_structure/x`), so walk the tree and key by the
                // path relative to the tag root.
                let mut stack = vec![tag_dir.clone()];
                while let Some(dir) = stack.pop() {
                    let Ok(entries) = std::fs::read_dir(&dir) else {
                        continue;
                    };
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                            stack.push(path);
                            continue;
                        }
                        if path.extension().and_then(|e| e.to_str()) != Some("json") {
                            continue;
                        }
                        let Ok(rel) = path.strip_prefix(&tag_dir) else {
                            continue;
                        };
                        let tag_path = rel.with_extension("").to_string_lossy().replace('\\', "/");
                        let text =
                            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                        let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
                        let v: Value =
                            serde_json::from_str(text).map_err(|e| format!("{}: {e}", path.display()))?;
                        let replace = v["replace"].as_bool().unwrap_or(false);
                        let mut ids: Vec<String> = Vec::new();
                        if let Some(arr) = v["values"].as_array() {
                            for item in arr {
                                let s = match item {
                                    Value::String(s) => s.clone(),
                                    // Optional entry wrapper: {"id": ..., "required": bool}.
                                    Value::Object(map) => {
                                        match map.get("id").and_then(Value::as_str) {
                                            Some(id)
                                                if map
                                                    .get("required")
                                                    .and_then(Value::as_bool)
                                                    .unwrap_or(true) =>
                                            {
                                                id.to_string()
                                            }
                                            _ => continue,
                                        }
                                    }
                                    _ => continue,
                                };
                                ids.push(s);
                            }
                        }
                        match raw.entry(format!("{}:{tag_path}", ns_name)) {
                            std::collections::hash_map::Entry::Occupied(mut slot) => {
                                if replace {
                                    slot.get_mut().1 = ids;
                                } else {
                                    slot.get_mut().1.extend(ids);
                                }
                                slot.get_mut().0 |= replace;
                            }
                            std::collections::hash_map::Entry::Vacant(slot) => {
                                slot.insert((replace, ids));
                            }
                        }
                    }
                }
            }
        }
        // Expand `#ns:tag` references transitively, then resolve every
        // element name to an overlaid biome id.
        let mut resolved: FxHashMap<String, MergedTag> = FxHashMap::default();
        for (tag, (replace, ids)) in &raw {
            let mut out: Vec<u16> = Vec::new();
            // FIFO queue — vanilla `TagLoader` binds elements
            // in file order, so resolve in that order (a LIFO
            // stack would reverse it).
            let mut queue: std::collections::VecDeque<String> =
                ids.iter().cloned().collect();
            let mut seen: std::collections::HashSet<String> = std::collections::HashSet::default();
            while let Some(next) = queue.pop_front() {
                if !seen.insert(next.clone()) {
                    continue;
                }
                if let Some(reference) = next.strip_prefix('#') {
                    if let Some((_, nested)) = raw.get(reference) {
                        for id in nested {
                            queue.push_back(id.clone());
                        }
                    }
                    continue;
                }
                if let Some(id) = self.biome_id(&next) {
                    if !out.contains(&id) {
                        out.push(id);
                    }
                }
            }
            resolved.insert(
                tag.clone(),
                MergedTag {
                    replace: *replace,
                    ids: out,
                },
            );
        }
        self.biome_tags = resolved;
        Ok(())
    }
}

/// The worldgen-relevant layers a terrain pack may provide.
const PACK_LAYERS: &[&str] = &[
    "worldgen/biome",
    "worldgen/carver",
    "worldgen/feature",
    "worldgen/block_state_provider",
    "worldgen/material_rule",
    "worldgen/material_condition",
    "worldgen/placed_feature",
    "worldgen/density_function",
    "worldgen/noise",
    "worldgen/noise_settings",
    "worldgen/multi_noise_biome_source_parameter_list",
    "worldgen/world_preset",
    "worldgen/structure",
    "worldgen/structure_set",
    "worldgen/template_pool",
    "worldgen/processor_list",
    "dimension",
    "dimension_type",
];

/// Synced registries the overlay covers (the terrain-relevant ones —
/// the task contract: biomes and dimension types with consistent ids).
const SYNCED_OVERLAY_REGISTRIES: &[&str] = &["minecraft:worldgen/biome", "minecraft:dimension_type"];

/// The worldgen layer that backs a synced registry.
fn synced_layer(registry: &str) -> &'static str {
    match registry {
        "minecraft:dimension_type" => "dimension_type",
        _ => "worldgen/biome",
    }
}

/// `Identifier.compareTo` — path first, then namespace
/// (`vanilla-reference`).
fn compare_identifier(a: &str, b: &str) -> std::cmp::Ordering {
    let (a_ns, a_path) = a.split_once(':').unwrap_or(("minecraft", a));
    let (b_ns, b_path) = b.split_once(':').unwrap_or(("minecraft", b));
    a_path.cmp(b_path).then_with(|| a_ns.cmp(b_ns))
}

/// Collect `(layer, id, json-or-none)` pairs of every `.json` under
/// `dir` (recursively — ids may be nested like
/// `minecraft:village/plains/town_centers`). Ids are prefixed with the
/// namespace.
fn collect_documents(
    dir: &Path,
    ns: &str,
    layer: &str,
    docs: &mut FxHashMap<String, FxHashMap<String, Option<String>>>,
) -> Result<(), String> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let id = document_id(dir, ns, &path)?;
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            let text = match text.strip_prefix('\u{FEFF}') {
                Some(stripped) => stripped.to_string(),
                None => text,
            };
            docs.entry(layer.to_string())
                .or_default()
                .insert(id, Some(text));
        }
    }
    Ok(())
}

/// Collect the `.nbt` structure templates under `dir` (`data/<ns>/structure/`),
/// keyed `<ns>:<path>` (`StructureTemplateManager`:
/// `FileToIdConverter("structure", ".nbt")`). Templates are not a worldgen
/// registry layer: a template is referenced by pool elements and features
/// (`TemplateFeature`, `FossilFeature`, `SinglePoolElement`), so it needs no
/// structure JSON of its own.
fn collect_templates(dir: &Path, ns: &str, nbt: &mut NbtMap) -> Result<(), String> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("nbt") {
                continue;
            }
            let id = document_id(dir, ns, &path)?;
            let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            nbt.insert(id, bytes);
        }
    }
    Ok(())
}

/// `<ns>:<path relative to dir, without extension>`.
fn document_id(dir: &Path, ns: &str, path: &Path) -> Result<String, String> {
    let rel = path
        .strip_prefix(dir)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let stem = rel.with_extension("").to_string_lossy().replace('\\', "/");
    Ok(format!("{ns}:{stem}"))
}

/// The synced registry's biome names, in network order.
fn biome_names_of(synced: &[OwnedSyncedRegistry]) -> Vec<String> {
    synced
        .iter()
        .find(|r| r.name == "minecraft:worldgen/biome")
        .map(|r| r.entries.clone())
        .unwrap_or_default()
}

/// Encode a pack JSON document of `registry` into the SNBT its
/// *network* codec produces (`Biome.NETWORK_CODEC` /
/// `DimensionType.NETWORK_CODEC`): the subset of fields the client
/// receives, with vanilla's exact numeric types, serialized with
/// `mc_nbt::snbt::to_snbt` (vanilla `Tag::toString` form).
fn encode_network_snbt(registry: &str, doc: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(doc) else {
        return String::new();
    };
    let tag = match registry {
        "minecraft:worldgen/biome" => biome_network_tag(&v),
        "minecraft:dimension_type" => dimension_type_network_tag(&v),
        _ => return String::new(),
    };
    tag.map(|t| to_snbt(&t)).unwrap_or_default()
}

/// `Biome.NETWORK_CODEC` (`Biome`):
/// `{ climate: {has_precipitation, temperature, temperature_modifier?, downfall},
///   attributes?, effects: {water_color, foliage_color?, dry_foliage_color?,
///   grass_color?, grass_color_modifier?} }`.
fn biome_network_tag(v: &Value) -> Option<Tag> {
    let mut climate = Compound::new();
    climate.insert("has_precipitation", Tag::Byte(if v["has_precipitation"].as_bool().unwrap_or(false) { 1 } else { 0 }));
    climate.insert(
        "temperature",
        Tag::Float(v["temperature"].as_f64().unwrap_or(0.0) as f32),
    );
    climate.insert(
        "downfall",
        Tag::Float(v["downfall"].as_f64().unwrap_or(0.0) as f32),
    );
    if let Some(m) = v["temperature_modifier"].as_str() {
        climate.insert("temperature_modifier", Tag::String(m.to_string()));
    }
    let effects_src = &v["effects"];
    let mut effects = Compound::new();
    effects.insert(
        "water_color",
        Tag::Int(color_int(effects_src, "water_color")?),
    );
    if let Some(c) = color_int_opt(effects_src, "foliage_color") {
        effects.insert("foliage_color", Tag::Int(c));
    }
    if let Some(c) = color_int_opt(effects_src, "dry_foliage_color") {
        effects.insert("dry_foliage_color", Tag::Int(c));
    }
    if let Some(c) = color_int_opt(effects_src, "grass_color") {
        effects.insert("grass_color", Tag::Int(c));
    }
    if let Some(m) = effects_src["grass_color_modifier"].as_str() {
        effects.insert("grass_color_modifier", Tag::String(m.to_string()));
    }
    let mut root = Compound::new();
    root.insert("climate", Tag::Compound(climate));
    root.insert("effects", Tag::Compound(effects));
    // `attributes` (EnvironmentAttributeMap.NETWORK_CODEC) is an
    // optional positional-attribute map; vanilla biome packs do not
    // carry it — leave it absent (the codec's default).
    Some(Tag::Compound(root))
}

/// `DimensionType.DIRECT_CODEC` (`DimensionType`):
/// fixed field order with `coordinate_scale` a `Double` and
/// `ambient_light` a `Float`.
fn dimension_type_network_tag(v: &Value) -> Option<Tag> {
    let mut root = Compound::new();
    root.insert(
        "has_fixed_time",
        Tag::Byte(if v["has_fixed_time"].as_bool().unwrap_or(false) { 1 } else { 0 }),
    );
    root.insert("has_skylight", Tag::Byte(if v["has_skylight"].as_bool().unwrap_or(false) { 1 } else { 0 }));
    root.insert("has_ceiling", Tag::Byte(if v["has_ceiling"].as_bool().unwrap_or(false) { 1 } else { 0 }));
    root.insert(
        "has_ender_dragon_fight",
        Tag::Byte(if v["has_ender_dragon_fight"].as_bool().unwrap_or(false) { 1 } else { 0 }),
    );
    root.insert(
        "coordinate_scale",
        Tag::Double(v["coordinate_scale"].as_f64().unwrap_or(1.0)),
    );
    root.insert("min_y", Tag::Int(v["min_y"].as_i64().unwrap_or(0) as i32));
    root.insert("height", Tag::Int(v["height"].as_i64().unwrap_or(256) as i32));
    root.insert(
        "logical_height",
        Tag::Int(v["logical_height"].as_i64().unwrap_or(256) as i32),
    );
    // `infiniburn` is a `TagKey.hashedCodec` — a `#tag` string.
    let infiniburn = v["infiniburn"]
        .as_str()
        .map(|s| s.to_string())
        .unwrap_or_else(|| "#minecraft:infiniburn_overworld".to_string());
    root.insert("infiniburn", Tag::String(infiniburn));
    root.insert(
        "ambient_light",
        Tag::Float(v["ambient_light"].as_f64().unwrap_or(0.0) as f32),
    );
    // `monster_settings` (`DimensionType.MonsterSettings.CODEC`):
    // {monster_spawn_light_level, monster_spawn_block_light_limit,
    //  monster_spawn_distance, monster_spawn_max_slope, …} — pass
    // through as ints when the pack carries them.
    if let Some(ms) = v.get("monster_settings") {
        let mut monster = Compound::new();
        for (key, default) in [
            ("monster_spawn_light_level", 0i32),
            ("monster_spawn_block_light_limit", 0i32),
            ("monster_spawn_distance", 32i32),
            ("monster_spawn_max_slope", 32i32),
        ] {
            if let Some(n) = ms.get(key).and_then(Value::as_i64) {
                monster.insert(key, Tag::Int(n as i32));
            } else if !monster.contains_key(key) {
                monster.insert(key, Tag::Int(default));
            }
        }
        root.insert("monster_settings", Tag::Compound(monster));
    }
    if let Some(skybox) = v.get("skybox") {
        if let Some(star_brightness) = skybox.get("star_brightness").and_then(Value::as_f64) {
            let mut sb = Compound::new();
            sb.insert("star_brightness", Tag::Float(star_brightness as f32));
            if let Some(fog) = skybox.get("fog_color").and_then(Value::as_i64) {
                sb.insert("fog_color", Tag::Int(fog as i32));
            }
            root.insert("skybox", Tag::Compound(sb));
        }
    }
    if let Some(cl) = v.get("cardinal_light") {
        let mut cardinal = Compound::new();
        if let Some(t) = cl.get("type").and_then(Value::as_str) {
            cardinal.insert("type", Tag::String(t.to_string()));
        }
        if let Some(b) = cl.get("brightness").and_then(Value::as_f64) {
            cardinal.insert("brightness", Tag::Float(b as f32));
        }
        root.insert("cardinal_light", Tag::Compound(cardinal));
    }
    Some(Tag::Compound(root))
}

/// A `STRING_RGB_COLOR` field (`ExtraCodecs.STRING_RGB_COLOR`): a
/// JSON number *or* a `"#RRGGBB"` string — `ARGB.opaque` in both
/// forms (`ExtraCodecs`).
fn color_int(v: &Value, key: &str) -> Option<i32> {
    color_int_opt(v, key)
}

fn color_int_opt(v: &Value, key: &str) -> Option<i32> {
    let raw = v.get(key)?;
    match raw {
        Value::Number(n) => n.as_i64().map(|i| i as i32),
        Value::String(s) => i32::from_str_radix(s.trim_start_matches('#'), 16).ok(),
        _ => None,
    }
}

impl Default for RegistrySet {
    fn default() -> Self {
        Self::vanilla()
    }
}

#[cfg(test)]
mod datapack_tests {
    use super::*;

    #[test]
    fn collect_layer_skips_cyclic_symlinks_and_strips_utf8_bom() {
        let base = std::env::temp_dir().join(format!(
            "beichen-datapack-symlink-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let layer_dir = base.join("data/testns/worldgen/biome");
        std::fs::create_dir_all(&layer_dir).unwrap();
        // Write a UTF-8 BOM-prefixed JSON document.
        std::fs::write(layer_dir.join("bom_biome.json"), "\u{FEFF}{\"temperature\":0.5}").unwrap();
        // Add a self-referential symlink loop inside the layer directory.
        #[cfg(unix)]
        std::os::unix::fs::symlink(&layer_dir, layer_dir.join("loop_back")).unwrap();

        let mut docs = FxHashMap::default();
        collect_documents(&layer_dir, "testns", "worldgen/biome", &mut docs)
            .expect("cyclic symlink must not loop or error");
        let biome_docs = docs.get("worldgen/biome").expect("layer populated");
        let text = biome_docs
            .get("testns:bom_biome")
            .and_then(|o| o.as_deref())
            .expect("bom_biome present");
        assert_eq!(text, "{\"temperature\":0.5}", "leading UTF-8 BOM must be stripped");
        let _ = std::fs::remove_dir_all(&base);
    }
}
