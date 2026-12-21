//! Riders on a player and boat dismounts/hits (E5 rows 20, 21 and the boat part of 39).
//!
//! - A mob hat is a mob linked onto its player (`spawn_mob_hat_on`, `plugins/api/entity.rs`:
//!   `e.vehicle = Some(player)`, `p.passengers.push(hat)`). `Entity.positionRider`
//!   (`Entity`) seats it at the player's passenger attachment point, the top of
//!   the player's box for its pose, every tick, so it follows the head.
//! - A boat dismount sets the pose it fitted (`AbstractBoat.getDismountLocationForPassenger`,
//!   `AbstractBoat`), and a removed vehicle stops its riders (`Entity.setRemoved`,
//!   `Entity`).
//! - `VehicleEntity.hurtServer` (`VehicleEntity`): damage * 10 accumulates, decays by
//!   one per tick, and past 40 the boat is destroyed.

use beichen_player::movement::PLAYER_HEIGHT;
use beichen_player::pose;
use beichen_server::gameplay::passengers;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "SeatBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    // Survival: a creative hit discards a boat (`VehicleEntity`), which is not what these tests measure.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// Dry stone floor at y=200 with open air above it, so a boat on it has dry land around.
fn dry_floor(srv: &mut TestServer) {
    srv.cmd("fill -3 200 -3 3 200 3 minecraft:stone");
    srv.cmd("fill -3 201 -3 3 205 3 minecraft:air");
}

/// The hat is seated at the head: same x/z as the player and its feet one standing box above the
/// player's feet (`Entity.positionRider`, default attachment at the box height).
fn assert_seated_on_head(srv: &TestServer, hat: i32) {
    let head = srv.player(N).pos;
    let feet = srv.server.entity_of(hat).expect("hat").feet_pos();
    assert!(
        (feet.x - head.x).abs() < 1e-9 && (feet.z - head.z).abs() < 1e-9,
        "hat {feet:?} is not over the player {head:?}"
    );
    assert!(
        (feet.y - (head.y + PLAYER_HEIGHT)).abs() < 1e-9,
        "hat feet {feet:?} are not at the player's head (feet {head:?})"
    );
}

/// A mob linked onto a player (the UHC mob hat link) is seated at the player's head every tick and
/// follows the player when it moves.
#[test]
fn a_mob_hat_sits_on_its_players_head_and_follows_the_player() {
    let (mut srv, mut c) = boot();
    dry_floor(&mut srv);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let player = srv.eid(N);
    let hat = srv.summon("minecraft:chicken", 0.5, 201.0, 3.5, "{NoAI:1b}");
    // `spawn_mob_hat`: the link on both ends (it does not go through `passengers::mount`, which
    // refuses player vehicles).
    srv.server.entity_of_mut(hat).expect("hat").vehicle = Some(player);
    srv.server.players.players.get_mut(&player).expect("player").passengers.push(hat);
    srv.tick_n(1);
    assert_seated_on_head(&srv, hat);

    srv.tp(N, 3.5, 201.0, 0.5);
    srv.tick_n(1);
    assert_seated_on_head(&srv, hat);
}

/// `AbstractBoat.getDismountLocationForPassenger` calls `passenger.setPose(dismountPose)` for the
/// pose whose box fitted at the landing spot. A prone rider leaving a boat on dry land stands.
#[test]
fn a_rider_leaving_a_boat_on_land_takes_the_pose_it_fitted() {
    let (mut srv, mut c) = boot();
    dry_floor(&mut srv);
    srv.tp(N, 0.5, 201.0, 2.5);
    c.sync(&mut srv, 4);
    let player = srv.eid(N);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, boat, 0);
    assert_eq!(srv.player(N).vehicle, Some(boat), "the rider is in the boat");

    srv.player_mut(N).pose = pose::SWIMMING;
    passengers::dismount(&mut srv.server, player);
    // Checked before any tick: the pose must be the one the search fitted, not a later re-pose.
    assert_eq!(srv.player(N).vehicle, None, "the rider left the boat");
    assert_eq!(srv.player(N).pose, pose::STANDING, "the standing box fitted the landing spot");
    let p = srv.player(N).pos;
    let b = srv.server.entity_of(boat).expect("boat").feet_pos();
    assert!(
        (p.x - b.x).abs().max((p.z - b.z).abs()) >= 0.9,
        "the rider landed outside the boat's footprint: rider {p:?}, boat {b:?}"
    );

    c.sync(&mut srv, 2);
    assert!(
        c.all::<wp::SetPassengers>()
            .iter()
            .any(|s| s.vehicle == boat && s.passengers.is_empty()),
        "the rider's client got the cleared passenger list"
    );
}

/// A full-charge diamond sword hit from outside the boat reaches `VehicleEntity.hurtServer`: 7 * 10
/// accumulated damage is past the 40 break threshold in one hit.
#[test]
fn a_full_charge_sword_hit_from_outside_breaks_a_boat() {
    let (mut srv, mut c) = boot();
    dry_floor(&mut srv);
    srv.tp(N, 0.5, 201.0, 2.5);
    srv.give(N, "diamond_sword", 1);
    c.sync(&mut srv, 4);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    c.hold(&mut srv, "diamond_sword");
    c.look_at(&mut srv, Vec3 { x: 0.5, y: 201.3, z: 0.5 });
    // The diamond sword recharges in about 13 ticks; 30 ticks is a full charge.
    c.sync(&mut srv, 30);
    c.attack(&mut srv, boat);
    c.sync(&mut srv, 2);
    assert!(
        srv.server.entity_of(boat).is_none_or(|e| e.removed),
        "a full-charge sword hit from outside breaks the boat"
    );
}

