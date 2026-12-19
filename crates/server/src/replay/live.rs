//! A phase arms one publisher on the owning recording. Only section references and
//! bounded samples cross the tick boundary; neither worker holds server state.
mod spool;
mod terrain;

use super::{ActiveRunReplay, CapturedLiveChunk, ReplayLevelBinding, Server, sample_player_pose};
use beichen_replay::MAX_DELTAS;
use crossbeam_channel::Sender;
use mc_data::math::ChunkPos;
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};

const INTERVAL: u32 = 5;
const TILE_BUDGET: usize = 64;
const MAX_EVENTS: usize = 4096;
const MAX_BLOCKS: usize = 16_384;

#[derive(Deserialize)]
struct Phase {
    world: String,
    dim: u8,
    x: f64,
    z: f64,
    radius: f64,
    lobby: bool,
    game_id: String,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Arena(u8, f64, f64, f64);

impl Arena {
    fn contains(self, x: f64, z: f64) -> bool {
        (x - self.1).abs() <= self.3 && (z - self.2).abs() <= self.3
    }

    fn chunks(self) -> (i32, i32, i32, i32) {
        let chunk = |x: f64| (x.floor() as i32) >> 4;
        (chunk(self.1 - self.3), chunk(self.2 - self.3),
         chunk(self.1 + self.3), chunk(self.2 + self.3))
    }
}

#[derive(Serialize)]
struct Player {
    slot: u16,
    name: String,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
    hp: f32,
    flags: u16,
    team: u32,
    held: u16,
    dim: u8,
}

#[derive(Serialize)]
struct Event {
    tick: u32,
    kind: &'static str,
    slot: u16,
    other: u16,
    amount: f32,
}

type Block = (u8, i32, i16, i32, u16, u16);
type Border = (u8, f64, f64, f64);

struct Frame {
    archive_tick: u32,
    tick: u32,
    kind: &'static str,
    players: Vec<Player>,
    blocks: Vec<Block>,
    border: Border,
    tiles: Vec<CapturedLiveChunk>,
    events: Vec<Event>,
}

struct Publisher {
    binding: ReplayLevelBinding,
    arena: Arena,
    tx: Sender<Frame>,
    start: Option<u32>,
    next: u32,
    cursor: usize,
    scan: i32,
    sent: FxHashSet<(i32, i32)>,
    visible: FxHashSet<u16>,
    events: Vec<Event>,
    failed: bool,
}

pub(super) fn phase(server: &mut Server, run_id: &str, label: &str) {
    let replay = &mut server.0.services.replay;
    let Some(run) = replay.runs.get_mut(run_id) else { return };
    if !run.v8 || run.live.is_some() || run.recorder.offset_x != 0 || run.recorder.offset_z != 0 {
        return;
    }
    let (Some((url, secret)), Some(uploader)) = (
        replay.live_destination.clone(), replay.uploader.clone(),
    ) else { return };
    if url.trim().is_empty() || secret.trim().is_empty() || secret.chars().any(char::is_control) {
        return;
    }
    let Ok(p) = serde_json::from_str::<Phase>(label) else { return };
    let valid_id = |s: &str| s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'));
    if !(3..=96).contains(&run_id.len()) || !valid_id(run_id)
        || !(1..=128).contains(&p.game_id.len()) || !valid_id(&p.game_id)
        || p.world.is_empty() || p.radius <= 0.0 || p.radius > 4096.0
        || p.x.abs() + p.radius > 30_000_000.0 || p.z.abs() + p.radius > 30_000_000.0 {
        return;
    }
    // A logical dimension is not a world identity: e.g. two surface worlds.
    let Some(&binding) = run.levels.iter().find(|b| {
        let level = &server.0.worlds.levels[b.level_id.0 as usize];
        (p.lobby || b.dim == p.dim) && (level.dimension_name == p.world
            || beichen_state::world_names::world_name_of(&level.dimension) == p.world)
    }) else {
        tracing::warn!(%run_id, "live phase has no matching bound world");
        return;
    };
    let arena = Arena(binding.dim, p.x, p.z, p.radius);
    let destination = spool::Destination {
        url, secret, uploader, root: replay.out_dir.join("live"),
        run_id: run_id.to_owned(), game_id: p.game_id, world: p.world, arena,
    };
    let Some(tx) = spool::start(destination) else { return };
    run.live = Some(Box::new(Publisher {
        binding, arena, tx, start: None, next: 0, cursor: 0, scan: 0,
        sent: FxHashSet::default(), visible: FxHashSet::default(), events: Vec::new(), failed: false,
    }));
}

pub(super) fn event(run: &mut ActiveRunReplay, now_tick: u64, kind: &'static str, slot: u16, other: u16, amount: f32) {
    let Some(live) = run.live.as_deref_mut().and_then(|v| v.downcast_mut::<Publisher>()) else { return };
    let Some(start) = live.start else { return };
    if !live.visible.contains(&slot) { return; }
    if live.events.len() == MAX_EVENTS {
        live.failed = true;
        return;
    }
    live.events.push(Event {
        tick: run.recorder.rel_tick(now_tick).saturating_sub(start), kind, slot,
        other: if live.visible.contains(&other) { other } else { u16::MAX }, amount,
    });
}

pub(super) fn tick(server: &mut Server) {
    pump(server, None);
}

pub(super) fn finish(server: &mut Server, run_id: &str, cancel: bool) {
    pump(server, Some((run_id, if cancel { "cancel" } else { "finish" })));
}

fn pump(server: &mut Server, terminal: Option<(&str, &'static str)>) {
    let now = server.0.core.tick_count;
    for (id, run) in &mut server.0.services.replay.runs {
        if terminal.is_some_and(|(key, _)| id != key) { continue; }
        let Some(live) = run.live.as_deref_mut().and_then(|v| v.downcast_mut::<Publisher>()) else { continue };
        let archive_tick = run.recorder.rel_tick(now);
        if terminal.is_none() && !live.failed && archive_tick < live.next { continue; }
        if terminal.is_some() && live.start.is_none() {
            run.live = None;
            continue;
        }
        let binding = live.binding;
        let arena = live.arena;
        let level = &mut server.0.worlds.levels[binding.level_id.0 as usize];
        let world = &mut level.world;
        let mut players = Vec::new();
        let mut tiles = Vec::new();
        let mut blocks = Vec::new();
        let tick = archive_tick.saturating_sub(live.start.unwrap_or(archive_tick));
        let delta = world.replay_deltas.slot_deltas(binding.sink_id);
        if delta.len() >= MAX_DELTAS || delta.len() < live.cursor {
            live.failed = true;
        } else if live.start.is_some() {
            // Process only previously snapshotted chunks. A new tile already includes
            // everything through this tick, even writes made earlier in this tick.
            for d in &delta[live.cursor..] {
                if live.sent.contains(&(d.x >> 4, d.z >> 4)) && arena.contains(d.x.into(), d.z.into()) {
                    if blocks.len() == MAX_BLOCKS { live.failed = true; break; }
                    blocks.push((binding.dim, d.x, d.y, d.z, d.new_state, d.old_state));
                }
            }
        }
        live.cursor = delta.len();
        live.visible.clear();
        for p in server.0.players.players.values() {
            if p.level != binding.level_id || p.gamemode == 3 || p.dead || !arena.contains(p.pos.x, p.pos.z) {
                continue;
            }
            let Some(slot) = run.recorder.slot_of(p.identity.uuid.as_bytes()) else { continue };
            if players.len() == 512 { live.failed = true; break; }
            let entry = &run.recorder.roster()[slot as usize];
            let pose = sample_player_pose(p, tick, slot, binding.dim, 0, 0);
            players.push(Player {
                slot, name: p.identity.name.clone(), x: p.pos.x, y: p.pos.y, z: p.pos.z,
                yaw: pose.yaw, pitch: pose.pitch, hp: p.health.max(0.0), flags: pose.flags,
                team: entry.team_color_rgb & 0xffffff, held: pose.held_item, dim: binding.dim,
            });
            live.visible.insert(slot);
        }
        if live.start.is_none() && players.is_empty() && !live.failed {
            // A phase callback can precede teleport completion.
            continue;
        }
        let chunk = |p: &Player| ((p.x.floor() as i32) >> 4, (p.z.floor() as i32) >> 4);
        if live.start.is_none() && !live.failed && players.iter().any(|p| {
            let (cx, cz) = chunk(p);
            !world.chunks.contains_key(&ChunkPos::new(cx, cz))
        }) { continue; }
        let (x0, z0, x1, z1) = arena.chunks();
        let count = (x1 - x0 + 1) * (z1 - z0 + 1);
        let scan_count = if live.sent.len() == count as usize { 0 } else { count.min(TILE_BUDGET as i32) };
        let mut capture = |cx: i32, cz: i32| {
            if cx < x0 || cx > x1 || cz < z0 || cz > z1 || live.sent.contains(&(cx, cz)) { return; }
            let Some(lc) = world.chunks.get(&ChunkPos::new(cx, cz)) else { return };
            live.sent.insert((cx, cz));
            world.replay_deltas.allow_chunk(binding.sink_id, cx, cz);
            tiles.push(CapturedLiveChunk {
                dim: binding.dim, cx, cz, min_y: world.range.min_y, captured_at_tick: tick,
                sections: lc.chunk.sections.clone(),
            });
        };
        for p in &players {
            let (cx, cz) = chunk(p);
            capture(cx, cz);
        }
        // Prioritize adjacent sections before the bounded background scan.
        if scan_count > 0 {
            for p in players.iter().take(8) {
                let (cx, cz) = chunk(p);
                for z in cz - 1..=cz + 1 {
                    for x in cx - 1..=cx + 1 { capture(x, z); }
                }
            }
        }
        // Revisit unavailable chunks without forcing loads.
        for _ in 0..scan_count {
            let i = live.scan;
            live.scan = (i + 1) % count;
            capture(x0 + i % (x1 - x0 + 1), z0 + i / (x1 - x0 + 1));
        }
        if live.sent.len() > super::MAX_LIVE_CHUNKS { live.failed = true; }
        // Reserve the last queue slot for an explicit cancellation. Dropping
        // a recorder on shutdown, in contrast, must leave a resumable tail.
        if terminal.is_none() && live.tx.len() >= spool::FRAME_CAPACITY - 1 {
            live.failed = true;
        }
        let b = &level.border;
        let kind = if live.failed { "cancel" } else if let Some((_, end)) = terminal { end }
            else if live.start.is_none() { "start" } else { "batch" };
        let frame = Frame {
            archive_tick, tick, kind, players, blocks, tiles,
            border: (binding.dim, b.center_x, b.center_z, b.size),
            events: std::mem::take(&mut live.events),
        };
        live.next = archive_tick.saturating_add(INTERVAL);
        if (live.failed && live.start.is_none()) || live.tx.try_send(frame).is_err() {
            tracing::warn!(run_id = %id, "live publisher stopped: capture or queue budget exhausted");
            run.live = None;
        } else if terminal.is_some() || live.failed {
            run.live = None;
        } else {
            live.start.get_or_insert(archive_tick);
        }
    }
}
