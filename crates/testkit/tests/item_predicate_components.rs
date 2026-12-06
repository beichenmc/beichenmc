//! The `~` sub-predicates over list components (`CollectionPredicate` with its
//! `contains` / `count` / `size` parts, and the element predicates of fireworks, written and
//! writable books, attribute modifiers, containers and bundles), through `/clear`.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "ClearCmd";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Give the player one item built from `item` (an id with its component patch).
fn give_one(srv: &mut TestServer, item: &str) {
    let out = srv.cmd(&format!("give {N} {item} 1"));
    assert!(out.contains("Gave 1"), "give {item} failed: {out}");
}

#[test]
fn fireworks_predicate_matches_explosions_and_flight_duration() {
    let (mut srv, _c) = boot();
    give_one(
        &mut srv,
        "minecraft:firework_rocket[minecraft:fireworks={flight_duration:2,explosions:[{shape:\"star\",has_twinkle:1b,has_trail:0b,colors:[16711680]}]}]",
    );
    assert!(srv.cmd(&format!("clear {N} *[minecraft:fireworks~{{explosions:{{contains:[{{shape:\"burst\"}}]}}}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:fireworks~{{flight_duration:{{min:3}}}}]")).contains("No items were found"));
    let out = srv.cmd(&format!(
        "clear {N} *[minecraft:fireworks~{{explosions:{{contains:[{{shape:\"star\"}}],count:[{{test:{{shape:\"star\"}},count:{{min:1}}}}],size:{{max:1}}}},flight_duration:2}}]"
    ));
    assert!(out.contains("Removed 1 item(s)"), "{out}");
}

#[test]
fn firework_explosion_predicate_matches_shape_and_effects() {
    let (mut srv, _c) = boot();
    give_one(
        &mut srv,
        "minecraft:firework_star[minecraft:firework_explosion={shape:\"large_ball\",has_twinkle:1b,has_trail:0b,colors:[255]}]",
    );
    assert!(srv.cmd(&format!("clear {N} *[minecraft:firework_explosion~{{has_trail:1b}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:firework_explosion~{{shape:\"star\"}}]")).contains("No items were found"));
    let out = srv.cmd(&format!("clear {N} *[minecraft:firework_explosion~{{shape:\"large_ball\",has_twinkle:1b}}]"));
    assert!(out.contains("Removed 1 item(s)"), "{out}");
}

#[test]
fn written_book_predicate_matches_author_title_generation_and_pages() {
    let (mut srv, _c) = boot();
    give_one(
        &mut srv,
        "minecraft:written_book[minecraft:written_book_content={title:\"Tome\",author:\"Ann\",generation:0,pages:[\"hello\",\"world\"]}]",
    );
    assert!(srv.cmd(&format!("clear {N} *[minecraft:written_book_content~{{author:\"Bob\"}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:written_book_content~{{title:\"Other\"}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:written_book_content~{{generation:{{min:1}}}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:written_book_content~{{pages:{{size:{{min:3}}}}}}]")).contains("No items were found"));
    let out = srv.cmd(&format!(
        "clear {N} *[minecraft:written_book_content~{{author:\"Ann\",title:\"Tome\",pages:{{contains:[\"world\"],count:[{{test:\"hello\",count:{{min:1,max:1}}}}]}}}}]"
    ));
    assert!(out.contains("Removed 1 item(s)"), "{out}");
}

#[test]
fn writable_book_predicate_matches_the_pages_text() {
    let (mut srv, _c) = boot();
    give_one(&mut srv, "minecraft:writable_book[minecraft:writable_book_content={pages:[\"draft one\",\"draft two\"]}]");
    assert!(srv.cmd(&format!("clear {N} *[minecraft:writable_book_content~{{pages:{{contains:[\"final\"]}}}}]")).contains("No items were found"));
    let out = srv.cmd(&format!("clear {N} *[minecraft:writable_book_content~{{pages:{{contains:[\"draft two\"]}}}}]"));
    assert!(out.contains("Removed 1 item(s)"), "{out}");
}

