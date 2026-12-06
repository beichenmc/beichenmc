//! A mob's `DeathLootTable` NBT overrides the table its death roll rolls, and `DeathLootTableSeed` is
//! read as the roll's seed (`Mob` fields, save, load,
//! `getLootTable`, `getLootTableSeed`; `LivingEntity` passes the seed to
//! `getRandomItems`). `/summon` with the tag goes through the same loader.

use beichen_server::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_player::entity::living::{mob_from_nbt, mob_to_nbt};
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "DeathTableKill";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// The item stacks on the ground, as `(item name, count)`.
fn dropped(srv: &TestServer) -> Vec<(String, i32)> {
    srv.item_entities()
        .into_iter()
        .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
            EntData::Item { stack, .. } => Some((stack.item.name().to_string(), stack.count)),
            _ => None,
        })
        .collect()
}

/// Summons one zombie with `nbt` (`/summon` merges it over the constructor state) and returns its eid: the new zombie
/// at the summon point (natural spawning can add zombies elsewhere in the loaded chunks, even on the platform at night).
fn summon_zombie(srv: &mut TestServer, nbt: &str) -> i32 {
    let zombies = |srv: &TestServer| -> Vec<i32> {
        srv.server
            .overworld()
            .entities
            .iter()
            .filter(|e| !e.removed && e.kind.type_name() == "minecraft:zombie")
            .filter(|e| (e.pos.x - 1.5).abs() < 1.0 && (e.pos.y - 201.0).abs() < 1.0 && (e.pos.z - 1.5).abs() < 1.0)
            .map(|e| e.eid)
            .collect()
    };
    let before = zombies(srv);
    srv.cmd(&format!("summon minecraft:zombie 1.5 201 1.5 {nbt}"));
    srv.tick_n(2);
    zombies(srv).into_iter().find(|e| !before.contains(e)).expect("the zombie spawned")
}

/// The override replaces `entities/zombie`: the zombie's own table (rotten flesh, 0-2) never runs, and the
/// `blocks/dirt` table it names drops dirt.
#[test]
fn a_death_loot_table_override_replaces_the_entity_table() {
    let (mut srv, _c) = boot();
    let zombie = summon_zombie(&mut srv, r#"{DeathLootTable:"minecraft:blocks/dirt"}"#);
    let player = srv.eid(N);
    hurt_mob(&mut srv.server, zombie, &mk_simple_source("minecraft:player_attack"), 1000.0, Some(player));
    srv.tick_n(2);

    let drops = dropped(&srv);
    assert!(drops.iter().any(|(n, _)| n == "minecraft:dirt"), "the DeathLootTable override drops dirt: {drops:?}");
    assert!(
        !drops.iter().any(|(n, _)| n == "minecraft:rotten_flesh"),
        "entities/zombie does not roll once a DeathLootTable is set: {drops:?}"
    );
}

/// `DeathLootTable` loads with its namespace defaulted (`Identifier.parse`), and `DeathLootTableSeed` is read
/// exactly (a 64-bit seed must not round through a float).
#[test]
fn the_death_loot_table_and_seed_load_from_nbt() {
    let (mut srv, _c) = boot();
    let zombie = summon_zombie(
        &mut srv,
        r#"{DeathLootTable:"blocks/dirt",DeathLootTableSeed:-9007199254740993L}"#,
    );
    let Some(EntData::Mob(mob)) = srv.server.entity_of(zombie).map(|e| &e.data) else {
        panic!("the summoned zombie is a mob");
    };
    assert_eq!(mob.death_loot_table.as_deref(), Some("minecraft:blocks/dirt"));
    assert_eq!(mob.death_loot_table_seed, -9_007_199_254_740_993);
}

/// Without the tag the zombie keeps `entities/zombie` and no override (`Mob.getLootTable` falls back to
/// `super`, `Mob`).
#[test]
fn a_zombie_without_the_tag_has_no_death_loot_table_override() {
    let (mut srv, _c) = boot();
    let zombie = summon_zombie(&mut srv, "{}");
    let Some(EntData::Mob(mob)) = srv.server.entity_of(zombie).map(|e| &e.data) else {
        panic!("the summoned zombie is a mob");
    };
    assert_eq!(mob.death_loot_table, None);
    assert_eq!(mob.death_loot_table_seed, 0);
}

const COW_SEEDED: &str = r#"{DeathLootTable:"minecraft:entities/cow",DeathLootTableSeed:424242L}"#;

/// The eids of the live `mob` entities in the overworld.
fn mob_eids(srv: &TestServer, mob: &str) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == mob)
        .map(|e| e.eid)
        .collect()
}

/// Summons one `mob` with `nbt`, kills it with the player's hit and returns the stacks its death dropped, sorted.
fn kill_summoned(srv: &mut TestServer, player: i32, mob: &str, nbt: &str) -> Vec<(String, i32)> {
    let before_mobs = mob_eids(srv, mob);
    srv.cmd(&format!("summon {mob} 1.5 201 1.5 {nbt}"));
    srv.tick_n(2);
    let eid = mob_eids(srv, mob).into_iter().find(|e| !before_mobs.contains(e)).expect("the mob spawned");
    let before_items: Vec<i32> = srv.item_entities().into_iter().map(|(e, _)| e).collect();
    hurt_mob(&mut srv.server, eid, &mk_simple_source("minecraft:player_attack"), 1000.0, Some(player));
    srv.tick_n(2);
    let mut drops: Vec<(String, i32)> = srv
        .item_entities()
        .into_iter()
        .filter(|(e, _)| !before_items.contains(e))
        .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
            EntData::Item { stack, .. } => Some((stack.item.name().to_string(), stack.count)),
            _ => None,
        })
        .collect();
    drops.sort();
    drops
}

/// `DeathLootTableSeed` is the death roll's seed (`LivingEntity`): two cows with the same non-zero seed drop
/// the same stacks, even though the level random moved between the two kills.
#[test]
fn a_death_loot_table_seed_makes_the_roll_repeat() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let first = kill_summoned(&mut srv, player, "minecraft:cow", COW_SEEDED);
    // An unseeded zombie kill advances the level random before the second cow rolls.
    kill_summoned(&mut srv, player, "minecraft:zombie", "{}");
    let second = kill_summoned(&mut srv, player, "minecraft:cow", COW_SEEDED);
    assert!(first.iter().any(|(n, _)| n == "minecraft:beef"), "the cow table drops beef: {first:?}");
    assert_eq!(first, second, "the same seed rolls the same drops");
}

/// `Mob.addAdditionalSaveData` writes `DeathLootTable` and `DeathLootTableSeed` (`Mob`) and
/// `readAdditionalSaveData` reads them back (`Mob`): the saved tag loads the same override and seed.
#[test]
fn the_death_loot_table_round_trips_through_save_and_load() {
    let (mut srv, _c) = boot();
    let zombie = summon_zombie(&mut srv, r#"{DeathLootTable:"minecraft:blocks/dirt",DeathLootTableSeed:-77L}"#);
    let Some(EntData::Mob(mob)) = srv.server.entity_of(zombie).map(|e| &e.data) else {
        panic!("the summoned zombie is a mob");
    };
    let mut saved = mc_nbt::Compound::new();
    mob_to_nbt(mob, &mut saved);
    assert_eq!(saved.get_str("DeathLootTable"), Some("minecraft:blocks/dirt"));
    let loaded = mob_from_nbt("minecraft:zombie", &saved).expect("the saved zombie loads");
    assert_eq!(loaded.death_loot_table.as_deref(), Some("minecraft:blocks/dirt"));
    assert_eq!(loaded.death_loot_table_seed, -77);
}
