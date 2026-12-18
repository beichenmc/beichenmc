//! Wave 3 Slice 1 (Core Combat, Via, Arrows, Anticheat) regression suite:
//! - C2: Spectator `Attack` packet (<=1.21.11 fallback) delegates to `handle_spectator_action`.
//! - C3: Zero-knockback damage ticks (`on_fire`, `lava`) do not send `SetEntityMotion`.
//! - C4: `ShulkerBullet` can be destroyed by melee punch, spear stab, and arrow shot with
//!   `minecraft:entity.shulker_bullet.hurt` + `minecraft:crit` particles.
//! - C5: Flaming arrow hitting a `TntMinecart` on a rail/block detonates even when `block_hit` is `Some`.
//! - C9: Anticheat `FastBreak` does not false-cancel block breaks when `on_ground` flips on STOP.

use beichen_player::entity::store::EntData;
use beichen_player::{GAMEMODE_SPECTATOR, GAMEMODE_SURVIVAL};
use beichen_server::gameplay::{entities, health, spear};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::packets::play_serverbound as sb;

fn has_shulker_hurt_sound(c: &FakeClient) -> bool {
    let expected = SoundEvent::named("minecraft:entity.shulker_bullet.hurt");
    c.all::<wp::Sound>().iter().any(|s| s.sound == expected)
}

fn spawn_stationary_shulker_bullet(srv: &mut TestServer, pos: Vec3) -> i32 {
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::ShulkerBullet {
            owner: None,
            target: None,
            move_dir: 0xFF,
            flight_steps: 0,
            td_x: 0.0,
            td_y: 0.0,
            td_z: 0.0,
        },
        pos,
        Vec3::ZERO,
        0.0,
        0.0,
        None,
    )
}

#[test]
fn c2_spectator_attack_packet_delegates_to_spectator_camera() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut watcher = FakeClient::connect(&mut srv, "SpecW");
    let mut prey = FakeClient::connect(&mut srv, "SpecP");
    srv.tp("SpecW", 0.5, 201.0, 0.5);
    srv.tp("SpecP", 2.5, 201.0, 0.5);
    watcher.sync(&mut srv, 4);
    prey.sync(&mut srv, 4);

    srv.player_mut("SpecW").gamemode = GAMEMODE_SPECTATOR;
    let target = srv.eid("SpecP");
    let hp_before = srv.health("SpecP");
    watcher.clear_journal();

    // Send legacy-style `Attack` packet while in Spectator gamemode.
    watcher.send(sb::Attack::ID, &sb::Attack { entity_id: target });
    let mut locked = false;
    for _ in 0..10 {
        watcher.sync(&mut srv, 1);
        if srv.player("SpecW").camera == Some(target) {
            locked = true;
            break;
        }
    }
    assert!(locked, "spectator Attack packet must delegate to handle_spectator_action");
    let cam: wp::SetCamera = watcher.expect(&mut srv, 3);
    assert_eq!(cam.camera_id, target);
    assert!(
        (srv.health("SpecP") - hp_before).abs() < 1e-4,
        "spectator click must never damage target"
    );
}

#[test]
fn c3_fire_and_lava_ticks_do_not_send_set_entity_motion() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "BurnP");
    srv.tp("BurnP", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    let pid = srv.eid("BurnP");
    // Simulate stale downward server velocity while player tries to jump/swim.
    srv.player_mut("BurnP").delta = Vec3::new(0.0, -0.0784, 0.0);
    srv.player_mut("BurnP").velocity_sync = false;
    c.clear_journal();

    let hp_before = srv.health("BurnP");
    let fire_src = health::mk_simple_source("minecraft:on_fire");
    health::hurt_player_full(&mut srv.server, pid, fire_src, 1.0, None, None);
    assert!(
        !srv.player("BurnP").velocity_sync,
        "zero-knockback on_fire tick must not arm velocity_sync"
    );
    c.sync(&mut srv, 2);
    assert!(srv.health("BurnP") < hp_before, "fire tick must still deal damage");
    assert!(
        !c.saw::<wp::SetEntityMotion>(),
        "on_fire tick must not send SetEntityMotion with stale p.delta"
    );

    // Advance past damage cooldown and verify lava damage tick too.
    c.sync(&mut srv, 15);
    srv.player_mut("BurnP").delta = Vec3::new(0.0, -0.02, 0.0);
    c.clear_journal();
    let lava_src = health::mk_simple_source("minecraft:lava");
    health::hurt_player_full(&mut srv.server, pid, lava_src, 4.0, None, None);
    assert!(
        !srv.player("BurnP").velocity_sync,
        "zero-knockback lava tick must not arm velocity_sync"
    );
    c.sync(&mut srv, 2);
    assert!(
        !c.saw::<wp::SetEntityMotion>(),
        "lava tick must not send SetEntityMotion"
    );

    // Control: directional knockback damage MUST still arm velocity_sync and send SetEntityMotion.
    c.sync(&mut srv, 15);
    c.clear_journal();
    let mut kb_src = health::mk_simple_source("minecraft:mob_attack");
    kb_src.source_position = Some((2.5, 201.0, 0.5));
    health::hurt_player_full(&mut srv.server, pid, kb_src, 2.0, None, None);
    assert!(
        srv.player("BurnP").velocity_sync,
        "directional knockback hit must arm velocity_sync"
    );
    c.sync(&mut srv, 2);
    assert!(
        c.saw::<wp::SetEntityMotion>(),
        "directional knockback hit must send SetEntityMotion"
    );
}

