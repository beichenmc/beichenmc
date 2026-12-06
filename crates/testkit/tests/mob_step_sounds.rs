//! `Entity.applyMovementEmissionAndPlaySound` (`Entity`) → `walkingStepSound` (`Entity`) → the mob's
//! `playStepSound`: a walking zombie puts its own step sound on the wire (`Zombie.getStepSound`, `Zombie`, at
//! volume 0.15), and it does not play the block's step through the zombie's override.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "MobStepT";

#[test]
fn a_walking_zombie_plays_its_own_step_sound() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd("time set 18000");
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 4);
    // A zombie with AI, ten blocks out: it walks toward the player.
    srv.cmd("summon minecraft:zombie 10.5 201.0 0.5 {}");
    srv.tick_n(2);
    c.clear_journal();
    srv.tick_n(120);
    c.sync(&mut srv, 4);
    let zombie_steps = c
        .all::<wp::Sound>()
        .iter()
        .filter(|s| s.sound == SoundEvent::named("minecraft:entity.zombie.step"))
        .count();
    assert!(zombie_steps > 0, "a walking zombie plays entity.zombie.step (Zombie)");
    let at_full_volume = c
        .all::<wp::Sound>()
        .iter()
        .filter(|s| s.sound == SoundEvent::named("minecraft:entity.zombie.step"))
        .all(|s| (s.volume - 0.15).abs() < 1e-4);
    assert!(at_full_volume, "the zombie's step is at volume 0.15 (playStepSound, Entity)");
}

/// `Entity.waterSwimSound` (`Entity`): a dolphin swimming in a pool plays `dolphin.swim` (`Dolphin`).
#[test]
fn a_swimming_dolphin_plays_its_swim_sound() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd("fill -20 201 -20 20 201 20 minecraft:water");
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:dolphin 3.5 201.0 0.5");
    srv.tick_n(2);
    c.clear_journal();
    srv.tick_n(400);
    c.sync(&mut srv, 4);
    let swims = c
        .all::<wp::Sound>()
        .iter()
        .filter(|s| s.sound == SoundEvent::named("minecraft:entity.dolphin.swim"))
        .count();
    assert!(swims > 0, "a dolphin swimming in water plays entity.dolphin.swim");
}

/// `Entity.doWaterSplashEffect` (`Entity`): a dolphin dropped into the pool splashes with `Dolphin.getSwimSplashSound`
/// (`Dolphin`) when its speed is under 0.25.
#[test]
fn a_dolphin_dropped_into_water_splashes() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd("fill 0 201 -3 6 201 3 minecraft:water");
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 4);
    // A short drop: the dolphin enters the water with a small speed.
    srv.cmd("summon minecraft:dolphin 3.5 202.5 0.5");
    c.clear_journal();
    srv.tick_n(40);
    c.sync(&mut srv, 4);
    let splashes = c
        .all::<wp::Sound>()
        .iter()
        .filter(|s| s.sound == SoundEvent::named("minecraft:entity.dolphin.splash"))
        .count();
    assert!(splashes > 0, "the dolphin splashes on entering the pool");
}
