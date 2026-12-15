//! Regression guards for the conversion wire lifetime. Vanilla 26.3
//! `Mob` creates a fresh mob; `ConversionType`
//! transfers the first rider, vehicle and leash. The port deliberately retains
//! its server id, but must remove/add on the wire before new-layout metadata.
//! Oracle comparison is prepared as packet_diff's `mob-conversion` scenario;
//! it is kept ignored during quiet CI runs.

use beichen_player::entity::leash::{LeashData, LeashHolder};
use beichen_player::entity::living::{MobData, MobVariant, SLOT_MAINHAND, SLOT_SADDLE};
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{health, mobs};
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "TypeRepair";

fn boot(name: &str) -> (TestServer, FakeClient, i32) {
    let mut s = TestServer::with_profile("vanilla").expect("boot");
    s.setup_platform();
    let mut c = FakeClient::connect(&mut s, N);
    s.tp(N, 0.5, 201.0, 0.5);
    s.cmd("gamemode creative TypeRepair");
    s.cmd("time set midnight");
    s.cmd("gamerule spawn_mobs false");
    let eid = s.summon_eid(name, 3.5, 201.0, 0.5, "{}");
    c.until(&mut s, "old type paired", 100, |c| c.entities.contains_key(&eid));
    c.barrier(&mut s);
    (s, c, eid)
}

fn mob(s: &mut TestServer, eid: i32) -> &mut MobData {
    let EntData::Mob(m) = &mut s.server.entity_of_mut(eid).unwrap().data else { panic!("mob") };
    m
}

fn repaired(s: &mut TestServer, c: &mut FakeClient, eid: i32, name: &str) {
    let expected = mc_data::entity::EntityType::from_name(name).unwrap().0 as i32;
    c.until(s, "new type paired", 100, |c| c.entities.get(&eid).is_some_and(|e| e.entity_type == expected));
    c.barrier(s);
    assert!(c.kicked.is_none(), "{:?}", c.kicked);
    assert!(c.all::<wp::RemoveEntities>().iter().any(|p| p.entity_ids.contains(&eid)), "old type removed");
    assert_eq!(c.all::<wp::AddEntity>().iter().filter(|p| p.id == eid).count(), 2, "exactly one re-pair");
    assert!(c.assert_entity_metadata_layout(eid) >= 2, "both lifetimes decoded");
    let tr = &s.server.players.tracker.tracked[&eid];
    assert_eq!(tr.entity_type, expected);
    assert!(tr.stepped.is_some());
}

#[test]
fn cure_replaces_layout_and_preserves_rider_vehicle_leash() {
    let (mut s, mut c, eid) = boot("minecraft:zombie_villager");
    let rider = s.summon_eid("minecraft:chicken", 3.5, 201.0, 0.5, "{NoAI:1b}");
    let vehicle = s.summon_eid("minecraft:cow", 3.5, 201.0, 0.5, "{NoAI:1b}");
    let extra = s.summon_eid("minecraft:chicken", 3.5, 201.0, 0.5, "{NoAI:1b}");
    let holder = s.eid(N);
    s.server.entity_of_mut(eid).unwrap().passengers.push(rider);
    s.server.entity_of_mut(rider).unwrap().vehicle = Some(eid);
    s.server.entity_of_mut(eid).unwrap().passengers.push(extra);
    s.server.entity_of_mut(extra).unwrap().vehicle = Some(eid);
    s.server.entity_of_mut(eid).unwrap().vehicle = Some(vehicle);
    s.server.entity_of_mut(vehicle).unwrap().passengers.push(eid);
    let m = mob(&mut s, eid);
    m.leash = Some(LeashData::to_entity(holder));
    m.no_ai = true;
    let MobVariant::ZombieVillager { conversion_time, .. } = &mut m.variant else { panic!("zombie villager") };
    *conversion_time = 1;
    // Same-tick old-layout writes MUST NOT leak after the new add. Slot 19
    // changes from BOOLEAN to VILLAGER_DATA (serializer 18).
    s.server.entity_of_mut(eid).unwrap().push_meta(EntityDataItem::new(19, EntityDataValue::Boolean(true)));
    mobs::zombie::conversion_tick(&mut s.server, eid);
    repaired(&mut s, &mut c, eid, "minecraft:villager");
    assert_eq!(mob(&mut s, eid).leash.as_ref().unwrap().holder, Some(LeashHolder::Entity(holder)));
    assert_eq!(s.server.entity_of(rider).unwrap().vehicle, Some(eid));
    assert_eq!(s.server.entity_of(eid).unwrap().vehicle, Some(vehicle));
    assert_eq!(s.server.entity_of(extra).unwrap().vehicle, None, "SINGLE transfers only the first rider");
    let links = c.all::<wp::SetPassengers>();
    assert!(links.iter().any(|p| p.vehicle == eid && p.passengers == [rider]));
    assert!(links.iter().any(|p| p.vehicle == vehicle && p.passengers == [eid]));
    assert!(c.all::<wp::SetEntityLink>().iter().any(|p| p.source_id == eid && p.dest_id == holder));
    // This default, NoAI villager has no materialized syncable instances:
    // AttributeMap returns existing instances, not supplier defaults.
    // The non-empty attribute pairing is checked below on zombification.
}

