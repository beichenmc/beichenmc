//! `ServerGamePacketListenerImpl.handleUseItem` swings through
//! `swingAndResetAttackStrength(hand, swingAnimation, swingSource != PREDICTED)`
//! so an item-use branch that returns `SUCCESS` or
//! `SUCCESS_SERVER` swings with the hand that was used:
//! - `PREDICTED` (`SUCCESS`): the thrower's own client already played the
//!   swing, so only the other trackers receive `ClientboundSwingAnimationPacket`.
//! - `SERVER_ONLY` (`SUCCESS_SERVER`, the eye of ender throw at
//!   `EnderEyeItem`): the thrower receives the swing too. Not reached
//!   end-to-end here: the testkit world has no structure for the eye to find,
//!   so the eye takes `CONSUME` (`EnderEyeItem`).
//! A `PASS` branch (a firework outside elytra flight, `FireworkRocketItem`)
//! and a `CONSUME` branch do not swing at all.
//! Bucket fill, bottle fill and a lily pad placed on water return the same
//! `InteractionResult` kinds as their vanilla `use` (`items.rs` `swing_for_use`).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_data::math::Vec3;

const N: &str = "UseSwingBot";
const W: &str = "UseSwingWatch";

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
fn predicted_snowball_swings_the_main_hand_for_the_others_only() {
    let (mut srv, mut c, mut w) = boot();
    let eid = srv.eid(N);
    srv.give(N, "snowball", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "snowball");
    c.sync(&mut srv, 2);
    c.clear_journal();
    w.clear_journal();
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    c.barrier(&mut srv);
    w.barrier(&mut srv);
    let seen = swings_of(&w, eid);
    assert_eq!(seen.len(), 1, "the watcher receives the throw swing");
    assert_eq!(seen[0].hand, 0, "the main hand was used");
    assert!(
        swings_of(&c, eid).is_empty(),
        "PREDICTED: the thrower already played its own swing"
    );
}

#[test]
fn snowball_from_the_off_hand_swings_hand_one() {
    let (mut srv, mut c, mut w) = boot();
    let eid = srv.eid(N);
    srv.give(N, "snowball", 1);
    c.sync(&mut srv, 4);
    c.to_offhand(&mut srv, "snowball");
    c.sync(&mut srv, 2);
    c.clear_journal();
    w.clear_journal();
    c.use_item(&mut srv, 1);
    c.sync(&mut srv, 2);
    c.barrier(&mut srv);
    w.barrier(&mut srv);
    let seen = swings_of(&w, eid);
    assert_eq!(seen.len(), 1, "the watcher receives the off-hand throw swing");
    assert_eq!(seen[0].hand, 1, "InteractionHand.OFF_HAND ordinal");
}

#[test]
fn firework_outside_elytra_flight_does_not_swing() {
    let (mut srv, mut c, mut w) = boot();
    let eid = srv.eid(N);
    srv.give(N, "firework_rocket", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "firework_rocket");
    c.sync(&mut srv, 2);
    c.clear_journal();
    w.clear_journal();
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    c.barrier(&mut srv);
    w.barrier(&mut srv);
    assert!(swings_of(&w, eid).is_empty(), "PASS: nothing to swing for");
    assert!(swings_of(&c, eid).is_empty(), "PASS: nothing to swing for");
}

#[test]
fn an_eye_with_no_structure_in_reach_is_consumed_without_a_swing() {
    let (mut srv, mut c, mut w) = boot();
    let eid = srv.eid(N);
    srv.give(N, "ender_eye", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "ender_eye");
    c.sync(&mut srv, 2);
    c.clear_journal();
    w.clear_journal();
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 4);
    c.barrier(&mut srv);
    w.barrier(&mut srv);
    let eye_type =
        mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:eye_of_ender").unwrap() as i32;
    let thrown = w
        .all::<wp::AddEntity>()
        .into_iter()
        .any(|p| p.entity_type == eye_type);
    assert!(!thrown, "no eye is thrown: the click is consumed");
    assert!(swings_of(&w, eid).is_empty(), "CONSUME: no swing for the others");
    assert!(swings_of(&c, eid).is_empty(), "CONSUME: no swing for the thrower");
}

#[test]
fn an_eye_with_no_structure_in_reach_starts_a_use_that_stays_active() {
    let (mut srv, mut c, _w) = boot();
    srv.give(N, "ender_eye", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "ender_eye");
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert!(
        srv.player(N).use_item_stack.is_some(),
        "EnderEyeItem.use starts the use before the search (EnderEyeItem)"
    );
    srv.tick_n(40);
    assert!(
        srv.player(N).use_item_stack.is_some(),
        "a zero-duration use never completes on its own (LivingEntity)"
    );
    c.release_use(&mut srv);
    c.sync_settled(&mut srv, 2);
    assert!(srv.player(N).use_item_stack.is_none(), "releasing the button stops the use");
}

