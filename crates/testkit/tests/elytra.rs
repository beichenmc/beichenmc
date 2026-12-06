//! Elytra gliding — the START_FALL_FLYING gate, the stop conditions and the
//! durability/`ELYTRA_GLIDE` cadence.
//!
//! Vanilla anchors:
//! - `ServerGamePacketListenerImpl` START_FALL_FLYING
//!   (`ServerGamePacketListenerImpl`).
//! - `Player.tryToStartFallFlying` (`Player`) with
//!   `Player.canGlide`/`LivingEntity.canGlide` (`Player`,
//!   `LivingEntity`) and `canGlideUsing`
//!   (`LivingEntity`).
//! - `LivingEntity.updateFallFlying` (`LivingEntity`) driven
//!   from `aiStep` and the `fallFlyTicks` tail
//!   .
//! - `Player.getDesiredPose`'s fall-flying arm (`Player`).

use beichen_player::pose;
use beichen_player::shared_flags;
use beichen_server::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::{DataComponent, ItemStack};

const N: &str = "Glider";
const FEET_Y: f64 = 201.0;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, FEET_Y, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Put an `elytra` in the player's chest armor slot (flat 6, `InventoryMenu`
/// SLOT_IDS HEAD/CHEST/LEGS/FEET = 5..=8).
fn equip_elytra(srv: &mut TestServer) {
    srv.give(N, "elytra", 1);
    let flat = srv.find_slot(N, "elytra").expect("elytra in the inventory");
    let eid = srv.eid(N);
    let p = srv.server.players.players.get_mut(&eid).unwrap();
    let stack = p.inventory.slots[flat].0.take().expect("elytra stack");
    p.inventory.slots[6].0 = Some(stack);
    p.inventory.dirty.insert(6);
    p.equipment_dirty = true;
}

fn chest_stack(srv: &TestServer) -> Option<ItemStack> {
    srv.server
        .players.players
        .get(&srv.eid(N))
        .and_then(|p| p.inventory.slots[6].0.clone())
}

fn gliding(srv: &TestServer) -> bool {
    srv.server
        .players.players
        .get(&srv.eid(N))
        .is_some_and(|p| p.shared_flag_bits & shared_flags::FALL_FLYING != 0)
}

/// Send START_FALL_FLYING (action ordinal 6, `ServerboundPlayerCommandPacket`).
fn request_glide(c: &mut FakeClient, srv: &mut TestServer) {
    c.player_command(srv, 6, 0);
}

/// `tryToStartFallFlying` needs a glider, so a bare player's request is
/// refused and `stopFallFlying` leaves the flag clear
/// (`ServerGamePacketListenerImpl`).
#[test]
fn start_is_refused_without_an_elytra() {
    let (mut srv, mut c) = boot();
    assert!(!gliding(&srv));
    request_glide(&mut c, &mut srv);
    assert!(!gliding(&srv), "no glider equipped: the request is refused");
    assert_ne!(srv.player(N).pose, pose::FALL_FLYING, "and no gliding pose");
}

/// `canGlide` is false on the ground (`LivingEntity`), so an
/// equipped elytra still cannot start a flight from a standing position.
#[test]
fn start_is_refused_on_the_ground() {
    let (mut srv, mut c) = boot();
    equip_elytra(&mut srv);
    assert!(chest_stack(&srv).is_some(), "the elytra is worn");
    c.sync(&mut srv, 2);
    assert!(srv.player(N).on_ground, "standing on the platform");
    request_glide(&mut c, &mut srv);
    assert!(!gliding(&srv), "onGround() blocks canGlide");
}

