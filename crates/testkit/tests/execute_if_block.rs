//! `execute if block` must evaluate the block predicate, not answer false.
//!
//! `ExecuteCommand` evaluates `if|unless block <pos> <predicate>` by testing the
//! block state at `pos` against the `BlockPredicate`
//! (`ExecuteCommand` → `BlockPredicateArgument.BlockPredicate.test`).
//!
//! Ours had it in the "no runtime" catch-all of `eval_execute_condition`
//! (`crates/server/src/command/mod.rs`), which answers **false** unconditionally
//! — even `execute if block 0 200 0 minecraft:stone` on a stone block. The
//! Azalea pit told it apart: `proj`'s `arrow_exists_server` row and every
//! oracle-vs-ours `execute if block` probe came back empty on our side and
//! "Test passed" on vanilla, and `tools/bots` cannot use the condition at all.
//!
//! `if entity` is *not* affected (it has its own branch and resolves
//! selectors); the tests below also pin that, so a fix for `block` does not
//! leave the neighbour broken.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "ExecIf";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Run `execute if block … run setblock 1 200 0 gold_block` and report whether
/// the gold block appeared — the same shape the harness uses, an observable
/// side effect instead of a chat line (chat does not echo to RCON here).
fn if_block_runs(srv: &mut TestServer, predicate: &str) -> bool {
    srv.cmd("setblock 1 200 0 minecraft:stone");
    srv.cmd(&format!(
        "execute if block 0 200 0 {predicate} run setblock 1 200 0 minecraft:gold_block"
    ));
    srv.block_name(mc_data::math::BlockPos::new(1, 200, 0)) == "minecraft:gold_block"
}

#[test]
fn if_block_matches_an_exact_state() {
    let (mut srv, _c) = boot();
    assert!(
        if_block_runs(&mut srv, "minecraft:stone"),
        "`execute if block 0 200 0 minecraft:stone` must run its tail on a \
         stone block (the platform is stone)"
    );
}

#[test]
fn if_block_rejects_a_different_block() {
    let (mut srv, _c) = boot();
    assert!(
        !if_block_runs(&mut srv, "minecraft:diamond_block"),
        "`execute if block … minecraft:diamond_block` must NOT run its tail \
         over a stone block"
    );
}

#[test]
fn if_block_honours_state_properties() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 2 200 0 minecraft:oak_stairs[facing=east,half=bottom,shape=straight]");
    srv.cmd("setblock 3 200 0 minecraft:stone");
    srv.cmd(
        "execute if block 2 200 0 minecraft:oak_stairs[facing=east,half=bottom,shape=straight] \
         run setblock 3 200 0 minecraft:gold_block",
    );
    assert_eq!(
        srv.block_name(mc_data::math::BlockPos::new(3, 200, 0)),
        "minecraft:gold_block",
        "a fully specified property list that matches must satisfy the predicate"
    );

    srv.cmd("setblock 3 200 0 minecraft:stone");
    srv.cmd(
        "execute if block 2 200 0 minecraft:oak_stairs[facing=west,half=bottom,shape=straight] \
         run setblock 3 200 0 minecraft:gold_block",
    );
    assert_eq!(
        srv.block_name(mc_data::math::BlockPos::new(3, 200, 0)),
        "minecraft:stone",
        "a wrong `facing` must not satisfy the predicate"
    );
}

/// `unless` is the inverse.
#[test]
fn unless_block_inverts() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 1 200 0 minecraft:stone");
    srv.cmd(
        "execute unless block 0 200 0 minecraft:diamond_block \
         run setblock 1 200 0 minecraft:gold_block",
    );
    assert_eq!(
        srv.block_name(mc_data::math::BlockPos::new(1, 200, 0)),
        "minecraft:gold_block",
        "`unless` must run its tail when the predicate does not match"
    );
}

/// TPS gate: `execute if block` is a per-tick hot path for command blocks and
/// datapacks, so evaluating it must not cost a tick. 2000 evaluations over a
/// live server, then the server's own percentiles.
#[test]
fn many_if_block_evaluations_keep_the_tick_within_budget() {
    let (mut srv, mut c) = boot();
    for i in 0..2000 {
        srv.cmd(&format!(
            "execute if block 0 200 0 minecraft:stone run setblock 1 200 0 minecraft:stone"
        ));
        if i % 200 == 0 {
            c.sync(&mut srv, 1);
        }
    }
    c.sync(&mut srv, 2);
    let out = srv.cmd("tick query");
    let p95 = out
        .split("P95: ")
        .nth(1)
        .and_then(|s| s.split("ms").next())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or_else(|| panic!("no P95 in `tick query`: {out}"));
    assert!(
        p95 < 50.0,
        "tick P95 {p95} ms exceeds the 50 ms budget under if-block evaluation: {out}"
    );
}

/// Control: `if entity` already works and must keep working.
#[test]
fn if_entity_still_resolves_selectors() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 1 200 0 minecraft:stone");
    srv.cmd("execute if entity @a run setblock 1 200 0 minecraft:gold_block");
    assert_eq!(
        srv.block_name(mc_data::math::BlockPos::new(1, 200, 0)),
        "minecraft:gold_block",
        "`execute if entity @a` with a connected player must run its tail"
    );
}
