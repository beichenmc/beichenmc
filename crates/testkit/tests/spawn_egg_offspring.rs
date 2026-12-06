//! Spawn-egg babies (`Mob.checkAndHandleImportantInteractions`, `Mob`, over
//! `SpawnEggItem.spawnOffspringFromSpawnEgg`, `SpawnEggItem`): a held egg of the mob's own type spawns a
//! baby, uses one egg, and runs `onOffspringSpawnedFromEgg` (`Fox` trusts the spawner).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::interact::spawn_child_from_breeding;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "EggBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("clear {N}"));
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

/// Every live mob of `name` as `(eid, age)`.
fn mobs(srv: &TestServer, name: &str) -> Vec<(i32, i32)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Mob(m) if m.type_name() == name => Some((e.eid, m.age)),
            _ => None,
        })
        .collect()
}

/// The number of `item` in the player's selected hand slot.
fn held_count(srv: &TestServer, name: &str) -> i32 {
    let p = srv.server.players.players.get(&srv.eid(N)).expect("player");
    let flat = 36 + p.inventory.selected as usize;
    p.inventory.slots[flat].0.as_ref().filter(|s| s.item.name() == name).map_or(0, |s| s.count)
}

/// A matching egg on an adult cow spawns a baby cow and uses one egg.
#[test]
fn a_cow_egg_on_a_cow_spawns_a_baby_cow() {
    let (mut srv, mut c) = boot();
    let cow = srv.summon_eid("minecraft:cow", 3.5, 201.0, 0.5, "{}");
    srv.give(N, "cow_spawn_egg", 2);
    c.hold(&mut srv, "cow_spawn_egg");
    let before = mobs(&srv, "minecraft:cow").len();
    c.interact_entity_at(&mut srv, cow, 0, Vec3 { x: 0.0, y: 0.0, z: 0.0 });
    srv.tick_n(2);
    let after = mobs(&srv, "minecraft:cow");
    assert_eq!(after.len(), before + 1, "one baby cow appears");
    assert!(
        after.iter().any(|&(eid, age)| eid != cow && age < 0),
        "the new cow is a baby (age {:?})",
        after
    );
    assert_eq!(held_count(&srv, "minecraft:cow_spawn_egg"), 1, "one egg is used up");
}

/// The self-pair children of the species with no table entry before: `Hoglin.getBreedOffspring` (`Hoglin`),
/// `Strider` (`Strider`), `Bee` (`Bee`), `Sniffer` (`Sniffer`), `HappyGhast` (`HappyGhast`).
/// Each egg on an adult makes one baby of its own type, and uses one egg. Before the table entries these eggs did nothing.
#[test]
fn the_new_self_pair_species_make_a_baby_of_their_own_type() {
    for (name, y) in [
        ("minecraft:hoglin", 201.0),
        ("minecraft:strider", 201.0),
        ("minecraft:bee", 201.0),
        ("minecraft:sniffer", 201.0),
        ("minecraft:happy_ghast", 205.0),
    ] {
        let (mut srv, mut c) = boot();
        let parent = srv.summon_eid(name, 3.5, y, 0.5, "{}");
        let egg = format!("{}_spawn_egg", name.trim_start_matches("minecraft:"));
        srv.give(N, &egg, 1);
        c.hold(&mut srv, &egg);
        let before = mobs(&srv, name).len();
        c.interact_entity_at(&mut srv, parent, 0, Vec3 { x: 0.0, y: 0.0, z: 0.0 });
        srv.tick_n(2);
        let after = mobs(&srv, name);
        assert_eq!(after.len(), before + 1, "{name}: one baby appears");
        assert!(after.iter().any(|&(eid, age)| eid != parent && age < 0), "{name}: the new one is a baby ({after:?})");
        assert_eq!(held_count(&srv, &egg), 0, "{name}: the egg is used up");
    }
}

