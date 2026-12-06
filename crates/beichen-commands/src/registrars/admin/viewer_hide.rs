//! Per-viewer command hiding (`commands.hide-node` / `show-node`): the one
//! viewer's `Commands` tree and its tab-completions, as Bukkit's
//! `PlayerCommandSendEvent` defines them.
//!
//! A hidden path is a list of literal names from the command root (`["team",
//! "join"]`). Hiding one removes that node and its subtree from the viewer's
//! tree and drops its completions. An alias redirecting into a hidden node is
//! hidden with it (`tp` → `teleport`). Execution is not refused here: a hidden
//! command still runs unless a plugin stops it (Bukkit leaves that to the plugin
//! too, as PL-Hide-Free does in `on-command-preprocess`). Nothing here runs unless
//! the viewer has a hidden path, so the common case costs one `is_empty` check.

use mc_protocol::packets::play_clientbound_ui::{CommandNode, CommandNodeStub};

use crate::Dispatcher;

/// Whether the completed `words` (command name first) run into a hidden path,
/// as typed or through an alias: they start with every literal name of one of
/// `paths`, after each alias is replaced by the node it redirects to. A
/// completion whose words name a hidden path gets no suggestions.
pub fn names_hidden_path(paths: &[Vec<String>], dispatch: &Dispatcher, words: &[&str]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let canonical = dispatch.canonical_path(words);
    let canonical: Vec<&str> = canonical.iter().map(String::as_str).collect();
    starts_with(paths, words) || starts_with(paths, &canonical)
}

fn starts_with(paths: &[Vec<String>], words: &[&str]) -> bool {
    paths.iter().any(|p| {
        !p.is_empty() && words.len() >= p.len() && p.iter().zip(words).all(|(a, w)| a.as_str() == *w)
    })
}

/// The words of a tab-completion request that are already complete: every
/// word before the one being completed. A line ending in a space completes a
/// new word, so all of its words are complete.
pub fn completed_words(line: &str) -> Vec<&str> {
    let mut words: Vec<&str> = line.split_whitespace().collect();
    if !line.ends_with(char::is_whitespace) {
        words.pop();
    }
    words
}

/// Whether the completion `text` after the complete `before` words stays
/// visible: running `before` + `text` does not name a hidden path (see
/// [`names_hidden_path`]), so an alias of a hidden node is not offered either.
pub fn visible(paths: &[Vec<String>], dispatch: &Dispatcher, before: &[&str], text: &str) -> bool {
    let mut words = before.to_vec();
    words.push(text);
    !names_hidden_path(paths, dispatch, &words)
}

/// The literal name of a node, when it is a literal.
fn literal(node: &CommandNode) -> Option<&str> {
    match &node.stub {
        CommandNodeStub::Literal { name } => Some(name.as_str()),
        _ => None,
    }
}

/// Mark the nodes a hidden `path` names, walking literal children from `at`.
fn mark(nodes: &[CommandNode], at: usize, path: &[String], skip: &mut [bool]) {
    let Some((first, rest)) = path.split_first() else { return };
    for &c in &nodes[at].children {
        let Some(child) = usize::try_from(c).ok().filter(|&c| c < nodes.len()) else { continue };
        if literal(&nodes[child]) != Some(first.as_str()) {
            continue;
        }
        if rest.is_empty() {
            skip[child] = true;
        } else {
            mark(nodes, child, rest, skip);
        }
    }
}

