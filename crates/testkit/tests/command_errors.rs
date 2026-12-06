//! Command error text, byte for byte against vanilla. Brigadier's parse errors carry the input
//! context (`CommandSyntaxException.getContext`: `...`, the 10 characters before the cursor, the
//! rest of the input, `<--[HERE]`), which an RCON source receives glued to the message
//! (`Commands.finishParsing`, `Commands`; `RconConsoleSource`). Execution
//! errors carry none.

use beichen_testkit::{FakeClient, TestServer};

/// `(command, reply)`: every reply was captured from a vanilla 26.2 dedicated server over RCON
/// on 2026-10-25.
const CASES: &[(&str, &str)] = &[
    // `dispatcherUnknownCommand`: no root literal (cursor 0), or an incomplete line (cursor at the end).
    ("foo", "Unknown or incomplete command. See below for errorfoo<--[HERE]"),
    ("foo bar baz qux quux", "Unknown or incomplete command. See below for errorfoo bar baz qux quux<--[HERE]"),
    ("time query", "Unknown or incomplete command. See below for errortime query<--[HERE]"),
    ("say", "Unknown or incomplete command. See below for errorsay<--[HERE]"),
    // `dispatcherUnknownArgument`: no child takes the token.
    ("xp set @s 5 bogus", "Incorrect argument for command... set @s 5 bogus<--[HERE]"),
    ("difficulty impossible", "Incorrect argument for command...ifficulty impossible<--[HERE]"),
    ("time set day extra", "Incorrect argument for command...e set day extra<--[HERE]"),
    ("gamerule doesNotExist", "Incorrect argument for commandgamerule doesNotExist<--[HERE]"),
    // `IntegerArgumentType` / `FloatArgumentType`: number errors at the argument's start.
    ("xp set @s abc", "Expected integerxp set @s abc<--[HERE]"),
    ("experience add @a abc points", "Expected integer...ce add @a abc points<--[HERE]"),
    ("xp set @s 1.5", "Invalid integer '1.5'xp set @s 1.5<--[HERE]"),
    ("xp add @s 99999999999", "Invalid integer '99999999999'xp add @s 99999999999<--[HERE]"),
    ("effect give @a speed abc", "Expected integer... @a speed abc<--[HERE]"),
    ("effect give @a speed 0", "Integer must not be less than 1: found 0... @a speed 0<--[HERE]"),
    ("give @a stone 0", "Integer must not be less than 1: found 0... @a stone 0<--[HERE]"),
    ("time rate 0", "Float must not be less than 1.0E-5: found 0.0time rate 0<--[HERE]"),
    ("tick rate 0", "Float must not be less than 1.0: found 0.0tick rate 0<--[HERE]"),
    ("time rate abc", "Expected floattime rate abc<--[HERE]"),
    // `dispatcherExpectedArgumentSeparator`: the cursor after what the argument read.
    ("time rate 5x", "Expected whitespace to end one argument, but found trailing data...ime rate 5x<--[HERE]"),
    ("xp set @s 5x", "Expected whitespace to end one argument, but found trailing data...p set @s 5x<--[HERE]"),
    // `TimeArgument`: number errors at the start, unit and minimum errors after the unit.
    ("time add abc", "Expected floattime add abc<--[HERE]"),
    ("time add 10x", "Invalid unit...me add 10x<--[HERE]"),
    ("time add 5x5", "Invalid unit...me add 5x5<--[HERE]"),
    ("weather rain 10x", "Invalid unit...r rain 10x<--[HERE]"),
    ("weather rain -1", "The tick count must not be less than 1: found -1...er rain -1<--[HERE]"),
    // `GameModeArgument`: after the word.
    ("gamemode flying", "Unknown game mode: flying...ode flying<--[HERE]"),
    ("gamemode flying @a", "Unknown game mode: flying...ode flying @a<--[HERE]"),
    ("defaultgamemode flying", "Unknown game mode: flying...ode flying<--[HERE]"),
    // `ResourceArgument`: `(id, registry)`, the id namespaced, the cursor after the identifier.
    ("time query daytime", "Can't find element 'minecraft:daytime' of type 'minecraft:timeline'...ry daytime<--[HERE]"),
    ("time query Day", "Can't find element 'minecraft:' of type 'minecraft:timeline'...ime query Day<--[HERE]"),
    // (`time of nope query`, incomplete, is a known gap: vanilla resolves the clock at parse time
    // and reports it first; the port's tree reports the incomplete command.)
    ("time of nope query time", "Can't find element 'minecraft:nope' of type 'minecraft:world_clock'...me of nope query time<--[HERE]"),
    ("summon minecraft:dragon", "Can't find element 'minecraft:dragon' of type 'minecraft:entity_type'...aft:dragon<--[HERE]"),
    ("summon dragon ~ ~ ~", "Can't find element 'minecraft:dragon' of type 'minecraft:entity_type'...mon dragon ~ ~ ~<--[HERE]"),
    ("summon Pig", "Can't find element 'minecraft:' of type 'minecraft:entity_type'summon Pig<--[HERE]"),
    ("effect give @s minecraft:nope", "Can't find element 'minecraft:nope' of type 'minecraft:mob_effect'...craft:nope<--[HERE]"),
    ("effect clear @a minecraft:nope", "Can't find element 'minecraft:nope' of type 'minecraft:mob_effect'...craft:nope<--[HERE]"),
    // `EntityArgument` single (`EntityArgument`): a selector whose `maxResults`
    // exceeds 1 is a parse error for a single-entity argument, whatever it would match;
    // `reader.setCursor(0)` puts `<--[HERE]` at the start of the line.
    ("damage @e[type=minecraft:zombie,distance=..0.5] 1", "Only one entity is allowed, but the provided selector allows more than onedamage @e[type=minecraft:zombie,distance=..0.5] 1<--[HERE]"),
    // `time set`: a token `TimeArgument` rejects falls to the time-marker sibling, whose failure
    // is an execution error naming the marker identifier (vanilla 26.3 `TimeCommand`).
    ("time set -5", "Time marker minecraft:-5 does not exist for clock minecraft:overworld"),
    ("time set foo", "Time marker minecraft:foo does not exist for clock minecraft:overworld"),
    // Execution errors: no context.
    ("xp query NoSuchPlayer levels", "No player was found"),
    ("kill NoSuchPlayer", "No entity was found"),
    ("effect give NoSuchPlayer speed", "No entity was found"),
    ("gamemode creative NoSuchPlayer", "No player was found"),
    // Replies that print the resolved, namespaced id.
    ("time set 1000", "Set minecraft:overworld to 1000 tick(s)"),
    ("time query day", "Timeline minecraft:day is at 1000 tick(s)"),
    ("time query day repetition", "Timeline minecraft:day has passed 0 repetition(s)"),
    ("time set noon", "Set minecraft:overworld to time marker minecraft:noon"),
    ("time query day", "Timeline minecraft:day is at 6000 tick(s)"),
];

