//! `Piglin.finalizeSpawn` (`Piglin`): a `STRUCTURE` spawn draws neither the 20% baby roll nor the weapon;
//! it stays an adult. Other reasons keep the baby and weapon rolls.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::summon_mob_raw;
use beichen_server::gameplay::spawning::{difficulty_instance, finalize_spawn_for_reason};
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, Vec3};

#[test]
fn a_structure_piglin_is_never_a_baby() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    let mut babies = 0;
    for i in 0..40 {
        let pos = Vec3::new(f64::from(i % 10) * 2.0 - 10.0 + 0.5, 201.0, f64::from(i / 10) * 2.0 - 8.0 + 0.5);
        let eid = summon_mob_raw(&mut srv.server, LevelId::OVERWORLD, "minecraft:piglin", pos).expect("piglin");
        let block = BlockPos::new(pos.x.floor() as i32, pos.y as i32, pos.z.floor() as i32);
        let difficulty = difficulty_instance(&srv.server, LevelId::OVERWORLD, block);
        finalize_spawn_for_reason(&mut srv.server, eid, &difficulty, None, "structure");
        if let EntData::Mob(m) = &srv.server.entity_of(eid).expect("piglin").data {
            if let MobVariant::Piglin { baby, .. } = m.variant {
                babies += usize::from(baby);
            }
        }
    }
    assert_eq!(babies, 0, "a STRUCTURE spawn skips the 20% baby roll (Piglin)");
}
