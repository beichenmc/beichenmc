//! Shared runtime state, player registry, backend protocol cache, Limbo forcelogin registry,
//! local `server-icon.png` favicon, `beichen-auth`, `beichen-bans`, and atomic Prometheus metrics.

use std::collections::VecDeque;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use beichen_auth::BeichenAuth;
use beichen_bans::BanService;
use beichen_via::ProtocolVersion;
use bytes::Bytes;
use mc_protocol::item::ProfileProperty;
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use tokio::sync::{mpsc, oneshot, watch};
use uuid::Uuid;

use crate::antibot::AntiBotFirewall;
use crate::config::ProxyConfig;
use crate::crypto::ProxyKeypair;
use crate::permissions::PermissionService;
use crate::skins::SkinService;
use crate::status::{load_server_icon, probe_backend_status, BackendPingInfo};

/// Control messages sent to an active player session (from `/send`, `/alert`, `/logout`,
/// `/skin`, `/ban`, `/kick`, BungeeCord `ConnectOther`, etc.).
#[derive(Debug, Clone)]
pub enum PlayerControl {
    SwitchServer(String),
    SendSystemChat(String),
    /// Send a formatted (legacy `&`/`§` and/or MiniMessage) NBT SystemChat line.
    SendFormattedChat(String),
    /// Send a raw Minecraft JSON text component (BungeeCord `MessageRaw`) as rich Network NBT!
    SendRawJsonChat(String),
    Kick(String),
    LogoutToLimbo,
    /// Instant in-game skin refresh with updated signed `ProfileProperty` list!
    RefreshSkin(Vec<ProfileProperty>),
    /// Forward a BungeeCord `Forward` / `ForwardToPlayer` plugin message to this player's backend!
    ForwardPluginMessage { channel: String, payload: Vec<u8> },
}

#[derive(Debug, Clone)]
pub struct ConnectedPlayerInfo {
    pub session_id: u64,
    pub uuid: Uuid,
    pub username: String,
    pub protocol: ProtocolVersion,
    pub peer: SocketAddr,
    pub current_server: String,
    pub control_tx: mpsc::UnboundedSender<PlayerControl>,
}

#[derive(Debug, Default)]
pub struct ProxyMetrics {
    pub connections_accepted: AtomicU64,
    pub status_pings: AtomicU64,
    pub logins_succeeded: AtomicU64,
    pub packets_passthrough: AtomicU64,
    pub packets_translated: AtomicU64,
    pub server_switches: AtomicU64,
    pub limbo_auth_entries: AtomicU64,
    pub limbo_reconnect_catches: AtomicU64,
    pub tcp_info_frames_sent: AtomicU64,
    pub spoofed_tcp_info_dropped: AtomicU64,
    pub auth_premium_logins: AtomicU64,
    pub auth_cracked_logins: AtomicU64,
    pub auth_session_resumes: AtomicU64,
    pub auth_totp_challenges: AtomicU64,
    pub auth_rejections: AtomicU64,
    pub auth_bruteforce_bans: AtomicU64,
    pub bans_login_blocked: AtomicU64,
    pub mutes_messages_blocked: AtomicU64,
}

impl ProxyMetrics {
    pub fn render_prometheus(&self, active_players: usize, active_conns: usize, rejected: u64) -> String {
        format!(
            "# HELP beichen_proxy_active_players Currently connected Play-state players.\n\
             # TYPE beichen_proxy_active_players gauge\n\
             beichen_proxy_active_players {active_players}\n\
             # HELP beichen_proxy_active_connections Currently open client TCP sockets.\n\
             # TYPE beichen_proxy_active_connections gauge\n\
             beichen_proxy_active_connections {active_conns}\n\
             # HELP beichen_proxy_rejected_total Connections rejected by anti-bot firewall.\n\
             # TYPE beichen_proxy_rejected_total counter\n\
             beichen_proxy_rejected_total {rejected}\n\
             # HELP beichen_proxy_connections_total Total accepted client connections.\n\
             # TYPE beichen_proxy_connections_total counter\n\
             beichen_proxy_connections_total {}\n\
             # HELP beichen_proxy_status_pings_total Total server-list status pings served.\n\
             # TYPE beichen_proxy_status_pings_total counter\n\
             beichen_proxy_status_pings_total {}\n\
             # HELP beichen_proxy_logins_total Total completed player logins.\n\
             # TYPE beichen_proxy_logins_total counter\n\
             beichen_proxy_logins_total {}\n\
             # HELP beichen_proxy_packets_passthrough_total Zero-copy same-version Play packets forwarded.\n\
             # TYPE beichen_proxy_packets_passthrough_total counter\n\
             beichen_proxy_packets_passthrough_total {}\n\
             # HELP beichen_proxy_packets_translated_total Cross-version translated packets (beichen-via).\n\
             # TYPE beichen_proxy_packets_translated_total counter\n\
             beichen_proxy_packets_translated_total {}\n\
             # HELP beichen_proxy_server_switches_total Live Configuration-phase backend switches.\n\
             # TYPE beichen_proxy_server_switches_total counter\n\
             beichen_proxy_server_switches_total {}\n\
             # HELP beichen_proxy_limbo_reconnect_catches_total Players caught in reconnect Limbo.\n\
             # TYPE beichen_proxy_limbo_reconnect_catches_total counter\n\
             beichen_proxy_limbo_reconnect_catches_total {}\n\
             # HELP beichen_proxy_tcp_info_frames_total Kernel TCP_INFO telemetry frames forwarded.\n\
             # TYPE beichen_proxy_tcp_info_frames_total counter\n\
             beichen_proxy_tcp_info_frames_total {}\n\
             # HELP beichen_auth_premium_logins_total Mojang verified premium logins (FastLogin).\n\
             # TYPE beichen_auth_premium_logins_total counter\n\
             beichen_auth_premium_logins_total {}\n\
             # HELP beichen_auth_cracked_logins_total Auth Limbo cracked logins/registrations.\n\
             # TYPE beichen_auth_cracked_logins_total counter\n\
             beichen_auth_cracked_logins_total {}\n\
             # HELP beichen_auth_session_resumes_total IP-bound auto-login session resumes.\n\
             # TYPE beichen_auth_session_resumes_total counter\n\
             beichen_auth_session_resumes_total {}\n\
             # HELP beichen_auth_totp_challenges_total TOTP 2FA challenges issued.\n\
             # TYPE beichen_auth_totp_challenges_total counter\n\
             beichen_auth_totp_challenges_total {}\n\
             # HELP beichen_auth_rejections_total Logins refused by beichen-auth policy guards.\n\
             # TYPE beichen_auth_rejections_total counter\n\
             beichen_auth_rejections_total {}\n\
             # HELP beichen_auth_bruteforce_bans_total Automatic brute-force IP tempbans triggered.\n\
             # TYPE beichen_auth_bruteforce_bans_total counter\n\
             beichen_auth_bruteforce_bans_total {}\n\
             # HELP beichen_bans_login_blocked_total Logins blocked by active bans or IP bans.\n\
             # TYPE beichen_bans_login_blocked_total counter\n\
             beichen_bans_login_blocked_total {}\n\
             # HELP beichen_bans_mutes_blocked_total Chat/command messages blocked by active mutes.\n\
             # TYPE beichen_bans_mutes_blocked_total counter\n\
             beichen_bans_mutes_blocked_total {}\n",
            self.connections_accepted.load(Ordering::Relaxed),
            self.status_pings.load(Ordering::Relaxed),
            self.logins_succeeded.load(Ordering::Relaxed),
            self.packets_passthrough.load(Ordering::Relaxed),
            self.packets_translated.load(Ordering::Relaxed),
            self.server_switches.load(Ordering::Relaxed),
            self.limbo_reconnect_catches.load(Ordering::Relaxed),
            self.tcp_info_frames_sent.load(Ordering::Relaxed),
            self.auth_premium_logins.load(Ordering::Relaxed),
            self.auth_cracked_logins.load(Ordering::Relaxed),
            self.auth_session_resumes.load(Ordering::Relaxed),
            self.auth_totp_challenges.load(Ordering::Relaxed),
            self.auth_rejections.load(Ordering::Relaxed),
            self.auth_bruteforce_bans.load(Ordering::Relaxed),
            self.bans_login_blocked.load(Ordering::Relaxed),
            self.mutes_messages_blocked.load(Ordering::Relaxed),
        )
    }
}

pub struct ProxyState {
    pub config_path: Option<PathBuf>,
    pub config: RwLock<ProxyConfig>,
    pub favicon: RwLock<Option<String>>,
    /// AuthMe-style welcome message templates (loaded from `auth.welcome-file` or `auth.welcome-messages`).
    pub welcome_templates: RwLock<Vec<String>>,
    pub keypair: ProxyKeypair,
    pub http: reqwest::Client,
    pub firewall: AntiBotFirewall,
    pub auth: BeichenAuth,
    pub bans: BanService,
    pub skins: SkinService,
    pub perms: PermissionService,
    pub metrics: ProxyMetrics,
    /// Bounded cross-session cache of translated, compressed, pre-cipher S2C Play wire
    /// frames for provably pure broadcast packets (see `S2cFrameCache`).
    pub(crate) s2c_frame_cache: S2cFrameCache,
    /// Active authenticated players keyed by lowercase username.
    pub players: RwLock<FxHashMap<String, ConnectedPlayerInfo>>,
    /// Monotonic session identifier allocator (binds player slots & Auth Limbo forcelogin tokens).
    next_session_id: AtomicU64,
    /// Live Auth Limbo sessions keyed by lowercase username: `(session_id, sender)`.
    pub limbo_forcelogin: Mutex<FxHashMap<String, (u64, oneshot::Sender<u64>)>>,
    /// Cached backend protocol versions from auto-probing: `server_name -> (ProtocolVersion, Instant)`.
    pub backend_proto_cache: Mutex<FxHashMap<String, (ProtocolVersion, Instant)>>,
    /// Short-TTL status ping-passthrough cache keyed by backend addr: `addr -> (Option<BackendPingInfo>, Instant)`.
    pub backend_status_cache: Mutex<FxHashMap<String, (Option<BackendPingInfo>, Instant)>>,
    /// Shared O(1) backend readiness probe coordinator for Restart-Limbo waiters.
    pub reconnect_probes: ReconnectProbeCoordinator,
    pub started_at: Instant,
}

