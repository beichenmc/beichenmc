//! `Villager.thunderHit` (`Villager`): lightning converts a
//! villager into a witch (`convertTo(WITCH, ConversionParams.single(this,
//! false, false))`) on any level that is not peaceful; the converted witch is
//! persistent and the villager's POIs are released. On peaceful the
//! villager is only the bolt's ordinary target.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "VillagerBolt";

/// `(type name, persistence_required)` of the mob with `eid`.
fn mob_state(srv: &TestServer, eid: i32) -> Option<(String, bool)> {
    let e = srv.server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    Some((mob.type_name().to_string(), mob.persistence_required))
}

/// Summon a villager with `profession` at (2, 201, 2) and return its eid.
///
/// The reply is vanilla's `commands.summon.success` ("Summoned new Villager",
/// `SummonCommand`), which carries no id, so `summon_eid` resolves the
/// mob from the store (the newest entry of the type that was not there
/// before). The NBT is unchanged.
fn summon_villager(srv: &mut TestServer, profession: &str) -> i32 {
    srv.summon_eid(
        "minecraft:villager",
        2.0,
        201.0,
        2.0,
        &format!(
            "{{VillagerData:{{type:\"minecraft:plains\",profession:\"{profession}\",level:1}}}}"
        ),
    )
}

fn strike(srv: &mut TestServer) {
    let out = srv.cmd("summon lightning_bolt 2.5 201.5 2.5");
    assert!(out.contains("Summoned"), "bolt failed: {out}");
    srv.tick_n(3);
}

#[test]
fn lightning_turns_a_villager_into_a_persistent_witch() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("difficulty normal");
    let vid = summon_villager(&mut srv, "minecraft:none");
    srv.tick_n(3);
    assert_eq!(mob_state(&srv, vid).expect("villager").0, "minecraft:villager");

    strike(&mut srv);

    let (kind, persistent) = mob_state(&srv, vid).expect("the struck body still exists");
    assert_eq!(kind, "minecraft:witch", "the villager is converted in place");
    assert!(persistent, "the converted witch is made persistent (`setPersistenceRequired`)");
}

#[test]
fn lightning_releases_the_villager_job_site() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("difficulty normal");
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    let vid = summon_villager(&mut srv, "minecraft:librarian");
    // No tick before the claim: `AcquirePoi` (CORE) would take the lectern itself.
    let (near, free_before) = {
        let (pos, _, free) = srv
            .server
            .overworld()
            .poi
            .dump()
            .into_iter()
            .find(|(_, n, _)| *n == "minecraft:librarian")
            .expect("lectern POI in the store");
        (pos, free)
    };
    let claimed = srv
        .server
        .overworld_mut()
        .poi
        .take(|t| t.name == "minecraft:librarian", |_, _| true, near, 4)
        .expect("claim the lectern");
    let e = srv.server.entity_of_mut(vid).expect("villager");
    let EntData::Mob(mob) = &mut e.data else { panic!("not a mob") };
    let MobVariant::Villager { job_site, .. } = &mut mob.variant else { panic!("not a villager") };
    *job_site = Some((claimed.x, claimed.y, claimed.z));
    srv.tick_n(3);

    strike(&mut srv);

    assert_eq!(mob_state(&srv, vid).expect("the struck body").0, "minecraft:witch");
    let free = srv
        .server
        .overworld()
        .poi
        .dump()
        .into_iter()
        .find(|(_, n, _)| *n == "minecraft:librarian")
        .map(|(_, _, free)| free)
        .expect("lectern POI in the store");
    assert_eq!(free, free_before, "`releaseAllPois` in the conversion callback frees the lectern");
}

#[test]
fn lightning_spares_the_villager_type_on_peaceful() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("difficulty peaceful");
    let vid = summon_villager(&mut srv, "minecraft:none");
    srv.tick_n(3);

    strike(&mut srv);

    assert_eq!(
        mob_state(&srv, vid).expect("villager").0,
        "minecraft:villager",
        "`Villager.thunderHit` converts only off PEACEFUL"
    );
}
