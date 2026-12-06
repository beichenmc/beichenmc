//! The sculk slice's world-state items: warden persistence, the dig-cooldown
//! tick arm, the warden's dig dimensions, sculk block XP, and the generic
//! mob ambient-sound roll.
//!
//! Vanilla anchors:
//!   - `Warden.removeWhenFarAway` (`Warden`) = false;
//!   - `Warden.tick` (`Warden`): with `isPersistenceRequired()`
//!     or `requiresCustomPersistence()` (`Mob`) the dig cooldown
//!     is re-armed every tick;
//!   - `Warden.getDefaultDimensions` (`Warden`): a digging or
//!     emerging warden is `fixed(width, 1.0F)`;
//!   - `SculkBlock`'s `ConstantInt.of(1)` (`SculkBlock`) and the
//!     sensor/catalyst/shrieker `ConstantInt.of(5)`
//!     (`SculkSensorBlock`, `SculkCatalystBlock`,
//!     `SculkShriekerBlock`);
//!   - `Mob.baseTick`'s ambient roll (`Mob`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::ambient;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::state::ChunkStatus;
use beichen_world::update::flags;
use mc_data::block::Block;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_world::chunk::{Chunk, HeightRange};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "ScBot";
/// Scoreboard tag on the summoned zombie of the ambient-roll tests, so they
/// measure that entity and not a stored one of the same type.
const AMBIENT_TAG: &str = "ambient_roll";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// `Level.tickBlockEntities` skips dormant tickers in its stable registration list (`Level`).
/// Sensors, shriekers and catalysts must all retain that order across a dormant/active cycle.
#[test]
fn dormant_and_active_sculk_tickers_keep_their_registration_order() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let cold = ChunkPos::new(1, 0);
    let cold_positions = [BlockPos::new(16, 201, 0), BlockPos::new(17, 201, 0), BlockPos::new(18, 201, 0)];
    let active_positions = [BlockPos::new(0, 201, 0), BlockPos::new(1, 201, 0), BlockPos::new(2, 201, 0)];
    let names = ["minecraft:sculk_sensor", "minecraft:sculk_shrieker", "minecraft:sculk_catalyst"];
    let mut chunk = Chunk::new(cold, HeightRange::OVERWORLD);
    for (&pos, &name) in cold_positions.iter().zip(&names) {
        let state = Block::from_name(name).expect(name).default_state();
        chunk.set_block(pos, state);
        chunk.ensure_block_entity(pos, state);
    }
    let simulation_distance = srv.server.core.config.simulation_distance;
    let world = &mut srv.server.overworld_mut().world;
    world.insert_offline_chunk(chunk);
    world.chunk_mut(cold).expect("cold chunk").status = ChunkStatus::Decorated;
    world.ensure_sculk_sensor(cold_positions[0], false);
    world.ensure_sculk_shrieker(cold_positions[1]);
    world.ensure_sculk_catalyst(cold_positions[2]);
    for (&pos, &name) in active_positions.iter().zip(&names) {
        world.set_block(pos, Block::from_name(name).expect(name).default_state());
    }
    world.force_loaded.insert(ChunkPos::new(0, 0));
    world.chunk_mut(ChunkPos::new(0, 0)).expect("active chunk").status = ChunkStatus::Full;
    world.refresh_tickets(std::iter::empty(), simulation_distance);
    assert!(world.should_tick_block_entity_at(active_positions[0]), "the active sensor is eligible");
    let before = (
        world.sculk_sensors.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
        world.sculk_shriekers.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
        world.sculk_catalysts.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
    );

    beichen_server::gameplay::sculk_sensor::tick(&mut srv.server);
    let world = &srv.server.overworld().world;
    assert_eq!(world.sculk_sensors.iter().map(|(p, _)| *p).collect::<Vec<_>>(), before.0, "sensor order");
    assert_eq!(world.sculk_shriekers.iter().map(|(p, _)| *p).collect::<Vec<_>>(), before.1, "shrieker order");
    assert_eq!(world.sculk_catalysts.iter().map(|(p, _)| *p).collect::<Vec<_>>(), before.2, "catalyst order");

    srv.server.overworld_mut().world.chunk_mut(cold).expect("cold chunk").status = ChunkStatus::Full;
    srv.server.overworld_mut().world.force_loaded.insert(cold);
    srv.tick_n(2);
    beichen_server::gameplay::sculk_sensor::tick(&mut srv.server);
    let world = &srv.server.overworld().world;
    assert_eq!(world.sculk_sensors.iter().map(|(p, _)| *p).collect::<Vec<_>>(), before.0, "sensor order after reactivation");
    assert_eq!(world.sculk_shriekers.iter().map(|(p, _)| *p).collect::<Vec<_>>(), before.1, "shrieker order after reactivation");
    assert_eq!(world.sculk_catalysts.iter().map(|(p, _)| *p).collect::<Vec<_>>(), before.2, "catalyst order after reactivation");
}

