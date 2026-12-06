//! Spawn-time equipment across every living entity type, against a dedicated vanilla 26.3 oracle.
//!
//! Method: for each living type, `/summon <type> <pos>` with NO NBT (26.3 finalizes only the bare form,
//! `SummonCommand`), 20 times on a stone platform with `doMobLoot false`, then
//! `execute as @e[type=…] run data get entity @s equipment`. Recorded on the oracle (port 25870) as per-slot item
//! counts; the numbers below are those counts out of 20:
//!
//! ```text
//! bogged           mainhand bow 20
//! drowned          mainhand fishing_rod 1                     (trident seen in other runs: 10%)
//! evoker           head white_banner 1                         (6% patrol-leader roll, PatrollingMonster)
//! husk             mainhand iron_shovel 1
//! illusioner       mainhand bow 20, head white_banner 2
//! parched          mainhand bow 20
//! piglin           mainhand crossbow 8, golden_sword 7, golden_spear 2; head/chest/legs/feet golden_* 1-2
//! piglin_brute     mainhand golden_axe 20
//! pillager         mainhand crossbow 20, head white_banner 2
//! skeleton         mainhand bow 20
//! stray            mainhand bow 20
//! vex              mainhand iron_sword 20
//! vindicator       mainhand iron_axe 20, head white_banner 2
//! wither_skeleton  mainhand stone_sword 20
//! zombie           mainhand iron_shovel 2
//! zombified_piglin mainhand golden_sword 20
//! fox              mainhand egg/feather/leather/rabbit_hide/wheat 1 each   (Fox.pickUpItem, not spawn gear)
//! wandering_trader mainhand potion (invisibility)                          (UseItemGoal, not spawn gear)
//! (every other living type: no equipment at all)
//! ```
//!
//! The test asserts the invariant a structural divergence breaks: every `(slot, item)` our server produces is in the
//! oracle's support for that slot, the unconditional pieces are always produced, and each of the 67 types with no
//! oracle equipment produces none. Fox and wandering trader are bounded but not required: their main-hand item comes
//! from a runtime goal or a pickup, not from `finalizeSpawn`.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "EquipBot";

