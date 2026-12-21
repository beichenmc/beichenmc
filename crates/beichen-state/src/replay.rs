//! Native 3D replay state, incremental live-world capture, arena snapshot
//! encoding, and background writer thread decoupled from HTTP transport via
//! [`ReplayUploader`].

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use beichen_net::config::ReplayServerConfig;
use beichen_replay::{
    ArenaChunk, ArenaSection, ArenaSnapshot, BlockDelta, MatchRecorder, PoseSample, ReplayFile,
    ReplayMarker, ReplayRegion, SECTION_VOXELS, coalesce_block_deltas, dimension,
};
use beichen_world::snapshot::RegionSnapshot;
use beichen_world::worldgen_shape::HostShapeUpdater;
use crossbeam_channel::{Sender, bounded};
use mc_data::block::BlockState;
use mc_data::math::ChunkPos;
use mc_world::section::Section;
use mc_worldgen::chunkgen::{DecoOrder, GenCache, GenDriver};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::level::LevelId;

pub mod actions;
pub mod fidelity;
pub use fidelity::FidelityState;
pub mod terrain;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecordingProfile {
    Compact,
    Standard,
    Competitive,
    Cinematic,
}

impl RecordingProfile {
    fn configured(cfg: &ReplayServerConfig) -> Option<Self> {
        if !std::env::var("BEICHEN_REPLAY_FORMAT").map_or(cfg.format == 8, |v| v == "8") {
            return None;
        }
        let profile = std::env::var("BEICHEN_REPLAY_PROFILE").ok();
        Some(match profile.as_deref().or(cfg.profile.as_deref()) {
            Some("compact") => Self::Compact,
            Some("competitive") => Self::Competitive,
            Some("cinematic") => Self::Cinematic,
            _ => Self::Standard,
        })
    }
}

/// Cap mobs sampled per PvE run per 10 Hz tick.
pub const MAX_MOBS_PER_TICK_PVE: usize = 96;
/// Cap mobs sampled per arena match per 10 Hz tick.
pub const MAX_MOBS_PER_TICK_MATCH: usize = 48;
/// Cap mobs sampled per UHC match per 5 Hz tick.
pub const MAX_MOBS_PER_TICK_UHC: usize = 32;
/// Hard cap on incrementally captured chunks for a single live-world UHC match
/// (v7 bit-packing + buried solid-section collapse + tile streaming make 8k chunks lightweight).
pub const MAX_LIVE_CHUNKS: usize = 8_192;
/// Chunk radius around each alive participant captured incrementally (5×5 chunks).
pub const LIVE_CAPTURE_RADIUS: i32 = 2;
/// Overworld chunk radius around `(0, 0)` pre-captured at UHC match start.
pub const MEETUP_PRECAPTURE_RADIUS: i32 = 6;
pub const UHC_CALM_POSE_STRIDE: u32 = 5;
pub const UHC_COMBAT_BURST_TICKS: u32 = 100;
pub const UHC_ENEMY_BURST_DIST_SQ: f64 = 36.0 * 36.0;
/// Overworld UHC mob proximity radius (16 blocks = 1 chunk) to skip distant cave/surface mobs.
pub const UHC_MOB_NEAR_OVERWORLD_DIST_SQ: f64 = 16.0 * 16.0;
/// Nether/End UHC mob proximity radius (28 blocks) so Blaze/Ghast snipes & Bastion mobs stay visible.
pub const UHC_MOB_NEAR_DIST_SQ: f64 = 28.0 * 28.0;
pub const UHC_PROJ_NEAR_DIST_SQ: f64 = 48.0 * 48.0;
pub const KILLER_WINDOW_TICKS: u64 = 200;

/// HTTP transport abstraction for uploading `.bcarena` / `.bcreplay` bundles,
/// keeping `minreq` / `rustls` completely out of `beichen-state`.
pub trait ReplayUploader: Send + Sync {
    fn head_exists(&self, url: &str, secret: &str, timeout_secs: u64) -> bool;
    fn post_bytes(
        &self,
        url: &str,
        secret: &str,
        timeout_secs: u64,
        body: Vec<u8>,
    ) -> Result<u16, String>;
    fn post_empty(&self, url: &str, secret: &str, timeout_secs: u64) -> Result<u16, String>;
}

/// One resident chunk captured incrementally via O(1) `Arc<Section>` cloning.
pub struct CapturedLiveChunk {
    pub dim: u8,
    pub cx: i32,
    pub cz: i32,
    pub min_y: i32,
    pub captured_at_tick: u32,
    pub sections: Vec<Option<Arc<Section>>>,
}

/// Incremental live-world visited-chunk store for multi-dimension UHC matches.
#[derive(Default)]
pub struct LiveWorldCapture {
    pub terrain: terrain::TerrainCapture,
    pub chunks: FxHashMap<(u8, i32, i32), CapturedLiveChunk>,
    pub last_player_chunk: FxHashMap<[u8; 16], (u8, i32, i32)>,
    pub overflowed: bool,
}

impl LiveWorldCapture {
    /// Capture resident chunks within `radius` around `(center_cx, center_cz)` and
    /// return the newly captured `(cx, cz)` coordinates so the caller can register
    /// them on the level's live `BlockDeltaSink`.
    #[allow(clippy::too_many_arguments)]
    pub fn capture_radius(
        &mut self,
        world: &beichen_world::state::World,
        dim: u8,
        center_cx: i32,
        center_cz: i32,
        radius: i32,
        min_cx: i32,
        max_cx: i32,
        min_cz: i32,
        max_cz: i32,
        rel_tick: u32,
    ) -> Vec<(i32, i32)> {
        let mut newly_captured = Vec::new();
        if self.chunks.len() >= self.terrain.chunk_limit(dim) {
            self.overflowed = true;
            return newly_captured;
        }
        let x0 = (center_cx - radius).max(min_cx);
        let x1 = (center_cx + radius).min(max_cx);
        let z0 = (center_cz - radius).max(min_cz);
        let z1 = (center_cz + radius).min(max_cz);
        for cz in z0..=z1 {
            for cx in x0..=x1 {
                let key = (dim, cx, cz);
                if self.chunks.contains_key(&key) {
                    continue;
                }
                if self.chunks.len() >= self.terrain.chunk_limit(dim) {
                    if !self.overflowed {
                        self.overflowed = true;
                        tracing::warn!(
                            cap = MAX_LIVE_CHUNKS,
                            "live-world 3D replay chunk cap reached; keeping captured chunks"
                        );
                    }
                    return newly_captured;
                }
                let Some(lc) = world.chunks.get(&ChunkPos::new(cx, cz)) else {
                    continue;
                };
                self.terrain.entities(key, &lc.chunk.block_entities);
                self.chunks.insert(
                    key,
                    CapturedLiveChunk {
                        dim,
                        cx,
                        cz,
                        min_y: world.range.min_y,
                        captured_at_tick: rel_tick,
                        sections: lc.chunk.sections.clone(),
                    },
                );
                newly_captured.push((cx, cz));
            }
        }
        newly_captured
    }

