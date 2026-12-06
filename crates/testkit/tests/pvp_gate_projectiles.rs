//! With PvP off a player-owned projectile does no damage to another player.
//!
//! `ServerPlayer.hurtServer` refuses any source whose `getEntity()` is a `Player`, and an arrow
//! whose owner is a `Player`, when `!canHarmPlayer(player)` (`ServerPlayer`);
//! the PvP level flag itself is `ServerLevel.isPvpAllowed` (`ServerLevel`).
//! The gate is not limited to melee: a player's arrow is refused too.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const SHOOTER: &str = "PvpGateShoot";
const VICTIM: &str = "PvpGateVict";
const FEET_Y: f64 = 201.0;
const ARROW_HALF_Y: f64 = 0.25;

/// Full-speed player-owned arrow from the west, level with the victim's centre.
fn fire_level(srv: &mut TestServer, owner: i32) -> i32 {
    let feet = Vec3::new(-6.5, FEET_Y + 0.9, 0.5);
    let aim = Vec3::new(0.5, FEET_Y + 0.9, 0.5);
    let d = Vec3::new(aim.x - feet.x, aim.y - feet.y, aim.z - feet.z);
    let len = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
    let vel = Vec3::new(d.x / len * 3.0, d.y / len * 3.0, d.z / len * 3.0);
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

/// The shot is refused by the PvP gate: no damage, and the arrow is not discarded on a hit that
/// `hurtServer` refused (`AbstractArrow`).
#[test]
fn player_arrow_does_no_damage_when_pvp_is_off() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut cs = FakeClient::connect(&mut srv, SHOOTER);
    let mut cv = FakeClient::connect(&mut srv, VICTIM);
    srv.tp(SHOOTER, -6.5, FEET_Y, 0.5);
    srv.tp(VICTIM, 0.5, FEET_Y, 0.5);
    cs.sync(&mut srv, 8);
    cv.sync(&mut srv, 8);
    srv.cmd("gamerule pvp false");
    cs.sync(&mut srv, 2);

    let owner = srv.eid(SHOOTER);
    fire_level(&mut srv, owner);
    cs.sync(&mut srv, 12);
    cv.sync(&mut srv, 2);
    assert_eq!(
        srv.health(VICTIM),
        20.0,
        "PvP is off: a player's arrow must not hurt another player"
    );
}

// ---------------------------------------------------------------------------
// Player-caused indirect damage honours the PvP gate: splash/lingering harming, an End Crystal and a flame-arrow-lit
// TNT minecart are all attributed to the player (`DamageSource.getEntity()`), so `ServerPlayer.canHarmPlayer`
// (`ServerPlayer`, `Player`) refuses them under `gamerule pvp false` and under a team with
// `friendlyFire false`.
// ---------------------------------------------------------------------------

const GATE_ATK: &str = "GateAtk";
const GATE_VIC: &str = "GateVic";

#[derive(Clone, Copy)]
enum Delivery {
    SplashHarming,
    EndCrystal,
    FlameArrowTntMinecart,
}

/// A full-speed player-owned arrow from the west aimed at height `aim_y` above the platform.
fn fire_arrow_at(srv: &mut TestServer, owner: i32, aim_y: f64) -> i32 {
    let feet = Vec3::new(-6.5, aim_y, 0.5);
    let vel = Vec3::new(3.0, 0.0, 0.0);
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
        feet,
        vel,
        0.0,
        0.0,
        Some(owner),
    )
}

