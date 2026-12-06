//! Lockstep scenario `item_in_water` (cobblestone item dropped into the pool). `ItemEntity.setFluidMovement`
//! adds the `float` literal `5.0E-4F` while the vertical speed is below 0.06 (ItemEntity).
//! Oracle tick 13 Pos.y 204.1763056036101d; before the fix ours was 2.4e-11 lower (the double 5e-4).

use beichen_testkit::{FakeClient, TestServer};

#[test]
fn item_in_water_gains_the_float_fluid_lift() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, "ItemWater");
    srv.cmd("fill -15 199 -15 15 199 15 minecraft:bedrock");
    srv.cmd("fill -15 200 -15 15 200 15 minecraft:stone");
    srv.cmd("fill -15 201 -15 15 215 15 minecraft:air");
    srv.cmd("kill @e[tag=ls]");
    srv.cmd("fill 0 201 0 6 204 6 minecraft:water");
    let out = srv.cmd("summon minecraft:item 3.5 207.5 3.5 {Tags:[\"ls\"],Item:{id:\"minecraft:cobblestone\",count:1},Motion:[0.1,0.0,0.05]}");
    assert!(out.contains("Summoned"), "{out}");
    srv.tick_n(13);
    let pos = srv.cmd("data get entity @e[tag=ls,limit=1] Pos");
    assert_eq!(pos, "Cobblestone has the following entity data: [4.654103466054481d, 204.1763056036101d, 4.07705173302724d]");
}
