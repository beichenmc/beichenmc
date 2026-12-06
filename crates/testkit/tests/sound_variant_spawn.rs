//! `Cow`/`Pig`/`Chicken`/`Wolf`/`Cat.finalizeSpawn` → `setSoundVariant(XSoundVariants.pickRandomSoundVariant(level.getRandom()))`
//! (`Cow`, `Chicken`, `Cat`, `Wolf`): a uniform pick over the family's synced sound-variant
//! registry (`Util.getRandom`, `Util`). Every entry is reachable, so a spawn population shows each of them.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::spawn_mob_finalized;
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::Vec3;
use std::collections::HashSet;

/// Spawns `n` naturally spawned mobs of `kind`, each in its own column, and returns the sound variant each one got.
fn spawned_sound_variants(srv: &mut TestServer, kind: &str, n: i32) -> Vec<String> {
    for i in 0..n {
        let feet = Vec3::new(0.5 + 3.0 * i as f64, 210.0, 0.5);
        spawn_mob_finalized(&mut srv.server, LevelId::OVERWORLD, kind, feet, 0.0, "natural").expect("mob spawns");
    }
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == kind)
        .filter_map(|e| match &e.data {
            EntData::Mob(m) => match &m.variant {
                MobVariant::Cow { sound_variant, .. }
                | MobVariant::Pig { sound_variant, .. }
                | MobVariant::Chicken { sound_variant, .. }
                | MobVariant::Wolf { sound_variant, .. }
                | MobVariant::Cat { sound_variant, .. } => sound_variant.clone(),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[test]
fn a_cow_is_classic_or_moody() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let got = spawned_sound_variants(&mut srv, "minecraft:cow", 60);
    let seen: HashSet<&str> = got.iter().map(String::as_str).collect();
    assert_eq!(got.len(), 60, "every cow has a sound variant");
    assert_eq!(seen, HashSet::from(["minecraft:classic", "minecraft:moody"]), "both cow sound sets appear: {seen:?}");
}

#[test]
fn a_pig_takes_each_of_its_three_sound_sets() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let got = spawned_sound_variants(&mut srv, "minecraft:pig", 60);
    let seen: HashSet<&str> = got.iter().map(String::as_str).collect();
    assert_eq!(
        seen,
        HashSet::from(["minecraft:classic", "minecraft:big", "minecraft:mini"]),
        "the three pig sound sets appear: {seen:?}"
    );
}

#[test]
fn a_chicken_is_classic_or_picky() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let got = spawned_sound_variants(&mut srv, "minecraft:chicken", 60);
    let seen: HashSet<&str> = got.iter().map(String::as_str).collect();
    assert_eq!(seen, HashSet::from(["minecraft:classic", "minecraft:picky"]), "both chicken sound sets appear: {seen:?}");
}

#[test]
fn a_cat_is_classic_or_royal() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let got = spawned_sound_variants(&mut srv, "minecraft:cat", 60);
    let seen: HashSet<&str> = got.iter().map(String::as_str).collect();
    assert_eq!(seen, HashSet::from(["minecraft:classic", "minecraft:royal"]), "both cat sound sets appear: {seen:?}");
}

#[test]
fn a_wolf_draws_from_its_seven_sound_sets() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let got = spawned_sound_variants(&mut srv, "minecraft:wolf", 60);
    let seen: HashSet<&str> = got.iter().map(String::as_str).collect();
    assert_eq!(got.len(), 60, "every wolf has a sound variant");
    assert!(seen.len() >= 3, "a uniform draw over seven sets shows several of them: {seen:?}");
    assert!(seen.iter().all(|s| s.starts_with("minecraft:")), "every name is a registry key: {seen:?}");
}
