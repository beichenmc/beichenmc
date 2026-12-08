//! `BambooStalkBlock` (`BambooStalkBlock`) — stalk placement
//! (`getStateForPlacement`: a non-bamboo `supports_bamboo` support
//! grows a `BAMBOO_SAPLING`, bamboo supports propagate `AGE`), random-tick
//! growth with the leaves stages (`randomTick` over
//! `isRandomlyTicking`, `growBamboo`), the UP `AGE` cycle
//! and support tick (`updateShape` + `tick`), and the
//! bonemeal triple (`isValidBonemealTarget`,
//! `performBonemeal`).

use beichen_server::gameplay::inventory;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::{place, PlaceContext};
use mc_data::math::BlockPos;

const N: &str = "BamStalkBot";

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

fn random_tick_n(srv: &mut TestServer, pos: BlockPos, n: u32) {
    for _ in 0..n {
        let state = srv.server.overworld().world.block_state(pos);
        let level = srv.server.overworld().id;
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
    }
}

/// A `PlaceContext` for the bamboo item writing `pos` (replace-clicked).
fn bamboo_ctx(pos: BlockPos) -> PlaceContext {
    PlaceContext {
        pos,
        clicked_pos: pos,
        replacing_clicked: true,
        clicked_face: 1,
        cursor: (0.5, 1.0, 0.5),
        yaw: 0.0,
        x_rot: 0.0,
        item: mc_data::item::Item::from_name("minecraft:bamboo").unwrap(),
        block: mc_data::block::Block::from_name("minecraft:bamboo").unwrap(),
        secondary_use: false,
    }
}

#[test]
fn bamboo_stalk_grows_ages_and_survives_per_vanilla() {
    let (mut srv, mut c) = boot();
    for (x, y, b) in [
        (2, 200, "grass_block"),
        (4, 200, "grass_block"),
        (4, 201, "bamboo_sapling"),
        (6, 200, "grass_block"),
        (8, 200, "grass_block"),
        (8, 201, "bamboo[age=1,leaves=small,stage=0]"),
        (10, 200, "grass_block"),
        (12, 200, "grass_block"),
        (12, 201, "bamboo[age=0,leaves=none,stage=0]"),
    ] {
        srv.cmd(&format!("setblock {x} {y} 0 minecraft:{b}"));
    }
    srv.tick_n(2);

    // Placement rules (`getStateForPlacement`) through the
    // `state_for_placement` dispatch: plain soil grows a `BAMBOO_SAPLING`,
    // a sapling below grows a thin stalk (`AGE = 0`), a thick stalk below
    // makes the segment thick, and any fluid refuses the placement.
    let level = srv.server.overworld().id;
    let on_soil = place::get_placement_state(&mut srv.server.level_ctx(level), &bamboo_ctx(BlockPos::new(2, 201, 0)));
    assert_eq!(on_soil.map(|s| s.block().name()), Some("minecraft:bamboo_sapling"), "soil grows a sapling");
    let over_sapling = place::get_placement_state(&mut srv.server.level_ctx(level), &bamboo_ctx(BlockPos::new(4, 202, 0)));
    assert_eq!(over_sapling.map(|s| s.property("age")), Some(Some("0")), "over a sapling: AGE = 0");
    assert_eq!(over_sapling.map(|s| s.block().name()), Some("minecraft:bamboo"));
    let over_thick = place::get_placement_state(&mut srv.server.level_ctx(level), &bamboo_ctx(BlockPos::new(8, 202, 0)));
    assert_eq!(over_thick.map(|s| s.property("age")), Some(Some("1")), "thick below makes the segment thick");
    srv.cmd("setblock 14 201 0 minecraft:water");
    let in_fluid = place::get_placement_state(&mut srv.server.level_ctx(level), &bamboo_ctx(BlockPos::new(14, 201, 0)));
    assert!(in_fluid.is_none(), "a fluid cell refuses the stalk");

    // End to end: the item on plain soil writes the sapling.
    srv.give(N, "bamboo", 8);
    c.hold(&mut srv, "bamboo");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(2, 200, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(state_at(&srv, BlockPos::new(2, 201, 0)).block().name(), "minecraft:bamboo_sapling", "item on soil plants a sapling");

    // `updateShape`: a thicker `BAMBOO` appearing above cycles
    // this cell's `AGE` (`state.cycle(AGE)`).
    srv.cmd("setblock 12 202 0 minecraft:bamboo[age=1,leaves=none,stage=0]");
    srv.tick_n(2);
    assert_eq!(state_at(&srv, BlockPos::new(12, 201, 0)).property("age"), Some("1"), "the UP neighbour cycles AGE");

    // Random-tick growth (`randomTick` → `growBamboo`):
    // height 1 over soil gets `LEAVES = SMALL`, `AGE = 0`, `STAGE = 0`.
    srv.cmd("setblock 6 201 0 minecraft:bamboo[age=0,leaves=none,stage=0]");
    random_tick_n(&mut srv, BlockPos::new(6, 201, 0), 300);
    let seg = state_at(&srv, BlockPos::new(6, 202, 0));
    assert_eq!(seg.block().name(), "minecraft:bamboo", "random tick grows a segment");
    assert_eq!(seg.property("leaves"), Some("small"), "over soil: LEAVES = SMALL");
    assert_eq!(seg.property("age"), Some("0"));
    assert_eq!(seg.property("stage"), Some("0"), "height < 11 keeps STAGE = 0");

    // A `STAGE = 1` stalk never grows (`isRandomlyTicking`).
    srv.cmd("setblock 16 200 0 minecraft:grass_block");
    srv.cmd("setblock 16 201 0 minecraft:bamboo[age=0,leaves=none,stage=1]");
    random_tick_n(&mut srv, BlockPos::new(16, 201, 0), 100);
    assert_eq!(state_at(&srv, BlockPos::new(16, 202, 0)).block().name(), "minecraft:air", "STAGE = 1 stops growing");

    // Bonemeal (`performBonemeal` → `growBamboo`): the
    // leaves cascade — the new top is `LARGE` when the grown-from cell's
    // below already carries leaves, and the cell two below demotes to
    // `NONE`.
    srv.cmd("setblock 8 202 0 minecraft:bamboo[age=1,leaves=small,stage=0]");
    srv.cmd("setblock 8 203 0 minecraft:bamboo[age=0,leaves=small,stage=0]");
    srv.give(N, "bone_meal", 8);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(8, 201, 0), 1);
    c.sync(&mut srv, 4);
    let top = state_at(&srv, BlockPos::new(8, 204, 0));
    assert_eq!(top.block().name(), "minecraft:bamboo", "bonemeal grows the stack");
    assert_eq!(top.property("leaves"), Some("large"), "the new top carries LARGE leaves");
    assert_eq!(state_at(&srv, BlockPos::new(8, 201, 0)).property("leaves"), Some("none"), "two below demotes to NONE");

    // Support loss schedules the delay-1 tick (`updateShape`) and
    // `tick` destroys the stalk with drops.
    srv.cmd("setblock 6 200 0 minecraft:air");
    srv.tick_n(3);
    assert_eq!(state_at(&srv, BlockPos::new(6, 201, 0)).block().name(), "minecraft:air", "unsupported stalk breaks");

    // Middle-click picks bamboo (`getCloneItemStack` default).
    let eid = srv.eid(N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    inventory::handle_pick_item_block(&mut srv.server, eid, BlockPos::new(2, 201, 0), false);
    assert!(srv.find_slot(N, "bamboo").is_some(), "pick block gives bamboo");
}
