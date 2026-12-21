//! WASM plugin subsystem (`beichen-plugin-host` wired into the tick
//! thread). Loads `*.wasm` + `<name>.toml` manifests from
//! `config.plugins_dir`, routes the manifest-declared commands to the
//! owning plugin's `on-command`, and dispatches gameplay events through
//! [`PluginGame`] (see `bridge.rs`).
//!
//! Manifest (`<wasm-stem>.toml`, Bukkit `plugin.yml`-style declaration so
//! plugin commands appear in the client's `commands` packet):
//!
//! ```toml
//! commands = ["reglas", "discord"]            # or: [[command]] name="x"
//! [[command]] name="team" replaces-builtin = true   # merge into a builtin root (R92)
//!
//! [limits]                                    # per-plugin sandbox tuning
//! memory_mib = 64
//! call_budget_ms = 25
//! # fuel_per_call = 2000000   # opt-in CPU bound: turns on engine-wide fuel metering
//! ```
//!
//! Declared names become executable literal roots (with a greedy-args
//! child) in the command tree; their handlers route to
//! [`crate::server::Server::game_command`] → `PluginGame::on_command`,
//! which offers the command to the owning plugin first. A name may keep a leading `/` (`"/set"`, WorldEdit's
//! `//set`): the root is then that literal, and the client's `//set stone` reaches the guest as `/set`.
//!
//! Compiled only with `wasm-plugins` (default on). Without the feature
//! `Plugins` is a never-constructed ZST and no plugin game is installed.

pub mod anticheat_guest;
pub mod api;
pub mod bedrock_forms;
mod bridge;
pub mod ctx;
pub mod db;
pub mod event_sink;
pub mod http_worker;
pub mod replay_uploader;
pub(crate) mod udp_worker;

pub use api::gui::team_inventory_sync;
pub use beichen_plugin_host::{enable_perf_map, set_heap_trim_hook};
/// Hot-restart state bounds + sanitizer (canonical definitions live in
/// `beichen-plugin-host` next to the `beichenmc:hot-restart@0.1.0` WIT).
/// Re-exported here so `beichen-server` hot-restart orchestration can apply
/// the same rules to native-mode `on_hot_save` results without taking a
/// direct `beichen-plugin-host` dependency (its `--no-default-features`
/// native build must stay Wasmtime-free — gate use on `wasm-plugins`).
pub use beichen_plugin_host::{
    MAX_PLUGIN_HOT_STATES, MAX_PLUGIN_HOT_STATES_TOTAL_BYTES, MAX_PLUGIN_HOT_STATE_BYTES,
    plugin_hot_state_for, sanitize_plugin_hot_states,
};
pub use bridge::PluginGame;
pub use ctx::{PluginState, SidebarState, TeamState};

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use api::player::PermDefault;
use beichen_plugin_host::{
    CommandSender, Event, EventKind, Limits, MoveBatchItem, MoveBatchVerdict, PluginHost,
    SenderKind,
};
use beichen_state::hooks::{
    EventKind as HookKind, EventMask, GameSlot, HostOps, LootInfo, PluginAdminOp, PluginArgKind,
    PluginCommandPermRule, PluginCommandSpec, PluginManifestArg, PluginManifestSub,
};
use beichen_state::permissions::PermissionInheritance;
use beichen_state::profile::{PluginWindow, Profile};
use ctx::ServerCtx;

pub(crate) type HostPtr = Option<NonNull<dyn HostOps>>;

#[inline]
pub(crate) fn host_ptr(host: &mut dyn HostOps) -> HostPtr {
    // SAFETY: `HostPtr` is strictly scoped to a synchronous plugin call window
    // and cleared on drop/return by `Plugins::windowed` before `host` ends.
    let ptr: NonNull<dyn HostOps + '_> = NonNull::from(host);
    let erased: NonNull<dyn HostOps + 'static> = unsafe { std::mem::transmute(ptr) };
    Some(erased)
}

/// Dispatch `LootInfo` through the active [`GameHooks`].
pub fn dispatch_loot_to_guests(server: &mut dyn HostOps, info: &mut LootInfo<'_>) {
    let mut game = server.take_game_slot();
    if let Some(g) = game.as_mut() {
        g.on_loot_with_host(server, info);
    }
    let _ = server.swap_game_slot(game);
}

/// Dispatch a hopper world-item pickup through the active [`GameHooks`].
pub fn dispatch_hopper_pickup_to_guests(
    server: &mut dyn HostOps,
    pos: mc_data::math::BlockPos,
    stack: &mc_protocol::item::ItemStack,
) -> bool {
    let mut game = server.take_game_slot();
    let allow = match game.as_mut() {
        Some(g) => g.on_hopper_pickup_with_host(server, pos, stack),
        None => true,
    };
    let _ = server.swap_game_slot(game);
    allow
}

/// Ask the active [`GameHooks`] for dynamic command tab-completions.
pub fn suggest_to_guests(
    server: &mut dyn HostOps,
    player: Option<i32>,
    command: &str,
) -> Option<Vec<String>> {
    let mut game = server.take_game_slot();
    let result = game
        .as_mut()
        .and_then(|g| g.suggest_command(server, player, command));
    let _ = server.swap_game_slot(game);
    result
}

/// `doCloseContainer` removes the old menu before a replacement opens. Take its ownership here,
/// including when a guest call has installed the hostless capture proxy.
pub fn on_menu_close(server: &mut dyn HostOps, player: i32, menu: &beichen_menu::Menu) {
    let owner = server.plugin_guis_mut().close(player, menu);
    let mut game = server.take_game_slot();
    if let Some(mode) = game.as_mut() {
        mode.on_menu_close_owned(server, player, menu, owner);
    }
    let _ = server.swap_game_slot(game);
}

/// Load manifest-declared plugins and wrap the current game hooks.
pub fn install(server: &mut dyn HostOps) {
    if !server
        .core()
        .features
        .contains(beichen_state::features::Feature::Plugins)
    {
        return;
    }
    let dir = plugins_dir(&server.core().config);
    let Some(plugins) = load_plugins(server, &dir) else {
        return;
    };
    server.set_plugin_commands(plugins.declared_commands());
    let count = plugins.plugin_count();
    let prev = server.swap_game_slot(GameSlot::new(None));
    let wrapped = PluginGame::new(prev.into_inner(), plugins);
    server.set_game_hooks(Box::new(wrapped));
    if count > 0 {
        tracing::info!("wasm plugins: game mode wrapped (PluginGame, {count} loaded)");
    } else {
        tracing::debug!("wasm plugins: game mode wrapped (PluginGame, 0 loaded; hot-load ready)");
    }
}

/// Plugins dir resolution: `config.plugins_dir` or `<cwd>/plugins`.
pub fn plugins_dir(config: &beichen_net::config::Config) -> PathBuf {
    config
        .plugins_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("plugins"))
}

/// Discover plugin artifact files in `dir`, preferring precompiled `*.cwasm`
/// over raw `*.wasm` for the same plugin stem, sorted deterministically.
pub fn discover_plugin_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut by_stem: BTreeMap<String, PathBuf> = BTreeMap::new();
    for entry in rd.filter_map(|e| e.ok()) {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        if ext != "cwasm" && ext != "wasm" {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let key = stem.to_ascii_lowercase();
        match by_stem.get(&key) {
            Some(existing) if existing.extension().and_then(|s| s.to_str()) == Some("cwasm") => {}
            _ => {
                by_stem.insert(key, path);
            }
        }
    }
    by_stem.into_values().collect()
}

/// Load the plugin subsystem for `dir`. Declared commands are registered via
/// [`HostOps::register_plugin_command`] so clients see them.
pub fn load_plugins(server: &mut dyn HostOps, dir: &Path) -> Option<Plugins> {
    Plugins::load(server, dir)
}

/// Command-tree metadata retained per loaded plugin so `/plugin load|reload|unload`
/// can rebuild the server's Brigadier command tree cleanly without restarting.
struct StoredPluginManifest {
    version: Option<String>,
    commands: Vec<(String, u8)>,
    trees: HashMap<String, Vec<ManifestArg>>,
    replaces: Vec<String>,
    literals: HashMap<String, Vec<String>>,
    subs: HashMap<String, Vec<ManifestSub>>,
    command_permissions: Vec<(Vec<String>, PluginCommandPermRule)>,
    permission_cache: Option<beichen_state::permissions::PermissionCache>,
}

/// The plugin subsystem owned by [`PluginGame`] (tick thread): the
/// `PluginHost<ServerCtx>` plus the declared-command table and per-plugin
/// command manifests.
pub struct Plugins {
    host: Option<PluginHost<ServerCtx>>,
    is_capture: bool,
    rng_seed: Option<u64>,
    dir: PathBuf,
    manifests: BTreeMap<String, StoredPluginManifest>,
    declared: HashMap<String, String>,
    // Never replace the dispatcher or close a menu from inside its own callback.
    retired: Vec<String>,
    listen_base: EventMask,
    cached_listen_mask: EventMask,
    cached_supports_block_physics: bool,
    tick_counter: std::sync::Arc<std::sync::atomic::AtomicU64>,
    any_data_dirty: std::sync::Arc<std::sync::atomic::AtomicBool>,
    captured_kinds: std::sync::Arc<[EventKind]>,
    cached_proxy: Option<GameSlot>,
    proxy_listen_version: Option<u64>,
    published_listen: Option<(EventMask, u64)>,
    published_portal_version: Option<u64>,
}

const MAX_NESTED_DEPTH: u8 = 4;
const NESTED_EVENT_BUDGET: usize = 4096;

enum Notification {
    Event(Event),
    Damage(beichen_plugin_host::DamageReceipt),
}

type CapturedEvent = (u8, Notification, Option<beichen_plugin_host::GuiOwner>);

thread_local! {
    static PENDING: std::cell::RefCell<std::collections::VecDeque<CapturedEvent>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    static DELIVERY_DEPTH: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static WINDOW_CAPTURED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static DEPTH_WARNED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BUDGET_WARNED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn capture(event: Event, owner: Option<beichen_plugin_host::GuiOwner>) {
    capture_notification(Notification::Event(event), owner);
}

fn capture_notification(event: Notification, owner: Option<beichen_plugin_host::GuiOwner>) {
    let depth = DELIVERY_DEPTH.get() + 1;
    if depth > MAX_NESTED_DEPTH {
        if !DEPTH_WARNED.replace(true) {
            tracing::warn!("plugin event dropped: nested deeper than {MAX_NESTED_DEPTH} (later ones this window are not logged)");
        }
        return;
    }
    let captured = WINDOW_CAPTURED.get();
    if captured >= NESTED_EVENT_BUDGET {
        if !BUDGET_WARNED.replace(true) {
            tracing::warn!("plugin events dropped: a guest call raised more than {NESTED_EVENT_BUDGET} nested gameplay events (later ones this window are not logged)");
        }
        return;
    }
    WINDOW_CAPTURED.set(captured + 1);
    PENDING.with_borrow_mut(|q| q.push_back((depth, event, owner)));
}

fn start_window() {
    WINDOW_CAPTURED.set(0);
    DEPTH_WARNED.set(false);
    BUDGET_WARNED.set(false);
}

fn deliver_pending(mut deliver: impl FnMut(Notification, Option<beichen_plugin_host::GuiOwner>)) {
    while let Some((depth, event, owner)) = PENDING.with_borrow_mut(std::collections::VecDeque::pop_front) {
        DELIVERY_DEPTH.set(depth);
        deliver(event, owner);
    }
    DELIVERY_DEPTH.set(0);
}

/// Kick off boot-time plugin prewarm on a dedicated background thread while the
/// server opens its levels. Pre-verifies `.cwasm` manifests (once per dir),
/// compiles any cache misses when `compiler` is enabled, and parallel-deserializes
/// all [`Component`]s into a shared runtime [`Engine`] returned as a
/// [`beichen_plugin_host::PrewarmedBundle`] for [`Plugins::load`] to adopt directly.
pub fn spawn_prewarm(
    config: &beichen_net::config::Config,
    features: &beichen_state::features::FeatureSet,
) -> Option<beichen_state::hooks::PluginPrewarmHandle> {
    if !features.contains(beichen_state::features::Feature::Plugins) {
        return None;
    }
    let dir = plugins_dir(config);
    let files = discover_plugin_files(&dir);
    if files.is_empty() {
        return None;
    }
    let cache_dir = dir.join(".compiled");
    match std::thread::Builder::new()
        .name("plugin-prewarm".into())
        .spawn(move || -> Option<Box<dyn std::any::Any + Send + 'static>> {
            let fuel = files.iter().any(|f| manifest_has_fuel(f));
            match beichen_plugin_host::prewarm_bundle(&dir, &cache_dir, &files, fuel) {
                Ok(bundle) => {
                    tracing::debug!(
                        hits = bundle.cache_hits,
                        misses = bundle.cache_misses,
                        components = bundle.components.len(),
                        "plugin prewarm bundle ready"
                    );
                    Some(Box::new(bundle))
                }
                Err(e) => {
                    tracing::warn!("plugin prewarm bundle failed: {e:#}");
                    None
                }
            }
        }) {
        Ok(h) => Some(h),
        Err(e) => {
            tracing::warn!("plugin prewarm thread could not be spawned: {e}");
            None
        }
    }
}

