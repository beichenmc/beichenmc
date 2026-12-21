//! `server.toml` configuration plus the `server.properties` cutover (B2).
//!
//! `server.toml` now carries only the BeichenMC-only keys; the keys vanilla
//! reads from `server.properties` moved into a real `server.properties` next
//! to it ([`Config::load`] writes the file when it is missing, from
//! `Config::default()` overlaid with the profile's `server-properties` seed,
//! and the moved keys report [`moved_key_error`]). `/whitelist on|off`
//! persists `white-list` back into the file through [`rewrite_property`].

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Top-level `server.toml`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Bind address (interface only; port is separate like `server-port`).
    pub bind: String,
    pub port: u16,
    /// MOTD — plain text or a MiniMessage-free literal; `§`/`&` codes pass through.
    pub motd: String,
    /// Optional `data:image/png;base64,...` status favicon loaded from `server-icon.png`.
    #[serde(skip)]
    pub favicon: Option<String>,
    pub max_players: i32,
    /// Most TCP connections the game listener holds open at once; a socket
    /// accepted beyond it is closed straight away. 0 disables the cap.
    pub max_connections: usize,
    /// Most open connections from one address (an IPv4-mapped IPv6 address
    /// counts as its IPv4). Behind a Velocity proxy every player shares the
    /// proxy's address, so keep this above `max-players`. 0 disables the cap.
    pub max_connections_per_ip: usize,
    /// Most unauthenticated pre-play sockets (Handshake, Status, Login before
    /// `LoginAcknowledged`) held open at once. 0 disables the cap.
    pub max_pre_play_connections: usize,
    /// Most unauthenticated pre-play sockets from a single non-loopback IP
    /// when running standalone (`forwarding = "none"`). 0 disables the cap.
    pub max_pre_play_per_ip: usize,
    /// Minimum milliseconds between login attempts from the same non-loopback
    /// IP when running standalone (matches Paper/Bukkit `connection-throttle`).
    /// Status pings are never throttled; 0 disables.
    pub connection_throttle_ms: u64,
    /// Maximum concurrent RSA-1024 PKCS#1 v1.5 decryptions during online-mode
    /// login (offloaded to the blocking pool).
    pub max_concurrent_rsa: usize,
    /// Maximum concurrent Mojang `hasJoined` HTTPS verification calls.
    pub max_concurrent_auth: usize,
    /// Optional override for the Mojang `hasJoined` endpoint (defaults to
    /// `https://sessionserver.mojang.com/session/minecraft/hasJoined`).
    pub session_server_url: Option<String>,
    /// Vanilla `online-mode` (`server.properties`): authenticate players against
    /// Mojang and encrypt connections with AES-128/CFB8. Cannot be combined with
    /// Velocity proxy forwarding.
    pub online_mode: bool,
    /// Vanilla `prevent-proxy-connections` (`server.properties`): include the
    /// client IP address in Mojang `hasJoined` verification requests.
    pub prevent_proxy_connections: bool,
    /// Server view distance in chunks (`view-distance`).
    pub view_distance: i32,
    /// `simulation-distance`.
    pub simulation_distance: i32,
    /// Packet compression threshold; `-1` disables (`network-compression-threshold`).
    pub compression_threshold: i32,
    /// World directory containing `level.dat` + `region/` (or
    /// `dimensions/minecraft/overworld/region/`).
    pub world_dir: PathBuf,
    /// Fallback spawn when `level.dat` lacks one.
    pub spawn: Spawn,
    pub hardcore: bool,
    /// Default gamemode: "survival" | "creative" | "adventure" | "spectator".
    pub gamemode: String,
    /// Startup profile name — `profiles_dir/<profile>.toml` picks the game
    /// mode driver + the `[features]` systems the tick loop registers.
    pub profile: String,
    /// Directory holding `profiles/<name>.toml` files (default `profiles`,
    /// resolved against the process cwd — `xtask serve` runs from the repo
    /// root so the committed `profiles/` is found).
    pub profiles_dir: PathBuf,
    /// "peaceful" | "easy" | "normal" | "hard".
    pub difficulty: String,
    /// Proxy forwarding mode.
    pub forwarding: Forwarding,
    /// The proxy runs SkinsRestorer and sends skin updates on `sr:messagechannel`. Off by default:
    /// that channel is unsigned and Velocity forwards a client's own plugin messages, so the backend
    /// cannot tell a proxy skin update from a client's. Turn it on only after checking that the proxy
    /// cancels client-sent `sr:messagechannel` messages (needs Velocity forwarding).
    pub skins_restorer_proxy: bool,
    /// A second position packet before the client's `ClientTickEnd` disconnects the player (vanilla
    /// `handleMovePlayer`, `ServerGamePacketListenerImpl`). `true` drops that packet instead and keeps the
    /// player connected. Off by default: vanilla behaviour. Turn it on only for a proxy path that can send two position
    /// packets without a tick end between them (see `docs/plan/release-risk-2026-11-23.md`, section 4).
    pub drop_second_position_packet: bool,
    /// `minecraft:brand` sent in configuration.
    pub brand: String,
    /// Vanilla `allow-flight`: kick clients that float without permission.
    pub allow_flight: bool,
    /// Tick watchdog bound in ms (vanilla `max-tick-time`, `ServerWatchdog`):
    /// one tick running longer halts the process non-zero. 0 disables it.
    pub max_tick_time_ms: u64,
    /// Vanilla `chat-spam-threshold-seconds` (`server.properties`): the chat
    /// spam budget in seconds — `TickThrottler(20, 20 * seconds)`
    /// (`ServerGamePacketListenerImpl`). 0 disables the limiter.
    pub chat_spam_threshold_seconds: i32,
    /// Vanilla `command-spam-threshold-seconds` — the same limiter for chat
    /// commands (`ServerGamePacketListenerImpl`). 0 disables.
    pub command_spam_threshold_seconds: i32,
    /// RCON (Source RCON protocol) settings.
    pub rcon: RconConfig,
    /// `ops.toml` path — checked for command permission.
    pub ops_file: PathBuf,
    /// Vanilla `white-list` (`server.properties`): when true only whitelisted
    /// players (and ops) may log in. Toggled at runtime by `/whitelist on|off`,
    /// which persists the flag back into `server.properties`.
    pub white_list: bool,
    /// Vanilla `enforce-whitelist` (`server.properties`,
    /// `DedicatedServerProperties`): with the whitelist on, kick online
    /// players who are not listed (`MinecraftServer.kickUnlistedPlayers`,
    /// `MinecraftServer`). `/whitelist on|off|remove|reload` and
    /// `/deop` re-run the sweep.
    #[serde(default)]
    pub enforce_whitelist: bool,
    /// Vanilla `op-permission-level` (`server.properties`); level `/op` grants.
    /// Default 4 (`OWNERS` / `Commands.LEVEL_OWNERS`).
    pub op_permission_level: u8,
    /// Vanilla `level-seed` (`server.properties`): empty/unset keeps the
    /// profile's `[world] seed`; set it overrides that seed.
    pub level_seed: Option<i64>,
    /// Vanilla `level-type` (`server.properties`): `"minecraft:normal"` (default),
    /// `"minecraft:flat"` / `"flat"` for superflat, or `"beichen:turbo"` for the
    /// experimental Turbo worldgen profile.
    pub level_type: String,
    /// Optional decoupled private seed salt (`worldgen-salt` in `server.properties`,
    /// or `BEICHEN_WORLDGEN_SALT` env fallback). Works orthogonally with both
    /// Exact Vanilla 26.4 and Experimental Turbo worldgen profiles.
    #[serde(default)]
    pub worldgen_salt: String,
    /// Vanilla `generator-settings` (`server.properties`): JSON flat preset
    /// (`{"layers":[...],"biome":"minecraft:plains"}`) or `"{}"` for classic flat.
    pub generator_settings: String,
    /// Vanilla `allow-nether` (`server.properties`): the nether level loads.
    pub allow_nether: bool,
    /// Vanilla `spawn-protection` (`server.properties`): radius in blocks
    /// around spawn only ops may edit.
    pub spawn_protection: i32,
    /// Vanilla `entity-broadcast-range-percentage` (`server.properties`):
    /// entity tracking-range scale (100 = unchanged).
    pub entity_broadcast_range_percentage: i32,
    /// The `beichenmc.yml` settings file. Never read from `server.toml`:
    /// `main` points it at `<server.toml dir>/beichenmc.yml`, tests keep `None`
    /// (then the profile seed's `server-properties` apply to this `Config`).
    #[serde(skip)]
    pub settings_file: Option<PathBuf>,
    /// WASM plugin directory (`plugins/*.wasm` + manifests + `kv/`).
    /// `None` → `<cwd>/plugins`.
    pub plugins_dir: Option<PathBuf>,
    /// Known-pack configuration negotiation time before disconnect (ticks).
    /// The server resource-pack phase follows vanilla's keepalive timeout instead.
    pub join_timeout_ticks: u32,
    /// `[db.<name>]` — named database connections plugins may query through
    /// `db.query`. A plugin reaches one only when its manifest grants it.
    pub db: std::collections::BTreeMap<String, DbConnectionConfig>,
    /// Base seed for every gameplay RNG stream (mob AI, loot, damage
    /// variance, the level `random`s, the Meetups round RNG). Unset (the
    /// default) seeds from entropy — production behavior; set it to make a
    /// server's randomness reproducible (testkit boots, bug repros).
    pub rng_seed: Option<u64>,
    /// Server-owned state files live here; plugin data files (`plugins/invsee/`, `plugins/vanish/`)
    /// live in each plugin's own directory under `plugins_dir`.
    /// Relative paths resolve against the process cwd; `xtask serve` points
    /// each slot at its `run/t<k>` directory.
    pub server_root: PathBuf,
    /// `[region_jobs]` — the host's paced bulk-write queue (`beichen_server::region_jobs`).
    /// The five vanilla resource-pack keys (`resource-pack`,
    /// `resource-pack-sha1`, `resource-pack-id`, `require-resource-pack`,
    /// `resource-pack-prompt`, plus the deprecated `resource-pack-hash`),
    /// raw as `server.properties` carries them —
    /// `DedicatedServerProperties` (`DedicatedServerProperties`)
    /// reads exactly these and resolves them into
    /// `MinecraftServer.ServerResourcePackInfo` (`MinecraftServer`)
    /// the way [`Config::server_resource_pack`] does.
    pub resource_pack: ResourcePackConfig,

    pub region_jobs: RegionJobsConfig,
    /// `[anticheat]` — built-in zero-copy physics/combat/timing anticheat engine (`beichen-anticheat`).
    #[serde(default)]
    pub anticheat: AnticheatServerConfig,
    /// `[telemetry]` — lock-free tick-phase HDR histograms & optional loopback `/metrics` exporter.
    #[serde(default)]
    pub telemetry: TelemetryServerConfig,
    /// `[replay]` — native 3D replay recording & optional remote upload settings.
    pub replay: ReplayServerConfig,
    /// `[update_check]` — non-blocking version check for BeichenMC and loaded WASM plugins.
    #[serde(default)]
    pub update_check: UpdateCheckConfig,
    /// `[bedrock]` — native Bedrock Edition crossplay listener (RakNet / NetherNet).
    #[serde(default)]
    pub bedrock: BedrockConfig,
    /// `[native_plugins]` — opt-in external native C-ABI runtime addons (`beichen-native-abi`).
    /// Disabled by default; loads `.so`/`.dll` addons from `dir` only when `enabled = true`.
    #[serde(default)]
    pub native_plugins: NativePluginsConfig,
    /// Top-level keys this build does not read: the tables of plugin sections
    /// that moved into their guest's directory (`[vanish]`, `[chat]`) and any
    /// unknown key. Captured so [`Config::unknown_key_warnings`] can name each
    /// one at boot; never read.
    #[serde(flatten)]
    pub unknown_keys: BTreeMap<String, toml::Value>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            // Loopback: a public bind has to be chosen (see `exposure_warning`).
            bind: "127.0.0.1".into(),
            port: 25565,
            motd: "A Minecraft Server".into(),
            favicon: None,
            max_players: 20,
            max_connections: 2048,
            max_connections_per_ip: 256,
            max_pre_play_connections: 128,
            max_pre_play_per_ip: 16,
            connection_throttle_ms: 4_000,
            max_concurrent_rsa: 16,
            max_concurrent_auth: 32,
            session_server_url: None,
            online_mode: false,
            prevent_proxy_connections: false,
            view_distance: 7,
            simulation_distance: 3,
            compression_threshold: 256,
            world_dir: PathBuf::from("world"),
            spawn: Spawn::default(),
            hardcore: false,
            gamemode: "survival".into(),
            profile: "vanilla".into(),
            profiles_dir: PathBuf::from("profiles"),
            difficulty: "easy".into(),
            forwarding: Forwarding::None,
            skins_restorer_proxy: false,
            drop_second_position_packet: false,
            brand: "beichenmc".into(),
            allow_flight: true,
            max_tick_time_ms: 60_000,
            chat_spam_threshold_seconds: 10,
            command_spam_threshold_seconds: 10,
            rcon: RconConfig::default(),
            ops_file: PathBuf::from("ops.toml"),
            white_list: false,
            enforce_whitelist: false,
            op_permission_level: 4,
            level_seed: None,
            level_type: "minecraft:normal".into(),
            worldgen_salt: String::new(),
            generator_settings: "{}".into(),
            allow_nether: true,
            spawn_protection: 16,
            entity_broadcast_range_percentage: 100,
            settings_file: None,
            plugins_dir: None,
            join_timeout_ticks: 600,
            db: Default::default(),
            server_root: PathBuf::from("."),
            rng_seed: None,
            resource_pack: ResourcePackConfig::default(),
            region_jobs: RegionJobsConfig::default(),
            anticheat: AnticheatServerConfig::default(),
            telemetry: TelemetryServerConfig::default(),
            replay: ReplayServerConfig::default(),
            update_check: UpdateCheckConfig::default(),
            bedrock: BedrockConfig::default(),
            native_plugins: NativePluginsConfig::default(),
            unknown_keys: BTreeMap::new(),
        }
    }
}

