//! Player use and break paths of the redstone components that had no server dispatch before: the lever's
//! click (`LeverBlock.useWithoutItem`, `LeverBlock`), the redstone wire's dot/cross toggle
//! (`RedstoneWireBlock.useWithoutItem`, `RedstoneWireBlock`), the redstone ore's light on click and
//! its random-tick unlight (`RedStoneOreBlock`), the ore's experience on break
//! (`RedStoneOreBlock.spawnAfterBreak`, silk touch removes it through `EnchantmentHelper.processBlockExperience`),
//! and the removal pulses of a powered button (`ButtonBlock.affectNeighborsAfterRemoval`, `ButtonBlock`)
//! and the tripwire hook's support check (`TripWireHookBlock.canSurvive`, `TripWireHookBlock`).
//!
//! Clicks go through the client's `UseItemOn` packet and digs through `START_DESTROY_BLOCK`, so the production
//! dispatch runs. Layout: the platform floor is stone at y=200, so a floor block sits in cell `(x, 201, z)`.

use beichen_world::blocks::set;
use beichen_server::Server;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "RedUse";
const SURVIVAL: i32 = beichen_player::GAMEMODE_SURVIVAL;

fn boot(gamemode: i32) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = gamemode;
    (srv, c)
}

fn state(name: &str) -> BlockState {
    Block::from_name(name)
        .map(|b| b.default_state())
        .unwrap_or_else(|| panic!("block {name}"))
}

/// A raw write with no neighbour update (the flag-2 write used by the other pulse tests).
fn silent_set(srv: &mut TestServer, pos: BlockPos, st: BlockState) {
    assert!(srv.server.overworld_mut().world.set_block(pos, st), "write at {pos:?}");
}

/// `state.getValue(key) == value` for the block at `pos`.
fn is(server: &Server, pos: BlockPos, key: &str, value: &str) -> bool {
    server.overworld().world.block_state(pos).property(key) == Some(value)
}

fn lit_ores(server: &Server) -> usize {
    (0..16)
        .flat_map(|x| (0..16).map(move |z| BlockPos::new(x, 201, z)))
        .filter(|p| is(server, *p, "lit", "true"))
        .count()
}

#[test]
fn lever_click_powers_a_lamp_and_a_second_click_unpowers_it() {
    let (mut srv, mut c) = boot(SURVIVAL);
    c.sync(&mut srv, 8);
    let lever = BlockPos::new(0, 201, 0);
    let lamp = BlockPos::new(1, 201, 0);
    srv.cmd("setblock 0 201 0 minecraft:lever[face=floor,facing=north,powered=false]");
    srv.cmd("setblock 1 201 0 minecraft:redstone_lamp[lit=false]");
    c.sync(&mut srv, 2);

    // `LeverBlock.useWithoutItem` → `pull(state, level, pos, null)`: POWERED cycles on, the lamp beside it lights.
    c.place(&mut srv, lever, 1);
    assert!(is(&srv.server, lever, "powered", "true"), "the first click powers the lever (LeverBlock.pull)");
    srv.tick_until("the lamp lights from the powered lever", 20, |s| is(s, lamp, "lit", "true"));

    // The second click cycles POWERED off; the lamp's off edge is a scheduled tick (`RedstoneLampBlock`).
    c.place(&mut srv, lever, 1);
    assert!(is(&srv.server, lever, "powered", "false"), "the second click unpowers the lever");
    srv.tick_until("the lamp goes dark after the lever is unpowered", 40, |s| is(s, lamp, "lit", "false"));
}

