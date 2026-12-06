//! `LivingEntity.hurtServer`'s full-damage branch sets `hurtDuration = 10; hurtTime = hurtDuration`
//! (`LivingEntity`) with no block or impact gate; only `markHurt` and the knockback are gated on
//! `!NO_IMPACT` (`LivingEntity`). `minecraft:drown` is in `#no_impact`, so a drowning hit still starts the
//! hurt timer and does not mark the mob hurt.
//!
//! `LivingEntity.baseTick` runs the hurt, damage-cooldown and player-memory countdowns before `tickEffects()`,
//! so a poison hit that lands on a tick leaves `hurtTime` at ten, not at nine. A mob attacker is forgotten once the hit is
//! more than 100 ticks old (`LivingEntity`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::{apply_effect_to, hurt_mob};
use beichen_testkit::TestServer;
use mc_rules::effects::{MobEffect, MobEffectInstance};
use mc_rules::enchant::EntityQuery;

fn cow_setup() -> (TestServer, i32) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("summon minecraft:cow 2.5 201.0 2.5 {}");
    let cow = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:cow")
        .map(|e| e.eid)
        .expect("a cow");
    (srv, cow)
}

fn hurt_time_and_health(srv: &TestServer, eid: i32) -> (i32, f32) {
    match &srv.server.entity_of(eid).expect("cow").data {
        EntData::Mob(m) => (m.living.hurt_time, m.living.health),
        _ => panic!("not a mob"),
    }
}

fn last_hurt_by_mob(srv: &TestServer, eid: i32) -> Option<i32> {
    match &srv.server.entity_of(eid).expect("cow").data {
        EntData::Mob(m) => m.ai.state.last_hurt_by_mob.map(|r| r.id),
        _ => None,
    }
}

#[test]
fn a_no_impact_hit_still_starts_the_mob_hurt_timer() {
    let (mut srv, cow) = cow_setup();
    let src = mk_simple_source("minecraft:drown");
    assert!(hurt_mob(&mut srv.server, cow, &src, 1.0, None), "the cow takes the drowning hit");
    assert_eq!(
        hurt_time_and_health(&srv, cow).0,
        10,
        "the full-damage branch sets hurtTime = 10 with no impact gate (LivingEntity)"
    );
}

#[test]
fn a_poison_hit_leaves_the_hurt_timer_at_ten_not_nine() {
    let (mut srv, cow) = cow_setup();
    let poison = MobEffect::from_name("minecraft:poison").expect("poison");
    apply_effect_to(&mut srv.server, cow, MobEffectInstance::with_details(poison, 100, 0, false, true, true));
    let mut seen_hit = false;
    let mut last_health = hurt_time_and_health(&srv, cow).1;
    for _ in 0..60 {
        srv.tick();
        let (hurt_time, health) = hurt_time_and_health(&srv, cow);
        if health < last_health {
            seen_hit = true;
            assert_eq!(
                hurt_time, 10,
                "tickEffects runs after the hurt countdown (LivingEntity): the poison hit leaves hurtTime at 10"
            );
        }
        last_health = health;
    }
    assert!(seen_hit, "poison damaged the cow within 60 ticks");
}

#[test]
fn a_mob_attacker_is_forgotten_after_a_hundred_ticks() {
    let (mut srv, cow) = cow_setup();
    srv.cmd("summon minecraft:zombie 3.5 201.0 2.5 {NoAI:1b}");
    let zombie = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:zombie")
        .map(|e| e.eid)
        .expect("a zombie");
    // A hit whose causing entity is a zombie (a mob attacker, not a player).
    let mut src = mk_simple_source("minecraft:mob_attack");
    src.causing = Some(EntityQuery { entity_type_name: Some("minecraft:zombie"), ..Default::default() });
    src.direct = src.causing;
    assert!(hurt_mob(&mut srv.server, cow, &src, 1.0, Some(zombie)), "the cow takes the zombie's hit");
    assert_eq!(last_hurt_by_mob(&srv, cow), Some(zombie), "the zombie is the cow's last attacker");
    srv.tick_n(105);
    assert_eq!(last_hurt_by_mob(&srv, cow), None, "the attacker is forgotten after 100 ticks (LivingEntity)");
}

/// `LivingEntity.hurtServer` returns before `resolveMobResponsibleForDamage` when the window refuses the hit
/// (`LivingEntity`): a refused hit does not make its attacker the mob's `lastHurtByMob`.
#[test]
fn a_refused_hit_does_not_stamp_its_attacker() {
    let (mut srv, cow) = cow_setup();
    srv.cmd("summon minecraft:zombie 3.5 201.0 2.5 {NoAI:1b}");
    srv.cmd("summon minecraft:zombie 4.5 201.0 2.5 {NoAI:1b}");
    let zombie_at = |srv: &TestServer, x: f64| {
        srv.server
            .overworld()
            .entities
            .iter()
            .find(|e| !e.removed && e.kind.type_name() == "minecraft:zombie" && (e.pos.x - x).abs() < 0.01)
            .map(|e| e.eid)
            .expect("a zombie")
    };
    let (first, second) = (zombie_at(&srv, 3.5), zombie_at(&srv, 4.5));
    let zombie_hit = || {
        let mut src = mk_simple_source("minecraft:mob_attack");
        src.causing = Some(EntityQuery { entity_type_name: Some("minecraft:zombie"), ..Default::default() });
        src.direct = src.causing;
        src
    };
    assert!(hurt_mob(&mut srv.server, cow, &zombie_hit(), 1.0, Some(first)), "the first zombie's hit lands");
    assert!(
        !hurt_mob(&mut srv.server, cow, &zombie_hit(), 0.5, Some(second)),
        "a hit within the window that does not exceed lastHurt is refused"
    );
    assert_eq!(last_hurt_by_mob(&srv, cow), Some(first), "the refused hit does not stamp its attacker");
}