fn listen_of(base: EventMask, host: Option<&PluginHost<ServerCtx>>) -> EventMask {
    let mut mask = base.with(HookKind::Tick).with(HookKind::Command);
    if let Some(host) = host {
        if host.any_supports_damage_receipts() {
            mask = mask.with(HookKind::DamageCommitted);
        }
        if host.any_supports_enchant_offers() {
            mask = mask.with(HookKind::EnchantOffers);
        }
        for kind in host.listened_kinds() {
            for k in bridge::wit_kind_mask(*kind) {
                mask = mask.with(*k);
            }
        }
    }
    mask
}

impl Plugins {
    /// Create the host + load every `*.cwasm` (preferred) / `*.wasm` in `dir`.
    pub fn load(server: &mut dyn HostOps, dir: &Path) -> Option<Self> {
        let rng_seed = server.core().rng_seed;
        let files = if dir.is_dir() {
            discover_plugin_files(dir)
        } else {
            tracing::debug!("plugins dir {} missing; plugin host idle", dir.display());
            Vec::new()
        };
        let manifests: Vec<_> = files
            .into_iter()
            .map(|f| {
                let manifest = load_manifest_full(&f);
                (f, manifest)
            })
            .collect();
        if manifests.is_empty() {
            // Defer Wasmtime `Engine` / Cranelift / epoch-ticker allocation when
            // no plugins are present at boot; `ensure_host` materializes it on
            // demand if an operator later runs `/plugin load <name>`.
            tracing::debug!(
                "no plugins found in {}; deferring Wasmtime host creation",
                dir.display()
            );
            return Some(Self {
                host: None,
                is_capture: false,
                rng_seed,
                dir: dir.to_path_buf(),
                manifests: BTreeMap::new(),
                retired: Vec::new(),
                declared: HashMap::new(),
                listen_base: EventMask::EMPTY,
                cached_listen_mask: listen_of(EventMask::EMPTY, None),
                cached_supports_block_physics: false,
                tick_counter: std::sync::Arc::default(),
                any_data_dirty: std::sync::Arc::default(),
                captured_kinds: std::sync::Arc::from(Vec::new()),
                cached_proxy: None,
                proxy_listen_version: None,
                published_listen: None,
                published_portal_version: None,
            });
        }
        let host_limits = Limits {
            fuel_per_call: manifests
                .iter()
                .find_map(|(_, manifest)| manifest.limits.fuel_per_call),
            ..Limits::default()
        };
        let sp = host_ptr(server);
        // Join the background prewarm thread BEFORE building `PluginHost` so we can
        // adopt its shared runtime `Engine` and pre-deserialized `Component`s directly
        // (zero second `.wasm` read, zero second SHA-256, zero second `manifest.txt` read).
        // SAFETY: `sp` is the live `&mut dyn HostOps` argument; no guest runs yet.
        let prewarmed: Option<beichen_plugin_host::PrewarmedBundle> = unsafe {
            sp.unwrap().as_mut().take_plugin_prewarm()
        }
        .and_then(|h| h.join().ok().flatten())
        .and_then(|boxed| boxed.downcast::<beichen_plugin_host::PrewarmedBundle>().ok())
        .map(|b| *b)
        .filter(|bundle| bundle.fuel == host_limits.fuel_per_call.is_some());

        let ctx_dir = dir.to_path_buf();
        let tick_counter = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let any_data_dirty = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let tc = std::sync::Arc::clone(&tick_counter);
        let ad = std::sync::Arc::clone(&any_data_dirty);
        let factory = move |name: &str| {
            ServerCtx::new_with_shared(
                name.to_string(),
                &ctx_dir,
                rng_seed,
                std::sync::Arc::clone(&tc),
                std::sync::Arc::clone(&ad),
            )
        };
        let (mut host, prewarmed_components) = match prewarmed {
            Some(bundle) => match PluginHost::with_prewarmed_engine(
                factory,
                host_limits,
                bundle.engine,
                bundle.cache_hits,
                bundle.cache_misses,
            ) {
                Ok(h) => (h, bundle.components),
                Err(e) => {
                    tracing::error!("plugin host init failed: {e:#}; plugins disabled");
                    return None;
                }
            },
            None => match PluginHost::with_limits(factory, host_limits) {
                Ok(h) => (h, HashMap::new()),
                Err(e) => {
                    tracing::error!("plugin host init failed: {e:#}; plugins disabled");
                    return None;
                }
            },
        };
        host.set_cache_dir(Some(dir.join(".compiled")));
        host.set_vanilla_data_dir(mc_data::resolve_data_dir().ok());
        // Pre-link all prewarmed components in parallel (`linker.instantiate_pre`)
        // before running sequential `on-enable` hooks in deterministic manifest order.
        let mut prepared_map = host.prepare_components_parallel(prewarmed_components);
        let mut declared = HashMap::new();
        let mut stored_manifests = BTreeMap::new();
        for (
            file,
            Manifest {
                version,
                commands,
                limits,
                trees,
                replaces,
                literals,
                env_allow,
                subs,
                perm_defaults,
                perm_inheritance,
                command_permissions,
                caps,
            },
        ) in manifests
        {
            let mut permission_cache = None;
            let recipe_ids = crate::api::recipes::RecipeIds::default();
            let has_cmd_perms = !command_permissions.is_empty();
            let prepared = prepared_map.remove(&file).and_then(|res| match res {
                Ok(p) => Some(p),
                Err(e) => {
                    tracing::warn!(
                        "plugin parallel instantiate_pre failed {}: {e:#}; retrying sequentially",
                        file.display()
                    );
                    None
                }
            });
            let loaded = {
                // SAFETY: `sp` outlives this one synchronous on-enable call.
                let _win = unsafe { ctx::ServerWindowGuard::enter(sp) };
                let prepare_ctx = |ctx: &mut ServerCtx| {
                    ctx.state.recipe_ids = recipe_ids.clone();
                    ctx.state.env_allow = env_allow;
                    ctx.state.perm_defaults = perm_defaults;
                    ctx.state.perm_inheritance = perm_inheritance;
                    if has_cmd_perms {
                        permission_cache = Some(ctx.state.perm_cache.clone());
                    }
                    caps.apply(&mut ctx.state);
                };
                match prepared {
                    Some(prep) => host.load_prepared_with_limits(&file, prep, limits, prepare_ctx),
                    None => host.load_file_with_limits(&file, limits, prepare_ctx),
                }
            };
            // SAFETY: on-enable window is closed; no guest context holds `sp`.
            let server = unsafe { sp.unwrap().as_mut() };
            match loaded {
                Ok(()) => {
                    let name = file
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    tracing::info!("plugin {name} loaded from {}", file.display());
                    let stored = StoredPluginManifest {
                        version,
                        commands,
                        trees,
                        replaces,
                        literals,
                        subs,
                        command_permissions,
                        permission_cache,
                    };
                    register_manifest_commands(server, &name, &stored, &mut declared);
                    stored_manifests.insert(name, stored);
                }
                Err(e) => {
                    tracing::warn!("plugin load failed {}: {e:#}", file.display());
                    if let Some(stem) = file.file_stem() {
                        crate::api::recipes::cleanup_plugin_recipes(
                            &stem.to_string_lossy(),
                            &recipe_ids,
                        );
                    }
                }
            }
        }
        beichen_state::trim_allocator();
        let cached_listen_mask = listen_of(EventMask::EMPTY, Some(&host));
        let cached_supports_block_physics = host.any_supports_block_physics();
        let initial_portal_version = host.portal_handler_version();
        Some(Self {
            host: Some(host),
            is_capture: false,
            rng_seed,
            dir: dir.to_path_buf(),
            manifests: stored_manifests,
            retired: Vec::new(),
            declared,
            listen_base: EventMask::EMPTY,
            cached_listen_mask,
            cached_supports_block_physics,
            tick_counter,
            any_data_dirty,
            captured_kinds: std::sync::Arc::from(Vec::new()),
            cached_proxy: None,
            proxy_listen_version: None,
            published_listen: None,
            published_portal_version: Some(initial_portal_version),
        })
    }

    fn ensure_host(
        &mut self,
        fuel_per_call: Option<u64>,
    ) -> Result<&mut PluginHost<ServerCtx>, String> {
        if self.host.is_none() {
            let ctx_dir = self.dir.clone();
            let rng_seed = self.rng_seed;
            let tc = std::sync::Arc::clone(&self.tick_counter);
            let ad = std::sync::Arc::clone(&self.any_data_dirty);
            let host_limits = Limits {
                fuel_per_call,
                ..Limits::default()
            };
            let mut host = PluginHost::with_limits(
                move |name| {
                    ServerCtx::new_with_shared(
                        name.to_string(),
                        &ctx_dir,
                        rng_seed,
                        std::sync::Arc::clone(&tc),
                        std::sync::Arc::clone(&ad),
                    )
                },
                host_limits,
            )
            .map_err(|e| format!("plugin host init failed: {e:#}"))?;
            host.set_cache_dir(Some(self.dir.join(".compiled")));
            host.set_vanilla_data_dir(mc_data::resolve_data_dir().ok());
            self.host = Some(host);
        }
        Ok(self.host.as_mut().expect("host initialized"))
    }

    pub(crate) fn capture(listened: std::sync::Arc<[EventKind]>) -> Self {
        Self {
            host: None,
            is_capture: true,
            rng_seed: None,
            dir: PathBuf::new(),
            manifests: BTreeMap::new(),
            retired: Vec::new(),
            declared: HashMap::new(),
            listen_base: EventMask::EMPTY,
            cached_listen_mask: listen_of(EventMask::EMPTY, None),
            cached_supports_block_physics: false,
            tick_counter: std::sync::Arc::default(),
            any_data_dirty: std::sync::Arc::default(),
            captured_kinds: listened,
            cached_proxy: None,
            proxy_listen_version: None,
            published_listen: None,
            published_portal_version: None,
        }
    }

    pub(crate) fn set_listen_base(&mut self, base: EventMask) {
        self.listen_base = base;
        self.refresh_caches();
    }

    #[inline]
    fn refresh_caches(&mut self) {
        self.cached_listen_mask = listen_of(self.listen_base, self.host.as_ref());
        self.cached_supports_block_physics = self
            .host
            .as_ref()
            .is_some_and(|h| h.any_supports_block_physics());
    }

    pub(crate) fn is_capture(&self) -> bool {
        self.is_capture
    }

    pub fn declared_commands(&self) -> Vec<String> {
        self.declared.keys().cloned().collect()
    }

    /// Declared owner for `label`: exact match first (the common,
    /// already-lowercase form — no allocation), then a Unicode-lowercase
    /// retry. The retry matters for accented roots in any case
    /// (`CAFÉ`, and roots made only of accented uppercase letters
    /// such as `ÁÉÍ`, whose bytes are never ASCII-uppercase).
    fn declared_owner(&self, label: &str) -> Option<&str> {
        if let Some(owner) = self.declared.get(label) {
            return Some(owner.as_str());
        }
        if label.chars().any(|c| c.is_uppercase()) {
            self.declared.get(&label.to_lowercase()).map(|s| s.as_str())
        } else {
            None
        }
    }

    pub fn owner_of(&self, label: &str) -> Option<&str> {
        self.declared_owner(label)
    }

    pub fn is_plugin_command(&self, name: &str) -> bool {
        self.declared_owner(name).is_some()
    }

    pub fn any_enabled(&self) -> bool {
        self.host.as_ref().is_some_and(|h| h.any_enabled())
    }

    pub fn plugin_count(&self) -> usize {
        self.host.as_ref().map_or(0, |h| h.plugin_count())
    }

    #[inline]
    pub fn listen_mask(&self) -> EventMask {
        self.cached_listen_mask
    }

    pub fn has_enabled_handler(&self, kind: EventKind) -> bool {
        match &self.host {
            Some(h) => h.has_enabled_handler(kind),
            None => self.captured_kinds.contains(&kind),
        }
    }

    pub fn supports_tick_batch(&self) -> bool {
        self.host.as_ref().is_some_and(|h| h.any_supports_tick_batch())
    }

    #[inline]
    pub fn supports_block_physics(&self) -> bool {
        self.cached_supports_block_physics
    }