/// `Fox.onOffspringSpawnedFromEgg` (`Fox`): the baby fox trusts the player who used the egg.
#[test]
fn a_fox_egg_on_a_fox_makes_a_baby_that_trusts_the_player() {
    let (mut srv, mut c) = boot();
    let fox = srv.summon_eid("minecraft:fox", 3.5, 201.0, 0.5, "{}");
    srv.give(N, "fox_spawn_egg", 1);
    c.hold(&mut srv, "fox_spawn_egg");
    c.interact_entity_at(&mut srv, fox, 0, Vec3 { x: 0.0, y: 0.0, z: 0.0 });
    srv.tick_n(2);
    let uuid = srv.player(N).identity.uuid;
    let babies: Vec<i32> = mobs(&srv, "minecraft:fox").into_iter().filter(|&(e, age)| e != fox && age < 0).map(|(e, _)| e).collect();
    assert_eq!(babies.len(), 1, "one baby fox appears");
    let e = srv.server.entity_of(babies[0]).expect("baby");
    let EntData::Mob(m) = &e.data else { panic!("mob") };
    let MobVariant::Fox { trusted, .. } = m.variant else { panic!("fox") };
    assert_eq!(trusted[0], Some(uuid), "the baby fox trusts the spawner");
}

/// A held egg of another type does nothing: no baby, and the egg is kept.
#[test]
fn a_cow_egg_on_a_fox_does_nothing() {
    let (mut srv, mut c) = boot();
    let fox = srv.summon_eid("minecraft:fox", 3.5, 201.0, 0.5, "{}");
    srv.give(N, "cow_spawn_egg", 1);
    c.hold(&mut srv, "cow_spawn_egg");
    let before = mobs(&srv, "minecraft:fox").len();
    c.interact_entity_at(&mut srv, fox, 0, Vec3 { x: 0.0, y: 0.0, z: 0.0 });
    srv.tick_n(2);
    assert_eq!(mobs(&srv, "minecraft:fox").len(), before, "no fox baby from a cow egg");
    assert_eq!(held_count(&srv, "minecraft:cow_spawn_egg"), 1, "the egg is kept");
}

/// `Zombie.onOffspringSpawnedFromEgg` (`Zombie`) runs on the zombie family's baby: a zombie egg makes a
/// baby zombie.
#[test]
fn a_zombie_egg_on_a_zombie_makes_a_baby_zombie() {
    let (mut srv, mut c) = boot();
    let zombie = srv.summon_eid("minecraft:zombie", 3.5, 201.0, 0.5, "{}");
    srv.give(N, "zombie_spawn_egg", 1);
    c.hold(&mut srv, "zombie_spawn_egg");
    c.interact_entity_at(&mut srv, zombie, 0, Vec3 { x: 0.0, y: 0.0, z: 0.0 });
    srv.tick_n(2);
    let babies = mobs(&srv, "minecraft:zombie").into_iter().filter(|&(e, age)| e != zombie && age < 0).count();
    assert_eq!(babies, 1, "one baby zombie appears");
}

/// `Villager.getBreedOffspring(level, self)` (`Villager`) through `SpawnEggItem`: a villager egg on an adult
/// villager makes a baby villager, with the rolled type finalized and no profession.
#[test]
fn a_villager_egg_on_a_villager_makes_a_baby_villager() {
    let (mut srv, mut c) = boot();
    let villager = srv.summon_eid("minecraft:villager", 3.5, 201.0, 0.5, "{}");
    srv.give(N, "villager_spawn_egg", 1);
    c.hold(&mut srv, "villager_spawn_egg");
    c.interact_entity_at(&mut srv, villager, 0, Vec3 { x: 0.0, y: 0.0, z: 0.0 });
    srv.tick_n(2);
    let babies = mobs(&srv, "minecraft:villager").into_iter().filter(|&(e, age)| e != villager && age < 0).count();
    assert_eq!(babies, 1, "one baby villager appears");
    assert_eq!(held_count(&srv, "minecraft:villager_spawn_egg"), 0, "the egg is used up");
}

