//! Shared Minecraft online-mode cryptography and Mojang session verification:
//! - RSA-1024 keypair generation and PKCS#1 v1.5 decryption ([`ServerKeypair`])
//! - AES-128/CFB8 stream encryption & decryption ([`StreamCipher`], [`encrypt_cfb8`], [`decrypt_cfb8`])
//! - Two's-complement SHA-1 server hash ([`minecraft_server_hash`])
//! - Mojang `hasJoined` HTTPS verification ([`verify_has_joined`]) with bounded response sizes
//! - Offline-mode v3 UUID derivation ([`offline_uuid`])

use std::sync::Arc;
use std::time::Duration;

use aes::cipher::{
    BlockCipherEncBackend, BlockCipherEncClosure, BlockCipherEncrypt, BlockSizeUser, KeyInit,
    ParBlocks, consts::U16, typenum::Unsigned,
};
use anyhow::{Context, Result, anyhow, bail};
use hmac::{Hmac, Mac};
use mc_protocol::item::ProfileProperty;
use rsa::pkcs8::EncodePublicKey;
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use thiserror::Error;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

/// Official Mojang session server `hasJoined` endpoint.
pub const DEFAULT_MOJANG_SESSION_URL: &str =
    "https://sessionserver.mojang.com/session/minecraft/hasJoined";

/// Maximum HTTP response body size accepted from a session server (64 KiB).
/// A real Mojang `hasJoined` payload with signed `textures` is ~1–2 KiB.
const MAX_HAS_JOINED_RESPONSE_BYTES: usize = 64 * 1024;

/// Maximum profile properties accepted from a session server (matches protocol limit).
const MAX_PROFILE_PROPERTIES: usize = 16;

/// Serializable state of one half (encryptor or decryptor) of a live
/// AES-128/CFB8 stream cipher, used to hand off live encrypted connections
/// across a zero-drop hot restart without re-handshaking.
///
/// Works for both legacy single-key sessions (key = initial IV) and 26.4+
/// X25519 split-key / split-IV sessions (`SessionKeys264`).
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cfb8HalfState {
    pub key: [u8; 16],
    pub iv: [u8; 16],
}

impl std::fmt::Debug for Cfb8HalfState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cfb8HalfState")
            .field("key", &"<redacted>")
            .field("iv", &"<redacted>")
            .finish()
    }
}

/// AES-128/CFB8 encryptor used for serverbound (client) or clientbound (server) Minecraft streams.
///
/// Built directly on `aes 0.9` (`Aes128Enc`) using `encrypt_with_backend` so CPU feature
/// dispatch and target-feature entry happen once per buffer rather than once per byte.
#[derive(Clone)]
pub struct Aes128Cfb8Enc {
    cipher: aes::Aes128Enc,
    key: [u8; 16],
    iv: [u8; 16],
}

struct Cfb8EncInPlace<'a> {
    iv: &'a mut [u8; 16],
    data: &'a mut [u8],
}

impl BlockSizeUser for Cfb8EncInPlace<'_> {
    type BlockSize = U16;
}

impl BlockCipherEncClosure for Cfb8EncInPlace<'_> {
    #[inline(always)]
    fn call<B: BlockCipherEncBackend<BlockSize = U16>>(self, backend: &B) {
        let mut iv = *self.iv;
        for b in self.data.iter_mut() {
            let mut block = aes::Block::from(iv);
            backend.encrypt_block_inplace(&mut block);
            let ct = *b ^ block[0];
            *b = ct;
            iv.copy_within(1.., 0);
            iv[15] = ct;
        }
        *self.iv = iv;
    }
}

struct Cfb8EncB2b<'a> {
    iv: &'a mut [u8; 16],
    src: &'a [u8],
    dst: &'a mut [u8],
}

impl BlockSizeUser for Cfb8EncB2b<'_> {
    type BlockSize = U16;
}

impl BlockCipherEncClosure for Cfb8EncB2b<'_> {
    #[inline(always)]
    fn call<B: BlockCipherEncBackend<BlockSize = U16>>(self, backend: &B) {
        let mut iv = *self.iv;
        for (&s, d) in self.src.iter().zip(self.dst.iter_mut()) {
            let mut block = aes::Block::from(iv);
            backend.encrypt_block_inplace(&mut block);
            let ct = s ^ block[0];
            *d = ct;
            iv.copy_within(1.., 0);
            iv[15] = ct;
        }
        *self.iv = iv;
    }
}

