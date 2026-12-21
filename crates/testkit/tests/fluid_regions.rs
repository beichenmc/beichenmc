//! End-to-end tests for regional fluid physics overrides (`FluidRegionStore`):
//! - Nether-speed lava flow (delay 10, drop 1, slope 4) inside a region vs Overworld outside
//! - `contain_lava` preventing lava from crossing outward past the cuboid border
//! - `evaporate_water` handling buckets, incoming flowing water, ice melt, and wet sponge
//! - Lease removal and expiry restoring default Overworld behavior

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::fluid_regions::FluidRegionRules;
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, Vec3};

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn volcanic_rules() -> FluidRegionRules {
    FluidRegionRules {
        evaporate_water: true,
        lava_delay: 10,
        lava_drop: 1,
        lava_slope: 4,
        contain_lava: true,
    }
}

fn lava_level_at(srv: &TestServer, pos: BlockPos) -> Option<i32> {
    let st = srv.server.overworld().world.block_state(pos);
    if st.block().name() != "minecraft:lava" {
        return None;
    }
    st.property("level")?.parse().ok()
}

#[test]
fn regional_lava_uses_nether_speed_and_drop_off_while_outside_stays_overworld() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "FluidRegA");
    srv.tp("FluidRegA", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let level = srv.server.overworld().id;
    let now = srv.server.core.tick_count;
    // Region covers the +Z lane (z = 4..=12), leaving z = -6..=-10 as normal Overworld.
    srv.server.worlds.levels[level.0 as usize]
        .fluid_regions
        .put(
            "uhc",
            "krakatoa",
            BlockPos::new(0, 198, 4),
            BlockPos::new(14, 210, 12),
            volcanic_rules(),
            2000,
            now,
        )
        .expect("put region");

    // Place a lava source inside the region and one outside on the flat stone platform.
    srv.cmd("setblock 2 201 8 minecraft:lava");
    srv.cmd("setblock 2 201 -8 minecraft:lava");

    // After 20 ticks: Nether-speed lava (delay 10) has already ticked; Overworld lava (delay 30) has not.
    srv.tick_n(20);
    assert_eq!(
        srv.block_name(BlockPos::new(3, 201, 8)),
        "minecraft:lava",
        "regional lava must spread at 10-tick cadence"
    );
    assert_eq!(
        srv.block_name(BlockPos::new(3, 201, -8)),
        "minecraft:air",
        "outside lava must still wait for Overworld 30-tick cadence"
    );

    // After more ticks, compare drop-off: inside decays by 1/block (level 1 at +1),
    // outside decays by 2/block (level 2 at +1).
    srv.tick_n(120);
    assert_eq!(lava_level_at(&srv, BlockPos::new(3, 201, 8)), Some(1));
    assert_eq!(lava_level_at(&srv, BlockPos::new(3, 201, -8)), Some(2));
    // Regional lava reaches 5+ blocks out (drop 1 over 7 levels); Overworld stops by +4.
    assert_eq!(srv.block_name(BlockPos::new(7, 201, 8)), "minecraft:lava");
    assert_eq!(srv.block_name(BlockPos::new(7, 201, -8)), "minecraft:air");
}

#[test]
fn contain_lava_blocks_outward_spill_across_cuboid_border() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "FluidRegB");
    srv.tp("FluidRegB", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let level = srv.server.overworld().id;
    let now = srv.server.core.tick_count;
    srv.server.worlds.levels[level.0 as usize]
        .fluid_regions
        .put(
            "uhc",
            "krakatoa",
            BlockPos::new(0, 198, -2),
            BlockPos::new(4, 210, 2),
            volcanic_rules(),
            2000,
            now,
        )
        .expect("put region");

    // Source sits right on the max-x border (x = 4).
    srv.cmd("setblock 4 201 0 minecraft:lava");
    srv.tick_n(80);

    // Inside flow (x = 3) proceeds; outward spill (x = 5) is blocked.
    assert_eq!(srv.block_name(BlockPos::new(3, 201, 0)), "minecraft:lava");
    assert_eq!(srv.block_name(BlockPos::new(5, 201, 0)), "minecraft:air");

    // Removing the lease immediately restores uncontained Overworld spread.
    assert!(
        srv.server.worlds.levels[level.0 as usize]
            .fluid_regions
            .remove("uhc", "krakatoa")
    );
    // Poke the source via a neighbor update so it re-evaluates spread.
    srv.cmd("setblock 5 201 0 minecraft:stone");
    srv.cmd("setblock 5 201 0 minecraft:air");
    srv.tick_n(60);
    assert_eq!(srv.block_name(BlockPos::new(5, 201, 0)), "minecraft:lava");
}

