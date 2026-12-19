//! Native BeichenMC multi-slot 3D replay recorder & async remote uploader.
//! Supports solo PvE runs, multiplayer arena matches, and multi-dimension
//! live-world matches (`mode = "pve"`, `"uhc"`, or custom mode keys).
//!
//! ## TPS / Performance characteristics (50+ players)
//! - **Zero-cost when idle:** `ServerReplayState::runs.is_empty()` is a single branch
//!   per tick (`0 ns`, 0 allocations, 0 packets).
//! - **Block deltas:** recorded inline in `World::write_block` / `World::set_blocks_impl`
//!   into each active level slot's pre-reserved `Vec<BlockDelta>`.
//! - **Incremental live-world terrain capture (UHC):** captures resident chunks within
//!   `LIVE_CAPTURE_RADIUS` (2 chunks, 5×5) of alive participants ONLY when a player crosses
//!   into a new chunk (O(1) `Arc<Section>` refcount bumps, ~200 ns/new chunk, 0 block copies;
//!   `< 1 µs/tick` amortized at 50 players). Only captured chunks register block deltas, and
//!   pre-capture block deltas are rewound off-thread for mathematically exact tick-0 terrain.
//! - **Adaptive UHC poses:** 4 Hz (every 5 ticks) during calm mining/caving + automatic
//!   **20 Hz combat burst** whenever a player is within 36 blocks of an enemy, within 5 s of
//!   damage, actively swinging/hurt, or changing dimension. Keeps 60–90 min 50p replays compact
//!   while preserving crisp 20 Hz PvP fights.
//! - **World borders:** sampled every 5 ticks (and tick 0) per active dimension with
//!   change-only emission (`> 0.05` blocks).
//! - **Living mobs:** 10 Hz for PvE/arena matches; 5 Hz proximity-filtered (`<= 28` blocks from an
//!   alive participant, capped at `MAX_MOBS_PER_TICK_UHC = 32`) for UHC.
//! - **Arena conversion, delta rewind, SHA-256, gzip & HTTPS upload:** 100% off the tick
//!   thread on the dedicated `beichen-replay-writer` worker thread.

#[cfg(test)]
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use beichen_replay::{
    BlockDelta, HudState, INV_SLOTS, ItemSlot, MatchRecorder, MobSample, PoseSample,
    ProjectileSample, ReplayEvent, ReplayRegion, dimension, mob_flags, mob_kind, pose_flags,
    projectile_kind,
};
use mc_world::chunk::HeightRange;
#[cfg(test)]
use mc_world::section::Section;
use rustc_hash::{FxHashMap, FxHashSet};

pub use beichen_state::replay::{
    ActiveRunReplay, ArenaBuildSource, CapturedLiveChunk, KILLER_WINDOW_TICKS, LIVE_CAPTURE_RADIUS,
    LiveWorldCapture, MAX_LIVE_CHUNKS, MAX_MOBS_PER_TICK_MATCH, MAX_MOBS_PER_TICK_PVE,
    MAX_MOBS_PER_TICK_UHC, MEETUP_PRECAPTURE_RADIUS, ReplayLevelBinding, ReplayUploader,
    DeleteRunJob, ServerReplayState, UHC_CALM_POSE_STRIDE, UHC_COMBAT_BURST_TICKS,
    UHC_ENEMY_BURST_DIST_SQ, UHC_MOB_NEAR_DIST_SQ, UHC_MOB_NEAR_OVERWORLD_DIST_SQ,
    UHC_PROJ_NEAR_DIST_SQ, WriteRunJob,
    WriterJob, build_live_arena, effective_upload_base, hex_sha256, parse_delete_request,
    sanitize_mode_slug, sanitize_run_id,
};

mod fidelity;
mod live;
mod terrain;
use beichen_state::replay::RecordingProfile;

/// Discard brief attempts unless a match completed with an identified winner.
const MIN_REPLAY_DURATION_TICKS: u32 = 300;
/// Minimum replay duration in milliseconds when `elapsed_ms` is supplied in summary JSON.
const MIN_REPLAY_DURATION_MS: u64 = 15_000;

use crate::entity::store::{EntData, EntityKind};
use crate::level::LevelId;
use crate::player::shared_flags;
use crate::server::Server;

fn discard_active(server: &mut Server, run_id: &str) {
    if server.0.services.replay.runs.contains_key(run_id) {
        live::finish(server, run_id, true);
        let mut run = server.0.services.replay.runs.remove(run_id).unwrap();
        let _ = disarm_run_sinks(server, &run);
        if let Some(journal) = run.recorder.take_journal() {
            journal.discard();
        }
    }
}

