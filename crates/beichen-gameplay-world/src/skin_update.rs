//! SkinsRestorer's backend side, over the `sr:messagechannel` plugin channel.
//!
//! A proxy running SkinsRestorer applies a player's skin in two steps
//! (`SkinsRestorer 15.12.6`, `net/skinsrestorer/velocity/SkinApplierVelocity.applySkin`):
//! it sets the profile properties on the proxy player, which Velocity broadcasts to the
//! players that are online at that moment, and it sends the same `SkinProperty` to the
//! backend so the backend can refresh it for everyone else. Without this handler the
//! backend keeps the login-time profile for ever: every player who joins later gets it
//! from `PlayerInfoUpdate` (see `Server::refresh_player_info`) and sees the pre-skin
//! skin, which is the "a cape came back after a relog, another skin stayed wrong"
//! report in `docs/playtest-2026-11-14.md` row 13.
//!
//! Wire (`net/skinsrestorer/shared/codec/SRServerPluginMessage`, read/written with
//! `DataInput.readUTF` = a 2-byte big-endian length and modified UTF-8, then
//! `net/skinsrestorer/shared/codec/BuiltInCodecs`):
//!
//! ```text
//! payload  = ChannelType, then ChannelType's codec
//! ChannelType = string id ("skinUpdateV3" | "SkinUpdateV2" | …)
//! skinUpdateV3 = SkinProperty, Optional<AckPayload>
//! SkinUpdateV2 = SkinProperty                       (pre-15.9 proxy)
//! SkinProperty = value string, signature string      (the `textures` property)
//! AckPayload   = ackId UUID (two big-endian longs), proxySrVersion string
//! ```
//!
//! The plugin's own backend (`SRServerMessageAdapter.handlePluginMessage` →
//! `SharedSkinApplier.applySkin`) applies the property and, when the payload carried an
//! `AckPayload`, answers with `SRProxyPluginMessage(ack = AckPayload(ackId, serverVersion))`
//! on the same channel, which is what silences the proxy's "no ACK from <server>" warning.
//! The skin itself is refreshed through the server's profile API: on Paper that is
//! `PaperSkinApplier.applySkin` → `Player#setPlayerProfile`, i.e. a re-broadcast of the
//! player-info entry to every client (`ModernPaperSkinRefresher` only wraps it; its
//! `refreshOther` is `UnsupportedOperationException`). A 1.20.2+ client renders a
//! player's skin from that player's own player-info entry, so the re-broadcast is also
//! the self-refresh: no respawn is involved on the path production MAIN runs.
//!
//! The channel is not authenticated: SkinsRestorer's codec is a plain `writeUTF` string with no
//! signature, and Velocity forwards a client's plugin messages that the proxy does not cancel.
//! So the backend honours it only when the operator opts in (`skins_restorer_proxy`) and the
//! login is Velocity-forwarded (see `proxy_trusted`).

use crate::host::WorldOps as _;
use uuid::Uuid;

use mc_protocol::item::{MAX_PROFILE_PROPERTIES, ProfileProperty};
use mc_protocol::packets::play_clientbound_ui as up;

use beichen_net::config::{Config, Forwarding};
use beichen_player::conn::ConnExt;


/// The plugin channel the proxy's SkinsRestorer sends on
/// (`WrapperPlayer.MESSAGE_CHANNEL` = `MinecraftChannelIdentifier.from("sr:messagechannel")`).
pub const CHANNEL: &str = "sr:messagechannel";
/// `ChannelType.SKIN_UPDATE_V3.getId()`.
const SKIN_UPDATE_V3: &str = "skinUpdateV3";
/// `ChannelType.SKIN_UPDATE_V2.getId()`.
const SKIN_UPDATE_V2: &str = "SkinUpdateV2";
/// `SRProxyPluginMessage.ChannelType.ACK.getId()`.
const ACK: &str = "ack";
/// `SkinProperty.TEXTURES_NAME`, the profile property this channel carries.
const TEXTURES: &str = "textures";
/// `encode_properties` (`mc_protocol::item`) writes the value and signature with `write_utf8`,
/// which panics past these char bounds: 32767 for the value, 1024 for the signature.
const MAX_VALUE_CHARS: usize = 32767;
const MAX_SIGNATURE_CHARS: usize = 1024;

/// A `SkinProperty` as the channel transports it: the base64 texture blob and its
/// Mojang signature (`SkinProperty.of`, an empty signature for generated skins).
struct SkinUpdate {
    value: String,
    signature: String,
    /// `SkinUpdateV3ChannelPayload.ackPayload`: the proxy asks for an acknowledgement.
    ack: Option<Uuid>,
    /// `AckPayload.proxySrVersion`, echoed in the acknowledgement so the proxy's version
    /// check does not warn (its own backend answers with `BuildData.VERSION`; the
    /// backend here has no SkinsRestorer version to report).
    proxy_version: String,
}

