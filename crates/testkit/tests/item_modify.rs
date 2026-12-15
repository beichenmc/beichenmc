//! `/item modify block|entity` and the `from … <modifier>` tails (`ItemCommands`,
//! 424-477), with the datapack `item_modifier` registry (`data/<ns>/item_modifier/*.json`) read as
//! loot functions (`ItemCommands.applyModifier`, ItemCommands).

use std::fs;
use std::path::Path;

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "ClearCmd";

/// Write a `<world>/datapacks/<name>` pack: a `pack.mcmeta` plus `files` (path relative to the
/// pack root, contents).
fn write_pack(world: &Path, name: &str, files: &[(&str, &str)]) {
    let root = world.join("datapacks").join(name);
    fs::create_dir_all(&root).expect("pack dir");
    fs::write(
        root.join("pack.mcmeta"),
        r#"{"pack":{"min_format":1,"max_format":200,"description":"item modify test"}}"#,
    )
    .expect("pack.mcmeta");
    for (rel, body) in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().expect("file parent")).expect("file dirs");
        fs::write(path, body).expect("modifier file");
    }
}

/// A server with the test modifiers installed, a player connected on the platform.
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "modifiers",
        &[
            ("data/test/item_modifier/five.json", r#"{"function":"minecraft:set_count","count":5}"#),
            ("data/test/item_modifier/add2.json", r#"{"function":"minecraft:set_count","count":2,"add":true}"#),
            ("data/test/item_modifier/big.json", r#"{"function":"minecraft:set_count","count":100}"#),
            // Not a loot function: the registry logs it and leaves it out.
            ("data/test/item_modifier/unported.json", r#"{"function":"minecraft:not_a_loot_function"}"#),
            ("data/test/item_modifier/ref.json", r#"{"function":"minecraft:reference","name":"test:five"}"#),
        ],
    );
    srv.cmd("reload");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

#[test]
fn modify_entity_applies_the_datapack_modifier_to_the_slot() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("item replace entity {N} hotbar.0 with minecraft:stone 3"));
    let out = srv.cmd(&format!("item modify entity {N} hotbar.0 test:five"));
    assert!(!out.contains("Can't find"), "{out}");
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.0 minecraft:stone"));
    assert!(out.contains("Test passed. Count: 5"), "{out}");
}

#[test]
fn modify_clamps_the_result_to_the_items_max_stack_size() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("item replace entity {N} hotbar.0 with minecraft:stone 3"));
    srv.cmd(&format!("item modify entity {N} hotbar.0 test:big"));
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.0 minecraft:stone"));
    assert!(out.contains("Test passed. Count: 64"), "{out}");
}

#[test]
fn modify_reference_runs_the_named_datapack_modifier() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("item replace entity {N} hotbar.0 with minecraft:stone 3"));
    let out = srv.cmd(&format!("item modify entity {N} hotbar.0 test:ref"));
    assert!(!out.contains("Can't find"), "{out}");
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.0 minecraft:stone"));
    assert!(out.contains("Test passed. Count: 5"), "{out}");
}

#[test]
fn modify_with_an_unknown_modifier_names_the_registry_entry() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("item replace entity {N} hotbar.0 with minecraft:stone 3"));
    let out = srv.cmd(&format!("item modify entity {N} hotbar.0 test:nope"));
    assert!(out.contains("Can't find element 'test:nope' in registry 'minecraft:item_modifier'"), "{out}");
    // An unknown function id was left out of the registry too.
    let out = srv.cmd(&format!("item modify entity {N} hotbar.0 test:unported"));
    assert!(out.contains("Can't find element 'test:unported'"), "{out}");
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.0 minecraft:stone"));
    assert!(out.contains("Test passed. Count: 3"), "{out}");
}

#[test]
fn modify_block_changes_a_container_slot() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 2 201 2 minecraft:chest");
    srv.cmd("item replace block 2 201 2 container.0 with minecraft:stone 4");
    let out = srv.cmd("item modify block 2 201 2 container.0 test:five");
    assert!(!out.contains("Can't find"), "{out}");
    let out = srv.cmd("execute if items block 2 201 2 container.* minecraft:stone");
    assert!(out.contains("Test passed. Count: 5"), "{out}");
}

