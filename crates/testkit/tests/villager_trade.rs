//! Villager trading end to end (M6): right-clicking a villager opens the
//! `MerchantMenu`, `ServerboundSelectTrade` fills the payment slots from the
//! player inventory (`MerchantMenu.tryMoveItems`), and taking the result
//! consumes the payment, hands over the result and rewards the villager's
//! trade XP (`MerchantResultSlot.onTake` → `Villager.notifyTrade` →
//! `rewardTradeXp`, `Villager`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "Trader";

/// One librarian trade: 24 paper → 1 emerald, 12 uses, 7 villager XP.
/// Level 2 so vanilla's `ResetProfession` (`ResetProfession`, which
/// only fires at `level() <= 1` with zero XP and no job site) leaves the
/// summoned profession alone. The career test below needs a level-1 villager
/// and uses [`LEVEL1_OFFER_NBT`].
const OFFER_NBT: &str = concat!(
    "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:2},",
    "Offers:{Recipes:[{buy:{id:\"minecraft:paper\",count:24},",
    "sell:{id:\"minecraft:emerald\",count:1},maxUses:12,xp:7,priceMultiplier:0.05F}]}}"
);


/// Model a fresh trading day even when the imported world's age exceeds half a
/// day. `/time set` changes the work schedule, not the age used by catch-up.
fn summon_today(srv: &mut TestServer, z: i32) {
    let now = srv.server.overworld().world_ticks.game_time();
    let nbt = OFFER_NBT.strip_prefix('{').unwrap();
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 {z} {{LastRestock:{now}L,{nbt}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
}

/// The level-1 variant for the career test, which measures the 1 → 2 level-up
/// (`Villager.increaseMerchantCareer`, `Villager`). The villager
/// holds a job site there, so `ResetProfession` cannot fire.
const LEVEL1_OFFER_NBT: &str = concat!(
    "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:1},",
    "Xp:1,",
    "Offers:{Recipes:[{buy:{id:\"minecraft:paper\",count:24},",
    "sell:{id:\"minecraft:emerald\",count:1},maxUses:12,xp:7,priceMultiplier:0.05F}]}}"
);

/// Give the just-summoned villager a `JOB_SITE` so vanilla's `ResetProfession`
/// (`ResetProfession`, `i.absent(JOB_SITE)`) does not fire on it.
/// The trade tests measure trading, not profession persistence.
///
/// The position must be a REAL job site: the CORE package's
/// `ValidateNearbyPoi(JOB_SITE)` (`VillagerGoalPackages`) erases a
/// claim whose block is not the profession's POI, so a made-up cell would be
/// dropped on the next tick.
fn hold_job_site(srv: &mut TestServer, x: i32, y: i32, z: i32) {
    let mut ids: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:villager"))
        .map(|e| e.eid)
        .collect();
    ids.sort_unstable();
    let eid = *ids.last().expect("villager live");
    let e = srv.server.entity_of_mut(eid).expect("villager");
    let EntData::Mob(mob) = &mut e.data else { panic!("mob") };
    let MobVariant::Villager { job_site, .. } = &mut mob.variant else {
        panic!("villager")
    };
    *job_site = Some((x, y, z));
}

/// Every test summons its villager at (0, 201, 2) (one at (0, 201, 3)). The helpers return the villager nearest that point,
/// not the first villager in the level, so a second villager in the level cannot be read by mistake. (Defensive: the buy
/// test saw exactly one villager, so this is not the cause of the wave103 uses-count failure.)
fn nearest_villager(server: &beichen_server::Server) -> &beichen_server::entity::store::NonPlayerEntity {
    let (x, y, z) = (0.0_f64, 201.0_f64, 2.0_f64);
    server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:villager")
        .min_by(|a, b| {
            let d = |e: &beichen_server::entity::store::NonPlayerEntity| {
                let p = e.feet_pos();
                (p.x - x).powi(2) + (p.y - y).powi(2) + (p.z - z).powi(2)
            };
            d(a).total_cmp(&d(b))
        })
        .expect("villager live")
}

/// `(eid, villager xp, profession level, offer-0 uses)`.
fn villager(server: &beichen_server::Server) -> (i32, i32, i32, i32) {
    let e = nearest_villager(server);
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { level, xp, offers, .. } = &mob.variant else {
        panic!("not a villager")
    };
    (e.eid, *xp, *level, offers.get(0).map(|o| o.uses).unwrap_or(-1))
}

fn orbs(server: &beichen_server::Server) -> usize {
    server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::Orb { .. }))
        .count()
}

fn item_name(slot: &mc_protocol::item::Slot) -> Option<&str> {
    slot.0.as_ref().map(|s| s.item.name())
}

#[test]
fn buying_a_trade_transfers_items_and_grants_trade_xp() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.give(N, "paper", 40);
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 2 {OFFER_NBT}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    // Hold a JOB_SITE from the first tick: `ResetProfession`
    // (`ResetProfession`) strips a level-1, zero-XP profession
    // from a villager with no job site, which would re-roll these offers.
    // A real lectern POI for the held job site (`ValidateNearbyPoi`), placed
    // 6 blocks from the villager (z 2 → 8), beyond `WorkAtPoi`'s reach (`DISTANCE = 1.73`,
    // `WorkAtPoi`, `closerToCenterThan(body.position(), 1.73)`). An
    // adjacent job site lets the villager's 50% work roll (every 300 ticks,
    // `WorkAtPoi`) run `WorkAtPoi.start` → `Villager.restock`
    // (`WorkAtPoi`), which resets every offer's `uses` to 0 after a
    // trade. Whether that roll lands inside the test's barrier window depends
    // on load, so the trade test must not sit in reach of its job site.
    srv.cmd("setblock 0 201 8 minecraft:lectern");
    hold_job_site(&mut srv, 0, 201, 8);
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    assert_eq!(c.inv_count("paper"), 40, "paper granted");
    let (vid, xp0, level0, uses0) = villager(&srv.server);
    assert_eq!((xp0, level0, uses0), (0, 2, 0), "fresh villager");

    // `AbstractVillager.mobInteract` → `openTradingScreen`.
    c.interact_entity(&mut srv, vid, 0);
    assert_eq!(item_name(&c.open_stack(0)), None, "payment slot empty");

    // `ServerboundSelectTradePacket` → `setSelectionHint` + `tryMoveItems`:
    // the whole stack moves into the payment slot (`moveFromInventoryToPaymentSlot`
    // fills up to the max stack size, `MerchantMenu`).
    c.select_trade(&mut srv, 0);
    assert_eq!(
        item_name(&c.open_stack(0)),
        Some("minecraft:paper"),
        "payment slot auto-filled"
    );
    assert_eq!(c.open_stack(0).0.as_ref().map(|s| s.count), Some(40));
    assert_eq!(c.inv_count("paper"), 0, "the stack moved out of the inventory");
    assert_eq!(
        item_name(&c.open_stack(2)),
        Some("minecraft:emerald"),
        "result slot holds the trade result"
    );

    // Take the result (`MerchantResultSlot.onTake`).
    c.click_open(&mut srv, 2);
    assert_eq!(
        c.open_stack(0).0.as_ref().map(|s| s.count),
        Some(16),
        "24 of the 40 paper consumed"
    );
    assert_eq!(
        c.carried_name(),
        Some("minecraft:emerald"),
        "the emerald is on the cursor"
    );
    assert_eq!(item_name(&c.open_stack(2)), None, "result slot cleared");

    // `notifyTrade` + `rewardTradeXp`.
    let (_, xp1, level1, uses1) = villager(&srv.server);
    assert_eq!(uses1, 1, "offer.increaseUses");
    assert_eq!(xp1, 7, "villagerXp += offer.xp");
    assert_eq!(level1, 2, "10 XP threshold arms the timer, not the level");
    // `rewardTradeXp` spawns `3 + r(4)` XP at the villager; the player stands
    // within pickup range, so the orb may already be collected — accept
    // either the live orb or the collected player XP.
    srv.tick_n(2);
    assert!(
        orbs(&srv.server) >= 1 || srv.player(N).xp_total > 0,
        "rewardTradeXp spawns an experience orb (orbs={}, player xp={})",
        orbs(&srv.server),
        srv.player(N).xp_total
    );
    // The emerald lands in the player inventory when the cursor is emptied.
    c.click_open(&mut srv, 3);
    c.until(&mut srv, "the trade result reaches the inventory", 400, |c| c.inv_count("emerald") == 1);
    assert_eq!(c.inv_count("emerald"), 1, "the trade result reached the inventory");
}

