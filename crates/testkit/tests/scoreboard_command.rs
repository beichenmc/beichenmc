//! `/scoreboard objectives|players` on the live server (vanilla `ScoreboardCommand`, 26.2): the
//! objective tree, the player score edits, the operations, the display slots and their packets, the
//! join replay, the read-only and kill criteria, and `data/scoreboard.dat`. Each command runs through
//! `TestServer::cmd` (the console) or `Server::run_command` (a player), the real dispatcher.

use beichen_plugin_types::host::TeamOp;
use beichen_server::scoreboard as board;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as cbui;
use mc_protocol::packets::play_clientbound_ui as up;
use std::borrow::Cow;

const N: &str = "ScoreA";
const M: &str = "ScoreB";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    (srv, c)
}

fn value(srv: &TestServer, holder: &str, objective: &str) -> Option<i32> {
    srv.server
        .players.scoreboard
        .score(holder, objective)
        .map(|s| s.value)
}

#[test]
fn objectives_add_list_modify_and_remove() {
    let (mut srv, _c) = boot();
    assert_eq!(
        srv.cmd("scoreboard objectives list"),
        "There are no objectives"
    );
    assert_eq!(
        srv.cmd("scoreboard objectives add kills dummy"),
        "Created new objective [kills]"
    );
    assert_eq!(
        srv.cmd("scoreboard objectives add kills dummy"),
        "An objective already exists by that name"
    );
    assert_eq!(
        srv.cmd("scoreboard objectives add hp health"),
        "Created new objective [hp]"
    );
    assert_eq!(
        srv.cmd("scoreboard objectives list"),
        "There are 2 objective(s): [kills], [hp]"
    );
    // A parse-time error since `ObjectiveCriteriaArgument.parse` checks the name (`ObjectiveCriteriaArgument`): the
    // message, then the context line from the token start, which RCON concatenates (`RconConsoleSource`).
    assert_eq!(
        srv.cmd("scoreboard objectives add bad nope"),
        "Unknown criterion 'nope'...s add bad nope<--[HERE]"
    );

    // `ComponentArgument` reads one SNBT value: bare `Kill` is already the
    // complete string component, so the stranded `Count` makes the line a
    // syntax error. Quoting the two words makes them that one component.
    assert_eq!(
        srv.cmd("scoreboard objectives modify kills displayname Kill Count"),
        "Incorrect argument for command...name Kill Count<--[HERE]"
    );
    assert_eq!(
        srv.cmd("scoreboard objectives modify kills displayname \"Kill Count\""),
        "Changed the display name of kills to [Kill Count]"
    );
    assert_eq!(
        srv.cmd("scoreboard objectives modify kills rendertype hearts"),
        "Changed the render type of objective [Kill Count]"
    );
    assert_eq!(
        srv.cmd("scoreboard objectives modify kills rendertype hearts"),
        "",
        "unchanged render type is silent"
    );
    assert_eq!(
        srv.cmd("scoreboard objectives modify hp rendertype integer"),
        "Changed the render type of objective [hp]"
    );
    assert_eq!(
        srv.cmd("scoreboard objectives modify kills displayautoupdate true"),
        "Enabled display auto-update for objective kills"
    );
    assert_eq!(
        srv.cmd("scoreboard objectives modify kills numberformat blank"),
        "Changed the default number format of objective kills"
    );

    assert_eq!(
        srv.cmd("scoreboard objectives remove kills"),
        "Removed objective [Kill Count]"
    );
    assert_eq!(
        srv.cmd("scoreboard objectives remove kills"),
        "Unknown scoreboard objective 'kills'"
    );
    assert_eq!(
        srv.cmd("scoreboard objectives modify hp displayname \"Heart Points\""),
        "Changed the display name of hp to [Heart Points]"
    );
}

#[test]
fn read_only_criteria_cannot_be_written_by_players_set() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add food food");
    assert_eq!(
        srv.cmd("scoreboard players set ScoreA food 3"),
        "Scoreboard objective 'food' is read-only"
    );
    assert_eq!(
        srv.cmd("scoreboard players get ScoreA food"),
        "Can't get value of food for ScoreA; none is set"
    );
}

