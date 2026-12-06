//! `ButtonBlock.entityInside` + `checkPressed` (`ButtonBlock`, `entityInside`): an arrow
//! that passes through a wooden button presses it, and it stays pressed while an arrow overlaps
//! it, then releases `ticksToStayPressed` (30 for wood) after the arrow is gone. A stone button
//! (`BlockSetType.STONE`, `canButtonBeActivatedByArrows` false) ignores the same arrow.
//!
//! Layout: the platform floor is stone at y=200, so a floor button sits in cell `(x,201,z)`.
//! Buttons have an empty collision shape, so an arrow falls through the button cell and its
//! `entityInside` scan presses it.

use beichen_server::gameplay::entities;
use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, Vec3};

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn powered(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server.overworld().world.block_state(pos).property("powered") == Some("true")
}

/// Summon an arrow at `(x, y, z)` falling at 0.5 blocks/tick.
fn fall_arrow(srv: &mut TestServer, x: f64, y: f64, z: f64) -> i32 {
    let eid = srv.summon_eid("minecraft:arrow", x, y, z, "");
    if let Some(e) = srv.server.entity_of_mut(eid) {
        e.vel = Vec3::new(0.0, -0.5, 0.0);
    }
    eid
}

#[test]
fn an_arrow_presses_a_wooden_button_and_it_releases_after_the_arrow_leaves() {
    let mut srv = boot();
    let button = BlockPos::new(2, 201, 2);
    srv.cmd("setblock 2 201 2 minecraft:oak_button[face=floor,facing=north,powered=false]");
    srv.tick_n(2);
    assert!(!powered(&srv, button), "no arrow yet: the button is up");

    let arrow = fall_arrow(&mut srv, 2.5, 203.0, 2.5);
    srv.tick_until("the arrow presses the button", 40, |s| {
        s.overworld().world.block_state(button).property("powered") == Some("true")
    });
    assert!(powered(&srv, button), "an arrow over the button presses it");

    // The arrow ends up stuck in the floor cell, still overlapping the button. Stop it; the button
    // must then release after 30 ticks (`ButtonBlock.ticksToStayPressed`, wood).
    entities::remove_entity(&mut srv.server, arrow);
    srv.tick_until("the button releases", 60, |s| {
        s.overworld().world.block_state(button).property("powered") != Some("true")
    });
    assert!(!powered(&srv, button), "released once no arrow is over it");
}

#[test]
fn a_stone_button_ignores_an_arrow() {
    let mut srv = boot();
    let button = BlockPos::new(5, 201, 5);
    srv.cmd("setblock 5 201 5 minecraft:stone_button[face=floor,facing=north,powered=false]");
    srv.tick_n(2);
    fall_arrow(&mut srv, 5.5, 203.0, 5.5);
    srv.tick_n(40);
    assert!(!powered(&srv, button), "BlockSetType.STONE is not arrow-activated (BlockSetType)");
}