/// `Warden.removeWhenFarAway` (`Warden`) is false: however far
/// away the nearest player is, the warden is kept.
#[test]
fn a_warden_never_despawns_on_distance() {
    let (mut srv, _c) = boot();
    // The plain form is deliberate: `Warden.finalizeSpawn` arms `DIG_COOLDOWN`
    // (`Warden`), which these tests read. `summon_eid` returns the
    // new entity's id, so a stored warden can never be measured instead.
    let eid = srv.summon_eid("minecraft:warden", 0.5, 201.0, 0.5, "");
    srv.tick_n(2);
    let mob = match &srv.server.entity_of(eid).expect("warden").data {
        EntData::Mob(m) => m,
        _ => panic!("not a mob"),
    };
    // The far-away distances that despawn a normal monster.
    assert!(
        !mob.remove_when_far_away(200, 1_000_000.0, false),
        "a warden is never removed for distance"
    );
    // And a live tick keeps it: no `checkDespawn` removal after the
    // despawn window.
    for _ in 0..5 {
        srv.tick();
    }
    assert!(
        srv.server.entity_of(eid).is_some(),
        "the warden survives its ticks"
    );
}

/// `Warden.tick` (`Warden`): a warden with `PersistenceRequired`
/// re-arms the 1200-tick `DIG_COOLDOWN` memory every tick, so its remaining
/// cooldown stays at the full value rather than counting down.
#[test]
fn a_persistent_warden_keeps_its_dig_cooldown_armed() {
    let (mut srv, _c) = boot();
    let eid = srv.summon_eid("minecraft:warden", 0.5, 201.0, 0.5, "{PersistenceRequired:1b}");
    srv.tick_n(2);
    let persistent = match &srv.server.entity_of(eid).expect("warden").data {
        EntData::Mob(m) => m.persistence_required,
        _ => panic!("not a mob"),
    };
    assert!(persistent, "the summon set PersistenceRequired");

    // Run enough ticks that an unarmed cooldown would have decremented: the
    // memory's remaining time is rewritten to 1200 every tick.
    let mut seen = Vec::new();
    for _ in 0..6 {
        srv.tick();
        let remaining = dig_cooldown(&srv, eid);
        seen.push(remaining);
    }
    assert!(
        seen.iter().all(|r| *r >= 1195),
        "the dig cooldown is re-armed each tick (remaining = {seen:?})"
    );
}

/// A non-persistent warden does not take the arm: its cooldown counts down.
#[test]
fn a_plain_warden_lets_its_dig_cooldown_run() {
    let (mut srv, _c) = boot();
    // The plain form is deliberate: `Warden.finalizeSpawn` arms `DIG_COOLDOWN`
    // (`Warden`), which these tests read. `summon_eid` returns the
    // new entity's id, so a stored warden can never be measured instead.
    let eid = srv.summon_eid("minecraft:warden", 0.5, 201.0, 0.5, "");
    srv.tick_n(2);
    // `/summon` runs finalizeSpawn's COMMAND arm, which arms it once
    // (`Warden`); from there it just decays.
    let first = dig_cooldown(&srv, eid);
    for _ in 0..5 {
        srv.tick();
    }
    let after = dig_cooldown(&srv, eid);
    assert!(
        after < first,
        "a non-persistent warden's cooldown runs down ({first} -> {after})"
    );
}

/// The `DIG_COOLDOWN` memory's remaining time, or 0 when absent.
fn dig_cooldown(srv: &TestServer, eid: i32) -> i64 {
    let Some(e) = srv.server.entity_of(eid) else { return 0 };
    let EntData::Mob(m) = &e.data else { return 0 };
    let Some(brain) = m.ai.brain.as_ref() else { return 0 };
    // `MemorySlot.ttl` is the remaining time; the module's remaining value is
    // whatever `set_with_expiry` armed (1200 for DIG_COOLDOWN,
    // `WardenAi`), rewritten every tick by the persistence arm.
    brain
        .memories
        .get(&mc_ai::brain::MemoryModuleType::DigCooldown)
        .map(|slot| slot.ttl)
        .unwrap_or(0)
}

