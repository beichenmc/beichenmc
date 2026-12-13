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

/// Plugin-declared permission inheritance (`[permissions]` children in a
/// manifest, mirroring Bukkit `Permission` children): parent → children,
/// stored reverse-indexed (child → parents) for verdict walks. Generic
/// engine data — which nodes form the tree is the declaring plugin's
/// business alone, so an undeclaring plugin inherits nothing and no
/// server's grants widen beyond the manifest that asked for it.
#[derive(Clone, Debug, Default)]
pub struct PermissionInheritance {
    parents: Arc<HashMap<String, Vec<String>>>,
}

impl PermissionInheritance {
    /// Build the reverse index from a `parent → children` declaration.
    /// Self-children are dropped; parent lists are sorted + deduped so
    /// verdict walks are deterministic.
    pub fn from_children(children: &HashMap<String, Vec<String>>) -> Self {
        let mut parents: HashMap<String, Vec<String>> = HashMap::new();
        for (parent, kids) in children {
            for kid in kids {
                if kid != parent {
                    parents.entry(kid.clone()).or_default().push(parent.clone());
                }
            }
        }
        for list in parents.values_mut() {
            list.sort();
            list.dedup();
        }
        Self {
            parents: Arc::new(parents),
        }
    }

    /// No node has parents: every verdict is the plain one.
    pub fn is_empty(&self) -> bool {
        self.parents.is_empty()
    }

    /// Whether any ancestor of `node` grants it: walk parents upward —
    /// an explicit `true` grants, an explicit `false` prunes that branch
    /// (a denied intermediate node does not pass its own parents' grants
    /// through, matching Bukkit's children expansion over the effective
    /// set), `None` keeps walking. Cycle-safe; allocates only when the
    /// node actually has parents.
    fn grants(&self, node: &str, explicit: &dyn Fn(&str) -> Option<bool>) -> bool {
        let Some(first) = self.parents.get(node) else {
            return false;
        };
        let mut visited: std::collections::HashSet<&str> = std::collections::HashSet::new();
        visited.insert(node);
        let mut stack: Vec<&str> = first.iter().map(String::as_str).collect();
        while let Some(parent) = stack.pop() {
            if !visited.insert(parent) {
                continue;
            }
            match explicit(parent) {
                Some(true) => return true,
                Some(false) => {}
                None => {
                    if let Some(grand) = self.parents.get(parent) {
                        stack.extend(grand.iter().map(String::as_str));
                    }
                }
            }
        }
        false
    }
}