/// Reads the parts of the message this handler needs, Java `DataOutput` style.
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let slice = self.data.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }

    /// `DataInput.readUTF`: a 2-byte big-endian length, then modified UTF-8. The ids,
    /// the base64 texture value and the signature are ASCII, where modified UTF-8 is
    /// plain UTF-8; a value that is not valid UTF-8 is refused rather than lossily read.
    fn utf(&mut self) -> Option<String> {
        let len = u16::from_be_bytes(self.take(2)?.try_into().ok()?) as usize;
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }

    fn boolean(&mut self) -> Option<bool> {
        Some(self.take(1)?[0] != 0)
    }

    fn uuid(&mut self) -> Option<Uuid> {
        let bytes: [u8; 16] = self.take(16)?.try_into().ok()?;
        Some(Uuid::from_bytes(bytes))
    }
}

/// Writes one `DataOutput.writeUTF` string.
fn write_utf(out: &mut Vec<u8>, s: &str) -> Option<()> {
    let len = u16::try_from(s.len()).ok()?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(s.as_bytes());
    Some(())
}

/// `ServerboundPlay::CustomPayload` on `sr:messagechannel`: apply a skin update the
/// proxy sent for `eid`. Returns whether the payload was consumed.
pub fn handle(server: &mut beichen_state::ServerState, eid: i32, channel: &str, data: &[u8]) -> bool {
    if channel != CHANNEL {
        return false;
    }
    // The channel is honoured only when the operator enabled it (`proxy_trusted`).
    if !proxy_trusted(&server.core().config) {
        return false;
    }
    let Some(update) = decode(data) else { return false };
    if !apply(server, eid, &update) {
        return false;
    }
    if let Some(ack) = update.ack {
        acknowledge(server, eid, ack, &update.proxy_version);
    }
    true
}

/// Whether a payload on the channel may be honoured: the operator must say the proxy runs
/// SkinsRestorer (`skins_restorer_proxy`, default off) AND the login must be forwarded by
/// Velocity. The forwarding check alone is not enough: a direct client connects with
/// forwarding `None` and is refused, but a client behind a Velocity proxy can send the same
/// unsigned bytes as the proxy unless the proxy cancels them.
pub fn proxy_trusted(config: &Config) -> bool {
    config.skins_restorer_proxy && matches!(config.forwarding, Forwarding::Velocity { .. })
}

/// Parses the `SkinUpdateV3` / `SkinUpdateV2` payload; `None` for any other channel type
/// (the proxy reuses the channel for its GUI and skull messages, which a backend that
/// only refreshes skins has nothing to do with).
fn decode(data: &[u8]) -> Option<SkinUpdate> {
    let mut r = Reader::new(data);
    let update = match r.utf()?.as_str() {
        SKIN_UPDATE_V3 => {
            let value = r.utf()?;
            let signature = r.utf()?;
            if r.boolean()? {
                let ack = r.uuid()?;
                let proxy_version = r.utf()?;
                SkinUpdate { value, signature, ack: Some(ack), proxy_version }
            } else {
                SkinUpdate { value, signature, ack: None, proxy_version: String::new() }
            }
        }
        SKIN_UPDATE_V2 => {
            SkinUpdate { value: r.utf()?, signature: r.utf()?, ack: None, proxy_version: String::new() }
        }
        _ => return None,
    };
    // `encode_properties` (`mc_protocol::item`) writes the value and signature with `write_utf8`,
    // which panics past these char bounds. Refuse the payload here, so a forged size never reaches
    // the tick thread's profile re-broadcast.
    (update.value.chars().count() <= MAX_VALUE_CHARS && update.signature.chars().count() <= MAX_SIGNATURE_CHARS)
        .then_some(update)
}

/// Replaces the profile's `textures` property and re-broadcasts the player-info entry.
/// `false` when `eid` is not a player this server knows.
///
/// The 16-property refusal below has no unit test: it needs a `Server` holding a live player
/// identity (and `refresh_player_info` to re-broadcast it). It is a warn-only no-op — the
/// identity keeps its 16 properties and only the usual re-broadcast follows — so there is no
/// second observable.
fn apply(server: &mut beichen_state::ServerState, eid: i32, update: &SkinUpdate) -> bool {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return false };
    let uuid = p.identity.uuid;
    let held = p.identity.properties.len();
    match p.identity.properties.iter_mut().find(|prop| prop.name == TEXTURES) {
        Some(prop) => {
            prop.value = update.value.clone();
            prop.signature = (!update.signature.is_empty()).then(|| update.signature.clone());
        }
        // The wire carries at most `MAX_PROFILE_PROPERTIES` entries
        // (`ByteBufCodecs`), and `PlayerInfoEntry::encode_with` writes the first
        // 16, so a 17th identity property could never reach a client. Drop the update with a
        // log instead of growing the list past the wire form.
        None if held < MAX_PROFILE_PROPERTIES => {
            p.identity.properties.push(ProfileProperty {
                name: TEXTURES.to_string(),
                value: update.value.clone(),
                signature: (!update.signature.is_empty()).then(|| update.signature.clone()),
            });
        }
        None => {
            tracing::warn!(
                "skin update for {uuid}: the profile already holds {held} properties (the wire form carries {MAX_PROFILE_PROPERTIES}); textures not added"
            );
        }
    }
    server.refresh_player_info(uuid);
    true
}