#[test]
fn c4_shulker_bullet_destroyed_by_melee_spear_and_arrow() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "ShulkH");
    srv.tp("ShulkH", 0.5, 201.0, 0.5);
    srv.player_mut("ShulkH").gamemode = GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    let pid = srv.eid("ShulkH");

    // 1. Melee punch destroys the bullet with hurt sound + crit particles.
    let bullet_melee = spawn_stationary_shulker_bullet(&mut srv, Vec3::new(2.0, 202.0, 0.5));
    c.sync(&mut srv, 1);
    c.clear_journal();
    c.attack_from_here(&mut srv, bullet_melee);
    c.sync(&mut srv, 2);
    assert!(
        srv.server.entity_of(bullet_melee).is_none_or(|e| e.removed),
        "melee punch must destroy ShulkerBullet"
    );
    assert!(
        has_shulker_hurt_sound(&c),
        "melee hit on ShulkerBullet must play minecraft:entity.shulker_bullet.hurt"
    );
    assert!(
        c.saw::<wp::LevelParticles>(),
        "melee hit on ShulkerBullet must emit CRIT particles"
    );

    // 2. Spear stab destroys the bullet.
    srv.give("ShulkH", "minecraft:iron_spear", 1);
    c.hold(&mut srv, "minecraft:iron_spear");
    let bullet_spear = spawn_stationary_shulker_bullet(&mut srv, Vec3::new(3.0, 202.5, 0.5));
    {
        let p = srv.player_mut("ShulkH");
        p.y_rot = -90.0;
        p.x_rot = 0.0;
        p.attack_strength_ticks = 100;
    }
    c.sync(&mut srv, 1);
    c.clear_journal();
    spear::handle_stab(&mut srv.server, pid);
    c.sync(&mut srv, 2);
    assert!(
        srv.server.entity_of(bullet_spear).is_none_or(|e| e.removed),
        "spear stab must destroy ShulkerBullet"
    );
    assert!(
        has_shulker_hurt_sound(&c),
        "spear stab on ShulkerBullet must play hurt sound"
    );

    // 3. Arrow shot destroys the bullet.
    let bullet_arrow = spawn_stationary_shulker_bullet(&mut srv, Vec3::new(5.5, 202.0, 0.5));
    let arrow = entities::spawn_entity(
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
            owner: Some(pid),
            spectral: false,
            potion: None,
            fired_from_weapon: None,
            potion_scale: 1.0,
            pierced_killed: Vec::new(),
            pickup_item: None,
        },
        Vec3::new(2.5, 202.0, 0.5),
        Vec3::new(2.5, 0.0, 0.0),
        0.0,
        0.0,
        Some(pid),
    );
    c.clear_journal();
    for _ in 0..8 {
        c.sync(&mut srv, 1);
        if srv.server.entity_of(bullet_arrow).is_none_or(|e| e.removed) {
            break;
        }
    }
    assert!(
        srv.server.entity_of(bullet_arrow).is_none_or(|e| e.removed),
        "arrow must destroy ShulkerBullet"
    );
    assert!(
        srv.server.entity_of(arrow).is_none_or(|e| e.removed),
        "non-piercing arrow should discard after destroying ShulkerBullet"
    );
    assert!(
        has_shulker_hurt_sound(&c),
        "arrow hit on ShulkerBullet must play hurt sound"
    );
}

