//! `AbstractHurtingProjectile.readAdditionalSaveData` defaults `acceleration_power` to 0.1
//! (AbstractHurtingProjectile), so a wind charge loaded from NBT accelerates by 0.1 along
//! its motion each tick (`applyInertia`, AbstractHurtingProjectile). Lockstep scenario
//! `wind_charge`, oracle tick 3 Pos.x 2.0; before the fix ours moved at a constant 0.3 (Pos.x 1.4).

use beichen_testkit::TestServer;

#[test]
fn nbt_loaded_wind_charge_accelerates_along_its_motion() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("kill @e[tag=ls]");
    let out = srv.cmd("summon minecraft:wind_charge 0.5 206.5 0.5 {Tags:[\"ls\"],Motion:[0.3,0.0,0.0]}");
    assert!(out.contains("Summoned"), "{out}");
    for _ in 0..3 {
        srv.tick();
    }
    let pos = srv.cmd("data get entity @e[tag=ls,limit=1] Pos");
    assert_eq!(pos, "Wind Charge has the following entity data: [2.0d, 206.5d, 0.5d]");
}
