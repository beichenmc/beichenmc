//! The entity-tick gate is the chunk's simulation ticket level, not the
//! player distance computed per entity.
//!
//! Vanilla anchors:
//! - `DistanceManager.getPlayerTicketLevel` (`DistanceManager`)
//!   puts each player's `PLAYER_SIMULATION` ticket at
//!   `ENTITY_TICKING_LEVEL − simulationDistance`, and `ChunkTracker`
//!   (`ChunkTracker`) raises the level by one per Chebyshev chunk,
//!   so a chunk is entity-ticking (`ChunkLevel.isEntityTicking`,
//!   `ChunkLevel`) exactly within `simulation_distance` chunks of a
//!   player.
//! - `ServerLevel.tick`'s entity loop gates on
//!   `ServerPlayer || chunkMap.getDistanceManager().inEntityTickingRange(
//!   entity.chunkPosition().pack())` (`ServerLevel`), so a chunk
//!   loaded between the simulation and view radii is `Full` but its entities
//!   do not tick.
//! - The other simulating ticket types (`crate::world::tickets`): `FORCED`
//!   (`/forceload`, `TicketStorage`) at level 31,
//!   `PORTAL` at 30, `ENDER_PEARL` at 31 and `DRAGON` at 24 with a 9-chunk
//!   radius (`EnderFight`) — each makes its own chunk tick entities
//!   even with no player in range.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::ChunkPos;

/// View 6, simulation 3: chunk 2 (x 40) ticks, chunk 5 (x 80) is loaded and
/// must stay frozen. Before the gate the far arrow kept falling.
#[test]
fn entities_beyond_simulation_distance_stay_frozen() {
    let mut srv = TestServer::new().expect("boot");
    srv.server.core.config.view_distance = 6;
    srv.server.core.config.simulation_distance = 3;
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, "SimDist");
    // The harness pins the platform chunks with `/forceload` (chunks -1..1),
    // which is a FORCED ticket and therefore *does* tick entities. Move the
    // player onto the platform so the reference point of the simulation
    // square is unambiguous: chunk 0.
    srv.tp("SimDist", 0.5, 201.0, 0.5);
    srv.cmd("kill @e[tag=sd]");
    srv.cmd("summon minecraft:arrow 40.5 206.5 0.5 {Tags:[\"sd\",\"near\"],Motion:[0.0,0.1,0.0]}");
    srv.cmd("summon minecraft:arrow 80.5 206.5 0.5 {Tags:[\"sd\",\"far\"],Motion:[0.0,0.1,0.0]}");
    srv.tick_n(3);
    let near = srv.cmd("data get entity @e[tag=near,limit=1] Pos");
    let far = srv.cmd("data get entity @e[tag=far,limit=1] Pos");
    assert!(
        !near.contains(", 206.5d, 0.5d]"),
        "chunk 2 is inside the simulation distance and must tick: {near}"
    );
    assert_eq!(
        far, "Arrow has the following entity data: [80.5d, 206.5d, 0.5d]",
        "chunk 5 is loaded but outside the simulation distance"
    );
}

