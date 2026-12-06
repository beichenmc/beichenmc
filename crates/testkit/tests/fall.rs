//! fall.js in-process: a 10-block drop must cost exactly 7 HP
//! (vanilla `LivingEntity.hurt` → `max(0, floor(fallDistance - 3))` = 7;
//! baseline `fall_10_damage: 7`, `fall_hp_after: 13`).
//!
//! The server accumulates `fall_distance` from client position packets
//! (`play.rs` `move_player`), so the client drives a free-fall: vanilla
//! gravity 0.08 m/tick, ×0.98 drag, each step a `move_player_pos` with
//! `on_ground=false`, landing packet `on_ground=true`.
//!
//! Water landings (`Entity.updateFluidInteraction`, `Entity`:
//! `resetFallDistance` every tick the entity box touches water, the whole
//! box and not one block) are pinned here for players and mobs.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_serverbound as sb;

/// Drive a free-fall from the current position until `y <= floor_y`, then
/// land. Positions follow vanilla gravity semantics for a falling player.
/// `at_step` runs before each position packet with the current feet y.
fn fall_with(c: &mut FakeClient, srv: &mut TestServer, floor_y: f64, mut at_step: impl FnMut(&mut TestServer, f64)) {
    let mut vy = 0.0f64;
    let mut y = c.pos.y;
    let mut guard = 0;
    while y > floor_y {
        at_step(srv, y);
        vy = (vy - 0.08) * 0.98;
        let next = y + vy;
        // Landing packet: feet on the surface, on_ground=true → the server
        // banks `last_fall_distance` for `tick_fall`. Never claim a position
        // inside the floor — that's a `moved wrongly` reject (the teleport
        // resets fall_distance, erasing the fall).
        let (y_next, ground) = if next <= floor_y { (floor_y, true) } else { (next, false) };
        c.send(
            sb::MovePlayerPos::ID,
            &sb::MovePlayerPos {
                x: c.pos.x,
                y: y_next,
                z: c.pos.z,
                on_ground: ground,
                horizontal_collision: false,
            },
        );
        y = y_next;
        c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
        srv.tick();
        c.pump(srv);
        guard += 1;
        assert!(guard < 600, "fall from {} never reached {}", c.pos.y, floor_y);
    }
    c.pos.y = floor_y;
    c.on_ground = true;
    c.sync(srv, 10);
}

/// Drive a free-fall from the current position until `y <= floor_y`, then
/// land. Positions follow vanilla gravity semantics for a falling player.
fn fall_to(c: &mut FakeClient, srv: &mut TestServer, floor_y: f64) {
    fall_with(c, srv, floor_y, |_, _| {});
}

#[test]
fn fall_10_blocks_damages_7() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();

    let mut c = FakeClient::connect(&mut srv, "FallA");
    assert!(c.joined, "{:?}", c.kicked);
    srv.tp("FallA", 8.0, 201.0, 8.0);
    c.sync(&mut srv, 8);

    let hp0 = srv.health("FallA");
    assert_eq!(hp0, 20.0, "fresh join should be full health");

    // Feet leave y=211, land on the stone top at y=201 → fallHeight 10.
    srv.tp("FallA", 8.0, 211.0, 8.0);
    c.sync(&mut srv, 8);
    fall_to(&mut c, &mut srv, 201.0);

    let hp = srv.health("FallA");
    assert!(
        (hp - 13.0).abs() < 0.01,
        "fall_10: expected health 13 (baseline fall_10_damage=7), got {hp}"
    );
    // Client-side mirror agrees (set_health packet applied).
    assert!(
        (c.health - 13.0).abs() < 0.01,
        "client health mirror = {} expected 13",
        c.health
    );
}

#[test]
fn fall_3_blocks_is_safe() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "FallB");
    srv.tp("FallB", 4.0, 201.0, 4.0);
    c.sync(&mut srv, 8);

    // 3-block drop: fallDistance 3 → damage max(0, 3-3) = 0.
    srv.tp("FallB", 4.0, 204.0, 4.0);
    c.sync(&mut srv, 8);
    fall_to(&mut c, &mut srv, 201.0);
    assert_eq!(srv.health("FallB"), 20.0, "3-block fall must not damage");
}

