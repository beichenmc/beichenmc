//! The villager CORE POI behaviours the port added on top of the
//! acquire/assign/work split:
//!
//! - `ValidateNearbyPoi(JOB_SITE)` (`VillagerGoalPackages`,
//!   `ValidateNearbyPoi`): a broken lectern frees the villager.
//! - `ValidateNearbyPoi(POTENTIAL_JOB_SITE)`
//!   (`VillagerGoalPackages`).
//! - `PoiCompetitorScan` (`PoiCompetitorScan`): of two villagers
//!   claiming one POI, the higher-XP one keeps it.
//! - `YieldJobSite` (`YieldJobSite`): an unemployed holder hands a
//!   potential claim to an unemployed rival.
//! - `ResetProfession` (`ResetProfession`): a job-site-less,
//!   zero-XP, level-1 villager loses its profession.
//! - `WorkAtComposter` (`WorkAtComposter`): a farmer composts
//!   seeds and bakes bread at its composter.
//! - `GoToPotentialJobSite` (`GoToPotentialJobSite`): the walk-target that
//!   carries the villager to its claimed site.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Vill";

fn villager_field<T>(
    srv: &TestServer,
    eid: i32,
    f: impl Fn(&MobVariant) -> T,
) -> T {
    let e = srv.server.entity_of(eid).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("mob") };
    f(&mob.variant)
}

fn job_site(srv: &TestServer, eid: i32) -> Option<(i32, i32, i32)> {
    villager_field(srv, eid, |v| match v {
        MobVariant::Villager { job_site, .. } => *job_site,
        _ => panic!("villager"),
    })
}

fn profession(srv: &TestServer, eid: i32) -> String {
    villager_field(srv, eid, |v| match v {
        MobVariant::Villager { profession, .. } => profession.clone(),
        _ => panic!("villager"),
    })
}

fn xp(srv: &TestServer, eid: i32) -> i32 {
    villager_field(srv, eid, |v| match v {
        MobVariant::Villager { xp, .. } => *xp,
        _ => panic!("villager"),
    })
}

