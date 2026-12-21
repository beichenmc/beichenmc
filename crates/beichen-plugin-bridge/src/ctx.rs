//! Per-plugin host context ([`ServerCtx`]) and its persistent state
//! ([`PluginState`]).
//!
//! `ServerCtx` implements every generated `Host` trait
//! (`plugins/api/*`), reaching the live [`Server`] through a raw pointer
//! that is set only for the duration of a synchronous guest call (see the
//! `Send` impl below). `PluginState` is the persistent half a guest call
//! may touch: the team/sidebar/tablist replay models, chunk pins, the
//! `events.jsonl` sink, the `data.yml` KV store, the seeded RNG and the
//! console-capture buffer stack.
//!
//! [`PluginState`] is the per-plugin state the API bodies in
//! `plugins/api/*` operate on (the Meetups guest's persistent half since
//! the A6 cutover, 2026-10-20).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use mc_data::math::ChunkPos;
use mc_protocol::item::ItemStack;
use mc_protocol::text::Text;
use mc_protocol::{Decode, Encode};
use rustc_hash::FxHashMap;
use uuid::Uuid;

thread_local! {
    /// Active tick-thread host pointer for the current synchronous guest call window.
    /// Replaces `for_each_ctx(|c| install_server/clear_server)` (2 * N `wasmtime::Store`
    /// touches per crossing) with a single TLS `Cell` swap + RAII restore guard (`ET6`).
    static ACTIVE_SERVER: std::cell::Cell<Option<NonNull<dyn HostOps>>> =
        const { std::cell::Cell::new(None) };
}

/// RAII guard restoring the previous `ACTIVE_SERVER` pointer on drop (supports nesting).
pub(super) struct ServerWindowGuard {
    prev: Option<NonNull<dyn HostOps>>,
}

impl ServerWindowGuard {
    /// Open a guest-call window pointing `ACTIVE_SERVER` at `server` until dropped.
    ///
    /// # Safety
    /// `server` is `None` or points to a live `HostOps` valid for the lifetime of this guard,
    /// accessed only through this window on the single tick thread while guests run.
    #[inline]
    pub(super) unsafe fn enter(server: Option<NonNull<dyn HostOps>>) -> Self {
        let prev = ACTIVE_SERVER.replace(server);
        Self { prev }
    }
}

impl Drop for ServerWindowGuard {
    #[inline]
    fn drop(&mut self) {
        ACTIVE_SERVER.set(self.prev);
    }
}

pub use beichen_state::permissions::{PermissionCache, permission_hint};

use beichen_plugin_types::host::{HealthDisplaySpec, TabListSpec};

use super::event_sink::EventSink;

use beichen_player::Player;
use beichen_state::hooks::HostOps;

/// One scoreboard team as last sent (`ServerScoreboard.Team` mirror for
/// diff-before-send + join replays).
#[derive(Debug, Clone)]
pub struct TeamState {
    pub prefix: String,
    pub color: String,
    pub friendly_fire: bool,
    /// `PlayerTeam.getNameTagVisibility()` — replayed on join
    /// (`TeamMananger.nameTagVisibility`, 2.3.96-B).
    pub nametag: beichen_plugin_types::host::NametagVisibility,
    pub members: HashSet<String>,
}

/// Sidebar objective state (last sent) — join replays + line diffs.
#[derive(Debug, Clone, Default)]
pub struct SidebarState {
    pub objective: String,
    pub title: Option<Text>,
    /// owner → (score, display). Owner keys are synthesized `ml{NN}`.
    pub lines: Vec<(String, i32, Text)>,
    /// Value column per owner (`set-sidebar-values`, sent as
    /// `NumberFormat.fixed`); an owner with no entry shows the blank format.
    pub values: FxHashMap<String, Text>,
}

/// The scoreboard objectives the health column lives on (`R-NEW-health`):
/// `UhcGame.registerHealthObjectives` names them `hp_belowname` / `hp` and
/// styles the tab number red. Empty names mean "the host's default"
/// ([`HEALTH_OBJECTIVES`](super::api::scoreboard::HEALTH_OBJECTIVES)).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HealthObjectivesState {
    pub below_objective: String,
    pub tab_objective: String,
    /// Below-name render type (`UhcGame` renders `hp_belowname` as hearts).
    pub below_numbers: bool,
    pub red_tab_number: bool,
}