#[test]
fn evaporate_water_handles_buckets_incoming_flow_sponge_and_ice() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "FluidRegC");
    srv.tp("FluidRegC", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let level = srv.server.overworld().id;
    let now = srv.server.core.tick_count;
    srv.server.worlds.levels[level.0 as usize]
        .fluid_regions
        .put(
            "uhc",
            "krakatoa",
            BlockPos::new(1, 198, -3),
            BlockPos::new(6, 210, 3),
            volcanic_rules(),
            2000,
            now,
        )
        .expect("put region");

    // 1. Water bucket emptied inside evaporates (bucket empties, cell stays air).
    srv.give("FluidRegC", "water_bucket", 1);
    c.hold(&mut srv, "water_bucket");
    c.look_at(&mut srv, Vec3::new(2.5, 200.6, 0.5));
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 3);
    assert_eq!(srv.count_item("FluidRegC", "bucket"), 1);
    for x in 1..=3 {
        assert_eq!(srv.block_name(BlockPos::new(x, 201, 0)), "minecraft:air");
    }

    // 2. Wet sponge placed inside dries immediately.
    let sponge_pos = BlockPos::new(4, 201, 2);
    beichen_world::LevelAccess::set_block(
        &mut srv.server.level_ctx(level),
        sponge_pos,
        named("minecraft:wet_sponge"),
        3,
    );
    assert_eq!(srv.block_name(sponge_pos), "minecraft:sponge");

    // 3. Ice broken without silk touch inside becomes air, not water.
    let ice_pos = BlockPos::new(4, 201, -2);
    beichen_world::LevelAccess::set_block(
        &mut srv.server.level_ctx(level),
        ice_pos,
        named("minecraft:ice"),
        3,
    );
    beichen_world::blocks::misc::ice_player_destroy(
        &mut srv.server.level_ctx(level),
        ice_pos,
        false,
    );
    // ice_player_destroy clears the cell to air under water_evaporates.
    assert_eq!(srv.block_name(ice_pos), "minecraft:air");

    // 4. Water flowing from outside (x = 0) cannot enter the evaporating region (x = 1).
    srv.cmd("setblock 0 201 0 minecraft:water");
    srv.tick_n(30);
    assert_eq!(srv.block_name(BlockPos::new(0, 201, 0)), "minecraft:water");
    assert_eq!(srv.block_name(BlockPos::new(1, 201, 0)), "minecraft:air");
}

#[test]
fn lease_expiry_prunes_and_restores_overworld_physics() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "FluidRegD");
    srv.tp("FluidRegD", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let level = srv.server.overworld().id;
    let now = srv.server.core.tick_count;
    srv.server.worlds.levels[level.0 as usize]
        .fluid_regions
        .put(
            "uhc",
            "short",
            BlockPos::new(1, 198, -2),
            BlockPos::new(5, 210, 2),
            volcanic_rules(),
            10,
            now,
        )
        .expect("put region");

    assert_eq!(srv.server.worlds.levels[level.0 as usize].fluid_regions.len(), 1);
    srv.tick_n(15);
    assert!(
        srv.server.worlds.levels[level.0 as usize]
            .fluid_regions
            .is_empty(),
        "expired lease must be pruned automatically by empty_time_tick"
    );

    // Water now stays in place after the lease expired.
    srv.cmd("setblock 2 201 0 minecraft:water");
    srv.tick_n(15);
    assert_eq!(srv.block_name(BlockPos::new(3, 201, 0)), "minecraft:water");
}
