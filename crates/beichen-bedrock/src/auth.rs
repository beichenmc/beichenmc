//! Bedrock Edition Login authentication: modern `818+` / `26.x` OIDC `MultiplayerToken`
//! (RS256 / ES384 via Mojang JWKS) + legacy P-384 ES384 certificate chain fallback,
//! Floodgate XUID UUID derivation, and full `clientData` skin extraction.
//!
//! Supports BOTH outer `Login` JSON formats:
//! - Modern (`818+` / `26.x`): `{ "AuthenticationType": i32, "Certificate": "<json>", "Token": "<jwt>" }`
//! - Legacy: `{ "chain": ["<jwt>", ...] }`

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use p384::ecdsa::signature::Verifier as EcVerifier;
use p384::ecdsa::{Signature as P384Signature, VerifyingKey as P384VerifyingKey};
use p384::pkcs8::DecodePublicKey;
use parking_lot::RwLock;
use rsa::pkcs1v15::{Signature as RsaSignature, VerifyingKey as RsaVerifyingKey};
use rsa::signature::Verifier as RsaVerifier;
use rsa::{BigUint, RsaPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::config::{BedrockAuthType, GeyserConfig};
use crate::crypto::{encode_spki_b64, generate_p384_secret_key};
use crate::proto::packets::LoginPacketData;

/// Official Mojang Bedrock Edition P-384 SPKI root public key (Base64 DER) for legacy chains.
pub const MOJANG_BEDROCK_ROOT_KEY_B64: &str = "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAECRXueJeTDqNRRgJi/vlRufByu/2G0i2Ebt6YMar5QX/R0DIIyrJMcUpruK4QveTfJSTp3Shlq4Gk34cD/4GUWwkv0DVuzeuB+tXija7HBxii03NHDbPAD0AKnLr2wdAp";

/// Official Mojang OIDC JWKS endpoint for Bedrock `818+` / `26.x` `MultiplayerToken` verification.
pub const MOJANG_OIDC_JWKS_URL: &str =
    "https://authorization.franchise.minecraft-services.net/.well-known/keys";

/// Expected OIDC issuer for Mojang Bedrock multiplayer tokens.
pub const MOJANG_OIDC_ISSUER: &str = "https://authorization.franchise.minecraft-services.net/";

/// Expected OIDC audience for Mojang Bedrock multiplayer tokens.
pub const MOJANG_OIDC_AUDIENCE: &str = "api://auth-minecraft-services/multiplayer";

/// Hard limit on legacy chain length to prevent JWT chain-length CPU DoS.
const MAX_CHAIN_LEN: usize = 8;
/// Clock skew allowance in seconds for JWT `nbf`/`exp` validation.
const JWT_CLOCK_SKEW_SECS: i64 = 300;
/// Default JWKS cache TTL.
const JWKS_CACHE_TTL: Duration = Duration::from_secs(3600);

/// Decoded Bedrock player skin payload extracted from `clientData` JWT.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BedrockSkin {
    pub skin_id: String,
    pub play_fab_id: String,
    pub skin_resource_patch: String,
    pub skin_image_width: u32,
    pub skin_image_height: u32,
    pub skin_data: Vec<u8>,
    pub cape_id: String,
    pub cape_image_width: u32,
    pub cape_image_height: u32,
    pub cape_data: Vec<u8>,
    pub skin_geometry_data: String,
    pub skin_geometry_version: String,
    pub skin_animation_data: String,
    pub persona_skin: bool,
    pub premium_skin: bool,
    pub cape_on_classic_skin: bool,
    pub arm_size: String,
    pub skin_color: String,
}

impl BedrockSkin {
    /// Minimal valid 64x64 RGBA placeholder skin for tests or when client omitted skin bytes.
    pub fn default_steve() -> Self {
        Self {
            skin_id: "Standard_Steve".to_string(),
            skin_resource_patch: r#"{"geometry":{"default":"geometry.humanoid.custom"}}"#
                .to_string(),
            skin_image_width: 64,
            skin_image_height: 64,
            skin_data: vec![0xFF; 64 * 64 * 4],
            arm_size: "wide".to_string(),
            ..Self::default()
        }
    }
}

