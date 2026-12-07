//! `clock` interface — `GameHost::now_millis` (wall-clock epoch millis, with optional deterministic virtual override for simulation/testing).

use std::sync::atomic::{AtomicI64, Ordering};

use super::super::ctx::ServerCtx;
use super::ApiR;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

/// When > 0, overrides wall-clock epoch millis for deterministic simulation testing.
/// Production runs keep this at 0 (single relaxed atomic load, zero allocation).
static VIRTUAL_CLOCK_MILLIS: AtomicI64 = AtomicI64::new(0);

/// Enable (`Some(epoch_ms > 0)`) or disable (`None`) the deterministic virtual clock.
pub fn set_virtual_millis(ms: Option<i64>) {
    let v = ms.unwrap_or(0).max(0);
    VIRTUAL_CLOCK_MILLIS.store(v, Ordering::Relaxed);
}

/// Advance the active virtual clock by `delta_ms` and return the new timestamp.
/// No-op returning real wall-clock millis when the virtual clock is inactive.
pub fn advance_virtual_millis(delta_ms: i64) -> i64 {
    let cur = VIRTUAL_CLOCK_MILLIS.load(Ordering::Relaxed);
    if cur > 0 {
        let next = cur.saturating_add(delta_ms).max(1);
        VIRTUAL_CLOCK_MILLIS.store(next, Ordering::Relaxed);
        next
    } else {
        now_millis()
    }
}

/// Returns true when the deterministic virtual clock override is active.
pub fn is_virtual_clock_active() -> bool {
    VIRTUAL_CLOCK_MILLIS.load(Ordering::Relaxed) > 0
}

/// Wall clock millis (invite expiries, DND timestamps, cooldowns) — or simulated virtual millis when enabled.
pub fn now_millis() -> i64 {
    let v = VIRTUAL_CLOCK_MILLIS.load(Ordering::Relaxed);
    if v > 0 {
        return v;
    }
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
