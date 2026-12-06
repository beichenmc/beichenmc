//! `HangingMossBlock` (`HangingMossBlock`):
//! - `canSurvive`: a moss hangs from a block with a full bottom face,
//!   or from another moss;
//! - `updateShape`: the `tip` property is false while a moss hangs
//!   below, and a moss whose support is removed breaks on the delay-1 tick
//!   (`tick`);
//! - bone meal (`isValidBonemealTarget`, `performBonemeal`)
//!   grows the column into the air under its lowest moss, as a tip.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

const N: &str = "MossBot";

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

fn tip_at(srv: &TestServer, pos: BlockPos) -> Option<&'static str> {
    match state_at(srv, pos).property("tip")? {
        "true" => Some("true"),
        _ => Some("false"),
    }
}

#[test]
fn a_moss_hangs_from_a_full_face_and_only_the_lowest_is_a_tip() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 2 203 0 minecraft:stone");
    assert!(srv.cmd("setblock 2 202 0 minecraft:pale_hanging_moss").contains("Changed"));
    let top = BlockPos::new(2, 202, 0);
    let low = BlockPos::new(2, 201, 0);
    assert_eq!(tip_at(&srv, top), Some("true"), "a lone moss is a tip");

    assert!(srv.cmd("setblock 2 201 0 minecraft:pale_hanging_moss").contains("Changed"));
    assert_eq!(tip_at(&srv, top), Some("false"), "the moss above loses its tip");
    assert_eq!(tip_at(&srv, low), Some("true"), "the lowest moss is the tip");
    assert_eq!(name_at(&srv, low), "minecraft:pale_hanging_moss");
}

#[test]
fn a_moss_breaks_on_the_next_tick_once_its_support_is_gone() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 4 203 0 minecraft:stone");
    assert!(srv.cmd("setblock 4 202 0 minecraft:pale_hanging_moss").contains("Changed"));
    let moss = BlockPos::new(4, 202, 0);
    assert_eq!(name_at(&srv, moss), "minecraft:pale_hanging_moss");

    // `updateShape` schedules the delay-1 tick; `tick` destroys the unsupported moss.
    assert!(srv.cmd("setblock 4 203 0 minecraft:air").contains("Changed"));
    srv.tick_n(3);
    assert_eq!(name_at(&srv, moss), "minecraft:air", "the unsupported moss broke");
}

#[test]
fn bone_meal_grows_the_column_into_the_air_below_its_lowest_moss() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 6 203 0 minecraft:stone");
    assert!(srv.cmd("setblock 6 202 0 minecraft:pale_hanging_moss").contains("Changed"));
    let moss = BlockPos::new(6, 202, 0);
    let grown = BlockPos::new(6, 201, 0);
    assert_eq!(name_at(&srv, grown), "minecraft:air", "the cell under the tip starts as air");

    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "bone_meal", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "bone_meal");
    c.place(&mut srv, moss, 1);
    c.sync(&mut srv, 4);

    assert_eq!(name_at(&srv, grown), "minecraft:pale_hanging_moss", "bone meal grows a moss below the tip");
    assert_eq!(tip_at(&srv, grown), Some("true"), "the new moss is the tip");
    assert_eq!(tip_at(&srv, moss), Some("false"), "the old tip is no longer a tip");
}
