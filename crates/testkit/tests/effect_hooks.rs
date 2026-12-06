//! The Oozing, Weaving and Infested effects (vanilla 26.3 `OozingMobEffect`, `WeavingMobEffect`,
//! `InfestedMobEffect`) on the live server: the death removal of a mob carrying the effect
//! (`LivingEntity.triggerOnDeathMobEffects`, `LivingEntity`) and the success tail of a hurt
//! (`LivingEntity.hurtServer`, `LivingEntity`). Plus `PotionContents.is(Potions.WATER)`
//! (`PotionContents`) for the cauldron.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::cauldron;
use beichen_server::gameplay::health::{effect_id, mk_simple_source};
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::item::Item;
use mc_protocol::item::{
    DataComponent, DataComponentPatch, ItemStack, MobEffectInstance, PotionContents,
};

const N: &str = "EffectHooks";

/// A joined player on the platform keeps the chunks ticking. Midnight keeps the zombies out of
/// the sun: the hurt loops run for up to 1200 ticks, and a burning zombie would die mid-test.
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd("time set 18000");
    srv.tick_n(2);
    (srv, c)
}

/// Summon a zombie and give it the mob effect `name` for a long time (`MobEffectInstance.new`).
fn zombie_with(srv: &mut TestServer, x: f64, z: f64, name: &str) -> i32 {
    let eid = srv.summon("minecraft:zombie", x, 201.0, z, "{}");
    let effect = mc_rules::effects::MobEffect::from_name(name).expect("effect");
    let instance = mc_rules::effects::MobEffectInstance::new(effect, 6000);
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.living.effects.insert(effect_id(name), instance);
        }
    }
    eid
}

/// Kill the zombie outright and run the 20-tick death animation until the removal lands.
fn kill_and_remove(srv: &mut TestServer, eid: i32) {
    assert!(hurt_mob(
        &mut srv.server,
        eid,
        &mk_simple_source("minecraft:generic"),
        1000.0,
        None
    ));
    srv.tick_until("the dead zombie is removed", 200, |s| {
        s.entity_of(eid).is_none_or(|e| e.removed)
    });
}

fn cobwebs_around(srv: &TestServer, x: i32, y: i32, z: i32) -> usize {
    let mut n = 0;
    for dx in -1..=1 {
        for dy in -1..=1 {
            for dz in -1..=1 {
                let pos = mc_data::math::BlockPos::new(x + dx, y + dy, z + dz);
                if srv.server.get_block(LevelId::OVERWORLD, pos).block().name()
                    == "minecraft:cobweb"
                {
                    n += 1;
                }
            }
        }
    }
    n
}

/// `OozingMobEffect.onMobRemoved` for `KILLED` (`OozingMobEffect`): the constant two slimes
/// spawn at the dead mob's feet (no slimes are nearby, so the cramming cap does not bite).
#[test]
fn an_oozing_zombie_leaves_two_slimes_when_it_dies() {
    let (mut srv, _c) = boot();
    let before = srv.eids_of("minecraft:slime").len();
    let zombie = zombie_with(&mut srv, 4.5, 4.5, "minecraft:oozing");
    kill_and_remove(&mut srv, zombie);
    assert_eq!(
        srv.eids_of("minecraft:slime").len(),
        before + 2,
        "oozing spawns two slimes on the death removal"
    );
}

/// `WeavingMobEffect.onMobRemoved` (`WeavingMobEffect`): a killed mob with the effect and
/// `mob_griefing` on leaves two or three cobwebs (`Mth.randomBetweenInclusive(2, 3)`) in the free cells
/// over sturdy ground around its block position.
#[test]
fn a_weaving_zombie_webs_the_ground_around_it_when_it_dies() {
    let (mut srv, _c) = boot();
    let zombie = zombie_with(&mut srv, 4.5, 4.5, "minecraft:weaving");
    kill_and_remove(&mut srv, zombie);
    let webs = cobwebs_around(&srv, 4, 201, 4);
    assert!((2..=3).contains(&webs), "two or three cobwebs, saw {webs}");
}

/// `InfestedMobEffect.onMobHurt` (`InfestedMobEffect`): a 10 % roll per hurt spawns one or two
/// silverfish. Sixty hurts 20 ticks apart leave the 0.9^60 chance of no spawn, so at least one must appear.
#[test]
fn an_infested_zombie_spawns_silverfish_when_hurt() {
    let (mut srv, _c) = boot();
    let zombie = zombie_with(&mut srv, 4.5, 4.5, "minecraft:infested");
    let before = srv.eids_of("minecraft:silverfish").len();
    for _ in 0..60 {
        assert!(hurt_mob(
            &mut srv.server,
            zombie,
            &mk_simple_source("minecraft:generic"),
            0.01,
            None
        ));
        srv.tick_n(20);
    }
    let spawned = srv.eids_of("minecraft:silverfish").len();
    assert!(
        spawned > before,
        "at least one silverfish spawned, saw {spawned} (was {before})"
    );
}

/// A mob without the Infested effect is hurt with no silverfish spawned: the hook needs the effect.
#[test]
fn a_plain_zombie_spawns_no_silverfish_when_hurt() {
    let (mut srv, _c) = boot();
    let zombie = srv.summon("minecraft:zombie", 4.5, 201.0, 4.5, "{}");
    let before = srv.eids_of("minecraft:silverfish").len();
    for _ in 0..20 {
        assert!(hurt_mob(
            &mut srv.server,
            zombie,
            &mk_simple_source("minecraft:generic"),
            0.01,
            None
        ));
        srv.tick_n(20);
    }
    assert_eq!(srv.eids_of("minecraft:silverfish").len(), before);
}

/// `PotionContents.is(Potions.WATER)` = `isPotionWithoutCustomEffects() && potion.is(WATER)`
/// (`PotionContents`): a water potion carrying a custom effect is not the cauldron's water.
#[test]
fn a_water_potion_with_custom_effects_is_not_cauldron_water() {
    let water = cauldron::water_potion().expect("water potion");
    assert!(cauldron::is_water_potion(&water), "plain water is water");
    let speed = mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:speed")
        .expect("speed") as i32;
    let mut mixed = water.clone();
    let potion = match mixed.patch.get_named("potion_contents") {
        Some(DataComponent::PotionContents(p)) => p.potion,
        _ => panic!("the water potion carries its contents"),
    };
    mixed.patch.set_named(
        "potion_contents",
        DataComponent::PotionContents(PotionContents {
            potion,
            custom_color: None,
            custom_effects: vec![MobEffectInstance {
                effect: speed,
                amplifier: 0,
                duration: 100,
                ambient: false,
                show_particles: true,
                show_icon: true,
                hidden_effect: None,
            }],
            custom_name: None,
        }),
    );
    assert!(
        !cauldron::is_water_potion(&mixed),
        "a custom effect makes it not water"
    );
    let plain_item = ItemStack {
        item: Item::from_name("minecraft:potion").expect("potion"),
        count: 1,
        patch: DataComponentPatch::default(),
    };
    assert!(
        !cauldron::is_water_potion(&plain_item),
        "no contents is not water"
    );
}
