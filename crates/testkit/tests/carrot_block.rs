//! `CarrotBlock` (`CarrotBlock`) over `CropBlock` (`CropBlock`) —
//! the plain-crop growth ladder (`max_age` = 7, `getAge`/`getStateForAge`),
//! the bonemeal triple (`isValidBonemealTarget` = `!isMaxAge`,
//! `performBonemeal` → `growCrops` with
//! `getBonemealAgeIncrease` = `Mth.nextInt(random, 2, 5)`, no
//! `BeetrootBlock`-style divide), `canSurvive` with the
//! `VegetationBlock.updateShape` pop, the `getCloneItemStack`
//! (`CropBlock`) seed pick (`CarrotBlock` =
//! `Items.CARROT`) and the age-gated drops
//! (`crates/loot/assets/blocks/carrots.json`: 1 carrot always, 1-4 extra
//! at `age=7`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "CarrotBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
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

/// Farmland under `pos` plus carrots at `age` on top (raw writes, no shape
/// updates).
fn plant(srv: &mut TestServer, pos: BlockPos, age: u32) {
    let farmland = mc_data::block::Block::from_name("minecraft:farmland").unwrap();
    let soil = farmland.default_state().with_property("moisture", "7").unwrap();
    let crop = mc_data::block::Block::from_name("minecraft:carrots").unwrap();
    let stalk = crop.default_state().with_property("age", &age.to_string()).unwrap();
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(pos.x, pos.y - 1, pos.z), soil);
    srv.server.overworld_mut().world.set_block(pos, stalk);
}

/// How many `name` items are on the ground: the sum of stack counts. Counting item entities made the age-7 check
/// timing-dependent: the two loot stacks (1 carrot, then 1-4 more) become one entity once the merge scan reaches them
/// (`ItemEntity.mergeWithNeighbours`), which reads as "got 1", what nextwave23's test step reported.
fn count_drops(srv: &TestServer, name: &str) -> usize {
    use beichen_player::entity::store::EntData;
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == name => Some(stack.count as usize),
            _ => None,
        })
        .sum()
}

#[test]
fn carrot_growth_bonemeal_drops_and_support_per_vanilla() {
    let (mut srv, mut c) = boot();

    // Scenario cells on the open-sky platform (z = 0): the age ladder
    // (2), the never-grows max-age cell (4), the bonemeal cells (6, 8),
    // the support-pop cell (12) and the drop cells (16, 18).
    for (x, age) in [(2, 0), (4, 7), (6, 0), (8, 0), (12, 2), (16, 6), (18, 7)] {
        plant(&mut srv, BlockPos::new(x, 201, 0), age);
    }
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    // No world random noise: every ladder step below drives `random_tick`
    // explicitly, and the per-meal bonemeal bounds must stay exact.
    srv.cmd("gamerule random_tick_speed 0");

    // Per-state `isRandomlyTicking` (`CropBlock` = `!isMaxAge`).
    assert!(state_at(&srv, BlockPos::new(2, 201, 0)).physics().randomly_ticking, "age 0 ticks");
    assert!(!state_at(&srv, BlockPos::new(4, 201, 0)).physics().randomly_ticking, "max age does not");

    // Random-tick growth: one age per success (`randomTick`,
    // `getStateForAge(age + 1)`), reaching MAX_AGE = 7 with no
    // `BeetrootBlock` 1/3 gate.
    for want in 1..=7 {
        let got = random_tick_until_age_changes(&mut srv, BlockPos::new(2, 201, 0), 200);
        assert_eq!(got, want, "growth lands one age at a time");
    }

    // Max-age crops keep rolling no growth (`randomTick`).
    random_tick_n(&mut srv, BlockPos::new(4, 201, 0), 50);
    assert_eq!(age_at(&srv, BlockPos::new(4, 201, 0)), 7, "age 7 never grows");

    // Bonemeal (`growCrops`): the increase is
    // `Mth.nextInt(random, 2, 5)` (`Mth`, inclusive both ends;
    // `CropBlock`, no carrot override), so +2..+5 per meal.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "bone_meal", 16);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "bone_meal");
    c.place(&mut srv, BlockPos::new(6, 201, 0), 1);
    c.sync(&mut srv, 4);
    let step1 = age_at(&srv, BlockPos::new(6, 201, 0));
    assert!((2..=5).contains(&step1), "bonemeal increase is 2..=5, got {step1}");
    assert_eq!(srv.count_item(N, "bone_meal"), before - 1, "target consumes one");
    for _ in 0..4 {
        if age_at(&srv, BlockPos::new(6, 201, 0)) >= 7 {
            break;
        }
        c.place(&mut srv, BlockPos::new(6, 201, 0), 1);
        c.sync(&mut srv, 2);
    }
    assert_eq!(age_at(&srv, BlockPos::new(6, 201, 0)), 7, "bonemeal grows to MAX_AGE (clamped)");

    // At MAX_AGE it is no target (`isValidBonemealTarget`) — the
    // click PASSes without consuming.
    let before = srv.count_item(N, "bone_meal");
    c.place(&mut srv, BlockPos::new(6, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(age_at(&srv, BlockPos::new(6, 201, 0)), 7, "max age stays");
    assert_eq!(srv.count_item(N, "bone_meal"), before, "non-target PASSes");

    // Drops (`blocks/carrots.json`): age < 7 gives exactly one carrot,
    // age 7 gives 1 + 1-4 = 2-5 carrots (fortune binomial bonus without
    // fortune = `1 + binomial(3, 0.5714)`). Survival break.
    let carrots0 = count_drops(&srv, "minecraft:carrot");
    // The break is the server's, after the dig packet crosses the socket: wait for the crop to be gone, then count.
    c.dig(&mut srv, BlockPos::new(16, 201, 0), 1);
    srv.tick_until("the age-6 carrot breaks", 400, |s| {
        s.overworld().world.block_state(BlockPos::new(16, 201, 0)).block().name() == "minecraft:air"
    });
    assert_eq!(count_drops(&srv, "minecraft:carrot") - carrots0, 1, "age < 7 drops one carrot");
    c.dig(&mut srv, BlockPos::new(18, 201, 0), 1);
    srv.tick_until("the age-7 carrot breaks", 400, |s| {
        s.overworld().world.block_state(BlockPos::new(18, 201, 0)).block().name() == "minecraft:air"
    });
    let grown = count_drops(&srv, "minecraft:carrot") - carrots0 - 1;
    assert!((2..=5).contains(&grown), "age 7 drops 2-5 carrots, got {grown}");

    // `getCloneItemStack` (`CropBlock`,
    // `CarrotBlock` `getBaseSeedId` = Items.CARROT): middle
    // click picks a carrot.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.pick_block(&mut srv, BlockPos::new(2, 201, 0));
    assert!(srv.find_slot(N, "carrot").is_some(), "pick block gives a carrot");

    // Support loss pops the crop (`VegetationBlock.updateShape`).
    srv.cmd("setblock 12 200 0 minecraft:air");
    srv.tick_n(2);
    assert_eq!(state_at(&srv, BlockPos::new(12, 201, 0)).block().name(), "minecraft:air", "unsupported crop pops");
}
