//! A player's death message names the mob that last hurt it when the damage has no causing entity.
//!
//! `DamageSource.getLocalizedDeathMessage` (`DamageSource`): with no causing and no direct
//! entity, the message uses `victim.getKillCredit()`, which is the last player attacker, else the
//! last mob that hurt it (`LivingEntity.getKillCredit`, `LivingEntity`). A zombie hits
//! the player, then magic damage (no entity) kills it: the message names the Zombie.

use beichen_server::gameplay::health;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "KillCredN";

#[test]
fn magic_death_after_a_mob_hit_names_the_mob() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Peaceful zeroes mob damage before it is recorded (`Player.hurtServer`, `Player`).
    srv.cmd("difficulty hard");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let veid = srv.eid(N);
    let zeid = srv.summon("zombie", -1.5, 201.0, 0.5, "{NoAI:1b}");
    c.sync(&mut srv, 4);

    // The zombie hits the player: `resolveMobResponsibleForDamage` records it as lastHurtByMob.
    health::hurt_player_with_attacker(
        &mut srv.server,
        veid,
        health::mk_simple_source("minecraft:mob_attack"),
        1.0,
        None,
        Some(zeid),
    );
    c.sync(&mut srv, 25);
    srv.player_mut(N).health = 1.0;
    health::hurt_player_with_attacker(
        &mut srv.server,
        veid,
        health::mk_simple_source("minecraft:magic"),
        5.0,
        None,
        None,
    );
    c.until(&mut srv, "combat kill packet", 200, |cl| cl.saw::<wp::PlayerCombatKill>());
    let kill = c.all::<wp::PlayerCombatKill>().into_iter().last().expect("combat kill");
    let plain = kill.message.to_plain();
    assert!(
        plain.contains("Zombie"),
        "vanilla getKillCredit falls back to lastHurtByMob, so the message names the Zombie: {plain}"
    );
}
