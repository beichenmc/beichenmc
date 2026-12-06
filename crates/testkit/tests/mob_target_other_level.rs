//! A mob cannot hit a target that is in another level.
//!
//! Vanilla: `MeleeAttackGoal.canPerformAttack` (`MeleeAttackGoal`) needs
//! `getSensing().hasLineOfSight(target)`, and `LivingEntity.hasLineOfSight` answers `false` when
//! `target.level() != this.level()` (`LivingEntity`). A player who walks through a
//! portal is out of the reach of the zombie that was chasing them.
//!
//! The port resolves a mob's target through the level's entity lookup every tick. A player in
//! another level is not in it, and the goal used to fall back to the mob's last snapshot of that
//! player: alive, at the old position, in reach. The zombie kept swinging, and the hit landed on
//! the player wherever they were. In a UHC match that was a zombie in the lobby level hitting a
//! scattered player in the overworld (gate uhc1111c, `uhc_experimental`).

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{ChunkPos, Vec3};

const N: &str = "LevelHop";
const NETHER: LevelId = LevelId(1);

/// A stone floor with an air room above it in the Nether, around the origin. The chunk is
/// force-loaded: a level with no player in it stops ticking its mobs and unloads, and then
/// nothing could hit anyone. A pinned chunk keeps its mobs ticking with nobody there, as the UHC
/// lobby's chunks do during a match.
fn nether_floor(srv: &mut TestServer) {
    let chunk = ChunkPos::new(0, 0);
    srv.server.level_mut(NETHER).world.request_load(chunk);
    srv.tick_until(
        "the nether chunk is resident",
        beichen_testkit::IO_WAIT_TICKS,
        |s| s.level(NETHER).world.chunks.contains_key(&chunk),
    );
    let out = srv.cmd("execute in minecraft:the_nether run forceload add 0 0 15 15");
    assert!(
        !out.contains("Failed") && !out.contains("Unknown"),
        "forceload: {out}"
    );
    for cmd in [
        "execute in minecraft:the_nether run fill 0 100 0 15 100 15 minecraft:stone",
        "execute in minecraft:the_nether run fill 0 101 0 15 116 15 minecraft:air",
    ] {
        let out = srv.cmd(cmd);
        assert!(
            out.contains("filled"),
            "nether floor must land: {cmd} -> {out}"
        );
    }
}

fn level_of(srv: &TestServer) -> LevelId {
    srv.player(N).level
}

#[test]
fn a_zombie_stops_hitting_a_player_who_left_its_level() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("difficulty normal");
    // No natural spawns (nothing else may hurt the player) and no regeneration (the health read
    // below must not move on its own).
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("gamerule natural_regeneration false");
    nether_floor(&mut srv);

    // The player and a zombie two blocks apart in the Nether: the zombie targets and hits.
    let eid = srv.eid(N);
    srv.server
        .change_level(eid, NETHER, Vec3::new(2.5, 101.0, 2.5), 0.0, 0.0);
    c.sync(&mut srv, 10);
    assert_eq!(level_of(&srv), NETHER, "the player stands in the Nether");
    srv.cmd("execute in minecraft:the_nether run summon minecraft:zombie 4.5 101 2.5 {}");
    let full = srv.health(N);
    let mut hit = false;
    for _ in 0..400 {
        c.sync(&mut srv, 1);
        if srv.health(N) < full {
            hit = true;
            break;
        }
    }
    assert!(
        hit,
        "control: the zombie reaches and hits the player while both are in the Nether"
    );

    // The player leaves for the overworld. The zombie stays where it is.
    srv.server.change_level(
        eid,
        LevelId::OVERWORLD,
        Vec3::new(0.5, 201.0, 0.5),
        0.0,
        0.0,
    );
    c.sync(&mut srv, 5);
    assert_eq!(
        level_of(&srv),
        LevelId::OVERWORLD,
        "the player is back in the overworld"
    );
    let after_leaving = srv.health(N);
    assert!(after_leaving > 0.0, "the player left alive");

    // Ten seconds: a zombie swings once a second.
    c.sync(&mut srv, 200);
    assert_eq!(
        srv.health(N),
        after_leaving,
        "a zombie in the Nether does not hurt a player in the overworld"
    );
    let zombies = srv
        .server
        .level(NETHER)
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:zombie")
        .count();
    assert_eq!(
        zombies, 1,
        "the zombie is still there, so the silence is not its absence"
    );
}
