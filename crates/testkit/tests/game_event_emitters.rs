//! Game-event emitters for the actions a survival player performs: container
//! open/close, fuse priming, lightning, fluid pickup/place, block
//! attach/detach, mount/dismount and equip/unequip.
//!
//! Each group is observed the way vanilla delivers it: a sculk sensor in
//! range records the event's vibration frequency
//! (`VibrationSystem.VIBRATION_FREQUENCY_FOR_EVENT`, `VibrationSystem:
//! 45-95`), which is what the sensor activates with. The sensor needs its
//! chunk neighbourhood ticking, so every fixture keeps a player within
//! simulation range and clear of the sensor cell.
//!
//! Vanilla anchors:
//!   - `ContainerOpenersCounter.incrementOpeners`/`decrementOpeners`
//!     (`ContainerOpenersCounter`) for barrels, chests and ender
//!     chests; `ShulkerBoxBlockEntity.startOpen`/`stopOpen`
//!     (`ShulkerBoxBlockEntity`); `MinecartChest.interact`/
//!     `stopOpen` (`MinecartChest`) and `AbstractChestBoat`
//!     ;
//!   - `TntBlock.prime` (`TntBlock`), `Creeper.tick`
//!     (`Creeper`), `LightningBolt.tick`
//!     (`LightningBolt`);
//!   - `BucketItem.use`/`playEmptySound` (`BucketItem`),
//!     `CauldronInteractions`, `SolidBucketItem
//!     .emptyContents` (`SolidBucketItem`), `LeadItem.bindPlayerMobs`
//!     (`LeadItem`);
//!   - `Entity.startRiding`/`removeVehicle` (`Entity`,
//!     ), `LivingEntity.onEquipItem` (`LivingEntity`)
//!     with `Player.doesEmitEquipEvent` (`Player`).

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::game_event::{GameEvent, GameEventCtx};
use beichen_world::update::flags;
use beichen_world::LevelAccess as _;
use mc_data::block::Block;
use mc_data::math::{BlockPos, Vec3};

const N: &str = "EvBot";

/// Sensor cell — far enough from every action cell that the fixtures can put
/// the action 4 blocks away (inside the 8-block listener range,
/// `SculkSensorBlockEntity`).
const SENSOR: BlockPos = BlockPos::new(0, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    // A player in simulation range keeps the sensor's chunk neighbourhood
    // ticking (`VibrationSystem.Listener.receiveVibration`'s
    // `requiresAdjacentChunksToBeTicking`), clear of SENSOR.
    srv.tp(N, 9.5, 201.0, 9.5);
    c.sync(&mut srv, 6);
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        let sensor = Block::from_name("minecraft:sculk_sensor").expect("sensor").default_state();
        ctx.set_block(SENSOR, sensor, flags::UPDATE_ALL);
    }
    srv.tick_n(4);
    (srv, c)
}

/// The sensor's recorded `last_vibration_frequency` (`SculkSensorBlockEntity
/// .lastVibrationFrequency`).
fn sensor_frequency(srv: &TestServer) -> u8 {
    srv.server
        .overworld()
        .world
        .sculk_sensors
        .iter()
        .find(|(p, _)| *p == SENSOR)
        .map(|(_, s)| s.last_vibration_frequency)
        .expect("sensor state")
}

fn sensor_phase(srv: &TestServer) -> String {
    srv.server
        .overworld()
        .world
        .block_state(SENSOR)
        .property("sculk_sensor_phase")
        .unwrap_or("?")
        .to_string()
}

/// Clear the sensor's vibration state so the next action is measured alone.
fn reset_sensor(srv: &mut TestServer) {
    {
        let world = &mut srv.server.overworld_mut().world;
        if let Some((_, s)) = world.sculk_sensors.iter_mut().find(|(p, _)| *p == SENSOR) {
            s.vibration = Default::default();
            s.last_vibration_frequency = 0;
        }
        let idle = Block::from_name("minecraft:sculk_sensor").expect("sensor").default_state();
        let _ = world.set_block(SENSOR, idle);
    }
    srv.tick_n(2);
}

