//! `Guardian.hurtServer`'s thorns half (`Guardian`): a guardian that is not moving reflects `thorns` back at a
//! direct living attacker for 2.0, with the guardian as the causing and direct entity (`damageSources().thorns(this)`,
//! `Guardian`). A thorns hit that takes full damage also plays `THORNS_HIT` at the victim (`playSecondaryHurtSound`,
//! `LivingEntity`).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "GuardianThornsT";

#[test]
fn a_still_guardian_reflects_two_thorns_to_the_player_who_hits_it() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 4);
    // `NoAI` keeps the guardian still (`moving` stays false), so the thorns half applies.
    srv.cmd("summon minecraft:guardian 2.5 201.0 0.5 {NoAI:1b}");
    srv.tick_n(20);
    let guardian = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:guardian")
        .map(|e| e.eid)
        .expect("guardian");
    let before = srv.health(N);
    c.clear_journal();
    c.attack(&mut srv, guardian);
    c.sync(&mut srv, 4);
    let after = srv.health(N);
    assert!(
        (before - after - 2.0).abs() < 1e-3,
        "the still guardian's thorns take 2.0 from the attacking player: {before} -> {after}"
    );
    let thorns_hit = SoundEvent::named("minecraft:enchant.thorns.hit");
    assert!(
        c.all::<wp::Sound>().iter().any(|s| s.sound == thorns_hit),
        "the thorns hit plays enchant.thorns.hit on the victim (LivingEntity)"
    );
}

#[test]
fn a_thorns_hit_on_a_cow_plays_the_thorns_sound_at_the_cow() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:cow 2.5 201.0 0.5 {NoAI:1b}");
    srv.tick_n(20);
    c.clear_journal();
    srv.cmd("damage @e[type=minecraft:cow,limit=1] 1 minecraft:thorns");
    c.sync(&mut srv, 4);
    let thorns_hit = SoundEvent::named("minecraft:enchant.thorns.hit");
    assert!(
        c.all::<wp::Sound>().iter().any(|s| s.sound == thorns_hit),
        "a thorns hit that takes full damage plays enchant.thorns.hit (LivingEntity)"
    );
}
