//! Opt-in beta bug intake: `/bug <note>` (players) and `/bugreports status|take`
//! (op 4 / console / RCON) — Stage 4 SMP trust tooling.
//!
//! Registration is env-gated at dispatcher construction: the commands only
//! exist when `BEICHEN_BUG_REPORTS=1|true|yes` is set in the server process
//! environment (restart required). Otherwise `/bug` is an unknown command and
//! exposes no surface at all.
//!
//! Reports are memory-only: an in-process bounded queue (no persistence
//! files, no I/O from this crate). The handler runs on the tick thread but
//! only reads cached chunk-section counters — it never iterates blocks — and
//! hands the JSON report to `tools/smp/bug_sidecar.py` over RCON, which does
//! all file I/O (log tailing, output) off the tick thread. Player IPs and
//! other profile data are deliberately never copied into a report.

use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::Chunk;
use uuid::Uuid;

use crate::{ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_ADMINS` — `/bugreports` is staff/RCON-only.
const OP_ADMIN: u8 = 4;
/// Max note length (chars) a player may attach to one report.
const MAX_NOTE_CHARS: usize = 280;
/// Per-player cooldown between accepted reports.
const COOLDOWN_SECS: u64 = 60;
/// Max reports held for the sidecar; beyond this new reports are rejected.
const QUEUE_CAP: usize = 32;
/// `last_by_player` prune threshold (entries), oldest kept bounded.
const PLAYER_MAP_CAP: usize = 4096;
/// Completed ticks of wall-clock tick-start instants retained for the
/// sidecar's log window (bounded ring, recorded only when enabled).
const TICK_RING_CAP: usize = 256;
/// How many ticks of logs a report asks the sidecar to attach. The window
/// boundaries are the ring's real tick-start instants, not a TPS estimate.
const TICK_WINDOW: u64 = 200;

/// Whether the beta bug-intake commands are registered. Read once per
/// process (dispatcher construction), mirroring the `BEICHEN_PERF_MAP` /
/// `BEICHEN_ACCEPT_EULA` env gates in `crates/server/src/main.rs`.
pub fn bug_enabled() -> bool {
    static ENABLED: LazyLock<bool> = LazyLock::new(|| {
        matches!(std::env::var("BEICHEN_BUG_REPORTS").as_deref(), Ok("1" | "true" | "TRUE" | "yes" | "YES"))
    });
    *ENABLED
}

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

fn literal(name: &str) -> NodeKind {
    NodeKind::Literal(name.into())
}

/// Register `/bug` and `/bugreports` — no-op unless [`bug_enabled`].
pub fn register(d: &mut Dispatcher) {
    if !bug_enabled() {
        return;
    }
    // Player-facing intake: op 0, greedy note (no selector resolution, so a
    // note can never expand `@a` into other players' names).
    let bug = d.literal("bug");
    let note = d.child(bug, arg("note", ArgumentKind::Greedy), 0);
    d.on(note, 0, bug_cmd);

    // Staff/RCON collection endpoint consumed by tools/smp/bug_sidecar.py.
    let reports = d.literal("bugreports");
    d.require(reports, OP_ADMIN);
    let status = d.child(reports, literal("status"), OP_ADMIN);
    d.on(status, OP_ADMIN, |ctx| bugreports_cmd(ctx, false));
    let take = d.child(reports, literal("take"), OP_ADMIN);
    d.on(take, OP_ADMIN, |ctx| bugreports_cmd(ctx, true));
}

/// Why a report was refused by the intake store.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BugReject {
    /// Seconds until this player may file again.
    Cooldown(u64),
    /// Sidecar backlog is full.
    QueueFull,
}

/// Memory-only intake state: bounded FIFO plus per-player cooldowns.
#[derive(Default)]
struct BugStore {
    next_id: u64,
    queue: VecDeque<String>,
    last_by_player: HashMap<Uuid, Instant>,
    dropped: u64,
}

impl BugStore {
    /// Admissibility check only (prunes the cooldown map first): callers run
    /// this BEFORE any expensive report building so a refused filer costs
    /// nothing. A full backlog counts the refusal in `dropped`.
    fn check(&mut self, player: Uuid, now: Instant) -> Result<(), BugReject> {
        // Keep the cooldown map bounded on a long-running beta server.
        if self.last_by_player.len() >= PLAYER_MAP_CAP {
            self.last_by_player
                .retain(|_, t| now.duration_since(*t).as_secs() < COOLDOWN_SECS);
        }
        if let Some(last) = self.last_by_player.get(&player) {
            let elapsed = now.duration_since(*last).as_secs();
            if elapsed < COOLDOWN_SECS {
                return Err(BugReject::Cooldown(COOLDOWN_SECS - elapsed));
            }
        }
        if self.queue.len() >= QUEUE_CAP || self.last_by_player.len() >= PLAYER_MAP_CAP {
            self.dropped += 1;
            return Err(BugReject::QueueFull);
        }
        Ok(())
    }

    /// Re-check admissibility, stamp the report with its assigned `id`, and
    /// enqueue it. Returns the id (the same id the filing player is quoted
    /// and the sidecar prints), or the refusal reason.
    fn commit(
        &mut self,
        player: Uuid,
        now: Instant,
        mut report: serde_json::Value,
    ) -> Result<u64, BugReject> {
        self.check(player, now)?;
        self.next_id += 1;
        let id = self.next_id;
        report["id"] = serde_json::json!(id);
        self.last_by_player.insert(player, now);
        self.queue.push_back(report.to_string());
        Ok(id)
    }

    fn take_all(&mut self) -> Vec<String> {
        self.queue.drain(..).collect()
    }
}

fn store() -> &'static Mutex<BugStore> {
    static STORE: LazyLock<Mutex<BugStore>> = LazyLock::new(|| Mutex::new(BugStore::default()));
    &STORE
}

/// Bounded ring of recent tick-start instants `(tick_count, unix_ms)`,
/// recorded by the server tick loop only when bug intake is enabled.
/// Lets a report name the exact wall-clock start of the tick
/// [`TICK_WINDOW`] ticks ago, so the sidecar slices logs by real ticks.
static TICK_RING: LazyLock<Mutex<VecDeque<(u64, u64)>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

/// Record one tick start. Called every tick by `beichen_server::Server::tick`;
/// a no-op (one cached-bool check) unless `BEICHEN_BUG_REPORTS` is set.
pub fn record_tick_start(tick: u64) {
    if !bug_enabled() {
        return;
    }
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let mut ring = TICK_RING.lock().expect("bug tick ring poisoned");
    ring.push_back((tick, unix_ms));
    while ring.len() > TICK_RING_CAP {
        ring.pop_front();
    }
}

/// The [`TICK_WINDOW`]-tick window ending at `now_unix_ms`: the ring entry
/// for `current_tick - TICK_WINDOW` (or the oldest retained entry when the
/// ring does not reach that far back), as `{ticks, from_tick, from_unix_ms,
/// to_unix_ms}`. `None` only when no tick has been recorded yet.
fn tick_window(current_tick: u64, now_unix_ms: u64) -> Option<serde_json::Value> {
    let ring = TICK_RING.lock().expect("bug tick ring poisoned");
    let target = current_tick.saturating_sub(TICK_WINDOW);
    let (from_tick, from_unix_ms) = ring
        .iter()
        .find(|(tick, _)| *tick == target)
        .or_else(|| ring.front())?;
    Some(serde_json::json!({
        "ticks": TICK_WINDOW,
        "from_tick": from_tick,
        "from_unix_ms": from_unix_ms,
        "to_unix_ms": now_unix_ms,
    }))
}

/// Player-facing refusal reply for a rejected report.
fn reject_output(ctx: &mut CommandCtx, reject: &BugReject) {
    use mc_protocol::text::Text;
    let msg = match reject {
        BugReject::Cooldown(secs) => Text::literal("[Bug] ")
            .named("gold")
            .then(Text::literal("Please wait ").named("yellow"))
            .then(Text::literal(format!("{secs}s")).named("aqua"))
            .then(Text::literal(" between bug reports.").named("yellow")),
        BugReject::QueueFull => Text::literal("[Bug] ")
            .named("gold")
            .then(
                Text::literal("Report backlog is full right now - please try again shortly.")
                    .named("red"),
            ),
    };
    crate::player_cmds::send_feedback(ctx, msg);
    ctx.result = Some((true, 0));
}

/// Sanitize a player note: strip control chars, collapse nothing else,
/// trim, truncate to [`MAX_NOTE_CHARS`] chars. `None` when nothing remains.
fn sanitize_note(raw: &str) -> Option<String> {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(MAX_NOTE_CHARS).collect())
}

/// Per-chunk summary from cached section counters only: O(sections), never
/// O(blocks), so this stays safe on the tick thread. Sections that are
/// entirely air (`None`) are omitted; a uniform section names its block.
fn chunk_summary(cp: ChunkPos, chunk: &Chunk) -> serde_json::Value {
    let mut sections = Vec::new();
    let (mut non_empty, mut fluid) = (0u32, 0u32);
    for (idx, sec) in chunk.sections.iter().enumerate() {
        let Some(sec) = sec else { continue };
        let y = (chunk.range.min_section() + idx as i32) * 16;
        non_empty += u32::from(sec.non_empty_block_count);
        fluid += u32::from(sec.fluid_count);
        let mut entry = serde_json::json!({
            "y": y,
            "non_empty": sec.non_empty_block_count,
            "fluid": sec.fluid_count,
        });
        if let Some((state, _biome)) = sec.single_uniform() {
            entry["uniform"] = serde_json::Value::String(BlockState(state).block().name().to_string());
        }
        sections.push(entry);
    }
    serde_json::json!({
        "cx": cp.x,
        "cz": cp.z,
        "loaded": true,
        "non_empty_total": non_empty,
        "fluid_total": fluid,
        "sections": sections,
    })
}

fn block_name(state: BlockState) -> String {
    state.block().name().to_string()
}

/// `/bug <note>` — capture the executor's true position/dimension, block
/// context, and a 3x3-chunk summary, then queue the report for the sidecar.
fn bug_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let Some(eid) = ctx.player else {
        return Err("Only players can file a bug report.".into());
    };
    let idx = ctx.arg_index("note");
    let raw = ctx.parsed.args.get(idx).map(String::as_str).unwrap_or("");
    let Some(note) = sanitize_note(raw) else {
        return Err("Bug note is empty.".into());
    };

    let server = &*ctx.server;
    let Some(player) = server.players().players.get(&eid) else {
        return Err("Only players can file a bug report.".into());
    };
    let name = player.identity.name.clone();
    let uuid = player.identity.uuid;
    let (pos, yaw, pitch, on_ground) =
        (player.pos, player.y_rot, player.x_rot, player.on_ground);
    // Admissibility (cooldown / backlog / cooldown-map cap) BEFORE the
    // expensive chunk-summary build: a refused filer costs one map lookup.
    let now = Instant::now();
    if let Err(reject) = store().lock().expect("bug store poisoned").check(uuid, now) {
        reject_output(ctx, &reject);
        return Ok(());
    }

    let level_id = server.player_level(eid);
    let level = server.level(level_id);
    let dimension = if level.dimension_name.is_empty() {
        level.dimension.to_string()
    } else {
        level.dimension_name.clone()
    };
    let world = &level.world;

    let fx = pos.x.floor() as i32;
    let fy = pos.y.floor() as i32;
    let fz = pos.z.floor() as i32;
    let feet = BlockPos::new(fx, fy, fz);
    let blocks = serde_json::json!({
        "below": block_name(world.block_state(BlockPos::new(fx, fy - 1, fz))),
        "feet": block_name(world.block_state(feet)),
        "head": block_name(world.block_state(BlockPos::new(fx, fy + 1, fz))),
    });

    let center = ChunkPos::new(fx >> 4, fz >> 4);
    let mut chunks = Vec::with_capacity(9);
    let mut motion_blocking_height = serde_json::Value::Null;
    for dz in -1..=1 {
        for dx in -1..=1 {
            let cp = ChunkPos::new(center.x + dx, center.z + dz);
            match world.chunk(cp) {
                Some(lc) => {
                    if dx == 0 && dz == 0 {
                        motion_blocking_height = serde_json::json!(
                            lc.chunk.motion_blocking_first_available(
                                fx.rem_euclid(16) as usize,
                                fz.rem_euclid(16) as usize,
                            )
                        );
                    }
                    chunks.push(chunk_summary(cp, &lc.chunk));
                }
                None => chunks.push(serde_json::json!({"cx": cp.x, "cz": cp.z, "loaded": false})),
            }
        }
    }

    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let report = serde_json::json!({
        "schema": 1,
        "tick": server.core().tick_count,
        "tick_window": tick_window(server.core().tick_count, unix_ms),
        "unix_ms": unix_ms,
        "player": {"name": name, "uuid": uuid.to_string()},
        "dimension": dimension,
        "pos": [pos.x, pos.y, pos.z],
        "yaw": yaw,
        "pitch": pitch,
        "on_ground": on_ground,
        "blocks": blocks,
        "motion_blocking_height": motion_blocking_height,
        "note": note,
        "chunks": chunks,
    });

    let outcome = store()
        .lock()
        .expect("bug store poisoned")
        .commit(uuid, now, report);
    match outcome {
        Ok(id) => {
            use mc_protocol::text::Text;
            crate::player_cmds::send_feedback(
                ctx,
                Text::literal("[Bug] ")
                    .named("gold")
                    .then(Text::literal("Report ").named("green"))
                    .then(Text::literal(format!("#{id}")).named("aqua"))
                    .then(Text::literal(" queued - thank you. Quote this number to staff.").named("gray")),
            );
            ctx.result = Some((true, 1));
        }
        Err(reject) => reject_output(ctx, &reject),
    }
    Ok(())
}