/// Victim health after the attacker lands `delivery` on it, under `pvp` and an optional shared team (`Some(friendly_fire)`).
fn gate_case(delivery: Delivery, pvp: bool, team_friendly_fire: Option<bool>) -> f32 {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut ca = FakeClient::connect(&mut srv, GATE_ATK);
    let mut cv = FakeClient::connect(&mut srv, GATE_VIC);
    // The attacker stands far outside every blast's reach (`2 * radius`).
    srv.tp(GATE_ATK, -12.5, 201.0, 12.5);
    // The victim stands beside the TNT minecart, off the arrow's line (an arrow hits the nearest entity first).
    let victim_pos = if matches!(delivery, Delivery::FlameArrowTntMinecart) { (0.5, 3.5) } else { (2.5, 0.5) };
    srv.tp(GATE_VIC, victim_pos.0, 201.0, victim_pos.1);
    ca.sync(&mut srv, 8);
    cv.sync(&mut srv, 8);
    srv.cmd(if pvp { "gamerule pvp true" } else { "gamerule pvp false" });
    if let Some(ff) = team_friendly_fire {
        srv.cmd("team add gate");
        srv.cmd(&format!("team join gate {GATE_ATK}"));
        srv.cmd(&format!("team join gate {GATE_VIC}"));
        srv.cmd(&format!("team modify gate friendlyFire {ff}"));
    }
    ca.sync(&mut srv, 2);
    assert_eq!(srv.health(GATE_VIC), 20.0, "the victim starts at full health");

    let owner = srv.eid(GATE_ATK);
    let victim = srv.eid(GATE_VIC);
    match delivery {
        Delivery::SplashHarming => {
            // `HealOrHarmMobEffect.applyInstantenousEffect` → `hurtServer(indirectMagic(thrower, thrower), 6)`.
            beichen_server::gameplay::items::apply_instant(
                &mut srv.server,
                victim,
                mc_rules::effects::InstantOutcome::DamageIndirect(6),
                Some(owner),
            );
        }
        Delivery::EndCrystal => {
            let crystal = srv.summon_plain("minecraft:end_crystal", 0.5, 203.0, 0.5);
            let src = mc_rules::damage::DamageSource {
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
            assert!(beichen_server::gameplay::mobs::crystal::hurt_crystal(
                &mut srv.server,
                crystal,
                &src,
                1.0,
                Some(owner)
            ));
        }
        Delivery::FlameArrowTntMinecart => {
            srv.summon_plain("minecraft:tnt_minecart", 0.5, 201.0, 0.5);
            let arrow = fire_arrow_at(&mut srv, owner, 201.8);
            srv.server.entity_of_mut(arrow).expect("arrow").remaining_fire_ticks = 200;
        }
    }
    ca.sync(&mut srv, 12);
    cv.sync(&mut srv, 2);
    srv.health(GATE_VIC)
}

fn assert_pvp_gate(delivery: Delivery, what: &str) {
    let control = gate_case(delivery, true, None);
    assert!(control < 20.0, "{what}: control (pvp on, no team) must hurt the victim, got {control}");
    let pvp_off = gate_case(delivery, false, None);
    assert_eq!(pvp_off, 20.0, "{what}: gamerule pvp false must refuse a player's {what}");
    let ff_off = gate_case(delivery, true, Some(false));
    assert_eq!(ff_off, 20.0, "{what}: team friendlyFire false must refuse a teammate's {what}");
    let ff_on = gate_case(delivery, true, Some(true));
    assert!(ff_on < 20.0, "{what}: friendlyFire true teammates still hurt each other, got {ff_on}");
}

/// Splash and lingering harming reach `apply_instant` with the thrower as attacker.
#[test]
fn splash_and_lingering_harming_honour_pvp_and_friendly_fire() {
    assert_pvp_gate(Delivery::SplashHarming, "harming potion");
}

/// `EndCrystal.hurtServer` explodes with `damageSources().explosion(this, source.getEntity())` (`EndCrystal`).
#[test]
fn player_detonated_end_crystal_honours_pvp_and_friendly_fire() {
    assert_pvp_gate(Delivery::EndCrystal, "end crystal blast");
}

/// `MinecartTNT.hurtServer` explodes with `explosion(this, abstractArrow.getOwner())` (`MinecartTNT`).
#[test]
fn flame_arrow_tnt_minecart_honours_pvp_and_friendly_fire() {
    assert_pvp_gate(Delivery::FlameArrowTntMinecart, "flame-arrow TNT minecart blast");
}
