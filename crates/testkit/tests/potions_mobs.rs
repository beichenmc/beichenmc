//! Potions on mobs (plan P2) and potion-adjacent items (P3).
//!
//! Vanilla anchors:
//! - `ThrownSplashPotion.onHitAsPotion` (`ThrownSplashPotion`):
//!   every `LivingEntity` in `potionAabb.inflate(4, 2, 4)` with distance
//!   `< 16`; `HealOrHarmMobEffect` inverts for `isInvertedHealAndHarm`
//!   (undead), `HealOrHarmMobEffect`.
//! - `AreaEffectCloud.serverTick` (`AreaEffectCloud`): living
//!   entities in the cloud box get its effects if `canBeAffected` allows.
//! - `ImbueRecipe` (`ImbueRecipe`): 8 arrows around a lingering
//!   potion → 8 tipped arrows with the potion's `potion_contents`.
//! - `MushroomCow.mobInteract` (`MushroomCow`): a brown
//!   mooshroom fed a flower stores its stew effects; a bowl then yields
//!   suspicious stew.
//! - `BottleItem.use` (`BottleItem`): a glass bottle near a
//!   dragon-owned cloud yields dragon's breath and shrinks the cloud 0.5.
//! - `Witch.aiStep` (`Witch`): a hurt witch drinks healing.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack, PotionContents};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "PotM";

/// Boot, platform, survival player at (0.5, 201, 0.5), night (no zombie
/// sunburn muddying health checks).
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("time set 18000");
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// `/summon` with NBT; returns the new eid.
fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64, nbt: &str) -> i32 {
    srv.summon_eid(kind, x, y, z, nbt)
}

fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.health,
        _ => panic!("not a mob"),
    }
}

fn has_effect(srv: &TestServer, eid: i32, effect: &str) -> bool {
    let id = mc_rules::effects::MobEffect::from_name(effect).expect("effect").id;
    srv.server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.living.effects.contains_key(&id)))
}

fn potion_stack(item: &str, potion: &str) -> ItemStack {
    let mut patch = DataComponentPatch::default();
    patch.set_named(
        "potion_contents",
        DataComponent::PotionContents(PotionContents {
            potion: mc_data::registry::protocol_id("minecraft:potion", potion),
            custom_color: None,
            custom_effects: Vec::new(),
            custom_name: None,
        }),
    );
    ItemStack { item: mc_data::item::Item::from_name(item).expect("item"), count: 1, patch }
}

fn named(item: &str) -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name(item).expect("item"),
        count: 1,
        patch: DataComponentPatch::default(),
    }
}

/// First server-side inventory stack of `item`.
fn inv_stack(srv: &mut TestServer, item: &str) -> Option<ItemStack> {
    srv.player_mut(N)
        .inventory
        .slots
        .iter()
        .filter_map(|s| s.0.clone())
        .find(|s| s.item.name() == item)
}

/// A splash potion of healing thrown at the feet heals a hurt cow and harms
/// a zombie (undead invert instant health). A zombie 3 blocks up stays out:
/// the effect box only reaches 2 blocks vertically.
#[test]
fn splash_healing_heals_cow_and_harms_undead() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let cow = summon(&mut srv, "cow", 1.5, 201.0, 0.5, "{NoAI:1b,Health:4f}");
    let zombie = summon(&mut srv, "zombie", 0.5, 201.0, 1.5, "{NoAI:1b}");
    // `effectAabb = potionAabb.inflate(4, 2, 4)`: the impact box sits at the
    // floor (y ≈ 201), so the effect box tops out near y 203.1. A zombie
    // standing at y 204 is ~2.7 blocks from the impact (distance² ≈ 7 < 16)
    // — only the box prefilter keeps it out.
    srv.cmd("fill -1 203 1 1 203 3 minecraft:stone");
    let high = summon(&mut srv, "zombie", 0.5, 204.0, 2.0, "{NoAI:1b}");
    c.sync(&mut srv, 4);
    let zombie_hp0 = mob_health(&srv, zombie);
    let high_hp0 = mob_health(&srv, high);

    srv.cmd(&format!("give {N} minecraft:splash_potion[potion_contents={{potion:\"minecraft:healing\"}}] 1"));
    c.hold(&mut srv, "splash_potion");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 90.0, true);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);

    srv.tick_until("the splash lands", 100, |s| {
        matches!(&s.entity_of(cow).map(|e| &e.data), Some(EntData::Mob(m)) if m.living.health > 4.0)
    });
    assert!(mob_health(&srv, zombie) < zombie_hp0, "instant health harms undead");
    assert_eq!(mob_health(&srv, high), high_hp0, "outside the (4, 2, 4) effect box");
}

/// A splash potion of poison thrown at the feet poisons a cow in the impact box: the splash applies its
/// effects to every living entity in the box (`PotionAction::Apply`), and a mob takes them through the
/// mob path (`LivingEntity.addEffect`), not the player-only one.
#[test]
fn splash_poison_poisons_a_cow() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let cow = summon(&mut srv, "cow", 1.5, 201.0, 0.5, "{NoAI:1b}");
    c.sync(&mut srv, 4);
    assert!(!has_effect(&srv, cow, "minecraft:poison"), "a fresh cow is not poisoned");
    srv.cmd(&format!("give {N} minecraft:splash_potion[potion_contents={{potion:\"minecraft:poison\"}}] 1"));
    c.hold(&mut srv, "splash_potion");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 90.0, true);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_until("the splash lands on the cow", 100, |s| {
        matches!(&s.entity_of(cow).map(|e| &e.data), Some(EntData::Mob(m)) if !m.living.effects.is_empty())
    });
    assert!(has_effect(&srv, cow, "minecraft:poison"), "the splashed cow is poisoned");
}

/// A poison cloud poisons a cow; a zombie in the same cloud is never
/// poisoned (`canBeAffected`: `#ignores_poison_and_regen`).
#[test]
fn lingering_cloud_applies_to_mobs() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let cow = summon(&mut srv, "cow", 6.5, 201.0, 6.5, "{NoAI:1b}");
    let zombie = summon(&mut srv, "zombie", 7.5, 201.0, 6.5, "{NoAI:1b}");
    c.sync(&mut srv, 4);
    let poison = mc_rules::effects::MobEffect::from_name("minecraft:poison").expect("poison");
    entities::spawn_area_effect_cloud(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(7.0, 201.25, 6.5),
        vec![mc_rules::effects::MobEffectInstance::new(poison, 200)],
        3.0,
        600,
        None,
    );
    srv.tick_until("the cow is poisoned", 200, |s| {
        let id = poison.id;
        matches!(&s.entity_of(cow).map(|e| &e.data), Some(EntData::Mob(m)) if m.living.effects.contains_key(&id))
    });
    assert!(!has_effect(&srv, zombie, "minecraft:poison"), "undead ignore poison");
}

