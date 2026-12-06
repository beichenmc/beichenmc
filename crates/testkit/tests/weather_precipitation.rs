//! `ServerLevel.tickPrecipitation` (`ServerLevel`): water freezing
//! in cold biomes, snow layers accumulating to
//! `max_snow_accumulation_height` (capped at 8), and cauldrons filling with
//! rain or powder snow.
//!
//! The function draws no randomness itself — the caller's `nextInt(48)` and
//! `getBlockRandomPos` are the only draws (`ServerLevel`), which
//! is what keeps `Level.random` bit-exact.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "WxPrecip";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    (srv, c)
}

fn level(srv: &TestServer) -> beichen_server::level::LevelId {
    srv.server.player_level(srv.eid(N))
}

fn name(srv: &TestServer, pos: BlockPos) -> String {
    srv.block_name(pos).to_string()
}

/// A snow layer grows one step per `tickPrecipitation` on a snowy biome, and
/// stops at the `max_snow_accumulation_height` gamerule (capped at 8).
///
/// Driven through the real server/world seam (`beichen_world::weather::
/// tick_precipitation`), which is exactly what the `iceandsnow` loop calls.
#[test]
fn snow_layers_accumulate_to_the_gamerule_cap() {
    let (mut srv, _c) = boot();
    // A snowy biome: `/fillbiome` sets the column so `shouldSnow` is true.
    srv.cmd("fillbiome -2 200 -2 2 210 2 minecraft:snowy_plains");
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 210 2 minecraft:air");
    srv.cmd("weather rain 3000");
    srv.cmd("gamerule max_snow_accumulation_height 3");
    srv.tick_n(4);
    let pos = BlockPos::new(0, 201, 0);
    let lid = level(&srv);
    // Ten precipitation hits at the same cell.
    for _ in 0..10 {
        let mut ctx = srv.server.level_ctx(lid);
        beichen_world::weather::tick_precipitation(&mut ctx, true, pos);
    }
    let got = name(&srv, pos);
    assert_eq!(
        got, "minecraft:snow",
        "the cell became a snow layer (got {got})"
    );
    let layers = srv.server.level(lid).world.block_state(pos)
        .property("layers")
        .and_then(|l| l.parse::<i32>().ok())
        .unwrap_or(1);
    assert_eq!(
        layers, 3,
        "snow stops at max_snow_accumulation_height = 3 (got {layers})"
    );
}

/// `max_snow_accumulation_height 0` disables accumulation entirely
/// (`if (maxHeight > 0 && …)`, `ServerLevel`).
#[test]
fn zero_snow_height_prevents_all_accumulation() {
    let (mut srv, _c) = boot();
    srv.cmd("fillbiome -2 200 -2 2 210 2 minecraft:snowy_plains");
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 210 2 minecraft:air");
    srv.cmd("weather rain 3000");
    srv.cmd("gamerule max_snow_accumulation_height 0");
    srv.tick_n(4);
    let pos = BlockPos::new(0, 201, 0);
    let lid = level(&srv);
    for _ in 0..10 {
        let mut ctx = srv.server.level_ctx(lid);
        beichen_world::weather::tick_precipitation(&mut ctx, true, pos);
    }
    assert_eq!(
        name(&srv, pos),
        "minecraft:air",
        "no snow with the cap at 0"
    );
}

/// A water source in a cold biome freezes to ice — the arm that runs in ANY
/// weather (`biome.shouldFreeze` is outside the `isRaining()` gate).
#[test]
fn a_water_source_freezes_in_a_cold_biome() {
    let (mut srv, _c) = boot();
    srv.cmd("fillbiome -2 200 -2 2 210 2 minecraft:snowy_plains");
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 210 2 minecraft:air");
    // A lone water source (not surrounded by water) on the floor.
    srv.cmd("setblock 0 201 0 minecraft:water");
    srv.cmd("weather clear 3000");
    srv.tick_n(4);
    let lid = level(&srv);
    // `tickPrecipitation(pos)` looks at the column's first air cell and the
    // block BELOW it, so aim one below the free surface.
    let mut ctx = srv.server.level_ctx(lid);
    beichen_world::weather::tick_precipitation(&mut ctx, false, BlockPos::new(0, 202, 0));
    assert_eq!(
        name(&srv, BlockPos::new(0, 201, 0)),
        "minecraft:ice",
        "the water source froze"
    );
}

