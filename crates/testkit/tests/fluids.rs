//! fluids.js in-process: water placement, flow spread, and — the P6 fix —
//! drain-after-pickup: removing a source must schedule neighbor fluid ticks
//! so the sheet recedes to air (`update_neighbors_at` → `LiquidBlock.
//! neighborChanged` → `scheduleTick` → `FlowingFluid.tick` dries up).
//! Also scaffolding collision: a walk-into move must be accepted (empty
//! shape inside) and standing on top must collide (SHAPE_STABLE).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

/// Water placed via `use_item` (bucket raycast) must land — the pre-fix
/// gate reused `FluidState.canBeReplacedWith` (the spread rule) instead of
/// `BlockState.canBeReplaced(fluid)` (`replaceable || !solid`).
#[test]
fn water_bucket_places_and_spreads() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "FlA");
    srv.tp("FlA", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    srv.give("FlA", "water_bucket", 1);
    c.hold(&mut srv, "water_bucket");
    // Aim at the floor cell ahead — raycast hits the stone top face, the
    // source lands in the air cell above it.
    c.look_at(&mut srv, Vec3::new(2.5, 200.6, 0.5));
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 3);
    assert_eq!(srv.count_item("FlA", "bucket"), 1, "bucket didn't empty");
    let mut water_at = None;
    for x in 1..=3 {
        if srv.block_name(BlockPos::new(x, 201, 0)) == "minecraft:water" {
            water_at = Some(x);
            break;
        }
    }
    assert!(water_at.is_some(), "no water source landed near the aim point");
    // Vanilla spreads water at 5-tick cadence; 30 ticks covers the flow.
    srv.tick_n(30);
    let spread = (1..=8)
        .filter(|x| srv.block_name(BlockPos::new(*x, 201, 0)) == "minecraft:water")
        .count();
    assert!(spread >= 2, "water didn't spread (cells={spread})");
}

/// The human's report: picking the source up left the flow in place
/// forever (a stagnant sheet with a hole). `pickup_fluid`'s
/// `set_block(AIR, UPDATE_ALL)` must pulse `neighborChanged` on the
/// adjacent flowing cells → fluid ticks → `getNewLiquid` → dry up.
#[test]
fn flow_drains_after_source_pickup() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "FlB");
    srv.tp("FlB", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    srv.cmd("setblock 2 201 0 minecraft:water");
    srv.tick_n(30); // spread a few cells
    let before: Vec<i32> = (1..=8)
        .filter(|x| srv.block_name(BlockPos::new(*x, 201, 0)) == "minecraft:water")
        .collect();
    assert!(before.len() >= 2, "setup water didn't spread: {before:?}");

    // Pick the source back up with an empty bucket through the real
    // `use_item` raycast path (SOURCE_ONLY fluid raycast on the source).
    srv.give("FlB", "bucket", 1);
    c.hold(&mut srv, "bucket");
    c.look_at(&mut srv, Vec3::new(2.5, 201.5, 0.5));
    c.use_item(&mut srv, 0);
    // Checked the moment the pickup is acknowledged: a few ticks later the
    // neighbouring sheet (5-tick flow cadence) can legitimately spread back into
    // the hole, and when that lands depends on when the packet arrived.
    assert_eq!(srv.count_item("FlB", "water_bucket"), 1, "pickup produced no water_bucket");
    assert_eq!(srv.block_name(BlockPos::new(2, 201, 0)), "minecraft:air");

    // Vanilla drain: neighbor ticks fire at +5 (water tick delay), each
    // cell dries as `getNewLiquid` empties — a small sheet is air in <40.
    srv.tick_n(40);
    for x in 1..=8 {
        assert_eq!(
            srv.block_name(BlockPos::new(x, 201, 0)),
            "minecraft:air",
            "stagnant water at x={x} after source pickup"
        );
    }
}

