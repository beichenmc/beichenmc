//! End-to-end runtime `/plugin list|load|reload|unload` hot-management test
//! against the real `probe` WASM guest and a live `FakeClient`.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;

const NAME: &str = "HotReloadAdmin";

fn command_literals(pkt: &up::Commands) -> Vec<String> {
    pkt.entries
        .iter()
        .filter_map(|e| match &e.stub {
            up::CommandNodeStub::Literal { name } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn plugin_command_hot_loads_reloads_and_unloads_with_live_command_tree_sync() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let built = ["release", "debug"].into_iter().any(|p| {
        beichen_testkit::plugin_wasm_dir(&root)
            .join(p)
            .join("probe.wasm")
            .is_file()
    });
    if !built {
        assert!(
            std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(),
            "build the probe guest"
        );
        eprintln!("skipping: probe.wasm absent");
        return;
    }

    let mut srv = TestServer::with_profile("probe").expect("probe profile");
    let plugins_dir = srv
        .server
        .core()
        .config
        .plugins_dir
        .clone()
        .expect("probe profile stages plugins_dir");
    let probe_wasm = plugins_dir.join("probe.wasm");
    let staged_wasm = plugins_dir.parent().unwrap().join("probe.wasm.staged");
    std::fs::rename(&probe_wasm, &staged_wasm).expect("stage probe.wasm outside plugins_dir");

    // 1. Boot with 0 plugins in `plugins_dir`: `PluginGame` must still wrap so
    //    `/plugin load` works without a server restart.
    beichen_server::plugins::install(&mut srv.server);
    srv.setup_platform();
    let mut client = FakeClient::connect(&mut srv, NAME);
    srv.tp(NAME, 0.5, 201.0, 0.5);
    client.sync(&mut srv, 3);

    assert_eq!(srv.cmd("plugin list").trim(), "Loaded plugins (0): none");
    assert!(
        srv.server.commands().root_of("probe").is_none(),
        "probe command must not exist before hot-load"
    );

    // Non-OP players (level 0 and level 2) cannot run `/plugin` (OP level 4 required).
    let non_op = srv.server.run_command(Some(client.eid), NAME, "plugin list", 0);
    assert!(
        !non_op.contains("Loaded plugins"),
        "level-0 player must not run /plugin: {non_op}"
    );
    let op2 = srv.server.run_command(Some(client.eid), NAME, "plugin list", 2);
    assert!(
        !op2.contains("Loaded plugins"),
        "level-2 player must not run /plugin: {op2}"
    );

    // Path traversal is rejected.
    let traversal = srv.cmd("plugin load ../probe");
    assert!(
        traversal.contains("Invalid plugin name"),
        "traversal must be rejected: {traversal}"
    );

    // 2. Drop `probe.wasm` into `plugins_dir` and hot-load it live.
    //    `portal_trusted` must be cleared on load/reload/unload/trap retirement
    //    even if `EventKind::Portal` stays enabled in the server listen mask.
    srv.server
        .players_mut()
        .portal_trusted
        .insert(client.eid);
    std::fs::copy(&staged_wasm, &probe_wasm).expect("restore probe.wasm");
    client.clear_journal();
    let load_out = srv.cmd("plugin load probe");
    assert!(
        load_out.contains("Loaded plugin 'probe'"),
        "expected hot-load success, got: {load_out}"
    );
    assert!(
        !srv.server.players().portal_trusted.contains(&client.eid),
        "/plugin load must clear portal_trusted"
    );
    assert!(
        srv.server.commands().root_of("probe").is_some(),
        "Dispatcher must retain rebuilt plugin command root after run_command returns"
    );
    client.sync(&mut srv, 1);
    let tree_after_load = client
        .last::<up::Commands>()
        .expect("online client must receive updated Commands packet on hot-load");
    assert!(
        command_literals(&tree_after_load).iter().any(|n| n == "probe"),
        "updated command tree must advertise /probe"
    );

    let list_out = srv.cmd("plugin list");
    assert!(
        list_out.contains("Loaded plugins (1):") && list_out.contains("- probe [enabled]"),
        "unexpected /plugin list output: {list_out}"
    );
    // Live guest responds to its manifest command.
    assert!(
        srv.cmd("probe drag allow").trim().is_empty()
            || !srv.cmd("probe drag").contains("Unknown"),
        "hot-loaded probe command must dispatch to guest"
    );

    // Duplicate load is refused cleanly.
    let dup = srv.cmd("plugin load probe");
    assert!(
        dup.contains("already loaded"),
        "duplicate load must fail cleanly: {dup}"
    );

    // 3. Corrupt artifact reload fails pre-validation and keeps the live plugin intact.
    std::fs::write(&probe_wasm, b"corrupt-not-wasm").expect("write corrupt wasm");
    let bad_reload = srv.cmd("plugin reload probe");
    assert!(
        bad_reload.contains("Reload aborted for 'probe' (live instance kept)"),
        "bad reload must preserve live plugin: {bad_reload}"
    );
    assert!(
        srv.server.commands().root_of("probe").is_some(),
        "live plugin command must remain registered after aborted reload"
    );
    assert!(
        srv.cmd("plugin list").contains("- probe [enabled]"),
        "live plugin must stay enabled after aborted reload"
    );

    // 4. Valid hot-reload replaces the plugin and broadcasts the refreshed tree.
    srv.server
        .players_mut()
        .portal_trusted
        .insert(client.eid);
    std::fs::copy(&staged_wasm, &probe_wasm).expect("restore valid probe.wasm");
    client.clear_journal();
    let reload_out = srv.cmd("plugin reload probe");
    assert!(
        reload_out.contains("Reloaded plugin 'probe'"),
        "expected hot-reload success, got: {reload_out}"
    );
    assert!(
        !srv.server.players().portal_trusted.contains(&client.eid),
        "/plugin reload must clear portal_trusted"
    );
    client.sync(&mut srv, 1);
    let tree_after_reload = client
        .last::<up::Commands>()
        .expect("online client must receive updated Commands packet on hot-reload");
    assert!(
        command_literals(&tree_after_reload).iter().any(|n| n == "probe"),
        "reloaded command tree must keep /probe"
    );

    // 5. Unload removes the plugin, strips its command root, and syncs clients.
    srv.server
        .players_mut()
        .portal_trusted
        .insert(client.eid);
    client.clear_journal();
    let unload_out = srv.cmd("plugin unload probe");
    assert!(
        unload_out.contains("Unloaded plugin 'probe'"),
        "expected unload success, got: {unload_out}"
    );
    assert!(
        !srv.server.players().portal_trusted.contains(&client.eid),
        "/plugin unload must clear portal_trusted"
    );
    assert!(
        srv.server.commands().root_of("probe").is_none(),
        "unloaded plugin command root must be removed from Dispatcher"
    );
    client.sync(&mut srv, 1);
    let tree_after_unload = client
        .last::<up::Commands>()
        .expect("online client must receive updated Commands packet on unload");
    assert!(
        !command_literals(&tree_after_unload).iter().any(|n| n == "probe"),
        "updated command tree must no longer advertise /probe after unload"
    );
    assert_eq!(srv.cmd("plugin list").trim(), "Loaded plugins (0): none");

    // 6. Reloading after unload reuses the slot cleanly.
    let reload_again = srv.cmd("plugin load probe");
    assert!(
        reload_again.contains("Loaded plugin 'probe'"),
        "re-loading after unload must succeed: {reload_again}"
    );
    assert!(srv.server.commands().root_of("probe").is_some());

    // A trap leaves the plugin listed for diagnosis, but not an active menu or
    // a routable command. A subsequent reload reinstates its command exactly once.
    srv.server.run_command(Some(client.eid), NAME, "probe guiopen 3 icon", 0);
    assert!(srv.player(NAME).open_menu.is_some());
    client.clear_journal();
    srv.cmd("probe trap");
    client.sync(&mut srv, 3);
    assert!(srv.cmd("plugin list").contains("- probe [disabled]"));
    assert!(srv.player(NAME).open_menu.is_none());
    assert!(srv.server.commands().root_of("probe").is_none());
    let tree = client.last::<up::Commands>().expect("a trap refreshes the command tree");
    assert!(!command_literals(&tree).iter().any(|name| name == "probe"));
    assert!(srv.cmd("plugin reload probe").contains("Reloaded plugin 'probe'"));
    assert!(srv.server.commands().root_of("probe").is_some());
}