/// `[update_check]` section of `server.toml`.
/// Checks a single public JSON manifest on boot and periodically on a background
/// thread; logs available updates to console and notifies OP players on join.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct UpdateCheckConfig {
    pub enabled: bool,
    pub url: String,
    pub interval_secs: u64,
}

impl Default for UpdateCheckConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            url: "https://beichen.uhce.top/versions.json".into(),
            interval_secs: 21_600,
        }
    }
}

/// `[native_plugins]` section of `server.toml`.
/// Opt-in loader for external native C-ABI runtime addons (`plugins/native/*.so|.dll`).
/// Off by default so standard BeichenMC servers stay strictly sandboxed to WASM.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct NativePluginsConfig {
    pub enabled: bool,
    /// Directory containing native addon shared libraries (default: `<plugins_dir>/native`).
    pub dir: Option<PathBuf>,
    /// Optional explicit allowlist of library file names (empty = load all `.so`/`.dll` in `dir`).
    pub addons: Vec<String>,
}

impl Default for NativePluginsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dir: None,
            addons: Vec::new(),
        }
    }
}

/// `[bedrock.signaling]` — optional NetherNet WebRTC signaling configuration.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct BedrockSignalingConfig {
    pub enabled: bool,
    /// Optional WebSocket/HTTPS signaling endpoint URL.
    pub url: Option<String>,
    /// NetherNet network identifier advertised to signaling peers (0 = auto-generate on boot).
    pub network_id: u64,
    /// Public IPv4/IPv6 addresses advertised in ICE-lite SDP host candidates.
    pub advertise_addresses: Vec<String>,
    /// Optional separate TCP bind address for builtin `/v1/join` signaling.
    pub http_bind: Option<String>,
    /// PEM certificate chain path enabling native `rustls` HTTPS `/v1/join` (required for iOS).
    pub tls_cert: Option<String>,
    /// PEM private key path paired with `tls_cert`.
    pub tls_key: Option<String>,
    /// Persistent PKCS#8 P-384 operator identity key path (preserves TOFU pinning across restarts).
    pub identity_key_path: Option<String>,
    /// Trusted reverse-proxy IPs/CIDRs allowed to supply `X-Forwarded-For`.
    pub trusted_proxies: Vec<String>,
    /// Require verified `a=identity` JWS before allocating WebRTC state on `POST /v1/join`.
    pub require_client_identity: bool,
    /// Optional SQLite database path for `xuid -> java_uuid` account linking.
    pub account_link_db: Option<String>,
    /// Legacy STUN server URIs (ICE-lite does not require STUN).
    pub stun_servers: Vec<String>,
    /// Optional TURN relay URIs.
    pub turn_servers: Vec<String>,
}

impl Default for BedrockSignalingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: None,
            network_id: 0,
            advertise_addresses: Vec::new(),
            http_bind: None,
            tls_cert: None,
            tls_key: None,
            identity_key_path: None,
            trusted_proxies: Vec::new(),
            require_client_identity: false,
            account_link_db: None,
            stun_servers: Vec::new(),
            turn_servers: Vec::new(),
        }
    }
}

/// `[bedrock]` section of `server.toml` — native Bedrock Edition crossplay listener.
///
/// Defaults to `enabled = false` so existing Java-only `server.toml` files work
/// unchanged with zero overhead.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct BedrockConfig {
    pub enabled: bool,
    /// UDP bind address (`host:port`, default `"0.0.0.0:19132"`).
    pub bind: String,
    /// Transport mode: `"raknet"` | `"nethernet"` | `"both"`.
    pub transport: String,
    /// Authentication mode: `"online"` | `"offline"` | `"floodgate"`.
    pub auth_type: String,
    /// Username prefix prepended to Bedrock gamertags (default `"B_"`).
    pub username_prefix: String,
    /// Replacement string for spaces in Xbox gamertags (default `"_"`).
    pub replace_spaces: String,
    /// First MOTD line advertised in RakNet/NetherNet pong (empty = inherit server MOTD).
    pub motd_line1: String,
    /// Second MOTD line advertised in RakNet/NetherNet pong.
    pub motd_line2: String,
    /// Maximum chunk radius advertised to Bedrock clients.
    pub view_distance: i32,
    /// Show coordinates HUD gamerule (`showcoordinates`) for Bedrock players.
    pub show_coordinates: bool,
    /// Allow uploading Bedrock skins to MineSkin for Java viewers (default `false`).
    pub skins_mineskin: bool,
    /// When `true`, sends `ClientCameraAimAssist(Clear, false)` on join to disable Bedrock aim
    /// assist on competitive PvP / UHC servers (default `false`).
    #[serde(alias = "disable-aim-assist")]
    pub disable_aim_assist: bool,
    /// When `true`, inbound `Emote` (`0x8A`) triggers a mainhand/offhand swap for Touch and
    /// Gamepad players (default `true`).
    #[serde(alias = "emote-offhand-swap")]
    pub emote_offhand_swap: bool,
    /// Optional `[bedrock.signaling]` sub-table for NetherNet ICE/WebRTC signaling.
    #[serde(default)]
    pub signaling: BedrockSignalingConfig,
}

impl Default for BedrockConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: "0.0.0.0:19132".into(),
            transport: "both".into(),
            auth_type: "online".into(),
            username_prefix: "B_".into(),
            replace_spaces: "_".into(),
            motd_line1: String::new(),
            motd_line2: "BeichenMC".into(),
            view_distance: 8,
            show_coordinates: true,
            skins_mineskin: false,
            disable_aim_assist: false,
            emote_offhand_swap: true,
            signaling: BedrockSignalingConfig::default(),
        }
    }
}

impl BedrockConfig {
    /// Validate `[bedrock]` fields when `enabled = true`.
    pub fn validate(&self) -> Result<(), anyhow::Error> {
        if !self.enabled {
            return Ok(());
        }
        self.bind.parse::<SocketAddr>().map_err(|e| {
            anyhow::anyhow!("invalid [bedrock].bind {:?}: {e}", self.bind)
        })?;
        match self.transport.as_str() {
            "raknet" | "nethernet" | "both" => {}
            other => {
                anyhow::bail!(
                    "invalid [bedrock].transport {other:?}: expected \"raknet\", \"nethernet\", or \"both\""
                );
            }
        }
        match self.auth_type.as_str() {
            "online" | "offline" | "floodgate" => {}
            other => {
                anyhow::bail!(
                    "invalid [bedrock].auth_type {other:?}: expected \"online\", \"offline\", or \"floodgate\""
                );
            }
        }
        if !(2..=64).contains(&self.view_distance) {
            anyhow::bail!(
                "invalid [bedrock].view_distance {}: must be within 2..=64",
                self.view_distance
            );
        }
        if self.username_prefix.len() > 8 {
            anyhow::bail!(
                "invalid [bedrock].username_prefix {:?}: length must be <= 8",
                self.username_prefix
            );
        }
        if self.signaling.enabled
            && let Some(url) = self.signaling.url.as_deref()
            && !(url.starts_with("wss://")
                || url.starts_with("ws://")
                || url.starts_with("https://")
                || url.starts_with("http://"))
        {
            anyhow::bail!(
                "invalid [bedrock.signaling].url {url:?}: must start with ws://, wss://, http://, or https://"
            );
        }
        Ok(())
    }
}

/// `[anticheat]` section of `server.toml`.
/// Defaults to `enabled = true`, `mode = "shadow"` so existing servers never false-kick on upgrade;
/// operators can switch live via `/anticheat mode <off|shadow|alert|mitigate>` or set `mode` here.
///
/// Per-check rollout lives under `[anticheat.checks]` ([`Self::checks`]): a check
/// pinned there overrides the global `mode`/`enabled` for that check only, which
/// is how a new check is staged `shadow` → `alert` → `mitigate` without touching
/// the rest. Invalid modes, unknown check names, unknown per-check keys and
/// out-of-range numbers are rejected by [`Config::validate`] (called from
/// [`Config::load`]) — a typo can never silently fall back to another mode.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct AnticheatServerConfig {
    pub enabled: bool,
    /// `"off"` | `"shadow"` | `"alert"` | `"mitigate"` (aliases `disabled`, `silent`,
    /// `alerts`, `enforce`/`strict`/`on` are accepted for existing files).
    pub mode: String,
    /// Enable native LOS + acoustic Anti-ESP player culling and metadata redaction.
    pub antiesp_enabled: bool,
    /// Enable inline zero-copy wire Anti-Xray ore obfuscation on chunk sends.
    pub antixray_enabled: bool,
    /// Mix a per-boot random salt into clientbound `hashed_seed` so seed-cracker mods cannot recover ore veins.
    pub obfuscate_biome_seed: bool,
    /// Optional shared HMAC-SHA256 secret for `beichen:tcp_info` snapshots from the edge proxy.
    /// Falls back to `forwarding`'s Velocity secret when omitted.
    pub tcp_info_secret: Option<String>,
    /// Per-check overrides keyed by check name (`fly`, `speed`, `reach`, … —
    /// see `beichen_anticheat::CheckKind::name`). Each entry is either a bare
    /// mode string (`fly = "shadow"`) or a settings table
    /// (`[anticheat.checks.fly]` with `mode`/`enabled`/`weight`/`alert_vl`/
    /// `mitigate_vl`/`decay_per_sec`).
    pub checks: BTreeMap<String, AnticheatCheckEntry>,
}

impl Default for AnticheatServerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: "shadow".into(),
            antiesp_enabled: false,
            antixray_enabled: false,
            obfuscate_biome_seed: false,
            tcp_info_secret: None,
            checks: BTreeMap::new(),
        }
    }
}

/// `[anticheat.checks.<name>]` settings table in `server.toml`: a per-check
/// override mirroring `beichen_anticheat::config::CheckSettings`. Every field
/// is optional; omitted fields keep the engine's per-check defaults (for
/// `mode`/`enabled`, that means inheriting the global setting). Unknown keys
/// are a parse error (`deny_unknown_fields`), never silently ignored.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnticheatCheckServerConfig {
    /// `"off"` | `"shadow"` | `"alert"` | `"mitigate"` (aliases as for `[anticheat] mode`).
    pub mode: Option<String>,
    /// `false` disables this check entirely (equivalent to `mode = "off"`).
    pub enabled: Option<bool>,
    /// VL added per finding = `weight * severity`. Must be finite and `> 0`.
    pub weight: Option<f64>,
    /// VL at which staff alerts start. Must be finite and `>= 0`.
    pub alert_vl: Option<f64>,
    /// VL at which mitigation starts. Must be finite, `>= 0`, and not below
    /// the effective `alert_vl`.
    pub mitigate_vl: Option<f64>,
    /// Linear VL decay in VL per second. Must be finite and `>= 0`.
    pub decay_per_sec: Option<f64>,
}

/// One `[anticheat.checks]` entry: a bare mode string (`fly = "shadow"`) or
/// a settings table (`[anticheat.checks.fly]`).
#[derive(Debug, Clone, PartialEq)]
pub enum AnticheatCheckEntry {
    Mode(String),
    Settings(AnticheatCheckServerConfig),
}

impl<'de> Deserialize<'de> for AnticheatCheckEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match toml::Value::deserialize(deserializer)? {
            toml::Value::String(mode) => Ok(Self::Mode(mode)),
            other => other
                .try_into::<AnticheatCheckServerConfig>()
                .map(Self::Settings)
                .map_err(|e| {
                    <D::Error as serde::de::Error>::custom(format!(
                        "invalid [anticheat.checks.*] entry: {e}"
                    ))
                }),
        }
    }
}

/// `[anticheat]` mode spelling → engine mode (canonical four plus the
/// long-standing aliases). Re-exported by `beichen-state` at its prior
/// `beichen_state::anticheat::parse_mode` location.
pub fn parse_mode(s: &str) -> Option<beichen_anticheat::config::Mode> {
    use beichen_anticheat::config::Mode;
    match s.trim().to_ascii_lowercase().as_str() {
        "off" | "disabled" => Some(Mode::Off),
        "shadow" | "silent" => Some(Mode::Shadow),
        "alert" | "alerts" => Some(Mode::Alert),
        "mitigate" | "enforce" | "strict" | "on" => Some(Mode::Mitigate),
        _ => None,
    }
}

/// Canonical check-name spelling for `[anticheat.checks]` keys: trimmed,
/// lower-cased, `-` → `_` (so `No-Fall` and `no_fall` name the same check).
fn normalize_anticheat_check_name(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace('-', "_")
}

