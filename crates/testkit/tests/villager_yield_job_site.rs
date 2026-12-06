//! `YieldJobSite.create` (`YieldJobSite`) and `nearbyWantsJobsite` with `canReachPos`: an unemployed
//! villager holding a `POTENTIAL_JOB_SITE` offers it to the first nearby villager that wants it and can path to it. A villager
//! walled into a one-block cell cannot reach the lectern, so it must not take the claim; the reachable librarian behind it does.
//!
//! The receivers are employed librarians with no `JOB_SITE`, and `Xp:1` keeps them that way. Vanilla's `ResetProfession`
//! (`ResetProfession`) turns any employed villager with no `JOB_SITE`, zero xp and level <= 1 unemployed on its first
//! brain tick, and an unemployed villager fails `nearbyProfession.heldJobSite().test(type)` (`YieldJobSite`), so
//! without `Xp` neither librarian would ever be a candidate. `villager_competitor_scan.rs` uses the same `Xp` for its claimants.
//!
//! The yielder's claim is backed by the lectern's ticket: `AcquirePoi` takes the ticket before it sets `POTENTIAL_JOB_SITE`
//! (`AcquirePoi`), so the receivers' own `AcquirePoi` scans find no free ticket on the lectern.
//!
//! The yield needs the receiver's `NEAREST_LIVING_ENTITIES` memory (`YieldJobSite`), which vanilla fills on a sensor that
//! starts at a random delay in `[0, 20)` (`Brain`, `Sensor`). The test therefore ticks until the claim is
//! handed on, within a bound of 40 ticks, instead of for a fixed count.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::level::LevelId;
use beichen_server::server::Server;
use beichen_testkit::TestServer;

fn villagers(srv: &TestServer) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:villager")
        .map(|e| e.eid)
        .collect()
}

/// The villager standing at block column `(x, z)` (summoned at whole-block coordinates).
/// An integer `/summon` coordinate is centre-corrected to `x + 0.5`
/// (`WorldCoordinate`), so the live position reads the column by `floor`.
fn villager_at(srv: &TestServer, x: f64, z: f64) -> i32 {
    villagers(srv)
        .into_iter()
        .find(|&eid| {
            let p = srv.server.entity_of(eid).expect("villager").pos;
            (p.x.floor() - x).abs() < 0.5 && (p.z.floor() - z).abs() < 0.5
        })
        .expect("a villager at that column")
}

/// `(profession, potential_job_site)` of villager `eid`.
fn villager_state(server: &Server, eid: i32) -> (String, Option<(i32, i32, i32)>) {
    match &server.entity_of(eid).expect("villager").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Villager { profession, potential_job_site, .. } => (profession.clone(), *potential_job_site),
            _ => panic!("not a villager"),
        },
        _ => panic!("not a mob"),
    }
}

fn potential_of(srv: &TestServer, eid: i32) -> Option<(i32, i32, i32)> {
    villager_state(&srv.server, eid).1
}

fn set_potential(srv: &mut TestServer, eid: i32, site: (i32, i32, i32)) {
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("villager").data {
        if let MobVariant::Villager { potential_job_site, .. } = &mut m.variant {
            *potential_job_site = Some(site);
        }
    }
}

#[test]
fn an_unreachable_receiver_is_skipped_and_the_claim_goes_to_the_next_reachable_one() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("setblock 5 201 5 minecraft:lectern");
    let lectern = srv
        .server
        .overworld()
        .poi
        .dump()
        .into_iter()
        .find(|(_, n, _)| n.contains("librarian"))
        .map(|(pos, _, _)| pos)
        .expect("a librarian POI for the lectern");
    let site = (lectern.x, lectern.y, lectern.z);

    // A one-block air cell at (0, 201..=203, 2) walled on every side and roofed at y 204: its librarian has no path out.
    srv.cmd("fill -1 201 1 1 204 3 minecraft:stone");
    srv.cmd("fill 0 201 2 0 203 2 minecraft:air");
    srv.cmd("summon minecraft:villager 0 201 2 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:1},Xp:1}");
    // A librarian in the open with no job site: the reachable receiver.
    srv.cmd("summon minecraft:villager 3 201 8 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:1},Xp:1}");
    // The unemployed yielder that holds the potential job site.
    srv.cmd("summon minecraft:villager 9 201 8 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}");
    srv.tick_n(1);
    let sealed = villager_at(&srv, 0.0, 2.0);
    let reachable = villager_at(&srv, 3.0, 8.0);
    let yielder = villager_at(&srv, 9.0, 8.0);
    assert!(villager_state(&srv.server, sealed).0.ends_with("librarian"), "the walled-in librarian keeps its profession");
    assert!(villager_state(&srv.server, reachable).0.ends_with("librarian"), "the open librarian keeps its profession");
    assert!(villager_state(&srv.server, yielder).0.ends_with("none"), "the yielder is unemployed");

    // The yielder's claim takes the lectern's ticket first (AcquirePoi), then holds the potential site.
    let claimed = srv
        .server
        .level_mut(LevelId::OVERWORLD)
        .poi
        .take(|t| t.name == "minecraft:librarian", |_, _| true, lectern, 48);
    assert_eq!(claimed, Some(lectern), "the yielder takes the lectern's only ticket");
    set_potential(&mut srv, yielder, site);
    srv.tick_until("the yielder hands its claim on", 40, |s| villager_state(s, yielder).1.is_none());

    assert_eq!(potential_of(&srv, sealed), None, "the walled-in librarian cannot path to the lectern, so it is not offered the site");
    assert_eq!(potential_of(&srv, reachable), Some(site), "the reachable librarian takes the yielded site (YieldJobSite)");
    assert_eq!(potential_of(&srv, yielder), None, "the yielder erases its potential job site once a receiver is found (YieldJobSite)");
}
