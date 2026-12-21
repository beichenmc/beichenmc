//! Opt-in MIT host loader for external native C-ABI runtime addons
//! (`beichen-native-abi`).
//!
//! Loads shared libraries (`.so` / `.dll` / `.dylib`) from
//! `<plugins_dir>/native` (or `[native_plugins] dir = "..."`) ONLY when
//! `server.toml` sets `[native_plugins] enabled = true`.
//!
//! Composes cleanly on top of any existing [`GameHooks`] (including WASM
//! `PluginGame`), so sandboxed WASM plugins and native addons run side-by-side
//! on the same tick thread.

mod dispatch;
mod events;

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::Arc;

use beichen_native_abi::{
    ABI_VERSION, AddonInitConfig, AddonInitFn, AddonVtable, CommandRequest, CommandResponse,
    ENTRYPOINT_SYMBOL, HostHandle, STATUS_OK, TabCompleteRequest, TabCompleteResponse,
    write_to_vec,
};
use beichen_state::hooks::{EventKind as HookKind, EventMask, GameHooks, GameSlot, HostOps};
use libloading::Library;

/// Per-addon persistent host-side bookkeeping (chunk pins, owned recipes, etc.).
#[derive(Default)]
pub(crate) struct AddonHostState {
    pub name: String,
    pub pinned_chunks: std::collections::HashSet<(beichen_state::level::LevelId, mc_data::math::ChunkPos)>,
    pub custom_recipes: Vec<String>,
    pub disabled_vanilla_recipes: std::collections::HashSet<String>,
    pub registered_commands: Vec<String>,
    /// Last per-tick snapshot sent via `OnlinePlayerDeltas` so idle players emit zero updates.
    pub last_tick_states: std::collections::HashMap<i32, beichen_native_abi::PlayerTickDto>,
}

/// Active tick-thread call context passed as `host_ctx` inside [`HostHandle`].
pub(crate) struct ScopedHostCtx {
    pub server: NonNull<dyn HostOps>,
    pub state: *mut AddonHostState,
}

/// One loaded native addon library + its vtable and host state.
pub(crate) struct LoadedAddon {
    pub name: String,
    pub path: PathBuf,
    pub vtable: AddonVtable,
    pub state: Box<AddonHostState>,
    pub enabled: bool,
    /// Cached `vtable.listened_events` mask, refreshed on load / `sync_listen_mask` / `on_tick`
    /// so hot event dispatches never pay a per-event FFI `catch_unwind` call (`FT7`).
    pub cached_mask: u64,
    #[cfg(test)]
    pub(crate) force_panic_next: bool,
    // Kept last so `destroy()` runs before the dynamic library is unmapped.
    _lib: Option<Library>,
}

// SAFETY: `NativePluginGame` lives exclusively on BeichenMC's single tick thread
// (like `PluginGame`), and `Send` is required only to move the boxed `GameHooks`
// into `Server::services.game` during boot before the tick loop starts.
unsafe impl Send for LoadedAddon {}

impl LoadedAddon {
    /// Invoke `f` with a stack-allocated [`ScopedHostCtx`] and [`HostHandle`],
    /// eliminating the per-tick/per-event `Box::new` heap allocation (`FT7`).
    #[inline]
    pub(crate) fn with_host_handle<R>(
        &mut self,
        server: &mut dyn HostOps,
        f: impl FnOnce(HostHandle, &AddonVtable) -> R,
    ) -> R {
        let ptr: NonNull<dyn HostOps + '_> = NonNull::from(server);
        // SAFETY: `ctx` lives on this stack frame for the entire synchronous FFI call
        // and cannot escape `f`.
        let erased: NonNull<dyn HostOps + 'static> = unsafe { std::mem::transmute(ptr) };
        let mut ctx = ScopedHostCtx {
            server: erased,
            state: (&mut *self.state) as *mut AddonHostState,
        };
        let handle = HostHandle {
            ctx: (&mut ctx as *mut ScopedHostCtx).cast::<c_void>(),
            call: dispatch::host_call_trampoline,
        };
        f(handle, &self.vtable)
    }

    #[inline]
    pub(crate) fn listened_native_mask(&self) -> u64 {
        if self.enabled { self.cached_mask } else { 0 }
    }

    /// Re-query `vtable.listened_events` over FFI and update `self.cached_mask`.
    pub(crate) fn refresh_listened_mask(&mut self) -> u64 {
        if !self.enabled {
            self.cached_mask = 0;
            return 0;
        }
        // SAFETY: valid vtable while `self` is alive.
        let mask = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            (self.vtable.listened_events)(self.vtable.addon_ctx)
        })) {
            Ok(mask) => mask,
            Err(_) => {
                tracing::error!("native addon `{}` panicked in listened_events", self.name);
                0
            }
        };
        self.cached_mask = mask;
        mask
    }

    pub(crate) fn owns_command(&self, label: &str) -> bool {
        if !self.enabled {
            return false;
        }
        let mut stack_buf = [0u8; 64];
        let lower_owned;
        let bytes: &[u8] = if label.len() <= stack_buf.len() {
            for (dst, &b) in stack_buf.iter_mut().zip(label.as_bytes()) {
                *dst = b.to_ascii_lowercase();
            }
            &stack_buf[..label.len()]
        } else {
            lower_owned = label.to_ascii_lowercase();
            lower_owned.as_bytes()
        };
        // SAFETY: valid vtable while `self` is alive.
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            (self.vtable.owns_command)(self.vtable.addon_ctx, bytes.as_ptr(), bytes.len())
        })) {
            Ok(v) => v,
            Err(_) => {
                tracing::error!("native addon `{}` panicked in owns_command({label})", self.name);
                false
            }
        }
    }

    pub(crate) fn invoke_command(
        &mut self,
        server: &mut dyn HostOps,
        req: &CommandRequest,
    ) -> CommandResponse {
        if !self.enabled {
            return CommandResponse::default();
        }
        let Ok(payload) = serde_json::to_vec(req) else {
            return CommandResponse::default();
        };
        let mut out = Vec::new();
        #[cfg(test)]
        let force_panic = std::mem::take(&mut self.force_panic_next);
        // SAFETY: synchronous tick-thread callback; stack `ScopedHostCtx` stays alive across call.
        let rc = self.with_host_handle(server, |host, vt| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                #[cfg(test)]
                if force_panic {
                    panic!("simulated addon on_command panic");
                }
                unsafe {
                    (vt.on_command)(
                        vt.addon_ctx,
                        host,
                        payload.as_ptr(),
                        payload.len(),
                        Some(write_to_vec),
                        (&mut out as *mut Vec<u8>).cast::<c_void>(),
                    )
                }
            }))
        });
        let rc = match rc {
            Ok(rc) => rc,
            Err(_) => {
                tracing::error!("native addon `{}` panicked in on_command; disabling addon", self.name);
                self.enabled = false;
                self.cached_mask = 0;
                return CommandResponse::default();
            }
        };
        if rc != STATUS_OK || out.is_empty() {
            return CommandResponse::default();
        }
        serde_json::from_slice(&out).unwrap_or_default()
    }

    pub(crate) fn invoke_tab_complete(
        &mut self,
        server: &mut dyn HostOps,
        req: &TabCompleteRequest,
    ) -> Option<Vec<String>> {
        if !self.enabled {
            return None;
        }
        let payload = serde_json::to_vec(req).ok()?;
        let mut out = Vec::new();
        #[cfg(test)]
        let force_panic = std::mem::take(&mut self.force_panic_next);
        // SAFETY: synchronous tick-thread callback; stack `ScopedHostCtx` stays alive across call.
        let rc = self.with_host_handle(server, |host, vt| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                #[cfg(test)]
                if force_panic {
                    panic!("simulated addon on_tab_complete panic");
                }
                unsafe {
                    (vt.on_tab_complete)(
                        vt.addon_ctx,
                        host,
                        payload.as_ptr(),
                        payload.len(),
                        Some(write_to_vec),
                        (&mut out as *mut Vec<u8>).cast::<c_void>(),
                    )
                }
            }))
        });
        let rc = match rc {
            Ok(rc) => rc,
            Err(_) => {
                tracing::error!("native addon `{}` panicked in on_tab_complete; disabling addon", self.name);
                self.enabled = false;
                self.cached_mask = 0;
                return None;
            }
        };
        if rc != STATUS_OK || out.is_empty() {
            return None;
        }
        serde_json::from_slice::<TabCompleteResponse>(&out)
            .ok()
            .and_then(|r| r.suggestions)
    }

    pub(crate) fn invoke_event_raw(
        &mut self,
        server: &mut dyn HostOps,
        bit: u64,
        payload: &[u8],
    ) -> Option<beichen_native_abi::NativeEventOutcome> {
        if !self.enabled || (self.cached_mask & bit) == 0 {
            return None;
        }
        let mut out = Vec::new();
        let kind = bit.trailing_zeros();
        // SAFETY: synchronous tick-thread callback; stack `ScopedHostCtx` stays alive across call.
        let rc = self.with_host_handle(server, |host, vt| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                (vt.on_event)(
                    vt.addon_ctx,
                    host,
                    kind,
                    payload.as_ptr(),
                    payload.len(),
                    Some(write_to_vec),
                    (&mut out as *mut Vec<u8>).cast::<c_void>(),
                )
            }))
        });
        let rc = match rc {
            Ok(rc) => rc,
            Err(_) => {
                tracing::error!("native addon `{}` panicked in on_event(kind={kind}); disabling addon", self.name);
                self.enabled = false;
                self.cached_mask = 0;
                return None;
            }
        };
        if rc != STATUS_OK || out.is_empty() {
            return None;
        }
        serde_json::from_slice(&out).ok()
    }
}

