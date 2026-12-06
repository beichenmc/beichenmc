//! `EyeOfEnder` (`EyeOfEnder`) — the throw, the steered flight and the
//! death (drop vs poof) — plus `EnderEyeItem.use`'s stronghold locate
//! (`ChunkGenerator.findNearestMapStructure` → `maps::locate::find_nearest_map_structure`).
//!
//! Vanilla anchors:
//! - `EnderEyeItem.use` (`EnderEyeItem`).
//! - `EyeOfEnder.signalTo`, `tick`,
//!   `updateDeltaMovement`.
//! - `ChunkGenerator.findNearestMapStructure` over the stronghold's
//!   concentric-ring positions.
//!
//! Life and flight assertions read the entity's own `life`/`tick_count`,
//! never a wall-tick offset from the summon command.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::maps::locate;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::item::ItemStack;

const N: &str = "EyeBot";
/// `StructureTags.EYE_OF_ENDER_LOCATED` (`EnderEyeItem.use`, `EnderEyeItem`).
const EYE_TAG: &str = "#minecraft:eye_of_ender_located";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// `vanilla-generate` (seed 20260930): the stronghold locate needs the generator's structure
/// starts; the default profile has no generator, so the locate is `None` there.
fn boot_generated() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla-generate").expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn eye_item() -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name("minecraft:ender_eye").unwrap(),
        count: 1,
        patch: Default::default(),
    }
}

fn spawn_eye(srv: &mut TestServer, pos: Vec3, survive: bool) -> i32 {
    let level = srv.server.overworld().id;
    beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        level,
        EntData::EyeOfEnder {
            item: Some(eye_item()),
            life: 0,
            target: None,
            survive_after_death: survive,
        },
        pos,
        Vec3::default(),
        0.0,
        0.0,
        None,
    )
}

fn eye_state(srv: &TestServer, eid: i32) -> Option<(Option<Vec3>, i32)> {
    let e = srv.server.entity_of(eid)?;
    match &e.data {
        EntData::EyeOfEnder { target, life, .. } => Some((*target, *life)),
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

/// `signalTo`: a target more than 12 blocks away becomes
/// `position + 12 horizontal + 8 up`; the life resets to 0.
#[test]
fn eye_signal_to_shortens_a_distant_target() {
    let (mut srv, _c) = boot();
    let eid = spawn_eye(&mut srv, Vec3::new(0.5, 205.0, 0.5), true);
    let far = Vec3::new(100.5, 60.0, 0.5);
    beichen_server::gameplay::eye_of_ender::signal_to(&mut srv.server, eid, far);
    let (target, life) = eye_state(&srv, eid).expect("eye");
    let target = target.expect("signal target");
    // 100 blocks east → 12 east, 8 up from the eye's own position.
    assert!((target.x - 12.5).abs() < 1e-9, "x={}", target.x);
    assert!((target.y - 213.0).abs() < 1e-9, "y={}", target.y);
    assert!((target.z - 0.5).abs() < 1e-9);
    assert_eq!(life, 0, "signalTo resets the life counter");
}

/// A target within 12 blocks is used as-is.
#[test]
fn eye_signal_to_keeps_a_near_target() {
    let (mut srv, _c) = boot();
    let eid = spawn_eye(&mut srv, Vec3::new(0.5, 205.0, 0.5), true);
    let near = Vec3::new(5.5, 205.0, 0.5);
    beichen_server::gameplay::eye_of_ender::signal_to(&mut srv.server, eid, near);
    let (target, _) = eye_state(&srv, eid).expect("eye");
    assert_eq!(target, Some(near));
}

/// The eye flies toward the target and, at `life > 80`, drops its item
/// back (`surviveAfterDeath`). Timing is the entity's own `life`.
#[test]
fn eye_dies_after_eighty_ticks_and_drops_its_item() {
    let (mut srv, _c) = boot();
    let eid = spawn_eye(&mut srv, Vec3::new(0.5, 205.0, 0.5), true);
    let target = Vec3::new(20.5, 205.0, 0.5);
    beichen_server::gameplay::eye_of_ender::signal_to(&mut srv.server, eid, target);
    // `signalTo` re-rolls `surviveAfterDeath` (`random.nextInt(5) > 0`); pin
    // the surviving branch so this test deterministically exercises the drop
    // path (`eye_poofs_when_it_does_not_survive` pins the other branch). The
    // roll itself is now drawn from a per-eye stream, but it is still 1-in-5
    // either way — pinning keeps the drop assertion load-independent.
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::EyeOfEnder { survive_after_death, .. } = &mut e.data {
            *survive_after_death = true;
        }
    }
    let start = srv
        .server
        .entity_of(eid)
        .map(|e| e.tick_count() as i32)
        .unwrap_or(0);
    // One tick short of the cap: still flying, still short of the target.
    let mut ticks = 0;
    while ticks < 80 {
        srv.tick_n(1);
        if srv.server.entity_of(eid).is_none() {
            break;
        }
        ticks = srv.server.entity_of(eid).map(|e| e.tick_count() as i32).unwrap_or(0) - start;
    }
    let (life, pos) = {
        let e = srv.server.entity_of(eid).expect("eye before the cap");
        match &e.data {
            EntData::EyeOfEnder { life, .. } => (*life, e.pos),
            _ => panic!("not an eye"),
        }
    };
    assert!(life <= 81, "life {life} at the cap");
    assert!(pos.x > 0.5, "the eye moved toward the target: {pos:?}");
    // The death tick: `life > 80` discards and drops the eye.
    srv.tick_n(3);
    assert!(srv.server.entity_of(eid).is_none(), "the eye discarded");
    assert!(
        dropped_items(&srv).iter().any(|n| n == "minecraft:ender_eye"),
        "the eye dropped back: {:?}",
        dropped_items(&srv)
    );
}

/// `surviveAfterDeath = false` pops instead of dropping (`levelEvent
/// 2003`), so no item appears.
#[test]
fn eye_poofs_when_it_does_not_survive() {
    let (mut srv, _c) = boot();
    let eid = spawn_eye(&mut srv, Vec3::new(0.5, 205.0, 0.5), false);
    let target = Vec3::new(6.5, 205.0, 0.5);
    beichen_server::gameplay::eye_of_ender::signal_to(&mut srv.server, eid, target);
    // Force the non-surviving branch (the roll at signalTo is random).
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::EyeOfEnder { survive_after_death, .. } = &mut e.data {
            *survive_after_death = false;
        }
    }
    srv.tick_until("eye died", 90, |s| s.entity_of(eid).is_none());
    assert!(
        !dropped_items(&srv).iter().any(|n| n == "minecraft:ender_eye"),
        "the eye popped instead of dropping: {:?}",
        dropped_items(&srv)
    );
}

