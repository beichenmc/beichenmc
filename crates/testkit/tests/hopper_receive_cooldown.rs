//! `HopperBlockEntity.tryMoveInItem` (`HopperBlockEntity`): a hopper that was
//! empty and receives from another hopper starts a `8 - skipTickCount` cooldown, so a
//! two-hopper chain moves one item per 8 ticks.
//!
//! Layout: the platform floor is stone at y=200. A chest at `(4,200,5)`, hopper B at
//! `(4,201,5)` facing down into it, hopper A at `(4,202,5)` facing down into B; A holds one
//! stone. Block entities tick in placement order, so placing A before B makes A tick first.

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

const CHEST: BlockPos = BlockPos::new(4, 200, 5);

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 4 200 5 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv
}

fn chest_count(srv: &TestServer) -> i32 {
    let Some(be) = srv.server.overworld().world.block_entity(CHEST) else {
        return 0;
    };
    beichen_world::items_nbt::items_from_be(be, 27)
        .iter()
        .map(|s| if s.is_empty() { 0 } else { s.count })
        .sum()
}

fn load_one_stone(srv: &mut TestServer) {
    srv.tick_n(2);
    srv.cmd("item replace block 4 202 5 container.0 with minecraft:stone 1");
}

/// A placed before B: A ticks first, fills the empty B and sets its cooldown to 8
/// (`skipTickCount` 0, `B.tickedGameTime < A.tickedGameTime`); B's own tick then decrements
/// it to 7, so B ejects into the chest on the 8th tick after the fill.
#[test]
fn a_hopper_chain_moves_one_item_per_eight_ticks() {
    let mut srv = boot();
    srv.cmd("setblock 4 202 5 minecraft:hopper[facing=down,enabled=true]");
    srv.cmd("setblock 4 201 5 minecraft:hopper[facing=down,enabled=true]");
    load_one_stone(&mut srv);

    srv.tick_n(7);
    assert_eq!(chest_count(&srv), 0, "B waits out the receive cooldown");
    srv.tick_n(1);
    assert_eq!(
        chest_count(&srv),
        1,
        "B ejects on the 8th tick after A filled it"
    );
}

/// B placed before A, with A beside B (at `(5,201,5)`, facing west into it) so B cannot
/// pull from A itself: stacked, a B that ticks first would `suckInItems` the stone on its own
/// tick and `tryMoveItems` would then set its cooldown to a plain 8. Here B ticks
/// first, so when A pushes into it `B.tickedGameTime` already equals A's and the receive
/// cooldown is `8 - 1 = 7` (`HopperBlockEntity`). B still ejects on the 8th
/// tick: the skip offsets the decrement B did not get in the fill tick, which is what makes
/// the chain's cadence independent of the block-entity tick order.
#[test]
fn the_receive_cooldown_skip_keeps_the_chain_cadence_order_independent() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:hopper[facing=down,enabled=true]");
    srv.cmd("setblock 5 201 5 minecraft:hopper[facing=west,enabled=true]");
    srv.tick_n(2);
    srv.cmd("item replace block 5 201 5 container.0 with minecraft:stone 1");

    srv.tick_n(7);
    assert_eq!(
        chest_count(&srv),
        0,
        "the skipped cooldown still waits 7 ticks"
    );
    srv.tick_n(1);
    assert_eq!(
        chest_count(&srv),
        1,
        "B ejects on the 8th tick, same as the A-first order"
    );
}