/// [`permission_verdict`] with plugin-declared inheritance between the
/// explicit verdict and the default/op fallback:
///
/// 1. `exact` — the node's own explicit verdict (snapshot/cache, with any
///    caller-side parent-node fallback already folded in). An explicit
///    `false` **outranks inheritance**: a denied node stays denied even
///    when an ancestor is granted.
/// 2. Ancestor grant: any explicitly granted parent (transitively,
///    pruning denied intermediates) grants the node.
/// 3. Manifest default → optional op fallback, as in [`permission_verdict`].
pub fn permission_verdict_inherited(
    node: &str,
    exact: Option<bool>,
    explicit: &dyn Fn(&str) -> Option<bool>,
    inheritance: &PermissionInheritance,
    op: bool,
    default: Option<PermDefault>,
    ops_have_everything: bool,
) -> bool {
    if let Some(v) = exact {
        return v;
    }
    if inheritance.grants(node, explicit) {
        return true;
    }
    match default {
        Some(PermDefault::True) => true,
        Some(PermDefault::False) => false,
        Some(PermDefault::Op) => op,
        None => ops_have_everything && op,
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The Paper tier tree shape (`example.staff` → `example.host` →
    /// donor tiers), built from an explicit-verdict map the way the
    /// snapshot/cache closure answers.
    fn tiers() -> PermissionInheritance {
        let staff = "example.staff";
        let host = "example.host";
        let donor = ["example.mvp+", "example.mvp", "example.vip+", "example.vip"];
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        children.insert(
            "example.admin".into(),
            std::iter::once(staff).chain([host]).chain(donor).map(str::to_string).collect(),
        );
        children.insert(staff.into(), std::iter::once(host).chain(donor).map(str::to_string).collect());
        children.insert(host.into(), donor.map(str::to_string).to_vec());
        children.insert("example.mvp+".into(), vec!["example.mvp".into(), "example.vip+".into(), "example.vip".into()]);
        children.insert("example.mvp".into(), vec!["example.vip+".into(), "example.vip".into()]);
        children.insert("example.vip+".into(), vec!["example.vip".into()]);
        PermissionInheritance::from_children(&children)
    }

    fn verdict(inh: &PermissionInheritance, grants: &[(&str, bool)], node: &str) -> bool {
        let explicit = |n: &str| grants.iter().find(|(g, _)| *g == n).map(|(_, v)| *v);
        permission_verdict_inherited(node, explicit(node), &explicit, inh, false, None, false)
    }

    #[test]
    fn staff_grant_reaches_host_and_donor_tiers() {
        let inh = tiers();
        let grants = [("example.staff", true)];
        assert!(verdict(&inh, &grants, "example.host"));
        assert!(verdict(&inh, &grants, "example.mvp"));
        assert!(verdict(&inh, &grants, "example.vip"));
        assert!(!verdict(&inh, &grants, "example.admin"), "inheritance never flows downward");
        // A host-only grant reaches donors but not staff.
        let grants = [("example.host", true)];
        assert!(verdict(&inh, &grants, "example.vip+"));
        assert!(!verdict(&inh, &grants, "example.staff"));
        // No grants, no inheritance: plain fallback (false here).
        assert!(!verdict(&inh, &[], "example.host"));
        assert!(PermissionInheritance::default().is_empty());
    }

    #[test]
    fn explicit_negative_outranks_inheritance() {
        let inh = tiers();
        // Denied host stays denied under a granted staff…
        let grants = [("example.staff", true), ("example.host", false)];
        assert!(!verdict(&inh, &grants, "example.host"));
        // …and the denial prunes only its branch: donor tiers still arrive
        // via staff directly (Paper staff children list them too).
        assert!(verdict(&inh, &grants, "example.vip"));
        // An exact grant needs no walk.
        assert!(verdict(&inh, &[("example.host", true)], "example.host"));
    }

    #[test]
    fn denied_intermediate_prunes_but_direct_ancestor_grants() {
        // Chain a → b → c only (no direct a → c edge).
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        children.insert("a".into(), vec!["b".into()]);
        children.insert("b".into(), vec!["c".into()]);
        let inh = PermissionInheritance::from_children(&children);
        // a=true, b=None → flows through b to c.
        assert!(verdict(&inh, &[("a", true)], "c"));
        // a=true, b=false → pruned: c denied.
        assert!(!verdict(&inh, &[("a", true), ("b", false)], "c"));
    }

    #[test]
    fn cycles_do_not_hang_and_self_children_are_dropped() {
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        children.insert("a".into(), vec!["b".into(), "a".into()]);
        children.insert("b".into(), vec!["a".into()]);
        let inh = PermissionInheritance::from_children(&children);
        assert!(!verdict(&inh, &[], "b"), "a↔b cycle with no grants resolves false");
        assert!(verdict(&inh, &[("a", true)], "b"));
        assert!(verdict(&inh, &[("b", true)], "a"));
    }

    #[test]
    fn inheritance_sits_between_explicit_and_default() {
        let inh = tiers();
        let grants = [("example.staff", true)];
        let explicit = |n: &str| grants.iter().find(|(g, _)| *g == n).map(|(_, v)| *v);
        // Ancestor grant beats a `false` default…
        assert!(permission_verdict_inherited(
            "example.host", explicit("example.host"), &explicit, &inh, false,
            Some(PermDefault::False), false,
        ));
        // …and with no ancestor grant the default/op fallback is untouched.
        assert!(permission_verdict_inherited(
            "example.host", None, &|_| None, &inh, true,
            Some(PermDefault::Op), false,
        ));
        assert!(!permission_verdict_inherited(
            "example.host", None, &|_| None, &inh, false,
            Some(PermDefault::False), true,
        ));
    }
}