impl AnticheatServerConfig {
    /// Convert this section into the engine's
    /// `beichen_anticheat::config::AnticheatConfig`: the global
    /// `enabled`/`mode` become the defaults every check inherits, and each
    /// `[anticheat.checks]` entry becomes a per-check override layered over
    /// the engine's own per-check defaults (`ac.settings(check)`, so
    /// check-specific defaults such as Fly/Speed decay survive a mode-only
    /// override). A global `enabled = false` or `mode = "off"` (disabled)
    /// wins over every per-check pin.
    ///
    /// Strict: an unknown global/per-check mode, an unknown check name, a
    /// check named twice under different spellings, or a non-finite/
    /// out-of-range VL number is an `Err` naming the offending key — never a
    /// silent fallback. Backward compatible: a file with only the global
    /// `enabled`/`mode` (the pre-per-check shape) converts exactly as before.
    pub fn to_engine_config(
        &self,
    ) -> Result<beichen_anticheat::config::AnticheatConfig, String> {
        use beichen_anticheat::config::{AnticheatConfig, Mode};

        let mut ac = AnticheatConfig::default();
        ac.enabled = self.enabled;
        ac.mode = parse_mode(&self.mode).ok_or_else(|| {
            format!(
                "invalid [anticheat].mode {:?}: expected \"off\", \"shadow\", \"alert\", or \"mitigate\"",
                self.mode
            )
        })?;
        if ac.mode == Mode::Off {
            ac.enabled = false;
        }
        ac.antiesp.enabled = self.antiesp_enabled;
        ac.xray.obfuscate = self.antixray_enabled;

        let valid_names = beichen_anticheat::CheckKind::ALL
            .iter()
            .map(|check| check.name())
            .collect::<Vec<_>>()
            .join(", ");
        let mut seen: std::collections::BTreeSet<beichen_anticheat::CheckKind> =
            std::collections::BTreeSet::new();
        for (raw_name, entry) in &self.checks {
            let name = normalize_anticheat_check_name(raw_name);
            let check = beichen_anticheat::CheckKind::ALL
                .iter()
                .copied()
                .find(|kind| kind.name() == name)
                .ok_or_else(|| {
                    format!(
                        "invalid [anticheat.checks] key {raw_name:?}: not a check name (expected one of: {valid_names})"
                    )
                })?;
            if !seen.insert(check) {
                return Err(format!(
                    "duplicate [anticheat.checks] entry for check `{name}` (key {raw_name:?}): \
                     spellings that normalise to the same check must appear only once"
                ));
            }
            let (mode, enabled, weight, alert_vl, mitigate_vl, decay_per_sec) = match entry {
                AnticheatCheckEntry::Mode(mode) => (Some(mode), None, None, None, None, None),
                AnticheatCheckEntry::Settings(s) => {
                    (s.mode.as_ref(), s.enabled, s.weight, s.alert_vl, s.mitigate_vl, s.decay_per_sec)
                }
            };
            let mut settings = ac.settings(check);
            if let Some(mode) = mode {
                settings.mode = Some(parse_mode(mode).ok_or_else(|| {
                    format!(
                        "invalid [anticheat.checks.{name}].mode {mode:?}: expected \"off\", \"shadow\", \"alert\", or \"mitigate\""
                    )
                })?);
            }
            if let Some(enabled) = enabled {
                settings.enabled = enabled;
            }
            if let Some(weight) = weight {
                if !(weight.is_finite() && weight > 0.0) {
                    return Err(format!(
                        "invalid [anticheat.checks.{name}].weight {weight}: must be finite and > 0"
                    ));
                }
                settings.weight = weight;
            }
            if let Some(alert_vl) = alert_vl {
                if !(alert_vl.is_finite() && alert_vl >= 0.0) {
                    return Err(format!(
                        "invalid [anticheat.checks.{name}].alert_vl {alert_vl}: must be finite and >= 0"
                    ));
                }
                settings.alert_vl = alert_vl;
            }
            if let Some(mitigate_vl) = mitigate_vl {
                if !(mitigate_vl.is_finite() && mitigate_vl >= 0.0) {
                    return Err(format!(
                        "invalid [anticheat.checks.{name}].mitigate_vl {mitigate_vl}: must be finite and >= 0"
                    ));
                }
                settings.mitigate_vl = mitigate_vl;
            }
            if settings.mitigate_vl < settings.alert_vl {
                return Err(format!(
                    "invalid [anticheat.checks.{name}]: mitigate_vl {} must not be below alert_vl {}",
                    settings.mitigate_vl, settings.alert_vl
                ));
            }
            if let Some(decay_per_sec) = decay_per_sec {
                if !(decay_per_sec.is_finite() && decay_per_sec >= 0.0) {
                    return Err(format!(
                        "invalid [anticheat.checks.{name}].decay_per_sec {decay_per_sec}: must be finite and >= 0"
                    ));
                }
                settings.decay_per_sec = decay_per_sec;
            }
            ac.checks.insert(check, settings);
        }
        Ok(ac)
    }

    /// Strict validation of the `[anticheat]` section, run by
    /// [`Config::validate`] at load — exactly [`Self::to_engine_config`]'s
    /// rules, so a typo can never silently fall back to another mode.
    pub fn validate(&self) -> Result<(), anyhow::Error> {
        self.to_engine_config().map(|_| ()).map_err(|e| anyhow::anyhow!(e))
    }
}

/// `[telemetry]` section of `server.toml`.
/// Lock-free tick histograms run in-process at ~45 ns/tick; set `metrics_port = 9100` to expose
/// `127.0.0.1:<port>/metrics` (Prometheus 0.0.4) and `/telemetry.json`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct TelemetryServerConfig {
    pub enabled: bool,
    pub metrics_port: Option<u16>,
}

impl Default for TelemetryServerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            metrics_port: None,
        }
    }
}

/// `[replay]` section of `server.toml`.
/// Controls local storage and optional HTTPS upload of 3D PvE run replays
/// (`.bcreplay` + deduplicated `.bcarena`) to an optional replay server.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ReplayServerConfig {
    pub enabled: bool,
    pub dir: PathBuf,
    /// Optional base URL for remote replay upload (e.g.
    /// `"https://replays.example.com/api/replay"`).
    pub upload_url: Option<String>,
    /// Shared secret sent in `X-Poll-Secret` when uploading replays.
    pub upload_secret: Option<String>,
    /// Archive writer version, pinned when a run starts. Defaults to v7.
    pub format: u8,
    pub profile: Option<String>,
    /// Independent, opt-in phase publisher. Keep its credentials outside server.toml.
    pub live_url: Option<String>,
    pub live_secret_file: Option<PathBuf>,
}

impl Default for ReplayServerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            dir: PathBuf::from("replays"),
            upload_url: None,
            upload_secret: None,
            format: 7,
            profile: None,
            live_url: None,
            live_secret_file: None,
        }
    }
}

/// `server.properties` resource-pack keys, raw (a `server.toml`
/// `[resource_pack]` table takes the same field names).
/// `DedicatedServerProperties.getServerPackInfo`
/// (`DedicatedServerProperties`) resolves them into
/// `MinecraftServer.ServerResourcePackInfo`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ResourcePackConfig {
    /// `resource-pack` — the pack URL; empty means no server pack
    /// (`DedicatedServerProperties`).
    pub url: String,
    /// `resource-pack-sha1` — hex SHA-1 (falls back to the deprecated
    /// `resource-pack-hash` when empty, `DedicatedServerProperties`).
    pub sha1: String,
    /// `resource-pack-hash` — deprecated alias of `resource-pack-sha1`.
    pub hash: String,
    /// `resource-pack-id` — pack UUID; empty derives it from the URL
    /// (`UUID.nameUUIDFromBytes`, `DedicatedServerProperties`).
    pub id: String,
    /// `require-resource-pack` — the client is disconnected when it declines.
    pub required: bool,
    /// `resource-pack-prompt` — the accept/decline dialog message as a JSON
    /// text component (`parseResourcePackPrompt`,
    /// `DedicatedServerProperties`).
    pub prompt: String,
}

/// `MinecraftServer.ServerResourcePackInfo` (`MinecraftServer`):
/// the resolved pack a `ClientboundResourcePackPushPacket` carries.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerResourcePack {
    /// Pack UUID (`ClientboundResourcePackPushPacket.id`).
    pub id: Uuid,
    /// Download URL (`resource-pack`).
    pub url: String,
    /// SHA-1 hex (or `resource-pack-hash`), max 40 chars on the wire.
    pub hash: String,
    /// `require-resource-pack`.
    pub required: bool,
    /// The dialog prompt (`parseResourcePackPrompt`), none when the key is
    /// absent or the component does not parse (vanilla warns and sends none).
    pub prompt: Option<mc_protocol::text::Text>,
}

/// `[region_jobs]` — the host's paced bulk-write queue (`beichen_server::region_jobs`), behind the
/// `region-jobs` WIT interface. The WorldEdit guest keeps its own limits and wand item in its config file.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct RegionJobsConfig {
    /// Block writes drained per level per tick (`region_jobs.blocks_per_tick`). The measured cost of
    /// a write also keeps a tick near 10 ms, so a large job spreads over many ticks.
    pub blocks_per_tick: u32,
    /// Most blocks one job may touch (`region_jobs.max_blocks`); a bigger box is refused at submit.
    pub max_blocks: u64,
}

impl Default for RegionJobsConfig {
    fn default() -> Self {
        Self {
            blocks_per_tick: 50_000,
            max_blocks: 4_000_000,
        }
    }
}

/// `[db.<name>]` — one named database connection. `url_file` holds one
/// `mysql://user:password@host:port/database` URL, read once at startup; it
/// never reaches a guest. Named-statement connections are separate from pools
/// available through `db.query`, even if a manifest names one as a query pool.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct DbConnectionConfig {
    /// File holding the connection URL (kept outside the repo by the deployment).
    pub url_file: PathBuf,
    /// The only plugin id allowed to use the prepared operations on this pool.
    pub write_plugin: Option<String>,
    /// Operator-defined statements; the guest supplies only the key and bound values.
    pub statements: std::collections::BTreeMap<String, String>,
}

impl Default for DbConnectionConfig {
    fn default() -> Self {
        Self {
            url_file: PathBuf::from("db.url"),
            write_plugin: None,
            statements: Default::default(),
        }
    }
}

/// The fallback spawn block (`spawn_block`) when `level.dat` has no usable spawn. The spawn yaw and
/// pitch are `level.dat`'s (`LevelData.RespawnData`), not configuration.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct Spawn {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

/// `forwarding = "none"` or `forwarding = { velocity_secret_file = "…" }`.
#[derive(Debug, Clone)]
pub enum Forwarding {
    None,
    /// Velocity modern forwarding; HMAC key = raw file bytes. `trusted_proxies`
    /// (`None` = any source that knows the secret) lists the source addresses
    /// allowed to forward identities.
    Velocity { secret: Vec<u8>, secret_file: PathBuf, trusted_proxies: Option<Vec<std::net::IpAddr>> },
}

impl Default for Forwarding {
    fn default() -> Self {
        Self::None
    }
}

