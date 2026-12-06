//! `ServerExplosion.explode` (`ServerExplosion`) runs the ray pass for every interaction: the shell it
//! builds feeds `createFire` even under `KEEP`, and `TRIGGER_BLOCK` draws the same rays from `level.random`.
//!
//! The player's knockback origin is its eye and its distance is measured from its feet (`ServerExplosion`).
//! A player 0.75 blocks above the blast centre's feet line is pushed by `(1 - feetDistance / 2r)`, not the eye distance.

use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_rules::explosion::BlockInteraction;

const RUNNER: &str = "RayRunner";

/// `TNT_CALCULATOR` damage type of a plain blast.
const EXPLOSION: &str = "minecraft:explosion";

#[test]
fn keep_explosion_with_fire_lights_the_shell_and_destroys_nothing() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // The stone floor at `y = 200` is solid under the air at `y = 201`: the shell cells above it are fire candidates.
    entities::explode_at_owned(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(0.5, 202.0, 0.5),
        4.0,
        EXPLOSION,
        BlockInteraction::Keep,
        None,
        None,
        true,
    );
    assert_eq!(srv.block_name(BlockPos::new(0, 200, 0)), "minecraft:stone", "KEEP destroys no block");
    let mut fires = 0;
    for x in -4..=4 {
        for y in 201..=205 {
            for z in -4..=4 {
                if srv.block_name(BlockPos::new(x, y, z)) == "minecraft:fire" {
                    fires += 1;
                }
            }
        }
    }
    assert!(fires > 0, "a KEEP blast with fire lights the shell cells above the floor (ServerExplosion.createFire)");
}

#[test]
fn trigger_explosion_runs_the_ray_pass_on_level_random() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let before = srv.server.take_level_random(LevelId::OVERWORLD);
    srv.server.put_level_random(LevelId::OVERWORLD, before);
    entities::explode_effect(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(0.5, 202.0, 0.5),
        3.0,
        None,
        None,
        false,
        BlockInteraction::TriggerBlock,
        None,
        None,
        None,
        "minecraft:explosion_emitter",
        "minecraft:explosion",
        "minecraft:entity.generic.explode",
    );
    let after = srv.server.take_level_random(LevelId::OVERWORLD);
    let mut a = before;
    let mut b = after;
    // `ServerExplosion.calculateExplodedPositions` draws one power roll per shell ray (`ServerExplosion`), so
    // the random stream moves on and the next draws differ.
    assert_ne!(
        a.next_float().to_bits(),
        b.next_float().to_bits(),
        "a TRIGGER blast draws its ray powers from level.random"
    );
}

#[test]
fn player_knockback_is_measured_from_the_feet_and_eye() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _runner = FakeClient::connect(&mut srv, RUNNER);
    srv.player_mut(RUNNER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    // Feet on the blast's `y`, five blocks out along x; the open air between them is unobstructed, so the
    // exposure is 1 and the magnitude of the push is `1 - feetDistance / (2 * radius)`.
    srv.tp(RUNNER, 5.5, 201.0, 0.5);
    let before = srv.player(RUNNER).delta;
    let radius = 4.0_f64;
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(0.5, 201.0, 0.5),
        radius as f32,
        EXPLOSION,
        BlockInteraction::Keep,
    );
    let after = srv.player(RUNNER).delta;
    let (dx, dy, dz) = (after.x - before.x, after.y - before.y, after.z - before.z);
    let magnitude = (dx * dx + dy * dy + dz * dz).sqrt();
    let feet_distance = 5.0_f64;
    let expected = 1.0 - feet_distance / (2.0 * radius);
    assert!(
        (magnitude - expected).abs() < 1e-6,
        "knockback magnitude uses the feet distance: expected {expected}, got {magnitude}"
    );
    // The direction runs from the centre to the eye (`ServerExplosion`): up by the eye height.
    assert!(dy > 0.0, "the push is directed from the blast centre up to the player's eye");
}

/// `Creeper.explodeCreeper` uses MOB (`Creeper`): disabling griefing keeps
/// the blocks, otherwise `ServerLevel.explode` selects the mob decay rule.
#[test]
fn creeper_explosion_honors_mob_griefing_and_drop_decay() {
    fn blast(griefing: bool, decay: bool) -> (usize, i32) {
        let mut srv = TestServer::new().expect("boot");
        srv.setup_platform();
        srv.cmd(&format!("gamerule minecraft:mob_griefing {griefing}"));
        srv.cmd(&format!("gamerule minecraft:mob_explosion_drop_decay {decay}"));
        srv.cmd("fill -1 200 -1 1 200 1 minecraft:dirt");
        srv.cmd("summon minecraft:creeper 0.5 201 0.5");
        let level = LevelId::OVERWORLD;
        let creeper = srv.server.level(level).entities.eids().into_iter().find(|&eid| {
            srv.server.entity_of(eid).is_some_and(|e| e.kind.type_name() == "minecraft:creeper")
        }).expect("summoned creeper");
        srv.server.put_level_random(level, mc_random::LegacyRandomSource::new(7));
        beichen_server::gameplay::mobs::creeper::explode_creeper(&mut srv.server, creeper);
        let destroyed = (-1..=1).flat_map(|x| (-1..=1).map(move |z| BlockPos::new(x, 200, z)))
            .filter(|&pos| srv.block_name(pos) != "minecraft:dirt").count();
        let level = srv.server.level(level);
        let drops = level.entities.eids().into_iter().filter_map(|eid| {
            use beichen_server::entity::store::EntData;
            match &level.entities.get(eid)?.data {
                EntData::Item { stack, .. } if stack.item.name() == "minecraft:dirt" => Some(stack.count),
                _ => None,
            }
        }).sum();
        (destroyed, drops)
    }

    assert_eq!(blast(false, true), (0, 0));
    let (destroyed, full_drops) = blast(true, false);
    assert!(destroyed > 0);
    assert_eq!(full_drops, destroyed as i32);
    let (decayed_destroyed, decayed_drops) = blast(true, true);
    assert_eq!(decayed_destroyed, destroyed);
    assert!(decayed_drops < full_drops, "the default mob blast decays its dirt drops");
}
