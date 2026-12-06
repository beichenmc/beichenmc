//! Ranged mob attacks must reach a PLAYER target.
//!
//! A player lives outside the port's entity store, so a ranged attack that
//! resolves its target through `Server::entity_of` alone takes a silent no-op
//! path for every player. The witch's was the live bug: a witch targeting a
//! player threw no potion at all, and harming/poison/slowness/weakness are
//! exactly the UHC danger the throw exists for
//! (`Witch.performRangedAttack`, `Witch`).
//!
//! This file drives one real ranged attack per family at a genuine player
//! target and asserts the family's observable effect (a spawned projectile
//! and/or damage).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::LevelId;
use mc_data::math::Vec3;

const N: &str = "RangedTarget";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    srv.wait_client_loaded(N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // Survival on full health so the damage observables are real.
    {
        let p = srv.player_mut(N);
        p.gamemode = beichen_player::GAMEMODE_SURVIVAL;
        p.health = 20.0;
        p.dead = false;
        p.waiting_for_respawn = false;
    }
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Live entities of one kind (the summon diff is not needed here: the
/// assertions count the projectile the attack spawns).
fn count(srv: &TestServer, type_name: &str) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == type_name)
        .count()
}

/// `/summon` a mob 8 blocks from the player and return its eid.
fn summon(srv: &mut TestServer, kind: &str, x: f64, z: f64) -> i32 {
    // The plain form is deliberate: these tests read finalizeSpawn's
    // deterministic gear (a skeleton's bow, a pillager's crossbow).
    srv.summon(kind, x, 201.0, z, "")
}

/// `Witch.performRangedAttack` (`Witch`) against a PLAYER: the
/// throw spawns a splash potion and its splash damages the player.
#[test]
fn a_witch_throws_a_potion_at_a_player() {
    let (mut srv, mut c) = boot();
    let player = srv.eid(N);
    let witch = summon(&mut srv, "minecraft:witch", 8.0, 0.5);
    srv.tick_n(2);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).health > 0.0, "the player is alive");
    let potions_before = count(&srv, "minecraft:splash_potion");

    // The AI action the `WitchAttackGoal` pushes (`AiAction::ThrowPotion`).
    mobs::witch::throw_potion(&mut srv.server, witch, player);
    assert_eq!(
        count(&srv, "minecraft:splash_potion"),
        potions_before + 1,
        "the witch threw a splash potion at the player (previously a no-op)"
    );
    // The potion must be owned by the witch and aimed at the player, not
    // dropped at the witch's feet.
    let potion = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:splash_potion")
        .map(|e| (e.eid, e.pos, e.owner))
        .next()
        .expect("the potion entity");
    assert_eq!(potion.2, Some(witch), "the witch owns the potion");
    assert!(
        potion.1.x > 0.5,
        "the potion flies toward the player (x {} > 0.5)",
        potion.1.x
    );
    // Let the throw land: the splash applies its effect to the player.
    for _ in 0..80 {
        c.sync(&mut srv, 1);
        if srv.player(N).health < 20.0
            || srv
                .player(N)
                .effects
                .values()
                .any(|e| {
                    matches!(
                        e.effect_data().name,
                        "minecraft:poison" | "minecraft:slowness" | "minecraft:weakness" | "minecraft:harming"
                    )
                })
        {
            break;
        }
    }
    let hit = srv.player(N).health < 20.0
        || srv.player(N).effects.values().any(|e| {
            matches!(
                e.effect_data().name,
                "minecraft:poison" | "minecraft:slowness" | "minecraft:weakness" | "minecraft:harming"
            )
        });
    assert!(
        hit,
        "the potion's splash reaches the player (health {}, effects {:?})",
        srv.player(N).health,
        srv.player(N)
            .effects
            .values()
            .map(|e| e.effect_data().name)
            .collect::<Vec<_>>()
    );
}

/// Skeleton/Stray/Bogged arrows: `AbstractSkeleton.performRangedAttack` →
/// `Mob.getArrow`. The port resolves the target through
/// `resolve_entity_ref`, which covers players.
#[test]
fn a_skeleton_shoots_an_arrow_at_a_player() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let skeleton = summon(&mut srv, "minecraft:skeleton", 8.0, 0.5);
    srv.tick_n(2);
    let before = count(&srv, "minecraft:arrow");
    mobs::shoot_arrow(&mut srv.server, skeleton, player, 1.0);
    assert_eq!(
        count(&srv, "minecraft:arrow"),
        before + 1,
        "the skeleton loosed an arrow at the player"
    );
}

/// Pillager crossbow: `Pillager.performCrossbowAttack`.
#[test]
fn a_pillager_fires_a_crossbow_bolt_at_a_player() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let pillager = summon(&mut srv, "minecraft:pillager", 8.0, 0.5);
    srv.tick_n(2);
    let before = count(&srv, "minecraft:arrow");
    mobs::illager::shoot_crossbow(&mut srv.server, pillager, player);
    assert_eq!(
        count(&srv, "minecraft:arrow"),
        before + 1,
        "the pillager fired a bolt at the player"
    );
}

/// Snow golem: `SnowGolem.performRangedAttack`.
#[test]
fn a_snow_golem_throws_a_snowball_at_a_player() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let golem = summon(&mut srv, "minecraft:snow_golem", 8.0, 0.5);
    srv.tick_n(2);
    let before = count(&srv, "minecraft:snowball");
    mobs::snowgolem::throw_snowball(&mut srv.server, golem, player);
    assert_eq!(
        count(&srv, "minecraft:snowball"),
        before + 1,
        "the snow golem threw a snowball at the player"
    );
}