/// `Warden.getDefaultDimensions` (`Warden`): DIGGING/EMERGING
/// shrink the box to one block tall; every other pose keeps 0.9 x 2.9.
#[test]
fn a_digging_warden_is_one_block_tall() {
    let (mut srv, _c) = boot();
    // The plain form is deliberate: `Warden.finalizeSpawn` arms `DIG_COOLDOWN`
    // (`Warden`), which these tests read. `summon_eid` returns the
    // new entity's id, so a stored warden can never be measured instead.
    let eid = srv.summon_eid("minecraft:warden", 0.5, 201.0, 0.5, "");
    srv.tick_n(2);
    let dims = |srv: &TestServer| match &srv.server.entity_of(eid).expect("warden").data {
        EntData::Mob(m) => m.dims(),
        _ => panic!("not a mob"),
    };
    assert_eq!(dims(&srv), (0.9, 2.9), "standing warden");
    for (pose, want) in [
        (beichen_player::pose::DIGGING, (0.9, 1.0)),
        (beichen_player::pose::EMERGING, (0.9, 1.0)),
        (beichen_player::pose::ROARING, (0.9, 2.9)),
        (beichen_player::pose::STANDING, (0.9, 2.9)),
    ] {
        {
            let e = srv.server.entity_of_mut(eid).expect("warden");
            let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
            let MobVariant::Warden { pose: p, .. } = &mut m.variant else { panic!("not a warden") };
            *p = pose;
        }
        assert_eq!(dims(&srv), want, "pose {pose}");
    }
}

/// The sculk family's XP (`block_xp_range`): sculk 1, sensor/calibrated
/// sensor/catalyst/shrieker 5, and a broken sculk block awards that much
/// (`ExperienceOrb.award`: split into orbs, which the player may pick up).
#[test]
fn breaking_sculk_blocks_drops_their_experience() {
    // The table itself is crate-private; the observable path is the orb spawn.
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    for (block, want) in [
        ("minecraft:sculk", 1),
        ("minecraft:sculk_sensor", 5),
        ("minecraft:sculk_catalyst", 5),
        ("minecraft:sculk_shrieker", 5),
    ] {
        // Two blocks away so the pickaxe ray reaches it (the player stands at
        // (0.5, 201, 0.5)).
        let pos = BlockPos::new(2, 200, 0);
        srv.cmd(&format!("setblock 2 200 0 {block}"));
        // The previous block's orbs would otherwise be picked up during this one.
        srv.cmd("kill @e[type=minecraft:experience_orb]");
        srv.tick_n(2);
        let before: Vec<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
        let xp_before = srv.player(N).xp_total;
        srv.cmd(&format!("clear {N}"));
        srv.cmd(&format!("give {N} minecraft:diamond_pickaxe 1"));
        c.sync(&mut srv, 4);
        c.hold(&mut srv, "diamond_pickaxe");
        c.look_at(&mut srv, Vec3 { x: 2.5, y: 200.5, z: 0.5 });
        c.sync(&mut srv, 2);
        c.dig(&mut srv, pos, 1);
        srv.tick_n(6);
        assert_eq!(srv.block_name(pos), "minecraft:air", "{block} broke");
        // `ExperienceOrb.award` splits the amount into orbs (`getExperienceValue`: 5 is 3 + 1 + 1), and an
        // orb two blocks from the player can reach it and be picked up within these ticks
        // (`ExperienceOrb.playerTouch`), so the award is the new orbs' worth plus what the player gained.
        let in_orbs: i32 = srv
            .server
            .overworld()
            .entities
            .iter()
            .filter(|e| !before.contains(&e.eid) && !e.removed && e.kind.type_name() == "minecraft:experience_orb")
            .map(|e| match &e.data {
                EntData::Orb { value, count, .. } => *value * *count,
                _ => 0,
            })
            .sum();
        let picked = srv.player(N).xp_total - xp_before;
        assert_eq!(in_orbs + picked, want, "{block} XP (in orbs {in_orbs}, picked up {picked})");
    }
}

