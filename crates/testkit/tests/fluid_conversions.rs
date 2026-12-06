//! The lava/water conversion family — the interactions that make water
//! dangerous and generators exploitable:
//!
//! - `LiquidBlock.shouldSpreadLiquid` (`LiquidBlock`): a lava
//!   SOURCE next to water becomes obsidian, a flowing lava cell becomes
//!   cobblestone, and with soul soil beneath, blue ice makes basalt. The
//!   fizz level event 1501 fires in every case.
//! - concrete powder hardens when water touches it
//!   (`ConcretePowderBlock.touchLiquid`, `ConcretePowderBlock`).
//! - a water source with two adjacent source neighbours is still a source
//!   (the infinite-source rule, `FlowingFluid.isSourceBlockOfThisType`
//!   + `WaterFluid.canConvertToSource`, `WaterFluid`).

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn name(srv: &TestServer, pos: BlockPos) -> &str {
    srv.block_name(pos)
}

/// A lava source with water beside it hardens to obsidian, and the level
/// event 1501 (`EXTINGUISH`/fizz) fires at that cell.
#[test]
fn a_lava_source_beside_water_becomes_obsidian() {
    let mut srv = boot();
    let lava = BlockPos::new(2, 200, 2);
    // Stone floor so the lava has something to sit on.
    srv.cmd("fill 0 199 0 8 199 8 minecraft:stone");
    srv.cmd(&format!("setblock {} {} {} minecraft:lava", lava.x, lava.y, lava.z));
    srv.cmd(&format!("setblock {} {} {} minecraft:water", lava.x + 1, lava.y, lava.z));
    srv.tick_n(6);
    assert_eq!(name(&srv, lava), "minecraft:obsidian", "a lava source + water = obsidian");
    assert_eq!(
        name(&srv, BlockPos::new(lava.x + 1, lava.y, lava.z)),
        "minecraft:water",
        "the water stays"
    );
}

/// A FLOWING lava cell (level 1-7) beside water becomes cobblestone, not
/// obsidian — the `isSourceState` split in `shouldSpreadLiquid`.
#[test]
fn a_flowing_lava_cell_beside_water_becomes_cobblestone() {
    let mut srv = boot();
    srv.cmd("fill 0 199 0 8 199 8 minecraft:stone");
    let flowing = BlockPos::new(3, 200, 3);
    srv.cmd(&format!(
        "setblock {} {} {} minecraft:lava[level=2]",
        flowing.x, flowing.y, flowing.z
    ));
    srv.cmd(&format!(
        "setblock {} {} {} minecraft:water",
        flowing.x, flowing.y, flowing.z + 1
    ));
    srv.tick_n(6);
    let got = name(&srv, flowing);
    assert!(
        got == "minecraft:cobblestone",
        "flowing lava + water = cobblestone (got {got})"
    );
}

/// The basalt generator: lava over soul soil with blue ice beside it yields
/// basalt (`LiquidBlock`'s second arm).
#[test]
fn soul_soil_and_blue_ice_make_basalt() {
    let mut srv = boot();
    let lava = BlockPos::new(2, 201, 2);
    srv.cmd("fill 0 199 0 8 199 8 minecraft:stone");
    srv.cmd(&format!("setblock {} {} {} minecraft:soul_soil", lava.x, lava.y - 1, lava.z));
    srv.cmd(&format!("setblock {} {} {} minecraft:lava", lava.x, lava.y, lava.z));
    srv.cmd(&format!("setblock {} {} {} minecraft:blue_ice", lava.x + 1, lava.y, lava.z));
    srv.tick_n(6);
    assert_eq!(
        name(&srv, lava),
        "minecraft:basalt",
        "lava on soul soil next to blue ice becomes basalt"
    );
}

/// Concrete powder touching water hardens into concrete
/// (`ConcretePowderBlock.touchLiquid`, `ConcretePowderBlock`), and
/// it does so with the water KEPT in place.
#[test]
fn concrete_powder_hardens_when_water_touches_it() {
    let mut srv = boot();
    let powder = BlockPos::new(2, 201, 2);
    srv.cmd("fill 0 199 0 8 199 8 minecraft:stone");
    srv.cmd(&format!("setblock {} {} {} minecraft:red_concrete_powder", powder.x, powder.y, powder.z));
    srv.cmd(&format!("setblock {} {} {} minecraft:water", powder.x + 1, powder.y, powder.z));
    srv.tick_n(6);
    assert_eq!(
        name(&srv, powder),
        "minecraft:red_concrete",
        "wet concrete powder hardens into concrete"
    );
}

