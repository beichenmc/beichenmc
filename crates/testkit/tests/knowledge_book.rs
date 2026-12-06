//! `KnowledgeBookItem.use` (`KnowledgeBookItem`).
//!
//! The `recipes` data component (`DataComponents.RECIPES`,
//! `DataComponents`) carries the recipe keys; `use` consumes one
//! book, unlocks every keyed recipe through `ServerRecipeBook.addRecipes`
//! (`ServerRecipeBook`) and credits `Stats.ITEM_USED`
//! (`Stats`). An unknown key logs and FAILs after the consume
//! and a book with no `recipes` component FAILs without unlocking
//! anything.

use beichen_server::gameplay::advancements;
use beichen_server::gameplay::statistics;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;

const N: &str = "BookBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    // A deterministic recipe book: a stale playerdata file would make the
    // unlock a no-op.
    srv.cmd(&format!("recipe take {N} *"));
    c.sync(&mut srv, 2);
    c.clear_journal();
    (srv, c)
}

/// `minecraft:item` protocol id — the `StatEntry.value` of a `used` counter.
const KNOWLEDGE_BOOK_ITEM: i32 = 1458;

/// Give a knowledge book carrying `recipes` (a `/give` component list, the
/// `{"recipes":["minecraft:bread"]}` SNBT shape) and hold it.
fn give_book(srv: &mut TestServer, c: &mut FakeClient, recipes: &[&str]) {
    let list = recipes
        .iter()
        .map(|r| format!("\"{r}\""))
        .collect::<Vec<_>>()
        .join(",");
    let out = srv.cmd(&format!(
        "give {N} minecraft:knowledge_book[minecraft:recipes=[{list}]] 1"
    ));
    assert!(!out.to_ascii_lowercase().contains("unknown"), "give failed: {out}");
    c.hold(srv, "knowledge_book");
}

/// A book with recipes unlocks every one of them, consumes itself and credits
/// `used: minecraft:knowledge_book`.
#[test]
fn a_knowledge_book_unlocks_its_recipes_and_is_consumed() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    give_book(&mut srv, &mut c, &["minecraft:bread", "minecraft:stick"]);
    c.sync(&mut srv, 2);
    assert!(!advancements::knows_recipe(&srv.server, eid, "minecraft:bread"));
    assert!(!advancements::knows_recipe(&srv.server, eid, "minecraft:stick"));
    assert_eq!(
        statistics::value(&srv.server, eid, "minecraft:unused"),
        0,
        "sanity: an unknown custom stat reads 0"
    );
    let used_before = srv
        .server
        .players.players
        .get(&eid)
        .map(|p| p.stats.get_used("minecraft:knowledge_book"))
        .unwrap_or(-1);
    assert_eq!(used_before, 0, "the book has not been used yet");

    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    assert!(
        advancements::knows_recipe(&srv.server, eid, "minecraft:bread"),
        "the `recipes` component's bread key is unlocked (`KnowledgeBookItem`)"
    );
    assert!(
        advancements::knows_recipe(&srv.server, eid, "minecraft:stick"),
        "and the stick key too"
    );
    assert_eq!(
        srv.server
            .players.players
            .get(&eid)
            .map(|p| p.stats.get_used("minecraft:knowledge_book")),
        Some(1),
        "`awardStat(Stats.ITEM_USED)` (`KnowledgeBookItem`)"
    );
    // `itemStack.consume(1, player)` empties the hand.
    assert!(
        srv.find_slot(N, "knowledge_book").is_none(),
        "the book is consumed"
    );
    // The recipe book delta is pushed as a non-replace `RecipeBookAdd`.
    let adds = c.all::<up::RecipeBookAdd>();
    assert!(
        adds.iter().any(|a| !a.replace && !a.entries.is_empty()),
        "an unlock `RecipeBookAdd` arrives: {adds:?}"
    );
    // And `used: minecraft:knowledge_book` reaches the client typed as
    // `Stats.ITEM_USED` (`stat_type` 2, the `minecraft:item` entry id).
    c.request_stats(&mut srv);
    c.until(&mut srv, "the used counter on the wire", 40, |c| {
        c.stat_entry(2, KNOWLEDGE_BOOK_ITEM) == Some(1)
    });
    assert_eq!(
        c.stat_entry(2, KNOWLEDGE_BOOK_ITEM),
        Some(1),
        "the client receives `used: minecraft:knowledge_book` (stat_type 2)"
    );
}

/// An unknown recipe key FAILs after the consume: nothing is unlocked, the
/// book is gone, and no use stat is credited.
#[test]
fn an_unknown_recipe_consumes_the_book_and_unlocks_nothing() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    give_book(
        &mut srv,
        &mut c,
        &["minecraft:bread", "minecraft:no_such_recipe"],
    );
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    assert!(
        !advancements::knows_recipe(&srv.server, eid, "minecraft:bread"),
        "the whole book FAILs on the first unknown key — nothing is awarded"
    );
    assert!(
        srv.find_slot(N, "knowledge_book").is_none(),
        "the consume already ran, so the book is gone"
    );
    assert_eq!(
        srv.server
            .players.players
            .get(&eid)
            .map(|p| p.stats.get_used("minecraft:knowledge_book")),
        Some(0),
        "the FAIL arm returns before `awardStat`"
    );
}

/// A knowledge book with no `recipes` component is eaten and FAILs — vanilla's
/// `getOrDefault(RECIPES, List.of())` + `if (recipeIds.isEmpty()) return FAIL`
/// .
#[test]
fn a_bare_knowledge_book_is_consumed_and_unlocks_nothing() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    srv.give(N, "knowledge_book", 1);
    c.hold(&mut srv, "knowledge_book");
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    assert!(
        srv.find_slot(N, "knowledge_book").is_none(),
        "the empty book is still consumed"
    );
    assert_eq!(
        srv.server
            .players.players
            .get(&eid)
            .map(|p| p.stats.get_used("minecraft:knowledge_book")),
        Some(0),
        "no use stat for the empty-book FAIL arm"
    );
}