/// The wire tree without the nodes the viewer hid, reindexed. A redirect whose
/// target is hidden goes with its redirecting node, since its edge has no
/// target left. Returns the input unchanged when nothing is hidden.
pub fn prune(nodes: Vec<CommandNode>, root: i32, paths: &[Vec<String>]) -> (Vec<CommandNode>, i32) {
    if nodes.is_empty() || paths.is_empty() {
        return (nodes, root);
    }
    let root = root.max(0) as usize;
    let mut skip = vec![false; nodes.len()];
    for path in paths {
        mark(&nodes, root, path, &mut skip);
    }
    loop {
        let mut changed = false;
        for (i, n) in nodes.iter().enumerate() {
            let hidden_target = n
                .redirect
                .is_some_and(|r| usize::try_from(r).ok().and_then(|r| skip.get(r).copied()) == Some(true));
            if !skip[i] && hidden_target {
                skip[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut include = vec![false; nodes.len()];
    include[root] = true;
    let mut stack = vec![root];
    while let Some(i) = stack.pop() {
        let n = &nodes[i];
        for &c in n.children.iter().chain(n.redirect.iter()) {
            let Some(c) = usize::try_from(c).ok().filter(|&c| c < nodes.len()) else { continue };
            if !skip[c] && !include[c] {
                include[c] = true;
                stack.push(c);
            }
        }
    }
    let mut remap = vec![None; nodes.len()];
    let mut next = 0i32;
    for (i, keep) in include.iter().enumerate() {
        if *keep {
            remap[i] = Some(next);
            next += 1;
        }
    }
    let mut out = Vec::with_capacity(next as usize);
    for (i, n) in nodes.iter().enumerate() {
        if !include[i] {
            continue;
        }
        out.push(CommandNode {
            redirect: n.redirect.and_then(|r| remap.get(r as usize).copied().flatten()),
            executable: n.executable,
            restricted: n.restricted,
            children: n
                .children
                .iter()
                .filter_map(|&c| remap.get(c as usize).copied().flatten())
                .collect(),
            stub: n.stub.clone(),
        });
    }
    (out, remap[root].unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(name: &str, children: Vec<i32>) -> CommandNode {
        CommandNode {
            redirect: None,
            executable: true,
            restricted: false,
            children,
            stub: CommandNodeStub::Literal { name: name.to_string() },
        }
    }

    /// root → {team → {join, leave}, gamemode}
    fn tree() -> (Vec<CommandNode>, i32) {
        let root = CommandNode {
            redirect: None,
            executable: false,
            restricted: false,
            children: vec![1, 4],
            stub: CommandNodeStub::Root,
        };
        (
            vec![root, lit("team", vec![2, 3]), lit("join", vec![]), lit("leave", vec![]), lit("gamemode", vec![])],
            0,
        )
    }

    fn names(nodes: &[CommandNode], idx: &[i32]) -> Vec<String> {
        idx.iter()
            .map(|&i| match &nodes[i as usize].stub {
                CommandNodeStub::Literal { name } => name.clone(),
                _ => String::new(),
            })
            .collect()
    }

    #[test]
    fn prune_drops_the_hidden_subtree_and_reindexes() {
        let (nodes, root) = tree();
        let (out, out_root) = prune(nodes, root, &[vec!["team".into(), "join".into()]]);
        assert_eq!(out.len(), 4, "only the hidden `join` leaves the tree");
        assert_eq!(names(&out, &out[out_root as usize].children.clone()), ["team", "gamemode"]);
        let team = out[out_root as usize].children[0];
        assert_eq!(names(&out, &out[team as usize].children.clone()), ["leave"]);
    }

    #[test]
    fn prune_without_paths_is_identity() {
        let (nodes, root) = tree();
        let (out, out_root) = prune(nodes, root, &[]);
        assert_eq!((out.len(), out_root), (5, 0));
    }

    #[test]
    fn prune_drops_an_alias_of_a_hidden_node() {
        // root → {teleport, tp → teleport}: hiding `teleport` takes its alias with it.
        let lit = |name: &str, redirect: Option<i32>| CommandNode {
            redirect,
            executable: true,
            restricted: false,
            children: vec![],
            stub: CommandNodeStub::Literal { name: name.to_string() },
        };
        let root = CommandNode {
            redirect: None,
            executable: false,
            restricted: false,
            children: vec![1, 2],
            stub: CommandNodeStub::Root,
        };
        let nodes = vec![root, lit("teleport", None), lit("tp", Some(1))];
        let (out, out_root) = prune(nodes, 0, &[vec!["teleport".into()]]);
        assert_eq!(out.len(), 1, "teleport and its alias leave the tree");
        assert!(out[out_root as usize].children.is_empty());
    }

    #[test]
    fn hidden_path_matches_by_prefix_of_completed_words() {
        let d = Dispatcher::new();
        let paths = vec![vec!["team".to_string(), "join".to_string()]];
        assert!(names_hidden_path(&paths, &d, &["team", "join", "red"]));
        assert!(names_hidden_path(&paths, &d, &["team", "join"]));
        assert!(!names_hidden_path(&paths, &d, &["team", "leave"]));
        assert!(!names_hidden_path(&paths, &d, &["team"]));
        assert!(!names_hidden_path(&[], &d, &["team"]));
    }

    #[test]
    fn hidden_path_follows_aliases_both_ways() {
        // `vhtp` redirects to `vhteleport`, so a hidden target hides the alias's completions too,
        // and a hidden alias hides only itself (the target keeps its completions).
        let mut d = Dispatcher::new();
        let target = d.literal("vhteleport");
        let alias = d.literal("vhtp");
        d.nodes[alias].redirect = Some(target);
        let by_target = vec![vec!["vhteleport".to_string()]];
        assert!(names_hidden_path(&by_target, &d, &["vhtp", "0"]));
        assert!(names_hidden_path(&by_target, &d, &["vhteleport"]));
        let by_alias = vec![vec!["vhtp".to_string()]];
        assert!(names_hidden_path(&by_alias, &d, &["vhtp"]));
        assert!(!names_hidden_path(&by_alias, &d, &["vhteleport"]));
        assert_eq!(d.canonical_path(&["vhtp", "0"]), ["vhteleport", "0"]);
    }

    #[test]
    fn completion_words_and_visibility() {
        assert_eq!(completed_words("team jo"), vec!["team"]);
        assert_eq!(completed_words("team "), vec!["team"]);
        assert_eq!(completed_words("team"), Vec::<&str>::new());
        let d = Dispatcher::new();
        let paths = vec![vec!["team".to_string(), "join".to_string()]];
        assert!(!visible(&paths, &d, &["team"], "join"));
        assert!(visible(&paths, &d, &["team"], "leave"));
        assert!(visible(&paths, &d, &[], "team"));
    }
}
