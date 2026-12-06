//! Arrow drag uses vanilla's float `INERTIA = 0.99F` widened to double
//! (`AbstractArrow`, `getInertia`). The lockstep run against
//! the vanilla oracle (tools/lockstep, scenario `arrow`, 40 ticks, identical
//! after the fix) gave the tick-1 strings below. Before the fix our tick-1
//! Motion was `[0.4455d, 0.247d, 0.099d]` (`0.99` as an f64), not the widened
//! `0.9900000095367432` the oracle prints.

use beichen_testkit::TestServer;

#[test]
fn arrow_drag_is_the_widened_float_inertia() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("kill @e[tag=ls]");
    // Scenario `arrow` (tools/lockstep/scenarios/arrow.json).
    let out = srv.cmd("summon minecraft:arrow 0.5 206.5 0.5 {Tags:[\"ls\"],Motion:[0.45,0.3,0.1]}");
    assert!(out.contains("Summoned"), "{out}");
    srv.tick();
    let motion = srv.cmd("data get entity @e[tag=ls,limit=1] Motion");
    assert_eq!(motion, "Arrow has the following entity data: [0.4455000042915344d, 0.24700000286102297d, 0.09900000095367432d]", "{motion}");
}