/// A rejected `onGround=true` packet banks the fall distance for the tick
/// (`ServerGamePacketListenerImpl` runs `doCheckFallDamage` on
/// the restored position). Entering water before that tick must clear the
/// banked value too: `Entity.updateFluidInteraction` resets `fallDistance`
/// (`Entity`), and the player must not take the banked fall
/// damage later from the water floor.
#[test]
fn a_rejected_landing_banked_before_water_does_not_damage_underwater() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "FallWaterReject");
    srv.tp("FallWaterReject", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    for y in 201..=202 {
        for z in -2..=2 {
            srv.cmd(&format!("setblock 2 {y} {z} minecraft:stone"));
        }
    }
    c.sync(&mut srv, 4);
    {
        let p = srv.player_mut("FallWaterReject");
        p.on_ground = false;
        p.fall_distance = 10.0;
        p.last_fall_distance = 0.0;
    }
    let before = srv.player("FallWaterReject").pos;
    // The wall refuses the horizontal claim, but `on_ground=true` banks the
    // pre-existing fall distance for `tick_fall`.
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos {
            x: 2.5,
            y: before.y,
            z: before.z,
            on_ground: true,
            horizontal_collision: false,
        },
    );
    c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    srv.tick();
    c.pump(&mut srv);
    assert!(
        srv.player("FallWaterReject").last_fall_distance > 0.0,
        "the rejected landing banks the fall"
    );
    assert_eq!(srv.health("FallWaterReject"), 20.0, "no damage before the water move");

    // One water source at the feet, then an accepted grounded packet there:
    // the box touches water, so the banked fall must be cleared rather than
    // charged on the next tick.
    srv.cmd("setblock 0 201 0 minecraft:water");
    let pos = srv.player("FallWaterReject").pos;
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos {
            x: pos.x,
            y: pos.y,
            z: pos.z,
            on_ground: true,
            horizontal_collision: false,
        },
    );
    c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    srv.tick();
    c.pump(&mut srv);
    assert_eq!(
        srv.health("FallWaterReject"),
        20.0,
        "water entry clears the banked rejected-landing fall"
    );
    assert_eq!(srv.player("FallWaterReject").last_fall_distance, 0.0);
}

/// Control for the water tests: a 20-block fall onto dry stone costs
/// `floor(20 - 3) = 17` HP, so the water results below mean something.
#[test]
fn fall_20_blocks_onto_dry_stone_costs_17() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "FallDry");
    srv.tp("FallDry", 12.5, 201.0, 12.5);
    c.sync(&mut srv, 8);
    srv.tp("FallDry", 12.5, 221.0, 12.5);
    c.sync(&mut srv, 8);
    fall_to(&mut c, &mut srv, 201.0);
    assert!(
        (srv.health("FallDry") - 3.0).abs() < 0.01,
        "a 20-block dry fall costs 17 HP (health 3), got {}",
        srv.health("FallDry")
    );
}

/// The MLG clutch base case: a 20-block fall onto a one-block water source
/// on the stone floor (feet in the water, head out). The box touches water
/// from the tick it crosses the surface, so the fall distance is reset every
/// tick after that and the landing is not a fall (`Entity`).
#[test]
fn a_player_falling_20_blocks_into_one_block_of_water_takes_no_damage() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "WaterFallA");
    srv.tp("WaterFallA", 8.5, 201.0, 8.5);
    c.sync(&mut srv, 8);
    srv.cmd("setblock 8 201 8 minecraft:water");
    srv.tp("WaterFallA", 8.5, 221.0, 8.5);
    c.sync(&mut srv, 8);
    fall_to(&mut c, &mut srv, 201.0);
    assert_eq!(srv.health("WaterFallA"), 20.0, "landing in one block of water is not a fall");
}

/// Water placed on the landing cell the tick before the landing (a bucket
/// clutch): the player is still above the surface when the water appears and
/// has banked the whole drop, so the first tick that touches the water must
/// clear it.
#[test]
fn a_water_bucket_placed_under_a_falling_player_saves_it_from_fall_damage() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "WaterFallB");
    srv.tp("WaterFallB", 8.5, 201.0, 8.5);
    c.sync(&mut srv, 8);
    srv.tp("WaterFallB", 8.5, 221.0, 8.5);
    c.sync(&mut srv, 8);
    let mut placed = false;
    fall_with(&mut c, &mut srv, 201.0, |srv, y| {
        if !placed && y <= 202.5 {
            srv.cmd("setblock 8 201 8 minecraft:water");
            placed = true;
        }
    });
    assert!(placed, "the water was placed during the fall");
    assert_eq!(srv.health("WaterFallB"), 20.0, "a water bucket under the falling player is a clutch");
}

/// A bottom slab that is waterlogged: the player lands on the slab's top
/// (y=201.5) inside the water that fills the cell (surface at 201 + 8/9).
#[test]
fn a_fall_onto_a_waterlogged_slab_takes_no_damage() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "WaterFallC");
    srv.tp("WaterFallC", 8.5, 201.0, 8.5);
    c.sync(&mut srv, 8);
    srv.cmd("setblock 8 201 8 minecraft:oak_slab[type=bottom,waterlogged=true]");
    srv.tp("WaterFallC", 8.5, 221.0, 8.5);
    c.sync(&mut srv, 8);
    fall_to(&mut c, &mut srv, 201.5);
    assert_eq!(srv.health("WaterFallC"), 20.0, "landing on a waterlogged slab is not a fall");
}

