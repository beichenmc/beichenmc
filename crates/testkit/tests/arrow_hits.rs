//! Player-targeted arrow hits, bounces and the shooter's hit sound, in-process.
//!
//! Vanilla anchors (26.2):
//! - `AbstractArrow.onHitEntity` (`AbstractArrow`): damage
//!   `ceil(pow * baseDamage)` from the tick-start velocity; the
//!   victim's `hurtOrSimulate` result decides the branch; success →
//!   knockback, post-hurt effects, the ARROW_HIT_PLAYER game event to a
//!   ServerPlayer owner, `playSound(soundEvent)`, discard
//!   for non-piercing arrows; failure → restore fire ticks,
//!   `deflect(REVERSE)` + `scale(0.2)`.
//! - `ProjectileDeflection.REVERSE` (`ProjectileDeflection`):
//!   `scale(-0.5)`, yaw += 170..190.
//! - `LivingEntity.hurtServer` (`LivingEntity`): the
//!   invulnerability window `invulnerableTime > 10 && damage <= lastHurt`
//!   returns false; otherwise `actuallyHurt(damage - lastHurt)`
//!   inside the window, full damage and a fresh 20-tick window
//!   outside it.
//! - `ServerPlayer.isInvulnerableTo` (`ServerPlayer`) and the
//!   creative `abilities.invulnerable` path make `hurtServer` return false.

use beichen_player::entity::store::EntData;
use beichen_plugin_types::host::TeamOp;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;

const SHOOTER: &str = "ArwShoot";
const VICTIM: &str = "ArwVict";
const MELEE: &str = "ArwMelee";
const TEAM: &str = "arrowteam";
/// `ClientboundGameEventPacket.PLAY_ARROW_HIT_SOUND` (vanilla id 6).
const ARROW_HIT_SOUND: u8 = 6;
/// Arrow store centre offset above the feet (`default_half_extents` 0.25).
const ARROW_HALF_Y: f64 = 0.25;
const FEET_Y: f64 = 201.0;
const FULL_SPEED: f64 = 3.0;

/// Spawn a player-owned arrow with its feet at `feet`, flying at `speed`
/// toward `aim` (both feet-space). Returns the entity id.
fn fire(srv: &mut TestServer, owner: i32, feet: Vec3, aim: Vec3, speed: f64) -> i32 {
    let d = Vec3::new(aim.x - feet.x, aim.y - feet.y, aim.z - feet.z);
    let len = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
    let vel = Vec3::new(d.x / len * speed, d.y / len * speed, d.z / len * speed);
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Arrow {
            base_damage: 2.0,
            crit: false,
            pickup: 1,
            life: 0,
            in_ground: false,
            in_ground_time: 0,
            in_block_state: None,
            pierce: 0,
            owner: Some(owner),
            spectral: false,
            potion: None,
            fired_from_weapon: None,
            potion_scale: 1.0,
            pierced_killed: Vec::new(),
            pickup_item: None,
        },
        Vec3::new(feet.x, feet.y + ARROW_HALF_Y, feet.z),
        vel,
        0.0,
        0.0,
        Some(owner),
    )
}

/// Ordinary full-draw shot from the west, level with the victim's centre.
fn fire_level(srv: &mut TestServer, owner: i32) -> i32 {
    let aim = Vec3::new(0.5, FEET_Y + 0.9, 0.5);
    fire(
        srv,
        owner,
        Vec3::new(-6.5, FEET_Y + 0.9, 0.5),
        aim,
        FULL_SPEED,
    )
}

/// Steep shot from above, dropping onto the head.
fn fire_from_above(srv: &mut TestServer, owner: i32) -> i32 {
    let aim = Vec3::new(0.5, FEET_Y + 0.9, 0.5);
    fire(srv, owner, Vec3::new(0.5, 205.0, -0.2), aim, FULL_SPEED)
}

/// Low shot from the west, entering the lower body.
fn fire_from_below(srv: &mut TestServer, owner: i32) -> i32 {
    let aim = Vec3::new(0.5, FEET_Y + 0.9, 0.5);
    fire(
        srv,
        owner,
        Vec3::new(-3.0, FEET_Y + 0.4, 0.5),
        aim,
        FULL_SPEED,
    )
}

