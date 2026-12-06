//! `IceBlock` (`IceBlock`): the block-light melt and the break melt.
//! - `randomTick` (`IceBlock`): `getBrightness(LightLayer.BLOCK, pos)
//!   > 11 - getLightDampening()` melts the block (`melt`, : water, or
//!   air in a `water_evaporates` dimension). Block light only: ice under open
//!   sky never melts from daylight.
//! - `playerDestroy` (`IceBlock`): after a survival break the cell
//!   becomes water when the block below blocks motion or is a liquid, air
//!   otherwise. Silk touch (`#prevents_ice_melting`) skips the melt.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "IceBot";

/// Ice next to a glowstone: block light 14 at the ice (`> 11`).
const LIT: BlockPos = BlockPos::new(2, 201, 0);
/// Ice under open sky, 9 blocks from the lamp: block light 6, sky 15.
const DARK: BlockPos = BlockPos::new(12, 201, 0);
/// Break over the platform stone: melts to water.
const OVER_STONE: BlockPos = BlockPos::new(10, 201, 0);
/// Break over air (the cell below is air): nothing left behind.
const OVER_AIR: BlockPos = BlockPos::new(12, 202, 0);
/// Silk-touch break over the platform stone: no melt.
const SILK: BlockPos = BlockPos::new(14, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).block().name().to_string()
}

/// Stand beside `pos` (inside survival reach) and dig it from above.
fn dig_from_beside(srv: &mut TestServer, c: &mut FakeClient, pos: BlockPos) {
    srv.tp(N, pos.x as f64 - 1.5, 201.0, 0.5);
    c.sync(srv, 2);
    c.dig(srv, pos, 1);
    c.sync(srv, 4);
}

/// Drive the `BlockState.randomTick` dispatch once at `pos`.
fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = srv.server.overworld().world.block_state(pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

#[test]
fn ice_melts_on_block_light_only() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 3 201 0 minecraft:glowstone");
    srv.cmd("setblock 2 201 0 minecraft:ice");
    srv.cmd("setblock 12 201 0 minecraft:ice");
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // Block light 14 > 11 - 0: one random tick melts it into water.
    random_tick(&mut srv, LIT);
    assert_eq!(name_at(&srv, LIT), "minecraft:water", "lit ice melts on its random tick");

    // Sky light 15 does not count: 200 random ticks leave the ice alone.
    for _ in 0..200 {
        random_tick(&mut srv, DARK);
    }
    assert_eq!(name_at(&srv, DARK), "minecraft:ice", "sky-lit ice never melts (LightLayer.BLOCK)");
}

#[test]
fn ice_break_melts_over_a_solid_or_liquid_support_only() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 10 201 0 minecraft:ice");
    srv.cmd("setblock 12 202 0 minecraft:ice");
    c.sync(&mut srv, 2);

    // Over air first: nothing melts, the cell stays air. Broken second, it
    // would sit over the water the first break left spreading two cells away
    // (`FakeClient::dig` holds for the full survival break time), and ice over
    // a liquid DOES melt — the case would no longer be "over air".
    dig_from_beside(&mut srv, &mut c, OVER_AIR);
    assert_eq!(name_at(&srv, OVER_AIR), "minecraft:air", "ice over air leaves nothing behind");

    // Over stone: `IceBlock.playerDestroy` sets water in the freed cell.
    dig_from_beside(&mut srv, &mut c, OVER_STONE);
    assert_eq!(name_at(&srv, OVER_STONE), "minecraft:water", "ice over stone melts when broken");
}

#[test]
fn silk_touch_prevents_the_break_melt() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!("give {N} minecraft:iron_pickaxe[enchantments={{silk_touch:1}}] 1"));
    c.hold(&mut srv, "iron_pickaxe");
    srv.cmd("setblock 14 201 0 minecraft:ice");
    c.sync(&mut srv, 2);

    // `#prevents_ice_melting` = silk_touch (`prevents_ice_melting.json`).
    dig_from_beside(&mut srv, &mut c, SILK);
    assert_eq!(name_at(&srv, SILK), "minecraft:air", "silk touch keeps the cell dry");
}
