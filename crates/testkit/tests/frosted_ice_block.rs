//! `FrostedIceBlock` (`FrostedIceBlock`) over `IceBlock`
//! (`IceBlock`): `onPlace` arms the delay-`60..=120` melt tick,
//! `tick` walks the `AGE_3` ladder (`slightlyMelt`, one age per
//! tick, melting into water at max age via `IceBlock.melt`), and
//! `neighborChanged` melts the cell at once when fewer than two of its
//! six neighbours are still frosted ice (`fewerNeigboursThan`).
//!
//! Frost walker's `LOCATION_CHANGED` `ReplaceDisk`
//! (`Enchantments`) is what *produces* frosted ice in vanilla;
//! the port has no location-changed enchantment hook yet, so this file covers
//! the block the enchantment writes rather than the enchantment itself.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

const N: &str = "FrostBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    // Frosted ice never random-ticks (`blocks.json` `random_tick = false`);
    // the ladder is scheduled-tick only. The gamerule keeps stray grass
    // spread out of the assertions.
    srv.cmd("gamerule random_tick_speed 0");
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

/// A default `BlockState` for `name` — the raw-write setup path.
fn state(name: &str) -> BlockState {
    mc_data::block::Block::from_name(name)
        .map(|b| b.default_state())
        .unwrap_or_else(|| panic!("block {name}"))
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &'static str {
    state_at(srv, pos).block().name()
}

/// The `AGE_3` value, or `None` when the cell is no longer frosted ice.
fn age_at(srv: &TestServer, pos: BlockPos) -> Option<i32> {
    let st = state_at(srv, pos);
    if st.block().name() != "minecraft:frosted_ice" {
        return None;
    }
    st.property("age").and_then(|a| a.parse().ok())
}

/// Tick one at a time until `f` holds, bounded — the age steps land on
/// independently rescheduled delays (`20..=40` each), so the bound is the
/// only thing that keeps a stuck cell from hanging the test.
fn tick_until(srv: &mut TestServer, label: &str, max_ticks: u32, f: impl Fn(&TestServer) -> bool) {
    for _ in 0..max_ticks {
        if f(srv) {
            return;
        }
        srv.tick_n(1);
    }
    panic!("tick_until({label}) did not hold within {max_ticks} ticks");
}

#[test]
fn lone_frosted_ice_ages_one_step_per_tick_then_melts_into_water() {
    let (mut srv, mut c) = boot();
    let at = BlockPos::new(2, 201, 0);
    srv.cmd("setblock 2 200 0 minecraft:stone");
    // The command write runs `on_state_replaced`, so `onPlace` arms the
    // delay-`60..=120` tick exactly as a frost-walker placement would.
    srv.cmd("setblock 2 201 0 minecraft:frosted_ice");
    c.sync(&mut srv, 2);
    assert_eq!(age_at(&srv, at), Some(0), "starts at AGE 0");

    // `tick` ages by exactly one step per scheduled tick, and every
    // step re-arms `20..=40`, so the ladder is 0 -> 1 -> 2 -> 3.
    let mut seen = vec![0];
    for want in 1..=3 {
        tick_until(&mut srv, &format!("age {want}"), 200, |s| age_at(s, at) == Some(want));
        seen.push(want);
    }
    assert_eq!(seen, vec![0, 1, 2, 3], "the AGE ladder is one step at a time");

    // At `MAX_AGE` the next scheduled tick melts it: `slightlyMelt`
    // falls through to `IceBlock.melt`, which in a non-`water_evaporates`
    // dimension writes `meltsInto()` = water (`IceBlock`).
    tick_until(&mut srv, "melt to water", 200, |s| name_at(s, at) == "minecraft:water");
    assert_eq!(name_at(&srv, at), "minecraft:water", "max-age melt becomes water");
}

#[test]
fn frosted_ice_keeps_its_frosted_neighbours_through_a_neighbour_change() {
    let (mut srv, mut c) = boot();
    // `neighborChanged` only melts a cell whose frosted-neighbour count
    // is below 2, so a packed cell keeps standing when a non-frosted block
    // arrives beside it.
    //
    // The slab is laid with raw writes (`World::set_block`, the same no-
    // physics write the plugin host uses): building it cell-by-cell through
    // `/setblock` would pulse each early cell while it still had fewer than
    // two frosted neighbours, and vanilla would melt it right there — which
    // is this rule firing during construction, not a defect.
    let at = BlockPos::new(10, 201, 0);
    for dx in -1i32..=1 {
        for dz in -1i32..=1 {
            srv.server.overworld_mut().world.set_block(
                BlockPos::new(at.x + dx, at.y, at.z + dz),
                state("minecraft:frosted_ice"),
            );
        }
    }
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, at), "minecraft:frosted_ice", "packed centre placed");

    // Four frosted neighbours: `fewerNeigboursThan(pos, 2)` is false, so the
    // pulse from the arriving stone melts nothing.
    srv.cmd("setblock 11 201 0 minecraft:stone");
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, at), "minecraft:frosted_ice", "four frosted neighbours survive the pulse");
}

