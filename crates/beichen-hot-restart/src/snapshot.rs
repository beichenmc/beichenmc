//! Versioned, `lz4_flex`-compressed, CRC32-verified snapshot of live server and
//! Play-state player data handed from Worker A to Worker B during a hot restart.

use std::net::SocketAddr;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::protocol::{HANDOFF_MAGIC, HANDOFF_SCHEMA_V1};

/// Serializable 16-byte key + 16-byte feedback register for one half of a live
/// AES-128/CFB8 stream cipher (mirrors `beichen_online_auth::Cfb8HalfState`
/// without pulling TLS/HTTP dependencies into `beichen-hot-restart`).
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cfb8HalfSnapshot {
    pub key: [u8; 16],
    pub iv: [u8; 16],
}

impl std::fmt::Debug for Cfb8HalfSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cfb8HalfSnapshot")
            .field("key", &"<redacted>")
            .field("iv", &"<redacted>")
            .finish()
    }
}

/// Maximum decompressed snapshot size (256 MiB defensive bound; Tier 2 may carry
/// hundreds of dirty chunks).
pub const MAX_SNAPSHOT_UNCOMPRESSED_BYTES: usize = 256 * 1024 * 1024;

/// Maximum compressed snapshot envelope size (header + `lz4_flex` block).
/// A valid envelope's compressed payload never exceeds its uncompressed
/// payload by more than the LZ4 worst-case expansion (`input / 255 + 16`),
/// so this cap adds generous margin over that bound. Enforced *before* any
/// allocation sized by a claimed length, on both encode and decode paths
/// (decode callers must not `vec!` a peer-claimed compressed length first).
pub const MAX_SNAPSHOT_COMPRESSED_BYTES: usize =
    MAX_SNAPSHOT_UNCOMPRESSED_BYTES + MAX_SNAPSHOT_UNCOMPRESSED_BYTES / 64 + 16;

/// Serializable 128-bit UUID wrapper (keeps workspace `uuid` free of extra features).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UuidBytes(pub [u8; 16]);

impl From<Uuid> for UuidBytes {
    #[inline]
    fn from(u: Uuid) -> Self {
        Self(*u.as_bytes())
    }
}

impl From<UuidBytes> for Uuid {
    #[inline]
    fn from(b: UuidBytes) -> Self {
        Uuid::from_bytes(b.0)
    }
}

/// Top-level v1 handoff snapshot transferred via `memfd`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HandoffSnapshotV1 {
    pub schema_version: u32,
    pub protocol_version: i32,
    pub generation: u64,
    pub freeze_start_unix_ms: u64,
    pub core: ServerCoreSnapshot,
    pub players: Vec<PlayerHandoffSnapshot>,
    /// Preserved `(bossbar_identifier, uuid)` pairs for `CustomBossEvents` so
    /// NBT reloads do not mint fresh UUIDs and duplicate bars on client HUDs.
    pub custom_bossbar_uuids: Vec<BossBarUuidEntry>,
    /// Server-wide UI names currently synced to clients before restart.
    pub ui_shadow: UiShadowSnapshot,
    /// UUIDs currently marked `hidden_by_default` (vanished staff, etc.).
    pub hidden_by_default: Vec<UuidBytes>,
    /// Phase 3 Tier 2 live chunk, scheduled-tick, and entity-tree overlay
    /// (packed in binary right after JSON inside the `lz4_flex` `memfd` stream).
    #[serde(skip)]
    pub tier2_world_overlay: Option<Tier2WorldOverlay>,
    /// Phase 4 per-plugin serialized state blobs returned by `wit-hot-restart`
    /// `on-hot-save()` hooks (packed in binary inside the `lz4_flex` stream).
    #[serde(skip)]
    pub plugin_states: Vec<PluginHotState>,
}

/// Maximum number of plugin hot-states carried in one handoff snapshot.
pub const MAX_PLUGIN_STATES: u32 = 256;
/// Maximum serialized state payload for a single plugin.
pub const MAX_PLUGIN_STATE_BYTES: u32 = 4 * 1024 * 1024;
/// Maximum aggregate serialized plugin state across all plugins.
pub const MAX_PLUGIN_STATES_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
/// Defensive cap for length-prefixed vector counts inside a snapshot
/// payload. Every count is additionally bounded by the remaining
/// undecoded byte length before any allocation sized by it, so a corrupt
/// or hostile snapshot cannot force a huge preallocation.
pub const MAX_SNAPSHOT_VEC_COUNT: u32 = 1_000_000;

/// Serialized hot-restart state blob owned by one WASM plugin (`wit-hot-restart`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginHotState {
    pub plugin_id: String,
    pub state: Vec<u8>,
}

/// Phase 3 Tier 2 live world overlay transferred in-memory via `memfd`,
/// eliminating synchronous `.mca` chunk/entity flush & disk reload from the freeze
/// window and preserving exact non-player entity IDs with zero client blink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier2WorldOverlay {
    pub levels: Vec<Tier2LevelOverlay>,
}

/// Per-level live chunk, scheduled-tick, and entity-tree overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier2LevelOverlay {
    pub level_id: u8,
    pub dimension: String,
    pub ticks: Tier2WorldTicksState,
    pub chunks: Vec<Tier2ChunkSnapshot>,
    pub entity_trees: Vec<Tier2EntityTreeSnapshot>,
    pub raw_entity_chunks: Vec<Tier2RawEntityChunk>,
}

/// Scalar clocks and RNG counters for one level's `WorldTicks`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tier2WorldTicksState {
    pub game_time: i64,
    pub rand_value: i32,
    pub sub_tick: i64,
    pub game_seed: u64,
    pub game_index: u64,
}

