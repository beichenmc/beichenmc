//! Untamed cats flee standing survival players (`Cat.CatAvoidEntityGoal`),
//! while tamed cats stay put near them.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "CatBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("time set 1000");
    (srv, c)
}

fn gap(srv: &TestServer, cat: i32) -> f64 {
    let p = srv.player(N).pos;
    let f = srv.server.entity_of(cat).expect("cat").pos;
    ((f.x - p.x).powi(2) + (f.z - p.z).powi(2)).sqrt()
}

fn tame(srv: &mut TestServer, cat: i32, owner_uuid: uuid::Uuid) {
    let e = srv.server.entity_of_mut(cat).expect("cat");
    let EntData::Mob(m) = &mut e.data else { panic!("mob") };
    let MobVariant::Cat { tame, owner, .. } = &mut m.variant else { panic!("cat") };
    *tame = true;
    *owner = Some(owner_uuid);
}

#[test]
fn an_untamed_cat_flees_a_survival_player_while_a_tamed_cat_does_not() {
    let (mut srv, _c) = boot();
    let untamed = srv.summon_eid("minecraft:cat", 3.5, 201.0, 0.5, "{}");
    let tamed = srv.summon_eid("minecraft:cat", -2.5, 201.0, 0.5, "{}");
    srv.tick_n(2);
    let uuid = srv.player(N).identity.uuid;
    tame(&mut srv, tamed, uuid);
    let (u0, t0) = (gap(&srv, untamed), gap(&srv, tamed));
    srv.tick_n(60);
    let (u1, t1) = (gap(&srv, untamed), gap(&srv, tamed));
    assert!(
        u1 >= u0 + 2.0,
        "untamed cat must flee a standing survival player ({u0:.2} -> {u1:.2})"
    );
    assert!(
        t1 - t0 + 2.0 <= u1 - u0,
        "tamed cat must gain clearly less distance than untamed cat ({t0:.2} -> {t1:.2} vs {u0:.2} -> {u1:.2})"
    );
}
