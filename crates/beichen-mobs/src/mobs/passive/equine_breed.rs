//! Equine breeding — `AbstractHorse.canMate`/`canParent`, the per-type
//! `getBreedOffspring` overrides, `createOffspringAttribute` and the llama
//! strength/variant inheritance.
//!
//! Vanilla anchors: `AbstractHorse` (`canMate` false base,
//! `canParent`, `setOffspringAttributes`),
//! (`createOffspringAttribute`) (the attribute ranges);
//! `Horse` (horse x horse with the variant/marking rolls, horse x
//! donkey -> mule), `Donkey` (donkey x horse -> mule),
//! `Llama` (strength + variant inheritance),
//! `TraderLlama`, `Mule` (mules never breed:
//! `AbstractHorse.canMate` stays false), `Camel`.
//!
//! The port had no equine entry in any `offspring_type` table, so
//! `Animal.spawnChildFromBreeding` bailed out and two in-love horses produced
//! nothing at all.

use mc_data::math::Vec3;
use mc_random::GameRng;
use mc_rules::attributes as attr;

use beichen_player::entity::living::{MobData, MobVariant};
use crate::mobs::interact;

/// `AbstractHorse.MIN_MOVEMENT_SPEED` (`AbstractHorse`) =
/// `generateSpeed(() -> 0.0)`; the generator is
/// `(0.44999998807907104 + nextDouble()*0.3 * 3) * 0.25`.
pub const MIN_MOVEMENT_SPEED: f64 = 0.449_999_988_079_071_04 * 0.25;
/// `MAX_MOVEMENT_SPEED` = `generateSpeed( -> 1.0)`.
pub const MAX_MOVEMENT_SPEED: f64 = (0.449_999_988_079_071_04 + 0.3 + 0.3 + 0.3) * 0.25;
/// `MIN_JUMP_STRENGTH` = `generateJumpStrength( -> 0.0)`.
pub const MIN_JUMP_STRENGTH: f64 = 0.400_000_005_960_464_5;
/// `MAX_JUMP_STRENGTH` = `generateJumpStrength( -> 1.0)`.
pub const MAX_JUMP_STRENGTH: f64 = 0.400_000_005_960_464_5 + 0.2 + 0.2 + 0.2;
/// `MIN_HEALTH` = `generateMaxHealth(i -> 0)`.
pub const MIN_HEALTH: f32 = 15.0;
/// `MAX_HEALTH` = `generateMaxHealth(i -> i - 1)`: 15 + 7 + 8.
pub const MAX_HEALTH: f32 = 15.0 + 7.0 + 8.0;

/// `AbstractHorse.BREEDING_CROSS_FACTOR`.
pub const BREEDING_CROSS_FACTOR: f64 = 0.15;

/// `AbstractHorse.createOffspringAttribute` (`AbstractHorse`).
///
/// Both parents clamp into the range, the spread is
/// `|a - b| + 2 * (0.15 * (max - min))`, the baby quality is the mean of three
/// `nextDouble()` draws minus 0.5, and an overshoot past either bound reflects
/// back inside instead of clamping.
pub fn create_offspring_attribute(
    parent_a: f64,
    parent_b: f64,
    range_min: f64,
    range_max: f64,
    rng: &mut GameRng,
) -> f64 {
    assert!(
        range_max > range_min,
        "Incorrect range for an attribute (AbstractHorse)"
    );
    let a = parent_a.clamp(range_min, range_max);
    let b = parent_b.clamp(range_min, range_max);
    let margin = BREEDING_CROSS_FACTOR * (range_max - range_min);
    let range = (a - b).abs() + margin * 2.0;
    let average = (a + b) / 2.0;
    let baby_quality = (rng.next_f64() + rng.next_f64() + rng.next_f64()) / 3.0 - 0.5;
    let value = average + range * baby_quality;
    if value > range_max {
        range_max - (value - range_max)
    } else if value < range_min {
        range_min + (range_min - value)
    } else {
        value
    }
}

/// `X.getBreedOffspring` (`Horse`, `Donkey`,
/// `Llama`, `TraderLlama`, `Mule`): the
/// child type for a parent pair, or `None` when the pair cannot breed.
///
/// A mule, skeleton horse and zombie horse never breed (the base
/// `AbstractHorse.canMate` returns false), and the llama family
/// breeds inside its own type (`Llama.canMate`'s `instanceof Llama`).
pub fn offspring_type(a: &str, b: &str) -> Option<&'static str> {
    match (a, b) {
        ("minecraft:llama", "minecraft:llama") => return Some("minecraft:llama"),
        ("minecraft:trader_llama", "minecraft:trader_llama") => {
            // `TraderLlama.makeNewLlama`.
            return Some("minecraft:trader_llama");
        }
        ("minecraft:camel", "minecraft:camel") => return Some("minecraft:camel"),
        _ => {}
    }
    let horse = |n: &str| n == "minecraft:horse";
    let donkey = |n: &str| n == "minecraft:donkey";
    if horse(a) && horse(b) {
        return Some("minecraft:horse");
    }
    // Horse x donkey is a mule in both directions (`Horse`,
    // `Donkey`).
    if (horse(a) && donkey(b)) || (donkey(a) && horse(b)) {
        return Some("minecraft:mule");
    }
    if donkey(a) && donkey(b) {
        return Some("minecraft:donkey");
    }
    None
}

