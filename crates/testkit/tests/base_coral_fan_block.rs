//! `BaseCoralFanBlock` (`BaseCoralFanBlock`) — the dead floor fans
//! over `BaseCoralPlantTypeBlock` (`BaseCoralPlantTypeBlock`): the
//! same bodies as the dead plants (`getStateForPlacement` waterlog,
//! `canSurvive` sturdy-up support, `updateShape` DOWN pop +
//! waterlogged `Fluids.WATER` retick) with the fan outline
//! (`getShape`, `BaseCoralFanBlock` — data-side); silk-touch
//! only self drop (`crates/loot/assets/blocks/dead_tube_coral_fan.json`).

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::dir;
use beichen_world::fluid::FluidKind;
use mc_data::math::BlockPos;

const N: &str = "FanBot";

const FANS: [&str; 5] = [
    "dead_tube_coral_fan",
    "dead_brain_coral_fan",
    "dead_bubble_coral_fan",
    "dead_fire_coral_fan",
    "dead_horn_coral_fan",
];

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

/// How many `name` item entities are on the ground (break_drops.rs
/// pattern).
fn count_drops(srv: &TestServer, name: &str) -> usize {
    use beichen_player::entity::store::EntData;
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == name))
        .count()
}

fn water_tick_scheduled(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server.overworld().world_ticks.fluids.has_scheduled(pos, FluidKind::WATER)
}