fn arrow_gone(srv: &TestServer, eid: i32) -> bool {
    srv.server.entity_of(eid).is_none_or(|e| e.removed)
}

fn arrow_vel(srv: &TestServer, eid: i32) -> Vec3 {
    srv.server
        .entity_of(eid)
        .map(|e| e.vel)
        .expect("arrow entity")
}

/// Advance one tick and pump every client so their journals see this tick's
/// packets. `TestServer::tick` only ticks; `FakeClient::sync` would tick again.
fn step(srv: &mut TestServer, clients: &mut [&mut FakeClient]) {
    srv.tick();
    std::thread::sleep(std::time::Duration::from_millis(1));
    for c in clients.iter_mut() {
        c.pump(srv);
    }
}

fn dings(c: &FakeClient) -> usize {
    c.all::<wp::GameEvent>()
        .iter()
        .filter(|g| g.event == ARROW_HIT_SOUND)
        .count()
}

fn expected_damage(speed: f64) -> f32 {
    mc_rules::projectile::arrow_damage(speed, 2.0) as f32
}

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

/// A shot at a standing, unprotected victim hurts it by vanilla damage and
/// the shooter hears the hit sound (`onHitEntity` success branch,
/// `AbstractArrow`).
#[test]
fn level_shot_hurts_victim_and_dings_shooter() {
    let mut srv = boot();
    let mut cs = FakeClient::connect(&mut srv, SHOOTER);
    let mut cv = FakeClient::connect(&mut srv, VICTIM);
    srv.tp(SHOOTER, -6.5, FEET_Y, 0.5);
    srv.tp(VICTIM, 0.5, FEET_Y, 0.5);
    cs.sync(&mut srv, 8);
    cv.sync(&mut srv, 8);

    let owner = srv.eid(SHOOTER);
    let aeid = fire_level(&mut srv, owner);
    let dmg = expected_damage(FULL_SPEED);
    for _ in 0..12 {
        step(&mut srv, &mut [&mut cs, &mut cv]);
    }
    assert!(
        arrow_gone(&srv, aeid),
        "non-piercing arrow must be discarded on a hurting hit"
    );
    assert_eq!(srv.health(VICTIM), 20.0 - dmg, "vanilla damage {dmg}");
    assert_eq!(
        dings(&cs),
        1,
        "shooter must receive ARROW_HIT_PLAYER exactly once"
    );
    assert_eq!(
        dings(&cv),
        0,
        "victim must not receive the shooter's hit sound"
    );
}

/// Victim inside its invulnerability window with `damage <= lastHurt`: the
/// hurt fails (`LivingEntity`), the arrow deflects with
/// `REVERSE` (`ProjectileDeflection`) and `scale(0.2)`
/// (`AbstractArrow`), keeps flying, and no sound plays.
#[test]
fn window_block_reverses_arrow_without_damage_or_ding() {
    let mut srv = boot();
    let mut cs = FakeClient::connect(&mut srv, SHOOTER);
    let mut cv = FakeClient::connect(&mut srv, VICTIM);
    srv.tp(SHOOTER, -6.5, FEET_Y, 0.5);
    srv.tp(VICTIM, 0.5, FEET_Y, 0.5);
    cs.sync(&mut srv, 8);
    cv.sync(&mut srv, 8);

    let dmg = expected_damage(FULL_SPEED);
    {
        let v = srv.player_mut(VICTIM);
        v.damage_cooldown_time = 20;
        v.last_hurt = dmg;
    }
    let owner = srv.eid(SHOOTER);
    let aeid = fire(
        &mut srv,
        owner,
        Vec3::new(-1.0, FEET_Y + 0.9, 0.5),
        Vec3::new(0.5, FEET_Y + 0.9, 0.5),
        FULL_SPEED,
    );
    step(&mut srv, &mut [&mut cs, &mut cv]);

    assert!(
        !arrow_gone(&srv, aeid),
        "a deflected arrow must survive the hit tick"
    );
    // REVERSE: x * -0.5, then the caller's scale(0.2) → -0.1 x; then
    // AbstractArrow.tick's applyInertia(0.99) and applyGravity (0.05).
    let v = arrow_vel(&srv, aeid);
    assert!(
        (v.x - (-0.1 * FULL_SPEED * 0.99)).abs() < 1e-4,
        "reversed vx, got {v:?}"
    );
    assert!((v.y - (-0.05)).abs() < 1e-4, "post-hit gravity, got {v:?}");
    assert!(v.z.abs() < 1e-9, "no lateral motion, got {v:?}");
    assert_eq!(srv.health(VICTIM), 20.0, "blocked hurt must not damage");
    for _ in 0..3 {
        step(&mut srv, &mut [&mut cs, &mut cv]);
    }
    assert!(!arrow_gone(&srv, aeid), "bounced arrow keeps flying");
    assert_eq!(srv.health(VICTIM), 20.0);
    assert_eq!(dings(&cs), 0, "a failed hurt plays no hit sound");
}