/// The gate is chunk-based, not a plain block radius — it is Chebyshev in
/// chunks from the player's chunk (`ChunkTracker.computeLevelFromNeighbor`).
/// With the player in chunk 0 and simulation 3, chunk 3 (x 48..63) is the last
/// entity-ticking chunk and chunk 4 (x 64..79) is one past it, even though
/// chunk 4's near edge is only 64 blocks away.
#[test]
fn the_gate_is_chebyshev_in_chunks() {
    let mut srv = TestServer::new().expect("boot");
    srv.server.core.config.view_distance = 6;
    srv.server.core.config.simulation_distance = 3;
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, "SimDistEdge");
    srv.tp("SimDistEdge", 0.5, 201.0, 0.5);
    // Chunk loads are wall-clock io. Wait for chunks 2..=4 to be resident before the arrows are summoned into them (the
    // same residency wait as the platform setup at line 124).
    srv.ensure_chunks(mc_data::math::BlockPos::new(56, 200, 0), 1);
    srv.cmd("kill @e[tag=se]");
    // x 49 is the second block of chunk 3 (3 chunks east of chunk 0).
    srv.cmd("summon minecraft:arrow 49.5 206.5 0.5 {Tags:[\"se\",\"in\"],Motion:[0.0,0.1,0.0]}");
    // x 65 is the second block of chunk 4 (4 chunks east) — 65 blocks out.
    srv.cmd("summon minecraft:arrow 65.5 206.5 0.5 {Tags:[\"se\",\"out\"],Motion:[0.0,0.1,0.0]}");
    srv.tick_n(3);
    let inside = srv.cmd("data get entity @e[tag=in,limit=1] Pos");
    let outside = srv.cmd("data get entity @e[tag=out,limit=1] Pos");
    assert!(
        !inside.contains(", 206.5d, 0.5d]"),
        "chunk 3 is the last chunk inside simulation 3: {inside}"
    );
    assert_eq!(
        outside, "Arrow has the following entity data: [65.5d, 206.5d, 0.5d]",
        "chunk 4 is one past the simulation distance"
    );
}

/// `simulation_distance = 1`: only the 3×3 chunks around the player's chunk
/// tick. A chunk 2 away is loaded (view 4) and frozen.
#[test]
fn simulation_distance_one_ticks_only_the_nine_chunks() {
    let mut srv = TestServer::new().expect("boot");
    srv.server.core.config.view_distance = 4;
    srv.server.core.config.simulation_distance = 1;
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, "SimDistOne");
    srv.cmd("kill @e[tag=s1]");
    srv.cmd("summon minecraft:arrow 17.5 206.5 0.5 {Tags:[\"s1\",\"edge\"],Motion:[0.0,0.1,0.0]}");
    srv.cmd("summon minecraft:arrow 33.5 206.5 0.5 {Tags:[\"s1\",\"past\"],Motion:[0.0,0.1,0.0]}");
    srv.tick_n(3);
    let edge = srv.cmd("data get entity @e[tag=edge,limit=1] Pos");
    let past = srv.cmd("data get entity @e[tag=past,limit=1] Pos");
    assert!(
        !edge.contains(", 206.5d, 0.5d]"),
        "chunk 1 is inside simulation 1: {edge}"
    );
    assert_eq!(
        past, "Arrow has the following entity data: [33.5d, 206.5d, 0.5d]",
        "chunk 2 is outside simulation 1"
    );
}

/// `TicketType.FORCED` (`TicketStorage.updateChunkForced`) is a level
/// 31 ticket, so a `/forceload`ed chunk ticks its entities with no player in
/// range at all. The control is the same setup without the forceload.
#[test]
fn a_forceloaded_chunk_ticks_entities_without_a_player() {
    let mut srv = TestServer::new().expect("boot");
    srv.server.core.config.view_distance = 2;
    srv.server.core.config.simulation_distance = 1;
    srv.setup_platform();
    srv.cmd("kill @e[tag=fl]");
    // Chunk 5 (x 80) is far outside both radii; the platform under it needs
    // a floor so the arrow does not fall through the world.
    srv.ensure_chunks(mc_data::math::BlockPos::new(80, 200, 0), 1);
    srv.cmd("fill 65 199 -15 95 199 15 minecraft:bedrock");
    srv.cmd("summon minecraft:arrow 80.5 206.5 0.5 {Tags:[\"fl\"],Motion:[0.0,0.1,0.0]}");
    srv.tick_n(3);
    let frozen = srv.cmd("data get entity @e[tag=fl,limit=1] Pos");
    assert_eq!(
        frozen, "Arrow has the following entity data: [80.5d, 206.5d, 0.5d]",
        "control: nothing loads chunk 5 for simulation, so the arrow is frozen"
    );
    srv.cmd("forceload add 80 0");
    srv.tick_n(3);
    let ticking = srv.cmd("data get entity @e[tag=fl,limit=1] Pos");
    assert!(
        !ticking.contains(", 206.5d, 0.5d]"),
        "a FORCED ticket ticks the chunk's entities: {ticking}"
    );
    // `/forceload remove` drops the ticket and the entity freezes again.
    let before = srv.cmd("data get entity @e[tag=fl,limit=1] Pos");
    srv.cmd("forceload remove 80 0");
    srv.tick_n(3);
    let after = srv.cmd("data get entity @e[tag=fl,limit=1] Pos");
    assert_eq!(
        before, after,
        "with the FORCED ticket gone the arrow stops moving again"
    );
}

