//! `BeetrootBlock` (`BeetrootBlock`) over `CropBlock`
//! (`CropBlock`) — the 1/3 slower random-tick growth rule (the
//! `randomTick` `nextInt(3)` gate over `CropBlock.randomTick`),
//! the bonemeal triple (`isValidBonemealTarget` = `!isMaxAge`,
//! `performBonemeal` → `growCrops` with the
//! `BeetrootBlock` age increase `super / 3`),
//! `canSurvive` (raw light ≥ 8 and `mayPlaceOn` =
//! `supports_crops` below) with the `VegetationBlock.updateShape`
//! pop, the `getCloneItemStack` seed pick (`CropBlock`) and
//! the age-gated drops (`crates/loot/assets/blocks/beetroots.json`:
//! beetroot + 1-4 seeds at `age=3`, one seed otherwise).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "BeetBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // The growth in this test is driven by explicit `random_tick` dispatches (`random_tick_n`), one cell at a
    // time. The world's own random-tick scheduler (default speed 3 per section per tick) runs during every
    // `tick`, and a roll landing on the age-2 drop cell grew it to age 3 before the break: the drops then read
    // 1 beetroot + 1-4 seeds, so `age < 3 drops one seed` failed about one run in ten under load.
    srv.cmd("gamerule random_tick_speed 0");
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> mc_data::block::BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn age_at(srv: &TestServer, pos: BlockPos) -> u32 {
    state_at(srv, pos).property("age").and_then(|a| a.parse().ok()).unwrap_or(0)
}

/// Drive the `BlockState.randomTick` dispatch `n` times at `pos`.
fn random_tick_n(srv: &mut TestServer, pos: BlockPos, n: u32) {
    for _ in 0..n {
        let state = srv.server.overworld().world.block_state(pos);
        let level = srv.server.overworld().id;
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
    }
}

/// Roll random ticks one at a time until `pos`'s age changes (≤ `cap`
/// rolls) — asserts growth lands one age at a time.
fn random_tick_until_age_changes(srv: &mut TestServer, pos: BlockPos, cap: u32) -> u32 {
    let before = age_at(srv, pos);
    for _ in 0..cap {
        random_tick_n(srv, pos, 1);
        let now = age_at(srv, pos);
        if now != before {
            return now;
        }
    }
    panic!("no growth in {cap} random ticks at {pos:?}");
}

/// Farmland under `pos` plus beetroots at `age` on top (raw writes, no
/// shape updates — the `setblock` command would pop off-support cells).
fn plant(srv: &mut TestServer, pos: BlockPos, age: u32) {
    let farmland = mc_data::block::Block::from_name("minecraft:farmland").unwrap();
    let soil = farmland.default_state().with_property("moisture", "7").unwrap();
    let crop = mc_data::block::Block::from_name("minecraft:beetroots").unwrap();
    let stalk = crop.default_state().with_property("age", &age.to_string()).unwrap();
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(pos.x, pos.y - 1, pos.z), soil);
    srv.server.overworld_mut().world.set_block(pos, stalk);
}

/// The item entities on the ground now: the snapshot one break's drops are measured against.
fn item_eids(srv: &TestServer) -> Vec<i32> {
    srv.item_entities().iter().map(|(eid, _)| *eid).collect()
}

/// Item entities of `name` that were not on the ground at `before`: the drops this break created. Another cell's drop
/// already lying there is never counted (the gate read +2 for one young-crop dig from a world-wide count).
fn drops_since(srv: &TestServer, before: &[i32], name: &str) -> usize {
    use beichen_player::entity::store::EntData;
    srv.item_entities()
        .iter()
        .filter(|(eid, _)| !before.contains(eid))
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == name))
        .count()
}