/// `(eid, xp, level, offer-0 (uses, max_uses), offer count)`.
fn villager_full(server: &beichen_server::Server) -> (i32, i32, i32, (i32, i32), usize) {
    let e = server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:villager")
        .expect("villager live");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { level, xp, offers, .. } = &mob.variant else {
        panic!("not a villager")
    };
    let first = offers.get(0).map(|o| (o.uses, o.max_uses)).unwrap_or((-1, -1));
    (e.eid, *xp, *level, first, offers.len())
}

/// One trade: select offer 0, take the result, clear the cursor into the
/// player inventory (`ServerboundSelectTrade` + `MerchantResultSlot.onTake`).
fn trade(c: &mut FakeClient, srv: &mut TestServer) {
    c.select_trade(srv, 0);
    c.click_open(srv, 2);
    c.click_open(srv, 3);
}

/// Vanilla restocks a villager only while it works at its claimed job site
/// (`WorkAtPoi` → `Villager.shouldRestock`): a librarian summoned without a
/// job-site POI keeps the offer's `uses` across trades. The 10-XP level-up is
/// IMMEDIATE in 26.3 (`rewardTradeXp`, `Villager`): the deleted
/// 40-tick `updateMerchantTimer` used to defer `increaseMerchantCareer`
/// ( → `updateTrades`) until the screen closed; now the
/// new level's trades are appended at the trade itself, still keeping the
/// traded offers and their `uses`.
#[test]
fn uses_survive_without_a_job_site() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.give(N, "paper", 96);
    // Level 1 with 1 XP: `ResetProfession` (`ResetProfession`)
    // needs `getVillagerXp() == 0`, so the one point keeps the profession
    // even though this test deliberately holds no job site. The career path
    // needs level 1 (`Villager.getVillagerLevelXp(2)` is 70, so 14 XP cannot
    // reach level 3).
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 2 {LEVEL1_OFFER_NBT}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.tick_n(40);
    c.sync(&mut srv, 4);
    let (vid, xp0, level0, first0, count0) = villager_full(&srv.server);
    assert_eq!((xp0, level0, first0), (1, 1, (0, 12)), "fresh villager");
    assert!(count0 >= 1, "at least the summoned offer");

    // The villager may have strolled during the warm-up (IDLE's
    // `VillageBoundRandomStroll`); stand next to it before the click.
    let vpos = srv.server.entity_of(vid).expect("villager").pos;
    srv.tp(N, vpos.x, vpos.y, vpos.z - 1.5);
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, vid, 0);
    trade(&mut c, &mut srv);
    let (_, xp1, level1, first1, _) = villager_full(&srv.server);
    assert_eq!(first1, (1, 12), "offer 0 used once");
    assert_eq!((xp1, level1), (8, 1), "7 XP from the trade, no level-up yet");

    trade(&mut c, &mut srv);
    let (_, _xp2, level2, first2, _count2) = villager_full(&srv.server);
    assert_eq!(first2, (2, 12), "both trades consumed the offer's uses");
    assert_eq!(
        level2, 2,
        "26.3 levels the villager at the second trade itself, not after the screen"
    );
    c.close_menu(&mut srv);
    srv.tick_n(2);
    let (_, xp3, level3, _, _count3) = villager_full(&srv.server);
    assert_eq!(
        (xp3, level3),
        (15, 2),
        "26.3 levels the villager at the trade (Villager)"
    );
    let (_, xp4, level4, first4, count4) = villager_full(&srv.server);
    assert_eq!((xp4, level4), (15, 2), "increaseMerchantCareer (Villager)");
    assert_eq!(first4, (2, 12), "offer 0 and its uses survive the level-up");
    assert!(count4 > count0, "the level-2 trades are appended ({count0} -> {count4})");
    // The level-up always applies REGENERATION 200 (`Villager`).
    let e = srv.server.entity_of(vid).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    assert!(
        mob.living
            .effects
            .contains_key(&beichen_server::gameplay::health::effect_id("minecraft:regeneration")),
        "the level-up expiry applies REGENERATION 200"
    );

    // Past the 2400-tick restock cooldown: with no job site the villager
    // never enters `WorkAtPoi`, so nothing may reset the offer.
    srv.tick_n(2600);
    let (_, xp5, level5, first5, _) = villager_full(&srv.server);
    assert_eq!(first5, (2, 12), "no job site: uses survive the restock cooldown");
    assert_eq!((xp5, level5), (15, 2), "xp and level unchanged past the cooldown");
}

/// `(offer-0 (uses, max_uses), demand, restocks_today, level)`.
fn offer_state(server: &beichen_server::Server) -> ((i32, i32), i32, i32, i32) {
    let e = server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:villager")
        .expect("villager live");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { offers, restocks_today, level, .. } = &mob.variant else {
        panic!("not a villager")
    };
    let first = offers.get(0).map(|o| (o.uses, o.max_uses)).unwrap_or((-1, -1));
    let demand = offers.get(0).map(|o| o.demand).unwrap_or(0);
    (first, demand, *restocks_today, *level)
}