/// `ThrownLingeringPotion.onHitAsPotion` (`ThrownLingeringPotion`):
/// a lingering potion that hits a mob leaves its cloud at that mob's feet, not
/// at the impact point. 26.2 always placed the cloud at the projectile.
#[test]
fn lingering_potion_hit_on_a_mob_centres_the_cloud_on_it() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let zombie = summon(&mut srv, "zombie", 0.5, 201.0, 3.5, "{NoAI:1b}");
    c.sync(&mut srv, 4);
    srv.cmd(&format!("give {N} minecraft:lingering_potion[potion_contents={{potion:\"minecraft:poison\"}}] 1"));
    c.hold(&mut srv, "lingering_potion");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 0.0, true);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);

    srv.tick_until("the lingering potion leaves a cloud", 100, |s| {
        s.overworld().entities.iter().any(|e| e.kind.type_name() == "minecraft:area_effect_cloud")
    });
    // The store keeps physics centres (`store.rs`, `feet_to_center`): the zombie's feet are `pos.y - h/2`, and the
    // cloud (0.5 tall, `AreaEffectCloud`) is at its feet, so its centre is `feet + 0.25`.
    let zombie_h = mc_data::entity::EntityType::from_name("minecraft:zombie").expect("zombie").height() as f64;
    let zombie = srv.server.entity_of(zombie).expect("zombie").pos;
    let feet = mc_data::math::Vec3::new(zombie.x, zombie.y - zombie_h / 2.0, zombie.z);
    let at = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:area_effect_cloud")
        .map(|e| e.pos)
        .expect("cloud");
    let cloud_feet_y = at.y - 0.25;
    assert!(
        (at.x - feet.x).abs() < 1e-6 && (cloud_feet_y - feet.y).abs() < 1e-6 && (at.z - feet.z).abs() < 1e-6,
        "cloud feet ({}, {cloud_feet_y}, {}) should sit at the zombie's feet {feet:?}",
        at.x,
        at.z
    );
}

/// 26.3 keeps the two potion throws as separate entity types
/// (`EntityType.LINGERING_POTION`, `EntityTypes`);
/// `LingeringPotionItem.createPotion` builds `ThrownLingeringPotion`
/// (`LingeringPotionItem`) where the splash item builds
/// `ThrownSplashPotion`. The thrown lingering potion's add-entity packet must
/// carry `minecraft:lingering_potion`, not `minecraft:splash_potion`.
#[test]
fn a_thrown_lingering_potion_is_the_lingering_entity_type_on_the_wire() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    srv.cmd(&format!("give {N} minecraft:lingering_potion[potion_contents={{potion:\"minecraft:poison\"}}] 1"));
    c.hold(&mut srv, "lingering_potion");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 90.0, true);
    c.sync(&mut srv, 2);
    c.clear_journal();
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 4);

    let lingering = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:lingering_potion")
        .expect("lingering_potion is a registered entity type");
    let splash = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:splash_potion")
        .expect("splash_potion is a registered entity type");
    let seen: Vec<i32> = c.all::<wp::AddEntity>().iter().map(|p| p.entity_type).collect();
    assert!(seen.contains(&lingering), "the lingering throw must spawn lingering_potion (types seen: {seen:?})");
    assert!(!seen.contains(&splash), "the lingering throw must not spawn splash_potion (types seen: {seen:?})");
}

/// `ImbueRecipe`: only the full 3×3 with the lingering potion centred
/// crafts, and the tipped arrows carry the potion's contents.
#[test]
fn tipped_arrow_imbue_recipe() {
    use beichen_menu::recipes::{find_crafting, positioned_input};
    let lingering = potion_stack("minecraft:lingering_potion", "minecraft:poison");
    let mut grid: Vec<ItemStack> = (0..9).map(|_| named("minecraft:arrow")).collect();
    grid[4] = lingering.clone();
    let input = positioned_input(3, 3, &grid).expect("input");
    let (_, out) = find_crafting(&input, None).expect("imbue matches");
    assert_eq!(out.item.name(), "minecraft:tipped_arrow");
    assert_eq!(out.count, 8);
    assert_eq!(out.patch.get_named("potion_contents"), lingering.patch.get_named("potion_contents"));

    // Potion off-centre: `source` must sit at (1, 1).
    grid.swap(0, 4);
    let input = positioned_input(3, 3, &grid).expect("input");
    assert!(
        find_crafting(&input, None).is_none_or(|(_, s)| s.item.name() != "minecraft:tipped_arrow"),
        "off-centre potion must not imbue"
    );
}

/// Brown mooshroom + allium → stored stew effects; a bowl then yields a
/// suspicious stew carrying them. A red mooshroom gives plain mushroom stew.
#[test]
fn mooshroom_suspicious_stew() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let brown = summon(&mut srv, "mooshroom", 2.5, 201.0, 0.5, "{NoAI:1b,Type:\"brown\"}");
    c.sync(&mut srv, 4);

    srv.give(N, "allium", 1);
    c.hold(&mut srv, "allium");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, brown, 0);
    // `MushroomCow`: a fresh feed sends 4 `EFFECT` particles at
    // `getY(0.5)` = feet + bbHeight * 0.5 (`Entity`); 0.7 on the
    // 1.4-tall adult cow (`EntityTypes`).
    c.barrier(&mut srv);
    let feed: Vec<_> = c
        .all::<mc_protocol::packets::play_clientbound_world::LevelParticles>()
        .into_iter()
        .filter(|p| p.count == 4)
        .collect();
    assert_eq!(feed.len(), 1, "one fresh-feed particle burst");
    let mob_y = srv.server.entity_of(brown).expect("mooshroom").pos.y;
    assert!(
        (feed[0].y - (mob_y + 0.7)).abs() < 1e-6,
        "the burst sits at feet + 0.7 (getY(0.5) on a 1.4-tall cow), got {} for feet {}",
        feed[0].y,
        mob_y
    );
    let stored = match &srv.server.entity_of(brown).expect("mooshroom").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Mooshroom { stew_effects, .. } => stew_effects.clone(),
            _ => panic!("not a mooshroom"),
        },
        _ => panic!("not a mob"),
    };
    assert!(
        beichen_menu::recipes::suspicious_effects("minecraft:allium").is_some(),
        "allium is a suspicious-stew holder (the lookup must not pass as None == None)"
    );
    assert_eq!(
        stored.as_deref(),
        beichen_menu::recipes::suspicious_effects("minecraft:allium"),
        "allium's effects stored"
    );
    assert!(inv_stack(&mut srv, "minecraft:allium").is_none(), "survival consumes the flower");

    srv.give(N, "bowl", 1);
    c.hold(&mut srv, "bowl");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, brown, 0);
    let stew = inv_stack(&mut srv, "minecraft:suspicious_stew").expect("suspicious stew");
    assert!(stew.patch.get_named("minecraft:suspicious_stew_effects").is_some(), "stew carries effects");
    // The effects component must self-delimit on the wire, or the client's
    // inventory packet fails to decode and the stew never shows up there.
    c.until(&mut srv, "the client sees the suspicious stew", 200, |c| {
        c.inv_slot("suspicious_stew").is_some()
    });

    let red = summon(&mut srv, "mooshroom", 0.5, 201.0, 2.5, "{NoAI:1b}");
    c.sync(&mut srv, 4);
    srv.give(N, "bowl", 1);
    c.hold(&mut srv, "bowl");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, red, 0);
    assert!(inv_stack(&mut srv, "minecraft:mushroom_stew").is_some(), "red mooshroom → mushroom stew");
}

