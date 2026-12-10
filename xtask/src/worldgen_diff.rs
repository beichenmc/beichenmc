//! `cargo xtask worldgen-diff` — compare mc-worldgen output to a vanilla Anvil world.
//!
//! Stages:
//! * `noise` / `noise-fluid` — `fill_from_noise` (BIOMES + NOISE statuses).
//! * `surface` / `surface-fluid` — `generate_to_surface` (BIOMES + NOISE +
//!   SURFACE statuses: `SurfaceSystem.buildSurface`).
//!
//! `-fluid` stages compare against references generated with real water, so
//! they are diagnostic only: vanilla fluid post-processing (`ChunkMap.
//! postProcessGeneration`, see `tools/worldgen-probe/gen-reference-worlds.py`)
//! rewrites flowing fluids after generation. The plain stages use the
//! fluid-free `stage-*-static` packs and are the acceptance runs.
//!
//! Every stage compares block states, the WORLD_SURFACE_WG / OCEAN_FLOOR_WG
//! heightmaps and the per-section biome palettes (quart resolution).
//!
//! `--build-mask <DIR>` derives a *stable-cell* mask from ≥2 reference runs
//! (`--ref` repeated) of the same seed/rect: vanilla's own decorate is not
//! run-to-run deterministic (cross-chunk writes race under parallel
//! generation), so cells whose reference value differs between two identical
//! runs can never be matched.  `--stable-mask <DIR>` compares only the cells
//! the mask marks stable and reports the stable-cell fraction; see
//! [`StableMask`] and `tools/worldgen-probe/acceptance.sh`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::{Chunk, ChunkStore, Section};
use serde_json::{json, Value};

use crate::serve::Ctx;
use crate::worldgen_replay;
use crate::Res;

const MAX_MISMATCHES_PER_CHUNK: usize = 20;

/// `RegionChunks` over the diff harness's 3×3 chunk map.
#[derive(Default)]
struct FeatureChunks(
    std::collections::HashMap<(i32, i32), mc_worldgen::feature::region::FeatureChunk>,
);

impl mc_worldgen::feature::region::RegionChunks for FeatureChunks {
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.0.contains_key(&(chunk_x, chunk_z))
    }

    fn chunk(&self, chunk_x: i32, chunk_z: i32) -> &mc_worldgen::feature::region::FeatureChunk {
        self.0
            .get(&(chunk_x, chunk_z))
            .unwrap_or_else(|| panic!("chunk [{chunk_x}, {chunk_z}] outside the region"))
    }

    fn chunk_mut(
        &mut self,
        chunk_x: i32,
        chunk_z: i32,
    ) -> &mut mc_worldgen::feature::region::FeatureChunk {
        self.0
            .get_mut(&(chunk_x, chunk_z))
            .unwrap_or_else(|| panic!("chunk [{chunk_x}, {chunk_z}] outside the region"))
    }
}

/// Acceptance seeds. `--seed` omitted runs all of them.
const DEFAULT_SEEDS: [i64; 4] = [20260930, 0, -1, 123456789];
/// Origin 64×64 plus 16×16 at block ±30000 (chunk coords inclusive).
const DEFAULT_RECTS: [[i32; 4]; 3] = [
    [-32, -32, 31, 31],
    [1867, 1867, 1882, 1882],
    [-1883, -1883, -1868, -1868],
];

pub fn worldgen_diff(args: &[String]) -> Res<i32> {
    let mut ref_dirs: Vec<PathBuf> = Vec::new();
    let mut ref_before: Option<PathBuf> = None;
    let mut build_mask: Option<PathBuf> = None;
    let mut stable_mask: Option<PathBuf> = None;
    // `--race-trace DIR`: the reference's feature trace (`chunk_<cx>_<cz>.txt` per decorated chunk). A block cell
    // written by two or more decorated chunks is a cross-chunk write race (the outcome depends on the neighbours'
    // interleaving, not on the order recorded): such cells are excluded from the comparison and counted.
    let mut race_trace: Option<PathBuf> = None;
    let mut seed: Option<i64> = None;
    let mut stage = String::from("noise");
    let mut settings = String::from("minecraft:overworld");
    let mut settings_set = false;
    let mut settings_json: Option<PathBuf> = None;
    let mut dump_column: Option<(i32, i32)> = None;
    let mut carve_trace_dir: Option<PathBuf> = None;
    let mut feature_trace_dir: Option<PathBuf> = None;
    let mut dump_blocks: Option<PathBuf> = None;
    let mut trace_only = false;
    let mut row_major = false;
    let mut use_driver = false;
    // `--old-world DIR`: the pregen world whose chunks are the old side of a seam; the new chunks get their
    // blender from it (old_blend.rs). Only the terrain, carver and decoration paths use it.
    let mut old_world: Option<PathBuf> = None;
    let mut biome_preset: Option<String> = None;
    let mut dimension = String::from("minecraft:overworld");
    let mut dimension_set = false;
    let mut rects: Vec<[i32; 4]> = Vec::new();
    let mut fill_digests: Vec<PathBuf> = Vec::new();
    let mut fill_jsons: Vec<PathBuf> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--ref" => {
                i += 1;
                ref_dirs.push(PathBuf::from(args.get(i).ok_or("--ref needs a path")?));
            }
            // Build a stable-cell mask from ≥2 reference runs of the same
            // seed/rect (`--ref` repeated).  See `run_build_mask`.
            "--build-mask" => {
                i += 1;
                build_mask = Some(PathBuf::from(
                    args.get(i).ok_or("--build-mask needs an output dir")?,
                ));
            }
            // Consume a stable-cell mask built with `--build-mask`: cells the
            // mask marks unstable are excluded from the comparison (the
            // reference itself is one of several run-to-run outcomes there).
            "--stable-mask" => {
                i += 1;
                stable_mask = Some(PathBuf::from(
                    args.get(i).ok_or("--stable-mask needs a dir")?,
                ));
            }
            // Exclude cross-chunk write-race cells (see `race_trace`): the reference's feature trace directory.
            "--race-trace" => {
                i += 1;
                race_trace = Some(PathBuf::from(args.get(i).ok_or("--race-trace needs a dir")?));
            }
            "--ref-before" => {
                i += 1;
                ref_before = Some(PathBuf::from(
                    args.get(i).ok_or("--ref-before needs a path")?,
                ));
            }
            "--seed" => {
                i += 1;
                seed = Some(
                    args.get(i)
                        .ok_or("--seed needs an i64")?
                        .parse()
                        .map_err(|e| format!("--seed: {e}"))?,
                );
            }
            "--stage" => {
                i += 1;
                stage = args.get(i).ok_or("--stage needs a name")?.clone();
            }
            "--settings" => {
                i += 1;
                settings = args.get(i).ok_or("--settings needs an id")?.clone();
                settings_set = true;
            }
            "--settings-json" => {
                i += 1;
                settings_json = Some(PathBuf::from(
                    args.get(i).ok_or("--settings-json needs a path")?,
                ));
            }
            "--biome-preset" => {
                i += 1;
                biome_preset = Some(args.get(i).ok_or("--biome-preset needs an id")?.clone());
            }
            "--dimension" => {
                i += 1;
                dimension = args.get(i).ok_or("--dimension needs an id")?.clone();
                dimension_set = true;
            }
            "--dump-column" => {
                let cx: i32 = args.get(i + 1).ok_or("--dump-column needs CX CZ")?.parse().map_err(|e| format!("--dump-column: {e}"))?;
                let cz: i32 = args.get(i + 2).ok_or("--dump-column needs CX CZ")?.parse().map_err(|e| format!("--dump-column: {e}"))?;
                dump_column = Some((cx, cz));
                i += 2;
            }
            "--carve-trace" => {
                i += 1;
                carve_trace_dir = Some(PathBuf::from(
                    args.get(i).ok_or("--carve-trace needs a dir")?,
                ));
            }
            // Per-chunk feature-placement trace (`crates/worldgen/src/feature/
            // trace.rs`): one `chunk_<cx>_<cz>.txt` per decorated chunk, the
            // Rust half of the vanilla oracle in `tools/worldgen-probe/trace/`.
            "--feature-trace" => {
                i += 1;
                feature_trace_dir = Some(PathBuf::from(
                    args.get(i).ok_or("--feature-trace needs a dir")?,
                ));
            }
            // Row-major decorate model (the pre-2026-10-17 default): ignore the
            // recorded decoration order and sweep the rect and its ring in
            // forceload/row-major order. The recorded order is the default
            // whenever the reference has `decorate-order.txt`; it matches the
            // oracle to 308 block mismatches on seed 20260930 against 10,844 for
            // this model (see `influential_recorded_chunks`).
            // `--stage full` through the live generator (`GenDriver`): structure
            // starts, references and pieces, the feature scheduler and the leaf
            // ticks all come from the code the server runs. See `decorate_rect_driver`.
            "--driver" => {
                use_driver = true;
            }
            "--old-world" => {
                i += 1;
                old_world = Some(PathBuf::from(args.get(i).ok_or("--old-world needs a dir")?));
            }
            "--row-major" => {
                row_major = true;
            }
            "--trace-only" => trace_only = true,
            "--dump-blocks" => {
                i += 1;
                dump_blocks = Some(PathBuf::from(
                    args.get(i).ok_or("--dump-blocks needs a dir")?,
                ));
            }
            "--rect" => {
                let cx0: i32 = args.get(i + 1).ok_or("--rect needs CX0 CZ0 CX1 CZ1")?.parse().map_err(|e| format!("--rect: {e}"))?;
                let cz0: i32 = args.get(i + 2).ok_or("--rect needs CX0 CZ0 CX1 CZ1")?.parse().map_err(|e| format!("--rect: {e}"))?;
                let cx1: i32 = args.get(i + 3).ok_or("--rect needs CX0 CZ0 CX1 CZ1")?.parse().map_err(|e| format!("--rect: {e}"))?;
                let cz1: i32 = args.get(i + 4).ok_or("--rect needs CX0 CZ0 CX1 CZ1")?.parse().map_err(|e| format!("--rect: {e}"))?;
                rects.push([cx0, cz0, cx1, cz1]);
                i += 4;
            }
            "--fill-json" => {
                i += 1;
                fill_jsons.push(PathBuf::from(
                    args.get(i).ok_or("--fill-json needs a path")?,
                ));
            }
            "--fill-digest" => {
                i += 1;
                fill_digests.push(PathBuf::from(
                    args.get(i).ok_or("--fill-digest needs a path")?,
                ));
            }
            other => return Err(format!("unknown worldgen-diff flag {other}")),
        }
        i += 1;
    }
    let rects_explicit = !rects.is_empty();
    if rects.is_empty() {
        rects.extend_from_slice(&DEFAULT_RECTS);
    }
    // `--build-mask`: derive the stable-cell mask from ≥2 reference runs of
    // the same seed/rect and exit (no mc-worldgen generation involved).
    if let Some(out) = &build_mask {
        if stable_mask.is_some() {
            return Err("--build-mask and --stable-mask are mutually exclusive".into());
        }
        if ref_dirs.len() < 2 {
            return Err("--build-mask needs at least two --ref runs".into());
        }
        let rects = if rects_explicit {
            rects.clone()
        } else {
            reference_manifest_rects(&ref_dirs[0]).unwrap_or_else(|| rects.clone())
        };
        let ctx = Ctx::new()?;
        return run_build_mask(&ctx.root, out, &ref_dirs, &rects, &stage);
    }
    if ref_dirs.len() > 1 {
        return Err("multiple --ref runs are only meaningful with --build-mask".into());
    }
    let ref_dir: Option<PathBuf> = ref_dirs.first().cloned();
    // Enable the per-chunk feature trace before any chunk is decorated.
    if let Some(dir) = &feature_trace_dir {
        mc_worldgen::feature::trace::set_dir(dir.clone());
    }

    match stage.as_str() {
        "noise" | "noise-fluid" | "surface" | "surface-fluid" => {}
        "carvers" | "carvers-fluid" => {}
        // `features` runs the biome-decoration pass (`ChunkGenerator.
        // applyBiomeDecoration`) on top of the carvers stage output.
        "features" | "features-fluid" | "full" => {}
        // `ref-delta` compares two *reference* worlds (no mc-worldgen
        // generation): `--ref` vs `--ref-before`, i.e. exactly the writes a
        // vanilla stage applied.  Used to classify feature residuals (which
        // positions did vanilla's decoration actually touch, and with what).
        "ref-delta" => {}
        other => return Err(format!("unknown stage {other}")),
    }

    // `--stage ref-delta`: pure reference-vs-reference diff (the vanilla
    // features oracle).  Needs `--ref` (after) and `--ref-before` (before).
    if stage == "ref-delta" {
        let before = ref_before
            .as_ref()
            .ok_or("--stage ref-delta needs --ref-before <dir>")?;
        let ctx = Ctx::new()?;
        return run_ref_delta(&ctx.root, ref_dir.as_ref().ok_or("--stage ref-delta needs --ref")?, before, seed, &rects);
    }

    // `--fill-json`: compare the mc-worldgen output against the raw
    // `fillFromNoise` JSON produced by `Probe fill` (no chunk-status pipeline,
    // no post-processing), one probe file per seed.
    if !fill_jsons.is_empty() {
        let ctx = Ctx::new()?;
        let root = ctx.root;
        let override_settings: Option<Value> = match &settings_json {
            Some(p) => {
                let text = fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
                Some(serde_json::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?)
            }
            None => None,
        };
        let mut worst = 0;
        for j in &fill_jsons {
            let code =
                run_fill_diff(&root, j, seed, &settings, &dimension, override_settings.as_ref())?;
            if code != 0 {
                worst = code;
            }
        }
        return Ok(worst);
    }

    // `--fill-digest`: same comparison as --fill-json but over the per-chunk
    // FNV-1a digest emitted by `Probe fill-digest`, so the whole acceptance
    // rect set fits in a small JSON.
    if !fill_digests.is_empty() {
        let ctx = Ctx::new()?;
        let root = ctx.root;
        let override_settings: Option<Value> = match &settings_json {
            Some(p) => {
                let text = fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
                Some(serde_json::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?)
            }
            None => None,
        };
        let mut worst = 0;
        for j in &fill_digests {
            let code = run_fill_digest_diff(
                &root,
                j,
                seed,
                &settings,
                &dimension,
                override_settings.as_ref(),
            )?;
            if code != 0 {
                worst = code;
            }
        }
        return Ok(worst);
    }
    let ctx = Ctx::new()?;
    let root = ctx.root;
    let seeds: Vec<i64> = match seed {
        Some(s) => vec![s],
        None => DEFAULT_SEEDS.to_vec(),
    };
    if ref_dir.is_some() && seeds.len() != 1 {
        return Err("--ref requires --seed (cannot fan out)".into());
    }
    let mut worst = 0i32;
    for s in seeds {
        let world = match &ref_dir {
            Some(p) => p.clone(),
            None => root.join("run").join("worldgen-ref").join(format!("{stage}-{s}")),
        };
        // The manifest (`worldgen_ref.json`) records what the reference was
        // generated with: the pack directory, its `noise_settings` document,
        // the settings id and the dimension.  A pack reference is loaded as a
        // `WorldgenData` overlay, so the diff consumes the exact registry the
        // reference server had (biome ids, carvers, features, climates).
        let manifest: Option<Value> = fs::read_to_string(world.join("worldgen_ref.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        let data = std::sync::Arc::new(match manifest_datapack(&root, &world) {
            Some(pack) => mc_worldgen::worldgen_data::WorldgenData::load(&[pack])
                .map_err(|e| format!("load datapack: {e}"))?,
            None => mc_worldgen::worldgen_data::WorldgenData::Vanilla,
        });
        if !settings_set {
            if let Some(id) = manifest.as_ref().and_then(|m| m["settings"].as_str()) {
                settings = id.to_string();
            }
        }
        if !dimension_set {
            if let Some(d) = manifest.as_ref().and_then(|m| m["dimension"].as_str()) {
                dimension = d.to_string();
            }
        }
        // The biome source preset follows the dimension preset: `minecraft:overworld`
        // → overworld parameter list (`world_preset/normal.json`); under an
        // overlay it comes from the pack's own `dimension/<preset>` document.
        let biome_preset = biome_preset.clone().unwrap_or_else(|| settings.clone());
        let biome_source = mc_worldgen::BiomeSource::from_data(&data, &biome_preset);
        // A reference world may record the exact `noise_settings` document it
        // was generated with (`worldgen_ref.json` manifest, written by the
        // reference generator) so both sides use identical settings.
        let world_settings_json: Option<Value> = match &settings_json {
            Some(p) => {
                let text = fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
                Some(serde_json::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?)
            }
            None => match manifest.as_ref().and_then(|v| v["settings_json"].as_str()) {
                Some(rel) => {
                    let p = root.join(rel);
                    let text =
                        fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
                    Some(serde_json::from_str(&text).map_err(|e| e.to_string())?)
                }
                None => None,
            },
        };
        // Carver lists come from the same overlay: every biome the overlay
        // knows, with the carvers its `worldgen/biome` document lists
        // (`ConfiguredCarver` resolved over the pack's `carver`).
        //
        // Keyed by biome id (not name): `apply_carvers` resolves the
        // source chunk's biome through the dimension's `BiomeSource`,
        // whose `getNoiseBiome` returns ids in the *runtime* registry
        // order — the overlay's order when a pack is loaded, the synced
        // order otherwise. `data.carvers_for(index)` answers in that same
        // id space (the overlay's `carvers` table is indexed by the
        // overlay's biome registry; the vanilla variant by the synced
        // ids), so an id-keyed map is correct for both without a
        // name round-trip that would mis-index the overlay.
        // `data.carvers_table()` is already dense in the runtime registry's
        // id space (the overlay's biome order with a pack, the synced order
        // otherwise) — the same ids `getNoiseBiome` returns, so the sweep
        // and the carvers stage index it directly.
        let carver_map: Option<Vec<Vec<mc_worldgen::carver::ConfiguredCarver>>> =
            if stage.starts_with("carvers") || stage.starts_with("features") || stage == "full" {
                Some(data.carvers_table().to_vec())
            } else {
                None
            };
        // The features stage consumes the pack's `feature`/
        // `placed_feature`/biome `features` overrides exactly like the
        // reference server did.
        let feature_registry = if stage.starts_with("features") || stage == "full" {
            Some(data.feature_registry())
        } else {
            None
        };
        let feature_registry = feature_registry.as_ref().copied();
        // The cross-chunk write-race cells of the reference trace (`--race-trace`), built once per run.
        let racy = match &race_trace {
            Some(dir) => Some(racy_cells(dir)?),
            None => None,
        };
        // The recorded decoration order (`decorate-order.txt`) unless
        // `--row-major` is given; references without the file fall back to the
        // row-major model.
        let decorate_order = if row_major {
            None
        } else {
            reference_decorate_order(&world)
        };
        // `--driver`: the live generator (`GenDriver`) with the reference's data: its datapack when its manifest
        // names one, else the vanilla data (the seam reference is vanilla).
        let driver_data: Option<std::sync::Arc<mc_worldgen::worldgen_data::WorldgenData>> =
            if use_driver {
                Some(match manifest_datapack(&root, &world) {
                    Some(pack) => std::sync::Arc::new(
                        mc_worldgen::worldgen_data::WorldgenData::load(&[pack])
                            .map_err(|e| format!("load datapack: {e}"))?,
                    ),
                    None => std::sync::Arc::new(mc_worldgen::worldgen_data::WorldgenData::Vanilla),
                })
            } else {
                None
            };
        let old_blend = old_world
            .as_deref()
            .map(|dir| crate::old_blend::OldBlend::open(dir).map(std::sync::Arc::new))
            .transpose()?;
        let code = run_diff(
            &root,
            &world,
            s,
            &stage,
            &settings,
            &dimension,
            world_settings_json.as_ref(),
            &biome_source,
            &rects,
            decorate_order.as_deref(),
            dump_column,
            carver_map.as_deref(),
            carve_trace_dir.as_deref(),
            trace_only,
            dump_blocks.as_deref(),
            feature_registry,
            stable_mask.as_deref(),
            racy.as_ref(),
            data.clone(),
            driver_data.clone(),
            old_blend.clone(),
        )?;
        if code != 0 {
            worst = code;
        }
    }
    Ok(worst)
}

/// Chebyshev distance from a chunk to a rect: 0 inside, the ring number
/// outside (`rect_reach(0,0,1,1, 3, 5) == 4`).
fn rect_reach(cx0: i32, cz0: i32, cx1: i32, cz1: i32, cx: i32, cz: i32) -> i32 {
    let dx = if cx < cx0 {
        cx0 - cx
    } else if cx > cx1 {
        cx - cx1
    } else {
        0
    };
    let dz = if cz < cz0 {
        cz0 - cz
    } else if cz > cz1 {
        cz - cz1
    } else {
        0
    };
    dx.max(dz)
}

/// The recorded decorations that can influence the rect, in recorded order.
///
/// A decoration writes and reads only its own 3x3 (`WorldGenRegion` write
/// radius 1, `ChunkStep.blockStateWriteRadius` = 1 for FEATURES,
/// ), so a chunk can affect the rect only through a
/// chain of decorated chunks, each within Chebyshev 1 of the next. The rect's
/// own chunks seed the chain; a recorded decoration with no such chain (the
/// spawn-area chunks the server decorates at boot, ~96 chunks away here) cannot
/// touch a compared cell and is dropped.
fn influential_recorded_chunks(seq: &[(i32, i32)], rect: [i32; 4]) -> Vec<(i32, i32)> {
    let [cx0, cz0, cx1, cz1] = rect;
    let mut included: Vec<bool> = seq
        .iter()
        .map(|&(cx, cz)| rect_reach(cx0, cz0, cx1, cz1, cx, cz) == 0)
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for i in 0..seq.len() {
            if included[i] {
                continue;
            }
            let (cx, cz) = seq[i];
            let touches = (0..seq.len()).any(|j| {
                included[j] && (seq[j].0 - cx).abs() <= 1 && (seq[j].1 - cz).abs() <= 1
            });
            if touches {
                included[i] = true;
                changed = true;
            }
        }
    }
    seq.iter()
        .zip(&included)
        .filter_map(|(&chunk, &keep)| keep.then_some(chunk))
        .collect()
}