/// Airborne with a worn elytra, the same request starts the flight — flag,
/// pose and all (`Player.startFallFlying`, `Player`).
#[test]
fn start_succeeds_in_the_air_with_an_elytra() {
    let (mut srv, mut c) = boot();
    equip_elytra(&mut srv);
    c.sync(&mut srv, 2);
    // Leave the platform: a plain move packet upward clears `on_ground`.
    c.move_to(&mut srv, 0.5, FEET_Y + 3.0, 0.5, false);
    srv.player_mut(N).on_ground = false;
    srv.player_mut(N).vehicle = None;
    request_glide(&mut c, &mut srv);
    assert!(gliding(&srv), "the glider starts the flight");
    assert_eq!(srv.player(N).pose, pose::FALL_FLYING, "the pose follows the flag");
    // `LivingEntity.tick`'s tail (`LivingEntity`) bumps the
    // counter on every gliding tick; the barrier's pings already ran some, so
    // only the direction is asserted here (the cadence test pins the value).
    assert!(srv.player(N).fall_fly_ticks > 0, "the glide counter is running");
}

/// A worn elytra one point from breaking fails `canGlideUsing`'s
/// `!nextDamageWillBreak()` (`LivingEntity`), so the request is
/// refused even in the air.
#[test]
fn start_is_refused_with_a_broken_elytra() {
    let (mut srv, mut c) = boot();
    equip_elytra(&mut srv);
    c.sync(&mut srv, 2);
    {
        let eid = srv.eid(N);
        let p = srv.server.players.players.get_mut(&eid).unwrap();
        let stack = p.inventory.slots[6].0.as_mut().unwrap();
        let max = beichen_server::menu::max_damage(stack);
        stack
            .patch
            .set_named("damage", DataComponent::Int(max - 1));
        p.inventory.dirty.insert(6);
        p.equipment_dirty = true;
    }
    c.move_to(&mut srv, 0.5, FEET_Y + 3.0, 0.5, false);
    srv.player_mut(N).on_ground = false;
    srv.player_mut(N).vehicle = None;
    request_glide(&mut c, &mut srv);
    assert!(!gliding(&srv), "one point from breaking: canGlideUsing is false");
}

/// `updateFallFlying` stops the flight the tick the player is back on solid
/// ground (`LivingEntity`), clearing flag, pose and the tick
/// counter.
#[test]
fn flight_stops_on_landing() {
    let (mut srv, mut c) = boot();
    equip_elytra(&mut srv);
    c.sync(&mut srv, 2);
    c.move_to(&mut srv, 0.5, FEET_Y + 3.0, 0.5, false);
    srv.player_mut(N).on_ground = false;
    request_glide(&mut c, &mut srv);
    assert!(gliding(&srv), "flying before landing");

    // Land: `set_on_ground` + a tick runs `updateFallFlying`.
    c.move_to(&mut srv, 0.5, FEET_Y, 0.5, true);
    srv.player_mut(N).on_ground = true;
    srv.tick_n(2);
    assert!(!gliding(&srv), "onGround() clears the flag");
    assert_eq!(srv.player(N).pose, pose::STANDING, "the pose returns to STANDING");
    assert_eq!(srv.player(N).fall_fly_ticks, 0, "the counter resets");
}

/// Water does not stop an active flight in vanilla: MC-97190 is resolved
/// Works As Intended ("while gliding into water, the player continues to
/// glide"), and `canGlide` has no water clause (`LivingEntity`).
/// Only `tryToStartFallFlying` refuses to *start* in water or lava
/// (`Player`, `!isInLiquid()`).
#[test]
fn water_does_not_stop_an_active_flight_but_blocks_the_start() {
    let (mut srv, mut c) = boot();
    equip_elytra(&mut srv);
    c.sync(&mut srv, 2);
    // A one-block water pool beside the platform (the cell above the stone).
    srv.cmd("setblock 3 201 0 minecraft:water");
    srv.cmd("setblock 3 201 1 minecraft:water");
    // Start airborne over dry land, then glide into the pool.
    c.move_to(&mut srv, 0.5, FEET_Y + 3.0, 0.5, false);
    srv.player_mut(N).on_ground = false;
    request_glide(&mut c, &mut srv);
    assert!(gliding(&srv), "flying before the water");

    // Feet inside the water block at y 201 (`isInWater` reads the feet cells).
    c.move_to(&mut srv, 3.5, FEET_Y, 0.5, false);
    srv.player_mut(N).on_ground = false;
    srv.tick_n(2);
    assert!(gliding(&srv), "entering water keeps the glide (MC-97190 WAI)");

    // A fresh request while wet is refused (`!isInLiquid()`, Player).
    srv.player_mut(N).shared_flag_bits &= !shared_flags::FALL_FLYING;
    srv.player_mut(N).on_ground = false;
    request_glide(&mut c, &mut srv);
    assert!(
        !gliding(&srv),
        "tryToStartFallFlying refuses in water even with the elytra worn"
    );
}

