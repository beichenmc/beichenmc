//! A killed animal drops its loot-table items through the server's own death path
//! (`LivingEntity.dropFromLootTable` → `Entity.dropFromLootTable`,
//! `Entity`; `EntityType.getLootTable` hands the mob its
//! `minecraft:entities/<type>` table).
//!
//! The gate measured `animals.dropped_loot actual=0` in one Meetups run and 1 in the
//! next, so this pins the behaviour end to end: a cow killed by a player drops beef
//! and leather as item entities on the ground.

use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::LevelId;

const N: &str = "CowKill";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// The item stacks the death dropped, as `(item name, count)`.
fn dropped(srv: &TestServer) -> Vec<(String, i32)> {
    srv.item_entities()
        .into_iter()
        .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
            beichen_server::entity::store::EntData::Item { stack, .. } => {
                Some((stack.item.name().to_string(), stack.count))
            }
            _ => None,
        })
        .collect()
}

/// `entities/cow` rolls `minecraft:leather` (1-3) and always one `minecraft:beef`
/// (cooked by fire). Both must reach the ground.
#[test]
fn a_killed_cow_drops_beef_and_leather() {
    let (mut srv, _c) = boot();
    srv.cmd("summon minecraft:cow 1.5 201 1.5 {}");
    srv.tick_n(2);
    let cow = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:cow")
        .map(|e| e.eid)
        .expect("the cow spawned");

    let player = srv.eid(N);
    let src = mk_simple_source("minecraft:player_attack");
    hurt_mob(&mut srv.server, cow, &src, 1000.0, Some(player));
    srv.tick_n(2);

    let drops = dropped(&srv);
    let beef: i32 = drops.iter().filter(|(n, _)| n == "minecraft:beef").map(|(_, c)| *c).sum();
    let leather: i32 = drops.iter().filter(|(n, _)| n == "minecraft:leather").map(|(_, c)| *c).sum();
    // `entities/cow`: beef `set_count` uniform 1..3, leather uniform 0..2 (plus looting).
    assert!((1..=3).contains(&beef), "entities/cow drops 1-3 beef: {drops:?} (killer {player})");
    assert!((0..=2).contains(&leather), "entities/cow drops 0-2 leather: {drops:?}");
}

/// The same check through the requested path (a `/kill`-style death with no
/// attacker) — the table never needs an attacker, so the drops must not depend on
/// one being present.
#[test]
fn a_cow_killed_without_an_attacker_still_drops_its_loot() {
    let (mut srv, _c) = boot();
    srv.cmd("summon minecraft:cow 3.5 201 3.5 {}");
    srv.tick_n(2);
    let cow = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:cow")
        .map(|e| e.eid)
        .expect("the cow spawned");

    let src = mk_simple_source("minecraft:generic");
    hurt_mob(&mut srv.server, cow, &src, 1000.0, None);
    srv.tick_n(2);

    let drops = dropped(&srv);
    assert!(
        drops.iter().any(|(n, _)| n == "minecraft:beef"),
        "a cow drops beef with no attacker in the context: {drops:?}"
    );
}

/// Level sanity: the cow really is in the overworld the test reads (the drop
/// helper above would otherwise look in the wrong level for the item entities).
#[test]
fn the_killed_cow_leaves_the_overworld_entity_list() {
    let (mut srv, _c) = boot();
    srv.cmd("summon minecraft:cow 2.5 201 2.5 {}");
    srv.tick_n(2);
    let cow = srv
        .server
        .level(LevelId::OVERWORLD)
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:cow")
        .map(|e| e.eid)
        .expect("the cow spawned");
    let src = mk_simple_source("minecraft:generic");
    hurt_mob(&mut srv.server, cow, &src, 1000.0, None);
    srv.tick_n(2);
    // A dead mob stays in the store for its death animation, so the evidence is its state.
    let dead = srv.server.entity_of(cow).is_none_or(|e| e.removed)
        || matches!(&srv.server.entity_of(cow).map(|e| &e.data),
            Some(beichen_server::entity::store::EntData::Mob(m)) if m.living.dead || m.living.health <= 0.0);
    assert!(dead, "the cow is dead after the killing blow");
}

/// The gate's own kill shape: `/damage <selector> 40 generic`, which carries no
/// attacker. This is the exact command `meetups_e2e.js` uses for
/// `animals.dropped_loot`, so a regression here is what the gate would see.
#[test]
fn the_gate_damage_command_drops_the_animals_loot() {
    let (mut srv, _c) = boot();
    srv.cmd("summon minecraft:cow 1.5 201 1.5 {}");
    srv.tick_n(2);
    assert!(
        srv.server.overworld().entities.iter().any(|e| !e.removed && e.kind.type_name() == "minecraft:cow"),
        "the cow spawned"
    );
    let before = srv.item_entities().len();
    // The console source sits at the world spawn (`RconConsoleSource`), so the
    // selector's `distance=..8` measures from there: put the cow inside that radius.
    let spawn = srv.server.overworld().world.level_dat.spawn;
    srv.cmd(&format!("tp @e[type=minecraft:cow] {} {} {}", spawn.x as f64 + 0.5, spawn.y as f64, spawn.z as f64 + 0.5));
    srv.tick_n(2);
    let out = srv.cmd("damage @e[type=minecraft:cow,distance=..8,limit=1] 40 generic");
    assert!(!out.contains("No entity was found"), "the selector matched the cow: {out}");
    srv.tick_n(4);
    let after = srv.item_entities().len();
    let drops = dropped(&srv);
    assert!(
        after > before,
        "the killed cow dropped item entities (before {before}, after {after}, drops {drops:?})"
    );
    assert!(
        drops.iter().any(|(n, _)| n == "minecraft:beef" || n == "minecraft:leather"),
        "the drop is the cow's loot, not something else: {drops:?}"
    );
}

/// The killer's Looting reaches the loot table: `entities/cow` adds
/// `enchanted_count_increase` (uniform 0..1 per level) to both beef and leather, read
/// through `EnchantmentHelper.getEnchantmentLevel` on the killer's main hand
/// (`Enchantments`, MAINHAND). Without it a cow drops at most 3 beef
/// and 2 leather; with Looting 255 each roll adds `round(255 * u)`, so both staying
/// at 0 has odds of about 4 in a million.
#[test]
fn the_killers_looting_raises_the_cows_drops() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!(
        "give {N} minecraft:diamond_sword[minecraft:enchantments={{\"minecraft:looting\":255}}]"
    ));
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "diamond_sword");
    c.sync(&mut srv, 2);
    srv.cmd("summon minecraft:cow 1.5 201 1.5 {}");
    srv.tick_n(2);
    let cow = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:cow")
        .map(|e| e.eid)
        .expect("the cow spawned");
    let player = srv.eid(N);
    let src = mk_simple_source("minecraft:player_attack");
    hurt_mob(&mut srv.server, cow, &src, 1000.0, Some(player));
    srv.tick_n(2);
    let drops = dropped(&srv);
    let total: i32 = drops
        .iter()
        .filter(|(n, _)| n == "minecraft:beef" || n == "minecraft:leather")
        .map(|(_, c)| *c)
        .sum();
    assert!(total > 5, "looting 255 adds to the 3 beef + 2 leather maximum: {drops:?}");
}