/// Oracle support: `(type, slot, item)` triples seen at least once in 20 oracle summons.
const SUPPORT: &[(&str, &str, &str)] = &[
    ("minecraft:bogged", "mainhand", "minecraft:bow"),
    ("minecraft:drowned", "mainhand", "minecraft:fishing_rod"),
    ("minecraft:drowned", "mainhand", "minecraft:trident"),
    // 3% roll, unconditional on the spawn reason (`Drowned`); the oracle's 20-summon sample missed it.
    ("minecraft:drowned", "offhand", "minecraft:nautilus_shell"),
    ("minecraft:evoker", "head", "minecraft:white_banner"),
    ("minecraft:husk", "mainhand", "minecraft:iron_shovel"),
    // `Zombie.populateDefaultEquipmentSlots`' iron-tool roll (`Zombie`) serves the whole family.
    ("minecraft:husk", "mainhand", "minecraft:iron_sword"),
    ("minecraft:husk", "mainhand", "minecraft:iron_spear"),
    // `ZombieVillager.finalizeSpawn` calls `Zombie.finalizeSpawn` (`ZombieVillager`), so the family's
    // 1% iron-tool roll (`Zombie`) applies; the oracle's 20 summons missed it.
    ("minecraft:zombie_villager", "mainhand", "minecraft:iron_sword"),
    ("minecraft:zombie_villager", "mainhand", "minecraft:iron_spear"),
    ("minecraft:zombie_villager", "mainhand", "minecraft:iron_shovel"),
    ("minecraft:zombie", "mainhand", "minecraft:iron_sword"),
    ("minecraft:zombie", "mainhand", "minecraft:iron_spear"),
    ("minecraft:zombie", "mainhand", "minecraft:iron_shovel"),
    ("minecraft:illusioner", "mainhand", "minecraft:bow"),
    ("minecraft:illusioner", "head", "minecraft:white_banner"),
    ("minecraft:parched", "mainhand", "minecraft:bow"),
    ("minecraft:piglin", "mainhand", "minecraft:crossbow"),
    ("minecraft:piglin", "mainhand", "minecraft:golden_spear"),
    ("minecraft:piglin", "mainhand", "minecraft:golden_sword"),
    ("minecraft:piglin", "head", "minecraft:golden_helmet"),
    ("minecraft:piglin", "chest", "minecraft:golden_chestplate"),
    ("minecraft:piglin", "legs", "minecraft:golden_leggings"),
    ("minecraft:piglin", "feet", "minecraft:golden_boots"),
    ("minecraft:piglin_brute", "mainhand", "minecraft:golden_axe"),
    ("minecraft:pillager", "mainhand", "minecraft:crossbow"),
    ("minecraft:pillager", "head", "minecraft:white_banner"),
    ("minecraft:skeleton", "mainhand", "minecraft:bow"),
    ("minecraft:stray", "mainhand", "minecraft:bow"),
    ("minecraft:vindicator", "mainhand", "minecraft:iron_axe"),
    ("minecraft:vindicator", "head", "minecraft:white_banner"),
    ("minecraft:vex", "mainhand", "minecraft:iron_sword"),
    ("minecraft:wither_skeleton", "mainhand", "minecraft:stone_sword"),
    ("minecraft:zombified_piglin", "mainhand", "minecraft:golden_sword"),
    ("minecraft:zombified_piglin", "mainhand", "minecraft:golden_spear"),
    // `Strider.finalizeSpawn`'s zombified-piglin jockey puts a saddle on it (`Strider`); the 1/30 roll
    // missed the oracle's 20-summon sample but did show up in a 15-summon run.
    ("minecraft:strider", "saddle", "minecraft:saddle"),
    // The first oracle run (15 summons) saw a sulfur cube wearing a wool body piece; the 20-summon count run did not
    // roll one, so it stays permissive here.
    ("minecraft:sulfur_cube", "body", "minecraft:white_wool"),
    ("minecraft:sulfur_cube", "body", "minecraft:gray_wool"),
    ("minecraft:sulfur_cube", "body", "minecraft:light_gray_wool"),
    ("minecraft:sulfur_cube", "body", "minecraft:black_wool"),
    // Not `finalizeSpawn` gear: bounded so a wrong spawn item still fails.
    ("minecraft:fox", "mainhand", "minecraft:egg"),
    ("minecraft:fox", "mainhand", "minecraft:feather"),
    ("minecraft:fox", "mainhand", "minecraft:leather"),
    ("minecraft:fox", "mainhand", "minecraft:rabbit_hide"),
    ("minecraft:fox", "mainhand", "minecraft:wheat"),
    ("minecraft:wandering_trader", "mainhand", "minecraft:potion"),
];

/// The pieces every oracle summon produced (`count == 20/20`).
const ALWAYS: &[(&str, &str, &str)] = &[
    ("minecraft:bogged", "mainhand", "minecraft:bow"),
    ("minecraft:illusioner", "mainhand", "minecraft:bow"),
    ("minecraft:parched", "mainhand", "minecraft:bow"),
    ("minecraft:piglin_brute", "mainhand", "minecraft:golden_axe"),
    ("minecraft:pillager", "mainhand", "minecraft:crossbow"),
    ("minecraft:skeleton", "mainhand", "minecraft:bow"),
    ("minecraft:stray", "mainhand", "minecraft:bow"),
    ("minecraft:vex", "mainhand", "minecraft:iron_sword"),
    ("minecraft:vindicator", "mainhand", "minecraft:iron_axe"),
    ("minecraft:wither_skeleton", "mainhand", "minecraft:stone_sword"),
    // `zombified_piglin` is NOT here: `ZombifiedPiglin.populateDefaultEquipmentSlots` rolls `nextInt(20) == 0` for a
    // golden spear (`ZombifiedPiglin`), so a single summon can legitimately carry the spear instead of
    // the sword (both are in SUPPORT).
];

