//! Tracking range follows the passengers: `ChunkMap.TrackedEntity.getEffectiveRange`
//! (`ChunkMap`) takes the largest range among an entity's indirect
//! passengers, so a horse carrying a player is tracked at the player's range, not the animal's.
//!
//! The `uhc` profile's knobs (`profiles/uhc.yml`: animals 24, players 64, broadcast 300%) make the horse 72 blocks
//! and the player 192 blocks. The client's view (8 chunks) caps both, so a viewer 100 blocks away sits between
//! the two: it sees the horse only while a player rides it, and loses it once the rider leaves and the viewer
//! crosses a chunk border (the `updatePlayers(moved)` re-evaluation vanilla runs for a moved viewer).
//!
//! The stuck-arrow countdown (`LivingEntity.tick`, `LivingEntity`) is checked on the same file.

use beichen_player::entity::living::StuckCounts;
use beichen_server::gameplay::passengers;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const RIDER: &str = "RangeRider";
const OBS: &str = "RangeWatcher";

#[test]
fn ridden_horse_is_tracked_at_the_rider_range() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
    let mut srv = TestServer::with_profile_dir("test-spigot-tracking", dir).expect("tracking fixture profile");
    srv.setup_platform();
    let mut rider = FakeClient::connect(&mut srv, RIDER);
    srv.tp(RIDER, 0.5, 201.0, 0.5);
    let mut obs = FakeClient::connect(&mut srv, OBS);
    srv.tp(OBS, 100.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(100, 201, 0), 2);
    rider.sync(&mut srv, 4);
    obs.sync(&mut srv, 4);
    let obs_eid = srv.eid(OBS);
    obs.until_server(&mut srv, "observer tracks origin chunk", 400, move |s| {
        s.players
            .players
            .get(&obs_eid)
            .is_some_and(|p| p.is_chunk_tracked(mc_data::math::ChunkPos::new(0, 0)))
    });

    let horse = srv.summon_eid("minecraft:horse", 0.5, 201.0, 0.5, "");
    obs.sync(&mut srv, 4);
    assert!(!obs.entities.contains_key(&horse), "an unridden horse (72 blocks) is not tracked 100 blocks away");

    let rider_eid = srv.eid(RIDER);
    assert!(passengers::mount(&mut srv.server, rider_eid, horse), "the player mounts the horse");
    obs.sync(&mut srv, 4);
    assert!(obs.entities.contains_key(&horse), "the ridden horse takes the rider's 192-block range");

    passengers::dismount(&mut srv.server, rider_eid);
    srv.tp(OBS, 113.5, 201.0, 0.5); // crosses the x = 112 chunk border
    obs.sync(&mut srv, 4);
    assert!(!obs.entities.contains_key(&horse), "dismounted, the horse is back to 72 blocks and unpairs");
}

/// `LivingEntity.tick` (`LivingEntity`): with `n` stuck arrows the first positive tick starts a
/// `20 * (30 - n)` countdown, and the arrow falls out when it reaches zero. Three arrows: 540 ticks.
#[test]
fn stuck_arrows_fall_out_on_the_vanilla_countdown() {
    let mut s = StuckCounts { arrows: 3, ..Default::default() };
    let mut ticks = 0;
    while s.arrows == 3 {
        s.tick_arrows();
        ticks += 1;
    }
    assert_eq!(ticks, 20 * (30 - 3), "three stuck arrows: the first falls out after 540 ticks");
    assert_eq!(s.arrows, 2);
    assert_eq!(s.remove_arrow_time, 0, "the countdown restarts from zero for the next arrow");
}
