//! Tick phase constants, dynamic plugin `tick-section` label interning, and
//! lock-free watchdog / profiler-tag atomics shared across state, profiling,
//! and the tick loop.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use mc_data::math::BlockPos;

/// The historical fixed pace. `/tick rate` paces through `ServerCore.tickrate`
/// ([`crate::tickrate::TickRateManager::pace`]); at the default 20 TPS that is
/// byte-identical to this value, which the pacing test asserts.
pub const TICK: Duration = Duration::from_millis(50);

/// Probe phases (`Server.tick` sections + world-tick drains).
pub mod phase {
    pub const EVENTS: u8 = 1;
    pub const CHUNK_IO: u8 = 2;
    pub const WORLD_BORDER: u8 = 3;
    pub const PLAYER_TICK: u8 = 4;
    pub const ENTITY_SYNC: u8 = 5;
    pub const WORLD_HOUSEKEEPING: u8 = 6;
    pub const SCHEDULED_TICKS: u8 = 7;
    pub const BLOCK_UPDATES: u8 = 8;
    /// `level_events` drain → `ClientboundLevelEventPacket` fanout
    /// (registered right after the scheduled/random tick sections).
    pub const LEVEL_EVENT_FLUSH: u8 = 15;
    /// `EffectQueue::cross_level` drain — `CrossLevelOp` moves after GAME_HOOK.
    pub const CROSS_LEVEL: u8 = 16;
    /// End-of-tick 3D replay sampling & anticheat pose recording.
    pub const REPLAY: u8 = 19;
    /// End-of-tick console/RCON deferred command execution (`run_deferred_commands`).
    pub const DEFERRED_COMMANDS: u8 = 20;
    /// End-of-tick deferred packet flush (`drop(flush_scope)`).
    pub const NET_FLUSH: u8 = 21;
    /// `forEachBlockTickingChunk` → `tickChunk` (random ticks).
    pub const RANDOM_TICKS: u8 = 14;
    /// `ServerChunkCache.tickChunks` → `NaturalSpawner.spawnForChunk`.
    pub const NATURAL_SPAWN: u8 = 17;
    /// Brewing-stand / furnace / block-entity ticks.
    pub const BLOCK_ENTITIES: u8 = 18;
    /// `region_jobs::tick` — paced block-write queues (always registered).
    pub const REGION_JOBS: u8 = 26;
    /// `ServerLevel.tick`'s `emptyTime` step.
    pub const EMPTY_TIME: u8 = 27;
    /// `ServerLevel.runBlockEvents`: queued piston `blockEvent`s.
    pub const BLOCK_EVENTS: u8 = 28;
    pub const LIGHT_FLUSH: u8 = 9;
    pub const HEALTH: u8 = 10;
    pub const ENTITIES: u8 = 11;
    pub const GAME_HOOK: u8 = 12;
    pub const PLUGINS: u8 = 13;
    /// Datapack `#minecraft:tick` / `#minecraft:load` and `/schedule` timer queue.
    pub const FUNCTIONS: u8 = 22;

    /// The phase's display name — owned because dynamic `tick-section`
    /// labels live in the [`super::label`] registry, not in this table.
    pub fn name(p: u8) -> String {
        match p {
            EVENTS => "events".into(),
            CHUNK_IO => "chunk-io".into(),
            WORLD_BORDER => "world-border".into(),
            PLAYER_TICK => "player-tick".into(),
            ENTITY_SYNC => "entity-sync".into(),
            WORLD_HOUSEKEEPING => "world-housekeeping".into(),
            SCHEDULED_TICKS => "world-ticks".into(),
            BLOCK_UPDATES => "block-updates".into(),
            LIGHT_FLUSH => "light-flush".into(),
            REGION_JOBS => "region-jobs".into(),
            EMPTY_TIME => "empty-time".into(),
            BLOCK_EVENTS => "block-events".into(),
            HEALTH => "health".into(),
            ENTITIES => "entities".into(),
            RANDOM_TICKS => "random-ticks".into(),
            NATURAL_SPAWN => "natural-spawn".into(),
            BLOCK_ENTITIES => "block-entities".into(),
            GAME_HOOK => "game-hook".into(),
            LEVEL_EVENT_FLUSH => "level-event-flush".into(),
            CROSS_LEVEL => "cross-level".into(),
            REPLAY => "replay".into(),
            DEFERRED_COMMANDS => "deferred-commands".into(),
            NET_FLUSH => "net-flush".into(),
            PLUGINS => "plugins".into(),
            FUNCTIONS => "functions".into(),
            _ => super::label::name_of(p),
        }
    }
}