#[test]
fn right_clicking_an_isolated_wire_dot_toggles_it_to_a_cross_and_back() {
    let (mut srv, mut c) = boot(SURVIVAL);
    c.sync(&mut srv, 8);
    let wire = BlockPos::new(5, 201, 5);
    srv.cmd("setblock 5 201 5 minecraft:redstone_wire[east=none,north=none,power=0,south=none,west=none]");
    c.sync(&mut srv, 2);

    // A dot (`isDot`) becomes the all-SIDE cross: `getConnectionState` keeps the sides with no neighbour to join.
    c.place(&mut srv, wire, 1);
    for d in ["north", "east", "south", "west"] {
        assert!(is(&srv.server, wire, d, "side"), "the cross connects {d} (RedstoneWireBlock.useWithoutItem)");
    }
    // A cross (`isCross`) becomes the default dot again.
    c.place(&mut srv, wire, 1);
    for d in ["north", "east", "south", "west"] {
        assert!(is(&srv.server, wire, d, "none"), "the dot leaves {d} unconnected");
    }
}

#[test]
fn redstone_ore_lights_on_click_and_unlights_after_random_ticks() {
    let (mut srv, mut c) = boot(SURVIVAL);
    c.sync(&mut srv, 8);
    let ore = BlockPos::new(20, 201, 20);
    srv.cmd("setblock 20 201 20 minecraft:redstone_ore[lit=false]");
    c.sync(&mut srv, 2);

    // `RedStoneOreBlock.useItemOn` with the empty hand → `interact` (`RedStoneOreBlock`).
    c.place(&mut srv, ore, 1);
    assert!(is(&srv.server, ore, "lit", "true"), "a click lights the ore");

    // A lit 16x16 layer: `randomTick` (`RedStoneOreBlock`) unlights each ore it reaches.
    srv.cmd("fill 0 201 0 15 201 15 minecraft:redstone_ore[lit=true]");
    // Count before any tick: `fill` is synchronous, and every tick at random_tick_speed 3 may already unlight an ore
    // (3 draws per 4096-block section), which made a count after a client sync fail about one run in three.
    assert_eq!(lit_ores(&srv.server), 256, "the layer starts lit");
    srv.tick_until("random ticks unlight part of the layer", 400, |s| lit_ores(s) < 256);
    assert!(lit_ores(&srv.server) < 256, "a lit ore that is randomly ticked goes unlit");
}

#[test]
fn breaking_redstone_ore_drops_experience_orbs() {
    let (mut srv, mut c) = boot(SURVIVAL);
    c.sync(&mut srv, 8);
    srv.give(N, "iron_pickaxe", 1);
    c.hold(&mut srv, "iron_pickaxe");
    let ore = BlockPos::new(2, 201, 0);
    srv.cmd("setblock 2 201 0 minecraft:redstone_ore[lit=false]");
    c.sync(&mut srv, 2);

    // `RedStoneOreBlock.spawnAfterBreak` → `tryDropExperience(UniformInt.of(1, 5))` (`RedStoneOreBlock`).
    c.dig_ticks(&mut srv, ore, 1, 80);
    assert_eq!(c.block_at(ore), Some("minecraft:air"), "the ore breaks with an iron pickaxe");
    assert!(!srv.eids_of("minecraft:experience_orb").is_empty(), "breaking the ore without silk touch drops XP");
}

#[test]
fn breaking_redstone_ore_with_silk_touch_drops_no_experience() {
    let (mut srv, mut c) = boot(SURVIVAL);
    c.sync(&mut srv, 8);
    srv.cmd(&format!("give {N} minecraft:iron_pickaxe[enchantments={{silk_touch:1}}] 1"));
    c.hold(&mut srv, "iron_pickaxe");
    let ore = BlockPos::new(2, 201, 0);
    srv.cmd("setblock 2 201 0 minecraft:redstone_ore[lit=false]");
    c.sync(&mut srv, 2);

    // `EnchantmentHelper.processBlockExperience` (`EnchantmentHelper`): silk touch sets the XP to 0.
    c.dig_ticks(&mut srv, ore, 1, 80);
    assert_eq!(c.block_at(ore), Some("minecraft:air"), "the ore breaks with a silk-touch pickaxe");
    assert!(srv.eids_of("minecraft:experience_orb").is_empty(), "silk touch drops no XP");
}

