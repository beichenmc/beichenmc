//! combat.js in-process: melee damage numbers vs the vanilla baseline
//! (`combat.json`): diamond-sword full hit 7.0, crit 10.5, knockback
//! impulse ~0.539 b/t, full diamond armor → 1.89, shield blocks to 0.
//!
//! Server side reads `attack_strength_ticks` (ticks since last hit) for the
//! cooldown scalar and `fall_distance > 0 && !on_ground` for the crit check
//! — identical conditions the mineflayer bot relied on.

use beichen_testkit::{FakeClient, TestServer};

const A: &str = "CbtA";
const V: &str = "CbtV";

fn setup(srv: &mut TestServer) -> (FakeClient, FakeClient) {
    let mut a = FakeClient::connect(srv, A);
    let v = FakeClient::connect(srv, V);
    srv.give(A, "diamond_sword", 1);
    a.hold(srv, "diamond_sword");
    (a, v)
}

/// tp both onto the platform edge-to-edge (2 m apart = in melee range).
fn reset(srv: &mut TestServer, a: &mut FakeClient, v: &mut FakeClient) {
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(V, 2.5, 201.0, 0.5);
    a.sync(srv, 6);
    v.sync(srv, 6);
}

/// One full-cooldown hit: wait out the attack-strength timer first
/// (`attack_speed` 1.6 → 12.5 ticks; round up generously).
fn full_hit(srv: &mut TestServer, a: &mut FakeClient, v: &mut FakeClient) -> f32 {
    a.sync(srv, 15);
    // Face the victim's eye line (mineflayer `face` → `lookAt`).
    a.look_at(srv, mc_data::math::Vec3 { x: 2.5, y: 202.2, z: 0.5 });
    let h0 = srv.health(V);
    let veid = srv.eid(V);
    a.attack(srv, veid);
    v.sync(srv, 12);
    h0 - srv.health(V)
}

#[test]
fn melee_damage_matches_vanilla_baseline() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let (mut a, mut v) = setup(&mut srv);
    reset(&mut srv, &mut a, &mut v);

    // --- bare full-cooldown diamond sword: baseline full_damage 7.0 ---
    let mut hits = Vec::new();
    for _ in 0..3 {
        // heal between samples (instant_health equivalent: direct set +
        // resync — the bot used `effect give instant_health 1 10`).
        srv.player_mut(V).health = 20.0;
        srv.player(V).sync_health();
        reset(&mut srv, &mut a, &mut v);
        hits.push(full_hit(&mut srv, &mut a, &mut v));
    }
    let d_full = hits.iter().cloned().fold(0.0f32, f32::max);
    assert!(
        (d_full - 7.0).abs() < 0.01,
        "full sword hit: baseline 7.0, got {hits:?}"
    );

    // --- crit: airborne + falling + not sprinting → 1.5× (baseline 10.5) ---
    let mut crits = Vec::new();
    for _ in 0..3 {
        srv.player_mut(V).health = 20.0;
        srv.player(V).sync_health();
        reset(&mut srv, &mut a, &mut v);
        a.sync(&mut srv, 15); // full cooldown
        // Hop: lift the attacker, then descend so `fall_distance` > 0 at
        // the attack tick (`canCriticalAttack` needs falling + !on_ground).
        srv.tp(A, 0.5, 201.7, 0.5);
        a.sync(&mut srv, 4);
        a.move_to(&mut srv, 0.5, 201.4, 0.5, false);
        let veid = srv.eid(V);
        a.attack(&mut srv, veid);
        v.sync(&mut srv, 12);
        crits.push(20.0 - srv.health(V));
    }
    let d_crit = crits.iter().cloned().fold(0.0f32, f32::max);
    assert!(
        (d_crit - 10.5).abs() < 0.01,
        "crit: baseline 10.5, got {crits:?}"
    );
    assert!(d_crit > d_full, "crit {d_crit} must beat plain {d_full}");

    // --- knockback impulse on the victim (baseline ~0.539 b/t) ---
    srv.player_mut(V).health = 20.0;
    srv.player(V).sync_health();
    reset(&mut srv, &mut a, &mut v);
    a.sync(&mut srv, 15);
    let veid = srv.eid(V);
    a.attack(&mut srv, veid);
    v.sync(&mut srv, 12);
    let vel = v.motions.get(&veid).copied();
    let speed = vel.map(|m| (m.x * m.x + m.y * m.y + m.z * m.z).sqrt()).unwrap_or(0.0);
    assert!(speed > 0.2, "knockback impulse {speed} (baseline 0.539)");
    // `LivingEntity.knockback` vertical: `min(0.4, deltaY/2 + 0.4)` where
    // the server's `deltaMovement` for a standing player carries one
    // `travelInAir` gravity step: (0 - 0.08) * 0.98 = -0.0784 → 0.3608
    // (LivingEntity + 2432-2443; oracle kb_diff.js).
    let vy = vel.map(|m| m.y).unwrap_or(0.0);
    assert!(
        (vy - 0.3608).abs() < 1e-3,
        "knockback y {vy} (vanilla 0.3608 = 0.4 + (-0.0784)/2)"
    );
}

