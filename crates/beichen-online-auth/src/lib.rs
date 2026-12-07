//! Shared Minecraft online-mode cryptography and Mojang session verification:
//! - RSA-1024 keypair generation and PKCS#1 v1.5 decryption ([`ServerKeypair`])
//! - AES-128/CFB8 stream encryption & decryption ([`StreamCipher`], [`encrypt_cfb8`], [`decrypt_cfb8`])
//! - Two's-complement SHA-1 server hash ([`minecraft_server_hash`])
//! - Mojang `hasJoined` HTTPS verification ([`verify_has_joined`]) with bounded response sizes
//! - Offline-mode v3 UUID derivation ([`offline_uuid`])

use std::sync::Arc;
use std::time::Duration;

use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use anyhow::{Context, Result, anyhow};
use mc_protocol::item::ProfileProperty;
use rsa::pkcs8::EncodePublicKey;
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use thiserror::Error;
use uuid::Uuid;

/// Official Mojang session server `hasJoined` endpoint.
pub const DEFAULT_MOJANG_SESSION_URL: &str =
    "https://sessionserver.mojang.com/session/minecraft/hasJoined";

/// Maximum HTTP response body size accepted from a session server (64 KiB).
/// A real Mojang `hasJoined` payload with signed `textures` is ~1–2 KiB.
const MAX_HAS_JOINED_RESPONSE_BYTES: usize = 64 * 1024;

/// Maximum profile properties accepted from a session server (matches protocol limit).
const MAX_PROFILE_PROPERTIES: usize = 16;

/// AES-128/CFB8 encryptor used for serverbound (client) or clientbound (server) Minecraft streams.
pub type Aes128Cfb8Enc = cfb8::Encryptor<aes::Aes128>;
/// AES-128/CFB8 decryptor used for Minecraft streams.
pub type Aes128Cfb8Dec = cfb8::Decryptor<aes::Aes128>;

/// Server-wide RSA-1024 keypair generated once at startup.
#[derive(Clone)]
pub struct ServerKeypair {
    priv_key: Arc<RsaPrivateKey>,
    pub_der: Arc<Vec<u8>>,
}

/// Alias retained for proxy callers.
pub type ProxyKeypair = ServerKeypair;

impl ServerKeypair {
    /// Generate a fresh 1024-bit RSA keypair using OS entropy.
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

    /// SubjectPublicKeyInfo DER encoding of the RSA public key sent in `login::Hello`.
    pub fn public_key_der(&self) -> &[u8] {
        &self.pub_der
    }

    /// Expected RSA-1024 ciphertext length in bytes (128 bytes).
    pub const fn ciphertext_len(&self) -> usize {
        128
    }

    /// Decrypt a PKCS#1 v1.5 encrypted payload (shared secret or verify token).
    pub fn decrypt_pkcs1v15(&self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        self.priv_key
            .decrypt(Pkcs1v15Encrypt, ciphertext)
            .map_err(|e| anyhow!("RSA decrypt failed: {e}"))
    }
}

/// Construct a Minecraft AES-128/CFB8 encryptor (key = IV = 16-byte shared secret).
#[inline]
pub fn new_encryptor(shared_secret: &[u8; 16]) -> Aes128Cfb8Enc {
    Aes128Cfb8Enc::new(shared_secret.into(), shared_secret.into())
}

/// Construct a Minecraft AES-128/CFB8 decryptor (key = IV = 16-byte shared secret).
#[inline]
pub fn new_decryptor(shared_secret: &[u8; 16]) -> Aes128Cfb8Dec {
    Aes128Cfb8Dec::new(shared_secret.into(), shared_secret.into())
}

/// Encrypt `data` in-place with AES-128/CFB8, advancing the cipher state.
#[inline]
pub fn encrypt_cfb8(enc: &mut Aes128Cfb8Enc, data: &mut [u8]) {
    for b in data.iter_mut() {
        enc.encrypt_block_mut(std::slice::from_mut(b).into());
    }
}

/// Encrypt `src` directly into `dst` (must have the same length) with AES-128/CFB8,
/// advancing the cipher state without an intermediate copy pass.
#[inline]
pub fn encrypt_cfb8_b2b(enc: &mut Aes128Cfb8Enc, src: &[u8], dst: &mut [u8]) {
    assert_eq!(src.len(), dst.len(), "encrypt_cfb8_b2b requires equal-length slices");
    for (s, d) in src.iter().zip(dst.iter_mut()) {
        enc.encrypt_block_b2b_mut(std::slice::from_ref(s).into(), std::slice::from_mut(d).into());
    }
}

