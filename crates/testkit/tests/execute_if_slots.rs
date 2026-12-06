//! `execute if|unless slots` (`ExecuteCommand`):
//! the condition counts the slots its `SlotSourceArgument` selects (`SlotCollection.size()`),
//! for an entity source (`EntityItemAccessor.getSlots`) or a container block
//! (`BlockItemAccessor.getSlots`). `if` passes on a non-zero count, `unless` fails with it.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "SlotsCmd";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

#[test]
fn if_slots_counts_the_selected_entity_slots() {
    let (mut srv, _c) = boot();
    // `hotbar.*` selects nine slots, `armor.*` four, whatever they hold.
    let out = srv.cmd(&format!("execute if slots entity {N} hotbar.*"));
    assert!(out.contains("Test passed. Count: 9"), "{out}");
    let out = srv.cmd(&format!("execute if slots entity {N} armor.*"));
    assert!(out.contains("Test passed. Count: 4"), "{out}");
    let out = srv.cmd(&format!("execute if slots entity {N} hotbar.0"));
    assert!(out.contains("Test passed. Count: 1"), "{out}");
}

#[test]
fn unless_slots_fails_with_the_slot_count() {
    let (mut srv, _c) = boot();
    // `ERROR_CONDITIONAL_FAILED_COUNT` (`ExecuteCommand`): a non-zero count fails `unless`.
    let out = srv.cmd(&format!("execute unless slots entity {N} hotbar.*"));
    assert!(out.contains("Test failed. Count: 9"), "{out}");
}

#[test]
fn if_slots_on_a_container_counts_its_slots() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 2 201 2 minecraft:chest");
    let out = srv.cmd("execute if slots block 2 201 2 container.*");
    assert!(out.contains("Test passed. Count: 27"), "{out}");
    let out = srv.cmd("execute if slots block 2 201 2 container.0");
    assert!(out.contains("Test passed. Count: 1"), "{out}");
}

#[test]
fn if_slots_on_a_non_container_is_an_error() {
    let (mut srv, _c) = boot();
    // The platform stone at y=200 is not a container (`BlockItemAccessor`).
    let out = srv.cmd("execute if slots block 2 200 2 container.*");
    assert!(out.contains("Source position 2, 200, 2 is not a container"), "{out}");
}

#[test]
fn if_slots_with_run_gates_the_tail() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 2 201 2 minecraft:chest");
    // A non-zero count runs the tail; `run` on a failing condition does not.
    srv.cmd("execute if slots block 2 201 2 container.* run setblock 1 200 0 minecraft:gold_block");
    assert_eq!(
        srv.block_name(mc_data::math::BlockPos::new(1, 200, 0)),
        "minecraft:gold_block",
        "`execute if slots` with a non-zero count must run its tail"
    );
    srv.cmd("setblock 1 200 0 minecraft:stone");
    srv.cmd("execute if slots entity @e[type=zombie,tag=nomatch] weapon.* run setblock 1 200 0 minecraft:gold_block");
    srv.cmd("execute if slots block 2 200 2 container.* run setblock 1 200 0 minecraft:gold_block");
    assert_eq!(
        srv.block_name(mc_data::math::BlockPos::new(1, 200, 0)),
        "minecraft:stone",
        "a zero-count or erroring `execute if slots` must not run its tail"
    );
}
