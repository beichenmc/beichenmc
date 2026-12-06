//! Block interactions that return `SUCCESS` swing the hand that was used, like item
//! `use` results (`ServerGamePacketListenerImpl.handleUseItemOn`;
//! `ServerPlayerGameMode.useItemOn` returns the block's own result).
//! The swing is `PREDICTED`: the clicker's own client already played it, so only the
//! other trackers receive `ClientboundSwingAnimationPacket`.
//! - A chest opens unconditionally on `SUCCESS` (`ChestBlock`).
//! - A door toggles and returns `SUCCESS` (`DoorBlock`).
//! A block with no interaction of its own falls through to item use with an empty hand,
//! which does nothing and does not swing.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "BlockUseBot";
const W: &str = "BlockUseWatch";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    let w = FakeClient::connect(&mut srv, W);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.tp(W, 0.5, 201.0, 2.5);
    (srv, c, w)
}

/// Swing packets `c`'s connection received for entity `eid`.
fn swings_of(c: &FakeClient, eid: i32) -> Vec<wp::SwingAnimation> {
    c.all::<wp::SwingAnimation>()
        .into_iter()
        .filter(|s| s.entity_id == eid)
        .collect()
}

#[test]
fn a_chest_opens_with_the_empty_hand_and_swings_for_the_others_only() {
    let (mut srv, mut c, mut w) = boot();
    let eid = srv.eid(N);
    srv.cmd("setblock 1 201 0 minecraft:chest");
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    c.clear_journal();
    w.clear_journal();
    c.place(&mut srv, mc_data::math::BlockPos::new(1, 201, 0), 1);
    c.sync(&mut srv, 4);
    c.barrier(&mut srv);
    w.barrier(&mut srv);
    assert!(srv.player(N).open_menu.is_some(), "the chest opens its menu");
    let seen = swings_of(&w, eid);
    assert_eq!(seen.len(), 1, "the watcher receives the interaction swing");
    assert_eq!(seen[0].hand, 0, "the main hand was used");
    assert!(
        swings_of(&c, eid).is_empty(),
        "PREDICTED: the clicker already played its own swing"
    );
}

#[test]
fn a_door_toggles_with_the_empty_hand_and_swings_for_the_others_only() {
    let (mut srv, mut c, mut w) = boot();
    let eid = srv.eid(N);
    let door = mc_data::math::BlockPos::new(1, 201, 0);
    srv.cmd("setblock 1 201 0 minecraft:oak_door[half=lower,facing=north,open=false]");
    srv.cmd("setblock 1 202 0 minecraft:oak_door[half=upper,facing=north,open=false]");
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    c.clear_journal();
    w.clear_journal();
    c.place(&mut srv, door, 1);
    c.sync(&mut srv, 4);
    c.barrier(&mut srv);
    w.barrier(&mut srv);
    assert_eq!(
        srv.server.overworld().world.block_state(door).property("open"),
        Some("true"),
        "the empty-hand click opens the door (DoorBlock)"
    );
    let seen = swings_of(&w, eid);
    assert_eq!(seen.len(), 1, "the watcher receives the toggle swing");
    assert_eq!(seen[0].hand, 0, "the main hand was used");
    assert!(
        swings_of(&c, eid).is_empty(),
        "PREDICTED: the clicker already played its own swing"
    );
}

#[test]
fn a_plain_block_with_an_empty_hand_does_not_swing() {
    let (mut srv, mut c, mut w) = boot();
    let eid = srv.eid(N);
    c.sync(&mut srv, 2);
    c.clear_journal();
    w.clear_journal();
    // The platform top at (2, 200, 0) has no block-own interaction, so the click falls
    // through to item use with an empty hand, which neither changes the world nor swings.
    let plain = mc_data::math::BlockPos::new(2, 200, 0);
    let before = srv.block_name(plain);
    c.place(&mut srv, plain, 1);
    c.sync(&mut srv, 4);
    c.barrier(&mut srv);
    w.barrier(&mut srv);
    assert_eq!(srv.block_name(plain), before, "the block is unchanged");
    assert!(swings_of(&w, eid).is_empty(), "PASS: no swing for the others");
    assert!(swings_of(&c, eid).is_empty(), "PASS: no swing for the clicker");
}