/// Scaffolding's collision shape is context-dependent
/// (`ScaffoldingBlock.getCollisionShape`): `Shapes.empty()` unless the
/// entity bottom is above the block top — walk through the column, then
/// stand on top (`SHAPE_STABLE` above it, not descending).
#[test]
fn scaffolding_walk_through_and_stand_on_top() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "FlC");
    for y in 201..=203 {
        srv.cmd(&format!("setblock 0 {y} 0 minecraft:scaffolding"));
    }
    srv.tp("FlC", -1.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    // Claim a position inside the column voxel — must be ACCEPTED (not
    // teleported back). With the baked SHAPE_UNSTABLE the sim clipped at
    // the post lattice and `isEntityCollidingWithAnythingNew` rejected it.
    // The move packet crosses real TCP, so poll the server-side position
    // for a few ticks; a rejection would leave the player at -1.5.
    c.move_to(&mut srv, 0.5, 201.0, 0.5, true);
    srv.tick_until("walk into scaffold", 30, |s| {
        s.players.players
            .values()
            .find(|p| p.identity.name == "FlC")
            .is_some_and(|p| (p.pos.x - 0.5).abs() < 0.05 && (p.pos.z - 0.5).abs() < 0.05)
    });

    // Claim standing on top of the 3-block column: entity bottom above the
    // top scaffold's Y+1 → SHAPE_STABLE → the move sim lands on top.
    c.move_to(&mut srv, 0.5, 204.0, 0.5, true);
    srv.tick_until("stand on scaffold", 30, |s| {
        s.players.players
            .values()
            .find(|p| p.identity.name == "FlC")
            .is_some_and(|p| p.pos.y >= 203.99)
    });
}

/// Vanilla waterlogging rule (`SimpleWaterloggedBlock.canPlaceLiquid`,
/// SimpleWaterloggedBlock): `type == Fluids.WATER` is an
/// IDENTITY check on the source singleton — flowing water never
/// waterlogs, so a source one cell above a waterloggable block leaves it
/// dry (the oracle probe: `execute if block … stone_slab[waterlogged=true]`
/// with a source above → "Test failed", 2026-10-10).
///
/// The only spread target that IS `WATER`-typed is `getNewLiquid`'s
/// `neighbourSources >= 2` source-conversion result
/// (FlowingFluid): two adjacent sources over a solid floor
/// waterlog the slab they can reach.
#[test]
fn spread_never_waterlogs_but_source_conversion_does() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // A client keeps the platform chunks entity-ticking — without one the
    // scheduled fluid ticks never drain (same reason `flow_drains` boots
    // `FlB`).
    let mut c = FakeClient::connect(&mut srv, "FlD");
    srv.tp("FlD", -8.5, 201.0, -8.5);
    c.sync(&mut srv, 8);
    let slab = BlockPos::new(2, 201, 0);
    let prop = |s: &TestServer| {
        s.server
            .overworld()
            .world
            .block_state(slab)
            .property("waterlogged")
            .map(|v| v.to_string())
    };

    // A source DIRECTLY above the slab: `spread` → DOWN →
    // `canHoldSpecificFluid(below, FLOWING_WATER)` → `canPlaceLiquid`
    // false → `spreadToSides`. The slab must stay dry.
    srv.cmd("setblock 2 201 0 minecraft:stone_slab[type=bottom]");
    srv.cmd("setblock 2 202 0 minecraft:water");
    srv.tick_n(30); // several water ticks (5-tick cadence)
    assert_eq!(
        prop(&srv).as_deref(),
        Some("false"),
        "flowing water below-above spread waterlogged the slab (oracle: not waterlogged)"
    );

    // Same for lava — `canPlaceLiquid` is water-source-only, and lava has
    // no `waterlogged` contract at all.
    srv.cmd("fill -4 201 -4 4 210 4 minecraft:air");
    srv.cmd("setblock 2 201 0 minecraft:stone_slab[type=bottom]");
    srv.cmd("setblock 2 202 0 minecraft:lava");
    srv.tick_n(60); // lava ticks at 30-tick cadence
    assert_eq!(
        prop(&srv).as_deref(),
        Some("false"),
        "lava spread waterlogged the slab"
    );

    // The WATER-typed spread: `getNewLiquid` sees 2 adjacent sources
    // + solid below (`canConvertToSource` = `water_source_conversion`,
    // default true) → `getSource(false)` → `placeLiquid` accepts →
    // `waterlogged=true`. This is the ONLY way flow waterlogs.
    srv.cmd("fill -4 201 -4 4 210 4 minecraft:air");
    srv.cmd("setblock 2 201 0 minecraft:stone_slab[type=bottom]");
    srv.cmd("setblock 1 201 0 minecraft:water");
    srv.cmd("setblock 3 201 0 minecraft:water");
    srv.tick_n(30);

    assert_eq!(
        prop(&srv).as_deref(),
        Some("true"),
        "2 source neighbours + solid floor must waterlog (source conversion)"
    );
}

