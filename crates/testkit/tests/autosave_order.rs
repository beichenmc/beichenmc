//! M1: one autosave cycle stores every player before any chunk or entity chunk of that cycle, and `level.dat` after the
//! level's chunks. `MinecraftServer.saveEverything` saves the players first (`MinecraftServer`), and
//! `MinecraftServer.saveAllChunks` writes the level data after the chunks (`MinecraftServer`).
//!
//! The order is read off the save trace (`beichen_world::savetrace`): the tick thread's hand-over to each writer (`queued`)
//! and each writer's completion (`written`). The queued order is what the fix controls; the written order is the disk order.
//! The trace is process-global, so this file is a binary of its own with one test.

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::savetrace;

/// The kind of each recorded event of `phase` (`queued` or `written`), in order: `player`, `chunk`, `entity` or `level.dat`.
fn kinds(events: &[String], phase: &str) -> Vec<String> {
    events
        .iter()
        .filter(|e| e.split(' ').next() == Some(phase))
        .map(|e| e.split(' ').nth(1).unwrap_or_default().to_string())
        .collect()
}

/// Assert the cycle's order: every player before every chunk and entity chunk, and `level.dat` last.
fn assert_players_then_chunks_then_level_dat(kinds: &[String], phase: &str, events: &[String]) {
    let count = |k: &str| kinds.iter().filter(|x| x.as_str() == k).count();
    assert_eq!(count("player"), 2, "{phase}: both players are stored by the cycle: {events:?}");
    assert!(count("chunk") >= 3, "{phase}: the three dirty block chunks are stored: {events:?}");
    assert!(count("entity") >= 1, "{phase}: the entity chunk is stored: {events:?}");
    assert_eq!(count("level.dat"), 1, "{phase}: level.dat is written once: {events:?}");

    let last_player = kinds.iter().rposition(|k| k == "player").unwrap();
    let first_chunk = kinds.iter().position(|k| k == "chunk" || k == "entity").unwrap();
    assert!(
        last_player < first_chunk,
        "{phase}: a chunk or entity chunk was handed over before every player was stored (order {kinds:?}): {events:?}"
    );
    assert_eq!(kinds.last().map(String::as_str), Some("level.dat"), "{phase}: level.dat comes after the level's chunks: {kinds:?}");
}

#[test]
fn an_autosave_cycle_stores_players_before_chunks_and_level_dat_last() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _alex = FakeClient::connect(&mut srv, "AutoAlex");
    let _steve = FakeClient::connect(&mut srv, "AutoSteve");
    // Dirty block chunks (-1,-1), (-1,0) and (0,0), and an entity in chunk (0,0): every one is due in the cycle.
    srv.cmd("setblock -3 201 -3 minecraft:stone");
    srv.cmd("setblock -3 201 3 minecraft:stone");
    srv.cmd("setblock 3 201 3 minecraft:stone");
    srv.summon_plain("minecraft:cow", 2.5, 201.0, 2.5);
    srv.tick_n(2);

    // The next tick is the autosave (`World::tick`: the countdown reaches zero).
    srv.server.overworld_mut().world.autosave_ticks = 1;
    savetrace::arm();
    srv.tick();
    // The cycle's chunk sweep and the writers run over the following ticks; the drain makes the file writes land.
    srv.tick_n(300);
    beichen_world::fswriter::drain();
    let events = savetrace::take();

    assert!(
        events.iter().any(|e| e == "written level.dat"),
        "the cycle did not finish within 300 ticks: {events:?}"
    );
    assert_players_then_chunks_then_level_dat(&kinds(&events, "queued"), "queued", &events);
    assert_players_then_chunks_then_level_dat(&kinds(&events, "written"), "written", &events);
}
