//! NetherNet built-in HTTP/Signaling server (`signaling.mode = "builtin"`).
//!
//! Handles Bedrock 26.x+ NetherNet discovery & WebRTC signaling on TCP (same port as UDP):
//! - `GET /` or `GET /status` -> JSON server metadata + Bedrock MOTD string.
//! - `POST /signal` (or text command body):
//!   - `CONNECTREQUEST <conn_id> <sdp_offer>` -> drives [`NetherNetMediaHub::accept_offer`]
//!     (`str0m::Rtc` real ICE/DTLS/SCTP SDP Answer!) and replies with
//!     `CONNECTRESPONSE <conn_id> <sdp_answer>`.
//!   - `CANDIDATEADD <conn_id> <ice_candidate>` -> feeds remote trickle-ICE candidate into `str0m`.
//!   - `CONNECTERROR <conn_id> <code>` -> tears down WebRTC peer cleanly.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use p384::ecdsa::signature::{Signer, Verifier};
use p384::ecdsa::{Signature, SigningKey, VerifyingKey};
use p384::elliptic_curve::sec1::ToSec1Point;
use p384::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use p384::SecretKey;
use parking_lot::Mutex;
use rand::RngCore;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

use crate::auth::{
    check_timestamps, decode_b64_any, decode_b64url, decode_spki_key, split_jwt,
    verify_oidc_multiplayer_token, JwksCache, JwksKeySet, JwtHeader, VerifiedTransportIdentity,
};
use crate::config::GeyserConfig;
use crate::crypto::{encode_spki_b64, generate_p384_secret_key};
use crate::nethernet::webrtc::NetherNetMediaHub;
use crate::raknet::server::format_bedrock_motd;

/// Parsed NetherNet signaling command (`CONNECTREQUEST` / `CONNECTRESPONSE` / `CANDIDATEADD` / `CONNECTERROR`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignalCommand {
    ConnectRequest { connection_id: u64, sdp_offer: String },
    ConnectResponse { connection_id: u64, sdp_answer: String },
    CandidateAdd { connection_id: u64, candidate: String },
    ConnectError { connection_id: u64, error_code: i32 },
}

impl SignalCommand {
    pub fn parse(line: &str) -> Result<Self> {
        let trimmed = line.trim();
        let mut parts = trimmed.splitn(3, ' ');
        let verb = parts.next().unwrap_or("");
        let conn_id_str = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("");
        let connection_id = conn_id_str.parse::<u64>()?;
        match verb {
            "CONNECTREQUEST" => Ok(Self::ConnectRequest {
                connection_id,
                sdp_offer: rest.to_string(),
            }),
            "CONNECTRESPONSE" => Ok(Self::ConnectResponse {
                connection_id,
                sdp_answer: rest.to_string(),
            }),
            "CANDIDATEADD" => Ok(Self::CandidateAdd {
                connection_id,
                candidate: rest.to_string(),
            }),
            "CONNECTERROR" => Ok(Self::ConnectError {
                connection_id,
                error_code: rest.trim().parse::<i32>().unwrap_or(0),
            }),
            _ => bail!("unknown NetherNet signal verb {verb:?}"),
        }
    }

    pub fn format(&self) -> String {
        match self {
            Self::ConnectRequest {
                connection_id,
                sdp_offer,
            } => format!("CONNECTREQUEST {connection_id} {sdp_offer}"),
            Self::ConnectResponse {
                connection_id,
                sdp_answer,
            } => format!("CONNECTRESPONSE {connection_id} {sdp_answer}"),
            Self::CandidateAdd {
                connection_id,
                candidate,
            } => format!("CANDIDATEADD {connection_id} {candidate}"),
            Self::ConnectError {
                connection_id,
                error_code,
            } => format!("CONNECTERROR {connection_id} {error_code}"),
        }
    }
}

/// One pending or established NetherNet signaling session.
#[derive(Debug, Clone)]
pub struct PendingNetherNetSession {
    pub connection_id: u64,
    pub owner_ip: Option<std::net::IpAddr>,
    pub local_ufrag: String,
    pub local_pwd: String,
    pub remote_candidates: Vec<String>,
    pub created: Instant,
}

const MAX_PENDING_NETHERNET_SESSIONS: usize = 256;
const MAX_REMOTE_CANDIDATES_PER_SESSION: usize = 32;
const MAX_HTTP_SIGNAL_BODY: usize = 131_072;
const MAX_CONCURRENT_SIGNAL_CONNS: usize = 32;
const MAX_IDENTITY_ATTR_B64_LEN: usize = 16_384;
const MAX_RATE_LIMIT_IPS: usize = 16_384;
const SIGNAL_GLOBAL_RATE_PER_SEC: f64 = 200.0;
const SIGNAL_GLOBAL_BURST: f64 = 400.0;
const SIGNAL_PER_IP_RATE_PER_SEC: f64 = 10.0;
const SIGNAL_PER_IP_BURST: f64 = 20.0;

#[derive(Debug, Clone)]
struct SignalTokenBucket {
    tokens: f64,
    capacity: f64,
    refill_per_sec: f64,
    last_refill: Instant,
}

impl SignalTokenBucket {
    fn new(capacity: f64, refill_per_sec: f64, now: Instant) -> Self {
        Self {
            tokens: capacity,
            capacity,
            refill_per_sec,
            last_refill: now,
        }
    }

    fn allow(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last_refill).as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
            self.last_refill = now;
        }
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

struct SignalingRateLimiter {
    global: SignalTokenBucket,
    per_ip: HashMap<IpAddr, SignalTokenBucket>,
}

impl SignalingRateLimiter {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            global: SignalTokenBucket::new(SIGNAL_GLOBAL_BURST, SIGNAL_GLOBAL_RATE_PER_SEC, now),
            per_ip: HashMap::new(),
        }
    }

    fn allow(&mut self, client_ip: IpAddr, now: Instant) -> bool {
        if !self.global.allow(now) {
            return false;
        }
        if !self.per_ip.contains_key(&client_ip) {
            if self.per_ip.len() >= MAX_RATE_LIMIT_IPS {
                self.per_ip.retain(|_, b| {
                    now.saturating_duration_since(b.last_refill) < Duration::from_secs(60)
                });
                if self.per_ip.len() >= MAX_RATE_LIMIT_IPS {
                    return false;
                }
            }
            self.per_ip.insert(
                client_ip,
                SignalTokenBucket::new(SIGNAL_PER_IP_BURST, SIGNAL_PER_IP_RATE_PER_SEC, now),
            );
        }
        self.per_ip
            .get_mut(&client_ip)
            .is_some_and(|b| b.allow(now))
    }
}

/// Load a persistent P-384 ES384 operator identity key from `path` (PKCS#8 PEM or DER), or
/// generate and persist a fresh keypair on first boot so client TOFU pins survive restarts.
/// When `path` is `None` (or blank), returns an ephemeral keypair.
pub fn load_or_create_identity_key(path: Option<&str>) -> Result<SecretKey> {
    let Some(raw_path) = path.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(generate_p384_secret_key());
    };
    let key_path = Path::new(raw_path);
    if key_path.exists() {
        let data = std::fs::read(key_path)
            .with_context(|| format!("failed to read identity key {}", key_path.display()))?;
        let der_bytes = if let Ok(text) = std::str::from_utf8(&data)
            && text.contains("-----BEGIN")
        {
            let b64: String = text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with("-----"))
                .collect();
            STANDARD
                .decode(b64)
                .map_err(|e| anyhow!("invalid PEM base64 in {}: {e}", key_path.display()))?
        } else {
            data
        };
        return SecretKey::from_pkcs8_der(&der_bytes).map_err(|e| {
            anyhow!(
                "failed to decode PKCS#8 P-384 identity key {}: {e}",
                key_path.display()
            )
        });
    }

    let sk = generate_p384_secret_key();
    let pkcs8 = sk
        .to_pkcs8_der()
        .map_err(|e| anyhow!("failed to encode P-384 key to PKCS#8 DER: {e}"))?;
    let pem = encode_pem_block("PRIVATE KEY", pkcs8.as_bytes());

    if let Some(parent) = key_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create directory for identity key {}",
                key_path.display()
            )
        })?;
    }
    std::fs::write(key_path, pem.as_bytes())
        .with_context(|| format!("failed to persist identity key {}", key_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(key_path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(sk)
}

fn encode_pem_block(label: &str, der: &[u8]) -> String {
    let b64 = STANDARD.encode(der);
    let mut out = String::with_capacity(b64.len() + label.len() * 2 + 48);
    out.push_str("-----BEGIN ");
    out.push_str(label);
    out.push_str("-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        if let Ok(line) = std::str::from_utf8(chunk) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str("-----END ");
    out.push_str(label);
    out.push_str("-----\n");
    out
}

/// Construct a `tokio_rustls::TlsAcceptor` from PEM certificate chain and private key files,
/// advertising `http/1.1` ALPN for native HTTPS `/v1/join` signaling.
pub fn build_tls_acceptor(cert_path: &str, key_path: &str) -> Result<TlsAcceptor> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert_path)
        .map_err(|e| anyhow!("failed to open TLS cert PEM {cert_path:?}: {e}"))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| anyhow!("failed to parse TLS cert PEM {cert_path:?}: {e}"))?;
    if certs.is_empty() {
        bail!("TLS certificate PEM {cert_path:?} contains no certificates");
    }
    let key = PrivateKeyDer::from_pem_file(key_path)
        .map_err(|e| anyhow!("failed to load TLS private key PEM {key_path:?}: {e}"))?;

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut server_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| anyhow!("failed to configure TLS protocol versions: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| anyhow!("invalid TLS certificate/key pair: {e}"))?;
    server_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(server_cfg)))
}

fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    }
}

fn ip_matches_rule(ip: IpAddr, rule: &str) -> bool {
    let ip = canonical_ip(ip);
    let rule = rule.trim();
    if rule.is_empty() {
        return false;
    }
    if let Some((net_str, prefix_str)) = rule.split_once('/') {
        let Ok(net_ip) = net_str.trim().parse::<IpAddr>() else {
            return false;
        };
        let Ok(prefix) = prefix_str.trim().parse::<u8>() else {
            return false;
        };
        match (ip, canonical_ip(net_ip)) {
            (IpAddr::V4(a), IpAddr::V4(b)) if prefix <= 32 => {
                let mask = if prefix == 0 {
                    0u32
                } else {
                    !0u32 << (32 - prefix)
                };
                (u32::from(a) & mask) == (u32::from(b) & mask)
            }
            (IpAddr::V6(a), IpAddr::V6(b)) if prefix <= 128 => {
                let mask = if prefix == 0 {
                    0u128
                } else {
                    !0u128 << (128 - prefix)
                };
                (u128::from(a) & mask) == (u128::from(b) & mask)
            }
            _ => false,
        }
    } else {
        rule.parse::<IpAddr>()
            .map(canonical_ip)
            .is_ok_and(|target| target == ip)
    }
}

fn is_trusted_proxy(ip: IpAddr, trusted_proxies: &[String]) -> bool {
    trusted_proxies.iter().any(|rule| ip_matches_rule(ip, rule))
}

/// Resolve the real client IP for rate limiting and ICE ownership binding.
///
/// Honors `X-Forwarded-For` **ONLY** when the direct TCP `peer_ip` matches `trusted_proxies`
/// (exact IP or CIDR). Walks the forwarded chain right-to-left and returns the rightmost
/// untrusted IP so clients behind a reverse proxy cannot spoof arbitrary IPs by prepending
/// fake `X-Forwarded-For` entries.
pub fn resolve_client_ip(
    peer_ip: IpAddr,
    headers: &[(String, String)],
    trusted_proxies: &[String],
) -> IpAddr {
    let peer = canonical_ip(peer_ip);
    if trusted_proxies.is_empty() || !is_trusted_proxy(peer, trusted_proxies) {
        return peer;
    }
    let mut chain: Vec<IpAddr> = Vec::new();
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("x-forwarded-for") {
            for part in v.split(',') {
                if let Ok(parsed) = part.trim().parse::<IpAddr>() {
                    chain.push(canonical_ip(parsed));
                }
            }
        }
    }
    if chain.is_empty() {
        return peer;
    }
    for &hop in chain.iter().rev() {
        if !is_trusted_proxy(hop, trusted_proxies) {
            return hop;
        }
    }
    chain[0]
}

#[derive(Debug, Deserialize)]
struct RemoteIdentityWire {
    assertion: serde_json::Value,
    idp: IdentityProviderWire,
}

#[derive(Debug, Deserialize)]
struct IdentityProviderWire {
    #[serde(default)]
    #[allow(dead_code)]
    domain: String,
    #[serde(default)]
    protocol: String,
}

#[derive(Debug, Deserialize)]
struct IdentityAssertionWire {
    #[serde(default)]
    fingerprints: String,
    #[serde(default)]
    token: String,
}

#[derive(Debug, Deserialize)]
struct IdentityTokenClaims {
    #[serde(default)]
    cpk: serde_json::Value,
    #[serde(default)]
    exp: Option<i64>,
    #[serde(default)]
    nbf: Option<i64>,
}

fn parse_cpk_value(val: &serde_json::Value) -> Result<(VerifyingKey, String)> {
    match val {
        serde_json::Value::String(s) => {
            let vk = decode_spki_key(s)?;
            let pk = p384::PublicKey::from(vk);
            let canonical = encode_spki_b64(&pk)?;
            Ok((vk, canonical))
        }
        serde_json::Value::Object(map) => {
            let kty = map.get("kty").and_then(|v| v.as_str()).unwrap_or("");
            let crv = map.get("crv").and_then(|v| v.as_str()).unwrap_or("");
            if kty != "EC" || crv != "P-384" {
                bail!("unsupported cpk JWK key type/curve: kty={kty:?}, crv={crv:?}");
            }
            let x_str = map
                .get("x")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("cpk JWK missing x coordinate"))?;
            let y_str = map
                .get("y")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("cpk JWK missing y coordinate"))?;
            let x = decode_b64url(x_str)?;
            let y = decode_b64url(y_str)?;
            if x.len() != 48 || y.len() != 48 {
                bail!("invalid P-384 cpk JWK coordinate lengths");
            }
            let mut sec1 = Vec::with_capacity(97);
            sec1.push(0x04);
            sec1.extend_from_slice(&x);
            sec1.extend_from_slice(&y);
            let vk = VerifyingKey::from_sec1_bytes(&sec1)
                .map_err(|e| anyhow!("invalid P-384 cpk JWK point: {e}"))?;
            let pk = p384::PublicKey::from(vk);
            let canonical = encode_spki_b64(&pk)?;
            Ok((vk, canonical))
        }
        _ => bail!("identity token cpk claim must be a base64 SPKI string or P-384 JWK object"),
    }
}

fn build_canonical_fingerprints_json(fps: &[(&str, &str)], uppercase_digest: bool) -> Result<String> {
    let mut fp_json = String::from("{\"fingerprint\":[");
    for (i, (alg, dig)) in fps.iter().enumerate() {
        if i != 0 {
            fp_json.push(',');
        }
        fp_json.push_str("{\"algorithm\":");
        fp_json.push_str(&serde_json::to_string(alg)?);
        fp_json.push_str(",\"digest\":");
        if uppercase_digest {
            fp_json.push_str(&serde_json::to_string(&dig.to_ascii_uppercase())?);
        } else {
            fp_json.push_str(&serde_json::to_string(dig)?);
        }
        fp_json.push('}');
    }
    fp_json.push_str("]}");
    Ok(fp_json)
}

fn parse_identity_assertion(val: &serde_json::Value) -> Result<IdentityAssertionWire> {
    match val {
        serde_json::Value::String(s) => serde_json::from_str::<IdentityAssertionWire>(s)
            .map_err(|e| anyhow!("invalid a=identity assertion JSON string: {e}")),
        serde_json::Value::Object(_) => serde_json::from_value::<IdentityAssertionWire>(val.clone())
            .map_err(|e| anyhow!("invalid a=identity assertion JSON object: {e}")),
        _ => bail!("a=identity assertion must be a JSON string or object"),
    }
}

/// Inspect an inbound SDP offer for an OIDC `a=identity:` token needing JWKS resolution,
/// returning `Some(kid)` if `jwks_cache.get_or_fetch_for_kid` should be consulted first.
fn extract_identity_oidc_kid(sdp_offer: &str) -> Option<String> {
    let id_b64 = sdp_offer
        .lines()
        .find_map(|l| l.trim().strip_prefix("a=identity:"))?
        .trim();
    if id_b64.len() > MAX_IDENTITY_ATTR_B64_LEN {
        return None;
    }
    let raw = decode_b64_any(id_b64).ok()?;
    let wire: RemoteIdentityWire = serde_json::from_slice(&raw).ok()?;
    let assertion = parse_identity_assertion(&wire.assertion).ok()?;
    let (h_b64, _, _) = split_jwt(&assertion.token).ok()?;
    let hdr: JwtHeader = serde_json::from_slice(&decode_b64url(h_b64).ok()?).ok()?;
    if hdr.alg == "RS256" || !hdr.kid.is_empty() {
        Some(hdr.kid)
    } else {
        None
    }
}