/// The ticket map is queried once per chunk, not once per entity: the level's
/// snapshot answers `is_entity_ticking` and the two chunk lists, and moving a
/// player moves the square.
#[test]
fn the_ticket_snapshot_tracks_the_players_chunk() {
    let mut srv = TestServer::new().expect("boot");
    srv.server.core.config.view_distance = 4;
    srv.server.core.config.simulation_distance = 2;
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, "SimDistMap");
    srv.tp("SimDistMap", 0.5, 201.0, 0.5);
    srv.tick();
    let world = &srv.server.overworld().world;
    assert!(world.is_entity_ticking(ChunkPos::new(0, 0)));
    assert!(world.is_entity_ticking(ChunkPos::new(2, 2)));
    // Level 31 is the last entity-ticking level, 32 the last block-ticking
    // one (`ChunkLevel`).
    assert_eq!(world.tickets().level(ChunkPos::new(2, 2)), 31);
    assert!(!world.is_entity_ticking(ChunkPos::new(3, 0)));
    assert_eq!(world.tickets().level(ChunkPos::new(3, 0)), 32);
    assert!(world.should_tick_blocks_at(ChunkPos::new(3, 0)));
    assert!(!world.should_tick_blocks_at(ChunkPos::new(4, 0)));
    // Moving the player 10 chunks east moves the entity-ticking square with
    // them; the chunks that only the player covered stop ticking. (Chunks
    // -1..1 stay entity-ticking: the harness `/forceload`s the platform, and a
    // FORCED ticket is level 31 on its own.)
    srv.tp("SimDistMap", 160.5, 201.0, 0.5);
    srv.tick();
    let world = &srv.server.overworld().world;
    assert!(world.is_entity_ticking(ChunkPos::new(10, 0)));
    assert!(world.is_entity_ticking(ChunkPos::new(12, 2)));
    assert!(!world.is_entity_ticking(ChunkPos::new(2, 2)));
    assert!(!world.should_tick_blocks_at(ChunkPos::new(3, 0)));
}

/// The ticket snapshot is published in the `PLAYER_TICK` phase, ahead of every
/// reader this tick, and survives `/tick freeze` (which drops the block-tick
/// sections, not this one). A freeze must not silently keep a stale square.
#[test]
fn the_ticket_refresh_runs_ahead_of_the_readers() {
    let srv = TestServer::new().expect("boot");
    let phases: Vec<u8> = srv
        .server
        .core.systems
        .iter()
        .map(|s| s.phase)
        .collect();
    assert!(
        beichen_server::tickrate::frozen_skips(beichen_server::tick::phase::SCHEDULED_TICKS),
        "the block-tick sections are skipped while frozen"
    );
    assert!(
        !beichen_server::tickrate::frozen_skips(beichen_server::tick::phase::PLAYER_TICK),
        "player updates (and so the ticket pass) run while frozen"
    );
    let first_sched = phases
        .iter()
        .position(|&p| p == beichen_server::tick::phase::SCHEDULED_TICKS)
        .expect("a scheduled-tick system is registered");
    let first_entities = phases
        .iter()
        .position(|&p| p == beichen_server::tick::phase::ENTITIES)
        .expect("an entity system is registered");
    assert!(
        first_sched < first_entities,
        "the ticket pass precedes the entity loop"
    );
}

