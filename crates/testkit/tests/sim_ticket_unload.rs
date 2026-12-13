//! A chunk inside the player's `PLAYER_SIMULATION` radius but outside the player's view stays loaded
//! and entity-ticking past the 200-tick unviewed grace of the port's unload sweep (`World::tick`).
//! Vanilla's `PLAYER_SIMULATION` ticket has timeout 0 (`TicketType`), so the chunk stays at
//! level <= 33 (`ChunkLevel.isLoaded`) for as long as the player is in the level.
//!
//! Geometry: view distance 2 (the tracked view reaches Chebyshev 3 from the player, see
//! `TrackingView::for_each`), simulation distance 4. The test chunk sits 4 chunks east of the
//! player: outside the view, inside the simulation radius (level 27 + 4 = 31).
//!
//! Both chunks carry a y = 71 checkerboard of cacti on stone and sand. Growth is asserted through
//! `srv.tick()` alone: the scheduled random-tick pass must age cacti in the viewed control and in
//! the simulation-radius chunk.
//!
//! The sim-radius chunk is installed through `on_io_resp` only, with no `request_load`: a request
//! queues a region read whose response would overwrite the installed chunk with the region's empty
//! fallback (`World::on_io_resp` installs every `Loaded` unconditionally).

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::chunkio::IoResp;
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::HeightRange;
use mc_world::Chunk;

const BOT: &str = "SimBot";
/// The player's chunk: in view, the control.
const PLAYER: ChunkPos = ChunkPos { x: 0, z: 0 };
/// Four chunks east of the player: outside the view, inside the simulation radius.
const SIM_ONLY: ChunkPos = ChunkPos { x: 4, z: 0 };
/// The unviewed-tick grace of the port's sweep (`World::tick`, `unviewed_ticks > 200`).
const GRACE_TICKS: usize = 200;

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

/// Cacti at `y = 71` on a checkerboard over the chunk. A cactus breaks when a horizontal neighbour
/// is solid (`CactusBlock.canSurvive`), so no two cacti share a side.
fn cactus_positions(cp: ChunkPos) -> Vec<BlockPos> {
    let mut out = Vec::new();
    for dx in 0..16 {
        for dz in 0..16 {
            if (dx + dz) % 2 == 0 {
                out.push(BlockPos::new(cp.x * 16 + dx, 71, cp.z * 16 + dz));
            }
        }
    }
    out
}

/// Stone at 69 and sand at 70 under each cactus, so the sand does not fall.
fn plant_cacti(set: &mut dyn FnMut(BlockPos, BlockState), cp: ChunkPos) {
    for pos in cactus_positions(cp) {
        set(BlockPos::new(pos.x, 69, pos.z), named("minecraft:stone"));
        set(BlockPos::new(pos.x, 70, pos.z), named("minecraft:sand"));
        set(pos, named("minecraft:cactus"));
    }
}

fn cactus_age(srv: &TestServer, cp: ChunkPos) -> u32 {
    cactus_positions(cp)
        .into_iter()
        .map(|pos| {
            srv.server
                .overworld()
                .world
                .block_state(pos)
                .property("age")
                .and_then(|a| a.parse::<u32>().ok())
                .unwrap_or(0)
        })
        .sum()
}

#[test]
fn simulation_radius_chunk_outside_the_view_stays_loaded_and_ticking_past_the_grace() {
    let mut srv = TestServer::new().expect("boot");
    srv.server.core.config.view_distance = 2;
    srv.server.core.config.simulation_distance = 4;
    srv.setup_platform();

    // Join first (the handshake is real I/O; see halo_chunk_inert). The player's own chunk is
    // loaded by the join's spawn area, so the control cacti can be placed there.
    let mut client = FakeClient::connect(&mut srv, BOT);
    client.sync(&mut srv, 20);
    assert!(srv.server.players.players.values().any(|_| true), "the bot joined");
    srv.tp(BOT, f64::from(PLAYER.x * 16) + 8.5, 70.0, f64::from(PLAYER.z * 16) + 8.5);
    for _ in 0..64 {
        srv.tick();
        if srv.server.overworld().world.is_entity_ticking(PLAYER) {
            break;
        }
    }
    assert!(srv.server.overworld().world.is_entity_ticking(PLAYER), "the player's ticket covers its own chunk");

    // Control: cacti in the player's (viewed) chunk.
    {
        let world = &mut srv.server.overworld_mut().world;
        plant_cacti(&mut |p, s| {
            world.set_block(p, s);
        }, PLAYER);
    }

    // The simulation-radius chunk: installed unviewed, with no read queued for it.
    let mut sim = Chunk::new(SIM_ONLY, HeightRange::OVERWORLD);
    plant_cacti(&mut |p, s| {
        sim.set_block(p, s);
    }, SIM_ONLY);
    srv.server.overworld_mut().world.on_io_resp(IoResp::Loaded { sky_top: None, pos: SIM_ONLY, chunk: Some(sim), error: None });
    assert!(srv.server.overworld().world.chunk(SIM_ONLY).is_some(), "the chunk is resident");
    assert!(
        srv.server.overworld().world.tickets().is_entity_ticking(SIM_ONLY),
        "the player's simulation ticket covers the chunk (level {})",
        srv.server.overworld().world.tickets().level(SIM_ONLY)
    );

    // Well past the 200-tick grace, with the chunk unviewed the whole time. Every tick: loaded and in
    // the entity-ticking set (what the random-tick pass and the entity tick iterate).
    let ticks = GRACE_TICKS + 60;
    for t in 0..ticks {
        srv.tick();
        assert!(
            srv.server.overworld().world.chunk(SIM_ONLY).is_some(),
            "the simulation-radius chunk is unloaded at tick {t} (PLAYER_SIMULATION has timeout 0)"
        );
        assert!(
            srv.server.overworld().world.tickets().is_entity_ticking(SIM_ONLY),
            "the simulation-radius chunk stopped ticking at tick {t}"
        );
    }
    assert!(srv.server.overworld().world.is_ticking(SIM_ONLY), "resident at Full: its ticks run");

    // Growth through srv.tick() alone: both chunks' cacti are aged by the scheduled random-tick pass.
    let control = cactus_age(&srv, PLAYER);
    let sim_age = cactus_age(&srv, SIM_ONLY);
    eprintln!("sim test: {ticks} ticks, control age {control}, sim-radius age {sim_age}");
    assert!(control > 0, "control: the viewed chunk's cacti are randomly ticked by srv.tick() ({control})");
    assert!(sim_age > 0, "the simulation-radius chunk's cacti are randomly ticked by srv.tick() ({sim_age})");
}
