//! `FlowerPotBlock` (`FlowerPotBlock`) over the 38 pottable blocks and
//! the empty pot:
//! - `useItemOn`: a pottable item fills an empty pot (flag 3, one
//!   item consumed); a full pot CONSUMEs the click untouched; any other item is
//!   `TRY_WITH_EMPTY_HAND`, which falls through to `useWithoutItem` in the main
//!   hand only (`ServerPlayerGameMode`).
//! - `useWithoutItem`: the plant goes to the player (`addItem`, else
//!   dropped) and the pot resets to `Blocks.FLOWER_POT`; the empty pot CONSUMEs.
//! - `getCloneItemStack`: middle-click picks the plant.
//! - No `canSurvive` (`BlockBehaviour`): a pot never pops when its
//!   support goes away, so it classifies `Kind::Plain`, not `BelowSturdy`.
//! - Loot (`crates/loot/assets/blocks/potted_dandelion.json`): breaking it drops
//!   the pot and the plant.
//! - `randomTick` for the potted eyeblossoms: follows
//!   `EYEBLOSSOM_OPEN` (`data/minecraft/timeline/day.json:78-88`, open on ticks
//!   12600..=23400).

use beichen_server::gameplay::inventory;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::{misc, Kind};
use mc_data::block::Block;
use mc_data::math::BlockPos;

const N: &str = "PotBot";

/// The pot sits 4.5 blocks from the player: inside break reach, outside the
/// 1-block item pickup radius, so the dropped loot stays on the ground.
const POT: BlockPos = BlockPos { x: 5, y: 201, z: 0 };

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn named(name: &str) -> mc_data::block::BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn name_at(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).block().name().to_string()
}

/// How many `name` item entities are on the ground (carrot_block.rs pattern).
fn count_drops(srv: &TestServer, name: &str) -> usize {
    use beichen_player::entity::store::EntData;
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == name))
        .count()
}

/// Drive the `BlockState.randomTick` dispatch once at `pos`.
fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = srv.server.overworld().world.block_state(pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

#[test]
fn pot_fill_unpot_pick_and_break_per_vanilla() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.server.overworld_mut().world.set_block(POT, named("minecraft:flower_pot"));
    srv.give(N, "dandelion", 4);
    srv.give(N, "stone", 1);
    c.sync(&mut srv, 2);

    // useItemOn fill: an empty pot takes a pottable item, one consumed.
    c.hold(&mut srv, "dandelion");
    let dandelions = srv.count_item(N, "dandelion");
    c.place(&mut srv, POT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, POT), "minecraft:potted_dandelion", "a pottable item fills the empty pot");
    assert_eq!(srv.count_item(N, "dandelion"), dandelions - 1, "one plant consumed");

    // Full pot: CONSUME — nothing consumed, the click places nothing.
    c.place(&mut srv, POT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, POT), "minecraft:potted_dandelion", "a full pot keeps its plant");
    assert_eq!(srv.count_item(N, "dandelion"), dandelions - 1, "a full pot consumes the click untouched");

    // Non-pottable item: TRY_WITH_EMPTY_HAND falls through to
    // `useWithoutItem` in the main hand (`ServerPlayerGameMode`):
    // the plant goes back to the player, the pot resets, the stone stays.
    c.hold(&mut srv, "stone");
    c.place(&mut srv, POT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, POT), "minecraft:flower_pot", "the empty-hand pass unpots");
    assert_eq!(srv.count_item(N, "dandelion"), dandelions, "the plant returns to the player");
    assert_eq!(srv.count_item(N, "stone"), 1, "TRY_WITH_EMPTY_HAND does not consume the held item");

    // Empty pot, empty hand: CONSUME with no effect.
    c.set_held(&mut srv, 8);
    c.place(&mut srv, POT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, POT), "minecraft:flower_pot", "an empty pot with an empty hand is inert");
    assert_eq!(srv.count_item(N, "dandelion"), dandelions, "nothing handed out");

    // Refill, then middle-click picks the plant (`getCloneItemStack`).
    c.hold(&mut srv, "dandelion");
    c.place(&mut srv, POT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, POT), "minecraft:potted_dandelion", "refill");
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    // `pickItem` selects a matching stack already in the inventory into the hand
    // (`inventory.rs` `pick_item_stack`), it does not duplicate it.
    inventory::handle_pick_item_block(&mut srv.server, eid, POT, false);
    c.sync(&mut srv, 2);
    let held = srv
        .server
        .players.players
        .get(&eid)
        .and_then(|p| p.inventory.main_hand().0.as_ref().map(|s| s.item.name().to_string()));
    assert_eq!(held.as_deref(), Some("minecraft:dandelion"), "pick block selects the potted dandelion");
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;

    // Break (`potted_dandelion.json`): the pot and the plant both drop.
    let pots0 = count_drops(&srv, "minecraft:flower_pot");
    let plants0 = count_drops(&srv, "minecraft:dandelion");
    c.dig(&mut srv, POT, 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, POT), "minecraft:air", "the broken pot is gone");
    assert_eq!(count_drops(&srv, "minecraft:flower_pot") - pots0, 1, "one flower pot drops");
    assert_eq!(count_drops(&srv, "minecraft:dandelion") - plants0, 1, "the plant drops");

    // Empty pot pick (`getCloneItemStack` → `Block.getCloneItemStack`, the pot item).
    srv.server.overworld_mut().world.set_block(POT, named("minecraft:flower_pot"));
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    let pots_held = srv.count_item(N, "flower_pot");
    inventory::handle_pick_item_block(&mut srv.server, eid, POT, false);
    c.sync(&mut srv, 2);
    assert!(srv.count_item(N, "flower_pot") > pots_held, "pick block on an empty pot gives the pot");
}

