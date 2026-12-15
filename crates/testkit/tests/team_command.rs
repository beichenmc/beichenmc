//! `/team` through the server (`TeamCommand`): the model fields of `PlayerTeam`,
//! every subcommand and the `SetPlayerTeam` broadcasts of `ServerScoreboard`.

use beichen_testkit::{FakeClient, TestServer};
use beichen_server::scoreboard::ScoreTeam;
use mc_protocol::packets::play_clientbound_ui as cbui;

const ALEX: &str = "TeamAlex";
const BOB: &str = "TeamBob";

fn team<'a>(srv: &'a TestServer, name: &str) -> &'a ScoreTeam {
    srv.server.players.scoreboard.team(name).unwrap_or_else(|| panic!("no team {name}"))
}

#[test]
fn team_crud_matches_vanilla() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();

    // `add`: the default display name is the team name (`TeamCommand.createTeam`).
    let out = srv.cmd("team add red");
    assert!(out.contains("Created team [red]"), "{out}");
    assert_eq!(team(&srv, "red").display_name.to_plain(), "red");
    // A second add is refused (`commands.team.add.duplicate`).
    let out = srv.cmd("team add red");
    assert!(out.contains("A team already exists by that name"), "{out}");

    // `/team add <name> <displayName>`.
    let out = srv.cmd("team add blue \"Blue Squad\"");
    assert!(out.contains("Created team [Blue Squad]"), "{out}");
    assert_eq!(team(&srv, "blue").display_name.to_plain(), "Blue Squad");

    // `list` (`TeamCommand.listTeams`).
    let out = srv.cmd("team list");
    assert!(out.contains("There are 2 team(s): [red], [Blue Squad]"), "{out}");

    // A member list of an empty team (`TeamCommand.listMembers`).
    let out = srv.cmd("team list red");
    assert!(out.contains("There are no members on team [red]"), "{out}");

    // `remove`: the reply counts the remaining teams (`TeamCommand.deleteTeam`).
    let out = srv.cmd("team remove blue");
    assert!(out.contains("Removed team [Blue Squad]"), "{out}");
    assert!(srv.server.players.scoreboard.team("blue").is_none());

    // An unknown team (`TeamArgument.getTeam`).
    let out = srv.cmd("team remove nope");
    assert!(out.contains("Unknown team 'nope'"), "{out}");
}

#[test]
fn join_leave_and_empty_follow_the_membership_rules() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    srv.player_mut(ALEX).op_level = 4;
    c.sync(&mut srv, 4);
    let mut d = FakeClient::connect(&mut srv, BOB);

    srv.cmd("team add red");
    srv.cmd("team add blue");

    // `join` by name (`TeamCommand.joinTeam`).
    let out = srv.cmd(&format!("team join red {ALEX}"));
    assert!(out.contains(&format!("Added {ALEX} to team [red]")), "{out}");
    assert_eq!(srv.server.players.scoreboard.team_of(ALEX).map(|(n, _)| n), Some("red"));

    // The join packet reaches the clients (`SetPlayerTeam::Join`).
    c.sync(&mut srv, 2);
    let joins: Vec<cbui::SetPlayerTeam> = c.all::<cbui::SetPlayerTeam>();
    assert!(
        joins.iter().any(|p| matches!(p, cbui::SetPlayerTeam::Join { name, players }
            if name == "red" && players == &vec![ALEX.to_string()])),
        "{joins:?}"
    );

    // Moving to another team leaves the first (`Scoreboard.addPlayerToTeam`).
    let out = srv.cmd(&format!("team join blue {ALEX}"));
    assert!(out.contains(&format!("Added {ALEX} to team [blue]")), "{out}");
    assert_eq!(srv.server.players.scoreboard.team_of(ALEX).map(|(n, _)| n), Some("blue"));
    assert!(srv.server.players.scoreboard.team_members("red").is_empty());

    // `team join <team>` with no members puts the executor on the team
    // (`TeamCommand`, `Collections.singleton(source.getEntityOrException())`).
    c.command(&mut srv, "team join red");
    srv.tick_n(2);
    assert_eq!(srv.server.players.scoreboard.team_of(ALEX).map(|(n, _)| n), Some("red"));

    // `leave`: every named holder leaves (`TeamCommand.leaveTeam`).
    let out = srv.cmd(&format!("team leave {ALEX}"));
    assert!(out.contains(&format!("Removed {ALEX} from any team")), "{out}");
    assert!(srv.server.players.scoreboard.team_of(ALEX).is_none());

    // Only an entry that was on a team counts (`TeamCommand.leaveTeam`, `Scoreboard.removePlayerFromTeam`):
    // ALEX is on none now, so the multiple form names 0 members.
    let out = srv.cmd(&format!("team leave {ALEX}"));
    assert!(out.contains("Removed 0 members from any team"), "{out}");

    // `empty` on a team with members, then again (`commands.team.empty.unchanged`).
    srv.cmd(&format!("team join red {ALEX}"));
    srv.cmd(&format!("team join red {BOB}"));
    let out = srv.cmd("team empty red");
    assert!(out.contains("Removed 2 member(s) from team [red]"), "{out}");
    assert!(srv.server.players.scoreboard.team_members("red").is_empty());
    let out = srv.cmd("team empty red");
    assert!(out.contains("Nothing changed. That team is already empty"), "{out}");
    let _ = d.pump(&mut srv);
}

