//! Wandering-trader spawning (M6 acceptance 5): the per-level
//! `WanderingTraderSpawner` attempts a spawn when its delay runs out, the
//! spawned trader carries the three `wandering_trader/*` trade sets and a
//! `DespawnDelay`, and the delay resets to 24000 (so no second trader while
//! it is positive).
//!
//! Vanilla anchors: `WanderingTraderSpawner.tick` (delay 24000, spawn chance
//! 25% growing by 25% to 75%), `WanderingTraderSpawner.spawn` (a random
//! player as the anchor, 10 attempts within 48 blocks),
//! `WanderingTrader.updateTrades`/`addAdditionalSaveData`
//! (`WanderingTrader`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use beichen_server::level::LevelId;

const N: &str = "WT";

fn traders(server: &beichen_server::Server) -> Vec<i32> {
    server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:wandering_trader")
        .map(|e| e.eid)
        .collect()
}

fn trader_data(server: &beichen_server::Server, eid: i32) -> (usize, i32) {
    let e = server.overworld().entities.get(eid).expect("trader live");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::WanderingTrader { offers, despawn_delay, .. } = &mob.variant else {
        panic!("not a wandering trader")
    };
    (offers.len(), *despawn_delay)
}

#[test]
fn wandering_trader_spawns_with_its_trade_sets() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    // Drive the spawner's rules: the delay elapses (set to 0 = "the 24000
    // ticks passed") and the chance sits at its 75% cap, so the roll passes.
    // The spawner's gate: `spawn_mobs` must be on (vanilla's
    // `doMobSpawning`; the port names it `spawn_mobs`).
    srv.cmd("gamerule spawn_mobs true");
    // Drive the spawner's rules: each iteration marks the 24000-tick delay
    // elapsed and pins the chance at its 75% cap. Vanilla's 1-in-10 gate
    // (`WanderingTraderSpawner`) makes a spawn take a few
    // attempts; the game RNG is seeded, so the run is deterministic.
    let mut ids = Vec::new();
    for _ in 0..200 {
        {
            let s = &mut srv.server.level_mut(Default::default()).trader_spawner;
            s.delay = 0;
            s.spawn_chance = 75;
        }
        srv.tick_n(2);
        ids = traders(&srv.server);
        if !ids.is_empty() {
            break;
        }
    }
    assert_eq!(ids.len(), 1, "exactly one wandering trader spawned");
    let eid = ids[0];
    let (offers, despawn_delay) = trader_data(&srv.server, eid);
    assert_eq!(offers, 9, "buying(2) + uncommon(2) + common(5) offers");
    assert!(
        (47990..=48000).contains(&despawn_delay),
        "the spawned trader's DespawnDelay (got {despawn_delay})"
    );

    // The rule: after an attempt the delay resets to 24000, so no second
    // trader spawns while it is positive.
    let delay = srv.server.level(Default::default()).trader_spawner.delay;
    assert!(delay > 23000, "delay reset to ~24000 (got {delay})");
    srv.tick_n(20);
    assert_eq!(traders(&srv.server).len(), 1, "no second trader while delayed");

    // The trader is tradable: right-clicking opens the merchant menu with
    // its offer list (walk the player over first — the spawn can be up to
    // 48 blocks away).
    let tpos = srv
        .server
        .overworld()
        .entities
        .get(eid)
        .map(|e| (e.pos.x, e.pos.y, e.pos.z))
        .expect("trader");
    srv.tp(N, tpos.0 + 1.0, tpos.1, tpos.2);
    c.sync(&mut srv, 4);
    c.interact_entity(&mut srv, eid, 0);
    let menu_offers = srv
        .player(N)
        .open_menu
        .as_ref()
        .and_then(|m| m.merchant.as_ref())
        .map(|s| s.offers.len());
    assert_eq!(menu_offers, Some(9), "the trade window carries the trader's offers");

    // `WanderingTrader.maybeDespawn` (`WanderingTrader`) does not count down while a
    // player has the trade screen open (`!isTrading()`), and resumes once it closes.
    if let Some(e) = srv.server.overworld_mut().entities.get_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::WanderingTrader { despawn_delay, .. } = &mut mob.variant {
                *despawn_delay = 2;
            }
        }
    }
    srv.tick_n(6);
    assert_eq!(traders(&srv.server), vec![eid], "a trader in a trade screen does not despawn");
    assert_eq!(trader_data(&srv.server, eid).1, 2, "the countdown is held while trading");
    c.close_menu(&mut srv);
    srv.tick_n(6);
    assert!(traders(&srv.server).is_empty(), "the trader despawned at delay 0 after the screen closed");
}