/// Persistent per-plugin (or per-mode) host state: everything a guest call
/// writes that must outlive the call. Owned by [`ServerCtx`]; the compiled
/// Meetups mode embeds one inside its `HostShared`.
pub struct PluginState {
    /// Team model (`name → TeamState`) — source of truth for replays.
    pub teams: HashMap<String, TeamState>,
    /// Sidebar model.
    pub sidebar: SidebarState,
    /// Personal sidebar pages (`set-player-sidebar-values`), keyed by player:
    /// the page that player's client shows while it has one. A player with no
    /// entry shows the shared `sidebar`. Dropped on quit and by a shared page.
    pub personal_sidebars: FxHashMap<Uuid, SidebarState>,
    /// Last tab header/footer broadcast (`None` until the first cycle). The
    /// host diffs against it; a join gets the current pair directly.
    pub tab_list: Option<TabListSpec>,
    /// Health objectives on the main scoreboard (`HealthDisplay`).
    pub health_display: HealthDisplaySpec,
    /// The mode's own objective names and styles (`R-NEW-health`,
    /// `set-health-display` with names): the empty names keep
    /// [`HEALTH_OBJECTIVES`](super::api::scoreboard::HEALTH_OBJECTIVES)'s
    /// host defaults, so a guest that only flips the two flags names nothing.
    pub health_objectives: HealthObjectivesState,
    /// Last health score per online player: `uuid → (name, score)`. The name
    /// is the scoreboard owner and is kept for `ResetScore` on quit.
    pub health_scores: HashMap<Uuid, (String, i32)>,
    /// Chunk positions pinned by `extras.request-chunk` — dropped again by
    /// `extras.release-chunk`.
    pub pinned: HashSet<ChunkPos>,
    /// Custom crafting-recipe ids this plugin registered
    /// (`recipes.add-shaped`/`add-shapeless`) — `recipes.clear` drops exactly
    /// these, so two guests cannot stomp each other's recipes. Shared so a
    /// load that traps in `on-enable` (its store, and this state, are dropped)
    /// can still release them.
    pub recipe_ids: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// `events.jsonl` writer (`EventLog`); created on first `log-event`.
    pub events: Option<EventSink>,
    /// `data.yml` KV mirror (`storage.*` / `GameHost::data_*` ride the same
    /// map; `serde_yaml::Mapping` keeps deployed `data.yml` files readable).
    pub data: serde_yaml::Mapping,
    /// Whether `data` changed since last save (batched like `DataStore`).
    pub data_dirty: bool,
    /// Shared flag across all loaded plugins signaling at least one plugin has pending
    /// `data.yml` persistence work, so `Plugins::begin_tick()` is O(1) when idle.
    pub(crate) any_data_dirty: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set when a periodic `data.yml` flush the disk refused was reported (`flush_data_queued`); the next tick marks the store dirty again.
    pub data_refused: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Monotonic sequence of background `flush_data_queued` jobs submitted for this plugin's `data.yml`.
    data_flush_seq: u64,
    /// Completion tracker `(completed_seq, condvar)` for background `flush_data_queued` jobs.
    data_flush_sync: std::sync::Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>,
    /// Ticks between `data.yml` flushes (`DataStore.saveTask` parity ~20 s).
    save_countdown: u32,
    /// Persistence root — `<plugins_dir>/<plugin>/` for each plugin
    /// (`data.yml`, `events.jsonl`, `config.yml`, …).
    pub store_dir: PathBuf,
    /// Seeded RNG — `Server.rng_seed` when set (reproducible runs), else
    /// wall-clock seconds at install.
    pub rng: rand::rngs::StdRng,
    /// Tick counter (host-side pacing).
    pub tick: u64,
    /// Shared server tick counter so `take_block_budget()` resets lazily per tick without
    /// `Plugins::begin_tick()` touching every plugin store.
    pub(crate) shared_tick: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Tick stamp of the current `block_budget` window.
    block_budget_tick: u64,
    /// Console-reply capture stack — one frame per in-flight `on-command`
    /// dispatch (`docs/plugin-api.md` § "Dispatch semantics"): a nested
    /// `run-command-as-console` pushes its own frame so the nested
    /// command's output is never folded into the outer capture. Chat sent
    /// to `chat-target.console` while a frame is open is collected into the
    /// top frame (and becomes the command's output string); outside a
    /// command it is dropped.
    pub console_stack: Vec<Vec<String>>,
    /// Mode-provided `uuid → eid` fast path (the compiled Meetups mode
    /// keeps it up to date on join/quit). Plugins leave it empty — eid
    /// resolution falls back to a live-roster scan.
    pub uuid_index: HashMap<Uuid, i32>,
    /// `server.set-permission-cache` hints, read after the permission snapshot.
    pub perm_cache: PermissionCache,
    /// True once at least one entry has been written to `perm_cache` (avoids `RwLock::read` when empty).
    pub(crate) perm_cache_nonempty: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// `world.set-block`/`set-blocks` writes left this tick (0.2 spec:
    /// 4096/tick/plugin). Reset lazily on new tick in `take_block_budget()`.
    pub block_budget: u32,
    /// `egress.http-deliver`'s worker (`plugins/http_worker.rs`), started by
    /// this plugin's first delivery: `None` until then, so a plugin that
    /// never delivers owns no thread. Dropped with the plugin's state.
    pub http: Option<crate::http_worker::HttpEgress>,
    pub udp: Option<crate::udp_worker::UdpEgress>,
    pub udp_allow: Vec<String>,
    /// The environment variable names `server.env-var` answers — the
    /// manifest's `[env] allow` list (absent → none allowed).
    pub env_allow: Vec<String>,
    /// Manifest defaults for permission nodes without an explicit verdict.
    pub perm_defaults: HashMap<String, super::api::player::PermDefault>,
    /// This plugin's manifest permission-children tree: granted ancestors
    /// satisfy child nodes in this plugin's own has-permission checks
    /// unless the child is explicitly denied. Empty when undeclared.
    pub perm_inheritance: beichen_state::permissions::PermissionInheritance,
    /// Environment variable names `server.env-var` already refused with a
    /// WARN — dedup so one bad guest call pattern cannot spam the log.
    pub env_warned: std::collections::HashSet<String>,
    /// The manifest's `[egress] allow-hosts` — destinations the private-IP
    /// egress blocklist re-admits for this plugin (S13; absent → every
    /// private/loopback destination refused).
    pub egress_allow: Vec<String>,
    /// Cached parsed `[egress] allow-hosts` entries (built lazily on first egress call or load).
    pub(crate) egress_allow_parsed: Option<Vec<crate::http_worker::AllowEntry>>,
    /// The manifest's `[server] allow-console-commands` capability — the
    /// only way `server.run-command-as-console` runs (S15; absent → the
    /// call is a no-op WARN, so a new guest gets nothing by default).
    pub console_commands: bool,
    /// One-shot WARN dedup for a refused `run-command-as-console`.
    pub console_warned: bool,
    /// Bytes the plugin data directory holds: lazily counted on first write/append/total check
    /// (avoiding recursive directory walks during server boot), then kept current by guest writes.
    pub store_bytes: Option<u64>,
    /// Validated relative path → resolved `PathBuf` cache for `resolve_store_path` (avoids per-call
    /// `lstat`/`symlink_metadata` syscalls on the tick thread; invalidated on remove/rename).
    pub(crate) resolved_paths: std::cell::RefCell<FxHashMap<String, PathBuf>>,
    /// Cached symlink validation of `store_dir` itself (checked once per plugin).
    pub(crate) validated_store_root: std::cell::OnceCell<Result<PathBuf, String>>,
    /// Validated symlink-free intermediate directories under `store_dir` (capped).
    pub(crate) validated_dirs: std::cell::RefCell<rustc_hash::FxHashSet<PathBuf>>,
    /// Monotonic sequence for async `storage.remove-file` jobs queued on `fswriter`.
    pub(crate) remove_seq: u64,
    /// Highest `remove_seq` completed on the `fswriter` thread.
    pub(crate) remove_completed: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Paths with an in-flight async removal (`path -> seq`) so reads/lists/removes
    /// observe deletion immediately without waiting for `fswriter` on the tick thread.
    pub(crate) pending_removes: FxHashMap<PathBuf, u64>,
    /// The bytes the store books for each data file it wrote (`storage.rs` `account`), so a queued write that fails can be
    /// taken back (`reconcile_failed`).
    pub store_booked: HashMap<PathBuf, u64>,
    /// Paths whose queued write the writer failed; the next store operation reconciles their booking.
    pub store_failed: std::sync::Arc<std::sync::Mutex<Vec<PathBuf>>>,
    /// Paths whose queued write or append the disk refused and the store has not yet reported: the next storage call on the path returns
    /// `Err` once (`take_refusal`), so the guest keeps its save pending and retries.
    pub store_refused: HashSet<PathBuf>,
    /// Refused paths whose booking waits for their queued writes to land (`reconcile_failed`).
    pub store_unbooked: Vec<PathBuf>,
    /// Optional per-store publication policy, shared only with this store's writer jobs.
    pub(crate) commit_fence: Option<std::sync::Arc<crate::api::storage::CommitFence>>,
    /// The most bytes the fs-writer queue may hold before this plugin's writes and appends run on the tick thread instead
    /// (`storage.rs` `storage_write`/`storage_append`). The server's bound; tests lower it for their own state.
    pub queue_limit: u64,
    /// The database connection the manifest grants (`[db] connection`, with `allow = true`).
    /// `None` refuses every `db.query`.
    pub db_connection: Option<String>,
    pub db_write_connection: Option<String>,
    /// `[server] allow-permission-snapshots = true`: may publish permission snapshots through `perms.set-player-perms`.
    pub perms_writer: bool,
    /// The plugin's queries, created on its first `db.query`.
    pub db: Option<crate::db::DbClient>,
    /// One-shot WARN dedup for a refused `perms.set-player-perms`.
    pub perms_warned: bool,
    /// `[world-nbt] allow = true`: capability grant for `beichenmc:world-nbt@0.1.0`.
    pub world_nbt: bool,
    /// One-shot WARN dedup for a refused `world-nbt` call.
    pub world_nbt_warned: bool,
    /// `[fluid-regions] allow = true`: capability grant for `beichenmc:fluid-regions@0.1.0`.
    pub fluid_regions: bool,
    /// One-shot WARN dedup for a refused `fluid-regions` call.
    pub fluid_regions_warned: bool,
}

