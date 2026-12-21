//! A bee flies to its hive: `Bee.BeeGoToHiveGoal` (`Bee`) paths on the flying navigation,
//! and `Bee.BeeLocateHiveGoal` (`Bee`) finds a bee home with room within 20 blocks when
//! the bee has none. A bee enters once it is within two blocks (`BeeEnterHiveGoal`). A hive 48 or more
//! blocks away is not approached (`Bee.isTooFarAway`, `Bee`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "ApproachBot";
const HIVE: BlockPos = BlockPos { x: 8, y: 201, z: 0 };

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
    srv.ensure_chunks(BlockPos::new(16, 200, 0), 4);
    (srv, c)
}

fn place_hive(srv: &mut TestServer, at: BlockPos) {
    let out = srv.cmd(&format!(
        "setblock {} {} {} minecraft:beehive[honey_level=0,facing=north]",
        at.x, at.y, at.z
    ));
    assert!(!out.contains("Failed"), "beehive setblock: {out}");
    srv.server.overworld_mut().world.ensure_beehive(at);
}

fn occupants(srv: &TestServer, at: BlockPos) -> usize {
    srv.server.level(LevelId(0)).world.beehive(at).map(|h| h.occupant_count()).unwrap_or(0)
}
/// The live bee's position and `hive_pos`, if it is still in the level.
fn live_bee(srv: &TestServer) -> Option<(f64, Option<BlockPos>)> {
    srv.server.overworld().entities.iter().filter(|e| !e.removed && e.kind.type_name() == "minecraft:bee").find_map(
        |e| match &e.data {
            EntData::Mob(m) => match &m.variant {
                MobVariant::Bee { hive_pos, .. } => Some((e.pos.x, *hive_pos)),
                _ => None,
            },
            _ => None,
        },
    )
}

/// Summons a nectar-carrying bee at the spawn spot, with `extra` NBT (for example `hive_pos`).
fn summon_nectar_bee(srv: &mut TestServer, extra: &str) {
    let out = srv.cmd(&format!("summon minecraft:bee 0.5 201.2 0.5 {{HasNectar:1b{extra}}}"));
    assert!(out.contains("Summoned"), "summon bee: {out}");
}

/// Ticks up to `budget` ticks, returning the first tick at which `done` holds.
fn tick_until(srv: &mut TestServer, budget: u32, mut done: impl FnMut(&TestServer) -> bool) -> Option<u32> {
    for t in 1..=budget {
        srv.tick();
        if done(srv) {
            return Some(t);
        }
    }
    None
}

/// A bee with its hive recorded flies eight blocks to it and enters.
#[test]
fn a_bee_with_a_known_hive_flies_there_and_enters() {
    let (mut srv, mut c) = boot();
    place_hive(&mut srv, HIVE);
    c.sync(&mut srv, 2);
    summon_nectar_bee(&mut srv, ",hive_pos:[I;8,201,0]");
    let entered = tick_until(&mut srv, 1500, |s| occupants(s, HIVE) == 1);
    let entered = entered.expect("the bee flew to its hive and entered within 1500 ticks");
    assert!(entered > 20, "eight blocks take real flight time, not an instant entry: entered at {entered}");
    assert!(live_bee(&srv).is_none(), "the entered bee left the level");
}

/// A bee with no hive looks for one within 20 blocks, takes it, and enters.
#[test]
fn a_bee_with_no_hive_locates_one_and_enters() {
    let (mut srv, mut c) = boot();
    place_hive(&mut srv, HIVE);
    c.sync(&mut srv, 2);
    summon_nectar_bee(&mut srv, "");
    let (_, hive_before) = live_bee(&srv).expect("the bee is alive");
    assert_eq!(hive_before, None, "the bee starts with no hive");
    let entered = tick_until(&mut srv, 1500, |s| occupants(s, HIVE) == 1);
    assert!(entered.is_some(), "the bee found the hive through the POI index and entered");
}

/// A hive 50 blocks away is beyond the 48-block limit: the bee does not approach it.
#[test]
fn a_hive_48_or_more_blocks_away_is_not_approached() {
    let (mut srv, mut c) = boot();
    let far = BlockPos::new(80, 201, 0);
    srv.ensure_chunks(BlockPos::new(80, 200, 0), 2);
    place_hive(&mut srv, far);
    c.sync(&mut srv, 2);
    summon_nectar_bee(&mut srv, ",hive_pos:[I;80,201,0]");
    for _ in 0..100 {
        srv.tick();
    }
    assert_eq!(occupants(&srv, far), 0, "a hive well beyond 48 blocks is never entered");
    let (x, _) = live_bee(&srv).expect("the bee stays in the level");
    // Idle BeeWanderGoal can drift a few blocks randomly, so assert it stays
    // far from approaching the distant hive (no directed flight toward x=80).
    assert!(x < 16.0, "the bee did not fly toward the far hive: x = {x}");
}
