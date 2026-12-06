//! `/tp` of a non-player vehicle with a player riding it (26.3 `Entity.teleport` →
//! `teleportSameDimension` → `sendTeleportTransitionToPlayers`, `Entity`,
//! ).
//!
//! - The controlling rider gets `ClientboundTeleportEntityPacket` for the vehicle with the
//!   transition's position and its relatives: `/tp` without a rotation argument
//!   is `Relative.ROTATION` (`TeleportCommand.getRelatives`, `TeleportCommand`).
//! - The vehicle has no update interval (`hasUpdateInterval`, `EntityType`), so
//!   the tracking viewers get the same packet too, minus the riders.
//! - The command's `x y z` are feet coordinates (`Entity.position()`), so the vehicle's feet
//!   land on them, not its physics centre.
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "TpRide";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    (srv, c)
}

#[test]
fn tp_of_a_ridden_minecart_sends_the_rider_a_teleport_transition() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 1.5);
    c.sync(&mut srv, 6);
    srv.cmd("setblock 0 201 0 minecraft:rail");
    let out = srv.cmd("summon minecraft:minecart 0.5 201.1 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let cart = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:minecart")
        .map(|e| e.eid)
        .expect("cart");
    c.interact_entity(&mut srv, cart, 0);
    assert_eq!(srv.player(N).vehicle, Some(cart), "player rides the cart");
    c.sync(&mut srv, 2);

    let uuid = srv.server.entity_of(cart).expect("cart").uuid;
    // Decimal coordinates: an integer x/z is centre-corrected (+0.5) by `Vec3Argument.vec3(true)`.
    let out = srv.cmd(&format!("tp {uuid} 5.0 201.0 5.0"));
    assert!(!out.contains("No entity"), "{out}");
    c.sync(&mut srv, 2);

    // Feet, not the physics centre: the cart's feet land on the command's coordinates.
    let feet = srv.server.entity_of(cart).expect("cart").feet_pos();
    assert!((feet.x - 5.0).abs() < 1e-9 && (feet.z - 5.0).abs() < 1e-9, "feet {feet:?}");
    assert!((feet.y - 201.0).abs() < 1e-6, "feet y {}", feet.y);

    // The rider's connection got the controlling-passenger transition: the command's
    // position with the rotation relatives set.
    let got: Vec<wp::TeleportEntity> = c.all::<wp::TeleportEntity>();
    let mine = got
        .iter()
        .find(|t| t.id == cart && t.relatives.0 == (wp::Relatives::Y_ROT | wp::Relatives::X_ROT))
        .unwrap_or_else(|| panic!("no transition for the cart in {got:?}"));
    assert!((mine.change.pos.x - 5.0).abs() < 1e-9 && (mine.change.pos.z - 5.0).abs() < 1e-9);
    assert!((mine.change.pos.y - 201.0).abs() < 1e-9, "transition y {}", mine.change.pos.y);
}
