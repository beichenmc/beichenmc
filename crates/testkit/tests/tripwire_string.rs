//! The tripwire string is pressed by an entity inside it (`TripWireBlock.entityInside`,
//! `TripWireBlock`) and the hooks at its ends follow (`TripWireHookBlock.calculateState`,
//! `TripWireHookBlock`).
//!
//! Layout on the platform (floor top y=201): hook `(0,201,10)` facing east, strings at
//! `(1..=3,201,10)`, hook `(4,201,10)` facing west. An item comes to rest in the middle string
//! `(2,201,10)`: its box overlaps that cell, so the string is pressed (`checkPressed` with the
//! entity list) and both hooks are powered, as `calculateState` derives from the armed, powered
//! strings between them (`receiverPos > 1`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{blocks, entities};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn powered(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server
        .overworld()
        .world
        .block_state(pos)
        .property("powered")
        == Some("true")
}

fn attached(srv: &TestServer, pos: BlockPos) -> String {
    srv.server
        .overworld()
        .world
        .block_state(pos)
        .property("attached")
        .unwrap_or("?")
        .to_string()
}

#[test]
fn an_item_resting_in_the_string_powers_the_tripwire() {
    let mut srv = boot();
    srv.cmd("setblock 0 201 10 minecraft:tripwire_hook[facing=east]");
    srv.cmd("fill 1 201 10 3 201 10 minecraft:tripwire");
    srv.cmd("setblock 4 201 10 minecraft:tripwire_hook[facing=west]");
    srv.tick_n(4);
    let hook = BlockPos::new(0, 201, 10);
    let string = BlockPos::new(2, 201, 10);
    assert!(!powered(&srv, hook), "no entity yet: the hook is unpowered");

    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    let level = srv.server.overworld().id;
    entities::spawn_item_entity_exact(&mut srv.server, level, Vec3::new(2.5, 201.0, 10.5), Vec3::ZERO, stack)
        .expect("spawn item");
    srv.tick_until("the item rests in the string", 100, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::Item { .. }) && e.on_ground)
    });
    srv.tick_n(3);

    assert!(powered(&srv, string), "an entity inside the string presses it (checkPressed)");
    assert!(powered(&srv, hook), "the hook follows the pressed string (calculateState)");
}

/// `TripWireBlock.playerWillDestroy` (`TripWireBlock`): shears in the main hand
/// set `DISARMED` before the break, so the hook recalculating past the removed string sees an
/// unarmed wire and detaches. A bare hand leaves the wire armed and the hook attached.
#[test]
fn shears_disarm_the_string_before_the_break() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 0 201 10 minecraft:tripwire_hook[facing=east]");
    srv.cmd("fill 1 201 10 2 201 10 minecraft:tripwire");
    srv.cmd("setblock 3 201 10 minecraft:tripwire_hook[facing=west]");
    let mut c = FakeClient::connect(&mut srv, "ShearT");
    c.sync(&mut srv, 3);
    srv.wait_client_loaded("ShearT");
    srv.player_mut("ShearT").gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp("ShearT", 6.5, 201.0, 10.5);
    srv.give("ShearT", "shears", 1);
    c.hold(&mut srv, "shears");
    c.sync(&mut srv, 4);
    srv.tick_n(4);
    let hook = BlockPos::new(0, 201, 10);
    assert_eq!(attached(&srv, hook), "true", "the line is attached before the break");

    let breaker = srv.eid("ShearT");
    blocks::break_block_for_test(&mut srv.server, breaker, BlockPos::new(1, 201, 10));
    srv.tick_n(2);
    assert_eq!(
        attached(&srv, hook),
        "false",
        "shears disarm the wire (TripWireBlock.playerWillDestroy)"
    );
}