/// `Animal.spawnChildFromBreeding` (`Animal`): the child comes from `getBreedOffspring`
/// and is added with `addFreshEntityWithPassengers`; `finalizeSpawn` never runs, so a baby strider
/// gets no jockey (`Strider`). 50 breeds, one baby each, no rider and no passenger.
#[test]
fn breeding_two_striders_makes_one_baby_with_no_jockey() {
    let (mut srv, _c) = boot();
    let a = srv.summon_eid("minecraft:strider", 3.5, 201.0, 0.5, "{}");
    let b = srv.summon_eid("minecraft:strider", 4.5, 201.0, 0.5, "{}");
    for _ in 0..50 {
        let before: std::collections::HashSet<i32> =
            mobs(&srv, "minecraft:strider").into_iter().map(|(e, _)| e).collect();
        spawn_child_from_breeding(&mut srv.server, a, b);
        srv.tick_n(2);
        let after = mobs(&srv, "minecraft:strider");
        assert_eq!(after.len(), before.len() + 1, "one baby strider per breed");
        let &(baby, age) = after.iter().find(|e| !before.contains(&e.0)).expect("the new strider");
        assert!(age < 0, "the new strider is a baby (age {age})");
        let e = srv.server.entity_of(baby).expect("baby strider");
        assert!(e.passengers.is_empty(), "the baby strider carries no rider");
        assert!(e.vehicle.is_none(), "the baby strider rides nothing");
    }
}

/// `SpawnEggItem.spawnOffspringFromSpawnEgg` (`SpawnEggItem`): the child comes from
/// `getBreedOffspring` and is added without `finalizeSpawn`, so a baby strider gets no jockey
/// (`Strider`). 50 eggs on an adult, one baby each, no rider and no passenger.
#[test]
fn a_strider_egg_on_an_adult_strider_makes_one_baby_with_no_jockey() {
    let (mut srv, mut c) = boot();
    // `NoAI`: the adult stays within the player's reach for all 50 uses (a wandering one walks out of it).
    let parent = srv.summon_eid("minecraft:strider", 3.5, 201.0, 0.5, "{NoAI:1b}");
    srv.give(N, "strider_spawn_egg", 50);
    c.hold(&mut srv, "strider_spawn_egg");
    for _ in 0..50 {
        let before: std::collections::HashSet<i32> =
            mobs(&srv, "minecraft:strider").into_iter().map(|(e, _)| e).collect();
        c.interact_entity_at(&mut srv, parent, 0, Vec3 { x: 0.0, y: 0.0, z: 0.0 });
        srv.tick_n(2);
        let after = mobs(&srv, "minecraft:strider");
        assert_eq!(after.len(), before.len() + 1, "one baby strider per egg");
        let &(baby, age) = after.iter().find(|e| !before.contains(&e.0)).expect("the new strider");
        assert!(age < 0, "the new strider is a baby (age {age})");
        let e = srv.server.entity_of(baby).expect("baby strider");
        assert!(e.passengers.is_empty(), "the baby strider carries no rider");
        assert!(e.vehicle.is_none(), "the baby strider rides nothing");
    }
    assert_eq!(held_count(&srv, "minecraft:strider_spawn_egg"), 0, "all 50 eggs are used up");
}

/// `SpawnEggItem.useOn` → `spawnMob` (`SpawnEggItem`): the block path still runs
/// `finalizeSpawn`. `Strider.finalizeSpawn` seats a jockey on about 13 % of adult spawns (1 in 30 a
/// zombified piglin, else 1 in 10 a baby strider; `Strider`), so 192 block eggs with no
/// jockey at all would mean the pass never ran (0.87^192 is about 2e-12). No stream is pinned: other
/// consumers draw from the level stream on ticks the test does not control.
#[test]
fn a_strider_egg_on_a_block_still_runs_finalize_spawn() {
    let (mut srv, mut c) = boot();
    let mut jockeys = 0;
    for _ in 0..3 {
        srv.give(N, "strider_spawn_egg", 64);
        c.hold(&mut srv, "strider_spawn_egg");
        for _ in 0..64 {
            c.place(&mut srv, BlockPos::new(0, 200, 0), 1);
            srv.tick_n(2);
            let spawned = mobs(&srv, "minecraft:strider");
            assert!(!spawned.is_empty(), "the block egg spawns a strider");
            jockeys += spawned
                .iter()
                .filter(|(eid, _)| srv.server.entity_of(*eid).is_some_and(|e| !e.passengers.is_empty()))
                .count();
            srv.cmd("kill @e[type=!minecraft:player]");
            srv.tick_n(1);
        }
    }
    assert!(jockeys > 0, "192 striders from block eggs and not one finalizeSpawn jockey");
}
