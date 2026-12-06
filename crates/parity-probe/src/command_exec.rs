//! `parity-probe command_exec <script.jsonl> <out.jsonl>`: the Rust side of the command exec harness
//! (`tools/parity/test_command_exec_parity.py`), the counterpart of `VanillaCommandExecOracle`.
//!
//! Every `cmd` op of the script runs as the player `Player` (opped) on a booted test server, through
//! `Server::run_command_detailed` (the same dispatch the in-game chat path uses). Each recorded command
//! writes one JSON row in the oracle's shape: `cmd`, `messages` (the system messages sent to the player, as
//! plain text, then the console-style output lines) and `results` (`[[success, value]]` of the
//! `CommandResultCallback`, empty when none was reported).

use beichen_testkit::{FakeClient, TestServer};
use serde_json::{json, Value};

const PLAYER: &str = "Player";

pub fn main(args: &[String]) -> i32 {
    if args.len() != 4 {
        eprintln!("usage: parity-probe command_exec <script.jsonl> <out.jsonl>");
        return 2;
    }
    let script = match std::fs::read_to_string(&args[2]) {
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
    test.setup_platform();
    // The oracle's stand-in player never receives `PlayerLoaded`, so `ServerPlayer.isInvulnerableTo`
    // (`ServerPlayer`, `!this.connection.hasClientLoaded()`) refuses every damage source
    // there (`/damage @s 0` is `(false, 0)`). The probe leaves the client unloaded the same way.
    let mut client = FakeClient::connect_with(&mut test, PLAYER, false);
    test.tp(PLAYER, 0.5, 201.0, 0.5);
    client.sync(&mut test, 6);
    // The oracle's console grants the same operator status before the script runs.
    test.cmd(&format!("op {PLAYER}"));
    // `setup_platform` arms the bot-suite rules (keep_inventory true, natural_health_regeneration false), which the
    // oracle's stand-in server never sees: its rules are vanilla's defaults, so the probe restores them.
    test.cmd("gamerule keep_inventory false");
    test.cmd("gamerule natural_health_regeneration true");
    let eid = test.eid(PLAYER);

    let mut out = String::new();
    for (index, line) in script.lines().filter(|line| !line.trim().is_empty()).enumerate() {
        let op: Value = match serde_json::from_str(line) {
            Ok(op) => op,
            Err(error) => {
                eprintln!("parity-probe: script line {}: {error}", index + 1);
                return 2;
            }
        };
        if op["op"] != "cmd" {
            continue;
        }
        let command = op["cmd"].as_str().unwrap_or_default();
        let run = test
            .server
            .run_command_detailed(Some(eid), PLAYER, command.strip_prefix('/').unwrap_or(command), 4);
        if op.get("record").and_then(Value::as_bool).unwrap_or(true) {
            let messages: Vec<String> = run
                .feedback
                .iter()
                .map(|message| message.to_plain())
                .chain(run.lines.iter().map(|line| line.to_plain()).filter(|line| !line.is_empty()))
                .collect();
            let results: Vec<Value> = run.result.map(|(success, value)| json!([success, value])).into_iter().collect();
            out.push_str(&json!({"cmd": command, "messages": messages, "results": results}).to_string());
            out.push('\n');
        }
    }
    drop(client);
    if let Err(error) = std::fs::write(&args[3], out) {
        eprintln!("parity-probe: {}: {error}", args[3]);
        return 2;
    }
    0
}
