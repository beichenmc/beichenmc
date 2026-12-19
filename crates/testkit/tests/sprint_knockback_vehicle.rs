//! Sprint-hit knockback tail (`Player.attack` -> `causeExtraKnockback`) on vehicles, and the
//! sprint drop only happening when sprint knockback actually fired.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "SprintKb";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "wooden_sword", 1);
    c.hold(&mut srv, "wooden_sword");
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 25);
    (srv, c)
}

fn set_sprint(srv: &mut TestServer, on: bool) {
    let p = srv.player_mut(N);
    if on {
        p.shared_flag_bits |= beichen_player::shared_flags::SPRINTING;
    } else {
        p.shared_flag_bits &= !beichen_player::shared_flags::SPRINTING;
    }
}

#[test]
fn full_strength_sprint_hit_pushes_a_boat_and_drops_sprint() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd("summon minecraft:oak_boat 0.5 201.0 2.0");
    assert!(out.contains("Summoned"), "{out}");
    let boat = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::Boat(_)))
        .map(|e| e.eid)
        .expect("boat");
    set_sprint(&mut srv, true);
    c.attack_queued(boat);
    c.sync(&mut srv, 1);
    let e = srv.server.entity_of(boat).expect("boat survives one wooden-sword hit");
    assert!(e.vel.z > 0.1, "boat is pushed away from the attacker (yaw 0 -> +z): {:?}", e.vel);
    assert!(e.vel.y > 0.0, "upward impulse: {:?}", e.vel);
    assert!(!srv.player(N).is_sprinting(), "sprint knockback clears attacker sprint");
}

#[test]
fn weak_sprint_hit_on_a_mob_keeps_sprint() {
    let (mut srv, mut c) = boot();
    let zombie = srv.summon(
        "minecraft:zombie",
        0.5,
        201.0,
        1.5,
        "{NoAI:1b,Silent:1b,PersistenceRequired:1b}",
    );
    c.attack(&mut srv, zombie); // resets the attack strength ticker
    set_sprint(&mut srv, true);
    c.attack_queued(zombie); // immediately after: weak (< 0.9) swing
    c.sync(&mut srv, 1);
    assert!(srv.player(N).is_sprinting(), "a weak sprinting hit fires no sprint knockback, so sprint stays");
}

#[test]
fn knockback_two_pushes_tnt_minecart_and_regular_minecart() {
    // Non-sprint Knockback II wooden sword (4.0 * 10 = 40.0 <= 40.0, so cart survives):
    // vanilla `getKnockback` = 2 / 2 = 1.0 along facing (+Z for yaw 0).
    let (mut srv, mut c) = boot();
    srv.cmd("item replace entity SprintKb weapon.mainhand with minecraft:wooden_sword[enchantments={knockback:2}]");
    c.sync(&mut srv, 2);
    srv.cmd("fill 0 201 0 0 201 6 minecraft:rail");
    srv.cmd("summon minecraft:tnt_minecart 0.5 201.1 2.0 {}");
    c.sync(&mut srv, 1);
    let cart = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::MinecartTnt { .. }))
        .map(|e| e.eid)
        .expect("tnt minecart");
    srv.player_mut(N).y_rot = 0.0;
    srv.player_mut(N).attack_strength_ticks = 100;
    set_sprint(&mut srv, false);
    c.attack(&mut srv, cart);
    // On rail, velocity is clamped to max_speed=0.4 and damped by 0.96, so check vel/pos moved substantially along +Z.
    let e = srv.server.entity_of(cart).expect("tnt minecart survives wooden sword");
    assert!(
        e.vel.z > 0.3 && e.feet_pos().z > 2.2,
        "KB2 non-sprint hit must launch TNT minecart along +Z: vel={:?} pos={:?}",
        e.vel,
        e.feet_pos()
    );

    // Sprint + Knockback II on a regular minecart off rails (1.0 + 0.5 = 1.5 horizontal, +0.1 vertical).
    let (mut srv, mut c) = boot();
    srv.cmd("item replace entity SprintKb weapon.mainhand with minecraft:wooden_sword[enchantments={knockback:2}]");
    c.sync(&mut srv, 2);
    srv.cmd("summon minecraft:minecart 0.5 201.0 2.0 {}");
    c.sync(&mut srv, 1);
    let cart = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::Minecart(_)))
        .map(|e| e.eid)
        .expect("minecart");
    srv.player_mut(N).y_rot = 0.0;
    srv.player_mut(N).attack_strength_ticks = 100;
    set_sprint(&mut srv, true);
    let pid = srv.eid(N);
    beichen_server::gameplay::combat::handle_attack(&mut srv.server, pid, cart);
    let e = srv.server.entity_of(cart).expect("minecart survives");
    assert!(
        (e.vel.z - 1.5).abs() < 1e-4 && (e.vel.y - 0.1).abs() < 1e-4,
        "sprint + KB2 must add 1.5 horizontal and 0.1 vertical velocity immediately: {:?}",
        e.vel
    );
    assert!(!srv.player(N).is_sprinting(), "sprint cleared after vehicle KB hit");

    // Non-sprint KB2 on a rolling TNT minecart primes fuse AND applies 1.0 horizontal KB.
    let (mut srv, mut c) = boot();
    srv.cmd("item replace entity SprintKb weapon.mainhand with minecraft:diamond_sword[enchantments={knockback:2}]");
    c.sync(&mut srv, 2);
    srv.cmd("summon minecraft:tnt_minecart 0.5 201.0 2.0 {Motion:[0.0,0.0,0.12]}");
    c.sync(&mut srv, 1);
    let cart = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::MinecartTnt { .. }))
        .map(|e| e.eid)
        .expect("rolling tnt minecart");
    srv.player_mut(N).y_rot = 0.0;
    srv.player_mut(N).attack_strength_ticks = 100;
    set_sprint(&mut srv, false);
    let pid = srv.eid(N);
    beichen_server::gameplay::combat::handle_attack(&mut srv.server, pid, cart);
    let e = srv.server.entity_of(cart).expect("rolling tnt minecart survives and primes");
    assert!(
        matches!(e.data, EntData::MinecartTnt { fuse, .. } if fuse >= 0),
        "rolling tnt minecart should be primed"
    );
    assert!(
        e.vel.z > 1.05,
        "non-sprint KB2 must add +1.0 to rolling TNT minecart velocity: {:?}",
        e.vel
    );
}

#[test]
fn walking_player_pushes_stationary_tnt_minecart() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill 0 201 -4 0 201 6 minecraft:rail");
    srv.cmd("summon minecraft:tnt_minecart 0.5 201.1 1.0 {}");
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 1);
    let cart = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::MinecartTnt { .. }))
        .map(|e| e.eid)
        .expect("tnt minecart");
    let z0 = srv.server.entity_of(cart).unwrap().feet_pos().z;
    srv.tick_n(3);
    let e = srv.server.entity_of(cart).expect("tnt minecart");
    assert!(
        e.feet_pos().z > z0 + 0.05,
        "overlapping player must push stationary TNT minecart along +Z: {z0} -> {} (vel {:?})",
        e.feet_pos().z,
        e.vel
    );
}