fn begin_recording(recorder: &mut MatchRecorder, server: &Server, profile: Option<RecordingProfile>) -> Option<RecordingProfile> {
    let profile = profile?;
    recorder.start_journal(&server.0.services.replay.out_dir);
    recorder.push_marker(0, "v8.actions".into(), "{}".into());
    recorder.push_marker(0, "v8.profile".into(), format!(r#"{{"name":"{profile:?}"}}"#));
    Some(profile)
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn team_color_for(player_name: &str) -> u32 {
    const PALETTE: [u32; 8] = [
        0xef4444, 0x3b82f6, 0x22c55e, 0xfacc15, 0xa855f7, 0xf97316, 0x06b6d4, 0xec4899,
    ];
    let mut h: u32 = 2166136261;
    for b in player_name.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(16777619);
    }
    PALETTE[(h as usize) % PALETTE.len()]
}

fn disarm_run_sinks(server: &mut Server, run: &ActiveRunReplay) -> Vec<BlockDelta> {
    let mut all = Vec::new();
    for lvl in &run.levels {
        let mut d = server
            .level_mut(lvl.level_id)
            .world
            .replay_deltas
            .finish_slot(lvl.sink_id);
        if all.is_empty() {
            all = d;
        } else {
            all.append(&mut d);
        }
    }
    // Sorting & coalescing across multi-dimension sinks happen off the tick thread
    // inside `beichen_state::replay::write_and_upload_run` so finishing or
    // discarding a long multi-dimension match never stalls the tick loop.
    all
}

struct ParsedRosterItem {
    uuid: uuid::Uuid,
    name: String,
    color: u32,
    team_key: String,
}

fn parse_roster_json(roster_json: &str) -> Vec<ParsedRosterItem> {
    serde_json::from_str::<Vec<serde_json::Value>>(roster_json)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| {
            let u_str = v.get("uuid")?.as_str()?;
            let uuid = uuid::Uuid::parse_str(u_str).ok()?;
            let name = v
                .get("name")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string();
            let color = v
                .get("color")
                .and_then(|c| c.as_u64())
                .map(|c| c as u32)
                .unwrap_or_else(|| team_color_for(&name));
            let team_key = v
                .get("team")
                .and_then(|t| t.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| uuid.to_string());
            Some(ParsedRosterItem {
                uuid,
                name,
                color,
                team_key,
            })
        })
        .collect()
}

/// Start recording a normalized PvE run replay for `player_name` in `level_id`.
#[allow(clippy::too_many_arguments)]
pub fn start_pve_run(
    server: &mut Server,
    level_id: LevelId,
    snapshot_id: u64,
    target_chunk_x: i32,
    target_chunk_z: i32,
    player_name: &str,
    run_id: String,
    meta_json: String,
) -> bool {
    if !server.0.services.replay.enabled || run_id.is_empty() {
        return false;
    }
    let Some(snapshot) = server.0.worlds.arena_snapshots.get(snapshot_id) else {
        tracing::warn!(snapshot_id, run_id = %run_id, "start_pve_run: unknown snapshot id");
        return false;
    };
    let Some((runner_uuid, canonical_name)) = server
        .players.players
        .values()
        .find(|p| p.identity.name.eq_ignore_ascii_case(player_name))
        .map(|p| (*p.identity.uuid.as_bytes(), p.identity.name.clone()))
    else {
        return false;
    };

    discard_active(server, &run_id);
    let profile = server.0.services.replay.profile;

    let (min_b, max_b) = snapshot.world_bounds(target_chunk_x, target_chunk_z);
    let region = ReplayRegion {
        min_x: min_b.x - 16,
        max_x: max_b.x + 16,
        min_y: (min_b.y - 16).max(snapshot.range.min_y),
        max_y: (max_b.y + 32).min(snapshot.range.max_y() - 1),
        min_z: min_b.z - 16,
        max_z: max_b.z + 16,
    };
    let offset_x = target_chunk_x * 16;
    let offset_z = target_chunk_z * 16;

    let sink_id = server.0.services.replay.alloc_sink_id();
    server
        .level_mut(level_id)
        .world
        .replay_deltas
        .begin_slot(sink_id, region, offset_x, offset_z);

    let mut recorder = MatchRecorder::new_normalized(
        server.0.core.tick_count,
        mc_world::DATA_VERSION as u32,
        run_id.clone(),
        "pve".into(),
        unix_ms(),
        region,
        offset_x,
        offset_z,
        meta_json,
    );
    recorder.set_seed(dimension::OVERWORLD, level_world_seed(&server.level(level_id).world));
    recorder.intern_player(runner_uuid, &canonical_name, team_color_for(&canonical_name));

    let mut participants = FxHashSet::default();
    participants.insert(runner_uuid);

    let recording = begin_recording(&mut recorder, server, profile);
    server.0.services.replay.runs.insert(
        run_id,
        ActiveRunReplay {
            v8: recording.is_some(),
            profile: recording.unwrap_or(RecordingProfile::Standard),
            fidelity: Default::default(),
            live: None,
            levels: vec![ReplayLevelBinding {
                level_id,
                dim: dimension::OVERWORLD,
                sink_id,
                region,
            }],
            arena_source: ArenaBuildSource::Snapshot {
                snapshot_id,
                snapshot,
            },
            participants,
            participant_team: FxHashMap::default(),
            combat_until_tick: FxHashMap::default(),
            last_player_dim: FxHashMap::default(),
            track_border: false,
            adaptive_poses: false,
            proximity_filter_entities: false,
            mob_sample_stride: 2,
            max_mobs_per_tick: MAX_MOBS_PER_TICK_PVE,
            recorder,
        },
    );
    true
}

/// Start recording a normalized multiplayer match replay over `snapshot_id`.
#[allow(clippy::too_many_arguments)]
pub fn start_match(
    server: &mut Server,
    level_id: LevelId,
    snapshot_id: u64,
    origin_chunk_x: i32,
    origin_chunk_z: i32,
    mode: String,
    run_id: String,
    roster_json: &str,
    meta_json: String,
) -> bool {
    if !server.0.services.replay.enabled || run_id.is_empty() {
        return false;
    }
    let Some(snapshot) = server.0.worlds.arena_snapshots.get(snapshot_id) else {
        tracing::warn!(snapshot_id, run_id = %run_id, "start_match: unknown snapshot id");
        return false;
    };

    let parsed_roster = parse_roster_json(roster_json);
    if parsed_roster.is_empty() {
        tracing::warn!(run_id = %run_id, "start_match: empty roster");
        return false;
    }

    discard_active(server, &run_id);
    let profile = server.0.services.replay.profile;

    let (min_b, max_b) = snapshot.world_bounds(origin_chunk_x, origin_chunk_z);
    let region = ReplayRegion {
        min_x: min_b.x,
        max_x: max_b.x,
        min_y: snapshot.range.min_y,
        max_y: snapshot.range.max_y() - 1,
        min_z: min_b.z,
        max_z: max_b.z,
    };
    let offset_x = origin_chunk_x * 16;
    let offset_z = origin_chunk_z * 16;

    let sink_id = server.0.services.replay.alloc_sink_id();
    server
        .level_mut(level_id)
        .world
        .replay_deltas
        .begin_slot(sink_id, region, offset_x, offset_z);

    let mode_clean = sanitize_mode_slug(&mode).unwrap_or("match").to_string();
    let mut recorder = MatchRecorder::new_normalized(
        server.0.core.tick_count,
        mc_world::DATA_VERSION as u32,
        run_id.clone(),
        mode_clean,
        unix_ms(),
        region,
        offset_x,
        offset_z,
        meta_json,
    );
    recorder.set_seed(dimension::OVERWORLD, level_world_seed(&server.level(level_id).world));

    let mut participants = FxHashSet::default();
    let mut participant_team = FxHashMap::default();
    for item in parsed_roster {
        let bytes = *item.uuid.as_bytes();
        let canonical = server
            .players.players
            .values()
            .find(|p| *p.identity.uuid.as_bytes() == bytes)
            .map(|p| p.identity.name.clone())
            .unwrap_or(item.name);
        recorder.intern_player(bytes, &canonical, item.color);
        participants.insert(bytes);
        participant_team.insert(bytes, item.team_key);
    }

    let b = &server.level(level_id).border;
    recorder.sample_border(
        0,
        (b.center_x - offset_x as f64) as f32,
        (b.center_z - offset_z as f64) as f32,
        b.size as f32,
    );

    tracing::info!(
        run_id = %run_id,
        players = participants.len(),
        origin_chunk_x,
        origin_chunk_z,
        "started 3D match replay recording"
    );

    let recording = begin_recording(&mut recorder, server, profile);
    server.0.services.replay.runs.insert(
        run_id,
        ActiveRunReplay {
            v8: recording.is_some(),
            profile: recording.unwrap_or(RecordingProfile::Standard),
            fidelity: Default::default(),
            live: None,
            levels: vec![ReplayLevelBinding {
                level_id,
                dim: dimension::OVERWORLD,
                sink_id,
                region,
            }],
            arena_source: ArenaBuildSource::Snapshot {
                snapshot_id,
                snapshot,
            },
            participants,
            participant_team,
            combat_until_tick: FxHashMap::default(),
            last_player_dim: FxHashMap::default(),
            track_border: true,
            adaptive_poses: false,
            proximity_filter_entities: false,
            mob_sample_stride: 2,
            max_mobs_per_tick: MAX_MOBS_PER_TICK_MATCH,
            recorder,
        },
    );
    true
}

/// Effective worldgen seed for a level: prefers the live `ChunkGenerator`'s seed
/// (required for Nether/End sub-dimensions and plugin-created UHC worlds that have
/// no `level.dat` of their own), falling back to `level_dat.seed`.
#[inline]
fn level_world_seed(world: &beichen_world::state::World) -> i64 {
    world
        .generator
        .as_ref()
        .map(|g| g.cache.seed)
        .unwrap_or(world.level_dat.seed)
}

/// True unless explicitly disabled via `BEICHEN_REPLAY_SEED_ONLY=0|false`.
#[inline]
fn seed_only_replay_enabled() -> bool {
    !matches!(
        std::env::var("BEICHEN_REPLAY_SEED_ONLY").as_deref(),
        Ok("0" | "false" | "FALSE" | "no" | "NO")
    )
}

/// Start recording a live-world multi-dimension 3D match replay (e.g. UHC) without a
/// pre-baked arena snapshot. When all bound levels are vanilla-generated (`seed != 0`),
/// uses Seed-Only Nuclear Mode (0 KB `.bcarena`, unlimited chunks, pre-match edits such
/// as `(0, 0)` water fill captured as `tick = 0` diffs). Falls back automatically to
/// incremental `.bcarena` capture for void/custom/non-vanilla worlds.
#[allow(clippy::too_many_arguments)]
pub fn start_live_match(
    server: &mut Server,
    level_dims: Vec<(LevelId, u8)>,
    half_size: u32,
    mode: String,
    run_id: String,
    roster_json: &str,
    meta_json: String,
) -> bool {
    if !server.0.services.replay.enabled || run_id.is_empty() || level_dims.is_empty()
        || level_dims.iter().any(|&(_, dim)| dim > dimension::END) {
        return false;
    }

    let parsed_roster = parse_roster_json(roster_json);
    if parsed_roster.is_empty() {
        tracing::warn!(run_id = %run_id, "start_live_match: empty roster");
        return false;
    }

    let profile = server.0.services.replay.profile;
    let half = (half_size.clamp(16, 16_384)) as i32;
    let primary_region = ReplayRegion {
        min_x: -half,
        max_x: half,
        min_y: -64,
        max_y: 319,
        min_z: -half,
        max_z: half,
    };

    // Deduplicate levels and inspect generator seeds to decide Seed-Only Nuclear Mode
    // vs incremental `.bcarena` fallback.
    let mut seen_levels: FxHashSet<LevelId> = FxHashSet::default();
    let mut resolved_levels: Vec<(LevelId, u8, i64, bool)> = Vec::with_capacity(level_dims.len());
    for (lid, raw_dim) in level_dims {
        if !seen_levels.insert(lid) {
            continue;
        }
        let dim = dimension::clamp(raw_dim);
        if profile.is_some() && resolved_levels.iter().any(|entry| entry.1 == dim) {
            tracing::warn!(%run_id, dim, "ambiguous replay world binding");
            return false;
        }
        let w = &server.level(lid).world;
        let seed = level_world_seed(w);
        let has_vanilla_gen = w.generator.is_some();
        resolved_levels.push((lid, dim, seed, has_vanilla_gen));
    }

    discard_active(server, &run_id);
    let use_seed_only = profile.is_none() && seed_only_replay_enabled()
        && !resolved_levels.is_empty()
        && resolved_levels
            .iter()
            .all(|&(_, _, seed, has_gen)| has_gen && seed != 0);

    let mut seeds = [0i64; 3];
    let mut bindings: Vec<ReplayLevelBinding> = Vec::with_capacity(resolved_levels.len());
    for (lid, dim, seed, _) in resolved_levels {
        seeds[dim as usize] = seed;
        let range: HeightRange = server.level(lid).world.range;
        let region = ReplayRegion {
            min_x: -half,
            max_x: half,
            min_y: range.min_y,
            max_y: range.max_y() - 1,
            min_z: -half,
            max_z: half,
        };
        let sink_id = server.0.services.replay.alloc_sink_id();
        if use_seed_only || profile.is_some() {
            // Verified baselines need edits from before the first visit, too.
            server
                .level_mut(lid)
                .world
                .replay_deltas
                .begin_slot_with_dim(sink_id, dim, region, 0, 0);
        } else {
            server
                .level_mut(lid)
                .world
                .replay_deltas
                .begin_live_slot_with_dim(sink_id, dim, region, 0, 0);
        }
        bindings.push(ReplayLevelBinding {
            level_id: lid,
            dim,
            sink_id,
            region,
        });
    }

    let mode_clean = if mode.trim().is_empty() {
        "uhc".to_string()
    } else {
        mode
    };
    let is_uhc = mode_clean == "uhc";
    let mut recorder = MatchRecorder::new_normalized(
        server.0.core.tick_count,
        mc_world::DATA_VERSION as u32,
        run_id.clone(),
        mode_clean.clone(),
        unix_ms(),
        primary_region,
        0,
        0,
        meta_json,
    );
    recorder.set_seeds(seeds);

    let mut participants = FxHashSet::default();
    let mut participant_team = FxHashMap::default();
    for item in parsed_roster {
        let bytes = *item.uuid.as_bytes();
        let canonical = server
            .players.players
            .values()
            .find(|p| *p.identity.uuid.as_bytes() == bytes)
            .map(|p| p.identity.name.clone())
            .unwrap_or(item.name);
        recorder.intern_player(bytes, &canonical, item.color);
        participants.insert(bytes);
        participant_team.insert(bytes, item.team_key);
    }

    // Record initial world borders and pre-capture chunks:
    // - In Seed-Only mode: capture ONLY pre-match modified chunks (e.g. hosta's
    //   `(0, 0)` water fill) + `(0, 0)` Overworld safety radius for off-thread tick-0 diffing.
    // - In LiveWorld fallback mode: pre-capture `(0, 0)` + initial participant chunks.
    let mut capture = LiveWorldCapture::default();
    if profile.is_some() {
        terrain::initialize(server, &bindings, &mut capture);
    }
    let mut initial_allowed: Vec<(LevelId, u64, Vec<(i32, i32)>)> = Vec::new();
    for bnd in &bindings {
        let lvl = server.level(bnd.level_id);
        recorder.sample_border_dim(
            0,
            bnd.dim,
            lvl.border.center_x as f32,
            lvl.border.center_z as f32,
            lvl.border.size as f32,
        );
        let min_cx = bnd.region.min_x >> 4;
        let max_cx = bnd.region.max_x >> 4;
        let min_cz = bnd.region.min_z >> 4;
        let max_cz = bnd.region.max_z >> 4;
        if use_seed_only {
            for &cp in &lvl.world.pre_match_modified_chunks {
                if cp.x >= min_cx && cp.x <= max_cx && cp.z >= min_cz && cp.z <= max_cz {
                    capture.capture_single(&lvl.world, bnd.dim, cp.x, cp.z, 0);
                }
            }
            if bnd.dim == dimension::OVERWORLD {
                capture.capture_radius(
                    &lvl.world,
                    bnd.dim,
                    0,
                    0,
                    MEETUP_PRECAPTURE_RADIUS,
                    min_cx,
                    max_cx,
                    min_cz,
                    max_cz,
                    0,
                );
            }
        } else if bnd.dim == dimension::OVERWORLD {
            let added = capture.capture_radius(
                &lvl.world,
                bnd.dim,
                0,
                0,
                MEETUP_PRECAPTURE_RADIUS,
                min_cx,
                max_cx,
                min_cz,
                max_cz,
                0,
            );
            if !added.is_empty() {
                initial_allowed.push((bnd.level_id, bnd.sink_id, added));
            }
        }
    }

    if !use_seed_only {
        // Capture initial chunk neighborhood for every already-present participant.
        for p in server.0.players.players.values() {
            let uuid_bytes = *p.identity.uuid.as_bytes();
            if !participants.contains(&uuid_bytes) {
                continue;
            }
            let Some(bnd) = bindings.iter().find(|b| b.level_id == p.level) else {
                continue;
            };
            let cx = (p.pos.x.floor() as i32) >> 4;
            let cz = (p.pos.z.floor() as i32) >> 4;
            let lvl = server.level(bnd.level_id);
            let added = capture.capture_radius(
                &lvl.world,
                bnd.dim,
                cx,
                cz,
                LIVE_CAPTURE_RADIUS,
                bnd.region.min_x >> 4,
                bnd.region.max_x >> 4,
                bnd.region.min_z >> 4,
                bnd.region.max_z >> 4,
                0,
            );
            if !added.is_empty() {
                initial_allowed.push((bnd.level_id, bnd.sink_id, added));
            }
            capture.last_player_chunk.insert(uuid_bytes, (bnd.dim, cx, cz));
        }
        for (lid, sink_id, chunks) in initial_allowed {
            server
                .level_mut(lid)
                .world
                .replay_deltas
                .allow_chunks(sink_id, &chunks);
        }
    }

    let arena_source = if use_seed_only {
        ArenaBuildSource::SeedOnly {
            seeds,
            pre_match_capture: capture,
        }
    } else {
        ArenaBuildSource::LiveWorld {
            mc_data_version: mc_world::DATA_VERSION as u32,
            capture,
        }
    };

    tracing::info!(
        run_id = %run_id,
        mode = %mode_clean,
        seed_only = use_seed_only,
        seeds = ?seeds,
        levels = bindings.len(),
        players = participants.len(),
        half_size = half,
        "started live-world multi-dimension 3D replay recording"
    );

    let recording = begin_recording(&mut recorder, server, profile);
    server.0.services.replay.runs.insert(
        run_id,
        ActiveRunReplay {
            v8: recording.is_some(),
            profile: recording.unwrap_or(RecordingProfile::Standard),
            fidelity: Default::default(),
            live: None,
            levels: bindings,
            arena_source,
            participants,
            participant_team,
            combat_until_tick: FxHashMap::default(),
            last_player_dim: FxHashMap::default(),
            track_border: true,
            adaptive_poses: is_uhc && !matches!(recording, Some(RecordingProfile::Competitive | RecordingProfile::Cinematic)),
            proximity_filter_entities: is_uhc && recording != Some(RecordingProfile::Cinematic),
            mob_sample_stride: match recording {
                Some(RecordingProfile::Cinematic) => 1,
                Some(RecordingProfile::Compact) => 8,
                _ if is_uhc => 4,
                _ => 2,
            },
            max_mobs_per_tick: if is_uhc {
                MAX_MOBS_PER_TICK_UHC
            } else {
                MAX_MOBS_PER_TICK_MATCH
            },
            recorder,
        },
    );
    true
}

/// Register or update a participant mid-match (e.g. UHC `/join` late-join or `/revive`).
pub fn add_participant(
    server: &mut Server,
    run_id: &str,
    uuid_str: &str,
    name: &str,
    color: u32,
) -> bool {
    let Ok(uuid) = uuid::Uuid::parse_str(uuid_str) else {
        return false;
    };
    let bytes = *uuid.as_bytes();
    let canonical = server
        .players.players
        .values()
        .find(|p| *p.identity.uuid.as_bytes() == bytes)
        .map(|p| p.identity.name.clone())
        .unwrap_or_else(|| name.to_owned());
    let Some(run) = server.0.services.replay.runs.get_mut(run_id) else {
        return false;
    };
    let effective_color = if color == 0 {
        team_color_for(&canonical)
    } else {
        color
    };
    run.recorder
        .intern_player_or_update(bytes, &canonical, effective_color);
    run.participants.insert(bytes);
    run.participant_team
        .entry(bytes)
        .or_insert_with(|| uuid.to_string());
    // Clear last chunk/dim so their surrounding terrain and pose capture immediately on next tick.
    run.last_player_dim.remove(&bytes);
    if let ArenaBuildSource::LiveWorld { capture, .. } = &mut run.arena_source {
        capture.last_player_chunk.remove(&bytes);
    }
    true
}

/// Append a named milestone marker (e.g. `"gold"`, `"chapter"`, `"pvp"`, `"border"`, `"kill"`, `"win"`, `"death"`).
pub fn record_pve_event(server: &mut Server, run_id: &str, kind: String, label: String) -> bool {
    if kind.starts_with("v8.") {
        return false; // Native action metadata is not a guest-controlled extension.
    }
    if kind == "phase.meetup" && server.0.services.replay.runs.get(run_id).is_some_and(|r| r.v8) {
        if terrain::phase(server, run_id, &label).is_none() {
            return false;
        }
        live::phase(server, run_id, &label);
    }
    let now_tick = server.0.core.tick_count;
    let Some(run) = server.0.services.replay.runs.get_mut(run_id) else {
        return false;
    };
    let rel_tick = run.recorder.rel_tick(now_tick);
    run.recorder.push_marker(rel_tick, kind, label);
    true
}

/// Stamp an anticheat or Sentinel bookmark onto every active 3D replay that tracks `player_uuid`
/// (or all active replays when `player_uuid` is `None`). Runs even in `Mode::Shadow`.
pub fn record_anticheat_marker(
    server: &mut Server,
    player_uuid: Option<uuid::Uuid>,
    kind: &str,
    label: &str,
) -> usize {
    if server.0.services.replay.runs.is_empty() {
        return 0;
    }
    let now_tick = server.0.core.tick_count;
    let target_bytes = player_uuid.map(|u| *u.as_bytes());
    let mut stamped = 0usize;
    for run in server.0.services.replay.runs.values_mut() {
        let matches = match target_bytes {
            Some(bytes) => run.participants.is_empty() || run.participants.contains(&bytes),
            None => true,
        };
        if matches {
            let rel_tick = run.recorder.rel_tick(now_tick);
            run.recorder
                .push_marker(rel_tick, kind.to_string(), label.to_string());
            stamped += 1;
        }
    }
    stamped
}

fn is_replay_too_short(duration_ticks: u32, summary_json: &str) -> bool {
    if duration_ticks == 0 {
        return true;
    }
    let Ok(result) = serde_json::from_str::<serde_json::Value>(summary_json) else {
        return duration_ticks < MIN_REPLAY_DURATION_TICKS;
    };
    if result["won"] == true && result["result"] == "won"
        && result["winner"].as_str().is_some_and(|s| !s.trim().is_empty())
        && result["game_id"].as_str().is_some_and(|s| uuid::Uuid::try_parse(s).is_ok())
    {
        return false;
    }
    duration_ticks < MIN_REPLAY_DURATION_TICKS
        || result["elapsed_ms"].as_u64().is_some_and(|ms| ms < MIN_REPLAY_DURATION_MS)
}

/// Finish an active run or match replay and dispatch encoding + upload off-thread.
/// Passing `{"delete":true,"mode":"pve"}` deletes an already-finished (or active) replay
/// locally and remotely on the FIFO writer thread so it always runs after any queued upload.
/// Short attempts are dropped unless a victory summary identifies the match and winner.
pub fn finish_pve_run(server: &mut Server, run_id: &str, summary_json: String) -> bool {
    if let Some(mode) = parse_delete_request(&summary_json) {
        discard_active(server, run_id);
        let safe_id = sanitize_run_id(run_id);
        if safe_id.is_empty() {
            return false;
        }
        let out_dir = server.0.services.replay.out_dir.clone();
        let upload_url = server.0.services.replay.upload_url.clone();
        let upload_secret = server.0.services.replay.upload_secret.clone();
        let uploader = server.0.services.replay.uploader.clone();
        let tx = server.0.services.replay.ensure_writer();
        if tx
            .try_send(WriterJob::Delete(DeleteRunJob {
                out_dir,
                upload_url,
                upload_secret,
                uploader,
                mode,
                run_id: safe_id,
            }))
            .is_err()
        {
            tracing::warn!(run_id = %run_id, "replay writer queue full; dropping 3D replay delete");
            return false;
        }
        return true;
    }
    let Some(active) = server.0.services.replay.runs.get(run_id) else {
        return false;
    };
    let duration_ticks = active.recorder.rel_tick(server.0.core.tick_count);
    let discard = summary_json.trim() == r#"{"discard":true}"#;
    let short = is_replay_too_short(duration_ticks, &summary_json);
    if active.live.is_some() {
        let won = serde_json::from_str::<serde_json::Value>(&summary_json)
            .is_ok_and(|s| s["won"] == true && s["result"] == "won");
        live::finish(server, run_id, discard || short || !won);
    }
    let mut run = server.0.services.replay.runs.remove(run_id).unwrap();
    let deltas = disarm_run_sinks(server, &run);
    let mut journal = run.recorder.take_journal();
    if (discard || short) && let Some(seal) = journal.take() {
        seal.discard();
    }
    if discard {
        tracing::info!(run_id = %run_id, "discarded short/aborted 3D replay");
        return false;
    }
    if short {
        tracing::info!(
            run_id = %run_id,
            duration_ticks,
            "cancelled 3D replay shorter than 15s (never saved or published)"
        );
        return false;
    }
    if !summary_json.trim().is_empty() {
        run.recorder.set_meta_json(summary_json);
    }
    let replay = run.recorder.finalize(deltas, server.0.core.tick_count, false);
    let out_dir = server.0.services.replay.out_dir.clone();
    let upload_url = server.0.services.replay.upload_url.clone();
    let upload_secret = server.0.services.replay.upload_secret.clone();
    let uploader = server.0.services.replay.uploader.clone();
    let tx = server.0.services.replay.ensure_writer();
    if tx
        .try_send(WriterJob::Write(WriteRunJob {
            v8: run.v8,
            journal,
            out_dir,
            upload_url,
            upload_secret,
            uploader,
            arena_source: run.arena_source,
            replay,
        }))
        .is_err()
    {
        tracing::warn!(run_id = %run_id, "replay writer queue full; dropping 3D replay");
        return false;
    }
    true
}

/// Record a PvP/combat hit or shield block into any active 3D replay containing `victim_eid`.
pub fn record_damage(
    server: &mut Server,
    victim_eid: i32,
    attacker_eid: Option<i32>,
    dealt: f32,
    is_crit: bool,
    blocked: bool,
) {
    if server.0.services.replay.runs.is_empty() {
        return;
    }
    beichen_state::replay::actions::hit(&mut server.0, victim_eid, is_crit, blocked);
    let Some(v_uuid) = server
        .players.players
        .get(&victim_eid)
        .map(|p| *p.identity.uuid.as_bytes())
    else {
        return;
    };
    let a_uuid = attacker_eid
        .and_then(|aid| server.0.players.players.get(&aid))
        .map(|p| *p.identity.uuid.as_bytes());
    let now_tick = server.0.core.tick_count;
    let amount_tenths = (dealt.max(0.0) * 10.0).round().clamp(0.0, u16::MAX as f32) as u16;

    for run in server.0.services.replay.runs.values_mut() {
        let Some(victim_slot) = run.recorder.slot_of(&v_uuid) else {
            continue;
        };
        let attacker_slot = a_uuid
            .and_then(|u| run.recorder.slot_of(&u))
            .unwrap_or(u16::MAX);
        let rel_tick = run.recorder.rel_tick(now_tick);
        if run.adaptive_poses {
            let until = rel_tick.saturating_add(UHC_COMBAT_BURST_TICKS);
            run.combat_until_tick.insert(v_uuid, until);
            if let Some(au) = a_uuid
                && attacker_slot != u16::MAX
            {
                run.combat_until_tick.insert(au, until);
            }
        }
        live::event(run, now_tick, "damage", victim_slot, attacker_slot, dealt);
        run.recorder.push_event(ReplayEvent::Damage {
            tick: rel_tick,
            victim: victim_slot,
            attacker: attacker_slot,
            amount_tenths,
            is_crit,
            blocked,
        });
    }
}

/// Record a player death event into any active replay containing `victim_eid`,
/// resolving killer attribution from `server.last_attacker` within 10s.
pub fn record_death(server: &mut Server, victim_eid: i32) {
    if server.0.services.replay.runs.is_empty() {
        return;
    }
    let Some((v_uuid, v_pos, v_level)) = server
        .players.players
        .get(&victim_eid)
        .map(|p| (*p.identity.uuid.as_bytes(), p.pos, p.level))
    else {
        return;
    };
    let now_tick = server.0.core.tick_count;
    let killer_uuid = server
        .players.last_attacker
        .get(&victim_eid)
        .filter(|&&(_, t)| now_tick.saturating_sub(t) <= KILLER_WINDOW_TICKS)
        .and_then(|&(att_eid, _)| server.0.players.players.get(&att_eid))
        .map(|p| *p.identity.uuid.as_bytes());

    for run in server.0.services.replay.runs.values_mut() {
        let Some(victim_slot) = run.recorder.slot_of(&v_uuid) else {
            continue;
        };
        let killer_slot = killer_uuid
            .and_then(|ku| run.recorder.slot_of(&ku))
            .filter(|&ks| ks != victim_slot)
            .unwrap_or(u16::MAX);
        let rel_tick = run.recorder.rel_tick(now_tick);
        let dim = run.dim_for_level(v_level).unwrap_or(dimension::OVERWORLD);
        if run.adaptive_poses {
            let until = rel_tick.saturating_add(UHC_COMBAT_BURST_TICKS);
            run.combat_until_tick.insert(v_uuid, until);
            if let Some(ku) = killer_uuid {
                run.combat_until_tick.insert(ku, until);
            }
        }
        live::event(run, now_tick, "death", victim_slot, killer_slot, 0.0);
        if run.v8 {
            run.fidelity.death(&mut run.recorder, rel_tick, victim_slot, killer_slot);
        }
        run.recorder.push_event(ReplayEvent::Death {
            tick: rel_tick,
            victim: victim_slot,
            killer: killer_slot,
            dim,
            x: (v_pos.x - run.recorder.offset_x as f64) as f32,
            y: v_pos.y as f32,
            z: (v_pos.z - run.recorder.offset_z as f64) as f32,
        });
    }
}

fn enchant_entries() -> &'static [&'static str] {
    static ENCHANTS: std::sync::LazyLock<&'static [&'static str]> = std::sync::LazyLock::new(|| {
        mc_data::synced::ALL
            .iter()
            .find(|r| r.name == "minecraft:enchantment")
            .map(|r| r.entries)
            .unwrap_or(&[])
    });
    *ENCHANTS
}

