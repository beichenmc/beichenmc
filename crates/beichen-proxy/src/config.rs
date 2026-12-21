//! Configuration for `beichenmc-proxy` — natively reads both `proxy.toml` AND
//! standard Velocity `velocity.toml` files (such as `deploy/proxy/velocity.toml`).

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use beichen_via::ProtocolVersion;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct ProxyConfig {
    pub bind: String,
    pub motd: String,
    /// Player-facing brand prefix for proxy/auth/limbo messages (default `"[北辰]"`).
    /// Set to e.g. `"[MyNetwork]"` when deploying under a custom brand.
    pub brand_prefix: String,
    pub show_max_players: i32,
    pub online_mode: bool,
    pub force_key_authentication: bool,
    pub prevent_client_proxy_connections: bool,
    pub player_info_forwarding_mode: ForwardingMode,
    pub forwarding_secret_file: Option<PathBuf>,
    pub forwarding_secret: Option<String>,
    pub kick_existing_players: bool,
    pub sample_players_in_ping: bool,
    pub enable_player_address_logging: bool,

    pub ping_passthrough: PingPassthroughConfig,
    pub packet_limiter: PacketLimiterConfig,
    pub servers: ServersSection,
    pub forced_hosts: BTreeMap<String, Vec<String>>,
    pub advanced: AdvancedConfig,

    // Beichen native modules
    pub via: ViaConfig,
    pub auth: AuthConfig,
    pub bans: BansConfig,
    pub skins: SkinsConfig,
    pub luckperms: LuckPermsConfig,
    #[serde(alias = "anti-bot")]
    pub antibot: AntiBotConfig,
    pub limbo: LimboConfig,
    pub plhide: PlHideConfig,
    pub telemetry: TelemetryConfig,
    pub geyser: beichen_geyser::config::GeyserConfig,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            bind: "0.0.0.0:25577".to_owned(),
            motd: "<#e14b5a>北辰 BeichenMC <#ffffff>Proxy".to_owned(),
            brand_prefix: "[北辰]".to_owned(),
            show_max_players: 500,
            online_mode: false,
            force_key_authentication: false,
            prevent_client_proxy_connections: false,
            player_info_forwarding_mode: ForwardingMode::Modern,
            forwarding_secret_file: Some(PathBuf::from("forwarding.secret")),
            forwarding_secret: None,
            kick_existing_players: false,
            sample_players_in_ping: false,
            enable_player_address_logging: true,
            ping_passthrough: PingPassthroughConfig::default(),
            packet_limiter: PacketLimiterConfig::default(),
            servers: ServersSection::default(),
            forced_hosts: BTreeMap::new(),
            advanced: AdvancedConfig::default(),
            via: ViaConfig::default(),
            auth: AuthConfig::default(),
            bans: BansConfig::default(),
            skins: SkinsConfig::default(),
            luckperms: LuckPermsConfig::default(),
            antibot: AntiBotConfig::default(),
            limbo: LimboConfig::default(),
            plhide: PlHideConfig::default(),
            telemetry: TelemetryConfig::default(),
            geyser: beichen_geyser::config::GeyserConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ForwardingMode {
    None,
    Legacy,
    Modern,
}

/// Supports Velocity's table format (`[ping-passthrough] version = false ...`)
/// AND Velocity's legacy string format (`ping-passthrough = "disabled"|"mods"|"description"|"all"`).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum PingPassthroughConfig {
    Mode(String),
    Flags {
        #[serde(default)]
        version: bool,
        #[serde(default)]
        players: bool,
        #[serde(default)]
        description: bool,
        #[serde(default)]
        favicon: bool,
        #[serde(default)]
        modinfo: bool,
    },
}

impl Default for PingPassthroughConfig {
    fn default() -> Self {
        Self::Flags {
            version: false,
            players: false,
            description: false,
            favicon: false,
            modinfo: false,
        }
    }
}

impl PingPassthroughConfig {
    pub fn any_enabled(&self) -> bool {
        match self {
            Self::Mode(s) => !s.eq_ignore_ascii_case("disabled") && !s.is_empty(),
            Self::Flags { version, players, description, favicon, modinfo } => {
                *version || *players || *description || *favicon || *modinfo
            }
        }
    }

    pub fn passthrough_description(&self) -> bool {
        match self {
            Self::Mode(s) => s.eq_ignore_ascii_case("description") || s.eq_ignore_ascii_case("all"),
            Self::Flags { description, .. } => *description,
        }
    }

    pub fn passthrough_players(&self) -> bool {
        match self {
            Self::Mode(s) => s.eq_ignore_ascii_case("all"),
            Self::Flags { players, .. } => *players,
        }
    }

