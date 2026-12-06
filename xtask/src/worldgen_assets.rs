//! `cargo xtask worldgen-assets` — refresh `crates/worldgen/assets/` from the
//! vanilla server jar.
//!
//! The vanilla jar (`.vanilla/versions/<id>/server-<id>.jar`) is a plain ZIP.
//! This command reads its central directory directly (stored + deflated
//! entries) and writes, byte-verbatim:
//!
//! * `data/minecraft/structure/**.nbt` → `crates/worldgen/assets/structure/**.nbt`
//!   (1511 structure templates in 26.3). `build.rs` concatenates them into one
//!   `include_bytes!` blob, so this directory must stay byte-identical to the jar.
//! * `data/minecraft/worldgen/<kind>/**.json` →
//!   `crates/worldgen/assets/worldgen/<kind>/**.json` for every JSON kind the
//!   release ships (`JSON_KINDS`; 26.3: biome, block_state_provider, carver,
//!   density_function, feature, flat_level_generator_preset, material_condition,
//!   material_rule, multi_noise_biome_source_parameter_list, noise,
//!   noise_settings, placed_feature, processor_list, structure, structure_set,
//!   template_pool, world_preset).
//! * `data/minecraft/tags/worldgen/**.json` → `crates/worldgen/assets/tags/worldgen/**.json`
//!   (the worldgen tag layers: biome, feature, flat_level_generator_preset,
//!   structure, world_preset).
//! * `assets/dimension/{overworld,the_nether,the_end}.json`: the vanilla 26.3
//!   jar has no standalone `data/minecraft/dimension/` documents (dimensions
//!   live inside `worldgen/world_preset/*.json`), so the three dimension
//!   documents are sliced out of `worldgen/world_preset/normal.json` exactly as
//!   they were produced before (pretty-printed, 2-space, key order preserved).
//!
//! `--tree <dir>` reads another vanilla tree (`--tree .vanilla-26.3` for a
//! pinned release that is not the active one; `cargo xtask version activate` is
//! never run by a worker). `--check` reports drift and exits 1 without writing,
//! and stale files (removed from the jar) are deleted on a real run.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use flate2::read::DeflateDecoder;

use crate::Res;

const NBT_PREFIX: &str = "data/minecraft/structure/";
const NBT_DIR: &str = "crates/worldgen/assets/structure";
const JSON_PREFIX: &str = "data/minecraft/worldgen/";
const JSON_DIR: &str = "crates/worldgen/assets/worldgen";
const TAG_PREFIX: &str = "data/minecraft/tags/worldgen/";
const TAG_DIR: &str = "crates/worldgen/assets/tags/worldgen";
const DIM_DIR: &str = "crates/worldgen/assets/dimension";
/// Vanilla dimensions, in the order the sliced documents are written.
const DIMENSIONS: [&str; 3] = [
    "minecraft:overworld",
    "minecraft:the_nether",
    "minecraft:the_end",
];

/// The `data/minecraft/worldgen/<kind>/` registries the crate embeds: every
/// JSON kind the 26.3 jar ships.
const JSON_KINDS: [&str; 17] = [
    "biome",
    "block_state_provider",
    "carver",
    "density_function",
    "feature",
    "flat_level_generator_preset",
    "material_condition",
    "material_rule",
    "multi_noise_biome_source_parameter_list",
    "noise",
    "noise_settings",
    "placed_feature",
    "processor_list",
    "structure",
    "structure_set",
    "template_pool",
    "world_preset",
];

/// Server jar of `tree` (a `.vanilla`-style directory naming its release in
/// `version.json`). Defaults to the active `.vanilla/` release.
fn jar_path(tree: Option<&str>) -> Res<String> {
    let dir = Path::new(tree.unwrap_or(crate::version::ACTIVE));
    let id = crate::version::tree_id(dir)?;
    Ok(format!("{}/versions/{id}/server-{id}.jar", dir.display()))
}

/// One central-directory entry of interest.
struct Entry {
    name: String,
    method: u16,
    compressed_size: u64,
    local_header_offset: u64,
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    let mut v = [0u8; 8];
    v.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(v)
}

