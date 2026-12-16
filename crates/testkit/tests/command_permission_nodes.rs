//! Vanilla commands behind a LuckPerms `minecraft.command.<root>` node (Paper's vanilla permission
//! check, which the Java UHC hosts relied on for `/gamemode`). A non-op player holding the node sees
//! the root in its command tree and may run it; without the node both are refused. Console and
//! RCON keep the op check alone. Dispatch goes through `Server::run_command` as a player source.

use std::sync::Arc;

use beichen_net::offline_uuid;
use beichen_player::PermSnapshot;
use beichen_server::command::Dispatcher;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;

const NAME: &str = "GmHost";

/// The snapshot the permission guest would publish for these nodes (`default` group).
fn resolved(nodes: &[(&str, bool)]) -> Arc<PermSnapshot> {
    Arc::new(PermSnapshot::from_nodes(nodes.iter().copied()))
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, NAME);
    c.sync(&mut srv, 4);
    (srv, c)
}

fn grant(srv: &mut TestServer, perms: Arc<PermSnapshot>) {
    srv.server.set_player_perms(offline_uuid(NAME), Some(Arc::unwrap_or_clone(perms)));
    srv.tick();
}

/// The literal names directly under the tree's root (the commands the client can type).
fn root_names(tree: &up::Commands) -> Vec<String> {
    let root = &tree.entries[tree.root_index as usize];
    root.children
        .iter()
        .map(|&c| match &tree.entries[c as usize].stub {
            up::CommandNodeStub::Literal { name } => name.clone(),
            _ => String::new(),
        })
        .collect()
}

#[test]
fn a_non_op_without_the_node_neither_sees_nor_runs_gamemode() {
    let (mut srv, c) = boot();
    let eid = c.eid;
    let tree = c.commands.clone().expect("join sends the command tree");
    assert!(!root_names(&tree).iter().any(|n| n == "gamemode"), "a non-op must not see /gamemode");

    let before = srv.player(NAME).gamemode;
    let out = srv.server.run_command(Some(eid), NAME, "gamemode creative", 0);
    assert!(out.contains("Unknown or incomplete command"), "{out}");
    assert_eq!(srv.player(NAME).gamemode, before, "the refused command changes nothing");
}

#[test]
fn a_non_op_granted_the_node_sees_and_runs_gamemode_only() {
    let (mut srv, mut c) = boot();
    let eid = c.eid;
    grant(&mut srv, resolved(&[("minecraft.command.gamemode", true)]));
    // The tree is resent on a permission-level change; the grant itself is live for dispatch.
    srv.server.send_permission_level(eid);
    c.sync(&mut srv, 2);
    let tree = c.commands.clone().expect("the level change sends ClientboundCommands");
    assert!(root_names(&tree).iter().any(|n| n == "gamemode"), "a granted non-op must see /gamemode");
    assert!(!root_names(&tree).iter().any(|n| n == "weather"), "the grant covers gamemode only");

    let out = srv.server.run_command(Some(eid), NAME, "gamemode creative", 0);
    assert!(!out.contains("Unknown"), "{out}");
    assert_eq!(srv.player(NAME).gamemode, 1, "the granted non-op switched to creative");

    // An op-2 root outside the granted node stays refused.
    let out = srv.server.run_command(Some(eid), NAME, "weather clear", 0);
    assert!(out.contains("Unknown or incomplete command"), "{out}");
}

#[test]
fn a_wildcard_grant_resolves_like_any_other_node() {
    let (mut srv, c) = boot();
    let eid = c.eid;
    grant(&mut srv, resolved(&[("minecraft.command.*", true)]));
    let out = srv.server.run_command(Some(eid), NAME, "gamemode spectator", 0);
    assert!(!out.contains("Unknown"), "{out}");
    assert_eq!(srv.player(NAME).gamemode, 3);
}

