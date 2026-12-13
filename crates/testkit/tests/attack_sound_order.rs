//! `Player.attack` attack sounds (`Player`, `attackVisualEffects` `Player`).
//!
//! The sprint knockback sound is played BEFORE `hurtOrSimulate`, whatever its outcome (`Player`), and then
//! `attackVisualEffects` plays the crit sound, or the strong/weak sound unless the hit is a sweep. A sprint full-strength
//! hit therefore sends `knockback` and then `strong` (the knockback branch does not replace the strong one). A miss sends
//! `nodamage` after the knockback cue and nothing else.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::Decode;
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const A: &str = "AtkSnd";
const V: &str = "AtkSndV";
const O: &str = "AtkSndO";
const X: &str = "AtkSndX";
const S: &str = "AtkSndSelf";
const ZOMBIE: &str = "{NoAI:1b,Silent:1b,PersistenceRequired:1b}";
const KNOCKBACK: &str = "minecraft:entity.player.attack.knockback";
const CRIT: &str = "minecraft:entity.player.attack.crit";
const STRONG: &str = "minecraft:entity.player.attack.strong";
const WEAK: &str = "minecraft:entity.player.attack.weak";
const SWEEP: &str = "minecraft:entity.player.attack.sweep";
const NODAMAGE: &str = "minecraft:entity.player.attack.nodamage";
const HURT: &str = "minecraft:entity.player.hurt";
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

/// Cross-type combat trace for one victim, in wire order, derived from the
/// production path (`attack_core` → `hurt_player_full` →
/// `attack_visual_effects`): knockback cue (attacker pos), `DamageEvent`
/// (trackers + victim self), victim-only `HurtAnimation` then except-victim
/// hurt sound (victim pos), strong cue (attacker pos); strict <16 sound range.
fn combat_trace(c: &FakeClient, victim: i32) -> Vec<&'static str> {
    let sounds = [
        (SoundEvent::named(KNOCKBACK), "knockback"),
        (SoundEvent::named(STRONG), "strong"),
        (SoundEvent::named(HURT), "hurt"),
    ];
    c.packets()
        .into_iter()
        .filter_map(|(id, body)| {
            if id == wp::Sound::ID {
                wp::Sound::decode(&mut &body[..]).ok().and_then(|s| {
                    sounds
                        .iter()
                        .find(|(e, _)| *e == s.sound)
                        .map(|(_, label)| *label)
                })
            } else if id == wp::DamageEvent::ID {
                wp::DamageEvent::decode(&mut &body[..])
                    .ok()
                    .and_then(|d| (d.entity_id == victim).then_some("damage"))
            } else if id == wp::HurtAnimation::ID {
                let mut input = &body[..];
                let entity = mc_protocol::VarInt::decode(&mut input).unwrap().0;
                let _yaw = f32::decode(&mut input).unwrap();
                assert!(input.is_empty());
                (entity == victim).then_some("anim")
            } else {
                None
            }
        })
        .collect()
}

