//! Regression tests for the 12-16 gameplay fall/heat repair wave.
//!
//! - `LivingEntity.handleOnClimbable` (`LivingEntity`) opens with
//!   `resetFallDistance`: a ladder descent of any length banks no fall, and
//!   stepping off the bottom lands harmless.
//! - `LivingEntity.causeFallDamage` (`LivingEntity`) measures an impulse fall
//!   against the impact point even after the 40-tick grace ran out — the
//!   packet listener's `tryResetCurrentImpulseContext` must not clear the
//!   impact before `tick_fall` reads it.
//! - `BreezeWindCharge` blasts arm the same impulse protection as
//!   `WindCharge` (`ServerPlayer.onExplosionHit`, `ServerPlayer`).
//! - `Entity.isInLava`/`lavaHurt` and `FIRE_IGNITE` run over the whole player
//!   box with the fluid surface height, not the feet centre block: lava an
//!   edge of the box dips into burns at once, a box above a low flow never
//!   does.
//! - `BaseFireBlock.fireIgnite` climbs the `-getFireImmuneTicks()` window by
//!   one per contact tick: a one-tick graze never ignites, sustained contact
//!   does once the window closes.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_serverbound as sb;

/// A survival player on the platform.
fn joined(srv: &mut TestServer, name: &str) -> FakeClient {
    let c = FakeClient::connect(srv, name);
    assert!(c.joined, "{:?}", c.kicked);
    srv.player_mut(name).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c
}

/// Send one position packet and run one server tick.
fn step(c: &mut FakeClient, srv: &mut TestServer, x: f64, y: f64, z: f64, on_ground: bool) {
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos { x, y, z, on_ground, horizontal_collision: false },
    );
    c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    srv.tick();
    c.pump(srv);
}

/// Descending a ladder of more than four blocks and stepping off at the
/// bottom deals nothing: every tick on the climbable resets the fall
/// distance (`handleOnClimbable`, `LivingEntity`), so the final drop starts
/// from zero.
#[test]
fn descending_a_ladder_never_accumulates_fall_damage() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // A stone pillar with a ladder on its side from y=201 to y=206.
    for y in 201..=206 {
        srv.cmd(&format!("setblock 10 {y} 8 minecraft:stone"));
        srv.cmd(&format!("setblock 10 {y} 9 minecraft:ladder[facing=south]"));
    }
    let mut c = joined(&mut srv, "LadderGirl");
    srv.tp("LadderGirl", 10.5, 207.0, 9.5);
    c.pos = Vec3::new(10.5, 207.0, 9.5);
    c.sync(&mut srv, 4);
    // Climb down inside the ladder column, well under the 0.5/tick slow
    // descent threshold, never touching the ground.
    let mut y = 207.0_f64;
    while y > 201.0 {
        y = (y - 0.15).max(201.0);
        let ground = y <= 201.0;
        step(&mut c, &mut srv, 10.5, y, 9.5, ground);
    }
    c.sync(&mut srv, 4);
    assert_eq!(srv.player("LadderGirl").fall_distance, 0.0, "the climbable reset zeroes the fall every tick");
    assert_eq!(srv.health("LadderGirl"), 20.0, "a ladder descent deals no fall damage");
}

