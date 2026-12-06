//! `/worldborder` on the live server (vanilla `WorldBorderCommand`, 26.2): the set/add lerp and its
//! grow/shrink wording, the center and its center correction, the damage and warning subcommands and
//! the `ClientboundSetBorder*Packet` each one pushes. Every command runs through `TestServer::cmd`,
//! the real dispatcher, and edits the shared per-level border state the modes use.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;

const N: &str = "WbA";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    (srv, c)
}

fn border(srv: &TestServer) -> &beichen_world::border::WorldBorderState {
    &srv.server.overworld().border
}

#[test]
fn get_set_add_report_and_change_the_border() {
    let (mut srv, mut c) = boot();
    assert_eq!(srv.cmd("worldborder get"), "The world border is currently 59999968 block(s) wide");

    // From the default size `add` overshoots the maximum, which `setSize` rejects — the only way
    // `set.failed.big` is reachable (`WorldBorderCommand`).
    assert_eq!(srv.cmd("worldborder add 1"), "World border cannot be bigger than 5.9999968E7 blocks wide");

    assert_eq!(srv.cmd("worldborder set 1000"), "Set the world border to 1000.0 block(s) wide");
    assert_eq!(border(&srv).size, 1000.0);
    assert_eq!(srv.cmd("worldborder set 1000"), "Nothing changed. The world border is already that size");
    assert_eq!(srv.cmd("worldborder set 0.5"), "World border cannot be smaller than 1 block wide");
    // The distance argument's own bound (`DoubleArgumentType.doubleArg(-5.9999968E7, 5.9999968E7)`).
    assert_eq!(srv.cmd("worldborder set 60000000"), "Double must not be more than 5.9999968E7: found 6.0E7...order set 60000000<--[HERE]");
    assert_eq!(srv.cmd("worldborder add 500"), "Set the world border to 1500.0 block(s) wide");
    assert_eq!(border(&srv).size, 1500.0);

    // Both changes were pushed with `ClientboundSetBorderSizePacket` (Encode-only, so the journal
    // id is the check; their values are the state asserted above). The frame hop is asynchronous,
    // so wait for it rather than assuming two steps carry it.
    c.until(&mut srv, "SetBorderSize", 60, |c| c.seen_ids().contains(&up::SetBorderSize::ID));
}

#[test]
fn set_with_time_lerps_and_add_extends_the_running_lerp() {
    let (mut srv, mut c) = boot();
    // From the default 59999968 this shrinks, and the wording follows the direction.
    assert_eq!(srv.cmd("worldborder set 2000 100"), "Shrinking the world border to 2000.0 block(s) wide over 5.00 second(s)");
    let b = border(&srv);
    assert_eq!((b.lerp_target, b.lerp_ticks_left), (2000.0, 100), "no tick yet");

    // An immediate set makes the size real, then `add` grows from it.
    assert_eq!(srv.cmd("worldborder set 3000"), "Set the world border to 3000.0 block(s) wide");
    assert_eq!(srv.cmd("worldborder add 500"), "Set the world border to 3500.0 block(s) wide");
    assert_eq!(border(&srv).size, 3500.0);

    // `add <distance> <time>` grows from the current size (still the un-lerped one) and adds to
    // the running lerp time (`WorldBorderCommand`).
    assert_eq!(srv.cmd("worldborder set 4000 100"), "Growing the world border to 4000.0 block(s) wide over 5.00 second(s)");
    assert_eq!(srv.cmd("worldborder add 700 20"), "Growing the world border to 4200.0 block(s) wide over 6.00 second(s)");
    let b = border(&srv);
    assert_eq!(b.lerp_ticks_left, 120, "getLerpTime() + time");
    assert_eq!(b.lerp_target, 4200.0, "3500 + 700, from the current size");

    // Shrink: same bounds with the smaller target.
    assert_eq!(srv.cmd("worldborder set 500 20"), "Shrinking the world border to 500.0 block(s) wide over 1.00 second(s)");
    assert_eq!(border(&srv).lerp_target, 500.0);

    c.until(&mut srv, "SetBorderLerpSize", 60, |c| c.seen_ids().contains(&up::SetBorderLerpSize::ID));
    // The ticks advanced the size toward its target.
    assert_ne!(border(&srv).size, 3500.0, "the border moved during the ticks");
}

#[test]
fn center_uses_the_vec2_center_correction_and_the_bound() {
    let (mut srv, mut c) = boot();
    // Integer coordinates are center-corrected (+0.5), like `Vec2Argument.vec2()` (`WorldCoordinate`).
    assert_eq!(srv.cmd("worldborder center 100 200"), "Set the center of the world border to 100.50, 200.50");
    assert_eq!(border(&srv).center_x, 100.5);
    assert_eq!(border(&srv).center_z, 200.5);
    assert_eq!(srv.cmd("worldborder center 100 200"), "Nothing changed. The world border is already centered there");
    assert_eq!(
        srv.cmd("worldborder center 29999985 0"),
        "World border cannot be further out than 2.9999984E7 blocks"
    );

    c.until(&mut srv, "SetBorderCenter", 60, |c| c.seen_ids().contains(&up::SetBorderCenter::ID));
}