    /// Capture one specific resident chunk `(cx, cz)` if present and not yet captured.
    pub fn capture_single(
        &mut self,
        world: &beichen_world::state::World,
        dim: u8,
        cx: i32,
        cz: i32,
        rel_tick: u32,
    ) -> bool {
        let key = (dim, cx, cz);
        if self.chunks.contains_key(&key) || self.chunks.len() >= self.terrain.chunk_limit(dim) {
            return false;
        }
        let Some(lc) = world.chunks.get(&ChunkPos::new(cx, cz)) else {
            return false;
        };
        self.terrain.entities(key, &lc.chunk.block_entities);
        self.chunks.insert(
            key,
            CapturedLiveChunk {
                dim,
                cx,
                cz,
                min_y: world.range.min_y,
                captured_at_tick: rel_tick,
                sections: lc.chunk.sections.clone(),
            },
        );
        true
    }
}

/// Source used by the background writer thread to produce `.bcarena`.
pub enum ArenaBuildSource {
    Snapshot {
        snapshot_id: u64,
        snapshot: Arc<RegionSnapshot>,
    },
    LiveWorld {
        mc_data_version: u32,
        capture: LiveWorldCapture,
    },
    /// Seed-only nuclear mode: no `.bcarena` is stored or uploaded (0 KB!).
    /// Client/server streams 8×8 chunks on demand from `seeds`, while any
    /// pre-match edits captured in `pre_match_capture` (e.g. `(0, 0)` water
    /// fill) are diffed off-thread against `mc-worldgen` into `tick = 0` deltas.
    SeedOnly {
        seeds: [i64; 3],
        pre_match_capture: LiveWorldCapture,
    },
}

/// One level tracked by an active replay.
#[derive(Clone, Copy)]
pub struct ReplayLevelBinding {
    pub level_id: LevelId,
    pub dim: u8,
    pub sink_id: u64,
    pub region: ReplayRegion,
}

/// One active 3D replay.
pub struct ActiveRunReplay {
    pub v8: bool,
    pub profile: RecordingProfile,
    pub fidelity: FidelityState,
    pub live: Option<Box<dyn std::any::Any + Send + Sync>>,
    pub levels: Vec<ReplayLevelBinding>,
    pub arena_source: ArenaBuildSource,
    pub participants: FxHashSet<[u8; 16]>,
    pub participant_team: FxHashMap<[u8; 16], String>,
    pub combat_until_tick: FxHashMap<[u8; 16], u32>,
    pub last_player_dim: FxHashMap<[u8; 16], u8>,
    pub track_border: bool,
    pub adaptive_poses: bool,
    pub proximity_filter_entities: bool,
    pub mob_sample_stride: u32,
    pub max_mobs_per_tick: usize,
    pub recorder: MatchRecorder,
}

impl ActiveRunReplay {
    #[inline]
    pub fn dim_for_level(&self, level_id: LevelId) -> Option<u8> {
        self.levels.iter().find(|l| l.level_id == level_id).map(|l| l.dim)
    }
}

pub struct WriteRunJob {
    pub v8: bool,
    pub journal: Option<beichen_replay::recorder::JournalSeal>,
    pub out_dir: PathBuf,
    pub upload_url: Option<String>,
    pub upload_secret: Option<String>,
    pub uploader: Option<Arc<dyn ReplayUploader>>,
    pub arena_source: ArenaBuildSource,
    pub replay: ReplayFile,
}

pub struct DeleteRunJob {
    pub out_dir: PathBuf,
    pub upload_url: Option<String>,
    pub upload_secret: Option<String>,
    pub uploader: Option<Arc<dyn ReplayUploader>>,
    pub mode: String,
    pub run_id: String,
}

pub enum WriterJob {
    Write(WriteRunJob),
    Delete(DeleteRunJob),
}

/// Server-owned multi-slot 3D replay state.
pub struct ServerReplayState {
    pub enabled: bool,
    pub profile: Option<RecordingProfile>,
    pub live_destination: Option<(String, String)>,
    pub out_dir: PathBuf,
    pub upload_url: Option<String>,
    pub upload_secret: Option<String>,
    pub uploader: Option<Arc<dyn ReplayUploader>>,
    pub next_sink_id: u64,
    pub runs: FxHashMap<String, ActiveRunReplay>,
    pub writer_tx: Option<Sender<WriterJob>>,
    pub last_written: Arc<Mutex<Option<PathBuf>>>,
}