/// Llama spit: `Llama.performRangedAttack` (`Llama`).
#[test]
fn a_llama_spits_at_a_player() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let llama = summon(&mut srv, "minecraft:llama", 8.0, 0.5);
    srv.tick_n(2);
    let before = count(&srv, "minecraft:llama_spit");
    mobs::horse::spit_at(&mut srv.server, llama, player);
    assert_eq!(
        count(&srv, "minecraft:llama_spit"),
        before + 1,
        "the llama spat at the player"
    );
}

/// Drowned trident: `Drowned.performRangedAttack`.
#[test]
fn a_drowned_throws_a_trident_at_a_player() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let drowned = summon(&mut srv, "minecraft:drowned", 8.0, 0.5);
    srv.tick_n(2);
    let before = count(&srv, "minecraft:trident");
    mobs::throw_trident(&mut srv.server, drowned, player);
    assert_eq!(
        count(&srv, "minecraft:trident"),
        before + 1,
        "the drowned threw a trident at the player"
    );
}

/// Shulker bullet: `Shulker.ShulkerAttackGoal`'s shot, whose
/// `selectNextMoveDirection` already reads players.
#[test]
fn a_shulker_shoots_a_bullet_at_a_player() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let shulker = summon(&mut srv, "minecraft:shulker", 8.0, 0.5);
    srv.tick_n(2);
    let before = count(&srv, "minecraft:shulker_bullet");
    mobs::shulker::shoot_bullet(&mut srv.server, shulker, player);
    assert_eq!(
        count(&srv, "minecraft:shulker_bullet"),
        before + 1,
        "the shulker fired a bullet at the player"
    );
    // The bullet records the player as its homing target.
    let target = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:shulker_bullet")
        .map(|e| match &e.data {
            EntData::ShulkerBullet { target, .. } => *target,
            _ => None,
        })
        .flatten();
    assert_eq!(
        target,
        Some(player),
        "the bullet homes on the player (`ShulkerBullet.target`)"
    );
    let _ = Vec3::ZERO;
    let _ = LevelId::OVERWORLD;
}

/// Blaze: `BlazeAttackGoal` builds the shot from a DIRECTION it aimed at its
/// target (`Blaze`), so there is no target eid to resolve — the
/// audit case that proves the family is not affected by the `entity_of` gap.
#[test]
fn a_blaze_fires_a_small_fireball_along_its_aim() {
    let (mut srv, _c) = boot();
    let blaze = summon(&mut srv, "minecraft:blaze", 8.0, 0.5);
    srv.tick_n(2);
    let before = count(&srv, "minecraft:small_fireball");
    // The goal hands over the normalized direction to the player, so the port
    // needs no target lookup for the player case.
    let dir = Vec3::new(-1.0, 0.0, 0.0);
    mobs::nether::shoot_small_fireball(&mut srv.server, blaze, dir);
    assert_eq!(
        count(&srv, "minecraft:small_fireball"),
        before + 1,
        "the blaze fired a small fireball"
    );
}

/// Ghast: `GhastShootFireballGoal` also shoots along a direction
/// (`Ghast`) — same audit result as the blaze.
#[test]
fn a_ghast_fires_a_large_fireball() {
    let (mut srv, _c) = boot();
    let ghast = summon(&mut srv, "minecraft:ghast", 8.0, 0.5);
    srv.tick_n(2);
    let before = count(&srv, "minecraft:fireball");
    let dir = Vec3::new(-1.0, 0.0, 0.0);
    mobs::ghast::shoot_large_fireball(&mut srv.server, ghast, dir, Vec3::new(-1.0, 0.0, 0.0));
    assert_eq!(
        count(&srv, "minecraft:fireball"),
        before + 1,
        "the ghast fired a large fireball"
    );
}

/// Evoker fangs: `Evoker.SpellcasterUseSpellGoal` summons fangs at positions
/// around the target (`Evoker`), not by eid — the audit case for the
/// fangs, and the damage half is the fang's own entity hit.
#[test]
fn an_evoker_summon_fangs_damages_a_player() {
    let (mut srv, mut c) = boot();
    let evoker = summon(&mut srv, "minecraft:evoker", 6.0, 0.5);
    srv.tick_n(2);
    let before = count(&srv, "minecraft:evoker_fangs");
    // `EvokerFangs` are placed AT the target's position
    // (`Evoker.performSpellCasting`/`EvokerFangs`'s 0.5 x 0.8 box around it),
    // so the player's own feet must be inside the fang's box.
    let (px, py, pz) = {
        let p = srv.player(N);
        (p.pos.x, p.pos.y, p.pos.z)
    };
    mobs::illager::summon_fangs(&mut srv.server, evoker, px, py, pz, 0.0, 0);
    assert_eq!(
        count(&srv, "minecraft:evoker_fangs"),
        before + 1,
        "the evoker summoned fangs"
    );
    // The fangs lunge and damage anyone in their box, players included.
    let h0 = srv.health(N);
    for _ in 0..40 {
        c.sync(&mut srv, 1);
        if srv.health(N) < h0 {
            break;
        }
    }
    assert!(
        srv.health(N) < h0,
        "the fangs damaged the player ({} -> {})",
        h0,
        srv.health(N)
    );
}