/// Lava also refuses the start: `tryToStartFallFlying` tests `!isInLiquid()`
/// (`Player`), and `isInLiquid` is water or lava
/// (`Entity`).
#[test]
fn lava_blocks_the_start_like_water() {
    let (mut srv, mut c) = boot();
    equip_elytra(&mut srv);
    c.sync(&mut srv, 2);
    // A lava column beside the platform, at the feet height used by the water test.
    srv.cmd("setblock 3 201 0 minecraft:lava");
    srv.cmd("setblock 3 201 1 minecraft:lava");
    c.move_to(&mut srv, 3.5, FEET_Y, 0.5, false);
    srv.player_mut(N).on_ground = false;
    request_glide(&mut c, &mut srv);
    assert!(
        !gliding(&srv),
        "tryToStartFallFlying refuses in lava even with the elytra worn"
    );
}

/// `updateFallFlying`'s cadence (`LivingEntity`): with
/// `fallFlyTicks + 1 % 10 == 0` and an even `/10` interval — i.e. every 20
/// gliding ticks — one gliding stack loses exactly 1 durability. The first
/// damage lands at `fallFlyTicks == 19`.
#[test]
fn durability_drops_every_twenty_gliding_ticks() {
    let (mut srv, mut c) = boot();
    equip_elytra(&mut srv);
    c.sync(&mut srv, 2);
    c.move_to(&mut srv, 0.5, FEET_Y + 10.0, 0.5, false);
    srv.player_mut(N).on_ground = false;
    srv.player_mut(N).vehicle = None;
    request_glide(&mut c, &mut srv);
    assert!(gliding(&srv), "gliding");
    // `updateFallFlying` keys on `fallFlyTicks + 1`, so pin the counter to a
    // known phase: from 0 the first wear lands on the 20th gliding tick.
    srv.player_mut(N).fall_fly_ticks = 0;
    let start = beichen_server::menu::damage(&chest_stack(&srv).expect("elytra"));
    assert_eq!(start, 0, "a fresh elytra is undamaged");
    // Keep the player airborne for the whole window: a real glide descends
    // and would land. Pin the position each tick instead of moving.
    for _ in 0..19 {
        srv.player_mut(N).on_ground = false;
        srv.player_mut(N).pos.y = FEET_Y + 10.0;
        srv.tick();
    }
    assert!(gliding(&srv), "still gliding after 19 ticks");
    assert_eq!(
        beichen_server::menu::damage(&chest_stack(&srv).expect("elytra")),
        start,
        "no wear before the 20th gliding tick"
    );
    // The 20th gliding tick: `checkFallFlyTicks == 20`, interval 2 (even).
    srv.player_mut(N).on_ground = false;
    srv.player_mut(N).pos.y = FEET_Y + 10.0;
    srv.tick();
    assert_eq!(
        beichen_server::menu::damage(&chest_stack(&srv).expect("elytra")),
        start + 1,
        "one point of wear on the 20th gliding tick"
    );
}

