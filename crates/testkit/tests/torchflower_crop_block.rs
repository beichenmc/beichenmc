//! `TorchflowerCropBlock`
//! (`TorchflowerCropBlock`) over
//! `CropBlock`:
//! - `randomTick` (`TorchflowerCropBlock`): a
//!   `random.nextInt(3) != 0` gate (the beetroot-style 2/3 slow third) over
//!   `CropBlock.randomTick` — light 9 + the `getGrowthSpeed` roll
//!   steps `AGE` 0→1, and the age-2 write is the grown
//!   `minecraft:torchflower` block (`getStateForAge`;
//!   `getMaxAge` = 2).
//! - `getBonemealAgeIncrease` = +1 per meal (fixed);
//!   `isValidBonemealTarget` (`CropBlock`).
//! - `getBaseSeedId` = torchflower_seeds (pick block);
//!   `CropBlock.canSurvive` (light 8 + `supports_crops`).

use beichen_server::gameplay::bonemeal;
use beichen_server::gameplay::inventory;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "TorchCropBot";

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

fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = state_at(srv, pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

fn age_at(srv: &TestServer, pos: BlockPos) -> u32 {
    state_at(srv, pos).property("age").unwrap_or("0").parse().unwrap()
}

/// Moist farmland under `pos` plus `torchflower_crop` at `age` (raw writes).
fn plant(srv: &mut TestServer, pos: BlockPos, age: u32) {
    let soil = named("minecraft:farmland").with_property("moisture", "7").unwrap();
    let crop = named("minecraft:torchflower_crop").with_property("age", &age.to_string()).unwrap();
    set(srv, BlockPos::new(pos.x, pos.y - 1, pos.z), soil);
    set(srv, pos, crop);
}

#[test]
fn growth_matures_into_the_torchflower_block_bonemeal_and_seed_pick() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    plant(&mut srv, pos, 0);

    // The 2/3 gate + the growth roll (speed 4.0 → 1/7) = 2/21 per random
    // tick — one step is due well inside 500 (p(miss) ~ 2e-22).
    for _ in 0..500 {
        random_tick(&mut srv, pos);
        if age_at(&srv, pos) != 0 {
            break;
        }
    }
    assert_eq!(age_at(&srv, pos), 1, "age 0 grows to 1");
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:torchflower_crop");

    // The next growth writes the *grown block* (`getStateForAge(2)`,
    // ) instead of an age-2 crop state.
    for _ in 0..500 {
        random_tick(&mut srv, pos);
        if state_at(&srv, pos).block().name() != "minecraft:torchflower_crop" {
            break;
        }
    }
    assert_eq!(
        state_at(&srv, pos).block().name(),
        "minecraft:torchflower",
        "maturity replaces the crop with the torchflower"
    );

    // Bonemeal: a fixed +1 — one meal takes age 0 to 1, the
    // second matures it into the torchflower block.
    let cell = BlockPos::new(6, 201, 0);
    plant(&mut srv, cell, 0);
    assert!(bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, cell), "age 0 is a target");
    assert_eq!(state_at(&srv, cell).block().name(), "minecraft:torchflower_crop");
    assert_eq!(age_at(&srv, cell), 1, "one meal adds exactly 1");
    assert!(bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, cell), "age 1 is a target");
    assert_eq!(
        state_at(&srv, cell).block().name(),
        "minecraft:torchflower",
        "the second meal matures it"
    );
    // The grown torchflower is not a crop target any more.
    assert!(!bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, cell), "the flower is no target");

    // `getBaseSeedId` — pick block gives the seeds.
    let pick = BlockPos::new(4, 201, 0);
    plant(&mut srv, pick, 1);
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    let eid = srv.eid(N);
    srv.cmd(&format!("gamemode creative {N}"));
    inventory::handle_pick_item_block(&mut srv.server, eid, pick, false);
    assert!(srv.find_slot(N, "torchflower_seeds").is_some(), "pick block gives torchflower_seeds");
}
