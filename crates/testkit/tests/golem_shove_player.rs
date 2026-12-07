//! `IronGolem.doHurtTarget` (`IronGolem`): a landed hit adds `0.4 * (1 - knockbackResistance)` to the victim's
//! upward motion. A player victim's motion lives on the player record, so the shove reaches it too.

use beichen_server::gameplay::health;
use beichen_server::gameplay::mobs::{do_hurt_target, golem::iron_golem_attack, hurt_mob};
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "GolemShove";

#[test]
fn an_iron_golem_shoves_a_player_victim_up() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    let player = srv.eid(N);
    srv.cmd("summon minecraft:iron_golem 2.5 201.0 2.5 {NoAI:1b}");
    let golem = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:iron_golem")
        .map(|e| e.eid)
        .expect("golem");
    // Airborne, so the hit's own 0.4 knockback leaves the upward motion alone: the shove is the only lift.
    srv.player_mut(N).on_ground = false;
    srv.player_mut(N).delta.y = 0.0;
    assert!(iron_golem_attack(&mut srv.server, golem, player), "the golem's hit lands on the player");
    let lift = srv.player(N).delta.y;
    assert!(
        (lift - 0.4).abs() < 1e-6,
        "the victim is shoved up by 0.4 (IronGolem), got delta.y = {lift}"
    );
}

#[test]
fn a_dying_iron_golem_cannot_hit_a_player_dropping_down_from_a_tower() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("difficulty hard");
    srv.cmd("gamerule spawn_mobs false");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    // Stand 3 blocks above the platform (the classic 3-block iron golem tower).
    srv.tp(N, 2.5, 204.0, 2.5);
    c.sync(&mut srv, 4);
    let player = srv.eid(N);

    let golem = srv.summon("iron_golem", 2.5, 201.0, 2.5, "{}");
    // Aggro the golem from the tower so its melee goal locks onto the player out of reach.
    hurt_mob(
        &mut srv.server,
        golem,
        &health::mk_simple_source("minecraft:player_attack"),
        1.0,
        Some(player),
    );
    srv.tick_n(5);
    assert_eq!(srv.player(N).health, 20.0, "player is out of reach on the 3-block tower");

    // Deal lethal damage so the golem enters its 20-tick dying animation.
    hurt_mob(
        &mut srv.server,
        golem,
        &health::mk_simple_source("minecraft:player_attack"),
        200.0,
        Some(player),
    );
    assert!(
        !iron_golem_attack(&mut srv.server, golem, player),
        "iron_golem_attack must refuse a dying golem"
    );
    assert!(
        !do_hurt_target(&mut srv.server, golem, player),
        "do_hurt_target must refuse a dying mob"
    );

    // Drop straight down into melee range while the golem is still in its dying animation.
    srv.tp(N, 2.5, 201.0, 1.5);
    srv.tick_n(25);

    assert_eq!(
        srv.player(N).health,
        20.0,
        "a dying iron golem must not hit a player who drops down during its death animation"
    );
    let still_present = srv
        .server
        .overworld()
        .entities
        .iter()
        .any(|e| e.eid == golem && !e.removed);
    assert!(!still_present, "the dying golem must still finish its 20-tick death animation and be removed");
}

#[test]
fn a_dying_zombie_cannot_attack_during_its_death_animation() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("difficulty hard");
    srv.cmd("gamerule spawn_mobs false");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 2.5, 204.0, 2.5);
    c.sync(&mut srv, 4);
    let player = srv.eid(N);

    let zombie = srv.summon("zombie", 2.5, 201.0, 2.5, "{}");
    srv.tick_n(5);
    assert_eq!(srv.player(N).health, 20.0);

    hurt_mob(
        &mut srv.server,
        zombie,
        &health::mk_simple_source("minecraft:player_attack"),
        100.0,
        Some(player),
    );
    srv.tp(N, 2.5, 201.0, 2.0);
    srv.tick_n(25);

    assert_eq!(
        srv.player(N).health,
        20.0,
        "a dying zombie must not hit a player during its 20-tick death animation"
    );
    let still_present = srv
        .server
        .overworld()
        .entities
        .iter()
        .any(|e| e.eid == zombie && !e.removed);
    assert!(!still_present, "the dying zombie must still be removed after its death animation");
}