#[test]
fn console_without_an_op_level_is_still_refused() {
    let (mut srv, _c) = boot();
    let out = srv.server.run_command(None, "rcon", "gamemode creative", 0);
    assert!(out.contains("Unknown or incomplete command"), "{out}");
}

/// Paper's `minecraft.command.selector` (and the `minecraft.command.*` wildcard that covers it) lets a source below op 2
/// use entity selectors: `EntitySelectorParser.allowSelectors` is `CommandSourceStack.hasPermission(2, …)` on the
/// `COMMANDS_ENTITY_SELECTORS` permission (`EntityArgument`, `EntitySelector.checkPermissions`).
#[test]
fn a_non_op_with_the_selector_node_may_use_selectors_on_granted_commands() {
    let (mut srv, mut c) = boot();
    let eid = c.eid;
    grant(&mut srv, resolved(&[("minecraft.command.teleport", true), ("minecraft.command.selector", true)]));
    srv.server.send_permission_level(eid);
    c.sync(&mut srv, 2);
    let out = srv.server.run_command(Some(eid), NAME, "msg @a hi", 0);
    assert!(!out.contains("Selector not allowed") && !out.contains("Unknown"), "/msg @a: {out}");
    let out = srv.server.run_command(Some(eid), NAME, "tp @p", 0);
    assert!(!out.contains("Selector not allowed") && !out.contains("Unknown"), "/tp @p: {out}");
}

#[test]
fn a_granted_command_without_the_selector_node_is_refused_the_selector() {
    let (mut srv, mut c) = boot();
    let eid = c.eid;
    grant(&mut srv, resolved(&[("minecraft.command.teleport", true)]));
    srv.server.send_permission_level(eid);
    c.sync(&mut srv, 2);
    // `teleport` has two argument branches that read the first token (`targets`, a selector, and a coordinate `location`):
    // both reject `@p` with the gate on, so Brigadier reports two exceptions and `Commands.getParseException` falls back to
    // `command.unknown.argument` ("Incorrect argument for command"), not the selector's own message (`Commands`).
    let out = srv.server.run_command(Some(eid), NAME, "tp @p", 0);
    assert!(out.contains("Incorrect argument for command"), "/tp @p: {out}");
    let out = srv.server.run_command(Some(eid), NAME, "msg @a hi", 0);
    assert!(out.contains("Selector not allowed"), "/msg @a: {out}");
}

#[test]
fn a_wildcard_grant_allows_selectors_and_the_commands_it_covers() {
    let (mut srv, mut c) = boot();
    let eid = c.eid;
    grant(&mut srv, resolved(&[("minecraft.command.*", true)]));
    srv.server.send_permission_level(eid);
    c.sync(&mut srv, 2);
    let out = srv.server.run_command(Some(eid), NAME, "msg @a hi", 0);
    assert!(!out.contains("Selector not allowed") && !out.contains("Unknown"), "/msg @a: {out}");
    let out = srv.server.run_command(Some(eid), NAME, "tp @p", 0);
    assert!(!out.contains("Selector not allowed") && !out.contains("Unknown"), "/tp @p: {out}");
}

/// The completion a non-op gets for `msg @` follows the same permission: the selectors are offered only with the node.
#[test]
fn selector_completion_follows_the_selector_node() {
    let (srv, _c) = boot();
    let with = resolved(&[("minecraft.command.selector", true)]);
    let without = resolved(&[("minecraft.command.teleport", true)]);
    let offered = |perms: &PermSnapshot| {
        let src = srv.server.commands().source(0, Some(perms));
        let answer = beichen_server::command::suggest::suggest_source(&srv.server, "msg @", 0, &src).expect("a reply");
        answer.suggestions.iter().map(|s| s.text.clone()).collect::<Vec<String>>()
    };
    assert!(offered(&with).iter().any(|t| t == "@a"), "the selector node offers @a");
    assert!(!offered(&without).iter().any(|t| t == "@a"), "no selector node offers no @a");
}

