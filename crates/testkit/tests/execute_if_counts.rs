//! `execute if|unless` NUMERIC conditions report their count, the way
//! `createNumericConditionalHandler` does (`ExecuteCommand`):
//! `entity` (the matched entity count), `data` (`checkMatchingData`'s
//! matched-tag count), `items` (the summed stack counts), `slots` and
//! `blocks` ( → `addIfBlocksConditional`, the matched cell count) return the
//! count; every other condition is `addConditional` or the fork-only `function`
//! modifier and returns 1. The count is both the pass reply's `Count:` and what
//! `execute store result` writes (`storeValue` reads the callback's `result`).

use beichen_testkit::{FakeClient, TestServer};

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("scoreboard objectives add rv dummy");
    srv
}

fn score(srv: &TestServer, holder: &str) -> Option<i32> {
    srv.server.players.scoreboard.score(holder, "rv").map(|s| s.value)
}

/// Three `horde`-tagged zombies on the platform. Every count selector filters by the tag: the
/// test world may hold its own zombies in the loaded chunks.
fn three_zombies(srv: &mut TestServer) {
    for i in 0..3 {
        srv.cmd(&format!("summon zombie {} 201 2 {{Tags:[\"horde\"]}}", i * 2));
    }
}

#[test]
fn if_entity_prints_the_matched_count() {
    let mut srv = boot();
    three_zombies(&mut srv);
    assert_eq!(
        srv.cmd("execute if entity @e[tag=horde]"),
        "Test passed. Count: 3"
    );
    // A selector that matches a subset counts that subset.
    assert_eq!(
        srv.cmd("execute if entity @e[tag=horde,limit=2]"),
        "Test passed. Count: 2"
    );
    // Zero matches: the handler throws (`ERROR_CONDITIONAL_FAILED`), a plain failure.
    assert_eq!(
        srv.cmd("execute if entity @e[tag=horde_not]"),
        "Test failed"
    );
}

#[test]
fn unless_entity_fails_with_the_matched_count() {
    let mut srv = boot();
    three_zombies(&mut srv);
    // `createNumericConditionalHandler`'s `unless` branch: a non-zero count is
    // `ERROR_CONDITIONAL_FAILED_COUNT`, and a zero count is the 1-valued pass.
    assert_eq!(
        srv.cmd("execute unless entity @e[tag=horde]"),
        "Test failed. Count: 3"
    );
    assert_eq!(
        srv.cmd("execute unless entity @e[tag=horde_not]"),
        "Test passed"
    );
}

#[test]
fn if_entity_counts_a_bare_player_name_as_one() {
    let mut srv = boot();
    let mut c = FakeClient::connect(&mut srv, "CountBot");
    c.sync(&mut srv, 3);
    // `EntityArgument` resolves a bare word to the online player: one entity, count 1.
    assert_eq!(srv.cmd("execute if entity CountBot"), "Test passed. Count: 1");
    assert_eq!(
        srv.cmd("execute if entity NoSuchPlayer"),
        "Test failed"
    );
}

#[test]
fn if_data_prints_the_matched_tag_count() {
    let mut srv = boot();
    // `NbtPath.countMatching` over a chest with three items: `Items[]` matches the
    // three element tags, `Items` the one list tag (`checkMatchingData`).
    srv.cmd("setblock 2 201 2 minecraft:chest");
    srv.cmd(
        r#"data merge block 2 201 2 {Items:[{Slot:0b,id:"minecraft:stone",count:1},{Slot:1b,id:"minecraft:stone",count:1},{Slot:2b,id:"minecraft:stone",count:1}]}"#,
    );
    assert_eq!(
        srv.cmd("execute if data block 2 201 2 Items[]"),
        "Test passed. Count: 3"
    );
    assert_eq!(
        srv.cmd("execute if data block 2 201 2 Items"),
        "Test passed. Count: 1"
    );
    assert_eq!(
        srv.cmd("execute unless data block 2 201 2 Items[]"),
        "Test failed. Count: 3"
    );
    assert_eq!(
        srv.cmd("execute if data block 2 201 2 Missing"),
        "Test failed"
    );
}

