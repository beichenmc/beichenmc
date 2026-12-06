//! `/swing` through the server (`SwingCommand`, `LivingEntity.swing`
//! `LivingEntity`, `SwingAnimationArgument`).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const A: &str = "SwingA";
const B: &str = "SwingB";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    a.sync(&mut srv, 3);
    let mut b = FakeClient::connect(&mut srv, B);
    b.sync(&mut srv, 3);
    a.sync(&mut srv, 3);
    (srv, a, b)
}

#[test]
fn swing_sends_the_hand_animation_and_duration_to_the_swinger_and_trackers() {
    let (mut srv, mut a, mut b) = boot();
    // `mainhand`/`offhand` take `animation` then `duration`; OFF_HAND is ordinal 1, STAB is 2.
    assert_eq!(srv.cmd(&format!("swing {A} offhand stab 3")), format!("Made {A} swing an arm"));
    let s = a.expect::<wp::SwingAnimation>(&mut srv, 60);
    assert_eq!((s.entity_id, s.hand, s.animation, s.duration), (srv.eid(A), 1, 2, 3));
    // `ClientboundSwingAnimationPacket` also reaches the other tracking player.
    let t = b.expect::<wp::SwingAnimation>(&mut srv, 60);
    assert_eq!((t.hand, t.animation, t.duration), (1, 2, 3));
}

#[test]
fn swing_defaults_to_the_main_hand_whack_for_six_ticks() {
    let (mut srv, mut a, _b) = boot();
    assert_eq!(srv.cmd(&format!("swing {A}")), format!("Made {A} swing an arm"));
    let s = a.expect::<wp::SwingAnimation>(&mut srv, 60);
    // `SwingAnimation.DEFAULT` = WHACK (1) for 6 ticks; the main hand is ordinal 0.
    assert_eq!((s.hand, s.animation, s.duration), (0, 1, 6));
    // `mainhand whack` without a duration keeps the default 6 ticks.
    a.sync(&mut srv, 10);
    assert_eq!(srv.cmd(&format!("swing {A} mainhand whack")), format!("Made {A} swing an arm"));
    let s = a.expect::<wp::SwingAnimation>(&mut srv, 60);
    assert_eq!((s.hand, s.animation, s.duration), (0, 1, 6));
}

#[test]
fn swing_refuses_an_unknown_animation_and_a_sub_tick_duration() {
    let (mut srv, _a, _b) = boot();
    // `SwingAnimationArgument.parse`: `argument.swing_animation.invalid` at parse time.
    let bad = srv.cmd(&format!("swing {A} mainhand bogus"));
    assert!(bad.starts_with("Unknown swing animation type: bogus"), "{bad}");
    // `TimeArgument.time(1)`: a duration below one tick is `argument.time.tick_count_too_low`.
    let short = srv.cmd(&format!("swing {A} mainhand whack 0"));
    assert!(short.starts_with("The tick count must not be less than 1: found 0"), "{short}");
}

#[test]
fn swing_reports_no_living_entities_for_a_dropped_item() {
    let (mut srv, _a, _b) = boot();
    assert!(!srv.cmd("summon minecraft:item 0 200 0").contains("Unknown"));
    // Every target is tracked, but an item is not living: `commands.swing.failed.notliving`.
    assert_eq!(srv.cmd("swing @e[type=minecraft:item]"), "No living entities were found to swing");
}