#[test]
fn modify_fields_set_their_value_and_refuse_a_no_op() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    // A fresh `PlayerTeam` (`PlayerTeam`): friendly fire and friendly invisibility on,
    // no colour, every visibility/rule `always`.
    srv.cmd("team add red");
    let t = team(&srv, "red");
    assert!(t.friendly_fire && t.see_friendly_invisibles);
    assert_eq!(t.color, None);
    assert_eq!(t.nametag_visibility, cbui::TeamVisibility::Always);
    assert_eq!(t.death_message_visibility, cbui::TeamVisibility::Always);
    assert_eq!(t.collision_rule, cbui::TeamCollisionRule::Always);

    // `displayName` (`TeamCommand.setDisplayName`), then the same name again.
    let out = srv.cmd("team modify red displayName \"Red Ones\"");
    assert!(out.contains("Updated the name of team [Red Ones]"), "{out}");
    let out = srv.cmd("team modify red displayName \"Red Ones\"");
    assert!(out.contains("Nothing changed. That team already has that name"), "{out}");

    // `color` (`TeamCommand.setColor`) and `color reset`.
    let out = srv.cmd("team modify red color dark_red");
    assert!(out.contains("Updated the color for team [Red Ones] to dark_red"), "{out}");
    assert_eq!(team(&srv, "red").color, Some('4'));
    let out = srv.cmd("team modify red color dark_red");
    assert!(out.contains("Nothing changed. That team already has that color"), "{out}");
    let out = srv.cmd("team modify red color reset");
    assert!(out.contains("Cleared the color for team [Red Ones]"), "{out}");
    assert_eq!(team(&srv, "red").color, None);
    let out = srv.cmd("team modify red color reset");
    assert!(out.contains("Nothing changed. That team already has that color"), "{out}");
    // An unknown colour (`TeamColorArgument.ERROR_INVALID_VALUE`).
    let out = srv.cmd("team modify red color magenta");
    assert!(out.contains("Unknown color 'magenta'"), "{out}");

    // `friendlyFire` (`TeamCommand.setFriendlyFire`).
    let out = srv.cmd("team modify red friendlyFire false");
    assert!(out.contains("Disabled friendly fire for team [Red Ones]"), "{out}");
    assert!(!team(&srv, "red").friendly_fire);
    let out = srv.cmd("team modify red friendlyFire false");
    assert!(
        out.contains("Nothing changed. Friendly fire is already disabled for that team"),
        "{out}"
    );

    // `seeFriendlyInvisibles` (`TeamCommand.setFriendlySight`).
    let out = srv.cmd("team modify red seeFriendlyInvisibles false");
    assert!(out.contains("Team [Red Ones] can no longer see invisible teammates"), "{out}");
    assert!(!team(&srv, "red").see_friendly_invisibles);
    let out = srv.cmd("team modify red seeFriendlyInvisibles false");
    assert!(
        out.contains("Nothing changed. That team already can't see invisible teammates"),
        "{out}"
    );

    // `nametagVisibility` / `deathMessageVisibility`.
    let out = srv.cmd("team modify red nametagVisibility hideForOtherTeams");
    assert!(
        out.contains("Nametag visibility for team [Red Ones] is now \"Hide for other teams\""),
        "{out}"
    );
    assert_eq!(team(&srv, "red").nametag_visibility, cbui::TeamVisibility::HideForOtherTeams);
    let out = srv.cmd("team modify red nametagVisibility hideForOtherTeams");
    assert!(
        out.contains("Nothing changed. Nametag visibility is already that value"),
        "{out}"
    );
    let out = srv.cmd("team modify red deathMessageVisibility never");
    assert!(
        out.contains("Death message visibility for team [Red Ones] is now \"Never\""),
        "{out}"
    );
    assert_eq!(team(&srv, "red").death_message_visibility, cbui::TeamVisibility::Never);

    // `collisionRule`.
    let out = srv.cmd("team modify red collisionRule pushOwnTeam");
    assert!(out.contains("Collision rule for team [Red Ones] is now \"Push own team\""), "{out}");
    assert_eq!(team(&srv, "red").collision_rule, cbui::TeamCollisionRule::PushOwnTeam);
    let out = srv.cmd("team modify red collisionRule pushOwnTeam");
    assert!(out.contains("Nothing changed. Collision rule is already that value"), "{out}");

    // `prefix` / `suffix` — the source's line only, no admin copy.
    let out = srv.cmd("team modify red prefix \"[R] \"");
    assert!(out.contains("Team prefix set to [R]"), "{out}");
    assert_eq!(team(&srv, "red").prefix, "[R] ");
    let out = srv.cmd("team modify red suffix \"!\"");
    assert!(out.contains("Team suffix set to !"), "{out}");
    assert_eq!(team(&srv, "red").suffix, "!");

    // Every change announced itself as a `Change` packet carrying the new parameters
    // (`ServerScoreboard.onTeamChanged`).
    // The last edit above (collision rule) must reach the client before the journal is read. A fixed
    // tick count races the network reader, so step until that packet is journaled, bounded.
    let mut changes: Vec<cbui::SetPlayerTeam> = Vec::new();
    for _ in 0..200 {
        c.sync(&mut srv, 1);
        changes = c.all::<cbui::SetPlayerTeam>();
        let landed = changes.iter().any(|p| {
            matches!(p, cbui::SetPlayerTeam::Change { name, parameters }
                if name == "red" && parameters.collision_rule == cbui::TeamCollisionRule::PushOwnTeam)
        });
        if landed {
            break;
        }
    }
    let last = changes
        .iter()
        .rev()
        .find_map(|p| match p {
            cbui::SetPlayerTeam::Change { name, parameters } if name == "red" => Some(parameters.clone()),
            _ => None,
        })
        .expect("a Change packet for red");
    assert_eq!(last.display_name.to_plain(), "Red Ones");
    assert_eq!(last.player_prefix.to_plain(), "[R] ");
    assert_eq!(last.player_suffix.to_plain(), "!");
    assert_eq!(last.nametag_visibility, cbui::TeamVisibility::HideForOtherTeams);
    assert_eq!(last.collision_rule, cbui::TeamCollisionRule::PushOwnTeam);
    assert_eq!(last.color, None, "the colour was cleared again");
    assert!(!last.options.friendly_fire);
    assert!(!last.options.see_friendly_invisibles);
}

