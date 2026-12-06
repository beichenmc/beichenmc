//! `SignBlock.useWithoutItem` (`SignBlock`) with
//! `SignBlockEntity.executeClickCommandsIfPresent` (`SignBlockEntity`):
//! `run_command` click events run as the clicking player only when
//! `allow_op_features` is set, the rest of the face's interaction still follows.

use beichen_server::gameplay::blocks;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::TextContent;
use mc_protocol::BlockHitResult;

const N: &str = "SignClickBot";
const SIGN: BlockPos = BlockPos { x: 2, y: 201, z: 0 };
const TARGET: BlockPos = BlockPos { x: 5, y: 201, z: 5 };
const OVERLAY_KEY: &str = "sign.click_actions_disabled";

fn boot(op_level: u8) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(N);
    srv.server.players.players.get_mut(&eid).unwrap().op_level = op_level;
    (srv, c)
}

/// An oak sign whose front face carries one `run_command` click event
/// (`setblock 5 201 5 minecraft:stone`), with the given flags.
fn place_click_sign(srv: &mut TestServer, allow_op: u8, waxed: u8) {
    srv.cmd("setblock 2 201 0 minecraft:oak_sign");
    srv.tick_n(2);
    let nbt = format!(
        "{{id:\"minecraft:oak_sign\",x:2,y:201,z:0,is_waxed:{waxed}b,allow_op_features:{allow_op}b,\
         front_text:{{messages:[{{text:\"Go\",click_event:{{action:\"run_command\",\
         command:\"/setblock 5 201 5 minecraft:stone\"}}}},\"\",\"\",\"\"],color:\"black\",has_glowing_text:0b}},\
         back_text:{{messages:[\"\",\"\",\"\",\"\"],color:\"black\",has_glowing_text:0b}}}}"
    );
    let be = mc_nbt::snbt::parse_compound(&nbt).expect("sign nbt");
    srv.server
        .level_mut(LevelId::OVERWORLD)
        .world
        .set_block_entity(SIGN, be);
}

/// A plain-text oak sign: no click events, so the editor path is reached.
fn place_plain_sign(srv: &mut TestServer) {
    srv.cmd("setblock 2 201 0 minecraft:oak_sign");
    srv.tick_n(2);
}

fn click(srv: &mut TestServer) {
    let eid = srv.eid(N);
    blocks::handle_use_item_on(
        &mut srv.server,
        eid,
        BlockHitResult {
            pos: SIGN,
            direction: 1,
            cursor: Vec3::new(0.5, 0.5, 0.5),
            inside: false,
            world_border_hit: false,
        },
        0,
        0,
    );
}

fn name_at(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).block().name().to_string()
}

fn editor_opens(c: &FakeClient) -> usize {
    c.packets().iter().filter(|(id, _)| *id == wp::OpenSignEditor::ID).count()
}

/// Translatable overlay keys (`SetActionBarText`) the client has received.
fn overlay_keys(c: &FakeClient) -> Vec<String> {
    c.all::<up::SetActionBarText>()
        .into_iter()
        .filter_map(|p| match p.text.content {
            TextContent::Translatable { key, .. } => Some(key),
            _ => None,
        })
        .collect()
}

#[test]
fn run_command_is_skipped_without_allow_op_features_and_the_overlay_says_so() {
    let (mut srv, mut c) = boot(4);
    place_click_sign(&mut srv, 0, 0);
    let editors = editor_opens(&c);
    click(&mut srv);
    c.barrier(&mut srv);
    assert_eq!(name_at(&srv, TARGET), "minecraft:air", "the disallowed command never runs");
    assert!(overlay_keys(&c).iter().any(|k| k == OVERLAY_KEY), "overlay carries sign.click_actions_disabled");
    assert_eq!(editor_opens(&c), editors, "an executed click action does not open the editor");
}

#[test]
fn run_command_runs_as_the_clicking_player_when_allow_op_features_is_set() {
    let (mut srv, mut c) = boot(2);
    place_click_sign(&mut srv, 1, 0);
    click(&mut srv);
    c.barrier(&mut srv);
    assert_eq!(name_at(&srv, TARGET), "minecraft:stone", "the command runs with the player's op level");
    assert!(!overlay_keys(&c).iter().any(|k| k == OVERLAY_KEY), "no disabled overlay when allowed");
}

#[test]
fn run_command_is_refused_by_the_player_permission_level() {
    let (mut srv, mut c) = boot(0);
    place_click_sign(&mut srv, 1, 0);
    click(&mut srv);
    c.barrier(&mut srv);
    assert_eq!(name_at(&srv, TARGET), "minecraft:air", "an op-0 player cannot run /setblock");
}

#[test]
fn waxed_sign_still_runs_its_click_command_before_the_waxed_failure() {
    // `SignBlock` runs the click commands before the waxed check.
    let (mut srv, mut c) = boot(2);
    place_click_sign(&mut srv, 1, 1);
    let editors = editor_opens(&c);
    click(&mut srv);
    c.barrier(&mut srv);
    assert_eq!(name_at(&srv, TARGET), "minecraft:stone", "the click command runs on a waxed sign");
    assert_eq!(editor_opens(&c), editors, "a waxed sign never opens the editor");
}

#[test]
fn plain_text_sign_without_click_actions_opens_the_editor() {
    let (mut srv, mut c) = boot(2);
    place_plain_sign(&mut srv);
    let editors = editor_opens(&c);
    click(&mut srv);
    c.barrier(&mut srv);
    assert_eq!(editor_opens(&c), editors + 1, "an editable sign opens the editor once");
    assert!(overlay_keys(&c).is_empty(), "no click action means no overlay");
}
