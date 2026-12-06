//! A zombie kills a villager (`Zombie.killedEntity`, `Zombie`;
//! `convertVillagerToZombieVillager`, `Zombie`): on HARD the
//! victim becomes a zombie villager that keeps its `VillagerData`, XP and
//! offers; on EASY nothing converts.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{health, mobs};
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "ZombieKills";

/// The mob's type name and, for a zombie villager, its carried state.
#[derive(Debug)]
struct Row {
    type_name: String,
    kind: String,
    profession: String,
    level: i32,
    xp: i32,
    offers: usize,
    health: f32,
}

fn row(srv: &TestServer, eid: i32) -> Option<Row> {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let (kind, profession, level, xp, offers) = match &mob.variant {
        MobVariant::Villager { kind, profession, level, xp, offers, .. }
        | MobVariant::ZombieVillager { kind, profession, level, xp, offers, .. } => {
            (kind.clone(), profession.clone(), *level, *xp, offers.len())
        }
        _ => (String::new(), String::new(), 0, 0, 0),
    };
    Some(Row {
        type_name: mob.type_name().to_string(),
        kind,
        profession,
        level,
        xp,
        offers,
        health: mob.living.health,
    })
}

/// `LivingEntity.hurt` with the zombie as the source entity (a melee kill).
fn zombie_kills(srv: &mut TestServer, victim: i32, zombie: i32) {
    let src = health::mk_simple_source("minecraft:mob_attack");
    mobs::hurt_mob(&mut srv.server, victim, &src, 100.0, Some(zombie));
}

#[test]
fn a_zombie_kill_on_hard_converts_the_villager_and_keeps_its_state() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("difficulty hard");
    let villager = srv.summon_eid(
        "minecraft:villager",
        2.0,
        201.0,
        2.0,
        "{VillagerData:{type:\"minecraft:taiga\",profession:\"minecraft:librarian\",level:2},VillagerDataFinalized:1b,Xp:40}",
    );
    // `{}` skips `finalizeSpawn`: a baby chicken jockey would still kill, but the
    // test reads the zombie's own state after the conversion.
    let zombie = srv.summon_eid("minecraft:zombie", 3.0, 201.0, 3.0, "{}");

    zombie_kills(&mut srv, villager, zombie);

    let after = row(&srv, villager).expect("the victim's entity still exists");
    assert_eq!(after.type_name, "minecraft:zombie_villager", "the victim is converted in place");
    assert_eq!(after.kind, "minecraft:taiga", "the type carries over");
    assert_eq!(after.profession, "minecraft:librarian", "the profession carries over");
    assert_eq!(after.level, 2, "the level carries over");
    assert_eq!(after.xp, 40, "the XP carries over");
    assert!(after.offers > 0, "the offers are copied (`getOffers().copy()` builds them first)");
    assert!(after.health > 0.0, "the converted zombie villager is alive");
}

#[test]
fn a_zombie_kill_on_easy_does_not_convert_the_villager() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("difficulty easy");
    let villager = srv.summon_eid("minecraft:villager", 2.0, 201.0, 2.0, "");
    // `{}` skips `finalizeSpawn`: a baby chicken jockey would still kill, but the
    // test reads the zombie's own state after the conversion.
    let zombie = srv.summon_eid("minecraft:zombie", 3.0, 201.0, 3.0, "{}");

    zombie_kills(&mut srv, villager, zombie);

    let after = row(&srv, villager).expect("the victim's entity is still listed while it dies");
    assert_eq!(after.type_name, "minecraft:villager", "`Zombie.killedEntity` converts only on NORMAL and HARD");
}
