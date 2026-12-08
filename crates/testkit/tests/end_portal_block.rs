//! `EndPortalBlock` (`EndPortalBlock`) through the real server path:
//! - `SHAPE = Block.column(16, 6, 12)`: the portal cell is the
//!   6/16..12/16 slab that `portal_overlap` tests (`dimension/portal.rs`).
//! - `entityInside`: a player who can use the portal, outside The
//!   End, is set inside the portal; the travel is the portal process
//!   (`dimension/portal.rs` `portal_tick`), and the destination is
//!   `getPortalDestination` (`end_destination`).
//! - `getCloneItemStack` = `ItemStack.EMPTY`: a middle click picks
//!   nothing (the portal has no item form).

use beichen_server::gameplay::inventory;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "EndPortalBot";
const END: LevelId = LevelId(2);

fn player<'a>(s: &'a beichen_server::Server, name: &str) -> &'a beichen_player::Player {
    s.players.players
        .values()
        .find(|p| p.identity.name == name)
        .expect("player present")
}

#[test]
fn walking_into_the_end_portal_travels_to_the_end() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    assert_eq!(srv.server.worlds.levels.len(), 3, "vanilla loads 3 dimensions");
    assert_eq!(srv.server.level(END).dimension, mc_protocol::Identifier::new("minecraft", "the_end"));
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    c.sync(&mut srv, 4);

    // The portal cell sits on the platform (feet at y = 201, the slab at
    // 201 + 6/16..12/16). Standing in the cell's column arms the process.
    srv.cmd("setblock 2 201 0 minecraft:end_portal");
    srv.tick_n(2);
    assert_eq!(srv.server.overworld().world.block_state(BlockPos::new(2, 201, 0)).block().name(), "minecraft:end_portal");
    srv.tp(N, 2.5, 201.0, 0.5);
    c.until_server(&mut srv, "arrive in the end", 800, |s| player(s, N).level == END);
    assert_eq!(srv.player(N).level, END, "the end portal carries the player into The End");
}

#[test]
fn entering_the_end_plays_the_portal_travel_sound_to_the_traveller() {
    // `TeleportTransition.PLAY_PORTAL_SOUND` (`TeleportTransition`) is the post-transition of the
    // overworld end portal (`EndPortalBlock`): the traveller alone gets `SOUND_PORTAL_TRAVEL` (1032),
    // `LevelEvent`, at `BlockPos.ZERO` with data 0 and no global flag. Without the fix no 1032 is sent.
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    c.sync(&mut srv, 4);
    srv.cmd("setblock 2 201 0 minecraft:end_portal");
    srv.tick_n(2);
    srv.tp(N, 2.5, 201.0, 0.5);
    c.until_server(&mut srv, "arrive in the end", 800, |s| player(s, N).level == END);
    c.sync(&mut srv, 2);
    let travel: Vec<wp::LevelEvent> = c
        .all::<wp::LevelEvent>()
        .into_iter()
        .filter(|e| e.event_type == 1032)
        .collect();
    assert_eq!(
        travel,
        vec![wp::LevelEvent { event_type: 1032, pos: BlockPos::new(0, 0, 0), data: 0, global_event: false }],
        "one SOUND_PORTAL_TRAVEL for the traveller"
    );
}

#[test]
fn a_player_inside_a_portal_keeps_the_cooldown_at_its_delay_after_a_tick() {
    // `Entity.handlePortal` decrements the portal cooldown (`processPortalCooldown`, `Entity`) at the
    // top of `baseTick` (`Entity`); the in-portal refresh (`setAsInsidePortal` → `setPortalCooldown`,
    // `Entity`) runs later, from `move` → `checkInsideBlocks`. A player standing in a portal
    // therefore ends the tick at the delay (10, `Player`), which is what the respawn of the next
    // cross-dimension teleport carries (`ServerPlayer.createCommonSpawnInfo`, `ServerPlayer`).
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    c.sync(&mut srv, 4);
    srv.cmd("setblock 2 201 0 minecraft:end_portal");
    srv.tick_n(2);
    // Keep the cooldown armed while the player stands in the cell, so no trip starts (a trip would
    // move the player to The End before the assertion).
    srv.player_mut(N).portal_cooldown = 10;
    srv.tp(N, 2.5, 201.0, 0.5);
    srv.tick_n(1);
    srv.player_mut(N).portal_cooldown = 10;
    srv.tick_n(1);
    assert_eq!(srv.player(N).portal_cooldown, 10, "the in-portal refresh lands after the decrement");
    assert_eq!(player(&srv.server, N).level, LevelId::OVERWORLD, "a player on cooldown does not travel");
    drop(c);
}

#[test]
fn end_portal_has_no_item_form_for_pick_block() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode creative {N}"));
    c.sync(&mut srv, 4);
    let portal = BlockPos::new(4, 201, 0);
    srv.cmd("setblock 4 201 0 minecraft:end_portal");
    srv.tick_n(2);
    let eid = srv.eid(N);
    let held_before = srv.server.players.players.get(&eid).and_then(|p| p.inventory.main_hand().0.clone());
    inventory::handle_pick_item_block(&mut srv.server, eid, portal, false);
    let held_after = srv.server.players.players.get(&eid).and_then(|p| p.inventory.main_hand().0.clone());
    assert_eq!(held_before, held_after, "ItemStack.EMPTY: the middle click hands out nothing");
}

/// `EnderEyeItem.useOn` (`EnderEyeItem`) into an empty frame: the frame takes the eye
/// (`EndPortalFrameBlock.HAS_EYE` is `BlockStateProperties.EYE`, named `eye`,
/// `EndPortalFrameBlock`) and the eye is consumed. Oracle: packet_diff `end-portal-frame-eye`
/// sends the frame as `end_portal_frame{facing=north,eye=true}` (vanilla 26.3).
#[test]
fn an_eye_of_ender_fills_an_empty_end_portal_frame() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let pos = BlockPos::new(5, 201, 0);
    srv.cmd("setblock 5 201 0 minecraft:end_portal_frame[facing=north,eye=false]");
    srv.give(N, "ender_eye", 1);
    let stack = srv
        .player(N)
        .inventory
        .slots
        .iter()
        .filter_map(|s| match &s.0 {
            Some(stack) => Some(stack.clone()),
            None => None,
        })
        .find(|s| s.item.name() == "minecraft:ender_eye")
        .expect("ender eye held");
    let eid = srv.eid(N);
    let hit = mc_protocol::BlockHitResult {
        pos,
        direction: 1,
        cursor: mc_data::math::Vec3 { x: 0.5, y: 1.0, z: 0.5 },
        inside: false,
        world_border_hit: false,
    };
    let _ = beichen_server::gameplay::items::use_on(&mut srv.server, eid, 0, hit, &stack);
    let state = srv.server.overworld().world.block_state(pos);
    assert_eq!(beichen_world::blocks::prop(state, "eye"), Some("true"), "the frame takes the eye");
    assert_eq!(srv.count_item(N, "ender_eye"), 0, "the eye is consumed");
}