/// Parsed Bedrock player identity ready for native server or Java bridge sessions.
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
    /// Client input mode (1=Mouse/KB, 2=Touch, 3=Controller, 4=MotionController).
    pub current_input_mode: i32,
    /// Client locale (e.g. `"es_ES"`, `"en_US"`).
    pub language_code: String,
    /// Client Bedrock version string (e.g. `"26.10"` / `"1.26.66"`).
    pub game_version: String,
    /// Skin ID shortcut (mirrors `skin.skin_id`).
    pub skin_id: String,
    /// Full extracted Bedrock skin data.
    pub skin: BedrockSkin,
    /// Client's P-384 SPKI public key (Base64 DER) from `cpk` or leaf `identityPublicKey`,
    /// used to initiate P-384 ECDH wire encryption (`ServerToClientHandshake`).
    pub client_public_key_b64: String,
    /// Whether authentication used modern OIDC `MultiplayerToken` (`true`) or legacy chain (`false`).
    pub authenticated_via_oidc: bool,
}

/// Parsed JWKS key set supporting RSA (`RS256`) and EC P-384 (`ES384`) keys.
#[derive(Debug, Clone, Default)]
pub struct JwksKeySet {
    pub keys: Vec<JwkEntry>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct JwkEntry {
    #[serde(default)]
    pub kty: String,
    #[serde(default)]
    pub kid: String,
    #[serde(default)]
    pub alg: String,
    #[serde(default)]
    pub crv: String,
    /// RSA modulus (base64url)
    #[serde(default)]
    pub n: String,
    /// RSA exponent (base64url)
    #[serde(default)]
    pub e: String,
    /// EC X coordinate (base64url)
    #[serde(default)]
    pub x: String,
    /// EC Y coordinate (base64url)
    #[serde(default)]
    pub y: String,
    /// Optional X.509/SPKI key (base64 DER)
    #[serde(default)]
    pub x5u: String,
}

#[derive(Debug, Deserialize)]
struct JwksWire {
    #[serde(default)]
    keys: Vec<JwkEntry>,
}

impl JwksKeySet {
    pub fn from_json(json: &str) -> Result<Self> {
        let parsed: JwksWire =
            serde_json::from_str(json).map_err(|e| anyhow!("invalid JWKS JSON: {e}"))?;
        Ok(Self { keys: parsed.keys })
    }

    pub fn find_by_kid(&self, kid: &str) -> Option<&JwkEntry> {
        if kid.is_empty() {
            self.keys.first()
        } else {
            self.keys.iter().find(|k| k.kid == kid)
        }
    }
}

/// Thread-safe cached Mojang OIDC JWKS store with automatic TTL expiry.
#[derive(Debug, Clone)]
pub struct JwksCache {
    inner: Arc<RwLock<Option<(Instant, JwksKeySet)>>>,
    jwks_url: String,
}

impl Default for JwksCache {
    fn default() -> Self {
        Self::new(MOJANG_OIDC_JWKS_URL.to_string())
    }
}

impl JwksCache {
    pub fn new(jwks_url: String) -> Self {
        Self {
            inner: Arc::new(RwLock::new(None)),
            jwks_url,
        }
    }

    /// Construct a cache pre-populated with a static JWKS (ideal for offline/unit tests).
    pub fn from_static(keys: JwksKeySet) -> Self {
        Self {
            inner: Arc::new(RwLock::new(Some((Instant::now(), keys)))),
            jwks_url: String::new(),
        }
    }

    /// Return currently cached JWKS if present and fresh.
    pub fn get_cached(&self) -> Option<JwksKeySet> {
        let guard = self.inner.read();
        guard.as_ref().and_then(|(ts, ks)| {
            if self.jwks_url.is_empty() || ts.elapsed() < JWKS_CACHE_TTL {
                Some(ks.clone())
            } else {
                None
            }
        })
    }