/// A glass bottle by a dragon-owned cloud fills with dragon's breath and
/// shrinks the cloud by 0.5; an ownerless cloud gives nothing.
#[test]
fn dragon_breath_needs_a_dragon_owned_cloud() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let breath = mc_rules::effects::MobEffect::from_name("minecraft:instant_damage").expect("effect");
    // Hold each cloud in its wait: `AreaEffectCloud.serverTick` shrinks it only
    // once `tickCount >= waitTime` (`AreaEffectCloud`). Left at the
    // spawn's wait, the shrink would run for however many ticks the bottle
    // round-trip takes, so the radius would depend on wall-clock timing.
    let cloud = |srv: &mut TestServer, owner| {
        let eid = entities::spawn_area_effect_cloud(
            &mut srv.server,
            LevelId::OVERWORLD,
            Vec3::new(0.5, 201.25, 0.5),
            vec![mc_rules::effects::MobEffectInstance::new(breath, 1)],
            3.0,
            600,
            owner,
        );
        if let Some(EntData::AreaCloud { wait_time, .. }) = srv.server.entity_of_mut(eid).map(|e| &mut e.data) {
            *wait_time = i32::MAX / 2;
        }
        eid
    };
    let radius = |srv: &TestServer, eid| match &srv.server.entity_of(eid).expect("cloud").data {
        EntData::AreaCloud { radius, .. } => *radius,
        _ => panic!("not a cloud"),
    };
    srv.cmd("gamerule mob_griefing false");
    srv.give(N, "glass_bottle", 2);
    c.hold(&mut srv, "glass_bottle");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, -90.0, true);
    c.sync(&mut srv, 2);

    let plain = cloud(&mut srv, None);
    c.use_item(&mut srv, 0);
    assert!(inv_stack(&mut srv, "minecraft:dragon_breath").is_none(), "ownerless cloud");
    assert_eq!(radius(&srv, plain), 3.0);
    srv.server.entity_of_mut(plain).expect("cloud").removed = true;

    let dragon = summon(&mut srv, "ender_dragon", 0.5, 240.0, 60.5, "{NoAI:1b}");
    let owned = cloud(&mut srv, Some(dragon));
    let r0 = radius(&srv, owned);
    c.use_item(&mut srv, 0);
    assert!(inv_stack(&mut srv, "minecraft:dragon_breath").is_some(), "dragon's breath collected");
    assert!((radius(&srv, owned) - (r0 - 0.5)).abs() < 0.2, "cloud shrinks by 0.5");
}

/// A hurt witch drinks a healing potion (`Witch.aiStep`'s 5% healing roll
/// when `health < maxHealth`), finishing within its 32-tick drink.
#[test]
fn hurt_witch_drinks_healing() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let witch = summon(&mut srv, "witch", 3.5, 201.0, 3.5, "{Health:5f}");
    c.sync(&mut srv, 2);
    srv.tick_until("the witch heals", 1200, |s| {
        matches!(&s.entity_of(witch).map(|e| &e.data), Some(EntData::Mob(m)) if m.living.health > 5.0)
    });
}

/// `AbstractThrownPotion.onHit` calls `onHitAsPotion` only when the contents
/// have effects (`AbstractThrownPotion`), and the lingering class's
/// body is the cloud alone (`ThrownLingeringPotion`). A lingering
/// potion of healing therefore never splashes: a cow 4.5 blocks away — inside
/// the `inflate(4, 2, 4)` splash box, outside the cloud's radius 3 — keeps its
/// health.
#[test]
fn a_lingering_potion_applies_no_splash_box() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let cow = summon(&mut srv, "cow", 0.5, 201.0, 4.5, "{NoAI:1b,Health:4f}");
    c.sync(&mut srv, 4);
    srv.cmd(&format!("give {N} minecraft:lingering_potion[potion_contents={{potion:\"minecraft:healing\"}}] 1"));
    c.hold(&mut srv, "lingering_potion");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 90.0, true);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_until("the lingering potion leaves its cloud", 100, |s| {
        s.overworld().entities.iter().any(|e| e.kind.type_name() == "minecraft:area_effect_cloud")
    });
    srv.tick_n(60);
    assert_eq!(
        mob_health(&srv, cow),
        4.0,
        "a lingering potion applies no effect box; only the cloud exists"
    );
}

/// `AbstractThrownPotion.affectEntitiesAround` (`AbstractThrownPotion`):
/// the `hurts_water_sensitive_entities` tag (water alone,
/// `PotionTagsProvider`) deals 1.0 `indirect_magic` to every
/// `isSensitiveToWater` living entity within 4 blocks. A blaze is one of the
/// four 26.3 overrides (`Blaze`).
#[test]
fn a_splash_water_bottle_damages_a_water_sensitive_mob() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let blaze = summon(&mut srv, "blaze", 0.5, 201.0, 1.5, "{NoAI:1b}");
    c.sync(&mut srv, 4);
    let hp0 = mob_health(&srv, blaze);
    srv.cmd(&format!("give {N} minecraft:splash_potion[potion_contents={{potion:\"minecraft:water\"}}] 1"));
    c.hold(&mut srv, "splash_potion");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 90.0, true);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_until("the water splash lands on the blaze", 100, |s| {
        matches!(&s.entity_of(blaze).map(|e| &e.data), Some(EntData::Mob(m)) if m.living.health < hp0)
    });
    assert!(
        (mob_health(&srv, blaze) - (hp0 - 1.0)).abs() < 1e-4,
        "the water tag lands exactly 1.0 indirect magic"
    );
}

