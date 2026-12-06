//! Lockstep-derived (tools/lockstep vs the vanilla oracle). Expected strings are
//! the oracle's `data get entity` output; before the fix ours differed as noted.
use beichen_testkit::TestServer;

/// `ThrowableProjectile.tick` applies gravity, then inertia (`ThrowableProjectile`):
/// the snowball's tick-1 Y is `(0.2 - 0.03) * 0.99F`. Before the fix ours was y 206.66800000190736
/// (inertia first, then gravity); the oracle prints y 206.66830000162125.
#[test]
fn throwables_apply_gravity_before_inertia() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let cases = [
        ("minecraft:snowball", "[0.5,0.2,-0.15]", "Snowball", "[0.9950000047683716d, 206.66830000162125d, 0.35149999856948855d]"),
        ("minecraft:ender_pearl", "[0.55,0.25,0.0]", "Thrown Ender Pearl", "[1.044500005245209d, 206.71780000209807d, 0.5d]"),
    ];
    for (kind, motion, name, want) in cases {
        srv.cmd("kill @e[tag=ls]");
        let out = srv.cmd(&format!("summon {kind} 0.5 206.5 0.5 {{Tags:[\"ls\"],Motion:{motion}}}"));
        assert!(out.contains("Summoned"), "{kind}: {out}");
        srv.tick();
        let pos = srv.cmd("data get entity @e[tag=ls,limit=1] Pos");
        assert_eq!(pos, format!("{name} has the following entity data: {want}"), "{kind}");
    }
}

/// Lockstep `snowball` (scenario `snowball`): the vanilla oracle removes the snowball on tick 27,
/// the tick its flight crosses the top face (y = 201) of the stone platform at x≈12.2, z≈-3.0.
/// Before the fix the clip started from the box centre and the hit came a tick late (ours was
/// still alive at y 200.89398564427316 on tick 27).
#[test]
fn snowball_hits_the_platform_on_the_tick_it_crosses_it() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("fill -15 200 -15 15 200 15 minecraft:stone");
    srv.cmd("fill -15 201 -15 15 215 15 minecraft:air");
    srv.cmd("kill @e[tag=ls]");
    let out = srv.cmd("summon minecraft:snowball 0.5 206.5 0.5 {Tags:[\"ls\"],Motion:[0.5,0.2,-0.15]}");
    assert!(out.contains("Summoned"), "{out}");
    for _ in 0..26 {
        srv.tick();
    }
    let alive = srv.cmd("data get entity @e[tag=ls,limit=1] Pos");
    assert!(alive.contains("[11.882865701027393d, 201.44735929118818d, -2.9148597103082174d]"), "tick 26: {alive}");
    srv.tick();
    let after = srv.cmd("data get entity @e[tag=ls,limit=1] Pos");
    assert_eq!(after, "No entity was found", "tick 27 must remove the snowball");
}