/// The rider may hit the boat it sits in. A non-breaking hit must not lift the rider: it stays
/// seated, and its feet stay at the height they had before the hit.
#[test]
fn a_seated_rider_hitting_its_boat_keeps_its_seat_without_a_lift() {
    let (mut srv, mut c) = boot();
    dry_floor(&mut srv);
    srv.tp(N, 0.5, 201.0, 2.5);
    c.sync(&mut srv, 4);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, boat, 0);
    assert_eq!(srv.player(N).vehicle, Some(boat), "the rider is in the boat");
    let before = srv.player(N).pos;
    // Bare hand at full charge: 1 * 10 damage, well under the break threshold.
    c.sync(&mut srv, 10);
    c.attack(&mut srv, boat);
    c.sync(&mut srv, 4);
    assert_eq!(srv.player(N).vehicle, Some(boat), "the hit does not dismount the rider");
    let after = srv.player(N).pos;
    assert!(
        (after.y - before.y).abs() < 1e-9,
        "the rider was lifted by the hit: feet y {} -> {}",
        before.y,
        after.y
    );
}

/// `Entity.setRemoved` stops the riders of a removed vehicle: breaking a boat under its rider takes the rider off
/// it, with the cleared list sent to its client. The rider takes the removed-vehicle exit (`LivingEntity.dismountVehicle`,
/// `LivingEntity`): its own x/z at the boat's height, which is the boat's own cell when nothing blocks it
/// (`findFreePosition` keeps the closest free box, and the boat is not a block), not a search for a place outside it.
#[test]
fn breaking_the_boat_under_its_rider_stops_the_rider() {
    let (mut srv, mut c) = boot();
    dry_floor(&mut srv);
    srv.tp(N, 0.5, 201.0, 2.5);
    srv.give(N, "diamond_sword", 1);
    c.sync(&mut srv, 4);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, boat, 0);
    assert_eq!(srv.player(N).vehicle, Some(boat), "the rider is in the boat");
    let b = srv.server.entity_of(boat).expect("boat").feet_pos();
    c.hold(&mut srv, "diamond_sword");
    c.look_at(&mut srv, Vec3 { x: 0.5, y: 201.3, z: 0.5 });
    c.sync(&mut srv, 30);
    c.attack(&mut srv, boat);
    c.sync(&mut srv, 2);
    assert!(srv.server.entity_of(boat).is_none_or(|e| e.removed), "the seated hit breaks the boat");
    assert_eq!(srv.player(N).vehicle, None, "the rider is off the broken boat");
    let p = srv.player(N).pos;
    assert!(
        (p.x - b.x).abs() < 0.5 && (p.z - b.z).abs() < 0.5,
        "the rider stays at its own x/z over the broken boat (removed-vehicle exit): rider {p:?}, boat {b:?}"
    );
    c.sync(&mut srv, 2);
    assert!(
        c.all::<wp::SetPassengers>()
            .iter()
            .any(|s| s.vehicle == boat && s.passengers.is_empty()),
        "the rider's client got the cleared passenger list"
    );
}

/// A boat on the dry floor with the player two blocks south, holding a wooden sword: a full-charge hit is 4 damage, which
/// `VehicleEntity.hurtServer` turns into 40 accumulated damage (`damage * 10`), not past the 40 break threshold.
fn wooden_sword_boat(srv: &mut TestServer, c: &mut FakeClient) -> i32 {
    dry_floor(srv);
    srv.tp(N, 0.5, 201.0, 2.5);
    srv.give(N, "wooden_sword", 1);
    c.sync(srv, 4);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    c.hold(srv, "wooden_sword");
    c.look_at(srv, Vec3 { x: 0.5, y: 201.3, z: 0.5 });
    boat
}

/// One full-charge wooden sword hit from outside the boat, `wait` ticks after the previous hit.
fn wooden_hit(srv: &mut TestServer, c: &mut FakeClient, boat: i32, wait: u32) {
    c.sync(srv, wait);
    c.attack(srv, boat);
    c.sync(srv, 2);
}

fn boat_broken(srv: &TestServer, boat: i32) -> bool {
    srv.server.entity_of(boat).is_none_or(|e| e.removed)
}

/// `VehicleEntity.hurtServer` (`VehicleEntity`) accumulates damage: one full-charge wooden hit leaves 40,
/// which is not past the threshold, so the boat stands.
#[test]
fn one_full_charge_wooden_hit_does_not_break_a_boat() {
    let (mut srv, mut c) = boot();
    let boat = wooden_sword_boat(&mut srv, &mut c);
    wooden_hit(&mut srv, &mut c, boat, 30);
    assert!(!boat_broken(&srv, boat), "40 accumulated damage is not past 40: the boat stands");
}

/// Two quick full-charge wooden hits break a boat that one does not. The first leaves 40; the damage drops by 1 per tick
/// (`AbstractBoat`), so 32 ticks later it is 8, and the second hit's 40 makes 48, past the threshold.
#[test]
fn two_quick_wooden_hits_break_a_boat_one_hit_does_not() {
    let (mut srv, mut c) = boot();
    let boat = wooden_sword_boat(&mut srv, &mut c);
    wooden_hit(&mut srv, &mut c, boat, 30);
    assert!(!boat_broken(&srv, boat), "one hit leaves the boat standing");
    wooden_hit(&mut srv, &mut c, boat, 30);
    assert!(boat_broken(&srv, boat), "the second hit, 32 ticks after the first, takes the accumulated damage past 40");
}

/// The same two hits spaced out: 62 ticks apart the first hit's 40 has drained to 0, so the second reads exactly 40,
/// not past the threshold, and the boat stands.
#[test]
fn two_wooden_hits_spaced_out_do_not_break_a_boat() {
    let (mut srv, mut c) = boot();
    let boat = wooden_sword_boat(&mut srv, &mut c);
    wooden_hit(&mut srv, &mut c, boat, 30);
    wooden_hit(&mut srv, &mut c, boat, 60);
    assert!(!boat_broken(&srv, boat), "the decay drained the first hit before the second: the boat stands");
}

