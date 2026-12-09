//! Shared runtime state, player registry, backend protocol cache, Limbo forcelogin registry,
//! local `server-icon.png` favicon, `beichen-auth`, `beichen-bans`, and atomic Prometheus metrics.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use beichen_auth::BeichenAuth;
use beichen_bans::BanService;
use beichen_via::ProtocolVersion;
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
        // native MC 26.4 (protocol 778) passthrough + Bedrock mode without crashing startup.
        if let Err(err) = beichen_via::ViaMappings::try_global() {
            tracing::warn!(
                "beichen-via multi-version tables (`via/mappings.bin.zlib`) not loaded ({err}); \
                 continuing in native MC 26.4 (protocol 778) passthrough + Bedrock mode. \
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
                .send(PlayerControl::SendSystemChat(branded.clone()));
        }
    }

    pub fn broadcast_formatted_chat(&self, formatted_msg: &str) {
        for p in self.all_players() {
            let _ = p
                .control_tx
                .send(PlayerControl::SendFormattedChat(formatted_msg.to_owned()));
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

    /// Rewrite default `北辰` branding to the configured `brand-prefix` (e.g. `"[MyNetwork]"`).
    pub fn brand_text(&self, text: &str) -> String {
        let bp = self.config.read().brand_prefix.clone();
        if bp == "[北辰]" || bp.is_empty() {
            return text.to_owned();
        }
        let bare = bp.trim_matches(|c| c == '[' || c == ']').trim();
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
