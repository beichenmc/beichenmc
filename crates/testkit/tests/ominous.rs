//! `Marker` (`Marker`) and `OminousItemSpawner`
//! (`OminousItemSpawner`).
//!
//! Vanilla anchors:
//! - `Marker`: 0x0, `noPhysics`, empty `tick`/`defineSynchedData`/save data,
//!   and `EntityType.MARKER.clientTrackingRange() == 0` — the entity is
//!   NEVER sent to clients.
//! - `OminousItemSpawner.create` + `tickServer` +
//!   `spawnItem` + `data get`-free state reads.
//!
//! Timing assertions read the entity's own `tick_count` (vanilla's
//! `tickCount`), never a wall-tick offset from the summon command.

use beichen_player::entity::store::{EntData, EntityKind};
use beichen_testkit::{coord, FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "MarkerBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn summon(srv: &mut TestServer, what: &str, x: f64, y: f64, z: f64) -> i32 {
    let (x, y, z) = (coord(x), coord(y), coord(z));
    let out = srv.cmd(&format!("summon {what} {x} {y} {z}"));
    assert!(out.contains("Summoned"), "summon {what} failed: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == format!("minecraft:{what}"))
        .map(|e| e.eid)
        .last()
        .unwrap_or_else(|| panic!("{what} missing after summon"))
}

fn spawner_state(srv: &TestServer, eid: i32) -> Option<(Option<String>, i64, i64)> {
    let e = srv.server.entity_of(eid)?;
    match &e.data {
        EntData::OminousItemSpawner { item, spawn_item_after_ticks } => Some((
            item.as_ref().map(|s| s.item.name().to_string()),
            *spawn_item_after_ticks,
            e.tick_count() as i64,
        )),
        _ => None,
    }
}

fn dropped_items(srv: &TestServer) -> Vec<String> {
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.item.name().to_string()),
            _ => None,
        })
        .collect()
}

/// The marker is 0x0, inert (an empty `tick`) and never reaches a client:
/// `EntityType.MARKER.clientTrackingRange()` is 0, which is why vanilla's
/// `getAddEntityPacket` throws — it is never called.
#[test]
fn marker_is_never_sent_to_clients() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 3);
    let before = c.entities.len();
    // Exactly ON the player: even a `<=`-based pairing rule would match at
    // distance 0, so this exercises the "tracking range 0 = never sent"
    // rule rather than a distance gate.
    let eid = summon(&mut srv, "marker", 0.5, 201.0, 0.5);
    let e = srv.server.entity_of(eid).expect("marker");
    assert_eq!(e.kind, EntityKind::Marker);
    assert_eq!(e.kind.dims(), (0.0, 0.0), "`EntityType.MARKER.sized(0, 0)`");
    let ticks_at_spawn = e.tick_count();
    srv.tick_n(6);
    // Empty `tick`: the counter never advances (no baseTick either).
    assert_eq!(
        srv.server.entity_of(eid).map(|e| e.tick_count()),
        Some(ticks_at_spawn),
        "`Marker.tick` is empty"
    );
    assert!(srv.server.entity_of(eid).is_some(), "the marker stays alive");
    assert_eq!(
        c.entities.len(),
        before,
        "the client never receives the marker"
    );
    let marker_type = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:marker")
        .expect("marker registered") as i32;
    assert!(
        !c.entities.values().any(|e| e.entity_type == marker_type),
        "no tracked entity carries the marker's type id"
    );
    assert_eq!(
        beichen_server::gameplay::entities::tracking_range_for_knobs(
            &srv.server.core.knobs,
            "minecraft:marker"
        ),
        0.0,
        "the entity table's tracking range 0 survives the Spigot knob scaling"
    );
}

/// The spawner pops its item exactly when its own counter reaches
/// `spawn_item_after_ticks`, then discards itself.
#[test]
fn ominous_spawner_drops_its_item_on_its_own_counter() {
    let (mut srv, _c) = boot();
    let out = srv.cmd(
        "summon minecraft:ominous_item_spawner 2.5 202 2.5 \
         {item:{id:\"minecraft:diamond\",count:1},spawn_item_after_ticks:8L}",
    );
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::OminousItemSpawner { .. }))
        .map(|e| e.eid)
        .expect("spawner");
    let (item, after, ticks) = spawner_state(&srv, eid).expect("spawner state");
    assert_eq!(item.as_deref(), Some("minecraft:diamond"));
    assert_eq!(after, 8, "the NBT counter is honoured");
    assert_eq!(ticks, 0, "a fresh spawner starts at 0");

    // One tick short of the deadline: still alive, item still queued, and
    // the counter is the entity's own.
    srv.tick_n(after as u32 - 1);
    let (item, _, ticks) = spawner_state(&srv, eid).expect("spawner still there");
    assert_eq!(ticks, after - 1, "the counter is the entity's own tickCount");
    assert_eq!(item.as_deref(), Some("minecraft:diamond"), "not fired yet");

    // The deadline tick pops the item and discards the spawner.
    srv.tick_n(2);
    assert!(
        spawner_state(&srv, eid).is_none(),
        "the spawner discards itself after the spawn"
    );
    let dropped = dropped_items(&srv);
    assert!(
        dropped.iter().any(|n| n == "minecraft:diamond"),
        "the diamond dropped: {dropped:?}"
    );
}

/// A `ProjectileItem` stack becomes its projectile, shot DOWN, with the
/// item's dispense power (`ProjectileItem.DispenseConfig` default 1.1).
#[test]
fn ominous_spawner_throws_a_projectile_item() {
    let (mut srv, _c) = boot();
    srv.cmd(
        "summon minecraft:ominous_item_spawner 3.5 203 3.5 \
         {item:{id:\"minecraft:arrow\",count:1},spawn_item_after_ticks:4L}",
    );
    srv.tick_n(6);
    let arrows: Vec<(i32, Vec3, Vec3)> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::Arrow { .. }))
        .map(|e| (e.eid, e.pos, e.vel))
        .collect();
    assert_eq!(arrows.len(), 1, "one arrow: {arrows:?}");
    let (_, pos, vel) = arrows[0];
    assert!(
        vel.y < -0.5,
        "`Direction.DOWN` with power 1.1: vy={} (the arrow is shot down)",
        vel.y
    );
    assert!(pos.y < 203.0, "the arrow left the spawner downward: {pos:?}");
}

/// `create`'s delay window is 60..=120 (`random.nextIntBetweenInclusive(60,
/// 120)`), and each spawner carries exactly one queued stack.
#[test]
fn ominous_spawner_create_delay_is_within_vanilla_bounds() {
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    for _ in 0..24 {
        let item = mc_protocol::item::ItemStack {
            item: mc_data::item::Item::from_name("minecraft:rotten_flesh").unwrap(),
            count: 1,
            patch: Default::default(),
        };
        beichen_server::gameplay::ominous::create(
            &mut srv.server,
            level,
            Vec3::new(0.5, 210.0, 0.5),
            item,
        );
    }
    let delays: Vec<i64> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::OminousItemSpawner { spawn_item_after_ticks, .. } => {
                Some(*spawn_item_after_ticks)
            }
            _ => None,
        })
        .collect();
    assert_eq!(delays.len(), 24);
    for d in &delays {
        assert!((60..=120).contains(d), "delay {d} outside 60..=120");
    }
}