impl Drop for LoadedAddon {
    fn drop(&mut self) {
        if self.enabled {
            tracing::warn!(
                "native addon `{}` dropped while still enabled (on_shutdown was not called first)",
                self.name
            );
            self.enabled = false;
        }
        for id in std::mem::take(&mut self.state.custom_recipes) {
            beichen_menu::recipes::remove_recipe(&id);
        }
        for id in std::mem::take(&mut self.state.disabled_vanilla_recipes) {
            beichen_menu::recipes::enable_vanilla(&id);
        }
        // SAFETY: `destroy` frees `addon_ctx` before `_lib` drops.
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            (self.vtable.destroy)(self.vtable.addon_ctx)
        }))
        .is_err()
        {
            tracing::error!("native addon `{}` panicked in destroy()", self.name);
        }
    }
}

/// [`GameHooks`] wrapper hosting loaded native addons on top of any inner
/// [`GameHooks`] (such as WASM `PluginGame`).
pub struct NativePluginGame {
    pub(crate) inner: Option<Box<dyn GameHooks>>,
    pub(crate) addons: Vec<LoadedAddon>,
    pub(crate) cached_combined_mask: u64,
    pub(crate) last_published_mask: u64,
    /// Effective native `PlayerPortal` handler identity: indices of addons
    /// that are enabled and whose cached mask carries `nm::PORTAL`. The
    /// aggregate OR mask cannot express a change here (a second listener
    /// behind the already-set bit, or a swap of listeners), yet portal
    /// prefetch trust is earned per handler set — a newly enabled listener
    /// may veto trips the previous set allowed. Rebuilt only when the set
    /// actually changes.
    pub(crate) portal_listeners: Vec<usize>,
    /// Monotonic version bumped on every effective portal-handler change;
    /// never 0 (0 is the server's "nothing published yet" sentinel).
    pub(crate) portal_handler_version: u64,
    /// Version last handed to `HostOps::set_native_portal_handler_version`.
    pub(crate) published_portal_version: u64,
    /// Per-break outcome carried from `on_block_break` to `on_block_break_exp`
    /// and `on_block_drop_item` for the same `(player, pos)`:
    /// `(player, pos, suppress_drops, dropped_xp)`.
    pub(crate) pending_block_break: Option<(i32, mc_data::math::BlockPos, bool, Option<i32>)>,
}

impl NativePluginGame {
    pub(crate) fn new(inner: Option<Box<dyn GameHooks>>, mut addons: Vec<LoadedAddon>) -> Self {
        let mut combined = 0u64;
        for addon in &mut addons {
            combined |= addon.refresh_listened_mask();
        }
        let portal_listeners: Vec<usize> = addons
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                a.enabled && (a.cached_mask & beichen_native_abi::event_mask::PORTAL) != 0
            })
            .map(|(i, _)| i)
            .collect();
        Self {
            inner,
            addons,
            cached_combined_mask: combined,
            last_published_mask: 0,
            portal_listeners,
            portal_handler_version: 1,
            published_portal_version: 0,
            pending_block_break: None,
        }
    }

    /// Re-derive the effective portal-listener set from the cached masks.
    /// Bumps `portal_handler_version` iff the set changed since last time.
    /// Runs on the mask-sync paths (per-tick `sync_listen_mask`, dispatch
    /// recompute after a disable), never on hot event dispatch, which stays
    /// O(1) via `cached_combined_mask`. Comparison is allocation-free in
    /// the unchanged steady state; a changed set rebuilds the Vec once.
    pub(crate) fn refresh_portal_identity(&mut self) {
        // Walk enabled portal listeners in order against the stored set:
        // every current listener must be the next stored entry, and no
        // stored entry may remain unmatched (a removed listener).
        let mut changed = false;
        let mut matched = 0usize;
        for (i, addon) in self.addons.iter().enumerate() {
            let listens = addon.enabled
                && (addon.cached_mask & beichen_native_abi::event_mask::PORTAL) != 0;
            if listens {
                if self.portal_listeners.get(matched) != Some(&i) {
                    changed = true;
                    break;
                }
                matched += 1;
            }
        }
        if !changed && matched != self.portal_listeners.len() {
            changed = true;
        }
        if changed {
            self.portal_listeners = self
                .addons
                .iter()
                .enumerate()
                .filter(|(_, a)| {
                    a.enabled && (a.cached_mask & beichen_native_abi::event_mask::PORTAL) != 0
                })
                .map(|(i, _)| i)
                .collect();
            self.portal_handler_version = match self.portal_handler_version.wrapping_add(1) {
                0 => 1,
                v => v,
            };
        }
    }

    /// Publish the portal-handler version to the host iff it changed since
    /// the last publication — including when the aggregate mask did not.
    /// Steady-state calls (every tick) compare and return.
    pub(crate) fn publish_portal_identity(&mut self, host: &mut dyn HostOps) {
        self.refresh_portal_identity();
        if self.published_portal_version != self.portal_handler_version {
            self.published_portal_version = self.portal_handler_version;
            host.set_native_portal_handler_version(self.portal_handler_version);
        }
    }

    #[inline]
    pub(crate) fn combined_native_mask(&self) -> u64 {
        self.cached_combined_mask
    }

    pub(crate) fn recompute_cached_mask(&mut self) {
        self.cached_combined_mask = self
            .addons
            .iter()
            .fold(0u64, |acc, a| acc | a.listened_native_mask());
        self.refresh_portal_identity();
    }

    pub(crate) fn sync_listen_mask(&mut self, host: &mut dyn HostOps) {
        let mut cur = 0u64;
        for addon in &mut self.addons {
            cur |= addon.refresh_listened_mask();
        }
        self.cached_combined_mask = cur;
        if cur != self.last_published_mask {
            self.last_published_mask = cur;
            host.set_native_listen_mask(native_mask_to_hook_mask(cur));
        }
        // The OR mask above cannot see a portal-listener set change behind
        // an unchanged aggregate; publish the identity version separately
        // (it no-ops when the set is unchanged).
        self.publish_portal_identity(host);
    }
}

