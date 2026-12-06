//! A player's hit on a mob arms the player-kill memory for 100 ticks (`LivingEntity.resolvePlayerResponsibleForDamage`
//! → `setLastHurtByPlayer(player, 100)`, `LivingEntity`), and the memory counts down in `baseTick`
//! (`LivingEntity`) and clears on the tick after it reaches zero. The stored value is the time remembered,
//! not an absolute game tick, so a later lava or fall death credits the player only while the memory lasts.

use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_testkit::{FakeClient, TestServer};
use mc_rules::enchant::EntityQuery;

const N: &str = "KillMemT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    (srv, c)
}

/// `living.last_hurt_by_player`: `(attacker eid, remembered time)`.
fn memory_of(srv: &TestServer, eid: i32) -> Option<(i32, u64)> {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("cow");
    let beichen_player::entity::store::EntData::Mob(m) = &e.data else { panic!("not a mob") };
    m.living.last_hurt_by_player
}

#[test]
fn a_player_hit_remembers_the_player_for_one_hundred_ticks() {
    let (mut srv, _c) = boot();
    let cow = srv.summon("minecraft:cow", 2.5, 201.0, 2.5, "{}");
    srv.tick_n(20);
    let player = srv.eid(N);
    let mut src = mk_simple_source("minecraft:player_attack");
    src.is_direct = Some(true);
    src.causing_is_player = true;
    let q = EntityQuery { entity_type_name: Some("minecraft:player"), is_player: true, ..Default::default() };
    src.causing = Some(q);
    src.direct = Some(q);
    assert!(hurt_mob(&mut srv.server, cow, &src, 1.0, Some(player)), "the cow takes the hit");

    assert_eq!(
        memory_of(&srv, cow),
        Some((player, 100)),
        "setLastHurtByPlayer(player, 100): the memory is the remembered time, not the tick count (LivingEntity)"
    );
    srv.tick_n(10);
    assert_eq!(memory_of(&srv, cow), Some((player, 90)), "the memory counts down once a tick (LivingEntity)");
    srv.tick_n(90);
    assert_eq!(memory_of(&srv, cow), Some((player, 0)), "after 100 ticks the memory is at zero");
    srv.tick_n(1);
    assert_eq!(memory_of(&srv, cow), None, "the tick after zero clears the memory");
}
