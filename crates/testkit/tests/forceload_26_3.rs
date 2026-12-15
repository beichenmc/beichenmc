//! `/forceload remove all` (`ForceLoadCommand`): every chunk the source's
//! level forces is unmarked, then `commands.forceload.removed.all` ("Unmarked all force loaded chunks in %s", with the
//! dimension id as the argument) goes out, and the command returns 0 (`ForceLoadCommand`).

use beichen_testkit::TestServer;

#[test]
fn forceload_resolves_relative_and_local_columns_at_the_source() {
    let mut srv = TestServer::new().expect("boot");
    let chunk = mc_data::math::ChunkPos::new(4, -2);
    srv.cmd("execute positioned 65 64 -30 run forceload add ^ ^");
    assert!(srv.server.overworld().world.force_loaded.contains(&chunk));
    srv.cmd("execute positioned 81 64 -30 run forceload remove ~-16 ~");
    assert!(!srv.server.overworld().world.force_loaded.contains(&chunk));
}

#[test]
fn remove_all_unmarks_every_forced_chunk_and_names_the_dimension() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("scoreboard objectives add fl dummy");

    // `forceload add 0 0` marks one chunk (ForceLoadCommand.changeForceLoad).
    srv.cmd("forceload add 0 0");
    assert!(
        !srv.server.overworld().world.force_loaded.is_empty(),
        "the chunk at 0,0 is force loaded before the remove"
    );

    // `commands.forceload.removed.all` (en_us.json) with the dimension `minecraft:overworld`
    // (`source.getLevel().dimension().identifier()`, ForceLoadCommand).
    let out = srv.cmd("execute store result score Tally fl run forceload remove all");
    assert_eq!(
        out,
        "Unmarked all force loaded chunks in minecraft:overworld"
    );
    assert!(
        srv.server.overworld().world.force_loaded.is_empty(),
        "remove all unmarks every forced chunk in the level"
    );
    // `return 0` (ForceLoadCommand).
    assert_eq!(
        srv.server.players.scoreboard.score("Tally", "fl").map(|s| s.value),
        Some(0)
    );
}

#[test]
fn forceload_query_matches_vanilla_messages_and_chunk_pos_as_long_order() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("scoreboard objectives add fl dummy");

    // 0 chunks -> commands.forceload.added.none, returns 0.
    let none = srv.cmd("execute store result score Tally fl run forceload query");
    assert_eq!(
        none,
        "No force loaded chunks were found in minecraft:overworld"
    );
    assert_eq!(
        srv.server.players.scoreboard.score("Tally", "fl").map(|s| s.value),
        Some(0)
    );

    // 1 chunk -> commands.forceload.list.single, returns 1.
    srv.cmd("forceload add 0 0");
    let single = srv.cmd("execute store result score Tally fl run forceload query");
    assert_eq!(
        single,
        "A force loaded chunk was found in minecraft:overworld at: [0, 0]"
    );
    assert_eq!(
        srv.server.players.scoreboard.score("Tally", "fl").map(|s| s.value),
        Some(1)
    );

    // Query specific coordinates (present vs absent).
    assert_eq!(
        srv.cmd("forceload query 5 5"),
        "Chunk at [0, 0] in minecraft:overworld is marked for force loading"
    );
    assert_eq!(
        srv.cmd("forceload query 80 80"),
        "Chunk at [5, 5] in minecraft:overworld is not marked for force loading"
    );

    // Multiple chunks across positive & negative coordinates: vanilla sorts by
    // signed 64-bit `ChunkPos.asLong(x, z)` = `(x as u32) | ((z as u32) << 32)`.
    srv.cmd("forceload remove all");
    srv.cmd("forceload add -16 -16 15 15"); // chunks (-1..=0, -1..=0) -> 4 chunks
    let multi = srv.cmd("execute store result score Tally fl run forceload query");
    assert_eq!(
        multi,
        "4 force loaded chunks were found in minecraft:overworld at: [0, -1], [-1, -1], [0, 0], [-1, 0]"
    );
    assert_eq!(
        srv.server.players.scoreboard.score("Tally", "fl").map(|s| s.value),
        Some(4)
    );

    // Console stdin (`source_name == "Server"`) must not echo `/say` in `ctx.output`,
    // because `console.rs` logs non-empty replies while `/say` already logs via `tracing::info!`.
    let console_say = srv.server.run_command(None, "Server", "say ping", 4);
    assert!(
        console_say.is_empty(),
        "console stdin /say must not return duplicate reply text (got {console_say:?})"
    );
    let rcon_say = srv.server.run_command(None, "rcon", "say ping", 4);
    assert_eq!(rcon_say, "[rcon] ping");
}
