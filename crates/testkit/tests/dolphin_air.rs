//! A dolphin's air (`LivingEntity.baseTick`, `LivingEntity`, with `Dolphin.increaseAirSupply` = 4800,
//! `Dolphin`). A dolphin is not in the `can_breathe_under_water` tag (vanilla 26.3), so with its eye in the
//! water the air drains one a tick, and at -20 it takes 2.0 `drown` damage. Out of the water the air
//! refills to the dolphin's max.

use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;

fn boot_dolphin(summon_at: &str) -> (TestServer, i32) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd(&format!("summon minecraft:dolphin {summon_at} {{}}"));
    let dolphin = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:dolphin")
        .map(|e| e.eid)
        .expect("a dolphin");
    (srv, dolphin)
}

fn mob_of(srv: &TestServer, eid: i32) -> &beichen_player::entity::living::MobData {
    match &srv.server.entity_of(eid).expect("dolphin").data {
        EntData::Mob(m) => m,
        _ => panic!("not a mob"),
    }
}

#[test]
fn a_dolphin_out_of_the_water_refills_its_air_to_max() {
    let (mut srv, dolphin) = boot_dolphin("5.5 201.0 0.5");
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.iter_mut().find(|e| e.eid == dolphin).map(|e| &mut e.data) {
        m.living.air_supply = 100;
    }
    srv.tick_n(3);
    assert_eq!(mob_of(&srv, dolphin).living.air_supply, 4800, "the eye is out of the water, so the air goes back to the dolphin's max (Dolphin)");
}

#[test]
fn a_dolphin_with_its_eye_in_the_water_loses_one_air_a_tick() {
    let (mut srv, dolphin) = boot_dolphin("5.5 201.0 0.5");
    srv.cmd("fill 3 201 0 8 206 3 minecraft:water");
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.iter_mut().find(|e| e.eid == dolphin).map(|e| &mut e.data) {
        m.living.air_supply = 4800;
    }
    srv.tick_n(10);
    assert_eq!(
        mob_of(&srv, dolphin).living.air_supply,
        4790,
        "a dolphin is not in can_breathe_under_water, so with its eye in the water the air drains one a tick (LivingEntity)"
    );
}

#[test]
fn a_dolphin_that_runs_out_of_air_underwater_takes_drown_damage() {
    let (mut srv, dolphin) = boot_dolphin("5.5 201.0 0.5");
    srv.cmd("fill 3 201 0 8 206 3 minecraft:water");
    let before = {
        let m = mob_of(&srv, dolphin);
        m.living.health
    };
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.iter_mut().find(|e| e.eid == dolphin).map(|e| &mut e.data) {
        m.living.air_supply = -19;
    }
    srv.tick_n(1);
    let m = mob_of(&srv, dolphin);
    assert_eq!(m.living.air_supply, 0, "shouldTakeDrowningDamage at -20 sets the air to 0 (LivingEntity)");
    assert_eq!(m.living.health, before - 2.0, "the drown damage is 2.0 (LivingEntity)");
}