/// Cryptographically verify an inbound client SDP offer's `a=identity:<b64>` attribute BEFORE
/// allocating any `str0m::Rtc` peer.
///
/// - Returns `Ok(None)` when the offer contains no `a=identity:` line.
/// - Returns `Ok(Some(VerifiedTransportIdentity))` when `a=identity:` is present and BOTH the
///   identity token (`assertion.token`) and the detached ES384 JWS over the SDP `a=fingerprint:`
///   lines (`assertion.fingerprints`) verify cleanly.
/// - Returns `Err(...)` when `a=identity:` is present but malformed, expired, unsigned, or forged.
pub fn verify_sdp_client_identity(
    sdp_offer: &str,
    jwks: Option<&JwksKeySet>,
    now_secs: i64,
) -> Result<Option<VerifiedTransportIdentity>> {
    let mut identity_lines = sdp_offer
        .lines()
        .filter_map(|l| l.trim().strip_prefix("a=identity:"))
        .map(str::trim);
    let Some(id_b64) = identity_lines.next() else {
        return Ok(None);
    };
    if identity_lines.next().is_some() {
        bail!("multiple a=identity attributes in SDP offer");
    }
    if id_b64.is_empty() || id_b64.len() > MAX_IDENTITY_ATTR_B64_LEN {
        bail!("invalid a=identity base64 length");
    }

    let raw = decode_b64_any(id_b64)
        .map_err(|e| anyhow!("invalid base64 in SDP a=identity: {e}"))?;
    let wire: RemoteIdentityWire = serde_json::from_slice(&raw)
        .map_err(|e| anyhow!("invalid JSON in SDP a=identity: {e}"))?;
    if wire.idp.protocol != "default" {
        bail!(
            "unsupported a=identity idp.protocol {:?} (expected \"default\")",
            wire.idp.protocol
        );
    }

    let assertion = parse_identity_assertion(&wire.assertion)?;
    if assertion.token.is_empty() || assertion.fingerprints.is_empty() {
        bail!("a=identity assertion missing token or fingerprints");
    }

    // 1. Verify assertion.token (either Mojang OIDC RS256/ES384 via JWKS or self-signed ES384).
    let (tok_h_b64, tok_p_b64, tok_s_b64) = split_jwt(&assertion.token)?;
    if tok_s_b64.is_empty() {
        bail!("unsigned a=identity token rejected");
    }
    let tok_hdr: JwtHeader = serde_json::from_slice(&decode_b64url(tok_h_b64)?)
        .map_err(|e| anyhow!("invalid a=identity token JWT header: {e}"))?;

    let (cpk_vk, cpk_spki_b64, xuid) = if tok_hdr.alg == "RS256"
        || (tok_hdr.alg == "ES384" && !tok_hdr.kid.is_empty() && jwks.is_some())
    {
        let ks = jwks.ok_or_else(|| {
            anyhow!("OIDC a=identity token requires JWKS key set for verification")
        })?;
        let (_xname, xid, cpk_raw) = verify_oidc_multiplayer_token(&assertion.token, ks, now_secs)?;
        let vk = decode_spki_key(&cpk_raw)?;
        let canonical = encode_spki_b64(&p384::PublicKey::from(vk))?;
        (vk, canonical, xid)
    } else if tok_hdr.alg == "ES384" {
        let payload_bytes = decode_b64url(tok_p_b64)?;
        let claims: IdentityTokenClaims = serde_json::from_slice(&payload_bytes)
            .map_err(|e| anyhow!("invalid a=identity token claims JSON: {e}"))?;
        check_timestamps(claims.exp, claims.nbf, now_secs)?;
        let (vk, canonical) = parse_cpk_value(&claims.cpk)?;
        if !tok_hdr.x5u.is_empty() {
            let x5u_vk = decode_spki_key(&tok_hdr.x5u)?;
            if x5u_vk != vk {
                bail!("a=identity token header x5u does not match cpk claim");
            }
        }
        let sig_bytes = decode_b64url(tok_s_b64)?;
        let sig = Signature::from_slice(&sig_bytes)
            .or_else(|_| Signature::from_der(&sig_bytes))
            .map_err(|e| anyhow!("invalid ES384 signature encoding in a=identity token: {e}"))?;
        let signing_input = format!("{tok_h_b64}.{tok_p_b64}");
        vk.verify(signing_input.as_bytes(), &sig)
            .map_err(|_| anyhow!("a=identity self-signed ES384 token signature verification failed"))?;
        (vk, canonical, String::new())
    } else {
        bail!("unsupported a=identity token algorithm {:?}", tok_hdr.alg);
    };

    // 2. Collect SDP DTLS a=fingerprint lines and verify detached ES384 JWS over them.
    let mut fps: Vec<(&str, &str)> = Vec::new();
    for line in sdp_offer.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("a=fingerprint:")
            && let Some((alg, digest)) = rest.split_once(' ')
        {
            fps.push((alg.trim(), digest.trim()));
        }
    }
    if fps.is_empty() {
        bail!("SDP offer with a=identity is missing a=fingerprint lines");
    }

    let (fp_h_b64, fp_p_b64, fp_s_b64) = split_jwt(&assertion.fingerprints)?;
    if !fp_p_b64.is_empty() {
        bail!("a=identity fingerprints JWS must be detached (empty payload segment)");
    }
    if fp_s_b64.is_empty() {
        bail!("a=identity fingerprints JWS missing signature");
    }
    let fp_hdr: JwtHeader = serde_json::from_slice(&decode_b64url(fp_h_b64)?)
        .map_err(|e| anyhow!("invalid a=identity fingerprints JWS header: {e}"))?;
    if fp_hdr.alg != "ES384" {
        bail!(
            "unsupported a=identity fingerprints algorithm {:?} (expected ES384)",
            fp_hdr.alg
        );
    }
    let fp_sig_bytes = decode_b64url(fp_s_b64)?;
    let fp_sig = Signature::from_slice(&fp_sig_bytes)
        .or_else(|_| Signature::from_der(&fp_sig_bytes))
        .map_err(|e| anyhow!("invalid ES384 signature encoding in a=identity fingerprints: {e}"))?;

    let fp_json_exact = build_canonical_fingerprints_json(&fps, false)?;
    let signing_exact = format!(
        "{fp_h_b64}.{}",
        URL_SAFE_NO_PAD.encode(fp_json_exact.as_bytes())
    );
    let exact_ok = cpk_vk.verify(signing_exact.as_bytes(), &fp_sig).is_ok();
    if !exact_ok {
        let fp_json_upper = build_canonical_fingerprints_json(&fps, true)?;
        let signing_upper = format!(
            "{fp_h_b64}.{}",
            URL_SAFE_NO_PAD.encode(fp_json_upper.as_bytes())
        );
        cpk_vk
            .verify(signing_upper.as_bytes(), &fp_sig)
            .map_err(|_| anyhow!("a=identity fingerprints detached JWS signature mismatch"))?;
    }

    Ok(Some(VerifiedTransportIdentity {
        cpk_spki_b64,
        xuid,
    }))
}

#[derive(Debug)]
enum JoinOfferError {
    RateLimited,
    Unauthorized(String),
    Internal(String),
}

/// Shared NetherNet signaling registry backed by [`NetherNetMediaHub`] (`str0m`).
pub struct SignalingState {
    pub cfg: Arc<GeyserConfig>,
    pub server_guid: u64,
    pub udp_port: u16,
    pub online_players: Arc<AtomicU32>,
    pub fingerprint_sha256: String,
    pub identity_key: SecretKey,
    pub jwks_cache: Arc<JwksCache>,
    pub media_hub: Option<Arc<NetherNetMediaHub>>,
    pub sessions: Mutex<HashMap<u64, PendingNetherNetSession>>,
    rate_limiter: Mutex<SignalingRateLimiter>,
}

impl SignalingState {
    pub fn new(
        cfg: Arc<GeyserConfig>,
        server_guid: u64,
        udp_port: u16,
        online_players: Arc<AtomicU32>,
        media_hub: Option<Arc<NetherNetMediaHub>>,
    ) -> Self {
        let mut raw = [0u8; 32];
        rand::rng().fill_bytes(&mut raw);
        let fp = raw
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        let identity_key = match load_or_create_identity_key(
            cfg.signaling.identity_key_path.as_deref(),
        ) {
            Ok(sk) => sk,
            Err(err) => {
                tracing::error!(
                    path = ?cfg.signaling.identity_key_path,
                    err = %err,
                    "failed to load/persist NetherNet ES384 identity key; falling back to ephemeral key"
                );
                generate_p384_secret_key()
            }
        };
        Self {
            cfg,
            server_guid,
            udp_port,
            online_players,
            fingerprint_sha256: fp,
            identity_key,
            jwks_cache: Arc::new(JwksCache::default()),
            media_hub,
            sessions: Mutex::new(HashMap::new()),
            rate_limiter: Mutex::new(SignalingRateLimiter::new()),
        }
    }

    /// Override the [`JwksCache`] used for OIDC `a=identity:` verification (useful for tests or
    /// custom disk-cache paths).
    pub fn with_jwks_cache(mut self, jwks_cache: Arc<JwksCache>) -> Self {
        self.jwks_cache = jwks_cache;
        self
    }

    fn check_rate_limit(&self, client_ip: IpAddr) -> bool {
        self.rate_limiter.lock().allow(client_ip, Instant::now())
    }

