//! Tokio networking: TCP accept loop, per-connection tasks driving the
//! handshake → status/login → configuration state machines, and the bridge to
//! the tick thread.
//!
//! Runtime model (ARCHITECTURE.md §Runtime model): connection tasks decode
//! frames and push `(ConnId, packet)` into the tick thread's inbound channel —
//! unbounded, but each connection's queued play packets are charged to an
//! [`InGate`] and capped; the tick thread pushes fully-framed `Bytes` into
//! each connection's outbound channel, whose backlog is capped at
//! [`MAX_OUT_BACKLOG_BYTES`].
//!
//! Vanilla citations:
//! - login flow — `ServerLoginPacketListenerImpl`
//! - config flow — `ServerConfigurationPacketListenerImpl`
//!   + `config/SynchronizeRegistriesTask` (known-packs negotiation)
//! - keepalive — `ServerCommonPacketListenerImpl`
//!   (`keepConnectionAlive`: send every 15 s, disconnect on pending keepalive
//!   after another 15 s — a 30 s effective timeout).
//! - Velocity modern forwarding — `deploy/proxy/README.md` §5.

pub mod access;
pub mod bedrock;
pub mod bedrock_listener;
pub mod config;
mod online;
pub mod rcon;
pub mod tcp_info;
pub mod velocity;

pub use bedrock::{
    BedrockAuthInputEvent, BedrockBlockAction, BedrockBlockActionKind, BedrockContainerCloseSpec,
    BedrockContainerId, BedrockContainerOpenSpec, BedrockEmoteEvent, BedrockEnchantOptionData,
    BedrockHotbarDropEvent, BedrockInputFlags, BedrockItemUseAction, BedrockLecternUpdateEvent,
    BedrockOutboundEvent, BedrockSessionMeta, BedrockSignUpdateEvent, BedrockStackAction,
    BedrockStackRequest, BedrockStackResponse, BedrockStackResponseContainer,
    BedrockStackResponseSlot, BedrockStackResponseStatus, BedrockStackSlotInfo, ClientProtocol,
};
pub use beichen_online_auth::{Cfb8HalfState, install_default_crypto_provider};
pub use tcp_info::{
    CLIENT_META_CHANNEL, EdgeClientMeta, EdgeTcpTelemetry, TCP_INFO_CHANNEL,
    decode_and_verify_client_meta, decode_and_verify_tcp_info, encode_client_meta_payload,
    encode_tcp_info_payload,
};

use std::collections::VecDeque;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::collections::BTreeSet;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::path::{Path, PathBuf};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use bytes::{Bytes, BytesMut};
use crossbeam_channel::Sender as CrossSender;
use mc_protocol::codec::{self, FrameDecoder};
use mc_protocol::item::ProfileProperty;
use mc_protocol::packets::{configuration as cfgpkt, handshake, login, status as stpkt};
use mc_protocol::text::Text;
use mc_protocol::{Decode, Encode, VarInt};
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::config::{Config, Forwarding, OpsFile};

/// Connection id — monotonically increasing, never reused.
pub type ConnId = u64;

/// Silence allowed before a connection is dropped: Netty's `ReadTimeoutHandler(30)` stays in the pipeline for
/// the whole connection, play included (`ServerConnectionListener`, `Connection`).
const PRE_PLAY_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Total wall-clock deadline to complete the initial handshake frame. Bounds
/// slowloris peers that trickle 1 byte every 25 s to keep resetting the
/// progress-based read timeout.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Total wall-clock deadline for the entire status/ping exchange.
const STATUS_TIMEOUT: Duration = Duration::from_secs(15);
/// Wire frame-length cap during unauthenticated Handshake and Status phases.
/// Neither phase legitimately carries multi-megabyte payloads; capping at 64 KiB
/// rejects oversized frames from their 1–3 byte length prefix before buffering.
const MAX_PRE_PLAY_FRAME_LENGTH: usize = 64 * 1024;
/// No socket-write progress allowed before a connection is closed. This is
/// deliberately not a total frame deadline: vanilla has no write-timeout
/// handler (`Connection`), and a slow client that keeps draining
/// its socket must be allowed to finish a large coalesced frame.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// Most framed bytes one connection may have queued for its socket. Vanilla queues without a bound. Chunk batches are
/// paced by `PlayerChunkSender` (up to ten unacknowledged batches, `PlayerChunkSender`, `chunk_stream.rs`), so a
/// reading client stays far below this; a client that stops reading and lets it grow is disconnected.
const MAX_OUT_BACKLOG_BYTES: usize = 32 * 1024 * 1024;
/// Serverbound play packets a connection may average per second before it is kicked. Vanilla's `rate-limit` is off by
/// default (`DedicatedServerProperties`); this one is always on, with the same average
/// (`RateKickingConnection`, `Connection.tickSecond`).
const MAX_PLAY_PACKETS_PER_SECOND: f32 = 1000.0;
/// Plugin channels one connection may register. Our bound: vanilla does not track registrations.
const MAX_PLUGIN_CHANNELS: usize = 256;
/// Longest plugin channel name kept, in bytes. Our bound: vanilla's custom-payload decode caps a whole payload at
/// 32767 bytes (`ServerboundCustomPayloadPacket`).
const MAX_CHANNEL_NAME_BYTES: usize = 255;

/// Play packets one connection may have queued on the tick thread's inbound channel before it is disconnected. The
/// channel itself is unbounded (`main.rs`), so this is the bound: a connection that fills it while the tick thread is
/// behind is cut off instead of growing memory — vanilla queues without a bound (`Connection.channelRead0` hands every
/// decoded packet to the main thread). A player at 20 tps sends ~20-60 packets/s, so this is over two minutes of
/// stall at legitimate traffic; the 1000/s rate kick (`PacketRate`) trips far earlier on any real flood.
const MAX_IN_BACKLOG_PACKETS: usize = 8192;
/// Serverbound payload bytes one connection may have queued inbound. Frames may reach
/// `MAX_UNCOMPRESSED_LENGTH` (8 MiB), so this admits two max-size packets plus a normal backlog's worth.
const MAX_IN_BACKLOG_BYTES: usize = 16 * 1024 * 1024 + 8192;
/// Bytes one queued `NetEvent::Packet` is charged beyond its body: its boxed enum slot and `Bytes` bookkeeping.
const IN_PACKET_COST: usize = 256;

/// A game profile delivered by login (offline UUID or Velocity-forwarded).
#[derive(Debug, Clone)]
pub struct Profile {
    pub uuid: Uuid,
    pub name: String,
    pub properties: Vec<ProfileProperty>,
    /// Player-visible remote address (forwarded IP when behind Velocity).
    pub address: SocketAddr,
}

/// Client settings sent during configuration (`ClientInformation`).
#[derive(Debug, Clone)]
pub struct ClientInfo {
    pub locale: String,
    /// Client-declared view distance in chunks (signed byte).
    pub view_distance: i8,
    pub chat_visibility: i32,
    pub chat_colors: bool,
    /// `modelCustomisation` bitmask (skin parts).
    pub skin_parts: u8,
    pub main_hand: i32,
    pub text_filtering: bool,
    pub allows_listing: bool,
    pub particle_status: i32,
}

impl From<&cfgpkt::ClientInformation> for ClientInfo {
    fn from(c: &cfgpkt::ClientInformation) -> Self {
        Self {
            locale: c.language.clone(),
            view_distance: c.view_distance,
            chat_visibility: c.chat_visibility,
            chat_colors: c.chat_colors,
            skin_parts: c.model_customisation,
            main_hand: c.main_hand,
            text_filtering: c.text_filtering_enabled,
            allows_listing: c.allows_listing,
            particle_status: c.particle_status,
        }
    }
}

impl Default for ClientInfo {
    /// Settings of a client that never sent `ClientInformation`.
    ///
    /// Vanilla's default is `ClientInformation.createDefault()`
    /// (`ClientInformation`, installed as the login
    /// cookie by `CommonListenerCookie`): **`modelCustomisation = 0`**, which shows
    /// no outer skin layer and no cape, and `allowsListing = false`. This port keeps
    /// `skin_parts = 0x7F` (every part shown) instead — a deliberate deviation for the
    /// proxy path, where the packet really can be missing: Velocity forwards a snapshot of
    /// the client's settings taken at backend-login time (`LoginSessionHandler` writes its
    /// `getClientSettingsPacket()` right after `LoginAcknowledged`) and swallows the
    /// client's own configuration-phase packet (`ClientConfigSessionHandler.handle` →
    /// `ConnectedPlayer.setClientSettings`, handled = not forwarded). On a cold join the
    /// backend's login-ack wins that race, so the settings never arrive and the fallback
    /// decides what every viewer sees. Measured 2026-11-16 through Velocity
    /// 4.2.0-30: bot A sending 63 was seen with 0x7F, bot B sending 31 with 31, and the
    /// vanilla 26.3 oracle behind the same front lost them identically (its 0 omitted the
    /// `Avatar` customisation entry, i.e. no outer layer and no cape — playtest-2026-11-14
    /// row 13). Showing the full skin is the lesser evil for a proxy deployment whose
    /// settings packet can be lost; keep this in step with
    /// `crates/testkit/tests/player_skin_parts.rs`.
    fn default() -> Self {
        Self {
            locale: "en_us".into(),
            view_distance: 2,
            chat_visibility: 0,
            chat_colors: true,
            skin_parts: 0x7F,
            main_hand: 1,
            text_filtering: false,
            allows_listing: true,
            particle_status: 0,
        }
    }
}

/// What the client declared in its handshake (`ClientIntentionPacket`): the address it typed and
/// the protocol it speaks. Paper's `AsyncPlayerPreLoginEvent#getHostname` and
/// `Player#getProtocolVersion` read these.
#[derive(Debug, Clone)]
pub struct Handshake {
    pub host: String,
    pub port: u16,
    pub protocol_version: i32,
}

/// Apply a `minecraft:register` or `minecraft:unregister` payload to the client's plugin
/// channels: NUL-separated channel names (Paper's plugin-channel registry, read through
/// `Player#getListeningPluginChannels`). Any other channel is ignored.
pub fn apply_channel_change(channels: &mut BTreeSet<String>, channel: &str, data: &[u8]) {
    let register = match channel {
        "minecraft:register" => true,
        "minecraft:unregister" => false,
        _ => return,
    };
    for name in data.split(|&b| b == 0).filter(|n| !n.is_empty()) {
        if name.len() > MAX_CHANNEL_NAME_BYTES {
            continue;
        }
        let name = String::from_utf8_lossy(name).into_owned();
        if register {
            if channels.len() < MAX_PLUGIN_CHANNELS {
                channels.insert(name);
            }
        } else {
            channels.remove(&name);
        }
    }
}

/// The channel the client's brand travels on (`BrandPayload.TYPE`, `minecraft:brand`).
pub const BRAND_CHANNEL: &str = "minecraft:brand";

/// The client brand a `minecraft:brand` payload carries: a `Utf8String` (`BrandPayload`, `FriendlyByteBuf.readUtf`:
/// a varint length, then UTF-8). A payload without that prefix is read whole, as Velocity's
/// `PluginMessageUtil.readBrandMessage` reads a brand its decoder cannot frame.
pub fn brand_from_payload(data: &[u8]) -> String {
    let mut r = data;
    mc_protocol::read_utf8(&mut r, 32767).unwrap_or_else(|_| String::from_utf8_lossy(data).into_owned())
}

/// The configuration-phase custom payloads the net runtime keeps: the brand and the plugin channels. Config-phase
/// payloads have no player id yet, so they feed only the join's brand and channels; the `plugin-message` hook
/// never sees them, and nothing is queued for the join.
fn absorb_config_payload(payload: &cfgpkt::CustomPayload, brand: &mut Option<String>, channels: &mut BTreeSet<String>) {
    let channel = payload.channel.to_string();
    if channel == BRAND_CHANNEL {
        *brand = Some(brand_from_payload(&payload.data));
    } else {
        apply_channel_change(channels, &channel, &payload.data);
    }
}

/// Payload for [`NetEvent::Join`], boxed out of the enum so hot `NetEvent::Packet`
/// messages stay compact on the `crossbeam_channel` ring buffer.
pub struct JoinEvent {
    pub conn: ConnId,
    pub profile: Profile,
    pub client_info: ClientInfo,
    /// `minecraft:brand` string the client sent during configuration.
    pub brand: Option<String>,
    /// The handshake the client sent: the host and port it typed, and the protocol it speaks.
    pub handshake: Handshake,
    /// The plugin channels the client registered (`minecraft:register`, less `unregister`).
    pub channels: BTreeSet<String>,
    /// The saved player data, read by the login task (`PlayerList.load`, off the tick thread).
    /// `None` only when that read failed; the tick thread then reads it again and refuses the join if that fails too.
    pub playerdata: Option<beichen_world::playerdata::PlayerData>,
    /// The saved statistics (`ServerStatsCounter`), read by the login task. `None`: read on the tick.
    pub stats: Option<beichen_world::stats::ServerStatsCounter>,
    /// The advancement save file's text, read by the login task. `None`: read on the tick.
    pub advancements: Option<std::io::Result<String>>,
    /// The player's save generation (`playerdata::save_generation`) captured before the login task read the three
    /// files above. The tick discards those reads when it has moved, or when this is a duplicate session (H1).
    pub save_generation: u64,
    /// Wire protocol spoken by this session (`ClientProtocol::Java777` or `ClientProtocol::Bedrock`).
    pub protocol: ClientProtocol,
}

/// Events flowing from connection tasks into the tick thread.
pub enum NetEvent {
    /// Connection opened (before handshake completes).
    Connected(ConnId),
    /// A play-state serverbound packet (id + payload, decompressed).
    ///
    /// `charge` is the sender's [`InGate`] charge and never read: dropping the event — the tick thread dispatching it
    /// or a failed send discarding it — refunds the connection's inbound budget.
    Packet { conn: ConnId, id: i32, body: Bytes, charge: InCharge },
    /// Socket closed / dropped / errored.
    Disconnected(ConnId),
    /// `PrepareSpawnTask` equivalent: the tick thread must make sure the
    /// spawn chunks around the player's position are queued for load, then
    /// resolve `reply` so the connection can send `finish_configuration`.
    SpawnPrepare { conn: ConnId, reply: oneshot::Sender<()> },
    /// Configuration finished — place the player (`PlayerList.placeNewPlayer`).
    Join(Box<JoinEvent>),
    /// A console/RCON command, run on the tick thread with op level 4.
    Command { source: String, line: String, reply: oneshot::Sender<String> },
    /// Native Bedrock `PlayerAuthInput` tick frame (boxed to keep `NetEvent` compact).
    BedrockAuthInput { conn: ConnId, input: Box<BedrockAuthInputEvent> },
    /// Native Bedrock atomic `ItemStackRequest` batch.
    BedrockItemStackRequest { conn: ConnId, requests: Vec<BedrockStackRequest> },
    /// Native Bedrock `ModalFormResponse` (`response_json = None` means the player dismissed the form).
    BedrockModalFormResponse { conn: ConnId, form_id: u32, response_json: Option<String> },
    /// Native Bedrock `RequestChunkRadius` from the client.
    BedrockChunkRadius { conn: ConnId, radius: i32 },
    /// Native Bedrock `SubChunkRequest` (`0xAF`) from the client.
    BedrockSubChunkRequest {
        conn: ConnId,
        dimension: i32,
        base_pos: [i32; 3],
        offsets: Vec<[i8; 3]>,
    },
    /// Native Bedrock hotbar `Q` / `Ctrl+Q` drop (`InventoryTransaction::Normal`).
    BedrockHotbarDrop {
        conn: ConnId,
        event: BedrockHotbarDropEvent,
    },
    /// Native Bedrock C2S sign edit (`BlockEntityData` `0x38`).
    BedrockSignUpdate {
        conn: ConnId,
        event: BedrockSignUpdateEvent,
    },
    /// Native Bedrock vehicle dismount (`Interact` action `3` `LeaveVehicle`).
    BedrockLeaveVehicle {
        conn: ConnId,
    },
    /// Native Bedrock `Emote` (`0x8A`) — touch/gamepad offhand swap trigger.
    BedrockEmote {
        conn: ConnId,
        event: BedrockEmoteEvent,
    },
    /// Native Bedrock `LecternUpdate` (`0x7D`) — lectern page turn / take-book.
    BedrockLecternUpdate {
        conn: ConnId,
        event: BedrockLecternUpdateEvent,
    },
}

// Keep `NetEvent` compact so high-frequency `NetEvent::Packet` messages do not
// pay ~1 KiB per-slot copies across the inbound crossbeam channel.
const _: () = assert!(std::mem::size_of::<NetEvent>() <= 128);

/// Messages flowing from the tick thread to a connection's writer task.
pub enum OutMsg {
    /// A complete framed packet (length prefix included).
    Frame(Bytes),
    /// Unframed Java 26.3 play packet `(id, body)` forwarded to a Bedrock
    /// connection's dedicated Tokio encoder task (skips Java VarInt framing and zlib).
    JavaPacketForBedrock { id: i32, body: Bytes },
    /// Native Bedrock outbound event sent directly to a Bedrock connection's encoder task.
    BedrockNative(BedrockOutboundEvent),
    /// Enable split-key / split-IV AES-128/CFB8 stream encryption on the
    /// outbound socket starting with the very next message. Queued immediately
    /// after `OptionsApplied` is received, preserving exact wire order behind
    /// the plaintext `login::ApplyOptions` frame.
    EnableEncryption { key: [u8; 16], iv: [u8; 16] },
    /// Send a disconnect packet with this packet id for the current state,
    /// then close.
    Disconnect { packet_id: i32, reason: Text },
    /// Close the socket without a packet.
    Close,
    /// Drain all prior queued frames cleanly without closing or sending TCP FIN,
    /// returning the write half and active encryptor state for hot-restart handoff.
    Quiesce,
}

/// Live TCP socket, crypto state, and unread framing tail extracted from a
/// quiesced Play-state Java connection for zero-drop hot-restart handoff.
pub struct QuiescedPlayConn {
    pub id: ConnId,
    pub addr: SocketAddr,
    pub stream: std::net::TcpStream,
    pub compression_threshold: i32,
    pub enc_cipher: Option<beichen_online_auth::Cfb8HalfState>,
    pub dec_cipher: Option<beichen_online_auth::Cfb8HalfState>,
    pub unread_decrypted: Vec<u8>,
    pub pending_frames: Vec<Vec<u8>>,
    pub recv_play: u64,
    pub sent_wire_bytes: u64,
}

/// Adopted live Play-state Java connection injected into a replacement worker,
/// skipping Handshake / Login / Configuration and resuming straight into Play.
pub struct AdoptedPlayConn {
    pub id: ConnId,
    pub addr: SocketAddr,
    pub uuid: Uuid,
    pub name: String,
    pub stream: std::net::TcpStream,
    pub compression_threshold: i32,
    pub enc_cipher: Option<beichen_online_auth::Cfb8HalfState>,
    pub dec_cipher: Option<beichen_online_auth::Cfb8HalfState>,
    pub unread_decrypted: Vec<u8>,
    pub pending_frames: Vec<Vec<u8>>,
    pub recv_play: u64,
    pub sent_wire_bytes: u64,
}

/// An adopted connection whose `ConnHandle` is already registered in `NetShared`
/// (so `Server::adopt_hot_players` can queue packets immediately) and whose
/// underlying `TcpStream` is ready to spawn into Tokio via [`serve_with_handoff`].
pub struct PreparedAdoptedConn {
    handle: Arc<ConnHandle>,
    rx: mpsc::UnboundedReceiver<OutMsg>,
    stream: std::net::TcpStream,
    enc_cipher: Option<beichen_online_auth::Cfb8HalfState>,
    dec_cipher: Option<beichen_online_auth::Cfb8HalfState>,
    unread_decrypted: Vec<u8>,
    pending_frames: Vec<Vec<u8>>,
}

/// Result collected after [`NetShared::quiesce_for_handoff`] pauses listeners
/// and drains all Play-state Java connections without sending TCP FIN.
pub struct HandoffQuiesceResult {
    pub game_listener: Option<std::net::TcpListener>,
    pub rcon_listener: Option<std::net::TcpListener>,
    pub conns: Vec<QuiescedPlayConn>,
}

/// Pre-initialized `online-mode=true` runtime (RSA-1024 keypair + HTTP client)
/// built during Standby Boot so takeover incurs zero keygen latency.
#[derive(Clone)]
pub struct PrewarmedOnlineAuth(Arc<online::OnlineAuthRuntime>);

/// Initialize `online-mode=true` cryptography and Mojang HTTP client ahead of time
/// during Standby Boot (`None` when `online_mode == false`).
pub async fn prewarm_online_auth(cfg: &Config) -> anyhow::Result<Option<PrewarmedOnlineAuth>> {
    if cfg.online_mode {
        Ok(Some(PrewarmedOnlineAuth(online::OnlineAuthRuntime::init(cfg).await?)))
    } else {
        Ok(None)
    }
}

/// The framed bytes one connection has queued while flushing is deferred, plus
/// the writer channel they go to. Shared with the tick thread's deferred-batch
/// list ([`flush_deferred`]) so a flush point finds the connection without a
/// scan; the buffer keeps its capacity across ticks.
struct OutBatchBuf {
    /// Contiguous scratch for small frames (< IMMEDIATE_FRAME_BYTES).
    small: BytesMut,
    /// Ordered zero-copy frames (large chunks + frozen small runs) flushed together at scope drop.
    frames: Vec<Bytes>,
}

struct OutBatchInner {
    tx: mpsc::UnboundedSender<OutMsg>,
    buf: Mutex<OutBatchBuf>,
    /// Set while this batch sits in the owning thread's deferred list for the
    /// current flush point, so a connection registers once per flush instead
    /// of once per packet.
    registered: AtomicBool,
    /// The backlog accounting and the cancel that cuts a backlogged connection off.
    gate: OutGate,
}

/// Backlog accounting for one connection's writer channel. Each frame sent to the writer adds its length to `queued`;
/// the writer takes it back once the socket has accepted the bytes.
struct OutGate {
    queued: AtomicUsize,
    /// Wire bytes accepted by the writer channel since the connection opened: a monotonic count the test harness
    /// compares with the bytes its client has read (`ConnHandle::sent_wire_bytes`).
    sent: AtomicU64,
    kill: CancellationToken,
}

impl OutGate {
    fn new() -> Self {
        Self { queued: AtomicUsize::new(0), sent: AtomicU64::new(0), kill: CancellationToken::new() }
    }
}

// ---------------------------------------------------------------------------
// Wave benchmark counters (`fleet-profile` builds only)
// ---------------------------------------------------------------------------

/// [`wave_snapshot`] index: `queue_frame`/`queue_frame_slice`/`queue_msg` calls on a non-sink handle that were not
/// rejected as empty frames (includes attempts whose channel push then failed; includes the `Disconnect`/`Close`
/// pair an empty-frame rejection enqueues).
pub const WAVE_ENQUEUE_COUNT: usize = 0;
/// [`wave_snapshot`] index: cumulative wall-clock ns spent inside those enqueue entry points. For a frame deferred
/// in a [`FlushScope`] this is the buffering/register cost only — the channel push at the flush point is excluded;
/// for an immediate frame it includes flushing the prior batch and the channel push.
pub const WAVE_ENQUEUE_NS: usize = 1;
/// [`wave_snapshot`] index: frame batches `writer_task` attempted to write (one coalesced single/vectored write,
/// encrypted or plain). Batches dropped before any write (kill-cancelled) and control/`Disconnect` writes are excluded.
pub const WAVE_WRITER_BATCHES: usize = 2;
/// [`wave_snapshot`] index: cumulative wall-clock ns around the encrypt (if any) + socket-write await of each batch
/// counted in [`WAVE_WRITER_BATCHES`]. Channel draining/`try_recv` between frames is excluded.
pub const WAVE_WRITER_FLUSH_NS: usize = 3;
/// [`wave_snapshot`] index: frame bytes in batches whose write completed in full. A failed (possibly partial) write adds 0.
pub const WAVE_WRITER_BYTES: usize = 4;
/// [`wave_snapshot`] index: enqueues that never reached the writer channel — empty-frame rejections (once per
/// rejected frame), backlog-overflow drops in `send_counted`, and closed-channel sends in `send_counted` (including
/// `OutBatch::flush` pushes at a flush point, whose original defer was already counted in [`WAVE_ENQUEUE_COUNT`]).
pub const WAVE_ENQUEUE_FAILURES: usize = 5;

#[cfg(feature = "fleet-profile")]
static WAVE_ENQUEUE_COUNT_CTR: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "fleet-profile")]
static WAVE_ENQUEUE_NS_CTR: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "fleet-profile")]
static WAVE_WRITER_BATCHES_CTR: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "fleet-profile")]
static WAVE_WRITER_FLUSH_NS_CTR: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "fleet-profile")]
static WAVE_WRITER_BYTES_CTR: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "fleet-profile")]
static WAVE_ENQUEUE_FAILURES_CTR: AtomicU64 = AtomicU64::new(0);
/// Runtime opt-in for `fleet-profile` builds, parsed once from `BC_WAVE_PROFILE=1` at first use.
#[cfg(feature = "fleet-profile")]
static WAVE_ENABLED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
    matches!(
        std::env::var_os("BC_WAVE_PROFILE")
            .as_deref()
            .and_then(|v| v.to_str()),
        Some("1")
    )
});
#[cfg(all(test, feature = "fleet-profile"))]
static WAVE_TEST_FORCE: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "fleet-profile")]
fn wave_enabled() -> bool {
    #[cfg(test)]
    if WAVE_TEST_FORCE.load(Ordering::Relaxed) {
        return true;
    }
    *WAVE_ENABLED
}

#[cfg(all(test, feature = "fleet-profile"))]
static WAVE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Serializes the process-global counter tests and restores [`WAVE_TEST_FORCE`] on drop, so no
/// test leaks the force-enabled flag (or races another counter test's restore) into the rest of
/// the process. Other tests may still enqueue while a counter test runs, so counter assertions
/// stay delta/`>=`-based rather than equality-based.
#[cfg(all(test, feature = "fleet-profile"))]
struct WaveTestGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    prev: bool,
}

#[cfg(all(test, feature = "fleet-profile"))]
impl WaveTestGuard {
    fn new() -> Self {
        let lock = WAVE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = WAVE_TEST_FORCE.swap(true, Ordering::Relaxed);
        Self { _lock: lock, prev }
    }
}

#[cfg(all(test, feature = "fleet-profile"))]
impl Drop for WaveTestGuard {
    fn drop(&mut self) {
        WAVE_TEST_FORCE.store(self.prev, Ordering::Relaxed);
    }
}

#[cfg(feature = "fleet-profile")]
#[inline]
fn wave_record_enqueue_failure() {
    if wave_enabled() {
        WAVE_ENQUEUE_FAILURES_CTR.fetch_add(1, Ordering::Relaxed);
    }
}

/// RAII enqueue timer: records one [`WAVE_ENQUEUE_COUNT`] and the elapsed ns on drop (function exit, `return`, or
/// unwind). [`Self::disarm`] suppresses the count for attempts already recorded as failures. When the runtime opt-in
/// is off the guard carries no `Instant` and records nothing.
#[cfg(feature = "fleet-profile")]
struct WaveEnqueueGuard {
    start: Option<std::time::Instant>,
}

#[cfg(feature = "fleet-profile")]
impl WaveEnqueueGuard {
    fn start() -> Self {
        Self {
            start: wave_enabled().then(std::time::Instant::now),
        }
    }

    fn disarm(&mut self) {
        self.start = None;
    }
}

#[cfg(feature = "fleet-profile")]
impl Drop for WaveEnqueueGuard {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            WAVE_ENQUEUE_COUNT_CTR.fetch_add(1, Ordering::Relaxed);
            let ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
            WAVE_ENQUEUE_NS_CTR.fetch_add(ns, Ordering::Relaxed);
        }
    }
}

#[cfg(feature = "fleet-profile")]
fn wave_record_writer_batch(start: std::time::Instant, bytes: u64, complete: bool) {
    WAVE_WRITER_BATCHES_CTR.fetch_add(1, Ordering::Relaxed);
    let ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    WAVE_WRITER_FLUSH_NS_CTR.fetch_add(ns, Ordering::Relaxed);
    if complete {
        WAVE_WRITER_BYTES_CTR.fetch_add(bytes, Ordering::Relaxed);
    }
}

/// Cumulative wave-benchmark counters, indexed by the `WAVE_*` constants: `[enqueue_count, enqueue_ns,
/// writer_batches, writer_flush_ns, writer_bytes, enqueue_failures]` (see each constant for exact semantics).
///
/// Always exported. With `fleet-profile` off — or on without `BC_WAVE_PROFILE=1` set before first use — every
/// counter stays zero and nothing is timed (the call sites compile away with the feature off). Counters are
/// cumulative for the life of the process and are never reset; each is loaded independently, so a snapshot taken
/// while producers/writers run is not atomic across counters (each individual counter is monotonic).
pub fn wave_snapshot() -> [u64; 6] {
    #[cfg(feature = "fleet-profile")]
    {
        [
            WAVE_ENQUEUE_COUNT_CTR.load(Ordering::Relaxed),
            WAVE_ENQUEUE_NS_CTR.load(Ordering::Relaxed),
            WAVE_WRITER_BATCHES_CTR.load(Ordering::Relaxed),
            WAVE_WRITER_FLUSH_NS_CTR.load(Ordering::Relaxed),
            WAVE_WRITER_BYTES_CTR.load(Ordering::Relaxed),
            WAVE_ENQUEUE_FAILURES_CTR.load(Ordering::Relaxed),
        ]
    }
    #[cfg(not(feature = "fleet-profile"))]
    {
        [0; 6]
    }
}

/// Send one message to the writer, charging a frame's bytes to the connection's backlog. A frame that would take the
/// backlog past [`MAX_OUT_BACKLOG_BYTES`] is dropped and the connection is cancelled; `run_connection` then tears it
/// down. One atomic add per frame on the tick thread.
fn send_counted(tx: &mpsc::UnboundedSender<OutMsg>, gate: &OutGate, msg: OutMsg) {
    let OutMsg::Frame(frame) = &msg else {
        let result = tx.send(msg);
        #[cfg(feature = "fleet-profile")]
        if result.is_err() {
            wave_record_enqueue_failure();
        }
        let _ = result;
        return;
    };
    let bytes = frame.len();
    if gate.queued.fetch_add(bytes, Ordering::Relaxed) + bytes > MAX_OUT_BACKLOG_BYTES {
        gate.queued.fetch_sub(bytes, Ordering::Relaxed);
        gate.kill.cancel();
        #[cfg(feature = "fleet-profile")]
        wave_record_enqueue_failure();
        return;
    }
    if tx.send(msg).is_err() {
        gate.queued.fetch_sub(bytes, Ordering::Relaxed);
        #[cfg(feature = "fleet-profile")]
        wave_record_enqueue_failure();
    } else {
        gate.sent.fetch_add(bytes as u64, Ordering::Release);
    }
}

/// Inbound counterpart of [`OutGate`]: the play packets and payload bytes one connection has queued on the tick
/// thread's inbound channel, the mirror of the outbound writer backlog. Each queued `NetEvent::Packet` carries an
/// [`InCharge`] that refunds both counters when the event is dropped (the tick thread dispatching it, or a failed
/// send discarding it). A connection that exceeds [`MAX_IN_BACKLOG_PACKETS`] or [`MAX_IN_BACKLOG_BYTES`] is
/// disconnected by its own connection task; lifecycle events (`Join`, `Disconnected`, `Command`, `SpawnPrepare`)
/// are never charged, so they are never dropped. `pub(crate)`: [`InCharge`] is public as part of
/// `NetEvent::Packet`, but only the connection task's play loop owns a gate.
pub(crate) struct InGate {
    packets: AtomicUsize,
    bytes: AtomicUsize,
}

impl InGate {
    fn new() -> Arc<Self> {
        Arc::new(Self { packets: AtomicUsize::new(0), bytes: AtomicUsize::new(0) })
    }

    /// Try to charge one packet of `body_len` payload bytes. `None` — the packet is refused — when either backlog
    /// bound is already reached; the caller disconnects the connection for that. Two relaxed adds per serverbound
    /// packet on the connection task.
    fn charge(self: &Arc<Self>, body_len: usize) -> Option<InCharge> {
        let cost = body_len + IN_PACKET_COST;
        if self.packets.fetch_add(1, Ordering::Relaxed) + 1 > MAX_IN_BACKLOG_PACKETS {
            self.packets.fetch_sub(1, Ordering::Relaxed);
            return None;
        }
        if self.bytes.fetch_add(cost, Ordering::Relaxed) + cost > MAX_IN_BACKLOG_BYTES {
            self.bytes.fetch_sub(cost, Ordering::Relaxed);
            self.packets.fetch_sub(1, Ordering::Relaxed);
            return None;
        }
        Some(InCharge { gate: self.clone(), cost })
    }
}

/// One charged `NetEvent::Packet`. `Drop` refunds the charge, so a packet leaves its connection's backlog exactly
/// once — when the tick thread drops the event after dispatch, or when a failed channel send discards it unsent.
pub struct InCharge {
    gate: Arc<InGate>,
    cost: usize,
}

impl Drop for InCharge {
    fn drop(&mut self) {
        self.gate.packets.fetch_sub(1, Ordering::Relaxed);
        self.gate.bytes.fetch_sub(self.cost, Ordering::Relaxed);
    }
}

/// Minimum spare capacity kept in an [`OutBatch`] before refilling a fresh slab.
const BATCH_RESERVE: usize = 512;
/// Refill slab size for [`OutBatch`]: a single 4 KiB slab serves multiple ticks
/// via `split().freeze()` without reallocating on every flush.
const BATCH_SLAB: usize = 4096;

/// One connection's pending framed bytes (see [`OutBatchInner`]).
#[derive(Clone)]
pub struct OutBatch(Arc<OutBatchInner>);

impl OutBatch {
    /// A batch that delivers to `tx` when flushed.
    pub fn new(tx: mpsc::UnboundedSender<OutMsg>) -> Self {
        Self(Arc::new(OutBatchInner {
            tx,
            buf: Mutex::new(OutBatchBuf {
                small: BytesMut::with_capacity(BATCH_SLAB),
                frames: Vec::new(),
            }),
            registered: AtomicBool::new(false),
            gate: OutGate::new(),
        }))
    }

    #[inline]
    fn register_deferred(&self) {
        // Only a connection's first frame of the flush window registers. A plain load answers the common
        // already-registered case without the locked exchange; the swap still settles a race between threads.
        if !self.0.registered.load(Ordering::Relaxed) && !self.0.registered.swap(true, Ordering::Relaxed) {
            DEFERRED_BATCHES.with(|l| l.borrow_mut().push(self.clone()));
        }
    }

    /// Queue a small frame slice for this thread's next flush point.
    fn defer(&self, frame: &[u8]) {
        self.0.buf.lock().small.extend_from_slice(frame);
        self.register_deferred();
    }

    /// Queue a large pre-framed `Bytes` (e.g. cached chunk packet) for this thread's
    /// next flush point WITHOUT copying its bytes and WITHOUT waking the writer mid-tick.
    fn defer_bytes(&self, frame: &Bytes) {
        {
            let mut g = self.0.buf.lock();
            if !g.small.is_empty() {
                let small_batch = g.small.split().freeze();
                if g.small.capacity() < BATCH_RESERVE {
                    g.small.reserve(BATCH_SLAB);
                }
                g.frames.push(small_batch);
            }
            g.frames.push(frame.clone());
        }
        self.register_deferred();
    }

    /// Hand all queued frames (both small coalesced runs and zero-copy large frames) to
    /// the writer at the flush point so `writer_task` drains the entire tick in one `writev`.
    fn flush(&self) {
        let mut g = self.0.buf.lock();
        if !g.small.is_empty() {
            let batch = g.small.split().freeze();
            if g.small.capacity() < BATCH_RESERVE {
                g.small.reserve(BATCH_SLAB);
            }
            if g.frames.is_empty() {
                send_counted(&self.0.tx, &self.0.gate, OutMsg::Frame(batch));
                return;
            }
            g.frames.push(batch);
        }
        if g.frames.is_empty() {
            return;
        }
        for frame in g.frames.drain(..) {
            send_counted(&self.0.tx, &self.0.gate, OutMsg::Frame(frame));
        }
        if g.frames.capacity() > 64 {
            g.frames.shrink_to(16);
        }
    }
}

thread_local! {
    /// Whether this thread defers its connection flushes (the tick thread
    /// inside a [`FlushScope`]). Other threads always send immediately, so a
    /// packet from a connection task is never held back.
    static DEFER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Connections with frames queued on this thread since the last flush
    /// point — drained by [`flush_deferred`], one entry per connection.
    static DEFERRED_BATCHES: std::cell::RefCell<Vec<OutBatch>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Hand every batch this thread queued to its writer: one `OutMsg` (and thus
/// one writer wake) per connection per flush point instead of one per packet.
pub fn flush_deferred() {
    DEFERRED_BATCHES.with(|list| {
        let mut batches = list.borrow_mut();
        if batches.is_empty() {
            return;
        }
        for b in batches.drain(..) {
            // Cleared before the flush, so a push from now on re-registers.
            b.0.registered.store(false, Ordering::Relaxed);
            b.flush();
        }
    });
}

/// Vanilla's `suspendFlushing`/`resumeFlushing` pair for one scope:
/// `MinecraftServer.tickChildren` suspends flushing for every connection at
/// the top of the tick (`MinecraftServer`) and resumes it —
/// `ServerCommonPacketListenerImpl.resumeFlushing` → `Connection.flushChannel`
/// → `channel.flush()` (`ServerCommonPacketListenerImpl`,
/// `Connection`) — once per connection at the end of the tick
/// (`MinecraftServer`). Frames queued on this thread inside the
/// scope reach their writer when the scope ends; the order per connection is
/// unchanged.
pub struct FlushScope {
    prev: bool,
    /// Never `Send`: the deferred batch list lives on the creating thread.
    _not_send: std::marker::PhantomData<*const ()>,
}

/// Defer this thread's connection flushes until the returned scope drops
/// ([`flush_deferred`]). Nesting keeps the outermost scope in charge.
pub fn defer_flushes() -> FlushScope {
    let prev = DEFER.with(|d| d.replace(true));
    FlushScope { prev, _not_send: std::marker::PhantomData }
}

impl Drop for FlushScope {
    fn drop(&mut self) {
        DEFER.with(|d| d.set(self.prev));
        if !self.prev {
            flush_deferred();
        }
    }
}

/// Frames at or above this size skip the per-tick batch: copying a chunk
/// packet into a connection's buffer costs more than the writer wake it
/// avoids (`queue_frame` sends those immediately, after the pending batch).
const IMMEDIATE_FRAME_BYTES: usize = 8 * 1024;

/// Shared handle for one connection — readable by the tick thread.
pub struct ConnHandle {
    pub id: ConnId,
    pub tx: mpsc::UnboundedSender<OutMsg>,
    pub addr: SocketAddr,
    /// Compression threshold in effect (-1 = none); set during login.
    pub compression: AtomicI32,
    /// Set when the socket is fully dead.
    pub closed: AtomicBool,
    /// A `Disconnect`/`Close` has been queued: the writer must drain before abort.
    pub terminal: AtomicBool,
    /// Play-state serverbound packets queued for the tick thread (`queue_play_packet` accepted them), monotonic. The
    /// test harness waits on it so the next tick dispatches what its client already sent.
    pub recv_play: AtomicU64,
    /// Player uuid once authenticated (dedup + logging).
    pub uuid: Mutex<Option<Uuid>>,
    /// Player name once authenticated.
    pub name: Mutex<Option<String>>,
    /// Framed bytes queued while flushing is deferred (see [`OutBatch`]).
    pub out: OutBatch,
    /// Wire protocol spoken by this connection (`Java777` or `Bedrock`).
    pub protocol: ClientProtocol,
    /// True for server-side virtual players (bots) with no TCP socket:
    /// every outbound send short-circuits before packet encoding or queueing.
    pub sink: bool,
}

impl ConnHandle {
    /// Construct a zero-overhead sink handle for a server-side virtual player
    /// (bot). No socket or writer task exists; every outbound send is a no-op.
    pub fn sink(id: ConnId, uuid: Uuid, name: String) -> Arc<Self> {
        let (tx, _rx) = mpsc::unbounded_channel();
        Arc::new(Self {
            id,
            tx: tx.clone(),
            addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Mutex::new(Some(uuid)),
            name: Mutex::new(Some(name)),
            out: OutBatch::new(tx),
            protocol: ClientProtocol::Java777,
            sink: true,
        })
    }

    /// Construct a Bedrock `ConnHandle` backed by a dedicated Tokio Bedrock encoder task.
    pub fn new_bedrock(
        id: ConnId,
        tx: mpsc::UnboundedSender<OutMsg>,
        addr: SocketAddr,
        meta: BedrockSessionMeta,
    ) -> Self {
        Self {
            id,
            tx: tx.clone(),
            addr,
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Mutex::new(None),
            name: Mutex::new(None),
            out: OutBatch::new(tx),
            protocol: ClientProtocol::Bedrock(meta),
            sink: false,
        }
    }

    /// True if this connection speaks native Bedrock Edition.
    #[inline]
    pub fn is_bedrock(&self) -> bool {
        self.protocol.is_bedrock()
    }

    /// Bedrock session metadata if this is a Bedrock connection.
    #[inline]
    pub fn bedrock_meta(&self) -> Option<&BedrockSessionMeta> {
        self.protocol.bedrock_meta()
    }

    /// Queue a native Bedrock outbound event directly to this connection's Bedrock encoder task.
    /// No-op for Java connections.
    #[inline]
    pub fn send_bedrock(&self, event: BedrockOutboundEvent) {
        if self.is_bedrock() {
            self.queue_msg(OutMsg::BedrockNative(event));
        }
    }

    /// Current compression threshold for `encode_frame`.
    pub fn threshold(&self) -> Option<usize> {
        match self.compression.load(Ordering::Relaxed) {
            t if t >= 0 => Some(t as usize),
            _ => None,
        }
    }

    /// Wire bytes this connection has handed to its writer, monotonic (see `OutGate::sent`).
    pub fn sent_wire_bytes(&self) -> u64 {
        self.out.0.gate.sent.load(Ordering::Acquire)
    }

    /// Queue one framed packet. Inside a [`FlushScope`] on this thread (the
    /// tick thread during `Server::tick`) the frame is batched and the writer
    /// is woken once at the flush point — `Connection.send` with vanilla's
    /// suspended flushing (`ServerCommonPacketListenerImpl`).
    /// Outside a scope — and for the big frames (chunk packets) that cost
    /// more to copy into a batch than to wake for — the frame goes to the
    /// writer immediately, after this connection's earlier batch: the
    /// per-connection order the writer sees never changes.
    pub fn queue_frame(&self, frame: &Bytes) {
        if self.sink {
            return;
        }
        #[cfg(feature = "fleet-profile")]
        let mut wave_guard = WaveEnqueueGuard::start();
        if frame.is_empty() {
            #[cfg(feature = "fleet-profile")]
            {
                wave_guard.disarm();
                wave_record_enqueue_failure();
            }
            self.reject_oversized_frame();
            return;
        }
        if DEFER.with(|d| d.get()) {
            if frame.len() < IMMEDIATE_FRAME_BYTES {
                self.out.defer(frame);
            } else {
                self.out.defer_bytes(frame);
            }
            return;
        }
        self.out.flush();
        send_counted(&self.tx, &self.out.0.gate, OutMsg::Frame(frame.clone()));
    }

    /// Queue one framed packet borrowed from a scratch buffer — the
    /// `send_framed` path, where a deferred frame can be copied straight
    /// into the batch without ever materialising a `Bytes` (one heap
    /// allocation per packet saved). The defer/immediate/flush split is
    /// [`Self::queue_frame`]'s exactly; the only difference is that the
    /// immediate path copies the slice into a fresh `Bytes`.
    pub fn queue_frame_slice(&self, frame: &[u8]) {
        if self.sink {
            return;
        }
        #[cfg(feature = "fleet-profile")]
        let mut wave_guard = WaveEnqueueGuard::start();
        if frame.is_empty() {
            #[cfg(feature = "fleet-profile")]
            {
                wave_guard.disarm();
                wave_record_enqueue_failure();
            }
            self.reject_oversized_frame();
            return;
        }
        if DEFER.with(|d| d.get()) && frame.len() < IMMEDIATE_FRAME_BYTES {
            self.out.defer(frame);
            return;
        }
        self.out.flush();
        send_counted(&self.tx, &self.out.0.gate, OutMsg::Frame(Bytes::copy_from_slice(frame)));
    }

    /// Queue a terminal message (`Disconnect`/`Close`): every frame queued so
    /// far goes out first, so the writer still writes them before closing.
    pub fn queue_msg(&self, msg: OutMsg) {
        if self.sink {
            return;
        }
        #[cfg(feature = "fleet-profile")]
        let mut wave_guard = WaveEnqueueGuard::start();
        if matches!(&msg, OutMsg::Frame(frame) if frame.is_empty()) {
            #[cfg(feature = "fleet-profile")]
            {
                wave_guard.disarm();
                wave_record_enqueue_failure();
            }
            self.reject_oversized_frame();
            return;
        }
        self.out.flush();
        if matches!(msg, OutMsg::Disconnect { .. } | OutMsg::Close) {
            self.terminal.store(true, Ordering::Relaxed);
        }
        send_counted(&self.tx, &self.out.0.gate, msg);
    }

    /// Queue vanilla's terminal sequence — the disconnect packet, then Close — and cancel the writer. The
    /// cancellation is what bounds a disconnect against a peer that stopped reading: without it the writer
    /// can stay parked in `write_all` forever, keeping the FD, its tasks and its `ConnSlot`.
    ///
    /// `ServerCommonPacketListenerImpl.disconnect` sends the packet and closes the channel
    /// (`ServerCommonPacketListenerImpl`, `Connection`); the writer still gets the
    /// queued frames first when the socket is healthy, because its receive loop ignores the cancellation
    /// once `terminal` is set.
    pub fn queue_disconnect(&self, packet_id: i32, reason: Text) {
        self.queue_msg(OutMsg::Disconnect { packet_id, reason });
        self.queue_msg(OutMsg::Close);
        self.out.0.gate.kill.cancel();
    }

    /// The frame codec leaves `out` empty when a packet crosses the 2 MiB wire
    /// cap or the 8 MiB inflated cap. Vanilla's encoder throws instead
    /// (`Varint21LengthFieldPrepender`,
    /// `CompressionEncoder`), and `Connection.exceptionCaught`
    /// disconnects (`Connection`); do the same instead of sending
    /// a malformed frame or silently dropping the packet.
    fn reject_oversized_frame(&self) {
        tracing::warn!(
            "conn {} ({}): encoded packet exceeds the frame limits; disconnecting",
            self.id,
            self.addr
        );
        self.queue_disconnect(
            mc_data::packets::play::clientbound::DISCONNECT,
            Text::literal("Packet too large"),
        );
    }

    /// Pass a message taken off a capture handle's channel on to `to`'s writer. A capture handle has no writer, so its
    /// sends charged its own backlog and nothing refunds it: this releases that charge and lets `queue_msg` charge `to`,
    /// so both backlogs stay exact. Test harnesses use it to re-send a connection's output.
    #[doc(hidden)]
    pub fn forward_captured(&self, msg: OutMsg, to: &ConnHandle) {
        if let OutMsg::Frame(f) = &msg {
            self.out.0.gate.queued.fetch_sub(f.len(), Ordering::Relaxed);
        }
        to.queue_msg(msg);
    }

    /// Hand this connection's batched frames to its writer.
    pub fn flush_out(&self) {
        if self.sink {
            return;
        }
        self.out.flush();
    }
}

/// Shared network state owned by the acceptor + readable by the tick thread.
/// Kernel-blocking wake latch for console/RCON commands arriving during
/// `Server::wait_until_next_tick`. Replaces `crossbeam_channel::recv_deadline`'s
/// spin-yield backoff so the tick thread parks in a single futex wait instead of
/// burning CPU in `__sched_yield` or waking on non-command player packets.
struct CommandWake {
    pending: std::sync::Mutex<bool>,
    cv: std::sync::Condvar,
}

impl CommandWake {
    fn new() -> Self {
        Self {
            pending: std::sync::Mutex::new(false),
            cv: std::sync::Condvar::new(),
        }
    }

    fn notify(&self) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        *pending = true;
        self.cv.notify_one();
    }

    /// Wait until a command notification arrives or `deadline` passes.
    /// Returns `true` if woken by a command notification, `false` on timeout.
    fn wait_until(&self, deadline: std::time::Instant) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if *pending {
                *pending = false;
                return true;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, result) = self
                .cv
                .wait_timeout(pending, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            pending = guard;
            if *pending {
                *pending = false;
                return true;
            }
            if result.timed_out() {
                return false;
            }
        }
    }
}

pub struct NetShared {
    pub inbound: CrossSender<NetEvent>,
    /// Tick-side queue (a `crossbeam` receiver isn't `Sync`-shared — it's
    /// stored here only so `main` can hand it to the tick thread at spawn).
    pub inbound_rx: Mutex<Option<crossbeam_channel::Receiver<NetEvent>>>,
    /// Wake latch signalled when a `NetEvent::Command` is queued.
    command_wake: CommandWake,
    pub conns: Mutex<FxHashMap<ConnId, Arc<ConnHandle>>>,
    next_conn: std::sync::atomic::AtomicU64,
    pub cancel: CancellationToken,
    /// Triggered during a zero-drop hot restart to pause accept loops (keeping
    /// listening sockets open) and quiesce Play connections without sending FIN.
    pub handoff_quiesce: CancellationToken,
    /// Count of live Java connection tasks currently running under `serve*`.
    active_java_conns: AtomicUsize,
    /// Wakes `quiesce_for_handoff` when `active_java_conns` reaches 0.
    quiesce_notify: tokio::sync::Notify,
    /// Play connections collected during hot-restart quiesce.
    quiesced_conns: Mutex<Vec<QuiescedPlayConn>>,
    /// Live game TCP listener stashed by `serve*` on `handoff_quiesce`.
    quiesced_game_listener: Mutex<Option<std::net::TcpListener>>,
    /// Live RCON TCP listener stashed by `rcon::serve` on `handoff_quiesce`.
    pub(crate) quiesced_rcon_listener: Mutex<Option<std::net::TcpListener>>,
    /// Live status info for the server list ping.
    pub status: Mutex<StatusSnapshot>,
    /// Ban and whitelist stores (`access`); replaced at startup by `set_access`.
    access: RwLock<Arc<access::AccessControl>>,
    /// The datapack worldgen registry overlay (W11) — `None` on the
    /// embedded vanilla path. Set once at startup, before listeners accept;
    /// the configuration phase sends its `minecraft:worldgen/biome` /
    /// `minecraft:dimension_type` entries (and the merged biome tags)
    /// instead of the static tables.
    worldgen: Mutex<Option<Arc<mc_data::registry_set::RegistrySet>>>,
    /// The server's `minecraft:enchantment` entry names (vanilla synced set
    /// then pack entries): the ids item components and `RegistryData` use.
    /// `None` keeps the static table.
    enchantment_ids: Mutex<Option<Arc<Vec<String>>>>,
    /// Pack-provided (new or replaced) `minecraft:enchantment` NBT payloads,
    /// always sent on the wire even when the client acknowledged `minecraft:core`.
    enchantment_data: Mutex<Option<Arc<FxHashMap<String, mc_nbt::Tag>>>>,
    /// Pack-provided overlays for all other synced registries (`damage_type`,
    /// `trim_material`, `trim_pattern`, `banner_pattern`, `painting_variant`,
    /// `jukebox_song`, `instrument`, `chat_type`, `dialog`, mob variants, etc.).
    pack_registries: Mutex<Option<Arc<PackSyncedRegistries>>>,
    /// Non-biome datapack tag overlay published in `UpdateTags` (P1-01).
    tag_overlay: Mutex<Option<Arc<mc_data::tags::TagOverlay>>>,
    /// `true` once the game listener has bound: `main` prints vanilla's boot-completion
    /// line (`Done (N.NNNs)! For help, type "help"`) when it flips, the way
    /// `DedicatedServer` prints it as the level finishes loading.
    listener_up: tokio::sync::watch::Sender<bool>,
    /// `ServerConnectionListener.sessionId` (ServerConnectionListener):
    /// the UUID every login is told in `ClientboundLoginFinishedPacket`. Created on
    /// first use, cleared once no connection is left (see [`Self::clear_session_if_idle`]).
    session_id: Mutex<Option<Uuid>>,
    /// The `ops.toml` list logins read (see [`Self::ops_level`]).
    ops: Mutex<Option<OpsCache>>,
    /// The configuration registry frames (see [`Self::config_frames_for`]).
    config_frames: Mutex<Option<ConfigFramesCache>>,
    /// Read deadline of new connections in milliseconds (see [`Self::set_read_timeout`]).
    read_timeout_ms: AtomicU64,
    /// Answer play-state `PingRequest` packets immediately on the Tokio reader
    /// task instead of queueing them to the tick thread (default `true`).
    pub off_tick_ping: AtomicBool,
}

#[derive(Debug, Clone, Default)]
pub struct StatusSnapshot {
    pub online: i32,
    /// `(name, uuid)` pairs shown as the hover sample.
    pub sample: Vec<(String, Uuid)>,
}

impl NetShared {
    pub fn new(inbound: CrossSender<NetEvent>) -> Arc<Self> {
        Arc::new(Self {
            inbound,
            inbound_rx: Mutex::new(None),
            command_wake: CommandWake::new(),
            conns: Mutex::new(FxHashMap::default()),
            next_conn: std::sync::atomic::AtomicU64::new(1),
            cancel: CancellationToken::new(),
            handoff_quiesce: CancellationToken::new(),
            active_java_conns: AtomicUsize::new(0),
            quiesce_notify: tokio::sync::Notify::new(),
            quiesced_conns: Mutex::new(Vec::new()),
            quiesced_game_listener: Mutex::new(None),
            quiesced_rcon_listener: Mutex::new(None),
            status: Mutex::new(StatusSnapshot::default()),
            access: RwLock::new(Arc::new(access::AccessControl::in_memory())),
            worldgen: Mutex::new(None),
            enchantment_ids: Mutex::new(None),
            enchantment_data: Mutex::new(None),
            pack_registries: Mutex::new(None),
            tag_overlay: Mutex::new(None),
            listener_up: tokio::sync::watch::channel(false).0,
            session_id: Mutex::new(None),
            ops: Mutex::new(None),
            config_frames: Mutex::new(None),
            read_timeout_ms: AtomicU64::new(PRE_PLAY_READ_TIMEOUT.as_millis() as u64),
            off_tick_ping: AtomicBool::new(true),
        })
    }

    /// Whether play-state `PingRequest` packets are answered immediately on the
    /// Tokio connection task (bypassing the tick thread and deferred `OutBatch`).
    #[inline]
    pub fn off_tick_ping(&self) -> bool {
        self.off_tick_ping.load(Ordering::Relaxed)
    }

    /// Toggle off-tick play `PingRequest` handling (`true` by default).
    #[inline]
    pub fn set_off_tick_ping(&self, enabled: bool) {
        self.off_tick_ping.store(enabled, Ordering::Relaxed);
    }

    /// Socket silence after which a connection is closed (`ReadTimeoutHandler(30)`, `ServerConnectionListener`).
    pub fn read_timeout(&self) -> Duration {
        Duration::from_millis(self.read_timeout_ms.load(Ordering::Relaxed))
    }

    /// Test hook: shorten the read deadline of connections accepted from now on, so a test can prove a client survives
    /// (or is closed after) a silence without waiting 30 s. Production never calls it; the default stays vanilla's.
    pub fn set_read_timeout(&self, timeout: Duration) {
        self.read_timeout_ms.store(timeout.as_millis() as u64, Ordering::Relaxed);
    }

    /// Queue an inbound console/RCON command and wake a parked tick thread at once.
    pub fn send_command(
        &self,
        source: String,
        line: String,
        reply: oneshot::Sender<String>,
    ) -> Result<(), crossbeam_channel::SendError<NetEvent>> {
        self.inbound.send(NetEvent::Command { source, line, reply })?;
        self.command_wake.notify();
        Ok(())
    }

    /// Signal the command wake latch (used by test harnesses that inject `NetEvent::Command`).
    pub fn wake_command(&self) {
        self.command_wake.notify();
    }

    /// Block the tick thread until a command arrives or `deadline` passes.
    pub fn wait_command_until(&self, deadline: std::time::Instant) -> bool {
        self.command_wake.wait_until(deadline)
    }

    /// Current monotonic `ConnId` counter (captured for hot-restart handoff).
    pub fn next_conn_id(&self) -> u64 {
        self.next_conn.load(Ordering::Relaxed)
    }

    /// Advance the monotonic `ConnId` counter to at least `min_next` after handoff adoption.
    pub fn set_next_conn_id(&self, min_next: u64) {
        self.next_conn.fetch_max(min_next.max(1), Ordering::Relaxed);
    }

    /// Register adopted Play-state connections into `NetShared::conns` ahead of spawning
    /// their Tokio tasks so `Server::adopt_hot_players` can construct `Player`s and queue
    /// initial reconciliation packets immediately.
    pub fn prepare_adopted_conns(
        &self,
        adopted: Vec<AdoptedPlayConn>,
    ) -> (Vec<PreparedAdoptedConn>, FxHashMap<ConnId, Arc<ConnHandle>>) {
        let mut prepared = Vec::with_capacity(adopted.len());
        let mut handles = FxHashMap::default();
        let mut max_id = 0u64;
        {
            let mut conns = self.conns.lock();
            for c in adopted {
                max_id = max_id.max(c.id);
                let (tx, rx) = mpsc::unbounded_channel::<OutMsg>();
                let handle = Arc::new(ConnHandle {
                    id: c.id,
                    tx: tx.clone(),
                    addr: c.addr,
                    compression: AtomicI32::new(c.compression_threshold),
                    closed: AtomicBool::new(false),
                    terminal: AtomicBool::new(false),
                    recv_play: AtomicU64::new(c.recv_play),
                    uuid: Mutex::new(Some(c.uuid)),
                    name: Mutex::new(Some(c.name)),
                    out: {
                        let b = OutBatch::new(tx);
                        b.0.gate.sent.store(c.sent_wire_bytes, Ordering::Release);
                        b
                    },
                    protocol: ClientProtocol::Java777,
                    sink: false,
                });
                conns.insert(c.id, handle.clone());
                handles.insert(c.id, handle.clone());
                prepared.push(PreparedAdoptedConn {
                    handle,
                    rx,
                    stream: c.stream,
                    enc_cipher: c.enc_cipher,
                    dec_cipher: c.dec_cipher,
                    unread_decrypted: c.unread_decrypted,
                    pending_frames: c.pending_frames,
                });
            }
        }
        if max_id > 0 {
            self.set_next_conn_id(max_id.saturating_add(1));
        }
        (prepared, handles)
    }

    /// Trigger `handoff_quiesce` and wait up to `timeout` for every active Java
    /// connection task to drain and reunite its `TcpStream`.
    ///
    /// Pre-Play tasks (handshake/status/login/configuration) are cut promptly
    /// by their connection driver the moment the token fires (see
    /// `pre_play_handoff_cut`), so a silent or login-blocked peer cannot hold
    /// every freeze open until this timeout; only Play reunites — and a
    /// genuinely wedged Play writer — can consume it.
    pub async fn wait_for_handoff_conns(&self, timeout: Duration) {
        self.handoff_quiesce.cancel();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.quiesce_notify.notified();
            if self.active_java_conns.load(Ordering::Acquire) == 0 {
                break;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                tracing::warn!(
                    remaining_conns = self.active_java_conns.load(Ordering::Acquire),
                    "quiesce_for_handoff timed out waiting for slow connections"
                );
                break;
            }
            let _ = tokio::time::timeout(remaining, notified).await;
        }
    }

    /// Trigger hot-restart quiesce on all accept loops and Play connections, wait up to
    /// `timeout` for every Java connection task to drain and reunite its `TcpStream`, and
    /// return the extracted listeners and connections.
    pub async fn quiesce_for_handoff(&self, timeout: Duration) -> HandoffQuiesceResult {
        self.wait_for_handoff_conns(timeout).await;
        self.take_handoff_quiesce_result()
    }

    /// Take whatever listeners and quiesced connections have been stashed after `handoff_quiesce`.
    pub fn take_handoff_quiesce_result(&self) -> HandoffQuiesceResult {
        HandoffQuiesceResult {
            game_listener: self.quiesced_game_listener.lock().take(),
            rcon_listener: self.quiesced_rcon_listener.lock().take(),
            conns: std::mem::take(&mut *self.quiesced_conns.lock()),
        }
    }

    /// Wait for the game listener to bind: the boot banner blocks on it.
    pub fn listener_up(&self) -> tokio::sync::watch::Receiver<bool> {
        self.listener_up.subscribe()
    }

    /// Mark the game listener up (`serve` calls it right after the bind).
    ///
    /// `send_replace`, not `send`: the accept task can bind before the boot
    /// waiter has subscribed, and `send` drops the value when no receiver
    /// exists, which would leave the banner waiting forever.
    pub fn mark_listener_up(&self) {
        self.listener_up.send_replace(true);
    }

    /// `ServerConnectionListener.getSessionId`: a random UUID, created
    /// on first use and shared by every login until the listener goes idle.
    pub fn session_id(&self) -> Uuid {
        *self.session_id.lock().get_or_insert_with(Uuid::new_v4)
    }

    /// `ServerConnectionListener.tick`: the session id resets when
    /// the last connection closes.
    pub fn clear_session_if_idle(&self) {
        let idle = self.conns.lock().is_empty();
        if idle {
            *self.session_id.lock() = None;
        }
    }

    /// Install the loaded ban/whitelist store, before listeners accept.
    pub fn set_access(&self, access: Arc<access::AccessControl>) {
        *self.access.write() = access;
    }

    /// The ban/whitelist store (`Arc` clone; the store is internally locked).
    pub fn access(&self) -> Arc<access::AccessControl> {
        self.access.read().clone()
    }

    /// Install the datapack worldgen overlay (W11), before listeners accept.
    /// The installed `minecraft:enchantment` order, if any.
    pub fn enchantment_ids(&self) -> Option<Arc<Vec<String>>> {
        self.enchantment_ids.lock().clone()
    }

    /// Install the per-server `minecraft:enchantment` entry order (with pack
    /// entries appended) so `RegistryData` agrees with the item components.
    pub fn set_enchantment_ids(&self, ids: Arc<Vec<String>>) {
        // The wire-id range check of every item component reads the list the client holds.
        mc_protocol::item::set_registry_len("minecraft:enchantment", ids.len());
        *self.enchantment_ids.lock() = Some(ids);
    }

    /// Install both the `minecraft:enchantment` order and the NBT definitions for
    /// pack-new or pack-replaced enchantments (sent even when `minecraft:core` is negotiated).
    pub fn set_enchantment_sync(
        &self,
        ids: Arc<Vec<String>>,
        pack_data: Option<Arc<FxHashMap<String, mc_nbt::Tag>>>,
    ) {
        mc_protocol::item::set_registry_len("minecraft:enchantment", ids.len());
        *self.enchantment_ids.lock() = Some(ids);
        *self.enchantment_data.lock() = pack_data;
    }

    pub fn enchantment_data(&self) -> Option<Arc<FxHashMap<String, mc_nbt::Tag>>> {
        self.enchantment_data.lock().clone()
    }

    /// Install or clear pack-provided overlays for non-worldgen, non-enchantment
    /// synced registries (updating component wire-id bounds and clearing removed ones).
    pub fn set_pack_synced_registries(&self, regs: Option<Arc<PackSyncedRegistries>>) {
        let mut guard = self.pack_registries.lock();
        if let Some(prev) = guard.as_ref() {
            for name in prev.keys() {
                if !regs.as_ref().is_some_and(|next| next.contains_key(name)) {
                    mc_protocol::item::clear_registry_len(name);
                }
            }
        }
        if let Some(next) = regs.as_ref() {
            for (name, entry) in next.iter() {
                mc_protocol::item::set_registry_len(name, entry.ids.len());
            }
        }
        *guard = regs;
    }

    pub fn pack_synced_registries(&self) -> Option<Arc<PackSyncedRegistries>> {
        self.pack_registries.lock().clone()
    }

    /// Build the current `UpdateTags` payload from the active worldgen and tag overlays.
    pub fn update_tags_packet(&self) -> cfgpkt::UpdateTags {
        let overlay = self.worldgen();
        let tag_overlay = self.tag_overlay();
        build_update_tags(overlay.as_deref(), tag_overlay.as_deref())
    }

    /// Install or clear the non-biome datapack tag overlay used in `UpdateTags`.
    pub fn set_tag_overlay(&self, overlay: Option<Arc<mc_data::tags::TagOverlay>>) {
        *self.tag_overlay.lock() = overlay;
    }

    pub fn tag_overlay(&self) -> Option<Arc<mc_data::tags::TagOverlay>> {
        self.tag_overlay.lock().clone()
    }

    pub fn set_worldgen(&self, set: Arc<mc_data::registry_set::RegistrySet>) {
        for reg in mc_data::synced::ALL.iter() {
            if let Some(owned) = set.synced_registry(reg.name) {
                mc_protocol::item::set_registry_len(reg.name, owned.entries.len());
            }
        }
        *self.worldgen.lock() = Some(set);
    }

    /// Clear any installed worldgen registry overlay (e.g. after `/reload`
    /// disables the last worldgen datapack), restoring vanilla registry lengths.
    pub fn clear_worldgen(&self) {
        for reg in mc_data::synced::ALL.iter() {
            if matches!(
                reg.name,
                "minecraft:worldgen/biome" | "minecraft:dimension_type"
            ) {
                mc_protocol::item::clear_registry_len(reg.name);
            }
        }
        *self.worldgen.lock() = None;
    }

    /// The installed worldgen overlay, `None` on the vanilla path.
    pub fn worldgen(&self) -> Option<Arc<mc_data::registry_set::RegistrySet>> {
        self.worldgen.lock().clone()
    }

    /// `PlayerList.canPlayerLogin`'s op bypass (`PlayerList`): the highest op level of this identity in `ops.toml`
    /// at `path`, 0 when none. The parsed list is kept between joins and re-read only when the file's stamp moved, so an edit on
    /// disk still applies at the next join; a save by the server replaces the list through [`Self::publish_ops`].
    pub fn ops_level(&self, path: &Path, uuid: &Uuid, name: &str) -> u8 {
        let stamp = ops_stamp(path);
        let mut guard = self.ops.lock();
        if !matches!(guard.as_ref(), Some(c) if c.path.as_path() == path && c.stamp == stamp) {
            *guard = Some(OpsCache { path: path.to_path_buf(), stamp, ops: Arc::new(OpsFile::load(path)) });
        }
        guard.as_ref().map_or(0, |c| c.ops.level_of(uuid, name))
    }

    /// Whether this identity has `bypasses_player_limit = true` in `ops.toml`.
    pub fn ops_bypasses_player_limit(&self, path: &Path, uuid: &Uuid) -> bool {
        let stamp = ops_stamp(path);
        let mut guard = self.ops.lock();
        if !matches!(guard.as_ref(), Some(c) if c.path.as_path() == path && c.stamp == stamp) {
            *guard = Some(OpsCache { path: path.to_path_buf(), stamp, ops: Arc::new(OpsFile::load(path)) });
        }
        guard.as_ref().is_some_and(|c| c.ops.bypasses_player_limit(uuid))
    }

    /// The server saved `ops` to `path` (`/op`, `/deop`, a plugin's de-op): logins use this list from now on. The stamp is the
    /// file's as it is now, so the list holds until the file itself changes, and a join right after the save does not wait for
    /// the fs-writer to land it.
    pub fn publish_ops(&self, path: &Path, ops: &OpsFile) {
        let stamp = ops_stamp(path);
        *self.ops.lock() = Some(OpsCache { path: path.to_path_buf(), stamp, ops: Arc::new(ops.clone()) });
    }

    /// The configuration registry frames for the current overlay, enchantment order, `threshold` and `variant`,
    /// built on first use and again when `set_worldgen` or `set_enchantment_ids` (a `/reload`) installed something
    /// new. Each variant is built lazily: a join pays for its own `full` or `negotiated` list only — `full`
    /// SNBT-parses and compresses every registry entry (tens of ms), which a negotiated client never needs and
    /// must not wait for inside the configuration handshake.
    fn config_frames_for(&self, threshold: Option<usize>, negotiated: bool) -> anyhow::Result<Arc<Vec<Bytes>>> {
        let overlay = self.worldgen();
        let enchant_ids = self.enchantment_ids();
        let enchant_data = self.enchantment_data();
        let pack_registries = self.pack_synced_registries();
        let tag_overlay = self.tag_overlay();
        let mut guard = self.config_frames.lock();
        let fresh = match guard.as_mut() {
            Some(c)
                if c.threshold == threshold
                    && same_arc(&c.overlay, &overlay)
                    && same_arc(&c.enchant_ids, &enchant_ids)
                    && same_arc(&c.enchant_data, &enchant_data)
                    && same_arc(&c.pack_registries, &pack_registries)
                    && same_arc(&c.tag_overlay, &tag_overlay) =>
            {
                c
            }
            _ => {
                *guard = Some(ConfigFramesCache {
                    overlay,
                    enchant_ids,
                    enchant_data,
                    pack_registries,
                    tag_overlay,
                    threshold,
                    full: None,
                    negotiated: None,
                });
                guard.as_mut().expect("just installed")
            }
        };
        let slot = if negotiated { &mut fresh.negotiated } else { &mut fresh.full };
        if let Some(frames) = slot {
            return Ok(frames.clone());
        }
        let frames = Arc::new(config_variant(
            fresh.overlay.as_deref(),
            fresh.enchant_ids.as_deref(),
            fresh.enchant_data.as_deref(),
            fresh.pack_registries.as_deref(),
            fresh.tag_overlay.as_deref(),
            threshold,
            negotiated,
        )?);
        *slot = Some(frames.clone());
        Ok(frames)
    }

    /// Store the tick-thread receiver (called once at startup).
    pub fn with_receiver(self: &Arc<Self>, rx: crossbeam_channel::Receiver<NetEvent>) -> Arc<Self> {
        *self.inbound_rx.lock() = Some(rx);
        self.clone()
    }

    /// Take the inbound receiver for the tick thread.
    pub fn take_receiver(&self) -> Option<crossbeam_channel::Receiver<NetEvent>> {
        self.inbound_rx.lock().take()
    }

    pub fn alloc_id(&self) -> ConnId {
        self.next_conn.fetch_add(1, Ordering::Relaxed)
    }

    /// Queue a pre-framed packet for one connection.
    pub fn send_frame(&self, conn: ConnId, frame: Bytes) {
        let conns = self.conns.lock();
        if let Some(h) = conns.get(&conn) {
            h.queue_frame(&frame);
        }
    }

    /// Queue a play-state disconnect packet then close.
    pub fn disconnect_play(&self, conn: ConnId, reason: Text) {
        let conns = self.conns.lock();
        if let Some(h) = conns.get(&conn) {
            h.queue_disconnect(mc_data::packets::play::clientbound::DISCONNECT, reason);
        }
    }

    /// Queue one play-state serverbound packet for the tick thread, charging it to `gate` first
    /// ([`InGate`] — the inbound mirror of the outbound backlog).
    ///
    /// `false`: the connection's backlog is at its bound and the packet was not queued; the caller disconnects it.
    /// The packet is still dropped on a closed channel (shutdown), with the charge refunded by the event's own drop —
    /// the connection task notices via the socket close or `cancel`.
    pub(crate) fn queue_play_packet(&self, conn: ConnId, id: i32, body: Bytes, gate: &Arc<InGate>) -> bool {
        let Some(charge) = gate.charge(body.len()) else {
            return false;
        };
        let _ = self.inbound.send(NetEvent::Packet { conn, id, body, charge });
        true
    }

    pub fn handle(&self, conn: ConnId) -> Option<Arc<ConnHandle>> {
        self.conns.lock().get(&conn).cloned()
    }

    /// Start the native Bedrock UDP (RakNet + NetherNet WebRTC) & signaling listener
    /// attached to this `NetShared`. Useful for `main.rs` and `beichen-testkit` (`127.0.0.1:0`).
    pub async fn start_bedrock_listener(
        self: &Arc<Self>,
        cfg: Arc<Config>,
    ) -> anyhow::Result<bedrock_listener::RunningBedrockListener> {
        bedrock_listener::start_bedrock_listener(cfg, Arc::clone(self)).await
    }
}

/// The cached configuration packets `SynchronizeRegistriesTask` sends after the client answers `SelectKnownPacks`: a
/// `RegistryData` per synced registry, then `UpdateTags`, each framed for the connection's compression threshold.
/// `full` is for a client that does not know our packs (every entry carries its data); `negotiated` for one that
/// does (entries carry none). The bytes depend only on the registry overlay, the enchantment order, the threshold
/// and the variant, so every join with the same inputs gets the same frames, built once.
///
/// Each variant slot fills lazily (`None` until the first join needs it): `full`'s bodies SNBT-parse every registry
/// entry — tens of ms — while `negotiated` carries ids only, so the usual negotiated join must never pay for it.
/// The overlay and the enchantment order are compared by `Arc` identity: the overlay is set once at startup and
/// `/reload` installs a new enchantment list, so a new `Arc` rebuilds the frames.
/// Pack-provided overlay for one synced registry (`ids` preserves vanilla indices
/// with pack-new entries appended; `data` holds NBT payloads for pack-new and
/// pack-replaced entries sent even when `minecraft:core` is negotiated).
#[derive(Debug, Clone)]
pub struct PackSyncedRegistry {
    pub ids: Vec<String>,
    pub data: FxHashMap<String, mc_nbt::Tag>,
}

/// Map of synced registry name (e.g. `"minecraft:damage_type"`) to its pack overlay.
pub type PackSyncedRegistries = FxHashMap<String, PackSyncedRegistry>;

struct ConfigFramesCache {
    overlay: Option<Arc<mc_data::registry_set::RegistrySet>>,
    enchant_ids: Option<Arc<Vec<String>>>,
    enchant_data: Option<Arc<FxHashMap<String, mc_nbt::Tag>>>,
    pack_registries: Option<Arc<PackSyncedRegistries>>,
    tag_overlay: Option<Arc<mc_data::tags::TagOverlay>>,
    threshold: Option<usize>,
    full: Option<Arc<Vec<Bytes>>>,
    negotiated: Option<Arc<Vec<Bytes>>>,
}

/// The `ops.toml` list login reads (see [`NetShared::ops_level`]).
struct OpsCache {
    path: PathBuf,
    /// The file's stamp when `ops` was taken; `None` when the file was absent.
    stamp: Option<OpsStamp>,
    ops: Arc<OpsFile>,
}

/// `(modified, length)` of `ops.toml`: a change of either means the file was written since the list was taken.
type OpsStamp = (Option<SystemTime>, u64);

fn ops_stamp(path: &Path) -> Option<OpsStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

fn same_arc<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => Arc::ptr_eq(x, y),
        (None, None) => true,
        _ => false,
    }
}

/// `VarInt id | fields`: the body `Io::send` frames.
fn packet_body(id: i32, packet: &impl Encode) -> Vec<u8> {
    let mut body = Vec::new();
    VarInt(id).encode(&mut body);
    packet.encode(&mut body);
    body
}

/// Build the `UpdateTags` packet body shared by configuration sync and live `/reload`.
pub fn build_update_tags(
    overlay: Option<&mc_data::registry_set::RegistrySet>,
    tag_overlay: Option<&mc_data::tags::TagOverlay>,
) -> cfgpkt::UpdateTags {
    let tags = mc_data::tags::pack_registries()
        .filter(|r| !r.tags.is_empty() || tag_overlay.is_some_and(|ov| ov.registry_tags(r.name).is_some()))
        .map(|r| {
            // The biome registry's tag ids shift with the overlay
            // (pack biomes interleave), so send the merged tags.
            if r.name == "minecraft:worldgen/biome" {
                if let Some(set) = overlay {
                    let tags: Vec<(mc_protocol::Identifier, Vec<i32>)> = set
                        .biome_tags()
                        .into_iter()
                        .map(|(n, ids)| (n.parse().unwrap(), ids.into_iter().map(i32::from).collect()))
                        .collect();
                    return (r.name.parse().unwrap(), tags);
                }
            }
            if let Some(merged) = tag_overlay.and_then(|ov| ov.registry_tags(r.name)) {
                let tags: Vec<(mc_protocol::Identifier, Vec<i32>)> = merged
                    .iter()
                    .filter_map(|(n, ids)| n.parse().ok().map(|id| (id, ids.to_vec())))
                    .collect();
                return (r.name.parse().unwrap(), tags);
            }
            (
                r.name.parse().unwrap(),
                r.tags
                    .iter()
                    .map(|(n, ids)| (n.parse().unwrap(), ids.to_vec()))
                    .collect::<Vec<(mc_protocol::Identifier, Vec<i32>)>>(),
            )
        })
        .collect();
    cfgpkt::UpdateTags { tags }
}

/// Bodies of the packets `SynchronizeRegistriesTask` sends for one variant, in send order (see [`ConfigFrames`]).
fn config_registry_bodies(
    overlay: Option<&mc_data::registry_set::RegistrySet>,
    enchant_ids: Option<&Vec<String>>,
    enchant_data: Option<&FxHashMap<String, mc_nbt::Tag>>,
    pack_registries: Option<&PackSyncedRegistries>,
    tag_overlay: Option<&mc_data::tags::TagOverlay>,
    negotiated: bool,
) -> anyhow::Result<Vec<Vec<u8>>> {
    let mut bodies = Vec::with_capacity(mc_data::synced::ALL.len() + 1);
    // W11: with a datapack worldgen overlay the two terrain
    // registries (biome, dimension_type) carry the pack's entries
    // and the overlaid ids; enchantment and other pack-provided synced
    // registries carry their pack entries and replacement NBT payloads.
    for reg in mc_data::synced::ALL.iter() {
        let owned = overlay.and_then(|s| s.synced_registry(reg.name));
        let pack_reg = if reg.name == "minecraft:enchantment" || owned.is_some() {
            None
        } else {
            pack_registries.and_then(|m| m.get(reg.name))
        };
        let (dyn_ids, dyn_data): (Option<&Vec<String>>, Option<&FxHashMap<String, mc_nbt::Tag>>) =
            if reg.name == "minecraft:enchantment" {
                (enchant_ids, enchant_data)
            } else if let Some(pr) = pack_reg {
                (Some(&pr.ids), Some(&pr.data))
            } else {
                (None, None)
            };
        let count = dyn_ids
            .map(Vec::len)
            .or_else(|| owned.map(|o| o.entries.len()))
            .unwrap_or(reg.entries.len());
        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let name: &str = match dyn_ids {
                Some(ids) => ids[i].as_str(),
                None => match owned {
                    Some(o) => o.entries[i].as_str(),
                    None => reg.entries[i],
                },
            };
            // Per-entry known-pack stripping (`RegistrySynchronization.packRegistry`):
            // only entries byte-identical to `minecraft:core` may omit `data` when
            // `negotiated == true`. Pack-new and pack-replaced entries ALWAYS carry data.
            let data = if dyn_ids.is_some() || dyn_data.is_some() {
                if let Some(pack_tag) = dyn_data.and_then(|m| m.get(name)) {
                    Some(pack_tag.clone())
                } else if negotiated {
                    None
                } else {
                    let snbt = reg
                        .entries
                        .iter()
                        .position(|e| *e == name)
                        .and_then(|vi| reg.data.get(vi).copied())
                        .unwrap_or("");
                    if snbt.is_empty() {
                        None
                    } else {
                        Some(mc_nbt::snbt::parse(snbt).map_err(|e| {
                            anyhow::anyhow!("registry {} entry {} SNBT: {e}", reg.name, name)
                        })?)
                    }
                }
            } else if let Some(o) = owned {
                let from_core = o.from_vanilla_core.get(i).copied().unwrap_or(false);
                if negotiated && from_core {
                    None
                } else {
                    let snbt = o.data[i].as_str();
                    if snbt.is_empty() {
                        None
                    } else {
                        Some(mc_nbt::snbt::parse(snbt).map_err(|e| {
                            anyhow::anyhow!("registry {} entry {} SNBT: {e}", reg.name, name)
                        })?)
                    }
                }
            } else if negotiated {
                None
            } else {
                let snbt = reg.data.get(i).copied().unwrap_or("");
                if snbt.is_empty() {
                    None
                } else {
                    Some(mc_nbt::snbt::parse(snbt).map_err(|e| {
                        anyhow::anyhow!("registry {} entry {} SNBT: {e}", reg.name, name)
                    })?)
                }
            };
            entries.push(cfgpkt::RegistryEntry {
                id: name.parse().unwrap(),
                data,
            });
        }
        bodies.push(packet_body(
            cfgpkt::RegistryData::ID,
            &cfgpkt::RegistryData {
                registry: reg.name.parse().unwrap(),
                entries,
            },
        ));
    }
    // UpdateTags rides on the same task completion in vanilla.
    bodies.push(packet_body(
        cfgpkt::UpdateTags::ID,
        &build_update_tags(overlay, tag_overlay),
    ));
    Ok(bodies)
}

/// Frame each body the way `Io::send` frames a connection's packets, compressed at `threshold` as login set it.
fn frame_bodies(bodies: &[Vec<u8>], threshold: Option<usize>) -> anyhow::Result<Vec<Bytes>> {
    bodies
        .iter()
        .map(|body| {
            let mut out = Vec::with_capacity(body.len() + 16);
            codec::encode_frame_body_raw(body, threshold, &mut out);
            if out.is_empty() {
                anyhow::bail!(
                    "configuration packet ({} bytes) exceeds the vanilla frame limits",
                    body.len()
                );
            }
            Ok(Bytes::from(out))
        })
        .collect()
}


/// Build one variant's framed list the way `Io::send` frames the connection's packets, compressed at `threshold`
/// as login set it.
fn config_variant(
    overlay: Option<&mc_data::registry_set::RegistrySet>,
    enchant_ids: Option<&Vec<String>>,
    enchant_data: Option<&FxHashMap<String, mc_nbt::Tag>>,
    pack_registries: Option<&PackSyncedRegistries>,
    tag_overlay: Option<&mc_data::tags::TagOverlay>,
    threshold: Option<usize>,
    negotiated: bool,
) -> anyhow::Result<Vec<Bytes>> {
    frame_bodies(
        &config_registry_bodies(overlay, enchant_ids, enchant_data, pack_registries, tag_overlay, negotiated)?,
        threshold,
    )
}

/// Encode `id + packet` into a complete frame (compression-aware).
/// Used both by connection tasks (`threshold = None` pre-login-compression)
/// and by the tick thread for broadcasts.
pub fn frame(id: i32, packet: &impl Encode, threshold: Option<usize>) -> Bytes {
    let mut body = Vec::new();
    packet.encode(&mut body);
    let mut out = Vec::with_capacity(body.len() + 16);
    codec::encode_frame(id, &body, threshold, &mut out);
    Bytes::from(out)
}

// TickPerf: tick-thread scratch for the `ConnExt::send`/`send_shared` path
// (the per-packet `body` + `out` Vecs were the dominant tick allocation —
// hundreds of small packets per tick at 50 bots). Both buffers are cleared
// per call and never retained; connection tasks (`frame` above) keep their
// own allocation since they run on other threads.
thread_local! {
    static SEND_BODY: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(Vec::with_capacity(256));
    static SEND_OUT: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(Vec::with_capacity(256));
    /// Reusable slab for `frame_one` / `frame_fill` so shared `Bytes` frames
    /// split out of one contiguous `BytesMut` instead of allocating a fresh `Vec` per packet.
    static FRAME_SLAB: std::cell::RefCell<BytesMut> = std::cell::RefCell::new(BytesMut::with_capacity(4096));
}

#[inline]
fn freeze_from_slab(slice: &[u8]) -> Bytes {
    if slice.is_empty() {
        return Bytes::new();
    }
    FRAME_SLAB.with(|cell| {
        let mut slab = cell.borrow_mut();
        if slab.capacity() - slab.len() < slice.len() {
            slab.reserve(slice.len().max(4096));
        }
        slab.extend_from_slice(slice);
        slab.split().freeze()
    })
}

/// Build the payload with `fill`, frame it (`id` + compression), and queue
/// the complete frame on the connection — without per-packet `Vec` allocation.
pub fn send_framed(conn: &ConnHandle, id: i32, fill: impl FnOnce(&mut Vec<u8>)) {
    if conn.sink {
        return;
    }
    // Sequential (not nested) borrows: build the payload first, release the
    // body scratch, then frame. `encode_frame` has its own inner scratch.
    let body_len = SEND_BODY.with(|b| {
        let mut body = b.borrow_mut();
        body.clear();
        fill(&mut body);
        body.len()
    });
    if conn.is_bedrock() {
        let body = SEND_BODY.with(|b| Bytes::copy_from_slice(&b.borrow()));
        conn.queue_msg(OutMsg::JavaPacketForBedrock { id, body });
        return;
    }
    let threshold = conn.threshold();
    SEND_OUT.with(|o| {
        let mut out = o.borrow_mut();
        out.clear();
        out.reserve(body_len + 16);
        SEND_BODY.with(|b| {
            let body = b.borrow();
            codec::encode_frame(id, &body, threshold, &mut out);
        });
        // Slice path: a deferred frame is copied straight into the
        // connection's batch — no per-packet `Bytes` allocation.
        #[cfg(feature = "fleet-profile")]
        fleet_packets::record(id, out.len() as u64);
        conn.queue_frame_slice(&out);
    });
}

/// Frame one payload once and share the framed bytes across many viewers.
/// Every play connection uses the same server-wide compression threshold, so
/// the framed bytes are identical per viewer: one framing + one copy serves N
/// viewers instead of N framings (entity-tracker and metadata fan-out send
/// the same small packet to ~P viewers per tick; chunk packets share the
/// same way via `frame_fill`).
pub fn frame_one(id: i32, body: &[u8], threshold: Option<usize>) -> Bytes {
    SEND_OUT.with(|o| {
        let mut out = o.borrow_mut();
        out.clear();
        out.reserve(body.len() + 16);
        codec::encode_frame(id, body, threshold, &mut out);
        freeze_from_slab(&out)
    })
}

/// One-slot memo of the last framed shared body (see [`send_shared`]).
struct SharedFrame {
    id: i32,
    threshold: Option<usize>,
    /// Keeps the body allocation alive, so a pointer match can only be the same immutable bytes.
    body: Bytes,
    frame: Bytes,
}

thread_local! {
    static SHARED_FRAME: std::cell::RefCell<Option<SharedFrame>> = const { std::cell::RefCell::new(None) };
}

/// Queue a shared, already-encoded packet body on one connection: the frame
/// (`id` + length prefix + zlib above `threshold`) is built once per distinct
/// `(id, body, threshold)` and handed out as a refcount clone for every further
/// recipient. Fan-out loops (`for viewer { conn.send_shared(id, body.clone()) }`)
/// used to re-frame and re-deflate the identical body per recipient on the tick
/// thread. The memo is per thread (the tick thread does the fan-outs) and keyed
/// by `(id, threshold, body pointer, body length)`; it holds the body `Bytes`, so
/// the allocation cannot be reused for different content while the entry lives.
pub fn send_shared(conn: &ConnHandle, id: i32, body: Bytes) {
    if conn.sink {
        return;
    }
    if conn.is_bedrock() {
        conn.queue_msg(OutMsg::JavaPacketForBedrock { id, body });
        return;
    }
    let threshold = conn.threshold();
    let frame = SHARED_FRAME.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(s) = slot.as_ref()
            && s.id == id
            && s.threshold == threshold
            && s.body.len() == body.len()
            && s.body.as_ptr() == body.as_ptr()
        {
            return s.frame.clone();
        }
        let frame = frame_one(id, &body, threshold);
        *slot = Some(SharedFrame { id, threshold, body, frame: frame.clone() });
        frame
    });
    #[cfg(feature = "fleet-profile")]
    fleet_packets::record(id, frame.len() as u64);
    conn.queue_frame(&frame);
}

/// One packet fanned out to many viewers with the framed bytes built at most
/// once per distinct Java compression threshold — the scope-local analogue of
/// [`send_shared`] for the many-viewer combat loops (`for viewer { … }`).
///
/// Ownership moves, once: the caller hands its already-encoded `body` to
/// [`PacketFanout::new`] and every Java recipient shares the single lazy
/// frame, so there is no per-viewer body clone and no thread-local memo
/// lookup or frame clone per recipient (the costs `send_shared`'s callers
/// paid as `send_shared(conn, id, body.clone())`). The cache is one entry
/// keyed by the actual `conn.threshold()`: recipients grouped by threshold
/// frame once, and interleaving thresholds reframes on each switch — the
/// queued bytes are exactly `send_shared`'s in every case.
///
/// Framing is lazy: [`Self::new`] never frames, and neither do sink or
/// native-Bedrock recipients (Bedrock takes the unframed body as
/// `OutMsg::JavaPacketForBedrock`, exactly as [`send_shared`] sends it), so
/// zero Java recipients cost zero framing and zero extra allocations.
/// Java frames go through `ConnHandle::queue_frame`, preserving the
/// immediate and deferred-flush paths (and their ordering) unchanged.
/// [`send_shared`] remains the general one-off API.
pub struct PacketFanout {
    id: i32,
    body: Bytes,
    /// The one cached frame: the threshold it was framed for and its bytes.
    /// `None` until the first Java recipient needs it.
    cached: Option<(Option<usize>, Bytes)>,
}

impl PacketFanout {
    /// Hold `body` for fan-out under packet `id`. Frames nothing yet.
    pub fn new(id: i32, body: Bytes) -> Self {
        Self {
            id,
            body,
            cached: None,
        }
    }

    /// Queue this packet on `conn`, framing it first only if this
    /// connection's threshold is not the cached one. Sink connections are
    /// skipped before any framing; Bedrock connections receive the body
    /// unframed.
    pub fn send(&mut self, conn: &ConnHandle) {
        if conn.sink {
            return;
        }
        if conn.is_bedrock() {
            conn.queue_msg(OutMsg::JavaPacketForBedrock {
                id: self.id,
                body: self.body.clone(),
            });
            return;
        }
        let threshold = conn.threshold();
        if let Some((t, frame)) = &self.cached
            && *t == threshold
        {
            conn.queue_frame(frame);
            return;
        }
        let frame = frame_one(self.id, &self.body, threshold);
        conn.queue_frame(&frame);
        self.cached = Some((threshold, frame));
    }
}

/// Build the payload with `fill` into tick-thread scratch, frame it once, and
/// return the shared framed bytes — the fan-out analogue of `send_framed`.
pub fn frame_fill(
    id: i32,
    fill: impl FnOnce(&mut Vec<u8>),
    threshold: Option<usize>,
) -> Bytes {
    // Sequential (not nested) borrows: build the payload first, release the
    // body scratch, then frame. `encode_frame` has its own inner scratch.
    let body_len = SEND_BODY.with(|b| {
        let mut body = b.borrow_mut();
        body.clear();
        fill(&mut body);
        body.len()
    });
    SEND_OUT.with(|o| {
        let mut out = o.borrow_mut();
        out.clear();
        out.reserve(body_len + 16);
        SEND_BODY.with(|b| {
            let body = b.borrow();
            codec::encode_frame(id, &body, threshold, &mut out);
        });
        freeze_from_slab(&out)
    })
}

/// Queue already-framed bytes on one connection (no re-encode, no re-framing
/// — pair with `frame_one`/`frame_fill` at fan-out sites).
pub fn send_frame(conn: &ConnHandle, frame: &Bytes) {
    if conn.sink {
        return;
    }
    #[cfg(feature = "fleet-profile")]
    if let Some(id) = codec::peek_frame_packet_id(frame, conn.threshold().is_some()) {
        fleet_packets::record(id, frame.len() as u64);
    } else {
        fleet_packets::record(-1, frame.len() as u64);
    }
    conn.queue_frame(frame);
}

/// Opt-in `fleet-profile` backend S2C packet-class counters: `(packets, wire_bytes)`
/// bucketed into `[chunk, light, block, entity, other]`. Zero overhead when disabled.
#[cfg(feature = "fleet-profile")]
pub mod fleet_packets {
    use std::sync::atomic::{AtomicU64, Ordering};

    pub const CHUNK: usize = 0;
    pub const LIGHT: usize = 1;
    pub const BLOCK: usize = 2;
    pub const ENTITY: usize = 3;
    pub const OTHER: usize = 4;
    pub const COUNT: usize = 5;

    pub const NAMES: [&str; COUNT] = ["chunk", "light", "block", "entity", "other"];

    static PACKETS: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];
    static BYTES: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];

    #[inline]
    fn classify(id: i32) -> usize {
        use mc_data::packets::play::clientbound as cb;
        match id {
            cb::LEVEL_CHUNK_WITH_LIGHT => CHUNK,
            cb::LIGHT_UPDATE => LIGHT,
            cb::BLOCK_UPDATE | cb::SECTION_BLOCKS_UPDATE => BLOCK,
            cb::ADD_ENTITY
            | cb::ADD_ENTITY_MOTION
            | cb::ENTITY_POSITION_SYNC
            | cb::MOVE_ENTITY_POS
            | cb::MOVE_ENTITY_POS_ROT
            | cb::MOVE_ENTITY_ROT
            | cb::REMOVE_ENTITIES
            | cb::ROTATE_HEAD
            | cb::SET_ENTITY_DATA
            | cb::SET_ENTITY_LINK
            | cb::SET_ENTITY_MOTION
            | cb::SET_EQUIPMENT
            | cb::TELEPORT_ENTITY
            | cb::UPDATE_ATTRIBUTES => ENTITY,
            _ => OTHER,
        }
    }

    #[inline]
    pub fn record(id: i32, wire_bytes: u64) {
        let idx = classify(id);
        PACKETS[idx].fetch_add(1, Ordering::Relaxed);
        BYTES[idx].fetch_add(wire_bytes, Ordering::Relaxed);
    }

    pub fn reset() {
        for i in 0..COUNT {
            PACKETS[i].store(0, Ordering::Relaxed);
            BYTES[i].store(0, Ordering::Relaxed);
        }
    }

    pub fn snapshot() -> [(u64, u64); COUNT] {
        std::array::from_fn(|i| (PACKETS[i].load(Ordering::Relaxed), BYTES[i].load(Ordering::Relaxed)))
    }
}

/// Start the TCP accept loop on the configured bind address.
pub async fn listen(cfg: Arc<Config>, shared: Arc<NetShared>) -> anyhow::Result<()> {
    cfg.validate()?;
    let addr = cfg.bind_addr()?;
    let listener = TcpListener::bind(addr).await?;
    serve(listener, cfg, shared).await
}

/// Per-connection edge runtime handles passed from [`serve`] into connection
/// tasks (default = none for unit tests that drive [`run_connection`] directly).
#[derive(Default)]
struct EdgeState {
    online: Option<Arc<online::OnlineAuthRuntime>>,
    throttle: Option<Arc<online::ConnectionThrottle>>,
    pre_play: Option<online::PrePlaySlot>,
}

/// Accept loop on an already-bound listener — same code path as [`listen`]
/// with the bind step lifted out so callers (tests) can pick ephemeral
/// ports.
#[doc(hidden)]
pub async fn serve(
    listener: TcpListener,
    cfg: Arc<Config>,
    shared: Arc<NetShared>,
) -> anyhow::Result<()> {
    serve_with_handoff(listener, Vec::new(), None, cfg, shared).await
}

/// RAII tracker for live Java connection tasks so `quiesce_for_handoff` knows
/// deterministically when every Play task has drained and reunited its socket.
struct ActiveConnGuard(Arc<NetShared>);

impl ActiveConnGuard {
    fn enter(shared: &Arc<NetShared>) -> Self {
        shared.active_java_conns.fetch_add(1, Ordering::AcqRel);
        Self(shared.clone())
    }
}

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        if self.0.active_java_conns.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.quiesce_notify.notify_waiters();
        }
    }
}

/// Accept loop supporting zero-drop hot-restart adoption: spawns any adopted
/// live Play connections straight into Phase 4 (`run_play_loop`), reuses an
/// optional [`PrewarmedOnlineAuth`], and preserves the live `TcpListener` on
/// `shared.handoff_quiesce` so it can be handed off again on subsequent restarts.
pub async fn serve_with_handoff(
    listener: TcpListener,
    adopted: Vec<PreparedAdoptedConn>,
    prewarmed_online: Option<PrewarmedOnlineAuth>,
    cfg: Arc<Config>,
    shared: Arc<NetShared>,
) -> anyhow::Result<()> {
    cfg.validate()?;
    let online = if cfg.online_mode {
        let rt = match prewarmed_online {
            Some(p) => p.0,
            None => online::OnlineAuthRuntime::init(&cfg).await?,
        };
        tracing::info!(
            "online-mode=true: X25519 + HKDF-SHA256 ready (Mojang authentication + split AES-128/CFB8 encryption)"
        );
        Some(rt)
    } else if matches!(cfg.forwarding, Forwarding::Velocity { .. }) {
        tracing::info!("auth mode: Velocity modern forwarding (online-mode=false)");
        None
    } else {
        tracing::info!("auth mode: offline-mode (online-mode=false, forwarding=none)");
        None
    };

    let slots = ConnSlots::new(cfg.max_connections, cfg.max_connections_per_ip);
    let pre_play_slots = online::PrePlaySlots::new(
        cfg.max_pre_play_connections,
        cfg.max_pre_play_per_ip,
    );
    let throttle = online::ConnectionThrottle::new(cfg.connection_throttle_ms);
    let is_proxied = !matches!(cfg.forwarding, Forwarding::None);

    // Spawn all adopted Play connections immediately before accepting newcomers.
    for conn in adopted {
        let id = conn.handle.id;
        let addr = conn.handle.addr;
        let slot = slots.admit_adopted(addr.ip());
        let shared = shared.clone();
        let active_guard = ActiveConnGuard::enter(&shared);
        tokio::spawn(async move {
            let _guard = active_guard;
            let _slot = slot;
            let outcome = match tokio::spawn(run_adopted_play_connection(conn, shared.clone())).await {
                Ok(outcome) => outcome,
                Err(e) => Err(anyhow::anyhow!("adopted connection task failed: {e}")),
            };
            match outcome {
                Ok(ConnOutcome::Quiesced) => {
                    shared.conns.lock().remove(&id);
                }
                Ok(ConnOutcome::Ended) => {
                    shared.conns.lock().remove(&id);
                    shared.clear_session_if_idle();
                    let _ = shared.inbound.send(NetEvent::Disconnected(id));
                }
                Err(e) => {
                    tracing::debug!("adopted conn {id} ({addr}) ended: {e:#}");
                    shared.conns.lock().remove(&id);
                    shared.clear_session_if_idle();
                    let _ = shared.inbound.send(NetEvent::Disconnected(id));
                }
            }
        });
    }

    tracing::info!("listening on {}", listener.local_addr()?);
    shared.mark_listener_up();

    loop {
        tokio::select! {
            biased;
            _ = shared.handoff_quiesce.cancelled() => {
                tracing::info!("listener paused for hot-restart handoff");
                if let Ok(std_listener) = listener.into_std() {
                    *shared.quiesced_game_listener.lock() = Some(std_listener);
                }
                return Ok(());
            }
            _ = shared.cancel.cancelled() => {
                tracing::info!("listener stopped");
                return Ok(());
            }
            accept = listener.accept() => {
                match accept {
                    Ok((socket, addr)) => {
                        if let Forwarding::Velocity { trusted_proxies: Some(list), .. } = &cfg.forwarding
                            && !velocity::source_allowed(Some(list), addr.ip())
                        {
                            tracing::warn!("refusing {addr}: not in velocity trusted_proxies");
                            drop(socket);
                            continue;
                        }
                        let exempt_per_ip = is_proxied || addr.ip().to_canonical().is_loopback();
                        let Some(pre_play_slot) = pre_play_slots.admit(addr.ip(), exempt_per_ip) else {
                            tracing::warn!("refusing {addr}: pre-play connection cap reached");
                            drop(socket);
                            continue;
                        };
                        let Some(slot) = slots.admit(addr.ip()) else {
                            tracing::warn!("refusing {addr}: connection cap reached");
                            drop(pre_play_slot);
                            drop(socket);
                            continue;
                        };
                        let _ = socket.set_nodelay(true);
                        #[cfg(target_os = "linux")]
                        set_tcp_notsent_lowat(&socket, 32 * 1024);
                        let id = shared.alloc_id();
                        let cfg = cfg.clone();
                        let shared = shared.clone();
                        let edge = EdgeState {
                            online: online.clone(),
                            throttle: Some(throttle.clone()),
                            pre_play: Some(pre_play_slot),
                        };
                        let active_guard = ActiveConnGuard::enter(&shared);
                        tokio::spawn(async move {
                            let _guard = active_guard;
                            let _slot = slot;
                            // Catch any panic inline inside this single task instead of spawning
                            // a second supervisor task per connection, so cleanup always runs.
                            let outcome = match CatchUnwind(Box::pin(run_connection_with_edge(
                                socket,
                                addr,
                                id,
                                cfg,
                                shared.clone(),
                                edge,
                            )))
                            .await
                            {
                                Ok(outcome) => outcome,
                                Err(_) => Err(anyhow::anyhow!("connection task panicked")),
                            };
                            match outcome {
                                Ok(ConnOutcome::Quiesced) => {
                                    shared.conns.lock().remove(&id);
                                }
                                Ok(ConnOutcome::Ended) => {
                                    shared.conns.lock().remove(&id);
                                    shared.clear_session_if_idle();
                                    let _ = shared.inbound.send(NetEvent::Disconnected(id));
                                }
                                Err(e) => {
                                    tracing::debug!("conn {id} ({addr}) ended: {e:#}");
                                    shared.conns.lock().remove(&id);
                                    shared.clear_session_if_idle();
                                    let _ = shared.inbound.send(NetEvent::Disconnected(id));
                                }
                            }
                        });
                    }
                    Err(e) => {
                        tracing::warn!("accept failed: {e}");
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
            }
        }
    }
}

/// Admission to the game listener: at most `max_total` sockets open at once and at most `max_per_ip` per address. A
/// [`ConnSlot`] holds its place until its connection task ends.
struct ConnSlots {
    max_total: usize,
    max_per_ip: usize,
    open: Arc<Mutex<ConnCounts>>,
}

#[derive(Default)]
struct ConnCounts {
    total: usize,
    per_ip: FxHashMap<IpAddr, usize>,
}

/// One admitted connection's place in [`ConnSlots`]; dropping it frees the place.
struct ConnSlot {
    open: Arc<Mutex<ConnCounts>>,
    ip: IpAddr,
}

impl ConnSlots {
    /// A zero cap disables that cap.
    fn new(max_total: usize, max_per_ip: usize) -> Self {
        let cap = |n: usize| if n == 0 { usize::MAX } else { n };
        Self {
            max_total: cap(max_total),
            max_per_ip: cap(max_per_ip),
            open: Arc::new(Mutex::new(ConnCounts::default())),
        }
    }

    /// `None` when either cap is full. An IPv4-mapped IPv6 address counts as its IPv4.
    fn admit(&self, addr: IpAddr) -> Option<ConnSlot> {
        let ip = addr.to_canonical();
        let mut open = self.open.lock();
        if open.total >= self.max_total || open.per_ip.get(&ip).copied().unwrap_or(0) >= self.max_per_ip {
            return None;
        }
        open.total += 1;
        *open.per_ip.entry(ip).or_insert(0) += 1;
        Some(ConnSlot { open: self.open.clone(), ip })
    }

    /// Unconditionally account for an already-authenticated hot-restart adopted connection.
    fn admit_adopted(&self, addr: IpAddr) -> ConnSlot {
        let ip = addr.to_canonical();
        let mut open = self.open.lock();
        open.total += 1;
        *open.per_ip.entry(ip).or_insert(0) += 1;
        ConnSlot { open: self.open.clone(), ip }
    }
}

impl Drop for ConnSlot {
    fn drop(&mut self) {
        let mut open = self.open.lock();
        open.total -= 1;
        if let Some(n) = open.per_ip.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                open.per_ip.remove(&self.ip);
            }
        }
    }
}

/// `StringUtil.isValidPlayerName` — `[a-zA-Z0-9_]{1,16}` (the client UI
/// additionally enforces ≥ 3 chars).
pub fn valid_player_name(name: &str) -> bool {
    (1..=16).contains(&name.chars().count())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Java `UUID.nameUUIDFromBytes("OfflinePlayer:"+name)` — MD5, version 3,
/// IETF variant (`UUIDUtil.createOfflineProfile`).
pub fn offline_uuid(name: &str) -> Uuid {
    beichen_online_auth::offline_uuid(name)
}

// ---------------------------------------------------------------------------
// Connection driver
// ---------------------------------------------------------------------------

enum ConnOutcome {
    Ended,
    Quiesced,
}

enum ReaderOutcome {
    Ended,
    Quiesced(Io),
    /// Cut before reaching Play when a hot-restart quiesce began: the socket
    /// closes promptly and is never handed off (there is no Play state,
    /// profile-confirmed session or cipher stream to resume yet).
    PrePlayCut,
}

#[derive(Debug)]
enum PlayOutcome {
    Quiesced,
}

#[cfg(test)]
async fn run_connection(
    socket: TcpStream,
    addr: SocketAddr,
    id: ConnId,
    cfg: Arc<Config>,
    shared: Arc<NetShared>,
) -> anyhow::Result<()> {
    let _ = run_connection_with_edge(socket, addr, id, cfg, shared, EdgeState::default()).await?;
    Ok(())
}

/// Complete handoff quiesce for a Play-state connection: flush deferred frames,
/// drain the writer task without sending TCP FIN, reunite `(rd, wr)`, and stash
/// the [`QuiescedPlayConn`] into `shared.quiesced_conns`.
async fn finish_quiesce(
    io: Io,
    addr: SocketAddr,
    handle: &Arc<ConnHandle>,
    shared: &Arc<NetShared>,
    writer: &mut tokio::task::JoinHandle<Option<(tokio::net::tcp::OwnedWriteHalf, Option<beichen_online_auth::Aes128Cfb8Enc>)>>,
) -> anyhow::Result<ConnOutcome> {
    handle.out.flush();
    handle.queue_msg(OutMsg::Quiesce);
    let wr_res = match tokio::time::timeout(Duration::from_secs(2), &mut *writer).await {
        Ok(Ok(res)) => res,
        Ok(Err(e)) => anyhow::bail!("conn {} writer join failed: {e}", handle.id),
        Err(_) => {
            // A writer wedged on a non-reading peer must not outlive this
            // connection task: its write half would pin the FD after the
            // `ActiveConnGuard` drops and `quiesce_for_handoff` returns.
            // Abort it — a partial frame already on the wire makes the cipher
            // stream unrecoverable, so the connection ends instead of handing off.
            writer.abort();
            let _ = writer.await;
            anyhow::bail!("conn {} writer quiesce timed out", handle.id);
        }
    };
    let Some((wr, enc)) = wr_res else {
        anyhow::bail!("conn {} writer closed before quiesce", handle.id);
    };
    let tcp = io
        .rd
        .reunite(wr)
        .map_err(|e| anyhow::anyhow!("conn {} reunite TcpStream failed: {e}", handle.id))?;
    let stream = tcp
        .into_std()
        .map_err(|e| anyhow::anyhow!("conn {} into_std failed: {e}", handle.id))?;
    let quiesced = QuiescedPlayConn {
        id: handle.id,
        addr,
        stream,
        compression_threshold: handle.compression.load(Ordering::Relaxed),
        enc_cipher: enc.as_ref().map(|c| c.snapshot_state()),
        dec_cipher: io.decryptor.as_ref().map(|c| c.snapshot_state()),
        unread_decrypted: io.buf.to_vec(),
        pending_frames: io.pending.into_iter().map(|b| b.to_vec()).collect(),
        recv_play: handle.recv_play.load(Ordering::Acquire),
        sent_wire_bytes: handle.sent_wire_bytes(),
    };
    shared.quiesced_conns.lock().push(quiesced);
    Ok(ConnOutcome::Quiesced)
}

/// Resolves once a hot-restart quiesce has begun AND this connection has not
/// entered Play yet. A Play connection sets `play_entered` before its loop
/// starts, which parks this future forever: `run_play_loop` observes the same
/// token on its biased branch and returns the read half for reunification, so
/// a Play handoff is never stolen by the cut branch below. There is no await
/// point between a connection sending its Play `Join` and setting the flag, so
/// the flag can never be observed unset for a socket that already joined.
async fn pre_play_handoff_cut(shared: &Arc<NetShared>, play_entered: &Arc<AtomicBool>) {
    shared.handoff_quiesce.cancelled().await;
    if play_entered.load(Ordering::Acquire) {
        std::future::pending::<()>().await
    }
}

async fn run_connection_with_edge(
    socket: TcpStream,
    addr: SocketAddr,
    id: ConnId,
    cfg: Arc<Config>,
    shared: Arc<NetShared>,
    edge: EdgeState,
) -> anyhow::Result<ConnOutcome> {
    let (tx, rx) = mpsc::unbounded_channel::<OutMsg>();
    let handle = Arc::new(ConnHandle {
        id,
        tx: tx.clone(),
        addr,
        compression: AtomicI32::new(-1),
        closed: AtomicBool::new(false),
        terminal: AtomicBool::new(false),
        recv_play: AtomicU64::new(0),
        uuid: Mutex::new(None),
        name: Mutex::new(None),
        out: OutBatch::new(tx.clone()),
        protocol: ClientProtocol::Java777,
        sink: false,
    });
    shared.conns.lock().insert(id, handle.clone());
    let _ = shared.inbound.send(NetEvent::Connected(id));

    let (rd, wr) = socket.into_split();
    let mut writer = tokio::spawn(writer_task_inner(wr, rx, handle.clone(), None));
    let play_entered = Arc::new(AtomicBool::new(false));
    let r = tokio::select! {
        r = reader_task_with_edge(rd, id, addr, cfg, shared.clone(), handle.clone(), edge, play_entered.clone()) => r,
        // Pre-Play sockets never observe the quiesce token themselves (their
        // phases block on socket reads, keepalive sleeps or a spawn-prepare
        // reply); cut them here so they cannot delay every freeze by the
        // caller's full timeout. Play sockets disable this branch via
        // `play_entered` and are reunited by `finish_quiesce` instead.
        _ = pre_play_handoff_cut(&shared, &play_entered) => Ok(ReaderOutcome::PrePlayCut),
        // `ServerCommonPacketListenerImpl.disconnect` sends the terminal
        // packet and then closes the connection
        // (`ServerCommonPacketListenerImpl`). Once the writer
        // has flushed and shut down its half, `Connection.handleDisconnection`
        // (`Connection`) must not wait for a peer FIN. Selecting
        // the writer drops the reader future (and its read half), so a half-open socket cannot pin its FD/ConnSlot.
        _ = &mut writer => Ok(ReaderOutcome::Ended),
        _ = handle.out.0.gate.kill.cancelled() => {
            if !handle.terminal.load(Ordering::Relaxed) {
                tracing::warn!("conn {id} ({addr}): outbound backlog over {MAX_OUT_BACKLOG_BYTES} bytes, disconnecting");
                Err(anyhow::anyhow!("outbound backlog over {MAX_OUT_BACKLOG_BYTES} bytes"))
            } else {
                Ok(ReaderOutcome::Ended)
            }
        }
    };
    if let Ok(ReaderOutcome::Quiesced(io)) = r {
        return finish_quiesce(io, addr, &handle, &shared, &mut writer).await;
    }
    if matches!(r, Ok(ReaderOutcome::PrePlayCut)) {
        // Cut before Play: nothing is handed off, and no terminal frame is
        // drained into a possibly blocked socket. Aborting the writer ends
        // this task (and drops its `ActiveConnGuard`) now instead of at a
        // write-progress timeout.
        tracing::debug!("conn {id} ({addr}): closed before Play for hot-restart handoff");
        handle.closed.store(true, Ordering::Relaxed);
        writer.abort();
        let _ = writer.await;
        return Ok(ConnOutcome::Ended);
    }
    handle.closed.store(true, Ordering::Relaxed);
    // A terminal writer drains the current frame and then the Disconnect.
    // Its no-progress deadline supplies the bound, so a slow but progressing
    // client is not cut off by a total-drain timeout. A backlog cancellation
    // (terminal clear) still aborts immediately, preserving OutGate.
    if !writer.is_finished() {
        if handle.terminal.load(Ordering::Relaxed) {
            let _ = writer.await;
        } else {
            writer.abort();
            let _ = writer.await;
        }
    }
    r.map(|_| ConnOutcome::Ended)
}

/// Drive an adopted Play-state Java connection directly in Phase 4 (`run_play_loop`),
/// restoring live AES-128/CFB8 cipher halves, zlib threshold, and unread/pending buffers.
async fn run_adopted_play_connection(
    conn: PreparedAdoptedConn,
    shared: Arc<NetShared>,
) -> anyhow::Result<ConnOutcome> {
    let PreparedAdoptedConn {
        handle,
        rx,
        stream,
        enc_cipher,
        dec_cipher,
        unread_decrypted,
        pending_frames,
    } = conn;
    let id = handle.id;
    let addr = handle.addr;
    stream.set_nonblocking(true)?;
    let socket = TcpStream::from_std(stream)?;
    let _ = socket.set_nodelay(true);
    let (rd, wr) = socket.into_split();

    let initial_enc = enc_cipher.map(beichen_online_auth::Aes128Cfb8Enc::from_state);
    let mut writer = tokio::spawn(writer_task_inner(wr, rx, handle.clone(), initial_enc));

    let mut io = Io::new(rd, handle.clone()).with_read_timeout(shared.read_timeout());
    if let Some(t) = handle.threshold() {
        io.decoder.set_threshold(t);
    }
    io.decryptor = dec_cipher.map(beichen_online_auth::Aes128Cfb8Dec::from_state);
    if !unread_decrypted.is_empty() {
        io.buf.extend_from_slice(&unread_decrypted);
    }
    for frame in pending_frames {
        io.pending.push_back(BytesMut::from(&frame[..]));
    }

    let r = tokio::select! {
        r = async {
            match run_play_loop(&mut io, id, &shared).await? {
                PlayOutcome::Quiesced => Ok(ReaderOutcome::Quiesced(io)),
            }
        } => r,
        _ = &mut writer => Ok(ReaderOutcome::Ended),
        _ = handle.out.0.gate.kill.cancelled() => {
            if !handle.terminal.load(Ordering::Relaxed) {
                tracing::warn!("adopted conn {id} ({addr}): outbound backlog over {MAX_OUT_BACKLOG_BYTES} bytes, disconnecting");
                Err(anyhow::anyhow!("outbound backlog over {MAX_OUT_BACKLOG_BYTES} bytes"))
            } else {
                Ok(ReaderOutcome::Ended)
            }
        }
    };
    if let Ok(ReaderOutcome::Quiesced(io)) = r {
        return finish_quiesce(io, addr, &handle, &shared, &mut writer).await;
    }
    handle.closed.store(true, Ordering::Relaxed);
    if !writer.is_finished() {
        if handle.terminal.load(Ordering::Relaxed) {
            let _ = writer.await;
        } else {
            writer.abort();
            let _ = writer.await;
        }
    }
    r.map(|_| ConnOutcome::Ended)
}

/// Inline `catch_unwind` future adapter so each accepted connection uses one
/// Tokio task instead of a connection task plus an outer supervisor task.
struct CatchUnwind<F>(Pin<Box<F>>);

impl<F: Future> Future for CatchUnwind<F> {
    type Output = Result<F::Output, Box<dyn std::any::Any + Send>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.0.as_mut().poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(out)) => Poll::Ready(Ok(out)),
            Err(payload) => Poll::Ready(Err(payload)),
        }
    }
}

/// Write one complete buffer, bounding only the gaps between successful
/// writes. Vanilla queues writes without a timeout (`Connection`);
/// this no-progress guard exists so a dead peer cannot pin a task forever,
/// while a slow peer that keeps draining the socket is allowed to finish.
#[cfg(test)]
async fn write_with_no_progress<W: AsyncWrite + Unpin>(
    wr: &mut W,
    bytes: &[u8],
) -> std::io::Result<()> {
    let sleep = tokio::time::sleep(WRITE_TIMEOUT);
    tokio::pin!(sleep);
    write_with_no_progress_reusing(wr, bytes, &mut sleep).await
}

/// Zero-timer-wheel fast path for [`write_with_no_progress`]: tries a direct
/// non-blocking `poll_write` first and only touches `Instant::now()` / Tokio's
/// timer wheel (`sleep`) when the socket actually returns `Poll::Pending`.
async fn write_with_no_progress_reusing<W: AsyncWrite + Unpin>(
    wr: &mut W,
    bytes: &[u8],
    sleep: &mut Pin<&mut tokio::time::Sleep>,
) -> std::io::Result<()> {
    let mut written = 0;
    while written < bytes.len() {
        let mut armed = false;
        let res = std::future::poll_fn(|cx| {
            match Pin::new(&mut *wr).poll_write(cx, &bytes[written..]) {
                Poll::Ready(r) => Poll::Ready(Ok(r)),
                Poll::Pending => {
                    if !armed {
                        sleep.as_mut().reset(tokio::time::Instant::now() + WRITE_TIMEOUT);
                        armed = true;
                    }
                    match sleep.as_mut().poll(cx) {
                        Poll::Ready(()) => Poll::Ready(Err(())),
                        Poll::Pending => Poll::Pending,
                    }
                }
            }
        })
        .await;
        match res {
            Ok(Ok(0)) => {
                return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, "zero-byte write"));
            }
            Ok(Ok(n)) => {
                written += n;
            }
            Ok(Err(error)) => return Err(error),
            Err(()) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "no socket write progress",
                ));
            }
        }
    }
    Ok(())
}

/// Frames the writer takes off its channel per vectored write (also the `IoSlice` array length on its stack).
#[cfg(target_os = "linux")]
fn set_tcp_notsent_lowat(socket: &tokio::net::TcpStream, bytes: i32) {
    use std::os::fd::AsRawFd;
    const IPPROTO_TCP: i32 = 6;
    const TCP_NOTSENT_LOWAT: i32 = 25;
    unsafe extern "C" {
        fn setsockopt(
            sockfd: i32,
            level: i32,
            optname: i32,
            optval: *const std::ffi::c_void,
            optlen: u32,
        ) -> i32;
    }
    // SAFETY: valid owned TCP socket FD, `bytes` is a properly aligned `i32`.
    unsafe {
        let _ = setsockopt(
            socket.as_raw_fd(),
            IPPROTO_TCP,
            TCP_NOTSENT_LOWAT,
            (&raw const bytes).cast::<std::ffi::c_void>(),
            std::mem::size_of::<i32>() as u32,
        );
    }
}

const WRITER_COALESCE_FRAMES: usize = 64;
/// Queued bytes after which the writer stops adding frames to one vectored write. A frame already taken is
/// always written whole, so one very large frame still goes out alone; the bound keeps a burst from delaying
/// the backlog refund and the kill check for long.
const WRITER_COALESCE_BYTES: usize = 256 * 1024;

/// [`write_with_no_progress_reusing`] for several frames at once: `write_vectored` hands the kernel the whole
/// list in one syscall without touching Tokio's timer wheel unless the socket blocks (`Poll::Pending`).
async fn write_vectored_with_no_progress_reusing<W: AsyncWrite + Unpin>(
    wr: &mut W,
    frames: &[Bytes],
    sleep: &mut Pin<&mut tokio::time::Sleep>,
) -> std::io::Result<()> {
    let mut idx = 0;
    let mut off = 0;
    while idx < frames.len() {
        if frames[idx].len() == off {
            idx += 1;
            off = 0;
            continue;
        }
        let mut iov = [std::io::IoSlice::new(&[]); WRITER_COALESCE_FRAMES];
        let mut n = 0;
        for (k, frame) in frames[idx..].iter().take(WRITER_COALESCE_FRAMES).enumerate() {
            iov[k] = std::io::IoSlice::new(if k == 0 { &frame[off..] } else { &frame[..] });
            n += 1;
        }
        let mut armed = false;
        let res = std::future::poll_fn(|cx| {
            match Pin::new(&mut *wr).poll_write_vectored(cx, &iov[..n]) {
                Poll::Ready(r) => Poll::Ready(Ok(r)),
                Poll::Pending => {
                    if !armed {
                        sleep.as_mut().reset(tokio::time::Instant::now() + WRITE_TIMEOUT);
                        armed = true;
                    }
                    match sleep.as_mut().poll(cx) {
                        Poll::Ready(()) => Poll::Ready(Err(())),
                        Poll::Pending => Poll::Pending,
                    }
                }
            }
        })
        .await;
        match res {
            Ok(Ok(0)) => {
                return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, "zero-byte write"));
            }
            Ok(Ok(mut written)) => {
                while written > 0 {
                    let left = frames[idx].len() - off;
                    if written >= left {
                        written -= left;
                        idx += 1;
                        off = 0;
                    } else {
                        off += written;
                        written = 0;
                    }
                }
            }
            Ok(Err(error)) => return Err(error),
            Err(()) => {
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "no socket write progress"));
            }
        }
    }
    Ok(())
}

/// Per-worker-thread ciphertext scratch buffer for online-mode connections:
/// eliminates global mutex contention at 50-200+ players while keeping `0 B` idle
/// per-connection retention (the `Vec` is moved out across `.await` and returned after).
const ENC_BUF_RETAIN_CAP: usize = 32 * 1024;
thread_local! {
    static TL_ENC_BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[inline]
fn take_enc_buf(len: usize) -> Vec<u8> {
    let mut buf = TL_ENC_BUF.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    buf.resize(len, 0);
    buf
}

#[inline]
fn return_enc_buf(mut buf: Vec<u8>) {
    buf.clear();
    if buf.capacity() > ENC_BUF_RETAIN_CAP {
        buf.shrink_to(ENC_BUF_RETAIN_CAP);
    }
    TL_ENC_BUF.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.capacity() < buf.capacity() {
            *slot = buf;
        }
    });
}

#[cfg(test)]
async fn writer_task<W>(
    wr: W,
    rx: mpsc::UnboundedReceiver<OutMsg>,
    handle: Arc<ConnHandle>,
) where
    W: AsyncWrite + Unpin,
{
    let _ = writer_task_inner(wr, rx, handle, None).await;
}

async fn writer_task_inner<W>(
    mut wr: W,
    mut rx: mpsc::UnboundedReceiver<OutMsg>,
    handle: Arc<ConnHandle>,
    initial_enc: Option<beichen_online_auth::Aes128Cfb8Enc>,
) -> Option<(W, Option<beichen_online_auth::Aes128Cfb8Enc>)>
where
    W: AsyncWrite + Unpin,
{
    let gate = &handle.out.0.gate;
    // Coalescing scratch: only touched when a burst is waiting, so a connection that never has two messages
    // queued at once never allocates it.
    let mut burst: Vec<Bytes> = Vec::new();
    // Optional AES-128/CFB8 encryptor, restored from `initial_enc` on adopted
    // handoff connections (`None` for fresh connections); ciphertext scratch is
    // checked out from the thread-local pool only during an active write
    // (`0 B` idle per connection, shared broadcast `Bytes` never mutated).
    let mut enc: Option<beichen_online_auth::Aes128Cfb8Enc> = initial_enc;
    let write_sleep = tokio::time::sleep(WRITE_TIMEOUT);
    tokio::pin!(write_sleep);
    loop {
        let msg = match rx.recv().await {
            Some(msg) => msg,
            None => break,
        };
        let mut control_msg = None;
        match msg {
            OutMsg::Frame(frame) => {
                // Take whatever is already queued behind this frame (a chunk burst, the tick's batch plus the
                // big frames sent right after it) so it goes out in one write instead of one
                // syscall per message. Channel order is the wire order; any non-frame message
                // (`EnableEncryption`, `Disconnect`, `Close`) ends the drain and is handled
                // after the frames before it, preserving exact plaintext->ciphertext boundaries.
                let mut next = None;
                let mut queued_bytes = frame.len();
                match rx.try_recv() {
                    Ok(OutMsg::Frame(second)) => {
                        burst.clear();
                        burst.push(frame);
                        queued_bytes += second.len();
                        burst.push(second);
                        while burst.len() < WRITER_COALESCE_FRAMES && queued_bytes < WRITER_COALESCE_BYTES {
                            match rx.try_recv() {
                                Ok(OutMsg::Frame(more)) => {
                                    queued_bytes += more.len();
                                    burst.push(more);
                                }
                                Ok(other) => {
                                    control_msg = Some(other);
                                    break;
                                }
                                Err(_) => break,
                            }
                        }
                    }
                    Ok(other) => {
                        control_msg = Some(other);
                        next = Some(frame);
                    }
                    Err(_) => next = Some(frame),
                }
                if gate.kill.is_cancelled() && !handle.terminal.load(Ordering::Relaxed) {
                    gate.queued.fetch_sub(queued_bytes, Ordering::Relaxed);
                    burst.clear();
                    break;
                }
                #[cfg(feature = "fleet-profile")]
                let wave_wstart = wave_enabled().then(std::time::Instant::now);
                let complete = if let Some(cipher) = enc.as_mut() {
                    // Encrypt directly into pooled scratch (zero mutation of shared `Bytes`,
                    // single coalesced write syscall, zero idle per-connection retention).
                    let mut enc_buf = take_enc_buf(queued_bytes);
                    match &next {
                        Some(frame) => {
                            beichen_online_auth::encrypt_cfb8_b2b(cipher, frame, &mut enc_buf);
                        }
                        None => {
                            let mut off = 0;
                            for f in &burst {
                                let end = off + f.len();
                                beichen_online_auth::encrypt_cfb8_b2b(cipher, f, &mut enc_buf[off..end]);
                                off = end;
                            }
                        }
                    }
                    let ok = write_with_no_progress_reusing(&mut wr, &enc_buf, &mut write_sleep).await.is_ok();
                    return_enc_buf(enc_buf);
                    ok
                } else {
                    match &next {
                        Some(frame) => write_with_no_progress_reusing(&mut wr, frame, &mut write_sleep).await.is_ok(),
                        None => write_vectored_with_no_progress_reusing(&mut wr, &burst, &mut write_sleep).await.is_ok(),
                    }
                };
                #[cfg(feature = "fleet-profile")]
                if let Some(wave_start) = wave_wstart {
                    wave_record_writer_batch(wave_start, queued_bytes as u64, complete);
                }
                gate.queued.fetch_sub(queued_bytes, Ordering::Relaxed);
                burst.clear();
                if !complete {
                    // A partial frame is already on the wire. Close now;
                    // appending Disconnect would make it undecodable.
                    break;
                }
                if gate.kill.is_cancelled() && !handle.terminal.load(Ordering::Relaxed) {
                    break;
                }
                // A control/terminal message keeps its channel order behind every
                // frame queued before it (for example `login::Hello` before
                // `EnableEncryption`, or `Login` before a join-time guest kick).
            }
            other => control_msg = Some(other),
        }
        match control_msg {
            None => {}
            Some(OutMsg::EnableEncryption { key, iv }) => {
                enc = Some(beichen_online_auth::new_encryptor_with_iv(&key, &iv));
            }
            Some(OutMsg::Disconnect { packet_id, reason }) => {
                let mut body = Vec::new();
                reason.encode(&mut body);
                let mut out = Vec::new();
                codec::encode_frame(packet_id, &body, handle.threshold(), &mut out);
                if let Some(cipher) = enc.as_mut() {
                    beichen_online_auth::encrypt_cfb8(cipher, &mut out);
                }
                let _ = write_with_no_progress_reusing(&mut wr, &out, &mut write_sleep).await;
                break;
            }
            Some(OutMsg::Close) => break,
            Some(OutMsg::Quiesce) => {
                // Drain frames already queued behind the marker (the tick
                // thread's final flush can land just after `Quiesce` was
                // queued): channel order puts them after every pre-quiesce
                // frame, and dropping them would silently lose packets the
                // tick thread already accounted as sent. Bounded like the
                // coalescing drain; the writer then returns BEFORE
                // `wr.shutdown()` so no TCP FIN is sent to the client.
                let mut behind: Vec<Bytes> = Vec::new();
                let mut behind_bytes = 0usize;
                while behind_bytes < WRITER_COALESCE_BYTES {
                    match rx.try_recv() {
                        Ok(OutMsg::Frame(f)) => {
                            behind_bytes += f.len();
                            behind.push(f);
                        }
                        _ => break,
                    }
                }
                if !behind.is_empty() {
                    let ok = if let Some(cipher) = enc.as_mut() {
                        let mut enc_buf = take_enc_buf(behind_bytes);
                        let mut off = 0;
                        for f in &behind {
                            let end = off + f.len();
                            beichen_online_auth::encrypt_cfb8_b2b(cipher, f, &mut enc_buf[off..end]);
                            off = end;
                        }
                        let ok = write_with_no_progress_reusing(&mut wr, &enc_buf, &mut write_sleep).await.is_ok();
                        return_enc_buf(enc_buf);
                        ok
                    } else {
                        write_vectored_with_no_progress_reusing(&mut wr, &behind, &mut write_sleep).await.is_ok()
                    };
                    gate.queued.fetch_sub(behind_bytes, Ordering::Relaxed);
                    if !ok {
                        // Partial frame on the wire: the stream is unrecoverable.
                        break;
                    }
                }
                return Some((wr, enc));
            }
            // `Frame` never reaches here: the drain only parks non-frame messages.
            // Bedrock messages are only sent to Bedrock encoder tasks, never Java TCP writers.
            Some(OutMsg::Frame(_) | OutMsg::JavaPacketForBedrock { .. } | OutMsg::BedrockNative(_)) => {}
        }
    }
    let _ = tokio::time::timeout(WRITE_TIMEOUT, wr.shutdown()).await;
    None
}

/// Reader + connection state machine.
#[cfg(test)]
async fn reader_task(
    rd: tokio::net::tcp::OwnedReadHalf,
    id: ConnId,
    addr: SocketAddr,
    cfg: Arc<Config>,
    shared: Arc<NetShared>,
    handle: Arc<ConnHandle>,
) -> anyhow::Result<()> {
    let _ = reader_task_with_edge(
        rd,
        id,
        addr,
        cfg,
        shared,
        handle,
        EdgeState::default(),
        Arc::new(AtomicBool::new(false)),
    )
    .await?;
    Ok(())
}

async fn reader_task_with_edge(
    rd: tokio::net::tcp::OwnedReadHalf,
    id: ConnId,
    addr: SocketAddr,
    cfg: Arc<Config>,
    shared: Arc<NetShared>,
    handle: Arc<ConnHandle>,
    edge: EdgeState,
    play_entered: Arc<AtomicBool>,
) -> anyhow::Result<ReaderOutcome> {
    let mut io = Io::new(rd, handle.clone()).with_read_timeout(shared.read_timeout());
    io.play_entered = play_entered;
    io.decoder.set_max_frame_length(MAX_PRE_PLAY_FRAME_LENGTH);

    // ---- handshake ----
    let f = tokio::time::timeout(HANDSHAKE_TIMEOUT, next_pre_play(&mut io))
        .await
        .map_err(|_| anyhow::anyhow!("handshake not finished within {HANDSHAKE_TIMEOUT:?}"))??;
    let id0 = io.frame_id(&f)?;
    let intention = match handshake::ServerboundHandshake::decode(id0, io.body(&f))? {
        handshake::ServerboundHandshake::Intention(p) => p,
    };
    match intention.intention {
        handshake::Intention::INTENT_STATUS => {
            Box::pin(run_status(&mut io, &cfg, &shared)).await?;
            return Ok(ReaderOutcome::Ended);
        }
        handshake::Intention::INTENT_TRANSFER => anyhow::bail!("transfers not supported"),
        handshake::Intention::INTENT_LOGIN => {}
        other => anyhow::bail!("unknown intent {other}"),
    }

    // Per-IP login cooldown (`connection_throttle_ms`): applies only to standalone
    // non-loopback login attempts (never status pings, loopback, or proxy traffic).
    let exempt_throttle = !matches!(cfg.forwarding, Forwarding::None)
        || addr.ip().to_canonical().is_loopback();
    if !exempt_throttle
        && let Some(throttle) = edge.throttle.as_ref()
        && !throttle.admit(addr.ip(), std::time::Instant::now())
    {
        io.disconnect_login("Connection throttled! Please wait before reconnecting.");
        anyhow::bail!("login throttled for {}", addr.ip());
    }

    // `ServerHandshakePacketListenerImpl.beginLogin`
    // (`ServerHandshakePacketListenerImpl`): a login intention whose
    // declared protocol differs from ours gets a login-state disconnect and the
    // connection closes — the server never speaks its own protocol to an older
    // client. Skipping this check makes the client parse our frames with its
    // own version's layout, which is exactly the `play.teams` "Missing
    // characters in string, found size is 39 expected size was 62" a 26.1
    // client produced against a 26.2 server. The 26.3 wire differs from 26.2
    // in ways a stray 776 client cannot survive (VecDelta move packets,
    // PositionPath sync, Punch vs Swing).
    // Status intentions are NOT gated: vanilla answers them with the real
    // version so the client can report "Incompatible client! Please use 26.3".
    if intention.protocol_version != mc_data::PROTOCOL_VERSION {
        io.disconnect_login_json(incompatible_client_reason(intention.protocol_version));
        anyhow::bail!(
            "client protocol {} != {}",
            intention.protocol_version,
            mc_data::PROTOCOL_VERSION
        );
    }

    // ---- login ----
    // Lift the 64 KiB handshake/status cap for login (Velocity forwarding
    // payloads carry signed skin properties) and subsequent phases.
    io.decoder.reset_max_frame_length();
    let session_id = shared.session_id();
    let access = shared.access();
    let profile = Box::pin(run_login_with_online(
        &mut io,
        id,
        addr,
        &cfg,
        &handle,
        session_id,
        &access,
        &shared,
        edge.online.as_deref(),
    ))
    .await?;
    // Login is authenticated and acknowledged — release the unauthenticated
    // pre-play slot before entering configuration and play.
    drop(edge.pre_play);
    if let Some(h) = shared.handle(id) {
        *h.name.lock() = Some(profile.name.clone());
        *h.uuid.lock() = Some(profile.uuid);
    }

    // ---- configuration → play ----
    let handshake = Handshake {
        host: intention.host_name,
        port: intention.port,
        protocol_version: intention.protocol_version,
    };
    match run_configuration(&mut io, id, cfg, shared, profile, handshake).await? {
        PlayOutcome::Quiesced => Ok(ReaderOutcome::Quiesced(io)),
    }
}

/// Bundles the read half, frame decoder and pending-frame queue for a
/// connection task.
struct Io {
    rd: tokio::net::tcp::OwnedReadHalf,
    handle: Arc<ConnHandle>,
    decoder: FrameDecoder,
    buf: BytesMut,
    pending: VecDeque<BytesMut>,
    decryptor: Option<beichen_online_auth::Aes128Cfb8Dec>,
    last_read_progress: tokio::time::Instant,
    /// Socket silence that ends the connection (vanilla's 30 s unless the server overrode it).
    read_timeout: Duration,
    /// Lazily allocated reusable sleep for `read_buf_progress` (zero timer-wheel
    /// allocations when socket bytes are already ready).
    read_sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    /// Set when this connection enters Play (`run_play_loop`). The outer
    /// connection task shares this flag to tell a pre-Play socket (cut
    /// promptly on handoff quiesce) from a Play socket (reunite its stream).
    play_entered: Arc<AtomicBool>,
}

impl Io {
    fn new(rd: tokio::net::tcp::OwnedReadHalf, handle: Arc<ConnHandle>) -> Self {
        Self {
            rd,
            handle,
            decoder: FrameDecoder::new(),
            buf: BytesMut::with_capacity(8192),
            pending: VecDeque::new(),
            decryptor: None,
            last_read_progress: tokio::time::Instant::now(),
            read_timeout: PRE_PLAY_READ_TIMEOUT,
            read_sleep: None,
            play_entered: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Enable 26.4 split-key / split-IV AES-128/CFB8 encryption in both
    /// directions immediately after `OptionsApplied`: decrypts any
    /// already-buffered pipelined bytes in `self.buf` and queues
    /// `OutMsg::EnableEncryption` on the writer channel before any subsequent
    /// outbound frame.
    fn enable_encryption_split(
        &mut self,
        enc_key: [u8; 16],
        enc_iv: [u8; 16],
        dec_key: [u8; 16],
        dec_iv: [u8; 16],
    ) {
        debug_assert!(
            self.pending.is_empty(),
            "enable_encryption_split called with unread decoded frames"
        );
        let mut dec = beichen_online_auth::new_decryptor_with_iv(&dec_key, &dec_iv);
        if !self.buf.is_empty() {
            beichen_online_auth::decrypt_cfb8(&mut dec, &mut self.buf);
        }
        self.decryptor = Some(dec);
        self.handle
            .queue_msg(OutMsg::EnableEncryption { key: enc_key, iv: enc_iv });
    }

    /// This connection's read deadline; [`NetShared::read_timeout`] carries the server's.
    fn with_read_timeout(mut self, read_timeout: Duration) -> Self {
        self.read_timeout = read_timeout;
        self
    }

    /// Next decompressed frame body (packet id + payload).
    ///
    /// Decodes one frame at a time so protocol/compression threshold switches
    /// take effect before any pipelined subsequent frame in `self.buf` is parsed.
    async fn next(&mut self) -> anyhow::Result<BytesMut> {
        loop {
            if let Some(f) = self.pending.pop_front() {
                return Ok(f);
            }
            if let Some(f) = self.decoder.decode_one(&mut self.buf)? {
                if self.buf.is_empty() && self.buf.capacity() > 32 * 1024 {
                    self.buf = BytesMut::with_capacity(8192);
                }
                return Ok(f);
            }
            if self.read_buf_progress().await? == 0 {
                anyhow::bail!("connection closed");
            }
        }
    }

    /// One raw socket read under Netty's idle deadline. `ReadTimeoutHandler`
    /// sits before the splitter (`Connection`), so every byte
    /// received resets the deadline even when the frame is incomplete.
    async fn read_buf_progress(&mut self) -> anyhow::Result<usize> {
        if self.buf.is_empty() && self.buf.capacity() > 32 * 1024 {
            self.buf = BytesMut::with_capacity(8192);
        }
        if self.buf.capacity() - self.buf.len() < 1024 {
            self.buf.reserve(4096);
        }
        let before = self.buf.len();
        // Fast path: drain already-buffered kernel bytes without touching Tokio's timer wheel.
        match self.rd.try_read_buf(&mut self.buf) {
            Ok(0) => anyhow::bail!("connection closed"),
            Ok(read) => {
                if let Some(dec) = self.decryptor.as_mut() {
                    beichen_online_auth::decrypt_cfb8(dec, &mut self.buf[before..before + read]);
                }
                self.last_read_progress = tokio::time::Instant::now();
                return Ok(read);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => anyhow::bail!("read: {error}"),
        }

        let deadline = self.last_read_progress + self.read_timeout;
        let sleep = self
            .read_sleep
            .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(deadline)));
        sleep.as_mut().reset(deadline);

        tokio::select! {
            biased;
            res = self.rd.read_buf(&mut self.buf) => {
                match res {
                    Ok(0) => anyhow::bail!("connection closed"),
                    Ok(read) => {
                        if read > 0 {
                            if let Some(dec) = self.decryptor.as_mut() {
                                beichen_online_auth::decrypt_cfb8(dec, &mut self.buf[before..before + read]);
                            }
                            self.last_read_progress = tokio::time::Instant::now();
                        }
                        Ok(read)
                    }
                    Err(error) => anyhow::bail!("read: {error}"),
                }
            }
            _ = sleep.as_mut() => {
                // Netty's `ReadTimeoutHandler` expiry closes the channel without a packet (`Connection`).
                anyhow::bail!("no socket read progress for {:?}", self.read_timeout);
            }
        }
    }

    /// Read available socket data, decoding at most one frame into `pending`
    /// (checking already-buffered bytes first so pipelined frames aren't starved
    /// and compression threshold changes still apply per-frame).
    async fn poll(&mut self, timeout: Duration) -> anyhow::Result<()> {
        if !self.pending.is_empty() {
            return Ok(());
        }
        if let Some(f) = self.decoder.decode_one(&mut self.buf)? {
            self.pending.push_back(f);
            return Ok(());
        }
        let before = self.buf.len();
        match tokio::time::timeout(timeout, self.rd.read_buf(&mut self.buf)).await {
            Err(_) => return Ok(()), // idle tick
            Ok(Ok(0)) => anyhow::bail!("connection closed"),
            Ok(Ok(read)) => {
                if read > 0 {
                    if let Some(dec) = self.decryptor.as_mut() {
                        beichen_online_auth::decrypt_cfb8(dec, &mut self.buf[before..before + read]);
                    }
                    self.last_read_progress = tokio::time::Instant::now();
                }
            }
            Ok(Err(e)) => anyhow::bail!("read: {e}"),
        }
        if let Some(f) = self.decoder.decode_one(&mut self.buf)? {
            self.pending.push_back(f);
        }
        Ok(())
    }

    fn frame_id(&self, frame: &[u8]) -> anyhow::Result<i32> {
        let mut r = frame;
        Ok(VarInt::decode(&mut r)?.0)
    }

    fn body<'a>(&self, frame: &'a [u8]) -> &'a [u8] {
        let mut r = frame;
        match VarInt::decode(&mut r) {
            Ok(_) => &frame[frame.len() - r.len()..],
            Err(_) => &[],
        }
    }

    /// Encode + queue a packet; compression uses the decoder's compressor.
    fn send(&mut self, id: i32, packet: &impl Encode) {
        let mut body = Vec::new();
        VarInt(id).encode(&mut body);
        packet.encode(&mut body);
        let mut out = Vec::with_capacity(body.len() + 16);
        let _ = self.decoder.encode(&body, &mut out);
        self.handle.queue_frame(&Bytes::from(out));
    }

    fn disconnect(&self, packet_id: i32, reason: Text) {
        self.handle.queue_disconnect(packet_id, reason);
    }

    /// Login-state disconnect (`ClientboundLoginDisconnectPacket` = JSON
    /// component, not NBT — `ClientboundLoginDisconnectPacket.write` uses
    /// `ComponentSerialization.lenientJson`).
    fn disconnect_login(&mut self, reason: &str) {
        let json = serde_json::json!({ "text": reason }).to_string();
        self.disconnect_login_json(json);
    }

    /// Login-state disconnect carrying an already-serialized JSON component
    /// (vanilla sends translatables here, not literals).
    fn disconnect_login_json(&mut self, json: String) {
        self.send(
            mc_data::packets::login::clientbound::LOGIN_DISCONNECT,
            &login::LoginDisconnect { reason_json: json },
        );
        self.handle.queue_msg(OutMsg::Close);
    }
}

/// The next frame. A silent socket ends at Netty's 30 s `ReadTimeoutHandler` (`ServerConnectionListener`,
/// `Connection`), a deadline that lives in [`Io::read_buf_progress`] and resets on every raw read, matching
/// Netty's pre-splitter handler. `Connection.exceptionCaught` calls `disconnect(Component)` for the resulting
/// `TimeoutException` (`Connection`), which only closes the channel and records the reason
/// (`Connection`): the connection closes without any packet in every phase. The timeout packets vanilla
/// does send come from the keepalive (`ServerCommonPacketListenerImpl, 118-130`) and the slow-login tick
/// (`ServerLoginPacketListenerImpl`), each handled by its own caller. Login, configuration and play read
/// with [`Io::next`] directly.
async fn next_pre_play(io: &mut Io) -> anyhow::Result<BytesMut> {
    io.next().await
}

/// Total time a connection may spend in login, from its Hello to `LoginAcknowledged`. Vanilla's login listener gives up
/// after `MAX_TICKS_BEFORE_LOGIN = 600` ticks, which is 30 s (`ServerLoginPacketListenerImpl, 72-82`,
/// `"multiplayer.disconnect.slow_login"`). The clock runs across every frame, not per frame.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);

/// Queue vanilla's total-login-deadline refusal. Status has no disconnect
/// packet, but login does (`ServerLoginPacketListenerImpl`).
fn queue_slow_login_disconnect(io: &mut Io) {
    io.disconnect_login_json(serde_json::json!({ "translate": "multiplayer.disconnect.slow_login" }).to_string());
}

/// The next login-state frame, which must arrive before `deadline` (see [`LOGIN_TIMEOUT`]). Past it the client is told
/// `multiplayer.disconnect.slow_login` (`ServerLoginPacketListenerImpl`) and the connection ends.
async fn next_login_frame(io: &mut Io, deadline: std::time::Instant) -> anyhow::Result<BytesMut> {
    match tokio::time::timeout_at(deadline.into(), io.next()).await {
        Ok(frame) => frame,
        Err(_) => {
            queue_slow_login_disconnect(io);
            anyhow::bail!("login not finished within {LOGIN_TIMEOUT:?}")
        }
    }
}

/// Serverbound packet rate of one play connection, counted the way vanilla's `Connection` counts it: a per-second count
/// averaged with `Mth.lerp(0.75, count, average)` once per second (`Connection.tickSecond`, `Connection`).
/// The average is checked on every packet, so a flood is cut off inside the second, not at its end.
struct PacketRate {
    second_start: std::time::Instant,
    count: u32,
    average: f32,
}

impl PacketRate {
    fn new(now: std::time::Instant) -> Self {
        Self { second_start: now, count: 0, average: 0.0 }
    }

    /// Count one packet received at `now`. `false` when the connection is over [`MAX_PLAY_PACKETS_PER_SECOND`].
    fn admit(&mut self, now: std::time::Instant) -> bool {
        let secs = now.duration_since(self.second_start).as_secs();
        if secs > 0 {
            self.second_start += Duration::from_secs(secs);
            // One `tickSecond` per elapsed second; idle seconds count as zero packets and decay the average.
            for _ in 0..secs.min(64) {
                self.average = 0.25 * self.count as f32 + 0.75 * self.average;
                self.count = 0;
            }
        }
        self.count += 1;
        0.25 * self.count as f32 + 0.75 * self.average <= MAX_PLAY_PACKETS_PER_SECOND
    }
}

/// `ServerHandshakePacketListenerImpl.beginLogin`'s disconnect reason for a
/// client whose declared protocol is not ours: `multiplayer.disconnect
/// .outdated_client` below protocol 754, else `multiplayer.disconnect
/// .incompatible`, each with the current version name as its only argument —
/// both render "Incompatible client! Please use 26.3" (`en_us.json`).
///
/// Serialized shape verified against the oracle: a 775 handshake gets
/// `{"translate":"multiplayer.disconnect.incompatible","with":["26.3"]}`.
fn incompatible_client_reason(protocol_version: i32) -> String {
    let key = if protocol_version < 754 {
        "multiplayer.disconnect.outdated_client"
    } else {
        "multiplayer.disconnect.incompatible"
    };
    serde_json::json!({ "translate": key, "with": [mc_data::GAME_VERSION] }).to_string()
}

// ---------------------------------------------------------------------------
// STATUS
// ---------------------------------------------------------------------------

async fn run_status(io: &mut Io, cfg: &Config, shared: &NetShared) -> anyhow::Result<()> {
    // `ServerStatusPacketListenerImpl.handleStatusRequest`: one answer per connection; a second request ends it.
    let status_deadline = tokio::time::Instant::now() + STATUS_TIMEOUT;
    let mut answered = false;
    loop {
        let f = tokio::time::timeout_at(status_deadline, next_pre_play(io))
            .await
            .map_err(|_| anyhow::anyhow!("status exchange not finished within {STATUS_TIMEOUT:?}"))??;
        let id = io.frame_id(&f)?;
        match stpkt::ServerboundStatus::decode(id, io.body(&f))? {
            stpkt::ServerboundStatus::StatusRequest(_) => {
                if answered {
                    // Vanilla disconnects on a second request
                    // (`ServerStatusPacketListenerImpl`). The status
                    // protocol has no disconnect packet (`StatusProtocols`),
                    // so Close is the terminal flush barrier for the queued response.
                    io.handle.queue_msg(OutMsg::Close);
                    return Ok(());
                }
                answered = true;
                let snap = shared.status.lock().clone();
                let mut json = serde_json::json!({
                    "version": { "name": mc_data::GAME_VERSION, "protocol": mc_data::PROTOCOL_VERSION },
                    "players": {
                        "max": cfg.max_players,
                        "online": snap.online,
                        "sample": snap.sample.iter().map(|(n, u)| serde_json::json!({"name": n, "id": u.to_string()})).collect::<Vec<_>>(),
                    },
                    "description": { "text": cfg.motd },
                    "enforcesSecureChat": false,
                });
                if let Some(ref fav) = cfg.favicon {
                    json["favicon"] = serde_json::Value::String(fav.clone());
                }
                io.send(
                    stpkt::StatusResponse::ID,
                    &stpkt::StatusResponse { status_json: json.to_string() },
                );
            }
            stpkt::ServerboundStatus::PingRequest(p) => {
                io.send(stpkt::PongResponse::ID, &stpkt::PongResponse { time: p.time });
                // Vanilla writes the pong and then disconnects
                // (`ServerStatusPacketListenerImpl`). Queue Close so
                // `run_connection` drains the writer instead of aborting it.
                io.handle.queue_msg(OutMsg::Close);
                return Ok(());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// LOGIN
// ---------------------------------------------------------------------------

#[cfg(test)]
async fn run_login(
    io: &mut Io,
    conn: ConnId,
    addr: SocketAddr,
    cfg: &Config,
    handle: &ConnHandle,
    session_id: Uuid,
    access: &access::AccessControl,
    shared: &NetShared,
) -> anyhow::Result<Profile> {
    run_login_with_online(io, conn, addr, cfg, handle, session_id, access, shared, None).await
}

async fn run_login_with_online(
    io: &mut Io,
    conn: ConnId,
    addr: SocketAddr,
    cfg: &Config,
    handle: &ConnHandle,
    session_id: Uuid,
    access: &access::AccessControl,
    shared: &NetShared,
    online: Option<&online::OnlineAuthRuntime>,
) -> anyhow::Result<Profile> {
    let login_deadline = std::time::Instant::now() + LOGIN_TIMEOUT;
    let f = next_login_frame(io, login_deadline).await?;
    let id = io.frame_id(&f)?;
    let hello = match login::ServerboundLogin::decode(id, io.body(&f))? {
        login::ServerboundLogin::Hello(h) => h,
        other => anyhow::bail!("expected hello, got {other:?}"),
    };
    if !valid_player_name(&hello.name) {
        io.disconnect_login("Invalid characters in username");
        anyhow::bail!("invalid name {:?}", hello.name);
    }

    let mut profile = Profile {
        uuid: offline_uuid(&hello.name),
        name: hello.name.clone(),
        properties: Vec::new(),
        address: addr,
    };

    if cfg.online_mode {
        // Defense in depth: `Config::validate` already rejects this at startup.
        if !matches!(cfg.forwarding, Forwarding::None) {
            io.disconnect_login("Server authentication misconfiguration");
            anyhow::bail!("online-mode cannot be combined with proxy forwarding");
        }
        let auth = online.ok_or_else(|| {
            io.disconnect_login("Server authentication unavailable");
            anyhow::anyhow!("online-mode enabled without OnlineAuthRuntime")
        })?;

        // 26.4 X25519 + HKDF-SHA256 + explicit ApplyOptions(FLAG_ENCRYPTION) / OptionsApplied
        let server_kp = beichen_online_auth::X25519Keypair::generate();
        let salt = rand::RngCore::next_u64(&mut rand::rng()) as i64;
        io.send(
            login::Key::ID,
            &login::Key {
                salt,
                server_id: "server".to_string(),
                server_key: server_kp.public_key_spki().to_vec(),
                should_authenticate: true,
            },
        );

        let f = next_login_frame(io, login_deadline).await?;
        let key_id = io.frame_id(&f)?;
        let key_resp = match login::ServerboundLogin::decode(key_id, io.body(&f))? {
            login::ServerboundLogin::Key(k) => k,
            other => {
                io.disconnect_login_json(
                    serde_json::json!({ "translate": "multiplayer.disconnect.invalid_public_key_signature" })
                        .to_string(),
                );
                anyhow::bail!("expected key response during online-mode login, got {other:?}");
            }
        };

        let sk = match beichen_online_auth::SessionKeys264::derive_server(
            &server_kp,
            &key_resp.client_key,
            &hello.name,
            mc_data::PROTOCOL_VERSION,
            salt,
            true,
        ) {
            Ok(sk) => sk,
            Err(reason) => {
                io.disconnect_login_json(
                    serde_json::json!({ "translate": "multiplayer.disconnect.invalid_public_key_signature" })
                        .to_string(),
                );
                anyhow::bail!("online-mode X25519 key exchange failed for {:?} (conn {conn}): {reason}", hello.name);
            }
        };
        let expected_sig = sk.compute_integrity_digest();
        if !beichen_online_auth::constant_time_eq(&expected_sig, &key_resp.signature) {
            io.disconnect_login_json(
                serde_json::json!({ "translate": "multiplayer.disconnect.invalid_public_key_signature" })
                    .to_string(),
            );
            anyhow::bail!("online-mode key integrity signature mismatch for {:?} (conn {conn})", hello.name);
        }

        // Explicitly apply stream encryption before Mojang `hasJoined` so every
        // subsequent LoginDisconnect / SetupCompression / LoginFinished is encrypted.
        io.send(
            login::ApplyOptions::ID,
            &login::ApplyOptions {
                options: login::connection_options::FLAG_ENCRYPTION,
            },
        );
        let opt_frame = next_login_frame(io, login_deadline).await?;
        let opt_id = io.frame_id(&opt_frame)?;
        match login::ServerboundLogin::decode(opt_id, io.body(&opt_frame))? {
            login::ServerboundLogin::OptionsApplied(_) => {}
            other => {
                io.disconnect_login_json(
                    serde_json::json!({ "translate": "multiplayer.disconnect.invalid_public_key_signature" })
                        .to_string(),
                );
                anyhow::bail!("expected options_applied during online-mode login, got {other:?}");
            }
        }
        let (iv_s2c, iv_c2s) = sk.generate_iv_pair(&expected_sig);
        io.enable_encryption_split(sk.stream_a_to_b, iv_s2c, sk.stream_b_to_a, iv_c2s);

        let auth_digest = sk.compute_auth_digest();
        let ip_owned = cfg
            .prevent_proxy_connections
            .then(|| addr.ip().to_canonical().to_string());
        match auth
            .verify_session(
                &hello.name,
                &auth_digest,
                ip_owned.as_deref(),
                login_deadline.into(),
            )
            .await
        {
            Ok(verified) => {
                tracing::info!(
                    "online-mode: verified {:?} (uuid {}, {} properties, addr {})",
                    verified.name,
                    verified.uuid,
                    verified.properties.len(),
                    addr
                );
                profile.uuid = verified.uuid;
                profile.name = verified.name;
                profile.properties = verified.properties;
            }
            Err(beichen_online_auth::HasJoinedError::Unverified) => {
                io.disconnect_login_json(
                    serde_json::json!({ "translate": "multiplayer.disconnect.unverified_username" })
                        .to_string(),
                );
                anyhow::bail!("Mojang hasJoined rejected {:?} (conn {conn})", hello.name);
            }
            Err(err) => {
                tracing::warn!(
                    "online-mode: Mojang session verification error for {:?} (conn {conn}): {err}",
                    hello.name
                );
                io.disconnect_login_json(
                    serde_json::json!({ "translate": "multiplayer.disconnect.authservers_down" })
                        .to_string(),
                );
                anyhow::bail!("Mojang session verification failed for {:?} (conn {conn}): {err}", hello.name);
            }
        }
    } else if let Forwarding::Velocity { secret, trusted_proxies, .. } = &cfg.forwarding {
        // A forwarded identity from an unlisted source is refused before the query.
        if !velocity::source_allowed(trusted_proxies.as_deref(), addr.ip()) {
            io.disconnect_login("Unable to verify player details");
            anyhow::bail!("velocity forwarding from untrusted source {}", addr.ip());
        }
        const QUERY_ID: i32 = 1;
        io.send(
            login::CustomQuery::ID,
            &login::CustomQuery {
                transaction_id: QUERY_ID,
                channel: velocity::CHANNEL.parse().unwrap_or_else(|_| unreachable!()),
                payload: vec![velocity::REQUESTED_VERSION],
            },
        );
        // Wait for the answer, within the login deadline.
        let deadline = login_deadline;
        let mut payload: Option<Vec<u8>> = None;
        while payload.is_none() {
            let timeout = deadline.saturating_duration_since(std::time::Instant::now());
            if timeout.is_zero() {
                queue_slow_login_disconnect(io);
                anyhow::bail!("velocity forwarding response timed out");
            }
            io.poll(timeout.min(Duration::from_millis(500))).await?;
            while let Some(f) = io.pending.pop_front() {
                let id = io.frame_id(&f)?;
                match login::ServerboundLogin::decode(id, io.body(&f))? {
                    login::ServerboundLogin::CustomQueryAnswer(a) => {
                        if a.transaction_id != QUERY_ID {
                            tracing::debug!("ignoring query answer txid {}", a.transaction_id);
                            continue;
                        }
                        match a.payload {
                            Some(p) => payload = Some(p),
                            None => {
                                io.disconnect_login("Unable to verify player details");
                                anyhow::bail!("proxy declined forwarding query");
                            }
                        }
                    }
                    _ => {
                        tracing::debug!("login: ignoring packet {id} awaiting forwarding response")
                    }
                }
            }
        }
        let payload = payload.expect("loop exits only with payload");
        let Some(p) = velocity::verify_and_parse(secret, &payload, addr) else {
            io.disconnect_login("Unable to verify player details");
            anyhow::bail!("velocity forwarding verification failed (conn {conn})");
        };
        tracing::info!(
            "velocity: forwarded identity for {:?} (uuid {}, addr {})",
            p.name, p.uuid, p.address
        );
        profile = p;
    }

    // `PlayerList.canPlayerLogin` (PlayerList): player ban, whitelist
    // (ops bypass, `isWhiteListed`), IP ban. The full-server check is at join.
    let is_op = shared.ops_level(&cfg.ops_file, &profile.uuid, &profile.name) > 0;
    if let Some(reason) =
        access.check_login(&profile.uuid.to_string(), &profile.name, profile.address.ip(), is_op)
    {
        io.disconnect_login(&reason);
        anyhow::bail!("login refused for {:?} (conn {conn})", profile.name);
    }

    // 26.4 explicit connection options: send `setup_compression` (uncompressed),
    // carry `FLAG_COMPRESSION` inside `login_finished` (still uncompressed), and
    // activate compression on both directions ONLY AFTER receiving `login_acknowledged`.
    let options = if cfg.compression_threshold >= 0 {
        let t = cfg.compression_threshold;
        io.send(
            login::SetupCompression::ID,
            &login::SetupCompression { compression_threshold: t },
        );
        login::connection_options::FLAG_COMPRESSION
    } else {
        0
    };
    io.send(
        login::LoginFinished::ID,
        &login::LoginFinished {
            profile: mc_protocol::item::GameProfile {
                uuid: profile.uuid,
                name: profile.name.clone(),
                properties: profile.properties.clone(),
            },
            session_id,
            options,
        },
    );

    // login_acknowledged → apply connection options, then enter configuration.
    loop {
        let f = next_login_frame(io, login_deadline).await?;
        let id = io.frame_id(&f)?;
        match login::ServerboundLogin::decode(id, io.body(&f))? {
            login::ServerboundLogin::LoginAcknowledged(_) => {
                if cfg.compression_threshold >= 0 {
                    let t = cfg.compression_threshold;
                    io.decoder.set_threshold(t as usize);
                    handle.compression.store(t, Ordering::Release);
                }
                return Ok(profile);
            }
            other => {
                tracing::debug!("login: ignoring {other:?} awaiting acknowledgement");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// CONFIGURATION (ServerConfigurationPacketListenerImpl)
// ---------------------------------------------------------------------------

/// `ServerCommonPacketListenerImpl.keepConnectionAlive`
/// (`ServerCommonPacketListenerImpl`): every 15 s of
/// configuration, send a `ClientboundKeepAlivePacket`; if the previous one is
/// still unanswered when the next is due, disconnect with
/// `TIMEOUT_DISCONNECTION_MESSAGE` — a 30 s effective timeout.
///
/// Vanilla runs this from `ServerConfigurationPacketListenerImpl.tick`
/// (`ServerConfigurationPacketListenerImpl`), i.e. on the server
/// tick for the whole configuration phase, *including* while
/// `PrepareSpawnTask` is still loading chunks. The port had it only on the
/// Phase-1 packet read, so a join that waited on the spawn area sent nothing
/// at all: no keepalive, and the proxy's read timeout killed the session
/// before `finish_configuration` could go out.
struct ConfigKeepAlive {
    last: tokio::time::Instant,
    pending: bool,
    challenge: i64,
}

impl ConfigKeepAlive {
    fn new() -> Self {
        Self { last: tokio::time::Instant::now(), pending: false, challenge: 0 }
    }

    /// The interval vanilla uses (`now - keepAliveTime >= 15000L`,
    /// `ServerCommonPacketListenerImpl`).
    const INTERVAL: Duration = Duration::from_secs(15);

    /// Send a keepalive if one is due; `Err` when the previous one timed out.
    /// Mirrors vanilla's order: a due keepalive with one still pending
    /// disconnects, it does not send a second.
    fn maybe_send(&mut self, io: &mut Io) -> anyhow::Result<()> {
        if self.last.elapsed() < Self::INTERVAL {
            return Ok(());
        }
        if self.pending {
            io.disconnect(
                mc_data::packets::configuration::clientbound::DISCONNECT,
                Text::translatable("disconnect.timeout"),
            );
            anyhow::bail!("config keepalive timeout");
        }
        self.challenge = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        io.send(cfgpkt::ClientboundKeepAlive::ID, &cfgpkt::ClientboundKeepAlive { id: self.challenge });
        self.pending = true;
        self.last = tokio::time::Instant::now();
        Ok(())
    }

    /// `handleKeepAlive` (`ServerCommonPacketListenerImpl`): the response echoing the pending challenge clears
    /// it and returns `true`. Anything else returns `false`, which vanilla answers with a timeout disconnect.
    fn on_response(&mut self, id: i64) -> bool {
        if self.pending && id == self.challenge {
            self.pending = false;
            return true;
        }
        false
    }
}

/// `handleKeepAlive`: a response that is not the pending challenge disconnects with `disconnect.timeout`, as in vanilla.
fn config_keepalive_answer(io: &mut Io, ka: &mut ConfigKeepAlive, id: i64) -> anyhow::Result<()> {
    if ka.on_response(id) {
        return Ok(());
    }
    io.disconnect(
        mc_data::packets::configuration::clientbound::DISCONNECT,
        Text::translatable("disconnect.timeout"),
    );
    anyhow::bail!("configuration keepalive answered with {id}, not the pending challenge")
}

/// How long a client may take to acknowledge `FinishConfiguration` before it is disconnected. Vanilla never times this
/// out on its own: a client that keeps answering the configuration keepalive holds `PLAYER_SPAWN` indefinitely
/// (`ServerConfigurationPacketListenerImpl.tick`, `PrepareSpawnTask.keepAlive`). Our spawn hold is one world-wide area,
/// so it is bounded here by the same 30 s the keepalive gives a silent client (`ServerCommonPacketListenerImpl`).
const CONFIG_FINISH_TIMEOUT: Duration = Duration::from_secs(30);

/// Phase 3 of configuration: after `FinishConfiguration` went out, wait for the client's ack while the keepalive runs.
/// `ClientInformation`, the brand and channel registrations are absorbed on the way. The wait ends at `deadline`.
async fn await_finish_configuration(
    io: &mut Io,
    ka: &mut ConfigKeepAlive,
    client_info: &mut ClientInfo,
    brand: &mut Option<String>,
    channels: &mut BTreeSet<String>,
    deadline: tokio::time::Instant,
) -> anyhow::Result<()> {
    loop {
        ka.maybe_send(io)?;
        let ka_wait = ConfigKeepAlive::INTERVAL.saturating_sub(ka.last.elapsed());
        tokio::select! {
            res = io.next() => {
                let f = res?;
                let id = io.frame_id(&f)?;
                match cfgpkt::ServerboundConfiguration::decode(id, io.body(&f))? {
                    cfgpkt::ServerboundConfiguration::FinishConfiguration(_) => return Ok(()),
                    cfgpkt::ServerboundConfiguration::ClientInformation(ci) => {
                        *client_info = ClientInfo::from(&ci.information);
                    }
                    cfgpkt::ServerboundConfiguration::KeepAlive(ka_resp) => {
                        config_keepalive_answer(io, ka, ka_resp.id)?;
                    }
                    cfgpkt::ServerboundConfiguration::CustomPayload(cp) => {
                        absorb_config_payload(&cp.payload, brand, channels);
                    }
                    _ => {}
                }
            }
            _ = tokio::time::sleep(ka_wait) => {}
            _ = tokio::time::sleep_until(deadline) => {
                io.disconnect(
                    mc_data::packets::configuration::clientbound::DISCONNECT,
                    Text::translatable("disconnect.timeout"),
                );
                anyhow::bail!("no FinishConfiguration acknowledgement within {CONFIG_FINISH_TIMEOUT:?}");
            }
        }
    }
}

/// One frame within the known-pack negotiation budget. Vanilla ticks the
/// current task and keepalive together every server tick
/// (`ServerConfigurationPacketListenerImpl`), but its resource-pack
/// task has no wall-clock deadline. This port bounds only the known-pack phase;
/// the resource-pack phase below is bounded by keepalives instead.
async fn next_negotiation_frame(io: &mut Io, deadline: tokio::time::Instant) -> anyhow::Result<BytesMut> {
    tokio::select! {
        res = io.next() => res,
        _ = tokio::time::sleep_until(deadline) => {
            io.disconnect(
                mc_data::packets::configuration::clientbound::DISCONNECT,
                Text::translatable("disconnect.timeout"),
            );
            anyhow::bail!("configuration negotiation exceeded join_timeout_ticks")
        }
    }
}

async fn run_configuration(
    io: &mut Io,
    conn: ConnId,
    cfg: Arc<Config>,
    shared: Arc<NetShared>,
    profile: Profile,
    handshake: Handshake,
) -> anyhow::Result<PlayOutcome> {
    // Box::pin the cold configuration handshake state machine so all its local
    // buffers (`our_packs`, `client_info`, `profile`, `handshake`, timers) are
    // freed as soon as the connection enters steady-state play. The play loop
    // keeps hot-restart handoff's `PlayOutcome` return so a quiesce mid-play
    // reports through it instead of closing the socket.
    Box::pin(run_configuration_handshake(io, conn, &cfg, &shared, profile, handshake)).await?;
    run_play_loop(io, conn, &shared).await
}

async fn run_configuration_handshake(
    io: &mut Io,
    conn: ConnId,
    cfg: &Arc<Config>,
    shared: &Arc<NetShared>,
    profile: Profile,
    handshake: Handshake,
) -> anyhow::Result<()> {
    // A client that answers keepalives without advancing known-pack
    // negotiation must not pin a ConnSlot forever. The resource-pack phase
    // deliberately does not share this deadline (vanilla waits for a terminal
    // pack status and only times out a missing keepalive).
    let negotiation_deadline = tokio::time::Instant::now()
        + Duration::from_millis(u64::from(cfg.join_timeout_ticks).saturating_mul(50));
    // startConfiguration(): brand, server links (none), update_enabled_features,
    // then SynchronizeRegistriesTask → select_known_packs.
    {
        let mut brand = Vec::new();
        mc_protocol::write_utf8(&mut brand, &cfg.brand, 32767);
        io.send(
            cfgpkt::CustomPayloadC2S::ID, // configuration clientbound custom_payload id
            &cfgpkt::CustomPayloadC2S(cfgpkt::CustomPayload {
                channel: "minecraft:brand".parse().unwrap(),
                data: brand,
            }),
        );
    }
    io.send(
        cfgpkt::UpdateEnabledFeatures::ID,
        &cfgpkt::UpdateEnabledFeatures {
            features: vec!["minecraft:vanilla".parse().unwrap()],
        },
    );
    // Known packs offered: vanilla core pack (mc_data::KNOWN_PACKS).
    let our_packs: Vec<cfgpkt::KnownPack> = mc_data::KNOWN_PACKS
        .iter()
        .map(|(ns, id, v)| cfgpkt::KnownPack {
            namespace: (*ns).into(),
            id: (*id).into(),
            version: (*v).into(),
        })
        .collect();
    io.send(cfgpkt::SelectKnownPacks::ID, &cfgpkt::SelectKnownPacks { known_packs: our_packs.clone() });

    let mut client_info = ClientInfo::default();
    let mut brand: Option<String> = None;
    let mut channels = BTreeSet::new();

    // Keepalive bookkeeping (ServerCommonPacketListenerImpl.keepConnectionAlive).
    let mut ka = ConfigKeepAlive::new();

    // Phase 1: wait for select_known_packs reply, then send registry data.
    loop {
        // `ServerConfigurationPacketListenerImpl.tick`'s
        // `keepConnectionAlive()`: every configuration phase, not
        // just this one.
        ka.maybe_send(io)?;
        // Wake for the keepalive clock while the client is silent: `io.next()` alone blocks until the client speaks.
        let ka_wait = ConfigKeepAlive::INTERVAL.saturating_sub(ka.last.elapsed());
        let f = tokio::select! {
            res = next_negotiation_frame(io, negotiation_deadline) => res?,
            _ = tokio::time::sleep(ka_wait) => continue,
        };
        let id = io.frame_id(&f)?;
        let body = io.body(&f);
        match cfgpkt::ServerboundConfiguration::decode(id, body)? {
            cfgpkt::ServerboundConfiguration::ClientInformation(ci) => {
                client_info = ClientInfo::from(&ci.information);
            }
            cfgpkt::ServerboundConfiguration::SelectKnownPacks(sel) => {
                // SynchronizeRegistriesTask.handleResponse: full data unless
                // the client acknowledged exactly our offered pack set.
                let negotiated = sel.known_packs == our_packs;
                // The registry frames are built once per server and shared by every join
                // (`ConfigFramesCache`); only this join's variant is materialised.
                let threshold = usize::try_from(cfg.compression_threshold).ok();
                for f in shared.config_frames_for(threshold, negotiated)?.iter() {
                    io.handle.queue_frame(f);
                }
                break;
            }
            cfgpkt::ServerboundConfiguration::KeepAlive(ka_resp) => {
                config_keepalive_answer(io, &mut ka, ka_resp.id)?;
            }
            cfgpkt::ServerboundConfiguration::CustomPayload(cp) => {
                absorb_config_payload(&cp.payload, &mut brand, &mut channels);
            }
            cfgpkt::ServerboundConfiguration::Pong(_) => {}
            _ => {}
        }
    }

    // Phase 1b: `addOptionalTasks` → `ServerResourcePackConfigurationTask`
    // (`ServerConfigurationPacketListenerImpl`). Vanilla waits for a
    // terminal status (`ServerConfigurationPacketListenerImpl`,
    // `ServerboundResourcePackPacket`) and has no download deadline;
    // only its configuration keepalive bounds a silent client
    // (`ServerCommonPacketListenerImpl`). Keep that behavior so a
    // slow pack through Velocity is not rejected by Phase 1's slot bound.
    if let Some(pack) = cfg.server_resource_pack() {
        io.send(
            cfgpkt::ResourcePackPush::ID,
            &cfgpkt::ResourcePackPush {
                id: pack.id,
                url: pack.url.clone(),
                hash: pack.hash.clone(),
                required: pack.required,
                prompt: pack.prompt.clone(),
            },
        );
        loop {
            ka.maybe_send(io)?;
            let ka_wait = ConfigKeepAlive::INTERVAL.saturating_sub(ka.last.elapsed());
            let f = tokio::select! {
                res = io.next() => res?,
                _ = tokio::time::sleep(ka_wait) => continue,
            };
            let id = io.frame_id(&f)?;
            match cfgpkt::ServerboundConfiguration::decode(id, io.body(&f))? {
                cfgpkt::ServerboundConfiguration::ResourcePack(rp) => {
                    // `ServerCommonPacketListenerImpl.handleResourcePackResponse`
                    // : a decline with the pack required disconnects.
                    if rp.action == cfgpkt::resource_pack_action::DECLINED && pack.required {
                        io.disconnect(
                            cfgpkt::Disconnect::ID,
                            Text::translatable("multiplayer.requiredTexturePrompt.disconnect"),
                        );
                        anyhow::bail!("client declined the required resource pack");
                    }
                    if cfgpkt::resource_pack_action::is_terminal(rp.action) {
                        break;
                    }
                }
                cfgpkt::ServerboundConfiguration::ClientInformation(ci) => {
                    client_info = ClientInfo::from(&ci.information);
                }
                cfgpkt::ServerboundConfiguration::KeepAlive(ka_resp) => {
                    config_keepalive_answer(io, &mut ka, ka_resp.id)?;
                }
                cfgpkt::ServerboundConfiguration::CustomPayload(cp) => {
                    absorb_config_payload(&cp.payload, &mut brand, &mut channels);
                }
                _ => {}
            }
        }
    }

    // Phase 2: PrepareSpawnTask — ask the tick thread to load spawn chunks,
    // overlapping the `spawn_blocking` disk read of playerdata/stats/advancements
    // with both `SpawnPrepare` and the `FinishConfiguration` client round-trip.
    // `save_generation` is captured BEFORE the read starts so any concurrent
    // save invalidates these preloaded copies cleanly in `join_player` (H1).
    let world_dir = cfg.world_dir.clone();
    let uuid = profile.uuid;
    let save_generation = beichen_world::playerdata::save_generation(&uuid);
    let saved_task = tokio::task::spawn_blocking(move || {
        let playerdata = match beichen_world::playerdata::load_player_data(&world_dir, &uuid) {
            Ok(pd) => Some(pd),
            Err(e) => {
                tracing::warn!("playerdata {uuid}: login read failed: {e}");
                None
            }
        };
        let stats = beichen_world::stats::ServerStatsCounter::read(&world_dir, &uuid);
        let advancements = beichen_world::fswriter::read_text(&beichen_world::playerdata::advancements_path(
            &world_dir,
            &uuid,
        ));
        (playerdata, stats, advancements)
    });

    let (reply_tx, reply_rx) = oneshot::channel();
    shared
        .inbound
        .send(NetEvent::SpawnPrepare { conn, reply: reply_tx })
        .map_err(|_| anyhow::anyhow!("tick thread gone"))?;
    // Wait for spawn chunks while servicing keepalive + lightweight packets.
    //
    // Vanilla's `ServerConfigurationPacketListenerImpl.tick` keeps calling
    // `keepConnectionAlive()` while `PrepareSpawnTask.tick()` returns
    // false (`PrepareSpawnTask`), so a slow spawn load never times
    // the client out. The port sent nothing here, so a proxy fronting it
    // dropped the session on its 30 s read timeout before
    // `finish_configuration` could go out. The keepalive timer must also wake
    // the select — `io.next()` alone blocks until the client speaks, and a
    // client that is simply waiting sends nothing.
    tokio::pin! { let reply = reply_rx; }
    loop {
        // Send one if due (`ServerCommonPacketListenerImpl`).
        ka.maybe_send(io)?;
        let ka_wait = ConfigKeepAlive::INTERVAL.saturating_sub(ka.last.elapsed());
        tokio::select! {
            res = &mut reply => {
                res.map_err(|_| anyhow::anyhow!("tick thread dropped spawn prepare"))?;
                break;
            }
            res = io.next() => {
                let f = res?;
                let id = io.frame_id(&f)?;
                match cfgpkt::ServerboundConfiguration::decode(id, io.body(&f))? {
                    cfgpkt::ServerboundConfiguration::ClientInformation(ci) => {
                        client_info = ClientInfo::from(&ci.information);
                    }
                    cfgpkt::ServerboundConfiguration::KeepAlive(ka_resp) => {
                        config_keepalive_answer(io, &mut ka, ka_resp.id)?;
                    }
                    cfgpkt::ServerboundConfiguration::CustomPayload(cp) => {
                        absorb_config_payload(&cp.payload, &mut brand, &mut channels);
                    }
                    _ => {}
                }
            }
            // Tick the keepalive clock: when the next one is due the loop
            // top re-arms it. Never yields before the interval is up, so a
            // healthy join takes no extra wakeups.
            _ = tokio::time::sleep(ka_wait) => {}
        }
    }
    io.send(cfgpkt::FinishConfiguration::ID, &cfgpkt::FinishConfiguration);

    // Phase 3: await the client's finish_configuration ack, then hand the
    // connection to the tick thread as a player join. Same keepalive: the
    // client can be slow to answer here too (a busy render thread).
    let finish_deadline = tokio::time::Instant::now() + CONFIG_FINISH_TIMEOUT;
    await_finish_configuration(io, &mut ka, &mut client_info, &mut brand, &mut channels, finish_deadline).await?;

    let (playerdata, stats, advancements) = match saved_task.await.ok() {
        Some((playerdata, stats, advancements)) => (playerdata, Some(stats), Some(advancements)),
        None => (None, None, None),
    };
    shared
        .inbound
        .send(NetEvent::Join(Box::new(JoinEvent { conn, profile, client_info, brand, playerdata, stats, advancements, save_generation, handshake, channels, protocol: ClientProtocol::Java777 })))
        .map_err(|_| anyhow::anyhow!("tick thread gone"))?;
    Ok(())
}

/// Answer a valid play-state `PingRequest` directly on the Tokio reader task
/// when `shared.off_tick_ping` is enabled, pushing `OutMsg::Frame` straight
/// onto `handle.tx` via `send_counted` so it never locks or prematurely flushes
/// a tick-thread `OutBatch`. Returns `true` when handled off-tick.
///
/// Malformed payloads (`body.len() != 8`), disabled `off_tick_ping`, and all
/// other packets (including `ServerboundPlay::Pong` and `KeepAlive`) return
/// `false` so they proceed through the normal tick-thread path.
#[inline]
fn try_handle_off_tick_ping(
    handle: &ConnHandle,
    shared: &NetShared,
    id: i32,
    body: &[u8],
) -> bool {
    if id != mc_data::packets::play::serverbound::PING_REQUEST
        || !shared.off_tick_ping.load(Ordering::Relaxed)
        || body.len() != 8
    {
        return false;
    }
    let threshold = match handle.compression.load(Ordering::Acquire) {
        t if t >= 0 => Some(t as usize),
        _ => None,
    };
    let framed = frame_one(
        mc_data::packets::play::clientbound::PONG_RESPONSE,
        body,
        threshold,
    );
    send_counted(&handle.tx, &handle.out.0.gate, OutMsg::Frame(framed));
    handle.recv_play.fetch_add(1, Ordering::Release);
    true
}

/// Phase 4 Play-state reader loop shared between freshly joined connections and
/// hot-restart adopted connections. Exits cleanly with [`PlayOutcome::Quiesced`]
/// when `shared.handoff_quiesce` triggers.
async fn run_play_loop(
    io: &mut Io,
    conn: ConnId,
    shared: &Arc<NetShared>,
) -> anyhow::Result<PlayOutcome> {
    // From here on this socket is handed off (not cut) on quiesce: the outer
    // connection task's pre-Play cut branch parks itself on this flag.
    io.play_entered.store(true, Ordering::Release);
    let mut rate = PacketRate::new(std::time::Instant::now());
    // Inbound backlog gate for this connection's queued `NetEvent::Packet`s. While the tick thread is behind, a
    // connection that floods past it is disconnected (logged) instead of growing the unbounded channel.
    let in_gate = InGate::new();
    loop {
        let mut f = tokio::select! {
            biased;
            _ = shared.handoff_quiesce.cancelled() => return Ok(PlayOutcome::Quiesced),
            res = io.next() => res?,
        };
        if !rate.admit(std::time::Instant::now()) {
            io.disconnect(
                mc_data::packets::play::clientbound::DISCONNECT,
                Text::translatable("disconnect.exceeded_packet_rate"),
            );
            anyhow::bail!("conn {conn} sent more than {MAX_PLAY_PACKETS_PER_SECOND} packets per second");
        }
        let id = io.frame_id(&f)?;
        // `BytesMut` frames share the read buffer's allocation, so the body
        // freezes zero-copy — `copy_from_slice` spent one heap allocation
        // per serverbound packet on every online connection.
        let body = f.split_off(f.len() - io.body(&f).len()).freeze();
        if try_handle_off_tick_ping(&io.handle, shared, id, &body) {
            continue;
        }
        if !shared.queue_play_packet(conn, id, body, &in_gate) {
            io.disconnect(
                mc_data::packets::play::clientbound::DISCONNECT,
                Text::translatable("disconnect.exceeded_packet_rate"),
            );
            anyhow::bail!("conn {conn} overfilled its inbound backlog ({MAX_IN_BACKLOG_PACKETS} packets or {MAX_IN_BACKLOG_BYTES} bytes) while the tick thread was behind");
        }
        io.handle.recv_play.fetch_add(1, Ordering::Release);
    }
}

#[cfg(test)]
mod shared_frame_tests {
    use super::*;

    fn recv_frame(rx: &mut mpsc::UnboundedReceiver<OutMsg>) -> Bytes {
        match rx.try_recv() {
            Ok(OutMsg::Frame(f)) => f,
            _ => panic!("expected a queued frame"),
        }
    }

    /// A connection whose writer channel is `rx` on the other end.
    pub(crate) fn test_conn(
        threshold: Option<usize>,
    ) -> (ConnHandle, mpsc::UnboundedReceiver<OutMsg>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = ConnHandle {
            id: 1,
            tx: tx.clone(),
            addr: "127.0.0.1:0".parse().unwrap(),
            compression: AtomicI32::new(threshold.map(|t| t as i32).unwrap_or(-1)),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Mutex::new(None),
            name: Mutex::new(None),
            out: OutBatch::new(tx),
            protocol: ClientProtocol::Java777,
            sink: false,
        };
        (handle, rx)
    }

    /// Decode a frame back to `(id, body)` with the threshold it was built for.
    fn unframe(frame: &Bytes, threshold: Option<usize>) -> (i32, Vec<u8>) {
        let mut dec = FrameDecoder::new();
        if let Some(t) = threshold {
            dec.set_threshold(t);
        }
        let mut buf = BytesMut::from(&frame[..]);
        let frames = dec.decode(&mut buf).expect("decodes");
        assert_eq!(frames.len(), 1);
        let mut raw = &frames[0][..];
        let id = VarInt::decode(&mut raw).expect("packet id").0;
        (id, raw.to_vec())
    }

    #[test]
    fn fan_out_frames_once_and_is_byte_identical_to_a_fresh_frame() {
        // Compressible and above the threshold, so the deflate path is the one being shared.
        let body = Bytes::from(vec![7u8; 4096]);
        let threshold = Some(256);
        let (conns, mut rxs): (Vec<_>, Vec<_>) = (0..3).map(|_| test_conn(threshold)).unzip();
        for conn in &conns {
            send_shared(conn, 0x2b, body.clone());
        }
        let frames: Vec<Bytes> = rxs.iter_mut().map(recv_frame).collect();
        assert_eq!(frames[0], frame_one(0x2b, &body, threshold));
        assert!(frames[0].len() < 200, "deflated: {} bytes", frames[0].len());
        for f in &frames[1..] {
            assert_eq!(f.as_ptr(), frames[0].as_ptr(), "recipients share one framed allocation");
        }
        assert_eq!(unframe(&frames[2], threshold), (0x2b, body.to_vec()));
    }

    #[test]
    fn different_body_id_or_threshold_never_reuses_the_memo() {
        let (conn, mut rx) = test_conn(Some(256));
        let a = Bytes::from(vec![1u8; 600]);
        send_shared(&conn, 5, a.clone());
        let fa = recv_frame(&mut rx);

        // Same length, different content: the first body is still held by the memo, so the
        // allocator cannot hand its address out again; the pointer check must miss.
        let b = Bytes::from(vec![2u8; 600]);
        send_shared(&conn, 5, b.clone());
        let fb = recv_frame(&mut rx);
        assert_ne!(fa, fb);
        assert_eq!(unframe(&fb, Some(256)), (5, b.to_vec()));

        // Same body as the memo, other packet id.
        send_shared(&conn, 6, b.clone());
        let fid = recv_frame(&mut rx);
        assert_eq!(unframe(&fid, Some(256)), (6, b.to_vec()));

        // Same body and id, other threshold: uncompressed frame is longer than the deflated one.
        let (conn_none, mut rx_none) = test_conn(None);
        send_shared(&conn_none, 6, b.clone());
        let fnone = recv_frame(&mut rx_none);
        assert_eq!(unframe(&fnone, None), (6, b.to_vec()));
        assert!(fnone.len() > fid.len());

        // A slice of the memoised body (same pointer, shorter) is a different packet.
        send_shared(&conn_none, 6, b.slice(..10));
        let fslice = recv_frame(&mut rx_none);
        assert_eq!(unframe(&fslice, None), (6, b[..10].to_vec()));

        // Empty bodies (bundle delimiters) frame correctly back to back.
        send_shared(&conn, 0, Bytes::new());
        send_shared(&conn, 0, Bytes::new());
        assert_eq!(unframe(&recv_frame(&mut rx), Some(256)), (0, Vec::new()));
        assert_eq!(unframe(&recv_frame(&mut rx), Some(256)), (0, Vec::new()));
    }
}

#[cfg(test)]
mod packet_fanout_tests {
    use super::shared_frame_tests::test_conn;
    use super::*;
    use std::time::{Duration, Instant};

    /// Queued messages reduced to their exact wire content for parity checks.
    #[derive(Debug, PartialEq, Eq)]
    enum Seen {
        Frame(Vec<u8>),
        Bedrock(i32, Vec<u8>),
        Close,
    }

    fn drain(rx: &mut mpsc::UnboundedReceiver<OutMsg>) -> Vec<Seen> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .map(|msg| match msg {
                OutMsg::Frame(f) => Seen::Frame(f.to_vec()),
                OutMsg::JavaPacketForBedrock { id, body } => Seen::Bedrock(id, body.to_vec()),
                OutMsg::Close => Seen::Close,
                _ => panic!("unexpected queued message"),
            })
            .collect()
    }

    fn java_conns(ts: &[Option<usize>]) -> (Vec<ConnHandle>, Vec<mpsc::UnboundedReceiver<OutMsg>>) {
        ts.iter().map(|&t| test_conn(t)).unzip()
    }

    /// Deterministic incompressible bytes (xorshift).
    fn xz_bytes(n: usize, mut s: u64) -> Vec<u8> {
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                (s >> 32) as u8
            })
            .collect()
    }

    fn fanout(conns: &[ConnHandle], id: i32, body: &Bytes) {
        let mut f = PacketFanout::new(id, body.clone());
        for conn in conns {
            f.send(conn);
        }
    }

    fn shared(conns: &[ConnHandle], id: i32, body: &Bytes) {
        for conn in conns {
            send_shared(conn, id, body.clone());
        }
    }

    #[test]
    fn mixed_thresholds_match_send_shared() {
        let thresholds = [None, Some(256), Some(256), None, Some(64)];
        let msgs: [(i32, Bytes); 3] = [
            (0x2b, Bytes::from(vec![7u8; 4096])),
            (5, Bytes::from(vec![3u8; 700])),
            (6, Bytes::from_static(b"fanout")),
        ];
        let run = |use_fanout: bool| {
            let (conns, mut rxs) = java_conns(&thresholds);
            for (id, body) in &msgs {
                if use_fanout {
                    fanout(&conns, *id, body)
                } else {
                    shared(&conns, *id, body)
                }
            }
            rxs.iter_mut().map(drain).collect::<Vec<_>>()
        };
        let via_fanout = run(true);
        assert_eq!(via_fanout, run(false));
        for (i, t) in thresholds.iter().enumerate() {
            assert_eq!(
                via_fanout[i][0],
                Seen::Frame(frame_one(0x2b, &msgs[0].1, *t).to_vec()),
                "conn {i}"
            );
            assert_eq!(via_fanout[i].len(), msgs.len(), "conn {i}");
        }
    }

    /// Immediate send, then a nested deferred scope: small, large
    /// (>= `IMMEDIATE_FRAME_BYTES` framed), small, `Close`, small, outer drop, immediate.
    fn scenario(send: fn(&[ConnHandle], i32, &Bytes)) -> Vec<Vec<Seen>> {
        let (conns, mut rxs) = java_conns(&[None, Some(256)]);
        let small = |v: u8| Bytes::from(vec![v; 120]);
        send(&conns, 0x10, &small(1));
        let pre: Vec<Vec<Seen>> = rxs.iter_mut().map(drain).collect();
        assert_eq!(
            pre[0],
            vec![Seen::Frame(frame_one(0x10, &small(1), None).to_vec())]
        );
        assert_eq!(
            pre[1],
            vec![Seen::Frame(frame_one(0x10, &small(1), Some(256)).to_vec())]
        );

        let outer = defer_flushes();
        send(&conns, 0x11, &small(2));
        {
            let inner = defer_flushes();
            send(&conns, 0x12, &small(3));
            drop(inner);
            assert!(
                rxs.iter_mut().all(|rx| rx.try_recv().is_err()),
                "nested scope must not flush"
            );
        }
        send(
            &conns,
            0x13,
            &Bytes::from(xz_bytes(9000, 0x1234_5678_9abc_def0)),
        );
        send(&conns, 0x14, &small(4));
        for conn in &conns {
            conn.queue_msg(OutMsg::Close);
        }
        send(&conns, 0x15, &small(5));
        drop(outer);
        send(&conns, 0x16, &small(6));
        rxs.iter_mut().map(drain).collect()
    }

    #[test]
    fn deferred_nested_small_large_close_match_send_shared() {
        let via_fanout = scenario(fanout);
        assert_eq!(via_fanout, scenario(shared));

        // Threshold-None: coalesced small run, large frame, trailing small
        // frame, Close, post-Close frame at outer drop, immediate frame.
        let fr = |id: i32, body: &Bytes| Seen::Frame(frame_one(id, body, None).to_vec());
        let mut bc = frame_one(0x11, &vec![2u8; 120], None).to_vec();
        bc.extend(frame_one(0x12, &vec![3u8; 120], None));
        assert_eq!(
            via_fanout[0],
            vec![
                Seen::Frame(bc),
                fr(0x13, &Bytes::from(xz_bytes(9000, 0x1234_5678_9abc_def0))),
                fr(0x14, &Bytes::from(vec![4u8; 120])),
                Seen::Close,
                fr(0x15, &Bytes::from(vec![5u8; 120])),
                fr(0x16, &Bytes::from(vec![6u8; 120])),
            ]
        );
    }

    #[test]
    fn sink_and_bedrock_never_frame_until_java() {
        let body = Bytes::from_static(b"combat!");
        let want = vec![Seen::Bedrock(0x2b, body.to_vec())];
        let mut fanout = PacketFanout::new(0x2b, body.clone());
        assert!(fanout.cached.is_none(), "construction alone frames nothing");
        fanout.send(&ConnHandle::sink(
            77,
            Uuid::from_u128(0x5eed),
            "sink".into(),
        ));
        assert!(fanout.cached.is_none(), "a sink recipient must not frame");

        let bedrock = |id: ConnId| {
            let (tx, rx) = mpsc::unbounded_channel();
            let meta = BedrockSessionMeta::default();
            (
                ConnHandle::new_bedrock(id, tx, "127.0.0.1:19132".parse().unwrap(), meta),
                rx,
            )
        };
        let (bed, mut rbed) = bedrock(42);
        fanout.send(&bed);
        assert!(fanout.cached.is_none(), "Bedrock takes the body unframed");
        assert_eq!(drain(&mut rbed), want);

        let (bed2, mut rbed2) = bedrock(43);
        send_shared(&bed2, 0x2b, body.clone());
        assert_eq!(drain(&mut rbed2), want, "send_shared parity for Bedrock");

        let (java, mut rjava) = test_conn(Some(256));
        fanout.send(&java);
        assert_eq!(
            drain(&mut rjava),
            vec![Seen::Frame(frame_one(0x2b, &body, Some(256)).to_vec())]
        );
    }

    /// One timed pass: timer covers sends + scope-drop flush; drain/digest untimed.
    fn bench_run(
        conns: &[ConnHandle],
        rxs: &mut [mpsc::UnboundedReceiver<OutMsg>],
        msgs: &[(i32, Bytes)],
        rounds: usize,
        use_fanout: bool,
    ) -> (Duration, u64, u64) {
        let (mut hash, mut bytes, mut elapsed) = (0xcbf2_9ce4_8422_2325u64, 0u64, Duration::ZERO);
        for _ in 0..rounds {
            let t0 = Instant::now();
            {
                let _scope = defer_flushes();
                for (id, body) in msgs {
                    if use_fanout {
                        fanout(conns, *id, body)
                    } else {
                        shared(conns, *id, body)
                    }
                }
            }
            elapsed += t0.elapsed();
            for rx in rxs.iter_mut() {
                while let Ok(OutMsg::Frame(f)) = rx.try_recv() {
                    bytes += f.len() as u64;
                    for &b in &f {
                        hash = (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
                    }
                }
            }
        }
        (elapsed, hash, bytes)
    }

    /// Manual A/B microbenchmark (`cargo test --release -p beichen-net
    /// wave2_bench_fanout -- --ignored --nocapture`): 200 handles, A/B/B/A, timer incl. flush.
    #[test]
    #[ignore = "wave2 bench: cargo test --release -p beichen-net wave2_bench_fanout -- --ignored --nocapture"]
    fn wave2_bench_fanout() {
        const CONNS: usize = 200;
        const ROUNDS: usize = 100;
        // Combat fan-out is dominated by small, uncompressed event and sound frames.
        let msgs = [
            (0x2b, Bytes::from(vec![7u8; 32])),
            (5, Bytes::from(vec![1u8; 8])),
            (6, Bytes::from(vec![3u8; 5])),
            (7, Bytes::from(vec![9u8; 32])),
        ];
        let (conns, mut rxs) = java_conns(&vec![Some(256); CONNS]);
        bench_run(&conns, &mut rxs, &msgs, 5, false);
        bench_run(&conns, &mut rxs, &msgs, 5, true);
        let runs: Vec<_> = [false, true, true, false]
            .iter()
            .map(|&u| bench_run(&conns, &mut rxs, &msgs, ROUNDS, u))
            .collect();
        assert!(
            runs.iter().all(|r| r.1 == runs[0].1 && r.2 == runs[0].2),
            "digest parity"
        );
        let sends = (CONNS * ROUNDS * msgs.len()) as f64;
        let ns = |a: usize, b: usize| (runs[a].0 + runs[b].0).as_secs_f64() * 1e9 / (2.0 * sends);
        println!(
            "wave2_bench_fanout: {CONNS} conns x {} msgs x {ROUNDS} rounds (timer incl. flush)\n\
            send_shared+clone: {:>8.1} ns/send  PacketFanout: {:>8.1} ns/send  \
            bytes/pass: {}; digest {:#018x}",
            msgs.len(),
            ns(0, 3),
            ns(1, 2),
            runs[0].2,
            runs[0].1
        );
    }
}

#[cfg(test)]
mod flush_scope_tests {
    use super::*;

    fn recv_frame(rx: &mut mpsc::UnboundedReceiver<OutMsg>) -> Bytes {
        match rx.try_recv() {
            Ok(OutMsg::Frame(f)) => f,
            _ => panic!("expected a queued frame"),
        }
    }

    #[test]
    fn deferred_frames_arrive_in_one_message_in_order() {
        let (conn, mut rx) = test_conn();
        let scope = defer_flushes();
        for i in 0..8u8 {
            conn.queue_frame(&Bytes::from(vec![i; 3]));
        }
        assert!(rx.try_recv().is_err(), "nothing is sent before the flush point");
        drop(scope);
        // One message for all eight packets, in queue order.
        let batch = recv_frame(&mut rx);
        let want: Vec<u8> = (0..8u8).flat_map(|i| vec![i; 3]).collect();
        assert_eq!(batch.as_ref(), &want[..]);
        assert!(rx.try_recv().is_err(), "one wake per flush point");
    }

    #[test]
    fn nesting_keeps_the_outermost_flush_point() {
        let (conn, mut rx) = test_conn();
        let outer = defer_flushes();
        {
            let inner = defer_flushes();
            conn.queue_frame(&Bytes::from(vec![1u8]));
            drop(inner);
            assert!(rx.try_recv().is_err(), "the inner scope must not flush");
        }
        conn.queue_frame(&Bytes::from(vec![2u8]));
        drop(outer);
        let batch = recv_frame(&mut rx);
        assert_eq!(batch.as_ref(), &[1u8, 2u8]);
    }

    #[test]
    fn out_of_scope_sends_keep_the_per_connection_order() {
        let (conn, mut rx) = test_conn();
        let scope = defer_flushes();
        conn.queue_frame(&Bytes::from(vec![1u8]));
        conn.queue_frame(&Bytes::from(vec![2u8]));
        drop(scope);
        conn.queue_frame(&Bytes::from(vec![3u8]));
        conn.queue_msg(OutMsg::Close);
        // batch (1+2), then 3, then Close.
        assert_eq!(recv_frame(&mut rx).as_ref(), &[1u8, 2u8]);
        assert_eq!(recv_frame(&mut rx).as_ref(), &[3u8]);
        assert!(matches!(rx.try_recv(), Ok(OutMsg::Close)));
    }

    #[test]
    fn large_frames_defer_without_copy_until_flush_scope_drops() {
        let (conn, mut rx) = test_conn();
        let scope = defer_flushes();
        conn.queue_frame(&Bytes::from(vec![1u8]));
        let big = Bytes::from(vec![7u8; IMMEDIATE_FRAME_BYTES]);
        conn.queue_frame(&big);
        conn.queue_frame(&Bytes::from(vec![2u8]));
        // Nothing wakes the writer mid-tick; the entire mixed batch flushes at scope drop.
        assert!(rx.try_recv().is_err(), "large frames defer until FlushScope drops");
        drop(scope);
        assert_eq!(recv_frame(&mut rx).as_ref(), &[1u8]);
        assert_eq!(recv_frame(&mut rx), big);
        assert_eq!(recv_frame(&mut rx).as_ref(), &[2u8]);
    }

    #[test]
    fn the_deferred_list_is_drained_at_every_flush_point() {
        // Regression: an un-drained list made every flush point walk every
        // frame ever queued (tick-thread CPU grew with uptime).
        let (conn, mut rx) = test_conn();
        for round in 0..8u8 {
            let scope = defer_flushes();
            for _ in 0..4 {
                conn.queue_frame(&Bytes::from(vec![round]));
            }
            assert_eq!(
                DEFERRED_BATCHES.with(|l| l.borrow().len()),
                1,
                "one entry per connection per flush point, not per packet"
            );
            drop(scope);
            assert_eq!(DEFERRED_BATCHES.with(|l| l.borrow().len()), 0, "the list is drained");
            assert_eq!(recv_frame(&mut rx).as_ref(), &[round, round, round, round]);
        }
    }

    #[test]
    fn a_disconnect_flushes_the_batch_first() {
        let (conn, mut rx) = test_conn();
        let scope = defer_flushes();
        conn.queue_frame(&Bytes::from(vec![9u8]));
        conn.queue_msg(OutMsg::Disconnect { packet_id: 1, reason: Text::literal("bye") });
        assert_eq!(rx.try_recv().ok().and_then(|m| match m {
            OutMsg::Frame(f) => Some(f.as_ref().to_vec()),
            _ => None,
        }).as_deref(), Some(&[9u8][..]));
        assert!(matches!(rx.try_recv(), Ok(OutMsg::Disconnect { .. })));
        drop(scope);
    }

    fn test_conn() -> (ConnHandle, mpsc::UnboundedReceiver<OutMsg>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = ConnHandle {
            id: 1,
            tx: tx.clone(),
            addr: "127.0.0.1:0".parse().unwrap(),
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Mutex::new(None),
            name: Mutex::new(None),
            out: OutBatch::new(tx),
            protocol: ClientProtocol::Java777,
            sink: false,
        };
        (handle, rx)
    }
}

#[cfg(test)]
mod protocol_gate_tests {
    use super::*;

    /// The reason a non-matching client gets: the same JSON shape the oracle sent
    /// for a mismatched handshake, with `mc_data::GAME_VERSION` (from `meta.json`).
    #[test]
    fn incompatible_reason_matches_the_oracle_frame() {
        let gv = mc_data::GAME_VERSION;
        assert_eq!(
            incompatible_client_reason(776),
            format!(r#"{{"translate":"multiplayer.disconnect.incompatible","with":["{gv}"]}}"#)
        );
        // Newer clients take the same key: vanilla only splits on `< 754`.
        assert_eq!(
            incompatible_client_reason(780),
            format!(r#"{{"translate":"multiplayer.disconnect.incompatible","with":["{gv}"]}}"#)
        );
        // Anything older than the 1.20.5 protocol gets the "outdated" key.
        assert_eq!(
            incompatible_client_reason(753),
            format!(r#"{{"translate":"multiplayer.disconnect.outdated_client","with":["{gv}"]}}"#)
        );
    }

    /// The gate compares against the protocol this build speaks, so a client
    /// that declares anything else is refused before any login frame.
    #[test]
    fn the_gate_only_admits_the_current_protocol() {
        assert_eq!(mc_data::PROTOCOL_VERSION, 779);
        // Older clients that used to be admitted are now rejected.
        assert_eq!(incompatible_client_reason(778).contains("incompatible"), true);
        assert_ne!(mc_data::PROTOCOL_VERSION, 778);
    }

    /// A refused login encodes exactly one `login_disconnect` whose body is the
    /// length-prefixed JSON component, then closes.
    #[test]
    fn refusal_is_one_login_disconnect_frame_with_the_oracle_bytes() {
        let gv = mc_data::GAME_VERSION;
        let json = incompatible_client_reason(776);
        let mut body = Vec::new();
        VarInt(mc_data::packets::login::clientbound::LOGIN_DISCONNECT).encode(&mut body);
        login::LoginDisconnect { reason_json: json.clone() }.encode(&mut body);
        let mut want = vec![0x00, json.len() as u8];
        want.extend_from_slice(json.as_bytes());
        assert_eq!(body, want);
        assert_eq!(body[0], 0x00, "login_disconnect id");
        assert_eq!(
            &body[2..],
            format!(r#"{{"translate":"multiplayer.disconnect.incompatible","with":["{gv}"]}}"#).as_bytes()
        );
    }
}

#[cfg(test)]
mod slice_path_tests {
    use super::*;

    /// Counting allocator: only counts while this thread's flag is set, so
    /// parallel tests and harness allocations never pollute a measurement.
    #[global_allocator]
    static ALLOC: CountAlloc = CountAlloc;

    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    thread_local! {
        static ENABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    struct CountAlloc;

    unsafe impl std::alloc::GlobalAlloc for CountAlloc {
        unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
            if ENABLED.with(|e| e.get()) {
                COUNT.fetch_add(1, Ordering::Relaxed);
            }
            unsafe { std::alloc::System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
            unsafe { std::alloc::System.dealloc(ptr, layout) }
        }
    }

    /// Heap allocations performed by `f` on this thread.
    fn allocs_during(mut f: impl FnMut()) -> usize {
        // Throwaway run first: warms every lazy/thread-local allocation the
        // measured run would hit (channel internals, scratch buffers).
        ENABLED.with(|e| e.set(false));
        COUNT.store(0, Ordering::Relaxed);
        f();
        COUNT.store(0, Ordering::Relaxed);
        ENABLED.with(|e| e.set(true));
        f();
        ENABLED.with(|e| e.set(false));
        COUNT.load(Ordering::Relaxed)
    }

    fn recv_frame(rx: &mut mpsc::UnboundedReceiver<OutMsg>) -> Bytes {
        match rx.try_recv() {
            Ok(OutMsg::Frame(f)) => f,
            _ => panic!("expected a queued frame"),
        }
    }

    fn test_conn() -> (ConnHandle, mpsc::UnboundedReceiver<OutMsg>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = ConnHandle {
            id: 1,
            tx: tx.clone(),
            addr: "127.0.0.1:0".parse().unwrap(),
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Mutex::new(None),
            name: Mutex::new(None),
            out: OutBatch::new(tx),
            protocol: ClientProtocol::Java777,
            sink: false,
        };
        (handle, rx)
    }

    /// `send_framed` inside a `FlushScope` used to allocate one `Vec` per
    /// packet (`Bytes::from(out.clone())`) only for `queue_frame` to copy it
    /// into the batch and drop it. The slice path copies `SEND_OUT` straight
    /// into the batch: zero allocations per deferred packet. (The flush
    /// itself — `BytesMut::split` promotion + the channel send — allocates
    /// as it always did; it is measured outside the window.)
    #[test]
    fn deferred_send_framed_allocates_nothing() {
        let (conn, mut rx) = test_conn();
        let scope = defer_flushes();
        let allocs = allocs_during(|| {
            send_framed(&conn, 0x2b, |b| b.extend_from_slice(&[7u8; 40]));
        });
        assert_eq!(allocs, 0, "one heap allocation per packet is back");
        drop(scope);
        // Warmup + measured sends: both frames in one batch message.
        let batch = recv_frame(&mut rx);
        let mut want = Vec::new();
        codec::encode_frame(0x2b, &[7u8; 40], None, &mut want);
        codec::encode_frame(0x2b, &[7u8; 40], None, &mut want);
        assert_eq!(batch.as_ref(), &want[..], "framed bytes are unchanged");
    }

    /// The old path, kept as the counterexample: a `Bytes` for every
    /// deferred frame costs one allocation.
    #[test]
    fn the_bytes_path_allocates_one_per_packet() {
        let (conn, _rx) = test_conn();
        let allocs = allocs_during(|| {
            let _scope = defer_flushes();
            let frame = Bytes::from(vec![7u8; 40]);
            conn.queue_frame(&frame);
        });
        assert!(allocs >= 1, "measured {allocs}");
    }

    /// Deferred and immediate `send_framed` calls interleaved with a
    /// terminal message keep the exact wire bytes and their order: batch,
    /// the big frame that flushed it, the trailing batch, then Close.
    #[test]
    fn send_framed_mixed_deferred_and_immediate_keeps_wire_order() {
        let (conn, mut rx) = test_conn();
        let small_a = vec![1u8; 40];
        let small_b = vec![2u8; 40];
        let big = vec![9u8; IMMEDIATE_FRAME_BYTES]; // framed size ≥ the threshold
        let scope = defer_flushes();
        send_framed(&conn, 0x10, |b| b.extend_from_slice(&small_a));
        send_framed(&conn, 0x11, |b| b.extend_from_slice(&big));
        send_framed(&conn, 0x12, |b| b.extend_from_slice(&small_b));
        conn.queue_msg(OutMsg::Close);
        drop(scope);

        let mut want_a = Vec::new();
        codec::encode_frame(0x10, &small_a, None, &mut want_a);
        let mut want_big = Vec::new();
        codec::encode_frame(0x11, &big, None, &mut want_big);
        let mut want_b = Vec::new();
        codec::encode_frame(0x12, &small_b, None, &mut want_b);

        assert_eq!(recv_frame(&mut rx).as_ref(), &want_a[..], "batch before the big frame");
        assert_eq!(recv_frame(&mut rx).as_ref(), &want_big[..], "big frame on its own message");
        assert_eq!(recv_frame(&mut rx).as_ref(), &want_b[..], "batch after the big frame");
        assert!(matches!(rx.try_recv(), Ok(OutMsg::Close)), "Close stays terminal");
    }

    /// The play receive path splits the packet-id prefix off the decoded
    /// `BytesMut` and freezes the rest: the `Bytes` shares the frame's
    /// allocation (no `copy_from_slice`), and its contents are unchanged.
    /// Frames come from `FrameDecoder::decode`'s `buf.split_to`, so the
    /// buffer here is already `Shared`-backed like production's — the first
    /// split of a `Vec`-backed buffer pays a one-time promotion.
    #[test]
    fn play_packet_body_freezes_zero_copy() {
        // `io`'s read buffer: outlives the frames it hands out. Pre-filled
        // for both the warmup and the measured run.
        let mut buf = BytesMut::with_capacity(64);
        buf.extend_from_slice(&[0x05u8, 1, 2, 3, 4, 0x05u8, 1, 2, 3, 4]);
        let allocs = allocs_during(|| {
            // `io.next()`'s shape: one frame split out of the shared buffer,
            // then `io.body`'s VarInt offset removed and the rest frozen.
            let mut f = buf.split_to(5);
            let frame_ptr = f.as_ptr();
            let body = f.split_off(f.len() - 4).freeze();
            assert_eq!(body.as_ref(), &[1u8, 2, 3, 4]);
            assert_eq!(body.as_ptr(), unsafe { frame_ptr.add(1) }, "shares the frame's allocation");
        });
        assert_eq!(allocs, 0);
    }
}

#[cfg(test)]
mod netharden_tests {
    use super::*;

    #[test]
    fn plugin_channels_are_capped_and_long_names_dropped() {
        let mut channels = BTreeSet::new();
        let many: Vec<u8> = (0..MAX_PLUGIN_CHANNELS + 10).flat_map(|i| format!("ns:c{i}\0").into_bytes()).collect();
        apply_channel_change(&mut channels, "minecraft:register", &many);
        assert_eq!(channels.len(), MAX_PLUGIN_CHANNELS, "registrations stop at the cap");
        let long = format!("ns:{}", "a".repeat(MAX_CHANNEL_NAME_BYTES));
        apply_channel_change(&mut channels, "minecraft:register", long.as_bytes());
        assert_eq!(channels.len(), MAX_PLUGIN_CHANNELS, "a name past MAX_CHANNEL_NAME_BYTES is dropped");
        apply_channel_change(&mut channels, "minecraft:unregister", b"ns:c0");
        assert_eq!(channels.len(), MAX_PLUGIN_CHANNELS - 1);
        apply_channel_change(&mut channels, "minecraft:register", b"ns:new");
        assert_eq!(channels.len(), MAX_PLUGIN_CHANNELS, "an unregistered place is free again");
    }

    #[test]
    fn a_backlog_past_the_cap_cancels_the_connection_and_a_drained_one_does_not() {
        let half = Bytes::from(vec![0u8; MAX_OUT_BACKLOG_BYTES / 2 + 1]);

        let (tx, _rx) = mpsc::unbounded_channel();
        let stuck = OutBatch::new(tx.clone());
        send_counted(&tx, &stuck.0.gate, OutMsg::Frame(half.clone()));
        assert!(!stuck.0.gate.kill.is_cancelled());
        send_counted(&tx, &stuck.0.gate, OutMsg::Frame(half.clone()));
        assert!(stuck.0.gate.kill.is_cancelled(), "a second frame of that size passes the cap");
        assert_eq!(stuck.0.gate.queued.load(Ordering::Relaxed), half.len(), "the refused frame is not charged");

        // A writer that writes each frame and gives its bytes back never reaches the cap.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let draining = OutBatch::new(tx.clone());
        for _ in 0..3 {
            send_counted(&tx, &draining.0.gate, OutMsg::Frame(half.clone()));
            let Ok(OutMsg::Frame(f)) = rx.try_recv() else { panic!("expected a queued frame") };
            draining.0.gate.queued.fetch_sub(f.len(), Ordering::Relaxed);
        }
        assert!(!draining.0.gate.kill.is_cancelled());
    }

    #[test]
    fn a_steady_client_passes_and_a_flood_is_cut_inside_the_second() {
        let t0 = std::time::Instant::now();
        let mut rate = PacketRate::new(t0);
        for s in 0..5u64 {
            for i in 0..20u64 {
                let at = t0 + Duration::from_secs(s) + Duration::from_millis(50 * i);
                assert!(rate.admit(at), "a steady 20/s client is admitted (second {s}, packet {i})");
            }
        }
        let flood_at = t0 + Duration::from_secs(5);
        let refused = (0..5000).position(|_| !rate.admit(flood_at));
        assert!(refused.is_some_and(|n| n < 5000), "a flood is refused within its second");
    }

    #[test]
    fn admission_caps_the_total_and_each_address() {
        let slots = ConnSlots::new(3, 2);
        let a: IpAddr = "10.0.0.1".parse().unwrap();
        let b: IpAddr = "10.0.0.2".parse().unwrap();
        let c: IpAddr = "10.0.0.3".parse().unwrap();
        let first = slots.admit(a);
        let second = slots.admit(a);
        assert!(first.is_some() && second.is_some());
        assert!(slots.admit(a).is_none(), "a third connection from one address");
        let other = slots.admit(b);
        assert!(other.is_some(), "the total is still under 3");
        assert!(slots.admit(c).is_none(), "the total is full");
        drop(first);
        assert!(slots.admit(c).is_some(), "a freed place is reused");
    }

    #[test]
    fn an_ipv4_mapped_address_counts_against_its_ipv4() {
        let slots = ConnSlots::new(0, 1);
        let v4: IpAddr = "10.0.0.9".parse().unwrap();
        let mapped: IpAddr = "::ffff:10.0.0.9".parse().unwrap();
        let _held = slots.admit(v4).expect("first connection");
        assert!(slots.admit(mapped).is_none(), "::ffff:10.0.0.9 is the same client as 10.0.0.9");
    }
}

#[cfg(test)]
mod writer_settle_tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpSocket;

    fn conn_handle(tx: mpsc::UnboundedSender<OutMsg>) -> ConnHandle {
        ConnHandle {
            id: 1,
            tx: tx.clone(),
            addr: "127.0.0.1:0".parse().unwrap(),
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Mutex::new(None),
            name: Mutex::new(None),
            out: OutBatch::new(tx),
            protocol: ClientProtocol::Java777,
            sink: false,
        }
    }

    /// Every path that puts a frame on a writer channel is charged, and the writer refunds exactly that, so once the
    /// writer has drained the backlog is back at zero. A refund without a matching charge would wrap the counter.
    #[tokio::test]
    async fn every_writer_path_leaves_the_backlog_at_zero() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let (_rd, wr) = server.into_split();

        let (tx, rx) = mpsc::unbounded_channel();
        let handle = Arc::new(conn_handle(tx));
        let writer = tokio::spawn(writer_task(wr, rx, handle.clone()));

        let frame = Bytes::from_static(&[3, 1, 2, 3]);
        // Immediate path: `queue_frame` outside a flush scope.
        handle.queue_frame(&frame);
        // Immediate path, borrowed slice.
        handle.queue_frame_slice(&frame);
        // Deferred path: batched inside a flush scope, flushed when the scope ends.
        {
            let _scope = defer_flushes();
            handle.queue_frame(&frame);
            handle.queue_frame_slice(&frame);
        }
        // Explicit message path.
        handle.queue_msg(OutMsg::Frame(frame.clone()));
        // Captured output: charged by a capture handle, then re-sent with `forward_captured`.
        let (cap_tx, mut cap_rx) = mpsc::unbounded_channel();
        let capture = conn_handle(cap_tx);
        capture.queue_frame(&frame);
        let Some(OutMsg::Frame(captured)) = cap_rx.try_recv().ok() else { panic!("capture frame") };
        capture.forward_captured(OutMsg::Frame(captured), &handle);
        assert_eq!(capture.out.0.gate.queued.load(Ordering::Relaxed), 0, "the capture handle released its charge");
        // A non-frame message is not charged and not refunded; the disconnect ends the writer.
        handle.queue_msg(OutMsg::Disconnect { packet_id: 0, reason: Text::literal("bye") });
        writer.await.unwrap();

        assert_eq!(handle.out.0.gate.queued.load(Ordering::Relaxed), 0, "every charged frame refunded exactly once");
        let mut wire = Vec::new();
        client.read_to_end(&mut wire).await.unwrap();
        assert!(wire.starts_with(&frame[..].repeat(6)), "all six frames reached the socket");
    }

    /// A frame encoder reports an oversized packet as empty bytes. Queueing that sentinel must close the
    /// connection, matching vanilla's encoder exception reaching `Connection.exceptionCaught`
    /// (`Connection`), never put an invalid frame on the wire.
    #[tokio::test]
    async fn empty_encoded_frame_disconnects_instead_of_queueing() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle = conn_handle(tx);
        handle.queue_frame(&Bytes::new());
        assert!(handle.terminal.load(Ordering::Relaxed));
        assert!(handle.out.0.gate.kill.is_cancelled());
        assert!(
            matches!(rx.try_recv(), Ok(OutMsg::Disconnect { .. })),
            "the writer gets the terminal reason, never a zero-length frame"
        );
    }

    /// Cancelling for a disconnect must not preempt the terminal packet on a healthy socket: vanilla
    /// writes the reason before closing (`ServerCommonPacketListenerImpl`).
    #[tokio::test]
    async fn queue_disconnect_writes_the_reason_before_eof() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let (_rd, wr) = server.into_split();
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = Arc::new(conn_handle(tx));
        let writer = tokio::spawn(writer_task(wr, rx, handle.clone()));
        handle.queue_disconnect(0x4B, Text::literal("kick"));
        writer.await.unwrap();
        let mut wire = Vec::new();
        client.read_to_end(&mut wire).await.unwrap();
        let mut decoder = FrameDecoder::new();
        let frames = decoder.decode(&mut BytesMut::from(&wire[..])).expect("valid terminal frame");
        assert_eq!(frames.len(), 1);
        let mut body = &frames[0][..];
        assert_eq!(VarInt::decode(&mut body).unwrap().0, 0x4B);
        assert!(Text::decode(&mut body).is_ok(), "the disconnect reason is intact");
    }

    /// A deterministic `AsyncWrite` that accepts only the credit the test
    /// gives it. This models a TCP peer draining a large frame in partial
    /// writes without relying on kernel buffer sizes or wall-clock sleeps.
    #[derive(Clone)]
    struct StepWriter(std::sync::Arc<parking_lot::Mutex<StepState>>);

    struct StepState {
        output: Vec<u8>,
        credit: usize,
        waker: Option<std::task::Waker>,
    }

    impl StepWriter {
        fn new() -> Self {
            Self(std::sync::Arc::new(parking_lot::Mutex::new(StepState {
                output: Vec::new(),
                credit: 0,
                waker: None,
            })))
        }

        fn credit(&self, bytes: usize) {
            let mut state = self.0.lock();
            state.credit += bytes;
            if let Some(waker) = state.waker.take() {
                waker.wake();
            }
        }

        fn output(&self) -> Vec<u8> {
            self.0.lock().output.clone()
        }
    }

    impl AsyncWrite for StepWriter {

        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            let mut state = self.0.lock();
            if state.credit == 0 {
                state.waker = Some(cx.waker().clone());
                return std::task::Poll::Pending;
            }
            let written = buf.len().min(state.credit);
            state.output.extend_from_slice(&buf[..written]);
            state.credit = 0;
            if written == 0 {
                return std::task::Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "zero-byte write",
                )));
            }
            std::task::Poll::Ready(Ok(written))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    async fn settle_writer() {
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
    }

    /// A 1.5 MiB frame can take more than 30 s on a slow but progressing
    /// connection. Vanilla has no write-timeout handler; our deadline is
    /// no-progress, so every successful partial write restarts it.
    #[tokio::test(start_paused = true)]
    async fn partial_write_progress_resets_the_no_progress_deadline() {
        let mut wr = StepWriter::new();
        let control = wr.clone();
        let frame = vec![7u8; 8];
        wr.credit(2);
        let write = write_with_no_progress(&mut wr, &frame);
        tokio::pin!(write);
        tokio::select! {
            biased;
            result = &mut write => panic!("write ended before the deadline: {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
        assert_eq!(control.output().len(), 2);

        tokio::time::advance(Duration::from_secs(29)).await;
        control.credit(2);
        tokio::select! {
            biased;
            result = &mut write => panic!("write ended before the deadline: {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
        assert_eq!(control.output().len(), 4);
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::select! {
            biased;
            result = &mut write => panic!("total write deadline fired despite progress: {result:?}"),
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
        tokio::time::advance(Duration::from_secs(26)).await;
        control.credit(4);
        tokio::time::timeout(Duration::from_secs(1), write)
            .await
            .expect("the progressing frame completes")
            .unwrap();
        assert_eq!(control.output(), frame, "58 s of total write time is allowed while bytes keep moving");
    }

    /// Cancellation during a partial frame must not append Disconnect after
    /// that prefix. The current frame finishes first; only then is the
    /// terminal frame written (`ServerCommonPacketListenerImpl`).
    #[tokio::test(start_paused = true)]
    async fn cancellation_finishes_the_current_frame_before_the_terminal_frame() {
        let wr = StepWriter::new();
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = Arc::new(conn_handle(tx));
        let mut writer = tokio::spawn(writer_task(wr.clone(), rx, handle.clone()));
        let frame = Bytes::from(vec![7u8; 8]);
        handle.queue_frame(&frame);
        wr.credit(2);
        settle_writer().await;
        assert_eq!(wr.output(), vec![7u8; 2]);

        handle.queue_disconnect(0x4B, Text::literal("kick"));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(!writer.is_finished(), "cancellation must not abandon a progressing partial frame");
        wr.credit(6);
        settle_writer().await;
        assert_eq!(&wr.output()[..], &frame[..], "the original frame completes first");
        wr.credit(128);
        settle_writer().await;
        tokio::time::timeout(Duration::from_secs(1), &mut writer)
            .await
            .expect("current frame and terminal frame complete")
            .unwrap();

        let wire = wr.output();
        assert!(wire.starts_with(&frame), "the original frame is complete before Disconnect");
        let mut decoder = FrameDecoder::new();
        let frames = decoder
            .decode(&mut BytesMut::from(&wire[frame.len()..]))
            .expect("the bytes after the original frame are one valid terminal frame");
        assert_eq!(frames.len(), 1);
        let mut body = &frames[0][..];
        assert_eq!(VarInt::decode(&mut body).unwrap().0, 0x4B);
    }

    /// If the current frame makes no progress for the deadline, close the
    /// stream instead of appending a frame that the client cannot decode.
    #[tokio::test(start_paused = true)]
    async fn stalled_cancelled_frame_closes_without_appending_disconnect() {
        let wr = StepWriter::new();
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = Arc::new(conn_handle(tx));
        let mut writer = tokio::spawn(writer_task(wr.clone(), rx, handle.clone()));
        handle.queue_frame(&Bytes::from(vec![7u8; 8]));
        wr.credit(2);
        settle_writer().await;
        handle.queue_disconnect(0x4B, Text::literal("kick"));
        tokio::time::advance(WRITE_TIMEOUT + Duration::from_secs(1)).await;
        tokio::time::timeout(Duration::from_secs(1), &mut writer)
            .await
            .expect("the stalled frame is abandoned at the no-progress deadline")
            .unwrap();
        assert_eq!(wr.output(), vec![7u8; 2], "no terminal frame follows an incomplete frame");
    }

    /// A client with a tiny receive window that never reads. Its server side is the write half of a
    /// loopback connection, so a large frame parks the writer in `write_all`.
    async fn zero_window_pair() -> (tokio::net::tcp::OwnedWriteHalf, tokio::net::TcpStream) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client_socket = TcpSocket::new_v4().unwrap();
        client_socket.set_recv_buffer_size(1024).unwrap();
        let client = client_socket.connect(listener.local_addr().unwrap()).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let (_rd, wr) = server.into_split();
        (wr, client)
    }

    /// BMC-94: `ConnExt::disconnect` cancels the writer. A zero-window peer must not pin the writer
    /// (and therefore its `ConnSlot`/FD) after a kick or keepalive timeout.
    #[tokio::test(start_paused = true)]
    async fn disconnect_releases_a_writer_blocked_by_a_zero_window_client() {
        let (wr, _client) = zero_window_pair().await;
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = Arc::new(conn_handle(tx));
        let mut writer = tokio::spawn(writer_task(wr, rx, handle.clone()));
        let frame = Bytes::from(vec![0x5A; 8 * 1024 * 1024]);
        for _ in 0..3 {
            handle.queue_frame(&frame);
        }
        settle_writer().await;
        assert!(!writer.is_finished(), "the zero-window peer holds the writer mid-frame");

        handle.queue_disconnect(0, Text::literal("kick"));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(!writer.is_finished(), "disconnect does not corrupt the stream by cancelling mid-frame");
        tokio::time::advance(WRITE_TIMEOUT).await;
        let ended = tokio::time::timeout(Duration::from_secs(2), &mut writer).await;
        assert!(ended.is_ok(), "the no-progress deadline releases the blocked writer");
    }

    /// The writer has its own deadline even when no disconnect is queued (a peer that stopped reading
    /// without being kicked or keepalive-timed-out).
    #[tokio::test(start_paused = true)]
    async fn writer_no_progress_timeout_releases_a_stalled_peer() {
        let wr = StepWriter::new();
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = Arc::new(conn_handle(tx));
        let mut writer = tokio::spawn(writer_task(wr.clone(), rx, handle.clone()));
        handle.queue_frame(&Bytes::from(vec![0x5A; 8 * 1024 * 1024]));
        wr.credit(2);
        settle_writer().await;
        assert_eq!(wr.output().len(), 2);
        tokio::time::advance(WRITE_TIMEOUT + Duration::from_secs(1)).await;
        let ended = tokio::time::timeout(Duration::from_secs(2), &mut writer).await;
        assert!(ended.is_ok(), "one socket write must not exceed WRITE_TIMEOUT without progress");
    }
}

/// The writer drains the frames already queued behind the one it woke for and writes them with one vectored
/// write. Wire bytes, their order, the backlog refund and the pre-kick/terminal semantics are the same as one
/// `write` per frame.
#[cfg(test)]
mod writer_burst_tests {
    use super::*;

    fn conn_handle(tx: mpsc::UnboundedSender<OutMsg>) -> ConnHandle {
        ConnHandle {
            id: 1,
            tx: tx.clone(),
            addr: "127.0.0.1:0".parse().unwrap(),
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Mutex::new(None),
            name: Mutex::new(None),
            out: OutBatch::new(tx),
            protocol: ClientProtocol::Java777,
            sink: false,
        }
    }

    /// A socket that is always writable, accepts at most `max_per_call` bytes per call, supports vectored
    /// writes, and counts its calls.
    #[derive(Clone)]
    struct CountingWriter(Arc<Mutex<Counts>>);

    struct Counts {
        output: Vec<u8>,
        writes: usize,
        vectored_writes: usize,
        max_per_call: usize,
    }

    impl CountingWriter {
        fn new(max_per_call: usize) -> Self {
            Self(Arc::new(Mutex::new(Counts { output: Vec::new(), writes: 0, vectored_writes: 0, max_per_call })))
        }
        fn output(&self) -> Vec<u8> {
            self.0.lock().output.clone()
        }
        fn calls(&self) -> (usize, usize) {
            let c = self.0.lock();
            (c.writes, c.vectored_writes)
        }
    }

    impl AsyncWrite for CountingWriter {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            let mut c = self.0.lock();
            let n = buf.len().min(c.max_per_call);
            c.output.extend_from_slice(&buf[..n]);
            c.writes += 1;
            std::task::Poll::Ready(Ok(n))
        }
        fn poll_write_vectored(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            bufs: &[std::io::IoSlice<'_>],
        ) -> std::task::Poll<std::io::Result<usize>> {
            let mut c = self.0.lock();
            let mut room = c.max_per_call;
            let mut total = 0;
            for b in bufs {
                let n = b.len().min(room);
                c.output.extend_from_slice(&b[..n]);
                room -= n;
                total += n;
                if room == 0 {
                    break;
                }
            }
            c.vectored_writes += 1;
            std::task::Poll::Ready(Ok(total))
        }
        fn is_write_vectored(&self) -> bool {
            true
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// Frame `i`: `len` bytes, every byte `i`, so any reordering or tearing shows in the output.
    fn frame(i: u8, len: usize) -> Bytes {
        Bytes::from(vec![i; len])
    }

    fn expected(frames: &[Bytes]) -> Vec<u8> {
        frames.iter().flat_map(|f| f.iter().copied()).collect()
    }

    /// Queue `frames` (through the same path the tick uses), then run the writer over the pre-filled channel.
    async fn run(
        wr: CountingWriter,
        frames: &[Bytes],
        finish: impl FnOnce(&ConnHandle),
    ) -> Arc<ConnHandle> {
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = Arc::new(conn_handle(tx));
        for f in frames {
            handle.queue_frame(f);
        }
        finish(&handle);
        tokio::time::timeout(Duration::from_secs(10), writer_task(wr, rx, handle.clone()))
            .await
            .expect("writer ends");
        handle
    }

    #[tokio::test]
    async fn queued_frames_go_out_in_order_in_one_vectored_write() {
        let wr = CountingWriter::new(usize::MAX);
        let frames: Vec<Bytes> = (0..10u8).map(|i| frame(i + 1, 40 + i as usize)).collect();
        let handle = run(wr.clone(), &frames, |h| h.queue_msg(OutMsg::Close)).await;
        assert_eq!(wr.output(), expected(&frames));
        assert_eq!(wr.calls(), (0, 1), "ten frames, one syscall-equivalent write");
        assert_eq!(handle.out.0.gate.queued.load(Ordering::Relaxed), 0, "every frame refunded exactly once");
    }

    #[tokio::test]
    async fn a_lone_frame_still_uses_a_plain_write() {
        let wr = CountingWriter::new(usize::MAX);
        let frames = [frame(7, 64)];
        run(wr.clone(), &frames, |h| h.queue_msg(OutMsg::Close)).await;
        assert_eq!(wr.output(), expected(&frames));
        assert_eq!(wr.calls(), (1, 0));
    }

    #[tokio::test]
    async fn partial_vectored_writes_resume_mid_frame_without_reordering() {
        // 7 bytes per call never lines up with a frame boundary.
        let wr = CountingWriter::new(7);
        let frames: Vec<Bytes> = (0..9u8).map(|i| frame(i + 1, 13 + 5 * i as usize)).collect();
        let handle = run(wr.clone(), &frames, |h| h.queue_msg(OutMsg::Close)).await;
        assert_eq!(wr.output(), expected(&frames));
        assert_eq!(handle.out.0.gate.queued.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn more_frames_than_one_write_holds_are_split_in_order() {
        let wr = CountingWriter::new(usize::MAX);
        let n = WRITER_COALESCE_FRAMES * 3 + 5;
        let frames: Vec<Bytes> = (0..n).map(|i| frame((i % 250) as u8 + 1, 20 + i % 7)).collect();
        let handle = run(wr.clone(), &frames, |h| h.queue_msg(OutMsg::Close)).await;
        assert_eq!(wr.output(), expected(&frames));
        let (writes, vectored) = wr.calls();
        assert!(vectored >= 3 && vectored <= 5 && writes <= 1, "writes={writes} vectored={vectored}");
        assert_eq!(handle.out.0.gate.queued.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn large_frames_are_not_coalesced_past_the_byte_bound() {
        let wr = CountingWriter::new(usize::MAX);
        let big = WRITER_COALESCE_BYTES;
        let frames = [frame(1, big), frame(2, big), frame(3, big)];
        let handle = run(wr.clone(), &frames, |h| h.queue_msg(OutMsg::Close)).await;
        assert_eq!(wr.output(), expected(&frames));
        let (writes, vectored) = wr.calls();
        assert_eq!(writes + vectored, 2, "bound reached after two frames, third goes alone");
        assert_eq!(handle.out.0.gate.queued.load(Ordering::Relaxed), 0);
    }

    /// BMC-94 pre-kick order: frames queued before a kick are all written, in order, before the Disconnect,
    /// even though `queue_disconnect` has already cancelled the writer's kill token.
    #[tokio::test]
    async fn frames_queued_before_a_kick_precede_the_disconnect_in_one_burst() {
        let wr = CountingWriter::new(usize::MAX);
        let frames: Vec<Bytes> = (0..6u8).map(|i| frame(i + 1, 30)).collect();
        let handle = run(wr.clone(), &frames, |h| h.queue_disconnect(0x4B, Text::literal("kick"))).await;
        let wire = wr.output();
        let prefix = expected(&frames);
        assert!(wire.starts_with(&prefix), "every earlier frame is on the wire first");
        let mut decoder = FrameDecoder::new();
        let tail = decoder.decode(&mut BytesMut::from(&wire[prefix.len()..])).expect("one valid terminal frame");
        assert_eq!(tail.len(), 1);
        let mut body = &tail[0][..];
        assert_eq!(VarInt::decode(&mut body).unwrap().0, 0x4B);
        assert_eq!(handle.out.0.gate.queued.load(Ordering::Relaxed), 0);
    }

    /// Nothing queued after the terminal message is written, and a `Close` parked behind a burst still ends
    /// the writer with the backlog back at zero.
    #[tokio::test]
    async fn frames_after_close_are_never_written() {
        let wr = CountingWriter::new(usize::MAX);
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = Arc::new(conn_handle(tx));
        let before = [frame(1, 20), frame(2, 20)];
        for f in &before {
            handle.queue_frame(f);
        }
        handle.queue_msg(OutMsg::Close);
        handle.queue_frame(&frame(9, 20));
        writer_task(wr.clone(), rx, handle.clone()).await;
        assert_eq!(wr.output(), expected(&before));
    }

    /// A backlog cancellation (no terminal message) abandons a burst the writer has not started, and still
    /// refunds all of it.
    #[tokio::test]
    async fn a_backlog_cancel_drops_the_whole_burst_and_refunds_it() {
        let wr = CountingWriter::new(usize::MAX);
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = Arc::new(conn_handle(tx));
        for i in 0..5u8 {
            handle.queue_frame(&frame(i + 1, 25));
        }
        handle.out.0.gate.kill.cancel();
        writer_task(wr.clone(), rx, handle.clone()).await;
        assert!(wr.output().is_empty());
        assert_eq!(handle.out.0.gate.queued.load(Ordering::Relaxed), 0);
    }

    /// A write error mid-burst closes the stream; the backlog is refunded for the whole burst.
    #[tokio::test]
    async fn a_failed_burst_closes_and_refunds_everything() {
        struct Broken;
        impl AsyncWrite for Broken {
            fn poll_write(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                _: &[u8],
            ) -> std::task::Poll<std::io::Result<usize>> {
                std::task::Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()))
            }
            fn poll_flush(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Ok(()))
            }
            fn poll_shutdown(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Ok(()))
            }
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = Arc::new(conn_handle(tx));
        for i in 0..4u8 {
            handle.queue_frame(&frame(i + 1, 25));
        }
        writer_task(Broken, rx, handle.clone()).await;
        assert_eq!(handle.out.0.gate.queued.load(Ordering::Relaxed), 0);
    }

    /// Real loopback socket: a burst larger than the socket buffers arrives intact and in order.
    #[tokio::test]
    async fn a_burst_over_a_real_socket_arrives_intact() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let (_rd, wr) = server.into_split();
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = Arc::new(conn_handle(tx));
        let frames: Vec<Bytes> = (0..200usize).map(|i| frame((i % 250) as u8 + 1, 1 + (i * 997) % 20_000)).collect();
        let writer = tokio::spawn(writer_task(wr, rx, handle.clone()));
        for f in &frames {
            handle.queue_frame(f);
        }
        handle.queue_msg(OutMsg::Close);
        let mut wire = Vec::new();
        client.read_to_end(&mut wire).await.unwrap();
        writer.await.unwrap();
        assert_eq!(wire, expected(&frames));
        assert_eq!(handle.out.0.gate.queued.load(Ordering::Relaxed), 0);
    }
}

#[cfg(test)]
mod config_frame_cache_tests {
    use super::*;

    /// A configuration packet that cannot fit vanilla's frame caps is a
    /// connection-ending error, not an empty frame in the batch.
    #[test]
    fn oversized_configuration_packet_is_an_error() {
        let result = frame_bodies(&[vec![0u8; codec::MAX_FRAME_LENGTH + 1]], None);
        assert!(result.is_err());
    }
    /// `config_frames_for` must not build the variant the join did not ask for: `full`'s bodies SNBT-parse every
    /// registry entry (~30 ms in a debug build), which would land inside a negotiated client's configuration
    /// handshake (a testkit join's `until` loop spends one server tick per millisecond of that wait; the
    /// 30-tick sculk-sensor active window of `vibration_queue_restart` is one victim). The laziness below is
    /// checked structurally, not by timing.
    #[test]
    fn a_join_builds_only_its_own_variant() {
        let shared = net();
        let negotiated = shared.config_frames_for(Some(256), true).unwrap();
        {
            let cache = shared.config_frames.lock();
            let c = cache.as_ref().unwrap();
            assert!(c.negotiated.is_some(), "the asked-for variant is built");
            assert!(c.full.is_none(), "the other variant stays unbuilt");
        }
        // A later join for the same inputs reuses the cached list.
        let again = shared.config_frames_for(Some(256), true).unwrap();
        assert!(Arc::ptr_eq(&negotiated, &again));
        // A client that does not know our packs then materialises `full` — and `negotiated` stays cached.
        let full = shared.config_frames_for(Some(256), false).unwrap();
        let cache = shared.config_frames.lock();
        let c = cache.as_ref().unwrap();
        assert!(Arc::ptr_eq(c.negotiated.as_ref().unwrap(), &negotiated));
        assert!(Arc::ptr_eq(c.full.as_ref().unwrap(), &full));
    }

    /// Frames the way `Io::send` produces them: the connection's `FrameDecoder` (threshold set as login does) encodes each body.
    fn io_send_frames(bodies: &[Vec<u8>], threshold: Option<usize>) -> Vec<Bytes> {
        let mut dec = FrameDecoder::new();
        if let Some(t) = threshold {
            dec.set_threshold(t);
        }
        bodies
            .iter()
            .map(|body| {
                let mut out = Vec::new();
                let _ = dec.encode(body, &mut out);
                Bytes::from(out)
            })
            .collect()
    }

    fn net() -> Arc<NetShared> {
        let (inbound, _rx) = crossbeam_channel::unbounded::<NetEvent>();
        NetShared::new(inbound)
    }

    #[test]
    fn config_frames_match_io_send_bytes_for_both_variants() {
        for threshold in [None, Some(0), Some(256)] {
            let full = config_variant(None, None, None, None, None, threshold, false).unwrap();
            let negotiated = config_variant(None, None, None, None, None, threshold, true).unwrap();
            let expected_full = io_send_frames(&config_registry_bodies(None, None, None, None, None, false).unwrap(), threshold);
            let expected_neg = io_send_frames(&config_registry_bodies(None, None, None, None, None, true).unwrap(), threshold);
            assert_eq!(full, expected_full, "full variant, threshold {threshold:?}");
            assert_eq!(negotiated, expected_neg, "negotiated variant, threshold {threshold:?}");
        }
    }

    #[test]
    fn cached_config_frames_equal_a_fresh_build() {
        let shared = net();
        for threshold in [None, Some(256)] {
            for negotiated in [false, true] {
                let cached = shared.config_frames_for(threshold, negotiated).unwrap();
                let fresh = config_variant(None, None, None, None, None, threshold, negotiated).unwrap();
                assert_eq!(*cached, fresh, "negotiated={negotiated}, threshold {threshold:?}");
                let again = shared.config_frames_for(threshold, negotiated).unwrap();
                assert!(Arc::ptr_eq(&cached, &again), "a second join reuses the cache");
            }
        }
    }

    /// `set_enchantment_ids` writes the process-wide wire-id limit; tests that install ids take this lock.
    static ENCHANTMENT_ORDER: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The enchantment list the server sends bounds the enchantment ids an item component may carry: a datapack
    /// enchantment appended to the registry is accepted, the id past the sent list is not.
    #[test]
    fn installed_enchantment_ids_bound_the_item_component_ids() {
        let _lock = ENCHANTMENT_ORDER.lock().unwrap_or_else(|e| e.into_inner());
        let shared = net();
        let vanilla = mc_data::synced::ALL.iter().find(|r| r.name == "minecraft:enchantment").expect("registry").entries.len();
        let ids: Vec<String> = (0..vanilla + 2).map(|i| format!("pack:e{i}")).collect();
        shared.set_enchantment_ids(Arc::new(ids));
        let enchantments = |id: i32| {
            use mc_protocol::Encode;
            let mut bytes = Vec::new();
            mc_protocol::VarInt(1).encode(&mut bytes);
            mc_protocol::VarInt(id).encode(&mut bytes);
            mc_protocol::VarInt(1).encode(&mut bytes);
            mc_protocol::DataComponent::decode_typed(
                mc_protocol::item::component_id("enchantments").expect("component"),
                &mut bytes.as_slice(),
            )
        };
        let accepted = enchantments(vanilla as i32 + 1);
        let refused = enchantments(vanilla as i32 + 2);
        mc_protocol::item::clear_registry_len("minecraft:enchantment");
        assert!(accepted.is_ok(), "{accepted:?}");
        assert!(refused.is_err());
    }

    #[test]
    fn config_frames_follow_the_enchantment_order() {
        let _lock = ENCHANTMENT_ORDER.lock().unwrap_or_else(|e| e.into_inner());
        let shared = net();
        let before_full = shared.config_frames_for(None, false).unwrap();
        let before_neg = shared.config_frames_for(None, true).unwrap();
        let ids = vec!["minecraft:sharpness".to_string()];
        shared.set_enchantment_ids(Arc::new(ids.clone()));
        let after_full = shared.config_frames_for(None, false).unwrap();
        let after_neg = shared.config_frames_for(None, true).unwrap();
        assert!(!Arc::ptr_eq(&before_full, &after_full), "a new enchantment list rebuilds the frames");
        assert!(!Arc::ptr_eq(&before_neg, &after_neg), "the negotiated variant rebuilds too");
        assert_eq!(*after_full, config_variant(None, Some(&ids), None, None, None, None, false).unwrap());
        assert_eq!(*after_neg, config_variant(None, Some(&ids), None, None, None, None, true).unwrap());
        assert_ne!(*before_full, *after_full, "the new order reaches the registry data");
        mc_protocol::item::clear_registry_len("minecraft:enchantment");
    }

    #[test]
    fn config_frames_follow_pack_synced_registries() {
        let shared = net();
        let before = shared.config_frames_for(None, true).unwrap();
        let dmg_reg = mc_data::synced::ALL
            .iter()
            .find(|r| r.name == "minecraft:damage_type")
            .expect("damage_type registry");
        let mut ids: Vec<String> = dmg_reg.entries.iter().map(|s| (*s).to_string()).collect();
        ids.push("test:frostbite".to_string());
        let mut payload = mc_nbt::Compound::new();
        payload.put_str("message_id", "test.frostbite");
        let mut data = FxHashMap::default();
        data.insert("test:frostbite".to_string(), mc_nbt::Tag::Compound(payload));
        let mut map = PackSyncedRegistries::default();
        map.insert("minecraft:damage_type".to_string(), PackSyncedRegistry { ids, data });
        shared.set_pack_synced_registries(Some(Arc::new(map)));
        let after = shared.config_frames_for(None, true).unwrap();
        assert!(!Arc::ptr_eq(&before, &after), "pack registry overlay must invalidate config frames");
        let bodies = config_registry_bodies(
            None,
            None,
            None,
            shared.pack_synced_registries().as_deref(),
            None,
            true,
        )
        .unwrap();
        let found = bodies.iter().any(|b| {
            let mut r = b.as_slice();
            if VarInt::decode(&mut r).ok().map(|v| v.0) != Some(cfgpkt::RegistryData::ID) {
                return false;
            }
            let Ok(reg) = mc_protocol::Identifier::decode(&mut r) else {
                return false;
            };
            if reg.to_string() != "minecraft:damage_type" {
                return false;
            }
            let Ok(count) = VarInt::decode(&mut r).map(|v| v.0 as usize) else {
                return false;
            };
            let mut hit = false;
            for _ in 0..count {
                let Ok(id) = mc_protocol::Identifier::decode(&mut r) else {
                    return false;
                };
                let Ok(has_data) = bool::decode(&mut r) else {
                    return false;
                };
                if has_data && mc_protocol::nbt_helpers::read_tag(&mut r).is_err() {
                    return false;
                }
                if id.to_string() == "test:frostbite" && has_data {
                    hit = true;
                }
            }
            hit
        });
        shared.set_pack_synced_registries(None);
        assert!(found, "negotiated RegistryData must include pack-added damage_type payload");
    }

    #[test]
    fn negotiated_registry_sync_sends_data_for_pack_new_and_replaced_entries() {
        let dir = std::env::temp_dir().join(format!("beichen-net-overlay-neg-{}", std::process::id()));
        let pack = dir.join("pack");
        let _ = std::fs::remove_dir_all(&pack);
        std::fs::create_dir_all(pack.join("data/custom/worldgen/biome")).unwrap();
        std::fs::create_dir_all(pack.join("data/minecraft/worldgen/biome")).unwrap();
        std::fs::create_dir_all(pack.join("data/custom/tags/block")).unwrap();
        std::fs::write(
            pack.join("pack.mcmeta"),
            r#"{"pack":{"description":"neg sync test","min_format":1,"max_format":200}}"#,
        ).unwrap();
        std::fs::write(
            pack.join("data/custom/worldgen/biome/neon.json"),
            r##"{"has_precipitation":true,"temperature":0.7,"downfall":0.5,"effects":{"water_color":"#123456"}}"##,
        ).unwrap();
        std::fs::write(
            pack.join("data/minecraft/worldgen/biome/plains.json"),
            r##"{"has_precipitation":true,"temperature":1.9,"downfall":0.2,"effects":{"water_color":"#654321"}}"##,
        ).unwrap();
        std::fs::write(
            pack.join("data/custom/tags/block/special.json"),
            r#"{"replace":false,"values":["minecraft:stone"]}"#,
        ).unwrap();

        let stack = mc_data::pack::PackStack::open_strict(&[pack.clone()]).unwrap();
        let set = mc_data::registry_set::RegistrySet::load_from_stack(&stack, |_| Vec::new()).unwrap();
        let tag_ov = mc_data::tags::TagOverlay::load_from_stack(&stack, None).unwrap();

        let mut ench_ids: Vec<String> = mc_data::synced::ALL
            .iter()
            .find(|r| r.name == "minecraft:enchantment")
            .unwrap()
            .entries
            .iter()
            .map(|s| s.to_string())
            .collect();
        ench_ids.push("custom:zap".to_string());
        let mut ench_data = FxHashMap::default();
        let mut zap_c = mc_nbt::Compound::new();
        zap_c.insert("weight", mc_nbt::Tag::Int(5));
        ench_data.insert("custom:zap".to_string(), mc_nbt::Tag::Compound(zap_c));

        let bodies = config_registry_bodies(
            Some(&set),
            Some(&ench_ids),
            Some(&ench_data),
            None,
            Some(&tag_ov),
            true,
        )
        .unwrap();

        // Decode biome, enchantment, and UpdateTags packets from negotiated bodies.
        let mut checked_biome = false;
        let mut checked_ench = false;
        let mut checked_tags = false;
        for body in &bodies {
            let mut slice = body.as_slice();
            let pid = VarInt::decode(&mut slice).unwrap().0;
            if pid == cfgpkt::RegistryData::ID {
                let reg = mc_protocol::Identifier::decode(&mut slice).unwrap().to_string();
                let count = VarInt::decode(&mut slice).unwrap().0 as usize;
                let mut entries: Vec<(String, bool)> = Vec::with_capacity(count);
                for _ in 0..count {
                    let id = mc_protocol::Identifier::decode(&mut slice).unwrap().to_string();
                    let has_data = bool::decode(&mut slice).unwrap();
                    if has_data {
                        let _ = mc_protocol::nbt_helpers::read_tag(&mut slice).unwrap();
                    }
                    entries.push((id, has_data));
                }
                if reg == "minecraft:worldgen/biome" {
                    checked_biome = true;
                    let neon = entries.iter().find(|(id, _)| id == "custom:neon").unwrap();
                    assert!(neon.1, "pack-new biome must carry data in negotiated mode");
                    let plains = entries.iter().find(|(id, _)| id == "minecraft:plains").unwrap();
                    assert!(plains.1, "pack-replaced biome must carry data in negotiated mode");
                    let badlands = entries.iter().find(|(id, _)| id == "minecraft:badlands").unwrap();
                    assert!(!badlands.1, "untouched vanilla biome must omit data in negotiated mode");
                } else if reg == "minecraft:enchantment" {
                    checked_ench = true;
                    let zap = entries.iter().find(|(id, _)| id == "custom:zap").unwrap();
                    assert!(zap.1, "pack-new enchantment must carry data in negotiated mode");
                    let sharp = entries.iter().find(|(id, _)| id == "minecraft:sharpness").unwrap();
                    assert!(!sharp.1, "untouched vanilla enchantment must omit data in negotiated mode");
                }
            } else if pid == cfgpkt::UpdateTags::ID {
                checked_tags = true;
                let reg_count = VarInt::decode(&mut slice).unwrap().0 as usize;
                let mut found_special = false;
                for _ in 0..reg_count {
                    let reg = mc_protocol::Identifier::decode(&mut slice).unwrap().to_string();
                    let tag_count = VarInt::decode(&mut slice).unwrap().0 as usize;
                    for _ in 0..tag_count {
                        let tag_id = mc_protocol::Identifier::decode(&mut slice).unwrap().to_string();
                        let id_count = VarInt::decode(&mut slice).unwrap().0 as usize;
                        for _ in 0..id_count {
                            let _ = VarInt::decode(&mut slice).unwrap();
                        }
                        if reg == "minecraft:block" && tag_id == "custom:special" && id_count > 0 {
                            found_special = true;
                        }
                    }
                }
                assert!(found_special, "custom block tag must appear in UpdateTags");
            }
        }
        assert!(checked_biome && checked_ench && checked_tags);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ops_level_follows_the_file_and_published_saves() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-net-ops-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ops.toml");
        let alice = Uuid::from_u128(1);
        let bob = Uuid::from_u128(2);
        let shared = net();

        // The file is absent: nobody is op.
        assert_eq!(shared.ops_level(&path, &alice, "Alice"), 0);
        // The file appears (an external edit): the next join sees it.
        std::fs::write(&path, format!("[[ops]]\nname = \"Alice\"\nuuid = \"{alice}\"\nlevel = 4\n")).unwrap();
        assert_eq!(shared.ops_level(&path, &alice, "Alice"), 4);
        // The server opens Bob and publishes before the fs-writer lands the file: the join sees the save.
        let mut ops = OpsFile::load(&path);
        assert!(ops.op(bob, "Bob", 4));
        shared.publish_ops(&path, &ops);
        assert_eq!(shared.ops_level(&path, &bob, "Bob"), 4);
        assert_eq!(shared.ops_level(&path, &alice, "Alice"), 4);
        // The save lands: the file now matches the published list.
        std::fs::write(&path, ops.render().unwrap()).unwrap();
        assert_eq!(shared.ops_level(&path, &bob, "Bob"), 4);
        // Another external edit removes Alice: the next join sees that too.
        std::fs::write(&path, format!("[[ops]]\nname = \"Bob\"\nuuid = \"{bob}\"\nlevel = 4\n")).unwrap();
        assert_eq!(shared.ops_level(&path, &alice, "Alice"), 0);
        assert_eq!(shared.ops_level(&path, &bob, "Bob"), 4);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod inbound_gate_tests {
    use super::*;

    fn shared() -> (Arc<NetShared>, crossbeam_channel::Receiver<NetEvent>) {
        let (tx, rx) = crossbeam_channel::unbounded::<NetEvent>();
        (NetShared::new(tx), rx)
    }

    /// A flooded connection whose consumer never drains is refused at the packet bound and cannot queue a byte
    /// more; a normal connection beside it keeps queueing, and its `Disconnected` lifecycle event lands uncharged.
    #[test]
    fn a_stalled_flooded_connection_is_cut_off_without_touching_others() {
        let (shared, rx) = shared();
        let flood_gate = InGate::new();
        let mut sent = 0usize;
        while shared.queue_play_packet(9, 0x10, Bytes::from_static(b"abcdefghijklmnopqrst"), &flood_gate) {
            sent += 1;
        }
        assert_eq!(sent, MAX_IN_BACKLOG_PACKETS, "the flood is refused exactly at the packet bound");
        assert_eq!(flood_gate.packets.load(Ordering::Relaxed), sent);
        assert_eq!(
            flood_gate.bytes.load(Ordering::Relaxed),
            sent * (20 + IN_PACKET_COST),
            "memory held for the flooded connection is bounded",
        );

        // Other connections are unaffected, and lifecycle events are never charged or dropped.
        let other_gate = InGate::new();
        assert!(shared.queue_play_packet(10, 0x10, Bytes::from_static(b"ok"), &other_gate));
        let _ = shared.inbound.send(NetEvent::Disconnected(9));
        let mut saw_packet_10 = false;
        let mut saw_disconnect_9 = false;
        let mut drained = 0usize;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                NetEvent::Packet { conn, .. } if conn == 10 => saw_packet_10 = true,
                NetEvent::Disconnected(c) if c == 9 => saw_disconnect_9 = true,
                _ => {}
            }
            drained += 1;
        }
        assert_eq!(drained, sent + 2);
        assert!(saw_packet_10 && saw_disconnect_9);
        // Draining every queued event refunded every charge: the flooded gate is empty again.
        assert_eq!(flood_gate.packets.load(Ordering::Relaxed), 0);
        assert_eq!(flood_gate.bytes.load(Ordering::Relaxed), 0);
        assert_eq!(other_gate.packets.load(Ordering::Relaxed), 0);
    }

    /// The byte bound binds before the packet bound when payloads are large: two max-size frames fit, the third is
    /// refused, and refused packets charge nothing.
    #[test]
    fn large_payloads_hit_the_byte_bound_first() {
        let (shared, _rx) = shared();
        let gate = InGate::new();
        let big = Bytes::from(vec![0u8; 8 * 1024 * 1024]);
        assert!(shared.queue_play_packet(1, 0x10, big.clone(), &gate));
        assert!(shared.queue_play_packet(1, 0x10, big.clone(), &gate));
        assert!(!shared.queue_play_packet(1, 0x10, big, &gate), "a third 8 MiB body exceeds the byte bound");
        assert_eq!(gate.packets.load(Ordering::Relaxed), 2, "the refused packet is not charged");
    }

    /// A packet event that never reaches the tick thread (channel closed at shutdown) refunds its charge when the
    /// unsent event is dropped — send failures cannot leak budget.
    #[test]
    fn a_discarded_packet_event_refunds_its_charge() {
        let (tx, rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        let gate = InGate::new();
        drop(rx); // the tick thread is gone: every send fails
        assert!(shared.queue_play_packet(1, 0x10, Bytes::from_static(b"lost"), &gate));
        assert_eq!(gate.packets.load(Ordering::Relaxed), 0);
        assert_eq!(gate.bytes.load(Ordering::Relaxed), 0);
    }

    /// One channel keeps global FIFO: packets and control events of any connection dispatch in send order.
    #[test]
    fn charged_packets_keep_fifo_with_control_events() {
        let (shared, rx) = shared();
        let gate = InGate::new();
        let _ = shared.inbound.send(NetEvent::Connected(1));
        assert!(shared.queue_play_packet(1, 0x10, Bytes::from_static(b"a"), &gate));
        let _ = shared.inbound.send(NetEvent::Disconnected(1));
        let order: Vec<&'static str> = (0..3)
            .map(|_| match rx.try_recv().expect("three events queued") {
                NetEvent::Connected(_) => "connected",
                NetEvent::Packet { .. } => "packet",
                NetEvent::Disconnected(_) => "disconnected",
                _ => "other",
            })
            .collect();
        assert_eq!(order, ["connected", "packet", "disconnected"]);
    }
}

#[cfg(test)]
mod connection_limit_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    fn conn_handle(tx: mpsc::UnboundedSender<OutMsg>) -> ConnHandle {
        ConnHandle {
            id: 1,
            tx: tx.clone(),
            addr: "127.0.0.1:0".parse().unwrap(),
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Mutex::new(None),
            name: Mutex::new(None),
            out: OutBatch::new(tx),
            protocol: ClientProtocol::Java777,
            sink: false,
        }
    }

    /// A server-side `Io` over loopback. The client half and the write half stay open, so the server never sees EOF
    /// and the frames it sends are readable on `out`.
    async fn io_pair() -> (Io, TcpStream, mpsc::UnboundedReceiver<OutMsg>, tokio::net::tcp::OwnedWriteHalf) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let (rd, wr) = server.into_split();
        let (tx, out) = mpsc::unbounded_channel();
        (Io::new(rd, Arc::new(conn_handle(tx))), client, out, wr)
    }

    /// A disconnect on a connection that never answers (here still in handshake) releases its `ConnSlot`
    /// within the bounded drain, not after the 30 s read timeout.
    #[tokio::test]
    async fn disconnect_releases_the_conn_slot_without_peer_progress() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (server, addr) = listener.accept().await.unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        let cfg = Arc::new(Config::default());
        let slots = ConnSlots::new(1, 1);
        let slot = slots.admit(addr.ip()).expect("one free slot");
        let task_shared = shared.clone();
        let task = tokio::spawn(async move {
            let _slot = slot;
            let _ = run_connection(server, addr, 77, cfg, task_shared.clone()).await;
            task_shared.conns.lock().remove(&77);
            let _ = task_shared.inbound.send(NetEvent::Disconnected(77));
        });
        for _ in 0..100 {
            if shared.handle(77).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let handle = shared.handle(77).expect("connection registered");
        handle.queue_disconnect(
            mc_data::packets::play::clientbound::DISCONNECT,
            Text::literal("kick"),
        );
        tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .expect("the connection task ends within the bounded drain")
            .unwrap();
        assert_eq!(slots.open.lock().total, 0, "the ConnSlot is released");
        assert!(shared.conns.lock().is_empty());
        drop(client);
    }

    /// Play keeps vanilla's `ReadTimeoutHandler(30)` (`ServerConnectionListener`), whose expiry only closes the
    /// channel (`Connection, 382-395`): the read ends at the deadline and no packet is queued.
    #[tokio::test(start_paused = true)]
    async fn play_read_timeout_closes_without_a_packet() {
        let (mut io, _client, mut out, _wr) = io_pair().await;
        {
            let read = io.next();
            tokio::pin!(read);
            tokio::select! {
                biased;
                result = &mut read => panic!("play read ended before the timeout: {result:?}"),
                _ = tokio::time::sleep(Duration::from_secs(29)) => {}
            }
            tokio::time::advance(Duration::from_secs(2)).await;
            let result = read.as_mut().await;
            assert!(result.is_err(), "the play read ends at PRE_PLAY_READ_TIMEOUT");
        }
        assert!(!io.handle.terminal.load(Ordering::Relaxed), "a read timeout queues no terminal packet");
        assert!(out.try_recv().is_err(), "a play read timeout closes without any packet");
    }

    /// A server keeps vanilla's 30 s read deadline unless a test shortens or lengthens it with
    /// `NetShared::set_read_timeout`, and a connection's `Io` takes the server's value: the knob moves the real deadline.
    #[tokio::test(start_paused = true)]
    async fn the_servers_read_timeout_defaults_to_vanillas_and_moves_the_deadline() {
        let (tx, _rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        assert_eq!(shared.read_timeout(), Duration::from_secs(30), "ServerConnectionListener");

        shared.set_read_timeout(Duration::from_secs(120));
        let (io, _client, _out, _wr) = io_pair().await;
        let mut io = io.with_read_timeout(shared.read_timeout());
        let read = io.next();
        tokio::pin!(read);
        tokio::select! {
            biased;
            result = &mut read => panic!("the read ended before the 120 s deadline: {result:?}"),
            _ = tokio::time::sleep(Duration::from_secs(100)) => {}
        }
        tokio::time::advance(Duration::from_secs(21)).await;
        let result = read.as_mut().await;
        assert!(
            result.unwrap_err().to_string().contains("no socket read progress for 120s"),
            "the deadline is the server's, and the error names it"
        );
    }

    async fn settle_io() {
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
    }

    async fn trickled_frame_survives_the_read_idle_deadline(play: bool) {
        let (mut io, mut client, _out, _wr) = io_pair().await;
        let read = async {
            if play {
                io.next().await
            } else {
                next_pre_play(&mut io).await
            }
        };
        tokio::pin!(read);
        // Frame length 2, packet id 0, one payload byte. Three raw reads
        // span 40 s, but no gap reaches the 30 s idle deadline.
        client.write_all(&[2]).await.unwrap();
        settle_io().await;
        tokio::select! {
            biased;
            result = &mut read => panic!("frame ended before the first trickle: {result:?}"),
            _ = tokio::time::sleep(Duration::from_secs(20)) => {}
        }
        client.write_all(&[0]).await.unwrap();
        settle_io().await;
        tokio::select! {
            biased;
            result = &mut read => panic!("frame ended while bytes kept arriving: {result:?}"),
            _ = tokio::time::sleep(Duration::from_secs(20)) => {}
        }
        client.write_all(&[0]).await.unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(1), read)
            .await
            .expect("the completed frame is returned")
            .expect("the trickled frame is accepted");
        assert_eq!(&frame[..], &[0, 0]);
    }

    /// Vanilla's timeout resets on raw reads before the splitter, not when
    /// a complete packet has been assembled (`Connection`).
    #[tokio::test(start_paused = true)]
    async fn play_frame_trickled_over_thirty_seconds_is_accepted() {
        trickled_frame_survives_the_read_idle_deadline(true).await;
    }

    #[tokio::test(start_paused = true)]
    async fn pre_play_frame_trickled_over_thirty_seconds_is_accepted() {
        trickled_frame_survives_the_read_idle_deadline(false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn pre_play_read_timeout_still_ends_a_silent_socket() {
        let (mut io, _client, mut out, _wr) = io_pair().await;
        {
            let read = next_pre_play(&mut io);
            tokio::pin!(read);
            tokio::time::advance(PRE_PLAY_READ_TIMEOUT + Duration::from_secs(1)).await;
            assert!(read.as_mut().await.is_err());
        }
        assert!(!io.handle.terminal.load(Ordering::Relaxed));
        assert!(out.try_recv().is_err(), "handshake/status timeout closes without a packet");
    }

    /// `ServerStatusPacketListenerImpl.handleStatusRequest` answers the first request and disconnects on the
    /// second. The status phase used to answer every request for as long as the client kept sending, each frame
    /// getting a fresh idle timeout.
    #[tokio::test]
    async fn netcrash_second_status_request_ends_the_status_phase() {
        let (tx, _rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        let cfg = Config::default();
        let (mut io, mut client, mut out, _wr) = io_pair().await;
        // Two `StatusRequest` frames: length 1, packet id 0x00.
        client.write_all(&[1, 0, 1, 0]).await.unwrap();
        let done = tokio::time::timeout(Duration::from_secs(5), run_status(&mut io, &cfg, &shared)).await;
        assert!(matches!(done, Ok(Ok(()))), "the status phase ends after the second request");
        let frames = drain_frames_until_close(&mut out);
        let ids: Vec<_> = frames.iter().flat_map(|frame| queued_frame_ids(frame)).collect();
        assert_eq!(ids, [stpkt::StatusResponse::ID], "only the first request is answered before Close");
    }

    /// Vanilla's `IdDispatchCodec` throws on an unknown status id and the
    /// connection closes instead of resetting the 30-second idle timeout.
    #[tokio::test]
    async fn netcrash_unknown_status_packet_closes_immediately() {
        let (tx, _rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        let cfg = Config::default();
        let (mut io, mut client, _out, wr) = io_pair().await;
        drop(wr);
        client.write_all(&[1, 0x7f]).await.unwrap(); // unknown status packet id 127
        let done = tokio::time::timeout(Duration::from_secs(1), run_status(&mut io, &cfg, &shared)).await;
        assert!(matches!(done, Ok(Err(_))), "unknown status id must fail decoding, not pin the slot");
        assert!(done.unwrap().unwrap_err().to_string().contains("unknown packet id"));
        drop(io);
        let mut byte = [0u8; 1];
        let eof = tokio::time::timeout(Duration::from_secs(1), client.read(&mut byte)).await.unwrap().unwrap();
        assert_eq!(eof, 0, "the status socket closes after the decoder fault");
    }

    /// The login phase has a total deadline (`ServerLoginPacketListenerImpl, 72-82`, `MAX_TICKS_BEFORE_LOGIN`).
    /// A client that goes silent before `LoginAcknowledged` is not waited on past the deadline.
    #[tokio::test]
    async fn netcrash_login_frame_wait_ends_at_the_login_deadline() {
        let (mut io, _client, mut out, _wr) = io_pair().await;
        let deadline = std::time::Instant::now() + Duration::from_millis(200);
        let res = tokio::time::timeout(Duration::from_secs(5), next_login_frame(&mut io, deadline)).await;
        assert!(matches!(res, Ok(Err(_))), "the wait ends with an error at the deadline");
        assert!(io.handle.terminal.load(Ordering::Relaxed), "login timeout queues a terminal close");
        let Ok(OutMsg::Frame(frame)) = out.try_recv() else { panic!("login timeout writes its disconnect frame") };
        assert!(
            frame.windows(33).any(|w| w == b"multiplayer.disconnect.slow_login"),
            "the slow-login deadline sends vanilla's slow_login reason"
        );
        assert!(matches!(out.try_recv(), Ok(OutMsg::Close)), "login disconnect is flushed before close");
    }

    /// `Connection.exceptionCaught` answers a `ReadTimeoutHandler` expiry with `disconnect(Component)`
    /// (`Connection`), which only closes the channel (`Connection`): no packet is sent in
    /// any phase. In login the packet would be the login Disconnect; here nothing may be queued.
    #[tokio::test(start_paused = true)]
    async fn login_read_timeout_closes_without_a_packet() {
        let (mut io, _client, mut out, _wr) = io_pair().await;
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        let result = {
            let read = next_login_frame(&mut io, deadline);
            tokio::pin!(read);
            tokio::time::advance(PRE_PLAY_READ_TIMEOUT + Duration::from_secs(1)).await;
            tokio::time::timeout(Duration::from_secs(1), read.as_mut()).await
        };
        assert!(matches!(result, Ok(Err(_))), "login ends at the raw-read deadline");
        assert!(!io.handle.terminal.load(Ordering::Relaxed), "a read timeout queues no terminal packet");
        assert!(out.try_recv().is_err(), "a login read timeout closes without any packet");
    }

    /// Same vanilla path as login (`Connection, 382-395`): a raw-read expiry in configuration closes the
    /// channel and sends nothing. The keepalive timer is pushed a full interval out so the read branch is the one that
    /// fires at 30 s (vanilla races the same two timers).
    #[tokio::test(start_paused = true)]
    async fn configuration_read_timeout_closes_without_a_packet() {
        let (mut io, _client, mut out, _wr, _shared, _cfg, _events) = configuration_fixture(false).await;
        let mut ka = ConfigKeepAlive::new();
        // Past 31 s, so no keepalive falls due either: this exercises the read branch alone.
        ka.last = tokio::time::Instant::now() + ConfigKeepAlive::INTERVAL * 4;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut info = ClientInfo::default();
        let mut brand = None;
        let mut channels = BTreeSet::new();
        let result = {
            let read = await_finish_configuration(&mut io, &mut ka, &mut info, &mut brand, &mut channels, deadline);
            tokio::pin!(read);
            tokio::time::advance(PRE_PLAY_READ_TIMEOUT + Duration::from_secs(1)).await;
            tokio::time::timeout(Duration::from_secs(1), read.as_mut()).await
        };
        assert!(matches!(result, Ok(Err(_))), "configuration ends at the raw-read deadline");
        assert!(!io.handle.terminal.load(Ordering::Relaxed), "a read timeout queues no terminal packet");
        assert!(out.try_recv().is_err(), "a configuration read timeout closes without any packet");
    }

    /// The configuration keepalive is where vanilla's timeout packet comes from: a second due keepalive with the first
    /// unanswered sends `TIMEOUT_DISCONNECTION_MESSAGE` = `disconnect.timeout` before closing
    /// (`ServerCommonPacketListenerImpl, 118-130`; ticked during configuration,
    /// `ServerConfigurationPacketListenerImpl`).
    #[tokio::test(start_paused = true)]
    async fn configuration_keepalive_timeout_sends_disconnect_timeout() {
        let (mut io, _client, mut out, _wr, _shared, _cfg, _events) = configuration_fixture(false).await;
        let mut ka = ConfigKeepAlive::new();
        ka.pending = true;
        ka.last = tokio::time::Instant::now() - ConfigKeepAlive::INTERVAL;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let mut info = ClientInfo::default();
        let mut brand = None;
        let mut channels = BTreeSet::new();
        let result = await_finish_configuration(&mut io, &mut ka, &mut info, &mut brand, &mut channels, deadline).await;
        assert!(result.is_err(), "the unanswered keepalive ends configuration");
        assert!(io.handle.terminal.load(Ordering::Relaxed));
        match out.try_recv() {
            Ok(OutMsg::Disconnect { packet_id, reason }) => {
                assert_eq!(packet_id, mc_data::packets::configuration::clientbound::DISCONNECT);
                assert_eq!(reason, Text::translatable("disconnect.timeout"));
            }
            other => panic!("expected the configuration Disconnect, got {:?}", other.is_ok()),
        }
    }

    /// A silent socket that hits the read deadline is closed with no bytes written and releases its `ConnSlot`
    /// (`Connection, 382-395`: `channel.close()` only). The writer is aborted by `run_connection`, not
    /// waited on, so the slot does not depend on the peer.
    #[tokio::test(start_paused = true)]
    async fn read_timeout_closes_the_socket_without_a_packet_and_releases_the_slot() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (server, addr) = listener.accept().await.unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        let cfg = Arc::new(Config::default());
        let slots = ConnSlots::new(1, 1);
        let slot = slots.admit(addr.ip()).expect("one free slot");
        let task_shared = shared.clone();
        let task = tokio::spawn(async move {
            let _slot = slot;
            let _ = run_connection(server, addr, 78, cfg, task_shared.clone()).await;
            task_shared.conns.lock().remove(&78);
        });
        let mut byte = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_secs(60), client.read(&mut byte)).await;
        assert!(matches!(read, Ok(Ok(0))), "the client sees a bare EOF, no packet: {read:?}");
        tokio::time::timeout(Duration::from_secs(5), task).await.expect("the connection task ends").unwrap();
        assert_eq!(slots.open.lock().total, 0, "the ConnSlot is released");
        assert!(shared.conns.lock().is_empty());
    }

    async fn configuration_fixture(resource_pack: bool) -> (
        Io,
        TcpStream,
        mpsc::UnboundedReceiver<OutMsg>,
        tokio::net::tcp::OwnedWriteHalf,
        Arc<NetShared>,
        Arc<Config>,
        crossbeam_channel::Receiver<NetEvent>,
    ) {
        let (tx, events) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        let mut cfg = Config::default();
        cfg.join_timeout_ticks = 1;
        if resource_pack {
            cfg.resource_pack = config::ResourcePackConfig {
                url: "https://packs.example.test/beichen.zip".into(),
                sha1: "0123456789abcdef0123456789abcdef01234567".into(),
                id: "6a0b1c2d-3e4f-4a5b-8c6d-7e8f90a1b2c3".into(),
                required: false,
                prompt: String::new(),
                hash: String::new(),
            };
        }
        let (io, client, out, wr) = io_pair().await;
        (io, client, out, wr, shared, Arc::new(cfg), events)
    }

    fn configuration_profile() -> Profile {
        Profile {
            uuid: Uuid::nil(),
            name: "ConfigDeadline".into(),
            properties: Vec::new(),
            address: "127.0.0.1:12345".parse().unwrap(),
        }
    }

    fn configuration_handshake() -> Handshake {
        Handshake { host: "127.0.0.1".into(), port: 25565, protocol_version: mc_data::PROTOCOL_VERSION }
    }

    fn queued_configuration_messages(out: &mut mpsc::UnboundedReceiver<OutMsg>) -> (bool, bool) {
        let (mut disconnect, mut resource_pack_push) = (false, false);
        while let Ok(msg) = out.try_recv() {
            match msg {
                OutMsg::Disconnect { .. } => disconnect = true,
                OutMsg::Frame(frame) => {
                    let mut framed = &frame[..];
                    if let Ok(VarInt(len)) = VarInt::decode(&mut framed) {
                        let payload = &framed[..len as usize];
                        if let Ok(VarInt(id)) = VarInt::decode(&mut &payload[..]) {
                            resource_pack_push |= id == cfgpkt::ResourcePackPush::ID;
                        }
                    }
                }
                OutMsg::EnableEncryption { .. }
                | OutMsg::Close
                | OutMsg::Quiesce
                | OutMsg::JavaPacketForBedrock { .. }
                | OutMsg::BedrockNative(_) => {}
            }
        }
        (disconnect, resource_pack_push)
    }

    fn queued_configuration_packet(frame: Bytes) -> Option<(i32, BytesMut)> {
        let mut decoder = FrameDecoder::new();
        let mut buf = BytesMut::from(&frame[..]);
        let frame = decoder.decode_one(&mut buf).ok()??;
        let mut raw = &frame[..];
        let id = VarInt::decode(&mut raw).ok()?.0;
        Some((id, BytesMut::from(raw)))
    }

    async fn await_configuration_packet(
        out: &mut mpsc::UnboundedReceiver<OutMsg>,
        wanted: i32,
    ) -> BytesMut {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(5), out.recv())
                .await
                .expect("configuration did not queue the expected packet")
                .expect("configuration output channel closed");
            match msg {
                OutMsg::Frame(frame) => {
                    if let Some((id, body)) = queued_configuration_packet(frame) {
                        if id == wanted {
                            return body;
                        }
                    }
                }
                OutMsg::Disconnect { .. } => {
                    panic!("configuration disconnected while awaiting packet {wanted}")
                }
                OutMsg::EnableEncryption { .. }
                | OutMsg::Quiesce
                | OutMsg::JavaPacketForBedrock { .. }
                | OutMsg::BedrockNative(_) => {}
                OutMsg::Close => panic!("configuration closed while awaiting packet {wanted}"),
            }
        }
    }

    async fn await_configuration_keepalive(out: &mut mpsc::UnboundedReceiver<OutMsg>) -> i64 {
        let body = await_configuration_packet(out, cfgpkt::ClientboundKeepAlive::ID).await;
        let mut body = &body[..];
        cfgpkt::ClientboundKeepAlive::decode(&mut body)
            .expect("valid configuration keepalive")
            .id
    }

    async fn recv_configuration_event(
        events: crossbeam_channel::Receiver<NetEvent>,
    ) -> (crossbeam_channel::Receiver<NetEvent>, NetEvent) {
        tokio::task::spawn_blocking(move || {
            let event = events.recv().expect("configuration event arrived");
            (events, event)
        })
        .await
        .expect("configuration event waiter finished")
    }

    /// Phase 1 (`SynchronizeRegistriesTask`) has one total deadline from
    /// `join_timeout_ticks`; a silent client cannot pin a `ConnSlot` forever.
    #[tokio::test]
    async fn configuration_phase_one_ends_at_the_join_timeout() {
        let (mut io, _client, mut out, _wr, shared, cfg, _events) = configuration_fixture(false).await;
        let res = tokio::time::timeout(
            Duration::from_secs(10),
            run_configuration(
                &mut io,
                1,
                cfg,
                shared,
                configuration_profile(),
                configuration_handshake(),
            ),
        )
        .await;
        assert!(matches!(res, Ok(Err(_))), "phase 1 must end at its configured deadline, got {res:?}");
        assert!(queued_configuration_messages(&mut out).0, "the deadline queues a configuration Disconnect");
    }

    /// Vanilla has no resource-pack wall-clock deadline: `ACCEPTED` and
    /// `DOWNLOADED` are non-terminal (`ServerboundResourcePackPacket`),
    /// and only a missing configuration keepalive ends the wait
    /// (`ServerCommonPacketListenerImpl`). A client stalled after
    /// `ACCEPTED` is still disconnected when that keepalive expires.
    #[tokio::test]
    async fn configuration_resource_pack_stall_ends_at_the_keepalive_timeout() {
        let (io, mut client, mut out, _wr, shared, mut cfg, _events) = configuration_fixture(true).await;
        Arc::get_mut(&mut cfg).expect("unique configuration").join_timeout_ticks = 40;
        client.write_all(&[2, 7, 0]).await.unwrap();
        let task = tokio::spawn(async move {
            let mut io = io;
            run_configuration(
                &mut io,
                1,
                cfg,
                shared,
                configuration_profile(),
                configuration_handshake(),
            )
            .await
        });
        await_configuration_packet(&mut out, cfgpkt::ResourcePackPush::ID).await;
        let pack_id = Uuid::parse_str("6a0b1c2d-3e4f-4a5b-8c6d-7e8f90a1b2c3").unwrap();
        client
            .write_all(&wire_frame(
                cfgpkt::ServerboundResourcePack::ID,
                &cfgpkt::ServerboundResourcePack {
                    id: pack_id,
                    action: cfgpkt::resource_pack_action::ACCEPTED,
                },
            ))
            .await
            .unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(15)).await;
        await_configuration_keepalive(&mut out).await;

        tokio::time::advance(Duration::from_secs(14)).await;
        tokio::task::yield_now().await;
        assert!(!task.is_finished(), "the known-pack deadline must not end the pack phase");
        let res = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::time::advance(Duration::from_secs(1)).await;
            task.await
        })
        .await;
        assert!(matches!(res, Ok(Ok(Err(_)))), "the unanswered keepalive ends the pack phase, got {res:?}");
        assert!(queued_configuration_messages(&mut out).0, "keepalive timeout queues a Disconnect");
    }

    /// A client may spend 45 s of test time downloading after `ACCEPTED`, answer
    /// every keepalive, send `DOWNLOADED`, and then `SUCCESSFULLY_LOADED` to join.
    /// The old shared 30 s `join_timeout_ticks` deadline rejected this client;
    /// vanilla waits for the terminal status instead
    /// (`ServerConfigurationPacketListenerImpl`).
    #[tokio::test]
    async fn configuration_slow_resource_pack_progress_joins_after_old_deadline() {
        let (io, mut client, mut out, _wr, shared, mut cfg, events) = configuration_fixture(true).await;
        Arc::get_mut(&mut cfg).expect("unique configuration").join_timeout_ticks = 600;
        let pack_id = Uuid::parse_str(&cfg.resource_pack.id).unwrap();
        client.write_all(&[2, 7, 0]).await.unwrap();
        let mut task = tokio::spawn(async move {
            let mut io = io;
            run_configuration(
                &mut io,
                1,
                cfg,
                shared,
                configuration_profile(),
                configuration_handshake(),
            )
            .await
        });
        await_configuration_packet(&mut out, cfgpkt::ResourcePackPush::ID).await;
        client
            .write_all(&wire_frame(
                cfgpkt::ServerboundResourcePack::ID,
                &cfgpkt::ServerboundResourcePack {
                    id: pack_id,
                    action: cfgpkt::resource_pack_action::ACCEPTED,
                },
            ))
            .await
            .unwrap();
        tokio::time::pause();
        let pack_started = tokio::time::Instant::now();

        for _ in 0..3 {
            tokio::time::advance(Duration::from_secs(15)).await;
            let challenge = await_configuration_keepalive(&mut out).await;
            client
                .write_all(&wire_frame(
                    cfgpkt::ServerboundKeepAlive::ID,
                    &cfgpkt::ServerboundKeepAlive { id: challenge },
                ))
                .await
                .unwrap();
        }
        assert_eq!(pack_started.elapsed(), Duration::from_secs(45), "45 s of simulated download time elapsed");
        client
            .write_all(&wire_frame(
                cfgpkt::ServerboundResourcePack::ID,
                &cfgpkt::ServerboundResourcePack {
                    id: pack_id,
                    action: cfgpkt::resource_pack_action::DOWNLOADED,
                },
            ))
            .await
            .unwrap();

        // `DOWNLOADED` still does not finish vanilla's task. Keep the client
        // alive through another keepalive before its terminal status.
        tokio::time::advance(Duration::from_secs(15)).await;
        let challenge = await_configuration_keepalive(&mut out).await;
        client
            .write_all(&wire_frame(
                cfgpkt::ServerboundKeepAlive::ID,
                &cfgpkt::ServerboundKeepAlive { id: challenge },
            ))
            .await
            .unwrap();
        tokio::time::resume();
        client
            .write_all(&wire_frame(
                cfgpkt::ServerboundResourcePack::ID,
                &cfgpkt::ServerboundResourcePack {
                    id: pack_id,
                    action: cfgpkt::resource_pack_action::SUCCESSFULLY_LOADED,
                },
            ))
            .await
            .unwrap();

        let (events, event) = tokio::select! {
            biased;
            result = &mut task => {
                panic!("configuration ended before SpawnPrepare: {result:?}");
            }
            received = recv_configuration_event(events) => received,
        };
        let NetEvent::SpawnPrepare { reply, .. } = event else {
            panic!("expected SpawnPrepare after the terminal resource-pack status");
        };
        reply.send(()).expect("configuration still waits for spawn preparation");
        await_configuration_packet(&mut out, cfgpkt::FinishConfiguration::ID).await;
        client
            .write_all(&wire_frame(
                cfgpkt::ServerboundFinishConfiguration::ID,
                &cfgpkt::ServerboundFinishConfiguration,
            ))
            .await
            .unwrap();
        let (events, event) = tokio::select! {
            biased;
            result = &mut task => {
                panic!("configuration ended before Join: {result:?}");
            }
            received = recv_configuration_event(events) => received,
        };
        assert!(matches!(event, NetEvent::Join(_)), "the slow client reaches the player join");
        drop(events);
        client.shutdown().await.unwrap();
        let res = tokio::time::timeout(Duration::from_secs(5), task).await;
        assert!(matches!(res, Ok(Ok(Err(_)))), "play forwarding ends after the test client closes");
    }

    /// `PLAYER_SPAWN` stays held only while the client acknowledges `FinishConfiguration`. A client that keeps answering
    /// keepalives but never acks is ended at its deadline (`CONFIG_FINISH_TIMEOUT`), and its spawn hold with it.
    #[tokio::test]
    async fn unacknowledged_finish_configuration_ends_at_its_deadline() {
        let (mut io, _client, _out, _wr) = io_pair().await;
        let mut ka = ConfigKeepAlive::new();
        let mut info = ClientInfo {
            locale: "en_us".into(),
            view_distance: 10,
            chat_visibility: 0,
            chat_colors: true,
            skin_parts: 0x7f,
            main_hand: 1,
            text_filtering: false,
            allows_listing: true,
            particle_status: 0,
        };
        let (mut brand, mut channels) = (None, BTreeSet::new());
        let deadline = tokio::time::Instant::now() + Duration::from_millis(200);
        let res = tokio::time::timeout(
            Duration::from_secs(5),
            await_finish_configuration(&mut io, &mut ka, &mut info, &mut brand, &mut channels, deadline),
        )
        .await;
        assert!(matches!(res, Ok(Err(_))), "the wait ends with an error at the deadline");
    }

    /// `handleKeepAlive` (`ServerCommonPacketListenerImpl`): a response that does not echo the pending
    /// challenge is refused, which vanilla answers with a timeout disconnect.
    #[test]
    fn keepalive_answer_must_echo_the_pending_challenge() {
        let mut ka = ConfigKeepAlive::new();
        ka.challenge = 77;
        ka.pending = true;
        assert!(!ka.on_response(78), "a mismatched id is refused");
        assert!(ka.pending, "a refused id does not clear the pending challenge");
        assert!(ka.on_response(77));
        assert!(!ka.pending);
    }

    fn wire_frame(id: i32, packet: &impl Encode) -> Vec<u8> {
        let mut body = Vec::new();
        packet.encode(&mut body);
        let mut frame = Vec::new();
        codec::encode_frame(id, &body, None, &mut frame);
        frame
    }

    fn queued_frame_ids(frame: &Bytes) -> Vec<i32> {
        let mut decoder = FrameDecoder::new();
        let mut buf = BytesMut::from(&frame[..]);
        decoder
            .decode(&mut buf)
            .expect("valid queued frame")
            .into_iter()
            .map(|frame| {
                let mut raw = &frame[..];
                VarInt::decode(&mut raw).expect("queued packet id").0
            })
            .collect()
    }

    fn drain_frames_until_close(out: &mut mpsc::UnboundedReceiver<OutMsg>) -> Vec<Bytes> {
        let mut frames = Vec::new();
        loop {
            match out.try_recv() {
                Ok(OutMsg::Frame(frame)) => frames.push(frame),
                Ok(OutMsg::EnableEncryption { .. })
                | Ok(OutMsg::Quiesce)
                | Ok(OutMsg::JavaPacketForBedrock { .. })
                | Ok(OutMsg::BedrockNative(_)) => {}
                Ok(OutMsg::Close) => return frames,
                Ok(OutMsg::Disconnect { .. }) => panic!("unexpected disconnect packet before Close"),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => panic!("terminal Close was not queued"),
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => panic!("output channel disconnected"),
            }
        }
    }

    async fn read_wire_frame(client: &mut TcpStream, decoder: &mut FrameDecoder, buf: &mut BytesMut) -> BytesMut {
        loop {
            if let Some(frame) = decoder.decode_one(buf).expect("valid status frame") {
                return frame;
            }
            let n = client.read_buf(buf).await.expect("status socket readable");
            assert_ne!(n, 0, "EOF arrived before the queued status frame was written");
        }
    }

    /// BMC-11's live repro through the complete connection driver: handshake,
    /// StatusRequest, then PingRequest. Vanilla writes the pong and only then
    /// disconnects (`ServerStatusPacketListenerImpl`); status has no
    /// disconnect packet (`StatusProtocols`), so the queued Pong must
    /// be followed by Close rather than returning with `terminal == false`.
    #[tokio::test]
    async fn netcrash_status_ping_flushes_pong_before_eof() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (server, addr) = listener.accept().await.unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        let cfg = Arc::new(Config::default());
        let task = tokio::spawn(run_connection(server, addr, 77, cfg, shared));

        let mut requests = Vec::new();
        requests.extend(wire_frame(
            handshake::Intention::ID,
            &handshake::Intention {
                protocol_version: mc_data::PROTOCOL_VERSION,
                host_name: "localhost".into(),
                port: 25565,
                intention: handshake::Intention::INTENT_STATUS,
            },
        ));
        requests.extend(wire_frame(stpkt::StatusRequest::ID, &stpkt::StatusRequest));
        requests.extend(wire_frame(stpkt::PingRequest::ID, &stpkt::PingRequest { time: 0x1234_5678_9abc_def0 }));
        client.write_all(&requests).await.unwrap();

        let mut decoder = FrameDecoder::new();
        let mut buf = BytesMut::with_capacity(8192);
        let status = tokio::time::timeout(
            Duration::from_secs(5),
            read_wire_frame(&mut client, &mut decoder, &mut buf),
        )
        .await
        .expect("StatusResponse arrives")
        .freeze();
        let mut raw = &status[..];
        assert_eq!(VarInt::decode(&mut raw).unwrap().0, stpkt::StatusResponse::ID);
        mc_protocol::text::read_lenient_json(&mut raw, 32767).expect("valid StatusResponse JSON");
        assert!(raw.is_empty());

        let pong = tokio::time::timeout(
            Duration::from_secs(5),
            read_wire_frame(&mut client, &mut decoder, &mut buf),
        )
        .await
        .expect("PongResponse arrives before EOF")
        .freeze();
        let mut raw = &pong[..];
        assert_eq!(VarInt::decode(&mut raw).unwrap().0, stpkt::PongResponse::ID);
        assert_eq!(i64::decode(&mut raw).unwrap(), 0x1234_5678_9abc_def0);
        assert!(raw.is_empty());

        let mut tail = [0u8; 1];
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), client.read(&mut tail)).await.unwrap().unwrap(),
            0,
            "the status connection closes after the pong",
        );
        assert!(tokio::time::timeout(Duration::from_secs(5), task).await.unwrap().unwrap().is_ok());
    }

    /// A Velocity proxy that declines `velocity:player_info` is a terminal
    /// login failure. The queued CustomQuery must be followed by vanilla's
    /// login-disconnect frame and Close (`ServerLoginPacketListenerImpl`).
    #[tokio::test]
    async fn netcrash_velocity_decline_flushes_login_disconnect() {
        let mut cfg = Config::default();
        cfg.forwarding = Forwarding::Velocity {
            secret: vec![1, 2, 3],
            secret_file: "unused".into(),
            trusted_proxies: None,
        };
        let (tx, _rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        let (mut io, mut client, mut out, _wr) = io_pair().await;
        let handle = io.handle.clone();
        let addr = "127.0.0.1:25565".parse().unwrap();

        let mut requests = wire_frame(
            login::HelloRequest::ID,
            &login::HelloRequest { name: "VelocityDecline".into(), profile_id: Uuid::nil() },
        );
        let mut answer_body = Vec::new();
        VarInt(1).encode(&mut answer_body); // Velocity query transaction id
        false.encode(&mut answer_body); // proxy declined
        let mut answer = Vec::new();
        codec::encode_frame(login::CustomQueryAnswer::ID, &answer_body, None, &mut answer);
        requests.extend(answer);
        client.write_all(&requests).await.unwrap();

        let result = tokio::time::timeout(
            Duration::from_secs(5),
            run_login(&mut io, 1, addr, &cfg, &handle, Uuid::nil(), &access::AccessControl::in_memory(), &shared),
        )
        .await;
        assert!(matches!(result, Ok(Err(_))), "a declined forwarding query ends login");
        assert!(io.handle.terminal.load(Ordering::Relaxed), "the refusal queues a terminal close");
        let frames = drain_frames_until_close(&mut out);
        let ids: Vec<_> = frames.iter().flat_map(|frame| queued_frame_ids(frame)).collect();
        assert_eq!(ids, [login::CustomQuery::ID, login::LoginDisconnect::ID], "query then login disconnect, then Close");
    }

    /// Pipelined frames delivered in the same TCP segment across a compression
    /// threshold switch must be decoded per-frame so the second frame is parsed
    /// under the newly installed threshold.
    #[tokio::test]
    async fn io_next_applies_compression_threshold_between_pipelined_frames() {
        let (mut io, mut client, _out, _wr) = io_pair().await;

        let mut f1 = Vec::new();
        codec::encode_frame(0x01, b"first", None, &mut f1);
        let mut f2 = Vec::new();
        codec::encode_frame(0x02, b"second-compressed-frame", Some(256), &mut f2);

        let mut combined = f1;
        combined.extend_from_slice(&f2);
        client.write_all(&combined).await.unwrap();

        let first = io.next().await.expect("first uncompressed frame");
        assert_eq!(io.frame_id(&first).unwrap(), 0x01);
        assert_eq!(io.body(&first), b"first");

        // Switch compression threshold before reading the already-buffered second frame.
        io.decoder.set_threshold(256);

        let second = io.next().await.expect("second compressed frame in same segment");
        assert_eq!(io.frame_id(&second).unwrap(), 0x02);
        assert_eq!(io.body(&second), b"second-compressed-frame");
    }

    /// When `forwarding.trusted_proxies` is set, connections from unlisted IPs
    /// are closed immediately at `accept()` before any handshake bytes are read
    /// or a `ConnSlot` is consumed.
    #[tokio::test]
    async fn accept_rejects_untrusted_proxy_before_handshake() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut cfg = Config::default();
        cfg.forwarding = Forwarding::Velocity {
            secret: b"secret".to_vec(),
            secret_file: "unused".into(),
            // Only 10.0.0.1 is trusted; 127.0.0.1 must be dropped at accept().
            trusted_proxies: Some(vec!["10.0.0.1".parse().unwrap()]),
        };
        let (tx, rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        let cancel = shared.cancel.clone();
        let server_task = tokio::spawn(serve(listener, Arc::new(cfg), shared));

        let mut client = TcpStream::connect(addr).await.unwrap();
        // Send a valid status handshake; the server must drop the socket without answering.
        let hs = wire_frame(
            handshake::Intention::ID,
            &handshake::Intention {
                protocol_version: mc_data::PROTOCOL_VERSION,
                host_name: "localhost".into(),
                port: 25565,
                intention: handshake::Intention::INTENT_STATUS,
            },
        );
        let _ = client.write_all(&hs).await;
        let mut buf = [0u8; 16];
        let n = tokio::time::timeout(Duration::from_secs(5), client.read(&mut buf))
            .await
            .expect("peer closes promptly")
            .unwrap_or(0);
        assert_eq!(n, 0, "untrusted source gets EOF with zero response bytes");
        assert!(rx.try_recv().is_err(), "untrusted source never emits NetEvent::Connected");

        cancel.cancel();
        let _ = server_task.await;
    }

    /// Trickling bytes during handshake cannot hold a slot past `HANDSHAKE_TIMEOUT`.
    #[tokio::test(start_paused = true)]
    async fn trickled_handshake_ends_at_total_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        let cfg = Arc::new(Config::default());
        let (mut client, (server, peer)) =
            tokio::join!(async { TcpStream::connect(addr).await.unwrap() }, async {
                listener.accept().await.unwrap()
            });
        let (rd, _wr) = server.into_split();
        let (out_tx, _out_rx) = mpsc::unbounded_channel();
        let handle = Arc::new(conn_handle(out_tx));

        let reader = reader_task(rd, 1, peer, cfg, shared, handle);
        tokio::pin!(reader);

        // Declare a 4-byte frame, trickle 1 byte every 4 s (well under the 30 s
        // progress read timeout, but past HANDSHAKE_TIMEOUT = 10 s).
        client.write_all(&[4]).await.unwrap();
        settle_io().await;
        for _ in 0..3 {
            tokio::select! {
                biased;
                res = &mut reader => {
                    assert!(res.is_err(), "trickled handshake must fail on deadline");
                    return;
                }
                _ = tokio::time::sleep(Duration::from_secs(4)) => {}
            }
            let _ = client.write_all(&[0]).await;
            settle_io().await;
        }
        let res = reader.await;
        assert!(res.is_err(), "handshake must not outlive HANDSHAKE_TIMEOUT");
    }

    /// Trickling bytes during status cannot hold a slot past `STATUS_TIMEOUT`.
    #[tokio::test(start_paused = true)]
    async fn trickled_status_ends_at_total_deadline() {
        let (tx, _rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        let cfg = Config::default();
        let (mut io, mut client, _out, _wr) = io_pair().await;

        let status = run_status(&mut io, &cfg, &shared);
        tokio::pin!(status);

        client.write_all(&[4]).await.unwrap();
        settle_io().await;
        for _ in 0..4 {
            tokio::select! {
                biased;
                res = &mut status => {
                    assert!(res.is_err(), "trickled status must fail on deadline");
                    return;
                }
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
            let _ = client.write_all(&[0]).await;
            settle_io().await;
        }
        let res = status.await;
        assert!(res.is_err(), "status exchange must not outlive STATUS_TIMEOUT");
    }

    /// Handshake frames above `MAX_PRE_PLAY_FRAME_LENGTH` (64 KiB) are rejected
    /// from their length prefix before any body bytes are buffered.
    #[tokio::test]
    async fn oversized_handshake_frame_is_rejected_immediately() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        let cfg = Arc::new(Config::default());
        let (mut client, (server, peer)) =
            tokio::join!(async { TcpStream::connect(addr).await.unwrap() }, async {
                listener.accept().await.unwrap()
            });
        let (rd, _wr) = server.into_split();
        let (out_tx, _out_rx) = mpsc::unbounded_channel();
        let handle = Arc::new(conn_handle(out_tx));

        let mut prefix = Vec::new();
        VarInt((MAX_PRE_PLAY_FRAME_LENGTH + 1) as i32).encode(&mut prefix);
        client.write_all(&prefix).await.unwrap();

        let res = tokio::time::timeout(
            Duration::from_secs(5),
            reader_task(rd, 1, peer, cfg, shared, handle),
        )
        .await
        .expect("oversized handshake prefix must fail immediately without waiting for body");
        assert!(res.is_err(), "frame above MAX_PRE_PLAY_FRAME_LENGTH must be refused");
    }
}

#[cfg(test)]
mod online_mode_tests {
    use super::*;
    use beichen_online_auth::{SessionKeys264, StreamCipher, X25519Keypair};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct EncryptedTestClient {
        stream: TcpStream,
        decoder: FrameDecoder,
        buf: BytesMut,
        cipher: Option<StreamCipher>,
        threshold: Option<usize>,
    }

    impl EncryptedTestClient {
        fn new(stream: TcpStream) -> Self {
            Self {
                stream,
                decoder: FrameDecoder::new(),
                buf: BytesMut::with_capacity(4096),
                cipher: None,
                threshold: None,
            }
        }

        fn encode_packet(&self, id: i32, packet: &impl Encode) -> Vec<u8> {
            let mut body = Vec::new();
            packet.encode(&mut body);
            let mut out = Vec::new();
            codec::encode_frame(id, &body, self.threshold, &mut out);
            out
        }

        async fn send_packet(&mut self, id: i32, packet: &impl Encode) {
            let mut wire = self.encode_packet(id, packet);
            if let Some(c) = self.cipher.as_mut() {
                c.encrypt(&mut wire);
            }
            self.stream.write_all(&wire).await.unwrap();
        }

        fn enable_encryption_264(&mut self, sk: &SessionKeys264, integ: &[u8; 32]) {
            let (enc, dec) = sk.build_client_parts(integ);
            let mut cipher = StreamCipher::from_parts(enc, dec);
            if !self.buf.is_empty() {
                cipher.decrypt(&mut self.buf);
            }
            self.cipher = Some(cipher);
        }

        fn set_compression(&mut self, threshold: Option<usize>) {
            self.threshold = threshold;
            if let Some(t) = threshold {
                self.decoder.set_threshold(t);
            }
        }

        async fn next_packet(&mut self) -> (i32, BytesMut) {
            loop {
                if let Some(mut f) = self.decoder.decode_one(&mut self.buf).unwrap() {
                    let mut r = &f[..];
                    let id = VarInt::decode(&mut r).unwrap().0;
                    let consumed = f.len() - r.len();
                    let body = f.split_off(consumed);
                    return (id, body);
                }
                let before = self.buf.len();
                let n = tokio::time::timeout(
                    Duration::from_secs(5),
                    self.stream.read_buf(&mut self.buf),
                )
                .await
                .expect("timed out waiting for packet")
                .expect("socket read failed");
                assert_ne!(n, 0, "unexpected EOF while reading packet");
                if let Some(c) = self.cipher.as_mut() {
                    c.decrypt(&mut self.buf[before..before + n]);
                }
            }
        }

        /// Complete 26.4 X25519 key exchange + `ApplyOptions(FLAG_ENCRYPTION)` / `OptionsApplied`
        /// and return `(sk, integ, expected_auth_digest)`.
        async fn complete_x25519_encryption(&mut self, username: &str) -> (SessionKeys264, [u8; 32], String) {
            let (id, body) = self.next_packet().await;
            assert_eq!(id, login::Key::ID);
            let key = login::Key::decode(&mut &body[..]).unwrap();
            assert_eq!(key.server_id, "server");
            assert!(key.should_authenticate);
            assert_eq!(key.server_key.len(), 44);

            let client_kp = X25519Keypair::generate();
            let sk = SessionKeys264::derive_client(
                &client_kp,
                &key.server_key,
                username,
                mc_data::PROTOCOL_VERSION,
                key.salt,
                key.should_authenticate,
            )
            .unwrap();
            let integ = sk.compute_integrity_digest();
            let auth_digest = sk.compute_auth_digest();

            self.send_packet(
                login::KeyResponse::ID,
                &login::KeyResponse {
                    client_key: client_kp.public_key_spki().to_vec(),
                    signature: integ.to_vec(),
                },
            )
            .await;

            let (opt_id, opt_body) = self.next_packet().await;
            assert_eq!(opt_id, login::ApplyOptions::ID);
            let apply = login::ApplyOptions::decode(&mut &opt_body[..]).unwrap();
            assert_eq!(apply.options, login::connection_options::FLAG_ENCRYPTION);

            self.send_packet(login::OptionsApplied::ID, &login::OptionsApplied)
                .await;
            self.enable_encryption_264(&sk, &integ);
            (sk, integ, auth_digest)
        }
    }

    async fn spawn_mock_mojang(response: String) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let _ = sock.write_all(response.as_bytes()).await;
            let _ = sock.shutdown().await;
            req
        });
        (format!("http://{addr}/hasJoined"), task)
    }

    fn mojang_ok_response(uuid: Uuid, name: &str) -> String {
        let body = serde_json::json!({
            "id": uuid.simple().to_string(),
            "name": name,
            "properties": [{
                "name": "textures",
                "value": "dGVzdC10ZXh0dXJl",
                "signature": "dGVzdC1zaWduYXR1cmU="
            }]
        })
        .to_string();
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    }

    async fn start_online_server(
        session_url: String,
        prevent_proxy: bool,
        compression: i32,
        access: Option<Arc<access::AccessControl>>,
    ) -> (SocketAddr, Arc<NetShared>, tokio::task::JoinHandle<anyhow::Result<()>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut cfg = Config::default();
        cfg.online_mode = true;
        cfg.prevent_proxy_connections = prevent_proxy;
        cfg.compression_threshold = compression;
        cfg.session_server_url = Some(session_url);
        let (tx, _rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        if let Some(acc) = access {
            shared.set_access(acc);
        }
        let mut up = shared.listener_up();
        let task = tokio::spawn(serve(listener, Arc::new(cfg), shared.clone()));
        if !*up.borrow_and_update() {
            up.changed().await.unwrap();
        }
        (addr, shared, task)
    }

    #[tokio::test]
    async fn online_mode_full_rsa_aes_cfb8_and_mock_mojang_end_to_end() {
        let mojang_uuid = Uuid::new_v4();
        let (session_url, http_task) =
            spawn_mock_mojang(mojang_ok_response(mojang_uuid, "StandAloneHero")).await;
        let (addr, shared, server_task) =
            start_online_server(session_url, true, 256, None).await;

        let mut client = EncryptedTestClient::new(TcpStream::connect(addr).await.unwrap());
        client
            .send_packet(
                handshake::Intention::ID,
                &handshake::Intention {
                    protocol_version: mc_data::PROTOCOL_VERSION,
                    host_name: "play.example.com".into(),
                    port: 25565,
                    intention: handshake::Intention::INTENT_LOGIN,
                },
            )
            .await;
        client
            .send_packet(
                login::HelloRequest::ID,
                &login::HelloRequest {
                    name: "StandAloneHero".into(),
                    profile_id: Uuid::nil(),
                },
            )
            .await;

        // 1-2. Complete 26.4 X25519 key exchange + ApplyOptions(FLAG_ENCRYPTION) / OptionsApplied
        let (_sk, _integ, expected_hash) = client.complete_x25519_encryption("StandAloneHero").await;

        // 3. Receive encrypted, uncompressed SetupCompression + encrypted, uncompressed LoginFinished
        let (id, body) = client.next_packet().await;
        assert_eq!(id, login::SetupCompression::ID);
        let comp = login::SetupCompression::decode(&mut &body[..]).unwrap();
        assert_eq!(comp.compression_threshold, 256);

        let (id, body) = client.next_packet().await;
        assert_eq!(id, login::LoginFinished::ID);
        let finished = login::LoginFinished::decode(&mut &body[..]).unwrap();
        assert_eq!(finished.options, login::connection_options::FLAG_COMPRESSION);
        assert_eq!(finished.profile.uuid, mojang_uuid);
        assert_eq!(finished.profile.name, "StandAloneHero");
        assert_eq!(finished.profile.properties.len(), 1);
        assert_eq!(finished.profile.properties[0].name, "textures");
        assert_eq!(finished.profile.properties[0].value, "dGVzdC10ZXh0dXJl");
        assert_eq!(
            finished.profile.properties[0].signature.as_deref(),
            Some("dGVzdC1zaWduYXR1cmU=")
        );

        // 4. Verify mock Mojang received exact username, Base32-hex serverId, and ip=127.0.0.1
        let http_req = http_task.await.unwrap();
        assert!(http_req.contains("username=StandAloneHero"), "{http_req}");
        assert!(http_req.contains(&format!("serverId={expected_hash}")), "{http_req}");
        assert!(http_req.contains("ip=127.0.0.1"), "{http_req}");

        // 5. Complete LoginAcknowledged over the encrypted stream (still uncompressed), then
        //    activate deferred compression and verify configuration packets arrive cleanly.
        client
            .send_packet(login::LoginAcknowledged::ID, &login::LoginAcknowledged)
            .await;
        client.set_compression(Some(256));
        let (id1, _) = client.next_packet().await;
        let (id2, _) = client.next_packet().await;
        let (id3, _) = client.next_packet().await;
        assert_eq!(
            [id1, id2, id3],
            [
                cfgpkt::CustomPayloadC2S::ID,
                cfgpkt::UpdateEnabledFeatures::ID,
                cfgpkt::SelectKnownPacks::ID,
            ]
        );

        // 6. Queue a shared broadcast burst + encrypted Disconnect and verify
        //    shared `Bytes` is NEVER mutated while the client decrypts every packet.
        let handle = shared.conns.lock().values().next().unwrap().clone();
        let original_payload = vec![0x42u8; 400];
        let shared_frame = frame_one(cfgpkt::ClientboundKeepAlive::ID, &original_payload, Some(256));
        let snapshot = shared_frame.to_vec();
        handle.queue_frame(&shared_frame);
        handle.queue_frame(&shared_frame);
        handle.queue_disconnect(cfgpkt::Disconnect::ID, Text::literal("Encrypted goodbye"));

        for _ in 0..2 {
            let (pid, pbody) = client.next_packet().await;
            assert_eq!(pid, cfgpkt::ClientboundKeepAlive::ID);
            assert_eq!(pbody.as_ref(), &original_payload[..]);
        }
        assert_eq!(
            shared_frame.as_ref(),
            &snapshot[..],
            "writer encryption must never mutate shared broadcast Bytes"
        );
        let (did, dbody) = client.next_packet().await;
        assert_eq!(did, cfgpkt::Disconnect::ID);
        let disc = cfgpkt::Disconnect::decode(&mut &dbody[..]).unwrap();
        assert_eq!(disc.reason, Text::literal("Encrypted goodbye"));

        shared.cancel.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn online_mode_pipelined_bytes_after_key_response_decrypt_cleanly() {
        let mojang_uuid = Uuid::new_v4();
        let (session_url, http_task) =
            spawn_mock_mojang(mojang_ok_response(mojang_uuid, "PipelinedUser")).await;
        // Disable compression so LoginAcknowledged frame layout is known before LoginFinished.
        let (addr, shared, server_task) =
            start_online_server(session_url, false, -1, None).await;

        let mut client = EncryptedTestClient::new(TcpStream::connect(addr).await.unwrap());
        client
            .send_packet(
                handshake::Intention::ID,
                &handshake::Intention {
                    protocol_version: mc_data::PROTOCOL_VERSION,
                    host_name: "localhost".into(),
                    port: 25565,
                    intention: handshake::Intention::INTENT_LOGIN,
                },
            )
            .await;
        client
            .send_packet(
                login::HelloRequest::ID,
                &login::HelloRequest {
                    name: "PipelinedUser".into(),
                    profile_id: Uuid::nil(),
                },
            )
            .await;

        let (id, body) = client.next_packet().await;
        assert_eq!(id, login::Key::ID);
        let key = login::Key::decode(&mut &body[..]).unwrap();
        let client_kp = X25519Keypair::generate();
        let sk = SessionKeys264::derive_client(
            &client_kp,
            &key.server_key,
            "PipelinedUser",
            mc_data::PROTOCOL_VERSION,
            key.salt,
            key.should_authenticate,
        )
        .unwrap();
        let integ = sk.compute_integrity_digest();
        client
            .send_packet(
                login::KeyResponse::ID,
                &login::KeyResponse {
                    client_key: client_kp.public_key_spki().to_vec(),
                    signature: integ.to_vec(),
                },
            )
            .await;

        let (opt_id, _) = client.next_packet().await;
        assert_eq!(opt_id, login::ApplyOptions::ID);

        // Pipeline encrypted LoginAcknowledged in the exact same TCP write right after plaintext OptionsApplied!
        let applied_frame = client.encode_packet(login::OptionsApplied::ID, &login::OptionsApplied);
        client.enable_encryption_264(&sk, &integ);
        let mut ack_frame = client.encode_packet(login::LoginAcknowledged::ID, &login::LoginAcknowledged);
        client.cipher.as_mut().unwrap().encrypt(&mut ack_frame);
        let mut combined = applied_frame;
        combined.extend_from_slice(&ack_frame);
        client.stream.write_all(&combined).await.unwrap();

        let (id, body) = client.next_packet().await;
        assert_eq!(id, login::LoginFinished::ID);
        let finished = login::LoginFinished::decode(&mut &body[..]).unwrap();
        assert_eq!(finished.profile.uuid, mojang_uuid);

        // Because the pipelined encrypted LoginAcknowledged was decrypted from `Io::buf`,
        // the server immediately advances to configuration without needing another send!
        let (cfg_id, _) = client.next_packet().await;
        assert_eq!(cfg_id, cfgpkt::CustomPayloadC2S::ID);

        let _ = http_task.await;
        shared.cancel.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn online_mode_bad_verify_token_and_malformed_ciphertext_disconnect_cleanly() {
        for case in ["wrong_signature", "bad_spki_header", "low_order_key"] {
            let (addr, shared, server_task) =
                start_online_server("http://127.0.0.1:1/unused".into(), false, 256, None).await;
            let mut client = EncryptedTestClient::new(TcpStream::connect(addr).await.unwrap());
            client
                .send_packet(
                    handshake::Intention::ID,
                    &handshake::Intention {
                        protocol_version: mc_data::PROTOCOL_VERSION,
                        host_name: "localhost".into(),
                        port: 25565,
                        intention: handshake::Intention::INTENT_LOGIN,
                    },
                )
                .await;
            client
                .send_packet(
                    login::HelloRequest::ID,
                    &login::HelloRequest {
                        name: "BadCrypto".into(),
                        profile_id: Uuid::nil(),
                    },
                )
                .await;

            let (id, body) = client.next_packet().await;
            assert_eq!(id, login::Key::ID);
            let _key = login::Key::decode(&mut &body[..]).unwrap();
            let client_kp = X25519Keypair::generate();

            let key_resp = match case {
                "wrong_signature" => login::KeyResponse {
                    client_key: client_kp.public_key_spki().to_vec(),
                    signature: vec![0x00u8; 32],
                },
                "low_order_key" => {
                    let mut zero_spki = Vec::with_capacity(44);
                    zero_spki.extend_from_slice(&beichen_online_auth::X25519_SPKI_PREFIX);
                    zero_spki.extend_from_slice(&[0u8; 32]);
                    login::KeyResponse {
                        client_key: zero_spki,
                        signature: vec![0x11u8; 32],
                    }
                }
                _ => login::KeyResponse {
                    client_key: vec![0xFFu8; 44],
                    signature: vec![0xEEu8; 32],
                },
            };
            client.send_packet(login::KeyResponse::ID, &key_resp).await;

            // Encryption was NOT enabled because verification failed, so LoginDisconnect is plaintext.
            let (did, dbody) = client.next_packet().await;
            assert_eq!(did, login::LoginDisconnect::ID, "case {case}");
            let disc = login::LoginDisconnect::decode(&mut &dbody[..]).unwrap();
            assert!(
                disc.reason_json
                    .contains("multiplayer.disconnect.invalid_public_key_signature"),
                "case {case}: {}",
                disc.reason_json
            );
            shared.cancel.cancel();
            let _ = server_task.await;
        }
    }

    #[tokio::test]
    async fn online_mode_mojang_204_and_503_send_encrypted_vanilla_disconnect() {
        for (http_resp, expected_key) in [
            (
                "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n",
                "multiplayer.disconnect.unverified_username",
            ),
            (
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "multiplayer.disconnect.authservers_down",
            ),
        ] {
            let (session_url, http_task) = spawn_mock_mojang(http_resp.to_string()).await;
            let (addr, shared, server_task) =
                start_online_server(session_url, false, 256, None).await;

            let mut client = EncryptedTestClient::new(TcpStream::connect(addr).await.unwrap());
            client
                .send_packet(
                    handshake::Intention::ID,
                    &handshake::Intention {
                        protocol_version: mc_data::PROTOCOL_VERSION,
                        host_name: "localhost".into(),
                        port: 25565,
                        intention: handshake::Intention::INTENT_LOGIN,
                    },
                )
                .await;
            client
                .send_packet(
                    login::HelloRequest::ID,
                    &login::HelloRequest {
                        name: "Unverified".into(),
                        profile_id: Uuid::nil(),
                    },
                )
                .await;

            let _ = client.complete_x25519_encryption("Unverified").await;

            let (did, dbody) = client.next_packet().await;
            assert_eq!(did, login::LoginDisconnect::ID);
            let disc = login::LoginDisconnect::decode(&mut &dbody[..]).unwrap();
            assert!(
                disc.reason_json.contains(expected_key),
                "expected {expected_key} in {}",
                disc.reason_json
            );
            let _ = http_task.await;
            shared.cancel.cancel();
            let _ = server_task.await;
        }
    }

    #[tokio::test]
    async fn online_mode_banned_mojang_uuid_is_rejected_after_verification() {
        let mojang_uuid = Uuid::new_v4();
        let (session_url, http_task) =
            spawn_mock_mojang(mojang_ok_response(mojang_uuid, "BannedHero")).await;
        let access = Arc::new(access::AccessControl::in_memory());
        access.ban_player(&mojang_uuid.to_string(), "BannedHero", "Server", "Griefing");

        let (addr, shared, server_task) =
            start_online_server(session_url, false, 256, Some(access)).await;
        let mut client = EncryptedTestClient::new(TcpStream::connect(addr).await.unwrap());
        client
            .send_packet(
                handshake::Intention::ID,
                &handshake::Intention {
                    protocol_version: mc_data::PROTOCOL_VERSION,
                    host_name: "localhost".into(),
                    port: 25565,
                    intention: handshake::Intention::INTENT_LOGIN,
                },
            )
            .await;
        client
            .send_packet(
                login::HelloRequest::ID,
                &login::HelloRequest {
                    name: "BannedHero".into(),
                    profile_id: Uuid::nil(),
                },
            )
            .await;

        let _ = client.complete_x25519_encryption("BannedHero").await;

        let (did, dbody) = client.next_packet().await;
        assert_eq!(did, login::LoginDisconnect::ID);
        let disc = login::LoginDisconnect::decode(&mut &dbody[..]).unwrap();
        assert!(disc.reason_json.contains("Griefing"), "{}", disc.reason_json);

        let _ = http_task.await;
        shared.cancel.cancel();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn serve_rejects_online_mode_combined_with_velocity_forwarding() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut cfg = Config::default();
        cfg.online_mode = true;
        cfg.forwarding = Forwarding::Velocity {
            secret: b"0123456789abcdef-secret".to_vec(),
            secret_file: "unused".into(),
            trusted_proxies: None,
        };
        let (tx, _rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(tx);
        let err = serve(listener, Arc::new(cfg), shared).await.unwrap_err();
        assert!(format!("{err:#}").contains("online-mode=true"));
    }
}

/// Manual microbenchmarks (`cargo test --release -p beichen-net writer_bench -- --ignored --nocapture`).
/// Never part of the normal run.
#[cfg(test)]
mod writer_bench {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::task::{Context, Poll};
    use std::time::Instant;
    use tokio::io::AsyncReadExt;

    /// Counts every write attempt the socket sees (one attempt = one `send`/`writev` syscall, plus the retry
    /// after `WouldBlock`).
    struct CountingTcp {
        inner: tokio::net::tcp::OwnedWriteHalf,
        calls: Arc<AtomicU64>,
    }

    impl AsyncWrite for CountingTcp {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
        }
        fn poll_write_vectored(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut Context<'_>,
            bufs: &[std::io::IoSlice<'_>],
        ) -> Poll<std::io::Result<usize>> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            std::pin::Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
        }
        fn is_write_vectored(&self) -> bool {
            self.inner.is_write_vectored()
        }
        fn poll_flush(mut self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.inner).poll_flush(cx)
        }
        fn poll_shutdown(mut self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
        }
    }

    /// The writer before the vectored drain: one `write` per message.
    async fn legacy_writer_task<W: AsyncWrite + Unpin>(
        mut wr: W,
        mut rx: mpsc::UnboundedReceiver<OutMsg>,
        handle: Arc<ConnHandle>,
    ) {
        let gate = &handle.out.0.gate;
        while let Some(msg) = rx.recv().await {
            match msg {
                OutMsg::Frame(frame) => {
                    let ok = write_with_no_progress(&mut wr, &frame).await.is_ok();
                    gate.queued.fetch_sub(frame.len(), Ordering::Relaxed);
                    if !ok {
                        break;
                    }
                }
                _ => break,
            }
        }
        let _ = wr.shutdown().await;
    }

    fn cpu_seconds() -> f64 {
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
        let parts: Vec<&str> = stat.rsplit(')').next().unwrap().split_whitespace().collect();
        (parts[11].parse::<f64>().unwrap() + parts[12].parse::<f64>().unwrap()) / 100.0
    }

    /// One run: `conns` loopback connections, `ticks` rounds; each round queues `small` deferred small packets
    /// (one batch message) plus `big` immediate big frames per connection, as a join/chunk burst does.
    fn run(vectored: bool, conns: usize, ticks: usize, small: usize, big: usize, big_len: usize) -> (f64, f64, u64, u64) {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
        let calls = Arc::new(AtomicU64::new(0));
        let (handles, readers, writers) = rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut handles = Vec::new();
            let mut readers = Vec::new();
            let mut writers = Vec::new();
            for _ in 0..conns {
                let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
                let (server, _) = listener.accept().await.unwrap();
                server.set_nodelay(true).unwrap();
                let (_rd, wr) = server.into_split();
                let (tx, rx) = mpsc::unbounded_channel();
                let handle = Arc::new(ConnHandle {
                    id: 1,
                    tx: tx.clone(),
                    addr: "127.0.0.1:0".parse().unwrap(),
                    compression: AtomicI32::new(256),
                    closed: AtomicBool::new(false),
                    terminal: AtomicBool::new(false),
                    recv_play: AtomicU64::new(0),
                    uuid: Mutex::new(None),
                    name: Mutex::new(None),
                    out: OutBatch::new(tx),
                    protocol: ClientProtocol::Java777,
                    sink: false,
                });
                let counting = CountingTcp { inner: wr, calls: calls.clone() };
                writers.push(if vectored {
                    tokio::spawn(writer_task(counting, rx, handle.clone()))
                } else {
                    tokio::spawn(legacy_writer_task(counting, rx, handle.clone()))
                });
                readers.push(tokio::spawn(async move {
                    let mut buf = vec![0u8; 1 << 20];
                    let mut total = 0u64;
                    loop {
                        match client.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => total += n as u64,
                        }
                    }
                    total
                }));
                handles.push(handle);
            }
            (handles, readers, writers)
        });
        let small_frame = Bytes::from(vec![0xABu8; 60]);
        let big_frame = Bytes::from(vec![0xCDu8; big_len]);
        let cpu0 = cpu_seconds();
        let t0 = Instant::now();
        let mut tick_work = Duration::ZERO;
        for _ in 0..ticks {
            let ts = Instant::now();
            {
                let _scope = defer_flushes();
                for h in &handles {
                    for _ in 0..small {
                        h.queue_frame(&small_frame);
                    }
                    for _ in 0..big {
                        h.queue_frame(&big_frame);
                    }
                }
            }
            tick_work += ts.elapsed();
            // Pace to 50 ms ticks only coarsely: enough for writers to usually drain between rounds.
            std::thread::sleep(Duration::from_millis(2));
        }
        for h in &handles {
            h.queue_msg(OutMsg::Close);
        }
        let received: u64 = rt.block_on(async {
            for w in writers {
                let _ = w.await;
            }
            let mut sum = 0;
            for r in readers {
                sum += r.await.unwrap();
            }
            sum
        });
        let wall = t0.elapsed().as_secs_f64();
        let cpu = cpu_seconds() - cpu0;
        let expected = (conns * ticks) as u64 * (small as u64 * 60 + big as u64 * big_len as u64);
        assert_eq!(received, expected, "every byte arrives");
        println!(
            "    vectored={vectored:5} wall={wall:6.3}s cpu={cpu:6.3}s socket-write-attempts={:8} tick-thread-queue={:7.1}ms",
            calls.load(Ordering::Relaxed),
            tick_work.as_secs_f64() * 1e3
        );
        (wall, cpu, calls.load(Ordering::Relaxed), received)
    }

    #[test]
    #[ignore]
    fn writer_burst_vs_legacy() {
        for (name, conns, ticks, small, big, big_len) in [
            ("join burst: 64 conns, 20 chunk frames of 12 KiB + 8 small", 64, 40, 8, 20, 12 * 1024),
            ("steady play: 64 conns, 30 small packets, no big frames", 64, 400, 30, 0, 0),
            ("combat burst: 64 conns, 4 mid frames of 9 KiB + 20 small", 64, 200, 20, 4, 9 * 1024),
        ] {
            println!("{name}");
            for round in 0..3 {
                println!("  round {round}");
                run(false, conns, ticks, small, big, big_len);
                run(true, conns, ticks, small, big, big_len);
            }
        }
    }

    /// Cost of one `queue_frame_slice` inside a flush scope, ns per call (batched small packets, 100 conns).
    #[test]
    #[ignore]
    fn defer_cost_ns_per_push() {
        let (tx, mut _rx) = mpsc::unbounded_channel::<OutMsg>();
        let handles: Vec<Arc<ConnHandle>> = (0..100)
            .map(|_| {
                Arc::new(ConnHandle {
                    id: 1,
                    tx: tx.clone(),
                    addr: "127.0.0.1:0".parse().unwrap(),
                    compression: AtomicI32::new(256),
                    closed: AtomicBool::new(false),
                    terminal: AtomicBool::new(false),
                    recv_play: AtomicU64::new(0),
                    uuid: Mutex::new(None),
                    name: Mutex::new(None),
                    out: OutBatch::new(tx.clone()),
                    protocol: ClientProtocol::Java777,
                    sink: false,
                })
            })
            .collect();
        let frame = [0x11u8; 48];
        let ticks = 4000;
        let per_conn = 50;
        let mut best = f64::MAX;
        for _ in 0..7 {
            let t = Instant::now();
            let mut sink = 0u64;
            for _ in 0..ticks {
                {
                    let _scope = defer_flushes();
                    for h in &handles {
                        for _ in 0..per_conn {
                            h.queue_frame_slice(&frame);
                        }
                    }
                }
                // Drain the receiver side so memory does not grow.
                while let Ok(m) = _rx.try_recv() {
                    if let OutMsg::Frame(b) = m {
                        sink += b.len() as u64;
                    }
                }
                for h in &handles {
                    h.out.0.gate.queued.store(0, Ordering::Relaxed);
                }
            }
            let ns = t.elapsed().as_secs_f64() * 1e9 / (ticks * handles.len() * per_conn) as f64;
            best = best.min(ns);
            assert!(sink > 0);
        }
        println!("best ns per deferred push (incl. flush point amortised): {best:.2}");
    }
}

/// Wave-counter semantics (`fleet-profile` builds only). [`WaveTestGuard`] serializes these tests
/// and restores the process-global force flag on drop; other tests may still run in parallel and
/// enqueue, so deltas are asserted with `>=`, never equality. The feature-off counterpart
/// (`wave_snapshot_off_tests`) is cfg-exclusive with this module, so the two never run together.
#[cfg(all(test, feature = "fleet-profile"))]
mod wave_profile_tests {
    use super::*;

    fn wave_conn() -> (ConnHandle, mpsc::UnboundedReceiver<OutMsg>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = ConnHandle {
            id: 1,
            tx: tx.clone(),
            addr: "127.0.0.1:0".parse().unwrap(),
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Mutex::new(None),
            name: Mutex::new(None),
            out: OutBatch::new(tx),
            protocol: ClientProtocol::Java777,
            sink: false,
        };
        (handle, rx)
    }

    /// In-memory writer that accepts every byte, so `writer_task` runs without a socket.
    #[derive(Clone)]
    struct VecWriter(Arc<Mutex<Vec<u8>>>);

    impl VecWriter {
        fn output(&self) -> Vec<u8> {
            self.0.lock().clone()
        }
    }

    impl AsyncWrite for VecWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            self.0.lock().extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }
        fn poll_write_vectored(
            self: Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            bufs: &[std::io::IoSlice<'_>],
        ) -> Poll<std::io::Result<usize>> {
            let mut out = self.0.lock();
            let mut total = 0;
            for buf in bufs {
                out.extend_from_slice(buf);
                total += buf.len();
            }
            Poll::Ready(Ok(total))
        }
        fn is_write_vectored(&self) -> bool {
            true
        }
        fn poll_flush(
            self: Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(
            self: Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[test]
    fn enqueue_counts_deferred_and_immediate() {
        let _wave = WaveTestGuard::new();
        let (conn, _rx) = wave_conn();
        let before = wave_snapshot();
        {
            let scope = defer_flushes();
            for _ in 0..3 {
                conn.queue_frame(&Bytes::from(vec![1u8; 4]));
            }
            drop(scope);
        }
        conn.queue_frame(&Bytes::from(vec![2u8; 4]));
        let after = wave_snapshot();
        assert!(after[WAVE_ENQUEUE_COUNT] >= before[WAVE_ENQUEUE_COUNT] + 4);
        assert!(after[WAVE_ENQUEUE_NS] >= before[WAVE_ENQUEUE_NS]);
    }

    #[test]
    fn failed_enqueues_stay_unmeasured_without_opt_in() {
        // The opt-in is read once and the counters are cumulative. Run in a fresh
        // process so other tests can enable profiling without affecting this one.
        const CHILD: &str = "BC_TEST_WAVE_DISABLED_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("failed_enqueues_stay_unmeasured_without_opt_in")
                .env_remove("BC_WAVE_PROFILE")
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }

        let (closed, rx) = wave_conn();
        drop(rx);
        closed.queue_frame(&Bytes::from_static(b"frame"));

        let (full, mut rx) = wave_conn();
        let gate = &full.out.0.gate;
        gate.queued.store(MAX_OUT_BACKLOG_BYTES, Ordering::Relaxed);
        full.queue_frame(&Bytes::from_static(b"frame"));
        assert!(gate.kill.is_cancelled());
        assert!(rx.try_recv().is_err());

        let (empty, _rx) = wave_conn();
        empty.queue_frame(&Bytes::new());
        assert_eq!(wave_snapshot(), [0; 6]);
    }

    #[test]
    fn closed_channel_counts_enqueue_and_failure() {
        let _wave = WaveTestGuard::new();
        let (conn, rx) = wave_conn();
        drop(rx);
        let before = wave_snapshot();
        conn.queue_frame(&Bytes::from(vec![3u8; 4]));
        let after = wave_snapshot();
        assert!(after[WAVE_ENQUEUE_COUNT] >= before[WAVE_ENQUEUE_COUNT] + 1);
        assert!(after[WAVE_ENQUEUE_FAILURES] >= before[WAVE_ENQUEUE_FAILURES] + 1);
    }

    #[test]
    fn empty_frame_counts_failure_without_enqueue() {
        let _wave = WaveTestGuard::new();
        let (conn, _rx) = wave_conn();
        let before = wave_snapshot();
        conn.queue_frame(&Bytes::new());
        let after = wave_snapshot();
        assert!(after[WAVE_ENQUEUE_FAILURES] >= before[WAVE_ENQUEUE_FAILURES] + 1);
    }

    #[tokio::test]
    async fn writer_batch_records_completed_bytes() {
        let _wave = WaveTestGuard::new();
        let (conn, rx) = wave_conn();
        let handle = Arc::new(conn);
        let vw = VecWriter(Arc::new(Mutex::new(Vec::new())));
        let before = wave_snapshot();
        let task = tokio::spawn(writer_task(vw.clone(), rx, handle.clone()));
        handle.queue_frame(&Bytes::from(vec![7u8; 5]));
        handle.queue_frame(&Bytes::from(vec![9u8; 7]));
        handle.queue_msg(OutMsg::Close);
        task.await.unwrap();
        assert_eq!(vw.output(), [7u8, 7, 7, 7, 7, 9, 9, 9, 9, 9, 9, 9]);
        let after = wave_snapshot();
        assert!(after[WAVE_WRITER_BATCHES] >= before[WAVE_WRITER_BATCHES] + 1);
        assert!(after[WAVE_WRITER_BYTES] >= before[WAVE_WRITER_BYTES] + 12);
        assert!(after[WAVE_WRITER_FLUSH_NS] >= before[WAVE_WRITER_FLUSH_NS]);
    }
}

/// With `fleet-profile` off the instrumentation compiles away and the snapshot is all zeros. This
/// module is cfg-exclusive with `wave_profile_tests`, so no counter test runs in the same binary.
#[cfg(all(test, not(feature = "fleet-profile")))]
mod wave_snapshot_off_tests {
    use super::*;

    #[test]
    fn wave_snapshot_zero_without_feature() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let conn = ConnHandle {
            id: 1,
            tx: tx.clone(),
            addr: "127.0.0.1:0".parse().unwrap(),
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Mutex::new(None),
            name: Mutex::new(None),
            out: OutBatch::new(tx),
            protocol: ClientProtocol::Java777,
            sink: false,
        };
        conn.queue_frame(&Bytes::from(vec![1u8; 3]));
        conn.queue_frame(&Bytes::from(vec![2u8; 3]));
        assert_eq!(wave_snapshot(), [0; 6]);
        assert!(matches!(rx.try_recv(), Ok(OutMsg::Frame(_))));
        assert!(matches!(rx.try_recv(), Ok(OutMsg::Frame(_))));
    }
}

#[cfg(test)]
mod bedrock_dual_protocol_tests {
    use super::*;

    #[test]
    fn bedrock_config_defaults_and_existing_server_toml_compatible() {
        let cfg: Config = toml::from_str("").expect("empty server.toml parses");
        assert!(!cfg.bedrock.enabled);
        assert_eq!(cfg.bedrock.bind, "0.0.0.0:19132");
        assert_eq!(cfg.bedrock.transport, "both");
        assert_eq!(cfg.bedrock.auth_type, "online");
        assert_eq!(cfg.bedrock.username_prefix, "B_");
        assert_eq!(cfg.bedrock.replace_spaces, "_");
        assert_eq!(cfg.bedrock.view_distance, 8);
        assert!(cfg.bedrock.show_coordinates);
        assert!(!cfg.bedrock.skins_mineskin);
        assert!(!cfg.bedrock.signaling.enabled);
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn bedrock_config_validation_rejects_bad_values_when_enabled() {
        let mut cfg = Config::default();
        cfg.bedrock.enabled = true;
        assert!(cfg.validate().is_ok());

        cfg.bedrock.transport = "quic".into();
        assert!(cfg.validate().is_err());
        cfg.bedrock.transport = "raknet".into();
        assert!(cfg.validate().is_ok());

        cfg.bedrock.auth_type = "invalid".into();
        assert!(cfg.validate().is_err());
        cfg.bedrock.auth_type = "offline".into();
        assert!(cfg.validate().is_ok());

        cfg.bedrock.view_distance = 1;
        assert!(cfg.validate().is_err());
        cfg.bedrock.view_distance = 12;
        assert!(cfg.validate().is_ok());

        cfg.bedrock.bind = "not-an-addr".into();
        assert!(cfg.validate().is_err());
        cfg.bedrock.bind = "127.0.0.1:19132".into();
        assert!(cfg.validate().is_ok());

        cfg.bedrock.signaling.enabled = true;
        cfg.bedrock.signaling.url = Some("ftp://bad".into());
        assert!(cfg.validate().is_err());
        cfg.bedrock.signaling.url = Some("wss://signal.beichen.uhce.top".into());
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn bedrock_conn_handle_routes_outbound_without_java_framing() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let meta = BedrockSessionMeta {
            xuid: "2535412345678901".into(),
            device_os: 7,
            input_mode: 1,
            bedrock_protocol: 944,
            skin_id: "skin-1".into(),
        };
        let handle = ConnHandle::new_bedrock(42, tx, "127.0.0.1:19132".parse().unwrap(), meta.clone());
        assert!(handle.is_bedrock());
        assert_eq!(handle.bedrock_meta(), Some(&meta));

        send_framed(&handle, 0x1A, |buf| buf.extend_from_slice(&[1, 2, 3, 4]));
        match rx.try_recv() {
            Ok(OutMsg::JavaPacketForBedrock { id, body }) => {
                assert_eq!(id, 0x1A);
                assert_eq!(&body[..], &[1, 2, 3, 4]);
            }
            _ => panic!("expected JavaPacketForBedrock from send_framed"),
        }

        send_shared(&handle, 0x2B, Bytes::from_static(b"hello"));
        match rx.try_recv() {
            Ok(OutMsg::JavaPacketForBedrock { id, body }) => {
                assert_eq!(id, 0x2B);
                assert_eq!(&body[..], b"hello");
            }
            _ => panic!("expected JavaPacketForBedrock from send_shared"),
        }

        handle.send_bedrock(BedrockOutboundEvent::ActionBar {
            text: "Warning".into(),
        });
        match rx.try_recv() {
            Ok(OutMsg::BedrockNative(BedrockOutboundEvent::ActionBar { text })) => {
                assert_eq!(text, "Warning");
            }
            _ => panic!("expected BedrockNative(ActionBar)"),
        }
    }

    #[tokio::test]
    async fn play_conn_quiesce_and_adopt_preserves_encrypted_compressed_stream_across_three_handoffs() {
        // Test 3 consecutive live Play-state quiesce -> adopt cycles with split-key/split-IV
        // AES-128/CFB8 encryption + zlib compression active and pipelined bytes in flight.
        let key_s2c: [u8; 16] = [0x10; 16];
        let iv_s2c: [u8; 16] = [0x20; 16];
        let key_c2s: [u8; 16] = [0x30; 16];
        let iv_c2s: [u8; 16] = [0x40; 16];
        let threshold: usize = 32;

        let mut cli_enc = beichen_online_auth::new_encryptor_with_iv(&key_c2s, &iv_c2s);
        let mut cli_dec = beichen_online_auth::new_decryptor_with_iv(&key_s2c, &iv_s2c);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).await.unwrap();
        let (srv_stream, peer_addr) = listener.accept().await.unwrap();

        let cfg = Arc::new(Config::default());
        let mut current_listener = listener;
        let mut current_adopted = AdoptedPlayConn {
            id: 7,
            addr: peer_addr,
            uuid: Uuid::from_u128(0xdead_beef),
            name: "Alice".into(),
            stream: srv_stream.into_std().unwrap(),
            compression_threshold: threshold as i32,
            enc_cipher: Some(beichen_online_auth::Cfb8HalfState {
                key: key_s2c,
                iv: iv_s2c,
            }),
            dec_cipher: Some(beichen_online_auth::Cfb8HalfState {
                key: key_c2s,
                iv: iv_c2s,
            }),
            unread_decrypted: Vec::new(),
            pending_frames: Vec::new(),
            recv_play: 0,
            sent_wire_bytes: 0,
        };

        let mut cli_rx_buf = BytesMut::new();
        let mut cli_frame_dec = FrameDecoder::new();
        cli_frame_dec.set_threshold(threshold);

        for round in 0..3u8 {
            let (in_tx, in_rx) = crossbeam_channel::unbounded::<NetEvent>();
            let shared = NetShared::new(in_tx);
            let (prepared, handles) = shared.prepare_adopted_conns(vec![current_adopted]);
            let handle = handles.get(&7).unwrap().clone();

            let srv_task = tokio::spawn(serve_with_handoff(
                current_listener,
                prepared,
                None,
                cfg.clone(),
                shared.clone(),
            ));

            // 1. Client sends an encrypted, compressed Play packet to this worker.
            let c2s_payload = vec![0xA0 + round; 64]; // >= threshold so zlib compresses it
            let mut c2s_wire = Vec::new();
            codec::encode_frame(0x11 + round as i32, &c2s_payload, Some(threshold), &mut c2s_wire);
            beichen_online_auth::encrypt_cfb8(&mut cli_enc, &mut c2s_wire);
            client.write_all(&c2s_wire).await.unwrap();

            // Verify worker decoded the exact Play packet.
            let ev = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if let Ok(ev) = in_rx.try_recv() {
                        return ev;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("worker received c2s packet");
            match ev {
                NetEvent::Packet { conn, id, body, .. } => {
                    assert_eq!(conn, 7);
                    assert_eq!(id, 0x11 + round as i32);
                    assert_eq!(&body[..], &c2s_payload[..]);
                }
                _ => panic!("expected NetEvent::Packet"),
            }

            // 2. Worker queues a final encrypted S2C packet (like "Restarting...") right before quiesce.
            let s2c_payload = vec![0xB0 + round; 80];
            send_framed(&handle, 0x22 + round as i32, |b| b.extend_from_slice(&s2c_payload));

            // 3. Quiesce without disconnecting or sending FIN!
            let mut res = shared.quiesce_for_handoff(Duration::from_secs(3)).await;
            srv_task.await.unwrap().unwrap();
            assert!(
                in_rx.try_iter().all(|e| !matches!(e, NetEvent::Disconnected(_))),
                "quiesce must not emit NetEvent::Disconnected"
            );
            assert_eq!(res.conns.len(), 1);
            let q = res.conns.pop().unwrap();
            assert_eq!(q.id, 7);
            assert_eq!(q.compression_threshold, threshold as i32);
            assert!(q.enc_cipher.is_some() && q.dec_cipher.is_some());

            // 4. Client reads and decrypts the pre-quiesce S2C packet (no FIN, intact cipher!).
            let decoded = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if let Some(frame) = cli_frame_dec.decode_one(&mut cli_rx_buf).unwrap() {
                        return frame;
                    }
                    let before = cli_rx_buf.len();
                    let n = client.read_buf(&mut cli_rx_buf).await.unwrap();
                    assert!(n > 0, "unexpected EOF / TCP FIN from quiesced server");
                    beichen_online_auth::decrypt_cfb8(&mut cli_dec, &mut cli_rx_buf[before..before + n]);
                }
            })
            .await
            .expect("client received s2c frame");
            let mut r = &decoded[..];
            assert_eq!(VarInt::decode(&mut r).unwrap().0, 0x22 + round as i32);
            assert_eq!(r, &s2c_payload[..]);

            // Hand off listener + quiesced Play socket to the next round's worker.
            let std_listener = res.game_listener.expect("live listener preserved");
            std_listener.set_nonblocking(true).unwrap();
            current_listener = TcpListener::from_std(std_listener).unwrap();
            current_adopted = AdoptedPlayConn {
                id: q.id,
                addr: q.addr,
                uuid: Uuid::from_u128(0xdead_beef),
                name: "Alice".into(),
                stream: q.stream,
                compression_threshold: q.compression_threshold,
                enc_cipher: q.enc_cipher,
                dec_cipher: q.dec_cipher,
                unread_decrypted: q.unread_decrypted,
                pending_frames: q.pending_frames,
                recv_play: q.recv_play,
                sent_wire_bytes: q.sent_wire_bytes,
            };
        }
    }

    fn quiesce_test_handle(tx: mpsc::UnboundedSender<OutMsg>) -> Arc<ConnHandle> {
        Arc::new(ConnHandle {
            id: 7,
            tx: tx.clone(),
            addr: "127.0.0.1:0".parse().unwrap(),
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Mutex::new(None),
            name: Mutex::new(None),
            out: OutBatch::new(tx),
            protocol: ClientProtocol::Java777,
            sink: false,
        })
    }

    fn encrypted_wire(
        enc: &mut beichen_online_auth::Aes128Cfb8Enc,
        id: i32,
        payload: &[u8],
        threshold: usize,
    ) -> Vec<u8> {
        let mut wire = Vec::new();
        codec::encode_frame(id, payload, Some(threshold), &mut wire);
        beichen_online_auth::encrypt_cfb8(enc, &mut wire);
        wire
    }

    /// Frames queued behind the `Quiesce` marker (the tick thread's final
    /// flush landing just after the marker) are written before the write
    /// half is handed back — and the half is returned, not shut down.
    #[tokio::test]
    async fn writer_quiesce_returns_half_and_drains_frames_queued_behind_the_marker() {
        let (tx, rx) = mpsc::unbounded_channel::<OutMsg>();
        let handle = quiesce_test_handle(tx);
        let frame_a = Bytes::from_static(b"frame-a");
        let frame_b = Bytes::from_static(b"frame-b-behind-quiesce");
        handle.queue_frame(&frame_a);
        handle.queue_msg(OutMsg::Quiesce);
        handle.queue_frame(&frame_b);
        let (mut client, wr) = tokio::io::duplex(8192);
        let (returned_wr, enc) = tokio::time::timeout(
            Duration::from_secs(3),
            writer_task_inner(wr, rx, handle.clone(), None),
        )
        .await
        .expect("writer quiesces promptly")
        .expect("quiesce returns the write half instead of shutting it down");
        assert!(enc.is_none());
        drop(returned_wr);
        let mut wire = Vec::new();
        client.read_to_end(&mut wire).await.unwrap();
        let mut expected = frame_a.to_vec();
        expected.extend_from_slice(&frame_b);
        assert_eq!(wire, expected, "the frame behind Quiesce is written before the half is handed back");
        assert_eq!(handle.out.0.gate.queued.load(Ordering::Relaxed), 0);
    }

    /// An adopted writer seeded from a mid-stream snapshot continues the
    /// exact CFB8 stream (key + current feedback register), it does not
    /// restart encryption from the initial IV.
    #[tokio::test]
    async fn writer_restored_from_snapshot_encrypts_at_the_handoff_stream_position() {
        let key = [0x44u8; 16];
        let iv = [0x55u8; 16];
        let mut live_enc = beichen_online_auth::new_encryptor_with_iv(&key, &iv);
        let mut client_dec = beichen_online_auth::new_decryptor_with_iv(&key, &iv);
        let mut pre = b"pre-handoff plaintext".to_vec();
        beichen_online_auth::encrypt_cfb8(&mut live_enc, &mut pre);
        let mut pre_copy = pre.clone();
        beichen_online_auth::decrypt_cfb8(&mut client_dec, &mut pre_copy);
        assert_eq!(pre_copy, b"pre-handoff plaintext");

        let restored = beichen_online_auth::Aes128Cfb8Enc::from_state(live_enc.snapshot_state());
        let (tx, rx) = mpsc::unbounded_channel::<OutMsg>();
        let handle = quiesce_test_handle(tx);
        handle.queue_frame(&Bytes::from_static(b"post-handoff!"));
        handle.queue_msg(OutMsg::Quiesce);
        let (mut client, wr) = tokio::io::duplex(8192);
        let (returned_wr, enc) = tokio::time::timeout(
            Duration::from_secs(3),
            writer_task_inner(wr, rx, handle.clone(), Some(restored)),
        )
        .await
        .expect("writer quiesces promptly")
        .expect("quiesce returns the write half");
        drop(returned_wr);
        let mut wire = Vec::new();
        client.read_to_end(&mut wire).await.unwrap();
        assert_ne!(wire, b"post-handoff!", "the adopted writer must encrypt, not emit plaintext");
        let mut dec = wire.clone();
        beichen_online_auth::decrypt_cfb8(&mut client_dec, &mut dec);
        assert_eq!(dec, b"post-handoff!", "adopted writer continues the CFB8 stream at the snapshot position");
        assert!(enc.is_some(), "the live encryptor is handed back for the next quiesce");
    }

    struct QuiesceFailWriter;

    impl AsyncWrite for QuiesceFailWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Poll::Ready(Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "gone")))
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// Failure edge: a dead socket mid-frame ends the writer (no hang, no
    /// half handed back for a stream that can no longer be resumed).
    #[tokio::test]
    async fn writer_write_failure_before_quiesce_ends_the_writer_without_hanging() {
        let (tx, rx) = mpsc::unbounded_channel::<OutMsg>();
        let handle = quiesce_test_handle(tx);
        handle.queue_frame(&Bytes::from_static(b"never lands"));
        handle.queue_msg(OutMsg::Quiesce);
        let returned = tokio::time::timeout(
            Duration::from_secs(3),
            writer_task_inner(QuiesceFailWriter, rx, handle.clone(), None),
        )
        .await
        .expect("writer ends promptly on write failure");
        assert!(returned.is_none(), "a partial frame on a dead socket cannot hand off");
        assert_eq!(handle.out.0.gate.queued.load(Ordering::Relaxed), 0);
    }

    /// Nonempty-buffer handoff: a second pipelined packet and the first half
    /// of a third frame are in flight (read buffer / decoded-pending /
    /// kernel) when quiesce hits, plus one outbound frame still deferred in
    /// the `OutBatch` buffer. After adoption the remaining wire bytes
    /// complete packet 3, packet 4 follows, and every packet arrives
    /// exactly once, in order, with the cipher streams intact.
    #[tokio::test]
    async fn encrypted_compressed_handoff_with_pipelined_partial_and_deferred_frames() {
        let key_s2c: [u8; 16] = [0x10; 16];
        let iv_s2c: [u8; 16] = [0x20; 16];
        let key_c2s: [u8; 16] = [0x30; 16];
        let iv_c2s: [u8; 16] = [0x40; 16];
        let threshold: usize = 32;

        let mut cli_enc = beichen_online_auth::new_encryptor_with_iv(&key_c2s, &iv_c2s);
        let mut cli_dec = beichen_online_auth::new_decryptor_with_iv(&key_s2c, &iv_s2c);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).await.unwrap();
        let (srv_stream, peer_addr) = listener.accept().await.unwrap();

        let cfg = Arc::new(Config::default());
        let mut current_listener = listener;
        let mut current_adopted = AdoptedPlayConn {
            id: 7,
            addr: peer_addr,
            uuid: Uuid::from_u128(0xdead_beef),
            name: "Alice".into(),
            stream: srv_stream.into_std().unwrap(),
            compression_threshold: threshold as i32,
            enc_cipher: Some(beichen_online_auth::Cfb8HalfState { key: key_s2c, iv: iv_s2c }),
            dec_cipher: Some(beichen_online_auth::Cfb8HalfState { key: key_c2s, iv: iv_c2s }),
            unread_decrypted: Vec::new(),
            pending_frames: Vec::new(),
            recv_play: 0,
            sent_wire_bytes: 0,
        };

        let p1 = vec![0xA1u8; 64];
        let p2 = vec![0xA2u8; 96];
        let p3 = vec![0xA3u8; 80];
        let p4 = vec![0xA4u8; 48];
        let mut received: Vec<(i32, Vec<u8>)> = Vec::new();

        // Round 1: adopted worker.
        let (in_tx, in_rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(in_tx);
        let (prepared, handles) = shared.prepare_adopted_conns(vec![current_adopted]);
        let handle = handles.get(&7).unwrap().clone();
        let srv_task = tokio::spawn(serve_with_handoff(
            current_listener,
            prepared,
            None,
            cfg.clone(),
            shared.clone(),
        ));

        // Two complete packets pipelined in one write.
        let mut pipelined = encrypted_wire(&mut cli_enc, 0x11, &p1, threshold);
        pipelined.extend_from_slice(&encrypted_wire(&mut cli_enc, 0x12, &p2, threshold));
        client.write_all(&pipelined).await.unwrap();
        let first = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(ev) = in_rx.try_recv() {
                    return ev;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("packet 1 received");
        match first {
            NetEvent::Packet { id, body, .. } => received.push((id, body.to_vec())),
            _ => panic!("expected packet 1"),
        }
        assert_eq!(received, vec![(0x11, p1.clone())]);

        // Packet 3: only the first half of its encrypted wire frame goes out now.
        let p3_wire = encrypted_wire(&mut cli_enc, 0x13, &p3, threshold);
        let split = p3_wire.len() / 2;
        client.write_all(&p3_wire[..split]).await.unwrap();
        // Let the worker pull the partial frame toward its read buffer.
        // (Either the kernel buffer or `unread_decrypted` may hold it at
        // quiesce; the exact-once sequence below is the real assertion.)
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Outbound: one immediate frame, one still deferred in the batch buffer.
        let s2c_a = vec![0xB1u8; 80];
        let s2c_b = vec![0xB2u8; 72];
        send_framed(&handle, 0x21, |b| b.extend_from_slice(&s2c_a));
        let mut deferred = Vec::new();
        codec::encode_frame(0x22, &s2c_b, Some(threshold), &mut deferred);
        handle.out.defer(&deferred);

        let mut res = shared.quiesce_for_handoff(Duration::from_secs(3)).await;
        srv_task.await.unwrap().unwrap();
        for ev in in_rx.try_iter() {
            match ev {
                NetEvent::Packet { id, body, .. } => received.push((id, body.to_vec())),
                NetEvent::Disconnected(_) => panic!("quiesce must not emit NetEvent::Disconnected"),
                _ => {}
            }
        }
        assert_eq!(res.conns.len(), 1);
        let q = res.conns.pop().unwrap();
        assert!(
            received.iter().any(|(id, _)| *id == 0x12)
                || !q.pending_frames.is_empty()
                || !q.unread_decrypted.is_empty(),
            "pipelined/partial inbound bytes must be carried across the handoff: received={received:?} pending={} unread={}",
            q.pending_frames.len(),
            q.unread_decrypted.len()
        );

        // Round 2: adopt with whatever buffers the quiesce captured.
        let std_listener = res.game_listener.expect("live listener preserved");
        std_listener.set_nonblocking(true).unwrap();
        current_listener = TcpListener::from_std(std_listener).unwrap();
        current_adopted = AdoptedPlayConn {
            id: q.id,
            addr: q.addr,
            uuid: Uuid::from_u128(0xdead_beef),
            name: "Alice".into(),
            stream: q.stream,
            compression_threshold: q.compression_threshold,
            enc_cipher: q.enc_cipher,
            dec_cipher: q.dec_cipher,
            unread_decrypted: q.unread_decrypted,
            pending_frames: q.pending_frames,
            recv_play: q.recv_play,
            sent_wire_bytes: q.sent_wire_bytes,
        };
        let (in_tx2, in_rx2) = crossbeam_channel::unbounded::<NetEvent>();
        let shared2 = NetShared::new(in_tx2);
        let (prepared2, _handles2) = shared2.prepare_adopted_conns(vec![current_adopted]);
        let srv_task2 = tokio::spawn(serve_with_handoff(
            current_listener,
            prepared2,
            None,
            cfg.clone(),
            shared2.clone(),
        ));

        client.write_all(&p3_wire[split..]).await.unwrap();
        client.write_all(&encrypted_wire(&mut cli_enc, 0x14, &p4, threshold)).await.unwrap();

        let wanted: Vec<(i32, Vec<u8>)> =
            vec![(0x11, p1), (0x12, p2), (0x13, p3), (0x14, p4)];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while received.len() < wanted.len() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "packets stalled across the handoff: {received:?}"
            );
            match in_rx2.try_recv() {
                Ok(NetEvent::Packet { id, body, .. }) => received.push((id, body.to_vec())),
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
        assert_eq!(received, wanted, "every packet arrives exactly once, in order, across the handoff");

        // Both outbound frames decrypt in order after adoption.
        let mut cli_rx_buf = BytesMut::new();
        let mut cli_frame_dec = FrameDecoder::new();
        cli_frame_dec.set_threshold(threshold);
        let s2c = tokio::time::timeout(Duration::from_secs(3), async {
            let mut frames = Vec::new();
            while frames.len() < 2 {
                if let Some(frame) = cli_frame_dec.decode_one(&mut cli_rx_buf).unwrap() {
                    let mut r = &frame[..];
                    let id = VarInt::decode(&mut r).unwrap().0;
                    frames.push((id, r.to_vec()));
                    continue;
                }
                let before = cli_rx_buf.len();
                let n = client.read_buf(&mut cli_rx_buf).await.unwrap();
                assert!(n > 0, "unexpected EOF / TCP FIN from quiesced server");
                beichen_online_auth::decrypt_cfb8(&mut cli_dec, &mut cli_rx_buf[before..before + n]);
            }
            frames
        })
        .await
        .expect("both s2c frames arrive");
        assert_eq!(s2c, vec![(0x21, s2c_a), (0x22, s2c_b)]);

        // A second quiesce still hands the connection off cleanly.
        let res2 = shared2.quiesce_for_handoff(Duration::from_secs(3)).await;
        srv_task2.await.unwrap().unwrap();
        assert_eq!(res2.conns.len(), 1, "second quiesce also hands the connection off");
        assert!(in_rx2.try_iter().all(|e| !matches!(e, NetEvent::Disconnected(_))));
        drop(client);
        drop(res2);
    }

    /// A freeze must not wait out its full timeout for sockets that never
    /// reached Play: a peer silent in the handshake and a peer blocked in
    /// login are cut at once, while a Play connection present at the same
    /// quiesce is reunited and handed off with its stream intact (no FIN).
    #[tokio::test]
    async fn handoff_quiesce_cuts_pre_play_sockets_without_delaying_play_handoff() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // One Play-state connection, adopted the way a previous worker's
        // quiesce would hand it in (plaintext, no compression threshold).
        let mut play_client = TcpStream::connect(addr).await.unwrap();
        let (srv_stream, peer_addr) = listener.accept().await.unwrap();
        let adopted = AdoptedPlayConn {
            id: 7,
            addr: peer_addr,
            uuid: Uuid::from_u128(0xdead_beef),
            name: "Alice".into(),
            stream: srv_stream.into_std().unwrap(),
            compression_threshold: -1,
            enc_cipher: None,
            dec_cipher: None,
            unread_decrypted: Vec::new(),
            pending_frames: Vec::new(),
            recv_play: 0,
            sent_wire_bytes: 0,
        };
        let (in_tx, _in_rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(in_tx);
        let (prepared, _handles) = shared.prepare_adopted_conns(vec![adopted]);
        let cfg = Arc::new(Config::default());
        let srv_task = tokio::spawn(serve_with_handoff(listener, prepared, None, cfg, shared.clone()));

        // Pre-Play peer 1: connects and stays silent inside the handshake.
        let mut silent = TcpStream::connect(addr).await.unwrap();
        // Pre-Play peer 2: valid LOGIN handshake, then never sends its Hello,
        // leaving the login phase blocked on a socket read.
        let mut login_blocked = TcpStream::connect(addr).await.unwrap();
        let mut hs_body = Vec::new();
        handshake::Intention {
            protocol_version: mc_data::PROTOCOL_VERSION,
            host_name: "localhost".into(),
            port: 25565,
            intention: handshake::Intention::INTENT_LOGIN,
        }
        .encode(&mut hs_body);
        let mut hs = Vec::new();
        codec::encode_frame(handshake::Intention::ID, &hs_body, None, &mut hs);
        login_blocked.write_all(&hs).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;

        let started = tokio::time::Instant::now();
        let res = shared.quiesce_for_handoff(Duration::from_secs(3)).await;
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "pre-Play sockets delayed the freeze for {elapsed:?} of a 3s budget"
        );
        assert_eq!(res.conns.len(), 1, "only the Play connection is handed off");
        assert_eq!(res.conns[0].id, 7);
        assert!(res.game_listener.is_some(), "live listener preserved");
        tokio::time::timeout(Duration::from_secs(5), srv_task)
            .await
            .expect("accept loop ends on quiesce")
            .unwrap()
            .unwrap();

        // Both pre-Play sockets were closed promptly (EOF), not left hanging
        // on their handshake/login deadlines.
        for client in [&mut silent, &mut login_blocked] {
            let mut byte = [0u8; 1];
            let closed = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    match client.read(&mut byte).await {
                        Ok(0) => return,
                        Ok(_) => continue,
                        Err(e) => panic!("pre-Play socket read failed: {e}"),
                    }
                }
            })
            .await;
            assert!(closed.is_ok(), "pre-Play socket must be cut promptly at quiesce");
        }

        // The Play socket got no FIN: its stream was reunited, not closed,
        // so a read stays pending instead of returning EOF.
        let mut byte = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_millis(300), play_client.read(&mut byte)).await;
        assert!(read.is_err(), "quiesced Play stream must stay open for handoff, got {read:?}");
        drop(res);
    }
}

#[cfg(test)]
mod off_tick_ping_tests {
    use super::shared_frame_tests::test_conn;
    use super::*;

    fn decode_single_frame(raw: &[u8], threshold: Option<usize>) -> (i32, Vec<u8>) {
        let mut dec = FrameDecoder::new();
        if let Some(t) = threshold {
            dec.set_threshold(t);
        }
        let mut buf = BytesMut::from(raw);
        let frames = dec.decode(&mut buf).expect("decode valid frame");
        assert_eq!(frames.len(), 1);
        assert!(buf.is_empty());
        let mut r = &frames[0][..];
        let id = VarInt::decode(&mut r).expect("packet id").0;
        (id, r.to_vec())
    }

    #[test]
    fn off_tick_ping_bypasses_and_does_not_flush_deferred_out_batch() {
        let (in_tx, _in_rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(in_tx);
        assert!(shared.off_tick_ping(), "off_tick_ping must default to true");

        let (conn, mut rx) = test_conn(Some(256));
        let deferred_payload = [0x11u8, 0x22, 0x33, 0x44];
        let deferred_frame = frame_one(0x55, &deferred_payload, Some(256));

        let scope = defer_flushes();
        conn.queue_frame_slice(&deferred_frame);
        assert!(rx.try_recv().is_err(), "deferred frame stays buffered inside FlushScope");

        let ts: i64 = 0x0123_4567_89ab_cdef_u64 as i64;
        let handled = try_handle_off_tick_ping(
            &conn,
            &shared,
            mc_data::packets::play::serverbound::PING_REQUEST,
            &ts.to_be_bytes(),
        );
        assert!(handled);
        assert_eq!(conn.recv_play.load(Ordering::Acquire), 1);

        // Only PongResponse was pushed onto `tx`; the deferred batch remains untouched.
        let pong_frame = match rx.try_recv() {
            Ok(OutMsg::Frame(f)) => f,
            _ => panic!("expected immediate off-tick PongResponse frame"),
        };
        assert!(
            rx.try_recv().is_err(),
            "off-tick PongResponse must NOT prematurely flush a deferred OutBatch"
        );
        assert_eq!(
            decode_single_frame(&pong_frame, Some(256)),
            (
                mc_data::packets::play::clientbound::PONG_RESPONSE,
                ts.to_be_bytes().to_vec(),
            )
        );

        // Dropping FlushScope now flushes the deferred frame cleanly.
        drop(scope);
        let flushed = match rx.try_recv() {
            Ok(OutMsg::Frame(f)) => f,
            _ => panic!("expected deferred frame after FlushScope drop"),
        };
        assert_eq!(
            decode_single_frame(&flushed, Some(256)),
            (0x55, deferred_payload.to_vec())
        );
    }

    #[test]
    fn off_tick_ping_frames_uncompressed_and_compressed_thresholds() {
        let (in_tx, _in_rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(in_tx);
        let ts: i64 = 1_700_000_000_123;
        let body = ts.to_be_bytes();

        for threshold in [None, Some(256), Some(0)] {
            let (conn, mut rx) = test_conn(threshold);
            assert!(try_handle_off_tick_ping(
                &conn,
                &shared,
                mc_data::packets::play::serverbound::PING_REQUEST,
                &body,
            ));
            let frame = match rx.try_recv() {
                Ok(OutMsg::Frame(f)) => f,
                _ => panic!("expected PongResponse frame for threshold {threshold:?}"),
            };
            // Verify threshold = Some(0) actually emits a zlib-compressed frame (`dataLen > 0`).
            if threshold == Some(0) {
                let mut cur = &frame[..];
                let _frame_len = VarInt::decode(&mut cur).unwrap().0;
                let data_len = VarInt::decode(&mut cur).unwrap().0;
                assert!(
                    data_len > 0,
                    "threshold=0 must emit a compressed frame (got data_len={data_len})"
                );
            }
            assert_eq!(
                decode_single_frame(&frame, threshold),
                (mc_data::packets::play::clientbound::PONG_RESPONSE, body.to_vec()),
            );
        }
    }

    #[test]
    fn off_tick_ping_falls_through_when_disabled_malformed_or_other_packet() {
        let (in_tx, _in_rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(in_tx);
        let (conn, mut rx) = test_conn(Some(256));

        // Malformed payload lengths must fall through to the tick thread's decode-fault path.
        for bad_len in [0usize, 4, 7, 9, 16] {
            let bad = vec![0u8; bad_len];
            assert!(!try_handle_off_tick_ping(
                &conn,
                &shared,
                mc_data::packets::play::serverbound::PING_REQUEST,
                &bad,
            ));
        }
        // Serverbound Pong (anticheat transaction barrier) and KeepAlive stay on the tick thread.
        assert!(!try_handle_off_tick_ping(
            &conn,
            &shared,
            mc_data::packets::play::serverbound::PONG,
            &42i32.to_be_bytes(),
        ));
        assert!(!try_handle_off_tick_ping(
            &conn,
            &shared,
            mc_data::packets::play::serverbound::KEEP_ALIVE,
            &99i64.to_be_bytes(),
        ));
        // Explicitly disabling `off_tick_ping` sends PingRequest to the tick thread too.
        shared.set_off_tick_ping(false);
        assert!(!shared.off_tick_ping());
        assert!(!try_handle_off_tick_ping(
            &conn,
            &shared,
            mc_data::packets::play::serverbound::PING_REQUEST,
            &1234i64.to_be_bytes(),
        ));
        assert!(rx.try_recv().is_err());
        assert_eq!(conn.recv_play.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn off_tick_ping_tcp_under_5ms_with_paused_tick_thread_and_deferred_batch() {
        for threshold_i32 in [-1i32, 256, 0] {
            let threshold = (threshold_i32 >= 0).then_some(threshold_i32 as usize);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let mut client = TcpStream::connect(addr).await.unwrap();
            let _ = client.set_nodelay(true);
            let (srv_stream, peer_addr) = listener.accept().await.unwrap();
            let _ = srv_stream.set_nodelay(true);

            let adopted = AdoptedPlayConn {
                id: 1,
                addr: peer_addr,
                uuid: Uuid::from_u128(0x1234),
                name: "Pinger".into(),
                stream: srv_stream.into_std().unwrap(),
                compression_threshold: threshold_i32,
                enc_cipher: None,
                dec_cipher: None,
                unread_decrypted: Vec::new(),
                pending_frames: Vec::new(),
                recv_play: 0,
                sent_wire_bytes: 0,
            };
            let (in_tx, in_rx) = crossbeam_channel::unbounded::<NetEvent>();
            let shared = NetShared::new(in_tx);
            let (prepared, handles) = shared.prepare_adopted_conns(vec![adopted]);
            let handle = handles[&1].clone();
            let cfg = Arc::new(Config::default());
            let srv_task =
                tokio::spawn(serve_with_handoff(listener, prepared, None, cfg, shared.clone()));

            let mut dec = FrameDecoder::new();
            if let Some(t) = threshold {
                dec.set_threshold(t);
            }
            let mut rbuf = BytesMut::with_capacity(256);

            async fn read_one(
                client: &mut TcpStream,
                dec: &mut FrameDecoder,
                rbuf: &mut BytesMut,
            ) -> (i32, Vec<u8>) {
                loop {
                    if let Some(mut f) = dec.decode_one(rbuf).unwrap() {
                        let mut r = &f[..];
                        let id = VarInt::decode(&mut r).unwrap().0;
                        let consumed = f.len() - r.len();
                        let body = f.split_off(consumed);
                        return (id, body.to_vec());
                    }
                    let n = tokio::time::timeout(Duration::from_secs(2), client.read_buf(rbuf))
                        .await
                        .expect("timed out reading packet")
                        .unwrap();
                    assert_ne!(n, 0, "unexpected EOF");
                }
            }

            // Warm up the Play loop so task scheduling does not skew the RTT check.
            let warm_ts = 7i64.to_be_bytes();
            let mut warm_wire = Vec::new();
            codec::encode_frame(
                mc_data::packets::play::serverbound::PING_REQUEST,
                &warm_ts,
                threshold,
                &mut warm_wire,
            );
            client.write_all(&warm_wire).await.unwrap();
            let (wid, wbody) = read_one(&mut client, &mut dec, &mut rbuf).await;
            assert_eq!(wid, mc_data::packets::play::clientbound::PONG_RESPONSE);
            assert_eq!(wbody, warm_ts);

            // Hold a deferred tick-thread OutBatch while sending a timed PingRequest
            // with NO tick thread draining `in_rx`.
            let deferred_body = [0xAAu8, 0xBB, 0xCC];
            let deferred_frame = frame_one(0x42, &deferred_body, threshold);
            let scope = defer_flushes();
            handle.queue_frame_slice(&deferred_frame);

            let ts = 0x1122_3344_5566_7788_i64.to_be_bytes();
            let mut ping_wire = Vec::new();
            codec::encode_frame(
                mc_data::packets::play::serverbound::PING_REQUEST,
                &ts,
                threshold,
                &mut ping_wire,
            );
            let started = std::time::Instant::now();
            client.write_all(&ping_wire).await.unwrap();
            let (pid, pbody) = read_one(&mut client, &mut dec, &mut rbuf).await;
            let rtt = started.elapsed();

            assert_eq!(pid, mc_data::packets::play::clientbound::PONG_RESPONSE);
            assert_eq!(pbody, ts);
            assert!(
                rtt < Duration::from_millis(5),
                "off-tick ping RTT for threshold={threshold_i32} took {rtt:?} (expected < 5ms)"
            );
            assert!(
                in_rx.try_recv().is_err(),
                "off-tick PingRequest must not queue a NetEvent::Packet onto the tick thread"
            );
            assert_eq!(handle.recv_play.load(Ordering::Acquire), 2);

            // Confirm the deferred batch was NOT flushed by the off-tick PongResponse.
            let premature =
                tokio::time::timeout(Duration::from_millis(20), client.read_buf(&mut rbuf)).await;
            assert!(
                premature.is_err(),
                "deferred OutBatch must stay buffered until FlushScope drops"
            );

            drop(scope);
            let (did, dbody) = read_one(&mut client, &mut dec, &mut rbuf).await;
            assert_eq!((did, dbody), (0x42, deferred_body.to_vec()));

            // Verify ServerboundPlay::Pong and KeepAlive still reach `in_rx` (tick thread).
            let mut pong_wire = Vec::new();
            codec::encode_frame(
                mc_data::packets::play::serverbound::PONG,
                &42i32.to_be_bytes(),
                threshold,
                &mut pong_wire,
            );
            let mut ka_wire = Vec::new();
            codec::encode_frame(
                mc_data::packets::play::serverbound::KEEP_ALIVE,
                &99i64.to_be_bytes(),
                threshold,
                &mut ka_wire,
            );
            client.write_all(&pong_wire).await.unwrap();
            client.write_all(&ka_wire).await.unwrap();

            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            let mut seen_ids = Vec::new();
            while seen_ids.len() < 2 {
                if let Ok(NetEvent::Packet { id, .. }) = in_rx.try_recv() {
                    seen_ids.push(id);
                } else {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "timed out waiting for Pong/KeepAlive on tick channel"
                    );
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
            assert_eq!(
                seen_ids,
                vec![
                    mc_data::packets::play::serverbound::PONG,
                    mc_data::packets::play::serverbound::KEEP_ALIVE,
                ]
            );

            shared.cancel.cancel();
            drop(client);
            let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
        }
    }
}
