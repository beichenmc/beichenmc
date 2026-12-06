//! `Villager.releasePoi` (`Villager`): a dying villager releases
//! a claimed POI only while the block there still has the POI type the memory
//! was made for (`POI_MEMORIES`, `Villager`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "PoiRelease";

/// The villager memory a claim is made for.
#[derive(Clone, Copy)]
enum Slot {
    Home,
    Job,
    Meeting,
}

/// `(pos, free tickets)` of the POI record of type `name`, found in the store.
fn record(srv: &TestServer, name: &str) -> (BlockPos, i32) {
    srv.server
        .overworld()
        .poi
        .dump()
        .into_iter()
        .find(|(_, n, _)| *n == name)
        .map(|(pos, _, free)| (pos, free))
        .unwrap_or_else(|| panic!("no {name} POI in the store"))
}

/// Summon a villager with `profession` at (0, 201, 2) and return its eid. No tick
/// runs before the claim: `AcquirePoi` (CORE) would take the bed first.
fn summon(srv: &mut TestServer, profession: &str) -> i32 {
    let out = srv.cmd(&format!(
        "summon minecraft:villager 0 201 2 {{VillagerData:{{type:\"minecraft:plains\",profession:\"{profession}\",level:1}}}}"
    ));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:villager")
        .expect("villager live")
        .eid
}

/// Claim the record of type `name` the way `AcquirePoi` does and point the
/// villager's `slot` memory at it.
fn claim_for(srv: &mut TestServer, eid: i32, name: &str, slot: Slot) -> BlockPos {
    let (near, _) = record(srv, name);
    let claimed = srv
        .server
        .overworld_mut()
        .poi
        .take(|t| t.name == name, |_, _| true, near, 4)
        .unwrap_or_else(|| panic!("claim {name}"));
    let e = srv.server.entity_of_mut(eid).expect("villager");
    let EntData::Mob(mob) = &mut e.data else { panic!("not a mob") };
    let MobVariant::Villager { home, meeting_point, job_site, .. } = &mut mob.variant else {
        panic!("not a villager")
    };
    let memory = Some((claimed.x, claimed.y, claimed.z));
    match slot {
        Slot::Home => *home = memory,
        Slot::Job => *job_site = memory,
        Slot::Meeting => *meeting_point = memory,
    }
    claimed
}

fn kill(srv: &mut TestServer, eid: i32) {
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:generic");
    mobs::hurt_mob(&mut srv.server, eid, &src, 100.0, None);
}

#[test]
fn a_dying_villager_releases_its_home_bed_and_meeting_bell() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("setblock 4 201 0 minecraft:red_bed[part=head,facing=south]");
    srv.cmd("setblock 4 201 -1 minecraft:red_bed[part=foot,facing=south]");
    srv.cmd("setblock 0 201 4 minecraft:bell");
    let eid = summon(&mut srv, "minecraft:none");
    // A bed holds one ticket, a bell 32 (`PoiTypes`); compare to the start.
    let bed_before = record(&srv, "minecraft:home").1;
    let bell_before = record(&srv, "minecraft:meeting").1;
    let bed = claim_for(&mut srv, eid, "minecraft:home", Slot::Home);
    let bell = claim_for(&mut srv, eid, "minecraft:meeting", Slot::Meeting);
    assert_eq!(record(&srv, "minecraft:home").1, bed_before - 1, "the bed is claimed");
    assert_eq!(record(&srv, "minecraft:meeting").1, bell_before - 1, "the bell is claimed");

    kill(&mut srv, eid);

    let (bed_pos, bed_free) = record(&srv, "minecraft:home");
    assert_eq!(bed_pos, bed, "the same bed record");
    assert_eq!(bed_free, bed_before, "a bed still typed `home` is released (`POI_MEMORIES` HOME)");
    let (bell_pos, bell_free) = record(&srv, "minecraft:meeting");
    assert_eq!(bell_pos, bell, "the same bell record");
    assert_eq!(bell_free, bell_before, "a bell still typed `meeting` is released");
}

#[test]
fn a_dying_librarian_releases_its_lectern_job_site() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    let eid = summon(&mut srv, "minecraft:librarian");
    // `POI_MEMORIES` JOB_SITE: the block must be the profession's `heldJobSite`
    // (`Villager`), a librarian's lectern.
    let lectern_before = record(&srv, "minecraft:librarian").1;
    let lectern = claim_for(&mut srv, eid, "minecraft:librarian", Slot::Job);
    assert_eq!(record(&srv, "minecraft:librarian").1, lectern_before - 1, "the lectern is claimed");

    kill(&mut srv, eid);

    let (pos, free) = record(&srv, "minecraft:librarian");
    assert_eq!(pos, lectern, "the same lectern record");
    assert_eq!(free, lectern_before, "a lectern typed for the librarian is released");
}

#[test]
fn a_dying_villager_keeps_a_claim_whose_block_changed_type() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // A lectern is a librarian job site, not a HOME: a HOME memory that points at
    // it must not release it (`POI_MEMORIES` HOME is `poiType.is(PoiTypes.HOME)`).
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    let eid = summon(&mut srv, "minecraft:none");
    let lectern = claim_for(&mut srv, eid, "minecraft:librarian", Slot::Home);
    assert_eq!(record(&srv, "minecraft:librarian").1, 0, "the lectern is claimed");

    kill(&mut srv, eid);

    let (pos, free) = record(&srv, "minecraft:librarian");
    assert_eq!(pos, lectern, "the same lectern record");
    assert_eq!(free, 0, "a block that no longer has the memory's POI type keeps its claim");
}
