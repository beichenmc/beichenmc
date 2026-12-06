//! A vanished player is no enemy of any mob. SuperVanish cancels the mob's target event for a vanished player, so
//! `set_mob_target` (`Mob.setTarget` through `Mob.asValidTarget`, `Mob`) refuses it while the server
//! flags it hidden by default (`player.set-hidden-by-default`). A visible player is acquired as before (the control).
//! The anger and retaliation paths of piglins and hoglins (`server_can_attack`) use the same gate.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::{hoglin, piglin, set_mob_target};
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "MobHide";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn target_of(srv: &TestServer, mob: i32) -> Option<i32> {
    match &srv.server.entity_of(mob).expect("mob").data {
        EntData::Mob(m) => m.ai.state.target.as_ref().map(|t| t.id),
        _ => panic!("not a mob"),
    }
}

/// Before the fix a flagged player was acquired like any other: the zombie's target was the vanished player.
#[test]
fn a_vanished_player_is_not_acquired_as_a_mob_target() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let zombie = srv.summon("minecraft:zombie", 3.5, 201.0, 3.5, "{}");
    srv.tick_n(3);
    let uuid = srv.server.players.players.get(&player).expect("player").identity.uuid;

    srv.server.set_hidden_by_default(uuid, true);
    set_mob_target(&mut srv.server, zombie, Some(player));
    assert_eq!(target_of(&srv, zombie), None, "a vanished player was acquired as a mob target");

    srv.server.set_hidden_by_default(uuid, false);
    set_mob_target(&mut srv.server, zombie, Some(player));
    assert_eq!(target_of(&srv, zombie), Some(player), "a visible player is acquired (control)");
}

fn piglin_angry_at(srv: &TestServer, eid: i32) -> Option<i32> {
    match &srv.server.entity_of(eid)?.data {
        EntData::Mob(m) => m.ai.brain.as_ref()?.get_entity(mc_ai::MemoryModuleType::AngryAt),
        _ => None,
    }
}

fn hoglin_attack_target(srv: &TestServer, eid: i32) -> Option<i32> {
    match &srv.server.entity_of(eid)?.data {
        EntData::Mob(m) => m.ai.brain.as_ref()?.get_entity(mc_ai::MemoryModuleType::AttackTarget),
        _ => None,
    }
}

/// `PiglinAi.angerNearbyPiglins` (the gold-block path, `Block.playerWillDestroy`, `Block`): an idle piglin
/// is not angered at a vanished player, and is at a visible one (the control).
#[test]
fn a_vanished_player_does_not_anger_a_piglin() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let piglin = srv.summon("minecraft:piglin", 3.5, 201.0, 3.5, "{IsBaby:0b,PersistenceRequired:1b}");
    srv.tick_n(40);
    piglin::force_idle_for_test(&mut srv.server, piglin);
    assert!(piglin::piglin_is_idle_for_test(&srv.server, piglin), "the piglin must be idle to be angered");
    let uuid = srv.server.players.players.get(&player).expect("player").identity.uuid;

    srv.server.set_hidden_by_default(uuid, true);
    piglin::anger_nearby_piglins(&mut srv.server, player, false);
    assert_eq!(piglin_angry_at(&srv, piglin), None, "a vanished player angered a piglin");

    srv.server.set_hidden_by_default(uuid, false);
    piglin::anger_nearby_piglins(&mut srv.server, player, false);
    assert_eq!(piglin_angry_at(&srv, piglin), Some(player), "a visible player angers the piglin (control)");
}

/// `HoglinAi.wasHurtBy` (`HoglinAi`): a hit from a vanished player does not make an adult hoglin attack
/// it; a hit from a visible player does (the control).
#[test]
fn a_vanished_player_does_not_make_a_hoglin_retaliate() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let uuid = srv.server.players.players.get(&player).expect("player").identity.uuid;
    // Hidden before the first tick: the hoglin's own sensing would otherwise acquire the player before the hit.
    srv.server.set_hidden_by_default(uuid, true);
    let hoglin = srv.summon("minecraft:hoglin", 3.5, 201.0, 3.5, "{IsBaby:0b,PersistenceRequired:1b}");
    srv.tick_n(3);
    hoglin::on_hurt(&mut srv.server, hoglin, player);
    assert_eq!(hoglin_attack_target(&srv, hoglin), None, "a vanished player made a hoglin retaliate");

    srv.server.set_hidden_by_default(uuid, false);
    hoglin::on_hurt(&mut srv.server, hoglin, player);
    assert_eq!(hoglin_attack_target(&srv, hoglin), Some(player), "a visible attacker is retaliated against (control)");
}
