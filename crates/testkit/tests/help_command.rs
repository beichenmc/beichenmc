//! `/help` through the server (`HelpCommand`).
//!
//! Brigadier's smart usage: `[optional]`, `(a|b)` alternation and one line per
//! visible child, filtered by the source's permission level.

use beichen_testkit::TestServer;

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv
}

#[test]
fn help_lists_the_command_roots() {
    let mut srv = boot();
    let out = srv.cmd("help");
    assert!(out.contains("/help [<command>]"), "{out}");
    assert!(out.contains("/say <message>"), "{out}");
    assert!(out.contains("/tp -> teleport"), "{out}");
    // A root whose children are all literals shows them as an alternation
    // (`CommandDispatcher.getSmartUsage`, `CommandDispatcher`).
    assert!(out.contains("/place (feature|structure|jigsaw|template)"), "{out}");
}

#[test]
fn help_with_a_command_lists_its_smart_usage() {
    let mut srv = boot();
    let out = srv.cmd("help say");
    assert!(out.contains("/say <message>"), "{out}");
    // `place` has four literals: the `(feature|jigsaw|structure|template)` shape.
    // `help place` lists the node's children, one usage line each, with the
    // chain past each child and `<pos>` optional because `feature` executes.
    let out = srv.cmd("help place");
    assert!(out.contains("/place feature <feature> [<pos>]"), "{out}");
    assert!(out.contains("/place structure <structure> [<pos>]"), "{out}");
    // Brigadier's `deep` flag stops the recursion past the first optional
    // child (`CommandDispatcher`), so the template chain reads
    // one level, exactly as the vanilla help screen does.
    assert!(out.contains("/place template <template> [<pos>]"), "{out}");
    // A redirect child renders as `-> target` and a child with
    // several literals as the `(a|b)` alternation.
    let out = srv.cmd("help execute");
    assert!(out.contains("/execute as <targets> -> execute"), "{out}");
    assert!(out.contains("/execute positioned (<pos>|as|over)"), "{out}");
    let out = srv.cmd("help time");
    assert!(out.contains("/time set") || out.contains("/time (set|query)"), "{out}");
}

#[test]
fn help_refuses_a_line_that_matches_nothing() {
    let mut srv = boot();
    let out = srv.cmd("help definitely_not_a_command");
    assert!(out.contains("Unknown command or insufficient permissions"), "{out}");
}

#[test]
fn help_hides_commands_above_the_source_level() {
    let mut srv = boot();
    // The console source runs at level 4 but `/help` filters by the caller's
    // level: a level-0 source sees only the unrestricted roots.
    let out = srv.server.run_command(None, "low", "help", 0);
    assert!(out.contains("/help"), "{out}");
    assert!(!out.contains("/tick"), "a level-0 source must not see /tick (level 3): {out}");
    assert!(!out.contains("/ban"), "a level-0 source must not see /ban (level 3): {out}");
}
