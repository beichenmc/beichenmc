//! `execute if|unless predicate <predicate>` (`ExecuteCommand`, `checkCustomPredicate`): an id in the
//! datapack `predicate` registry or an inline SNBT condition, tested in the command's loot context (ORIGIN = the source
//! position, THIS_ENTITY = the source entity), with the tail-less pass and fail replies of a non-numeric condition.

use std::fs;
use std::path::Path;

use beichen_testkit::TestServer;

fn write_pack(world: &Path, name: &str, files: &[(&str, &str)]) {
    let root = world.join("datapacks").join(name);
    fs::create_dir_all(&root).expect("pack dir");
    fs::write(
        root.join("pack.mcmeta"),
        r#"{"pack":{"min_format":1,"max_format":200,"description":"predicate test"}}"#,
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
        "preds",
        &[
            (
                "data/test/predicate/always.json",
                r#"{"condition":"minecraft:random_chance","chance":1.0}"#,
            ),
            (
                "data/test/predicate/never.json",
                r#"{"condition":"minecraft:random_chance","chance":0.0}"#,
            ),
            (
                "data/test/predicate/is_zombie.json",
                r#"{"condition":"minecraft:entity_properties","entity":"this","predicate":{"minecraft:entity_type":"minecraft:zombie"}}"#,
            ),
        ],
    );
    srv.cmd("reload");
    srv
}

#[test]
fn if_predicate_passes_and_fails_on_the_condition() {
    let mut srv = boot();
    assert_eq!(srv.cmd("execute if predicate test:always"), "Test passed");
    assert_eq!(srv.cmd("execute if predicate test:never"), "Test failed");
}

#[test]
fn unless_predicate_is_the_negation_with_the_same_fail_reply() {
    let mut srv = boot();
    assert_eq!(srv.cmd("execute unless predicate test:never"), "Test passed");
    assert_eq!(srv.cmd("execute unless predicate test:always"), "Test failed");
}

#[test]
fn an_inline_condition_is_tested_as_written() {
    let mut srv = boot();
    assert_eq!(
        srv.cmd(r#"execute if predicate {condition:"minecraft:random_chance",chance:1.0}"#),
        "Test passed"
    );
    assert_eq!(
        srv.cmd(r#"execute if predicate {condition:"minecraft:random_chance",chance:0.0}"#),
        "Test failed"
    );
}

#[test]
fn an_unknown_predicate_names_the_registry_entry() {
    let mut srv = boot();
    // `ResourceOrIdArgument.lootPredicate`: `argument.resource_or_id.no_such_element`.
    assert_eq!(
        srv.cmd("execute if predicate test:missing"),
        "Can't find element 'test:missing' in registry 'minecraft:predicate'...st:missing<--[HERE]"
    );
}

#[test]
fn the_this_entity_of_the_command_is_the_as_entity() {
    let mut srv = boot();
    assert!(srv.cmd("summon minecraft:zombie 0 80 0 {NoAI:1b,PersistenceRequired:1b}").contains("Summoned"));
    // THIS_ENTITY is the `as` entity: a zombie satisfies is_zombie.
    assert_eq!(
        srv.cmd("execute as @e[type=minecraft:zombie,limit=1] if predicate test:is_zombie"),
        "Test passed"
    );
    // Without an entity (the console), THIS_ENTITY is absent and the entity test is false.
    assert_eq!(srv.cmd("execute if predicate test:is_zombie"), "Test failed");
}

#[test]
fn the_run_tail_runs_only_when_the_condition_holds() {
    let mut srv = boot();
    srv.cmd("execute if predicate test:always run scoreboard objectives add hit dummy");
    assert!(srv.server.players.scoreboard.objective("hit").is_some());
    srv.cmd("execute unless predicate test:always run scoreboard objectives add miss dummy");
    assert!(srv.server.players.scoreboard.objective("miss").is_none());
}
