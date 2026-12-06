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
    pub values: HashMap<String, Text>,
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
    /// Set when a periodic `data.yml` flush the disk refused was reported (`flush_data_queued`); the next tick marks the store dirty again.
    pub data_refused: std::sync::Arc<std::sync::atomic::AtomicBool>,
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
    /// `world.set-block`/`set-blocks` writes left this tick (0.2 spec:
    /// 4096/tick/plugin). Reset by `PluginGame::on_tick`.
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
    /// Environment variable names `server.env-var` already refused with a
    /// WARN — dedup so one bad guest call pattern cannot spam the log.
    pub env_warned: std::collections::HashSet<String>,
    /// The manifest's `[egress] allow-hosts` — destinations the private-IP
    /// egress blocklist re-admits for this plugin (S13; absent → every
    /// private/loopback destination refused).
    pub egress_allow: Vec<String>,
    /// The manifest's `[server] allow-console-commands` capability — the
    /// only way `server.run-command-as-console` runs (S15; absent → the
    /// call is a no-op WARN, so a new guest gets nothing by default).
    pub console_commands: bool,
    /// One-shot WARN dedup for a refused `run-command-as-console`.
    pub console_warned: bool,
    /// Bytes the plugin data directory holds: counted from its files when the plugin loads (so no store operation walks the directory on
    /// the tick thread), then kept current by the guest's own writes (`storage.rs` `store_total`).
    pub store_bytes: u64,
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
    /// The most bytes the fs-writer queue may hold before this plugin's writes and appends run on the tick thread instead
    /// (`storage.rs` `storage_write`/`storage_append`). The server's bound; tests lower it for their own state.
    pub queue_limit: u64,
    /// The database connection the manifest grants (`[db] connection`, with `allow = true`).
    /// `None` refuses every `db.query`.
    pub db_connection: Option<String>,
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
        let store_bytes = super::api::storage::dir_bytes(&store_dir);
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
            data_refused: std::sync::Arc::default(),
            save_countdown: 20 * 20,
            store_dir,
            rng: rand::SeedableRng::seed_from_u64(rng_seed.unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0xE57EC7A1)
            })),
            tick: 0,
            console_stack: Vec::new(),
            uuid_index: HashMap::new(),
            perm_cache: PermissionCache::default(),
            block_budget: SET_BLOCK_BUDGET,
            http: None,
            udp: None,
            udp_allow: Vec::new(),
            env_allow: Vec::new(),
            egress_allow: Vec::new(),
            console_commands: false,
            console_warned: false,
            store_bytes,
            store_booked: HashMap::new(),
            store_failed: std::sync::Arc::default(),
            store_refused: HashSet::new(),
            store_unbooked: Vec::new(),
            queue_limit: beichen_world::fswriter::MAX_QUEUED_BYTES,
            db_connection: None,
            perms_writer: false,
            db: None,
            perms_warned: false,
            world_nbt: false,
            world_nbt_warned: false,
            perm_defaults: HashMap::new(),
            env_warned: std::collections::HashSet::new(),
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
            self.data_dirty = true;
        }
        if self.data_dirty {
            self.save_countdown = self.save_countdown.saturating_sub(1);
            if self.save_countdown == 0 {
                self.save_countdown = 20 * 20;
                self.flush_data_queued();
            }
        }
    }

    /// Periodic flush: serialize on the tick thread, write on the fs-writer thread. A tick that
    /// waits for the journal stalls every player, so the write itself never runs here. The dirty
    /// flag clears when the write is queued; a write the disk refuses is retried by a later tick (`data_refused`). The
    /// write is `replace_file` (write, sync, rename), so a crash mid-write leaves the previous
    /// `data.yml`, never a truncated one that would drop every plugin's KV store.
    pub fn flush_data_queued(&mut self) {
        if !self.data_dirty {
            return;
        }
        let text = match serde_yaml::to_string(&self.data) {
            Ok(text) => text,
            Err(e) => {
                tracing::warn!("plugin data.yml encode: {e}");
                return;
            }
        };
        self.data_dirty = false;
        let refused = std::sync::Arc::clone(&self.data_refused);
        beichen_world::fswriter::write_queued_then(self.data_path(), text.into_bytes(), "plugin data.yml", move |landed| {
            if !landed {
                refused.store(true, std::sync::atomic::Ordering::Relaxed);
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

    /// `events.jsonl` writer, started on first use (one writer thread per
    /// plugin that actually logs events).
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
    }

    /// A player left: their personal sidebar page is forgotten, so a later
    /// session starts from the shared page.
    pub fn forget_personal_sidebar(&mut self, player: Uuid) {
        self.personal_sidebars.remove(&player);
    }

    /// Consume one `world.set-block` write from the per-tick budget.
    pub fn take_block_budget(&mut self) -> bool {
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
    /// Back-pointer to the live [`HostOps`]. **Set only for the duration of
    /// a synchronous guest call on the tick thread** and cleared right
    /// after (`Plugins::window_once`'s drop guard, the load window); `None` in
    /// between. Private: the only writer is [`Self::install_server`], whose
    /// safety contract is what [`Self::api`] relies on to mint `&mut dyn HostOps`.
    server: Option<NonNull<dyn HostOps>>,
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
}

// SAFETY: `server` is written only by the plugin bridge, which runs on the
// tick thread and installs it for the duration of a synchronous guest call
// (the `load_file_with_limits` prepare callback covers on-enable; the
// `windowed` drop guard covers every later call). Within a window the game
// slot holds the capture proxy (`Plugins::window_once`), not the real game,
// so a hook that a hostcall fires captures its event instead of reaching the
// host; the real `PluginGame` (and its `PluginHost`) is owned by the outer
// hook's frame and is never reachable through the host during the call.
// The pointer is `None` outside those windows, and the tick thread is the only
// thread that ever drives the host, so moving a `ServerCtx` between stores
// cannot carry a live borrow with it.
unsafe impl Send for ServerCtx {}

impl ServerCtx {
    /// New context for `plugin`, with its own store under
    /// `<plugins_dir>/<plugin>/`.
    pub fn new(plugin: String, plugins_dir: &Path, rng_seed: Option<u64>) -> Self {
        let state = PluginState::load(plugins_dir.join(&plugin), rng_seed);
        let host_perm_node: std::sync::Arc<str> = format!("{plugin}.host").into();
        let staff_perm_node: std::sync::Arc<str> = format!("{plugin}.staff").into();
        Self {
            server: None,
            plugin: plugin.into(),
            state,
            json_memo: FxHashMap::default(),
            host_perm_node,
            staff_perm_node,
            sidebar_rows_scratch: Vec::with_capacity(16),
            raw_personal_sidebars: FxHashMap::default(),
        }
    }

    /// Open this context's guest-call window: [`Self::api`] and
    /// `GuiInstanceLookup::current_gui_instance` reach the host through
    /// `server` until [`Self::clear_server`].
    ///
    /// # Safety
    /// `server` is `None` or points to a live `HostOps` that stays valid until
    /// the window is cleared, and for that whole span the caller touches the
    /// host only through `server` (or a pointer derived from it) while a
    /// guest call can run. All contexts of one host share the same window,
    /// and only the tick thread drives the host.
    pub(super) unsafe fn install_server(&mut self, server: Option<NonNull<dyn HostOps>>) {
        self.server = server;
    }

    /// Close the guest-call window opened by [`Self::install_server`].
    pub(super) fn clear_server(&mut self) {
        self.server = None;
    }

    /// `json_text` memoised per raw JSON string.
    pub fn json_text_memo(&mut self, json: &str) -> Text {
        const LIMIT: usize = 2048;
        if let Some(text) = self.json_memo.get(json) {
            return text.clone();
        }
        if self.json_memo.len() >= LIMIT {
            self.json_memo.clear();
        }
        let text = json_text(json);
        self.json_memo.insert(json.to_owned(), text.clone());
        text
    }

    /// The API view over this context: `(&mut dyn HostOps, &mut PluginState)`.
    /// Fails (trapping the guest call) outside a guest-call window — e.g.
    /// `on-disable` during shutdown, where no host is in scope; state
    /// storage/log calls that need no host stay available there.
    pub fn api(&mut self) -> beichen_plugin_host::wasmtime::Result<crate::api::Api<'_>> {
        let Some(mut ptr) = self.server else {
            return Err(beichen_plugin_host::wasmtime::Error::msg(format!(
                "{}: host call outside a guest-call window",
                self.plugin
            )));
        };
        // SAFETY: `Some(ptr)` was installed by `install_server`, whose contract
        // (valid, reached only through this pointer during the window, tick thread) holds for
        // this synchronous call; `state` is a disjoint field. The `&mut self` borrow keeps the
        // returned view from outliving `clear_server`.
        let server = unsafe { ptr.as_mut() };
        Ok(crate::api::Api {
            server,
            shared: &mut self.state,
            plugin: &self.plugin,
        })
    }
}

impl beichen_plugin_host::GuiInstanceLookup for ServerCtx {
    fn current_gui_instance(&self, player: &str) -> Option<u64> {
        let ptr = self.server?;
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

/// `player-id` → `Uuid`: hyphenated uuid or (case-insensitive) profile name.
pub fn uuid_by_any(server: &dyn HostOps, id: &str) -> Option<Uuid> {
    if let Ok(u) = Uuid::parse_str(id) {
        return server
            .players()
            .player_uuid_index
            .get(&u)
            .map(|eid| server.players().players[eid].identity.uuid);
    }
    let eid = server.find_player(id)?;
    server.players().players.get(&eid).map(|p| p.identity.uuid)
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

/// `text` (JSON component) → `Text`; falls back to a literal rendering so a
/// malformed plugin message still reaches the player.
pub fn json_text(json: &str) -> Text {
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

/// Block state string for the plugin API: `minecraft:oak_stairs[facing=east]`
/// with only the properties that differ from the block's default state, so
/// [`parse_block_state_str`] round-trips it. (Vanilla `StateHolder.toString`
/// prints every property; the short form is deliberate.)
pub fn block_state_string(state: mc_data::block::BlockState) -> String {
    let mut out = state.block().name().to_string();
    let default = state.block().default_state();
    if state.0 != default.0 {
        let mut open = false;
        for (key, value) in state.properties() {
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
    }
    out
}

/// `name` or `name[key=value,…]` → `BlockState` (vanilla `StateHolderParser`
/// read; omitted properties keep the block's defaults).
pub fn parse_block_state_str(s: &str) -> Option<mc_data::block::BlockState> {
    let (name, props) = match s.split_once('[') {
        Some((n, rest)) => {
            let rest = rest.strip_suffix(']')?;
            let mut props: Vec<(&str, &str)> = Vec::new();
            if !rest.is_empty() {
                for kv in rest.split(',') {
                    let (k, v) = kv.split_once('=')?;
                    props.push((k, v));
                }
            }
            (n, props)
        }
        None => (s, Vec::new()),
    };
    let full = if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    };
    mc_data::block::state_from_name_and_props(&full, &props)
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
}