/// Inside the window a hit above `lastHurt` lands only the excess
/// (`actuallyHurt(damage - lastHurt)`, `LivingEntity`), discards
/// the arrow and still plays the hit sound.
#[test]
fn window_partial_hit_lands_excess_and_dings() {
    let mut srv = boot();
    let mut cs = FakeClient::connect(&mut srv, SHOOTER);
    let mut cv = FakeClient::connect(&mut srv, VICTIM);
    srv.tp(SHOOTER, -6.5, FEET_Y, 0.5);
    srv.tp(VICTIM, 0.5, FEET_Y, 0.5);
    cs.sync(&mut srv, 8);
    cv.sync(&mut srv, 8);

    let dmg = expected_damage(FULL_SPEED);
    {
        let v = srv.player_mut(VICTIM);
        v.damage_cooldown_time = 20;
        v.last_hurt = 2.0;
    }
    let owner = srv.eid(SHOOTER);
    let aeid = fire_level(&mut srv, owner);
    for _ in 0..12 {
        step(&mut srv, &mut [&mut cs, &mut cv]);
    }
    assert!(arrow_gone(&srv, aeid), "a hurting hit discards the arrow");
    assert_eq!(
        srv.health(VICTIM),
        20.0 - (dmg - 2.0),
        "only the excess over lastHurt 2 lands"
    );
    assert_eq!(
        dings(&cs),
        1,
        "successful partial hit still dings the shooter"
    );
}

/// Creative victims have `abilities.invulnerable`, so `hurtServer` returns
/// false and the arrow bounces (`AbstractArrow`).
#[test]
fn creative_victim_bounces_arrow() {
    let mut srv = boot();
    let mut cs = FakeClient::connect(&mut srv, SHOOTER);
    let mut cv = FakeClient::connect(&mut srv, VICTIM);
    srv.tp(SHOOTER, -6.5, FEET_Y, 0.5);
    srv.tp(VICTIM, 0.5, FEET_Y, 0.5);
    cs.sync(&mut srv, 8);
    cv.sync(&mut srv, 8);
    srv.cmd(&format!("gamemode creative {VICTIM}"));
    cs.sync(&mut srv, 4);
    cv.sync(&mut srv, 4);

    let owner = srv.eid(SHOOTER);
    let aeid = fire_level(&mut srv, owner);
    for _ in 0..6 {
        step(&mut srv, &mut [&mut cs, &mut cv]);
    }
    assert!(
        !arrow_gone(&srv, aeid),
        "creative victim is invulnerable: arrow bounces, not discarded"
    );
    assert_eq!(dings(&cs), 0);
    assert_eq!(srv.health(VICTIM), 20.0);
}

