//! Adventure mode (`GameType.isBlockPlacingRestricted`, `Player.mayUseItemAt`,
//! `ItemStack.useOn`, `Player.blockActionRestricted`): without `mayBuild` a player places
//! and breaks only what the held item's `can_place_on` / `can_break` allows. Neither component
//! is on these stacks, so an adventure player may do neither. Survival is the baseline.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "AdventureModeBot";

fn boot(gamemode: i32) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = gamemode;
    let eid = srv.eid(N);
    srv.server.players.players.get_mut(&eid).expect("player").gamemode = gamemode;
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

#[test]
fn survival_places_and_breaks_the_way_the_baseline_expects() {
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL);
    let target = BlockPos::new(2, 201, 0);
    srv.server.overworld_mut().world.set_block(target, named("minecraft:stone"));

    c.dig(&mut srv, target, 1);
    assert_eq!(state_at(&srv, target).block().name(), "minecraft:air", "survival breaks stone");
}

#[test]
fn adventure_cannot_break_a_block_without_a_can_break_match() {
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_ADVENTURE);
    let target = BlockPos::new(2, 201, 0);
    srv.server.overworld_mut().world.set_block(target, named("minecraft:stone"));

    c.dig(&mut srv, target, 1);
    assert_eq!(
        state_at(&srv, target).block().name(),
        "minecraft:stone",
        "adventure without can_break leaves the block alone (blockActionRestricted)"
    );
}

#[test]
fn adventure_cannot_place_a_block_without_a_can_place_on_match() {
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_ADVENTURE);
    let ground = BlockPos::new(2, 201, 0);
    let above = BlockPos::new(2, 202, 0);
    srv.server.overworld_mut().world.set_block(ground, named("minecraft:stone"));
    srv.give(N, "stone", 1);

    c.place(&mut srv, ground, 1);
    c.sync(&mut srv, 2);
    assert_eq!(
        state_at(&srv, above).block().name(),
        "minecraft:air",
        "ItemStack.useOn PASSes without mayBuild and no can_place_on (ItemStack)"
    );
}

#[test]
fn survival_places_a_block_on_the_clicked_face() {
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL);
    let ground = BlockPos::new(2, 201, 0);
    let above = BlockPos::new(2, 202, 0);
    srv.server.overworld_mut().world.set_block(ground, named("minecraft:stone"));
    srv.give(N, "stone", 1);

    c.place(&mut srv, ground, 1);
    c.sync(&mut srv, 2);
    assert_eq!(state_at(&srv, above).block().name(), "minecraft:stone", "survival places on the clicked face");
}

/// A restricted start is refused before the attack and the crack progress: `ServerPlayerGameMode.handleBlockBreakAction`
/// returns after `blockActionRestricted`, before `blockState.attack`. The client gets no
/// destruction stage, and the block stays.
#[test]
fn adventure_start_on_a_restricted_block_sends_no_crack_stage() {
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_ADVENTURE);
    let target = BlockPos::new(2, 201, 0);
    srv.server.overworld_mut().world.set_block(target, named("minecraft:stone"));

    c.start_dig(&mut srv, target, 1);
    c.sync(&mut srv, 3);
    assert_eq!(c.destroy_stage(target), None, "no crack stage for a restricted start");
    assert_eq!(state_at(&srv, target).block().name(), "minecraft:stone", "the block stays");
}
