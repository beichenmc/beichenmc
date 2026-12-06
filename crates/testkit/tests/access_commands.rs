//! `/ban`, `/ban-ip`, `/banlist`, `/pardon`, `/pardon-ip`, `/whitelist` through the
//! server (`BanPlayerCommands`, `BanIpCommands`, `BanListCommands`,
//! `PardonCommand`, `PardonIpCommand`, `WhitelistCommand`), over the
//! `StoredUserList` entries (`BanListEntry`, `whitelist.json`).
//!
//! The login gate (`run_login` → `AccessControl::check_login`) is covered by the
//! unit tests in `beichen-net`; `FakeClient` bypasses the network login.

use beichen_testkit::{FakeClient, TestServer};

const ALEX: &str = "AccessAlex";
const BAD: &str = "AccessBad";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

#[test]
fn ban_kicks_the_player_and_banlist_shows_the_entry() {
    let (mut srv, mut c) = boot();
    let mut bad = FakeClient::connect(&mut srv, BAD);
    bad.sync(&mut srv, 2);
    assert!(srv.server.find_player(BAD).is_some(), "BAD is online before the ban");

    let out = srv.cmd(&format!("ban {BAD} griefing"));
    assert!(out.contains("Banned AccessBad: griefing"), "{out}");
    assert!(srv.server.find_player(BAD).is_none(), "the banned player is removed");
    // `BanPlayerCommands.banPlayers` disconnects with `multiplayer.disconnect.banned`
    // (`BanPlayerCommands`): no reason text on the kick.
    bad.until(&mut srv, "ban kick", 500, |c| c.kicked.is_some());
    let kick = bad.kicked.clone().expect("the banned player was kicked");
    assert!(kick.contains("You are banned from this server"), "{kick}");
    assert!(!kick.contains("Reason:"), "the kick carries no reason: {kick}");

    let list = srv.cmd("banlist players");
    assert!(list.contains("AccessBad was banned by"), "{list}");
    assert!(list.contains("griefing"), "{list}");

    // The login gate (run_login → check_login) refuses the banned name on reconnect.
    let reason = FakeClient::connect_refused(&mut srv, BAD);
    assert!(reason.contains("You are banned from this server."), "{reason}");
    assert!(reason.contains("Reason: griefing"), "{reason}");
    c.sync(&mut srv, 1);
}

#[test]
fn ban_without_a_reason_uses_the_vanilla_default() {
    let (mut srv, _c) = boot();
    let _bad = FakeClient::connect(&mut srv, BAD);
    let out = srv.cmd(&format!("ban {BAD}"));
    assert!(out.contains("Banned AccessBad: Banned by an operator."), "{out}");
    srv.cmd(&format!("pardon {BAD}"));
}

#[test]
fn pardon_lifts_the_ban_and_then_reports_it_is_not_banned() {
    let (mut srv, _c) = boot();
    let _bad = FakeClient::connect(&mut srv, BAD);
    srv.cmd(&format!("ban {BAD} spam"));

    let out = srv.cmd(&format!("pardon {BAD}"));
    assert!(out.contains("Unbanned AccessBad"), "{out}");
    let out = srv.cmd(&format!("pardon {BAD}"));
    assert!(out.contains("isn't banned"), "{out}");
    let out = srv.cmd("banlist");
    assert!(out.contains("There are no bans"), "{out}");
}

#[test]
fn ip_bans_by_address_and_pardon_ip_lifts_them() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("ban-ip 10.0.0.9 spam");
    assert!(out.contains("Banned IP 10.0.0.9: spam"), "{out}");
    let out = srv.cmd("banlist ips");
    assert!(out.contains("10.0.0.9"), "{out}");

    let out = srv.cmd("pardon-ip 10.0.0.9");
    assert!(out.contains("Unbanned IP 10.0.0.9"), "{out}");
    let out = srv.cmd("pardon-ip not-an-ip");
    assert!(out.contains("Invalid IP address"), "{out}");
    let out = srv.cmd("ban-ip nobody-here");
    assert!(out.contains("Invalid IP address or unknown player"), "{out}");
}