/// Decrypt `data` in-place with AES-128/CFB8, advancing the cipher state.
#[inline]
pub fn decrypt_cfb8(dec: &mut Aes128Cfb8Dec, data: &mut [u8]) {
    for b in data.iter_mut() {
        dec.decrypt_block_mut(std::slice::from_mut(b).into());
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
            enc: new_encryptor(shared_secret),
            dec: new_decryptor(shared_secret),
        }
    }

    #[inline]
    pub fn encrypt(&mut self, data: &mut [u8]) {
        encrypt_cfb8(&mut self.enc, data);
    }

    #[inline]
    pub fn decrypt(&mut self, data: &mut [u8]) {
        decrypt_cfb8(&mut self.dec, data);
    }

    pub fn into_parts(self) -> (Option<Aes128Cfb8Enc>, Option<Aes128Cfb8Dec>) {
        (Some(self.enc), Some(self.dec))
    }

    pub fn from_parts(enc: Aes128Cfb8Enc, dec: Aes128Cfb8Dec) -> Self {
        Self { enc, dec }
    }
}

/// Constant-time byte-slice equality check (used to verify the 4-byte challenge token).
#[inline]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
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
#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedMojangProfile {
    pub uuid: Uuid,
    pub name: String,
    pub properties: Vec<ProfileProperty>,
}

/// Structured failure from Mojang `hasJoined` verification so callers can map
/// unauthenticated accounts vs upstream outages to vanilla disconnect keys.
#[derive(Debug, Error)]
pub enum HasJoinedError {
    /// Session server returned HTTP 204 No Content (invalid / unauthenticated session).
    #[error("Mojang authentication failed (unverified username)")]
    Unverified,
    /// Session server could not be reached, timed out, or returned an HTTP error.
    #[error("Mojang authentication servers unavailable: {0}")]
    AuthServersDown(String),
    /// Session server returned HTTP 200 with a malformed or oversized response.
    #[error("invalid Mojang hasJoined response: {0}")]
    InvalidResponse(String),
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

/// Shared pooled HTTP client type returned by [`build_http_client`].
pub use reqwest::Client as HttpClient;

/// Ensure a process-wide `rustls` `CryptoProvider` (`ring`) is installed.
///
/// When both `ring` (via `reqwest/rustls-tls`) and `aws-lc-rs` (via `minreq/https-rustls`
/// when `beichen-plugin-bridge/tls` is enabled) are unified into the same binary,
/// `rustls 0.23` cannot auto-select a provider and panics on the first HTTPS request
/// unless one has been explicitly installed. Calling this at startup and before building
/// HTTPS clients makes TLS deterministic across the whole process.
pub fn install_default_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Construct a shared pooled HTTPS client configured for Mojang session verification.
pub fn build_http_client() -> Result<HttpClient> {
    install_default_crypto_provider();
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(60))
        .pool_max_idle_per_host(16)
        .user_agent(concat!("beichenmc/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("failed to build Mojang session HTTP client")
}

/// Verify an online-mode player against Mojang's `hasJoined` endpoint.
pub async fn verify_has_joined(
    http: &reqwest::Client,
    session_url: &str,
    username: &str,
    server_hash: &str,
    client_ip: Option<&str>,
) -> std::result::Result<VerifiedMojangProfile, HasJoinedError> {
    let mut req = http
        .get(session_url)
        .timeout(Duration::from_secs(8))
        .query(&[("username", username), ("serverId", server_hash)]);
    if let Some(ip) = client_ip {
        req = req.query(&[("ip", ip)]);
    }
    let mut resp = req
        .send()
        .await
        .map_err(|e| HasJoinedError::AuthServersDown(e.to_string()))?;

    let status = resp.status();
    if status.as_u16() == 204 {
        return Err(HasJoinedError::Unverified);
    }
    if !status.is_success() {
        return Err(HasJoinedError::AuthServersDown(format!("HTTP {status}")));
    }

    // Stream response chunks with a strict size ceiling to prevent OOM from a
    // misconfigured or hostile custom session endpoint.
    let mut raw = Vec::with_capacity(
        resp.content_length()
            .map(|n| (n as usize).min(MAX_HAS_JOINED_RESPONSE_BYTES))
            .unwrap_or(2048),
    );
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| HasJoinedError::AuthServersDown(e.to_string()))?
    {
        if raw.len().saturating_add(chunk.len()) > MAX_HAS_JOINED_RESPONSE_BYTES {
            return Err(HasJoinedError::InvalidResponse(format!(
                "response body exceeded {MAX_HAS_JOINED_RESPONSE_BYTES} bytes"
            )));
        }
        raw.extend_from_slice(&chunk);
    }

    let body: HasJoinedResponse = serde_json::from_slice(&raw)
        .map_err(|e| HasJoinedError::InvalidResponse(format!("JSON parse: {e}")))?;
    let uuid = Uuid::parse_str(&body.id)
        .map_err(|e| HasJoinedError::InvalidResponse(format!("invalid UUID: {e}")))?;
    if body.name.is_empty()
        || body.name.len() > 16
        || !body
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(HasJoinedError::InvalidResponse(format!(
            "invalid canonical username {:?}",
            body.name
        )));
    }
    if body.properties.len() > MAX_PROFILE_PROPERTIES {
        return Err(HasJoinedError::InvalidResponse(format!(
            "too many profile properties ({} > {MAX_PROFILE_PROPERTIES})",
            body.properties.len()
        )));
    }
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn minecraft_sha1_matches_official_vectors() {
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
        let kp = ServerKeypair::generate().unwrap();
        let secret = [0x42u8; 16];
        let mut rng = rsa::rand_core::OsRng;
        let ct = kp
            .priv_key
            .to_public_key()
            .encrypt(&mut rng, Pkcs1v15Encrypt, &secret)
            .unwrap();
        assert_eq!(ct.len(), kp.ciphertext_len());
        assert_eq!(kp.decrypt_pkcs1v15(&ct).unwrap(), secret);

        // In-place roundtrip
        let mut c1 = StreamCipher::new(&secret);
        let mut c2 = StreamCipher::new(&secret);
        let orig = b"Hello BeichenMC Standalone Online-Mode!".to_vec();
        let mut buf = orig.clone();
        c1.encrypt(&mut buf);
        assert_ne!(buf, orig);
        c2.decrypt(&mut buf);
        assert_eq!(buf, orig);

        // Buffer-to-buffer encrypt matches in-place byte-for-byte
        let mut enc_inplace = new_encryptor(&secret);
        let mut enc_b2b = new_encryptor(&secret);
        let mut out_inplace = orig.clone();
        encrypt_cfb8(&mut enc_inplace, &mut out_inplace);
        let mut out_b2b = vec![0u8; orig.len()];
        encrypt_cfb8_b2b(&mut enc_b2b, &orig, &mut out_b2b);
        assert_eq!(out_b2b, out_inplace);
    }