/// The block cells two or more decorated chunks write in a feature trace directory (`chunk_<cx>_<cz>.txt`, one
/// `W x=.. y=.. z=..` line per block write; `crates/worldgen/src/feature/trace.rs`, `FeatureTrace.write`). The first
/// chunk to write a cell is recorded; a second, different writer makes the cell a race cell.
fn racy_cells(dir: &Path) -> Res<std::collections::HashSet<(i32, i32, i32)>> {
    let mut first: std::collections::HashMap<(i32, i32, i32), String> = std::collections::HashMap::new();
    let mut racy = std::collections::HashSet::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("race-trace {}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) if n.starts_with("chunk_") && n.ends_with(".txt") => n.to_string(),
            _ => continue,
        };
        let text = fs::read_to_string(&path).map_err(|e| format!("race-trace {}: {e}", path.display()))?;
        for line in text.lines() {
            let Some(rest) = line.strip_prefix("W x=") else { continue };
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() < 3 {
                continue;
            }
            let (Ok(x), Some(y), Some(z)) = (
                parts[0].parse::<i32>(),
                parts[1].strip_prefix("y=").and_then(|v| v.parse::<i32>().ok()),
                parts[2].strip_prefix("z=").and_then(|v| v.parse::<i32>().ok()),
            ) else {
                continue;
            };
            let key = (x, y, z);
            if let Some(prev) = first.get(&key) {
                if *prev != name {
                    racy.insert(key);
                }
            } else {
                first.insert(key, name.clone());
            }
        }
    }
    Ok(racy)
}

/// The decoration order a reference recorded (`decorate-order.txt` next to
/// its `worldgen_ref.json`; `SEQ <n> <cx> <cz>` lines appended by the patched
/// oracle's `FeatureTrace.decorateOrder`, see
/// `tools/worldgen-probe/trace/README.txt`).  `None` for references generated
/// before the recording existed.
fn reference_decorate_order(world: &Path) -> Option<Vec<(i32, i32)>> {
    let text = fs::read_to_string(world.join("decorate-order.txt")).ok()?;
    let out: Vec<(i32, i32)> = text
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            (parts.next() == Some("SEQ")).then_some(())?;
            parts.next()?; // the sequence number (the line order is the order)
            let cx = parts.next()?.parse().ok()?;
            let cz = parts.next()?.parse().ok()?;
            Some((cx, cz))
        })
        .collect();
    (!out.is_empty()).then_some(out)
}

/// The light model's input (`FeatureRegion::light_initialised_at`): for each chunk of `wanted`, the 3×3 neighbours
/// that `full` decorated before it. `full` is the reference's recorded order (or the row-major fallback), `wanted`
/// the chunks this run replays, which are a subsequence of it.
fn decorated_before_sets(
    full: &[(i32, i32)],
    wanted: &[(i32, i32)],
) -> std::collections::HashMap<(i32, i32), std::collections::HashSet<(i32, i32)>> {
    let want: std::collections::HashSet<(i32, i32)> = wanted.iter().copied().collect();
    let mut done: std::collections::HashSet<(i32, i32)> = std::collections::HashSet::new();
    let mut out = std::collections::HashMap::new();
    for &(cx, cz) in full {
        if want.contains(&(cx, cz)) {
            let mut before = std::collections::HashSet::new();
            for dz in -1..=1 {
                for dx in -1..=1 {
                    let n = (cx + dx, cz + dz);
                    if (dx, dz) != (0, 0) && done.contains(&n) {
                        before.insert(n);
                    }
                }
            }
            out.insert((cx, cz), before);
        }
        done.insert((cx, cz));
    }
    out
}

/// One string field of a reference world's `worldgen_ref.json` manifest.
/// `None` for references without a manifest or without that field.
fn manifest_field(world: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(world.join("worldgen_ref.json")).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    Some(v[key].as_str()?.to_string())
}

/// The datapack directory a reference world was generated with, per its
/// `worldgen_ref.json` manifest (`datapack` is a root-relative path written
/// by `gen-reference-worlds.py`).  `None` for references without a manifest.
fn manifest_datapack(root: &Path, world: &Path) -> Option<PathBuf> {
    let manifest = world.join("worldgen_ref.json");
    let text = fs::read_to_string(&manifest).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let rel = v["datapack"].as_str()?;
    Some(root.join(rel))
}

/// The order the *reference* server reached `FEATURES` for a forceloaded rect.
///
/// `arena_bank` marks the rect with `forceload add` in pieces of at most 256
/// chunks (`tile_rect`, a LIFO split mirroring `ForceLoadCommand`'s limit) and
/// vanilla's `changeForceLoad` walks each piece `for (x) for (z)`
/// the ticket FIFO feeds the worldgen
/// dispatcher in that same order, so a chunk's neighbours decorate in a fixed
/// order and their writes into it (`blockStateWriteRadius` = 1) land in a
/// fixed sequence.  Cross-chunk overlaps (ore blobs, canopies) are decided by
/// it, so the harness has to decorate the rect in this order rather than
/// row-major.
fn reference_rect_order(x0: i32, z0: i32, x1: i32, z1: i32) -> Vec<(i32, i32)> {
    const LIMIT: i64 = 256;
    let mut rects = vec![(x0, z0, x1, z1)];
    let mut pieces = Vec::new();
    while let Some((a0, b0, a1, b1)) = rects.pop() {
        let (w, h) = ((a1 - a0 + 1) as i64, (b1 - b0 + 1) as i64);
        if w * h <= LIMIT {
            pieces.push((a0, b0, a1, b1));
            continue;
        }
        if w >= h {
            let mid = a0 + (w / 2) as i32;
            rects.push((a0, b0, mid - 1, b1));
            rects.push((mid, b0, a1, b1));
        } else {
            let mid = b0 + (h / 2) as i32;
            rects.push((a0, b0, a1, mid - 1));
            rects.push((a0, mid, a1, b1));
        }
    }
    let mut order = Vec::new();
    for (a0, b0, a1, b1) in pieces {
        for x in a0..=a1 {
            for z in b0..=b1 {
                order.push((x, z));
            }
        }
    }
    order
}

/// The leaf-distance relaxation the *scheduled block ticks* perform.
///
/// `TreeFeature.place` ends with `StructureTemplate.updateShapeAtEdge`
/// which calls `BlockState.updateShape` on every
/// exposed face of the tree's decay shape.
/// For leaves that is `LeavesBlock.updateShape`:
/// when `getDistanceAt(neighbour) + 1 != 1` or the leaf's own `distance`
/// differs from that value it calls `ticks.scheduleTick(pos, this, 1)` — a
/// *block* tick, not a random tick, so `random_tick_speed 0` (which the
/// reference generator sets) does not stop it. The `ticks` argument is the
/// `WorldGenRegion`, whose tick access writes into the proto chunk's tick
/// lists ( → `ProtoChunkTicks.schedule`), so the
/// tick is stored with the chunk and runs after promotion.  A forceloaded chunk is
/// `FORCED_TICKET_LEVEL = ENTITY_TICKING`, so every
/// reference chunk runs them; each tick is `LeavesBlock.tick` →
/// `updateDistance`, which rewrites the
/// distance to `min(7, min_neighbour(getDistanceAt(nb) + 1))` and, through the
/// neighbour shape updates its write triggers, cascades to quiescence.
///
/// The persisted reference distances are therefore the *fixed point* of that
/// relaxation, not the raw `TreeFeature.updateLeaves` BFS output (which can
/// leave a leaf at a higher distance when a later bucket re-pops it).  The
/// harness has to apply the same relaxation after the decoration sweep to
/// compare the reference's post-tick state.
///
/// Offline stand-in only. The live server no longer needs it: the leaf ticks a feature schedules are carried on the
/// proto chunk (`beichen-world` `proto_to_chunk`), installed into the level's scheduler when the chunk is installed
/// (`World::take_installed_ticks`, `Level::install_chunk_ticks`), saved with the chunk as `block_ticks`, and run by
/// `tick_level_scheduled`. `crates/testkit/tests/leaf_ticks.rs` checks that path through a live server. This
/// function models the same cascade offline, with no level and no tick queue, for the plain harness comparison.
fn relax_leaf_distances(chunks: &mut FeatureChunks) {
    use mc_data::block::BlockState;
    use mc_data::math::BlockPos;
    let (min_y, height) = {
        let any = chunks.0.values().next().expect("non-empty chunk map");
        (any.sections.min_y, any.sections.height)
    };
    let state_at = |chunks: &FeatureChunks, pos: BlockPos| -> Option<BlockState> {
        let (cx, cz) = (pos.x >> 4, pos.z >> 4);
        chunks
            .0
            .get(&(cx, cz))
            .map(|c| c.sections.get((pos.x & 15) as usize, pos.y, (pos.z & 15) as usize))
    };
    // `LeavesBlock.getDistanceAt` = `getOptionalDistanceAt(state).orElse(7)`
    // : logs (`#prevents_nearby_leaf_decay`) are 0,
    // a leaf carries its `distance`, anything else is 7.
    let distance_at = |state: BlockState| -> i32 {
        if mc_worldgen::feature::blocks::is_in_tag(state, "minecraft:prevents_nearby_leaf_decay") {
            return 0;
        }
        state
            .property("distance")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(7)
    };
    let is_leaf = |state: BlockState| -> bool {
        state.property("distance").is_some()
            && !mc_worldgen::feature::blocks::is_in_tag(
                state,
                "minecraft:prevents_nearby_leaf_decay",
            )
    };
    // Seeds: the leaves whose vanilla `updateShape` scheduled a block tick while
    // the trees were placed (`FeatureChunk::pending_leaf_ticks`), in chunk order.
    let mut keys: Vec<(i32, i32)> = chunks.0.keys().copied().collect();
    keys.sort();
    let mut seeds: Vec<BlockPos> = Vec::new();
    for key in &keys {
        if let Some(fc) = chunks.0.get_mut(key) {
            seeds.append(&mut fc.pending_leaf_ticks);
        }
    }
    let mut leaves: std::collections::HashMap<BlockPos, i32> = std::collections::HashMap::new();
    for (&(cx, cz), fc) in chunks.0.iter() {
        for y in min_y..min_y + height {
            for z in 0..16i32 {
                for x in 0..16i32 {
                    let state = fc.sections.get(x as usize, y, z as usize);
                    if is_leaf(state) {
                        let pos = BlockPos::new((cx << 4) + x, y, (cz << 4) + z);
                        leaves.insert(pos, distance_at(state));
                    }
                }
            }
        }
    }
    let before = leaves.clone();
    relax_scheduled_leaves(&seeds, &mut leaves, &|pos| {
        state_at(chunks, pos).map_or(7, distance_at)
    });
    for (pos, distance) in leaves {
        if before.get(&pos) == Some(&distance) {
            continue;
        }
        let (cx, cz) = (pos.x >> 4, pos.z >> 4);
        if let Some(fc) = chunks.0.get_mut(&(cx, cz)) {
            let (lx, lz) = ((pos.x & 15) as usize, (pos.z & 15) as usize);
            let state = fc.sections.get(lx, pos.y, lz);
            let updated = mc_worldgen::feature::blocks::set_prop(state, "distance", &distance.to_string());
            fc.sections.set(lx, pos.y, lz, updated);
        }
    }
}

/// The leaf tick model, run from the scheduled ticks only (the reference's
/// post-tick state). A tick recomputes one leaf as `min(7, min over the six
/// neighbours of getDistanceAt + 1)` (`LeavesBlock.updateDistance`,
/// ). A changed leaf schedules each adjacent leaf,
/// because `LeavesBlock.updateShape` schedules whenever the neighbour distance
/// is at least 1. Leaves never scheduled keep their
/// placement distance. `base` gives a non-leaf's distance: 0 for a log, else 7.
fn relax_scheduled_leaves(
    seeds: &[BlockPos],
    leaves: &mut std::collections::HashMap<BlockPos, i32>,
    base: &dyn Fn(BlockPos) -> i32,
) {
    let mut queue: std::collections::VecDeque<BlockPos> = seeds.iter().copied().collect();
    // A cascade over placement distances that are not a fixed point can cycle;
    // the budget bounds it (vanilla's tick queue is bounded per tick as well).
    let mut budget = (leaves.len() + seeds.len()) * 64 + 1024;
    while let Some(pos) = queue.pop_front() {
        let Some(&current) = leaves.get(&pos) else {
            continue;
        };
        if budget == 0 {
            break;
        }
        budget -= 1;
        let mut best = 7;
        for dir in mc_worldgen::feature::Direction::VALUES {
            let nb = mc_worldgen::feature::PosExt::relative(pos, dir);
            let d = leaves.get(&nb).copied().unwrap_or_else(|| base(nb));
            best = best.min(d + 1);
        }
        if best != current {
            leaves.insert(pos, best);
            for dir in mc_worldgen::feature::Direction::VALUES {
                let nb = mc_worldgen::feature::PosExt::relative(pos, dir);
                if leaves.contains_key(&nb) {
                    queue.push_back(nb);
                }
            }
        }
    }
}

/// `--stage features`: decorate a whole chunk rectangle once, in vanilla's
/// generation order semantics, into a persistent map.
///
/// Vanilla runs `ChunkStatusTasks.generateFeatures` (
/// 132-147` → `ChunkGenerator.applyBiomeDecoration`, :
/// 314-427`) exactly once per chunk, at the moment its 3×3 neighbourhood has
/// reached `ChunkStatus.CARVERS` (the FEATURES step requires CARVERS at radius
/// 1), and writes go through a `WorldGenRegion`
/// whose `blockStateWriteRadius` is 1 — i.e. into the chunk itself and its 8
/// neighbours.  A chunk's saved state is thus "own decoration + every write
/// from neighbours decorated afterwards", so the rect must be decorated as one
/// sweep over a live map instead of regenerating a throwaway 3×3 per chunk.
///
/// Order: the sweep walks the rect row-major (z outer, x inner — the order
/// `worldgen-diff` compares chunks in) and *then* its 1-chunk ring.  In a
/// forceloaded reference the ring sits one ticket level below the rect
/// (`ChunkLevel.fullStatus`: forced chunks are level 31, their ring 32, the
/// next ring 33 — all still FULL) and both the propagator and the worldgen
/// dispatcher queue process lower levels first, so the rect's decorations
/// land before the ring's; only the ring is compared, and only it can write
/// into the rect (write radius 1), while the d=2 ring exists to be at CARVERS
/// for the ring's own decoration.
///
/// OPEN (2026-10-07, seed 0, rect -9,-8..-8,-8, 3x byte-identical java
/// traces): two cross-chunk cells reproduce in java only if the *ring* is
/// decorated first — chunk (-9,-9)'s wildflowers at (-137,96,-125) precede the
/// rect chunk (-9,-8)'s `patch_grass_forest` air check there, and (-8,-9)'s
/// oak leaves at (-127,103,-128) precede (-8,-8)'s wildflowers
/// `MOTION_BLOCKING` read.  arena_bank pre-generates its surroundings before
/// `forceload add`, so the "rect first" model does not hold for those cells.
/// Swapping the two loops above (ring first) fixed 1 of the 4 compared chunks
/// but raised the rect's `block_mismatches` 675 -> 1363, so the reference's
/// real order is neither pure model — likely the pregen's own scheduling order
/// (see `arena_bank.py` `cells`/`pregen_radius_blocks`).  Not yet modelled.
#[allow(clippy::too_many_arguments)]
fn decorate_rect(
    rs: &mut mc_worldgen::RandomState,
    biome_source: &mc_worldgen::BiomeSource,
    biome_cache: &mut mc_worldgen::chunk::BiomePaletteCache,
    carver_map: Option<&[Vec<mc_worldgen::carver::ConfiguredCarver>]>,
    feature_registry: &mc_worldgen::feature::registry::FeatureRegistry,
    order: Option<&[(i32, i32)]>,
    seed: i64,
    settings: &str,
    rect: [i32; 4],
    level: mc_world::chunk::HeightRange,
    out: &mut std::collections::HashMap<(i32, i32), mc_worldgen::feature::region::FeatureChunk>,
    data: std::sync::Arc<mc_worldgen::worldgen_data::WorldgenData>,
    old_blend: Option<&crate::old_blend::OldBlend>,
) -> u64 {
    let [cx0, cz0, cx1, cz1] = rect;
    let mut decoration_errors = 0u64;
    // The recorded order holds every decoration the reference ran, including
    // the spawn-area chunks about 96 chunks away. Only the decorations that can
    // influence the rect are replayed (`influential_recorded_chunks`), and the
    // terrain reach is one ring beyond the deepest of them: a decorated chunk's
    // features read its own 3x3. Legacy ±2 without an order file.
    let influential = order.map(|seq| influential_recorded_chunks(seq, rect));
    let reach = match &influential {
        Some(seq) => seq
            .iter()
            .fold(2, |acc, &(cx, cz)| acc.max(rect_reach(cx0, cz0, cx1, cz1, cx, cz) + 1)),
        None => 2,
    };
    let preset = if settings.contains("nether") {
        "nether"
    } else if settings.contains("end") {
        "end"
    } else {
        "overworld"
    };
    let sampler = mc_worldgen::climate::Sampler::from_router(rs.router());
    // The base chunks: the rect and the ring the decorations read (`reach`).
    let base: Vec<(i32, i32)> = (cz0 - reach..=cz1 + reach)
        .flat_map(|cz| (cx0 - reach..=cx1 + reach).map(move |cx| (cx, cz)))
        .collect();
    // The chunks the sweep decorates, in the order it decorates them: the
    // recorded sequence (`decorate-order.txt`) restricted to the influential
    // chunks, or — reference generated before the recording existed — the
    // rect in the forceload order the reference's ticket FIFO implies, then
    // the ring row-major.
    let decorated_order: Vec<(i32, i32)> = match &influential {
        Some(seq) => seq.clone(),
        None => {
            let mut order = reference_rect_order(cx0, cz0, cx1, cz1);
            for cz in cz0 - 1..=cz1 + 1 {
                for cx in cx0 - 1..=cx1 + 1 {
                    if cx < cx0 || cx > cx1 || cz < cz0 || cz > cz1 {
                        order.push((cx, cz));
                    }
                }
            }
            order
        }
    };
    // The light model (`FeatureRegion::light_initialised_at`): each replayed chunk sees the neighbours the
    // *full* recorded order decorated before it, not only the influential ones.
    let lit_before = decorated_before_sets(order.unwrap_or(&decorated_order), &decorated_order);
    // `WGD_NO_LIGHT=1`: the A/B baseline, the same pass without the light term (every column lit). The nether has no
    // sky light (`has_skylight: false`), so it keeps that old answer as the live driver does.
    let no_light = std::env::var_os("WGD_NO_LIGHT").is_some() || preset == "nether";
    // STRUCTURE_STARTS (`ChunkStatusTasks.generateStructureStarts` →
    // `ChunkGenerator.createStructures`) and
    // STRUCTURE_REFERENCES (`ChunkGenerator.createReferences`,
    // ) for every base chunk and every decorated
    // chunk. The recorded-order path used to skip both statuses, so no structure
    // piece ever landed in the map (the FULL residual: mineshaft CAVE_AIR boxes,
    // planks, rails). Starts are created for every chunk a base or decorated chunk
    // can reference (the r8 source ring) and are pure per-chunk math, so this
    // loop's order is unobservable.
    let registry = data.structure_registry();
    let generator = mc_worldgen::structure::column::NoiseChunkGenerator::from_data(&data, preset);
    let mut structure_state = mc_worldgen::structure::set::StructureState::create_for_normal_with(
        Some(data.as_ref()),
        &registry.sets,
        &|id| registry.structure_biomes(id),
        &generator.biome_source,
        seed,
    );
    structure_state.ensure_structures_generated(&generator.biome_source, &sampler);
    // `Structure.GenerationContext.heightAccessor` is the `ChunkAccess` the
    // start is generated for,
    // i.e. the level's height accessor.
    let height_accessor =
        mc_worldgen::structure::HeightAccessor::new(level.min_y, level.height as i32);
    let mut source_chunks: Vec<(i32, i32)> = Vec::new();
    for &(cx, cz) in base.iter().chain(decorated_order.iter()) {
        for dz in -8..=8i32 {
            for dx in -8..=8i32 {
                source_chunks.push((cx + dx, cz + dz));
            }
        }
    }
    source_chunks.sort_unstable();
    source_chunks.dedup();
    let mut starts: std::collections::HashMap<(i32, i32), mc_worldgen::structure::GenStructureChunk> =
        std::collections::HashMap::new();
    for &(sx, sz) in &source_chunks {
        let mut chunk_starts = mc_worldgen::structure::GenStructureChunk::default();
        mc_worldgen::structure::check::create_structure_starts(
            registry,
            &structure_state,
            &generator,
            rs,
            &sampler,
            seed,
            height_accessor,
            ChunkPos { x: sx, z: sz },
            &mut chunk_starts,
        );
        starts.insert((sx, sz), chunk_starts);
    }
    // Each chunk's `structuresRefences`, sorted by structure id (the driver's
    // `entry_refs`), from its r8 start ring.
    let mut references: std::collections::HashMap<(i32, i32), Vec<(String, Vec<i64>)>> =
        std::collections::HashMap::new();
    for &(cx, cz) in base.iter().chain(decorated_order.iter()) {
        if references.contains_key(&(cx, cz)) {
            continue;
        }
        let refs = mc_worldgen::structure::check::fill_structure_references(
            ChunkPos { x: cx, z: cz },
            starts.iter().filter_map(|(&(sx, sz), chunk_starts)| {
                ((sx - cx).abs() <= 8 && (sz - cz).abs() <= 8)
                    .then_some((ChunkPos { x: sx, z: sz }, &chunk_starts.starts))
            }),
        );
        let mut sorted: Vec<(String, Vec<i64>)> = refs.into_iter().collect();
        sorted.sort_by(|a, b| a.0.cmp(&b.0));
        references.insert((cx, cz), sorted);
    }
    // NOISE through CARVERS of each base chunk, with the chunk's
    // `Beardifier.forStructuresInChunk` (`NoiseBasedChunkGenerator.createNoiseChunk`,
    // ) over its references: the terrain
    // adaptation of the structures that reach it.
    let carvers_table = carver_map.unwrap_or(&[]);
    let rule_source = mc_worldgen::surface_rules::parse_rule_source_with(
        &data,
        &rs.settings_json()["material_rule"],
    )
    .unwrap_or_else(|why| panic!("noise settings {settings} material_rule: {why}"));
    for &(cx, cz) in &base {
        // An old chunk of the reference world is final stored terrain: vanilla reads it from storage and does not
        // run its status steps again (the features of a new chunk read its blocks as they are).
        if let Some(stored) = old_blend.and_then(|o| o.load_old(ChunkPos { x: cx, z: cz })) {
            out.insert(
                (cx, cz),
                mc_worldgen::old_chunks::feature_chunk_from_stored(
                    &beichen_world::old_chunks::ChunkOldView(stored.clone()),
                    ChunkPos { x: cx, z: cz },
                    level.min_y,
                    level.height as i32,
                    -64,
                    384,
                ),
            );
            continue;
        }
        let refs = references.get(&(cx, cz)).map(Vec::as_slice).unwrap_or(&[]);
        let beardifier = mc_worldgen::structure::beardifier::Beardifier::for_references(
            registry,
            ChunkPos { x: cx, z: cz },
            refs,
            |source, structure_id| {
                starts
                    .get(&(source.x, source.z))
                    .and_then(|chunk_starts| chunk_starts.get_start(structure_id))
                    .cloned()
            },
        );
        let blender = old_blend.map(|o| o.blender_at(cx, cz));
        let proto = mc_worldgen::generate_to_carvers(
            rs,
            cx,
            cz,
            biome_source,
            biome_cache,
            carvers_table,
            None,
            level.min_y,
            level.height as i32,
            &rule_source,
            Some(std::sync::Arc::new(beardifier)),
            blender.as_ref(),
        );
        out.insert(
            (cx, cz),
            mc_worldgen::feature::region::FeatureChunk::new(proto),
        );
    }
    // The placement context keeps the generator's (noise settings) extent
    // the level height only shapes the
    // chunks and the structure-generation accessor below.
    let (min_y, gen_depth) = {
        let center = out.get(&(cx0, cz0)).expect("center chunk");
        (center.sections.gen_min_y, center.sections.gen_depth)
    };
    let sea_level = rs.settings_json()["sea_level"].as_i64().unwrap_or(63) as i32;
    let worldgen = mc_worldgen::feature::WorldgenContext {
        min_y,
        gen_depth,
        sea_level,
        seed,
        use_legacy_random: rs.settings_json()["legacy_random_source"]
            .as_bool()
            .unwrap_or(false),
        climates: std::sync::Arc::from(mc_worldgen::biome_source::biome_climates()),
    };
    let mut chunks = FeatureChunks(std::mem::take(out));
    // The outer heightmap reads (`OuterReads::height`, r8) prime every map
    // chunk up front: vanilla's `Heightmap.primeHeightmaps` runs per chunk at
    // `generateFeatures` start and the
    // incremental `Heightmap.update` rule keeps the primed values exact for
    // every later write, so priming early is equivalent.
    for chunk in chunks.0.values_mut() {
        chunk.heightmaps.prime_all(&chunk.sections);
    }
    // `apply_biome_decoration_staged` reports a feature that left its 3x3
    // region instead of panicking (vanilla throws `ReportedException` there);
    // the pass stops at that feature and the rest of the chunk is kept as-is.
    //
    // The decoration order decides every cross-chunk write
    // (`ChunkStep.blockStateWriteRadius` = 1 for FEATURES) and every 1-ring
    // predicate read (`DeltaFeature.isClear` reads all six neighbours), so it
    // has to be the order the *reference* server ran: replay the sequence the
    // patched oracle recorded (`decorate-order.txt`), restricted to the
    // influential chunks (`influential_recorded_chunks`).
    for &(cx, cz) in &decorated_order {
        let refs = references.get(&(cx, cz)).map(Vec::as_slice).unwrap_or(&[]);
        let placement = mc_worldgen::structure::check::resolve_structure_placement(
            registry,
            refs,
            |source, id| {
                starts
                    .get(&(source.x, source.z))
                    .and_then(|chunk_starts| chunk_starts.get_start(id))
                    .cloned()
            },
        );
        if let Err(e) = decorate_one_staged(
            &mut chunks,
            (cx, cz),
            preset,
            &worldgen,
            biome_source,
            &sampler,
            feature_registry,
            &placement,
            &generator,
            &data,
            if no_light {
                None
            } else {
                Some(lit_before.get(&(cx, cz)).expect("the recorded order holds every replayed chunk").clone())
            },
        ) {
            decoration_errors += 1;
            eprintln!("decoration error chunk {cx},{cz}: {e}");
        }
    }
    // The scheduled leaf block ticks run once the decorated chunks reach
    // block-ticking status (see `relax_leaf_distances`), which every
    // forceloaded reference chunk does; the persisted distances are the
    // relaxation's fixed point.
    relax_leaf_distances(&mut chunks);
    *out = chunks.0;
    decoration_errors
}