#[test]
fn a_placed_block_swings_the_main_hand_for_the_others_only() {
    let (mut srv, mut c, mut w) = boot();
    let eid = srv.eid(N);
    srv.give(N, "stone", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "stone");
    c.sync(&mut srv, 2);
    c.clear_journal();
    w.clear_journal();
    // Top face of the platform block at (2, 200, 0): `BlockItem.place` returns SUCCESS
    // (`BlockItem`), which is PREDICTED, so only the others see the swing.
    c.place(&mut srv, mc_data::math::BlockPos::new(2, 200, 0), 1);
    c.sync(&mut srv, 4);
    c.barrier(&mut srv);
    w.barrier(&mut srv);
    assert_eq!(srv.block_name(mc_data::math::BlockPos::new(2, 201, 0)), "minecraft:stone", "the stone is placed");
    let seen = swings_of(&w, eid);
    assert_eq!(seen.len(), 1, "the watcher receives the placement swing");
    assert_eq!(seen[0].hand, 0, "the main hand placed it");
    assert!(swings_of(&c, eid).is_empty(), "PREDICTED: the placer already played its own swing");
}

#[test]
fn a_water_bucket_emptied_onto_the_floor_swings_predicted() {
    let (mut srv, mut c, mut w) = boot();
    let eid = srv.eid(N);
    srv.give(N, "water_bucket", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "water_bucket");
    c.sync(&mut srv, 2);
    // Same aim as `fluids.rs` `water_bucket_places_and_spreads`: the stone top face.
    c.look_at(&mut srv, Vec3::new(2.5, 200.6, 0.5));
    c.sync(&mut srv, 2);
    c.clear_journal();
    w.clear_journal();
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    c.barrier(&mut srv);
    w.barrier(&mut srv);
    assert_eq!(srv.count_item(N, "bucket"), 1, "the bucket empties (BucketItem)");
    let seen = swings_of(&w, eid);
    assert_eq!(seen.len(), 1, "SUCCESS (BucketItem): the watcher receives the swing");
    assert_eq!(seen[0].hand, 0, "the main hand was used");
    assert!(swings_of(&c, eid).is_empty(), "PREDICTED: the thrower already played its swing");
}

#[test]
fn a_glass_bottle_filled_from_water_swings_predicted() {
    let (mut srv, mut c, mut w) = boot();
    let eid = srv.eid(N);
    srv.cmd("setblock 2 201 0 minecraft:water");
    srv.give(N, "glass_bottle", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "glass_bottle");
    c.sync(&mut srv, 2);
    c.look_at(&mut srv, Vec3::new(2.5, 201.5, 0.5));
    c.sync(&mut srv, 2);
    c.clear_journal();
    w.clear_journal();
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    c.barrier(&mut srv);
    w.barrier(&mut srv);
    assert_eq!(srv.count_item(N, "glass_bottle"), 0, "the water hit fills the bottle (BottleItem)");
    let seen = swings_of(&w, eid);
    assert_eq!(seen.len(), 1, "SUCCESS (BottleItem): the watcher receives the swing");
    assert_eq!(seen[0].hand, 0, "the main hand was used");
    assert!(swings_of(&c, eid).is_empty(), "PREDICTED: the thrower already played its swing");
}

#[test]
fn a_lily_pad_placed_on_water_swings_predicted_and_is_consumed() {
    let (mut srv, mut c, mut w) = boot();
    let eid = srv.eid(N);
    srv.cmd("setblock 2 201 0 minecraft:water");
    srv.give(N, "lily_pad", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "lily_pad");
    c.sync(&mut srv, 2);
    c.look_at(&mut srv, Vec3::new(2.5, 201.5, 0.5));
    c.sync(&mut srv, 2);
    c.clear_journal();
    w.clear_journal();
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    c.barrier(&mut srv);
    w.barrier(&mut srv);
    assert_eq!(srv.count_item(N, "lily_pad"), 0, "BlockItem.place consumes one (BlockItem)");
    assert_eq!(srv.block_name(mc_data::math::BlockPos::new(2, 202, 0)), "minecraft:lily_pad", "the pad lands on the water");
    let seen = swings_of(&w, eid);
    assert_eq!(seen.len(), 1, "SUCCESS (BlockItem): the watcher receives the swing");
    assert_eq!(seen[0].hand, 0, "the main hand was used");
    assert!(swings_of(&c, eid).is_empty(), "PREDICTED: the thrower already played its swing");
}

#[test]
fn a_lily_pad_aimed_at_dry_air_fails_without_a_swing_and_is_kept() {
    let (mut srv, mut c, mut w) = boot();
    let eid = srv.eid(N);
    srv.give(N, "lily_pad", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "lily_pad");
    c.sync(&mut srv, 2);
    // Level with the eye: the ray misses every source. The miss cell above has
    // no water beneath it, so the pad cannot survive and the use FAILs.
    c.look_at(&mut srv, Vec3::new(0.5, 202.62, 4.5));
    c.sync(&mut srv, 2);
    c.clear_journal();
    w.clear_journal();
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    c.barrier(&mut srv);
    w.barrier(&mut srv);
    assert_eq!(srv.count_item(N, "lily_pad"), 1, "a failed placement keeps the item");
    assert!(swings_of(&w, eid).is_empty(), "FAIL does not swing (ServerGamePacketListenerImpl)");
    assert!(swings_of(&c, eid).is_empty(), "FAIL does not swing for the thrower either");
}
