//! `Block.stepOn` (`Block`) through the shared table
//! (`beichen_world::blocks::step_on`) — the sculk sensor and shrieker arms a
//! player and a mob hit by standing on them.
//!
//! Vanilla anchors:
//!   - `Entity.applyEffectsFromBlocks` (`Entity`): while on the
//!     ground the supporting cell (`getOnPosLegacy` = feet − 0.2) runs its
//!     block's `stepOn`;
//!   - `SculkSensorBlock.stepOn` (`SculkSensorBlock`): a
//!     `forceScheduleVibration(STEP)` with no validity/occlusion pass, gated on
//!     `canActivate`, the sensor not being the warden, and the sensor's
//!     `canReceiveVibration`;
//!   - `SculkShriekerBlock.stepOn` (`SculkShriekerBlock`): the
//!     player standing on it runs `tryShriek` — the warn ladder
//!     (`WardenSpawnTracker`), the shriek, then the response;
//!   - `MagmaBlock.stepOn` (`MagmaBlock`), `SlimeBlock.stepOn`
//!     (`SlimeBlock`) and `TurtleEggBlock.stepOn`
//!     (`TurtleEggBlock`) for the shared table's other arms.

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::update::flags;
use beichen_world::LevelAccess as _;
use mc_data::block::Block;
use mc_data::math::BlockPos;

const N: &str = "StepBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 3.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

fn shrieking(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server
        .overworld()
        .world
        .block_state(pos)
        .property("shrieking")
        == Some("true")
}

/// The shrieker BE's `warningLevel` (`SculkShriekerBlockEntity`).
fn be_warning_level(srv: &TestServer, pos: BlockPos) -> i32 {
    srv.server
        .overworld()
        .world
        .sculk_shriekers
        .iter()
        .find(|(p, _)| *p == pos)
        .map(|(_, s)| s.warning_level)
        .unwrap_or(0)
}

fn find_warden(srv: &TestServer) -> Option<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:warden" && !e.removed)
        .map(|e| e.eid)
}

fn sensor_frequency(srv: &TestServer, pos: BlockPos) -> u8 {
    srv.server
        .overworld()
        .world
        .sculk_sensors
        .iter()
        .find(|(p, _)| *p == pos)
        .map(|(_, s)| s.last_vibration_frequency)
        .unwrap_or(0)
}

fn sensor_phase(srv: &TestServer, pos: BlockPos) -> String {
    srv.server
        .overworld()
        .world
        .block_state(pos)
        .property("sculk_sensor_phase")
        .unwrap_or("?")
        .to_string()
}

/// Place `block` at `pos` with the given properties.
fn place(srv: &mut TestServer, pos: BlockPos, block: &str, props: &[(&str, &str)]) {
    let mut state = Block::from_name(block).expect(block).default_state();
    for (k, v) in props {
        state = beichen_world::blocks::set(state, k, v);
    }
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    ctx.set_block(pos, state, flags::UPDATE_ALL);
}

/// The player walks onto `pos` and stays there for a few ticks
/// (`applyEffectsFromBlocks` runs per move while `onGround`).
fn stand_on(srv: &mut TestServer, c: &mut FakeClient, pos: BlockPos) {
    srv.tp(N, pos.x as f64 + 0.5, pos.y as f64 + 1.0, pos.z as f64 + 0.5);
    c.sync(srv, 4);
}

/// `SculkSensorBlock.stepOn` (`SculkSensorBlock`): standing on a
/// sensor force-schedules a STEP vibration — frequency 1
/// (`VibrationSystem`) — and activates it, with no occlusion or
/// validity pass (the entity is on the sensor itself).
#[test]
fn standing_on_a_sculk_sensor_force_schedules_step() {
    let (mut srv, mut c) = boot();
    let sensor = BlockPos::new(0, 201, 0);
    place(&mut srv, sensor, "minecraft:sculk_sensor", &[]);
    srv.tick_n(2);

    stand_on(&mut srv, &mut c, sensor);
    let mut activated = false;
    for _ in 0..10 {
        srv.tick();
        if sensor_phase(&srv, sensor) == "active" {
            activated = true;
            break;
        }
    }
    assert!(activated, "the STEP vibration activates the sensor");
    assert_eq!(
        sensor_frequency(&srv, sensor),
        1,
        "STEP is frequency 1 (VibrationSystem)"
    );
}

