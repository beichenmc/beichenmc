//! `/execute` forks the command source per entity: `as`, `at`, `positioned as`, `rotated as` and `facing entity`
//! each run once per source of the chain so far, and a later selector (`@s`, `distance`, relative coordinates)
//! resolves against THAT branch's source (`ContextChain.executeAll`, `brigadier/context/ContextChain`;
//! `ExecuteCommand` build every new source from `c.getSource()`).
//!
//! The port resolved every stage's selector once, against the dispatching source, so from the console
//! `execute as @e[tag=x] at @s run …` found no `@s` and ran nothing. `as` is `withEntity(entity)` and nothing
//! else; `at` is `withLevel`/`withPosition`/`withRotation` and leaves the executing entity alone
//! (`ExecuteCommand`); `positioned as` and `rotated as` change the position or the
//! rotation only.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_ui as up;

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    // Two `x` stands, each with a `y` stand three blocks above it. No tick runs, so none of them falls.
    for (name, tag, x, y, z) in [
        ("Ann", "x", 5.5, 205.0, 5.5),
        ("Ben", "x", -5.5, 205.0, -5.5),
        ("Ann-up", "y", 5.5, 208.0, 5.5),
        ("Ben-up", "y", -5.5, 208.0, -5.5),
    ] {
        let out = srv.cmd(&format!(
            "summon minecraft:armor_stand {x} {y} {z} {{Tags:[\"{tag}\"],NoGravity:1b,CustomName:\"{name}\"}}"
        ));
        assert!(out.starts_with("Summoned"), "{out}");
    }
    srv
}

fn block(srv: &TestServer, x: i32, y: i32, z: i32) -> &'static str {
    srv.block_name(BlockPos::new(x, y, z))
}

/// The most common datapack idiom: `@s` after `as` is the branch's entity, so the block lands above each one.
#[test]
fn as_then_at_self_runs_once_per_entity_from_the_console() {
    let mut srv = boot();
    srv.cmd("execute as @e[tag=x] at @s run setblock ~ ~1 ~ minecraft:gold_block");
    assert_eq!(block(&srv, 5, 206, 5), "minecraft:gold_block", "above Ann");
    assert_eq!(block(&srv, -6, 206, -6), "minecraft:gold_block", "above Ben");
}

/// `as` makes the entity the sender (`withEntity`, `NamesProvider.FOR_ENTITY`, `CommandSourceStack`):
/// each branch's `say` is `[<its entity's name>] hi`, and a plain `at` keeps the console's name.
#[test]
fn as_makes_the_entity_the_sender() {
    let mut srv = boot();
    let mut watcher = FakeClient::connect(&mut srv, "Watcher");
    srv.cmd("execute as @e[tag=x] run say hi");
    srv.cmd("execute at @e[tag=x] run say there");
    watcher.sync(&mut srv, 4);
    let lines: Vec<String> = watcher.all::<up::SystemChat>().iter().map(|l| l.content.to_plain()).collect();
    for want in ["[Ann] hi", "[Ben] hi", "[testkit] there"] {
        assert!(lines.iter().any(|l| l == want), "missing {want:?} in {lines:?}");
    }
    assert_eq!(lines.iter().filter(|l| l.ends_with("there")).count(), 2, "{lines:?}");
}

/// `at` changes position, rotation and level only: the console stays the executor, so `@s` is nobody and
/// nothing is tagged, while the position still follows the entity.
#[test]
fn at_keeps_the_console_as_the_executor() {
    let mut srv = boot();
    srv.cmd("execute at @e[tag=x] run setblock ~ ~1 ~ minecraft:gold_block");
    assert_eq!(block(&srv, 5, 206, 5), "minecraft:gold_block", "the position followed Ann");
    assert_eq!(block(&srv, -6, 206, -6), "minecraft:gold_block", "the position followed Ben");
    srv.cmd("execute at @e[tag=x] run tag @s add seen");
    assert_eq!(srv.cmd("execute if entity @e[tag=seen]"), "Test failed", "`at` must not make the stand the executor");
}