/// `EnderEyeItem.use`: with a stronghold inside the 100-chunk search radius the eye is thrown
/// (and one item consumed); without one the click is CONSUME and the eye stays in hand.
#[test]
fn eye_throw_follows_the_stronghold_locate() {
    let (mut srv, mut c) = boot_generated();
    c.sync(&mut srv, 3);
    srv.give(N, "ender_eye", 2);
    c.hold(&mut srv, "ender_eye");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "ender_eye");
    let expect_locate = {
        let p = srv.server.players.players.values().next().unwrap();
        let origin = BlockPos::new(p.pos.x.floor() as i32, p.pos.y.floor() as i32, p.pos.z.floor() as i32);
        let generator = srv.server.worlds.levels[srv.server.overworld().id.0 as usize]
            .world
            .generator
            .as_ref()
            .expect("generator");
        locate::find_nearest_map_structure(generator, &|_: ChunkPos, _: &str| false, origin, EYE_TAG, 100, false)
            .is_some()
    };
    c.use_item(&mut srv, 0);
    srv.tick_n(3);
    let eyes = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::EyeOfEnder { .. }))
        .count();
    if expect_locate {
        assert_eq!(eyes, 1, "a stronghold is inside the radius: the eye flies");
        assert_eq!(srv.count_item(N, "ender_eye"), before - 1, "one eye consumed");
    } else {
        assert_eq!(eyes, 0, "no stronghold in range: CONSUME, nothing thrown");
        assert_eq!(srv.count_item(N, "ender_eye"), before, "CONSUME keeps the eye in hand");
    }
}

/// The eye's locate is `ChunkGenerator.findNearestMapStructure` over the stronghold's ring
/// positions (`getNearestGeneratedStructure`, `ChunkGenerator`): the answer is a
/// ring chunk that starts a stronghold, and no ring chunk nearer to the origin starts one.
#[test]
fn stronghold_locate_returns_the_nearest_started_ring() {
    let srv = TestServer::with_profile("vanilla-generate").expect("boot");
    let level = srv.server.overworld().id;
    let origin = BlockPos::new(0, 64, 0);
    let generator = srv.server.worlds.levels[level.0 as usize].world.generator.as_ref().expect("generator");
    let state = generator.structure_state().expect("structure state");
    let rings = state.ring_positions_for("minecraft:strongholds").expect("stronghold rings");
    let found =
        locate::find_nearest_map_structure(generator, &|_: ChunkPos, _: &str| false, origin, EYE_TAG, 100, false)
            .expect("a stronghold within the search");
    let (pos, name) = (found.pos, found.structure);
    assert_eq!(name, "minecraft:stronghold");
    let chunk = ChunkPos { x: pos.x >> 4, z: pos.z >> 4 };
    assert!(generator.started_structures(chunk).contains(&name), "the located chunk {chunk:?} starts a stronghold");
    // The ring distance is measured to `(chunk * 16 + 8, 32, chunk * 16 + 8)` (`ChunkGenerator`).
    let ring_dist = |c: ChunkPos| {
        let dx = (c.x * 16 + 8 - origin.x) as f64;
        let dy = (32 - origin.y) as f64;
        let dz = (c.z * 16 + 8 - origin.z) as f64;
        dx * dx + dy * dy + dz * dz
    };
    let found = ring_dist(chunk);
    for ring in rings.iter().filter(|r| ring_dist(**r) < found) {
        assert!(
            !generator.started_structures(*ring).contains(&name),
            "the nearer ring {ring:?} starts no stronghold"
        );
    }
}