/// Tick until the sensor latches a vibration frequency; returns it. The latch (`last_vibration_frequency`) is
/// set when the sensor accepts the event and lasts until `reset_sensor`, so it is the signal to wait on. The
/// active phase is only transient: a vibration that arrives during the caller's preceding `sync` has already
/// finished its active phase when this window opens, and watching for `active` alone missed it (the
/// `a_door_posts_block_open_then_block_close` flake, 1 run in 180: the sensor read `inactive` with the close's
/// frequency 9 latched at the timeout).
fn await_frequency(srv: &mut TestServer) -> Option<u8> {
    for _ in 0..=30 {
        let freq = sensor_frequency(srv);
        if freq != 0 {
            return Some(freq);
        }
        srv.tick();
    }
    None
}

// ---------------------------------------------------------------------------
// (a) containers
// ---------------------------------------------------------------------------

/// A barrel 3 blocks from the sensor: opening it raises `CONTAINER_OPEN`
/// (frequency 10, `VibrationSystem`) and closing it
/// `CONTAINER_CLOSE` (frequency 9). The two frequencies differ, so the
/// pair also proves the events are distinct.
#[test]
fn barrel_open_and_close_reach_a_sensor_with_their_frequencies() {
    let (mut srv, mut c) = boot();
    let barrel = BlockPos::new(3, 201, 0);
    srv.cmd("setblock 3 201 0 minecraft:barrel");
    srv.tick_n(2);
    srv.cmd(&format!("tp {N} 3.5 201 2.5"));
    srv.tick_n(4);

    reset_sensor(&mut srv);
    c.place(&mut srv, barrel, 1);
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the barrel menu opened");
    let open_freq = await_frequency(&mut srv).expect("CONTAINER_OPEN reaches the sensor");
    // `VibrationSystem` — CONTAINER_OPEN is frequency 10.
    assert_eq!(open_freq, 10, "CONTAINER_OPEN frequency");

    reset_sensor(&mut srv);
    c.close_menu(&mut srv);
    let close_freq = await_frequency(&mut srv).expect("CONTAINER_CLOSE reaches the sensor");
    // `VibrationSystem` — CONTAINER_CLOSE is frequency 9.
    assert_eq!(close_freq, 9, "CONTAINER_CLOSE frequency");
}

/// A chest's menu open/close raises the same pair through
/// `ChestBlockEntity.startOpen`/`stopOpen` → `ContainerOpenersCounter`.
#[test]
fn chest_open_and_close_reach_a_sensor_with_their_frequencies() {
    let (mut srv, mut c) = boot();
    let chest = BlockPos::new(3, 201, 0);
    srv.cmd("setblock 3 201 0 minecraft:chest");
    srv.tick_n(2);
    srv.cmd(&format!("tp {N} 3.5 201 2.5"));
    srv.tick_n(4);

    reset_sensor(&mut srv);
    c.place(&mut srv, chest, 1);
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the chest menu opened");
    assert_eq!(
        await_frequency(&mut srv),
        Some(10),
        "CONTAINER_OPEN (frequency 10) from ChestBlockEntity.startOpen"
    );

    reset_sensor(&mut srv);
    c.close_menu(&mut srv);
    assert_eq!(
        await_frequency(&mut srv),
        Some(9),
        "CONTAINER_CLOSE (frequency 9) from ChestBlockEntity.stopOpen"
    );
}

/// A shulker box raises `CONTAINER_OPEN` on the 0→1 edge only
/// (`ShulkerBoxBlockEntity`): the second opener of the same
/// box bumps `openCount` but posts no event.
#[test]
fn shulker_open_raises_the_event_once_per_open_edge() {
    let (mut srv, mut c) = boot();
    let box_pos = BlockPos::new(3, 201, 0);
    srv.cmd("setblock 3 201 0 minecraft:shulker_box");
    srv.tick_n(2);
    srv.cmd(&format!("tp {N} 3.5 201 2.5"));
    srv.tick_n(4);

    reset_sensor(&mut srv);
    c.place(&mut srv, box_pos, 1);
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the shulker menu opened");
    assert_eq!(
        await_frequency(&mut srv),
        Some(10),
        "CONTAINER_OPEN from ShulkerBoxBlockEntity.startOpen"
    );

    // A second opener while the first menu is still open: `openCount` moves
    // 1→2, so the `== 1` edge does not fire again.
    reset_sensor(&mut srv);
    let mut other = FakeClient::connect(&mut srv, "EvBot2");
    srv.cmd("tp EvBot2 3.5 201 2.5");
    other.sync(&mut srv, 4);
    other.place(&mut srv, box_pos, 1);
    other.sync(&mut srv, 6);
    assert_eq!(sensor_frequency(&srv), 0, "no second CONTAINER_OPEN on the 1→2 edge");
}

