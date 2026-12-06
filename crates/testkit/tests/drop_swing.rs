//! `LivingEntity.drop` (`LivingEntity`) through
//! `drop_item_from_player`:
//! - `Prediction::Predicted` swings for the other trackers only; the dropper
//!   already played its own swing on the client.
//! - `Prediction::ServerOnly` also sends the swing to the dropper.
//! - Both share the `SwingState.startIfAble` gate (`LivingEntity`):
//!   a swing started at tick T is refused while `ticks > 0 && ticks <= duration / 2`
//!   (duration 6 by default, so ticks 1..=3), and accepted again at tick 4.
//!
//! The gate is asserted on the server's `swing_state` (its `SwingState` only
//! advances when a swing is accepted), so the timeline does not depend on packet delivery.
//! Packet counts are read after `FakeClient::barrier`, which waits until every
//! frame the server queued has reached the client.

use beichen_server::gameplay::entities::{drop_item_from_player, Prediction};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::item::Item;
use mc_protocol::item::ItemStack;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "SwingBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn stone() -> ItemStack {
    ItemStack {
        item: Item::from_name("minecraft:stone").unwrap(),
        count: 1,
        patch: Default::default(),
    }
}

fn drop_once(srv: &mut TestServer, prediction: Prediction) {
    let eid = srv.eid(N);
    drop_item_from_player(&mut srv.server, eid, stone(), false, false, prediction)
        .expect("drop spawns an item");
}

/// The tick of the swing the server accepted last, while it is running
/// (`None` before any swing or once it has ended). Derived from
/// `SwingState.ticks` (ticks since `start_if_able` accepted it).
fn swing_started(srv: &TestServer) -> Option<u64> {
    let s = &srv.player(N).swing_state;
    s.duration.map(|_| srv.server.core.tick_count.saturating_sub(s.ticks as u64))
}

/// Swing packets the dropper's own connection received so far.
fn swings_to_dropper(c: &FakeClient) -> usize {
    c.packets()
        .iter()
        .filter(|(id, _)| *id == wp::SwingAnimation::ID)
        .count()
}

#[test]
fn predicted_drop_does_not_swing_for_the_dropper() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    c.clear_journal();
    drop_once(&mut srv, Prediction::Predicted);
    c.barrier(&mut srv);
    assert_eq!(
        swings_to_dropper(&c),
        0,
        "PREDICTED: the dropper plays its own swing on the client"
    );
}

#[test]
fn server_only_drop_swings_for_the_dropper_too() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    c.clear_journal();
    drop_once(&mut srv, Prediction::ServerOnly);
    c.barrier(&mut srv);
    assert_eq!(swings_to_dropper(&c), 1, "SERVER_ONLY: the swing reaches the dropper");
}

#[test]
fn a_drop_inside_the_running_swing_is_refused_until_half_its_duration() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    c.clear_journal();

    // Tick T: the first drop starts a 6-tick swing.
    let t = srv.server.core.tick_count;
    drop_once(&mut srv, Prediction::ServerOnly);
    assert_eq!(swing_started(&srv), Some(t), "the first drop starts a swing at T");

    // Tick T+1 (ticks = 1) and T+3 (ticks = 3 = duration / 2): both refused.
    srv.tick_n(1);
    drop_once(&mut srv, Prediction::ServerOnly);
    assert_eq!(swing_started(&srv), Some(t), "tick 1 of the running swing is refused");
    srv.tick_n(2);
    drop_once(&mut srv, Prediction::ServerOnly);
    assert_eq!(swing_started(&srv), Some(t), "tick 3 of the running swing is refused");

    // Tick T+4 (ticks = 4 > 3): the gate opens and a new swing starts.
    srv.tick_n(1);
    drop_once(&mut srv, Prediction::ServerOnly);
    assert_eq!(
        swing_started(&srv),
        Some(srv.server.core.tick_count),
        "a drop after half the swing starts a new one"
    );

    c.barrier(&mut srv);
    assert_eq!(swings_to_dropper(&c), 2, "only the two accepted swings reached the dropper");
}