/// `RegionChunks` over the 3×3 a decoration pass writes (moved out of the
/// harness map for the pass, see [`decorate_one_staged`]).
struct Staged3x3(Vec<((i32, i32), mc_worldgen::feature::region::FeatureChunk)>);

impl mc_worldgen::feature::region::RegionChunks for Staged3x3 {
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.0.iter().any(|(p, _)| *p == (chunk_x, chunk_z))
    }

    fn chunk(&self, chunk_x: i32, chunk_z: i32) -> &mc_worldgen::feature::region::FeatureChunk {
        self.0
            .iter()
            .find(|(p, _)| *p == (chunk_x, chunk_z))
            .map(|(_, c)| c)
            .unwrap_or_else(|| panic!("chunk [{chunk_x}, {chunk_z}] outside the region"))
    }

    fn chunk_mut(
        &mut self,
        chunk_x: i32,
        chunk_z: i32,
    ) -> &mut mc_worldgen::feature::region::FeatureChunk {
        self.0
            .iter_mut()
            .find(|(p, _)| *p == (chunk_x, chunk_z))
            .map(|(_, c)| c)
            .unwrap_or_else(|| panic!("chunk [{chunk_x}, {chunk_z}] outside the region"))
    }
}

/// `OuterReads` over the chunks *outside* the decorated 3×3
/// (`WorldGenRegion.getChunk(x, z, EMPTY)`'s r8 read radius,
/// ): the harness map minus the 3×3 the pass
/// owns. Entities for outside chunks queue up here (`OuterReads::add_entity`
/// is `&self`) and are merged back after the pass.
struct OuterMap<'a> {
    chunks: &'a std::collections::HashMap<(i32, i32), mc_worldgen::feature::region::FeatureChunk>,
    entities: std::cell::RefCell<Vec<((i32, i32), mc_worldgen::structure::world::GeneratedEntity)>>,
    min_y: i32,
}

impl mc_worldgen::feature::region::OuterReads for OuterMap<'_> {
    fn block_state(&self, pos: BlockPos) -> BlockState {
        // AIR when the chunk is absent or has no blocks yet (vanilla's
        // ProtoChunk at STRUCTURE_STARTS reads as air).
        let Some(chunk) = self.chunks.get(&(pos.x >> 4, pos.z >> 4)) else {
            return BlockState::AIR;
        };
        if !chunk.sections.is_inside_build_height(pos.y) {
            return BlockState::AIR;
        }
        chunk
            .sections
            .get((pos.x & 15) as usize, pos.y, (pos.z & 15) as usize)
    }

    fn height(&self, ty: mc_worldgen::structure::HeightmapType, x: i32, z: i32) -> i32 {
        let Some(chunk) = self.chunks.get(&(x >> 4, z >> 4)) else {
            return self.min_y;
        };
        let (local_x, local_z) = ((x & 15) as usize, (z & 15) as usize);
        if ty.is_worldgen() {
            let c = &chunk.sections;
            return if ty == mc_worldgen::structure::HeightmapType::WorldSurfaceWg {
                c.world_surface_wg[local_x + (local_z << 4)]
            } else {
                c.ocean_floor_wg[local_x + (local_z << 4)]
            };
        }
        // `ChunkAccess.getHeight` primes a missing map on first read
        // the harness primes every map before
        // the sweep (`decorate_rect`).
        chunk.heightmaps.primed_value(ty, local_x, local_z)
    }

    fn add_entity(
        &self,
        chunk: (i32, i32),
        entity: mc_worldgen::structure::world::GeneratedEntity,
    ) {
        self.entities.borrow_mut().push((chunk, entity));
    }

    fn min_y(&self) -> i32 {
        self.min_y
    }
}

/// One `apply_biome_decoration_staged` pass over the harness map: the written
/// 3×3 is moved out of the map for the pass so the outer reads (r8) can
/// borrow the rest of it — `FeatureRegion` clips every access to the 3×3 and
/// only ever consults `OuterReads` outside it, so the two views never touch
/// the same chunk.
#[allow(clippy::too_many_arguments)]
fn decorate_one_staged(
    chunks: &mut FeatureChunks,
    center: (i32, i32),
    preset: &str,
    worldgen: &mc_worldgen::feature::WorldgenContext,
    biome_source: &mc_worldgen::BiomeSource,
    sampler: &mc_worldgen::climate::Sampler,
    feature_registry: &mc_worldgen::feature::registry::FeatureRegistry,
    placement: &mc_worldgen::feature::decoration::StructurePlacement,
    generator: &mc_worldgen::structure::column::NoiseChunkGenerator,
    data: &std::sync::Arc<mc_worldgen::worldgen_data::WorldgenData>,
    decorated_before: Option<std::collections::HashSet<(i32, i32)>>,
) -> Result<(), mc_worldgen::feature::region::DecorationError> {
    let mut trio: Vec<((i32, i32), mc_worldgen::feature::region::FeatureChunk)> =
        Vec::with_capacity(9);
    for dz in -1..=1 {
        for dx in -1..=1 {
            let key = (center.0 + dx, center.1 + dz);
            trio.push((key, chunks.0.remove(&key).expect("3x3 generated")));
        }
    }
    let mut region = Staged3x3(trio);
    let outer = OuterMap {
        chunks: &chunks.0,
        entities: std::cell::RefCell::new(Vec::new()),
        min_y: worldgen.min_y,
    };
    let result = mc_worldgen::feature::decoration::apply_biome_decoration_staged(
        &mut region,
        center,
        preset,
        worldgen.clone(),
        biome_source,
        sampler,
        feature_registry,
        Some(placement),
        Some(generator),
        Some(&outer),
        Some(std::sync::Arc::new(
            beichen_world::worldgen_shape::HostShapeUpdater::new(
                beichen_world::worldgen_shape::preset_dimension(preset),
                worldgen.seed,
            ),
        )),
        Some(data.clone()),
        decorated_before.map(|before| {
            let mut mask = 0u16;
            for (cx, cz) in before {
                let dx = cx - center.0;
                let dz = cz - center.1;
                if (-1..=1).contains(&dx) && (-1..=1).contains(&dz) {
                    mask |= 1u16 << ((dz + 1) * 3 + (dx + 1));
                }
            }
            mask
        }),
    );
    let OuterMap { entities, .. } = outer;
    for (key, chunk) in region.0 {
        chunks.0.insert(key, chunk);
    }
    for (key, entity) in entities.into_inner() {
        if let Some(chunk) = chunks.0.get_mut(&key) {
            chunk.entities.push(entity);
        }
    }
    result
}

/// `--stage ref-delta`: compare two *reference* worlds (`--ref` = the world
/// after a stage ran, `--ref-before` = the world before it) and report exactly
/// what that stage changed.  For `features` this is the vanilla oracle for the
/// decoration pass — the set of positions `applyBiomeDecoration` (and the
/// fluid post-processing that follows it) touched, and with which blocks.
fn run_ref_delta(
    root: &Path,
    after: &Path,
    before: &Path,
    seed: Option<i64>,
    rects: &[[i32; 4]],
) -> Res<i32> {
    let mut a_store = ChunkStore::open(after, mc_world::chunk::HeightRange::OVERWORLD).map_err(|e| format!("open ref: {e}"))?;
    let mut b_store = ChunkStore::open(before, mc_world::chunk::HeightRange::OVERWORLD).map_err(|e| format!("open ref-before: {e}"))?;
    let mut kinds: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    let mut hm_kinds: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    let mut total = 0u64;
    let mut total_hm = 0u64;
    let mut chunks = 0u64;
    let mut changed_chunks = 0u64;
    let mut missing = Vec::new();
    let mut per_chunk = Vec::new();
    for rect in rects {
        let [cx0, cz0, cx1, cz1] = *rect;
        for cz in cz0..=cz1 {
            for cx in cx0..=cx1 {
                let pos = ChunkPos { x: cx, z: cz };
                let a = a_store.load(pos).map_err(|e| format!("load {cx},{cz}: {e}"))?;
                let b = b_store.load(pos).map_err(|e| format!("load {cx},{cz}: {e}"))?;
                let (Some(a), Some(b)) = (a, b) else {
                    missing.push([cx, cz]);
                    continue;
                };
                chunks += 1;
                let mut n = 0u64;
                let mut samples = Vec::new();
                let min_y = mc_world::chunk::MIN_Y;
                let top = min_y + mc_world::chunk::WORLD_HEIGHT as i32;
                for y in min_y..top {
                    for z in 0..16usize {
                        for x in 0..16usize {
                            let p = mc_data::math::BlockPos {
                                x: (cx << 4) + x as i32,
                                y,
                                z: (cz << 4) + z as i32,
                            };
                            let got = a.get_block(p);
                            let exp = b.get_block(p);
                            if got != exp {
                                total += 1;
                                n += 1;
                                *kinds
                                    .entry(format!("{} -> {}", format_state(exp), format_state(got)))
                                    .or_insert(0) += 1;
                                if samples.len() < MAX_MISMATCHES_PER_CHUNK {
                                    samples.push(json!({
                                        "kind": "block",
                                        "x": p.x, "y": y, "z": p.z,
                                        "before": format_state(exp),
                                        "after": format_state(got),
                                    }));
                                }
                            }
                        }
                    }
                }
                for (idx, map) in [(0usize, "WORLD_SURFACE"), (1, "OCEAN_FLOOR")] {
                    for z in 0..16usize {
                        for x in 0..16usize {
                            let av = a.heightmaps[idx].first_available(x, z);
                            let bv = b.heightmaps[idx].first_available(x, z);
                            if av != bv {
                                total_hm += 1;
                                *hm_kinds.entry(format!("{map}: {bv} -> {av}")).or_insert(0) += 1;
                            }
                        }
                    }
                }
                if n > 0 {
                    changed_chunks += 1;
                    per_chunk.push(json!({"cx": cx, "cz": cz, "changed": n, "mismatches": samples}));
                }
            }
        }
    }
    let report = json!({
        "stage": "ref-delta",
        "seed": seed,
        "after": after.display().to_string(),
        "before": before.display().to_string(),
        "chunks": chunks,
        "missing_chunks": missing,
        "chunks_with_changes": changed_chunks,
        "changed_blocks": total,
        "change_kinds": kinds,
        "heightmap_changes": total_hm,
        "heightmap_change_kinds": hm_kinds,
        "per_chunk": per_chunk,
    });
    let out_dir = root.join("run").join("worldgen-diff");
    fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    let out = out_dir.join(match seed {
        Some(s) => format!("ref-delta-{s}.json"),
        None => "ref-delta.json".to_string(),
    });
    fs::write(&out, serde_json::to_string_pretty(&report).unwrap() + "\n")
        .map_err(|e| e.to_string())?;
    eprintln!(
        "ref-delta seed={:?}: chunks={chunks} missing={} changed_chunks={changed_chunks} changed_blocks={total} heightmap_changes={total_hm} -> {}",
        seed,
        missing.len(),
        out.display()
    );
    Ok(0)
}

