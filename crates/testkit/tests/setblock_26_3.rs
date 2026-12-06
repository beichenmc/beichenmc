//! `/setblock` replies and result (`SetBlockCommand`, the
//! English lang keys `commands.setblock.success` and `commands.setblock.failed` in `crates/data/assets/en_us.json`).
//!
//! - A write that lands sends `commands.setblock.success` ("Changed the block at %s, %s, %s") with the block
//!   position's integers, and the command returns 1 (`SetBlockCommand`).
//! - `block.place` returns false when the level refuses the write, and then the command throws
//!   `commands.setblock.failed` ("Could not set the block", `SetBlockCommand`). A write of the
//!   block state a position already holds is refused: `LevelChunk.setBlockState` returns null when
//!   `oldState == state` (`LevelChunk`), and `Level.setBlock` reports that as false.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "SetBlockBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    assert!(c.joined, "{N} did not reach play: {:?}", c.kicked);
    srv.cmd("scoreboard objectives add sb dummy");
    (srv, c)
}

#[test]
fn setblock_reports_the_position_and_returns_one_then_refuses_the_same_state() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(0, 201, 0);

    // `SetBlockCommand`: "Changed the block at 0, 201, 0"; returns 1, stored by `execute store`.
    let out = srv.cmd("execute store result score Tally sb run setblock 0 201 0 minecraft:stone");
    assert_eq!(
        out, "Changed the block at 0, 201, 0",
        "the success line names the position"
    );
    assert_eq!(
        srv.block_name(pos),
        "minecraft:stone",
        "the block was written"
    );
    assert_eq!(
        srv.server.players.scoreboard.score("Tally", "sb").map(|s| s.value),
        Some(1),
        "a successful setblock returns 1 (SetBlockCommand)"
    );

    // Same state again: `LevelChunk.setBlockState` returns null (LevelChunk), so `block.place` is false
    // and the command throws `commands.setblock.failed` (SetBlockCommand). No success line.
    let out = srv.cmd("setblock 0 201 0 minecraft:stone");
    assert_eq!(
        out, "Could not set the block",
        "a no-op write is the failure reply"
    );
    assert_eq!(
        srv.block_name(pos),
        "minecraft:stone",
        "the refused write leaves the block as it was"
    );
}
