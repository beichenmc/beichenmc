//! The two client-visible effects of the `immediate_respawn` game rule, plus
//! the `limited_crafting` twin that shares the same vanilla code path.
//!
//! Vanilla anchors (26.3):
//! - `PlayerList` — `placeNewPlayer` reads
//!   `boolean immediateRespawn = gameRules.get(GameRules.IMMEDIATE_RESPAWN);`
//!   and fills the login packet's `showDeathScreen` with `!immediateRespawn`.
//! - `MinecraftServer` — `onGameRuleChanged`: for
//!   `LIMITED_CRAFTING` or `IMMEDIATE_RESPAWN` it builds one
//!   `ClientboundGameEventPacket(type, value ? 1.0F : 0.0F)` and sends it to
//!   every player in the list.
//! - `ClientboundGameEventPacket` — `IMMEDIATE_RESPAWN` is
//!   `new Type(11)`, `LIMITED_CRAFTING` is `new Type(12)`.
//! - `GameRules` — both rules default to `false`.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::Decode;
use mc_protocol::packets::configuration as cfg;
use mc_protocol::packets::play_clientbound_world as wp;

/// `ClientboundGameEventPacket.IMMEDIATE_RESPAWN` (`ClientboundGameEventPacket`).
const IMMEDIATE_RESPAWN: u8 = 11;
/// `ClientboundGameEventPacket.LIMITED_CRAFTING` (`ClientboundGameEventPacket`).
const LIMITED_CRAFTING: u8 = 12;

/// Every `GameEvent` of `event` the client has received, in arrival order.
fn game_events(c: &FakeClient, event: u8) -> Vec<wp::GameEvent> {
    c.all::<wp::GameEvent>()
        .into_iter()
        .filter(|g| g.event == event)
        .collect()
}

/// Complete a real join and return the play-state login packet the server
/// sent for it.
///
/// `FakeClient::connect` consumes that packet internally
/// (`expect::<wp::Login>`), so the join is driven by hand here the way
/// `connect_opts` does it: `connect_without_finish` parks the connection in
/// the configuration phase with an empty journal, the server holds
/// `finish_configuration` behind the spawn gate (`PrepareSpawnTask`; an ack
/// sent earlier is swallowed by the spawn wait), so wait for that frame,
/// acknowledge it, and read the login `PlayerList.placeNewPlayer` builds.
fn connect_and_read_login(srv: &mut TestServer, name: &str) -> (FakeClient, wp::Login) {
    let mut c = FakeClient::connect_without_finish(srv, name);
    c.until(srv, "finish_configuration", 30_000, |c| {
        c.seen_ids().contains(&cfg::FinishConfiguration::ID)
    });
    c.send(
        cfg::ServerboundFinishConfiguration::ID,
        &cfg::ServerboundFinishConfiguration,
    );
    let login: wp::Login = c.expect(srv, 30_000);
    (c, login)
}

/// `PlayerList`: `showDeathScreen` is `!immediate_respawn` of the
/// level the player joins, read when the login packet is built — not at
/// respawn time, and not Paper-gated (the vanilla join carries it).
#[test]
fn the_login_packet_negates_the_immediate_respawn_rule() {
    let mut srv = TestServer::new().expect("boot");

    // The rule is ON before the first join.
    let out = srv.cmd("gamerule immediate_respawn true");
    assert!(out.contains("is now set to true"), "{out}");
    let (mut first, login) = connect_and_read_login(&mut srv, "IrTrue");
    assert!(
        !login.show_death_screen,
        "immediate_respawn ON must suppress the death screen (`!immediateRespawn`)"
    );
    first.quit(&mut srv);

    // …and OFF for the second join, which must restore the death screen.
    let out = srv.cmd("gamerule immediate_respawn false");
    assert!(out.contains("is now set to false"), "{out}");
    let (_second, login) = connect_and_read_login(&mut srv, "IrFalse");
    assert!(
        login.show_death_screen,
        "immediate_respawn OFF must show the death screen"
    );
}

