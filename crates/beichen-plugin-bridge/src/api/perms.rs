//! `perms` interface: a permission writer (the LuckPerms guest) publishes one
//! online player's resolved snapshot here, and `player.has-permission`, the
//! command tree and the gates read it. The host keeps no resolver of its own.
//!
//! Only a plugin whose manifest sets `[server] allow-permission-snapshots = true` may publish.
//! A snapshot is a resolver's output, so its size is bounded: a guest cannot
//! grow the per-player map or the `Commands` packet without limit.

use beichen_player::PermSnapshot;
use uuid::Uuid;

use super::super::ctx::{ServerCtx, uuid_by_any};
use super::Api;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

/// Resolved nodes one snapshot may carry.
pub const MAX_PERM_NODES: usize = 4096;
/// Bytes of one node name, group, or prefix/suffix text.
pub const MAX_PERM_TEXT: usize = 256;

impl Api<'_> {
    /// `perms.set-player-perms`: publish (`Some`) or clear (`None`) one online
    /// player's snapshot. False when this plugin lacks the `allow-permission-snapshots` capability or
    /// the player is not online.
    pub fn set_player_perms(&mut self, uuid: Uuid, snapshot: Option<PermSnapshot>) -> bool {
        if !self.shared.perms_writer {
            if !self.shared.perms_warned {
                self.shared.perms_warned = true;
                tracing::warn!(
                    "[{}] perms.set-player-perms refused: the manifest needs [server] allow-permission-snapshots = true",
                    self.plugin
                );
            }
            return false;
        }
        self.server.set_player_perms(uuid, snapshot)
    }
}

impl wit::perms::Host for ServerCtx {
    fn set_player_perms(&mut self, player: String, snapshot: Option<wit::perms::PermSnapshot>) -> R<bool> {
        let mut api = self.api()?;
        let snapshot = match snapshot.map(to_snapshot).transpose() {
            Ok(snapshot) => snapshot,
            Err(message) => {
                tracing::warn!("[{}] perms.set-player-perms refused: {message}", api.plugin);
                return Ok(false);
            }
        };
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(false);
        };
        Ok(api.set_player_perms(uuid, snapshot))
    }
}

/// The bounds a snapshot must meet before it becomes a [`PermSnapshot`].
fn to_snapshot(snapshot: wit::perms::PermSnapshot) -> Result<PermSnapshot, String> {
    if snapshot.nodes.len() > MAX_PERM_NODES {
        return Err(format!("more than {MAX_PERM_NODES} nodes"));
    }
    let text = |field: &str, s: &str| {
        if s.len() > MAX_PERM_TEXT {
            Err(format!("{field} is longer than {MAX_PERM_TEXT} bytes"))
        } else {
            Ok(())
        }
    };
    text("primary-group", &snapshot.primary_group)?;
    if let Some(prefix) = &snapshot.prefix {
        text("prefix", prefix)?;
    }
    if let Some(suffix) = &snapshot.suffix {
        text("suffix", suffix)?;
    }
    let mut nodes = Vec::with_capacity(snapshot.nodes.len());
    for node in snapshot.nodes {
        text("node", &node.permission)?;
        nodes.push((node.permission, node.value));
    }
    Ok(PermSnapshot::new(
        nodes,
        snapshot.primary_group,
        snapshot.prefix,
        snapshot.suffix,
        snapshot.weight,
    ))
}