/// The positive half of `shouldRestock` (`Villager`): a
/// librarian with a claimed lectern restocks through the `WorkAtPoi` work
/// step (`WorkAtPoi` — one attempt per 300 game ticks behind a
/// 50% roll) — the first restock of the day goes through
/// (`allowedToRestock`'s `numberOfRestocksToday == 0`), the second needs
/// `+2400` game ticks, and a third never happens (two per day).
#[test]
fn working_at_a_job_site_restocks_twice_a_day() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    // The trader stands east of the lectern, not on the cell the villager's path to it uses. The fake
    // client never moves, so a trader on that cell is a fixed obstacle: the villager walks into it, the
    // navigator's path never completes, and the work step cannot reach the job site. A real client is
    // shoved aside by the push (`LivingEntity.isPushable`); the fake client is not.
    srv.tp(N, 2.5, 201.0, 1.5);
    c.sync(&mut srv, 4);
    srv.give(N, "paper", 96);
    // Pin the schedule to WORK (2000..9000, `villager_schedule.json`): the
    // work step — the restock — runs only there (`VillagerGoalPackages`). The clock is frozen
    // so the WORK window cannot run out during the waits, whose tick counts vary with host load.
    let out = srv.cmd("gamerule advance_time false");
    assert!(out.contains("Game rule advance_time is now set to false"), "the clock freeze applies: {out}");
    srv.cmd("time set 3000");
    // The librarian's own job site next to it: `AcquirePoi` claims it (an
    // employed villager matches its own POI type, `VillagerProfession`).
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    summon_today(&mut srv, 2);
    // Hold a JOB_SITE from the first tick: `ResetProfession`
    // (`ResetProfession`) strips a level-1, zero-XP profession
    // from a villager with no job site, which would re-roll these offers.
    hold_job_site(&mut srv, 0, 201, 1);
    srv.tick_n(40);
    c.sync(&mut srv, 4);
    let (vid, _, _, first0, _) = villager_full(&srv.server);
    assert_eq!(first0, (0, 12), "lectern claimed, offer untouched");
    {
        let e = srv.server.entity_of(vid).expect("villager");
        let EntData::Mob(m) = &e.data else { panic!("mob") };
        let MobVariant::Villager { profession, job_site, .. } = &m.variant else { panic!() };
        assert_eq!(profession, "minecraft:librarian", "profession survives");
        assert!(job_site.is_some(), "the job site survives ValidateNearbyPoi ({job_site:?})");
    }

    c.interact_entity(&mut srv, vid, 0);
    trade(&mut c, &mut srv);
    let (_, xp1, level1, _, _) = villager_full(&srv.server);
    assert_eq!(xp1, 7, "the trade granted its 7 xp");
    assert_eq!(level1, 2, "10-XP threshold arms the deferred level-up, not the level yet");
    // The first restock of the day fires on a work step: `restock()` runs
    // `updateDemand` first (2 * uses - maxUses = -10 for one use) and then
    // resets the uses (`MerchantOffer`).
    // `WorkAtPoi` needs the villager within 1.73 of the lectern
    // (`WorkAtPoi`). Place it there and pin WORK: the brain's
    // `StrollToPoi(JOB_SITE, …)` has `maxDistance = 10`
    // (`VillagerGoalPackages`), so a villager that drifted past
    // that on the 100-block harness platform never walks back, and the trade
    // leaves it in IDLE where `WorkAtPoi` never runs.
    if let Some(e) = srv.server.entity_of_mut(vid) {
        e.pos = mc_data::math::Vec3::new(0.5, 202.0, 2.5);
        e.vel = mc_data::math::Vec3::default();
        if let EntData::Mob(mob) = &mut e.data {
            if let Some(brain) = &mut mob.ai.brain {
                brain.set_active_activity(mc_ai::brain::Activity::Work);
            }
        }
    }
    let site = (0.0f64, 201.0f64, 1.0f64);
    c.until_server(&mut srv, "the villager reaches its lectern", 40000, |s| {
        s.entity_of(vid)
            .map(|e| {
                let p = e.feet_pos();
                let d = (p.x - (site.0 + 0.5)).powi(2)
                    + (p.y - site.1).powi(2)
                    + (p.z - (site.2 + 0.5)).powi(2);
                d < 1.73 * 1.73
            })
            .unwrap_or(false)
    });
    c.until_server(&mut srv, "the first restock of the day", 20000, |s| {
        offer_state(s).2 == 1
    });
    let (first2, demand2, restocks2, _) = offer_state(&srv.server);
    assert_eq!(first2, (0, 12), "restock() resets the offer's uses");
    assert_eq!(demand2, -10, "restock() runs updateDemand (uses=1 -> -10)");
    assert_eq!(restocks2, 1, "numberOfRestocksToday = 1");

    trade(&mut c, &mut srv);
    c.close_menu(&mut srv);
    // Still inside the 2400-tick cooldown: the used offer stays used until
    // `gameTime > lastRestock + 2400` (`Villager`). The closed
    // screen also releases the deferred level-up timer.
    srv.tick_n(100);
    let (first3, _, restocks3, level3) = offer_state(&srv.server);
    assert_eq!(first3, (1, 12), "inside the cooldown the offer stays used");
    assert_eq!((restocks3, level3), (1, 2), "one restock so far; the 10 XP arms the timer, not the level");
    c.until_server_diag(
        &mut srv,
        "the second restock of the day",
        4800,
        |s| offer_state(s).2 == 2,
        |t| format!("{} | {} | {}", restock_state(t), villager_brain_state(t), nav_state(t)),
    );
    let (first4, _, restocks4, _) = offer_state(&srv.server);
    assert_eq!(first4, (0, 12), "the second restock resets the offer");
    assert_eq!(restocks4, 2, "numberOfRestocksToday = 2");
    // The second restock left the villager at the lectern, possibly past the trader's reach: move the
    // trader beside it for the second trade (the first trade is done, so the trader no longer matters to the route).
    let v = srv.server.entity_of(vid).expect("villager").feet_pos();
    srv.tp(N, v.x + 1.5, 201.0, v.z);
    srv.tick_n(2);
    c.interact_entity(&mut srv, vid, 0);
    trade(&mut c, &mut srv);
    c.close_menu(&mut srv);
    srv.tick_n(2500);
    let (first5, _, restocks5, _) = offer_state(&srv.server);
    assert_eq!(first5, (1, 12), "two restocks used up: no third restock today");
    assert_eq!(restocks5, 2, "still two restocks today");
}

/// The day-count clause of `shouldRestock` (`Villager`): a new
/// overworld day (`Timelines.OVERWORLD_DAY` period count) runs
/// `resetNumberOfRestocks` → `catchUpDemand` — the
/// missed restocks reset the uses and run `updateDemand` once per miss —
/// and the fresh offers stop the step before `restock()`.
#[test]
fn a_new_day_catches_up_demand_and_resets_uses() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // Start on overworld day 1 (`time_of_day / 24000`): the day-count clause
    // needs `lastRestockCheckDay > 0` (`Villager`), which day 0
    // cannot provide.
    srv.cmd("time set 30000");
    srv.give(N, "paper", 96);
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    summon_today(&mut srv, 2);
    // Hold a JOB_SITE from the first tick: `ResetProfession`
    // (`ResetProfession`) strips a level-1, zero-XP profession
    // from a villager with no job site, which would re-roll these offers.
    hold_job_site(&mut srv, 0, 201, 1);
    srv.tick_n(40);
    c.sync(&mut srv, 4);
    let (vid, _, _, _, _) = villager_full(&srv.server);

    // Trade + first-of-day restock (this also stamps `lastRestockCheckDay`).
    // The villager strolls during IDLE, so re-anchor next to it first — an
    // interact from out of reach never opens the merchant screen.
    let vpos = srv.server.entity_of(vid).expect("villager").pos;
    let (vx, vy, vz) = (vpos.x, vpos.y, vpos.z);
    srv.tp(N, vx, vy, vz - 1.5);
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, vid, 0);
    trade(&mut c, &mut srv);
    // `WorkAtPoi` needs the villager standing within 1.73 of its job site
    // (`WorkAtPoi`). Put it beside the lectern directly: the
    // brain's `StrollToPoi(JOB_SITE, …)` only fires within `maxDistance = 10`
    // (`VillagerGoalPackages`), so a villager that wandered past
    // that on the 100-block harness platform never walks back and the work
    // step — with the restock — can never run.
    if let Some(e) = srv.server.entity_of_mut(vid) {
        e.pos = mc_data::math::Vec3::new(0.5, 202.0, 2.5);
        e.vel = mc_data::math::Vec3::default();
        // Pin the villager back into WORK: `WorkAtPoi` is a WORK-activity
        // behaviour (`VillagerGoalPackages`), and the IDLE
        // package the villager fell into while trading has no work step.
        if let EntData::Mob(mob) = &mut e.data {
            if let Some(brain) = &mut mob.ai.brain {
                brain.set_active_activity(mc_ai::brain::Activity::Work);
            }
        }
    }
    // The customer leaves before the work step. An open merchant screen keeps the
    // villager's trading player set, and `LookAndFollowTradingPlayerSink` (core, priority 3,
    // `VillagerGoalPackages`) holds it within 4 blocks of the customer, so the WORK
    // step (priority 5) never runs. Closing the screen clears the trading player.
    c.close_menu(&mut srv);
    let site = (0.0f64, 201.0f64, 1.0f64);
    c.until_server(&mut srv, "the villager reaches its lectern", 40000, |s| {
        s.entity_of(vid)
            .map(|e| {
                let p = e.feet_pos();
                let d = (p.x - (site.0 + 0.5)).powi(2)
                    + (p.y - (site.1 + 0.5)).powi(2) // WorkAtPoi: closerToCenterThan (block centre), WorkAtPoi/56
                    + (p.z - (site.2 + 0.5)).powi(2);
                d < 1.73 * 1.73
            })
            .unwrap_or(false)
    });
    c.until_server_diag(&mut srv, "the first restock of the day", 20000, |s| {
        offer_state(s).2 == 1
    }, villager_brain_state);
    // One more trade on the fresh offer, then flip to the next overworld day
    // (`Timelines.OVERWORLD_DAY` period count = `time_of_day / 24000`) —
    // the day-count clause needs `lastRestockCheckDay > 0`, so the world day
    // is moved past 0 before the first check stamps it. The screen reopens
    // beside the villager (the customer is back, so the villager follows it
    // again until the screen closes).
    let vpos = srv.server.entity_of(vid).expect("villager").pos;
    srv.tp(N, vpos.x, vpos.y, vpos.z - 1.5);
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, vid, 0);
    trade(&mut c, &mut srv);
    c.until_server(&mut srv, "the second trade lands", 200, |s| {
        offer_state(s).0 .0 == 1
    });
    // `shouldRestock` (and so `catchUpDemand`) runs only inside `WorkAtPoi.start`,
    // which needs the customer gone: close the screen before the day changes.
    c.close_menu(&mut srv);
    srv.cmd("time set 54000");
    // `catchUpDemand`: `missedUpdates = 2 - 1 = 1` → `resetUses` +
    // `updateDemand` (uses=0 → demand -12 on top of the restock's -10).
    c.until_server(&mut srv, "the new day resets the daily counter", 3000, |s| {
        offer_state(s).2 == 0
    });
    let (first, demand, restocks, _) = offer_state(&srv.server);
    assert_eq!(first, (0, 12), "catchUpDemand resets the uses");
    assert_eq!(demand, -22, "catchUpDemand runs updateDemand once per missed restock");
    assert_eq!(restocks, 0, "resetNumberOfRestocks");
}

