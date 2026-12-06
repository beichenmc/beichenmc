//! Adversarial equine-breeding edge cases from the UHC mount review.
//!
//! Vanilla anchors:
//! - `AbstractHorse.createOffspringAttribute` (`AbstractHorse`):
//!   parents clamp into the range, `margin = 0.15 * (max - min)`,
//!   `range = |a - b| + 2*margin`, `average = (a + b) / 2`,
//!   `babyQuality = (nextDouble + nextDouble + nextDouble) / 3 - 0.5`, and an
//!   overshoot past either bound REFLECTS instead of clamping.
//! - `AbstractHorse` ranges ( with the generators):
//!   health 15..30, jump `0.4..1.0`, speed `0.1125..0.3375`.
//! - `Horse.getBreedOffspring` (`Horse`): horse x horse -> horse
//!   with `nextInt(9)` variant and `nextInt(5)` marking picks; horse x donkey
//!   -> mule. `Donkey.getBreedOffspring` (`Donkey`) mirrors it.
//! - `Llama.getBreedOffspring` (`Llama`): strength
//!   `nextInt(max(a, b)) + 1`, a 3% `+1`, and `nextBoolean` for the variant.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::equine_breed;
use beichen_testkit::{FakeClient, TestServer};
use mc_random::GameRng;

const N: &str = "BreedT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn find(srv: &TestServer, kind: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == kind && !e.removed)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} missing"))
}

fn count(srv: &TestServer, kind: &str) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == kind && !e.removed)
        .count()
}

fn max_health(srv: &TestServer, eid: i32) -> f64 {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.attributes.value_now("max_health"),
        _ => panic!("not a mob"),
    }
}

/// `createOffspringAttribute`'s reflection: two parents sitting at the same
/// extreme do NOT pin the baby at the bound. With both parents at the 30
/// health ceiling the spread is `0 + 2 * 0.15 * (30 - 15) = 4.5` around the
/// average 30, so the raw band is (27.75, 32.25]; the top half reflects back
/// down to [27.75, 30] and nothing may leave 15..30.
#[test]
fn offspring_attribute_reflects_past_the_bounds() {
    let mut rng = GameRng::stream(0x1234_5678, 7);
    let (mut lo, mut hi) = (f64::MAX, f64::MIN);
    for _ in 0..500 {
        let v = equine_breed::create_offspring_attribute(
            30.0,
            30.0,
            f64::from(equine_breed::MIN_HEALTH),
            f64::from(equine_breed::MAX_HEALTH),
            &mut rng,
        );
        assert!(
            (f64::from(equine_breed::MIN_HEALTH)..=f64::from(equine_breed::MAX_HEALTH)).contains(&v),
            "reflection keeps the value inside 15..30, got {v}"
        );
        lo = lo.min(v);
        hi = hi.max(v);
    }
    // The reflected band around clamped parents is [27.75, 30]. A plain clamp
    // would pile mass AT 30; a copy would be a single point.
    assert!(lo >= 27.5, "the reflected floor is 27.75, got {lo}");
    assert!(hi <= 30.000_1, "never past the ceiling, got {hi}");
    assert!(hi - lo > 0.5, "the draws spread, they are not a point: {lo}..{hi}");
}

/// `createOffspringAttribute` with parents apart: the mid-point is the average
/// and the spread grows with the gap — never a copy of either parent.
#[test]
fn offspring_attribute_averages_the_parents() {
    let mut rng = GameRng::stream(0xdead_beef, 11);
    let (mut lo, mut hi) = (f64::MAX, f64::MIN);
    let mut sum = 0.0;
    const N: usize = 400;
    for _ in 0..N {
        let v = equine_breed::create_offspring_attribute(20.0, 28.0, 15.0, 30.0, &mut rng);
        lo = lo.min(v);
        hi = hi.max(v);
        sum += v;
    }
    let mean = sum / N as f64;
    assert!(
        (mean - 24.0).abs() < 0.6,
        "the mean of the draws tracks the parents' average 24.0, got {mean}"
    );
    assert!(lo < 24.0 && hi > 24.0, "both sides of the average are reachable");
    // range = 8 + 4.5 = 12.5 → the raw band is 24 ± 6.25.
    assert!(lo >= 17.75 - 1e-9, "lower band 24 - 6.25, got {lo}");
    assert!(hi <= 30.25 + 1e-9, "upper band 24 + 6.25, got {hi}");
}