/// Dynamic phase ids for plugin `tick-section` labels.
pub mod label {
    use std::sync::RwLock;

    /// First interned label id — one past the fixed phase ids.
    pub const FIRST: u8 = 32;
    /// Last interned label id — slot 63 of the label table, always "other".
    pub const OTHER: u8 = 95;
    /// Upper bound of the dynamic range (`FIRST..=OTHER`).
    pub const LAST: u8 = OTHER;
    /// Slot count of the profiler tables (fixed phases 0..=31, labels after).
    pub const SLOTS: usize = 96;

    static NAMES: RwLock<Vec<String>> = RwLock::new(Vec::new());

    /// The phase id of `name` — interned on first use (`label::OTHER` once 63 labels exist).
    pub fn section(name: &str) -> u8 {
        {
            let names = NAMES.read().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = names.iter().position(|n| n == name) {
                return FIRST + i as u8;
            }
        }
        let mut names = NAMES.write().unwrap_or_else(|e| e.into_inner());
        if names.len() >= (OTHER - FIRST) as usize {
            return OTHER;
        }
        if let Some(i) = names.iter().position(|n| n == name) {
            return FIRST + i as u8;
        }
        names.push(name.to_string());
        FIRST + (names.len() - 1) as u8
    }

    /// `phase::name`'s dynamic branch.
    pub fn name_of(id: u8) -> String {
        if id == OTHER {
            return "other".into();
        }
        if !(FIRST..OTHER).contains(&id) {
            return "unknown".into();
        }
        let names = NAMES.read().unwrap_or_else(|e| e.into_inner());
        names
            .get((id - FIRST) as usize)
            .cloned()
            .unwrap_or_else(|| "unknown".into())
    }

    /// `phase id → name` legend for the profile report's `phase_names`.
    pub fn legend() -> Vec<(u8, String)> {
        let names = NAMES.read().unwrap_or_else(|e| e.into_inner());
        names
            .iter()
            .enumerate()
            .map(|(i, n)| (FIRST + i as u8, n.clone()))
            .chain(std::iter::once((OTHER, "other".to_string())))
            .collect()
    }
}

/// Sub-phase work probe: what the tick thread is doing *inside* the current phase.
pub mod work {
    pub const NONE: u8 = 0;
    pub const SPAWN_DRAIN: u8 = 1;
    pub const ENTITY_TICK: u8 = 2;
    pub const DEAD_SWEEP: u8 = 3;
    pub const RIDERS_SCAN: u8 = 4;
    pub const RIDER_SEAT: u8 = 5;
    pub const FIGHT_TICK: u8 = 6;

    pub fn name(p: u8) -> &'static str {
        match p {
            NONE => "none",
            SPAWN_DRAIN => "spawn-drain",
            ENTITY_TICK => "entity-tick",
            DEAD_SWEEP => "dead-sweep",
            RIDERS_SCAN => "riders-scan",
            RIDER_SEAT => "rider-seat",
            FIGHT_TICK => "fight-tick",
            _ => "unknown",
        }
    }
}

static INBOUND_KIND: AtomicU64 = AtomicU64::new(0);
static INBOUND_CONN: AtomicU64 = AtomicU64::new(0);
static WORK_KIND: AtomicU8 = AtomicU8::new(0);
static WORK_ID: AtomicU64 = AtomicU64::new(0);
static CNT_PLAYERS: AtomicU64 = AtomicU64::new(0);
static CNT_ENTITIES: AtomicU64 = AtomicU64::new(0);
static CNT_CHUNKS: AtomicU64 = AtomicU64::new(0);
static CNT_PENDING_IO: AtomicU64 = AtomicU64::new(0);
static TICK_START_MS: AtomicU64 = AtomicU64::new(0);
static PHASE: AtomicU8 = AtomicU8::new(0);
static TICK_NO: AtomicU64 = AtomicU64::new(0);
static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