#[test]
fn damage_and_warning_subcommands() {
    let (mut srv, mut c) = boot();
    assert_eq!(srv.cmd("worldborder damage amount 0.5"), "Set the world border damage to 0.50 per block each second");
    assert_eq!(srv.cmd("worldborder damage amount 0.5"), "Nothing changed. The world border damage is already that amount");
    assert_eq!(srv.cmd("worldborder damage buffer 10"), "Set the world border damage buffer to 10.00 block(s)");
    assert_eq!(border(&srv).damage_per_block, 0.5);
    assert_eq!(border(&srv).safe_zone, 10.0);
    assert_eq!(srv.cmd("worldborder damage buffer -1"), "Float must not be less than 0.0: found -1.0...ge buffer -1<--[HERE]");
    assert_eq!(border(&srv).safe_zone, 10.0, "the rejected value is not applied");

    assert_eq!(srv.cmd("worldborder warning distance 10"), "Set the world border warning distance to 10 block(s)");
    assert_eq!(srv.cmd("worldborder warning distance 10"), "Nothing changed. The world border warning is already that distance");
    assert_eq!(srv.cmd("worldborder warning time 100"), "Set the world border warning time to 5.00 second(s)");
    assert_eq!(srv.cmd("worldborder warning time 100"), "Nothing changed. The world border warning is already that amount of time");
    assert_eq!(border(&srv).warn_blocks, 10);
    assert_eq!(border(&srv).warn_ticks, 100, "the raw tick count is stored, as vanilla stores it");

    // `TimeArgument`: the unit suffix and its errors (TimeArgument).
    assert_eq!(srv.cmd("worldborder warning time 2s"), "Set the world border warning time to 2.00 second(s)");
    assert_eq!(border(&srv).warn_ticks, 40, "2s = 40 ticks");
    assert_eq!(srv.cmd("worldborder warning time 10x"), "Invalid unit...g time 10x<--[HERE]");
    assert_eq!(srv.cmd("worldborder warning distance -1"), "Integer must not be less than 0: found -1... distance -1<--[HERE]");

    c.until(&mut srv, "warning packets", 60, |c| {
        let ids = c.seen_ids();
        ids.contains(&up::SetBorderWarningDistance::ID) && ids.contains(&up::SetBorderWarningDelay::ID)
    });
    assert!(!c.seen_ids().contains(&up::SetBorderCenter::ID), "damage/warning send no center packet");
}

#[test]
fn the_border_damage_uses_the_safe_zone_and_the_per_block_amount() {
    // `LivingEntity.baseTick` (`LivingEntity`): `dist =
    // getDistanceToBorder(this) + getSafeZone()`; only `dist < 0` hurts, and the
    // hurt is `max(1, floor(-dist * damagePerBlock))` — so ~9.5 blocks out at 1
    // damage per block is 9. The border sits to the side of the spawned player
    // (chunk pinning keeps the platform loaded); the 10-tick hurt-immunity
    // window means the assertion has to span more than one damage window.
    let (mut srv, mut c) = boot();
    let eid = srv.server.find_player(N).expect("online");
    let (px, pz) = srv.server.players.players.get(&eid).map(|p| (p.pos.x, p.pos.z)).expect("player");
    let full = srv.server.players.players.get(&eid).map(|p| p.health).expect("player");
    srv.cmd(&format!("worldborder center {} {}", px + 10.0, pz));
    srv.cmd("worldborder set 1");
    srv.cmd("worldborder damage buffer 0");
    srv.cmd("worldborder damage amount 1");
    assert_eq!(border(&srv).damage_per_block, 1.0, "one damage per block out");
    assert_eq!(border(&srv).safe_zone, 0.0, "no safe zone");
    assert_eq!(border(&srv).size, 1.0, "a one-block border");
    let b = border(&srv);
    let dist = b.distance_to(px, pz) + b.safe_zone;
    assert!(dist < -5.0, "the player is well outside the wall (dist={dist})");
    c.sync(&mut srv, 25);
    let after = srv.server.players.players.get(&eid).map(|p| p.health).expect("player");
    assert!(
        after < full,
        "the player outside the border took damage ({full} -> {after}, dist={})",
        border(&srv).distance_to(px, pz)
    );

    // A wide border around the same spot leaves the player inside: `dist > 0`,
    // so health stops dropping.
    srv.cmd("worldborder set 1000");
    srv.cmd(&format!("effect give {N} minecraft:instant_health 1 10"));
    c.sync(&mut srv, 2);
    let healthy = srv.server.players.players.get(&eid).map(|p| p.health).expect("player");
    c.sync(&mut srv, 25);
    let same = srv.server.players.players.get(&eid).map(|p| p.health).expect("player");
    assert_eq!(same, healthy, "no border damage inside the border");
}