    pub fn passthrough_favicon(&self) -> bool {
        match self {
            Self::Mode(s) => s.eq_ignore_ascii_case("all"),
            Self::Flags { favicon, .. } => *favicon,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct PacketLimiterConfig {
    pub interval: u64,
    pub packets_per_second: i64,
    pub bytes_per_second: i64,
    pub decompressed_bytes_per_second: i64,
}

impl Default for PacketLimiterConfig {
    fn default() -> Self {
        Self {
            interval: 7,
            packets_per_second: 1200,
            bytes_per_second: -1,
            decompressed_bytes_per_second: 5_242_880,
        }
    }
}

/// Velocity's `[servers]` table mixes `<name> = "host:port"` entries with `try = [...]`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ServersSection {
    #[serde(flatten)]
    pub backends: BTreeMap<String, String>,
    #[serde(rename = "try")]
    pub try_order: Vec<String>,
}

impl<'de> Deserialize<'de> for ServersSection {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let map = BTreeMap::<String, toml::Value>::deserialize(deserializer)?;
        let mut backends = BTreeMap::new();
        let mut try_order = Vec::new();
        for (k, v) in map {
            if k == "try" {
                if let Some(arr) = v.as_array() {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            try_order.push(s.to_owned());
                        }
                    }
                }
            } else if let Some(addr) = v.as_str() {
                backends.insert(k, addr.to_owned());
            }
        }
        Ok(Self { backends, try_order })
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct AdvancedConfig {
    pub compression_threshold: i32,
    pub compression_level: i32,
    pub login_ratelimit: u64,
    pub connection_timeout: u64,
    pub read_timeout: u64,
    pub haproxy_protocol: bool,
    /// Trusted proxy IPs / CIDRs allowed to send HAProxy PROXY v1/v2 headers when `haproxy-protocol = true`.
    /// Must be non-empty when `haproxy-protocol = true` (fail-closed against IP spoofing!).
    pub haproxy_trusted_proxies: Vec<String>,
    pub tcp_fast_open: bool,
    pub bungee_plugin_message_channel: bool,
    pub show_ping_requests: bool,
    pub failover_on_unexpected_server_disconnect: bool,
    pub announce_proxy_commands: bool,
    pub log_command_executions: bool,
    pub log_player_connections: bool,
    pub accepts_transfers: bool,
    pub enable_reuse_port: bool,
    /// Optional Linux `SO_BUSY_POLL` spin budget in microseconds on proxy sockets
    /// (`0` = disabled, default). Only useful on bare-metal low-latency PvP nodes.
    pub linux_busy_poll_us: u32,
    pub command_rate_limit: u32,
    pub tab_complete_rate_limit: u32,
    /// Native FreedomChat + SignedVelocity mode: strips client/server chat signatures and
    /// converts `PlayerChat` -> `DisguisedChat` (+ immediate backend `ChatAck`) so muting
    /// and proxy commands never desync signed-chat Paper/Purpur backends.
    pub strip_chat_signing: bool,
}

impl Default for AdvancedConfig {
    fn default() -> Self {
        Self {
            compression_threshold: 256,
            compression_level: 2,
            login_ratelimit: 3000,
            connection_timeout: 5000,
            read_timeout: 30000,
            haproxy_protocol: false,
            haproxy_trusted_proxies: Vec::new(),
            tcp_fast_open: false,
            bungee_plugin_message_channel: true,
            show_ping_requests: false,
            failover_on_unexpected_server_disconnect: true,
            announce_proxy_commands: true,
            log_command_executions: false,
            log_player_connections: true,
            accepts_transfers: false,
            enable_reuse_port: false,
            linux_busy_poll_us: 0,
            command_rate_limit: 50,
            tab_complete_rate_limit: 10,
            strip_chat_signing: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct ViaConfig {
    pub enabled: bool,
    pub min_protocol: i32,
    pub max_protocol: i32,
    /// Optional explicit protocol version per backend name (e.g. `meetups = 777`).
    /// Unlisted backends are auto-probed via Status ping and cached!
    pub backend_protocols: BTreeMap<String, i32>,
    /// Fallback protocol when auto-probe fails.
    pub default_backend_protocol: i32,
    pub probe_cache_ttl_secs: u64,
}

impl Default for ViaConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            min_protocol: ProtocolVersion::MIN.protocol(),
            max_protocol: ProtocolVersion::MAX.protocol(),
            backend_protocols: BTreeMap::new(),
            default_backend_protocol: ProtocolVersion::V26_4_1.protocol(),
            probe_cache_ttl_secs: 60,
        }
    }
}

pub use beichen_auth::{AuthConfig, AuthMode, AuthSchema, FloodgatePolicy, WriteHashKind};
pub use beichen_bans::BansConfig;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct SkinsConfig {
    pub enabled: bool,
    pub cache_ttl_secs: u64,
    /// TTL in seconds for negative (404 / non-Mojang) lookups so cracked accounts don't hammer Mojang API.
    pub negative_cache_ttl_secs: u64,
    /// Per-player `/skin` command cooldown in seconds (`0` = disabled; bypassed by `skinsrestorer.bypasscooldown`).
    pub cooldown_secs: u64,
    /// Optional fallback Mojang skin names applied to cracked players who have no Mojang skin or `/skin` override.
    pub default_skins: Vec<String>,
    /// Backend server names where `/skin` saves immediately and defers visual refresh until next server switch/reconnect
    /// (prevents triggering a quit/rejoin mid-match on UHC/arena servers!).
    pub defer_refresh_servers: Vec<String>,
    pub mojang_profile_url: String,
    pub mojang_session_profile_url: String,
    /// MineSkin API endpoint for `/skin url <https://...> [slim|classic]`.
    pub mineskin_url: String,
    /// Optional MineSkin API key (sent as `Authorization: Bearer <key>`).
    pub mineskin_api_key: Option<String>,
    /// Table prefix when using a SkinsRestorer v15 MySQL/MariaDB database (default `"sr_"`).
    pub table_prefix: String,
    /// `"memory"`, `"sqlite:path/to/skins.db"`, or `"mysql://user:pass@host:3306/skins_db"`.
    pub database: String,
}

impl Default for SkinsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cache_ttl_secs: 86_400,
            negative_cache_ttl_secs: 300,
            cooldown_secs: 30,
            default_skins: Vec::new(),
            defer_refresh_servers: Vec::new(),
            mojang_profile_url: "https://api.mojang.com/users/profiles/minecraft".to_owned(),
            mojang_session_profile_url: "https://sessionserver.mojang.com/session/minecraft/profile".to_owned(),
            mineskin_url: "https://api.mineskin.org/generate/url".to_owned(),
            mineskin_api_key: None,
            table_prefix: "sr_".to_owned(),
            database: "memory".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct LuckPermsConfig {
    pub enabled: bool,
    /// `"none"`, `"sqlite:path/to/lp.db"`, or `"mysql://user:pass@host:port/luckperms"`.
    pub database: String,
    pub server_context: String,
    pub default_group: String,
    pub poll_interval_secs: u64,
    /// Upsert `luckperms_players (uuid, username, primary_group)` on player join (matches LuckPerms-Velocity).
    pub sync_player_on_join: bool,
    /// Optional Redis URL (`redis://[:password@]host:port`) for instant live `/lp` reload notifications.
    pub redis_url: Option<String>,
    /// Redis pub/sub channel name (LuckPerms default: `"luckperms:update"`).
    pub redis_channel: String,
    /// Static groups/permissions (works with zero DB!)
    pub groups: BTreeMap<String, Vec<String>>,
    /// Static player username/UUID -> group or permission list
    pub users: BTreeMap<String, Vec<String>>,
}

impl Default for LuckPermsConfig {
    fn default() -> Self {
        let mut groups = BTreeMap::new();
        groups.insert(
            "default".to_owned(),
            vec![
                "beichen.proxy.server".to_owned(),
                "beichen.proxy.hub".to_owned(),
                "beichen.proxy.glist".to_owned(),
                "beichen.proxy.skin".to_owned(),
            ],
        );
        groups.insert("admin".to_owned(), vec!["*".to_owned()]);
        Self {
            enabled: true,
            database: "none".to_owned(),
            server_context: "proxy".to_owned(),
            default_group: "default".to_owned(),
            poll_interval_secs: 15,
            sync_player_on_join: true,
            redis_url: None,
            redis_channel: "luckperms:update".to_owned(),
            groups,
            users: BTreeMap::new(),
        }
    }
}

/// Sonar-style in-process Limbo bot-verification challenge mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BotVerifyMode {
    /// Disabled (default): rely on TCP rate/concurrency/ping-before-join limits.
    Off,
    /// Automatically activate Limbo verification whenever global connections/sec >= `under-attack-cps`.
    #[serde(alias = "under_attack")]
    UnderAttack,
    /// Verify every uncached IP in Limbo before forwarding to backends.
    Always,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct AntiBotConfig {
    pub enabled: bool,
    pub max_connections_per_ip: usize,
    pub max_global_connections: usize,
    pub connections_per_ip_per_minute: u32,
    pub ping_before_join: bool,
    pub ping_ttl_secs: u64,
    /// Blocked exact IPv4/IPv6 addresses OR CIDR ranges (e.g. `"198.51.100.0/24"`, `"2001:db8::/32"`).
    pub blocked_ips: Vec<String>,
    /// Sonar-style Limbo verification mode (`"off"` | `"under-attack"` | `"always"`).
    pub verify_bot_challenge: BotVerifyMode,
    /// Global new connections/sec threshold that triggers `under-attack` Limbo verification.
    pub under_attack_cps: u32,
    /// Maximum seconds a client gets to pass the Limbo protocol/teleport verification challenge.
    pub verify_timeout_secs: u64,
    /// How long (seconds) a verified IP skips future Limbo bot challenges (default `3600` = 1h).
    pub verify_cache_ttl_secs: u64,
}

impl Default for AntiBotConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_connections_per_ip: 16,
            max_global_connections: 2000,
            connections_per_ip_per_minute: 60,
            ping_before_join: false,
            ping_ttl_secs: 300,
            blocked_ips: Vec::new(),
            verify_bot_challenge: BotVerifyMode::Off,
            under_attack_cps: 25,
            verify_timeout_secs: 8,
            verify_cache_ttl_secs: 3600,
        }
    }
}

