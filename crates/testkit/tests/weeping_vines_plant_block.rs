//! `WeepingVinesPlantBlock`
//! (`WeepingVinesPlantBlock`) over
//! `GrowingPlantBodyBlock` (`GrowingPlantBodyBlock`) — the
//! `weeping_vines` body:
//! - `updateShape` (`GrowingPlantBodyBlock`): a growth-side
//!   (DOWN) neighbour that stops being vine-family converts the body to a
//!   fresh head with `AGE = random.nextInt(25)`
//!   (`GrowingPlantHeadBlock`); an opposite-side change that
//!   breaks `canSurvive` schedules the delay-1 destroy tick.
//! - `canSurvive` (`GrowingPlantBlock`): the cell above holds
//!   the family or a sturdy DOWN face.
//! - `getCloneItemStack` picks the head item.

use beichen_server::gameplay::inventory;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "WeepPlantBot";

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

/// Ceiling at y=203 + body at y=202 + head below it at y=201.
fn column(srv: &mut TestServer, x: i32) -> BlockPos {
    set(srv, BlockPos::new(x, 203, 0), named("minecraft:netherrack"));
    let body = BlockPos::new(x, 202, 0);
    set(srv, body, named("minecraft:weeping_vines_plant"));
    set(
        srv,
        BlockPos::new(x, 201, 0),
        named("minecraft:weeping_vines").with_property("age", "5").unwrap(),
    );
    body
}

#[test]
fn body_becomes_a_random_age_head_when_the_end_leaves_and_picks_the_head_item() {
    let (mut srv, mut c) = boot();
    let body = column(&mut srv, 2);
    let head = BlockPos::new(2, 201, 0);

    // Growth-side (DOWN) neighbour leaves: the body becomes a head with
    // `AGE = random.nextInt(25)`.
    let body_state = state_at(&srv, body);
    let level = srv.server.overworld().id;
    let out = beichen_world::blocks::update_shape(
        &mut srv.server.level_ctx(level),
        body,
        body_state,
        0, // DOWN = the growth direction
        head,
        BlockState::AIR,
    );
    assert_eq!(out.block().name(), "minecraft:weeping_vines", "the body becomes the head");
    let age = out.property("age").unwrap().parse::<u32>().unwrap();
    assert!(age < 25, "the fresh head age is random.nextInt(25), got {age}");

    // Family below keeps the body a body.
    let body_state = state_at(&srv, body);
    let head_state = state_at(&srv, head);
    let out = beichen_world::blocks::update_shape(
        &mut srv.server.level_ctx(level),
        body,
        body_state,
        0,
        head,
        head_state,
    );
    assert_eq!(out.block().name(), "minecraft:weeping_vines_plant", "family below keeps the body");

    // `GrowingPlantBlock.canSurvive` (`GrowingPlantBlock`):
    // the ceiling holds; a floating body does not.
    {
        let ctx = srv.server.level_ctx(level);
        assert!(beichen_world::blocks::can_survive_state(&ctx, body_state, body), "the ceiling holds");
    }
    set(&mut srv, BlockPos::new(4, 201, 0), named("minecraft:weeping_vines_plant"));
    let floating = BlockPos::new(4, 201, 0);
    let floating_state = state_at(&srv, floating);
    {
        let ctx = srv.server.level_ctx(level);
        assert!(
            !beichen_world::blocks::can_survive_state(&ctx, floating_state, floating),
            "a floating body does not survive"
        );
    }

    // `getCloneItemStack` (`GrowingPlantBodyBlock`).
    let eid = srv.eid(N);
    srv.cmd(&format!("gamemode creative {N}"));
    c.sync(&mut srv, 2);
    inventory::handle_pick_item_block(&mut srv.server, eid, body, false);
    assert!(srv.find_slot(N, "weeping_vines").is_some(), "pick block gives the head item");
}
