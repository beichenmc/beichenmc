//! A bee enters its hive: `Bee.BeeEnterHiveGoal` (`Bee`) calls
//! `BeehiveBlockEntity.addOccupant` (`BeehiveBlockEntity`). A bee within two blocks of its
//! hive that `wantsToEnterHive` (`Bee`) is stored as an occupant and removed from the
//! level. Entering adds no honey: the honey comes on release (`BeehiveBlockEntity`). A
//! full hive drops the bee's `hive_pos` (`Bee`), and a bee that does not want in stays out.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::beehive::{Occupant};
use mc_data::math::BlockPos;

const N: &str = "BeeBot";
const HIVE: BlockPos = BlockPos { x: 0, y: 201, z: 0 };

/// A bee two blocks from the hive's centre (0.5, 201.5, 0.5): within the entry reach.
const NEAR: (f64, f64, f64) = (0.5, 201.2, 1.2);

fn boot(time: &str) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 3);
    srv.cmd(&format!("time set {time}"));
    srv.cmd(&format!(
        "setblock {} {} {} minecraft:beehive[honey_level=0,facing=north]",
        HIVE.x, HIVE.y, HIVE.z
    ));
    srv.server.overworld_mut().world.ensure_beehive(HIVE);
    (srv, c)
}

fn occupants(srv: &TestServer) -> usize {
    srv.server.level(LevelId(0)).world.beehive(HIVE).map(|h| h.occupant_count()).unwrap_or(0)
}

fn honey(srv: &TestServer) -> i32 {
    srv.server
        .level(LevelId(0))
        .world
        .block_state(HIVE)
        .property("honey_level")
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(-1)
}

/// The live bees within four blocks of the hive (the loaded world spawns unrelated wild bees).
fn bees_near_hive(srv: &TestServer) -> usize {
    let (hx, hy, hz) = (HIVE.x as f64 + 0.5, HIVE.y as f64 + 0.5, HIVE.z as f64 + 0.5);
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:bee")
        .filter(|e| {
            let (dx, dy, dz) = (e.pos.x - hx, e.pos.y - hy, e.pos.z - hz);
            dx * dx + dy * dy + dz * dz <= 16.0
        })
        .count()
}

/// Summons a bee at the entry spot, its hive set to `HIVE`, with the given NBT extras.
fn summon_bee(srv: &mut TestServer, extra: &str) -> i32 {
    let (x, y, z) = NEAR;
    let nbt = format!("{{hive_pos:[I;{},{},{}]{extra}}}", HIVE.x, HIVE.y, HIVE.z);
    srv.summon_eid("bee", x, y, z, &nbt)
}

/// The bee's `ticks_since_pollination` (`ticksWithoutNectarSinceExitingHive`) and `hive_pos`.
fn bee_state(srv: &TestServer, eid: i32) -> Option<(i32, Option<BlockPos>)> {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid && !e.removed).and_then(|e| match &e.data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Bee { ticks_since_pollination, hive_pos, .. } => Some((*ticks_since_pollination, *hive_pos)),
            _ => None,
        },
        _ => None,
    })
}

/// A bee with nectar wants in at any time: it enters, and the hive gains no honey on entry.
#[test]
fn a_bee_with_nectar_enters_its_hive_and_the_hive_gains_no_honey() {
    let (mut srv, mut c) = boot("1000");
    let bee = summon_bee(&mut srv, ",HasNectar:1b");
    c.sync(&mut srv, 12);
    assert!(bee_state(&srv, bee).is_none(), "the bee left the level");
    assert_eq!(occupants(&srv), 1, "the hive stores the bee");
    assert_eq!(honey(&srv), 0, "entering adds no honey; release does");
}