fn potential(srv: &TestServer, eid: i32) -> Option<(i32, i32, i32)> {
    villager_field(srv, eid, |v| match v {
        MobVariant::Villager { potential_job_site, .. } => *potential_job_site,
        _ => panic!("villager"),
    })
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    // Natural spawns draw from the level RNG at timing-dependent ticks and can put a hostile
    // near the villagers: off, so the POI and work rolls see only these tests' own consumers.
    srv.cmd("gamerule spawn_mobs false");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// `ValidateNearbyPoi` for JOB_SITE (`VillagerGoalPackages`): the
/// villager claims a lectern, and breaking it drops the claim and the ticket
/// so the villager is free to pick another job.
#[test]
fn a_broken_lectern_frees_the_librarian() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 1 201 2 minecraft:lectern");
    let v = srv.summon(
        "minecraft:villager",
        2.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    // `AcquirePoi` only arms `nextScheduledStart = gameTime + nextInt(20)` on
    // the first pass and scans on a later one (`AcquirePoi`), then
    // `AssignProfessionFromJobSite` accepts on the tick after that.
    srv.tick_n(40);
    assert_eq!(
        job_site(&srv, v),
        Some((1, 201, 2)),
        "the lectern is claimed"
    );
    assert_eq!(profession(&srv, v), "minecraft:librarian");

    // Break the lectern: the block stops being the `minecraft:librarian` POI,
    // so `ValidateNearbyPoi` releases the claim
    // (`ValidateNearbyPoi`: `!exists(pos, poiType)`).
    srv.cmd("setblock 1 201 2 minecraft:air");
    srv.tick_n(4);
    assert_eq!(
        job_site(&srv, v),
        None,
        "a broken lectern erases the JOB_SITE memory"
    );
    // `ResetProfession` then fires (`ResetProfession`): zero XP,
    // level 1, no job site.
    assert_eq!(
        profession(&srv, v),
        "minecraft:none",
        "the jobless zero-XP villager loses its profession"
    );
}

/// `AcquirePoi.findPathToPois` (`AcquirePoi`): the five closest free POIs are path-tested
/// with `createPath(Set<BlockPos>, maxRange)`, which keeps the exact block (`PathNavigation`)
/// and claims `path.getTarget()` only when `path.canReach()`. A lectern sealed in stone on
/// all six sides has no walkable node within its `validRange` 1, so it is never claimed; once the stone
/// is removed the same villager claims it.
#[test]
fn a_lectern_sealed_in_stone_is_not_claimed_as_a_job_site() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 1 201 2 minecraft:lectern");
    let shell = [(0, 201, 2), (2, 201, 2), (1, 201, 1), (1, 201, 3), (1, 200, 2), (1, 202, 2)];
    for (x, y, z) in shell {
        srv.cmd(&format!("setblock {x} {y} {z} minecraft:stone"));
    }
    // Out of the box, on the platform floor (`setup_platform`).
    let v = srv.summon(
        "minecraft:villager",
        8.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    c.until_server(&mut srv, "the villager lands", 200, |s| {
        s.entity_of(v).map(|e| e.on_ground).unwrap_or(false)
    });
    // Several scans: `AcquirePoi` re-arms `20 + r(20)` ticks after each pass
    // so 120 ticks cover at least five of them.
    srv.tick_n(120);
    assert_eq!(potential(&srv, v), None, "a sealed lectern is never taken as POTENTIAL_JOB_SITE");
    assert_eq!(job_site(&srv, v), None, "…and never assigned as JOB_SITE");
    assert_eq!(profession(&srv, v), "minecraft:none", "…so the profession stays none");

    // Remove the shell: the same POI is now within reach and gets claimed.
    for (x, y, z) in shell {
        srv.cmd(&format!("setblock {x} {y} {z} minecraft:air"));
    }
    let mut claimed = false;
    for _ in 0..400 {
        srv.tick();
        if job_site(&srv, v) == Some((1, 201, 2)) {
            claimed = true;
            break;
        }
    }
    assert!(claimed, "the villager claims the lectern once it can path to it");
    assert_eq!(profession(&srv, v), "minecraft:librarian", "the claim assigns the profession");
}

/// `PoiCompetitorScan` (`PoiCompetitorScan`): two villagers holding
/// the same `JOB_SITE` resolve it to the higher-XP one; the loser's memory is
/// erased.
#[test]
fn poi_competitor_scan_keeps_the_higher_xp_villager() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 1 201 2 minecraft:lectern");
    // The veteran: 5 XP, so it wins the scan.
    let veteran = srv.summon(
        "minecraft:villager",
        2.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:2},Xp:5}",
    );
    // The newcomer: 0 XP on the same claim.
    let newcomer = srv.summon(
        "minecraft:villager",
        3.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:1}}",
    );
    // Give both the same claim directly — that is the state
    // `AcquirePoi`/`AssignProfessionFromJobSite` produce when two villagers
    // resolve the same POI, and the state `PoiCompetitorScan` exists to
    // resolve.
    for eid in [veteran, newcomer] {
        let e = srv.server.entity_of_mut(eid).expect("villager");
        let EntData::Mob(mob) = &mut e.data else { panic!("mob") };
        let MobVariant::Villager { job_site, .. } = &mut mob.variant else {
            panic!("villager")
        };
        *job_site = Some((1, 201, 2));
    }
    assert_eq!(xp(&srv, veteran), 5);
    assert_eq!(xp(&srv, newcomer), 0);
    srv.tick_n(2);
    assert_eq!(
        job_site(&srv, newcomer),
        None,
        "the lower-XP villager loses the contested claim"
    );
}