/// A wooden door posts `BLOCK_OPEN` on the first use and `BLOCK_CLOSE` on
/// the second (`DoorBlock.useWithoutItem`, `DoorBlock`;
/// frequency 10/9, `VibrationSystem`), with the player as the
/// source.
#[test]
fn a_door_posts_block_open_then_block_close() {
    let (mut srv, mut c) = boot();
    // A two-high door beside the sensor; `place` puts the lower half and the
    // placement rule writes the upper one.
    srv.cmd("fill 2 200 -1 4 201 1 minecraft:stone");
    srv.cmd("setblock 3 201 0 minecraft:air");
    srv.cmd("setblock 3 202 0 minecraft:air");
    srv.cmd(&format!("tp {N} 3.5 201 3.5"));
    srv.cmd(&format!("clear {N}"));
    srv.cmd(&format!("give {N} minecraft:oak_door 1"));
    c.sync(&mut srv, 6);
    c.hold(&mut srv, "oak_door");
    c.look_at(&mut srv, Vec3 { x: 3.5, y: 201.0, z: 0.5 });
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(3, 200, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(
        srv.block_name(BlockPos::new(3, 201, 0)),
        "minecraft:oak_door",
        "the door is placed"
    );
    srv.cmd(&format!("clear {N}"));
    c.sync(&mut srv, 4);

    reset_sensor(&mut srv);
    c.place(&mut srv, BlockPos::new(3, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(
        srv.server
            .overworld()
            .world
            .block_state(BlockPos::new(3, 201, 0))
            .property("open"),
        Some("true"),
        "the door opened"
    );
    assert_eq!(
        await_frequency(&mut srv),
        Some(10),
        "BLOCK_OPEN (frequency 10) from DoorBlock.useWithoutItem"
    );

    reset_sensor(&mut srv);
    c.place(&mut srv, BlockPos::new(3, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(
        srv.server
            .overworld()
            .world
            .block_state(BlockPos::new(3, 201, 0))
            .property("open"),
        Some("false"),
        "the door closed"
    );
    assert_eq!(
        await_frequency(&mut srv),
        Some(9),
        "BLOCK_CLOSE (frequency 9) from DoorBlock.useWithoutItem"
    );
}

// ---------------------------------------------------------------------------
// (b) fuses and lightning
// ---------------------------------------------------------------------------

/// `TntBlock.prime` posts `PRIME_FUSE` (frequency 10,
/// `VibrationSystem`) at the primed cell.
#[test]
fn priming_tnt_posts_prime_fuse() {
    let (mut srv, mut c) = boot();
    let tnt = BlockPos::new(3, 201, 0);
    srv.cmd("setblock 3 201 0 minecraft:tnt");
    srv.tick_n(2);
    srv.cmd(&format!("tp {N} 3.5 201 2.5"));
    srv.cmd(&format!("clear {N}"));
    srv.cmd(&format!("give {N} minecraft:flint_and_steel 1"));
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "flint_and_steel");

    reset_sensor(&mut srv);
    c.place(&mut srv, tnt, 1);
    c.sync(&mut srv, 4);
    assert_eq!(srv.block_name(tnt), "minecraft:air", "the TNT left its cell");
    assert_eq!(
        await_frequency(&mut srv),
        Some(10),
        "PRIME_FUSE (frequency 10) from TntBlock.prime"
    );
}

/// An ignited creeper posts `PRIME_FUSE` at its own position on the first
/// swell tick (`Creeper`, frequency 10).
#[test]
fn an_ignited_creeper_posts_prime_fuse() {
    let (mut srv, c) = boot();
    let near = BlockPos::new(3, 201, 0);
    reset_sensor(&mut srv);
    srv.cmd("summon minecraft:creeper 3.5 201.0 0.5 {ignited:1b}");
    srv.tick_n(2);
    let _ = near;
    let freq = await_frequency(&mut srv).expect("the creeper's PRIME_FUSE reaches the sensor");
    assert_eq!(freq, 10, "PRIME_FUSE frequency from Creeper.tick");
    let _ = c;
}

/// `LightningBolt.tick` posts `LIGHTNING_STRIKE` (frequency 14,
/// `VibrationSystem`) when the bolt reaches `life == 2`.
#[test]
fn a_lightning_strike_posts_lightning_strike() {
    let (mut srv, _c) = boot();
    reset_sensor(&mut srv);
    srv.cmd("summon minecraft:lightning_bolt 3.5 201.0 0.5");
    let freq = await_frequency(&mut srv).expect("LIGHTNING_STRIKE reaches the sensor");
    assert_eq!(freq, 14, "LIGHTNING_STRIKE frequency");
}

// ---------------------------------------------------------------------------
// (c) fluids and block attach
// ---------------------------------------------------------------------------

/// An emptied water bucket posts `FLUID_PLACE` (frequency 13,
/// `VibrationSystem`) at the placed cell (`BucketItem`).
#[test]
fn emptying_a_water_bucket_posts_fluid_place() {
    let (mut srv, mut c) = boot();
    // A stone floor at y 200 with an air cell at 201 the water lands in.
    srv.cmd("setblock 3 200 0 minecraft:stone");
    srv.cmd(&format!("clear {N}"));
    srv.cmd(&format!("give {N} minecraft:water_bucket 1"));
    srv.cmd(&format!("tp {N} 3.5 201 2.5"));
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "water_bucket");

    // The bucket's `getPlayerPOVHitResult` range is the look ray, so aim at
    // the floor cell the water lands on.
    c.look_at(&mut srv, Vec3 { x: 3.5, y: 201.0, z: 0.5 });
    c.sync(&mut srv, 2);
    reset_sensor(&mut srv);
    c.place(&mut srv, BlockPos::new(3, 200, 0), 1);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 4);
    assert_eq!(
        await_frequency(&mut srv),
        Some(13),
        "FLUID_PLACE (frequency 13) from BucketItem.playEmptySound"
    );
}

/// Filling a bucket from a water source posts `FLUID_PICKUP` (frequency 12,
/// `VibrationSystem`) at the picked-up cell (`BucketItem`).
#[test]
fn filling_a_bucket_posts_fluid_pickup() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 3 200 0 minecraft:stone");
    srv.cmd("setblock 3 201 0 minecraft:water");
    srv.cmd(&format!("clear {N}"));
    srv.cmd(&format!("give {N} minecraft:bucket 1"));
    srv.cmd(&format!("tp {N} 3.5 201 2.5"));
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "bucket");

    c.look_at(&mut srv, Vec3 { x: 3.5, y: 201.5, z: 0.5 });
    c.sync(&mut srv, 2);
    reset_sensor(&mut srv);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 4);
    assert_eq!(
        await_frequency(&mut srv),
        Some(12),
        "FLUID_PICKUP (frequency 12) from BucketItem.use"
    );
}

