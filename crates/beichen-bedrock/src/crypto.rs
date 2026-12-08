//! Bedrock Edition wire encryption: P-384 ECDH key exchange, ES384 `ServerToClientHandshake`
//! JWT signing/verification, AES-256-CTR continuous stream encryption, and 8-byte SHA-256
//! per-batch integrity checksums.
//!
//! Wire flow (RakNet transport; bypassed on NetherNet where WebRTC DTLS encrypts the link):
//! 1. Server generates an ephemeral P-384 keypair and 16-byte random `salt`, signs a
//!    `ServerToClientHandshake` (`0x03`) JWT with header `{"alg":"ES384","x5u":"<server_spki_b64>"}`
//!    and payload `{"salt":"<salt_b64>"}`, and derives the 32-byte AES key via
//!    `SHA-256(salt || ECDH(server_sk, client_cpk))`.
//! 2. Client verifies the `ServerToClientHandshake` ES384 JWT, computes the same ECDH shared
//!    secret and AES key, sends `ClientToServerHandshake` (`0x04`), and enables encryption.
//! 3. All subsequent `0xFE` game batches (everything after the `0xFE` prefix byte) are encrypted
//!    with continuous AES-256-CTR (16-byte IV = `key[0..12] || [0x00, 0x00, 0x00, 0x02]`) with an
//!    8-byte trailing checksum `SHA-256(counter_le || payload || key)[0..8]`.

use anyhow::{anyhow, bail, Result};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use cipher::{KeyIvInit, StreamCipher};
use p384::ecdh::diffie_hellman;
use p384::ecdsa::signature::{Signer, Verifier};
use p384::ecdsa::{Signature, SigningKey, VerifyingKey};
use p384::pkcs8::{DecodePublicKey, EncodePublicKey};
use p384::{PublicKey, SecretKey};
use rand::RngCore;
use serde::Deserialize;
use sha2::{Digest, Sha256};

type Aes256Ctr = ctr::Ctr128BE<aes::Aes256>;

/// Generate a fresh random P-384 [`SecretKey`].
pub fn generate_p384_secret_key() -> SecretKey {
    loop {
        let mut bytes = [0u8; 48];
        rand::rng().fill_bytes(&mut bytes);
        bytes[0] &= 0x7f;
        bytes[47] |= 1;
        if let Ok(sk) = SecretKey::from_slice(&bytes) {
            return sk;
        }
    }
}

/// Encode a P-384 [`PublicKey`] as Standard Base64 SPKI DER (the format used in Bedrock `x5u` / `cpk`).
pub fn encode_spki_b64(pk: &PublicKey) -> Result<String> {
    let der = pk
        .to_public_key_der()
        .map_err(|e| anyhow!("failed to encode P-384 SPKI DER: {e}"))?;
    Ok(STANDARD.encode(der.as_bytes()))
}

/// Decode a Base64 (standard or URL-safe, padded or unpadded) P-384 SPKI DER public key.
pub fn decode_spki_public_key(b64: &str) -> Result<PublicKey> {
    let trimmed = b64.trim();
    let der = STANDARD
        .decode(trimmed)
        .or_else(|_| STANDARD_NO_PAD.decode(trimmed))
        .or_else(|_| URL_SAFE.decode(trimmed))
        .or_else(|_| URL_SAFE_NO_PAD.decode(trimmed))
        .map_err(|e| anyhow!("invalid base64 SPKI public key: {e}"))?;
    PublicKey::from_public_key_der(&der)
        .map_err(|e| anyhow!("invalid P-384 SPKI public key: {e}"))
}

/// Derive the 32-byte Bedrock AES-256 session key from a 16-byte salt and P-384 ECDH shared secret:
/// `SHA-256(salt || shared_secret_be_48bytes)`.
pub fn derive_bedrock_aes_key(
    local_secret: &SecretKey,
    peer_public: &PublicKey,
    salt: &[u8; 16],
) -> [u8; 32] {
    let shared = diffie_hellman(local_secret.to_nonzero_scalar(), peer_public.as_affine());
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(shared.raw_secret_bytes().as_slice());
    let digest = hasher.finalize();
    let mut key = [0u8; 32];
    key.copy_from_slice(&digest);
    key
}