impl Aes128Cfb8Enc {
    #[inline]
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self::new_with_iv(shared_secret, shared_secret)
    }

    #[inline]
    pub fn new_with_iv(key: &[u8; 16], iv: &[u8; 16]) -> Self {
        Self {
            cipher: aes::Aes128Enc::new(key.into()),
            key: *key,
            iv: *iv,
        }
    }

    /// Snapshot the live key and 16-byte CFB8 feedback register for process handoff.
    #[inline]
    pub fn snapshot_state(&self) -> Cfb8HalfState {
        Cfb8HalfState {
            key: self.key,
            iv: self.iv,
        }
    }

    /// Reconstruct an encryptor at the exact stream position captured by [`Self::snapshot_state`].
    #[inline]
    pub fn from_state(state: Cfb8HalfState) -> Self {
        Self::new_with_iv(&state.key, &state.iv)
    }

    #[inline]
    pub fn encrypt_in_place(&mut self, data: &mut [u8]) {
        if data.is_empty() {
            return;
        }
        self.cipher.encrypt_with_backend(Cfb8EncInPlace {
            iv: &mut self.iv,
            data,
        });
    }

    #[inline]
    pub fn encrypt_b2b(&mut self, src: &[u8], dst: &mut [u8]) {
        assert_eq!(
            src.len(),
            dst.len(),
            "encrypt_cfb8_b2b requires equal-length slices"
        );
        if src.is_empty() {
            return;
        }
        self.cipher.encrypt_with_backend(Cfb8EncB2b {
            iv: &mut self.iv,
            src,
            dst,
        });
    }
}

/// Full-backend-width parallel AES-128/CFB8 decryptor for Minecraft streams.
///
/// CFB8 decryption is data-independent across every byte of an inbound ciphertext
/// buffer: the 16-byte AES input block for byte `i` is the sliding window
/// `(iv || ct)[i..i + 16]`. Running inside `Aes128Enc::encrypt_with_backend`
/// dispatches once per buffer and batches at each backend's native `ParBlocksSize`
/// (64-wide VAES-512, 30-wide VAES-256, 8-wide AES-NI / ARMv8 AES) — including
/// padded SIMD tails for typical 20–63 byte Minecraft C2S packets — while
/// remaining bit-identical to NIST SP 800-38A.
#[derive(Clone)]
pub struct Aes128Cfb8Dec {
    cipher: aes::Aes128Enc,
    key: [u8; 16],
    iv: [u8; 16],
}

struct Cfb8DecInPlace<'a> {
    iv: &'a mut [u8; 16],
    data: &'a mut [u8],
}

impl BlockSizeUser for Cfb8DecInPlace<'_> {
    type BlockSize = U16;
}

impl BlockCipherEncClosure for Cfb8DecInPlace<'_> {
    #[inline(always)]
    fn call<B: BlockCipherEncBackend<BlockSize = U16>>(self, backend: &B) {
        let len = self.data.len();
        let par = B::ParBlocksSize::USIZE;
        let mut iv = *self.iv;
        let mut pos = 0usize;
        let mut head = [0u8; 32];
        let mut blocks = ParBlocks::<B>::default();

        while pos + par <= len {
            let n_head = par.min(16);
            head[..16].copy_from_slice(&iv);
            head[16..16 + n_head].copy_from_slice(&self.data[pos..pos + n_head]);
            let mut next_iv = [0u8; 16];
            if par >= 16 {
                next_iv.copy_from_slice(&self.data[pos + par - 16..pos + par]);
            } else {
                next_iv.copy_from_slice(&head[par..par + 16]);
            }
            for k in 0..n_head {
                blocks[k].copy_from_slice(&head[k..k + 16]);
            }
            for k in 16..par {
                blocks[k].copy_from_slice(&self.data[pos + k - 16..pos + k]);
            }
            backend.encrypt_par_blocks_inplace(&mut blocks);
            for k in 0..par {
                self.data[pos + k] ^= blocks[k][0];
            }
            iv = next_iv;
            pos += par;
        }

        let rem = len - pos;
        if rem > 0 {
            let n_head = rem.min(16);
            head[..16].copy_from_slice(&iv);
            head[16..16 + n_head].copy_from_slice(&self.data[pos..pos + n_head]);
            let mut next_iv = [0u8; 16];
            if rem >= 16 {
                next_iv.copy_from_slice(&self.data[pos + rem - 16..pos + rem]);
            } else {
                next_iv.copy_from_slice(&head[rem..rem + 16]);
            }
            for k in 0..n_head {
                blocks[k].copy_from_slice(&head[k..k + 16]);
            }
            for k in 16..rem {
                blocks[k].copy_from_slice(&self.data[pos + k - 16..pos + k]);
            }
            // Padded SIMD tail: for >=4 bytes on SIMD backends (par >= 8), one
            // parallel VAES/AES-NI batch beats serial 1-wide tail encryption.
            if rem >= 4 && par >= 8 {
                backend.encrypt_par_blocks_inplace(&mut blocks);
            } else {
                backend.encrypt_tail_blocks_inplace(&mut blocks[..rem]);
            }
            for k in 0..rem {
                self.data[pos + k] ^= blocks[k][0];
            }
            iv = next_iv;
        }

        *self.iv = iv;
    }
}

