//! An obstructed spawner attempt must not exist at all: `BaseSpawner.serverTick` and
//! `TrialSpawner.spawnMob` run `Mob.checkSpawnObstruction` BEFORE
//! `tryAddFreshEntityWithPassengers` (`BaseSpawner`;
//! `TrialSpawner` precedes the
//! add), so an attempt whose spawn box is submerged is refused before the add: no
//! entity, no entity id, no `AddEntity` packet and no `CreatureSpawn` event. The trial spawner
//! used to add the mob and remove it after the check, which the plugin seam and the tracker had
//! already observed.
//!
//! Water is the fixture: `Level.noCollision` ignores fluids, so a submerged candidate passes
//! the spawn-position gate and only `containsAnyLiquid` (`Mob.checkSpawnObstruction`,
//! `Mob`) refuses it — the obstruction stage is the one under test. Each test has
//! a dry control that proves the same fixture spawns, so a silently broken spawner cannot make
//! the negative test pass.

use std::sync::{Arc, Mutex};

use beichen_server::gameplay::{EventKind, EventMask, GameMode};
use beichen_server::server::Server;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::trial_spawner::{ConfigRef, TrialSpawnerState};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;

const SPAWNER: BlockPos = BlockPos::new(0, 201, 0);
const CENTER: Vec3 = Vec3::new(0.5, 201.0, 0.5);

type SpawnLog = Arc<Mutex<Vec<(String, String, Vec3)>>>;

/// Every `CreatureSpawn` the server fires, as `(mob, reason, position)`.
struct SpawnRecorder(SpawnLog);

impl GameMode for SpawnRecorder {
    fn listens(&self) -> EventMask {
        EventMask::EMPTY.with(EventKind::CreatureSpawn)
    }

    fn on_creature_spawn(
        &mut self,
        _server: &mut Server,
        _level: beichen_server::level::LevelId,
        mob: &str,
        pos: Vec3,
        reason: &str,
    ) -> bool {
        self.0
            .lock()
            .expect("spawn log")
            .push((mob.to_string(), reason.to_string(), pos));
        true
    }
}

fn boot() -> (TestServer, FakeClient, SpawnLog) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("time set 18000");
    let log: SpawnLog = Arc::new(Mutex::new(Vec::new()));
    srv.server.set_game(Box::new(SpawnRecorder(log.clone())));
    let mut c = FakeClient::connect(&mut srv, "ObstructBot");
    // A dry perch above the flood: both spawner families want a non-spectator, alive player in
    // range (`BaseSpawner.isNearPlayer`, `BaseSpawner`; the trial spawner's
    // `PlayerDetector.NO_CREATIVE_PLAYERS`), and a player swimming would drown mid-test.
    srv.cmd("setblock 2 203 0 minecraft:stone");
    srv.tp("ObstructBot", 2.5, 204.0, 0.5);
    srv.player_mut("ObstructBot").gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    (srv, c, log)
}

/// Water over both candidate layers (`pos.y + nextInt(3) - 1` of a spawner at y=201):
/// `noCollision` passes over water, `containsAnyLiquid` refuses it.
fn flood(srv: &mut TestServer) {
    srv.cmd("fill -6 201 -6 6 202 6 minecraft:water");
}

/// A spawner retargeted to `mob` with a one-tick delay (`SpawnEggItem.useOn` →
/// `BaseSpawner.setEntityId`, then a near-zero cycle).
fn armed_mob_spawner(srv: &mut TestServer, mob: &str) {
    let world = &mut srv.server.overworld_mut().world;
    world.set_block(SPAWNER, mc_data::block::Block::from_name("minecraft:spawner").unwrap().default_state());
    world.ensure_spawner(SPAWNER);
    let mut random = srv.server.overworld().world_ticks.random;
    let spawner = srv
        .server
        .overworld_mut()
        .world
        .spawner_mut(SPAWNER)
        .expect("spawner registered on the block write");
    spawner.set_entity_id(mob, &mut random);
    spawner.spawn_delay = 1;
    srv.server.overworld_mut().world_ticks.random = random;
}

