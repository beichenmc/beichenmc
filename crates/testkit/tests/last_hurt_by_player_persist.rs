//! A player's `lastHurtByPlayer` survives a relog while the attacker stays online. Vanilla stores it as the attacker's UUID with
//! its memory (`LivingEntity.addAdditionalSaveData`, `LivingEntity`) and reads it back on load
//! (`LivingEntity.readAdditionalSaveData`); the memory counts down from 100. The port keeps the
//! attacker in `Server::last_attacker` as an entity id with the tick of the hit, so the relog matches the attacker by UUID.

use beichen_server::gameplay::health;
use beichen_testkit::{FakeClient, TestServer};

const VICTIM: &str = "LhbVictim";
const ATTACKER: &str = "LhbAttacker";

/// The attacker hits the victim: the victim's last attacker is the attacker, stamped with the current tick.
fn hit_victim_by_attacker(srv: &mut TestServer) {
    let victim = srv.eid(VICTIM);
    let attacker = srv.eid(ATTACKER);
    let src = health::mk_simple_source("minecraft:player_attack");
    health::hurt_player_with_attacker(&mut srv.server, victim, src, 1.0, None, Some(attacker));
}

#[test]
fn a_player_hit_by_a_player_is_saved_with_the_attackers_uuid_and_memory() {
    let dir = std::env::temp_dir().join(format!("beichen-lhbp-save-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut srv = TestServer::over_world(&dir).expect("boot");
    srv.setup_platform();
    let _victim = FakeClient::connect(&mut srv, VICTIM);
    let _attacker = FakeClient::connect(&mut srv, ATTACKER);
    srv.player_mut(VICTIM).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    hit_victim_by_attacker(&mut srv);
    srv.tick_n(10);
    let victim_eid = srv.eid(VICTIM);
    srv.server.save_player_data(victim_eid);
    let root = beichen_world::playerdata::read_player_data(&dir, &beichen_net::offline_uuid(VICTIM)).root;
    let by = beichen_player::entity::nbt::read_uuid(root.get("last_hurt_by_player")).expect("the attacker's uuid is saved");
    assert_eq!(by, beichen_net::offline_uuid(ATTACKER), "the attacker is saved by UUID");
    let memory = root.get_int("last_hurt_by_player_memory_time").expect("the memory is saved");
    assert!((80..=100).contains(&memory), "the memory left is 100 less the ticks since the hit, got {memory}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_attacker_is_remembered_after_a_relog_while_it_stays_online() {
    let dir = std::env::temp_dir().join(format!("beichen-lhbp-relog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut srv = TestServer::over_world(&dir).expect("boot");
    srv.setup_platform();
    let mut victim = FakeClient::connect(&mut srv, VICTIM);
    let _attacker = FakeClient::connect(&mut srv, ATTACKER);
    srv.player_mut(VICTIM).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    hit_victim_by_attacker(&mut srv);
    srv.tick_n(10);
    victim.quit(&mut srv);
    let _victim = FakeClient::connect(&mut srv, VICTIM);
    let victim_eid = srv.eid(VICTIM);
    let attacker_eid = srv.eid(ATTACKER);
    let (att, _tick) = *srv.server.players.last_attacker.get(&victim_eid).expect("the attacker is remembered after the relog");
    assert_eq!(att, attacker_eid, "the remembered attacker is the online attacker, by its new eid");
}

#[test]
fn a_hit_older_than_the_memory_is_not_saved() {
    let dir = std::env::temp_dir().join(format!("beichen-lhbp-old-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut srv = TestServer::over_world(&dir).expect("boot");
    srv.setup_platform();
    let _victim = FakeClient::connect(&mut srv, VICTIM);
    let _attacker = FakeClient::connect(&mut srv, ATTACKER);
    srv.player_mut(VICTIM).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    hit_victim_by_attacker(&mut srv);
    srv.tick_n(120);
    let victim_eid = srv.eid(VICTIM);
    srv.server.save_player_data(victim_eid);
    let root = beichen_world::playerdata::read_player_data(&dir, &beichen_net::offline_uuid(VICTIM)).root;
    assert!(root.get("last_hurt_by_player").is_none(), "a memory past its 100 ticks is not saved");
    let _ = std::fs::remove_dir_all(&dir);
}