#[test]
fn if_data_counts_an_entity_tag_list() {
    let mut srv = boot();
    srv.cmd(r#"summon zombie 0 201 2 {Tags:["list","a","b"]}"#);
    assert_eq!(
        srv.cmd("execute if data entity @e[tag=list,limit=1] Tags[]"),
        "Test passed. Count: 3"
    );
    assert_eq!(
        srv.cmd("execute if data entity @e[tag=list,limit=1] Tags"),
        "Test passed. Count: 1"
    );
}

#[test]
fn if_items_prints_the_summed_item_count() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("scoreboard objectives add rv dummy");
    let mut c = FakeClient::connect(&mut srv, "ItemsBot");
    srv.tp("ItemsBot", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("give ItemsBot minecraft:stone 16");
    srv.cmd("give ItemsBot minecraft:stone 16");
    // `countItems` sums `ItemStack.getCount()` over the matching stacks.
    assert_eq!(
        srv.cmd("execute if items entity ItemsBot hotbar.* minecraft:stone"),
        "Test passed. Count: 32"
    );
    assert_eq!(
        srv.cmd("execute unless items entity ItemsBot hotbar.* minecraft:stone"),
        "Test failed. Count: 32"
    );
    assert_eq!(
        srv.cmd("execute if items entity ItemsBot hotbar.* minecraft:dirt"),
        "Test failed"
    );
}

#[test]
fn store_result_reads_the_numeric_condition_count() {
    let mut srv = boot();
    three_zombies(&mut srv);
    // The tail-less numeric condition is the command: its handler returns the count
    // (`createNumericConditionalHandler`) and `store result` writes it.
    assert_eq!(
        srv.cmd("execute store result score Tally rv if entity @e[tag=horde]"),
        "Test passed. Count: 3"
    );
    assert_eq!(score(&srv, "Tally"), Some(3));
    // `store success` writes the pass flag, not the count (`storeValue`).
    assert_eq!(
        srv.cmd("execute store success score Ok rv if entity @e[tag=horde]"),
        "Test passed. Count: 3"
    );
    assert_eq!(score(&srv, "Ok"), Some(1));
    // A failing condition reports `onFailure` (success 0, result 0): the score goes to 0.
    srv.cmd("scoreboard players set Miss rv 7");
    assert_eq!(
        srv.cmd("execute store result score Miss rv if entity @e[tag=horde_not]"),
        "Test failed"
    );
    assert_eq!(score(&srv, "Miss"), Some(0));
    // `data` is numeric too: `list[]` matches the three element tags.
    srv.cmd(r#"data merge storage minecraft:probe {list:[1,2,3]}"#);
    assert_eq!(
        srv.cmd("execute store result score Tags rv if data storage minecraft:probe list[]"),
        "Test passed. Count: 3"
    );
    assert_eq!(score(&srv, "Tags"), Some(3));
}

#[test]
fn store_result_reads_one_for_a_boolean_condition() {
    let mut srv = boot();
    srv.cmd("scoreboard players set Alice rv 5");
    // `score … matches` is `addConditional`: a boolean, so the result is 1.
    assert_eq!(
        srv.cmd("execute store result score Tally rv if score Alice rv matches 5"),
        "Test passed"
    );
    assert_eq!(score(&srv, "Tally"), Some(1));
    // `if block` is `addConditional` too.
    srv.cmd("setblock 2 201 2 minecraft:gold_block");
    assert_eq!(
        srv.cmd("execute store result score Block rv if block 2 201 2 minecraft:gold_block"),
        "Test passed"
    );
    assert_eq!(score(&srv, "Block"), Some(1));
}

#[test]
fn a_condition_after_the_sink_still_gates_the_tail() {
    let mut srv = boot();
    three_zombies(&mut srv);
    // The sink's own nodes end at `<objective>` (`wrapStores`); the `if` after
    // them belongs to the chain. It used to be swallowed by the sink parse, so the tail
    // ran unconditionally.
    // A failing condition drops the fork: no source passes, so the tail never runs and no
    // callback fires (`ContextChain.executeAll`, `ContextChain`) — an existing
    // score is left alone rather than zeroed.
    srv.cmd("scoreboard players set Tally rv 7");
    srv.cmd(
        "execute store result score Tally rv if entity @e[tag=horde_not] run scoreboard players set Mark rv 9",
    );
    assert_eq!(score(&srv, "Mark"), None, "the failing condition must stop the tail");
    assert_eq!(score(&srv, "Tally"), Some(7), "a dropped fork writes nothing");
    // A passing condition runs the tail; with a `run` tail the sink stores the TAIL's
    // result — `scoreboard players set` returns the tracked total (`value * targets`,
    // `ScoreboardCommand`) — not the condition's count.
    srv.cmd(
        "execute store result score Tally rv if entity @e[tag=horde] run scoreboard players set Mark rv 9",
    );
    assert_eq!(score(&srv, "Mark"), Some(9), "the passing condition must run the tail");
    assert_eq!(score(&srv, "Tally"), Some(9), "the sink stores the tail's return, not the count");
}

#[test]
fn chained_store_sinks_are_all_written() {
    let mut srv = boot();
    three_zombies(&mut srv);
    // `wrapStores` is recursive: each sink chains a callback
    // (`CommandResultCallback::chain`), so both scores are written.
    assert_eq!(
        srv.cmd("execute store result score First rv store result score Second rv if entity @e[tag=horde]"),
        "Test passed. Count: 3"
    );
    assert_eq!(score(&srv, "First"), Some(3));
    assert_eq!(score(&srv, "Second"), Some(3));
}
