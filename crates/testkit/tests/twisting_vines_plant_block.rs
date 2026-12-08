//! `TwistingVinesPlantBlock`
//! (`TwistingVinesPlantBlock`) over
//! `GrowingPlantBodyBlock` (`GrowingPlantBodyBlock`) — the
//! `twisting_vines` body:
//! - `updateShape` (`GrowingPlantBodyBlock`): an
//!   opposite-direction change that breaks `canSurvive` schedules the
//!   delay-1 destroy tick; when the growth-side neighbour stops being
//!   vine-family the body becomes a fresh head with `AGE =
//!   random.nextInt(25)` (`updateHeadAfterConvertedFromBody` over
//!   `GrowingPlantHeadBlock.getStateForPlacement`).
//! - `canSurvive` (`GrowingPlantBlock`): the cell below holds
//!   the family or a sturdy UP face.
//! - `performBonemeal` delegates to the column head;
//!   `getCloneItemStack` picks the head item.

use beichen_server::gameplay::{bonemeal, inventory};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "TwistPlantBot";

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

/// A two-tall column: body at `(x, 201, 0)`, head at `(x, 202, 0)`, rock below.
fn column(srv: &mut TestServer, x: i32) -> BlockPos {
    set(srv, BlockPos::new(x, 200, 0), named("minecraft:netherrack"));
    let body = BlockPos::new(x, 201, 0);
    set(srv, body, named("minecraft:twisting_vines_plant"));
    set(
        srv,
        BlockPos::new(x, 202, 0),
        named("minecraft:twisting_vines").with_property("age", "5").unwrap(),
    );
    body
}

#[test]
fn body_becomes_a_random_age_head_when_the_column_end_leaves() {
    let (mut srv, _c) = boot();
    let body = column(&mut srv, 2);
    let head = BlockPos::new(2, 202, 0);

    // `GrowingPlantBodyBlock.updateShape` (`GrowingPlantBodyBlock`)
    // with a non-family growth-side neighbour: the body becomes a head with
    // `AGE = random.nextInt(25)`.
    let body_state = state_at(&srv, body);
    let level = srv.server.overworld().id;
    let out = beichen_world::blocks::update_shape(
        &mut srv.server.level_ctx(level),
        body,
        body_state,
        1, // UP = the growth direction
        head,
        BlockState::AIR,
    );
    assert_eq!(out.block().name(), "minecraft:twisting_vines", "the body becomes the head");
    let age = out.property("age").unwrap().parse::<u32>().unwrap();
    assert!(age < 25, "the fresh head age is random.nextInt(25), got {age}");

    // A vine-family growth-side neighbour keeps the body a body.
    let body_state = state_at(&srv, body);
    let head_state = state_at(&srv, head);
    let out = beichen_world::blocks::update_shape(
        &mut srv.server.level_ctx(level),
        body,
        body_state,
        1,
        head,
        head_state,
    );
    assert_eq!(out.block().name(), "minecraft:twisting_vines_plant", "family above keeps the body");
}

#[test]
fn survives_on_the_family_or_a_sturdy_face_and_picks_the_head_item() {
    let (mut srv, mut c) = boot();
    let body = column(&mut srv, 2);
    let level = srv.server.overworld().id;

    // The netherrack below holds (`isFaceSturdy(UP)`); a floating body does
    // not (`GrowingPlantBlock.canSurvive`, `GrowingPlantBlock`).
    let body_state = state_at(&srv, body);
    {
        let ctx = srv.server.level_ctx(level);
        assert!(
            beichen_world::blocks::can_survive_state(&ctx, body_state, body),
            "the rock below holds"
        );
    }
    set(&mut srv, BlockPos::new(4, 200, 0), named("minecraft:netherrack"));
    set(&mut srv, BlockPos::new(4, 201, 0), named("minecraft:twisting_vines_plant"));
    set(&mut srv, BlockPos::new(4, 200, 0), BlockState::AIR);
    let floating = BlockPos::new(4, 201, 0);
    let floating_state = state_at(&srv, floating);
    {
        let ctx = srv.server.level_ctx(level);
        assert!(
            !beichen_world::blocks::can_survive_state(&ctx, floating_state, floating),
            "a floating body does not survive"
        );
    }

    // `GrowingPlantBodyBlock.performBonemeal`: the meal on the
    // body grows the column at the head end.
    assert!(bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, body), "the body is a target");
    assert!(
        (203..230).any(|y| state_at(&srv, BlockPos::new(2, y, 0)).block().name() == "minecraft:twisting_vines"),
        "the head grew above the old end"
    );

    // `getCloneItemStack` (`GrowingPlantBodyBlock`).
    let eid = srv.eid(N);
    srv.cmd(&format!("gamemode creative {N}"));
    c.sync(&mut srv, 2);
    inventory::handle_pick_item_block(&mut srv.server, eid, body, false);
    assert!(srv.find_slot(N, "twisting_vines").is_some(), "pick block gives the head item");
}
