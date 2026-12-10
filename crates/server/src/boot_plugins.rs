//! Single-file optional `beichen-plugin-bridge` wiring for `beichen-server`.
//!
//! This is the **ONLY** module in `crates/server/src/` that references
//! `#[cfg(feature = "wasm-plugins")]`. Everything else in `beichen-server`
//! operates unconditionally through `beichen_state::hooks::{GameHooks, HostOps}`,
//! `DbSlot`, `AnticheatGuestSink`, and `ReplayUploader`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use beichen_net::config::{Config, DbConnectionConfig};
use beichen_state::anticheat::AnticheatRuntime;
use beichen_state::domains::DbSlot;
use beichen_state::features::FeatureSet;
use beichen_state::replay::ReplayUploader;

use crate::server::Server;

/// Process-startup hook called once from `main`: wires the allocator-trim hook
/// into `beichen-plugin-host` and (on Linux) configures Wasmtime's `/tmp/perf-*.map`.
pub fn init_process(perf_map: bool) {
    #[cfg(feature = "wasm-plugins")]
    {
        beichen_plugin_bridge::set_heap_trim_hook(Some(crate::trim_allocator));
        #[cfg(target_os = "linux")]
        perf_map_setup(perf_map);
        #[cfg(not(target_os = "linux"))]
        let _ = perf_map;
    }
    #[cfg(not(feature = "wasm-plugins"))]
    let _ = perf_map;
}

/// Process-shutdown hook called once from `main` after the tick thread joins.
pub fn shutdown_process(perf_map: bool) {
    #[cfg(all(target_os = "linux", feature = "wasm-plugins"))]
    if perf_map {
        let _ = std::fs::remove_file(format!("/tmp/perf-{}.map", std::process::id()));
    }
    #[cfg(not(all(target_os = "linux", feature = "wasm-plugins")))]
    let _ = perf_map;
}

#[cfg(all(target_os = "linux", feature = "wasm-plugins"))]
fn perf_map_setup(enabled: bool) {
    use std::io::Read;
    if enabled {
        beichen_plugin_bridge::enable_perf_map();
    }
    let Ok(dir) = std::fs::read_dir("/tmp") else {
        return;
    };
    for entry in dir.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|n| n.strip_prefix("perf-"))
            .and_then(|n| n.strip_suffix(".map"))
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if Path::new(&format!("/proc/{pid}")).exists() {
            continue;
        }
        let mut head = [0u8; 256];
        let n = std::fs::File::open(entry.path())
            .and_then(|mut f| f.read(&mut head))
            .unwrap_or(0);
        if head[..n].windows(17).any(|w| w == b"__wasm_call_ctors") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Open configured `[db.<name>]` pools at boot, or fail clearly if configured
/// in a build without `wasm-plugins`.
pub fn open_db(cfg: &BTreeMap<String, DbConnectionConfig>) -> anyhow::Result<DbSlot> {
    #[cfg(feature = "wasm-plugins")]
    {
        let db = beichen_plugin_bridge::db::DbService::from_config(cfg)?;
        Ok(DbSlot::new(db))
    }
    #[cfg(not(feature = "wasm-plugins"))]
    {
        if cfg.is_empty() {
            Ok(DbSlot::empty())
        } else {
            anyhow::bail!("[db.*] connections require the `wasm-plugins` feature")
        }
    }
}

/// Default empty `DbSlot` installed by `Server::new`.
pub fn default_db_slot() -> DbSlot {
    #[cfg(feature = "wasm-plugins")]
    {
        DbSlot::new(beichen_plugin_bridge::db::DbService::default())
    }
    #[cfg(not(feature = "wasm-plugins"))]
    {
        DbSlot::empty()
    }
}

/// Production replay uploader transport (`minreq` inside `beichen-plugin-bridge`).
pub fn replay_uploader() -> Option<Arc<dyn ReplayUploader>> {
    #[cfg(feature = "wasm-plugins")]
    {
        Some(Arc::new(beichen_plugin_bridge::replay_uploader::MinreqReplayUploader))
    }
    #[cfg(not(feature = "wasm-plugins"))]
    {
        None
    }
}

/// Background WASM plugin prewarm thread (pre-verifies & parallel-deserializes `.cwasm`,
/// and compiles cache misses when `wasm-jit` is enabled).
pub fn spawn_prewarm(
    config: &Config,
    features: &FeatureSet,
) -> Option<beichen_state::hooks::PluginPrewarmHandle> {
    #[cfg(feature = "wasm-plugins")]
    {
        beichen_plugin_bridge::spawn_prewarm(config, features)
    }
    #[cfg(not(feature = "wasm-plugins"))]
    {
        let _ = (config, features);
        None
    }
}