/// Compute the initial 16-byte AES-256-CTR IV from the 32-byte AES key:
/// `key[0..12] || [0x00, 0x00, 0x00, 0x02]`.
pub fn bedrock_ctr_iv(key: &[u8; 32]) -> [u8; 16] {
    let mut iv = [0u8; 16];
    iv[..12].copy_from_slice(&key[..12]);
    iv[12] = 0x00;
    iv[13] = 0x00;
    iv[14] = 0x00;
    iv[15] = 0x02;
    iv
}

/// Compute the 8-byte Bedrock per-batch SHA-256 integrity checksum:
/// `SHA-256(u64_le(counter) || compressed_payload || key)[0..8]`.
pub fn compute_batch_checksum(counter: u64, payload: &[u8], key: &[u8; 32]) -> [u8; 8] {
    let mut hasher = Sha256::new();
    hasher.update(counter.to_le_bytes());
    hasher.update(payload);
    hasher.update(key);
    let digest = hasher.finalize();
    let mut out = [0u8; 8];
    out.copy_from_slice(&digest[..8]);
    out
}

/// Constant-time 8-byte comparison for batch checksum verification.
#[inline]
fn ct_eq_8(a: &[u8], b: &[u8; 8]) -> bool {
    if a.len() != 8 {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..8 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Continuous bidirectional Bedrock AES-256-CTR cipher with independent send/recv counters
/// and per-batch 8-byte SHA-256 checksums.
pub struct BedrockCipher {
    key: [u8; 32],
    send_cipher: Aes256Ctr,
    recv_cipher: Aes256Ctr,
    send_counter: u64,
    recv_counter: u64,
}

impl std::fmt::Debug for BedrockCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BedrockCipher")
            .field("send_counter", &self.send_counter)
            .field("recv_counter", &self.recv_counter)
            .finish_non_exhaustive()
    }
}

impl BedrockCipher {
    /// Construct a new bidirectional cipher pair from the derived 32-byte AES-256 key.
    pub fn new(key: [u8; 32]) -> Self {
        let iv = bedrock_ctr_iv(&key);
        let send_cipher = Aes256Ctr::new((&key).into(), (&iv).into());
        let recv_cipher = Aes256Ctr::new((&key).into(), (&iv).into());
        Self {
            key,
            send_cipher,
            recv_cipher,
            send_counter: 0,
            recv_counter: 0,
        }
    }

    /// Return the derived 32-byte AES key (useful for diagnostics/tests).
    pub fn key(&self) -> &[u8; 32] {
        &self.key
    }

    pub fn send_counter(&self) -> u64 {
        self.send_counter
    }

    pub fn recv_counter(&self) -> u64 {
        self.recv_counter
    }

    /// Encrypt a Bedrock batch payload (the bytes AFTER `0xFE`), appending the 8-byte
    /// SHA-256 checksum and advancing the send stream cipher and send counter.
    pub fn encrypt_payload(&mut self, compressed_payload: &[u8]) -> Vec<u8> {
        let checksum = compute_batch_checksum(self.send_counter, compressed_payload, &self.key);
        self.send_counter = self.send_counter.wrapping_add(1);

        let mut buf = Vec::with_capacity(compressed_payload.len() + 8);
        buf.extend_from_slice(compressed_payload);
        buf.extend_from_slice(&checksum);
        self.send_cipher.apply_keystream(&mut buf);
        buf
    }

    /// Decrypt a Bedrock batch payload (the bytes AFTER `0xFE`), verify the trailing 8-byte
    /// SHA-256 checksum, advance the recv counter, and return the plaintext compressed payload.
    pub fn decrypt_payload(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        if ciphertext.len() < 8 {
            bail!(
                "encrypted Bedrock batch too short ({} bytes, need >= 8 for checksum)",
                ciphertext.len()
            );
        }
        let mut buf = ciphertext.to_vec();
        self.recv_cipher.apply_keystream(&mut buf);

        let split = buf.len() - 8;
        let expected = compute_batch_checksum(self.recv_counter, &buf[..split], &self.key);
        if !ct_eq_8(&buf[split..], &expected) {
            bail!(
                "Bedrock encrypted batch checksum mismatch at counter {}",
                self.recv_counter
            );
        }
        self.recv_counter = self.recv_counter.wrapping_add(1);
        buf.truncate(split);
        Ok(buf)
    }
}