    #[allow(clippy::too_many_arguments)]
    pub fn block_piston_allowed(
        &mut self,
        world: &str,
        piston: mc_data::math::BlockPos,
        direction: u8,
        extending: bool,
        moved_from: &[mc_data::math::BlockPos],
        moved_to: &[mc_data::math::BlockPos],
        destroyed: &[mc_data::math::BlockPos],
    ) -> bool {
        if !self.cached_supports_block_physics {
            return true;
        }
        let Some(host) = self.host.as_mut() else {
            return true;
        };
        let to_wit = |p: mc_data::math::BlockPos| beichen_plugin_host::BlockPhysicsPos {
            x: p.x,
            y: p.y,
            z: p.z,
        };
        let mf: Vec<_> = moved_from.iter().copied().map(to_wit).collect();
        let mt: Vec<_> = moved_to.iter().copied().map(to_wit).collect();
        let ds: Vec<_> = destroyed.iter().copied().map(to_wit).collect();
        !host.dispatch_block_piston(world, to_wit(piston), direction, extending, &mf, &mt, &ds)
    }

    pub fn block_from_to_allowed(
        &mut self,
        world: &str,
        from: mc_data::math::BlockPos,
        to: mc_data::math::BlockPos,
        fluid: &str,
    ) -> bool {
        if !self.cached_supports_block_physics {
            return true;
        }
        let Some(host) = self.host.as_mut() else {
            return true;
        };
        let f = beichen_plugin_host::BlockPhysicsPos {
            x: from.x,
            y: from.y,
            z: from.z,
        };
        let t = beichen_plugin_host::BlockPhysicsPos {
            x: to.x,
            y: to.y,
            z: to.z,
        };
        !host.dispatch_block_from_to(world, f, t, fluid)
    }

    pub fn block_spread_allowed(
        &mut self,
        world: &str,
        source: mc_data::math::BlockPos,
        target: mc_data::math::BlockPos,
        block: &str,
    ) -> bool {
        if !self.cached_supports_block_physics {
            return true;
        }
        let Some(host) = self.host.as_mut() else {
            return true;
        };
        let s = beichen_plugin_host::BlockPhysicsPos {
            x: source.x,
            y: source.y,
            z: source.z,
        };
        let t = beichen_plugin_host::BlockPhysicsPos {
            x: target.x,
            y: target.y,
            z: target.z,
        };
        !host.dispatch_block_spread(world, s, t, block)
    }

    pub fn has_unbatched_handler(&self, kind: EventKind) -> bool {
        match &self.host {
            Some(h) => h.has_unbatched_handler(kind),
            None => self.captured_kinds.contains(&kind),
        }
    }

    pub fn guest_enabled(&self, name: &str) -> bool {
        match &self.host {
            Some(h) => h.is_enabled(name),
            None => self.is_capture,
        }
    }

    pub fn channel_listened(&self, channel: &str) -> bool {
        self.host
            .as_ref()
            .map_or(self.is_capture, |h| h.channel_listened(channel))
    }

    #[inline]
    pub fn supports_damage_receipts(&self) -> bool {
        self.host
            .as_ref()
            .map_or(self.is_capture, |h| h.any_supports_damage_receipts())
    }

    pub fn plugin_files(&self) -> Vec<beichen_plugin_host::PluginInfo> {
        self.host.as_ref().map_or_else(Vec::new, |h| h.plugins())
    }

    /// `(plugin_name, version)` pairs for every loaded plugin that declared `version = "..."` in its manifest.
    pub fn loaded_plugin_versions(&self) -> Vec<(String, String)> {
        self.manifests
            .iter()
            .filter_map(|(name, m)| m.version.as_ref().map(|v| (name.clone(), v.clone())))
            .collect()
    }

    pub fn set_profiling(&mut self, on: bool) {
        if let Some(h) = self.host.as_mut() {
            h.set_profiling(on);
        }
    }

    pub fn take_stats(&mut self) -> Vec<(String, beichen_plugin_host::PluginStats)> {
        self.host.as_mut().map_or_else(Vec::new, |h| h.take_stats())
    }

    pub fn peek_stats(&self) -> Vec<(String, beichen_plugin_host::PluginStats)> {
        self.host.as_ref().map_or_else(Vec::new, |h| h.peek_stats())
    }

    #[inline(always)]
    fn windowed<R>(
        &mut self,
        server: HostPtr,
        f: impl FnOnce(&mut PluginHost<ServerCtx>) -> R,
    ) -> R {
        start_window();
        let out = self.window_once(server, f);
        self.deliver_captured(server);
        out
    }

    #[inline(always)]
    fn window_once<R>(
        &mut self,
        server: HostPtr,
        f: impl FnOnce(&mut PluginHost<ServerCtx>) -> R,
    ) -> R {
        let mut f = Some(f);
        let mut out = None;
        self.window_once_dyn(server, &mut |host| {
            let f = f.take().expect("window_once callback runs once");
            out = Some(f(host));
        });
        out.expect("window_once callback runs once")
    }

    #[inline(never)]
    fn window_once_dyn(
        &mut self,
        server: HostPtr,
        f: &mut dyn FnMut(&mut PluginHost<ServerCtx>),
    ) {
        let base = self.listen_base;
        let cached_listen_mask = &mut self.cached_listen_mask;
        let cached_supports_block_physics = &mut self.cached_supports_block_physics;
        let cached_proxy_slot = &mut self.cached_proxy;
        let proxy_listen_version = &mut self.proxy_listen_version;
        let published_listen = &mut self.published_listen;
        let published_portal_version = &mut self.published_portal_version;
        let host = self
            .host
            .as_mut()
            .expect("guest windows open only on the live host, never on the capture proxy");
        // ET6: single tick-thread `Cell<HostPtr>` window (1 TLS write instead of 2*N Store touches).
        let _server_guard = unsafe { ctx::ServerWindowGuard::enter(server) };
        let shadowed = server.map(|mut ptr| {
            let cur_ver = host.listen_version();
            let proxy_slot = match cached_proxy_slot.take() {
                Some(mut slot) => {
                    if *proxy_listen_version != Some(cur_ver) {
                        let listened = host.listened_kinds_shared();
                        if let Some(pg) = slot
                            .as_deref_mut()
                            .and_then(|g| g.as_any_mut())
                            .and_then(|a| a.downcast_mut::<PluginGame>())
                            && !std::sync::Arc::ptr_eq(&pg.plugins.captured_kinds, &listened)
                        {
                            pg.plugins.captured_kinds = listened;
                        }
                        *proxy_listen_version = Some(cur_ver);
                    }
                    slot
                }
                None => {
                    let listened = host.listened_kinds_shared();
                    *proxy_listen_version = Some(cur_ver);
                    GameSlot::shadow(Some(PluginGame::capture_proxy(listened)))
                }
            };
            unsafe { ptr.as_mut().swap_game_slot(proxy_slot) }
        });
        struct Window<'a> {
            host: &'a mut PluginHost<ServerCtx>,
            server: HostPtr,
            shadowed: Option<GameSlot>,
            cached_proxy: &'a mut Option<GameSlot>,
        }
        impl Drop for Window<'_> {
            fn drop(&mut self) {
                if let (Some(prev), Some(mut ptr)) = (self.shadowed.take(), self.server) {
                    let proxy = unsafe { ptr.as_mut().swap_game_slot(prev) };
                    *self.cached_proxy = Some(proxy);
                }
            }
        }
        let guard = Window {
            host,
            server,
            shadowed,
            cached_proxy: cached_proxy_slot,
        };
        f(&mut *guard.host);
        let trapped = guard.host.take_disabled_plugins();
        if !trapped.is_empty() {
            Self::cleanup_trapped_plugins(guard.host, &trapped);
            self.retired.extend(trapped);
            *cached_supports_block_physics = guard.host.any_supports_block_physics();
        }
        let key = (base, guard.host.listen_version());
        if *published_listen != Some(key) {
            let mask = listen_of(base, Some(&*guard.host));
            *cached_listen_mask = mask;
            *cached_supports_block_physics = guard.host.any_supports_block_physics();
            let portal_ver = guard.host.portal_handler_version();
            if let Some(mut ptr) = server {
                // SAFETY: `ptr` is the live `&mut dyn HostOps` of the hook that opened this window.
                let srv = unsafe { ptr.as_mut() };
                srv.set_listen_mask(mask);
                if *published_portal_version != Some(portal_ver) {
                    srv.players_mut().portal_trusted.clear();
                    *published_portal_version = Some(portal_ver);
                }
                *published_listen = Some(key);
            }
        }
    }

    fn deliver_captured(&mut self, server: HostPtr) {
        if WINDOW_CAPTURED.get() == 0 {
            return;
        }
        if server.is_none() {
            PENDING.with_borrow_mut(std::collections::VecDeque::clear);
            return;
        }
        deliver_pending(|event, owner| {
            self.window_once(server, |host| match event {
                Notification::Event(ev) => {
                    host.dispatch_with_gui(ev, owner.as_ref(), |_| {});
                }
                Notification::Damage(hit) => host.dispatch_damage_committed(&hit),
            });
        });
    }

    /// Synchronous enchanting-preview verdicts from every exporting guest
    /// (AND-folded per slot in the host). During a capture window no
    /// synchronous query can run, so every offer is allowed — capture is
    /// observation-only plumbing, never a live preview.
    pub fn enchant_offers_allowed(
        &mut self,
        server: HostPtr,
        offers: &[beichen_plugin_host::EnchantPreviewOffer],
    ) -> Vec<bool> {
        if self.is_capture()
            || !self
                .host
                .as_ref()
                .is_some_and(|h| h.any_supports_enchant_offers())
        {
            return vec![true; offers.len()];
        }
        let win = PluginWindow::new();
        let out = self.windowed(server, |host| host.dispatch_enchant_offers(offers));
        unsafe { win.close(profile_ptr(server)) };
        out
    }

    /// O(1) cached check for whether any enabled guest exports `beichenmc:lunge@0.1.0`.
    pub fn any_supports_lunge_cooldown(&self) -> bool {
        !self.is_capture()
            && self
                .host
                .as_ref()
                .is_some_and(|h| h.any_supports_lunge_cooldown())
    }

    /// Synchronous lunge cooldown query across all exporting guests (max non-negative ticks).
    /// Capture windows return `0`.
    pub fn lunge_cooldown(
        &mut self,
        server: HostPtr,
        player: &str,
        level: i32,
    ) -> i32 {
        if !self.any_supports_lunge_cooldown() {
            return 0;
        }
        let win = PluginWindow::new();
        let out = self.windowed(server, |host| host.dispatch_lunge_cooldown(player, level));
        unsafe { win.close(profile_ptr(server)) };
        out
    }

    fn damage_committed(&mut self, server: HostPtr, hit: beichen_plugin_host::DamageReceipt) {
        if self.is_capture() {
            capture_notification(Notification::Damage(hit), None);
        } else if self.host.is_some() {
            let win = PluginWindow::new();
            self.windowed(server, |host| host.dispatch_damage_committed(&hit));
            unsafe { win.close(profile_ptr(server)) };
        }
    }

    fn cleanup_trapped_plugins(host: &mut PluginHost<ServerCtx>, trapped: &[String]) {
        let is_trapped = |name: &str| trapped.iter().any(|t| t == name);
        host.for_each_ctx(|c| {
            if is_trapped(&c.plugin) {
                crate::api::recipes::cleanup_plugin_recipes(&c.plugin, &c.state.recipe_ids);
            }
        });
    }

    fn retire_disabled(&mut self, server: &mut dyn HostOps) {
        // Physics hooks can also trap outside a guest window.
        if let Some(host) = self.host.as_mut() {
            let trapped = host.take_disabled_plugins();
            if !trapped.is_empty() {
                Self::cleanup_trapped_plugins(host, &trapped);
                self.retired.extend(trapped);
            }
        }
        if self.retired.is_empty() {
            return;
        }
        let mut commands_changed = false;
        for name in self.retired.drain(..) {
            if self.host.as_ref().is_some_and(|host| host.is_enabled(&name)) {
                continue;
            }
            close_plugin_menus(server, &name);
            if let Some(manifest) = self.manifests.get(&name) {
                commands_changed |= !manifest.commands.is_empty();
            }
        }
        if commands_changed {
            self.rebuild_all_commands(server);
        }
        self.sync_listen_mask(server);
    }

    fn ctxs(&mut self, f: impl FnMut(&mut ServerCtx)) {
        if let Some(host) = self.host.as_mut() {
            host.for_each_ctx(f);
        }
    }

    pub(crate) fn dispatch(
        &mut self,
        server: HostPtr,
        event: Event,
        inner: impl FnOnce(&mut Event),
    ) -> Event {
        self.dispatch_with_gui(server, event, None, inner)
    }

    pub(crate) fn dispatch_no_inner(&mut self, server: HostPtr, event: Event) -> Event {
        if self.is_capture {
            capture(event.clone(), None);
            return event;
        }
        if self.host.is_none() {
            return event;
        }
        let win = PluginWindow::new();
        let out = self.windowed(server, |host| host.dispatch_with_gui(event, None, |_| {}));
        unsafe { win.close(profile_ptr(server)) };
        out
    }

    pub(crate) fn dispatch_unbatched_only(
        &mut self,
        server: HostPtr,
        mut event: Event,
        inner: impl FnOnce(&mut Event),
    ) -> Event {
        if self.is_capture {
            capture(event.clone(), None);
            return event;
        }
        if self.host.is_none() {
            inner(&mut event);
            return event;
        }
        let mut win = PluginWindow::new();
        let out = self.windowed(server, |host| {
            host.dispatch_unbatched_only(event, |e| win.native(|| inner(e)))
        });
        unsafe { win.close(profile_ptr(server)) };
        out
    }

    pub(crate) fn dispatch_no_inner_unbatched_only(&mut self, server: HostPtr, event: Event) -> Event {
        if self.is_capture {
            capture(event.clone(), None);
            return event;
        }
        if self.host.is_none() {
            return event;
        }
        let win = PluginWindow::new();
        let out = self.windowed(server, |host| host.dispatch_unbatched_only(event, |_| {}));
        unsafe { win.close(profile_ptr(server)) };
        out
    }

    pub(crate) fn dispatch_with_gui(
        &mut self,
        server: HostPtr,
        mut event: Event,
        owner: Option<beichen_plugin_host::GuiOwner>,
        inner: impl FnOnce(&mut Event),
    ) -> Event {
        if self.is_capture {
            capture(event.clone(), owner);
            return event;
        }
        if self.host.is_none() {
            inner(&mut event);
            return event;
        }
        let mut win = PluginWindow::new();
        let out = self.windowed(server, |host| {
            host.dispatch_with_gui(event, owner.as_ref(), |e| win.native(|| inner(e)))
        });
        unsafe { win.close(profile_ptr(server)) };
        out
    }

    /// Dispatch one tick's buffered moves and client-tick-end notifications
    /// through `beichenmc:tick-batch@0.1.0` in a single crossing per batched guest.
    pub(crate) fn dispatch_tick_batch(
        &mut self,
        server: HostPtr,
        moves: &[MoveBatchItem],
        tick_ends: &[String],
    ) -> Vec<MoveBatchVerdict> {
        if self.host.is_none() {
            return Vec::new();
        }
        let win = PluginWindow::new();
        let out = self.windowed(server, |host| host.dispatch_tick_batch(moves, tick_ends));
        unsafe { win.close(profile_ptr(server)) };
        out
    }

    /// Invoke optional `beichenmc:hot-restart@0.1.0` `on-hot-save()` hooks
    /// across loaded WASM plugins before quiesce.
    pub(crate) fn save_hot_restart_states(&mut self, server: HostPtr) -> Vec<(String, Vec<u8>)> {
        if self.host.is_none() {
            return Vec::new();
        }
        let win = PluginWindow::new();
        let out = self.windowed(server, |host| host.save_hot_restart_states());
        unsafe { win.close(profile_ptr(server)) };
        out
    }

    /// Invoke optional `beichenmc:hot-restart@0.1.0` `on-hot-restore(state)` hooks
    /// across loaded WASM plugins after `on-enable` and live player adoption.
    pub(crate) fn restore_hot_restart_states(
        &mut self,
        server: HostPtr,
        states: &[(String, Vec<u8>)],
    ) {
        if self.host.is_none() || states.is_empty() {
            return;
        }
        let win = PluginWindow::new();
        self.windowed(server, |host| host.restore_hot_restart_states(states));
        unsafe { win.close(profile_ptr(server)) };
    }

    pub(crate) fn command_to(
        &mut self,
        server: HostPtr,
        plugin: &str,
        sender: &CommandSender,
        label: &str,
        args: &[String],
    ) -> (bool, String) {
        if self.host.is_none() {
            return (false, String::new());
        }
        self.ctxs(|c| {
            if c.plugin.as_ref() == plugin {
                c.state.console_stack.push(Vec::new());
            }
        });
        let win = PluginWindow::new();
        let out = self.windowed(server, |host| {
            host.dispatch_command_to(plugin, sender, label, args)
        });
        unsafe { win.close(profile_ptr(server)) };
        let mut captured = Vec::new();
        self.ctxs(|c| {
            if c.plugin.as_ref() == plugin {
                captured = c.state.console_stack.pop().unwrap_or_default();
            }
        });
        if out {
            (true, captured.join("\n"))
        } else {
            (false, String::new())
        }
    }

    pub(crate) fn tab_complete_to(
        &mut self,
        server: HostPtr,
        plugin: &str,
        sender: &CommandSender,
        label: &str,
        args: &[String],
    ) -> Vec<String> {
        if self.host.is_none() {
            return Vec::new();
        }
        let win = PluginWindow::new();
        let out = self.windowed(server, |host| {
            host.tab_complete_to(plugin, sender, label, args)
        });
        unsafe { win.close(profile_ptr(server)) };
        out
    }

    pub(crate) fn run_due_tasks(&mut self, server: HostPtr) {
        let base = self.listen_base;
        let Some(host) = self.host.as_mut() else {
            return;
        };
        let due = host.take_due_after(beichen_state::profile::elapsed_guest_wall());
        if due.is_empty() {
            host.run_tasks(due);
            let key = (base, host.listen_version());
            if self.published_listen != Some(key) {
                let mask = listen_of(base, Some(host));
                self.cached_listen_mask = mask;
                self.cached_supports_block_physics = host.any_supports_block_physics();
                let portal_ver = host.portal_handler_version();
                if let Some(mut ptr) = server {
                    // SAFETY: `ptr` is the live `&mut dyn HostOps` of the hook that opened this window.
                    let srv = unsafe { ptr.as_mut() };
                    srv.set_listen_mask(mask);
                    if self.published_portal_version != Some(portal_ver) {
                        srv.players_mut().portal_trusted.clear();
                        self.published_portal_version = Some(portal_ver);
                    }
                    self.published_listen = Some(key);
                }
            }
            return;
        }
        let win = PluginWindow::new();
        self.windowed(server, |host| host.run_tasks(due));
        unsafe { win.close(profile_ptr(server)) };
    }

    pub(crate) fn shutdown(&mut self, server: HostPtr) {
        if self.host.is_none() {
            return;
        }
        self.windowed(server, |host| host.shutdown());
        self.ctxs(|c| {
            crate::api::recipes::cleanup_plugin_recipes(&c.plugin, &c.state.recipe_ids);
            if let Some(sink) = c.state.events.take() {
                sink.close();
            }
        });
        self.ctxs(|c| c.state.flush_data());
    }
}

