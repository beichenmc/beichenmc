//! `GameRules.UNIVERSAL_ANGER` (`GameRules`, default false):
//!
//! - `NeutralMob.isAngryAtAllPlayers` (`NeutralMob`) and `ResetUniversalAngerTargetGoal`
//!   (`ResetUniversalAngerTargetGoal`): a wolf hit by a player forgets that attacker and is
//!   angry at every player, so it takes the nearest one, bystanders included;
//! - `PiglinAi.maybeRetaliate` / `setAngerTarget` (`PiglinAi`): a player's hit sets
//!   the `UNIVERSAL_ANGER` memory.
//!
//! Without the rule, a hit wolf keeps its attacker as the persistent target and never angers at a bystander.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_testkit::{FakeClient, TestServer};

const A: &str = "UAngA";
const B: &str = "UAngB";

/// The wolf spawns at x 0.5. The bystander `B` stands 1 block from it and the attacker `A` 9, so `B` is the
/// nearest unless the wolf strolls about 4 blocks toward `A`.
fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut ca = FakeClient::connect(&mut srv, A);
    let mut cb = FakeClient::connect(&mut srv, B);
    srv.tp(A, 9.5, 201.0, 0.5);
    srv.tp(B, 1.5, 201.0, 0.5);
    srv.player_mut(A).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.player_mut(B).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    ca.sync(&mut srv, 4);
    cb.sync(&mut srv, 4);
    (srv, ca, cb)
}

/// Summon the wolf the tests hit, tagged `tag`, and freeze it. The test asserts which player the wolf picks as the
/// nearest target, which is only a property of the fixture if the wolf stays where it spawned: an unfrozen wolf strolls
/// (`WaterAvoidingRandomStrollGoal`), and a stroll of about 4 blocks toward the attacker flips the nearest player. Slowness
/// at amplifier 127 clamps its movement speed to zero (the same pin `mob_target_validity` uses for its zombie), and the
/// tag selects this wolf alone, so no other mob is touched.
fn summon_wolf(srv: &mut TestServer, at: &str, tag: &str) -> i32 {
    let out = srv.cmd(&format!("summon minecraft:wolf {at} {{Tags:[\"{tag}\"]}}"));
    assert!(out.contains("Summoned"), "wolf summon: {out}");
    srv.cmd(&format!("effect give @e[type=minecraft:wolf,tag={tag},limit=1] minecraft:slowness 1000 127"));
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:wolf" && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .expect("wolf by tag")
}

/// `(target, anger_target)` of a wolf: the live target and the persistent anger target.
fn wolf_anger(srv: &TestServer, eid: i32) -> (Option<i32>, Option<i32>) {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("wolf");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    let MobVariant::Wolf { anger_target, .. } = &m.variant else { panic!("not a wolf") };
    (m.ai.state.target.as_ref().map(|t| t.id), *anger_target)
}

fn hit_by(srv: &mut TestServer, victim: i32, attacker: i32) {
    let src = mk_simple_source("minecraft:player_attack");
    assert!(hurt_mob(&mut srv.server, victim, &src, 1.0, Some(attacker)), "the victim takes the hit");
}

fn has_universal_memory(srv: &beichen_server::Server, eid: i32) -> bool {
    let Some(e) = srv.entity_of(eid) else { return false };
    let EntData::Mob(m) = &e.data else { return false };
    m.ai.brain.as_ref().is_some_and(|b| b.has_memory(mc_ai::MemoryModuleType::UniversalAnger))
}

#[test]
fn universal_anger_turns_a_hit_wolf_on_the_nearer_player_who_never_hit_it() {
    let (mut srv, _ca, _cb) = boot();
    srv.cmd("gamerule universal_anger true");
    let attacker = srv.eid(A);
    let bystander = srv.eid(B);
    let wolf = summon_wolf(&mut srv, "0.5 201.0 0.5", "w");
    // Let the wolf tick first: its hurt timestamp is the tick count, and a hit before any tick stamps 0.
    srv.tick_n(20);
    hit_by(&mut srv, wolf, attacker);
    // The player goal's `randomInterval` 10 (`Wolf`, `NearestAttackableTargetGoal`) rolls per
    // tick, so the pick can take a while; 60 ticks makes a miss vanishingly unlikely.
    srv.tick_n(60);
    let (_, anger_target) = wolf_anger(&srv, wolf);
    assert_eq!(
        anger_target,
        Some(bystander),
        "under universal anger the hit wolf is angry at every player, so the nearer bystander is its target"
    );
}

#[test]
fn without_universal_anger_the_hit_wolf_keeps_its_attacker_and_ignores_the_bystander() {
    let (mut srv, _ca, _cb) = boot();
    let attacker = srv.eid(A);
    let bystander = srv.eid(B);
    let wolf = summon_wolf(&mut srv, "0.5 201.0 0.5", "w");
    srv.tick_n(20);
    hit_by(&mut srv, wolf, attacker);
    srv.tick_n(20);
    let (target, anger_target) = wolf_anger(&srv, wolf);
    assert_eq!(anger_target, Some(attacker), "the persistent anger target is the attacker");
    assert_ne!(target, Some(bystander), "the bystander never draws the wolf's anger without the rule");
}

#[test]
fn universal_anger_sets_the_piglin_memory_when_a_player_hits_it() {
    let (mut srv, _ca, _cb) = boot();
    srv.cmd("gamerule universal_anger true");
    let attacker = srv.eid(A);
    let piglin = srv.summon("minecraft:piglin", 1.5, 201.0, 0.5, "{IsBaby:0b,PersistenceRequired:1b}");
    srv.tick_n(20);
    hit_by(&mut srv, piglin, attacker);
    srv.tick_n(2);
    assert!(
        has_universal_memory(&srv.server, piglin),
        "PiglinAi.setAngerTarget sets UNIVERSAL_ANGER for a player target under the rule"
    );
}

#[test]
fn without_universal_anger_a_player_hit_does_not_set_the_piglin_memory() {
    let (mut srv, _ca, _cb) = boot();
    let attacker = srv.eid(A);
    let piglin = srv.summon("minecraft:piglin", 1.5, 201.0, 0.5, "{IsBaby:0b,PersistenceRequired:1b}");
    srv.tick_n(20);
    hit_by(&mut srv, piglin, attacker);
    srv.tick_n(2);
    let angry = srv
        .server
        .entity_of(piglin)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => m.ai.brain.as_ref().and_then(|b| b.get_entity(mc_ai::MemoryModuleType::AngryAt)),
            _ => None,
        });
    assert_eq!(angry, Some(attacker), "the hit registered: the piglin is angry at its attacker");
    assert!(!has_universal_memory(&srv.server, piglin), "the universal memory is set only under the rule");
}