/// 0.2 `world.set-block` write budget per plugin per server tick (spec).
pub const SET_BLOCK_BUDGET: u32 = 4096;

impl PluginState {
    /// Load-or-empty the persistent store under `store_dir` (`data.yml`).
    /// `rng_seed` is the server's game seed (`Server.rng_seed`): set = the
    /// RNG replays (tests/determinism), unset = wall-clock seconds.
    pub fn load(store_dir: PathBuf, rng_seed: Option<u64>) -> Self {
        let data_path = store_dir.join("data.yml");
        let data = std::fs::read_to_string(&data_path)
            .ok()
            .and_then(|s| serde_yaml::from_str::<serde_yaml::Mapping>(&s).ok())
            .unwrap_or_default();
        Self {
            teams: HashMap::new(),
            sidebar: SidebarState::default(),
            personal_sidebars: FxHashMap::default(),
            tab_list: None,
            health_display: HealthDisplaySpec::default(),
            health_objectives: HealthObjectivesState::default(),
            health_scores: HashMap::new(),
            pinned: HashSet::new(),
            recipe_ids: std::sync::Arc::default(),
            events: None,
            data,
            data_dirty: false,
            any_data_dirty: std::sync::Arc::default(),
            data_refused: std::sync::Arc::default(),
            data_flush_seq: 0,
            data_flush_sync: std::sync::Arc::new((
                std::sync::Mutex::new(0),
                std::sync::Condvar::new(),
            )),
            save_countdown: 20 * 20,
            store_dir,
            rng: rand::SeedableRng::seed_from_u64(rng_seed.unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0xE57EC7A1)
            })),
            tick: 0,
            shared_tick: std::sync::Arc::default(),
            block_budget_tick: 0,
            console_stack: Vec::new(),
            uuid_index: HashMap::new(),
            perm_cache: PermissionCache::default(),
            perm_cache_nonempty: std::sync::Arc::default(),
            block_budget: SET_BLOCK_BUDGET,
            http: None,
            udp: None,
            udp_allow: Vec::new(),
            env_allow: Vec::new(),
            egress_allow: Vec::new(),
            egress_allow_parsed: None,
            console_commands: false,
            console_warned: false,
            store_bytes: None,
            resolved_paths: std::cell::RefCell::new(FxHashMap::default()),
            validated_store_root: std::cell::OnceCell::new(),
            validated_dirs: std::cell::RefCell::new(rustc_hash::FxHashSet::default()),
            remove_seq: 0,
            remove_completed: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            pending_removes: FxHashMap::default(),
            store_booked: HashMap::new(),
            store_failed: std::sync::Arc::default(),
            store_refused: HashSet::new(),
            store_unbooked: Vec::new(),
            commit_fence: None,
            queue_limit: beichen_world::fswriter::MAX_QUEUED_BYTES,
            db_connection: None,
            db_write_connection: None,
            perms_writer: false,
            db: None,
            perms_warned: false,
            world_nbt: false,
            world_nbt_warned: false,
            fluid_regions: false,
            fluid_regions_warned: false,
            perm_defaults: HashMap::new(),
            perm_inheritance: Default::default(),
            env_warned: std::collections::HashSet::new(),
        }
    }

    #[inline]
    pub(crate) fn mark_data_dirty(&mut self) {
        self.data_dirty = true;
        self.any_data_dirty
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Wait for any background `flush_data_queued` jobs submitted for this plugin's `data.yml`.
    fn settle_data_flushes(&self) {
        let target = self.data_flush_seq;
        if target == 0 {
            return;
        }
        let (lock, cv) = &*self.data_flush_sync;
        let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
        while *done < target {
            done = cv.wait(done).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn data_path(&self) -> PathBuf {
        self.store_dir.join("data.yml")
    }

    /// Periodic `data.yml` flush (called from `PluginGame::on_tick` and
    /// the Meetups mode's tick). A flush the disk refused sets `data_refused`, and the next tick marks the store dirty again.
    pub fn tick_persistence(&mut self) {
        self.tick += 1;
        if self.data_refused.swap(false, std::sync::atomic::Ordering::Relaxed) {
            self.mark_data_dirty();
        }
        if self.data_dirty {
            self.save_countdown = self.save_countdown.saturating_sub(1);
            if self.save_countdown == 0 {
                self.save_countdown = 20 * 20;
                self.flush_data_queued();
            }
        }
    }

    /// Periodic flush: clone the YAML mapping on the tick thread, then serialize
    /// (`serde_yaml::to_string`) and atomically write (`replace_file`) on the
    /// background `fs-writer` thread so large `data.yml` trees never cause tick spikes.
    pub fn flush_data_queued(&mut self) {
        if !self.data_dirty {
            return;
        }
        self.data_dirty = false;
        let snapshot = self.data.clone();
        let path = self.data_path();
        self.data_flush_seq = self.data_flush_seq.wrapping_add(1).max(1);
        let seq = self.data_flush_seq;
        let refused = std::sync::Arc::clone(&self.data_refused);
        let any_dirty = std::sync::Arc::clone(&self.any_data_dirty);
        let sync = std::sync::Arc::clone(&self.data_flush_sync);
        beichen_world::fswriter::submit(move || {
            struct SeqGuard {
                seq: u64,
                sync: std::sync::Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>,
            }
            impl Drop for SeqGuard {
                fn drop(&mut self) {
                    let (lock, cv) = &*self.sync;
                    let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *done < self.seq {
                        *done = self.seq;
                        cv.notify_all();
                    }
                }
            }
            let _guard = SeqGuard { seq, sync };
            let landed = match serde_yaml::to_string(&snapshot) {
                Ok(text) => match beichen_world::fswriter::replace_file(&path, None, text.as_bytes()) {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!("plugin data.yml: write {} failed: {e}", path.display());
                        false
                    }
                },
                Err(e) => {
                    tracing::warn!("plugin data.yml encode: {e}");
                    false
                }
            };
            if !landed {
                refused.store(true, std::sync::atomic::Ordering::Relaxed);
                any_dirty.store(true, std::sync::atomic::Ordering::Release);
            }
        });
    }

    /// Write `data.yml` now, durably (install, shutdown and KV-delete paths). Only the last queued
    /// write of this file is waited for, not the whole writer queue, so the wait does not sit behind
    /// telemetry appends. The dirty flag clears only once the file on disk holds the new content.
    pub fn flush_data(&mut self) {
        if !self.data_dirty {
            return;
        }
        self.settle_data_flushes();
        let path = self.data_path();
        beichen_world::fswriter::settle_queued(&path);
        match serde_yaml::to_string(&self.data) {
            Ok(text) => match beichen_world::fswriter::replace_file(&path, None, text.as_bytes()) {
                Ok(()) => {
                    self.data_dirty = false;
                    // The disk holds the whole store now, so a refused periodic flush before it is superseded.
                    self.data_refused.store(false, std::sync::atomic::Ordering::Relaxed);
                }
                Err(e) => tracing::warn!("plugin data.yml write: {e}"),
            },
            Err(e) => tracing::warn!("plugin data.yml encode: {e}"),
        }
    }

    /// `events.jsonl` writer, started on first use (backed by the shared writer thread).
    pub fn ensure_events(&mut self) -> &EventSink {
        // B14: rotate `events.jsonl` -> `events-1.jsonl` at 5 MiB (`agent.events-max-bytes`)
        // instead of `u64::MAX` so 24/7 servers never grow unbounded logs on disk.
        const EVENTS_MAX_BYTES: u64 = 5 * 1024 * 1024;
        self.events
            .get_or_insert_with(|| EventSink::start(self.store_dir.join("events.jsonl"), EVENTS_MAX_BYTES))
    }

    /// Reset the per-tick `world.set-block` write budget.
    pub fn begin_tick(&mut self) {
        self.block_budget = SET_BLOCK_BUDGET;
        self.block_budget_tick = self.shared_tick.load(std::sync::atomic::Ordering::Relaxed);
    }

    /// A player left: their personal sidebar page is forgotten, so a later
    /// session starts from the shared page.
    pub fn forget_personal_sidebar(&mut self, player: Uuid) {
        self.personal_sidebars.remove(&player);
    }

    /// Prune per-player maps after quit dispatch completes so offline entries never leak.
    pub fn on_player_quit(&mut self, player: Uuid) {
        self.personal_sidebars.remove(&player);
        self.health_scores.remove(&player);
        if self.perm_cache_nonempty.load(std::sync::atomic::Ordering::Relaxed) {
            if let Ok(mut guard) = self.perm_cache.write() {
                guard.remove(&player);
                if guard.is_empty() {
                    self.perm_cache_nonempty
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
    }

    /// Consume one `world.set-block` write from the per-tick budget (lazily reset each tick).
    #[inline]
    pub fn take_block_budget(&mut self) -> bool {
        let now_tick = self.shared_tick.load(std::sync::atomic::Ordering::Relaxed);
        if self.block_budget_tick != now_tick {
            self.block_budget_tick = now_tick;
            self.block_budget = SET_BLOCK_BUDGET;
        }
        if self.block_budget == 0 {
            return false;
        }
        self.block_budget -= 1;
        true
    }
}

/// Last raw WIT sidebar payload sent to a player, so unchanged or few-row
/// updates skip re-parsing and full `SidebarState` rebuilds.
pub(crate) struct RawSidebar {
    pub objective: String,
    pub title: String,
    pub rows: Vec<Option<(String, Option<String>)>>,
}

/// The per-plugin host context: the generated `Host` trait implementations
/// (`api/*`) run against this.
pub struct ServerCtx {
    /// Name of the calling plugin (storage/log/bossbar namespace).
    pub plugin: std::sync::Arc<str>,
    /// Per-plugin persistent state (teams/sidebar models, chunk pins,
    /// `events.jsonl` sink, KV, …).
    pub state: PluginState,
    /// Parsed text per raw JSON string the guest sent (see [`ServerCtx::json_text_memo`]).
    pub json_memo: FxHashMap<String, Text>,
    /// Pre-formatted `<plugin>.host` and `<plugin>.staff` permission node strings for `online_players`.
    pub(crate) host_perm_node: std::sync::Arc<str>,
    pub(crate) staff_perm_node: std::sync::Arc<str>,
    /// Reusable scratch buffer for `ServerCtx::set_player_sidebar_values` / `set_sidebar_values`.
    pub(crate) sidebar_rows_scratch: Vec<Option<(Text, Option<Text>)>>,
    /// Per-player last raw WIT sidebar strings for incremental `set_player_sidebar_values` diffing.
    pub(crate) raw_personal_sidebars: FxHashMap<Uuid, RawSidebar>,
    /// Last raw WIT shared sidebar payload for `set_sidebar_values` no-op skip.
    pub(crate) raw_shared_sidebar: Option<RawSidebar>,
    /// Last raw WIT tab list `(header, footer)` for `set_tab_list` no-op skip before `json_text_memo`.
    pub(crate) raw_tab_list: Option<(String, String)>,
    /// Cached `bossbar id -> Uuid` avoiding `format!` + MD5 per `bossbar.*` hostcall.
    pub(crate) bossbar_uuids: FxHashMap<String, Uuid>,
}

// SAFETY: `ServerCtx` holds no live host pointer (the tick-thread host pointer lives in
// `ACTIVE_SERVER` for the duration of synchronous guest call windows). Moving a `ServerCtx`
// between stores cannot carry a live borrow with it.
unsafe impl Send for ServerCtx {}

impl ServerCtx {
    /// New context for `plugin`, with its own store under
    /// `<plugins_dir>/<plugin>/`.
    pub fn new(plugin: String, plugins_dir: &Path, rng_seed: Option<u64>) -> Self {
        Self::new_with_shared(
            plugin,
            plugins_dir,
            rng_seed,
            std::sync::Arc::default(),
            std::sync::Arc::default(),
        )
    }

    /// New context wired to the host's shared tick counter and `any_data_dirty` flag.
    pub(crate) fn new_with_shared(
        plugin: String,
        plugins_dir: &Path,
        rng_seed: Option<u64>,
        shared_tick: std::sync::Arc<std::sync::atomic::AtomicU64>,
        any_data_dirty: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        let mut state = PluginState::load(plugins_dir.join(&plugin), rng_seed);
        state.block_budget_tick = shared_tick.load(std::sync::atomic::Ordering::Relaxed);
        state.shared_tick = shared_tick;
        state.any_data_dirty = any_data_dirty;
        let host_perm_node: std::sync::Arc<str> = format!("{plugin}.host").into();
        let staff_perm_node: std::sync::Arc<str> = format!("{plugin}.staff").into();
        Self {
            plugin: plugin.into(),
            state,
            json_memo: FxHashMap::default(),
            host_perm_node,
            staff_perm_node,
            sidebar_rows_scratch: Vec::with_capacity(16),
            raw_personal_sidebars: FxHashMap::default(),
            raw_shared_sidebar: None,
            raw_tab_list: None,
            bossbar_uuids: FxHashMap::default(),
        }
    }

    /// Forget both the parsed and raw personal sidebar caches when a player disconnects (`FM6`).
    pub fn forget_personal_sidebar(&mut self, player: Uuid) {
        self.state.forget_personal_sidebar(player);
        self.raw_personal_sidebars.remove(&player);
    }

    /// Clean up per-player caches after quit dispatch completes.
    pub fn on_player_quit(&mut self, player: Uuid) {
        self.state.on_player_quit(player);
        self.raw_personal_sidebars.remove(&player);
    }

    /// `json_text` memoised per raw JSON string.
    pub fn json_text_memo(&mut self, json: &str) -> Text {
        json_text_memo_in(&mut self.json_memo, json)
    }

    /// The API view over this context: `(&mut dyn HostOps, &mut PluginState)`.
    /// Fails (trapping the guest call) outside a guest-call window — e.g.
    /// `on-disable` during shutdown, where no host is in scope; state
    /// storage/log calls that need no host stay available there.
    pub fn api(&mut self) -> beichen_plugin_host::wasmtime::Result<crate::api::Api<'_>> {
        let Some(mut ptr) = ACTIVE_SERVER.get() else {
            return Err(beichen_plugin_host::wasmtime::Error::msg(format!(
                "{}: host call outside a guest-call window",
                self.plugin
            )));
        };
        // SAFETY: `Some(ptr)` was installed by `ServerWindowGuard::enter`, whose contract
        // (valid, reached only through this window, tick thread) holds for this synchronous call;
        // `state` is a disjoint field. The `&mut self` borrow keeps the returned view from
        // outliving the guard.
        let server = unsafe { ptr.as_mut() };
        Ok(crate::api::Api {
            server,
            shared: &mut self.state,
            plugin: &self.plugin,
        })
    }
}

/// Standalone `json_text` memoizer over an explicit map so callers can split-borrow
/// `self.json_memo` alongside other `ServerCtx` fields (e.g. `raw_personal_sidebars`).
/// Bounded to 512 entries per plugin with half-eviction to avoid full-cache cliff spikes.
#[inline]
pub(crate) fn json_text_memo_in(memo: &mut FxHashMap<String, Text>, json: &str) -> Text {
    const LIMIT: usize = 512;
    if let Some(text) = memo.get(json) {
        return text.clone();
    }
    if memo.len() >= LIMIT {
        let mut keep = false;
        memo.retain(|_, _| {
            keep = !keep;
            keep
        });
    }
    let text = json_text(json);
    memo.insert(json.to_owned(), text.clone());
    text
}

impl beichen_plugin_host::GuiInstanceLookup for ServerCtx {
    fn current_gui_instance(&self, player: &str) -> Option<u64> {
        let ptr = ACTIVE_SERVER.get()?;
        // SAFETY: the live host is installed for this synchronous guest call.
        let server = unsafe { ptr.as_ref() };
        let (eid, p) = player_by_any(server, player)?;
        let owner = server.plugin_guis().get(eid, p.open_menu.as_ref()?.id)?;
        (owner.plugin == self.plugin).then_some(owner.instance)
    }
}

// ---------------------------------------------------------------------------
// Conversions: WIT vocabulary ↔ the Rust host types the API bodies use
// ---------------------------------------------------------------------------

/// `player-id` → `(eid, Uuid)` in a single roster lookup (`ET6`).
#[inline]
pub fn eid_by_any(server: &dyn HostOps, id: &str) -> Option<(i32, Uuid)> {
    if let Ok(u) = Uuid::parse_str(id) {
        return server
            .players()
            .player_uuid_index
            .get(&u)
            .copied()
            .map(|eid| (eid, u));
    }
    let eid = server.find_player(id)?;
    server
        .players()
        .players
        .get(&eid)
        .map(|p| (eid, p.identity.uuid))
}

/// `player-id` → `Uuid`: hyphenated uuid or (case-insensitive) profile name.
#[inline]
pub fn uuid_by_any(server: &dyn HostOps, id: &str) -> Option<Uuid> {
    eid_by_any(server, id).map(|(_, u)| u)
}

/// Live player by `player-id` (uuid or name).
pub fn player_by_any<'a>(server: &'a dyn HostOps, id: &str) -> Option<(i32, &'a Player)> {
    let eid = if let Ok(u) = Uuid::parse_str(id) {
        *server.players().player_uuid_index.get(&u)?
    } else {
        server.find_player(id)?
    };
    server.players().players.get(&eid).map(|p| (eid, p))
}

/// Game-UUID → server eid: the mode-maintained index first, then the
/// server's own roster index.
pub fn eid_of(server: &dyn HostOps, state: &PluginState, uuid: Uuid) -> Option<i32> {
    state
        .uuid_index
        .get(&uuid)
        .copied()
        .or_else(|| server.players().player_uuid_index.get(&uuid).copied())
}

/// `item-stack` wire bytes (`mc_protocol` `Encode`) — a zero-length list is
/// the empty stack (count 0 / air), per the `types.wit` convention.
pub fn stack_to_bytes(stack: &ItemStack) -> Vec<u8> {
    if stack.count <= 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(8);
    stack.encode(&mut out);
    out
}

/// `item-stack` wire bytes → `ItemStack`; `None` = empty slot (air).
/// `Decode` rejects `count <= 0`, so the zero-length list maps to `None`
/// without calling it.
pub fn stack_from_bytes(bytes: &[u8]) -> Option<ItemStack> {
    if bytes.is_empty() {
        return None;
    }
    ItemStack::decode(&mut &bytes[..]).ok()
}

/// Streaming direct JSON → `Text` fast path avoiding the 3-tree
/// `serde_json::Value → mc_nbt::Tag → Text` pipeline for standard text/style/extra
/// components. Any non-standard key (click/hover/translatable/object/raw) or SNBT-in-string
/// returns `Err` so `json_text` seamlessly falls back to the exact reference path.
struct FastText(Text);

struct FastTextSeed {
    depth: u8,
}

impl<'de> serde::de::DeserializeSeed<'de> for FastTextSeed {
    type Value = Text;

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        if self.depth > 32 {
            return Err(serde::de::Error::custom("depth"));
        }
        deserializer.deserialize_any(FastTextVisitor { depth: self.depth })
    }
}

struct FastTextVisitor {
    depth: u8,
}

impl<'de> serde::de::Visitor<'de> for FastTextVisitor {
    type Value = Text;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("fast text component")
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
        if v.trim_start().starts_with('{') {
            return Err(E::custom("snbt-in-string"));
        }
        Ok(Text::literal(v))
    }

    fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
        if v.trim_start().starts_with('{') {
            return Err(E::custom("snbt-in-string"));
        }
        Ok(Text::literal(v))
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let Some(mut head) = seq.next_element_seed(FastTextSeed { depth: self.depth + 1 })? else {
            return Err(serde::de::Error::custom("empty list"));
        };
        while let Some(item) = seq.next_element_seed(FastTextSeed { depth: self.depth + 1 })? {
            head.extra.push(item);
        }
        Ok(head)
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut text_val: Option<String> = None;
        let mut style = mc_protocol::text::Style::default();
        let mut extra: Vec<Text> = Vec::new();
        while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
            match key.as_ref() {
                "text" => {
                    text_val = Some(map.next_value::<String>()?);
                }
                "color" => {
                    let s: std::borrow::Cow<'de, str> = map.next_value()?;
                    let Some(c) = mc_protocol::text::TextColor::parse(&s) else {
                        return Err(serde::de::Error::custom("color"));
                    };
                    style.color = Some(c);
                }
                "bold" => style.bold = Some(map.next_value::<bool>()?),
                "italic" => style.italic = Some(map.next_value::<bool>()?),
                "underlined" => style.underlined = Some(map.next_value::<bool>()?),
                "strikethrough" => style.strikethrough = Some(map.next_value::<bool>()?),
                "obfuscated" => style.obfuscated = Some(map.next_value::<bool>()?),
                "insertion" => style.insertion = Some(map.next_value::<String>()?),
                "shadow_color" => style.shadow_color = Some(map.next_value::<i32>()?),
                "extra" => {
                    struct ExtraSeq {
                        depth: u8,
                    }
                    impl<'de> serde::de::DeserializeSeed<'de> for ExtraSeq {
                        type Value = Vec<Text>;
                        fn deserialize<D: serde::Deserializer<'de>>(
                            self,
                            deserializer: D,
                        ) -> Result<Self::Value, D::Error> {
                            struct V {
                                depth: u8,
                            }
                            impl<'de> serde::de::Visitor<'de> for V {
                                type Value = Vec<Text>;
                                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                                    f.write_str("extra array")
                                }
                                fn visit_seq<S: serde::de::SeqAccess<'de>>(
                                    self,
                                    mut seq: S,
                                ) -> Result<Self::Value, S::Error> {
                                    let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                                    while let Some(el) =
                                        seq.next_element_seed(FastTextSeed { depth: self.depth })?
                                    {
                                        out.push(el);
                                    }
                                    Ok(out)
                                }
                            }
                            deserializer.deserialize_seq(V { depth: self.depth })
                        }
                    }
                    extra = map.next_value_seed(ExtraSeq { depth: self.depth + 1 })?;
                }
                _ => return Err(serde::de::Error::custom("fallback")),
            }
        }
        let Some(text) = text_val else {
            return Err(serde::de::Error::custom("missing text"));
        };
        Ok(Text {
            content: mc_protocol::text::TextContent::Text(text),
            style,
            extra,
        })
    }
}

