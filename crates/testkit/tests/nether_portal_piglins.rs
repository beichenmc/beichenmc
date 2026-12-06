//! `NetherPortalBlock.randomTick` (`NetherPortalBlock`): a portal in the overworld, where
//! `NETHER_PORTAL_SPAWNS_PIGLINS` holds, spawns a zombified piglin when `nextInt(2000)` is under the
//! difficulty and a player is close. The piglin is spawned above the portal's support with a
//! portal cooldown of 300 (`Entity.setPortalCooldown`, `Entity`). A peaceful server
//! never spawns one (`NetherPortalBlock`).

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::access::LevelAccess;
use beichen_world::portal;
use mc_data::math::BlockPos;

const N: &str = "Portal";
const PORTAL: BlockPos = BlockPos { x: 0, y: 201, z: 0 };

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
    (srv, c)
}

/// `count` random ticks of the portal, each the way the chunk random tick calls it.
fn random_tick_portal(srv: &mut TestServer, count: u32) {
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    let state = ctx.get_block(PORTAL);
    for _ in 0..count {
        portal::nether_portal_random_tick(&mut ctx, PORTAL, state);
    }
}

/// `(x, z, portal cooldown)` of every zombified piglin in the overworld.
fn zombified_piglins(srv: &TestServer) -> Vec<(f64, f64, i32)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:zombified_piglin")
        .map(|e| (e.pos.x, e.pos.z, e.portal_cooldown))
        .collect()
}

#[test]
fn an_overworld_portal_spawns_zombified_piglins_with_a_portal_cooldown() {
    let (mut srv, mut c) = boot();
    srv.cmd("difficulty normal");
    srv.cmd("setblock 0 201 0 minecraft:nether_portal");
    c.sync(&mut srv, 2);
    // Normal difficulty: a roll of 0 or 1 out of 2000 per tick, so 20000 ticks give ~20 spawns.
    random_tick_portal(&mut srv, 20_000);
    c.sync(&mut srv, 2);
    let piglins = zombified_piglins(&srv);
    assert!(!piglins.is_empty(), "the overworld portal spawns zombified piglins");
    for (x, z, cooldown) in piglins {
        // Spawned at the block centre above the support (the portal's bottom cell), so x and z
        // are 0.5 unless the piglin has walked since; the cooldown starts at 300 and loses one a tick.
        assert!((x - 0.5).abs() <= 1.0 && (z - 0.5).abs() <= 1.0, "spawned at the portal: ({x}, {z})");
        assert!((295..=300).contains(&cooldown), "the portal cooldown is set to 300: {cooldown}");
    }
}

#[test]
fn a_peaceful_server_spawns_no_piglins_from_a_portal() {
    let (mut srv, mut c) = boot();
    srv.cmd("difficulty peaceful");
    srv.cmd("setblock 0 201 0 minecraft:nether_portal");
    c.sync(&mut srv, 2);
    random_tick_portal(&mut srv, 20_000);
    c.sync(&mut srv, 2);
    assert!(zombified_piglins(&srv).is_empty(), "peaceful: no zombified piglin from the portal");
}