/// `MinecraftServer`: a `gamerule` change of
/// `immediate_respawn` (event 11) or `limited_crafting` (event 12) sends one
/// `ClientboundGameEventPacket` with param `value ? 1.0F : 0.0F` to every
/// player — one packet per player per rule change, nothing per tick.
#[test]
fn a_gamerule_change_broadcasts_the_game_event_to_every_player() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, "IrLive");
    c.sync(&mut srv, 2);
    c.clear_journal();

    let out = srv.cmd("gamerule immediate_respawn true");
    assert!(out.contains("is now set to true"), "{out}");
    c.until(&mut srv, "IMMEDIATE_RESPAWN 1.0", 100, |c| {
        game_events(c, IMMEDIATE_RESPAWN)
            .iter()
            .any(|g| g.param == 1.0)
    });
    assert_eq!(
        game_events(&c, IMMEDIATE_RESPAWN).len(),
        1,
        "the rule change sends exactly one IMMEDIATE_RESPAWN event (got {:?})",
        game_events(&c, IMMEDIATE_RESPAWN)
    );

    c.clear_journal();
    let out = srv.cmd("gamerule immediate_respawn false");
    assert!(out.contains("is now set to false"), "{out}");
    c.until(&mut srv, "IMMEDIATE_RESPAWN 0.0", 100, |c| {
        game_events(c, IMMEDIATE_RESPAWN)
            .iter()
            .any(|g| g.param == 0.0)
    });
    assert_eq!(
        game_events(&c, IMMEDIATE_RESPAWN).len(),
        1,
        "the second rule change sends exactly one IMMEDIATE_RESPAWN event (got {:?})",
        game_events(&c, IMMEDIATE_RESPAWN)
    );

    // The same vanilla branch sends `LIMITED_CRAFTING` = 12 for
    // `limited_crafting` (`MinecraftServer`).
    c.clear_journal();
    let out = srv.cmd("gamerule limited_crafting true");
    assert!(out.contains("is now set to true"), "{out}");
    c.until(&mut srv, "LIMITED_CRAFTING 1.0", 100, |c| {
        game_events(c, LIMITED_CRAFTING)
            .iter()
            .any(|g| g.param == 1.0)
    });
    assert!(
        game_events(&c, IMMEDIATE_RESPAWN).is_empty(),
        "a limited_crafting change must not send the immediate_respawn event (got {:?})",
        game_events(&c, IMMEDIATE_RESPAWN)
    );
}

/// The name the death tests join under.
const DEAD: &str = "ImmDeath";

/// How the player dies: `/kill` (the deferred command pass) or a fatal fall
/// that `hurt_player` applies outside the tick, the two entry points a UHC
/// elimination takes.
#[derive(Clone, Copy, Debug)]
enum Cause {
    Kill,
    Fall,
}

/// A survival player on a platform with `immediate_respawn` set to `rule`,
/// the join packets drained so the journal holds only the death.
fn boot_for_death(rule: bool) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, DEAD);
    srv.tp(DEAD, 0.5, 201.0, 0.5);
    srv.player_mut(DEAD).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("gamerule immediate_respawn {rule}"));
    srv.tick();
    c.sync(&mut srv, 2);
    c.clear_journal();
    (srv, c)
}

fn kill_player(srv: &mut TestServer, cause: Cause) {
    match cause {
        Cause::Kill => {
            srv.cmd(&format!("kill {DEAD}"));
        }
        Cause::Fall => {
            let eid = srv.eid(DEAD);
            srv.player_mut(DEAD).on_ground = true;
            srv.player_mut(DEAD).fall_distance = 30.0;
            srv.player_mut(DEAD).last_fall_distance = 30.0;
            let src = beichen_server::gameplay::health::mk_simple_source("minecraft:fall");
            beichen_server::gameplay::health::hurt_player(&mut srv.server, eid, src, 1000.0, None);
        }
    }
}

/// Journal positions of the death packets: `player_combat_kill`, the first
/// `update_health` carrying health 0, and the `respawn` packet.
fn death_order(c: &FakeClient) -> (Option<usize>, Option<usize>, Option<usize>) {
    let journal = c.packets();
    let kill = journal.iter().position(|(id, _)| *id == wp::PlayerCombatKill::ID);
    let zero_health = journal.iter().position(|(id, body)| {
        *id == wp::SetHealth::ID
            && wp::SetHealth::decode(&mut &body[..]).is_ok_and(|h| h.health == 0.0)
    });
    let respawn = journal.iter().position(|(id, _)| *id == wp::Respawn::ID);
    (kill, zero_health, respawn)
}

/// `ServerPlayer.die` (`ServerPlayer`) sends
/// `player_combat_kill`, then `ServerPlayer.doTick`'s health gate sends
/// `update_health` with 0 (`ServerPlayer`). With
/// `immediate_respawn` the client's respawn follows, so the 0-health update
/// must reach the client before the respawn packet, and the player is alive
/// again afterwards. A respawn sent in the death tick would reset health to
/// 20 before that update, and the client would never see 0.
#[test]
fn immediate_respawn_shows_zero_health_before_the_respawn() {
    for cause in [Cause::Kill, Cause::Fall] {
        let (mut srv, mut c) = boot_for_death(true);
        kill_player(&mut srv, cause);
        c.sync_settled(&mut srv, 6);

        let (kill, zero_health, respawn) = death_order(&c);
        let kill = kill.unwrap_or_else(|| panic!("{cause:?}: player_combat_kill sent"));
        let zero_health = zero_health
            .unwrap_or_else(|| panic!("{cause:?}: update_health with health 0 sent"));
        let respawn = respawn.unwrap_or_else(|| panic!("{cause:?}: respawn sent"));
        assert!(
            kill < zero_health && zero_health < respawn,
            "{cause:?}: order must be kill({kill}) < health 0({zero_health}) < respawn({respawn})"
        );
        let p = srv.player(DEAD);
        assert!(!p.dead, "{cause:?}: alive after the immediate respawn");
        assert!(p.health > 0.0, "{cause:?}: health restored (got {})", p.health);
    }
}