    #[test]
    fn constant_time_eq_checks_bytes_and_length() {
        assert!(constant_time_eq(&[1, 2, 3, 4], &[1, 2, 3, 4]));
        assert!(!constant_time_eq(&[1, 2, 3, 4], &[1, 2, 3, 5]));
        assert!(!constant_time_eq(&[1, 2, 3], &[1, 2, 3, 4]));
    }

    async fn spawn_mock_http(response: String) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let _ = sock.write_all(response.as_bytes()).await;
            let _ = sock.shutdown().await;
            req
        });
        (format!("http://{addr}/hasJoined"), handle)
    }

    #[tokio::test]
    async fn verify_has_joined_parses_profile_and_forwards_optional_ip() {
        let uuid = Uuid::new_v4();
        let body = serde_json::json!({
            "id": uuid.simple().to_string(),
            "name": "StandalonePlayer",
            "properties": [{
                "name": "textures",
                "value": "dGVzdA==",
                "signature": "c2ln"
            }]
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let (url, req_task) = spawn_mock_http(resp).await;
        let http = build_http_client().unwrap();

        let profile = verify_has_joined(&http, &url, "StandalonePlayer", "-abc123", Some("198.51.100.7"))
            .await
            .expect("200 OK must succeed");
        assert_eq!(profile.uuid, uuid);
        assert_eq!(profile.name, "StandalonePlayer");
        assert_eq!(profile.properties.len(), 1);
        assert_eq!(profile.properties[0].name, "textures");
        assert_eq!(profile.properties[0].signature.as_deref(), Some("c2ln"));

        let req = req_task.await.unwrap();
        assert!(req.contains("username=StandalonePlayer"), "req: {req}");
        assert!(req.contains("serverId=-abc123"), "req: {req}");
        assert!(req.contains("ip=198.51.100.7"), "req: {req}");
    }

    #[tokio::test]
    async fn verify_has_joined_maps_204_and_500_and_oversized() {
        let http = build_http_client().unwrap();

        let (url_204, t1) =
            spawn_mock_http("HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".into()).await;
        let err = verify_has_joined(&http, &url_204, "Bob", "hash", None)
            .await
            .unwrap_err();
        assert!(matches!(err, HasJoinedError::Unverified), "got {err:?}");
        let _ = t1.await;

        let (url_500, t2) = spawn_mock_http(
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .into(),
        )
        .await;
        let err = verify_has_joined(&http, &url_500, "Bob", "hash", None)
            .await
            .unwrap_err();
        assert!(matches!(err, HasJoinedError::AuthServersDown(_)), "got {err:?}");
        let _ = t2.await;

        let big = "a".repeat(MAX_HAS_JOINED_RESPONSE_BYTES + 128);
        let resp_big = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            big.len(),
            big
        );
        let (url_big, t3) = spawn_mock_http(resp_big).await;
        let err = verify_has_joined(&http, &url_big, "Bob", "hash", None)
            .await
            .unwrap_err();
        assert!(matches!(err, HasJoinedError::InvalidResponse(_)), "got {err:?}");
        let _ = t3.await;
    }

    #[test]
    fn install_default_crypto_provider_is_idempotent() {
        install_default_crypto_provider();
        install_default_crypto_provider();
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
        assert!(build_http_client().is_ok());
    }
}