#[test]
fn a_powered_button_leaving_pulses_the_cell_past_its_attachment() {
    let mut srv = TestServer::new().expect("boot vanilla");
    // The platform is what makes the chunk tick, so the lamp's scheduled off tick runs.
    srv.setup_platform();
    let lvl = srv.server.overworld().id;
    let support = BlockPos::new(0, 201, 0);
    let button = BlockPos::new(0, 202, 0);
    let lamp = BlockPos::new(1, 201, 0);

    silent_set(&mut srv, support, state("minecraft:stone"));
    silent_set(&mut srv, button, set(set(state("minecraft:oak_button"), "face", "floor"), "powered", "true"));
    silent_set(&mut srv, lamp, set(state("minecraft:redstone_lamp"), "lit", "true"));
    assert!(is(&srv.server, lamp, "lit", "true"), "the lamp starts lit with no power behind it");

    // `ButtonBlock.affectNeighborsAfterRemoval` (`ButtonBlock`): the powered button's `updateNeighbours`
    // (`ButtonBlock`) pulses the cell in front of its attachment, which is the lamp's neighbour.
    let old = srv.server.overworld().world.block_state(button);
    silent_set(&mut srv, button, BlockState::AIR);
    srv.server.update_neighbours_on_block_set(lvl, button, old);
    srv.tick_until("the pulse turns the lamp off", 20, |s| is(s, lamp, "lit", "false"));
}

#[test]
fn a_tripwire_hook_pops_when_its_back_support_is_removed() {
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    let hook = BlockPos::new(0, 201, 0);
    let back = BlockPos::new(0, 201, 1);
    srv.cmd("setblock 0 201 1 minecraft:stone");
    srv.cmd("setblock 0 201 0 minecraft:tripwire_hook[attached=false,facing=north,powered=false]");
    srv.tick_n(2);
    assert_eq!(
        srv.server.overworld().world.block_state(hook).block().name(),
        "minecraft:tripwire_hook",
        "the hook sits on its stone back"
    );

    // `TripWireHookBlock.canSurvive` (`TripWireHookBlock`): the stone behind it is gone, so it drops.
    srv.cmd("setblock 0 201 1 minecraft:air");
    srv.tick_until("the hook pops off its missing support", 10, |s| {
        s.overworld().world.block_state(hook).is_air()
    });
    assert!(srv.server.overworld().world.block_state(back).is_air());
}

#[test]
fn a_tripwire_hook_is_placed_against_its_wall_and_needs_one() {
    let (mut srv, mut c) = boot(SURVIVAL);
    // Step clear of the hook's own cells (a player box blocks the placement) but stay in
    // interaction range of the clicked block.
    srv.tp(N, 1.5, 201.0, 3.5);
    srv.cmd("setblock 0 201 0 minecraft:stone");
    c.sync(&mut srv, 2);
    srv.give(N, "tripwire_hook", 2);
    c.hold(&mut srv, "tripwire_hook");
    c.sync(&mut srv, 2);
    // `TripWireHookBlock.getStateForPlacement` (`TripWireHookBlock`): the clicked
    // face's opposite leads `getNearestLookingDirections()`, so the hook faces the wall.
    c.place_at(
        &mut srv,
        BlockPos::new(0, 201, 0),
        beichen_world::blocks::dir::SOUTH,
        Vec3::new(0.5, 0.5, 1.0),
    );
    c.sync(&mut srv, 3);
    let hook = BlockPos::new(0, 201, 1);
    assert_eq!(
        srv.server.overworld().world.block_state(hook).block().name(),
        "minecraft:tripwire_hook",
        "the hook is placed against the wall"
    );
    assert!(is(&srv.server, hook, "facing", "south"), "the hook faces its wall");

    // With no wall behind, `getStateForPlacement` returns null and nothing is placed.
    c.place_at(
        &mut srv,
        BlockPos::new(2, 200, 0),
        beichen_world::blocks::dir::UP,
        Vec3::new(0.5, 1.0, 0.5),
    );
    c.sync(&mut srv, 3);
    assert!(
        srv.server.overworld().world.block_state(BlockPos::new(2, 201, 0)).is_air(),
        "no support behind the hook: no placement"
    );
}