/// One resident loaded chunk transferred live in memory with baked scheduled ticks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier2ChunkSnapshot {
    pub cx: i32,
    pub cz: i32,
    /// Named Anvil chunk NBT bytes (`mc_world::chunk_to_nbt` + `mc_nbt::write_named`),
    /// carrying sections, biomes, skylight/blocklight, block entities, structures,
    /// and pending `block_ticks` / `fluid_ticks`.
    pub nbt_bytes: Vec<u8>,
    pub dirty: bool,
    pub in_halo: bool,
    pub unviewed_ticks: u32,
    pub entities_loaded: bool,
    pub entity_empty: bool,
}

/// One live non-player entity tree (root + recursive passengers) preserving exact
/// original EIDs and `EntityTracker` viewer sets so clients see zero entity blink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier2EntityTreeSnapshot {
    pub chunk_x: i32,
    pub chunk_z: i32,
    /// Exact original entity IDs in recursive preorder matching `entity_tree_to_nbt`.
    pub eids_preorder: Vec<i32>,
    /// Named NBT bytes (`mc_nbt::write_named("", &tag)`) of root + nested `Passengers`.
    pub nbt_bytes: Vec<u8>,
    /// Per-entity online player viewer EIDs (`(entity_eid, viewer_player_eids)`).
    pub tracked_viewers: Vec<(i32, Vec<i32>)>,
}

/// Unmodelled raw entity compounds preserved verbatim for one chunk (`EntityPersistence.raw`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tier2RawEntityChunk {
    pub cx: i32,
    pub cz: i32,
    pub compounds_nbt: Vec<Vec<u8>>,
}

