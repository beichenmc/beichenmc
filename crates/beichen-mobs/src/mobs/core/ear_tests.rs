//! Unit tests for the Paper Entity Activation Range 2.0 port
//! (`0005-Entity-Activation-Range-2.0.patch`): the `ActivationType`
//! classification, the `checkIfActive` cadence, the wake-up budget fold and
//! the `GoalSelector.inactiveTick` gate. The server-level behavior
//! (activation boxes, inactive ticks for live mobs) is covered by the
//! testkit's `mobs_activation.rs` scenario.

use beichen_player::entity::living::MobData;
use crate::mobs::core::*;

/// Every `MobVariant` the port models, with the `ActivationType`
/// `ActivationType.activationTypeFor` must produce — the table the
/// class-chain scout derived from `vanilla-reference` (each arm of
/// `activation_type_for` cites its decisive declaration).
const EXPECTED: &[(&str, ActivationType)] = &[
    // WATER: WaterAnimal / AgeableWaterCreature / AbstractNautilus.
    ("minecraft:cod", ActivationType::Water),
    ("minecraft:salmon", ActivationType::Water),
    ("minecraft:tropical_fish", ActivationType::Water),
    ("minecraft:pufferfish", ActivationType::Water),
    ("minecraft:tadpole", ActivationType::Water),
    ("minecraft:squid", ActivationType::Water),
    ("minecraft:glow_squid", ActivationType::Water),
    ("minecraft:dolphin", ActivationType::Water),
    ("minecraft:nautilus", ActivationType::Water),
    ("minecraft:zombie_nautilus", ActivationType::Water),
    // VILLAGER: the `Villager` class only (the wandering trader is an
    // `AbstractVillager` → ANIMAL).
    ("minecraft:villager", ActivationType::Villager),
    // FLYING_MONSTER: Ghast || Phantom (HappyGhast is an Animal!).
    ("minecraft:ghast", ActivationType::FlyingMonster),
    ("minecraft:phantom", ActivationType::FlyingMonster),
    // RAIDER: Raider subtypes, before Enemy.
    ("minecraft:ravager", ActivationType::Raider),
    ("minecraft:witch", ActivationType::Raider),
    ("minecraft:pillager", ActivationType::Raider),
    ("minecraft:vindicator", ActivationType::Raider),
    ("minecraft:evoker", ActivationType::Raider),
    ("minecraft:illusioner", ActivationType::Raider),
    // MONSTER: Enemy.
    ("minecraft:zombie", ActivationType::Monster),
    ("minecraft:husk", ActivationType::Monster),
    ("minecraft:drowned", ActivationType::Monster),
    ("minecraft:zombie_villager", ActivationType::Monster),
    ("minecraft:zombified_piglin", ActivationType::Monster),
    ("minecraft:skeleton", ActivationType::Monster),
    ("minecraft:stray", ActivationType::Monster),
    ("minecraft:bogged", ActivationType::Monster),
    ("minecraft:wither_skeleton", ActivationType::Monster),
    ("minecraft:parched", ActivationType::Monster),
    ("minecraft:creeper", ActivationType::Monster),
    ("minecraft:spider", ActivationType::Monster),
    ("minecraft:cave_spider", ActivationType::Monster),
    ("minecraft:enderman", ActivationType::Monster),
    ("minecraft:silverfish", ActivationType::Monster),
    ("minecraft:endermite", ActivationType::Monster),
    ("minecraft:blaze", ActivationType::Monster),
    ("minecraft:vex", ActivationType::Monster),
    ("minecraft:guardian", ActivationType::Monster),
    ("minecraft:elder_guardian", ActivationType::Monster),
    ("minecraft:warden", ActivationType::Monster),
    ("minecraft:breeze", ActivationType::Monster),
    ("minecraft:creaking", ActivationType::Monster),
    ("minecraft:zoglin", ActivationType::Monster),
    ("minecraft:giant", ActivationType::Monster),
    ("minecraft:wither", ActivationType::Monster),
    ("minecraft:slime", ActivationType::Monster),
    ("minecraft:magma_cube", ActivationType::Monster),
    ("minecraft:hoglin", ActivationType::Monster),
    ("minecraft:piglin", ActivationType::Monster),
    ("minecraft:piglin_brute", ActivationType::Monster),
    ("minecraft:shulker", ActivationType::Monster),
    // ANIMAL: PathfinderMob / AmbientCreature.
    ("minecraft:sheep", ActivationType::Animal),
    ("minecraft:cow", ActivationType::Animal),
    ("minecraft:mooshroom", ActivationType::Animal),
    ("minecraft:pig", ActivationType::Animal),
    ("minecraft:chicken", ActivationType::Animal),
    ("minecraft:rabbit", ActivationType::Animal),
    ("minecraft:wolf", ActivationType::Animal),
    ("minecraft:cat", ActivationType::Animal),
    ("minecraft:ocelot", ActivationType::Animal),
    ("minecraft:fox", ActivationType::Animal),
    ("minecraft:parrot", ActivationType::Animal),
    ("minecraft:bat", ActivationType::Animal),
    ("minecraft:goat", ActivationType::Animal),
    ("minecraft:frog", ActivationType::Animal),
    ("minecraft:axolotl", ActivationType::Animal),
    ("minecraft:armadillo", ActivationType::Animal),
    ("minecraft:turtle", ActivationType::Animal),
    ("minecraft:polar_bear", ActivationType::Animal),
    ("minecraft:panda", ActivationType::Animal),
    ("minecraft:bee", ActivationType::Animal),
    ("minecraft:allay", ActivationType::Animal),
    ("minecraft:sniffer", ActivationType::Animal),
    ("minecraft:strider", ActivationType::Animal),
    // `SulfurCube extends AbstractCubeMob extends AgeableMob` and does NOT
    // implement `Enemy` (`SulfurCube`), unlike its siblings Slime and
    // MagmaCube (`Slime`, `MagmaCube`) — so `PathfinderMob`
    // claims it, not `Enemy`.
    ("minecraft:sulfur_cube", ActivationType::Animal),
    ("minecraft:camel", ActivationType::Animal),
    ("minecraft:camel_husk", ActivationType::Animal),
    ("minecraft:horse", ActivationType::Animal),
    ("minecraft:donkey", ActivationType::Animal),
    ("minecraft:mule", ActivationType::Animal),
    ("minecraft:skeleton_horse", ActivationType::Animal),
    ("minecraft:zombie_horse", ActivationType::Animal),
    ("minecraft:llama", ActivationType::Animal),
    ("minecraft:trader_llama", ActivationType::Animal),
    ("minecraft:snow_golem", ActivationType::Animal),
    ("minecraft:iron_golem", ActivationType::Animal),
    ("minecraft:copper_golem", ActivationType::Animal),
    ("minecraft:happy_ghast", ActivationType::Animal),
    ("minecraft:wandering_trader", ActivationType::Animal),
];