// ---------------------------------------------------------------------------
// Seats and per-family dismount exits (26.3 `Entity.positionRider`,
// `getDismountLocationForPassenger` per vehicle).
// ---------------------------------------------------------------------------

/// The stone floor with open air above that every seat/dismount assertion here stands on.
fn flat_floor(srv: &mut TestServer) {
    srv.cmd("fill -6 200 -6 6 200 6 minecraft:stone");
    srv.cmd("fill -6 201 -6 6 206 6 minecraft:air");
}

/// Mount the player on `vehicle`, tick once so `tick_riders` seats it
/// (`Entity.rideTick` → `positionRider`), and return the rider's feet.
fn seat(srv: &mut TestServer, vehicle: i32) -> Vec3 {
    let player = srv.eid(N);
    assert!(passengers::mount(&mut srv.server, player, vehicle), "the player mounts");
    srv.tick_n(1);
    assert_eq!(srv.player(N).vehicle, Some(vehicle), "the player is seated");
    srv.player(N).pos
}

/// `Boat.rideHeight` is `height / 3` = 0.1875 of the 0.5625-high box (`Boat`); the
/// `Raft`/`ChestRaft` override (`Raft`, `ChestRaft`) is `height * 0.8888889`
/// = 0.5. The registry name decides which branch an entity takes — the `minecraft:` namespace
/// itself contains `raft`, so a prefix-free `contains` would raft every boat.
#[test]
fn an_oak_boat_seats_its_rider_at_boat_ride_height_not_raft() {
    let (mut srv, _c) = boot();
    flat_floor(&mut srv);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    let p = seat(&mut srv, boat);
    assert!(
        (p.y - (201.0 + 0.1875)).abs() < 1e-6,
        "the oak boat seats at rideHeight 0.1875, not the raft's 0.5: rider {p:?}"
    );
}

/// `bamboo_raft` is the one `Raft` type: its rider sits at `0.5625 * 0.8888889` = 0.5
/// (`Raft`), above the oak boat's 0.1875 seat.
#[test]
fn a_bamboo_raft_seats_its_rider_at_raft_ride_height() {
    let (mut srv, _c) = boot();
    flat_floor(&mut srv);
    let raft = srv.summon("minecraft:bamboo_raft", 0.5, 201.0, 0.5, "{}");
    let p = seat(&mut srv, raft);
    assert!(
        (p.y - (201.0 + 0.5)).abs() < 1e-6,
        "the bamboo raft seats at rideHeight 0.5: rider {p:?}"
    );
}

/// `EntityTypes.MINECART` `passengerAttachments(0.1875F)` (`EntityTypes`).
#[test]
fn a_minecart_seats_its_rider_at_the_1875_attachment() {
    let (mut srv, _c) = boot();
    flat_floor(&mut srv);
    let cart = srv.summon("minecraft:minecart", 0.5, 201.0, 0.5, "{}");
    let p = seat(&mut srv, cart);
    let c0 = srv.server.entity_of(cart).expect("cart").feet_pos();
    assert!(
        (p.x - c0.x).abs() < 1e-6 && (p.z - c0.z).abs() < 1e-6 && (p.y - (c0.y + 0.1875)).abs() < 1e-6,
        "the cart seat is (0, 0.1875, 0) over its feet {c0:?}: rider {p:?}"
    );
}

/// `EntityTypes.HORSE` `passengerAttachments(1.44375F)` (`EntityTypes`), above the
/// horse's feet; `AbstractHorse.getPassengerAttachmentPoint`'s `standAnimO` term is 0 at rest
/// (`AbstractHorse`).
#[test]
fn a_horse_seats_its_rider_at_the_144375_attachment() {
    let (mut srv, _c) = boot();
    flat_floor(&mut srv);
    let horse = srv.summon("minecraft:horse", 0.5, 201.0, 0.5, "{NoAI:1b}");
    let p = seat(&mut srv, horse);
    let h0 = srv.server.entity_of(horse).expect("horse").feet_pos();
    let want = f64::from(1.44375_f32);
    assert!(
        (p.x - h0.x).abs() < 1e-5 && (p.z - h0.z).abs() < 1e-5 && (p.y - (h0.y + want)).abs() < 1e-5,
        "the horse seat is 1.44375 over its feet {h0:?}: rider {p:?}"
    );
}

/// `AbstractChestedHorse`'s passenger attach `(0, height + 0.03125, -0.3125)`
/// (`AbstractChestedHorse`), with the z arm rotated by the donkey's yaw: facing
/// south (yRot 0) the rider sits 0.3125 behind the centre.
#[test]
fn a_donkey_seats_its_rider_height_03125_and_03125_behind() {
    let (mut srv, _c) = boot();
    flat_floor(&mut srv);
    let donkey = srv.summon("minecraft:donkey", 0.5, 201.0, 0.5, "{NoAI:1b,Age:0}");
    srv.server.entity_of_mut(donkey).expect("donkey").y_rot = 0.0;
    let p = seat(&mut srv, donkey);
    let d0 = srv.server.entity_of(donkey).expect("donkey").feet_pos();
    let want_y = f64::from(1.5_f32 + 0.03125);
    assert!(
        (p.x - d0.x).abs() < 1e-5
            && (p.z - (d0.z - 0.3125)).abs() < 1e-5
            && (p.y - (d0.y + want_y)).abs() < 1e-5,
        "the donkey seat is (h + 0.03125) up and 0.3125 behind: feet {d0:?}, rider {p:?}"
    );
}

