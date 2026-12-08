//! `StemBlock` (`StemBlock`) — the
//! free pumpkin/melon stems over `VegetationBlock`:
//! - `randomTick` (`StemBlock`): a
//!   `CropBlock.getGrowthSpeed`-weighted roll
//!   (`nextInt((int)(25.0F / growthSpeed) + 1) == 0`) steps `AGE`
//!   up one (`setBlock(..., 2)`); at `MAX_AGE = 7` the roll
//!   instead plants the fruit in a random horizontal cell that is air over
//!   a `fruit_support_blocks` block and converts the stem to its
//!   `AttachedStemBlock` facing it (both `setBlockAndUpdate`).
//! - `mayPlaceOn` (`StemBlock`) over
//!   `VegetationBlock.canSurvive` (`VegetationBlock`): the cell
//!   below must be in `supports_*_stem` (farmland).
//! - `VegetationBlock.updateShape` (`VegetationBlock`): air as
//!   soon as the support below is gone.
//! - `performBonemeal` (`StemBlock`):
//!   `min(7, age + Mth.nextInt(random, 2, 5))` (`Mth` = 2..=5)
//!   with flag 2, and the `age == 7` case fires one immediate
//!   `newState.randomTick` — the fruit-planting roll may land right away.
//!   `isValidBonemealTarget` is `AGE != 7`,
//!   `isBonemealSuccess` always true.
//! - `getCloneItemStack` (`StemBlock`): the seed item.

use beichen_server::gameplay::{bonemeal, inventory};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "StemBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn age_at(srv: &TestServer, pos: BlockPos) -> u32 {
    state_at(srv, pos).property("age").unwrap_or("0").parse().unwrap()
}

/// Drive the `BlockState.randomTick` dispatch once at `pos`.
fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = state_at(srv, pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

/// Moist farmland under `pos` plus the stem `name` at `age` on top (raw
/// writes, no shape updates). Moisture 7 keeps the `getGrowthSpeed`
/// (`CropBlock`) center cell at 3.0 + 1.0 = 4.0 with no
/// same-stem neighbours.
fn plant_stem(srv: &mut TestServer, pos: BlockPos, name: &str, age: u32) {
    let soil = named("minecraft:farmland").with_property("moisture", "7").unwrap();
    let stem = named(name).with_property("age", &age.to_string()).unwrap();
    set(srv, BlockPos::new(pos.x, pos.y - 1, pos.z), soil);
    set(srv, pos, stem);
}

/// Grass under the cell so the fruit can plant there
/// (`supports_*_stem_fruit` → `supports_vegetation`,
/// `VegetationBlock`).
fn fruit_ground(srv: &mut TestServer, pos: BlockPos) {
    set(srv, pos, named("minecraft:grass_block"));
}

#[test]
fn random_tick_grows_one_age_at_a_time_then_plants_the_fruit() {
    let (mut srv, _c) = boot();
    let cell = BlockPos::new(2, 201, 0);
    plant_stem(&mut srv, cell, "minecraft:melon_stem", 0);
    // All four horizontal fruit cells: air over grass.
    for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
        fruit_ground(&mut srv, BlockPos::new(2 + dx, 200, dz));
    }

    // `isRandomlyTicking` is the registration's `randomTicks()` flag
    // (`Blocks` — `StemBlock` has no override), true at
    // every age: the mature stem keeps rolling for its fruit.
    assert!(state_at(&srv, cell).physics().randomly_ticking, "age 0 ticks");
    assert!(
        named("minecraft:melon_stem").with_property("age", "7").unwrap().physics().randomly_ticking,
        "age 7 ticks too"
    );

    // Growth: speed 4.0 → `(int)(25.0F / 4.0) + 1` = 7, so one step is due
    // well inside 500 random ticks (p(no step) ~ 5e-33).
    for age in 0..7u32 {
        for _ in 0..500 {
            random_tick(&mut srv, cell);
            if age_at(&srv, cell) != age {
                break;
            }
        }
        assert_eq!(age_at(&srv, cell), age + 1, "age {age} grows to {} one step", age + 1);
    }

    // At age 7 the same roll plants the fruit on a random horizontal
    // neighbour and converts the stem (`StemBlock`).
    for _ in 0..500 {
        random_tick(&mut srv, cell);
        if state_at(&srv, cell).block().name() != "minecraft:melon_stem" {
            break;
        }
    }
    let grown = state_at(&srv, cell);
    assert_eq!(grown.block().name(), "minecraft:attached_melon_stem", "the stem attaches");
    let facing = grown.property("facing").expect("facing");
    let (dx, dz) = match facing {
        "east" => (1, 0),
        "west" => (-1, 0),
        "south" => (0, 1),
        "north" => (0, -1),
        other => panic!("horizontal facing, got {other}"),
    };
    assert_eq!(
        state_at(&srv, BlockPos::new(2 + dx, 201, dz)).block().name(),
        "minecraft:melon",
        "the fruit lands in the facing cell"
    );

    // The pumpkin twin plants its fruit the same way.
    let cell = BlockPos::new(6, 201, 0);
    plant_stem(&mut srv, cell, "minecraft:pumpkin_stem", 7);
    for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
        fruit_ground(&mut srv, BlockPos::new(6 + dx, 200, dz));
    }
    for _ in 0..500 {
        random_tick(&mut srv, cell);
        if state_at(&srv, cell).block().name() != "minecraft:pumpkin_stem" {
            break;
        }
    }
    let grown = state_at(&srv, cell);
    assert_eq!(grown.block().name(), "minecraft:attached_pumpkin_stem");
    let facing = grown.property("facing").expect("facing");
    let (dx, dz) = match facing {
        "east" => (1, 0),
        "west" => (-1, 0),
        "south" => (0, 1),
        "north" => (0, -1),
        other => panic!("horizontal facing, got {other}"),
    };
    assert_eq!(
        state_at(&srv, BlockPos::new(6 + dx, 201, dz)).block().name(),
        "minecraft:pumpkin",
        "the pumpkin lands in the facing cell"
    );
}

