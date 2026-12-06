//! Lockstep scenario `boat` (oak boat dropped into a 4-deep water pool), oracle tick 8 Pos.y.
//! `AbstractBoat.checkInWater` and `getWaterLevelAbove` build their water height as a `float`
//! (`float height = y + fluidState.getHeight(...)`, AbstractBoat; `float getWaterLevelAbove`,
//! AbstractBoat), so the buoyancy `(waterLevel - getY()) / getBbHeight()` on tick 8 sees the
//! f32-rounded level. Before the fix ours kept the level in f64 and ended 2.8e-7 off in y.

use beichen_testkit::{FakeClient, TestServer};

#[test]
fn boat_buoyancy_uses_the_float_water_level() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, "BoatBuoy");
    srv.cmd("fill -15 199 -15 15 199 15 minecraft:bedrock");
    srv.cmd("fill -15 200 -15 15 200 15 minecraft:stone");
    srv.cmd("fill -15 201 -15 15 215 15 minecraft:air");
    srv.cmd("kill @e[tag=ls]");
    srv.cmd("fill 0 201 0 6 204 6 minecraft:water");
    let out = srv.cmd("summon minecraft:oak_boat 3.5 205.5 3.5 {Tags:[\"ls\"]}");
    assert!(out.contains("Summoned"), "{out}");
    srv.tick_n(8);
    let pos = srv.cmd("data get entity @e[tag=ls,limit=1] Pos");
    assert_eq!(pos, "Oak Boat has the following entity data: [3.5d, 204.53724957932693d, 3.5d]");
}