#[test]
fn a_new_client_receives_the_teams_on_join() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("team add red \"Red Ones\"");
    srv.cmd("team modify red color red");
    srv.cmd(&format!("team join red {ALEX}"));

    // `PlayerList.placeNewPlayer` replays every team (`PlayerList`).
    let mut c = FakeClient::connect(&mut srv, ALEX);
    c.sync(&mut srv, 4);
    let teams: Vec<cbui::SetPlayerTeam> = c.all::<cbui::SetPlayerTeam>();
    let add = teams
        .iter()
        .find_map(|p| match p {
            cbui::SetPlayerTeam::Add { name, parameters, players } if name == "red" => {
                Some((parameters.clone(), players.clone()))
            }
            _ => None,
        })
        .expect("the team was replayed");
    assert_eq!(add.0.display_name.to_plain(), "Red Ones");
    assert_eq!(add.0.color, Some(cbui::TeamColor(12)), "red is TeamColor id 12");
    assert_eq!(add.1, vec![ALEX.to_string()]);
}

#[test]
fn teams_survive_a_scoreboard_save_and_read() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("team add red \"Red Ones\"");
    srv.cmd("team modify red color red");
    srv.cmd("team modify red prefix \"[R] \"");
    srv.cmd(r#"team modify red suffix {text:"!",italic:true}"#);
    srv.cmd("team modify red friendlyFire false");
    srv.cmd(&format!("team join red {ALEX}"));
    // `save-all flush` blocks until the queued writes are on disk (`SaveAllCommand`).
    srv.cmd("save-all flush");

    // `ScoreboardSaveData.Packed.teams` (`ScoreboardSaveData`) round-trips through
    // `data/scoreboard.dat`; `Scoreboard.loadPlayerTeam` (`Scoreboard`) reads it back.
    let dir = srv.server.overworld().world.dir.clone();
    let board = beichen_server::scoreboard::read(&dir);
    let t = board.team("red").expect("team read back");
    assert_eq!(t.display_name.to_plain(), "Red Ones");
    assert_eq!(t.color, Some('c'));
    assert_eq!(t.prefix, "[R] ");
    assert_eq!(t.suffix_component(), mc_protocol::text::Text::literal("!").italic());
    assert!(!t.friendly_fire);
    assert_eq!(board.team_members("red"), vec![ALEX.to_string()]);
}