/// A later selector resolves against its own branch: `distance=..5` is measured from each `at @s` position, so
/// every `x` stand finds the `y` stand above IT (a selector resolved once from the console would measure from the
/// spawn point and match neither).
#[test]
fn nested_as_at_positioned_as_resolve_per_branch() {
    let mut srv = boot();
    srv.cmd("execute as @e[tag=x] at @s positioned as @e[tag=y,distance=..5,limit=1] run setblock ~ ~ ~ minecraft:gold_block");
    assert_eq!(block(&srv, 5, 208, 5), "minecraft:gold_block", "Ann found Ann-up");
    assert_eq!(block(&srv, -6, 208, -6), "minecraft:gold_block", "Ben found Ben-up");
    // `positioned as` leaves the executing entity alone: the `as` entity is still `@s` in the tail.
    srv.cmd("execute as @e[tag=x] at @s positioned as @e[tag=y,distance=..5,limit=1] run tag @s add hit");
    assert_eq!(srv.cmd("execute if entity @e[tag=x,tag=hit]"), "Test passed. Count: 2", "the `x` stands ran the tail");
    assert_eq!(srv.cmd("execute if entity @e[tag=y,tag=hit]"), "Test failed", "`positioned as` did not swap the executor");
}

/// `rotated as` and `facing entity` per branch, with the `as` entity kept as the executor.
#[test]
fn rotated_as_and_facing_entity_resolve_per_branch() {
    let mut srv = boot();
    srv.cmd("execute as @e[tag=x] at @s rotated as @e[tag=y,distance=..5,limit=1] run tag @s add rot");
    assert_eq!(srv.cmd("execute if entity @e[tag=x,tag=rot]"), "Test passed. Count: 2");
    assert_eq!(srv.cmd("execute if entity @e[tag=y,tag=rot]"), "Test failed");
    srv.cmd("execute as @e[tag=x] at @s facing entity @e[tag=y,distance=..5,limit=1] feet run tag @s add face");
    assert_eq!(srv.cmd("execute if entity @e[tag=x,tag=face]"), "Test passed. Count: 2");
    assert_eq!(srv.cmd("execute if entity @e[tag=y,tag=face]"), "Test failed");
}

fn plain_chat(c: &FakeClient) -> Vec<String> {
    c.all::<up::SystemChat>().iter().map(|l| l.content.to_plain()).collect()
}

/// Round 3: `store` is planned per source (`wrapStores`' redirect modifier, `ExecuteCommand`), so after
/// a fork `store result score @s n` writes each branch's own result to that branch's own entity, not the last one.
#[test]
fn store_after_a_fork_writes_each_branchs_own_result() {
    let mut srv = boot();
    srv.cmd("summon minecraft:armor_stand 0.5 205 9.5 {Tags:[\"x\"],NoGravity:1b,CustomName:\"Cyd\"}");
    srv.cmd("scoreboard objectives add idx dummy");
    srv.cmd("scoreboard objectives add n dummy");
    for (name, v) in [("Ann", 1), ("Ben", 2), ("Cyd", 3)] {
        srv.cmd(&format!("scoreboard players set @e[name={name}] idx {v}"));
    }
    srv.cmd("execute as @e[tag=x] at @s store result score @s n run scoreboard players get @s idx");
    for (name, v) in [("Ann", 1), ("Ben", 2), ("Cyd", 3)] {
        assert_eq!(srv.cmd(&format!("execute if score @e[name={name},limit=1] n matches {v}")), "Test passed", "{name} stores {v}");
    }
}

/// A nested `execute … run execute …` starts from the outer branch's source: the inner selector measures from the
/// outer `at` position and `~ ~ ~` is that position, on the feet of the entity (`Entity.position()`), not its
/// physics centre.
#[test]
fn a_nested_execute_inherits_the_outer_branch_source() {
    let mut srv = boot();
    srv.cmd("execute at @e[tag=x] run execute as @e[tag=y,distance=..5,limit=1] run setblock ~ ~ ~ minecraft:gold_block");
    assert_eq!(block(&srv, 5, 205, 5), "minecraft:gold_block", "at Ann");
    assert_eq!(block(&srv, -6, 205, -6), "minecraft:gold_block", "at Ben");
}

/// `at` takes the entity's feet: a stand with feet at y = 205.5 has its physics centre near 206.5, and `~ ~ ~`
/// must floor the feet to block y 205.
#[test]
fn at_uses_the_entitys_feet_not_its_physics_centre() {
    let mut srv = boot();
    srv.cmd("summon minecraft:armor_stand 12.5 205.5 12.5 {Tags:[\"f\"],NoGravity:1b}");
    srv.cmd("execute at @e[tag=f] run setblock ~ ~ ~ minecraft:gold_block");
    assert_eq!(block(&srv, 12, 205, 12), "minecraft:gold_block");
    assert_eq!(block(&srv, 12, 206, 12), "minecraft:air");
}

