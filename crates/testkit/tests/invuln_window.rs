//! The invulnerability window counts down while a player spectates or lies
//! dead: `ServerPlayer.tick` decrements `damageCooldownTime` unconditionally
//! (ServerPlayer), before any gamemode check. Regression: the
//! server's `tick_player` returned before that decay for spectators, so a
//! window committed by a hit taken while alive froze across a spectator phase.
//! A duelist staged back to survival then had a stale window armed and a
//! same-amount hit was swallowed (`LivingEntity.hurtServer`,
//! LivingEntity: `damageCooldownTime > 10 && damage <= lastHurt`
//! returns without hurting).

use beichen_server::gameplay::health;
use beichen_server::player::{GAMEMODE_SPECTATOR, GAMEMODE_SURVIVAL};
use beichen_testkit::{FakeClient, TestServer};

const NAME: &str = "InvWin";

#[test]
fn invulnerability_window_decays_while_spectating() {
    let mut srv = TestServer::new().expect("boot");
    let _client = FakeClient::connect(&mut srv, NAME);
    let eid = srv.eid(NAME);

    // A 4-point hit taken while alive: window armed at 20 ticks, lastHurt 4.
    {
        let p = srv.player_mut(NAME);
        p.damage_cooldown_time = 20;
        p.last_hurt = 4.0;
        // The join-time client-load gate is not under test.
        p.client_load_timeout = 0;
    }

    // Spectate for 10 ticks: the window must keep counting down.
    srv.server.set_gamemode(eid, GAMEMODE_SPECTATOR);
    srv.tick_n(10);
    assert_eq!(
        srv.player(NAME).damage_cooldown_time,
        10,
        "window frozen while spectating (vanilla decays it every tick)"
    );

    // Staged back to survival; an equal-amount hit is now outside the window
    // (`damageCooldownTime > 10` is false) and must land.
    srv.server.set_gamemode(eid, GAMEMODE_SURVIVAL);
    let generic = health::mk_simple_source_leaked("minecraft:generic").expect("generic source");
    let h0 = srv.health(NAME);
    health::hurt_player(&mut srv.server, eid, generic, 4.0, None);
    assert!(
        srv.health(NAME) < h0,
        "same-amount hit swallowed by a stale window: health {h0} -> {}",
        srv.health(NAME)
    );
}