/// `Horse.getBreedOffspring` + `Donkey.getBreedOffspring`: horse x donkey is a
/// mule in EITHER direction, horse x horse is a horse, donkey x donkey a
/// donkey, and a mule or a skeleton horse is never a parent.
#[test]
fn equine_offspring_types_match_vanilla() {
    use equine_breed::offspring_type;
    assert_eq!(
        offspring_type("minecraft:horse", "minecraft:donkey"),
        Some("minecraft:mule")
    );
    assert_eq!(
        offspring_type("minecraft:donkey", "minecraft:horse"),
        Some("minecraft:mule"),
        "Donkey.getBreedOffspring mirrors the horse rule (Donkey)"
    );
    assert_eq!(
        offspring_type("minecraft:horse", "minecraft:horse"),
        Some("minecraft:horse")
    );
    assert_eq!(
        offspring_type("minecraft:donkey", "minecraft:donkey"),
        Some("minecraft:donkey")
    );
    assert_eq!(
        offspring_type("minecraft:llama", "minecraft:llama"),
        Some("minecraft:llama")
    );
    assert_eq!(
        offspring_type("minecraft:trader_llama", "minecraft:trader_llama"),
        Some("minecraft:trader_llama"),
        "TraderLlama.makeNewLlama creates a TraderLlama (TraderLlama)"
    );
    assert_eq!(
        offspring_type("minecraft:camel", "minecraft:camel"),
        Some("minecraft:camel")
    );
    // `AbstractHorse.canMate` is false: mules and the undead horses never breed.
    for t in ["minecraft:mule", "minecraft:skeleton_horse", "minecraft:zombie_horse"] {
        assert_eq!(offspring_type(t, t), None, "{t} never breeds");
    }
    // A llama with a horse is not a pair (`Llama.canMate`'s instanceof gate).
    assert_eq!(offspring_type("minecraft:llama", "minecraft:horse"), None);
    assert_eq!(offspring_type("minecraft:camel", "minecraft:horse"), None);
}

/// `AbstractHorse.canParent`: a horse that is not in love, is a
/// baby, or is at less than full health cannot mate — and neither can a pair
/// whose types have no `getBreedOffspring`.
#[test]
fn can_mate_requires_two_willing_full_health_adults() {
    let (mut srv, _c) = boot();
    let a = srv.summon(
        "minecraft:horse",
        1.5,
        201.0,
        3.5,
        "{NoAI:1b,Tame:1b,InLove:600}",
    );
    let b = srv.summon(
        "minecraft:donkey",
        3.5,
        201.0,
        3.5,
        "{NoAI:1b,Tame:1b,InLove:600}",
    );
    srv.tick_n(2);
    assert!(
        equine_breed::can_mate(&srv.server, a, b),
        "a tamed, adult, full-health, in-love horse and donkey can mate"
    );

    // Not in love.
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(b).expect("donkey").data {
        m.in_love = 0;
    }
    assert!(
        !equine_breed::can_mate(&srv.server, a, b),
        "an out-of-love partner blocks it"
    );
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(b).expect("donkey").data {
        m.in_love = 600;
    }

    // Hurt below max health.
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(a).expect("horse").data {
        m.living.health = m.living.attributes.value_now("max_health") as f32 - 1.0;
    }
    assert!(
        !equine_breed::can_mate(&srv.server, a, b),
        "getHealth() >= getMaxHealth() is required (AbstractHorse)"
    );

    // Baby.
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(a).expect("horse").data {
        m.living.health = m.living.attributes.value_now("max_health") as f32;
        m.age = -24000;
    }
    assert!(!equine_breed::can_mate(&srv.server, a, b), "a baby cannot parent");
}