/// `EntityTypes.LLAMA` `passengerAttachments(new Vec3(0, 1.37, -0.3))` (`EntityTypes`).
#[test]
fn a_llama_seats_its_rider_at_137_and_03_behind() {
    let (mut srv, _c) = boot();
    flat_floor(&mut srv);
    let llama = srv.summon("minecraft:llama", 0.5, 201.0, 0.5, "{NoAI:1b}");
    srv.server.entity_of_mut(llama).expect("llama").y_rot = 0.0;
    let p = seat(&mut srv, llama);
    let l0 = srv.server.entity_of(llama).expect("llama").feet_pos();
    assert!(
        (p.x - l0.x).abs() < 1e-5 && (p.z - (l0.z - 0.3)).abs() < 1e-5 && (p.y - (l0.y + 1.37)).abs() < 1e-5,
        "the llama seat is (0, 1.37, -0.3): feet {l0:?}, rider {p:?}"
    );
}

/// A standing adult camel seats at `height - 0.375` = 2.0 (`Camel.getBodyAnchorAnimationYOffset`,
/// `Camel`: no transition, not sitting → just `dimensions.height() - ageSitYOffset`)
/// and `offset 0.5F` forward (`Camel`), so facing north (yRot 180) the rider sits
/// 0.5 towards -z.
#[test]
fn a_standing_camel_seats_its_driver_at_2_and_05_forward() {
    let (mut srv, _c) = boot();
    flat_floor(&mut srv);
    let camel = srv.summon("minecraft:camel", 0.5, 201.0, 0.5, "{NoAI:1b}");
    srv.server.entity_of_mut(camel).expect("camel").y_rot = 180.0;
    // Stand-transition 52 ticks: tick well past it so poseTime ≥ 52 and the seat is the steady one.
    srv.tick_n(60);
    let p = seat(&mut srv, camel);
    let c0 = srv.server.entity_of(camel).expect("camel").feet_pos();
    assert!(
        (p.x - c0.x).abs() < 1e-5 && (p.z - (c0.z - 0.5)).abs() < 1e-5 && (p.y - (c0.y + 2.0)).abs() < 1e-5,
        "the standing camel seat is 2.0 up and 0.5 forward: feet {c0:?}, rider {p:?}"
    );
}

/// `AbstractHorse.getDismountLocationForPassenger` (`AbstractHorse`): a RIGHT-arm
/// player leaves on the main-hand side (`yRot + 90` of the HORSE's yaw): facing south (yRot 0)
/// the escape vector points west (-x), so the rider lands beside the horse on the floor.
#[test]
fn a_horse_dismount_puts_the_rider_on_its_main_hand_side() {
    let (mut srv, _c) = boot();
    flat_floor(&mut srv);
    let horse = srv.summon("minecraft:horse", 0.5, 201.0, 0.5, "{NoAI:1b}");
    srv.server.entity_of_mut(horse).expect("horse").y_rot = 0.0;
    let player = srv.eid(N);
    assert!(passengers::mount(&mut srv.server, player, horse), "the player mounts");
    srv.tick_n(1);
    passengers::dismount(&mut srv.server, player);
    let p = srv.player(N).pos;
    // The landing `location` is the escape vector's target `targetX` itself, not the cell centre
    // (`AbstractHorse`): facing south the west escape lands at (w+d+ε)/2 ≈ -0.498.
    assert!(
        p.x < -0.3 && (p.z - 0.5).abs() < 0.4 && (p.y - 201.0).abs() < 1e-6,
        "the rider left on the horse's main-hand side onto the floor: {p:?}"
    );
    assert_eq!(srv.player(N).pose, pose::STANDING, "the standing box fitted");
}

/// `Strider.getDismountLocationForPassenger` (`Strider`): the first escape direction
/// is the RIDER's yaw — facing south the rider steps off to its south onto the floor.
#[test]
fn a_strider_dismount_puts_the_rider_out_its_own_heading() {
    let (mut srv, _c) = boot();
    flat_floor(&mut srv);
    let strider = srv.summon("minecraft:strider", 0.5, 201.0, 0.5, "{NoAI:1b}");
    let player = srv.eid(N);
    assert!(passengers::mount(&mut srv.server, player, strider), "the player mounts");
    srv.player_mut(N).y_rot = 0.0;
    srv.tick_n(1);
    passengers::dismount(&mut srv.server, player);
    let p = srv.player(N).pos;
    assert!(
        p.z > 1.2 && (p.x - 0.5).abs() < 0.6 && (p.y - 201.0).abs() < 1e-6,
        "the rider stepped off to its south onto the floor: {p:?}"
    );
}

/// `Animal.getDismountLocationForPassenger` (`Animal`): a south-facing animal's
/// `offsetsForDirection` opens to its right (west) first; the rider lands at the cell centre.
#[test]
fn an_animal_dismount_puts_the_rider_one_cell_west() {
    let (mut srv, _c) = boot();
    flat_floor(&mut srv);
    let cow = srv.summon("minecraft:cow", 0.5, 201.0, 0.5, "{NoAI:1b}");
    srv.server.entity_of_mut(cow).expect("cow").y_rot = 0.0;
    let player = srv.eid(N);
    assert!(passengers::mount(&mut srv.server, player, cow), "the player mounts");
    srv.tick_n(1);
    passengers::dismount(&mut srv.server, player);
    let p = srv.player(N).pos;
    assert!(
        (p.x - -0.5).abs() < 1e-6 && (p.z - 0.5).abs() < 1e-6 && (p.y - 201.0).abs() < 1e-6,
        "the rider landed at the west cell centre (-0.5, 201, 0.5): {p:?}"
    );
    assert_eq!(srv.player(N).pose, pose::STANDING, "the standing box fitted");
}