#[test]
fn attribute_modifiers_predicate_matches_entries() {
    let (mut srv, _c) = boot();
    give_one(
        &mut srv,
        "minecraft:iron_sword[minecraft:attribute_modifiers=[{type:\"attack_damage\",id:\"minecraft:boost\",amount:2.0d,operation:\"add_value\",slot:\"mainhand\"}]]",
    );
    assert!(srv.cmd(&format!("clear {N} *[minecraft:attribute_modifiers~{{modifiers:{{contains:[{{id:\"minecraft:nope\"}}]}}}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:attribute_modifiers~{{modifiers:{{contains:[{{slot:\"feet\"}}]}}}}]")).contains("No items were found"));
    let out = srv.cmd(&format!(
        "clear {N} *[minecraft:attribute_modifiers~{{modifiers:{{contains:[{{id:\"minecraft:boost\",operation:\"add_value\",amount:{{min:2}}}}]}}}}]"
    ));
    assert!(out.contains("Removed 1 item(s)"), "{out}");
}

#[test]
fn container_predicate_matches_nested_item_predicates_and_counts() {
    let (mut srv, _c) = boot();
    give_one(
        &mut srv,
        "minecraft:chest[minecraft:container=[{slot:0,item:{id:\"minecraft:stone\",count:5}},{slot:2,item:{id:\"minecraft:dirt\",count:1}}]]",
    );
    assert!(srv.cmd(&format!("clear {N} *[minecraft:container~{{items:{{contains:[{{items:\"minecraft:gold_ingot\"}}]}}}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:container~{{items:{{size:{{min:3}}}}}}]")).contains("No items were found"));
    // Two non-empty stacks; exactly one of them is at least five stone.
    let out = srv.cmd(&format!(
        "clear {N} *[minecraft:container~{{items:{{contains:[{{items:\"minecraft:stone\",count:{{min:5}}}}],count:[{{test:{{items:\"minecraft:stone\"}},count:{{min:1,max:1}}}}],size:{{min:2}}}}}}]"
    ));
    assert!(out.contains("Removed 1 item(s)"), "{out}");
}

#[test]
fn bundle_predicate_matches_contained_items_and_size() {
    let (mut srv, _c) = boot();
    give_one(
        &mut srv,
        "minecraft:bundle[minecraft:bundle_contents=[{id:\"minecraft:stone\",count:3},{id:\"minecraft:dirt\",count:2}]]",
    );
    assert!(srv.cmd(&format!("clear {N} *[minecraft:bundle_contents~{{items:{{size:{{min:3}}}}}}]")).contains("No items were found"));
    assert!(srv.cmd(&format!("clear {N} *[minecraft:bundle_contents~{{items:{{contains:[{{items:\"minecraft:gold_ingot\"}}]}}}}]")).contains("No items were found"));
    let out = srv.cmd(&format!(
        "clear {N} *[minecraft:bundle_contents~{{items:{{contains:[{{items:\"minecraft:dirt\"}}],count:[{{test:{{items:\"minecraft:stone\"}},count:{{min:1}}}}],size:{{max:2}}}}}}]"
    ));
    assert!(out.contains("Removed 1 item(s)"), "{out}");
}

#[test]
fn malformed_collection_values_are_reported_and_remove_nothing() {
    let (mut srv, _c) = boot();
    give_one(&mut srv, "minecraft:firework_rocket[minecraft:fireworks={flight_duration:1,explosions:[]}]");
    let out = srv.cmd(&format!("clear {N} *[minecraft:fireworks~{{explosions:5}}]"));
    assert!(out.contains("Malformed 'minecraft:fireworks' predicate"), "{out}");
    let out = srv.cmd(&format!("clear {N} *[minecraft:container~{{items:{{contains:5}}}}]"));
    assert!(out.contains("Malformed 'minecraft:container' predicate"), "{out}");
    assert!(srv.cmd(&format!("clear {N}")).contains("Removed 1 item(s)"));
}