/// A mob wearing an elytra glides with the vanilla `travelFallFlying` step.
///
/// `{NoAI:1b}` keeps the AI from rotating the body (which is what the glide
/// formula reads), and the whole `travel` body is then
/// `LivingEntity.travelFallFlying` (`LivingEntity`) — so the
/// port's per-tick delta must match a hand-computed trajectory from
/// `updateFallFlyingMovement` applied to the same inputs.
#[test]
fn mob_glides_along_the_vanilla_trajectory() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // A zombie is a plain `LivingEntity` with no `travel` override, spawned
    // well above the platform so nothing clips it.
    let eid = srv.summon("minecraft:zombie", 0.5, 230.0, 0.5, "{NoAI:1b,Silent:1b}");
    srv.cmd(&format!(
        "item replace entity {eid} armor.chest with minecraft:elytra"
    ));
    srv.cmd(&format!("data merge entity {eid} {{Rotation:[0.0f,0.0f]}}"));
    // Seed the gliding flag the way vanilla's `FallFlying` NBT load does.
    {
        let e = srv.server.entity_of_mut(eid).expect("zombie");
        let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
        m.living.fall_flying = true;
        m.living.fall_fly_ticks = 0;
        e.x_rot = 0.0;
        e.y_rot = 0.0;
        e.vel = Vec3::new(0.0, -0.1, 0.3);
    }

    // Hand-computed expectation, straight from the Java formula with
    // `xRot = 0` (liftForce = cos²0 = 1), look = (0, 0, 1) and gravity 0.08:
    //   y1 = -0.1 + 0.08 * (-1 + 0.75)              = -0.12
    //   convert = y1 * -0.1 * 1                    = 0.012
    //   z1 = 0.3 + convert                         = 0.312
    //   z2 = z1 + (1 * 0.3 - z1) * 0.1             = 0.2988
    //   y  = y1 * 0.9800000190734863,  z = z2 * 0.9900000095367432
    let start_pos = srv.server.entity_of(eid).expect("zombie").pos;
    let mut expect = Vec3::new(0.0, -0.1, 0.3);
    let mut expect_offset = Vec3::ZERO;
    for tick in 0..5 {
        let y1 = expect.y + 0.08 * (-1.0 + 0.75);
        // `moveHorLength` is taken from the movement BEFORE the gravity term
        // (`LivingEntity`).
        let move_hor = (expect.x * expect.x + expect.z * expect.z).sqrt();
        let convert = y1 * -0.1 * 1.0;
        let y2 = y1 + convert;
        let z1 = expect.z + convert;
        // `lookHorLength > 0` arm: pull the horizontal back toward
        // `look * moveHorLength` by 10 %, then the `0.99F` drag.
        let z2 = z1 + (1.0 * move_hor - z1) * 0.1;
        let want = Vec3::new(
            expect.x * 0.9900000095367432,
            y2 * 0.9800000190734863,
            z2 * 0.9900000095367432,
        );

        let ok = beichen_server::gameplay::glide::travel_fall_flying(&mut srv.server, eid);
        assert!(ok, "tick {tick}: travelFallFlying must take the glide branch");
        let got = srv.server.entity_of(eid).expect("zombie").vel;
        assert!(
            (got.y - want.y).abs() < 1e-9,
            "tick {tick}: delta.y {:.12} vs hand-computed {:.12}",
            got.y,
            want.y
        );
        assert!(
            (got.z - want.z).abs() < 1e-9,
            "tick {tick}: delta.z {:.12} vs hand-computed {:.12}",
            got.z,
            want.z
        );
        // The port's `pos` is the bounding-box centre while the NBT `Pos` is
        // the feet, so the trajectory is compared as movement, not absolute Y.
        expect_offset = Vec3::new(
            expect_offset.x + want.x,
            expect_offset.y + want.y,
            expect_offset.z + want.z,
        );
        expect = want;
        // The formula is closed form; keep the mob's inputs pinned the way the
        // test seeded them (the position advances, the look does not).
        if let Some(e) = srv.server.entity_of_mut(eid) {
            e.x_rot = 0.0;
            e.y_rot = 0.0;
        }
    }
    let e = srv.server.entity_of(eid).expect("zombie alive");
    assert!(
        (e.pos.y - start_pos.y - expect_offset.y).abs() < 1e-6,
        "five ticks of glide moved {:.9} on y, hand-computed {:.9}",
        e.pos.y - start_pos.y,
        expect_offset.y
    );
    assert!(
        (e.pos.z - start_pos.z - expect_offset.z).abs() < 1e-6,
        "five ticks of glide moved {:.9} on z, hand-computed {:.9}",
        e.pos.z - start_pos.z,
        expect_offset.z
    );
    assert!(
        (e.pos.z - 0.5).abs() > 0.5,
        "the glider travelled along its look (z = {})",
        e.pos.z
    );
    // `updateFallFlying` keeps the flag while `canGlide` holds (the elytra is
    // worn and the zombie is airborne).
    assert!(
        matches!(&e.data, EntData::Mob(m) if m.living.fall_flying),
        "the flight survives while the glider qualifies"
    );
}

