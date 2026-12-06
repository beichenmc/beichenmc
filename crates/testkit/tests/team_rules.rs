//! Scoreboard team rules the client sees, and the player sweep attack they change.
//!
//! - The death screen (`ClientboundPlayerCombatKillPacket`) goes to the victim alone (`ServerPlayer.die`,
//!   `ServerPlayer`); with `show_death_messages` off it carries `CommonComponents.EMPTY`.
//! - The death chat line follows the victim's team `deathMessageVisibility` (`ServerPlayer`;
//!   `PlayerList.broadcastSystemToTeam` / `broadcastSystemToAllExceptTeam`, `PlayerList`).
//! - A team member's name in a death message is `PlayerTeam.formatNameForTeam` (`Player.getDisplayName`,
//!   `Player`).
//! - A tamed pet's death reaches its owner (`TamableAnimal.die`, `TamableAnimal`).
//! - A player sweep attack skips the attacker's teammates (`Player.doSweepAttack`, `Player`).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

/// A survival player at `(x, 201, z)` on the test platform.
fn join(srv: &mut TestServer, name: &str, x: f64, z: f64) -> FakeClient {
    let c = FakeClient::connect(srv, name);
    srv.tp(name, x, 201.0, z);
    srv.player_mut(name).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c
}

/// The last death chat line the client received (a system chat whose content is a `death.` key).
fn death_line(c: &FakeClient) -> Option<String> {
    c.chat
        .iter()
        .filter(|(who, text)| who == "*server*" && text.starts_with("death."))
        .map(|(_, text)| text.clone())
        .next_back()
}

fn death_screen_received(c: &FakeClient) -> bool {
    !c.all::<wp::PlayerCombatKill>().is_empty()
}

#[test]
fn the_death_screen_goes_to_the_victim_alone() {
    let mut srv = boot();
    let mut victim = join(&mut srv, "TrVictim", 0.5, 0.5);
    let mut other = join(&mut srv, "TrOther", 1.5, 0.5);
    srv.cmd("kill TrVictim");
    victim.until(&mut srv, "the victim's death screen", 200, death_screen_received);
    other.sync(&mut srv, 20);
    assert!(
        other.all::<wp::PlayerCombatKill>().is_empty(),
        "a bystander gets no death screen: ServerPlayer.die sends it on the dying connection only (ServerPlayer)"
    );
}

#[test]
fn with_show_death_messages_off_the_death_screen_is_empty() {
    let mut srv = boot();
    let mut victim = join(&mut srv, "TrQuiet", 0.5, 0.5);
    let mut other = join(&mut srv, "TrQuietO", 1.5, 0.5);
    srv.cmd("gamerule show_death_messages false");
    srv.cmd("kill TrQuiet");
    victim.until(&mut srv, "the victim's death screen", 200, death_screen_received);
    let screens = victim.all::<wp::PlayerCombatKill>();
    assert!(
        screens[0].message.to_plain().is_empty(),
        "showDeathMessages off sends CommonComponents.EMPTY (ServerPlayer), got {:?}",
        screens[0].message.to_plain()
    );
    other.sync(&mut srv, 20);
    assert!(death_line(&victim).is_none() && death_line(&other).is_none(), "no death chat line");
}

/// Kills `TrV` (on team `red` with `TrM` when `visibility` is set) and reports who received the death chat line as
/// `(victim, mate, outsider)`. `expect` names the recipients to wait for, so the others are checked after the same tick.
fn chat_recipients(visibility: Option<&str>, expect: (bool, bool, bool)) -> (bool, bool, bool) {
    let mut srv = boot();
    let mut victim = join(&mut srv, "TrV", 0.5, 0.5);
    let mut mate = join(&mut srv, "TrM", 1.5, 0.5);
    let mut outsider = join(&mut srv, "TrO", 2.5, 0.5);
    if let Some(visibility) = visibility {
        srv.cmd("team add red");
        srv.cmd("team join red TrV");
        srv.cmd("team join red TrM");
        srv.cmd(&format!("team modify red deathMessageVisibility {visibility}"));
    }
    srv.cmd("kill TrV");
    victim.until(&mut srv, "the victim's death screen", 200, death_screen_received);
    if expect.0 {
        victim.until(&mut srv, "the victim's death chat line", 200, |c| death_line(c).is_some());
    }
    if expect.1 {
        mate.until(&mut srv, "the mate's death chat line", 200, |c| death_line(c).is_some());
    }
    if expect.2 {
        outsider.until(&mut srv, "the outsider's death chat line", 200, |c| death_line(c).is_some());
    }
    victim.sync(&mut srv, 20);
    mate.sync(&mut srv, 20);
    outsider.sync(&mut srv, 20);
    (death_line(&victim).is_some(), death_line(&mate).is_some(), death_line(&outsider).is_some())
}