/// The impulse protection of a wind charge must survive the flight however
/// long it takes: even with the 40-tick grace long gone, landing back at the
/// launch height deals nothing — `causeFallDamage` clamps the effective fall
/// at `impactY - entityY` before any damage is measured. The regression this
/// pins: the packet listener cleared `impulse_impact` the tick the grace hit
/// zero, so the landing fell back to full fall damage.
#[test]
fn a_wind_charge_landing_at_launch_height_after_the_grace_deals_nothing() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = joined(&mut srv, "ImpulseA");
    srv.tp("ImpulseA", 8.5, 201.0, 8.5);
    c.pos = Vec3::new(8.5, 201.0, 8.5);
    c.sync(&mut srv, 4);
    // Arm the impulse exactly as a wind-charge blast would
    // (`setIgnoreFallDamageFromCurrentImpulse`, `LivingEntity`).
    {
        let p = srv.player_mut("ImpulseA");
        p.impulse_grace = 40;
        p.impulse_impact = Some(Vec3::new(8.5, 201.0, 8.5));
    }
    // Rise for a few ticks, hover past the end of the grace, then come back
    // down to the launch height — 55 airborne ticks in total.
    let mut y = 201.0_f64;
    for _ in 0..10 {
        y += 1.0;
        step(&mut c, &mut srv, 8.5, y, 8.5, false);
    }
    for _ in 0..35 {
        step(&mut c, &mut srv, 8.5, y, 8.5, false);
    }
    assert_eq!(srv.player("ImpulseA").impulse_grace, 0, "the 40-tick grace has run out mid-flight");
    assert!(
        srv.player("ImpulseA").impulse_impact.is_some(),
        "the impact point survives until the landing is measured"
    );
    while y > 201.0 {
        y = (y - 2.0).max(201.0);
        let ground = y <= 201.0;
        step(&mut c, &mut srv, 8.5, y, 8.5, ground);
    }
    c.sync(&mut srv, 4);
    assert_eq!(srv.health("ImpulseA"), 20.0, "landing at the impact point deals nothing, however long the flight");
}

/// Landing BELOW the impact point once the grace ran out deals only the
/// drop measured from that point (`impactY - entityY`), not the full
/// fall the client accumulated.
#[test]
fn a_wind_charge_landing_below_launch_height_after_the_grace_is_reduced() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Carve a 4-deep pit at x=4 with a stone floor at y=196, so the landing
    // below the launch height is real ground.
    for x in 3..=5 {
        for z in 7..=9 {
            srv.cmd(&format!("setblock {x} 196 {z} minecraft:stone"));
            for y in 197..=200 {
                srv.cmd(&format!("setblock {x} {y} {z} minecraft:air"));
            }
        }
    }
    let mut c = joined(&mut srv, "ImpulseB");
    srv.tp("ImpulseB", 4.5, 201.0, 8.5);
    c.pos = Vec3::new(4.5, 201.0, 8.5);
    c.sync(&mut srv, 4);
    {
        let p = srv.player_mut("ImpulseB");
        p.impulse_grace = 40;
        p.impulse_impact = Some(Vec3::new(4.5, 201.0, 8.5));
    }
    // Burn the grace in the air above the pit, then drop into it: a 4-block
    // effective fall deals floor(4 - 3) = 1, far below the ~7+ of the whole
    // descent.
    let mut y = 201.0_f64;
    for _ in 0..8 {
        y += 1.0;
        step(&mut c, &mut srv, 4.5, y, 8.5, false);
    }
    for _ in 0..35 {
        step(&mut c, &mut srv, 4.5, y, 8.5, false);
    }
    assert_eq!(srv.player("ImpulseB").impulse_grace, 0, "the grace has run out mid-flight");
    while y > 197.0 {
        y = (y - 2.0).max(197.0);
        let ground = y <= 197.0;
        step(&mut c, &mut srv, 4.5, y, 8.5, ground);
    }
    c.sync(&mut srv, 4);
    let hp = srv.health("ImpulseB");
    assert!(hp < 20.0, "landing below the impact point still hurts, got {hp}");
    assert!(hp >= 18.5, "but only the height below the impact point counts, got {hp}");
}

/// `minecraft:breeze_wind_charge` is the same impulse explosion as the
/// player's wind charge (`ServerPlayer.onExplosionHit`): its blast arms the
/// 40-tick grace and records the impact point instead of clearing them.
#[test]
fn a_breeze_wind_charge_blast_arms_the_impulse_protection() {
    use beichen_server::gameplay::entities;
    use beichen_server::level::LevelId;
    use mc_rules::explosion::BlockInteraction;
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = joined(&mut srv, "BreezeVictim");
    srv.tp("BreezeVictim", 0.5, 201.0, 0.5);
    let pos = srv.player("BreezeVictim").pos;
    assert_eq!(srv.player("BreezeVictim").impulse_grace, 0, "no impulse before any blast");
    let charge = srv.summon_eid("minecraft:breeze_wind_charge", 0.5, 201.0, 0.5, "");
    entities::explode_at_owned(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(0.5, 201.0, 0.5),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
        Some(charge),
        None,
        false,
    );
    let p = srv.player("BreezeVictim");
    assert_eq!(p.impulse_grace, 40, "a breeze-wind-charge blast arms the 40-tick grace");
    assert!(p.impulse_impact.is_some(), "and records the impact point");
    let _ = pos;
}