    fn enforce_client_identity(
        &self,
        sdp_offer: &str,
        jwks: Option<&JwksKeySet>,
    ) -> std::result::Result<Option<VerifiedTransportIdentity>, JoinOfferError> {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        match verify_sdp_client_identity(sdp_offer, jwks, now_secs) {
            Ok(Some(verified)) => Ok(Some(verified)),
            Ok(None) => {
                if self.cfg.signaling.require_client_identity {
                    Err(JoinOfferError::Unauthorized(
                        "missing required SDP a=identity attribute".to_string(),
                    ))
                } else {
                    Ok(None)
                }
            }
            Err(err) => Err(JoinOfferError::Unauthorized(format!(
                "invalid SDP a=identity attribute: {err}"
            ))),
        }
    }

    /// Build the Mojang Bedrock `1.26.65+` (`GET /v1/join`) status JSON payload.
    pub fn endpoint_status_json(&self) -> String {
        let online = self.online_players.load(Ordering::Relaxed);
        serde_json::json!({
            "name": self.cfg.motd_line1.replace(';', " "),
            "protocol": self.cfg.protocol_version,
            "version": self.cfg.game_version,
            "level": self.cfg.motd_line2.replace(';', " "),
            "players": online,
            "maxPlayers": self.cfg.max_players,
            "gameType": 0,
        })
        .to_string()
    }

    /// Sign the DTLS `a=fingerprint:` lines in `sdp_answer` with this server's P-384 identity key
    /// and insert the `a=identity:<base64>` session attribute required by Bedrock `26.40+`/`1.26.65+`.
    pub fn sign_sdp_answer_with_identity(&self, sdp_answer: &str) -> Result<String> {
        let mut fps: Vec<(&str, &str)> = Vec::new();
        for line in sdp_answer.lines() {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix("a=fingerprint:")
                && let Some((alg, digest)) = rest.split_once(' ')
            {
                fps.push((alg.trim(), digest.trim()));
            }
        }
        if fps.is_empty() {
            return Ok(sdp_answer.to_string());
        }

        // Canonical JSON fingerprint payload: {"fingerprint":[{"algorithm":"sha-256","digest":"..."}]}
        let mut fp_json = String::from("{\"fingerprint\":[");
        for (i, (alg, dig)) in fps.iter().enumerate() {
            if i != 0 {
                fp_json.push(',');
            }
            fp_json.push_str("{\"algorithm\":");
            fp_json.push_str(&serde_json::to_string(alg)?);
            fp_json.push_str(",\"digest\":");
            fp_json.push_str(&serde_json::to_string(dig)?);
            fp_json.push('}');
        }
        fp_json.push_str("]}");

        let signing_key = SigningKey::from(&self.identity_key);
        let pub_key = self.identity_key.public_key();
        let x5u = encode_spki_b64(&pub_key)?;
        let point = pub_key.to_sec1_point(false);
        let x_b64 = URL_SAFE_NO_PAD.encode(
            point
                .x()
                .ok_or_else(|| anyhow!("P-384 public key missing x coordinate"))?,
        );
        let y_b64 = URL_SAFE_NO_PAD.encode(
            point
                .y()
                .ok_or_else(|| anyhow!("P-384 public key missing y coordinate"))?,
        );

        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);

        // 1. Self-signed server identity ES384 JWT (JWK `cpk` claim + `x5u` header)
        let tok_hdr = serde_json::json!({ "alg": "ES384", "x5u": x5u }).to_string();
        let tok_claims = serde_json::json!({
            "exp": now_secs + 60,
            "iat": now_secs,
            "cpk": {
                "kty": "EC",
                "crv": "P-384",
                "x": x_b64,
                "y": y_b64,
            }
        })
        .to_string();
        let tok_signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(tok_hdr.as_bytes()),
            URL_SAFE_NO_PAD.encode(tok_claims.as_bytes())
        );
        let tok_sig: Signature = signing_key.sign(tok_signing_input.as_bytes());
        let token_jwt = format!(
            "{tok_signing_input}.{}",
            URL_SAFE_NO_PAD.encode(tok_sig.to_bytes())
        );

        // 2. Detached ES384 JWS over canonical `fp_json` (`<hdr_b64>..<sig_b64>`)
        let fp_hdr_b64 = URL_SAFE_NO_PAD.encode(b"{\"alg\":\"ES384\"}");
        let fp_payload_b64 = URL_SAFE_NO_PAD.encode(fp_json.as_bytes());
        let fp_signing_input = format!("{fp_hdr_b64}.{fp_payload_b64}");
        let fp_sig: Signature = signing_key.sign(fp_signing_input.as_bytes());
        let detached_jws = format!(
            "{fp_hdr_b64}..{}",
            URL_SAFE_NO_PAD.encode(fp_sig.to_bytes())
        );

        // 3. Wrap into RemoteIdentity (`assertion` serialized as a JSON string!) and base64-encode
        let assertion_str = serde_json::json!({
            "fingerprints": detached_jws,
            "token": token_jwt,
        })
        .to_string();
        let remote_identity = serde_json::json!({
            "assertion": assertion_str,
            "idp": {
                "domain": "self",
                "protocol": "default",
            }
        })
        .to_string();
        let identity_b64 = STANDARD.encode(remote_identity.as_bytes());

        // Insert `a=identity:<b64>` at session level (right before the first `m=` media line).
        let mut out = String::with_capacity(sdp_answer.len() + identity_b64.len() + 32);
        let mut inserted = false;
        for line in sdp_answer.lines() {
            let l = line.trim_end_matches('\r');
            if l.is_empty() {
                continue;
            }
            if !inserted && l.starts_with("m=") {
                out.push_str("a=identity:");
                out.push_str(&identity_b64);
                out.push_str("\r\n");
                inserted = true;
            }
            out.push_str(l);
            out.push_str("\r\n");
        }
        if !inserted {
            out.push_str("a=identity:");
            out.push_str(&identity_b64);
            out.push_str("\r\n");
        }
        Ok(out)
    }

    /// Handle an HTTP `POST /v1/join/{networkID}` raw SDP offer from a retail Bedrock client.
    pub fn handle_http_join_offer(
        &self,
        network_id: u64,
        sdp_offer: &str,
        peer_ip: std::net::IpAddr,
    ) -> Result<String> {
        let cached_jwks = self.jwks_cache.get_cached_stale();
        self.handle_http_join_offer_checked(network_id, sdp_offer, peer_ip, cached_jwks.as_ref())
            .map_err(|e| match e {
                JoinOfferError::RateLimited => anyhow!("rate limit exceeded"),
                JoinOfferError::Unauthorized(msg) => anyhow!("unauthorized: {msg}"),
                JoinOfferError::Internal(msg) => anyhow!("{msg}"),
            })
    }

    fn handle_http_join_offer_checked(
        &self,
        _network_id: u64,
        sdp_offer: &str,
        client_ip: std::net::IpAddr,
        jwks: Option<&JwksKeySet>,
    ) -> std::result::Result<String, JoinOfferError> {
        if !self.check_rate_limit(client_ip) {
            return Err(JoinOfferError::RateLimited);
        }
        let verified_id = self.enforce_client_identity(sdp_offer, jwks)?;
        let Some(hub) = &self.media_hub else {
            return Err(JoinOfferError::Internal(
                "NetherNet WebRTC media hub is not enabled".to_string(),
            ));
        };
        let conn_id = rand::rng().next_u64() | 1;
        let raw_answer = hub
            .accept_offer_with_identity(conn_id, sdp_offer, Some(client_ip), verified_id)
            .map_err(|e| JoinOfferError::Internal(e.to_string()))?;
        self.sign_sdp_answer_with_identity(&raw_answer)
            .map_err(|e| JoinOfferError::Internal(e.to_string()))
    }

    /// Process a NetherNet signaling message (unbound peer IP helper for direct tests).
    pub fn handle_signal(&self, cmd: SignalCommand) -> Option<SignalCommand> {
        self.handle_signal_from(cmd, None)
    }

    /// Process a NetherNet signaling message originating from `peer_ip`, binding each
    /// `connection_id` to its creator IP to prevent cross-IP hijacking or forced disconnects.
    pub fn handle_signal_from(
        &self,
        cmd: SignalCommand,
        peer_ip: Option<std::net::IpAddr>,
    ) -> Option<SignalCommand> {
        let cached_jwks = self.jwks_cache.get_cached_stale();
        self.handle_signal_checked(cmd, peer_ip, cached_jwks.as_ref())
            .ok()
            .flatten()
    }

    fn handle_signal_checked(
        &self,
        cmd: SignalCommand,
        peer_ip: Option<std::net::IpAddr>,
        jwks: Option<&JwksKeySet>,
    ) -> std::result::Result<Option<SignalCommand>, JoinOfferError> {
        match cmd {
            SignalCommand::ConnectRequest {
                connection_id,
                sdp_offer,
            } => {
                if let Some(ip) = peer_ip
                    && !self.check_rate_limit(ip)
                {
                    return Err(JoinOfferError::RateLimited);
                }
                let verified_id = self.enforce_client_identity(&sdp_offer, jwks)?;

                // Reject hijacking an active session owned by a different IP.
                {
                    let mut guard = self.sessions.lock();
                    guard.retain(|_, s| s.created.elapsed().as_secs() < 60);
                    if let Some(existing) = guard.get(&connection_id)
                        && existing.owner_ip.is_some()
                        && existing.owner_ip != peer_ip
                    {
                        return Ok(None);
                    }
                    if !guard.contains_key(&connection_id)
                        && guard.len() >= MAX_PENDING_NETHERNET_SESSIONS
                    {
                        return Ok(None);
                    }
                }
                // Prefer real str0m WebRTC SDP Answer whenever the offer is a valid WebRTC SDP.
                if let Some(hub) = &self.media_hub {
                    match hub.accept_offer_with_identity(
                        connection_id,
                        &sdp_offer,
                        peer_ip,
                        verified_id,
                    ) {
                        Ok(sdp_answer) => {
                            return Ok(Some(SignalCommand::ConnectResponse {
                                connection_id,
                                sdp_answer,
                            }));
                        }
                        Err(err) => {
                            tracing::warn!(
                                conn_id = connection_id,
                                err = %err,
                                "str0m accept_offer failed; falling back to diagnostic SDP answer"
                            );
                        }
                    }
                }

                // Fallback synthetic SDP Answer (for minimal/probe offers without full media lines).
                let ufrag = random_ice_token(8);
                let pwd = random_ice_token(24);
                let mut candidates_sdp = String::new();
                let addrs: Vec<String> = if self.cfg.signaling.advertise_addresses.is_empty() {
                    vec!["127.0.0.1".to_string()]
                } else {
                    self.cfg.signaling.advertise_addresses.clone()
                };
                for (idx, ip) in addrs.iter().enumerate() {
                    candidates_sdp.push_str(&format!(
                        "a=candidate:{} 1 udp 2122260223 {ip} {} typ host\r\n",
                        idx + 1,
                        self.udp_port
                    ));
                }
                let sdp_answer = format!(
                    "v=0\r\n\
                     o=- {connection_id} 2 IN IP4 127.0.0.1\r\n\
                     s=-\r\n\
                     t=0 0\r\n\
                     a=group:BUNDLE 0\r\n\
                     m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n\
                     c=IN IP4 0.0.0.0\r\n\
                     a=ice-ufrag:{ufrag}\r\n\
                     a=ice-pwd:{pwd}\r\n\
                     a=ice-options:trickle\r\n\
                     a=fingerprint:sha-256 {}\r\n\
                     a=setup:passive\r\n\
                     a=mid:0\r\n\
                     a=sctp-port:5000\r\n\
                     a=max-message-size:262144\r\n\
                     {candidates_sdp}",
                    self.fingerprint_sha256
                );
                let mut guard = self.sessions.lock();
                guard.retain(|_, s| s.created.elapsed().as_secs() < 60);
                if !guard.contains_key(&connection_id)
                    && guard.len() >= MAX_PENDING_NETHERNET_SESSIONS
                {
                    return Ok(None);
                }
                guard.insert(
                    connection_id,
                    PendingNetherNetSession {
                        connection_id,
                        owner_ip: peer_ip,
                        local_ufrag: ufrag,
                        local_pwd: pwd,
                        remote_candidates: Vec::new(),
                        created: Instant::now(),
                    },
                );
                Ok(Some(SignalCommand::ConnectResponse {
                    connection_id,
                    sdp_answer,
                }))
            }
            SignalCommand::CandidateAdd {
                connection_id,
                candidate,
            } => {
                if let Some(hub) = &self.media_hub {
                    hub.add_candidate_from(connection_id, &candidate, peer_ip);
                }
                if let Some(sess) = self.sessions.lock().get_mut(&connection_id)
                    && (sess.owner_ip.is_none() || sess.owner_ip == peer_ip)
                    && sess.remote_candidates.len() < MAX_REMOTE_CANDIDATES_PER_SESSION
                {
                    sess.remote_candidates.push(candidate);
                }
                Ok(None)
            }
            SignalCommand::ConnectError { connection_id, .. } => {
                if let Some(hub) = &self.media_hub {
                    hub.close_session_from(connection_id, peer_ip);
                }
                let mut guard = self.sessions.lock();
                if guard
                    .get(&connection_id)
                    .is_some_and(|s| s.owner_ip.is_none() || s.owner_ip == peer_ip)
                {
                    guard.remove(&connection_id);
                }
                Ok(None)
            }
            SignalCommand::ConnectResponse { .. } => Ok(None),
        }
    }
}

