//! `clock` interface — `GameHost::now_millis` (wall-clock epoch millis).

use super::super::ctx::ServerCtx;
use super::ApiR;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

/// Wall clock millis (invite expiries, DND timestamps) — no `Server`.
pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl ApiR<'_> {
    /// Wall clock millis (invite expiries, DND timestamps).
    pub fn now_millis(&self) -> i64 {
        now_millis()
    }
}

impl wit::clock::Host for ServerCtx {
    fn now_millis(&mut self) -> R<i64> {
        Ok(now_millis())
    }
}