/// Core clocks, counters, and global switches preserved across restarts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServerCoreSnapshot {
    pub tick_count: u64,
    pub next_eid: i32,
    pub next_conn_id: u64,
    pub rng_seed: Option<u64>,
    pub rng_base: u64,
    pub rng_counter: u64,
    pub sound_seed_counter: u64,
    pub weather_rain: bool,
    pub weather_thunder: bool,
    pub tickrate: TickRateSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TickRateSnapshot {
    pub tick_rate: f32,
    pub frozen: bool,
    pub sprint_ticks_remaining: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BossBarUuidEntry {
    pub id: String,
    pub uuid: UuidBytes,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiShadowSnapshot {
    pub objective_names: Vec<String>,
    pub team_names: Vec<String>,
    /// All active bossbar UUIDs (custom + wither + plugin) that may be visible on clients.
    pub bossbar_uuids: Vec<UuidBytes>,
}

/// Transport, crypto, and framing metadata for one adopted live TCP socket.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConnHandoffMeta {
    pub conn_id: u64,
    pub addr: SocketAddr,
    /// Compression threshold (`-1` = disabled, `>= 0` = active threshold).
    pub compression_threshold: i32,
    /// Server -> Client AES-128/CFB8 state (`None` when unencrypted).
    pub enc_cipher: Option<Cfb8HalfSnapshot>,
    /// Client -> Server AES-128/CFB8 state (`None` when unencrypted).
    pub dec_cipher: Option<Cfb8HalfSnapshot>,
    /// Already-read and already-decrypted plaintext tail bytes from `Io::buf`.
    pub unread_decrypted: Vec<u8>,
    /// Already-decoded complete frames parked in `Io::pending`.
    pub pending_frames: Vec<Vec<u8>>,
    /// Monotonic play packet counter carried from `ConnHandle.recv_play`.
    pub recv_play: u64,
    /// Monotonic wire bytes queued on the outbound writer (`OutGate.sent`).
    pub sent_wire_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfilePropertySnapshot {
    pub name: String,
    pub value: String,
    pub signature: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfileSnapshot {
    pub uuid: UuidBytes,
    pub name: String,
    pub properties: Vec<ProfilePropertySnapshot>,
    pub address: SocketAddr,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientInfoSnapshot {
    pub locale: String,
    pub view_distance: i8,
    pub chat_visibility: i32,
    pub chat_colors: bool,
    pub skin_parts: u8,
    pub main_hand: i32,
    pub text_filtering: bool,
    pub allows_listing: bool,
    pub particle_status: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HandshakeSnapshot {
    pub host: String,
    pub port: u16,
    pub protocol_version: i32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrackingViewSnapshot {
    pub center_x: i32,
    pub center_z: i32,
    pub view_distance: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChunkSenderSnapshot {
    pub view: Option<TrackingViewSnapshot>,
    pub seen: Vec<(i32, i32)>,
    pub pending: Vec<(i32, i32)>,
    pub desired_chunks_per_tick: f32,
    pub batch_quota: f32,
    pub unacknowledged_batches: i32,
    pub max_unacknowledged_batches: i32,
    pub view_loads: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct KeepAliveSnapshot {
    /// FIFO challenge IDs and elapsed milliseconds at freeze start.
    pub challenges: [Option<(i64, i64)>; 4],
    pub last_sent_age_ms: Option<i64>,
    pub latency: i32,
    pub idle_ticks: u32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct MetaShadowSnapshot {
    pub flags: i8,
    pub living_flags: i8,
    pub pose: i32,
    pub health: f32,
    pub absorption: f32,
    pub air: i32,
    pub sent: bool,
}

/// Complete live Play-state snapshot for one connected Java player.
///
/// Persistent survival fields (inventory, ender chest, advancements, stats,
/// playerdata NBT) are flushed to disk during Tier 1 quiesce and reloaded
/// alongside this live runtime overlay so nothing client-synchronized is lost.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlayerHandoffSnapshot {
    pub conn: ConnHandoffMeta,
    pub eid: i32,
    pub level_id: u8,
    pub profile: ProfileSnapshot,
    pub client_info: ClientInfoSnapshot,
    pub brand: Option<String>,
    pub handshake: HandshakeSnapshot,
    pub plugin_channels: Vec<String>,
    pub op_level: u8,

    // Live spatial / movement / abilities state
    pub pos: [f64; 3],
    pub y_rot: f32,
    pub x_rot: f32,
    pub on_ground: bool,
    pub delta: [f64; 3],
    pub expected_dist: [f64; 3],
    pub first_good: [f64; 3],
    pub last_good: [f64; 3],
    pub gamemode: i32,
    pub previous_gamemode: Option<i32>,
    pub is_flying: bool,
    pub may_fly: Option<bool>,
    pub fly_speed: f32,

    // Protocol guards & active interaction state
    pub awaiting_teleport: i32,
    pub awaiting_pos: Option<[f64; 3]>,
    pub awaiting_teleport_time: u64,
    pub client_loaded: bool,
    pub waiting_for_respawn: bool,
    pub dead: bool,
    pub next_chat_index: i32,
    pub container_counter: i32,
    pub tick_count: i32,
    pub block_changed_ack_pending: i32,
    pub game_ticks: i32,
    pub destroying: Option<[i32; 3]>,
    pub destroy_start_tick: i32,
    pub delayed_destroy: Option<([i32; 3], i32)>,
    pub last_sent_destroy_state: i32,
    pub destroy_direction: i32,

    // Synced metadata / health / chunk / keepalive shadows
    pub shared_flag_bits: u8,
    pub pose: i32,
    pub forced_pose: Option<i32>,
    pub living_flags: i8,
    pub last_sent_health: f32,
    pub last_sent_food: i32,
    pub last_sent_sat_zero: bool,
    pub meta_shadow: MetaShadowSnapshot,
    pub effect_particles_shadow: Option<(Vec<i32>, bool)>,
    pub chunk_sender: ChunkSenderSnapshot,
    pub keepalive: KeepAliveSnapshot,
    pub item_cooldowns: Vec<(String, i32)>,
    pub attack_strength_ticks: i32,

    // Visibility, tracker & anticheat continuity
    pub hidden_entities: Vec<i32>,
    pub hidden_tab_entries: Vec<i32>,
    pub hidden_by_default: bool,
    pub hidden_command_paths: Vec<Vec<String>>,
    /// Non-player entity IDs currently spawned on this client (Tier 1 emits one
    /// `RemoveEntities` batch for these on attach before re-spawning loaded entities).
    pub tracked_non_player_eids: Vec<i32>,
    /// Other online player entity IDs currently spawned on this client (pre-seeded
    /// into `EntityTracker` on Worker B so online players never flicker or duplicate).
    pub seen_player_eids: Vec<i32>,
    /// Anticheat transaction barrier state.
    pub ac_ping_seq: i32,
    pub ac_pending_pings: Vec<(i32, u64)>,
    /// Optional non-player vehicle entity ID this player is currently riding (preserved
    /// verbatim under Tier 2 so mounted players stay seated across hot restarts).
    #[serde(default)]
    pub vehicle_eid: Option<i32>,
    /// Optional live named-NBT bytes of this player's merged `PlayerData` root compound
    /// (packed in binary inside the `lz4_flex` stream so Worker B restores survival
    /// data from RAM without synchronous `players/data/<uuid>.dat` disk I/O).
    #[serde(skip)]
    pub playerdata_nbt: Option<Vec<u8>>,
}

/// Encoded `lz4_flex` snapshot payload + integrity metadata.
#[derive(Debug, Clone)]
pub struct EncodedSnapshot {
    pub bytes: Vec<u8>,
    pub uncompressed_len: u64,
    pub crc32: u32,
}

/// Plugin-state allowance shared by encode and decode: at most
/// [`MAX_PLUGIN_STATES`] plugins, each payload at most
/// [`MAX_PLUGIN_STATE_BYTES`], aggregate at most
/// [`MAX_PLUGIN_STATES_TOTAL_BYTES`]. Returns the new aggregate total.
/// Decode calls this with the *declared* payload length before reading the
/// bytes, so an oversized declaration is rejected before any allocation
/// sized by it; encode calls it per state before serializing anything.
fn check_plugin_allowance(count: u32, payload_len: usize, total_bytes: u64) -> Result<u64> {
    if count > MAX_PLUGIN_STATES {
        bail!(
            "plugin state count {count} exceeds limit {MAX_PLUGIN_STATES}"
        );
    }
    if payload_len as u64 > MAX_PLUGIN_STATE_BYTES as u64 {
        bail!(
            "plugin state payload {payload_len} bytes exceeds limit {MAX_PLUGIN_STATE_BYTES}"
        );
    }
    let total = total_bytes + payload_len as u64;
    if total > MAX_PLUGIN_STATES_TOTAL_BYTES {
        bail!(
            "aggregate plugin state {total} bytes exceeds limit {MAX_PLUGIN_STATES_TOTAL_BYTES}"
        );
    }
    Ok(total)
}

fn validate_plugin_states(states: &[PluginHotState]) -> Result<()> {
    let count = states.len() as u32;
    // Count check first so an over-limit Vec is rejected even if every
    // payload is empty.
    check_plugin_allowance(count, 0, 0)?;
    let mut total = 0u64;
    for ps in states {
        total = check_plugin_allowance(count, ps.state.len(), total)?;
    }
    Ok(())
}

/// Serialize and `lz4_flex`-compress a [`HandoffSnapshotV1`] with a versioned header and CRC32.
///
/// Wire format inside the `memfd` blob:
/// `[8-byte HANDOFF_MAGIC][u32 LE schema_version][u32 LE uncompressed_len][lz4 block payload]`
///
/// Inside the `lz4` uncompressed payload:
/// `[u32 LE json_len][UTF-8 JSON metadata][compact binary trailer for playerdata, plugin states, and Tier 2 world overlay]`
///
/// The CRC32 is computed over the entire outer envelope bytes.
pub fn encode_snapshot(snapshot: &HandoffSnapshotV1) -> Result<EncodedSnapshot> {
    validate_plugin_states(&snapshot.plugin_states)?;
    let json = serde_json::to_vec(snapshot).context("serialize HandoffSnapshotV1")?;
    let mut payload = Vec::with_capacity(4 + json.len() + 64);
    put_u32(&mut payload, json.len() as u32);
    payload.extend_from_slice(&json);

    // Binary trailer 1: per-player live PlayerData NBT blobs (keyed by conn_id).
    let pd_count = snapshot
        .players
        .iter()
        .filter(|p| p.playerdata_nbt.is_some())
        .count();
    put_u32(&mut payload, pd_count as u32);
    for p in &snapshot.players {
        if let Some(ref bytes) = p.playerdata_nbt {
            put_u64(&mut payload, p.conn.conn_id);
            put_bytes(&mut payload, bytes);
        }
    }

    // Binary trailer 2: Phase 4 plugin hot-restart state blobs.
    put_u32(&mut payload, snapshot.plugin_states.len() as u32);
    for ps in &snapshot.plugin_states {
        put_str(&mut payload, &ps.plugin_id);
        put_bytes(&mut payload, &ps.state);
    }

    // Binary trailer 3: Phase 3 Tier 2 live world overlay.
    match &snapshot.tier2_world_overlay {
        None => payload.push(0),
        Some(overlay) => {
            payload.push(1);
            encode_tier2_overlay(&mut payload, overlay);
        }
    }

    if payload.len() > MAX_SNAPSHOT_UNCOMPRESSED_BYTES {
        bail!(
            "snapshot uncompressed size {} exceeds {} byte limit",
            payload.len(),
            MAX_SNAPSHOT_UNCOMPRESSED_BYTES
        );
    }
    let compressed = lz4_flex::block::compress(&payload);
    if 16 + compressed.len() > MAX_SNAPSHOT_COMPRESSED_BYTES {
        bail!(
            "compressed snapshot size {} exceeds {} byte limit",
            16 + compressed.len(),
            MAX_SNAPSHOT_COMPRESSED_BYTES
        );
    }
    let mut envelope = Vec::with_capacity(16 + compressed.len());
    envelope.extend_from_slice(&HANDOFF_MAGIC);
    envelope.extend_from_slice(&snapshot.schema_version.to_le_bytes());
    envelope.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    envelope.extend_from_slice(&compressed);

    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&envelope);
    let crc32 = hasher.finalize();

    Ok(EncodedSnapshot {
        bytes: envelope,
        uncompressed_len: payload.len() as u64,
        crc32,
    })
}

/// Verify magic, schema version, CRC32, and decompress a [`HandoffSnapshotV1`].
pub fn decode_snapshot(
    envelope: &[u8],
    expected_crc32: u32,
    expected_protocol_version: i32,
) -> Result<HandoffSnapshotV1> {
    if envelope.len() < 16 {
        bail!("snapshot envelope truncated ({} bytes)", envelope.len());
    }
    if envelope.len() > MAX_SNAPSHOT_COMPRESSED_BYTES {
        bail!(
            "compressed snapshot length {} exceeds {} byte limit",
            envelope.len(),
            MAX_SNAPSHOT_COMPRESSED_BYTES
        );
    }
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(envelope);
    let actual_crc = hasher.finalize();
    if actual_crc != expected_crc32 {
        bail!(
            "snapshot CRC32 mismatch (expected {expected_crc32:#010x}, got {actual_crc:#010x})"
        );
    }
    if &envelope[0..8] != HANDOFF_MAGIC.as_slice() {
        bail!("invalid hot-restart snapshot magic");
    }
    let schema = u32::from_le_bytes(envelope[8..12].try_into().unwrap());
    if schema != HANDOFF_SCHEMA_V1 {
        bail!(
            "unsupported hot-restart snapshot schema v{schema} (expected v{HANDOFF_SCHEMA_V1})"
        );
    }
    let uncompressed_len = u32::from_le_bytes(envelope[12..16].try_into().unwrap()) as usize;
    if uncompressed_len > MAX_SNAPSHOT_UNCOMPRESSED_BYTES {
        bail!(
            "snapshot uncompressed length {uncompressed_len} exceeds {} byte limit",
            MAX_SNAPSHOT_UNCOMPRESSED_BYTES
        );
    }
    let raw = lz4_flex::block::decompress(&envelope[16..], uncompressed_len)
        .context("decompress HandoffSnapshotV1")?;
    let mut r = BinReader::new(&raw);
    let json_len = r.get_u32()? as usize;
    let json_slice = r.get_slice(json_len)?;
    let mut snap: HandoffSnapshotV1 =
        serde_json::from_slice(json_slice).context("deserialize HandoffSnapshotV1")?;
    if snap.protocol_version != expected_protocol_version {
        bail!(
            "hot-restart protocol mismatch: snapshot is protocol {}, worker speaks {}",
            snap.protocol_version,
            expected_protocol_version
        );
    }

    // Binary trailer 1: per-player live PlayerData NBT blobs.
    let pd_count = r.get_bounded_count("playerdata entries", 12)?;
    if pd_count > 0 {
        let mut by_conn = std::collections::HashMap::with_capacity(pd_count);
        for _ in 0..pd_count {
            let conn_id = r.get_u64()?;
            let bytes = r.get_bytes()?;
            by_conn.insert(conn_id, bytes);
        }
        for p in &mut snap.players {
            if let Some(bytes) = by_conn.remove(&p.conn.conn_id) {
                p.playerdata_nbt = Some(bytes);
            }
        }
    }

    // Binary trailer 2: Phase 4 plugin hot-restart state blobs. Count and
    // each declared payload length are validated before the allocation
    // they size; the running aggregate bounds retained state.
    let plugin_count = r.get_u32()?;
    check_plugin_allowance(plugin_count, 0, 0)?;
    snap.plugin_states = Vec::with_capacity(plugin_count as usize);
    let mut plugin_total: u64 = 0;
    for _ in 0..plugin_count {
        let plugin_id = r.get_str()?;
        let state_len = r.get_u32()? as usize;
        plugin_total = check_plugin_allowance(plugin_count, state_len, plugin_total)?;
        let state = r.get_slice(state_len)?.to_vec();
        snap.plugin_states.push(PluginHotState { plugin_id, state });
    }

    // Binary trailer 3: Phase 3 Tier 2 live world overlay.
    let has_tier2 = r.get_u8()?;
    snap.tier2_world_overlay = match has_tier2 {
        0 => None,
        1 => Some(decode_tier2_overlay(&mut r)?),
        other => bail!("invalid tier2 overlay tag {other}"),
    };

    if r.remaining() != 0 {
        bail!(
            "snapshot payload has {} unexpected trailing bytes",
            r.remaining()
        );
    }
    Ok(snap)
}

#[inline]
fn put_u8(out: &mut Vec<u8>, v: u8) {
    out.push(v);
}
#[inline]
fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[inline]
fn put_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[inline]
fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[inline]
fn put_i64(out: &mut Vec<u8>, v: i64) {
    out.extend_from_slice(&v.to_le_bytes());
}
#[inline]
fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_u32(out, b.len() as u32);
    out.extend_from_slice(b);
}
#[inline]
fn put_str(out: &mut Vec<u8>, s: &str) {
    put_bytes(out, s.as_bytes());
}

struct BinReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }
    fn get_slice(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.remaining() < n {
            bail!(
                "truncated binary snapshot section (need {n} bytes, have {})",
                self.remaining()
            );
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn get_u8(&mut self) -> Result<u8> {
        Ok(self.get_slice(1)?[0])
    }
    fn get_u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.get_slice(4)?.try_into().unwrap()))
    }
    fn get_i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.get_slice(4)?.try_into().unwrap()))
    }
    fn get_u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.get_slice(8)?.try_into().unwrap()))
    }
    fn get_i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.get_slice(8)?.try_into().unwrap()))
    }
    fn get_bytes(&mut self) -> Result<Vec<u8>> {
        let len = self.get_u32()? as usize;
        Ok(self.get_slice(len)?.to_vec())
    }
    /// Read a length-prefixed vector count, rejecting it before any
    /// allocation sized by it: the count must fit the defensive cap and
    /// every item must fit at least `min_bytes_per_item` bytes in the
    /// remaining undecoded payload (a well-formed prefix cannot be
    /// shorter than that), so bogus counts fail here instead of forcing
    /// a huge `Vec`/`HashMap` preallocation.
    fn get_bounded_count(&mut self, what: &str, min_bytes_per_item: usize) -> Result<usize> {
        let count = self.get_u32()?;
        if count > MAX_SNAPSHOT_VEC_COUNT {
            bail!(
                "{what} count {count} exceeds defensive limit {MAX_SNAPSHOT_VEC_COUNT}"
            );
        }
        let count = count as usize;
        let min_bytes = count
            .checked_mul(min_bytes_per_item.max(1))
            .unwrap_or(usize::MAX);
        if min_bytes > self.remaining() {
            bail!(
                "truncated binary snapshot section ({what} count {count} needs at least {min_bytes} bytes, have {})",
                self.remaining()
            );
        }
        Ok(count)
    }
    fn get_str(&mut self) -> Result<String> {
        let len = self.get_u32()? as usize;
        let s = std::str::from_utf8(self.get_slice(len)?).context("invalid UTF-8 in snapshot")?;
        Ok(s.to_owned())
    }
}