/// Offer `index` of the wandering trader: `(cost A item, count, cost B, uses)`
/// with short item names.
fn offer(server: &beichen_server::Server, eid: i32, index: usize) -> (String, i32, Option<(String, i32)>, i32) {
    let e = server.overworld().entities.get(eid).expect("trader live");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::WanderingTrader { offers, .. } = &mob.variant else {
        panic!("not a wandering trader")
    };
    let o = offers.get(index).unwrap_or_else(|| panic!("offer {index}"));
    let short = |n: &str| n.strip_prefix("minecraft:").unwrap_or(n).to_string();
    (
        short(o.base_cost_a.item.name()),
        o.base_cost_a.count,
        o.cost_b.as_ref().map(|b| (short(b.item.name()), b.count)),
        o.uses,
    )
}

/// The first offer whose costs carry no component predicate
/// (`TradeCost.components`, `TradeCost`): the water-bottle trade
/// wants `potion_contents: water`, which `/give mc:potion` does not produce.
fn plain_offer(server: &beichen_server::Server, eid: i32) -> usize {
    let e = server.overworld().entities.get(eid).expect("trader live");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::WanderingTrader { offers, .. } = &mob.variant else {
        panic!("not a wandering trader")
    };
    (0..offers.len())
        .find(|i| {
            let o = offers.get(*i).expect("offer");
            o.base_cost_a.components.entries.is_empty()
                && o.cost_b.as_ref().is_none_or(|b| b.components.entries.is_empty())
        })
        .expect("a component-free offer")
}

/// A trade with a wandering trader is `MerchantResultSlot.onTake` →
/// `AbstractVillager.notifyTrade` (`AbstractVillager`): the
/// offer's `uses` go up on the trader's live list. The trader gives no
/// villager XP (`WanderingTrader.rewardTradeXp`, `WanderingTrader`).
#[test]
fn wandering_trader_trade_writes_the_uses_back_to_the_trader() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:wandering_trader 0 201 2 {DespawnDelay:24000}");
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let eid = traders(&srv.server)[0];
    // The three trade sets are generated on the first `getOffers`.
    c.interact_entity(&mut srv, eid, 0);
    // The merchant screen opens once the server has the trader's offers
    // (generated on this first `getOffers`).
    c.until_server(&mut srv, "the trader screen opens", 400, |s| {
        beichen_server::gameplay::merchant::is_trading(s, eid)
    });
    // A component-free offer: `/give` cannot produce the water bottle's
    // `potion_contents` predicate, so paying it would be refused (as in
    // vanilla) and the take would never run.
    let idx = plain_offer(&srv.server, eid);
    let (a, count_a, b, uses_before) = offer(&srv.server, eid, idx);
    assert_eq!(uses_before, 0, "a fresh offer");
    srv.give(N, &a, count_a);
    if let Some((name, count)) = &b {
        srv.give(N, name, *count);
    }
    // The paid items must reach the client's inventory before the result
    // click; a fixed sync races the give packet.
    c.until(&mut srv, "the trade items reach the inventory", 400, |c| {
        c.inv_count(&a) >= count_a
            && b.as_ref().is_none_or(|(name, count)| c.inv_count(name) >= *count)
    });
    c.select_trade(&mut srv, idx as i32);
    c.click_open(&mut srv, 2);
    c.until_server(&mut srv, "notifyTrade writes the uses back", 400, |s| {
        offer(s, eid, idx).3 == 1
    });
    let (_, _, _, uses_after) = offer(&srv.server, eid, idx);
    assert_eq!(uses_after, 1, "notifyTrade ran on the trader's live offer");
}