/// `BuildContexts` adds each source's new sources to the stage total and refuses the stage that reaches the limit
/// (`tasks/BuildContexts`): with a limit of 3, `as @e[tag=x] at @s` (2 sources) then `at` of the one `y`
/// stand near each source (2 in all) runs, while `at @e[tag=y]` (2 per source, 4 in all) is dropped silently.
#[test]
fn the_fork_limit_accumulates_per_source() {
    let mut srv = boot();
    srv.cmd("gamerule max_command_forks 3");
    srv.cmd("execute as @e[tag=x] at @s at @e[tag=y,distance=..5] run setblock ~ ~ ~ minecraft:gold_block");
    assert_eq!(block(&srv, 5, 208, 5), "minecraft:gold_block", "2 sources in all fit under 3");
    assert_eq!(block(&srv, -6, 208, -6), "minecraft:gold_block");
    srv.cmd("execute as @e[tag=x] at @s at @e[tag=y] run setblock ~ ~1 ~ minecraft:diamond_block");
    assert_eq!(block(&srv, 5, 209, 5), "minecraft:air", "4 sources in all reach the limit: nothing runs");
    assert_eq!(block(&srv, -6, 209, -6), "minecraft:air");
}

/// `align` floors the position once, when it runs (`ExecuteCommand`): a later `positioned ~0.5 ~ ~0.5`
/// keeps its half block instead of being floored again on every read.
#[test]
fn align_floors_once_and_a_later_positioned_keeps_its_offset() {
    let mut srv = boot();
    srv.cmd("execute positioned 10.3 205 10.7 align xz positioned ~0.5 ~ ~0.5 run summon minecraft:armor_stand ~ ~ ~ {Tags:[\"al\"],NoGravity:1b}");
    let x = srv.cmd("data get entity @e[tag=al,limit=1] Pos[0]");
    let z = srv.cmd("data get entity @e[tag=al,limit=1] Pos[2]");
    assert!(x.contains("10.5d") && z.contains("10.5d"), "{x} / {z}");
}

/// `in` scales the position held at that moment (`CommandSourceStack.withLevel`) and nothing after it:
/// `positioned 800 100 800` after `in the_nether` is the nether block (800, 100, 800), not (100, 100, 100); a
/// position held before `in` is scaled once.
#[test]
fn in_scales_only_the_position_held_when_it_runs() {
    let mut srv = boot();
    srv.cmd("execute in minecraft:the_nether run forceload add 800 800");
    let out = srv.cmd("execute in minecraft:the_nether positioned 800 100 800 run setblock ~ ~ ~ minecraft:gold_block");
    assert!(out.starts_with("Changed the block"), "{out}");
    srv.cmd("execute in minecraft:the_nether run forceload add 100 100");
    let out = srv.cmd("execute positioned 800 100 800 in minecraft:the_nether run setblock ~ ~ ~ minecraft:gold_block");
    assert!(out.starts_with("Changed the block"), "overworld (800, 100, 800) is nether (100, 100, 100): {out}");
}

fn boot_with_player() -> (TestServer, FakeClient) {
    let mut srv = boot();
    srv.cmd("op Alex");
    let mut alex = FakeClient::connect(&mut srv, "Alex");
    srv.tp("Alex", 0.5, 201.0, 0.5);
    alex.sync(&mut srv, 4);
    (srv, alex)
}

/// `anchored eyes` raises the point `^` coordinates start from by the executing entity's eye height
/// (`LocalCoordinates.getPosition` applies `source.getAnchor()`), 1.62 for a standing player; `positioned <pos>`
/// resets the anchor to feet (`withPosition(...).withAnchor(FEET)`, `ExecuteCommand`).
#[test]
fn eyes_anchor_raises_local_coordinates_and_positioned_resets_it() {
    let (mut srv, _alex) = boot_with_player();
    srv.cmd("execute as Alex at @s anchored eyes run setblock ^ ^ ^ minecraft:gold_block");
    assert_eq!(block(&srv, 0, 202, 0), "minecraft:gold_block", "feet 201 + eye 1.62 floors to 202");
    srv.cmd("execute as Alex at @s anchored eyes positioned ~ ~ ~ run setblock ^ ^ ^ minecraft:diamond_block");
    assert_eq!(block(&srv, 0, 201, 0), "minecraft:diamond_block", "positioned reset the anchor to the feet");
}