/// `AbstractVillager.getOffers` lazy init (`AbstractVillager`):
/// a villager summoned with a profession but without an `Offers` tag fills
/// its current-level trade set on first access — `Villager.updateTrades`
/// (`Villager`) draws `librarian/level_3` for a level-3
/// librarian (the level-N set, not level 1).
#[test]
fn summoned_villager_generates_its_level_offers_on_first_open() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let out = srv.cmd(
        "summon minecraft:villager 0 201 2 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:3}}",
    );
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let (vid, _, level, _, count) = villager_full(&srv.server);
    assert_eq!((level, count), (3, 0), "no Offers NBT: the lazy init is armed");

    // `AbstractVillager.getOffers()` runs the lazy `updateTrades` fill.
    c.interact_entity(&mut srv, vid, 0);
    let (_, _, _, _, count) = villager_full(&srv.server);
    assert_eq!(count, 2, "librarian level-3 draws its TradeSet amount (2 of 3)");
    // The results are the level-3 pool's (ink sacs → emerald, book → the
    // enchanted book trade, emerald → glass) — never the level-1 pool's
    // bookshelf/paper trades.
    let e = srv.server.entity_of(vid).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { offers, .. } = &mob.variant else {
        panic!("not a villager")
    };
    for offer in offers.iter() {
        let result = offer.result.item.name();
        assert!(
            ["minecraft:emerald", "minecraft:enchanted_book", "minecraft:glass"].contains(&result),
            "level-3 result {result}"
        );
    }
}

/// `Villager.mobInteract`'s `noOffers` path (`Villager`): an
/// employed-by-nothing villager generates no offers (`VillagerProfession
/// .getTrades` returns null for NONE), so a main-hand click sets the 40-tick
/// unhappy counter instead of opening the trade screen.
#[test]
fn clicking_a_villager_without_offers_sets_the_unhappy_counter() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let out = srv.cmd(
        "summon minecraft:villager 0 201 2 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let (vid, _, _, _, count) = villager_full(&srv.server);
    assert_eq!(count, 0, "a NONE villager has no trades");

    c.interact_entity(&mut srv, vid, 0);
    c.sync(&mut srv, 4);
    // `Villager.setUnhappy` → `makeSound(VILLAGER_NO)` (`Villager`).
    assert_eq!(
        sounds_named(&c, "minecraft:entity.villager.no"),
        1,
        "the unhappy click plays VILLAGER_NO once"
    );
    let e = srv.server.entity_of(vid).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { unhappy, offers_init, offers, .. } = &mob.variant else {
        panic!("not a villager")
    };
    assert!(
        *unhappy > 0 && *unhappy <= 40,
        "setUnhappy arms the 40-tick counter (Villager), got {unhappy}"
    );
    assert!(*offers_init, "the lazy init ran and produced the empty NONE list");
    assert!(offers.is_empty(), "still no offers");
    // `Villager.tick`'s decrement runs the counter down.
    srv.tick_n(50);
    let e = srv.server.entity_of(vid).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { unhappy, .. } = &mob.variant else {
        panic!("not a villager")
    };
    assert_eq!(*unhappy, 0, "the unhappy counter ticks down");
}

/// Count `Sound` packets the client received for one sound event.
fn sounds_named(c: &FakeClient, name: &str) -> usize {
    let want = SoundEvent::named(name);
    assert_ne!(want, SoundEvent::Reference(0), "{name} resolves in the sound_event registry");
    c.all::<wp::Sound>().iter().filter(|s| s.sound == want).count()
}

/// `ClientboundMerchantOffersPacket` on open carries the trader's level and
/// XP plus the progress-bar and restock flags (`Merchant.openTradingScreen`,
/// `Merchant`; `AbstractVillager.showProgressBar`,
/// `AbstractVillager`; `Villager.canRestock`, `Villager`).
#[test]
fn opening_a_villager_sends_level_xp_and_the_progress_and_restock_flags() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 2 {OFFER_NBT}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    // Hold a JOB_SITE from the first tick: `ResetProfession`
    // (`ResetProfession`) strips a level-1, zero-XP profession
    // from a villager with no job site, which would re-roll these offers.
    // A real lectern POI for the held job site (`ValidateNearbyPoi`).
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    hold_job_site(&mut srv, 0, 201, 1);
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let (vid, _, _, _) = villager(&srv.server);
    c.interact_entity(&mut srv, vid, 0);
    c.sync(&mut srv, 2);
    let p = c.last::<wp::MerchantOffers>().expect("merchant offers sent on open");
    assert_eq!(p.offers.len(), 1, "the one summoned offer");
    assert_eq!(
        (p.villager_level, p.villager_xp, p.show_progress, p.can_restock),
        (2, 0, true, true),
        "villager: level 2, xp 0, progress bar and restock flags set"
    );
}