/// `AbstractMinecart.getDismountLocationForPassenger` (`AbstractMinecart`): the cart's
/// `getMotionDirection` (`OldMinecartBehavior`) is its yaw's cardinal turned
/// clockwise — south → west — and `offsetsForDirection` opens to that direction's right, north.
#[test]
fn a_minecart_dismount_puts_the_rider_one_cell_north() {
    let (mut srv, _c) = boot();
    flat_floor(&mut srv);
    let cart = srv.summon("minecraft:minecart", 0.5, 201.0, 0.5, "{}");
    srv.server.entity_of_mut(cart).expect("cart").y_rot = 0.0;
    let player = srv.eid(N);
    assert!(passengers::mount(&mut srv.server, player, cart), "the player mounts");
    srv.tick_n(1);
    passengers::dismount(&mut srv.server, player);
    let p = srv.player(N).pos;
    assert!(
        (p.x - 0.5).abs() < 1e-6 && (p.z - -0.5).abs() < 1e-6 && (p.y - 201.0).abs() < 1e-6,
        "the rider landed at the north cell centre (0.5, 201, -0.5): {p:?}"
    );
    assert_eq!(srv.player(N).pose, pose::STANDING, "the standing box fitted");
}

/// `AbstractBoat.getDismountLocationForPassenger` (`AbstractBoat`): the escape vector
/// is the RIDER's yaw — facing south the rider steps off to its south — and the client is sent
/// `Entity.dismountTo` → `ServerPlayer.teleportTo` (`ServerPlayer`), whose relatives
/// are `Relative.union(DELTA, ROTATION)`: Y_ROT|X_ROT|DELTA_X|DELTA_Y|DELTA_Z|ROTATE_DELTA = 0x1F8.
#[test]
fn a_boat_dismount_lands_south_and_sends_the_dismount_relatives() {
    let (mut srv, mut c) = boot();
    flat_floor(&mut srv);
    srv.tp(N, 0.5, 201.0, 2.5);
    c.sync(&mut srv, 4);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, boat, 0);
    assert_eq!(srv.player(N).vehicle, Some(boat), "the rider is in the boat");
    srv.player_mut(N).y_rot = 0.0;
    let player = srv.eid(N);
    c.sync(&mut srv, 2);
    passengers::dismount(&mut srv.server, player);
    let p = srv.player(N).pos;
    assert!(
        p.z > 1.0 && (p.x - 0.5).abs() < 0.6 && (p.y - 201.0).abs() < 1e-6,
        "the rider stepped off the boat to its south onto the floor: {p:?}"
    );
    c.sync(&mut srv, 2);
    let last = c
        .all::<wp::PlayerPosition>()
        .last()
        .copied()
        .expect("the dismount sent a position");
    assert_eq!(
        last.relatives.0,
        wp::Relatives::Y_ROT
            | wp::Relatives::X_ROT
            | wp::Relatives::DELTA_X
            | wp::Relatives::DELTA_Y
            | wp::Relatives::DELTA_Z
            | wp::Relatives::ROTATE_DELTA,
        "the dismount teleport keeps the rotation relative (popcount 6): {:#x}",
        last.relatives.0
    );
}

/// `ServerPlayer.startRiding` seats the rider with `positionRider` (`ServerPlayer`), and `AbstractBoat.positionRider`
/// runs `clampRotation` on it (`AbstractBoat`): a rider facing 170 degrees off a yaw-0 boat is turned to
/// 105 degrees by the mount itself, before any tick, so the rotation the mount teleport sends is the clamped one.
#[test]
fn a_rider_mounting_a_boat_is_turned_to_within_105_degrees_of_it() {
    let (mut srv, _c) = boot();
    flat_floor(&mut srv);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    srv.server.entity_of_mut(boat).expect("boat").y_rot = 0.0;
    srv.player_mut(N).y_rot = 170.0;
    let player = srv.eid(N);
    assert!(passengers::mount(&mut srv.server, player, boat), "the player mounts");
    assert_eq!(srv.player(N).y_rot, 105.0, "the mount clamps the rider to 105 degrees of the boat's yaw");
}

/// `AbstractBoat.getDismountLocationForPassenger` escapes along `getCollisionHorizontalEscapeVector(bbWidth * SQRT_OF_TWO,
/// passenger.bbWidth, passenger.yRot)` (`AbstractBoat`, `Entity`), so the escape reads the rider's
/// yaw as the mount left it. Clamped to 105 degrees (dirX = -sin 105, the x arm is the long one), the escape distance is
/// (1.375 * sqrt 2 + 0.6 + 1e-5) / 2 = 1.272277 along -x, with z = -1.272277 * cos 105 / sin 105 = -0.340928. A 170-degree
/// rider would escape along -z instead (x = -0.2244, z = -1.2723), so this pins the clamp's effect on the landing.
#[test]
fn a_boat_dismount_escapes_along_the_rider_yaw_the_mount_clamped() {
    let (mut srv, _c) = boot();
    flat_floor(&mut srv);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    srv.server.entity_of_mut(boat).expect("boat").y_rot = 0.0;
    srv.player_mut(N).y_rot = 170.0;
    let player = srv.eid(N);
    assert!(passengers::mount(&mut srv.server, player, boat), "the player mounts");
    passengers::dismount(&mut srv.server, player);
    let p = srv.player(N).pos;
    assert!(
        (p.x - (0.5 - 1.272_277)).abs() < 0.01 && (p.z - (0.5 - 0.340_928)).abs() < 0.01 && (p.y - 201.0).abs() < 1e-6,
        "the rider escapes along the clamped 105-degree yaw, not the 170-degree one: {p:?}"
    );
}

/// A driverless boat that falls onto the floor loses its downward speed when it lands: `Entity.move` restitutes the blocked y
/// axis to `±0.0` (`Entity`; a boat has no bounciness, `AbstractBoat` and
/// `Entity`), so the landed boat's `deltaMovement.y` is zero.
#[test]
fn a_driverless_boat_that_lands_loses_its_downward_speed() {
    let (mut srv, _c) = boot();
    dry_floor(&mut srv);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 202.5, 0.5, "{}");
    srv.tick_n(30);
    let e = srv.server.entity_of(boat).expect("boat");
    assert!(e.on_ground, "the boat is on the floor after 30 ticks");
    assert_eq!(e.vel.y, 0.0, "the blocked y velocity is restituted to zero");
}

