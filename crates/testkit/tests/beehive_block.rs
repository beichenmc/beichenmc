//! `BeehiveBlock` / `BeehiveBlockEntity` (`bee_nest` + `beehive`) — the S05
//! block-entity port.
//!
//! Covers, against the vanilla anchors in `beichen-world::beehive` and
//! `beichen-server::gameplay::beehive`:
//!   - the occupant timer (`BeeData.tick`, `BeehiveBlockEntity`)
//!     and the HONEY_DELIVERED honey bump on release,
//!   - shears and glass-bottle harvest at honey level 5 (`useItemOn`),
//!     including the `harvest/beehive` three-honeycomb drop,
//!   - the smoke calm (`CampfireBlock.isSmokeyPos`): a smoked hive harvests
//!     without releasing or angering its bees,
//!   - the fire-nearby emergency release (`isFireNearby`),
//!   - `playerDestroy`: an un-silked break releases and angers,
//!     a silk-touch break does not.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "HiveBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn honey(srv: &TestServer, pos: BlockPos) -> i32 {
    srv.server
        .level(beichen_server::level::LevelId(0))
        .world
        .block_state(pos)
        .property("honey_level")
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(-1)
}

/// Stored occupant count of the hive at `pos` (the BE list, not the world).
fn occupants(srv: &TestServer, pos: BlockPos) -> usize {
    srv.server
        .level(beichen_server::level::LevelId(0))
        .world
        .beehive(pos)
        .map(|h| h.occupant_count())
        .unwrap_or(0)
}

/// Count of live bee entities in the overworld.
fn bees(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:bee")
        .count()
}

/// Live bees within 4 blocks of the hive. The loaded world spawns unrelated
/// wild bees far away; a hive release only ever places its bee at the hive,
/// so the release assertions measure this radius, not the global count.
fn bees_near(srv: &TestServer, hive: BlockPos) -> usize {
    let (hx, hy, hz) = (hive.x as f64 + 0.5, hive.y as f64 + 0.5, hive.z as f64 + 0.5);
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:bee")
        .filter(|e| {
            let (dx, dy, dz) = (e.pos.x - hx, e.pos.y - hy, e.pos.z - hz);
            dx * dx + dy * dy + dz * dz <= 16.0
        })
        .count()
}

/// The anger target of the first live bee at the hive, if any.
fn bee_anger_target(srv: &TestServer) -> Option<Option<i32>> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:bee")
        .and_then(|e| match &e.data {
            EntData::Mob(m) => match &m.variant {
                MobVariant::Bee { anger_target, .. } => Some(*anger_target),
                _ => None,
            },
            _ => None,
        })
}

/// Seed a hive at `pos` with `n` nectarless occupants, bypassing the bee
/// entry path so the test controls exactly what is stored.
fn seed_occupants(srv: &mut TestServer, pos: BlockPos, n: usize, nectar: bool) {
    use beichen_world::beehive::{Beehive, Occupant};
    let level = srv.server.overworld_mut();
    level.world.ensure_beehive(pos);
    for _ in 0..n {
        let mut nbt = mc_nbt::Compound::new();
        nbt.insert("id", mc_nbt::Tag::String("minecraft:bee".into()));
        nbt.insert("HasNectar", mc_nbt::Tag::Byte(nectar as i8));
        let min = if nectar { 2400 } else { 600 };
        level.world.beehive_mut(pos).expect("hive").store_bee(Occupant {
            entity_nbt: nbt,
            ticks_in_hive: 0,
            min_ticks_in_hive: min,
        });
    }
    let _ = Beehive::empty();
}

/// Place a hive facing north with the given honey level, on the open platform.
fn place_hive(srv: &mut TestServer, pos: BlockPos, honey_level: i32) {
    let out = srv.cmd(&format!(
        "setblock {} {} {} minecraft:beehive[honey_level={},facing=north]",
        pos.x, pos.y, pos.z, honey_level
    ));
    assert!(!out.contains("Failed"), "beehive setblock: {out}");
}

/// Stand a campfire lit two blocks below the hive, which satisfies
/// `CampfireBlock.isSmokeyPos` (the walk stops on the first lit campfire).
fn light_campfire_below(srv: &mut TestServer, hive: BlockPos) {
    let out = srv.cmd(&format!(
        "setblock {} {} {} minecraft:campfire[lit=true]",
        hive.x,
        hive.y - 1,
        hive.z
    ));
    assert!(!out.contains("Failed"), "campfire setblock: {out}");
}