#[test]
fn a_grant_that_arrives_after_join_resends_the_tree_by_itself() {
    let (mut srv, mut c) = boot();
    assert!(!root_names(c.commands.as_ref().expect("join tree")).iter().any(|n| n == "gamemode"));
    // No `send_permission_level` call: the snapshot change alone must resend the tree.
    grant(&mut srv, resolved(&[("minecraft.command.gamemode", true)]));
    c.sync(&mut srv, 2);
    let tree = c.commands.clone().expect("a changed snapshot resends ClientboundCommands");
    assert!(root_names(&tree).iter().any(|n| n == "gamemode"), "the granted root appears without a manual resend");

    // A refresh that resolves to the same snapshot sends no tree.
    c.clear_journal();
    grant(&mut srv, resolved(&[("minecraft.command.gamemode", true)]));
    c.sync(&mut srv, 2);
    assert!(c.all::<up::Commands>().is_empty(), "an unchanged snapshot resends nothing");
}

#[test]
fn an_exact_node_beats_a_wildcard_grant() {
    let (mut srv, mut c) = boot();
    let eid = c.eid;
    // `*` grants every root, but the exact `minecraft.command.stop = false` node wins over it (LuckPerms order).
    grant(
        &mut srv,
        resolved(&[("*", true), ("minecraft.command.stop", false)]),
    );
    c.sync(&mut srv, 2);
    let tree = c
        .commands
        .clone()
        .expect("a changed snapshot resends ClientboundCommands");
    assert!(
        !root_names(&tree).iter().any(|n| n == "stop"),
        "the exact false node hides /stop from the tree"
    );
    assert!(
        root_names(&tree).iter().any(|n| n == "gamemode"),
        "the wildcard still shows the other roots"
    );

    let out = srv.server.run_command(Some(eid), NAME, "stop", 0);
    assert!(out.contains("Unknown or incomplete command"), "{out}");

    let out = srv
        .server
        .run_command(Some(eid), NAME, "gamemode creative", 0);
    assert!(!out.contains("Unknown"), "{out}");
    assert_eq!(
        srv.player(NAME).gamemode,
        1,
        "the wildcard-granted non-op switched to creative"
    );
}

/// A line that never reached an executor: the parser's two refusals (`Commands.getParseException`). A subnode the
/// source's permission does not reach is `Incorrect argument for command` at the reader's cursor, as brigadier
/// reports an unknown argument under a usable root.
fn refused(out: &str) -> bool {
    out.contains("Unknown or incomplete command") || out.contains("Incorrect argument for command")
}

/// A root grant opens the root and the descendants vanilla writes no `.requires` on, but NOT the inner nodes that
/// carry their own requirement, as Paper checks them: Paper's `PermissionProviderCheck` patch ORs the Bukkit node
/// only on the command root, so `/datapack create`'s `LEVEL_OWNERS` (`DataPackCommand`) and `/random reset`'s
/// `LEVEL_GAMEMASTERS` (`RandomCommand`) fall back to the vanilla level for any non-op.
#[test]
fn a_root_grant_does_not_open_datapack_create_to_a_non_op() {
    let (mut srv, c) = boot();
    let eid = c.eid;
    grant(&mut srv, resolved(&[("minecraft.command.datapack", true)]));
    // The root and its ungated subtree answer (`enable`/`disable`/`list` carry no `.requires` in vanilla,
    // `DataPackCommand`).
    let out = srv.server.run_command(Some(eid), NAME, "datapack list", 0);
    assert!(!out.contains("Unknown"), "granted root: {out}");
    let out = srv.server.run_command(Some(eid), NAME, "datapack disable vanilla", 0);
    // The ungated subtree runs: `Unknown data pack` is the command's own answer, not a refusal.
    assert!(!refused(&out), "ungated subtree under the grant: {out}");
    // `create` is LEVEL_OWNERS on its own node (`DataPackCommand`): no `.requires`-less descent opens it.
    let out = srv.server.run_command(Some(eid), NAME, "datapack create mine {}", 0);
    assert!(refused(&out), "create must stay refused: {out}");
    assert!(
        !std::path::Path::new(&srv.server.core.config.world_dir).join("datapacks/mine").exists(),
        "the refused create wrote no pack"
    );
}