#[test]
fn armor_reduces_and_shield_blocks() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let (mut a, mut v) = setup(&mut srv);
    reset(&mut srv, &mut a, &mut v);

    // Full diamond armor on the victim via client clicks (bot.equip —
    // flats 5..8 are head/chest/legs/feet).
    for (item, dst) in [
        ("diamond_helmet", 5i16),
        ("diamond_chestplate", 6i16),
        ("diamond_leggings", 7i16),
        ("diamond_boots", 8i16),
    ] {
        srv.give(V, item, 1);
        v.sync(&mut srv, 4);
        v.equip_armor(&mut srv, item, dst);
    }
    let d_arm = {
        srv.player_mut(V).health = 20.0;
        srv.player(V).sync_health();
        full_hit(&mut srv, &mut a, &mut v)
    };
    assert!(
        (d_arm - 1.89).abs() < 0.1,
        "armored hit: baseline 1.89, got {d_arm}"
    );

    // Shield raised → melee blocked to 0 (baseline shielded_damage 0).
    srv.give(V, "shield", 1);
    v.sync(&mut srv, 4);
    v.to_offhand(&mut srv, "shield");
    // Face the attacker — vanilla `blockedByShield` checks the horizontal
    // blocking angle against the victim's facing.
    v.look_at(&mut srv, mc_data::math::Vec3 { x: 0.5, y: 202.2, z: 0.5 });
    v.use_item(&mut srv, 1); // raise the off-hand shield
    v.sync(&mut srv, 5);
    assert!(
        srv.player(V).use_item_stack.is_some(),
        "victim should be blocking"
    );
    let d_shield = {
        srv.player_mut(V).health = 20.0;
        srv.player(V).sync_health();
        full_hit(&mut srv, &mut a, &mut v)
    };
    assert!(d_shield < 1.0, "shielded hit: baseline 0, got {d_shield}");

    // Axe hit disables the shield (baseline axe_vs_shield_damage 0 but
    // usingHeldItem flips false — the disable, not the damage, is asserted).
    srv.give(A, "diamond_axe", 1);
    a.sync(&mut srv, 4);
    a.hold(&mut srv, "diamond_axe");
    a.sync(&mut srv, 15);
    let veid = srv.eid(V);
    a.attack(&mut srv, veid);
    v.sync(&mut srv, 12);
    assert!(
        srv.player(V).use_item_stack.is_none(),
        "axe hit must disable the shield"
    );
}

#[test]
fn friendly_fire_off_stops_melee_damage_between_teammates() {
    // `Player.canHarmPlayer` (`Player`): a teammate hit is refused
    // while the team has friendly fire off, and `Scoreboard::can_harm` is what
    // the hurt path consults. The same hit must land once friendly fire is on
    // again, so the assertion is a pair.
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    let mut v = FakeClient::connect(&mut srv, V);
    reset(&mut srv, &mut a, &mut v);
    srv.cmd("team add red");
    srv.cmd(&format!("team join red {A}"));
    srv.cmd(&format!("team join red {V}"));

    srv.cmd("team modify red friendlyFire false");
    let no_damage = full_hit(&mut srv, &mut a, &mut v);
    assert_eq!(no_damage, 0.0, "a teammate hit is refused with friendly fire off");

    srv.cmd("team modify red friendlyFire true");
    let damage = full_hit(&mut srv, &mut a, &mut v);
    assert!(damage > 0.0, "the same hit lands with friendly fire on ({damage})");
}

/// The difficulty-scaling rule that `profiles/meetups.toml` relies on
/// (`crates/rules/src/damage.rs:900-911`, vanilla `Player`):
/// a `when_caused_by_living_non_player` source scales **only** when the
/// causing entity is a living non-player. `minecraft:player_attack` is caused
/// by a player, so PvP is difficulty-independent at `10.0` everywhere —
/// while the same type caused by a mob is halved on EASY and ×1.5 on HARD.
///
/// (Measured at the rule, not through the client harness: a `tp` in the
/// harness applies difficulty-scaled fall damage that would contaminate the
/// health delta.)
#[test]
fn difficulty_scaling_depends_on_the_causing_entity() {
    use mc_rules::damage::{scale_player_damage, DamageSource, Difficulty};
    let src = |caused_by_mob: bool| DamageSource {
        ty: mc_rules::damage::damage_type("minecraft:player_attack").expect("player_attack"),
        causing: None,
        direct: None,
        source_position: None,
        direct_position: None,
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: caused_by_mob,
        causing_is_player: !caused_by_mob,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    };
    for difficulty in [
        Difficulty::Peaceful,
        Difficulty::Easy,
        Difficulty::Normal,
        Difficulty::Hard,
    ] {
        assert_eq!(
            scale_player_damage(10.0, &src(false), difficulty),
            10.0,
            "{difficulty:?}: a player-caused player_attack never scales"
        );
    }
    // Same type, mob-caused: the `when_caused_by_living_non_player` arm fires.
    assert_eq!(scale_player_damage(10.0, &src(true), Difficulty::Peaceful), 0.0);
    assert_eq!(scale_player_damage(10.0, &src(true), Difficulty::Easy), 6.0);
    assert_eq!(scale_player_damage(10.0, &src(true), Difficulty::Normal), 10.0);
    assert_eq!(scale_player_damage(10.0, &src(true), Difficulty::Hard), 15.0);
}

