//! `ItemEntity.mergeWithNeighbours` (`ItemEntity`) on a crowded level: a fight's drops are hundreds of
//! moving items among thousands of other entities. The merge gate must cost the items around each item, not
//! items x entities per tick. The test prints the mean tick time (`--nocapture`) and checks that the crowd merged.

use std::time::{Duration, Instant};

use beichen_testkit::TestServer;
use mc_data::math::Vec3;

const ITEMS: usize = 500;
const OTHER_ENTITIES: usize = 2000;
const TICKS: u32 = 60;

#[test]
fn crowded_level_merges_moving_items_and_reports_tick_cost() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let level = srv.server.overworld().id;

    // Non-item entities inside the pinned platform chunks: 2000 markers on a 45 x 45 lattice.
    for i in 0..OTHER_ENTITIES {
        let x = (i % 45) as f64 * 0.6 - 13.0;
        let z = (i / 45) as f64 * 0.6 - 13.0;
        srv.summon_plain("minecraft:marker", x, 201.0, z);
    }

    // 500 stones dropped 30 blocks up over a 25 x 20 block area: they fall through the crowd and merge where they
    // share a block column.
    let stone = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    for i in 0..ITEMS {
        let x = (i % 25) as f64 + 0.5 - 12.0;
        let z = (i / 25) as f64 + 0.5 - 10.0;
        beichen_server::gameplay::entities::spawn_item_entity(
            &mut srv.server,
            level,
            Vec3::new(x, 230.0, z),
            stone.clone(),
        )
        .expect("item");
    }
    let spawned = srv.item_entities().len();
    assert_eq!(spawned, ITEMS);

    let mut total = Duration::ZERO;
    for _ in 0..TICKS {
        let started = Instant::now();
        srv.tick();
        total += started.elapsed();
    }
    let left = srv.item_entities().len();
    eprintln!(
        "item_merge_scan: {ITEMS} moving items, {OTHER_ENTITIES} other entities: {:.3} ms per tick over {TICKS} ticks; items {spawned} -> {left}",
        total.as_secs_f64() * 1000.0 / f64::from(TICKS)
    );
    assert!(left < spawned, "crowded items merged: {spawned} -> {left}");
}