#[test]
fn a_root_grant_does_not_open_random_reset_but_roll_still_answers() {
    let (mut srv, c) = boot();
    let eid = c.eid;
    grant(&mut srv, resolved(&[("minecraft.command.random", true)]));
    // `/random roll` is level 0 (`RandomCommand`, `122-138`): the grant changes nothing for it.
    let out = srv.server.run_command(Some(eid), NAME, "random roll 1..5", 0);
    assert!(!out.contains("Unknown"), "roll: {out}");
    // `/random reset` carries `.requires(LEVEL_GAMEMASTERS)` on the literal (`RandomCommand`).
    let out = srv.server.run_command(Some(eid), NAME, "random reset *", 0);
    assert!(refused(&out), "reset must stay refused: {out}");
    // Paper gives `reset` its own Bukkit node (`minecraft.command.random.reset`, Paper's RandomCommand patch):
    // an explicit grant of the child node opens it at any op level.
    grant(
        &mut srv,
        resolved(&[("minecraft.command.random", true), ("minecraft.command.random.reset", true)]),
    );
    let out = srv.server.run_command(Some(eid), NAME, "random reset *", 0);
    assert!(!out.contains("Unknown"), "the child grant opens reset: {out}");
}

#[test]
fn the_wire_tree_hides_the_inner_requires_nodes_a_grant_does_not_open() {
    let (mut srv, mut c) = boot();
    let eid = c.eid;
    grant(&mut srv, resolved(&[("minecraft.command.datapack", true)]));
    srv.server.send_permission_level(eid);
    c.sync(&mut srv, 2);
    let tree = c.commands.clone().expect("the level change sends ClientboundCommands");
    // `datapack` itself is in the tree, but walking it never reaches a `create` literal
    // (`fillUsableCommands` skips nodes whose own check fails, `Commands`).
    fn walk(tree: &up::Commands, at: usize, out: &mut Vec<String>) {
        for &child in &tree.entries[at].children {
            if let up::CommandNodeStub::Literal { name } = &tree.entries[child as usize].stub {
                out.push(name.clone());
            }
            walk(tree, child as usize, out);
        }
    }
    let mut literals = Vec::new();
    walk(&tree, tree.root_index as usize, &mut literals);
    assert!(literals.iter().any(|n| n == "datapack"), "the granted root is visible: {literals:?}");
    assert!(!literals.iter().any(|n| n == "create"), "create stays hidden: {literals:?}");
}

#[test]
fn an_op_keeps_random_reset_without_any_grant() {
    let (mut srv, c) = boot();
    let eid = c.eid;
    let out = srv.server.run_command(Some(eid), NAME, "random reset *", 2);
    assert!(!out.contains("Unknown"), "a gamemaster keeps the vanilla level: {out}");
}

/// Paper's `VanillaCommandWrapper.getPermission` de-redirects (`tp` → `teleport`): the Bukkit node is the target's
/// name, so `minecraft.command.tp` grants nothing and `minecraft.command.teleport` opens `/tp`.
#[test]
fn a_grant_on_a_redirect_alias_name_opens_nothing() {
    let (mut srv, c) = boot();
    let eid = c.eid;
    grant(&mut srv, resolved(&[("minecraft.command.tp", true)]));
    let out = srv.server.run_command(Some(eid), NAME, "tp 0 200 0", 0);
    assert!(out.contains("Unknown"), "minecraft.command.tp grants nothing: {out}");
    grant(&mut srv, resolved(&[("minecraft.command.teleport", true)]));
    let out = srv.server.run_command(Some(eid), NAME, "tp 0 200 0", 0);
    assert!(!out.contains("Unknown"), "minecraft.command.teleport opens /tp: {out}");
}

