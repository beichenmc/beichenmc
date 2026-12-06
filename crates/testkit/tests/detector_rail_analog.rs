//! Detector rail (`DetectorRailBlock`): a minecart whose box overlaps the search box (`getSearchBB`,
//! ) presses the rail (`checkPressed`, run from `entityInside` while unpowered). The rail's
//! analog output reads the container minecart on it (`getAnalogOutputSignal`), i.e.
//! `AbstractContainerMenu.getRedstoneSignalFromContainer` (`AbstractContainerMenu`): a full
//! 27-slot chest cart reads floor(1.0 * 14) + 1 = 15.
//!
//! Layout: the detector rail is at `(4,201,5)`, a comparator at `(5,201,5)` faces west and reads it.

use beichen_player::entity::store::EntData;
use beichen_server::server::Server;
use beichen_testkit::TestServer;
use mc_data::math::BlockPos;
use mc_data::item::Item;
use mc_protocol::item::ItemStack;

const COMPARATOR: BlockPos = BlockPos::new(5, 201, 5);
const RAIL: BlockPos = BlockPos::new(4, 201, 5);

fn output(s: &Server) -> i32 {
    s.overworld()
        .world
        .block_entity(COMPARATOR)
        .and_then(|t| t.get_int("OutputSignal"))
        .unwrap_or(0)
}

fn powered(s: &Server) -> bool {
    s.overworld().world.block_state(RAIL).property("powered") == Some("true")
}

#[test]
fn a_detector_rail_is_pressed_by_a_minecart_and_reads_a_full_chest_cart() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 5 201 5 minecraft:comparator[facing=west,mode=compare,powered=false]");
    srv.cmd("setblock 4 201 5 minecraft:detector_rail[shape=north_south,powered=false,waterlogged=false]");
    srv.tick_n(2);
    srv.cmd("summon minecraft:chest_minecart 4.5 201.0 5.5");
    srv.tick_n(2);
    let stone = ItemStack { item: Item::from_name("minecraft:stone").expect("stone"), count: 64, patch: Default::default() };
    let cart = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(&e.data, EntData::Minecart(c) if matches!(c.kind, beichen_player::entity::vehicle::MinecartKind::Chest)))
        .map(|e| e.eid)
        .expect("the chest minecart");
    if let Some(e) = srv.server.overworld_mut().entities.get_mut(cart) {
        if let EntData::Minecart(c) = &mut e.data {
            c.items = vec![stone; 27];
        }
    }
    srv.tick_until("the minecart presses the rail", 40, |s| powered(s));
    assert!(powered(&srv.server), "a minecart in the search box presses the rail (DetectorRailBlock.checkPressed)");
    srv.tick_until("the comparator reads the full cart", 40, |s| output(s) == 15);
    assert_eq!(output(&srv.server), 15, "floor(1.0 * 14) + 1 = 15 (AbstractContainerMenu)");
}