/// Output of [`server_initiate_handshake`]: the ES384 JWT to send in `ServerToClientHandshake`
/// (`0x03`) and the ready [`BedrockCipher`] to activate immediately after sending it.
#[derive(Debug)]
pub struct ServerHandshakeBundle {
    pub handshake_jwt: String,
    pub salt: [u8; 16],
    pub server_spki_b64: String,
    pub cipher: BedrockCipher,
}

/// Server-side helper: generate an ephemeral P-384 keypair and random 16-byte salt, sign the
/// `ServerToClientHandshake` (`0x03`) ES384 JWT, and derive the [`BedrockCipher`] using the
/// client's P-384 public key (`cpk` / `identityPublicKey`).
pub fn server_initiate_handshake(client_spki_b64: &str) -> Result<ServerHandshakeBundle> {
    let server_sk = generate_p384_secret_key();
    let mut salt = [0u8; 16];
    rand::rng().fill_bytes(&mut salt);
    server_initiate_handshake_with_params(client_spki_b64, &server_sk, salt)
}

/// Deterministic server-side handshake helper (for unit tests or custom key management).
pub fn server_initiate_handshake_with_params(
    client_spki_b64: &str,
    server_sk: &SecretKey,
    salt: [u8; 16],
) -> Result<ServerHandshakeBundle> {
    let client_pk = decode_spki_public_key(client_spki_b64)?;
    let server_pk = server_sk.public_key();
    let server_spki_b64 = encode_spki_b64(&server_pk)?;

    let header = serde_json::json!({
        "alg": "ES384",
        "x5u": server_spki_b64,
    });
    let payload = serde_json::json!({
        "salt": STANDARD.encode(salt),
    });

    let h_b64 = URL_SAFE_NO_PAD.encode(header.to_string().as_bytes());
    let p_b64 = URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes());
    let signing_input = format!("{h_b64}.{p_b64}");

    let signing_key = SigningKey::from(server_sk);
    let sig: Signature = signing_key.sign(signing_input.as_bytes());
    let s_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
    let handshake_jwt = format!("{signing_input}.{s_b64}");

    let aes_key = derive_bedrock_aes_key(server_sk, &client_pk, &salt);
    let cipher = BedrockCipher::new(aes_key);

    Ok(ServerHandshakeBundle {
        handshake_jwt,
        salt,
        server_spki_b64,
        cipher,
    })
}

#[derive(Debug, Deserialize)]
struct HandshakeJwtHeader {
    #[serde(default)]
    alg: String,
    #[serde(default)]
    x5u: String,
}

#[derive(Debug, Deserialize)]
struct HandshakeJwtPayload {
    #[serde(default)]
    salt: String,
}

