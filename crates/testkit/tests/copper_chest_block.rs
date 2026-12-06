//! Copper chests (`CopperChestBlock`, `WeatheringCopperChestBlock`)
//! over the `ChestBlock` pairing (`ChestBlock`) and the oxidation tick
//! (`ChangeOverTimeBlock`):
//! - pairing on placement: `ChestBlock.getStateForPlacement` and
//!   `CopperChestBlock.getLeastOxidizedChestOfConnectedBlocks`;
//!   a plain chest pairs only with a plain chest (`ChestBlock.chestCanConnectTo`);
//! - shape pairing: `ChestBlock.updateShape` and
//!   `CopperChestBlock.updateShape`;
//! - oxidation: `WeatheringCopperChestBlock.randomTick` over
//!   `ChangeOverTimeBlock.changeOverTime`; waxed chests and RIGHT halves hold,
//!   and an open chest menu holds the step;
//! - waxing (`HoneycombItem.useOn`) and scraping (the axe) through the existing
//!   item paths.
//! Not modelled: the sneak partner placement branch (`ChestBlock`,
//! `PlaceContext` has no secondary-use flag) and copper golem transport.

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::{dir, misc};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "CopperBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn chest(name: &str, facing: &str, ty: &str) -> BlockState {
    named(name).with_property("facing", facing).unwrap().with_property("type", ty).unwrap()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> String {
    state_at(srv, pos).block().name().to_string()
}

/// Drive the `BlockState.randomTick` dispatch `n` times at `pos`.
fn roll_n(srv: &mut TestServer, pos: BlockPos, n: u32) {
    let level = srv.server.overworld().id;
    for _ in 0..n {
        let state = state_at(srv, pos);
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
    }
}

/// Roll random ticks one at a time until the block name changes; returns the new name.
fn roll_until_changed(srv: &mut TestServer, pos: BlockPos, cap: u32) -> String {
    let before = name_at(srv, pos);
    for _ in 0..cap {
        roll_n(srv, pos, 1);
        let now = name_at(srv, pos);
        if now != before {
            return now;
        }
    }
    panic!("no oxidation in {cap} random ticks at {pos:?}");
}

#[test]
fn copper_halves_pair_on_placement_and_take_the_less_oxidized_stage() {
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    let new_pos = BlockPos::new(3, 201, 0);
    let partner = BlockPos::new(4, 201, 0);

    // An exposed single copper chest on the east side: the new copper chest
    // facing north becomes LEFT (`ChestBlock.getChestType`), and the
    // less oxidized half (the new unoxidized one) keeps its stage.
    set(&mut srv, partner, chest("minecraft:exposed_copper_chest", "north", "single"));
    {
        let ctx = srv.server.level_ctx(level);
        let placed = misc::chest_place(&ctx, chest("minecraft:copper_chest", "north", "single"), new_pos, dir::UP, false);
        assert_eq!(placed.property("type"), Some("left"), "the single on the east side pairs as LEFT");
        let out = misc::copper_chest_least_oxidized(&ctx, placed, new_pos);
        assert_eq!(out.block().name(), "minecraft:copper_chest", "the less oxidized stage wins");
        assert_eq!(out.property("type"), Some("left"));
        assert_eq!(out.property("facing"), Some("north"));
    }

    // The new half is the more oxidized one: it takes the partner's stage.
    set(&mut srv, partner, chest("minecraft:copper_chest", "north", "single"));
    {
        let ctx = srv.server.level_ctx(level);
        let placed = misc::chest_place(&ctx, chest("minecraft:exposed_copper_chest", "north", "single"), new_pos, dir::UP, false);
        let out = misc::copper_chest_least_oxidized(&ctx, placed, new_pos);
        assert_eq!(out.block().name(), "minecraft:copper_chest", "the partner's stage wins over an exposed half");
    }

    // Waxed and unwaxed halves unwax together (`CopperChestBlock.unwaxBlock`,
    // ): a waxed exposed half beside an unwaxed copper chest comes out unwaxed.
    {
        let ctx = srv.server.level_ctx(level);
        let placed = misc::chest_place(&ctx, chest("minecraft:waxed_exposed_copper_chest", "north", "single"), new_pos, dir::UP, false);
        let out = misc::copper_chest_least_oxidized(&ctx, placed, new_pos);
        assert_eq!(out.block().name(), "minecraft:copper_chest", "a waxed mismatch unwaxes both halves");
    }

    // A plain chest pairs with plain chests only (`ChestBlock.chestCanConnectTo`).
    {
        let ctx = srv.server.level_ctx(level);
        let alone = misc::chest_place(&ctx, chest("minecraft:chest", "north", "single"), new_pos, dir::UP, false);
        assert_eq!(alone.property("type"), Some("single"), "a copper partner is not a plain chest's partner");
    }
    set(&mut srv, partner, chest("minecraft:chest", "north", "single"));
    {
        let ctx = srv.server.level_ctx(level);
        let paired = misc::chest_place(&ctx, chest("minecraft:chest", "north", "single"), new_pos, dir::UP, false);
        assert_eq!(paired.property("type"), Some("left"), "a plain single pairs with a plain single");
    }
}