#[test]
fn zombie_kill_replaces_villager_layout() {
    let (mut s, mut c, eid) = boot("minecraft:villager");
    s.cmd("difficulty hard");
    let killer = s.summon_eid("minecraft:zombie", 5.5, 201.0, 0.5, "{NoAI:1b}");
    let src = health::mk_simple_source("minecraft:mob_attack");
    mobs::hurt_mob(&mut s.server, eid, &src, 100.0, Some(killer));
    repaired(&mut s, &mut c, eid, "minecraft:zombie_villager");
}

fn zombification(name: &str, target: &str) {
    let (mut s, mut c, eid) = boot(name);
    s.cmd(&format!("item replace entity @e[type={name},limit=1] weapon.mainhand with minecraft:golden_sword"));
    let m = mob(&mut s, eid);
    match &mut m.variant {
        MobVariant::Piglin { time_in_overworld, .. }
        | MobVariant::PiglinBrute { time_in_overworld, .. }
        | MobVariant::Hoglin { time_in_overworld, .. } => *time_in_overworld = 300,
        _ => panic!("zombification family"),
    }
    let level = s.server.entity_level(eid);
    mobs::tick_mob(&mut s.server, eid, level);
    repaired(&mut s, &mut c, eid, target);
    // Drop the old lifetime's journal prefix so only the NEW pairing can
    // satisfy this assertion (`ServerEntity`).
    // Other world entities may have left view before this mob converted.
    while !c.expect::<wp::RemoveEntities>(&mut s, 0).entity_ids.contains(&eid) {}
    assert!(c.all::<wp::UpdateAttributes>().iter().any(|p| p.entity_id == eid));
    let held = &mob(&mut s, eid).living.equipment[SLOT_MAINHAND];
    assert!(!held.is_empty());
    assert!(c.entities[&eid].equipment.iter().any(|(_, slot)| slot.0.as_ref().is_some_and(|s| !s.is_empty())));
}

#[test]
fn piglin_zombification_repairs_type_equipment_and_attributes() {
    zombification("minecraft:piglin", "minecraft:zombified_piglin");
}

#[test]
fn brute_zombification_repairs_type() {
    zombification("minecraft:piglin_brute", "minecraft:zombified_piglin");
}

#[test]
fn hoglin_zombification_repairs_type() {
    zombification("minecraft:hoglin", "minecraft:zoglin");
}

#[test]
fn skeleton_freezing_repairs_type() {
    let (mut s, mut c, eid) = boot("minecraft:skeleton");
    s.server.entity_of_mut(eid).unwrap().is_in_powder_snow = true;
    let m = mob(&mut s, eid);
    m.converting = true;
    m.conversion_time = 0;
    mobs::skeleton::freezing_tick(&mut s.server, eid);
    repaired(&mut s, &mut c, eid, "minecraft:stray");
}

