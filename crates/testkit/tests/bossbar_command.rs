//! `/bossbar` reply text, one case per `BossBarCommands` method (`BossBarCommands`).
//! Each reply is the vanilla translation key rendered with vanilla's arguments, and `[name]` is
//! `CustomBossEvent.getDisplayName` (`CustomBossEvent`).

use beichen_testkit::TestServer;

#[test]
fn create_reports_the_created_bar_and_refuses_a_duplicate_id() {
    // `createBar` (`BossBarCommands`).
    let mut srv = TestServer::new().expect("boot");
    assert_eq!(
        srv.cmd("bossbar add test:a Hello"),
        "Created custom bossbar [Hello]"
    );
    // `ERROR_ALREADY_EXISTS`.
    assert_eq!(
        srv.cmd("bossbar add test:a Hello"),
        "A bossbar already exists with the ID 'test:a'"
    );
}

#[test]
fn unknown_ids_fail_with_the_unknown_key() {
    // `getBossBar` (`BossBarCommands`) throws `ERROR_DOESNT_EXIST` for every branch that takes an id.
    let mut srv = TestServer::new().expect("boot");
    assert_eq!(
        srv.cmd("bossbar get test:none value"),
        "No bossbar exists with the ID 'test:none'"
    );
    assert_eq!(
        srv.cmd("bossbar set test:none value 5"),
        "No bossbar exists with the ID 'test:none'"
    );
    assert_eq!(
        srv.cmd("bossbar remove test:none"),
        "No bossbar exists with the ID 'test:none'"
    );
}

#[test]
fn set_and_get_branches_report_their_keys_and_the_unchanged_refusals() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("bossbar add test:a Hello");

    // `getValue` / `getMax` (`BossBarCommands`).
    assert_eq!(
        srv.cmd("bossbar get test:a value"),
        "Custom bossbar [Hello] has a value of 0"
    );
    assert_eq!(
        srv.cmd("bossbar get test:a max"),
        "Custom bossbar [Hello] has a maximum of 100"
    );

    // `setValue`: the same value is `ERROR_NO_VALUE_CHANGE`.
    assert_eq!(
        srv.cmd("bossbar set test:a value 50"),
        "Custom bossbar [Hello] has changed value to 50"
    );
    assert_eq!(
        srv.cmd("bossbar set test:a value 50"),
        "Nothing changed. That's already the value of this bossbar"
    );

    // `setMax`.
    assert_eq!(
        srv.cmd("bossbar set test:a max 200"),
        "Custom bossbar [Hello] has changed maximum to 200"
    );
    assert_eq!(
        srv.cmd("bossbar set test:a max 200"),
        "Nothing changed. That's already the maximum of this bossbar"
    );

    // `setColor` and `setStyle`.
    assert_eq!(
        srv.cmd("bossbar set test:a color red"),
        "Custom bossbar [Hello] has changed color"
    );
    assert_eq!(
        srv.cmd("bossbar set test:a color red"),
        "Nothing changed. That's already the color of this bossbar"
    );
    assert_eq!(
        srv.cmd("bossbar set test:a style notched_6"),
        "Custom bossbar [Hello] has changed style"
    );
    assert_eq!(
        srv.cmd("bossbar set test:a style notched_6"),
        "Nothing changed. That's already the style of this bossbar"
    );

    // `setName`: the success reply names the bar with its new name.
    assert_eq!(
        srv.cmd("bossbar set test:a name Bye"),
        "Custom bossbar [Bye] has been renamed"
    );
    assert_eq!(
        srv.cmd("bossbar set test:a name Bye"),
        "Nothing changed. That's already the name of this bossbar"
    );
    assert_eq!(
        srv.cmd("bossbar get test:a value"),
        "Custom bossbar [Bye] has a value of 50"
    );

    // `setVisible` and `getVisible`.
    assert_eq!(
        srv.cmd("bossbar get test:a visible"),
        "Custom bossbar [Bye] is currently visible"
    );
    assert_eq!(
        srv.cmd("bossbar set test:a visible false"),
        "Custom bossbar [Bye] is now hidden"
    );
    assert_eq!(
        srv.cmd("bossbar set test:a visible false"),
        "Nothing changed. The bossbar is already hidden"
    );
    assert_eq!(
        srv.cmd("bossbar get test:a visible"),
        "Custom bossbar [Bye] is currently hidden"
    );

    // `getPlayers` with nobody on the bar.
    assert_eq!(
        srv.cmd("bossbar get test:a players"),
        "Custom bossbar [Bye] has no players currently online"
    );
}

#[test]
fn list_and_remove_report_the_bars_and_their_counts() {
    // `listBars` and `removeBar`.
    let mut srv = TestServer::new().expect("boot");
    assert_eq!(
        srv.cmd("bossbar list"),
        "There are no custom bossbars active"
    );
    srv.cmd("bossbar add test:a Hello");
    assert_eq!(
        srv.cmd("bossbar list"),
        "There are 1 custom bossbar(s) active: [Hello]"
    );
    assert_eq!(
        srv.cmd("bossbar remove test:a"),
        "Removed custom bossbar [Hello]"
    );
    assert_eq!(
        srv.cmd("bossbar list"),
        "There are no custom bossbars active"
    );
}
