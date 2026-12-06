//! R95 — `world.snapshot-level-files` and its four siblings, against the REAL
//! server (not the host fake), driven through the `probe` guest.
//!
//! A guest creates a level, writes a block, snapshots the level's dimension
//! folder into its own data directory, breaks the block, unloads the level and
//! restores the snapshot; the level created again reads the block back, which
//! is only possible if the snapshot really copied the folder's region files.
//!
//! The probe's `snapshot`/`snapshots`/`rmsnapshot`/`restore`/`resetfiles`
//! subcommands answer one line each (`<call>=ok …` / `<call>=err:<reason>`),
//! and `unload` drops a level by key.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, ChunkPos};

const N: &str = "SnapBot";

/// The block the tests write into the level: inside chunk (0, 0).
const BLOCK: BlockPos = BlockPos::new(1, 70, 1);

/// Whether the `probe` guest was built. `xtask gate`'s `plugins` step builds
/// it; `xtask precheck` (and a bare `cargo test`) do not — so these tests skip
/// rather than fail there. `BEICHEN_REQUIRE_PLUGIN_WASM=1` turns the skip
/// into a failure for a run that must not silently pass.
fn probe_wasm() -> Option<std::path::PathBuf> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    ["release", "debug"]
        .into_iter()
        .map(|p| target.join(p).join("probe.wasm"))
        .find(|p| p.is_file())
}

/// Boot the `probe` profile and connect a player. `None` when the guest is
/// not built.
fn boot() -> Option<(TestServer, FakeClient)> {
    let wasm = match probe_wasm() {
        Some(p) => p,
        None => {
            assert!(
                std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(),
                "the probe guest is not built and BEICHEN_REQUIRE_PLUGIN_WASM is set: \
                 (cd plugins && cargo build --release -p probe)"
            );
            eprintln!("skipping: plugins/target/wasm32-wasip2/{{release,debug}}/probe.wasm absent");
            return None;
        }
    };
    let _ = wasm;
    let mut srv = TestServer::with_profile("probe").expect("boot the probe profile");
    // Load the staged guest: `TestServer` boots the server, the binary path
    // runs `plugins::install` itself.
    beichen_server::plugins::install(&mut srv.server);
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);
    Some((srv, c))
}

/// Run `probe <args>` as the player and hand back the reply line containing
/// `expect`.
fn probe(c: &mut FakeClient, srv: &mut TestServer, args: &str, expect: &str) -> String {
    let before = c.chat.len();
    c.command(srv, &format!("probe {args}"));
    c.until(srv, expect, 400, |c| {
        c.chat.iter().skip(before).any(|(_, m)| m.contains(expect))
    });
    c.chat
        .iter()
        .skip(before)
        .rev()
        .find(|(_, m)| m.contains(expect))
        .map(|(_, m)| m.clone())
        .unwrap_or_default()
}

/// The level's `region/` folder under `<world>/dimensions/<ns>/<path>` — the
/// folder the snapshot calls copy (`Server::add_level_spec`, `level.rs:1494-1516`).
fn level_region_dir(srv: &TestServer, namespace: &str, path: &str) -> std::path::PathBuf {
    srv.server
        .core.config
        .world_dir
        .join("dimensions")
        .join(namespace)
        .join(path)
        .join("region")
}

/// The `probe` guest's data directory (`<plugins_dir>/probe`), the root the
/// snapshot folders live under.
fn probe_data_dir(srv: &TestServer) -> std::path::PathBuf {
    srv.server
        .core.config
        .plugins_dir
        .clone()
        .expect("the probe profile stages its guest")
        .join("probe")
}

/// `world.create-level-typed` (void) and wait for chunk (0, 0) to be resident,
/// so a `probe set` has somewhere to land.
fn create_level(c: &mut FakeClient, srv: &mut TestServer, key: &str) {
    let out = probe(c, srv, &format!("typed {key} minecraft:the_end"), "typed ");
    assert!(
        out.contains(&format!("typed created={key}")),
        "the level is created under its key: {out}"
    );
    let id = srv
        .server
        .level_by_dimension(key)
        .unwrap_or_else(|| panic!("the level {key} is loaded"));
    let cp = ChunkPos::new(BLOCK.x >> 4, BLOCK.z >> 4);
    srv.server.level_mut(id).world.force_loaded.insert(cp);
    srv.server.level_mut(id).world.request_load(cp);
    srv.tick_until("the level chunk loads", 400, |s| {
        s.level(id).world.chunks.contains_key(&cp)
    });
}

