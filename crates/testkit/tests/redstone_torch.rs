//! `RedstoneTorchBlock` / `RedstoneWallTorchBlock` (26.3): a torch is the inverse of
//! its input, and it burns out after eight flips within 60 game ticks.
//! - `RedstoneTorchBlock.neighborChanged` arms the 2-tick flip;
//! - `RedstoneTorchBlock.tick`: LIT goes false under the input, true without it;
//! - `isToggledTooFrequently`: the eighth flip burns the torch out for
//!   `RESTART_DELAY` (160) ticks, and the relight is refused until then;
//! - `RedstoneWallTorchBlock.hasNeighborSignal`: a wall torch reads the wall behind it.
//!
//! The standing torch sits at (0,201,0) on the block at (0,200,0). The wall torch
//! sits at (4,201,0), facing east, on the wall at (3,201,0).

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn standing() -> BlockPos {
    BlockPos::new(0, 201, 0)
}

fn lit_at(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).property("lit").unwrap_or("?").to_string()
}

fn place_standing_torch(srv: &mut TestServer) {
    srv.cmd("setblock 0 200 0 minecraft:stone");
    srv.cmd("setblock 0 201 0 minecraft:redstone_torch");
    srv.tick_n(3);
    assert_eq!(lit_at(srv, standing()), "true", "a torch with no input is lit");
}

/// One power flip under the torch: the block below becomes a redstone block.
fn power_support(srv: &mut TestServer) {
    srv.cmd("setblock 0 200 0 minecraft:redstone_block");
    srv.tick_n(3);
}

/// Removes the power again, so the torch relights if it may.
fn unpower_support(srv: &mut TestServer) {
    srv.cmd("setblock 0 200 0 minecraft:stone");
    srv.tick_n(3);
}

#[test]
fn a_powered_torch_goes_out_and_relights_when_the_power_leaves() {
    let mut srv = boot();
    place_standing_torch(&mut srv);

    power_support(&mut srv);
    assert_eq!(
        lit_at(&srv, standing()),
        "false",
        "the powered block under the torch turns it off 2 ticks later"
    );
    unpower_support(&mut srv);
    assert_eq!(lit_at(&srv, standing()), "true", "with no input the torch relights");
}

#[test]
fn a_wall_torch_follows_the_wall_behind_it() {
    let mut srv = boot();
    srv.cmd("setblock 3 201 0 minecraft:stone");
    srv.cmd("setblock 4 201 0 minecraft:redstone_wall_torch[facing=east]");
    srv.tick_n(3);
    let wall_torch = BlockPos::new(4, 201, 0);
    assert_eq!(lit_at(&srv, wall_torch), "true", "an unpowered wall torch is lit");

    srv.cmd("setblock 3 201 0 minecraft:redstone_block");
    srv.tick_n(3);
    assert_eq!(
        lit_at(&srv, wall_torch),
        "false",
        "the powered wall behind it turns the torch off (RedstoneWallTorchBlock.hasNeighborSignal)"
    );
}

#[test]
fn eight_flips_within_three_seconds_burn_the_torch_out_until_the_restart() {
    let mut srv = boot();
    place_standing_torch(&mut srv);

    // Seven full flips: each turn-off is recorded, and each relight is allowed (count < 8).
    for _ in 0..7 {
        power_support(&mut srv);
        unpower_support(&mut srv);
    }
    assert_eq!(lit_at(&srv, standing()), "true", "seven flips do not burn the torch out");

    // The eighth turn-off reaches the limit: the torch burns out and stays dark.
    power_support(&mut srv);
    assert_eq!(lit_at(&srv, standing()), "false", "the eighth flip turns it off");
    unpower_support(&mut srv);
    assert_eq!(lit_at(&srv, standing()), "false", "burnt out: the relight is refused");

    // The RESTART_DELAY tick (160 ticks after the burnout) relights it.
    srv.tick_n(170);
    assert_eq!(lit_at(&srv, standing()), "true", "the restart tick relights it after RESTART_DELAY");
}