#[test]
fn c5_flaming_arrow_detonates_tnt_minecart_on_rail_against_block() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "CartS");
    srv.tp("CartS", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let pid = srv.eid("CartS");

    // Place a rail at (4, 201, 0) and a solid stone backstop right behind it at (5, 201, 0)
    // so a fast flaming arrow hits BOTH the TNT minecart and the stone block in the SAME tick
    // (`result.block_hit` is `Some`).
    srv.cmd("setblock 4 201 0 minecraft:rail");
    srv.cmd("setblock 5 201 0 minecraft:stone");
    srv.cmd("summon minecraft:tnt_minecart 4.5 201.1 0.5 {}");
    c.sync(&mut srv, 2);

    let cart_eid = srv
        .server
        .level(LevelId::OVERWORLD)
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::MinecartTnt { .. }))
        .map(|e| e.eid)
        .expect("tnt_minecart spawned");

    let arrow = entities::spawn_entity(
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
            owner: Some(pid),
            spectral: false,
            potion: None,
            fired_from_weapon: None,
            potion_scale: 1.0,
            pierced_killed: Vec::new(),
            pickup_item: None,
        },
        Vec3::new(3.0, 201.4, 0.5),
        Vec3::new(3.0, 0.0, 0.0),
        0.0,
        0.0,
        Some(pid),
    );
    if let Some(e) = srv.server.entity_of_mut(arrow) {
        e.remaining_fire_ticks = 100;
    }

    c.clear_journal();
    c.sync(&mut srv, 3);
    assert!(
        srv.server.entity_of(cart_eid).is_none_or(|e| e.removed),
        "flaming arrow must detonate TNT minecart even when block_hit is Some on the same tick"
    );
    assert!(
        srv.server
            .level(LevelId::OVERWORLD)
            .world
            .block_state(BlockPos::new(4, 201, 0))
            .is_air()
            && srv
                .server
                .level(LevelId::OVERWORLD)
                .world
                .block_state(BlockPos::new(5, 201, 0))
                .is_air(),
        "detonated TNT minecart must blast the rail and stone backstop block"
    );
}

#[test]
fn c9_fastbreak_does_not_false_cancel_when_on_ground_flips_on_stop() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Enable anticheat FastBreak mitigation (`CancelBlock` active immediately on first flag).
    srv.server.0.services.anticheat.engine.config = serde_json::from_str(
        r#"{"enabled":true,"mode":"mitigate","checks":{"fast_break":{"enabled":true,"mode":"mitigate","mitigate_vl":0.0}}}"#,
    )
    .expect("anticheat config");

    let mut c = FakeClient::connect(&mut srv, "DigP");
    srv.tp("DigP", 0.5, 201.0, 0.5);
    srv.player_mut("DigP").gamemode = GAMEMODE_SURVIVAL;
    srv.give("DigP", "minecraft:diamond_pickaxe", 1);
    c.hold(&mut srv, "minecraft:diamond_pickaxe");
    c.sync(&mut srv, 4);

    // 1. Legitimate grounded dig of stone (~6 ticks), flipping `on_ground = false` on STOP tick.
    let pos = BlockPos::new(2, 201, 0);
    srv.cmd("setblock 2 201 0 minecraft:stone");
    c.sync(&mut srv, 1);

    srv.player_mut("DigP").on_ground = true;
    c.send_start_dig(pos, 4);
    for _ in 0..6 {
        srv.player_mut("DigP").on_ground = true;
        c.sync(&mut srv, 1);
    }
    // Simulate jump / step-off / levitation on the STOP tick.
    srv.player_mut("DigP").on_ground = false;
    srv.player_mut("DigP").delta.y = 0.42;
    c.stop_dig_from_here(&mut srv, pos, 4);
    c.sync(&mut srv, 1);

    assert!(
        srv.server.level(LevelId::OVERWORLD).world.block_state(pos).is_air(),
        "stone mined grounded and stopped while airborne must break cleanly (no FastBreak rollback)"
    );

    // 2. Control: genuine airborne FastBreak (airborne from START through STOP after 2 ticks)
    // must still be cancelled and rolled back.
    let pos2 = BlockPos::new(2, 201, 1);
    srv.cmd("setblock 2 201 1 minecraft:stone");
    c.sync(&mut srv, 1);

    srv.player_mut("DigP").on_ground = false;
    srv.player_mut("DigP").delta.y = 0.0;
    c.send_start_dig(pos2, 4);
    for _ in 0..2 {
        srv.player_mut("DigP").on_ground = false;
        srv.player_mut("DigP").delta.y = 0.0;
        c.sync(&mut srv, 1);
    }
    srv.player_mut("DigP").on_ground = false;
    c.stop_dig_from_here(&mut srv, pos2, 4);
    c.sync(&mut srv, 1);

    assert!(
        !srv.server.level(LevelId::OVERWORLD).world.block_state(pos2).is_air(),
        "genuine airborne FastBreak after 2 ticks must still be cancelled"
    );
}