fn random_ice_token(len: usize) -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut bytes = vec![0u8; len];
    rand::rng().fill_bytes(&mut bytes);
    bytes
        .into_iter()
        .map(|b| CHARS[(b as usize) % CHARS.len()] as char)
        .collect()
}

/// Spawn the built-in NetherNet HTTP/HTTPS signaling TCP listener.
///
/// When both `signaling.tls_cert` and `signaling.tls_key` are configured, seamlessly accepts
/// TLS 1.2/1.3 (`0x16` ClientHello) connections via `tokio-rustls` with `http/1.1` ALPN while
/// still permitting plaintext HTTP requests on the same listener.
pub async fn spawn_nethernet_signaling(
    state: Arc<SignalingState>,
    bind_addr: SocketAddr,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let tls_acceptor = match (
        state.cfg.signaling.tls_cert.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        state.cfg.signaling.tls_key.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(cert), Some(key)) => Some(build_tls_acceptor(cert, key)?),
        (None, None) => None,
        _ => bail!("both signaling.tls-cert and signaling.tls-key must be set together"),
    };

    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;

    tracing::info!(
        bind = %local_addr,
        mode = %state.cfg.signaling.mode,
        tls = tls_acceptor.is_some(),
        require_client_identity = state.cfg.signaling.require_client_identity,
        "beichen-geyser NetherNet builtin signaling TCP listener started"
    );

    let conn_sem = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_SIGNAL_CONNS));
    let handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    let Ok((stream, peer)) = accepted else { continue };
                    let Ok(permit) = conn_sem.clone().try_acquire_owned() else {
                        continue;
                    };
                    let st = Arc::clone(&state);
                    let acceptor = tls_acceptor.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let _ = handle_http_signal_conn(stream, peer.ip(), st, acceptor).await;
                    });
                }
            }
        }
    });

    Ok((local_addr, handle))
}

async fn handle_http_signal_conn(
    stream: TcpStream,
    peer_ip: std::net::IpAddr,
    state: Arc<SignalingState>,
    tls_acceptor: Option<TlsAcceptor>,
) -> Result<()> {
    if let Some(acceptor) = tls_acceptor {
        let mut first = [0u8; 1];
        let n = tokio::time::timeout(Duration::from_secs(5), stream.peek(&mut first)).await??;
        if n == 0 {
            return Ok(());
        }
        if first[0] == 0x16 {
            let tls_stream =
                tokio::time::timeout(Duration::from_secs(5), acceptor.accept(stream)).await??;
            return handle_http_signal_io(tls_stream, peer_ip, state, true).await;
        }
    }
    handle_http_signal_io(stream, peer_ip, state, false).await
}