/// `MerchantMenu.quickMoveStack` on the result (`MerchantMenu`):
/// the shift-click loop (`AbstractContainerMenu.doClick` QUICK_MOVE) takes
/// every trade the payment still affords. Each take is a `notifyTrade` on
/// the trader (`MerchantResultSlot.onTake`, `MerchantResultSlot`):
/// uses and trade XP land on the villager, the 10-XP level-up stays deferred
/// while the screen is open (`Villager`), and the shift-click
/// result reaches the inventory.
#[test]
fn shift_click_result_takes_every_affordable_trade_and_writes_each_back() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.give(N, "paper", 96);
    // The default clock (6186) is inside the WORK window (2000..9000), and a fresh villager's
    // `WorkAtPoi` may restock once game time passes 300 (`WorkAtPoi`, `lastCheck` starts at 0).
    // Whether the trades land before or after that depends on how many ticks the client waits took, which
    // varies with host load. Freezing the clock at 1000 keeps the villager off WORK, so no restock can
    // interleave with the trades this test checks.
    let out = srv.cmd("gamerule advance_time false");
    assert!(out.contains("Game rule advance_time is now set to false"), "the clock freeze applies: {out}");
    srv.cmd("time set 1000");
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 2 {OFFER_NBT}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    // Hold a JOB_SITE from the first tick: `ResetProfession`
    // (`ResetProfession`) strips a level-1, zero-XP profession
    // from a villager with no job site, which would re-roll these offers.
    // A real lectern POI for the held job site (`ValidateNearbyPoi`).
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    hold_job_site(&mut srv, 0, 201, 1);
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let (vid, _, _, _) = villager(&srv.server);
    c.interact_entity(&mut srv, vid, 0);
    // `tryMoveItems` fills the payment slot up to the paper's max stack (64).
    c.select_trade(&mut srv, 0);
    assert_eq!(c.open_stack(0).0.as_ref().map(|s| s.count), Some(64), "payment slot holds one max stack");

    c.shift_click_open(&mut srv, 2);
    c.sync(&mut srv, 2);
    // 64 → 40 → 16 paper: two affordable trades; the third needs 24.
    assert_eq!(c.open_stack(0).0.as_ref().map(|s| s.count), Some(16), "two trades consumed 48 paper");
    assert_eq!(item_name(&c.open_stack(2)), None, "no third trade affordable: result empty");
    c.until(&mut srv, "both emeralds reach the inventory", 400, |c| c.inv_count("emerald") == 2);
    let (vid2, xp, level, uses) = villager(&srv.server);
    assert_eq!(vid2, vid, "same villager");
    assert_eq!(uses, 2, "each shift-click take ran notifyTrade on the trader: {}", restock_state(&srv));
    assert_eq!(xp, 14, "2 x 7 trade xp written back");
    assert_eq!(level, 2, "the 10-XP level-up is deferred while trading");
}

/// `AbstractVillager.notifyTradeUpdated` (`AbstractVillager`):
/// `updateSellItem` (`MerchantContainer`) plays `VILLAGER_YES` when
/// the result holds a stack and `VILLAGER_NO` when it does not, through
/// `makeSound`. The `ambientSoundTime` throttle suppresses the sound
/// for the 20 ticks after a trade (`notifyTrade` resets it).
#[test]
fn trade_updated_sound_plays_on_a_selection_and_is_throttled_after_a_trade() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.give(N, "paper", 40);
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 2 {OFFER_NBT}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    // Pin the ambient counter negative right after the summon: `Mob.playAmbientSound` fires when the per-tick
    // `random.nextInt(1000)` draw is under `ambientSoundTime` (`Mob`), a draw on the entity stream that
    // load shifts. An ambient in the few ticks before the selection resets the counter (`resetAmbientSoundTime`),
    // which throttles the selection's `VILLAGER_YES` (`AbstractVillager`) and flakes the test. -90 keeps
    // every roll `roll >= counter` false through the selection, so the counter is still negative at `select_trade`
    // (past `-interval + 20`, so the YES is never suppressed) and ambient cannot interleave. The assertions are
    // unchanged.
    {
        let vid = villager(&srv.server).0;
        let e = srv.server.entity_of_mut(vid).expect("villager");
        let EntData::Mob(mob) = &mut e.data else { panic!("mob") };
        mob.ambient_sound_time = -90;
    }
    // Hold a JOB_SITE from the first tick: `ResetProfession`
    // (`ResetProfession`) strips a level-1, zero-XP profession
    // from a villager with no job site, which would re-roll these offers.
    // A real lectern POI for the held job site (`ValidateNearbyPoi`).
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    hold_job_site(&mut srv, 0, 201, 1);
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let (vid, _, _, _) = villager(&srv.server);
    c.interact_entity(&mut srv, vid, 0);
    c.sync(&mut srv, 2);
    assert_eq!(sounds_named(&c, "minecraft:entity.villager.yes"), 0, "opening plays no trade sound");

    // A selection fills 40 paper: the result exists → `VILLAGER_YES`. Wait for the sound itself instead of a fixed
    // two ticks: the sound rides the socket ferry, which is wall-clock.
    c.select_trade(&mut srv, 0);
    c.until(&mut srv, "the selection plays VILLAGER_YES", 200, |c| sounds_named(c, "minecraft:entity.villager.yes") == 1);
    assert_eq!(sounds_named(&c, "minecraft:entity.villager.yes"), 1, "selecting an affordable trade");

    // Taking it resets the throttle; the post-take update (16 paper, no
    // result → `VILLAGER_NO`) lands within the same tick and is suppressed.
    c.click_open(&mut srv, 2);
    c.sync(&mut srv, 2);
    assert_eq!(sounds_named(&c, "minecraft:entity.villager.no"), 0, "throttled right after the trade");
    assert_eq!(sounds_named(&c, "minecraft:entity.villager.yes"), 1, "no extra yes sound");

    // More than 20 ticks later any sheet update sounds again: a slot click
    // runs `slotsChanged` → `updateSellItem` → `VILLAGER_NO` (no result). The fixed 25-tick wait assumed the villager
    // ticked every one of them, but `ServerLevel.tick` skips an entity whose chunk is not yet entity-ticking and that
    // promotion is wall-clock io: under load the counter can still be at or below `-interval + 20` after 25 ticks and
    // the NO stays suppressed. Wait on the counter itself (`AbstractVillager` needs
    // `ambientSoundTime > -interval + 20`; the interval is the Animal family's 120, `Animal`), bounded by
    // paced ticks; the assertion is unchanged.
    srv.tick_until("the 20-tick trade sound throttle expired", 400, |s| {
        let e = s.entity_of(vid).expect("villager");
        let EntData::Mob(mob) = &e.data else { panic!("mob") };
        mob.ambient_sound_time > -120 + 20
    });
    c.click_open(&mut srv, 3);
    c.until(&mut srv, "the sheet update plays VILLAGER_NO", 200, |c| sounds_named(c, "minecraft:entity.villager.no") == 1);
    assert_eq!(sounds_named(&c, "minecraft:entity.villager.no"), 1, "past the 20-tick throttle");
}

/// `ServerPlayer.doTick` runs `containerMenu.stillValid` every tick
/// (`ServerPlayer`); `AbstractVillager.stillValid`
/// (`AbstractVillager`) needs the trader within
/// `isWithinEntityInteractionRange(trader, 4.0)`. In reach the menu stays
/// open; once the player walks out of reach the server closes it and sends
/// `ContainerClose`.
#[test]
fn walking_out_of_trade_reach_closes_the_merchant_menu() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 2 {OFFER_NBT}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    // Hold a JOB_SITE from the first tick: `ResetProfession`
    // (`ResetProfession`) strips a level-1, zero-XP profession
    // from a villager with no job site, which would re-roll these offers.
    // A real lectern POI for the held job site (`ValidateNearbyPoi`).
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    hold_job_site(&mut srv, 0, 201, 1);
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let (vid, _, _, _) = villager(&srv.server);

    c.interact_entity(&mut srv, vid, 0);
    c.sync(&mut srv, 2);
    assert_eq!(c.all::<wp::OpenScreen>().len(), 1, "the trade screen opened");

    srv.tick_n(3);
    c.sync(&mut srv, 2);
    assert!(c.all::<wp::ContainerClose>().is_empty(), "in reach: the menu stays open");

    // 12 blocks along z puts the eye about 10 blocks from the trader's box,
    // past the 3.0 + 4.0 reach.
    srv.tp(N, 0.5, 201.0, 12.5);
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    assert_eq!(c.all::<wp::ContainerClose>().len(), 1, "out of reach: the server closes the menu");
}

