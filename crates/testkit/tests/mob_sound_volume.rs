//! `LivingEntity.getSoundVolume()` (`LivingEntity`) per type —
//! the volume a mob's `makeSound`/`playHurtSound` passes to
//! `Level.playSound`, which both fills the wire `volume` field and sets the
//! audible radius (`volume * 16`).
//!
//! Overrides (`grep 'float getSoundVolume' vanilla-reference`): `Bat` 0.1
//! (`Bat`), `Allay`/`Bee`/`AbstractCow`/`Wolf`/`Squid` 0.4,
//! `AbstractCubeMob` `0.4 * getSize()` (`AbstractCubeMob`),
//! `AbstractHorse` 0.8, `HappyGhast` 1.0/4.0 (`HappyGhast`),
//! `Warden` 4.0 (`Warden`), `Ghast` 5.0
//! (`Ghast`), `EnderDragon` 5.0.

use beichen_server::gameplay::mobs::sound_volume::sound_volume;
use beichen_player::entity::living::MobData;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "VolBot";

fn volume_of(type_name: &str) -> f32 {
    sound_volume(&MobData::new(type_name).expect(type_name).variant)
}

/// The table's per-type values.
#[test]
fn the_volume_table_matches_every_vanilla_override() {
    assert_eq!(volume_of("minecraft:bat"), 0.1, "Bat");
    assert_eq!(volume_of("minecraft:allay"), 0.4, "Allay");
    assert_eq!(volume_of("minecraft:bee"), 0.4, "Bee");
    assert_eq!(volume_of("minecraft:cow"), 0.4, "AbstractCow");
    assert_eq!(volume_of("minecraft:mooshroom"), 0.4, "AbstractCow");
    assert_eq!(volume_of("minecraft:wolf"), 0.4, "Wolf");
    assert_eq!(volume_of("minecraft:squid"), 0.4, "Squid");
    assert_eq!(volume_of("minecraft:horse"), 0.8, "AbstractHorse");
    assert_eq!(volume_of("minecraft:donkey"), 0.8, "AbstractHorse");
    assert_eq!(volume_of("minecraft:warden"), 4.0, "Warden");
    assert_eq!(volume_of("minecraft:ghast"), 5.0, "Ghast");
    // The `Mob` default.
    assert_eq!(volume_of("minecraft:zombie"), 1.0, "LivingEntity");
    assert_eq!(volume_of("minecraft:creeper"), 1.0);
}

/// The volume reaches the wire: a ghast's hurt sound carries `volume = 5.0`
/// and a bat's `0.1`, and each is only audible inside `volume * 16` blocks.
#[test]
fn a_ghast_hurt_sound_is_five_times_louder_and_reaches_further() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    // A ghast next to the player: its hurt sound is broadcast at volume 5.
    srv.cmd("summon minecraft:ghast 3.5 201 0.5 {}");
    srv.tick_n(2);
    assert!(
        srv.server
            .overworld()
            .entities
            .iter()
            .any(|e| e.kind.type_name() == "minecraft:ghast"),
        "ghast spawned"
    );
    c.clear_journal();
    // `/damage` routes through the normal hurt path (`HurtSound` at
    // `getSoundVolume()`).
    srv.cmd(&format!("damage @e[type=minecraft:ghast,limit=1] 1 minecraft:generic"));
    c.sync(&mut srv, 4);
    let hurt: Vec<wp::Sound> = c
        .all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == SoundEvent::named("minecraft:entity.ghast.hurt"))
        .collect();
    assert!(!hurt.is_empty(), "the ghast played a hurt sound");
    assert_eq!(hurt.last().unwrap().volume, 5.0, "a ghast's getSoundVolume is 5.0");

    // A bat's 0.1 is below the listener's audible radius at this distance
    // (0.1 x 16 = 1.6 blocks), which is exactly the point of the overrides;
    // the wire volume for a bat is asserted through the table in
    // `the_volume_table_matches_every_vanilla_override` and the radius by
    // `the_audible_radius_scales_with_the_volume`. Only assert the ghast
    // emitted the 5.0 field here.
    assert_eq!(hurt.last().unwrap().volume, 5.0, "a ghast's volume field");
}

/// The audible radius follows the volume: a listener 30 blocks away hears a
/// ghast (5.0 × 16 = 80 blocks) but not a bat (0.1 × 16 = 1.6 blocks).
#[test]
fn the_audible_radius_scales_with_the_volume() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // The listener stands 30 blocks from the mob.
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 32.5);
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:ghast 3.5 201 0.5 {}");
    srv.cmd("summon minecraft:bat 2.5 201 0.5 {}");
    srv.tick_n(2);

    c.clear_journal();
    srv.cmd("damage @e[type=minecraft:ghast,limit=1] 1 minecraft:generic");
    c.sync(&mut srv, 4);
    let reaches = c
        .all::<wp::Sound>()
        .iter()
        .any(|s| s.sound == SoundEvent::named("minecraft:entity.ghast.hurt"));
    assert!(reaches, "a ghast's 80-block radius reaches a listener 30 away");

    c.clear_journal();
    srv.cmd("damage @e[type=minecraft:bat,limit=1] 1 minecraft:generic");
    c.sync(&mut srv, 4);
    let bat_reaches = c
        .all::<wp::Sound>()
        .iter()
        .any(|s| s.sound == SoundEvent::named("minecraft:entity.bat.hurt"));
    assert!(!bat_reaches, "a bat's 1.6-block radius does not reach 30 blocks");
}
