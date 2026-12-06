//! Block XP — the `spawnAfterBreak` half of `Block.dropResources`
//! (`Block`): `DropExperienceBlock.spawnAfterBreak`
//! (`DropExperienceBlock`) and `RedStoneOreBlock`
//! (`RedStoneOreBlock`) run `tryDropExperience`
//! (`Block`) — `xpRange.sample(level.getRandom())`
//! (`UniformInt` = `Mth.randomBetweenInclusive`,
//! `Mth`) through `EnchantmentHelper.processBlockExperience`
//! (`EnchantmentHelper`, silk touch zeroes), then
//! `popExperience` (`Block`) awards orbs at the block center.
//!
//! All draws come from the seeded per-level `Level.random`
//! (`WorldTicks::seeded`, `Config.rng_seed` = `TEST_RNG_SEED`), so a run
//! replays exactly and the endpoint assertions are stable.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "OreXp";

fn boot(gamemode: i32, tool: Option<&str>) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = gamemode;
    if let Some(item) = tool {
        srv.give(N, item, 1);
        c.hold(&mut srv, item);
    }
    (srv, c)
}

/// XP the world has produced: alive `ExperienceOrb` values plus what the
/// player absorbed (`ExperienceOrb.playerTouch` → `give_xp` → `xp_total`).
/// A merged orb keeps its `value` and carries a `count` (`ExperienceOrb.merge`),
/// paying out `value` once per pickup, so its whole worth is `value * count`.
fn total_xp(srv: &TestServer) -> i32 {
    let orbs: i32 = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Orb { value, count, .. } => Some(*value * *count),
            _ => None,
        })
        .sum();
    orbs + srv.player(N).xp_total
}

/// Place `block` at `pos` and break it with the held tool; returns the XP
/// the break produced. The action only lands after the writer → acceptor
/// → inbound-queue hop, so pump until the server shows air. The bound is 400 ticks: the hop is a real-time channel, and
/// under gate load a break took more than the 8 ticks this used to allow (`ore_xp::coal_ore_drops_0_to_2_xp` flaked).
/// A break that never lands still times out here, so the "no XP" cases cannot pass vacuously.
fn break_once(srv: &mut TestServer, c: &mut FakeClient, pos: BlockPos, block: &str) -> i32 {
    srv.cmd(&format!("setblock {} {} {} {}", pos.x, pos.y, pos.z, block));
    let before = total_xp(srv);
    // The server breaks a survival block on the STOP action once its progress is 1.0 (`ServerPlayerGameMode`).
    // A client holds until its own crack is done, about `ceil(1 / progress)` ticks (client code is not in this tree:
    // [INFERENCE]). Holding the default `DIG_TICKS` (400) instead made every break land at tick 400. The hold is that count, plus 2.
    let state = mc_data::block::state_from_name_and_props(block, &[]).unwrap();
    let progress = beichen_server::gameplay::blocks::destroy_progress_for_test(&srv.server, srv.eid(N), pos, state);
    c.dig_ticks(srv, pos, 1, (1.0 / progress).ceil() as u32 + 2);
    c.until_server(srv, "block breaks", 400, |s| {
        s.overworld().world.block_state(pos).is_air()
    });
    total_xp(srv) - before
}

fn assert_range(seen: &[i32], lo: i32, hi: i32, what: &str) {
    assert!(
        seen.iter().all(|&v| (lo..=hi).contains(&v)),
        "{what}: XP out of range [{lo},{hi}]: {seen:?}"
    );
    let min = seen.iter().copied().min().unwrap();
    let max = seen.iter().copied().max().unwrap();
    assert_eq!(min, lo, "{what}: low endpoint {lo} never observed: {seen:?}");
    assert_eq!(max, hi, "{what}: high endpoint {hi} never observed: {seen:?}");
}

#[test]
fn coal_ore_drops_0_to_2_xp() {
    // `Blocks` — `UniformInt.of(0, 2)`.
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL, Some("iron_pickaxe"));
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(2, 201, 0);
    let seen: Vec<i32> = (0..200).map(|_| break_once(&mut srv, &mut c, pos, "minecraft:coal_ore")).collect();
    assert_range(&seen, 0, 2, "coal_ore (200 seeded breaks)");
}

#[test]
fn diamond_ore_drops_3_to_7_xp() {
    // `Blocks` — `UniformInt.of(3, 7)`.
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL, Some("iron_pickaxe"));
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(2, 201, 0);
    let seen: Vec<i32> = (0..100).map(|_| break_once(&mut srv, &mut c, pos, "minecraft:diamond_ore")).collect();
    assert_range(&seen, 3, 7, "diamond_ore (100 seeded breaks)");
}

#[test]
fn redstone_ore_drops_1_to_5_xp() {
    // `RedStoneOreBlock` — `UniformInt.of(1, 5)`.
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL, Some("iron_pickaxe"));
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(2, 201, 0);
    let seen: Vec<i32> = (0..100).map(|_| break_once(&mut srv, &mut c, pos, "minecraft:redstone_ore")).collect();
    assert_range(&seen, 1, 5, "redstone_ore (100 seeded breaks)");
}

#[test]
fn silk_touch_drops_no_xp() {
    // `silk_touch.json` — `minecraft:block_experience: [set 0.0]`
    // (`EnchantmentHelper.processBlockExperience`,
    // `EnchantmentHelper`).
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL, None);
    srv.cmd(&format!("give {N} minecraft:iron_pickaxe[enchantments={{silk_touch:1}}] 1"));
    c.hold(&mut srv, "iron_pickaxe");
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(2, 201, 0);
    for block in ["minecraft:coal_ore", "minecraft:diamond_ore"] {
        for _ in 0..10 {
            assert_eq!(break_once(&mut srv, &mut c, pos, block), 0, "silk touch {block} must yield no XP");
        }
    }
}

#[test]
fn creative_and_wrong_tool_drop_no_xp() {
    // `ServerPlayerGameMode.destroyBlock` (`ServerPlayerGameMode`):
    // creative (`preventsBlockDrops`) returns before `playerDestroy`, and
    // `playerDestroy` needs `hasCorrectToolForDrops` — both skip the XP half.
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL, Some("wooden_shovel"));
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(2, 201, 0);
    for _ in 0..5 {
        assert_eq!(break_once(&mut srv, &mut c, pos, "minecraft:diamond_ore"), 0, "wrong tool must yield no XP");
    }

    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_CREATIVE, Some("iron_pickaxe"));
    c.sync(&mut srv, 8);
    for _ in 0..5 {
        assert_eq!(break_once(&mut srv, &mut c, pos, "minecraft:diamond_ore"), 0, "creative break must yield no XP");
    }
}

#[test]
fn uhc_break_naturally_drops_no_xp() {
    // `break_natural_drops` (`plugins/api/entity.rs`, the R62 WIT arm) — the
    // destroy keeps the level event + block-entity spill "with drops and
    // XP suppressed": `destroy_block_with_drop_exp(pos, false, false,
    // None, None, None)`.
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL, Some("iron_pickaxe"));
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(2, 201, 0);
    srv.cmd(&format!("setblock {} {} {} {}", pos.x, pos.y, pos.z, "minecraft:diamond_ore"));
    c.sync(&mut srv, 2);
    let before = total_xp(&srv);
    let broke = srv
        .server
        .level_ctx(beichen_server::level::LevelId::OVERWORLD)
        .destroy_block_with_drop_exp(pos, false, false, None, None, None, None);
    assert!(broke, "the UHC destroy must break the block");
    c.sync(&mut srv, 4);
    assert_eq!(total_xp(&srv), before, "drop_exp=false yields no block XP");
}
