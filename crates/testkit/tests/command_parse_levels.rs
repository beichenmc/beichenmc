//! Command parsing and tab completion per permission level, against vanilla 26.3 on a dedicated server
//! (`Commands.CommandSelection.DEDICATED`: `SeedCommand`/`VersionCommand` keep their gamemaster check).
//! Brigadier's `parseNodes` skips children the source may not use, but `getCompletionSuggestions` walks every
//! child of the suggestion parent without a `canUse` check (`CommandDispatcher`, javap of brigadier 1.3.10).
//! Selectors need `COMMANDS_ENTITY_SELECTORS`, granted from gamemasters up (`LevelBasedPermissionSet`).

use beichen_server::command::suggest::suggest_as;
use beichen_testkit::{FakeClient, TestServer};

/// `(line, permission, parses)`: `EntityArgument.parse` gates selectors on the source's permission
/// (`EntityArgument`, `EntitySelectorParser`).
const PARSE: &[(&str, u8, bool)] = &[
    ("msg @s hello", 0, false),
    ("tell @a hello", 0, false),
    ("w @s hello", 0, false),
    ("msg @s hello", 2, true),
    ("msg Steve hello", 0, true),
    // Literals are matched case-sensitively (`LiteralCommandNode.parse`: `substring(...).equals(literal)`).
    ("Help", 0, false),
    ("help", 0, true),
    // `SeedCommand.register(dispatcher, checkPermissions)` and `VersionCommand.register`: a dedicated server
    // checks `LEVEL_GAMEMASTERS` (`Commands`), so a level-0 source does not get the command.
    ("seed", 0, false),
    ("version", 0, false),
    ("seed", 2, true),
];

/// `(line, permission, expected message)`: the reader stops on the `@` (`EntitySelectorParser`).
const SELECTOR_ERRORS: &[(&str, u8, &str, usize)] = &[
    ("msg @s", 0, "Selector not allowed", 4),
    ("tell @a hello", 0, "Selector not allowed", 5),
    ("w @e[type=pig]", 0, "Selector not allowed", 2),
];

/// `(line, permission, texts that must be offered)`: root children are not filtered by `canUse` at the
/// suggestion parent, and the player-name argument offers selectors only from level 2 up.
const OFFERED: &[(&str, u8, &[&str])] = &[
    ("g", 0, &["gamemode", "gamerule", "give"]),
    ("w", 0, &["waypoint", "weather", "worldborder"]),
    ("tell ", 0, &["Alex", "Player", "Steve"]),
    ("random ", 0, &["reset", "roll", "value"]),
    ("tell ", 2, &["@a", "@s", "Steve"]),
];

/// `(line, permission, texts that must not be offered)`.
const NOT_OFFERED: &[(&str, u8, &[&str])] = &[
    ("tell ", 0, &["@a", "@s", "@e"]),
    ("msg @", 0, &["@a", "@s"]),
];

#[test]
fn argument_and_literal_checks_follow_the_permission_level() {
    let srv = TestServer::with_profile("vanilla").expect("boot");
    for &(line, op, parses) in PARSE {
        let ok = srv.server.commands().parse_as(line, op).is_some_and(|p| p.ok);
        assert_eq!(ok, parses, "parse {line:?} at level {op}");
    }
}

#[test]
fn a_selector_below_level_two_is_refused_at_the_at_sign() {
    let srv = TestServer::with_profile("vanilla").expect("boot");
    for &(line, op, message, cursor) in SELECTOR_ERRORS {
        let (text, at) = srv.server.commands().parse_failure(line, op);
        assert_eq!((text.as_str(), at), (message, cursor), "error for {line:?} at level {op}");
    }
}

#[test]
fn completion_offers_root_children_and_selectors_by_level() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    // Online players are the names `EntityArgument.listSuggestions` offers (`getOnlinePlayerNames`).
    let _players: Vec<FakeClient> = ["Alex", "Player", "Steve"].iter().map(|name| FakeClient::connect(&mut srv, name)).collect();
    for &(line, op, texts) in OFFERED {
        let answer = suggest_as(&srv.server, line, 0, op).expect("a reply");
        let got: Vec<&str> = answer.suggestions.iter().map(|s| s.text.as_str()).collect();
        for text in texts {
            assert!(got.contains(text), "{line:?} at level {op} offers {text}: {got:?}");
        }
    }
    for &(line, op, texts) in NOT_OFFERED {
        let answer = suggest_as(&srv.server, line, 0, op).expect("a reply");
        let got: Vec<&str> = answer.suggestions.iter().map(|s| s.text.as_str()).collect();
        for text in texts {
            assert!(!got.contains(text), "{line:?} at level {op} must not offer {text}: {got:?}");
        }
    }
}

/// `(line, permission, parses)`: a redirect skips one separator (`CommandDispatcher.parseNodes`:
/// `canRead(child.getRedirect() == null ? 2 : 1)`), so `tm ` is `teammsg ""`; a line that starts with a separator is no
/// command, since the root literal cannot match at cursor 0 (`LiteralCommandNode.parse`).
const REDIRECT_AND_LEADING: &[(&str, u8, bool)] = &[("tm ", 0, true), ("tm", 0, false), (" time set 1", 0, false), (" time set 1", 4, false)];