/// The level's block at [`BLOCK`], read off the live server.
fn block_name(srv: &TestServer, key: &str) -> String {
    let id = srv
        .server
        .level_by_dimension(key)
        .expect("the level is loaded");
    srv.server
        .level(id)
        .world
        .block_state(BLOCK)
        .block()
        .name()
        .to_string()
}

/// Copy every file of `from` into `to` (the bundle tree a reset unpacks).
fn copy_files(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).expect("the bundle folder");
    for entry in std::fs::read_dir(from)
        .expect("the saved region folder")
        .flatten()
    {
        if entry.path().is_file() {
            std::fs::copy(entry.path(), to.join(entry.file_name())).expect("copy the region file");
        }
    }
}

/// Snapshot, break, unload, restore, create again: the block written before the
/// snapshot is back, which proves the region files were copied both ways. The
/// list, the loaded-level refusal and a `..` name are checked on the way, and
/// `remove` empties the list.
#[test]
fn a_level_folder_snapshot_round_trips_a_block() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    let key = "beichen:probe_snap";
    create_level(&mut c, &mut srv, key);

    let out = probe(
        &mut c,
        &mut srv,
        &format!("set {key} 1 70 1 minecraft:gold_block"),
        "set=",
    );
    assert!(
        out.contains("set=true"),
        "the block lands in the new level: {out}"
    );
    let out = probe(&mut c, &mut srv, &format!("get {key} 1 70 1"), "block=");
    assert!(
        out.contains("block=minecraft:gold_block"),
        "the guest reads it back: {out}"
    );

    let out = probe(
        &mut c,
        &mut srv,
        &format!("snapshot {key} lobby1"),
        "snapshot=",
    );
    assert!(out.contains("snapshot=ok"), "the snapshot is taken: {out}");
    let out = probe(&mut c, &mut srv, "snapshots", "snapshots=");
    assert!(
        out.contains("snapshots=1 names=lobby1"),
        "one snapshot, named as asked: {out}"
    );

    // Break the block: the level's folder now differs from the snapshot.
    let out = probe(
        &mut c,
        &mut srv,
        &format!("set {key} 1 70 1 minecraft:air"),
        "set=",
    );
    assert!(out.contains("set=true"), "the block is broken: {out}");
    let out = probe(&mut c, &mut srv, &format!("get {key} 1 70 1"), "block=");
    assert!(
        out.contains("block=minecraft:air"),
        "the level is empty where it stood: {out}"
    );

    // Restoring while the level is loaded is refused and writes nothing.
    let out = probe(
        &mut c,
        &mut srv,
        &format!("restore {key} lobby1"),
        "restore=",
    );
    assert!(
        out.contains("restore=err:"),
        "a loaded level is refused: {out}"
    );
    let out = probe(&mut c, &mut srv, &format!("get {key} 1 70 1"), "block=");
    assert!(
        out.contains("block=minecraft:air"),
        "the refused restore changed nothing: {out}"
    );

    // A name that is not one path component is refused.
    let out = probe(&mut c, &mut srv, &format!("snapshot {key} .."), "snapshot=");
    assert!(
        out.contains("snapshot=err:"),
        "a `..` name is refused: {out}"
    );
    // And so is a root dimension: its folder is not a plugin level's.
    let out = probe(
        &mut c,
        &mut srv,
        "snapshot minecraft:overworld root",
        "snapshot=",
    );
    assert!(
        out.contains("snapshot=err:"),
        "the overworld is refused: {out}"
    );

    let out = probe(&mut c, &mut srv, &format!("unload {key}"), "unload=");
    assert!(out.contains("unload=true"), "the level unloads: {out}");
    let out = probe(
        &mut c,
        &mut srv,
        &format!("restore {key} lobby1"),
        "restore=",
    );
    assert!(
        out.contains("restore=ok"),
        "the idle folder takes the snapshot: {out}"
    );

    // Created again over the restored folder, the level reads the block back.
    create_level(&mut c, &mut srv, key);
    srv.tick_until("the restored block loads", 400, |s| {
        s.level_by_dimension(key).is_some_and(|id| {
            s.level(id).world.block_state(BLOCK).block().name() == "minecraft:gold_block"
        })
    });
    assert_eq!(block_name(&srv, key), "minecraft:gold_block");

    let out = probe(&mut c, &mut srv, "rmsnapshot lobby1", "rmsnapshot=");
    assert!(
        out.contains("rmsnapshot=ok"),
        "the snapshot is removed: {out}"
    );
    let out = probe(&mut c, &mut srv, "snapshots", "snapshots=");
    assert!(
        out.contains("snapshots=0"),
        "the list is empty again: {out}"
    );
}