/// Visual world rendered by the in-process Restart-Limbo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LimboWorldStyle {
    /// Minimalist floating Beichen sanctuary island in `minecraft:the_end` starry void.
    #[default]
    Platform,
    /// Empty void (same style as Auth Limbo).
    Void,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct LimboConfig {
    pub enabled: bool,
    pub reconnect_on_backend_drop: bool,
    /// Backends that ALWAYS catch drops/restarts in Restart-Limbo (skipping `try` failover so
    /// match players are never dumped onto another mode) and catch fresh joins while restarting.
    pub restart_servers: Vec<String>,
    /// Optional per-server Restart-Limbo title overrides (server name -> formatted title).
    /// Backends using UHC WASM can also push their own title dynamically via `beichen:restart_limbo`.
    pub restart_titles: BTreeMap<String, String>,
    /// World style for Restart-Limbo: `"platform"` (floating starry sanctuary) or `"void"`.
    pub restart_world: LimboWorldStyle,
    /// Park fresh joiners in Restart-Limbo when their `restart-servers` backend is currently offline/restarting.
    pub reconnect_on_initial_offline: bool,
    /// Shared backend Status-ping poll interval in milliseconds (one probe per restarting backend).
    pub reconnect_poll_ms: u64,
    /// Minimum wait (ms) after entering Restart-Limbo before accepting readiness (avoids bouncing
    /// back into a shutting-down server's still-closing listener socket).
    pub reconnect_min_wait_ms: u64,
    /// Readiness settle delay (ms) after the first healthy Status ping before reconnecting players.
    pub reconnect_ready_delay_ms: u64,
    /// Stagger wave size when reconnecting a crowd of waiting players (anti-thundering-herd).
    pub reconnect_batch_size: usize,
    /// Delay (ms) between staggered reconnect waves.
    pub reconnect_batch_interval_ms: u64,
    /// Maximum seconds a player waits in Restart-Limbo before timing out.
    pub reconnect_max_wait_secs: u64,
    /// Standalone edge-gate mode: this proxy is the public listener in front of a
    /// single loopback-only standalone `beichenmc --supervise` backend (the opt-in
    /// `BEICHEN_EDGE_GATE=1` launch path, see `docs/hot-restart.md` §6). Fail-closed:
    /// requires modern forwarding, enabled backend-drop/initial-offline reconnect,
    /// the gate backend listed in `restart-servers`, and a loopback-only gate
    /// backend address distinct from `bind`.
    pub standalone_gate: bool,
    /// Backend name (in `[servers]`) of the standalone gate backend.
    pub standalone_gate_backend: String,
    pub brand: String,
}