/// Spectators are not pickable (`Player.isPickable` → `!isSpectator()`), so
/// `ProjectileUtil` never offers them to the arrow: no hit, no bounce.
#[test]
fn spectator_is_passed_through() {
    let mut srv = boot();
    let mut cs = FakeClient::connect(&mut srv, SHOOTER);
    let mut cv = FakeClient::connect(&mut srv, VICTIM);
    srv.tp(SHOOTER, -6.5, FEET_Y, 0.5);
    srv.tp(VICTIM, 0.5, FEET_Y, 0.5);
    cs.sync(&mut srv, 8);
    cv.sync(&mut srv, 8);
    srv.cmd(&format!("gamemode spectator {VICTIM}"));
    cs.sync(&mut srv, 4);
    cv.sync(&mut srv, 4);

    let owner = srv.eid(SHOOTER);
    let aeid = fire_level(&mut srv, owner);
    for _ in 0..3 {
        step(&mut srv, &mut [&mut cs, &mut cv]);
    }
    assert!(!arrow_gone(&srv, aeid), "spectator is not a hit target");
    assert_eq!(dings(&cs), 0);
    assert_eq!(srv.health(VICTIM), 20.0);
}

/// Position × motion × window matrix. Standing and moving victims, shots
/// from level / above / below, with and without a live window that the
/// arrow's damage cannot exceed.
#[test]
fn hit_matrix_positions_motion_and_window() {
    #[derive(Clone, Copy, Debug)]
    enum Pos {
        Level,
        Above,
        Below,
    }
    let mut srv = boot();
    let mut cs = FakeClient::connect(&mut srv, SHOOTER);
    let mut cv = FakeClient::connect(&mut srv, VICTIM);
    srv.tp(SHOOTER, -6.5, FEET_Y, 0.5);
    srv.tp(VICTIM, 0.5, FEET_Y, 0.5);
    cs.sync(&mut srv, 8);
    cv.sync(&mut srv, 8);
    let owner = srv.eid(SHOOTER);
    let dmg = expected_damage(FULL_SPEED);

    for pos in [Pos::Level, Pos::Above, Pos::Below] {
        for moving in [false, true] {
            for window in [false, true] {
                // Reset the victim between cases.
                srv.tp(VICTIM, 0.5, FEET_Y, 0.5);
                cv.sync(&mut srv, 2);
                {
                    let v = srv.player_mut(VICTIM);
                    v.health = 20.0;
                    v.damage_cooldown_time = if window { 20 } else { 0 };
                    v.last_hurt = if window { dmg } else { 0.0 };
                }
                let ding_before = dings(&cs);
                let aeid = match pos {
                    Pos::Level => fire_level(&mut srv, owner),
                    Pos::Above => fire_from_above(&mut srv, owner),
                    Pos::Below => fire_from_below(&mut srv, owner),
                };
                let mut z = 0.5;
                for _ in 0..12 {
                    if moving {
                        z += 0.02;
                        srv.tp(VICTIM, 0.5, FEET_Y, z);
                    }
                    step(&mut srv, &mut [&mut cs, &mut cv]);
                }
                let label = format!("{pos:?} moving={moving} window={window}");
                let hurt = 20.0 - srv.health(VICTIM);
                let dinged = dings(&cs) - ding_before;
                if window {
                    assert_eq!(hurt, 0.0, "{label}: window must block damage ≤ lastHurt");
                    assert_eq!(dinged, 0, "{label}: no sound on a failed hurt");
                    assert!(
                        !arrow_gone(&srv, aeid),
                        "{label}: blocked arrow bounces, stays alive"
                    );
                } else {
                    assert_eq!(hurt, dmg, "{label}: full vanilla damage");
                    assert_eq!(dinged, 1, "{label}: one ding");
                    assert!(arrow_gone(&srv, aeid), "{label}: hit arrow discarded");
                }
                if let Some(e) = srv.server.entity_of_mut(aeid) {
                    e.removed = true;
                }
            }
        }
    }
}