/// A water bottle poured into an empty cauldron posts `FLUID_PLACE`
/// (`CauldronInteractions`, frequency 13).
#[test]
fn a_water_bottle_into_a_cauldron_posts_fluid_place() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 3 201 0 minecraft:cauldron");
    srv.tick_n(2);
    srv.cmd(&format!("clear {N}"));
    srv.cmd(&format!("give {N} minecraft:potion[minecraft:potion_contents={{potion:\"minecraft:water\"}}] 1"));
    srv.cmd(&format!("tp {N} 3.5 201 2.5"));
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "potion");

    reset_sensor(&mut srv);
    c.place(&mut srv, BlockPos::new(3, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(
        srv.block_name(BlockPos::new(3, 201, 0)),
        "minecraft:water_cauldron",
        "the cauldron took the water"
    );
    assert_eq!(
        await_frequency(&mut srv),
        Some(13),
        "FLUID_PLACE (frequency 13) from CauldronInteractions"
    );
}

// ---------------------------------------------------------------------------
// (d) mount, dismount and equip
// ---------------------------------------------------------------------------

/// Mounting a boat posts `ENTITY_MOUNT` at the boat's position with the rider
/// as the source (frequency 6, `VibrationSystem`); dismounting posts
/// `ENTITY_DISMOUNT` (frequency 5).
#[test]
fn mounting_and_dismounting_a_boat_post_their_events() {
    let (mut srv, mut c) = boot();
    // A boat placed on dry ground beside the sensor (`/summon` has no boat
    // arm; `BoatItem.use` is the placement path the `vehicles` fixture uses).
    srv.cmd("fill 2 200 -1 6 200 2 minecraft:stone");
    srv.cmd("fill 2 201 -1 6 201 2 minecraft:air");
    srv.cmd(&format!("tp {N} 3.5 201 4.5"));
    srv.cmd(&format!("clear {N}"));
    srv.cmd(&format!("give {N} minecraft:oak_boat 1"));
    c.sync(&mut srv, 6);
    c.hold(&mut srv, "oak_boat");
    c.look_at(&mut srv, Vec3 { x: 4.5, y: 201.0, z: 0.5 });
    c.sync(&mut srv, 2);
    let before: Vec<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 6);
    let boat = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == "minecraft:oak_boat")
        .map(|e| e.eid)
        .expect("boat placed");
    c.sync(&mut srv, 20);
    reset_sensor(&mut srv);
    c.interact_entity(&mut srv, boat, 0);
    c.sync(&mut srv, 4);
    assert_eq!(
        srv.server.players.players.get(&srv.eid(N)).map(|p| p.vehicle),
        Some(Some(boat)),
        "the player rides the boat"
    );
    assert_eq!(
        await_frequency(&mut srv),
        Some(6),
        "ENTITY_MOUNT (frequency 6) from Entity.startRiding"
    );

    reset_sensor(&mut srv);
    let rider = srv.eid(N);
    beichen_server::gameplay::passengers::dismount(&mut srv.server, rider);
    srv.tick_n(2);
    assert_eq!(
        await_frequency(&mut srv),
        Some(5),
        "ENTITY_DISMOUNT (frequency 5) from Entity.removeVehicle"
    );
}

