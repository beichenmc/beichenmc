//! Farmland trampling (`FarmlandBlock.fallOn`, `FarmlandBlock`): a mob that lands on farmland from more than
//! 1.5 blocks tramples it (the roll is below `fallDistance - 0.5` every time), the farmland becomes dirt, and the mob is
//! pushed up onto the dirt's top (`Block.pushEntitiesUp`, `Block`, `FarmlandBlock`). With
//! `mobGriefing` off the farmland stays and the mob stands on it.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

/// A 3x3 farmland patch at y=201 on a stone floor at y=200 (farmland's top is `201 + 15/16`), with a joined client keeping
/// the chunks loaded (the caller holds it: a dropped client unloads the chunks and the mob stops ticking). Returns the
/// client and the zombie's entity id, dropped from y=204 onto the centre tile.
fn farm_with_zombie(srv: &mut TestServer) -> (FakeClient, i32) {
    let client = FakeClient::connect(srv, "TrampleBot");
    srv.tp("TrampleBot", 0.5, 206.0, 0.5);
    let farmland = mc_data::block::Block::from_name("minecraft:farmland").unwrap();
    let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap();
    for x in -1..=1 {
        for z in -1..=1 {
            srv.server.overworld_mut().world.set_block(BlockPos::new(x, 200, z), stone.default_state());
            srv.server.overworld_mut().world.set_block(BlockPos::new(x, 201, z), farmland.default_state());
        }
    }
    let eid = mobs::summon_mob_raw(&mut srv.server, LevelId::OVERWORLD, "minecraft:zombie", Vec3::new(0.5, 204.0, 0.5))
        .expect("zombie spawns");
    (client, eid)
}

fn block_name_at(srv: &mut TestServer, pos: BlockPos) -> String {
    srv.server.overworld_mut().world.block_state(pos).block().name().to_string()
}

#[test]
fn a_mob_landing_from_a_high_fall_tramples_the_farmland_and_is_pushed_up() {
    let mut srv = TestServer::new().expect("boot");
    let (_client, eid) = farm_with_zombie(&mut srv);
    let centre = BlockPos::new(0, 201, 0);
    let mut ticks = 0;
    while block_name_at(&mut srv, centre) == "minecraft:farmland" {
        srv.tick_n(1);
        ticks += 1;
        assert!(ticks < 120, "the zombie never landed on the farmland");
    }
    assert_eq!(block_name_at(&mut srv, centre), "minecraft:dirt", "the landing turns farmland into dirt");
    // The zombie's feet end on the dirt's top at y=202 (`pushEntitiesUp` lifts it from the farmland's `201 + 15/16`).
    let feet = {
        let e = srv.server.entity_of(eid).expect("zombie still exists");
        assert!(matches!(e.data, EntData::Mob(_)));
        e.feet_pos().y
    };
    assert!((202.0 - 1e-9..202.0 + 1e-3).contains(&feet), "feet {feet} should sit on the dirt top at 202");
}

#[test]
fn farmland_stays_when_mob_griefing_is_off() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("gamerule mob_griefing false");
    let (_client, eid) = farm_with_zombie(&mut srv);
    let centre = BlockPos::new(0, 201, 0);
    let mut landed = false;
    for _ in 0..120 {
        srv.tick_n(1);
        if srv.server.entity_of(eid).is_some_and(|e| e.on_ground) {
            landed = true;
            break;
        }
    }
    assert!(landed, "the zombie lands on the farmland");
    srv.tick_n(5);
    assert_eq!(block_name_at(&mut srv, centre), "minecraft:farmland", "mobGriefing off keeps the farmland");
}
