//! `parity-probe command_parse <corpus.txt> <permission> <out.jsonl>`: the Rust side of the command parse
//! harness (`tools/parity/test_command_parse_parity.py`).
//!
//! derived from horizon-rust/horizon crates/horizon-client/examples/probe/command_parse_fixture.rs at afa7e36, MIT
//! adapted: beichen's `Dispatcher::parse_as` / `parse_failure` and `command::suggest::suggest_as` on a booted
//! test server, instead of Horizon's client dispatcher.
//!
//! Each corpus line (the same order the Java oracle reads it) produces one JSON row in the oracle's shape
//! (`VanillaCommandParseOracle`): `in`; `parse` as `ok` plus `error` and `cursor` (UTF-16 units) when it fails;
//! `sugg` with `start` and `end` (UTF-16 units) and the `list` of texts, a tooltip joined after a tab.
//! Node names are internal to each side and are not written.

use beichen_server::command::suggest::suggest_as;
use beichen_server::Server;
use beichen_testkit::{FakeClient, TestServer};
use serde_json::{json, Value};

/// The UTF-16 offset of byte `byte` in `input` (`String.length()` on the Java side).
fn utf16(input: &str, byte: usize) -> usize {
    let mut end = byte.min(input.len());
    while !input.is_char_boundary(end) {
        end -= 1;
    }
    input[..end].encode_utf16().count()
}

/// One corpus line through the parser and the tab completion, as the oracle reports it.
fn row(server: &Server, input: &str, op: u8) -> Value {
    let dispatcher = server.commands();
    let parse = match dispatcher.parse_as(input, op) {
        Some(parsed) if parsed.ok => json!({"ok": true, "nodes": []}),
        _ => {
            let (message, cursor) = dispatcher.parse_failure(input, op);
            // `usize::MAX` is the no-cursor sentinel: vanilla reports cursor -1 for an error thrown
            // over a sub-parse's own text (a repeated item component, a particle's options, an
            // invalid scoreboard operation).
            let cursor = if cursor == usize::MAX { -1_i64 } else { utf16(input, cursor) as i64 };
            json!({"ok": false, "error": message, "cursor": cursor})
        }
    };
    // The suggestion packet already uses UTF-16 offsets including the leading slash.
    let (start, end, list) = match suggest_as(server, input, 0, op) {
        Some(answer) if !answer.suggestions.is_empty() => {
            let start = answer.start as usize;
            let end = start + answer.length as usize;
            let list: Vec<String> = answer
                .suggestions
                .into_iter()
                .map(|entry| match entry.tooltip {
                    Some(tooltip) => format!("{}\t{}", entry.text, tooltip.to_plain()),
                    None => entry.text,
                })
                .collect();
            (start, end, list)
        }
        _ => (0, 0, Vec::new()),
    };
    json!({"in": input, "parse": parse, "sugg": {"start": start, "end": end, "list": list}})
}

pub fn main(args: &[String]) -> i32 {
    if args.len() != 5 {
        eprintln!("usage: parity-probe command_parse <corpus.txt> <permission> <out.jsonl>");
        return 2;
    }
    let Ok(op) = args[3].parse::<u8>() else {
        eprintln!("parity-probe: permission must be a number: {}", args[3]);
        return 2;
    };
    let corpus = match std::fs::read_to_string(&args[2]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("parity-probe: {}: {error}", args[2]);
            return 2;
        }
    };
    let mut test = match TestServer::with_profile_no_plugins("vanilla") {
        Ok(test) => test,
        Err(error) => {
            eprintln!("parity-probe: booting the test server: {error:#}");
            return 2;
        }
    };
    // The oracle's scoreboard (`VanillaCommandParseOracle`: `TEAMS`, `OBJECTIVES`, all `ObjectiveCriteria.DUMMY`,
    // `displayAutoUpdate` true), so both sides complete `team`/`objective` arguments from the same state.
    for team in ["red", "blue"] {
        test.server.players.scoreboard.add_team(team, true);
    }
    for objective in ["kills", "health", "obj"] {
        beichen_server::scoreboard::add_objective(
            &mut test.server,
            beichen_server::scoreboard::Objective {
                name: objective.to_string(),
                criteria: beichen_server::scoreboard::Criteria::Dummy,
                display_name: mc_protocol::text::Text::literal(objective),
                render_type: beichen_server::scoreboard::RenderType::Integer,
                display_auto_update: true,
                number_format: None,
            },
        );
    }
    // The oracle's online players (`VanillaCommandParseOracle.PLAYERS`), logged in for real so the server lists them,
    // and its tracked score holders (`TRACKED`), created on `kills` as `getOrCreatePlayerScore` does.
    let mut players = Vec::new();
    for name in ["Player", "Steve", "Alex"] {
        players.push(FakeClient::connect(&mut test, name));
    }
    for holder in ["#total", "Steve", "fake"] {
        beichen_server::scoreboard::edit_score(&mut test.server, holder, "kills", |_| {});
    }
    let mut out = String::new();
    for input in corpus.lines() {
        out.push_str(&row(&test.server, input, op).to_string());
        out.push('\n');
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        return 2;
    }
    0
}
