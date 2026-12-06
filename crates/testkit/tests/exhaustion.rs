//! The exhaustion values the LIVE player paths spend, and the saturation
//! order they drain in.
//!
//! The constants themselves (`FoodConstants`), including
//! `EXHAUSTION_JUMP`/`EXHAUSTION_SPRINT_JUMP`, and the pure drain model are
//! unit-tested in `mc-rules::food` (`exhaustion_costs`). What was untested is
//! that the real server paths spend them: a landed attack, damage taken, and
//! the saturation-before-food drain order. The jump/sprint-jump values are
//! asserted at the constant level only: `ServerGamePacketListenerImpl
//!  Java` derives them from a `wasOnGround && !onGround && dy > 0`
//! move-packet transition, which the testkit's synthetic move stream cannot
//! produce (an upward step from a standing box always trips
//! `isEntityCollidingWithAnythingNew`).

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Exh";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 3);
    (srv, c)
}

fn exhaustion(srv: &TestServer) -> f32 {
    srv.player(N).food_data.exhaustion_level
}

fn reset(srv: &mut TestServer) {
    let p = srv.player_mut(N);
    p.food_data.exhaustion_level = 0.0;
    p.food_data.saturation_level = 5.0;
    p.food_data.food_level = 20;
}

/// `Player.attack` (`Player`): a landed hit costs
/// `EXHAUSTION_ATTACK` 0.1. A swing that misses costs nothing.
#[test]
fn a_landed_attack_costs_exhaustion() {
    let (mut srv, mut c) = boot();
    reset(&mut srv);
    // A mob right in front of the player.
    let out = srv.cmd("summon minecraft:cow 2.5 201 0.5 {}");
    assert!(out.contains("Summoned"), "cow summoned: {out}");
    let cow = *srv.eids_of("minecraft:cow").last().expect("the cow");
    c.attack(&mut srv, cow);
    let after = exhaustion(&srv);
    assert!(
        (after - 0.1).abs() < 1.0e-4,
        "a landed attack costs 0.1 (got {after})"
    );
}

/// A landed attack with no mob in reach spends nothing (the `Player.attack`
/// exhaustion is inside the `if (entity != null)` branch).
#[test]
fn a_whiffed_attack_costs_nothing() {
    let (mut srv, mut c) = boot();
    reset(&mut srv);
    c.send(
        mc_protocol::packets::play_serverbound::Punch::ID,
        &mc_protocol::packets::play_serverbound::Punch,
    );
    // A negative check: the swing must be applied at dispatch before the absence of exhaustion means anything.
    c.sync_settled(&mut srv, 1);
    assert!(
        exhaustion(&srv).abs() < 1.0e-6,
        "an air swing costs nothing (got {})",
        exhaustion(&srv)
    );
}

/// `LivingEntity.hurtServer` → `player.causeFoodExhaustion(
/// damageSource.getFoodExhaustion())`: taking damage costs the
/// type's exhaustion (lava 0.1).
#[test]
fn taking_damage_costs_the_damage_types_exhaustion() {
    let (mut srv, _c) = boot();
    reset(&mut srv);
    let eid = srv.eid(N);
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:cactus");
    beichen_server::gameplay::health::hurt_player(&mut srv.server, eid, src, 1.0, None);
    let ty = mc_rules::damage::damage_type("minecraft:cactus").expect("cactus");
    let after = exhaustion(&srv);
    assert!(
        (after - ty.exhaustion).abs() < 1.0e-4,
        "cactus damage costs {} (got {after})",
        ty.exhaustion
    );
}

/// `FoodData.tick` (`FoodData`): the `EXHAUSTION_DROP` quantum (4.0)
/// drains SATURATION first, and only the overflow touches the food bar.
#[test]
fn saturation_drains_before_the_food_bar() {
    let (mut srv, _c) = boot();
    {
        let p = srv.player_mut(N);
        p.food_data.food_level = 20;
        p.food_data.saturation_level = 5.0;
        // `FoodData.tick` drains only while `exhaustionLevel > 4.0F`
        // (`FoodData`) — exactly 4.0 does NOT drop.
        p.food_data.exhaustion_level = 4.5;
    }
    srv.tick();
    let p = srv.player(N);
    assert!(
        (p.food_data.saturation_level - 4.0).abs() < 1.0e-4,
        "one drop consumes 1 saturation (got {})",
        p.food_data.saturation_level
    );
    assert_eq!(p.food_data.food_level, 20, "the food bar is untouched");

    // With saturation gone the next quantum eats the food bar.
    {
        let p = srv.player_mut(N);
        p.food_data.saturation_level = 0.0;
        p.food_data.exhaustion_level = 4.5;
    }
    srv.tick();
    assert_eq!(
        srv.player(N).food_data.food_level,
        19,
        "an empty saturation bar means the food level pays"
    );
}

/// `HungerMobEffect.applyEffectTick` (HungerMobEffect) runs every tick
/// (`shouldApplyEffectTickThisTick` is true) and calls
/// `Player.causeFoodExhaustion(0.005 * (amplifier + 1))` (Player).
/// Amplifier 255 is 1.28 a tick. A creative player's `causeFoodExhaustion` is a no-op
/// (`abilities.invulnerable`), so the same effect costs nothing there. The hunger
/// tick used to call `addExhaustion` directly and skipped that gate.
#[test]
fn hunger_effect_costs_per_tick_in_survival_and_nothing_in_creative() {
    let (mut srv, _c) = boot();
    reset(&mut srv);
    let out = srv.cmd(&format!("effect give {N} minecraft:hunger 10 255 true"));
    assert!(out.contains("Applied"), "hunger applied: {out}");
    srv.tick();
    let after_one = exhaustion(&srv);
    assert!(
        (after_one - 1.28).abs() < 1.0e-3,
        "one tick of hunger 255 costs 1.28 (got {after_one})"
    );

    srv.cmd(&format!("effect clear {N}"));
    reset(&mut srv);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.cmd(&format!("effect give {N} minecraft:hunger 10 255 true"));
    for _ in 0..3 {
        srv.tick();
    }
    assert!(
        exhaustion(&srv).abs() < 1.0e-6,
        "creative players spend no exhaustion from hunger (got {})",
        exhaustion(&srv)
    );
}

