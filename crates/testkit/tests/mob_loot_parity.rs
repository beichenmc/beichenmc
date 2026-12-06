//! Mob death loot and spawn-time state parity (`LivingEntity.dropFromLootTable`, `shouldDropLoot`,
//! `Monster.shouldDropLoot`, `ThrownEgg.onHit`, `TrialSpawner.spawnMob` → `Mob.equip`).
//!
//! Expected values come from a dedicated vanilla 26.3 oracle (port 25566, RCON 25567), `/summon` with NBT (which
//! skips `finalizeSpawn` in 26.3, `SummonCommand`), then `damage <entity> 1000 minecraft:generic` and
//! `execute as @e[type=item] run data get entity @s Item`:
//!
//! ```text
//! summon minecraft:sheep 2 100 4 {NoAI:1b,Colorb}; kill -> Raw Mutton {count: 2} + Red Wool {count: 1}
//! summon minecraft:sheep 2 100 2 {NoAI:1b,Colorb,Fire:200s}; kill -> Cooked Mutton {count: 1} + White Wool {count: 1}
//! summon minecraft:sheep... {NoAI:1b,Colorb,Shearedb}; kill -> Raw Mutton {count: 2} (no wool)
//! summon minecraft:sheep ... {NoAI:1b,Age:-24000}; kill -> (nothing)                                   (baby)
//! summon minecraft:cow   ... {NoAI:1b,Age:-24000}; kill -> (nothing)
//! summon minecraft:pig   ... {NoAI:1b,Age:-24000}; kill -> (nothing)
//! summon minecraft:chicken ... {NoAI:1b,Age:-24000}; kill -> (nothing)
//! summon minecraft:cow   ... {NoAI:1b}; kill -> Leather {count: 2} + Raw Beef {count: 2}
//! summon minecraft:sheep ... {NoAI:1b}; kill -> Raw Mutton {count: 1} + White Wool {count: 1}
//! summon minecraft:zombie... {NoAI:1b,IsBabyb}; kill -> Rotten Flesh {count: 1} (Monster keeps its loot)
//! summon minecraft:zombie ... {NoAI:1b}; kill -> Rotten Flesh {count: 2}
//! summon minecraft:sheep 2 100 2 {NoAI:1b,Fire:200s}; kill -> Cooked Mutton + White Wool
//! summon minecraft:zombie ... {equipment:{mainhand:{id:"minecraft:netherite_sword",count:1,components:
//!     {"minecraft:enchantments":{"minecraft:fire_aspect":2}}}}};
//!   damage @e[tag=s1] 20 minecraft:mob_attack by @e[tag=z1]
//!   -> Cooked Mutton {count: 2} + White Wool {count: 1}     (smelts_loot on the direct attacker)
//! ```
//!
//! Every count is the table's own uniform range (`mutton` 1-2, `rotten_flesh` 0-2), so the tests bound them instead
//! of pinning one draw.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "LootBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// Item stacks dropped in the overworld (the mobs die on the platform at y 201).
fn drops(srv: &TestServer) -> Vec<mc_protocol::item::ItemStack> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if !stack.is_empty() => Some(stack.clone()),
            _ => None,
        })
        .collect()
}

fn count_of(drops: &[mc_protocol::item::ItemStack], item: &str) -> i32 {
    drops.iter().filter(|s| s.item.name() == item).map(|s| s.count).sum()
}

fn only_mob(srv: &TestServer, type_name: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| {
            !e.removed
                && e.kind.type_name() == type_name
                && !matches!(&e.data, EntData::Mob(m) if m.living.dead)
        })
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("a {type_name} in the overworld"))
}

/// Kill the one mob of `type_name` with a neutral source (no attacker, `minecraft:generic` — the oracle's
/// `damage <e> 1000 minecraft:generic`): `die` runs the full loot path at once.
fn kill(srv: &mut TestServer, type_name: &str) {
    let eid = only_mob(srv, type_name);
    hurt_mob(&mut srv.server, eid, &mk_simple_source("minecraft:generic"), 1000.0, None);
}