impl Default for LimboConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            reconnect_on_backend_drop: true,
            restart_servers: vec!["uhc".to_owned(), "main".to_owned()],
            restart_titles: BTreeMap::new(),
            restart_world: LimboWorldStyle::Platform,
            reconnect_on_initial_offline: true,
            reconnect_poll_ms: 1000,
            reconnect_min_wait_ms: 2500,
            reconnect_ready_delay_ms: 1000,
            reconnect_batch_size: 8,
            reconnect_batch_interval_ms: 250,
            reconnect_max_wait_secs: 180,
            standalone_gate: false,
            standalone_gate_backend: "standalone".to_owned(),
            brand: "beichenmc-proxy".to_owned(),
        }
    }
}

impl LimboConfig {
    /// True when `server` is configured as a Restart-Limbo backend (prefers Restart-Limbo over
    /// `try` failover and catches fresh joins while restarting).
    pub fn is_restart_server(&self, server: &str) -> bool {
        self.restart_servers
            .iter()
            .any(|s| s.eq_ignore_ascii_case(server))
    }

    /// Resolve the formatted Restart-Limbo title for `server`, giving precedence to:
    /// 1. Dynamic backend override (e.g. from UHC WASM `beichen:restart_limbo`),
    /// 2. Explicit `[limbo.restart-titles]` config entry,
    /// 3. UHC-aware default (`&c&lReiniciando servidor UHC...` for `uhc`/`main`),
    /// 4. Generic fallback (`&c&lReiniciando servidor...`).
    pub fn title_for_restart(&self, server: &str, override_title: Option<&str>) -> String {
        if let Some(t) = override_title.map(str::trim).filter(|t| !t.is_empty()) {
            return t.to_owned();
        }
        let lower = server.to_ascii_lowercase();
        if let Some(t) = self
            .restart_titles
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&lower))
            .map(|(_, v)| v.trim())
            .filter(|v| !v.is_empty())
        {
            return t.to_owned();
        }
        if lower.contains("uhc") || lower == "main" {
            "&c&lReiniciando servidor UHC...".to_owned()
        } else {
            "&c&lReiniciando servidor...".to_owned()
        }
    }
}

/// Per-LuckPerms-group command visibility override (`[plhide.groups.<group>]`).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct PlHideGroupRule {
    /// `"blacklist"` or `"whitelist"`.
    pub mode: String,
    /// Command roots, namespace wildcards (`"bukkit:*"`), or subcommands (`"help plugins"`).
    pub commands: Vec<String>,
}