/// The end-to-end case the ticket names: a real breed action between a horse
/// and a donkey produces a MULE whose attributes sit inside the vanilla ranges
/// and whose parents reset to age 6000.
#[test]
fn horse_and_donkey_breed_a_mule() {
    let (mut srv, _c) = boot();
    let horse = srv.summon(
        "minecraft:horse",
        0.5,
        201.0,
        3.5,
        "{NoAI:1b,Tame:1b,InLove:600}",
    );
    let donkey = srv.summon(
        "minecraft:donkey",
        2.5,
        201.0,
        3.5,
        "{NoAI:1b,Tame:1b,InLove:600}",
    );
    srv.tick_n(2);
    let mules_before = count(&srv, "minecraft:mule");
    beichen_server::gameplay::mobs::interact::spawn_child_from_breeding(
        &mut srv.server,
        horse,
        donkey,
    );
    srv.tick_n(2);
    assert_eq!(
        count(&srv, "minecraft:mule"),
        mules_before + 1,
        "horse x donkey must produce a mule (Horse)"
    );
    let mule = find(&srv, "minecraft:mule");
    // The baby is a baby and carries inherited attributes inside the ranges.
    let (age, health, jump, speed) = match &srv.server.entity_of(mule).expect("mule").data {
        EntData::Mob(m) => (
            m.age,
            m.living.attributes.value_now("max_health"),
            m.living.attributes.value_now("jump_strength"),
            m.living.attributes.value_now("movement_speed"),
        ),
        _ => panic!("mule is not a mob"),
    };
    // `Animal.spawnChildFromBreeding` sets `-24000` (`Animal`) and the
    // baby then ages one tick per tick, so it stays a baby (negative) and is
    // already older than the birth value.
    assert!(
        (-24000..0).contains(&age),
        "the child is a baby that has been ageing (Animal), got {age}"
    );
    assert!(
        (f64::from(equine_breed::MIN_HEALTH)..=f64::from(equine_breed::MAX_HEALTH)).contains(&health),
        "health {health} inside 15..30"
    );
    assert!(
        (equine_breed::MIN_JUMP_STRENGTH..=equine_breed::MAX_JUMP_STRENGTH).contains(&jump),
        "jump {jump} inside 0.4..1.0"
    );
    assert!(
        (equine_breed::MIN_MOVEMENT_SPEED..=equine_breed::MAX_MOVEMENT_SPEED).contains(&speed),
        "speed {speed} inside 0.1125..0.3375"
    );
    // `finalizeSpawnChildFromBreeding`: both parents to age 6000, love cleared.
    for parent in [horse, donkey] {
        let EntData::Mob(m) = &srv.server.entity_of(parent).expect("parent").data else {
            panic!("parent is not a mob")
        };
        // `Animal.finalizeSpawnChildFromBreeding` sets the 6000-tick cooldown
        // (`Animal`); it counts down one per tick from there.
        assert!(
            (5900..=6000).contains(&m.age),
            "the parents enter the 6000-tick breed cooldown, got {}", m.age
        );
        assert_eq!(m.in_love, 0, "and leave love");
    }
}