impl Aes128Cfb8Dec {
    #[inline]
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self::new_with_iv(shared_secret, shared_secret)
    }

    #[inline]
    pub fn new_with_iv(key: &[u8; 16], iv: &[u8; 16]) -> Self {
        Self {
            cipher: aes::Aes128Enc::new(key.into()),
            key: *key,
            iv: *iv,
        }
    }

    /// Snapshot the live key and 16-byte CFB8 feedback register for process handoff.
    #[inline]
    pub fn snapshot_state(&self) -> Cfb8HalfState {
        Cfb8HalfState {
            key: self.key,
            iv: self.iv,
        }
    }

    /// Reconstruct a decryptor at the exact stream position captured by [`Self::snapshot_state`].
    #[inline]
    pub fn from_state(state: Cfb8HalfState) -> Self {
        Self::new_with_iv(&state.key, &state.iv)
    }

    #[inline]
    pub fn decrypt_in_place(&mut self, data: &mut [u8]) {
        if data.is_empty() {
            return;
        }
        self.cipher.encrypt_with_backend(Cfb8DecInPlace {
            iv: &mut self.iv,
            data,
        });
    }
}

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
    Aes128Cfb8Enc::new(shared_secret)
}

/// Construct a Minecraft AES-128/CFB8 encryptor with separate key and IV (26.4+).
#[inline]
pub fn new_encryptor_with_iv(key: &[u8; 16], iv: &[u8; 16]) -> Aes128Cfb8Enc {
    Aes128Cfb8Enc::new_with_iv(key, iv)
}

/// Construct a Minecraft AES-128/CFB8 decryptor (key = IV = 16-byte shared secret).
#[inline]
pub fn new_decryptor(shared_secret: &[u8; 16]) -> Aes128Cfb8Dec {
    Aes128Cfb8Dec::new(shared_secret)
}

/// Construct a Minecraft AES-128/CFB8 decryptor with separate key and IV (26.4+).
#[inline]
pub fn new_decryptor_with_iv(key: &[u8; 16], iv: &[u8; 16]) -> Aes128Cfb8Dec {
    Aes128Cfb8Dec::new_with_iv(key, iv)
}

/// Encrypt `data` in-place with AES-128/CFB8, advancing the cipher state.
#[inline]
pub fn encrypt_cfb8(enc: &mut Aes128Cfb8Enc, data: &mut [u8]) {
    enc.encrypt_in_place(data);
}

/// Encrypt `src` directly into `dst` (must have the same length) with AES-128/CFB8,
/// advancing the cipher state without an intermediate copy pass.
#[inline]
pub fn encrypt_cfb8_b2b(enc: &mut Aes128Cfb8Enc, src: &[u8], dst: &mut [u8]) {
    enc.encrypt_b2b(src, dst);
}

/// Decrypt `data` in-place with AES-128/CFB8, advancing the cipher state.
#[inline]
pub fn decrypt_cfb8(dec: &mut Aes128Cfb8Dec, data: &mut [u8]) {
    dec.decrypt_in_place(data);
}

/// Stateful AES-128/CFB8 cipher pair for one encrypted Minecraft connection.
pub struct StreamCipher {
    enc: Aes128Cfb8Enc,
    dec: Aes128Cfb8Dec,
}

impl StreamCipher {
    pub fn new(shared_secret: &[u8; 16]) -> Self {
        Self::new_split(shared_secret, shared_secret, shared_secret, shared_secret)
    }

    /// 26.4+ split-key / split-IV AES-128/CFB8 stream cipher pair
    /// (`stream_a_to_b` + `s2c` IV for outbound; `stream_b_to_a` + `c2s` IV for inbound).
    pub fn new_split(
        enc_key: &[u8; 16],
        enc_iv: &[u8; 16],
        dec_key: &[u8; 16],
        dec_iv: &[u8; 16],
    ) -> Self {
        Self {
            enc: new_encryptor_with_iv(enc_key, enc_iv),
            dec: new_decryptor_with_iv(dec_key, dec_iv),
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

// ===========================================================================
// Minecraft 26.4+ Login Cryptography: X25519 + HKDF-SHA256 + Dual-Key AES-CFB8
// ===========================================================================

/// Fixed 12-byte X.509 SubjectPublicKeyInfo prefix for RFC 8410 X25519 public keys
/// (`30 2a 30 05 06 03 2b 65 6e 03 21 00`), followed by the 32-byte raw u-coordinate.
pub const X25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x03, 0x21, 0x00,
];

/// Fixed 24-byte HKDF salt suffix for 26.4 session key exchange (three big-endian `i64`s).
const SESSION_HKDF_FIXED_SALT: [u8; 24] = {
    let a = 3_195_254_534_265_565_831i64.to_be_bytes();
    let b = 8_302_438_179_253_405_948i64.to_be_bytes();
    let c = 6_794_457_759_077_931_664i64.to_be_bytes();
    [
        a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7],
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7],
    ]
};

/// RFC 7748 X25519 basepoint (`u = 9`).
const X25519_BASEPOINT: [u8; 32] = {
    let mut b = [0u8; 32];
    b[0] = 9;
    b
};