impl Drop for Plugins {
    fn drop(&mut self) {
        self.ctxs(|c| {
            crate::api::recipes::cleanup_plugin_recipes(&c.plugin, &c.state.recipe_ids);
        });
    }
}

impl Plugins {

    pub fn begin_tick(&mut self) {
        self.tick_counter
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self
            .any_data_dirty
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            let mut still_dirty = false;
            self.ctxs(|c| {
                c.state.tick_persistence();
                if c.state.data_dirty
                    || c.state
                        .data_refused
                        .load(std::sync::atomic::Ordering::Relaxed)
                {
                    still_dirty = true;
                }
            });
            if still_dirty {
                self.any_data_dirty
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }
    }

    pub fn replay_join(&mut self, server: &mut dyn HostOps, eid: i32) {
        self.ctxs(|c| api::scoreboard::send_mode_state(server, &c.state, eid));
    }

    pub fn forget_personal_sidebar(&mut self, player: uuid::Uuid) {
        self.ctxs(|c| c.forget_personal_sidebar(player));
    }

    pub fn on_player_quit(&mut self, player: uuid::Uuid) {
        self.ctxs(|c| c.on_player_quit(player));
    }

    /// Execute a runtime WASM plugin administration operation (`/plugin list|load|reload|unload`).
    pub fn admin(
        &mut self,
        server: &mut dyn HostOps,
        op: PluginAdminOp,
    ) -> Result<String, String> {
        if self.is_capture {
            return Err("Cannot manage plugins from inside a plugin callback.".into());
        }
        match op {
            PluginAdminOp::List => {
                let list = self.host.as_ref().map_or_else(Vec::new, |h| h.plugins());
                if list.is_empty() {
                    return Ok("Loaded plugins (0): none".into());
                }
                let mut lines = Vec::with_capacity(list.len() + 1);
                lines.push(format!("Loaded plugins ({}):", list.len()));
                for info in list {
                    let state = if info.enabled { "enabled" } else { "disabled" };
                    let cmds = self
                        .declared
                        .values()
                        .filter(|owner| owner.as_str() == info.name.as_str())
                        .count();
                    lines.push(format!(
                        "- {} [{state}] (calls={}, traps={}, cmds={cmds})",
                        info.name, info.calls, info.traps
                    ));
                }
                Ok(lines.join("\n"))
            }
            PluginAdminOp::Load(raw) => self.admin_load(server, &raw),
            PluginAdminOp::Reload(raw) => self.admin_reload(server, &raw),
            PluginAdminOp::Unload(raw) => self.admin_unload(server, &raw),
        }
    }

