//! Velocity modern forwarding (`deploy/proxy/README.md` §5).
//!
//! On login the backend sends `Login Plugin Request` on
//! `velocity:player_info` with payload `[4]` (MODERN_LAZY_SESSION); the proxy
//! answers with `HMAC-SHA256(secret, data) || data` where `data` is the
//! forwarding payload. Verification is HMAC over everything after the first
//! 32 bytes, compared in constant time.

use std::net::{IpAddr, SocketAddr};

use hmac::{Hmac, Mac};
use mc_protocol::item::{MAX_PROFILE_PROPERTIES, ProfileProperty};
use mc_protocol::{Decode, VarInt};
use sha2::Sha256;
use uuid::Uuid;

use super::{valid_player_name, Profile};

/// `velocity:player_info` plugin channel.
pub const CHANNEL: &str = "velocity:player_info";
/// `MODERN_LAZY_SESSION` — requested forwarding version (single byte `0x04`).
pub const REQUESTED_VERSION: u8 = 4;

/// Max forwarding payload we accept (a bit over the vanilla 1 MiB cap for
/// login queries would be pointless; properties stay small).
const MAX_DATA_LEN: usize = 1_048_576;

/// Verify the HMAC and parse the forwarding data. Returns `None` on any
/// failure — the caller MUST disconnect (signature failure = impersonation).
pub fn verify_and_parse(secret: &[u8], payload: &[u8], peer: SocketAddr) -> Option<Profile> {
    if secret.is_empty() || payload.len() < 32 || payload.len() > MAX_DATA_LEN + 64 {
        return None;
    }
    let (sig, data) = payload.split_at(32);
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret).ok()?;
    mac.update(data);
    // Constant-time compare (subtle::ConstantTimeEq equivalent via slice).
    mac.verify_slice(sig).ok()?;

    let mut r = data;
    let _version = VarInt::decode(&mut r).ok()?.0; // negotiated version
    let address = read_str(&mut r)?;
    let uuid = Uuid::decode(&mut r).ok()?;
    let username = read_str(&mut r)?;
    // The Hello name is checked the same way (`ServerboundHelloPacket`, `readUtf(16)`), and a forwarded name
    // becomes the profile name the tick thread and the player list use.
    if !valid_player_name(&username) {
        return None;
    }
    let count = VarInt::decode(&mut r).ok()?.0;
    // Velocity's own `GameProfile` carries an unbounded property list and Paper writes it
    // verbatim into the forwarding payload (`VelocityProxy.createForwardingData`), so the
    // signed payload can name more entries than the game profile wire form holds. The
    // payload bound stays generous; the wire cap is applied after the parse.
    if !(0..=64).contains(&count) {
        return None;
    }
    let mut properties = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let name = read_str(&mut r)?;
        let value = read_str(&mut r)?;
        let has_sig = bool::decode(&mut r).ok()?;
        let signature = if has_sig { Some(read_str(&mut r)?) } else { None };
        properties.push(ProfileProperty { name, value, signature });
    }
    // `ByteBufCodecs.GAME_PROFILE_PROPERTIES` (`ByteBufCodecs`) encodes
    // `writeCount(output, properties.size(), 16)` and the client decodes it with
    // `readCount(input, 16)`: a 17th entry is an `EncoderException` on vanilla's server and a
    // decoder error (disconnect) on every client. Keep the first
    // [`MAX_PROFILE_PROPERTIES`] and log the drop; the login itself is still valid and
    // HMAC-verified.
    if properties.len() > MAX_PROFILE_PROPERTIES {
        tracing::warn!(
            "velocity: {count} forwarded profile properties for {username:?}; the game profile wire form carries {MAX_PROFILE_PROPERTIES}, dropping the extra {}",
            properties.len() - MAX_PROFILE_PROPERTIES
        );
        properties.truncate(MAX_PROFILE_PROPERTIES);
    }
    // v2/v3 key trailers are ignored (v4 carries no in-line key material).

    // The forwarded address is `host:port` of the *player*; parse leniently,
    // fall back to the proxy's address.
    let address = resolve_address(&address).unwrap_or(peer);
    Some(Profile { uuid, name: username, properties, address })
}

/// Whether a forwarded login from `peer` may be trusted. With a
/// `trusted_proxies` allowlist only those source addresses are accepted;
/// without one, any source that knows the secret is.
pub fn source_allowed(trusted: Option<&[IpAddr]>, peer: IpAddr) -> bool {
    let Some(list) = trusted else { return true };
    let peer = canonical(peer);
    list.iter().any(|ip| canonical(*ip) == peer)
}

/// `::ffff:a.b.c.d` as `a.b.c.d`, so an IPv4 proxy on a dual-stack listener
/// matches its IPv4 allowlist entry.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

fn read_str(r: &mut &[u8]) -> Option<String> {
    let n = VarInt::decode(r).ok()?.0;
    if !(0..=32767).contains(&n) {
        return None;
    }
    let n = n as usize;
    if r.len() < n {
        return None;
    }
    let s = std::str::from_utf8(&r[..n]).ok()?.to_string();
    *r = &r[n..];
    Some(s)
}