#[allow(clippy::too_many_arguments)]
fn run_diff(
    root: &Path,
    ref_dir: &Path,
    seed: i64,
    stage: &str,
    settings: &str,
    dimension: &str,
    settings_json: Option<&Value>,
    biome_source: &mc_worldgen::BiomeSource,
    rects: &[[i32; 4]],
    decorate_order: Option<&[(i32, i32)]>,
    dump_column: Option<(i32, i32)>,
    carver_map: Option<&[Vec<mc_worldgen::carver::ConfiguredCarver>]>,
    carve_trace_dir: Option<&Path>,
    trace_only: bool,
    dump_blocks: Option<&Path>,
    feature_registry: Option<&mc_worldgen::feature::registry::FeatureRegistry>,
    stable_mask: Option<&Path>,
    racy: Option<&std::collections::HashSet<(i32, i32, i32)>>,
    worldgen_data: std::sync::Arc<mc_worldgen::worldgen_data::WorldgenData>,
    driver_data: Option<std::sync::Arc<mc_worldgen::worldgen_data::WorldgenData>>,
    old_blend: Option<std::sync::Arc<crate::old_blend::OldBlend>>,
) -> Res<i32> {
    // `--trace-only`: no reference world is read; the trace is dumped and the
    // comparison skipped (used to diff one chunk against the probe oracle when
    // the reference worlds are unavailable).
    let mut store = if trace_only {
        None
    } else {
        let store = ChunkStore::open_dimension(
            ref_dir,
            mc_world::chunk::HeightRange::for_dimension(dimension),
            dimension,
        )
        .map_err(|e| format!("open ref: {e}"))?;
        // Fail fast when the reference has no region files at all: `--ref`
        // with a wrong/empty dir would otherwise generate the whole sweep
        // only to report every chunk missing.
        let has_regions = fs::read_dir(store.region_dir())
            .map(|mut r| r.any(|e| e.map(|e| e.file_name().to_string_lossy().ends_with(".mca")).unwrap_or(false)))
            .unwrap_or(false);
        if !has_regions {
            return Err(format!(
                "reference world has no region files: {}",
                store.region_dir().display()
            ));
        }
        Some(store)
    };
    // Neighbour biome palettes, shared across chunks: the surface pass reads
    // them for quart columns outside the chunk.
    // The reference's level height (`DimensionType`): the proto chunk arrays
    // and the decoration writable area follow it (`ChunkMap.createEmptyChunk`,
    // `ChunkGenerator.getWritableArea`).
    let level = mc_world::chunk::HeightRange::for_dimension(dimension);
    // Neighbour palettes: an old neighbour of the reference is its stored palette, a new one is blended with its own
    // old data (`old_chunks::neighbour_biomes`, the same source the live driver uses).
    let mut biome_cache = match old_blend.clone() {
        Some(old) => {
            let source: std::sync::Arc<dyn mc_worldgen::old_chunks::OldChunkSource> = old;
            let (min_y, height) = (level.min_y, level.height as i32);
            mc_worldgen::chunk::BiomePaletteCache::with_neighbour_source(move |x, z| {
                mc_worldgen::old_chunks::neighbour_biomes(&*source, mc_data::math::ChunkPos::new(x, z), min_y, height)
            })
        }
        None => mc_worldgen::chunk::BiomePaletteCache::new(),
    };
    let mut rs = match settings_json {
        Some(v) => mc_worldgen::RandomState::create_with_settings(v.clone(), seed),
        None => mc_worldgen::RandomState::create(settings, seed),
    };
    let rule_source = mc_worldgen::surface_rules::parse_rule_source_with(
        &worldgen_data,
        &rs.settings_json()["material_rule"],
    )
    .map_err(|why| format!("noise settings {settings} material_rule: {why}"))?;
    let surface_stage = stage.starts_with("surface");
    let carvers_stage = stage.starts_with("carvers");
    let features_stage = stage.starts_with("features") || stage == "full";
    let mut chunks_json = Vec::new();
    let mut missing = Vec::new();
    let mut mismatched_chunks = 0u64;
    let mut kinds: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    let mut biome_kinds: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    let mut biome_absent_sections = 0u64;
    let mut total_block = 0u64;
    let mut total_time_dependent = 0u64;
    let mut time_dependent_kinds: std::collections::BTreeMap<String, u64> =
        std::collections::BTreeMap::new();
    let mut total_time_dependent_falling = 0u64;
    let mut time_dependent_falling_kinds: std::collections::BTreeMap<String, u64> =
        std::collections::BTreeMap::new();
    // Light-gated `canSurvive` cells (`order_dependent_light_cell`): the two
    // sides differ only by a mushroom's `getRawBrightness(pos, 0) < 13` probe,
    // whose answer depends on vanilla's multithreaded `initialize_light` order
    // (`ChunkStatus.FEATURES` runs before `INITIALIZE_LIGHT`,
    // the answer is 15 while the column is unlit and
    // 0 once any neighbouring chunk initialised it — measured, see
    // `tools/worldgen-probe/README.md`). Reported apart like the fluid and
    // falling splits.
    let mut total_order_dependent_light = 0u64;
    let mut order_dependent_light_kinds: std::collections::BTreeMap<String, u64> =
        std::collections::BTreeMap::new();
    // Mob door-state cells (`entity_interaction_cell`): a hand-openable door
    // whose only difference is `open`, unpowered, with a villager in reach in
    // the reference (`DoorInteractGoal.setOpen`). Reported apart like the splits.
    let mut total_entity_interaction = 0u64;
    let mut entity_interaction_kinds: std::collections::BTreeMap<String, u64> =
        std::collections::BTreeMap::new();
    // The reference's `entities/` region set, read only for door-state cells.
    let mut entity_files = store
        .as_ref()
        .map(|s| mc_world::RegionCache::new(beichen_world::entityio::entity_dir(s.region_dir())));
    let mut entity_scratch = mc_world::ReadScratch::new();
    // `dirt_path` -> `dirt` cells (`time_dependent_dirt_path_cell`): the stored
    // delay-1 tick of `DirtPathBlock.updateShape`.
    let mut total_time_dependent_dirt_path = 0u64;
    let mut time_dependent_dirt_path_kinds: std::collections::BTreeMap<String, u64> =
        std::collections::BTreeMap::new();
    let mut total_hm = 0u64;
    let mut hm_deltas: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    let mut total_biome = 0u64;
    let mut decoration_errors = 0u64;
    let mut chunks = 0u64;
    let mut gen_ns = 0u128;
    let mut any = false;
    // `--stable-mask` accounting: mismatches are only counted on cells the
    // mask marks stable; `total_*` counts every cell the comparison visits.
    let mut stable_block_cells = 0u64;
    let mut total_block_cells = 0u64;
    let mut stable_hm_cells = 0u64;
    let mut total_hm_cells = 0u64;
    let mut stable_biome_cells = 0u64;
    let mut total_biome_cells = 0u64;
    // The `Kind::Falling` table for the time-dependent falling split
    // (`time_dependent_falling_cell`): gravel/sand/concrete powder/anvils
    // schedule their delay-2 fall tick on place
    // which runs after promotion.
    let falling_behaviors = beichen_world::blocks::BlockBehaviors::vanilla();
    // Horizontal fluid-flow split: block mismatches where the reference holds a
    // flowing fluid the port lacks (`horizontal_fluid_candidate`), classified in
    // a post-pass (`flows_to_shared_source`) because the walk needs reference
    // cells outside the candidate's own chunk.
    let mut horizontal_candidates: Vec<HorizontalCandidate> = Vec::new();
    // Fluid sources the port placed, keyed globally: the same walk matches a
    // reference source against them.
    let mut port_sources: std::collections::HashMap<BlockPos, BlockState> =
        std::collections::HashMap::new();

    for rect in rects {
        let [cx0, cz0, cx1, cz1] = *rect;
        // `--stage features`: vanilla decorates each chunk exactly once, when
        // its 3×3 neighbourhood has reached CARVERS, and the decoration writes
        // into the neighbours (`ChunkStep.blockStateWriteRadius` = 1 for
        // `ChunkStatus.FEATURES`). A chunk's final
        // state is therefore its own decoration plus the writes of neighbours
        // decorated *after* it, so the whole rect has to be decorated once, in
        // one sweep, over a persistent chunk map — not per chunk against a
        // freshly regenerated 3×3.
        let mut decorated: std::collections::HashMap<
            (i32, i32),
            mc_worldgen::feature::region::FeatureChunk,
        > = std::collections::HashMap::new();
        if features_stage {
            decoration_errors += match driver_data.as_ref() {
                Some(data) => decorate_rect_driver(
                    data.clone(),
                    seed,
                    *rect,
                    level,
                    preset_for_settings(settings),
                    &mut decorated,
                    old_blend.clone().map(|o| o as std::sync::Arc<dyn mc_worldgen::old_chunks::OldChunkSource>),
                    decorate_order.as_deref(),
                ),
                None => decorate_rect(
                    &mut rs,
                    biome_source,
                    &mut biome_cache,
                    carver_map,
                    feature_registry.expect("features stage needs a FeatureRegistry"),
                    decorate_order.as_deref(),
                    seed,
                    settings,
                    *rect,
                    level,
                    &mut decorated,
                    worldgen_data.clone(),
                    old_blend.as_deref(),
                ),
            };
            // `LevelChunk.postProcessGeneration` at promotion:
            // the diff compares what a FULL chunk holds, so the marks are replayed first.
            worldgen_replay::promote_chunks(&mut decorated, *rect, dimension)?;
        }
        for cz in cz0..=cz1 {
            for cx in cx0..=cx1 {
                let pos = ChunkPos { x: cx, z: cz };
                let ref_chunk = match store.as_mut() {
                    Some(s) => match s.load(pos).map_err(|e| format!("load {cx},{cz}: {e}"))? {
                        Some(c) => Some(c),
                        None => {
                            // Player-ticket references cover a view square, not
                            // an exact rectangle: record ungenerated chunks
                            // instead of failing.
                            missing.push([cx, cz]);
                            continue;
                        }
                    },
                    None => None,
                };
                let t0 = Instant::now();
                let mut carve_runs: Vec<mc_worldgen::carver::CarveRun> = Vec::new();
                // The features stage reads the already-decorated chunk out of
                // the sweep map; every other stage generates it here.
                let mut decorated_chunk = if features_stage {
                    decorated.remove(&(cx, cz))
                } else {
                    None
                };
                let blender = old_blend.as_deref().map(|o| o.blender_at(cx, cz));
                let owned: Option<mc_worldgen::ProtoChunkSections> = if features_stage {
                    None
                } else if carvers_stage {
                    Some(mc_worldgen::generate_to_carvers(
                        &mut rs,
                        cx,
                        cz,
                        biome_source,
                        &mut biome_cache,
                        carver_map.unwrap_or(&[]),
                        if carve_trace_dir.is_some() { Some(&mut carve_runs) } else { None },
                        level.min_y,
                        level.height as i32,
                        &rule_source,
                        None,
                        blender.as_ref(),
                    ))
                } else if surface_stage {
                    Some(mc_worldgen::generate_to_surface(
                        &mut rs,
                        cx,
                        cz,
                        biome_source,
                        &mut biome_cache,
                        level.min_y,
                        level.height as i32,
                        &rule_source,
                        blender.as_ref(),
                    ))
                } else {
                    Some(mc_worldgen::fill_from_noise(
                        &rs,
                        cx,
                        cz,
                        biome_source,
                        level.min_y,
                        level.height as i32,
                    ))
                };
                // Features compare the chunk's *final* heightmaps (the four
                // `ChunkStatus.CARVERS.heightmapsAfter` maps primed at
                // `generateFeatures` start and maintained by every feature
                // write); the earlier stages compare the WG maps
                // (`ChunkStatus.NOISE/SURFACE.heightmapsAfter`).
                let (proto, mut live): (
                    &mc_worldgen::ProtoChunkSections,
                    Option<&mut mc_worldgen::feature::region::LiveHeightmaps>,
                ) = match decorated_chunk.as_mut() {
                    Some(fc) => (&fc.sections, Some(&mut fc.heightmaps)),
                    None => (owned.as_ref().expect("proto"), None),
                };
                gen_ns += t0.elapsed().as_nanos();
                chunks += 1;

                if dump_column == Some((cx, cz)) {
                    dump_chunk_columns(&proto, ref_chunk.as_ref().expect("ref chunk"), cx, cz);
                }
                if let Some(dir) = carve_trace_dir {
                    write_carve_trace(dir, &proto, &carve_runs, seed, cx, cz)
                        .map_err(|e| format!("carve trace {cx},{cz}: {e}"))?;
                }
                if trace_only {
                    continue;
                }
                let ref_chunk = ref_chunk.expect("reference chunk");
                // `--stable-mask`: cells whose *reference* value is identical
                // across the mask's N runs.  Mismatches on unstable cells are
                // unmatchable (the reference is one of several possible
                // outcomes), so they are excluded from the comparison and
                // from the reported totals.
                let mask = match stable_mask {
                    Some(dir) => Some(StableMask::load(dir, cx, cz)?),
                    None => None,
                };
                if let Some(m) = &mask {
                    if m.min_y != proto.min_y || m.height != proto.height as i32 {
                        return Err(format!(
                            "stable-mask dims y={}..{} do not match chunk {cx},{cz} y={}..{}",
                            m.min_y,
                            m.min_y + m.height,
                            proto.min_y,
                            proto.min_y + proto.height as i32,
                        ));
                    }
                }

                let mut mismatches = Vec::new();
                // Fluid cells vanilla's stored block ticks produced after
                // generation (`time_dependent_fluid_cell`); reported apart
                // from the mismatches and excluded from the match count.
                let mut time_dependent = Vec::new();
                // Falling-block settle cells (`time_dependent_falling_cell`),
                // the delay-2 fall tick `FallingBlock.onPlace` schedules
                // in their own column.
                let mut time_dependent_falling = Vec::new();
                // Light-gated `canSurvive` cells (`order_dependent_light_cell`).
                let mut order_dependent_light = Vec::new();
                // Mob door-state cells (`entity_interaction_cell`).
                let mut entity_interaction = Vec::new();
                // `dirt_path` -> `dirt` cells (`time_dependent_dirt_path_cell`).
                let mut time_dependent_dirt_path = Vec::new();
                let min_y = proto.min_y;
                let top = min_y + proto.height;
                // Fluid sources the port placed (`level=0`), keyed globally:
                // the horizontal post-pass matches a reference source against
                // them.
                for sy in min_y..top {
                    for sz in 0..16usize {
                        for sx in 0..16usize {
                            let s = proto.get(sx, sy, sz);
                            if is_fluid_source(s) {
                                port_sources.insert(
                                    BlockPos::new((cx << 4) + sx as i32, sy, (cz << 4) + sz as i32),
                                    s,
                                );
                            }
                        }
                    }
                }
                if let Some(dir) = dump_blocks {
                    // Diagnostic: one line per non-air block of both sides
                    // (`x y z state`), so a tree/feature can be compared
                    // position-by-position outside the JSON report.
                    let mut got_out = String::new();
                    let mut exp_out = String::new();
                    for y in min_y..top {
                        for z in 0..16usize {
                            for x in 0..16usize {
                                let got = proto.get(x, y, z);
                                if !got.is_air() {
                                    got_out.push_str(&format!(
                                        "{} {} {} {}\n",
                                        (cx << 4) + x as i32,
                                        y,
                                        (cz << 4) + z as i32,
                                        format_state(got)
                                    ));
                                }
                                let exp = ref_chunk.get_block(mc_data::math::BlockPos {
                                    x: (cx << 4) + x as i32,
                                    y,
                                    z: (cz << 4) + z as i32,
                                });
                                if !exp.is_air() {
                                    exp_out.push_str(&format!(
                                        "{} {} {} {}\n",
                                        (cx << 4) + x as i32,
                                        y,
                                        (cz << 4) + z as i32,
                                        format_state(exp)
                                    ));
                                }
                            }
                        }
                    }
                    std::fs::create_dir_all(dir)
                        .map_err(|e| format!("dump-blocks {}: {e}", dir.display()))?;
                    std::fs::write(dir.join(format!("{cx}.{cz}.got.txt")), got_out)
                        .map_err(|e| format!("dump-blocks got {cx},{cz}: {e}"))?;
                    std::fs::write(dir.join(format!("{cx}.{cz}.exp.txt")), exp_out)
                        .map_err(|e| format!("dump-blocks exp {cx},{cz}: {e}"))?;
                }
                for y in min_y..top {
                    for z in 0..16usize {
                        for x in 0..16usize {
                            total_block_cells += 1;
                            // A cell two decorated chunks write (`--race-trace`) depends on their interleaving.
                            if let Some(r) = racy {
                                if r.contains(&((cx << 4) + x as i32, y, (cz << 4) + z as i32)) {
                                    continue;
                                }
                            }
                            if let Some(m) = &mask {
                                if !m.block_stable(x, y, z) {
                                    continue;
                                }
                            }
                            stable_block_cells += 1;
                            let got = proto.get(x, y, z);
                            let exp = ref_chunk.get_block(mc_data::math::BlockPos {
                                x: (cx << 4) + x as i32,
                                y,
                                z: (cz << 4) + z as i32,
                            });
                            if got != exp {
                                if time_dependent_fluid_cell(
                                    &proto, &ref_chunk, cx, cz, x, y, z, exp, got,
                                ) {
                                    total_time_dependent += 1;
                                    *time_dependent_kinds
                                        .entry(format!(
                                            "{} -> {}",
                                            format_state(exp),
                                            format_state(got)
                                        ))
                                        .or_insert(0) += 1;
                                    if time_dependent.len() < MAX_MISMATCHES_PER_CHUNK {
                                        time_dependent.push(json!({
                                            "x": (cx << 4) + x as i32,
                                            "y": y,
                                            "z": (cz << 4) + z as i32,
                                            "expected": format_state(exp),
                                            "actual": format_state(got),
                                        }));
                                    }
                                    continue;
                                }
                                if time_dependent_falling_cell(
                                    &falling_behaviors,
                                    &proto,
                                    &ref_chunk,
                                    cx,
                                    cz,
                                    x,
                                    y,
                                    z,
                                    exp,
                                    got,
                                ) {
                                    total_time_dependent_falling += 1;
                                    *time_dependent_falling_kinds
                                        .entry(format!(
                                            "{} -> {}",
                                            format_state(exp),
                                            format_state(got)
                                        ))
                                        .or_insert(0) += 1;
                                    if time_dependent_falling.len() < MAX_MISMATCHES_PER_CHUNK {
                                        time_dependent_falling.push(json!({
                                            "x": (cx << 4) + x as i32,
                                            "y": y,
                                            "z": (cz << 4) + z as i32,
                                            "expected": format_state(exp),
                                            "actual": format_state(got),
                                        }));
                                    }
                                    continue;
                                }
                                if order_dependent_light_cell(
                                    &proto,
                                    &ref_chunk,
                                    cx,
                                    cz,
                                    x,
                                    y,
                                    z,
                                    exp,
                                    got,
                                ) {
                                    total_order_dependent_light += 1;
                                    *order_dependent_light_kinds
                                        .entry(format!(
                                            "{} -> {}",
                                            format_state(exp),
                                            format_state(got)
                                        ))
                                        .or_insert(0) += 1;
                                    if order_dependent_light.len() < MAX_MISMATCHES_PER_CHUNK {
                                        order_dependent_light.push(json!({
                                            "x": (cx << 4) + x as i32,
                                            "y": y,
                                            "z": (cz << 4) + z as i32,
                                            "expected": format_state(exp),
                                            "actual": format_state(got),
                                        }));
                                    }
                                    continue;
                                }
                                // Mob door-state cells (`entity_interaction_cell`): a
                                // hand-openable door that a villager in reach flipped
                                // after generation. Reported apart, like the light split.
                                if mob_door_flip(exp, got) {
                                    if let Some(entity_files) = entity_files.as_mut() {
                                        let mut in_chunk = |pos: ChunkPos| -> Res<Vec<[f64; 3]>> {
                                            let Some(entities) = beichen_world::entityio::load_entity_chunk(
                                                entity_files, pos, &mut entity_scratch,
                                            )?
                                            else {
                                                return Ok(Vec::new());
                                            };
                                            Ok(entities
                                                .iter()
                                                .filter(|e| e.get_str("id") == Some("minecraft:villager"))
                                                .filter_map(|e| {
                                                    let p = e.get_list("Pos")?;
                                                    Some([p.get(0)?.as_f64()?, p.get(1)?.as_f64()?, p.get(2)?.as_f64()?])
                                                })
                                                .collect())
                                        };
                                        let villagers = villagers_around(&mut in_chunk, cx, cz)?;
                                        let cell = BlockPos::new((cx << 4) + x as i32, y, (cz << 4) + z as i32);
                                        if entity_interaction_cell(exp, got, cell, &villagers) {
                                            total_entity_interaction += 1;
                                            *entity_interaction_kinds
                                                .entry(format!("{} -> {}", format_state(exp), format_state(got)))
                                                .or_insert(0) += 1;
                                            if entity_interaction.len() < MAX_MISMATCHES_PER_CHUNK {
                                                entity_interaction.push(json!({
                                                    "x": (cx << 4) + x as i32,
                                                    "y": y,
                                                    "z": (cz << 4) + z as i32,
                                                    "expected": format_state(exp),
                                                    "actual": format_state(got),
                                                }));
                                            }
                                            continue;
                                        }
                                    }
                                }
                                // `dirt_path` -> `dirt` cells
                                // (`time_dependent_dirt_path_cell`): the stored
                                // delay-1 tick `DirtPathBlock.updateShape`
                                // schedules when the block above is solid runs
                                // after promotion (
                                // `FarmlandBlock.turnToDirt`).
                                if time_dependent_dirt_path_cell(&proto, &ref_chunk, cx, cz, x, y, z, exp, got) {
                                    total_time_dependent_dirt_path += 1;
                                    *time_dependent_dirt_path_kinds
                                        .entry(format!("{} -> {}", format_state(exp), format_state(got)))
                                        .or_insert(0) += 1;
                                    if time_dependent_dirt_path.len() < MAX_MISMATCHES_PER_CHUNK {
                                        time_dependent_dirt_path.push(json!({
                                            "x": (cx << 4) + x as i32,
                                            "y": y,
                                            "z": (cz << 4) + z as i32,
                                            "expected": format_state(exp),
                                            "actual": format_state(got),
                                        }));
                                    }
                                    continue;
                                }
                                // Keep the cell for the horizontal split: it
                                // needs reference cells outside this chunk.
                                if horizontal_fluid_candidate(exp, got) {
                                    horizontal_candidates.push(HorizontalCandidate {
                                        pos: BlockPos::new(
                                            (cx << 4) + x as i32,
                                            y,
                                            (cz << 4) + z as i32,
                                        ),
                                        chunk: (cx, cz),
                                        expected: exp,
                                        actual: got,
                                    });
                                }
                                total_block += 1;
                                let counter = kinds
                                    .entry(format!("{} -> {}", format_state(exp), format_state(got)))
                                    .or_insert(0);
                                *counter += 1;
                                if mismatches.len() < MAX_MISMATCHES_PER_CHUNK {
                                    mismatches.push(json!({
                                        "kind": "block",
                                        "x": (cx << 4) + x as i32,
                                        "y": y,
                                        "z": (cz << 4) + z as i32,
                                        "expected": format_state(exp),
                                        "actual": format_state(got),
                                    }));
                                }
                            }
                        }
                    }
                }

                for z in 0..16usize {
                    for x in 0..16usize {
                        total_hm_cells += 1;
                        if let Some(m) = &mask {
                            if !m.hm_stable(x, z) {
                                continue;
                            }
                        }
                        stable_hm_cells += 1;
                        let col = x + z * 16;
                        let exp_ws = ref_chunk.heightmaps[0].first_available(x, z);
                        let exp_of = ref_chunk.heightmaps[1].first_available(x, z);
                        // Prime from rust blocks for the two FINAL maps that share WG predicates.
                        let (got_ws, got_of) = match live.as_mut() {
                            Some(hms) => (
                                hms.get_or_prime(
                                    mc_worldgen::feature::blocks::HeightmapType::WorldSurface,
                                    proto,
                                    x,
                                    z,
                                ),
                                hms.get_or_prime(
                                    mc_worldgen::feature::blocks::HeightmapType::OceanFloor,
                                    proto,
                                    x,
                                    z,
                                ),
                            ),
                            None => (proto.world_surface_wg[col], proto.ocean_floor_wg[col]),
                        };
                        if got_ws != exp_ws {
                            total_hm += 1;
                            *hm_deltas
                                .entry(format!("WORLD_SURFACE {:+}", exp_ws - got_ws))
                                .or_insert(0) += 1;
                            if mismatches.len() < MAX_MISMATCHES_PER_CHUNK {
                                mismatches.push(json!({
                                    "kind": "heightmap",
                                    "map": "WORLD_SURFACE",
                                    "x": x, "z": z,
                                    "expected": exp_ws,
                                    "actual": got_ws,
                                }));
                            }
                        }
                        if got_of != exp_of {
                            total_hm += 1;
                            *hm_deltas
                                .entry(format!("OCEAN_FLOOR {:+}", exp_of - got_of))
                                .or_insert(0) += 1;
                            if mismatches.len() < MAX_MISMATCHES_PER_CHUNK {
                                mismatches.push(json!({
                                    "kind": "heightmap",
                                    "map": "OCEAN_FLOOR",
                                    "x": x, "z": z,
                                    "expected": exp_of,
                                    "actual": got_of,
                                }));
                            }
                        }
                    }
                }

                // Biome palettes per section (quart resolution, 4×4×4).
                let sections = proto.section_count().min(ref_chunk.sections.len());
                for s in 0..sections {
                    let Some(ref_section) = ref_chunk.sections[s].as_ref() else {
                        biome_absent_sections += 1;
                        continue;
                    };
                    for qy in 0..4usize {
                        for qz in 0..4usize {
                            for qx in 0..4usize {
                                total_biome_cells += 1;
                                if let Some(m) = &mask {
                                    if !m.biome_stable(s, qx, qy, qz) {
                                        continue;
                                    }
                                }
                                stable_biome_cells += 1;
                                let got = proto.biome_at(s, qx, qy, qz);
                                let exp = ref_section.biomes.get(qx, qy, qz);
                                if got != exp {
                                    total_biome += 1;
                                    let key = format!(
                                        "{} -> {}",
                                        biome_display(exp),
                                        biome_display(got)
                                    );
                                    *biome_kinds.entry(key).or_insert(0) += 1;
                                    if mismatches.len() < MAX_MISMATCHES_PER_CHUNK {
                                        mismatches.push(json!({
                                            "kind": "biome",
                                            "section": s,
                                            "quart": [qx, qy, qz],
                                            "expected": biome_display(exp),
                                            "actual": biome_display(got),
                                        }));
                                    }
                                }
                            }
                        }
                    }
                }

                if !mismatches.is_empty()
                    || !time_dependent.is_empty()
                    || !time_dependent_falling.is_empty()
                    || !order_dependent_light.is_empty()
                    || !entity_interaction.is_empty()
                    || !time_dependent_dirt_path.is_empty()
                {
                    if !mismatches.is_empty() {
                        any = true;
                        mismatched_chunks += 1;
                    }
                    chunks_json.push(json!({
                        "cx": cx,
                        "cz": cz,
                        "mismatches": mismatches,
                        "time_dependent": time_dependent,
                        "time_dependent_falling": time_dependent_falling,
                        "order_dependent_light": order_dependent_light,
                        "entity_interaction": entity_interaction,
                        "time_dependent_dirt_path": time_dependent_dirt_path,
                    }));
                }
            }
        }
    }

    // Horizontal fluid-flow split (`flows_to_shared_source`): a reference
    // flowing cell the port holds as air or the same fluid, whose reference run
    // reaches a source both sides hold identically, is a fluid tick's spread
    // after promotion — the tick is stored (`ProtoChunkTicks.schedule`) and only
    // runs once the chunk is promoted, and the saved reference is compared
    // against the un-ticked port. The walk needs reference cells beyond the
    // candidate's chunk, so it runs here, after every chunk is generated.
    let mut total_time_dependent_horizontal = 0u64;
    let mut time_dependent_horizontal_kinds: std::collections::BTreeMap<String, u64> =
        std::collections::BTreeMap::new();
    let mut horizontal_classified: Vec<usize> = Vec::new();
    if let Some(store) = store.as_mut() {
        let mut ref_cache: std::collections::HashMap<(i32, i32), Option<Chunk>> =
            std::collections::HashMap::new();
        {
            let mut get_ref = |pos: BlockPos| -> BlockState {
                let key = (pos.x >> 4, pos.z >> 4);
                if !ref_cache.contains_key(&key) {
                    let loaded = store.load(ChunkPos { x: key.0, z: key.1 }).ok().flatten();
                    ref_cache.insert(key, loaded);
                }
                ref_cache
                    .get(&key)
                    .and_then(|c| c.as_ref())
                    .map(|c| c.get_block(pos))
                    .unwrap_or(BlockState::AIR)
            };
            for (i, candidate) in horizontal_candidates.iter().enumerate() {
                if flows_to_shared_source(
                    &mut get_ref,
                    &port_sources,
                    candidate.pos,
                    candidate.expected,
                    flow_reach(candidate.expected, settings),
                ) {
                    horizontal_classified.push(i);
                }
            }
        }
    }
    if !horizontal_classified.is_empty() {
        let mut by_chunk: std::collections::HashMap<(i32, i32), Vec<usize>> =
            std::collections::HashMap::new();
        for &i in &horizontal_classified {
            let candidate = &horizontal_candidates[i];
            total_time_dependent_horizontal += 1;
            let key = format!(
                "{} -> {}",
                format_state(candidate.expected),
                format_state(candidate.actual)
            );
            *time_dependent_horizontal_kinds.entry(key.clone()).or_insert(0) += 1;
            total_block -= 1;
            let exhausted = kinds.get_mut(&key).map(|k| {
                *k -= 1;
                *k == 0
            });
            if exhausted == Some(true) {
                kinds.remove(&key);
            }
            by_chunk.entry(candidate.chunk).or_default().push(i);
        }
        for ((cx, cz), idxs) in &by_chunk {
            let removed: Vec<(i32, i32, i32)> = idxs
                .iter()
                .map(|&i| {
                    let p = horizontal_candidates[i].pos;
                    (p.x, p.y, p.z)
                })
                .collect();
            for entry in chunks_json.iter_mut() {
                if entry["cx"].as_i64() != Some(*cx as i64) || entry["cz"].as_i64() != Some(*cz as i64)
                {
                    continue;
                }
                let Some(obj) = entry.as_object_mut() else {
                    continue;
                };
                if let Some(list) = obj.get_mut("mismatches").and_then(|v| v.as_array_mut()) {
                    list.retain(|m| {
                        !removed.iter().any(|&(x, y, z)| {
                            m["x"].as_i64() == Some(x as i64)
                                && m["y"].as_i64() == Some(y as i64)
                                && m["z"].as_i64() == Some(z as i64)
                        })
                    });
                }
                let mut td = obj
                    .remove("time_dependent_horizontal")
                    .and_then(|v| v.as_array().cloned())
                    .unwrap_or_default();
                for &i in idxs {
                    let candidate = &horizontal_candidates[i];
                    td.push(json!({
                        "x": candidate.pos.x,
                        "y": candidate.pos.y,
                        "z": candidate.pos.z,
                        "expected": format_state(candidate.expected),
                        "actual": format_state(candidate.actual),
                    }));
                }
                obj.insert("time_dependent_horizontal".to_string(), Value::Array(td));
            }
        }
        // Chunk accounting follows the reclassification: drop entries that are
        // empty on all five lists, then recount.
        chunks_json.retain(|c| {
            ["mismatches", "time_dependent", "time_dependent_falling", "order_dependent_light", "entity_interaction", "time_dependent_dirt_path", "time_dependent_horizontal"]
                .iter()
                .any(|k| c[*k].as_array().is_some_and(|a| !a.is_empty()))
        });
        mismatched_chunks = chunks_json
            .iter()
            .filter(|c| c["mismatches"].as_array().is_some_and(|a| !a.is_empty()))
            .count() as u64;
        any = mismatched_chunks > 0;
    }

    let per_chunk_ms = if chunks == 0 {
        0.0
    } else {
        (gen_ns as f64 / chunks as f64) / 1_000_000.0
    };
    let report = json!({
        "stage": stage,
        "seed": seed,
        "settings": settings,
        "ref": ref_dir.display().to_string(),
        "rects": rects,
        "chunks": chunks,
        "missing_chunks": missing,
        "chunks_with_mismatches": mismatched_chunks,
        "mismatch_kinds": kinds,
        "block_mismatches": total_block,
        "time_dependent_fluid_cells": total_time_dependent,
        "time_dependent_fluid_kinds": time_dependent_kinds,
        "time_dependent_falling_cells": total_time_dependent_falling,
        "time_dependent_falling_kinds": time_dependent_falling_kinds,
        "order_dependent_light_cells": total_order_dependent_light,
        "order_dependent_light_kinds": order_dependent_light_kinds,
        "entity_interaction_cells": total_entity_interaction,
        "entity_interaction_kinds": entity_interaction_kinds,
        "time_dependent_dirt_path_cells": total_time_dependent_dirt_path,
        "time_dependent_dirt_path_kinds": time_dependent_dirt_path_kinds,
        "time_dependent_horizontal_fluid_cells": total_time_dependent_horizontal,
        "time_dependent_horizontal_fluid_kinds": time_dependent_horizontal_kinds,
        "heightmap_mismatches": total_hm,
        "heightmap_deltas": hm_deltas,
        "decoration_errors": decoration_errors,
        "biome_palettes": "compared per section (quart resolution)",
        "biome_mismatches": total_biome,
        "biome_mismatch_kinds": biome_kinds,
        "reference_sections_absent": biome_absent_sections,
        "stable_mask": stable_mask.map(|p| p.display().to_string()),
        "stable_block_cells": stable_block_cells,
        "total_block_cells": total_block_cells,
        "stable_heightmap_cells": stable_hm_cells,
        "total_heightmap_cells": total_hm_cells,
        "stable_biome_cells": stable_biome_cells,
        "total_biome_cells": total_biome_cells,
        "gen_ms_per_chunk": per_chunk_ms,
        "per_chunk": chunks_json,
    });

    let out_dir = root.join("run").join("worldgen-diff");
    fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    let out = out_dir.join(format!("{stage}-{seed}.json"));
    fs::write(&out, serde_json::to_string_pretty(&report).unwrap() + "\n")
        .map_err(|e| e.to_string())?;
    let pct = |num: u64, den: u64| {
        if den == 0 {
            100.0
        } else {
            100.0 * num as f64 / den as f64
        }
    };
    eprintln!(
        "worldgen-diff {stage} seed={seed}: chunks={chunks} missing={} block_mismatches={total_block} time_dependent_fluid={total_time_dependent} time_dependent_falling={total_time_dependent_falling} order_dependent_light={total_order_dependent_light} entity_interaction={total_entity_interaction} time_dependent_dirt_path={total_time_dependent_dirt_path} time_dependent_horizontal={total_time_dependent_horizontal} heightmap_mismatches={total_hm} biome_mismatches={total_biome} decoration_errors={decoration_errors} stable_blocks={stable_block_cells}/{total_block_cells} ({:.4}%) stable_hm_cells={stable_hm_cells}/{total_hm_cells} ({:.4}%) stable_biome_cells={stable_biome_cells}/{total_biome_cells} ({:.4}%) gen={per_chunk_ms:.3} ms/chunk -> {}",
        missing.len(),
        pct(stable_block_cells, total_block_cells),
        pct(stable_hm_cells, total_hm_cells),
        pct(stable_biome_cells, total_biome_cells),
        out.display()
    );
    Ok(if any || total_block > 0 || total_hm > 0 || total_biome > 0 || decoration_errors > 0 {
        1
    } else {
        0
    })
}
/// `--carve-trace <dir>`: dump one `<cx>,<cz>.json` per generated chunk in
/// the `Probe carve` format — `columns` (global-state-id runs + WG
/// heightmaps), `carving_mask` (u64 hex words) and `carver_runs` — so a
/// script can diff mc-worldgen's carver pass against the vanilla oracle
/// position-by-position.
fn write_carve_trace(
    dir: &Path,
    proto: &mc_worldgen::ProtoChunkSections,
    runs: &[mc_worldgen::carver::CarveRun],
    seed: i64,
    cx: i32,
    cz: i32,
) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let min_y = proto.min_y;
    let top = min_y + proto.height;
    let mut columns = Vec::new();
    for z in 0..16usize {
        for x in 0..16usize {
            let mut runs_json = Vec::new();
            let mut y = min_y;
            while y < top {
                let id = proto.get(x, y, z).0 as i64;
                if id == 0 {
                    y += 1;
                    continue;
                }
                let start = y;
                let mut len = 1i64;
                y += 1;
                while y < top && proto.get(x, y, z).0 as i64 == id {
                    len += 1;
                    y += 1;
                }
                runs_json.push(json!([start, len, id]));
            }
            let col = x + z * 16;
            columns.push(json!({
                "runs": runs_json,
                "world_surface_wg": proto.world_surface_wg[col],
                "ocean_floor_wg": proto.ocean_floor_wg[col],
            }));
        }
    }
    let mask: Vec<String> = proto
        .carving_mask
        .as_ref()
        .map(|m| m.to_array().iter().map(|w| format!("{w:016x}")).collect())
        .unwrap_or_default();
    let trace: Vec<Value> = runs
        .iter()
        .map(|r| {
            json!({
                "source_x": r.source_x,
                "source_z": r.source_z,
                "index": r.index,
                "carver": r.carver,
                "started": r.started,
                "carved": r.carved,
                "mask_added": r.mask_added,
                "mask_set_order": r.mask_set_order,
            })
        })
        .collect();
    let doc = json!({
        "cx": cx,
        "cz": cz,
        "seed": seed,
        "columns": columns,
        "carving_mask": mask,
        "carver_runs": trace,
    });
    fs::write(
        dir.join(format!("{cx},{cz}.json")),
        serde_json::to_string_pretty(&doc).unwrap() + "\n",
    )
}