impl<'de> Deserialize<'de> for Forwarding {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Mode(String),
            Table {
                velocity_secret_file: PathBuf,
                #[serde(default)]
                trusted_proxies: Option<Vec<std::net::IpAddr>>,
            },
        }
        match Raw::deserialize(d)? {
            Raw::Mode(m) if m == "none" => Ok(Forwarding::None),
            Raw::Mode(m) => Err(serde::de::Error::custom(format!(
                "unknown forwarding mode {m:?} (expected \"none\" or {{ velocity_secret_file }} )"
            ))),
            Raw::Table { velocity_secret_file, trusted_proxies } => {
                if trusted_proxies.as_ref().is_some_and(Vec::is_empty) {
                    return Err(serde::de::Error::custom(
                        "trusted_proxies lists no address; leave it out to accept any source",
                    ));
                }
                let raw = std::fs::read(&velocity_secret_file).map_err(|e| {
                    serde::de::Error::custom(format!(
                        "cannot read velocity secret file {}: {e}",
                        velocity_secret_file.display()
                    ))
                })?;
                let trimmed = std::str::from_utf8(&raw)
                    .map(|s| s.trim_end_matches(['\r', '\n']).as_bytes().to_vec())
                    .unwrap_or(raw);
                if trimmed.len() < 16 {
                    return Err(serde::de::Error::custom(format!(
                        "velocity secret file {} is empty or too short (minimum 16 bytes)",
                        velocity_secret_file.display()
                    )));
                }
                if trimmed
                    .windows(b"__SET_ON_DEPLOY__".len())
                    .any(|w| w == b"__SET_ON_DEPLOY__")
                {
                    return Err(serde::de::Error::custom(format!(
                        "velocity secret file {} still contains the __SET_ON_DEPLOY__ placeholder",
                        velocity_secret_file.display()
                    )));
                }
                Ok(Forwarding::Velocity { secret: trimmed, secret_file: velocity_secret_file, trusted_proxies })
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct RconConfig {
    pub enabled: bool,
    pub bind: String,
    pub port: u16,
    pub password: String,
}

impl Default for RconConfig {
    fn default() -> Self {
        Self { enabled: false, bind: "127.0.0.1".into(), port: 25575, password: String::new() }
    }
}

impl Config {
    /// Read `server.toml`, then the `server.properties` beside it.
    ///
    /// Precedence: [`Config::default`], then `server.toml` (absent → defaults),
    /// then `server.properties` (its keys win over both). A root with **no**
    /// `server.toml` is a legal layout — it is the vanilla/Paper one, where
    /// `server.properties` is the only settings file
    /// (`DedicatedServerSettings`, `DedicatedServerSettings`
    /// reads nothing else), and `server.toml` only adds the BeichenMC-only keys.
    ///
    /// A `server.toml` that still carries a moved key fails with each key's
    /// new name. A table of a plugin section that moved out (`[vanish]`,
    /// `[chat]`) or any other unknown key is ignored with one warning each
    /// (see [`Config::unknown_key_warnings`]).
    /// When `server.properties` is missing it is written first:
    /// `Config::default()` values overlaid with the profile seed's
    /// `server-properties` map, the mapped keys first, then every other key of
    /// the `crates/paper/reference/*/server.properties` reference at its
    /// default. Unmapped keys are kept for vanilla compatibility but not read.
    pub fn load(path: &Path) -> Result<Self, anyhow::Error> {
        // `server.toml` is optional: a vanilla/Paper root has exactly one
        // settings file and it is `server.properties`.
        let mut cfg: Config = if path.is_file() {
            let text = std::fs::read_to_string(path)
                .map_err(|e| anyhow::anyhow!("reading {}: {e}", path.display()))?;
            let doc: toml::Table = toml::from_str(&text)
                .map_err(|e| anyhow::anyhow!("parsing {}: {e}", path.display()))?;
            let moved = moved_keys(&doc);
            anyhow::ensure!(moved.is_empty(), "{}", moved_key_error(path, &moved));
            toml::from_str(&text)
                .map_err(|e| anyhow::anyhow!("parsing {}: {e}", path.display()))?
        } else {
            Config::default()
        };

        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let props_path = dir.join("server.properties");
        if !props_path.is_file() {
            let seed = cfg.profile_server_props_seed().unwrap_or_else(|e| {
                tracing::warn!("profile seed for server.properties: {e}; using defaults");
                Default::default()
            });
            let mut init_cfg = cfg.clone();
            if matches!(init_cfg.forwarding, Forwarding::None) {
                // Standalone first boot matches vanilla/Paper/Purpur: Mojang
                // authentication on and listening on all interfaces (`server-ip=`),
                // unless the profile seed overrides either key.
                init_cfg.online_mode = true;
                init_cfg.bind = String::new();
            }
            write_default_properties(&props_path, &init_cfg, &seed)
                .map_err(|e| anyhow::anyhow!("writing {}: {e}", props_path.display()))?;
        }
        for (key, value) in read_properties(&props_path).map_err(anyhow::Error::msg)? {
            cfg.apply_server_property(&key, &value)
                .map_err(|e| anyhow::anyhow!("{}: {key}: {e}", props_path.display()))?;
        }
        cfg.validate()?;
        cfg.favicon = load_server_icon(&dir.join("server-icon.png"));
        // `DedicatedServerProperties` warns about the resource-pack keys once, at load.
        for w in cfg.resource_pack_warnings() {
            tracing::warn!("{w}");
        }
        for w in cfg.unknown_key_warnings() {
            tracing::warn!("{w}");
        }
        Ok(cfg)
    }

    /// The boot warnings for `server.toml` keys this build does not read: one
    /// per key. A table of a plugin section that moved out names its guest's
    /// config file ([`MOVED_SECTIONS`]); any other key is named as unknown.
    /// Nothing here fails the boot.
    pub fn unknown_key_warnings(&self) -> Vec<String> {
        self.unknown_keys
            .keys()
            .map(|key| match MOVED_SECTIONS.iter().find(|(section, _)| section == key) {
                Some((section, file)) => {
                    format!("server.toml: [{section}] moved to {file}; the table is ignored here")
                }
                None => format!("server.toml: unknown key or section `{key}` is ignored"),
            })
            .collect()
    }

    /// Apply one `server.properties` `key=value` pair (the vanilla key map of
    /// `beichen-base-split-config-profiler-plan.md` B2). Keys the server does
    /// not read are `Ok(())`; a known key with a bad value is `Err`.
    pub fn apply_server_property(&mut self, key: &str, value: &str) -> Result<(), String> {
        fn int<T: std::str::FromStr>(v: &str) -> Result<T, String>
        where
            T::Err: std::fmt::Display,
        {
            v.parse().map_err(|e: T::Err| format!("{e}"))
        }
        fn boolean(v: &str) -> bool {
            v.eq_ignore_ascii_case("true")
        }
        match key {
            "server-ip" => {
                // Vanilla's empty `server-ip` binds every interface.
                self.bind = if value.is_empty() {
                    "0.0.0.0".into()
                } else {
                    value.into()
                };
            }
            "server-port" => self.port = int(value)?,
            "online-mode" => self.online_mode = boolean(value),
            "prevent-proxy-connections" => self.prevent_proxy_connections = boolean(value),
            "motd" => self.motd = value.into(),
            "max-players" => self.max_players = int(value)?,
            "view-distance" => self.view_distance = int(value)?,
            "simulation-distance" => self.simulation_distance = int(value)?,
            "network-compression-threshold" => self.compression_threshold = int(value)?,
            "chat-spam-threshold-seconds" => self.chat_spam_threshold_seconds = int(value)?,
            "command-spam-threshold-seconds" => self.command_spam_threshold_seconds = int(value)?,
            "hardcore" => self.hardcore = boolean(value),
            "gamemode" => self.gamemode = value.into(),
            "difficulty" => self.difficulty = value.into(),
            "allow-flight" => self.allow_flight = boolean(value),
            "max-tick-time" => {
                // Vanilla (`DedicatedServerProperties` + `ServerWatchdog`) accepts any
                // signed 64-bit integer; `<= 0` (commonly `-1` or `0`) disables the watchdog.
                let n: i64 = int(value)?;
                self.max_tick_time_ms = if n <= 0 { 0 } else { n as u64 };
            }
            "white-list" => self.white_list = boolean(value),
            "enforce-whitelist" => self.enforce_whitelist = boolean(value),
            "op-permission-level" => self.op_permission_level = int(value)?,
            "enable-rcon" => self.rcon.enabled = boolean(value),
            "rcon.port" => self.rcon.port = int(value)?,
            "rcon.password" => self.rcon.password = value.into(),
            "level-name" => self.world_dir = PathBuf::from(value),
            "level-seed" => {
                self.level_seed = if value.is_empty() {
                    None
                } else {
                    Some(int(value)?)
                };
            }
            "level-type" => {
                self.level_type = if value.is_empty() {
                    "minecraft:normal".into()
                } else {
                    value.into()
                };
            }
            "worldgen-salt" => {
                self.worldgen_salt = value.trim().into();
            }
            "generator-settings" => {
                self.generator_settings = if value.is_empty() {
                    "{}".into()
                } else {
                    value.into()
                };
            }
            "allow-nether" => self.allow_nether = boolean(value),
            "spawn-protection" => self.spawn_protection = int(value)?,
            "entity-broadcast-range-percentage" => {
                // `DedicatedServerProperties` clamps the property to
                // `Mth.clamp(Integer.parseInt(v), 10, 1000)`; the raw value is a multiplier on
                // every player's tracking range (`DedicatedServer.getScaledTrackingDistance`,
                // ), so an unclamped 0 or negative hides every entity and a huge one
                // blows the tracking window up.
                let n: i32 = int(value)?;
                let clamped = n.clamp(10, 1000);
                if clamped != n {
                    tracing::warn!(
                        "entity-broadcast-range-percentage {n} clamped to {clamped} (vanilla range 10..=1000)"
                    );
                }
                self.entity_broadcast_range_percentage = clamped;
            }
            "resource-pack" => self.resource_pack.url = value.into(),
            "resource-pack-sha1" => self.resource_pack.sha1 = value.into(),
            "resource-pack-hash" => self.resource_pack.hash = value.into(),
            "resource-pack-id" => self.resource_pack.id = value.into(),
            "require-resource-pack" => self.resource_pack.required = boolean(value),
            "resource-pack-prompt" => self.resource_pack.prompt = value.into(),
            _ => {}
        }
        Ok(())
    }

    /// This `Config`'s value as `server.properties` text for `key` (the
    /// inverse of [`Config::apply_server_property`]); `None` on unmapped keys.
    pub fn server_property_value(&self, key: &str) -> Option<String> {
        Some(match key {
            "server-ip" => self.bind.clone(),
            "server-port" => self.port.to_string(),
            "online-mode" => self.online_mode.to_string(),
            "prevent-proxy-connections" => self.prevent_proxy_connections.to_string(),
            "motd" => self.motd.clone(),
            "max-players" => self.max_players.to_string(),
            "view-distance" => self.view_distance.to_string(),
            "simulation-distance" => self.simulation_distance.to_string(),
            "network-compression-threshold" => self.compression_threshold.to_string(),
            "chat-spam-threshold-seconds" => self.chat_spam_threshold_seconds.to_string(),
            "command-spam-threshold-seconds" => self.command_spam_threshold_seconds.to_string(),
            "hardcore" => self.hardcore.to_string(),
            "gamemode" => self.gamemode.clone(),
            "difficulty" => self.difficulty.clone(),
            "allow-flight" => self.allow_flight.to_string(),
            "max-tick-time" => self.max_tick_time_ms.to_string(),
            "white-list" => self.white_list.to_string(),
            "enforce-whitelist" => self.enforce_whitelist.to_string(),
            "op-permission-level" => self.op_permission_level.to_string(),
            "enable-rcon" => self.rcon.enabled.to_string(),
            "rcon.port" => self.rcon.port.to_string(),
            "rcon.password" => self.rcon.password.clone(),
            "level-name" => self.world_dir.display().to_string(),
            "level-seed" => self.level_seed.map(|s| s.to_string()).unwrap_or_default(),
            "level-type" => self.level_type.clone(),
            "worldgen-salt" => self.worldgen_salt.clone(),
            "generator-settings" => self.generator_settings.clone(),
            "allow-nether" => self.allow_nether.to_string(),
            "spawn-protection" => self.spawn_protection.to_string(),
            "entity-broadcast-range-percentage" => {
                self.entity_broadcast_range_percentage.to_string()
            }
            "resource-pack" => self.resource_pack.url.clone(),
            "resource-pack-sha1" => self.resource_pack.sha1.clone(),
            "resource-pack-hash" => self.resource_pack.hash.clone(),
            "resource-pack-id" => self.resource_pack.id.clone(),
            "require-resource-pack" => self.resource_pack.required.to_string(),
            "resource-pack-prompt" => self.resource_pack.prompt.clone(),
            _ => return None,
        })
    }

    /// The profile seed's `server-properties` map for this `Config`'s
    /// `profile`/`profiles_dir` (`<profiles_dir>/<profile>.yml`, vanilla key
    /// names). An absent seed resolves to an empty map.
    pub fn profile_server_props_seed(&self) -> Result<BTreeMap<String, String>, String> {
        let seed = self.profiles_dir.join(format!("{}.yml", self.profile));
        let settings =
            beichen_paper::load_settings(seed.is_file().then_some(seed.as_path()), None)?;
        Ok(settings.server_props_seed)
    }

    /// `level-seed` set → the profile's `[world] seed` is overridden. The
    /// server applies it to the world generation spec (and the spawn query);
    /// generation never uses the `level.dat` seed of an existing world.
    pub fn world_seed(&self, profile_seed: i64) -> i64 {
        self.level_seed.unwrap_or(profile_seed)
    }

    /// True when `server.properties` requests a superflat overworld
    /// (`level-type=minecraft:flat`, `minecraft\:flat`, `flat`, or `FLAT`).
    pub fn is_flat_world(&self) -> bool {
        let raw = self.level_type.trim();
        let stripped = raw
            .strip_prefix("minecraft:")
            .or_else(|| raw.strip_prefix("MINECRAFT:"))
            .unwrap_or(raw);
        stripped.eq_ignore_ascii_case("flat")
    }

    /// True when `server.properties` explicitly selects the experimental Turbo
    /// worldgen profile (`level-type=beichen:turbo`, `beichen:vanilla_turbo`, or `turbo`).
    pub fn is_turbo_world(&self) -> bool {
        let raw = self.level_type.trim().to_ascii_lowercase();
        let stripped = raw.strip_prefix("beichen:").unwrap_or(&raw);
        matches!(stripped, "turbo" | "vanilla_turbo" | "vanilla-turbo")
    }

    /// `DedicatedServerProperties.getServerPackInfo`
    /// (`DedicatedServerProperties`): the raw
    /// [`ResourcePackConfig`] as the `ServerResourcePackInfo`
    /// (`MinecraftServer`) the configuration task pushes. `None`
    /// with an empty `resource-pack` or an unparseable `resource-pack-id`
    /// (vanilla carries no pack then). Pure: the warnings are
    /// [`Self::resource_pack_warnings`], logged once at load.
    pub fn server_resource_pack(&self) -> Option<ServerResourcePack> {
        let c = &self.resource_pack;
        if c.url.is_empty() {
            return None;
        }
        // `getServerPackInfo`: an absent id is the UUID of the URL.
        let id = if c.id.is_empty() {
            name_uuid_from_bytes(c.url.as_bytes())
        } else {
            c.id.parse().ok()?
        };
        Some(ServerResourcePack {
            id,
            url: c.url.clone(),
            hash: Self::resource_pack_hash(c).to_string(),
            required: c.required,
            prompt: parse_resource_pack_prompt(&c.prompt),
        })
    }

    /// The vanilla boot warnings for the resource-pack keys
    /// (`DedicatedServerProperties.getServerPackInfo`, `parseResourcePackPrompt`),
    /// in vanilla's order. Empty when the keys are fine or no pack is configured.
    pub fn resource_pack_warnings(&self) -> Vec<String> {
        let c = &self.resource_pack;
        let mut out = Vec::new();
        if c.url.is_empty() {
            return out;
        }
        if !c.sha1.is_empty() && !c.hash.is_empty() {
            out.push("resource-pack-hash is deprecated and found along side resource-pack-sha1. resource-pack-hash will be ignored.".into());
        } else if c.sha1.is_empty() && !c.hash.is_empty() {
            out.push("resource-pack-hash is deprecated. Please use resource-pack-sha1 instead.".into());
        }
        let hash = Self::resource_pack_hash(c);
        if hash.is_empty() {
            out.push("You specified a resource pack without providing a sha1 hash. Pack will be updated on the client only if you change the name of the pack.".into());
        } else if !is_sha1_hex(hash) {
            out.push("Invalid sha1 for resource-pack-sha1".into());
        }
        if !c.prompt.is_empty() && parse_resource_pack_prompt(&c.prompt).is_none() {
            out.push(format!("Failed to parse resource pack prompt '{}'", c.prompt));
        }
        if c.id.is_empty() {
            out.push(format!("resource-pack-id missing, using default of {}", name_uuid_from_bytes(c.url.as_bytes())));
        } else if c.id.parse::<Uuid>().is_err() {
            out.push(format!("Failed to parse '{}' into UUID", c.id));
        }
        out
    }

    /// `MinecraftServer.isResourcePackRequired` (`MinecraftServer`):
    /// the resolved pack exists and is required — the decline check of
    /// `ServerCommonPacketListenerImpl.handleResourcePackResponse`.
    pub fn is_resource_pack_required(&self) -> bool {
        self.server_resource_pack().is_some_and(|p| p.required)
    }

    /// `getServerPackInfo`'s hash choice (`DedicatedServerProperties`):
    /// `resource-pack-sha1` wins, the deprecated `resource-pack-hash` is the fallback.
    fn resource_pack_hash(c: &ResourcePackConfig) -> &str {
        if c.sha1.is_empty() { &c.hash } else { &c.sha1 }
    }

    pub fn bind_addr(&self) -> Result<SocketAddr, std::io::Error> {
        format!("{}:{}", self.bind, self.port)
            .parse()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))
    }

    /// Fail-closed validation of security-sensitive config combinations.
    pub fn validate(&self) -> Result<(), anyhow::Error> {
        if self.online_mode && !matches!(self.forwarding, Forwarding::None) {
            anyhow::bail!(
                "invalid authentication config: `online-mode=true` in server.properties cannot \
                 be combined with proxy `forwarding` in server.toml. Set `online-mode=false` in \
                 server.properties when running behind BeichenProxy/Velocity, or set \
                 `forwarding = \"none\"` in server.toml for standalone online-mode."
            );
        }
        if let Some(url) = self.session_server_url.as_deref()
            && !(url.starts_with("https://") || url.starts_with("http://"))
        {
            anyhow::bail!(
                "invalid session_server_url {url:?}: must start with https:// or http://"
            );
        }
        self.bedrock.validate()?;
        self.anticheat.validate()?;
        Ok(())
    }

    /// The boot warning for an exposed unauthenticated server. A non-loopback
    /// bind with `online-mode=false` and no proxy forwarding lets any client
    /// join under any name. `None` when `online-mode=true`, the bind is
    /// loopback, or proxy forwarding is configured.
    pub fn exposure_warning(&self) -> Option<String> {
        let loopback = self.is_loopback_bind();
        (!self.online_mode && matches!(self.forwarding, Forwarding::None) && !loopback).then(|| {
            format!(
                "server-ip is {} with online-mode=false and no proxy forwarding: players are not \
                 authenticated, so any client can join under any name. Set online-mode=true in \
                 server.properties, bind 127.0.0.1, or configure Velocity forwarding.",
                self.bind
            )
        })
    }

    /// Warning when Velocity forwarding is enabled on a non-loopback bind
    /// without a `trusted_proxies` allowlist: any internet peer can still reach
    /// the backend TCP accept loop and pre-play parser before HMAC verification.
    pub fn proxy_allowlist_warning(&self) -> Option<String> {
        let loopback = self.is_loopback_bind();
        (matches!(self.forwarding, Forwarding::Velocity { trusted_proxies: None, .. }) && !loopback)
            .then(|| {
                format!(
                    "server-ip is {} with Velocity forwarding and no trusted_proxies allowlist: \
                     untrusted peers can still reach the pre-play parser. Bind 127.0.0.1 or set \
                     forwarding.trusted_proxies.",
                    self.bind
                )
            })
    }

    fn is_loopback_bind(&self) -> bool {
        self.bind == "localhost"
            || self.bind.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }

    /// `Difficulty.getId` (0 peaceful .. 3 hard); hardcore always forces hard (3).
    pub fn difficulty_id(&self) -> u8 {
        if self.hardcore {
            return 3;
        }
        match self.difficulty.as_str() {
            "peaceful" => 0,
            "normal" => 2,
            "hard" => 3,
            _ => 1,
        }
    }

    /// `GameType.getId` (0 survival, 1 creative, 2 adventure, 3 spectator).
    pub fn gamemode_id(&self) -> i32 {
        match self.gamemode.as_str() {
            "creative" => 1,
            "adventure" => 2,
            "spectator" => 3,
            _ => 0,
        }
    }
}

