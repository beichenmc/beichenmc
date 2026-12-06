//! `Player.attack` on an `EndCrystal` plays the attack sounds like any other target (`Player`,
//! `attackVisualEffects` `Player`): a full-strength hit plays `entity.player.attack.strong`, an early
//! hit `entity.player.attack.weak`. A crystal is never a crit: `canCriticalAttack` needs a `LivingEntity`
//! (`Player`). The crystal is destroyed by the hit (`EndCrystal.hurtServer`, `EndCrystal`).

use beichen_server::gameplay::mobs::crystal;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "CrystalSound";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 12);
    (srv, c)
}

/// Spawns a fresh crystal at `at`, swings at it `settle` ticks later and returns the attack sound ids the client received.
fn hit_crystal(srv: &mut TestServer, c: &mut FakeClient, at: Vec3, settle: u32) -> Vec<SoundEvent> {
    let crystal = crystal::spawn_crystal(&mut srv.server, LevelId::OVERWORLD, at, false, None);
    c.sync(srv, settle);
    c.clear_journal();
    c.attack(srv, crystal);
    c.sync(srv, 3);
    assert!(srv.server.level(LevelId::OVERWORLD).entities.get(crystal).is_none(), "the crystal is destroyed");
    c.all::<wp::Sound>().into_iter().map(|s| s.sound).collect()
}

#[test]
fn a_full_strength_hit_on_a_crystal_plays_the_strong_attack_sound() {
    let (mut srv, mut c) = boot();
    let got = hit_crystal(&mut srv, &mut c, Vec3::new(2.5, 202.0, 0.5), 2);
    assert!(
        got.contains(&SoundEvent::named("minecraft:entity.player.attack.strong")),
        "a full-strength hit on a crystal plays attack.strong (Player): {got:?}"
    );
    assert!(
        !got.contains(&SoundEvent::named("minecraft:entity.player.attack.crit")),
        "a crystal is never a crit (canCriticalAttack needs a LivingEntity, Player): {got:?}"
    );
}

#[test]
fn an_early_hit_on_a_crystal_plays_the_weak_attack_sound() {
    let (mut srv, mut c) = boot();
    // A landed hit resets the attack strength ticker (`resetAttackStrengthTicker`). A NoAI zombie takes that hit, so
    // no crystal explosion moves the player or blows the platform away before the crystal swing.
    let zombie = srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, "{NoAI:1b}");
    c.sync(&mut srv, 2);
    c.attack(&mut srv, zombie);
    let got = hit_crystal(&mut srv, &mut c, Vec3::new(2.5, 202.0, 0.5), 0);
    assert!(
        got.contains(&SoundEvent::named("minecraft:entity.player.attack.weak")),
        "an early hit on a crystal plays attack.weak (Player): {got:?}"
    );
}

/// A sprint full-strength hit on a crystal sends the sprint cue before the hit and the strong sound after it, the same
/// order as a living target (`Player.attack` plays `attack.knockback` before `hurtOrSimulate`, `Player`,
/// and `attackVisualEffects` plays strong after it, `Player`).
#[test]
fn a_sprint_full_strength_hit_on_a_crystal_plays_knockback_then_strong() {
    let (mut srv, mut c) = boot();
    c.input(&mut srv, true, false);
    c.sync(&mut srv, 15);
    let crystal = crystal::spawn_crystal(&mut srv.server, LevelId::OVERWORLD, Vec3::new(2.5, 202.0, 0.5), false, None);
    c.sync(&mut srv, 2);
    c.clear_journal();
    c.attack(&mut srv, crystal);
    c.sync(&mut srv, 3);
    let got: Vec<SoundEvent> = c
        .all::<wp::Sound>()
        .into_iter()
        .map(|s| s.sound)
        .filter(|s| {
            ["knockback", "strong"]
                .iter()
                .any(|n| *s == SoundEvent::named(&format!("minecraft:entity.player.attack.{n}")))
        })
        .collect();
    assert_eq!(
        got,
        vec![
            SoundEvent::named("minecraft:entity.player.attack.knockback"),
            SoundEvent::named("minecraft:entity.player.attack.strong"),
        ],
        "knockback then strong on a sprint hit on a crystal"
    );
}