/// Pure-Rust RFC 7748 X25519 scalar multiplication over `GF(2^255 - 19)`
/// using 16 signed 16-bit limbs (RFC 7748 Montgomery ladder).
pub fn x25519(scalar: &[u8; 32], u_coord: &[u8; 32]) -> [u8; 32] {
    type Fe = [i64; 16];

    #[inline]
    fn carry25519(o: &mut Fe) {
        for i in 0..16 {
            o[i] += 1 << 16;
            let c = o[i] >> 16;
            if i < 15 {
                o[i + 1] += c - 1;
            } else {
                o[0] += 38 * (c - 1);
            }
            o[i] -= c << 16;
        }
    }

    #[inline]
    fn cswap(p: &mut Fe, q: &mut Fe, b: i64) {
        let mask = !(b - 1);
        for i in 0..16 {
            let t = mask & (p[i] ^ q[i]);
            p[i] ^= t;
            q[i] ^= t;
        }
    }

    #[inline]
    fn unpack25519(n: &[u8; 32]) -> Fe {
        let mut o = [0i64; 16];
        for i in 0..16 {
            o[i] = (n[2 * i] as i64) + ((n[2 * i + 1] as i64) << 8);
        }
        o[15] &= 0x7fff;
        o
    }

    fn pack25519(n: &Fe) -> [u8; 32] {
        let mut t = *n;
        carry25519(&mut t);
        carry25519(&mut t);
        carry25519(&mut t);
        let mut m = [0i64; 16];
        for _ in 0..2 {
            m[0] = t[0] - 0xffed;
            for i in 1..15 {
                m[i] = t[i] - 0xffff - ((m[i - 1] >> 16) & 1);
                m[i - 1] &= 0xffff;
            }
            m[15] = t[15] - 0x7fff - ((m[14] >> 16) & 1);
            let b = (m[15] >> 16) & 1;
            m[14] &= 0xffff;
            cswap(&mut t, &mut m, 1 - b);
        }
        let mut o = [0u8; 32];
        for i in 0..16 {
            o[2 * i] = (t[i] & 0xff) as u8;
            o[2 * i + 1] = ((t[i] >> 8) & 0xff) as u8;
        }
        o
    }

    #[inline]
    fn add(a: &Fe, b: &Fe) -> Fe {
        let mut o = [0i64; 16];
        for i in 0..16 {
            o[i] = a[i] + b[i];
        }
        o
    }

    #[inline]
    fn sub(a: &Fe, b: &Fe) -> Fe {
        let mut o = [0i64; 16];
        for i in 0..16 {
            o[i] = a[i] - b[i];
        }
        o
    }

    fn mul(a: &Fe, b: &Fe) -> Fe {
        let mut t = [0i64; 31];
        for i in 0..16 {
            for j in 0..16 {
                t[i + j] += a[i] * b[j];
            }
        }
        for i in 0..15 {
            t[i] += 38 * t[i + 16];
        }
        let mut o = [0i64; 16];
        o.copy_from_slice(&t[..16]);
        carry25519(&mut o);
        carry25519(&mut o);
        o
    }

    #[inline]
    fn sq(a: &Fe) -> Fe {
        mul(a, a)
    }

    fn inv25519(i: &Fe) -> Fe {
        let mut c = *i;
        for a in (0..=253).rev() {
            c = sq(&c);
            if a != 2 && a != 4 {
                c = mul(&c, i);
            }
        }
        c
    }

    let mut z = *scalar;
    z[0] &= 248;
    z[31] &= 127;
    z[31] |= 64;

    let x = unpack25519(u_coord);
    let mut a: Fe = [0; 16];
    let mut b: Fe = x;
    let mut c: Fe = [0; 16];
    let mut d: Fe = [0; 16];
    a[0] = 1;
    d[0] = 1;

    let mut a24: Fe = [0; 16];
    a24[0] = 0xdb41;
    a24[1] = 1;

    for i in (0..=254).rev() {
        let r = ((z[i >> 3] >> (i & 7)) & 1) as i64;
        cswap(&mut a, &mut b, r);
        cswap(&mut c, &mut d, r);
        let e = add(&a, &c);
        let aa = sub(&a, &c);
        let cc = add(&b, &d);
        let bb = sub(&b, &d);
        let dd = sq(&e);
        let ff = sq(&aa);
        let a_new = mul(&cc, &aa);
        let c_new = mul(&bb, &e);
        let e2 = add(&a_new, &c_new);
        let a2 = sub(&a_new, &c_new);
        let b2 = sq(&a2);
        let c2 = sub(&dd, &ff);
        let a3 = mul(&c2, &a24);
        let a4 = add(&a3, &dd);
        let c3 = mul(&c2, &a4);
        let a5 = mul(&dd, &ff);
        let d2 = mul(&b2, &x);
        let b3 = sq(&e2);
        a = a5;
        b = b3;
        c = c3;
        d = d2;
        cswap(&mut a, &mut b, r);
        cswap(&mut c, &mut d, r);
    }

    let inv_c = inv25519(&c);
    let res = mul(&a, &inv_c);
    pack25519(&res)
}

/// Ephemeral X25519 keypair for Minecraft 26.4+ login key exchange.
#[derive(Clone)]
pub struct X25519Keypair {
    secret: [u8; 32],
    public_raw: [u8; 32],
    public_spki: [u8; 44],
}

impl X25519Keypair {
    pub fn generate() -> Self {
        use rand::RngCore;
        let mut secret = [0u8; 32];
        rand::rng().fill_bytes(&mut secret);
        Self::from_secret(secret)
    }