fn potion_entries() -> &'static [&'static str] {
    static POTIONS: std::sync::LazyLock<&'static [&'static str]> = std::sync::LazyLock::new(|| {
        mc_data::registry::registry_table("minecraft:potion")
            .map(|t| t.entries_by_id)
            .unwrap_or(&[])
    });
    *POTIONS
}

fn roman_level(lvl: i32) -> &'static str {
    match lvl {
        1 => "I",
        2 => "II",
        3 => "III",
        4 => "IV",
        5 => "V",
        6 => "VI",
        7 => "VII",
        8 => "VIII",
        9 => "IX",
        10 => "X",
        _ => "",
    }
}

fn pretty_registry_name(raw: &str) -> String {
    let short = raw.strip_prefix("minecraft:").unwrap_or(raw);
    let mut out = String::with_capacity(short.len());
    for (idx, word) in short.split('_').filter(|w| !w.is_empty()).enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            for up in first.to_uppercase() {
                out.push(up);
            }
            out.push_str(chars.as_str());
        }
    }
    out
}

mod inventory;

/// Extract optional `(custom_name, detail, glint)` from a non-empty `ItemStack`.
fn extract_item_meta(stack: &mc_protocol::item::ItemStack, v8: bool) -> Option<(String, String, bool)> {
    if v8 {
        return inventory::extract(stack);
    }
    use mc_protocol::item::DataComponent;
    if stack.patch.is_empty() {
        return None;
    }

    let mut custom_name = String::new();
    if let Some(DataComponent::Component(txt)) = stack
        .patch
        .get_named("custom_name")
        .or_else(|| stack.patch.get_named("item_name"))
    {
        let plain = txt.to_plain();
        let trimmed = plain.trim();
        if !trimmed.is_empty() {
            custom_name = trimmed.chars().take(48).collect();
        }
    }

    let mut details: Vec<String> = Vec::new();
    let mut glint = false;

    for key in ["enchantments", "stored_enchantments"] {
        if let Some(DataComponent::Enchantments(list)) = stack.patch.get_named(key)
            && !list.is_empty()
        {
            glint = true;
            let entries = enchant_entries();
            for &(eid, lvl) in list.iter().take(6) {
                if let Some(&raw) = entries.get(eid as usize) {
                    let name = pretty_registry_name(raw);
                    let r = roman_level(lvl);
                    if r.is_empty() {
                        details.push(format!("{name} {lvl}"));
                    } else {
                        details.push(format!("{name} {r}"));
                    }
                }
            }
        }
    }

    if let Some(DataComponent::PotionContents(pc)) = stack.patch.get_named("potion_contents") {
        if let Some(pid) = pc.potion
            && let Some(&raw) = potion_entries().get(pid as usize)
        {
            details.push(pretty_registry_name(raw));
        } else if let Some(ref cn) = pc.custom_name
            && !cn.is_empty()
        {
            details.push(pretty_registry_name(cn));
        }
    }

    if let Some(DataComponent::Bool(override_glint)) =
        stack.patch.get_named("enchantment_glint_override")
    {
        glint = *override_glint;
    }

    let detail = details.join(", ");
    if custom_name.is_empty() && detail.is_empty() && !glint {
        None
    } else {
        Some((custom_name, detail, glint))
    }
}