/// `SRProxyPluginMessage(ACK, AckChannelPayload(ackId, serverVersion))` back to the
/// proxy, on the same channel. The version echoed is the proxy's own, so its
/// "different version" warning does not fire for a backend that is not SkinsRestorer.
fn acknowledge(server: &mut beichen_state::ServerState, eid: i32, ack_id: Uuid, proxy_version: &str) {
    let Some(p) = server.players().players.get(&eid) else { return };
    let mut out = Vec::with_capacity(48);
    if write_utf(&mut out, ACK).is_none() {
        return;
    }
    // `BuiltInCodecs.UUID_CODEC`: two big-endian longs.
    out.extend_from_slice(&ack_id.as_u128().to_be_bytes());
    if write_utf(&mut out, proxy_version).is_none() {
        return;
    }
    p.conn.send(
        mc_data::packets::play::clientbound::CUSTOM_PAYLOAD,
        &up::CustomPayload {
            channel: CHANNEL.parse().expect("static channel identifier"),
            payload: bytes::Bytes::from(out),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(type_id: &str, value: &str, signature: &str, ack: Option<(Uuid, &str)>) -> Vec<u8> {
        let mut out = Vec::new();
        write_utf(&mut out, type_id).unwrap();
        write_utf(&mut out, value).unwrap();
        write_utf(&mut out, signature).unwrap();
        match ack {
            // `NetworkCodec.optional()`: the boolean byte is always there.
            None => out.push(0),
            Some((id, version)) => {
                out.push(1);
                out.extend_from_slice(&id.as_u128().to_be_bytes());
                write_utf(&mut out, version).unwrap();
            }
        }
        out
    }

    #[test]
    fn decodes_v3_with_and_without_ack() {
        let id = Uuid::from_u128(0x1234_5678_9abc_def0_1122_3344_5566_7788);
        let with = payload(SKIN_UPDATE_V3, "dGV4dHVyZQ==", "", Some((id, "15.12.6")));
        let update = decode(&with).expect("v3 payload");
        assert_eq!(update.value, "dGV4dHVyZQ==");
        assert_eq!(update.signature, "");
        assert_eq!(update.ack, Some(id));
        assert_eq!(update.proxy_version, "15.12.6");

        let without = payload(SKIN_UPDATE_V3, "dGV4dHVyZQ==", "c2ln", None);
        let update = decode(&without).expect("v3 payload without ack");
        assert_eq!(update.signature, "c2ln");
        assert_eq!(update.ack, None);
    }

    #[test]
    fn decodes_v2_and_ignores_other_channel_types() {
        let update = decode(&payload(SKIN_UPDATE_V2, "v", "s", None)).expect("v2 payload");
        assert_eq!((update.value.as_str(), update.signature.as_str()), ("v", "s"));
        assert!(decode(&payload("giveSkull", "v", "s", None)).is_none());
        assert!(decode(&payload("openGUI", "v", "s", None)).is_none());
        assert!(decode(b"").is_none());
    }

    #[test]
    fn only_a_velocity_proxy_with_the_switch_trusts_the_channel() {
        let velocity = Forwarding::Velocity {
            secret: b"secret".to_vec(),
            secret_file: std::path::PathBuf::from("forwarding.secret"),
            trusted_proxies: None,
        };
        let config = |forwarding: Forwarding, skins_restorer_proxy: bool| Config {
            forwarding,
            skins_restorer_proxy,
            ..Config::default()
        };
        assert!(!proxy_trusted(&config(Forwarding::None, true)));
        assert!(!proxy_trusted(&config(velocity.clone(), false)));
        assert!(proxy_trusted(&config(velocity, true)));
    }

    #[test]
    fn truncated_payloads_are_refused() {
        let full = payload(SKIN_UPDATE_V3, "dGV4dHVyZQ==", "", Some((Uuid::nil(), "1.0")));
        for cut in 0..full.len() {
            assert!(decode(&full[..cut]).is_none(), "prefix of {cut} bytes must not decode");
        }
    }

    #[test]
    fn oversized_profile_strings_are_refused() {
        // The largest value `write_utf8` takes is `MAX_VALUE_CHARS` chars; one more is refused.
        let at_limit = "A".repeat(MAX_VALUE_CHARS);
        assert!(decode(&payload(SKIN_UPDATE_V2, &at_limit, "", None)).is_some());
        let over_value = "A".repeat(MAX_VALUE_CHARS + 1);
        assert!(decode(&payload(SKIN_UPDATE_V2, &over_value, "", None)).is_none());
        let over_signature = "A".repeat(MAX_SIGNATURE_CHARS + 1);
        assert!(decode(&payload(SKIN_UPDATE_V3, "dGV4dHVyZQ==", &over_signature, None)).is_none());
    }
}