/// Discover and load configured native addons if `[native_plugins] enabled = true`.
pub fn install(server: &mut dyn HostOps) {
    let cfg = server.core().config.native_plugins.clone();
    if !cfg.enabled {
        return;
    }
    let plugins_dir = server
        .core()
        .config
        .plugins_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("plugins"));
    let native_dir = cfg.dir.clone().unwrap_or_else(|| plugins_dir.join("native"));
    let files = discover_addon_files(&native_dir, &cfg.addons);
    if files.is_empty() {
        tracing::info!(
            "native plugins enabled, but no addon libraries found in {}",
            native_dir.display()
        );
        return;
    }

    let eula_accepted = is_eula_accepted(&server.core().config.server_root);
    let init_cfg = AddonInitConfig {
        server_root: server.core().config.server_root.display().to_string(),
        plugins_dir: plugins_dir.display().to_string(),
        native_dir: native_dir.display().to_string(),
        world_dir: server.core().config.world_dir.display().to_string(),
        minecraft_version: mc_data::GAME_VERSION.to_string(),
        protocol_version: mc_data::PROTOCOL_VERSION,
        eula_accepted,
    };
    let init_bytes = serde_json::to_vec(&init_cfg).unwrap_or_default();

    let mut loaded = Vec::new();
    for path in files {
        match load_one_addon(server, &path, &init_bytes) {
            Ok(addon) => {
                tracing::info!("native addon loaded: {} ({})", addon.name, path.display());
                loaded.push(addon);
            }
            Err(err) => {
                tracing::error!("native addon failed to load {}: {err:#}", path.display());
            }
        }
    }

    if loaded.is_empty() {
        return;
    }

    let count = loaded.len();
    let prev = server.swap_game_slot(GameSlot::new(None));
    let prev_inner = prev.into_inner();
    let prev_base_mask = prev_inner.as_ref().map_or(EventMask::EMPTY, |g| g.listens());
    let mut wrapped = NativePluginGame::new(prev_inner, loaded);
    let native_bits = wrapped.combined_native_mask();
    wrapped.last_published_mask = native_bits;
    // Baseline the server's portal-handler version before the game slot is
    // replaced, so the first per-tick sync does not re-clear trust that
    // `set_game_hooks` below has already dropped.
    wrapped.publish_portal_identity(server);
    server.set_game_hooks(Box::new(wrapped));
    // Keep inner/WASM and native addon listen masks independent so dynamic
    // guest listener updates never overwrite active native addon bits.
    server.set_listen_mask(prev_base_mask);
    server.set_native_listen_mask(native_mask_to_hook_mask(native_bits));
    server.broadcast_command_trees();
    tracing::info!("native plugins: game mode wrapped (NativePluginGame, {count} loaded)");
}

fn load_one_addon(
    server: &mut dyn HostOps,
    path: &Path,
    init_bytes: &[u8],
) -> anyhow::Result<LoadedAddon> {
    // SAFETY: operator explicitly opted into `[native_plugins] enabled = true`.
    let lib = unsafe { Library::new(path) }
        .map_err(|e| anyhow::anyhow!("dlopen failed: {e}"))?;
    let init_fn: AddonInitFn = unsafe {
        *lib.get::<AddonInitFn>(ENTRYPOINT_SYMBOL)
            .map_err(|e| anyhow::anyhow!("missing symbol beichen_native_addon_init: {e}"))?
    };

    let mut state = Box::new(AddonHostState {
        name: path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "native-addon".to_string()),
        ..Default::default()
    });
    let mut vtable = std::mem::MaybeUninit::<AddonVtable>::zeroed();

    let ptr: NonNull<dyn HostOps + '_> = NonNull::from(&mut *server);
    let erased: NonNull<dyn HostOps + 'static> = unsafe { std::mem::transmute(ptr) };
    let mut scoped = Box::new(ScopedHostCtx {
        server: erased,
        state: (&mut *state) as *mut AddonHostState,
    });
    let host = HostHandle {
        ctx: (&mut *scoped as *mut ScopedHostCtx).cast::<c_void>(),
        call: dispatch::host_call_trampoline,
    };

    let rc = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        init_fn(host, init_bytes.as_ptr(), init_bytes.len(), vtable.as_mut_ptr())
    })) {
        Ok(rc) => rc,
        Err(_) => anyhow::bail!("beichen_native_addon_init panicked"),
    };
    if rc != STATUS_OK {
        anyhow::bail!("beichen_native_addon_init returned error status {rc}");
    }
    let vtable = unsafe { vtable.assume_init() };
    if vtable.abi_version != ABI_VERSION {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            (vtable.destroy)(vtable.addon_ctx)
        }));
        anyhow::bail!(
            "ABI version mismatch: addon={}, host={ABI_VERSION}",
            vtable.abi_version
        );
    }

    let name = if !vtable.name_ptr.is_null() && vtable.name_len > 0 {
        let bytes = unsafe { std::slice::from_raw_parts(vtable.name_ptr, vtable.name_len) };
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        state.name.clone()
    };
    state.name = name.clone();

    // Update scoped handle and invoke `on_enable`.
    drop(scoped);
    let mut addon = LoadedAddon {
        name,
        path: path.to_path_buf(),
        vtable,
        state,
        enabled: false,
        cached_mask: 0,
        #[cfg(test)]
        force_panic_next: false,
        _lib: Some(lib),
    };
    let enable_rc = {
        let res = addon.with_host_handle(server, |host, vt| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                (vt.on_enable)(vt.addon_ctx, host)
            }))
        });
        match res {
            Ok(rc) => rc,
            Err(_) => anyhow::bail!("addon on_enable panicked"),
        }
    };
    if enable_rc != STATUS_OK {
        anyhow::bail!("addon on_enable returned error status {enable_rc}");
    }
    addon.enabled = true;
    addon.refresh_listened_mask();
    Ok(addon)
}

fn is_eula_accepted(server_root: &Path) -> bool {
    if std::env::var("BEICHEN_ACCEPT_EULA")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
    {
        return true;
    }
    let root_eula = server_root.join("eula.txt");
    let candidate = if root_eula.exists() {
        root_eula
    } else {
        PathBuf::from("eula.txt")
    };
    if let Ok(text) = std::fs::read_to_string(&candidate) {
        for raw in text.lines() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if let Some((k, v)) = line.split_once('=')
                && k.trim().eq_ignore_ascii_case("eula")
                && v.trim().eq_ignore_ascii_case("true")
            {
                return true;
            }
        }
    }
    false
}

fn discover_addon_files(dir: &Path, allowlist: &[String]) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let expected_ext = if cfg!(target_os = "windows") {
        "dll"
    } else if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let bare = stem.strip_prefix("lib").unwrap_or(stem);
        if !allowlist.is_empty()
            && !allowlist
                .iter()
                .any(|a| a == file_name || a == stem || a == bare)
        {
            continue;
        }
        if path.extension().and_then(|s| s.to_str()) == Some(expected_ext) {
            out.push(path);
        }
    }
    out.sort();
    out
}

pub(crate) fn native_mask_to_hook_mask(m: u64) -> EventMask {
    use beichen_native_abi::event_mask as nm;
    let mut out = EventMask::EMPTY.with(HookKind::Tick).with(HookKind::Command);
    let pairs: &[(u64, HookKind)] = &[
        (nm::JOIN, HookKind::Join),
        (nm::QUIT, HookKind::Quit),
        (nm::CHAT, HookKind::Chat),
        (nm::COMMAND_PREPROCESS, HookKind::Command),
        (nm::BLOCK_BREAK, HookKind::BlockBreak),
        (nm::BLOCK_BREAK, HookKind::BlockBreakExp),
        (nm::BLOCK_BREAK, HookKind::BlockDropItem),
        (nm::BLOCK_PLACE, HookKind::BlockPlace),
        (nm::BLOCK_DROP_ITEM, HookKind::BlockDropItem),
        (nm::BLOCK_INTERACT, HookKind::BlockInteract),
        (nm::BLOCK_INTERACT, HookKind::BlockLeftClick),
        (nm::EXPLODE, HookKind::Explode),
        (nm::DAMAGE_PLAYER, HookKind::Damage),
        (nm::DAMAGE_PLAYER, HookKind::DamageCtx),
        (nm::DAMAGE_ENTITY, HookKind::EntityDamage),
        (nm::DEATH_PLAYER, HookKind::Death),
        (nm::DEATH_PLAYER, HookKind::DeathCtx),
        (nm::DEATH_MOB, HookKind::EntityDeath),
        (nm::DEATH_MOB, HookKind::MobDeath),
        (nm::RESPAWN, HookKind::Respawn),
        (nm::MOVE, HookKind::MoveAllowed),
        (nm::TELEPORT, HookKind::TeleportAllowed),
        (nm::PORTAL, HookKind::Portal),
        (nm::ENTITY_PORTAL, HookKind::EntityPortal),
        (nm::DIMENSION_CHANGE, HookKind::DimensionChange),
        (nm::GAMEMODE_CHANGE, HookKind::GameModeChange),
        (nm::ITEM_USE, HookKind::ItemUse),
        (nm::ITEM_CONSUME, HookKind::ItemConsume),
        (nm::ITEM_DAMAGE, HookKind::ItemDamage),
        (nm::ITEM_HELD, HookKind::ItemHeld),
        (nm::DROP_ITEM, HookKind::DropItem),
        (nm::PICKUP_ITEM, HookKind::PickupItem),
        (nm::INVENTORY_CLICK, HookKind::InventoryClick),
        (nm::INVENTORY_DRAG, HookKind::InventoryDrag),
        (nm::INVENTORY_CHANGED, HookKind::InventoryChanged),
        (nm::GUI_CLICK, HookKind::GuiClick),
        (nm::CRAFT_ITEM, HookKind::CraftItem),
        (nm::PREPARE_CRAFT, HookKind::PrepareItemCraft),
        (nm::PREPARE_ANVIL, HookKind::PrepareAnvil),
        (nm::ENCHANT_ITEM, HookKind::EnchantItem),
        (nm::FOOD_LEVEL_CHANGE, HookKind::FoodLevelChange),
        (nm::REGAIN_HEALTH, HookKind::RegainHealth),
        (nm::POTION_EFFECT, HookKind::PotionEffect),
        (nm::POTION_SPLASH, HookKind::PotionSplash),
        (nm::PROJECTILE_LAUNCH, HookKind::ProjectileLaunch),
        (nm::PROJECTILE_IMPACT, HookKind::ProjectileImpact),
        (nm::PROJECTILE_IMPACT, HookKind::ProjectileHit),
        (nm::PROJECTILE_IMPACT, HookKind::ProjectileHitBlock),
        (nm::EXPLOSION_PRIME, HookKind::ExplosionPrime),
        (nm::CREATURE_SPAWN, HookKind::CreatureSpawn),
        (nm::ENTITY_REMOVE, HookKind::EntityRemove),
        (nm::ENTITY_INTERACT, HookKind::EntityInteract),
        (nm::VILLAGER_INTERACT, HookKind::VillagerInteract),
        (nm::VILLAGER_ACQUIRE_TRADE, HookKind::VillagerAcquireTrade),
        (nm::TRADE, HookKind::Trade),
        (nm::LEAVES_DECAY, HookKind::LeavesDecay),
        (nm::ITEM_SPAWN, HookKind::ItemSpawn),
        (nm::ADVANCEMENT, HookKind::Advancement),
        (nm::RESOURCE_PACK_STATUS, HookKind::ResourcePackStatus),
        (nm::PLUGIN_MESSAGE, HookKind::PluginMessage),
        (nm::CUSTOM_CLICK, HookKind::CustomClick),
        (nm::SPECTATE_START, HookKind::SpectatorStart),
        (nm::FISH, HookKind::Fish),
        (nm::WEATHER_CHANGE, HookKind::WeatherChange),
        (nm::WORLD_LOAD, HookKind::WorldLoad),
        (nm::SNEAK, HookKind::Sneak),
        (nm::SWING, HookKind::Swing),
        (nm::COMBAT_PACKETS, HookKind::CombatTelemetry),
        (nm::SHIELD_DISARM, HookKind::CombatTelemetry),
        (nm::LOOT_GENERATE, HookKind::Loot),
    ];
    for &(bit, hook) in pairs {
        if (m & bit) != 0 {
            out = out.with(hook);
        }
    }
    out
}

