//! `WeepingVinesBlock` (`WeepingVinesBlock`)
//! over `GrowingPlantHeadBlock` (`GrowingPlantHeadBlock`) — the
//! DOWN-growing nether vine head:
//! - `randomTick` (`GrowingPlantHeadBlock`) with
//!   `NetherVines.GROW_PER_TICK_PROBABILITY` = 0.1 (`NetherVines`):
//!   at `AGE < 25` a `nextDouble() < 0.1` roll grows one cell DOWN into air
//!   (`NetherVines.isValidGrowthState`), the new cell being the
//!   head one age older (`cycle(AGE)`) while the shape pass
//!   turns this cell into `weeping_vines_plant`.
//! - `canSurvive` (`GrowingPlantBlock`): the cell above holds
//!   the family or a sturdy DOWN face.
//! - `performBonemeal` (`GrowingPlantHeadBlock`) with the
//!   geometric `NetherVines.getBlocksToGrowWhenBonemealed`
//!   (`NetherVines`).
//!
//! The columns hang from a ceiling at y=205 so the DOWN growth cells stay
//! above the y=200 platform floor.

use beichen_server::gameplay::bonemeal;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "WeepBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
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
fn head_grows_down_into_air_and_the_old_head_becomes_body() {
    let (mut srv, _c) = boot();
    // Ceiling at (2, 205, 0) with the head hanging at (2, 204, 0).
    set(&mut srv, BlockPos::new(2, 205, 0), named("minecraft:netherrack"));
    let head = BlockPos::new(2, 204, 0);
    set(&mut srv, head, named("minecraft:weeping_vines").with_property("age", "3").unwrap());

    // The 1/10 roll grows one cell down; the covered head becomes the body.
    for _ in 0..500 {
        random_tick(&mut srv, head);
        if state_at(&srv, head).block().name() != "minecraft:weeping_vines" {
            break;
        }
    }
    assert_eq!(
        state_at(&srv, head).block().name(),
        "minecraft:weeping_vines_plant",
        "the covered head becomes the body"
    );
    let bottom = BlockPos::new(2, 203, 0);
    assert_eq!(state_at(&srv, bottom).block().name(), "minecraft:weeping_vines", "the head grows down");
    assert_eq!(age_at(&srv, bottom), 4, "the new head is one age older (cycle(AGE))");

    // A blocked growth cell never grows.
    set(&mut srv, BlockPos::new(2, 202, 0), named("minecraft:netherrack"));
    let before = age_at(&srv, bottom);
    for _ in 0..200 {
        random_tick(&mut srv, bottom);
    }
    assert_eq!(age_at(&srv, bottom), before, "no growth into a solid cell");

    // Age 25 is the cap (`isRandomlyTicking` + the body guard).
    set(&mut srv, BlockPos::new(6, 205, 0), named("minecraft:netherrack"));
    let ripe = BlockPos::new(6, 204, 0);
    set(&mut srv, ripe, named("minecraft:weeping_vines").with_property("age", "25").unwrap());
    for _ in 0..200 {
        random_tick(&mut srv, ripe);
    }
    assert_eq!(
        state_at(&srv, BlockPos::new(6, 203, 0)).block().name(),
        "minecraft:air",
        "a max-age head never grows"
    );
}

#[test]
fn bonemeal_grows_a_downward_ladder() {
    let (mut srv, _c) = boot();
    set(&mut srv, BlockPos::new(2, 205, 0), named("minecraft:netherrack"));
    let head = BlockPos::new(2, 204, 0);
    set(&mut srv, head, named("minecraft:weeping_vines").with_property("age", "0").unwrap());

    // The geometric ladder grows downward (stopping at the y=200 floor);
    // the covered cells become the body and the lowest head carries the
    // grown count as its age.
    assert!(bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, head), "the head is a target");
    let bottom_y = (200..204)
        .rev()
        .find(|y| state_at(&srv, BlockPos::new(2, *y, 0)).block().name() == "minecraft:weeping_vines")
        .expect("a new head appeared below");
    let bottom = BlockPos::new(2, bottom_y, 0);
    assert!(
        (bottom_y + 1..204).all(|y| state_at(&srv, BlockPos::new(2, y, 0)).block().name() == "minecraft:weeping_vines_plant"),
        "the covered cells are bodies"
    );
    assert_eq!(age_at(&srv, bottom) as i32, 204 - bottom_y, "the ladder ages 1.. downwards");
}