/// `LivingEntity.addAdditionalSaveData`/`readAdditionalSaveData` round-trip
/// `FallFlying` (`LivingEntity`): a mob saved while gliding
/// loads back gliding, and one saved while not gliding loads back idle.
#[test]
fn fall_flying_survives_the_nbt_round_trip() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let eid = srv.summon("minecraft:zombie", 0.5, 205.0, 0.5, "{NoAI:1b,Silent:1b}");
    srv.tick();
    {
        let e = srv.server.entity_of_mut(eid).expect("zombie");
        let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
        m.living.fall_flying = true;
    }
    let tag = beichen_player::entity::nbt::entity_to_nbt(
        srv.server.entity_of(eid).expect("zombie"),
    );
    assert_eq!(
        tag.get_bool("FallFlying"),
        Some(true),
        "saving a glider writes FallFlying:true"
    );
    // Round-trip through the loader.
    let loaded = match beichen_player::entity::nbt::entity_from_nbt(&tag) {
        beichen_player::entity::nbt::EntityLoad::Live(e) => e,
        _ => panic!("the saved zombie must load as a live entity"),
    };
    let gliding = match loaded.data {
        EntData::Mob(m) => m.living.fall_flying,
        _ => panic!("not a mob after load"),
    };
    assert!(gliding, "the loader restores the gliding flag");

    // And the non-gliding side: an idle mob saves false and loads false.
    {
        let e = srv.server.entity_of_mut(eid).expect("zombie");
        let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
        m.living.fall_flying = false;
    }
    let tag = beichen_player::entity::nbt::entity_to_nbt(
        srv.server.entity_of(eid).expect("zombie"),
    );
    assert_eq!(tag.get_bool("FallFlying"), Some(false));
    let loaded = match beichen_player::entity::nbt::entity_from_nbt(&tag) {
        beichen_player::entity::nbt::EntityLoad::Live(e) => e,
        _ => panic!("the saved zombie must load as a live entity"),
    };
    assert!(
        !matches!(loaded.data, EntData::Mob(m) if m.living.fall_flying),
        "an idle mob loads back idle"
    );
}

/// `canGlideUsing` refuses only `nextDamageWillBreak()` (`LivingEntity`), which needs `isDamageableItem`
/// (`ItemStack`): an unbreakable elytra at `max_damage - 1` still glides, and `hurtAndBreak` never wears
/// it (`ItemStack`).
#[test]
fn an_unbreakable_elytra_glides_and_takes_no_wear() {
    let (mut srv, mut c) = boot();
    equip_elytra(&mut srv);
    c.sync(&mut srv, 2);
    let worn = {
        let eid = srv.eid(N);
        let p = srv.server.players.players.get_mut(&eid).unwrap();
        let stack = p.inventory.slots[6].0.as_mut().unwrap();
        let max = beichen_server::menu::max_damage(stack);
        stack.patch.set_named("unbreakable", DataComponent::Unit);
        stack.patch.set_named("damage", DataComponent::Int(max - 1));
        p.inventory.dirty.insert(6);
        p.equipment_dirty = true;
        max - 1
    };
    c.move_to(&mut srv, 0.5, FEET_Y + 10.0, 0.5, false);
    srv.player_mut(N).on_ground = false;
    srv.player_mut(N).vehicle = None;
    request_glide(&mut c, &mut srv);
    assert!(gliding(&srv), "an unbreakable elytra is not one point from breaking");
    srv.player_mut(N).fall_fly_ticks = 0;
    for _ in 0..20 {
        srv.player_mut(N).on_ground = false;
        srv.player_mut(N).pos.y = FEET_Y + 10.0;
        srv.tick();
    }
    assert!(gliding(&srv), "still gliding past the wear tick");
    let stack = chest_stack(&srv).expect("the elytra is still worn");
    assert_eq!(beichen_server::menu::damage(&stack), worn, "the 20th gliding tick wears nothing");
}
