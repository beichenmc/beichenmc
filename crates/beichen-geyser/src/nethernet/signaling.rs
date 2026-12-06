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

use anyhow::{bail, Result};
use parking_lot::Mutex;
use rand::RngCore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::config::GeyserConfig;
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
const MAX_HTTP_SIGNAL_BODY: usize = 32_768;
const MAX_CONCURRENT_SIGNAL_CONNS: usize = 32;

/// Shared NetherNet signaling registry backed by [`NetherNetMediaHub`] (`str0m`).
pub struct SignalingState {
    pub cfg: Arc<GeyserConfig>,
    pub server_guid: u64,
    pub udp_port: u16,
    pub online_players: Arc<AtomicU32>,
    pub fingerprint_sha256: String,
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
            media_hub,
            sessions: Mutex::new(HashMap::new()),
        }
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
                            tracing::debug!(
                                conn_id = connection_id,
                                err = %err,
                                "non-WebRTC SDP offer received; falling back to diagnostic SDP answer"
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

    // Read until full HTTP headers + Content-Length body have arrived.
    let (header_end, content_len) = loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() || total >= buf.len() {
            return Ok(());
        }
        let n = tokio::time::timeout(rem, stream.read(&mut buf[total..])).await??;
        if n == 0 {
            if total == 0 {
                return Ok(());
            }
            break (total, 0);
        }
        total += n;
        if let Some(pos) = find_header_end(&buf[..total]) {
            let hdrs = String::from_utf8_lossy(&buf[..pos]);
            let cl = hdrs
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        v.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            break (pos + 4, cl);
        }
    };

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

    let hdrs_str = String::from_utf8_lossy(&buf[..header_end.min(total)]);
    let first_line = hdrs_str.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("GET");

    let (status, content_type, body) = if method.eq_ignore_ascii_case("POST") {
        let body_slice = &buf[header_end.min(total)..total];
        let req_body = String::from_utf8_lossy(body_slice).trim().to_string();
        match SignalCommand::parse(&req_body) {
            Ok(cmd) => match state.handle_signal_from(cmd, Some(peer_ip)) {
                Some(resp) => ("200 OK", "text/plain; charset=utf-8", resp.format()),
                None => ("204 No Content", "text/plain; charset=utf-8", String::new()),
            },
            Err(e) => ("400 Bad Request", "text/plain; charset=utf-8", e.to_string()),
        }
    } else {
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
    };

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