/// `--dump-column CX CZ`: print every differing column of one chunk with the
/// reference and mc-worldgen state per y (diagnostic aid).
fn dump_chunk_columns(
    proto: &mc_worldgen::ProtoChunkSections,
    ref_chunk: &mc_world::Chunk,
    cx: i32,
    cz: i32,
) {
    let mut differing = 0usize;
    for z in 0..16i32 {
        for x in 0..16i32 {
            let mut diffs = Vec::new();
            for y in proto.min_y..(proto.min_y + proto.height) {
                let got = proto.get(x as usize, y, z as usize);
                let exp = ref_chunk.get_block(mc_data::math::BlockPos {
                    x: (cx << 4) + x,
                    y,
                    z: (cz << 4) + z,
                });
                if got != exp {
                    diffs.push((y, exp, got));
                }
            }
            if diffs.is_empty() {
                continue;
            }
            differing += 1;
            if differing > 6 {
                continue;
            }
            let first = diffs.first().unwrap().0;
            eprintln!(
                "-- column ({x},{z}) world=({},{}) diffs={} first_diff_y={first}",
                (cx << 4) + x,
                (cz << 4) + z,
                diffs.len()
            );
            for y in (first - 3)..=(diffs.last().unwrap().0 + 3).min(proto.min_y + proto.height - 1) {
                let got = proto.get(x as usize, y, z as usize);
                let exp = ref_chunk.get_block(mc_data::math::BlockPos {
                    x: (cx << 4) + x,
                    y,
                    z: (cz << 4) + z,
                });
                let mark = if got == exp { " " } else { "*" };
                eprintln!(
                    "{mark}  y={y:>4} ref={:<30} ours={}",
                    format_state(exp),
                    format_state(got)
                );
            }
        }
    }
    eprintln!(
        "-- chunk ({cx},{cz}) differing columns: {differing} (heightmaps ws={} of={} ref ws={} of={})",
        proto.world_surface_wg[0],
        proto.ocean_floor_wg[0],
        ref_chunk.heightmaps[0].first_available(0, 0),
        ref_chunk.heightmaps[1].first_available(0, 0)
    );
}

fn biome_display(id: u16) -> String {
    match mc_data::synced::REGISTRIES
        .iter()
        .find(|(n, _)| *n == "minecraft:worldgen/biome")
        .map(|(_, entries)| *entries)
    {
        Some(names) => names
            .get(id as usize)
            .map(|n| n.to_string())
            .unwrap_or_else(|| format!("biome#{id}")),
        None => format!("biome#{id}"),
    }
}

fn run_fill_diff(
    root: &Path,
    json_path: &Path,
    seed_arg: Option<i64>,
    settings: &str,
    dimension: &str,
    settings_json: Option<&Value>,
) -> Res<i32> {
    let text = fs::read_to_string(json_path).map_err(|e| format!("{}: {e}", json_path.display()))?;
    let doc: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", json_path.display()))?;
    let seed = match seed_arg {
        Some(s) => s,
        None => doc["seed"].as_i64().ok_or("fill JSON has no seed")?,
    };
    let level = mc_world::chunk::HeightRange::for_dimension(dimension);

    let rs = match settings_json {
        Some(v) => mc_worldgen::RandomState::create_with_settings(v.clone(), seed),
        None => mc_worldgen::RandomState::create(settings, seed),
    };

    let mut kinds: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    let mut total_block = 0u64;
    let mut total_hm = 0u64;
    let mut mismatched_chunks = 0u64;
    let mut chunks = 0u64;
    let mut gen_ns = 0u128;
    let mut chunks_json = Vec::new();
    // fill_from_noise also fills the biome palette (BIOMES status); the fill
    // probes only compare blocks, but the source is a required argument.
    let biome_source = mc_worldgen::BiomeSource::from_preset(settings);

    for ch in doc["chunks"].as_array().unwrap_or(&Vec::new()) {
        let cx = ch["cx"].as_i64().unwrap() as i32;
        let cz = ch["cz"].as_i64().unwrap() as i32;

        let t0 = Instant::now();
        let proto = mc_worldgen::fill_from_noise(
            &rs,
            cx,
            cz,
            &biome_source,
            level.min_y,
            level.height as i32,
        );
        gen_ns += t0.elapsed().as_nanos();
        chunks += 1;

        let min_y = proto.min_y;
        let top = min_y + proto.height;
        let idx = |x: usize, y: i32, z: usize| ((y - min_y) as usize) * 256 + z * 16 + x;
        let mut expected = vec![0u16; (proto.height as usize) * 256];
        let mut ws = vec![0i32; 256];
        let mut of = vec![0i32; 256];

        for z in 0..16usize {
            for x in 0..16usize {
                let col = &ch["columns"][z * 16 + x];
                for run in col["runs"].as_array().unwrap_or(&Vec::new()) {
                    let start = run[0].as_i64().unwrap() as i32;
                    let len = run[1].as_i64().unwrap() as usize;
                    let id = run[2].as_i64().unwrap() as u16;
                    for k in 0..len {
                        let y = start + k as i32;
                        if y >= min_y && y < top {
                            expected[idx(x, y, z)] = id;
                        }
                    }
                }
                ws[x + z * 16] = col["world_surface_wg"].as_i64().unwrap() as i32;
                of[x + z * 16] = col["ocean_floor_wg"].as_i64().unwrap() as i32;
            }
        }

        let mut mismatches = Vec::new();
        for y in min_y..top {
            for z in 0..16usize {
                for x in 0..16usize {
                    let got = proto.get(x, y, z).0;
                    let exp = expected[idx(x, y, z)];
                    if got != exp {
                        total_block += 1;
                        *kinds
                            .entry(format!(
                                "{} -> {}",
                                format_state(BlockState(exp)),
                                format_state(BlockState(got))
                            ))
                            .or_insert(0) += 1;
                        if mismatches.len() < MAX_MISMATCHES_PER_CHUNK {
                            mismatches.push(json!({
                                "kind": "block",
                                "x": (cx << 4) + x as i32,
                                "y": y,
                                "z": (cz << 4) + z as i32,
                                "expected": format_state(BlockState(exp)),
                                "actual": format_state(BlockState(got)),
                            }));
                        }
                    }
                }
            }
        }
        for z in 0..16usize {
            for x in 0..16usize {
                let col = x + z * 16;
                if proto.world_surface_wg[col] != ws[col] {
                    total_hm += 1;
                    if mismatches.len() < MAX_MISMATCHES_PER_CHUNK {
                        mismatches.push(json!({"kind":"heightmap","map":"WORLD_SURFACE","x":x,"z":z,"expected":ws[col],"actual":proto.world_surface_wg[col]}));
                    }
                }
                if proto.ocean_floor_wg[col] != of[col] {
                    total_hm += 1;
                    if mismatches.len() < MAX_MISMATCHES_PER_CHUNK {
                        mismatches.push(json!({"kind":"heightmap","map":"OCEAN_FLOOR","x":x,"z":z,"expected":of[col],"actual":proto.ocean_floor_wg[col]}));
                    }
                }
            }
        }
        if !mismatches.is_empty() {
            mismatched_chunks += 1;
            chunks_json.push(json!({"cx":cx,"cz":cz,"mismatches":mismatches}));
        }
    }

    let per_chunk_ms = if chunks == 0 { 0.0 } else { (gen_ns as f64 / chunks as f64) / 1_000_000.0 };
    let report = json!({
        "mode": "fill-json",
        "seed": seed,
        "settings": settings,
        "fill_json": json_path.display().to_string(),
        "chunks": chunks,
        "chunks_with_mismatches": mismatched_chunks,
        "mismatch_kinds": kinds,
        "block_mismatches": total_block,
        "heightmap_mismatches": total_hm,
        "gen_ms_per_chunk": per_chunk_ms,
        "per_chunk": chunks_json,
    });
    let out_dir = root.join("run").join("worldgen-diff");
    fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    let stem = json_path.file_stem().and_then(|s| s.to_str()).unwrap_or("fill");
    let out = out_dir.join(format!("{stem}-{seed}.json"));
    fs::write(&out, serde_json::to_string_pretty(&report).unwrap() + "\n").map_err(|e| e.to_string())?;
    eprintln!(
        "worldgen-diff fill seed={seed}: chunks={chunks} block_mismatches={total_block} heightmap_mismatches={total_hm} gen={per_chunk_ms:.3} ms/chunk -> {}",
        out.display()
    );
    Ok(if total_block > 0 || total_hm > 0 { 1 } else { 0 })
}
fn fnv64(h: u64, value: i64) -> u64 {
    // Same byte sequence as Probe.chunkDigest's `fnv`: the low 16 bits of the
    // value, then the FNV-1a prime multiply.
    (h ^ ((value & 0xffff) as u64)).wrapping_mul(0x100000001b3)
}

