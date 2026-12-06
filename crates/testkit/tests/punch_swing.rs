//! `ServerGamePacketListenerImpl.handlePunch` (`ServerGamePacketListenerImpl`)
//! through `combat::handle_punch`:
//! - the swing goes through `LivingEntity.swing` (`LivingEntity`),
//!   so it shares the `SwingState.startIfAble` gate (`LivingEntity`)
//!   with a drop: refused while `ticks > 0 && ticks <= duration / 2` (duration 6,
//!   so ticks 1..=3), accepted again at tick 4;
//! - `resetAttackStrengthTicker()` runs after the swing, unconditionally, so a
//!   refused swing still resets the ticker.
//!
//! Asserted on server state (`swing_state`, `attack_strength_ticks`) and
//! the handler is called directly, so no game tick runs between a punch and its
//! check. `FakeClient::barrier` ticks the server, which would shift the timeline.

use beichen_server::gameplay::combat;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "PunchBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// One left-click punch. The ticker is charged first so a reset is observable.
fn punch(srv: &mut TestServer) {
    let eid = srv.eid(N);
    srv.server
        .players.players
        .get_mut(&eid)
        .expect("puncher")
        .attack_strength_ticks = 100;
    combat::handle_punch(&mut srv.server, eid);
}

/// The tick of the swing the server accepted last, while it is running
/// (`None` before any swing or once it has ended). Derived from
/// `SwingState.ticks` (ticks since `start_if_able` accepted it).
fn swing_started(srv: &TestServer) -> Option<u64> {
    let s = &srv.player(N).swing_state;
    s.duration.map(|_| srv.server.core.tick_count.saturating_sub(s.ticks as u64))
}

fn ticker(srv: &TestServer) -> i32 {
    srv.player(N).attack_strength_ticks
}

#[test]
fn an_accepted_punch_starts_the_swing_and_resets_the_ticker() {
    let (mut srv, _c) = boot();
    let t = srv.server.core.tick_count;
    punch(&mut srv);
    assert_eq!(swing_started(&srv), Some(t), "the punch starts a swing at T");
    assert_eq!(ticker(&srv), 0, "the ticker is reset after an accepted swing");
}

#[test]
fn a_punch_inside_the_running_swing_is_refused_but_still_resets_the_ticker() {
    let (mut srv, _c) = boot();

    // Tick T: the first punch starts a 6-tick swing.
    let t = srv.server.core.tick_count;
    punch(&mut srv);
    assert_eq!(swing_started(&srv), Some(t), "the first punch starts a swing at T");

    // Tick T+1 (ticks = 1): refused, and the ticker is still reset.
    srv.tick_n(1);
    punch(&mut srv);
    assert_eq!(swing_started(&srv), Some(t), "tick 1 of the running swing is refused");
    assert_eq!(ticker(&srv), 0, "a refused swing still resets the ticker");

    // Tick T+3 (ticks = 3 = duration / 2): still refused.
    srv.tick_n(2);
    punch(&mut srv);
    assert_eq!(swing_started(&srv), Some(t), "tick 3 of the running swing is refused");
    assert_eq!(ticker(&srv), 0, "a refused swing still resets the ticker at tick 3");

    // Tick T+4 (ticks = 4 > 3): the gate opens and a new swing starts.
    srv.tick_n(1);
    punch(&mut srv);
    assert_eq!(
        swing_started(&srv),
        Some(srv.server.core.tick_count),
        "a punch after half the swing starts a new one"
    );
}
