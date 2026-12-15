//! `ButtonBlock` (`ButtonBlock`) and `SignBlock.useWithoutItem`
//! (`SignBlock`) through the use-block path:
//! - `useWithoutItem` (`ButtonBlock`): a powered button CONSUMEs the
//!   click; an unpowered one `press`es.
//! - release (`tick` → `checkPressed`): the hold is 20 ticks on the
//!   stone set and 30 on the wooden, cherry, nether and bamboo sets
//!   (`Blocks`).
//! - waxed signs FAIL with a sound and `SUCCESS_SERVER`; editable
//!   signs open the editor. Neither falls through to placing the
//!   held block.
//! Regression guards: the timings and sound ids are derived from the vanilla
//! tables above, not from a vanilla run.

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::misc;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::packets::play_serverbound as sb;

const N: &str = "SignButtonBot";

/// The player stands at (0.5, 201, 0.5); every target is within 3 blocks.
const WAXED_SIGN: BlockPos = BlockPos { x: 2, y: 201, z: 0 };
const EDITABLE_SIGN: BlockPos = BlockPos { x: 2, y: 201, z: 2 };
const STONE_BUTTON: BlockPos = BlockPos { x: 3, y: 201, z: 0 };
const OAK_BUTTON: BlockPos = BlockPos { x: 3, y: 201, z: 2 };

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn powered(srv: &TestServer, pos: BlockPos) -> Option<&'static str> {
    srv.server.overworld().world.block_state(pos).property("powered")
}

fn name_at(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).block().name().to_string()
}

fn waxed(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server.overworld().world.block_entity(pos).and_then(|be| be.get_byte("is_waxed")) == Some(1)
}

/// `OpenSignEditor` packets the client has received so far.
fn editor_opens(c: &FakeClient) -> usize {
    c.packets().iter().filter(|(id, _)| *id == wp::OpenSignEditor::ID).count()
}

fn above(pos: BlockPos) -> BlockPos {
    BlockPos::new(pos.x, pos.y + 1, pos.z)
}

/// Send one bare-hand floor-face click on `pos` and tick the server one tick at a time until the button
/// reads powered. Returns the server tick that handled the click, read right after that tick, so no tick
/// passes between the press and the observation.
fn click_and_observe_press(srv: &mut TestServer, c: &mut FakeClient, pos: BlockPos) -> u64 {
    c.send(
        sb::UseItemOn::ID,
        &sb::UseItemOn {
            hand: 0,
            block_hit: mc_protocol::BlockHitResult {
                pos,
                direction: 1,
                cursor: Vec3 { x: 0.5, y: 0.0, z: 0.5 },
                inside: false,
                world_border_hit: false,
            },
            sequence: 1,
        },
    );
    for _ in 0..2000 {
        srv.tick();
        if powered(srv, pos) == Some("true") {
            return srv.server.core.tick_count;
        }
    }
    panic!("the bare-hand click never pressed the button");
}

#[test]
fn stone_button_consumes_while_powered_and_releases_after_20_ticks() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 3 201 0 minecraft:stone_button[face=floor,facing=north,powered=false]");
    srv.tick_n(2);

    // `useWithoutItem` (`ButtonBlock`) → `press`. The click is sent raw and the
    // server is ticked one tick at a time until the button reads powered, so `pressed_at` is the tick that
    // handled the click. (`place` returns on the ack, which reaches the client a variable number of ticks
    // after the press under load, so the ack cannot give the press tick.)
    let pressed_at = click_and_observe_press(&mut srv, &mut c, STONE_BUTTON);
    assert_eq!(powered(&srv, STONE_BUTTON), Some("true"), "a bare-hand click presses the button");

    // Powered: CONSUME. The press is held and nothing else changes.
    c.place(&mut srv, STONE_BUTTON, 1);
    c.sync(&mut srv, 2);
    assert_eq!(powered(&srv, STONE_BUTTON), Some("true"), "a powered button stays down");

    // `ButtonBlock` schedules the release `ticksToStayPressed` (20, `Blocks`)
    // game ticks ahead of the game time at the press. Vanilla game packets do not run inside
    // `tickConnection`: `PacketUtils.ensureRunningOnSameThread` (`PacketUtils`) re-submits each
    // handler to the server's packet processor, and those tasks drain between ticks in
    // `waitUntilNextTick` / `pollTask` (`MinecraftServer`), before the next
    // `tickServer` → `tickChildren` → `level.tick`. So the press is scheduled at game time `pressed_at - 1` and
    // fires in tick `pressed_at + 19`: held through `pressed_at + 18`, released once `pressed_at + 19` has run.
    while srv.server.core.tick_count < pressed_at + 19 {
        assert_eq!(powered(&srv, STONE_BUTTON), Some("true"), "still held before the release tick");
        srv.tick();
    }
    assert_eq!(powered(&srv, STONE_BUTTON), Some("false"), "released on tick pressed_at + 19");

    // Released, so the next click presses again.
    c.place(&mut srv, STONE_BUTTON, 1);
    c.sync(&mut srv, 2);
    assert_eq!(powered(&srv, STONE_BUTTON), Some("true"), "a released button presses again");
}

#[test]
fn oak_button_holds_for_30_ticks() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 3 201 2 minecraft:oak_button[face=floor,facing=north,powered=false]");
    srv.tick_n(2);

    c.place(&mut srv, OAK_BUTTON, 1);
    c.sync(&mut srv, 2);
    assert_eq!(powered(&srv, OAK_BUTTON), Some("true"), "a bare-hand click presses the oak button");

    // `Blocks`: wooden buttons hold 30 ticks. About 2 ticks have passed.
    srv.tick_n(20);
    assert_eq!(powered(&srv, OAK_BUTTON), Some("true"), "still held before 30 ticks");
    srv.tick_n(20);
    assert_eq!(powered(&srv, OAK_BUTTON), Some("false"), "released after 30 ticks");
}

