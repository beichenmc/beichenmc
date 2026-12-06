//! `Enderman.requiresCustomPersistence` (`Enderman`) is `getCarriedBlock() != null`, so a carrying enderman is
//! persistent through `mobs::is_persistent` while it carries. Vanilla's pickup and place (`Enderman`,
//! ) never write `PersistenceRequired`: a name-tagged enderman keeps the persistence its name tag gave it after it
//! sets a block down, and it is not made persistent by carrying alone.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::{self, enderman};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "EndPersist";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // No natural endermen or despawn passes while the test runs.
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("fill -4 200 -4 8 200 4 minecraft:stone");
    srv.cmd("fill -4 201 -4 8 201 4 minecraft:air");
    srv.cmd("setblock 8 201 0 minecraft:grass_block");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    (srv, c)
}

fn persistence_required(srv: &TestServer, eid: i32) -> bool {
    match &srv.server.entity_of(eid).expect("enderman").data {
        EntData::Mob(m) => m.persistence_required,
        _ => panic!("not a mob"),
    }
}

fn carrying(srv: &TestServer, eid: i32) -> bool {
    match &srv.server.entity_of(eid).expect("enderman").data {
        EntData::Mob(m) => matches!(&m.variant, MobVariant::Enderman { carried: Some(_), .. }),
        _ => panic!("not a mob"),
    }
}

fn is_persistent(srv: &TestServer, eid: i32) -> bool {
    let e = srv.server.entity_of(eid).expect("enderman");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    mobs::is_persistent(e, m)
}

/// A name-tagged enderman (`Mob.setPersistenceRequired`, `interact.rs` name-tag path) picks up a block and sets it down:
/// the place does not clear the persistence the name tag gave it, so it stays out of `removeWhenFarAway` past 128 blocks.
#[test]
fn name_tagged_enderman_keeps_persistence_through_a_pickup_and_a_place() {
    let (mut srv, _c) = boot();
    let eid = srv.summon_eid("minecraft:enderman", 5.5, 201.0, 0.5, r#"{CustomName:'"tag"'}"#);
    // The name tag's own write (`interact.rs`, `m.persistence_required = true`).
    if let Some(EntData::Mob(m)) = srv.server.entity_of_mut(eid).map(|e| &mut e.data) {
        m.persistence_required = true;
    }

    enderman::pick_up_block(&mut srv.server, eid, BlockPos::new(8, 201, 0));
    assert!(carrying(&srv, eid), "the enderman picked the grass block up");
    assert!(persistence_required(&srv, eid), "the name tag's persistence survives the pickup");

    enderman::place_block(&mut srv.server, eid, BlockPos::new(2, 201, 0));
    assert!(!carrying(&srv, eid), "the enderman set the block down");
    assert_eq!(srv.block_name(BlockPos::new(2, 201, 0)), "minecraft:grass_block", "the carried block is placed");
    assert!(
        persistence_required(&srv, eid),
        "placing the block keeps PersistenceRequired: a name-tagged enderman must not un-persist (Enderman)"
    );
    assert!(is_persistent(&srv, eid), "the name-tagged enderman stays persistent");
}

/// An unnamed enderman is persistent through the predicate only while it carries (`Enderman`): pickup does not
/// write `PersistenceRequired`, and once the block is placed the enderman is not persistent again.
#[test]
fn unnamed_enderman_is_persistent_only_while_carrying() {
    let (mut srv, _c) = boot();
    let eid = srv.summon_plain("minecraft:enderman", 5.5, 201.0, 0.5);
    assert!(!is_persistent(&srv, eid), "a fresh unnamed enderman is not persistent");

    enderman::pick_up_block(&mut srv.server, eid, BlockPos::new(8, 201, 0));
    assert!(carrying(&srv, eid), "the enderman picked the grass block up");
    assert!(is_persistent(&srv, eid), "requiresCustomPersistence: a carrying enderman is persistent");
    assert!(
        !persistence_required(&srv, eid),
        "pickup does not write PersistenceRequired (Enderman)"
    );

    enderman::place_block(&mut srv.server, eid, BlockPos::new(2, 201, 0));
    assert!(!carrying(&srv, eid), "the enderman set the block down");
    assert!(!is_persistent(&srv, eid), "after the place the unnamed enderman is no longer persistent");
}