    /// Fetch and cache Mojang's OIDC JWKS over HTTPS if missing or expired.
    pub async fn get_or_fetch(&self) -> Result<JwksKeySet> {
        if let Some(ks) = self.get_cached() {
            return Ok(ks);
        }
        if self.jwks_url.is_empty() {
            bail!("JWKS cache is empty and no jwks_url configured");
        }
        let resp = reqwest::get(&self.jwks_url)
            .await
            .map_err(|e| anyhow!("failed to fetch Mojang OIDC JWKS: {e}"))?;
        let text = resp
            .text()
            .await
            .map_err(|e| anyhow!("failed to read Mojang OIDC JWKS body: {e}"))?;
        let ks = JwksKeySet::from_json(&text)?;
        *self.inner.write() = Some((Instant::now(), ks.clone()));
        Ok(ks)
    }
}

/// Modern `818+` / `26.x` outer Login JSON wrapper, also accepting legacy `{ "chain": [...] }`.
#[derive(Debug, Deserialize)]
struct OuterLoginJson {
    #[serde(rename = "AuthenticationType", default)]
    authentication_type: Option<i32>,
    #[serde(rename = "Certificate", default)]
    certificate: String,
    #[serde(rename = "Token", default)]
    token: String,
    #[serde(default)]
    chain: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ChainWrapper {
    #[serde(default)]
    chain: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct JwtHeader {
    #[serde(default)]
    alg: String,
    #[serde(default)]
    x5u: String,
    #[serde(default)]
    kid: String,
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
    #[serde(rename = "XUID", default)]
    xuid: String,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum AudClaim {
    One(String),
    Many(Vec<String>),
}

impl AudClaim {
    fn contains(&self, expected: &str) -> bool {
        match self {
            Self::One(s) => s == expected,
            Self::Many(v) => v.iter().any(|s| s == expected),
        }
    }
}

#[derive(Debug, Deserialize)]
struct OidcTokenPayload {
    #[serde(default)]
    iss: String,
    #[serde(default)]
    aud: Option<AudClaim>,
    #[serde(default)]
    xid: String,
    #[serde(default)]
    xname: String,
    #[serde(default)]
    cpk: String,
    #[serde(default)]
    exp: Option<i64>,
    #[serde(default)]
    nbf: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
struct ClientDataPayload {
    #[serde(rename = "DeviceOS", default)]
    device_os: i32,
    #[serde(rename = "CurrentInputMode", default)]
    current_input_mode: i32,
    #[serde(rename = "LanguageCode", default)]
    language_code: String,
    #[serde(rename = "GameVersion", default)]
    game_version: String,
    #[serde(rename = "SkinId", default)]
    skin_id: String,
    #[serde(rename = "PlayFabId", default)]
    play_fab_id: String,
    #[serde(rename = "SkinData", default)]
    skin_data: String,
    #[serde(rename = "SkinImageWidth", default)]
    skin_image_width: u32,
    #[serde(rename = "SkinImageHeight", default)]
    skin_image_height: u32,
    #[serde(rename = "SkinGeometryData", default)]
    skin_geometry_data: String,
    #[serde(rename = "SkinGeometryDataEngineVersion", default)]
    skin_geometry_version: String,
    #[serde(rename = "SkinResourcePatch", default)]
    skin_resource_patch: String,
    #[serde(rename = "SkinAnimationData", default)]
    skin_animation_data: String,
    #[serde(rename = "CapeId", default)]
    cape_id: String,
    #[serde(rename = "CapeData", default)]
    cape_data: String,
    #[serde(rename = "CapeImageWidth", default)]
    cape_image_width: u32,
    #[serde(rename = "CapeImageHeight", default)]
    cape_image_height: u32,
    #[serde(rename = "PersonaSkin", default)]
    persona_skin: bool,
    #[serde(rename = "PremiumSkin", default)]
    premium_skin: bool,
    #[serde(rename = "CapeOnClassicSkin", default)]
    cape_on_classic_skin: bool,
    #[serde(rename = "ArmSize", default)]
    arm_size: String,
    #[serde(rename = "SkinColor", default)]
    skin_color: String,
    #[serde(rename = "ThirdPartyName", default)]
    third_party_name: String,
}

impl ClientDataPayload {
    fn into_skin(self) -> (BedrockSkin, i32, i32, String, String, String) {
        let skin_data = decode_b64_any(&self.skin_data).unwrap_or_default();
        let cape_data = decode_b64_any(&self.cape_data).unwrap_or_default();
        let skin_geometry_data = decode_b64_utf8_or_raw(&self.skin_geometry_data);
        let skin_resource_patch = decode_b64_utf8_or_raw(&self.skin_resource_patch);
        let skin_geometry_version = decode_b64_utf8_or_raw(&self.skin_geometry_version);
        let skin_animation_data = decode_b64_utf8_or_raw(&self.skin_animation_data);

        let skin = BedrockSkin {
            skin_id: self.skin_id,
            play_fab_id: self.play_fab_id,
            skin_resource_patch,
            skin_image_width: self.skin_image_width,
            skin_image_height: self.skin_image_height,
            skin_data,
            cape_id: self.cape_id,
            cape_image_width: self.cape_image_width,
            cape_image_height: self.cape_image_height,
            cape_data,
            skin_geometry_data,
            skin_geometry_version,
            skin_animation_data,
            persona_skin: self.persona_skin,
            premium_skin: self.premium_skin,
            cape_on_classic_skin: self.cape_on_classic_skin,
            arm_size: self.arm_size,
            skin_color: self.skin_color,
        };
        (
            skin,
            self.device_os,
            self.current_input_mode,
            self.language_code,
            self.game_version,
            self.third_party_name,
        )
    }
}

fn decode_b64url(seg: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(seg)
        .or_else(|_| URL_SAFE.decode(seg))
        .map_err(|e| anyhow!("invalid base64url segment: {e}"))
}

fn decode_b64_any(s: &str) -> Result<Vec<u8>> {
    let t = s.trim();
    if t.is_empty() {
        return Ok(Vec::new());
    }
    STANDARD
        .decode(t)
        .or_else(|_| STANDARD_NO_PAD.decode(t))
        .or_else(|_| URL_SAFE.decode(t))
        .or_else(|_| URL_SAFE_NO_PAD.decode(t))
        .map_err(|e| anyhow!("invalid base64 payload: {e}"))
}

fn decode_b64_utf8_or_raw(s: &str) -> String {
    let t = s.trim();
    if t.is_empty() {
        return String::new();
    }
    if t.starts_with('{') || t.starts_with('[') {
        return t.to_string();
    }
    decode_b64_any(t)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_else(|| t.to_string())
}

fn decode_spki_key(b64: &str) -> Result<P384VerifyingKey> {
    let der = decode_b64_any(b64)?;
    P384VerifyingKey::from_public_key_der(&der)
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

fn check_timestamps(exp: Option<i64>, nbf: Option<i64>, now_secs: i64) -> Result<()> {
    if let Some(exp) = exp
        && now_secs > exp.saturating_add(JWT_CLOCK_SKEW_SECS)
    {
        bail!("Bedrock login JWT has expired");
    }
    if let Some(nbf) = nbf
        && now_secs.saturating_add(JWT_CLOCK_SKEW_SECS) < nbf
    {
        bail!("Bedrock login JWT is not yet valid");
    }
    Ok(())
}

/// Verify a single ES384 JWT against the P-384 SPKI key in `header.x5u` (or an explicit `expected_key`).
pub(crate) fn verify_es384_jwt(jwt: &str, expected_key: Option<&str>) -> Result<(JwtHeader, Vec<u8>)> {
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
    let sig = P384Signature::from_slice(&sig_bytes)
        .or_else(|_| P384Signature::from_der(&sig_bytes))
        .map_err(|e| anyhow!("invalid ES384 JWT signature encoding: {e}"))?;
    let signing_input = format!("{h_b64}.{p_b64}");
    vk.verify(signing_input.as_bytes(), &sig)
        .map_err(|_| anyhow!("ES384 JWT signature verification failed"))?;
    let payload_bytes = decode_b64url(p_b64)?;
    Ok((header, payload_bytes))
}

/// Verify a Bedrock `818+` / `26.x` OIDC `MultiplayerToken` JWT (`RS256` or `ES384`) against `jwks`.
pub fn verify_oidc_multiplayer_token(
    token_jwt: &str,
    jwks: &JwksKeySet,
    now_secs: i64,
) -> Result<(String, String, String)> {
    let (h_b64, p_b64, s_b64) = split_jwt(token_jwt)?;
    if s_b64.is_empty() {
        bail!("unsigned OIDC MultiplayerToken rejected");
    }
    let header: JwtHeader = serde_json::from_slice(&decode_b64url(h_b64)?)
        .map_err(|e| anyhow!("invalid OIDC JWT header: {e}"))?;
    let signing_input = format!("{h_b64}.{p_b64}");
    let sig_bytes = decode_b64url(s_b64)?;

    let jwk = jwks
        .find_by_kid(&header.kid)
        .ok_or_else(|| anyhow!("OIDC JWT kid {:?} not found in JWKS", header.kid))?;

    match header.alg.as_str() {
        "RS256" => {
            if jwk.kty != "RSA" || jwk.n.is_empty() || jwk.e.is_empty() {
                bail!("JWKS key {:?} is not a valid RSA key for RS256", jwk.kid);
            }
            let n = BigUint::from_bytes_be(&decode_b64url(&jwk.n)?);
            let e = BigUint::from_bytes_be(&decode_b64url(&jwk.e)?);
            let rsa_pk = RsaPublicKey::new(n, e)
                .map_err(|err| anyhow!("invalid RSA public key in JWKS: {err}"))?;
            let vk = RsaVerifyingKey::<Sha256>::new(rsa_pk);
            let sig = RsaSignature::try_from(sig_bytes.as_slice())
                .map_err(|err| anyhow!("invalid RS256 signature bytes: {err}"))?;
            vk.verify(signing_input.as_bytes(), &sig)
                .map_err(|_| anyhow!("OIDC RS256 signature verification failed"))?;
        }
        "ES384" => {
            let vk = if !jwk.x5u.is_empty() {
                decode_spki_key(&jwk.x5u)?
            } else {
                let x = decode_b64url(&jwk.x)?;
                let y = decode_b64url(&jwk.y)?;
                if x.len() != 48 || y.len() != 48 {
                    bail!("invalid P-384 JWK coordinates (expected 48 bytes each)");
                }
                let mut sec1 = Vec::with_capacity(97);
                sec1.push(0x04);
                sec1.extend_from_slice(&x);
                sec1.extend_from_slice(&y);
                P384VerifyingKey::from_sec1_bytes(&sec1)
                    .map_err(|err| anyhow!("invalid P-384 JWK point: {err}"))?
            };
            let sig = P384Signature::from_slice(&sig_bytes)
                .or_else(|_| P384Signature::from_der(&sig_bytes))
                .map_err(|err| anyhow!("invalid ES384 OIDC signature: {err}"))?;
            vk.verify(signing_input.as_bytes(), &sig)
                .map_err(|_| anyhow!("OIDC ES384 signature verification failed"))?;
        }
        other => bail!("unsupported OIDC MultiplayerToken algorithm {other:?}"),
    }

    let payload: OidcTokenPayload = serde_json::from_slice(&decode_b64url(p_b64)?)
        .map_err(|e| anyhow!("invalid OIDC MultiplayerToken payload JSON: {e}"))?;

    let iss_norm = payload.iss.trim_end_matches('/');
    let expected_iss = MOJANG_OIDC_ISSUER.trim_end_matches('/');
    if iss_norm != expected_iss {
        bail!(
            "OIDC MultiplayerToken issuer mismatch: got {:?}, expected {:?}",
            payload.iss,
            MOJANG_OIDC_ISSUER
        );
    }
    let aud_ok = payload
        .aud
        .as_ref()
        .is_some_and(|a| a.contains(MOJANG_OIDC_AUDIENCE));
    if !aud_ok {
        bail!("OIDC MultiplayerToken missing expected audience {MOJANG_OIDC_AUDIENCE:?}");
    }
    check_timestamps(payload.exp, payload.nbf, now_secs)?;

    if payload.xname.is_empty() {
        bail!("OIDC MultiplayerToken missing xname");
    }
    if payload.xid.is_empty() {
        bail!("OIDC MultiplayerToken missing xid");
    }
    if payload.cpk.is_empty() {
        bail!("OIDC MultiplayerToken missing cpk client public key");
    }
    Ok((payload.xname, payload.xid, payload.cpk))
}

/// Cryptographically verify a legacy Bedrock Xbox Live JWT chain anchored at `root_key_b64`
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
            check_timestamps(parsed.exp, parsed.nbf, now_secs)?;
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
    Some(Uuid::from_u64_pair(0, xuid_u64))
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
/// into a [`BedrockIdentity`]. Supports legacy chains and OIDC `MultiplayerToken` (when `jwks`
/// is supplied via [`parse_login_identity_with_jwks`]).
pub fn parse_login_identity(login: &LoginPacketData, cfg: &GeyserConfig) -> Result<BedrockIdentity> {
    let root = cfg
        .test_root_key_b64
        .as_deref()
        .unwrap_or(MOJANG_BEDROCK_ROOT_KEY_B64);
    parse_login_identity_full(login, cfg, root, None)
}

/// Same as [`parse_login_identity`] with an explicit legacy root SPKI key (for deterministic tests).
pub fn parse_login_identity_with_root(
    login: &LoginPacketData,
    cfg: &GeyserConfig,
    root_key_b64: &str,
) -> Result<BedrockIdentity> {
    parse_login_identity_full(login, cfg, root_key_b64, None)
}

/// Full login parser supporting BOTH modern OIDC `MultiplayerToken` (verified against `jwks`)
/// and legacy ES384 certificate chain fallback (anchored at `root_key_b64`).
pub fn parse_login_identity_full(
    login: &LoginPacketData,
    cfg: &GeyserConfig,
    root_key_b64: &str,
    jwks: Option<&JwksKeySet>,
) -> Result<BedrockIdentity> {
    let outer: OuterLoginJson = serde_json::from_str(&login.chain_json)
        .map_err(|e| anyhow!("invalid Login outer JSON: {e}"))?;

    // Extract legacy chain from either outer.chain or modern outer.certificate JSON string.
    let legacy_chain: Vec<String> = if !outer.chain.is_empty() {
        outer.chain
    } else if !outer.certificate.is_empty() {
        serde_json::from_str::<ChainWrapper>(&outer.certificate)
            .map(|w| w.chain)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let _auth_type_hint = outer.authentication_type;
    let has_oidc_token = !outer.token.trim().is_empty();

    let (bedrock_name, xuid, client_public_key_b64, authenticated_via_oidc, client_data) =
        match cfg.auth_type {
            BedrockAuthType::Online | BedrockAuthType::Floodgate => {
                let now_secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64);

                if has_oidc_token {
                    let ks = jwks.ok_or_else(|| {
                        anyhow!(
                            "OIDC MultiplayerToken present in Login packet, but no JWKS key set was provided"
                        )
                    })?;
                    let (xname, xid, cpk) =
                        verify_oidc_multiplayer_token(&outer.token, ks, now_secs)?;
                    let (_cd_hdr, cd_bytes) =
                        verify_es384_jwt(&login.client_data_jwt, Some(&cpk))
                            .map_err(|e| anyhow!("clientData JWT verification failed (cpk): {e}"))?;
                    let client_data: ClientDataPayload = serde_json::from_slice(&cd_bytes)
                        .map_err(|e| anyhow!("invalid verified clientData JSON: {e}"))?;
                    if floodgate_uuid_from_xuid(&xid).is_none() {
                        bail!("verified OIDC Bedrock identity missing valid Xbox Live XUID");
                    }
                    (xname, xid, cpk, true, client_data)
                } else {
                    let (ed, leaf_key) =
                        verify_bedrock_chain_with_root(&legacy_chain, root_key_b64, now_secs)?;
                    let (_cd_hdr, cd_bytes) =
                        verify_es384_jwt(&login.client_data_jwt, Some(&leaf_key))
                            .map_err(|e| anyhow!("clientData JWT verification failed: {e}"))?;
                    let client_data: ClientDataPayload = serde_json::from_slice(&cd_bytes)
                        .map_err(|e| anyhow!("invalid verified clientData JSON: {e}"))?;
                    if floodgate_uuid_from_xuid(&ed.xuid).is_none() {
                        bail!("verified Bedrock identity missing valid Xbox Live XUID");
                    }
                    (ed.display_name, ed.xuid, leaf_key, false, client_data)
                }
            }
            BedrockAuthType::Offline => {
                let client_data: ClientDataPayload = decode_jwt_payload(&login.client_data_jwt)
                    .ok()
                    .and_then(|b| serde_json::from_slice(&b).ok())
                    .unwrap_or_default();

                // Extract client public key from clientData header x5u if present.
                let cd_x5u = split_jwt(&login.client_data_jwt)
                    .ok()
                    .and_then(|(h, _, _)| decode_b64url(h).ok())
                    .and_then(|b| serde_json::from_slice::<JwtHeader>(&b).ok())
                    .map(|h| h.x5u)
                    .unwrap_or_default();

                if has_oidc_token
                    && let Ok(p_bytes) = decode_jwt_payload(&outer.token)
                    && let Ok(oidc) = serde_json::from_slice::<OidcTokenPayload>(&p_bytes)
                    && !oidc.xname.is_empty()
                {
                    let cpk = if oidc.cpk.is_empty() {
                        cd_x5u
                    } else {
                        oidc.cpk
                    };
                    (oidc.xname, oidc.xid, cpk, true, client_data)
                } else {
                    let mut extra: Option<ExtraData> = None;
                    let mut leaf_key = cd_x5u;
                    for jwt in legacy_chain.iter().take(MAX_CHAIN_LEN) {
                        if let Ok(payload_bytes) = decode_jwt_payload(jwt)
                            && let Ok(parsed) = serde_json::from_slice::<ChainPayload>(&payload_bytes)
                        {
                            if let Some(ipk) = parsed.identity_public_key {
                                leaf_key = ipk;
                            }
                            if let Some(ed) = parsed.extra_data
                                && !ed.display_name.is_empty()
                            {
                                extra = Some(ed);
                            }
                        }
                    }
                    let (name, xuid) = match extra {
                        Some(ed) => (ed.display_name, ed.xuid),
                        None if !client_data.third_party_name.is_empty() => {
                            (client_data.third_party_name.clone(), String::new())
                        }
                        None => bail!("Login JWT chain missing extraData.displayName"),
                    };
                    (name, xuid, leaf_key, false, client_data)
                }
            }
        };

    let (skin, device_os, current_input_mode, language_code, game_version, _third_party_name) =
        client_data.into_skin();
    let skin_id = skin.skin_id.clone();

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
        device_os,
        current_input_mode,
        language_code: if language_code.is_empty() {
            "en_US".to_string()
        } else {
            language_code
        },
        game_version: if game_version.is_empty() {
            cfg.game_version.clone()
        } else {
            game_version
        },
        skin_id,
        skin,
        client_public_key_b64,
        authenticated_via_oidc,
    })
}

/// Build a synthetic unsigned Bedrock Login JWT chain + clientData JWT (for offline testing).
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
        "CurrentInputMode": 1,
        "LanguageCode": "es_ES",
        "GameVersion": "26.10",
        "SkinId": "Standard_Steve",
        "SkinImageWidth": 64,
        "SkinImageHeight": 64,
        "ThirdPartyName": gamertag,
    });
    let cd_jwt = format!(
        "{hdr}.{}.",
        URL_SAFE_NO_PAD.encode(cd_payload.to_string().as_bytes())
    );
    crate::proto::packets::encode_login(protocol_version, &chain_json, &cd_jwt)
}

/// Build a real cryptographically signed legacy ES384 Bedrock Login JWT chain + clientData JWT
/// anchored at an ephemeral test P-384 root key, returning `(login_packet, root_spki_b64)`.
pub fn build_signed_test_login_packet(
    protocol_version: i32,
    gamertag: &str,
    xuid: &str,
    identity: Uuid,
) -> (crate::proto::batch::RawBedrockPacket, String) {
    let (pkt, root_b64, _leaf_sk) =
        build_signed_test_login_packet_with_key(protocol_version, gamertag, xuid, identity);
    (pkt, root_b64)
}

/// Same as [`build_signed_test_login_packet`] but also returns the client's P-384 [`p384::SecretKey`]
/// so test clients can complete a real ECDH `ServerToClientHandshake`!
pub fn build_signed_test_login_packet_with_key(
    protocol_version: i32,
    gamertag: &str,
    xuid: &str,
    identity: Uuid,
) -> (crate::proto::batch::RawBedrockPacket, String, p384::SecretKey) {
    use p384::ecdsa::signature::Signer;
    use p384::ecdsa::SigningKey;

    let root_sk = generate_p384_secret_key();
    let leaf_sk = generate_p384_secret_key();
    let root_spki_b64 = encode_spki_b64(&root_sk.public_key()).expect("root spki");
    let leaf_spki_b64 = encode_spki_b64(&leaf_sk.public_key()).expect("leaf spki");

    let sign_es384 = |sk: &p384::SecretKey, x5u: &str, payload: &serde_json::Value| -> String {
        let hdr = serde_json::json!({ "alg": "ES384", "x5u": x5u });
        let h_b64 = URL_SAFE_NO_PAD.encode(hdr.to_string().as_bytes());
        let p_b64 = URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes());
        let signing_input = format!("{h_b64}.{p_b64}");
        let signing_key = SigningKey::from(sk);
        let sig: P384Signature = signing_key.sign(signing_input.as_bytes());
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
        "CurrentInputMode": 1,
        "LanguageCode": "es_ES",
        "GameVersion": "26.10",
        "SkinId": "Standard_Steve",
        "SkinData": STANDARD.encode([0xAAu8; 16]),
        "SkinImageWidth": 2,
        "SkinImageHeight": 2,
        "ThirdPartyName": gamertag,
    });
    let cd_jwt = sign_es384(&leaf_sk, &leaf_spki_b64, &cd_payload);
    (
        crate::proto::packets::encode_login(protocol_version, &chain_json, &cd_jwt),
        root_spki_b64,
        leaf_sk,
    )
}