/// `AbstractVillager.teleport` → `stopTrading` (`AbstractVillager`): a same-level teleport of the trader
/// (`/tp`) clears its trading player, so the trade screen closes although the player stays in reach.
#[test]
fn a_same_level_teleport_of_the_trader_closes_the_trade_screen() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 2 {OFFER_NBT}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    hold_job_site(&mut srv, 0, 201, 1);
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let (vid, _, _, _) = villager(&srv.server);

    c.interact_entity(&mut srv, vid, 0);
    c.sync(&mut srv, 2);
    assert_eq!(c.all::<wp::OpenScreen>().len(), 1, "the trade screen opened");

    // The trader moves 3 blocks along x: the bot's eye stays inside the 3.0 + 4.0 entity reach, so only the
    // trader's `stopTrading` can close the menu.
    srv.cmd("tp @e[type=minecraft:villager,limit=1] 3.5 201 2.5");
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    assert_eq!(c.all::<wp::ContainerClose>().len(), 1, "the teleported trader ends the trade");
    assert!(srv.player(N).open_menu.is_none(), "the server closed the merchant menu");
}

/// `Villager.mobInteract` (`Villager`): either hand reads
/// `getOffers()`, and only the main hand's empty-offer click plays the unhappy
/// reaction (`setUnhappy` sits in the `MAIN_HAND` branch).
#[test]
fn an_off_hand_click_on_a_villager_without_offers_is_not_unhappy() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let out = srv.cmd(
        "summon minecraft:villager 0 201 2 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let (vid, _, _, _, count) = villager_full(&srv.server);
    assert_eq!(count, 0, "a NONE villager has no trades");

    c.interact_entity(&mut srv, vid, 1);
    c.sync(&mut srv, 4);
    assert_eq!(
        sounds_named(&c, "minecraft:entity.villager.no"),
        0,
        "the off-hand click plays no VILLAGER_NO"
    );
    let e = srv.server.entity_of(vid).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { unhappy, .. } = &mob.variant else {
        panic!("not a villager")
    };
    assert_eq!(*unhappy, 0, "the off-hand click does not arm the unhappy counter");
}

/// Off hand with trades: `startTrading` (`Villager`) opens the
/// merchant screen without a main-hand click.
#[test]
fn an_off_hand_click_on_a_villager_with_offers_opens_trading() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 2 {OFFER_NBT}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    // Hold a JOB_SITE from the first tick: `ResetProfession`
    // (`ResetProfession`) strips a level-1, zero-XP profession
    // from a villager with no job site, which would re-roll these offers.
    // A real lectern POI for the held job site (`ValidateNearbyPoi`).
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    hold_job_site(&mut srv, 0, 201, 1);
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let (vid, _, _, _, _) = villager_full(&srv.server);

    c.interact_entity(&mut srv, vid, 1);
    c.sync(&mut srv, 4);
    assert!(
        beichen_server::gameplay::merchant::is_trading(&srv.server, vid),
        "the off-hand click opens the trade screen"
    );
}

/// `WanderingTrader.mobInteract` (`WanderingTrader`) takes either
/// hand as well: a trader with trades opens its screen from the off hand.
#[test]
fn an_off_hand_click_on_a_wandering_trader_opens_trading() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:wandering_trader 0 201 2 {}");
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let vid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:wandering_trader")
        .expect("trader live")
        .eid;

    c.interact_entity(&mut srv, vid, 1);
    c.sync(&mut srv, 4);
    assert!(
        beichen_server::gameplay::merchant::is_trading(&srv.server, vid),
        "the off-hand click opens the trader's screen"
    );
}

/// Diagnostic for a stalled restock wait: the villager's brain and position.
fn villager_brain_state(srv: &beichen_testkit::TestServer) -> String {
    use mc_ai::brain::MemoryModuleType as M;
    let Some(e) = srv.server.overworld().entities.iter().find(|e| e.kind.type_name() == "minecraft:villager") else {
        return "no villager".into();
    };
    let EntData::Mob(mob) = &e.data else { return "not a mob".into() };
    let Some(brain) = &mob.ai.brain else { return "no brain".into() };
    let fmt = |m: M| brain.get(m).map(|v| format!("{v:?}")).unwrap_or_else(|| "-".into());
    let p = e.feet_pos();
    format!(
        "game={} day={} pos=({:.2},{:.2},{:.2}) d2lect={:.2} active={:?} walk={} look={} job={}",
        srv.server.overworld().world_ticks.game_time(),
        srv.server.overworld().world.level_dat.time_of_day,
        p.x, p.y, p.z,
        feet_dist_sq_to_lectern(&srv.server),
        brain.active_activities,
        fmt(M::WalkTarget),
        fmt(M::LookTarget),
        fmt(M::JobSite),
    )
}

/// Diagnostic: the restock counters and the first offer's state, with the clock that drives the schedule.
fn restock_state(srv: &beichen_testkit::TestServer) -> String {
    let Some(e) = srv.server.overworld().entities.iter().find(|e| e.kind.type_name() == "minecraft:villager") else {
        return "no villager".into();
    };
    let EntData::Mob(mob) = &e.data else { return "not a mob".into() };
    let MobVariant::Villager { offers, restocks_today, last_restock, last_work_check, level, xp, .. } = &mob.variant else {
        return "not a villager".into();
    };
    let first = offers.get(0).map(|o| (o.uses, o.max_uses, o.demand)).unwrap_or((-1, -1, 0));
    format!(
        "tod={} game={} offer0(uses,max,demand)={:?} restocks_today={} last_restock={} last_work_check={} level={} xp={}",
        srv.server.overworld().world.level_dat.time_of_day,
        srv.server.overworld().world_ticks.game_time(),
        first,
        restocks_today,
        last_restock,
        last_work_check,
        level,
        xp,
    )
}

/// Diagnostic: the villager's navigator (path progress, done, stuck) and the brain's path memories.
fn nav_state(srv: &beichen_testkit::TestServer) -> String {
    use mc_ai::brain::MemoryModuleType as M;
    let Some(e) = srv.server.overworld().entities.iter().find(|e| e.kind.type_name() == "minecraft:villager") else {
        return "no villager".into();
    };
    let EntData::Mob(mob) = &e.data else { return "not a mob".into() };
    let nav = &mob.ai.navigation;
    let path = match &nav.path {
        Some(p) => format!("nodes={} next={} target={:?} reached={}", p.nodes.len(), p.next_node_index, p.target, p.reached),
        None => "none".into(),
    };
    let (path_mem, cant_reach) = match &mob.ai.brain {
        Some(b) => (b.has_memory(M::Path), b.has_memory(M::CantReachWalkTargetSince)),
        None => (false, false),
    };
    format!(
        "nav.path=[{path}] done={} stuck={} target_pos={:?} path_mem={path_mem} cant_reach={cant_reach}",
        nav.is_done(),
        nav.is_stuck,
        nav.target_pos,
    )
}

