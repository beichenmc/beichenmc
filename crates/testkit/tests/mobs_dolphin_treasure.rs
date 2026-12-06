//! `Dolphin.DolphinSwimToTreasureGoal` (`Dolphin`) and the fish feed that sets
//! `gotFish` (`Dolphin.mobInteract`, `Dolphin`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use std::collections::HashSet;

const N: &str = "DolphinTreasureT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("time set 6000");
    c.sync(&mut srv, 4);
    (srv, c)
}

/// A dolphin with `NoAI`: `Mob.serverAiStep` does not run, so no goal (the treasure goal included) ticks on the
/// interact barrier. The dolphin sits in water, which refills its air, so zeroing the air alone does not hold the goal back.
fn summon_dolphin(srv: &mut TestServer) -> i32 {
    let before: HashSet<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    srv.cmd("summon minecraft:dolphin 2.0 201.0 0.5 {NoAI:1b}");
    srv.tick_n(2);
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == "minecraft:dolphin")
        .map(|e| e.eid)
        .expect("dolphin after summon")
}

fn got_fish(srv: &TestServer, eid: i32) -> bool {
    match &srv.server.entity_of(eid).expect("entity").data {
        EntData::Mob(m) => matches!(m.variant, MobVariant::Dolphin { got_fish: true, .. }),
        _ => false,
    }
}

/// Feeding a raw cod (`#minecraft:fishes`) sets `gotFish` on the dolphin.
#[test]
fn feeding_a_fish_sets_got_fish() {
    let (mut srv, mut c) = boot();
    let d = summon_dolphin(&mut srv);
    assert!(!got_fish(&srv, d), "a fresh dolphin has not got a fish");
    srv.give(N, "cod", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "cod");
    c.interact_entity(&mut srv, d, 0);
    assert!(got_fish(&srv, d), "the fed dolphin has got a fish");
}

/// With `gotFish` set and no `#minecraft:dolphin_located` structure in range, the treasure
/// goal starts, finds nothing, is stuck, and its `stop()` clears `gotFish`.
#[test]
fn a_fed_dolphin_with_no_treasure_in_range_clears_got_fish() {
    let (mut srv, mut c) = boot();
    let d = summon_dolphin(&mut srv);
    srv.give(N, "cod", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "cod");
    c.interact_entity(&mut srv, d, 0);
    assert!(got_fish(&srv, d), "the feed set gotFish before the AI runs");
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(d).expect("dolphin").data {
        m.no_ai = false;
    }
    srv.tick_n(10);
    assert!(!got_fish(&srv, d), "the stuck treasure goal reset gotFish");
}
