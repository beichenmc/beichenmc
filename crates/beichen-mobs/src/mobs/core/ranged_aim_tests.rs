//! Ranged-attack aim for `Witch.performRangedAttack` (`Witch`) and `AbstractSkeleton.performRangedAttack`
//! (`AbstractSkeleton`). These are the pure functions the `mob_combat` harness compares with vanilla.

use mc_data::math::Vec3;
use mc_random::GameRng;

use crate::mobs::skeleton_arrow_aim;
use crate::mobs::witch::{plan_throw, ThrowTarget};
use crate::mobs::{mob_arrow_base_damage, MOB_ARROW_SPAWN_EYE_OFFSET};

/// `EntityTypes.WITCH` is 0.6 x 1.95 with `eyeHeight(1.62F)`.
const WITCH_EYE_HEIGHT: f64 = 1.62_f32 as f64;

fn witch_feet() -> Vec3 {
    Vec3::new(0.5, 64.0, 0.5)
}

fn target_at(x: f64, health: f32) -> ThrowTarget {
    ThrowTarget {
        pos: Vec3::new(x, 64.0, 0.5),
        delta: Vec3::new(0.0, 0.0, 0.0),
        eye_y: 64.0 + WITCH_EYE_HEIGHT,
        health,
        is_raider: false,
        has_slowness: true,
        has_poison: true,
        has_weakness: true,
    }
}

/// `Witch`: `yd = target.getEyeY() - 1.100000023841858 - this.getY()`. The witch's own term is its FEET; the
/// old port subtracted its eye (`feet + 0.85 * height`), 1.6575 blocks too high.
#[test]
fn witch_yd_subtracts_the_witch_feet_not_its_eye() {
    let feet = witch_feet();
    let eye_y = feet.y + WITCH_EYE_HEIGHT;
    let target = target_at(10.5, 20.0);
    let plan = plan_throw(feet, eye_y, &target, || 1.0);
    let expected = target.eye_y - 1.100000023841858 - feet.y;
    assert_eq!(plan.yd.to_bits(), expected.to_bits(), "yd must use this.getY() (Witch)");
}

/// `ThrowableItemProjectile(type, owner, level, stack)` starts at `owner.getEyeY() - 0.10000000149011612`
/// (`ThrowableItemProjectile`), not at the eye.
#[test]
fn witch_potion_spawns_at_eye_minus_a_tenth() {
    let feet = witch_feet();
    let eye_y = feet.y + WITCH_EYE_HEIGHT;
    let plan = plan_throw(feet, eye_y, &target_at(10.5, 20.0), || 1.0);
    assert_eq!(plan.spawn.x, feet.x);
    assert_eq!(plan.spawn.z, feet.z);
    assert_eq!(plan.spawn.y.to_bits(), (eye_y - 0.10000000149011612).to_bits());
    assert_eq!(MOB_ARROW_SPAWN_EYE_OFFSET.to_bits(), (0.1_f32 as f64).to_bits());
}

/// `Witch`: raiders get healing at <= 4 health and regeneration otherwise (and clear the target);
/// otherwise slowness past 8 blocks, poison at >= 8 health, then weakness within 3 blocks, harming by default.
#[test]
fn witch_potion_choice_follows_vanilla_order() {
    let feet = witch_feet();
    let eye_y = feet.y + WITCH_EYE_HEIGHT;
    let raider = |health| ThrowTarget {
        is_raider: true,
        has_slowness: false,
        has_poison: false,
        has_weakness: false,
        ..target_at(10.5, health)
    };
    let plan = plan_throw(feet, eye_y, &raider(4.0), || 1.0);
    assert_eq!((plan.potion, plan.clears_target), ("minecraft:healing", true));
    let plan = plan_throw(feet, eye_y, &raider(5.0), || 1.0);
    assert_eq!((plan.potion, plan.clears_target), ("minecraft:regeneration", true));

    let far = ThrowTarget { has_slowness: false, ..target_at(9.5, 20.0) };
    assert_eq!(plan_throw(feet, eye_y, &far, || 1.0).potion, "minecraft:slowness");

    let near_healthy = ThrowTarget { has_poison: false, ..target_at(2.5, 20.0) };
    let plan = plan_throw(feet, eye_y, &near_healthy, || 1.0);
    assert_eq!((plan.potion, plan.clears_target), ("minecraft:poison", false));

    // Within 3 blocks at low health, the weakness roll decides (`nextFloat() < 0.25`), and the default is harming.
    let weak = ThrowTarget { has_weakness: false, ..target_at(2.5, 5.0) };
    assert_eq!(plan_throw(feet, eye_y, &weak, || 0.0).potion, "minecraft:weakness");
    assert_eq!(plan_throw(feet, eye_y, &weak, || 0.25).potion, "minecraft:harming");
    let known_weakness = ThrowTarget { has_weakness: true, ..target_at(2.5, 5.0) };
    assert_eq!(plan_throw(feet, eye_y, &known_weakness, || 0.0).potion, "minecraft:harming");
}

/// `Witch`: `pow = dist <= 2.0 ? 0.45F : 0.75F`.
#[test]
fn witch_throw_power_steps_at_two_blocks() {
    let feet = witch_feet();
    let eye_y = feet.y + WITCH_EYE_HEIGHT;
    let near = ThrowTarget { has_slowness: true, has_poison: true, ..target_at(1.5, 5.0) };
    assert_eq!(plan_throw(feet, eye_y, &near, || 1.0).pow, 0.45);
    let far = ThrowTarget { has_slowness: true, has_poison: true, ..target_at(3.5, 5.0) };
    assert_eq!(plan_throw(feet, eye_y, &far, || 1.0).pow, 0.75);
}

/// `AbstractSkeleton`: `target.getY(0.3333333333333333)` is `position.y + getBbHeight() * progress`
/// (`Entity`), a multiply. For a 1.8-block target `h * 0.3333333333333333` and `h / 3.0` differ.
#[test]
fn skeleton_target_height_sample_is_a_multiply_by_one_third() {
    let shooter = Vec3::new(0.5, 64.0, 0.5);
    let eye_y = shooter.y + 1.74_f32 as f64;
    let target_feet = Vec3::new(8.5, 64.0, 0.5);
    let height = 1.8_f32;
    let aim = skeleton_arrow_aim(shooter, eye_y, target_feet, height);
    let expected_yd = (target_feet.y + height as f64 * 0.3333333333333333) - (eye_y - 0.10000000149011612);
    assert_eq!(aim.yd.to_bits(), expected_yd.to_bits());
    assert_eq!(aim.xd, 8.0);
    assert_eq!(aim.zd, 0.0);
    assert_eq!(aim.dist, 8.0);
}

/// `AbstractArrow.setBaseDamageFromMob` (`AbstractArrow`) adds the `power * 2.0F` float to the finished
/// `triangle(d * 0.11, 0.57425)`, which is `mode + dev * (nextDouble() - nextDouble())`.
#[test]
fn arrow_base_damage_sums_the_triangle_before_the_power_term() {
    for seed in 0..256_u64 {
        let power = 0.73_f32;
        let difficulty = 2;
        let mut draws = GameRng::from_seed(seed);
        let a = draws.next_f64();
        let b = draws.next_f64();
        let triangle = difficulty as f64 * 0.11 + 0.57425 * (a - b);
        let expected = (power * 2.0) as f64 + triangle;
        let mut got_draws = GameRng::from_seed(seed);
        let got = mob_arrow_base_damage(power, difficulty, || got_draws.next_f64());
        assert_eq!(got.to_bits(), expected.to_bits(), "seed {seed}");
    }
}