#[test]
fn a_redirect_skips_one_separator_and_a_leading_separator_is_no_command() {
    let srv = TestServer::with_profile("vanilla").expect("boot");
    for &(line, op, parses) in REDIRECT_AND_LEADING {
        let ok = srv.server.commands().parse_as(line, op).is_some_and(|p| p.ok);
        assert_eq!(ok, parses, "parse {line:?} at level {op}");
    }
    // `command.unknown.command` at cursor 0 (`Commands.getParseException`).
    let (text, at) = srv.server.commands().parse_failure(" time set 1", 0);
    assert_eq!((text.as_str(), at), ("Unknown or incomplete command. See below for error", 0));
    for line in [" time set 1", " "] {
        let answer = suggest_as(&srv.server, line, 0, 0).expect("a reply");
        assert!(answer.suggestions.is_empty(), "{line:?} completes nothing: {:?}", answer.suggestions);
    }
}

/// `TriggerCommand.suggestObjectives` (`TriggerCommand`): the executor's trigger objectives whose score is
/// unlocked. A new score is locked (`Score`), `players enable` unlocks it, and a source without an entity offers none.
#[test]
fn trigger_offers_the_executors_unlocked_trigger_objectives() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    let _alex = FakeClient::connect(&mut srv, "Alex");
    srv.cmd("scoreboard objectives add obj trigger");
    srv.cmd("scoreboard players set Alex obj 0");
    let eid = srv.eid("Alex");
    let offered = |srv: &TestServer, with_entity: bool| -> Vec<String> {
        let src = if with_entity { srv.server.commands().source(0, None).with_entity(eid) } else { srv.server.commands().source(0, None) };
        let answer = beichen_server::command::suggest::suggest_source(&srv.server, "trigger ", 0, &src).expect("a reply");
        answer.suggestions.into_iter().map(|s| s.text).collect()
    };
    assert!(offered(&srv, true).is_empty(), "a locked score is not offered");
    srv.cmd("scoreboard players enable Alex obj");
    assert_eq!(offered(&srv, true), ["obj"]);
    assert!(offered(&srv, false).is_empty(), "a server source has no executor entity");
}

/// `(line, texts offered at the end of the line)`: an `nbt_tag` value completes from its grammar's furthest cursor
/// (`Grammar.parseForSuggestions`, `SnbtGrammar`): the number suffixes after `1`, the suffix continuations after `1s`,
/// and the list starts after `[`.
const SNBT_OFFERED: &[(&str, &[&str])] = &[
    ("data modify entity @s foo insert 0 value 1", &[".", "b", "B", "d", "D", "e", "E", "f", "F", "i", "I", "l", "L", "s", "S", "u", "U"]),
    ("data modify entity @s foo insert 0 value 1s", &["b", "B", "i", "I", "l", "L", "s", "S"]),
    ("data modify entity @s foo insert 0 value [", &["]", "B", "I", "L"]),
];

#[test]
fn an_snbt_value_completes_the_characters_its_grammar_expects() {
    let srv = TestServer::with_profile("vanilla").expect("boot");
    for &(line, texts) in SNBT_OFFERED {
        let answer = suggest_as(&srv.server, line, 0, 2).expect("a reply");
        let mut got: Vec<&str> = answer.suggestions.iter().map(|s| s.text.as_str()).collect();
        got.sort_unstable();
        let mut want = texts.to_vec();
        want.sort_unstable();
        assert_eq!(got, want, "{line:?} completes");
        assert_eq!(answer.start as usize, line.len(), "{line:?} completes from its cursor");
    }
}

/// `hide-tab-entry` also takes the name out of the viewer's tab completion, as it takes it out of `list`: Bob, who hid
/// Ana, is not offered "Ana" for `tell `, while the console (no executor entity) still is. Before the fix the
/// completion offered every online name to every viewer.
#[test]
fn tab_completion_skips_a_name_the_viewer_hid_from_its_tab_list() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    let mut bob = FakeClient::connect(&mut srv, "Bob");
    let _ana = FakeClient::connect(&mut srv, "Ana");
    bob.sync(&mut srv, 2);
    let (bob_eid, ana_eid) = (srv.eid("Bob"), srv.eid("Ana"));
    assert!(srv.server.set_tab_hidden(bob_eid, ana_eid, true), "hide Ana from Bob's tab list");

    let bob_src = srv.server.commands().source(0, None).with_entity(bob_eid);
    let seen: Vec<String> = beichen_server::command::suggest::suggest_source(&srv.server, "tell ", 0, &bob_src)
        .expect("a reply")
        .suggestions
        .into_iter()
        .map(|s| s.text)
        .collect();
    assert!(seen.iter().any(|n| n == "Bob"), "a viewer is offered its own name: {seen:?}");
    assert!(!seen.iter().any(|n| n == "Ana"), "Bob hid Ana and still gets her name: {seen:?}");

    let console: Vec<String> = suggest_as(&srv.server, "tell ", 0, 4).expect("a reply").suggestions.into_iter().map(|s| s.text).collect();
    assert!(console.iter().any(|n| n == "Ana"), "the console sees every name: {console:?}");
}
