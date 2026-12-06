//! `Axolotl.handleAirSupply` (`Axolotl`, from `baseTick`): out of water (and not raining)
//! the supply drains one a tick, and at -20 it is reset to 0 with 2.0 `dryOut` damage; in water the
//! supply refills to 6000 (`Axolotl.getMaxAirSupply`).

use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.tick_n(2);
    srv
}

fn axolotl(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:axolotl")
        .map(|e| e.eid)
        .expect("axolotl")
}

/// `(air supply, health)` of the axolotl.
fn air_and_health(srv: &TestServer, eid: i32) -> (i32, f32) {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("axolotl");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    (m.living.air_supply, m.living.health)
}

fn set_air(srv: &mut TestServer, eid: i32, air: i32) {
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.get_mut(eid).map(|e| &mut e.data) {
        m.living.air_supply = air;
    }
}

/// On land the air supply drains a tick at a time.
#[test]
fn an_axolotl_out_of_water_loses_air_one_tick_at_a_time() {
    let mut srv = boot();
    srv.cmd("summon minecraft:axolotl 3.5 201.0 0.5 {Tags:[\"a\"],NoAI:0b}");
    let a = axolotl(&srv);
    set_air(&mut srv, a, 1000);
    srv.tick_n(5);
    assert_eq!(air_and_health(&srv, a).0, 995, "five dry ticks drain five air");
}

/// At -20 the supply is reset and the axolotl takes 2.0 dryOut damage.
#[test]
fn an_axolotl_at_minus_twenty_air_takes_dry_out_damage() {
    let mut srv = boot();
    srv.cmd("summon minecraft:axolotl 3.5 201.0 0.5 {Tags:[\"a\"],NoAI:0b}");
    let a = axolotl(&srv);
    let (_, before) = air_and_health(&srv, a);
    set_air(&mut srv, a, -19);
    srv.tick();
    let (air, health) = air_and_health(&srv, a);
    assert_eq!(air, 0, "the supply is set to 0 when it reaches -20");
    assert!((before - health - 2.0).abs() < 0.01, "2.0 dryOut damage ({before} -> {health})");
}

/// In water the supply refills to 6000.
#[test]
fn an_axolotl_in_water_refills_its_air_to_six_thousand() {
    let mut srv = boot();
    srv.cmd("setblock 3 201 0 minecraft:water");
    srv.cmd("summon minecraft:axolotl 3.5 201.0 0.5 {Tags:[\"a\"],NoAI:0b}");
    let a = axolotl(&srv);
    set_air(&mut srv, a, 100);
    srv.tick();
    assert_eq!(air_and_health(&srv, a).0, 6000, "in water the supply is full");
}
