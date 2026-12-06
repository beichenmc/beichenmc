//! Gossip + reputation-based trade prices (`Villager.setLastHurtByMob`
//! `Villager` → `onReputationEventFrom` →
//! `GossipContainer.add`; `Villager.updateSpecialPrices`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "Vill";

fn first_villager(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:villager"))
        .map(|e| e.eid)
        .expect("villager live")
}

fn offer_diffs(srv: &TestServer, eid: i32) -> Vec<i32> {
    let e = srv.server.entity_of(eid).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { offers, .. } = &mob.variant else {
        panic!("not a villager")
    };
    offers.0.iter().map(|o| o.special_price_diff).collect()
}

fn reputation(srv: &TestServer, eid: i32, uuid: uuid::Uuid) -> i32 {
    let e = srv.server.entity_of(eid).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { gossips, .. } = &mob.variant else {
        panic!("not a villager")
    };
    gossips.get_reputation(uuid, |_| true)
}

/// A lectern job site turns the villager into a librarian with offers (the
/// existing `AcquirePoi`/`AssignProfessionFromJobSite` slice). The villager
/// stands in front of the player (+z, yaw 0). Returns its entity id.
fn setup_librarian(srv: &mut TestServer, c: &mut FakeClient) -> i32 {
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(srv, 4);
    srv.cmd("setblock 1 201 2 minecraft:lectern");
    // A weapon in hand: the port's player `attack_damage` attribute comes
    // from the held item, and a fist-only swing has no damage to record (the
    // same setup the combat tests use).
    srv.give(N, "diamond_sword", 1);
    c.hold(srv, "diamond_sword");
    let out = srv.cmd(
        "summon minecraft:villager 2 201 2 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    assert!(out.contains("Summoned"), "summon failed: {out}");
    // `AcquirePoi` arms `nextScheduledStart = gameTime + nextInt(20)` on the
    // first pass and only scans later (`AcquirePoi`), so the
    // librarian claim — and with it the offers — needs more than ten ticks.
    srv.tick_n(40);
    let eid = first_villager(srv);
    let diffs = offer_diffs(srv, eid);
    assert!(!diffs.is_empty(), "the librarian has offers");
    assert!(diffs.iter().all(|d| *d == 0), "fresh offers carry no diff");
    eid
}

/// Re-anchors next to the villager and swings until a hit lands (the same
/// full-cooldown + look-at setup the combat tests use). The IDLE strolls can
/// drift the villager between attempts, so each attempt re-anchors.
fn hit_villager(srv: &mut TestServer, c: &mut FakeClient, eid: i32) -> bool {
    for _ in 0..10 {
        let Some(feet) = srv.server.entity_of(eid).map(|e| e.feet_pos()) else { break };
        srv.tp(N, feet.x, feet.y, feet.z - 1.5);
        c.sync(srv, 3);
        c.look_at(srv, mc_data::math::Vec3::new(feet.x, feet.y + 1.0, feet.z));
        // Full attack-strength cooldown (`attack_speed` 1.6 → ~12.5 ticks).
        c.sync(srv, 15);
        c.attack(srv, eid);
        let health = srv
            .server
            .entity_of(eid)
            .map(|e| match &e.data {
                EntData::Mob(m) => m.living.health,
                _ => 20.0,
            })
            .unwrap_or(20.0);
        if health < 20.0 {
            return true;
        }
    }
    false
}

#[test]
fn hurting_a_villager_gossips_and_raises_its_prices() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    let eid = setup_librarian(&mut srv, &mut c);

    // Hit the villager: `VILLAGER_HURT` → MINOR_NEGATIVE 25 (weight -1 →
    // negative reputation).
    let uuid = srv.player(N).identity.uuid;
    assert!(
        hit_villager(&mut srv, &mut c, eid),
        "the sword hit must land on the villager"
    );
    let reputation = reputation(&srv, eid, uuid);
    assert!(
        reputation < 0,
        "the hit is recorded as a VILLAGER_HURT gossip (reputation {reputation})"
    );
    assert!(
        offer_diffs(&srv, eid).iter().all(|d| *d == 0),
        "prices are untouched until the trade screen opens"
    );

    // Open the trade menu: `updateSpecialPrices` discounts by
    // `-floor(reputation * priceMultiplier)` (a negative reputation raises
    // the payment side, so the diff goes positive).
    c.interact_entity(&mut srv, eid, 0);
    let diffs = offer_diffs(&srv, eid);
    assert!(
        diffs.iter().any(|d| *d > 0),
        "the gossiped reputation must raise at least one price ({diffs:?})"
    );

    // Closing the menu LEAVES them: 26.3 removed `Villager.stopTrading`'s
    // `resetSpecialPrices` override (`AbstractVillager.stopTrading` only
    // clears the trading player, `AbstractVillager`) and moved
    // the reset to the top of `updateSpecialPrices` (`Villager`),
    // so the discount survives until the next screen opens.
    c.close_menu(&mut srv);
    assert!(
        offer_diffs(&srv, eid).iter().any(|d| *d > 0),
        "26.3 keeps the special prices after the screen closes"
    );
    // Re-opening recomputes them from zero — NOT by stacking a second
    // discount on the first.
    let before = offer_diffs(&srv, eid);
    c.interact_entity(&mut srv, eid, 0);
    let after = offer_diffs(&srv, eid);
    assert_eq!(
        before, after,
        "updateSpecialPrices resets first, so a second open doubles nothing"
    );
}