/// A sheep's death loot is `entities/sheep` (`Entity.getLootTable` = `entities/<type>`, `Entity`: 26.3
/// `Sheep` has no `getLootTable` override), which rolls 1-2 mutton plus the wool subtable for its
/// `minecraft:sheep/color` component when it is not sheared (`sheep.json`, `entities/sheep/<colour>.json`).
#[test]
fn a_coloured_sheep_drops_mutton_and_its_own_wool() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 3);
    srv.cmd("summon minecraft:sheep 0.5 201 2.5 {NoAI:1b,Color:14b}");
    srv.tick_n(2);
    kill(&mut srv, "minecraft:sheep");
    srv.tick_n(1);
    let d = drops(&srv);
    let mutton = count_of(&d, "minecraft:mutton");
    assert!((1..=2).contains(&mutton), "1-2 raw mutton (oracle: count 2): {mutton} in {d:?}");
    assert_eq!(count_of(&d, "minecraft:red_wool"), 1, "red wool from a red sheep (oracle: Red Wool 1): {d:?}");
    assert_eq!(count_of(&d, "minecraft:white_wool"), 0, "no white wool from a red sheep");
}

/// `furnace_smelt` (`sheep.json`): a sheep on fire drops cooked mutton (`Entity.isOnFire`,
/// `Entity` — the `flags.is_on_fire` predicate). Oracle: `Fire:200s` → Cooked Mutton.
#[test]
fn a_burning_sheep_drops_cooked_mutton() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 3);
    srv.cmd("summon minecraft:sheep 0.5 201 2.5 {NoAI:1b,Fire:200s}");
    srv.tick_n(2);
    kill(&mut srv, "minecraft:sheep");
    srv.tick_n(1);
    let d = drops(&srv);
    let cooked = count_of(&d, "minecraft:cooked_mutton");
    assert!((1..=2).contains(&cooked), "1-2 cooked mutton (oracle: Cooked Mutton 1): {cooked} in {d:?}");
    assert_eq!(count_of(&d, "minecraft:mutton"), 0, "a burning sheep drops no raw mutton: {d:?}");
    assert_eq!(count_of(&d, "minecraft:white_wool"), 1, "the burning sheep keeps its wool: {d:?}");
}

/// `LivingEntity.shouldDropLoot` (`LivingEntity`) is `!isBaby() && MOB_DROPS`: a baby animal drops
/// nothing (oracle: baby cow, pig, chicken and sheep all dropped nothing). `Monster.shouldDropLoot`
/// (`Monster`) overrides the baby gate, so a baby zombie still drops (oracle: Rotten Flesh 1).
#[test]
fn baby_animals_drop_nothing_and_baby_monsters_still_drop() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 3);
    for (name, nbt) in [
        ("minecraft:cow", "{NoAI:1b,Age:-24000}"),
        ("minecraft:pig", "{NoAI:1b,Age:-24000}"),
        ("minecraft:chicken", "{NoAI:1b,Age:-24000}"),
        ("minecraft:sheep", "{NoAI:1b,Age:-24000}"),
    ] {
        srv.cmd(&format!("summon {name} 0.5 201 2.5 {nbt}"));
        srv.tick_n(1);
        kill(&mut srv, name);
        srv.tick_n(1);
        let d = drops(&srv);
        assert!(d.is_empty(), "a baby {name} drops nothing (oracle): {d:?}");
    }
    // A baby zombie is a `Monster`: the gamerule alone gates its loot, so it drops like an adult (oracle:
    // Rotten Flesh 1 for a baby). Its table's `rotten_flesh` count is 0-2, so a single kill can legitimately roll
    // nothing; eight kills make the class check unambiguous. Each summon's eid is tracked so a naturally spawned
    // zombie elsewhere on the platform can never stand in for it.
    for _ in 0..8 {
        // `Zombie.hurtServer` rolls reinforcements (`Zombie`, 5% * special) on every hit, so a kill can add an
        // unrelated adult zombie; the eid snapshot before the summon is the only exact way to name the new one.
        let before: Vec<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
        srv.cmd("summon minecraft:zombie 0.5 201 2.5 {NoAI:1b,IsBaby:1b}");
        srv.tick_n(1);
        let fresh = srv
            .server
            .overworld()
            .entities
            .iter()
            .filter(|e| !e.removed && !before.contains(&e.eid) && e.kind.type_name() == "minecraft:zombie")
            .map(|e| e.eid)
            .next()
            .expect("the summoned zombie exists");
        let baby = match &srv.server.entity_of(fresh).expect("zombie").data {
            EntData::Mob(m) => m.variant.is_baby(),
            _ => false,
        };
        assert!(baby, "the summoned zombie reads IsBaby:1b as the synched baby flag");
        hurt_mob(&mut srv.server, fresh, &mk_simple_source("minecraft:generic"), 1000.0, None);
        srv.tick_n(1);
    }
    let rotten = count_of(&drops(&srv), "minecraft:rotten_flesh");
    assert!(
        (1..=16).contains(&rotten),
        "eight baby zombies drop at least one rotten flesh (0-2 each): {rotten}"
    );
}

