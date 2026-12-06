//! An attack packet cannot reach an entity in another dimension.
//!
//! Vanilla: `ServerGamePacketListenerImpl.handleAttack` (`ServerGamePacketListenerImpl`)
//! resolves its target with `level.getEntityOrPart(packet.entityId())` in the player's own level
//! . An id from another level is not found, so the packet does nothing: no damage, no
//! `EntityAttackEvent`, no projectile deflection.
//!
//! The port resolved the target through the global entity lookup (`Server::entity_of`), so a player
//! in the Nether hit a zombie, or deflected a fireball, that stood at the same xyz in the Overworld.
//! The same-level controls below show the fixtures do land when the levels match.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::combat;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const A: &str = "CrossDimA";
const NETHER: LevelId = LevelId(1);
/// The shared xyz of the cross-level pair (feet position in both levels).
const SPOT: (f64, f64, f64) = (2.5, 101.0, 2.5);
/// The overworld platform's feet height (`setup_platform`).
const PLATFORM_Y: f64 = 201.0;

/// A stone floor with an air room above it in the Nether, around the origin. The chunk is
/// force-loaded so the level stays ticked and resident while the player is there (the same set-up
/// as `mob_target_other_level.rs`).
fn nether_floor(srv: &mut TestServer) {
    let chunk = mc_data::math::ChunkPos::new(0, 0);
    srv.server.level_mut(NETHER).world.request_load(chunk);
    srv.tick_until("the nether chunk is resident", beichen_testkit::IO_WAIT_TICKS, |s| {
        s.level(NETHER).world.chunks.contains_key(&chunk)
    });
    let out = srv.cmd("execute in minecraft:the_nether run forceload add 0 0 15 15");
    assert!(!out.contains("Failed") && !out.contains("Unknown"), "forceload: {out}");
    for cmd in [
        "execute in minecraft:the_nether run fill 0 100 0 15 100 15 minecraft:stone",
        "execute in minecraft:the_nether run fill 0 101 0 15 116 15 minecraft:air",
    ] {
        let out = srv.cmd(cmd);
        assert!(out.contains("filled"), "nether floor must land: {cmd} -> {out}");
    }
}

/// A survival attacker on the overworld platform, with the spawner off so nothing else hurts or
/// moves the fixtures.
fn boot() -> (TestServer, FakeClient, i32) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, A);
    srv.tp(A, 0.5, PLATFORM_Y, 0.5);
    srv.player_mut(A).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("gamerule natural_regeneration false");
    c.sync(&mut srv, 2);
    let eid = srv.eid(A);
    (srv, c, eid)
}

fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.health,
        _ => panic!("zombie {eid} is not a mob"),
    }
}

/// A full-strength, grounded swing from `attacker` at `target`, through the same handler the
/// Attack packet calls, with no server tick in between.
fn swing(srv: &mut TestServer, attacker: i32, target: i32) {
    {
        let p = srv.server.players.players.get_mut(&attacker).expect("attacker");
        p.attack_strength_ticks = 100;
        p.y_rot = -90.0;
        p.x_rot = 0.0;
        p.on_ground = true;
        p.delta = Vec3::default();
    }
    combat::handle_attack(&mut srv.server, attacker, target);
}

/// Control: an attacker and a zombie in the same level, the zombie in reach, takes the hit.
#[test]
fn control_a_zombie_in_the_same_level_takes_the_hit() {
    let (mut srv, _c, eid) = boot();
    let zombie = srv.summon("minecraft:zombie", 1.5, PLATFORM_Y, 0.5, "{NoAI:1b}");
    let before = mob_health(&srv, zombie);

    swing(&mut srv, eid, zombie);

    assert!(mob_health(&srv, zombie) < before, "the same-level hit lands");
}

/// A player in the Nether cannot hit a zombie that stands in the Overworld at the same xyz.
#[test]
fn a_player_in_the_nether_cannot_hit_an_overworld_zombie_at_the_same_xyz() {
    let (mut srv, mut c, eid) = boot();
    nether_floor(&mut srv);
    let zombie = srv.summon("minecraft:zombie", SPOT.0, SPOT.1, SPOT.2, "{NoAI:1b}");
    srv.server
        .change_level(eid, NETHER, Vec3::new(SPOT.0, SPOT.1, SPOT.2), 0.0, 0.0);
    c.sync(&mut srv, 10);
    assert_eq!(srv.player(A).level, NETHER, "the player stands in the Nether");
    let before = mob_health(&srv, zombie);

    swing(&mut srv, eid, zombie);

    assert_eq!(
        mob_health(&srv, zombie),
        before,
        "an id from another level is not found: no damage"
    );
}

/// A player in the Nether cannot deflect a fireball that floats in the Overworld at the same xyz,
/// and the same player deflects it once back in the Overworld (the control).
#[test]
fn a_player_in_the_nether_cannot_deflect_an_overworld_fireball_at_the_same_xyz() {
    let (mut srv, mut c, eid) = boot();
    nether_floor(&mut srv);
    let fireball = srv.summon("minecraft:fireball", SPOT.0, SPOT.1, SPOT.2, "{}");
    let vel = |srv: &TestServer| srv.server.entity_of(fireball).expect("fireball").vel;
    let still = vel(&srv);

    srv.server
        .change_level(eid, NETHER, Vec3::new(SPOT.0, SPOT.1, SPOT.2), 0.0, 0.0);
    c.sync(&mut srv, 10);
    assert_eq!(srv.player(A).level, NETHER, "the player stands in the Nether");
    swing(&mut srv, eid, fireball);
    let after_cross = vel(&srv);
    assert_eq!(
        (after_cross.x, after_cross.y, after_cross.z),
        (still.x, still.y, still.z),
        "no deflection across levels"
    );

    srv.server
        .change_level(eid, LevelId::OVERWORLD, Vec3::new(SPOT.0, SPOT.1, SPOT.2), 0.0, 0.0);
    c.sync(&mut srv, 10);
    assert_eq!(srv.player(A).level, LevelId::OVERWORLD, "back in the Overworld");
    swing(&mut srv, eid, fireball);
    let deflected = vel(&srv);
    assert_ne!(
        (deflected.x, deflected.y, deflected.z),
        (still.x, still.y, still.z),
        "control: the same-level swing deflects the fireball"
    );
}
