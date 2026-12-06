//! `Cushion` placement and break (`CushionItem`, `Cushion`):
//! a click on an UP face places a dye-coloured cushion in the cell above and
//! consumes one; a side face or an occupied box places nothing. A player's hit
//! breaks it and drops the coloured item (`Cushion.dropItem`), and a
//! lightning-bolt drop is invulnerable for 20 ticks (`Cushion`).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "CushionBot";
/// `Direction.UP` 3D data value.
const UP: u8 = 1;
/// `Direction.SOUTH` 3D data value.
const SOUTH: u8 = 3;
/// A click on the top face of a block: the block-relative cursor's Y is 1.0.
const TOP_CURSOR: Vec3 = Vec3 { x: 0.5, y: 1.0, z: 0.5 };

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 4.5, 201.0, 8.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// A stone floor at y 201 (cushions sit in y 202) over the test cells.
fn floor(srv: &mut TestServer) {
    srv.cmd("fill 2 201 4 8 201 6 minecraft:stone");
    srv.tick_n(2);
}

/// Click the top face of the floor cell `pos` (the cushion goes in the cell above).
fn click_top(srv: &mut TestServer, c: &mut FakeClient, pos: BlockPos) {
    c.place_at(srv, pos, UP, TOP_CURSOR);
    c.sync(srv, 2);
}

/// Live cushions as (block cell, `DyeColor` id).
fn cushions(srv: &TestServer) -> Vec<(BlockPos, u8)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Cushion { block_pos, color } => Some((*block_pos, *color)),
            _ => None,
        })
        .collect()
}

/// Live item entities whose stack is `item`.
fn dropped(srv: &TestServer, item: &str) -> usize {
    let want = mc_data::item::Item::from_name(item).expect("item");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item == want))
        .count()
}

/// The eid of the first live item entity whose stack is `item`.
fn dropped_eid(srv: &TestServer, item: &str) -> Option<i32> {
    let want = mc_data::item::Item::from_name(item).expect("item");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(&e.data, EntData::Item { stack, .. } if stack.item == want))
        .map(|e| e.eid)
}

/// Hold one red cushion and click the floor cell `(x, 201, z)` from its top face.
fn place_red(srv: &mut TestServer, c: &mut FakeClient, x: i32, z: i32) {
    srv.give(N, "red_cushion", 1);
    c.hold(srv, "red_cushion");
    c.sync(srv, 2);
    click_top(srv, c, BlockPos::new(x, 201, z));
}

/// A click on an UP face places the cushion in the cell above, coloured by the
/// item, and consumes one (`CushionItem`).
#[test]
fn cushion_places_on_an_up_face_consumes_one_and_takes_the_colour() {
    let (mut srv, mut c) = boot();
    floor(&mut srv);
    srv.give(N, "red_cushion", 3);
    c.hold(&mut srv, "red_cushion");
    c.sync(&mut srv, 2);
    click_top(&mut srv, &mut c, BlockPos::new(4, 201, 5));
    assert_eq!(
        cushions(&srv),
        vec![(BlockPos::new(4, 202, 5), 14)],
        "one red cushion (DyeColor.RED = 14) in the cell above the floor"
    );
    assert_eq!(srv.count_item(N, "red_cushion"), 2, "one cushion consumed");
}

/// A side face is not UP → FAIL, nothing placed or consumed (`CushionItem`).
/// A second click into an occupied box is FAIL too.
#[test]
fn a_side_face_or_an_occupied_box_places_nothing() {
    let (mut srv, mut c) = boot();
    floor(&mut srv);
    srv.give(N, "red_cushion", 3);
    c.hold(&mut srv, "red_cushion");
    c.sync(&mut srv, 2);

    // South side of the floor block: the clicked face is not UP.
    c.place(&mut srv, BlockPos::new(4, 201, 5), SOUTH);
    c.sync(&mut srv, 2);
    assert!(cushions(&srv).is_empty(), "a side face places nothing");
    assert_eq!(srv.count_item(N, "red_cushion"), 3, "a side face consumes nothing");

    click_top(&mut srv, &mut c, BlockPos::new(4, 201, 5));
    assert_eq!(cushions(&srv).len(), 1, "the UP face places one");
    click_top(&mut srv, &mut c, BlockPos::new(4, 201, 5));
    assert_eq!(cushions(&srv).len(), 1, "a second cushion in the same box is refused");
    assert_eq!(srv.count_item(N, "red_cushion"), 2, "only the first placement consumed one");
}

