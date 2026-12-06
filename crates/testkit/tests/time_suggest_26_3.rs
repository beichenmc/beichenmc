//! `/time … query <timeline>` suggestions (`TimeCommand`,
//! `suggestTimelines`): only the timelines whose clock is the clock the command reads
//! (`timeline.value().clock().equals(clock)`). The read clock is the source's default clock, or the one `time of
//! <clock>` names (`TimeCommand`, `getDefaultClock`).
//!
//! Vanilla registers four timelines, all on the overworld clock (`world/timeline/Timelines` keys,
//!  `overworldClock`, `Timeline.builder(overworldClock)`): `day`, `early_game`, `moon`,
//! `villager_schedule`. The same four are the synced registry (`crates/data/assets/synced_registries.json`).
//! The `time` literal of `query time` is a sibling of the timeline argument, so it appears in the same reply; the
//! helper keeps only the `minecraft:` identifiers, which are the timeline suggestions.

use beichen_server::command::suggest::suggest;
use beichen_testkit::TestServer;

/// The timeline identifiers the server suggests for `command` (the text without the leading `/`), sorted.
fn timelines(srv: &TestServer, command: &str) -> Vec<String> {
    let mut out: Vec<String> = suggest(&srv.server, command, 1)
        .map(|s| {
            s.suggestions
                .into_iter()
                .map(|e| e.text)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.starts_with("minecraft:"))
        .collect();
    out.sort();
    out
}

fn overworld_timelines() -> Vec<String> {
    vec![
        "minecraft:day".to_string(),
        "minecraft:early_game".to_string(),
        "minecraft:moon".to_string(),
        "minecraft:villager_schedule".to_string(),
    ]
}

#[test]
fn time_query_suggests_the_overworld_timelines_by_default() {
    let srv = TestServer::new().expect("boot");
    // The default clock of the overworld is `minecraft:overworld`, the clock every vanilla timeline runs on.
    assert_eq!(timelines(&srv, "time query "), overworld_timelines());
    assert_eq!(
        timelines(&srv, "time of minecraft:overworld query "),
        overworld_timelines()
    );
}

#[test]
fn time_query_filters_the_suggestions_by_the_typed_prefix() {
    let srv = TestServer::new().expect("boot");
    // `suggestResource` keeps the identifiers that start with what was typed.
    assert_eq!(
        timelines(&srv, "time query minecraft:mo"),
        vec!["minecraft:moon".to_string()]
    );
    assert_eq!(
        timelines(&srv, "time query minecraft:early"),
        vec!["minecraft:early_game".to_string()]
    );
}

#[test]
fn no_timeline_is_suggested_on_a_clock_none_of_them_runs_on() {
    let srv = TestServer::new().expect("boot");
    // `time of minecraft:the_end query` reads the end clock; no vanilla timeline is on it, so no timeline is
    // suggested (`TimeCommand` filters every registered timeline out).
    assert!(timelines(&srv, "time of minecraft:the_end query ").is_empty());
}