/// `ThrownEgg.onHit` (`ThrownEgg`): the `nextInt(32)` four-chicken draw happens only after a successful
/// `nextInt(8) == 0` hatch, and every hatched chicken takes `setAge(-24000)` — the synched baby flag
/// (`AgeableMob.setAge`, `AgeableMob`) must reach the client, not just the server store.
#[test]
fn a_hatched_chicken_is_a_baby_on_the_server_and_on_the_client() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 3);
    srv.give(N, "egg", 64);
    c.hold(&mut srv, "egg");
    c.look_at(&mut srv, Vec3::new(0.5, 200.0, 0.5));
    c.sync(&mut srv, 2);
    for _ in 0..60 {
        if srv.player(N).inventory.slots[36 + srv.player(N).inventory.selected as usize]
            .0
            .as_ref()
            .is_none_or(|s| s.is_empty())
        {
            c.hold(&mut srv, "egg");
        }
        c.use_item(&mut srv, 0);
        srv.tick_n(3);
        if srv
            .server
            .overworld()
            .entities
            .iter()
            .any(|e| !e.removed && e.kind.type_name() == "minecraft:chicken")
        {
            break;
        }
    }
    let chicken = only_mob(&srv, "minecraft:chicken");
    let age = match &srv.server.entity_of(chicken).expect("chicken").data {
        EntData::Mob(m) => m.age,
        _ => panic!("a mob"),
    };
    assert!(age < 0, "a hatched chicken is a baby (setAge(-24000)): age={age}");
    c.sync(&mut srv, 2);
    // `DATA_BABY_ID` is index 16 (`AgeableMob`): the client must be told the baby flag after the spawn
    // packet carried the adult default.
    let told = c.all::<wp::SetEntityData>().into_iter().any(|p| {
        p.id == chicken
            && p.items.iter().any(|i| {
                i.index == 16
                    && matches!(i.value, mc_protocol::metadata::EntityDataValue::Boolean(true))
            })
    });
    assert!(told, "the client receives DATA_BABY_ID = true for the hatched chicken");
}

/// `TrialSpawner.spawnMob` (`TrialSpawner`) applies the spawn data's `equipment` table through
/// `Mob.equip` (`Mob`) — the ominous trial-chamber mobs carry `minecraft:equipment/trial_chamber_ranged`
/// with `slot_drop_chances: 0.0` (`trial_spawner/trial_chamber/ranged/skeleton/ominous.json`). `EquipmentUser.equip`
/// rolls the table with the `EQUIPMENT` params and sets each slot's drop chance.
#[test]
fn a_trial_spawner_equipment_table_equips_the_mob_with_its_drop_chance() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 3);
    srv.cmd("summon minecraft:skeleton 0.5 201 2.5 {NoAI:1b}");
    srv.tick_n(1);
    let sk = only_mob(&srv, "minecraft:skeleton");
    // `slot_drop_chances: 0.0` is a bare number, which `EquipmentTable.DROP_CHANCES_CODEC` expands to every slot.
    let chances = [Some(0.0); 8];
    beichen_server::gameplay::mobs::equipment::equip_from_table(
        &mut srv.server,
        sk,
        "minecraft:equipment/trial_chamber_ranged",
        chances,
    );
    // `EquipmentUser.equip`: each rolled stack lands in its `resolveSlot` slot and takes the table's drop chance.
    let (equipment, chances) = match &srv.server.entity_of(sk).expect("skeleton").data {
        EntData::Mob(m) => (m.living.equipment.clone(), m.living.drop_chances),
        _ => panic!("a mob"),
    };
    let filled: Vec<usize> = (0..8).filter(|i| !equipment[*i].is_empty()).collect();
    assert!(!filled.is_empty(), "the equipment table rolls at least one stack");
    for slot in &filled {
        assert_eq!(chances[*slot], 0.0, "slot {slot} takes the table's slot_drop_chances 0.0");
    }
    // `trial_chamber_ranged`'s second pool always rolls a bow, so a bow is either in the main hand or, when the
    // nested `trial_chamber` pool already took that slot (`resolveSlot` skips a filled slot), not equipped at all.
    let has_bow = equipment.iter().any(|s| s.item.name() == "minecraft:bow");
    let main_taken = !equipment[beichen_player::entity::living::SLOT_MAINHAND].is_empty();
    assert!(has_bow || main_taken, "the ranged table's bow reaches the mob or the main hand is already taken");
}