impl<'de> serde::Deserialize<'de> for FastText {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        serde::de::DeserializeSeed::deserialize(FastTextSeed { depth: 0 }, deserializer)
            .map(FastText)
    }
}

/// `text` (JSON component) → `Text`; falls back to a literal rendering so a
/// malformed plugin message still reaches the player.
pub fn json_text(json: &str) -> Text {
    let trimmed = json.trim_start();
    match trimmed.as_bytes().first() {
        Some(b'{' | b'[' | b'"') => {}
        _ => return Text::literal(json),
    }
    if let Ok(FastText(t)) = serde_json::from_str::<FastText>(trimmed) {
        return t;
    }
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(v) => match Text::from_nbt(&mc_nbt::json_to_nbt(&v)) {
            Ok(t) => t,
            Err(_) => Text::literal(json),
        },
        Err(_) => Text::literal(json),
    }
}

/// `Text` → JSON component: the inverse of `json_text`, for a guest that reads a stored text.
pub fn text_to_json(text: &Text) -> String {
    serde_json::to_string(&mc_nbt::nbt_to_json(&text.to_nbt())).unwrap_or_default()
}

/// Best-effort plain-text render of a JSON component (console routing).
pub fn json_plain(json: &str) -> String {
    fn walk(v: &serde_json::Value, out: &mut String) {
        match v {
            serde_json::Value::String(s) => out.push_str(s),
            serde_json::Value::Object(o) => {
                if let Some(t) = o.get("text").and_then(|t| t.as_str()) {
                    out.push_str(t);
                }
                for key in ["extra", "with"] {
                    if let Some(list) = o.get(key).and_then(|l| l.as_array()) {
                        for e in list {
                            walk(e, out);
                        }
                    }
                }
            }
            serde_json::Value::Array(list) => {
                for e in list {
                    walk(e, out);
                }
            }
            _ => {}
        }
    }
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(v) => {
            let mut s = String::new();
            walk(&v, &mut s);
            if s.is_empty() { json.to_string() } else { s }
        }
        Err(_) => json.to_string(),
    }
}