/// A plugin-style gated root (`Dispatcher::permission`) at op 4: a viewer below op 4 sees and runs it only when it holds
/// `perm`, and its handler answers `out`.
fn gated_root(srv: &mut TestServer, name: &str, perm: &str, out: &'static str) {
    let n = srv.server.commands_mut().literal(name);
    srv.server.commands_mut().mark_executable(n);
    srv.server.commands_mut().on(n, 4, move |ctx| {
        ctx.output.push(out.to_string());
        Ok(())
    });
    srv.server.commands_mut().permission(n, perm);
}

/// A command handler that re-enters dispatch (the plugin pattern) must parse
/// against the live tree checked out by its outer dispatch, while permissions
/// still come from the nested source rather than inheriting the outer op level.
#[test]
fn reentrant_dispatch_uses_live_tree_with_nested_source_permissions() {
    let (mut srv, c) = boot();
    let eid = c.eid;
    gated_root(&mut srv, "reentrantinner", "probe.reentrant.inner", "inner-ran");
    let outer = srv.server.commands_mut().literal("reentrantouter");
    srv.server.commands_mut().mark_executable(outer);
    srv.server.commands_mut().on(outer, 0, move |ctx| {
        let nested = ctx.server.run_command_as(ctx.player, NAME, "reentrantinner", 0);
        ctx.output.push(nested);
        Ok(())
    });

    let denied = srv.server.run_command(Some(eid), NAME, "reentrantouter", 4);
    assert!(denied.contains("Unknown or incomplete command"), "nested op 0 must stay refused despite outer op 4: {denied}");
    assert!(!denied.contains("inner-ran"), "{denied}");

    grant(&mut srv, resolved(&[("probe.reentrant.inner", true)]));
    let granted = srv.server.run_command(Some(eid), NAME, "reentrantouter", 4);
    assert!(granted.contains("inner-ran"), "the nested source's own grant must open the live tree: {granted}");
}

/// A `*` grant (the usual owner/admin LuckPerms grant) answers every gated root its other nodes do not deny, in the
/// tree and at dispatch, as LuckPerms' `WildcardProcessor` does on Paper with `apply-wildcards: true`.
#[test]
fn a_root_wildcard_holder_sees_and_runs_every_gated_root() {
    let (mut srv, mut c) = boot();
    let eid = c.eid;
    gated_root(&mut srv, "invsee", "invseeplusplus.invsee", "invsee-ran");
    gated_root(&mut srv, "uhcprobe", "beichen.host", "host-ran");
    gated_root(&mut srv, "wandprobe", "worldedit.wand", "wand-ran");
    grant(&mut srv, resolved(&[("*", true)]));
    srv.server.send_permission_level(eid);
    c.sync(&mut srv, 2);
    let roots = root_names(c.commands.as_ref().expect("the level change sends ClientboundCommands"));
    for name in ["invsee", "uhcprobe", "wandprobe"] {
        assert!(roots.iter().any(|n| n == name), "a `*` holder must see /{name}: {roots:?}");
    }
    for (line, ran) in [("invsee", "invsee-ran"), ("uhcprobe", "host-ran"), ("wandprobe", "wand-ran")] {
        let out = srv.server.run_command(Some(eid), NAME, line, 0);
        assert!(out.contains(ran), "a `*` holder must run /{line}: {out}");
    }
}

