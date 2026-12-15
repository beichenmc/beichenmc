//! Dolphin item goals (port of `Dolphin`, `ItemGoal.drop`
//! `Dolphin`).
//!
//! - **MoveToItem** (`Dolphin.MoveToItemGoal`): a dolphin in water chases an
//!   `ItemEntity` that is in water and has no pickup delay, within the 8-block
//!   box, and takes it into its mouth (the item entity is removed).
//! - **PlayWithItems** (`Dolphin.PlayWithItemsGoal`) and `ItemGoal.drop`: the
//!   dolphin tosses what it holds as an item with a 40-tick pickup delay and
//!   itself as thrower.
//! - **ALLOWED_ITEMS** (`Dolphin`): an item with a pickup delay, or one
//!   out of water, is never chased.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "DolT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn find(srv: &TestServer, kind: &str, tag: &str) -> Option<i32> {
    // TAG + type, falling back to type alone (see `mobs_axolotl::find`).
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == kind && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .or_else(|| {
            srv.server
                .overworld()
                .entities
                .iter()
                .find(|e| !e.removed && e.kind.type_name() == kind)
                .map(|e| e.eid)
        })
}

/// `true` once the entity is gone (removed, or no longer in the store).
fn gone(srv: &TestServer, eid: i32) -> bool {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.eid == eid)
        .map_or(true, |e| e.removed)
}

/// A water-filled pit so the dolphin and the item are in water.
fn water_pit(srv: &mut TestServer, x: i32, y: i32, z: i32) {
    let out = srv.cmd(&format!(
        "fill {x} {y} {z} {} {} {} minecraft:water",
        x + 3,
        y + 2,
        z + 3
    ));
    assert!(!out.contains("Failed"), "water fill: {out}");
}

/// The dolphin swims to a nearby in-water item and takes it, then tosses it
/// back with a pickup delay of at most 40 ticks and itself as thrower.
#[test]
fn dolphin_takes_a_nearby_item_and_tosses_it_back() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    water_pit(&mut srv, 2, 201, 0);
    let s = srv.cmd(r#"summon minecraft:dolphin 3.5 201.0 1.5 {CanPickUpLoot:1b,Tags:["d"]}"#);
    assert!(s.contains("Summoned"), "dolphin summon: {s}");
    let s = srv.cmd(
        r#"summon minecraft:item 4.5 201.5 2.5 {Item:{id:"minecraft:cod",count:1},Tags:["i"]}"#,
    );
    assert!(s.contains("Summoned"), "item summon: {s}");
    let dolphin = find(&srv, "minecraft:dolphin", "d").expect("dolphin");
    let item = find(&srv, "minecraft:item", "i").expect("item");
    let dolphin_uuid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.eid == dolphin)
        .expect("dolphin present")
        .uuid;
    c.sync(&mut srv, 6);

    let mut tossed = None;
    for _ in 0..600 {
        srv.tick();
        tossed = srv.server.overworld().entities.iter().find_map(|e| match &e.data {
            EntData::Item {
                thrower: Some(t),
                pickup_delay,
                ..
            } if !e.removed && *t == dolphin_uuid && *pickup_delay <= 40 => Some(e.eid),
            _ => None,
        });
        if tossed.is_some() {
            break;
        }
    }
    assert!(gone(&srv, item), "the dolphin never took the item");
    let tossed = tossed.expect("the dolphin never tossed the item it held");
    assert!(!gone(&srv, tossed), "the tossed item is in the world");
}

/// An item with a pickup delay is outside `ALLOWED_ITEMS` (`Dolphin`):
/// the dolphin does not chase it while the delay runs.
#[test]
fn dolphin_ignores_an_item_still_on_pickup_delay() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    water_pit(&mut srv, 2, 201, 0);
    let s = srv.cmd(r#"summon minecraft:dolphin 3.5 201.0 1.5 {CanPickUpLoot:1b,Tags:["d"]}"#);
    assert!(s.contains("Summoned"), "dolphin summon: {s}");
    let s = srv.cmd(
        r#"summon minecraft:item 4.5 201.5 2.5 {Item:{id:"minecraft:cod",count:1},PickupDelay:200s,Tags:["i"]}"#,
    );
    assert!(s.contains("Summoned"), "item summon: {s}");
    let item = find(&srv, "minecraft:item", "i").expect("item");
    c.sync(&mut srv, 6);
    for _ in 0..100 {
        srv.tick();
    }
    assert!(!gone(&srv, item), "the dolphin took an item on pickup delay");
}

/// An item out of water is outside `ALLOWED_ITEMS` (`Dolphin`,
/// `Entity.isInWater`): the dolphin does not chase it.
#[test]
fn dolphin_ignores_an_item_out_of_water() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    water_pit(&mut srv, 2, 201, 0);
    let s = srv.cmd(r#"summon minecraft:dolphin 3.5 201.0 1.5 {CanPickUpLoot:1b,Tags:["d"]}"#);
    assert!(s.contains("Summoned"), "dolphin summon: {s}");
    let s = srv.cmd(
        r#"summon minecraft:item 9.5 201.5 9.5 {Item:{id:"minecraft:cod",count:1},Tags:["i"]}"#,
    );
    assert!(s.contains("Summoned"), "item summon: {s}");
    let item = find(&srv, "minecraft:item", "i").expect("item");
    c.sync(&mut srv, 6);
    for _ in 0..100 {
        srv.tick();
    }
    assert!(!gone(&srv, item), "the dolphin took an item out of water");
}

/// The `airSupply` of a mob, read from the store.
fn air_of(srv: &TestServer, eid: i32) -> i32 {
    let e = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.eid == eid)
        .expect("entity present");
    match &e.data {
        EntData::Mob(m) => m.living.air_supply,
        _ => panic!("entity {eid} is not a mob"),
    }
}

/// `Dolphin.finalizeSpawn` (`Dolphin`) sets the air to
/// `getMaxAirSupply()` (`Dolphin`), 4800, not the 300 of a
/// plain mob. A summon with an NBT argument skips `finalizeSpawn`
/// (`SummonCommand`), so this test sends none.
#[test]
fn dolphin_spawns_with_its_air_full_at_4800() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let s = srv.cmd("summon minecraft:dolphin 3.5 201.0 1.5");
    assert!(s.contains("Summoned"), "dolphin summon: {s}");
    // No NBT argument, so `finalizeSpawn` runs (`SummonCommand`).
    let dolphin = find(&srv, "minecraft:dolphin", "").expect("dolphin");
    assert_eq!(air_of(&srv, dolphin), 4800);
}

/// A NoAI dolphin's air is pinned to 4800 every tick (`Dolphin`).
/// The NBT summon skips `finalizeSpawn` (`SummonCommand`), so the
/// saved `Air:10s` is what the pin has to overwrite.
#[test]
fn no_ai_dolphin_keeps_its_air_pinned_to_4800() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let s = srv.cmd(r#"summon minecraft:dolphin 3.5 201.0 1.5 {NoAI:1b,Air:10s,Tags:["d"]}"#);
    assert!(s.contains("Summoned"), "dolphin summon: {s}");
    let dolphin = find(&srv, "minecraft:dolphin", "d").expect("dolphin");
    c.sync(&mut srv, 2);
    assert_eq!(air_of(&srv, dolphin), 4800);
}