pub fn now_ms() -> u64 {
    EPOCH.elapsed().as_millis() as u64
}

pub fn tick_start_ms() -> u64 {
    TICK_START_MS.load(Ordering::Relaxed)
}

#[inline]
pub fn set_inbound(kind: i32, conn: u64) {
    INBOUND_KIND.store(kind as u64, Ordering::Relaxed);
    INBOUND_CONN.store(conn, Ordering::Relaxed);
}

#[inline]
pub fn clear_inbound() {
    INBOUND_KIND.store(0, Ordering::Relaxed);
    INBOUND_CONN.store(0, Ordering::Relaxed);
}

#[inline]
pub fn set_work(kind: u8, id: u64) {
    WORK_KIND.store(kind, Ordering::Relaxed);
    WORK_ID.store(id, Ordering::Relaxed);
}

#[inline]
pub fn clear_work() {
    WORK_KIND.store(0, Ordering::Relaxed);
}

#[inline]
pub fn publish_counts(players: usize, entities: usize, chunks: usize, pending_io: usize) {
    CNT_PLAYERS.store(players as u64, Ordering::Relaxed);
    CNT_ENTITIES.store(entities as u64, Ordering::Relaxed);
    CNT_CHUNKS.store(chunks as u64, Ordering::Relaxed);
    CNT_PENDING_IO.store(pending_io as u64, Ordering::Relaxed);
}

#[inline]
pub fn set_phase(p: u8) {
    PHASE.store(p, Ordering::Relaxed);
    beichen_world::probe::clear_pos();
    clear_work();
}

#[inline]
pub fn set_tick_no(n: u64) {
    TICK_NO.store(n, Ordering::Relaxed);
}

pub fn sampler_tags() -> beichen_profiler::Tags {
    beichen_profiler::Tags {
        tick: TICK_NO.load(Ordering::Relaxed),
        phase: PHASE.load(Ordering::Relaxed),
        work_kind: WORK_KIND.load(Ordering::Relaxed),
        work_id: WORK_ID.load(Ordering::Relaxed),
    }
}

#[inline]
pub fn set_phase_only(p: u8) {
    PHASE.store(p, Ordering::Relaxed);
}

#[inline]
pub fn current_phase() -> u8 {
    PHASE.load(Ordering::Relaxed)
}

#[inline]
pub fn set_pos(p: BlockPos) {
    beichen_world::probe::set_pos(p);
}

#[inline]
pub fn tick_begin() {
    TICK_START_MS.store(now_ms().max(1), Ordering::Relaxed);
}

#[inline]
pub fn tick_end() {
    TICK_START_MS.store(0, Ordering::Relaxed);
    PHASE.store(0, Ordering::Relaxed);
    INBOUND_KIND.store(0, Ordering::Relaxed);
    INBOUND_CONN.store(0, Ordering::Relaxed);
    WORK_KIND.store(0, Ordering::Relaxed);
}

pub fn stall_detail() -> String {
    let ph = PHASE.load(Ordering::Relaxed);
    let kind = INBOUND_KIND.load(Ordering::Relaxed);
    let conn = INBOUND_CONN.load(Ordering::Relaxed);
    let wk = WORK_KIND.load(Ordering::Relaxed);
    let wid = WORK_ID.load(Ordering::Relaxed);
    let inbound = if kind != 0 {
        format!(" inbound packet {kind:#x} from conn {conn}")
    } else {
        String::new()
    };
    let work = if wk != 0 {
        format!(" work {} id {wid}", work::name(wk))
    } else {
        String::new()
    };
    let where_ = match beichen_world::probe::pos() {
        None => format!("phase {}", phase::name(ph)),
        Some(pos) => format!("phase {}, at {pos:?}", phase::name(ph)),
    };
    format!("{where_}{work}{inbound}; {}", counts_detail())
}

pub fn counts_detail() -> String {
    format!(
        "{} players, {} entities, {} chunks, {} pending io",
        CNT_PLAYERS.load(Ordering::Relaxed),
        CNT_ENTITIES.load(Ordering::Relaxed),
        CNT_CHUNKS.load(Ordering::Relaxed),
        CNT_PENDING_IO.load(Ordering::Relaxed),
    )
}
