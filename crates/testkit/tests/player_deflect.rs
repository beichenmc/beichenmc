//! Player melee deflection of wind charges (`Player.deflectProjectile`, `Player`).
//! - A wind charge in `#minecraft:redirectable_projectile` is turned around by a player's attack
//!   once it has flown 5 ticks: `WindCharge.deflect` refuses while `noDeflectTicks > 0`
//!   (`WindCharge`). The charge is re-owned by the player and flies along the look.
//! - A charge still inside its first 5 ticks is not deflected, so the attack falls through.

use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::ItemStack;
use mc_protocol::packets::play_serverbound as sb;

const N: &str = "DeflectT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// A stationary wind charge 3 blocks in front of the player (on -x), `life` ticks old.
fn spawn_wind_charge(srv: &mut TestServer, life: i32) -> i32 {
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Throwable {
            kind: ThrowableKind::WindCharge,
            owner: None,
            life,
            stack: ItemStack {
                item: mc_data::item::Item::from_name("minecraft:wind_charge").expect("item exists"),
                count: 1,
                patch: Default::default(),
            },
            accel: 0.0,
        },
        Vec3::new(-2.5, 201.5, 0.5),
        Vec3::default(),
        0.0,
        0.0,
        None,
    )
}

/// Face -x: yaw 90 → look angle (-1, 0, 0).
fn face_minus_x(srv: &mut TestServer) {
    let p = srv.player_mut(N);
    p.y_rot = 90.0;
    p.x_rot = 0.0;
}

#[test]
fn player_melee_deflects_a_wind_charge_after_five_ticks() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    face_minus_x(&mut srv);
    let wc = spawn_wind_charge(&mut srv, 0);
    srv.tick_n(5);
    let pid = srv.player(N).eid;
    c.send(sb::Attack::ID, &sb::Attack { entity_id: wc });
    c.send(sb::Punch::ID, &sb::Punch);
    // AIM_DEFLECT (`ProjectileDeflection`): velocity = the attacker's look angle,
    // owner = the attacker.
    srv.tick_until("the wind charge is re-owned by the player", 200, |s| {
        s.entity_of(wc).map(|e| e.owner == Some(pid)).unwrap_or(false)
    });
    let vel = srv.server.entity_of(wc).map(|e| e.vel).expect("wind charge in flight");
    assert!(
        vel.x < -0.9 && vel.y.abs() < 1.0e-3 && vel.z.abs() < 1.0e-3,
        "deflected along the player's look (-1, 0, 0): {vel:?}"
    );
}

/// A ghast fireball (`LargeFireball`, in `#redirectable_projectile`) turned back by a player's
/// attack is re-owned by the player and flies along the look (`Projectile.deflect` with
/// `AIM_DEFLECT`, `Projectile`, `ProjectileDeflection`). The deflection
/// sets `needsSync` (`ProjectileDeflection`), so `ServerEntity.sendChanges` resends the
/// motion this tick as a bundle carrying `ClientboundProjectilePowerPacket`
/// (`ServerEntity`). Before that, the client kept flying the fireball along its
/// pre-deflection velocity until the next `updateInterval` boundary, which is playtest row 28
/// ("the fireball turned around toward him again").
#[test]
fn a_deflected_ghast_fireball_is_resent_to_the_client_at_once() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    face_minus_x(&mut srv);
    // Flying toward the player (+x), 2 ticks old, not yet deflected.
    let fb = entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::LargeFireball { owner: None, explosion_power: 1, biden_blast: None },
        Vec3::new(-2.5, 201.5, 0.5),
        Vec3::new(0.3, 0.0, 0.0),
        0.0,
        0.0,
        None,
    );
    srv.tick_n(2);
    let pid = srv.player(N).eid;
    let powers_before = c.count(mc_protocol::packets::play_clientbound_world::ProjectilePower::ID);
    c.send(sb::Attack::ID, &sb::Attack { entity_id: fb });
    c.send(sb::Punch::ID, &sb::Punch);
    srv.tick_until("the fireball is re-owned by the player", 200, |s| {
        s.entity_of(fb).map(|e| e.owner == Some(pid)).unwrap_or(false)
    });
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    let vel = srv.server.entity_of(fb).map(|e| e.vel).expect("fireball in flight");
    assert!(vel.x < -0.5, "deflected along the player's look (-x): {vel:?}");
    assert!(
        c.count(mc_protocol::packets::play_clientbound_world::ProjectilePower::ID) > powers_before,
        "the deflection resends the projectile power to the client at once"
    );
}

#[test]
fn a_wind_charge_inside_its_first_five_ticks_is_not_deflected() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    face_minus_x(&mut srv);
    let wc = spawn_wind_charge(&mut srv, 0);
    srv.tick_n(2);
    let pid = srv.player(N).eid;
    c.send(sb::Attack::ID, &sb::Attack { entity_id: wc });
    c.send(sb::Punch::ID, &sb::Punch);
    // The attack is applied at dispatch: wait for it before the negative owner check.
    c.barrier(&mut srv);
    srv.tick_n(3);
    let owner = srv.server.entity_of(wc).and_then(|e| e.owner);
    assert_ne!(owner, Some(pid), "WindCharge.deflect refuses while noDeflectTicks > 0 (WindCharge)");
}
