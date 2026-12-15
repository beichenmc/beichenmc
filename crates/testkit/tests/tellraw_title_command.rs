//! `/tellraw` and `/title` on the live server (vanilla `TellRawCommand`/`TitleCommand`, 26.2): the
//! SNBT component delivered as a system chat line, its per-target selector/score resolution, the
//! title/subtitle/actionbar packets, the times animation, clear/reset and the `commands.title.*`
//! feedback. Every command runs through `TestServer::cmd`, the real dispatcher.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;

const A: &str = "TrA";
const B: &str = "TrB";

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

/// True once the client has a system chat line rendering to exactly `want`.
fn saw_line(c: &FakeClient, want: &str) -> bool {
    c.all::<up::SystemChat>().iter().any(|m| m.content.to_plain() == want)
}

#[test]
fn tellraw_delivers_the_component_without_feedback() {
    let (mut srv, mut a, mut b) = boot();
    // `TellRawCommand` returns the player count but sends no success message.
    assert_eq!(srv.cmd(r#"tellraw @a {"text":"Hello"}"#), "");
    a.until(&mut srv, "tellraw Hello", 60, |c| saw_line(c, "Hello"));
    b.until(&mut srv, "tellraw Hello", 60, |c| saw_line(c, "Hello"));

    // A bare word is valid SNBT (an unquoted string); a phrase with spaces is not and errors
    // `argument.component.invalid` like vanilla's `ComponentArgument`.
    assert_eq!(srv.cmd("tellraw @a hi"), "");
    a.until(&mut srv, "tellraw hi", 60, |c| saw_line(c, "hi"));
    let err = srv.cmd("tellraw @a hello world");
    assert!(err.starts_with("Invalid chat component '"), "not an argument.component.invalid error: {err}");
    let invalid_color = srv.cmd(r#"tellraw @a {"text":"bad",color:"nope"}"#);
    assert!(invalid_color.ends_with(r#"...ellraw @a {"text":"bad",color:"nope"}<--[HERE]"#), "{invalid_color}");

    // Unknown targets error `argument.entity.notfound.player`.
    assert_eq!(srv.cmd(r#"tellraw Nobody {"text":"x"}"#), "No player was found");
}

#[test]
fn tellraw_resolves_selectors_and_scores_per_target() {
    let (mut srv, mut a, _b) = boot();
    // `{selector:"@a"}` → the matched display names joined by ", " (`ComponentUtils.formatList`);
    // equal-distance ties keep store order, so the join is asserted order-insensitive.
    assert_eq!(srv.cmd(r#"tellraw TrA {"selector":"@a"}"#), "");
    a.until(&mut srv, "tellraw selector", 60, |c| {
        c.all::<up::SystemChat>().iter().any(|m| {
            let s = m.content.to_plain();
            s.contains(A) && s.contains(B) && s.contains(", ")
        })
    });

    // `{score:{...}}` → the scoreboard value (`ScoreContents.getScore`), empty when unset.
    srv.cmd("scoreboard objectives add tr_obj dummy");
    srv.cmd("scoreboard players set TrA tr_obj 7");
    assert_eq!(srv.cmd(r#"tellraw TrA {"score":{"name":"TrA","objective":"tr_obj"}}"#), "");
    a.until(&mut srv, "tellraw score", 60, |c| saw_line(c, "7"));
}

#[test]
fn title_show_pushes_title_subtitle_and_actionbar() {
    let (mut srv, mut a, mut b) = boot();
    assert_eq!(srv.cmd(r#"title @a title {"text":"Big"}"#), "Showing new title for 2 players");
    a.until(&mut srv, "SetTitleText", 60, |c| c.seen_ids().contains(&up::SetTitleText::ID));
    assert_eq!(a.last::<up::SetTitleText>().expect("journaled").text.to_plain(), "Big");

    // Single target: the feedback quotes the target's display name (`TitleCommand`).
    assert_eq!(srv.cmd(r#"title TrA subtitle {"text":"Sub"}"#), "Showing new subtitle for TrA");
    a.until(&mut srv, "SetSubtitleText", 60, |c| c.seen_ids().contains(&up::SetSubtitleText::ID));
    assert_eq!(a.last::<up::SetSubtitleText>().expect("journaled").text.to_plain(), "Sub");
    assert!(b.last::<up::SetSubtitleText>().is_none(), "only the named target is addressed");

    // `actionbar` is the decodable `ClientboundSetActionBarTextPacket`.
    assert_eq!(srv.cmd(r#"title TrB actionbar {"text":"Bar"}"#), "Showing new actionbar title for TrB");
    let bar = b.expect::<up::SetActionBarText>(&mut srv, 60);
    assert_eq!(bar.text.to_plain(), "Bar");
    assert!(a.last::<up::SetActionBarText>().is_none(), "only the named target is addressed");
}

#[test]
fn title_times_clear_and_reset() {
    let (mut srv, mut a, mut b) = boot();
    // `TimeArgument.time()` units: `s` is 20 ticks (`TitleCommand`).
    assert_eq!(srv.cmd("title @a times 1s 2 3s"), "Changed title display times for 2 players");
    a.until(&mut srv, "SetTitlesAnimation", 60, |c| c.seen_ids().contains(&up::SetTitlesAnimation::ID));
    let t = a.last::<up::SetTitlesAnimation>().expect("journaled");
    assert_eq!((t.fade_in, t.stay, t.fade_out), (20, 2, 60));

    assert_eq!(srv.cmd("title @a clear"), "Cleared titles for 2 players");
    a.until(&mut srv, "ClearTitles clear", 60, |c| c.seen_ids().contains(&up::ClearTitles::ID));
    assert!(!a.last::<up::ClearTitles>().expect("journaled").reset_times);

    assert_eq!(srv.cmd("title TrB reset"), "Reset title options for TrB");
    b.until(&mut srv, "ClearTitles reset", 60, |c| c.seen_ids().contains(&up::ClearTitles::ID));
    assert!(b.last::<up::ClearTitles>().expect("journaled").reset_times);
}