    pub fn from_secret(secret: [u8; 32]) -> Self {
        let public_raw = x25519(&secret, &X25519_BASEPOINT);
        let mut public_spki = [0u8; 44];
        public_spki[..12].copy_from_slice(&X25519_SPKI_PREFIX);
        public_spki[12..].copy_from_slice(&public_raw);
        Self {
            secret,
            public_raw,
            public_spki,
        }
    }

    pub fn public_key_spki(&self) -> &[u8; 44] {
        &self.public_spki
    }

    pub fn public_key_raw(&self) -> &[u8; 32] {
        &self.public_raw
    }

    /// Compute the 32-byte X25519 shared secret against a peer's 44-byte SPKI DER public key.
    pub fn agree_spki(&self, peer_spki: &[u8]) -> Result<[u8; 32]> {
        if peer_spki.len() != 44 || peer_spki[..12] != X25519_SPKI_PREFIX {
            bail!("invalid X25519 SPKI public key (len={})", peer_spki.len());
        }
        let peer_raw: [u8; 32] = peer_spki[12..44].try_into().unwrap();
        let shared = x25519(&self.secret, &peer_raw);
        if shared.iter().all(|&b| b == 0) {
            bail!("X25519 shared secret is all-zero (low-order peer key)");
        }
        Ok(shared)
    }
}

/// HKDF-SHA256 Extract (`PRK = HMAC-SHA256(salt, ikm)`).
fn hkdf_extract_sha256(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(salt).expect("HMAC accepts any key size");
    mac.update(ikm);
    mac.finalize().into_bytes().into()
}

/// HKDF-SHA256 Expand (up to 32 bytes — 1 block).
fn hkdf_expand_sha256(prk: &[u8; 32], info: &[u8], out: &mut [u8]) {
    debug_assert!(out.len() <= 32);
    let mut mac = <HmacSha256 as Mac>::new_from_slice(prk).expect("HMAC accepts 32-byte PRK");
    mac.update(info);
    mac.update(&[1u8]);
    let t1 = mac.finalize().into_bytes();
    out.copy_from_slice(&t1[..out.len()]);
}

/// Derived 26.4+ session keys (`SessionKeys` for X25519 + HKDF-SHA256 login).
#[derive(Debug, Clone)]
pub struct SessionKeys264 {
    pub protocol_version: i32,
    pub salt: i64,
    pub auth_requested: bool,
    pub server_name: String,
    pub server_pub_spki: [u8; 44],
    pub client_name: String,
    pub client_pub_spki: [u8; 44],
    pub stream_a_to_b: [u8; 16],
    pub stream_b_to_a: [u8; 16],
    pub auth_signature: [u8; 32],
    pub integrity_signature: [u8; 32],
}

impl SessionKeys264 {
    /// Server-side (`Side.A`, name = `"server"`) session key derivation for Minecraft 26.4+.
    pub fn derive_server(
        server_kp: &X25519Keypair,
        client_pub_spki_slice: &[u8],
        client_username: &str,
        protocol_version: i32,
        salt: i64,
        auth_requested: bool,
    ) -> Result<Self> {
        let shared = server_kp.agree_spki(client_pub_spki_slice)?;
        let client_pub_spki: [u8; 44] = client_pub_spki_slice.try_into().unwrap();
        Self::derive_from_shared(
            &shared,
            *server_kp.public_key_spki(),
            client_pub_spki,
            client_username,
            protocol_version,
            salt,
            auth_requested,
        )
    }

    /// Client-side (`Side.B`) session key derivation matching [`Self::derive_server`].
    pub fn derive_client(
        client_kp: &X25519Keypair,
        server_pub_spki_slice: &[u8],
        client_username: &str,
        protocol_version: i32,
        salt: i64,
        auth_requested: bool,
    ) -> Result<Self> {
        let shared = client_kp.agree_spki(server_pub_spki_slice)?;
        let server_pub_spki: [u8; 44] = server_pub_spki_slice.try_into().unwrap();
        Self::derive_from_shared(
            &shared,
            server_pub_spki,
            *client_kp.public_key_spki(),
            client_username,
            protocol_version,
            salt,
            auth_requested,
        )
    }

    fn derive_from_shared(
        shared: &[u8; 32],
        server_pub_spki: [u8; 44],
        client_pub_spki: [u8; 44],
        client_username: &str,
        protocol_version: i32,
        salt: i64,
        auth_requested: bool,
    ) -> Result<Self> {
        let server_name = "server".to_string();

        let mut hkdf_salt = [0u8; 32];
        hkdf_salt[..8].copy_from_slice(&salt.to_be_bytes());
        hkdf_salt[8..32].copy_from_slice(&SESSION_HKDF_FIXED_SALT);
        let prk = hkdf_extract_sha256(&hkdf_salt, shared);

        let conn_params = format!("a={server_name};b={client_username};protocol={protocol_version}");
        let auth_params = format!("a={server_name};b={client_username}");

        let mut stream_a_to_b = [0u8; 16];
        let mut stream_b_to_a = [0u8; 16];
        let mut auth_signature = [0u8; 32];
        let mut integrity_signature = [0u8; 32];

        hkdf_expand_sha256(&prk, format!("a_to_b;{conn_params}").as_bytes(), &mut stream_a_to_b);
        hkdf_expand_sha256(&prk, format!("b_to_a;{conn_params}").as_bytes(), &mut stream_b_to_a);
        hkdf_expand_sha256(&prk, format!("authenticate;{auth_params}").as_bytes(), &mut auth_signature);
        hkdf_expand_sha256(&prk, format!("verify;{auth_params}").as_bytes(), &mut integrity_signature);

        Ok(Self {
            protocol_version,
            salt,
            auth_requested,
            server_name,
            server_pub_spki,
            client_name: client_username.to_string(),
            client_pub_spki,
            stream_a_to_b,
            stream_b_to_a,
            auth_signature,
            integrity_signature,
        })
    }