/// Drive the production `use_item_on` dispatch at the hive (the same seam
/// `minecart_item.rs` uses), holding whatever the test gave the player.
fn use_on_hive(srv: &mut TestServer, eid: i32, hive: BlockPos) {
    use mc_data::math::Vec3;
    use beichen_server::gameplay::blocks;
    blocks::handle_use_item_on(
        &mut srv.server,
        eid,
        mc_protocol::BlockHitResult {
            pos: hive,
            direction: 1,
            cursor: Vec3::new(0.5, 0.5, 0.5),
            inside: false,
            world_border_hit: false,
        },
        1,
        0,
    );
}

/// Break the hive through the production survival break path, optionally
/// with a silk-touch pickaxe in hand.
fn break_hive(srv: &mut TestServer, eid: i32, hive: BlockPos, silk: bool) {
    use beichen_server::gameplay::blocks;
    if silk {
        srv.cmd(&format!("give {N} minecraft:diamond_pickaxe[enchantments={{\"minecraft:silk_touch\":1}}] 1"));
    } else {
        srv.cmd(&format!("give {N} minecraft:diamond_pickaxe 1"));
    }
    srv.player_mut(N).inventory.selected = 0;
    blocks::break_block(&mut srv.server, eid, hive);
}

/// Total item count of `name` on the ground: the sum of stack counts, since
/// one item entity may carry a multi-count stack (the loot table's
/// `set_count` 3 lands as a single 3-count entity, as in vanilla).
fn count_items(srv: &TestServer, name: &str) -> i32 {
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == name => Some(stack.count),
            _ => None,
        })
        .sum()
}

#[test]
fn occupant_timer_releases_on_the_vanilla_tick_and_delivers_honey() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let hive = BlockPos::new(3, 201, 1);
    place_hive(&mut srv, hive, 0);
    seed_occupants(&mut srv, hive, 1, true);
    assert_eq!(occupants(&srv, hive), 1, "one stored nectar bee");
    let baseline = bees_near(&srv, hive);

    // `BeeData.tick` is due after `minTicksInHive` (2400) pre-increment
    // comparisons: the bee is still inside at 2400 ticks, out by 2402.
    for _ in 0..2404 {
        srv.tick();
    }
    assert_eq!(occupants(&srv, hive), 0, "released once past the floor");
    assert_eq!(bees_near(&srv, hive) - baseline, 1, "exactly the one released bee is spawned at the hive");
    assert_eq!(honey(&srv, hive), 1, "HONEY_DELIVERED bumps the honey level by one");
}

#[test]
fn nectarless_occupant_is_released_at_the_short_floor_without_honey() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let hive = BlockPos::new(3, 201, 1);
    place_hive(&mut srv, hive, 0);
    seed_occupants(&mut srv, hive, 1, false);
    for _ in 0..604 {
        srv.tick();
    }
    assert_eq!(occupants(&srv, hive), 0, "released at the 600-tick nectarless floor");
    assert_eq!(bees(&srv), 1, "the bee is spawned");
    assert_eq!(honey(&srv, hive), 0, "BEE_RELEASED delivers no honey");
}

#[test]
fn shears_at_honey_level_five_drop_three_honeycombs_and_empty_the_hive() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let hive = BlockPos::new(3, 201, 1);
    place_hive(&mut srv, hive, 5);
    seed_occupants(&mut srv, hive, 1, false);
    srv.cmd(&format!("give {N} minecraft:shears 1"));
    c.sync(&mut srv, 2);
    let eid = srv.eid(N);
    use_on_hive(&mut srv, eid, hive);

    assert_eq!(count_items(&srv, "minecraft:honeycomb"), 3, "the harvest/beehive table drops three honeycombs");
    assert_eq!(honey(&srv, hive), 0, "the harvest resets the honey level");
}

#[test]
fn glass_bottle_at_honey_level_five_yields_honey_and_resets_the_level() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let hive = BlockPos::new(3, 201, 1);
    place_hive(&mut srv, hive, 5);
    srv.cmd(&format!("give {N} minecraft:glass_bottle 1"));
    c.sync(&mut srv, 2);
    let eid = srv.eid(N);
    use_on_hive(&mut srv, eid, hive);

    assert_eq!(honey(&srv, hive), 0, "the bottle harvest resets the honey level");
    let held = srv
        .server
        .players.players
        .get(&eid)
        .and_then(|p| p.inventory.main_hand().0.clone())
        .map(|s| s.item.name().to_string());
    assert_eq!(held.as_deref(), Some("minecraft:honey_bottle"), "the glass bottle becomes a honey bottle");
}

