//! `NeutralMob.addPersistentAngerSaveData` / `readPersistentAngerSaveData` (`NeutralMob`) for an iron golem: the
//! persistent anger end time is saved as `anger_end_time` (`NeutralMob`) and read back from the same key, with the
//! legacy `AngerTime` as the fallback. `IronGolem.addAdditionalSaveData` (`IronGolem`) adds the
//! player-created flag next to it.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::nbt::{EntityLoad, entity_from_nbt, entity_to_nbt};
use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;

#[test]
fn an_iron_golem_keeps_its_persistent_anger_end_time_through_a_save() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("summon minecraft:iron_golem 3.5 201.0 0.5 {NoAI:1b}");
    srv.tick_n(2);
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:iron_golem")
        .map(|e| e.eid)
        .expect("iron golem");
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("golem").data {
        if let MobVariant::IronGolem { anger_end_time, .. } = &mut m.variant {
            *anger_end_time = 9000;
        }
    }

    let tag = entity_to_nbt(srv.server.entity_of(eid).expect("golem"));
    assert!(tag.get("anger_end_time").is_some(), "the anger end time is saved under anger_end_time (NeutralMob)");
    let EntityLoad::Live(loaded) = entity_from_nbt(&tag) else {
        panic!("a golem reloads live");
    };
    let EntData::Mob(mob) = &loaded.data else { panic!("not a mob") };
    match mob.variant {
        MobVariant::IronGolem { anger_end_time, .. } => {
            assert_eq!(anger_end_time, 9000, "the anger end time reads back from anger_end_time");
        }
        _ => panic!("not an iron golem"),
    }
}

/// `NeutralMob.addPersistentAngerSaveData` also stores `angry_at` (`NeutralMob`): the persistent anger target's
/// UUID is kept through a save, so a golem that was angry at a player stays angry at that player after a restart.
#[test]
fn an_iron_golem_keeps_its_angry_at_uuid_through_a_save() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("summon minecraft:iron_golem 3.5 201.0 0.5 {NoAI:1b}");
    srv.tick_n(2);
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:iron_golem")
        .map(|e| e.eid)
        .expect("iron golem");
    let uuid = uuid::Uuid::from_u128(0x0f0e_0d0c_0b0a_0908_0706_0504_0302_0100);
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("golem").data {
        if let MobVariant::IronGolem { angry_at, .. } = &mut m.variant {
            *angry_at = Some(uuid);
        }
    }

    let tag = entity_to_nbt(srv.server.entity_of(eid).expect("golem"));
    let EntityLoad::Live(loaded) = entity_from_nbt(&tag) else {
        panic!("a golem reloads live");
    };
    let EntData::Mob(mob) = &loaded.data else { panic!("not a mob") };
    match mob.variant {
        MobVariant::IronGolem { angry_at, .. } => {
            assert_eq!(angry_at, Some(uuid), "angry_at reads back from its saved key");
        }
        _ => panic!("not an iron golem"),
    }
}
