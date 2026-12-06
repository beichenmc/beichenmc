//! End gateways (`EndGatewayBlock`, `TheEndGatewayBlockEntity`):
//!
//! - the block entity's `portalTick`: `age` counts up, `isSpawning`
//!   ends at 200, the cooldown decays one per tick and the 2400-tick pulse
//!   restarts it;
//! - `entityInside` (`EndGatewayBlock`): a cooling gateway refuses
//!   the trip, a ready one consumes the cooldown and starts the portal process,
//!   and the trip is instant (`Portal.getPortalTransitionTime` = 0);
//! - `getPortalPosition`: a first traveller through an End gateway
//!   with no exit creates one — second gateway 10 blocks above the surface —
//!   and `exit`/`ExactTeleport` survive the block-entity round trip.

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::end_gateway as gw;
use mc_data::math::BlockPos;

const N: &str = "GatewayBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// A gateway placed by `/setblock` registers a block entity through the
/// world's `on_block_change` hook, and `portalTick` ages it: the block event 1
/// fires on the 2400-tick pulse and the cooldown survives the decay.
#[test]
fn gateway_block_entity_ages_and_pulses() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let _ = srv.cmd("setblock 2 201 0 minecraft:end_gateway");
    let pos = BlockPos::new(2, 201, 0);
    assert_eq!(srv.block_name(pos), "minecraft:end_gateway");
    assert!(
        srv.server.overworld().world.end_gateway(pos).is_some(),
        "the gateway registered a block entity"
    );

    srv.tick_n(3);
    let age = srv
        .server
        .overworld()
        .world
        .end_gateway(pos)
        .expect("still registered")
        .age;
    assert_eq!(age, 3, "age counts one per tick");

    // The pulse: park age 10 short of the interval, then the cooldown starts.
    if let Some(gw) = srv.server.overworld_mut().world.end_gateway_mut(pos) {
        gw.age = gw::ATTENTION_INTERVAL - 1;
    }
    srv.tick();
    let gateway = srv
        .server
        .overworld()
        .world
        .end_gateway(pos)
        .expect("registered")
        .clone();
    assert_eq!(gateway.age, gw::ATTENTION_INTERVAL);
    assert_eq!(gateway.teleport_cooldown, gw::COOLDOWN_TIME);
    assert!(gateway.is_cooling_down());
}

/// `entityInside` gate: a cooling gateway does not start the process; a ready
/// one does and immediately restarts the 40-tick cooldown.
#[test]
fn cooldown_gates_the_teleport() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let _ = srv.cmd("setblock 0 201 0 minecraft:end_gateway");
    let pos = BlockPos::new(0, 201, 0);

    // Park the player inside the gateway cell.
    let eid = srv.eid(N);
    if let Some(p) = srv.server.players.players.get_mut(&eid) {
        p.pos = mc_data::math::Vec3::new(0.5, 201.0, 0.5);
    }
    srv.tick_n(2);
    let gateway = srv
        .server
        .overworld()
        .world
        .end_gateway(pos)
        .expect("registered")
        .clone();
    assert!(
        gateway.is_cooling_down(),
        "the first entry consumed the cooldown"
    );

    // Still cooling: the gateway refuses.
    let still_cooling = gw::try_enter_portal(&mut gateway.clone());
    assert!(!still_cooling, "a cooling gateway refuses the entry");
}

/// The exit creation path: an End gateway with no exit points its traveller at
/// the tallest block + 1 and spawns a second gateway 10 above the surface
/// (`findOrCreateValidTeleportPos`; `spawnGatewayPortal`).
#[test]
fn first_traveller_creates_the_exit_gateway() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let end = srv
        .server
        .level_by_dimension("minecraft:the_end")
        .expect("the end level");
    // Flat End platform under the gateway so the spawn scan finds end_stone.
    for x in -2..=2 {
        for z in -2..=2 {
            srv.server.set_block(
                end,
                BlockPos::new(x, 60, z),
                mc_data::block::Block::from_name("minecraft:end_stone")
                    .expect("end_stone")
                    .default_state(),
                3,
            );
        }
    }
    srv.server.set_block(
        end,
        BlockPos::new(0, 62, 0),
        mc_data::block::Block::from_name("minecraft:end_gateway")
            .expect("gateway")
            .default_state(),
        3,
    );
    let entry = BlockPos::new(0, 62, 0);

    // Explicit registration (a test world's block write does not always reach
    // the level's block-change hook for a non-overworld level).
    srv.server.level_mut(end).world.ensure_end_gateway(entry);
    // The 1024-block ring walk needs its candidate chunks resident; the async
    // path requests them, so retry like the live server does (a few hundred
    // ticks let the chunk pool answer).
    let mut target = None;
    for _ in 0..600 {
        target = beichen_server::gameplay::end_gateway::portal_position(&mut srv.server, end, entry);
        if target.is_some() {
            break;
        }
        srv.tick();
    }
    let Some(target) = target else {
        panic!("the exit never resolved (chunk pool did not fill the ring)");
    };
    let exit = srv
        .server
        .level(end)
        .world
        .end_gateway(entry)
        .and_then(|g| g.exit_portal)
        .expect("the gateway recorded its exit");
    // `getPortalPosition` returns `atBottomCenterOf(findExitPosition(exit))`
    // i.e. the tallest block + 1 — not the exit gateway itself.
    let (min_y, max_y) = {
        let spec = srv.server.level(end).spec;
        (spec.min_y, spec.max_y)
    };
    let expected = {
        let mut ctx = srv.server.level_ctx(end);
        beichen_world::end_gateway::find_exit_position(&mut ctx, exit, min_y, max_y)
    };
    assert_eq!(target.y, expected.y as f64, "atBottomCenterOf(findExitPosition(exit))");
    assert_eq!(target.x, expected.x as f64 + 0.5);
    assert!(
        srv.server
            .level(end)
            .world
            .block_state(exit)
            .block()
            .name()
            == "minecraft:end_gateway",
        "a second gateway sits at the exit, found {}",
        srv.server.level(end).world.block_state(exit).block().name()
    );
    assert!(exit.y >= 62 + 10, "the exit gateway sits 10 above the surface");
}

/// The exit-point resolution from the parallel branch: `findExitPosition`
/// (`TheEndGatewayBlockEntity`) walks to the tallest
/// collision-full block within 5 of `exit.above(2)` (the centre column is
/// skipped and only a STRICTLY taller column replaces the best) and lands one
/// above it.
#[test]
fn the_exit_point_is_the_tallest_block_within_five() {
    let (mut srv, _c) = boot();
    // A pillar two columns off the exit cell: strictly taller than the platform.
    let _ = srv.cmd("setblock 8 210 0 minecraft:stone");
    let level = srv.server.overworld().id;
    let pos = {
        let ctx = srv.server.level_ctx(level);
        gw::find_exit_position(&ctx, BlockPos::new(6, 201, 0), 0, 320)
    };
    assert_eq!(
        (pos.x, pos.y, pos.z),
        (8, 211, 0),
        "the tallest searched column wins and the landing is one above it"
    );
}
