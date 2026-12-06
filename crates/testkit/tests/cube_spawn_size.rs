//! A cube mob's finalize size goes through `setSize` (`AbstractCubeMob.setSize`, `AbstractCubeMob`): the box
//! changes with the size and the feet stay where they spawned, and a magma cube's ARMOR is `size * 3`
//! (`MagmaCube`). The size is rolled at finalize (`AbstractCubeMob.setSpawnSize`), so each cube
//! checks its own size.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::summon_mob;
use beichen_testkit::TestServer;
use beichen_world::LevelId;
use mc_data::math::Vec3;

#[test]
fn a_natural_magma_cube_keeps_its_feet_and_gets_armor_for_its_size() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    for x in [3.5, 4.5, 5.5, 6.5, 7.5, 8.5] {
        let eid = summon_mob(&mut srv.server, LevelId(0), "minecraft:magma_cube", Vec3::new(x, 201.0, 0.5)).expect("a magma cube");
        let e = srv.server.entity_of(eid).expect("magma cube");
        let EntData::Mob(m) = &e.data else { panic!("a mob") };
        let size = match m.variant {
            MobVariant::MagmaCube { size, .. } => size,
            _ => panic!("not a magma cube"),
        };
        assert!((e.feet_pos().y - 201.0).abs() < 1e-6, "size {size}: the feet stay at the spawn height, got {}", e.feet_pos().y);
        assert_eq!(m.living.attributes.base_value("armor"), (size * 3) as f64, "MagmaCube.setSize gives ARMOR size*3 (MagmaCube)");
    }
}
