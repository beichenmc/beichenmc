//! Wheat (plain `CropBlock`, `CropBlock`) and potatoes
//! (`PotatoBlock`, a `CropBlock` that overrides only
//! `getBaseSeedId` and the shape) over the shared crop table:
//! - `randomTick` (`CropBlock`): raw light >= 9, age < 7, then
//!   `nextInt((int)(25.0F / growthSpeed) + 1) == 0` grows one age (flag 2).
//! - `getGrowthSpeed` (`CropBlock`): 1.0 plus the `#grows_crops`
//!   soil cells under the 3x3 (3.0 on moist farmland, 1.0 dry, side cells at
//!   1/4), halved by same-crop horizontal+vertical or diagonal neighbours.
//! - bonemeal (`CropBlock`): `!isMaxAge` is the target test;
//!   `growCrops` adds `Mth.nextInt(random, 2, 5)`, clamped to 7.
//! - `canSurvive` (`CropBlock`): raw light >= 8 and
//!   `#supports_crops` below (farmland), popped by `VegetationBlock.updateShape`.
//! - `getCloneItemStack` (`CropBlock`): `getBaseSeedId`
//!   (`Items.WHEAT_SEEDS`, `CropBlock`; `Items.POTATO`).
//! - Drops: `crates/loot/assets/blocks/wheat.json` and `potatoes.json`.

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::misc;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "CropBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> String {
    state_at(srv, pos).block().name().to_string()
}

