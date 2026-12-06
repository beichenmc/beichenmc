//! `ServerExplosion.hurtEntities` reaches an `EndCrystal` (`EndCrystal` overrides neither `ignoreExplosion`
//! (`Entity`) nor `push`), and `EndCrystal.hurtServer` (`EndCrystal`) removes it
//! without a second blast when the damage source is an explosion (`!source.is(DamageTypeTags.IS_EXPLOSION)`
//! guards the `level.explode` call, `EndCrystal`). A crystal caught in a blast is therefore
//! destroyed, and it does not chain-detonate.
//!
//! The chain is what this test pins: a zombie outside the first blast's reach (`2 * radius`) but inside the
//! reach of a crystal-owned blast (radius 6) must not be knocked back, because no second blast happens.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, Vec3};
use mc_rules::damage::DamageSource;
use mc_rules::explosion::BlockInteraction;

fn centre() -> Vec3 {
    Vec3::new(0.5, 201.0, 0.5)
}

/// A dirt field around the crystal's 6-block blast, exploded by a
/// non-explosion hit: `(destroyed dirt blocks, dirt items dropped)`.
fn crystal_blast(decay: bool) -> (usize, usize) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    if !decay {
        let out = srv.cmd("gamerule block_explosion_drop_decay false");
        assert!(
            !out.contains("rror") && !out.contains("Unknown"),
            "gamerule write failed: {out}"
        );
        assert!(
            !beichen_world::gamerules::get_bool(
                &srv.server.core.gamerules,
                beichen_world::gamerules::rules::BLOCK_EXPLOSION_DROP_DECAY,
            ),
            "the rule must read back false: {out}"
        );
    }
    // The field spans the whole 6-block blast (`radius * (0.7..1.3)` reaches
    // 7.8) and stays inside the force-loaded platform (`setup_platform`).
    srv.cmd("fill -8 201 -8 8 211 8 minecraft:dirt");
    assert_eq!(
        srv.block_name(BlockPos::new(0, 201, 0)),
        "minecraft:dirt",
        "the field must be in place"
    );
    let crystal = srv.summon_plain("minecraft:end_crystal", 0.5, 206.0, 0.5);
    assert!(
        matches!(
            srv.server.entity_of(crystal).map(|e| &e.data),
            Some(EntData::Crystal { .. })
        ),
        "the crystal must be summonable"
    );
    // `minecraft:player_attack` is not in `#minecraft:is_explosion`, so
    // `EndCrystal.hurtServer` takes the blast branch (`EndCrystal`).
    let src = DamageSource {
        ty: mc_rules::damage::damage_type("minecraft:player_attack").expect("player_attack"),
        causing: None,
        direct: None,
        source_position: None,
        direct_position: None,
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: true,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    };
    assert!(
        beichen_server::gameplay::mobs::crystal::hurt_crystal(
            &mut srv.server,
            crystal,
            &src,
            1.0,
            None
        ),
        "a non-invulnerable crystal is one-hit (`EndCrystal`)"
    );
    let mut destroyed = 0;
    for x in -8..=8 {
        for y in 201..=211 {
            for z in -8..=8 {
                if srv
                    .server
                    .overworld()
                    .world
                    .block_state(BlockPos::new(x, y, z))
                    .is_air()
                {
                    destroyed += 1;
                }
            }
        }
    }
    let dropped: i32 = srv
        .item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == "minecraft:dirt" => {
                Some(stack.count)
            }
            _ => None,
        })
        .sum();
    (destroyed, dropped as usize)
}

/// `EndCrystal.hurtServer` explodes with `Level.ExplosionInteraction.BLOCK`
/// (`EndCrystal`), which `Level.explode` maps to
/// `getDestroyType(GameRules.BLOCK_EXPLOSION_DROP_DECAY)`
/// (`ServerLevel`, default `true` at
/// `GameRules`): with the rule on every destroyed block rolls the
/// `1 / radius` decay drop (`ExplosionCondition`), with it off every block
/// drops. The crystal used to hardcode `DESTROY_WITH_DECAY`.
#[test]
fn end_crystal_blast_honors_block_explosion_drop_decay() {
    let (destroyed, dropped) = crystal_blast(false);
    assert!(
        destroyed > 100,
        "the blast must actually destroy the field (it destroyed {destroyed})"
    );
    assert_eq!(
        dropped, destroyed,
        "`block_explosion_drop_decay false` must drop every destroyed dirt block"
    );
    let (destroyed, dropped) = crystal_blast(true);
    assert!(
        destroyed > 100,
        "the blast must actually destroy the field (it destroyed {destroyed})"
    );
    assert!(
        dropped > 0 && dropped < destroyed,
        "with the vanilla default (`true`) the decayed drops must be a strict subset (dropped {dropped} of {destroyed})"
    );
}

fn zombie_vel_x(srv: &TestServer, eid: i32) -> f64 {
    srv.server.entity_of(eid).expect("zombie is alive").vel.x
}

fn crystal_gone(srv: &TestServer, eid: i32) -> bool {
    srv.server.entity_of(eid).is_none_or(|e| e.removed)
}

#[test]
fn end_crystal_in_a_blast_is_destroyed_without_chain_detonation() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // The crystal is 5 blocks from the centre: inside a radius-4 blast (reach `2 * 4 = 8`).
    let crystal = srv.summon_plain("minecraft:end_crystal", 5.5, 201.0, 0.5);
    // The zombie is 10 blocks from the centre (outside reach) and 5 from the crystal (inside a radius-6 blast
    // centred on it). `NoAI` keeps it still, so its velocity only changes through an explosion.
    let zombie = srv.summon("minecraft:zombie", 10.5, 201.0, 0.5, "{NoAI:1b}");
    assert!(matches!(
        srv.server.entity_of(crystal).map(|e| &e.data),
        Some(EntData::Crystal { .. })
    ));
    let before = zombie_vel_x(&srv, zombie);
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
    );
    assert!(
        crystal_gone(&srv, crystal),
        "the crystal inside the blast must be destroyed (`EndCrystal.hurtServer`, EndCrystal)"
    );
    assert_eq!(
        zombie_vel_x(&srv, zombie),
        before,
        "a crystal caught in an explosion must not detonate a second one (EndCrystal)"
    );
}