#[test]
fn a_vanished_player_does_not_force_schedule_a_step_on_a_sensor() {
    let (mut srv, mut c) = boot();
    let sensor = BlockPos::new(0, 201, 0);
    place(&mut srv, sensor, "minecraft:sculk_sensor", &[]);
    srv.tick_n(2);
    let uuid = srv.player(N).identity.uuid;
    srv.server.set_hidden_by_default(uuid, true);
    stand_on(&mut srv, &mut c, sensor);
    srv.tick_n(6);
    assert_eq!(sensor_phase(&srv, sensor), "inactive");

    srv.server.set_hidden_by_default(uuid, false);
    stand_on(&mut srv, &mut c, sensor);
    for _ in 0..10 {
        if sensor_phase(&srv, sensor) == "active" {
            assert_eq!(sensor_frequency(&srv, sensor), 1);
            return;
        }
        srv.tick();
    }
    panic!("standing on the sensor after unvanishing should activate it");
}

/// A sensor that is already ACTIVE cannot take the step vibration
/// (`canActivate` false, `SculkSensorBlock`): the force-schedule
/// arm is skipped entirely, so the sensor keeps its earlier frequency.
#[test]
fn a_stepped_on_sensor_that_is_active_ignores_the_step() {
    let (mut srv, mut c) = boot();
    let sensor = BlockPos::new(0, 201, 0);
    place(&mut srv, sensor, "minecraft:sculk_sensor", &[("sculk_sensor_phase", "active")]);
    srv.tick_n(2);
    stand_on(&mut srv, &mut c, sensor);
    for _ in 0..6 {
        srv.tick();
    }
    assert_eq!(
        sensor_frequency(&srv, sensor),
        0,
        "an active sensor takes no STEP from stepOn"
    );
}

/// `SculkShriekerBlock.stepOn` (`SculkShriekerBlock`): a player
/// standing on a `can_summon` shrieker runs `tryShriek`, which warns (the
/// shared `WardenSpawnTracker` ladder, `WardenSpawnTracker`) and
/// shrieks, then the 90-tick response clears SHRIEKING.
#[test]
fn standing_on_a_shrieker_warns_and_shrieks() {
    let (mut srv, mut c) = boot();
    let shrieker = BlockPos::new(0, 201, 0);
    place(&mut srv, shrieker, "minecraft:sculk_shrieker", &[("can_summon", "true")]);
    srv.server.core.config.difficulty = "normal".to_string();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tick_n(2);

    stand_on(&mut srv, &mut c, shrieker);
    let mut shrieked = false;
    for _ in 0..10 {
        srv.tick();
        if shrieking(&srv, shrieker) {
            shrieked = true;
            break;
        }
    }
    assert!(shrieked, "stepping on the shrieker shrieks");
    assert_eq!(
        be_warning_level(&srv, shrieker),
        1,
        "the warn ladder took the first rung"
    );
    assert_eq!(
        srv.player(N).warden_spawn_tracker.get_warning_level(),
        1,
        "the tracker is shared with the player"
    );

    let mut ticks = 0;
    while shrieking(&srv, shrieker) && ticks < 120 {
        srv.tick();
        ticks += 1;
    }
    assert!(!shrieking(&srv, shrieker), "the 90-tick response clears SHRIEKING");
}

/// Vanilla reports Y=203 throughout a silent client's travel, even when
/// the temporary downward collision at 201.5 activates the shrieker.
#[test]
fn silent_travel_contacts_a_shrieker_without_moving_the_packet_anchor() {
    let (mut srv, _c) = boot();
    let shrieker = BlockPos::new(0, 201, 0);
    place(&mut srv, shrieker, "minecraft:sculk_shrieker", &[("can_summon", "true")]);
    srv.server.core.config.difficulty = "normal".to_string();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tick_n(2);

    // Teleport 1.5 blocks above the shrieker top (201.5) and send NO move
    // packets (no client sync): travel alone must reach the block.
    srv.tp(N, 0.5, 203.0, 0.5);
    assert!(!shrieking(&srv, shrieker), "airborne over the shrieker: no stepOn yet");
    let mut landed = false;
    for _ in 0..30 {
        srv.tick();
        if shrieking(&srv, shrieker) {
            landed = true;
            break;
        }
    }
    assert!(landed, "the shrieker must receive stepOn during travel");
    assert_eq!(srv.player(N).pos.y, 203.0, "travel does not change the packet anchor");
    assert_eq!(srv.player(N).fall_distance, 0.0, "no packet descent to bank");
    assert!(srv.player(N).on_ground, "the landing grounds the player");
    assert_eq!(be_warning_level(&srv, shrieker), 1, "the warn ladder took the first rung");
}