/// A trial spawner with the melee zombie config (`/setblock` + the BE's `normal_config`, the
/// shape worldgen templates carry).
fn armed_trial_spawner(srv: &mut TestServer) {
    let out = srv.cmd("setblock 0 201 0 minecraft:trial_spawner");
    assert!(!out.contains("rror"), "setblock trial spawner: {out}");
    let world = &mut srv.server.overworld_mut().world;
    world.ensure_trial_spawner(SPAWNER);
    let ts = world.trial_spawner_mut(SPAWNER).expect("registered");
    ts.normal_config = ConfigRef::Table("minecraft:trial_chamber/melee/zombie/normal".into());
    ts.data.next_spawn_data = None;
}

/// Live `name` mobs within 12 blocks of the spawner (the world copy spawns its own
/// population elsewhere; a far mob must not count).
fn near_mobs(srv: &TestServer, name: &str) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| {
            !e.removed
                && e.kind.type_name() == name
                && (e.pos.x - CENTER.x).abs() < 12.0
                && (e.pos.z - CENTER.z).abs() < 12.0
        })
        .count()
}

/// `CreatureSpawn` events for `name` within 12 blocks of the spawner, with the
/// `EntitySpawnReason` the seam was handed (`"spawner"` / `"trial_spawner"`) — a natural
/// spawn at night must not satisfy a spawner assertion.
fn spawn_events(log: &SpawnLog, name: &str, reason: &str) -> usize {
    log.lock()
        .expect("spawn log")
        .iter()
        .filter(|(mob, why, pos)| {
            mob == name
                && why == reason
                && (pos.x - CENTER.x).abs() < 12.0
                && (pos.z - CENTER.z).abs() < 12.0
        })
        .count()
}

/// `AddEntity` packets for `name` within 12 blocks of the spawner.
fn add_entity_packets(c: &FakeClient, name: &str) -> usize {
    let type_id = mc_data::registry::protocol_id("minecraft:entity_type", name).expect(name) as i32;
    c.all::<wp::AddEntity>()
        .into_iter()
        .filter(|p| {
            p.entity_type == type_id
                && (p.x - CENTER.x).abs() < 12.0
                && (p.z - CENTER.z).abs() < 12.0
        })
        .count()
}

fn trial_state(srv: &TestServer) -> TrialSpawnerState {
    let st = srv.server.overworld().world.block_state(SPAWNER);
    beichen_world::blocks::prop(st, "trial_spawner_state")
        .and_then(TrialSpawnerState::from_name)
        .expect("trial_spawner_state property")
}

#[test]
fn a_dry_mob_spawner_spawns_its_mob() {
    let (mut srv, mut c, log) = boot();
    armed_mob_spawner(&mut srv, "minecraft:villager");
    let mut spawned = 0;
    for _ in 0..200 {
        srv.tick();
        spawned = near_mobs(&srv, "minecraft:villager");
        if spawned > 0 {
            break;
        }
    }
    // Pump the socket: `all::<T>()` reads the journal that `sync` fills.
    c.sync(&mut srv, 2);
    assert!(
        spawned > 0,
        "the dry control spawner must spawn a villager\n{}",
        srv.mob_census(CENTER, 16.0)
    );
    // The control also proves the event and packet probes see a real spawn.
    assert!(
        spawn_events(&log, "minecraft:villager", "spawner") > 0,
        "the seam must fire for a real spawn"
    );
    assert!(add_entity_packets(&c, "minecraft:villager") > 0, "the client must be told");
}

#[test]
fn a_flooded_mob_spawner_spawns_nothing_and_fires_no_event() {
    let (mut srv, mut c, log) = boot();
    flood(&mut srv);
    armed_mob_spawner(&mut srv, "minecraft:villager");
    for _ in 0..400 {
        srv.tick();
    }
    c.sync(&mut srv, 2);
    assert_eq!(
        near_mobs(&srv, "minecraft:villager"),
        0,
        "an obstructed attempt must not leave an entity\n{}",
        srv.mob_census(CENTER, 16.0)
    );
    assert_eq!(
        spawn_events(&log, "minecraft:villager", "spawner"),
        0,
        "an obstructed attempt must not fire CreatureSpawn"
    );
    assert_eq!(
        add_entity_packets(&c, "minecraft:villager"),
        0,
        "an obstructed attempt must not send AddEntity"
    );
}