/// A minecart running into a wall loses its horizontal speed into it: `Entity.move` restitutes the blocked x axis to `±0.0`
/// (`Entity`), so after the cart has stopped against the stone at x=2 its speed is zero and it
/// stays on the near side of the wall (the cart's box half-width is 0.49, `Minecart` 0.98 wide).
#[test]
fn a_minecart_that_runs_into_a_wall_loses_its_speed_into_it() {
    let (mut srv, _c) = boot();
    dry_floor(&mut srv);
    srv.cmd("setblock 1 201 0 minecraft:stone");
    let cart = srv.summon("minecraft:minecart", 0.5, 201.0, 0.5, "{}");
    srv.server.entity_of_mut(cart).expect("cart").vel = Vec3::new(0.4, 0.0, 0.0);
    // The cart's box is 0.49 from its centre, so at x=0.5 with vx=0.4 its first move (`comeOffTrack` halves the speed on the
    // ground: 0.2) runs into the stone at x=1. That move is the contact: the blocked x axis is restituted, so the velocity is
    // exactly zero (`Entity`). Without the restitution the cart keeps 0.2 and would press on.
    srv.tick_n(1);
    let e = srv.server.entity_of(cart).expect("cart");
    assert!(e.pos.x <= 1.0 - 0.49 + 1e-9, "the cart stays on the near side of the wall, at x={}", e.pos.x);
    assert_eq!(e.vel.x, 0.0, "the blocked x velocity is restituted to zero: pos={:?} vel={:?}", e.pos, e.vel);
}

/// A cart that hovers 0.5 above a rail is snapped down onto it by `OldMinecartBehavior.moveAlongTrack` with `setPos`
/// (`OldMinecartBehavior`), which is not a move. `Entity.checkFallDamage` only sees `Entity.move`'s `movement.y`
/// (`Entity`), and the track move passes `y = 0`, so the snap adds no fall distance; `resetFallDistance`
///  ran first. The port used to add the whole tick's descent (the 0.5 snap) to `fallDistance`.
#[test]
fn a_minecart_snapped_onto_a_rail_adds_no_fall_distance() {
    let (mut srv, _c) = boot();
    dry_floor(&mut srv);
    srv.cmd("setblock 0 201 0 minecraft:rail[shape=east_west]");
    let cart = srv.summon("minecraft:minecart", 0.5, 201.5, 0.5, "{}");
    srv.tick_n(1);
    let e = srv.server.entity_of(cart).expect("cart");
    assert!(e.pos.y < 201.5, "the cart is snapped down onto the rail: pos={:?}", e.pos);
    assert_eq!(e.fall_distance, 0.0, "a track snap is not a fall: pos={:?}", e.pos);
}

/// A boat broken under an overhang leaves its rider in a free cell. `Entity.setRemoved` sets the removal reason
/// before it stops the riders (`Entity`), so the rider takes `LivingEntity.dismountVehicle`'s removed
/// branch (`LivingEntity`): its own x/z at the boat's height, moved to the nearest free box
/// (`findFreePosition`, small passengers only), never the normal exit search and never a box that overlaps blocks.
///
/// The boat's own cell is open, the eight cells around it are two blocks high (every exit is blocked), and a roof
/// stops a standing rider at y 203. The only free place is inside the boat's cell, a little lower than the boat top.
#[test]
fn a_boat_broken_under_an_overhang_leaves_its_rider_in_a_free_cell() {
    let (mut srv, mut c) = boot();
    dry_floor(&mut srv);
    srv.cmd("fill -1 201 -1 1 202 1 minecraft:stone");
    srv.cmd("fill 0 201 0 0 202 0 minecraft:air");
    srv.cmd("setblock 0 203 0 minecraft:stone");
    srv.tp(N, 0.5, 201.0, 2.5);
    srv.give(N, "diamond_sword", 1);
    c.sync(&mut srv, 4);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, boat, 0);
    assert_eq!(srv.player(N).vehicle, Some(boat), "the rider is in the boat");
    c.hold(&mut srv, "diamond_sword");
    c.look_at(&mut srv, Vec3 { x: 0.5, y: 201.3, z: 0.5 });
    c.sync(&mut srv, 30);
    c.attack(&mut srv, boat);
    c.sync(&mut srv, 2);
    assert!(srv.server.entity_of(boat).is_none_or(|e| e.removed), "the seated hit breaks the boat");
    assert_eq!(srv.player(N).vehicle, None, "the rider is off the broken boat");
    let p = srv.player(N).pos;
    assert!(
        p.y + PLAYER_HEIGHT <= 203.0 + 1e-6,
        "the rider's standing box overlaps the roof at y 203: rider feet {p:?}"
    );
    assert!(p.y >= 201.0 - 1e-6, "the rider is not put into the floor: rider feet {p:?}");
}

/// `LivingEntity.dismountVehicle` (`LivingEntity`): a vehicle standing in a portal block
/// (`BlockTags.PORTALS`) skips the vehicle's safe-exit search. The rider comes down where it stands, at the higher of
/// its feet and the vehicle's, and the free-position search (`Level.findFreePosition`) keeps that spot.
#[test]
fn a_rider_leaving_a_vehicle_in_a_portal_lands_where_it_stands() {
    let (mut srv, mut c) = boot();
    dry_floor(&mut srv);
    srv.tp(N, 0.5, 201.0, 2.5);
    c.sync(&mut srv, 4);
    let player = srv.eid(N);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    c.sync(&mut srv, 2);
    assert!(passengers::mount(&mut srv.server, player, boat), "the rider mounts the boat");
    assert_eq!(srv.player(N).vehicle, Some(boat), "the rider is in the boat");
    let seat = srv.player(N).pos;
    let boat_feet = srv.server.entity_of(boat).expect("boat").feet_pos();
    srv.cmd("setblock 0 201 0 minecraft:nether_portal");

    passengers::dismount(&mut srv.server, player);

    assert_eq!(srv.player(N).vehicle, None, "the rider left the boat");
    let p = srv.player(N).pos;
    let want_y = seat.y.max(boat_feet.y);
    assert!(
        (p.x - seat.x).abs() < 1e-9 && (p.z - seat.z).abs() < 1e-9 && (p.y - want_y).abs() < 1e-9,
        "a vehicle in a portal drops its rider at (x, max(y), z) = ({:.3}, {want_y:.3}, {:.3}), not at the boat's exit: got {p:?}",
        seat.x,
        seat.z
    );
}