impl Default for PlHideGroupRule {
    fn default() -> Self {
        Self {
            mode: "blacklist".to_owned(),
            commands: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct PlHideConfig {
    pub enabled: bool,
    /// `"blacklist"` hides `commands`; `"whitelist"` hides everything not in `commands`.
    pub mode: String,
    pub commands: Vec<String>,
    pub bypass_permission: String,
    /// Optional per-group rules keyed by LuckPerms group name (highest-weight group wins!).
    pub groups: BTreeMap<String, PlHideGroupRule>,
}

impl Default for PlHideConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: "blacklist".to_owned(),
            commands: vec![
                "plugins".to_owned(),
                "pl".to_owned(),
                "version".to_owned(),
                "ver".to_owned(),
                "about".to_owned(),
                "icanhasbukkit".to_owned(),
                "bukkit:plugins".to_owned(),
                "bukkit:ver".to_owned(),
            ],
            bypass_permission: "beichen.plhide.bypass".to_owned(),
            groups: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct TelemetryConfig {
    pub tcp_info_enabled: bool,
    pub tcp_info_channel: String,
    pub tcp_info_interval_ms: u64,
    pub metrics_bind: Option<String>,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            tcp_info_enabled: true,
            tcp_info_channel: "beichen:tcp_info".to_owned(),
            tcp_info_interval_ms: 250,
            metrics_bind: None,
        }
    }
}

/// Resolve a `host:port` backend address and require every resolved address to be
/// loopback. Used by standalone-gate validation (and the gate config generator) so a
/// gate backend can never be a public or LAN address reachable around the proxy.
/// The host must be an IP literal or `localhost` (never a DNS name, so the address
/// validated here is the address dialled later — no DNS-rebinding window) and the
/// port must be explicit and non-zero.
pub fn loopback_socket_addrs(addr: &str, what: &str) -> Result<Vec<SocketAddr>> {
    let (host, port) = addr.rsplit_once(':').with_context(|| {
        format!("{what} address `{addr}` must be host:port with an explicit port")
    })?;
    let port: u16 = port
        .parse()
        .with_context(|| format!("{what} address `{addr}` has an invalid port"))?;
    if port == 0 {
        anyhow::bail!("{what} address `{addr}` has port 0; give the backend a real port");
    }
    let host = host.trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
    if host != "localhost" && host.parse::<IpAddr>().is_err() {
        anyhow::bail!(
            "{what} address `{addr}` is not an IP literal or localhost; standalone-gate \
             backends must use 127.0.0.1/localhost/::1 so they are unreachable except \
             through this proxy"
        );
    }
    let resolved: Vec<SocketAddr> = addr
        .to_socket_addrs()
        .with_context(|| format!("{what} address `{addr}` does not resolve"))?
        .collect();
    if resolved.is_empty() {
        anyhow::bail!("{what} address `{addr}` resolves to nothing");
    }
    if !resolved.iter().all(|a| a.ip().is_loopback()) {
        anyhow::bail!(
            "{what} address `{addr}` is not loopback-only; standalone-gate backends must \
             bind 127.0.0.1/localhost/::1 so they are unreachable except through this proxy"
        );
    }
    Ok(resolved)
}

impl ProxyConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read proxy config {}", path.display()))?;
        let mut cfg: ProxyConfig = toml::from_str(&raw)
            .with_context(|| format!("failed to parse proxy config {}", path.display()))?;
        // Resolve forwarding secret relative to config directory if file is configured
        if cfg.forwarding_secret.is_none()
            && let Some(ref rel) = cfg.forwarding_secret_file
        {
            let full = if rel.is_absolute() {
                rel.clone()
            } else {
                path.parent().unwrap_or(Path::new(".")).join(rel)
            };
            if full.exists() {
                let s = std::fs::read_to_string(&full)
                    .with_context(|| format!("failed to read {}", full.display()))?;
                cfg.forwarding_secret = Some(s.trim_end_matches(['\r', '\n']).to_owned());
            } else if cfg.player_info_forwarding_mode == ForwardingMode::Modern {
                anyhow::bail!(
                    "forwarding-secret-file `{}` not found (required when player-info-forwarding-mode = \"modern\")",
                    full.display()
                );
            }
        }
        cfg.validate_security()?;
        Ok(cfg)
    }

    /// Enforce fail-closed startup security invariants on forwarding secrets and HAProxy trust boundaries.
    pub fn validate_security(&self) -> Result<()> {
        if self.player_info_forwarding_mode == ForwardingMode::Modern {
            let secret = self
                .forwarding_secret
                .as_deref()
                .map(|s| s.trim_end_matches(['\r', '\n']))
                .unwrap_or("");
            if secret.is_empty() {
                anyhow::bail!(
                    "player-info-forwarding-mode = \"modern\" requires a non-empty forwarding secret"
                );
            }
            if secret.trim().eq_ignore_ascii_case("__SET_ON_DEPLOY__") {
                anyhow::bail!(
                    "forwarding secret is still the placeholder `__SET_ON_DEPLOY__`; generate a random secret (e.g. `openssl rand -hex 24`)"
                );
            }
            if secret.len() < 16 {
                anyhow::bail!(
                    "forwarding secret is too short ({} bytes; minimum 16 bytes required for modern forwarding)",
                    secret.len()
                );
            }
        } else if self.player_info_forwarding_mode == ForwardingMode::Legacy {
            tracing::warn!(
                "player-info-forwarding-mode = \"legacy\" uses unauthenticated BungeeCord hostname forwarding; \
                 prefer \"modern\" HMAC-SHA256 forwarding for BeichenMC/Paper backends"
            );
        }

        if self.advanced.haproxy_protocol && self.advanced.haproxy_trusted_proxies.is_empty() {
            anyhow::bail!(
                "advanced.haproxy-protocol = true requires a non-empty `advanced.haproxy-trusted-proxies` IP/CIDR allowlist"
            );
        }

        if self.limbo.standalone_gate {
            self.validate_standalone_gate()?;
        }

        Ok(())
    }

    /// Fail-closed invariants for standalone edge-gate mode (`limbo.standalone-gate`).
    /// The gate puts this proxy's public listener in front of one standalone backend
    /// that must stay unreachable except through this proxy: modern signed forwarding
    /// only (never a silent downgrade to legacy/none), Restart-Limbo reconnects on
    /// backend drop and initial offline both on, the gate backend registered as a
    /// restart server, and every restart-server address loopback-only and distinct
    /// from the public `bind` (no self-loop).
    fn validate_standalone_gate(&self) -> Result<()> {
        let limbo = &self.limbo;
        if self.player_info_forwarding_mode != ForwardingMode::Modern {
            anyhow::bail!(
                "limbo.standalone-gate requires player-info-forwarding-mode = \"modern\" \
                 (HMAC-signed forwarding carrying the client IP); got {:?} — refusing to \
                 run the edge gate with unauthenticated forwarding",
                self.player_info_forwarding_mode
            );
        }
        if !limbo.enabled {
            anyhow::bail!("limbo.standalone-gate requires limbo.enabled = true");
        }
        if !limbo.reconnect_on_backend_drop {
            anyhow::bail!(
                "limbo.standalone-gate requires limbo.reconnect-on-backend-drop = true \
                 (otherwise players are kicked when the backend crashes/restarts)"
            );
        }
        if !limbo.reconnect_on_initial_offline {
            anyhow::bail!(
                "limbo.standalone-gate requires limbo.reconnect-on-initial-offline = true \
                 (otherwise fresh joiners are kicked while the backend boots)"
            );
        }
        // No silent auth downgrade: with the proxy as the only public edge, an
        // offline passthrough (`online-mode = false` + auth disabled) would let
        // the proxy mint trusted UUIDs for any claimed name and forward them to
        // the backend under modern forwarding. Gate mode requires either Mojang
        // authentication at the proxy (`online-mode = true`) or proxy password
        // authentication (`[auth] mode = "hybrid"|"offline"`).
        if !self.online_mode && self.auth.mode == AuthMode::Disabled {
            anyhow::bail!(
                "limbo.standalone-gate requires authentication at the proxy: set \
                 online-mode = true (Mojang) or [auth] mode = \"hybrid\"/\"offline\" \
                 (password auth); offline passthrough in gate mode would forward \
                 unauthenticated identities to the backend"
            );
        }
        // A standalone gate fronts exactly one backend: extra backends would let
        // Restart-Limbo `try` failover dump players somewhere other than the
        // supervised standalone server, and a backend reachable any other way
        // defeats the gate.
        if self.servers.backends.len() != 1 {
            anyhow::bail!(
                "limbo.standalone-gate requires exactly one backend in [servers] \
                 (got {}); use a normal multi-backend proxy deployment without \
                 standalone-gate for networks",
                self.servers.backends.len()
            );
        }
        let name = limbo.standalone_gate_backend.trim();
        if name.is_empty() {
            anyhow::bail!("limbo.standalone-gate-backend must name a [servers] backend");
        }
        if !self.servers.backends.contains_key(name) {
            anyhow::bail!(
                "limbo.standalone-gate-backend `\"{name}\"` is not in [servers]; \
                 add `{name} = \"127.0.0.1:<backend-port>\"` pointing at the loopback backend"
            );
        }
        if !self.servers.try_order.is_empty()
            && !(self.servers.try_order.len() == 1
                && self.servers.try_order[0].eq_ignore_ascii_case(name))
        {
            anyhow::bail!(
                "limbo.standalone-gate requires servers.try to be exactly \
                 [\"{name}\"] (or empty): players must reconnect to the gated \
                 backend, never fail over to another server"
            );
        }
        if !limbo.is_restart_server(name) {
            anyhow::bail!(
                "limbo.standalone-gate-backend `\"{name}\"` must also be listed in \
                 limbo.restart-servers so drops and fresh joins are caught by Restart-Limbo"
            );
        }
        let mut gate_addrs = None;
        for server in &limbo.restart_servers {
            let addr = self.servers.backends.get(server).ok_or_else(|| {
                anyhow::anyhow!(
                    "limbo.restart-servers entry `\"{server}\"` is not in [servers] \
                     (required in standalone-gate mode)"
                )
            })?;
            let resolved = loopback_socket_addrs(addr, &format!("limbo.restart-servers backend `\"{server}\"`"))?;
            if server.eq_ignore_ascii_case(name) {
                gate_addrs = Some(resolved);
            }
        }
        let gate_addrs = gate_addrs.expect("gate backend validated above");
        let bind_addrs: Vec<SocketAddr> = self
            .bind
            .to_socket_addrs()
            .with_context(|| format!("invalid bind address {:?}", self.bind))?
            .collect();
        if bind_addrs.iter().any(|b| gate_addrs.contains(b)) {
            anyhow::bail!(
                "limbo.standalone-gate backend `{name}` resolves to the proxy's own bind \
                 address {:?} (self-loop); give the backend its own loopback port",
                self.bind
            );
        }
        Ok(())
    }

    pub fn bind_addr(&self) -> Result<SocketAddr> {
        self.bind
            .parse()
            .with_context(|| format!("invalid bind address {:?}", self.bind))
    }

    pub fn forwarding_secret_bytes(&self) -> Vec<u8> {
        self.forwarding_secret
            .as_deref()
            .unwrap_or("")
            .as_bytes()
            .to_vec()
    }

    /// Normalize a Minecraft Handshake `server_address` / forced-host key:
    /// strips FML/BungeeCord NUL suffixes (`\0...`), proxy-header suffixes (`///...`),
    /// Strip legacy Bungee/FML NUL suffixes, TCPShield `///` metadata, 26.4+ `?query` parameters,
    /// surrounding whitespace, optional `:port` (preserving IPv6 brackets), trailing DNS dots,
    /// and lowercases ASCII.
    pub fn normalize_handshake_host(host: &str) -> String {
        let mut s = host
            .split('\0')
            .next()
            .unwrap_or(host)
            .split("///")
            .next()
            .unwrap_or(host)
            .split('?')
            .next()
            .unwrap_or(host)
            .trim();
        if let Some(rest) = s.strip_prefix('[') {
            if let Some(end) = rest.find(']') {
                s = &rest[..end];
            }
        } else if let Some((h, port)) = s.rsplit_once(':')
            && !h.contains(':')
            && !port.is_empty()
            && port.chars().all(|c| c.is_ascii_digit())
        {
            s = h;
        }
        s.trim_end_matches('.').to_ascii_lowercase()
    }

    /// Return the configured forced-host backend list if `host` matches an entry in `[forced-hosts]`.
    pub fn forced_route_for_host(&self, host: &str) -> Option<Vec<String>> {
        let clean = Self::normalize_handshake_host(host);
        if clean.is_empty() {
            return None;
        }
        if let Some(list) = self.forced_hosts.get(&clean)
            && !list.is_empty()
        {
            return Some(list.clone());
        }
        for (k, list) in &self.forced_hosts {
            if !list.is_empty() && Self::normalize_handshake_host(k) == clean {
                return Some(list.clone());
            }
        }
        None
    }

    /// Look up a backend address by server name (exact match, then case-insensitive fallback).
    pub fn backend_addr(&self, server_name: &str) -> Option<String> {
        if let Some(addr) = self.servers.backends.get(server_name) {
            return Some(addr.clone());
        }
        self.servers
            .backends
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(server_name))
            .map(|(_, v)| v.clone())
    }

    /// Resolve the ordered list of candidate backend server names for an incoming hostname.
    pub fn route_for_host(&self, host: &str) -> Vec<String> {
        if let Some(list) = self.forced_route_for_host(host) {
            return list;
        }
        if !self.servers.try_order.is_empty() {
            return self.servers.try_order.clone();
        }
        self.servers.backends.keys().cloned().collect()
    }

    pub fn configured_backend_protocol(&self, server_name: &str) -> Option<ProtocolVersion> {
        self.via
            .backend_protocols
            .get(server_name)
            .and_then(|&p| ProtocolVersion::from_protocol(p))
    }
}


