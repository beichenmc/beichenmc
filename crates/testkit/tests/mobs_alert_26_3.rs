//! Alerting and dry-out behaviours of the 26.3 port.
//!
//! - `Bee.BeeHurtByOtherGoal` (`Bee`): a hurt bee alerts the bees near it,
//!   but only those with line of sight to the attacker (`this.mob.hasLineOfSight(hurtByMob)`).
//! - `Rabbit.setVariant(EVIL)` (`Rabbit`): the killer bunny's
//!   `HurtByTargetGoal(this).setAlertOthers()` alerts the killer bunnies near it.
//! - `Dolphin.tick` (`Dolphin`): out of water the moistness counter falls, and a dry
//!   dolphin takes `dryOut` damage at zero.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "AlertT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

/// Summons `kind` at `at` and returns the new entity id.
fn summon(srv: &mut TestServer, kind: &str, at: &str) -> i32 {
    let before: std::collections::HashSet<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let out = srv.cmd(&format!("summon {kind} {at}"));
    assert!(out.contains("Summoned"), "summon {kind}: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == kind)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} missing after summon"))
}

/// `Mob.getTarget()` of a live mob, `None` when it has none.
fn target_of(srv: &TestServer, eid: i32) -> Option<i32> {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid).and_then(|e| match &e.data {
        EntData::Mob(m) => m.ai.state.target.as_ref().map(|t| t.id),
        _ => None,
    })
}

fn health_of(srv: &TestServer, eid: i32) -> f32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.eid == eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.living.health),
            _ => None,
        })
        .expect("mob health")
}

/// A hurt bee alerts a nearby bee that can see its attacker.
#[test]
fn a_hurt_bee_alerts_a_bee_that_sees_the_attacker() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let player = srv.eid(N);
    let hurt = summon(&mut srv, "minecraft:bee", "3.5 201.0 0.5 {}");
    let other = summon(&mut srv, "minecraft:bee", "4.5 201.0 2.5 {}");
    let src = mk_simple_source("minecraft:player_attack");
    assert!(hurt_mob(&mut srv.server, hurt, &src, 1.0, Some(player)), "the bee takes the hit");
    for _ in 0..4 {
        srv.tick();
    }
    assert_eq!(target_of(&srv, other), Some(player), "the second bee is alerted to the attacker");
}

/// A stone wall at the bees' eye level (y 201-202; a bee's eye is 0.3 up, `EntityTypes`) sits between the hurt bee
/// and the attacker, so the hurt bee's `hasLineOfSight` fails (`Bee.BeeHurtByOtherGoal`, `HurtByTargetGoal.alertOthers`) and
/// nobody is alerted. At y 202 the wall would sit above the eye and not block.
#[test]
fn a_hurt_bee_does_not_alert_across_a_wall() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let player = srv.eid(N);
    let out = srv.cmd("setblock 2 201 0 minecraft:stone");
    assert!(!out.contains("Failed"), "wall setblock: {out}");
    let hurt = summon(&mut srv, "minecraft:bee", "3.5 201.0 0.5 {}");
    let other = summon(&mut srv, "minecraft:bee", "1.5 201.0 2.5 {}");
    let src = mk_simple_source("minecraft:player_attack");
    assert!(hurt_mob(&mut srv.server, hurt, &src, 1.0, Some(player)), "the bee takes the hit");
    for _ in 0..4 {
        srv.tick();
    }
    assert_eq!(target_of(&srv, other), None, "the wall blocks the bee's line of sight to the attacker");
}

/// A killer bunny hurt by a zombie alerts the other killer bunny near it. The player stands far
/// outside the bunnies' follow range, so the second bunny's own player hunt cannot explain its
/// target.
#[test]
fn an_evil_rabbit_alerts_the_killer_bunnies_near_it() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.tp(N, 60.5, 201.0, 60.5);
    c.sync(&mut srv, 2);
    let hurt = summon(&mut srv, "minecraft:rabbit", "3.5 201.0 0.5 {RabbitType:99}");
    let other = summon(&mut srv, "minecraft:rabbit", "4.5 201.0 2.5 {RabbitType:99}");
    let attacker = summon(&mut srv, "minecraft:zombie", "5.5 201.0 0.5 {}");
    let src = mk_simple_source("minecraft:mob_attack");
    assert!(hurt_mob(&mut srv.server, hurt, &src, 1.0, Some(attacker)), "the rabbit takes the hit");
    for _ in 0..4 {
        srv.tick();
    }
    assert_eq!(target_of(&srv, other), Some(attacker), "the other killer bunny is alerted");
}

/// A plain rabbit does not take the killer bunny's alert goal.
#[test]
fn a_plain_rabbit_is_not_alerted_by_a_hurt_rabbit() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.tp(N, 60.5, 201.0, 60.5);
    c.sync(&mut srv, 2);
    let hurt = summon(&mut srv, "minecraft:rabbit", "3.5 201.0 0.5 {}");
    let other = summon(&mut srv, "minecraft:rabbit", "4.5 201.0 2.5 {}");
    let attacker = summon(&mut srv, "minecraft:zombie", "5.5 201.0 0.5 {}");
    let src = mk_simple_source("minecraft:mob_attack");
    assert!(hurt_mob(&mut srv.server, hurt, &src, 1.0, Some(attacker)), "the rabbit takes the hit");
    for _ in 0..4 {
        srv.tick();
    }
    assert_eq!(target_of(&srv, other), None, "a brown rabbit has no alerting hurt-by goal");
}

/// A dolphin on land with one moistness left dries out on the next tick (`Dolphin`).
#[test]
fn a_dry_dolphin_takes_dry_out_damage_when_its_moistness_runs_out() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let dolphin = summon(&mut srv, "minecraft:dolphin", "3.5 201.0 0.5 {Moistness:1}");
    let before = health_of(&srv, dolphin);
    srv.tick();
    let moistness = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.eid == dolphin)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => match &m.variant {
                MobVariant::Dolphin { moistness, .. } => Some(*moistness),
                _ => None,
            },
            _ => None,
        })
        .expect("dolphin moistness");
    assert_eq!(moistness, 0, "one tick out of water takes the counter to zero");
    assert!(health_of(&srv, dolphin) < before, "the dry dolphin takes dryOut damage");
}