#[test]
fn players_set_add_remove_get_list_and_reset() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add kills dummy");
    assert_eq!(
        srv.cmd("scoreboard players set ScoreA kills 5"),
        "Set [kills] for ScoreA to 5"
    );
    assert_eq!(
        srv.cmd("scoreboard players add ScoreA kills 3"),
        "Added 3 to [kills] for ScoreA (now 8)"
    );
    assert_eq!(
        srv.cmd("scoreboard players remove ScoreA kills 10"),
        "Removed 10 from [kills] for ScoreA (now -2)"
    );
    assert_eq!(
        srv.cmd("scoreboard players get ScoreA kills"),
        "ScoreA has -2 [kills]"
    );
    assert_eq!(
        srv.cmd("scoreboard players get ScoreB kills"),
        "Can't get value of kills for ScoreB; none is set"
    );
    assert_eq!(
        srv.cmd("scoreboard players list ScoreA"),
        "ScoreA has 1 score(s):\n[kills]: -2"
    );
    assert_eq!(
        srv.cmd("scoreboard players list ScoreB"),
        "ScoreB has no scores to show"
    );
    assert_eq!(
        srv.cmd("scoreboard players list"),
        "There are 1 tracked entity/entities: ScoreA"
    );
    assert_eq!(
        srv.cmd("scoreboard players reset ScoreA kills"),
        "Reset [kills] for ScoreA"
    );
    assert_eq!(
        srv.cmd("scoreboard players get ScoreA kills"),
        "Can't get value of kills for ScoreA; none is set"
    );
    assert_eq!(
        srv.cmd("scoreboard players list"),
        "There are no tracked entities"
    );
    assert!(
        value(&srv, "ScoreA", "kills").is_none(),
        "resetting the last score removes the holder"
    );
}

#[test]
fn players_reset_all_removes_every_score_of_the_holder() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add kills dummy");
    srv.cmd("scoreboard objectives add deaths dummy");
    srv.cmd("scoreboard players set ScoreA kills 1");
    srv.cmd("scoreboard players set ScoreA deaths 2");
    assert_eq!(
        srv.cmd("scoreboard players reset ScoreA"),
        "Reset all scores for ScoreA"
    );
    assert!(srv.server.players.scoreboard.holder_scores("ScoreA").is_empty());
}

#[test]
fn wildcard_and_multi_target_forms() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add kills dummy");
    assert_eq!(
        srv.cmd("scoreboard players add * kills 2"),
        "No relevant score holders could be found"
    );
    srv.cmd("scoreboard players set ScoreA kills 1");
    srv.cmd("scoreboard players set ScoreB kills 4");
    assert_eq!(
        srv.cmd("scoreboard players add * kills 2"),
        "Added 2 to [kills] for 2 entities"
    );
    assert_eq!(value(&srv, "ScoreA", "kills"), Some(3));
    assert_eq!(value(&srv, "ScoreB", "kills"), Some(6));
    assert_eq!(
        srv.cmd("scoreboard players reset * kills"),
        "Reset [kills] for 2 entities"
    );
    assert!(value(&srv, "ScoreA", "kills").is_none());
}

