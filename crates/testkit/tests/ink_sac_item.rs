//! `InkSacItem` (`InkSacItem`) — the sign applicator that
//! removes the glow (`tryApplyToSign` via `SignBlock.useItemOn`):
//! a written non-glowing side refuses the sac, a glowing side loses
//! `has_glowing_text` and costs one sac, and a second use changes
//! nothing (`SignText.setHasGlowingText` returns `this` when unchanged →
//! `SignBlockEntity.setText` reports false).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "InkBot";
const SIGN: BlockPos = BlockPos::new(2, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    // NORTH of the sign: the placed default state is `rotation = 8`
    // whose front points north (`StandingSignBlock` `getYRotationDegrees`),
    // same fixture as the glow-ink applicator test.
    srv.tp(N, 2.5, 201.0, -2.5);
    (srv, c)
}

fn sign_glow(srv: &TestServer, pos: BlockPos, side: &str) -> Option<bool> {
    let level = srv.server.overworld().id;
    let be = srv.server.level(level).world.block_entity(pos)?;
    be.get_compound(side)?
        .get_byte("has_glowing_text")
        .map(|b| b == 1)
}

/// Ink un-glows the facing side once and is consumed once.
#[test]
fn ink_sac_un_glows_the_facing_sign_side_once() {
    let (mut srv, mut c) = boot();
    let level = srv.server.overworld().id;
    srv.cmd("setblock 2 201 0 minecraft:oak_sign");
    srv.tick_n(2);
    assert!(
        srv.server.level(level).world.block_state(SIGN).block().name().contains("sign"),
        "sign placed"
    );

    // The real `ServerboundSignUpdate` path: the right click first makes this
    // player the sign's allowed editor (`SignBlockEntity.updateSignText`
    // refuses anyone else), then the packet writes the text.
    c.place(&mut srv, SIGN, 1);
    c.sync(&mut srv, 2);
    c.send(
        mc_protocol::packets::play_serverbound::SignUpdate::ID,
        &mc_protocol::packets::play_serverbound::SignUpdate {
            pos: SIGN,
            lines: ["hi".to_string(), String::new(), String::new(), String::new()],
            slot: 1,
        },
    );
    c.sync(&mut srv, 2);

    // A written but non-glowing side: `setHasGlowingText(false)` is a no-op
    // (`SignText`) — no write, no consume.
    srv.give(N, "ink_sac", 8);
    c.hold(&mut srv, "ink_sac");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "ink_sac");
    c.place(&mut srv, SIGN, 1);
    c.sync(&mut srv, 4);
    assert!(!sign_glow(&srv, SIGN, "front_text").unwrap_or(false), "not glowing to begin with");
    assert_eq!(srv.count_item(N, "ink_sac"), before, "unchanged side consumes nothing");

    // Glow the front side with a glow sac (`GlowInkSacItem`).
    srv.give(N, "glow_ink_sac", 1);
    c.hold(&mut srv, "glow_ink_sac");
    c.sync(&mut srv, 2);
    c.place(&mut srv, SIGN, 1);
    c.sync(&mut srv, 4);
    assert_eq!(sign_glow(&srv, SIGN, "front_text"), Some(true), "glow sac applied");

    // Ink removes the glow and consumes one (`InkSacItem`,
    // `SignBlock`).
    c.hold(&mut srv, "ink_sac");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "ink_sac");
    c.place(&mut srv, SIGN, 1);
    c.sync(&mut srv, 4);
    assert!(!sign_glow(&srv, SIGN, "front_text").unwrap_or(true), "facing side un-glows");
    assert!(!sign_glow(&srv, SIGN, "back_text").unwrap_or(false), "the far side is untouched");
    assert_eq!(srv.count_item(N, "ink_sac"), before - 1, "one sac consumed");

    // Already dark: `setHasGlowingText(false)` is a no-op again — no write,
    // no consume (`SignText`, `SignBlockEntity`).
    c.place(&mut srv, SIGN, 1);
    c.sync(&mut srv, 4);
    assert_eq!(srv.count_item(N, "ink_sac"), before - 1, "second use consumes nothing");
}
