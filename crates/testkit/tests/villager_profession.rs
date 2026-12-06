//! Villager job-site acquisition (M6 acceptance 1): a villager next to a
//! lectern claims it (`AcquirePoi`), becomes a librarian and offers level-1
//! trades from the `mc_loot` trade registry.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Vill";

/// `(profession, level, offers.len())` of the first villager.
fn villager(server: &beichen_server::Server) -> (String, i32, usize) {
    let e = server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:villager")
        .expect("villager live");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { profession, level, offers, .. } = &mob.variant else {
        panic!("not a villager")
    };
    (profession.clone(), *level, offers.len())
}

#[test]
fn villager_claims_a_lectern_and_becomes_a_librarian() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // A librarian job site (the lectern POI) next to the player.
    srv.cmd("setblock 1 201 0 minecraft:lectern");
    // An unprofessed villager two blocks away.
    let out = srv.cmd(
        "summon minecraft:villager 2 201 0 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    assert!(out.contains("Summoned"), "summon failed: {out}");
    // `AcquirePoi` (`AcquirePoi`): the first pass only arms
    // `nextScheduledStart = gameTime + nextInt(20)` and returns; the scan —
    // the ticket and the POTENTIAL_JOB_SITE — lands 0..20 ticks later, and
    // `AssignProfessionFromJobSite` accepts it on the tick after that.
    srv.tick_n(40);
    let (profession, level, offers) = villager(&srv.server);
    assert_eq!(profession, "minecraft:librarian", "lectern POI assigns the profession");
    assert_eq!(level, 1, "a fresh profession starts at level 1");
    assert!(offers > 0, "level-1 librarian trades generated ({offers})");
    // The claimed POI carries no free ticket any more (`PoiRecord.acquireTicket`).
    let poi_pos = mc_data::math::BlockPos::new(1, 201, 0);
    let claimed = srv
        .server
        .level_mut(Default::default())
        .poi
        .find_closest_with_type(
            |t| t.name == "minecraft:librarian",
            poi_pos,
            8,
            beichen_world::poi::Occupancy::HasSpace,
        );
    assert!(claimed.is_none(), "the lectern's single ticket is taken");
}

/// `(profession, level, finalized, offers.len())` of the first villager.
fn villager_full(server: &beichen_server::Server) -> (String, i32, bool, usize) {
    let e = server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:villager")
        .expect("villager live");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { profession, level, finalized, offers, .. } = &mob.variant else {
        panic!("not a villager")
    };
    (profession.clone(), *level, *finalized, offers.len())
}

/// `AssignProfessionFromJobSite.create` +
/// `VillagerData.withProfession` (`VillagerData`): adoption keeps
/// the villager's level and the `VillagerDataFinalized` flag, and the draw is
/// `Villager.updateTrades` → `getTrades(level)` at that same level
/// (`Villager`) — not a forced level 1.
#[test]
fn job_site_adoption_keeps_the_level_and_the_finalized_flag() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("setblock 1 201 0 minecraft:lectern");
    // An unemployed level-3 villager that is already finalized (a saved
    // villager always loads finalized — `Villager`).
    let out = srv.cmd(
        "summon minecraft:villager 2 201 0 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:3},VillagerDataFinalized:1b}",
    );
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let events = c.entity_events.len();
    // `AcquirePoi` arms `nextScheduledStart = gameTime + nextInt(20)` on the
    // first pass and scans on a later one (`AcquirePoi`).
    srv.tick_n(40);
    let (profession, level, finalized, offers) = villager_full(&srv.server);
    assert_eq!(profession, "minecraft:librarian", "the lectern assigns the profession");
    assert_eq!(level, 3, "adoption keeps the villager's level (no forced 1)");
    assert!(finalized, "adoption does not clear VillagerDataFinalized");
    assert!(offers > 0, "level_3 librarian trades generated ({offers})");
    // `AssignProfessionFromJobSite` broadcasts entity event 14 on the move.
    c.sync(&mut srv, 2);
    let vid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:villager")
        .map(|e| e.eid)
        .expect("villager");
    assert!(
        c.entity_events[events..].iter().any(|&(e, id)| e == vid && id == 14),
        "entity event 14 (VILLAGER_HAPPY on adoption), saw {:?}",
        &c.entity_events[events..]
    );
}

/// The draw is the trade set of the KEPT level, not level_1: every librarian
/// set asks for the same `amount` (2) but the pools differ, so the result
/// items identify the pool. A level-5 librarian can only give the two level-5
/// candles (`trade_tags/librarian/level_5.json`), while level 1 gives paper,
/// a bookshelf or an enchanted book.
#[test]
fn job_site_adoption_draws_the_trade_set_of_the_kept_level() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("setblock 1 201 0 minecraft:lectern");
    let out = srv.cmd(
        "summon minecraft:villager 2 201 0 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:5},VillagerDataFinalized:1b}",
    );
    assert!(out.contains("Summoned"), "summon failed: {out}");
    // `AcquirePoi` arms `nextScheduledStart = gameTime + nextInt(20)` on the
    // first pass and scans on a later one (`AcquirePoi`).
    srv.tick_n(40);
    let (profession, level, _, offers) = villager_full(&srv.server);
    assert_eq!(profession, "minecraft:librarian");
    assert_eq!(level, 5, "level 5 survives adoption");
    assert!(offers > 0, "level-5 offers generated ({offers})");
    let results: Vec<String> = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:villager")
        .and_then(|e| match &e.data {
            EntData::Mob(mob) => match &mob.variant {
                MobVariant::Villager { offers, .. } => Some(
                    offers
                        .iter()
                        .map(|o| o.result.item.name().to_string())
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            },
            _ => None,
        })
        .expect("villager offers");
    assert!(
        results
            .iter()
            .all(|r| r == "minecraft:yellow_candle" || r == "minecraft:red_candle"),
        "the offers come from librarian/level_5's candle pool, got {results:?}"
    );
}

#[test]
fn adopting_the_farmer_profession_rebuilds_the_brain_with_the_farmer_weights() {
    // `AssignProfessionFromJobSite` ends the adoption with
    // `body.refreshBrain(level)` (`Villager`): `stopAll`, a fresh
    // `BRAIN_PROVIDER.makeBrain(this, oldBrain.pack())`, then the goal packages
    // for the new profession — so the WORK `RunOne` picks up the farmer's
    // `HarvestFarmland` 2 / `UseBonemeal` 4 weights
    // (`VillagerGoalPackages`) and the packed memories survive.
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("setblock 1 201 0 minecraft:composter");
    let out = srv.cmd(
        "summon minecraft:villager 2 201 0 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:villager")
        .map(|e| e.eid)
        .expect("villager live");
    // A memory that must survive the rebuild (`oldBrain.pack()`).
    {
        let e = srv.server.entity_of_mut(eid).expect("villager");
        let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
        let brain = m.ai.brain.as_mut().expect("the villager has a brain");
        brain.set(mc_ai::brain::MemoryModuleType::HeardBellTime, mc_ai::brain::MemoryValue::Unit);
    }
    // `AcquirePoi` arms the scan and claims 0..20 ticks later
    // (`AcquirePoi`).
    srv.tick_n(40);
    let (profession, _, _) = villager(&srv.server);
    assert_eq!(profession, "minecraft:farmer", "the composter assigns the farmer profession");
    let e = srv.server.entity_of(eid).expect("villager");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    let brain = m.ai.brain.as_ref().expect("the brain was rebuilt, not dropped");
    assert!(
        brain.has_memory(mc_ai::brain::MemoryModuleType::HeardBellTime),
        "the packed memory survived refreshBrain"
    );
}