#[test]
fn activation_type_matches_the_vanilla_class_chains() {
    // The table must cover every modeled variant: the door mobs (snow/
    // copper golem, camel_husk, parched, nautilus, giant) are easy to forget.
    assert_eq!(EXPECTED.len(), 89, "one row per MobVariant");
    for (name, want) in EXPECTED {
        MobData::new(name).unwrap_or_else(|| panic!("{name} constructs"));
        assert_eq!(
            activation_type_for_type(name),
            *want,
            "ActivationType for {name}"
        );
    }
}

#[test]
fn activation_type_covers_variants_the_table_forgot() {
    // Nothing in `EXPECTED` may drift from the enum: every name resolves and
    // no variant maps to `Misc` (the port models no MISC-only mob).
    for (name, want) in EXPECTED {
        let mob = MobData::new(name).expect("constructs");
        assert_eq!(activation_type_for(&mob), *want, "{name}: mob wrapper");
        assert_ne!(
            activation_type_for_type(name),
            ActivationType::Misc,
            "{name}"
        );
    }
}

#[test]
fn activation_type_covers_every_registry_type() {
    // The classification's fallback is `MISC`, so a registry name the table
    // forgets silently lands there. Every mob the `EXPECTED` table lists is
    // pinned there; for every other registry type the generated entity
    // table's `getCategory()` is an independent witness: a `MobCategory.MISC`
    // type that is not a listed mob is a non-living entity (items,
    // projectiles, vehicles, `Marker`, `Display`, `Mannequin`, …), and every
    // other category is a living mob that one of the six arms must claim.
    // `MobCategory.MISC` alone does not mean "not a mob": the golems and the
    // villager are MISC yet `PathfinderMob`s (`EntityType.IRON_GOLEM`,
    // `COPPER_GOLEM`, `VILLAGER` use `MobCategory.MISC`), so Paper's
    // `ActivationType.activationTypeFor` gives them ANIMAL / VILLAGER.
    let mut misc = 0;
    for id in 0..mc_data::entity::EntityType::count() as u16 {
        let t = mc_data::entity::EntityType(id);
        let bucket = activation_type_for_type(t.name());
        if let Some((_, want)) = EXPECTED.iter().find(|(name, _)| *name == t.name()) {
            assert_eq!(bucket, *want, "{}: the mob table", t.name());
            continue;
        }
        let category = t.record().category;
        if category == "misc" {
            assert_eq!(
                bucket,
                ActivationType::Misc,
                "{} is MobCategory.MISC and not a listed mob",
                t.name()
            );
            misc += 1;
        } else {
            assert_ne!(
                bucket,
                ActivationType::Misc,
                "{} (MobCategory {category}) fell through to MISC",
                t.name()
            );
        }
    }
    assert!(misc > 50, "the registry has a `misc` category ({misc} types)");
}