/// Load plugins and wrap `server.services.game` with `PluginGame` (and optional `NativePluginGame`).
pub fn install(server: &mut Server) {
    #[cfg(feature = "wasm-plugins")]
    beichen_plugin_bridge::install(server);
    #[cfg(feature = "native-plugins")]
    beichen_native_host::install(server);
    #[cfg(not(any(feature = "wasm-plugins", feature = "native-plugins")))]
    let _ = server;
}

/// Fetch a bounded version manifest JSON string for the background update checker.
pub fn fetch_update_manifest(url: &str, timeout_secs: u64) -> Option<String> {
    #[cfg(feature = "wasm-plugins")]
    {
        beichen_plugin_bridge::fetch_update_manifest(url, timeout_secs)
    }
    #[cfg(not(feature = "wasm-plugins"))]
    {
        let _ = (url, timeout_secs);
        None
    }
}

/// Load an optional `beichenmc:anticheat@0.1.0` WASM/CWASM guest from `path`.
pub fn load_guest_wasm(rt: &mut AnticheatRuntime, path: &Path) -> anyhow::Result<()> {
    #[cfg(feature = "wasm-plugins")]
    {
        beichen_plugin_bridge::anticheat_guest::load_guest_wasm(rt, path)
    }
    #[cfg(not(feature = "wasm-plugins"))]
    {
        let _ = (rt, path);
        anyhow::bail!("wasm-plugins feature is disabled in this build")
    }
}

/// Load an optional `beichenmc:anticheat@0.1.0` WASM guest from raw bytes.
pub fn load_guest_wasm_bytes(rt: &mut AnticheatRuntime, wasm: &[u8]) -> anyhow::Result<()> {
    #[cfg(feature = "wasm-plugins")]
    {
        beichen_plugin_bridge::anticheat_guest::load_guest_wasm_bytes(rt, wasm)
    }
    #[cfg(not(feature = "wasm-plugins"))]
    {
        let _ = (rt, wasm);
        anyhow::bail!("wasm-plugins feature is disabled in this build")
    }
}

/// Load `BEICHEN_SENTINEL_WASM` from the environment if set.
pub fn load_env_guest(rt: &mut AnticheatRuntime) {
    #[cfg(feature = "wasm-plugins")]
    beichen_plugin_bridge::anticheat_guest::load_env_guest(rt);
    #[cfg(not(feature = "wasm-plugins"))]
    let _ = rt;
}

#[cfg(feature = "wasm-plugins")]
impl Server {
    /// Typed accessor for the installed `DbService` inside `RuntimeServices::db`.
    #[inline]
    pub fn db(&self) -> &beichen_plugin_bridge::db::DbService {
        self.services
            .db
            .get::<beichen_plugin_bridge::db::DbService>()
            .expect("DbService installed")
    }

    /// Mutable typed accessor for the installed `DbService` inside `RuntimeServices::db`.
    #[inline]
    pub fn db_mut(&mut self) -> &mut beichen_plugin_bridge::db::DbService {
        self.services
            .db
            .get_mut::<beichen_plugin_bridge::db::DbService>()
            .expect("DbService installed")
    }
}

/// Backwards-compatible `beichen_server::plugins` re-export facade.
///
/// With `wasm-plugins` enabled, re-exports `beichen_plugin_bridge::*` directly.
/// Without `wasm-plugins`, preserves pure `api::bundle` (used by `fuzz/fuzz_targets/zip_bundle.rs`)
/// and no-op boot stubs with zero `wasmtime`/`minreq`/`mysql_async`/`serde_yaml` dependency.
#[cfg(feature = "wasm-plugins")]
pub mod plugins_facade {
    pub use beichen_plugin_bridge::*;
}

#[cfg(not(feature = "wasm-plugins"))]
pub mod plugins_facade {
    pub mod api {
        pub use beichen_state::bundle;
    }

    pub fn install(_server: &mut dyn beichen_state::hooks::HostOps) {}

    pub fn spawn_prewarm(
        _config: &beichen_net::config::Config,
        _features: &beichen_state::features::FeatureSet,
    ) -> Option<beichen_state::hooks::PluginPrewarmHandle> {
        None
    }
}