    /// 32-byte HmacSHA256 verified against `ServerboundKeyPacket.signature`.
    pub fn compute_integrity_digest(&self) -> [u8; 32] {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(&self.integrity_signature)
            .expect("HMAC accepts 32-byte key");
        mac.update(&self.protocol_version.to_be_bytes());
        mac.update(&[b'+']);
        mac.update(&self.salt.to_be_bytes());
        mac.update(&[b'+']);
        mac.update(&[if self.auth_requested { 1u8 } else { 2u8 }]);
        mac.update(&[b'+']);
        mac.update(self.server_name.as_bytes());
        mac.update(&[b'+']);
        mac.update(&self.server_pub_spki);
        mac.update(&[b'+']);
        mac.update(self.client_name.as_bytes());
        mac.update(&[b'+']);
        mac.update(&self.client_pub_spki);
        mac.finalize().into_bytes().into()
    }

    /// HmacSHA256 over `server_pub_spki || '+' || client_pub_spki`, truncated to 25 bytes,
    /// RFC 4648 Base32-hex encoded (40 uppercase chars, no padding) for Mojang `hasJoined`.
    pub fn compute_auth_digest(&self) -> String {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(&self.auth_signature)
            .expect("HMAC accepts 32-byte key");
        mac.update(&self.server_pub_spki);
        mac.update(&[b'+']);
        mac.update(&self.client_pub_spki);
        let full: [u8; 32] = mac.finalize().into_bytes().into();
        base32_hex_encode_25(&full[..25])
    }

    /// Generate the `(server_to_client_iv, client_to_server_iv)` pair matching
    /// Java's `Arrays.hashCode(integrityDigest)` seeded into `java.util.Random`.
    pub fn generate_iv_pair(&self, integrity_digest: &[u8]) -> ([u8; 16], [u8; 16]) {
        let mut hash: i32 = 1;
        for &b in integrity_digest {
            hash = hash.wrapping_mul(31).wrapping_add((b as i8) as i32);
        }
        let mut rng = JavaUtilRandom::new(hash as i64);
        let mut s2c = [0u8; 16];
        let mut c2s = [0u8; 16];
        rng.next_bytes(&mut s2c);
        rng.next_bytes(&mut c2s);
        (s2c, c2s)
    }

    /// Build the server-side split AES-128/CFB8 cipher pair for this session.
    pub fn build_server_cipher(&self, integrity_digest: &[u8]) -> StreamCipher {
        let (iv_s2c, iv_c2s) = self.generate_iv_pair(integrity_digest);
        StreamCipher::new_split(&self.stream_a_to_b, &iv_s2c, &self.stream_b_to_a, &iv_c2s)
    }

    /// Build the server-side `(outbound_enc, inbound_dec)` split AES-128/CFB8 pair.
    pub fn build_server_parts(&self, integrity_digest: &[u8]) -> (Aes128Cfb8Enc, Aes128Cfb8Dec) {
        let (iv_s2c, iv_c2s) = self.generate_iv_pair(integrity_digest);
        (
            new_encryptor_with_iv(&self.stream_a_to_b, &iv_s2c),
            new_decryptor_with_iv(&self.stream_b_to_a, &iv_c2s),
        )
    }

    /// Build the client-side `(outbound_enc, inbound_dec)` split AES-128/CFB8 pair.
    pub fn build_client_parts(&self, integrity_digest: &[u8]) -> (Aes128Cfb8Enc, Aes128Cfb8Dec) {
        let (iv_s2c, iv_c2s) = self.generate_iv_pair(integrity_digest);
        (
            new_encryptor_with_iv(&self.stream_b_to_a, &iv_c2s),
            new_decryptor_with_iv(&self.stream_a_to_b, &iv_s2c),
        )
    }
}

/// Exact `java.util.Random` LCG (`multiplier = 0x5DEECE66D`, `addend = 0xB`, 48-bit state).
struct JavaUtilRandom {
    seed: u64,
}

impl JavaUtilRandom {
    fn new(seed: i64) -> Self {
        Self {
            seed: ((seed as u64) ^ 0x5DEECE66D) & ((1u64 << 48) - 1),
        }
    }

    #[inline]
    fn next_u32(&mut self) -> u32 {
        self.seed = (self.seed.wrapping_mul(0x5DEECE66D).wrapping_add(0xB)) & ((1u64 << 48) - 1);
        (self.seed >> 16) as u32
    }