    fn admin_load(&mut self, server: &mut dyn HostOps, raw: &str) -> Result<String, String> {
        let stem = validate_plugin_name(raw)?;
        let file = resolve_plugin_file(&self.dir, &stem).ok_or_else(|| {
            format!(
                "No plugin artifact found for '{stem}' in {} (expected {stem}.cwasm or {stem}.wasm)",
                self.dir.display()
            )
        })?;
        let name = file
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| stem.clone());
        let Manifest {
            version,
            commands,
            limits,
            trees,
            replaces,
            literals,
            env_allow,
            subs,
            perm_defaults,
            perm_inheritance,
            command_permissions,
            caps,
        } = load_manifest_full(&file);
        let mut permission_cache = None;
        let has_cmd_perms = !command_permissions.is_empty();
        let recipe_ids = crate::api::recipes::RecipeIds::default();
        let sp = host_ptr(server);
        let loaded = {
            let host = self.ensure_host(limits.fuel_per_call)?;
            // SAFETY: `sp` outlives this synchronous on-enable call.
            let _win = unsafe { ctx::ServerWindowGuard::enter(sp) };
            host.load_file_with_limits(&file, limits, |ctx| {
                ctx.state.recipe_ids = recipe_ids.clone();
                ctx.state.env_allow = env_allow;
                ctx.state.perm_defaults = perm_defaults;
                ctx.state.perm_inheritance = perm_inheritance;
                if has_cmd_perms {
                    permission_cache = Some(ctx.state.perm_cache.clone());
                }
                caps.apply(&mut ctx.state);
            })
        };
        // SAFETY: guest call window closed; no guest context holds `sp`.
        let server = unsafe { sp.unwrap().as_mut() };
        match loaded {
            Ok(()) => {
                let stored = StoredPluginManifest {
                    version,
                    commands,
                    trees,
                    replaces,
                    literals,
                    subs,
                    command_permissions,
                    permission_cache,
                };
                self.manifests.insert(name.clone(), stored);
                self.rebuild_all_commands(server);
                self.sync_listen_mask(server);
                beichen_state::trim_allocator();
                let cmds = self
                    .declared
                    .values()
                    .filter(|owner| owner.as_str() == name.as_str())
                    .count();
                Ok(format!(
                    "Loaded plugin '{name}' from {} ({cmds} command(s)).",
                    file.file_name().unwrap_or_default().to_string_lossy()
                ))
            }
            Err(e) => {
                crate::api::recipes::cleanup_plugin_recipes(&name, &recipe_ids);
                Err(format!("Failed to load plugin '{name}': {e:#}"))
            }
        }
    }

    fn admin_reload(&mut self, server: &mut dyn HostOps, raw: &str) -> Result<String, String> {
        let stem = validate_plugin_name(raw)?;
        let canonical = self
            .host
            .as_ref()
            .and_then(|h| h.canonical_name(&stem))
            .ok_or_else(|| format!("Plugin '{stem}' is not loaded (use /plugin load {stem})."))?;
        let file = resolve_plugin_file(&self.dir, &canonical).ok_or_else(|| {
            format!(
                "No plugin artifact found for '{canonical}' in {} (expected {canonical}.cwasm or {canonical}.wasm)",
                self.dir.display()
            )
        })?;
        let Manifest {
            version,
            commands,
            limits,
            trees,
            replaces,
            literals,
            env_allow,
            subs,
            perm_defaults,
            perm_inheritance,
            command_permissions,
            caps,
        } = load_manifest_full(&file);
        let mut permission_cache = None;
        let has_cmd_perms = !command_permissions.is_empty();
        let recipe_ids = crate::api::recipes::RecipeIds::default();
        let sp = host_ptr(server);
        let reloaded = {
            let host = self.host.as_mut().unwrap();
            // SAFETY: `sp` outlives this synchronous on-disable/on-enable sequence.
            let _win = unsafe { ctx::ServerWindowGuard::enter(sp) };
            host.reload_file_with_limits(
                &canonical,
                &file,
                limits,
                |_ctx| {},
                cleanup_plugin_ctx,
                |ctx| {
                    ctx.state.recipe_ids = recipe_ids.clone();
                    ctx.state.env_allow = env_allow;
                    ctx.state.perm_defaults = perm_defaults;
                    ctx.state.perm_inheritance = perm_inheritance;
                    if has_cmd_perms {
                        permission_cache = Some(ctx.state.perm_cache.clone());
                    }
                    caps.apply(&mut ctx.state);
                },
            )
        };
        // SAFETY: guest call window closed; no guest context holds `sp`.
        let server = unsafe { sp.unwrap().as_mut() };
        match reloaded {
            Ok(()) => {
                let stored = StoredPluginManifest {
                    version,
                    commands,
                    trees,
                    replaces,
                    literals,
                    subs,
                    command_permissions,
                    permission_cache,
                };
                close_plugin_menus(server, &canonical);
                self.manifests.insert(canonical.clone(), stored);
                self.rebuild_all_commands(server);
                self.sync_listen_mask(server);
                beichen_state::trim_allocator();
                let cmds = self
                    .declared
                    .values()
                    .filter(|owner| owner.as_str() == canonical.as_str())
                    .count();
                Ok(format!(
                    "Reloaded plugin '{canonical}' from {} ({cmds} command(s)).",
                    file.file_name().unwrap_or_default().to_string_lossy()
                ))
            }
            Err(e) => {
                let still_loaded = self.host.as_ref().unwrap().is_loaded(&canonical);
                if still_loaded {
                    Err(format!(
                        "Reload aborted for '{canonical}' (live instance kept): {e:#}"
                    ))
                } else {
                    crate::api::recipes::cleanup_plugin_recipes(&canonical, &recipe_ids);
                    self.manifests.remove(&canonical);
                    self.rebuild_all_commands(server);
                    self.sync_listen_mask(server);
                    beichen_state::trim_allocator();
                    Err(format!(
                        "Reload of '{canonical}' failed during on-enable (plugin is now unloaded): {e:#}"
                    ))
                }
            }
        }
    }

    fn admin_unload(&mut self, server: &mut dyn HostOps, raw: &str) -> Result<String, String> {
        let stem = validate_plugin_name(raw)?;
        let canonical = self
            .host
            .as_ref()
            .and_then(|h| h.canonical_name(&stem))
            .ok_or_else(|| format!("Plugin '{stem}' is not loaded."))?;
        let sp = host_ptr(server);
        let res = {
            let host = self.host.as_mut().unwrap();
            // SAFETY: `sp` outlives this synchronous on-disable call.
            let _win = unsafe { ctx::ServerWindowGuard::enter(sp) };
            host.unload_with(&canonical, |_ctx| {}, cleanup_plugin_ctx)
        };
        // SAFETY: guest call window closed; no guest context holds `sp`.
        let server = unsafe { sp.unwrap().as_mut() };
        res.map_err(|e| format!("Failed to unload plugin '{canonical}': {e:#}"))?;
        close_plugin_menus(server, &canonical);
        self.manifests.remove(&canonical);
        self.rebuild_all_commands(server);
        self.sync_listen_mask(server);
        beichen_state::trim_allocator();
        Ok(format!("Unloaded plugin '{canonical}'."))
    }

    fn rebuild_all_commands(&mut self, server: &mut dyn HostOps) {
        server.reset_plugin_commands();
        self.declared.clear();
        for (name, stored) in &self.manifests {
            if self.guest_enabled(name) {
                register_manifest_commands(server, name, stored, &mut self.declared);
            }
        }
        server.set_plugin_commands(self.declared_commands());
        server.broadcast_command_trees();
    }

    fn sync_listen_mask(&mut self, server: &mut dyn HostOps) {
        self.refresh_caches();
        server.players_mut().portal_trusted.clear();
        let Some(host) = self.host.as_ref() else {
            return;
        };
        server.set_listen_mask(self.cached_listen_mask);
        self.published_listen = Some((self.listen_base, host.listen_version()));
        self.published_portal_version = Some(host.portal_handler_version());
    }
}

fn close_plugin_menus(server: &mut dyn HostOps, plugin: &str) {
    let owned: Vec<_> = server.plugin_guis().open_guis.iter()
        .filter(|(_, gui)| gui.plugin.as_ref() == plugin)
        .map(|(&eid, gui)| (eid, gui.container, gui.instance))
        .collect();
    for (eid, container, instance) in owned {
        if server.plugin_guis().get(eid, container).is_some_and(|gui| gui.instance == instance)
            && server.players().players.get(&eid).and_then(|p| p.open_menu.as_ref()).is_some_and(|m| m.id == container)
        {
            server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::CloseOpenMenuForReplace);
        }
    }
}

fn cleanup_plugin_ctx(ctx: &mut ServerCtx) {
    if let Some(sink) = ctx.state.events.take() {
        sink.close();
    }
    ctx.state.flush_data();
    crate::api::recipes::cleanup_plugin_recipes(&ctx.plugin, &ctx.state.recipe_ids);
}

fn register_manifest_commands(
    server: &mut dyn HostOps,
    name: &str,
    stored: &StoredPluginManifest,
    declared: &mut HashMap<String, String>,
) {
    for &(ref cmd, op) in &stored.commands {
        if let Some(owner) = declared.get(cmd) {
            tracing::warn!(
                "plugin {name}: command /{cmd} is already declared by \
                 plugin {owner} — the first plugin keeps it"
            );
            continue;
        }
        let builtin = server.has_command_root(cmd);
        let merge = builtin && stored.replaces.iter().any(|r| r == cmd);
        if builtin && !merge {
            tracing::warn!(
                "plugin {name}: command /{cmd} shadows a builtin — \
                 the builtin wins; remove it from the manifest or set \
                 replaces-builtin = true to merge into it"
            );
            continue;
        }
        let spec = PluginCommandSpec {
            name: cmd.clone(),
            op,
            replaces_builtin: merge,
            tree: stored.trees.get(cmd).cloned().unwrap_or_default(),
            literals: stored.literals.get(cmd).cloned().unwrap_or_default(),
            subs: stored.subs.get(cmd).cloned().unwrap_or_default(),
        };
        server.register_plugin_command(&spec);
        declared.insert(cmd.clone(), name.to_string());
    }
    if let Some(cache) = stored.permission_cache.as_ref() {
        for (path, rule) in &stored.command_permissions {
            let root = &path[0];
            if declared.get(root).map(String::as_str) != Some(name)
                || stored.replaces.contains(root)
                || !server.set_plugin_command_permission(path, rule.clone(), cache.clone())
            {
                tracing::warn!(
                    "plugin {name}: command permission requires a declared, unmerged path: /{}",
                    path.join(" ")
                );
            }
        }
    }
}

/// Validate a user-supplied plugin name, stripping an optional `.cwasm`/`.wasm`
/// suffix and rejecting path traversal or non-filename characters.
fn validate_plugin_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let stem = if lower.ends_with(".cwasm") {
        &trimmed[..trimmed.len() - 6]
    } else if lower.ends_with(".wasm") {
        &trimmed[..trimmed.len() - 5]
    } else {
        trimmed
    };
    if stem.is_empty()
        || stem.starts_with('.')
        || stem.contains("..")
        || stem.contains('/')
        || stem.contains('\\')
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(format!("Invalid plugin name {raw:?}."));
    }
    Ok(stem.to_string())
}

/// Resolve `<stem>.cwasm` (preferred) or `<stem>.wasm` inside `dir`, falling
/// back to a case-insensitive stem match in `dir`.
fn resolve_plugin_file(dir: &Path, stem: &str) -> Option<PathBuf> {
    let cwasm = dir.join(format!("{stem}.cwasm"));
    if cwasm.is_file() {
        return Some(cwasm);
    }
    let wasm = dir.join(format!("{stem}.wasm"));
    if wasm.is_file() {
        return Some(wasm);
    }
    discover_plugin_files(dir).into_iter().find(|p| {
        p.file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case(stem))
    })
}

#[inline]
unsafe fn profile_ptr(server: HostPtr) -> *mut Profile {
    match server {
        None => std::ptr::null_mut(),
        // SAFETY: caller guarantees `ptr` is live and not mutably aliased here.
        Some(mut ptr) => unsafe { ptr.as_mut().tick_profile_mut() as *mut Profile },
    }
}

pub type ManifestArg = PluginManifestArg;
pub type ManifestSub = PluginManifestSub;

fn collect_subs(
    entry: &toml::Table,
    label: &str,
    manifest: &std::path::Path,
    subs: &mut HashMap<String, Vec<ManifestSub>>,
) {
    let Some(raw) = entry.get("sub") else {
        return;
    };
    let Some(entries) = raw.as_array() else {
        tracing::warn!(
            "plugin manifest {}: command {label:?} sub must be an array",
            manifest.display()
        );
        return;
    };
    let root = label.trim().to_lowercase();
    for raw in entries {
        let Some(entry) = raw.as_table() else {
            tracing::warn!(
                "plugin manifest {}: command {label:?} sub entry must be a table",
                manifest.display()
            );
            continue;
        };
        let Some(path) = entry.get("path").and_then(toml::Value::as_str) else {
            tracing::warn!(
                "plugin manifest {}: command {label:?} sub entry has no string path",
                manifest.display()
            );
            continue;
        };
        let path: Vec<String> = path.split_whitespace().map(str::to_string).collect();
        // Accented letters are valid words; separators (`/`, `\`, spaces) are not.
        if path.is_empty()
            || path.iter().any(|word| {
                !word
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
            })
        {
            tracing::warn!(
                "plugin manifest {}: command {label:?} sub entry has an invalid path",
                manifest.display()
            );
            continue;
        }
        let executable = match entry.get("exec") {
            None => true,
            Some(toml::Value::Boolean(value)) => *value,
            Some(_) => {
                tracing::warn!(
                    "plugin manifest {}: command {label:?} sub exec must be a boolean",
                    manifest.display()
                );
                continue;
            }
        };
        if let Some(raw) = entry.get("args") {
            let valid = raw.as_array().is_some_and(|args| {
                args.iter().all(|arg| {
                    arg.as_table().is_some()
                        && arg
                            .get("name")
                            .and_then(toml::Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                        && arg.get("type").and_then(toml::Value::as_str).is_some()
                        && arg.get("exec").is_none_or(|v| v.as_bool().is_some())
                })
            });
            if !valid {
                tracing::warn!(
                    "plugin manifest {}: command {label:?} sub args must be typed argument tables",
                    manifest.display()
                );
                continue;
            }
        }
        let args = parse_manifest_args(entry, label, manifest);
        if entry
            .get("args")
            .and_then(toml::Value::as_array)
            .is_some_and(|raw| raw.len() != args.len())
        {
            tracing::warn!(
                "plugin manifest {}: command {label:?} skipping sub entry with invalid arguments",
                manifest.display()
            );
            continue;
        }
        subs.entry(root.clone()).or_default().push(ManifestSub {
            path,
            executable,
            args,
        });
    }
}

/// Parse a manifest's typed argument list for one command.
///
/// `type` accepts the Brigadier argument names the port already models
/// (`crates/server/src/command/mod.rs` `ArgumentKind`): `word`, `greedy`,
/// `message`, `integer`, `integer_range` (with `min`/`max`), `float_range`
/// (`min`/`max`), `double_range`, `bool`, `player`, `entity` (with `single`/
/// `players_only`), `vec3`, `block_pos`, `rotation`, `item`, `particle`,
/// `gamemode`, `dimension`, `time`, `resource` (with `registry`).
///
/// An unknown `type` is a manifest error: the argument is dropped and the
/// command root warns, rather than silently degrading to `word` (which would
/// send the client a tree it then parses differently from the server).
fn parse_manifest_args(
    entry: &toml::Table,
    label: &str,
    manifest: &std::path::Path,
) -> Vec<ManifestArg> {
    use PluginArgKind as ArgumentKind;
    let Some(arr) = entry.get("args").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, a) in arr.iter().enumerate() {
        let Some(name) = a.get("name").and_then(|n| n.as_str()) else {
            tracing::warn!(
                "plugin manifest {}: command {label:?} arg {i} has no name",
                manifest.display()
            );
            continue;
        };
        let ty = a.get("type").and_then(|t| t.as_str()).unwrap_or("word");
        let int = |k: &str| a.get(k).and_then(|v| v.as_integer()).map(|v| v as i32);
        let flt = |k: &str| a.get(k).and_then(|v| v.as_float()).map(|v| v as f32);
        let boolean = |k: &str| a.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
        let kind = match ty {
            "word" | "string" => ArgumentKind::Word,
            "greedy" | "greedy_string" => ArgumentKind::Greedy,
            "phrase" => ArgumentKind::Phrase,
            "message" => ArgumentKind::Message,
            "integer" | "int" => ArgumentKind::Integer,
            "integer_range" | "int_range" => ArgumentKind::IntegerRange {
                min: int("min"),
                max: int("max"),
            },
            "float_range" | "double_range" | "bounded_float" | "float" => {
                ArgumentKind::FloatBounded {
                    min: flt("min").unwrap_or(f32::MIN),
                    max: flt("max").unwrap_or(f32::MAX),
                }
            }
            "bool" | "boolean" => ArgumentKind::Bool,
            "player" | "players" => ArgumentKind::Player,
            "entity" | "entities" => ArgumentKind::Entity {
                single: boolean("single"),
                players_only: boolean("players_only"),
            },
            "vec3" => ArgumentKind::Vec3,
            "block_pos" | "blockpos" => ArgumentKind::BlockPos,
            "rotation" => ArgumentKind::Rotation,
            "item" | "item_stack" => ArgumentKind::Item,
            "particle" => ArgumentKind::Particle,
            "gamemode" => ArgumentKind::Gamemode,
            "dimension" => ArgumentKind::Dimension,
            "time" => ArgumentKind::Time {
                min: int("min").unwrap_or(0),
            },
            "resource" => {
                let Some(registry) = a.get("registry").and_then(|r| r.as_str()) else {
                    tracing::warn!(
                        "plugin manifest {}: command {label:?} arg {name:?} type resource needs a registry",
                        manifest.display()
                    );
                    continue;
                };
                ArgumentKind::Resource {
                    registry: registry.to_string(),
                }
            }
            other => {
                tracing::warn!(
                    "plugin manifest {}: command {label:?} arg {name:?} has unknown type {other:?}",
                    manifest.display()
                );
                continue;
            }
        };
        out.push(ManifestArg {
            name: name.to_string(),
            kind,
            executable: a.get("exec").and_then(|e| e.as_bool()).unwrap_or(false),
        });
    }
    out
}