#[test]
fn pot_floats_without_support_per_vanilla() {
    let (mut srv, _c) = boot();
    // Mid-air pot: `FlowerPotBlock` declares no canSurvive, so losing the
    // block below never pops it (`BlockBehaviour.canSurvive` defaults true,
    // `BlockBehaviour`).
    let pot = BlockPos::new(6, 205, 0);
    srv.cmd("setblock 6 204 0 minecraft:stone");
    srv.cmd("setblock 6 205 0 minecraft:potted_dandelion");
    srv.tick_n(2);
    srv.cmd("setblock 6 204 0 minecraft:air");
    srv.tick_n(4);
    assert_eq!(name_at(&srv, pot), "minecraft:potted_dandelion", "a pot floats over air");

    // The dispatch kind is `Plain`: the `BelowSturdy` arm pops on a non-sturdy floor.
    for n in ["minecraft:flower_pot", "minecraft:potted_dandelion", "minecraft:potted_open_eyeblossom"] {
        let k = srv.server.core.behaviors.kind(Block::from_name(n).expect(n));
        assert_eq!(k, Kind::Plain, "{n} must classify Plain (got {k:?})");
    }
}

#[test]
fn potted_eyeblossom_follows_the_day_timeline() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 0);
    srv.server.overworld_mut().world.set_block(pos, named("minecraft:potted_closed_eyeblossom"));
    assert!(
        srv.server.overworld().world.block_state(pos).physics().randomly_ticking,
        "potted eyeblossoms randomTick (FlowerPotBlock)"
    );

    // `day.json:78-88`: true at 12600, false at 23401.
    assert!(!misc::eyeblossom_open_at(12_599));
    assert!(misc::eyeblossom_open_at(12_600));
    assert!(misc::eyeblossom_open_at(23_400));
    assert!(!misc::eyeblossom_open_at(23_401));
    assert!(misc::eyeblossom_open_at(12_600 + 24_000), "the track repeats each day");

    // Night: the closed potted eyeblossom opens on its random tick.
    srv.server.overworld_mut().world.level_dat.time_of_day = 13_000;
    random_tick(&mut srv, pos);
    assert_eq!(name_at(&srv, pos), "minecraft:potted_open_eyeblossom", "night opens it");

    // Day: the open one closes again.
    srv.server.overworld_mut().world.level_dat.time_of_day = 1_000;
    random_tick(&mut srv, pos);
    assert_eq!(name_at(&srv, pos), "minecraft:potted_closed_eyeblossom", "day closes it");

    // Agreeing clock: the flower is left alone.
    random_tick(&mut srv, pos);
    assert_eq!(name_at(&srv, pos), "minecraft:potted_closed_eyeblossom", "no flip while the clock agrees");
}

/// `FlowerPotBlock.randomTick` (`FlowerPotBlock`) swaps a potted eyeblossom through `newType
/// .spawnTransformParticle` (`EyeblossomBlock`): four `nextDouble`s after the swap, before the sound.
#[test]
fn potted_eyeblossom_swap_draws_the_transform_particle() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, "PotDrawBot");
    srv.tp("PotDrawBot", 0.5, 201.0, 0.5);
    let pos = BlockPos::new(2, 201, 0);
    srv.cmd("setblock 2 201 0 minecraft:potted_open_eyeblossom");
    srv.server.overworld_mut().world.level_dat.time_of_day = 1_000;
    srv.server.overworld_mut().world_ticks.random = mc_random::LegacyRandomSource::new(7);
    let mut expected = mc_random::LegacyRandomSource::new(7);
    for _ in 0..4 {
        expected.next_double();
    }
    random_tick(&mut srv, pos);
    assert_eq!(name_at(&srv, pos), "minecraft:potted_closed_eyeblossom");
    let got = srv.server.overworld_mut().world_ticks.random.next_int_bound(1 << 20);
    assert_eq!(got, expected.next_int_bound(1 << 20));
}