/// An explicit `false` on a vanilla root's own `minecraft.command.<root>` node beats the root `*` grant, in the tree and
/// at dispatch; another gated root the `*` grant covers stays. (A child gated by `Dispatcher::permission` under a root
/// that `*` grants is reachable through that root, so the explicit verdict on the child cannot close it; plugin
/// manifest gates are ANDed with the tree and dispatch instead, see `plugin_invsee`.)
#[test]
fn an_explicit_deny_beats_the_root_wildcard_on_a_vanilla_root() {
    let (mut srv, mut c) = boot();
    let eid = c.eid;
    gated_root(&mut srv, "wandprobe", "worldedit.wand", "wand-ran");
    grant(&mut srv, resolved(&[("*", true), ("minecraft.command.gamemode", false)]));
    srv.server.send_permission_level(eid);
    c.sync(&mut srv, 2);
    let roots = root_names(c.commands.as_ref().expect("the level change sends ClientboundCommands"));
    assert!(!roots.iter().any(|n| n == "gamemode"), "the explicit deny hides /gamemode: {roots:?}");
    assert!(roots.iter().any(|n| n == "wandprobe"), "`*` still grants /wandprobe: {roots:?}");

    let before = srv.player(NAME).gamemode;
    let out = srv.server.run_command(Some(eid), NAME, "gamemode creative", 0);
    assert!(out.contains("Unknown or incomplete command"), "{out}");
    assert_eq!(srv.player(NAME).gamemode, before, "the refused command changes nothing");
    let out = srv.server.run_command(Some(eid), NAME, "wandprobe", 0);
    assert!(out.contains("wand-ran"), "{out}");
}

/// `run_command` swaps in the placeholder dispatcher while a command runs and restores the real tree before it flushes
/// the deferred resends. A hide-node inside that window must leave the client the full tree minus the hidden root.
#[test]
fn a_hide_node_during_a_command_run_leaves_the_full_tree() {
    let (mut srv, mut c) = boot();
    let eid = c.eid;
    grant(&mut srv, resolved(&[("minecraft.command.gamemode", true)]));
    srv.server.send_permission_level(eid);
    c.sync(&mut srv, 2);
    let before = root_names(c.commands.as_ref().expect("the level change sends ClientboundCommands"));
    assert!(before.iter().any(|n| n == "gamemode"), "{before:?}");

    let real = std::mem::replace(srv.server.commands_mut(), Dispatcher::default());
    srv.server.set_command_hidden(eid, &["gamemode".to_string()], true);
    *srv.server.commands_mut() = real;
    // Any command run ends by flushing the deferred resend.
    srv.server.run_command(Some(eid), NAME, "list", 0);
    c.sync(&mut srv, 2);

    let after = root_names(c.commands.as_ref().expect("the flush sends ClientboundCommands"));
    assert!(!after.is_empty(), "the empty placeholder tree reached the client");
    let expected: Vec<String> = before.into_iter().filter(|n| n != "gamemode").collect();
    assert_eq!(after, expected, "the full tree minus the hidden root");
}

/// Paper's `minecraft.command.<name>` exists only for vanilla commands (`VanillaCommandWrapper`), so a grant of
/// `minecraft.command.pregen` (a server-native root) opens nothing: `/pregen` stays behind its own `beichen.pregen`
/// node, and the grant under the root's name is refused.
#[test]
fn a_vanilla_name_grant_on_a_server_native_root_opens_nothing() {
    for node in ["minecraft.command.pregen", "minecraft.command.*"] {
        let (mut srv, mut c) = boot();
        let eid = c.eid;
        grant(&mut srv, resolved(&[(node, true)]));
        srv.server.send_permission_level(eid);
        c.sync(&mut srv, 2);
        let roots = root_names(c.commands.as_ref().expect("the level change sends ClientboundCommands"));
        assert!(!roots.iter().any(|n| n == "pregen"), "{node} must not show /pregen: {roots:?}");
        let out = srv.server.run_command(Some(eid), NAME, "pregen progress", 0);
        assert!(out.contains("Unknown or incomplete command"), "{node} must not run /pregen: {out}");
    }
}

/// `*` is the LuckPerms root wildcard: it opens `/pregen` through the root's own `beichen.pregen` node, as it did before.
#[test]
fn a_root_wildcard_opens_pregen_through_its_own_node() {
    let (mut srv, mut c) = boot();
    let eid = c.eid;
    grant(&mut srv, resolved(&[("*", true)]));
    srv.server.send_permission_level(eid);
    c.sync(&mut srv, 2);
    let roots = root_names(c.commands.as_ref().expect("the level change sends ClientboundCommands"));
    assert!(roots.iter().any(|n| n == "pregen"), "`*` must show /pregen: {roots:?}");
    let out = srv.server.run_command(Some(eid), NAME, "pregen progress", 0);
    assert!(!out.contains("Unknown"), "`*` must run /pregen: {out}");
}

