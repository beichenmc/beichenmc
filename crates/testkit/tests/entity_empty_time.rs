//! `ServerLevel.tick`'s `emptyTime` gate (`ServerLevel`): with no
//! player in the level and no dimension-keeping ticket, `emptyTime` climbs one
//! per tick, and once it reaches 300 the entity loop stops (item ages freeze);
//! a player joining resets it to 0 and the next tick reads 1.
//!
//! The overworld keeps its chunks resident through `force_loaded_mode` pins
//! only (the Meetups lobby and plugin-ticket model). Those pins must not keep
//! the dimension active, or the gate would never close.

use beichen_player::entity::store::EntData;
use beichen_server::level::EMPTY_TIME_LIMIT;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, ChunkPos};

const N: &str = "EmptyT";

/// A stone floor at y=200 (x, z in ±15) with the chunks around the origin
/// resident through residency pins alone.
fn boot_pinned_floor() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 1);
    for cx in -1..=1 {
        for cz in -1..=1 {
            srv.server.overworld_mut().world.force_loaded_mode.insert(ChunkPos::new(cx, cz));
        }
    }
    assert!(
        !srv.server.overworld().keeps_dimension_active(false),
        "residency pins alone do not keep the dimension active"
    );
    srv.cmd("fill -15 199 -15 15 199 15 minecraft:bedrock");
    srv.cmd("fill -15 200 -15 15 200 15 minecraft:stone");
    srv.cmd("fill -15 201 -15 15 215 15 minecraft:air");
    srv
}

fn item_age(srv: &TestServer, eid: i32) -> i32 {
    match &srv.server.entity_of(eid).expect("item alive").data {
        EntData::Item { age, .. } => *age,
        _ => panic!("not an item"),
    }
}

#[test]
fn item_age_stops_past_the_empty_time_limit_and_resumes_on_join() {
    let mut srv = boot_pinned_floor();
    // An item with no `Item` is discarded on load (`ItemEntity`), so the summon names a stack.
    let out = srv.cmd(r#"summon item 2 201 2 {Item:{id:"minecraft:stone",count:1}}"#);
    assert!(out.contains("Summoned"), "item summon failed: {out}");
    srv.tick_n(1);
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::Item { .. }))
        .map(|e| e.eid)
        .expect("item in the store");

    // No player: each tick the entity loop runs iff `emptyTime < 300` after
    // this tick's increment (`ServerLevel`).
    let (mut ran, mut idle) = (0u32, 0u32);
    for _ in 0..340 {
        let before = item_age(&srv, eid);
        srv.tick_n(1);
        let after = item_age(&srv, eid);
        let empty = srv.server.overworld().empty_time;
        if empty < EMPTY_TIME_LIMIT {
            ran += 1;
            assert_eq!(after, before + 1, "the entity loop runs at emptyTime {empty}");
        } else {
            idle += 1;
            assert_eq!(after, before, "the entity loop is skipped at emptyTime {empty}");
        }
    }
    assert!(
        ran > 0 && idle >= 40,
        "the gate closes at emptyTime 300 (ran {ran}, idle {idle})"
    );
    assert!(srv.server.overworld().empty_time >= EMPTY_TIME_LIMIT);

    // A player joins: the level keeps its dimension active, so each tick
    // resets `emptyTime` and then counts it to 1 (`ServerLevel`).
    let frozen = item_age(&srv, eid);
    let _c = FakeClient::connect(&mut srv, N);
    // Away from the item, so no pickup can remove it.
    srv.tp(N, -12.5, 201.0, -12.5);
    for i in 0..5 {
        let before = item_age(&srv, eid);
        srv.tick_n(1);
        assert_eq!(
            item_age(&srv, eid),
            before + 1,
            "a joined player lets the item age again (tick {i})"
        );
        assert_eq!(srv.server.overworld().empty_time, 1, "reset to 0, then counted to 1");
    }
    assert!(item_age(&srv, eid) > frozen);
}