/// `MinecraftServer.createLevels` gives the `WanderingTraderSpawner` to the
/// overworld only (`MinecraftServer`): a due nether spawner
/// neither ticks nor changes state, while the overworld's due one resets.
#[test]
fn the_wandering_trader_spawner_runs_in_the_overworld_only() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let nether = LevelId(1);
    {
        let s = &mut srv.server.level_mut(nether).trader_spawner;
        s.delay = 1;
        s.spawn_chance = 100;
    }
    srv.tick_n(3);
    let s = srv.server.level(nether).trader_spawner;
    assert_eq!((s.delay, s.spawn_chance), (1, 100), "the nether spawner never ticks");

    // Control: the overworld's due spawner runs (delay 1 -> 0, reset to 24000).
    {
        let s = &mut srv.server.level_mut(LevelId::OVERWORLD).trader_spawner;
        s.delay = 1;
        s.spawn_chance = 25;
    }
    srv.tick_n(1);
    let s = srv.server.level(LevelId::OVERWORLD).trader_spawner;
    assert_eq!(s.delay, 24000, "the overworld spawner ran and reset its delay");
}

/// `WanderingTraderSpawner.tick` is gated on `GameRules.SPAWN_WANDERING_TRADERS`
/// (`WanderingTraderSpawner`, `GameRules`), not on
/// `spawn_mobs`: with the rule off a due spawner does nothing; with it on, it runs.
#[test]
fn the_spawner_obeys_the_spawn_wandering_traders_gamerule() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs true");
    srv.cmd("gamerule spawn_wandering_traders false");
    {
        let s = &mut srv.server.level_mut(LevelId::OVERWORLD).trader_spawner;
        s.delay = 0;
        s.spawn_chance = 25;
    }
    srv.tick_n(1);
    let s = srv.server.level(LevelId::OVERWORLD).trader_spawner;
    assert_eq!((s.delay, s.spawn_chance), (0, 25), "the rule off: the due spawner does not tick");

    srv.cmd("gamerule spawn_wandering_traders true");
    srv.tick_n(1);
    let s = srv.server.level(LevelId::OVERWORLD).trader_spawner;
    assert_eq!(s.delay, 24000, "the rule on: the due spawner runs and resets its delay");
}

/// A fresh spawner is `WanderingTraderData()` (`WanderingTraderData`):
/// a 25% chance and a 24000-tick delay.
#[test]
fn a_fresh_spawner_waits_24000_ticks_at_a_25_percent_chance() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let s = srv.server.level(LevelId::OVERWORLD).trader_spawner;
    assert_eq!(s.spawn_chance, 25, "the default chance is 25%");
    assert!(s.delay > 23_000, "the default delay is 24000 ticks, found {}", s.delay);
}

/// `WanderingTraderSpawner.spawn` returns true when no player is in the level
/// (`WanderingTraderSpawner`), and a finished attempt resets the
/// chance to 25. With the chance at 100 the roll
/// `nextInt(100) <= 100` always passes, so the attempt is certain.
#[test]
fn a_due_spawner_with_no_player_resets_its_chance_to_25() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    {
        let s = &mut srv.server.level_mut(LevelId::OVERWORLD).trader_spawner;
        s.delay = 1;
        s.spawn_chance = 100;
    }
    srv.tick_n(1);
    let s = srv.server.level(LevelId::OVERWORLD).trader_spawner;
    assert_eq!((s.delay, s.spawn_chance), (24000, 25), "no player: the attempt ends and the chance resets");
}

