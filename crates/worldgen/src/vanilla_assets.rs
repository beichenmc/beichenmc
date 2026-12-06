//! Runtime loader for Minecraft worldgen data (`worldgen/**`, `dimension/**`,
//! `tags/worldgen/**`, and `structure/**/*.nbt`).
//!
//! Replaces the old build-time `build.rs` embeddings so prebuilt `mc-worldgen`
//! binaries carry zero Mojang assets and instead load them on demand from the
//! local runtime data directory (`$BEICHEN_DATA_DIR`, `./vanilla-data/`, or dev
//! fallback `crates/worldgen/assets/`).

use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use mc_data::DataError;

/// Lazy runtime slice handle backed by [`WorldgenAssets`].
///
/// Implements [`Deref`], [`AsRef`], and [`IntoIterator`] over `[(&'static str, &'static str)]`
/// so existing callers (`&TABLE`, `TABLE.len()`, `for (id, json) in TABLE`, `ids(TABLE)`)
/// work unchanged without copying.
#[derive(Clone, Copy)]
pub struct AssetTable(fn(&'static WorldgenAssets) -> &'static [(&'static str, &'static str)]);

impl AssetTable {
    #[inline]
    pub const fn new(
        get: fn(&'static WorldgenAssets) -> &'static [(&'static str, &'static str)],
    ) -> Self {
        Self(get)
    }

    #[inline]
    pub fn as_slice(self) -> &'static [(&'static str, &'static str)] {
        (self.0)(assets())
    }
}

impl Deref for AssetTable {
    type Target = [(&'static str, &'static str)];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl AsRef<[(&'static str, &'static str)]> for AssetTable {
    #[inline]
    fn as_ref(&self) -> &[(&'static str, &'static str)] {
        self.as_slice()
    }
}

impl IntoIterator for AssetTable {
    type Item = &'static (&'static str, &'static str);
    type IntoIter = std::slice::Iter<'static, (&'static str, &'static str)>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<'a> IntoIterator for &'a AssetTable {
    type Item = &'static (&'static str, &'static str);
    type IntoIter = std::slice::Iter<'static, (&'static str, &'static str)>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

type TableSlice = &'static [(&'static str, &'static str)];
type NbtIndexSlice = &'static [(&'static str, u32, u32)];

/// Process-lifetime worldgen tables loaded from the runtime data directory.
pub struct WorldgenAssets {
    pub noise: TableSlice,
    pub density_function: TableSlice,
    pub noise_settings: TableSlice,
    pub material_rule: TableSlice,
    pub material_condition: TableSlice,
    pub multi_noise_biome_source_parameter_list: TableSlice,
    pub world_preset: TableSlice,
    pub dimension: TableSlice,
    pub configured_carver: TableSlice,
    pub biome: TableSlice,
    pub configured_feature: TableSlice,
    pub placed_feature: TableSlice,
    pub configured_feature_tags: TableSlice,
    pub block_state_provider: TableSlice,
    pub structure: TableSlice,
    pub structure_set: TableSlice,
    pub template_pool: TableSlice,
    pub processor_list: TableSlice,
    pub structure_tags: TableSlice,
    pub structure_nbt_index: NbtIndexSlice,
    pub structure_nbt_blob: &'static [u8],
}

static ASSETS: OnceLock<WorldgenAssets> = OnceLock::new();

/// Returns `true` if vanilla worldgen assets have already been loaded into memory.
pub fn is_initialized() -> bool {
    ASSETS.get().is_some()
}

/// Resolve the active `worldgen` asset root directory (`<data-dir>/worldgen` or dev fallback).
pub fn resolve_worldgen_dir() -> Result<PathBuf, DataError> {
    match mc_data::resolve_asset_path("worldgen", Some("crates/worldgen/assets")) {
        Ok(p) if p.join("worldgen/noise").is_dir() && p.join("dimension/overworld.json").is_file() => {
            Ok(p)
        }
        Ok(p) => Err(DataError(format!(
            "Incomplete worldgen runtime assets under `{}` (missing `worldgen/noise` or `dimension/overworld.json`).\n\
             Re-run extraction: `cargo run -p beichen-vanilla-extract -- extract --accept-eula`",
            p.display()
        ))),
        Err(err) => {
            let explicit_data_dir = std::env::var("BEICHEN_DATA_DIR")
                .ok()
                .is_some_and(|v| !v.trim().is_empty());
            if !explicit_data_dir {
                let crate_local = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
                if crate_local.join("worldgen/noise").is_dir()
                    && crate_local.join("dimension/overworld.json").is_file()
                {
                    return Ok(crate_local);
                }
            }
            Err(err)
        }
    }
}

/// Initialize worldgen runtime tables by resolving the active data directory.
///
/// Idempotent once initialized.
pub fn init() -> Result<(), DataError> {
    if ASSETS.get().is_some() {
        return Ok(());
    }
    let dir = resolve_worldgen_dir()?;
    init_from_dir(&dir)
}

/// Initialize worldgen runtime tables from an explicit `worldgen` root directory
/// (containing `worldgen/`, `dimension/`, `tags/worldgen/`, and `structure/`).
///
/// Idempotent once initialized.
pub fn init_from_dir(worldgen_dir: &Path) -> Result<(), DataError> {
    if ASSETS.get().is_some() {
        return Ok(());
    }
    let loaded = WorldgenAssets::load(worldgen_dir)?;
    let _ = ASSETS.set(loaded);
    Ok(())
}

#[inline]
pub(crate) fn assets() -> &'static WorldgenAssets {
    ASSETS.get_or_init(|| {
        let dir = resolve_worldgen_dir().unwrap_or_else(|e| panic!("mc-worldgen: {e}"));
        WorldgenAssets::load(&dir).unwrap_or_else(|e| panic!("mc-worldgen: {e}"))
    })
}