// ---------------------------------------------------------------------------
/// `parseResourcePackPrompt` (`DedicatedServerProperties`): the
/// JSON text component, or `None` (vanilla warns and sends no prompt).
fn parse_resource_pack_prompt(prompt: &str) -> Option<mc_protocol::text::Text> {
    if prompt.is_empty() {
        return None;
    }
    let v = serde_json::from_str::<serde_json::Value>(prompt).ok()?;
    mc_protocol::text::Text::from_nbt(&mc_nbt::json_to_nbt(&v)).ok()
}

/// Java `UUID.nameUUIDFromBytes`: MD5 of the bytes with the version-3 and
/// IETF-variant bits set.
fn name_uuid_from_bytes(bytes: &[u8]) -> Uuid {
    use md5::Digest;
    let mut b: [u8; 16] = md5::Md5::digest(bytes).into();
    b[6] = (b[6] & 0x0f) | 0x30;
    b[8] = (b[8] & 0x3f) | 0x80;
    Uuid::from_bytes(b)
}

/// `DedicatedServerProperties.SHA1` (`DedicatedServerProperties`):
/// `^[a-fA-F0-9]{40}$`.
fn is_sha1_hex(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

// ---------------------------------------------------------------------------
// server.properties
// ---------------------------------------------------------------------------

/// The plugin sections that `server.toml` carried before their guest owned
/// them, as `(table, the file that now holds the setting)`. The boot ignores
/// such a table and warns once ([`Config::unknown_key_warnings`]).
pub const MOVED_SECTIONS: &[(&str, &str)] = &[
    ("vanish", "plugins/vanish/config.yml"),
    ("chat", "plugins/chat/config.yml"),
    // Split slice 8: the commands and the wand are the `worldedit` guest; the host keeps only the job pacing.
    ("worldedit", "plugins/worldedit/config.yml (job pacing: [region_jobs])"),
    // Split slice 9: the resolver is the `luckperms` guest, reading the database through `[db.luckperms]`.
    ("permissions", "[db.luckperms] (url_file) and plugins/luckperms/config.yml"),
];

/// The `server.toml` top-level keys that moved to `server.properties`, in
/// file-emission order, with their vanilla names.
pub const MOVED_KEYS: &[(&str, &str)] = &[
    ("bind", "server-ip"),
    ("port", "server-port"),
    ("online_mode", "online-mode"),
    ("prevent_proxy_connections", "prevent-proxy-connections"),
    ("motd", "motd"),
    ("max_players", "max-players"),
    ("view_distance", "view-distance"),
    ("simulation_distance", "simulation-distance"),
    ("compression_threshold", "network-compression-threshold"),
    ("chat_spam_threshold_seconds", "chat-spam-threshold-seconds"),
    (
        "command_spam_threshold_seconds",
        "command-spam-threshold-seconds",
    ),
    ("hardcore", "hardcore"),
    ("gamemode", "gamemode"),
    ("difficulty", "difficulty"),
    ("allow_flight", "allow-flight"),
    ("max_tick_time_ms", "max-tick-time"),
    ("white_list", "white-list"),
    ("enforce_whitelist", "enforce-whitelist"),
    ("op_permission_level", "op-permission-level"),
    ("world_dir", "level-name"),
    ("level_seed", "level-seed"),
    ("allow_nether", "allow-nether"),
    ("spawn_protection", "spawn-protection"),
    (
        "entity_broadcast_range_percentage",
        "entity-broadcast-range-percentage",
    ),
];

/// The `[rcon]` keys that moved to `server.properties` (`rcon.bind` is
/// BeichenMC-only and stays in `server.toml`).
pub const MOVED_RCON_KEYS: &[(&str, &str)] = &[
    ("enabled", "enable-rcon"),
    ("port", "rcon.port"),
    ("password", "rcon.password"),
];

/// The resource-pack keys `Config` maps (`apply_server_property`), appended
/// to the emitted file's mapped section in `server.properties` order
/// (`crates/paper/reference/purpur-26.3/server.properties`). The deprecated
/// `resource-pack-hash` is read but never emitted — vanilla does not write
/// it either.
const RESOURCE_PACK_KEYS: &[&str] = &[
    "require-resource-pack",
    "resource-pack",
    "resource-pack-id",
    "resource-pack-prompt",
    "resource-pack-sha1",
];

/// World generation keys mapped from `server.properties` (`level-type` and
/// `generator-settings`).
const WORLD_GEN_KEYS: &[&str] = &["level-type", "generator-settings"];

/// Every `server.properties` key `Config` maps, in file-emission order.
pub fn property_key_order() -> Vec<&'static str> {
    MOVED_KEYS
        .iter()
        .map(|(_, p)| *p)
        .chain(MOVED_RCON_KEYS.iter().map(|(_, p)| *p))
        .chain(WORLD_GEN_KEYS.iter().copied())
        .chain(RESOURCE_PACK_KEYS.iter().copied())
        .collect()
}

/// The Purpur `server.properties` reference the generated file copies its
/// unmapped keys from (committed by the B1 orchestrator).
const REFERENCE_PROPERTIES: &str =
    include_str!("../../paper/reference/purpur-26.3/server.properties");

/// Unescape a Java `.properties` value (`java.util.Properties.loadConvert`):
/// handles `\uXXXX` (including surrogate pairs), `\n`, `\r`, `\t`, `\f`, and
/// any escaped literal (`\\`, `\:`, `\=`, `\ `, etc.).
pub fn unescape_properties_value(raw: &str) -> String {
    if !raw.contains('\\') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('f') => out.push('\x0C'),
            Some('u') => {
                let mut hex = String::with_capacity(4);
                for _ in 0..4 {
                    if let Some(&h) = chars.peek() {
                        if h.is_ascii_hexdigit() {
                            hex.push(chars.next().unwrap());
                        } else {
                            break;
                        }
                    }
                }
                if hex.len() == 4 {
                    if let Ok(code) = u16::from_str_radix(&hex, 16) {
                        if (0xD800..=0xDBFF).contains(&code) {
                            // High surrogate: consume paired `\uXXXX` low surrogate if present.
                            let mut look = chars.clone();
                            if look.next() == Some('\\') && look.next() == Some('u') {
                                let mut lo_hex = String::with_capacity(4);
                                for _ in 0..4 {
                                    if let Some(h) = look.next() {
                                        if h.is_ascii_hexdigit() {
                                            lo_hex.push(h);
                                        }
                                    }
                                }
                                if lo_hex.len() == 4 {
                                    if let Ok(lo) = u16::from_str_radix(&lo_hex, 16) {
                                        if (0xDC00..=0xDFFF).contains(&lo) {
                                            let cp = 0x10000
                                                + (((code as u32) - 0xD800) << 10)
                                                + ((lo as u32) - 0xDC00);
                                            if let Some(ch) = char::from_u32(cp) {
                                                out.push(ch);
                                                chars = look;
                                                continue;
                                            }
                                        }
                                    }
                                }
                            }
                        } else if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                            continue;
                        }
                    }
                }
                out.push_str("\\u");
                out.push_str(&hex);
            }
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Load `server-icon.png` (Minecraft 64×64 PNG, capped at 64 KiB) as a
/// `data:image/png;base64,...` status favicon string.
pub fn load_server_icon(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || bytes.len() > 65_536 || &bytes[..8] != PNG_MAGIC {
        tracing::warn!(
            "ignoring {}: must be a valid PNG <= 64 KiB (got {} bytes)",
            path.display(),
            bytes.len()
        );
        return None;
    }
    Some(format!("data:image/png;base64,{}", encode_base64(&bytes)))
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 0x3F) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 0x3F) as usize] as char } else { '=' });
    }
    out
}

/// Parse a `server.properties` body into its `key=value` pairs in file order.
/// Comments and blanks are skipped; the separator is the first `=` and values
/// are Java `.properties`-unescaped (`\uXXXX`, `\n`, `\:`, etc.).
pub fn parse_properties(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with('!') {
            continue;
        }
        let Some((k, v)) = t.split_once('=') else {
            continue;
        };
        let k = k.trim();
        if !k.is_empty() {
            out.push((k.to_string(), unescape_properties_value(v.trim())));
        }
    }
    out
}

/// Read `path` as `server.properties` pairs; a missing file is an empty list.
pub fn read_properties(path: &Path) -> Result<Vec<(String, String)>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(parse_properties(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{}: reading: {e}", path.display())),
    }
}

/// `key=value` inside a `server.properties` body: the first existing line is
/// replaced in place, a new key is appended. Returns the new text and the
/// value the key previously held, if any.
pub fn set_property(text: &str, key: &str, value: &str) -> (String, Option<String>) {
    let mut out = String::with_capacity(text.len() + key.len() + value.len() + 2);
    let mut prev = None;
    for line in text.lines() {
        let t = line.trim_start();
        let is_key = prev.is_none()
            && !t.starts_with('#')
            && !t.starts_with('!')
            && t.strip_prefix(key)
                .is_some_and(|rest| rest.trim_start().starts_with('='));
        if is_key {
            prev = line.split_once('=').map(|(_, v)| v.trim().to_string());
            let _ = writeln!(out, "{key}={value}");
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if prev.is_none() {
        let _ = writeln!(out, "{key}={value}");
    }
    (out, prev)
}

/// Write `key=value` into the `server.properties` at `path`, preserving every
/// other line; creates the file when missing. Returns the previous value.
pub fn rewrite_property(path: &Path, key: &str, value: &str) -> Result<Option<String>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            String::from("#Minecraft server properties\n")
        }
        Err(e) => return Err(format!("{}: reading: {e}", path.display())),
    };
    let (out, prev) = set_property(&text, key, value);
    if prev.as_deref() == Some(value) {
        return Ok(prev);
    }
    std::fs::write(path, out).map_err(|e| format!("{}: writing: {e}", path.display()))?;
    Ok(prev)
}