fn encode_tier2_overlay(out: &mut Vec<u8>, overlay: &Tier2WorldOverlay) {
    put_u32(out, overlay.levels.len() as u32);
    for lvl in &overlay.levels {
        put_u8(out, lvl.level_id);
        put_str(out, &lvl.dimension);
        put_i64(out, lvl.ticks.game_time);
        put_i32(out, lvl.ticks.rand_value);
        put_i64(out, lvl.ticks.sub_tick);
        put_u64(out, lvl.ticks.game_seed);
        put_u64(out, lvl.ticks.game_index);

        put_u32(out, lvl.chunks.len() as u32);
        for c in &lvl.chunks {
            put_i32(out, c.cx);
            put_i32(out, c.cz);
            put_bytes(out, &c.nbt_bytes);
            let flags = (c.dirty as u8)
                | ((c.in_halo as u8) << 1)
                | ((c.entities_loaded as u8) << 2)
                | ((c.entity_empty as u8) << 3);
            put_u8(out, flags);
            put_u32(out, c.unviewed_ticks);
        }

        put_u32(out, lvl.entity_trees.len() as u32);
        for tree in &lvl.entity_trees {
            put_i32(out, tree.chunk_x);
            put_i32(out, tree.chunk_z);
            put_u32(out, tree.eids_preorder.len() as u32);
            for &eid in &tree.eids_preorder {
                put_i32(out, eid);
            }
            put_bytes(out, &tree.nbt_bytes);
            put_u32(out, tree.tracked_viewers.len() as u32);
            for (eid, viewers) in &tree.tracked_viewers {
                put_i32(out, *eid);
                put_u32(out, viewers.len() as u32);
                for &v in viewers {
                    put_i32(out, v);
                }
            }
        }

        put_u32(out, lvl.raw_entity_chunks.len() as u32);
        for raw in &lvl.raw_entity_chunks {
            put_i32(out, raw.cx);
            put_i32(out, raw.cz);
            put_u32(out, raw.compounds_nbt.len() as u32);
            for comp in &raw.compounds_nbt {
                put_bytes(out, comp);
            }
        }
    }
}

