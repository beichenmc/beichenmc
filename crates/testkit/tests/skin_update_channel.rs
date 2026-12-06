//! The `sr:messagechannel` skin-update channel: who may drive it.
//!
//! SkinsRestorer 15.12.6's backend half (`net/skinsrestorer/shared/listeners/`
//! `SRServerMessageAdapter.handlePluginMessage`) refreshes a player's `textures` property
//! when the proxy sends a `SkinUpdateV3ChannelPayload` on `sr:messagechannel`
//! (`WrapperPlayer.MESSAGE_CHANNEL`). The payload is `ChannelType` + `SkinProperty`
//! (`net/skinsrestorer/shared/codec/SRServerPluginMessage`), all strings written with
//! `DataInput.writeUTF`. `gameplay::skin_update` applies it and re-broadcasts the
//! player-info entry, and it only trusts the payload when this server runs Velocity
//! modern forwarding — in that mode every accepted login is HMAC-signed by the proxy, so
//! a login that is not forwarded cannot exist. A direct client therefore cannot reach the
//! channel's effect, which this test drives end to end on a default (non-forwarding)
//! server.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::packets::play_serverbound as sb;

/// `DataOutput.writeUTF`: a 2-byte big-endian length, then UTF-8 (ASCII in practice).
fn utf(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

/// `SkinUpdateV3ChannelPayload` with no `AckPayload` (`Optional.empty()`).
fn skin_update_v3(value: &str, signature: &str) -> Vec<u8> {
    let mut out = Vec::new();
    utf(&mut out, "skinUpdateV3");
    utf(&mut out, value);
    utf(&mut out, signature);
    out.push(0);
    out
}

#[test]
fn a_direct_client_cannot_drive_the_skin_update_channel() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, "SkinGuardA");
    let mut b = FakeClient::connect(&mut srv, "SkinGuardB");
    a.sync(&mut srv, 8);
    b.sync(&mut srv, 8);
    let before = a.all::<wp::PlayerInfoRemove>().len();
    assert_eq!(before, 0, "a join does not remove player-info entries");

    b.send(
        sb::CustomPayload::ID,
        &sb::CustomPayload {
            // `SkinProperty` value is the base64 texture blob; the value here is never
            // applied because the sender is not the proxy.
            channel: "sr:messagechannel".parse().expect("channel"),
            data: skin_update_v3("dGV4dHVyZXZhbHVl", ""),
        },
    );
    b.sync(&mut srv, 4);
    a.sync(&mut srv, 4);

    assert_eq!(
        a.all::<wp::PlayerInfoRemove>().len(),
        before,
        "a payload from a direct client must not re-broadcast any player-info entry"
    );
    assert_eq!(
        b.all::<wp::PlayerInfoRemove>().len(),
        before,
        "a payload from a direct client must not refresh the sender either"
    );
}
