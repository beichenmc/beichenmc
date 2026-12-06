//! Online-mode cryptography: RSA-1024 keypair, Minecraft AES-128/CFB8 stream
//! encryption, two's-complement SHA-1 server hash, and Mojang `hasJoined` verification.

use std::sync::Arc;
use std::time::Duration;

use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use anyhow::{anyhow, Context, Result};
use mc_protocol::item::ProfileProperty;
use rsa::pkcs8::EncodePublicKey;
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use uuid::Uuid;

pub type Aes128Cfb8Enc = cfb8::Encryptor<aes::Aes128>;
pub type Aes128Cfb8Dec = cfb8::Decryptor<aes::Aes128>;

/// Proxy-wide RSA-1024 keypair generated once at startup.
#[derive(Clone)]
pub struct ProxyKeypair {
    priv_key: Arc<RsaPrivateKey>,
    pub_der: Arc<Vec<u8>>,
}

impl ProxyKeypair {
    pub fn generate() -> Result<Self> {
        let mut rng = rsa::rand_core::OsRng;
        let priv_key = RsaPrivateKey::new(&mut rng, 1024)
            .context("failed to generate RSA-1024 keypair")?;
        let pub_der = priv_key
            .to_public_key()
            .to_public_key_der()
            .context("failed to encode RSA public key SPKI DER")?
            .as_bytes()
            .to_vec();
        Ok(Self {
            priv_key: Arc::new(priv_key),
            pub_der: Arc::new(pub_der),
        })
    }

    pub fn public_key_der(&self) -> &[u8] {
        &self.pub_der
    }

    pub fn decrypt_pkcs1v15(&self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        self.priv_key
            .decrypt(Pkcs1v15Encrypt, ciphertext)
            .map_err(|e| anyhow!("RSA decrypt failed: {e}"))
    }
}

/// Stateful AES-128/CFB8 cipher pair for one encrypted Minecraft connection.
pub struct StreamCipher {
    enc: Aes128Cfb8Enc,
    dec: Aes128Cfb8Dec,
}

impl StreamCipher {
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self {
            enc: Aes128Cfb8Enc::new(shared_secret.into(), shared_secret.into()),
            dec: Aes128Cfb8Dec::new(shared_secret.into(), shared_secret.into()),
        }
    }

    #[inline]
    pub fn encrypt(&mut self, data: &mut [u8]) {
        for b in data.iter_mut() {
            self.enc.encrypt_block_mut(std::slice::from_mut(b).into());
        }
    }

    #[inline]
    pub fn decrypt(&mut self, data: &mut [u8]) {
        for b in data.iter_mut() {
            self.dec.decrypt_block_mut(std::slice::from_mut(b).into());
        }
    }

    pub fn into_parts(self) -> (Option<Aes128Cfb8Enc>, Option<Aes128Cfb8Dec>) {
        (Some(self.enc), Some(self.dec))
    }

    pub fn from_parts(enc: Aes128Cfb8Enc, dec: Aes128Cfb8Dec) -> Self {
        Self { enc, dec }
    }
}

/// Minecraft's signed two's-complement SHA-1 hex digest used by `sessionserver.mojang.com`.
/// Matches `new BigInteger(sha1.digest()).toString(16)`.
pub fn minecraft_server_hash(server_id: &str, shared_secret: &[u8], pub_key_der: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(server_id.as_bytes());
    hasher.update(shared_secret);
    hasher.update(pub_key_der);
    let mut digest: [u8; 20] = hasher.finalize().into();

    let negative = (digest[0] & 0x80) != 0;
    if negative {
        // Two's complement negate 160-bit big-endian integer
        let mut carry = true;
        for b in digest.iter_mut().rev() {
            *b = !*b;
            if carry {
                let (v, ov) = b.overflowing_add(1);
                *b = v;
                carry = ov;
            }
        }
    }

    let mut hex = String::with_capacity(41);
    if negative {
        hex.push('-');
    }
    let mut started = false;
    for b in digest {
        let hi = b >> 4;
        let lo = b & 0x0F;
        if started || hi != 0 {
            hex.push(hex_nibble(hi));
            started = true;
        }
        if started || lo != 0 {
            hex.push(hex_nibble(lo));
            started = true;
        }
    }
    if !started {
        hex.push('0');
    }
    hex
}

