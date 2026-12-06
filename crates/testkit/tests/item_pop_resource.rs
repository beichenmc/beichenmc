//! `Block.popResource` (`Block`): the scatter is added to the block centre, and the item's FEET sit at
//! `y + scatter.y - halfHeight`. The entity keeps its box centre, which is therefore `blockCentre.y + scatter.y`, so a
//! drop from a block stays within a quarter block of that block's centre (scatter in [-0.25, 0.25)).

use beichen_testkit::TestServer;
use mc_data::math::Vec3;

#[test]
fn popped_item_centre_stays_within_the_scatter_of_the_block_centre() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let level = srv.server.overworld().id;
    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    // The block (4, 201, 5) centre; 24 drops cover every scatter sign and size with high probability.
    let centre = Vec3::new(4.5, 201.5, 5.5);
    for _ in 0..24 {
        let eid = beichen_server::gameplay::entities::spawn_item_entity(
            &mut srv.server,
            level,
            centre,
            stack.clone(),
        )
        .expect("item");
        let e = srv.server.entity_of(eid).expect("item entity");
        assert!(
            (e.pos.y - centre.y).abs() <= 0.25 + 1e-9,
            "popResource puts the item's centre at block centre + scatter (|scatter| <= 0.25), got centre {}",
            e.pos.y
        );
    }
}