    /// Matches `java.util.Random.nextBytes(byte[])` (4 bytes per `nextInt()`, LSB first).
    fn next_bytes(&mut self, buf: &mut [u8]) {
        let mut i = 0;
        while i < buf.len() {
            let mut rnd = self.next_u32();
            let n = (buf.len() - i).min(4);
            for _ in 0..n {
                buf[i] = (rnd & 0xff) as u8;
                rnd >>= 8;
                i += 1;
            }
        }
    }
}

/// RFC 4648 Extended Hex Base32 (`0-9A-V`), exact 25 bytes (200 bits) -> 40 chars, no padding.
fn base32_hex_encode_25(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHIJKLMNOPQRSTUV";
    debug_assert_eq!(bytes.len(), 25);
    let mut out = String::with_capacity(40);
    for chunk in bytes.chunks_exact(5) {
        let v: u64 = ((chunk[0] as u64) << 32)
            | ((chunk[1] as u64) << 24)
            | ((chunk[2] as u64) << 16)
            | ((chunk[3] as u64) << 8)
            | (chunk[4] as u64);
        for shift in (0..8).rev() {
            out.push(ALPHABET[((v >> (shift * 5)) & 0x1f) as usize] as char);
        }
    }
    out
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
    fn batched_cfb8_matches_reference_cfb8_across_lengths_and_splits() {
        use aes::cipher::{BlockModeEncrypt, KeyIvInit};

        // Deterministic PRNG so the test is reproducible and covers many keys & payloads.
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next_u8 = || -> u8 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        };

        let lengths = [
            0usize, 1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 29, 30, 31, 32, 33, 36, 63, 64, 65, 128, 255,
            1031, 4097,
        ];
        for &len in &lengths {
            let mut key = [0u8; 16];
            for b in &mut key {
                *b = next_u8();
            }
            let plaintext: Vec<u8> = (0..len).map(|_| next_u8()).collect();

            // Reference encrypt via cfb8 0.9
            let mut ref_ct = plaintext.clone();
            let mut ref_enc = cfb8::Encryptor::<aes::Aes128>::new(&key.into(), &key.into());
            for b in &mut ref_ct {
                ref_enc.encrypt_block(std::array::from_mut(b).into());
            }

            // Our encrypt_in_place and encrypt_b2b must match reference byte-for-byte
            let mut our_ct = plaintext.clone();
            let mut our_enc = new_encryptor(&key);
            encrypt_cfb8(&mut our_enc, &mut our_ct);
            assert_eq!(our_ct, ref_ct, "encrypt mismatch at len={len}");

            let mut our_b2b = vec![0u8; len];
            let mut our_enc_b2b = new_encryptor(&key);
            encrypt_cfb8_b2b(&mut our_enc_b2b, &plaintext, &mut our_b2b);
            assert_eq!(our_b2b, ref_ct, "encrypt_b2b mismatch at len={len}");

            // Single-shot batched decrypt must recover plaintext
            let mut dec_one_shot = ref_ct.clone();
            let mut our_dec = new_decryptor(&key);
            decrypt_cfb8(&mut our_dec, &mut dec_one_shot);
            assert_eq!(dec_one_shot, plaintext, "one-shot decrypt mismatch at len={len}");

            // Multi-chunk streamed decrypt across awkward split sizes must also match
            let mut streamed = ref_ct.clone();
            let mut stream_dec = new_decryptor(&key);
            let splits = [1usize, 3, 15, 16, 17, 2, 31, 5, 64, 19];
            let mut off = 0;
            let mut si = 0;
            while off < streamed.len() {
                let take = splits[si % splits.len()].min(streamed.len() - off);
                decrypt_cfb8(&mut stream_dec, &mut streamed[off..off + take]);
                off += take;
                si += 1;
            }
            assert_eq!(streamed, plaintext, "streamed decrypt mismatch at len={len}");
        }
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

    #[test]
    fn session_key_exchange_26_4_matches_reference_vector() {
        fn unhex(s: &str) -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        }

        let s_priv_pkcs8 = unhex("302e020100300506032b656e04220420e391372a15a1f735fdbc05306960668e8db673e38266803afa33b909cb5e8155");
        let s_pub_spki = unhex("302a300506032b656e032100467f3863fcbe4f0b803cc7ba5f41e06b11059a8c7ff0fbdfc20f6d73de8ce670");
        let c_pub_spki = unhex("302a300506032b656e0321008273b41684dccbd77bf5dc7d1939e4cfbfe2eea150d1767511475ce7db13b344");

        let s_secret: [u8; 32] = s_priv_pkcs8[16..48].try_into().unwrap();
        let server_kp = X25519Keypair::from_secret(s_secret);
        assert_eq!(server_kp.public_key_spki().as_slice(), s_pub_spki.as_slice());

        let sk = SessionKeys264::derive_server(
            &server_kp,
            &c_pub_spki,
            "Notch",
            1073742176,
            0x0123456789abcdef_i64,
            true,
        )
        .expect("derive_server");

        assert_eq!(sk.stream_a_to_b.as_slice(), unhex("11101bccf778e4481df95ede55ff214a").as_slice());
        assert_eq!(sk.stream_b_to_a.as_slice(), unhex("e0b895805d8ed60b1a79f92223b5ce3b").as_slice());
        assert_eq!(sk.auth_signature.as_slice(), unhex("db4fe0107cf62941fb14659b4349268d49a419b0d54b27cf017883b67e18e011").as_slice());
        assert_eq!(sk.integrity_signature.as_slice(), unhex("a177d5ea16b872f4417a64942215a42a64353d8d579f42ee8fa9e1b51a0b4b8f").as_slice());

        let integ = sk.compute_integrity_digest();
        assert_eq!(integ.as_slice(), unhex("620d403fa3d3af2bae6ba62ddaa6326a0c02542872035c3dbdcea6b5000596ca").as_slice());
        assert_eq!(sk.compute_auth_digest(), "D3QQP1A0V37OUL4A5E61K0O7NHHDL78DFGQL0HHM");

        let (iv_s2c, iv_c2s) = sk.generate_iv_pair(&integ);
        assert_eq!(iv_s2c.as_slice(), unhex("8a469a7e63a34e8a5c851eb4ff853319").as_slice());
        assert_eq!(iv_c2s.as_slice(), unhex("ff0376e51e985f1fd661153b3121f1a1").as_slice());

        // Split-key / split-IV roundtrip between server and client using batched CFB8.
        let (mut srv_enc, mut srv_dec) = sk.build_server_parts(&integ);
        let (mut cli_enc, mut cli_dec) = sk.build_client_parts(&integ);
        let msg_s2c = b"server-to-client 26.4 split stream encryption payload";
        let mut buf_s2c = msg_s2c.to_vec();
        encrypt_cfb8(&mut srv_enc, &mut buf_s2c);
        assert_ne!(buf_s2c, msg_s2c);
        decrypt_cfb8(&mut cli_dec, &mut buf_s2c);
        assert_eq!(buf_s2c, msg_s2c);

        let msg_c2s = b"client-to-server 26.4 split stream encryption payload";
        let mut buf_c2s = msg_c2s.to_vec();
        encrypt_cfb8(&mut cli_enc, &mut buf_c2s);
        assert_ne!(buf_c2s, msg_c2s);
        decrypt_cfb8(&mut srv_dec, &mut buf_c2s);
        assert_eq!(buf_c2s, msg_c2s);
    }

    #[test]
    fn cfb8_snapshot_and_restore_preserves_mid_stream_continuity() {
        let key_s2c: [u8; 16] = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x01];
        let iv_s2c: [u8; 16] = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10];
        let key_c2s: [u8; 16] = [0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32, 0x10, 0x13, 0x37, 0xc0, 0xde, 0xde, 0xad, 0xbe, 0xef];
        let iv_c2s: [u8; 16] = [0xa0, 0xb1, 0xc2, 0xd3, 0xe4, 0xf5, 0x06, 0x17, 0x28, 0x39, 0x4a, 0x5b, 0x6c, 0x7d, 0x8e, 0x9f];

        // Reference uninterrupted ciphers vs. ciphers snapshotted mid-stream at non-block-aligned offsets.
        let mut ref_enc = new_encryptor_with_iv(&key_s2c, &iv_s2c);
        let mut ref_dec = new_decryptor_with_iv(&key_c2s, &iv_c2s);

        let mut split_enc = new_encryptor_with_iv(&key_s2c, &iv_s2c);
        let mut split_dec = new_decryptor_with_iv(&key_c2s, &iv_c2s);

        let payload: Vec<u8> = (0..4096usize).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
        let mut ref_out = payload.clone();
        ref_enc.encrypt_in_place(&mut ref_out);

        // Encrypt across odd chunk boundaries with multiple hot-restart snapshot/restore cycles.
        let cuts = [0usize, 1, 17, 33, 512, 1337, 2999, 4096];
        let mut split_out = Vec::with_capacity(payload.len());
        for w in cuts.windows(2) {
            let mut chunk = payload[w[0]..w[1]].to_vec();
            split_enc.encrypt_in_place(&mut chunk);
            split_out.extend_from_slice(&chunk);
            let json = serde_json::to_vec(&split_enc.snapshot_state()).unwrap();
            let restored: Cfb8HalfState = serde_json::from_slice(&json).unwrap();
            assert!(!format!("{restored:?}").contains("0x11"));
            split_enc = Aes128Cfb8Enc::from_state(restored);
        }
        assert_eq!(split_out, ref_out);

        // Same test on the batched 16-byte parallel decryptor across odd chunk boundaries.
        let mut cli_enc = new_encryptor_with_iv(&key_c2s, &iv_c2s);
        let mut ct = payload.clone();
        cli_enc.encrypt_in_place(&mut ct);

        let mut ref_plain = ct.clone();
        ref_dec.decrypt_in_place(&mut ref_plain);
        assert_eq!(ref_plain, payload);

        let mut split_plain = Vec::with_capacity(ct.len());
        for w in cuts.windows(2) {
            let mut chunk = ct[w[0]..w[1]].to_vec();
            split_dec.decrypt_in_place(&mut chunk);
            split_plain.extend_from_slice(&chunk);
            let restored = split_dec.snapshot_state();
            split_dec = Aes128Cfb8Dec::from_state(restored);
        }
        assert_eq!(split_plain, payload);
    }
}