/// Boot with `beichen.spectators.chunk-loading: vanilla` (the `test-spectators-vanilla` fixture). The three rule tests
/// below run under that knob; `TestServer::new()` is the default `paper` knob.
fn boot_vanilla_knob() -> TestServer {
    let profiles = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
    TestServer::with_profile_dir("test-spectators-vanilla", profiles).expect("boot fixture")
}

/// `ChunkMap.skipPlayer` (`ChunkMap`) with `updatePlayerStatus`: while
/// `spectators_generate_chunks` is off a spectator is an ignored player and adds NO `PLAYER_SIMULATION` ticket, so the
/// chunks around a lone far spectator are never loaded or entity-ticked. Turning the rule back on tracks it again.
#[test]
fn a_lone_spectator_loads_nothing_while_spectators_generate_chunks_is_off() {
    let mut srv = boot_vanilla_knob();
    srv.server.core.config.view_distance = 2;
    srv.server.core.config.simulation_distance = 2;
    srv.setup_platform();
    let _ghost = FakeClient::connect(&mut srv, "Ghost");
    srv.cmd("gamerule spectators_generate_chunks false");
    srv.cmd("gamemode spectator Ghost");
    srv.tp("Ghost", 800.5, 201.0, 0.5);
    let far = ChunkPos::new(50, 0);
    srv.tick_n(60);
    assert!(srv.server.overworld().world.chunk(far).is_none(), "a spectator with the rule off adds no ticket: nothing loads");
    assert!(!srv.server.overworld().world.is_entity_ticking(far), "and nothing entity-ticks");
    srv.cmd("gamerule spectators_generate_chunks true");
    srv.tick_until("the spectator's chunk loads", 600, move |s| s.overworld().world.chunk(far).is_some());
    srv.tick_n(2);
    assert!(srv.server.overworld().world.is_entity_ticking(far), "with the rule on the spectator tickets its chunk");
}

/// The default `paper` knob (`beichen.spectators.chunk-loading`) keeps the pre-M2 behaviour: a lone spectator with the
/// rule off still loads and entity-ticks its view, as it did before `ChunkMap.skipPlayer` was ported.
#[test]
fn a_lone_spectator_loads_its_view_under_the_default_paper_knob() {
    let mut srv = TestServer::new().expect("boot");
    assert_eq!(srv.server.core.knobs.beichen.spectators.chunk_loading, beichen_paper::SpectatorChunkLoading::Paper);
    srv.server.core.config.view_distance = 2;
    srv.server.core.config.simulation_distance = 2;
    srv.setup_platform();
    let _ghost = FakeClient::connect(&mut srv, "Ghost");
    srv.cmd("gamerule spectators_generate_chunks false");
    srv.cmd("gamemode spectator Ghost");
    srv.tp("Ghost", 800.5, 201.0, 0.5);
    let far = ChunkPos::new(50, 0);
    srv.tick_until("the spectator's chunk loads", 600, move |s| s.overworld().world.chunk(far).is_some());
    srv.tick_n(2);
    assert!(
        srv.server.overworld().world.is_entity_ticking(far),
        "paper knob: the spectator tickets its chunk with the rule off"
    );
}

/// A survival player's own `PLAYER_SIMULATION` ticket is unaffected by a spectator standing on the same chunk while the
/// rule is off: the chunk loads and entity-ticks for the survival player alone.
#[test]
fn a_spectator_beside_a_survival_player_keeps_that_players_chunks() {
    let mut srv = boot_vanilla_knob();
    srv.server.core.config.view_distance = 2;
    srv.server.core.config.simulation_distance = 2;
    srv.setup_platform();
    let _ghost = FakeClient::connect(&mut srv, "Ghost");
    let _alive = FakeClient::connect(&mut srv, "Alive");
    srv.cmd("gamerule spectators_generate_chunks false");
    srv.cmd("gamemode spectator Ghost");
    srv.cmd("gamemode survival Alive");
    srv.tp("Ghost", 800.5, 201.0, 0.5);
    srv.tp("Alive", 800.5, 201.0, 0.5);
    let far = ChunkPos::new(50, 0);
    srv.tick_until("the survival player's chunk loads", 600, move |s| s.overworld().world.chunk(far).is_some());
    srv.tick_n(2);
    assert!(srv.server.overworld().world.is_entity_ticking(far), "the survival player still tickets its chunk");
}