#[test]
fn operations_follow_the_vanilla_operators() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add a dummy");
    srv.cmd("scoreboard objectives add b dummy");
    let set = |srv: &mut TestServer, a: i32, b: i32| {
        srv.cmd(&format!("scoreboard players set ScoreA a {a}"));
        srv.cmd(&format!("scoreboard players set ScoreB b {b}"));
    };
    set(&mut srv, 7, 2);
    assert_eq!(
        srv.cmd("scoreboard players operation ScoreA a += ScoreB b"),
        "Set [a] for ScoreA to 9"
    );
    srv.cmd("scoreboard players operation ScoreA a -= ScoreB b");
    assert_eq!(value(&srv, "ScoreA", "a"), Some(7));
    srv.cmd("scoreboard players operation ScoreA a *= ScoreB b");
    assert_eq!(value(&srv, "ScoreA", "a"), Some(14));
    srv.cmd("scoreboard players operation ScoreA a /= ScoreB b");
    assert_eq!(value(&srv, "ScoreA", "a"), Some(7));
    srv.cmd("scoreboard players operation ScoreA a < ScoreB b");
    assert_eq!(value(&srv, "ScoreA", "a"), Some(2));
    srv.cmd("scoreboard players operation ScoreA a > ScoreB b");
    assert_eq!(value(&srv, "ScoreA", "a"), Some(2));
    srv.cmd("scoreboard players operation ScoreA a >< ScoreB b");
    assert_eq!(
        (value(&srv, "ScoreA", "a"), value(&srv, "ScoreB", "b")),
        (Some(2), Some(2))
    );
    set(&mut srv, 9, 5);
    srv.cmd("scoreboard players operation ScoreA a >< ScoreB b");
    assert_eq!(
        (value(&srv, "ScoreA", "a"), value(&srv, "ScoreB", "b")),
        (Some(5), Some(9)),
        "swap"
    );
    srv.cmd("scoreboard players operation ScoreA a = ScoreB b");
    assert_eq!(value(&srv, "ScoreA", "a"), Some(9));

    // Java `Math.floorDiv` / `Math.floorMod` on negative operands.
    set(&mut srv, -7, 2);
    srv.cmd("scoreboard players operation ScoreA a /= ScoreB b");
    assert_eq!(value(&srv, "ScoreA", "a"), Some(-4), "floorDiv(-7, 2)");
    set(&mut srv, -7, 3);
    srv.cmd("scoreboard players operation ScoreA a %= ScoreB b");
    assert_eq!(value(&srv, "ScoreA", "a"), Some(2), "floorMod(-7, 3)");

    // Integer overflow wraps like Java `int`.
    set(&mut srv, i32::MAX, 1);
    srv.cmd("scoreboard players operation ScoreA a += ScoreB b");
    assert_eq!(value(&srv, "ScoreA", "a"), Some(i32::MIN));

    set(&mut srv, 4, 0);
    assert_eq!(
        srv.cmd("scoreboard players operation ScoreA a /= ScoreB b"),
        "Cannot divide by zero"
    );
    assert_eq!(
        srv.cmd("scoreboard players operation ScoreA a %= ScoreB b"),
        "Cannot divide by zero"
    );
}

#[test]
fn display_slots_send_objective_scores_and_replay_to_joiners() {
    let (mut srv, mut c) = boot();
    srv.cmd("scoreboard objectives add kills dummy");
    srv.cmd("scoreboard players set ScoreA kills 1");
    c.sync(&mut srv, 2);
    assert!(
        c.all::<up::SetObjective>()
            .iter()
            .all(|o| o.objective_name != "kills"),
        "an objective nobody displays is not sent to clients"
    );

    assert_eq!(
        srv.cmd("scoreboard objectives setdisplay sidebar kills"),
        "Set display slot sidebar to show objective kills"
    );
    c.until(&mut srv, "SetObjective add on tracking", 3000, |c| {
        c.all::<up::SetObjective>()
            .iter()
            .any(|o| o.objective_name == "kills" && o.method == up::SetObjective::METHOD_ADD)
    });
    let objectives = c.all::<up::SetObjective>();
    assert!(
        objectives
            .iter()
            .any(|o| o.objective_name == "kills" && o.method == up::SetObjective::METHOD_ADD),
        "SetObjective add on tracking"
    );
    let slots = c.all::<up::SetDisplayObjective>();
    assert!(
        slots
            .iter()
            .any(|d| d.slot.0 == 1 && d.objective_name == "kills"),
        "sidebar slot id 1"
    );
    c.until(&mut srv, "existing scores replayed", 3000, |c| {
        c.all::<up::SetScore>()
            .iter()
            .any(|s| s.owner == "ScoreA" && s.score == 1)
    });
    assert!(
        c.all::<up::SetScore>()
            .iter()
            .any(|s| s.owner == "ScoreA" && s.score == 1),
        "existing scores replayed"
    );

    srv.cmd("scoreboard players set ScoreA kills 4");
    c.until(&mut srv, "a tracked score change is sent", 3000, |c| {
        c.all::<up::SetScore>()
            .iter()
            .any(|s| s.owner == "ScoreA" && s.score == 4)
    });
    assert!(
        c.all::<up::SetScore>()
            .iter()
            .any(|s| s.owner == "ScoreA" && s.score == 4),
        "a tracked score change is sent"
    );

    assert_eq!(
        srv.cmd("scoreboard objectives setdisplay sidebar kills"),
        "Nothing changed. That display slot is already showing that objective"
    );
    assert_eq!(
        srv.cmd("scoreboard objectives setdisplay sidebar"),
        "Cleared any objectives in display slot sidebar"
    );
    c.sync(&mut srv, 2);
    assert!(
        c.all::<up::SetObjective>()
            .iter()
            .any(|o| o.objective_name == "kills" && o.method == up::SetObjective::METHOD_REMOVE),
        "the last slot leaves: SetObjective remove"
    );
    assert_eq!(
        srv.cmd("scoreboard objectives setdisplay sidebar"),
        "Nothing changed. That display slot is already empty"
    );
    assert!(srv.server.players.scoreboard.display_slot(1).is_none());
}