#[test]
fn beetroot_growth_bonemeal_drops_and_support_per_vanilla() {
    let (mut srv, mut c) = boot();

    // Scenario cells on the open-sky platform (z = 0).
    for (x, age) in [(2, 0), (4, 3), (6, 0), (8, 0), (12, 2), (16, 3), (18, 2)] {
        plant(&mut srv, BlockPos::new(x, 201, 0), age);
    }
    // The sealed light box (its own 3x3x3 stone cube) around (14,201,0).
    for x in 13..=15 {
        for y in 200..=202 {
            for z in -1..=1 {
                let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
                srv.server.overworld_mut().world.set_block(BlockPos::new(x, y, z), stone);
            }
        }
    }
    plant(&mut srv, BlockPos::new(14, 201, 0), 0);
    // Growth-speed grid: 45x45 age-0 crops (x 0..90 step 2, z 400..490
    // step 2) on moist farmland with a glowstone light column on the odd-x
    // side (block light, so terrain above cannot shade the sample). The
    // stone layer keeps foreign soil out of the `getGrowthSpeed` 3x3.
    srv.ensure_chunks(BlockPos::new(45, 201, 445), 6);
    {
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
        let farmland = mc_data::block::Block::from_name("minecraft:farmland").unwrap();
        let soil = farmland.default_state().with_property("moisture", "7").unwrap();
        let crop = mc_data::block::Block::from_name("minecraft:beetroots").unwrap().default_state();
        let glow = mc_data::block::Block::from_name("minecraft:glowstone").unwrap().default_state();
        for x in 0..90 {
            for z in 400..490 {
                srv.server.overworld_mut().world.set_block(BlockPos::new(x, 200, z), stone);
            }
        }
        for x in (0..90).step_by(2) {
            for z in (400..490).step_by(2) {
                srv.server.overworld_mut().world.set_block(BlockPos::new(x, 200, z), soil);
                srv.server.overworld_mut().world.set_block(BlockPos::new(x, 201, z), crop);
                srv.server.overworld_mut().world.set_block(BlockPos::new(x + 1, 201, z), glow);
            }
        }
    }
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // Per-state `isRandomlyTicking` (`CropBlock` =
    // `!isMaxAge`) is the data flag that gates the world's random-tick
    // sampling — age 0 ticks, age 3 (MAX_AGE, `BeetrootBlock`)
    // does not.
    assert!(state_at(&srv, BlockPos::new(2, 201, 0)).physics().randomly_ticking, "age 0 ticks");
    assert!(!state_at(&srv, BlockPos::new(4, 201, 0)).physics().randomly_ticking, "max age does not");

    // Random-tick growth: one age per success (`randomTick`,
    // `getStateForAge(age + 1)`), reaching MAX_AGE = 3.
    for want in 1..=3 {
        let got = random_tick_until_age_changes(&mut srv, BlockPos::new(2, 201, 0), 200);
        assert_eq!(got, want, "growth lands one age at a time");
    }

    // Max-age crops keep rolling no growth (`randomTick` `age <
    // getMaxAge` gate on top of the data flag).
    random_tick_n(&mut srv, BlockPos::new(4, 201, 0), 50);
    assert_eq!(age_at(&srv, BlockPos::new(4, 201, 0)), 3, "age 3 never grows");

    // The light gate (`randomTick`, `getRawBrightness(pos, 0) >= 9`):
    // the sealed cell reads 0 block / 0 sky light and never grows.
    random_tick_n(&mut srv, BlockPos::new(14, 201, 0), 300);
    assert_eq!(age_at(&srv, BlockPos::new(14, 201, 0)), 0, "sealed cell never grows");

    // The 1/3 slower growth rule (`BeetrootBlock.randomTick`): one
    // roll per cell over the 2025-cell grid. Each cell is moist farmland
    // (growthSpeed 4.0 — `getGrowthSpeed`) with no same-crop
    // neighbours, so `CropBlock.randomTick` grows with 1/7 and the
    // beetroot gate keeps 2/3 of the rolls: p = 2/21 per cell (without the
    // gate it would be 1/7, i.e. ~289 of 2025).
    let mut grown = 0u32;
    for x in (0..90).step_by(2) {
        for z in (400..490).step_by(2) {
            random_tick_n(&mut srv, BlockPos::new(x, 201, z), 1);
            if age_at(&srv, BlockPos::new(x, 201, z)) != 0 {
                grown += 1;
            }
        }
    }
    // p = 2/21: mean 192.9, sd 13.6 over 2025 cells — ±3.6 sd.
    assert!((144..=242).contains(&grown), "1/3 gate: grown {grown} of 2025 outside [144, 242]");

    // Bonemeal (`growCrops`): the increase is
    // `Mth.nextInt(random, 2, 5) / 3` (`CropBlock` +
    // `BeetrootBlock`), so a beetroot gains +0 or +1 per meal.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "bone_meal", 16);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "bone_meal");
    c.place(&mut srv, BlockPos::new(6, 201, 0), 1);
    c.sync(&mut srv, 4);
    let step1 = age_at(&srv, BlockPos::new(6, 201, 0));
    assert!(step1 <= 1, "bonemeal increase is 0 or 1 (super/3), got {step1}");
    assert_eq!(srv.count_item(N, "bone_meal"), before - 1, "target consumes one");
    for _ in 0..12 {
        if age_at(&srv, BlockPos::new(6, 201, 0)) >= 3 {
            break;
        }
        c.place(&mut srv, BlockPos::new(6, 201, 0), 1);
        c.sync(&mut srv, 2);
    }
    assert_eq!(age_at(&srv, BlockPos::new(6, 201, 0)), 3, "bonemeal grows to MAX_AGE");

    // At MAX_AGE it is no target (`isValidBonemealTarget`) — the
    // click PASSes without consuming.
    let before = srv.count_item(N, "bone_meal");
    c.place(&mut srv, BlockPos::new(6, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(age_at(&srv, BlockPos::new(6, 201, 0)), 3, "max age stays");
    assert_eq!(srv.count_item(N, "bone_meal"), before, "non-target PASSes");

    // Drops (`blocks/beetroots.json`): age < 3 gives exactly one seed,
    // age 3 gives 1 beetroot + 1-4 seeds (fortune binomial bonus without
    // fortune = `1 + binomial(3, 0.5714)`). Survival break.
    // Each break's drops are the item entities it created (`drops_since`).
    let before = item_eids(&srv);
    let young = BlockPos::new(18, 201, 0);
    c.dig(&mut srv, young, 1);
    c.sync(&mut srv, 4);
    assert_eq!(drops_since(&srv, &before, "minecraft:beetroot_seeds"), 1, "age < 3 drops one seed");
    assert_eq!(drops_since(&srv, &before, "minecraft:beetroot"), 0, "age < 3 drops no beetroot");
    let before = item_eids(&srv);
    let grown = BlockPos::new(16, 201, 0);
    c.dig(&mut srv, grown, 1);
    c.sync(&mut srv, 4);
    let grown_seeds = drops_since(&srv, &before, "minecraft:beetroot_seeds");
    assert_eq!(drops_since(&srv, &before, "minecraft:beetroot"), 1, "age 3 drops one beetroot");
    assert!((1..=4).contains(&grown_seeds), "age 3 drops 1-4 seeds, got {grown_seeds}");

    // `getCloneItemStack` (`CropBlock`, `getBaseSeedId`
    // `BeetrootBlock`): middle-click picks beetroot seeds. The
    // helper walks the bot back into pick reach of the cell first.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.pick_block(&mut srv, BlockPos::new(2, 201, 0));
    assert!(srv.find_slot(N, "beetroot_seeds").is_some(), "pick block gives beetroot_seeds");

    // Support loss pops the crop (`VegetationBlock.updateShape` with
    // `mayPlaceOn` = `supports_crops` below).
    srv.cmd("setblock 12 200 0 minecraft:air");
    srv.tick_n(2);
    assert_eq!(state_at(&srv, BlockPos::new(12, 201, 0)).block().name(), "minecraft:air", "unsupported crop pops");

    // The `hasSufficientLight` half of `canSurvive`: the
    // sealed cell pops as soon as any neighbour update runs its
    // `updateShape` (support is still fine, the light is not).
    srv.cmd("setblock 14 202 0 minecraft:dirt");
    srv.tick_n(2);
    assert_eq!(state_at(&srv, BlockPos::new(14, 201, 0)).block().name(), "minecraft:air", "dark crop pops");
}
