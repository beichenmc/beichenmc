//! `/execute as|at|positioned as|rotated as|facing entity` fork the chain: one
//! branch per matched entity (`ExecuteCommand`,
//! ), every branch runs the `run` tail, a `store` sink is
//! written by every branch (`CommandResultCallback.onResult`,
//! `CommandResultCallback`), and the command's result is the branch
//! count when the chain forked (`ContextChain.executeAll` →
//! `runExecutable(..., forked)`, `brigadier/context/ContextChain`,
//! ).
//!
//! The port used to resolve `as`/`at` to the first match only, so a second
//! player (or mob) never ran the tail and `execute store result` saw one write
//! instead of one per branch.

use beichen_player::entity::store::EntityKind;
use beichen_testkit::{FakeClient, TestServer};

const ALEX: &str = "FkAlex";
const BOB: &str = "FkBob";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd(&format!("op {ALEX}"));
    let mut alex = FakeClient::connect(&mut srv, ALEX);
    let bob = FakeClient::connect(&mut srv, BOB);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    srv.tp(BOB, 4.5, 201.0, 0.5);
    alex.sync(&mut srv, 4);
    srv.cmd("scoreboard objectives add fk dummy");
    (srv, alex, bob)
}

fn score(srv: &TestServer, holder: &str) -> Option<i32> {
    srv.server.players.scoreboard.score(holder, "fk").map(|s| s.value)
}

/// `as @a` runs the tail once per player, so `@s` names each of them in turn.
#[test]
fn as_at_a_runs_the_tail_once_per_matching_entity() {
    let (mut srv, _alex, _bob) = boot();
    srv.cmd("execute as @a run scoreboard players add @s fk 1");
    assert_eq!(
        score(&srv, ALEX),
        Some(1),
        "@a must run the tail for both players"
    );
    assert_eq!(
        score(&srv, BOB),
        Some(1),
        "@a must run the tail for both players"
    );
}

/// `store` is a source callback, so every forked branch feeds it its own
/// command result (`ExecutionCommandSource.resultConsumer` in
/// `ContextChain.runExecutable`); the 1-per-fork count is only the chain's
/// return value (`tasks/ExecuteCommand`, `BuildContexts`).
#[test]
fn a_forked_store_sees_each_branchs_own_result() {
    let (mut srv, _alex, _bob) = boot();
    // Each branch's `add @s fk 5` returns that player's new score, 5; the
    // branch count (2) never reaches the store.
    srv.cmd("execute as @a store result score Tally fk run scoreboard players add @s fk 5");
    assert_eq!(
        score(&srv, "Tally"),
        Some(5),
        "store sees the branch's own result, not the branch count"
    );
}

/// `at @a` forks over positions: the tail runs once per player, each at that
/// player's feet (`ExecuteCommand`, `withPosition` + `withRotation`).
#[test]
fn at_forks_the_tail_to_each_position() {
    let (mut srv, _alex, _bob) = boot();
    srv.cmd("execute at @a run summon minecraft:armor_stand ~ ~ ~");
    let stands = srv
        .server
        .worlds.levels
        .iter()
        .flat_map(|l| l.entities.iter())
        .filter(|e| e.kind == EntityKind::ArmorStand && !e.removed)
        .count();
    assert_eq!(
        stands, 2,
        "at @a must place one stand per player's position"
    );
}

/// `as @e[type=player,limit=1]` keeps the single target, so one branch runs.
#[test]
fn a_single_match_runs_one_branch() {
    let (mut srv, _alex, _bob) = boot();
    srv.cmd("execute as @a[limit=1] run scoreboard players add @s fk 1");
    let total = score(&srv, ALEX).unwrap_or(0) + score(&srv, BOB).unwrap_or(0);
    assert_eq!(total, 1, "limit=1 must fork into one branch");
}

/// A tail-less `if` inside a fork passes per branch, and a failing branch is
/// silent rather than an error (`runModifier` swallows a forked failure,
/// `ContextChain`).
#[test]
fn a_tail_less_condition_inside_a_fork_is_per_branch() {
    let (mut srv, _alex, _bob) = boot();
    srv.cmd("scoreboard players set FkAlex fk 1");
    // Bob has no score: his branch fails silently, Alex's prints the pass line.
    let out = srv.cmd("execute as @a if score @s fk matches 1");
    assert_eq!(out, "Test passed", "only the branch that holds prints");
    let out = srv.cmd("execute as @a if score @s fk matches 1 run say hi");
    assert!(
        !out.contains("Test failed"),
        "a failing branch inside a fork is silent: {out}"
    );
}