thread_local! {
    /// Small cache for non-default `BlockState -> String` formatting (`block_state_string`),
    /// avoiding repeated `state.properties()` walks on stairs/leaves/logs/water.
    static BLOCK_STATE_STR_CACHE: std::cell::RefCell<FxHashMap<u16, String>> =
        std::cell::RefCell::new(FxHashMap::default());
}

/// Block state string for the plugin API: `minecraft:oak_stairs[facing=east]`
/// with only the properties that differ from the block's default state, so
/// [`parse_block_state_str`] round-trips it. (Vanilla `StateHolder.toString`
/// prints every property; the short form is deliberate.)
pub fn block_state_string(state: mc_data::block::BlockState) -> String {
    let block = state.block();
    let default = block.default_state();
    if state.0 == default.0 {
        return block.name().to_owned();
    }
    BLOCK_STATE_STR_CACHE.with_borrow_mut(|cache| {
        if let Some(s) = cache.get(&state.0) {
            return s.clone();
        }
        let mut out = block.name().to_owned();
        let mut open = false;
        for (key, value) in &state.properties() {
            if default.property(key) == Some(*value) {
                continue;
            }
            out.push(if open { ',' } else { '[' });
            open = true;
            out.push_str(key);
            out.push('=');
            out.push_str(value);
        }
        if open {
            out.push(']');
        }
        if cache.len() >= 1024 {
            let mut keep = false;
            cache.retain(|_, _| {
                keep = !keep;
                keep
            });
        }
        cache.insert(state.0, out.clone());
        out
    })
}