#[test]
fn mature_stem_without_a_plantable_neighbour_stays_free() {
    let (mut srv, _c) = boot();
    let cell = BlockPos::new(2, 201, 0);
    plant_stem(&mut srv, cell, "minecraft:melon_stem", 7);
    // Every horizontal cell is solid: the fruit roll never lands
    // (`StemBlock` air + `fruit_support_blocks` gate).
    for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
        set(&mut srv, BlockPos::new(2 + dx, 201, dz), named("minecraft:stone"));
        set(&mut srv, BlockPos::new(2 + dx, 200, dz), named("minecraft:stone"));
    }
    for _ in 0..200 {
        random_tick(&mut srv, cell);
    }
    assert_eq!(state_at(&srv, cell).block().name(), "minecraft:melon_stem", "no fruit cell, no attach");
}

#[test]
fn bonemeal_bumps_age_and_the_age_seven_step_plants_fruit() {
    let (mut srv, _c) = boot();
    let level = LevelId::OVERWORLD;

    // `performBonemeal` (`StemBlock`): one meal adds 2..=5.
    let cell = BlockPos::new(2, 201, 0);
    plant_stem(&mut srv, cell, "minecraft:melon_stem", 0);
    assert!(bonemeal::grow_crop(&mut srv.server, level, cell), "age 0 is a target");
    let step = age_at(&srv, cell);
    assert!((2..=5).contains(&step), "one meal adds 2..=5, got {step}");

    // `isValidBonemealTarget`: age 7 is not a target — the
    // call returns false and nothing changes.
    let ripe = BlockPos::new(4, 201, 0);
    plant_stem(&mut srv, ripe, "minecraft:pumpkin_stem", 7);
    for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
        set(&mut srv, BlockPos::new(4 + dx, 201, dz), named("minecraft:stone"));
    }
    assert!(!bonemeal::grow_crop(&mut srv.server, level, ripe), "age 7 is no target");
    assert_eq!(state_at(&srv, ripe).block().name(), "minecraft:pumpkin_stem");

    // The `age == 7` meal fires one immediate `randomTick`
    // (`StemBlock`): over a 15x15 grid of age-6 stems whose
    // four neighbours are all plantable (speed 4.0 → the fruit roll is
    // 1/7 per meal), the planted fruits must land near n/7 = 32 (sd 5.3
    // over 225 cells — assert ±3.6 sd).
    srv.ensure_chunks(BlockPos::new(55, 201, 55), 4);
    for x in 40..70 {
        for z in 40..70 {
            let is_stem_cell = (x % 2 == 0) && (z % 2 == 0);
            let soil = if is_stem_cell {
                named("minecraft:farmland").with_property("moisture", "7").unwrap()
            } else {
                named("minecraft:grass_block")
            };
            let top = if is_stem_cell {
                named("minecraft:melon_stem").with_property("age", "6").unwrap()
            } else {
                BlockState::AIR
            };
            // Glowstone above each stem keeps the `getRawBrightness(pos, 0)
            // >= 9` gate (`StemBlock`) open whatever the terrain
            // does to the sky light; the fruit cells stay clear.
            let above = if is_stem_cell { named("minecraft:glowstone") } else { BlockState::AIR };
            set(&mut srv, BlockPos::new(x, 200, z), soil);
            set(&mut srv, BlockPos::new(x, 201, z), top);
            set(&mut srv, BlockPos::new(x, 202, z), above);
        }
    }
    srv.server.overworld_mut().world.tick_light();
    let mut planted = 0;
    for x in (40..70).step_by(2) {
        for z in (40..70).step_by(2) {
            let pos = BlockPos::new(x, 201, z);
            assert!(bonemeal::grow_crop(&mut srv.server, level, pos), "age 6 is a target");
            if state_at(&srv, pos).block().name() == "minecraft:attached_melon_stem" {
                // The `age == 7` meal's immediate `randomTick`
                // (`StemBlock`) planted the fruit at once.
                planted += 1;
            } else {
                assert_eq!(age_at(&srv, pos), 7, "the meal caps at 7");
            }
        }
    }
    assert!((13..=51).contains(&planted), "trailing randomTick plants ~1/7: {planted} of 225 outside [13, 51]");
}

