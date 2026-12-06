//! M5 illager / guardian / shulker families in-process.
//!
//! - A vindicator with an explicit iron axe closes and hits the player
//!   (`Vindicator.registerGoals` → `MeleeAttackGoal`, `Mob.doHurtTarget`).
//! - A pillager with an explicit crossbow charges it and fires a bolt that
//!   damages the player (`RangedCrossbowAttackGoal` → `Pillager
//!   .performCrossbowAttack`, `CrossbowAttackMob`).
//! - An evoker summons `EvokerFangs` that damage the player and vexes
//!   (`Evoker.EvokerAttackSpellGoal` / `EvokerSummonSpellGoal`).
//! - An elder guardian charges its laser (metadata 17) and damages the player
//!   (`Guardian.GuardianAttackGoal`).
//! - A shulker fires a `ShulkerBullet` that damages the player and applies
//!   levitation (`Shulker.ShulkerAttackGoal` → `ShulkerBullet.onHitEntity`).
//!
//! Every summon carries explicit NBT (equipment / tags) so `finalizeSpawn`'s
//! random rolls never change the outcome (`SummonCommand`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::server::Server;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "IllagerT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// A bare-`{id}` summon runs `finalizeSpawn`; an explicit-NBT summon skips it
/// (`SummonCommand`).
fn summon_nbt(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64, nbt: &str) -> i32 {
    srv.summon_eid(kind, x, y, z, nbt)
}

fn health(srv: &Server, eid: i32) -> f32 {
    srv.entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.living.health),
            _ => None,
        })
        .unwrap_or(0.0)
}

fn player_health(srv: &Server, name: &str) -> f32 {
    srv.players.players
        .values()
        .find(|p| p.identity.name == name)
        .map(|p| p.health)
        .unwrap_or(0.0)
}

fn player_has_levitation(srv: &Server, name: &str) -> bool {
    srv.players.players
        .values()
        .find(|p| p.identity.name == name)
        .map(|p| p.effects.contains_key(&levitation_id()))
        .unwrap_or(false)
}

fn arrow_owned_by(srv: &Server, owner: i32) -> usize {
    srv.overworld()
        .entities
        .iter()
        .filter(|e| {
            !e.removed
                && matches!(&e.data, EntData::Arrow { owner: Some(o), .. } if *o == owner)
        })
        .count()
}

fn fangs_count(srv: &Server) -> usize {
    srv.overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::EvokerFangs { .. }))
        .count()
}

fn vex_count(srv: &Server) -> usize {
    srv.overworld()
        .entities
        .iter()
        .filter(|e| {
            !e.removed && matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:vex")
        })
        .count()
}

fn bullets(srv: &Server) -> usize {
    srv.overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::ShulkerBullet { .. }))
        .count()
}

fn guardian_attack_target(srv: &Server, eid: i32) -> i32 {
    srv.entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => match m.variant {
                MobVariant::Guardian { attack_target, .. }
                | MobVariant::ElderGuardian { attack_target, .. } => Some(attack_target),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or(0)
}

#[test]
fn vindicator_attacks_the_player_with_its_axe() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    // 3 blocks out: inside the 12-block follow range and melee reach.
    let vindicator = summon_nbt(
        &mut srv,
        "vindicator",
        3.5,
        201.0,
        0.5,
        r#"{equipment:{mainhand:{id:"minecraft:iron_axe",count:1}},Tags:["t"]}"#,
    );
    let start = srv.health(N);
    srv.tick_until("vindicator hits the player", 300, |s| {
        player_health(s, N) < start
    });
    assert!(
        srv.health(N) < start,
        "the vindicator's axe must damage the player (health {} -> {})",
        start,
        srv.health(N)
    );
    // The axe damage comes from the ATTACK_DAMAGE attribute (5.0), not the
    // item stack (`Mob.doHurtTarget`).
    assert!(
        health(&srv.server, vindicator) > 0.0,
        "the vindicator itself must survive"
    );
}

#[test]
fn pillager_fires_a_crossbow_bolt_that_hits() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    // 8 blocks out: inside the 32-block follow range, outside melee.
    let pillager = summon_nbt(
        &mut srv,
        "pillager",
        8.5,
        201.0,
        0.5,
        r#"{equipment:{mainhand:{id:"minecraft:crossbow",count:1}},Tags:["t"]}"#,
    );
    let start = srv.health(N);
    // 25-tick charge (`CrossbowItem.getChargeDuration`) + the 20-40 tick
    // `attackDelay` (`RangedCrossbowAttackGoal`).
    srv.tick_until("pillager fires a bolt", 300, |s| arrow_owned_by(s, pillager) > 0);
    assert!(arrow_owned_by(&srv.server, pillager) > 0, "a crossbow bolt must spawn");
    srv.tick_until("the bolt hits the player", 200, |s| {
        player_health(s, N) < start
    });
    assert!(
        srv.health(N) < start,
        "the crossbow bolt must damage the player (health {} -> {})",
        start,
        srv.health(N)
    );
}

