//! `CocoaBlock` (`CocoaBlock`) — the jungle-log pod: placement facing
//! the nearest-looking horizontal support (`getStateForPlacement`,
//! NOT the dispenser-style opposite), `canSurvive` (the FACING cell is
//! `#supports_cocoa`), the inline pop on losing it (`updateShape`),
//! the 1/5 `randomTick` age ladder (`MAX_AGE` 2) and the bonemeal
//! triple (`isValidBonemealTarget` = `AGE < 2`,
//! `performBonemeal` = a plain +1 step).

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::{state_for_placement, PlaceContext};
use mc_data::block::Block;
use mc_data::item::Item;
use mc_data::math::BlockPos;

const N: &str = "CocoaBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> mc_data::block::BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn age_at(srv: &TestServer, pos: BlockPos) -> u32 {
    state_at(srv, pos).property("age").and_then(|a| a.parse().ok()).unwrap_or(0)
}

fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = srv.server.overworld().world.block_state(pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

fn count_drops(srv: &TestServer, name: &str) -> usize {
    use beichen_player::entity::store::EntData;
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == name))
        .count()
}

fn placement_ctx(pos: BlockPos, yaw: f32) -> PlaceContext {
    PlaceContext {
        pos,
        clicked_pos: pos,
        replacing_clicked: true,
        clicked_face: beichen_world::blocks::dir::UP,
        cursor: (0.5, 0.0, 0.5),
        yaw,
        x_rot: 0.0,
        item: Item::from_name("minecraft:cocoa_beans").expect("cocoa_beans item"),
        block: Block::from_name("minecraft:cocoa").expect("cocoa"),
        secondary_use: false,
    }
}

#[test]
fn placement_faces_the_nearest_looking_jungle_log() {
    let (mut srv, _c) = boot();
    // yaw 0 looks SOUTH (the dripleaf placement test's convention), so the
    // first horizontal `getNearestLookingDirections()` entry is SOUTH.
    // A jungle log SOUTH of the pod supports it: FACING = SOUTH — pointing
    // AT the log, not the opposite (the dispenser pattern would give NORTH).
    srv.cmd("setblock 2 200 0 minecraft:stone");
    srv.cmd("setblock 2 201 1 minecraft:jungle_log[axis=y]");
    srv.tick_n(1);
    let mut lc = srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD);
    let st = state_for_placement(&mut lc, &placement_ctx(BlockPos::new(2, 201, 0), 0.0)).expect("supported");
    assert_eq!(st.property("facing"), Some("south"), "FACING points at the log");

    // Without any supporting log around the cell, the use fizzles
    // (`getStateForPlacement` returns null).
    let none = state_for_placement(&mut lc, &placement_ctx(BlockPos::new(6, 201, 0), 0.0));
    assert!(none.is_none(), "no jungle support, no pod");
}

#[test]
fn support_loss_pops_the_pod_and_drops_its_beans() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 4 201 3 minecraft:jungle_log[axis=y]");
    srv.cmd("setblock 4 201 2 minecraft:cocoa[facing=south,age=2]");
    c.sync(&mut srv, 2);
    assert_eq!(state_at(&srv, BlockPos::new(4, 201, 2)).block().name(), "minecraft:cocoa", "supported");

    // `updateShape`: the FACING neighbour going away pops AIR inline.
    srv.cmd("setblock 4 201 3 minecraft:air");
    assert!(state_at(&srv, BlockPos::new(4, 201, 2)).is_air(), "popped in the same update");
    c.sync(&mut srv, 2);
    // `blocks/cocoa.json` pays beans by age (age 2 → 3 beans).
    let beans = count_drops(&srv, "minecraft:cocoa_beans");
    assert!((1..=3).contains(&beans), "age 2 pays beans, got {beans}");
}

#[test]
fn randomtick_steps_the_age_one_at_a_time_then_stops() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 6 201 3 minecraft:jungle_log[axis=y]");
    srv.cmd("setblock 6 201 2 minecraft:cocoa[facing=south,age=0]");
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    srv.cmd("gamerule random_tick_speed 0");

    // `isRandomlyTicking` = `age < 2`.
    assert!(state_at(&srv, BlockPos::new(6, 201, 2)).physics().randomly_ticking, "age 0 ticks");
    assert!(
        !named("minecraft:cocoa", "age", "2").physics().randomly_ticking,
        "MAX_AGE 2 never ticks"
    );

    // `randomTick`: a 1/5 roll per tick, one age step each.
    let pos = BlockPos::new(6, 201, 2);
    for want in 1..=2u32 {
        let mut ticks = 0;
        while age_at(&srv, pos) != want {
            random_tick(&mut srv, pos);
            ticks += 1;
            assert!(ticks < 400, "age {want} never reached");
        }
    }
    for _ in 0..50 {
        random_tick(&mut srv, pos);
    }
    assert_eq!(age_at(&srv, pos), 2, "age caps at MAX_AGE 2");
}

#[test]
fn bonemeal_adds_one_step_while_below_max_age() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 8 201 3 minecraft:jungle_log[axis=y]");
    srv.cmd("setblock 8 201 2 minecraft:cocoa[facing=south,age=0]");
    srv.cmd("setblock 10 201 3 minecraft:jungle_log[axis=y]");
    srv.cmd("setblock 10 201 2 minecraft:cocoa[facing=south,age=2]");
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "bone_meal", 4);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);

    // `performBonemeal`: exactly AGE + 1 per meal.
    c.place(&mut srv, BlockPos::new(8, 201, 2), 1);
    c.sync(&mut srv, 3);
    assert_eq!(age_at(&srv, BlockPos::new(8, 201, 2)), 1, "one step per meal");
    c.place(&mut srv, BlockPos::new(8, 201, 2), 1);
    c.sync(&mut srv, 3);
    assert_eq!(age_at(&srv, BlockPos::new(8, 201, 2)), 2, "second meal reaches MAX_AGE");

    // At MAX_AGE the meal is no target (`isValidBonemealTarget`).
    let before = srv.count_item(N, "bone_meal");
    c.place(&mut srv, BlockPos::new(10, 201, 2), 1);
    c.sync(&mut srv, 3);
    assert_eq!(age_at(&srv, BlockPos::new(10, 201, 2)), 2, "max-age pod is no target");
    assert_eq!(srv.count_item(N, "bone_meal"), before, "non-target PASSes");
}

fn named(name: &str, key: &str, value: &str) -> mc_data::block::BlockState {
    Block::from_name(name).expect(name).default_state().with_property(key, value).unwrap()
}