/// Contact is sampled after the skeleton's conversion prologue. Exercise
/// real movement scans, including the first dry tick, rather than injecting
/// the contact flag into the tracker.
#[test]
fn skeleton_freezing_affliction_timing() {
    let (mut s, _c, eid) = boot("minecraft:skeleton");
    s.cmd("fill -5 201 -6 10 205 6 minecraft:powder_snow");
    s.tick_n(1);
    assert_eq!(mob(&mut s, eid).affliction_time, -1);
    s.tick_n(1);
    assert_eq!(mob(&mut s, eid).affliction_time, 0);
    s.tick_n(139);
    assert_eq!(mob(&mut s, eid).affliction_time, 139);
    assert!(!mob(&mut s, eid).converting);
    s.tick_n(1);
    assert_eq!(mob(&mut s, eid).conversion_time, 300);
    s.tick_n(7);
    s.cmd("fill -5 201 -6 10 205 6 minecraft:air");
    s.tick_n(1);
    assert_eq!(mob(&mut s, eid).conversion_time, 292);
    s.tick_n(1);
    assert!(!mob(&mut s, eid).converting);
    assert_eq!(mob(&mut s, eid).affliction_time, -1);
}

#[test]
fn zombie_and_husk_drowning_repair_type() {
    for (name, target) in [("minecraft:zombie", "minecraft:drowned"), ("minecraft:husk", "minecraft:zombie")] {
        let (mut s, mut c, eid) = boot(name);
        s.cmd("fill 2 201 -1 4 204 1 minecraft:water");
        let m = mob(&mut s, eid);
        m.converting = true;
        m.conversion_time = 0;
        mobs::zombie::drowning_tick(&mut s.server, eid);
        repaired(&mut s, &mut c, eid, target);
    }
}

#[test]
fn tadpole_growth_repairs_type_and_keeps_feet() {
    let (mut s, mut c, eid) = boot("minecraft:tadpole");
    let before = s.server.entity_of(eid).unwrap().feet_pos();
    mob(&mut s, eid).age = mobs::tadpole::TICKS_TO_BE_FROG - 1;
    mobs::tadpole::pre_tick(&mut s.server, eid);
    assert_eq!(s.server.entity_of(eid).unwrap().feet_pos(), before);
    repaired(&mut s, &mut c, eid, "minecraft:frog");
}

#[test]
fn lightning_witch_conversion_repairs_type() {
    let (mut s, mut c, eid) = boot("minecraft:villager");
    s.cmd("summon minecraft:lightning_bolt 3.5 201 0.5");
    repaired(&mut s, &mut c, eid, "minecraft:witch");
}

/// `Pig.thunderHit` (`Pig`): the struck pig becomes a zombified piglin in place, persistent, holding a
/// golden sword (or, one time in 20, a golden spear: `ZombifiedPiglin`), and the client re-pairs the new type.
#[test]
fn lightning_pig_conversion_repairs_type_and_arms_a_golden_weapon() {
    let (mut s, mut c, eid) = boot("minecraft:pig");
    s.cmd("summon minecraft:lightning_bolt 3.5 201 0.5");
    repaired(&mut s, &mut c, eid, "minecraft:zombified_piglin");
    let EntData::Mob(mob) = &s.server.entity_of(eid).unwrap().data else { panic!("mob") };
    assert!(mob.persistence_required, "`setPersistenceRequired` on the converted body");
    let weapon = mob.living.equipment[SLOT_MAINHAND].item;
    let sword = mc_data::item::Item::from_name("minecraft:golden_sword").expect("sword");
    let spear = mc_data::item::Item::from_name("minecraft:golden_spear").expect("spear");
    assert!(weapon == sword || weapon == spear, "the main hand is a golden sword or spear");
}