/// `AbstractThrownPotion.onHit` runs `affectEntitiesAround` before the class
/// body, so a lingering water potion still hurts a water-sensitive mob
/// — and, having no effects (`PotionContents.hasEffects` false), it leaves no
/// cloud (`ThrownLingeringPotion.onHitAsPotion` never runs).
#[test]
fn a_lingering_water_potion_still_hurts_water_sensitive_mobs() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let blaze = summon(&mut srv, "blaze", 0.5, 201.0, 1.5, "{NoAI:1b}");
    c.sync(&mut srv, 4);
    let hp0 = mob_health(&srv, blaze);
    srv.cmd(&format!("give {N} minecraft:lingering_potion[potion_contents={{potion:\"minecraft:water\"}}] 1"));
    c.hold(&mut srv, "lingering_potion");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 90.0, true);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_until("the lingering water lands on the blaze", 100, |s| {
        matches!(&s.entity_of(blaze).map(|e| &e.data), Some(EntData::Mob(m)) if m.living.health < hp0)
    });
    srv.tick_n(2);
    assert!(
        (mob_health(&srv, blaze) - (hp0 - 1.0)).abs() < 1e-4,
        "1.0 indirect magic, not the splash box"
    );
    assert!(
        !srv.server
            .overworld()
            .entities
            .iter()
            .any(|e| e.kind.type_name() == "minecraft:area_effect_cloud"),
        "water has no effects, so the lingering class leaves no cloud"
    );
}

/// `Enderman.hurtServer` (`Enderman`): a thrown potion's damage goes through `hurtWithCleanWater`
/// which lands it only when the contents are in `#hurts_water_sensitive_entities`. A splash of harming
/// is the instant damage `indirectMagic(potion, owner)` (`HealOrHarmMobEffect`), so it does not reach an
/// Enderman. Without the potion-as-direct-source gate on the splash mob path, the harm landed on the Enderman.
#[test]
fn a_splash_harming_potion_does_not_hurt_an_enderman() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let ender = summon(&mut srv, "enderman", 0.5, 201.0, 1.5, "{NoAI:1b}");
    c.sync(&mut srv, 4);
    let hp0 = mob_health(&srv, ender);
    srv.cmd(&format!("give {N} minecraft:splash_potion[potion_contents={{potion:\"minecraft:harming\"}}] 1"));
    c.hold(&mut srv, "splash_potion");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 90.0, true);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    // The impact lands on the splash's tick; the enderman's own teleports (repeatedlyTryToTeleport, Enderman:
    // 387-388) may then move it, so the health is read on the impact tick, while the store still holds it.
    srv.tick_n(1);
    let after = srv.server.entity_of(ender).and_then(|e| match &e.data {
        EntData::Mob(m) => Some(m.living.health),
        _ => None,
    });
    assert!(
        after.is_some_and(|h| (h - hp0).abs() < 1e-4),
        "the harming splash is refused by the enderman's clean-water check: {hp0} -> {after:?}"
    );
}

/// `AreaEffectCloud`: the cloud is the direct entity of its instant effects, so `indirectMagic(cloud, owner)`
/// is not a thrown potion and `Enderman.hurtServer` takes its `super.hurtServer` path (`Enderman`): the
/// cloud's harming damages an Enderman whatever its potion. The enderman may teleport after the hit, so
/// the check is on health only.
#[test]
fn a_lingering_harming_cloud_hurts_an_enderman() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let ender = summon(&mut srv, "enderman", 0.5, 201.0, 1.5, "{NoAI:1b}");
    c.sync(&mut srv, 4);
    let hp0 = mob_health(&srv, ender);
    srv.cmd(&format!("give {N} minecraft:lingering_potion[potion_contents={{potion:\"minecraft:harming\"}}] 1"));
    c.hold(&mut srv, "lingering_potion");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 90.0, true);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_until("the harming cloud hurts the enderman", 200, |s| {
        matches!(&s.entity_of(ender).map(|e| &e.data), Some(EntData::Mob(m)) if m.living.health < hp0)
    });
}

/// `AreaEffectCloud`: a cloud's instant harm is `indirectMagic(cloud, owner)` and reads no water tag, so it
/// lands on every water-sensitive mob that is not an Enderman's clean-water arm: a blaze (`Blaze`) and a
/// strider (`Strider`) both take it. The water-tag arm is for thrown potions only (`Enderman`).
#[test]
fn a_lingering_harming_cloud_hurts_a_blaze_and_a_strider() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let blaze = summon(&mut srv, "blaze", 0.5, 201.0, 1.5, "{NoAI:1b}");
    let strider = summon(&mut srv, "strider", 1.5, 201.0, 1.5, "{NoAI:1b}");
    c.sync(&mut srv, 4);
    let (blaze0, strider0) = (mob_health(&srv, blaze), mob_health(&srv, strider));
    srv.cmd(&format!("give {N} minecraft:lingering_potion[potion_contents={{potion:\"minecraft:harming\"}}] 1"));
    c.hold(&mut srv, "lingering_potion");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 90.0, true);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_until("the harming cloud hits the blaze and the strider", 200, |s| {
        let hurt = |eid| matches!(&s.entity_of(eid).map(|e| &e.data), Some(EntData::Mob(m)) if m.living.health < 20.0);
        hurt(blaze) && hurt(strider)
    });
    assert!(mob_health(&srv, blaze) < blaze0, "the blaze takes the cloud's harm");
    assert!(mob_health(&srv, strider) < strider0, "the strider takes the cloud's harm");
}

/// `AbstractThrownPotion.affectEntitiesAround`'s `extinguishes_entities`
/// branch: a burning living entity inside 4 blocks takes
/// `Entity.extinguishFire` (`Entity`).
#[test]
fn a_splash_water_bottle_extinguishes_a_burning_mob() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let cow = summon(&mut srv, "cow", 0.5, 201.0, 1.5, "{NoAI:1b}");
    srv.server.entity_of_mut(cow).expect("cow").remaining_fire_ticks = 200;
    c.sync(&mut srv, 4);
    assert!(srv.server.entity_of(cow).expect("cow").remaining_fire_ticks > 0, "the cow is burning");
    srv.cmd(&format!("give {N} minecraft:splash_potion[potion_contents={{potion:\"minecraft:water\"}}] 1"));
    c.hold(&mut srv, "splash_potion");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 90.0, true);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_until("the water splash puts the cow out", 100, |s| {
        s.entity_of(cow).is_some_and(|e| e.remaining_fire_ticks == 0)
    });
}

