//! `/gamemode` (`GameModeCommand`): a player already in the mode is not changed,
//! not logged and not counted. `setMode` returns the count of players `setGameMode` changed (the
//! `count++`), and `setGameMode` logs and counts only a change (`player.setGameMode(type)`
//! false otherwise). `logGamemodeChange` sends the target `gameMode.changed` ("Your game mode has been updated to %s")
//! when `send_command_feedback` is on, and the source `commands.gamemode.success.other` ("Set %s's game
//! mode to %s"). The mode names are `gameMode.<name>` ("Creative Mode", en_us.json).

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "GmBot";

/// The target's line is `Component.translatable("gameMode.changed", mode)` (`GameModeCommand`), read
/// from the `SystemChat` packets the client received.
fn changed_lines(c: &FakeClient) -> usize {
    c.all::<mc_protocol::packets::play_clientbound_ui::SystemChat>()
        .iter()
        .filter(|s| {
            matches!(&s.content.content, mc_protocol::text::TextContent::Translatable { key, .. } if key == "gameMode.changed")
        })
        .count()
}

#[test]
fn a_gamemode_already_in_effect_changes_nothing_and_counts_zero() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    assert!(c.joined, "{N} did not reach play: {:?}", c.kicked);
    c.sync(&mut srv, 5);
    srv.cmd("scoreboard objectives add gm dummy");
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;

    // First change: survival -> creative. `setGameMode` is true, so the source line names the target and
    // the mode, the target gets `gameMode.changed`, and the count is 1.
    let out = srv.cmd("execute store result score Tally gm run gamemode creative GmBot");
    assert_eq!(out, "Set GmBot's game mode to Creative Mode");
    assert_eq!(
        srv.server.players.scoreboard.score("Tally", "gm").map(|s| s.value),
        Some(1)
    );
    assert_eq!(srv.player(N).gamemode, beichen_player::GAMEMODE_CREATIVE);
    c.sync(&mut srv, 5);
    assert_eq!(
        changed_lines(&c),
        1,
        "the target is told once that its mode changed; it received {:?}; send_command_feedback reads {} (stored {:?})",
        c.all::<mc_protocol::packets::play_clientbound_ui::SystemChat>()
            .iter()
            .map(|s| format!("{:?}", s.content))
            .collect::<Vec<_>>(),
        beichen_server::world::gamerules::get_bool(&srv.server.core.gamerules, "send_command_feedback"),
        srv.server.core.gamerules.get("send_command_feedback")
    );

    // Second call, same mode: `setGameMode` is false (`ServerPlayerGameMode.changeGameModeForPlayer`), so nothing
    // is logged, the target hears nothing new, and the count is 0 (the `count++` is not reached).
    let out = srv.cmd("execute store result score Tally gm run gamemode creative GmBot");
    assert_eq!(out, "", "no change, no feedback line");
    assert_eq!(
        srv.server.players.scoreboard.score("Tally", "gm").map(|s| s.value),
        Some(0)
    );
    assert_eq!(
        srv.player(N).gamemode,
        beichen_player::GAMEMODE_CREATIVE,
        "the mode is unchanged"
    );
    c.sync(&mut srv, 5);
    assert_eq!(
        changed_lines(&c),
        1,
        "the target was not told a second time"
    );
}