fn run_fill_digest_diff(
    root: &Path,
    json_path: &Path,
    seed_arg: Option<i64>,
    settings: &str,
    dimension: &str,
    settings_json: Option<&Value>,
) -> Res<i32> {
    let text = fs::read_to_string(json_path).map_err(|e| format!("{}: {e}", json_path.display()))?;
    let doc: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", json_path.display()))?;
    let seed = match seed_arg {
        Some(s) => s,
        None => doc["seed"].as_i64().ok_or("fill digest JSON has no seed")?,
    };
    let level = mc_world::chunk::HeightRange::for_dimension(dimension);

    let rs = match settings_json {
        Some(v) => mc_worldgen::RandomState::create_with_settings(v.clone(), seed),
        None => mc_worldgen::RandomState::create(settings, seed),
    };

    let mut mismatched = 0u64;
    let mut chunks = 0u64;
    let mut gen_ns = 0u128;
    let mut mismatches_json = Vec::new();
    let biome_source = mc_worldgen::BiomeSource::from_preset(settings);

    for ch in doc["chunks"].as_array().unwrap_or(&Vec::new()) {
        let cx = ch["cx"].as_i64().unwrap() as i32;
        let cz = ch["cz"].as_i64().unwrap() as i32;
        let expected_hex = ch["digest"].as_str().unwrap_or("");
        let expected = u64::from_str_radix(expected_hex, 16)
            .map_err(|e| format!("bad digest {expected_hex} at {cx},{cz}: {e}"))?;

        let t0 = Instant::now();
        let proto = mc_worldgen::fill_from_noise(
            &rs,
            cx,
            cz,
            &biome_source,
            level.min_y,
            level.height as i32,
        );
        gen_ns += t0.elapsed().as_nanos();
        chunks += 1;

        let min_y = proto.min_y;
        let top = min_y + proto.height;
        let mut h = 0xcbf29ce484222325u64;
        for z in 0..16usize {
            for x in 0..16usize {
                for y in min_y..top {
                    h = fnv64(h, proto.get(x, y, z).0 as i64);
                }
            }
        }
        for z in 0..16usize {
            for x in 0..16usize {
                h = fnv64(h, proto.world_surface_wg[x + z * 16] as i64 + 32768);
                h = fnv64(h, proto.ocean_floor_wg[x + z * 16] as i64 + 32768);
            }
        }

        if h != expected {
            mismatched += 1;
            if mismatches_json.len() < MAX_MISMATCHES_PER_CHUNK {
                mismatches_json.push(json!({
                    "cx": cx,
                    "cz": cz,
                    "expected": expected_hex,
                    "actual": format!("{:x}", h),
                }));
            }
        }
    }

    let per_chunk_ms = if chunks == 0 { 0.0 } else { (gen_ns as f64 / chunks as f64) / 1_000_000.0 };
    let report = json!({
        "mode": "fill-digest",
        "seed": seed,
        "settings": settings,
        "digest_json": json_path.display().to_string(),
        "chunks": chunks,
        "mismatched_chunks": mismatched,
        "gen_ms_per_chunk": per_chunk_ms,
        "mismatches": mismatches_json,
    });
    let out_dir = root.join("run").join("worldgen-diff");
    fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    let stem = json_path.file_stem().and_then(|s| s.to_str()).unwrap_or("fill-digest");
    let out = out_dir.join(format!("{stem}-{seed}.json"));
    fs::write(&out, serde_json::to_string_pretty(&report).unwrap() + "\n").map_err(|e| e.to_string())?;
    eprintln!(
        "worldgen-diff fill-digest seed={seed}: chunks={chunks} mismatched={mismatched} gen={per_chunk_ms:.3} ms/chunk -> {}",
        out.display()
    );
    Ok(if mismatched > 0 { 1 } else { 0 })
}
/// Per-chunk stable-cell mask (`--build-mask` / `--stable-mask`).
///
/// Vanilla's own decoration is NOT run-to-run deterministic: a forceloaded
/// chunk also decorates a 3-ring around itself — `ChunkStep.blockStateWrite
/// Radius` = 1 for `ChunkStatus.FEATURES`
///  — and the writes
/// cross chunk borders, so the forceload batches race under parallel
/// generation (every persisted FULL chunk has ticked:
///  promotes through
/// `EntityTicking`).  Neighbour-chunk reads in predicates/filters — and
/// therefore the writes they gate — differ between two *identical* runs.
/// Measured: 10 of 58 chunks differed between two runs of seed 0.
///
/// The mask records, per cell, whether the *reference* value is identical
/// across every run that went into `--build-mask`.  `--stable-mask` then
/// compares the port only on those cells: a residual where the reference is
/// one of several legal outcomes cannot be charged to the port.
///
/// A chunk absent from any run gets an all-zero (fully unstable) mask file,
/// so the mask still covers every chunk of the rect.
struct StableMask {
    /// `proto.min_y` / `proto.height` of the chunks the mask was built from.
    min_y: i32,
    height: i32,
    /// `((y - min_y) * 16 + z) * 16 + x` — block cell stability.
    blocks: Vec<u64>,
    /// `x + z * 16` — the WORLD_SURFACE (index 0) / OCEAN_FLOOR (index 1)
    /// FINAL heightmap columns `run_diff` compares.
    hm: Vec<u64>,
    /// `section * 64 + ((qy * 4) + qz) * 4 + qx` — quart biome cells.
    biome: Vec<u64>,
}

const MASK_MAGIC: &[u8; 4] = b"WGM1";

/// 256/64 — the heightmap bitset words per chunk.
const HM_WORDS: usize = 4;

impl StableMask {
    fn new(min_y: i32, height: i32, sections: usize) -> Self {
        Self {
            min_y,
            height,
            blocks: vec![0u64; (height as usize * 256).div_ceil(64)],
            hm: vec![0u64; HM_WORDS],
            biome: vec![0u64; sections],
        }
    }

    #[inline]
    fn block_index(&self, x: usize, y: i32, z: usize) -> usize {
        (((y - self.min_y) as usize) * 16 + z) * 16 + x
    }

    #[inline]
    fn set_block(&mut self, x: usize, y: i32, z: usize) {
        let i = self.block_index(x, y, z);
        self.blocks[i >> 6] |= 1u64 << (i & 63);
    }

    #[inline]
    fn block_stable(&self, x: usize, y: i32, z: usize) -> bool {
        let i = self.block_index(x, y, z);
        self.blocks[i >> 6] & (1u64 << (i & 63)) != 0
    }

    #[inline]
    fn set_hm(&mut self, x: usize, z: usize) {
        let i = x + z * 16;
        self.hm[i >> 6] |= 1u64 << (i & 63);
    }

    #[inline]
    fn hm_stable(&self, x: usize, z: usize) -> bool {
        let i = x + z * 16;
        self.hm[i >> 6] & (1u64 << (i & 63)) != 0
    }

    #[inline]
    fn set_biome(&mut self, section: usize, qx: usize, qy: usize, qz: usize) {
        let i = section * 64 + (qy * 4 + qz) * 4 + qx;
        self.biome[i >> 6] |= 1u64 << (i & 63);
    }

    #[inline]
    fn biome_stable(&self, section: usize, qx: usize, qy: usize, qz: usize) -> bool {
        let i = section * 64 + (qy * 4 + qz) * 4 + qx;
        self.biome[i >> 6] & (1u64 << (i & 63)) != 0
    }

    fn load(dir: &Path, cx: i32, cz: i32) -> Res<Self> {
        let p = dir.join(format!("chunk_{cx}_{cz}.mask"));
        let bytes = fs::read(&p).map_err(|e| {
            format!(
                "stable-mask {}: {e} (build it with --build-mask over the same rect)",
                p.display()
            )
        })?;
        if bytes.len() < 24 || &bytes[0..4] != MASK_MAGIC {
            return Err(format!("stable-mask {}: bad header", p.display()));
        }
        let min_y = i32::from_le_bytes(bytes[4..8].try_into().unwrap());
        let height = i32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let n_blocks = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let n_hm = u32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize;
        let n_biome = u32::from_le_bytes(bytes[20..24].try_into().unwrap()) as usize;
        let mut off = 24;
        let mut take = |n: usize| -> Res<Vec<u64>> {
            let need = n * 8;
            if bytes.len() < off + need {
                return Err(format!("stable-mask {}: truncated", p.display()));
            }
            let words = bytes[off..off + need]
                .chunks_exact(8)
                .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
                .collect();
            off += need;
            Ok(words)
        };
        let blocks = take(n_blocks)?;
        let hm = take(n_hm)?;
        let biome = take(n_biome)?;
        Ok(Self { min_y, height, blocks, hm, biome })
    }

    fn save(&self, path: &Path) -> Res<()> {
        let mut out = Vec::with_capacity(24 + (self.blocks.len() + self.hm.len() + self.biome.len()) * 8);
        out.extend_from_slice(MASK_MAGIC);
        out.extend_from_slice(&self.min_y.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.extend_from_slice(&(self.blocks.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.hm.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.biome.len() as u32).to_le_bytes());
        for words in [&self.blocks, &self.hm, &self.biome] {
            for w in words {
                out.extend_from_slice(&w.to_le_bytes());
            }
        }
        fs::write(path, out).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// The `rects` a reference world was generated with (`worldgen_ref.json`,
/// written by `tools/worldgen-probe/gen-reference-worlds.py`).
fn reference_manifest_rects(world: &Path) -> Option<Vec<[i32; 4]>> {
    let text = fs::read_to_string(world.join("worldgen_ref.json")).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let mut out = Vec::new();
    for r in v["rects"].as_array()? {
        let a = r.as_array()?;
        out.push([
            a[0].as_i64()? as i32,
            a[1].as_i64()? as i32,
            a[2].as_i64()? as i32,
            a[3].as_i64()? as i32,
        ]);
    }
    (!out.is_empty()).then_some(out)
}

/// `--build-mask <OUT>`: compare ≥2 reference runs of the same seed/rect cell
/// by cell and write `chunk_<cx>_<cz>.mask` (plus `manifest.json`) for the
/// cells that are identical across every run.  See [`StableMask`] for why
/// this is needed: vanilla's decorate is not run-to-run deterministic.
fn run_build_mask(
    root: &Path,
    out: &Path,
    refs: &[PathBuf],
    rects: &[[i32; 4]],
    stage: &str,
) -> Res<i32> {
    // The mask's y range must equal the band `run_diff` compares: the
    // *generated proto* band, i.e. the noise settings' `min_y`/`height`
    // recorded by the reference (`worldgen_ref.json` `settings_json`).  The
    // nether/end generate 0..128 while their dimension types span 256, so an
    // overworld-shaped mask can never match them.  The reference stores open
    // over the dimension's full height range, exactly like `run_diff`.
    let dimension = refs
        .first()
        .and_then(|r| manifest_field(r, "dimension"))
        .unwrap_or_else(|| "minecraft:overworld".to_string());
    let store_range = mc_world::chunk::HeightRange::for_dimension(&dimension);
    let (mask_min_y, mask_height) = refs
        .first()
        .and_then(|r| manifest_field(r, "settings_json"))
        .map(|rel| root.join(rel))
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .map(|v| {
            // `NoiseGeneratorSettings::from_json` reads the band from the
            // document's `noise` object (`chunk.rs`): nether/end `min_y` 0
            // with `height` 128, the overworld -64/384.
            let noise = &v["noise"];
            (
                noise["min_y"]
                    .as_i64()
                    .unwrap_or(store_range.min_y as i64) as i32,
                noise["height"]
                    .as_i64()
                    .unwrap_or(store_range.height as i64) as i32,
            )
        })
        .unwrap_or((store_range.min_y, store_range.height as i32));
    let mut stores = Vec::with_capacity(refs.len());
    for r in refs {
        stores.push(ChunkStore::open(r, store_range).map_err(|e| format!("open {}: {e}", r.display()))?);
    }
    fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let mut chunks = 0u64;
    let mut chunks_all = 0u64;
    let mut stable_block = 0u64;
    let mut stable_hm = 0u64;
    let mut stable_biome = 0u64;
    let sections = (mask_height / 16) as usize;
    for r in refs {
        let store = ChunkStore::open(r, store_range).map_err(|e| format!("open {}: {e}", r.display()))?;
        let has_regions = fs::read_dir(store.region_dir())
            .map(|mut rd| {
                rd.any(|e| e.map(|e| e.file_name().to_string_lossy().ends_with(".mca")).unwrap_or(false))
            })
            .unwrap_or(false);
        if !has_regions {
            return Err(format!(
                "--ref {} has no region files ({})",
                r.display(),
                store.region_dir().display()
            ));
        }
    }
    for rect in rects {
        let [cx0, cz0, cx1, cz1] = *rect;
        for cz in cz0..=cz1 {
            for cx in cx0..=cx1 {
                chunks += 1;
                let pos = ChunkPos { x: cx, z: cz };
                let mut loaded: Vec<Option<Chunk>> = Vec::with_capacity(stores.len());
                for s in stores.iter_mut() {
                    loaded.push(s.load(pos).map_err(|e| format!("load {cx},{cz}: {e}"))?);
                }
                let mut mask = StableMask::new(mask_min_y, mask_height, sections);
                if loaded.iter().all(Option::is_some) {
                    chunks_all += 1;
                    let cs: Vec<&Chunk> = loaded.iter().map(|c| c.as_ref().unwrap()).collect();
                    // Block cells: whole-section fast path when every run
                    // stores nothing there (or only air) — all cells are air.
                    for si in 0..sections {
                        // The store range and the mask range share `min_y`
                        // (`HeightRange::for_dimension` vs the dimension's
                        // noise settings), so section `si` lines up.
                        let base_y = mask_min_y + si as i32 * 16;
                        let secs: Vec<Option<&Section>> =
                            cs.iter().map(|c| c.sections[si].as_deref()).collect();
                        let all_empty = secs
                            .iter()
                            .all(|s| s.map(|s| s.has_only_air()).unwrap_or(true));
                        if all_empty {
                            for ly in 0..16 {
                                for z in 0..16usize {
                                    for x in 0..16usize {
                                        mask.set_block(x, base_y + ly as i32, z);
                                    }
                                }
                            }
                            continue;
                        }
                        let at = |s: &Option<&Section>, x: usize, y: usize, z: usize| {
                            s.map(|s| s.get_block(x, y, z)).unwrap_or(BlockState::AIR)
                        };
                        for ly in 0..16usize {
                            for z in 0..16usize {
                                for x in 0..16usize {
                                    let first = at(&secs[0], x, ly, z);
                                    if secs[1..].iter().all(|s| at(s, x, ly, z) == first) {
                                        mask.set_block(x, base_y + ly as i32, z);
                                    }
                                }
                            }
                        }
                    }
                    // Heightmap columns (the two FINAL maps run_diff reads).
                    for z in 0..16usize {
                        for x in 0..16usize {
                            let ws = cs[0].heightmaps[0].first_available(x, z);
                            let of = cs[0].heightmaps[1].first_available(x, z);
                            let same = cs[1..].iter().all(|c| {
                                c.heightmaps[0].first_available(x, z) == ws
                                    && c.heightmaps[1].first_available(x, z) == of
                            });
                            if same {
                                mask.set_hm(x, z);
                            }
                        }
                    }
                    // Biome quads.  A section absent from every run has no
                    // stored biome data but is consistent; a section present
                    // in some runs only is a divergence and stays unstable.
                    for si in 0..sections {
                        let secs: Vec<Option<&Section>> =
                            cs.iter().map(|c| c.sections[si].as_deref()).collect();
                        let n_present = secs.iter().filter(|s| s.is_some()).count();
                        if n_present == 0 {
                            for q in 0..64 {
                                let (qy, rest) = (q / 16, q % 16);
                                let (qz, qx) = (rest / 4, rest % 4);
                                mask.set_biome(si, qx, qy, qz);
                            }
                            continue;
                        }
                        if n_present != secs.len() {
                            continue;
                        }
                        for qy in 0..4usize {
                            for qz in 0..4usize {
                                for qx in 0..4usize {
                                    let first = secs[0].unwrap().biomes.get(qx, qy, qz);
                                    if secs[1..]
                                        .iter()
                                        .all(|s| s.unwrap().biomes.get(qx, qy, qz) == first)
                                    {
                                        mask.set_biome(si, qx, qy, qz);
                                    }
                                }
                            }
                        }
                    }
                    stable_block += mask.blocks.iter().map(|w| w.count_ones() as u64).sum::<u64>();
                    stable_hm += mask.hm.iter().map(|w| w.count_ones() as u64).sum::<u64>();
                    stable_biome += mask.biome.iter().map(|w| w.count_ones() as u64).sum::<u64>();
                }
                mask.save(&out.join(format!("chunk_{cx}_{cz}.mask")))?;
            }
        }
    }
    if chunks_all == 0 {
        return Err(
            "no chunk is present in every --ref run (wrong rects, or the refs are not worlds of this seed)"
                .into(),
        );
    }
    let pct = |num: u64, den: u64| {
        if den == 0 {
            100.0
        } else {
            100.0 * num as f64 / den as f64
        }
    };
    // Chunks present in every run are the only ones that can ever be
    // compared, so they alone form the denominators.
    let total_block_all = chunks_all * mc_world::WORLD_HEIGHT as u64 * 256;
    let total_hm_all = chunks_all * 256;
    let total_biome_all = chunks_all * (sections as u64) * 64;
    let manifest = json!({
        "format": "beichen-worldgen-stable-mask-1",
        "stage": stage,
        "refs": refs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "rects": rects,
        "chunks": chunks,
        "chunks_present_in_all_runs": chunks_all,
        "cells": {
            "block": total_block_all,
            "heightmap": total_hm_all,
            "biome": total_biome_all,
        },
        "stable": {
            "block": stable_block,
            "heightmap": stable_hm,
            "biome": stable_biome,
        },
        "note": "stable = identical across every --ref run; worldgen-diff --stable-mask compares only these cells",
    });
    fs::write(out.join("manifest.json"), serde_json::to_string_pretty(&manifest).unwrap() + "\n")
        .map_err(|e| e.to_string())?;
    eprintln!(
        "worldgen-diff build-mask {stage}: refs={} chunks={chunks} present_in_all={chunks_all} stable_blocks={stable_block}/{total_block_all} ({:.4}%) stable_hm_cells={stable_hm}/{total_hm_all} ({:.4}%) stable_biome_cells={stable_biome}/{total_biome_all} ({:.4}%) -> {}",
        refs.len(),
        pct(stable_block, total_block_all),
        pct(stable_hm, total_hm_all),
        pct(stable_biome, total_biome_all),
        out.display()
    );
    Ok(0)
}

/// A vanilla cell whose fluid level was produced by a stored block tick after
/// generation, not by the generator.
///
/// Vanilla stores fluid ticks without marking the position (`ProtoChunkTicks.
/// schedule`), and `LevelChunk.postProcessGeneration` only ticks *marked*
/// positions, so a saved reference world can hold
/// a flowing run below a source the port does not have. The four fortress
/// `lava[level=8]` cells at (-261,49..52,73) below the shared source at
/// (-261,53,73) are exactly this: `LavaFluid.Spreader` spread them after
/// promotion.
///
/// Classification: the reference cell is a flowing fluid (`level` != 0) and
/// the column above it is air or the same fluid on the port side until the
/// fluid source both sides hold identically (`level=0`). The cell is then a
/// fluid-level difference a live fluid tick owns, so it is reported apart and
/// excluded from the match count.
fn time_dependent_fluid_cell(
    proto: &mc_worldgen::ProtoChunkSections,
    ref_chunk: &Chunk,
    cx: i32,
    cz: i32,
    x: usize,
    y: i32,
    z: usize,
    expected: BlockState,
    actual: BlockState,
) -> bool {
    // A source is the generator's own output; only a flowing state can come
    // from a post-generation tick.
    match expected.property("level") {
        Some(level) if level != "0" => {}
        _ => return false,
    }
    let fluid = expected.block();
    let same_fluid = |s: BlockState| s.block() == fluid;
    if !(actual.is_air() || same_fluid(actual)) {
        return false;
    }
    let top = proto.min_y + proto.height as i32;
    let mut above = y + 1;
    while above < top {
        let got = proto.get(x, above, z);
        let exp = ref_chunk.get_block(mc_data::math::BlockPos {
            x: (cx << 4) + x as i32,
            y: above,
            z: (cz << 4) + z as i32,
        });
        // The reference side must be the same fluid all the way up to the
        // source, else this is not one flow column.
        if !exp.is_air() && !same_fluid(exp) {
            return false;
        }
        // The source both sides share closes the run.
        if got == exp && exp.property("level") == Some("0") {
            return true;
        }
        if got.is_air() || same_fluid(got) {
            above += 1;
            continue;
        }
        return false;
    }
    false
}

/// One block mismatch that `horizontal_fluid_candidate` flagged: kept for the
/// post-pass, which needs reference cells outside the candidate's own chunk.
struct HorizontalCandidate {
    pos: BlockPos,
    chunk: (i32, i32),
    expected: BlockState,
    actual: BlockState,
}

/// The fluid a state is, or `None`. Only the two fluid blocks carry a `level`
/// and spread (`Blocks.WATER`/`Blocks.LAVA`);
/// a waterlogged block is a block state, not a fluid cell.
fn fluid_of(s: BlockState) -> Option<&'static str> {
    match s.block().name() {
        "minecraft:water" => Some("minecraft:water"),
        "minecraft:lava" => Some("minecraft:lava"),
        _ => None,
    }
}

/// A fluid source (`level=0`, `FlowingFluid.isSource`): the state a placed
/// fluid block has, so the only one the generator itself produced.
fn is_fluid_source(s: BlockState) -> bool {
    fluid_of(s).is_some() && s.property("level") == Some("0")
}

/// A block mismatch the horizontal fluid walk may own: the reference holds a
/// flowing fluid (`level` != 0) and the port holds air or the same fluid — the
/// mirror of the vertical rule (`time_dependent_fluid_cell`), which only walks
/// the column above the cell.
fn horizontal_fluid_candidate(expected: BlockState, actual: BlockState) -> bool {
    let Some(fluid) = fluid_of(expected) else {
        return false;
    };
    match expected.property("level") {
        Some(level) if level != "0" => {}
        _ => return false,
    }
    actual.is_air() || fluid_of(actual) == Some(fluid)
}

/// How far a source's flow reaches. `FlowingFluid.getNewLiquid` drops the
/// level by `getDropOff` per horizontal step and stops at 0, so a source
/// (`level=0`) covers at most `8 - dropOff - 1` steps: water drops 1
///  → 7, overworld lava drops 2
///  → 3, fast lava (the ultrawarm nether,
/// ) drops 1 → 7. Falls cost nothing (`level=8` is the
/// falling branch, not a distance).
fn flow_reach(s: BlockState, settings: &str) -> u32 {
    match fluid_of(s) {
        Some("minecraft:lava") if !settings.contains("nether") => 3,
        _ => 7,
    }
}

/// Walk the reference's same-fluid cells from a candidate flowing cell and
/// answer whether the walk reaches a **source** the port holds identically.
///
/// Vanilla schedules a placed fluid's tick (`LiquidBlock.onPlace` →
/// `scheduleTick`) and `WorldGenRegion` stores it in the proto chunk's tick
/// list (`ProtoChunkTicks.schedule`), so the
/// spread itself runs only after promotion: the saved reference world holds
/// the spread run while the port — which never ticks the fluid — still holds
/// the source's own cell or air. `LevelChunk.postProcessGeneration`
///  replays only *marked* positions and a schedule
/// does not mark, so this difference cannot be produced by generation.
///
/// Costs: a vertical step is free (`level=8` is the falling branch of the same
/// run), a horizontal step costs one level, and at most `reach` horizontal
/// steps fit before the level would pass 0 (`flow_reach`).
fn flows_to_shared_source(
    get_ref: &mut dyn FnMut(BlockPos) -> BlockState,
    port_sources: &std::collections::HashMap<BlockPos, BlockState>,
    start: BlockPos,
    start_state: BlockState,
    reach: u32,
) -> bool {
    /// Relax one neighbour: the cheapest cost wins, and a cell is queued when
    /// its cost improves (`0-1` BFS over the reference's fluid cells).
    fn relax(
        best: &mut std::collections::HashMap<BlockPos, u32>,
        queue: &mut std::collections::VecDeque<BlockPos>,
        next: BlockPos,
        cost: u32,
    ) {
        if let Some(&known) = best.get(&next) {
            if known <= cost {
                return;
            }
        }
        best.insert(next, cost);
        queue.push_back(next);
    }

    let Some(fluid) = fluid_of(start_state) else {
        return false;
    };
    let mut best: std::collections::HashMap<BlockPos, u32> = std::collections::HashMap::new();
    let mut queue: std::collections::VecDeque<BlockPos> = std::collections::VecDeque::new();
    relax(&mut best, &mut queue, start, 0);
    // Bound the walk: a fluid body is unbounded in the reference (an ocean
    // column is one run), and the answer is only needed for the rect's cells.
    const MAX_VISITS: usize = 262_144;
    let mut visits = 0usize;
    while let Some(pos) = queue.pop_front() {
        visits += 1;
        if visits > MAX_VISITS {
            return false;
        }
        let cost = best[&pos];
        let state = get_ref(pos);
        if fluid_of(state) != Some(fluid) {
            continue;
        }
        if is_fluid_source(state) && port_sources.get(&pos) == Some(&state) {
            return true;
        }
        // Falls are free. A falling cell (`level=8`) has amount 8 (`getFlowing(8, true)`
        // when fluid is above), so its feeder above starts a fresh reach budget: the feeder's own chain to the source
        // is measured from the feeder, not from the falling cell.
        let falling = state.property("level") == Some("8");
        relax(&mut best, &mut queue, BlockPos::new(pos.x, pos.y + 1, pos.z), if falling { 0 } else { cost });
        relax(&mut best, &mut queue, BlockPos::new(pos.x, pos.y - 1, pos.z), cost);
        if cost < reach {
            relax(&mut best, &mut queue, BlockPos::new(pos.x + 1, pos.y, pos.z), cost + 1);
            relax(&mut best, &mut queue, BlockPos::new(pos.x - 1, pos.y, pos.z), cost + 1);
            relax(&mut best, &mut queue, BlockPos::new(pos.x, pos.y, pos.z + 1), cost + 1);
            relax(&mut best, &mut queue, BlockPos::new(pos.x, pos.y, pos.z - 1), cost + 1);
        }
    }
    false
}

/// A vanilla cell whose falling block was produced by a stored block tick
/// after generation, not by the generator.
///
/// `FallingBlock.onPlace`/`updateShape` schedule a delay-2 tick
/// the tick spawns a `FallingBlockEntity`
/// when the block below is free. The tick
/// is stored like a fluid tick (`ProtoChunkTicks.schedule`) and only runs
/// after promotion, so the saved reference holds the settled column while
/// the port still holds the placed one. The ruined-portal feature-stage
/// cells (32 `air -> gravel` + 32 `gravel -> cave_air`) are exactly this
/// pair: the placed position the reference emptied and the landing position
/// the port never filled.
///
/// Classification (both directions, `Kind::Falling` via
/// `BlockBehaviors::kind`): one side holds a falling block where the other
/// holds air, and the column between them lines up — the port's placed
/// column sits directly above the reference's landed column, with air on
/// both sides in between (a fall is vertical, so both cells share x/z).
/// Falling blocks are stateless (anvils carry only `facing`), so a settle
/// pair holds the same block on both sides; a landing anvil that converted
/// to its chipped/damaged variant (`AnvilBlock.damage`,
/// ) does not classify — no rect holds one.
fn time_dependent_falling_cell(
    behaviors: &beichen_world::blocks::BlockBehaviors,
    proto: &mc_worldgen::ProtoChunkSections,
    ref_chunk: &Chunk,
    cx: i32,
    cz: i32,
    x: usize,
    y: i32,
    z: usize,
    expected: BlockState,
    actual: BlockState,
) -> bool {
    use beichen_world::blocks::Kind;
    let is_falling =
        |s: BlockState| behaviors.kind(s.block()) == Kind::Falling;
    let min_y = proto.min_y;
    let top = proto.min_y + proto.height as i32;
    let ref_at = |y: i32| {
        ref_chunk.get_block(mc_data::math::BlockPos {
            x: (cx << 4) + x as i32,
            y,
            z: (cz << 4) + z as i32,
        })
    };
    if is_falling(expected) && actual.is_air() {
        // Landed cell the port never filled: the port's placed column is
        // directly above, air in between on both sides.
        let block = expected.block();
        let mut above = y + 1;
        while above < top {
            let exp = ref_at(above);
            let got = proto.get(x, above, z);
            if exp.is_air() && got.is_air() {
                above += 1;
                continue;
            }
            // The placed position: the port still holds the block there.
            if got.block() == block && exp.is_air() {
                return true;
            }
            // The landed column continues above; the placed column may
            // overlap it with equal states.
            if exp.block() == block && got.is_air() {
                above += 1;
                continue;
            }
            if exp == got && is_falling(exp) {
                above += 1;
                continue;
            }
            return false;
        }
        return false;
    }
    if is_falling(actual) && expected.is_air() {
        // Placed position the reference emptied: the landed column is
        // directly below, air in between on both sides.
        let block = actual.block();
        let mut below = y - 1;
        while below >= min_y {
            let exp = ref_at(below);
            let got = proto.get(x, below, z);
            if exp.is_air() && got.is_air() {
                below -= 1;
                continue;
            }
            // The landing cell the port never filled.
            if exp.block() == block && got.is_air() {
                return true;
            }
            // The placed column continues below; the landed column may
            // overlap it with equal states.
            if got.block() == block && exp.is_air() {
                below -= 1;
                continue;
            }
            if exp == got && is_falling(exp) {
                below -= 1;
                continue;
            }
            return false;
        }
        return false;
    }
    false
}

/// `dirt_path` -> `dirt` cells: `DirtPathBlock.updateShape`
///  schedules a delay-1 tick when `UP` changes and
/// `canSurvive` fails — the block above `isSolid()` and is not a fence gate
/// (`BlockBehaviour.isSolid`) — and
/// `DirtPathBlock.tick` runs `FarmlandBlock.turnToDirt`.
/// `WorldGenRegion`'s tick access writes into the proto chunk's own lists
/// so the tick is stored at generation and runs
/// after promotion; the saved reference has it applied. The port's own writes
/// agree, so the cell is a stored tick, not a placement difference.
fn time_dependent_dirt_path_cell(
    proto: &mc_worldgen::ProtoChunkSections,
    ref_chunk: &Chunk,
    cx: i32,
    cz: i32,
    x: usize,
    y: i32,
    z: usize,
    expected: BlockState,
    actual: BlockState,
) -> bool {
    use mc_data::block::BlockState;
    let is = |s: BlockState, name: &str| s.block().name() == name;
    // The reference holds `dirt`, the port still holds the authored `dirt_path`.
    if !(is(expected, "minecraft:dirt") && is(actual, "minecraft:dirt_path")) {
        return false;
    }
    let above_y = y + 1;
    if above_y >= proto.min_y + proto.height as i32 {
        return false;
    }
    let above = proto.get(x, above_y, z);
    // Both sides agree on what sits above (else the difference is the column).
    let above_ref = ref_chunk.get_block(mc_data::math::BlockPos {
        x: (cx << 4) + x as i32,
        y: above_y,
        z: (cz << 4) + z as i32,
    });
    if above != above_ref {
        return false;
    }
    // `canSurvive`:
    // `!aboveState.isSolid() || aboveState.getBlock() instanceof FenceGateBlock`.
    // Only a failing `canSurvive` schedules the turn-to-dirt tick.
    let is_gate = above.block().name().ends_with("_fence_gate");
    above.physics().solid && !is_gate
}

/// `MushroomBlock.canSurvive` is the only
/// `mayPlaceOn` predicate in the generator that reads a light
/// level: `below.is(OVERRIDES_MUSHROOM_LIGHT_REQUIREMENT) || getRawBrightness(pos, 0)
/// < 13 && mayPlaceOn(below)`. Vanilla's answer for the same cell therefore
/// depends on **when** the placement ran relative to `initialize_light`:
/// `ChunkStatus.FEATURES` precedes `INITIALIZE_LIGHT`,
/// the light engine is the shared server one,
/// and `SkyLightSectionStorage.getLightValue` answers 15 while the target
/// column has no sky-light section yet and the stored (unlit) value 0 once a
/// neighbouring chunk's `initialize_light` has run. Measured over 1338 probes,
/// the 15-vs-0 hinge reproduces 1338/1338 and the residual is purely the
/// initialisation order (`tools/worldgen-probe/README.md`, "Mushroom light
/// term").
///
/// The cell classifies as `order_dependent_light` when the port's and the
/// reference's states differ **only** by a mushroom decision at that cell: one
/// side holds a mushroom where the other holds air (or the reverse), the
/// non-mushroom side is air, and the mushroom side's own support (`mayPlaceOn`
/// = `isSolidRender()`) holds identically on both sides. Nothing else about the
/// cell differs, so no port rule other than the light probe can explain it.
fn order_dependent_light_cell(
    proto: &mc_worldgen::ProtoChunkSections,
    ref_chunk: &Chunk,
    cx: i32,
    cz: i32,
    x: usize,
    y: i32,
    z: usize,
    expected: BlockState,
    actual: BlockState,
) -> bool {
    // `MushroomBlock` is the `minecraft:mushroom`-configured block: the small
    // red/brown mushrooms and their `potted` forms are not placeable by the
    // generator's vegetation step, so the plain pair is the whole set.
    let is_mushroom = |s: BlockState| {
        matches!(
            s.block().name(),
            "minecraft:brown_mushroom" | "minecraft:red_mushroom"
        )
    };
    let other = match (is_mushroom(expected), is_mushroom(actual)) {
        (true, false) => actual,
        (false, true) => expected,
        _ => return false,
    };
    // The cell the mushroom lost/kept must be air on the other side: any other
    // block there is a placement conflict, not a light decision.
    if !other.is_air() {
        return false;
    }
    // `mayPlaceOn`: `below.isSolidRender()`. Read
    // both sides: the support must agree, else the decision is a terrain
    // difference.
    let below_y = y - 1;
    if below_y < proto.min_y {
        return false;
    }
    let below_local = proto.get(x, below_y, z);
    let below_ref = ref_chunk.get_block(mc_data::math::BlockPos {
        x: (cx << 4) + x as i32,
        y: below_y,
        z: (cz << 4) + z as i32,
    });
    if below_local != below_ref {
        return false;
    }
    if below_local.is_in_tag("minecraft:overrides_mushroom_light_requirement") {
        // The tag exempts the cell from the light probe entirely, so a
        // divergence there is not the ordering term.
        return false;
    }
    // `mayPlaceOn` holds: both sides agree on the support and it is solid.
    below_local.physics().solid_render
}

/// Whether a mob can flip this block's `open`: `DoorBlock.isWoodenDoor`
///  tests `type().canOpenByHand()`, and iron is the
/// one door type that cannot (`BlockSetType.IRON`).
fn is_hand_openable_door(name: &str) -> bool {
    name.ends_with("_door") && name != "minecraft:iron_door"
}

/// The door pair a villager can produce without redstone: one hand-openable
/// door block, `powered=false` on both sides, identical in every property but
/// `open`, which differs. Redstone writes `POWERED` and `OPEN` together
/// (`DoorBlock.neighborChanged`), so an unpowered
/// door with a differing `open` is not redstone. `OpenDoorGoal.start` and
/// `stop` open and close it, either direction.
fn mob_door_flip(expected: BlockState, actual: BlockState) -> bool {
    let name = expected.block().name();
    if actual.block().name() != name || !is_hand_openable_door(name) {
        return false;
    }
    if expected.property("powered") != Some("false") || actual.property("powered") != Some("false") {
        return false;
    }
    let (ep, ap) = (expected.properties(), actual.properties());
    if ep.len() != ap.len()
        || expected.property("open").is_none()
        || expected.property("open") == actual.property("open")
    {
        return false;
    }
    ep.into_iter()
        .zip(ap)
        .all(|((ek, ev), (ak, av))| ek == ak && (ek == "open" || ev == av))
}

/// `DoorInteractGoal.canUse` reach: a mob reaches
/// a door when `distanceToSqr(door.x, mob.y, door.z) <= 2.25`, horizontal, from
/// the door block's corner. The fallback door is the block at the mob's feet
/// + 1; its pair is feet or feet + 2, so a cell at
/// `feet..=feet + 2` is in reach. A door a path step writes one level off is
/// not covered and stays a mismatch.
fn villager_reaches_door(villager: [f64; 3], cell: BlockPos) -> bool {
    let dy = cell.y - villager[1].floor() as i32;
    if !(0..=2).contains(&dy) {
        return false;
    }
    let dx = f64::from(cell.x) - villager[0];
    let dz = f64::from(cell.z) - villager[2];
    dx * dx + dz * dz <= 2.25
}

/// `entity_interaction`: a door cell a villager in reach flipped after
/// generation (`DoorInteractGoal.setOpen` → `DoorBlock.setOpen`,
/// ). `villagers` are the reference's, from
/// `villagers_around`.
fn entity_interaction_cell(
    expected: BlockState,
    actual: BlockState,
    cell: BlockPos,
    villagers: &[[f64; 3]],
) -> bool {
    mob_door_flip(expected, actual) && villagers.iter().any(|&v| villager_reaches_door(v, cell))
}

/// The villagers of chunk `(cx, cz)` and its eight neighbours, each read by
/// `chunk_villagers`. A villager is stored in the entity chunk of its own
/// position, so a door on a chunk border finds the neighbour's entry here.
fn villagers_around(
    chunk_villagers: &mut impl FnMut(ChunkPos) -> Res<Vec<[f64; 3]>>,
    cx: i32,
    cz: i32,
) -> Res<Vec<[f64; 3]>> {
    let mut out = Vec::new();
    for dx in -1..=1 {
        for dz in -1..=1 {
            out.extend(chunk_villagers(ChunkPos { x: cx + dx, z: cz + dz })?);
        }
    }
    Ok(out)
}

fn format_state(s: BlockState) -> String {
    let mut out = s.block().name().to_string();
    let props = s.properties();
    if !props.is_empty() {
        out.push('[');
        for (i, &(k, v)) in props.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(k);
            out.push('=');
            out.push_str(v);
        }
        out.push(']');
    }
    out
}

#[cfg(test)]
mod leaf_tick_tests {
    use super::*;