/// `Biome.shouldFreeze`'s `fluidState.is(Fluids.WATER)` is an IDENTITY test on
/// the fluid singleton (`Biome`), so a FLOWING water cell (LEVEL 1..15
/// → `Fluids.FLOWING_WATER`, `LiquidBlock`) never freezes while a
/// SOURCE (LEVEL 0 → `Fluids.WATER`) does.
///
/// The predicate is called directly, not through `tick_precipitation`: both
/// cells are walled in so the check is about the fluid IDENTITY alone, and
/// letting fluid ticks run would spread water into the walls' cells and turn
/// the assertion into a test of the flow engine.
#[test]
fn only_a_water_source_freezes_not_a_flowing_cell() {
    let (mut srv, _c) = boot();
    srv.cmd("fillbiome -2 200 -2 2 212 2 minecraft:snowy_plains");
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 212 2 minecraft:air");
    // Two cells three blocks apart, each walled in on all four sides so no
    // water neighbour exists and the fluid cannot flow.
    srv.cmd("setblock 0 201 0 minecraft:water[level=0]");
    srv.cmd("setblock 0 201 1 minecraft:stone");
    srv.cmd("setblock 0 201 -1 minecraft:stone");
    srv.cmd("setblock 1 201 0 minecraft:stone");
    srv.cmd("setblock -1 201 0 minecraft:stone");
    srv.cmd("setblock 4 201 0 minecraft:water[level=4]");
    srv.cmd("setblock 4 201 1 minecraft:stone");
    srv.cmd("setblock 4 201 -1 minecraft:stone");
    srv.cmd("setblock 5 201 0 minecraft:stone");
    srv.cmd("setblock 3 201 0 minecraft:stone");
    srv.cmd("weather clear 3000");
    srv.tick_n(2);
    let lid = level(&srv);
    let sea = srv.server.level(lid).spec.sea_level;
    let ctx = srv.server.level_ctx(lid);
    let biome = ctx
        .level
        .world
        .biome_at(BlockPos::new(0, 201, 0))
        .expect("the snowy_plains biome is set");
    assert!(
        beichen_world::weather::should_freeze(&ctx, biome, BlockPos::new(0, 201, 0), sea),
        "a water SOURCE freezes (Fluids.WATER)"
    );
    assert!(
        !beichen_world::weather::should_freeze(&ctx, biome, BlockPos::new(4, 201, 0), sea),
        "a FLOWING cell stays liquid (Fluids.FLOWING_WATER, Biome)"
    );
}

/// `Biome.shouldSnow`'s `Blocks.SNOW.defaultBlockState().canSurvive`
/// (`SnowLayerBlock`): a full collision face UP below holds a layer,
/// while `#cannot_support_snow_layer` (ice, packed ice, barrier) does not — and
/// neither does `#support_override_snow_layer`'s honey block fail to.
#[test]
fn snow_layers_only_settle_on_a_support_that_can_hold_them() {
    let (mut srv, _c) = boot();
    srv.cmd("fillbiome -4 200 -4 4 212 4 minecraft:snowy_plains");
    srv.cmd("fill -4 200 -4 4 200 4 minecraft:stone");
    srv.cmd("fill -4 201 -4 4 212 4 minecraft:air");
    // support that can hold a layer / cannot_support_snow_layer.
    srv.cmd("setblock 0 200 0 minecraft:stone");
    srv.cmd("setblock 4 200 0 minecraft:ice");
    srv.cmd("weather rain 3000");
    srv.cmd("gamerule max_snow_accumulation_height 8");
    srv.tick_n(2);
    let lid = level(&srv);
    for x in [0, 4] {
        for _ in 0..3 {
            let mut ctx = srv.server.level_ctx(lid);
            beichen_world::weather::tick_precipitation(&mut ctx, true, BlockPos::new(x, 201, 0));
        }
    }
    assert_eq!(
        name(&srv, BlockPos::new(0, 201, 0)),
        "minecraft:snow",
        "a full up-face support holds a snow layer"
    );
    assert_eq!(
        name(&srv, BlockPos::new(4, 201, 0)),
        "minecraft:air",
        "ice is in #cannot_support_snow_layer (SnowLayerBlock)"
    );
}

