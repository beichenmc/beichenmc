//! `Player.attack` attack sounds (`Player`, `attackVisualEffects` `Player`).
//!
//! The sprint knockback sound is played BEFORE `hurtOrSimulate`, whatever its outcome (`Player`), and then
//! `attackVisualEffects` plays the crit sound, or the strong/weak sound unless the hit is a sweep. A sprint full-strength
//! hit therefore sends `knockback` and then `strong` (the knockback branch does not replace the strong one). A miss sends
//! `nodamage` after the knockback cue and nothing else.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const A: &str = "AtkSnd";
const V: &str = "AtkSndV";
const ZOMBIE: &str = "{NoAI:1b,Silent:1b,PersistenceRequired:1b}";
const KNOCKBACK: &str = "minecraft:entity.player.attack.knockback";
const CRIT: &str = "minecraft:entity.player.attack.crit";
const STRONG: &str = "minecraft:entity.player.attack.strong";
const WEAK: &str = "minecraft:entity.player.attack.weak";
const SWEEP: &str = "minecraft:entity.player.attack.sweep";
const NODAMAGE: &str = "minecraft:entity.player.attack.nodamage";
const ATTACK_SOUNDS: [&str; 6] = [KNOCKBACK, CRIT, STRONG, WEAK, SWEEP, NODAMAGE];

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.give(A, "diamond_sword", 1);
    a.hold(&mut srv, "diamond_sword");
    a.sync(&mut srv, 6);
    (srv, a)
}

/// The attack sounds the attacker's client received since its last journal clear, in wire order.
fn attack_sounds(c: &FakeClient) -> Vec<SoundEvent> {
    let known: Vec<SoundEvent> = ATTACK_SOUNDS.iter().map(|n| SoundEvent::named(n)).collect();
    c.all::<wp::Sound>()
        .into_iter()
        .map(|s| s.sound)
        .filter(|s| known.contains(s))
        .collect()
}

fn named(names: &[&str]) -> Vec<SoundEvent> {
    names.iter().map(|n| SoundEvent::named(n)).collect()
}

#[test]
fn a_sprint_full_strength_hit_plays_the_knockback_sound_then_strong() {
    let (mut srv, mut a) = boot();
    let zombie = srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, ZOMBIE);
    a.input(&mut srv, true, false);
    a.sync(&mut srv, 15);
    a.clear_journal();
    a.attack(&mut srv, zombie);
    assert_eq!(
        attack_sounds(&a),
        named(&[KNOCKBACK, STRONG]),
        "a sprint full-strength hit plays knockback before the hurt, then strong (Player, 1053-1058)"
    );
}

#[test]
fn a_sprint_full_strength_hit_on_a_player_plays_the_knockback_sound_then_strong() {
    let (mut srv, mut a) = boot();
    let mut v = FakeClient::connect(&mut srv, V);
    srv.tp(V, 2.5, 201.0, 0.5);
    v.sync(&mut srv, 6);
    let veid = srv.eid(V);
    a.input(&mut srv, true, false);
    a.sync(&mut srv, 15);
    a.clear_journal();
    a.attack(&mut srv, veid);
    assert_eq!(attack_sounds(&a), named(&[KNOCKBACK, STRONG]), "the same order on a player victim");
}

#[test]
fn a_sprint_full_strength_miss_plays_the_knockback_sound_then_nodamage() {
    let (mut srv, mut a) = boot();
    // An invulnerable mob refuses the hit (`hurtServer` returns false), so the cue after the knockback is `nodamage`.
    let zombie = srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, "{NoAI:1b,Silent:1b,Invulnerable:1b,PersistenceRequired:1b}");
    a.input(&mut srv, true, false);
    a.sync(&mut srv, 15);
    a.clear_journal();
    a.attack(&mut srv, zombie);
    assert_eq!(
        attack_sounds(&a),
        named(&[KNOCKBACK, NODAMAGE]),
        "a refused sprint hit still plays the knockback cue before the nodamage cue (Player, 980-988)"
    );
}

#[test]
fn a_non_sprint_full_strength_hit_plays_strong_only() {
    let (mut srv, mut a) = boot();
    // A sword sweeps on a full-strength grounded hit (`isSweepAttack`, `Player`); an axe does not.
    srv.give(A, "diamond_axe", 1);
    a.hold(&mut srv, "diamond_axe");
    let zombie = srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, ZOMBIE);
    a.sync(&mut srv, 15);
    a.clear_journal();
    a.attack(&mut srv, zombie);
    assert_eq!(attack_sounds(&a), named(&[STRONG]), "no sprint, no sweep: strong only");
}

#[test]
fn an_early_hit_plays_weak() {
    let (mut srv, mut a) = boot();
    let first = srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, ZOMBIE);
    let second = srv.summon("minecraft:zombie", 1.5, 201.0, 1.5, ZOMBIE);
    a.sync(&mut srv, 15);
    a.attack(&mut srv, first);
    // `resetAttackStrengthTicker` ran with the first hit, so the second swing is under-strength and not a sweep.
    a.clear_journal();
    a.attack(&mut srv, second);
    assert_eq!(attack_sounds(&a), named(&[WEAK]), "an under-strength hit plays weak (Player)");
}

#[test]
fn a_crit_hit_plays_crit_only() {
    let (mut srv, mut a) = boot();
    let zombie = srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, ZOMBIE);
    a.sync(&mut srv, 15);
    // Hop: lift the attacker, then descend so `fall_distance` > 0 at the attack tick (`canCriticalAttack`).
    srv.tp(A, 0.5, 201.7, 0.5);
    a.sync(&mut srv, 4);
    a.move_to(&mut srv, 0.5, 201.4, 0.5, false);
    a.clear_journal();
    a.attack(&mut srv, zombie);
    assert_eq!(attack_sounds(&a), named(&[CRIT]), "a crit replaces strong/weak (Player)");
}

#[test]
fn a_full_strength_sword_hit_on_the_ground_plays_sweep_only() {
    let (mut srv, mut a) = boot();
    let zombie = srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, ZOMBIE);
    a.sync(&mut srv, 15);
    a.clear_journal();
    a.attack(&mut srv, zombie);
    assert_eq!(
        attack_sounds(&a),
        named(&[SWEEP]),
        "a sweep plays attack.sweep from doSweepAttack and no strong (Player, 1041-1051)"
    );
}
