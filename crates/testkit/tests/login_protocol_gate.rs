//! A login whose handshake declares a protocol other than 777 (26.3) is refused in
//! the login state, exactly as vanilla does.
//!
//! `ServerHandshakePacketListenerImpl.beginLogin`
//! (`ServerHandshakePacketListenerImpl`): the server compares the
//! handshake's `protocolVersion` with its own and, on a mismatch, sends
//! `ClientboundLoginDisconnectPacket` and closes — it never upgrades the
//! connection. Without that gate a 775 (26.1) client is admitted and then
//! parses 776 frames with the 26.1 layout, which is the `play.teams`
//! "Missing characters in string, found size is 39 expected size was 62"
//! seen from `tools/bots/meetups_e2e.js` (its `teams` layout differs: 776 puts
//! display/prefix/suffix first and the colour as an `Optional`, 775 puts
//! `options` second and a bare VarInt colour last).
//!
//! The refusal text is the oracle's: `{"translate":"multiplayer.disconnect
//! .incompatible","with":["26.3"]}` for >= 754,
//! `{"translate":"multiplayer.disconnect.outdated_client","with":["26.3"]}`
//! below it.
use beichen_testkit::{FakeClient, TestServer};

fn server() -> TestServer {
    TestServer::with_profile("vanilla").expect("boot")
}

#[test]
fn a_775_client_is_refused_with_the_oracle_reason() {
    let mut srv = server();
    let reason = FakeClient::connect_refused_protocol(&mut srv, "OldProto", 775);
    assert_eq!(
        reason,
        r#"{"translate":"multiplayer.disconnect.incompatible","with":["26.3"]}"#
    );
}

#[test]
fn a_pre_1_20_5_client_gets_the_outdated_key() {
    let mut srv = server();
    let reason = FakeClient::connect_refused_protocol(&mut srv, "Ancient", 753);
    assert_eq!(
        reason,
        r#"{"translate":"multiplayer.disconnect.outdated_client","with":["26.3"]}"#
    );
}

#[test]
fn a_newer_client_is_refused_with_the_incompatible_key() {
    let mut srv = server();
    // The gate admits exactly 777 now, so a newer client is 778
    // (`ServerHandshakePacketListenerImpl`, 26.3).
    let reason = FakeClient::connect_refused_protocol(&mut srv, "Newer", 778);
    assert_eq!(
        reason,
        r#"{"translate":"multiplayer.disconnect.incompatible","with":["26.3"]}"#
    );
}

/// The matching protocol still logs in (the gate must not break the real path).
#[test]
fn the_current_protocol_still_joins() {
    let mut srv = server();
    let c = FakeClient::connect(&mut srv, "GoodProto");
    assert!(c.joined, "a 777 client must complete login");
    assert!(c.kicked.is_none());
}