/// The pig's non-kept equipment is discarded by the conversion, not dropped: vanilla never
/// shows a saddle item entity after the strike, at any tick, dry or submerged.
#[test]
fn lightning_pig_conversion_discards_guaranteed_saddle() {
    let mut s = TestServer::with_profile("vanilla").expect("boot");
    s.setup_platform();
    let mut c = FakeClient::connect(&mut s, N);
    s.tp(N, 0.5, 201.0, 0.5);
    s.cmd("difficulty normal");
    s.cmd("gamerule spawn_mobs false");
    let eid = s.summon_eid(
        "minecraft:pig",
        3.5,
        201.0,
        0.5,
        r#"{equipment:{saddle:{id:"minecraft:saddle",count:1}},drop_chances:{saddle:2.0f}}"#,
    );
    c.until(&mut s, "old type paired", 100, |c| c.entities.contains_key(&eid));
    c.barrier(&mut s);
    s.cmd("summon minecraft:lightning_bolt 3.5 201 0.5");
    repaired(&mut s, &mut c, eid, "minecraft:zombified_piglin");
    s.tick_n(5);
    let saddle_drops = s
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:saddle"))
        .count();
    assert_eq!(saddle_drops, 0, "no saddle item entity after lightning conversion");
    let EntData::Mob(mob) = &s.server.entity_of(eid).unwrap().data else { panic!("mob") };
    assert!(mob.living.equipment[SLOT_SADDLE].is_empty(), "the saddle is not kept on the converted body either");
}

fn mooshroom_variant(s: &mut TestServer, eid: i32) -> u8 {
    match &mob(s, eid).variant {
        MobVariant::Mooshroom { variant, .. } => *variant,
        _ => panic!("mooshroom"),
    }
}

/// `MushroomCow.thunderHit` (`MushroomCow`): each bolt flips the variant once, and the override never calls
/// `super`, so the struck mooshroom takes no lightning damage.
#[test]
fn lightning_flips_a_mooshroom_once_per_bolt_without_hurting_it() {
    let (mut s, mut c, eid) = boot("minecraft:mooshroom");
    // The cow stands at (3.5, 201, 0.5). Vanilla `LightningBolt.tick` lights the bolt's own block on every flash start
    // (`spawnFire(0)`, `LightningBolt`, ungated by difficulty) and four neighbours on NORMAL. A
    // bolt struck on the cow's cell would set the cow on fire (`on_fire`, 1 HP a second), which is not the bolt's
    // effect. The bolt strikes at z 2.5: its 3x3x3 damage box still covers the cow, and no fire cell
    // (x 2-4, z 1-3) is the cow's cell (z 0).
    let red = mooshroom_variant(&mut s, eid);
    let health = mob(&mut s, eid).living.health;
    let first = s.summon_eid("minecraft:lightning_bolt", 3.5, 201.0, 2.5, "");
    s.tick_n(10);
    assert_eq!(mooshroom_variant(&mut s, eid), 1 - red, "the first bolt flips the variant");
    assert_eq!(mob(&mut s, eid).living.health, health, "the struck mooshroom takes no damage");
    // A bolt lives until its last flash (`LightningBolt.tick`, `LightningBolt`): each flash gap is a
    // `nextInt(10)` draw from the bolt's own random, so the first bolt can outlive 10 ticks with flashes still to come.
    // Those flashes hit the cow after the second bolt has become `lastLightningBoltUUID`, which flips it again
    // (`MushroomCow.thunderHit`, `MushroomCow`). Vanilla's `discard()` ends the bolt after its final flash
    // (`LightningBolt`), so the second bolt waits for the first one to be gone.
    s.tick_until("the first bolt is gone", 200, move |srv| srv.entity_of(first).is_none_or(|e| e.removed));
    s.summon_eid("minecraft:lightning_bolt", 3.5, 201.0, 2.5, "");
    s.tick_n(10);
    assert_eq!(mooshroom_variant(&mut s, eid), red, "the second bolt flips it back");
    c.barrier(&mut s);
}