/// `Player.actuallyHurt` (Player): `causeFoodExhaustion` runs only
/// when the damage left after armor, resistance and absorption is not zero.
/// Resistance 255 zeroes the hit, so cactus costs nothing.
#[test]
fn damage_fully_resisted_costs_no_exhaustion() {
    let (mut srv, _c) = boot();
    reset(&mut srv);
    srv.cmd(&format!("effect give {N} minecraft:resistance 10 255 true"));
    let eid = srv.eid(N);
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:cactus");
    beichen_server::gameplay::health::hurt_player(&mut srv.server, eid, src, 1.0, None);
    assert!(
        exhaustion(&srv).abs() < 1.0e-6,
        "a hit resistance zeroes costs nothing (got {})",
        exhaustion(&srv)
    );
}

/// `ServerPlayer.checkMovementStatistics` (ServerPlayer): lava is
/// not water (`FluidTags.WATER` in `isInWater`, `isEyeInFluid`, `isSwimming`), so a
/// sprint on the ground inside lava takes the ground branch, 0.1 per metre
/// . The water-only branches must not charge it at 0.01 per metre.
#[test]
fn sprinting_through_lava_is_a_ground_sprint_not_a_swim() {
    let (mut srv, mut c) = boot();
    reset(&mut srv);
    srv.cmd("fill 2 201 2 5 201 5 minecraft:lava");
    srv.tp(N, 3.5, 201.0, 3.5);
    c.sync(&mut srv, 3);
    reset(&mut srv);
    srv.player_mut(N).input_sprint = true;
    c.move_to(&mut srv, 3.8, 201.0, 3.5, true);
    let after = exhaustion(&srv);
    assert!(
        (after - 0.03).abs() < 1.0e-3,
        "a 0.3 m sprint on the ground in lava costs 0.1 per metre (got {after})"
    );
}

/// `ServerPlayer.checkMovementStatistics` (ServerPlayer): standing in water with the eyes out
/// costs 0.01 per metre of HORIZONTAL distance. The 3D cost is the eye-in-water branch. A
/// rise of 0.4 m with 0.3 m across must cost 0.003, not the 3D 0.005.
#[test]
fn standing_in_water_costs_per_horizontal_metre() {
    let (mut srv, mut c) = boot();
    reset(&mut srv);
    // One water layer at y=201: the feet are in water, the eyes (y+1.62) are in air.
    srv.cmd("fill 2 201 2 5 201 5 minecraft:water");
    srv.tp(N, 3.5, 201.0, 3.5);
    c.sync(&mut srv, 3);
    // Not airborne from a jump: the rise must not look like `jumpFromGround` (ServerPlayer).
    c.move_to(&mut srv, 3.5, 201.0, 3.5, false);
    reset(&mut srv);
    c.move_to(&mut srv, 3.8, 201.4, 3.5, false);
    let after = exhaustion(&srv);
    assert!(
        (after - 0.003).abs() < 1.0e-4,
        "0.3 m across in water with the eyes out costs 0.01 per horizontal metre (got {after})"
    );
}

/// `SaturationMobEffect.applyEffectTick` → `FoodData.eat(amplifier + 1, 1.0)` (SaturationMobEffect,
/// FoodData): from an empty bar, a saturation 255 tick fills food to 20 and saturation to the food
/// level, 20. `hungerFull` in the packet_diff `hunger` scenario relies on this for every step.
#[test]
fn saturation_effect_refills_food_and_saturation_from_empty() {
    let (mut srv, _c) = boot();
    reset(&mut srv);
    {
        let p = srv.player_mut(N);
        p.food_data.food_level = 0;
        p.food_data.saturation_level = 0.0;
    }
    srv.cmd(&format!("effect give {N} minecraft:saturation 1 255 true"));
    srv.tick();
    let fd = &srv.player(N).food_data;
    assert_eq!(fd.food_level, 20, "food refilled");
    assert!(
        (fd.saturation_level - 20.0).abs() < 1.0e-4,
        "saturation refilled to the food level (got {})",
        fd.saturation_level
    );
}

/// `ServerPlayer.checkMovementStatistics` (ServerPlayer): `isSwimming()` is tested before the eye
/// branch and costs 0.01 per metre of the 3D distance. The SWIMMING flag is set while sprinting in water, so a
/// swimming player with the eyes out of the water still pays 3D: 0.3 m across and 0.4 m up is 0.005, not 0.003.
#[test]
fn swimming_flag_costs_the_3d_distance_with_the_eyes_out() {
    let (mut srv, mut c) = boot();
    reset(&mut srv);
    srv.cmd("fill 2 201 2 5 201 5 minecraft:water");
    srv.tp(N, 3.5, 201.0, 3.5);
    c.sync(&mut srv, 3);
    c.move_to(&mut srv, 3.5, 201.0, 3.5, false);
    reset(&mut srv);
    {
        let p = srv.player_mut(N);
        p.input_sprint = true;
        p.shared_flag_bits |= beichen_player::shared_flags::SWIMMING;
    }
    c.move_to(&mut srv, 3.8, 201.4, 3.5, false);
    let after = exhaustion(&srv);
    assert!(
        (after - 0.005).abs() < 1.0e-4,
        "a swimming move costs 0.01 per 3D metre (got {after})"
    );
}