/// Read the ZIP central directory. Zip64 extra fields are honoured for
/// sizes/offsets; encrypted or exotic entries are never present in the jar.
fn read_central_directory(data: &[u8]) -> Res<Vec<Entry>> {
    // End Of Central Directory: scan backwards for its signature.
    let eocd = (0..data.len().saturating_sub(21))
        .rev()
        .find(|&i| u32_at(data, i) == 0x0605_4b50)
        .ok_or("not a zip: no end-of-central-directory record")?;
    let count = u16_at(data, eocd + 10) as usize;
    let offset = u32_at(data, eocd + 16) as usize;
    if offset == 0xffff_ffff {
        return Err("zip64 archives are not supported by worldgen-assets".into());
    }
    let mut out = Vec::with_capacity(count);
    let mut p = offset;
    for _ in 0..count {
        if p + 46 > data.len() || u32_at(data, p) != 0x0201_4b50 {
            return Err(format!("bad central directory entry at {p}"));
        }
        let method = u16_at(data, p + 10);
        let mut compressed_size = u32_at(data, p + 20) as u64;
        let mut local_header_offset = u32_at(data, p + 42) as u64;
        let name_len = u16_at(data, p + 28) as usize;
        let extra_len = u16_at(data, p + 30) as usize;
        let comment_len = u16_at(data, p + 32) as usize;
        let name = String::from_utf8_lossy(&data[p + 46..p + 46 + name_len]).into_owned();
        // Zip64 extended information extra field (0x0001) carries the real
        // values when the 32-bit fields are saturated.
        let extra = &data[p + 46 + name_len..p + 46 + name_len + extra_len];
        let mut e = 0usize;
        while e + 4 <= extra.len() {
            let id = u16_at(extra, e);
            let size = u16_at(extra, e + 2) as usize;
            let body = &extra[e + 4..(e + 4 + size).min(extra.len())];
            if id == 0x0001 {
                let mut b = 0usize;
                if compressed_size == 0xffff_ffff && b + 8 <= body.len() {
                    compressed_size = u64_at(body, b);
                    b += 8;
                }
                if local_header_offset == 0xffff_ffff && b + 8 <= body.len() {
                    local_header_offset = u64_at(body, b);
                }
            }
            e += 4 + size;
        }
        out.push(Entry {
            name,
            method,
            compressed_size,
            local_header_offset,
        });
        p += 46 + name_len + extra_len + comment_len;
    }
    Ok(out)
}

fn entry_read(data: &[u8], e: &Entry) -> Res<Vec<u8>> {
    let h = e.local_header_offset as usize;
    if h + 30 > data.len() || u32_at(data, h) != 0x0403_4b50 {
        return Err(format!("bad local header for {}", e.name));
    }
    let name_len = u16_at(data, h + 26) as usize;
    let extra_len = u16_at(data, h + 28) as usize;
    let start = h + 30 + name_len + extra_len;
    let end = start + e.compressed_size as usize;
    if end > data.len() {
        return Err(format!("truncated entry {}", e.name));
    }
    let raw = &data[start..end];
    match e.method {
        0 => Ok(raw.to_vec()),
        8 => {
            let mut out = Vec::new();
            DeflateDecoder::new(raw)
                .read_to_end(&mut out)
                .map_err(|err| format!("inflate {}: {err}", e.name))?;
            Ok(out)
        }
        m => Err(format!("unsupported compression method {m} for {}", e.name)),
    }
}

/// Repository-relative target path for an interesting jar entry.
fn target_path(name: &str) -> Option<PathBuf> {
    if let Some(rest) = name.strip_prefix(NBT_PREFIX) {
        if rest.ends_with(".nbt") && !rest.is_empty() {
            return Some(Path::new(NBT_DIR).join(rest));
        }
        return None;
    }
    if let Some(rest) = name.strip_prefix(TAG_PREFIX) {
        if !rest.ends_with(".json") || rest.is_empty() {
            return None;
        }
        // Tags nest too (`tags/worldgen/biome/has_structure/...`).
        return Some(Path::new(TAG_DIR).join(rest));
    }
    let rest = name.strip_prefix(JSON_PREFIX)?;
    let (kind, tail) = rest.split_once('/')?;
    if !JSON_KINDS.contains(&kind) || !tail.ends_with(".json") {
        return None;
    }
    // Keep the pool's subdirectory structure: the resource id is the whole
    // path (`minecraft:village/plains/houses`), and flat names collide.
    Some(Path::new(JSON_DIR).join(kind).join(tail))
}

/// Delete files under `dir` that are not in `keep`; returns what was removed.
fn prune(dir: &Path, keep: &[PathBuf]) -> Res<Vec<PathBuf>> {
    let mut removed = Vec::new();
    if !dir.exists() {
        return Ok(removed);
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).map_err(|e| format!("{d:?}: {e}"))? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.is_dir() {
                stack.push(path);
            } else if !keep.contains(&path) {
                fs::remove_file(&path).map_err(|e| format!("{path:?}: {e}"))?;
                removed.push(path);
            }
        }
    }
    Ok(removed)
}

/// `assets/dimension/<name>.json` documents sliced out of
/// `worldgen/world_preset/normal.json`. The value is rebuilt from the parsed
/// document in the same key order the files have always carried (`type`,
/// `generator`), rendered with two-space indentation and a trailing newline.
fn dimension_documents(preset: &serde_json::Value) -> Vec<(&'static str, String)> {
    let dims = &preset["dimensions"];
    DIMENSIONS
        .iter()
        .map(|key| {
            let name = key.strip_prefix("minecraft:").unwrap_or(key);
            let dim = dims
                .get(*key)
                .unwrap_or_else(|| panic!("world_preset/normal.json has no {key}"));
            let mut doc = serde_json::Map::new();
            doc.insert("type".into(), dim["type"].clone());
            let generator = &dim["generator"];
            let mut g = serde_json::Map::new();
            g.insert("type".into(), generator["type"].clone());
            let bs = &generator["biome_source"];
            let mut b = serde_json::Map::new();
            b.insert("type".into(), bs["type"].clone());
            // `preset` first, then any other key the biome source carries.
            if let Some(preset) = bs.get("preset") {
                b.insert("preset".into(), preset.clone());
            }
            for (k, v) in bs.as_object().unwrap() {
                if k != "type" && k != "preset" {
                    b.insert(k.clone(), v.clone());
                }
            }
            g.insert("biome_source".into(), serde_json::Value::Object(b));
            g.insert("settings".into(), generator["settings"].clone());
            doc.insert("generator".into(), serde_json::Value::Object(g));
            let body = serde_json::to_string_pretty(&serde_json::Value::Object(doc)).unwrap();
            (name, format!("{body}\n"))
        })
        .collect()
}