#[derive(Default)]
struct Manifest {
    version: Option<String>,
    commands: Vec<(String, u8)>,
    limits: Limits,
    trees: HashMap<String, Vec<ManifestArg>>,
    replaces: Vec<String>,
    literals: HashMap<String, Vec<String>>,
    env_allow: Vec<String>,
    subs: HashMap<String, Vec<ManifestSub>>,
    perm_defaults: HashMap<String, PermDefault>,
    /// Reverse-indexed `[permissions]` children of this plugin — its own
    /// inheritance tree only (other plugins' verdicts never read it).
    perm_inheritance: PermissionInheritance,
    command_permissions: Vec<(Vec<String>, PluginCommandPermRule)>,
    caps: ManifestCaps,
}

/// Fast check used by `spawn_prewarm` to determine whether a plugin manifest sets
/// `[limits] fuel_per_call` without running the full `load_manifest_full` TOML parse twice.
fn manifest_has_fuel(wasm_file: &std::path::Path) -> bool {
    let manifest = wasm_file.with_extension("toml");
    let Ok(text) = std::fs::read_to_string(&manifest) else {
        return false;
    };
    if !text.contains("fuel_per_call") {
        return false;
    }
    let Ok(doc) = text.parse::<toml::Table>() else {
        return false;
    };
    doc.get("limits")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("fuel_per_call"))
        .and_then(|v| v.as_integer())
        .is_some_and(|v| v > 0)
}

fn load_manifest_full(wasm_file: &std::path::Path) -> Manifest {
    let manifest = wasm_file.with_extension("toml");
    let mut trees: std::collections::HashMap<String, Vec<ManifestArg>> =
        std::collections::HashMap::new();
    let mut subs: HashMap<String, Vec<ManifestSub>> = HashMap::new();
    let mut perm_defaults: HashMap<String, PermDefault> = HashMap::new();
    let mut perm_children: HashMap<String, Vec<String>> = HashMap::new();
    let mut names: Vec<(String, u8)> = Vec::new();
    // Roots declared with `replaces-builtin = true` (R92): the plugin's
    // executable form is merged into the builtin root instead of skipped.
    let mut replaces: Vec<String> = Vec::new();
    // `literals = ["leave"]` on a merged root — the words the
    // plugin owns under a builtin root. They take over the builtin literal of
    // the same name (Bukkit's plugin registration owns the whole root; the port
    // keeps the sibling builtin children and lets these win).
    let mut literals: HashMap<String, Vec<String>> = HashMap::new();
    let mut limits = Limits::default();
    let Ok(text) = std::fs::read_to_string(&manifest) else {
        return Manifest::default();
    };
    let Ok(doc) = text.parse::<toml::Table>() else {
        tracing::warn!("plugin manifest {}: invalid TOML", manifest.display());
        return Manifest::default();
    };
    // `replaces-builtin` on one command entry: only a boolean `true` merges
    // the root into the builtin; any other value type warns and is ignored,
    // so a typo cannot silently claim a builtin root.
    let replace = |entry: &toml::Table, label: &str, replaces: &mut Vec<String>| match entry
        .get("replaces-builtin")
    {
        Some(toml::Value::Boolean(true)) => {
            let name = label.trim().to_lowercase();
            if !replaces.iter().any(|r| r == &name) {
                replaces.push(name);
            }
        }
        Some(toml::Value::Boolean(false)) | None => {}
        Some(other) => tracing::warn!(
            "plugin manifest {}: command {label:?} replaces-builtin must be a boolean, got {}",
            manifest.display(),
            other.type_str()
        ),
    };
    // `literals = ["leave", …]` on one command entry — the
    // literal words the plugin owns under that root. A merged root keeps its
    // builtin children; these names are re-pointed at the plugin's handler.
    let collect_literals =
        |entry: &toml::Table, label: &str, out: &mut HashMap<String, Vec<String>>| {
            let Some(arr) = entry.get("literals").and_then(|v| v.as_array()) else {
                return;
            };
            let root = label.trim().to_lowercase();
            let words = out.entry(root).or_default();
            for v in arr {
                let Some(word) = v.as_str() else {
                    tracing::warn!(
                        "plugin manifest {}: command {label:?} literals entry must be a string",
                        manifest.display()
                    );
                    continue;
                };
                let word = word.trim().trim_start_matches('/').to_lowercase();
                if !word.is_empty() && !words.iter().any(|w| w == &word) {
                    words.push(word);
                }
            }
        };
    let mut push = |s: &str, op: u8| {
        let s = s.trim().to_lowercase();
        // A leading `/` is part of the name (`/set`, WorldEdit's `//set`); the body must be a plain name.
        // Letters are Unicode (`café`, `niño`); separators and a second
        // leading `/` stay rejected, as does an empty body.
        let body = s.strip_prefix('/').unwrap_or(&s);
        if !body.is_empty()
            && body
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
        {
            names.push((s, op));
        } else {
            tracing::warn!(
                "plugin manifest {}: bad command name {s:?}",
                manifest.display()
            );
        }
    };
    // commands = ["a", "b"]
    if let Some(arr) = doc.get("commands").and_then(|v| v.as_array()) {
        for v in arr {
            if let Some(s) = v.as_str() {
                push(s, 0);
            }
        }
    }
    // [commands.<name>] replaces-builtin = true / op = N / args = [...]
    if let Some(t) = doc.get("commands").and_then(|v| v.as_table()) {
        for (name, raw) in t {
            let Some(entry) = raw.as_table() else {
                tracing::warn!(
                    "plugin manifest {}: [commands.{name}] must be a table",
                    manifest.display()
                );
                continue;
            };
            replace(entry, name, &mut replaces);
            collect_literals(entry, name, &mut literals);
            collect_subs(entry, name, &manifest, &mut subs);
            let op = manifest_op(raw, name, &manifest);
            let tree = parse_manifest_args(entry, name, &manifest);
            if !tree.is_empty() {
                trees.insert(name.trim().to_lowercase(), tree);
            }
            push(name, op);
        }
    }
    // [[command]] name = "a" op = N / [[commands]] name = "a"
    for key in ["command", "commands"] {
        if let Some(arr) = doc.get(key).and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(s) = v.get("name").and_then(|n| n.as_str()) {
                    let op = manifest_op(v, s, &manifest);
                    if let Some(t) = v.as_table() {
                        replace(t, s, &mut replaces);
                        collect_literals(t, s, &mut literals);
                    }
                    let tree = v
                        .as_table()
                        .map(|t| parse_manifest_args(t, s, &manifest))
                        .unwrap_or_default();
                    if !tree.is_empty() {
                        trees.insert(s.trim().to_lowercase(), tree);
                    }
                    if let Some(t) = v.as_table() {
                        collect_subs(t, s, &manifest, &mut subs);
                    }
                    push(s, op);
                }
            }
        }
    }
    names.sort_by(|a, b| a.0.cmp(&b.0));
    names.dedup_by(|a, b| a.0 == b.0);
    // [limits] memory_mib / fuel_per_call / call_budget_ms
    if let Some(t) = doc.get("limits").and_then(|v| v.as_table()) {
        limits = Limits::from_manifest(
            t.get("memory_mib")
                .and_then(|v| v.as_integer())
                .map(|v| v as u32),
            t.get("fuel_per_call")
                .and_then(|v| v.as_integer())
                .map(|v| v as u64),
            t.get("call_budget_ms")
                .and_then(|v| v.as_integer())
                .map(|v| v as u64),
        );
        limits.defer_periodic_after = t.get("defer_periodic_after_ms")
            .and_then(|v| v.as_integer())
            .filter(|&ms| ms > 0)
            .map(|ms| std::time::Duration::from_millis(ms as u64));
    }
    // `[env] allow = ["NAME", …]` — the environment variable names
    // `server.env-var` answers for this plugin (absent → none allowed).
    // Non-string entries warn and are skipped; a duplicate is kept once.
    let mut env_allow: Vec<String> = Vec::new();
    if let Some(t) = doc.get("env").and_then(|v| v.as_table()) {
        match t.get("allow") {
            Some(toml::Value::Array(arr)) => {
                for v in arr {
                    let Some(name) = v.as_str() else {
                        tracing::warn!(
                            "plugin manifest {}: [env] allow entries must be strings",
                            manifest.display()
                        );
                        continue;
                    };
                    let name = name.trim();
                    if !name.is_empty() && !env_allow.iter().any(|n| n == name) {
                        env_allow.push(name.to_string());
                    }
                }
            }
            Some(other) => tracing::warn!(
                "plugin manifest {}: [env] allow must be a string array, got {}",
                manifest.display(),
                other.type_str()
            ),
            None => {}
        }
    }
    // `[permissions]` — node → default (`"true"` | `"false"` | `"op"`), the
    // verdict `has-permission` applies when LuckPerms and the cache give
    // none. An unknown string warns and is treated as absent. The value may
    // instead be a table `{ default = "...", children = [...] }` (Bukkit
    // `Permission` children): granted parents then satisfy child nodes in
    // this plugin's own checks unless the child is explicitly denied.
    if let Some(t) = doc.get("permissions").and_then(|v| v.as_table()) {
        fn perm_node(value: &toml::Value) -> Option<String> {
            let name = value.as_str()?.trim();
            (!name.is_empty() && !name.contains(char::is_whitespace))
                .then(|| name.to_ascii_lowercase())
        }
        fn perm_default(
            manifest: &std::path::Path,
            node: &str,
            s: &str,
        ) -> Option<PermDefault> {
            match s.trim() {
                "true" => Some(PermDefault::True),
                "false" => Some(PermDefault::False),
                "op" => Some(PermDefault::Op),
                other => {
                    tracing::warn!(
                        "plugin manifest {}: [permissions] {node:?} unknown default \
                         {other:?} (expected \"true\" | \"false\" | \"op\")",
                        manifest.display()
                    );
                    None
                }
            }
        }
        for (node, raw) in t {
            let node_name = node.trim().to_ascii_lowercase();
            match raw {
                toml::Value::String(s) => {
                    if let Some(default) = perm_default(&manifest, node, s) {
                        perm_defaults.insert(node_name, default);
                    }
                }
                toml::Value::Table(entry) => {
                    // An invalid `default` rejects the whole entry (its
                    // children with it), mirroring the string form.
                    let mut rejected = false;
                    if let Some(d) = entry.get("default") {
                        match d.as_str() {
                            Some(s) => match perm_default(&manifest, node, s) {
                                Some(default) => {
                                    perm_defaults.insert(node_name.clone(), default);
                                }
                                None => rejected = true,
                            },
                            None => {
                                tracing::warn!(
                                    "plugin manifest {}: [permissions] {node:?} default must \
                                     be a string, got {}",
                                    manifest.display(),
                                    d.type_str()
                                );
                                rejected = true;
                            }
                        }
                    }
                    if rejected {
                        continue;
                    }
                    if let Some(kids) = entry.get("children") {
                        let Some(arr) = kids.as_array() else {
                            tracing::warn!(
                                "plugin manifest {}: [permissions] {node:?} children must be an array",
                                manifest.display()
                            );
                            continue;
                        };
                        let mut list: Vec<String> = Vec::new();
                        for kid in arr {
                            match perm_node(kid) {
                                Some(k) if k != node_name && !list.contains(&k) => list.push(k),
                                _ => tracing::warn!(
                                    "plugin manifest {}: [permissions] {node:?} invalid or \
                                     duplicate child {kid:?} skipped",
                                    manifest.display()
                                ),
                            }
                        }
                        if !list.is_empty() {
                            perm_children.insert(node_name, list);
                        }
                    }
                }
                other => {
                    tracing::warn!(
                        "plugin manifest {}: [permissions] {node:?} must be a string or \
                         table, got {}",
                        manifest.display(),
                        other.type_str()
                    );
                }
            }
        }
    }
    let perm_inheritance = PermissionInheritance::from_children(&perm_children);
    // `[egress] allow-hosts = ["10.0.0.4", "192.168.1.0/24", "host.example"]`:
    // destinations the private-address egress check re-admits for this plugin
    // (S13). Entries are validated where the worker parses them; a non-string
    // entry warns and is skipped.
    let mut caps = ManifestCaps::default();
    if let Some(value) = doc.get("storage").and_then(|v| v.get("commit-file")) {
        match value.as_str().filter(|s| crate::api::storage::valid_commit_file_path(s)) {
            Some(name) => caps.commit_file = Some(name.to_string()),
            None => tracing::warn!("plugin manifest {}: invalid [storage] commit-file", manifest.display()),
        }
    }
    if let Some(arr) = doc
        .get("egress")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("allow-hosts"))
        .and_then(|v| v.as_array())
    {
        for v in arr {
            match v.as_str() {
                Some(s) if !s.trim().is_empty() => caps.egress_allow.push(s.trim().to_string()),
                _ => tracing::warn!(
                    "plugin manifest {}: [egress] allow-hosts entries must be non-empty strings",
                    manifest.display()
                ),
            }
        }
    }
    // `[egress] allow-udp-bind = ["0.0.0.0:25567", "127.0.0.1:*"]`:
    // UDP bind addresses/ports permitted for `beichenmc:udp@0.1.0` (default refused).
    if let Some(arr) = doc
        .get("egress")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("allow-udp-bind"))
        .and_then(|v| v.as_array())
    {
        for v in arr {
            match v.as_str() {
                Some(s) if !s.trim().is_empty() => caps.udp_allow.push(s.trim().to_string()),
                _ => tracing::warn!(
                    "plugin manifest {}: [egress] allow-udp-bind entries must be non-empty strings",
                    manifest.display()
                ),
            }
        }
    }
    // `[world-nbt] allow = true`: grants `beichenmc:world-nbt@0.1.0` (default refused).
    match doc
        .get("world-nbt")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("allow"))
    {
        Some(toml::Value::Boolean(granted)) => caps.world_nbt = *granted,
        Some(other) => tracing::warn!(
            "plugin manifest {}: [world-nbt] allow must be a boolean, got {}",
            manifest.display(),
            other.type_str()
        ),
        None => {}
    }
    // `[fluid-regions] allow = true`: grants `beichenmc:fluid-regions@0.1.0` (default refused).
    match doc
        .get("fluid-regions")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("allow"))
    {
        Some(toml::Value::Boolean(granted)) => caps.fluid_regions = *granted,
        Some(other) => tracing::warn!(
            "plugin manifest {}: [fluid-regions] allow must be a boolean, got {}",
            manifest.display(),
            other.type_str()
        ),
        None => {}
    }
    // `[server] allow-console-commands = true` (S15): grants
    // `server.run-command-as-console`. Absent or false → the call is refused,
    // so a new guest gets no op-level console access by default.
    match doc
        .get("server")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("allow-console-commands"))
    {
        Some(toml::Value::Boolean(granted)) => caps.console_commands = *granted,
        Some(other) => tracing::warn!(
            "plugin manifest {}: [server] allow-console-commands must be a boolean, got {}",
            manifest.display(),
            other.type_str()
        ),
        None => {}
    }
    // `[db] allow = true` + `connection = "<name>"`: the one database connection `db.query` may use.
    // Absent or `allow = false` refuses every query.
    if let Some(db) = doc.get("db").and_then(|v| v.as_table()) {
        match db.get("allow") {
            Some(toml::Value::Boolean(true)) => match db.get("connection").and_then(|v| v.as_str()) {
                Some(name) if !name.trim().is_empty() => {
                    let name = name.trim();
                    caps.db_connection = Some(name.to_string());
                    caps.db_write_connection = db.get("write-connection")
                        .and_then(toml::Value::as_str)
                        .map(str::trim)
                        .filter(|writer| !writer.is_empty() && *writer != name)
                        .map(str::to_owned);
                }
                _ => tracing::warn!(
                    "plugin manifest {}: [db] allow = true needs connection = \"<name>\"",
                    manifest.display()
                ),
            },
            Some(toml::Value::Boolean(false)) | None => {}
            Some(other) => tracing::warn!(
                "plugin manifest {}: [db] allow must be a boolean, got {}",
                manifest.display(),
                other.type_str()
            ),
        }
    }
    // `[server] allow-permission-snapshots = true`: the plugin may publish permission snapshots through
    // `perms.set-player-perms` (the LuckPerms guest). Absent or false refuses the call.
    match doc.get("server").and_then(|v| v.as_table()).and_then(|t| t.get("allow-permission-snapshots")) {
        Some(toml::Value::Boolean(granted)) => caps.perms_writer = *granted,
        Some(other) => tracing::warn!(
            "plugin manifest {}: [server] allow-permission-snapshots must be a boolean, got {}",
            manifest.display(),
            other.type_str()
        ),
        None => {}
    }
    let command_permissions =
        parse_command_permissions(&doc, &manifest, &perm_defaults, &perm_inheritance);
    let version = doc
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Manifest {
        version,
        commands: names,
        limits,
        trees,
        replaces,
        literals,
        env_allow,
        subs,
        perm_defaults,
        perm_inheritance,
        caps,
        command_permissions,
    }
}