/// Look up one vanilla structure template's raw NBT bytes by id (`minecraft:...`).
pub fn structure_nbt(id: &str) -> Option<&'static [u8]> {
    let qualified = if id.contains(':') {
        id.to_owned()
    } else {
        format!("minecraft:{id}")
    };
    let a = assets();
    a.structure_nbt_index
        .binary_search_by(|(key, _, _)| (*key).cmp(qualified.as_str()))
        .ok()
        .map(|i| {
            let (_, offset, len) = a.structure_nbt_index[i];
            &a.structure_nbt_blob[offset as usize..(offset + len) as usize]
        })
}

/// Every loaded structure template id (sorted).
pub fn structure_nbt_ids() -> Vec<&'static str> {
    assets()
        .structure_nbt_index
        .iter()
        .map(|(id, _, _)| *id)
        .collect()
}

fn leak_str(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn collect_json_rec(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<(&'static str, &'static str)>,
) -> Result<(), DataError> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| DataError(format!("reading `{}`: {e}", dir.display())))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| DataError(format!("reading entry in `{}`: {e}", dir.display())))?
        .into_iter()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            let next = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            collect_json_rec(&path, &next, out)?;
            continue;
        }
        let Some(file) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(stem) = file.strip_suffix(".json") else {
            continue;
        };
        let id = if prefix.is_empty() {
            format!("minecraft:{stem}")
        } else {
            format!("minecraft:{prefix}/{stem}")
        };
        let text = fs::read_to_string(&path)
            .map_err(|e| DataError(format!("reading `{}`: {e}", path.display())))?;
        out.push((leak_str(id), leak_str(text)));
    }
    Ok(())
}

fn load_json_table(root: &Path, rel: &str) -> Result<TableSlice, DataError> {
    let dir = root.join(rel);
    let mut out = Vec::new();
    collect_json_rec(&dir, "", &mut out)?;
    Ok(Box::leak(out.into_boxed_slice()))
}

fn collect_nbt_rec(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), DataError> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| DataError(format!("reading `{}`: {e}", dir.display())))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| DataError(format!("reading entry in `{}`: {e}", dir.display())))?
        .into_iter()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_nbt_rec(&path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("nbt") {
            out.push(path);
        }
    }
    Ok(())
}

fn load_structure_nbt(root: &Path) -> Result<(NbtIndexSlice, &'static [u8]), DataError> {
    let base = root.join("structure");
    let mut files = Vec::new();
    collect_nbt_rec(&base, &mut files)?;
    let mut entries: Vec<(String, PathBuf)> = files
        .into_iter()
        .filter_map(|path| {
            let rel = path.strip_prefix(&base).ok()?.to_string_lossy().replace('\\', "/");
            let stem = rel.strip_suffix(".nbt")?;
            Some((format!("minecraft:{stem}"), path))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut blob = Vec::new();
    let mut index = Vec::with_capacity(entries.len());
    for (id, path) in entries {
        let bytes = fs::read(&path)
            .map_err(|e| DataError(format!("reading `{}`: {e}", path.display())))?;
        let offset = u32::try_from(blob.len())
            .map_err(|_| DataError("worldgen structure NBT blob exceeds u32 length".into()))?;
        let len = u32::try_from(bytes.len())
            .map_err(|_| DataError(format!("structure `{id}` exceeds u32 length")))?;
        blob.extend_from_slice(&bytes);
        index.push((leak_str(id), offset, len));
    }

    Ok((
        Box::leak(index.into_boxed_slice()),
        Box::leak(blob.into_boxed_slice()),
    ))
}

impl WorldgenAssets {
    fn load(root: &Path) -> Result<Self, DataError> {
        let (structure_nbt_index, structure_nbt_blob) = load_structure_nbt(root)?;
        Ok(Self {
            noise: load_json_table(root, "worldgen/noise")?,
            density_function: load_json_table(root, "worldgen/density_function")?,
            noise_settings: load_json_table(root, "worldgen/noise_settings")?,
            material_rule: load_json_table(root, "worldgen/material_rule")?,
            material_condition: load_json_table(root, "worldgen/material_condition")?,
            multi_noise_biome_source_parameter_list: load_json_table(
                root,
                "worldgen/multi_noise_biome_source_parameter_list",
            )?,
            world_preset: load_json_table(root, "worldgen/world_preset")?,
            dimension: load_json_table(root, "dimension")?,
            configured_carver: load_json_table(root, "worldgen/carver")?,
            biome: load_json_table(root, "worldgen/biome")?,
            configured_feature: load_json_table(root, "worldgen/feature")?,
            placed_feature: load_json_table(root, "worldgen/placed_feature")?,
            configured_feature_tags: load_json_table(root, "tags/worldgen/feature")?,
            block_state_provider: load_json_table(root, "worldgen/block_state_provider")?,
            structure: load_json_table(root, "worldgen/structure")?,
            structure_set: load_json_table(root, "worldgen/structure_set")?,
            template_pool: load_json_table(root, "worldgen/template_pool")?,
            processor_list: load_json_table(root, "worldgen/processor_list")?,
            structure_tags: load_json_table(root, "tags/worldgen/structure")?,
            structure_nbt_index,
            structure_nbt_blob,
        })
    }
}
