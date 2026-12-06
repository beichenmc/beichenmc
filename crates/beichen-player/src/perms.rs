//! The per-player permission snapshot (`Player.perms`).
//!
//! A permission guest resolves a player's nodes (LuckPerms inheritance, expiry and
//! context filtering live in `plugins/luckperms`) and publishes the result through
//! `perms.set-player-perms`. The host keeps only the answer: this type holds the
//! resolved verdicts and answers `has`, which `player.has-permission`, the command
//! tree (`granted_nodes`, `wire_nodes`) and the inventory gates read.

use rustc_hash::FxHashMap;

/// One player's resolved permissions in one server context. Immutable once built
/// (`Arc` on `Player.perms`), so the tick thread reads it without locks.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PermSnapshot {
    /// Resolved verdicts keyed by the lowercase node.
    nodes: FxHashMap<String, bool>,
    /// The primary group the resolver chose (`player.primary-group`).
    pub primary_group: String,
    /// The winning `prefix.<n>.<text>` text, if any.
    pub prefix: Option<String>,
    /// The winning `suffix.<n>.<text>` text, if any.
    pub suffix: Option<String>,
    /// The highest `weight.<n>` across the applying groups.
    pub weight: i32,
}

impl PermSnapshot {
    /// A snapshot from resolved `(node, verdict)` pairs. Keys are lowercased;
    /// a repeated key keeps its last verdict.
    pub fn new(
        nodes: impl IntoIterator<Item = (String, bool)>,
        primary_group: String,
        prefix: Option<String>,
        suffix: Option<String>,
        weight: i32,
    ) -> Self {
        Self {
            nodes: nodes
                .into_iter()
                .map(|(node, value)| (node.to_ascii_lowercase(), value))
                .collect(),
            primary_group,
            prefix,
            suffix,
            weight,
        }
    }

    /// A snapshot holding only `nodes`, with primary group `default`, no meta and
    /// weight 0: the fixture shape of the tests and the itests.
    pub fn from_nodes<'a>(nodes: impl IntoIterator<Item = (&'a str, bool)>) -> Self {
        Self::new(
            nodes.into_iter().map(|(node, value)| (node.to_string(), value)),
            "default".to_string(),
            None,
            None,
            0,
        )
    }

    /// Number of resolved nodes (the bound `perms.set-player-perms` checks).
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Exact node, then `a.b.*` → `a.*` → `*` / `'*'`.
    ///
    /// LuckPerms `WildcardProcessor.hasPermission` walks `NODE_SEPARATOR` from the
    /// right after `MapProcessor` has already tried an exact key.
    pub fn has(&self, node: &str) -> Option<bool> {
        let perm = node.to_ascii_lowercase();
        if let Some(&v) = self.nodes.get(&perm) {
            return Some(v);
        }

        let mut rest = perm.as_str();
        loop {
            let Some(dot) = rest.rfind('.') else { break };
            rest = &rest[..dot];
            if rest.is_empty() {
                break;
            }
            let wild = format!("{rest}.*");
            if let Some(&v) = self.nodes.get(&wild) {
                return Some(v);
            }
        }

        self.nodes
            .get("*")
            .or_else(|| self.nodes.get("'*'"))
            .copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_order_exact_then_parents_then_root() {
        let p = PermSnapshot::from_nodes([("a.b.c", true), ("a.b.*", false), ("a.*", true), ("*", false)]);
        assert_eq!(p.has("a.b.c"), Some(true));
        assert_eq!(p.has("a.b.d"), Some(false));
        assert_eq!(p.has("a.x"), Some(true));
        assert_eq!(p.has("z"), Some(false));
        assert_eq!(p.has("a.b.*"), Some(false));
    }

    #[test]
    fn quoted_root_wildcard_and_case() {
        let p = PermSnapshot::from_nodes([("'*'", true), ("Minecraft.Command.Give", false)]);
        assert_eq!(p.has("anything.else"), Some(true));
        assert_eq!(p.has("minecraft.command.give"), Some(false));
    }

    #[test]
    fn unknown_node_without_wildcard_is_none() {
        let p = PermSnapshot::from_nodes([("meetups.vote", true)]);
        assert_eq!(p.has("meetups.host"), None);
        assert_eq!(p.node_count(), 1);
    }

    /// LuckPerms `WildcardProcessor`: a root `*` grant answers every node that no exact node and no closer
    /// `x.*` wildcard answers, and an explicit `false` on the node or a closer wildcard still denies it.
    #[test]
    fn root_wildcard_grant_answers_what_closer_nodes_do_not() {
        let all = PermSnapshot::from_nodes([("*", true)]);
        assert_eq!(all.has("beichen.host"), Some(true));
        assert_eq!(all.has("worldedit.wand"), Some(true));
        assert_eq!(all.has("invseeplusplus.invsee"), Some(true));

        let host_denied = PermSnapshot::from_nodes([("*", true), ("beichen.host", false)]);
        assert_eq!(host_denied.has("beichen.host"), Some(false));
        assert_eq!(host_denied.has("worldedit.wand"), Some(true));

        let closer_denied = PermSnapshot::from_nodes([("*", true), ("worldedit.*", false)]);
        assert_eq!(closer_denied.has("worldedit.wand"), Some(false));
        assert_eq!(closer_denied.has("beichen.host"), Some(true));

        let root_denied = PermSnapshot::from_nodes([("*", false), ("beichen.host", true)]);
        assert_eq!(root_denied.has("worldedit.wand"), Some(false));
        assert_eq!(root_denied.has("beichen.host"), Some(true));
    }
}
