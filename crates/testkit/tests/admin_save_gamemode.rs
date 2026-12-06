//! `/save-all`, `/save-on`, `/save-off`, `/defaultgamemode` (SaveAllCommand,
//! SaveOnCommand, SaveOffCommand, DefaultGameModeCommands): the
//! save lines, the already-on/already-off refusals of `MinecraftServer.setAutoSave`, and the
//! default game type new players join with.

use beichen_testkit::TestServer;

#[test]
fn save_toggles_follow_vanilla_and_defaultgamemode_sets_the_join_mode() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");

    // `save-all`: the progress line, then the success line (`saveEverything` ran).
    let out = srv.cmd("save-all");
    assert!(out.contains("Saving the game (this may take a moment!)"), "{out}");
    assert!(out.contains("Saved the game"), "{out}");
    let out = srv.cmd("save-all flush");
    assert!(out.contains("Saved the game"), "{out}");

    // Autosave starts on: `save-on` is refused, `save-off` turns it off.
    let out = srv.cmd("save-on");
    assert!(out.contains("Saving is already turned on"), "{out}");
    let out = srv.cmd("save-off");
    assert!(out.contains("Automatic saving is now disabled"), "{out}");
    assert!(srv.server.overworld().world.no_save, "every level's noSave is set");
    let out = srv.cmd("save-off");
    assert!(out.contains("Saving is already turned off"), "{out}");
    let out = srv.cmd("save-on");
    assert!(out.contains("Automatic saving is now enabled"), "{out}");
    assert!(!srv.server.overworld().world.no_save);

    // `defaultgamemode`: the success line names the mode (`GameType.getLongDisplayName`), and the
    // join path reads the new default.
    let out = srv.cmd("defaultgamemode creative");
    assert!(out.contains("The default game mode is now Creative Mode"), "{out}");
    assert_eq!(srv.server.core.config.gamemode, "creative");
    srv.cmd("defaultgamemode survival");
    assert_eq!(srv.server.core.config.gamemode, "survival");
}
