//! Online-mode cryptography: RSA-1024 keypair, Minecraft AES-128/CFB8 stream
//! encryption, two's-complement SHA-1 server hash, and Mojang `hasJoined` verification.
//!
//! Re-exported from [`beichen_online_auth`] so `beichenmc` and `beichenmc-proxy`
//! share one audited implementation.

pub use beichen_online_auth::{
    Aes128Cfb8Dec, Aes128Cfb8Enc, DEFAULT_MOJANG_SESSION_URL, HasJoinedError, ProxyKeypair,
    ServerKeypair, StreamCipher, VerifiedMojangProfile, build_http_client, constant_time_eq,
    decrypt_cfb8, encrypt_cfb8, encrypt_cfb8_b2b, minecraft_server_hash, new_decryptor,
    new_encryptor, offline_uuid, verify_has_joined,
};
