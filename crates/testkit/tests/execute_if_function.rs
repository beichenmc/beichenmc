//! `execute if|unless function <name>` (`ExecuteCommand`, `ExecuteIfFunctionCustomModifier`,
//! `scheduleFunctionConditionsAndTest`): the value is the first `/return` that runs (0 when none does), `if`
//! holds on a nonzero value and `unless` on zero, a `return` discards the rest of the call, and an empty function set
//! queues nothing so the chain stops for both forms.

use std::fs;
use std::path::Path;

use beichen_testkit::TestServer;

fn write_pack(world: &Path, name: &str, files: &[(&str, &str)]) {
    let root = world.join("datapacks").join(name);
    fs::create_dir_all(&root).expect("pack dir");
    fs::write(
        root.join("pack.mcmeta"),
        r#"{"pack":{"min_format":1,"max_format":200,"description":"execute function test"}}"#,
    )
    .expect("pack.mcmeta");
    for (rel, body) in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(path, body).expect("file");
    }
}

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "fns",
        &[
            ("data/test/function/ret5.mcfunction", "return 5\n"),
            ("data/test/function/ret0.mcfunction", "return 0\n"),
            ("data/test/function/retfail.mcfunction", "return fail\n"),
            // Falls off the end: no return, so the value is 0, but the body still runs.
            ("data/test/function/fallthrough.mcfunction", "scoreboard objectives add body dummy\n"),
            ("data/test/tags/function/both.json", r#"{"values":["test:fallthrough","test:ret5"]}"#),
            ("data/test/tags/function/ret_first.json", r#"{"values":["test:ret0","test:ret5"]}"#),
            ("data/test/tags/function/empty.json", r#"{"values":[]}"#),
        ],
    );
    srv.cmd("reload");
    srv
}

fn has_objective(srv: &TestServer, name: &str) -> bool {
    srv.server.players.scoreboard.objective(name).is_some()
}

#[test]
fn a_nonzero_return_passes_if_and_fails_unless() {
    let mut srv = boot();
    srv.cmd("execute if function test:ret5 run scoreboard objectives add if5 dummy");
    assert!(has_objective(&srv, "if5"));
    srv.cmd("execute unless function test:ret5 run scoreboard objectives add unless5 dummy");
    assert!(!has_objective(&srv, "unless5"));
}

#[test]
fn a_zero_return_or_a_fail_is_false_for_if_and_true_for_unless() {
    let mut srv = boot();
    srv.cmd("execute if function test:ret0 run scoreboard objectives add if0 dummy");
    srv.cmd("execute if function test:retfail run scoreboard objectives add iffail dummy");
    assert!(!has_objective(&srv, "if0"));
    assert!(!has_objective(&srv, "iffail"));
    srv.cmd("execute unless function test:ret0 run scoreboard objectives add unless0 dummy");
    assert!(has_objective(&srv, "unless0"));
}

#[test]
fn a_body_that_falls_through_runs_and_counts_as_zero() {
    let mut srv = boot();
    srv.cmd("execute if function test:fallthrough run scoreboard objectives add iffell dummy");
    // The body ran (the objective `body` exists) and its value 0 fails `if`.
    assert!(has_objective(&srv, "body"));
    assert!(!has_objective(&srv, "iffell"));
    srv.cmd("execute unless function test:fallthrough run scoreboard objectives add unlessfell dummy");
    assert!(has_objective(&srv, "unlessfell"));
}

#[test]
fn a_tag_runs_its_functions_until_one_returns() {
    let mut srv = boot();
    // The first body falls through, the second returns 5: the value is 5.
    srv.cmd("execute if function #test:both run scoreboard objectives add tagok dummy");
    assert!(has_objective(&srv, "tagok"));
}

#[test]
fn a_return_discards_the_rest_of_the_call() {
    let mut srv = boot();
    // ret0 returns first, so ret5 never runs and the value stays 0 (`CallFunction` shares the frame).
    srv.cmd("execute if function #test:ret_first run scoreboard objectives add tail dummy");
    assert!(!has_objective(&srv, "tail"));
    srv.cmd("execute unless function #test:ret_first run scoreboard objectives add tailu dummy");
    assert!(has_objective(&srv, "tailu"));
}

#[test]
fn an_empty_function_set_stops_the_chain_for_if_and_unless() {
    let mut srv = boot();
    srv.cmd("execute if function #test:empty run scoreboard objectives add emp1 dummy");
    srv.cmd("execute unless function #test:empty run scoreboard objectives add emp2 dummy");
    assert!(!has_objective(&srv, "emp1"));
    assert!(!has_objective(&srv, "emp2"));
}

/// `execute if function <name> run …`: the node is a `fork` (`ExecuteCommand`), and
/// `scheduleFunctionConditionsAndTest` reports `getFunctions`' unknown-function failure through
/// `handleError(e, modifiers.isForked(), …)`, which is silent in forked mode.
#[test]
fn an_unknown_function_is_dropped_silently_by_the_fork() {
    let mut srv = boot();
    assert_eq!(srv.cmd("execute if function test:missing run say hi"), "");
}