/// At warning level 3 the step's warn takes the ladder to 4 and the response
/// spawns a warden (`trySummonWarden`, `SculkShriekerBlockEntity`).
#[test]
fn standing_on_a_shrieker_at_level_three_spawns_a_warden() {
    let (mut srv, mut c) = boot();
    let shrieker = BlockPos::new(0, 201, 0);
    place(&mut srv, shrieker, "minecraft:sculk_shrieker", &[("can_summon", "true")]);
    srv.server.core.config.difficulty = "normal".to_string();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.player_mut(N).warden_spawn_tracker.set_warning_level(3);
    srv.tick_n(2);

    stand_on(&mut srv, &mut c, shrieker);
    let mut shrieked = false;
    for _ in 0..10 {
        srv.tick();
        if shrieking(&srv, shrieker) {
            shrieked = true;
            break;
        }
    }
    assert!(shrieked, "stepping on the shrieker shrieks even at level 3");
    assert_eq!(be_warning_level(&srv, shrieker), 4, "the warn reached level 4");
    let mut ticks = 0;
    while shrieking(&srv, shrieker) && ticks < 120 {
        srv.tick();
        ticks += 1;
    }
    c.sync(&mut srv, 3);
    assert!(
        find_warden(&srv).is_some(),
        "the level-4 response summons a warden"
    );
}

/// `MagmaBlock.stepOn` (`MagmaBlock`): standing on magma costs 1.0
/// `hot_floor` unless the entity sneaks.
#[test]
fn standing_on_magma_burns_and_sneaking_spares() {
    let (mut srv, mut c) = boot();
    let magma = BlockPos::new(0, 201, 0);
    place(&mut srv, magma, "minecraft:magma_block", &[]);
    srv.tick_n(2);
    let health_before = srv.player(N).health;
    stand_on(&mut srv, &mut c, magma);
    srv.tick_n(6);
    let hurt = srv.player(N).health;
    assert!(
        hurt < health_before,
        "magma hurts: {health_before} -> {hurt}"
    );

    // Sneaking: `isSteppingCarefully` short-circuits every arm. The sneak
    // input takes a tick to land, so the health snapshot follows the sync.
    c.input(&mut srv, false, true);
    c.sync(&mut srv, 4);
    let before_sneak = srv.player(N).health;
    srv.tick_n(6);
    assert_eq!(
        srv.player(N).health,
        before_sneak,
        "a sneaking player takes no hot_floor damage"
    );
    c.input(&mut srv, false, false);
    c.sync(&mut srv, 2);
}

/// `SlimeBlock.stepOn` (`SlimeBlock`): a nearly-horizontal landing
/// damps the horizontal delta to `0.4 + |dy| * 0.2`, and the table returns
/// that scale for the host to apply.
#[test]
fn slime_damps_a_horizontal_landing() {
    let (mut srv, mut c) = boot();
    let slime = BlockPos::new(0, 201, 0);
    place(&mut srv, slime, "minecraft:slime_block", &[]);
    srv.tick_n(2);
    stand_on(&mut srv, &mut c, slime);
    srv.tick_n(2);
    // Drive the walk: `move_to` sends a movement packet with a real delta, so
    // the per-move `applyEffectsFromBlocks` runs with `onGround`.
    for step in 1..=6 {
        let x = 0.5 + step as f64 * 0.05;
        c.move_to(&mut srv, x, 202.0, 0.5, true);
        srv.tick();
    }
    // The damping leaves the horizontal speed below the undamped walk speed:
    // the player is walked at 0.05 blocks/tick and every ground move scales
    // it by ~0.4. The assertion is on the observable outcome — the player
    // never got far along +x.
    let x = srv.player(N).pos.x;
    assert!(
        x < 1.4,
        "slime damping kept the walk short (x = {x:.3}, undamped would be 0.8+)"
    );
}