/// The 1-in-10 gate (`WanderingTraderSpawner`): with the roll always
/// passing and a player present, only about one attempt in ten reaches the
/// placement, so 200 due attempts spawn far fewer than 200 traders.
#[test]
fn only_about_one_in_ten_passing_attempts_spawns_a_trader() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    for _ in 0..200 {
        {
            let s = &mut srv.server.level_mut(LevelId::OVERWORLD).trader_spawner;
            s.delay = 0;
            s.spawn_chance = 100;
        }
        srv.tick_n(1);
    }
    let spawned = traders(&srv.server).len();
    assert!((1..=60).contains(&spawned), "{spawned} traders from 200 attempts: the 1-in-10 gate");
}

/// `TradeCost.components` (`TradeCost`): the `wandering_trader/
/// water_bottle_emerald` trade buys a potion whose `potion_contents` is
/// `minecraft:water`. An awkward potion, or a potion without contents, does
/// not satisfy it (`ItemCost.test` → `DataComponentExactPredicate.test`).
#[test]
fn the_water_bottle_trade_only_takes_water_potions() {
    use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack, PotionContents};
    use rand::SeedableRng;
    let reg = mc_loot::trade_registry().expect("trade registry");
    let mut rng = rand::rngs::StdRng::seed_from_u64(7);
    let offer = reg
        .offer_for(
            "minecraft:wandering_trader/water_bottle_emerald",
            None,
            &mut rng,
            &mut mc_loot::NoOrigin,
        )
        .expect("the water bottle trade is offered");
    let potion = |name: Option<&str>| {
        let mut patch = DataComponentPatch::default();
        if let Some(name) = name {
            let id = mc_data::registry::protocol_id("minecraft:potion", name).expect("potion id");
            patch.set_named(
                "potion_contents",
                DataComponent::PotionContents(PotionContents {
                    potion: Some(id),
                    custom_color: None,
                    custom_effects: Vec::new(),
                    custom_name: None,
                }),
            );
        }
        ItemStack {
            item: mc_data::item::Item::from_name("minecraft:potion").expect("potion item"),
            count: 1,
            patch,
        }
    };
    assert_eq!(offer.base_cost_a.components.entries.len(), 1, "the cost pins potion_contents");
    assert!(offer.base_cost_a.test(&potion(Some("minecraft:water"))), "a water bottle pays the trade");
    assert!(!offer.base_cost_a.test(&potion(Some("minecraft:awkward"))), "an awkward potion does not");
    assert!(!offer.base_cost_a.test(&potion(None)), "a potion without contents does not");
}

/// `set_potion` and `set_random_potion` (`SetPotionFunction`,
/// `SetRandomPotionFunction`): the potion resolves through the full potion
/// registry. These trades were dropped silently, because the synced subset has
/// no potion entries and the lookups returned `None`.
#[test]
fn the_potion_trades_are_offered_with_their_potion() {
    use mc_protocol::item::DataComponent;
    use rand::SeedableRng;
    let reg = mc_loot::trade_registry().expect("trade registry");
    let potion_of = |stack: &mc_protocol::item::ItemStack| match stack.patch.get_named("potion_contents") {
        Some(DataComponent::PotionContents(p)) => p.potion,
        _ => None,
    };

    let mut rng = rand::rngs::StdRng::seed_from_u64(3);
    let long_invisibility = reg
        .offer_for(
            "minecraft:wandering_trader/emerald_long_invisibility_potion",
            None,
            &mut rng,
            &mut mc_loot::NoOrigin,
        )
        .expect("the set_potion trade is offered");
    assert_eq!(
        potion_of(long_invisibility.get_result()),
        mc_data::registry::protocol_id("minecraft:potion", "minecraft:long_invisibility"),
        "set_potion stamps minecraft:long_invisibility"
    );

    for seed in 0..16 {
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        let offer = reg
            .offer_for(
                "minecraft:fletcher/5/arrow_and_emerald_tipped_arrow",
                None,
                &mut rng,
                &mut mc_loot::NoOrigin,
            )
            .expect("the set_random_potion trade is offered");
        assert!(potion_of(offer.get_result()).is_some(), "seed {seed}: the tipped arrow carries a potion");
    }
}