impl ServerReplayState {
    pub fn from_config(cfg: &ReplayServerConfig) -> Self {
        let dir = std::env::var("BEICHEN_REPLAY_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| cfg.dir.clone());
        let upload_url = std::env::var("BEICHEN_REPLAY_UPLOAD_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| cfg.upload_url.clone().filter(|s| !s.trim().is_empty()));
        let upload_secret = std::env::var("BEICHEN_REPLAY_SECRET")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| cfg.upload_secret.clone().filter(|s| !s.trim().is_empty()));
        let live_url = std::env::var("BEICHEN_REPLAY_LIVE_URL").ok().or_else(|| cfg.live_url.clone());
        let live_destination = live_url.and_then(|url| {
            let secret = std::env::var("BEICHEN_REPLAY_LIVE_SECRET").ok().or_else(|| {
                let path = cfg.live_secret_file.as_deref()?;
                std::fs::read_to_string(path).map(|s| s.trim().to_owned())
                    .inspect_err(|e| tracing::warn!(%e, "live replay secret unavailable; publishing disabled")).ok()
            })?;
            Some((url, secret))
        });
        Self {
            enabled: cfg.enabled,
            profile: RecordingProfile::configured(cfg),
            live_destination,
            out_dir: dir,
            upload_url,
            upload_secret,
            uploader: None,
            next_sink_id: 1,
            runs: FxHashMap::default(),
            writer_tx: None,
            last_written: Arc::new(Mutex::new(None)),
        }
    }

    pub fn has_active(&self) -> bool {
        !self.runs.is_empty()
    }

    pub fn alloc_sink_id(&mut self) -> u64 {
        let id = self.next_sink_id.max(1);
        self.next_sink_id = id.wrapping_add(1).max(1);
        id
    }

    pub fn ensure_writer(&mut self) -> &Sender<WriterJob> {
        if self.writer_tx.is_none() {
            let (tx, rx) = bounded::<WriterJob>(32);
            let last_written = Arc::clone(&self.last_written);
            let _ = std::thread::Builder::new()
                .name("beichen-replay-writer".into())
                .spawn(move || {
                    let mut arena_cache: FxHashMap<u64, ([u8; 32], Vec<u8>)> = FxHashMap::default();
                    let mut uploaded_arenas: FxHashSet<(String, [u8; 32])> = FxHashSet::default();
                    while let Ok(job) = rx.recv() {
                        match job {
                            WriterJob::Write(write_job) => {
                                if let Err(err) = write_and_upload_run(
                                    write_job,
                                    &mut arena_cache,
                                    &mut uploaded_arenas,
                                    &last_written,
                                ) {
                                    tracing::warn!(error = %err, "3d replay write/upload failed");
                                }
                            }
                            WriterJob::Delete(del_job) => {
                                if let Err(err) = delete_run(del_job) {
                                    tracing::warn!(error = %err, "3d replay delete failed");
                                }
                            }
                        }
                    }
                });
            self.writer_tx = Some(tx);
        }
        self.writer_tx.as_ref().unwrap()
    }
}

pub fn sanitize_run_id(run_id: &str) -> String {
    run_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn parse_delete_request(summary_json: &str) -> Option<String> {
    let trimmed = summary_json.trim();
    if !trimmed.contains("\"delete\"") {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    if val.get("delete").and_then(|v| v.as_bool()) != Some(true) {
        return None;
    }
    let mode = val
        .get("mode")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("pve")
        .to_string();
    Some(mode)
}

pub fn sanitize_mode_slug(mode: &str) -> Option<&str> {
    let trimmed = mode.trim();
    if trimmed.is_empty()
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(trimmed)
}

pub fn effective_upload_base(raw_base: &str, mode: &str) -> String {
    let trimmed = raw_base.trim_end_matches('/');
    if let Some((prefix, last)) = trimmed.rsplit_once('/')
        && last.ends_with("-replay")
        && last.len() > "-replay".len()
        && let Some(slug) = sanitize_mode_slug(mode)
    {
        return format!("{prefix}/{slug}-replay");
    }
    trimmed.to_string()
}

pub fn hex_sha256(sha: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in sha {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Canonicalize visually-invariant non-waterlogged block states (e.g. leaves
/// `distance=1..7`, farmland `moisture=0..7`, crop/fire `age`) to their block's
/// default state so section palettes collapse to a single entry for v7 bit-packing.
#[inline]
fn canonicalize_replay_state(raw: u16) -> u16 {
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

/// If all 4,096 voxels in `vox` are 100% opaque full-cube solid blocks
/// (`solid_render && can_occlude`), return the dominant (most frequent) block
/// state ID so untouched buried sections collapse into a 0-index-byte uniform
/// section. Returns `None` if ANY voxel is air, fluid, transparent, or non-full.
fn buried_solid_dominant_state(vox: &[u16; SECTION_VOXELS]) -> Option<u16> {
    let mut counts: FxHashMap<u16, u16> = FxHashMap::default();
    let mut best_st = 0u16;
    let mut best_cnt = 0u16;
    for &raw in vox.iter() {
        let Some(st) = BlockState::from_id(raw) else {
            return None;
        };
        let phys = st.physics();
        if !phys.solid_render || !phys.can_occlude || phys.is_air {
            return None;
        }
        let e = counts.entry(raw).or_insert(0);
        *e += 1;
        if *e > best_cnt {
            best_cnt = *e;
            best_st = raw;
        }
    }
    if best_cnt > 0 { Some(best_st) } else { None }
}

pub fn build_live_arena(
    mc_data_version: u32,
    capture: &LiveWorldCapture,
    deltas: &[BlockDelta],
) -> ArenaSnapshot {
    build_live_arena_with_poses(mc_data_version, capture, deltas, &[])
}

pub fn build_live_arena_with_poses(
    mc_data_version: u32,
    capture: &LiveWorldCapture,
    deltas: &[BlockDelta],
    poses: &[PoseSample],
) -> ArenaSnapshot {
    let mut deltas_by_chunk: FxHashMap<(u8, i32, i32), Vec<&BlockDelta>> = FxHashMap::default();
    // Sections near any block delta or player pose MUST keep full voxel detail
    // (never buried-collapsed) so caving walls, tunnels, and break targets stay
    // 100% exact.
    let mut visited_sections: FxHashSet<(u8, i32, i8, i32)> = FxHashSet::default();
    for d in deltas {
        let cx = d.x >> 4;
        let cz = d.z >> 4;
        let key = (d.dim, cx, cz);
        if capture.chunks.contains_key(&key) {
            deltas_by_chunk.entry(key).or_default().push(d);
            let sy = ((d.y as i32) >> 4).clamp(i8::MIN as i32, i8::MAX as i32) as i8;
            for dsy in -1i8..=1 {
                if let Some(nsy) = sy.checked_add(dsy) {
                    visited_sections.insert((d.dim, cx, nsy, cz));
                }
            }
        }
    }
    for p in poses {
        let dim = beichen_replay::pose_flags::dim_of(p.flags);
        let cx = (p.x.floor() as i32) >> 4;
        let cz = (p.z.floor() as i32) >> 4;
        let sy = ((p.y.floor() as i32) >> 4).clamp(i8::MIN as i32, i8::MAX as i32) as i8;
        for dz in -1..=1 {
            for dx in -1..=1 {
                for dsy in -1i8..=1 {
                    if let Some(nsy) = sy.checked_add(dsy) {
                        visited_sections.insert((dim, cx + dx, nsy, cz + dz));
                    }
                }
            }
        }
    }

    let mut sorted_keys: Vec<(u8, i32, i32)> = capture.chunks.keys().copied().collect();
    sorted_keys.sort_unstable();

    let mut out_chunks = Vec::with_capacity(sorted_keys.len());
    let mut min_cx = i32::MAX;
    let mut max_cx = i32::MIN;
    let mut min_cz = i32::MAX;
    let mut max_cz = i32::MIN;

    for key in sorted_keys {
        let ch = &capture.chunks[&key];
        let min_sy = ch.min_y >> 4;

        let mut biomes_4x4 = [0u16; 16];
        let biome_sec = ch
            .sections
            .iter()
            .rev()
            .find_map(|s| s.as_ref().filter(|sec| !sec.has_only_air()))
            .or_else(|| ch.sections.iter().find_map(|s| s.as_ref()));
        if let Some(bsec) = biome_sec {
            for bz in 0..4 {
                for bx in 0..4 {
                    biomes_4x4[bz * 4 + bx] = bsec.biomes.get(bx * 4, 0, bz * 4);
                }
            }
        }

        let pre_deltas: Vec<&BlockDelta> = deltas_by_chunk
            .get(&key)
            .map(|list| {
                list.iter()
                    .copied()
                    .filter(|d| d.tick <= ch.captured_at_tick)
                    .collect()
            })
            .unwrap_or_default();

        let mut sec_voxels: FxHashMap<i8, Box<[u16; SECTION_VOXELS]>> = FxHashMap::default();
        for (idx, sec_opt) in ch.sections.iter().enumerate() {
            let Some(sec) = sec_opt.as_ref() else {
                continue;
            };
            if sec.has_only_air() {
                continue;
            }
            let sy = (min_sy + idx as i32).clamp(i8::MIN as i32, i8::MAX as i32) as i8;
            let mut vox = Box::new([0u16; SECTION_VOXELS]);
            for y in 0..16 {
                let y_off = y << 8;
                for z in 0..16 {
                    let yz_off = y_off | (z << 4);
                    for x in 0..16 {
                        vox[yz_off | x] = canonicalize_replay_state(sec.get_block(x, y, z).0);
                    }
                }
            }
            sec_voxels.insert(sy, vox);
        }

        for d in pre_deltas.iter().rev() {
            let sy = ((d.y as i32) >> 4).clamp(i8::MIN as i32, i8::MAX as i32) as i8;
            let lx = (d.x & 15) as usize;
            let ly = ((d.y as i32) & 15) as usize;
            let lz = (d.z & 15) as usize;
            let vox = sec_voxels
                .entry(sy)
                .or_insert_with(|| Box::new([0u16; SECTION_VOXELS]));
            vox[(ly << 8) | (lz << 4) | lx] = d.old_state;
        }

        let mut sy_keys: Vec<i8> = sec_voxels.keys().copied().collect();
        sy_keys.sort_unstable();
        let top_sy = sy_keys.last().copied().unwrap_or(i8::MIN);
        let mut out_secs = Vec::with_capacity(sy_keys.len());
        for sy in sy_keys {
            if let Some(vox) = sec_voxels.get(&sy) {
                // Buried solid-section collapse: if this section is strictly below
                // the topmost non-air section, was never visited by any player or
                // block delta (within ±1 chunk/section), AND all 4,096 blocks are
                // opaque full solids, collapse to a 1-entry uniform section (0 index bytes!).
                if sy < top_sy
                    && !visited_sections.contains(&(ch.dim, ch.cx, sy, ch.cz))
                    && let Some(dom) = buried_solid_dominant_state(vox)
                {
                    out_secs.push(ArenaSection {
                        sy,
                        palette: vec![dom],
                        indices: Vec::new(),
                    });
                    continue;
                }
                if let Some(as_sec) = ArenaSection::from_voxels(sy, vox) {
                    out_secs.push(as_sec);
                }
            }
        }

        if !out_secs.is_empty() {
            if ch.dim == dimension::OVERWORLD || min_cx == i32::MAX {
                min_cx = min_cx.min(ch.cx);
                max_cx = max_cx.max(ch.cx);
                min_cz = min_cz.min(ch.cz);
                max_cz = max_cz.max(ch.cz);
            }
            out_chunks.push(ArenaChunk {
                dim: ch.dim,
                cx: ch.cx,
                cz: ch.cz,
                biomes_4x4,
                sections: out_secs,
            });
        }
    }

    if min_cx > max_cx {
        min_cx = 0;
        max_cx = 0;
        min_cz = 0;
        max_cz = 0;
    }

    ArenaSnapshot {
        mc_data_version,
        origin_x: 0,
        origin_z: 0,
        min_cx,
        max_cx,
        min_cz,
        max_cz,
        chunks: out_chunks,
    }
}

/// Off-thread pre-match diff for seed-only nuclear UHC replays: regenerates only
/// the chunks captured at tick 0 (`pre_match_modified_chunks` + `(0, 0)` safety
/// radius) via `mc-worldgen` and emits `tick = 0` `BlockDelta`s for every voxel
/// that differs from vanilla (e.g. hosta's `(0, 0)` water fill or spawn edits).
pub fn diff_pre_match_capture_against_seed(
    seeds: [i64; 3],
    capture: &LiveWorldCapture,
) -> Vec<BlockDelta> {
    if capture.chunks.is_empty() || !mc_worldgen::is_initialized() {
        return Vec::new();
    }
    let mut by_dim: [Vec<&CapturedLiveChunk>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for ch in capture.chunks.values() {
        let d = dimension::clamp(ch.dim) as usize;
        if seeds.get(d).is_some_and(|&seed| seed != 0) {
            by_dim[d].push(ch);
        }
    }

    let mut all_diffs: Vec<BlockDelta> = Vec::new();
    for (dim_idx, chunks) in by_dim.into_iter().enumerate() {
        if chunks.is_empty() {
            continue;
        }
        let dim = dim_idx as u8;
        let seed = seeds[dim_idx];
        let (preset, dim_id, min_y, height) = match dim {
            dimension::NETHER => ("nether", "minecraft:the_nether", 0i32, 256i32),
            dimension::END => ("end", "minecraft:the_end", 0i32, 256i32),
            _ => ("overworld", "minecraft:overworld", -64i32, 384i32),
        };
        let cache = Arc::new(GenCache::new_with(seed, false, DecoOrder::ClaimOrWait));
        let min_sy = min_y >> 4;
        let sec_count = (height as usize) / 16;

        let per_chunk: Vec<Vec<BlockDelta>> = chunks
            .into_par_iter()
            .map_init(
                || {
                    let mut drv = GenDriver::new(cache.clone(), preset, None, min_y, height);
                    drv.set_shape_updater(Some(Arc::new(HostShapeUpdater::new(dim_id, seed))));
                    drv
                },
                |driver, actual| {
                    let pos = ChunkPos::new(actual.cx, actual.cz);
                    let Ok((diffs, _)) = driver.generate_with(pos, |proto, _, _| {
                        let mut out = Vec::new();
                        let actual_min_sy = actual.min_y >> 4;
                        for i in 0..sec_count {
                            let sy = min_sy + i as i32;
                            let v_states = proto.sections.section(i);
                            let a_idx = sy - actual_min_sy;
                            let a_sec = if a_idx >= 0 && (a_idx as usize) < actual.sections.len() {
                                actual.sections[a_idx as usize].as_deref()
                            } else {
                                None
                            };
                            let v_empty = v_states.iter().all(|&s| s == 0);
                            let a_empty = a_sec.is_none_or(|s| s.has_only_air());
                            if v_empty && a_empty {
                                continue;
                            }
                            let base_x = actual.cx * 16;
                            let base_y = sy * 16;
                            let base_z = actual.cz * 16;
                            for ly in 0..16usize {
                                let wy = (base_y + ly as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                                let y_off = ly << 8;
                                for lz in 0..16usize {
                                    let wz = base_z + lz as i32;
                                    let yz_off = y_off | (lz << 4);
                                    for lx in 0..16usize {
                                        let v_raw = v_states[yz_off | lx];
                                        let a_raw = a_sec
                                            .map(|s| s.get_block(lx, ly, lz).0)
                                            .unwrap_or(0);
                                        if v_raw == a_raw {
                                            continue;
                                        }
                                        let v_can = canonicalize_replay_state(v_raw);
                                        let a_can = canonicalize_replay_state(a_raw);
                                        if v_can != a_can {
                                            out.push(BlockDelta {
                                                tick: 0,
                                                dim,
                                                x: base_x + lx as i32,
                                                y: wy,
                                                z: wz,
                                                old_state: v_can,
                                                new_state: a_can,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        out
                    }) else {
                        return Vec::new();
                    };
                    diffs
                },
            )
            .collect();

        for mut chunk_diffs in per_chunk {
            all_diffs.append(&mut chunk_diffs);
        }
    }
    all_diffs.sort_unstable_by_key(|d| (d.dim, d.x, d.y, d.z));
    all_diffs
}

/// Priority budget reserved for tick-0 pre-match diffs in seed-only replays so
/// long multi-dimension matches can never starve spawn/pre-match world edits to 0.
pub const MAX_TICK0_DIFFS: usize = 262_144;

/// V8 marker row limit enforced by the replay encoder/decoder.
const V8_MARKER_LIMIT: usize = 1_048_576;

/// Merge seed-only tick-0 pre-match diffs with match deltas while keeping the
/// combined delta stream within [`beichen_replay::MAX_DELTAS`].
///
/// Coalesces `match_deltas` first (dropping same-tick cascades and `A -> B -> A`
/// no-ops), guarantees `tick0_diffs` priority reservation up to at least
/// [`MAX_TICK0_DIFFS`] (or more if space remains under `MAX_DELTAS`), and trims
/// only tail `match_deltas` when the combined coalesced total still exceeds
/// `MAX_DELTAS`.
pub fn merge_seed_only_tick0_deltas(
    tick0_diffs: Vec<BlockDelta>,
    match_deltas: Vec<BlockDelta>,
) -> Vec<BlockDelta> {
    merge_seed_only_tick0_deltas_with_dropped(tick0_diffs, match_deltas).0
}

fn merge_seed_only_tick0_deltas_with_dropped(
    mut tick0_diffs: Vec<BlockDelta>,
    mut match_deltas: Vec<BlockDelta>,
) -> (Vec<BlockDelta>, usize) {
    if !match_deltas.windows(2).all(|w| w[0].tick <= w[1].tick) {
        match_deltas.sort_by_key(|d| d.tick);
    }
    let mut match_deltas = coalesce_block_deltas(match_deltas);
    let mut dropped = 0usize;
    if tick0_diffs.is_empty() {
        if match_deltas.len() > beichen_replay::MAX_DELTAS {
            dropped = match_deltas.len() - beichen_replay::MAX_DELTAS;
            match_deltas.truncate(beichen_replay::MAX_DELTAS);
        }
        return (match_deltas, dropped);
    }
    let tick0_cap = beichen_replay::MAX_DELTAS
        .saturating_sub(match_deltas.len())
        .max(MAX_TICK0_DIFFS)
        .min(beichen_replay::MAX_DELTAS);
    if tick0_diffs.len() > tick0_cap {
        tracing::warn!(
            tick0_diffs = tick0_diffs.len(),
            budget = tick0_cap,
            "truncating tick-0 pre-match diffs to MAX_DELTAS budget"
        );
        dropped += tick0_diffs.len() - tick0_cap;
        tick0_diffs.truncate(tick0_cap);
    }
    let match_budget = beichen_replay::MAX_DELTAS.saturating_sub(tick0_diffs.len());
    if match_deltas.len() > match_budget {
        tracing::warn!(
            match_deltas = match_deltas.len(),
            match_budget,
            tick0_diffs = tick0_diffs.len(),
            "trimming tail match deltas to preserve tick-0 pre-match diffs within MAX_DELTAS"
        );
        dropped += match_deltas.len() - match_budget;
        match_deltas.truncate(match_budget);
    }
    tick0_diffs.append(&mut match_deltas);
    (coalesce_block_deltas(tick0_diffs), dropped)
}

fn signal_block_delta_gap(replay: &mut ReplayFile, dropped: usize) {
    let marker = ReplayMarker {
        tick: replay.header.duration_ticks,
        kind: "archive.gap".into(),
        label: format!("truncated {dropped} block deltas"),
    };
    if replay.markers.len() < V8_MARKER_LIMIT {
        replay.markers.push(marker);
    } else if let Some(last) = replay.markers.last_mut() {
        *last = marker;
    }
}

pub fn write_and_upload_run(
    mut job: WriteRunJob,
    arena_cache: &mut FxHashMap<u64, ([u8; 32], Vec<u8>)>,
    uploaded_arenas: &mut FxHashSet<(String, [u8; 32])>,
    last_written: &Arc<Mutex<Option<PathBuf>>>,
) -> anyhow::Result<()> {
    if let Some(journal) = &mut job.journal {
        journal.seal(&job.replay);
    }
    // Ensure multi-level deltas are tick-ordered off-thread, then coalesce
    // same-tick A->B->C block cascades and drop A->B->A transient no-ops
    // before arena rewind, tick-0 merging, and gzip compression. The wire
    // cap is applied only after LiveWorld arena construction so captures still
    // rewind every pre-capture edit in the dropped tail.
    if !job.replay.deltas.windows(2).all(|w| w[0].tick <= w[1].tick) {
        job.replay.deltas.sort_by_key(|d| d.tick);
    }
    job.replay.deltas = coalesce_block_deltas(std::mem::take(&mut job.replay.deltas));

    let mut dropped_deltas = 0usize;
    let arena_bundle: Option<([u8; 32], Vec<u8>, usize)> = match job.arena_source {
        ArenaBuildSource::Snapshot { snapshot_id, snapshot } => {
            let (sha, gz, count) = match arena_cache.get(&snapshot_id) {
                Some((sha, gz)) => (*sha, gz.clone(), snapshot.chunks.len()),
                None => {
                    let arena = snapshot.to_replay_arena();
                    let count = arena.chunks.len();
                    let sha = arena.sha256();
                    let gz = arena.encode_gzip()?;
                    if arena_cache.len() >= 128 {
                        arena_cache.clear();
                    }
                    arena_cache.insert(snapshot_id, (sha, gz.clone()));
                    (sha, gz, count)
                }
            };
            Some((sha, gz, count))
        }
        ArenaBuildSource::LiveWorld { mc_data_version, capture } => {
            let arena = if job.v8 {
                terrain::build_verified(mc_data_version, &capture, &mut job.replay)
            } else {
                build_live_arena_with_poses(mc_data_version, &capture, &job.replay.deltas, &job.replay.poses)
            };
            let count = arena.chunks.len();
            let sha = arena.sha256();
            let gz = arena.encode_gzip()?;
            Some((sha, gz, count))
        }
        ArenaBuildSource::SeedOnly { seeds, pre_match_capture } => {
            let t0 = std::time::Instant::now();
            let pre_chunks = pre_match_capture.chunks.len();
            let tick0_diffs = diff_pre_match_capture_against_seed(seeds, &pre_match_capture);
            let tick0_count = tick0_diffs.len();
            if !tick0_diffs.is_empty() {
                let match_deltas = std::mem::take(&mut job.replay.deltas);
                let (merged, dropped) = merge_seed_only_tick0_deltas_with_dropped(tick0_diffs, match_deltas);
                dropped_deltas += dropped;
                job.replay.deltas = merged;
            }
            tracing::info!(
                pre_chunks,
                tick0_diffs = tick0_count,
                elapsed_ms = t0.elapsed().as_millis() as u64,
                "seed-only 3D replay pre-match tick-0 diff complete (0 KB .bcarena)"
            );
            None
        }
    };

    if job.replay.deltas.len() > beichen_replay::MAX_DELTAS {
        let excess = job.replay.deltas.len() - beichen_replay::MAX_DELTAS;
        tracing::warn!(
            deltas = job.replay.deltas.len(),
            dropped = excess,
            limit = beichen_replay::MAX_DELTAS,
            "truncating combined replay block deltas to MAX_DELTAS budget"
        );
        job.replay.deltas.truncate(beichen_replay::MAX_DELTAS);
        dropped_deltas += excess;
    }
    if dropped_deltas > 0 {
        signal_block_delta_gap(&mut job.replay, dropped_deltas);
    }

    let (arena_sha, arena_bytes, chunk_count) = match &arena_bundle {
        Some((sha, gz, count)) => (*sha, gz.len(), *count),
        None => ([0u8; 32], 0usize, 0usize),
    };
    job.replay.header.arena_sha256 = arena_sha;
    let hex = hex_sha256(&arena_sha);
    let mode = job.replay.header.mode.clone();

    let arenas_dir = job.out_dir.join("arenas");
    let runs_subdir = sanitize_mode_slug(&mode).unwrap_or("pve");
    let runs_dir = job.out_dir.join(runs_subdir);
    std::fs::create_dir_all(&runs_dir)?;

    if let Some((_, ref arena_gz, _)) = arena_bundle {
        std::fs::create_dir_all(&arenas_dir)?;
        let arena_path = arenas_dir.join(format!("{hex}.bcarena"));
        if !arena_path.exists() {
            std::fs::write(&arena_path, arena_gz)?;
        }
    }

    let safe_id = sanitize_run_id(&job.replay.header.round_id);
    let replay_gz = if job.v8 { job.replay.encode_v8()? } else { job.replay.encode_gzip()? };
    let replay_path = runs_dir.join(format!("{safe_id}.bcreplay"));
    let pending = replay_path.with_extension("bcreplay.partial");
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&pending)?;
        file.write_all(&replay_gz)?;
        file.sync_all()?;
    }
    std::fs::rename(pending, &replay_path)?;
    if let Some(journal) = job.journal {
        journal.committed();
    }

    tracing::info!(
        mode = %mode,
        run_id = %safe_id,
        replay_bytes = replay_gz.len(),
        arena_bytes,
        arena_chunks = chunk_count,
        arena_sha = %&hex[..12],
        players = job.replay.header.roster.len(),
        deltas = job.replay.deltas.len(),
        poses = job.replay.poses.len(),
        events = job.replay.events.len(),
        mobs = job.replay.mobs.len(),
        markers = job.replay.markers.len(),
        "saved 3D replay"
    );

    if let Ok(mut guard) = last_written.lock() {
        *guard = Some(replay_path);
    }

    if let (Some(raw_base), Some(uploader)) = (job.upload_url.as_deref(), job.uploader.as_deref()) {
        let base = effective_upload_base(raw_base, &mode);
        let secret = job.upload_secret.as_deref().unwrap_or("");
        let arena_timeout = if mode == "uhc" { 60 } else { 30 };
        let run_timeout = if mode == "uhc" { 45 } else { 20 };

        if let Some((_, arena_gz, _)) = arena_bundle {
            let cache_key = (base.clone(), arena_sha);
            if !uploaded_arenas.contains(&cache_key) {
                let arena_url = format!("{base}/arena/{hex}");
                if uploader.head_exists(&arena_url, secret, 8) {
                    if uploaded_arenas.len() >= 512 {
                        uploaded_arenas.clear();
                    }
                    uploaded_arenas.insert(cache_key);
                } else {
                    match uploader.post_bytes(&arena_url, secret, arena_timeout, arena_gz) {
                        Ok(status) if (200..300).contains(&status) => {
                            if uploaded_arenas.len() >= 512 {
                                uploaded_arenas.clear();
                            }
                            uploaded_arenas.insert(cache_key);
                            tracing::info!(mode = %mode, arena_sha = %&hex[..12], "uploaded .bcarena to replay server");
                        }
                        Ok(status) => {
                            tracing::warn!(
                                mode = %mode,
                                status,
                                arena_sha = %&hex[..12],
                                "failed to upload .bcarena to replay server"
                            );
                        }
                        Err(err) => {
                            tracing::warn!(mode = %mode, error = %err, "error uploading .bcarena to replay server");
                        }
                    }
                }
            }
        }

        let run_url = format!("{base}/upload/{safe_id}");
        match uploader.post_bytes(&run_url, secret, run_timeout, replay_gz) {
            Ok(status) if (200..300).contains(&status) => {
                tracing::info!(mode = %mode, run_id = %safe_id, "uploaded 3D replay to replay server");
            }
            Ok(status) => {
                tracing::warn!(
                    mode = %mode,
                    status,
                    run_id = %safe_id,
                    "replay server rejected 3D replay upload"
                );
            }
            Err(err) => {
                tracing::warn!(mode = %mode, error = %err, run_id = %safe_id, "error uploading 3D replay");
            }
        }
    }

    Ok(())
}

pub fn delete_run(job: DeleteRunJob) -> anyhow::Result<()> {
    let safe_id = sanitize_run_id(&job.run_id);
    if safe_id.is_empty() {
        return Ok(());
    }
    let runs_subdir = sanitize_mode_slug(&job.mode).unwrap_or("pve");
    let replay_path = job.out_dir.join(runs_subdir).join(format!("{safe_id}.bcreplay"));
    match std::fs::remove_file(&replay_path) {
        Ok(()) => {
            tracing::info!(mode = %job.mode, run_id = %safe_id, "deleted local 3D replay");
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            tracing::warn!(mode = %job.mode, run_id = %safe_id, error = %err, "failed to delete local 3D replay");
        }
    }

    if let (Some(raw_base), Some(uploader)) = (job.upload_url.as_deref(), job.uploader.as_deref()) {
        let base = effective_upload_base(raw_base, &job.mode);
        let secret = job.upload_secret.as_deref().unwrap_or("");
        let del_url = format!("{base}/delete/{safe_id}");
        match uploader.post_empty(&del_url, secret, 15) {
            Ok(status) if (200..300).contains(&status) || status == 404 => {
                tracing::info!(mode = %job.mode, run_id = %safe_id, status, "deleted remote 3D replay");
            }
            Ok(status) => {
                tracing::warn!(
                    mode = %job.mode,
                    status,
                    run_id = %safe_id,
                    "replay server rejected 3D replay delete"
                );
            }
            Err(err) => {
                tracing::warn!(mode = %job.mode, error = %err, run_id = %safe_id, "error deleting remote 3D replay");
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod delete_tests {
    use super::*;

    #[test]
    fn parse_delete_request_recognizes_sentinel_and_defaults_mode() {
        assert_eq!(parse_delete_request(r#"{"delete":true}"#), Some("pve".to_string()));
        assert_eq!(
            parse_delete_request(r#"{"delete":true,"mode":"pve"}"#),
            Some("pve".to_string())
        );
        assert_eq!(
            parse_delete_request(r#"{"delete":true,"mode":"meetups"}"#),
            Some("meetups".to_string())
        );
        assert_eq!(parse_delete_request(r#"{"delete":false}"#), None);
        assert_eq!(parse_delete_request(r#"{"discard":true}"#), None);
        assert_eq!(parse_delete_request(r#"{"result":"won"}"#), None);
    }

    #[test]
    fn delete_run_removes_local_replay_file_and_ignores_missing() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-replay-del-test-{}",
            std::process::id()
        ));
        let pve_dir = dir.join("pve");
        std::fs::create_dir_all(&pve_dir).expect("mkdir pve");
        let file = pve_dir.join("pve_fortress_123.bcreplay");
        std::fs::write(&file, b"replay-bytes").expect("write fake replay");
        assert!(file.exists());

        delete_run(DeleteRunJob {
            out_dir: dir.clone(),
            upload_url: None,
            upload_secret: None,
            uploader: None,
            mode: "pve".to_string(),
            run_id: "pve_fortress_123".to_string(),
        })
        .expect("delete existing");
        assert!(!file.exists(), "local .bcreplay file must be deleted");

        // Deleting again when already gone is a clean no-op.
        delete_run(DeleteRunJob {
            out_dir: dir.clone(),
            upload_url: None,
            upload_secret: None,
            uploader: None,
            mode: "pve".to_string(),
            run_id: "pve_fortress_123".to_string(),
        })
        .expect("delete missing is idempotent");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_capture_radius_is_two_chunks() {
        assert_eq!(LIVE_CAPTURE_RADIUS, 2);
    }

    fn mk_delta(tick: u32, dim: u8, x: i32, y: i16, z: i32, old_state: u16, new_state: u16) -> BlockDelta {
        BlockDelta { tick, dim, x, y, z, old_state, new_state }
    }

    #[test]
    fn merge_seed_only_tick0_coalesces_match_deltas_before_budget() {
        // 1,200,000 raw match deltas that collapse to 0 after coalescing (A->B->A
        // transient same-tick no-ops). Previously `MAX_DELTAS.saturating_sub(len)`
        // gave `budget = 0` and wiped 100% of tick-0 diffs.
        let mut raw_match = Vec::with_capacity(1_200_000);
        for i in 0..600_000i32 {
            let tick = (i / 100) as u32 + 1;
            let x = i % 100;
            raw_match.push(mk_delta(tick, 0, x, 64, 0, 1, 2));
            raw_match.push(mk_delta(tick, 0, x, 64, 0, 2, 1));
        }
        let tick0: Vec<BlockDelta> = (0..12_782i32)
            .map(|i| mk_delta(0, 0, i, 63, 0, 1, 9))
            .collect();

        let merged = merge_seed_only_tick0_deltas(tick0, raw_match);
        assert_eq!(merged.len(), 12_782, "all tick-0 diffs must survive");
        assert!(merged.iter().all(|d| d.tick == 0));
    }

    #[test]
    fn merge_seed_only_tick0_preserves_pre_match_diffs_when_coalesced_match_exceeds_cap() {
        // Multi-dimension match whose ALREADY-coalesced deltas exceed MAX_DELTAS.
        // Tick-0 diffs must keep priority reservation while trimming only tail match deltas.
        let match_count = beichen_replay::MAX_DELTAS + 5_000;
        let mut match_deltas = Vec::with_capacity(match_count);
        for i in 0..match_count {
            let tick = (i as u32) + 1;
            match_deltas.push(mk_delta(tick, (i % 3) as u8, i as i32, 64, 0, 1, 2));
        }
        let tick0_count = 10_483usize;
        let tick0: Vec<BlockDelta> = (0..tick0_count as i32)
            .map(|i| mk_delta(0, 0, i, 60, 0, 0, 7))
            .collect();

        let merged = merge_seed_only_tick0_deltas(tick0, match_deltas);
        assert_eq!(merged.len(), beichen_replay::MAX_DELTAS);
        let kept_tick0 = merged.iter().filter(|d| d.tick == 0).count();
        assert_eq!(kept_tick0, tick0_count, "zero tick-0 diffs may be dropped");
        // Chronological order preserved.
        assert!(merged.windows(2).all(|w| w[0].tick <= w[1].tick));
        // Tail match deltas trimmed rather than head match deltas.
        assert_eq!(merged[tick0_count].tick, 1);
    }

    #[test]
    fn merge_seed_only_tick0_sorts_unsorted_multi_level_deltas_before_coalescing() {
        let tick0 = vec![mk_delta(0, 0, 0, 64, 0, 1, 2)];
        let match_deltas = vec![
            mk_delta(10, 1, 5, 70, 5, 1, 3),
            mk_delta(5, 0, 1, 64, 1, 1, 4),
            mk_delta(5, 0, 1, 64, 1, 4, 5),
        ];
        let merged = merge_seed_only_tick0_deltas(tick0, match_deltas);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].tick, 0);
        assert_eq!(merged[1].tick, 5);
        assert_eq!(merged[1].old_state, 1);
        assert_eq!(merged[1].new_state, 5);
        assert_eq!(merged[2].tick, 10);
    }

    #[test]
    fn write_and_upload_run_caps_combined_v8_deltas_to_max_deltas() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-replay-cap-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let count = beichen_replay::MAX_DELTAS + 16;
        let deltas = (0..count)
            .map(|i| mk_delta(1, (i % 2) as u8, (i % 1024) as i32, (64 + ((i / 1024) % 64)) as i16, (i / 65536) as i32, 1, 2))
            .collect();
        // The tail edit at i = MAX_DELTAS lands in chunk (0, 0, 1) at (0, 64, 16)
        // with old_state = 1; the captured section holds its post-edit state (2).
        let mut states = mc_world::PalettedContainer::new(mc_world::ContainerKind::Blocks, 0);
        states.set(0, 0, 0, 2);
        let section = Section {
            non_empty_block_count: 1,
            fluid_count: 0,
            ticking_block_count: 0,
            ticking_fluid_count: 0,
            tickable_palette_mask: u64::MAX,
            states,
            biomes: mc_world::PalettedContainer::new(mc_world::ContainerKind::Biomes, 0),
        };
        let mut capture = LiveWorldCapture::default();
        capture.chunks.insert(
            (0, 0, 1),
            CapturedLiveChunk {
                dim: 0,
                cx: 0,
                cz: 1,
                min_y: 64,
                captured_at_tick: 5,
                sections: vec![Some(Arc::new(section))],
            },
        );
        let replay = ReplayFile {
            header: beichen_replay::ReplayHeader {
                mc_data_version: 0,
                round_id: "cap_test_run".into(),
                mode: "uhc".into(),
                started_at_ms: 1,
                duration_ticks: 20,
                origin_x: 0,
                origin_z: 0,
                half_size: 1024,
                arena_sha256: [0; 32],
                roster: Vec::new(),
                seeds: [0; 3],
            },
            meta_json: "{}".into(),
            embedded_arena: None,
            deltas,
            events: Vec::new(),
            poses: Vec::new(),
            projectiles: Vec::new(),
            mobs: Vec::new(),
            markers: Vec::new(),
            item_meta: Vec::new(),
            inv_deltas: Vec::new(),
            hud_deltas: Vec::new(),
        };
        let mut cache = FxHashMap::default();
        let mut uploaded = FxHashSet::default();
        let last_written = Arc::new(Mutex::new(None));
        let res = write_and_upload_run(
            WriteRunJob {
                v8: true,
                journal: None,
                out_dir: dir.clone(),
                upload_url: None,
                upload_secret: None,
                uploader: None,
                arena_source: ArenaBuildSource::LiveWorld {
                    mc_data_version: 0,
                    capture,
                },
                replay,
            },
            &mut cache,
            &mut uploaded,
            &last_written,
        );
        assert!(
            res.is_ok(),
            "multi-level delta overflow must be truncated to MAX_DELTAS before encode_v8: {res:?}"
        );
        let bytes = std::fs::read(dir.join("uhc").join("cap_test_run.bcreplay"))
            .expect("saved replay");
        let decoded = ReplayFile::decode_raw(&bytes).expect("saved v8 replay decodes");
        assert_eq!(decoded.deltas.len(), beichen_replay::MAX_DELTAS);
        let gap = decoded.markers.iter().find(|m| m.kind == "archive.gap")
            .expect("overflow must emit an archive.gap marker");
        assert_eq!(gap.tick, decoded.header.duration_ticks);
        assert!(decoded.markers.is_sorted_by_key(|m| m.tick));
        let arena_path = dir.join("arenas")
            .join(format!("{}.bcarena", hex_sha256(&decoded.header.arena_sha256)));
        let arena = ArenaSnapshot::decode_gzip(&std::fs::read(&arena_path).expect("saved arena"))
            .expect("saved arena decodes");
        let chunk = arena.chunks.iter().find(|c| c.dim == 0 && c.cx == 0 && c.cz == 1)
            .expect("captured chunk present");
        let voxels = chunk.sections.iter().find(|s| s.sy == 4)
            .expect("rewound section present").to_voxels();
        assert_eq!(voxels[0], 1, "tail edit at capture tick must be rewound out of the initial arena");
        assert_eq!(voxels[2], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