#[test]
fn a_dry_trial_spawner_spawns_its_mob() {
    let (mut srv, mut c, log) = boot();
    armed_trial_spawner(&mut srv);
    let mut spawned = 0;
    for _ in 0..400 {
        srv.tick();
        spawned = near_mobs(&srv, "minecraft:zombie");
        if spawned > 0 {
            break;
        }
    }
    c.sync(&mut srv, 2);
    assert!(
        spawned > 0,
        "the dry trial-spawner control must spawn a zombie (state {:?})\n{}",
        trial_state(&srv),
        srv.mob_census(CENTER, 16.0)
    );
    assert!(
        spawn_events(&log, "minecraft:zombie", "trial_spawner") > 0,
        "the seam must fire for a real spawn"
    );
    assert!(add_entity_packets(&c, "minecraft:zombie") > 0, "the client must be told");
}

#[test]
fn a_flooded_trial_spawner_spawns_nothing_and_fires_no_event() {
    let (mut srv, mut c, log) = boot();
    flood(&mut srv);
    armed_trial_spawner(&mut srv);
    // The world's own natural spawns run in the same window and send their own AddEntity packets
    // (a zombie that spawns and dies inside the window leaves no live entity for `near_mobs`), so the
    // packet probe starts from an empty journal: only packets from this window count.
    c.clear_journal();
    // Daylight: hostile natural spawns in the window are the usual source of a stray AddEntity.
    srv.cmd("time set 6000");
    // The state machine must reach ACTIVE (players detected), otherwise the negative test
    // would pass because the spawner never tried at all.
    for _ in 0..400 {
        srv.tick();
        if trial_state(&srv) == TrialSpawnerState::Active {
            break;
        }
    }
    assert_eq!(
        trial_state(&srv),
        TrialSpawnerState::Active,
        "the flooded trial spawner must reach ACTIVE and attempt"
    );
    for _ in 0..200 {
        srv.tick();
    }
    c.sync(&mut srv, 2);
    assert_eq!(
        near_mobs(&srv, "minecraft:zombie"),
        0,
        "an obstructed trial-spawner attempt must not leave an entity\n{}",
        srv.mob_census(CENTER, 16.0)
    );
    assert_eq!(
        spawn_events(&log, "minecraft:zombie", "trial_spawner"),
        0,
        "an obstructed trial-spawner attempt must not fire CreatureSpawn"
    );
    assert_eq!(
        add_entity_packets(&c, "minecraft:zombie"),
        0,
        "an obstructed trial-spawner attempt must not send AddEntity"
    );
}

/// A villager spawner whose `SpawnData` carries the fixed `uuid`, with a 200-tick cycle (`min = max`, so `delay` always
/// writes 200) and one tick left before its first attempt.
fn armed_fixed_uuid_spawner(srv: &mut TestServer, uuid: uuid::Uuid) {
    armed_mob_spawner(srv, "minecraft:villager");
    let mut data = mc_nbt::Compound::new();
    data.put_str("UUID", uuid.to_string());
    let mut random = srv.server.overworld().world_ticks.random;
    let spawner = srv.server.overworld_mut().world.spawner_mut(SPAWNER).expect("spawner");
    spawner.set_entity_data("minecraft:villager", &data, &mut random);
    spawner.min_spawn_delay = 200;
    spawner.max_spawn_delay = 200;
    spawner.spawn_delay = 1;
    srv.server.overworld_mut().world_ticks.random = random;
}

fn spawner_delay(srv: &mut TestServer) -> i16 {
    srv.server.overworld_mut().world.spawner_mut(SPAWNER).expect("spawner").spawn_delay
}

/// Ticks until the spawner has run its attempt cycle (its `delay` rewrote `spawn_delay` to 200), at most 40 ticks.
fn tick_until_the_cycle_ends(srv: &mut TestServer) {
    for _ in 0..40 {
        srv.tick();
        if spawner_delay(srv) > 100 {
            return;
        }
    }
    panic!("the spawner never ended its cycle with a `delay`: spawn_delay = {}", spawner_delay(srv));
}

