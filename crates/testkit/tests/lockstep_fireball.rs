//! `AbstractHurtingProjectile.getInertia()` returns the `float` 0.95F (AbstractHurtingProjectile:
//! 155-156), so the inertia enters the double arithmetic as `0.9499999880790710`. Lockstep scenario
//! `fireball` (Motion [0.2,0,0.1]), oracle tick 1 Pos. Before the fix ours used 0.95 as a double and
//! was 3.4e-9 off in x and 1.1e-9 off in z.

use beichen_testkit::TestServer;

#[test]
fn fireball_inertia_is_the_widened_float() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("kill @e[tag=ls]");
    let out = srv.cmd("summon minecraft:fireball 0.5 206.5 0.5 {Tags:[\"ls\"],Motion:[0.2,0.0,0.1]}");
    assert!(out.contains("Summoned"), "{out}");
    srv.tick();
    let pos = srv.cmd("data get entity @e[tag=ls,limit=1] Pos");
    assert_eq!(pos, "Fireball has the following entity data: [0.7749705796945658d, 206.5d, 0.6374852898472829d]");
}
