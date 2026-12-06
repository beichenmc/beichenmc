//! `ServerLevel.updateNeighboursOnBlockSet` (`ServerLevel`) after a write that sends no neighbour update,
//! as `/setblock` does (`SetBlockCommand`, flag 2): the old block's `affectNeighborsAfterRemoval(this, pos, false)`
//! runs. A powered floor lever's removal pulses the cell in front of its attachment (`LeverBlock`), so the
//! lamp beyond the stone support is reached only through that pulse. Its redstone block was removed silently, so it is
//! stale-lit until a neighbour update recomputes it.
//!
//! Setup and the silent removals are raw `World::set_block` writes (no neighbour update, like flag 2), as the Meetups
//! pedestal test does; the pulse under test is `Server::update_neighbours_on_block_set`.

use beichen_testkit::TestServer;
use beichen_world::blocks::set;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

fn state(name: &str) -> BlockState {
    Block::from_name(name)
        .map(|b| b.default_state())
        .unwrap_or_else(|| panic!("block {name}"))
}

/// A raw write with no neighbour update (the flag-2 write), returning the replaced state.
fn silent_set(srv: &mut TestServer, pos: BlockPos, st: BlockState) -> BlockState {
    let old = srv.server.overworld().world.block_state(pos);
    assert!(srv.server.overworld_mut().world.set_block(pos, st), "write at {pos:?}");
    old
}

fn lit(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server.overworld().world.block_state(pos).property("lit") == Some("true")
}

#[test]
fn setblock_removal_of_a_powered_lever_pulses_the_cell_past_its_support() {
    let mut srv = TestServer::new().expect("boot vanilla");
    // The platform is what makes the chunk tick, so the lamp's scheduled off tick runs (as in `redstone_lamp.rs`).
    srv.setup_platform();
    let lvl = srv.server.overworld().id;
    let support = BlockPos::new(0, 201, 0);
    let lever = BlockPos::new(0, 202, 0);
    let lamp = BlockPos::new(1, 201, 0);
    let source = BlockPos::new(2, 201, 0);

    silent_set(&mut srv, support, state("minecraft:stone"));
    silent_set(
        &mut srv,
        lever,
        set(set(state("minecraft:lever"), "face", "floor"), "powered", "true"),
    );
    silent_set(&mut srv, source, state("minecraft:redstone_block"));
    silent_set(&mut srv, lamp, set(state("minecraft:redstone_lamp"), "lit", "true"));
    // The source goes with no neighbour update, so the lamp keeps its stale lit state.
    silent_set(&mut srv, source, BlockState::AIR);
    assert!(lit(&srv, lamp), "the lamp starts stale-lit");

    // `/setblock` writes air with no neighbour update, then the command's pulse runs (`SetBlockCommand`).
    let old = silent_set(&mut srv, lever, BlockState::AIR);
    srv.server.update_neighbours_on_block_set(lvl, lever, old);
    srv.tick_n(10);
    assert!(
        !lit(&srv, lamp),
        "the lever's removal pulse (LeverBlock.updateNeighbours, the cell in front of its attachment) must reach the lamp"
    );
}
