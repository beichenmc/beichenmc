//! `PoiCompetitorScan.create` (`PoiCompetitorScan`) with `selectWinner`: three librarians claim one lectern.
//! Only the highest-`VillagerXp` claimant keeps the `JOB_SITE`; the two losers lose theirs, whichever of them scans first.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;

fn job_site_of(srv: &TestServer, eid: i32) -> Option<(i32, i32, i32)> {
    match &srv.server.entity_of(eid).expect("villager").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Villager { job_site, .. } => *job_site,
            _ => panic!("not a villager"),
        },
        _ => panic!("not a mob"),
    }
}

fn villagers(srv: &TestServer) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:villager")
        .map(|e| e.eid)
        .collect()
}

#[test]
fn three_claimants_leave_exactly_the_highest_xp_one_holding_the_site() {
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

    srv.cmd("summon minecraft:villager 0 201 2 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:1},Xp:1}");
    srv.cmd("summon minecraft:villager 2 201 2 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:1},Xp:5}");
    srv.cmd("summon minecraft:villager 4 201 2 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:1},Xp:9}");
    let ids = villagers(&srv);
    assert_eq!(ids.len(), 3, "three librarians summoned");
    for &eid in &ids {
        if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("villager").data {
            if let MobVariant::Villager { job_site, .. } = &mut m.variant {
                *job_site = Some(site);
            }
        }
    }
    // One tick is enough: the reduction erases every loser in the scan that runs first.
    srv.tick_n(1);
    let holders: Vec<i32> = ids.iter().copied().filter(|&e| job_site_of(&srv, e) == Some(site)).collect();
    assert_eq!(holders.len(), 1, "exactly one claimant keeps the job site after one tick");
    let keeper = holders[0];
    let xp = match &srv.server.entity_of(keeper).expect("villager").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Villager { xp, .. } => *xp,
            _ => -1,
        },
        _ => -1,
    };
    assert_eq!(xp, 9, "the highest-xp villager keeps the claim (PoiCompetitorScan.selectWinner, PoiCompetitorScan)");
}
