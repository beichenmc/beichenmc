//! `Zombie.finalizeSpawn` (`Zombie`): a baby zombie that can have a jockey draws `nextFloat() < 0.05` for a
//! chicken from the nearby free chickens, else `nextFloat() < 0.05` for a new chicken jockey. Over many baby zombies a
//! new chicken jockey appears (about 4.75% of them).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::summon_mob_raw;
use beichen_server::gameplay::spawning::{difficulty_instance, finalize_spawn, GroupData};
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, Vec3};

#[test]
fn baby_zombies_sometimes_ride_a_new_chicken() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    for i in 0..300 {
        // Well apart from each other, so the nearby-chicken search never finds an earlier zombie's chicken.
        let pos = Vec3::new(f64::from(i % 15) * 2.0 - 14.0 + 0.5, 201.0, f64::from(i / 15) * 2.0 - 8.0 + 0.5);
        let zombie = summon_mob_raw(&mut srv.server, LevelId::OVERWORLD, "minecraft:zombie", pos).expect("zombie");
        let block = BlockPos::new(pos.x.floor() as i32, pos.y as i32, pos.z.floor() as i32);
        let difficulty = difficulty_instance(&srv.server, LevelId::OVERWORLD, block);
        let baby_group = GroupData { zombie_baby: true, zombie_can_spawn_jockey: true, ..Default::default() };
        finalize_spawn(&mut srv.server, zombie, &difficulty, Some(baby_group));
    }
    let riding_chickens = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| match &e.data {
            EntData::Mob(m) => matches!(m.variant, MobVariant::Chicken { jockey: true, .. }),
            _ => false,
        })
        .count();
    assert!(riding_chickens > 0, "a baby zombie's 5% draw spawns a chicken jockey (Zombie)");
}