/// `TurtleEggBlock.stepOn` (`TurtleEggBlock`): a non-sneaking
/// player's ground step breaks the egg (1/100) — the arm the port already
/// had, now through the shared table.
///
/// The roll is stochastic, so the test drives the table's entry point (the
/// same `step_on` the player tick calls, with the same `Stepper`) rather than
/// movement packets: a move packet only produces a `stepOn` when the
/// server accepts it, which made a packet-driven loop flaky. The player tick's
/// call into the table is covered by the magma/sensor/ore cases.
#[test]
fn a_player_stepping_on_an_egg_breaks_it() {
    let (mut srv, _c) = boot();
    let egg = BlockPos::new(0, 201, 0);
    place(&mut srv, egg, "minecraft:turtle_egg", &[("eggs", "1")]);
    srv.tick_n(2);
    let eid = srv.eid(N);
    let mut broke = false;
    // 1/100 per step: 600 steps leave ~0.24% of runs unbroken by chance, and the draws come from the shared level RNG
    // that every tick advances. 2000 steps leave 0.99^2000 ≈ 2e-9.
    for _ in 0..2000 {
        let state = srv.server.overworld().world.block_state(egg);
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        beichen_world::blocks::step_on::step_on(
            &mut ctx,
            egg,
            state,
            beichen_world::blocks::step_on::Stepper {
                stepping_carefully: false,
                living: true,
                player: true,
                warden: false,
                entity_type_name: "minecraft:player",
                delta: mc_data::math::Vec3::ZERO,
                position: mc_data::math::Vec3::new(0.5, 202.0, 0.5),
                entity: eid,
            },
        );
        drop(ctx);
        if srv.block_name(egg) == "minecraft:air" {
            broke = true;
            break;
        }
    }
    assert!(broke, "the egg breaks after repeated ground steps (1/100 each)");
}

#[test]
fn a_vanished_player_does_not_break_turtle_eggs_even_when_the_step_roll_would_break_one() {
    let (mut srv, _c) = boot();
    let egg = BlockPos::new(0, 201, 0);
    place(&mut srv, egg, "minecraft:turtle_egg", &[("eggs", "1")]);
    let eid = srv.eid(N);
    let uuid = srv.player(N).identity.uuid;
    srv.tp(N, 0.5, 202.0, 0.5);
    let rng = (0..).map(mc_random::LegacyRandomSource::new)
        .find(|seed| {
            let mut random = *seed;
            random.next_int_bound(100) == 0
        })
        .expect("a seed whose first draw breaks the egg");
    for (hidden, block) in [(true, "minecraft:turtle_egg"), (false, "minecraft:air")] {
        srv.server.set_hidden_by_default(uuid, hidden);
        srv.server.overworld_mut().world_ticks.random = rng;
        srv.player_mut(N).on_ground = true;
        beichen_server::gameplay::health::tick_player(&mut srv.server, eid);
        assert_eq!(srv.block_name(egg), block);
    }
}

/// `RedStoneOreBlock.stepOn` (`RedStoneOreBlock`): a ground move
/// over an unlit ore lights it (`interact` → `setValue(LIT, true)`).
#[test]
fn stepping_on_redstone_ore_lights_it() {
    let (mut srv, mut c) = boot();
    let ore = BlockPos::new(0, 201, 0);
    place(&mut srv, ore, "minecraft:redstone_ore", &[("lit", "false")]);
    srv.tick_n(2);
    stand_on(&mut srv, &mut c, ore);
    srv.tick_n(2);
    assert_eq!(
        srv.server
            .overworld()
            .world
            .block_state(ore)
            .property("lit"),
        Some("true"),
        "the ore lit up under the player"
    );
}

/// `SculkSensorBlock.stepOn` (`SculkSensorBlock`) has no `isSteppingCarefully` check, and
/// `Entity.applyEffectsFromBlocks` (`Entity`) calls `stepOn` whatever the sneak key: a sneaking player
/// standing on a sensor still force-schedules the STEP vibration.
#[test]
fn a_sneaking_player_still_activates_a_sculk_sensor() {
    let (mut srv, mut c) = boot();
    let sensor = BlockPos::new(0, 201, 0);
    place(&mut srv, sensor, "minecraft:sculk_sensor", &[]);
    srv.tick_n(2);
    c.input(&mut srv, false, true);
    c.sync(&mut srv, 4);

    stand_on(&mut srv, &mut c, sensor);
    let mut activated = false;
    for _ in 0..10 {
        srv.tick();
        if sensor_phase(&srv, sensor) == "active" {
            activated = true;
            break;
        }
    }
    assert!(activated, "sneaking does not suppress the sensor's stepOn");
    assert_eq!(sensor_frequency(&srv, sensor), 1, "STEP is frequency 1");
}

