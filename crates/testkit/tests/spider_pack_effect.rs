//! `Spider.finalizeSpawn` (`Spider`): the first spider of a pack rolls one hard-mode effect for its
//! `SpiderEffectsGroupData`, and every later member of that group takes the same effect.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::summon_mob_raw;
use beichen_server::gameplay::spawning::{difficulty_instance, finalize_spawn, GroupData};
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, Vec3};

fn effect_count(srv: &TestServer, eid: i32) -> usize {
    match &srv.server.entity_of(eid).expect("spider").data {
        EntData::Mob(m) => m.living.effects.len(),
        _ => 0,
    }
}

#[test]
fn a_pack_member_takes_its_group_spider_effect() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("difficulty hard");
    let mut hit = false;
    for i in 0..200 {
        let pos = Vec3::new(f64::from(i % 10) * 2.0 - 10.0 + 0.5, 201.0, f64::from(i / 10) * 2.0 - 8.0 + 0.5);
        let first = summon_mob_raw(&mut srv.server, LevelId::OVERWORLD, "minecraft:spider", pos).expect("spider");
        let block = BlockPos::new(pos.x.floor() as i32, pos.y as i32, pos.z.floor() as i32);
        let difficulty = difficulty_instance(&srv.server, LevelId::OVERWORLD, block);
        let group: Option<GroupData> = finalize_spawn(&mut srv.server, first, &difficulty, None);
        let Some(g) = group else { panic!("a spider's finalize returns its group") };
        if g.spider_effect.is_none() {
            continue;
        }
        // The first spider rolled an effect for its group: a second member joins the group.
        let second = summon_mob_raw(&mut srv.server, LevelId::OVERWORLD, "minecraft:spider", pos).expect("spider");
        finalize_spawn(&mut srv.server, second, &difficulty, Some(g));
        assert_eq!(effect_count(&srv, first), 1, "the first spider holds the rolled effect");
        assert_eq!(effect_count(&srv, second), 1, "a pack member takes its group's effect (Spider)");
        hit = true;
        break;
    }
    assert!(hit, "a hard-mode pack rolled its effect within 200 spawns (10% per spawn)");
}