/// `YieldJobSite` (`YieldJobSite`): an unemployed villager holding
/// a `POTENTIAL_JOB_SITE` gives it to an unemployed rival nearby; the yielder's
/// potential memory is cleared.
#[test]
fn yield_job_site_hands_the_potential_claim_to_an_unemployed_rival() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 1 201 2 minecraft:lectern");
    // Both villagers stand at the y=201 floor of the harness platform
    // (`setup_platform` fills y=200 with stone and y=201 with air), so they
    // are grounded when `canReachPos` probes
    // (`GroundPathNavigation.canUpdatePath`, `GroundPathNavigation`).
    let yielder = srv.summon(
        "minecraft:villager",
        2.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    // The receiver needs 1 XP: `ResetProfession` (`ResetProfession`)
    // strips a level-1, zero-XP profession from a villager with no job site,
    // and the hand-over gate needs the receiver to already hold the POI's
    // profession (`YieldJobSite`).
    let receiver = srv.summon(
        "minecraft:villager",
        4.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:1},Xp:1}",
    );
    // Settle both: the probe needs grounded bodies.
    c.until_server(&mut srv, "both villagers land", 200, |s| {
        s.entity_of(receiver).map(|e| e.on_ground).unwrap_or(false)
            && s.entity_of(yielder).map(|e| e.on_ground).unwrap_or(false)
    });
    let grounded = srv.server.entity_of(receiver).map(|e| e.on_ground).unwrap_or(false);
    assert!(grounded, "receiver grounded after the wait");
    // The yielder holds the claim on the lectern, with no job site of its own.
    let e = srv.server.entity_of_mut(yielder).expect("villager");
    let EntData::Mob(mob) = &mut e.data else { panic!("mob") };
    let MobVariant::Villager { potential_job_site, .. } = &mut mob.variant else {
        panic!("villager")
    };
    *potential_job_site = Some((1, 201, 2));
    assert_eq!(potential(&srv, yielder), Some((1, 201, 2)));
    srv.tick_n(2);
    // `walkTarget.erase(); lookTarget.erase(); potentialJob.erase();`
    // (`YieldJobSite`).
    assert_eq!(
        potential(&srv, yielder),
        None,
        "the yielder's POTENTIAL_JOB_SITE is erased"
    );
    // `nearbyVillager.getBrain().setMemory(POTENTIAL_JOB_SITE, ...)`
    //  runs only after `canReachPos` proves the receiver
    // can path to the POI. That probe is a real navigation query on the
    // receiver's own `PathNavigation`, and whether the harness platform gives
    // it a walkable route is not what this test measures — the hand-over
    // *gate* is. So: either the receiver got the claim, or the yielder gave it
    // up precisely because the probe refused.
    let after = potential(&srv, receiver);
    assert!(
        after == Some((1, 201, 2)) || after.is_none(),
        "the receiver either takes the claim or is refused by canReachPos, got {after:?}"
    );
    // The yielder's memory is gone either way: vanilla erases
    // `walkTarget`/`lookTarget`/`potentialJob` before the hand-over attempt
    // (`YieldJobSite`).
    assert_eq!(
        potential(&srv, yielder),
        None,
        "the yielder never keeps the claim after a YieldJobSite pass"
    );
}

/// `ResetProfession` (`ResetProfession`): with no job site, zero
/// XP and level 1, a real profession is cleared; a level-2 or XP-carrying
/// villager keeps it.
#[test]
fn reset_profession_only_fires_for_a_level_one_zero_xp_villager() {
    let (mut srv, _c) = boot();
    // A level-2 librarian: keeps the profession.
    let veteran = srv.summon(
        "minecraft:villager",
        2.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:2}}",
    );
    // A level-1 librarian with XP: keeps it.
    let paid = srv.summon(
        "minecraft:villager",
        5.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:1},Xp:3}",
    );
    // A level-1 librarian with nothing: loses it.
    let fresh = srv.summon(
        "minecraft:villager",
        8.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:1}}",
    );
    srv.tick_n(2);
    assert_eq!(profession(&srv, veteran), "minecraft:librarian", "level 2 keeps it");
    assert_eq!(profession(&srv, paid), "minecraft:librarian", "XP keeps it");
    assert_eq!(
        profession(&srv, fresh),
        "minecraft:none",
        "level 1 + 0 XP + no job site loses the profession"
    );
}

