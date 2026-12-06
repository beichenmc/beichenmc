//! `GlowInkSacItem` (`GlowInkSacItem`) — the sign applicator
//! (`tryApplyToSign` via `SignBlock.useItemOn`): the side the player
//! faces gets `has_glowing_text`, one sac is consumed, a second use of the
//! same side changes nothing (`SignText.setHasGlowingText` returns `this`
//! when unchanged → `SignBlockEntity.setText` reports false), and a sign
//! with no message never takes the ink (`SignText.hasMessage`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "GlowBot";
const SIGN: BlockPos = BlockPos::new(2, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    // NORTH of the sign: the placed default state is `rotation = 8`
    // whose front points north (`StandingSignBlock` `getYRotationDegrees`),
    // same fixture as the dye applicator test.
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

/// Glow ink lights the facing side once and is consumed once.
#[test]
fn glow_ink_lights_the_facing_sign_side_once() {
    let (mut srv, mut c) = boot();
    let level = srv.server.overworld().id;
    srv.cmd("setblock 2 201 0 minecraft:oak_sign");
    srv.tick_n(2);
    assert!(
        srv.server.level(level).world.block_state(SIGN).block().name().contains("sign"),
        "sign placed"
    );

    // Blank sign: `canApplyToSign` = `hasMessage` fails — no glow, no
    // consume (`SignApplicator`).
    srv.give(N, "glow_ink_sac", 8);
    c.hold(&mut srv, "glow_ink_sac");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "glow_ink_sac");
    c.place(&mut srv, SIGN, 1);
    c.sync(&mut srv, 4);
    // A fresh sign carries no BE text tag yet (`SignText` default) — either
    // way it is not glowing.
    assert!(!sign_glow(&srv, SIGN, "front_text").unwrap_or(false), "blank sign refuses the ink");
    assert_eq!(srv.count_item(N, "glow_ink_sac"), before, "no message consumes nothing");

    // A written side takes the glow and consumes one
    // (`GlowInkSacItem`, `SignBlock`).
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
    c.place(&mut srv, SIGN, 1);
    c.sync(&mut srv, 4);
    assert_eq!(sign_glow(&srv, SIGN, "front_text"), Some(true), "facing side glows");
    assert!(!sign_glow(&srv, SIGN, "back_text").unwrap_or(false), "the far side is untouched");
    assert_eq!(srv.count_item(N, "glow_ink_sac"), before - 1, "one sac consumed");

    // Already glowing: `setHasGlowingText(true)` is a no-op — no write, no
    // consume (`SignText`, `SignBlockEntity`).
    c.place(&mut srv, SIGN, 1);
    c.sync(&mut srv, 4);
    assert_eq!(srv.count_item(N, "glow_ink_sac"), before - 1, "second use consumes nothing");
}
