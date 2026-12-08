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
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, bail, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use p384::ecdsa::signature::Signer;
use p384::ecdsa::{Signature, SigningKey};
use p384::elliptic_curve::sec1::ToSec1Point;
use p384::SecretKey;
use parking_lot::Mutex;
use rand::RngCore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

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

/// Shared NetherNet signaling registry backed by [`NetherNetMediaHub`] (`str0m`).
pub struct SignalingState {
    pub cfg: Arc<GeyserConfig>,
    pub server_guid: u64,
    pub udp_port: u16,
    pub online_players: Arc<AtomicU32>,
    pub fingerprint_sha256: String,
    pub identity_key: SecretKey,
    pub media_hub: Option<Arc<NetherNetMediaHub>>,
    pub sessions: Mutex<HashMap<u64, PendingNetherNetSession>>,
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
        Self {
            cfg,
            server_guid,
            udp_port,
            online_players,
            fingerprint_sha256: fp,
            identity_key: generate_p384_secret_key(),
            media_hub,
            sessions: Mutex::new(HashMap::new()),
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
        _network_id: u64,
        sdp_offer: &str,
        peer_ip: std::net::IpAddr,
    ) -> Result<String> {
        let Some(hub) = &self.media_hub else {
            bail!("NetherNet WebRTC media hub is not enabled");
        };
        let conn_id = rand::rng().next_u64() | 1;
        let raw_answer = hub.accept_offer_from(conn_id, sdp_offer, Some(peer_ip))?;
        self.sign_sdp_answer_with_identity(&raw_answer)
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
        match cmd {
            SignalCommand::ConnectRequest {
                connection_id,
                sdp_offer,
            } => {
                // Reject hijacking an active session owned by a different IP.
                {
                    let mut guard = self.sessions.lock();
                    guard.retain(|_, s| s.created.elapsed().as_secs() < 60);
                    if let Some(existing) = guard.get(&connection_id)
                        && existing.owner_ip.is_some()
                        && existing.owner_ip != peer_ip
                    {
                        return None;
                    }
                    if !guard.contains_key(&connection_id)
                        && guard.len() >= MAX_PENDING_NETHERNET_SESSIONS
                    {
                        return None;
                    }
                }
                // Prefer real str0m WebRTC SDP Answer whenever the offer is a valid WebRTC SDP.
                if let Some(hub) = &self.media_hub {
                    match hub.accept_offer_from(connection_id, &sdp_offer, peer_ip) {
                        Ok(sdp_answer) => {
                            return Some(SignalCommand::ConnectResponse {
                                connection_id,
                                sdp_answer,
                            });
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
                    return None;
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
                Some(SignalCommand::ConnectResponse {
                    connection_id,
                    sdp_answer,
                })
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
                None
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
                None
            }
            SignalCommand::ConnectResponse { .. } => None,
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

/// Spawn the built-in NetherNet HTTP signaling TCP listener.
pub async fn spawn_nethernet_signaling(
    state: Arc<SignalingState>,
    bind_addr: SocketAddr,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;

    tracing::info!(
        bind = %local_addr,
        mode = %state.cfg.signaling.mode,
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
                    tokio::spawn(async move {
                        let _permit = permit;
                        let _ = handle_http_signal_conn(stream, peer.ip(), st).await;
                    });
                }
            }
        }
    });

    Ok((local_addr, handle))
}

async fn handle_http_signal_conn(
    mut stream: TcpStream,
    peer_ip: std::net::IpAddr,
    state: Arc<SignalingState>,
) -> Result<()> {
    let mut buf = vec![0u8; MAX_HTTP_SIGNAL_BODY];
    let mut total = 0usize;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);

    // Read until full HTTP headers have arrived (fast-fail on TLS ClientHello 0x16 so
    // Bedrock clients immediately fall back from https:// to http:// without a 5s stall!).
    let (header_end, content_len, is_chunked, expects_continue) = loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() || total >= buf.len() {
            return Ok(());
        }
        let n = tokio::time::timeout(rem, stream.read(&mut buf[total..])).await??;
        if n == 0 {
            if total == 0 {
                return Ok(());
            }
            break (total, 0, false, false);
        }
        total += n;
        if buf[0] == 0x16 {
            tracing::debug!(peer = %peer_ip, "rejecting TLS probe on plain HTTP NetherNet signaling port");
            return Ok(());
        }
        if let Some(pos) = find_header_end(&buf[..total]) {
            let hdrs = String::from_utf8_lossy(&buf[..pos]);
            let mut cl = 0usize;
            let mut chunked = false;
            let mut expect_100 = false;
            for l in hdrs.lines() {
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
                }
            }
            break (pos + 4, cl, chunked, expect_100);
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
                match state.handle_http_join_offer(net_id, &offer_sdp, peer_ip) {
                    Ok(answer_sdp) => ("200 OK", "application/sdp", answer_sdp),
                    Err(e) => {
                        tracing::warn!(
                            peer = %peer_ip,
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
            Ok(cmd) => match state.handle_signal_from(cmd, Some(peer_ip)) {
                Some(resp) => ("200 OK", "text/plain; charset=utf-8", resp.format()),
                None => ("204 No Content", "text/plain; charset=utf-8", String::new()),
            },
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
        peer = %peer_ip,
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
}