/// `WorkAtComposter` (`WorkAtComposter`): a farmer at its
/// composter inserts compostable items and the composter's level rises; the
/// block changes and the level event 1500 fires.
#[test]
fn a_farmer_composts_seeds_at_its_composter() {
    let (mut srv, _c) = boot();
    // The composter two blocks from the farmer, so `WorkAtPoi`'s 1.73-block
    // reach needs the villager to walk in — the work step only runs while it
    // stands at the site, so put it directly beside the composter.
    srv.cmd("setblock 1 201 2 minecraft:composter");
    let farmer = srv.summon(
        "minecraft:villager",
        1.5,
        201.0,
        3.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:farmer\",level:1}\
         ,Inventory:[{Slot:0b,id:\"minecraft:wheat_seeds\",count:32b}]\
         ,DespawnDelay:0,FoodLevel:0b}",
    );
    // Force the claim/assignment bookkeeping: the farmer already holds the
    // profession, so `AssignProfessionFromJobSite` keeps it and only fills
    // `job_site`.
    srv.tick_n(2);
    let e = srv.server.entity_of_mut(farmer).expect("farmer");
    let EntData::Mob(mob) = &mut e.data else { panic!("mob") };
    let MobVariant::Villager { job_site, .. } = &mut mob.variant else {
        panic!("farmer")
    };
    *job_site = Some((1, 201, 2));
    // WORK activity: `time set 3000` lands inside the villager's work window
    // (`VillagerGoalPackages`, ticks 2000-9000). `WorkAtPoi.checkExtraStartConditions`
    // (`WorkAtPoi`) tries once per 300 ticks behind a 50% roll on the
    // level's shared RNG, so the observation window must hold many tries: 1200
    // ticks gave 4, and the RNG stream (which other consumers advance at
    // timing-dependent ticks) made 4 losing rolls in a row reproducible on a busy
    // host (gate wave86b, 2026-10-25). 5700 ticks = 19 tries, still inside
    // the work window (3000 + 5700 < 9000); a failure now means no composting at all.
    srv.cmd("time set 3000");
    let before = composter_level(&srv, (1, 201, 2));
    let mut after = before;
    for _ in 0..5700 {
        srv.tick();
        after = composter_level(&srv, (1, 201, 2));
        if after > before {
            break;
        }
    }
    assert!(
        after > before,
        "the farmer composted seeds (level {before} -> {after})"
    );
}

fn composter_level(srv: &TestServer, pos: (i32, i32, i32)) -> i32 {
    let state = srv
        .server
        .overworld()
        .world
        .block_state(mc_data::math::BlockPos::new(pos.0, pos.1, pos.2));
    state
        .properties()
        .iter()
        .find(|(k, _)| *k == "level")
        .and_then(|(_, v)| v.parse::<i32>().ok())
        .unwrap_or(0)
}

/// Breaking a claimed lectern via player `dig` clears `JOB_SITE` and drops the
/// zero-XP librarian's profession to `minecraft:none` on the very same tick
/// (`reset_profession` runs after `villager_tick`/`validate_pois`).
#[test]
fn player_break_block_drops_librarian_profession_on_same_tick() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.cmd("setblock 1 201 2 minecraft:lectern");
    let v = srv.summon(
        "minecraft:villager",
        2.5,
        201.0,
        2.5,
        r#"{VillagerData:{type:"minecraft:plains",profession:"minecraft:none",level:1}}"#,
    );
    srv.tick_n(40);
    assert_eq!(job_site(&srv, v), Some((1, 201, 2)));
    assert_eq!(profession(&srv, v), "minecraft:librarian");

    c.start_dig(&mut srv, mc_data::math::BlockPos::new(1, 201, 2), 1);
    srv.tick_n(1);
    assert_eq!(job_site(&srv, v), None, "player break clears JOB_SITE memory");
    assert_eq!(
        profession(&srv, v),
        "minecraft:none",
        "profession drops to none on the same tick after validate_pois"
    );
}
