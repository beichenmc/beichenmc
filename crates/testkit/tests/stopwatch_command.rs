//! `/stopwatch` — `StopwatchCommand` over the `Stopwatches` saved data
//! (`data/minecraft/stopwatches.dat`, one `Stopwatch` record each).
//! Wall-clock based (`Util.getMillis`), so
//! the elapsed value is asserted by shape, not by an exact number.

use beichen_testkit::TestServer;

#[test]
fn create_query_restart_remove_and_persist() {
    let mut srv = TestServer::new().expect("boot");

    let created = srv.cmd("stopwatch create test:run");
    assert!(created.contains("test:run"), "create reply: {created}");
    // `commands.stopwatch.already_exists` for a second create.
    let again = srv.cmd("stopwatch create test:run");
    assert!(again.contains("test:run"), "already-exists reply: {again}");

    std::thread::sleep(std::time::Duration::from_millis(20));
    let queried = srv.cmd("stopwatch query test:run");
    assert!(queried.contains("test:run"), "query reply: {queried}");
    assert!(
        queried.contains("0.0") || queried.contains("0.1") || queried.contains("0.2"),
        "query did not report elapsed seconds: {queried}"
    );

    let restarted = srv.cmd("stopwatch restart test:run");
    assert!(restarted.contains("test:run"), "restart reply: {restarted}");

    // The saved data round-trips through `<world>/data/minecraft/stopwatches.dat`.
    srv.server.save_all();
    let world = srv.server.core.config.world_dir.clone();
    let reloaded = beichen_server::command::stopwatch_cmds::store_for(&world);
    let id = "test:run".parse().expect("id");
    assert!(reloaded.get(&id).is_some(), "stopwatch did not persist");

    let removed = srv.cmd("stopwatch remove test:run");
    assert!(removed.contains("test:run"), "remove reply: {removed}");
    let missing = srv.cmd("stopwatch query test:run");
    assert!(missing.contains("test:run"), "does-not-exist reply: {missing}");
}