/// Snapshot a player's 41 survival inventory slots into replay-v6 layout:
/// `0..9` = hotbar (`slots[36..45]`), `9..36` = main (`slots[9..36]`),
/// `36..40` = armor `[H, C, L, B]` (`slots[5..9]`), `40` = offhand (`slots[45]`).
fn capture_player_inventory(
    p: &crate::player::Player,
    v8: bool,
) -> (
    [ItemSlot; INV_SLOTS],
    Vec<(usize, String, String, bool)>,
) {
    let mut out = [ItemSlot::EMPTY; INV_SLOTS];
    let mut metas: Vec<(usize, String, String, bool)> = Vec::new();
    let mut fill = |dst: usize, container_slot: usize| {
        if let Some(st) = p
            .inventory
            .slots
            .get(container_slot)
            .and_then(|s| s.0.as_ref())
            .filter(|st| !st.is_empty())
        {
            out[dst] = ItemSlot {
                item_id: st.item.0,
                count: st.count.clamp(0, 255) as u8,
                meta_id: 0,
            };
            if let Some((cn, det, glint)) = extract_item_meta(st, v8) {
                metas.push((dst, cn, det, glint));
            }
        }
    };
    for i in 0..9 {
        fill(i, 36 + i);
    }
    for i in 0..27 {
        fill(9 + i, 9 + i);
    }
    for i in 0..4 {
        fill(36 + i, 5 + i);
    }
    fill(40, 45);
    (out, metas)
}

