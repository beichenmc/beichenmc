//! `Mob.populateDefaultEquipmentSlots` (`Mob`), `Mob.getEquipmentForSlot`
//! (`Mob`) and `Mob.populateDefaultEquipmentEnchantments`
//! (`Mob`), driven directly on the seeded level RNG type.

use beichen_server::gameplay::mobs::equipment::{
    enchant_spawn_equipment, equipment_for_slot, populate_default_armour,
};
use mc_protocol::item::ItemStack;
use mc_random::LegacyRandomSource;

fn stack(name: &str) -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name(name).expect("item"),
        count: 1,
        patch: Default::default(),
    }
}

/// Armour table rows against `Mob.getEquipmentForSlot`: head, chest, legs, feet by
/// leather, copper, golden, chainmail, iron, diamond. Types 6+ return `None`.
#[test]
fn armour_table_matches_get_equipment_for_slot() {
    assert_eq!(equipment_for_slot(0, 0), Some("minecraft:leather_helmet"));
    assert_eq!(equipment_for_slot(1, 1), Some("minecraft:copper_chestplate"));
    assert_eq!(equipment_for_slot(2, 2), Some("minecraft:golden_leggings"));
    assert_eq!(equipment_for_slot(3, 3), Some("minecraft:chainmail_boots"));
    assert_eq!(equipment_for_slot(1, 4), Some("minecraft:iron_chestplate"));
    assert_eq!(equipment_for_slot(3, 5), Some("minecraft:diamond_boots"));
    assert_eq!(equipment_for_slot(0, 6), None);
    assert_eq!(equipment_for_slot(0, -1), None);
    assert_eq!(equipment_for_slot(4, 0), None);
}

/// `special = 0` makes `nextFloat() < 0.15 * 0` impossible, so no roll ever armours.
#[test]
fn no_armour_without_special_multiplier() {
    let mut rng = LegacyRandomSource::new(7);
    for _ in 0..2000 {
        assert_eq!(populate_default_armour(&mut rng, 0.0, false), [None; 4]);
    }
}

/// Over many rolls: about 15% of spawns armour (`0.15 * special`, special 1), each
/// roll's pieces share one tier, and a roll fills a prefix of head, chest, legs, feet
/// (the partial-set break at `Mob`).
#[test]
fn armour_roll_has_vanilla_rate_tier_and_prefix_shape() {
    for hard in [false, true] {
        let mut rng = LegacyRandomSource::new(12345);
        let trials = 4000;
        let mut armoured = 0;
        for _ in 0..trials {
            let roll = populate_default_armour(&mut rng, 1.0, hard);
            let present: Vec<&str> = roll.iter().flatten().copied().collect();
            if present.is_empty() {
                // A prefix shape: once a slot is empty, every later slot is empty.
                continue;
            }
            armoured += 1;
            let first_empty = roll.iter().position(|s| s.is_none()).unwrap_or(4);
            assert!(roll[first_empty..].iter().all(|s| s.is_none()), "prefix: {roll:?}");
            // One tier per roll: some tier `t` gives every present piece its table entry.
            let shared_tier = (0..6).any(|t| {
                roll.iter()
                    .enumerate()
                    .all(|(i, s)| s.is_none_or(|name| equipment_for_slot(i, t) == Some(name)))
            });
            assert!(shared_tier, "pieces mix tiers: {roll:?}");
        }
        let rate = armoured as f64 / trials as f64;
        assert!(
            (0.12..=0.18).contains(&rate),
            "armour rate {rate} (hard={hard}), expected about 0.15"
        );
    }
}

/// `enchantSpawnedEquipment` (`Mob`): a stack is enchanted only when
/// `nextFloat() < chance * special`. With special 0 nothing is enchanted.
#[test]
fn enchant_pass_is_inert_at_zero_special_multiplier() {
    let mut rng = LegacyRandomSource::new(99);
    let mut gear = [
        Some(stack("minecraft:iron_sword")),
        Some(stack("minecraft:iron_helmet")),
        None,
        None,
        None,
    ];
    enchant_spawn_equipment(&mut gear, &mut rng, 0.0);
    for s in gear.iter().flatten() {
        assert!(s.patch.added().is_empty(), "no enchantment at special 0");
    }
}

/// With special 1 the armour pass enchants about half the pieces (chance 0.5) and the
/// weapon about a quarter (0.25); empty slots draw nothing.
#[test]
fn enchant_pass_rates_match_mob_java() {
    let trials = 2000;
    let (mut weapon, mut armour) = (0, 0);
    let mut rng = LegacyRandomSource::new(2024);
    for _ in 0..trials {
        let mut gear = [
            Some(stack("minecraft:iron_sword")),
            Some(stack("minecraft:iron_helmet")),
            None,
            None,
            None,
        ];
        enchant_spawn_equipment(&mut gear, &mut rng, 1.0);
        if !gear[0].as_ref().unwrap().patch.added().is_empty() {
            weapon += 1;
        }
        if !gear[1].as_ref().unwrap().patch.added().is_empty() {
            armour += 1;
        }
        assert!(gear[2].is_none() && gear[3].is_none() && gear[4].is_none());
    }
    let w = weapon as f64 / trials as f64;
    let a = armour as f64 / trials as f64;
    assert!((0.20..=0.30).contains(&w), "weapon enchant rate {w}, expected 0.25");
    assert!((0.45..=0.55).contains(&a), "armour enchant rate {a}, expected 0.5");
}
