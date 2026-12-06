//! Plain torch floor support (`BaseTorchBlock.updateShape`, `BaseTorchBlock`):
//! `minecraft:torch` is a `BaseTorchBlock` (`TorchBlock`), so losing the block below
//! pops it to air through `updateOrDestroy` → `destroyBlock(pos, true)`
//! (`Block`): the torch drops one item. The name `minecraft:torch` has no
//! underscore before the word, so the `_torch` suffix route must cover it explicitly.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

const N: &str = "TorchBot";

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

fn torch_items(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:torch"))
        .count()
}

#[test]
fn plain_torch_pops_with_a_drop_when_its_floor_goes() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let torch = BlockPos::new(6, 201, 0);
    let _ = srv.cmd("setblock 6 200 0 minecraft:stone");
    let _ = srv.cmd("setblock 6 201 0 minecraft:torch");
    assert_eq!(state_at(&srv, torch).block().name(), "minecraft:torch", "a stone floor keeps the torch");
    let before = torch_items(&srv);
    let _ = srv.cmd("setblock 6 200 0 minecraft:air");
    assert_eq!(state_at(&srv, torch).block().name(), "minecraft:air", "a lost floor pops the torch");
    assert_eq!(torch_items(&srv), before + 1, "the popped torch drops one torch item");
}
