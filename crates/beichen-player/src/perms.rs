//! The per-player permission snapshot (`Player.perms`).
//!
//! A permission guest resolves a player's nodes (LuckPerms inheritance, expiry and
//! context filtering live in `plugins/luckperms`) and publishes the result through
//! `perms.set-player-perms`. The host keeps only the answer: this type holds the
//! resolved verdicts and answers `has`, which `player.has-permission`, the command
//! tree (`granted_nodes`, `wire_nodes`) and the inventory gates read.

use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use rustc_hash::{FxHashMap, FxHasher};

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

    /// Canonical content hash for [`Self::intern`] deduplication.
    fn fingerprint(&self) -> u64 {
        let mut h = FxHasher::default();
        self.primary_group.hash(&mut h);
        self.prefix.hash(&mut h);
        self.suffix.hash(&mut h);
        self.weight.hash(&mut h);
        self.nodes.len().hash(&mut h);
        // Order-independent XOR/wrapping-sum fold over `(node, verdict)` entries.
        let mut xor_acc = 0u64;
        let mut sum_acc = 0u64;
        for (k, &v) in &self.nodes {
            let mut eh = FxHasher::default();
            k.hash(&mut eh);
            v.hash(&mut eh);
            let e = eh.finish();
            xor_acc ^= e;
            sum_acc = sum_acc.wrapping_add(e);
        }
        xor_acc.hash(&mut h);
        sum_acc.hash(&mut h);
        h.finish()
    }

    /// Deduplicate identical permission snapshots across online players so
    /// 100 players in the same LuckPerms group share one `Arc<PermSnapshot>`.
    pub fn intern(self) -> Arc<Self> {
        static CACHE: LazyLock<Mutex<FxHashMap<u64, Vec<Weak<PermSnapshot>>>>> =
            LazyLock::new(|| Mutex::new(FxHashMap::default()));
        let fp = self.fingerprint();
        let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let bucket = guard.entry(fp).or_default();
        let mut found: Option<Arc<Self>> = None;
        bucket.retain(|w| {
            if let Some(arc) = w.upgrade() {
                if found.is_none() && *arc == self {
                    found = Some(arc);
                }
                true
            } else {
                false
            }
        });
        if let Some(existing) = found {
            return existing;
        }
        let arc = Arc::new(self);
        bucket.push(Arc::downgrade(&arc));
        // Periodically prune dead keys if the table ever grows large.
        if guard.len() > 256 {
            guard.retain(|_, v| {
                v.retain(|w| w.strong_count() > 0);
                !v.is_empty()
            });
        }
        arc
    }

    /// Exact node, then `a.b.*` → `a.*` → `*` / `'*'`.
    ///
    /// LuckPerms `WildcardProcessor.hasPermission` walks `NODE_SEPARATOR` from the
    /// right after `MapProcessor` has already tried an exact key.
    /// Zero heap allocation for nodes up to 126 bytes.
    pub fn has(&self, node: &str) -> Option<bool> {
        if self.nodes.is_empty() {
            return None;
        }
        let bytes = node.as_bytes();
        // Fast stack path: lowercase into a 128-byte buffer and reuse it in place for `.*`.
        if bytes.len() <= 126 {
            let mut buf = [0u8; 128];
            let mut len = bytes.len();
            for (dst, &b) in buf[..len].iter_mut().zip(bytes) {
                *dst = b.to_ascii_lowercase();
            }
            // SAFETY: input was valid UTF-8 and ASCII-lowercasing preserves UTF-8 validity.
            if let Ok(exact) = std::str::from_utf8(&buf[..len]) {
                if let Some(&v) = self.nodes.get(exact) {
                    return Some(v);
                }
            }
            while let Some(dot) = buf[..len].iter().rposition(|&b| b == b'.') {
                if dot == 0 {
                    break;
                }
                buf[dot] = b'.';
                buf[dot + 1] = b'*';
                if let Ok(wild) = std::str::from_utf8(&buf[..dot + 2]) {
                    if let Some(&v) = self.nodes.get(wild) {
                        return Some(v);
                    }
                }
                len = dot;
            }
            return self
                .nodes
                .get("*")
                .or_else(|| self.nodes.get("'*'"))
                .copied();
        }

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

    #[test]
    fn intern_shares_identical_snapshots_and_separates_distinct() {
        let a = PermSnapshot::from_nodes([("beichen.host", true), ("a.*", false)]).intern();
        let b = PermSnapshot::from_nodes([("a.*", false), ("BEICHEN.HOST", true)]).intern();
        let c = PermSnapshot::from_nodes([("beichen.host", false)]).intern();
        assert!(Arc::ptr_eq(&a, &b));
        assert!(!Arc::ptr_eq(&a, &c));
    }
}