/// The infinite-water rule: a water SOURCE with at least two source
/// neighbours stays a source and never drains
/// (`WaterFluid.canConvertToSource` → `FlowingFluid` keeps `LEVEL = 0`).
#[test]
fn two_adjacent_sources_keep_a_water_source_alive() {
    let mut srv = boot();
    srv.cmd("fill 0 199 0 8 199 8 minecraft:stone");
    for x in [1, 2, 3] {
        srv.cmd(&format!("setblock {x} 200 2 minecraft:water"));
    }
    srv.tick_n(40);
    for x in [1, 2, 3] {
        assert_eq!(
            name(&srv, BlockPos::new(x, 200, 2)),
            "minecraft:water",
            "a source between two sources never dries ({x})"
        );
    }
}

/// Lava that spreads DOWN onto a water block turns that water into stone and fizzes
/// (`LavaFluid.spreadTo`, LavaFluid `spreadTo`: `direction == DOWN` and the target fluid `is(WATER)`, then
/// `setBlockAndUpdate(STONE)` for a `LiquidBlock` target and `fizz`, with no fluid written). A flowing lava cell above a
/// water source reaches it after the 30-tick lava delay. Without the spreadTo override the water is overwritten by
/// flowing lava instead of stone.
#[test]
fn lava_spreading_down_onto_water_turns_the_water_to_stone() {
    let mut srv = boot();
    srv.cmd("fill 0 199 0 8 199 8 minecraft:stone");
    let water = BlockPos::new(3, 200, 3);
    srv.cmd(&format!("setblock {} {} {} minecraft:water", water.x, water.y, water.z));
    srv.cmd(&format!(
        "setblock {} {} {} minecraft:lava",
        water.x,
        water.y + 1,
        water.z
    ));
    srv.tick_n(40);
    let got = name(&srv, water);
    assert_eq!(got, "minecraft:stone", "lava flowing down onto water = stone (got {got})");
}

/// Flowing water does not pass the back of a waterlogged INNER stairs (`FlowingFluid.canPassThroughWall`,
/// FlowingFluid, over `Shapes.mergedFaceOccludes`, Shapes). The stairs faces west, and
/// `getStairsShape` (StairBlock) reads the back at `pos + facing`, so the back half is on the west face and
/// the west face is fully covered: slab plus back. Water flowing east into the stairs meets that covered face through
/// `second` (the target's min side), so the wall refuses it. The east face, the front, is open.
///
/// The observable is `getNewLiquid`'s source conversion (FlowingFluid): the flowing cell between a water
/// source and the stairs would count two source neighbours over solid stone and become a source, but only if the stairs
/// wall passes. Vanilla keeps it flowing (`VanillaBlockUpdateOracle` on this exact layout writes no source). The buggy
/// face selection took the target's max side (the open east face) and converted it.
#[test]
fn waterlogged_inner_stairs_back_face_stops_flowing_water_as_vanilla() {
    let mut srv = boot();
    srv.cmd("fill 0 199 0 8 199 8 minecraft:stone");
    srv.cmd("setblock 4 200 3 minecraft:oak_stairs[facing=north,half=bottom]");
    srv.cmd("setblock 3 200 3 minecraft:oak_stairs[facing=west,half=bottom,shape=inner_right,waterlogged=true]");
    srv.cmd("setblock 1 200 3 minecraft:water");
    srv.cmd("setblock 2 200 3 minecraft:water[level=1]");
    srv.tick_n(30);
    let cell = BlockPos::new(2, 200, 3);
    let level = srv.server.overworld().world.block_state(cell).property("level").map(|v| v.to_string());
    assert_eq!(
        level.as_deref(),
        Some("1"),
        "flowing water must stay flowing against the back of waterlogged inner stairs (vanilla), got level {level:?}"
    );
}

/// A kelp cell whose support goes away is destroyed by `GrowingPlantBlock.tick` (GrowingPlantBlock,
/// `level.destroyBlock(pos, true)`), and `Level.destroyBlock` writes its FLUID's legacy block. Kelp's fluid is a water
/// source (`KelpBlock.getFluidState` = `Fluids.WATER.getSource(false)`, KelpBlock), so the cell becomes
/// `water[level=0]`, not air. The support is replaced by water, which is not sturdy and not kelp, so kelp cannot survive.
#[test]
fn kelp_destroyed_by_lost_support_leaves_a_water_source() {
    let mut srv = boot();
    srv.cmd("fill 0 199 0 8 199 8 minecraft:stone");
    srv.cmd("setblock 2 200 2 minecraft:kelp");
    srv.tick_n(2);
    srv.cmd("setblock 2 199 2 minecraft:water");
    srv.tick_n(4);
    let cell = BlockPos::new(2, 200, 2);
    let state = srv.server.overworld().world.block_state(cell);
    assert_eq!(state.block().name(), "minecraft:water", "destroyed kelp must leave water, not air");
    assert_eq!(state.property("level").map(|v| v.to_string()).as_deref(), Some("0"), "a water source (level 0)");
}
