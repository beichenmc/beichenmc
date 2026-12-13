//! `AbstractArrow.tick` (AbstractArrow): the air drag after the move is skipped only
//! when `isInWater()` holds, and that flag is the start-of-tick value (set by the previous tick's
//! baseTick), not the position after moving. An arrow entering water on this tick still takes the
//! 0.99F air drag. Lockstep scenario `arrow_into_water`, tick 4 oracle Motion.y -0.7733775810314012;
//! before the fix ours was -0.7806844182455066 (the drag was skipped).

use beichen_testkit::TestServer;

#[test]
fn arrow_entering_water_still_takes_the_air_drag_on_that_tick() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("fill 0 201 0 6 204 6 minecraft:water");
    srv.cmd("kill @e[tag=ls]");
    let out = srv.cmd("summon minecraft:arrow 3.5 207.5 3.5 {Tags:[\"ls\"],Motion:[0.0,-0.6,0.0]}");
    assert!(out.contains("Summoned"), "{out}");
    for _ in 0..4 {
        srv.tick();
    }
    let motion = srv.cmd("data get entity @e[tag=ls,limit=1] Motion");
    assert_eq!(motion, "Arrow has the following entity data: [0.0d, -0.7733775810314012d, 0.0d]");
}

#[test]
fn fresh_embed_in_water_consumes_impact_and_splash_once() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("fill 0 201 0 6 201 6 minecraft:water");
    let out = srv.cmd("summon minecraft:arrow 3.5 204.4 3.5 {Motion:[0.0,-2.0,0.0]}");
    assert!(out.contains("Summoned"), "{out}");
    srv.tick();
    let arrow = srv.server.overworld().entities.iter()
        .find(|e| e.kind.type_name() == "minecraft:arrow").unwrap();
    let eid = arrow.eid;
    let mut expected = arrow.random.clone();
    mc_rules::projectile::arrow_hit_ground_pitch(&mut expected);
    mc_rules::projectile::water_entry_splash(&mut expected, 0.25);
    for _ in 0..2 {
        srv.tick();
        let arrow = srv.server.entity_of(eid).unwrap();
        assert!(matches!(&arrow.data, beichen_player::entity::store::EntData::Arrow { in_ground: true, .. }));
        assert_eq!(arrow.random.clone().next_u64(), expected.clone().next_u64());
    }
}

/// Oracle tick 5 (scenario `arrow_into_water`): the arrow leaves the start-of-tick water state with
/// the full velocity (`movement` is captured before the water inertia, AbstractArrow), so
/// Pos.y falls by 0.7734. Before the fix ours moved by 0.6x the velocity: Pos.y 204.37372899716837.
#[test]
fn arrow_moves_with_its_pre_water_velocity_on_the_first_water_tick() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("fill 0 201 0 6 204 6 minecraft:water");
    srv.cmd("kill @e[tag=ls]");
    let out = srv.cmd("summon minecraft:arrow 3.5 207.5 3.5 {Tags:[\"ls\"],Motion:[0.0,-0.6,0.0]}");
    assert!(out.contains("Summoned"), "{out}");
    for _ in 0..5 {
        srv.tick();
    }
    let pos = srv.cmd("data get entity @e[tag=ls,limit=1] Pos");
    assert_eq!(pos, "Arrow has the following entity data: [3.5d, 204.06437798319456d, 3.5d]");
}