/// The eye height is the entity's own: a cow's is 1.3, not a player's 1.62 (`Entity.getEyeHeight`).
#[test]
fn eyes_anchor_uses_the_entitys_own_eye_height() {
    let mut srv = boot();
    srv.cmd("summon minecraft:cow 12.5 205.5 12.5 {Tags:[\"cow\"],NoAI:1b,NoGravity:1b}");
    let out = srv.cmd("execute as @e[tag=cow] at @s anchored eyes run setblock ^ ^ ^ minecraft:gold_block");
    let column: Vec<&str> = (204..=208).map(|y| block(&srv, 12, y, 12)).collect();
    assert_eq!(block(&srv, 12, 206, 12), "minecraft:gold_block", "205.5 + 1.3 floors to 206: {out} {column:?}");
    assert_eq!(block(&srv, 12, 207, 12), "minecraft:air", "a player's 1.62 would reach 207");
}

/// `RandomCommand`, `CommandSourceStack.broadcastToAdmins` and `BanPlayerCommands`
/// name the source by its display name, which `as <entity>` makes the entity's.
#[test]
fn display_name_users_name_the_as_entity() {
    let mut srv = boot();
    let mut watcher = FakeClient::connect(&mut srv, "Watcher");
    let eid = srv.eid("Watcher");
    srv.server.players.players.get_mut(&eid).unwrap().op_level = 4;
    let mut bad = FakeClient::connect(&mut srv, "BadGuy");
    bad.sync(&mut srv, 2);
    let outs = [
        srv.cmd("execute as @e[name=Ann] run random roll 1..6"),
        srv.cmd("execute as @e[name=Ann] run time set 1000"),
        srv.cmd("execute as @e[name=Ann] run ban BadGuy griefing"),
    ];
    watcher.sync(&mut srv, 4);
    let lines = plain_chat(&watcher);
    assert!(lines.iter().any(|l| l.contains("Ann rolled")), "{lines:?} {outs:?}");
    assert!(lines.iter().any(|l| l.contains("Ann") && l.contains("1000")), "admin copy: {lines:?} {outs:?}");
    let list = srv.cmd("banlist players");
    assert!(list.contains("BadGuy was banned by Ann"), "{list}");
}

fn score_of(srv: &TestServer, holder: &str, objective: &str) -> Option<i32> {
    srv.server.players.scoreboard.score(holder, objective).map(|s| s.value)
}

/// Round 4: a store whose sink cannot be planned from one source drops only that source once the chain has forked
/// (`BuildContexts`: `source.handleError(e, forkedMode, …); if (!forkedMode) return;`). Bob has no `mark`
/// within 3 blocks, so his branch is dropped and Alex's still runs.
#[test]
fn a_store_that_cannot_plan_drops_only_its_own_fork_branch() {
    let (mut srv, _alex) = boot_with_player();
    let _bob = FakeClient::connect(&mut srv, "Bob");
    srv.tp("Bob", 8.5, 201.0, 0.5);
    srv.cmd("summon minecraft:armor_stand 0.5 201 1.5 {Tags:[\"mark\"],NoGravity:1b}");
    srv.cmd("scoreboard objectives add fk dummy");
    srv.cmd("execute as @a at @s store result entity @e[tag=mark,distance=..3,limit=1] data int 1 run scoreboard players add @s fk 1");
    assert_eq!(score_of(&srv, "Alex", "fk"), Some(1), "Alex's branch plans and runs");
    assert_eq!(score_of(&srv, "Bob", "fk"), None, "Bob's branch has no marker and is dropped");
    // Not forked: the same unplannable sink is the command's error.
    let out = srv.cmd("execute store result entity @e[tag=nothing,limit=1] data int 1 run say hi");
    assert!(!out.is_empty() && !out.contains("hi"), "{out}");
}

fn cows(srv: &mut TestServer) {
    srv.cmd("summon minecraft:cow 12.5 205.5 12.5 {Tags:[\"cow\"],NoAI:1b,NoGravity:1b,CustomName:\"CowA\"}");
    srv.cmd("summon minecraft:cow 13.5 205.5 12.5 {Tags:[\"cow\"],NoAI:1b,NoGravity:1b,CustomName:\"CowB\"}");
    srv.cmd("scoreboard objectives add k dummy");
    srv.cmd("scoreboard objectives add c dummy");
    srv.cmd("scoreboard players set @e[name=CowA] k 10");
    srv.cmd("scoreboard players set @e[name=CowB] k 20");
}

