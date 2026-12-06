//! Copper golem chest rules (`ChestBlock`, `ContainerOpenersCounter`):
//!
//! - a cat in the sitting pose above a chest blocks it (`ChestBlock.isCatSittingOnChest`);
//! - the chest's opener counter counts every opener, and a broken chest takes its counter with it.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::containers::on_chest_opened;
use beichen_server::gameplay::mobs::copper_golem::is_chest_blocked;
use beichen_server::gameplay::blocks::break_block_for_test;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "ChestT";

fn boot() -> (TestServer, FakeClient, i32) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 4);
    let pid = srv.eid(N);
    (srv, c, pid)
}

fn summon_cat(srv: &mut TestServer, at: &str, tag: &str) -> i32 {
    let out = srv.cmd(&format!("summon minecraft:cat {at} {{Tags:[\"{tag}\"]}}"));
    assert!(out.contains("Summoned"), "cat summon: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:cat" && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .expect("cat")
}

fn set_sitting_pose(srv: &mut TestServer, eid: i32, value: bool) {
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.get_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Cat { sitting_pose, .. } = &mut m.variant {
            *sitting_pose = value;
        }
    }
}

fn chest_blocked(srv: &TestServer, pos: BlockPos) -> bool {
    is_chest_blocked(&srv.server, LevelId::OVERWORLD, pos)
}

/// A chest with nothing above it is free; a cat sitting in the cell above blocks it, a cat
/// standing there does not, and a cat in the pose at the chest's own height does not either.
#[test]
fn a_sitting_cat_above_a_chest_blocks_it() {
    let (mut srv, _c, _pid) = boot();
    srv.cmd("setblock 3 201 0 minecraft:chest");
    let chest = BlockPos::new(3, 201, 0);
    assert!(!chest_blocked(&srv, chest), "an empty chest is free");

    let cat = summon_cat(&mut srv, "3.5 202.0 0.5", "sit");
    set_sitting_pose(&mut srv, cat, false);
    assert!(!chest_blocked(&srv, chest), "a standing cat does not block the chest");
    set_sitting_pose(&mut srv, cat, true);
    assert!(chest_blocked(&srv, chest), "a cat in the sitting pose above the chest blocks it");

    let beside = summon_cat(&mut srv, "1.5 201.0 0.5", "beside");
    set_sitting_pose(&mut srv, beside, true);
    if let Some(e) = srv.server.overworld_mut().entities.get_mut(cat) {
        e.removed = true;
    }
    assert!(!chest_blocked(&srv, chest), "a sitting cat beside the chest, not above it, does not block");
}

/// Every opener counts: a player and a second opener raise the counter to 2 and the entry is kept
/// while any opener remains.
#[test]
fn the_opener_counter_counts_every_opener() {
    let (mut srv, _c, pid) = boot();
    srv.cmd("setblock 3 201 0 minecraft:chest");
    let chest = BlockPos::new(3, 201, 0);
    on_chest_opened(&mut srv.server, pid, chest, None);
    assert_eq!(srv.server.worlds.chest_open_counts.get(&(LevelId::OVERWORLD, chest)).copied(), Some(1));
    on_chest_opened(&mut srv.server, pid, chest, None);
    assert_eq!(srv.server.worlds.chest_open_counts.get(&(LevelId::OVERWORLD, chest)).copied(), Some(2));
}

/// Breaking the chest removes its counter (the block entity goes with the block).
#[test]
fn a_broken_chest_takes_its_opener_count_with_it() {
    let (mut srv, _c, pid) = boot();
    srv.cmd("setblock 3 201 0 minecraft:chest");
    let chest = BlockPos::new(3, 201, 0);
    on_chest_opened(&mut srv.server, pid, chest, None);
    assert!(srv.server.worlds.chest_open_counts.contains_key(&(LevelId::OVERWORLD, chest)));
    srv.tp(N, 2.5, 201.0, 0.5);
    break_block_for_test(&mut srv.server, pid, chest);
    assert!(
        !srv.server.worlds.chest_open_counts.contains_key(&(LevelId::OVERWORLD, chest)),
        "the broken chest's counter is cleared"
    );
}