#[test]
fn copper_halves_update_their_pairing_with_the_neighbour() {
    // The partner side is gone: a LEFT half goes SINGLE (`ChestBlock.updateShape`).
    let left = chest("minecraft:copper_chest", "north", "left");
    let gone = misc::chest_update_shape(left.block(), left, dir::EAST, named("minecraft:air"));
    assert_eq!(gone.property("type"), Some("single"), "a lost partner side goes single");

    // A single joins a connectable single partner on its side, as the opposite half
    // (`ChestBlock.updateShape`).
    let single = chest("minecraft:copper_chest", "north", "single");
    let right_partner = chest("minecraft:copper_chest", "north", "right");
    let joined = misc::chest_update_shape(single.block(), single, dir::EAST, right_partner);
    assert_eq!(joined.property("type"), Some("left"), "a single beside a RIGHT partner becomes LEFT");

    // A copper half whose connected side holds another copper chest takes that
    // block (`CopperChestBlock.updateShape`).
    let waxed_oxidized = chest("minecraft:waxed_oxidized_copper_chest", "north", "right");
    let took = misc::chest_update_shape(left.block(), left, dir::EAST, waxed_oxidized);
    assert_eq!(took.block().name(), "minecraft:waxed_oxidized_copper_chest", "the copper half takes its partner's block");
    assert_eq!(took.property("type"), Some("left"));
    assert_eq!(took.property("facing"), Some("north"));

    // A plain pair stays a plain pair (`ChestBlock.updateShape`, `is(this)`).
    let plain_left = chest("minecraft:chest", "north", "left");
    let plain_right = chest("minecraft:chest", "north", "right");
    let kept = misc::chest_update_shape(plain_left.block(), plain_left, dir::EAST, plain_right);
    assert_eq!(kept.block().name(), "minecraft:chest", "a plain chest never takes a copper block");
    assert_eq!(kept.property("type"), Some("left"));
}

#[test]
fn unwaxed_copper_chests_oxidize_one_stage_at_a_time_and_waxed_or_right_halves_hold() {
    let (mut srv, _c) = boot();
    // Far apart (Manhattan > 4), so no neighbour changes another's step
    // (`ChangeOverTimeBlock.getNextState`).
    let lone = BlockPos::new(2, 201, 0);
    let waxed = BlockPos::new(2, 201, 8);
    let right = BlockPos::new(2, 201, 16);
    set(&mut srv, lone, chest("minecraft:copper_chest", "north", "single"));
    set(&mut srv, waxed, chest("minecraft:waxed_copper_chest", "north", "single"));
    set(&mut srv, right, chest("minecraft:copper_chest", "north", "right"));

    assert!(state_at(&srv, lone).physics().randomly_ticking, "unwaxed copper chests randomTick");
    assert!(!state_at(&srv, waxed).physics().randomly_ticking, "waxed copper chests do not");

    for want in [
        "minecraft:exposed_copper_chest",
        "minecraft:weathered_copper_chest",
        "minecraft:oxidized_copper_chest",
    ] {
        let got = roll_until_changed(&mut srv, lone, 20_000);
        assert_eq!(got, want, "one stage per successful step");
    }
    roll_n(&mut srv, lone, 2_000);
    assert_eq!(name_at(&srv, lone), "minecraft:oxidized_copper_chest", "oxidized is the last stage");

    roll_n(&mut srv, waxed, 2_000);
    assert_eq!(name_at(&srv, waxed), "minecraft:waxed_copper_chest", "waxed chests never oxidize");

    roll_n(&mut srv, right, 2_000);
    assert_eq!(name_at(&srv, right), "minecraft:copper_chest", "the RIGHT half never oxidizes");
}