#[test]
fn survives_on_farmland_only_and_pops_when_the_support_leaves() {
    let (mut srv, _c) = boot();
    let floor = BlockPos::new(2, 200, 0);
    let cell = BlockPos::new(2, 201, 0);
    let level = srv.server.overworld().id;

    // `mayPlaceOn` (`StemBlock`): farmland holds
    // (`supports_*_stem`), stone does not.
    set(&mut srv, floor, named("minecraft:farmland"));
    set(&mut srv, cell, named("minecraft:melon_stem"));
    let cell_state = state_at(&srv, cell);
    {
        let ctx = srv.server.level_ctx(level);
        assert!(beichen_world::blocks::can_survive_state(&ctx, cell_state, cell), "survives on farmland");
    }
    set(&mut srv, floor, named("minecraft:stone"));
    let cell_state = state_at(&srv, cell);
    let floor_state = state_at(&srv, floor);
    {
        let ctx = srv.server.level_ctx(level);
        assert!(!beichen_world::blocks::can_survive_state(&ctx, cell_state, cell), "no survival on stone");
        // `VegetationBlock.updateShape` (`VegetationBlock`).
        let out = beichen_world::blocks::update_shape(
            &mut srv.server.level_ctx(level),
            cell,
            cell_state,
            0,
            floor,
            floor_state,
        );
        assert_eq!(out.block().name(), "minecraft:air", "the stem pops");
    }
}

#[test]
fn pick_block_gives_the_seeds() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    let pumpkin = BlockPos::new(2, 201, 0);
    let melon = BlockPos::new(4, 201, 0);
    plant_stem(&mut srv, pumpkin, "minecraft:pumpkin_stem", 3);
    plant_stem(&mut srv, melon, "minecraft:melon_stem", 7);
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // `getCloneItemStack` (`StemBlock`) picks the seed item.
    srv.cmd(&format!("gamemode creative {N}"));
    inventory::handle_pick_item_block(&mut srv.server, eid, pumpkin, false);
    assert!(srv.find_slot(N, "pumpkin_seeds").is_some(), "pick block gives pumpkin_seeds");
    inventory::handle_pick_item_block(&mut srv.server, eid, melon, false);
    assert!(srv.find_slot(N, "melon_seeds").is_some(), "pick block gives melon_seeds");
}