/// `execute store … run execute … run X` is one flat chain (`run` redirects to the root): the outer callback stays on
/// every derived source and is called with each final command's own result (`withCallback(cb, chain)`,
/// `ExecuteCommand`), so the last cow's new `k` is what lands, not the branch count.
#[test]
fn a_nested_execute_keeps_the_outer_store_callback() {
    let mut srv = boot();
    cows(&mut srv);
    srv.cmd("execute store result score #n c run execute as @e[tag=cow] run scoreboard players add @s k 1");
    assert_eq!(score_of(&srv, "#n", "c"), Some(21), "the last cow's new k, not the 2 branches");
    // A failing final command reports `onFailure`: success 0, whatever the fork swallowed.
    srv.cmd("scoreboard players set #n c 5");
    srv.cmd("execute store success score #n c run execute as @e[tag=cow] run scoreboard players get Nobody k");
    assert_eq!(score_of(&srv, "#n", "c"), Some(0), "every nested branch failed");
}

/// Chained callbacks run outer first, then inner (`CommandResultCallback.chain`): the inner `store success`
/// writes last and wins.
#[test]
fn nested_stores_chain_outer_then_inner() {
    let mut srv = boot();
    srv.cmd("scoreboard objectives add n dummy");
    srv.cmd("execute store result score #a n run execute store success score #a n run scoreboard players set #z n 7");
    assert_eq!(score_of(&srv, "#a", "n"), Some(1), "the inner success store runs after the outer result store");
}

/// `TeleportCommand.teleportToEntity` moves the victims to `destination.getX()/getY()/getZ()`, the feet (a cow's
/// store position is its physics centre, 0.7 higher).
#[test]
fn tp_to_an_entity_goes_to_its_feet() {
    let (mut srv, _alex) = boot_with_player();
    srv.cmd("summon minecraft:cow 12.5 205.5 12.5 {Tags:[\"cow\"],NoAI:1b,NoGravity:1b}");
    srv.cmd("tp Alex @e[tag=cow,limit=1]");
    let eid = srv.eid("Alex");
    let p = &srv.server.players.players[&eid];
    assert!((p.pos.y - 205.5).abs() < 1e-6, "feet y 205.5, got {}", p.pos.y);
}

/// `Entity.lookAt` anchors the victim at `position() + getEyeHeight()` (`EntityAnchorArgument`): a
/// sneaking player's eye is 1.27 above his feet, so facing a point at that height is a level look.
#[test]
fn tp_facing_uses_the_victims_pose_eye_height() {
    let (mut srv, _alex) = boot_with_player();
    let eid = srv.eid("Alex");
    srv.server.players.players.get_mut(&eid).unwrap().pose = beichen_player::pose::CROUCHING;
    srv.cmd("execute anchored eyes run tp Alex 0.5 201 0.5 facing 10.5 202.27 0.5");
    let p = &srv.server.players.players[&eid];
    assert!(p.x_rot.abs() < 0.01, "level look from the 1.27 sneaking eye, got pitch {}", p.x_rot);
}

/// `^` block positions start at the feet anchor by default (`LocalCoordinates.getPosition`).
#[test]
fn local_block_positions_start_at_the_feet_by_default() {
    let (mut srv, _alex) = boot_with_player();
    srv.cmd("execute as Alex at @s run setblock ^ ^2 ^ minecraft:emerald_block");
    assert_eq!(block(&srv, 0, 203, 0), "minecraft:emerald_block", "feet 201 + 2 up");
}

/// The anchor is part of the source a function body runs under (`CommandSourceStack.anchor`): inside the function
/// `^` starts at the eyes for `execute anchored eyes run function …`.
#[test]
fn a_function_body_keeps_the_eyes_anchor() {
    let (mut srv, _alex) = boot_with_player();
    let root = srv.server.core.config.world_dir.join("datapacks/anchorpack");
    std::fs::create_dir_all(root.join("data/test/function")).unwrap();
    std::fs::write(
        root.join("pack.mcmeta"),
        r#"{"pack":{"min_format":1,"max_format":200,"description":"anchor"}}"#,
    )
    .unwrap();
    std::fs::write(root.join("data/test/function/eyes.mcfunction"), "setblock ^ ^ ^ minecraft:gold_block\n").unwrap();
    srv.cmd("reload");
    srv.cmd("execute as Alex at @s anchored eyes run function test:eyes");
    assert_eq!(block(&srv, 0, 202, 0), "minecraft:gold_block", "eye 1.62 above the feet at 201");
}