#[test]
fn shears_below_honey_level_five_do_nothing() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let hive = BlockPos::new(3, 201, 1);
    place_hive(&mut srv, hive, 4);
    srv.cmd(&format!("give {N} minecraft:shears 1"));
    c.sync(&mut srv, 2);
    let eid = srv.eid(N);
    use_on_hive(&mut srv, eid, hive);

    assert_eq!(count_items(&srv, "minecraft:honeycomb"), 0, "no harvest below level 5");
    assert_eq!(honey(&srv, hive), 4, "the honey level is untouched below 5");
}

#[test]
fn smoked_hive_harvests_without_releasing_or_angering_its_bees() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let hive = BlockPos::new(3, 201, 1);
    place_hive(&mut srv, hive, 5);
    light_campfire_below(&mut srv, hive);
    seed_occupants(&mut srv, hive, 2, false);
    srv.cmd(&format!("give {N} minecraft:shears 1"));
    c.sync(&mut srv, 2);
    let eid = srv.eid(N);
    use_on_hive(&mut srv, eid, hive);

    assert_eq!(count_items(&srv, "minecraft:honeycomb"), 3, "the harvest still happens");
    assert_eq!(honey(&srv, hive), 0, "the honey level still resets");
    assert_eq!(occupants(&srv, hive), 2, "the smoked hive keeps its bees (calm)");
    assert_eq!(bees(&srv), 0, "no bee is released from a smoked hive");
}

#[test]
fn fire_next_to_an_occupied_hive_releases_everyone() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let hive = BlockPos::new(3, 201, 1);
    place_hive(&mut srv, hive, 0);
    seed_occupants(&mut srv, hive, 2, false);
    let out = srv.cmd(&format!("setblock {} {} {} minecraft:fire", hive.x + 1, hive.y, hive.z));
    assert!(!out.contains("Failed"), "fire setblock: {out}");
    srv.tick();
    assert_eq!(occupants(&srv, hive), 0, "the fire-nearby emergency release empties the hive");
    assert_eq!(bees(&srv), 2, "both bees are spawned");
}

#[test]
fn breaking_an_occupied_hive_releases_and_angers_its_bees() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let hive = BlockPos::new(3, 201, 1);
    place_hive(&mut srv, hive, 0);
    seed_occupants(&mut srv, hive, 2, false);
    let eid = srv.eid(N);
    break_hive(&mut srv, eid, hive, false);

    assert_eq!(occupants(&srv, hive), 0, "the break empties the hive");
    assert_eq!(bees(&srv), 2, "both bees are released on break");
    // `BeehiveBlock.angerNearbyBees` → `Bee.setTarget(player)` sets the live target at once
    // (`getTarget()`, `BeehiveBlock`).
    let live_target = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:bee")
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.ai.state.target.as_ref().map(|t| t.id)),
            _ => None,
        });
    assert_eq!(live_target, Some(Some(eid)), "a released bee targets the breaker (playerDestroy anger)");
    // The persistent anger target (`NeutralMob.updatePersistentAnger`, `NeutralMob`)
    // is copied on the bee's next AI step.
    srv.tick_n(1);
    assert_eq!(bee_anger_target(&srv), Some(Some(eid)), "the persistent anger target follows on the next tick");
}

#[test]
fn silk_touch_break_keeps_the_bees_in_the_hive_item() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let hive = BlockPos::new(3, 201, 1);
    place_hive(&mut srv, hive, 0);
    seed_occupants(&mut srv, hive, 2, false);
    let eid = srv.eid(N);
    break_hive(&mut srv, eid, hive, true);

    assert_eq!(bees(&srv), 0, "PREVENTS_BEE_SPAWNS_WHEN_MINING: no bee is released");
    let drop = srv.server.overworld().entities.iter().find_map(|e| match &e.data {
        EntData::Item { stack, .. } if stack.item.name() == "minecraft:beehive" => Some(stack),
        _ => None,
    }).expect("Silk Touch dropped the beehive");
    let Some(mc_protocol::item::DataComponent::Bees(occupants)) = drop.patch.get_named("bees") else {
        panic!("the item lost the stored bees: {:?}", drop.patch);
    };
    assert_eq!(occupants.len(), 2);
    assert!(occupants.iter().all(|o| {
        mc_data::registry::entry_name("minecraft:entity_type", o.entity_type) == Some("minecraft:bee")
            && o.min_ticks_in_hive == 600
    }));
}