/// `AbstractThrownPotion.onHitBlock` (`AbstractThrownPotion`):
/// `#douses_fire` contents douse the cell in front of the hit face, the hit
/// block, and that cell's four horizontal neighbours:
/// `douseFire` destroys a `#minecraft:fire` block, extinguishes a
/// lit candle, and douses a lit campfire (level event 1009 + `LIT=false`).
#[test]
fn a_splash_water_bottle_douses_fire_candles_and_campfires() {
    use mc_data::math::BlockPos;
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    // The potion falls on the stone at (0, 200, 0)'s top face, so
    // `blockEffectPos = (0, 201, 0)` and its horizontal ring holds the three
    // props. Netherrack keeps the fire block supported.
    srv.cmd("setblock 0 200 1 minecraft:netherrack");
    srv.cmd("setblock 0 201 1 minecraft:fire");
    srv.cmd("setblock -1 201 0 minecraft:candle[lit=true,candles=1]");
    srv.cmd("setblock 1 201 0 minecraft:campfire[lit=true]");
    let cell = |srv: &TestServer, x: i32, y: i32, z: i32| {
        srv.server.overworld().world.block_state(BlockPos::new(x, y, z)).block().name().to_string()
    };
    assert_eq!(cell(&srv, 0, 201, 1), "minecraft:fire");
    assert_eq!(cell(&srv, -1, 201, 0), "minecraft:candle");
    assert_eq!(cell(&srv, 1, 201, 0), "minecraft:campfire");

    srv.cmd(&format!("give {N} minecraft:splash_potion[potion_contents={{potion:\"minecraft:water\"}}] 1"));
    c.hold(&mut srv, "splash_potion");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 90.0, true);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_until("the water splash douses the ring", 100, |s| {
        s.overworld().world.block_state(BlockPos::new(0, 201, 1)).block().name() == "minecraft:air"
    });
    let lit = |srv: &TestServer, x: i32, z: i32| {
        srv.server
            .overworld()
            .world
            .block_state(BlockPos::new(x, 201, z))
            .property("lit")
            .map(str::to_string)
    };
    assert_eq!(lit(&srv, -1, 0).as_deref(), Some("false"), "the lit candle is extinguished");
    assert_eq!(lit(&srv, 1, 0).as_deref(), Some("false"), "the lit campfire is doused");
}

/// `AbstractThrownPotion.douseFire` (`AbstractThrownPotion`) on the two branches the campfire test does not
/// reach: `#minecraft:fire` holds `soul_fire` too (`BlockTags.FIRE`), and a lit candle cake is an `AbstractCandleBlock`
/// (`isLit`, `extinguish`), so it goes out and stays a candle cake.
#[test]
fn a_splash_water_bottle_douses_soul_fire_and_a_lit_candle_cake() {
    use mc_data::math::BlockPos;
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    // The splash lands on the stone at (0, 200, 0), so `blockEffectPos = (0, 201, 0)` and its ring holds
    // (0, 201, 1) and (0, 201, -1). Soul sand keeps the soul fire supported.
    srv.cmd("setblock 0 200 1 minecraft:soul_sand");
    srv.cmd("setblock 0 201 1 minecraft:soul_fire");
    srv.cmd("setblock 0 201 -1 minecraft:candle_cake[lit=true]");
    let name = |srv: &TestServer, z: i32| srv.server.overworld().world.block_state(BlockPos::new(0, 201, z)).block().name().to_string();
    assert_eq!(name(&srv, 1), "minecraft:soul_fire");
    assert_eq!(name(&srv, -1), "minecraft:candle_cake");

    srv.cmd(&format!("give {N} minecraft:splash_potion[potion_contents={{potion:\"minecraft:water\"}}] 1"));
    c.hold(&mut srv, "splash_potion");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 90.0, true);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_until("the water splash douses the soul fire", 100, |s| {
        s.overworld().world.block_state(BlockPos::new(0, 201, 1)).block().name() == "minecraft:air"
    });
    assert_eq!(name(&srv, -1), "minecraft:candle_cake", "the cake stays a candle cake");
    let lit = srv.server.overworld().world.block_state(BlockPos::new(0, 201, -1)).property("lit").map(str::to_string);
    assert_eq!(lit.as_deref(), Some("false"), "the lit candle on the cake is extinguished");
}

/// `Axolotl.rehydrate` (`Axolotl`) — the `rehydrates_axolotls`
/// tag branch of `affectEntitiesAround` (`AbstractThrownPotion`)
/// adds 1800 air supply, capped at `getMaxAirSupply` (6000).
#[test]
fn a_splash_water_bottle_rehydrates_an_axolotl() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let axolotl = summon(&mut srv, "axolotl", 0.5, 201.0, 1.5, "{NoAI:1b}");
    let Some(EntData::Mob(mob)) = srv.server.entity_of_mut(axolotl).map(|e| &mut e.data) else {
        panic!("axolotl missing");
    };
    mob.living.air_supply = 1000;
    c.sync(&mut srv, 4);
    srv.cmd(&format!("give {N} minecraft:splash_potion[potion_contents={{potion:\"minecraft:water\"}}] 1"));
    c.hold(&mut srv, "splash_potion");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 90.0, true);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_until("the axolotl rehydrates", 100, |s| {
        matches!(
            &s.entity_of(axolotl).map(|e| &e.data),
            Some(EntData::Mob(m)) if m.living.air_supply >= 2790
        )
    });
}

/// Throw one item straight down at the player's feet and return the impact
/// level events (particle + break sound), filtered to the four potion ids.
fn impact_events_of_throw(
    srv: &mut TestServer,
    c: &mut FakeClient,
    item: &str,
    components: &str,
) -> Vec<wp::LevelEvent> {
    let held = format!(
        "minecraft:{item}{}",
        if components.is_empty() { String::new() } else { format!("[{components}]") }
    );
    srv.cmd(&format!("give {N} {held} 1"));
    c.hold(srv, item);
    c.move_look_to(srv, 0.5, 201.0, 0.5, 0.0, 90.0, true);
    c.sync(srv, 2);
    c.clear_journal();
    c.use_item(srv, 0);
    c.until(srv, "the thrown item breaks", 100, |c| {
        c.all::<wp::LevelEvent>()
            .iter()
            .any(|e| matches!(e.event_type, 2002 | 2007))
    });
    // The particle event and its sound are pushed together and flushed by the
    // same tick; one more sync only proves nothing else follows them.
    c.sync(srv, 2);
    c.all::<wp::LevelEvent>()
        .into_iter()
        .filter(|e| matches!(e.event_type, 2002 | 2007 | 1053 | 1054))
        .collect()
}