/// Velocity sends the address as `"ip"` or `"ip:port"` (may be an IPv6
/// literal). Produce a `SocketAddr` with port 0 when no port parses.
fn resolve_address(s: &str) -> Option<SocketAddr> {
    if let Ok(sa) = s.parse::<SocketAddr>() {
        return Some(sa);
    }
    // Bare IP (v4 or v6).
    if let Ok(ip) = s.parse::<std::net::IpAddr>() {
        return Some(SocketAddr::new(ip, 0));
    }
    // Strip a trailing :port if it is not a valid SocketAddr (e.g. IPv6
    // without brackets).
    if let Some((host, _)) = s.rsplit_once(':')
        && let Ok(ip) = host.parse::<std::net::IpAddr>()
    {
        return Some(SocketAddr::new(ip, 0));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_proxies_gate_forwarding_by_source() {
        let proxy: IpAddr = "10.0.0.5".parse().unwrap();
        let list = [proxy];
        let stranger: IpAddr = "203.0.113.9".parse().unwrap();
        assert!(source_allowed(None, stranger), "no allowlist: any source");
        assert!(source_allowed(Some(&list), proxy));
        assert!(!source_allowed(Some(&list), stranger));
        assert!(source_allowed(Some(&list), "::ffff:10.0.0.5".parse().unwrap()), "the mapped form of a listed proxy");
        assert!(!source_allowed(Some(&list), "::ffff:203.0.113.9".parse().unwrap()));
    }

    /// A forwarded username gets the Hello check. A correctly signed payload with a bad name is refused, as is one
    /// with a name too long for `readUtf(16)`.
    #[test]
    fn forwarded_username_must_be_a_valid_player_name() {
        use hmac::Mac;
        let secret = b"forwarding-secret";
        let peer: SocketAddr = "127.0.0.1:25565".parse().unwrap();
        let signed = |name: &str| {
            let mut data = Vec::new();
            mc_protocol::Encode::encode(&VarInt(1), &mut data);
            mc_protocol::write_utf8(&mut data, "203.0.113.7:4000", 255);
            data.extend_from_slice(Uuid::from_u128(7).as_bytes());
            mc_protocol::write_utf8(&mut data, name, 32767);
            mc_protocol::Encode::encode(&VarInt(0), &mut data);
            let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret).unwrap();
            mac.update(&data);
            let mut out = mac.finalize().into_bytes().to_vec();
            out.extend_from_slice(&data);
            out
        };
        assert!(verify_and_parse(secret, &signed("Valid_Name"), peer).is_some());
        assert!(verify_and_parse(secret, &signed("bad name!"), peer).is_none());
        assert!(verify_and_parse(secret, &signed("ThisNameIsFarTooLong"), peer).is_none());
    }

    /// Paper writes Velocity's profile properties verbatim into the forwarding payload
    /// (`VelocityProxy.createForwardingData`) and Velocity's `GameProfile` has no cap, while the
    /// game-profile wire form carries 16 (`ByteBufCodecs`). A signed payload with
    /// more must still log in, with the first 16 kept. Fail-before: every property was kept, so
    /// `encode_properties` tripped `debug_assert!` in a debug build and a vanilla client
    /// rejected the profile at `readCount(input, 16)` in a release build.
    #[test]
    fn forwarded_properties_are_capped_at_the_wire_limit() {
        use hmac::Mac;
        let secret = b"forwarding-secret";
        let peer: SocketAddr = "127.0.0.1:25565".parse().unwrap();
        let signed = |props: usize| {
            let mut data = Vec::new();
            mc_protocol::Encode::encode(&VarInt(1), &mut data);
            mc_protocol::write_utf8(&mut data, "203.0.113.7:4000", 255);
            data.extend_from_slice(Uuid::from_u128(7).as_bytes());
            mc_protocol::write_utf8(&mut data, "Valid_Name", 32767);
            mc_protocol::Encode::encode(&VarInt(props as i32), &mut data);
            for i in 0..props {
                mc_protocol::write_utf8(&mut data, &format!("prop{i}"), 32767);
                mc_protocol::write_utf8(&mut data, "value", 32767);
                mc_protocol::Encode::encode(&false, &mut data);
            }
            let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret).unwrap();
            mac.update(&data);
            let mut out = mac.finalize().into_bytes().to_vec();
            out.extend_from_slice(&data);
            out
        };
        let over = verify_and_parse(secret, &signed(MAX_PROFILE_PROPERTIES + 1), peer)
            .expect("a valid signed login");
        assert_eq!(over.properties.len(), MAX_PROFILE_PROPERTIES);
        assert_eq!(over.properties[0].name, "prop0");
        assert_eq!(over.properties[MAX_PROFILE_PROPERTIES - 1].name, "prop15");
        assert_eq!(
            verify_and_parse(secret, &signed(64), peer).unwrap().properties.len(),
            MAX_PROFILE_PROPERTIES
        );
        // At or below the cap nothing is dropped.
        assert_eq!(verify_and_parse(secret, &signed(2), peer).unwrap().properties.len(), 2);
        assert!(verify_and_parse(secret, &signed(65), peer).is_none(), "the payload bound still holds");
    }

    #[test]
    fn verify_and_parse_survives_signed_adversarial_corpus() {
        let secret = b"fuzz-smoke-secret";
        let peer: SocketAddr = "127.0.0.1:25565".parse().unwrap();
        let mut state: u64 = 0x5645_4C4F_F022_0001;
        let mut next_u8 = || -> u8 {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8
        };
        for len in 0..=160 {
            let mut body = vec![0u8; len];
            for b in &mut body {
                *b = next_u8();
            }
            let _ = verify_and_parse(secret, &body, peer);
            let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret).unwrap();
            mac.update(&body);
            let mut signed = Vec::with_capacity(32 + body.len());
            signed.extend_from_slice(&mac.finalize().into_bytes());
            signed.extend_from_slice(&body);
            let _ = verify_and_parse(secret, &signed, peer);
        }
    }
}
