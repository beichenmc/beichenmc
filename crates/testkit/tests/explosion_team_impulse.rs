//! `ServerPlayer.onExplosionHit` (`ServerPlayer`) and the team
//! gate of `ServerExplosion.hurtEntities` (`ServerExplosion`).
//!
//! A wind-charge blast arms the post-impulse fall grace on every player it
//! reaches and records the blast-reached position as the impact point
//! (`setIgnoreFallDamageFromCurrentImpulse(true, position())`). Any other blast
//! clears the grace and keeps the impact point (`ignore == false`).
//!
//! With friendly fire off, a team-mate of the blast's source is knocked back but
//! takes no damage; with friendly fire on the same blast hurts it.

use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_rules::explosion::BlockInteraction;

const WIND: &str = "ImpWind";
const SOURCE: &str = "TeamSrc";
const MATE: &str = "TeamMate";
const RIVAL: &str = "TeamRival";

fn centre() -> Vec3 {
    Vec3::new(0.5, 201.0, 0.5)
}

/// Connect a survival player at `x` on the platform row (`y = 201`).
fn connect_at(srv: &mut TestServer, name: &str, x: f64) -> FakeClient {
    let client = FakeClient::connect(srv, name);
    srv.player_mut(name).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(name, x, 201.0, 0.5);
    client
}

#[test]
fn wind_charge_blast_arms_impulse_grace_and_other_blasts_clear_it() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _wind = connect_at(&mut srv, WIND, 2.5);
    let pos = srv.player(WIND).pos;
    assert_eq!(srv.player(WIND).impulse_grace, 0, "no impulse before any blast");

    let charge = srv.summon_eid("minecraft:wind_charge", 0.5, 201.0, 0.5, "");
    entities::explode_at_owned(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
        Some(charge),
        None,
        false,
    );
    let p = srv.player(WIND);
    assert_eq!(p.impulse_grace, 40, "a wind-charge blast arms the 40-tick grace");
    assert_eq!(p.impulse_impact, Some(pos), "and records the reached position as impact");

    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
    );
    let p = srv.player(WIND);
    assert_eq!(p.impulse_grace, 0, "a blast with no wind-charge source clears the grace");
    assert_eq!(p.impulse_impact, Some(pos), "and keeps the impact point");
}

#[test]
fn team_mates_of_the_blast_source_are_spared_only_while_friendly_fire_is_off() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _src = connect_at(&mut srv, SOURCE, 0.5);
    let _mate = connect_at(&mut srv, MATE, 3.5);
    let _rival = connect_at(&mut srv, RIVAL, -2.5);
    srv.cmd("team add Blue");
    srv.cmd(&format!("team join Blue {SOURCE}"));
    srv.cmd(&format!("team join Blue {MATE}"));
    srv.cmd("team modify Blue friendlyFire false");
    let src_eid = srv.player(SOURCE).eid;

    let mate_before = srv.player(MATE).delta.x;
    entities::explode_at_owned(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
        Some(src_eid),
        None,
        false,
    );
    assert_eq!(srv.player(MATE).health, 20.0, "a team-mate of the source takes no blast damage");
    assert!(
        srv.player(MATE).delta.x > mate_before,
        "but the team-mate is still knocked back (`ServerExplosion`)"
    );
    assert!(srv.player(RIVAL).health < 20.0, "a player on no team takes the blast");

    srv.cmd("team modify Blue friendlyFire true");
    entities::explode_at_owned(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
        Some(src_eid),
        None,
        false,
    );
    assert!(
        srv.player(MATE).health < 20.0,
        "with friendly fire on the same blast hurts the team-mate"
    );
}

/// Wind-charge burst -> >40 tick arc -> land at `launch_y` takes 0 fall damage.
#[test]
fn wind_charge_long_arc_and_lava_preserve_impulse_protection() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = connect_at(&mut srv, WIND, 0.5);
    c.sync(&mut srv, 4);
    let launch_pos = srv.player(WIND).pos;

    let wind_eid = srv.eid(WIND);
    let charge = srv.summon_eid("minecraft:wind_charge", 0.5, 201.0, 0.5, "");
    entities::explode_at_owned(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(),
        1.2,
        "minecraft:wind_charge",
        BlockInteraction::Keep,
        Some(charge),
        Some(wind_eid),
        false,
    );
    assert!(!srv.player(WIND).dead, "wind charge must not kill launcher");
    assert_eq!(srv.player(WIND).impulse_grace, 40);
    assert_eq!(srv.player(WIND).impulse_impact, Some(launch_pos));
    entities::remove_entity(&mut srv.server, charge);
    let hp_before_land = srv.health(WIND);

    // Launch high and spend >40 ticks airborne so `impulse_grace` runs out mid-flight.
    srv.tp(WIND, 0.5, 216.0, 0.5);
    c.pos = Vec3::new(0.5, 216.0, 0.5);
    c.on_ground = false;
    c.sync(&mut srv, 1);
    srv.tick_n(45);
    assert_eq!(srv.player(WIND).impulse_grace, 0, "grace expired mid-flight (pos={:?} dead={} on_ground={})", srv.player(WIND).pos, srv.player(WIND).dead, srv.player(WIND).on_ground);
    assert_eq!(srv.player(WIND).impulse_impact, Some(launch_pos), "impact pos preserved mid-flight");

    // Land back at `launch_y` with accumulated fall distance.
    srv.player_mut(WIND).fall_distance = 15.0;
    srv.tp(WIND, 0.5, 201.0, 0.5);
    c.pos = Vec3::new(0.5, 201.0, 0.5);
    c.on_ground = true;
    c.sync(&mut srv, 3);
    assert_eq!(srv.health(WIND), hp_before_land, "landing back at launch_y after >40t arc must deal 0 fall damage");
}

/// Falling into lava with `fall_distance > 0` and expired `impulse_grace` must
/// not drop `impulse_impact` before lava stops the fall (since lava does not zero `fall_distance`).
#[test]
fn lava_fall_with_expired_impulse_grace_keeps_impulse_impact() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 0 202 0 minecraft:lava");
    let mut c = connect_at(&mut srv, WIND, 0.5);
    c.sync(&mut srv, 4);
    let launch_pos = Vec3::new(0.5, 201.0, 0.5);
    {
        let p = srv.player_mut(WIND);
        p.impulse_impact = Some(launch_pos);
        p.impulse_grace = 0;
        p.fall_distance = 8.0;
        p.delta = Vec3::new(0.0, -0.5, 0.0);
    }
    srv.tp(WIND, 0.5, 202.2, 0.5);
    c.pos = Vec3::new(0.5, 202.2, 0.5);
    c.on_ground = false;
    c.sync(&mut srv, 1);
    assert_eq!(
        srv.player(WIND).impulse_impact,
        Some(launch_pos),
        "entering lava without clearing fall_distance must keep impulse_impact"
    );
}