    /// Vanilla schedules a leaf tick only from `LeavesBlock.updateShape`
    /// so a stale leaf that nothing scheduled keeps
    /// its placement distance. The log is at x = 0.
    #[test]
    fn only_scheduled_leaves_recompute() {
        let base = |pos: BlockPos| if pos.x == 0 { 0 } else { 7 };
        let stale = || {
            let mut leaves = std::collections::HashMap::new();
            leaves.insert(BlockPos::new(1, 0, 0), 1);
            leaves.insert(BlockPos::new(2, 0, 0), 4); // true value 2
            leaves.insert(BlockPos::new(3, 0, 0), 4); // true value 3
            leaves
        };
        let mut unscheduled = stale();
        relax_scheduled_leaves(&[], &mut unscheduled, &base);
        assert_eq!(unscheduled[&BlockPos::new(2, 0, 0)], 4);

        let mut scheduled = stale();
        relax_scheduled_leaves(&[BlockPos::new(2, 0, 0)], &mut scheduled, &base);
        assert_eq!(scheduled[&BlockPos::new(2, 0, 0)], 2);
        assert_eq!(scheduled[&BlockPos::new(3, 0, 0)], 3);
    }
}

#[cfg(test)]
mod falling_cell_tests {
    use super::*;
    use mc_data::block::state_from_name_and_props;

    fn state(name: &str) -> BlockState {
        state_from_name_and_props(name, &[]).unwrap()
    }

    fn sides(
        placed: &[(usize, i32, usize, BlockState)],
        landed: &[(usize, i32, usize, BlockState)],
    ) -> (mc_worldgen::ProtoChunkSections, Chunk) {
        let mut proto = mc_worldgen::ProtoChunkSections::new(0, 64, 0, 0);
        for &(x, y, z, s) in placed {
            proto.set(x, y, z, s);
        }
        let mut reference = Chunk::new(
            ChunkPos { x: 0, z: 0 },
            mc_world::chunk::HeightRange {
                min_y: 0,
                height: 64,
            },
        );
        for &(x, y, z, s) in landed {
            reference.set_block(BlockPos::new(x as i32, y, z as i32), s);
        }
        (proto, reference)
    }

    /// The ruined-portal shape: a gravel column the port still holds at its
    /// placed position (y=60..61 over cave_air) while the reference holds it
    /// settled at y=56..57. Both settle directions classify; the port's
    /// cave_air (`actual.is_air()`) counts as air.
    #[test]
    fn settled_gravel_column_classifies_both_directions() {
        let behaviors = beichen_world::blocks::BlockBehaviors::vanilla();
        let gravel = state("gravel");
        let cave_air = state("cave_air");
        let (proto, reference) = sides(
            &[(5, 60, 5, gravel), (5, 61, 5, gravel)],
            &[(5, 56, 5, gravel), (5, 57, 5, gravel)],
        );
        // Placed position: port gravel, reference air.
        assert!(time_dependent_falling_cell(
            &behaviors, &proto, &reference, 0, 0, 5, 60, 5,
            BlockState::AIR, gravel
        ));
        // Top of the placed column, linked through the placed column below.
        assert!(time_dependent_falling_cell(
            &behaviors, &proto, &reference, 0, 0, 5, 61, 5,
            BlockState::AIR, gravel
        ));
        // Landing position: reference gravel, port cave_air.
        assert!(time_dependent_falling_cell(
            &behaviors, &proto, &reference, 0, 0, 5, 56, 5,
            gravel, cave_air
        ));
        assert!(time_dependent_falling_cell(
            &behaviors, &proto, &reference, 0, 0, 5, 57, 5,
            gravel, BlockState::AIR
        ));
    }

    /// A falling block with no settle pair in its column stays a block
    /// mismatch: the landing position must hold the same falling block,
    /// not just any support.
    #[test]
    fn unlinked_column_stays_block_mismatch() {
        let behaviors = beichen_world::blocks::BlockBehaviors::vanilla();
        let gravel = state("gravel");
        let (proto, reference) = sides(&[(5, 60, 5, gravel)], &[(5, 59, 5, state("stone"))]);
        assert!(!time_dependent_falling_cell(
            &behaviors, &proto, &reference, 0, 0, 5, 60, 5,
            BlockState::AIR, gravel
        ));
        // Neither direction: stone is not a falling block, gravel-vs-stone
        // is not a settle pair.
        assert!(!time_dependent_falling_cell(
            &behaviors, &proto, &reference, 0, 0, 5, 59, 5,
            state("stone"), gravel
        ));
    }

    /// A landing anvil that converted to its chipped variant
    /// (`AnvilBlock.damage`) does not classify: the settle pair is not the
    /// same block, so the cells stay block mismatches.
    #[test]
    fn converted_anvil_stays_block_mismatch() {
        let behaviors = beichen_world::blocks::BlockBehaviors::vanilla();
        let anvil = state("anvil");
        let (proto, reference) = sides(
            &[(5, 60, 5, anvil)],
            &[(5, 58, 5, state("chipped_anvil"))],
        );
        assert!(!time_dependent_falling_cell(
            &behaviors, &proto, &reference, 0, 0, 5, 58, 5,
            state("chipped_anvil"), BlockState::AIR
        ));
        assert!(!time_dependent_falling_cell(
            &behaviors, &proto, &reference, 0, 0, 5, 60, 5,
            BlockState::AIR, anvil
        ));
    }
}

/// `order_dependent_light_cell` classifies only the mushroom light probes of
/// `MushroomBlock.canSurvive`.
#[cfg(test)]
mod order_dependent_light_tests {
    use super::*;
    use mc_data::block::state_from_name_and_props;

    fn state(name: &str) -> BlockState {
        state_from_name_and_props(name, &[]).unwrap()
    }

    fn sides(
        port: &[(usize, i32, usize, BlockState)],
        reference: &[(usize, i32, usize, BlockState)],
    ) -> (mc_worldgen::ProtoChunkSections, Chunk) {
        // y = 75 must be inside the section storage: min_y 0, height 128.
        let mut proto = mc_worldgen::ProtoChunkSections::new(0, 128, 0, 0);
        for &(x, y, z, s) in port {
            proto.set(x, y, z, s);
        }
        let mut chunk = Chunk::new(
            ChunkPos { x: 0, z: 0 },
            mc_world::chunk::HeightRange {
                min_y: 0,
                height: 128,
            },
        );
        for &(x, y, z, s) in reference {
            chunk.set_block(BlockPos::new(x as i32, y, z as i32), s);
        }
        (proto, chunk)
    }

    /// The seed-2 trail shape: the port places a `brown_mushroom` on a solid
    /// column, vanilla refuses it (its `getRawBrightness` answered 15 because
    /// the column was still unlit). Both directions classify, and the cell is
    /// a pure `canSurvive` difference (support identical and solid).
    #[test]
    fn mushroom_over_solid_support_classifies() {
        let grass = state("grass_block");
        let brown = state("brown_mushroom");
        let (proto, reference) = sides(&[(3, 75, 7, brown)], &[(3, 74, 7, grass)]);
        // Reference holds the grass below; the port holds it too.
        let (proto, reference) = {
            let mut proto = proto;
            proto.set(3, 74, 7, grass);
            (proto, reference)
        };
        assert!(order_dependent_light_cell(
            &proto, &reference, 0, 0, 3, 75, 7,
            BlockState::AIR, brown
        ));
        // Reverse: vanilla placed it, the port refused.
        assert!(order_dependent_light_cell(
            &proto, &reference, 0, 0, 3, 75, 7,
            brown, BlockState::AIR
        ));
    }