/// `always`-scaled types ignore the causing entity entirely: the four
/// registry entries with `scaling: always` are bad_respawn_point, explosion,
/// player_explosion and sonic_boom. An explosion therefore *is* zeroed on
/// PEACEFUL and ×1.5 on HARD even when a player caused it — the one place
/// where production's `hard` changes what players feel.
#[test]
fn always_scaled_types_scale_even_when_player_caused() {
    use mc_rules::damage::{scale_player_damage, DamageSource, Difficulty};
    let explosion = DamageSource {
        ty: mc_rules::damage::damage_type("minecraft:explosion").expect("explosion"),
        causing: None,
        direct: None,
        source_position: None,
        direct_position: None,
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: true,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    };
    assert_eq!(scale_player_damage(10.0, &explosion, Difficulty::Peaceful), 0.0);
    assert_eq!(scale_player_damage(10.0, &explosion, Difficulty::Normal), 10.0);
    assert_eq!(scale_player_damage(10.0, &explosion, Difficulty::Hard), 15.0);
}

/// A Purpur-override profile with `difficulty: hard` preserves hard difficulty.
#[test]
fn purpur_override_profile_uses_hard_difficulty() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
    let srv = TestServer::with_profile_dir("test-purpur-overrides", dir).expect("boot fixture profile");
    assert_eq!(
        srv.server.core.config.difficulty, "hard",
        "fixture profile sets difficulty=hard"
    );
}

/// `Player.getCurrentItemAttackStrengthDelay` is `(float)(1.0 / attributeValue * 20.0)` (Player): the
/// divide is a double. Oracle `VanillaCombatOracle` `strength` with attack speed 1.5 (test_combat_parity.py --seed 7,
/// case 19) gives delay `41555555`; a float divide gives `41555556`, and 1.5 is exact in both.
#[test]
fn attack_strength_delay_divides_in_double() {
    assert_eq!(mc_rules::attack::attack_strength_delay(1.5).to_bits(), 0x4155_5555);
}

/// `AbstractArrow.onHitEntity` (AbstractArrow): `float pow = (float)getDeltaMovement().length()`, then
/// `Mth.ceil(pow * baseDamage)`. A speed of 3.0000000001 rounds to 3.0f, so 2.0 base damage is 6, not 7.
#[test]
fn arrow_damage_rounds_speed_to_float_first() {
    assert_eq!(mc_rules::projectile::arrow_damage(3.0000000001, 2.0), 6);
}

/// `LivingEntity.applyItemBlocking` (LivingEntity): a source exactly on the victim gives a zero
/// `Vec3.normalize` (Vec3), so `acos(0)` is a right angle, not the degenerate PI.
#[test]
fn shield_angle_of_a_coincident_source_is_a_right_angle() {
    let angle = mc_rules::damage::blocking_angle(0.5, 0.5, 0.0, 0.5, 0.5);
    assert_eq!(angle.to_bits(), std::f64::consts::FRAC_PI_2.to_bits());
}

/// `AbstractArrow.doKnockback` (AbstractArrow): `movement.lengthSqr() > 0.0` gates the push, so an arrow
/// falling straight down, or a target with full knockback resistance, pushes nothing.
#[test]
fn arrow_punch_pushes_nothing_without_horizontal_motion() {
    use mc_data::math::Vec3;
    assert_eq!(mc_rules::projectile::arrow_knockback(Vec3::new(0.0, -2.0, 0.0), 1.0, 0.0), None);
    assert_eq!(mc_rules::projectile::arrow_knockback(Vec3::new(3.0, 0.0, 0.0), 1.0, 1.0), None);
}

/// `Vec3.normalize` returns ZERO below 9.999999747378752E-6 (Vec3), not for exact zero only: a horizontal
/// velocity of 5e-6 gives no push.
#[test]
fn vec3_normalize_zeroes_below_vanilla_epsilon() {
    use mc_data::math::Vec3;
    assert_eq!(mc_rules::projectile::arrow_knockback(Vec3::new(5e-6, -1.0, 0.0), 1.0, 0.0), None);
    assert!(mc_rules::projectile::arrow_knockback(Vec3::new(1e-3, -1.0, 0.0), 1.0, 0.0).is_some());
}