/// `Mob.baseTick`'s ambient roll (`Mob`): the counter advances
/// every tick and a firing roll resets it to `-interval` and plays the
/// type's ambient sound at `getVoicePitch()`.
#[test]
fn the_ambient_roll_fires_and_resets_the_counter() {
    let (mut srv, mut c) = boot();
    // Resolve the mob by its scoreboard tag, never by type. The `vanilla`
    // profile loads a stored region world, whose entity payloads land
    // asynchronously: a stored zombie 39 blocks out (chunk -3,0, ticket level
    // 32 with `simulation_distance` 2) is outside the entity-ticking range, so
    // a `find(type_name == zombie)` that grabs it measures a mob that never
    // ticks and the counter never advances.
    srv.summon_tagged("minecraft:zombie", 0.5, 201.0, 0.5, AMBIENT_TAG, "{}");
    srv.tick_n(2);
    let eid = srv.tag_eid(AMBIENT_TAG).expect("the summoned zombie");
    let counter = |srv: &TestServer| match &srv.server.entity_of(eid).expect("zombie").data {
        EntData::Mob(m) => m.ambient_sound_time,
        _ => panic!("not a mob"),
    };
    // The roll runs in `Mob.baseTick`, which the activation gate can skip for
    // a tick (`checkIfActive`), so the advance is measured over a window.
    let start = counter(&srv);
    for _ in 0..6 {
        srv.tick();
    }
    let after = counter(&srv);
    assert!(
        after > start || after < 0,
        "the counter advances ({start} -> {after}) or reset on a fire"
    );

    // Force the fire by putting the counter above 1000: the next roll that
    // actually runs is `nextInt(1000) < counter`, always true. The mob's
    // activation gate can skip a tick (`checkIfActive`), so the reset is
    // awaited over a few ticks rather than assumed on the next one.
    {
        let e = srv.server.entity_of_mut(eid).expect("zombie");
        let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
        m.ambient_sound_time = 1000;
    }
    c.clear_journal();
    let interval = ambient::ambient_sound_interval(match &srv.server.entity_of(eid).expect("zombie").data {
        EntData::Mob(m) => &m.variant,
        _ => panic!("not a mob"),
    }, false);
    let mut fired = false;
    for _ in 0..8 {
        srv.tick();
        if counter(&srv) == -interval {
            fired = true;
            break;
        }
    }
    assert!(
        fired,
        "a firing roll resets the counter to -getAmbientSoundInterval() = -{interval}"
    );
    // Pump the socket so the sound packet lands in the journal.
    c.sync(&mut srv, 2);
    assert!(
        c.all::<wp::Sound>()
            .iter()
            .any(|s| s.sound == SoundEvent::named("minecraft:entity.zombie.ambient")),
        "the zombie's ambient sound played"
    );
}

/// `Mob.playHurtSound`'s reset (`Mob`): a hurt sound puts the
/// ambient counter back to `-interval`.
#[test]
fn a_hurt_resets_the_ambient_counter() {
    let (mut srv, _c) = boot();
    srv.summon_tagged("minecraft:zombie", 0.5, 201.0, 0.5, AMBIENT_TAG, "{}");
    srv.tick_n(2);
    let eid = srv.tag_eid(AMBIENT_TAG).expect("the summoned zombie");
    {
        let e = srv.server.entity_of_mut(eid).expect("zombie");
        let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
        m.ambient_sound_time = 500;
    }
    beichen_server::gameplay::mobs::ambient::reset_ambient_sound_time(&mut srv.server, eid);
    let after = match &srv.server.entity_of(eid).expect("zombie").data {
        EntData::Mob(m) => m.ambient_sound_time,
        _ => panic!("not a mob"),
    };
    assert_eq!(after, -80, "the hurt reset lands on -interval");
}

/// The per-type tables: the warden's anger-level ambient is gated by its
/// pose (`Warden`) and the intervals follow the overrides.
#[test]
fn the_ambient_tables_follow_the_per_type_overrides() {
    let (mut srv, _c) = boot();
    // The plain form is deliberate: `Warden.finalizeSpawn` arms `DIG_COOLDOWN`
    // (`Warden`), which these tests read. Every id comes back from
    // the summon itself, so a stored mob of the same type is never measured.
    let warden_eid = srv.summon_eid("minecraft:warden", 0.5, 201.0, 0.5, "");
    let cat = srv.summon_plain("minecraft:cat", 0.5, 201.0, 3.5);
    let horse = srv.summon_plain("minecraft:horse", 0.5, 201.0, 5.5);
    srv.tick_n(2);
    let with_variant = |srv: &TestServer, eid: i32, f: &dyn Fn(&MobVariant) -> i32| -> i32 {
        match &srv.server.entity_of(eid).expect("mob").data {
            EntData::Mob(m) => f(&m.variant),
            _ => panic!("not a mob"),
        }
    };
    assert_eq!(
        with_variant(&srv, warden_eid, &|v| ambient::ambient_sound_interval(v, false)),
        300,
        "Warden"
    );
    assert_eq!(
        with_variant(&srv, warden_eid, &|v| ambient::ambient_sound(v).is_some() as i32),
        1,
        "a calm warden has an ambient sound"
    );
    // ROARING silences it (`Warden`).
    {
        let e = srv.server.entity_of_mut(warden_eid).expect("warden");
        let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
        let MobVariant::Warden { pose, .. } = &mut m.variant else { panic!("not a warden") };
        *pose = beichen_player::pose::ROARING;
    }
    assert_eq!(
        with_variant(&srv, warden_eid, &|v| ambient::ambient_sound(v).is_some() as i32),
        0,
        "a roaring warden is silent"
    );

    assert_eq!(
        with_variant(&srv, cat, &|v| ambient::ambient_sound_interval(v, false)),
        120,
        "Cat"
    );
    assert_eq!(
        with_variant(&srv, horse, &|v| ambient::ambient_sound_interval(v, false)),
        400,
        "AbstractHorse"
    );
    let _ = (Vec3::ZERO, LevelId::OVERWORLD, flags::UPDATE_ALL);
}