fn decode_tier2_overlay(r: &mut BinReader<'_>) -> Result<Tier2WorldOverlay> {
    let level_count = r.get_bounded_count("tier2 levels", 5)?;
    let mut levels = Vec::with_capacity(level_count);
    for _ in 0..level_count {
        let level_id = r.get_u8()?;
        let dimension = r.get_str()?;
        let ticks = Tier2WorldTicksState {
            game_time: r.get_i64()?,
            rand_value: r.get_i32()?,
            sub_tick: r.get_i64()?,
            game_seed: r.get_u64()?,
            game_index: r.get_u64()?,
        };

        let chunk_count = r.get_bounded_count("tier2 chunks", 17)?;
        let mut chunks = Vec::with_capacity(chunk_count);
        for _ in 0..chunk_count {
            let cx = r.get_i32()?;
            let cz = r.get_i32()?;
            let nbt_bytes = r.get_bytes()?;
            let flags = r.get_u8()?;
            let unviewed_ticks = r.get_u32()?;
            chunks.push(Tier2ChunkSnapshot {
                cx,
                cz,
                nbt_bytes,
                dirty: (flags & 1) != 0,
                in_halo: (flags & 2) != 0,
                entities_loaded: (flags & 4) != 0,
                entity_empty: (flags & 8) != 0,
                unviewed_ticks,
            });
        }

        let tree_count = r.get_bounded_count("tier2 entity trees", 20)?;
        let mut entity_trees = Vec::with_capacity(tree_count);
        for _ in 0..tree_count {
            let chunk_x = r.get_i32()?;
            let chunk_z = r.get_i32()?;
            let eid_count = r.get_bounded_count("tier2 preorder eids", 4)?;
            let mut eids_preorder = Vec::with_capacity(eid_count);
            for _ in 0..eid_count {
                eids_preorder.push(r.get_i32()?);
            }
            let nbt_bytes = r.get_bytes()?;
            let tv_count = r.get_bounded_count("tier2 tracked viewers", 8)?;
            let mut tracked_viewers = Vec::with_capacity(tv_count);
            for _ in 0..tv_count {
                let eid = r.get_i32()?;
                let v_count = r.get_bounded_count("tier2 tracked viewer eids", 4)?;
                let mut viewers = Vec::with_capacity(v_count);
                for _ in 0..v_count {
                    viewers.push(r.get_i32()?);
                }
                tracked_viewers.push((eid, viewers));
            }
            entity_trees.push(Tier2EntityTreeSnapshot {
                chunk_x,
                chunk_z,
                eids_preorder,
                nbt_bytes,
                tracked_viewers,
            });
        }

        let raw_count = r.get_bounded_count("tier2 raw entity chunks", 12)?;
        let mut raw_entity_chunks = Vec::with_capacity(raw_count);
        for _ in 0..raw_count {
            let cx = r.get_i32()?;
            let cz = r.get_i32()?;
            let c_count = r.get_bounded_count("tier2 compounds per chunk", 4)?;
            let mut compounds_nbt = Vec::with_capacity(c_count);
            for _ in 0..c_count {
                compounds_nbt.push(r.get_bytes()?);
            }
            raw_entity_chunks.push(Tier2RawEntityChunk {
                cx,
                cz,
                compounds_nbt,
            });
        }

        levels.push(Tier2LevelOverlay {
            level_id,
            dimension,
            ticks,
            chunks,
            entity_trees,
            raw_entity_chunks,
        });
    }
    Ok(Tier2WorldOverlay { levels })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> HandoffSnapshotV1 {
        HandoffSnapshotV1 {
            schema_version: HANDOFF_SCHEMA_V1,
            protocol_version: 778,
            generation: 3,
            freeze_start_unix_ms: 1_760_000_000_000,
            core: ServerCoreSnapshot {
                tick_count: 12_345,
                next_eid: 500,
                next_conn_id: 42,
                rng_seed: Some(99),
                rng_base: 0xdead_beef,
                rng_counter: 777,
                sound_seed_counter: 12,
                weather_rain: true,
                weather_thunder: false,
                tickrate: TickRateSnapshot {
                    tick_rate: 20.0,
                    frozen: false,
                    sprint_ticks_remaining: 0,
                },
            },
            players: vec![PlayerHandoffSnapshot {
                conn: ConnHandoffMeta {
                    conn_id: 7,
                    addr: "127.0.0.1:54321".parse().unwrap(),
                    compression_threshold: 256,
                    enc_cipher: Some(Cfb8HalfSnapshot {
                        key: [0x11; 16],
                        iv: [0x22; 16],
                    }),
                    dec_cipher: Some(Cfb8HalfSnapshot {
                        key: [0x33; 16],
                        iv: [0x44; 16],
                    }),
                    unread_decrypted: vec![1, 2, 3, 4],
                    pending_frames: vec![vec![0x10, 0x20]],
                    recv_play: 999,
                    sent_wire_bytes: 4096,
                },
                eid: 1,
                level_id: 0,
                profile: ProfileSnapshot {
                    uuid: Uuid::from_u128(123456).into(),
                    name: "Alice".into(),
                    properties: vec![],
                    address: "127.0.0.1:54321".parse().unwrap(),
                },
                client_info: ClientInfoSnapshot {
                    locale: "en_us".into(),
                    view_distance: 10,
                    chat_visibility: 0,
                    chat_colors: true,
                    skin_parts: 0x7f,
                    main_hand: 1,
                    text_filtering: false,
                    allows_listing: true,
                    particle_status: 0,
                },
                brand: Some("vanilla".into()),
                handshake: HandshakeSnapshot {
                    host: "localhost".into(),
                    port: 25565,
                    protocol_version: 778,
                },
                plugin_channels: vec!["minecraft:brand".into()],
                op_level: 4,
                pos: [10.5, 64.0, -20.25],
                y_rot: 90.0,
                x_rot: -15.0,
                on_ground: true,
                delta: [0.0, -0.0784, 0.0],
                expected_dist: [0.0, 0.0, 0.0],
                first_good: [10.5, 64.0, -20.25],
                last_good: [10.5, 64.0, -20.25],
                gamemode: 0,
                previous_gamemode: None,
                is_flying: false,
                may_fly: None,
                fly_speed: 0.05,
                awaiting_teleport: 0,
                awaiting_pos: None,
                awaiting_teleport_time: 0,
                client_loaded: true,
                waiting_for_respawn: false,
                dead: false,
                next_chat_index: 5,
                container_counter: 3,
                tick_count: 1000,
                block_changed_ack_pending: 4,
                game_ticks: 1000,
                destroying: Some([11, 64, -20]),
                destroy_start_tick: 995,
                delayed_destroy: None,
                last_sent_destroy_state: 3,
                destroy_direction: 1,
                shared_flag_bits: 0,
                pose: 0,
                forced_pose: None,
                living_flags: 0,
                last_sent_health: 20.0,
                last_sent_food: 20,
                last_sent_sat_zero: false,
                meta_shadow: MetaShadowSnapshot {
                    flags: 0,
                    living_flags: 0,
                    pose: 0,
                    health: 20.0,
                    absorption: 0.0,
                    air: 300,
                    sent: true,
                },
                effect_particles_shadow: Some((vec![], false)),
                chunk_sender: ChunkSenderSnapshot {
                    view: Some(TrackingViewSnapshot {
                        center_x: 0,
                        center_z: -2,
                        view_distance: 10,
                    }),
                    seen: vec![(0, -2), (1, -2)],
                    pending: vec![],
                    desired_chunks_per_tick: 9.0,
                    batch_quota: 1.0,
                    unacknowledged_batches: 0,
                    max_unacknowledged_batches: 10,
                    view_loads: true,
                },
                keepalive: KeepAliveSnapshot {
                    challenges: [Some((41, 16200)), Some((42, 1200)), None, None],
                    last_sent_age_ms: Some(1200),
                    latency: 18,
                    idle_ticks: 2,
                },
                item_cooldowns: vec![("minecraft:ender_pearl".into(), 12)],
                attack_strength_ticks: 20,
                hidden_entities: vec![],
                hidden_tab_entries: vec![],
                hidden_by_default: false,
                hidden_command_paths: vec![],
                tracked_non_player_eids: vec![101, 102],
                seen_player_eids: vec![2],
                ac_ping_seq: 19,
                ac_pending_pings: vec![(19, 12344)],
                vehicle_eid: Some(101),
                playerdata_nbt: Some(vec![0x0a, 0x00, 0x00, 0x00]),
            }],
            custom_bossbar_uuids: vec![BossBarUuidEntry {
                id: "minecraft:uhc_border".into(),
                uuid: Uuid::from_u128(9999).into(),
            }],
            ui_shadow: UiShadowSnapshot {
                objective_names: vec!["kills".into()],
                team_names: vec!["red".into()],
                bossbar_uuids: vec![Uuid::from_u128(9999).into()],
            },
            hidden_by_default: vec![],
            tier2_world_overlay: Some(Tier2WorldOverlay {
                levels: vec![Tier2LevelOverlay {
                    level_id: 0,
                    dimension: "minecraft:overworld".into(),
                    ticks: Tier2WorldTicksState {
                        game_time: 12_345,
                        rand_value: 987_654,
                        sub_tick: 42,
                        game_seed: 0x1234_5678,
                        game_index: 9,
                    },
                    chunks: vec![Tier2ChunkSnapshot {
                        cx: 0,
                        cz: -2,
                        nbt_bytes: vec![0x0a, 0x00, 0x00, 0x00],
                        dirty: true,
                        in_halo: false,
                        unviewed_ticks: 0,
                        entities_loaded: true,
                        entity_empty: false,
                    }],
                    entity_trees: vec![Tier2EntityTreeSnapshot {
                        chunk_x: 0,
                        chunk_z: -2,
                        eids_preorder: vec![101, 102],
                        nbt_bytes: vec![0x0a, 0x00, 0x00, 0x00],
                        tracked_viewers: vec![(101, vec![1]), (102, vec![1])],
                    }],
                    raw_entity_chunks: vec![Tier2RawEntityChunk {
                        cx: 1,
                        cz: -2,
                        compounds_nbt: vec![vec![0x0a, 0x00, 0x00, 0x00]],
                    }],
                }],
            }),
            plugin_states: vec![PluginHotState {
                plugin_id: "demo-plugin".into(),
                state: b"state-payload-123".to_vec(),
            }],
        }
    }

    #[test]
    fn snapshot_roundtrip_compression_and_crc_checks() {
        let snap = sample_snapshot();
        let encoded = encode_snapshot(&snap).expect("encode");
        assert!(encoded.bytes.len() < encoded.uncompressed_len as usize);
        let decoded = decode_snapshot(&encoded.bytes, encoded.crc32, 778).expect("decode");
        assert_eq!(decoded, snap);

        // Corrupted payload must fail CRC check.
        let mut corrupted = encoded.bytes.clone();
        *corrupted.last_mut().unwrap() ^= 0xff;
        assert!(decode_snapshot(&corrupted, encoded.crc32, 778).is_err());

        // Protocol mismatch must fail closed.
        assert!(decode_snapshot(&encoded.bytes, encoded.crc32, 777).is_err());
    }

    fn craft_envelope(payload: &[u8]) -> (Vec<u8>, u32) {
        let compressed = lz4_flex::block::compress(payload);
        let mut env = Vec::new();
        env.extend_from_slice(&HANDOFF_MAGIC);
        env.extend_from_slice(&HANDOFF_SCHEMA_V1.to_le_bytes());
        env.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        env.extend_from_slice(&compressed);
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(&env);
        (env, hasher.finalize())
    }

    fn payload_prefix(snap: &HandoffSnapshotV1) -> Vec<u8> {
        let json = serde_json::to_vec(snap).unwrap();
        let mut payload = Vec::new();
        put_u32(&mut payload, json.len() as u32);
        payload.extend_from_slice(&json);
        payload
    }

    #[test]
    fn plugin_allowance_enforces_count_per_item_and_aggregate() {
        let max_item = MAX_PLUGIN_STATE_BYTES as usize;
        assert_eq!(check_plugin_allowance(256, 0, 0).unwrap(), 0);
        assert!(check_plugin_allowance(257, 0, 0).is_err());
        assert_eq!(
            check_plugin_allowance(1, max_item, 0).unwrap(),
            MAX_PLUGIN_STATE_BYTES as u64
        );
        assert!(check_plugin_allowance(1, max_item + 1, 0).is_err());
        let sixteen = 16 * MAX_PLUGIN_STATE_BYTES as u64;
        assert_eq!(sixteen, MAX_PLUGIN_STATES_TOTAL_BYTES);
        assert_eq!(check_plugin_allowance(17, 0, sixteen).unwrap(), sixteen);
        assert!(check_plugin_allowance(17, 1, sixteen).is_err());
    }

    #[test]
    fn encode_rejects_excessive_plugin_states() {
        let mut too_many = sample_snapshot();
        too_many.plugin_states = (0..=MAX_PLUGIN_STATES)
            .map(|i| PluginHotState {
                plugin_id: format!("p{i}"),
                state: Vec::new(),
            })
            .collect();
        assert!(encode_snapshot(&too_many).is_err());

        let mut oversized = sample_snapshot();
        oversized.plugin_states = vec![PluginHotState {
            plugin_id: "big".into(),
            state: vec![0u8; MAX_PLUGIN_STATE_BYTES as usize + 1],
        }];
        assert!(encode_snapshot(&oversized).is_err());
    }

    #[test]
    fn encode_accepts_plugin_boundary_count_and_payload() {
        let mut snap = sample_snapshot();
        snap.plugin_states = (0..MAX_PLUGIN_STATES)
            .map(|i| PluginHotState {
                plugin_id: format!("p{i}"),
                state: Vec::new(),
            })
            .collect();
        let encoded = encode_snapshot(&snap).expect("256 empty states encode");
        let decoded = decode_snapshot(&encoded.bytes, encoded.crc32, 778).expect("decode");
        assert_eq!(decoded.plugin_states.len(), MAX_PLUGIN_STATES as usize);

        let mut snap = sample_snapshot();
        snap.plugin_states = vec![PluginHotState {
            plugin_id: "exact".into(),
            state: vec![7u8; MAX_PLUGIN_STATE_BYTES as usize],
        }];
        let encoded = encode_snapshot(&snap).expect("exact-limit payload encodes");
        let decoded = decode_snapshot(&encoded.bytes, encoded.crc32, 778).expect("decode");
        assert_eq!(
            decoded.plugin_states[0].state.len(),
            MAX_PLUGIN_STATE_BYTES as usize
        );
    }

    #[test]
    fn decode_rejects_excessive_plugin_headers_before_allocation() {
        let snap = sample_snapshot();

        // Count above the limit, with no items following at all.
        let mut payload = payload_prefix(&snap);
        put_u32(&mut payload, 0); // playerdata count
        put_u32(&mut payload, MAX_PLUGIN_STATES + 1);
        let (env, crc) = craft_envelope(&payload);
        let err = decode_snapshot(&env, crc, 778).unwrap_err();
        assert!(err.to_string().contains("plugin state count"), "{err:#}");

        // Per-item declared length above the limit, again with no body:
        // rejection must happen on the header, not on truncation.
        let mut payload = payload_prefix(&snap);
        put_u32(&mut payload, 0);
        put_u32(&mut payload, 1);
        put_str(&mut payload, "big");
        put_u32(&mut payload, MAX_PLUGIN_STATE_BYTES + 1);
        let (env, crc) = craft_envelope(&payload);
        let err = decode_snapshot(&env, crc, 778).unwrap_err();
        assert!(err.to_string().contains("plugin state payload"), "{err:#}");
    }

    #[test]
    fn decode_rejects_declared_oversized_lengths_before_decompress() {
        // Declared uncompressed length above the cap: rejected from the
        // header alone, before any decompression allocation.
        let mut env = Vec::new();
        env.extend_from_slice(&HANDOFF_MAGIC);
        env.extend_from_slice(&HANDOFF_SCHEMA_V1.to_le_bytes());
        env.extend_from_slice(&((MAX_SNAPSHOT_UNCOMPRESSED_BYTES as u32) + 1).to_le_bytes());
        env.extend_from_slice(b"not-a-valid-lz4-block");
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(&env);
        let err = decode_snapshot(&env, hasher.finalize(), 778).unwrap_err();
        assert!(err.to_string().contains("uncompressed length"), "{err:#}");

        // The compressed cap must sit above the uncompressed cap (a valid
        // envelope carrying a max-size incompressible payload fits) while
        // staying a tight defensive bound, not an unbounded claim.
        assert!(MAX_SNAPSHOT_COMPRESSED_BYTES > MAX_SNAPSHOT_UNCOMPRESSED_BYTES);
        assert!(MAX_SNAPSHOT_COMPRESSED_BYTES < MAX_SNAPSHOT_UNCOMPRESSED_BYTES * 2);
    }

    #[test]
    fn decode_rejects_huge_vector_counts_before_allocation() {
        let snap = sample_snapshot();

        // Playerdata trailer count that cannot fit the remaining bytes.
        let mut payload = payload_prefix(&snap);
        put_u32(&mut payload, 50_000_000);
        let (env, crc) = craft_envelope(&payload);
        assert!(decode_snapshot(&env, crc, 778).is_err());

        // Tier2 level count at u32::MAX.
        let mut payload = payload_prefix(&snap);
        put_u32(&mut payload, 0); // playerdata
        put_u32(&mut payload, 0); // plugins
        payload.push(1); // tier2 present
        put_u32(&mut payload, u32::MAX);
        let (env, crc) = craft_envelope(&payload);
        let err = decode_snapshot(&env, crc, 778).unwrap_err();
        assert!(err.to_string().contains("tier2 levels"), "{err:#}");
    }
}