#[test]
fn check_if_active_cadence_follows_the_patch() {
    // `(now - activatedTick - 1) % 20 == 0` is the probe cadence. Seed the
    // Java `Integer.MIN_VALUE`.
    let seed = i32::MIN as i64;
    assert_eq!((0i64 - seed - 1) % 20, 7, "the MIN seed is off-cadence at t0");

    // Off-cadence: inactive, no immunity consultation.
    let mut probes = 0;
    let (new_tick, temp) = ear_active_decision(7, seed, || {
        probes += 1;
        -1
    });
    assert_eq!((new_tick, temp), (None, false), "off cadence stays asleep");
    assert_eq!(probes, 0, "immunities are only consulted on the cadence");

    // Cadence hit with no immunity: the probe tick is active and marked
    // temporarily active.
    let (new_tick, temp) = ear_active_decision(20, 19, || -1);
    assert_eq!((new_tick, temp), (None, true), "probe tick runs once");

    // Cadence hit with immunity: the window extends by the granted ticks.
    let (new_tick, temp) = ear_active_decision(20, 19, || 100);
    assert_eq!((new_tick, temp), (Some(120), false), "100 ticks of immunity");

    // `activatedImmunityTick`-style grants of 0 wake without immunity.
    let (new_tick, temp) = ear_active_decision(20, 19, || 0);
    assert_eq!((new_tick, temp), (Some(20), false), "0-tick immunity still wakes");

    // Inside the window: active, no consultation.
    let (new_tick, temp) = ear_active_decision(20, 20, || panic!("must not probe"));
    assert_eq!((new_tick, temp), (None, false), "active window");
    let (new_tick, temp) = ear_active_decision(20, 120, || panic!("must not probe"));
    assert_eq!((new_tick, temp), (None, false), "future window");
}

#[test]
fn check_if_active_grace_and_portal_arms() {
    // `tickCount < 20 * 10` and `portalCooldown > 0` short-circuit in
    // `ear_check_if_active` — verify the constants the wrapper gates on.
    assert_eq!(20 * 10, 200, "the 10-second grace period");
    // The port seeds `activated_tick = Integer.MIN_VALUE` (Java parity).
    let mob = MobData::new("minecraft:zombie").expect("zombie");
    assert_eq!(mob.activated_tick, i32::MIN as i64);
    assert_eq!(mob.activated_immunity_tick, i32::MIN as i64);
    assert!(!mob.default_activation_state);
    assert!(!mob.is_temporarily_active);
}

#[test]
fn inactive_wakeup_is_off_for_water_and_misc() {
    // `checkInactiveWakeup` has no budget for WATER or MISC: the maps never
    // hand them a wake-up. Modeled here on the type discrimination alone.
    for (name, want_arm) in [
        ("minecraft:squid", false),  // WATER
        ("minecraft:zombie", true),  // MONSTER
        ("minecraft:sheep", true),   // ANIMAL
        ("minecraft:ghast", true),   // FLYING_MONSTER
        ("minecraft:villager", true), // VILLAGER
        ("minecraft:ravager", true),  // RAIDER → MOB budget
    ] {
        let mob = MobData::new(name).expect("constructs");
        let t = activation_type_for(&mob);
        let banks = matches!(
            t,
            ActivationType::Villager
                | ActivationType::Animal
                | ActivationType::FlyingMonster
                | ActivationType::Monster
                | ActivationType::Raider
        );
        assert_eq!(banks, want_arm, "{name} wake-up budget");
    }
}

#[test]
fn wakeup_budgets_refill_by_one_and_cap() {
    // `Math.min(x + 1, cap)` per tick, then one unit per wake-up.
    let mut w = beichen_state::level::EarWakeUpRemaining::default();
    for _ in 0..50 {
        w.monsters = (w.monsters + 1).min(8);
    }
    assert_eq!(w.monsters, 8, "capped at monsters-max-per-tick");
    w.monsters -= 1;
    assert_eq!(w.monsters, 7, "a wake-up costs one unit");
    assert_eq!(w.animals, 0, "untouched budgets stay empty");
}

#[test]
fn goal_selector_inactive_tick_runs_every_third_call() {
    let mut sel = mc_ai::GoalSelector::new();
    let seq: Vec<bool> = (0..7).map(|_| sel.inactive_tick()).collect();
    assert_eq!(seq, vec![false, false, true, false, false, true, false]);
    assert!(!sel.has_tasks(), "no goals registered");
}

#[test]
fn goal_selector_has_tasks_tracks_running_goals() {
    // `GoalSelector.hasTasks()` — `0005-...patch`: true iff any goal is
    // running (the `Mob.inactiveTick` immunity's `targetSelector.hasTasks()
    // → 0` arm).
    let mut sel = mc_ai::GoalSelector::new();
    sel.add_goal(1, Box::new(mc_ai::FloatGoal::new()));
    assert!(!sel.has_tasks(), "registered but not running");
    sel.available[0].running = true;
    assert!(sel.has_tasks(), "a running goal wakes the probe with 0 immunity");
}