/// The generated `server.properties` text: `cfg`'s mapped keys first, then
/// every other reference key at its reference default (plus the vanilla
/// defaults Paper no longer prints) under the compatibility comment, the
/// profile `seed` overlaid over both blocks, extra seed keys last.
pub fn default_properties_text(cfg: &Config, seed: &BTreeMap<String, String>) -> String {
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    // `overwrite: false` fills a key only when nothing set it yet.
    let mut push = |k: &str, v: String, overwrite: bool| {
        match values.get(k) {
            Some(_) if !overwrite => return,
            Some(_) => {}
            None => order.push(k.to_string()),
        }
        values.insert(k.to_string(), v);
    };
    for k in property_key_order() {
        if let Some(v) = cfg.server_property_value(k) {
            push(k, v, true);
        }
    }
    // The reference (a stock Purpur run's file) and the vanilla extras only
    // fill keys `cfg` does not map: `cfg` holds BeichenMC's defaults, and the
    // reference must not override them (it carried white-list=true and view
    // distance 10, which every generated file then inherited).
    for (k, v) in parse_properties(REFERENCE_PROPERTIES) {
        push(&k, v, false);
    }
    // Vanilla keys a Purpur `server.properties` no longer prints (Paper moved
    // them into its own config files): emitted at their vanilla defaults so
    // the file stays a complete vanilla-compatible properties set.
    for (k, v) in [
        ("enable-command-block", "false"),
        ("pvp", "true"),
        ("spawn-animals", "true"),
        ("spawn-monsters", "true"),
        ("spawn-npcs", "true"),
    ] {
        push(k, v.to_string(), false);
    }
    for (k, v) in seed {
        push(k, v.clone(), true);
    }
    // A generated secret in the committed reference must never ship.
    values.insert("management-server-secret".to_string(), String::new());

    let mapped = property_key_order();
    let mut out = String::from("#Minecraft server properties\n");
    for k in &mapped {
        let _ = writeln!(out, "{k}={}", values[*k]);
    }
    out.push_str(
        "# Present for vanilla compatibility; BeichenMC does not read the keys below yet.\n",
    );
    for k in order.iter().filter(|k| !mapped.contains(&k.as_str())) {
        let _ = writeln!(out, "{k}={}", values[k]);
    }
    out
}

/// Write the generated `server.properties` (see [`default_properties_text`]).
pub fn write_default_properties(
    path: &Path,
    cfg: &Config,
    seed: &BTreeMap<String, String>,
) -> std::io::Result<()> {
    std::fs::write(path, default_properties_text(cfg, seed))
}

/// Every moved key a parsed `server.toml` document still carries, as
/// `(toml key, new name)` — the list the load error names.
pub fn moved_keys(doc: &toml::Table) -> Vec<(&'static str, &'static str)> {
    let mut out = Vec::new();
    for (toml_key, prop) in MOVED_KEYS {
        if doc.contains_key(*toml_key) {
            out.push((*toml_key, *prop));
        }
    }
    if doc.contains_key("chunky") {
        out.push(("chunky.continue_on_restart", "beichenmc.yml: beichen.pregen.resume-on-boot"));
    }
    if doc.contains_key("settings_file") {
        out.push(("settings_file", "beichenmc.yml"));
    }
    if let Some(rcon) = doc.get("rcon").and_then(toml::Value::as_table) {
        for (toml_key, prop) in MOVED_RCON_KEYS {
            if rcon.contains_key(*toml_key) {
                out.push((*toml_key, *prop));
            }
        }
    }
    out
}

/// The `Config::load` error for a `server.toml` that still holds moved keys:
/// each key with its new name, then where the vanilla keys live.
pub fn moved_key_error(path: &Path, moved: &[(&str, &str)]) -> String {
    let mut msg = format!(
        "{}: these keys are no longer read from server.toml:",
        path.display()
    );
    for (toml_key, prop) in moved {
        let _ = write!(msg, "\n  {toml_key} -> {prop}");
    }
    let _ = write!(
        msg,
        "\nA bare name is a server.properties key (server.properties sits beside server.toml); \
         a `beichenmc.yml:` entry names its file. Remove the keys from server.toml to boot."
    );
    msg
}

/// `ops.toml` — list of operator UUIDs/names. `[[ops]] name="…" uuid="…" level=4`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OpsFile {
    #[serde(default)]
    pub ops: Vec<OpEntry>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OpEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    #[serde(default = "default_op_level")]
    pub level: u8,
    #[serde(default, alias = "bypassesPlayerLimit", skip_serializing_if = "is_false")]
    pub bypasses_player_limit: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn default_op_level() -> u8 {
    4
}

