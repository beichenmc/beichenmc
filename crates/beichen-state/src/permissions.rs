//! Pure permission verdicts and shared permission cache hints.
//!
//! Lives in `beichen-state` so command permission checks never depend on
//! `wasmtime` or `beichen-plugin-host`.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use uuid::Uuid;

/// Per-plugin, per-player permission-cache hints, shared with the command tree
/// even while a plugin host is checked out of the server during a guest call.
pub type PermissionCache = Arc<RwLock<HashMap<Uuid, HashMap<String, bool>>>>;

/// Look up a cached permission hint for `(player, node)`.
pub fn permission_hint(cache: &PermissionCache, player: Uuid, node: &str) -> Option<bool> {
    cache.read().expect("permission cache").get(&player)?.get(node).copied()
}

/// Manifest permission default, applied only without an explicit verdict.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PermDefault {
    True,
    False,
    Op,
}

/// LuckPerms verdict → cache hint → manifest default → optional op fallback.
pub fn permission_verdict(
    lp: Option<bool>,
    cache: Option<bool>,
    op: bool,
    default: Option<PermDefault>,
    ops_have_everything: bool,
) -> bool {
    if let Some(v) = lp {
        return v;
    }
    if let Some(v) = cache {
        return v;
    }
    match default {
        Some(PermDefault::True) => true,
        Some(PermDefault::False) => false,
        Some(PermDefault::Op) => op,
        None => ops_have_everything && op,
    }
}