/// Round 5: a terminal `if` is an `.executes` command run through `ContextChain.runExecutable`, which reports
/// `onCommandComplete` before it swallows a forked failure (`BuildContexts`), so every branch writes its
/// `(pass, value)`: a failing branch stores 0, it does not keep its old score.
#[test]
fn a_forked_terminal_condition_stores_zero_for_a_failing_branch() {
    let (mut srv, _alex) = boot_with_player();
    let _bob = FakeClient::connect(&mut srv, "Bob");
    srv.cmd("scoreboard objectives add has dummy");
    srv.cmd("scoreboard objectives add cnt dummy");
    srv.cmd("tag Alex add t");
    for who in ["Alex", "Bob"] {
        srv.cmd(&format!("scoreboard players set {who} has 7"));
        srv.cmd(&format!("scoreboard players set {who} cnt 7"));
    }
    srv.cmd("execute as @a store success score @s has if entity @s[tag=t]");
    srv.cmd("execute as @a store result score @s cnt if entity @s[tag=t]");
    assert_eq!(score_of(&srv, "Alex", "has"), Some(1));
    assert_eq!(score_of(&srv, "Bob", "has"), Some(0), "the failing branch stores success 0");
    assert_eq!(score_of(&srv, "Alex", "cnt"), Some(1), "the count of the passing branch");
    assert_eq!(score_of(&srv, "Bob", "cnt"), Some(0), "and 0 for the failing one");
}

/// A nested fork that leaves no source runs nothing, so no callback is called: the outer store keeps its value.
#[test]
fn a_zero_branch_nested_fork_leaves_the_outer_store_untouched() {
    let mut srv = boot();
    srv.cmd("scoreboard objectives add c dummy");
    srv.cmd("scoreboard players set #n c 5");
    srv.cmd("execute store result score #n c run execute as @e[tag=nobody] run say hi");
    assert_eq!(score_of(&srv, "#n", "c"), Some(5));
}

/// `if` and `as` are `fork` nodes: forked mode starts before their modifier runs (`BuildContexts`), so an
/// error inside the stage (an unloaded position) drops that source silently; a terminal `if` outside any fork still
/// reports it.
#[test]
fn an_error_inside_a_fork_stage_drops_the_source_silently() {
    let mut srv = boot();
    assert_eq!(srv.cmd("execute if block 99999 0 0 minecraft:stone run say hi"), "");
    assert_eq!(srv.cmd("execute if block 99999 0 0 minecraft:stone"), "That position is not loaded");
}