/// Real melee first (fist, 1 damage) starts the window; an arrow of 6 then
/// lands only 5 (`LivingEntity`). Exercises the attack packet path
/// rather than setting window fields by hand.
#[test]
fn melee_window_then_arrow_lands_excess() {
    let mut srv = boot();
    let mut cs = FakeClient::connect(&mut srv, SHOOTER);
    let mut cv = FakeClient::connect(&mut srv, VICTIM);
    let mut cm = FakeClient::connect(&mut srv, MELEE);
    srv.tp(SHOOTER, -6.5, FEET_Y, 0.5);
    srv.tp(VICTIM, 0.5, FEET_Y, 0.5);
    srv.tp(MELEE, 1.6, FEET_Y, 0.5);
    cs.sync(&mut srv, 8);
    cv.sync(&mut srv, 8);
    cm.sync(&mut srv, 8);
    // Full attack strength before the swing.
    for _ in 0..25 {
        step(&mut srv, &mut [&mut cs, &mut cv, &mut cm]);
    }
    let victim_eid = srv.eid(VICTIM);
    cm.attack(&mut srv, victim_eid);
    cv.pump(&mut srv);
    assert_eq!(
        srv.player(VICTIM).last_hurt,
        1.0,
        "fist hit sets lastHurt 1"
    );
    assert!(
        srv.player(VICTIM).damage_cooldown_time > 10,
        "melee opens the window"
    );
    let hp_after_melee = srv.health(VICTIM);

    let dmg = expected_damage(FULL_SPEED);
    let owner = srv.eid(SHOOTER);
    let aeid = fire_level(&mut srv, owner);
    for _ in 0..12 {
        step(&mut srv, &mut [&mut cs, &mut cv, &mut cm]);
    }
    assert!(arrow_gone(&srv, aeid), "excess hit discards the arrow");
    assert_eq!(
        srv.health(VICTIM),
        hp_after_melee - (dmg - 1.0),
        "arrow lands dmg - lastHurt"
    );
    assert_eq!(dings(&cs), 1, "partial hit dings the shooter");
}

/// Puts shooter and victim on one scoreboard team (`Scoreboard::apply`, the
/// table the Meetups host mirrors every `TeamOp` into).
fn put_on_team(srv: &mut TestServer, friendly_fire: bool) {
    srv.server.players.scoreboard.apply(&TeamOp::Upsert {
        name: TEAM.into(),
        prefix: String::new(),
        color: "white".into(),
        friendly_fire,
        nametag: Default::default(),
    });
    srv.server.players.scoreboard.apply(&TeamOp::AddMember {
        team: TEAM.into(),
        entry: SHOOTER.into(),
    });
    srv.server.players.scoreboard.apply(&TeamOp::AddMember {
        team: TEAM.into(),
        entry: VICTIM.into(),
    });
}

/// A player owner's arrow passes a teammate while the team has friendly fire
/// off (`AbstractArrow.canHitEntity` → `Player.canHarmPlayer`,
/// `Player`): no hit, no bounce, no sound. Turning friendly fire
/// on makes the same shot hit normally.
#[test]
fn teammate_arrow_passes_through_unless_friendly_fire() {
    let mut srv = boot();
    let mut cs = FakeClient::connect(&mut srv, SHOOTER);
    let mut cv = FakeClient::connect(&mut srv, VICTIM);
    srv.tp(SHOOTER, -6.5, FEET_Y, 0.5);
    srv.tp(VICTIM, 0.5, FEET_Y, 0.5);
    cs.sync(&mut srv, 8);
    cv.sync(&mut srv, 8);
    put_on_team(&mut srv, false);

    let owner = srv.eid(SHOOTER);
    let passing = fire_level(&mut srv, owner);
    for _ in 0..3 {
        step(&mut srv, &mut [&mut cs, &mut cv]);
    }
    assert!(
        !arrow_gone(&srv, passing),
        "teammate with friendly fire off is not a hit target"
    );
    assert_eq!(srv.health(VICTIM), 20.0, "no damage to a teammate");
    assert_eq!(dings(&cs), 0, "no hit sound for a passed-through teammate");
    if let Some(e) = srv.server.entity_of_mut(passing) {
        e.removed = true;
    }

    put_on_team(&mut srv, true);
    let dmg = expected_damage(FULL_SPEED);
    let hitting = fire_level(&mut srv, owner);
    for _ in 0..12 {
        step(&mut srv, &mut [&mut cs, &mut cv]);
    }
    assert!(
        arrow_gone(&srv, hitting),
        "friendly fire on: the teammate is hit"
    );
    assert_eq!(srv.health(VICTIM), 20.0 - dmg, "friendly-fire damage");
    assert_eq!(dings(&cs), 1, "friendly-fire hit dings the shooter");
}