/// `LivingEntity.dismountVehicle` (`LivingEntity`): a removed rider keeps its own position as its
/// dismount target, not the vehicle's exit.
#[test]
fn a_removed_passenger_dismounts_to_its_own_position() {
    use beichen_server::gameplay::vehicle::dismount;

    let (mut srv, mut c) = boot();
    dry_floor(&mut srv);
    c.sync(&mut srv, 2);
    let cart = srv.summon("minecraft:minecart", 0.5, 201.0, 0.5, "{}");
    let zombie = srv.summon("minecraft:zombie", 0.5, 201.0, 2.5, "{NoAI:1b}");
    srv.server.entity_of_mut(zombie).expect("zombie").removed = true;

    let got = dismount::location_for(&srv.server, cart, zombie).expect("a dismount target");
    let feet = srv.server.entity_of(zombie).expect("zombie").feet_pos();
    assert!(
        (got.pos.x - feet.x).abs() < 1e-9 && (got.pos.y - feet.y).abs() < 1e-9 && (got.pos.z - feet.z).abs() < 1e-9,
        "a removed rider stays at its own feet {feet:?}, not the cart's exit: got {:?}",
        got.pos
    );
}

/// `LivingEntity.dismountVehicle` (`LivingEntity`): a removed VEHICLE takes the same portal branch as a
/// vehicle in a portal, so its rider keeps its own spot instead of the cart's safe-exit search.
#[test]
fn a_removed_vehicle_drops_its_rider_where_it_stands() {
    use beichen_server::gameplay::vehicle::dismount;

    let (mut srv, mut c) = boot();
    dry_floor(&mut srv);
    c.sync(&mut srv, 2);
    let cart = srv.summon("minecraft:minecart", 0.5, 201.0, 0.5, "{}");
    let zombie = srv.summon("minecraft:zombie", 0.5, 201.0, 2.5, "{NoAI:1b}");
    srv.server.entity_of_mut(cart).expect("cart").removed = true;

    let got = dismount::location_for(&srv.server, cart, zombie).expect("a dismount target");
    let feet = srv.server.entity_of(zombie).expect("zombie").feet_pos();
    assert!(
        (got.pos.x - feet.x).abs() < 1e-9 && (got.pos.y - feet.y).abs() < 1e-9 && (got.pos.z - feet.z).abs() < 1e-9,
        "a removed cart drops its rider where it stands {feet:?}, not at a safe exit: got {:?}",
        got.pos
    );
}

#[test]
fn dismounting_nonliving_passengers_from_minecart_keeps_vehicle_xz() {
    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir())
        .expect("boot empty");
    srv.ensure_chunks(mc_data::math::BlockPos::new(6, 200, 0), 2);
    srv.cmd("fill 0 200 -2 12 200 2 minecraft:stone");
    srv.cmd("fill 0 201 -2 12 205 2 minecraft:air");
    srv.cmd("setblock 2 201 0 minecraft:rail");
    srv.cmd("setblock 6 201 0 minecraft:rail");
    srv.cmd("setblock 10 201 0 minecraft:rail");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 2.5);
    c.sync(&mut srv, 2);

    let v_pig = srv.summon("minecraft:minecart", 2.5, 201.0, 0.5, "{}");
    let pig = srv.summon("minecraft:pig", 2.5, 201.0, 0.5, "{NoAI:1b}");
    let v_cart = srv.summon("minecraft:minecart", 6.5, 201.0, 0.5, "{}");
    let cart_p = srv.summon("minecraft:minecart", 6.5, 201.0, 0.5, "{}");
    let v_boat = srv.summon("minecraft:minecart", 10.5, 201.0, 0.5, "{}");
    let boat_p = srv.summon("minecraft:oak_boat", 10.5, 201.0, 0.5, "{}");
    srv.tick_n(2);

    assert!(passengers::mount(&mut srv.server, pig, v_pig));
    assert!(passengers::mount(&mut srv.server, cart_p, v_cart));
    assert!(passengers::mount(&mut srv.server, boat_p, v_boat));
    srv.tick_n(2);

    passengers::dismount_from(&mut srv.server, pig, v_pig);
    passengers::dismount_from(&mut srv.server, cart_p, v_cart);
    passengers::dismount_from(&mut srv.server, boat_p, v_boat);
    srv.tick_n(6);

    let pig_f = srv.server.entity_of(pig).expect("pig").feet_pos();
    let cart_f = srv.server.entity_of(cart_p).expect("cart_p").feet_pos();
    let boat_f = srv.server.entity_of(boat_p).expect("boat_p").feet_pos();
    assert!(
        (pig_f.z - -0.5).abs() < 1e-3,
        "living pig still uses minecart exit search (z=-0.5), got {pig_f:?}"
    );
    assert!(
        (cart_f.x - 6.5).abs() < 1e-3 && (cart_f.z - 0.5).abs() < 1e-3 && (cart_f.y - 201.0625).abs() < 1e-3,
        "non-living minecart passenger must stay on rail XZ [6.5, 201.0625, 0.5], got {cart_f:?}"
    );
    assert!(
        (boat_f.x - 10.5).abs() < 1e-3 && (boat_f.z - 0.5).abs() < 1e-3 && (boat_f.y - 201.0).abs() < 1e-2,
        "non-living oak_boat passenger must stay at vehicle XZ [10.5, 201.0, 0.5], got {boat_f:?}"
    );
}