/// Client-side helper: verify the `ServerToClientHandshake` (`0x03`) ES384 JWT, extract the
/// server's P-384 public key (`x5u`) and 16-byte `salt`, and derive the matching [`BedrockCipher`].
pub fn client_complete_handshake(
    client_sk: &SecretKey,
    server_handshake_jwt: &str,
) -> Result<BedrockCipher> {
    let mut parts = server_handshake_jwt.split('.');
    let h_b64 = parts
        .next()
        .ok_or_else(|| anyhow!("missing handshake JWT header"))?;
    let p_b64 = parts
        .next()
        .ok_or_else(|| anyhow!("missing handshake JWT payload"))?;
    let s_b64 = parts
        .next()
        .ok_or_else(|| anyhow!("missing handshake JWT signature"))?;
    if parts.next().is_some() {
        bail!("unexpected extra segment in handshake JWT");
    }

    let h_bytes = URL_SAFE_NO_PAD
        .decode(h_b64)
        .or_else(|_| URL_SAFE.decode(h_b64))
        .map_err(|e| anyhow!("invalid handshake JWT header base64url: {e}"))?;
    let header: HandshakeJwtHeader = serde_json::from_slice(&h_bytes)
        .map_err(|e| anyhow!("invalid handshake JWT header JSON: {e}"))?;
    if header.alg != "ES384" {
        bail!("handshake JWT must use ES384, got {:?}", header.alg);
    }
    if header.x5u.is_empty() {
        bail!("handshake JWT missing x5u server public key");
    }

    let server_pk = decode_spki_public_key(&header.x5u)?;
    let vk = VerifyingKey::from(&server_pk);
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(s_b64)
        .or_else(|_| URL_SAFE.decode(s_b64))
        .map_err(|e| anyhow!("invalid handshake JWT signature base64url: {e}"))?;
    let sig = Signature::from_slice(&sig_bytes)
        .or_else(|_| Signature::from_der(&sig_bytes))
        .map_err(|e| anyhow!("invalid ES384 signature in handshake JWT: {e}"))?;
    let signing_input = format!("{h_b64}.{p_b64}");
    vk.verify(signing_input.as_bytes(), &sig)
        .map_err(|_| anyhow!("ServerToClientHandshake ES384 signature verification failed"))?;

    let p_bytes = URL_SAFE_NO_PAD
        .decode(p_b64)
        .or_else(|_| URL_SAFE.decode(p_b64))
        .map_err(|e| anyhow!("invalid handshake JWT payload base64url: {e}"))?;
    let payload: HandshakeJwtPayload = serde_json::from_slice(&p_bytes)
        .map_err(|e| anyhow!("invalid handshake JWT payload JSON: {e}"))?;

    let salt_vec = STANDARD
        .decode(payload.salt.trim())
        .or_else(|_| STANDARD_NO_PAD.decode(payload.salt.trim()))
        .or_else(|_| URL_SAFE.decode(payload.salt.trim()))
        .or_else(|_| URL_SAFE_NO_PAD.decode(payload.salt.trim()))
        .map_err(|e| anyhow!("invalid base64 salt in handshake JWT: {e}"))?;
    if salt_vec.len() != 16 {
        bail!(
            "handshake JWT salt must be 16 bytes, got {}",
            salt_vec.len()
        );
    }
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&salt_vec);

    let aes_key = derive_bedrock_aes_key(client_sk, &server_pk, &salt);
    Ok(BedrockCipher::new(aes_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ecdh_handshake_and_aes_ctr_multi_batch_roundtrip() {
        let client_sk = generate_p384_secret_key();
        let client_spki_b64 = encode_spki_b64(&client_sk.public_key()).expect("encode client spki");

        let mut server = server_initiate_handshake(&client_spki_b64).expect("server handshake");
        let mut client =
            client_complete_handshake(&client_sk, &server.handshake_jwt).expect("client handshake");

        assert_eq!(server.cipher.key(), client.key());

        // Exchange multiple batches in both directions to verify continuous CTR keystream & counters
        for i in 0..5u32 {
            let s2c_plain = format!("server-batch-payload-{i}").into_bytes();
            let s2c_ct = server.cipher.encrypt_payload(&s2c_plain);
            assert_ne!(&s2c_ct[..s2c_plain.len()], s2c_plain.as_slice());
            let s2c_dec = client.decrypt_payload(&s2c_ct).expect("client decrypt");
            assert_eq!(s2c_dec, s2c_plain);

            let c2s_plain = format!("client-batch-payload-{i}").into_bytes();
            let c2s_ct = client.encrypt_payload(&c2s_plain);
            let c2s_dec = server
                .cipher
                .decrypt_payload(&c2s_ct)
                .expect("server decrypt");
            assert_eq!(c2s_dec, c2s_plain);
        }

        assert_eq!(server.cipher.send_counter(), 5);
        assert_eq!(client.recv_counter(), 5);
        assert_eq!(client.send_counter(), 5);
        assert_eq!(server.cipher.recv_counter(), 5);

        // Tampered ciphertext must fail checksum verification
        let mut bad_ct = server.cipher.encrypt_payload(b"tamper-me");
        bad_ct[0] ^= 0x01;
        assert!(client.decrypt_payload(&bad_ct).is_err());
    }

    #[test]
    fn rejects_tampered_handshake_jwt() {
        let client_sk = generate_p384_secret_key();
        let client_spki_b64 = encode_spki_b64(&client_sk.public_key()).unwrap();
        let server = server_initiate_handshake(&client_spki_b64).unwrap();
        let mut parts: Vec<&str> = server.handshake_jwt.split('.').collect();
        let bad_payload = URL_SAFE_NO_PAD.encode(br#"{"salt":"AAAAAAAAAAAAAAAAAAAAAA=="}"#);
        parts[1] = &bad_payload;
        let tampered = parts.join(".");
        assert!(client_complete_handshake(&client_sk, &tampered).is_err());
    }
}
