//! `commands` interface: per-viewer command-tree visibility (`hide-node`,
//! `show-node`, and their batch forms) and the root-name list. The tree prune and
//! the completion filter live in `command::viewer_hide`; execution is not refused.

use super::super::ctx::uuid_by_any;
use super::Api;

use super::super::ctx::ServerCtx;
use beichen_plugin_host::bindings::beichenmc::plugin as wit;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

impl wit::commands::Host for ServerCtx {
    fn hide_node(&mut self, viewer: String, path: String) -> R<()> {
        let mut api = self.api()?;
        api.set_command_hidden(&viewer, std::slice::from_ref(&path), true);
        Ok(())
    }

    fn show_node(&mut self, viewer: String, path: String) -> R<()> {
        let mut api = self.api()?;
        api.set_command_hidden(&viewer, std::slice::from_ref(&path), false);
        Ok(())
    }

    fn hide_nodes(&mut self, viewer: String, paths: Vec<String>) -> R<()> {
        let mut api = self.api()?;
        api.set_command_hidden(&viewer, &paths, true);
        Ok(())
    }

    fn show_nodes(&mut self, viewer: String, paths: Vec<String>) -> R<()> {
        let mut api = self.api()?;
        api.set_command_hidden(&viewer, &paths, false);
        Ok(())
    }

    fn root_names(&mut self) -> R<Vec<String>> {
        let api = self.api()?;
        Ok(api.server.command_root_names())
    }
}

impl Api<'_> {
    /// Add (`hidden`) or remove the hidden command paths `paths` of `viewer` (its player id). The
    /// viewer's tree is resent once, and only when the set changed. Empty paths are skipped; an
    /// unknown viewer is a no-op.
    pub fn set_command_hidden(&mut self, viewer: &str, paths: &[String], hidden: bool) {
        let Some(uuid) = uuid_by_any(self.server, viewer) else { return };
        let Some(eid) = self.eid(uuid) else { return };
        self.server.set_command_hidden(eid, paths, hidden);
    }
}