#[test]
fn command_errors_match_vanilla_byte_for_byte() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    let mismatches: Vec<String> = CASES
        .iter()
        .filter_map(|&(line, want)| {
            let got = srv.cmd(line);
            (got != want).then(|| format!("/{line}\n  want: {want}\n  got:  {got}"))
        })
        .collect();
    assert!(mismatches.is_empty(), "{} of {} replies differ:\n{}", mismatches.len(), CASES.len(), mismatches.join("\n"));
}

/// A player's syntax error is two system messages (`Commands.finishParsing`, `Commands`): the
/// message in red, then the context: grey and suggesting the command on click, the input from the cursor red
/// and underlined, `<--[HERE]` red italic. RCON still gets the two parts glued, as `RconConsoleSource` appends them.
#[test]
fn a_players_syntax_error_is_two_styled_messages() {
    use mc_protocol::text::{ClickEvent, TextColor};
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    let mut c = FakeClient::connect(&mut srv, "CmdAlex");
    c.sync(&mut srv, 4);
    let eid = srv.eid("CmdAlex");
    let lines = srv.server.run_command_for_player(eid, "CmdAlex", "xp set @s abc", 4);
    let plain: Vec<String> = lines.iter().map(|line| line.to_plain()).collect();
    assert_eq!(plain, ["Expected integer", "xp set @s abc<--[HERE]"]);

    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].style.color, TextColor::named("red"));
    let context = &lines[1];
    assert_eq!(context.style.color, TextColor::named("gray"));
    assert!(matches!(&context.style.click_event, Some(ClickEvent::SuggestCommand(c)) if c == "/xp set @s abc"));
    let [before, rest, here] = context.extra.as_slice() else { panic!("context parts: {:?}", context.extra) };
    assert_eq!(before.to_plain(), "xp set @s ");
    assert_eq!(rest.to_plain(), "abc");
    assert_eq!(rest.style.color, TextColor::named("red"));
    assert_eq!(rest.style.underlined, Some(true));
    assert_eq!(here.style.color, TextColor::named("red"));
    assert_eq!(here.style.italic, Some(true));

    assert_eq!(srv.cmd("xp set @s abc"), "Expected integerxp set @s abc<--[HERE]");
}