/// `name` or `name[key=value,…]` → `BlockState` (vanilla `StateHolderParser`
/// read; omitted properties keep the block's defaults).
pub fn parse_block_state_str(s: &str) -> Option<mc_data::block::BlockState> {
    let mut props_stack: [(&str, &str); 12] = [("", ""); 12];
    let mut props_len = 0usize;
    let mut props_heap: Vec<(&str, &str)> = Vec::new();
    let name = match s.split_once('[') {
        Some((n, rest)) => {
            let rest = rest.strip_suffix(']')?;
            if !rest.is_empty() {
                for kv in rest.split(',') {
                    let (k, v) = kv.split_once('=')?;
                    if props_heap.is_empty() && props_len < props_stack.len() {
                        props_stack[props_len] = (k, v);
                        props_len += 1;
                    } else {
                        if props_heap.is_empty() {
                            props_heap.extend_from_slice(&props_stack[..props_len]);
                        }
                        props_heap.push((k, v));
                    }
                }
            }
            n
        }
        None => s,
    };
    let props: &[(&str, &str)] = if props_heap.is_empty() {
        &props_stack[..props_len]
    } else {
        &props_heap
    };
    if name.contains(':') {
        mc_data::block::state_from_name_and_props(name, props)
    } else if name.len() <= 86 {
        let mut buf = [0u8; 96];
        buf[..10].copy_from_slice(b"minecraft:");
        buf[10..10 + name.len()].copy_from_slice(name.as_bytes());
        let full = std::str::from_utf8(&buf[..10 + name.len()]).ok()?;
        mc_data::block::state_from_name_and_props(full, props)
    } else {
        let full = format!("minecraft:{name}");
        mc_data::block::state_from_name_and_props(&full, props)
    }
}