#[test]
fn from_entity_tail_copies_the_source_slot_through_the_modifier() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("item replace entity {N} hotbar.0 with minecraft:stone 3"));
    let out = srv.cmd(&format!("item replace entity {N} hotbar.1 from entity {N} hotbar.0 test:add2"));
    assert!(!out.contains("Can't find"), "{out}");
    // The copy is 3 + 2; the source stays as it was.
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.1 minecraft:stone"));
    assert!(out.contains("Test passed. Count: 5"), "{out}");
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.0 minecraft:stone"));
    assert!(out.contains("Test passed. Count: 3"), "{out}");
}

#[test]
fn from_block_tail_copies_the_container_slot_through_the_modifier() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 2 201 2 minecraft:chest");
    srv.cmd("item replace block 2 201 2 container.0 with minecraft:stone 4");
    let out = srv.cmd(&format!("item replace entity {N} hotbar.2 from block 2 201 2 container.0 test:five"));
    assert!(!out.contains("Can't find"), "{out}");
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.2 minecraft:stone"));
    assert!(out.contains("Test passed. Count: 5"), "{out}");
}

/// `ResourceOrIdArgument.createGrammar` (ResourceOrIdArgument) takes an inline SNBT
/// value as well as an id, and `ItemCommands.applyModifier` runs the decoded function: the inline
/// form reaches the same result as the datapack modifier it mirrors.
#[test]
fn modify_accepts_the_inline_snbt_modifier_form() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("item replace entity {N} hotbar.0 with minecraft:stone 3"));
    let out = srv.cmd(&format!(
        "item modify entity {N} hotbar.0 {{type:\"minecraft:set_count\",count:7}}"
    ));
    assert!(!out.contains("Failed to parse"), "{out}");
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.0 minecraft:stone"));
    assert!(out.contains("Test passed. Count: 7"), "{out}");
}

/// The inline block may hold spaces (`{type: "minecraft:set_count", count: 2}` is one
/// argument), which the argument's token span has to keep together.
#[test]
fn inline_modifier_keeps_a_spaced_snbt_block_one_argument() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("item replace entity {N} hotbar.0 with minecraft:stone 3"));
    let out = srv.cmd(&format!(
        "item modify entity {N} hotbar.0 {{type: \"minecraft:set_count\", count: 2}}"
    ));
    assert!(!out.contains("Failed to parse"), "{out}");
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.0 minecraft:stone"));
    assert!(out.contains("Test passed. Count: 2"), "{out}");
}

/// A well-formed SNBT compound that is not a loot function, and an SNBT value that is not a
/// compound, fail with `argument.resource_or_id.failed_to_parse` (ResourceOrIdArgument),
/// not "no such element": the text never resolved as an id. (A bare word like `5` *does* resolve as
/// an id — `Identifier.readNonEmpty` allows digits, ResourceOrIdArgument.)
#[test]
fn inline_modifier_rejects_a_bad_function_with_the_parse_error() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("item replace entity {N} hotbar.0 with minecraft:stone 3"));
    let out = srv.cmd(&format!("item modify entity {N} hotbar.0 {{count:5}}"));
    assert!(out.contains("Failed to parse structure"), "{out}");
    let out = srv.cmd(&format!("item modify entity {N} hotbar.0 [1,2]"));
    assert!(out.contains("Failed to parse structure"), "{out}");
    for modifier in [r#"{function:"minecraft:set_count",count:7}"#, r#"[{function:"minecraft:set_count",count:7}]"#] {
        let out = srv.cmd(&format!("item modify entity {N} hotbar.0 {modifier}"));
        assert!(out.contains("Failed to parse structure"), "{out}");
    }
    // A malformed inline sequence must not change the slot either.
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.0 minecraft:stone"));
    assert!(out.contains("Test passed. Count: 3"), "{out}");
}

/// `LootItemFunctions.DIRECT_CODEC` = `either(TYPED, SequenceFunction.INLINE_CODEC)` (26.3): an SNBT list of typed
/// functions is one sequence, with no condition (`SequenceFunction`), and runs in order, so the last
/// `set_count` is the result.
#[test]
fn inline_modifier_list_is_a_sequence_applied_in_order() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("item replace entity {N} hotbar.0 with minecraft:stone 3"));
    let out = srv.cmd(&format!(
        "item modify entity {N} hotbar.0 [{{type:\"minecraft:set_count\",count:4}},{{type:\"minecraft:set_count\",count:6}}]"
    ));
    assert!(!out.contains("Failed to parse"), "{out}");
    let out = srv.cmd(&format!("execute if items entity {N} hotbar.0 minecraft:stone"));
    assert!(out.contains("Test passed. Count: 6"), "{out}");
}