/// Squared distance from the villager's feet to the centre of the lectern at
/// (0, 201, 1): the measure `WorkAtPoi` checks against 1.73 (`WorkAtPoi`).
fn feet_dist_sq_to_lectern(server: &beichen_server::Server) -> f64 {
    let e = server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:villager")
        .expect("villager live");
    let feet = e.feet_pos();
    let (dx, dy, dz) = (feet.x - 0.5, feet.y - 201.5, feet.z - 1.5);
    dx * dx + dy * dy + dz * dz
}

/// `WorkAtPoi` runs only in the WORK activity (`VillagerGoalPackages`,
/// `Villager`): an idle villager (IDLE from 10 to 2000 on
/// `villager_schedule.json`) keeps its used offers; once the schedule reaches
/// WORK (2000) the work step restocks it.
#[test]
fn restock_waits_for_the_work_activity() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.give(N, "paper", 96);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    // One forward timeline: IDLE (10..2000 on `villager_schedule.json`), then
    // WORK (2000..9000) on the same villager. A backwards `time set` would
    // re-enter the restock day logic (`Villager.shouldRestock`), so the clock
    // only moves forward.
    srv.cmd("time set 100");
    summon_today(&mut srv, 2);
    // Hold a JOB_SITE from the first tick: `ResetProfession`
    // (`ResetProfession`) strips a level-1, zero-XP profession
    // from a villager with no job site, which would re-roll these offers.
    hold_job_site(&mut srv, 0, 201, 1);
    srv.tick_n(40);
    c.sync(&mut srv, 4);
    let (vid, _, _, first0, _) = villager_full(&srv.server);
    assert_eq!(first0, (0, 12), "lectern claimed, offer untouched");
    {
        let e = srv.server.entity_of(vid).expect("villager");
        let EntData::Mob(m) = &e.data else { panic!("mob") };
        let MobVariant::Villager { profession, job_site, .. } = &m.variant else { panic!() };
        assert_eq!(profession, "minecraft:librarian", "profession survives");
        assert!(job_site.is_some(), "the job site survives ValidateNearbyPoi ({job_site:?})");
    }

    // The villager strolls while IDLE (the setup ticks above), so an interact from the spawn
    // point can be out of reach: re-anchor beside it first, as the new-day test does.
    let vpos = srv.server.entity_of(vid).expect("villager").pos;
    srv.tp(N, vpos.x, vpos.y, vpos.z - 1.5);
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, vid, 0);
    trade(&mut c, &mut srv);
    c.close_menu(&mut srv);
    srv.tick_n(300);
    let (first1, _, restocks1, _) = offer_state(&srv.server);
    assert_eq!(first1, (1, 12), "idle: the used offer is not restocked");
    assert_eq!(restocks1, 0, "no restock outside the WORK activity");

    // Forward into WORK. Restock arms on the first work step in 2000..9000.
    srv.cmd("time set 3000");
    c.until_server(&mut srv, "the work step restocks in WORK", 3000, |s| {
        offer_state(s).2 == 1
    });
    let (first2, _, _, _) = offer_state(&srv.server);
    assert_eq!(first2, (0, 12), "the WORK restock resets the offer");
}

/// `SetWalkTargetFromBlockMemory(JOB_SITE, 0.5, 9, 100, 1200)`
/// (`VillagerGoalPackages`) is the WORK package's walk-back. The
/// villager is summoned 13 blocks from the lectern it claims (out of
/// `StrollToPoi`'s 10-block reach), trades once, and the clock moves to
/// WORK straight after, so only the walk-back can bring it back before it
/// restocks.
#[test]
fn a_villager_that_strolled_off_walks_back_to_its_job_site_in_work() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.give(N, "paper", 96);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    srv.cmd("time set 100");
    // Summoned beside the lectern: `AcquirePoi` takes the claim and
    // `AssignProfessionFromJobSite` adopts it inside the 2.0-block gate
    // (`AssignProfessionFromJobSite`). The villager is already a
    // librarian in `OFFER_NBT`, so the adoption keeps its offer.
    summon_today(&mut srv, 3);
    srv.tick_n(40);
    c.sync(&mut srv, 4);
    let (vid, _, _, first0, _) = villager_full(&srv.server);
    assert_eq!(first0, (0, 12), "lectern claimed, offer untouched");
    {
        let e = srv.server.entity_of(vid).expect("villager");
        let EntData::Mob(m) = &e.data else { panic!("mob") };
        let MobVariant::Villager { profession, job_site, .. } = &m.variant else { panic!() };
        assert_eq!(profession, "minecraft:librarian", "profession survives");
        assert!(job_site.is_some(), "the job site survives ValidateNearbyPoi ({job_site:?})");
    }
    // Walk it away from the job site: `WorkAtPoi` needs 1.73 blocks, and the
    // WORK walk-back has to bring it in again. The command surface cannot
    // move a mob, so the position is set directly — the behaviour under test
    // is the walk-back, not the stroll out.
    if let Some(e) = srv.server.overworld_mut().entities.get_mut(vid) {
        e.pos.z = 14.5;
    }

    // Trade from beside the villager, clear of the path back to the lectern.
    srv.tp(N, 3.5, 201.0, 14.5);
    c.sync(&mut srv, 4);
    c.interact_entity(&mut srv, vid, 0);
    trade(&mut c, &mut srv);
    c.close_menu(&mut srv);
    assert_eq!(offer_state(&srv.server).0, (1, 12), "the trade used the offer");
    assert!(
        feet_dist_sq_to_lectern(&srv.server) > 100.0,
        "the villager starts out of StrollToPoi's reach"
    );

    // Forward into WORK: the walk-back brings the villager in, then it restocks.
    srv.cmd("time set 3000");
    c.until_server(&mut srv, "the WORK walk-back restocks the offer", 3000, |s| {
        offer_state(s).2 == 1
    });
    assert!(
        feet_dist_sq_to_lectern(&srv.server) < 1.73 * 1.73,
        "the restock happens only within WorkAtPoi's reach"
    );
    assert_eq!(offer_state(&srv.server).0, (0, 12), "the WORK restock resets the offer");
}

/// Opens a trade with the stock `OFFER_NBT` villager, then runs `mutate` on the live villager.
/// Returns the open-screen count and the close count after the mutation and two ticks.
fn open_then_mutate(mutate: impl FnOnce(&mut beichen_player::entity::living::MobVariant)) -> (usize, usize) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 2 {OFFER_NBT}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    hold_job_site(&mut srv, 0, 201, 1);
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let (vid, _, _, _) = villager(&srv.server);

    c.interact_entity(&mut srv, vid, 0);
    c.sync(&mut srv, 2);
    let opened = c.all::<wp::OpenScreen>().len();
    if let beichen_player::entity::store::EntData::Mob(mob) =
        &mut srv.server.entity_of_mut(vid).expect("villager").data
    {
        mutate(&mut mob.variant);
    }
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    (opened, c.all::<wp::ContainerClose>().len())
}

/// `Villager.customServerAiStep` (`Villager`, 26.3): a villager whose offer list
/// is empty stops trading. `AbstractVillager.stillValid` then fails
/// (`getTradingPlayer() == player`), so the open trade screen closes on that tick.
#[test]
fn a_villager_left_with_no_offers_stops_trading_and_closes_the_screen() {
    let (opened, closed) = open_then_mutate(|variant| {
        if let beichen_player::entity::living::MobVariant::Villager { offers, .. } = variant {
            offers.0.clear();
        }
    });
    assert_eq!(opened, 1, "the trade screen opened");
    assert_eq!(closed, 1, "no offers: the trade stops and the menu closes");
}