/// Vanilla `Pose` names → ids (`Pose`).
pub fn pose_id(name: &str) -> Option<i32> {
    Some(match name {
        "standing" => 0,
        "fall_flying" => 1,
        "sleeping" => 2,
        "swimming" => 3,
        "spin_attack" => 4,
        "crouching" => 5,
        "long_jumping" => 6,
        "dying" => 7,
        "croaking" => 8,
        "using_tongue" => 9,
        "sitting" => 10,
        "roaring" => 11,
        "sniffing" => 12,
        "emerging" => 13,
        "digging" => 14,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// State-string round-trip: only non-default properties are printed, so
    /// `set-block(get-block(pos))` restores the exact state.
    #[test]
    fn block_state_string_round_trips() {
        let stone = mc_data::block::Block::from_name("minecraft:stone")
            .unwrap()
            .default_state();
        assert_eq!(block_state_string(stone), "minecraft:stone");
        assert_eq!(parse_block_state_str("minecraft:stone"), Some(stone));
        let stairs = mc_data::block::Block::from_name("minecraft:oak_stairs")
            .unwrap()
            .default_state();
        let east = stairs.with_property("facing", "east").unwrap();
        let s = block_state_string(east);
        assert!(s.starts_with("minecraft:oak_stairs["), "{s}");
        assert!(s.contains("facing=east"), "{s}");
        assert_eq!(parse_block_state_str(&s), Some(east));
        // Omitted properties keep defaults; bad input fails closed.
        assert_eq!(
            parse_block_state_str("minecraft:oak_stairs[facing=east]"),
            Some(east)
        );
        assert_eq!(parse_block_state_str("oak_stairs[facing=east]"), Some(east));
        assert_eq!(parse_block_state_str("minecraft:not_a_block"), None);
        assert_eq!(parse_block_state_str("minecraft:stone[bad=1]"), None);
    }

    /// `json_text_memo` returns exactly what `json_text` parses (the cache must not change the wire bytes), reuses the parse for a
    /// repeated string, and drops the map once it is full instead of growing without bound.
    #[test]
    fn json_text_memo_matches_json_text_and_stays_bounded() {
        let dir = std::env::temp_dir().join(format!("beichen-json-memo-{}", std::process::id()));
        let mut ctx = ServerCtx::new("json-memo-test".into(), &dir, None);
        let frame = r##"{"text":"","extra":[{"text":"BeichenMC","color":"#ff8800"},{"text":" Arena","bold":true}]}"##;
        let expected = json_text(frame);
        assert_eq!(ctx.json_text_memo(frame), expected);
        assert_eq!(ctx.json_text_memo(frame), expected, "a repeat reads the cached parse");
        assert_eq!(ctx.json_memo.len(), 1);
        for i in 0..2200 {
            ctx.json_text_memo(&format!(r#"{{"text":"row {i}"}}"#));
        }
        assert!(ctx.json_memo.len() <= 2048, "the cache is bounded (got {})", ctx.json_memo.len());
        assert_eq!(ctx.json_text_memo(frame), expected, "an evicted string parses to the same Text");
    }

    #[test]
    fn forget_personal_sidebar_evicts_both_parsed_and_raw_maps() {
        let dir = std::env::temp_dir().join(format!("beichen-fm6-sb-{}", std::process::id()));
        let mut ctx = ServerCtx::new("fm6-test".into(), &dir, None);
        let u = Uuid::from_u128(0x1234_5678_9abc_def0);
        ctx.state.personal_sidebars.insert(u, SidebarState::default());
        ctx.raw_personal_sidebars.insert(
            u,
            RawSidebar {
                objective: "obj".into(),
                title: "title".into(),
                rows: vec![Some(("a".into(), None))],
            },
        );
        ctx.forget_personal_sidebar(u);
        assert!(!ctx.state.personal_sidebars.contains_key(&u));
        assert!(!ctx.raw_personal_sidebars.contains_key(&u));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fast_text_matches_reference_nbt_path() {
        fn reference(json: &str) -> Text {
            match serde_json::from_str::<serde_json::Value>(json) {
                Ok(v) => Text::from_nbt(&mc_nbt::json_to_nbt(&v))
                    .unwrap_or_else(|_| Text::literal(json)),
                Err(_) => Text::literal(json),
            }
        }
        let cases = [
            "",
            "plain text",
            r#""""#,
            r#""hello world""#,
            r#""line1\nline2\t\"quoted\"""#,
            r#"{"text":"hi"}"#,
            r##"{"text":"BeichenMC","color":"#ff8800","bold":true,"italic":false,"underlined":true,"strikethrough":false,"obfuscated":false}"##,
            r#"{"text":"colored","color":"dark_aqua","shadow_color":123456,"font":"minecraft:alt","insertion":"hello"}"#,
            r##"{"text":"","extra":[{"text":"A","color":"red"},{"text":"B","color":"#00ff00","bold":true},"plain"]}"##,
            r#"[{"text":"one","color":"gold"},{"text":"two","italic":true}]"#,
            r#"[]"#,
            r#"[{"text":"only"}]"#,
            r#""{text:'snbt'}""#,
            r#"{"text":"click","click_event":{"action":"run_command","command":"/help"}}"#,
            r#"{"text":"hover","hover_event":{"action":"show_text","value":{"text":"tip"}}}"#,
            r#"{"translate":"chat.type.text","with":[{"text":"Steve"},{"text":"hi"}]}"#,
            r#"{"text":123}"#,
            r#"{"text":"bad","unknown_key":true}"#,
            r#"{malformed"#,
        ];
        for case in cases {
            assert_eq!(
                json_text(case),
                reference(case),
                "json_text diverged from reference NBT path for input: {case:?}"
            );
        }

        // Half-eviction keeps memo bounded at <= JSON_MEMO_CAP (512).
        let dir = std::env::temp_dir().join(format!("beichen-json-memo-cap-{}", std::process::id()));
        let mut ctx = ServerCtx::new("cap-test".into(), &dir, None);
        for i in 0..900 {
            ctx.json_text_memo(&format!(r#"{{"text":"k{i}"}}"#));
        }
        assert!(
            ctx.json_memo.len() <= 512,
            "expected <= 512 entries, got {}",
            ctx.json_memo.len()
        );
        assert!(
            ctx.json_memo.len() >= 256,
            "half-eviction should retain entries rather than clearing to 0, got {}",
            ctx.json_memo.len()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
