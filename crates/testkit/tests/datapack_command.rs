//! `/datapack list|enable|disable` (`DataPackCommand`): the persisted selection in
//! `data/minecraft/datapacks.json`, and enable/disable running the reload
//! (`ReloadCommand`) so the pack's functions appear and disappear.

use std::fs;
use std::path::Path;

use beichen_testkit::TestServer;

fn write_pack(world: &Path, name: &str, files: &[(&str, &str)]) {
    let root = world.join("datapacks").join(name);
    fs::create_dir_all(&root).expect("pack dir");
    fs::write(
        root.join("pack.mcmeta"),
        r#"{"pack":{"min_format":1,"max_format":200,"description":"datapack test"}}"#,
    )
    .expect("pack.mcmeta");
    for (rel, body) in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(path, body).expect("file");
    }
}

#[test]
fn list_enable_disable_switch_the_pack_and_reload() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "alpha",
        &[("data/test/function/alpha.mcfunction", "data modify storage test:out a set value 1\n")],
    );
    write_pack(
        &world,
        "beta",
        &[("data/test/function/beta.mcfunction", "data modify storage test:out b set value 1\n")],
    );
    // No saved selection yet: both packs are on (the pre-/datapack behaviour).
    srv.cmd("reload");
    assert!(srv.server.core.functions.has(&"test:alpha".parse().expect("id")), "alpha not loaded");
    let listed = srv.cmd("datapack list");
    assert!(listed.contains("alpha") && listed.contains("beta"), "initial list: {listed}");

    // `disable alpha` writes the selection and reloads: its function goes away.
    // The reply is the `modify.disable` line, then the reload line
    // (`ReloadCommand.reloadPacks`).
    let disabled = srv.cmd("datapack disable alpha");
    assert_eq!(disabled, "Disabling data pack alpha\nReloading!");
    assert!(srv.server.core.functions.has(&"test:beta".parse().expect("id")), "beta unloaded with alpha");
    assert!(!srv.server.core.functions.has(&"test:alpha".parse().expect("id")), "alpha still loaded");
    let enabled = srv.cmd("datapack list enabled");
    assert_eq!(enabled, "There are 1 data pack(s) enabled: beta");
    let available = srv.cmd("datapack list available");
    assert_eq!(available, "There are 1 data pack(s) available: alpha");

    // A second disable fails; an unknown pack fails.
    assert_eq!(srv.cmd("datapack disable alpha"), "Pack 'alpha' is not enabled!");
    assert_eq!(srv.cmd("datapack enable nope"), "Unknown data pack 'nope'");

    // `enable alpha` brings the function back.
    assert_eq!(srv.cmd("datapack enable alpha"), "Enabling data pack alpha\nReloading!");
    assert!(srv.server.core.functions.has(&"test:alpha".parse().expect("id")), "alpha not reloaded");
    assert_eq!(srv.cmd("datapack enable alpha"), "Pack 'alpha' is already enabled!");

    // The selection persisted for the next boot.
    let saved = fs::read_to_string(world.join("data/minecraft/datapacks.json")).expect("selection file");
    assert!(saved.contains("alpha") && saved.contains("beta"), "selection file: {saved}");
}

#[test]
fn create_makes_an_empty_pack_directory() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    let out = srv.cmd("datapack create fresh \"A fresh pack\"");
    assert_eq!(out, "Created new empty pack with name 'fresh'");
    assert!(world.join("datapacks/fresh/pack.mcmeta").is_file());
    assert!(world.join("datapacks/fresh/data").is_dir());
    let again = srv.cmd("datapack create fresh \"Again\"");
    assert_eq!(again, "Pack with name 'fresh' already exists");
    let bad = srv.cmd("datapack create bad/name \"Bad\"");
    assert_eq!(bad, "Invalid characters in new pack name 'bad/name'");
}