fn age_at(srv: &TestServer, pos: BlockPos) -> u32 {
    state_at(srv, pos).property("age").and_then(|a| a.parse().ok()).unwrap_or(0)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn farmland(moisture: u32) -> BlockState {
    named("minecraft:farmland").with_property("moisture", &moisture.to_string()).unwrap()
}

/// Farmland (moisture 7) under `pos` plus `crop` at `age` on top (raw writes).
fn plant(srv: &mut TestServer, pos: BlockPos, crop: &str, age: u32) {
    let world = &mut srv.server.overworld_mut().world;
    world.set_block(BlockPos::new(pos.x, pos.y - 1, pos.z), farmland(7));
    world.set_block(pos, named(crop).with_property("age", &age.to_string()).unwrap());
}

/// Drive the `BlockState.randomTick` dispatch `n` times at `pos`.
fn random_tick_n(srv: &mut TestServer, pos: BlockPos, n: u32) {
    let level = srv.server.overworld().id;
    for _ in 0..n {
        let state = state_at(srv, pos);
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
    }
}

/// Roll random ticks one at a time until `pos`'s age changes (<= `cap` rolls).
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

/// How many `name` items are on the ground: the sum of stack counts. Counting item entities made the age-7 potato check
/// timing-dependent: its two loot stacks (the base potato and the bonus-pool potato, `potatoes.json`) become one entity
/// once the merge scan reaches them (`ItemEntity.mergeWithNeighbours`).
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

/// `CropBlock.getGrowthSpeed` at `pos` for the crop named `crop`.
fn growth_speed(srv: &mut TestServer, pos: BlockPos, crop: &str) -> f32 {
    let level = srv.server.overworld().id;
    let me = Block::from_name(crop).expect(crop);
    misc::crop_growth_speed(&srv.server.level_ctx(level), me, pos)
}

#[test]
fn wheat_and_potato_growth_bonemeal_drops_and_pick_per_vanilla() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);

    // Scenario cells on the open-sky platform (z = 0): the wheat and potato
    // age ladders (2, 4), the bonemeal cells (6, 8), the drop cells (10..=16)
    // and the support-pop cell (18).
    plant(&mut srv, BlockPos::new(2, 201, 0), "minecraft:wheat", 0);
    plant(&mut srv, BlockPos::new(4, 201, 0), "minecraft:potatoes", 0);
    plant(&mut srv, BlockPos::new(6, 201, 0), "minecraft:potatoes", 0);
    plant(&mut srv, BlockPos::new(8, 201, 0), "minecraft:wheat", 0);
    plant(&mut srv, BlockPos::new(10, 201, 0), "minecraft:wheat", 0);
    plant(&mut srv, BlockPos::new(12, 201, 0), "minecraft:wheat", 7);
    plant(&mut srv, BlockPos::new(14, 201, 0), "minecraft:potatoes", 0);
    plant(&mut srv, BlockPos::new(16, 201, 0), "minecraft:potatoes", 7);
    plant(&mut srv, BlockPos::new(18, 201, 0), "minecraft:wheat", 3);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    // No world random noise: every ladder step drives `random_tick` itself.
    srv.cmd("gamerule random_tick_speed 0");

    // `isRandomlyTicking` (`CropBlock` = `!isMaxAge`).
    assert!(state_at(&srv, BlockPos::new(2, 201, 0)).physics().randomly_ticking, "wheat age 0 ticks");
    assert!(!state_at(&srv, BlockPos::new(12, 201, 0)).physics().randomly_ticking, "wheat age 7 does not");

    // Random-tick ladders: one age per growth roll, to MAX_AGE = 7, for both
    // crops (`PotatoBlock` inherits `randomTick` unchanged).
    for want in 1..=7 {
        let got = random_tick_until_age_changes(&mut srv, BlockPos::new(2, 201, 0), 400);
        assert_eq!(got, want, "wheat grows one age at a time");
    }
    for want in 1..=7 {
        let got = random_tick_until_age_changes(&mut srv, BlockPos::new(4, 201, 0), 400);
        assert_eq!(got, want, "potato grows one age at a time");
    }
    random_tick_n(&mut srv, BlockPos::new(12, 201, 0), 50);
    assert_eq!(age_at(&srv, BlockPos::new(12, 201, 0)), 7, "age 7 wheat never grows");

    // Bonemeal (`growCrops`, `getBonemealAgeIncrease` = `Mth.nextInt(random, 2, 5)`,
    // inclusive on both ends, `Mth`: +2..=5):
    // one meal per click, clamped to MAX_AGE; at MAX_AGE the click PASSes.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "bone_meal", 16);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "bone_meal");
    c.place(&mut srv, BlockPos::new(6, 201, 0), 1);
    c.sync(&mut srv, 4);
    let step1 = age_at(&srv, BlockPos::new(6, 201, 0));
    assert!((2..=5).contains(&step1), "potato bonemeal increase is 2..=5, got {step1}");
    assert_eq!(srv.count_item(N, "bone_meal"), before - 1, "target consumes one");
    for _ in 0..4 {
        if age_at(&srv, BlockPos::new(6, 201, 0)) >= 7 {
            break;
        }
        c.place(&mut srv, BlockPos::new(6, 201, 0), 1);
        c.sync(&mut srv, 2);
    }
    assert_eq!(age_at(&srv, BlockPos::new(6, 201, 0)), 7, "potato bonemeal clamps at MAX_AGE");
    let before = srv.count_item(N, "bone_meal");
    c.place(&mut srv, BlockPos::new(6, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(srv.count_item(N, "bone_meal"), before, "max-age potato is no bonemeal target");

    // Wheat takes the same meal (+2..=5 from age 0).
    c.place(&mut srv, BlockPos::new(8, 201, 0), 1);
    c.sync(&mut srv, 4);
    let wheat_step = age_at(&srv, BlockPos::new(8, 201, 0));
    assert!((2..=5).contains(&wheat_step), "wheat bonemeal increase is 2..=5, got {wheat_step}");

    // Drops. Age < 7 wheat drops one wheat seed and no wheat (`wheat.json`
    // alternatives); age 7 adds the wheat and more seeds.
    let seeds0 = count_drops(&srv, "minecraft:wheat_seeds");
    let wheat0 = count_drops(&srv, "minecraft:wheat");
    c.dig(&mut srv, BlockPos::new(10, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(count_drops(&srv, "minecraft:wheat_seeds") - seeds0, 1, "age 0 wheat drops one seed");
    assert_eq!(count_drops(&srv, "minecraft:wheat") - wheat0, 0, "age 0 wheat drops no wheat");
    c.dig(&mut srv, BlockPos::new(12, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert!(count_drops(&srv, "minecraft:wheat") - wheat0 >= 1, "age 7 wheat drops the crop");
    assert!(count_drops(&srv, "minecraft:wheat_seeds") - seeds0 >= 1, "age 7 wheat adds the bonus seed pool");

    // Potatoes (`potatoes.json`): age < 7 drops exactly one potato, age 7 at
    // least two (the fortune-binomial pool on top of the base pool).
    let potatoes0 = count_drops(&srv, "minecraft:potato");
    c.dig(&mut srv, BlockPos::new(14, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(count_drops(&srv, "minecraft:potato") - potatoes0, 1, "age 0 potato drops one potato");
    c.dig(&mut srv, BlockPos::new(16, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert!(count_drops(&srv, "minecraft:potato") - potatoes0 >= 2, "age 7 potato drops the base plus the bonus pool");

    // `getCloneItemStack` (`CropBlock`): middle click picks the
    // base seed (`getBaseSeedId`): wheat seeds for wheat, the potato for potatoes.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    // `pick_block` walks the bot back into reach of each cell first.
    c.pick_block(&mut srv, BlockPos::new(2, 201, 0));
    let held = srv
        .server
        .players.players
        .get(&eid)
        .and_then(|p| p.inventory.main_hand().0.as_ref().map(|s| s.item.name().to_string()));
    assert_eq!(held.as_deref(), Some("minecraft:wheat_seeds"), "wheat picks wheat seeds");
    c.pick_block(&mut srv, BlockPos::new(4, 201, 0));
    let held = srv
        .server
        .players.players
        .get(&eid)
        .and_then(|p| p.inventory.main_hand().0.as_ref().map(|s| s.item.name().to_string()));
    assert_eq!(held.as_deref(), Some("minecraft:potato"), "potatoes pick the potato");

    // Support loss pops the crop (`VegetationBlock.updateShape`): the
    // farmland under the wheat at x=18 turns to stone.
    srv.cmd("setblock 18 200 0 minecraft:stone");
    srv.tick_n(2);
    assert_eq!(name_at(&srv, BlockPos::new(18, 201, 0)), "minecraft:air", "wheat on stone pops");
}

#[test]
fn wheat_growth_speed_counts_moisture_and_neighbour_crops() {
    let (mut srv, _c) = boot();
    let center = BlockPos::new(20, 201, 0);
    let soil = BlockPos::new(20, 200, 0);

    // Moist farmland under the crop: 1.0 + 3.0 (`CropBlock`).
    srv.server.overworld_mut().world.set_block(soil, farmland(7));
    srv.server.overworld_mut().world.set_block(center, named("minecraft:wheat"));
    assert_eq!(growth_speed(&mut srv, center, "minecraft:wheat"), 4.0, "moist farmland: 1 + 3");

    // Dry farmland: 1.0 + 1.0 (the moisture test is the only upgrade).
    srv.server.overworld_mut().world.set_block(soil, farmland(0));
    assert_eq!(growth_speed(&mut srv, center, "minecraft:wheat"), 2.0, "dry farmland: 1 + 1");
    srv.server.overworld_mut().world.set_block(soil, farmland(7));

    // Same-crop neighbours on one axis only: no halving.
    let west = BlockPos::new(19, 201, 0);
    let east = BlockPos::new(21, 201, 0);
    let north = BlockPos::new(20, 201, -1);
    let south = BlockPos::new(20, 201, 1);
    let ne = BlockPos::new(21, 201, -1);
    srv.server.overworld_mut().world.set_block(west, named("minecraft:wheat"));
    srv.server.overworld_mut().world.set_block(east, named("minecraft:wheat"));
    assert_eq!(growth_speed(&mut srv, center, "minecraft:wheat"), 4.0, "horizontal only: no halving");

    // Horizontal AND vertical neighbours: halved once.
    srv.server.overworld_mut().world.set_block(north, named("minecraft:wheat"));
    srv.server.overworld_mut().world.set_block(south, named("minecraft:wheat"));
    assert_eq!(growth_speed(&mut srv, center, "minecraft:wheat"), 2.0, "horizontal and vertical: halved");

    // Diagonal-only neighbours: halved once.
    srv.server.overworld_mut().world.set_block(west, named("minecraft:air"));
    srv.server.overworld_mut().world.set_block(east, named("minecraft:air"));
    srv.server.overworld_mut().world.set_block(north, named("minecraft:air"));
    srv.server.overworld_mut().world.set_block(south, named("minecraft:air"));
    srv.server.overworld_mut().world.set_block(ne, named("minecraft:wheat"));
    assert_eq!(growth_speed(&mut srv, center, "minecraft:wheat"), 2.0, "diagonal only: halved");
}
