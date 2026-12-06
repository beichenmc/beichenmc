//! `/forceload remove all` (`ForceLoadCommand`): every chunk the source's
//! level forces is unmarked, then `commands.forceload.removed.all` ("Unmarked all force loaded chunks in %s", with the
//! dimension id as the argument) goes out, and the command returns 0 (`ForceLoadCommand`).

use beichen_testkit::TestServer;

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