    /// A support difference is a terrain divergence, not the light term.
    #[test]
    fn differing_support_is_not_light() {
        let grass = state("grass_block");
        let sand = state("sand");
        let brown = state("brown_mushroom");
        let (mut proto, reference) = sides(&[(3, 74, 7, grass)], &[(3, 74, 7, sand)]);
        proto.set(3, 75, 7, brown);
        assert!(!order_dependent_light_cell(
            &proto, &reference, 0, 0, 3, 75, 7,
            BlockState::AIR, brown
        ));
    }

    /// A non-solid support fails `mayPlaceOn` (`isSolidRender`), so neither
    /// side could have kept a mushroom there: not the light term.
    #[test]
    fn non_solid_support_is_not_light() {
        let glass = state("glass");
        let brown = state("brown_mushroom");
        let (mut proto, reference) = sides(&[(3, 74, 7, glass)], &[(3, 74, 7, glass)]);
        proto.set(3, 75, 7, brown);
        assert!(!order_dependent_light_cell(
            &proto, &reference, 0, 0, 3, 75, 7,
            BlockState::AIR, brown
        ));
    }

    /// The other side holding a real block (not air) is a placement conflict,
    /// not a `canSurvive` decision.
    #[test]
    fn non_air_other_side_is_not_light() {
        let grass = state("grass_block");
        let brown = state("brown_mushroom");
        let stone = state("stone");
        let (mut proto, reference) = sides(
            &[(3, 74, 7, grass), (3, 75, 7, brown)],
            &[(3, 74, 7, grass), (3, 75, 7, stone)],
        );
        proto.set(3, 75, 7, brown);
        assert!(!order_dependent_light_cell(
            &proto, &reference, 0, 0, 3, 75, 7,
            stone, brown
        ));
    }
}

#[cfg(test)]
mod entity_interaction_tests {
    use super::*;
    use mc_data::block::state_from_name_and_props;

    /// A lower door half in the seed-2 village_desert rect: the jungle door at
    /// (-235, 86, -490) that the reference left open after a villager passed.
    fn door(name: &str, open: &str, powered: &str) -> BlockState {
        state_from_name_and_props(
            name,
            &[
                ("facing", "west"),
                ("half", "lower"),
                ("hinge", "left"),
                ("open", open),
                ("powered", powered),
            ],
        )
        .unwrap()
    }

    /// Reference villager 1.1 blocks from the door column: inside the goal's reach.
    const VILLAGER: [f64; 3] = [-234.5, 86.0, -489.0];
    /// The chunk's other villager, (-228.5, 86, -494.7): out of reach.
    const FAR_VILLAGER: [f64; 3] = [-228.5, 86.0, -494.7];

    /// A villager flips an unpowered door either way: `OpenDoorGoal.start`
    /// opens it and `OpenDoorGoal.stop` closes it.
    /// The reference-open / port-closed pair is the seed-2 cell.
    #[test]
    fn villager_flip_classifies_both_directions() {
        let open = door("jungle_door", "true", "false");
        let closed = door("jungle_door", "false", "false");
        let cell = BlockPos::new(-235, 86, -490);
        assert!(entity_interaction_cell(open, closed, cell, &[VILLAGER]));
        assert!(entity_interaction_cell(closed, open, cell, &[VILLAGER]));
    }

    /// With no villager in reach the flip has no mob explanation and stays a
    /// mismatch.
    #[test]
    fn flip_without_villager_in_reach_is_not_entity() {
        let open = door("jungle_door", "true", "false");
        let closed = door("jungle_door", "false", "false");
        let cell = BlockPos::new(-235, 86, -490);
        assert!(!entity_interaction_cell(open, closed, cell, &[FAR_VILLAGER]));
        assert!(!entity_interaction_cell(open, closed, cell, &[]));
    }

    /// `powered=true` means redstone drives `open` (`DoorBlock.neighborChanged`,
    /// ), so a villager is not the cause.
    #[test]
    fn powered_door_is_not_entity() {
        let open = door("jungle_door", "true", "true");
        let closed = door("jungle_door", "false", "true");
        let cell = BlockPos::new(-235, 86, -490);
        assert!(!entity_interaction_cell(open, closed, cell, &[VILLAGER]));
    }

    /// Only `open` may differ: a facing difference is a placement difference.
    #[test]
    fn other_property_difference_is_not_entity() {
        let open = door("jungle_door", "true", "false");
        let north = state_from_name_and_props(
            "jungle_door",
            &[
                ("facing", "north"),
                ("half", "lower"),
                ("hinge", "left"),
                ("open", "false"),
                ("powered", "false"),
            ],
        )
        .unwrap();
        let cell = BlockPos::new(-235, 86, -490);
        assert!(!entity_interaction_cell(open, north, cell, &[VILLAGER]));
    }

    /// Iron doors cannot be opened by hand (`BlockSetType.IRON`,
    /// ), so no villager flips them.
    #[test]
    fn iron_door_is_not_entity() {
        let open = door("iron_door", "true", "false");
        let closed = door("iron_door", "false", "false");
        let cell = BlockPos::new(-235, 86, -490);
        assert!(!entity_interaction_cell(open, closed, cell, &[VILLAGER]));
    }

    /// `DoorInteractGoal.canUse` reach is `distanceToSqr <= 2.25` from the door
    /// block's corner: 1.5 blocks in, 1.6 out.
    #[test]
    fn reach_is_2_25_squared_from_the_door_corner() {
        let cell = BlockPos::new(0, 86, 0);
        assert!(villager_reaches_door([1.5, 86.0, 0.0], cell));
        assert!(!villager_reaches_door([1.6, 86.0, 0.0], cell));
    }

    /// The cell must be the goal's door half (feet + 1) or its partner
    /// (feet or feet + 2) for a villager standing at feet y.
    #[test]
    fn reach_is_limited_to_the_doors_halves() {
        let v = [0.5, 86.0, 0.5];
        assert!(villager_reaches_door(v, BlockPos::new(0, 86, 0)));
        assert!(villager_reaches_door(v, BlockPos::new(0, 88, 0)));
        assert!(!villager_reaches_door(v, BlockPos::new(0, 85, 0)));
        assert!(!villager_reaches_door(v, BlockPos::new(0, 89, 0)));
    }

    /// A villager is stored in its own position's chunk, so a border door
    /// finds the neighbour's entry through `villagers_around`.
    #[test]
    fn villagers_around_reads_the_neighbour_chunks() {
        let mut load = |pos: ChunkPos| -> Res<Vec<[f64; 3]>> {
            Ok(if pos.x == -14 && pos.z == -31 {
                vec![[-224.5, 86.0, -489.0]]
            } else {
                Vec::new()
            })
        };
        let got = villagers_around(&mut load, -15, -31).unwrap();
        assert_eq!(got, vec![[-224.5, 86.0, -489.0]]);
    }
}

/// `time_dependent_dirt_path_cell` classifies only the `DirtPathBlock` stored
/// tick: reference `dirt` where the port still holds `dirt_path`, with a solid
/// non-gate block above on both sides.
#[cfg(test)]
mod time_dependent_dirt_path_tests {
    use super::*;
    use mc_data::block::state_from_name_and_props;

    fn state(name: &str) -> BlockState {
        state_from_name_and_props(name, &[]).unwrap()
    }

    fn sides(
        port: &[(usize, i32, usize, BlockState)],
        reference: &[(usize, i32, usize, BlockState)],
    ) -> (mc_worldgen::ProtoChunkSections, Chunk) {
        let mut proto = mc_worldgen::ProtoChunkSections::new(0, 128, 0, 0);
        for &(x, y, z, s) in port {
            proto.set(x, y, z, s);
        }
        let mut chunk = Chunk::new(
            ChunkPos { x: 0, z: 0 },
            mc_world::chunk::HeightRange {
                min_y: 0,
                height: 128,
            },
        );
        for &(x, y, z, s) in reference {
            chunk.set_block(BlockPos::new(x as i32, y, z as i32), s);
        }
        (proto, chunk)
    }

    /// The village_plains shape: `dirt_path` with solid oak leaves above on
    /// both sides; vanilla's `updateShape` scheduled the turn-to-dirt tick.
    #[test]
    fn dirt_path_under_solid_block_classifies() {
        let path = state("dirt_path");
        let dirt = state("dirt");
        let leaves = state_from_name_and_props(
            "oak_leaves",
            &[
                ("distance", "1"),
                ("persistent", "false"),
                ("waterlogged", "false"),
            ],
        )
        .unwrap();
        let (proto, reference) = sides(
            &[(5, 75, 9, path), (5, 76, 9, leaves)],
            &[(5, 75, 9, dirt), (5, 76, 9, leaves)],
        );
        assert!(time_dependent_dirt_path_cell(
            &proto, &reference, 0, 0, 5, 75, 9, dirt, path
        ));
    }

    /// A non-solid block above (short grass) lets `dirt_path` survive, so the
    /// tick never fires: not this split.
    #[test]
    fn dirt_path_under_non_solid_block_is_not_this_split() {
        let path = state("dirt_path");
        let dirt = state("dirt");
        let grass = state("short_grass");
        let (proto, reference) = sides(
            &[(5, 75, 9, path), (5, 76, 9, grass)],
            &[(5, 75, 9, dirt), (5, 76, 9, grass)],
        );
        assert!(!time_dependent_dirt_path_cell(
            &proto, &reference, 0, 0, 5, 75, 9, dirt, path
        ));
    }

    /// A fence gate above keeps it surviving even though gates are solid.
    #[test]
    fn dirt_path_under_fence_gate_is_not_this_split() {
        let path = state("dirt_path");
        let dirt = state("dirt");
        let gate = state_from_name_and_props(
            "oak_fence_gate",
            &[
                ("facing", "north"),
                ("in_wall", "false"),
                ("open", "false"),
                ("powered", "false"),
            ],
        )
        .unwrap();
        let (proto, reference) = sides(
            &[(5, 75, 9, path), (5, 76, 9, gate)],
            &[(5, 75, 9, dirt), (5, 76, 9, gate)],
        );
        assert!(!time_dependent_dirt_path_cell(
            &proto, &reference, 0, 0, 5, 75, 9, dirt, path
        ));
    }

    /// The reversed direction is not the tick (the port never turns dirt INTO
    /// dirt_path), and a differing block above is a column difference.
    #[test]
    fn other_directions_and_columns_are_not_this_split() {
        let path = state("dirt_path");
        let dirt = state("dirt");
        let stone = state("stone");
        let (proto, reference) = sides(
            &[(5, 75, 9, dirt), (5, 76, 9, stone)],
            &[(5, 75, 9, path), (5, 76, 9, stone)],
        );
        assert!(!time_dependent_dirt_path_cell(
            &proto, &reference, 0, 0, 5, 75, 9, path, dirt
        ));
        // Differing column: the port keeps air above, the reference stone.
        let (proto2, reference2) = sides(
            &[(5, 75, 9, path), (5, 76, 9, stone)],
            &[(5, 75, 9, dirt), (5, 76, 9, dirt)],
        );
        assert!(!time_dependent_dirt_path_cell(
            &proto2, &reference2, 0, 0, 5, 75, 9, dirt, path
        ));
    }
}

/// The worldgen biome preset a noise-settings id belongs to ("minecraft:nether"
/// → `nether`, "minecraft:end" → `end`, else `overworld`).
fn preset_for_settings(settings: &str) -> &'static str {
    if settings.contains("nether") {
        "nether"
    } else if settings.contains("end") {
        "end"
    } else {
        "overworld"
    }
}

/// `--stage full` through the live generator (`GenDriver`, `chunkgen/driver.rs`):
/// structure starts, references and pieces, the feature scheduler and the leaf
/// ticks all come from the code the server runs. Each rect chunk is read after
/// its neighbourhood is decorated; the leaf relaxation then runs from the ticks
/// the trees recorded (`relax_leaf_distances`).
fn decorate_rect_driver(
    data: std::sync::Arc<mc_worldgen::worldgen_data::WorldgenData>,
    seed: i64,
    rect: [i32; 4],
    level: mc_world::chunk::HeightRange,
    preset: &'static str,
    out: &mut std::collections::HashMap<(i32, i32), mc_worldgen::feature::region::FeatureChunk>,
    old_source: Option<std::sync::Arc<dyn mc_worldgen::old_chunks::OldChunkSource>>,
    order: Option<&[(i32, i32)]>,
) -> u64 {
    use mc_data::math::ChunkPos;
    let [cx0, cz0, cx1, cz1] = rect;
    // The driver's own decoration order (`DecoOrder::ClaimOrWait`, the live server's). The recorded sequence of the
    // reference (`order`) is what the server ran; `--row-major` drops it and the driver asks for chunks row-major.
    let cache = std::sync::Arc::new(mc_worldgen::chunkgen::GenCache::new(seed, false));
    // The live driver with the reference's old world (`--old-world`): the same source the server builds.
    let mut driver = mc_worldgen::chunkgen::GenDriver::new(
        cache,
        preset,
        Some(data),
        level.min_y,
        level.height as i32,
    )
    .with_old_chunks(old_source);
    // The server's own per-piece shape pass: `StructureTemplate.placeInWorld`
    // runs `Block.updateFromNeighbourShapes` over the proto-chunk region
    // through beichen-world's dispatch.
    // `BEICHEN_NO_SHAPE_UPDATER=1`: the driver without the host shape pass (diagnostic).
    if std::env::var("BEICHEN_NO_SHAPE_UPDATER").is_err() {
        driver.set_shape_updater(Some(std::sync::Arc::new(
            beichen_world::worldgen_shape::HostShapeUpdater::new(
                beichen_world::worldgen_shape::preset_dimension(preset),
                seed,
            ),
        )));
    }
    let mut errors = 0u64;
    // The recorded decoration sequence first, one `generate` per recorded chunk: each one decorates that chunk
    // (`run_features`), so the decorations run in the reference's order.
    if let Some(seq) = order {
        for &(cx, cz) in seq {
            let _ = driver.decorate_only(ChunkPos { x: cx, z: cz });
        }
    }
    for cz in cz0..=cz1 {
        for cx in cx0..=cx1 {
            match driver.generate(ChunkPos { x: cx, z: cz }) {
                Ok(generated) => {
                    out.insert((cx, cz), generated.chunk);
                }
                Err(e) => {
                    errors += 1;
                    eprintln!("driver error chunk {cx},{cz}: {e}");
                }
            }
        }
    }
    let mut chunks = FeatureChunks(std::mem::take(out));
    relax_leaf_distances(&mut chunks);
    // The promotion replay (`worldgen_replay`) reads the neighbours of the
    // rect's edge chunks: decorate the one-chunk ring with the same driver,
    // after the relaxation so the rect's own result is unchanged. The ring is
    // only read by the replay and is never compared.
    for cz in (cz0 - 1)..=(cz1 + 1) {
        for cx in (cx0 - 1)..=(cx1 + 1) {
            if (cx0..=cx1).contains(&cx) && (cz0..=cz1).contains(&cz) {
                continue;
            }
            match driver.generate(ChunkPos { x: cx, z: cz }) {
                Ok(generated) => {
                    chunks.0.insert((cx, cz), generated.chunk);
                }
                Err(e) => {
                    errors += 1;
                    eprintln!("driver error ring chunk {cx},{cz}: {e}");
                }
            }
        }
    }
    *out = chunks.0;
    errors
}

#[cfg(test)]
mod horizontal_fluid_tests {
    use super::*;
    use mc_data::block::state_from_name_and_props;

    fn state(name: &str) -> BlockState {
        state_from_name_and_props(name, &[]).unwrap()
    }

    fn water(level: &str) -> BlockState {
        state_from_name_and_props("water", &[("level", level)]).unwrap()
    }

    fn lava(level: &str) -> BlockState {
        state_from_name_and_props("lava", &[("level", level)]).unwrap()
    }

    /// The reference side of the walk, from a cell map (missing cells are air).
    fn lookup(
        cells: std::collections::HashMap<BlockPos, BlockState>,
    ) -> impl FnMut(BlockPos) -> BlockState {
        move |p| cells.get(&p).copied().unwrap_or(BlockState::AIR)
    }

    #[test]
    fn source_and_candidate_basics() {
        assert_eq!(fluid_of(state("water")), Some("minecraft:water"));
        assert_eq!(fluid_of(state("lava")), Some("minecraft:lava"));
        assert_eq!(fluid_of(state("stone")), None);
        assert_eq!(fluid_of(state("cave_air")), None);
        // `level=0` is a source; `level=8` is the falling branch, not a source.
        assert!(is_fluid_source(water("0")));
        assert!(!is_fluid_source(water("8")));
        assert!(!is_fluid_source(water("1")));
        // The candidate predicate mirrors the vertical rule: flowing reference
        // fluid, port air or the same fluid.
        assert!(horizontal_fluid_candidate(water("1"), BlockState::AIR));
        assert!(horizontal_fluid_candidate(water("8"), water("3")));
        assert!(horizontal_fluid_candidate(water("1"), state("cave_air")));
        assert!(!horizontal_fluid_candidate(water("0"), BlockState::AIR));
        assert!(!horizontal_fluid_candidate(water("1"), state("stone")));
        assert!(!horizontal_fluid_candidate(state("stone"), BlockState::AIR));
        // Reach: water 7, overworld lava 3, fast (nether) lava 7.
        assert_eq!(flow_reach(water("1"), "minecraft:overworld"), 7);
        assert_eq!(flow_reach(lava("1"), "minecraft:overworld"), 3);
        assert_eq!(flow_reach(lava("1"), "minecraft:the_nether"), 7);
    }

    /// The stronghold shape: a source the port holds, then a horizontal run the
    /// port never wrote.
    #[test]
    fn horizontal_run_reaches_a_shared_source() {
        let source = BlockPos::new(5, 0, 5);
        let mut cells = std::collections::HashMap::new();
        cells.insert(source, water("0"));
        for step in 1..=4 {
            cells.insert(BlockPos::new(5 + step, 0, 5), water(&step.to_string()));
        }
        let mut get = lookup(cells.clone());
        let mut port = std::collections::HashMap::new();
        port.insert(source, water("0"));
        let candidate = BlockPos::new(9, 0, 5);
        assert!(flows_to_shared_source(
            &mut get,
            &port,
            candidate,
            cells[&candidate],
            7
        ));
    }

    /// Without the source on the port's side the cell is a generation
    /// difference, not a spread.
    #[test]
    fn no_shared_source_does_not_classify() {
        let source = BlockPos::new(5, 0, 5);
        let mut cells = std::collections::HashMap::new();
        cells.insert(source, water("0"));
        cells.insert(BlockPos::new(6, 0, 5), water("1"));
        let mut get = lookup(cells.clone());
        let port: std::collections::HashMap<BlockPos, BlockState> =
            std::collections::HashMap::new();
        let candidate = BlockPos::new(6, 0, 5);
        assert!(!flows_to_shared_source(
            &mut get,
            &port,
            candidate,
            cells[&candidate],
            7
        ));
    }

    /// One step past the flow reach: the level would have passed 0.
    #[test]
    fn beyond_the_flow_reach_does_not_classify() {
        let source = BlockPos::new(0, 0, 5);
        let mut cells = std::collections::HashMap::new();
        cells.insert(source, water("0"));
        for step in 1..=8 {
            cells.insert(BlockPos::new(step, 0, 5), water(&step.to_string()));
        }
        let mut get = lookup(cells.clone());
        let mut port = std::collections::HashMap::new();
        port.insert(source, water("0"));
        let near = BlockPos::new(7, 0, 5);
        let far = BlockPos::new(8, 0, 5);
        assert!(flows_to_shared_source(&mut get, &port, near, cells[&near], 7));
        assert!(!flows_to_shared_source(&mut get, &port, far, cells[&far], 7));
    }

    /// A fall is free: the `level=8` column hangs below the source and the run
    /// spreads at the foot of the drop.
    #[test]
    fn falls_are_free_and_horizontal_steps_are_not() {
        let source = BlockPos::new(5, 4, 5);
        let mut cells = std::collections::HashMap::new();
        cells.insert(source, water("0"));
        for y in 0..4 {
            cells.insert(BlockPos::new(5, y, 5), water("8"));
        }
        for step in 1..=7 {
            cells.insert(BlockPos::new(5 + step, 0, 5), water(&step.to_string()));
        }
        let mut get = lookup(cells.clone());
        let mut port = std::collections::HashMap::new();
        port.insert(source, water("0"));
        let foot = BlockPos::new(5, 0, 5);
        let last = BlockPos::new(12, 0, 5);
        assert!(flows_to_shared_source(&mut get, &port, foot, cells[&foot], 7));
        assert!(flows_to_shared_source(&mut get, &port, last, cells[&last], 7));
    }

    /// A lava source does not own a water run and vice versa.
    #[test]
    fn fluids_do_not_mix() {
        let source = BlockPos::new(5, 0, 5);
        let mut cells = std::collections::HashMap::new();
        cells.insert(source, lava("0"));
        cells.insert(BlockPos::new(6, 0, 5), lava("1"));
        let mut get = lookup(cells.clone());
        let mut port = std::collections::HashMap::new();
        port.insert(source, lava("0"));
        let cell = BlockPos::new(6, 0, 5);
        assert!(flows_to_shared_source(&mut get, &port, cell, cells[&cell], 3));
        // The same run read as a water cell does not classify.
        assert!(!flows_to_shared_source(&mut get, &port, cell, water("1"), 7));
    }
}
