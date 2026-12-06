//! `ComposterBlock` (`ComposterBlock`) — the compost table, the fill
//! ladder, the level-7 READY hop and the bone-meal extraction.
//!
//! Covers:
//!   - `Compostable` (`items.json` `minecraft:compostable.layers`): every
//!     compostable item resolves to a `compostable/*` context provider;
//!     `match_block` `level=0` and `always_add_one` evaluate as in
//!     `ContextIntProviders`.
//!   - `useItemOn` → `addLayer` (`ComposterBlock`): an
//!     empty composter takes one layer outright; a filled one adds `layers`
//!     levels, clamped to 0-7 (`fillLevel < 7` gate). Level 7 consumes
//!     the use without taking the item.
//!   - `onPlace`: a level-7 write schedules the READY tick (20).
//!   - `tick`: level 7 → 8 (READY) on the scheduled tick.
//!   - `useWithoutItem` → `extractProduce`: level 8
//!     pops one bone meal and empties to level 0; a compostable item on a
//!     level-8 composter falls through to the empty-hand pass (
//!     returns `super.useItemOn`, i.e. `TRY_WITH_EMPTY_HAND`).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "ComposterBot";
/// Empty composter, used for the outright first item.
const EMPTY: BlockPos = BlockPos::new(2, 201, 2);
/// Level-1 composter, used for the rolled item (cake, `always_add_one`).
const FILLING: BlockPos = BlockPos::new(4, 201, 2);
/// Level-7 composter: use is consumed without taking, READY after 20 ticks.
const FULL_SEVEN: BlockPos = BlockPos::new(6, 201, 2);
/// Level-8 composter: empty-hand extraction.
const READY: BlockPos = BlockPos::new(8, 201, 2);
/// Level-8 composter: a compostable item in hand falls through to extraction.
const READY_HELD: BlockPos = BlockPos::new(10, 201, 2);
/// `setblock` placed at level 7 — the onPlace schedule.
const PLACED_SEVEN: BlockPos = BlockPos::new(12, 201, 2);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> mc_data::block::BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn level_at(srv: &TestServer, pos: BlockPos) -> u32 {
    state_at(srv, pos).property("level").and_then(|l| l.parse().ok()).unwrap_or(0)
}

fn count_drops(srv: &TestServer, name: &str) -> usize {
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == name))
        .count()
}

#[test]
fn compostable_component_supplies_each_items_layers() {
    use beichen_world::blocks::misc::compostable_layers;
    use mc_data::block::state_from_name_and_props;
    use mc_random::GameRng;
    // `minecraft:compostable.layers` from `items.json`: the component, not a 26.2 chance table.
    for name in [
        "minecraft:jungle_leaves",
        "minecraft:dried_kelp_block",
        "minecraft:sea_pickle",
        "minecraft:bread",
        "minecraft:cake",
    ] {
        assert!(compostable_layers(name).is_some(), "{name} carries minecraft:compostable");
    }
    // Items without the component are not compostable.
    assert!(compostable_layers("minecraft:stone").is_none());
    assert!(compostable_layers("minecraft:bone_meal").is_none());
    // `match_block` `level=0` (`ContextIntProviders`): an empty composter takes one layer.
    let empty = state_from_name_and_props("minecraft:composter", &[("level", "0")]).expect("composter");
    let mut rng = GameRng::stream(0x5eed, 1);
    for name in ["minecraft:jungle_leaves", "minecraft:dried_kelp_block", "minecraft:sea_pickle", "minecraft:bread"] {
        let layers = compostable_layers(name).expect("compostable");
        assert_eq!(mc_loot::number_get_int_for_block_state(&layers, empty, &mut rng), 1, "{name} on empty");
    }
    // `always_add_one` (`cake`): exactly one layer at every level.
    let level_three = state_from_name_and_props("minecraft:composter", &[("level", "3")]).expect("composter");
    let cake = compostable_layers("minecraft:cake").expect("cake is compostable");
    assert_eq!(mc_loot::number_get_int_for_block_state(&cake, level_three, &mut rng), 1);
}