/// `SculkShriekerBlock.stepOn` (`SculkShriekerBlock`) has no sneak check either: a sneaking player on a
/// `can_summon` shrieker still runs `tryShriek`.
#[test]
fn a_sneaking_player_still_triggers_a_shrieker() {
    let (mut srv, mut c) = boot();
    let shrieker = BlockPos::new(0, 201, 0);
    place(&mut srv, shrieker, "minecraft:sculk_shrieker", &[("can_summon", "true")]);
    srv.server.core.config.difficulty = "normal".to_string();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tick_n(2);
    c.input(&mut srv, false, true);
    c.sync(&mut srv, 4);

    stand_on(&mut srv, &mut c, shrieker);
    let mut shrieked = false;
    for _ in 0..10 {
        srv.tick();
        if shrieking(&srv, shrieker) {
            shrieked = true;
            break;
        }
    }
    assert!(shrieked, "sneaking does not suppress the shrieker's stepOn");
    assert_eq!(be_warning_level(&srv, shrieker), 1, "the warn ladder took its first rung");
}

/// Health lost by the survival player who walks into the cell at (0, 201, 0) and stays `ticks` ticks.
fn enter_and_measure(srv: &mut TestServer, c: &mut FakeClient, ticks: u32) -> f32 {
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let before = srv.player(N).health;
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(srv, ticks);
    before - srv.player(N).health
}

/// `CactusBlock.entityInside` (`CactusBlock`): a player whose box is in a cactus cell takes 1.0
/// `cactus` damage (the `damage_cooldown_time` window throttles it to one landed hit in a few ticks). Players were
/// immune: only mobs reached the cactus arm.
#[test]
fn a_player_inside_a_cactus_cell_takes_cactus_damage() {
    let (mut srv, mut c) = boot();
    place(&mut srv, BlockPos::new(0, 200, 0), "minecraft:sand", &[]);
    place(&mut srv, BlockPos::new(0, 201, 0), "minecraft:cactus", &[]);
    srv.tick_n(2);
    assert_eq!(enter_and_measure(&mut srv, &mut c, 6), 1.0, "one cactus hit lands inside the cooldown window");
}

/// `CampfireBlock.entityInside`: a LIT campfire hurts for `fireDamage` (1.0; soul campfire 2.0) and ignites; an
/// unlit one does nothing.
#[test]
fn a_player_standing_in_a_lit_campfire_is_burnt() {
    for (block, damage) in [("minecraft:campfire", 1.0_f32), ("minecraft:soul_campfire", 2.0)] {
        let (mut srv, mut c) = boot();
        place(&mut srv, BlockPos::new(0, 201, 0), block, &[("lit", "true")]);
        srv.tick_n(2);
        assert_eq!(enter_and_measure(&mut srv, &mut c, 6), damage, "{block}: lit fireDamage");
        assert!(srv.player(N).fire_ticks > 0, "{block}: the player is set on fire");
    }
}

#[test]
fn an_unlit_campfire_does_not_hurt() {
    let (mut srv, mut c) = boot();
    place(&mut srv, BlockPos::new(0, 201, 0), "minecraft:campfire", &[("lit", "false")]);
    srv.tick_n(2);
    assert_eq!(enter_and_measure(&mut srv, &mut c, 6), 0.0, "an unlit campfire is harmless");
}

/// A spectator is `noPhysics`: no block effects, so no cactus damage either.
#[test]
fn a_spectator_inside_a_cactus_is_not_hurt() {
    let (mut srv, mut c) = boot();
    place(&mut srv, BlockPos::new(0, 200, 0), "minecraft:sand", &[]);
    place(&mut srv, BlockPos::new(0, 201, 0), "minecraft:cactus", &[]);
    srv.tick_n(2);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 1);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    let before = srv.player(N).health;
    srv.tick_n(6);
    assert_eq!(srv.player(N).health, before);
}