impl ProxyState {
    pub fn new(cfg: ProxyConfig, config_path: Option<PathBuf>) -> Result<Arc<Self>> {
        cfg.validate_security()?;
        // Warm up beichen-via multi-version tables if present; otherwise fall back cleanly to
        // native MC 26.4.1 (protocol 779) passthrough + Bedrock mode without crashing startup.
        if let Err(err) = beichen_via::ViaMappings::try_global() {
            tracing::warn!(
                "beichen-via multi-version tables (`via/mappings.bin.zlib`) not loaded ({err}); \
                 continuing in native MC 26.4.1 (protocol 779) passthrough + Bedrock mode. \
                 Generate locally under the Minecraft EULA: \
                 python3 tools/via-gen/gen_mappings.py --accept-eula --out ./vanilla-data/via/mappings.bin.zlib"
            );
            beichen_via::ViaMappings::init_native_26_3_fallback();
        }

        let keypair = ProxyKeypair::generate()?;
        let http = reqwest::Client::builder()
            .user_agent("beichenmc-proxy/0.1")
            .timeout(Duration::from_secs(8))
            .build()?;

        let config_dir = config_path.as_deref().and_then(|p| p.parent());
        let favicon = load_server_icon(config_dir);
        let welcome_templates = beichen_auth::load_welcome_templates(&cfg.auth, config_dir);

        let firewall = AntiBotFirewall::new(cfg.antibot.clone());
        let auth = BeichenAuth::new(cfg.auth.clone(), http.clone())?;
        let bans = BanService::new(cfg.bans.clone())?;
        let skins = SkinService::new(cfg.skins.clone(), http.clone())?;
        let perms = PermissionService::new(cfg.luckperms.clone())?;

        Ok(Arc::new(Self {
            config_path,
            config: RwLock::new(cfg),
            favicon: RwLock::new(favicon),
            welcome_templates: RwLock::new(welcome_templates),
            keypair,
            http,
            firewall,
            auth,
            bans,
            skins,
            perms,
            metrics: ProxyMetrics::default(),
            s2c_frame_cache: S2cFrameCache::default(),
            players: RwLock::new(FxHashMap::default()),
            next_session_id: AtomicU64::new(1),
            limbo_forcelogin: Mutex::new(FxHashMap::default()),
            backend_proto_cache: Mutex::new(FxHashMap::default()),
            backend_status_cache: Mutex::new(FxHashMap::default()),
            reconnect_probes: ReconnectProbeCoordinator::default(),
            started_at: Instant::now(),
        }))
    }

    pub fn reload_config(&self) -> Result<()> {
        let Some(ref path) = self.config_path else {
            anyhow::bail!("no config path configured for hot reload");
        };
        let new_cfg = ProxyConfig::load(path)?;
        let new_welcome = beichen_auth::load_welcome_templates(&new_cfg.auth, path.parent());
        self.auth.reload_config(new_cfg.auth.clone());
        self.bans.reload_config(new_cfg.bans.clone());
        self.skins.reload_config(new_cfg.skins.clone());
        self.perms.reload_config(new_cfg.luckperms.clone());
        self.firewall.reload_config(new_cfg.antibot.clone());
        *self.config.write() = new_cfg;
        *self.favicon.write() = load_server_icon(path.parent());
        *self.welcome_templates.write() = new_welcome;
        self.backend_proto_cache.lock().clear();
        self.backend_status_cache.lock().clear();
        Ok(())
    }

    /// Cumulative + current S2C frame-cache counters for the fleet harness
    /// (`fleet-profile` builds only; production builds compile this out and
    /// pay no counter updates on the cache path).
    #[cfg(feature = "fleet-profile")]
    pub fn fleet_cache_stats(&self) -> Vec<(&'static str, u64)> {
        self.s2c_frame_cache.fleet_stats()
    }

    pub fn alloc_session_id(&self) -> u64 {
        self.next_session_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Atomically claim a player slot in `self.players` AFTER authentication and ban clearance.
    ///
    /// - If no active session exists for this lowercase username: inserts and returns `Ok(None)`.
    /// - If an active session exists and `kick_existing == true`: atomically replaces the slot
    ///   and returns `Ok(Some(old))` so the caller can kick the superseded connection.
    /// - If an active session exists and `kick_existing == false`: leaves the existing session
    ///   untouched and returns `Err("You are already connected to this proxy.")`.
    pub fn claim_player_slot(
        &self,
        info: ConnectedPlayerInfo,
        kick_existing: bool,
    ) -> std::result::Result<Option<ConnectedPlayerInfo>, &'static str> {
        let key = info.username.to_ascii_lowercase();
        let mut players = self.players.write();
        if players.contains_key(&key) {
            if kick_existing {
                let prev = players.insert(key, info);
                return Ok(prev);
            }
            return Err("You are already connected to this proxy.");
        }
        players.insert(key, info);
        Ok(None)
    }

    pub fn register_player(&self, info: ConnectedPlayerInfo) {
        self.players
            .write()
            .insert(info.username.to_ascii_lowercase(), info);
    }

    pub fn update_player_server(&self, username: &str, server: &str) {
        if let Some(p) = self.players.write().get_mut(&username.to_ascii_lowercase()) {
            p.current_server = server.to_owned();
        }
    }

    pub fn unregister_player(&self, username: &str) {
        self.players.write().remove(&username.to_ascii_lowercase());
    }

    /// Remove `username` from `self.players` ONLY if the stored `session_id` matches `session_id`
    /// (prevents a kicked/closing older session from accidentally unregistering its replacement).
    pub fn unregister_player_session(&self, username: &str, session_id: u64) {
        let key = username.to_ascii_lowercase();
        let mut players = self.players.write();
        if players.get(&key).is_some_and(|p| p.session_id == session_id) {
            players.remove(&key);
        }
    }

    pub fn player_count(&self) -> usize {
        self.players.read().len()
    }

    pub fn active_players_from_ip(&self, ip: IpAddr) -> usize {
        let ip = ip.to_canonical();
        self.players
            .read()
            .values()
            .filter(|p| p.peer.ip().to_canonical() == ip)
            .count()
    }

    pub fn players_on_server(&self, server: &str) -> Vec<ConnectedPlayerInfo> {
        self.players
            .read()
            .values()
            .filter(|p| p.current_server.eq_ignore_ascii_case(server))
            .cloned()
            .collect()
    }

    pub fn players_on_servers(&self, servers: &[String]) -> Vec<ConnectedPlayerInfo> {
        self.players
            .read()
            .values()
            .filter(|p| {
                servers
                    .iter()
                    .any(|s| p.current_server.eq_ignore_ascii_case(s))
            })
            .cloned()
            .collect()
    }

    pub fn players_by_ip(&self, ip: IpAddr) -> Vec<ConnectedPlayerInfo> {
        let ip = ip.to_canonical();
        self.players
            .read()
            .values()
            .filter(|p| p.peer.ip().to_canonical() == ip)
            .cloned()
            .collect()
    }

    pub fn all_players(&self) -> Vec<ConnectedPlayerInfo> {
        self.players.read().values().cloned().collect()
    }

    pub fn find_player(&self, name: &str) -> Option<ConnectedPlayerInfo> {
        self.players.read().get(&name.to_ascii_lowercase()).cloned()
    }

    pub fn broadcast_chat(&self, msg: &str) {
        let branded = self.brand_text(msg);
        for p in self.all_players() {
            let _ = p
                .control_tx
                .send(PlayerControl::SendFormattedChat(branded.clone()));
        }
    }

    pub fn broadcast_formatted_chat(&self, formatted_msg: &str) {
        let branded = self.brand_text(formatted_msg);
        for p in self.all_players() {
            let _ = p
                .control_tx
                .send(PlayerControl::SendFormattedChat(branded.clone()));
        }
    }

    pub fn broadcast_raw_json_chat(&self, raw_json: &str) {
        for p in self.all_players() {
            let _ = p
                .control_tx
                .send(PlayerControl::SendRawJsonChat(raw_json.to_owned()));
        }
    }

    /// Send a formatted (legacy `&`/`§` + MiniMessage) notice to every online player holding any
    /// of `perms` (respecting explicit LuckPerms negations and configured `brand-prefix`).
    pub fn notify_staff_formatted(&self, perms: &[&str], formatted_msg: &str) {
        let branded = self.brand_text(formatted_msg);
        for p in self.all_players() {
            let mut allowed = false;
            for perm in perms {
                match self.perms.check_permission(p.uuid, &p.username, perm) {
                    Some(false) => {
                        allowed = false;
                        break;
                    }
                    Some(true) => allowed = true,
                    None => {}
                }
            }
            if allowed {
                let _ = p
                    .control_tx
                    .send(PlayerControl::SendFormattedChat(branded.clone()));
            }
        }
    }

    /// Rewrite default `北辰` branding to the configured `brand-prefix` (e.g. `"[MyNetwork]"`,
    /// `"&8[&6MyNetwork&8]"`, `"&c&lMyNetwork &8&l»"`, or `"<gold>[MyNetwork]</gold>"`).
    pub fn brand_text(&self, text: &str) -> String {
        if !text.contains("北辰") {
            return text.to_owned();
        }
        let bp = self.config.read().brand_prefix.clone();
        if bp == "[北辰]" || bp.is_empty() {
            return text.to_owned();
        }
        let stripped = crate::status::strip_formatting(&bp);
        let bare = stripped
            .trim()
            .trim_matches(|c: char| matches!(c, '[' | ']' | '»' | '›' | '|'))
            .trim();
        let step1 = text.replace("[北辰]", &bp);
        if bare.is_empty() {
            step1
        } else {
            step1.replace("北辰", bare)
        }
    }

    /// Returns `true` if a connection for `username` is currently parked inside Auth Limbo.
    pub fn is_in_auth_limbo(&self, username: &str) -> bool {
        self.limbo_forcelogin
            .lock()
            .contains_key(&username.to_ascii_lowercase())
    }

    /// Register a unique Auth Limbo session for `username`.
    /// Returns `None` if another connection for the same lowercase username is ALREADY in Auth Limbo
    /// (prevents dropping/replacing the existing `oneshot::Sender`!).
    pub fn try_register_limbo_forcelogin(&self, username: &str) -> Option<(u64, oneshot::Receiver<u64>)> {
        let key = username.to_ascii_lowercase();
        let mut map = self.limbo_forcelogin.lock();
        if map.contains_key(&key) {
            return None;
        }
        let sid = self.alloc_session_id();
        let (tx, rx) = oneshot::channel();
        map.insert(key, (sid, tx));
        Some((sid, rx))
    }

    /// Unregister an Auth Limbo session ONLY if its `session_id` matches.
    pub fn unregister_limbo_forcelogin(&self, username: &str, session_id: u64) {
        let key = username.to_ascii_lowercase();
        let mut map = self.limbo_forcelogin.lock();
        if map.get(&key).is_some_and(|(sid, _)| *sid == session_id) {
            map.remove(&key);
        }
    }

    pub fn trigger_limbo_forcelogin(&self, username: &str) -> bool {
        if let Some((sid, tx)) = self
            .limbo_forcelogin
            .lock()
            .remove(&username.to_ascii_lowercase())
        {
            tx.send(sid).is_ok()
        } else {
            false
        }
    }

    pub fn get_cached_backend_proto(&self, server_name: &str) -> Option<ProtocolVersion> {
        let ttl = Duration::from_secs(self.config.read().via.probe_cache_ttl_secs);
        let cache = self.backend_proto_cache.lock();
        if let Some(&(ver, ts)) = cache.get(server_name)
            && Instant::now().duration_since(ts) <= ttl
        {
            return Some(ver);
        }
        None
    }

