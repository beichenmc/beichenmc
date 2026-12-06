//! Lockstep-derived (tools/lockstep vs the vanilla oracle). Expected strings are
//! the oracle's `data get entity` output; before the fix ours differed as noted.
use beichen_testkit::TestServer;

/// `PrimedTnt.tick` → `Entity.move` → `restituteMovementAfterCollisions`: a vertical clip below
/// restitution 0 zeroes Y, so the on-ground `* -0.5` acts on 0 (oracle Motion.y 0.0 at tick 24).
/// Before the fix ours bounced the pre-collision speed to y 0.2995627767417094.
#[test]
fn tnt_lands_without_bouncing_its_pre_collision_speed() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("kill @e[tag=ls]");
    let out = srv.cmd("summon minecraft:tnt 0.5 206.0 0.5 {Tags:[\"ls\"],fuse:200s,Motion:[0.2,0.25,-0.1]}");
    assert!(out.contains("Summoned"), "{out}");
    for _ in 0..24 {
        srv.tick();
    }
    let motion = srv.cmd("data get entity @e[tag=ls,limit=1] Motion");
    assert_eq!(motion, "Primed TNT has the following entity data: [0.08620928738011832d, 0.0d, -0.04310464369005916d]");
}

/// `ItemEntity` on ice (scenario `item_on_ice`): after landing, Motion.y is 0.0 in the oracle at
/// tick 4; before the fix ours bounced to 0.07607920686438606.
#[test]
fn item_on_ice_lands_without_bouncing_its_pre_collision_speed() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("kill @e[tag=ls]");
    srv.cmd("fill -15 200 -15 15 200 15 minecraft:ice");
    let out = srv.cmd("summon minecraft:item 0.5 201.25 0.5 {Tags:[\"ls\"],Item:{id:\"minecraft:snowball\",count:1},Motion:[0.4,0.0,0.15]}");
    assert!(out.contains("Summoned"), "{out}");
    for _ in 0..4 {
        srv.tick();
    }
    let motion = srv.cmd("data get entity @e[tag=ls,limit=1] Motion");
    assert_eq!(motion, "Snowball has the following entity data: [0.3615683567419408d, 0.0d, 0.1355881337782278d]");
}

/// `ExperienceOrb.tick` (`ExperienceOrb`): `move()` zeroes the blocked vertical
/// speed (`Entity.restituteMovementAfterCollisions`), so a landed orb stays at Motion.y 0.0.
/// Oracle (scenario `experience_orb`, tick 37): `[0.0d, 0.0d, 0.0d]`. Before the fix ours kept
/// `[0.0d, -0.004705145958367741d, 0.0d]`.
#[test]
fn experience_orb_rests_with_zero_vertical_speed() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("kill @e[tag=ls]");
    let out = srv.cmd("summon minecraft:experience_orb 0.5 206.5 0.5 {Tags:[\"ls\"],Value:7s}");
    assert!(out.contains("Summoned"), "{out}");
    for _ in 0..37 {
        srv.tick();
    }
    let motion = srv.cmd("data get entity @e[tag=ls,limit=1] Motion");
    assert_eq!(motion, "Experience Orb has the following entity data: [0.0d, 0.0d, 0.0d]");
}

/// A hard landing bounces the orb: `verticalCollisionBelow && fallSpeed < -getGravity()` sets
/// Motion.y to `-fallSpeed * 0.4` (`ExperienceOrb`). Oracle, scenario
/// `experience_orb`, tick 20: Motion.y 0.19943525122141761. Before the fix ours printed 0.0.
#[test]
fn experience_orb_bounces_on_a_hard_landing() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("kill @e[tag=ls]");
    let out = srv.cmd("summon minecraft:experience_orb 0.5 206.5 0.5 {Tags:[\"ls\"],Value:7s}");
    assert!(out.contains("Summoned"), "{out}");
    for _ in 0..20 {
        srv.tick();
    }
    let motion = srv.cmd("data get entity @e[tag=ls,limit=1] Motion");
    assert_eq!(motion, "Experience Orb has the following entity data: [0.0d, 0.19943525122141761d, 0.0d]");
}
