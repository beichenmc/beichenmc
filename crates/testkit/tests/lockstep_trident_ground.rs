//! `AbstractArrow.onHitBlock` backs the arrow (and trident) off by `0.05` along `Math.signum` of
//! the pre-hit motion (AbstractArrow). `Math.signum(±0.0)` is the zero itself, so a
//! trident with Motion.z of zero stays at its z. Lockstep scenario `trident`, tick 23: oracle
//! Pos z 0.5. Before the fix ours was 0.44999999925494194 (Rust's `signum(-0.0)` is -1.0).

use beichen_testkit::TestServer;

#[test]
fn trident_landing_keeps_zero_motion_axes_in_place() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("kill @e[tag=ls]");
    let out = srv.cmd("summon minecraft:trident 0.5 206.5 0.5 {Tags:[\"ls\"],Motion:[0.5,0.3,0.0]}");
    assert!(out.contains("Summoned"), "{out}");
    for _ in 0..23 {
        srv.tick();
    }
    let pos = srv.cmd("data get entity @e[tag=ls,limit=1] Pos");
    assert_eq!(pos, "Trident has the following entity data: [10.707635263641055d, 201.05000000074506d, 0.5d]");
}