/// `reset-level-files-from-bundle`: the bundle tree (the level's own saved
/// region files, staged in the plugin's data directory) is copied over the
/// idle folder, so a block broken after the save comes back. A loaded level is
/// refused first, and a bundle that does not exist is refused without touching
/// the folder.
#[test]
fn a_bundle_reset_restores_the_saved_level_folder() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    let key = "beichen:probe_reset";
    create_level(&mut c, &mut srv, key);
    let out = probe(
        &mut c,
        &mut srv,
        &format!("set {key} 1 70 1 minecraft:gold_block"),
        "set=",
    );
    assert!(out.contains("set=true"), "the block lands: {out}");

    // Unload (the level saves its folder), then stage that folder's region
    // files as the bundle tree inside the guest's data directory.
    let out = probe(&mut c, &mut srv, &format!("unload {key}"), "unload=");
    assert!(out.contains("unload=true"), "the level unloads: {out}");
    let bundle = probe_data_dir(&srv).join("reset_bundle");
    copy_files(
        &level_region_dir(&srv, "beichen", "probe_reset"),
        &bundle.join("region"),
    );
    assert!(
        bundle.join("region").is_dir(),
        "the bundle tree holds region files"
    );

    // Change the folder again (a broken block) and try the reset while loaded.
    create_level(&mut c, &mut srv, key);
    let out = probe(
        &mut c,
        &mut srv,
        &format!("set {key} 1 70 1 minecraft:air"),
        "set=",
    );
    assert!(out.contains("set=true"), "the block is broken: {out}");
    let out = probe(
        &mut c,
        &mut srv,
        &format!("resetfiles {key} reset_bundle"),
        "resetfiles=",
    );
    assert!(
        out.contains("resetfiles=err:"),
        "a loaded level is refused: {out}"
    );
    let out = probe(&mut c, &mut srv, &format!("get {key} 1 70 1"), "block=");
    assert!(
        out.contains("block=minecraft:air"),
        "the refused reset changed nothing: {out}"
    );

    let out = probe(&mut c, &mut srv, &format!("unload {key}"), "unload=");
    assert!(
        out.contains("unload=true"),
        "the level unloads again: {out}"
    );
    let out = probe(
        &mut c,
        &mut srv,
        &format!("resetfiles {key} no_such_bundle"),
        "resetfiles=",
    );
    assert!(
        out.contains("resetfiles=err:"),
        "a missing bundle is refused: {out}"
    );
    let out = probe(
        &mut c,
        &mut srv,
        &format!("resetfiles {key} reset_bundle"),
        "resetfiles=",
    );
    assert!(
        out.contains("resetfiles=ok"),
        "the bundle is unpacked over the folder: {out}"
    );

    create_level(&mut c, &mut srv, key);
    srv.tick_until("the bundled block loads", 400, |s| {
        s.level_by_dimension(key).is_some_and(|id| {
            s.level(id).world.block_state(BLOCK).block().name() == "minecraft:gold_block"
        })
    });
    assert_eq!(block_name(&srv, key), "minecraft:gold_block");
}
