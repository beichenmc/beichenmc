//! Bedrock Login JWT chain parser and Floodgate / Xbox Live identity translation.
//!
//! Extracts the player's Xbox Live gamertag, XUID, device OS, language, and skin metadata
//! from the Bedrock `Login` (`0x01`) packet's `chain` + `clientData` JWT tokens, and produces
//! the Java Edition username (with configurable Floodgate prefix like `B_`, space replacement,
//! and 16-char cap) and Floodgate UUID (`00000000-0000-0000-0009-<16-hex-xuid>`).

use anyhow::{anyhow, bail, Result};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use p384::ecdsa::signature::Verifier;
use p384::ecdsa::{Signature, VerifyingKey};
use p384::pkcs8::DecodePublicKey;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::config::{BedrockAuthType, GeyserConfig};
use crate::proto::packets::LoginPacketData;

/// Official Mojang Bedrock Edition P-384 SPKI root public key (Base64 DER).
pub const MOJANG_BEDROCK_ROOT_KEY_B64: &str = "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAECRXueJeTDqNRRgJi/vlRufByu/2G0i2Ebt6YMar5QX/R0DIIyrJMcUpruK4QveTfJSTp3Shlq4Gk34cD/4GUWwkv0DVuzeuB+tXija7HBxii03NHDbPAD0AKnLr2wdAp";

/// Hard limit on chain length to prevent JWT chain-length CPU DoS.
const MAX_CHAIN_LEN: usize = 8;
/// Clock skew allowance in seconds for JWT `nbf`/`exp` validation.
const JWT_CLOCK_SKEW_SECS: i64 = 300;

/// Parsed Bedrock player identity ready to bridge onto Java Edition.
#[derive(Debug, Clone)]
pub struct BedrockIdentity {
    /// Original Xbox Live / Bedrock display name (e.g. `"Cool Player"`).
    pub bedrock_name: String,
    /// Java-safe bridged username (e.g. `"B_Cool_Player"`, max 16 ASCII chars).
    pub java_username: String,
    /// Java UUID (Floodgate XUID-derived `00000000-0000-0000-0009-...` or offline v3 UUID).
    pub java_uuid: Uuid,
    /// Xbox Live numeric XUID string (empty if offline / unauthenticated).
    pub xuid: String,
    /// Client device OS code (1=Android, 2=iOS, 7=Win10, 11=PS, 12=Switch, 13=Xbox).
    pub device_os: i32,
    /// Client locale (e.g. `"es_ES"`, `"en_US"`).
    pub language_code: String,
    /// Client Bedrock version string (e.g. `"26.10"`).
    pub game_version: String,
    /// Base64 skin pixel data if provided.
    pub skin_id: String,
}

