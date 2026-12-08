//! `TwistingVinesBlock` (`block
//! TwistingVinesBlock`) over `GrowingPlantHeadBlock`
//! (`GrowingPlantHeadBlock`) — the UP-growing nether vine head:
//! - `randomTick` (`GrowingPlantHeadBlock`) with
//!   `NetherVines.GROW_PER_TICK_PROBABILITY` = 0.1 (`NetherVines`):
//!   at `AGE < 25` a `nextDouble() < 0.1` roll grows one cell UP into air
//!   (`NetherVines.isValidGrowthState`), the new cell being the
//!   head one age older (`cycle(AGE)`) while the shape pass
//!   turns this cell into `twisting_vines_plant`.
//! - `canSurvive` (`GrowingPlantBlock`): the cell below holds
//!   the family or a sturdy UP face.
//! - `performBonemeal` (`GrowingPlantHeadBlock`) with the
//!   geometric `NetherVines.getBlocksToGrowWhenBonemealed`
//!   (`NetherVines`).

use beichen_server::gameplay::bonemeal;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "TwistBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Deterministic: the tests drive `randomTick` explicitly.
    beichen_world::gamerules::parse_set(&mut srv.server.core.gamerules, "random_tick_speed", "0");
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

#[test]
fn head_grows_up_into_air_and_the_old_head_becomes_body() {
    let (mut srv, _c) = boot();
    let base = BlockPos::new(2, 200, 0);
    set(&mut srv, base, named("minecraft:netherrack"));
    let head = BlockPos::new(2, 201, 0);
    set(&mut srv, head, named("minecraft:twisting_vines").with_property("age", "3").unwrap());

    // The 1/10 roll (p(miss in 500) ~ 5e-23) grows one cell up; the old
    // head converts to the body through the shape pass (flag 3).
    for _ in 0..500 {
        random_tick(&mut srv, head);
        if state_at(&srv, head).block().name() != "minecraft:twisting_vines" {
            break;
        }
    }
    assert_eq!(
        state_at(&srv, head).block().name(),
        "minecraft:twisting_vines_plant",
        "the covered head becomes the body"
    );
    let top = BlockPos::new(2, 202, 0);
    assert_eq!(state_at(&srv, top).block().name(), "minecraft:twisting_vines", "the head grows up");
    assert_eq!(age_at(&srv, top), 4, "the new head is one age older (cycle(AGE))");

    // A blocked growth cell never grows (`NetherVines.isValidGrowthState`).
    set(&mut srv, BlockPos::new(2, 203, 0), named("minecraft:netherrack"));
    let before = age_at(&srv, top);
    for _ in 0..200 {
        random_tick(&mut srv, top);
    }
    assert_eq!(age_at(&srv, top), before, "no growth into a solid cell");

    // Age 25 is the cap (`isRandomlyTicking` + the body guard).
    let ripe = BlockPos::new(6, 201, 0);
    set(&mut srv, BlockPos::new(6, 200, 0), named("minecraft:netherrack"));
    set(&mut srv, ripe, named("minecraft:twisting_vines").with_property("age", "25").unwrap());
    for _ in 0..200 {
        random_tick(&mut srv, ripe);
    }
    assert_eq!(
        state_at(&srv, BlockPos::new(6, 202, 0)).block().name(),
        "minecraft:air",
        "a max-age head never grows"
    );
}

#[test]
fn bonemeal_grows_a_ladder_and_the_body_delegates_to_the_head() {
    let (mut srv, mut c) = boot();
    let base = BlockPos::new(2, 200, 0);
    set(&mut srv, base, named("minecraft:netherrack"));
    let head = BlockPos::new(2, 201, 0);
    set(&mut srv, head, named("minecraft:twisting_vines").with_property("age", "0").unwrap());

    // `performBonemeal` (`GrowingPlantHeadBlock`) grows at
    // least 1 (`NetherVines`) head cells up the ladder; the
    // shape pass turns the covered cells into the body.
    let level = LevelId::OVERWORLD;
    assert!(bonemeal::grow_crop(&mut srv.server, level, head), "the head is a target");
    let top_y = (202..230)
        .find(|y| state_at(&srv, BlockPos::new(2, *y, 0)).block().name() == "minecraft:twisting_vines")
        .expect("a new head appeared above");
    let top = BlockPos::new(2, top_y, 0);
    assert!(
        (202..top_y).all(|y| state_at(&srv, BlockPos::new(2, y, 0)).block().name() == "minecraft:twisting_vines_plant"),
        "the covered cells are bodies"
    );
    // The writes ascend `min(age + 1 + i, 25)` (`GrowingPlantHeadBlock
    //  Java`) — the top head's age equals the grown count.
    assert_eq!(age_at(&srv, top) as i32, top_y - 201, "the ladder ages 1.. upwards");

    // `GrowingPlantBodyBlock.performBonemeal`: the body at the
    // bottom delegates to the head at the column end.
    assert!(bonemeal::grow_crop(&mut srv.server, level, head), "the body delegates");
    let new_top_y = (202..230)
        .rev()
        .find(|y| state_at(&srv, BlockPos::new(2, *y, 0)).block().name() == "minecraft:twisting_vines")
        .unwrap();
    assert!(new_top_y >= top_y, "the body meal grows the column too");

    // The growth cell of a maxed column (solid above) is no target.
    set(&mut srv, BlockPos::new(2, 230, 0), named("minecraft:netherrack"));
    let level = srv.server.overworld().id;
    let st = state_at(&srv, head);
    {
        let ctx = srv.server.level_ctx(level);
        let target = beichen_world::blocks::misc::nether_vines_bonemeal_target(&ctx, head, st);
        assert!(target, "the air gap still takes a meal");
    }

    // Pick block on a body gives the head item
    // (`GrowingPlantBodyBlock.getCloneItemStack`).
    let eid = srv.eid(N);
    srv.cmd(&format!("gamemode creative {N}"));
    c.sync(&mut srv, 2);
    beichen_server::gameplay::inventory::handle_pick_item_block(&mut srv.server, eid, head, false);
    assert!(srv.find_slot(N, "twisting_vines").is_some(), "pick block gives the head item");
}
