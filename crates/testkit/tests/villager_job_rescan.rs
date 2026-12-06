//! Opt-in workstation notifications bypass only the acquisition throttle; the
//! default still waits for its scheduled scan. Profession claim distance is
//! independent of that throttle and measures distance to the POI's centre.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

fn boot(profile: &str) -> (TestServer, FakeClient, i32) {
    let profiles = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
    let mut srv = TestServer::with_profile_dir(profile, profiles).expect("boot fixture");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    let mut client = FakeClient::connect(&mut srv, "JobRescan");
    srv.tp("JobRescan", 0.5, 201.0, 3.5);
    client.sync(&mut srv, 4);
    // A resting vanilla mob has downward velocity from travel's gravity tail.
    // A fresh summon with zero Motion is not grounded after its first travel,
    // so GroundPathNavigation would correctly refuse the next-tick probe.
    let out = srv.cmd("summon minecraft:villager 0.5 201 0.5 {OnGround:1b,Motion:[0.0d,-0.0784d,0.0d],VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}");
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:villager")
        .expect("summoned villager")
        .eid;
    (srv, client, eid)
}

fn state(
    srv: &TestServer,
    eid: i32,
) -> (
    Option<(i32, i32, i32)>,
    Option<(i32, i32, i32)>,
    String,
    i64,
) {
    let e = srv.server.entity_of(eid).expect("villager");
    let EntData::Mob(mob) = &e.data else {
        panic!("not a mob")
    };
    let MobVariant::Villager {
        potential_job_site,
        job_site,
        profession,
        next_job_site_scan,
        ..
    } = &mob.variant
    else {
        panic!("not a villager")
    };
    (
        *potential_job_site,
        *job_site,
        profession.clone(),
        *next_job_site_scan,
    )
}

fn schedule(srv: &mut TestServer, eid: i32, at: i64) {
    let e = srv.server.entity_of_mut(eid).expect("villager");
    let EntData::Mob(mob) = &mut e.data else {
        panic!("not a mob")
    };
    let MobVariant::Villager {
        next_job_site_scan, ..
    } = &mut mob.variant
    else {
        panic!("not a villager")
    };
    *next_job_site_scan = at;
}

#[test]
fn placed_workstation_is_acquired_on_the_next_tick_when_rescan_is_enabled() {
    let (mut srv, _client, eid) = boot("test-villager-rescan-on");
    let scheduled = srv.server.overworld().world_ticks.game_time() + 20;
    schedule(&mut srv, eid, scheduled);
    srv.cmd("setblock 10 201 0 minecraft:lectern");
    assert!(
        srv.server
            .overworld()
            .poi
            .job_site_added
            .contains(&BlockPos::new(10, 201, 0))
    );
    assert_eq!(state(&srv, eid).0, None);
    srv.tick();
    assert!(srv.server.overworld().world_ticks.game_time() < scheduled);
    assert_eq!(
        state(&srv, eid).0,
        Some((10, 201, 0)),
        "notification bypasses the pending scan"
    );
    assert_eq!(
        state(&srv, eid).2,
        "minecraft:none",
        "ten blocks is outside claim distance"
    );
    assert!(
        srv.server.overworld().poi.job_site_added.is_empty(),
        "notifications are drained"
    );
}

#[test]
fn placement_does_not_bypass_the_scheduled_scan_by_default() {
    let (mut srv, _client, eid) = boot("test-villager-rescan-off");
    let scheduled = srv.server.overworld().world_ticks.game_time() + 20;
    schedule(&mut srv, eid, scheduled);
    srv.cmd("setblock 10 201 0 minecraft:lectern");
    for _ in 0..24 {
        srv.tick();
        let now = srv.server.overworld().world_ticks.game_time();
        assert!(
            now >= scheduled - 19,
            "the fixture must advance game time (scheduled_ticks)"
        );
        let (potential, _, _, next_scan) = state(&srv, eid);
        assert!(
            srv.server.overworld().poi.job_site_added.is_empty(),
            "disabled notifications are discarded"
        );
        if now < scheduled {
            assert_eq!(potential, None, "no scan before tick {scheduled}");
            assert_eq!(next_scan, scheduled, "placement leaves the throttle intact");
        }
        if potential.is_some() {
            assert!(now >= scheduled, "claim cannot predate its scheduled scan");
            assert_eq!(potential, Some((10, 201, 0)));
            // With jitter zero the next throttle uses exactly the configured interval.
            assert!(next_scan >= scheduled + 80 && next_scan <= now + 80);
            return;
        }
    }
    panic!("the scheduled scan never acquired the lectern");
}

#[test]
fn claim_distance_six_assigns_a_profession_five_blocks_away() {
    let (mut srv, _client, eid) = boot("test-villager-claim-distance");
    srv.cmd("setblock 5 201 0 minecraft:lectern");
    let site = BlockPos::new(5, 201, 0);
    assert!(
        srv.server
            .overworld_mut()
            .poi
            .take(
                |t| t.name == "minecraft:librarian",
                |_, p| p == site,
                site,
                1
            )
            .is_some()
    );
    let before = srv.server.entity_of(eid).expect("villager").feet_pos();
    assert_eq!(
        before.x, 0.5,
        "villager is five horizontal blocks from the workstation centre"
    );
    let e = srv.server.entity_of_mut(eid).expect("villager");
    let EntData::Mob(mob) = &mut e.data else {
        panic!("not a mob")
    };
    let MobVariant::Villager {
        potential_job_site, ..
    } = &mut mob.variant
    else {
        panic!("not a villager")
    };
    *potential_job_site = Some((5, 201, 0));
    // Run the real acquire/assign hook without movement: walking closer must not
    // accidentally make this pass with vanilla's two-block claim distance.
    beichen_server::gameplay::mobs::villagers::post_travel(&mut srv.server, eid);
    let (potential, job, profession, _) = state(&srv, eid);
    assert_eq!(potential, None);
    assert_eq!(job, Some((5, 201, 0)));
    assert_eq!(profession, "minecraft:librarian");
    assert_eq!(
        srv.server.entity_of(eid).expect("villager").feet_pos(),
        before
    );
}

#[test]
fn job_site_paths_extend_beyond_the_generic_follow_range() {
    let (mut srv, _client, eid) = boot("test-villager-rescan-off");
    // Initialise the real villager brain/navigation and settle on the floor.
    srv.tick();
    let now = srv.server.overworld().world_ticks.game_time();
    schedule(&mut srv, eid, now);
    // Both coordinates remain on setup_platform, but the path is longer than
    // the generic mob's 16-block FOLLOW_RANGE. Villager requires 48-block paths.
    srv.cmd("setblock 14 201 14 minecraft:lectern");
    beichen_server::gameplay::mobs::villagers::post_travel(&mut srv.server, eid);
    let (potential, job, profession, next_scan) = state(&srv, eid);
    assert_eq!(potential, Some((14, 201, 14)));
    assert_eq!(job, None);
    assert_eq!(profession, "minecraft:none");
    assert_eq!(next_scan, now + 80, "zero jitter adds no extra delay");
}