/// Resolve a manifest's command permission nodes once when the guest loads.
fn parse_command_permissions(
    doc: &toml::Table,
    manifest: &std::path::Path,
    defaults: &HashMap<String, PermDefault>,
    inheritance: &PermissionInheritance,
) -> Vec<(Vec<String>, PluginCommandPermRule)> {
    fn node(value: &toml::Value) -> Option<String> {
        let name = value.as_str()?.trim();
        (!name.is_empty() && !name.contains(char::is_whitespace)).then(|| name.to_ascii_lowercase())
    }

    let Some(raw) = doc.get("command-permissions") else { return Vec::new() };
    let Some(table) = raw.as_table() else {
        tracing::warn!("plugin manifest {}: [command-permissions] must be a table", manifest.display());
        return Vec::new();
    };
    let op = match doc.get("command-permission-op") {
        None => 1,
        Some(value) => match value.as_integer() {
            Some(level @ 1..=4) => level as u8,
            _ => {
                tracing::warn!("plugin manifest {}: command-permission-op must be in 1..=4", manifest.display());
                1
            }
        },
    };
    table.iter().filter_map(|(path, value)| {
        let words: Vec<_> = path.split_whitespace().map(str::to_lowercase).collect();
        let rule = match value {
            toml::Value::Array(values) => values.iter().map(node).collect::<Option<Vec<_>>>().map(|nodes| (nodes, None)),
            toml::Value::Table(entry) => entry.get("node").and_then(node).zip(entry.get("parent").and_then(node))
                .map(|(node, parent)| (vec![node], Some(parent))),
            value => node(value).map(|node| (vec![node], None)),
        };
        let Some((nodes, parent)) = rule.filter(|(nodes, _)| !nodes.is_empty() && !words.is_empty()) else {
            tracing::warn!(
                "plugin manifest {}: invalid command permission for {path:?}",
                manifest.display()
            );
            return None;
        };
        let nodes = nodes.into_iter().map(|node| {
            let default = defaults.get(&node).copied();
            (node, default)
        }).collect();
        Some((words, PluginCommandPermRule { nodes, parent, op, inheritance: inheritance.clone() }))
    }).collect()
}

/// What a manifest grants beyond commands and limits (S13/S15).
#[derive(Default)]
struct ManifestCaps {
    commit_file: Option<String>,
    egress_allow: Vec<String>,
    udp_allow: Vec<String>,
    console_commands: bool,
    db_connection: Option<String>,
    db_write_connection: Option<String>,
    perms_writer: bool,
    world_nbt: bool,
    fluid_regions: bool,
}

impl ManifestCaps {
    /// Startup, live load and reload must all install the same storage
    /// ordering and permissions before the guest's first callback.
    fn apply(self, state: &mut ctx::PluginState) {
        state.set_commit_file(self.commit_file);
        state.egress_allow = self.egress_allow;
        state.udp_allow = self.udp_allow;
        state.console_commands = self.console_commands;
        state.db_connection = self.db_connection;
        state.db_write_connection = self.db_write_connection;
        state.perms_writer = self.perms_writer;
        state.world_nbt = self.world_nbt;
        state.fluid_regions = self.fluid_regions;
    }
}

/// The `op` key of one command entry: 0..=4, clamped with a warning.
fn manifest_op(entry: &toml::Value, label: &str, manifest: &std::path::Path) -> u8 {
    match entry.get("op").and_then(|o| o.as_integer()) {
        Some(o) if (0..=4).contains(&o) => o as u8,
        Some(o) => {
            tracing::warn!(
                "plugin manifest {}: command {label:?} op {o} out of range 0..=4",
                manifest.display()
            );
            o.clamp(0, 4) as u8
        }
        None => 0,
    }
}

/// Fetch a bounded (<= 256 KiB) JSON version manifest over HTTPS/HTTP for the update checker.
pub fn fetch_update_manifest(url: &str, timeout_secs: u64) -> Option<String> {
    if !(url.starts_with("https://") || url.starts_with("http://"))
        || url
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
    {
        return None;
    }
    beichen_net::install_default_crypto_provider();
    let resp = minreq::get(url)
        .with_timeout(timeout_secs)
        .with_max_redirects(2)
        .with_header("User-Agent", "BeichenMC-UpdateCheck")
        .send()
        .ok()?;
    if resp.status_code != 200 {
        return None;
    }
    let bytes = resp.as_bytes();
    if bytes.len() > 256 * 1024 {
        return None;
    }
    std::str::from_utf8(bytes).ok().map(str::to_string)
}

/// `CommandSender` for a player command dispatch.
pub fn player_sender(eid: Option<i32>, server: &dyn HostOps) -> CommandSender {
    match eid.and_then(|e| server.players().players.get(&e)) {
        Some(p) => CommandSender {
            kind: SenderKind::Player,
            player: Some(p.identity.uuid.to_string()),
            name: p.identity.name.clone(),
        },
        None => console_sender(),
    }
}

/// `CommandSender` for console/RCON dispatch.
pub fn console_sender() -> CommandSender {
    CommandSender {
        kind: SenderKind::Console,
        player: None,
        name: "CONSOLE".into(),
    }
}

#[cfg(test)]
mod manifest_tests {
    use super::*;

    fn subs(text: &str) -> Vec<ManifestSub> {
        let entry = text.parse::<toml::Table>().unwrap();
        let mut trees = HashMap::new();
        collect_subs(
            &entry,
            "/Arena",
            std::path::Path::new("arena.toml"),
            &mut trees,
        );
        trees.remove("/arena").unwrap_or_default()
    }