#[test]
fn a_neighbour_change_melts_a_cell_with_fewer_than_two_frosted_neighbours() {
    let (mut srv, mut c) = boot();
    // `FrostedIceBlock.neighborChanged` (`FrostedIceBlock`) acts only when the
    // notifying block is frosted ice (`block.defaultBlockState().is(this)`). The
    // notifying block is the OLD block of a `Level.setBlock(.., 3)` write (`Level`),
    // so the trigger is a frosted-ice cell being removed or melting. A plain `/setblock`
    // does not carry that source: it notifies with the NEW block (`SetBlockCommand`
    // → `ServerLevel.updateNeighboursOnBlockSet`, `ServerLevel`). `/setblock ... destroy`
    // runs `Level.destroyBlock`, whose `setBlock(pos, fluid, 3)` (`Level`) does.
    //
    // Row at y=201: cells 5, 6, 7 are frosted ice, laid with raw writes (no pulse). Cell 6
    // has two frosted neighbours; cells 5 and 7 have one each.
    for x in 5..=7 {
        srv.server
            .overworld_mut()
            .world
            .set_block(BlockPos::new(x, 201, 0), state("minecraft:frosted_ice"));
    }
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, BlockPos::new(6, 201, 0)), "minecraft:frosted_ice", "row placed");

    // Negative: a stone placed beside cell 7 notifies it with the stone as the source block
    // (`updateNeighboursOnBlockSet`), so the frosted-ice branch is skipped and cell 7 stands.
    srv.cmd("setblock 8 201 0 minecraft:stone");
    c.sync(&mut srv, 2);
    assert_eq!(
        name_at(&srv, BlockPos::new(7, 201, 0)),
        "minecraft:frosted_ice",
        "a stone placed beside does not melt frosted ice"
    );

    // Positive: destroying cell 5 notifies cell 6 with frosted ice as the source. Cell 6 is
    // left with one frosted neighbour (7), so it melts. Its melt (`IceBlock.melt`,
    // `IceBlock`) notifies cell 7 with frosted ice as the source; cell 7 now has
    // no frosted neighbour (6 is water, 8 is stone), so it melts too.
    srv.cmd("setblock 5 201 0 minecraft:air destroy");
    c.sync(&mut srv, 2);
    assert_eq!(
        name_at(&srv, BlockPos::new(6, 201, 0)),
        "minecraft:water",
        "destroying a frosted neighbour melts the cell left with one"
    );
    assert_eq!(
        name_at(&srv, BlockPos::new(7, 201, 0)),
        "minecraft:water",
        "the melt cascades to the cell left with none"
    );

    // Threshold: cell 13 has three frosted neighbours (12,201,0; 14,201,0; 13,201,1). Destroying
    // 12 leaves two, which is not fewer than two, so cell 13 keeps standing.
    for (x, z) in [(12, 0), (13, 0), (14, 0), (13, 1)] {
        srv.server
            .overworld_mut()
            .world
            .set_block(BlockPos::new(x, 201, z), state("minecraft:frosted_ice"));
    }
    c.sync(&mut srv, 2);
    srv.cmd("setblock 12 201 0 minecraft:air destroy");
    c.sync(&mut srv, 2);
    assert_eq!(
        name_at(&srv, BlockPos::new(13, 201, 0)),
        "minecraft:frosted_ice",
        "two frosted neighbours keep it through the removal"
    );
}

#[test]
fn frosted_ice_has_no_pick_block_item() {
    // `FrostedIceBlock.getCloneItemStack` (`FrostedIceBlock`)
    // returns `ItemStack.EMPTY` — the block has no item form, so pick-block
    // hands nothing over (the default arm of the picker finds no
    // `minecraft:frosted_ice` item).
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    // Inside the pick reach (`block_interaction_range` 4.5 + the 1.0 gate
    // buffer): the pick is answered here, it is the picker that yields nothing.
    srv.cmd("setblock 2 200 0 minecraft:stone");
    srv.cmd("setblock 2 201 0 minecraft:frosted_ice");
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    let before = srv.count_item(N, "frosted_ice");
    beichen_server::gameplay::inventory::handle_pick_item_block(&mut srv.server, eid, BlockPos::new(2, 201, 0), false);
    srv.tick_n(2);
    assert_eq!(srv.count_item(N, "frosted_ice"), before, "pick-block yields nothing");
}
