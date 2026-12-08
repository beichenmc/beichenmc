//! `AttachedStemBlock` (`AttachedStemBlock`) — when the fruit the
//! stem is attached to goes away (any non-fruit block in the `facing` cell),
//! the attached stem becomes its free `StemBlock` at `AGE = 7`
//! (`trySetValue(StemBlock.AGE, 7)`); otherwise it pops to air when the
//! support block below leaves (`VegetationBlock.updateShape` +
//! `mayPlaceOn`, `AttachedStemBlock`). Middle-click picks the
//! seed (`getCloneItemStack`).

use beichen_server::gameplay::inventory;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "StemBot";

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

#[test]
fn fruit_removal_grows_the_free_stem_and_support_loss_pops_it() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);

    // (2,201,1) attached melon stem (default `facing = north`) with its
    // melon in the facing cell (2,201,0); the pumpkin twin at x=4.
    for x in [2, 4] {
        srv.cmd(&format!("setblock {x} 200 0 minecraft:grass_block"));
        srv.cmd(&format!("setblock {x} 200 1 minecraft:grass_block"));
        srv.cmd(&format!("setblock {x} 201 0 minecraft:{}", if x == 2 { "melon" } else { "pumpkin" }));
        srv.cmd(&format!(
            "setblock {x} 201 1 minecraft:attached_{}_stem",
            if x == 2 { "melon" } else { "pumpkin" }
        ));
    }
    // Support-loss cell: fruit + attached pumpkin stem on a diggable
    // support (6,200,1).
    srv.cmd("setblock 6 200 1 minecraft:grass_block");
    srv.cmd("setblock 6 201 0 minecraft:pumpkin");
    srv.cmd("setblock 6 201 1 minecraft:attached_pumpkin_stem");
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // Fruit still there: the stem stays attached (any update while the
    // fruit is present falls through to the survival check, which passes).
    assert_eq!(state_at(&srv, BlockPos::new(2, 201, 1)).block().name(), "minecraft:attached_melon_stem");
    assert_eq!(state_at(&srv, BlockPos::new(4, 201, 1)).block().name(), "minecraft:attached_pumpkin_stem");

    // Pick block returns the seeds (`getCloneItemStack`) — `addAndPickItem`
    // grants the fresh stack in creative only (`tryPickItem`).
    srv.cmd(&format!("gamemode creative {N}"));
    inventory::handle_pick_item_block(&mut srv.server, eid, BlockPos::new(2, 201, 1), false);
    assert!(srv.find_slot(N, "melon_seeds").is_some(), "pick block gives melon_seeds");
    inventory::handle_pick_item_block(&mut srv.server, eid, BlockPos::new(4, 201, 1), false);
    assert!(srv.find_slot(N, "pumpkin_seeds").is_some(), "pick block gives pumpkin_seeds");

    // Removing the melon converts the stem to `melon_stem` with age = 7.
    srv.cmd("setblock 2 201 0 minecraft:air");
    srv.tick_n(2);
    let grown = state_at(&srv, BlockPos::new(2, 201, 1));
    assert_eq!(grown.block().name(), "minecraft:melon_stem", "melon removal converts the stem");
    assert_eq!(grown.property("age"), Some("7"), "converted stem is fully grown");

    // Same for the pumpkin twin.
    srv.cmd("setblock 4 201 0 minecraft:air");
    srv.tick_n(2);
    let grown = state_at(&srv, BlockPos::new(4, 201, 1));
    assert_eq!(grown.block().name(), "minecraft:pumpkin_stem");
    assert_eq!(grown.property("age"), Some("7"));

    // Losing the support below pops the attached stem to air even while the
    // fruit is still there (`VegetationBlock.updateShape`).
    srv.cmd("setblock 6 200 1 minecraft:air");
    srv.tick_n(2);
    assert_eq!(state_at(&srv, BlockPos::new(6, 201, 1)).block().name(), "minecraft:air", "unsupported stem pops");
}