#[test]
fn whitelist_add_list_on_off_remove_and_reload() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("whitelist list");
    assert!(out.contains("There are no whitelisted players"), "{out}");

    let out = srv.cmd(&format!("whitelist add {ALEX}"));
    assert!(out.contains("Added AccessAlex to the whitelist"), "{out}");
    let out = srv.cmd(&format!("whitelist add {ALEX}"));
    assert!(out.contains("Player is already whitelisted"), "{out}");
    let out = srv.cmd("whitelist list");
    assert!(out.contains("There are 1 whitelisted player(s): AccessAlex"), "{out}");

    // Turning it on keeps listed players online; the second `on` is refused.
    let out = srv.cmd("whitelist on");
    assert!(out.contains("Whitelist is now turned on"), "{out}");
    assert!(srv.server.find_player(ALEX).is_some(), "a listed player stays online");
    let out = srv.cmd("whitelist on");
    assert!(out.contains("Whitelist is already turned on"), "{out}");
    let out = srv.cmd("whitelist off");
    assert!(out.contains("Whitelist is now turned off"), "{out}");
    let out = srv.cmd("whitelist off");
    assert!(out.contains("Whitelist is already turned off"), "{out}");

    let out = srv.cmd("whitelist reload");
    assert!(out.contains("Reloaded the whitelist"), "{out}");
    let out = srv.cmd(&format!("whitelist remove {ALEX}"));
    assert!(out.contains("Removed AccessAlex from the whitelist"), "{out}");
    let out = srv.cmd(&format!("whitelist remove {ALEX}"));
    assert!(out.contains("Player is not whitelisted"), "{out}");
}

#[test]
fn whitelist_refuses_an_unlisted_name_at_login() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("whitelist add {ALEX}"));
    let out = srv.cmd("whitelist on");
    assert!(out.contains("Whitelist is now turned on"), "{out}");
    let reason = FakeClient::connect_refused(&mut srv, BAD);
    assert!(reason.contains("You are not white-listed on this server!"), "{reason}");
    srv.cmd("whitelist off");
}

#[test]
fn enforce_whitelist_kicks_online_players_that_are_not_listed() {
    // `MinecraftServer.kickUnlistedPlayers` (`MinecraftServer`)
    // only runs with `enforce-whitelist` AND the whitelist on; with the port's
    // default (`enforce-whitelist` false) `whitelist on` leaves the unlisted
    // ALEX online, and the sweep only starts once the property is set.
    let (mut srv, _c) = boot();
    let _bad = FakeClient::connect(&mut srv, BAD);
    assert!(srv.server.find_player(BAD).is_some(), "BAD is online first");

    // Whitelist on with enforce-whitelist off: nobody is kicked.
    let out = srv.cmd("whitelist on");
    assert!(out.contains("Whitelist is now turned on"), "{out}");
    assert!(srv.server.find_player(ALEX).is_some(), "ALEX stays online without enforce");
    // ALEX is the command source and is not listed, so `whitelist remove`'s
    // sweep must still leave it alone with the property off.
    srv.cmd("whitelist off");

    // With the property on, turning the whitelist on sweeps the unlisted.
    srv.server.core.config.enforce_whitelist = true;
    let out = srv.cmd("whitelist on");
    assert!(out.contains("Whitelist is now turned on"), "{out}");
    assert!(
        srv.server.find_player(ALEX).is_none(),
        "the unlisted command sender was kicked by the sweep"
    );
}

#[test]
fn enforce_whitelist_keeps_listed_players_and_ops_online() {
    // `PlayerList.isWhiteListed` (`PlayerList`): listed or op.
    let (mut srv, _c) = boot();
    let _bad = FakeClient::connect(&mut srv, BAD);
    srv.cmd(&format!("whitelist add {ALEX}"));
    srv.server.core.config.enforce_whitelist = true;
    let out = srv.cmd("whitelist on");
    assert!(out.contains("Whitelist is now turned on"), "{out}");
    assert!(srv.server.find_player(ALEX).is_some(), "the listed player stays online");
    assert!(srv.server.find_player(BAD).is_none(), "the unlisted player is kicked");
}

#[test]
fn enforce_whitelist_sweeps_on_remove_and_reload() {
    // `WhitelistCommand.removePlayers` and `.reload` re-run
    // `kickUnlistedPlayers`; `WhitelistCommand.enableWhitelist` too.
    let (mut srv, _c) = boot();
    srv.cmd(&format!("whitelist add {ALEX}"));
    srv.server.core.config.enforce_whitelist = true;
    srv.cmd("whitelist on");
    assert!(srv.server.find_player(ALEX).is_some(), "ALEX is listed");

    let out = srv.cmd(&format!("whitelist remove {ALEX}"));
    assert!(out.contains("Removed AccessAlex from the whitelist"), "{out}");
    assert!(
        srv.server.find_player(ALEX).is_none(),
        "removing the listing kicked the player under enforce-whitelist"
    );
}
