//! Entity-origin item drops spawn where the entity is, in the entity's own level, with the
//! vanilla helper's semantics:
//! - `Entity.spawnAtLocation` (`Entity`): an `ItemEntity` at the FEET, no scatter,
//!   pickup delay 10 (`ItemEntity`). Sheep shears (`Sheep`, offset 1.0),
//!   chicken eggs (`Chicken`), and the mob loot and equipment death drops.
//! - `new ItemEntity(level, x, y, z, stack)`: the constructor's own velocity roll, no scatter.
//!
//! The earlier paths spawned these through `Block.popResource`'s scatter at the entity's centre,
//! or at the world origin for a non-player entity, so the item landed off the mob. A mob in the
//! Nether dropped into the overworld.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::ChunkPos;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "DropPos";
const NETHER: LevelId = LevelId(1);
/// `Entity.spawnAtLocation` is exact in x and z: any scatter moves the item off these.
const EPS: f64 = 1e-6;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn only_mob(srv: &TestServer, level: LevelId, type_name: &str) -> i32 {
    srv.server
        .level(level)
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == type_name)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("a {type_name} in {level:?}"))
}

/// Overworld item entities named `item`.
fn items_named(srv: &TestServer, item: &str) -> Vec<i32> {
    srv.item_entities()
        .into_iter()
        .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
            EntData::Item { stack, .. } if stack.item.name() == item => Some(eid),
            _ => None,
        })
        .collect()
}

/// The client's spawn `add_entity` for `eid` is at `(x, z)` exactly and at a height within
/// `y_tol` of `y`. The spawn packet is sent when the item appears, before it moves, so it shows
/// where the drop landed.
fn assert_client_spawn(c: &FakeClient, eid: i32, x: f64, y: f64, z: f64, y_tol: f64, what: &str) {
    let spawn = c
        .all::<wp::AddEntity>()
        .into_iter()
        .find(|p| p.id == eid)
        .unwrap_or_else(|| panic!("the client gets add_entity for the {what} item {eid}"));
    assert!((spawn.x - x).abs() < EPS, "{what}: x must be exact (no scatter): {} vs {x}", spawn.x);
    assert!((spawn.z - z).abs() < EPS, "{what}: z must be exact (no scatter): {} vs {z}", spawn.z);
    assert!(
        (spawn.y - y).abs() <= y_tol,
        "{what}: y must be at the feet plus the vanilla offset ({y}±{y_tol}): {}",
        spawn.y
    );
}

#[test]
fn a_sheared_sheep_drops_its_wool_at_its_feet_plus_one_block() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:sheep 0.5 201 2.5 {NoAI:1b}");
    srv.tick_n(2);
    let sheep = only_mob(&srv, LevelId::OVERWORLD, "minecraft:sheep");
    c.sync(&mut srv, 2);

    srv.give(N, "shears", 1);
    c.until(&mut srv, "shears in inventory", 3000, |c| c.inv_slot("shears").is_some());
    c.set_held(&mut srv, 0);
    c.interact_entity(&mut srv, sheep, 0);
    c.sync(&mut srv, 4);

    let wool = items_named(&srv, "minecraft:white_wool");
    assert!(!wool.is_empty(), "the sheared sheep drops white wool");
    // `Sheep.shear` → `spawnAtLocation(l, drop.copyWithCount(1), 1.0F)`: the feet (201) + 1.0.
    for eid in wool {
        assert_client_spawn(&c, eid, 0.5, 202.0, 2.5, 0.2, "sheep wool");
    }
}

#[test]
fn a_chicken_lays_its_egg_at_its_feet_in_the_overworld() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:chicken 0.5 201 2.5 {NoAI:1b}");
    srv.tick_n(2);
    let chicken = only_mob(&srv, LevelId::OVERWORLD, "minecraft:chicken");
    c.sync(&mut srv, 2);

    // `Chicken.layEgg` → `dropFromGiftLootTable(CHICKEN_LAY, this::spawnAtLocation)` (`Chicken`).
    beichen_server::gameplay::mobs::farm::lay_egg(&mut srv.server, chicken);
    c.sync(&mut srv, 2);

    let eggs = items_named(&srv, "minecraft:egg");
    assert_eq!(eggs.len(), 1, "one egg is laid into the overworld");
    assert_client_spawn(&c, eggs[0], 0.5, 201.0, 2.5, 0.2, "chicken egg");
}

/// A stone floor with an air room above it in the Nether, around the origin (the fill
/// `portal_entities.rs` uses, for one chunk).
fn nether_floor(srv: &mut TestServer) {
    let chunk = ChunkPos::new(0, 0);
    srv.server.level_mut(NETHER).world.request_load(chunk);
    srv.tick_until("the nether chunk is resident", beichen_testkit::IO_WAIT_TICKS, |s| {
        s.level(NETHER).world.chunks.contains_key(&chunk)
    });
    for cmd in [
        "execute in minecraft:the_nether run fill 0 100 0 15 100 15 minecraft:stone",
        "execute in minecraft:the_nether run fill 0 101 0 15 116 15 minecraft:air",
    ] {
        let out = srv.cmd(cmd);
        assert!(out.contains("filled"), "nether floor must land: {cmd} -> {out}");
    }
}

#[test]
fn a_cow_killed_in_the_nether_drops_its_loot_in_the_nether_at_its_feet() {
    let (mut srv, _c) = boot();
    nether_floor(&mut srv);
    srv.cmd("execute in minecraft:the_nether run summon minecraft:cow 0.5 101 2.5 {NoAI:1b}");
    srv.tick_n(2);
    let cow = only_mob(&srv, NETHER, "minecraft:cow");
    let feet = srv.server.entity_of(cow).expect("cow").feet_pos();
    assert!((feet.y - 101.0).abs() < 0.01, "the cow stands on the nether floor: {feet:?}");

    // A killing blow with no attacker, like the gate's `/damage`: the loot does not need one.
    hurt_mob(&mut srv.server, cow, &mk_simple_source("minecraft:generic"), 1000.0, None);

    // The beef is an item in the NETHER store, at the cow's feet, read before any tick moves it.
    let beef: Vec<i32> = srv
        .server
        .level(NETHER)
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == "minecraft:beef" => Some(e.eid),
            _ => None,
        })
        .collect();
    assert!(!beef.is_empty(), "the nether cow drops beef into the nether level");
    for eid in beef {
        let pos = srv.server.entity_of(eid).expect("beef item").pos;
        assert!(
            (pos.x - 0.5).abs() < EPS && (pos.z - 2.5).abs() < EPS,
            "the nether beef lands at the cow (exact x/z, no scatter): {pos:?}"
        );
        assert!(
            (pos.y - (101.0 + 0.125)).abs() < EPS,
            "the beef's centre is the cow's feet + half the item: {pos:?}"
        );
    }
    assert!(
        items_named(&srv, "minecraft:beef").is_empty(),
        "no beef lands in the overworld for a cow killed in the nether"
    );
}