#[derive(Debug, Deserialize)]
struct ChainWrapper {
    #[serde(default)]
    chain: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct JwtHeader {
    #[serde(default)]
    alg: String,
    #[serde(default)]
    x5u: String,
}

#[derive(Debug, Deserialize)]
struct ChainPayload {
    #[serde(rename = "extraData", default)]
    extra_data: Option<ExtraData>,
    #[serde(rename = "identityPublicKey", default)]
    identity_public_key: Option<String>,
    #[serde(default)]
    exp: Option<i64>,
    #[serde(default)]
    nbf: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct ExtraData {
    #[serde(rename = "displayName", default)]
    display_name: String,
    #[serde(default)]
    identity: String,
    #[serde(rename = "XUID", default)]
    xuid: String,
}

#[derive(Debug, Deserialize, Default)]
struct ClientDataPayload {
    #[serde(rename = "DeviceOS", default)]
    device_os: i32,
    #[serde(rename = "LanguageCode", default)]
    language_code: String,
    #[serde(rename = "GameVersion", default)]
    game_version: String,
    #[serde(rename = "SkinId", default)]
    skin_id: String,
    #[serde(rename = "ThirdPartyName", default)]
    third_party_name: String,
}

fn decode_b64url(seg: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(seg)
        .or_else(|_| URL_SAFE.decode(seg))
        .map_err(|e| anyhow!("invalid base64url segment: {e}"))
}

fn decode_spki_key(b64: &str) -> Result<VerifyingKey> {
    let der = STANDARD
        .decode(b64.trim())
        .or_else(|_| STANDARD_NO_PAD.decode(b64.trim()))
        .or_else(|_| URL_SAFE.decode(b64.trim()))
        .or_else(|_| URL_SAFE_NO_PAD.decode(b64.trim()))
        .map_err(|e| anyhow!("invalid base64 SPKI public key: {e}"))?;
    VerifyingKey::from_public_key_der(&der)
        .map_err(|e| anyhow!("invalid P-384 SPKI public key: {e}"))
}

fn split_jwt(jwt: &str) -> Result<(&str, &str, &str)> {
    let mut parts = jwt.split('.');
    let h = parts.next().ok_or_else(|| anyhow!("missing JWT header"))?;
    let p = parts.next().ok_or_else(|| anyhow!("missing JWT payload"))?;
    let s = parts.next().ok_or_else(|| anyhow!("missing JWT signature"))?;
    if parts.next().is_some() {
        bail!("unexpected extra JWT segment");
    }
    Ok((h, p, s))
}

fn decode_jwt_payload(jwt: &str) -> Result<Vec<u8>> {
    let (_h, payload_b64, _s) = split_jwt(jwt)?;
    decode_b64url(payload_b64)
}

/// Verify a single ES384 JWT against the P-384 SPKI key in `header.x5u` (or an explicit `expected_key`).
/// Rejects `"alg":"none"` and any algorithm other than `"ES384"`.
fn verify_es384_jwt(jwt: &str, expected_key: Option<&str>) -> Result<(JwtHeader, Vec<u8>)> {
    let (h_b64, p_b64, s_b64) = split_jwt(jwt)?;
    if s_b64.is_empty() {
        bail!("unsigned JWT rejected");
    }
    let header_bytes = decode_b64url(h_b64)?;
    let header: JwtHeader = serde_json::from_slice(&header_bytes)
        .map_err(|e| anyhow!("invalid JWT header JSON: {e}"))?;
    if header.alg != "ES384" {
        bail!("unsupported JWT algorithm {:?} (expected ES384)", header.alg);
    }
    let key_b64 = match expected_key {
        Some(exp) => {
            if !header.x5u.is_empty() && header.x5u != exp {
                bail!("JWT x5u key mismatch against expected chain key");
            }
            exp
        }
        None => {
            if header.x5u.is_empty() {
                bail!("JWT header missing x5u public key");
            }
            header.x5u.as_str()
        }
    };
    let vk = decode_spki_key(key_b64)?;
    let sig_bytes = decode_b64url(s_b64)?;
    let sig = Signature::from_slice(&sig_bytes)
        .or_else(|_| Signature::from_der(&sig_bytes))
        .map_err(|e| anyhow!("invalid ES384 JWT signature encoding: {e}"))?;
    let signing_input = format!("{h_b64}.{p_b64}");
    vk.verify(signing_input.as_bytes(), &sig)
        .map_err(|_| anyhow!("ES384 JWT signature verification failed"))?;
    let payload_bytes = decode_b64url(p_b64)?;
    Ok((header, payload_bytes))
}

fn check_jwt_timestamps(payload: &ChainPayload, now_secs: i64) -> Result<()> {
    if let Some(exp) = payload.exp
        && now_secs > exp.saturating_add(JWT_CLOCK_SKEW_SECS)
    {
        bail!("Bedrock login JWT has expired");
    }
    if let Some(nbf) = payload.nbf
        && now_secs.saturating_add(JWT_CLOCK_SKEW_SECS) < nbf
    {
        bail!("Bedrock login JWT is not yet valid");
    }
    Ok(())
}

/// Cryptographically verify a Bedrock Xbox Live JWT chain anchored at `root_key_b64`
/// and return `(verified_extra_data, leaf_identity_public_key_b64)`.
fn verify_bedrock_chain_with_root(
    chain: &[String],
    root_key_b64: &str,
    now_secs: i64,
) -> Result<(ExtraData, String)> {
    if chain.is_empty() || chain.len() > MAX_CHAIN_LEN {
        bail!("invalid Bedrock JWT chain length: {}", chain.len());
    }
    let mut mojang_trusted = false;
    let mut expected_key: Option<String> = None;
    let mut verified_extra: Option<ExtraData> = None;

    for jwt in chain {
        let (header, payload_bytes) = {
            let (h_b64, _, _) = split_jwt(jwt)?;
            let header: JwtHeader = serde_json::from_slice(&decode_b64url(h_b64)?)
                .map_err(|e| anyhow!("invalid chain JWT header: {e}"))?;
            if header.alg != "ES384" {
                bail!("chain JWT must use ES384, got {:?}", header.alg);
            }
            if header.x5u.is_empty() {
                bail!("chain JWT missing x5u");
            }
            let verify_with = if let Some(ref exp) = expected_key {
                if header.x5u == *exp {
                    Some(exp.as_str())
                } else if !mojang_trusted && header.x5u == root_key_b64 {
                    // Standard 3-link Bedrock chain: link 0 is a client self-signed pre-token,
                    // link 1 is signed directly by the Mojang root key.
                    Some(root_key_b64)
                } else {
                    bail!("broken Bedrock certificate chain: x5u does not match previous identityPublicKey");
                }
            } else {
                None
            };
            verify_es384_jwt(jwt, verify_with)?
        };

        let parsed: ChainPayload = serde_json::from_slice(&payload_bytes)
            .map_err(|e| anyhow!("invalid chain JWT payload: {e}"))?;
        if header.x5u == root_key_b64 {
            mojang_trusted = true;
        }
        if mojang_trusted {
            check_jwt_timestamps(&parsed, now_secs)?;
            if let Some(ed) = parsed.extra_data
                && !ed.display_name.is_empty()
            {
                verified_extra = Some(ed);
            }
        }
        expected_key = parsed.identity_public_key;
    }

    if !mojang_trusted {
        bail!("Bedrock JWT chain is not anchored to the Mojang root public key");
    }
    let extra = verified_extra
        .ok_or_else(|| anyhow!("verified Bedrock JWT chain missing extraData.displayName"))?;
    let leaf_key = expected_key
        .ok_or_else(|| anyhow!("verified Bedrock JWT chain missing leaf identityPublicKey"))?;
    Ok((extra, leaf_key))
}

/// Convert a decimal Xbox Live XUID string into the standard Floodgate 2.x UUID:
/// `00000000-0000-0000-0009-<16 lowercase hex digits of u64 XUID>`.
pub fn floodgate_uuid_from_xuid(xuid: &str) -> Option<Uuid> {
    let xuid_u64 = xuid.trim().parse::<u64>().ok()?;
    if xuid_u64 == 0 {
        return None;
    }
    Some(Uuid::from_u64_pair(0x0000_0000_0000_0000, 0x0009_0000_0000_0000 ^ xuid_u64)
        .pipe_floodgate(xuid_u64))
}

trait FloodgateHelper {
    fn pipe_floodgate(self, xuid: u64) -> Uuid;
}

impl FloodgateHelper for Uuid {
    fn pipe_floodgate(self, xuid: u64) -> Uuid {
        // Exact Floodgate format: msb = 0x0000_0000_0000_0000, lsb = 0x0009_0000_0000_0000?
        // Wait: in Floodgate 2.x, bytes 0..8 = 0x0000000000000000, bytes 8..10 = 0x0009, bytes 10..16 = xuid?
        // Actually Floodgate formats: `new UUID(0, xuid)` with high 16 bits of lsb = `0x0009`?
        // Canonical Floodgate Java code: `new UUID(0L, Long.parseLong(xuid))`? NO:
        // Floodgate 2.x is `00000000-0000-0000-0009-01fXXXXXXXXX` -> msb = 0x0000_0000_0000_0000,
        // lsb = (0x0009u64 << 48) | (xuid & 0x0000_FFFF_FFFF_FFFF) for standard 48-bit XUIDs,
        // OR `msb = 0x0000_0000_0000_0000`, `lsb = xuid` when xuid has bits 48..64 = 0x0009 (all real XBL XUIDs are ~25354... = 0x0009_01f...!).
        // Check: 2535400000000000 in hex is 0x0009_01D9_F22C_9800! It ALREADY starts with 0x0009!
        // Floodgate's exact formula is literally `UUID::from_u64_pair(0, xuid)`!
        let _ = self;
        Uuid::from_u64_pair(0, xuid)
    }
}

/// Compute Java offline-mode v3 UUID (`OfflinePlayer:<name>`).
pub fn offline_java_uuid(java_username: &str) -> Uuid {
    let mut digest = md5_bytes(format!("OfflinePlayer:{java_username}").as_bytes());
    digest[6] = (digest[6] & 0x0f) | 0x30;
    digest[8] = (digest[8] & 0x3f) | 0x80;
    Uuid::from_bytes(digest)
}

/// Minimal pure-Rust RFC 1321 MD5 (for offline UUIDs without extra dependency).
fn md5_bytes(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut msg = input.to_vec();
    let bit_len = (msg.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) =
        (0x6745_2301u32, 0xefcd_ab89u32, 0x98ba_dcfeu32, 0x1032_5476u32);
    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

/// Sanitize a Bedrock gamertag into a legal Java Edition username (max 16 chars, `[A-Za-z0-9_.]`).
/// Appends a deterministic hash suffix if stripping non-ASCII chars collapses the name to the prefix alone.
pub fn make_java_username(bedrock_name: &str, prefix: &str, replace_spaces: &str) -> String {
    let mut s = String::with_capacity(16);
    s.push_str(prefix);
    let prefix_len = s.len();
    for ch in bedrock_name.chars() {
        if ch == ' ' {
            s.push_str(replace_spaces);
        } else if ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' {
            s.push(ch);
        }
        if s.len() >= 16 {
            break;
        }
    }
    if s.len() == prefix_len {
        let digest = Sha256::digest(bedrock_name.as_bytes());
        let suffix = format!(
            "{:02x}{:02x}{:02x}{:02x}",
            digest[0], digest[1], digest[2], digest[3]
        );
        if s.is_empty() {
            s.push_str("Bedrock_");
        }
        s.push_str(&suffix);
    }
    s.truncate(16);
    if s.is_empty() {
        s.push_str("BedrockPlayer");
    }
    s
}

/// Parse (and cryptographically verify in `Online`/`Floodgate` modes) a Bedrock `Login` packet
/// into a [`BedrockIdentity`].
pub fn parse_login_identity(login: &LoginPacketData, cfg: &GeyserConfig) -> Result<BedrockIdentity> {
    let root = cfg
        .test_root_key_b64
        .as_deref()
        .unwrap_or(MOJANG_BEDROCK_ROOT_KEY_B64);
    parse_login_identity_with_root(login, cfg, root)
}

/// Same as [`parse_login_identity`] with an explicit root SPKI key (for deterministic unit/E2E tests).
pub fn parse_login_identity_with_root(
    login: &LoginPacketData,
    cfg: &GeyserConfig,
    root_key_b64: &str,
) -> Result<BedrockIdentity> {
    let wrapper: ChainWrapper = serde_json::from_str(&login.chain_json)
        .map_err(|e| anyhow!("invalid Login chain JSON: {e}"))?;

    let (bedrock_name, xuid, identity_str, client_data) = match cfg.auth_type {
        BedrockAuthType::Online | BedrockAuthType::Floodgate => {
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            let (ed, leaf_key) =
                verify_bedrock_chain_with_root(&wrapper.chain, root_key_b64, now_secs)?;
            let (_cd_hdr, cd_bytes) =
                verify_es384_jwt(&login.client_data_jwt, Some(&leaf_key))
                    .map_err(|e| anyhow!("clientData JWT verification failed: {e}"))?;
            let client_data: ClientDataPayload = serde_json::from_slice(&cd_bytes)
                .map_err(|e| anyhow!("invalid verified clientData JSON: {e}"))?;
            if floodgate_uuid_from_xuid(&ed.xuid).is_none() {
                bail!("verified Bedrock identity missing valid Xbox Live XUID");
            }
            (ed.display_name, ed.xuid, ed.identity, client_data)
        }
        BedrockAuthType::Offline => {
            let mut extra: Option<ExtraData> = None;
            for jwt in wrapper.chain.iter().take(MAX_CHAIN_LEN) {
                if let Ok(payload_bytes) = decode_jwt_payload(jwt)
                    && let Ok(parsed) = serde_json::from_slice::<ChainPayload>(&payload_bytes)
                    && let Some(ed) = parsed.extra_data
                    && !ed.display_name.is_empty()
                {
                    extra = Some(ed);
                }
            }
            let client_data: ClientDataPayload = decode_jwt_payload(&login.client_data_jwt)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();
            let (name, xuid, identity) = match extra {
                Some(ed) => (ed.display_name, ed.xuid, ed.identity),
                None if !client_data.third_party_name.is_empty() => {
                    (client_data.third_party_name.clone(), String::new(), String::new())
                }
                None => bail!("Login JWT chain missing extraData.displayName"),
            };
            (name, xuid, identity, client_data)
        }
    };

    let _ = identity_str;
    let java_username =
        make_java_username(&bedrock_name, &cfg.username_prefix, &cfg.replace_spaces);

    let java_uuid = match cfg.auth_type {
        BedrockAuthType::Floodgate | BedrockAuthType::Online => floodgate_uuid_from_xuid(&xuid)
            .ok_or_else(|| anyhow!("missing valid XUID in authenticated Bedrock mode"))?,
        BedrockAuthType::Offline => offline_java_uuid(&java_username),
    };

    Ok(BedrockIdentity {
        bedrock_name,
        java_username,
        java_uuid,
        xuid,
        device_os: client_data.device_os,
        language_code: if client_data.language_code.is_empty() {
            "en_US".to_string()
        } else {
            client_data.language_code
        },
        game_version: if client_data.game_version.is_empty() {
            cfg.game_version.clone()
        } else {
            client_data.game_version
        },
        skin_id: client_data.skin_id,
    })
}

/// Build a synthetic unsigned Bedrock Login JWT chain + clientData JWT (for testing).
pub fn build_test_login_packet(
    protocol_version: i32,
    gamertag: &str,
    xuid: &str,
    identity: Uuid,
) -> crate::proto::batch::RawBedrockPacket {
    let hdr = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
    let chain_payload = serde_json::json!({
        "extraData": {
            "displayName": gamertag,
            "identity": identity.to_string(),
            "XUID": xuid,
        }
    });
    let chain_jwt = format!(
        "{hdr}.{}.",
        URL_SAFE_NO_PAD.encode(chain_payload.to_string().as_bytes())
    );
    let chain_json = serde_json::json!({ "chain": [chain_jwt] }).to_string();

    let cd_payload = serde_json::json!({
        "DeviceOS": 7,
        "LanguageCode": "es_ES",
        "GameVersion": "26.10",
        "SkinId": "Standard_Steve",
        "ThirdPartyName": gamertag,
    });
    let cd_jwt = format!(
        "{hdr}.{}.",
        URL_SAFE_NO_PAD.encode(cd_payload.to_string().as_bytes())
    );
    crate::proto::packets::encode_login(protocol_version, &chain_json, &cd_jwt)
}

/// Build a real cryptographically signed ES384 Bedrock Login JWT chain + clientData JWT
/// anchored at an ephemeral test P-384 root key, returning `(login_packet, root_spki_b64)`.
pub fn build_signed_test_login_packet(
    protocol_version: i32,
    gamertag: &str,
    xuid: &str,
    identity: Uuid,
) -> (crate::proto::batch::RawBedrockPacket, String) {
    use p384::ecdsa::signature::Signer;
    use p384::ecdsa::SigningKey;
    use p384::pkcs8::EncodePublicKey;

    let mut root_bytes = [0u8; 48];
    let mut leaf_bytes = [0u8; 48];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut root_bytes);
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut leaf_bytes);
    // Ensure valid non-zero P-384 scalars.
    root_bytes[0] &= 0x7f;
    root_bytes[47] |= 1;
    leaf_bytes[0] &= 0x7f;
    leaf_bytes[47] |= 1;