/// `X.canMate` (`Horse`, `Donkey`,
/// `Llama`, `Camel`): the type gate plus both sides'
/// `canParent` (`AbstractHorse`).
pub fn can_mate(server: &beichen_state::ServerState, a: i32, b: i32) -> bool {
    if a == b {
        return false;
    }
    let (Some(ma), Some(mb)) = (interact::mob_ref(server, a), interact::mob_ref(server, b)) else {
        return false;
    };
    if offspring_type(ma.type_name(), mb.type_name()).is_none() {
        return false;
    }
    can_parent(server, a, ma) && can_parent(server, b, mb)
}

/// `AbstractHorse.canParent`: `!isVehicle() && !isPassenger() &&
/// isTamed() && !isBaby() && getHealth() >= getMaxHealth() && isInLove()`.
fn can_parent(server: &beichen_state::ServerState, eid: i32, mob: &MobData) -> bool {
    let mounted = beichen_gameplay_world::passengers::is_riding(server, eid)
        || server
            .entity_of(eid)
            .map(|e| e.vehicle.is_some())
            .unwrap_or(true);
    if mounted {
        return false;
    }
    if !horse_tamed(mob) || mob.age < 0 || mob.in_love <= 0 {
        return false;
    }
    let max = mob.living.attributes.value_now("max_health") as f32;
    mob.living.health >= max
}

/// `AbstractHorse.isTamed()` for every equine arm.
pub fn horse_tamed(mob: &MobData) -> bool {
    match &mob.variant {
        MobVariant::Horse { tame, .. }
        | MobVariant::Donkey { tame, .. }
        | MobVariant::Mule { tame, .. }
        | MobVariant::SkeletonHorse { tame, .. }
        | MobVariant::ZombieHorse { tame, .. }
        | MobVariant::Llama { tame, .. }
        | MobVariant::TraderLlama { tame, .. }
        | MobVariant::Camel { tame, .. } => *tame,
        _ => false,
    }
}

/// `Horse.getBreedOffspring`'s variant/marking rolls (`Horse`):
/// `nextInt(9)` picks this parent (<4), the partner (<8) or a fresh
/// `Util.getRandom(Variant.values())`; `nextInt(5)` does the same for the
/// markings. Both return the packed `variant & 0xFF | markings << 8`.
pub fn horse_variant_and_markings(a_pack: i32, b_pack: i32, rng: &mut GameRng) -> i32 {
    // `Variant.values().length` = 7, `Markings.values().length` = 5.
    const VARIANT_COUNT: i32 = 7;
    const MARKING_COUNT: i32 = 5;
    let select_skin = rng.next_int(9);
    let variant = if select_skin < 4 {
        a_pack & 0xFF
    } else if select_skin < 8 {
        b_pack & 0xFF
    } else {
        rng.next_int(VARIANT_COUNT)
    };
    let select_marking = rng.next_int(5);
    let markings = if select_marking < 2 {
        (a_pack >> 8) & 0xFF
    } else if select_marking < 4 {
        (b_pack >> 8) & 0xFF
    } else {
        rng.next_int(MARKING_COUNT)
    };
    (variant & 0xFF) | ((markings & 0xFF) << 8)
}

/// `Llama.getBreedOffspring` (`Llama`): `nextInt(max(strengthA,
/// strengthB)) + 1`, a 3% `+1` roll, then `nextBoolean` for the variant.
pub fn llama_strength_and_variant(
    strength_a: i32,
    strength_b: i32,
    variant_a: i32,
    variant_b: i32,
    rng: &mut GameRng,
) -> (i32, i32) {
    let mut strength = rng.next_int(strength_a.max(strength_b).max(1)) + 1;
    if rng.next_f32() < 0.03 {
        strength += 1;
    }
    let variant = if rng.next_boolean() { variant_a } else { variant_b };
    (strength, variant)
}

