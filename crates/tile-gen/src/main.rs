//! `beichen-tile-gen` — native seed-on-demand 8×8-chunk `.bcarena` tile generator
//! for BeichenMC 3D Replays.
//!
//! Uses the exact same `mc-worldgen` + `HostShapeUpdater` pipeline as `beichenmc`,
//! producing bit-exact vanilla Overworld / Nether / End terrain tiles on demand
//! with zero Mojang assets ever shipped to browser clients.
//!
//! Modes:
//! - `beichen-tile-gen tile --seed <i64> --dim <0|1|2> --rx <i32> --rz <i32> --out <path>`
//! - `beichen-tile-gen worker` (long-lived JSON-lines stdin/stdout worker keeping
//!   `mc-data`, `mc-worldgen`, and recent `(seed, dim)` `GenCache`s hot in RAM)

use std::collections::VecDeque;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use beichen_replay::{ArenaChunk, ArenaSection, ArenaSnapshot, SECTION_VOXELS, dimension};
use beichen_world::worldgen_shape::HostShapeUpdater;
use mc_data::block::BlockState;
use mc_data::math::ChunkPos;
use mc_worldgen::chunkgen::{DecoOrder, GenCache, GenDriver};
use mc_worldgen::feature::region::FeatureChunk;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

const TILE_SHIFT: i32 = 3; // 8x8 chunks per region tile
const TILE_DIM: i32 = 1 << TILE_SHIFT;
const DEFAULT_MAX_CACHED_WORLDS: usize = 4;
const CACHE_BUDGET_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Copy)]
struct DimSpec {
    dim: u8,
    preset: &'static str,
    dim_id: &'static str,
    min_y: i32,
    height: i32,
}

fn dim_spec(dim: u8) -> DimSpec {
    match dimension::clamp(dim) {
        dimension::NETHER => DimSpec {
            dim: dimension::NETHER,
            preset: "nether",
            dim_id: "minecraft:the_nether",
            min_y: 0,
            height: 256,
        },
        dimension::END => DimSpec {
            dim: dimension::END,
            preset: "end",
            dim_id: "minecraft:the_end",
            min_y: 0,
            height: 256,
        },
        _ => DimSpec {
            dim: dimension::OVERWORLD,
            preset: "overworld",
            dim_id: "minecraft:overworld",
            min_y: -64,
            height: 384,
        },
    }
}

#[inline]
fn canonicalize_voxel(raw: u16) -> u16 {
    let Some(st) = BlockState::from_id(raw) else {
        return raw;
    };
    let blk = st.block();
    if beichen_world::state::is_replay_visual_invariant_block(blk) && !st.physics().waterlogged {
        blk.default_state().0
    } else {
        raw
    }
}

fn proto_to_arena_chunk(dim: u8, pos: ChunkPos, proto: &FeatureChunk) -> Option<ArenaChunk> {
    let min_sy = proto.sections.min_y >> 4;
    let sec_count = (proto.sections.height as usize) / 16;

    let mut biomes_4x4 = [0u16; 16];
    let mut biome_found = false;
    let mut sections = Vec::with_capacity(sec_count);

    for i in 0..sec_count {
        let states = proto.sections.section(i);
        if states.iter().all(|&s| s == 0) {
            continue;
        }
        let mut vox = [0u16; SECTION_VOXELS];
        for (dst, &src) in vox.iter_mut().zip(states.iter()) {
            *dst = canonicalize_voxel(src);
        }
        let sy = (min_sy + i as i32).clamp(i8::MIN as i32, i8::MAX as i32) as i8;
        if let Some(sec) = ArenaSection::from_voxels(sy, &vox) {
            sections.push(sec);
        }
        // Track highest non-air section's biomes (overwritten as i increases).
        let bsrc = proto.sections.biome_section(i);
        for bz in 0..4usize {
            for bx in 0..4usize {
                biomes_4x4[bz * 4 + bx] = bsrc[(bz << 2) | bx];
            }
        }
        biome_found = true;
    }

    if !biome_found && sec_count > 0 {
        let bsrc = proto.sections.biome_section(0);
        for bz in 0..4usize {
            for bx in 0..4usize {
                biomes_4x4[bz * 4 + bx] = bsrc[(bz << 2) | bx];
            }
        }
    }

    if sections.is_empty() {
        return None;
    }

    Some(ArenaChunk {
        dim,
        cx: pos.x,
        cz: pos.z,
        biomes_4x4,
        sections,
    })
}