/// `return run execute …` is one flat chain in return mode: the final command runs for the first source only, with
/// the outer store callback called once (`BuildContexts`, `ReturnCommand`).
#[test]
fn return_run_execute_runs_the_first_source_and_stores_once() {
    let mut srv = boot();
    cows(&mut srv);
    let root = srv.server.core.config.world_dir.join("datapacks/retpack");
    std::fs::create_dir_all(root.join("data/test/function")).unwrap();
    std::fs::write(root.join("pack.mcmeta"), r#"{"pack":{"min_format":1,"max_format":200,"description":"ret"}}"#).unwrap();
    std::fs::write(
        root.join("data/test/function/ret.mcfunction"),
        "execute store result score #r c run return run execute as @e[tag=cow] run scoreboard players add @s k 1\n",
    )
    .unwrap();
    srv.cmd("reload");
    srv.cmd("function test:ret");
    assert_eq!(score_of(&srv, "#r", "c"), Some(11), "the first cow's new k, written once");
    assert_eq!(srv.cmd("scoreboard players get @e[name=CowB,limit=1] k"), "CowB has 20 [k]", "the second source never ran");
}

fn fn_pack(srv: &mut TestServer, files: &[(&str, &str)]) {
    let root = srv.server.core.config.world_dir.join("datapacks/r6pack");
    std::fs::create_dir_all(root.join("data/test/function")).unwrap();
    std::fs::write(root.join("pack.mcmeta"), r#"{"pack":{"min_format":1,"max_format":200,"description":"r6"}}"#).unwrap();
    for (name, body) in files {
        std::fs::write(root.join(format!("data/test/function/{name}.mcfunction")), body).unwrap();
    }
    srv.cmd("reload");
}

/// Round 6: `#tag` block predicates and slot specs are parse-class errors: vanilla fails the WHOLE command at parse
/// (`BlockStateParser.readTag`, `slot.unknown`), so a fork stage must not swallow them and nothing runs.
#[test]
fn parse_class_errors_in_a_condition_fail_the_whole_command() {
    let mut srv = boot();
    srv.cmd("scoreboard objectives add c dummy");
    let out = srv.cmd("execute as @e[tag=x] if block ~ ~ ~ #minecraft:nope run scoreboard players set #ran c 1");
    assert!(out.contains("nope"), "unknown block tag is the command's error: {out:?}");
    let out = srv.cmd("execute as @e[tag=x] if items entity @s weapon.bogus minecraft:stone run scoreboard players set #ran c 1");
    assert!(!out.is_empty(), "a bad slot spec is the command's error");
    let out = srv.cmd("execute as @e[tag=x] if slots entity @s bogus.slot 1.. run scoreboard players set #ran c 1");
    assert!(!out.is_empty(), "a bad slot spec is the command's error: {out:?}");
    assert_eq!(score_of(&srv, "#ran", "c"), None, "nothing ran");
}

/// In return mode the frame's value is the final command's own result (`BuildContexts`), even when the
/// chain forked.
#[test]
fn return_run_execute_hands_back_the_final_result() {
    let mut srv = boot();
    srv.cmd("scoreboard objectives add c dummy");
    srv.cmd("scoreboard players set #x c 1");
    fn_pack(
        &mut srv,
        &[("foo", "return 7\n"), ("caller", "return run execute if score #x c matches 1 run function test:foo\n")],
    );
    srv.cmd("execute store result score #r c run function test:caller");
    assert_eq!(score_of(&srv, "#r", "c"), Some(7), "foo's return value, not the branch count");
}

/// A return frame that ran nothing falls through as a failure (`BuildContexts`, `FallthroughTask`).
#[test]
fn an_empty_return_frame_fails() {
    let mut srv = boot();
    srv.cmd("scoreboard objectives add c dummy");
    fn_pack(&mut srv, &[("empty", "return run execute if entity @e[type=minecraft:pig] run say hi\n")]);
    srv.cmd("scoreboard players set #s c 5");
    srv.cmd("scoreboard players set #r c 5");
    let out = srv.cmd("execute store success score #s c store result score #r c run function test:empty");
    assert_eq!(
        (score_of(&srv, "#s", "c"), score_of(&srv, "#r", "c")),
        (Some(0), Some(0)),
        "the caller's store success and store result see the failure: {out:?}"
    );
}

/// The sources flow through every stage of the flat chain; only the final command is cut to the first source that
/// reaches it: all cows pass the nested `if`, the first runs; with `CowA` filtered out `CowB` is the first.
#[test]
fn return_run_cuts_to_the_first_source_after_the_nested_stages() {
    let mut srv = boot();
    cows(&mut srv);
    fn_pack(
        &mut srv,
        &[
            ("all", "execute as @e[tag=cow] run return run execute if entity @s[tag=cow] run scoreboard players add @s k 1\n"),
            ("b", "execute as @e[tag=cow] run return run execute if entity @s[name=CowB] run scoreboard players add @s k 1\n"),
        ],
    );
    srv.cmd("function test:all");
    assert_eq!(srv.cmd("scoreboard players get @e[name=CowA,limit=1] k"), "CowA has 11 [k]", "the first cow ran");
    assert_eq!(srv.cmd("scoreboard players get @e[name=CowB,limit=1] k"), "CowB has 20 [k]", "only the first cow ran");
    srv.cmd("function test:b");
    assert_eq!(srv.cmd("scoreboard players get @e[name=CowB,limit=1] k"), "CowB has 21 [k]", "CowA is filtered out, CowB is first");
    assert_eq!(srv.cmd("scoreboard players get @e[name=CowA,limit=1] k"), "CowA has 11 [k]");
}

/// `execute if A if B` forks on A and ends on B (`addConditional`: `fork` + `executes`): B's handler is the command.
#[test]
fn two_conditions_without_run_end_on_the_second() {
    let mut srv = boot();
    srv.cmd("scoreboard objectives add c dummy");
    assert_eq!(srv.cmd("execute if entity @e[tag=x] if entity @e[name=Ann]"), "Test passed. Count: 1", "B's count");
    assert_eq!(srv.cmd("execute if entity @e[tag=x] if entity @e[tag=nope]"), "", "B fails inside a fork: silent");
    srv.cmd("scoreboard players set #t c 5");
    srv.cmd("execute store success score #t c if entity @e[tag=x] if entity @e[tag=nope]");
    assert_eq!(score_of(&srv, "#t", "c"), Some(0), "B's failure reaches the store");
}

/// Round 7: a terminal `return run execute if …` runs the condition's `executes` handler as the final command, so the
/// caller gets its count (`BuildContexts`, `ExecuteCommand.addConditional`).
#[test]
fn a_terminal_return_run_if_returns_its_count() {
    let mut srv = boot();
    cows(&mut srv);
    fn_pack(&mut srv, &[("count", "return run execute if entity @e[type=minecraft:cow]\n")]);
    srv.cmd("scoreboard players set #r c 5");
    srv.cmd("execute store result score #r c run function test:count");
    assert_eq!(score_of(&srv, "#r", "c"), Some(2), "the cow count, not a failure");
}

/// `execute if <cond> run return run …` is the usual guard: when the chain empties before the `return run` stage,
/// nothing is queued there and the function keeps running (`ReturnCommand`); when it reaches it, the
/// function returns the final command's value.
#[test]
fn a_return_guard_that_does_not_pass_lets_the_function_continue() {
    let mut srv = boot();
    srv.cmd("scoreboard objectives add c dummy");
    fn_pack(
        &mut srv,
        &[
            ("foo", "return 7\n"),
            ("guard", "execute if score #x c matches 1 run return run function test:foo\nscoreboard players set #after c 1\n"),
        ],
    );
    srv.cmd("scoreboard players set #x c 0");
    srv.cmd("function test:guard");
    assert_eq!(score_of(&srv, "#after", "c"), Some(1), "the guard failed, so the next line ran");
    srv.cmd("scoreboard players set #after c 0");
    srv.cmd("scoreboard players set #x c 1");
    srv.cmd("execute store result score #g c run function test:guard");
    assert_eq!(score_of(&srv, "#g", "c"), Some(7), "the guard passed: foo's value");
    assert_eq!(score_of(&srv, "#after", "c"), Some(0), "and the function stopped");
}

/// A forked return-mode final command that fails still reports `onCommandComplete(false, 0)` before the failure is
/// swallowed (`ContextChain.runExecutable`), so the frame's consumer sees a failure.
#[test]
fn a_failing_forked_return_run_reports_failure() {
    let mut srv = boot();
    cows(&mut srv);
    fn_pack(
        &mut srv,
        &[("failret", "execute if entity @e[type=minecraft:cow] run return run data get storage test:x missing\n")],
    );
    srv.cmd("scoreboard players set #s c 5");
    srv.cmd("scoreboard players set #q c 5");
    srv.cmd("execute store success score #s c store result score #q c run function test:failret");
    assert_eq!((score_of(&srv, "#s", "c"), score_of(&srv, "#q", "c")), (Some(0), Some(0)));
}

/// The parse-class pre-pass covers every condition of the line, nested `run execute …` segments included, before
/// any stage runs: no `summon` of the earlier segment happens.
#[test]
fn the_pre_pass_covers_nested_segments() {
    let mut srv = boot();
    let out = srv.cmd("execute summon minecraft:pig run execute if block ~ ~ ~ #minecraft:nope run say hi");
    assert!(out.contains("nope"), "{out:?}");
    assert_eq!(srv.cmd("execute if entity @e[type=minecraft:pig]"), "Test failed", "no pig was summoned");
}

/// Round 8: the return stage is reached only by the chain whose sources survive up to it. With two nested `execute`
/// levels the outer one passing is not enough: when the inner `if` empties the chain, nothing is queued at
/// `return run` and the function keeps running (`ReturnCommand`).
#[test]
fn a_nested_guard_that_empties_lets_the_function_continue() {
    let mut srv = boot();
    srv.cmd("scoreboard objectives add c dummy");
    fn_pack(
        &mut srv,
        &[(
            "two",
            "execute if score #x c matches 1 run execute if score #y c matches 1 run return run say hi\nscoreboard players set #after c 1\n",
        )],
    );
    srv.cmd("scoreboard players set #x c 1");
    srv.cmd("scoreboard players set #y c 0");
    srv.cmd("function test:two");
    assert_eq!(score_of(&srv, "#after", "c"), Some(1), "the inner guard failed, so the function continued");
    srv.cmd("scoreboard players set #after c 0");
    srv.cmd("scoreboard players set #y c 1");
    srv.cmd("function test:two");
    assert_eq!(score_of(&srv, "#after", "c"), Some(0), "both guards passed: the function returned");
}