/// `Animal.spawnChildFromBreeding`'s equine branch: spawn the child, apply the
/// inherited attributes, and hand back the new eid.
///
/// The RNG is the breeding parent's own `Entity.random` stream (`this.random`
/// in `setOffspringAttributes`, `Horse.getBreedOffspring` and
/// `Llama.getBreedOffspring`), so the draw order matters: the horse's skin
/// rolls come BEFORE its `setOffspringAttributes` call (`Horse`),
/// while the llama's strength/variant rolls come AFTER
/// (`Llama`).
pub fn breed_equine(server: &mut beichen_state::ServerState, parent_a: i32, parent_b: i32) -> Option<i32> {
    let (ta, tb) = (
        interact::mob_ref(server, parent_a)?.type_name(),
        interact::mob_ref(server, parent_b)?.type_name(),
    );
    let child_type = offspring_type(ta, tb)?;
    let level = server.entity_level(parent_a);
    let pos = {
        let e = server.entity_of(parent_a)?;
        let (_, h) = interact::entity_dims(server, parent_a);
        Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z)
    };
    let child = interact::spawn_offspring(server, level, child_type, pos, "breeding")?;
    // The inherited values are read off the parents BEFORE the child is
    // mutated (one `&Server` borrow, then one `&mut Server` borrow).
    let inherited = {
        let (Some(a), Some(b)) = (
            interact::mob_ref(server, parent_a),
            interact::mob_ref(server, parent_b),
        ) else {
            return Some(child);
        };
        Inherited {
            health_a: a.living.attributes.value_now("max_health"),
            health_b: b.living.attributes.value_now("max_health"),
            jump_a: a.living.attributes.value_now("jump_strength"),
            jump_b: b.living.attributes.value_now("jump_strength"),
            speed_a: a.living.attributes.value_now("movement_speed"),
            speed_b: b.living.attributes.value_now("movement_speed"),
            pack_a: horse_pack(a),
            pack_b: horse_pack(b),
            strength_a: llama_strength(a),
            strength_b: llama_strength(b),
            variant_a: llama_variant(a),
            variant_b: llama_variant(b),
        }
    };
    let mut rng = server.entity_random(parent_a)?.clone();
    // `Horse.getBreedOffspring` draws the skin rolls BEFORE
    // `setOffspringAttributes` (`Horse`); the llama draws its
    // strength/variant AFTER (`Llama`).
    let new_pack = if child_type == "minecraft:horse" {
        Some(horse_variant_and_markings(inherited.pack_a, inherited.pack_b, &mut rng))
    } else {
        None
    };
    let Some(baby) = interact::mob_mut(server, child) else { return Some(child) };
    baby.age = -24000;
    set_inherited_attributes(&inherited, baby, &mut rng);
    match &mut baby.variant {
        MobVariant::Horse { variant, .. } => {
            if let Some(pack) = new_pack {
                *variant = pack;
            }
        }
        MobVariant::Llama { strength, llama_variant, .. }
        | MobVariant::TraderLlama { strength, llama_variant, .. } => {
            let (s, v) = llama_strength_and_variant(
                inherited.strength_a,
                inherited.strength_b,
                inherited.variant_a,
                inherited.variant_b,
                &mut rng,
            );
            *strength = s;
            *llama_variant = v;
        }
        _ => {}
    }
    Some(child)
}

/// The parent values `setOffspringAttributes` averages, snapshotted so the
/// child can be mutated in the same pass.
struct Inherited {
    health_a: f64,
    health_b: f64,
    jump_a: f64,
    jump_b: f64,
    speed_a: f64,
    speed_b: f64,
    pack_a: i32,
    pack_b: i32,
    strength_a: i32,
    strength_b: i32,
    variant_a: i32,
    variant_b: i32,
}

/// `AbstractHorse.setOffspringAttributes` over the snapshot:
/// health, jump strength then movement speed — three `nextDouble` draws each,
/// in that order.
fn set_inherited_attributes(p: &Inherited, baby: &mut MobData, rng: &mut GameRng) {
    let health = create_offspring_attribute(
        p.health_a,
        p.health_b,
        f64::from(MIN_HEALTH),
        f64::from(MAX_HEALTH),
        rng,
    );
    let jump = create_offspring_attribute(
        p.jump_a,
        p.jump_b,
        MIN_JUMP_STRENGTH,
        MAX_JUMP_STRENGTH,
        rng,
    );
    let speed = create_offspring_attribute(
        p.speed_a,
        p.speed_b,
        MIN_MOVEMENT_SPEED,
        MAX_MOVEMENT_SPEED,
        rng,
    );
    baby.living.attributes.ensure(&attr::MAX_HEALTH).set_base_value(health);
    baby.living.attributes.ensure(&attr::JUMP_STRENGTH).set_base_value(jump);
    baby.living.attributes.ensure(&attr::MOVEMENT_SPEED).set_base_value(speed);
    baby.living.health = health.max(1.0) as f32;
    baby.attr_idx = beichen_player::entity::living::AttrIdx::from_map(&baby.living.attributes);
}

fn horse_pack(mob: &MobData) -> i32 {
    match &mob.variant {
        MobVariant::Horse { variant, .. } => *variant,
        _ => 0,
    }
}

fn llama_strength(mob: &MobData) -> i32 {
    match &mob.variant {
        MobVariant::Llama { strength, .. } | MobVariant::TraderLlama { strength, .. } => *strength,
        _ => 1,
    }
}

fn llama_variant(mob: &MobData) -> i32 {
    match &mob.variant {
        MobVariant::Llama { llama_variant, .. } | MobVariant::TraderLlama { llama_variant, .. } => {
            *llama_variant
        }
        _ => 0,
    }
}