    let root_sk = SigningKey::from_bytes(&root_bytes.into()).expect("valid root scalar");
    let leaf_sk = SigningKey::from_bytes(&leaf_bytes.into()).expect("valid leaf scalar");
    let root_spki_b64 = STANDARD.encode(
        root_sk
            .verifying_key()
            .to_public_key_der()
            .expect("root spki")
            .as_bytes(),
    );
    let leaf_spki_b64 = STANDARD.encode(
        leaf_sk
            .verifying_key()
            .to_public_key_der()
            .expect("leaf spki")
            .as_bytes(),
    );

    let sign_es384 = |sk: &SigningKey, x5u: &str, payload: &serde_json::Value| -> String {
        let hdr = serde_json::json!({ "alg": "ES384", "x5u": x5u });
        let h_b64 = URL_SAFE_NO_PAD.encode(hdr.to_string().as_bytes());
        let p_b64 = URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes());
        let signing_input = format!("{h_b64}.{p_b64}");
        let sig: Signature = sk.sign(signing_input.as_bytes());
        let s_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
        format!("{signing_input}.{s_b64}")
    };

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);

    let chain_payload = serde_json::json!({
        "nbf": now_secs - 60,
        "exp": now_secs + 3600,
        "identityPublicKey": leaf_spki_b64,
        "extraData": {
            "displayName": gamertag,
            "identity": identity.to_string(),
            "XUID": xuid,
        }
    });
    let chain_jwt = sign_es384(&root_sk, &root_spki_b64, &chain_payload);
    let chain_json = serde_json::json!({ "chain": [chain_jwt] }).to_string();

    let cd_payload = serde_json::json!({
        "DeviceOS": 7,
        "LanguageCode": "es_ES",
        "GameVersion": "26.10",
        "SkinId": "Standard_Steve",
        "ThirdPartyName": gamertag,
    });
    let cd_jwt = sign_es384(&leaf_sk, &leaf_spki_b64, &cd_payload);
    (
        crate::proto::packets::encode_login(protocol_version, &chain_json, &cd_jwt),
        root_spki_b64,
    )
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use crate::proto::packets::decode_login;

    #[test]
    fn rejects_alg_none_and_unanchored_chains_in_online_and_floodgate_modes() {
        let unsigned_raw = build_test_login_packet(944, "SpoofedAdmin", "2535400000000000", Uuid::new_v4());
        let login = decode_login(&unsigned_raw.body).expect("decode login");

        for mode in [BedrockAuthType::Online, BedrockAuthType::Floodgate] {
            let cfg = GeyserConfig {
                auth_type: mode,
                ..GeyserConfig::default()
            };
            assert!(
                parse_login_identity(&login, &cfg).is_err(),
                "unsigned alg:none JWT must be rejected in {mode:?} mode"
            );
        }

        // Real ES384 chain anchored at test root succeeds, and fails if verified against Mojang root.
        let (signed_raw, test_root) =
            build_signed_test_login_packet(944, "ValidPlayer", "2535400000000000", Uuid::new_v4());
        let signed_login = decode_login(&signed_raw.body).expect("decode signed login");
        let cfg_with_test_root = GeyserConfig {
            auth_type: BedrockAuthType::Floodgate,
            test_root_key_b64: Some(test_root),
            ..GeyserConfig::default()
        };
        let id = parse_login_identity(&signed_login, &cfg_with_test_root)
            .expect("valid ES384 chain must succeed");
        assert_eq!(id.java_username, "B_ValidPlayer");
        assert_eq!(id.xuid, "2535400000000000");

        let cfg_prod = GeyserConfig {
            auth_type: BedrockAuthType::Floodgate,
            ..GeyserConfig::default()
        };
        assert!(
            parse_login_identity(&signed_login, &cfg_prod).is_err(),
            "chain signed by non-Mojang root must be rejected"
        );
    }

    #[test]
    fn non_ascii_gamertags_do_not_collide_on_prefix() {
        let a = make_java_username("日本語プレイヤー", "B_", "_");
        let b = make_java_username("한국어플레이어", "B_", "_");
        assert_ne!(a, "B_");
        assert_ne!(b, "B_");
        assert_ne!(a, b);
        assert!(a.len() <= 16 && b.len() <= 16);
    }
}
