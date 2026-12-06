//! `GameRules.UNIVERSAL_ANGER` on the other `NeutralMob`s (`NeutralMob.isAngryAtAllPlayers`, `NeutralMob`;
//! `ResetUniversalAngerTargetGoal`, `ResetUniversalAngerTargetGoal`):
//!
//! - `ZombifiedPiglin`: the isAngryAt player goal and a reset that alerts same-type piglins;
//! - `Enderman`: `EndermanLookForPlayerGoal` with `isAngerInducing` and the reset;
//! - `IronGolem`: the isAngryAt player goal and the reset;
//! - `PolarBear`: the isAngryAt player goal and the reset.
//!
//! A mob hit by one player under the rule runs the reset: the hit is handled once, the last-hurt record is
//! cleared, and the next anger target is the nearest player who is angry at all players. Without the rule, the
//! attacker stays the anger target.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_rules::enchant::EntityQuery;

const A: &str = "UAmA";
const B: &str = "UAmB";

/// The attacker `A` stands 9 blocks from the mob and the bystander `B` 1 block from it.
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

fn summon_mob(srv: &mut TestServer, kind: &str, tag: &str) -> i32 {
    let out = srv.cmd(&format!("summon minecraft:{kind} 0.5 201.0 0.5 {{Tags:[\"{tag}\"]}}"));
    assert!(out.contains("Summoned"), "{kind} summon: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == format!("minecraft:{kind}") && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .expect("mob by tag")
}

/// The persistent anger target of a neutral mob (`NeutralMob.getPersistentAngerTarget`).
fn anger_target_of(srv: &TestServer, eid: i32) -> Option<i32> {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("mob");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    match &m.variant {
        MobVariant::ZombifiedPiglin { anger_target, .. }
        | MobVariant::Enderman { anger_target, .. }
        | MobVariant::IronGolem { anger_target, .. }
        | MobVariant::PolarBear { anger_target, .. } => *anger_target,
        _ => panic!("not a neutral mob variant"),
    }
}

/// `(reset timestamp, hurt timestamp, last-hurt-by id)` of a mob's AI state.
fn reset_state_of(srv: &TestServer, eid: i32) -> (i32, i32, Option<i32>) {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("mob");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    (
        m.ai.state.universal_reset_timestamp,
        m.ai.state.last_hurt_by_mob_timestamp,
        m.ai.state.last_hurt_by_mob.as_ref().map(|r| r.id),
    )
}

fn mob_pos(srv: &TestServer, eid: i32) -> Vec3 {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("mob").pos
}

/// A melee hit by a player: the source names the player as both causing and direct entity, as
/// `combat::player_attack_source` builds it. A source with no causing entity would let an enderman teleport
/// (`Enderman`), which a player's hit never does.
fn player_hit(srv: &mut TestServer, victim: i32, attacker: i32) {
    let mut src = mk_simple_source("minecraft:player_attack");
    src.is_direct = Some(true);
    src.causing_is_player = true;
    let player = EntityQuery { entity_type_name: Some("minecraft:player"), is_player: true, ..Default::default() };
    src.causing = Some(player);
    src.direct = Some(player);
    assert!(hurt_mob(&mut srv.server, victim, &src, 1.0, Some(attacker)), "the mob takes the hit");
}

/// Hit once by `A` after the mob has ticked (a hit before any tick stamps timestamp 0), then one tick: the reset
/// has handled the hit (its timestamp is the hurt's) and the last-hurt record is cleared, so the attacker is
/// forgotten (`ResetUniversalAngerTargetGoal.start`, `NeutralMob.stopBeingAngry`, `NeutralMob`).
fn hit_and_check_reset(srv: &mut TestServer, mob: i32) {
    let attacker = srv.eid(A);
    srv.tick_n(20);
    assert_eq!(anger_target_of(srv, mob), None, "no anger before the hit");
    player_hit(srv, mob, attacker);
    srv.tick_n(1);
    let (reset_ts, hurt_ts, hurt_by) = reset_state_of(srv, mob);
    assert!(hurt_ts > 0, "the hit stamped the hurt timestamp");
    assert_eq!(reset_ts, hurt_ts, "the reset handled this hit");
    assert_eq!(hurt_by, None, "stopBeingAngry clears the last-hurt-by record");
}

/// Ticks until the mob picks an anger target (the random target interval rolls each tick), and checks that the
/// pick is the nearer of the two players at that tick. A player-hit mob may wander while it has no target, so
/// the check is against the positions of the tick it picks, not a fixed bystander.
fn settle_to_nearest(srv: &mut TestServer, mob: i32) -> i32 {
    let (a, b) = (srv.eid(A), srv.eid(B));
    for _ in 0..200 {
        srv.tick_n(1);
        if let Some(pick) = anger_target_of(srv, mob) {
            let m = mob_pos(srv, mob);
            let d2 = |p: Vec3| (p.x - m.x).powi(2) + (p.z - m.z).powi(2);
            let (da, db) = (d2(srv.player(A).pos), d2(srv.player(B).pos));
            let nearest = if db <= da { b } else { a };
            assert_eq!(pick, nearest, "under universal anger the anger target is the nearest player (da={da:.2}, db={db:.2})");
            return pick;
        }
    }
    panic!("the mob never picked an anger target within 200 ticks");
}

#[test]
fn universal_anger_turns_a_hit_zombified_piglin_on_the_nearest_player() {
    let (mut srv, _ca, _cb) = boot();
    srv.cmd("gamerule universal_anger true");
    let mob = summon_mob(&mut srv, "zombified_piglin", "zp");
    hit_and_check_reset(&mut srv, mob);
    settle_to_nearest(&mut srv, mob);
}

#[test]
fn universal_anger_turns_a_hit_enderman_on_the_nearest_player() {
    let (mut srv, _ca, _cb) = boot();
    srv.cmd("gamerule universal_anger true");
    let mob = summon_mob(&mut srv, "enderman", "en");
    hit_and_check_reset(&mut srv, mob);
    settle_to_nearest(&mut srv, mob);
}

#[test]
fn universal_anger_turns_a_hit_iron_golem_on_the_nearest_player() {
    let (mut srv, _ca, _cb) = boot();
    srv.cmd("gamerule universal_anger true");
    let mob = summon_mob(&mut srv, "iron_golem", "ig");
    hit_and_check_reset(&mut srv, mob);
    settle_to_nearest(&mut srv, mob);
}

#[test]
fn universal_anger_turns_a_hit_polar_bear_on_the_nearest_player() {
    let (mut srv, _ca, _cb) = boot();
    srv.cmd("gamerule universal_anger true");
    let mob = summon_mob(&mut srv, "polar_bear", "pb");
    hit_and_check_reset(&mut srv, mob);
    settle_to_nearest(&mut srv, mob);
}

#[test]
fn without_universal_anger_a_hit_polar_bear_keeps_its_attacker() {
    let (mut srv, _ca, _cb) = boot();
    let mob = summon_mob(&mut srv, "polar_bear", "pb");
    let attacker = srv.eid(A);
    let bystander = srv.eid(B);
    // The bear takes its revenge for 200 ticks, and a survival player dies to it in about one run in
    // five; a dead target is forgiven (`forgive_dead_players`, `NeutralMob`) and the anger
    // target is then `None`. Resistance keeps the attacker alive and still a valid target.
    let out = srv.cmd(&format!("effect give {A} minecraft:resistance infinite 255 true"));
    assert!(out.contains("Applied effect"), "resistance: {out}");
    srv.tick_n(20);
    player_hit(&mut srv, mob, attacker);
    srv.tick_n(200);
    let anger = anger_target_of(&srv, mob);
    assert_eq!(
        anger,
        Some(attacker),
        "the persistent anger target is the attacker without the rule (attacker health {}, dead {})",
        srv.player(A).health,
        srv.player(A).dead
    );
    assert_ne!(anger, Some(bystander), "the bystander never draws the bear's anger without the rule");
}