#[test]
fn copper_chest_opens_a_chest_menu_and_holds_its_oxidation_while_open() {
    let (mut srv, mut c) = boot();
    // Within reach of the chest: an open menu closes on the tick once its container is out of reach
    // (`ServerPlayer.doTick` → `stillValid`), as vanilla does.
    srv.tp(N, 10.5, 201.0, 0.5);
    let pos = BlockPos::new(12, 201, 0);
    set(&mut srv, pos, chest("minecraft:copper_chest", "north", "single"));
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);
    c.set_held(&mut srv, 8);
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_some(), "the copper chest opens a chest menu");

    // `WeatheringCopperChestBlock.randomTick`: no oxidation while a viewer has it open.
    roll_n(&mut srv, pos, 3_000);
    assert_eq!(name_at(&srv, pos), "minecraft:copper_chest", "an open copper chest holds its stage");

    c.close_menu(&mut srv);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).open_menu.is_none(), "the menu closes");
    assert_eq!(roll_until_changed(&mut srv, pos, 20_000), "minecraft:exposed_copper_chest", "closed chests oxidize again");
}

/// `ServerPlayerGameMode.useItemOn` (`ServerPlayerGameMode`): sneaking suppresses the block's
/// use only while the hands hold something (`suppressUsingBlock = isSecondaryUseActive && haveSomethingInOurHands`).
/// With empty hands a sneaking player still opens the chest: `ChestBlock.useWithoutItem` (`ChestBlock`)
/// has no sneak check. Before this, `open_chest_menu` refused every sneaking player, so the menu never opened and
/// piglins were not angered by it.
#[test]
fn a_sneaking_player_with_empty_hands_opens_a_chest() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 10.5, 201.0, 0.5);
    let pos = BlockPos::new(12, 201, 0);
    set(&mut srv, pos, chest("minecraft:chest", "north", "single"));
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.player_mut(N).input_shift = true;
    c.sync(&mut srv, 2);
    c.set_held(&mut srv, 8);
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_some(), "a sneaking player with empty hands opens the chest");
}

/// `BarrelBlock.useWithoutItem` (`BarrelBlock`) has no sneak check either: a sneaking player with empty hands
/// opens the barrel. Same gate as the chest above (`open_barrel_menu` refused every sneaking player).
#[test]
fn a_sneaking_player_with_empty_hands_opens_a_barrel() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 10.5, 201.0, 0.5);
    let pos = BlockPos::new(12, 201, 0);
    srv.cmd("setblock 12 201 0 minecraft:barrel");
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.player_mut(N).input_shift = true;
    c.sync(&mut srv, 2);
    c.set_held(&mut srv, 8);
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_some(), "a sneaking player with empty hands opens the barrel");
}

#[test]
fn honeycomb_waxes_a_copper_chest_and_an_axe_scrapes_one_stage() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(14, 201, 0);
    set(&mut srv, pos, chest("minecraft:copper_chest", "north", "single"));
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "honeycomb", 2);
    srv.give(N, "iron_axe", 1);
    c.sync(&mut srv, 2);

    // A plain click on a chest opens its menu; sneaking with a held item suppresses
    // it (`ServerPlayerGameMode.useItemOn`, `suppressUsingBlock`), so the item gets the click.
    srv.player_mut(N).input_shift = true;
    c.hold(&mut srv, "honeycomb");
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, pos), "minecraft:waxed_copper_chest", "honeycomb waxes the copper chest");
    assert_eq!(srv.count_item(N, "honeycomb"), 1, "one honeycomb consumed");

    set(&mut srv, pos, chest("minecraft:oxidized_copper_chest", "north", "single"));
    c.hold(&mut srv, "iron_axe");
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, pos), "minecraft:weathered_copper_chest", "the axe scrapes one stage");
}
