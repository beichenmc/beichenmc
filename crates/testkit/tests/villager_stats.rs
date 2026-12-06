//! The `minecraft:custom` villager statistics (`Stats`) and their
//! `ClientboundAwardStats` reply.
//!
//! `talked_to_villager` is awarded on a main-hand click of a villager
//! (`Villager`) or a wandering trader (`WanderingTrader`);
//! `traded_with_villager` on every completed `MerchantResultSlot.onTake`
//! (`MerchantResultSlot`). The client reads them through
//! `ServerGamePacketListenerImpl.handleClientCommand` REQUEST_STATS →
//! `ServerStatsCounter.sendStats`.

use beichen_server::gameplay::statistics;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::stats::{StatCategory, TALKED_TO_VILLAGER, TRADED_WITH_VILLAGER};

const N: &str = "Stats";

/// `minecraft:custom_stat` entry ids (`registries.json`).
const TALKED: i32 = 37;
const TRADED: i32 = 38;

/// One librarian trade: 24 paper → 1 emerald.
/// Level 2 with 1 XP keeps the summoned profession past vanilla's
/// `ResetProfession` (`ResetProfession`).
const OFFER_NBT: &str = concat!(
    "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:2},",
    "Xp:1,",
    "Offers:{Recipes:[{buy:{id:\"minecraft:paper\",count:24},",
    "sell:{id:\"minecraft:emerald\",count:1},maxUses:12,xp:7,priceMultiplier:0.05F}]}}"
);

fn villager_eid(server: &beichen_server::Server) -> i32 {
    server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:villager")
        .expect("villager live")
        .eid
}

/// A main-hand click awards `talked_to_villager` and the client receives it
/// through `ClientboundAwardStats` (`Villager`); a second hand click
/// that vanilla drops for a main-hand award does not count again.
#[test]
fn a_main_hand_click_awards_talked_to_villager() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let pid = srv.eid(N);
    // An unemployed villager has no offers, so the main-hand click is CONSUME
    // after the award (`Villager`).
    let out = srv.cmd("summon minecraft:villager 0 201 2 {}");
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    let vid = villager_eid(&srv.server);
    c.interact_entity(&mut srv, vid, 0);
    assert_eq!(
        statistics::value(&srv.server, pid, TALKED_TO_VILLAGER),
        1,
        "the main-hand click awards the stat server-side"
    );
    // `PlayerList.placeNewPlayer` marks the loaded counters dirty
    // (`PlayerList` → `ServerStatsCounter.markAllDirty`,
    // which adds `this.stats.keySet()`): only counters that have a value are
    // in the reply, and `traded_with_villager` was never set.
    c.request_stats(&mut srv);
    // The reply is a dispatch-phase batch; wait for it rather than assuming the
    // request's two-tick window caught it under load.
    c.until(&mut srv, "the talked counter on the wire", 40, |c| {
        c.stat_value(TALKED) == Some(1)
    });
    assert_eq!(c.stat_value(TALKED), Some(1), "and the client receives it");
    assert_eq!(c.stat_value(TRADED), None, "an unset counter is not sent");

}

/// A wandering-trader click awards `talked_to_villager` from the main hand
/// (`WanderingTrader`).
#[test]
fn a_trader_click_awards_talked_to_villager() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let pid = srv.eid(N);
    let t = srv.cmd("summon minecraft:wandering_trader 2 201 2 {}");
    assert!(t.contains("Summoned"), "trader summon failed: {t}");
    srv.tick_n(2);
    let tid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:wandering_trader")
        .expect("trader live")
        .eid;
    c.interact_entity(&mut srv, tid, 0);
    assert_eq!(
        statistics::value(&srv.server, pid, TALKED_TO_VILLAGER),
        1,
        "the trader click awards the stat"
    );
}

/// Every completed take awards `traded_with_villager`
/// (`MerchantResultSlot`); the click alone does not.
#[test]
fn taking_a_trade_awards_traded_with_villager() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.give(N, "paper", 96);
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 2 {OFFER_NBT}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let vid = villager_eid(&srv.server);
    let vpos = srv.server.entity_of(vid).expect("villager").pos;
    srv.tp(N, vpos.x, vpos.y, vpos.z - 1.5);
    c.sync(&mut srv, 2);
    let pid = srv.eid(N);

    c.interact_entity(&mut srv, vid, 0);
    assert_eq!(
        statistics::value(&srv.server, pid, TRADED_WITH_VILLAGER),
        0,
        "opening the screen trades nothing"
    );
    for n in 1..=2 {
        c.select_trade(&mut srv, 0);
        c.click_open(&mut srv, 2);
        c.click_open(&mut srv, 3);
        assert_eq!(
            statistics::value(&srv.server, pid, TRADED_WITH_VILLAGER),
            n,
            "take {n} counted (MerchantResultSlot.onTake)"
        );
    }
    c.request_stats(&mut srv);
    // The reply is a dispatch-phase batch; wait for it rather than assuming
    // the two-tick window caught it under load.
    c.until(&mut srv, "the trade stat on the wire", 40, |c| {
        c.stat_value(TRADED) == Some(2)
    });
    assert_eq!(c.stat_value(TRADED), Some(2), "the client sees both takes");
}

/// The counter survives a save/reload: `<world>/stats/<uuid>.json` is written
/// by the logout path and read back on join (`ServerStatsCounter`).
#[test]
fn the_trade_stat_survives_a_restart() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let pid = srv.eid(N);
    statistics::award_traded_with_villager(&mut srv.server, pid);
    statistics::award_traded_with_villager(&mut srv.server, pid);
    let dir = srv.server.overworld().world.dir.clone();
    let uuid = srv.player(N).identity.uuid;
    srv.player(N).stats.save(&dir, &uuid).expect("stats save");
    let reloaded = beichen_world::stats::ServerStatsCounter::read(&dir, &uuid);
    assert_eq!(reloaded.get(TRADED_WITH_VILLAGER), 2);
    assert_eq!(reloaded.get(TALKED_TO_VILLAGER), 0);
}

/// `MerchantResultSlot.checkTakeAchievements` (`MerchantResultSlot`):
/// each completed take calls `carried.onCraftedBy(player, removeCount)`, which
/// banks the result stack the take removed as `Stats.ITEM_CRAFTED`
/// (`ItemStack`). The librarian trade gives one emerald.
#[test]
fn taking_a_trade_banks_its_result_as_crafted() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.give(N, "paper", 24);
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 2 {OFFER_NBT}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let vid = villager_eid(&srv.server);
    let vpos = srv.server.entity_of(vid).expect("villager").pos;
    srv.tp(N, vpos.x, vpos.y, vpos.z - 1.5);
    c.sync(&mut srv, 2);
    let pid = srv.eid(N);

    c.interact_entity(&mut srv, vid, 0);
    c.select_trade(&mut srv, 0);
    c.click_open(&mut srv, 2);
    c.click_open(&mut srv, 3);
    let stats = statistics::snapshot(&srv.server, pid).expect("stats");
    assert_eq!(
        stats.get_stat(StatCategory::CRAFTED, "minecraft:emerald"),
        1,
        "the take banks the one emerald it removed"
    );
}