#[test]
fn button_hold_and_click_sound_follow_their_block_set() {
    // Hold: stone set (`Blocks`) is 20; wooden, cherry,
    // nether and bamboo are 30.
    assert_eq!(misc::button_ticks_to_stay_pressed("minecraft:stone_button"), 20);
    assert_eq!(misc::button_ticks_to_stay_pressed("minecraft:polished_blackstone_button"), 20);
    for name in [
        "minecraft:oak_button",
        "minecraft:cherry_button",
        "minecraft:crimson_button",
        "minecraft:warped_button",
        "minecraft:bamboo_button",
        "minecraft:poplar_button",
    ] {
        assert_eq!(misc::button_ticks_to_stay_pressed(name), 30, "{name}");
    }

    // Click sound (`ButtonBlock.playSound`) → `BlockSetType` sounds.
    assert_eq!(misc::button_click_sound("minecraft:stone_button", true), "minecraft:block.stone_button.click_on");
    assert_eq!(
        misc::button_click_sound("minecraft:polished_blackstone_button", false),
        "minecraft:block.stone_button.click_off"
    );
    assert_eq!(
        misc::button_click_sound("minecraft:cherry_button", true),
        "minecraft:block.cherry_wood_button.click_on"
    );
    assert_eq!(
        misc::button_click_sound("minecraft:crimson_button", false),
        "minecraft:block.nether_wood_button.click_off"
    );
    assert_eq!(
        misc::button_click_sound("minecraft:warped_button", true),
        "minecraft:block.nether_wood_button.click_on"
    );
    assert_eq!(
        misc::button_click_sound("minecraft:bamboo_button", true),
        "minecraft:block.bamboo_wood_button.click_on"
    );
    assert_eq!(
        misc::button_click_sound("minecraft:oak_button", false),
        "minecraft:block.wooden_button.click_off"
    );
    assert_eq!(
        misc::button_click_sound("minecraft:poplar_button", true),
        "minecraft:block.wooden_button.click_on"
    );
}

#[test]
fn waxed_sign_fails_and_editable_sign_opens_the_editor_without_placing() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 201 0 minecraft:oak_sign");
    srv.cmd("setblock 2 201 2 minecraft:oak_sign");
    srv.tick_n(2);

    // Wax the first sign with honeycomb.
    srv.give(N, "honeycomb", 1);
    c.hold(&mut srv, "honeycomb");
    c.place(&mut srv, WAXED_SIGN, 1);
    c.sync(&mut srv, 2);
    assert!(waxed(&srv, WAXED_SIGN), "honeycomb waxes the sign");

    // Waxed (`SignBlock`): FAIL sound, SUCCESS_SERVER, no editor,
    // and the held stone is not placed on the sign.
    srv.give(N, "stone", 1);
    c.hold(&mut srv, "stone");
    let editors = editor_opens(&c);
    c.place(&mut srv, WAXED_SIGN, 1);
    c.sync(&mut srv, 2);
    assert_eq!(editor_opens(&c), editors, "a waxed sign never opens the editor");
    assert_eq!(name_at(&srv, above(WAXED_SIGN)), "minecraft:air", "the held stone is not placed");
    assert_eq!(srv.count_item(N, "stone"), 1, "the stone stays in hand");

    // Editable (`SignBlock`): the editor opens once for this sign,
    // and the held stone is still not placed.
    let before = editor_opens(&c);
    c.place(&mut srv, EDITABLE_SIGN, 1);
    c.sync(&mut srv, 2);
    assert_eq!(editor_opens(&c), before + 1, "an editable sign opens the editor once");
    assert_eq!(name_at(&srv, above(EDITABLE_SIGN)), "minecraft:air", "the held stone is not placed");
}

/// `SignBlock.useWithoutItem` (`SignBlock`) with `otherPlayerIsEditingSign`:
/// the first click sets the sign's allowed editor to this player (`openTextEdit`). A second
/// player's click does not open the editor while that editor is open. Once the first player is more than
/// 4 blocks away the editor is cleared (`SignBlockEntity`) and the second click opens it.
#[test]
fn a_sign_another_player_is_editing_does_not_open_for_a_second_player() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 201 2 minecraft:oak_sign");
    srv.tick_n(2);
    c.place(&mut srv, EDITABLE_SIGN, 1);
    c.sync(&mut srv, 2);
    assert_eq!(editor_opens(&c), 1, "the first player opens the editor");

    const OTHER: &str = "SignSecondBot";
    let mut d = FakeClient::connect(&mut srv, OTHER);
    srv.tp(OTHER, 1.5, 201.0, 1.5);
    srv.player_mut(OTHER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tick_n(2);

    d.place(&mut srv, EDITABLE_SIGN, 1);
    d.sync(&mut srv, 2);
    assert_eq!(editor_opens(&d), 0, "a sign another player is editing does not open for a second player");

    // The first player walks away: the editor clears on the next read and the second player opens it.
    srv.tp(N, 20.5, 201.0, 0.5);
    srv.tick_n(2);
    d.place(&mut srv, EDITABLE_SIGN, 1);
    d.sync(&mut srv, 2);
    assert_eq!(editor_opens(&d), 1, "once the first player is out of range the second player opens it");
}
