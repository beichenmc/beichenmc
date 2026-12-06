//! A merchant window outlives the trader for a moment: the click and the trade selection gates.
//!
//! Vanilla drops both packets when `containerMenu.stillValid(player)` is false — the click at
//! `ServerGamePacketListenerImpl`, `ServerboundSelectTrade` — and
//! `MerchantMenu.stillValid` (`MerchantMenu`) is `trader.stillValid(player)`
//! (`AbstractVillager`: `getTradingPlayer() == player && isAlive() &&
//! player.isWithinEntityInteractionRange(this, 4.0)`). The port's `close_if_invalid` runs in the
//! player tick, i.e. AFTER the packet pump of the same tick, so a packet pumped in that window has
//! to be refused by the menu check itself.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "TradeBot";

/// One librarian trade: 24 paper → 1 emerald, 12 uses, 7 villager XP. Level 2 so vanilla's
/// `ResetProfession` (`ResetProfession`, which only fires at `level() <= 1` with zero XP
/// and no job site) leaves the summoned profession alone.
const OFFER_NBT: &str = concat!(
    "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:2},",
    "Offers:{Recipes:[{buy:{id:\"minecraft:paper\",count:24},",
    "sell:{id:\"minecraft:emerald\",count:1},maxUses:12,xp:7,priceMultiplier:0.05F}]}}"
);

/// Give the just-summoned villager a real `JOB_SITE` so `ResetProfession` does not strip the
/// profession. Placed far from the villager, so `WorkAtPoi`/restock never fires inside the test.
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

fn villager_eid(server: &beichen_server::Server) -> i32 {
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
        .eid
}

/// Offer 0's `uses` on the summoned librarian (`None` once the entity is gone).
fn villager_uses(server: &beichen_server::Server, eid: i32) -> Option<i32> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let MobVariant::Villager { offers, .. } = &mob.variant else { return None };
    offers.get(0).map(|o| o.uses)
}

fn villager_dead(server: &beichen_server::Server, eid: i32) -> bool {
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.dead || m.living.health <= 0.0,
        _ => false,
    }
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.give(N, "paper", 40);
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 2 {OFFER_NBT}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.cmd("setblock 0 201 8 minecraft:lectern");
    hold_job_site(&mut srv, 0, 201, 8);
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    assert_eq!(srv.count_item(N, "paper"), 40, "paper granted");
    (srv, c)
}

/// Stand next to the trader and right-click it: `AbstractVillager.mobInteract` → `startTrading`.
fn open_trade(srv: &mut TestServer, c: &mut FakeClient) -> i32 {
    let vid = villager_eid(&srv.server);
    let pos = srv.server.entity_of(vid).expect("villager").pos;
    srv.tp(N, pos.x, pos.y, pos.z - 1.5);
    c.sync(srv, 2);
    c.interact_entity(srv, vid, 0);
    assert!(c.open_id != 0, "the merchant window must open");
    vid
}

/// The player is still within `entity_interaction_range + 4.0` of the trader, so a refusal can only
/// come from the liveness/reach gate the test is measuring.
fn assert_trader_in_reach(srv: &TestServer, vid: i32) {
    let vpos = srv.server.entity_of(vid).expect("villager").pos;
    let ppos = srv.player(N).pos;
    let distance = ((vpos.x - ppos.x).powi(2) + (vpos.y - ppos.y).powi(2) + (vpos.z - ppos.z).powi(2)).sqrt();
    assert!(distance < 4.0, "the trader must start within interaction reach, distance={distance}");
}