    pub fn cache_backend_proto(&self, server_name: &str, ver: ProtocolVersion) {
        self.backend_proto_cache
            .lock()
            .insert(server_name.to_owned(), (ver, Instant::now()));
    }

    pub fn invalidate_backend_proto(&self, server_name: &str) {
        self.backend_proto_cache.lock().remove(server_name);
        if let Some(addr) = self.config.read().servers.backends.get(server_name).cloned() {
            self.backend_status_cache.lock().remove(&addr);
        }
    }

    pub fn get_cached_backend_status(&self, addr: &str) -> Option<Option<BackendPingInfo>> {
        const HIT_TTL: Duration = Duration::from_millis(1500);
        const MISS_TTL: Duration = Duration::from_millis(500);
        let guard = self.backend_status_cache.lock();
        let (info, ts) = guard.get(addr)?;
        let ttl = if info.is_some() { HIT_TTL } else { MISS_TTL };
        (ts.elapsed() < ttl).then(|| info.clone())
    }

    pub fn cache_backend_status(&self, addr: &str, info: Option<BackendPingInfo>) {
        self.backend_status_cache
            .lock()
            .insert(addr.to_owned(), (info, Instant::now()));
    }
}

/// Strict entry bound for [`S2cFrameCache`].
pub(crate) const S2C_FRAME_CACHE_MAX_ENTRIES: usize = 256;
/// Strict accounted-byte bound (wire frame + input body + biome map + per-entry overhead).
pub(crate) const S2C_FRAME_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;
/// Strict bound on concurrently retained single-flight leaders. A miss arriving while
/// this many flights (or the flight-byte bound below) is outstanding bypasses the cache
/// and translates live, so in-flight body retention can never grow without bound.
pub(crate) const S2C_FRAME_CACHE_MAX_FLIGHTS: usize = 64;
/// Strict accounted-byte bound for in-flight keys (input body + biome map + overhead;
/// the wire frame is unknown until the leader finishes, then the entry bound applies).
pub(crate) const S2C_FRAME_CACHE_MAX_FLIGHT_BYTES: usize = 8 * 1024 * 1024;
const S2C_FRAME_CACHE_ENTRY_OVERHEAD_BYTES: usize = 128;
/// Bounded snapshot-identity retries for a leader-flight insertion and for a
/// leader's cache-entry insertion. A digest bucket that keeps changing under us
/// abandons to the bounded live fallback after this many lock acquisitions
/// instead of spinning: `begin` returns `Bypass` (the caller translates live,
/// retaining nothing) and `complete` caches nothing (waiters wake and retry as
/// the next leader). No sleeps and no unbounded retry loop.
const S2C_FRAME_CACHE_MAX_IDENTITY_ATTEMPTS: usize = 4;

/// Exact translation/framing context a cached S2C wire frame depends on. A hit requires
/// equality of every field here plus the biome-map content and the full input body bytes
/// (never a hash/digest alone).
///
/// Covers exactly what the pure Via translators for the cacheable Play packets read:
/// `src`/`dst` versions and the raw source packet id, chunk `sections`/`min_y`
/// (`PlayState::sections()`/`min_y()`), the `worldgen/biome` dynamic map content, and the
/// recipient compression threshold+level used to frame the cached wire bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct S2cFrameCacheContext {
    pub backend_ver: ProtocolVersion,
    pub client_ver: ProtocolVersion,
    pub src_packet_id: i32,
    pub sections: usize,
    pub min_y: i32,
    pub threshold: Option<usize>,
    pub level: i32,
}

#[derive(Clone, PartialEq, Eq)]
struct S2cFrameCacheKey {
    context: S2cFrameCacheContext,
    biome_map: Arc<[i32]>,
    body: Bytes,
}

impl S2cFrameCacheKey {
    fn matches(&self, context: &S2cFrameCacheContext, biome_map: &[i32], body: &[u8]) -> bool {
        self.context == *context && self.biome_map.as_ref() == biome_map && self.body.as_ref() == body
    }

    fn accounted_bytes(&self, wire_len: usize) -> usize {
        wire_len
            .saturating_add(self.body.len())
            .saturating_add(self.biome_map.len().saturating_mul(4))
            .saturating_add(S2C_FRAME_CACHE_ENTRY_OVERHEAD_BYTES)
    }
}

struct S2cFrameCacheEntry {
    digest: u64,
    key: S2cFrameCacheKey,
    wire: Bytes,
    accounted_bytes: usize,
}

struct S2cFrameFlight {
    digest: u64,
    key: Arc<S2cFrameCacheKey>,
    done: Arc<watch::Sender<bool>>,
    accounted_bytes: usize,
}

#[derive(Default)]
struct S2cFrameCacheInner {
    /// Entries bucketed by keyed digest; a bucket holds only digest collisions
    /// (expected size ~1), so lookup never scans the whole cache.
    entries_by_digest: FxHashMap<u64, Vec<Arc<S2cFrameCacheEntry>>>,
    flights_by_digest: FxHashMap<u64, Vec<Arc<S2cFrameFlight>>>,
    /// FIFO insertion order of the same `Arc` entries, for eviction.
    entry_order: VecDeque<Arc<S2cFrameCacheEntry>>,
    total_accounted_bytes: usize,
    flight_count: usize,
    flight_accounted_bytes: usize,
}

fn remove_flight_locked(inner: &mut S2cFrameCacheInner, flight: &Arc<S2cFrameFlight>) {
    let digest = flight.digest;
    let map_entry_now_empty = {
        let Some(bucket) = inner.flights_by_digest.get_mut(&digest) else {
            return;
        };
        let Some(pos) = bucket.iter().position(|f| Arc::ptr_eq(f, flight)) else {
            return;
        };
        bucket.remove(pos);
        bucket.is_empty()
    };
    if map_entry_now_empty {
        inner.flights_by_digest.remove(&digest);
    }
    inner.flight_count -= 1;
    inner.flight_accounted_bytes -= flight.accounted_bytes;
}

fn remove_entry_locked(inner: &mut S2cFrameCacheInner, entry: &Arc<S2cFrameCacheEntry>) {
    let digest = entry.digest;
    let map_entry_now_empty = {
        let Some(bucket) = inner.entries_by_digest.get_mut(&digest) else {
            return;
        };
        bucket.retain(|e| !Arc::ptr_eq(e, entry));
        bucket.is_empty()
    };
    if map_entry_now_empty {
        inner.entries_by_digest.remove(&digest);
    }
}

/// Whether the entries bucket for `digest` still holds exactly the `Arc`s (in
/// order) captured in a lock-free snapshot. Caller must hold the cache lock.
/// This compares only lengths and `Arc` identities — never key bytes — so a
/// snapshot verified outside the lock stays valid under the lock iff this
/// holds, however large the keys in the bucket are.
fn entries_snapshot_matches_locked(
    inner: &S2cFrameCacheInner,
    digest: u64,
    snapshot: &[Arc<S2cFrameCacheEntry>],
) -> bool {
    match inner.entries_by_digest.get(&digest) {
        None => snapshot.is_empty(),
        Some(bucket) => {
            bucket.len() == snapshot.len()
                && bucket
                    .iter()
                    .zip(snapshot.iter())
                    .all(|(current, snapshotted)| Arc::ptr_eq(current, snapshotted))
        }
    }
}

/// Flight-bucket counterpart of [`entries_snapshot_matches_locked`]. Caller
/// must hold the cache lock; compares only lengths and `Arc` identities.
fn flights_snapshot_matches_locked(
    inner: &S2cFrameCacheInner,
    digest: u64,
    snapshot: &[Arc<S2cFrameFlight>],
) -> bool {
    match inner.flights_by_digest.get(&digest) {
        None => snapshot.is_empty(),
        Some(bucket) => {
            bucket.len() == snapshot.len()
                && bucket
                    .iter()
                    .zip(snapshot.iter())
                    .all(|(current, snapshotted)| Arc::ptr_eq(current, snapshotted))
        }
    }
}

/// Outcome of [`S2cFrameCache::insert_flight_locked`] (cache lock held).
enum FlightInsertLocked {
    Inserted(Arc<S2cFrameFlight>),
    /// The digest bucket changed between the caller's outside-lock snapshot
    /// verification and this locked insertion; the caller must drop the lock,
    /// re-snapshot, and re-verify its exact key outside the lock.
    StaleSnapshot,
    /// In-flight retention bound reached; caller falls back to live translation.
    Bypass,
}

/// Outcome of [`S2cFrameCache::remove_flight_and_insert_entry_locked`].
enum EntryInsertLocked {
    Inserted,
    /// The entries bucket changed since the caller's outside-lock dedup
    /// snapshot; no flight was removed and nothing was inserted or evicted.
    StaleSnapshot,
}

/// Outcome of `S2cFrameCache::begin_with_digest`. The cache lock is released before the leader
/// translates/compresses or any waiter sleeps, so there is no global lock during work.
pub(crate) enum S2cFrameCacheBegin<'a> {
    /// Exact-context hit: pre-cipher wire frame ready to enqueue (encrypts per-connection).
    Hit(Bytes),
    /// This caller became the single-flight leader for its key and must produce the frame,
    /// then call [`S2cFrameFlightLeader::complete`] (or drop the guard to fail the flight).
    Leader(S2cFrameFlightLeader<'a>),
    /// An identical miss is already in flight; the caller parks (without
    /// blocking its other I/O) until the flight's `watch` flips, then retries
    /// `begin` (hit, or become the next leader if the previous leader failed
    /// without caching). The `watch` value is retained after completion, so
    /// subscribing late never loses the wakeup: `borrow()` observes it.
    Wait(Arc<watch::Sender<bool>>),
    /// In-flight retention bound reached: retain nothing, translate live outside the cache.
    Bypass,
}

/// Leader handle for one in-flight cache miss. Dropping without `complete` fails the
/// flight (wakes waiters, caches nothing), so an error/panic can never wedge waiters.
pub(crate) struct S2cFrameFlightLeader<'a> {
    cache: &'a S2cFrameCache,
    flight: Arc<S2cFrameFlight>,
    completed: bool,
}

impl<'a> S2cFrameFlightLeader<'a> {
    /// Finish the flight: cache `wire` when `Some` (subject to the strict bounds) and wake
    /// all waiters. Only this leader's own flight is removed, even on digest collisions.
    pub(crate) fn complete(mut self, wire: Option<Bytes>) {
        self.finish(wire);
    }