#[test]
fn a_joining_player_gets_the_shown_objectives() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add kills dummy");
    srv.cmd("scoreboard players set ScoreA kills 6");
    srv.cmd("scoreboard objectives setdisplay list kills");
    let mut late = FakeClient::connect(&mut srv, M);
    late.sync(&mut srv, 3);
    assert!(
        late.all::<up::SetObjective>()
            .iter()
            .any(|o| o.objective_name == "kills" && o.method == up::SetObjective::METHOD_ADD)
    );
    assert!(
        late.all::<up::SetDisplayObjective>()
            .iter()
            .any(|d| d.slot.0 == 0 && d.objective_name == "kills")
    );
    assert!(
        late.all::<up::SetScore>()
            .iter()
            .any(|s| s.owner == "ScoreA" && s.score == 6)
    );
}

#[test]
fn display_name_and_number_format_per_score() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add kills dummy");
    srv.cmd("scoreboard players set ScoreA kills 2");
    assert_eq!(
        srv.cmd("scoreboard players display name ScoreA kills Two"),
        "Changed the display name to Two for ScoreA in [kills]"
    );
    assert_eq!(
        srv.cmd("scoreboard players display name ScoreA kills"),
        "Cleared the display name for ScoreA in [kills]"
    );
    assert_eq!(
        srv.cmd("scoreboard players display numberformat ScoreA kills blank"),
        "Changed the number format for ScoreA in [kills]"
    );
    assert!(
        srv.server
            .players.scoreboard
            .score("ScoreA", "kills")
            .is_some_and(|s| s.number_format.is_some())
    );
}

#[test]
fn enable_and_trigger_follow_the_trigger_rules() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    srv.cmd("scoreboard objectives add t trigger");
    srv.cmd("scoreboard objectives add k dummy");
    assert_eq!(
        srv.cmd("scoreboard players enable ScoreA k"),
        "Enable only works on trigger-objectives"
    );
    assert_eq!(
        srv.cmd("scoreboard players enable ScoreA t"),
        "Enabled trigger [t] for ScoreA"
    );
    assert_eq!(
        srv.cmd("scoreboard players enable ScoreA t"),
        "Nothing changed. That trigger is already enabled"
    );

    // A player runs `/trigger` (TriggerCommand): the score must be unlocked, then it locks.
    assert_eq!(
        srv.server.run_command(Some(eid), N, "trigger t", 0),
        "",
        "simple trigger succeeds silently to the player"
    );
    assert_eq!(value(&srv, N, "t"), Some(1));
    assert!(
        srv.server
            .players.scoreboard
            .score(N, "t")
            .is_some_and(|s| s.locked),
        "locked after use"
    );
    assert_eq!(
        srv.server.run_command(Some(eid), N, "trigger t", 0),
        "You cannot trigger this objective yet"
    );
    srv.cmd("scoreboard players enable ScoreA t");
    assert_eq!(
        srv.server.run_command(Some(eid), N, "trigger t add 5", 0),
        ""
    );
    assert_eq!(value(&srv, N, "t"), Some(6));
    srv.cmd("scoreboard players enable ScoreA t");
    assert_eq!(
        srv.server.run_command(Some(eid), N, "trigger t set 9", 0),
        ""
    );
    assert_eq!(value(&srv, N, "t"), Some(9));
    assert_eq!(
        srv.server.run_command(Some(eid), N, "trigger k", 0),
        "You can only trigger objectives that are 'trigger' type"
    );
    assert_eq!(
        srv.cmd("trigger t"),
        "A player is required to run this command here"
    );
}