fn build_driver(cache: &Arc<GenCache>, spec: DimSpec, seed: i64) -> GenDriver {
    let mut driver = GenDriver::new(cache.clone(), spec.preset, None, spec.min_y, spec.height);
    driver.set_shape_updater(Some(Arc::new(HostShapeUpdater::new(spec.dim_id, seed))));
    driver
}

fn generate_tile_snapshot(
    cache: &Arc<GenCache>,
    seed: i64,
    dim: u8,
    rx: i32,
    rz: i32,
) -> Result<ArenaSnapshot> {
    let spec = dim_spec(dim);
    let min_cx = rx << TILE_SHIFT;
    let min_cz = rz << TILE_SHIFT;
    let max_cx = min_cx + TILE_DIM - 1;
    let max_cz = min_cz + TILE_DIM - 1;

    let mut coords = Vec::with_capacity((TILE_DIM * TILE_DIM) as usize);
    for cz in min_cz..=max_cz {
        for cx in min_cx..=max_cx {
            coords.push(ChunkPos::new(cx, cz));
        }
    }

    let results: Vec<Result<Option<ArenaChunk>, String>> = coords
        .into_par_iter()
        .map_init(
            || build_driver(cache, spec, seed),
            |driver, pos| {
                driver
                    .generate_with(pos, |proto, _, _| proto_to_arena_chunk(spec.dim, pos, proto))
                    .map(|(chunk_opt, _)| chunk_opt)
            },
        )
        .collect();

    let mut chunks = Vec::with_capacity((TILE_DIM * TILE_DIM) as usize);
    for res in results {
        match res {
            Ok(Some(ch)) => chunks.push(ch),
            Ok(None) => {}
            Err(err) => bail!("chunk generation failed: {err}"),
        }
    }
    chunks.sort_unstable_by_key(|c| (c.dim, c.cx, c.cz));

    // Trim cold cache cores so resident RAM stays bounded across requests.
    cache.maintain(CACHE_BUDGET_BYTES, Some(std::time::Duration::from_millis(20)));

    Ok(ArenaSnapshot {
        mc_data_version: mc_world::DATA_VERSION as u32,
        origin_x: 0,
        origin_z: 0,
        min_cx,
        max_cx,
        min_cz,
        max_cz,
        chunks,
    })
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

struct CachePool {
    max_worlds: usize,
    order: VecDeque<(i64, u8)>,
    map: FxHashMap<(i64, u8), Arc<GenCache>>,
}

impl CachePool {
    fn new(max_worlds: usize) -> Self {
        Self {
            max_worlds: max_worlds.max(1),
            order: VecDeque::new(),
            map: FxHashMap::default(),
        }
    }

    fn get_or_create(&mut self, seed: i64, dim: u8) -> Arc<GenCache> {
        let key = (seed, dimension::clamp(dim));
        if let Some(c) = self.map.get(&key) {
            return Arc::clone(c);
        }
        while self.order.len() >= self.max_worlds {
            if let Some(old_key) = self.order.pop_front() {
                self.map.remove(&old_key);
            }
        }
        let cache = Arc::new(GenCache::new_with(seed, false, DecoOrder::ClaimOrWait));
        self.order.push_back(key);
        self.map.insert(key, Arc::clone(&cache));
        cache
    }
}

#[derive(Deserialize)]
struct WorkerReq {
    seed: i64,
    dim: u8,
    rx: i32,
    rz: i32,
    out: String,
}

#[derive(Serialize)]
struct WorkerResp {
    ok: bool,
    chunks: usize,
    bytes: usize,
    ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn init_assets(data_dir: Option<&Path>) -> Result<()> {
    match data_dir {
        Some(dir) => mc_data::init(dir).map_err(|e| anyhow::anyhow!("mc_data::init: {e}"))?,
        None => mc_data::init_from_env().map_err(|e| anyhow::anyhow!("mc_data::init_from_env: {e}"))?,
    }
    mc_worldgen::init().map_err(|e| anyhow::anyhow!("mc_worldgen::init: {e}"))?;
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help") {
        eprintln!(
            "Usage:\n  \
             beichen-tile-gen tile --seed <i64> --dim <0|1|2> --rx <i32> --rz <i32> --out <path> [--data-dir <dir>] [--threads <n>]\n  \
             beichen-tile-gen worker [--data-dir <dir>] [--threads <n>] [--max-cached-worlds <n>]"
        );
        return Ok(());
    }

    let mode = args[0].as_str();
    let mut seed: Option<i64> = None;
    let mut dim: u8 = 0;
    let mut rx: i32 = 0;
    let mut rz: i32 = 0;
    let mut out: Option<PathBuf> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut threads: Option<usize> = None;
    let mut max_cached_worlds: usize = DEFAULT_MAX_CACHED_WORLDS;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(args.get(i).context("--seed requires value")?.parse()?);
            }
            "--dim" => {
                i += 1;
                dim = args.get(i).context("--dim requires value")?.parse()?;
            }
            "--rx" => {
                i += 1;
                rx = args.get(i).context("--rx requires value")?.parse()?;
            }
            "--rz" => {
                i += 1;
                rz = args.get(i).context("--rz requires value")?.parse()?;
            }
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(args.get(i).context("--out requires value")?));
            }
            "--data-dir" => {
                i += 1;
                data_dir = Some(PathBuf::from(args.get(i).context("--data-dir requires value")?));
            }
            "--threads" => {
                i += 1;
                threads = Some(args.get(i).context("--threads requires value")?.parse()?);
            }
            "--max-cached-worlds" => {
                i += 1;
                max_cached_worlds = args.get(i).context("--max-cached-worlds requires value")?.parse()?;
            }
            other => bail!("unknown argument: {other}"),
        }
        i += 1;
    }

    if let Some(n) = threads
        && n > 0
    {
        let _ = rayon::ThreadPoolBuilder::new().num_threads(n).build_global();
    }

    init_assets(data_dir.as_deref())?;

    match mode {
        "tile" => {
            let seed = seed.context("--seed is required for `tile` mode")?;
            let out = out.context("--out is required for `tile` mode")?;
            let t0 = Instant::now();
            let cache = Arc::new(GenCache::new_with(seed, false, DecoOrder::ClaimOrWait));
            let snap = generate_tile_snapshot(&cache, seed, dim, rx, rz)?;
            let gz = snap.encode_gzip()?;
            let n_chunks = snap.chunks.len();
            if out.as_os_str() == "-" {
                io::stdout().write_all(&gz)?;
                io::stdout().flush()?;
            } else {
                write_atomic(&out, &gz)?;
                let resp = WorkerResp {
                    ok: true,
                    chunks: n_chunks,
                    bytes: gz.len(),
                    ms: t0.elapsed().as_millis() as u64,
                    error: None,
                };
                println!("{}", serde_json::to_string(&resp)?);
            }
        }
        "worker" => {
            let mut pool = CachePool::new(max_cached_worlds);
            let stdin = io::stdin();
            let mut stdout = io::stdout();
            writeln!(stdout, r#"{{"ready":true}}"#)?;
            stdout.flush()?;

            for line in stdin.lock().lines() {
                let line = line?;
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let t0 = Instant::now();
                let resp = match serde_json::from_str::<WorkerReq>(trimmed) {
                    Ok(req) => {
                        let cache = pool.get_or_create(req.seed, req.dim);
                        match generate_tile_snapshot(&cache, req.seed, req.dim, req.rx, req.rz)
                            .and_then(|snap| {
                                let n = snap.chunks.len();
                                let gz = snap.encode_gzip()?;
                                write_atomic(Path::new(&req.out), &gz)?;
                                Ok((n, gz.len()))
                            }) {
                            Ok((chunks, bytes)) => WorkerResp {
                                ok: true,
                                chunks,
                                bytes,
                                ms: t0.elapsed().as_millis() as u64,
                                error: None,
                            },
                            Err(err) => WorkerResp {
                                ok: false,
                                chunks: 0,
                                bytes: 0,
                                ms: t0.elapsed().as_millis() as u64,
                                error: Some(err.to_string()),
                            },
                        }
                    }
                    Err(err) => WorkerResp {
                        ok: false,
                        chunks: 0,
                        bytes: 0,
                        ms: 0,
                        error: Some(format!("bad request json: {err}")),
                    },
                };
                writeln!(stdout, "{}", serde_json::to_string(&resp)?)?;
                stdout.flush()?;
            }
        }
        other => bail!("unknown subcommand `{other}` (expected `tile` or `worker`)"),
    }

    Ok(())
}
