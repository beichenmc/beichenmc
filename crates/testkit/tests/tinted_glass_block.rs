//! `TintedGlassBlock`
//! (`TintedGlassBlock`) over
//! `TransparentBlock`: `propagatesSkylightDown = false` and
//! `getLightDampening = 15` — the pane stops every light layer,
//! unlike clear glass (dampening 0, skylight propagating).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::light::LightData;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, "TintedBot");
    srv.tp("TintedBot", 0.5, 201.0, 0.5);
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

/// `(block, sky)` light at `pos` — the same rows `LevelLightEngine
/// .getRawBrightness` reads (`LevelLightEngine`).
fn light_at(srv: &TestServer, pos: BlockPos) -> (i32, i32) {
    let world = &srv.server.overworld().world;
    let lc = world.chunk(ChunkPos::new(pos.x >> 4, pos.z >> 4)).expect("resident chunk");
    let idx = lc.chunk.light_index(pos.y >> 4).expect("light row");
    let layer = lc.chunk.light_for(idx);
    let get = |l: &LightData| match l {
        LightData::Absent => -1,
        l => l.get((pos.x & 15) as usize, (pos.y & 15) as usize, (pos.z & 15) as usize) as i32,
    };
    (get(&layer.block), get(&layer.sky))
}

/// A sealed 3x3x3 stone shell around the read cell `(x, 200, 0)` with the
/// pane at `(x, 201, 0)` (the top-center cell — the one light path in) and
/// the read cell open.
fn box_around(srv: &mut TestServer, x: i32, pane: &str) {
    for xx in x - 1..=x + 1 {
        for yy in 199..=201 {
            for zz in -1..=1 {
                set(srv, BlockPos::new(xx, yy, zz), named("minecraft:stone"));
            }
        }
    }
    set(srv, BlockPos::new(x, 200, 0), BlockState::AIR);
    set(srv, BlockPos::new(x, 201, 0), named(pane));
}

#[test]
fn tinted_glass_stops_both_light_layers_while_clear_glass_lets_them_through() {
    let (mut srv, _c) = boot();
    box_around(&mut srv, 2, "minecraft:tinted_glass");
    box_around(&mut srv, 6, "minecraft:glass");
    box_around(&mut srv, 10, "minecraft:air");
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);

    // Sky light from above: the tinted pane damps the full 15 to 0
    // (`getLightDampening = 15`, `TintedGlassBlock`) and does
    // not propagate; clear glass and air pass the sky through.
    assert_eq!(light_at(&srv, BlockPos::new(2, 200, 0)).1, 0, "tinted glass blocks the sky");
    assert_eq!(light_at(&srv, BlockPos::new(6, 200, 0)).1, 15, "clear glass passes the sky");
    assert_eq!(light_at(&srv, BlockPos::new(10, 200, 0)).1, 15, "open air passes the sky");

    // Block light from a glowstone in the light path: dampened to 0 by the
    // tinted pane, one level per transparent block for the clear one.
    for x in [2, 6, 10] {
        set(&mut srv, BlockPos::new(x, 202, 0), named("minecraft:glowstone"));
    }
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    assert_eq!(light_at(&srv, BlockPos::new(2, 200, 0)).0, 0, "tinted glass blocks the glowstone");
    assert_eq!(light_at(&srv, BlockPos::new(6, 200, 0)).0, 13, "clear glass passes it (one dim per cell, like air)");
    assert_eq!(light_at(&srv, BlockPos::new(10, 200, 0)).0, 13, "open air the same two cells down");

    // The extracted physics rows mirror the class overrides.
    let t = named("minecraft:tinted_glass");
    assert_eq!(t.physics().light_dampening, 15, "the data row carries the dampening");
    assert!(!t.physics().propagates_skylight_down, "and the skylight flag");
    let g = named("minecraft:glass");
    assert_eq!(g.physics().light_dampening, 0, "clear glass damps nothing");
}