/// A bare-hand hit breaks the cushion (no tool requirement, `Cushion.hurtServer`
///  → `BlockAttachedEntity.hurtServer`) and drops the coloured
/// cushion item (`Cushion.dropItem`).
#[test]
fn a_player_hit_breaks_the_cushion_and_drops_its_colour() {
    let (mut srv, mut c) = boot();
    floor(&mut srv);
    place_red(&mut srv, &mut c, 4, 5);
    assert_eq!(cushions(&srv).len(), 1, "cushion placed");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::Cushion { .. }))
        .map(|e| e.eid)
        .expect("cushion eid");

    // Empty hand: no tool, no axe.
    srv.cmd(&format!("clear {N}"));
    c.sync(&mut srv, 2);
    c.attack(&mut srv, eid);
    srv.tick_n(2);

    assert!(cushions(&srv).is_empty(), "the hit broke the cushion");
    assert_eq!(dropped(&srv, "minecraft:red_cushion"), 1, "the red cushion item dropped");
}

/// A lightning-bolt kill drops the coloured item invulnerable for 20 ticks
/// (`Cushion`; `ItemEntity.hurtServer` refuses while invulnerable):
/// a second bolt inside the window keeps the stack, one after it removes it.
#[test]
fn a_lightning_drop_is_invulnerable_for_twenty_ticks() {
    let (mut srv, mut c) = boot();
    floor(&mut srv);
    place_red(&mut srv, &mut c, 4, 5);
    assert_eq!(cushions(&srv).len(), 1, "cushion placed");

    srv.cmd("summon minecraft:lightning_bolt 4.5 202.0 5.5");
    srv.tick_n(3);
    assert!(cushions(&srv).is_empty(), "the bolt killed the cushion");
    let item = dropped_eid(&srv, "minecraft:red_cushion").expect("the red cushion item dropped");
    let inv = srv.server.entity_of(item).expect("item").invulnerable_time;
    assert!((1..=20).contains(&inv), "invulnerable for at most 20 ticks, got {inv}");

    srv.cmd("summon minecraft:lightning_bolt 4.5 202.0 5.5");
    srv.tick_n(3);
    assert_eq!(dropped(&srv, "minecraft:red_cushion"), 1, "the invulnerable drop survives a second bolt");

    srv.tick_n(25);
    srv.cmd("summon minecraft:lightning_bolt 4.5 202.0 5.5");
    srv.tick_n(3);
    assert_eq!(dropped(&srv, "minecraft:red_cushion"), 0, "the window has expired: the bolt destroys it");
}

/// `Cushion.tickAtCheckInterval` (`Cushion`) with `WaterFluid.entityInside` = `EXTINGUISH`
/// (`WaterFluid`): a cushion set alight (`lavaIgnite` gives 300 ticks, `Entity`)
/// that sits in water loses its fire at the next check.
#[test]
fn water_at_the_cushion_puts_out_the_fire_it_was_given() {
    let (mut srv, mut c) = boot();
    floor(&mut srv);
    place_red(&mut srv, &mut c, 5, 5);
    srv.cmd("setblock 5 202 5 minecraft:water");
    srv.tick_n(2);
    let eid = srv.server.overworld().entities.iter().find(|e| !e.removed && matches!(e.data, EntData::Cushion { .. })).map(|e| e.eid).expect("a cushion");
    srv.server.entity_of_mut(eid).expect("cushion").remaining_fire_ticks = 300;

    // `BlockAttachedEntity.tick` runs `tickAtCheckInterval` once `ticksSinceLastCheck` reaches 100.
    srv.tick_n(105);
    assert_eq!(srv.server.entity_of(eid).expect("cushion").remaining_fire_ticks, 0, "water clears the fire");
}