/// `AbstractThrownPotion.onHit` (`AbstractThrownPotion`): the impact
/// sends particle event 2007 and sound 1054 when the registered potion has an
/// instant effect, 2002 + 1053 otherwise. The particle data is
/// `PotionContents.getColor()` (`PotionContents`): `custom_color`,
/// else the visible effects' weighted colour, else the water default
/// -13083194; the sound's data is 0. `ThrownExperienceBottle` sends
/// 2002 with the water colour and 1053.
#[test]
fn potion_impact_level_events_carry_the_colour_and_instant_id() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    // Vanilla effect colours (`MobEffects` speed,
    // instant_health); `getColorOptional` (`PotionContents`) ORs
    // in the alpha byte.
    const SPEED_COLOR: i32 = (0xFF00_0000u32 | 3402751) as i32;
    const HEAL_COLOR: i32 = (0xFF00_0000u32 | 16262179) as i32;
    const WATER_COLOR: i32 = -13083194;
    let pairs = |events: &[wp::LevelEvent]| -> Vec<(i32, i32)> {
        events.iter().map(|e| (e.event_type, e.data)).collect()
    };

    // An instant potion: 2007 + the instant_health colour + the instant sound.
    let events = impact_events_of_throw(
        &mut srv,
        &mut c,
        "splash_potion",
        "potion_contents={potion:\"minecraft:healing\"}",
    );
    assert_eq!(
        pairs(&events),
        vec![(2007, HEAL_COLOR), (1054, 0)],
        "a splash potion of healing is the instant arm"
    );
    assert_eq!(
        events[0].pos,
        mc_data::math::BlockPos::new(0, 201, 0),
        "the event sits at the potion entity's block position"
    );

    // A non-instant potion: 2002 + the speed colour + the splash sound.
    let events = impact_events_of_throw(
        &mut srv,
        &mut c,
        "splash_potion",
        "potion_contents={potion:\"minecraft:swiftness\"}",
    );
    assert_eq!(
        pairs(&events),
        vec![(2002, SPEED_COLOR), (1053, 0)],
        "a splash potion of swiftness is the regular arm"
    );

    // Water has no effects, so `getColor` falls back to the water default.
    let events = impact_events_of_throw(
        &mut srv,
        &mut c,
        "splash_potion",
        "potion_contents={potion:\"minecraft:water\"}",
    );
    assert_eq!(
        pairs(&events),
        vec![(2002, WATER_COLOR), (1053, 0)],
        "a water bottle breaks in the water colour"
    );

    // `custom_color` wins over the effects' weighted colour.
    let events = impact_events_of_throw(
        &mut srv,
        &mut c,
        "splash_potion",
        "potion_contents={potion:\"minecraft:swiftness\",custom_color:1193046}",
    );
    assert_eq!(
        pairs(&events),
        vec![(2002, 0x123456), (1053, 0)],
        "custom_color is the event data"
    );

    // The lingering bottle goes through the same `AbstractThrownPotion.onHit`
    // tail, so its cloud's break event is the same pair.
    let events = impact_events_of_throw(
        &mut srv,
        &mut c,
        "lingering_potion",
        "potion_contents={potion:\"minecraft:healing\"}",
    );
    assert_eq!(
        pairs(&events),
        vec![(2007, HEAL_COLOR), (1054, 0)],
        "a lingering potion of healing reports the instant arm too"
    );

    // `ThrownExperienceBottle.onHit`: 2002 with the water colour, then 1053.
    let events = impact_events_of_throw(&mut srv, &mut c, "experience_bottle", "");
    assert_eq!(
        pairs(&events),
        vec![(2002, WATER_COLOR), (1053, 0)],
        "an experience bottle breaks in the water colour"
    );
}

/// The pieces `ExperienceOrb.awardWithDirection` splits an award into: the
/// `getExperienceValue` ladder (`ExperienceOrb`) applied until
/// the award is exhausted (`ExperienceOrb`). A 3-11 award (the
/// bottle's `3 + nextInt(5) + nextInt(5)`) is therefore 1-3 orbs — 3 → [3],
/// 4 → [3,1], 5 → [3,1,1], 6 → [3,3], 7 → [7], 8 → [7,1], 9 → [7,1,1],
/// 10 → [7,3], 11 → [7,3,1] — never a single orb above 7.
fn vanilla_xp_pieces(mut amount: i32) -> Vec<i32> {
    let mut out = Vec::new();
    while amount > 0 {
        let piece = [2477, 1237, 617, 307, 149, 73, 37, 17, 7]
            .into_iter()
            .find(|&t| amount >= t)
            .unwrap_or(if amount >= 3 { 3 } else { 1 });
        out.push(piece);
        amount -= piece;
    }
    out
}

/// Every orb's award pieces, expanded by `count` (a `tryMergeToExisting`
/// fold-in, `ExperienceOrb`, bumps the target's count).
fn orb_pieces(srv: &TestServer) -> Vec<i32> {
    let mut pieces = Vec::new();
    for e in srv.server.overworld().entities.iter() {
        if let EntData::Orb { value, count, .. } = &e.data {
            for _ in 0..*count {
                pieces.push(*value);
            }
        }
    }
    // Descending, like `vanilla_xp_pieces` (the `getExperienceValue` ladder).
    pieces.sort_unstable_by(|a, b| b.cmp(a));
    pieces
}