/// Two direct `handle_attack` hits inside a held outer `defer_flushes` scope
/// (nested inner scope per hit, as `Server::tick` nests its own): nothing is
/// delivered until it drops, then each viewer gets its full per-hit sequence.
/// No sync/input/barrier runs while it is held (waits before, barrier after);
/// between hits only server state is re-armed. Viewers: attacker (−14.5),
/// victim (−13.5), observer (−6.5, in both sound ranges), excluded (2.5: 17
/// from attacker, 16 from victim — outside both strict-<16 ranges, tracking).
#[test]
fn deferred_pvp_hits_keep_per_viewer_order_and_audience() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    srv.tp(A, -14.5, 201.0, 0.5);
    srv.give(A, "diamond_sword", 1);
    a.hold(&mut srv, "diamond_sword");
    let mut v = FakeClient::connect(&mut srv, V);
    srv.tp(V, -13.5, 201.0, 0.5);
    let mut o = FakeClient::connect(&mut srv, O);
    srv.tp(O, -6.5, 201.0, 0.5);
    let mut x = FakeClient::connect(&mut srv, X);
    srv.tp(X, 2.5, 201.0, 0.5);
    for n in [A, V] {
        srv.player_mut(n).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    }
    for c in [&mut a, &mut v, &mut o, &mut x] {
        c.sync(&mut srv, 8);
    }
    let (aeid, veid, oeid, xeid) = (srv.eid(A), srv.eid(V), srv.eid(O), srv.eid(X));
    a.until_server(&mut srv, "all viewers track victim", 400, |s| {
        s.players.tracker.tracked.get(&veid).is_some_and(|t| {
            t.seen_by.contains(&aeid) && t.seen_by.contains(&oeid) && t.seen_by.contains(&xeid)
        })
    });
    for c in [&mut a, &mut v, &mut o, &mut x] {
        c.barrier(&mut srv);
        c.clear_journal();
    }

    let outer = beichen_net::defer_flushes();
    for _ in 0..2 {
        srv.player_mut(A).attack_strength_ticks = 100;
        srv.player_mut(V).damage_cooldown_time = 0;
        srv.player_mut(V).last_hurt = 0.0;
        beichen_server::gameplay::health::set_sprinting(&mut srv.server, aeid, true);
        let inner = beichen_net::defer_flushes();
        beichen_server::gameplay::combat::handle_attack(&mut srv.server, aeid, veid);
        drop(inner);
    }
    for c in [&mut a, &mut v, &mut o, &mut x] {
        c.pump(&mut srv);
    }
    assert!(
        [&a, &v, &o, &x]
            .iter()
            .all(|&c| combat_trace(c, veid).is_empty()),
        "a nested inner scope flushed while the outer scope was held"
    );
    drop(outer);

    for c in [&mut a, &mut v, &mut o, &mut x] {
        c.barrier(&mut srv);
    }
    let near = ["knockback", "damage", "hurt", "strong"].repeat(2);
    assert_eq!(
        combat_trace(&a, veid),
        near,
        "attacker: full sequence, once per hit"
    );
    assert_eq!(
        combat_trace(&o, veid),
        near,
        "observer in both sound ranges: attacker's sequence"
    );
    assert_eq!(
        combat_trace(&v, veid),
        ["knockback", "damage", "anim", "strong"].repeat(2),
        "victim: anim on its own connection, no except-self hurt sound"
    );
    assert_eq!(
        combat_trace(&x, veid),
        ["damage", "damage"],
        "far viewer: tracker damage only"
    );
    let health = srv.health(V);
    assert!(
        health > 0.0 && health < 20.0,
        "both hits landed, neither killed (health {health})"
    );
}

/// Self-damage nobody tracks: `include_self` is the only delivery path and
/// must survive an outer defer scope (nested inner on the second hit), with
/// no sync/barrier while held and the barrier only after it drops.
#[test]
fn self_damage_reaches_an_untracked_victim_inside_an_outer_flush_scope() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut s = FakeClient::connect(&mut srv, S);
    srv.tp(S, 0.5, 201.0, 0.5);
    srv.player_mut(S).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    s.sync(&mut srv, 8);
    let seid = srv.eid(S);
    assert!(
        srv.server
            .players
            .tracker
            .tracked
            .get(&seid)
            .is_some_and(|t| t.seen_by.is_empty()),
        "precondition: the single victim is tracked by nobody"
    );
    s.barrier(&mut srv);
    s.clear_journal();

    let outer = beichen_net::defer_flushes();
    assert!(
        srv.cmd(&format!("damage {S} 3 minecraft:generic"))
            .contains("Applied 3.0 damage")
    );
    srv.player_mut(S).damage_cooldown_time = 0;
    srv.player_mut(S).last_hurt = 0.0;
    let inner = beichen_net::defer_flushes();
    assert!(
        srv.cmd(&format!("damage {S} 3 minecraft:generic"))
            .contains("Applied 3.0 damage")
    );
    drop(inner);
    s.pump(&mut srv);
    assert!(
        combat_trace(&s, seid).is_empty(),
        "flushed while the outer scope was held"
    );
    drop(outer);

    s.barrier(&mut srv);
    // Generic damage has no knockback here; only melee above triggers the flinch.
    assert_eq!(
        combat_trace(&s, seid),
        ["damage", "damage"],
        "untracked self-damage must reach the victim exactly once per hit"
    );
    let health = srv.health(S);
    assert!(
        health > 0.0 && health < 17.0,
        "both hits landed (one hit leaves exactly 17; health {health})"
    );
}