/// Two horses produce a HORSE, not a mule, and the child inherits the averaged
/// attributes rather than copying either parent.
#[test]
fn two_horses_breed_a_horse_with_averaged_attributes() {
    let (mut srv, _c) = boot();
    let a = srv.summon("minecraft:horse", 0.5, 201.0, 3.5, "{NoAI:1b,Tame:1b,InLove:600}");
    let b = srv.summon("minecraft:horse", 2.5, 201.0, 3.5, "{NoAI:1b,Tame:1b,InLove:600}");
    srv.tick_n(2);
    // Give the parents distinct, in-range health so inheritance is observable.
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(a).expect("a").data {
        m.living.attributes.ensure(&mc_rules::attributes::MAX_HEALTH).set_base_value(20.0);
        m.living.health = 20.0;
    }
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(b).expect("b").data {
        m.living.attributes.ensure(&mc_rules::attributes::MAX_HEALTH).set_base_value(28.0);
        m.living.health = 28.0;
    }
    let horses_before = count(&srv, "minecraft:horse");
    beichen_server::gameplay::mobs::interact::spawn_child_from_breeding(&mut srv.server, a, b);
    srv.tick_n(2);
    assert_eq!(
        count(&srv, "minecraft:horse"),
        horses_before + 1,
        "horse x horse is a horse"
    );
    let baby = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:horse" && !e.removed)
        .map(|e| e.eid)
        .find(|eid| matches!(&srv.server.entity_of(*eid).expect("mob").data, EntData::Mob(m) if m.age < 0))
        .expect("the baby horse");
    let health = max_health(&srv, baby);
    // range = |20 - 28| + 2*0.15*15 = 12.5, average 24 → raw band 24 ± 6.25,
    // within 15..30 after reflection. It must be near the average, never a copy.
    assert!(
        (health - 24.0).abs() <= 6.3,
        "the baby's health clusters on the parents' average 24, got {health}"
    );
    assert!(
        (health - 20.0).abs() > 1e-6 && (health - 28.0).abs() > 1e-6,
        "never an exact copy of a parent, got {health}"
    );
    let jump = match &srv.server.entity_of(baby).expect("baby").data {
        EntData::Mob(m) => m.living.attributes.value_now("jump_strength"),
        _ => panic!("not a mob"),
    };
    assert!(
        (equine_breed::MIN_JUMP_STRENGTH..=equine_breed::MAX_JUMP_STRENGTH).contains(&jump),
        "the jump strength is inherited inside its own range, got {jump}"
    );
}

/// `Llama.getBreedOffspring` (`Llama`): the baby's strength is
/// `nextInt(max(a, b)) + 1` (so never above the stronger parent, plus the 3%
/// bump) and its variant comes from one of the two parents.
#[test]
fn llama_strength_and_variant_inherit() {
    let mut rng = GameRng::stream(0x5555_aaaa, 3);
    let mut strengths = Vec::new();
    for _ in 0..200 {
        let (s, v) = equine_breed::llama_strength_and_variant(2, 4, 1, 3, &mut rng);
        assert!((1..=5).contains(&s), "strength within nextInt(4)+1 (+3%), got {s}");
        assert!(v == 1 || v == 3, "the variant is one parent's, got {v}");
        strengths.push(s);
    }
    assert!(
        strengths.iter().any(|s| *s >= 4),
        "the top of the nextInt(max) band is reachable: {strengths:?}"
    );
    assert!(
        strengths.iter().all(|s| *s <= 5),
        "never past max + the 3% bump: {strengths:?}"
    );
}

/// A llama pair actually breeds through the server path, producing a baby llama
/// with an inherited strength.
#[test]
fn llama_pair_breeds_a_baby_llama() {
    let (mut srv, _c) = boot();
    let a = srv.summon("minecraft:llama", 0.5, 201.0, 3.5, "{NoAI:1b,Tame:1b,InLove:600}");
    let b = srv.summon("minecraft:llama", 2.5, 201.0, 3.5, "{NoAI:1b,Tame:1b,InLove:600}");
    srv.tick_n(2);
    let before = count(&srv, "minecraft:llama");
    beichen_server::gameplay::mobs::interact::spawn_child_from_breeding(&mut srv.server, a, b);
    srv.tick_n(2);
    assert_eq!(count(&srv, "minecraft:llama"), before + 1, "a llama baby appears");
    let baby = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:llama" && !e.removed)
        .map(|e| e.eid)
        .find(|eid| matches!(&srv.server.entity_of(*eid).expect("mob").data, EntData::Mob(m) if m.age < 0))
        .expect("baby llama");
    let strength = match &srv.server.entity_of(baby).expect("baby").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Llama { strength, .. } => *strength,
            _ => panic!("not a llama variant"),
        },
        _ => panic!("not a mob"),
    };
    assert!(
        (1..=5).contains(&strength),
        "the baby's strength is in the vanilla band, got {strength}"
    );
}