/// Tracker entries with no store entry (they would sit in the per-tick tracker loops for ever).
fn phantom_tracker_entries(srv: &TestServer) -> Vec<i32> {
    srv.server
        .players.tracker
        .tracked
        .keys()
        .copied()
        .filter(|&eid| srv.server.entity_of(eid).is_none() && !srv.server.players.players.contains_key(&eid))
        .collect()
}

fn live_with_uuid(srv: &TestServer, uuid: uuid::Uuid) -> usize {
    srv.server.overworld().entities.iter().filter(|e| !e.removed && e.uuid == uuid).count()
}

/// `BaseSpawner.serverTick` ends a failed `tryAddFreshEntityWithPassengers` with `delay` + return
/// (`BaseSpawner`), and the add fails for a UUID the level already knows
/// (`PersistentEntitySectionManager.addEntityUuid`). A `SpawnData` with a fixed `UUID` therefore spawns once;
/// the next attempt of the cycle is a refused add, which must leave no mob, no `CreatureSpawn` event, no entity id spent
/// and, above all, no tracker entry without a store entry. The cycle then ends in `delay`: the spawner sits at its
/// 200-tick delay and makes no further attempt while it counts down.
#[test]
fn a_spawner_with_a_fixed_uuid_spawns_once_and_leaves_no_phantom_tracker_entry() {
    let (mut srv, mut c, log) = boot();
    let uuid = uuid::Uuid::from_u128(0x0d15_ea5e_0000_0000_0000_0000_0000_0060);
    armed_fixed_uuid_spawner(&mut srv, uuid);
    tick_until_the_cycle_ends(&mut srv);
    assert_eq!(spawner_delay(&mut srv), 200, "`delay` wrote the full cycle");
    c.sync(&mut srv, 2);
    assert_eq!(live_with_uuid(&srv, uuid), 1, "the fixed-UUID spawner added its mob exactly once\n{}", srv.mob_census(CENTER, 16.0));
    let phantoms = phantom_tracker_entries(&srv);
    assert!(phantoms.is_empty(), "tracker entries with no store entry: {phantoms:?}");
    assert_eq!(spawn_events(&log, "minecraft:villager", "spawner"), 1, "a refused add fires no `CreatureSpawn` event");
    let before = spawner_delay(&mut srv);
    for _ in 0..20 {
        srv.tick();
    }
    assert_eq!(spawner_delay(&mut srv), before - 20, "the delay counts down: no attempt ran in those ticks");
    assert_eq!(spawn_events(&log, "minecraft:villager", "spawner"), 1, "no further attempt reached the seam");
}

/// The first attempt of the cycle is the refused one (the level already holds the UUID): `delay` + return still ends
/// the cycle at once (`BaseSpawner`). A `continue` there would leave `spawn_delay` at 0 and retry on the
/// very next tick; here the spawner sits at 200 and counts down from the tick after.
#[test]
fn a_spawner_whose_first_add_is_refused_delays_and_stops() {
    let (mut srv, mut c, log) = boot();
    let existing = srv.summon_eid("minecraft:villager", 8.5, 201.0, 0.5, "{UUID:\"0d15ea5e-0000-0000-0000-000000000061\"}");
    let uuid = srv.server.entity_of(existing).expect("the resident villager").uuid;
    assert_eq!(uuid, uuid::Uuid::from_u128(0x0d15_ea5e_0000_0000_0000_0000_0000_0061), "control: the fixture kept its UUID");
    armed_fixed_uuid_spawner(&mut srv, uuid);
    tick_until_the_cycle_ends(&mut srv);
    assert_eq!(spawner_delay(&mut srv), 200, "the refused add ran `delay`, so the spawner does not retry next tick");
    c.sync(&mut srv, 2);
    assert_eq!(live_with_uuid(&srv, uuid), 1, "the resident villager is the only copy");
    assert_eq!(spawn_events(&log, "minecraft:villager", "spawner"), 0, "the refused add fires no `CreatureSpawn` event");
    let phantoms = phantom_tracker_entries(&srv);
    assert!(phantoms.is_empty(), "tracker entries with no store entry: {phantoms:?}");
    let before = spawner_delay(&mut srv);
    srv.tick();
    assert_eq!(spawner_delay(&mut srv), before - 1, "the next tick only counts the delay down");
}
