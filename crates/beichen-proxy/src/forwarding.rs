//! Velocity Modern Forwarding (`v1..v4` HMAC-SHA256 `velocity:player_info`)
//! and Legacy BungeeCord forwarding — byte-exact match to `crates/beichen-net/src/velocity.rs`
//! and Paper/Velocity `VelocityProxy.createForwardingData`.

use std::net::IpAddr;

use hmac::{Hmac, Mac};
use mc_protocol::item::ProfileProperty;
use mc_protocol::{Encode, VarInt};
use sha2::Sha256;
use uuid::Uuid;

pub const VELOCITY_CHANNEL: &str = "velocity:player_info";
pub const MODERN_DEFAULT: i32 = 1;
pub const MODERN_LAZY_SESSION: i32 = 4;

/// Build the signed `velocity:player_info` response payload (`HMAC-SHA256(secret, data) || data`).
pub fn build_modern_forwarding_payload(
    secret: &[u8],
    requested_version: u8,
    client_ip: IpAddr,
    uuid: Uuid,
    username: &str,
    properties: &[ProfileProperty],
) -> Vec<u8> {
    let negotiated = if requested_version >= MODERN_LAZY_SESSION as u8 {
        MODERN_LAZY_SESSION
    } else {
        MODERN_DEFAULT
    };

    let mut data = Vec::with_capacity(128 + properties.len() * 128);
    VarInt(negotiated).encode(&mut data);
    mc_protocol::write_utf8(&mut data, &client_ip.to_string(), 32767);
    uuid.encode(&mut data);
    mc_protocol::write_utf8(&mut data, username, 16);
    VarInt(properties.len() as i32).encode(&mut data);
    for p in properties {
        mc_protocol::write_utf8(&mut data, &p.name, 32767);
        mc_protocol::write_utf8(&mut data, &p.value, 32767);
        match &p.signature {
            Some(sig) => {
                true.encode(&mut data);
                mc_protocol::write_utf8(&mut data, sig, 32767);
            }
            None => false.encode(&mut data),
        }
    }

    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret)
        .expect("HMAC-SHA256 accepts any key length");
    mac.update(&data);
    let sig = mac.finalize().into_bytes();

    let mut out = Vec::with_capacity(32 + data.len());
    out.extend_from_slice(&sig);
    out.extend_from_slice(&data);
    out
}

/// Build BungeeCord legacy forwarding hostname (`original_host\0client_ip\0uuid_nodash\0props_json`).
pub fn build_legacy_forwarding_host(
    original_host: &str,
    client_ip: IpAddr,
    uuid: Uuid,
    properties: &[ProfileProperty],
) -> String {
    let clean_host = original_host
        .split('\0')
        .next()
        .unwrap_or(original_host)
        .split('?')
        .next()
        .unwrap_or(original_host);
    let uuid_nodash = uuid.simple().to_string();
    if properties.is_empty() {
        format!("{clean_host}\0{client_ip}\0{uuid_nodash}")
    } else {
        let json_props: Vec<serde_json::Value> = properties
            .iter()
            .map(|p| {
                let mut obj = serde_json::json!({
                    "name": p.name,
                    "value": p.value,
                });
                if let Some(ref sig) = p.signature {
                    obj["signature"] = serde_json::Value::String(sig.clone());
                }
                obj
            })
            .collect();
        let encoded = serde_json::to_string(&json_props).unwrap_or_else(|_| "[]".to_owned());
        format!("{clean_host}\0{client_ip}\0{uuid_nodash}\0{encoded}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddr};

    #[test]
    fn modern_forwarding_verifies_with_hmac_sha256() {
        let secret = b"super-secret-velocity-key-32-chars!!";
        let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 12));
        let uuid = Uuid::new_v4();
        let props = vec![ProfileProperty {
            name: "textures".into(),
            value: "eyJ0ZXh0dXJlcyI6e319".into(),
            signature: Some("sig123".into()),
        }];
        let payload = build_modern_forwarding_payload(secret, 4, ip, uuid, "HenPlayer", &props);
        assert!(payload.len() > 32);

        // Verify HMAC exactly as `crates/beichen-net/src/velocity.rs` does!
        let (sig, data) = payload.split_at(32);
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret).unwrap();
        mac.update(data);
        mac.verify_slice(sig).expect("HMAC mismatch");
        let _ = SocketAddr::new(ip, 25565);
    }
}