/// `AbstractVillager.getOffers` (`AbstractVillager`): `offers == null` (the port's
/// `offers_init == false`) also stops trading, as `Villager.setVillagerData` (`Villager`)
/// leaves the offers null after a profession change.
#[test]
fn a_villager_with_null_offers_stops_trading_and_closes_the_screen() {
    let (opened, closed) = open_then_mutate(|variant| {
        if let beichen_player::entity::living::MobVariant::Villager { offers, offers_init, .. } = variant {
            offers.0.clear();
            *offers_init = false;
        }
    });
    assert_eq!(opened, 1, "the trade screen opened");
    assert_eq!(closed, 1, "null offers: the trade stops and the menu closes");
}

/// `AbstractVillager.notifyTradeUpdated` (`AbstractVillager`) reads
/// the mob's shared `ambientSoundTime` counter, not the time of the last trade.
/// An ambient sound resets that counter (`Mob`), so a sheet update
/// right after one is throttled even when the last trade is more than 20 ticks
/// old.
#[test]
fn an_ambient_sound_restarts_the_trade_sound_throttle() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.give(N, "paper", 40);
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 2 {OFFER_NBT}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.cmd("setblock 0 201 1 minecraft:lectern");
    hold_job_site(&mut srv, 0, 201, 1);
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let (vid, _, _, _) = villager(&srv.server);
    c.interact_entity(&mut srv, vid, 0);
    c.sync(&mut srv, 2);
    c.select_trade(&mut srv, 0);
    c.sync(&mut srv, 2);
    // Take the trade: `notifyTrade` resets the counter (`AbstractVillager`).
    c.click_open(&mut srv, 2);
    c.sync(&mut srv, 2);
    // 25 ticks later a sheet update would sound by game time alone.
    srv.tick_n(25);
    // An ambient sound resets the shared counter (`Mob`).
    beichen_server::gameplay::mobs::ambient::reset_ambient_sound_time(&mut srv.server, vid);
    c.click_open(&mut srv, 3);
    c.sync(&mut srv, 2);
    assert_eq!(
        sounds_named(&c, "minecraft:entity.villager.no"),
        0,
        "the ambient reset restarts the 20-tick window"
    );
    srv.tick_n(25);
    c.click_open(&mut srv, 3);
    c.sync(&mut srv, 2);
    assert_eq!(
        sounds_named(&c, "minecraft:entity.villager.no"),
        1,
        "past the restarted window the sheet sounds again"
    );
}

#[test]
fn villager_acquire_trade_deduplicates_across_rolls_and_levels() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use beichen_server::gameplay::{AcquireTradeInfo, EventKind, EventMask, GameMode};
    use mc_data::item::Item;
    use mc_protocol::item::{DataComponentPatch, ItemCost, ItemStack, MerchantOffer};

    fn offer_sig(o: &MerchantOffer) -> (String, i32, Option<(String, i32)>, String, i32) {
        let b = o.cost_b.as_ref().map(|c| (c.item.name().to_string(), c.count));
        (
            o.base_cost_a.item.name().to_string(),
            o.base_cost_a.count,
            b,
            o.result.item.name().to_string(),
            o.result.count,
        )
    }

    // 1. Natural farmer progression across levels 1..=5 never adds duplicate offers.
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let vid = srv.summon_eid(
        "minecraft:villager",
        0.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:farmer\",level:1},Xp:1}",
    );
    srv.tick_n(2);
    for expected_level in 1..=5 {
        if expected_level == 1 {
            beichen_server::gameplay::merchant::ensure_offers(&mut srv.server, vid);
        } else {
            beichen_server::gameplay::merchant::increase_merchant_career(&mut srv.server, vid);
        }
        let e = srv.server.entity_of(vid).expect("villager alive");
        let EntData::Mob(mob) = &e.data else { panic!("mob") };
        let MobVariant::Villager { level, offers, .. } = &mob.variant else {
            panic!("villager")
        };
        assert_eq!(*level, expected_level);
        for i in 0..offers.len() {
            for j in (i + 1)..offers.len() {
                let a = &offers.0[i];
                let b = &offers.0[j];
                assert!(
                    !(a.base_cost_a == b.base_cost_a && a.cost_b == b.cost_b && a.result == b.result),
                    "level {expected_level} produced duplicate farmer offers at {i} and {j}: {:?} vs {:?}",
                    offer_sig(a),
                    offer_sig(b)
                );
            }
        }
    }

    // 2. A VillagerAcquireTrade listener that collides with an existing offer is retried,
    //    and one that only ever yields a duplicate is dropped rather than duplicating the trade.
    struct CollidingMode {
        calls: Arc<AtomicUsize>,
        wheat_offer: MerchantOffer,
        potato_offer: MerchantOffer,
    }
    impl GameMode for CollidingMode {
        fn listens(&self) -> EventMask {
            EventMask::EMPTY.with(EventKind::VillagerAcquireTrade)
        }
        fn on_villager_acquire_trade(
            &mut self,
            _server: &mut beichen_server::Server,
            _villager: i32,
            info: AcquireTradeInfo<'_>,
        ) {
            let n = self.calls.fetch_add(1, Ordering::Relaxed);
            // Offer 0: attempt 0 collides with existing wheat trade, attempt 1 returns potato.
            // Offer 1+: always collides with wheat trade so all retries exhaust and it is dropped.
            *info.offer = Some(if n == 1 {
                self.potato_offer.copy_offer()
            } else {
                self.wheat_offer.copy_offer()
            });
        }
    }

    let wheat = Item::from_name("minecraft:wheat").expect("wheat");
    let potato = Item::from_name("minecraft:potato").expect("potato");
    let emerald = Item::from_name("minecraft:emerald").expect("emerald");
    let wheat_offer = MerchantOffer::new(
        ItemCost { item: wheat, count: 20, components: Default::default() },
        None,
        ItemStack { item: emerald, count: 1, patch: DataComponentPatch::default() },
        16,
        2,
        0.05,
    );
    let potato_offer = MerchantOffer::new(
        ItemCost { item: potato, count: 26, components: Default::default() },
        None,
        ItemStack { item: emerald, count: 1, patch: DataComponentPatch::default() },
        16,
        2,
        0.05,
    );
    let calls = Arc::new(AtomicUsize::new(0));
    srv.server.set_game(Box::new(CollidingMode {
        calls: calls.clone(),
        wheat_offer: wheat_offer.copy_offer(),
        potato_offer: potato_offer.copy_offer(),
    }));
    let vid2 = srv.summon_eid(
        "minecraft:villager",
        2.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:farmer\",level:1},Xp:10,Offers:{Recipes:[{buy:{id:\"minecraft:wheat\",count:20},sell:{id:\"minecraft:emerald\",count:1},maxUses:16,xp:2,priceMultiplier:0.05F}]}}",
    );
    srv.tick_n(2);
    beichen_server::gameplay::merchant::increase_merchant_career(&mut srv.server, vid2);

    let e2 = srv.server.entity_of(vid2).expect("villager 2 alive");
    let EntData::Mob(mob2) = &e2.data else { panic!("mob") };
    let MobVariant::Villager { offers, .. } = &mob2.variant else {
        panic!("villager")
    };
    assert_eq!(
        offers.len(),
        2,
        "expected existing wheat trade + 1 retried potato trade (colliding second trade dropped), got {}",
        offers.len()
    );
    assert_eq!(offers.0[0].base_cost_a.item, wheat);
    assert_eq!(offers.0[1].base_cost_a.item, potato);
    assert!(
        calls.load(Ordering::Relaxed) >= 3,
        "listener must be retried when returning a colliding offer"
    );
}