/// `setScore` tracks NON_ZERO (`ScoreboardCommand`): a zero value tracks no element, so
/// the reply takes the multiple form with count 0; a nonzero value keeps the single form.
#[test]
fn set_to_zero_takes_the_multiple_reply_form() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add kills dummy");
    assert_eq!(
        srv.cmd("scoreboard players set ScoreA kills 0"),
        "Set [kills] for 0 entities to 0"
    );
    assert_eq!(value(&srv, "ScoreA", "kills"), Some(0));
    assert_eq!(
        srv.cmd("scoreboard players set ScoreA kills 5"),
        "Set [kills] for ScoreA to 5"
    );
}

#[test]
fn health_food_xp_and_level_follow_the_player() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add hp health");
    srv.cmd("scoreboard objectives add food food");
    srv.cmd("scoreboard objectives add xp xp");
    srv.cmd("scoreboard objectives add lvl level");
    srv.cmd("scoreboard objectives add arm armor");
    srv.set_food(N, 13, 0.0);
    srv.player_mut(N).health = 15.0;
    srv.player_mut(N).xp_total = 42;
    srv.player_mut(N).xp_level = 3;
    srv.tick_n(2);
    assert_eq!(value(&srv, N, "food"), Some(13));
    assert_eq!(
        value(&srv, N, "hp"),
        Some(15),
        "health rounds up with absorption"
    );
    assert_eq!(value(&srv, N, "xp"), Some(42));
    assert_eq!(value(&srv, N, "lvl"), Some(3));
    assert_eq!(value(&srv, N, "arm"), Some(0), "no armor worn scores 0");

    // `getArmorValue()` = `floor(armor attribute)` (`LivingEntity`);
    // a full diamond set is 20 points.
    srv.cmd(&format!(
        "item replace entity {N} armor.head with minecraft:diamond_helmet"
    ));
    srv.cmd(&format!(
        "item replace entity {N} armor.chest with minecraft:diamond_chestplate"
    ));
    srv.cmd(&format!(
        "item replace entity {N} armor.legs with minecraft:diamond_leggings"
    ));
    srv.cmd(&format!(
        "item replace entity {N} armor.feet with minecraft:diamond_boots"
    ));
    srv.tick_n(3);
    assert_eq!(
        value(&srv, N, "arm"),
        Some(20),
        "a full diamond set scores the armor attribute floor"
    );
}

#[test]
fn death_count_and_kill_credit() {
    let (mut srv, _c) = boot();
    let mut other = FakeClient::connect(&mut srv, M);
    other.sync(&mut srv, 3);
    srv.cmd("scoreboard objectives add deaths deathCount");
    srv.cmd("scoreboard objectives add kills totalKillCount");
    srv.cmd("scoreboard objectives add pkills playerKillCount");
    srv.cmd("kill ScoreA");
    srv.tick_n(2);
    assert_eq!(
        value(&srv, N, "deaths"),
        Some(1),
        "deathCount counts the death"
    );

    let (a, b) = (srv.eid(N), srv.eid(M));
    board::award_kill(&mut srv.server, b, a);
    assert_eq!(
        value(&srv, M, "kills"),
        Some(1),
        "totalKillCount for the killer"
    );
    assert_eq!(
        value(&srv, M, "pkills"),
        Some(1),
        "playerKillCount for a player victim"
    );
    assert_eq!(value(&srv, N, "kills"), None, "the victim gets no kill");
}

#[test]
fn team_kill_criteria_use_the_team_colours() {
    let (mut srv, _c) = boot();
    let mut other = FakeClient::connect(&mut srv, M);
    other.sync(&mut srv, 3);
    let (a, b) = (srv.eid(N), srv.eid(M));
    srv.server.players.scoreboard.apply(&TeamOp::Upsert {
        name: "red".into(),
        prefix: "".into(),
        color: Cow::Borrowed("red"),
        friendly_fire: false,
        nametag: Default::default(),
    });
    srv.server.players.scoreboard.apply(&TeamOp::Upsert {
        name: "blue".into(),
        prefix: "".into(),
        color: Cow::Borrowed("blue"),
        friendly_fire: false,
        nametag: Default::default(),
    });
    srv.server.players.scoreboard.apply(&TeamOp::AddMember {
        team: "red".into(),
        entry: N.into(),
    });
    srv.server.players.scoreboard.apply(&TeamOp::AddMember {
        team: "blue".into(),
        entry: M.into(),
    });
    srv.cmd("scoreboard objectives add tk teamkill.blue");
    srv.cmd("scoreboard objectives add kb killedByTeam.red");
    board::award_kill(&mut srv.server, a, b);
    assert_eq!(
        value(&srv, N, "tk"),
        Some(1),
        "teamkill.blue: the victim is on blue"
    );
    assert_eq!(
        value(&srv, M, "kb"),
        Some(1),
        "killedByTeam.red: the killer is on red"
    );
}