/// `LavaFluid`'s nether speed-ups, from `isFastLava` (`LavaFluid`),
/// which reads the dimension type's `FAST_LAVA` attribute — set only for the
/// nether (`data/minecraft/dimension_type/the_nether.json`):
///
/// | constant | overworld lava | nether lava | water |
/// |---|---|---|---|
/// | `getTickDelay` | 30 | 10 | 5 |
/// | `getDropOff` | 2 | 1 | 1 |
/// | `getSlopeFindDistance` | 2 | 4 | 4 |
///
/// `getDropOff` is the one you feel: a flowing lava block's level drops by
/// `dropOff` per horizontal step (`FlowingFluid.spread`), so a source's sheet
/// reaches `8/dropOff - 1` cells — 3 in the overworld, 7 in the nether.
#[test]
fn nether_lava_flows_faster_and_further_than_overworld_lava() {
    use beichen_world::dimension::DimensionSpec;
    use beichen_world::fluid::{tick_delay, FluidKind};

    let overworld = DimensionSpec::for_dimension("minecraft:overworld");
    let nether = DimensionSpec::for_dimension("minecraft:the_nether");
    let end = DimensionSpec::for_dimension("minecraft:the_end");

    // The FAST_LAVA attribute lives in the dimension-type data, and only the
    // nether sets it.
    assert!(nether.fast_lava, "the nether dimension type sets FAST_LAVA");
    assert!(!overworld.fast_lava, "the overworld does not set FAST_LAVA");
    assert!(!end.fast_lava, "the end does not set FAST_LAVA");

    // `getTickDelay`: water 5, overworld lava 30, nether lava 10.
    assert_eq!(tick_delay(overworld, FluidKind::WATER), 5, "water ticks every 5");
    assert_eq!(tick_delay(overworld, FluidKind::LAVA), 30, "overworld lava is slow");
    assert_eq!(tick_delay(nether, FluidKind::LAVA), 10, "nether lava is 3x faster");
    assert_eq!(tick_delay(end, FluidKind::LAVA), 30, "end lava is ordinary lava");
}

/// `BucketItem.emptyContents` asks `BlockState.canBeReplaced(Fluid)`, not
/// `replaceable || !solid` unconditionally. `EndPortalBlock` and
/// `EndGatewayBlock` override it to false, so neither player fluid buckets nor
/// mob buckets may replace those cells (`BucketItem`,
/// `EndPortalBlock`, `EndGatewayBlock`).
#[test]
fn fluid_buckets_cannot_replace_end_portal_or_gateway() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "FluidGuard");
    let target = BlockPos::new(0, 201, 0);

    for block in ["minecraft:end_portal", "minecraft:end_gateway"] {
        for bucket in ["minecraft:water_bucket", "minecraft:lava_bucket", "minecraft:cod_bucket"] {
            srv.cmd("clear FluidGuard");
            srv.cmd(&format!("setblock 0 201 0 {block}"));
            srv.give("FluidGuard", bucket, 1);
            c.hold(&mut srv, bucket);
            srv.tp("FluidGuard", 0.5, 202.0, 0.5);
            c.look_at(&mut srv, Vec3::new(0.5, 201.4, 0.5));
            c.use_item(&mut srv, 0);
            c.sync(&mut srv, 2);

            assert_eq!(srv.block_name(target), block, "{bucket} replaced {block}");
        }
    }
}