/// An explicit `beichen.pregen=false` beats the root `*` for `/pregen`: the root is hidden and refused, because the
/// `*` grant no longer reaches a server-native root through `minecraft.command.pregen`.
#[test]
fn a_pregen_deny_beats_the_root_wildcard() {
    let (mut srv, mut c) = boot();
    let eid = c.eid;
    grant(&mut srv, resolved(&[("*", true), ("beichen.pregen", false)]));
    srv.server.send_permission_level(eid);
    c.sync(&mut srv, 2);
    let roots = root_names(c.commands.as_ref().expect("the level change sends ClientboundCommands"));
    assert!(!roots.iter().any(|n| n == "pregen"), "the deny hides /pregen: {roots:?}");
    let out = srv.server.run_command(Some(eid), NAME, "pregen progress", 0);
    assert!(out.contains("Unknown or incomplete command"), "the deny refuses /pregen: {out}");
    let out = srv.server.run_command(Some(eid), NAME, "pregenerate progress", 0);
    assert!(out.contains("Unknown or incomplete command"), "the deny refuses the /pregenerate alias: {out}");
}

/// `/viewdistance` is a server-native root gated on `beichen.viewdistance` (or OP level 2):
/// `minecraft.command.viewdistance` / `minecraft.command.*` open nothing, `beichen.viewdistance=true`
/// opens it for a non-op player, and `beichen.viewdistance=false` beats `*`.
#[test]
fn viewdistance_permission_node_gates_server_native_root() {
    for node in ["minecraft.command.viewdistance", "minecraft.command.*"] {
        let (mut srv, mut c) = boot();
        let eid = c.eid;
        grant(&mut srv, resolved(&[(node, true)]));
        srv.server.send_permission_level(eid);
        c.sync(&mut srv, 2);
        let roots = root_names(c.commands.as_ref().expect("the level change sends ClientboundCommands"));
        assert!(!roots.iter().any(|n| n == "viewdistance"), "{node} must not show /viewdistance: {roots:?}");
        let out = srv.server.run_command(Some(eid), NAME, "viewdistance", 0);
        assert!(out.contains("Unknown or incomplete command"), "{node} must not run /viewdistance: {out}");
    }

    let (mut srv, mut c) = boot();
    let eid = c.eid;
    grant(&mut srv, resolved(&[("beichen.viewdistance", true)]));
    srv.server.send_permission_level(eid);
    c.sync(&mut srv, 2);
    let roots = root_names(c.commands.as_ref().expect("the level change sends ClientboundCommands"));
    assert!(roots.iter().any(|n| n == "viewdistance"), "`beichen.viewdistance` must show /viewdistance: {roots:?}");
    let out = srv.server.run_command(Some(eid), NAME, "viewdistance 6", 0);
    assert!(!out.contains("Unknown"), "`beichen.viewdistance` must run /viewdistance: {out}");
    assert_eq!(srv.server.core.config.view_distance, 6);

    grant(&mut srv, resolved(&[("*", true), ("beichen.viewdistance", false)]));
    srv.server.send_permission_level(eid);
    c.sync(&mut srv, 2);
    let roots = root_names(c.commands.as_ref().expect("the level change sends ClientboundCommands"));
    assert!(!roots.iter().any(|n| n == "viewdistance"), "explicit deny must hide /viewdistance: {roots:?}");
    let out = srv.server.run_command(Some(eid), NAME, "viewdistance 4", 0);
    assert!(out.contains("Unknown or incomplete command"), "explicit deny must refuse /viewdistance: {out}");
    assert_eq!(srv.server.core.config.view_distance, 6);
}