    fn finish(&mut self, wire: Option<Bytes>) {
        if self.completed {
            return;
        }
        self.completed = true;
        let flight = self.flight.clone();
        let done = flight.done.clone();
        // Dedup against the digest bucket outside the lock, then build the
        // candidate outside the lock, at most once: candidate key clones are
        // `Arc`/`Bytes` refcounts only, and the wire itself is copied exactly
        // once, here on the leader and *after* the size/duplicate checks reject
        // cheaply — a frozen `BytesMut` (or a slice of a larger decoder frame)
        // may retain spare/parent capacity far beyond `wire.len()`, which the
        // accounted-byte bound cannot see, so the cache must never retain it
        // as-is. The pre-copy `snapshot_entries` is the first attempt's dedup
        // snapshot: an identical entry landing during the wire copy is caught
        // by the identity check at insertion, not by re-checking it here.
        let mut candidate: Option<Arc<S2cFrameCacheEntry>> = None;
        let mut snapshot_entries: Vec<Arc<S2cFrameCacheEntry>> = Vec::new();
        if let Some(wire) = wire {
            let accounted = flight.key.accounted_bytes(wire.len());
            if accounted <= self.cache.max_bytes {
                snapshot_entries = self.cache.snapshot_entries(flight.digest);
                if !snapshot_entries.iter().any(|e| e.key == *flight.key) {
                    let wire = Bytes::copy_from_slice(&wire);
                    candidate = Some(Arc::new(S2cFrameCacheEntry {
                        digest: flight.digest,
                        key: (*flight.key).clone(),
                        wire,
                        accounted_bytes: accounted,
                    }));
                }
            }
        }
        // Insert iff the bucket still holds exactly the dedup-verified `Arc`s
        // (identity check under the lock — no key bytes compared there). A
        // stale bucket drops the lock and retries from a fresh snapshot with
        // dedup re-verified outside the lock; the candidate `Arc` and its one
        // wire copy are reused, never recopied. After the bounded attempts the
        // candidate is abandoned (nothing cached) rather than spinning, and
        // the flight is removed below exactly as on the no-wire path.
        let mut handled = false;
        if let Some(entry) = &candidate {
            for attempt in 0..S2C_FRAME_CACHE_MAX_IDENTITY_ATTEMPTS {
                if attempt > 0 {
                    snapshot_entries = self.cache.snapshot_entries(flight.digest);
                    if snapshot_entries.iter().any(|e| e.key == *flight.key) {
                        break;
                    }
                }
                let inserted = {
                    let mut inner = self.cache.inner.lock();
                    matches!(
                        self.cache.remove_flight_and_insert_entry_locked(
                            &mut inner,
                            &flight,
                            &snapshot_entries,
                            entry,
                        ),
                        EntryInsertLocked::Inserted
                    )
                };
                if inserted {
                    handled = true;
                    break;
                }
            }
        }
        if !handled {
            let mut inner = self.cache.inner.lock();
            remove_flight_locked(&mut inner, &flight);
        }
        // watch state is retained, so late subscribers still observe completion.
        done.send_replace(true);
    }
}

impl Drop for S2cFrameFlightLeader<'_> {
    fn drop(&mut self) {
        self.finish(None);
    }
}

/// Bounded, cross-session cache of translated, compressed, PRE-cipher S2C Play wire frames
/// for provably pure broadcast packets.
///
/// Lookup is keyed O(1)-expected: [`S2cFrameCache::s2c_frame_digest`] computes a SipHash
/// digest (this cache's keyed `RandomState`) over the scalar context, biome map and full
/// body *before* any lock is taken, the lock only snapshots the one digest bucket's
/// `Arc`s (plus counters), and exact key equality (scalars + biome content + full body)
/// is verified *outside* the lock. A digest collision therefore only costs a failed
/// exact comparison in its bucket — it can never serve another key's wire bytes.
/// Insertions additionally identity-validate their snapshot under the lock
/// (bucket `Arc` identities only, never key bytes): a bucket that changed
/// since the outside-lock verification forces a bounded re-snapshot/retry, and
/// abandonment to the live/no-cache fallback once the retry bound is spent.
/// Hits clone only the `Bytes` refcount and copy no payload, and waiters/bypasses
/// copy nothing either. Only a leader pays for retention, exactly once and outside
/// the lock: its key body is an exact-sized copy (never a slice retaining a parent
/// decoder frame's backing, whose size the accounted-byte bound cannot see), its
/// biome map is an exact-sized `Arc` copy, and [`S2cFrameFlightLeader::complete`]
/// stores an exact-sized copy of the wire frame.
pub(crate) struct S2cFrameCache {
    inner: Mutex<S2cFrameCacheInner>,
    random_state: RandomState,
    max_entries: usize,
    max_bytes: usize,
    max_flights: usize,
    max_flight_bytes: usize,
    #[cfg(feature = "fleet-profile")]
    hits: AtomicU64,
    #[cfg(feature = "fleet-profile")]
    misses: AtomicU64,
    #[cfg(feature = "fleet-profile")]
    bypasses: AtomicU64,
    #[cfg(feature = "fleet-profile")]
    waits: AtomicU64,
    #[cfg(feature = "fleet-profile")]
    evictions: AtomicU64,
    #[cfg(feature = "fleet-profile")]
    hit_body_bytes: AtomicU64,
    #[cfg(feature = "fleet-profile")]
    hit_wire_bytes: AtomicU64,
    #[cfg(feature = "fleet-profile")]
    miss_body_bytes: AtomicU64,
}

/// Allow the fleet harness to compare bounds without rebuilding. Normal
/// binaries never read the benchmark environment.
#[cfg(feature = "fleet-profile")]
fn bench_cache_max_bytes() -> usize {
    match std::env::var("BEICHEN_BENCH_CACHE_MIB").as_deref() {
        Ok("8") => 8 * 1024 * 1024,
        Ok("16") => 16 * 1024 * 1024,
        _ => S2C_FRAME_CACHE_MAX_BYTES,
    }
}

impl Default for S2cFrameCache {
    fn default() -> Self {
        #[cfg(feature = "fleet-profile")]
        let max_bytes = bench_cache_max_bytes();
        #[cfg(not(feature = "fleet-profile"))]
        let max_bytes = S2C_FRAME_CACHE_MAX_BYTES;
        Self::with_limits(S2C_FRAME_CACHE_MAX_ENTRIES, max_bytes)
    }
}