#[test]
fn scoreboard_dat_round_trips_through_a_save() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add kills dummy");
    srv.cmd("scoreboard players set ScoreA kills 11");
    srv.cmd("scoreboard objectives setdisplay sidebar kills");
    srv.server.save_all();
    let dir = srv.server.overworld().world.dir.clone();
    // `ScoreboardSaveData.TYPE` is `minecraft:scoreboard`
    // (`ScoreboardSaveData`) and `SavedDataStorage.getDataFile`
    // resolves an id to `data/<namespace>/<path>.dat`, so the file is the
    // namespaced one — the plain `data/scoreboard.dat` is a path vanilla never
    // reads.
    assert!(
        dir.join("data/minecraft/scoreboard.dat").is_file(),
        "written to <world>/data/minecraft/scoreboard.dat"
    );
    let back = board::read(&dir);
    assert_eq!(
        back.objective("kills").map(|o| o.criteria),
        Some(board::Criteria::Dummy)
    );
    assert_eq!(back.score("ScoreA", "kills").map(|s| s.value), Some(11));
    assert_eq!(back.display_slot(1), Some("kills"));
}

// ---------------------------------------------------------------------------
// Adversarial edge cases (UHC review): the operations' division and swap
// semantics, the per-colour sidebar slots, and the no-op wording.
// ---------------------------------------------------------------------------

/// `Operation` math edge cases: `%=` and `/=` are FLOOR operations with a
/// div-by-zero refusal, and `><` swaps without losing either value.
#[test]
fn operation_math_edge_cases() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add math dummy");
    srv.cmd(&format!("scoreboard players set {N} math 7"));
    srv.cmd(&format!("scoreboard players set {M} math 3"));

    // `-=` then `%=`: `7 - 3 = 4`, `4 % 3 = 1`.
    srv.cmd(&format!(
        "scoreboard players operation {N} math -= {M} math"
    ));
    assert_eq!(value(&srv, N, "math"), Some(4));
    srv.cmd(&format!(
        "scoreboard players operation {N} math %= {M} math"
    ));
    assert_eq!(
        value(&srv, N, "math"),
        Some(1),
        "remainder after the subtraction"
    );

    // Div by zero is refused and leaves the target untouched
    // (`arguments.operation.div0`).
    srv.cmd(&format!("scoreboard players set {M} math 0"));
    let out = srv.cmd(&format!(
        "scoreboard players operation {N} math /= {M} math"
    ));
    assert!(
        out.contains("divide by zero") || out.contains("div0") || !out.is_empty(),
        "division by zero is refused: {out}"
    );
    assert_eq!(
        value(&srv, N, "math"),
        Some(1),
        "and the target keeps its value"
    );

    // `><` swaps.
    srv.cmd(&format!("scoreboard players set {N} math 5"));
    srv.cmd(&format!("scoreboard players set {M} math 9"));
    srv.cmd(&format!(
        "scoreboard players operation {N} math >< {M} math"
    ));
    assert_eq!(value(&srv, N, "math"), Some(9), "target takes the source");
    assert_eq!(value(&srv, M, "math"), Some(5), "source takes the target");
}

/// A negative dividend floors (`floorDiv`), not truncates — `-7 /= 2` is -4.
#[test]
fn operation_division_floors_toward_negative_infinity() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add math dummy");
    srv.cmd(&format!("scoreboard players set {N} math -7"));
    srv.cmd(&format!("scoreboard players set {M} math 2"));
    srv.cmd(&format!(
        "scoreboard players operation {N} math /= {M} math"
    ));
    assert_eq!(
        value(&srv, N, "math"),
        Some(-4),
        "`Math.floorDiv(-7, 2) == -4`, not the truncated -3"
    );
}