    #[test]
    fn literal_paths_keep_execution_and_typed_tail_shapes() {
        let entries = subs(
            r#"
            sub = [
                { path = "lobby spawn" },
                { path = "restore", args = [{ name = "id", type = "word" }] },
                { path = "header", exec = false, args = [{ name = "text", type = "greedy" }] },
                { path = "loot", exec = false, args = [{ name = "table", type = "phrase" }, { name = "rolls", type = "integer_range", min = 1, max = 64 }] },
            ]
        "#,
        );
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].path, ["lobby", "spawn"]);
        assert!(entries[0].executable);
        assert!(entries[0].args.is_empty());
        assert!(entries[1].executable);
        assert!(matches!(entries[1].args[0].kind, PluginArgKind::Word));
        assert!(!entries[2].executable);
        assert!(matches!(entries[2].args[0].kind, PluginArgKind::Greedy));
        assert!(matches!(entries[3].args[0].kind, PluginArgKind::Phrase));
        assert!(matches!(
            entries[3].args[1].kind,
            PluginArgKind::IntegerRange {
                min: Some(1),
                max: Some(64)
            }
        ));
    }

    #[test]
    fn malformed_sub_entries_are_skipped_without_losing_siblings() {
        let entries = subs(
            r#"
            sub = [
                "not a table",
                {},
                { path = "" },
                { path = "bad/path" },
                { path = "bad", exec = "false" },
                { path = "bad", args = "word" },
                { path = "bad", args = [{ type = "word" }] },
                { path = "bad", args = [{ name = "value", type = "unknown" }] },
                { path = "good" },
            ]
        "#,
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, ["good"]);
        assert!(subs("sub = false").is_empty());
        assert!(subs("").is_empty());
    }

    /// `[permissions]` table form: `default` + `children` parse into the
    /// defaults map and this plugin's inheritance tree; string forms stay
    /// put, an invalid default rejects the entry (children included), and
    /// invalid/duplicate/self children are skipped.
    #[test]
    fn permissions_tables_parse_defaults_and_children() {
        let dir = std::env::temp_dir().join(format!("beichen-perm-children-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("probe.wasm"), b"").unwrap();
        std::fs::write(
            dir.join("probe.toml"),
            r#"
            [permissions]
            "example.join" = "true"
            "example.staff" = { default = "op", children = ["example.host", "example.vip"] }
            "example.host" = { default = "op", children = ["example.vip"] }
            "example.bad" = { default = "bogus", children = ["example.host"] }
            "example.weird" = { children = ["example.host", 42, "example.host", "example.weird"] }
            "#,
        )
        .unwrap();
        let manifest = load_manifest_full(&dir.join("probe.wasm"));
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(manifest.perm_defaults.get("example.join"), Some(&PermDefault::True));
        assert_eq!(manifest.perm_defaults.get("example.staff"), Some(&PermDefault::Op));
        assert!(!manifest.perm_defaults.contains_key("example.bad"), "invalid default rejects the entry");
        assert!(!manifest.perm_defaults.contains_key("example.weird"), "no default declared, none recorded");

        let inh = &manifest.perm_inheritance;
        let check = |grants: &[(&str, bool)], node: &str| {
            let explicit = |n: &str| grants.iter().find(|(g, _)| *g == n).map(|(_, v)| *v);
            beichen_state::permissions::permission_verdict_inherited(
                node,
                explicit(node),
                &explicit,
                inh,
                false,
                manifest.perm_defaults.get(node).copied(),
                false,
            )
        };
        assert!(check(&[("example.staff", true)], "example.host"), "staff grant reaches host");
        assert!(check(&[("example.staff", true)], "example.vip"), "staff reaches vip");
        assert!(!check(&[("example.staff", true), ("example.host", false)], "example.host"), "explicit deny outranks inheritance");
        assert!(!check(&[("example.bad", true)], "example.host"), "rejected entry declares no children");
        assert!(check(&[("example.weird", true)], "example.host"), "valid children survive invalid siblings");
        assert!(!check(&[], "example.host"), "no grant, no inheritance");
    }

    /// Accented roots survive manifest parsing in both declaration forms
    /// (`commands = [...]` array and `[[command]]`), lowercased and deduped,
    /// while separators, whitespace and a second leading `/` stay rejected.
    /// An accented `[command-permissions]` path lowercases the same way, so
    /// it still matches the declared root it gates.
    #[test]
    fn accented_command_roots_parse_in_all_manifest_forms() {
        let dir = std::env::temp_dir().join(format!("beichen-accented-roots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("probe.wasm"), b"").unwrap();
        std::fs::write(
            dir.join("probe.toml"),
            r#"
            commands = [
                "mecánicas", "MECÁNICAS", "/créditos", "reglas", "rules",
                "a:b", "a.b_c-d", "ñandú",
                "bad/name", "bad name", "//double", "/", 'bad\name', "bad\tname",
            ]
            [[command]]
            name = "Éxito"
            op = 2
            [permissions]
            "example.see" = "op"
            [command-permissions]
            "MECÁNICAS" = "example.see"
            "#,
        )
        .unwrap();
        let manifest = load_manifest_full(&dir.join("probe.wasm"));
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            manifest.commands,
            vec![
                ("/créditos".to_string(), 0),
                ("a.b_c-d".to_string(), 0),
                ("a:b".to_string(), 0),
                ("mecánicas".to_string(), 0),
                ("reglas".to_string(), 0),
                ("rules".to_string(), 0),
                ("éxito".to_string(), 2),
                ("ñandú".to_string(), 0),
            ]
        );
        assert_eq!(manifest.command_permissions.len(), 1);
        assert_eq!(manifest.command_permissions[0].0, vec!["mecánicas".to_string()]);
        assert_eq!(
            manifest.command_permissions[0].1.nodes,
            vec![("example.see".to_string(), Some(PermDefault::Op))]
        );
    }

    /// Declared-root lookup resolves accented roots in any case — including
    /// a root made only of accented uppercase letters, which an
    /// ASCII-uppercase byte check alone would miss.
    #[test]
    fn declared_lookup_resolves_accented_roots_in_any_case() {
        let mut plugins = Plugins::capture(std::sync::Arc::from(Vec::<EventKind>::new().into_boxed_slice()));
        plugins.declared.insert("mecánicas".to_string(), "guest-a".to_string());
        plugins.declared.insert("áéí".to_string(), "guest-b".to_string());

        assert_eq!(plugins.owner_of("mecánicas"), Some("guest-a"));
        assert_eq!(plugins.owner_of("MECÁNICAS"), Some("guest-a"));
        assert_eq!(plugins.owner_of("Mecánicas"), Some("guest-a"));
        assert_eq!(plugins.owner_of("ÁÉÍ"), Some("guest-b"));
        assert_eq!(plugins.owner_of("mecánica"), None);
        assert!(plugins.is_plugin_command("MECÁNICAS"));
        assert!(plugins.is_plugin_command("ÁÉÍ"));
        assert!(!plugins.is_plugin_command("reglas"));
    }

    /// Accented subcommand path words are kept; separator-bearing words are not.
    #[test]
    fn accented_sub_paths_are_kept_separators_rejected() {
        let entries = subs(
            r#"
            sub = [
                { path = "señal norte" },
                { path = "ruta/ñ" },
            ]
        "#,
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, ["señal", "norte"]);
    }

    #[test]
    fn discover_plugin_files_prefers_cwasm_over_wasm_by_stem() {
        let dir = std::env::temp_dir().join(format!("beichen-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("alpha.wasm"), b"w").unwrap();
        std::fs::write(dir.join("alpha.cwasm"), b"c").unwrap();
        std::fs::write(dir.join("beta.wasm"), b"w").unwrap();
        std::fs::write(dir.join("gamma.cwasm"), b"c").unwrap();
        std::fs::write(dir.join("alpha.toml"), b"").unwrap();
        std::fs::write(dir.join("manifest.txt"), b"").unwrap();

        let files = discover_plugin_files(&dir);
        let names: Vec<String> = files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["alpha.cwasm", "beta.wasm", "gamma.cwasm"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_plugin_name_rejects_traversal_and_strips_extension() {
        assert_eq!(validate_plugin_name("uhc").unwrap(), "uhc");
        assert_eq!(validate_plugin_name("uhc.cwasm").unwrap(), "uhc");
        assert_eq!(validate_plugin_name("my_plugin-v2.wasm").unwrap(), "my_plugin-v2");
        assert_eq!(validate_plugin_name("foo.bar").unwrap(), "foo.bar");

        for bad in [
            "",
            "   ",
            ".cwasm",
            ".wasm",
            ".hidden",
            "..",
            "../uhc",
            "sub/uhc",
            "sub\\uhc",
            "/etc/passwd",
            "a..b",
            "bad name",
        ] {
            assert!(
                validate_plugin_name(bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn resolve_plugin_file_prefers_cwasm_and_matches_case_insensitively() {
        let dir = std::env::temp_dir().join(format!("beichen-resolve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Alpha.wasm"), b"w").unwrap();
        std::fs::write(dir.join("Alpha.cwasm"), b"c").unwrap();
        std::fs::write(dir.join("Beta.wasm"), b"w").unwrap();

        assert_eq!(
            resolve_plugin_file(&dir, "alpha")
                .unwrap()
                .file_name()
                .unwrap(),
            "Alpha.cwasm"
        );
        assert_eq!(
            resolve_plugin_file(&dir, "beta")
                .unwrap()
                .file_name()
                .unwrap(),
            "Beta.wasm"
        );
        assert!(resolve_plugin_file(&dir, "missing").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;
    use beichen_plugin_host::bindings::beichenmc::plugin::events as ev;

    fn tick_end(n: usize) -> Event {
        Event::ClientTickEnd(ev::ClientTickEndEvent { player: format!("p{n}") })
    }

    fn drain() -> Vec<CapturedEvent> {
        PENDING.with_borrow_mut(|q| q.drain(..).collect())
    }

    /// The capture proxy answers for the kinds its window's live host listened to. An event no guest listens to is not
    /// captured, so it cannot take a slot from the events a guest does listen to.
    #[test]
    fn the_capture_proxy_answers_only_for_the_kinds_its_host_listened_to() {
        let proxy = Plugins::capture(std::sync::Arc::from(vec![EventKind::PlayerJoin]));
        assert!(proxy.has_enabled_handler(EventKind::PlayerJoin));
        assert!(!proxy.has_enabled_handler(EventKind::ClientTickEnd));
    }

    /// A guest call whose side effects raise more than 256 listened events (a 50-player scatter, a clear of every
    /// inventory) delivers all of them, in capture order. The queue used to drop the 257th with "256 nested events
    /// already pending".
    #[test]
    fn nested_events_are_all_queued_in_order_past_the_old_256_cap() {
        drain();
        start_window();
        for n in 0..1000 {
            capture(tick_end(n), None);
        }
        let got = drain();
        assert_eq!(got.len(), 1000);
        for (i, (depth, event, _)) in got.iter().enumerate() {
            assert_eq!(*depth, 1);
            assert!(matches!(event, Notification::Event(Event::ClientTickEnd(e)) if e.player == format!("p{i}")));
        }
    }

    /// The nesting depth is still the loop guard: an event captured one step past it is dropped.
    #[test]
    fn events_past_the_nesting_depth_are_dropped() {
        drain();
        DELIVERY_DEPTH.set(MAX_NESTED_DEPTH);
        capture(tick_end(0), None);
        DELIVERY_DEPTH.set(0);
        assert!(drain().is_empty());
    }

    /// A 50-player burst (one event per player, each a single step deeper than the window) is below the budget: every event is
    /// delivered, in capture order, and no limit is hit.
    #[test]
    fn a_fifty_player_burst_is_delivered_whole_and_in_order() {
        drain();
        start_window();
        for n in 0..50 {
            capture(tick_end(n), None);
        }
        let mut seen = Vec::new();
        deliver_pending(|event, _| seen.push(event));
        assert_eq!(seen.len(), 50);
        for (i, event) in seen.iter().enumerate() {
            assert!(matches!(event, Notification::Event(Event::ClientTickEnd(e)) if e.player == format!("p{i}")));
        }
        assert!(!BUDGET_WARNED.get(), "a burst below the budget logs no limit");
    }

    /// A handler that raises 50 events on each delivery (a teleport of 50 players on each teleport) would deliver 50^depth events.
    /// The window's budget stops it at exactly the budget, drops the rest, and logs its WARN once.
    #[test]
    fn an_exponential_fan_out_stops_at_the_window_budget_with_one_warning() {
        drain();
        start_window();
        capture(tick_end(0), None);
        let mut delivered = 0usize;
        deliver_pending(|_, _| {
            delivered += 1;
            for n in 0..50 {
                capture(tick_end(n), None);
            }
        });
        assert_eq!(delivered, NESTED_EVENT_BUDGET, "delivery stops at the budget");
        assert!(BUDGET_WARNED.get(), "the budget WARN is armed for this window");
        assert!(drain().is_empty(), "nothing is left queued");

        // A second flood in the same window is dropped without another WARN: the flag was already set.
        capture(tick_end(0), None);
        assert!(drain().is_empty(), "the window stays over budget");

        // The next outer window starts with a fresh budget.
        start_window();
        capture(tick_end(1), None);
        assert_eq!(drain().len(), 1, "a new window captures again");
    }

    /// The depth-limit WARN is throttled the same way: the first dropped event arms it, the rest of the window does not re-log.
    #[test]
    fn the_depth_limit_warning_is_once_per_window() {
        drain();
        start_window();
        DELIVERY_DEPTH.set(MAX_NESTED_DEPTH);
        capture(tick_end(0), None);
        assert!(DEPTH_WARNED.get(), "the first drop arms the depth WARN");
        capture(tick_end(1), None);
        capture(tick_end(2), None);
        DELIVERY_DEPTH.set(0);
        assert!(drain().is_empty());
    }
}