#[inline]
fn sample_player_hud(p: &crate::player::Player) -> HudState {
    HudState {
        selected_hotbar: p.inventory.selected.clamp(0, 8) as u8,
        food: p.food.clamp(0, 20) as u8,
        xp_level: p.xp_level.clamp(0, u16::MAX as i32) as u16,
    }
}

fn sample_player_pose(
    p: &crate::player::Player,
    rel_tick: u32,
    slot: u16,
    dim: u8,
    offset_x: i32,
    offset_z: i32,
) -> PoseSample {
    let mut flags: u16 = 0;
    if !p.dead {
        flags |= pose_flags::ALIVE;
    }
    if p.gamemode == 3 {
        flags |= pose_flags::SPECTATOR;
    }
    if p.input_shift || (p.shared_flag_bits & shared_flags::SHIFT) != 0 {
        flags |= pose_flags::SNEAKING;
    }
    if (p.shared_flag_bits & shared_flags::SPRINTING) != 0 {
        flags |= pose_flags::SPRINTING;
    }
    if p.swing_state.duration.is_some() {
        flags |= pose_flags::SWINGING;
    }
    if (p.living_flags & 1) != 0 || p.use_item_stack.is_some() {
        flags |= pose_flags::USING_ITEM;
        if (p.living_flags & 2) != 0 || p.use_item_hand == 1 {
            flags |= pose_flags::USING_OFFHAND;
        }
    }
    if p.fire_ticks > 0 || (p.shared_flag_bits & shared_flags::ON_FIRE) != 0 {
        flags |= pose_flags::ON_FIRE;
    }
    if p.on_ground {
        flags |= pose_flags::ON_GROUND;
    }
    if p.damage_cooldown_time > 10 {
        flags |= pose_flags::HURT;
    }
    if p.vehicle.is_some() {
        flags |= pose_flags::RIDING;
    }
    flags = pose_flags::with_dim(flags, dim);
    let hp_half = p.health.clamp(0.0, 255.0).round() as u8;
    let abs_half = p.absorption.clamp(0.0, 255.0).round() as u8;
    let slot_item = |flat: usize| -> u16 {
        p.inventory
            .slots
            .get(flat)
            .and_then(|s| s.0.as_ref())
            .filter(|st| !st.is_empty())
            .map(|s| s.item.0)
            .unwrap_or(0)
    };
    let held_item = p
        .inventory
        .main_hand()
        .0
        .as_ref()
        .filter(|st| !st.is_empty())
        .map(|s| s.item.0)
        .unwrap_or(0);
    let off_hand = slot_item(45);
    let armor = [slot_item(5), slot_item(6), slot_item(7), slot_item(8)];
    PoseSample {
        tick: rel_tick,
        slot,
        x: (p.pos.x - offset_x as f64) as f32,
        y: p.pos.y as f32,
        z: (p.pos.z - offset_z as f64) as f32,
        yaw: p.y_rot,
        pitch: p.x_rot,
        flags,
        hp_half,
        absorption: abs_half,
        held_item,
        off_hand,
        armor,
    }
}