/// Lava the player only dips the edge of its box into is lava contact
/// (`EntityFluidInteraction`'s surface scan, `Entity`): the ignite and the
/// per-tick lava damage apply immediately. The regression this pins: only
/// the feet centre block was scanned, so a player overlapping lava with the
/// side of its box never burned.
#[test]
fn lava_touching_the_edge_of_the_hitbox_burns_immediately() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // A lava pool at 8,201,8; the player stands centred on 9.2 so only the
    // western 0.1 of its box (width 0.6) overlaps the lava cell.
    srv.cmd("setblock 8 201 8 minecraft:lava");
    let mut c = joined(&mut srv, "EdgeBurn");
    srv.tp("EdgeBurn", 9.2, 201.0, 8.5);
    c.pos = Vec3::new(9.2, 201.0, 8.5);
    c.sync(&mut srv, 4);
    assert!(
        srv.player("EdgeBurn").fire_ticks >= 280,
        "edge contact with lava ignites for the lava ticks, got {}",
        srv.player("EdgeBurn").fire_ticks
    );
    assert!(srv.health("EdgeBurn") < 20.0, "and the lava damage lands inside the hurt cooldown");
}

/// A player standing on a floor whose box only hovers over a low lava flow
/// — the surface never reaches the box bottom — neither ignites nor burns.
#[test]
fn hovering_above_a_low_lava_flow_does_not_burn() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Level-7 flowing lava one block below the platform surface: its surface
    // is 7/9 above the cell floor, far under the player's feet.
    for x in 7..=9 {
        for z in 7..=9 {
            srv.cmd(&format!("setblock {x} 200 {z} minecraft:air"));
            srv.cmd(&format!("setblock {x} 200 {z} minecraft:lava[level=7]"));
        }
    }
    let mut c = joined(&mut srv, "LowLava");
    // Feet exactly on the rim of the pit: the box bottom is at 201.0, the
    // lava surface at 200 + 7/9 ≈ 200.78 — no contact.
    srv.tp("LowLava", 8.5, 201.0, 6.9);
    c.pos = Vec3::new(8.5, 201.0, 6.9);
    c.sync(&mut srv, 6);
    assert!(
        srv.player("LowLava").fire_ticks <= 0,
        "a box hovering above the low flow never ignites, got {}",
        srv.player("LowLava").fire_ticks
    );
    assert_eq!(srv.health("LowLava"), 20.0, "and takes no lava damage");
}

/// The `fireIgnite` immunity window: stepping into fire for a single tick
/// and back out never ignites — the window only ticks up by one — while
/// standing in the flame ignites once the window has closed.
#[test]
fn a_one_tick_fire_graze_never_ignites_but_sustained_contact_does() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 8 201 8 minecraft:fire");
    let mut c = joined(&mut srv, "Grazing");
    srv.tp("Grazing", 8.5, 201.0, 8.5);
    c.pos = Vec3::new(8.5, 201.0, 8.5);
    c.sync(&mut srv, 4);
    // One tick inside the flame, then back out: no ignition, and the window
    // re-arms on the following tick.
    srv.tick_n(1);
    assert!(
        srv.player("Grazing").fire_ticks <= 0,
        "a single tick in fire never ignites, got {}",
        srv.player("Grazing").fire_ticks
    );
    srv.tp("Grazing", 4.5, 201.0, 4.5);
    srv.tick_n(2);
    assert!(srv.player("Grazing").fire_ticks <= 0, "the player never caught fire");
    // Back in for the full window: the ramp closes after 20 contact ticks
    // and `igniteForSeconds(8)` lands.
    srv.tp("Grazing", 8.5, 201.0, 8.5);
    srv.tick_n(21);
    assert!(
        srv.player("Grazing").fire_ticks > 0,
        "sustained contact ignites once the immunity window closes, got {}",
        srv.player("Grazing").fire_ticks
    );
}