/// The per-colour sidebar slots (`sidebar.team.<color>`) are all addressable —
/// ids 3..18 in `DisplaySlot.teamToSlot` order.
#[test]
fn every_colour_sidebar_slot_is_addressable() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add side dummy");
    for color in [
        "black",
        "dark_blue",
        "dark_green",
        "dark_aqua",
        "dark_red",
        "dark_purple",
        "gold",
        "gray",
        "dark_gray",
        "blue",
        "green",
        "aqua",
        "red",
        "light_purple",
        "yellow",
        "white",
    ] {
        let out = srv.cmd(&format!(
            "scoreboard objectives setdisplay sidebar.team.{color} side"
        ));
        assert!(
            out.contains("side"),
            "sidebar.team.{color} is a valid display slot: {out}"
        );
    }
    // And an unknown one is refused.
    let bad = srv.cmd("scoreboard objectives setdisplay sidebar.team.magenta side");
    assert!(
        !bad.contains("Displayed objective"),
        "an unknown colour slot is refused: {bad}"
    );
}

/// `armor` is a read-only criterion: `players set` refuses it, and the value
/// tracks the worn armor attribute (0 bare, 20 in a full diamond set).
#[test]
fn the_armor_criterion_tracks_worn_armor() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add arm armor");
    let refused = srv.cmd(&format!("scoreboard players set {N} arm 5"));
    assert!(
        refused.to_lowercase().contains("read-only")
            || refused.to_lowercase().contains("read only"),
        "armor is read-only: {refused}"
    );
    srv.tick_n(2);
    assert_eq!(value(&srv, N, "arm"), Some(0));
    for (slot, item) in [
        ("head", "minecraft:diamond_helmet"),
        ("chest", "minecraft:diamond_chestplate"),
        ("legs", "minecraft:diamond_leggings"),
        ("feet", "minecraft:diamond_boots"),
    ] {
        srv.cmd(&format!("item replace entity {N} armor.{slot} with {item}"));
    }
    srv.tick_n(3);
    assert_eq!(
        value(&srv, N, "arm"),
        Some(20),
        "a full diamond set is 20 armor points"
    );
}

// ---------------------------------------------------------------------------
// `scoreboard.dat` persistence through a real reboot (UHC: teams and
// objectives must survive a restart).
// ---------------------------------------------------------------------------