/// Per-tick replay sampling (runs once at the end of `Server::tick_server`).
/// Single `runs.is_empty()` branch when idle.
pub fn tick(server: &mut Server) {
    if server.0.services.replay.runs.is_empty() {
        return;
    }
    let now_tick = server.0.core.tick_count;

    struct RunMeta {
        key: String,
        levels: Vec<ReplayLevelBinding>,
        rel_tick: u32,
        offset_x: i32,
        offset_z: i32,
        track_border: bool,
        adaptive_poses: bool,
        proximity_filter_entities: bool,
        mob_sample_stride: u32,
        max_mobs: usize,
        is_live_world: bool,
    }
    let metas: Vec<RunMeta> = server
        .services.replay
        .runs
        .iter()
        .map(|(k, r)| RunMeta {
            key: k.clone(),
            levels: r.levels.clone(),
            rel_tick: r.recorder.rel_tick(now_tick),
            offset_x: r.recorder.offset_x,
            offset_z: r.recorder.offset_z,
            track_border: r.track_border,
            adaptive_poses: r.adaptive_poses,
            proximity_filter_entities: r.proximity_filter_entities,
            mob_sample_stride: r.mob_sample_stride.max(1),
            max_mobs: r.max_mobs_per_tick,
            is_live_world: matches!(r.arena_source, ArenaBuildSource::LiveWorld { .. }),
        })
        .collect();

    for m in metas {
        // Advance block-delta sink tick across all bound levels.
        for bnd in &m.levels {
            server
                .level_mut(bnd.level_id)
                .world
                .replay_deltas
                .set_slot_tick(bnd.sink_id, m.rel_tick);
        }

        // 0. Enemy-proximity burst check (once every 10 ticks in adaptive UHC mode, < 0.2 µs/tick).
        if m.adaptive_poses && (m.rel_tick % 10 == 0) {
            let mut active_coords: Vec<([u8; 16], LevelId, f64, f64, String)> = Vec::new();
            if let Some(run_ref) = server.0.services.replay.runs.get(&m.key) {
                for p in server.0.players.players.values() {
                    if p.dead || p.gamemode == 3 {
                        continue;
                    }
                    let u = *p.identity.uuid.as_bytes();
                    if !run_ref.participants.contains(&u) {
                        continue;
                    }
                    if run_ref.dim_for_level(p.level).is_none() {
                        continue;
                    }
                    let team = run_ref
                        .participant_team
                        .get(&u)
                        .cloned()
                        .unwrap_or_default();
                    active_coords.push((u, p.level, p.pos.x, p.pos.z, team));
                }
            }
            if active_coords.len() >= 2
                && let Some(run_mut) = server.0.services.replay.runs.get_mut(&m.key)
            {
                let until = m.rel_tick.saturating_add(25);
                for i in 0..active_coords.len() {
                    let (ui, li, xi, zi, ref ti) = active_coords[i];
                    for (uj, lj, xj, zj, tj) in &active_coords[(i + 1)..] {
                        if li != *lj || (!ti.is_empty() && ti == tj) {
                            continue;
                        }
                        let dx = xi - *xj;
                        let dz = zi - *zj;
                        if dx * dx + dz * dz <= UHC_ENEMY_BURST_DIST_SQ {
                            let e_i = run_mut.combat_until_tick.entry(ui).or_insert(0);
                            if *e_i < until {
                                *e_i = until;
                            }
                            let e_j = run_mut.combat_until_tick.entry(*uj).or_insert(0);
                            if *e_j < until {
                                *e_j = until;
                            }
                        }
                    }
                }
            }
        }

        // 0b. Incremental visited-chunk capture for live-world UHC (checked every 4 ticks, only
        //     scans 5x5 neighborhood when an alive participant enters a new chunk).
        if m.is_live_world && (m.rel_tick % 4 == 0) {
            let verified = server.0.services.replay.runs.get(&m.key).is_some_and(|run| run.v8);
            if verified {
                terrain::sample(server, &m.key, m.rel_tick);
            }
            let mut moved_players: Vec<([u8; 16], ReplayLevelBinding, i32, i32)> = Vec::new();
            if let Some(run_ref) = server.0.services.replay.runs.get(&m.key)
                && let ArenaBuildSource::LiveWorld { capture, .. } = &run_ref.arena_source
                && capture.chunks.len() < MAX_LIVE_CHUNKS
            {
                for p in server.0.players.players.values() {
                    if p.dead || p.gamemode == 3 {
                        continue;
                    }
                    let u = *p.identity.uuid.as_bytes();
                    if !run_ref.participants.contains(&u) {
                        continue;
                    }
                    let Some(&bnd) = m.levels.iter().find(|b| b.level_id == p.level) else {
                        continue;
                    };
                    let cx = (p.pos.x.floor() as i32) >> 4;
                    let cz = (p.pos.z.floor() as i32) >> 4;
                    // Retry late resident neighbours even when the player stands still.
                    if (verified && m.rel_tick % 40 == 0)
                        || capture.last_player_chunk.get(&u) != Some(&(bnd.dim, cx, cz))
                    {
                        moved_players.push((u, bnd, cx, cz));
                    }
                }
            }
            if !moved_players.is_empty() {
                let mut newly_allowed: Vec<(LevelId, u64, Vec<(i32, i32)>)> = Vec::new();
                // Split borrows: read worlds from `server.levels`, mutate `server.replay.runs`.
                let levels = &server.0.worlds.levels;
                if let Some(run_mut) = server.0.services.replay.runs.get_mut(&m.key)
                    && let ArenaBuildSource::LiveWorld { capture, .. } = &mut run_mut.arena_source
                {
                    for (u, bnd, cx, cz) in moved_players {
                        let lvl = &levels[bnd.level_id.0 as usize];
                        let added = capture.capture_radius(
                            &lvl.world,
                            bnd.dim,
                            cx,
                            cz,
                            LIVE_CAPTURE_RADIUS,
                            bnd.region.min_x >> 4,
                            bnd.region.max_x >> 4,
                            bnd.region.min_z >> 4,
                            bnd.region.max_z >> 4,
                            m.rel_tick,
                        );
                        if !verified && !added.is_empty() {
                            newly_allowed.push((bnd.level_id, bnd.sink_id, added));
                        }
                        capture.last_player_chunk.insert(u, (bnd.dim, cx, cz));
                    }
                }
                for (lid, sink_id, chunks) in newly_allowed {
                    server
                        .level_mut(lid)
                        .world
                        .replay_deltas
                        .allow_chunks(sink_id, &chunks);
                }
            }
        }

        // 1. Sample player poses across all bound levels (adaptive 4 Hz/20 Hz for live-world; 20 Hz for PvE/arena).
        //    Also track v6 per-player HUD state and state_id-gated 41-slot inventory snapshots.
        let mut poses: Vec<PoseSample> = Vec::new();
        let mut dim_updates: Vec<([u8; 16], u8)> = Vec::new();
        let mut hud_updates: Vec<(u16, HudState)> = Vec::new();
        let mut inv_updates: Vec<(
            u16,
            i32,
            [ItemSlot; INV_SLOTS],
            Vec<(usize, String, String, bool)>,
        )> = Vec::new();
        // Alive participant positions per level for UHC proximity filtering of mobs/projectiles.
        let mut alive_anchors_by_level: Vec<(LevelId, Vec<(f64, f64)>)> = Vec::new();
        if let Some(run_ref) = server.0.services.replay.runs.get(&m.key) {
            poses.reserve(run_ref.participants.len());
            let calm_tick = m.rel_tick % UHC_CALM_POSE_STRIDE == 0;
            for p in server.0.players.players.values() {
                let Some(dim) = run_ref.dim_for_level(p.level) else {
                    continue;
                };
                let uuid_bytes = *p.identity.uuid.as_bytes();
                let Some(slot) = run_ref.recorder.slot_of(&uuid_bytes) else {
                    continue;
                };
                if m.proximity_filter_entities && !p.dead && p.gamemode != 3 {
                    if let Some((_, list)) = alive_anchors_by_level
                        .iter_mut()
                        .find(|(lid, _)| *lid == p.level)
                    {
                        list.push((p.pos.x, p.pos.z));
                    } else {
                        alive_anchors_by_level.push((p.level, vec![(p.pos.x, p.pos.z)]));
                    }
                }
                let dim_changed = run_ref.last_player_dim.get(&uuid_bytes) != Some(&dim);
                let should_sample = if !m.adaptive_poses {
                    true
                } else if m.rel_tick == 0 || calm_tick || dim_changed {
                    true
                } else if p.swing_state.duration.is_some()
                    || p.damage_cooldown_time > 10
                    || p.dead
                    || (p.vehicle.is_some() && m.rel_tick % 2 == 0)
                {
                    true
                } else {
                    run_ref
                        .combat_until_tick
                        .get(&uuid_bytes)
                        .is_some_and(|&until| m.rel_tick <= until)
                };
                if should_sample {
                    poses.push(sample_player_pose(
                        p,
                        m.rel_tick,
                        slot,
                        dim,
                        m.offset_x,
                        m.offset_z,
                    ));
                    if dim_changed {
                        dim_updates.push((uuid_bytes, dim));
                    }
                }
                // v6 HUD + state_id-gated 41-slot inventory diff (O(1) single i32 compare when unchanged)
                hud_updates.push((slot, sample_player_hud(p)));
                if run_ref
                    .recorder
                    .inventory_needs_sample(slot, p.inventory.state_id)
                {
                    let (inv, metas) = capture_player_inventory(p, run_ref.v8);
                    inv_updates.push((slot, p.inventory.state_id, inv, metas));
                }
            }
        }

        // 2. Sample world borders every 5 ticks across all bound dimensions.
        let mut border_samples: Vec<(u8, f32, f32, f32)> = Vec::new();
        if m.track_border && (m.rel_tick % 5 == 0) {
            for bnd in &m.levels {
                let b = &server.level(bnd.level_id).border;
                border_samples.push((
                    bnd.dim,
                    (b.center_x - m.offset_x as f64) as f32,
                    (b.center_z - m.offset_z as f64) as f32,
                    b.size as f32,
                ));
            }
        }

        // 3. Sample projectiles (20 Hz) and living mobs (10 Hz / 5 Hz) across all bound levels.
        let sample_mobs = m.rel_tick % m.mob_sample_stride == 0 && m.max_mobs > 0;
        let mut projs: Vec<ProjectileSample> = Vec::new();
        let mut mobs: Vec<MobSample> = Vec::new();

        for bnd in &m.levels {
            let anchors: Option<&[(f64, f64)]> = if m.proximity_filter_entities {
                let slice = alive_anchors_by_level
                    .iter()
                    .find(|(lid, _)| *lid == bnd.level_id)
                    .map(|(_, v)| v.as_slice());
                // Skip scanning entities in empty dimensions (e.g. Nether/End when nobody is inside!).
                if slice.is_none_or(|s| s.is_empty()) {
                    continue;
                }
                slice
            } else {
                None
            };

            let near_any = |x: f64, z: f64, max_sq: f64| -> bool {
                match anchors {
                    None => true,
                    Some(list) => list.iter().any(|&(ax, az)| {
                        let dx = x - ax;
                        let dz = z - az;
                        dx * dx + dz * dz <= max_sq
                    }),
                }
            };

            for e in server.level(bnd.level_id).entities.iter() {
                if e.removed {
                    continue;
                }
                let (bx, by, bz) = (
                    e.pos.x.floor() as i32,
                    e.pos.y.floor() as i32,
                    e.pos.z.floor() as i32,
                );
                if !bnd.region.contains(bx, by, bz) {
                    continue;
                }
                let pkind = match e.kind {
                    EntityKind::Arrow => Some(projectile_kind::ARROW),
                    EntityKind::SpectralArrow => Some(projectile_kind::SPECTRAL_ARROW),
                    EntityKind::Trident => Some(projectile_kind::TRIDENT),
                    EntityKind::EnderPearl => Some(projectile_kind::ENDER_PEARL),
                    EntityKind::Snowball => Some(projectile_kind::SNOWBALL),
                    EntityKind::Egg => Some(projectile_kind::EGG),
                    EntityKind::ThrownPotion | EntityKind::LingeringPotion => {
                        Some(projectile_kind::SPLASH_POTION)
                    }
                    EntityKind::WindCharge | EntityKind::BreezeWindCharge => {
                        Some(projectile_kind::WIND_CHARGE)
                    }
                    EntityKind::Tnt => Some(projectile_kind::PRIMED_TNT),
                    EntityKind::FishingBobber => Some(projectile_kind::FISHING_BOBBER),
                    EntityKind::LargeFireball => Some(projectile_kind::FIREBALL),
                    EntityKind::SmallFireball => Some(projectile_kind::SMALL_FIREBALL),
                    EntityKind::ShulkerBullet => Some(projectile_kind::SHULKER_BULLET),
                    EntityKind::DragonFireball => Some(projectile_kind::DRAGON_FIREBALL),
                    _ => None,
                };
                if let Some(kind) = pkind {
                    if near_any(e.pos.x, e.pos.z, UHC_PROJ_NEAR_DIST_SQ) {
                        projs.push(ProjectileSample {
                            tick: m.rel_tick,
                            entity_id: e.eid as u32,
                            kind,
                            dim: bnd.dim,
                            x: (e.pos.x - m.offset_x as f64) as f32,
                            y: e.pos.y as f32,
                            z: (e.pos.z - m.offset_z as f64) as f32,
                            yaw: e.y_rot,
                            pitch: e.x_rot,
                        });
                    }
                    continue;
                }

                if let EntData::Boat(boat) = &e.data {
                    // Boats with active passengers sample at 10 Hz (every 2 ticks) and bypass the
                    // ambient mob cap so riding a boat is always visible and silky smooth in 3D replays.
                    let has_rider = !e.passengers.is_empty();
                    let sample_boat = if has_rider {
                        m.rel_tick % 2 == 0
                    } else {
                        sample_mobs && mobs.len() < m.max_mobs
                    };
                    if sample_boat
                        && (has_rider || near_any(e.pos.x, e.pos.z, UHC_MOB_NEAR_DIST_SQ))
                    {
                        let mut flags: u8 = 0;
                        if boat.hurt_time > 0 {
                            flags |= mob_flags::HURT;
                        }
                        if e.remaining_fire_ticks > 0 {
                            flags |= mob_flags::ON_FIRE;
                        }
                        if boat.paddle_left {
                            flags |= mob_flags::PADDLE_LEFT;
                        }
                        if boat.paddle_right {
                            flags |= mob_flags::PADDLE_RIGHT;
                        }
                        mobs.push(MobSample {
                            tick: m.rel_tick,
                            entity_id: e.eid as u32,
                            kind: mob_kind::from_boat_type_name(boat.type_name()),
                            dim: bnd.dim,
                            x: (e.pos.x - m.offset_x as f64) as f32,
                            y: e.pos.y as f32,
                            z: (e.pos.z - m.offset_z as f64) as f32,
                            yaw: e.y_rot,
                            hp_half: 1,
                            max_hp_half: 1,
                            flags,
                        });
                    }
                    continue;
                }

                if sample_mobs && mobs.len() < m.max_mobs {
                    let mob_near_dist_sq = if bnd.dim == dimension::OVERWORLD {
                        UHC_MOB_NEAR_OVERWORLD_DIST_SQ
                    } else {
                        UHC_MOB_NEAR_DIST_SQ
                    };
                    match &e.data {
                        EntData::Mob(mob) => {
                            if mob.living.is_dead_or_dying() {
                                continue;
                            }
                            let Some(kind) = mob_kind::from_type_name(mob.type_name()) else {
                                // In UHC/multiplayer, skip ambient passive mobs (pigs/sheep/etc.)
                                // unless PvE mode explicitly wants generic mobs.
                                if m.proximity_filter_entities {
                                    continue;
                                }
                                // Fall through for PvE generic mobs below.
                                if !near_any(e.pos.x, e.pos.z, mob_near_dist_sq) {
                                    continue;
                                }
                                let feet = e.feet_pos();
                                let hp_half = mob.living.health.clamp(0.0, 255.0).round() as u8;
                                let max_hp = mob.living.attributes.value_now("max_health") as f32;
                                let max_hp_half = max_hp.clamp(1.0, 255.0).round() as u8;
                                let mut flags: u8 = 0;
                                if mob.living.hurt_time > 0 {
                                    flags |= mob_flags::HURT;
                                }
                                if mob.variant.is_baby() {
                                    flags |= mob_flags::BABY;
                                }
                                if e.remaining_fire_ticks > 0 {
                                    flags |= mob_flags::ON_FIRE;
                                }
                                mobs.push(MobSample {
                                    tick: m.rel_tick,
                                    entity_id: e.eid as u32,
                                    kind: mob_kind::GENERIC,
                                    dim: bnd.dim,
                                    x: (feet.x - m.offset_x as f64) as f32,
                                    y: feet.y as f32,
                                    z: (feet.z - m.offset_z as f64) as f32,
                                    yaw: e.y_rot,
                                    hp_half,
                                    max_hp_half,
                                    flags,
                                });
                                continue;
                            };
                            if !near_any(e.pos.x, e.pos.z, mob_near_dist_sq) {
                                continue;
                            }
                            let feet = e.feet_pos();
                            let hp_half = mob.living.health.clamp(0.0, 255.0).round() as u8;
                            let max_hp = mob.living.attributes.value_now("max_health") as f32;
                            let max_hp_half = max_hp.clamp(1.0, 255.0).round() as u8;
                            let mut flags: u8 = 0;
                            if mob.living.hurt_time > 0 {
                                flags |= mob_flags::HURT;
                            }
                            if mob.variant.is_baby() {
                                flags |= mob_flags::BABY;
                            }
                            if e.remaining_fire_ticks > 0 {
                                flags |= mob_flags::ON_FIRE;
                            }
                            mobs.push(MobSample {
                                tick: m.rel_tick,
                                entity_id: e.eid as u32,
                                kind,
                                dim: bnd.dim,
                                x: (feet.x - m.offset_x as f64) as f32,
                                y: feet.y as f32,
                                z: (feet.z - m.offset_z as f64) as f32,
                                yaw: e.y_rot,
                                hp_half,
                                max_hp_half,
                                flags,
                            });
                        }
                        EntData::Dragon(dragon) => {
                            if dragon.health <= 0.0 {
                                continue;
                            }
                            let mut flags: u8 = 0;
                            if e.remaining_fire_ticks > 0 {
                                flags |= mob_flags::ON_FIRE;
                            }
                            mobs.push(MobSample {
                                tick: m.rel_tick,
                                entity_id: e.eid as u32,
                                kind: mob_kind::ENDER_DRAGON,
                                dim: bnd.dim,
                                x: (e.pos.x - m.offset_x as f64) as f32,
                                y: e.pos.y as f32,
                                z: (e.pos.z - m.offset_z as f64) as f32,
                                yaw: e.y_rot,
                                hp_half: dragon.health.clamp(0.0, 255.0).round() as u8,
                                max_hp_half: 200,
                                flags,
                            });
                        }
                        _ => {}
                    }
                }
            }
        }

        if let Some(run) = server.0.services.replay.runs.get_mut(&m.key) {
            for (u, dim) in dim_updates {
                run.last_player_dim.insert(u, dim);
            }
            for pose in poses {
                run.recorder.push_pose(pose);
            }
            for (slot, hud) in hud_updates {
                run.recorder.sample_hud(m.rel_tick, slot, hud);
            }
            for (slot, state_id, mut inv, metas) in inv_updates {
                for (dst, cn, det, glint) in metas {
                    let mid = run.recorder.intern_item_meta(&cn, &det, glint);
                    inv[dst].meta_id = mid;
                }
                run.recorder
                    .record_inventory_snapshot(m.rel_tick, slot, state_id, inv);
            }
            for (dim, bx, bz, bsz) in border_samples {
                run.recorder.sample_border_dim(m.rel_tick, dim, bx, bz, bsz);
            }
            for pr in projs {
                run.recorder.push_projectile(pr);
            }
            for mb in mobs {
                run.recorder.push_mob(mb);
            }
            if run.v8 {
                fidelity::sample(server, &m.key);
                let worlds = &server.0.worlds.levels;
                let run = server.0.services.replay.runs.get_mut(&m.key).unwrap();
                run.recorder.journal_tick(m.rel_tick, run.levels.iter().map(|b| {
                    worlds[b.level_id.0 as usize].world.replay_deltas.slot_deltas(b.sink_id)
                }));
            }
        }
    }
    live::tick(server);
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::BlockState;

    #[test]
    fn effective_upload_base_routes_generic_modes() {
        assert_eq!(
            effective_upload_base("https://replays.example.com/api/pve-replay", "uhc"),
            "https://replays.example.com/api/uhc-replay"
        );
        assert_eq!(
            effective_upload_base("https://replays.example.com/api/arena-replay/", "uhc"),
            "https://replays.example.com/api/uhc-replay"
        );
        assert_eq!(
            effective_upload_base("https://replays.example.com/api/pve-replay", "arena"),
            "https://replays.example.com/api/arena-replay"
        );
        assert_eq!(
            effective_upload_base("https://replays.example.com/api/uhc-replay", "uhc"),
            "https://replays.example.com/api/uhc-replay"
        );
    }

    #[test]
    fn build_live_arena_rewinds_precapture_deltas_across_dimensions() {
        // Build a synthetic chunk at (0, 0) in Overworld and (1, -1) in Nether.
        // Suppose at tick 0 block (3, 64, 5) in Overworld was STONE (1), then at tick 10
        // a player broke it to AIR (0), then at tick 12 they placed COBBLESTONE (14),
        // and the chunk was captured at tick 15 (seeing COBBLESTONE = 14).
        let mut ow_sec = Section::empty();
        ow_sec.set_block(3, 0, 5, BlockState(14)); // y = 64 => sy = 4, ly = 0
        let mut ow_sections = vec![None; 24]; // min_y = -64 => sy = 4 is index 8
        ow_sections[8] = Some(Arc::new(ow_sec));

        let mut nether_sec = Section::empty();
        nether_sec.set_block(2, 1, 4, BlockState(0)); // mined netherrack at y = 65 (sy = 4, ly = 1)
        let mut nether_sections = vec![None; 16]; // min_y = 0 => sy = 4 is index 4
        nether_sections[4] = Some(Arc::new(nether_sec));

        let mut capture = LiveWorldCapture::default();
        capture.chunks.insert(
            (dimension::OVERWORLD, 0, 0),
            CapturedLiveChunk {
                dim: dimension::OVERWORLD,
                cx: 0,
                cz: 0,
                min_y: -64,
                captured_at_tick: 15,
                sections: ow_sections,
            },
        );
        capture.chunks.insert(
            (dimension::NETHER, 1, -1),
            CapturedLiveChunk {
                dim: dimension::NETHER,
                cx: 1,
                cz: -1,
                min_y: 0,
                captured_at_tick: 30,
                sections: nether_sections,
            },
        );

        let deltas = vec![
            BlockDelta {
                tick: 10,
                dim: dimension::OVERWORLD,
                x: 3,
                y: 64,
                z: 5,
                old_state: 1,
                new_state: 0,
            },
            BlockDelta {
                tick: 12,
                dim: dimension::OVERWORLD,
                x: 3,
                y: 64,
                z: 5,
                old_state: 0,
                new_state: 14,
            },
            // Post-capture delta (tick 25 > 15) must NOT be rewound!
            BlockDelta {
                tick: 25,
                dim: dimension::OVERWORLD,
                x: 3,
                y: 64,
                z: 5,
                old_state: 14,
                new_state: 42,
            },
            // Nether block mined at tick 20 <= capture tick 30 (chunk (1,-1) => wx = 16+2=18, wz = -16+4=-12)
            BlockDelta {
                tick: 20,
                dim: dimension::NETHER,
                x: 18,
                y: 65,
                z: -12,
                old_state: 87,
                new_state: 0,
            },
        ];

        let arena = build_live_arena(4700, &capture, &deltas);
        assert_eq!(arena.chunks.len(), 2);

        let ow = arena
            .chunks
            .iter()
            .find(|c| c.dim == dimension::OVERWORLD && c.cx == 0 && c.cz == 0)
            .expect("overworld chunk");
        let ow_vox = ow.sections[0].to_voxels();
        // Exact tick-0 state restored: STONE (1), not 14 and not 42!
        assert_eq!(ow_vox[(0 << 8) | (5 << 4) | 3], 1);

        let ne = arena
            .chunks
            .iter()
            .find(|c| c.dim == dimension::NETHER && c.cx == 1 && c.cz == -1)
            .expect("nether chunk");
        let ne_vox = ne.sections[0].to_voxels();
        // Exact tick-0 netherrack (87) restored even though captured chunk was air!
        assert_eq!(ne_vox[(1 << 8) | (4 << 4) | 2], 87);
    }

    #[test]
    fn uhc_50p_60min_scale_size_and_perf_budget() {
        // Realistic 60-minute (72,000 ticks), 50-player multi-dimension UHC budget test:
        // - 50 players, surviving linearly over 60 minutes (~25 avg alive), 4 Hz calm + 20 Hz
        //   combat bursts (~20% of ticks in combat) => ~600k poses.
        // - 30,000 block deltas across Overworld + Nether.
        // - 400 realistic terrain chunks (320 Overworld + 80 Nether, 6 non-air sections each).
        let t0 = std::time::Instant::now();
        let region = ReplayRegion {
            min_x: -1000,
            max_x: 1000,
            min_y: -64,
            max_y: 319,
            min_z: -1000,
            max_z: 1000,
        };
        let mut rec = MatchRecorder::new_normalized(
            0,
            4700,
            "uhc-bench-50p".into(),
            "uhc".into(),
            1_796_200_000_000,
            region,
            0,
            0,
            r#"{"kind":"uhc","team_mode":"rTo2","world_size":2000,"players":50,"kills":49}"#.into(),
        );
        for i in 0..50u16 {
            let mut u = [0u8; 16];
            u[0] = i as u8;
            rec.intern_player(u, &format!("Player{i:02}"), 0xef4444);
        }
        rec.sample_border_dim(0, dimension::OVERWORLD, 0.0, 0.0, 2000.0);
        rec.sample_border_dim(0, dimension::NETHER, 0.0, 0.0, 250.0);
        rec.sample_border_dim(54_000, dimension::OVERWORLD, 0.0, 0.0, 400.0);

        // Simulate adaptive poses across 72,000 ticks (60 min) with 50 players.
        for tick in 0..72_000u32 {
            let alive_count = (50 - (tick / 1_500)).max(2) as u16;
            let calm_tick = tick % UHC_CALM_POSE_STRIDE == 0;
            // Final 12 minutes = meetup combat at 20 Hz for remaining players.
            let meetup_burst = tick >= 57_600;
            if !calm_tick && !meetup_burst {
                continue;
            }
            for slot in 0..alive_count {
                let in_nether = tick >= 18_000 && tick < 36_000 && (slot % 3 == 0);
                let dim = if in_nether {
                    dimension::NETHER
                } else {
                    dimension::OVERWORLD
                };
                let angle = (slot as f32) * 0.4 + (tick as f32) * 0.0005;
                let radius = if meetup_burst { 60.0 } else { 450.0 - (tick as f32) * 0.005 };
                rec.push_pose(PoseSample {
                    tick,
                    slot,
                    x: angle.cos() * radius,
                    y: if in_nether { 68.0 } else { 64.0 + ((tick / 40) % 4) as f32 },
                    z: angle.sin() * radius,
                    yaw: (angle * 57.3) % 360.0,
                    pitch: 0.0,
                    flags: pose_flags::with_dim(pose_flags::ALIVE | pose_flags::SPRINTING, dim),
                    hp_half: 20,
                    absorption: 0,
                    held_item: 830,
                    off_hand: 1120,
                    armor: [860, 861, 862, 863],
                });
            }
        }

        // Simulate 30,000 block deltas (mining, trees, lava/water, cobble towers).
        let mut deltas = Vec::with_capacity(30_000);
        for i in 0..30_000u32 {
            let dim = if i % 5 == 0 {
                dimension::NETHER
            } else {
                dimension::OVERWORLD
            };
            deltas.push(BlockDelta {
                tick: i * 2,
                dim,
                x: ((i as i32 * 37) % 1600) - 800,
                y: 20 + (i % 50) as i16,
                z: ((i as i32 * 53) % 1600) - 800,
                old_state: 1,
                new_state: 0,
            });
        }

        let replay = rec.finalize(deltas, 72_000, false);
        let pose_count = replay.poses.len();
        let rep_gz = replay.encode_gzip().expect("encode 50p UHC replay");
        let rep_elapsed = t0.elapsed();

        // Simulate 400 realistic terrain chunks (320 OW + 80 Nether, 6 layered sections each).
        let t1 = std::time::Instant::now();
        let mut capture = LiveWorldCapture::default();
        let mut stone_sec = Section::empty();
        for y in 0..16 {
            for z in 0..16 {
                for x in 0..16 {
                    let st = if y == 15 { 9 } else if y > 12 { 10 } else { 1 };
                    stone_sec.set_block(x, y, z, BlockState(st));
                }
            }
        }
        let shared_sec = Arc::new(stone_sec);
        let mut template_secs = vec![None; 24];
        for s in template_secs.iter_mut().take(9).skip(3) {
            *s = Some(Arc::clone(&shared_sec));
        }
        for i in 0..400i32 {
            let (dim, cx, cz) = if i < 320 {
                (dimension::OVERWORLD, (i % 20) - 10, (i / 20) - 8)
            } else {
                let ni = i - 320;
                (dimension::NETHER, (ni % 10) - 5, (ni / 10) - 4)
            };
            capture.chunks.insert(
                (dim, cx, cz),
                CapturedLiveChunk {
                    dim,
                    cx,
                    cz,
                    min_y: if dim == dimension::NETHER { 0 } else { -64 },
                    captured_at_tick: 0,
                    sections: template_secs.clone(),
                },
            );
        }
        let arena = beichen_state::replay::build_live_arena_with_poses(
            4700,
            &capture,
            &replay.deltas,
            &replay.poses,
        );
        let arena_gz = arena.encode_gzip().expect("encode 400-chunk UHC arena");
        let arena_elapsed = t1.elapsed();

        eprintln!(
            "UHC 50p 60m bench: poses={} deltas={} replay_gz={}KB ({:?}) | chunks={} arena_gz={}KB ({:?})",
            pose_count,
            replay.deltas.len(),
            rep_gz.len() / 1024,
            rep_elapsed,
            arena.chunks.len(),
            arena_gz.len() / 1024,
            arena_elapsed
        );

        // Must fit comfortably under remote UHC upload budgets (32 MB replay, 64 MB arena).
        assert!(pose_count > 300_000 && pose_count < beichen_replay::MAX_POSES);
        assert!(rep_gz.len() < 16 * 1024 * 1024, "replay_gz too large: {} bytes", rep_gz.len());
        assert!(arena_gz.len() < 16 * 1024 * 1024, "arena_gz too large: {} bytes", arena_gz.len());
    }

    #[test]
    fn replays_under_15_seconds_are_cancelled() {
        assert!(is_replay_too_short(0, ""));
        assert!(is_replay_too_short(299, r#"{"elapsed_ms":20000}"#));
        assert!(is_replay_too_short(400, r#"{"elapsed_ms":14999}"#));
        assert!(is_replay_too_short(400, r#"{"elapsed_ms":0}"#));
        assert!(!is_replay_too_short(300, r#"{"elapsed_ms":15000}"#));
        assert!(!is_replay_too_short(300, ""));
        let win = r#"{"won":true,"result":"won","winner":"Blue","game_id":"83bd9c86-6b59-43d8-a00c-08f02bc84d38","elapsed_ms":5000}"#;
        assert!(!is_replay_too_short(100, win));
        assert!(is_replay_too_short(0, win));
        assert!(is_replay_too_short(100, r#"{"won":true,"result":"won","winner":"Blue"}"#));
    }

    #[test]
    fn seed_only_tick0_diff_captures_only_pre_match_edits() {
        let _ = mc_data::init_from_env();
        let _ = mc_worldgen::init();
        if !mc_worldgen::is_initialized() {
            return;
        }
        let seed = 424242i64;
        let cache = Arc::new(mc_worldgen::chunkgen::GenCache::new_with(
            seed,
            false,
            mc_worldgen::chunkgen::DecoOrder::ClaimOrWait,
        ));
        let mut drv = mc_worldgen::chunkgen::GenDriver::new(cache, "overworld", None, -64, 384);
        drv.set_shape_updater(Some(Arc::new(
            beichen_world::worldgen_shape::HostShapeUpdater::new("minecraft:overworld", seed),
        )));
        let pos = mc_data::math::ChunkPos::new(0, 0);
        let (mut chunk, _) = drv
            .generate_with(pos, |proto, _, _| beichen_world::chunkgen::proto_to_chunk(pos, proto))
            .expect("generate chunk (0,0)");

        // Simulate hosta filling 16 blocks at Y=62 with stone (state 1) before match start.
        let fill_state = mc_data::block::BlockState(1);
        let mut expected_changes = 0usize;
        for lx in 0..16i32 {
            let bpos = mc_data::math::BlockPos::new(lx, 62, 0);
            let prev = chunk.get_block(bpos);
            if prev != fill_state {
                chunk.set_block(bpos, fill_state);
                expected_changes += 1;
            }
        }
        assert!(expected_changes > 0);

        let mut pre_capture = LiveWorldCapture::default();
        pre_capture.chunks.insert(
            (dimension::OVERWORLD, 0, 0),
            CapturedLiveChunk {
                dim: dimension::OVERWORLD,
                cx: 0,
                cz: 0,
                min_y: -64,
                captured_at_tick: 0,
                sections: chunk.sections.clone(),
            },
        );
        let diffs = beichen_state::replay::diff_pre_match_capture_against_seed(
            [seed, 0, 0],
            &pre_capture,
        );
        assert_eq!(diffs.len(), expected_changes, "only hosta's pre-match edited blocks should emit tick-0 deltas");
        for d in &diffs {
            assert_eq!(d.tick, 0);
            assert_eq!(d.dim, dimension::OVERWORLD);
            assert_eq!(d.y, 62);
            assert_eq!(d.z, 0);
            assert_eq!(d.new_state, fill_state.0);
        }
    }
}
