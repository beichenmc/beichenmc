//! Configuration for `beichen-geyser` (standalone TOML or embedded `[geyser]` in `beichenmc-proxy`).

use std::net::SocketAddr;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Bedrock wire transport mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportMode {
    /// Classic RakNet v11 UDP transport.
    RakNet,
    /// Mojang NetherNet WebRTC over UDP with built-in HTTP/WS signaling.
    NetherNet,
    /// Listen on BOTH RakNet (UDP) and NetherNet builtin signaling (TCP + UDP) on the same port.
    #[default]
    Both,
}

/// Bedrock authentication / identity bridging mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BedrockAuthType {
    /// Floodgate-compatible XUID-derived UUID (`00000000-0000-0000-0009-<xuid_hex>`) + prefix.
    #[default]
    Floodgate,
    /// Offline-mode UUID derived from prefixed Bedrock gamertag.
    Offline,
    /// Online mode (requires Xbox Live JWT validation).
    Online,
}

/// Bedrock game-batch compression algorithm negotiated in `NetworkSettings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CompressionAlgo {
    #[default]
    Zlib,
    Snappy,
    None,
}

impl CompressionAlgo {
    pub fn wire_id(self) -> u16 {
        match self {
            Self::Zlib => 0,
            Self::Snappy => 1,
            Self::None => 0xFFFF,
        }
    }

    pub fn batch_header_byte(self) -> u8 {
        match self {
            Self::Zlib => 0x00,
            Self::Snappy => 0x01,
            Self::None => 0xFF,
        }
    }

    pub fn from_batch_header(b: u8) -> Option<Self> {
        match b {
            0x00 => Some(Self::Zlib),
            0x01 => Some(Self::Snappy),
            0xFF => Some(Self::None),
            _ => None,
        }
    }
}

/// Velocity/Bungee forwarding mode when `beichen-geyser` connects to a Java backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JavaForwardingMode {
    #[default]
    None,
    Legacy,
    Modern,
}

/// NetherNet signaling configuration (matches Geyser 2.12+ `signaling:` block).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct SignalingConfig {
    /// Signaling mode (`"builtin"` runs the built-in HTTP/WS signaling listener).
    pub mode: String,
    /// Public IPv4/IPv6 addresses advertised in SDP ICE host candidates.
    pub advertise_addresses: Vec<String>,
    /// Optional separate TCP bind address for builtin signaling; defaults to `geyser.bind`.
    pub http_bind: Option<String>,
}

impl Default for SignalingConfig {
    fn default() -> Self {
        Self {
            mode: "builtin".to_string(),
            advertise_addresses: Vec::new(),
            http_bind: None,
        }
    }
}

/// Top-level `beichen-geyser` configuration.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct GeyserConfig {
    /// Enable the embedded Geyser listener inside `beichenmc-proxy`.
    pub enabled: bool,
    /// Bedrock UDP (and TCP when NetherNet builtin signaling is active) bind address.
    pub bind: String,
    /// Transport protocol (`raknet`, `nethernet`, or `both`).
    pub transport: TransportMode,
    /// NetherNet signaling settings.
    pub signaling: SignalingConfig,
    /// Upstream Java 26.3 server address (`host:port`). When embedded in `beichenmc-proxy`
    /// and left empty, connects to the proxy's own local listener or default backend.
    pub java_backend: String,
    /// Forwarding mode to the Java backend (`none`, `legacy`, `modern`).
    pub forwarding_mode: JavaForwardingMode,
    /// Velocity modern forwarding secret (when `forwarding_mode = "modern"`).
    pub forwarding_secret: Option<String>,
    /// Bedrock identity translation mode (`floodgate`, `offline`, `online`).
    pub auth_type: BedrockAuthType,
    /// Prefix prepended to Bedrock gamertags on Java (e.g. `"B_"` or `"."`).
    pub username_prefix: String,
    /// Replacement character for spaces in Bedrock gamertags.
    pub replace_spaces: String,
    /// First MOTD line shown in Bedrock server list.
    pub motd_line1: String,
    /// Second MOTD line (sub-MOTD / level name) shown in Bedrock server list.
    pub motd_line2: String,
    /// Max player count advertised in RakNet/NetherNet pong.
    pub max_players: u32,
    /// Primary Bedrock protocol version advertised (944 = Bedrock 26.10; 898 = 1.21.130).
    pub protocol_version: i32,
    /// Human-readable Bedrock version string advertised in MOTD.
    pub game_version: String,
    /// Batch compression algorithm (`zlib`, `snappy`, `none`).
    pub compression: CompressionAlgo,
    /// Minimum uncompressed batch byte length before compression kicks in.
    pub compression_threshold: u16,
    /// Default Bedrock chunk render radius sent to Java & client.
    pub view_distance: i32,
    /// Optional fixed RakNet server GUID (randomized when `None`).
    pub server_guid: Option<u64>,
    /// Show player coordinates in HUD (`showcoordinates` gamerule).
    pub show_coordinates: bool,
    /// Test-only override for the Bedrock P-384 SPKI root key (skipped by serde so production configs
    /// always anchor exclusively to `MOJANG_BEDROCK_ROOT_KEY_B64`).
    #[serde(skip)]
    pub test_root_key_b64: Option<String>,
}

impl Default for GeyserConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: "0.0.0.0:19132".to_string(),
            transport: TransportMode::Both,
            signaling: SignalingConfig::default(),
            java_backend: "127.0.0.1:25565".to_string(),
            forwarding_mode: JavaForwardingMode::None,
            forwarding_secret: None,
            auth_type: BedrockAuthType::Floodgate,
            username_prefix: "B_".to_string(),
            replace_spaces: "_".to_string(),
            motd_line1: "§c§l北辰 §f§lBeichenMC".to_string(),
            motd_line2: "Bedrock Edition".to_string(),
            max_players: 100,
            protocol_version: 2225,
            game_version: "1.26.66".to_string(),
            compression: CompressionAlgo::Zlib,
            compression_threshold: 256,
            view_distance: 8,
            server_guid: None,
            show_coordinates: true,
            test_root_key_b64: None,
        }
    }
}

impl GeyserConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read geyser config {}", path.display()))?;
        toml::from_str(&raw)
            .with_context(|| format!("failed to parse geyser config {}", path.display()))
    }

    pub fn bind_addr(&self) -> Result<SocketAddr> {
        self.bind
            .parse()
            .with_context(|| format!("invalid geyser bind address {:?}", self.bind))
    }

    pub fn signaling_bind_addr(&self) -> Result<SocketAddr> {
        let s = self.signaling.http_bind.as_deref().unwrap_or(&self.bind);
        s.parse()
            .with_context(|| format!("invalid geyser signaling bind address {:?}", s))
    }

    /// Check whether a client's Bedrock protocol version is within our supported window
    /// (`800..=1000` including `944`, and `2000..=3000` including BDS `1.26.66.1` protocol `2225`).
    pub fn is_protocol_supported(&self, proto: i32) -> bool {
        crate::proto::codec::BedrockProtocolVersion::from_wire(proto).is_some()
            || proto == self.protocol_version
    }
}