/// `immediate_respawn` OFF keeps the death screen: the death sends the kill
/// packet and health 0, but no respawn until the client's
/// `PERFORM_RESPAWN` (`ServerGamePacketListenerImpl`).
#[test]
fn a_death_without_immediate_respawn_waits_for_the_death_screen() {
    for cause in [Cause::Kill, Cause::Fall] {
        let (mut srv, mut c) = boot_for_death(false);
        kill_player(&mut srv, cause);
        c.sync_settled(&mut srv, 6);

        let (kill, zero_health, respawn) = death_order(&c);
        let kill = kill.unwrap_or_else(|| panic!("{cause:?}: player_combat_kill sent"));
        let zero_health = zero_health
            .unwrap_or_else(|| panic!("{cause:?}: update_health with health 0 sent"));
        assert!(kill < zero_health, "{cause:?}: kill({kill}) before health 0({zero_health})");
        assert!(respawn.is_none(), "{cause:?}: no respawn without the death-screen click");
        assert!(srv.player(DEAD).dead, "{cause:?}: still dead on the death screen");

        c.clear_journal();
        c.respawn(&mut srv);
        c.sync_settled(&mut srv, 4);
        assert!(c.saw::<wp::Respawn>(), "{cause:?}: the click sends the respawn packet");
        assert!(!srv.player(DEAD).dead, "{cause:?}: alive after the click");
    }
}

/// A fresh connection to a saved corpse receives zero health, not a replay
/// of the original combat-kill packet. The 26.3 client opens the message-less
/// screen or sends PERFORM_RESPAWN itself (`Gui`).
/// The 26.3 wire probe measured [0] health and no kill/respawn on both logins;
/// PERFORM_RESPAWN then yielded one respawn packet and health 20.
#[test]
fn reconnecting_dead_requires_a_new_client_respawn_request() {
    for rule in [false, true] {
        let (mut srv, mut c) = boot_for_death(false);
        srv.cmd("gamerule keep_inventory false");
        srv.cmd(&format!("spawnpoint {DEAD} 0 201 0"));
        srv.tp(DEAD, 4.5, 201.0, 4.5);
        srv.give(DEAD, "diamond", 1);
        c.sync_settled(&mut srv, 4);
        if rule {
            // Persist a heal effect with the corpse: the first tick after
            // login must not heal away its zero-health state.
            srv.cmd(&format!("effect give {DEAD} regeneration 60 6"));
        }
        let death_pos = srv.player(DEAD).pos;
        kill_player(&mut srv, Cause::Kill);
        c.until(&mut srv, "original death packet", 100, |c| c.saw::<wp::PlayerCombatKill>());
        assert!(srv.player(DEAD).dead);
        c.quit(&mut srv);
        assert!(!srv.server.players.player_name_index.contains_key("immdeath"), "logout saved the dead player");

        srv.cmd(&format!("gamerule immediate_respawn {rule}"));
        let (mut rejoined, login) = connect_and_read_login(&mut srv, DEAD);
        rejoined.sync_settled(&mut srv, 4);
        let p = srv.player(DEAD);
        let health: Vec<_> = rejoined.all::<wp::SetHealth>().iter().map(|h| h.health).collect();
        let kill = rejoined.saw::<wp::PlayerCombatKill>();
        let respawn = rejoined.saw::<wp::Respawn>();
        let inventory_empty = p.inventory.slots.iter().all(|s| s.0.is_none());
        eprintln!(
            "immediate={rule} rejoin: mode={} health={} dead={} pos={:?} inventory_empty={inventory_empty} \
             health_packets={health:?} combat_kill={kill} respawn={respawn}",
            p.gamemode, p.health, p.dead, p.pos
        );
        assert_eq!(p.gamemode, beichen_player::GAMEMODE_SURVIVAL);
        assert_eq!(p.pos, death_pos);
        assert!(inventory_empty);
        assert!(p.dead && p.health == 0.0, "the loaded player is still dead");
        if rule {
            assert!(!p.effects.is_empty(), "the saved regeneration effect was loaded");
        }
        assert_eq!(login.show_death_screen, !rule);
        assert_eq!(health, [0.0], "the initial zero-health packet drives the client's GUI fallback");
        assert!(!kill && !respawn, "the server replays neither death nor respawn");
        let join_position = rejoined.all::<wp::PlayerPosition>().first().expect("join teleport").change.pos;
        assert_eq!(join_position, death_pos);

        rejoined.respawn(&mut srv);
        rejoined.until(&mut srv, "requested respawn", 100, |c| c.saw::<wp::Respawn>());
        rejoined.sync_settled(&mut srv, 2);
        let p = srv.player(DEAD);
        assert!(!p.dead && p.health == 20.0);
        assert_eq!(rejoined.all::<wp::SetHealth>().last().expect("respawn health").health, 20.0);
        assert_eq!(rejoined.all::<wp::Respawn>()[0].data_to_keep, 0);
        assert_ne!(p.pos, death_pos, "the normal respawn leaves the death location");
        assert!(p.inventory.slots.iter().all(|s| s.0.is_none()));
    }
}