impl OpsFile {
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => match toml::from_str(&text) {
                Ok(f) => f,
                Err(e) => {
                    tracing::warn!("parsing {}: {e}; no ops", path.display());
                    OpsFile { ops: Vec::new() }
                }
            },
            Err(_) => OpsFile { ops: Vec::new() },
        }
    }

    /// Highest op level for this identity (0 = not opped). Identity is the
    /// UUID alone: `ServerOpList` keys its map by `NameAndId.id()`
    /// (`ServerOpList`); the recorded name is display metadata,
    /// never a case-insensitive second key. The name parameter stays for the
    /// call sites (and for name-only legacy entries, which cannot authorize
    /// anyone without a UUID).
    pub fn level_of(&self, uuid: &Uuid, _name: &str) -> u8 {
        self.ops
            .iter()
            .filter(|e| {
                e.uuid
                    .as_deref()
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .is_some_and(|u| u == *uuid)
            })
            .map(|e| e.level)
            .max()
            .unwrap_or(0)
    }

    /// Whether any op entry for `uuid` grants player-limit bypass.
    pub fn bypasses_player_limit(&self, uuid: &Uuid) -> bool {
        self.ops.iter().any(|e| {
            e.bypasses_player_limit
                && e.uuid
                    .as_deref()
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .is_some_and(|u| u == *uuid)
        })
    }

    /// The `ops.toml` text (the caller writes it, so the write can be queued off the tick thread).
    pub fn render(&self) -> std::io::Result<String> {
        toml::to_string_pretty(self).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Queue the atomic write of `ops.toml` on the fs-writer. It is the only path that writes the file: every save (`/op`, `/deop`,
    /// a plugin's de-op) goes through the writer's FIFO, so writes land in the order they were made and never interleave on the
    /// shared `ops.toml.tmp` (M4). Code that reads the file straight after a save drains the writer first.
    pub fn queue_save(&self, path: &Path) -> std::io::Result<()> {
        let text = self.render()?;
        beichen_world::fswriter::write_atomic(path.to_path_buf(), text.into_bytes(), "ops");
        Ok(())
    }

    /// Insert an op entry. Returns `false` when `uuid` already has one
    /// (`PlayerList.op` / `OpCommand.opPlayers`, `OpCommand`).
    pub fn op(&mut self, uuid: Uuid, name: &str, level: u8) -> bool {
        if self.ops.iter().any(|e| {
            e.uuid
                .as_deref()
                .and_then(|s| Uuid::parse_str(s).ok())
                .is_some_and(|u| u == uuid)
        }) {
            return false;
        }
        self.ops.push(OpEntry {
            name: Some(name.to_string()),
            uuid: Some(uuid.to_string()),
            level,
            bypasses_player_limit: false,
        });
        true
    }

    /// Remove the op entry for this UUID. Returns `false` when nothing was
    /// removed (`PlayerList.deop` / `DeOpCommands.deopPlayers`,
    /// `DeOpCommands`). Like `level_of`, the identity is the UUID
    /// alone: `StoredUserList.remove` keys by `NameAndId.id()`
    /// (`StoredUserList`, `ServerOpList`).
    pub fn deop(&mut self, uuid: &Uuid, _name: &str) -> bool {
        let before = self.ops.len();
        self.ops.retain(|e| {
            !e.uuid
                .as_deref()
                .and_then(|s| Uuid::parse_str(s).ok())
                .is_some_and(|u| u == *uuid)
        });
        self.ops.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `[spawn] yaw`/`pitch` keys were removed: the spawn angles are `level.dat`'s `RespawnData`.
    /// `Config` does not deny unknown keys (`serde` ignores them), so a `server.toml` that still sets them
    /// loads, keeps its `x`/`y`/`z` fallback, and the angles come from `level.dat` as for any other config.
    #[test]
    fn legacy_spawn_angle_keys_are_ignored_not_rejected() {
        let text = "[spawn]\nx = 1.0\ny = 64.0\nz = 2.0\nyaw = 90.0\npitch = 10.0\n";
        let cfg: Config = toml::from_str(text).expect("legacy [spawn] yaw/pitch must still parse");
        assert_eq!((cfg.spawn.x, cfg.spawn.y, cfg.spawn.z), (1.0, 64.0, 2.0));
    }

    /// M4: every `ops.toml` write goes through the fs-writer, so writes land in the order they were made and never interleave on the
    /// shared `ops.toml.tmp`. Here an older render is queued from another path (a plugin's de-op) and then a newer `/op` save follows:
    /// the newer one must be on disk. A synchronous save would have written first, and the older queued render would have landed after
    /// it, reverting the op.
    #[test]
    fn the_last_ops_save_made_is_the_one_on_disk() {
        let dir = std::env::temp_dir().join(format!("beichen-ops-order-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ops.toml");
        let mut older = OpsFile { ops: Vec::new() };
        older.op(Uuid::from_u128(1), "Old", 4);
        let mut newer = OpsFile { ops: Vec::new() };
        newer.op(Uuid::from_u128(2), "New", 4);
        beichen_world::fswriter::write_atomic(path.clone(), older.render().unwrap().into_bytes(), "ops");
        newer.queue_save(&path).unwrap();
        beichen_world::fswriter::drain();
        let back = OpsFile::load(&path);
        assert_eq!(back.level_of(&Uuid::from_u128(2), "New"), 4, "the newer op is on disk");
        assert_eq!(back.level_of(&Uuid::from_u128(1), "Old"), 0, "the older queued render did not land after it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `ServerOpList.getKeyForUser` keys only by UUID (`ServerOpList`).
    /// A name is profile metadata, not a second case-insensitive identity key.
    #[test]
    fn op_lookup_uses_uuid_not_a_case_variant_name() {
        let uuid = Uuid::from_u128(7);
        let mut ops = OpsFile { ops: Vec::new() };
        ops.op(uuid, "Alice", 3);
        assert_eq!(ops.level_of(&uuid, "DifferentName"), 3);
        assert_eq!(ops.level_of(&Uuid::from_u128(8), "Alice"), 0);
        assert_eq!(ops.level_of(&Uuid::from_u128(8), "alice"), 0);
        assert!(
            !ops.deop(&Uuid::from_u128(8), "alice"),
            "a case-variant name must not de-op by name"
        );
        assert_eq!(ops.level_of(&uuid, "DifferentName"), 3);
        assert!(ops.deop(&uuid, "DifferentName"));
    }

    /// A fresh temp directory per test (kept on panic for inspection).
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "beichen-config-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `DedicatedServerProperties` clamps `entity-broadcast-range-percentage` to
    /// `Mth.clamp(value, 10, 1000)`. It scales every player's tracking range
    /// (`DedicatedServer.getScaledTrackingDistance`), so an unclamped 0 or a negative
    /// hides every entity past the tracker's base range.
    /// Fail-before: the raw value was stored (`0` stayed `0`).
    #[test]
    fn broadcast_range_percentage_is_clamped_like_vanilla() {
        let mut cfg = Config::default();
        for (raw, want) in [("0", 10), ("1", 10), ("9", 10), ("10", 10), ("300", 300), ("1000", 1000), ("5000", 1000), ("-50", 10)] {
            cfg.apply_server_property("entity-broadcast-range-percentage", raw).unwrap();
            assert_eq!(
                cfg.entity_broadcast_range_percentage, want,
                "entity-broadcast-range-percentage={raw}"
            );
        }
    }

    /// The new layout: BeichenMC-only keys in `server.toml`, the vanilla keys
    /// in `server.properties`, including the four new fields.
    #[test]
    fn load_reads_server_properties_beside_server_toml() {
        let dir = temp_dir("new-layout");
        std::fs::write(dir.join("server.toml"), "profile = \"vanilla\"\n").unwrap();
        std::fs::write(
            dir.join("server.properties"),
            "server-ip=127.0.0.1\nserver-port=0\nview-distance=12\nenable-rcon=true\n\
             rcon.port=1\nrcon.password=pw\nlevel-name=myworld\nlevel-seed=42\n\
             allow-nether=false\nspawn-protection=0\nentity-broadcast-range-percentage=300\n",
        )
        .unwrap();
        let cfg = Config::load(&dir.join("server.toml")).unwrap();
        assert_eq!(cfg.bind, "127.0.0.1");
        assert_eq!(cfg.port, 0);
        assert_eq!(cfg.view_distance, 12);
        assert!(cfg.rcon.enabled && cfg.rcon.port == 1 && cfg.rcon.password == "pw");
        assert_eq!(cfg.world_dir, PathBuf::from("myworld"));
        assert_eq!(cfg.level_seed, Some(42));
        assert!(!cfg.allow_nether);
        assert_eq!(cfg.spawn_protection, 0);
        assert_eq!(cfg.entity_broadcast_range_percentage, 300);
        assert_eq!(cfg.settings_file, None, "never read from a file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `server.toml` that still holds a moved key fails with each key's new
    /// name and says where the vanilla keys live. No migration command.
    #[test]
    fn load_rejects_moved_keys_with_their_new_names() {
        let dir = temp_dir("stale-key");
        std::fs::write(
            dir.join("server.toml"),
            "port = 25565\nwhite_list = true\n[rcon]\nenabled = true\nbind = \"127.0.0.1\"\n",
        )
        .unwrap();
        let err = Config::load(&dir.join("server.toml")).unwrap_err();
        let msg = format!("{err:#}");
        for want in [
            "port -> server-port",
            "white_list -> white-list",
            "enabled -> enable-rcon",
            "no longer read from server.toml",
            "server.properties sits beside server.toml",
        ] {
            assert!(msg.contains(want), "error missing {want:?}:\n{msg}");
        }
        assert!(
            !dir.join("server.properties").exists(),
            "a stale server.toml must not write server.properties"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An old `server.toml` with `[chat]` and `[vanish]` tables still boots: the
    /// tables are ignored, and the boot warns once per table, naming the file
    /// the setting moved to. Nothing else in the file changes.
    #[test]
    fn old_plugin_sections_boot_and_warn_with_their_new_file() {
        let dir = temp_dir("moved-sections");
        std::fs::write(
            dir.join("server.toml"),
            "profile = \"vanilla\"\n[chat]\nenabled = true\nteam_prefix = \"@\"\n\
             [vanish]\nfake_quit = \"&e%p% left the game\"\n",
        )
        .unwrap();
        let cfg = Config::load(&dir.join("server.toml")).expect("an old config must boot");
        assert_eq!(cfg.profile, "vanilla");
        assert_eq!(
            cfg.unknown_key_warnings(),
            [
                "server.toml: [chat] moved to plugins/chat/config.yml; the table is ignored here",
                "server.toml: [vanish] moved to plugins/vanish/config.yml; the table is ignored here",
            ],
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A key or table this build does not know is ignored with a warning; the
    /// boot does not fail.
    #[test]
    fn unknown_section_warns_and_boots() {
        let dir = temp_dir("unknown-section");
        std::fs::write(
            dir.join("server.toml"),
            "motd_typo = 1\n[nonsense]\nx = 1\n[rcon]\nbind = \"127.0.0.1\"\n",
        )
        .unwrap();
        let cfg = Config::load(&dir.join("server.toml")).expect("an unknown section must not fail the boot");
        assert_eq!(cfg.rcon.bind, "127.0.0.1", "the known sections still load");
        assert_eq!(
            cfg.unknown_key_warnings(),
            [
                "server.toml: unknown key or section `motd_typo` is ignored",
                "server.toml: unknown key or section `nonsense` is ignored",
            ],
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Missing `server.properties`: `Config::default()` overlaid with the
    /// profile seed, mapped keys first, then the reference's other keys.
    #[test]
    fn load_writes_server_properties_when_missing() {
        let dir = temp_dir("missing-props");
        std::fs::create_dir_all(dir.join("profiles")).unwrap();
        std::fs::write(
            dir.join("profiles/test.yml"),
            "base: purpur\nserver-properties:\n  view-distance: \"6\"\n  allow-nether: \"false\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("server.toml"),
            format!(
                "profile = \"test\"\nprofiles_dir = {:?}\n",
                dir.join("profiles")
            ),
        )
        .unwrap();
        let cfg = Config::load(&dir.join("server.toml")).unwrap();
        let props = dir.join("server.properties");
        assert!(props.is_file(), "server.properties was not written");
        let pairs = parse_properties(&std::fs::read_to_string(&props).unwrap());
        assert!(
            pairs.len() >= 76,
            "generated server.properties has {} keys, expected >= 76",
            pairs.len()
        );
        let text = std::fs::read_to_string(&props).unwrap();
        assert!(
            text.contains(
                "# Present for vanilla compatibility; BeichenMC does not read the keys below yet."
            ),
            "missing the unmapped-keys comment"
        );
        let get = |k: &str| {
            pairs
                .iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("view-distance"), Some("6"), "seed overlay");
        assert_eq!(get("allow-nether"), Some("false"), "seed overlay");
        assert_eq!(get("server-port"), Some("25565"), "Config::default()");
        assert_eq!(
            get("management-server-secret"),
            Some(""),
            "reference secret must not ship"
        );
        assert_eq!(cfg.view_distance, 6);
        assert!(!cfg.allow_nether);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The vanilla/Paper layout: a root with only `server.properties` (no
    /// `server.toml`). `DedicatedServerSettings` reads that one file
    /// (`DedicatedServerSettings`),
    /// so the port and every other mapped key must apply.
    #[test]
    fn load_without_server_toml_applies_server_properties() {
        let dir = temp_dir("props-only");
        std::fs::write(
            dir.join("server.properties"),
            "server-ip=127.0.0.1\nserver-port=25820\nmotd=props only\nview-distance=9\n\
             max-players=33\ndifficulty=hard\nenable-rcon=true\nrcon.port=25821\n\
             rcon.password=pw\nlevel-name=myworld\nlevel-seed=7\nallow-nether=false\n",
        )
        .unwrap();
        let cfg = Config::load(&dir.join("server.toml")).expect("a properties-only root must load");
        assert_eq!(cfg.bind, "127.0.0.1");
        assert_eq!(cfg.port, 25820, "server-port must apply without server.toml");
        assert_eq!(cfg.motd, "props only");
        assert_eq!(cfg.view_distance, 9);
        assert_eq!(cfg.max_players, 33);
        assert_eq!(cfg.difficulty, "hard");
        assert!(cfg.rcon.enabled && cfg.rcon.port == 25821 && cfg.rcon.password == "pw");
        assert_eq!(cfg.world_dir, PathBuf::from("myworld"));
        assert_eq!(cfg.level_seed, Some(7));
        assert!(!cfg.allow_nether);
        // Everything `server.properties` does not carry keeps `Config::default`.
        assert_eq!(cfg.profile, "vanilla");
        assert_eq!(cfg.simulation_distance, Config::default().simulation_distance);
        assert!(!cfg.white_list);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The properties-only layout with no `server.properties` either: defaults
    /// plus a written file, the way vanilla writes one on first start
    /// (`DedicatedServerSettings.update` → `store`,
    /// `DedicatedServerSettings`).
    #[test]
    fn load_without_server_toml_writes_properties_when_missing() {
        let dir = temp_dir("props-only-absent");
        let cfg = Config::load(&dir.join("server.toml")).expect("an empty root must load");
        assert_eq!(cfg.port, 25565);
        let props = dir.join("server.properties");
        assert!(props.is_file(), "server.properties was not written");
        let pairs = parse_properties(&std::fs::read_to_string(&props).unwrap());
        assert_eq!(
            pairs.iter().find(|(k, _)| k == "server-port").map(|(_, v)| v.as_str()),
            Some("25565")
        );
        assert!(pairs.len() >= 76, "generated file has {} keys", pairs.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `server.toml` that exists but does not parse is still fatal — the
    /// absent-file case is the only one that silently becomes defaults.
    #[test]
    fn load_with_broken_server_toml_fails() {
        let dir = temp_dir("broken-toml");
        std::fs::write(dir.join("server.toml"), "this is not toml =\n").unwrap();
        let err = Config::load(&dir.join("server.toml")).unwrap_err();
        assert!(format!("{err:#}").contains("server.toml"), "{err:#}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `set_property` replaces in place and appends new keys.
    #[test]
    fn set_property_updates_and_appends() {
        let text = "# comment\nserver-port=25565\nmotd=hi\n";
        let (out, prev) = set_property(text, "server-port", "1234");
        assert_eq!(prev.as_deref(), Some("25565"));
        assert!(
            out.contains("# comment\nserver-port=1234\nmotd=hi\n"),
            "{out}"
        );
        let (out, prev) = set_property(text, "white-list", "true");
        assert_eq!(prev, None);
        assert!(out.ends_with("white-list=true\n"), "{out}");
    }

    /// `trusted_proxies` parses beside the secret file. An empty list is refused
    /// rather than read as "any source".
    #[test]
    fn velocity_trusted_proxies_parse_and_empty_is_refused() {
        let dir = std::env::temp_dir().join(format!("beichen-net-trusted-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let secret = dir.join("forwarding.secret");
        std::fs::write(&secret, b"0123456789abcdef-s3cret\n").unwrap();
        let parse = |extra: &str| {
            let text = format!(
                "forwarding = {{ velocity_secret_file = '{}'{extra} }}\n",
                secret.display()
            );
            toml::from_str::<Config>(&text)
        };
        let cfg = parse(", trusted_proxies = ['127.0.0.1', '::1']").expect("parses");
        match &cfg.forwarding {
            Forwarding::Velocity { secret, trusted_proxies: Some(list), .. } => {
                assert_eq!(secret, b"0123456789abcdef-s3cret", "trailing newline must be trimmed");
                assert_eq!(list.len(), 2);
            }
            other => panic!("expected a velocity allowlist, got {other:?}"),
        }
        assert!(parse(", trusted_proxies = []").is_err(), "an empty allowlist must not mean every source");
        let open = parse("").expect("no allowlist parses");
        assert!(matches!(open.forwarding, Forwarding::Velocity { trusted_proxies: None, .. }));
        // Empty, too-short, and placeholder secrets must all be rejected.
        for bad in [&b""[..], b"short", b"__SET_ON_DEPLOY__placeholder"] {
            std::fs::write(&secret, bad).unwrap();
            assert!(parse("").is_err(), "weak/placeholder secret {bad:?} must be rejected");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The boot warning fires for a public bind with no proxy forwarding, and
    /// stays quiet for loopback or configured forwarding. The default bind is loopback.
    #[test]
    fn exposure_warning_only_for_an_unproxied_public_bind() {
        let mut cfg = Config::default();
        assert!(cfg.exposure_warning().is_none(), "the default bind is loopback");
        cfg.bind = "0.0.0.0".into();
        assert!(cfg.exposure_warning().is_some());
        cfg.bind = "::".into();
        assert!(cfg.exposure_warning().is_some());
        cfg.bind = "::1".into();
        assert!(cfg.exposure_warning().is_none());
        cfg.bind = "0.0.0.0".into();
        cfg.forwarding = Forwarding::Velocity {
            secret: b"s".to_vec(),
            secret_file: PathBuf::from("forwarding.secret"),
            trusted_proxies: None,
        };
        assert!(cfg.exposure_warning().is_none(), "forwarding is configured");
        assert!(
            cfg.proxy_allowlist_warning().is_some(),
            "public bind with Velocity but no trusted_proxies warns"
        );
        cfg.forwarding = Forwarding::Velocity {
            secret: b"s".to_vec(),
            secret_file: PathBuf::from("forwarding.secret"),
            trusted_proxies: Some(vec!["10.0.0.1".parse().unwrap()]),
        };
        assert!(
            cfg.proxy_allowlist_warning().is_none(),
            "trusted_proxies allowlist silences the warning"
        );
    }

    #[test]
    fn properties_unescapes_unicode_and_newlines_for_motd() {
        let raw = r"motd=\u00a7f\u269b \u00a76\u00a7lBeichenMC \u00a74\u00a7lArena\u00a7r\n\u00a7b24h";
        let pairs = parse_properties(raw);
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, "motd");
        assert_eq!(pairs[0].1, "§f⚛ §6§lBeichenMC §4§lArena§r\n§b24h");
        assert!(!pairs[0].1.contains("\\u00a7"));
    }

    #[test]
    fn base64_encodes_png_header_for_favicon() {
        let b64 = encode_base64(b"\x89PNG\r\n\x1a\n");
        assert_eq!(b64, "iVBORw0KGgo=");
    }

    #[test]
    fn ops_file_reads_bypasses_player_limit_and_defaults_false() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-ops-bypass-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ops.toml");
        let bypass_uuid = uuid::Uuid::from_u128(1);
        let normal_uuid = uuid::Uuid::from_u128(2);
        std::fs::write(
            &path,
            format!(
                r#"
[[ops]]
uuid = "{bypass_uuid}"
name = "Boss"
level = 4
bypasses_player_limit = true

[[ops]]
uuid = "{normal_uuid}"
name = "Mod"
level = 2
"#
            ),
        )
        .unwrap();
        let ops = OpsFile::load(&path);
        assert!(ops.bypasses_player_limit(&bypass_uuid));
        assert!(!ops.bypasses_player_limit(&normal_uuid));
        assert!(!ops.bypasses_player_limit(&uuid::Uuid::from_u128(3)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hardcore_config_forces_hard_difficulty_id() {
        let mut cfg = Config::default();
        cfg.difficulty = "peaceful".into();
        assert_eq!(cfg.difficulty_id(), 0);
        cfg.hardcore = true;
        assert_eq!(cfg.difficulty_id(), 3, "hardcore forces Hard (3)");
    }

    #[test]
    fn fresh_standalone_load_generates_online_mode_true_and_public_bind() {
        let dir = temp_dir("fresh-standalone");
        let cfg = Config::load(&dir.join("server.toml")).expect("fresh standalone load");
        assert!(cfg.online_mode, "fresh standalone server defaults to online-mode=true");
        assert_eq!(cfg.bind, "0.0.0.0", "empty server-ip resolves to 0.0.0.0");
        assert!(
            cfg.exposure_warning().is_none(),
            "online-mode=true on public bind must not emit unauthenticated exposure warning"
        );
        let pairs = parse_properties(&std::fs::read_to_string(dir.join("server.properties")).unwrap());
        let get = |k: &str| pairs.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
        assert_eq!(get("online-mode"), Some("true"));
        assert_eq!(get("prevent-proxy-connections"), Some("false"));
        assert_eq!(get("server-ip"), Some(""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fresh_velocity_load_generates_online_mode_false_and_loopback_bind() {
        let dir = temp_dir("fresh-velocity");
        let secret = dir.join("forwarding.secret");
        std::fs::write(&secret, b"0123456789abcdef-secret").unwrap();
        std::fs::write(
            dir.join("server.toml"),
            format!(
                "forwarding = {{ velocity_secret_file = {:?} }}\n",
                secret.to_string_lossy()
            ),
        )
        .unwrap();
        let cfg = Config::load(&dir.join("server.toml")).expect("fresh velocity load");
        assert!(!cfg.online_mode, "Velocity backend defaults to online-mode=false");
        assert_eq!(cfg.bind, "127.0.0.1", "Velocity backend defaults to loopback bind");
        let pairs = parse_properties(&std::fs::read_to_string(dir.join("server.properties")).unwrap());
        let get = |k: &str| pairs.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
        assert_eq!(get("online-mode"), Some("false"));
        assert_eq!(get("server-ip"), Some("127.0.0.1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn online_mode_combined_with_velocity_forwarding_fails_closed() {
        let dir = temp_dir("online-plus-velocity");
        let secret = dir.join("forwarding.secret");
        std::fs::write(&secret, b"0123456789abcdef-secret").unwrap();
        std::fs::write(
            dir.join("server.toml"),
            format!(
                "forwarding = {{ velocity_secret_file = {:?} }}\n",
                secret.to_string_lossy()
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join("server.properties"),
            "server-ip=127.0.0.1\nonline-mode=true\n",
        )
        .unwrap();
        let err = Config::load(&dir.join("server.toml")).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("online-mode=true"), "{msg}");
        assert!(msg.contains("forwarding"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn online_mode_in_server_toml_fails_with_moved_key_error() {
        let dir = temp_dir("online-in-toml");
        std::fs::write(
            dir.join("server.toml"),
            "online_mode = true\nprevent_proxy_connections = true\n",
        )
        .unwrap();
        let err = Config::load(&dir.join("server.toml")).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("online_mode -> online-mode"), "{msg}");
        assert!(
            msg.contains("prevent_proxy_connections -> prevent-proxy-connections"),
            "{msg}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exposure_warning_silent_when_online_mode_enabled() {
        let mut cfg = Config::default();
        cfg.bind = "0.0.0.0".into();
        cfg.online_mode = false;
        assert!(cfg.exposure_warning().is_some());
        cfg.online_mode = true;
        assert!(
            cfg.exposure_warning().is_none(),
            "online-mode=true authenticates clients on public bind"
        );
    }

    #[test]
    fn server_properties_reads_online_mode_and_prevent_proxy_connections() {
        let dir = temp_dir("props-online-flags");
        std::fs::write(
            dir.join("server.properties"),
            "server-ip=0.0.0.0\nonline-mode=true\nprevent-proxy-connections=true\n",
        )
        .unwrap();
        let cfg = Config::load(&dir.join("server.toml")).unwrap();
        assert!(cfg.online_mode);
        assert!(cfg.prevent_proxy_connections);
        assert_eq!(cfg.bind, "0.0.0.0");
        assert!(cfg.exposure_warning().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn max_tick_time_negative_one_disables_watchdog() {
        let dir = temp_dir("props-max-tick-time-neg1");
        std::fs::write(dir.join("server.properties"), "max-tick-time=-1\n").unwrap();
        let cfg = Config::load(&dir.join("server.toml")).unwrap();
        assert_eq!(cfg.max_tick_time_ms, 0);

        std::fs::write(dir.join("server.properties"), "max-tick-time=0\n").unwrap();
        let cfg0 = Config::load(&dir.join("server.toml")).unwrap();
        assert_eq!(cfg0.max_tick_time_ms, 0);

        std::fs::write(dir.join("server.properties"), "max-tick-time=15000\n").unwrap();
        let cfg_pos = Config::load(&dir.join("server.toml")).unwrap();
        assert_eq!(cfg_pos.max_tick_time_ms, 15_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn level_type_flat_and_generator_settings_parse() {
        let dir = temp_dir("props-level-type-flat");
        std::fs::write(
            dir.join("server.properties"),
            "level-type=minecraft\\:flat\ngenerator-settings={\"biome\":\"minecraft:desert\"}\n",
        )
        .unwrap();
        let cfg = Config::load(&dir.join("server.toml")).unwrap();
        assert_eq!(cfg.level_type, "minecraft:flat");
        assert!(cfg.is_flat_world());
        assert_eq!(cfg.generator_settings, "{\"biome\":\"minecraft:desert\"}");

        let mut cfg_plain = Config::default();
        assert!(!cfg_plain.is_flat_world());
        assert!(!cfg_plain.is_turbo_world());
        cfg_plain.apply_server_property("level-type", "FLAT").unwrap();
        assert!(cfg_plain.is_flat_world());
        assert!(!cfg_plain.is_turbo_world());

        cfg_plain.apply_server_property("level-type", "beichen:turbo").unwrap();
        assert!(cfg_plain.is_turbo_world());
        assert!(!cfg_plain.is_flat_world());
        cfg_plain.apply_server_property("level-type", "beichen:vanilla_turbo").unwrap();
        assert!(cfg_plain.is_turbo_world());
        cfg_plain.apply_server_property("worldgen-salt", "uhc-season-4").unwrap();
        assert_eq!(cfg_plain.worldgen_salt, "uhc-season-4");
        assert_eq!(cfg_plain.server_property_value("worldgen-salt").as_deref(), Some("uhc-season-4"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bedrock_config_aim_assist_and_emote_offhand_defaults_and_overrides() {
        let def = BedrockConfig::default();
        assert!(!def.disable_aim_assist);
        assert!(def.emote_offhand_swap);

        // Legacy [bedrock] table omitting the new fields remains backwards-compatible.
        let legacy: Config = toml::from_str("[bedrock]\nenabled = true\n").unwrap();
        assert!(legacy.bedrock.enabled);
        assert!(!legacy.bedrock.disable_aim_assist);
        assert!(legacy.bedrock.emote_offhand_swap);

        let explicit: Config = toml::from_str(
            "[bedrock]\nenabled = true\ndisable_aim_assist = true\nemote_offhand_swap = false\n",
        )
        .unwrap();
        assert!(explicit.bedrock.disable_aim_assist);
        assert!(!explicit.bedrock.emote_offhand_swap);
    }

    #[test]
    fn anticheat_global_forms_stay_backward_compatible() {
        // Absent section: defaults (enabled, shadow, no per-check pins).
        let cfg: Config = toml::from_str("").unwrap();
        cfg.anticheat.validate().unwrap();
        assert!(cfg.anticheat.enabled);
        assert_eq!(cfg.anticheat.mode, "shadow");
        assert!(cfg.anticheat.checks.is_empty());

        // Pre-per-check files with only the global keys.
        for text in [
            "[anticheat]\nenabled = false\n",
            "[anticheat]\nmode = \"off\"\n",
            "[anticheat]\nmode = \"alert\"\n",
            "[anticheat]\nmode = \"on\"\n", // existing alias spelling
            "[anticheat]\nenabled = true\nmode = \"MitiGate\"\n",
        ] {
            let cfg: Config = toml::from_str(text).unwrap();
            cfg.validate().unwrap_or_else(|e| panic!("{text:?} must validate: {e:#}"));
        }
    }

    #[test]
    fn anticheat_per_check_forms_parse() {
        let text = "\
[anticheat]\nmode = \"shadow\"\n\
[anticheat.checks]\nfly = \"shadow\"\nspeed = \"alert\"\n\
[anticheat.checks.reach]\nmode = \"mitigate\"\nweight = 2\nalert_vl = 3.0\n\
[anticheat.checks.timer]\nenabled = false\n";
        let cfg: Config = toml::from_str(text).unwrap();
        cfg.anticheat.validate().unwrap();
        assert_eq!(cfg.anticheat.checks["fly"], AnticheatCheckEntry::Mode("shadow".into()));
        assert_eq!(cfg.anticheat.checks["speed"], AnticheatCheckEntry::Mode("alert".into()));
        let AnticheatCheckEntry::Settings(reach) = &cfg.anticheat.checks["reach"] else {
            panic!("reach must parse as a settings table");
        };
        assert_eq!(reach.mode.as_deref(), Some("mitigate"));
        assert_eq!(reach.weight, Some(2.0)); // integer TOML number accepted as f64
        assert_eq!(reach.alert_vl, Some(3.0));
        let AnticheatCheckEntry::Settings(timer) = &cfg.anticheat.checks["timer"] else {
            panic!("timer must parse as a settings table");
        };
        assert_eq!(timer.enabled, Some(false));
        assert!(timer.mode.is_none());
    }

    #[test]
    fn anticheat_to_engine_config_applies_per_check_modes() {
        use beichen_anticheat::config::Mode;
        let text = "\
[anticheat]\nmode = \"shadow\"\n\
[anticheat.checks]\nfly = \"alert\"\n\
[anticheat.checks.reach]\nmode = \"mitigate\"\nweight = 2\nalert_vl = 3.0\n\
[anticheat.checks.timer]\nenabled = false\n";
        let cfg: Config = toml::from_str(text).unwrap();
        let ac = cfg.anticheat.to_engine_config().unwrap();
        assert_eq!(ac.effective_mode(beichen_anticheat::CheckKind::Fly), Mode::Alert);
        assert_eq!(ac.effective_mode(beichen_anticheat::CheckKind::Reach), Mode::Mitigate);
        assert_eq!(ac.effective_mode(beichen_anticheat::CheckKind::Timer), Mode::Off);
        assert_eq!(ac.effective_mode(beichen_anticheat::CheckKind::Phase), Mode::Shadow);
        let reach = ac.settings(beichen_anticheat::CheckKind::Reach);
        assert_eq!(reach.weight, 2.0);
        assert_eq!(reach.alert_vl, 3.0);

        // Global disabled wins over every per-check pin.
        let mut disabled = cfg.anticheat.clone();
        disabled.enabled = false;
        let ac = disabled.to_engine_config().unwrap();
        assert_eq!(ac.effective_mode(beichen_anticheat::CheckKind::Reach), Mode::Off);
    }

    #[test]
    fn anticheat_validate_rejects_bad_modes_names_and_numbers() {
        let bad_validate = |text: &str| -> String {
            let cfg: Config = toml::from_str(text).unwrap();
            format!("{:#}", cfg.anticheat.validate().unwrap_err())
        };
        let err = bad_validate("[anticheat]\nmode = \"banana\"\n");
        assert!(err.contains("[anticheat].mode"), "{err}");

        let err = bad_validate("[anticheat.checks]\nflyy = \"shadow\"\n");
        assert!(err.contains("flyy"), "{err}");

        let err = bad_validate("[anticheat.checks]\nfly = \"bogus\"\n");
        assert!(err.contains("checks.fly"), "{err}");

        let err = bad_validate("[anticheat.checks]\nFly = \"alert\"\nfly = \"shadow\"\n");
        assert!(err.contains("duplicate"), "{err}");

        for text in [
            "[anticheat.checks.reach]\nweight = 0.0\n",
            "[anticheat.checks.reach]\nweight = -1.0\n",
            "[anticheat.checks.reach]\nweight = nan\n",
            "[anticheat.checks.reach]\ndecay_per_sec = -0.5\n",
            "[anticheat.checks.reach]\nalert_vl = 8.0\nmitigate_vl = 3.0\n",
            "[anticheat.checks.reach]\nmitigate_vl = inf\n",
        ] {
            let cfg: Config = toml::from_str(text).unwrap();
            assert!(cfg.anticheat.validate().is_err(), "{text:?} must be rejected");
        }
    }

    #[test]
    fn anticheat_unknown_per_check_key_is_a_parse_error() {
        // A typo'd settings key must fail loudly, not be ignored.
        let text = "[anticheat.checks.fly]\nmode = \"shadow\"\nalert_vll = 3.0\n";
        let err = toml::from_str::<Config>(text).unwrap_err();
        assert!(format!("{err}").contains("alert_vll"), "{err}");
    }

    #[test]
    fn anticheat_validate_accepts_every_check_name() {
        for check in beichen_anticheat::CheckKind::ALL {
            let mut ac = AnticheatServerConfig::default();
            ac.checks.insert(check.name().into(), AnticheatCheckEntry::Mode("alert".into()));
            ac.validate().unwrap_or_else(|e| panic!("{} must validate: {e:#}", check.name()));
        }
    }

    #[test]
    fn load_rejects_invalid_anticheat_mode() {
        let dir = temp_dir("bad-anticheat-mode");
        std::fs::write(dir.join("server.toml"), "[anticheat]\nmode = \"banana\"\n").unwrap();
        let err = Config::load(&dir.join("server.toml")).unwrap_err();
        assert!(format!("{err:#}").contains("[anticheat].mode"), "{err:#}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_accepts_per_check_anticheat_rollout() {
        let dir = temp_dir("anticheat-rollout");
        std::fs::write(
            dir.join("server.toml"),
            "[anticheat]\nmode = \"shadow\"\n[anticheat.checks]\nfly = \"alert\"\n",
        )
        .unwrap();
        let cfg = Config::load(&dir.join("server.toml")).unwrap();
        assert_eq!(cfg.anticheat.checks["fly"], AnticheatCheckEntry::Mode("alert".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