/// Every living type the oracle swept (`entities.json` categories except `misc`/`player`), minus the two whose
/// main hand is a runtime goal or a pickup.
const TYPES: &[&str] = &[
    "minecraft:allay", "minecraft:armadillo", "minecraft:axolotl", "minecraft:bat", "minecraft:bee",
    "minecraft:blaze", "minecraft:bogged", "minecraft:breeze", "minecraft:camel", "minecraft:camel_husk",
    "minecraft:cat", "minecraft:cave_spider", "minecraft:chicken", "minecraft:cod", "minecraft:copper_golem",
    "minecraft:cow", "minecraft:creaking", "minecraft:creeper", "minecraft:dolphin", "minecraft:donkey",
    "minecraft:drowned", "minecraft:elder_guardian", "minecraft:enderman", "minecraft:endermite",
    "minecraft:evoker", "minecraft:glow_squid", "minecraft:goat", "minecraft:guardian", "minecraft:hoglin",
    "minecraft:horse", "minecraft:husk", "minecraft:illusioner", "minecraft:iron_golem", "minecraft:llama",
    "minecraft:magma_cube", "minecraft:mooshroom", "minecraft:mule", "minecraft:ocelot", "minecraft:panda",
    "minecraft:parched", "minecraft:phantom", "minecraft:piglin", "minecraft:piglin_brute", "minecraft:pig",
    "minecraft:pillager", "minecraft:polar_bear", "minecraft:pufferfish", "minecraft:rabbit",
    "minecraft:ravager", "minecraft:salmon", "minecraft:sheep", "minecraft:shulker", "minecraft:silverfish",
    "minecraft:skeleton", "minecraft:skeleton_horse", "minecraft:slime", "minecraft:sniffer",
    "minecraft:snow_golem", "minecraft:spider", "minecraft:squid", "minecraft:stray", "minecraft:strider",
    "minecraft:sulfur_cube", "minecraft:tadpole", "minecraft:trader_llama", "minecraft:tropical_fish",
    "minecraft:turtle", "minecraft:vex", "minecraft:villager", "minecraft:vindicator",
    "minecraft:wandering_trader", "minecraft:warden", "minecraft:witch", "minecraft:wither",
    "minecraft:wither_skeleton", "minecraft:wolf", "minecraft:zoglin", "minecraft:zombie",
    "minecraft:zombie_horse", "minecraft:zombie_villager", "minecraft:zombified_piglin", "minecraft:fox",
];

const SLOTS: [(&str, usize); 8] = [
    ("mainhand", beichen_player::entity::living::SLOT_MAINHAND),
    ("offhand", beichen_player::entity::living::SLOT_OFFHAND),
    ("feet", beichen_player::entity::living::SLOT_FEET),
    ("legs", beichen_player::entity::living::SLOT_LEGS),
    ("chest", beichen_player::entity::living::SLOT_CHEST),
    ("head", beichen_player::entity::living::SLOT_HEAD),
    ("body", beichen_player::entity::living::SLOT_BODY),
    ("saddle", beichen_player::entity::living::SLOT_SADDLE),
];

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    // The oracle ran at midnight with mob loot off: burning undead would otherwise die before the dump.
    srv.cmd("time set midnight");
    srv.cmd("gamerule doMobLoot false");
    (srv, c)
}

