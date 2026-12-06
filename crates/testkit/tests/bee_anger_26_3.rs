//! A bee's persistent anger (`NeutralMob`, `Bee`): a new target
//! becomes the anger target and starts the timer, `PERSISTENT_ANGER_TIME = rangeOfSeconds(20, 39)`
//! (400..=780 ticks); when the timer runs out the bee stops being angry and drops its target.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::set_mob_target;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "BeeAngerT";

fn bee_state(srv: &TestServer, eid: i32) -> (i64, Option<i32>, Option<i32>) {
    let e = srv.server.entity_of(eid).expect("bee");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Bee { anger_end_time, anger_target, .. } = &mob.variant else { panic!("not a bee") };
    (*anger_end_time, *anger_target, mob.ai.state.target.as_ref().map(|t| t.id))
}

#[test]
fn a_bee_with_a_new_target_is_angry_for_twenty_to_thirty_nine_seconds() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    // Out of the bee's reach (39.6 blocks across the platform's diagonal, past the FOLLOW_RANGE the
    // melee goal's path search is capped at, `PathNavigation.maxPathLength`): `BeeAttackGoal` cannot
    // start, so no sting ends the anger early (`Bee.doHurtTarget` → `stopBeingAngry`, `Bee`)
    // and the persistent-anger timer is the only clock this test measures.
    srv.tp(N, -13.5, 201.0, -13.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    let player = srv.eid(N);
    srv.cmd("summon minecraft:bee 14.5 201.0 14.5 {Tags:[\"b\"]}");
    let bee = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:bee")
        .map(|e| e.eid)
        .expect("bee");

    set_mob_target(&mut srv.server, bee, Some(player));
    srv.tick();
    let now = srv.server.overworld().world_ticks.game_time();
    let (end, persistent, target) = bee_state(&srv, bee);
    assert_eq!(persistent, Some(player), "the new target becomes the persistent anger target");
    assert_eq!(target, Some(player));
    let remaining = end - now;
    assert!((399..=781).contains(&remaining), "anger lasts 400..=780 ticks, got {remaining}");

    // Still angry and still targeting part-way through.
    srv.tick_n(100);
    let (_, _, target) = bee_state(&srv, bee);
    assert_eq!(target, Some(player), "the bee keeps its target while angry");

    // Past the end: `stopBeingAngry` clears the target and the persistent target.
    let end = bee_state(&srv, bee).0;
    while srv.server.overworld().world_ticks.game_time() <= end + 2 {
        srv.tick();
    }
    let (_, persistent, target) = bee_state(&srv, bee);
    assert_eq!(persistent, None, "the persistent anger target is cleared");
    assert_eq!(target, None, "the bee drops its target when the anger runs out");
}
