//! A player walking through an attached tripwire presses it: `TripWireBlock.entityInside`
//! (`TripWireBlock`) runs from the player's block scan in `health.rs`, and both hooks follow the
//! pressed string (`TripWireHookBlock.calculateState`). Leaving the string releases them on its scheduled re-check
//! (`TripWireBlock.tick`, `RECHECK_PERIOD` = 10 ticks).
//!
//! Layout as in `tripwire_string.rs` (floor top y=201): hook (0,201,10) facing east, strings (1..=3,201,10), hook
//! (4,201,10) facing west.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "TripWalker";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 0 201 10 minecraft:tripwire_hook[facing=east]");
    srv.cmd("fill 1 201 10 3 201 10 minecraft:tripwire");
    srv.cmd("setblock 4 201 10 minecraft:tripwire_hook[facing=west]");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, -2.5, 201.0, 10.5);
    c.sync(&mut srv, 4);
    srv.tick_n(4);
    (srv, c)
}

fn powered(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server.overworld().world.block_state(pos).property("powered") == Some("true")
}

#[test]
fn walking_through_the_tripwire_powers_both_hooks_and_leaving_releases_them() {
    let (mut srv, _c) = boot();
    let hook = BlockPos::new(0, 201, 10);
    let string = BlockPos::new(2, 201, 10);
    let far_hook = BlockPos::new(4, 201, 10);
    assert!(!powered(&srv, hook), "before the walk the hook is unpowered");

    // Walk into the middle string cell: the player's box overlaps it.
    srv.tp(N, 2.5, 201.0, 10.5);
    srv.tick_n(3);
    assert!(powered(&srv, string), "a player inside the string presses it (entityInside)");
    assert!(powered(&srv, hook), "the near hook follows the pressed string");
    assert!(powered(&srv, far_hook), "the far hook follows the pressed string");

    // Walk out past the far hook: the scheduled re-check finds the box empty and releases the string.
    srv.tp(N, 6.5, 201.0, 10.5);
    srv.tick_n(20);
    assert!(!powered(&srv, string), "the string releases once the player is gone");
    assert!(!powered(&srv, hook), "the near hook releases");
    assert!(!powered(&srv, far_hook), "the far hook releases");
}

#[test]
fn a_vanished_player_cannot_press_or_keep_tripwire_pressed() {
    let (mut srv, _c) = boot();
    let uuid = srv.player(N).identity.uuid;
    let hook = BlockPos::new(0, 201, 10);
    srv.server.set_hidden_by_default(uuid, true);
    srv.tp(N, 2.5, 201.0, 10.5);
    srv.tick_n(12);
    assert!(!powered(&srv, hook));

    srv.server.set_hidden_by_default(uuid, false);
    srv.tick_n(3);
    assert!(powered(&srv, hook));

    srv.server.set_hidden_by_default(uuid, true);
    srv.tick_n(12);
    assert!(!powered(&srv, hook), "the scheduled check ignores the vanished occupant");
}
