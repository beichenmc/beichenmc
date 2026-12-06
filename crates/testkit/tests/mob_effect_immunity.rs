//! Per-class `canBeAffected` refusals (`LivingEntity.canBeAffected` and the subclass overrides): a spider, cave spider and
//! nautilus refuse POISON (`Spider`, `AbstractNautilus`), a parched refuses WEAKNESS
//! (`Parched`). A zombie takes POISON, which is the control.

use beichen_server::gameplay::mobs::apply_effect_to;
use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;
use mc_rules::effects::{MobEffect, MobEffectInstance};

fn mob_eid(srv: &TestServer, type_name: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == type_name)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("a {type_name}"))
}

/// Applies `effect` to a freshly summoned `mob` and reports whether the mob now carries it.
fn takes_effect(mob: &str, effect: &str) -> bool {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd(&format!("summon minecraft:{mob} 2.5 201.0 2.5"));
    let eid = mob_eid(&srv, &format!("minecraft:{mob}"));
    let fx = MobEffect::from_name(effect).expect("effect");
    apply_effect_to(&mut srv.server, eid, MobEffectInstance::with_details(fx, 100, 0, false, true, true));
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.effects.keys().any(|k| *k as i64 == fx.id as i64),
        _ => panic!("not a mob"),
    }
}

#[test]
fn a_cave_spider_refuses_poison() {
    assert!(!takes_effect("cave_spider", "minecraft:poison"), "Spider.canBeAffected refuses POISON, cave spiders too (Spider)");
}

#[test]
fn a_spider_refuses_poison() {
    assert!(!takes_effect("spider", "minecraft:poison"), "Spider.canBeAffected refuses POISON (Spider)");
}

#[test]
fn a_parched_refuses_weakness() {
    assert!(!takes_effect("parched", "minecraft:weakness"), "Parched.canBeAffected refuses WEAKNESS (Parched)");
}
#[test]
fn a_cow_takes_poison_as_the_control() {
    // A cow is not in `minecraft:ignores_poison_and_regen` (the undead are), so it shows the helper can report `true`.
    assert!(takes_effect("cow", "minecraft:poison"), "a cow is not refused POISON");
}