/// `AbstractBoat.onAboveBubbleColumn` (`AbstractBoat`): while a boat sits above a push-up
/// column and is not under water, each tick draws `nextInt(100)`; on a hit it posts `GameEvent.SPLASH` at
/// its position, sourced by the controlling passenger (none here). The splash sound and particle are
/// client-local (`Level`, empty on the server). SPLASH is frequency 2
/// (`VibrationSystem`).
#[test]
fn a_boat_above_a_shallow_column_posts_splash_on_a_hit() {
    let (mut srv, _c) = boot();
    // A 3x3 grid of soul sand under source water: every cell is a push-up column. A single cell is narrower than
    // the boat (1.375 blocks), and the flowing water a lone source spreads beside it carries the boat off the
    // column (`AbstractBoat.isUnderwater` reads the flowing neighbours, `floatBoat` sinks it at -7e-4), so the
    // grid keeps the boat over source columns with no flow between them.
    srv.cmd("fill 3 200 3 5 200 5 minecraft:soul_sand");
    srv.cmd("fill 3 201 3 5 201 5 minecraft:water");
    // `LiquidBlock.tryScheduleBubbleBlockColumn` schedules the column 20 ticks out (`LiquidBlock`).
    srv.tick_n(40);
    assert_eq!(
        srv.server.overworld().world.block_state(BlockPos::new(4, 201, 4)).block().name(),
        "minecraft:bubble_column",
        "the column forms"
    );
    let out = srv.cmd("summon minecraft:oak_boat 4.5 201.0 4.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    // The boat's entry splash (`doWaterSplashEffect`) lands in the first ticks; measure the column's draws after.
    srv.tick_n(120);
    reset_sensor(&mut srv);
    let mut frequency = None;
    for _ in 0..1000 {
        srv.tick();
        if sensor_phase(&srv) == "active" {
            frequency = Some(sensor_frequency(&srv));
            break;
        }
    }
    assert_eq!(frequency, Some(2), "a SPLASH (frequency 2) latched within 1000 ticks of the column");
}

/// Equipping a helmet posts `EQUIP` at the player's position
/// (`Player.doesEmitEquipEvent` restricts it to the armour slots,
/// `Player`) — frequency 5 (`VibrationSystem`).
#[test]
fn equipping_a_helmet_posts_equip() {
    let (mut srv, c) = boot();
    // Inside the 8-block listener range (`SculkSensorBlockEntity`).
    srv.cmd(&format!("tp {N} 3.5 201 3.5"));
    srv.tick_n(2);
    srv.cmd(&format!("clear {N}"));
    srv.cmd(&format!("give {N} minecraft:iron_helmet 1"));
    reset_sensor(&mut srv);
    srv.cmd(&format!("item replace entity {N} armor.head with minecraft:iron_helmet"));
    srv.tick_n(2);
    let freq = await_frequency(&mut srv).expect("EQUIP reaches the sensor");
    assert_eq!(freq, 5, "EQUIP frequency");
    let _ = c;
}

/// The dispatcher delivers to listeners from a snapshot, so a nested post
/// (an event raised from inside a listener) still sees the registries. The
/// pre-fix `mem::take` emptied them for the duration and the nested post
/// reached nobody.
#[test]
fn a_nested_post_still_reaches_the_registry() {
    use beichen_world::game_event::{
        DeliveryMode, GameEvent as E, Listener, ListenerTarget, PositionSource,
    };
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let nested_source = BlockPos::new(0, 201, 0);
    {
        let world = &mut srv.server.overworld_mut().world;
        world.register_game_event_listener(Listener {
            source: PositionSource::Block(nested_source),
            radius: 16,
            delivery: DeliveryMode::Unspecified,
            target: ListenerTarget::Vibration { pos: nested_source },
            handle: |world, _listener, event, _ctx, _pos, _src, _t, _back| {
                // Every delivery is recorded. The first BLOCK_CHANGE delivery posts a nested BLOCK_CHANGE from inside the
                // listener, through the same `post` the host uses, so the registries must still be visible during the pass
                // (the snapshot note on `game_event::post`).
                let first = world.avoid_vibration_sources.is_empty();
                world.avoid_vibration_sources.push(7);
                if first && event == E::BLOCK_CHANGE {
                    beichen_world::game_event::post(
                        world,
                        0,
                        E::BLOCK_CHANGE,
                        mc_data::math::Vec3::new(0.5, 201.5, 0.5),
                        &GameEventCtx::default(),
                        None,
                        &Default::default(),
                    );
                }
                true
            },
        });
    }
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    ctx.game_event_at(E::BLOCK_CHANGE, nested_source, GameEventCtx::default());
    ctx.game_event_at(E::BLOCK_CHANGE, nested_source, GameEventCtx::default());
    let fired = srv.server.overworld().world.avoid_vibration_sources.clone();
    assert_eq!(
        fired,
        vec![7, 7, 7],
        "both posts and the nested post from inside the first delivery reach the listener"
    );
}

/// A sensor record of an unrelated event must not be mistaken for a fluent
/// check: `CONTAINER_OPEN` and `CONTAINER_CLOSE` carry different frequencies
/// in the vibration table (`VibrationSystem`).
#[test]
fn the_container_frequencies_differ() {
    use beichen_world::vibration::get_game_event_frequency;
    assert_eq!(get_game_event_frequency(GameEvent::CONTAINER_OPEN), 10);
    assert_eq!(get_game_event_frequency(GameEvent::CONTAINER_CLOSE), 9);
    assert_eq!(get_game_event_frequency(GameEvent::PRIME_FUSE), 10);
    assert_eq!(get_game_event_frequency(GameEvent::LIGHTNING_STRIKE), 14);
    assert_eq!(get_game_event_frequency(GameEvent::FLUID_PICKUP), 12);
    assert_eq!(get_game_event_frequency(GameEvent::FLUID_PLACE), 13);
    assert_eq!(get_game_event_frequency(GameEvent::BLOCK_ATTACH), 10);
    assert_eq!(get_game_event_frequency(GameEvent::BLOCK_DETACH), 9);
    assert_eq!(get_game_event_frequency(GameEvent::ENTITY_MOUNT), 6);
    assert_eq!(get_game_event_frequency(GameEvent::ENTITY_DISMOUNT), 5);
    assert_eq!(get_game_event_frequency(GameEvent::EQUIP), 5);
    assert_eq!(get_game_event_frequency(GameEvent::UNEQUIP), 4);
}

/// Distance helper kept for the fixtures that post by hand.
#[allow(dead_code)]
fn at(x: i32, y: i32, z: i32) -> Vec3 {
    beichen_world::game_event::center_of(BlockPos::new(x, y, z))
}
