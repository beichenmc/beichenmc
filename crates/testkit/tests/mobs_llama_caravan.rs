//! `LlamaFollowCaravanGoal` (`LlamaFollowCaravanGoal`, `Llama`): a free
//! llama joins the nearest leashed llama (`firstIsLeashed`), trails it at two blocks, and
//! leaves when the chain loses its leash.

use beichen_player::entity::store::EntData;
use beichen_testkit::{coord, FakeClient, TestServer};
use std::collections::HashSet;

const N: &str = "CaravanT";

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

fn llama_at(srv: &mut TestServer, x: f64) -> i32 {
    let before: HashSet<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let x = coord(x);
    let out = srv.cmd(&format!("summon minecraft:llama {x} 201.0 0.5 {{NoAI:0b}}"));
    assert!(out.contains("Summoned"), "summon llama: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == "minecraft:llama")
        .map(|e| e.eid)
        .expect("llama after summon")
}

fn pos(srv: &TestServer, eid: i32) -> (f64, f64) {
    let p = srv.server.entity_of(eid).expect("entity").pos;
    (p.x, p.z)
}

fn mob(srv: &TestServer, eid: i32) -> &beichen_player::entity::living::MobData {
    match &srv.server.entity_of(eid).expect("entity").data {
        EntData::Mob(m) => m,
        _ => panic!("not a mob"),
    }
}

fn caravan_head(srv: &TestServer, eid: i32) -> Option<i32> {
    mob(srv, eid).ai.state.llama_caravan_head
}

fn caravan_tail(srv: &TestServer, eid: i32) -> Option<i32> {
    mob(srv, eid).ai.state.llama_caravan_tail
}

#[test]
fn a_free_llama_joins_a_leashed_llama_and_trails_it() {
    let (mut srv, mut c) = boot();
    let a = llama_at(&mut srv, 4.5);
    let b = llama_at(&mut srv, 9.5);
    srv.give(N, "lead", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "lead");
    c.interact_entity(&mut srv, a, 0);
    assert!(mob(&srv, a).leash.is_some(), "A is leashed to the player");

    let mut joined = false;
    for _ in 0..20 {
        srv.tick();
        if caravan_head(&srv, b) == Some(a) {
            joined = true;
            break;
        }
    }
    assert!(joined, "B joins A's caravan");
    assert_eq!(caravan_tail(&srv, a), Some(b), "A's tail is B");

    for _ in 0..80 {
        srv.tick();
    }
    let (ax, az) = pos(&srv, a);
    let (bx, bz) = pos(&srv, b);
    let d = ((ax - bx).powi(2) + (az - bz).powi(2)).sqrt();
    assert!(d < 4.0, "B trails A at about two blocks: distance {d}");
}

#[test]
fn a_llama_leaves_the_caravan_when_the_chain_loses_its_leash() {
    let (mut srv, mut c) = boot();
    let a = llama_at(&mut srv, 4.5);
    let b = llama_at(&mut srv, 9.5);
    srv.give(N, "lead", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "lead");
    c.interact_entity(&mut srv, a, 0);
    for _ in 0..20 {
        srv.tick();
        if caravan_head(&srv, b) == Some(a) {
            break;
        }
    }
    assert_eq!(caravan_head(&srv, b), Some(a), "B joined first");

    // Unleash A: `firstIsLeashed(B, 0)` now fails, so `canContinueToUse` is false and the
    // goal's `stop()` calls `leaveCaravan()` on both sides.
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(a).expect("A").data {
        m.leash = None;
    }
    for _ in 0..5 {
        srv.tick();
    }
    assert_eq!(caravan_head(&srv, b), None, "B left the caravan");
    assert_eq!(caravan_tail(&srv, a), None, "A's tail was cleared");
}