#[test]
fn the_death_chat_line_follows_the_victims_team_rule() {
    assert_eq!(
        chat_recipients(None, (true, true, true)),
        (true, true, true),
        "no team: broadcastSystemMessage reaches everyone (ServerPlayer)"
    );
    assert_eq!(
        chat_recipients(Some("always"), (true, true, true)),
        (true, true, true),
        "ALWAYS reaches everyone (ServerPlayer)"
    );
    assert_eq!(
        chat_recipients(Some("hideForOtherTeams"), (false, true, false)),
        (false, true, false),
        "HIDE_FOR_OTHER_TEAMS: the victim's teammates, not the victim (PlayerList)"
    );
    assert_eq!(
        chat_recipients(Some("hideForOwnTeam"), (false, false, true)),
        (false, false, true),
        "HIDE_FOR_OWN_TEAM: the players on another team, not the victim's team (PlayerList)"
    );
    assert_eq!(
        chat_recipients(Some("never"), (false, false, false)),
        (false, false, false),
        "NEVER reaches nobody"
    );
}

#[test]
fn a_death_message_names_a_team_member_with_the_team_format() {
    let mut srv = boot();
    let mut victim = join(&mut srv, "TrNamed", 0.5, 0.5);
    srv.cmd("team add red");
    srv.cmd("team join red TrNamed");
    srv.cmd("team modify red prefix [R]");
    srv.cmd("team modify red suffix !");
    srv.cmd("team modify red color red");
    srv.cmd("kill TrNamed");
    victim.until(&mut srv, "the victim's death screen", 200, death_screen_received);
    let team = srv.server.players.scoreboard.team("red").expect("team red");
    let expected = format!("{}TrNamed{}", team.prefix_component().to_plain(), team.suffix_component().to_plain());
    assert_ne!(expected, "TrNamed", "the team has a prefix and a suffix");
    let msg = victim.all::<wp::PlayerCombatKill>()[0].message.to_plain();
    assert!(
        msg.contains(&expected),
        "{msg:?} names the victim with its team format {expected:?} (Player.getDisplayName, Player)"
    );
}

#[test]
fn a_tamed_pets_death_message_reaches_its_owner() {
    let mut srv = boot();
    let mut owner = join(&mut srv, "TrPetO", 0.5, 0.5);
    let mut other = join(&mut srv, "TrPetX", 1.5, 0.5);
    let u = srv.player("TrPetO").identity.uuid.as_u128();
    let owner_nbt = format!(
        "[I;{},{},{},{}]",
        (u >> 96) as u32 as i32,
        (u >> 64) as u32 as i32,
        (u >> 32) as u32 as i32,
        u as u32 as i32
    );
    let out = srv.cmd(&format!(
        "summon minecraft:wolf 2.5 201.0 0.5 {{Tags:[\"trpet\"],Tame:1b,Sitting:0b,Owner:{owner_nbt}}}"
    ));
    assert!(out.contains("Summoned"), "wolf summon: {out}");
    srv.tick();
    srv.cmd("kill @e[tag=trpet]");
    owner.until(&mut srv, "the owner's pet death line", 200, |c| death_line(c).is_some());
    other.sync(&mut srv, 20);
    assert!(death_line(&other).is_none(), "a player who does not own the pet gets nothing");
}

#[test]
fn a_sweep_attack_spares_the_attackers_teammates() {
    let mut srv = boot();
    let mut attacker = join(&mut srv, "TrSwA", 0.5, 0.5);
    let _mate = join(&mut srv, "TrSwT", 2.5, 0.5);
    let _bystander = join(&mut srv, "TrSwB", 2.5, 1.5);
    srv.cmd("team add red");
    srv.cmd("team join red TrSwA");
    srv.cmd("team join red TrSwT");
    srv.give("TrSwA", "diamond_sword", 1);
    attacker.hold(&mut srv, "diamond_sword");
    let zombie = srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, "{NoAI:1b,Silent:1b,PersistenceRequired:1b}");
    attacker.sync(&mut srv, 15);
    let mate_hp = srv.player("TrSwT").health;
    let bystander_hp = srv.player("TrSwB").health;
    attacker.attack(&mut srv, zombie);
    srv.tick();
    assert_eq!(
        srv.player("TrSwT").health,
        mate_hp,
        "the attacker's teammate is not swept, friendly fire or not (Player.doSweepAttack, Player)"
    );
    assert!(
        srv.player("TrSwB").health < bystander_hp,
        "a bystander beside the target is swept (the sweep ran)"
    );
}
