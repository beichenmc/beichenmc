//! `/tp` rotation (`TeleportCommand`, `performTeleport`, `getRelatives`
//! ) and `PositionMoveRotation.calculateAbsolute` (`world/entity/PositionMoveRotation`):
//!
//! - no rotation argument: `Relative.ROTATION` (Y_ROT|X_ROT = 24) and the rotation passed is the entity's own, so
//!   the relative delta is 0. The packet carries 0, 0 under flags 24 and the player keeps
//!   its yaw and pitch. The server must not write the absolute rotation under the relative flags.
//! - explicit rotation: absolute (no relative flag), `Mth.wrapDegrees` on yaw, and the pitch clamped to ±90
//!   (`calculateAbsolute`).
//! - `~` rotation: resolved against the source's rotation (`RotationArgument`), relative to the target's own
//!   rotation through the `yRot - victim.getYRot()` path and added back in `calculateAbsolute`.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "TpRot";

/// A joined player standing on the platform, facing yaw 90 / pitch 30 (the client's own look, sent as
/// `MovePlayerPosRot` and dispatched by the sync).
fn boot(yaw: f32, pitch: f32) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    assert!(c.joined, "{N} did not reach play: {:?}", c.kicked);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    c.move_look_to(&mut srv, 0.5, 201.0, 0.5, yaw, pitch, true);
    c.sync(&mut srv, 5);
    (srv, c)
}

/// The last `PlayerPosition` the client received.
fn last_position(c: &FakeClient) -> wp::PlayerPosition {
    c.all::<wp::PlayerPosition>()
        .into_iter()
        .last()
        .expect("the teleport sent a player_position")
}

#[test]
fn a_tp_without_rotation_keeps_the_players_look_and_sends_a_zero_delta() {
    let (mut srv, mut c) = boot(90.0, 30.0);
    assert_eq!(
        srv.player(N).y_rot,
        90.0,
        "the client's yaw reached the server"
    );
    assert_eq!(
        srv.player(N).x_rot,
        30.0,
        "the client's pitch reached the server"
    );

    srv.cmd(&format!("tp {N} 5 201 5"));
    c.sync(&mut srv, 3);

    // `getRelatives` with no rotation argument is `Relative.ROTATION` (`TeleportCommand`): 24.
    let p = last_position(&c);
    assert_eq!(
        p.relatives.0,
        wp::Relatives::Y_ROT | wp::Relatives::X_ROT,
        "the rotation is relative (24)"
    );
    // `performTeleport` passes `entity.getYRot()` / `getXRot()` and subtracts them: the delta is 0.
    assert_eq!(
        p.change.y_rot, 0.0,
        "the yaw delta is zero (TeleportCommand)"
    );
    assert_eq!(
        p.change.x_rot, 0.0,
        "the pitch delta is zero (TeleportCommand)"
    );
    // The server keeps the look: `calculateAbsolute` adds the delta to the current rotation.
    assert_eq!(srv.player(N).y_rot, 90.0, "the server keeps the yaw");
    assert_eq!(srv.player(N).x_rot, 30.0, "the server keeps the pitch");
}

#[test]
fn an_explicit_rotation_is_wrapped_and_the_pitch_is_clamped() {
    let (mut srv, mut c) = boot(90.0, 30.0);

    // `Mth.wrapDegrees(370) = 10` (`TeleportCommand`); pitch 120 is clamped to 90
    // (`PositionMoveRotation`, `Mth.clamp(…, -90, 90)`). No relative flag, so the wire is absolute.
    srv.cmd(&format!("tp {N} 0 201 0 370 120"));
    c.sync(&mut srv, 3);

    assert_eq!(srv.player(N).y_rot, 10.0, "370 degrees wraps to 10");
    assert_eq!(srv.player(N).x_rot, 90.0, "pitch 120 clamps to 90");
    let p = last_position(&c);
    assert_eq!(
        p.relatives.0, 0,
        "an explicit rotation sends no relative flag"
    );
    assert_eq!(p.change.y_rot, 10.0, "the wire carries the wrapped yaw");
    assert_eq!(p.change.x_rot, 90.0, "the wire carries the clamped pitch");
}

#[test]
fn a_tilde_yaw_from_the_player_adds_to_its_own_yaw() {
    let (mut srv, mut c) = boot(90.0, 30.0);
    let eid = srv.eid(N);

    // Run as the player, so the `~` is resolved against its own rotation (`RotationArgument`): yaw 90 + 10 = 100,
    // pitch `~` stays 30. `yRot - victim.getYRot()` = 10 (`TeleportCommand`), added back to 90.
    srv.server
        .run_command(Some(eid), "testkit", &format!("tp {N} 0 201 0 ~10 ~"), 4);
    c.sync(&mut srv, 3);

    assert_eq!(
        srv.player(N).y_rot,
        100.0,
        "~10 adds 10 to the player's yaw"
    );
    assert_eq!(srv.player(N).x_rot, 30.0, "~ keeps the pitch");
}

#[test]
fn a_tilde_yaw_from_the_console_is_absolute_against_a_zero_source() {
    let (mut srv, mut c) = boot(90.0, 30.0);

    // The console has rotation (0, 0), so `~10 ~` resolves to yaw 10, pitch 0 (`RotationArgument`, relative to the
    // SOURCE). The target's 90 / 30 gives the relative deltas 10 - 90 = -80 and 0 - 30 = -30
    // (`TeleportCommand`), and `calculateAbsolute` adds them back: yaw 10, pitch 0
    // (`PositionMoveRotation`).
    srv.cmd(&format!("tp {N} 0 201 0 ~10 ~"));
    c.sync(&mut srv, 3);

    assert_eq!(
        srv.player(N).y_rot,
        10.0,
        "from the console ~10 lands on yaw 10"
    );
    assert_eq!(srv.player(N).x_rot, 0.0, "from the console ~ lands on pitch 0");
}