/// `ThrownExperienceBottle.onHit` (`ThrownExperienceBottle`): the
/// orbs are awarded at `hitResult.getLocation()` with
/// `ExperienceOrb.awardWithDirection` (`ExperienceOrb`), so the
/// orb's box is pushed `AABB.getSize() * 0.5` = 0.25 blocks along the hit
/// normal (the block face's unit vector, or `-deltaMovement` for an entity
/// hit) and its random movement is sign-flipped along that normal. The port
/// used to award at the bottle's own position with zero velocity.
#[test]
fn experience_bottle_awards_orbs_at_the_hit_location_with_the_normal() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    // Block hit: a 3-wide, 6-high stone wall at z = 2..3 (tall enough that the
    // toss arc cannot clear it: `ExperienceBottleItem.use` shoots with the
    // `-20°` roll, so the bottle climbs ~0.24/tick from the eye; the wall's
    // north face at z = 2.0 is ~3.3 ticks out, y ≈ 203.1, inside 200..206).
    // The break is on that face: normal `Direction.NORTH` = (0, 0, -1).
    srv.cmd("fill -1 200 2 1 205 2 minecraft:stone");
    srv.cmd(&format!("give {N} minecraft:experience_bottle 1"));
    c.hold(&mut srv, "experience_bottle");
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, 0.0, 0.0, true);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_until("the bottle breaks", 100, |s| {
        s.overworld().entities.iter().any(|e| matches!(e.data, EntData::Orb { .. }))
    });
    let orbs: Vec<_> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::Orb { .. }))
        .collect();
    // The award is split by `getExperienceValue`, so the orb count follows the
    // rolled amount; what must hold is that the pieces are exactly one
    // vanilla split of a 3-11 award (a single orb worth the whole lump, the
    // pre-port behaviour, fails this for every amount above 7).
    let pieces = orb_pieces(&srv);
    let total: i32 = pieces.iter().sum();
    assert!(
        (3..=11).contains(&total),
        "3 + nextInt(5) + nextInt(5) awards 3..=11 xp, got {total} in {pieces:?}"
    );
    assert_eq!(
        pieces,
        vanilla_xp_pieces(total),
        "the award is split by getExperienceValue, not one orb per lump"
    );
    for orb in &orbs {
        let feet = orb.feet_pos();
        assert!(
            (feet.z - 1.75).abs() < 1e-6,
            "orb feet z {} should be the north face 2.0 minus 0.25",
            feet.z
        );
        assert!(
            (feet.x - 0.5).abs() < 0.3,
            "orb stays on the impact column, x {}",
            feet.x
        );
        // `randomMovement` is uniform in ±0.2 horizontally and [0, 0.4) up,
        // then *fully* negated when it points against the normal
        // (`ExperienceOrb`), so the flip can also make y negative:
        // the only hard sign is the dot with the normal — `vel.z <= 0` for the
        // NORTH normal — plus the draw's magnitude bounds.
        assert!(orb.vel.z <= 0.0, "orb vel.z {} pushed along -z", orb.vel.z);
        assert!(
            orb.vel.x.abs() <= 0.2 && orb.vel.y.abs() <= 0.4 && orb.vel.z.abs() <= 0.2,
            "random movement: x,z in ±0.2, y in ±0.4: {:?}",
            orb.vel
        );
        assert!(
            orb.vel.x * orb.vel.x + orb.vel.y * orb.vel.y + orb.vel.z * orb.vel.z > 0.0,
            "the constructor draws a non-zero movement"
        );
    }

    // Entity hit: a NoAI cow 2 blocks south (box z ∈ [2.05, 2.95], x 0.5 ±
    // 0.45), looked at 30° down. The bottle hits the cow's box inflated by 0.3
    // (`ProjectileUtil`), z ∈ [1.75, 3.25], so the impact lies on that box.
    // The award direction is `-deltaMovement` (`ThrownExperienceBottle`):
    // the bottle travels south, so the direction has a negative z component
    // and the orb is pushed north of the impact by at most 0.25. The feet
    // therefore sit in z ∈ [1.5, 3.25].
    let mut srv2 = TestServer::new().expect("boot");
    srv2.setup_platform();
    srv2.cmd("time set 18000");
    let mut c2 = FakeClient::connect(&mut srv2, N);
    srv2.tp(N, 0.5, 201.0, 0.5);
    srv2.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c2.sync(&mut srv2, 8);
    summon(&mut srv2, "cow", 0.5, 201.0, 2.5, "{NoAI:1b}");
    c2.sync(&mut srv2, 4);
    srv2.cmd(&format!("give {N} minecraft:experience_bottle 1"));
    c2.hold(&mut srv2, "experience_bottle");
    c2.move_look_to(&mut srv2, 0.5, 201.0, 0.5, 0.0, 30.0, true);
    c2.sync(&mut srv2, 2);
    c2.use_item(&mut srv2, 0);
    srv2.tick_until("the bottle breaks on the cow", 100, |s| {
        s.overworld().entities.iter().any(|e| matches!(e.data, EntData::Orb { .. }))
    });
    // The bottle discards on the hit (`ThrownExperienceBottle`): it
    // is still listed this tick, marked removed.
    assert!(
        srv2.server
            .overworld()
            .entities
            .iter()
            .all(|e| e.removed || !matches!(e.data, EntData::Throwable { .. })),
        "the bottle is removed on the hit"
    );
    let cow_orbs: Vec<_> = srv2
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::Orb { .. }))
        .collect();
    assert!(!cow_orbs.is_empty(), "entity-hit orb");
    let pieces = orb_pieces(&srv2);
    let total: i32 = pieces.iter().sum();
    assert!(
        (3..=11).contains(&total),
        "3 + nextInt(5) + nextInt(5) awards 3..=11 xp, got {total} in {pieces:?}"
    );
    assert_eq!(pieces, vanilla_xp_pieces(total), "the award split follows getExperienceValue");
    for orb in &cow_orbs {
        // The award direction is `-deltaMovement`; the bottle travels south, so
        // the orb is pushed north of the impact by at most 0.25 (see above).
        let feet = orb.feet_pos();
        assert!(
            (1.5..=3.25).contains(&feet.z),
            "orb feet z {} must lie within 0.25 north of the inflated hit box z ∈ [1.75, 3.25]",
            feet.z
        );
        assert!(
            (feet.x - 0.5).abs() < 0.3,
            "orb stays on the impact column, x {}",
            feet.x
        );
        assert!(
            orb.vel.x.abs() <= 0.2 && orb.vel.y.abs() <= 0.4 && orb.vel.z.abs() <= 0.2,
            "random movement: x,z in ±0.2, y in ±0.4 (flip negates y too): {:?}",
            orb.vel
        );
        assert!(
            orb.vel.x * orb.vel.x + orb.vel.y * orb.vel.y + orb.vel.z * orb.vel.z > 0.0,
            "the constructor draws a non-zero movement"
        );
    }
}

// --- Potion effect review fixes (qwen-PotionFix). Each test fails on the pre-fix tree. ---

fn count_meta_index(c: &FakeClient, eid: i32, index: u8) -> usize {
    c.all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == index)
        .count()
}

/// The last `EFFECT_PARTICLES` colours the client saw for `eid` (index 10).
fn last_particle_colors(c: &FakeClient, eid: i32) -> Vec<i32> {
    use mc_protocol::metadata::{EntityDataValue, ParticleData};
    c.all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == 10)
        .filter_map(|it| match it.value {
            EntityDataValue::Particles(ps) => Some(ps),
            _ => None,
        })
        .next_back()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| match p.data {
            ParticleData::Color(c) => Some(c),
            _ => None,
        })
        .collect()
}

