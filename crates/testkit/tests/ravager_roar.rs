//! `Ravager.roar` (`Ravager`): the victims are the living entities whose box meets the ravager's box grown by
//! 4 on every side (`getEntitiesOfClass(LivingEntity.class, getBoundingBox().inflate(4.0), …)`), and only the four
//! `AbstractIllager`s are spared (a witch is not one). `Ravager.aiStep` runs its roar, attack and stun timers only while
//! alive (`Ravager`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::ravager;
use beichen_testkit::TestServer;

fn setup() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv
}

fn eid_of(srv: &TestServer, type_name: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == type_name)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("a {type_name}"))
}

fn health_of(srv: &TestServer, eid: i32) -> f32 {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.health,
        _ => panic!("not a mob"),
    }
}

#[test]
fn a_roar_hits_a_victim_whose_box_meets_the_reach() {
    let mut srv = setup();
    srv.cmd("summon minecraft:ravager 0.5 201.0 0.5 {NoAI:1b}");
    srv.cmd("summon minecraft:cow 5.5 201.0 0.5 {NoAI:1b}");
    let (rav, cow) = (eid_of(&srv, "minecraft:ravager"), eid_of(&srv, "minecraft:cow"));
    let before = health_of(&srv, cow);
    ravager::roar(&mut srv.server, rav);
    assert_eq!(health_of(&srv, cow), before - 6.0, "the cow's box (x 5.05..5.95) meets the ravager's box inflated by 4");
}

#[test]
fn a_roar_hurts_a_witch() {
    let mut srv = setup();
    srv.cmd("summon minecraft:ravager 0.5 201.0 0.5 {NoAI:1b}");
    srv.cmd("summon minecraft:witch 2.5 201.0 2.5 {NoAI:1b}");
    let (rav, witch) = (eid_of(&srv, "minecraft:ravager"), eid_of(&srv, "minecraft:witch"));
    let before = health_of(&srv, witch);
    ravager::roar(&mut srv.server, rav);
    assert_eq!(health_of(&srv, witch), before - 6.0, "a witch is not an AbstractIllager, so the roar hurts her (Ravager)");
}

#[test]
fn a_dead_ravager_does_not_count_its_roar_down() {
    let mut srv = setup();
    srv.cmd("summon minecraft:ravager 0.5 201.0 0.5 {NoAI:1b}");
    let rav = eid_of(&srv, "minecraft:ravager");
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(rav).expect("ravager").data {
        m.living.dead = true;
        if let MobVariant::Ravager { roar_tick, .. } = &mut m.variant {
            *roar_tick = 11;
        }
    }
    ravager::pre_tick(&mut srv.server, rav);
    let roar_tick = match &srv.server.entity_of(rav).expect("ravager").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Ravager { roar_tick, .. } => *roar_tick,
            _ => -1,
        },
        _ => -1,
    };
    assert_eq!(roar_tick, 11, "Ravager.aiStep's timers sit inside isAlive() (Ravager)");
}
