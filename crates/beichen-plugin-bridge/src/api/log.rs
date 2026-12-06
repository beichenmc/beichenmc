//! `log` interface — the `[<Plugin>]` tracing sink and the `events.jsonl`
//! observability sink (`EventLog.log`), moved from `modes/meetups/host.rs`.
//!
//! Both are state-only (the writer lives on [`PluginState`], the tracing
//! sink needs no `Server`), so they also run in the `on-disable` window.

use beichen_plugin_host::LogLevel;

use super::super::ctx::PluginState;
use super::super::ctx::ServerCtx;
use super::Api;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

impl PluginState {
    /// `EventLog.log` — `{ts_epoch,type,payload}` into
    /// `<store_dir>/events.jsonl` through the writer thread, so the tick
    /// thread never touches the disk.
    pub fn log_event(&mut self, kind: &str, payload: &serde_json::Value) {
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let sink = self.ensure_events();
        sink.log(now_secs, kind, payload);
    }
}

/// `logger.info/warn` sink — level-routed tracing with the plugin tag.
pub fn log_level(plugin: &str, level: LogLevel, message: &str) {
    match level {
        LogLevel::Trace => tracing::trace!("[{plugin}] {message}"),
        LogLevel::Debug => tracing::debug!("[{plugin}] {message}"),
        LogLevel::Info => tracing::info!("[{plugin}] {message}"),
        LogLevel::Warn => tracing::warn!("[{plugin}] {message}"),
        LogLevel::Error => tracing::error!("[{plugin}] {message}"),
    }
}

impl Api<'_> {
    /// `logger.info/warn` sink — level-routed tracing with the plugin tag.
    pub fn log_level(&mut self, level: LogLevel, message: &str) {
        log_level(self.plugin, level, message);
    }

    /// `EventLog.log` — the observability sink.
    pub fn log_event(&mut self, kind: &str, payload: &serde_json::Value) {
        self.shared.log_event(kind, payload);
    }
}

fn wit_level(level: wit::log::Level) -> LogLevel {
    match level {
        wit::log::Level::Trace => LogLevel::Trace,
        wit::log::Level::Debug => LogLevel::Debug,
        wit::log::Level::Info => LogLevel::Info,
        wit::log::Level::Warn => LogLevel::Warn,
        wit::log::Level::Error => LogLevel::Error,
    }
}

impl wit::log::Host for ServerCtx {
    fn log(&mut self, level: wit::log::Level, message: String) -> R<()> {
        log_level(&self.plugin, wit_level(level), &message);
        Ok(())
    }

    fn log_event(&mut self, kind: String, payload: String) -> R<()> {
        let payload = serde_json::from_str::<serde_json::Value>(&payload)
            .unwrap_or_else(|_| serde_json::Value::String(payload));
        self.state.log_event(&kind, &payload);
        Ok(())
    }
}
