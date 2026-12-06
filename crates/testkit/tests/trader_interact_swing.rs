//! `WanderingTrader.mobInteract` (`WanderingTrader`) returns
//! `SUCCESS_SERVER` once it opens a trade, not `SUCCESS`
//! (`SwingSource.SERVER_ONLY`, `InteractionResult`).
//! `ServerGamePacketListenerImpl.handleInteract` then swings through
//! `swingAndResetAttackStrength(hand, ..., swingSource != PREDICTED)`, so the
//! swinger's own connection receives `ClientboundSwingAnimationPacket` as well
//! as the trackers. A `SUCCESS` (predicted) result would leave the swinger out.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "TraderSwingBot";
const W: &str = "TraderSwingWatch";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    let w = FakeClient::connect(&mut srv, W);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.tp(W, 0.5, 201.0, 2.5);
    (srv, c, w)
}

/// Swing packets `c`'s connection received for entity `eid`.
fn swings_of(c: &FakeClient, eid: i32) -> Vec<wp::SwingAnimation> {
    c.all::<wp::SwingAnimation>()
        .into_iter()
        .filter(|s| s.entity_id == eid)
        .collect()
}

#[test]
fn a_trade_opening_click_swings_for_the_swinger_too() {
    let (mut srv, mut c, mut w) = boot();
    let pid = srv.eid(N);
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
    c.clear_journal();
    w.clear_journal();

    c.interact_entity(&mut srv, vid, 0);
    c.sync(&mut srv, 2);
    w.barrier(&mut srv);

    assert!(
        beichen_server::gameplay::merchant::is_trading(&srv.server, vid),
        "the click opened the trader's screen, so the SUCCESS_SERVER branch ran"
    );
    let own = swings_of(&c, pid);
    assert_eq!(own.len(), 1, "SERVER_ONLY: the swinger receives its own swing");
    assert_eq!(own[0].hand, 0, "the main hand was used");
    let seen = swings_of(&w, pid);
    assert_eq!(seen.len(), 1, "the watcher receives the swing");
    assert_eq!(seen[0].hand, 0, "the main hand was used");
}
