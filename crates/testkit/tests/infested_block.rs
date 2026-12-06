//! `InfestedBlock` (`InfestedBlock`) — `spawnAfterBreak` leaves a
//! silverfish behind:
//! - `spawnAfterBreak`: `BLOCK_DROPS` gamerule +
//!   `EnchantmentHelper.hasTag(tool, EnchantmentTags
//!   .PREVENTS_INFESTED_SPAWNS)` (the tag's only member is silk touch,
//!   `VanillaEnchantmentTagsProvider`) before `spawnInfestation`
//!   (`snapTo(x + 0.5, y, z + 0.5, 0, 0)` + `addFreshEntity`).
//! - The override itself is not gated on harvest. The player call site is
//!   `changed && canDestroy` (`ServerPlayerGameMode`), but the
//!   infested blocks carry no `requiresCorrectToolForDrops()`
//!   (`Blocks`), so `canDestroy` passes with any tool
//!   including the empty hand — every non-creative player break spawns.
//!   Player-less `dropResources` breaks (`Block`) spawn with
//!   `ItemStack.EMPTY` and no harvest notion at all.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "BugBot";

/// Pickaxe break (harvest): a silverfish spawns.
const PLAIN: BlockPos = BlockPos::new(2, 201, 0);
/// Pickaxe break of the `InfestedRotatedPillarBlock` variant.
const DEEPSLATE: BlockPos = BlockPos::new(14, 201, 0);
/// Silk-touch break: no spawn.
const SILK: BlockPos = BlockPos::new(4, 201, 0);
/// Empty-hand break: no `requiresCorrectToolForDrops()`, so `canDestroy`
/// passes and `playerDestroy` still runs.
const HAND: BlockPos = BlockPos::new(6, 201, 0);
/// Creative break: `player.preventsBlockDrops()` stops before `playerDestroy`.
const CREATIVE: BlockPos = BlockPos::new(8, 201, 0);
/// Pickaxe break with `block_drops` off: the gamerule gate.
const NO_DROPS: BlockPos = BlockPos::new(10, 201, 0);
/// Player-less destroy (`Level.destroyBlock(pos, true)` shape): spawns with
/// no tool and no harvest gate.
const DESTROY: BlockPos = BlockPos::new(12, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// Live silverfish count in the overworld.
fn silverfish(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:silverfish")
        .count()
}

/// Stand beside `pos` (inside survival reach) and dig it from above.
fn dig_from_beside(srv: &mut TestServer, c: &mut FakeClient, pos: BlockPos) {
    srv.tp(N, pos.x as f64 - 1.5, 201.0, 0.5);
    c.sync(srv, 2);
    c.dig(srv, pos, 1);
    c.sync(srv, 4);
}

#[test]
fn harvest_break_spawns_a_silverfish() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!("give {N} minecraft:iron_pickaxe 1"));
    c.hold(&mut srv, "iron_pickaxe");
    srv.cmd("setblock 2 201 0 minecraft:infested_stone");
    c.sync(&mut srv, 2);

    dig_from_beside(&mut srv, &mut c, PLAIN);
    assert_eq!(silverfish(&srv), 1, "a pickaxe break spawns one silverfish");

    // `InfestedRotatedPillarBlock` (`InfestedRotatedPillarBlock`)
    // extends `InfestedBlock` — the same `spawnAfterBreak`.
    srv.cmd("setblock 14 201 0 minecraft:infested_deepslate");
    c.sync(&mut srv, 2);
    dig_from_beside(&mut srv, &mut c, DEEPSLATE);
    assert_eq!(silverfish(&srv), 2, "infested deepslate spawns too");
}

#[test]
fn silk_touch_prevents_the_spawn() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!(
        "give {N} minecraft:iron_pickaxe[enchantments={{silk_touch:1}}] 1"
    ));
    c.hold(&mut srv, "iron_pickaxe");
    srv.cmd("setblock 4 201 0 minecraft:infested_stone");
    c.sync(&mut srv, 2);

    // `PREVENTS_INFESTED_SPAWNS` = silk touch (`VanillaEnchantmentTagsProvider
    //  Java`).
    dig_from_beside(&mut srv, &mut c, SILK);
    assert_eq!(silverfish(&srv), 0, "silk touch keeps the silverfish inside");
}

#[test]
fn hand_break_spawns_but_creative_break_does_not() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 6 201 0 minecraft:infested_stone");
    srv.cmd("setblock 8 201 0 minecraft:infested_stone");
    c.sync(&mut srv, 2);

    // Empty hand: the infested blocks carry no `requiresCorrectToolForDrops`
    // (`Blocks`), so `canDestroy` passes and `playerDestroy`
    // runs (`ServerPlayerGameMode`) — the empty `destroyedWith`
    // stack has no silk touch, so the silverfish comes out.
    dig_from_beside(&mut srv, &mut c, HAND);
    assert_eq!(silverfish(&srv), 1, "a hand break spawns too");

    // Creative: `player.preventsBlockDrops()` returns before `playerDestroy`.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    dig_from_beside(&mut srv, &mut c, CREATIVE);
    assert_eq!(silverfish(&srv), 1, "a creative break spawns nothing more");
}

#[test]
fn block_drops_gamerule_gates_the_spawn() {
    let (mut srv, mut c) = boot();
    srv.cmd("gamerule block_drops false");
    srv.cmd(&format!("give {N} minecraft:iron_pickaxe 1"));
    c.hold(&mut srv, "iron_pickaxe");
    srv.cmd("setblock 10 201 0 minecraft:infested_stone");
    c.sync(&mut srv, 2);

    dig_from_beside(&mut srv, &mut c, NO_DROPS);
    assert_eq!(silverfish(&srv), 0, "doTileDrops=false spawns nothing");
}

#[test]
fn player_less_destroy_spawns_without_a_tool() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 12 201 0 minecraft:infested_stone");
    c.sync(&mut srv, 2);

    // `Level.destroyBlock(pos, true)` → `dropResources(state, level, pos)`
    // (`Block`): `spawnAfterBreak` with `ItemStack.EMPTY` —
    // no harvest gate and no tool to carry silk touch.
    let level = srv.server.overworld().id;
    assert!(srv.server.destroy_block(level, DESTROY, true, None));
    srv.tick_n(2);
    assert_eq!(silverfish(&srv), 1, "a player-less drop break still spawns");
}