#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn forwarding_secret_and_haproxy_validation_fail_closed() {
        let tmp = std::env::temp_dir().join(format!(
            "beichen_cfg_sec_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        let cfg_path = tmp.join("proxy.toml");
        std::fs::write(
            &cfg_path,
            "player-info-forwarding-mode = \"modern\"\nforwarding-secret-file = \"forwarding.secret\"\n",
        )
        .unwrap();

        // 1. Missing forwarding.secret -> Err
        assert!(ProxyConfig::load(&cfg_path).is_err());

        // 2. Empty / CRLF-only forwarding.secret -> Err
        let sec_path = tmp.join("forwarding.secret");
        std::fs::write(&sec_path, "\r\n").unwrap();
        assert!(ProxyConfig::load(&cfg_path).is_err());

        // 3. Placeholder __SET_ON_DEPLOY__ -> Err
        std::fs::write(&sec_path, "__SET_ON_DEPLOY__\n").unwrap();
        assert!(ProxyConfig::load(&cfg_path).is_err());

        // 4. Short (<16 bytes) secret -> Err
        std::fs::write(&sec_path, "short12345\n").unwrap();
        assert!(ProxyConfig::load(&cfg_path).is_err());

        // 5. Valid >=16-byte secret (trailing newline stripped) -> Ok
        std::fs::write(&sec_path, "0123456789abcdef0123456789abcdef\r\n").unwrap();
        let loaded = ProxyConfig::load(&cfg_path).unwrap();
        assert_eq!(
            loaded.forwarding_secret_bytes(),
            b"0123456789abcdef0123456789abcdef"
        );

        // 6. haproxy-protocol = true with empty trusted-proxies -> Err
        let mut hcfg = loaded.clone();
        hcfg.advanced.haproxy_protocol = true;
        hcfg.advanced.haproxy_trusted_proxies.clear();
        assert!(hcfg.validate_security().is_err());
        hcfg.advanced.haproxy_trusted_proxies = vec!["127.0.0.1".into()];
        assert!(hcfg.validate_security().is_ok());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn gate_cfg() -> ProxyConfig {
        let mut cfg = ProxyConfig::default();
        cfg.bind = "0.0.0.0:25565".to_owned();
        // Mojang authentication at the proxy (auth Disabled obeys online-mode).
        cfg.online_mode = true;
        cfg.player_info_forwarding_mode = ForwardingMode::Modern;
        cfg.forwarding_secret = Some("0123456789abcdef0123456789abcdef".to_owned());
        cfg.servers
            .backends
            .insert("standalone".to_owned(), "127.0.0.1:25566".to_owned());
        cfg.servers.try_order = vec!["standalone".to_owned()];
        cfg.limbo.standalone_gate = true;
        cfg.limbo.standalone_gate_backend = "standalone".to_owned();
        cfg.limbo.restart_servers = vec!["standalone".to_owned()];
        cfg
    }

    #[test]
    fn standalone_gate_validation_fail_closed() {
        // Baseline runnable gate config.
        assert!(gate_cfg().validate_security().is_ok());

        // No silent downgrade: legacy/none forwarding is refused in gate mode.
        for mode in [ForwardingMode::None, ForwardingMode::Legacy] {
            let mut cfg = gate_cfg();
            cfg.player_info_forwarding_mode = mode;
            assert!(cfg.validate_security().is_err(), "mode {mode:?} must be refused");
        }

        // Backend must be loopback-only (unreachable except through the proxy).
        for addr in ["0.0.0.0:25566", "192.0.2.10:25566"] {
            let mut cfg = gate_cfg();
            cfg.servers.backends.insert("standalone".to_owned(), addr.to_owned());
            assert!(cfg.validate_security().is_err(), "addr {addr} must be refused");
        }
        let mut cfg = gate_cfg();
        cfg.servers
            .backends
            .insert("standalone".to_owned(), "localhost:25566".to_owned());
        assert!(cfg.validate_security().is_ok(), "localhost backend is loopback");

        // Gate backend must exist in [servers] and be a restart server.
        let mut cfg = gate_cfg();
        cfg.servers.backends.remove("standalone");
        assert!(cfg.validate_security().is_err());
        let mut cfg = gate_cfg();
        cfg.limbo.restart_servers = vec!["main".to_owned()];
        assert!(cfg.validate_security().is_err());
        let mut cfg = gate_cfg();
        cfg.limbo.restart_servers = vec!["standalone".to_owned(), "ghost".to_owned()];
        assert!(cfg.validate_security().is_err(), "unknown restart server must be refused");

        // Reconnect limbo must stay on — otherwise the gate silently drops players.
        let breakers: [fn(&mut ProxyConfig); 3] = [
            |c: &mut ProxyConfig| c.limbo.enabled = false,
            |c: &mut ProxyConfig| c.limbo.reconnect_on_backend_drop = false,
            |c: &mut ProxyConfig| c.limbo.reconnect_on_initial_offline = false,
        ];
        for break_it in breakers {
            let mut cfg = gate_cfg();
            break_it(&mut cfg);
            assert!(cfg.validate_security().is_err());
        }

        // Self-loop: backend address equals the proxy bind address.
        let mut cfg = gate_cfg();
        cfg.bind = "127.0.0.1:25566".to_owned();
        assert!(cfg.validate_security().is_err());

        // No unauthenticated offline passthrough behind the gate: the proxy must
        // authenticate (Mojang online-mode, or hybrid/offline password auth)
        // before modern forwarding mints a trusted backend identity.
        let mut cfg = gate_cfg();
        cfg.online_mode = false;
        cfg.auth.mode = AuthMode::Disabled;
        assert!(cfg.validate_security().is_err());
        cfg.auth.mode = AuthMode::Hybrid;
        assert!(cfg.validate_security().is_ok());

        // Exactly one gated backend, routed to by `try` alone.
        let mut cfg = gate_cfg();
        cfg.servers
            .backends
            .insert("lobby".to_owned(), "127.0.0.1:25567".to_owned());
        assert!(cfg.validate_security().is_err());
        let mut cfg = gate_cfg();
        cfg.servers.try_order = vec!["other".to_owned()];
        assert!(cfg.validate_security().is_err());

        // Backend host must be an IP literal/localhost with a real port (no DNS
        // names that could resolve elsewhere when dialled, no port 0).
        for addr in ["backend.example.com:25566", "127.0.0.1:0", "127.0.0.1"] {
            let mut cfg = gate_cfg();
            cfg.servers
                .backends
                .insert("standalone".to_owned(), addr.to_owned());
            assert!(cfg.validate_security().is_err(), "addr {addr} must be refused");
        }

        // Gate off: none of the gate restrictions apply (opt-in only, no mandatory hop).
        let mut cfg = gate_cfg();
        cfg.limbo.standalone_gate = false;
        cfg.servers
            .backends
            .insert("standalone".to_owned(), "192.0.2.10:25566".to_owned());
        assert!(cfg.validate_security().is_ok());
    }

    #[test]
    fn forced_route_for_host_normalizes_port_suffixes_and_case() {
        let mut cfg = ProxyConfig::default();
        cfg.servers.try_order = vec!["main".to_owned()];
        cfg.forced_hosts
            .insert("24H.Example.Test.".to_owned(), vec!["meetups".to_owned()]);

        for raw in [
            "24h.example.test",
            "24H.EXAMPLE.TEST.",
            "24h.example.test:25565",
            "24h.example.test\0FML3\0",
            "24h.example.test///1.2.3.4///12345",
            "24h.example.test.?_o=24h.example.test%3A25565",
            "24h.example.test?_id=abc123",
            "24h.example.test?a=b\0FML\0",
            "24h.example.test:25565?a=b",
            "  24h.example.test.:25565  ",
        ] {
            assert_eq!(
                cfg.forced_route_for_host(raw),
                Some(vec!["meetups".to_owned()]),
                "failed to match forced host for {raw:?}"
            );
            assert_eq!(cfg.route_for_host(raw), vec!["meetups".to_owned()]);
        }
        assert_eq!(cfg.forced_route_for_host("play.example.test"), None);
        assert_eq!(cfg.route_for_host("play.example.test"), vec!["main".to_owned()]);
    }
}