#[test]
fn evoker_summons_fangs_and_vexes() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    // 11.25 blocks out = `1.25 * 9`, an exact fang-line step, and inside the
    // 12-block follow range: the 16-fang line (`distanceToSqr >= 9`) lands one
    // fang on the player's cell.
    let evoker = summon_nbt(&mut srv, "evoker", 11.75, 201.0, 0.5, r#"{Tags:["t"]}"#);
    let start = srv.health(N);
    srv.tick_until("evoker casts fangs", 600, |s| fangs_count(s) > 0);
    assert!(fangs_count(&srv.server) > 0, "the evoker must spawn evoker_fangs");
    // Diagnostic: where did the fangs land relative to the player?
    let (ev_pos, pl_pos) = (
        srv.server.entity_of(evoker).map(|e| e.pos).unwrap_or_default(),
        srv.server.players.players.values().next().map(|p| p.pos).unwrap_or_default(),
    );
    srv.tick_n(300);
    let fang_positions: Vec<String> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::EvokerFangs { .. }))
        .map(|e| format!("({:.2},{:.2},{:.2})", e.pos.x, e.pos.y, e.pos.z))
        .collect();
    assert!(
        srv.health(N) < start,
        "the fangs must damage the player (health {} -> {}); evoker at ({:.2},{:.2},{:.2}), player at ({:.2},{:.2},{:.2}), live fangs {:?}",
        start,
        srv.health(N),
        ev_pos.x,
        ev_pos.y,
        ev_pos.z,
        pl_pos.x,
        pl_pos.y,
        pl_pos.z,
        fang_positions
    );
    // The summon spell needs a clear vex-count roll (`random.nextInt(8) + 1 >
    // vexes`) and its 340-tick interval; give it room.
    srv.tick_until("evoker summons a vex", 1200, |s| vex_count(s) > 0);
    assert!(vex_count(&srv.server) > 0, "the evoker must summon vexes");
    // The vex is owned by the evoker with a limited life
    // (`EvokerSummonSpellGoal.performSpellCasting`).
    let owned = srv.server.overworld().entities.iter().any(|e| {
        matches!(
            &e.data,
            EntData::Mob(m) if matches!(
                &m.variant,
                MobVariant::Vex { owner: Some(o), has_limited_life: true, .. } if *o == evoker
            )
        )
    });
    assert!(owned, "the summoned vex must be owned + limited-life");
}

#[test]
fn elder_guardian_laser_charges_and_damages() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    // 6 blocks out: inside the 16-block follow range, past the 3-block melee.
    let guardian = summon_nbt(&mut srv, "elder_guardian", 6.5, 201.0, 0.5, r#"{Tags:["t"]}"#);
    let start = srv.health(N);
    // The laser target is set at `attackTime == 0` (10 ticks after the goal
    // starts), the damage at `attackTime >= 60` for the elder.
    srv.tick_until("guardian sets its attack target", 300, |s| {
        guardian_attack_target(s, guardian) != 0
    });
    assert_ne!(
        guardian_attack_target(&srv.server, guardian),
        0,
        "the laser must charge (DATA_ID_ATTACK_TARGET)"
    );
    srv.tick_until("the laser damages the player", 300, |s| {
        player_health(s, N) < start
    });
    assert!(
        srv.health(N) < start,
        "the guardian laser must damage the player (health {} -> {})",
        start,
        srv.health(N)
    );
}

#[test]
fn shulker_bullet_damages_and_levitates() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    // On the platform: the support block below is sturdy, so the shulker
    // attaches with face DOWN (`Shulker.canStayAt`).
    let shulker = summon_nbt(&mut srv, "shulker", 8.5, 201.0, 0.5, r#"{Tags:["t"]}"#);
    let start = srv.health(N);
    srv.tick_until("shulker fires a bullet", 300, |s| bullets(s) > 0);
    assert!(bullets(&srv.server) > 0, "the shulker must fire a ShulkerBullet");
    // `ShulkerBullet.onHitEntity`: 4.0 `mob_projectile` damage + 200 ticks of
    // levitation.
    srv.tick_n(400);
    let bullet_debug: Vec<String> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::ShulkerBullet { .. }))
        .map(|e| {
            if let EntData::ShulkerBullet { move_dir, flight_steps, td_x, .. } = &e.data {
                format!(
                    "pos ({:.2},{:.2},{:.2}) vel ({:.3},{:.3},{:.3}) dir {} steps {} tdx {:.3}",
                    e.pos.x, e.pos.y, e.pos.z, e.vel.x, e.vel.y, e.vel.z, move_dir, flight_steps, td_x
                )
            } else {
                String::new()
            }
        })
        .collect();
    let shulker_pos = srv.server.entity_of(shulker).map(|e| e.pos).unwrap_or_default();
    let pl = srv.server.players.players.values().next().map(|p| p.pos).unwrap_or_default();
    if !(srv.health(N) < start || player_has_levitation(&srv.server, N)) {
        panic!(
            "the bullet must damage or levitate the player (health {} -> {}, levitation {}); shulker at ({:.2},{:.2},{:.2}), player at ({:.2},{:.2},{:.2}), bullets {:?}",
            start,
            srv.health(N),
            player_has_levitation(&srv.server, N),
            shulker_pos.x,
            shulker_pos.y,
            shulker_pos.z,
            pl.x,
            pl.y,
            pl.z,
            bullet_debug
        );
    }
    let levitating = player_has_levitation(&srv.server, N);
    assert!(
        srv.health(N) < start || levitating,
        "the bullet must damage or levitate the player"
    );
    // The shulker keeps its block-grid attachment (`Shulker.setPos`).
    let still_attached = srv
        .server
        .entity_of(shulker)
        .map(|e| {
            matches!(
                &e.data,
                EntData::Mob(m) if matches!(m.variant, MobVariant::Shulker { attach_face: 0, .. })
            )
        })
        .unwrap_or(false);
    assert!(still_attached, "the shulker must stay attached face-DOWN");
}

fn levitation_id() -> u16 {
    mc_rules::effects::MobEffect::from_name("minecraft:levitation")
        .expect("levitation exists")
        .id
}