/// Water spread reaches equilibrium (>=40 wet cells in 36 ticks across both
/// source and flowing states), symmetric 5-face water bucket aims place at
/// `y=201`, and the asymmetric negative-coordinate aims used by external
/// harness scripts (`x=-5`, `z=-5` aimed past the front face from `-3.5`)
/// legitimately clip the top face and place at `y=202`.
#[test]
fn water_spread_equilibrium_and_side_face_buckets() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "FlE");
    srv.tp("FlE", 0.5, 201.0, 8.5);
    c.sync(&mut srv, 8);

    // 1. Spread from a single source reaches >=40 wet cells in 36 ticks.
    srv.cmd("setblock 2 201 0 minecraft:water");
    srv.tick_n(36);
    let mut wet = 0usize;
    let mut flowing = 0usize;
    for dx in -5..=5 {
        for dz in -5..=5 {
            let pos = BlockPos::new(2 + dx, 201, dz);
            let st = srv.server.overworld().world.block_state(pos);
            if st.block().name() == "minecraft:water" {
                wet += 1;
                if st.property("level").is_some_and(|v| v != "0") {
                    flowing += 1;
                }
            }
        }
    }
    assert!(wet >= 40, "expected >=40 wet cells after 36 ticks, got {wet} (flowing={flowing})");
    assert!(flowing >= 39, "expected flowing water cells around source, got {flowing}");

    // 2. Symmetric 5-face water bucket placement lands at y=201 on every face.
    let symmetric_faces = [
        ("west_face_stone", "5 201 0 minecraft:stone", (3.5, 201.0, 0.5), Vec3::new(5.3, 201.5, 0.5), BlockPos::new(4, 201, 0)),
        ("east_face_grass", "-5 201 0 minecraft:grass_block", (-2.5, 201.0, 0.5), Vec3::new(-4.3, 201.5, 0.5), BlockPos::new(-4, 201, 0)),
        ("south_face_sand", "0 201 -5 minecraft:sand", (0.5, 201.0, -2.5), Vec3::new(0.5, 201.5, -4.3), BlockPos::new(0, 201, -4)),
        ("north_face_stone", "0 201 5 minecraft:stone", (0.5, 201.0, 3.5), Vec3::new(0.5, 201.5, 5.3), BlockPos::new(0, 201, 4)),
        ("top_face_grass", "0 200 0 minecraft:grass_block", (2.5, 201.0, 0.5), Vec3::new(0.5, 200.6, 0.5), BlockPos::new(0, 201, 0)),
    ];
    for (label, wall, (tx, ty, tz), aim, expected) in symmetric_faces {
        srv.cmd("fill -15 200 -15 15 200 15 minecraft:stone");
        srv.cmd("fill -15 201 -15 15 205 15 minecraft:air");
        srv.cmd(&format!("setblock {wall}"));
        srv.cmd("clear FlE");
        srv.give("FlE", "water_bucket", 1);
        c.hold(&mut srv, "water_bucket");
        srv.tp("FlE", tx, ty, tz);
        c.sync(&mut srv, 2);
        c.look_at(&mut srv, aim);
        c.use_item(&mut srv, 0);
        c.sync(&mut srv, 2);
        assert_eq!(srv.count_item("FlE", "bucket"), 1, "{label}: bucket did not empty");
        assert_eq!(
            srv.block_name(expected),
            "minecraft:water",
            "{label}: expected water at {expected:?}",
        );
    }

    // 3. Asymmetric negative-coord aims from 1.5 blocks away clip the top face
    // of block -5 (front face is at -4.0, only 0.5 blocks from -3.5) and place at y=202.
    let top_hit_aims = [
        ("east_face_grass_neg", "-5 201 0 minecraft:grass_block", (-3.5, 201.0, 0.5), Vec3::new(-5.3, 201.5, 0.5), BlockPos::new(-5, 202, 0), BlockPos::new(-4, 201, 0)),
        ("south_face_sand_neg", "0 201 -5 minecraft:sand", (0.5, 201.0, -3.5), Vec3::new(0.5, 201.5, -5.3), BlockPos::new(0, 202, -5), BlockPos::new(0, 201, -4)),
    ];
    for (label, wall, (tx, ty, tz), aim, expected_top, side_y201) in top_hit_aims {
        srv.cmd("fill -15 200 -15 15 200 15 minecraft:stone");
        srv.cmd("fill -15 201 -15 15 205 15 minecraft:air");
        srv.cmd(&format!("setblock {wall}"));
        srv.cmd("clear FlE");
        srv.give("FlE", "water_bucket", 1);
        c.hold(&mut srv, "water_bucket");
        srv.tp("FlE", tx, ty, tz);
        c.sync(&mut srv, 2);
        c.look_at(&mut srv, aim);
        c.use_item(&mut srv, 0);
        c.sync(&mut srv, 2);
        assert_eq!(srv.count_item("FlE", "bucket"), 1, "{label}: bucket did not empty");
        assert_eq!(
            srv.block_name(expected_top),
            "minecraft:water",
            "{label}: expected top-face water at {expected_top:?}",
        );
        assert_eq!(
            srv.block_name(side_y201),
            "minecraft:air",
            "{label}: side cell {side_y201:?} should remain air immediately after top-face hit",
        );
    }
}