/// `AbsorptionMobEffect.onEffectStarted` (`AbsorptionMobEffect`) runs for every accepted
/// `addEffect` (`LivingEntity`), also when `update` reports no change. UHC: a golden head (absorption II,
/// 2400) takes the player to 8; damage leaves 1; a golden apple (absorption I, 2400) is refused by `update` (weaker
/// amplifier, equal duration), yet refills absorption to `4 * (0 + 1) = 4`.
#[test]
fn golden_apple_refills_absorption_when_its_add_changes_no_effect() {
    use mc_rules::effects::{MobEffect, MobEffectInstance};
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    let absorption = MobEffect::from_name("minecraft:absorption").expect("absorption");
    assert!(beichen_server::gameplay::health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(absorption, 2400, 1, false, true, true),
    ));
    assert_eq!(srv.absorption(N), 8.0, "golden head: absorption II");
    srv.server.players.players.get_mut(&eid).expect("player").absorption = 1.0;
    assert!(
        !beichen_server::gameplay::health::apply_effect(
            &mut srv.server,
            eid,
            MobEffectInstance::with_details(absorption, 2400, 0, false, true, true),
        ),
        "update() reports no change for the weaker absorption I"
    );
    assert_eq!(srv.absorption(N), 4.0, "onEffectStarted refills to 4 * (0 + 1)");
}

/// `MobEffect`'s particle factory (`MobEffect`): each visible effect tints its particle with its own colour,
/// alpha 38 when ambient. Strength and speed must not share one colour.
#[test]
fn player_effect_particles_carry_each_effects_colour() {
    use mc_rules::effects::{MobEffect, MobEffectInstance};
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    let strength = MobEffect::from_name("minecraft:strength").expect("strength");
    let speed = MobEffect::from_name("minecraft:speed").expect("speed");
    assert!(beichen_server::gameplay::health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(strength, 200, 0, false, true, true),
    ));
    assert!(beichen_server::gameplay::health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(speed, 200, 0, true, true, true),
    ));
    c.sync(&mut srv, 2);
    let colors = last_particle_colors(&c, eid);
    let want_strength = (0xFF00_0000u32 | (strength.color as u32 & 0xFF_FFFF)) as i32;
    let want_speed = (38u32 << 24 | (speed.color as u32 & 0xFF_FFFF)) as i32;
    assert_eq!(colors.len(), 2, "one particle per visible effect: {colors:x?}");
    assert!(colors.contains(&want_strength), "strength tint {want_strength:#x} in {colors:x?}");
    assert!(colors.contains(&want_speed), "ambient speed tint {want_speed:#x} in {colors:x?}");
}

/// `AbstractThrownPotion`/`AreaEffectCloud.updateParticle` (`AreaEffectCloud`): the cloud's particle
/// (index 10) is `ColorParticleOption` with `ARGB.opaque(potionContents.getColor())`, not the unset -1.
#[test]
fn lingering_cloud_particle_carries_its_potion_colour() {
    use mc_protocol::metadata::{EntityDataValue, ParticleData};
    use mc_rules::effects::{MobEffect, MobEffectInstance};
    let (mut srv, _c) = boot();
    let strength = MobEffect::from_name("minecraft:strength").expect("strength");
    let eid = entities::spawn_area_effect_cloud(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(0.5, 201.25, 3.5),
        vec![MobEffectInstance::new(strength, 200)],
        3.0,
        600,
        None,
    );
    let item = srv
        .server
        .entity_of(eid)
        .expect("cloud")
        .full_meta()
        .into_iter()
        .find(|it| it.index == 10)
        .expect("index 10 is the particle");
    let want = (0xFF00_0000u32 | (strength.color as u32 & 0xFF_FFFF)) as i32;
    match item.value {
        EntityDataValue::Particle(p) => assert_eq!(p.data, ParticleData::Color(want), "cloud tint"),
        other => panic!("index 10 is not a particle: {other:?}"),
    }
}

/// `AreaEffectCloud.serverTick` (`AreaEffectCloud`): `DATA_WAITING` (index 9) is written only when it
/// changes. After the wait ends, a cloud's ticks send no index 9.
#[test]
fn area_cloud_waiting_flag_is_sent_only_on_change() {
    use mc_rules::effects::{MobEffect, MobEffectInstance};
    let (mut srv, mut c) = boot();
    let speed = MobEffect::from_name("minecraft:speed").expect("speed");
    let eid = entities::spawn_area_effect_cloud(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(0.5, 201.25, 3.5),
        vec![MobEffectInstance::new(speed, 200)],
        3.0,
        600,
        None,
    );
    c.sync(&mut srv, 20);
    let before = count_meta_index(&c, eid, 9);
    c.sync(&mut srv, 20);
    assert_eq!(count_meta_index(&c, eid, 9) - before, 0, "no waiting change: no index 9");
}

/// `LivingEntity.updateDirtyEffects` / `updateSynchronizedMobEffectParticles` (`LivingEntity`): a mob's
/// effect metadata goes out when the effect set changes, not every tick. A 600-tick speed on a mob that is not
/// changing sends no index 10 over 20 ticks.
#[test]
fn mob_effect_metadata_is_sent_only_on_change() {
    use mc_rules::effects::{MobEffect, MobEffectInstance};
    let (mut srv, mut c) = boot();
    let zombie = summon(&mut srv, "zombie", 3.5, 201.0, 0.5, "{NoAI:1b}");
    let speed = MobEffect::from_name("minecraft:speed").expect("speed");
    c.sync(&mut srv, 4);
    assert!(beichen_server::gameplay::mobs::apply_effect_to(
        &mut srv.server,
        zombie,
        MobEffectInstance::with_details(speed, 600, 0, false, true, true),
    ));
    c.sync(&mut srv, 3);
    let before = count_meta_index(&c, zombie, 10);
    c.sync(&mut srv, 20);
    assert_eq!(count_meta_index(&c, zombie, 10) - before, 0, "unchanged effects: no index 10");
}

/// `LivingEntity.tickEffects` (`LivingEntity`): every 600 ticks the subject's own connection gets the
/// effect again (`onEffectUpdated(effect, false, null)`). A 1200-tick speed sends one extra `UpdateMobEffect` by tick 600.
#[test]
fn player_effect_resent_every_600_ticks() {
    use mc_rules::effects::{MobEffect, MobEffectInstance};
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    let speed = MobEffect::from_name("minecraft:speed").expect("speed");
    assert!(beichen_server::gameplay::health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(speed, 1200, 0, false, true, true),
    ));
    c.sync(&mut srv, 2);
    let count = |c: &FakeClient| c.all::<wp::UpdateMobEffect>().into_iter().filter(|p| p.entity_id == eid).count();
    let before = count(&c);
    c.sync(&mut srv, 600);
    assert_eq!(count(&c) - before, 1, "one resend when the duration reaches 600");
}