pub(crate) fn addon_gui_owner(addon_name: &str) -> Arc<str> {
    Arc::from(format!("native:{addon_name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use beichen_native_abi::event_mask as nm;
    use beichen_player::PermSnapshot;
    use beichen_state::domains::{DbSlot, EffectQueue, PlayerSet, ServerCore, WorldSet};
    use beichen_state::gui::GuiState;
    use beichen_state::hooks::{
        EnchantPreviewOffer, EventKind, EventMask, GameHooks, GameSlot, HostOps, LootInfo,
        MenuSyncOp, ParticleReq, PassengerOp, PluginCommandPermRule, PluginCommandSpec, ReplayOp,
    };
    use beichen_state::level::LevelId;
    use beichen_state::permissions::PermissionCache;
    use beichen_state::profile::Profile;
    use beichen_state::region_jobs::RegionJobs;
    use beichen_state::schematic_baker::SchematicBaker;
    use beichen_world::stats::StatCategory;
    use bytes::Bytes;
    use mc_data::block::BlockState;
    use mc_data::math::{BlockPos, ChunkPos, Vec3};
    use mc_nbt::Compound;
    use mc_protocol::item::{ItemStack, Slot};
    use mc_protocol::text::Text;
    use mc_rules::effects::MobEffectInstance;
    use std::any::Any;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use uuid::Uuid;

    #[derive(Default)]
    struct DummyHost {
        native_masks: Vec<EventMask>,
        native_portal_versions: Vec<u64>,
    }

    impl HostOps for DummyHost {
        fn core(&self) -> &ServerCore { unimplemented!() }
        fn core_mut(&mut self) -> &mut ServerCore { unimplemented!() }
        fn worlds(&self) -> &WorldSet { unimplemented!() }
        fn worlds_mut(&mut self) -> &mut WorldSet { unimplemented!() }
        fn players(&self) -> &PlayerSet { unimplemented!() }
        fn players_mut(&mut self) -> &mut PlayerSet { unimplemented!() }
        fn effects(&self) -> &EffectQueue { unimplemented!() }
        fn effects_mut(&mut self) -> &mut EffectQueue { unimplemented!() }
        fn state_split_mut(&mut self) -> (&mut ServerCore, &mut WorldSet, &mut PlayerSet, &mut EffectQueue) { unimplemented!() }
        fn db_slot(&self) -> &DbSlot { unimplemented!() }
        fn plugin_guis(&self) -> &GuiState { unimplemented!() }
        fn plugin_guis_mut(&mut self) -> &mut GuiState { unimplemented!() }
        fn region_jobs(&self) -> &RegionJobs { unimplemented!() }
        fn region_jobs_mut(&mut self) -> &mut RegionJobs { unimplemented!() }
        fn submit_region_job(&mut self, _: beichen_state::region_jobs::Job, _: &[ChunkPos]) -> u64 { unimplemented!() }
        fn cancel_region_job(&mut self, _: u64) -> bool { unimplemented!() }
        fn schematic_baker_mut(&mut self) -> &mut SchematicBaker { unimplemented!() }
        fn tick_profile_mut(&mut self) -> &mut Profile { unimplemented!() }
        fn tier2(&self) -> &beichen_state::tier2::Tier2Pool { unimplemented!() }
        fn take_game_slot(&mut self) -> GameSlot { unimplemented!() }
        fn swap_game_slot(&mut self, _: GameSlot) -> GameSlot { unimplemented!() }
        fn take_plugin_prewarm(&mut self) -> Option<beichen_state::hooks::PluginPrewarmHandle> { unimplemented!() }
        fn set_plugin_commands(&mut self, _: Vec<String>) { unimplemented!() }
        fn set_listen_mask(&mut self, _: EventMask) {}
        fn set_native_listen_mask(&mut self, mask: EventMask) {
            self.native_masks.push(mask);
        }
        fn set_native_portal_handler_version(&mut self, version: u64) {
            self.native_portal_versions.push(version);
        }
        fn set_game_hooks(&mut self, _: Box<dyn GameHooks>) { unimplemented!() }
        fn run_command(&mut self, _: Option<i32>, _: &str) -> String { unimplemented!() }
        fn run_command_as(&mut self, _: Option<i32>, _: &str, _: &str, _: u8) -> String { unimplemented!() }
        fn request_stop(&mut self) { unimplemented!() }
        fn has_command_root(&self, _: &str) -> bool { unimplemented!() }
        fn command_root_names(&self) -> Vec<String> { unimplemented!() }
        fn register_plugin_command(&mut self, _: &PluginCommandSpec) { unimplemented!() }
        fn reset_plugin_commands(&mut self) { unimplemented!() }
        fn broadcast_command_trees(&self) { unimplemented!() }
        fn set_plugin_command_permission(&mut self, _: &[String], _: PluginCommandPermRule, _: PermissionCache) -> bool { unimplemented!() }
        fn set_command_hidden(&mut self, _: i32, _: &[String], _: bool) { unimplemented!() }
        fn set_player_perms(&mut self, _: Uuid, _: Option<PermSnapshot>) -> bool { unimplemented!() }
        fn send_permission_level(&mut self, _: i32) { unimplemented!() }
        fn give_item(&mut self, _: i32, _: &str, _: i32) -> anyhow::Result<()> { unimplemented!() }
        fn set_gamemode(&mut self, _: i32, _: i32) { unimplemented!() }
        fn teleport_player(&mut self, _: i32, _: LevelId, _: Vec3, _: f32, _: f32) { unimplemented!() }
        fn hurt_player_generic(&mut self, _: i32, _: f32) { unimplemented!() }
        fn kill_player_generic(&mut self, _: i32) { unimplemented!() }
        fn respawn_killed_player(&mut self, _: i32) -> bool { unimplemented!() }
        fn clear_player_effects(&mut self, _: i32) { unimplemented!() }
        fn apply_player_effect(&mut self, _: i32, _: MobEffectInstance) { unimplemented!() }
        fn remove_player_effect(&mut self, _: i32, _: u16) -> bool { unimplemented!() }
        fn drop_player_item(&mut self, _: i32, _: ItemStack) { unimplemented!() }
        fn add_item_cooldown(&mut self, _: i32, _: String, _: i32) { unimplemented!() }
        fn award_stat(&mut self, _: i32, _: StatCategory, _: &str, _: i32) { unimplemented!() }
        fn swing_main_hand(&mut self, _: i32) { unimplemented!() }
        fn detect_chat_rate_spam(&mut self, _: i32) { unimplemented!() }
        fn menu_sync(&mut self, _: i32, _: MenuSyncOp) { unimplemented!() }
        fn set_hidden_by_default(&mut self, _: Uuid, _: bool) { unimplemented!() }
        fn set_tab_hidden(&mut self, _: i32, _: i32, _: bool) -> bool { unimplemented!() }
        fn set_tablist_name(&mut self, _: i32, _: Option<&Text>) { unimplemented!() }
        fn refresh_status(&self) { unimplemented!() }
        fn play_threshold(&self) -> Option<usize> { unimplemented!() }
        fn reeval_entity_viewers(&mut self, _: i32, _: Option<usize>) { unimplemented!() }
        fn waypoint_hide_changed(&mut self, _: i32) { unimplemented!() }
        fn send_entity_packet_to_trackers(&self, _: i32, _: i32, _: Bytes, _: bool) { unimplemented!() }
        fn spawn_entity(&mut self, _: LevelId, _: beichen_player::entity::store::EntData, _: Vec3, _: Vec3, _: f32, _: f32, _: Option<i32>) -> i32 { unimplemented!() }
        fn spawn_entity_reserved(&mut self, _: LevelId, _: i32, _: beichen_player::entity::store::EntData, _: Vec3, _: Vec3, _: f32, _: f32, _: Option<i32>) -> i32 { unimplemented!() }
        fn spawn_item_ctor(&mut self, _: LevelId, _: Vec3, _: i32, _: ItemStack) -> Option<i32> { unimplemented!() }
        fn spawn_item_entity_at(&mut self, _: LevelId, _: BlockPos, _: ItemStack) { unimplemented!() }
        fn spawn_experience_orb(&mut self, _: LevelId, _: Vec3, _: i32) -> i32 { unimplemented!() }
        fn explode_at(&mut self, _: LevelId, _: Vec3, _: f32, _: &str, _: mc_rules::explosion::BlockInteraction) { unimplemented!() }
        fn summon_mob_with_reason(&mut self, _: LevelId, _: &str, _: Vec3, _: &str) -> Option<i32> { unimplemented!() }
        fn spawn_dragon_at(&mut self, _: LevelId, _: Vec3, _: bool, _: f32) -> Option<i32> { unimplemented!() }
        fn summon_entity_from_nbt(&mut self, _: LevelId, _: &str, _: Vec3, _: &Compound) -> Result<i32, String> { unimplemented!() }
        fn load_nbt_into_entity(&mut self, _: i32, _: &Compound) -> bool { unimplemented!() }
        fn remove_entity(&mut self, _: i32) { unimplemented!() }
        fn remove_entity_with_cause(&mut self, _: i32, _: beichen_player::entity::store::RemovalCause) { unimplemented!() }
        fn mark_entity_removed(&mut self, _: i32, _: beichen_player::entity::store::RemovalCause) { unimplemented!() }
        fn move_entity_across(&mut self, _: i32, _: LevelId, _: LevelId, _: Vec3, _: Vec3, _: Option<(f32, f32)>, _: bool, _: Option<BlockPos>, _: bool) -> bool { unimplemented!() }
        fn passenger_op(&mut self, _: PassengerOp) -> bool { unimplemented!() }
        fn vehicle_of(&self, _: i32) -> Option<i32> { unimplemented!() }
        fn set_mob_target_player(&mut self, _: i32, _: Option<i32>) -> bool { unimplemented!() }
        fn mob_nav_move_to(&mut self, _: i32, _: i32, _: f64) -> bool { unimplemented!() }
        fn sync_mob_attributes(&mut self, _: i32) { unimplemented!() }
        fn instantiate_entity_chunk(&mut self, _: LevelId, _: ChunkPos, _: Vec<Compound>) -> usize { unimplemented!() }
        fn roll_loot_table_for(&mut self, _: &str, _: [f64; 3], _: Uuid) -> Option<Vec<ItemStack>> { unimplemented!() }
        fn eval_loot_table(&mut self, _: &str, _: Option<i32>, _: Option<&ItemStack>, _: bool, _: Option<[f64; 3]>) -> Vec<ItemStack> { unimplemented!() }
        fn set_block(&mut self, _: LevelId, _: BlockPos, _: BlockState, _: u32) -> Option<BlockState> { unimplemented!() }
        fn add_level_typed(&mut self, _: &str, _: &str, _: Option<beichen_world::chunkgen::GenerateSpec>) -> Option<LevelId> { unimplemented!() }
        fn remove_level(&mut self, _: LevelId) -> bool { unimplemented!() }
        fn cross_level_flush(&mut self) { unimplemented!() }
        fn queue_block_update(&mut self, _: LevelId, _: BlockPos) { unimplemented!() }
        fn update_neighbours_on_block_set(&mut self, _: LevelId, _: BlockPos, _: BlockState) { unimplemented!() }
        fn ack_block_changes_up_to(&mut self, _: i32, _: i32) { unimplemented!() }
        fn forget_replaced_container_counters(&mut self, _: LevelId) { unimplemented!() }
        fn sync_border_collision(&mut self, _: LevelId) { unimplemented!() }
        fn broadcast_level_event(&mut self, _: LevelId, _: i32, _: BlockPos, _: i32) { unimplemented!() }
        fn break_block_collect_drops(&mut self, _: LevelId, _: BlockPos, _: Option<&ItemStack>) -> Option<Vec<ItemStack>> { unimplemented!() }
        fn break_block_naturally(&mut self, _: LevelId, _: BlockPos, _: Option<&ItemStack>) -> bool { unimplemented!() }
        fn try_light_portal(&mut self, _: LevelId, _: BlockPos) -> bool { unimplemented!() }
        fn chiseled_shelf_set(&mut self, _: LevelId, _: BlockPos, _: usize, _: ItemStack) -> bool { unimplemented!() }
        fn send_particles(&self, _: ParticleReq<'_>) { unimplemented!() }
        fn replay_op(&mut self, _: ReplayOp<'_>) -> bool { unimplemented!() }
        fn add_level(&mut self, _: &str, _: Option<beichen_world::chunkgen::GenerateSpec>) -> Option<LevelId> { unimplemented!() }
        fn resend_chunks_to_viewers(&mut self, _: LevelId, _: &[ChunkPos]) { unimplemented!() }
        fn poll_bake_schematic(&mut self, _: u64) -> Result<Option<u64>, String> { unimplemented!() }
        fn team_inventory_sync(&mut self, _: i32, _: bool) { unimplemented!() }
        fn as_any(&self) -> &dyn Any { self }
        fn as_any_mut(&mut self) -> &mut dyn Any { self }
    }

    struct RecordingHooks {
        gui_click_applied: Arc<AtomicUsize>,
        inventory_changed: Arc<AtomicUsize>,
        ender_chest_changed: Arc<AtomicUsize>,
        container_open: Arc<AtomicUsize>,
        block_break_exp: Arc<AtomicUsize>,
        pvp_hit: Arc<AtomicUsize>,
        slot_change: Arc<AtomicUsize>,
        pickup_arrow: Arc<AtomicUsize>,
        loot: Arc<AtomicUsize>,
        hot_save: Arc<AtomicUsize>,
        hot_restore: Arc<AtomicUsize>,
        enchant_offers: Arc<AtomicUsize>,
        lunge_cooldown: Arc<AtomicUsize>,
        tick_host_agg: Arc<AtomicUsize>,
    }

    impl GameHooks for RecordingHooks {
        fn listens(&self) -> EventMask {
            EventMask::EMPTY
                .with(EventKind::GuiClickApplied)
                .with(EventKind::InventoryChanged)
                .with(EventKind::EnderChestChanged)
                .with(EventKind::ContainerOpen)
        }
        fn on_gui_click_applied(&mut self, _: &mut dyn HostOps, _: i32) {
            self.gui_click_applied.fetch_add(1, Ordering::Relaxed);
        }
        fn on_inventory_changed(&mut self, _: &mut dyn HostOps, _: i32, _: &[(usize, Slot, Slot)]) {
            self.inventory_changed.fetch_add(1, Ordering::Relaxed);
        }
        fn on_ender_chest_changed(&mut self, _: &mut dyn HostOps, _: i32, _: &[(usize, Slot, Slot)]) {
            self.ender_chest_changed.fetch_add(1, Ordering::Relaxed);
        }
        fn on_container_open(
            &mut self,
            _: &mut dyn HostOps,
            _: i32,
            _: LevelId,
            _: BlockPos,
            _: &str,
            viewers: &mut Vec<i32>,
            silent: &mut bool,
        ) {
            self.container_open.fetch_add(1, Ordering::Relaxed);
            viewers.clear();
            *silent = true;
        }
        fn on_block_break_exp(&mut self, _: &mut dyn HostOps, _: i32, _: BlockPos, _: BlockState) -> Option<i32> {
            self.block_break_exp.fetch_add(1, Ordering::Relaxed);
            Some(7)
        }
        fn on_pvp_hit(&mut self, _: &mut dyn HostOps, _: i32, _: i32) {
            self.pvp_hit.fetch_add(1, Ordering::Relaxed);
        }
        fn on_slot_change(&mut self, _: &mut dyn HostOps, _: i32, _: i32, _: i32) {
            self.slot_change.fetch_add(1, Ordering::Relaxed);
        }
        fn on_pickup_arrow(&mut self, _: &mut dyn HostOps, _: i32, _: i32) -> bool {
            self.pickup_arrow.fetch_add(1, Ordering::Relaxed);
            false
        }
        fn on_loot(&mut self, _: beichen_state::hooks::LootInfo<'_>) {
            self.loot.fetch_add(1, Ordering::Relaxed);
        }
        fn on_hot_save(&mut self, _: &mut dyn HostOps) -> Vec<(String, Vec<u8>)> {
            self.hot_save.fetch_add(1, Ordering::Relaxed);
            vec![("demo".to_string(), vec![1, 2, 3])]
        }
        fn on_hot_restore(&mut self, _: &mut dyn HostOps, states: &[(String, Vec<u8>)]) {
            assert_eq!(states, &[("demo".to_string(), vec![4, 5])]);
            self.hot_restore.fetch_add(1, Ordering::Relaxed);
        }
        fn on_enchant_offers(
            &mut self,
            _: &mut dyn HostOps,
            offers: &[EnchantPreviewOffer],
        ) -> Vec<bool> {
            assert_eq!(offers.len(), 2);
            self.enchant_offers.fetch_add(1, Ordering::Relaxed);
            vec![true, false]
        }
        fn on_lunge_cooldown(&mut self, _: &mut dyn HostOps, player: i32, level: i32) -> i32 {
            assert_eq!((player, level), (10, 3));
            self.lunge_cooldown.fetch_add(1, Ordering::Relaxed);
            42
        }
        fn tick_host_agg(&self) -> (u64, u64) {
            self.tick_host_agg.fetch_add(1, Ordering::Relaxed);
            (1234, 7)
        }
        fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
            Some(self)
        }
    }

    #[test]
    fn native_plugin_game_forwards_inventory_and_gui_hooks_to_inner() {
        let gui_click_applied = Arc::new(AtomicUsize::new(0));
        let inventory_changed = Arc::new(AtomicUsize::new(0));
        let ender_chest_changed = Arc::new(AtomicUsize::new(0));
        let container_open = Arc::new(AtomicUsize::new(0));
        let block_break_exp = Arc::new(AtomicUsize::new(0));
        let pvp_hit = Arc::new(AtomicUsize::new(0));
        let slot_change = Arc::new(AtomicUsize::new(0));
        let pickup_arrow = Arc::new(AtomicUsize::new(0));
        let loot = Arc::new(AtomicUsize::new(0));
        let hot_save = Arc::new(AtomicUsize::new(0));
        let hot_restore = Arc::new(AtomicUsize::new(0));
        let enchant_offers = Arc::new(AtomicUsize::new(0));
        let lunge_cooldown = Arc::new(AtomicUsize::new(0));
        let tick_host_agg = Arc::new(AtomicUsize::new(0));

        let inner = RecordingHooks {
            gui_click_applied: gui_click_applied.clone(),
            inventory_changed: inventory_changed.clone(),
            ender_chest_changed: ender_chest_changed.clone(),
            container_open: container_open.clone(),
            block_break_exp: block_break_exp.clone(),
            pvp_hit: pvp_hit.clone(),
            slot_change: slot_change.clone(),
            pickup_arrow: pickup_arrow.clone(),
            loot: loot.clone(),
            hot_save: hot_save.clone(),
            hot_restore: hot_restore.clone(),
            enchant_offers: enchant_offers.clone(),
            lunge_cooldown: lunge_cooldown.clone(),
            tick_host_agg: tick_host_agg.clone(),
        };
        let mut game = NativePluginGame::new(Some(Box::new(inner)), Vec::new());
        let mut host = DummyHost::default();

        assert!(game.listens().has(EventKind::GuiClickApplied));
        assert!(game.listens().has(EventKind::InventoryChanged));
        assert!(game.listens().has(EventKind::EnderChestChanged));
        assert!(game.as_any_mut().is_some());

        game.on_gui_click_applied(&mut host, 10);
        game.on_inventory_changed(&mut host, 10, &[(36, Slot(None), Slot(None))]);
        game.on_ender_chest_changed(&mut host, 10, &[(0, Slot(None), Slot(None))]);
        let mut viewers = vec![1, 2];
        let mut silent = false;
        game.on_container_open(
            &mut host,
            10,
            LevelId::OVERWORLD,
            BlockPos::new(0, 64, 0),
            "minecraft:chest",
            &mut viewers,
            &mut silent,
        );
        assert!(viewers.is_empty());
        assert!(silent);
        assert_eq!(
            game.on_block_break_exp(&mut host, 10, BlockPos::new(1, 2, 3), BlockState::AIR),
            Some(7)
        );
        game.on_pvp_hit(&mut host, 10, 11);
        game.on_slot_change(&mut host, 10, 0, 1);
        assert!(!game.on_pickup_arrow(&mut host, 10, 99));
        let mut drops = Vec::new();
        game.on_loot(LootInfo {
            table: "minecraft:blocks/iron_ore",
            killer: Some(10),
            tool: None,
            killed_by_lightning: false,
            victim_is_baby: false,
            drops: &mut drops,
        });
        assert_eq!(game.on_hot_save(&mut host), vec![("demo".to_string(), vec![1, 2, 3])]);
        game.on_hot_restore(&mut host, &[("demo".to_string(), vec![4, 5])]);
        let offers = [
            EnchantPreviewOffer {
                shelves: 5,
                hint: "minecraft:sharpness".to_string(),
            },
            EnchantPreviewOffer {
                shelves: 15,
                hint: String::new(),
            },
        ];
        assert_eq!(game.on_enchant_offers(&mut host, &offers), vec![true, false]);
        assert_eq!(game.on_lunge_cooldown(&mut host, 10, 3), 42);
        assert_eq!(game.tick_host_agg(), (1234, 7));

        assert_eq!(gui_click_applied.load(Ordering::Relaxed), 1);
        assert_eq!(inventory_changed.load(Ordering::Relaxed), 1);
        assert_eq!(ender_chest_changed.load(Ordering::Relaxed), 1);
        assert_eq!(container_open.load(Ordering::Relaxed), 1);
        assert_eq!(block_break_exp.load(Ordering::Relaxed), 1);
        assert_eq!(pvp_hit.load(Ordering::Relaxed), 1);
        assert_eq!(slot_change.load(Ordering::Relaxed), 1);
        assert_eq!(pickup_arrow.load(Ordering::Relaxed), 1);
        assert_eq!(loot.load(Ordering::Relaxed), 1);
        assert_eq!(hot_save.load(Ordering::Relaxed), 1);
        assert_eq!(hot_restore.load(Ordering::Relaxed), 1);
        assert_eq!(enchant_offers.load(Ordering::Relaxed), 1);
        assert_eq!(lunge_cooldown.load(Ordering::Relaxed), 1);
        assert_eq!(tick_host_agg.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn mask_and_dispatch_normalizers_cover_break_gamerule_dim_and_pose() {
        let mask = native_mask_to_hook_mask(nm::BLOCK_BREAK | nm::BLOCK_PLACE | nm::SNEAK);
        assert!(mask.has(HookKind::BlockBreak));
        assert!(mask.has(HookKind::BlockBreakExp));
        assert!(mask.has(HookKind::BlockDropItem));
        assert!(mask.has(HookKind::BlockPlace));
        assert!(mask.has(HookKind::Sneak));

        assert_eq!(dispatch::canonical_gamerule_name("pvp"), "pvp");
        assert_eq!(dispatch::canonical_gamerule_name("minecraft:pvp"), "pvp");
        assert_eq!(dispatch::canonical_gamerule_name("doDaylightCycle"), "advance_time");
        assert_eq!(dispatch::canonical_gamerule_name("keepInventory"), "keep_inventory");
        assert_eq!(
            dispatch::canonical_gamerule_name("naturalRegeneration"),
            "natural_health_regeneration"
        );

        assert_eq!(dispatch::normalize_dimension_type("the_end"), "minecraft:the_end");
        assert_eq!(dispatch::normalize_dimension_type("end"), "minecraft:the_end");
        assert_eq!(dispatch::normalize_dimension_type("normal"), "minecraft:overworld");
        assert_eq!(dispatch::normalize_dimension_type("nether"), "minecraft:the_nether");
        assert_eq!(dispatch::dimension_type_name(0), "minecraft:overworld");
        assert_eq!(dispatch::dimension_type_name(2), "minecraft:the_end");
        assert_eq!(dispatch::dimension_type_name(3), "minecraft:the_nether");

        assert_eq!(dispatch::parse_pose_id("SWIMMING"), Some(3));
        assert_eq!(dispatch::parse_pose_id("sneaking"), Some(5));
        assert_eq!(dispatch::parse_pose_id("dying"), Some(7));
        assert_eq!(dispatch::parse_pose_id("sitting"), Some(10));

        assert!(native_mask_to_hook_mask(nm::INVENTORY_CHANGED).has(HookKind::InventoryChanged));
    }

    extern "C" fn noop_enable(_: *mut c_void, _: HostHandle) -> i32 { STATUS_OK }
    extern "C" fn noop_disable(_: *mut c_void, _: HostHandle) {}
    extern "C" fn noop_tick(_: *mut c_void, _: HostHandle, _: u64) {}
    extern "C" fn all_events_mask(_: *mut c_void) -> u64 { nm::ALL }
    extern "C" fn portal_chat_mask(_: *mut c_void) -> u64 { nm::PORTAL | nm::CHAT }
    extern "C" fn chat_only_mask(_: *mut c_void) -> u64 { nm::CHAT }
    extern "C" fn chat_join_mask(_: *mut c_void) -> u64 { nm::CHAT | nm::JOIN }

    fn addon_with_mask(
        name: &'static str,
        mask: unsafe extern "C" fn(*mut c_void) -> u64,
    ) -> LoadedAddon {
        let mut addon = synthetic_addon(name, cancel_loot_event);
        addon.vtable.listened_events = mask;
        addon
    }
    extern "C" fn noop_owns(_: *mut c_void, _: *const u8, _: usize) -> bool { false }
    extern "C" fn noop_cmd(
        _: *mut c_void,
        _: HostHandle,
        _: *const u8,
        _: usize,
        _: Option<beichen_native_abi::WriteBytesFn>,
        _: *mut c_void,
    ) -> i32 {
        STATUS_OK
    }
    extern "C" fn noop_destroy(_: *mut c_void) {}

    extern "C" fn failing_event(
        _: *mut c_void,
        host: HostHandle,
        _: u32,
        _: *const u8,
        _: usize,
        _: Option<beichen_native_abi::WriteBytesFn>,
        _: *mut c_void,
    ) -> i32 {
        // Trigger a host-side panic inside `host_call_trampoline` (DummyHost::players is unimplemented!())
        // and confirm the C-ABI boundary catches it and returns STATUS_ERR instead of aborting.
        let req = [0u8; 8];
        let rc = unsafe {
            (host.call)(
                host.ctx,
                beichen_native_abi::HOST_OP_SEND_RAW_PACKET_BIN,
                req.as_ptr(),
                req.len(),
                None,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, beichen_native_abi::STATUS_ERR);
        beichen_native_abi::STATUS_ERR
    }

    extern "C" fn cancel_loot_event(
        _: *mut c_void,
        _: HostHandle,
        _: u32,
        _: *const u8,
        _: usize,
        write_out: Option<beichen_native_abi::WriteBytesFn>,
        write_ctx: *mut c_void,
    ) -> i32 {
        let out = beichen_native_abi::NativeEventOutcome {
            cancelled: true,
            ..Default::default()
        };
        if let (Some(w), Ok(bytes)) = (write_out, serde_json::to_vec(&out)) {
            unsafe { w(write_ctx, bytes.as_ptr(), bytes.len()) };
        }
        STATUS_OK
    }

    fn synthetic_addon(
        name: &'static str,
        on_event: unsafe extern "C" fn(
            *mut c_void,
            HostHandle,
            u32,
            *const u8,
            usize,
            Option<beichen_native_abi::WriteBytesFn>,
            *mut c_void,
        ) -> i32,
    ) -> LoadedAddon {
        LoadedAddon {
            name: name.to_string(),
            path: PathBuf::from(format!("{name}.synthetic")),
            vtable: AddonVtable {
                abi_version: ABI_VERSION,
                addon_ctx: std::ptr::null_mut(),
                name_ptr: name.as_ptr(),
                name_len: name.len(),
                on_enable: noop_enable,
                on_disable: noop_disable,
                on_tick: noop_tick,
                listened_events: all_events_mask,
                owns_command: noop_owns,
                on_command: noop_cmd,
                on_tab_complete: noop_cmd,
                on_event,
                destroy: noop_destroy,
            },
            state: Box::new(AddonHostState {
                name: name.to_string(),
                ..Default::default()
            }),
            enabled: true,
            cached_mask: nm::ALL,
            #[cfg(test)]
            force_panic_next: false,
            _lib: None,
        }
    }

    #[test]
    fn host_trampoline_catches_panic_and_returns_status_err() {
        let mut addon = synthetic_addon("panic-test", failing_event);
        let mut host = DummyHost::default();
        let payload = serde_json::to_vec(&beichen_native_abi::NativeEvent::Quit {
            eid: 1,
            uuid: Uuid::nil().to_string(),
            name: "Tester".into(),
        })
        .unwrap();
        let outcome = addon.invoke_event_raw(&mut host, nm::QUIT, &payload);
        assert!(outcome.is_none());
        addon.enabled = false;
    }

    #[test]
    fn loot_generate_cancel_clears_drops() {
        let addon = synthetic_addon("loot-cancel", cancel_loot_event);
        let mut game = NativePluginGame::new(None, vec![addon]);
        let mut host = DummyHost::default();
        let mut drops = vec![ItemStack {
            item: mc_data::item::Item(1),
            count: 3,
            patch: Default::default(),
        }];
        let mut info = LootInfo {
            table: "minecraft:chests/simple_dungeon",
            killer: None,
            tool: None,
            killed_by_lightning: false,
            victim_is_baby: false,
            drops: &mut drops,
        };
        game.on_loot_with_host(&mut host, &mut info);
        assert!(drops.is_empty(), "cancelled LootGenerateEvent must clear drops");
        // Mark disabled so Drop does not warn.
        game.addons[0].enabled = false;
    }

    #[test]
    fn is_eula_accepted_reads_server_root_file() {
        let dir = std::env::temp_dir().join(format!("beichen-eula-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let eula = dir.join("eula.txt");
        std::fs::write(&eula, "# comment\neula=false\n").unwrap();
        assert!(!is_eula_accepted(&dir));
        std::fs::write(&eula, "# accepted\neula=true\n").unwrap();
        assert!(is_eula_accepted(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cached_listen_mask_skips_per_event_ffi_and_unsubscribed_allocations() {
        static LISTENED_CALLS: AtomicUsize = AtomicUsize::new(0);
        extern "C" fn counting_mask(_: *mut c_void) -> u64 {
            LISTENED_CALLS.fetch_add(1, Ordering::Relaxed);
            nm::LOOT_GENERATE
        }
        LISTENED_CALLS.store(0, Ordering::Relaxed);
        let mut addon = synthetic_addon("mask-cache-test", cancel_loot_event);
        addon.vtable.listened_events = counting_mask;
        let mut game = NativePluginGame::new(None, vec![addon]);
        // `NativePluginGame::new` queries `listened_events` once.
        assert_eq!(LISTENED_CALLS.load(Ordering::Relaxed), 1);
        let mut host = DummyHost::default();
        // Dispatching an unsubscribed event (`nm::MOVE`) must NOT call `listened_events`
        // or touch `DummyHost` (which panics on `unimplemented!()`).
        assert!(game.on_move_allowed(&mut host, 1, Vec3::ZERO));
        assert!(game.on_block_place(&mut host, 1, BlockPos::new(0, 64, 0), BlockState::AIR));
        assert_eq!(
            LISTENED_CALLS.load(Ordering::Relaxed),
            1,
            "hot event checks must read cached_mask without FFI calls"
        );
        game.addons[0].enabled = false;
    }

    /// True overlapping masks: addon A always carries `PORTAL|CHAT`; addon B
    /// joins as a portal listener while A remains. The aggregate OR mask
    /// (`PORTAL|CHAT`) never changes, so no mask is ever re-published — but
    /// the effective portal-handler set changes `{A} -> {A, B}` and the
    /// portal-handler version must advance (that is what drops prefetch
    /// trust earned under A alone). Unchanged syncs publish nothing.
    #[test]
    fn second_portal_listener_publishes_identity_change_behind_same_aggregate_mask() {
        let mut game = NativePluginGame::new(
            None,
            vec![
                addon_with_mask("portal-a", portal_chat_mask),
                addon_with_mask("chat-b", chat_only_mask),
            ],
        );
        let mut host = DummyHost::default();
        game.sync_listen_mask(&mut host);
        assert_eq!(game.combined_native_mask(), nm::PORTAL | nm::CHAT);
        assert_eq!(game.portal_listeners, vec![0]);
        assert_eq!(host.native_masks.len(), 1);
        assert_eq!(host.native_portal_versions, vec![1]);

        // Non-change: steady-state syncs must not re-publish anything.
        game.sync_listen_mask(&mut host);
        game.sync_listen_mask(&mut host);
        assert_eq!(host.native_masks.len(), 1);
        assert_eq!(host.native_portal_versions, vec![1]);
        assert_eq!(game.portal_handler_version, 1);

        // B enables portal handling next to A: aggregate unchanged.
        game.addons[1].vtable.listened_events = portal_chat_mask;
        game.sync_listen_mask(&mut host);
        assert_eq!(
            game.combined_native_mask(),
            nm::PORTAL | nm::CHAT,
            "aggregate mask must be unchanged (true overlap)"
        );
        assert_eq!(host.native_masks.len(), 1, "no mask re-publication behind the same aggregate");
        assert_eq!(game.portal_listeners, vec![0, 1]);
        assert_eq!(host.native_portal_versions, vec![1, 2]);

        game.sync_listen_mask(&mut host);
        assert_eq!(host.native_portal_versions, vec![1, 2], "non-change sync publishes nothing");
        for addon in &mut game.addons {
            addon.enabled = false;
        }
    }

    /// Swap behind the same aggregate: the sole portal listener moves from
    /// addon A to addon B while `PORTAL|CHAT` stays constant. Identity is
    /// the listener *set*, so the version must advance.
    #[test]
    fn portal_listener_swap_publishes_identity_change_behind_same_aggregate_mask() {
        let mut game = NativePluginGame::new(
            None,
            vec![
                addon_with_mask("portal-a", portal_chat_mask),
                addon_with_mask("chat-b", chat_only_mask),
            ],
        );
        let mut host = DummyHost::default();
        game.sync_listen_mask(&mut host);
        assert_eq!(host.native_portal_versions, vec![1]);
        assert_eq!(game.portal_listeners, vec![0]);

        game.addons[0].vtable.listened_events = chat_only_mask;
        game.addons[1].vtable.listened_events = portal_chat_mask;
        game.sync_listen_mask(&mut host);
        assert_eq!(game.combined_native_mask(), nm::PORTAL | nm::CHAT);
        assert_eq!(host.native_masks.len(), 1, "swap behind the same aggregate republishes no mask");
        assert_eq!(game.portal_listeners, vec![1]);
        assert_eq!(host.native_portal_versions, vec![1, 2]);

        game.sync_listen_mask(&mut host);
        assert_eq!(host.native_portal_versions, vec![1, 2]);
        for addon in &mut game.addons {
            addon.enabled = false;
        }
    }

    /// Non-portal mask churn must not bump the portal version (B toggling
    /// CHAT/JOIN while A is the only portal listener), while B leaving the
    /// portal set behind A's overlapping `PORTAL|CHAT` must bump it even
    /// though the aggregate mask does not change.
    #[test]
    fn portal_identity_ignores_non_portal_churn_but_tracks_removal_behind_overlap() {
        let mut game = NativePluginGame::new(
            None,
            vec![
                addon_with_mask("portal-a", portal_chat_mask),
                addon_with_mask("chat-b", chat_only_mask),
            ],
        );
        let mut host = DummyHost::default();
        game.sync_listen_mask(&mut host);
        assert_eq!(host.native_portal_versions, vec![1]);

        // B gains JOIN: aggregate mask changes, portal set does not.
        game.addons[1].vtable.listened_events = chat_join_mask;
        game.sync_listen_mask(&mut host);
        assert_eq!(host.native_masks.len(), 2, "aggregate mask change still publishes");
        assert_eq!(host.native_portal_versions, vec![1], "non-portal churn must not invalidate portal trust");
        assert_eq!(game.portal_listeners, vec![0]);

        // B joins portal handling, then leaves it (disabled) while A
        // remains: identity changes twice, aggregate ends where it started.
        game.addons[1].vtable.listened_events = portal_chat_mask;
        game.sync_listen_mask(&mut host);
        assert_eq!(host.native_portal_versions, vec![1, 2]);
        game.addons[1].enabled = false;
        game.sync_listen_mask(&mut host);
        assert_eq!(game.combined_native_mask(), nm::PORTAL | nm::CHAT);
        assert_eq!(game.portal_listeners, vec![0]);
        assert_eq!(host.native_portal_versions, vec![1, 2, 3]);

        for addon in &mut game.addons {
            addon.enabled = false;
        }
    }

    /// Panicking inside `on_command` or `suggest_command` disables the addon
    /// and must immediately recompute the cached listen mask and publish the
    /// updated portal-handler identity without waiting for the next `on_tick`.
    #[test]
    fn command_and_tab_complete_panics_immediately_refresh_mask_and_portal_identity() {
        unsafe extern "C" fn owns_boom(
            _: *mut c_void,
            label_ptr: *const u8,
            label_len: usize,
        ) -> bool {
            let s = unsafe { std::slice::from_raw_parts(label_ptr, label_len) };
            s == b"boom"
        }

        // 1. Panic inside `on_command`:
        {
            let mut a = addon_with_mask("portal-boom-cmd", portal_chat_mask);
            a.vtable.owns_command = owns_boom;
            a.force_panic_next = true;
            let b = addon_with_mask("portal-steady", portal_chat_mask);
            let mut game = NativePluginGame::new(None, vec![a, b]);
            let mut host = DummyHost::default();
            game.sync_listen_mask(&mut host);
            assert_eq!(host.native_portal_versions, vec![1]);
            assert_eq!(game.portal_listeners, vec![0, 1]);

            let (handled, _) = game.on_command(&mut host, None, "boom", &[]);
            assert!(!handled);
            assert!(!game.addons[0].enabled, "panicked addon must be disabled");
            assert_eq!(game.portal_listeners, vec![1]);
            assert_eq!(
                host.native_portal_versions,
                vec![1, 2],
                "portal identity must publish immediately on on_command panic"
            );
            game.addons[1].enabled = false;
        }

        // 2. Panic inside `suggest_command`:
        {
            let mut a = addon_with_mask("portal-boom-tab", portal_chat_mask);
            a.vtable.owns_command = owns_boom;
            a.force_panic_next = true;
            let mut game = NativePluginGame::new(None, vec![a]);
            let mut host = DummyHost::default();
            game.sync_listen_mask(&mut host);
            assert_eq!(game.combined_native_mask(), nm::PORTAL | nm::CHAT);
            assert_eq!(host.native_portal_versions, vec![1]);

            let res = game.suggest_command(&mut host, None, "boom arg");
            assert!(res.is_none());
            assert!(!game.addons[0].enabled, "panicked addon must be disabled");
            assert_eq!(
                game.combined_native_mask(),
                0,
                "cached listen mask must recompute immediately on suggest_command panic"
            );
            assert!(game.portal_listeners.is_empty());
            assert_eq!(
                host.native_portal_versions,
                vec![1, 2],
                "portal identity must publish immediately on suggest_command panic"
            );
        }
    }
}