#[test]
fn dead_coral_fan_waterlogging_survival_and_retick_per_vanilla() {
    let (mut srv, mut c) = boot();

    // Placement onto a dry cell keeps WATERLOGGED = false
    // (`BaseCoralPlantTypeBlock.getStateForPlacement`) — first, so
    // the wet scenario's spread water cannot reach this cell.
    srv.cmd("setblock 4 200 0 minecraft:stone");
    srv.give(N, "dead_tube_coral_fan", 8);
    c.hold(&mut srv, "dead_tube_coral_fan");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(4, 200, 0), 1);
    c.sync(&mut srv, 4);
    let dry = state_at(&srv, BlockPos::new(4, 201, 0));
    assert_eq!(dry.block().name(), "minecraft:dead_tube_coral_fan");
    assert_eq!(dry.property("waterlogged"), Some("false"), "dry placement is not waterlogged");

    // Placement into a water source cell waterlogs the fan and the state
    // carries the water (`getFluidState`).
    srv.cmd("setblock 2 200 0 minecraft:stone");
    srv.cmd("setblock 2 201 0 minecraft:water");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(2, 200, 0), 1);
    c.sync(&mut srv, 4);
    let wet = state_at(&srv, BlockPos::new(2, 201, 0));
    assert_eq!(wet.block().name(), "minecraft:dead_tube_coral_fan", "fan replaces the water cell");
    assert_eq!(wet.property("waterlogged"), Some("true"), "placement into water waterlogs");
    assert!(wet.physics().waterlogged, "waterlogged state carries the water fluid");

    // The fan item is a `StandingAndWallBlockItem` pair: a vertical face
    // writes the wall fan (`place::wall_variant`).
    srv.cmd("fill 29 200 0 32 200 1 minecraft:stone");
    srv.cmd("setblock 30 201 0 minecraft:stone");
    c.move_to(&mut srv, 31.5, 201.0, 0.5, true);
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(30, 201, 0), 2);
    c.sync(&mut srv, 4);
    assert_eq!(
        state_at(&srv, BlockPos::new(30, 201, -1)).block().name(),
        "minecraft:dead_tube_coral_wall_fan",
        "a vertical face writes the wall fan"
    );

    // `canSurvive` for the floor fan: no sturdy face below cannot
    // survive (the item-placement gate, `get_placement_state`, refuses
    // the same cell).
    let level = srv.server.overworld().id;
    let fan = mc_data::block::Block::from_name("minecraft:dead_tube_coral_fan").unwrap().default_state();
    assert!(
        !beichen_world::behavior::can_survive(&srv.server.level_ctx(level), fan, BlockPos::new(31, 201, -1)),
        "unsupported floor fan cannot survive"
    );
    assert!(
        beichen_world::behavior::can_survive(&srv.server.level_ctx(level), fan, BlockPos::new(31, 201, 0)),
        "the floor fan survives on the stone floor"
    );

    // `updateShape` — the waterlogged fan schedules the
    // `Fluids.WATER` retick (delay 5) on a shape update; a lateral update
    // keeps the fan. Driven through the `update_shape` dispatch with a
    // cleared tick queue so the scheduled tick is exactly this call's.
    // On the z = 10 row: the waterlogged carrier is a water source for the
    // fluid sim, and its spread must not reach the dry scenarios on z = 0.
    srv.cmd("setblock 8 200 10 minecraft:stone");
    srv.cmd("setblock 8 201 10 minecraft:dead_brain_coral_fan[waterlogged=true]");
    srv.tick_n(2);
    srv.server.overworld_mut().world_ticks.fluids.clear_area(
        BlockPos::new(7, 199, 9),
        BlockPos::new(10, 203, 12),
    );
    assert!(!water_tick_scheduled(&srv, BlockPos::new(8, 201, 10)), "tick queue drained");
    let level = srv.server.overworld().id;
    let coral = state_at(&srv, BlockPos::new(8, 201, 10));
    let east = state_at(&srv, BlockPos::new(9, 201, 10));
    let next = beichen_world::blocks::update_shape(
        &mut srv.server.level_ctx(level),
        BlockPos::new(8, 201, 10),
        coral,
        dir::EAST,
        BlockPos::new(9, 201, 10),
        east,
    );
    assert_eq!(next.block().name(), "minecraft:dead_brain_coral_fan", "lateral update does not pop");
    assert!(water_tick_scheduled(&srv, BlockPos::new(8, 201, 10)), "waterlogged update schedules the water retick");

    // Support loss pops every dead fan (`canSurvive` over
    // `updateShape`) end to end through the neighbour pipeline.
    // Written `waterlogged=false` — the class default state is
    // waterlogged=true (`BaseCoralPlantTypeBlock` ctor), whose removal
    // leaves its water in the cell (asserted separately below).
    for (i, name) in FANS.iter().enumerate() {
        let x = 12 + i as i32 * 2;
        srv.cmd(&format!("setblock {x} 200 0 minecraft:stone"));
        srv.cmd(&format!("setblock {x} 201 0 minecraft:{name}[waterlogged=false]"));
        srv.tick_n(1);
        assert_eq!(state_at(&srv, BlockPos::new(x, 201, 0)).block().name(), format!("minecraft:{name}"));
        srv.cmd(&format!("setblock {x} 200 0 minecraft:air"));
        srv.tick_n(2);
        assert_eq!(
            state_at(&srv, BlockPos::new(x, 201, 0)).block().name(),
            "minecraft:air",
            "{name} pops when the support below goes"
        );
    }

    // `getFluidState`: a waterlogged fan's cell holds a water
    // source, which survives the pop as the cell's fluid.
    srv.cmd("setblock 26 200 0 minecraft:stone");
    srv.cmd("setblock 26 201 0 minecraft:dead_bubble_coral_fan[waterlogged=true]");
    srv.tick_n(1);
    srv.cmd("setblock 26 200 0 minecraft:air");
    srv.tick_n(2);
    let left = state_at(&srv, BlockPos::new(26, 201, 0));
    assert_eq!(left.block().name(), "minecraft:water", "the waterlogged pop leaves its water");
    assert!(left.physics().fluid_source, "left as a source");

    // Drops (`blocks/dead_tube_coral_fan.json`): silk touch only — a
    // non-silk break drops nothing. The bot stands THREE cells out (centre
    // 37.5; the block centre is 40.5). `popResource` scatters the drop ±0.25 and
    // gives it up to 0.1 b/tick of velocity, and once its 10-tick pickup delay
    // runs out the bot's box inflated by 1.0 (`Player.aiStep`) takes it: from a
    // two-cell stand (box edge 39.8) a drop that drifted to x≈39.9 was taken up
    // during the second `hold`, ~1 run in 4 (gate wa1116j). From 37.5 the edge is
    // 38.8, beyond any drift, and both fans stay inside block reach (the far one
    // is ~5.1 from the eye; `blockInteractionRange` 4.5 + 1.0). The floor runs
    // under the bot too. The fans are placed DRY: dead coral defaults to
    // `waterlogged=true`, and a waterlogged break leaves its source water
    // (`Level.removeBlock`), whose flow pushes the drop. Water is not what these
    // two asserts are about.
    srv.cmd("fill 37 200 0 43 200 1 minecraft:stone");
    srv.cmd("setblock 40 201 0 minecraft:dead_horn_coral_fan[waterlogged=false]");
    srv.cmd("setblock 42 201 0 minecraft:dead_horn_coral_fan[waterlogged=false]");
    c.move_to(&mut srv, 37.5, 201.0, 0.5, true);
    c.sync(&mut srv, 2);
    srv.cmd(&format!("give {N} minecraft:iron_pickaxe[enchantments={{silk_touch:1}}] 1"));
    c.hold(&mut srv, "iron_pickaxe");
    c.dig(&mut srv, BlockPos::new(40, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(count_drops(&srv, "minecraft:dead_horn_coral_fan"), 1, "silk touch keeps the fan");
    srv.cmd(&format!("give {N} minecraft:stone 1"));
    c.hold(&mut srv, "stone");
    c.dig(&mut srv, BlockPos::new(42, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(count_drops(&srv, "minecraft:dead_horn_coral_fan"), 1, "no silk touch drops nothing");
}