/// CH-07: 2,500 nested `execute run` segments must not overflow the tick thread's
/// stack. The chained dispatch recurses (`dispatch` → `dispatch_execute` → the tail's
/// `dispatch`), so every segment costs native stack (~14 KiB in the debug build); the
/// depth guard stops it at `MAX_EXECUTE_DEPTH` (512 levels, ~7 MiB) long before
/// `mc_nbt::DECODE_THREAD_STACK`'s 16 MiB runs out. Vanilla's queue would run all
/// 2,500, so the stop is a deliberate safety ceiling and reports nothing, like the
/// function-nesting cap (`functions.rs` `MAX_DEPTH`).
#[test]
fn deep_execute_run_does_not_overflow_the_tick_stack() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("scoreboard objectives add deep dummy");
    let command = format!("{}scoreboard players add DeepExec deep 1", "execute run ".repeat(2500));
    assert!(command.len() < 32_767, "the chain fits the command packet cap");
    let (srv, run) = std::thread::Builder::new()
        // The tick thread's stack (`main.rs` spawns it with `mc_nbt::DECODE_THREAD_STACK`).
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let run = srv.server.run_command_detailed(None, "testkit", &command, 4);
            (srv, run)
        })
        .expect("spawn tick-sized stack")
        .join()
        .expect("a deep execute chain must not overflow the tick thread's stack");
    assert_eq!(run.result, None, "the guard stops before reporting a result: {:?}", run.text);
    assert_eq!(
        srv.server.players.scoreboard.score("DeepExec", "deep").map(|s| s.value),
        None,
        "the tail past the ceiling never runs"
    );
}

/// CH-05: `BuildContexts` rejects a fork stage that reaches `max_command_forks`
/// before it allocates its branches (`tasks/BuildContexts`) through
/// `handleError(e, forkedMode)`, which reports only while the chain is not forked
/// (`CommandSourceStack`). `as` is a `fork` node, so forked mode starts
/// before its own modifier runs (`BuildContexts`, `ExecuteCommand`):
/// two players and a limit of two make the FIRST `as` stage reach the limit, silently.
#[test]
fn a_first_fork_over_the_limit_is_silent_because_the_node_is_a_fork() {
    let (mut srv, _alex, _bob) = boot();
    srv.cmd("gamerule max_command_forks 2");
    let out = srv.cmd("execute as @a run scoreboard players add @s fk 1");
    assert_eq!(out, "", "a fork stage is forked mode: no failure text");
    assert_eq!(score(&srv, ALEX), None, "the tail must not run");
    assert_eq!(score(&srv, BOB), None, "the tail must not run");
}

/// CH-05: once the chain has forked, the same limit aborts silently
/// (`CommandSourceStack.handleError` only traces when forked) and reports nothing,
/// like any chain that stops before queueing a leaf. One chain of 25 `as @a` stages
/// would otherwise grow to 2^25 = 33 M branches.
#[test]
fn a_fork_past_the_limit_after_an_earlier_fork_stops_silently() {
    let (mut srv, _alex, _bob) = boot();
    // 25 `as @a` modifiers on one chain: the first forks, so every stage doubles
    // the branches and the 16th reaches 65,536 (`max_command_forks`' default).
    let command = format!("execute {}run scoreboard players add @s fk 1", "as @a ".repeat(25));
    let started = std::time::Instant::now();
    let out = srv.cmd(&command);
    assert_eq!(out, "", "a forked fork-limit abort sends no failure: {out}");
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "the branch growth is bounded");
    assert_eq!(score(&srv, ALEX), None, "the tail never runs");
    assert_eq!(score(&srv, BOB), None, "the tail never runs");
}

/// Nested `execute … run execute …` segments keep their own source: the inner
/// `@s` names the branch's player, so one tail runs per player. This is the
/// shape from the pre-release review; it must behave as on `f1267ae97`.
#[test]
fn nested_execute_as_resolves_the_inner_selector_per_branch() {
    let (mut srv, _alex, _bob) = boot();
    let out = srv.cmd("execute as @a run execute as @s run scoreboard players add @s fk 1");
    assert_eq!(score(&srv, ALEX), Some(1), "the inner @s is Alex on his branch: {out}");
    assert_eq!(score(&srv, BOB), Some(1), "the inner @s is Bob on his branch: {out}");
}

/// `wrapStores` composes each sink onto the source callback in chain order
/// (`ExecuteCommand`, `CommandResultCallback.chain`,
/// `CommandResultCallback`), so the first store writes the result 7 and
/// the later `store success` writes its 1 over it. Same shape and expectation as
/// `f1267ae97`.
#[test]
fn chained_stores_write_in_chain_order() {
    let (mut srv, _alex, _bob) = boot();
    srv.cmd("scoreboard players set FkAlex fk 7");
    let out = srv.cmd(
        "execute store result score FkBob fk store success score FkBob fk run scoreboard players get FkAlex fk",
    );
    assert!(out.contains("FkAlex has 7"), "the tail must read Alex's score: {out}");
    assert_eq!(score(&srv, BOB), Some(1), "the later success store is written last");
}

/// `wrapStores` plans a `store` in a redirect modifier that runs once per source
/// (`ExecuteCommand`, `tasks/BuildContexts`), so a `store … @s` after
/// `as @a` resolves `@s` on each branch: every player's score is the result of his own tail
/// (`scoreboard players add` returns the new total, 1). This pinned the single plan against the
/// console source ("No entity was found") before the per-source rework.
#[test]
fn store_after_a_fork_plans_per_source() {
    let (mut srv, _alex, _bob) = boot();
    let out = srv.cmd("execute as @a store result score @s fk run scoreboard players add @s fk 1");
    assert!(!out.contains("No entity was found"), "{out}");
    assert_eq!(score(&srv, ALEX), Some(1), "Alex's own result");
    assert_eq!(score(&srv, BOB), Some(1), "Bob's own result");
}

