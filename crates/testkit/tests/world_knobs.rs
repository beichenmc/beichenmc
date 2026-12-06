//! Per-world knob overrides (`worlds:` in a profile's `beichenmc.yml`) reach
//! the world they name and nothing else. `test-worlds.yml` sets the global
//! `item-despawn-rate` to 1200, the nether's to 100 and the end's to 200; the
//! overworld has no entry, so its items keep the global value.
//!
//! A level with no player stops ticking its entities after 300 empty ticks
//! (`ServerLevel`), so the nether and the end are checked inside that
//! window; the overworld has a connected player and is checked past its limit.

use std::path::{Path, PathBuf};

use beichen_player::entity::store::EntityKind;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::ChunkPos;

const NETHER: LevelId = LevelId(1);
const END: LevelId = LevelId(2);
const PLAYER: &str = "WorldKnobs";
const STONE_ITEM: &str = "{Item:{id:\"minecraft:stone\",count:1}}";

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles")
}

/// A force-loaded stone floor at y=100 in `dim`, the same set-up as
/// `attack_other_level`'s nether floor, so a dropped item rests on it.
fn floor(srv: &mut TestServer, level: LevelId, dim: &str) {
    let chunk = ChunkPos::new(0, 0);
    srv.server.level_mut(level).world.request_load(chunk);
    srv.tick_until("the chunk is resident", beichen_testkit::IO_WAIT_TICKS, |s| {
        s.level(level).world.chunks.contains_key(&chunk)
    });
    let out = srv.cmd(&format!("execute in {dim} run forceload add 0 0 15 15"));
    assert!(!out.contains("Failed") && !out.contains("Unknown"), "forceload in {dim}: {out}");
    let out = srv.cmd(&format!("execute in {dim} run fill 0 100 0 15 100 15 minecraft:stone"));
    assert!(out.contains("filled"), "floor must land in {dim}: {out}");
}

/// Live item-entity eids of `level`.
fn items_in(srv: &TestServer, level: LevelId) -> Vec<i32> {
    srv.server
        .level(level)
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind == EntityKind::Item)
        .map(|e| e.eid)
        .collect()
}

/// Summons one stone item in `dim` at (`x`, `y`, `z`) and returns its eid.
fn drop_in(srv: &mut TestServer, level: LevelId, dim: &str, x: f64, y: f64, z: f64) -> i32 {
    let before = items_in(srv, level);
    let out = srv.cmd(&format!(
        "execute in {dim} run summon minecraft:item {x:.1} {y:.1} {z:.1} {STONE_ITEM}"
    ));
    assert!(out.contains("Summoned"), "summon in {dim}: {out}");
    items_in(srv, level)
        .into_iter()
        .find(|eid| !before.contains(eid))
        .expect("the summoned item entity")
}

fn alive(srv: &TestServer, eid: i32) -> bool {
    srv.server.entity_of(eid).is_some_and(|e| !e.removed)
}

#[test]
fn each_world_despawns_its_items_at_its_own_rate() {
    let mut srv = TestServer::with_profile_dir("test-worlds", fixtures_dir()).expect("boot test-worlds");
    assert_eq!(
        srv.server.level_knobs(LevelId::OVERWORLD).spigot.item_despawn_rate,
        1200,
        "the overworld has no entry and keeps the global value"
    );
    assert_eq!(srv.server.level_knobs(NETHER).spigot.item_despawn_rate, 100);
    assert_eq!(srv.server.level_knobs(END).spigot.item_despawn_rate, 200);

    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, PLAYER);
    srv.tp(PLAYER, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    floor(&mut srv, NETHER, "minecraft:the_nether");
    floor(&mut srv, END, "minecraft:the_end");
    let nether = drop_in(&mut srv, NETHER, "minecraft:the_nether", 2.5, 101.5, 2.5);
    let end = drop_in(&mut srv, END, "minecraft:the_end", 2.5, 101.5, 2.5);
    let over = drop_in(&mut srv, LevelId::OVERWORLD, "minecraft:overworld", 8.5, 202.5, 8.5);

    srv.tick_n(60);
    assert!(alive(&srv, nether) && alive(&srv, end) && alive(&srv, over), "all three items are fresh");

    srv.tick_n(90); // t = 150
    assert!(!alive(&srv, nether), "the nether's rate of 100 removes its item by t=150");
    assert!(alive(&srv, end), "the end's rate of 200 keeps its item at t=150");
    assert!(alive(&srv, over), "the overworld keeps the global 1200 at t=150");

    srv.tick_n(100); // t = 250
    assert!(!alive(&srv, end), "the end's rate of 200 removes its item by t=250");
    assert!(alive(&srv, over), "the overworld item is still there at t=250");

    srv.tick_n(1000); // t = 1250
    assert!(!alive(&srv, over), "the overworld item despawns after the global 1200 ticks");
    drop(c);
}
