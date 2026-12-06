//! `PoiCompetitorScan.selectWinner` (`PoiCompetitorScan`): two villagers that claim the same job site, the one with
//! the lower `VillagerXp` loses its `JOB_SITE` memory and the higher-xp one keeps it. The rivals come from the store mob
//! box index (`visit_store_mobs_in_box`), in store order, so the outcome is the one the whole-store walk gave.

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

fn xp_of(srv: &TestServer, eid: i32) -> i32 {
    match &srv.server.entity_of(eid).expect("villager").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Villager { xp, .. } => *xp,
            _ => -1,
        },
        _ => -1,
    }
}

/// Every villager eid, in store order.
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
fn the_lower_xp_claimant_of_a_job_site_loses_it() {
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
    srv.cmd("summon minecraft:villager 3 201 2 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:1},Xp:9}");
    let ids = villagers(&srv);
    assert_eq!(ids.len(), 2, "two librarians summoned");
    for &eid in &ids {
        if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("villager").data {
            if let MobVariant::Villager { job_site, .. } = &mut m.variant {
                *job_site = Some(site);
            }
        }
    }
    srv.tick_n(3);
    let keepers: Vec<i32> = ids.iter().copied().filter(|&e| job_site_of(&srv, e) == Some(site)).collect();
    assert_eq!(keepers.len(), 1, "exactly one claimant keeps the job site (PoiCompetitorScan.selectWinner)");
    assert_eq!(xp_of(&srv, keepers[0]), 9, "the higher-xp villager keeps the claim");
}