/// Build a real modern `818+`/`26.x` OIDC `MultiplayerToken` Login packet signed with ES384
/// (returning `(login_packet, test_jwks, client_secret_key)`).
pub fn build_oidc_es384_test_login_packet(
    protocol_version: i32,
    gamertag: &str,
    xuid: &str,
) -> (crate::proto::batch::RawBedrockPacket, JwksKeySet, p384::SecretKey) {
    use p384::ecdsa::signature::Signer;
    use p384::ecdsa::SigningKey;

    let issuer_sk = generate_p384_secret_key();
    let client_sk = generate_p384_secret_key();
    let issuer_spki_b64 = encode_spki_b64(&issuer_sk.public_key()).expect("issuer spki");
    let client_spki_b64 = encode_spki_b64(&client_sk.public_key()).expect("client spki");

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);

    let oidc_hdr = serde_json::json!({ "alg": "ES384", "kid": "test-es384-1" });
    let oidc_payload = serde_json::json!({
        "iss": MOJANG_OIDC_ISSUER,
        "aud": MOJANG_OIDC_AUDIENCE,
        "nbf": now_secs - 60,
        "exp": now_secs + 3600,
        "xid": xuid,
        "xname": gamertag,
        "cpk": client_spki_b64,
    });
    let h_b64 = URL_SAFE_NO_PAD.encode(oidc_hdr.to_string().as_bytes());
    let p_b64 = URL_SAFE_NO_PAD.encode(oidc_payload.to_string().as_bytes());
    let signing_input = format!("{h_b64}.{p_b64}");
    let sig: P384Signature = SigningKey::from(&issuer_sk).sign(signing_input.as_bytes());
    let token_jwt = format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(sig.to_bytes()));

    let outer_json = serde_json::json!({
        "AuthenticationType": 0,
        "Certificate": "",
        "Token": token_jwt,
    })
    .to_string();

    let cd_hdr = serde_json::json!({ "alg": "ES384", "x5u": client_spki_b64 });
    let cd_payload = serde_json::json!({
        "DeviceOS": 7,
        "CurrentInputMode": 1,
        "LanguageCode": "en_US",
        "GameVersion": "1.26.66",
        "SkinId": "Custom_Hero",
        "SkinData": STANDARD.encode([0x55u8; 64]),
        "SkinImageWidth": 4,
        "SkinImageHeight": 4,
        "SkinGeometryData": STANDARD.encode(br#"{"format_version":"1.12.0"}"#),
        "SkinResourcePatch": STANDARD.encode(br#"{"geometry":{"default":"geometry.humanoid.custom"}}"#),
        "CapeData": STANDARD.encode([0x22u8; 16]),
        "CapeImageWidth": 2,
        "CapeImageHeight": 2,
        "PersonaSkin": false,
        "ThirdPartyName": gamertag,
    });
    let cd_h = URL_SAFE_NO_PAD.encode(cd_hdr.to_string().as_bytes());
    let cd_p = URL_SAFE_NO_PAD.encode(cd_payload.to_string().as_bytes());
    let cd_input = format!("{cd_h}.{cd_p}");
    let cd_sig: P384Signature = SigningKey::from(&client_sk).sign(cd_input.as_bytes());
    let cd_jwt = format!("{cd_input}.{}", URL_SAFE_NO_PAD.encode(cd_sig.to_bytes()));

    let jwks = JwksKeySet {
        keys: vec![JwkEntry {
            kty: "EC".to_string(),
            kid: "test-es384-1".to_string(),
            alg: "ES384".to_string(),
            crv: "P-384".to_string(),
            n: String::new(),
            e: String::new(),
            x: String::new(),
            y: String::new(),
            x5u: issuer_spki_b64,
        }],
    };

    (
        crate::proto::packets::encode_login(protocol_version, &outer_json, &cd_jwt),
        jwks,
        client_sk,
    )
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use crate::crypto::{client_complete_handshake, server_initiate_handshake};
    use crate::proto::packets::decode_login;

    #[test]
    fn rejects_alg_none_and_unanchored_chains_in_online_and_floodgate_modes() {
        let unsigned_raw =
            build_test_login_packet(944, "SpoofedAdmin", "2535400000000000", Uuid::new_v4());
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
        assert!(!id.client_public_key_b64.is_empty());
        assert_eq!(id.skin.skin_data.len(), 16);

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
    fn verifies_modern_oidc_multiplayer_token_extracts_skin_and_completes_ecdh() {
        let (raw, jwks, client_sk) =
            build_oidc_es384_test_login_packet(944, "OidcPlayer", "2535400000001234");
        let login = decode_login(&raw.body).expect("decode oidc login");
        let cfg = GeyserConfig {
            auth_type: BedrockAuthType::Floodgate,
            ..GeyserConfig::default()
        };
        let id = parse_login_identity_full(&login, &cfg, MOJANG_BEDROCK_ROOT_KEY_B64, Some(&jwks))
            .expect("valid OIDC MultiplayerToken must verify");

        assert!(id.authenticated_via_oidc);
        assert_eq!(id.bedrock_name, "OidcPlayer");
        assert_eq!(id.java_username, "B_OidcPlayer");
        assert_eq!(id.xuid, "2535400000001234");
        assert_eq!(id.device_os, 7);
        assert_eq!(id.current_input_mode, 1);
        assert_eq!(id.skin.skin_id, "Custom_Hero");
        assert_eq!(id.skin.skin_image_width, 4);
        assert_eq!(id.skin.skin_data.len(), 64);
        assert_eq!(id.skin.cape_data.len(), 16);
        assert!(id.skin.skin_geometry_data.contains("1.12.0"));
        assert!(id.skin.skin_resource_patch.contains("geometry.humanoid.custom"));

        // Verify ECDH encryption handshake directly using extracted cpk
        let srv = server_initiate_handshake(&id.client_public_key_b64).expect("server ecdh");
        let cli = client_complete_handshake(&client_sk, &srv.handshake_jwt).expect("client ecdh");
        assert_eq!(srv.cipher.key(), cli.key());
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