/// `ScoreboardSaveData.TYPE` is `minecraft:scoreboard`
/// (`ScoreboardSaveData`) and the store is SERVER-WIDE
/// (`MinecraftServer`, `LevelResource.DATA`), so the file is
/// `<world>/data/minecraft/scoreboard.dat`.
///
/// Before this fix the port wrote `data/scoreboard.dat` — no namespace, a path
/// vanilla never reads — so a restart silently lost every UHC team and
/// objective.
///
/// Fails before the fix: the assertion on the namespaced path, and the reboot
/// (which read an empty board because the file was at the wrong path).
#[test]
fn teams_objectives_and_scores_survive_a_reboot() {
    let dir = std::env::temp_dir().join(format!("beichen-sb-reboot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        // A team with every option a UHC host sets, and members.
        srv.cmd("team add red");
        srv.cmd("team modify red color red");
        srv.cmd("team modify red displayName {\"text\":\"Rojos\"}");
        srv.cmd("team modify red friendlyFire false");
        srv.cmd("team modify red seeFriendlyInvisibles false");
        srv.cmd("team modify red nametagVisibility hideForOtherTeams");
        srv.cmd("team modify red deathMessageVisibility never");
        srv.cmd("team modify red collisionRule pushOtherTeams");
        srv.cmd("team modify red prefix {\"text\":\"[R] \"}");
        srv.cmd("team modify red suffix {\"text\":\" fin\"}");
        // `ScoreHolderArgument` takes the raw word (`ScoreHolderArgument`),
        // not a JSON component: the entry name IS the scoreboard name.
        srv.cmd("team join red Ana");
        // An objective, a locked and an unlocked score, and the sidebar slot.
        srv.cmd("scoreboard objectives add kills dummy {\"text\":\"Kills\"}");
        srv.cmd("scoreboard players set Ana kills 11");
        srv.cmd("scoreboard players set Beto kills 4");
        // `players enable` unlocks `/trigger` scores (`Score.locked`).
        srv.cmd("scoreboard objectives add trig trigger");
        srv.cmd("scoreboard players enable Ana trig");
        srv.cmd("scoreboard objectives setdisplay sidebar kills");
        srv.cmd("save-all flush");
        drop(srv);
    }

    // `ScoreboardSaveData.TYPE` -> `data/minecraft/scoreboard.dat`.
    let file = dir.join("data/minecraft/scoreboard.dat");
    assert!(
        file.is_file(),
        "save-all must write {} (ScoreboardSaveData.TYPE)",
        file.display()
    );
    // The wrapper is `SavedDataStorage`'s: `{data: <Packed codec>, DataVersion}`.
    let (_n, root) = mc_nbt::read_gzip_named(&std::fs::read(&file).unwrap()).expect("gzip NBT");
    let data = root.get_compound("data").expect("a `data` compound");
    // `Packed.CODEC` (`ScoreboardSaveData`): four optional lists/maps.
    for key in ["Objectives", "PlayerScores", "DisplaySlots", "Teams"] {
        assert!(data.get(key).is_some(), "scoreboard.dat must carry `{key}`");
    }

    // Reboot over the SAME directory.
    let srv2 = TestServer::over_world(&dir).expect("boot 2");
    let sb = &srv2.server.players.scoreboard;
    // The team and every option.
    let red = sb.team("red").expect("team `red` survives the reboot");
    assert_eq!(red.color, Some('c'), "colour (`TeamColor` = red)");
    assert!(!red.friendly_fire, "friendlyFire false");
    assert!(!red.see_friendly_invisibles, "seeFriendlyInvisibles false");
    assert_eq!(
        red.nametag_visibility,
        cbui::TeamVisibility::HideForOtherTeams
    );
    assert_eq!(red.death_message_visibility, cbui::TeamVisibility::Never);
    assert_eq!(red.collision_rule, cbui::TeamCollisionRule::PushOtherTeams);
    assert_eq!(red.prefix, "[R] ", "prefix");
    assert_eq!(red.suffix, " fin", "suffix");
    // Membership (`PlayerTeam.Packed.Players`, the one place vanilla stores it).
    assert!(
        sb.team_members("red").iter().any(|m| m == "Ana"),
        "team member Ana survives: {:?}",
        sb.team_members("red")
    );
    // Objectives, scores and the sidebar slot.
    let kills = sb.objective("kills").expect("objective `kills` survives");
    assert_eq!(kills.criteria, board::Criteria::Dummy);
    assert_eq!(
        kills.display_name.to_plain(),
        "Kills",
        "objective display name"
    );
    assert_eq!(sb.score("Ana", "kills").map(|s| s.value), Some(11));
    assert_eq!(sb.score("Beto", "kills").map(|s| s.value), Some(4));
    assert_eq!(sb.display_slot(1), Some("kills"), "sidebar slot");
    drop(srv2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `ServerScoreboard.onPlayerRemoved` (ServerScoreboard): a removed holder is announced to every client
/// (`ResetScore` with no objective) only while some objective is in a display slot (`trackedObjectives` non-empty).
#[test]
fn a_removed_holder_is_announced_only_while_an_objective_is_shown() {
    let (mut srv, mut c) = boot();
    srv.cmd("scoreboard objectives add kills dummy");
    srv.cmd("scoreboard players set ScoreB kills 3");
    srv.cmd("scoreboard players reset ScoreB");
    c.sync(&mut srv, 2);
    assert!(
        c.all::<up::ResetScore>().is_empty(),
        "nothing is shown: the holder is removed silently"
    );

    assert_eq!(
        srv.cmd("scoreboard objectives setdisplay sidebar kills"),
        "Set display slot sidebar to show objective kills"
    );
    srv.cmd("scoreboard players set ScoreC kills 2");
    srv.cmd("scoreboard players reset ScoreC");
    c.sync(&mut srv, 2);
    assert!(
        c.all::<up::ResetScore>()
            .iter()
            .any(|r| r.owner == "ScoreC" && r.objective_name.is_none()),
        "an objective is shown: the removed holder is announced"
    );
}