#[test]
fn empty_composter_takes_a_compostable_item_outright() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 201 2 minecraft:composter[level=0]");
    srv.give(N, "wheat_seeds", 3);
    c.hold(&mut srv, "wheat_seeds");
    c.sync(&mut srv, 2);

    // `compostable/low` at `level=0` yields 1 (`ContextIntProviders`): the item lands.
    c.place(&mut srv, EMPTY, 1);
    c.sync(&mut srv, 2);
    assert_eq!(level_at(&srv, EMPTY), 1, "the first item always lands");
    assert_eq!(c.inv_count("wheat_seeds"), 2, "one seed consumed (`itemStack.consume(1)`)");
}

#[test]
fn filled_composter_rolls_each_item_and_consumes_it() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 4 201 2 minecraft:composter[level=1]");
    srv.give(N, "cake", 4);
    c.hold(&mut srv, "cake");
    c.sync(&mut srv, 2);

    // Cake is `always_add_one` (`ContextIntProviders`): one layer every time, so the roll is deterministic.
    c.place(&mut srv, FILLING, 1);
    c.sync(&mut srv, 2);
    assert_eq!(level_at(&srv, FILLING), 2, "one level per successful roll");
    assert_eq!(c.inv_count("cake"), 3, "the compostable item is consumed");
}

#[test]
fn level_seven_consumes_the_use_without_taking_the_item() {
    let (mut srv, mut c) = boot();
    srv.give(N, "cake", 4);
    c.hold(&mut srv, "cake");
    c.sync(&mut srv, 2);
    // The composter's READY hop fires 20 ticks after its setblock: set it up last, so the use below is dispatched well
    // inside that window however long the client's packets take to cross the socket.
    srv.cmd("setblock 6 201 2 minecraft:composter[level=7]");

    // `useItemOn`: `fillLevel < 7` is false at 7 — SUCCESS, nothing taken.
    c.place(&mut srv, FULL_SEVEN, 1);
    c.sync(&mut srv, 2);
    assert_eq!(level_at(&srv, FULL_SEVEN), 7, "level 7 does not grow from a use");
    assert_eq!(c.inv_count("cake"), 4, "the item is not consumed at level 7");

    // `tick`: the READY hop fires once the 20-tick schedule elapses
    // (the setblock schedules it; the timing of the timeline is covered by
    // `setblock_to_level_seven_schedules_the_ready_hop`).
    srv.tick_n(25);
    assert_eq!(level_at(&srv, FULL_SEVEN), 8, "READY hop to level 8");
}

#[test]
fn setblock_to_level_seven_schedules_the_ready_hop() {
    // `onPlace`: a fresh level-7 write schedules the READY tick (20)
    // without any `addItem` in between.
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 12 201 2 minecraft:composter[level=7]");
    c.sync(&mut srv, 2);
    assert_eq!(level_at(&srv, PLACED_SEVEN), 7, "placed at level 7");
    srv.tick_n(10);
    assert_eq!(level_at(&srv, PLACED_SEVEN), 7, "not ready yet");
    srv.tick_n(15);
    assert_eq!(level_at(&srv, PLACED_SEVEN), 8, "onPlace scheduled the READY hop");
}

#[test]
fn ready_composter_pops_bone_meal_and_empties() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 8 201 2 minecraft:composter[level=8]");
    c.sync(&mut srv, 2);

    // `useWithoutItem` + `extractProduce`: one bone meal and
    // `empty()` to level 0 (flag 3). Empty hand, so the pass is `TRY_WITH_EMPTY_HAND`.
    c.place(&mut srv, READY, 1);
    c.sync(&mut srv, 2);
    assert_eq!(level_at(&srv, READY), 0, "emptied to level 0");
    assert_eq!(count_drops(&srv, "minecraft:bone_meal"), 1, "one bone meal popped");
}

#[test]
fn compostable_item_on_ready_composter_falls_through_to_extraction() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 10 201 2 minecraft:composter[level=8]");
    srv.give(N, "cake", 2);
    c.hold(&mut srv, "cake");
    c.sync(&mut srv, 2);

    // `useItemOn`: `fillLevel < 8` is false, so the item is not
    // inserted and the use returns `super.useItemOn` (TRY_WITH_EMPTY_HAND).
    // The empty-hand pass extracts; the cake is neither consumed nor placed.
    c.place(&mut srv, READY_HELD, 1);
    c.sync(&mut srv, 2);
    assert_eq!(level_at(&srv, READY_HELD), 0, "extraction ran");
    assert_eq!(count_drops(&srv, "minecraft:bone_meal"), 1, "one bone meal popped");
    assert_eq!(c.inv_count("cake"), 2, "the held cake is not consumed");
}