#[test]
fn a_click_on_a_dead_traders_result_slot_does_nothing() {
    let (mut srv, mut c) = boot();
    let vid = open_trade(&mut srv, &mut c);
    assert_trader_in_reach(&srv, vid);
    // Fill the payment slot and arm the result: the served trade would execute if the click ran.
    c.select_trade(&mut srv, 0);
    assert_eq!(c.open_stack(0).0.as_ref().map(|s| s.count), Some(40), "payment filled");
    assert_eq!(c.open_stack(2).0.as_ref().map(|s| s.item.name().to_string()).as_deref(), Some("minecraft:emerald"));

    let pid = srv.eid(N);
    assert!(hurt_mob(&mut srv.server, vid, &mk_simple_source("minecraft:generic"), 1000.0, Some(pid)), "the trader dies");
    assert!(villager_dead(&srv.server, vid), "the trader is dead");
    assert!(srv.player(N).open_menu.is_some(), "the window is still open: no tick ran the close yet");

    // The click is pumped before the player tick's `close_if_invalid`, so the menu check itself has
    // to drop it (`ServerGamePacketListenerImpl` → `MerchantMenu`).
    c.click_open(&mut srv, 2);
    c.sync(&mut srv, 4);

    assert_eq!(villager_uses(&srv.server, vid), Some(0), "the dead trader sold nothing");
    assert_eq!(srv.count_item(N, "emerald"), 0, "no emerald was created");
    assert!(srv.player(N).inventory.carried.0.is_none(), "nothing landed on the cursor");
    assert_eq!(srv.count_item(N, "paper"), 40, "the payment came back instead of being consumed");
    assert!(srv.player(N).open_menu.is_none(), "the player tick closes the window afterwards");
}

#[test]
fn a_trade_selection_on_a_dead_trader_does_nothing() {
    let (mut srv, mut c) = boot();
    let vid = open_trade(&mut srv, &mut c);
    assert_trader_in_reach(&srv, vid);
    // Payment slots are empty: a served selection would auto-fill them from the inventory
    // (`MerchantMenu.tryMoveItems`).
    let pid = srv.eid(N);
    assert!(hurt_mob(&mut srv.server, vid, &mk_simple_source("minecraft:generic"), 1000.0, Some(pid)), "the trader dies");

    // Deliver the packet to its handler without ticking: the player tick's `close_if_invalid` would
    // close the window first and hide the packet's own gate (`ServerGamePacketListenerImpl`).
    beichen_server::gameplay::merchant::select_trade(&mut srv.server, pid, 0);
    let menu = srv.player(N).open_menu.as_ref().expect("nothing ticked: the window is still open");
    assert!(menu.locals[0].0.is_none(), "no payment moved into a dead trader's window");
    assert!(menu.locals[1].0.is_none(), "the second payment slot stays empty");
    assert_eq!(srv.count_item(N, "paper"), 40, "the paper stayed in the inventory");
}

#[test]
fn a_click_on_a_far_traders_result_slot_does_nothing() {
    let (mut srv, mut c) = boot();
    let vid = open_trade(&mut srv, &mut c);
    assert_trader_in_reach(&srv, vid);
    c.select_trade(&mut srv, 0);
    assert_eq!(c.open_stack(0).0.as_ref().map(|s| s.count), Some(40), "payment filled");

    // `Player.isWithinEntityInteractionRange(this, 4.0)` (`Player`): step out of it.
    let pid = srv.eid(N);
    srv.server.teleport_player(pid, LevelId::OVERWORLD, Vec3::new(0.5, 201.0, 40.5), 0.0, 0.0);
    c.click_open(&mut srv, 2);
    c.sync(&mut srv, 4);

    assert_eq!(villager_uses(&srv.server, vid), Some(0), "the far trader sold nothing");
    assert_eq!(srv.count_item(N, "emerald"), 0, "no emerald was created");
    assert!(srv.player(N).inventory.carried.0.is_none(), "nothing landed on the cursor");
    assert_eq!(srv.count_item(N, "paper"), 40, "the payment came back instead of being consumed");
}

#[test]
fn a_trade_selection_on_a_far_trader_does_nothing() {
    let (mut srv, mut c) = boot();
    let _vid = open_trade(&mut srv, &mut c);
    let pid = srv.eid(N);
    srv.server.teleport_player(pid, LevelId::OVERWORLD, Vec3::new(0.5, 201.0, 40.5), 0.0, 0.0);

    beichen_server::gameplay::merchant::select_trade(&mut srv.server, pid, 0);
    let menu = srv.player(N).open_menu.as_ref().expect("nothing ticked: the window is still open");
    assert!(menu.locals[0].0.is_none(), "no payment moved into an out-of-reach trader's window");
    assert!(menu.locals[1].0.is_none(), "the second payment slot stays empty");
    assert_eq!(srv.count_item(N, "paper"), 40, "the paper stayed in the inventory");
}