pub fn worldgen_assets(args: &[String]) -> Res<i32> {
    let check = args.iter().any(|a| a == "--check");
    let mut tree: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--check" => {}
            "--tree" => {
                i += 1;
                let dir = args
                    .get(i)
                    .ok_or("--tree needs a directory (e.g. .vanilla-26.3)")?;
                tree = Some(dir.as_str());
            }
            other => return Err(format!("unknown worldgen-assets argument {other}")),
        }
        i += 1;
    }
    let jar = jar_path(tree)?;
    if !Path::new(&jar).exists() {
        return Err(format!("{jar} not found; run from the repo root"));
    }
    let data = fs::read(&jar).map_err(|e| format!("{jar}: {e}"))?;
    let entries = read_central_directory(&data)?;

    let mut written = 0usize;
    let mut bytes = 0usize;
    let mut changed = Vec::new();
    let mut keep_nbt: Vec<PathBuf> = Vec::new();
    let mut keep_json: Vec<PathBuf> = Vec::new();
    let mut keep_tags: Vec<PathBuf> = Vec::new();
    let mut preset: Option<serde_json::Value> = None;
    for e in &entries {
        if e.name.ends_with('/') {
            continue;
        }
        let Some(path) = target_path(&e.name) else {
            continue;
        };
        if path.starts_with(NBT_DIR) {
            keep_nbt.push(path.clone());
        } else if path.starts_with(TAG_DIR) {
            keep_tags.push(path.clone());
        } else {
            keep_json.push(path.clone());
        }
        let body = entry_read(&data, e)?;
        if e.name == "data/minecraft/worldgen/world_preset/normal.json" {
            preset = serde_json::from_slice(&body).ok();
        }
        bytes += body.len();
        written += 1;
        let same = fs::read(&path).map(|old| old == body).unwrap_or(false);
        if !same {
            changed.push(path.clone());
            if !check {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).map_err(|err| format!("{parent:?}: {err}"))?;
                }
                fs::write(&path, &body).map_err(|err| format!("{path:?}: {err}"))?;
            }
        }
    }

    // `assets/dimension/*.json` are derived from `world_preset/normal.json`.
    let mut keep_dims: Vec<PathBuf> = Vec::new();
    let dims = preset
        .as_ref()
        .map(dimension_documents)
        .unwrap_or_default();
    for (name, body) in dims {
        let path = Path::new(DIM_DIR).join(format!("{name}.json"));
        keep_dims.push(path.clone());
        let same = fs::read(&path).map(|old| old == body.as_bytes()).unwrap_or(false);
        if !same {
            changed.push(path.clone());
            if !check {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).map_err(|err| format!("{parent:?}: {err}"))?;
                }
                fs::write(&path, &body).map_err(|err| format!("{path:?}: {err}"))?;
            }
        }
    }

    let mut removed = prune(Path::new(NBT_DIR), &keep_nbt)?;
    for kind in JSON_KINDS {
        removed.extend(prune(&Path::new(JSON_DIR).join(kind), &keep_json)?);
    }
    removed.extend(prune(Path::new(TAG_DIR), &keep_tags)?);
    removed.extend(prune(Path::new(DIM_DIR), &keep_dims)?);

    println!(
        "worldgen-assets: {written} files, {:.2} MiB {}",
        bytes as f64 / (1024.0 * 1024.0),
        if check { "checked" } else { "extracted" }
    );
    println!("  jar           : {jar}");
    println!("  structure nbt : {} files", keep_nbt.len());
    println!("  worldgen json : {} files", keep_json.len());
    println!("  worldgen tags : {} files", keep_tags.len());
    println!("  dimension     : {} files", keep_dims.len());
    if !changed.is_empty() {
        println!("  {} file(s) differ:", changed.len());
        for p in changed.iter().take(10) {
            println!("    {}", p.display());
        }
        if changed.len() > 10 {
            println!("    … {} more", changed.len() - 10);
        }
    }
    if !removed.is_empty() {
        println!(
            "  {} stale file(s) {}",
            removed.len(),
            if check { "found" } else { "removed" }
        );
    }
    if check && (!changed.is_empty() || !removed.is_empty()) {
        return Ok(1);
    }
    Ok(0)
}
