//! `ConcretePowderBlock.updateShape` (ConcretePowderBlock): when `touchesLiquid` (ConcretePowderBlock)
//! holds, the powder hardens to its concrete on a shape update; otherwise it keeps its falling shape. A powder beside water
//! hardens on the next shape update (the block above changing sends it an UP update). Vanilla has no `neighborChanged` for it.

use beichen_testkit::TestServer;
use beichen_world::update::flags;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

fn state(name: &str) -> BlockState {
    Block::from_name(name)
        .map(|b| b.default_state())
        .unwrap_or_else(|| panic!("block {name}"))
}

fn name_of(srv: &TestServer, pos: BlockPos) -> &'static str {
    srv.server.overworld().world.block_state(pos).block().name()
}

#[test]
fn concrete_powder_beside_water_hardens_on_a_shape_update() {
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    let lvl = srv.server.overworld().id;
    let powder = BlockPos::new(0, 201, 0);
    let water = BlockPos::new(1, 201, 0);
    let above = BlockPos::new(0, 202, 0);

    assert!(srv.server.overworld_mut().world.set_block(water, state("minecraft:water")));
    assert!(srv.server.overworld_mut().world.set_block(powder, state("minecraft:pink_concrete_powder")));
    assert_eq!(name_of(&srv, powder), "minecraft:pink_concrete_powder", "the powder is placed");

    // A physics write above the powder sends it an UP shape update.
    srv.server.set_block(lvl, above, state("minecraft:stone"), flags::UPDATE_ALL);
    srv.tick_n(2);
    assert_eq!(
        name_of(&srv, powder),
        "minecraft:pink_concrete",
        "the powder hardens when water touches it (ConcretePowderBlock)"
    );
}
