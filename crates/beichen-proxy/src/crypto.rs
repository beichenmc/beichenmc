//! Online-mode cryptography: RSA-1024 keypair, 26.4+ X25519 + HKDF-SHA256 session keys,
//! Minecraft AES-128/CFB8 stream encryption (single- and split-key), two's-complement SHA-1
//! server hash, and Mojang `hasJoined` verification.
//!
//! Re-exported from [`beichen_online_auth`] so `beichenmc` and `beichenmc-proxy`
//! share one audited implementation.

pub use beichen_online_auth::{
    Aes128Cfb8Dec, Aes128Cfb8Enc, DEFAULT_MOJANG_SESSION_URL, HasJoinedError, ProxyKeypair,
    ServerKeypair, SessionKeys264, StreamCipher, VerifiedMojangProfile, X25519_SPKI_PREFIX,
    X25519Keypair, build_http_client, constant_time_eq, constant_time_eq as ct_eq, decrypt_cfb8,
    encrypt_cfb8, encrypt_cfb8_b2b, minecraft_server_hash, new_decryptor, new_decryptor_with_iv,
    new_encryptor, new_encryptor_with_iv, offline_uuid, verify_has_joined, x25519,
};