/// A runtime game-mode or rule change re-evaluates the spectator's ticket on the next tick (`ChunkMap.move` runs
/// `skipPlayer` again, `ChunkMap`): a survival player that turns spectator drops its ticket, and turning
/// back to survival or flipping the rule on restores it.
#[test]
fn a_gamemode_or_rule_change_moves_the_spectator_ticket_at_runtime() {
    let mut srv = boot_vanilla_knob();
    srv.server.core.config.view_distance = 2;
    srv.server.core.config.simulation_distance = 2;
    srv.setup_platform();
    let _mover = FakeClient::connect(&mut srv, "Mover");
    srv.cmd("gamerule spectators_generate_chunks false");
    srv.cmd("gamemode survival Mover");
    srv.tp("Mover", 800.5, 201.0, 0.5);
    let far = ChunkPos::new(50, 0);
    srv.tick_until("the survival chunk loads", 600, move |s| s.overworld().world.chunk(far).is_some());
    srv.tick_n(2);
    assert!(srv.server.overworld().world.is_entity_ticking(far), "control: a survival player tickets its chunk");
    srv.cmd("gamemode spectator Mover");
    srv.tick_n(2);
    assert!(!srv.server.overworld().world.is_entity_ticking(far), "a spectator with the rule off drops its ticket");
    srv.cmd("gamemode survival Mover");
    srv.tick_n(2);
    assert!(srv.server.overworld().world.is_entity_ticking(far), "back in survival the ticket returns");
    srv.cmd("gamemode spectator Mover");
    srv.cmd("gamerule spectators_generate_chunks true");
    srv.tick_n(2);
    assert!(srv.server.overworld().world.is_entity_ticking(far), "with the rule back on a spectator tickets again");
}

/// Cost probe for the spectator ticket: 30 spectators spread 17 chunks apart, under each `beichen.spectators.chunk-loading`
/// value with the rule off and then on. Prints the loaded chunks in each spectator's 5x5 box and the entity-ticking chunk
/// count. Run with `-- --ignored --nocapture`.
#[test]
#[ignore = "measurement probe: prints the chunk footprint of 30 spectators"]
fn thirty_spectators_chunk_footprint() {
    for (knob, rule) in [("paper", "false"), ("paper", "true"), ("vanilla", "false"), ("vanilla", "true")] {
        let mut srv = if knob == "vanilla" { boot_vanilla_knob() } else { TestServer::new().expect("boot") };
        srv.server.core.config.max_players = 64;
        srv.server.core.config.view_distance = 2;
        srv.server.core.config.simulation_distance = 2;
        srv.setup_platform();
        srv.cmd(&format!("gamerule spectators_generate_chunks {rule}"));
        let mut clients = Vec::new();
        let mut centers = Vec::new();
        for i in 0..30 {
            let name = format!("Ghost{i:02}");
            let x = 800.5 + 272.0 * i as f64;
            clients.push(FakeClient::connect(&mut srv, &name));
            srv.cmd(&format!("gamemode spectator {name}"));
            srv.tp(&name, x, 201.0, 0.5);
            centers.push(ChunkPos::new((x as i32) >> 4, 0));
        }
        srv.tick_n(200);
        let world = &srv.server.overworld().world;
        let mut loaded = std::collections::BTreeSet::new();
        for c in &centers {
            for dx in -2..=2 {
                for dz in -2..=2 {
                    let cp = ChunkPos::new(c.x + dx, c.z + dz);
                    if world.chunk(cp).is_some() {
                        loaded.insert((cp.x, cp.z));
                    }
                }
            }
        }
        eprintln!(
            "chunk-loading={knob} spectators_generate_chunks={rule}: 30 spectators, loaded chunks in their boxes {}, entity-ticking chunks {}",
            loaded.len(),
            world.tickets().entity_ticking().len()
        );
        drop(clients);
    }
}