/// A cell surrounded by water on all four sides does NOT freeze — the
/// `checkNeighbors` arm (`Biome`).
#[test]
fn an_enclosed_water_cell_stays_liquid() {
    let (mut srv, _c) = boot();
    srv.cmd("fillbiome -2 200 -2 2 210 2 minecraft:snowy_plains");
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    // A 3x3 sheet of water SOURCES walled in so the flow cannot drain the
    // middle cell before the tick runs.
    srv.cmd("fill -3 201 -3 3 201 3 minecraft:stone");
    srv.cmd("fill -1 202 -1 1 202 1 minecraft:water");
    srv.cmd("fill -1 201 -1 1 201 1 minecraft:stone");
    // Replace the stone floor under the sheet with water sources in place.
    for (x, z) in [(-1, -1), (-1, 0), (-1, 1), (0, -1), (0, 0), (0, 1), (1, -1), (1, 0), (1, 1)] {
        srv.cmd(&format!("setblock {x} 201 {z} minecraft:water"));
    }
    srv.cmd("fill -3 202 -3 3 206 3 minecraft:air");
    srv.cmd("weather clear 3000");
    srv.tick_n(2);
    let lid = level(&srv);
    let mut ctx = srv.server.level_ctx(lid);
    beichen_world::weather::tick_precipitation(&mut ctx, false, BlockPos::new(0, 203, 0));
    assert_eq!(
        name(&srv, BlockPos::new(0, 201, 0)),
        "minecraft:water",
        "an enclosed water cell does not freeze"
    );
}

/// `CauldronBlock.handlePrecipitation` (`CauldronBlock`): on the
/// 0.05 rain roll a plain cauldron becomes a full WATER cauldron.
///
/// Driven through `tick_precipitation`, the exact body `iceandsnow` runs
/// (`ServerLevel`), so this pins the whole chain: the pot IS the
/// block at `topPos.below()` (a cauldron's collision shape reaches the top of
/// its cell, so it is MOTION_BLOCKING and the cell above it is the heightmap
/// top), and the precipitation there comes from `Biome.getPrecipitationAt`
///  — the biome half only. Routing it through `Level.precipitationAt`
/// instead returns NONE for that cell (its own column's heightmap top is above
/// it) and no cauldron could ever fill.
#[test]
fn a_cauldron_fills_with_water_through_tick_precipitation() {
    let (mut srv, _c) = boot();
    srv.cmd("fillbiome -2 200 -2 2 210 2 minecraft:plains");
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 210 2 minecraft:air");
    srv.cmd("setblock 0 201 0 minecraft:cauldron");
    srv.tick_n(2);
    let lid = level(&srv);
    // `tickPrecipitation` is called with the heightmap position ABOVE the pot.
    let seed = BlockPos::new(0, 202, 0);
    let pos = BlockPos::new(0, 201, 0);
    srv.cmd("weather rain 3000");
    srv.tick_n(2);
    for _ in 0..400 {
        let mut ctx = srv.server.level_ctx(lid);
        beichen_world::weather::tick_precipitation(&mut ctx, true, seed);
        if name(&srv, pos) != "minecraft:cauldron" {
            break;
        }
    }
    assert_eq!(
        name(&srv, pos),
        "minecraft:water_cauldron",
        "rain filled the cauldron (0.05 per hit over 400 hits)"
    );
}

/// In a snowy biome the same `rain` falls as snow, so the cauldron fills with POWDER SNOW
/// (`CauldronBlock`).
#[test]
fn a_cauldron_fills_with_powder_snow_in_a_snowfall() {
    let (mut srv, _c) = boot();
    srv.cmd("fillbiome -2 200 -2 2 210 2 minecraft:snowy_plains");
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 210 2 minecraft:air");
    srv.cmd("setblock 0 201 0 minecraft:cauldron");
    srv.cmd("weather rain 3000");
    srv.cmd("gamerule max_snow_accumulation_height 0");
    srv.tick_n(4);
    let lid = level(&srv);
    let pot = BlockPos::new(0, 201, 0);
    let seed = BlockPos::new(0, 202, 0);
    for _ in 0..400 {
        let mut ctx = srv.server.level_ctx(lid);
        beichen_world::weather::tick_precipitation(&mut ctx, true, seed);
        if name(&srv, pot) != "minecraft:cauldron" {
            break;
        }
    }
    assert_eq!(
        name(&srv, pot),
        "minecraft:powder_snow_cauldron",
        "snow filled the cauldron with powder snow"
    );
}