/// The equipment of every live `type` in the overworld, as `(entity eid, [(slot name, item name)])`, skipping
/// empty slots.
fn equipment_of(srv: &TestServer, type_name: &str) -> Vec<(i32, Vec<(&'static str, String)>)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == type_name)
        .filter_map(|e| match &e.data {
            EntData::Mob(m) if !m.living.dead => {
                let mut worn = Vec::new();
                for (name, slot) in SLOTS {
                    let stack = &m.living.equipment[slot];
                    if !stack.is_empty() {
                        worn.push((name, stack.item.name().to_string()));
                    }
                }
                Some((e.eid, worn))
            }
            _ => None,
        })
        .collect()
}

/// One type: summon it 10 times through the command path (the same `finalize_spawn` a natural spawn runs for
/// equipment), collect `(slot, item)` pairs, then kill them.
fn sweep_type(srv: &mut TestServer, type_name: &str) -> Vec<(String, String)> {
    srv.cmd(&format!("kill @e[type={type_name}]"));
    for i in 0..10 {
        srv.cmd(&format!(
            "summon {type_name} {} 201 {}",
            2 + (i % 6),
            2 + (i / 6)
        ));
    }
    let mut seen = Vec::new();
    for (_, worn) in equipment_of(srv, type_name) {
        for (slot, item) in worn {
            let pair = (slot.to_string(), item);
            if !seen.contains(&pair) {
                seen.push(pair);
            }
        }
    }
    srv.cmd(&format!("kill @e[type={type_name}]"));
    seen
}

#[test]
fn every_living_type_spawns_the_equipment_the_oracle_gives_it() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let mut problems = Vec::new();
    for type_name in TYPES {
        let seen = sweep_type(&mut srv, type_name);
        for (slot, item) in &seen {
            let allowed = SUPPORT
                .iter()
                .any(|(t, s, i)| t == type_name && s == slot && i == item);
            if !allowed {
                problems.push(format!("{type_name}: {slot} {item} is not in the oracle's support"));
            }
        }
    }
    assert!(problems.is_empty(), "equipment the oracle never gives:\n{}", problems.join("\n"));
    // A second pass for the unconditional pieces: a single summon must already carry them.
    let mut missing = Vec::new();
    for (type_name, slot, item) in ALWAYS {
        srv.cmd(&format!("kill @e[type={type_name}]"));
        srv.cmd(&format!("summon {type_name} 2 201 2"));
        let seen = equipment_of(&srv, type_name);
        let has = seen
            .iter()
            .any(|(_, worn)| worn.iter().any(|(s, i)| s == slot && i == item));
        srv.cmd(&format!("kill @e[type={type_name}]"));
        if !has {
            let kinds: Vec<String> = srv
                .server
                .overworld()
                .entities
                .iter()
                .filter(|e| !e.removed)
                .map(|e| e.kind.type_name().to_string())
                .collect();
            missing.push(format!(
                "{type_name}: no {item} in {slot} (the oracle gives it on every summon); entities={kinds:?} worn={seen:?}"
            ));
        }
    }
    assert!(missing.is_empty(), "missing unconditional equipment:\n{}", missing.join("\n"));
}

/// The 67 types whose oracle summons produced no equipment at all must stay bare: this is the half of the sweep
/// that catches invented gear (`populateDefaultEquipmentSlots` applied where vanilla has none, or a hand item set by
/// the wrong branch).
#[test]
fn types_without_oracle_equipment_spawn_bare() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let with_support: Vec<&str> = SUPPORT.iter().map(|(t, _, _)| *t).collect();
    let mut extra = Vec::new();
    for type_name in TYPES {
        if with_support.contains(type_name) {
            continue;
        }
        let seen = sweep_type(&mut srv, type_name);
        if !seen.is_empty() {
            extra.push(format!("{type_name}: {seen:?}"));
        }
    }
    assert!(extra.is_empty(), "equipment the oracle never gives:\n{}", extra.join("\n"));
}

/// A baby mob never wears armour (`Mob.populateDefaultEquipmentSlots` is skipped for babies in the types that
/// gate on `isAdult`; `/summon {Age:-24000}` skips `finalizeSpawn` entirely in 26.3).
#[test]
fn a_baby_spawn_egg_style_summon_carries_no_armour() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    srv.cmd("summon minecraft:piglin 2 201 2 {Age:-24000}");
    srv.cmd("summon minecraft:zombie 3 201 2 {Age:-24000}");
    let piglin = equipment_of(&srv, "minecraft:piglin");
    assert!(
        piglin.iter().all(|(_, worn)| worn.is_empty()),
        "a baby piglin summoned with NBT skips finalizeSpawn: {piglin:?}"
    );
    let zombie_baby = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:zombie")
        .filter_map(|e| match &e.data {
            EntData::Mob(m) if matches!(m.variant, MobVariant::Zombie { .. }) => Some(m),
            _ => None,
        })
        .count();
    assert!(zombie_baby > 0, "the zombie loaded");
}