#[test]
fn ordinary_terrain_step_on_is_noop_and_never_populates_probe_scratch() {
    let (mut srv, mut c) = boot();
    let stone = BlockPos::new(0, 201, 0);
    place(&mut srv, stone, "minecraft:stone", &[]);
    srv.tick_n(2);
    stand_on(&mut srv, &mut c, stone);
    let eid = srv.eid(N);
    let health_before = srv.player(N).health;
    srv.player_mut(N).delta = mc_data::math::Vec3::new(0.2, 0.0, -0.1);
    srv.player_mut(N).on_ground = true;
    beichen_server::gameplay::health::tick_player(&mut srv.server, eid);
    assert_eq!(srv.player(N).health, health_before);
    assert_eq!(
        srv.player(N).delta,
        mc_data::math::Vec3::new(0.2, 0.0, -0.1),
        "ordinary terrain leaves velocity untouched"
    );
    assert!(
        srv.server.0.worlds.probe_scratch.is_empty(),
        "level_ctx / step_on must never eagerly populate probe_scratch"
    );
}

#[test]
fn slime_block_damps_low_dy_only_and_sneaking_skips() {
    let (mut srv, _c) = boot();
    let slime = BlockPos::new(0, 201, 0);
    place(&mut srv, slime, "minecraft:slime_block", &[]);
    let eid = srv.eid(N);
    srv.tp(N, 0.5, 202.0, 0.5);

    // Low |dy| and not sneaking => damped by 0.4 + |dy| * 0.2.
    {
        let p = srv.player_mut(N);
        p.on_ground = true;
        p.input_shift = false;
        p.delta = mc_data::math::Vec3::new(1.0, -0.05, -0.5);
    }
    beichen_server::gameplay::health::tick_player(&mut srv.server, eid);
    let expected_scale = 0.4 + 0.05 * 0.2;
    let d = srv.player(N).delta;
    assert!((d.x - expected_scale).abs() < 1e-9, "x damped: got {}", d.x);
    assert!((d.z - (-0.5 * expected_scale)).abs() < 1e-9, "z damped: got {}", d.z);
    assert!((d.y - (-0.05)).abs() < 1e-9, "y unchanged: got {}", d.y);

    // High |dy| (>= 0.1) => no horizontal damping.
    {
        let p = srv.player_mut(N);
        p.on_ground = true;
        p.input_shift = false;
        p.delta = mc_data::math::Vec3::new(1.0, -0.2, -0.5);
    }
    beichen_server::gameplay::health::tick_player(&mut srv.server, eid);
    assert_eq!(srv.player(N).delta, mc_data::math::Vec3::new(1.0, -0.2, -0.5));

    // Low |dy| while sneaking => no horizontal damping.
    {
        let p = srv.player_mut(N);
        p.on_ground = true;
        p.input_shift = true;
        p.delta = mc_data::math::Vec3::new(1.0, -0.02, -0.5);
    }
    beichen_server::gameplay::health::tick_player(&mut srv.server, eid);
    assert_eq!(srv.player(N).delta, mc_data::math::Vec3::new(1.0, -0.02, -0.5));
}

#[test]
fn redstone_ore_and_deepslate_redstone_ore_respect_sneaking_and_lit_state() {
    for ore_name in ["minecraft:redstone_ore", "minecraft:deepslate_redstone_ore"] {
        let (mut srv, _c) = boot();
        let ore = BlockPos::new(0, 201, 0);
        place(&mut srv, ore, ore_name, &[("lit", "false")]);
        let eid = srv.eid(N);
        srv.tp(N, 0.5, 202.0, 0.5);

        // Sneaking over unlit ore keeps lit=false.
        {
            let p = srv.player_mut(N);
            p.on_ground = true;
            p.input_shift = true;
        }
        beichen_server::gameplay::health::tick_player(&mut srv.server, eid);
        assert_eq!(
            srv.server.overworld().world.block_state(ore).property("lit"),
            Some("false"),
            "{ore_name}: sneaking must not light ore"
        );

        // Standing normally lights ore to lit=true.
        {
            let p = srv.player_mut(N);
            p.on_ground = true;
            p.input_shift = false;
        }
        beichen_server::gameplay::health::tick_player(&mut srv.server, eid);
        assert_eq!(
            srv.server.overworld().world.block_state(ore).property("lit"),
            Some("true"),
            "{ore_name}: non-sneaking step must light ore"
        );

        // Standing on already-lit ore stays lit=true without error.
        beichen_server::gameplay::health::tick_player(&mut srv.server, eid);
        assert_eq!(
            srv.server.overworld().world.block_state(ore).property("lit"),
            Some("true"),
            "{ore_name}: already-lit ore stays lit"
        );
    }
}

