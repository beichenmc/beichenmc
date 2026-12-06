//! `Mob.finalizeSpawn` (`Mob` finalizeSpawn): `setLeftHanded(random.nextFloat() < 0.05F)`. The roll is kept on the
//! mob (`LeftHanded`, the metadata bit) rather than dropped.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::summon_mob_raw;
use beichen_server::gameplay::spawning::{difficulty_instance, finalize_spawn};
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, Vec3};

#[test]
fn about_one_spawn_in_twenty_is_left_handed() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    let mut left = 0;
    for i in 0..400 {
        let pos = Vec3::new(f64::from(i % 10) * 2.0 - 10.0 + 0.5, 201.0, f64::from(i / 10 % 8) * 2.0 - 8.0 + 0.5);
        let eid = summon_mob_raw(&mut srv.server, LevelId::OVERWORLD, "minecraft:zombie", pos).expect("zombie");
        let block = BlockPos::new(pos.x.floor() as i32, pos.y as i32, pos.z.floor() as i32);
        let difficulty = difficulty_instance(&srv.server, LevelId::OVERWORLD, block);
        finalize_spawn(&mut srv.server, eid, &difficulty, None);
        if let EntData::Mob(m) = &srv.server.entity_of(eid).expect("zombie").data {
            left += usize::from(m.left_handed);
        }
    }
    assert!(left > 0, "the 5% left-handed roll is kept on the mob (Mob.finalizeSpawn), got {left} of 400");
}