async fn handle_http_signal_io<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    peer_ip: std::net::IpAddr,
    state: Arc<SignalingState>,
    is_tls: bool,
) -> Result<()> {
    let mut buf = vec![0u8; MAX_HTTP_SIGNAL_BODY];
    let mut total = 0usize;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);

    // Read until full HTTP headers have arrived (fast-fail on TLS ClientHello 0x16 when TLS
    // is not configured so Bedrock clients fall back from https:// to http:// without a 5s stall).
    let (header_end, content_len, is_chunked, expects_continue, parsed_headers) = loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() || total >= buf.len() {
            return Ok(());
        }
        let n = tokio::time::timeout(rem, stream.read(&mut buf[total..])).await??;
        if n == 0 {
            if total == 0 {
                return Ok(());
            }
            break (total, 0, false, false, Vec::new());
        }
        total += n;
        if !is_tls && buf[0] == 0x16 {
            tracing::debug!(peer = %peer_ip, "rejecting TLS probe on plain HTTP NetherNet signaling port");
            return Ok(());
        }
        if let Some(pos) = find_header_end(&buf[..total]) {
            let hdrs = String::from_utf8_lossy(&buf[..pos]);
            let mut cl = 0usize;
            let mut chunked = false;
            let mut expect_100 = false;
            let mut hdr_pairs: Vec<(String, String)> = Vec::new();
            for l in hdrs.lines().skip(1) {
                if let Some((k, v)) = l.split_once(':') {
                    let k = k.trim();
                    let v = v.trim();
                    if k.eq_ignore_ascii_case("content-length") {
                        cl = v.parse::<usize>().unwrap_or(0);
                    } else if k.eq_ignore_ascii_case("transfer-encoding")
                        && v.to_ascii_lowercase().contains("chunked")
                    {
                        chunked = true;
                    } else if k.eq_ignore_ascii_case("expect")
                        && v.to_ascii_lowercase().contains("100-continue")
                    {
                        expect_100 = true;
                    }
                    hdr_pairs.push((k.to_string(), v.to_string()));
                }
            }
            break (pos + 4, cl, chunked, expect_100, hdr_pairs);
        }
    };

    if expects_continue {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await;
    }

    let body_bytes: Vec<u8> = if is_chunked {
        loop {
            if let Some(decoded) = try_decode_chunked(&buf[header_end.min(total)..total]) {
                break decoded;
            }
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() || total >= buf.len() {
                break Vec::new();
            }
            let n = tokio::time::timeout(rem, stream.read(&mut buf[total..])).await??;
            if n == 0 {
                break Vec::new();
            }
            total += n;
        }
    } else {
        let Some(expected_total) = header_end.checked_add(content_len) else {
            let resp = "HTTP/1.1 413 Payload Too Large\r\nContent-Type: text/plain\r\nContent-Length: 17\r\nConnection: close\r\n\r\npayload too large";
            let _ = stream.write_all(resp.as_bytes()).await;
            return Ok(());
        };
        if content_len > MAX_HTTP_SIGNAL_BODY || expected_total > buf.len() {
            let resp = "HTTP/1.1 413 Payload Too Large\r\nContent-Type: text/plain\r\nContent-Length: 17\r\nConnection: close\r\n\r\npayload too large";
            let _ = stream.write_all(resp.as_bytes()).await;
            return Ok(());
        }
        while total < expected_total {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            let n = tokio::time::timeout(rem, stream.read(&mut buf[total..expected_total])).await??;
            if n == 0 {
                break;
            }
            total += n;
        }
        buf[header_end.min(total)..total].to_vec()
    };

    let client_ip = resolve_client_ip(peer_ip, &parsed_headers, &state.cfg.signaling.trusted_proxies);

    let hdrs_str = String::from_utf8_lossy(&buf[..header_end.min(total)]);
    let first_line = hdrs_str.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let raw_target = parts.next().unwrap_or("/");
    let path = raw_target.split('?').next().unwrap_or(raw_target);

    let (status, content_type, body) = if method.eq_ignore_ascii_case("GET")
        && (path == "/v1/join" || path == "/v1/join/")
    {
        ("200 OK", "application/json", state.endpoint_status_json())
    } else if method.eq_ignore_ascii_case("POST")
        && let Some(net_id_str) = path.strip_prefix("/v1/join/")
    {
        let net_id_str = net_id_str.trim_end_matches('/');
        if let Ok(net_id) = net_id_str.parse::<u64>() {
            let offer_sdp = String::from_utf8_lossy(&body_bytes).to_string();
            if offer_sdp.trim().is_empty() {
                (
                    "400 Bad Request",
                    "text/plain",
                    "Missing SDP offer in request body".to_string(),
                )
            } else {
                let jwks = if let Some(kid) = extract_identity_oidc_kid(&offer_sdp) {
                    state.jwks_cache.get_or_fetch_for_kid(&kid).await.ok()
                } else {
                    state.jwks_cache.get_cached_stale()
                };
                match state.handle_http_join_offer_checked(
                    net_id,
                    &offer_sdp,
                    client_ip,
                    jwks.as_ref(),
                ) {
                    Ok(answer_sdp) => ("200 OK", "application/sdp", answer_sdp),
                    Err(JoinOfferError::RateLimited) => (
                        "429 Too Many Requests",
                        "text/plain",
                        "Too Many Requests".to_string(),
                    ),
                    Err(JoinOfferError::Unauthorized(msg)) => {
                        tracing::warn!(
                            peer = %client_ip,
                            network_id = net_id,
                            err = %msg,
                            "NetherNet POST /v1/join rejected client identity pre-str0m"
                        );
                        ("401 Unauthorized", "text/plain", msg)
                    }
                    Err(JoinOfferError::Internal(e)) => {
                        tracing::warn!(
                            peer = %client_ip,
                            network_id = net_id,
                            err = %e,
                            "NetherNet POST /v1/join offer negotiation failed"
                        );
                        (
                            "500 Internal Server Error",
                            "text/plain",
                            format!("negotiation failed: {e}"),
                        )
                    }
                }
            }
        } else {
            (
                "400 Bad Request",
                "text/plain",
                "Network ID must be uint64".to_string(),
            )
        }
    } else if method.eq_ignore_ascii_case("POST") {
        let req_body = String::from_utf8_lossy(&body_bytes).trim().to_string();
        match SignalCommand::parse(&req_body) {
            Ok(cmd) => {
                let jwks = if let SignalCommand::ConnectRequest { ref sdp_offer, .. } = cmd {
                    if let Some(kid) = extract_identity_oidc_kid(sdp_offer) {
                        state.jwks_cache.get_or_fetch_for_kid(&kid).await.ok()
                    } else {
                        state.jwks_cache.get_cached_stale()
                    }
                } else {
                    None
                };
                match state.handle_signal_checked(cmd, Some(client_ip), jwks.as_ref()) {
                    Ok(Some(resp)) => ("200 OK", "text/plain; charset=utf-8", resp.format()),
                    Ok(None) => ("204 No Content", "text/plain; charset=utf-8", String::new()),
                    Err(JoinOfferError::RateLimited) => (
                        "429 Too Many Requests",
                        "text/plain; charset=utf-8",
                        "Too Many Requests".to_string(),
                    ),
                    Err(JoinOfferError::Unauthorized(msg)) => {
                        ("401 Unauthorized", "text/plain; charset=utf-8", msg)
                    }
                    Err(JoinOfferError::Internal(msg)) => {
                        ("500 Internal Server Error", "text/plain; charset=utf-8", msg)
                    }
                }
            }
            Err(e) => ("400 Bad Request", "text/plain; charset=utf-8", e.to_string()),
        }
    } else if path == "/" || path == "/status" {
        let online = state.online_players.load(Ordering::Relaxed);
        let motd = format_bedrock_motd(&state.cfg, state.server_guid, online, state.udp_port);
        let json = serde_json::json!({
            "transport": "nethernet",
            "signaling": state.cfg.signaling.mode,
            "server_guid": state.server_guid,
            "protocol": state.cfg.protocol_version,
            "version": state.cfg.game_version,
            "motd": motd,
            "online_players": online,
            "max_players": state.cfg.max_players,
            "udp_port": state.udp_port,
        })
        .to_string();
        ("200 OK", "application/json", json)
    } else {
        ("404 Not Found", "text/plain", "Not Found".to_string())
    };

    tracing::info!(
        peer = %client_ip,
        tls = is_tls,
        method = method,
        path = path,
        req_bytes = body_bytes.len(),
        status = status,
        resp_bytes = body.len(),
        "NetherNet HTTP signaling"
    );

    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    let _ = stream.shutdown().await;
    Ok(())
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn try_decode_chunked(raw: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0usize;
    let mut out = Vec::new();
    loop {
        let rest = raw.get(pos..)?;
        let line_end = rest.windows(2).position(|w| w == b"\r\n")?;
        let size_str = std::str::from_utf8(&rest[..line_end]).ok()?;
        let size_hex = size_str.split(';').next()?.trim();
        let chunk_len = usize::from_str_radix(size_hex, 16).ok()?;
        pos += line_end + 2;
        if chunk_len == 0 {
            if raw.get(pos..pos + 2) == Some(b"\r\n") {
                return Some(out);
            }
            return None;
        }
        let data_end = pos.checked_add(chunk_len)?;
        if raw.len() < data_end + 2 {
            return None;
        }
        out.extend_from_slice(&raw[pos..data_end]);
        pos = data_end + 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::verify_es384_jwt;
    use std::net::Ipv4Addr;

    #[test]
    fn signs_sdp_answer_with_verifiable_bedrock_nethernet_identity() {
        let state = SignalingState::new(
            Arc::new(GeyserConfig::default()),
            12345,
            19132,
            Arc::new(AtomicU32::new(0)),
            None,
        );
        let sample_sdp = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=fingerprint:sha-256 AA:BB:CC:DD\r\n";
        let signed = state.sign_sdp_answer_with_identity(sample_sdp).unwrap();
        let id_line = signed
            .lines()
            .find_map(|l| l.strip_prefix("a=identity:"))
            .expect("a=identity attribute present");
        let raw_json = STANDARD.decode(id_line.trim()).expect("valid base64");
        let parsed: serde_json::Value = serde_json::from_slice(&raw_json).expect("valid json");
        assert_eq!(parsed["idp"]["domain"], "self");
        assert_eq!(parsed["idp"]["protocol"], "default");
        let assertion_str = parsed["assertion"].as_str().expect("assertion is JSON string");
        let assertion: serde_json::Value = serde_json::from_str(assertion_str).unwrap();
        let token = assertion["token"].as_str().unwrap();
        let fp_jws = assertion["fingerprints"].as_str().unwrap();
        assert!(fp_jws.contains(".."), "fingerprints must be detached JWS");

        // Verify self-signed ES384 JWT against server's own public key
        let spki = encode_spki_b64(&state.identity_key.public_key()).unwrap();
        let (_hdr, claims_bytes) = verify_es384_jwt(token, Some(&spki)).unwrap();
        let claims: serde_json::Value = serde_json::from_slice(&claims_bytes).unwrap();
        assert_eq!(claims["cpk"]["kty"], "EC");
        assert_eq!(claims["cpk"]["crv"], "P-384");
    }

    #[test]
    fn persistent_es384_keypair_save_and_reload_preserves_pubkey_and_verifiable_identity() {
        let key_path = std::env::temp_dir().join(format!(
            "beichen-es384-id-{}.pem",
            uuid::Uuid::new_v4()
        ));
        let path_str = key_path.to_str().unwrap();

        let sk1 = load_or_create_identity_key(Some(path_str)).expect("create key");
        let sk2 = load_or_create_identity_key(Some(path_str)).expect("reload key");
        let spki1 = encode_spki_b64(&sk1.public_key()).unwrap();
        let spki2 = encode_spki_b64(&sk2.public_key()).unwrap();
        assert_eq!(
            spki1, spki2,
            "reloaded ES384 keypair must produce identical SPKI public key"
        );

        let mut cfg = GeyserConfig::default();
        cfg.signaling.identity_key_path = Some(path_str.to_string());
        let cfg = Arc::new(cfg);

        let s1 = SignalingState::new(Arc::clone(&cfg), 1, 19132, Arc::new(AtomicU32::new(0)), None);
        let s2 = SignalingState::new(Arc::clone(&cfg), 1, 19132, Arc::new(AtomicU32::new(0)), None);
        assert_eq!(
            encode_spki_b64(&s1.identity_key.public_key()).unwrap(),
            spki1
        );
        assert_eq!(
            encode_spki_b64(&s2.identity_key.public_key()).unwrap(),
            spki1
        );

        let sample_sdp = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=fingerprint:sha-256 AA:BB:CC:DD\r\n";
        let signed = s2.sign_sdp_answer_with_identity(sample_sdp).unwrap();
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let verified = verify_sdp_client_identity(&signed, None, now_secs)
            .expect("signed SDP must verify cleanly")
            .expect("a=identity must be extracted");
        assert_eq!(verified.cpk_spki_b64, spki1);

        let _ = std::fs::remove_file(&key_path);
    }

    #[test]
    fn trusted_proxies_honors_xff_only_from_trusted_peers() {
        let trusted = vec!["127.0.0.1".to_string(), "10.0.0.0/8".to_string()];
        let hdrs = vec![(
            "X-Forwarded-For".to_string(),
            "1.2.3.4, 203.0.113.42, 10.0.5.9".to_string(),
        )];

        // Trusted loopback proxy -> walks right-to-left, skips trusted 10.0.5.9, picks 203.0.113.42
        let resolved = resolve_client_ip(IpAddr::V4(Ipv4Addr::LOCALHOST), &hdrs, &trusted);
        assert_eq!(resolved, "203.0.113.42".parse::<IpAddr>().unwrap());

        // IPv4-mapped IPv6 loopback also matches 127.0.0.1
        let mapped: IpAddr = "::ffff:127.0.0.1".parse().unwrap();
        assert_eq!(
            resolve_client_ip(mapped, &hdrs, &trusted),
            "203.0.113.42".parse::<IpAddr>().unwrap()
        );

        // Untrusted remote peer attempting to spoof X-Forwarded-For -> ignored!
        let untrusted_peer: IpAddr = "198.51.100.77".parse().unwrap();
        assert_eq!(
            resolve_client_ip(untrusted_peer, &hdrs, &trusted),
            untrusted_peer
        );
    }

    fn make_real_str0m_offer_sdp() -> String {
        crate::nethernet::webrtc::ensure_crypto_provider();
        let mut rtc = str0m::Rtc::new(Instant::now());
        rtc.add_local_candidate(
            str0m::Candidate::host("127.0.0.1:45555".parse().unwrap(), str0m::net::Protocol::Udp)
                .unwrap(),
        );
        let mut api = rtc.sdp_api();
        api.add_channel("ReliableDataChannel".to_string());
        let (offer, _) = api.apply().expect("offer");
        offer.to_sdp_string()
    }

    #[tokio::test]
    async fn forged_and_missing_client_identity_rejected_pre_str0m_with_401_and_zero_peers() {
        let hub = Arc::new(NetherNetMediaHub::new(
            "127.0.0.1:19132".parse().unwrap(),
            &["127.0.0.1".to_string()],
        ));
        let mut cfg = GeyserConfig::default();
        cfg.signaling.require_client_identity = false;
        let state = Arc::new(SignalingState::new(
            Arc::new(cfg),
            999,
            19132,
            Arc::new(AtomicU32::new(0)),
            Some(Arc::clone(&hub)),
        ));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (sig_addr, task) = spawn_nethernet_signaling(
            Arc::clone(&state),
            "127.0.0.1:0".parse().unwrap(),
            shutdown_rx,
        )
        .await
        .unwrap();

        let raw_offer = make_real_str0m_offer_sdp();
        // Sign the offer, then tamper with the fingerprint digest to forge a mismatch!
        let signed_offer = state.sign_sdp_answer_with_identity(&raw_offer).unwrap();
        let forged_offer = signed_offer.replacen("a=fingerprint:sha-256 ", "a=fingerprint:sha-256 00", 1);

        // Even with require_client_identity=false, a present-but-forged a=identity MUST return 401 with 0 str0m peers!
        let req = format!(
            "POST /v1/join/42 HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{forged_offer}",
            forged_offer.len()
        );
        let mut s = TcpStream::connect(sig_addr).await.unwrap();
        s.write_all(req.as_bytes()).await.unwrap();
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).await.unwrap();
        let resp_str = String::from_utf8_lossy(&resp);
        assert!(
            resp_str.starts_with("HTTP/1.1 401 Unauthorized"),
            "forged a=identity must return 401, got: {resp_str}"
        );
        assert_eq!(
            hub.peer_count(),
            0,
            "forged a=identity must NOT allocate any str0m peer"
        );

        let _ = shutdown_tx.send(true);
        task.abort();

        // With require_client_identity=true, missing a=identity ALSO returns 401 with 0 str0m peers!
        let mut strict_cfg = GeyserConfig::default();
        strict_cfg.signaling.require_client_identity = true;
        let strict_state = Arc::new(SignalingState::new(
            Arc::new(strict_cfg),
            999,
            19132,
            Arc::new(AtomicU32::new(0)),
            Some(Arc::clone(&hub)),
        ));
        let (stx2, srx2) = watch::channel(false);
        let (sig_addr2, task2) = spawn_nethernet_signaling(
            Arc::clone(&strict_state),
            "127.0.0.1:0".parse().unwrap(),
            srx2,
        )
        .await
        .unwrap();

        let req_missing = format!(
            "POST /v1/join/42 HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{raw_offer}",
            raw_offer.len()
        );
        let mut s2 = TcpStream::connect(sig_addr2).await.unwrap();
        s2.write_all(req_missing.as_bytes()).await.unwrap();
        let mut resp2 = Vec::new();
        s2.read_to_end(&mut resp2).await.unwrap();
        assert!(
            String::from_utf8_lossy(&resp2).starts_with("HTTP/1.1 401 Unauthorized"),
            "missing a=identity under require_client_identity=true must return 401"
        );
        assert_eq!(hub.peer_count(), 0);

        // Now send the valid signed offer -> 200 OK and 1 allocated peer!
        let req_valid = format!(
            "POST /v1/join/42 HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{signed_offer}",
            signed_offer.len()
        );
        let mut s3 = TcpStream::connect(sig_addr2).await.unwrap();
        s3.write_all(req_valid.as_bytes()).await.unwrap();
        let mut resp3 = Vec::new();
        s3.read_to_end(&mut resp3).await.unwrap();
        let resp3_str = String::from_utf8_lossy(&resp3);
        assert!(
            resp3_str.starts_with("HTTP/1.1 200 OK"),
            "valid signed offer must succeed, got: {resp3_str}"
        );
        assert_eq!(hub.peer_count(), 1);

        let _ = stx2.send(true);
        task2.abort();
    }

    // Minimal pure-Rust ASN.1 DER encoder to generate a self-signed P-384 X.509v3 test certificate
    // without requiring any external certificate-generation crate.
    fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = body.len();
        if len < 0x80 {
            out.push(len as u8);
        } else if len <= 0xFF {
            out.push(0x81);
            out.push(len as u8);
        } else {
            out.push(0x82);
            out.push((len >> 8) as u8);
            out.push((len & 0xFF) as u8);
        }
        out.extend_from_slice(body);
        out
    }

    fn build_self_signed_localhost_p384_cert() -> (String, String, CertificateDer<'static>) {
        use p384::pkcs8::EncodePublicKey;

        // OID 1.2.840.10045.4.3.3 = ecdsa-with-SHA384
        let sig_alg = der_tlv(
            0x30,
            &der_tlv(0x06, &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x03]),
        );
        let mk_name = |cn: &[u8]| {
            let cn_attr = der_tlv(
                0x30,
                &[der_tlv(0x06, &[0x55, 0x04, 0x03]), der_tlv(0x0C, cn)].concat(),
            );
            der_tlv(0x30, &der_tlv(0x31, &cn_attr))
        };
        let validity = der_tlv(
            0x30,
            &[
                der_tlv(0x17, b"250101000000Z"),
                der_tlv(0x17, b"491231235959Z"),
            ]
            .concat(),
        );

        let sign_cert = |serial: u8,
                         issuer: &[u8],
                         subject: &[u8],
                         subject_spki: &[u8],
                         exts: &[Vec<u8>],
                         signer_sk: &SecretKey|
         -> Vec<u8> {
            let extensions = der_tlv(0xA3, &der_tlv(0x30, &exts.concat()));
            let tbs = der_tlv(
                0x30,
                &[
                    der_tlv(0xA0, &der_tlv(0x02, &[0x02])), // v3
                    der_tlv(0x02, &[serial]),
                    sig_alg.clone(),
                    issuer.to_vec(),
                    validity.clone(),
                    subject.to_vec(),
                    subject_spki.to_vec(),
                    extensions,
                ]
                .concat(),
            );
            let sig: Signature = SigningKey::from(signer_sk).sign(&tbs);
            let sig_der = sig.to_der();
            let mut sig_bits = Vec::with_capacity(1 + sig_der.as_bytes().len());
            sig_bits.push(0x00);
            sig_bits.extend_from_slice(sig_der.as_bytes());
            der_tlv(
                0x30,
                &[tbs, sig_alg.clone(), der_tlv(0x03, &sig_bits)].concat(),
            )
        };

        // 1. Ephemeral P-384 Root CA (BasicConstraints CA=true, KeyUsage=keyCertSign)
        let ca_sk = generate_p384_secret_key();
        let ca_spki = ca_sk.public_key().to_public_key_der().unwrap();
        let ca_name = mk_name(b"Beichen Test CA");
        let ca_bc = der_tlv(
            0x30,
            &[
                der_tlv(0x06, &[0x55, 0x1D, 0x13]),
                der_tlv(0x01, &[0xFF]),
                der_tlv(0x04, &der_tlv(0x30, &der_tlv(0x01, &[0xFF]))),
            ]
            .concat(),
        );
        let ca_ku = der_tlv(
            0x30,
            &[
                der_tlv(0x06, &[0x55, 0x1D, 0x0F]),
                der_tlv(0x01, &[0xFF]),
                der_tlv(0x04, &der_tlv(0x03, &[0x02, 0x04])), // keyCertSign
            ]
            .concat(),
        );
        let ca_der = sign_cert(
            1,
            &ca_name,
            &ca_name,
            ca_spki.as_bytes(),
            &[ca_bc, ca_ku],
            &ca_sk,
        );

        // 2. End-entity leaf cert for `localhost` / `127.0.0.1` signed by the Test CA
        let leaf_sk = generate_p384_secret_key();
        let leaf_spki = leaf_sk.public_key().to_public_key_der().unwrap();
        let leaf_pkcs8 = leaf_sk.to_pkcs8_der().unwrap();
        let leaf_name = mk_name(b"localhost");
        let leaf_bc = der_tlv(
            0x30,
            &[
                der_tlv(0x06, &[0x55, 0x1D, 0x13]),
                der_tlv(0x01, &[0xFF]),
                der_tlv(0x04, &der_tlv(0x30, &[])), // CA=false
            ]
            .concat(),
        );
        let leaf_ku = der_tlv(
            0x30,
            &[
                der_tlv(0x06, &[0x55, 0x1D, 0x0F]),
                der_tlv(0x01, &[0xFF]),
                der_tlv(0x04, &der_tlv(0x03, &[0x07, 0x80])), // digitalSignature
            ]
            .concat(),
        );
        let san_val = der_tlv(
            0x30,
            &[der_tlv(0x82, b"localhost"), der_tlv(0x87, &[127, 0, 0, 1])].concat(),
        );
        let leaf_san = der_tlv(
            0x30,
            &[der_tlv(0x06, &[0x55, 0x1D, 0x11]), der_tlv(0x04, &san_val)].concat(),
        );
        let leaf_der = sign_cert(
            2,
            &ca_name,
            &leaf_name,
            leaf_spki.as_bytes(),
            &[leaf_bc, leaf_ku, leaf_san],
            &ca_sk,
        );

        let cert_pem = encode_pem_block("CERTIFICATE", &leaf_der);
        let key_pem = encode_pem_block("PRIVATE KEY", leaf_pkcs8.as_bytes());
        (cert_pem, key_pem, CertificateDer::from(ca_der))
    }

    #[tokio::test]
    async fn https_tls_handshake_serves_v1_join_with_alpn_http11() {
        let (cert_pem, key_pem, cert_der) = build_self_signed_localhost_p384_cert();
        let id = uuid::Uuid::new_v4();
        let cert_path = std::env::temp_dir().join(format!("beichen-tls-cert-{id}.pem"));
        let key_path = std::env::temp_dir().join(format!("beichen-tls-key-{id}.pem"));
        std::fs::write(&cert_path, &cert_pem).unwrap();
        std::fs::write(&key_path, &key_pem).unwrap();

        let mut cfg = GeyserConfig::default();
        cfg.motd_line1 = "TLS Signaling Test".to_string();
        cfg.signaling.tls_cert = Some(cert_path.to_string_lossy().into_owned());
        cfg.signaling.tls_key = Some(key_path.to_string_lossy().into_owned());

        let state = Arc::new(SignalingState::new(
            Arc::new(cfg),
            7777,
            19132,
            Arc::new(AtomicU32::new(3)),
            None,
        ));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (addr, task) = spawn_nethernet_signaling(
            state,
            "127.0.0.1:0".parse().unwrap(),
            shutdown_rx,
        )
        .await
        .expect("spawn TLS signaling");

        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).unwrap();
        let mut client_cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        client_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];

        let connector = tokio_rustls::TlsConnector::from(Arc::new(client_cfg));
        let tcp = TcpStream::connect(addr).await.unwrap();
        let server_name = rustls_pki_types::ServerName::try_from("localhost").unwrap();
        let mut tls = connector
            .connect(server_name, tcp)
            .await
            .expect("TLS handshake must succeed");
        assert_eq!(
            tls.get_ref().1.alpn_protocol(),
            Some(b"http/1.1".as_slice()),
            "server must negotiate http/1.1 ALPN"
        );

        tls.write_all(b"GET /v1/join HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut resp = Vec::new();
        tls.read_to_end(&mut resp).await.unwrap();
        let resp_str = String::from_utf8_lossy(&resp);
        assert!(
            resp_str.starts_with("HTTP/1.1 200 OK"),
            "HTTPS GET /v1/join must return 200 OK, got: {resp_str}"
        );
        assert!(resp_str.contains("\"TLS Signaling Test\""));
        assert!(resp_str.contains("\"players\":3"));

        let _ = shutdown_tx.send(true);
        task.abort();
        let _ = std::fs::remove_file(&cert_path);
        let _ = std::fs::remove_file(&key_path);
    }

    #[test]
    fn signaling_rate_limiter_rejects_per_ip_burst_before_str0m_allocation() {
        // 1. Deterministic token-bucket check with frozen timestamp
        let now = Instant::now();
        let mut limiter = SignalingRateLimiter::new();
        let peer_ip: IpAddr = "203.0.113.88".parse().unwrap();
        let mut allowed = 0usize;
        for _ in 0..30 {
            if limiter.allow(peer_ip, now) {
                allowed += 1;
            }
        }
        assert_eq!(allowed, SIGNAL_PER_IP_BURST as usize);

        // 2. End-to-end join-offer burst confirms rate-limited offers never allocate str0m peers
        let hub = Arc::new(NetherNetMediaHub::new(
            "127.0.0.1:19132".parse().unwrap(),
            &["127.0.0.1".to_string()],
        ));
        let state = SignalingState::new(
            Arc::new(GeyserConfig::default()),
            1234,
            19132,
            Arc::new(AtomicU32::new(0)),
            Some(Arc::clone(&hub)),
        );
        let offer = make_real_str0m_offer_sdp();

        let mut ok_count = 0usize;
        let mut rate_limited = 0usize;
        for _ in 0..35 {
            match state.handle_http_join_offer_checked(1, &offer, peer_ip, None) {
                Ok(_) => ok_count += 1,
                Err(JoinOfferError::RateLimited) => rate_limited += 1,
                Err(other) => panic!("unexpected error: {other:?}"),
            }
        }
        assert!(
            rate_limited > 0,
            "burst exceeding per-IP limit must trigger RateLimited"
        );
        assert_eq!(
            hub.peer_count(),
            ok_count,
            "rate-limited offers must never allocate str0m peers"
        );
    }
}
