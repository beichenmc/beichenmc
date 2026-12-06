//! Native 3D replay state, incremental live-world capture, arena snapshot
//! encoding, and background writer thread decoupled from HTTP transport via
//! [`ReplayUploader`].

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use beichen_net::config::ReplayServerConfig;
use beichen_replay::{
    ArenaChunk, ArenaSection, ArenaSnapshot, BlockDelta, MatchRecorder, ReplayFile, ReplayRegion,
    SECTION_VOXELS, dimension,
};
use beichen_world::snapshot::RegionSnapshot;
use crossbeam_channel::{Sender, bounded};
use mc_data::math::ChunkPos;
use mc_world::section::Section;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::level::LevelId;

/// Cap mobs sampled per PvE run per 10 Hz tick.
pub const MAX_MOBS_PER_TICK_PVE: usize = 96;
/// Cap mobs sampled per arena match per 10 Hz tick.
pub const MAX_MOBS_PER_TICK_MATCH: usize = 48;
/// Cap mobs sampled per UHC match per 5 Hz tick.
pub const MAX_MOBS_PER_TICK_UHC: usize = 32;
/// Hard cap on incrementally captured chunks for a single live-world UHC match.
pub const MAX_LIVE_CHUNKS: usize = 3_072;
/// Chunk radius around each alive participant captured incrementally.
pub const LIVE_CAPTURE_RADIUS: i32 = 3;
/// Overworld chunk radius around `(0, 0)` pre-captured at UHC match start.
pub const MEETUP_PRECAPTURE_RADIUS: i32 = 6;
pub const UHC_CALM_POSE_STRIDE: u32 = 5;
pub const UHC_COMBAT_BURST_TICKS: u32 = 100;
pub const UHC_ENEMY_BURST_DIST_SQ: f64 = 36.0 * 36.0;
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
    pub chunks: FxHashMap<(u8, i32, i32), CapturedLiveChunk>,
    pub last_player_chunk: FxHashMap<[u8; 16], (u8, i32, i32)>,
    pub overflowed: bool,
}

impl LiveWorldCapture {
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
    ) {
        if self.chunks.len() >= MAX_LIVE_CHUNKS {
            return;
        }
        let min_y = world.range.min_y;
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
                if self.chunks.len() >= MAX_LIVE_CHUNKS {
                    if !self.overflowed {
                        self.overflowed = true;
                        tracing::warn!(
                            cap = MAX_LIVE_CHUNKS,
                            "live-world 3D replay chunk cap reached; keeping captured chunks"
                        );
                    }
                    return;
                }
                let Some(lc) = world.chunks.get(&ChunkPos::new(cx, cz)) else {
                    continue;
                };
                self.chunks.insert(
                    key,
                    CapturedLiveChunk {
                        dim,
                        cx,
                        cz,
                        min_y,
                        captured_at_tick: rel_tick,
                        sections: lc.chunk.sections.clone(),
                    },
                );
            }
        }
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
        Self {
            enabled: cfg.enabled,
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

pub fn build_live_arena(
    mc_data_version: u32,
    capture: &LiveWorldCapture,
    deltas: &[BlockDelta],
) -> ArenaSnapshot {
    let mut deltas_by_chunk: FxHashMap<(u8, i32, i32), Vec<&BlockDelta>> = FxHashMap::default();
    for d in deltas {
        let key = (d.dim, d.x >> 4, d.z >> 4);
        if capture.chunks.contains_key(&key) {
            deltas_by_chunk.entry(key).or_default().push(d);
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
                    biomes_4x4[bz * 4 + bx] = bsec.biomes.get(bx, 0, bz);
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
                        vox[yz_off | x] = sec.get_block(x, y, z).0;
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
        let mut out_secs = Vec::with_capacity(sy_keys.len());
        for sy in sy_keys {
            if let Some(vox) = sec_voxels.get(&sy)
                && let Some(as_sec) = ArenaSection::from_voxels(sy, vox)
            {
                out_secs.push(as_sec);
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

pub fn write_and_upload_run(
    mut job: WriteRunJob,
    arena_cache: &mut FxHashMap<u64, ([u8; 32], Vec<u8>)>,
    uploaded_arenas: &mut FxHashSet<(String, [u8; 32])>,
    last_written: &Arc<Mutex<Option<PathBuf>>>,
) -> anyhow::Result<()> {
    let (arena_sha, arena_gz, chunk_count) = match job.arena_source {
        ArenaBuildSource::Snapshot { snapshot_id, snapshot } => match arena_cache.get(&snapshot_id) {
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
        },
        ArenaBuildSource::LiveWorld { mc_data_version, capture } => {
            let arena = build_live_arena(mc_data_version, &capture, &job.replay.deltas);
            let count = arena.chunks.len();
            let sha = arena.sha256();
            let gz = arena.encode_gzip()?;
            (sha, gz, count)
        }
    };

    job.replay.header.arena_sha256 = arena_sha;
    let hex = hex_sha256(&arena_sha);
    let mode = job.replay.header.mode.clone();

    let arenas_dir = job.out_dir.join("arenas");
    let runs_subdir = sanitize_mode_slug(&mode).unwrap_or("pve");
    let runs_dir = job.out_dir.join(runs_subdir);
    std::fs::create_dir_all(&arenas_dir)?;
    std::fs::create_dir_all(&runs_dir)?;

    let arena_path = arenas_dir.join(format!("{hex}.bcarena"));
    if !arena_path.exists() {
        std::fs::write(&arena_path, &arena_gz)?;
    }

    let safe_id = sanitize_run_id(&job.replay.header.round_id);
    let replay_gz = job.replay.encode_gzip()?;
    let replay_path = runs_dir.join(format!("{safe_id}.bcreplay"));
    std::fs::write(&replay_path, &replay_gz)?;

    tracing::info!(
        mode = %mode,
        run_id = %safe_id,
        replay_bytes = replay_gz.len(),
        arena_bytes = arena_gz.len(),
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
        let cache_key = (base.clone(), arena_sha);
        let arena_timeout = if mode == "uhc" { 60 } else { 30 };
        let run_timeout = if mode == "uhc" { 45 } else { 20 };

        if !uploaded_arenas.contains(&cache_key) {
            let arena_url = format!("{base}/arena/{hex}");
            if uploader.head_exists(&arena_url, secret, 8) {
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
}
