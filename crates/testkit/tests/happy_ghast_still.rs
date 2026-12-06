//! `HappyGhast.readAdditionalSaveData` (`HappyGhast`) goes through `setServerStillTimeout`, which syncs the
//! STAYS_STILL flag, so a loaded still timeout sets the flag. `babyGhastSetup` calls
//! `setServerStillTimeout(0)`, so a baby is never on a still timeout.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;

fn summon(srv: &mut TestServer, nbt: &str) -> i32 {
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd(&format!("summon minecraft:happy_ghast 3.5 205.0 0.5 {nbt}"));
    srv.tick_n(1);
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:happy_ghast")
        .map(|e| e.eid)
        .expect("happy ghast")
}

fn still_state(srv: &TestServer, eid: i32) -> (i32, bool) {
    match &srv.server.entity_of(eid).expect("happy ghast").data {
        EntData::Mob(m) => match m.variant {
            MobVariant::HappyGhast { still_timeout, stays_still, .. } => (still_timeout, stays_still),
            _ => panic!("not a happy ghast"),
        },
        _ => panic!("not a mob"),
    }
}

/// A saved still timeout sets the STAYS_STILL flag on load (`setServerStillTimeout`, `HappyGhast`).
#[test]
fn a_loaded_still_timeout_sets_the_stays_still_flag() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    let eid = summon(&mut srv, "{still_timeout:100}");
    let (timeout, stays) = still_state(&srv, eid);
    assert!(timeout > 0, "the timeout is loaded: {timeout}");
    assert!(stays, "the loaded timeout synced STAYS_STILL");
}

/// A baby is not on a still timeout: `babyGhastSetup` clears it (`HappyGhast`).
#[test]
fn a_baby_clears_its_still_timeout() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    let eid = summon(&mut srv, "{Age:-24000,still_timeout:100}");
    let (timeout, stays) = still_state(&srv, eid);
    assert_eq!(timeout, 0, "babyGhastSetup sets the still timeout to 0 (HappyGhast)");
    assert!(!stays, "the flag follows the cleared timeout");
}
