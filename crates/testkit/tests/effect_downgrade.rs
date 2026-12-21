//! A downgrade keeps the effect. When a stronger instance's duration ends and a hidden weaker instance takes over,
//! `MobEffectInstance.tickServer` returns `hasRemainingDuration()` (`MobEffectInstance`), so
//! `LivingEntity.tickEffects` keeps the instance (`LivingEntity`). The `onEffectUpdated(effect, true)` callback
//! re-applies the attribute modifiers at the hidden amplifier (`LivingEntity`).
//!
//! The UHC case: a golden apple's Regeneration II over a longer Regeneration I falls back to Regeneration I. Speed is the
//! same shape with a visible attribute (`attribute.movement_speed`, `+0.2` per level, `AddMultipliedTotal`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health;
use beichen_server::gameplay::mobs;
use beichen_testkit::{FakeClient, TestServer};
use mc_rules::effects::{MobEffect, MobEffectInstance};

const N: &str = "EffectDown";

/// A joined player on the platform keeps the chunks ticking. Midnight keeps the zombies out of the sun.
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd("time set 18000");
    srv.tick_n(2);
    (srv, c)
}

/// The player downgrades from Speed II (2 ticks) onto the hidden Speed I (40 ticks): the instance stays at amplifier 0,
/// and the movement speed follows it (`base * 1.2`, not the Speed II value `base * 1.4`).
#[test]
fn player_downgrade_keeps_the_hidden_speed_i() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    let speed = MobEffect::from_name("minecraft:speed").expect("speed");
    let base = srv.player(N).attributes.value_now("movement_speed");
    assert!(health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(speed, 40, 0, false, true, true)
    ));
    assert!(health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(speed, 2, 1, false, true, true)
    ));
    let high = srv.player(N).attributes.value_now("movement_speed");
    assert!((high - base * 1.4).abs() < 1e-6 * base, "Speed II is applied: {high} vs {}", base * 1.4);

    srv.tick_n(3);
    let p = srv.player(N);
    let inst = p.effects.get(&speed.id).expect("the hidden Speed I takes over; the effect is not removed");
    assert_eq!(inst.amplifier, 0);
    assert!(inst.duration > 0, "the hidden instance keeps its remaining duration");
    let after = p.attributes.value_now("movement_speed");
    assert!((after - base * 1.2).abs() < 1e-6 * base, "Speed I's modifier replaces Speed II's: {after} vs {}", base * 1.2);
}

/// The same downgrade on a store mob: `mobs::apply_effect_to` attaches the Speed II modifier, and the downgrade swaps it
/// for the Speed I modifier (`LivingEntity.onEffectUpdated`, `LivingEntity`).
#[test]
fn mob_downgrade_keeps_the_hidden_speed_i_and_its_modifier() {
    let (mut srv, _c) = boot();
    let zombie = srv.summon_eid("minecraft:zombie", 3.5, 201.0, 0.5, "{NoAI:1b}");
    let speed = MobEffect::from_name("minecraft:speed").expect("speed");
    let speed_of = |srv: &TestServer| match &srv.server.entity_of(zombie).expect("zombie").data {
        EntData::Mob(m) => (
            m.living.effects.get(&speed.id).map(|i| i.amplifier),
            m.living.attributes.value_now("movement_speed"),
        ),
        _ => panic!("not a mob"),
    };
    let (none, base) = speed_of(&srv);
    assert_eq!(none, None);
    assert!(mobs::apply_effect_to(
        &mut srv.server,
        zombie,
        MobEffectInstance::with_details(speed, 40, 0, false, true, true)
    ));
    assert!(mobs::apply_effect_to(
        &mut srv.server,
        zombie,
        MobEffectInstance::with_details(speed, 2, 1, false, true, true)
    ));
    let (amp, high) = speed_of(&srv);
    assert_eq!(amp, Some(1));
    assert!((high - base * 1.4).abs() < 1e-6 * base, "Speed II modifier: {high} vs {}", base * 1.4);

    srv.tick_n(3);
    let (amp, after) = speed_of(&srv);
    assert_eq!(amp, Some(0), "the hidden Speed I takes over; the mob keeps the effect");
    assert!((after - base * 1.2).abs() < 1e-6 * base, "Speed I modifier replaces Speed II: {after} vs {}", base * 1.2);
}

#[test]
fn mob_effect_clear_resets_absorption_amount() {
    let (mut srv, _c) = boot();
    let absorption = MobEffect::from_name("minecraft:absorption").expect("absorption");
    let villager = srv.summon_eid("minecraft:villager", 3.5, 201.0, 0.5, "{NoAI:1b,Tags:[\"clr_all\"]}");
    let husk = srv.summon_eid("minecraft:husk", 5.5, 201.0, 0.5, "{NoAI:1b,Tags:[\"clr_one\"]}");
    let stats_of = |srv: &TestServer, eid: i32| match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => (m.living.health, m.living.absorption, m.living.effects.contains_key(&absorption.id)),
        _ => panic!("not a mob"),
    };

    assert!(mobs::apply_effect_to(
        &mut srv.server,
        villager,
        MobEffectInstance::with_details(absorption, 600, 2, false, true, true)
    ));
    assert!(mobs::apply_effect_to(
        &mut srv.server,
        husk,
        MobEffectInstance::with_details(absorption, 600, 2, false, true, true)
    ));
    assert!((stats_of(&srv, villager).1 - 12.0).abs() < 1e-3, "villager starts with 12 absorption");
    assert!((stats_of(&srv, husk).1 - 12.0).abs() < 1e-3, "husk starts with 12 absorption");

    srv.cmd("effect clear @e[tag=clr_all]");
    srv.cmd("effect clear @e[tag=clr_one] minecraft:absorption");
    srv.tick_n(1);

    let (_, v_abs, v_has) = stats_of(&srv, villager);
    let (_, h_abs, h_has) = stats_of(&srv, husk);
    assert!(!v_has && !h_has, "absorption effect removed from both mobs");
    assert_eq!(v_abs, 0.0, "blanket effect clear must reset mob AbsorptionAmount");
    assert_eq!(h_abs, 0.0, "selective absorption clear must reset mob AbsorptionAmount");

    let d1 = srv.cmd("damage @e[tag=clr_all,limit=1] 10 minecraft:generic");
    let d2 = srv.cmd("damage @e[tag=clr_one,limit=1] 10 minecraft:generic");
    assert!(d1.contains("Applied") && d2.contains("Applied"), "damage failed: {d1:?} / {d2:?}");
    srv.tick_n(1);
    assert!(
        (stats_of(&srv, villager).0 - 10.0).abs() < 1e-3,
        "villager health after 10 damage must be 10.0, got {}",
        stats_of(&srv, villager).0
    );
    assert!(
        (stats_of(&srv, husk).0 - 10.0).abs() < 1e-3,
        "husk health after 10 damage must be 10.0, got {}",
        stats_of(&srv, husk).0
    );
}