/// Drops a zombie 20 blocks onto the stone floor, with or without one block of water on the landing
/// cell, and returns its health on landing. Midnight keeps it out of the sun: a sun-burn ignition is
/// random and its fire ticks would look like fall damage.
fn zombie_drop_health(water: bool) -> f64 {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _client = FakeClient::connect(&mut srv, "ZombieDrop");
    srv.tp("ZombieDrop", 0.5, 201.0, 0.5);
    srv.cmd("time set 18000");
    if water {
        srv.cmd("setblock 8 201 8 minecraft:water");
    }
    let zombie = mobs::summon_mob_raw(&mut srv.server, LevelId::OVERWORLD, "minecraft:zombie", Vec3::new(8.5, 221.0, 8.5))
        .expect("the zombie spawns");
    let mut ticks = 0;
    while !srv.server.entity_of(zombie).is_some_and(|e| e.on_ground) {
        srv.tick_n(1);
        ticks += 1;
        assert!(ticks < 300, "the zombie never landed");
    }
    match srv.server.entity_of(zombie).map(|e| &e.data) {
        Some(EntData::Mob(m)) => f64::from(m.living.health),
        _ => panic!("the zombie {zombie} is gone"),
    }
}

/// A zombie dropped 20 blocks onto one block of water (feet in the water). Its fall distance is cleared
/// by the `Entity.move` sweep from the feet (`FALLDAMAGE_RESETTING`, `Entity`) and by
/// `updateFluidInteraction` (`Entity`). Vanilla 26.3 oracle (dedicated server, zombie
/// summoned at y=221 over water at y=201, `time set midnight`): health 20.0 after landing, in three runs
/// (the wet zombie's fall trace matched ours tick for tick).
#[test]
fn a_mob_falling_into_shallow_water_takes_only_the_damage_vanilla_takes() {
    assert_eq!(zombie_drop_health(true), 20.0, "a zombie landing in one block of water takes no fall damage");
}

/// Control for the zombie water test: the same 20-block drop onto dry stone costs 17 HP (oracle: 3.0).
#[test]
fn a_mob_falling_20_blocks_onto_dry_stone_costs_17() {
    let health = zombie_drop_health(false);
    assert!((health - 3.0).abs() < 1e-3, "a 20-block dry drop costs 17 HP (oracle health 3.0), got {health}");
}

/// Drops a TNT minecart 20 blocks onto the stone floor, with or without one block of water on the landing
/// cell. Returns whether it is still alive after landing (`true`) or exploded (`false`).
fn tnt_cart_survives_drop(water: bool) -> bool {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _client = FakeClient::connect(&mut srv, "CartDrop");
    srv.tp("CartDrop", 0.5, 201.0, 0.5);
    srv.cmd("time set 18000");
    if water {
        srv.cmd("setblock 8 201 8 minecraft:water");
    }
    let cart = srv.summon_tagged("minecraft:tnt_minecart", 8.5, 221.0, 8.5, "tntcart", "");
    let mut ticks = 0;
    loop {
        let Some(e) = srv.server.entity_of(cart).filter(|e| !e.removed) else {
            return false;
        };
        if e.on_ground {
            return true;
        }
        ticks += 1;
        assert!(ticks < 300, "the TNT minecart never landed");
        srv.tick_n(1);
    }
}

/// `MinecartTNT.causeFallDamage` explodes a cart that lands with 3 or more blocks of fall (`MinecartTNT`).
/// A cart that falls into water has its fall distance reset every tick it touches the water, so it lands intact. Vanilla
/// 26.3 oracle (dedicated server, cart summoned at y=221 over water at y=201, midnight): the cart is on the floor at
/// y=201.0 with `fall_distance` 0.0 and no explosion; the dry control exploded.
#[test]
fn a_tnt_minecart_falling_into_one_block_of_water_does_not_explode() {
    assert!(tnt_cart_survives_drop(true), "a TNT minecart landing in water must not explode");
}

/// Control for the water cart: the same drop onto dry stone explodes the cart (oracle: the cart is gone).
#[test]
fn a_tnt_minecart_falling_20_blocks_onto_dry_stone_explodes() {
    assert!(!tnt_cart_survives_drop(false), "a 20-block dry drop explodes the TNT minecart");
}

/// `LivingEntity.travelInAir` resets the fall distance every tick a `SLOW_FALLING` entity is falling, so a 25-block
/// descent deals no fall damage; the same drop without the effect still hurts (control).
#[test]
fn slow_falling_negates_fall_damage() {
    let drop = |slow: bool| -> f32 {
        let mut srv = TestServer::new().expect("boot");
        srv.setup_platform();
        let mut c = FakeClient::connect(&mut srv, "FallSlow");
        srv.tp("FallSlow", 4.0, 201.0, 4.0);
        c.sync(&mut srv, 8);
        if slow {
            srv.cmd("effect give FallSlow minecraft:slow_falling 600 0 true");
        }
        srv.tp("FallSlow", 4.0, 226.0, 4.0);
        c.sync(&mut srv, 8);
        fall_to(&mut c, &mut srv, 201.0);
        srv.health("FallSlow")
    };
    let control = drop(false);
    assert!(control < 20.0, "a 25-block drop without slow falling must hurt, got {control}");
    assert_eq!(drop(true), 20.0, "slow falling must negate the 25-block fall damage");
}