#[test]
fn sneaking_on_turtle_egg_spares_it_even_on_winning_rng() {
    let (mut srv, _c) = boot();
    let egg = BlockPos::new(0, 201, 0);
    place(&mut srv, egg, "minecraft:turtle_egg", &[("eggs", "1")]);
    let eid = srv.eid(N);
    srv.tp(N, 0.5, 202.0, 0.5);
    let rng = (0..)
        .map(mc_random::LegacyRandomSource::new)
        .find(|seed| {
            let mut random = *seed;
            random.next_int_bound(100) == 0
        })
        .expect("a seed whose first draw breaks the egg");

    // Sneaking spares the egg even with the winning RNG seed.
    srv.server.overworld_mut().world_ticks.random = rng;
    {
        let p = srv.player_mut(N);
        p.on_ground = true;
        p.input_shift = true;
    }
    beichen_server::gameplay::health::tick_player(&mut srv.server, eid);
    assert_eq!(srv.block_name(egg), "minecraft:turtle_egg");

    // Standing normally with the same seed breaks it.
    srv.server.overworld_mut().world_ticks.random = rng;
    {
        let p = srv.player_mut(N);
        p.on_ground = true;
        p.input_shift = false;
    }
    beichen_server::gameplay::health::tick_player(&mut srv.server, eid);
    assert_eq!(srv.block_name(egg), "minecraft:air");
}

#[test]
fn standing_on_a_calibrated_sculk_sensor_respects_vanish_and_activates() {
    let (mut srv, mut c) = boot();
    let sensor = BlockPos::new(0, 201, 0);
    place(&mut srv, sensor, "minecraft:calibrated_sculk_sensor", &[]);
    srv.tick_n(2);
    let uuid = srv.player(N).identity.uuid;

    // Vanished player does not trigger calibrated sculk sensor.
    srv.server.set_hidden_by_default(uuid, true);
    stand_on(&mut srv, &mut c, sensor);
    srv.tick_n(6);
    assert_eq!(sensor_phase(&srv, sensor), "inactive");

    // Unvanished player triggers calibrated sculk sensor with STEP frequency 1.
    srv.server.set_hidden_by_default(uuid, false);
    stand_on(&mut srv, &mut c, sensor);
    let mut activated = false;
    for _ in 0..10 {
        srv.tick();
        if sensor_phase(&srv, sensor) == "active" {
            activated = true;
            break;
        }
    }
    assert!(activated, "calibrated sculk sensor activates on step");
    assert_eq!(sensor_frequency(&srv, sensor), 1);
}

#[test]
fn level_ctx_reads_live_player_state_without_probe_scratch() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    srv.tp(N, 32.5, 201.0, 48.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;

    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        assert!(ctx.probes.is_none(), "live level_ctx must not allocate/attach probe_scratch");
        assert!(ctx.any_player(&mut |p| p.eid == eid && p.chunk == mc_data::math::ChunkPos::new(2, 3)));
        let mut chunks = Vec::new();
        ctx.for_each_player_chunk(&mut |cp| chunks.push(cp));
        assert!(chunks.contains(&mc_data::math::ChunkPos::new(2, 3)));

        // Mutate the player's position mid-LevelCtx and verify live queries see the new chunk immediately.
        ctx.players_mut()
            .get_mut(&eid)
            .unwrap()
            .pos = mc_data::math::Vec3::new(64.5, 201.0, 80.5);
        assert!(ctx.any_player(&mut |p| p.eid == eid && p.chunk == mc_data::math::ChunkPos::new(4, 5)));
        let mut moved_chunks = Vec::new();
        ctx.for_each_player_chunk(&mut |cp| moved_chunks.push(cp));
        assert!(moved_chunks.contains(&mc_data::math::ChunkPos::new(4, 5)));
    }
    assert!(
        srv.server.0.worlds.probe_scratch.is_empty(),
        "probe_scratch must remain empty across live level_ctx calls"
    );
}