#[inline]
fn hex_nibble(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        _ => (b'a' + (n - 10)) as char,
    }
}

/// Verified Mojang profile returned by `hasJoined`.
#[derive(Debug, Clone)]
pub struct VerifiedMojangProfile {
    pub uuid: Uuid,
    pub name: String,
    pub properties: Vec<ProfileProperty>,
}

#[derive(Debug, Deserialize)]
struct HasJoinedResponse {
    id: String,
    name: String,
    #[serde(default)]
    properties: Vec<RawProp>,
}

#[derive(Debug, Deserialize)]
struct RawProp {
    name: String,
    value: String,
    signature: Option<String>,
}

/// Verify an online-mode player against Mojang's `hasJoined` endpoint.
pub async fn verify_has_joined(
    http: &reqwest::Client,
    session_url: &str,
    username: &str,
    server_hash: &str,
    client_ip: Option<&str>,
) -> Result<VerifiedMojangProfile> {
    let mut req = http
        .get(session_url)
        .timeout(Duration::from_secs(8))
        .query(&[("username", username), ("serverId", server_hash)]);
    if let Some(ip) = client_ip {
        req = req.query(&[("ip", ip)]);
    }
    let resp = req.send().await.context("Mojang hasJoined request failed")?;
    if resp.status().as_u16() == 204 || !resp.status().is_success() {
        return Err(anyhow!(
            "Mojang authentication failed (HTTP {})",
            resp.status()
        ));
    }
    let body: HasJoinedResponse = resp.json().await.context("invalid Mojang hasJoined JSON")?;
    let uuid = Uuid::parse_str(&body.id).context("invalid UUID from Mojang hasJoined")?;
    let properties = body
        .properties
        .into_iter()
        .map(|p| ProfileProperty {
            name: p.name,
            value: p.value,
            signature: p.signature,
        })
        .collect();
    Ok(VerifiedMojangProfile {
        uuid,
        name: body.name,
        properties,
    })
}

/// Offline-mode UUID matching Java's `UUID.nameUUIDFromBytes("OfflinePlayer:" + name)`.
pub fn offline_uuid(name: &str) -> Uuid {
    use md5::{Digest as _, Md5};
    let mut hasher = Md5::new();
    hasher.update(b"OfflinePlayer:");
    hasher.update(name.as_bytes());
    let mut bytes: [u8; 16] = hasher.finalize().into();
    bytes[6] = (bytes[6] & 0x0f) | 0x30; // version 3
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // IETF variant
    Uuid::from_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minecraft_sha1_matches_official_vectors() {
        // Classic Minecraft wiki test vectors:
        assert_eq!(
            minecraft_server_hash("Notch", &[], &[]),
            "4ed1f46bbe04bc756bcb17c0c7ce3e4632f06a48"
        );
        assert_eq!(
            minecraft_server_hash("jeb_", &[], &[]),
            "-7c9d5b0044c130109a5d7b5fb5c317c02b4e28c1"
        );
        assert_eq!(
            minecraft_server_hash("simon", &[], &[]),
            "88e16a1019277b15d58faf0541e11910eb756f6"
        );
    }

    #[test]
    fn aes_cfb8_roundtrip_and_rsa_decrypt() {
        let kp = ProxyKeypair::generate().unwrap();
        let secret = [0x42u8; 16];
        let mut rng = rsa::rand_core::OsRng;
        let ct = kp
            .priv_key
            .to_public_key()
            .encrypt(&mut rng, Pkcs1v15Encrypt, &secret)
            .unwrap();
        assert_eq!(kp.decrypt_pkcs1v15(&ct).unwrap(), secret);

        let mut c1 = StreamCipher::new(&secret);
        let mut c2 = StreamCipher::new(&secret);
        let orig = b"Hello BeichenMC Rust Velocity Proxy!".to_vec();
        let mut buf = orig.clone();
        c1.encrypt(&mut buf);
        assert_ne!(buf, orig);
        c2.decrypt(&mut buf);
        assert_eq!(buf, orig);
    }
}