#[test]
fn horse_dismount_outside_shrunk_worldborder_stays_at_horse() {
    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir())
        .expect("boot empty");
    srv.ensure_chunks(mc_data::math::BlockPos::new(0, 200, 0), 1);
    srv.cmd("fill -4 200 -4 6 200 4 minecraft:stone");
    srv.cmd("worldborder center 0 0");
    srv.cmd("worldborder set 2 0");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);

    let horse = srv.summon("minecraft:horse", 2.5, 201.0, 0.5, "{NoAI:1b,Tame:1b,Rotation:[0.0f,0.0f]}");
    srv.tick_n(2);
    let peid = srv.eid(N);
    assert!(passengers::mount(&mut srv.server, peid, horse));
    c.sync(&mut srv, 2);
    passengers::dismount(&mut srv.server, peid);
    c.sync(&mut srv, 4);

    let pos = srv.player(N).pos;
    assert!(
        (pos.x - 2.5).abs() < 1e-2 && (pos.z - 0.5).abs() < 1e-2,
        "dismounting horse outside shrunk border (east edge 1.5) must stay at horse [2.5, 0.5], got {pos:?}"
    );
}

#[test]
fn mounted_no_ai_horse_in_waterlogged_trapdoor_stays_at_floor() {
    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir())
        .expect("boot empty");
    srv.ensure_chunks(mc_data::math::BlockPos::new(0, 200, 0), 1);
    srv.cmd("fill -4 200 -4 6 200 4 minecraft:stone");
    srv.cmd("setblock 2 201 0 minecraft:oak_trapdoor[open=true,waterlogged=true]");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);

    let horse = srv.summon("minecraft:horse", 2.5, 201.0, 0.5, "{NoAI:1b,Tame:1b}");
    srv.tick_n(2);
    let peid = srv.eid(N);
    assert!(passengers::mount(&mut srv.server, peid, horse));
    srv.tick_n(50);

    let feet = srv.server.entity_of(horse).expect("horse").feet_pos();
    assert!(
        (feet.y - 201.0).abs() < 1e-2,
        "mounted NoAI unsaddled horse in waterlogged open trapdoor must stay at floor y=201.0, got {feet:?}"
    );
}

/// Mounting a mob hat on a player and then either (a) dismounting / ejecting it
/// or (b) removing the mob entity directly must clear `player.passengers` and
/// deliver `SetPassengers { vehicle: owner_eid, passengers: [] }` exactly once
/// to the owner's own client (so the pet never stays stuck on the owner's head).
#[test]
fn mob_hat_eject_and_remove_send_cleared_passengers_once_to_owner() {
    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir())
        .expect("boot empty");
    srv.ensure_chunks(mc_data::math::BlockPos::new(0, 200, 0), 1);
    srv.cmd("fill -3 200 -3 3 200 3 minecraft:stone");
    srv.cmd("fill -3 201 -3 3 205 3 minecraft:air");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let owner = srv.eid(N);

    let mount_hat = |srv: &mut TestServer, c: &mut FakeClient| -> i32 {
        let hat = srv.summon("minecraft:chicken", 0.5, 201.0, 0.5, "{NoAI:1b}");
        srv.server.entity_of_mut(hat).expect("hat").vehicle = Some(owner);
        srv.server
            .players
            .players
            .get_mut(&owner)
            .expect("owner")
            .passengers
            .push(hat);
        srv.server.players.tracker.mark_riders_dirty(owner);
        passengers::broadcast_set_passengers(&srv.server, owner, Some(owner));
        c.sync(srv, 2);
        hat
    };

    // (a) eject_passengers -> calls dismount_from(server, hat, owner) with a mob eid.
    let hat1 = mount_hat(&mut srv, &mut c);
    assert_eq!(srv.player(N).passengers, vec![hat1]);
    c.clear_journal();
    passengers::eject_passengers(&mut srv.server, owner);
    assert!(srv.player(N).passengers.is_empty(), "owner passengers cleared on eject");
    assert_eq!(srv.server.entity_of(hat1).expect("hat1").vehicle, None);
    c.sync(&mut srv, 2);
    let pkts_eject: Vec<_> = c
        .all::<wp::SetPassengers>()
        .into_iter()
        .filter(|s| s.vehicle == owner)
        .collect();
    assert_eq!(
        pkts_eject.len(),
        1,
        "owner must receive SetPassengers exactly once on eject, got {pkts_eject:?}"
    );
    assert!(
        pkts_eject[0].passengers.is_empty(),
        "eject must send empty passenger list, got {:?}",
        pkts_eject[0]
    );

    // (b) remove_entity directly -> remove_entity_inner must prune player.passengers and broadcast.
    let hat2 = mount_hat(&mut srv, &mut c);
    assert_eq!(srv.player(N).passengers, vec![hat2]);
    c.clear_journal();
    srv.server.remove_entity(hat2);
    assert!(
        srv.player(N).passengers.is_empty(),
        "owner passengers cleared immediately on remove_entity"
    );
    c.sync(&mut srv, 2);
    let pkts_remove: Vec<_> = c
        .all::<wp::SetPassengers>()
        .into_iter()
        .filter(|s| s.vehicle == owner)
        .collect();
    assert_eq!(
        pkts_remove.len(),
        1,
        "owner must receive SetPassengers exactly once on remove_entity, got {pkts_remove:?}"
    );
    assert!(
        pkts_remove[0].passengers.is_empty(),
        "remove_entity must send empty passenger list, got {:?}",
        pkts_remove[0]
    );
}