/// A hit by the trading player, with the trade screen still open, reprices the
/// villager and sends one fresh `MerchantOffers` list. 26.3
/// `onReputationEventFrom` (`Villager`) calls
/// `updateSpecialPrices(tradingPlayer)` for a trading-player source, and that
/// call ends with the offers send (`Villager`), so no second
/// resend follows and the client sees the repriced diffs at once.
#[test]
fn hurting_a_villager_with_the_trade_screen_open_resends_repriced_offers() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    let eid = setup_librarian(&mut srv, &mut c);

    // Open the screen first: the reputation is still zero, so the offers
    // open unpriced. Then drop the open-time packets from the journal.
    c.interact_entity(&mut srv, eid, 0);
    assert!(
        offer_diffs(&srv, eid).iter().all(|d| *d == 0),
        "the screen opens on fresh offers"
    );
    c.clear_journal();

    let uuid = srv.player(N).identity.uuid;
    assert!(
        hit_villager(&mut srv, &mut c, eid),
        "the sword hit must land on the villager"
    );
    let reputation = reputation(&srv, eid, uuid);
    assert!(
        reputation < 0,
        "the hit is recorded as a VILLAGER_HURT gossip (reputation {reputation})"
    );

    let sent = c.all::<wp::MerchantOffers>();
    assert_eq!(
        sent.len(),
        1,
        "one reprice sends exactly one fresh offer list"
    );
    let sent_diffs: Vec<i32> = sent[0].offers.0.iter().map(|o| o.special_price_diff).collect();
    assert_eq!(
        sent_diffs,
        offer_diffs(&srv, eid),
        "the sent list carries the stored, repriced diffs"
    );
    assert!(
        sent_diffs.iter().any(|d| *d > 0),
        "the sent prices are raised ({sent_diffs:?})"
    );
}

/// A `/data` write on a villager reprices its offers only while a player is
/// trading with it. 26.3 `Villager.postDataManipulated` (`Villager`)
/// calls `updateSpecialPrices(tradingPlayer)` when one exists, and
/// `EntityDataAccessor.setData` (`EntityDataAccessor`) calls the hook
/// after loading the edited tag. The write carries a `MAJOR_POSITIVE` gossip
/// for the player, so the reprice reads the reputation the write itself loaded.
#[test]
fn a_data_write_on_a_trading_villager_reprices_its_offers() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    let eid = setup_librarian(&mut srv, &mut c);
    let uuid = srv.player(N).identity.uuid;
    let u = uuid.as_u128();
    let target = format!(
        "[I;{},{},{},{}]",
        (u >> 96) as u32 as i32,
        (u >> 64) as u32 as i32,
        (u >> 32) as u32 as i32,
        u as u32 as i32
    );
    // `/data` keeps the brain (`keep_brain_memory`), so the villager's JOB_SITE
    // memory survives the load and `ResetProfession` does not clear its offers.
    let write = |srv: &mut TestServer, value: i32| {
        srv.cmd(&format!(
            "data merge entity {eid} {{Gossips:[{{Target:{target},Type:\"major_positive\",Value:{value}}}]}}"
        ));
    };

    // No trader open: the gossip loads, but nothing reprices and nothing is sent.
    c.clear_journal();
    write(&mut srv, 4);
    c.sync(&mut srv, 2);
    assert!(reputation(&srv, eid, uuid) > 0, "the Gossips write loads the reputation");
    assert!(
        offer_diffs(&srv, eid).iter().all(|d| *d == 0),
        "no trading player, so the write does not reprice"
    );
    assert!(
        c.all::<wp::MerchantOffers>().is_empty(),
        "no trading player, so the write sends no offers"
    );

    // Open the screen: the positive reputation discounts on open.
    c.interact_entity(&mut srv, eid, 0);
    let before = offer_diffs(&srv, eid);
    assert!(
        before.iter().any(|d| *d < 0),
        "a positive reputation discounts on open ({before:?})"
    );

    // The write now reprices and sends one list, with the deeper discount.
    c.clear_journal();
    write(&mut srv, 20);
    c.sync(&mut srv, 2);
    let after = offer_diffs(&srv, eid);
    let sent = c.all::<wp::MerchantOffers>();
    assert_eq!(sent.len(), 1, "one reprice sends exactly one offer list");
    let sent_diffs: Vec<i32> = sent[0].offers.0.iter().map(|o| o.special_price_diff).collect();
    assert_eq!(
        sent_diffs, after,
        "the sent list carries the stored, repriced diffs"
    );
    assert!(
        after.iter().zip(&before).all(|(a, b)| a <= b)
            && after.iter().zip(&before).any(|(a, b)| a < b),
        "a higher reputation discounts harder ({before:?} -> {after:?})"
    );
}
