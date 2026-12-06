//! `VariantUtils.selectVariantToSpawn` (`VariantUtils`) for cow, pig, chicken, wolf and cat: every naturally spawned
//! animal takes a variant from its registry (`Cow.finalizeSpawn`, `Cow`). The choice depends on the spawn biome (warm,
//! cold, temperate for the farm animals; the biome-named wolf variants; the cat's swamp-hut and moon conditions); the harness
//! places no biome, so these tests check that the spawn stores a registry variant.
use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::spawn_mob_finalized;
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::Vec3;
use std::collections::HashSet;

/// Spawns `n` naturally spawned mobs of `kind` and returns the visual variant each one got.
fn spawned_variants(srv: &mut TestServer, kind: &str, n: i32) -> Vec<Option<String>> {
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
                MobVariant::Cow { variant, .. }
                | MobVariant::Pig { variant, .. }
                | MobVariant::Chicken { variant, .. }
                | MobVariant::Wolf { variant, .. }
                | MobVariant::Cat { variant, .. } => Some(variant.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn check(kind: &str, valid: &[&str]) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let got = spawned_variants(&mut srv, kind, 24);
    assert_eq!(got.len(), 24, "{kind}: every spawned animal is stored");
    let valid: HashSet<&str> = valid.iter().copied().collect();
    for v in &got {
        let name = v.as_deref().unwrap_or("<none>");
        assert!(valid.contains(name), "{kind}: the variant {name} is in its registry");
    }
}

#[test]
fn a_spawned_cow_takes_a_farm_variant() {
    check("minecraft:cow", &["minecraft:cold", "minecraft:temperate", "minecraft:warm"]);
}

#[test]
fn a_spawned_pig_takes_a_farm_variant() {
    check("minecraft:pig", &["minecraft:cold", "minecraft:temperate", "minecraft:warm"]);
}

#[test]
fn a_spawned_chicken_takes_a_farm_variant() {
    check("minecraft:chicken", &["minecraft:cold", "minecraft:temperate", "minecraft:warm"]);
}

#[test]
fn a_spawned_wolf_takes_a_wolf_variant() {
    check(
        "minecraft:wolf",
        &[
            "minecraft:ashen",
            "minecraft:black",
            "minecraft:chestnut",
            "minecraft:pale",
            "minecraft:rusty",
            "minecraft:snowy",
            "minecraft:spotted",
            "minecraft:striped",
            "minecraft:woods",
        ],
    );
}

#[test]
fn a_spawned_cat_takes_a_cat_variant() {
    check(
        "minecraft:cat",
        &[
            "minecraft:all_black",
            "minecraft:black",
            "minecraft:british_shorthair",
            "minecraft:calico",
            "minecraft:jellie",
            "minecraft:persian",
            "minecraft:ragdoll",
            "minecraft:red",
            "minecraft:siamese",
            "minecraft:tabby",
            "minecraft:white",
        ],
    );
}
