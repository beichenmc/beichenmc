//! `MinecartItem` (`MinecartItem`) — the cart item placement:
//! only a rail in the clicked cell takes the cart (`FAIL` otherwise —
//! nothing placed, nothing spent), an ascending rail offsets
//! the spawn 0.5 up (`RailShape.isSlope()`), the cart spawns at
//! the rail cell centre and one item is consumed by the direct
//! `itemStack.shrink(1)` (creative included). The
//! `command_block_minecart` item arm (S03 coverage entry) spawns
//! `MinecartKind::CommandBlock`; the cart's command behaviour is the
//! `special_carts.rs` slice, not this placement test.

use beichen_player::entity::store::EntData;
use beichen_player::entity::vehicle::MinecartKind;
use beichen_server::gameplay::blocks;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "CartBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 3.5, 201.0, 4.5);
    (srv, c)
}

fn carts(srv: &TestServer) -> Vec<(i32, MinecartKind, mc_data::math::Vec3)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Minecart(c) => Some((e.eid, c.kind, e.pos)),
            _ => None,
        })
        .collect()
}

/// Hold a fresh single cart: minecarts stack to 1 (`Items`),
/// so `/give` makes one stack per cart and each click needs its own hold.
fn hold_cart(srv: &mut TestServer, c: &mut FakeClient) {
    srv.give(N, "command_block_minecart", 1);
    c.hold(srv, "command_block_minecart");
    c.sync(srv, 1);
}

/// `MinecartItem.useOn`: the command block cart item places on a flat and
/// on an ascending rail (slope +0.5 up) and refuses a non-rail click.
#[test]
fn command_block_minecart_item_places_on_rails_only() {
    let (mut srv, mut c) = boot();
    // Flat rail on the platform; staircase rail one step up to its north
    // (same `RailState.place` fixture as `vehicles.rs`' slope test: the
    // lower rail resolves to `ascending_south`).
    srv.cmd("setblock 2 201 2 minecraft:rail");
    srv.cmd("setblock 5 201 2 minecraft:stone");
    srv.cmd("setblock 5 202 2 minecraft:rail");
    srv.cmd("setblock 5 201 1 minecraft:rail");
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // Flat rail: cart at the rail cell centre, feet 0.0625 up
    // (`MinecartItem`). `barrier` is the delivery guarantee for
    // a click the server applies at dispatch (`handleUseItemOn`).
    hold_cart(&mut srv, &mut c);
    let before = srv.count_item(N, "command_block_minecart");
    c.place(&mut srv, BlockPos::new(2, 201, 2), 1);
    c.barrier(&mut srv);
    let cs = carts(&srv);
    assert_eq!(cs.len(), 1, "one cart placed: {cs:?}");
    let (_, kind, pos) = cs[0];
    assert_eq!(kind, MinecartKind::CommandBlock, "command block cart spawned");
    assert!((pos.x - 2.5).abs() < 0.01 && (pos.z - 2.5).abs() < 0.01, "at the rail centre: {pos:?}");
    // Feet at `y + 0.0625`; the store keeps the box centre: +0.35
    // (`Kinematics::default_half_extents` for a 0.7-tall cart).
    assert!((pos.y - 201.4125).abs() < 0.01, "feet just over the rail: {pos:?}");
    assert_eq!(srv.count_item(N, "command_block_minecart"), before - 1, "one cart consumed");

    // Ascending rail: `isSlope()` offsets the spawn 0.5 up
    // (`MinecartItem`). A cart on a slope starts sliding
    // downhill under rail gravity the moment it exists, so the spawn
    // offset is only observable within the placement tick: measure it
    // through the server-side dispatch seam (`handle_use_item_on`) with
    // no tick in between (the client packet path and its delivery barrier
    // are already proven by the flat-rail case, whose fixture never
    // moves — reading the slope case after `barrier`'s ping ticks raced
    // the slide and flaked under load).
    hold_cart(&mut srv, &mut c);
    let before = srv.count_item(N, "command_block_minecart");
    let eid = srv.eid(N);
    blocks::handle_use_item_on(
        &mut srv.server,
        eid,
        mc_protocol::BlockHitResult {
            pos: BlockPos::new(5, 201, 1),
            direction: 1,
            cursor: Vec3::new(0.5, 0.5, 0.5),
            inside: false,
            world_border_hit: false,
        },
        0,
        0,
    );
    let cs = carts(&srv);
    assert_eq!(cs.len(), 2, "second cart placed: {cs:?}");
    let (_, _, pos) = cs[1];
    assert!((pos.y - 201.9125).abs() < 0.01, "slope spawn sits +0.5 up: {pos:?}");
    assert_eq!(srv.count_item(N, "command_block_minecart"), before - 1, "one cart consumed");

    // Non-rail click: `InteractionResult.FAIL` — no spawn, no shrink.
    hold_cart(&mut srv, &mut c);
    let before = srv.count_item(N, "command_block_minecart");
    c.place(&mut srv, BlockPos::new(2, 200, 2), 1);
    c.barrier(&mut srv);
    assert_eq!(carts(&srv).len(), 2, "non-rail places nothing");
    assert_eq!(srv.count_item(N, "command_block_minecart"), before, "FAIL consumes nothing");
}