impl S2cFrameCache {
    pub(crate) fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self::with_flight_limits(
            max_entries,
            max_bytes,
            S2C_FRAME_CACHE_MAX_FLIGHTS,
            S2C_FRAME_CACHE_MAX_FLIGHT_BYTES.min(max_bytes),
        )
    }

    pub(crate) fn with_flight_limits(
        max_entries: usize,
        max_bytes: usize,
        max_flights: usize,
        max_flight_bytes: usize,
    ) -> Self {
        Self {
            inner: Mutex::new(S2cFrameCacheInner::default()),
            random_state: RandomState::new(),
            max_entries: max_entries.max(1),
            max_bytes,
            max_flights: max_flights.max(1),
            max_flight_bytes,
            #[cfg(feature = "fleet-profile")]
            hits: AtomicU64::new(0),
            #[cfg(feature = "fleet-profile")]
            misses: AtomicU64::new(0),
            #[cfg(feature = "fleet-profile")]
            bypasses: AtomicU64::new(0),
            #[cfg(feature = "fleet-profile")]
            waits: AtomicU64::new(0),
            #[cfg(feature = "fleet-profile")]
            evictions: AtomicU64::new(0),
            #[cfg(feature = "fleet-profile")]
            hit_body_bytes: AtomicU64::new(0),
            #[cfg(feature = "fleet-profile")]
            hit_wire_bytes: AtomicU64::new(0),
            #[cfg(feature = "fleet-profile")]
            miss_body_bytes: AtomicU64::new(0),
        }
    }

    // Fleet counters are compiled out unless `fleet-profile` is enabled, so the
    // production cache path pays only the (already-required) calls below.
    #[inline]
    fn note_hit(&self, body_len: usize, wire_len: usize) {
        #[cfg(feature = "fleet-profile")]
        {
            self.hits.fetch_add(1, Ordering::Relaxed);
            self.hit_body_bytes
                .fetch_add(body_len as u64, Ordering::Relaxed);
            self.hit_wire_bytes
                .fetch_add(wire_len as u64, Ordering::Relaxed);
        }
        #[cfg(not(feature = "fleet-profile"))]
        {
            let _ = (body_len, wire_len);
        }
    }

    #[inline]
    fn note_miss(&self, body_len: usize) {
        #[cfg(feature = "fleet-profile")]
        {
            self.misses.fetch_add(1, Ordering::Relaxed);
            self.miss_body_bytes
                .fetch_add(body_len as u64, Ordering::Relaxed);
        }
        #[cfg(not(feature = "fleet-profile"))]
        {
            let _ = body_len;
        }
    }

    #[inline]
    fn note_wait(&self) {
        #[cfg(feature = "fleet-profile")]
        {
            self.waits.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    fn note_bypass(&self) {
        #[cfg(feature = "fleet-profile")]
        {
            self.bypasses.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    fn note_eviction(&self) {
        #[cfg(feature = "fleet-profile")]
        {
            self.evictions.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Fleet-harness snapshot: cumulative hits/misses/bypasses/waits/evictions and
    /// hit/miss body+wire bytes, plus current entries, cached body/wire bytes,
    /// total accounted bytes, in-flight count/bytes, and the configured bounds.
    #[cfg(feature = "fleet-profile")]
    pub(crate) fn fleet_stats(&self) -> Vec<(&'static str, u64)> {
        let inner = self.inner.lock();
        let cached_body_bytes = inner
            .entry_order
            .iter()
            .map(|e| e.key.body.len() as u64)
            .sum();
        let cached_wire_bytes: u64 = inner.entry_order.iter().map(|e| e.wire.len() as u64).sum();
        vec![
            ("s2c_cache_hits", self.hits.load(Ordering::Relaxed)),
            ("s2c_cache_misses", self.misses.load(Ordering::Relaxed)),
            ("s2c_cache_bypasses", self.bypasses.load(Ordering::Relaxed)),
            ("s2c_cache_waits", self.waits.load(Ordering::Relaxed)),
            ("s2c_cache_evictions", self.evictions.load(Ordering::Relaxed)),
            (
                "s2c_cache_hit_body_bytes",
                self.hit_body_bytes.load(Ordering::Relaxed),
            ),
            (
                "s2c_cache_hit_wire_bytes",
                self.hit_wire_bytes.load(Ordering::Relaxed),
            ),
            (
                "s2c_cache_miss_body_bytes",
                self.miss_body_bytes.load(Ordering::Relaxed),
            ),
            ("s2c_cache_cached_body_bytes", cached_body_bytes),
            ("s2c_cache_cached_wire_bytes", cached_wire_bytes),
            ("s2c_cache_entries", inner.entry_order.len() as u64),
            (
                "s2c_cache_total_accounted_bytes",
                inner.total_accounted_bytes as u64,
            ),
            (
                "s2c_cache_flights",
                inner.flight_count as u64,
            ),
            (
                "s2c_cache_in_flight_bytes",
                inner.flight_accounted_bytes as u64,
            ),
            ("s2c_cache_max_bytes", self.max_bytes as u64),
            ("s2c_cache_max_entries", self.max_entries as u64),
            ("s2c_cache_max_flights", self.max_flights as u64),
            (
                "s2c_cache_max_flight_bytes",
                self.max_flight_bytes as u64,
            ),
        ]
    }

    /// Keyed digest of the exact cache key, computed with this cache's `RandomState`.
    /// Must be called before taking the cache lock (it hashes the full body/biome).
    /// Digest equality is only a bucket hint: sharing always re-verifies exact equality.
    pub(crate) fn s2c_frame_digest(
        &self,
        context: &S2cFrameCacheContext,
        biome_map: &[i32],
        body: &[u8],
    ) -> u64 {
        self.random_state.hash_one((context, biome_map, body))
    }

    fn snapshot_buckets(
        &self,
        digest: u64,
    ) -> (
        Vec<Arc<S2cFrameCacheEntry>>,
        Vec<Arc<S2cFrameFlight>>,
        usize,
        usize,
    ) {
        let inner = self.inner.lock();
        let entries = inner
            .entries_by_digest
            .get(&digest)
            .cloned()
            .unwrap_or_default();
        let flights = inner
            .flights_by_digest
            .get(&digest)
            .cloned()
            .unwrap_or_default();
        (
            entries,
            flights,
            inner.flight_count,
            inner.flight_accounted_bytes,
        )
    }

    fn snapshot_entries(&self, digest: u64) -> Vec<Arc<S2cFrameCacheEntry>> {
        let inner = self.inner.lock();
        inner
            .entries_by_digest
            .get(&digest)
            .cloned()
            .unwrap_or_default()
    }

    /// Insert a new flight for `key` iff both digest buckets still hold exactly
    /// the `Arc`s the caller verified outside the lock (identity check under
    /// the lock; no key bytes are compared here) and the in-flight bounds hold.
    /// A bucket that changed since the snapshot is `StaleSnapshot` — notably a
    /// concurrent exact-key flight landing between snapshot and lock can never
    /// be duplicated by this insertion. Caller must hold the cache lock.
    fn insert_flight_locked(
        &self,
        inner: &mut S2cFrameCacheInner,
        digest: u64,
        snapshot_entries: &[Arc<S2cFrameCacheEntry>],
        snapshot_flights: &[Arc<S2cFrameFlight>],
        key: Arc<S2cFrameCacheKey>,
        accounted_flight: usize,
    ) -> FlightInsertLocked {
        if inner.flight_count >= self.max_flights
            || inner
                .flight_accounted_bytes
                .saturating_add(accounted_flight)
                > self.max_flight_bytes
        {
            return FlightInsertLocked::Bypass;
        }
        if !entries_snapshot_matches_locked(inner, digest, snapshot_entries)
            || !flights_snapshot_matches_locked(inner, digest, snapshot_flights)
        {
            return FlightInsertLocked::StaleSnapshot;
        }
        let (done_tx, _done_rx) = watch::channel(false);
        let flight = Arc::new(S2cFrameFlight {
            digest,
            key,
            done: Arc::new(done_tx),
            accounted_bytes: accounted_flight,
        });
        inner
            .flights_by_digest
            .entry(digest)
            .or_default()
            .push(flight.clone());
        inner.flight_count += 1;
        inner.flight_accounted_bytes += accounted_flight;
        FlightInsertLocked::Inserted(flight)
    }

    /// Remove `flight` and insert `entry` iff the entries bucket still holds
    /// exactly the `Arc`s the caller dedup-verified outside the lock (identity
    /// check under the lock; no key bytes are compared here). On a stale
    /// snapshot nothing is removed, inserted, or evicted, so the caller can
    /// retry from a fresh snapshot with its flight still registered. On
    /// success the flight removal and the insertion are one locked step.
    /// Caller must hold the cache lock.
    fn remove_flight_and_insert_entry_locked(
        &self,
        inner: &mut S2cFrameCacheInner,
        flight: &Arc<S2cFrameFlight>,
        snapshot_entries: &[Arc<S2cFrameCacheEntry>],
        entry: &Arc<S2cFrameCacheEntry>,
    ) -> EntryInsertLocked {
        if !entries_snapshot_matches_locked(inner, entry.digest, snapshot_entries) {
            return EntryInsertLocked::StaleSnapshot;
        }
        remove_flight_locked(inner, flight);
        // FIFO eviction until the new entry fits both strict bounds. Eviction
        // removes the victim from its own digest bucket (collisions included).
        while !inner.entry_order.is_empty()
            && (inner.entry_order.len() >= self.max_entries
                || inner
                    .total_accounted_bytes
                    .saturating_add(entry.accounted_bytes)
                    > self.max_bytes)
        {
            let evicted = inner.entry_order.pop_front().expect("checked non-empty");
            inner.total_accounted_bytes -= evicted.accounted_bytes;
            remove_entry_locked(inner, &evicted);
            self.note_eviction();
        }
        if inner.entry_order.len() < self.max_entries
            && inner
                .total_accounted_bytes
                .saturating_add(entry.accounted_bytes)
                <= self.max_bytes
        {
            inner.total_accounted_bytes += entry.accounted_bytes;
            inner.entry_order.push_back(entry.clone());
            inner
                .entries_by_digest
                .entry(entry.digest)
                .or_default()
                .push(entry.clone());
        }
        EntryInsertLocked::Inserted
    }

    /// Test-only convenience wrapper (production callers precompute the digest once
    /// and reuse it across single-flight retries via `begin_with_digest`).
    #[cfg(test)]
    pub(crate) fn begin(
        &self,
        context: &S2cFrameCacheContext,
        biome_map: &[i32],
        body: &[u8],
    ) -> S2cFrameCacheBegin<'_> {
        let digest = self.s2c_frame_digest(context, biome_map, body);
        self.begin_impl(digest, context, biome_map, body)
    }

    /// `begin` with a precomputed digest (e.g. a single-flight follower reuses
    /// the digest from its first attempt instead of re-hashing a large body after waking).
    pub(crate) fn begin_with_digest(
        &self,
        digest: u64,
        context: &S2cFrameCacheContext,
        biome_map: &[i32],
        body: &[u8],
    ) -> S2cFrameCacheBegin<'_> {
        self.begin_impl(digest, context, biome_map, body)
    }

    fn begin_impl(
        &self,
        digest: u64,
        context: &S2cFrameCacheContext,
        biome_map: &[i32],
        body: &[u8],
    ) -> S2cFrameCacheBegin<'_> {
        let mut prepared: Option<Arc<S2cFrameCacheKey>> = None;
        // Bounded snapshot-identity attempts. Each attempt verifies the exact
        // key outside the lock against one bucket snapshot, then inserts the
        // flight under the lock only if both buckets still hold exactly those
        // `Arc`s (identity check — no potentially huge key bytes are ever
        // compared under the lock). A concurrent exact-key flight/entry
        // landing between snapshot and lock therefore yields a stale attempt
        // and a fresh outside-lock re-verification (hit/wait/leader), never a
        // duplicate leader; a bucket that keeps changing exhausts the bound
        // and falls back to `Bypass` (live translation, nothing retained)
        // instead of spinning.
        for _attempt in 0..S2C_FRAME_CACHE_MAX_IDENTITY_ATTEMPTS {
            let (entries, flights, flight_count, flight_bytes) = self.snapshot_buckets(digest);
            // Exact verification outside the lock, digest-bucket candidates only.
            for entry in &entries {
                if entry.key.matches(context, biome_map, body) {
                    self.note_hit(body.len(), entry.wire.len());
                    return S2cFrameCacheBegin::Hit(entry.wire.clone());
                }
            }
            for flight in &flights {
                if flight.key.matches(context, biome_map, body) {
                    self.note_wait();
                    return S2cFrameCacheBegin::Wait(flight.done.clone());
                }
            }
            // Miss (in this snapshot). Honour the in-flight retention bound before
            // copying/retaining anything for a new flight.
            let accounted_flight = body
                .len()
                .saturating_add(biome_map.len().saturating_mul(4))
                .saturating_add(S2C_FRAME_CACHE_ENTRY_OVERHEAD_BYTES);
            if flight_count >= self.max_flights
                || flight_bytes.saturating_add(accounted_flight) > self.max_flight_bytes
            {
                self.note_bypass();
                return S2cFrameCacheBegin::Bypass;
            }
            // Leader candidate key: built outside the lock, at most once (the
            // `prepared` key is reused across a stale re-snapshot, so this copy
            // happens exactly once). Hits/waiters/bypasses above copy nothing.
            // The body copy is unconditional: `body` is a slice that may be a
            // sub-slice of a much larger decoder-frame backing, and retaining that
            // slice would pin the whole backing while the byte bound only accounts
            // `body.len()`. `copy_from_slice` retains an exact-sized allocation.
            let key = match &prepared {
                Some(k) => k.clone(),
                None => {
                    let stored_body = Bytes::copy_from_slice(body);
                    let k = Arc::new(S2cFrameCacheKey {
                        context: *context,
                        biome_map: Arc::from(biome_map),
                        body: stored_body,
                    });
                    prepared = Some(k.clone());
                    k
                }
            };
            // Lock released at the end of this block, before the leader is
            // handed out and before any stale retry re-snapshots.
            let outcome = {
                let mut inner = self.inner.lock();
                self.insert_flight_locked(
                    &mut inner,
                    digest,
                    &entries,
                    &flights,
                    key,
                    accounted_flight,
                )
            };
            match outcome {
                FlightInsertLocked::Inserted(flight) => {
                    self.note_miss(body.len());
                    return S2cFrameCacheBegin::Leader(S2cFrameFlightLeader {
                        cache: self,
                        flight,
                        completed: false,
                    });
                }
                FlightInsertLocked::Bypass => {
                    self.note_bypass();
                    return S2cFrameCacheBegin::Bypass;
                }
                // Bucket changed under us: drop (already done) and re-verify
                // exactly against a fresh snapshot. No recopy: `prepared` is kept.
                FlightInsertLocked::StaleSnapshot => continue,
            }
        }
        self.note_bypass();
        S2cFrameCacheBegin::Bypass
    }
}

/// Shared O(1) backend readiness coordinator for Restart-Limbo.
///
/// Spawns at most **one** Minecraft Status-ping probe task per restarting backend regardless of
/// whether 1 or 500 players are waiting in Restart-Limbo, and allocates staggered reconnect wave
/// tickets so crowds rejoin smoothly without thundering-herd login spikes.
#[derive(Default)]
pub struct ReconnectProbeCoordinator {
    groups: Mutex<FxHashMap<String, Arc<BackendProbeGroup>>>,
}

struct BackendProbeGroup {
    ready_tx: watch::Sender<Option<Instant>>,
    waiters: AtomicUsize,
    stagger_ticket: AtomicU64,
}

/// RAII subscription to a backend's shared readiness probe.
/// When the last waiter drops, the background probe task exits automatically on its next tick.
pub struct ReconnectProbeSubscription {
    group: Arc<BackendProbeGroup>,
    pub ready_rx: watch::Receiver<Option<Instant>>,
}

impl ReconnectProbeSubscription {
    /// Claim a monotonic stagger slot within the current readiness wave (`0, 1, 2, ...`).
    pub fn claim_stagger_slot(&self) -> u64 {
        self.group.stagger_ticket.fetch_add(1, Ordering::Relaxed)
    }

    /// Number of players currently waiting on this backend's probe.
    pub fn waiter_count(&self) -> usize {
        self.group.waiters.load(Ordering::Relaxed)
    }
}

impl Drop for ReconnectProbeSubscription {
    fn drop(&mut self) {
        self.group.waiters.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Check whether a Minecraft Status JSON response indicates a backend that is still booting
/// (e.g. Paper `"Server is still starting! Please wait before reconnecting."`).
pub fn status_json_is_still_starting(val: &serde_json::Value) -> bool {
    let mut text = String::new();
    collect_json_text(val.get("description"), &mut text);
    let lower = text.to_ascii_lowercase();
    lower.contains("still starting")
        || lower.contains("starting up")
        || lower.contains("aún iniciando")
        || lower.contains("iniciando servidor")
        || lower.contains("reiniciando")
}

fn collect_json_text(val: Option<&serde_json::Value>, out: &mut String) {
    let Some(v) = val else { return };
    match v {
        serde_json::Value::String(s) => {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(s);
        }
        serde_json::Value::Object(map) => {
            if let Some(t) = map.get("text").and_then(|x| x.as_str()) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(t);
            }
            if let Some(extra) = map.get("extra").and_then(|x| x.as_array()) {
                for item in extra {
                    collect_json_text(Some(item), out);
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                collect_json_text(Some(item), out);
            }
        }
        _ => {}
    }
}

impl ReconnectProbeCoordinator {
    /// Subscribe to readiness updates for `server_name` (`addr`). Spawns a single shared probe
    /// task if none is active for this server.
    pub fn subscribe(
        &self,
        server_name: &str,
        addr: &str,
        poll_ms: u64,
        ready_delay_ms: u64,
    ) -> ReconnectProbeSubscription {
        let key = server_name.to_ascii_lowercase();
        let mut guard = self.groups.lock();
        if let Some(existing) = guard.get(&key)
            && existing.waiters.load(Ordering::Acquire) > 0
        {
            existing.waiters.fetch_add(1, Ordering::AcqRel);
            return ReconnectProbeSubscription {
                group: Arc::clone(existing),
                ready_rx: existing.ready_tx.subscribe(),
            };
        }

        let (ready_tx, ready_rx) = watch::channel(None);
        let group = Arc::new(BackendProbeGroup {
            ready_tx,
            waiters: AtomicUsize::new(1),
            stagger_ticket: AtomicU64::new(0),
        });
        guard.insert(key.clone(), Arc::clone(&group));
        drop(guard);

        let group_task = Arc::clone(&group);
        let addr_owned = addr.to_owned();
        let srv_owned = server_name.to_owned();
        let poll_dur = Duration::from_millis(poll_ms.max(100));
        let settle_dur = Duration::from_millis(ready_delay_ms);

        tokio::spawn(async move {
            let probe_timeout = Duration::from_millis(1200);
            let mut interval = tokio::time::interval(poll_dur);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Allow immediate first probe after one short interval so entering Limbo doesn't
            // race against a still-closing server on the exact instant of disconnect.
            interval.tick().await;

            let mut was_ready = false;
            loop {
                interval.tick().await;
                if group_task.waiters.load(Ordering::Acquire) == 0 {
                    tracing::debug!(server = %srv_owned, "shared Restart-Limbo probe stopped (0 waiters)");
                    break;
                }

                let healthy = match probe_backend_status(&addr_owned, probe_timeout).await {
                    Ok(info) => !status_json_is_still_starting(&info.raw_json),
                    Err(_) => false,
                };

                if healthy {
                    if !was_ready {
                        if !settle_dur.is_zero() {
                            tokio::time::sleep(settle_dur).await;
                            if group_task.waiters.load(Ordering::Acquire) == 0 {
                                break;
                            }
                            let still_healthy = match probe_backend_status(&addr_owned, probe_timeout).await {
                                Ok(info) => !status_json_is_still_starting(&info.raw_json),
                                Err(_) => false,
                            };
                            if !still_healthy {
                                continue;
                            }
                        }
                        was_ready = true;
                        group_task.stagger_ticket.store(0, Ordering::Relaxed);
                        let _ = group_task.ready_tx.send(Some(Instant::now()));
                        tracing::info!(
                            server = %srv_owned,
                            waiters = group_task.waiters.load(Ordering::Relaxed),
                            "shared Restart-Limbo probe detected backend ready"
                        );
                    }
                } else if was_ready {
                    was_ready = false;
                    group_task.stagger_ticket.store(0, Ordering::Relaxed);
                    let _ = group_task.ready_tx.send(None);
                }
            }
        });

        ReconnectProbeSubscription { group, ready_rx }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_context() -> S2cFrameCacheContext {
        S2cFrameCacheContext {
            backend_ver: ProtocolVersion::V26_4,
            client_ver: ProtocolVersion::V1_21_11,
            src_packet_id: 42,
            sections: 24,
            min_y: -64,
            threshold: Some(256),
            level: 2,
        }
    }

    fn complete_leader(
        cache: &S2cFrameCache,
        context: &S2cFrameCacheContext,
        biome_map: &[i32],
        body: &[u8],
        wire: Option<Bytes>,
    ) {
        match cache.begin(context, biome_map, body) {
            S2cFrameCacheBegin::Leader(guard) => guard.complete(wire),
            S2cFrameCacheBegin::Hit(_) => panic!("expected leader on miss"),
            S2cFrameCacheBegin::Wait(_) => panic!("expected leader on miss"),
            S2cFrameCacheBegin::Bypass => panic!("expected leader on miss"),
        }
    }

    fn assert_miss(
        cache: &S2cFrameCache,
        context: &S2cFrameCacheContext,
        biome_map: &[i32],
        body: &[u8],
    ) {
        match cache.begin(context, biome_map, body) {
            S2cFrameCacheBegin::Leader(guard) => guard.complete(None),
            S2cFrameCacheBegin::Hit(_) => panic!("expected miss, got hit"),
            S2cFrameCacheBegin::Wait(_) => panic!("expected miss, got flight waiter"),
            S2cFrameCacheBegin::Bypass => panic!("expected miss, got bypass"),
        }
    }

    fn assert_hit(
        cache: &S2cFrameCache,
        context: &S2cFrameCacheContext,
        biome_map: &[i32],
        body: &[u8],
    ) -> Bytes {
        match cache.begin(context, biome_map, body) {
            S2cFrameCacheBegin::Hit(wire) => wire,
            S2cFrameCacheBegin::Leader(guard) => {
                guard.complete(None);
                panic!("expected hit, got miss");
            }
            S2cFrameCacheBegin::Wait(_) => panic!("expected hit, got flight waiter"),
            S2cFrameCacheBegin::Bypass => panic!("expected hit, got bypass"),
        }
    }

    #[test]
    fn cache_hit_returns_identical_wire_frame() {
        let cache = S2cFrameCache::default();
        let ctx = base_context();
        let biome = [3, 1, 4];
        let wire = Bytes::copy_from_slice(&[9u8; 64]);
        complete_leader(&cache, &ctx, &biome, b"chunk-body", Some(wire.clone()));
        assert_eq!(assert_hit(&cache, &ctx, &biome, b"chunk-body"), wire);
    }

    #[test]
    fn cache_misses_on_any_exact_context_or_body_change() {
        let cache = S2cFrameCache::default();
        let ctx = base_context();
        let biome = [3, 1, 4, 1, 5];
        complete_leader(
            &cache,
            &ctx,
            &biome,
            b"body",
            Some(Bytes::copy_from_slice(b"wire")),
        );

        // Body bytes differ (same length, and longer).
        assert_miss(&cache, &ctx, &biome, b"bodx");
        assert_miss(&cache, &ctx, &biome, b"body!");

        // Biome map content differs (same length, and different length).
        assert_miss(&cache, &ctx, &[3, 1, 4, 1, 6], b"body");
        assert_miss(&cache, &ctx, &[3, 1, 4], b"body");
        assert_miss(&cache, &ctx, &[], b"body");

        // Every scalar context field.
        let mut changed = base_context();
        changed.backend_ver = ProtocolVersion::V26_3;
        assert_miss(&cache, &changed, &biome, b"body");
        let mut changed = base_context();
        changed.client_ver = ProtocolVersion::V26_2;
        assert_miss(&cache, &changed, &biome, b"body");
        let mut changed = base_context();
        changed.src_packet_id = 43;
        assert_miss(&cache, &changed, &biome, b"body");
        let mut changed = base_context();
        changed.sections = 16;
        assert_miss(&cache, &changed, &biome, b"body");
        let mut changed = base_context();
        changed.min_y = 0;
        assert_miss(&cache, &changed, &biome, b"body");
        let mut changed = base_context();
        changed.threshold = Some(512);
        assert_miss(&cache, &changed, &biome, b"body");
        let mut changed = base_context();
        changed.threshold = None;
        assert_miss(&cache, &changed, &biome, b"body");
        let mut changed = base_context();
        changed.level = 9;
        assert_miss(&cache, &changed, &biome, b"body");

        // The original entry is untouched by all probes above.
        assert_eq!(assert_hit(&cache, &ctx, &biome, b"body").as_ref(), b"wire");
    }

    #[test]
    fn cache_enforces_entry_bound_with_fifo_eviction() {
        let cache = S2cFrameCache::with_limits(3, 1_000_000);
        let ctx = base_context();
        for i in 0..4u8 {
            let body = [i; 8];
            complete_leader(
                &cache,
                &ctx,
                &[],
                &body,
                Some(Bytes::copy_from_slice(&[i; 16])),
            );
        }
        assert_eq!(cache.inner.lock().entry_order.len(), 3);
        // Oldest evicted; the newest three remain.
        assert_miss(&cache, &ctx, &[], &[0u8; 8]);
        for i in 1..4u8 {
            assert_eq!(assert_hit(&cache, &ctx, &[], &[i; 8]).len(), 16);
        }
    }

    #[test]
    fn cache_enforces_byte_bound_and_rejects_oversize_entry() {
        // Accounted per entry below: wire 100 + body 10 + biome 0 + overhead 128 = 238.
        let cache = S2cFrameCache::with_limits(100, 256);
        let ctx = base_context();
        complete_leader(
            &cache,
            &ctx,
            &[],
            b"0123456789",
            Some(Bytes::copy_from_slice(&vec![1u8; 100])),
        );
        assert_eq!(cache.inner.lock().entry_order.len(), 1);
        // Second entry would exceed 256 total bytes, so the first is evicted.
        complete_leader(
            &cache,
            &ctx,
            &[],
            b"abcdefghij",
            Some(Bytes::copy_from_slice(&vec![2u8; 100])),
        );
        let inner = cache.inner.lock();
        assert_eq!(inner.entry_order.len(), 1);
        assert_eq!(inner.total_accounted_bytes, 238);
        drop(inner);
        assert_miss(&cache, &ctx, &[], b"0123456789");

        // A single entry larger than the whole budget is never stored (flight still completes).
        let oversize = S2cFrameCache::with_limits(100, 256);
        complete_leader(
            &oversize,
            &ctx,
            &[],
            b"0123456789",
            Some(Bytes::copy_from_slice(&vec![3u8; 200])),
        );
        assert_eq!(oversize.inner.lock().entry_order.len(), 0);
        assert_miss(&oversize, &ctx, &[], b"0123456789");
    }

    #[test]
    fn cache_stores_exact_sized_body_copy_not_giant_backing() {
        let cache = S2cFrameCache::default();
        let ctx = base_context();
        let hit = {
            let big = vec![0xABu8; 100_000];
            complete_leader(
                &cache,
                &ctx,
                &[],
                &big[50_000..50_010],
                Some(Bytes::copy_from_slice(b"wire")),
            );
            // Stored key holds only the 10-byte slice copy, not the 100 KiB backing.
            assert_eq!(cache.inner.lock().entry_order[0].key.body.len(), 10);
            assert_hit(&cache, &ctx, &[], &[0xABu8; 10])
        };
        assert_eq!(hit.as_ref(), b"wire");
    }

    #[tokio::test]
    async fn cache_single_flight_waiter_wakes_on_complete_and_on_drop() {
        let cache = Arc::new(S2cFrameCache::default());
        let ctx = base_context();

        // Leader in flight: an identical concurrent begin waits instead of duplicating work.
        let leader = match cache.begin(&ctx, &[], b"body") {
            S2cFrameCacheBegin::Leader(guard) => guard,
            _ => panic!("expected leader"),
        };
        let done = match cache.begin(&ctx, &[], b"body") {
            S2cFrameCacheBegin::Wait(done) => done,
            _ => panic!("expected flight waiter"),
        };
        let waiter = {
            let mut rx = done.subscribe();
            tokio::spawn(async move {
                loop {
                    if *rx.borrow() {
                        break;
                    }
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            })
        };
        leader.complete(Some(Bytes::copy_from_slice(b"wire")));
        tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("waiter should wake on complete")
            .unwrap();
        assert_eq!(assert_hit(&cache, &ctx, &[], b"body").as_ref(), b"wire");

        // A dropped leader (error path) also wakes waiters and caches nothing.
        let ctx2 = S2cFrameCacheContext {
            src_packet_id: 99,
            ..ctx
        };
        let leader2 = match cache.begin(&ctx2, &[], b"other") {
            S2cFrameCacheBegin::Leader(guard) => guard,
            _ => panic!("expected leader"),
        };
        let done2 = match cache.begin(&ctx2, &[], b"other") {
            S2cFrameCacheBegin::Wait(done) => done,
            _ => panic!("expected flight waiter"),
        };
        drop(leader2);
        let mut rx2 = done2.subscribe();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if *rx2.borrow() {
                    break;
                }
                if rx2.changed().await.is_err() {
                    break;
                }
            }
        })
        .await
        .expect("waiter should wake on leader drop");
        assert_miss(&cache, &ctx2, &[], b"other");

        // Late subscribers observe the retained completion value immediately
        // (the session's parked-follower retry relies on this instead of
        // parking on an already-spent watch).
        assert!(*done2.subscribe().borrow());
    }

    #[test]
    fn cache_digest_is_stable_within_one_cache_and_key_sensitive() {
        let cache = S2cFrameCache::default();
        let ctx = base_context();
        let d1 = cache.s2c_frame_digest(&ctx, &[3, 1, 4], b"chunk-body");
        // Same cache (same keyed RandomState) is deterministic.
        assert_eq!(d1, cache.s2c_frame_digest(&ctx, &[3, 1, 4], b"chunk-body"));
        // Any exact-key component changes the digest (bucket hint only).
        assert_ne!(d1, cache.s2c_frame_digest(&ctx, &[3, 1, 4], b"chunk-bodx"));
        assert_ne!(d1, cache.s2c_frame_digest(&ctx, &[3, 1, 5], b"chunk-body"));
        assert_ne!(d1, cache.s2c_frame_digest(&ctx, &[3, 1], b"chunk-body"));
        let mut changed = base_context();
        changed.level = 9;
        assert_ne!(
            d1,
            cache.s2c_frame_digest(&changed, &[3, 1, 4], b"chunk-body")
        );
    }

    #[test]
    fn cache_forged_digest_collision_never_serves_wrong_bytes() {
        // Forge one digest for distinct keys: sharing must still require exact
        // equality of scalars + biome content + full body, for entries and flights.
        const FORGED: u64 = 0xDEAD_BEEF;
        let cache = S2cFrameCache::default();
        let ctx = base_context();
        // Local fn (not a closure capturing `&ctx`): the returned guard's lifetime
        // is tied only to the cache borrow; `ctx`/biome/body are used for the call
        // only (the leader key copies them), so they must not constrain the guard.
        fn leader<'c>(
            cache: &'c S2cFrameCache,
            digest: u64,
            ctx: &S2cFrameCacheContext,
            biome: &[i32],
            body: &[u8],
        ) -> S2cFrameFlightLeader<'c> {
            match cache.begin_with_digest(digest, ctx, biome, body) {
                S2cFrameCacheBegin::Leader(guard) => guard,
                _ => panic!("distinct key under forged digest must lead, not share"),
            }
        }
        leader(&cache, FORGED, &ctx, &[1, 2], b"body-a")
            .complete(Some(Bytes::copy_from_slice(b"wire-a")));
        // Same digest+body, different biome: miss. Different body: miss.
        leader(&cache, FORGED, &ctx, &[1, 3], b"body-a")
            .complete(Some(Bytes::copy_from_slice(b"wire-biome")));
        leader(&cache, FORGED, &ctx, &[1, 2], b"body-b")
            .complete(Some(Bytes::copy_from_slice(b"wire-b")));
        let biome12: [i32; 2] = [1, 2];
        let biome13: [i32; 2] = [1, 3];
        for (biome, body, wire) in [
            (&biome12[..], &b"body-a"[..], &b"wire-a"[..]),
            (&biome13[..], &b"body-a"[..], &b"wire-biome"[..]),
            (&biome12[..], &b"body-b"[..], &b"wire-b"[..]),
        ] {
            match cache.begin_with_digest(FORGED, &ctx, biome, body) {
                S2cFrameCacheBegin::Hit(hit) => assert_eq!(hit.as_ref(), wire),
                _ => panic!("exact key must hit its own wire under forged digest"),
            }
        }
        // Flight collision: a distinct in-flight key is not joined, and completing
        // one flight removes only its own flight from the shared bucket.
        let flight_c = leader(&cache, FORGED, &ctx, &[1, 2], b"body-c");
        let flight_d = leader(&cache, FORGED, &ctx, &[1, 2], b"body-d");
        drop(flight_c);
        match cache.begin_with_digest(FORGED, &ctx, &[1, 2], b"body-d") {
            S2cFrameCacheBegin::Wait(_) => {}
            _ => panic!("surviving colliding flight must still be waitable"),
        }
        match cache.begin_with_digest(FORGED, &ctx, &[1, 2], b"body-c") {
            S2cFrameCacheBegin::Leader(guard) => guard.complete(None),
            _ => panic!("dropped colliding flight must be cleaned up"),
        }
        flight_d.complete(Some(Bytes::copy_from_slice(b"wire-d")));
        match cache.begin_with_digest(FORGED, &ctx, &[1, 2], b"body-d") {
            S2cFrameCacheBegin::Hit(hit) => assert_eq!(hit.as_ref(), b"wire-d"),
            _ => panic!("completed colliding flight must cache its own wire"),
        }
    }

    #[test]
    fn cache_stale_snapshot_insertions_never_duplicate_leader_or_entry() {
        // Deterministic interleavings at the two snapshot -> lock insertion
        // points, under one forged digest (the existing collision helper):
        // snapshot taken, a concurrent exact-key caller lands, then the stale
        // caller's locked insertion is attempted. Neither insertion may land.
        const FORGED: u64 = 0x57A1_E5;
        let ctx = base_context();
        let biome: [i32; 2] = [1, 2];
        let body: &[u8] = b"body-race";

        // --- begin: stale flight insertion must not duplicate the live leader.
        let cache = S2cFrameCache::default();
        let (snap_entries, snap_flights, _, _) = cache.snapshot_buckets(FORGED);
        assert!(snap_entries.is_empty() && snap_flights.is_empty());
        let leader = match cache.begin_with_digest(FORGED, &ctx, &biome, body) {
            S2cFrameCacheBegin::Leader(guard) => guard,
            _ => panic!("first exact-key caller must lead"),
        };
        // The stale caller's prepared key (built outside the lock exactly as
        // `begin_impl` builds it) must be refused as stale, leaving the live
        // flight untouched.
        let prepared_key = Arc::new(S2cFrameCacheKey {
            context: ctx,
            biome_map: Arc::from(biome.as_slice()),
            body: Bytes::copy_from_slice(body),
        });
        let accounted_flight = body
            .len()
            .saturating_add(biome.len().saturating_mul(4))
            .saturating_add(S2C_FRAME_CACHE_ENTRY_OVERHEAD_BYTES);
        {
            let mut inner = cache.inner.lock();
            match cache.insert_flight_locked(
                &mut inner,
                FORGED,
                &snap_entries,
                &snap_flights,
                prepared_key,
                accounted_flight,
            ) {
                FlightInsertLocked::StaleSnapshot => {}
                _ => panic!("stale snapshot must not insert a duplicate leader"),
            }
            assert_eq!(inner.flight_count, 1);
            assert_eq!(inner.flights_by_digest[&FORGED].len(), 1);
            assert!(Arc::ptr_eq(
                &inner.flights_by_digest[&FORGED][0],
                &leader.flight
            ));
        }
        // A fresh begin for the exact key joins the live flight, not a duplicate.
        match cache.begin_with_digest(FORGED, &ctx, &biome, body) {
            S2cFrameCacheBegin::Wait(done) => {
                assert!(Arc::ptr_eq(&done, &leader.flight.done))
            }
            _ => panic!("exact-key caller must wait on the surviving flight"),
        }
        leader.complete(Some(Bytes::copy_from_slice(b"wire-race")));
        match cache.begin_with_digest(FORGED, &ctx, &biome, body) {
            S2cFrameCacheBegin::Hit(hit) => assert_eq!(hit.as_ref(), b"wire-race"),
            _ => panic!("surviving flight must cache its wire"),
        }

        // --- finish: stale entry insertion must not duplicate the landed entry.
        let cache = S2cFrameCache::default();
        let leader = match cache.begin_with_digest(FORGED, &ctx, &biome, body) {
            S2cFrameCacheBegin::Leader(guard) => guard,
            _ => panic!("expected leader"),
        };
        // Empty-bucket snapshot as taken by `finish` before building its candidate.
        let snap_entries = cache.snapshot_entries(FORGED);
        assert!(snap_entries.is_empty());
        // A concurrent identical completion lands first (the inner state such a
        // completion leaves behind).
        let first_entry = Arc::new(S2cFrameCacheEntry {
            digest: FORGED,
            key: (*leader.flight.key).clone(),
            wire: Bytes::copy_from_slice(b"wire-first"),
            accounted_bytes: leader.flight.key.accounted_bytes(b"wire-first".len()),
        });
        {
            let mut inner = cache.inner.lock();
            inner.total_accounted_bytes += first_entry.accounted_bytes;
            inner.entry_order.push_back(first_entry.clone());
            inner
                .entries_by_digest
                .entry(FORGED)
                .or_default()
                .push(first_entry);
        }
        // The late candidate against the stale snapshot is refused atomically:
        // no duplicate entry, no eviction/accounting change, flight left in
        // place for the caller's retry.
        let late_entry = Arc::new(S2cFrameCacheEntry {
            digest: FORGED,
            key: (*leader.flight.key).clone(),
            wire: Bytes::copy_from_slice(b"wire-late"),
            accounted_bytes: leader.flight.key.accounted_bytes(b"wire-late".len()),
        });
        {
            let mut inner = cache.inner.lock();
            let total_before = inner.total_accounted_bytes;
            match cache.remove_flight_and_insert_entry_locked(
                &mut inner,
                &leader.flight,
                &snap_entries,
                &late_entry,
            ) {
                EntryInsertLocked::StaleSnapshot => {}
                _ => panic!("stale snapshot must not insert a duplicate entry"),
            }
            assert_eq!(
                inner.flight_count, 1,
                "stale finish must leave its flight in place for retry"
            );
            assert_eq!(inner.entries_by_digest[&FORGED].len(), 1);
            assert_eq!(inner.total_accounted_bytes, total_before);
        }
        // Finishing for real re-verifies dedup outside the lock, caches nothing
        // new, removes only its own flight, and the first entry's wire is served.
        leader.complete(Some(Bytes::copy_from_slice(b"wire-late")));
        assert_eq!(cache.inner.lock().flight_count, 0);
        assert_eq!(cache.inner.lock().entries_by_digest[&FORGED].len(), 1);
        match cache.begin_with_digest(FORGED, &ctx, &biome, body) {
            S2cFrameCacheBegin::Hit(hit) => assert_eq!(hit.as_ref(), b"wire-first"),
            _ => panic!("first identical entry must win, not the late duplicate"),
        }
    }

    #[test]
    fn cache_colliding_entry_eviction_removes_only_victim_from_bucket() {
        const FORGED: u64 = 0xC0FFEE;
        let cache = S2cFrameCache::with_limits(2, 1_000_000);
        let ctx = base_context();
        for (body, wire) in [
            (b"a".as_slice(), b"wa".as_slice()),
            (b"b".as_slice(), b"wb".as_slice()),
            (b"c".as_slice(), b"wc".as_slice()),
        ] {
            match cache.begin_with_digest(FORGED, &ctx, &[], body) {
                S2cFrameCacheBegin::Leader(guard) => {
                    guard.complete(Some(Bytes::copy_from_slice(wire)))
                }
                _ => panic!("expected leader"),
            }
        }
        let inner = cache.inner.lock();
        assert_eq!(inner.entry_order.len(), 2);
        assert_eq!(inner.entries_by_digest[&FORGED].len(), 2);
        drop(inner);
        // Oldest ("a") evicted from the shared bucket; b/c still hit their own wires.
        match cache.begin_with_digest(FORGED, &ctx, &[], b"a") {
            S2cFrameCacheBegin::Leader(guard) => guard.complete(None),
            _ => panic!("evicted colliding entry must miss"),
        }
        for (body, wire) in [
            (b"b".as_slice(), b"wb".as_slice()),
            (b"c".as_slice(), b"wc".as_slice()),
        ] {
            match cache.begin_with_digest(FORGED, &ctx, &[], body) {
                S2cFrameCacheBegin::Hit(hit) => assert_eq!(hit.as_ref(), wire),
                _ => panic!("surviving colliding entry must hit"),
            }
        }
    }

    #[test]
    fn cache_flight_bounds_bypass_and_free_on_completion() {
        let ctx = base_context();
        // Count bound: one flight held, the next distinct miss bypasses (retains nothing).
        let cache = S2cFrameCache::with_flight_limits(100, 1_000_000, 1, 1_000_000);
        let first = match cache.begin(&ctx, &[], b"first-body") {
            S2cFrameCacheBegin::Leader(guard) => guard,
            _ => panic!("expected leader"),
        };
        match cache.begin(&ctx, &[], b"other-body") {
            S2cFrameCacheBegin::Bypass => {}
            _ => panic!("flight-count bound must bypass"),
        }
        assert_eq!(cache.inner.lock().flight_count, 1);
        first.complete(Some(Bytes::copy_from_slice(b"wire")));
        assert_eq!(cache.inner.lock().flight_count, 0);
        assert_eq!(cache.inner.lock().flight_accounted_bytes, 0);
        match cache.begin(&ctx, &[], b"other-body") {
            S2cFrameCacheBegin::Leader(guard) => guard.complete(None),
            _ => panic!("completed flight must free its slot"),
        }
        // Byte bound: accounted flight = body 10 + biome 0 + overhead 128 = 138 > 100.
        let small = S2cFrameCache::with_flight_limits(100, 1_000_000, 64, 100);
        match small.begin(&ctx, &[], b"0123456789") {
            S2cFrameCacheBegin::Bypass => {}
            _ => panic!("flight-byte bound must bypass"),
        }
        assert_eq!(small.inner.lock().flight_count, 0);
    }

    #[test]
    fn cache_leader_retains_exact_sized_body_wire_and_biome_copies() {
        // Retained-memory correctness supersedes the old no-deep-copy ownership
        // behaviour: a `Bytes` slice retains its whole parent backing, while the
        // cache byte bound only accounts `len()`. The leader must therefore retain
        // exact-sized copies of body and wire (and the biome `Arc`), never slices
        // of the 100 KiB parents below — while hits still serve identical bytes.
        let cache = S2cFrameCache::default();
        let ctx = base_context();
        let biome = [3i32, 1, 4];
        let body_parent = Bytes::from(vec![0xABu8; 100_000]);
        let body_slice = body_parent.slice(50_000..50_010);
        let wire_parent = Bytes::from(vec![0xCDu8; 100_000]);
        let wire_slice = wire_parent.slice(40_000..40_010);
        let digest = cache.s2c_frame_digest(&ctx, &biome, &body_slice);
        match cache.begin_with_digest(digest, &ctx, &biome, &body_slice) {
            S2cFrameCacheBegin::Leader(guard) => guard.complete(Some(wire_slice.clone())),
            _ => panic!("expected leader"),
        }
        {
            let inner = cache.inner.lock();
            let entry = &inner.entry_order[0];
            assert_eq!(entry.digest, digest);
            assert_eq!(entry.key.body.len(), 10);
            assert_eq!(entry.key.body.as_ref(), &[0xABu8; 10][..]);
            assert_ne!(
                entry.key.body.as_ref().as_ptr(),
                body_slice.as_ref().as_ptr(),
                "leader body must be an exact copy, not the parent-retaining slice"
            );
            assert_eq!(entry.key.biome_map.as_ref(), biome.as_slice());
            assert_ne!(
                entry.key.biome_map.as_ptr(),
                biome.as_ptr(),
                "leader biome map must be an exact copy, not the caller's slice"
            );
            assert_eq!(entry.wire.len(), 10);
            assert_eq!(entry.wire.as_ref(), &[0xCDu8; 10][..]);
            assert_ne!(
                entry.wire.as_ref().as_ptr(),
                wire_slice.as_ref().as_ptr(),
                "leader wire must be an exact copy, not the parent-retaining slice"
            );
        }
        // After every parent/slice is dropped, the entry still serves exact bytes.
        drop(body_parent);
        drop(body_slice);
        drop(wire_parent);
        drop(wire_slice);
        assert_eq!(
            assert_hit(&cache, &ctx, &biome, &[0xABu8; 10]).as_ref(),
            &[0xCDu8; 10][..]
        );
    }

    #[cfg(feature = "fleet-profile")]
    #[test]
    fn fleet_stats_report_cumulative_and_current_counters() {
        fn stat<'a>(stats: &'a [(&'static str, u64)], key: &str) -> u64 {
            stats
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| *value)
                .unwrap_or_else(|| panic!("missing fleet stat {key}"))
        }
        let cache = S2cFrameCache::with_flight_limits(2, 1_000_000, 1, 1_000_000);
        let ctx = base_context();
        complete_leader(
            &cache,
            &ctx,
            &[],
            b"body-a",
            Some(Bytes::copy_from_slice(b"wire-a")),
        );
        assert_eq!(assert_hit(&cache, &ctx, &[], b"body-a").as_ref(), b"wire-a");
        // Single-flight wait + bypass under the flight-count bound of 1.
        let leader = match cache.begin(&ctx, &[], b"body-b") {
            S2cFrameCacheBegin::Leader(guard) => guard,
            _ => panic!("expected leader"),
        };
        match cache.begin(&ctx, &[], b"body-b") {
            S2cFrameCacheBegin::Wait(_) => {}
            _ => panic!("expected flight waiter"),
        }
        match cache.begin(&ctx, &[], b"body-c") {
            S2cFrameCacheBegin::Bypass => {}
            _ => panic!("expected bypass at flight bound"),
        }
        let mid = cache.fleet_stats();
        assert_eq!(stat(&mid, "s2c_cache_flights"), 1);
        assert!(stat(&mid, "s2c_cache_in_flight_bytes") > 0);
        leader.complete(Some(Bytes::copy_from_slice(b"wire-b")));
        // Third distinct entry evicts the oldest (entry bound 2).
        complete_leader(
            &cache,
            &ctx,
            &[],
            b"body-d",
            Some(Bytes::copy_from_slice(b"wire-d")),
        );
        let stats = cache.fleet_stats();
        assert_eq!(stat(&stats, "s2c_cache_hits"), 1);
        assert_eq!(stat(&stats, "s2c_cache_misses"), 3);
        assert_eq!(stat(&stats, "s2c_cache_waits"), 1);
        assert_eq!(stat(&stats, "s2c_cache_bypasses"), 1);
        assert_eq!(stat(&stats, "s2c_cache_evictions"), 1);
        assert_eq!(stat(&stats, "s2c_cache_hit_body_bytes"), 6);
        assert_eq!(stat(&stats, "s2c_cache_hit_wire_bytes"), 6);
        assert_eq!(stat(&stats, "s2c_cache_miss_body_bytes"), 18);
        assert_eq!(stat(&stats, "s2c_cache_entries"), 2);
        assert_eq!(stat(&stats, "s2c_cache_cached_body_bytes"), 12);
        assert_eq!(stat(&stats, "s2c_cache_cached_wire_bytes"), 12);
        assert_eq!(stat(&stats, "s2c_cache_flights"), 0);
        assert_eq!(stat(&stats, "s2c_cache_in_flight_bytes"), 0);
        assert_eq!(stat(&stats, "s2c_cache_max_bytes"), 1_000_000);
        assert_eq!(stat(&stats, "s2c_cache_max_entries"), 2);
        assert_eq!(
            stat(&stats, "s2c_cache_total_accounted_bytes"),
            // wire 6 + body 6 + biome 0 + overhead 128, times the 2 retained entries.
            280
        );
    }

}