/// `/bugreports status|take` — the RCON/console collection endpoint.
/// `take` drains the queue (FIFO) as one `BUGREPORT <json>` line per report.
fn bugreports_cmd(ctx: &mut CommandCtx, take: bool) -> Result<(), String> {
    let mut guard = store().lock().expect("bug store poisoned");
    if take {
        let reports = guard.take_all();
        if reports.is_empty() {
            ctx.output.push("BUGREPORTS queued=0".into());
        } else {
            for json in reports {
                ctx.output.push(format!("BUGREPORT {json}"));
            }
        }
        ctx.result = Some((true, 1));
    } else {
        ctx.output.push(format!(
            "BUGREPORTS queued={} dropped={}",
            guard.queue.len(),
            guard.dropped
        ));
        ctx.result = Some((true, 1));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_controls_trims_and_caps() {
        assert_eq!(sanitize_note("  hello\u{1} world  "), Some("hello world".into()));
        assert_eq!(sanitize_note("   "), None);
        assert_eq!(sanitize_note("\t\n"), None);
        let long = "x".repeat(500);
        assert_eq!(sanitize_note(&long).unwrap().chars().count(), MAX_NOTE_CHARS);
    }

    #[test]
    fn store_cooldown_queue_cap_and_fifo_take() {
        let mut s = BugStore::default();
        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();
        let t0 = Instant::now();
        assert_eq!(s.commit(p1, t0, serde_json::json!({})), Ok(1));
        // Same player inside the cooldown is refused with time remaining.
        assert_eq!(
            s.check(p1, t0 + std::time::Duration::from_secs(10)),
            Err(BugReject::Cooldown(50))
        );
        assert_eq!(
            s.commit(p1, t0 + std::time::Duration::from_secs(10), serde_json::json!({})),
            Err(BugReject::Cooldown(50))
        );
        // A different player is unaffected; the same player succeeds later.
        assert_eq!(s.commit(p2, t0, serde_json::json!({})), Ok(2));
        assert_eq!(
            s.commit(p1, t0 + std::time::Duration::from_secs(61), serde_json::json!({})),
            Ok(3)
        );
        // The assigned id is stamped into every queued report JSON.
        assert_eq!(
            s.take_all(),
            vec![
                "{\"id\":1}".to_string(),
                "{\"id\":2}".to_string(),
                "{\"id\":3}".to_string()
            ]
        );
        assert!(s.take_all().is_empty());

        // Backlog cap: distinct players fill the queue, the next is dropped.
        let mut full = BugStore::default();
        for i in 0..QUEUE_CAP {
            let _ = full.commit(Uuid::from_u128(i as u128 + 1), t0, serde_json::json!({}));
        }
        assert_eq!(
            full.commit(Uuid::from_u128(999), t0, serde_json::json!({})),
            Err(BugReject::QueueFull)
        );
        assert_eq!(full.dropped, 1);
    }

    #[test]
    fn tick_window_names_the_start_tick_instants() {
        // Only this test records tick starts (the ring is process-global);
        // record_tick_start is a no-op unless intake is enabled, so seed the
        // ring directly through the same lock the recorder uses.
        {
            let mut ring = TICK_RING.lock().expect("bug tick ring poisoned");
            for tick in 10_000..10_300 {
                ring.push_back((tick, tick * 50));
            }
            while ring.len() > TICK_RING_CAP {
                ring.pop_front();
            }
        }
        let w = tick_window(10_299, 42).expect("window present");
        assert_eq!(w["ticks"], 200);
        assert_eq!(w["from_tick"], 10_099);
        assert_eq!(w["to_unix_ms"], 42);
    }

    #[test]
    fn chunk_summary_empty_chunk_has_no_sections() {
        let cp = ChunkPos::new(3, -2);
        let chunk = Chunk::new(cp, mc_world::chunk::HeightRange::for_dimension("minecraft:overworld"));
        let v = chunk_summary(cp, &chunk);
        assert_eq!(v["loaded"], true);
        assert_eq!(v["cx"], 3);
        assert_eq!(v["cz"], -2);
        assert_eq!(v["non_empty_total"], 0);
        assert_eq!(v["sections"].as_array().unwrap().len(), 0);
    }
}
