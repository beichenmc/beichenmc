//! `LevelChunk.setBlockState` (LevelChunk): `affectNeighborsAfterRemoval` runs on the old block when it changes
//! or when the new block is a rail (`newBlock instanceof BaseRailBlock`), under a neighbour-updating write. The old rail's
//! removal hook pulses the rail's own cell and, for a non-plain rail (not the plain `rail`), the cell below (`BaseRailBlock`).
//!
//! The rail below is `powered_rail` in both states, so the block does not change: only the rail gate reaches the pulse. The
//! lamp sits beside the cell below the rail, not beside the rail, so the write's own neighbour update never reaches it. Its
//! redstone block was removed silently, so it is stale-lit until the pulse recomputes it.

use beichen_testkit::TestServer;
use beichen_world::blocks::set;
use beichen_world::update::flags;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

fn state(name: &str) -> BlockState {
    Block::from_name(name)
        .map(|b| b.default_state())
        .unwrap_or_else(|| panic!("block {name}"))
}

/// A raw write with no neighbour update (the flag-2 write).
fn silent_set(srv: &mut TestServer, pos: BlockPos, st: BlockState) {
    assert!(srv.server.overworld_mut().world.set_block(pos, st), "write at {pos:?}");
}

fn lit(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server.overworld().world.block_state(pos).property("lit") == Some("true")
}

#[test]
fn rail_shape_change_under_a_neighbour_write_pulses_the_cell_below() {
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    let lvl = srv.server.overworld().id;
    let rail = BlockPos::new(0, 202, 0);
    let below = BlockPos::new(0, 201, 0);
    let lamp = BlockPos::new(1, 201, 0);
    let source = BlockPos::new(2, 201, 0);

    let unpowered_rail = |shape: &str| set(set(state("minecraft:powered_rail"), "shape", shape), "powered", "false");
    silent_set(&mut srv, rail, unpowered_rail("east_west"));
    silent_set(&mut srv, below, state("minecraft:stone"));
    silent_set(&mut srv, lamp, set(state("minecraft:redstone_lamp"), "lit", "true"));
    silent_set(&mut srv, source, state("minecraft:redstone_block"));
    silent_set(&mut srv, source, BlockState::AIR);
    assert!(lit(&srv, lamp), "the lamp starts stale-lit");

    // A neighbour-updating write changes the rail's shape with the block unchanged.
    let changed = srv
        .server
        .set_block(lvl, rail, unpowered_rail("north_south"), flags::UPDATE_ALL);
    assert!(changed.is_some(), "the rail write lands");
    srv.tick_n(10);
    assert!(
        !lit(&srv, lamp),
        "the old rail's pulse (BaseRailBlock.affectNeighborsAfterRemoval) must reach the cell below's neighbours"
    );
}