/// Daytime, no nectar, not tired: the bee does not want in, stays put, and its tiredness counts up.
#[test]
fn a_bee_that_does_not_want_in_stays_out_and_counts_toward_tiredness() {
    let (mut srv, mut c) = boot("1000");
    let bee = summon_bee(&mut srv, "");
    c.sync(&mut srv, 12);
    assert_eq!(occupants(&srv), 0, "no entry by day without nectar");
    assert!(bees_near_hive(&srv) >= 1, "the bee stays out");
    let (ticks, hive) = bee_state(&srv, bee).expect("the bee is alive");
    assert!(ticks >= 5, "one tick counted per tick without nectar: {ticks}");
    assert_eq!(hive, Some(HIVE), "the bee keeps its hive");
}

/// The evening keeps bees in (`BEES_STAY_IN_HIVE`, the day track from 12542): a bee with no nectar
/// enters at night time.
#[test]
fn the_evening_keeps_a_nectarless_bee_in_so_it_enters() {
    let (mut srv, mut c) = boot("13000");
    summon_bee(&mut srv, "");
    c.sync(&mut srv, 12);
    assert_eq!(occupants(&srv), 1, "BEES_STAY_IN_HIVE sends it in");
}

/// Tired past 3600 ticks without nectar: a bee wants its hive even by day.
#[test]
fn a_tired_bee_goes_home_by_day() {
    let (mut srv, mut c) = boot("1000");
    let bee = summon_bee(&mut srv, "");
    // Set the tiredness directly (`ticksWithoutNectarSinceExitingHive > 3600`).
    if let Some(e) = srv.server.overworld_mut().entities.iter_mut().find(|e| e.eid == bee) {
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::Bee { ticks_since_pollination, .. } = &mut m.variant {
                *ticks_since_pollination = 3601;
            }
        }
    }
    c.sync(&mut srv, 12);
    assert_eq!(occupants(&srv), 1, "tiredness sends it in");
}

#[test]
fn remembered_sites_survive_unloaded_chunks_but_not_known_air() {
    let (mut srv, mut c) = boot("1000");
    let site = BlockPos::new(1024, 201, 0);
    let eid = srv.summon_eid("bee", NEAR.0, NEAR.1, NEAR.2,
        "{hive_pos:[I;1024,201,0],flower_pos:[I;1024,201,1]}");
    c.sync(&mut srv, 24);
    let world = &srv.server.overworld().world;
    assert!(world.loaded_block_state(site).is_none());
    assert_eq!(bee_state(&srv, eid).unwrap().1, Some(site));
    let flower = |srv: &TestServer| {
        let bee = srv.server.overworld().entities.iter().find(|e| e.eid == eid && !e.removed).unwrap();
        let EntData::Mob(m) = &bee.data else { panic!("expected mob") };
        let MobVariant::Bee { flower_pos, .. } = &m.variant else { panic!("expected bee") };
        *flower_pos
    };
    assert_eq!(flower(&srv), Some(BlockPos::new(1024, 201, 1)));
    srv.ensure_chunks(site, 1);
    srv.cmd("fill 1024 201 0 1024 201 1 minecraft:air");
    c.sync(&mut srv, 24);
    assert_eq!(bee_state(&srv, eid).unwrap().1, None);
    assert_eq!(flower(&srv), None);
}

/// A full hive (three occupants) refuses the bee and drops its `hive_pos`.
#[test]
fn a_full_hive_refuses_the_bee_and_drops_its_hive() {
    let (mut srv, mut c) = boot("1000");
    for _ in 0..3 {
        let mut nbt = mc_nbt::Compound::new();
        nbt.insert("id", mc_nbt::Tag::String("minecraft:bee".into()));
        nbt.insert("HasNectar", mc_nbt::Tag::Byte(0));
        srv.server
            .overworld_mut()
            .world
            .beehive_mut(HIVE)
            .expect("hive")
            .store_bee(Occupant { entity_nbt: nbt, ticks_in_hive: 0, min_ticks_in_hive: 600 });
    }
    let bee = summon_bee(&mut srv, ",HasNectar:1b");
    c.sync(&mut srv, 12);
    assert_eq!(occupants(&srv), 3, "a full hive takes no fourth bee");
    let (_, hive) = bee_state(&srv, bee).expect("the bee stays in the level");
    assert_eq!(hive, None, "a full hive drops the bee's hive_pos");
}
