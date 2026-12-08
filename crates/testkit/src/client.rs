//! `FakeClient` — a protocol-776 client on loopback TCP through the real
//! `beichen-net` connection path (handshake → login → configuration →
//! play), driven synchronously by the test thread. No wall-clock sleeps: the
//! test ticks the server (`TestServer::tick`) and the client's inbound frame
//! queue is drained between ticks (`pump`).
//!
//! Design mirrors `mineflayer`: a packet inbox (`expect`/`expect_within`),
//! auto-acks for `player_position`/`keep_alive`/`chunk_batch_finished`, and a
//! small client-side view (position, health/food, entity table, player list,
//! block map, inventory mirror) so assertions read like the bot suite's.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use beichen_server::gameplay::interaction_range::{self, Reach};
use beichen_net::{ConnHandle, NetShared};
use bytes::{Bytes, BytesMut};
use crossbeam_channel::Receiver;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_protocol::codec::{encode_frame, FrameDecoder};
use mc_protocol::packets::{configuration as cfg, extra, handshake, login};
use mc_protocol::packets::{play_clientbound_ui as up, play_clientbound_world as wp};
use mc_protocol::packets::play_serverbound as sb;
use mc_protocol::{Decode, Encode, VarInt};

use crate::item_id;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use uuid::Uuid;

use crate::harness::TestServer;

/// Vanilla's default `ClientInformation.modelCustomisation`: every skin part shown (`0x7F`).
const DEFAULT_SKIN_PARTS: u8 = 0x7F;

/// Upper bound on the ticks a [`FakeClient::dig`] holds the button. It stops
/// early once the block is air, so a fast block costs only the ticks it
/// really takes; the bound is the slowest case the suite digs (diamond ore
/// with the wrong tool: speed 1, hardness 3, divisor 100 → 300 ticks). A
/// vanilla client sends START, holds, then STOP, so the test client does the
/// same instead of asking the server to accept an instant break.
pub const DIG_TICKS: u32 = 400;

// ---------------------------------------------------------------------------
// Wire trait — decode a packet by its known wire id
// ---------------------------------------------------------------------------

/// A clientbound packet the fake client can decode and address by `ID`.
pub trait Wire: for<'a> Decode<'a> + Sized + 'static {
    const ID: i32;
    fn name() -> &'static str {
        std::any::type_name::<Self>()
    }
}

macro_rules! wire {
    ($($t:ty),* $(,)?) => { $(impl Wire for $t { const ID: i32 = <$t>::ID; })* };
}

wire!(
    wp::Login, wp::Disconnect, wp::KeepAlive, wp::Ping, wp::ChunkBatchFinished,
    wp::PlayerPosition, wp::GameEvent, wp::SetDefaultSpawnPosition,
    wp::PlayerInfoUpdate, wp::PlayerInfoRemove, wp::AddEntity,
    wp::EntityPositionSync, wp::TeleportEntity, wp::MoveEntityPos, wp::MoveEntityPosRot,
    wp::MoveEntityRot, wp::RotateHead, wp::SetEntityMotion, wp::SetEntityData,
    wp::SetEquipment, wp::RemoveEntities, wp::EntityEvent, wp::TakeItemEntity,
    // `ClientboundSwingAnimationPacket` — 26.3's replacement for the removed
    // `Animate` swing bytes (`LivingEntity.swing`).
    wp::SwingAnimation,
    wp::UpdateMobEffect, wp::RemoveMobEffect, wp::SetHealth, wp::BlockUpdate, wp::Cooldown,
    wp::SectionBlocksUpdate, wp::BlockChangedAck, wp::ContainerSetContent,
    wp::ChunksBiomes,
    wp::SetCamera,
    // `/tick` state packets (`ServerTickRateManager.updateStateToClients`).
    up::TickingState, up::TickingStep,
    wp::ContainerSetSlot, wp::SetCursorItem, wp::SetPlayerInventory,
    wp::SetHeldSlot, wp::PlayerCombatKill, wp::PlayerCombatEnter, wp::PlayerCombatEnd,
    wp::Respawn, wp::OpenScreen,
    wp::ContainerSetData, wp::ContainerClose, wp::SetExperience, wp::LevelEvent,
    wp::BlockEntityData, wp::BlockEvent, wp::SetPassengers, wp::MoveVehicle, wp::SetEntityLink,
    wp::UpdateAttributes, wp::Sound, wp::SoundEntity, wp::OpenBook, wp::Animate, wp::MerchantOffers,
    // The day clock (`ClientboundSetTimePacket`) — the day-cycle rate tests.
    wp::SetTime,
    // `/particle` (`LevelParticles`) and `/stopsound` (`StopSound`) assertions.
    wp::LevelParticles, wp::StopSound,
    up::PlayerChat, up::SystemChat, up::SetActionBarText, up::DisguisedChat, up::Commands,
    up::SetTitleText, up::SetSubtitleText, up::SetTitlesAnimation, up::ClearTitles,
    // Advancements (`PlayerAdvancements.flushDirty` / `handleSeenAdvancements` replies).
    up::UpdateAdvancements, up::SelectAdvancementsTab,
    // Recipe book (`PlayerList`, `ServerRecipeBook`).
    up::UpdateRecipes, up::RecipeBookAdd, up::RecipeBookRemove, up::SetRecipeBookSettings,
    up::PlaceGhostRecipe,
    // UHC dialog surface (`ui/`): `ClientboundShowDialogPacket` /
    // `ClientboundClearDialogPacket`.
    up::ShowDialog, up::ClearDialog,
    // `/transfer` (`ClientboundTransferPacket`, `TransferCommand`).
    up::Transfer,
    // `/gamerule` values answer to a gamemaster's request (`ClientboundGameRuleValuesPacket`).
    up::GameRuleValues,
    // Resource pack push/pop (`ClientboundResourcePackPushPacket`, `ClientboundResourcePackPopPacket`).
    up::ResourcePackPush, up::ResourcePackPop,
    // Meetups tab list + health/sidebar scoreboard (`tablist.rs` assertions).
    up::TabList, up::SetObjective, up::SetDisplayObjective, up::SetScore, up::ResetScore,
    // `/team` (`ServerScoreboard.onTeam*`).
    up::SetPlayerTeam,
    // `ClientboundMapItemDataPacket` (`ServerPlayer`): the map tests replay its colour patches.
    mc_protocol::packets::map_item::MapItemData,
);
impl Wire for up::CustomPayload { const ID: i32 = mc_data::packets::play::clientbound::CUSTOM_PAYLOAD; }

// ---------------------------------------------------------------------------
// Client-side state mirrors (what mineflayer tracks in bot.entity.*)
// ---------------------------------------------------------------------------

/// A tracked entity as the client sees it.
#[derive(Debug, Clone)]
pub struct EntityState {
    pub eid: i32,
    pub uuid: Uuid,
    /// `minecraft:entity_type` registry id.
    pub entity_type: i32,
    pub pos: Vec3,
    /// Last `set_entity_data` HEALTH (index 9) the client saw for this
    /// entity, when any (`None` = no metadata yet — mirrors a fresh
    /// mineflayer `entity.metadata` before the first `entity_metadata`).
    pub health_meta: Option<f32>,
    /// Equipment by wire ordinal (`EquipmentSlot::to_ordinal`), as a viewer would render it:
    /// each `set_equipment` entry upserts its slot, so a packet with only the changed slots
    /// leaves the others as they were.
    pub equipment: Vec<(i32, mc_protocol::item::Slot)>,
    /// Entity data index 0 (`SHARED_FLAGS`) as this client holds it. An add creates a fresh
    /// entity with flags 0, and a default flag byte is never resent (`getNonDefaultValues`).
    pub shared_flags: u8,
}

/// One inbox entry: wire id + undecoded body.
struct Entry {
    id: i32,
    body: Bytes,
}

/// The wire protocol state of one connection: which packet-id space a frame's
/// leading VarInt names (`ConnectionProtocol.LOGIN` / `CONFIGURATION` / `PLAY`,
/// `ConnectionProtocol`). Ids are per state, so the same number means
/// different packets in different phases — `3` is `login_compression` in login
/// and `award_stats` in play.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Login,
    Config,
    Play,
}

/// The part of one `FakeClient` that `TestServer` may touch on a server-only tick: its inbox,
/// its outbound half and whether it is in play. `TestServer::tick` calls `answer_keepalives`
/// so that a loop of server ticks with no pump does not let a client's KeepAlive go unanswered
/// for 15 s of wall time — the server's keepalive rule (`ServerCommonPacketListenerImpl
/// .keepConnectionAlive`, `server.rs` `keepConnectionAlive`) would then disconnect a live client.
/// Only KeepAlive frames are answered there; every other frame stays queued, in order, for
/// the next `pump`.
pub(crate) struct ClientLink {
    inbox: Receiver<Bytes>,
    /// Behind a lock so `quit` can close the writer task while the link is shared.
    send_tx: std::sync::Mutex<tokio::sync::mpsc::UnboundedSender<Bytes>>,
    threshold: Arc<AtomicI32>,
    /// 26.4 deferred compression threshold from `setup_compression`: activated on
    /// inbound frames after `login_finished` and on outbound frames after `login_acknowledged`.
    pending_threshold: Arc<AtomicI32>,
    /// Frames already taken from `inbox`, in arrival order. The flag marks a KeepAlive that
    /// was answered (the pump journals it without answering a second time).
    deferred: std::sync::Mutex<std::collections::VecDeque<(Bytes, bool)>>,
    /// KeepAlive ids mean KeepAlive only in play (configuration reuses the wire ids).
    play: std::sync::atomic::AtomicBool,
    /// The client's own address: the server names this connection by it (`ConnHandle::addr`).
    local: SocketAddr,
    /// Play packets sent (counted while `play` is set). The server's reader must queue them before a tick dispatches them.
    play_sent: AtomicU64,
    /// Wire bytes the reader task has taken off the socket, counted after their frames are in `inbox`. Equal to the
    /// server's `ConnHandle::sent_wire_bytes` once every frame it queued has arrived.
    wire_in: Arc<AtomicU64>,
    /// The reader task has ended (EOF or a socket error).
    eof: Arc<AtomicBool>,
    /// The server's handle for this connection, found by address the first time the server has registered it.
    server: std::sync::Mutex<Option<Weak<ConnHandle>>>,
}

impl ClientLink {
    /// Frame + queue one packet (`id` + `Encode` body) for the writer task.
    fn send<P: Encode + ?Sized>(&self, id: i32, pkt: &P) {
        let mut body = Vec::with_capacity(64);
        pkt.encode(&mut body);
        let t = self.threshold.load(Ordering::Relaxed);
        let mut out = Vec::with_capacity(body.len() + 16);
        encode_frame(id, &body, (t >= 0).then_some(t as usize), &mut out);
        if self.play.load(Ordering::Relaxed) {
            self.play_sent.fetch_add(1, Ordering::Release);
        }
        let _ = self.send_tx.lock().expect("client send queue").send(Bytes::from(out));
    }

    /// Answer every pending KeepAlive in play; queue the other frames in arrival order.
    pub(crate) fn answer_keepalives(&self) {
        if !self.play.load(Ordering::Relaxed) {
            return;
        }
        let mut q = self.deferred.lock().expect("client deferred queue");
        while let Ok(frame) = self.inbox.try_recv() {
            let mut r = &frame[..];
            let id = VarInt::decode(&mut r).map(|v| v.0).unwrap_or(-1);
            if id == wp::KeepAlive::ID {
                if let Ok(k) = wp::KeepAlive::decode(&mut r) {
                    self.send(sb::KeepAlive::ID, &sb::KeepAlive { id: k.id });
                }
                q.push_back((frame, true));
            } else {
                q.push_back((frame, false));
            }
        }
    }

    /// The server's handle for this connection, found by address the first time the server has registered it and kept
    /// (weakly) after that.
    fn server_handle(&self, shared: &NetShared) -> Option<Arc<ConnHandle>> {
        let mut slot = self.server.lock().expect("client server handle");
        if let Some(h) = slot.as_ref().and_then(|w| w.upgrade()) {
            return Some(h);
        }
        let found = shared.conns.lock().values().find(|h| h.addr == self.local).cloned();
        *slot = found.as_ref().map(Arc::downgrade);
        found
    }

    /// Client to server: every play packet this client has sent is queued on the server's inbound channel, so the next
    /// tick dispatches it. A closed connection has nothing more to queue.
    pub(crate) fn inbound_settled(&self, shared: &NetShared) -> bool {
        let sent = self.play_sent.load(Ordering::Acquire);
        if sent == 0 || self.eof.load(Ordering::Acquire) {
            return true;
        }
        match self.server_handle(shared) {
            Some(h) => h.closed.load(Ordering::Acquire) || h.recv_play.load(Ordering::Acquire) >= sent,
            None => false,
        }
    }

    /// Server to client: every frame the server queued for this connection has been read off the socket, so it is in
    /// `inbox`. A connection the server has not registered was sent nothing.
    pub(crate) fn outbound_settled(&self, shared: &NetShared) -> bool {
        if self.eof.load(Ordering::Acquire) {
            return true;
        }
        match self.server_handle(shared) {
            Some(h) => self.wire_in.load(Ordering::Acquire) >= h.sent_wire_bytes(),
            None => true,
        }
    }
}

/// One fake client connection.
pub struct FakeClient {
    pub name: String,
    /// Server-assigned entity id (from `login` packet), -1 before play.
    pub eid: i32,
    /// Client-side position (server-authoritative values applied with
    /// relative-flag resolution).
    pub pos: Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    pub on_ground: bool,
    pub health: f32,
    pub food: i32,
    pub saturation: f32,
    /// `effects.json` ids (registry `minecraft:mob_effect`): effect →
    /// (amplifier, duration_ticks).
    pub effects: HashMap<i32, (i32, i32)>,
    /// The `UpdateMobEffect` flags per effect id — `(ambient, visible,
    /// show_icon)`, the wire values the client's effect HUD reads
    /// (`ClientboundUpdateMobEffectPacket`). Kept beside `effects` so the
    /// many tests that only read amplifier/duration keep their tuple.
    pub effect_flags: HashMap<i32, (bool, bool, bool)>,
    /// Tracked entities (players + items) — `bot.entities`.
    pub entities: HashMap<i32, EntityState>,
    /// entity eid → last `set_entity_motion` velocity (`bot.entity.velocity`).
    pub motions: HashMap<i32, Vec3>,
    /// Player-list entries: uuid → name (`bot.players`).
    pub players: HashMap<Uuid, String>,
    /// uuid → eid resolved once `add_entity` arrives.
    uuid_eid: HashMap<Uuid, i32>,
    /// Block view as updated by block_update/section_blocks_update.
    pub blocks: HashMap<BlockPos, u16>,
    /// Container-0 contents mirror (46 slots) + carried stack.
    pub inv: Vec<mc_protocol::item::Slot>,
    pub carried: mc_protocol::item::Slot,
    pub inv_state_id: i32,
    /// Local hotbar selection, predicted by set_carried_item and corrected by SetHeldSlot.
    pub selected_slot: i32,
    /// Count of `set_equipment` packets addressed at the client's OWN entity
    /// id — always 0 on vanilla (equipment goes to trackers only). The
    /// helmet-vanish regression (equip-to-self) fails loudly on this.
    pub self_equipment_packets: u32,
    /// Every `set_equipment` addressed at another entity, in arrival order: the entity id and
    /// the wire ordinals that packet carried. A diff flush carries only the changed slots.
    pub equipment_packets: Vec<(i32, Vec<i32>)>,
    /// Count of `level_chunk_with_light` packets received (chunk bodies are
    /// not decoded into blocks; the counter is the delivery signal).
    pub chunk_packets: u32,
    /// Open-menu mirror (`OpenScreen` + `ContainerSetContent/Data` for a
    /// nonzero container id — the anvil test path).
    pub open_id: i32,
    pub open_type: i32,
    /// Title of the last `OpenScreen`.
    pub open_title: mc_protocol::Text,
    /// The last `ClientboundMountScreenOpenPacket` `(container id, inventory columns, entity id)`
    /// (horse, llama and nautilus inventories), `None` until one arrives.
    pub mount_open: Option<(i32, i32, i32)>,
    pub open_items: Vec<mc_protocol::item::Slot>,
    pub open_state_id: i32,
    pub open_data: Vec<i16>,
    /// Received chat lines `(sender, message)`.
    pub chat: Vec<(String, String)>,
    /// Last `ClientboundCommandsPacket` — the client-visible command tree
    /// (roots and their children as the client sees them).
    pub commands: Option<up::Commands>,
    /// `PlayerChat.globalIndex` gaps as `(expected, got)` — the vanilla
    /// client disconnects on any (`ClientPacketListener` chat index check).
    pub chat_index_errors: Vec<(i32, i32)>,
    next_chat_index: i32,
    /// `(entity_id, event_id)` of every `EntityEvent` frame seen — the
    /// animation codes tests assert on (hurt `2`, death `3`, totem `35`).
    pub entity_events: Vec<(i32, u8)>,
    /// `(stat_type, entry_id, value)` of every `ClientboundAwardStats` frame
    /// seen — the last value per stat wins, as the vanilla client's
    /// `StatsCounter` applies them.
    pub stats: Vec<(i32, i32, i32)>,
    /// Raw disconnect reasons (play/login/config states).
    pub kicked: Option<String>,
    /// The whole component behind a config/play disconnect, for tests that must
    /// assert the translatable key and its arguments (`kicked` flattens to the
    /// key alone).
    pub kicked_text: Option<mc_protocol::Text>,
    /// Connected once `finish_configuration` was sent and `login` arrived.
    pub joined: bool,
    /// The server resource pack push this client received in configuration (answered with
    /// `connect_with_resource_pack`); `None` when no push arrived.
    pub resource_pack: Option<cfg::ResourcePackPush>,
    /// When true (default), GameEvent 13 auto-sends `PlayerLoaded` like a
    /// vanilla client (`ClientPacketListener.handleGameEvent`). Tests that
    /// need the 60-tick `hasClientLoaded` window pass `false`.
    pub auto_player_loaded: bool,

    /// Outbound `use_item` sequence — bumped per send like a vanilla
    /// client's `containerSynchronizer`; `handleUseItem` echoes it back in
    /// `BlockChangedAck`, which is the deterministic delivery barrier
    /// `use_item` waits on.
    use_item_seq: i32,
    /// Inbox, outbound half and compression threshold, shared with `TestServer`'s registry.
    link: Arc<ClientLink>,
    journal: Vec<Entry>,
    phase: Phase,
}

/// Flatten a `Text` to a readable string (literal + translatable children
/// recursively; enough for assertion messages).
fn plain(t: &mc_protocol::Text) -> String {
    use mc_protocol::text::TextContent;
    let head = match &t.content {
        TextContent::Text(s) => s.clone(),
        TextContent::Translatable { key, .. } => key.clone(),
        other => format!("{other:?}"),
    };
    head + &t.extra.iter().map(plain).collect::<String>()
}

/// `VecDeltaCodec.decode` against the known base: a zero axis keeps the base
/// exactly, a non-zero one adds to its 1/4096 quantization; a stepped delta
/// applies every step in order (`VecDeltaCodec`, `PositionPath`).
fn apply_vec_delta(pos: &mut Vec3, delta: &wp::VecDelta) {
    let apply = |pos: &mut Vec3, xa: i16, ya: i16, za: i16| {
        for (i, d) in [(0, xa), (1, ya), (2, za)] {
            if d == 0 {
                continue;
            }
            let base = match i {
                0 => pos.x,
                1 => pos.y,
                _ => pos.z,
            };
            let next = ((base * 4096.0).round() as i64 + i64::from(d)) as f64 / 4096.0;
            match i {
                0 => pos.x = next,
                1 => pos.y = next,
                _ => pos.z = next,
            }
        }
    };
    match delta {
        wp::VecDelta::Linear { xa, ya, za } => apply(pos, *xa, *ya, *za),
        wp::VecDelta::Stepped { steps, .. } => {
            for s in steps {
                apply(pos, s.xa, s.ya, s.za);
            }
        }
    }
}

/// The `HashedStack` a vanilla client would claim for `s` (`HashedStack.create`):
/// empty for no stack, otherwise item + count with no components patch.
fn hash_slot(s: &mc_protocol::item::Slot) -> mc_protocol::item::HashedStack {
    match &s.0 {
        None => mc_protocol::item::HashedStack::Empty,
        Some(st) => mc_protocol::item::HashedStack::Item(mc_protocol::item::ActualHashedStack {
            item: st.item.0 as i32,
            count: st.count,
            patch: Default::default(),
        }),
    }
}

// ---------------------------------------------------------------------------
// Standing cells — where a helper puts the bot so its interaction is legal
// ---------------------------------------------------------------------------

/// `Level.getBlockState(pos)` in the level the player is in (the harness boots
/// one level, but a dimension test's portal geometry must read its own).
fn level_block_state(srv: &TestServer, eid: i32, pos: BlockPos) -> mc_data::block::BlockState {
    let level = srv.server.player_level(eid);
    srv.server.level(level).world.block_state(pos)
}

/// `BlockStateBase.isSolid()` for the cell at `x`/`y`/`z`.
fn solid_at(srv: &TestServer, eid: i32, x: i32, y: i32, z: i32) -> bool {
    level_block_state(srv, eid, BlockPos::new(x, y, z)).physics().solid
}

/// A player (`Avatar` 0.6 × 1.8, `EntityDimensions`) fits in the column with its
/// feet at `feet` and the block below holds it up — the standing cell the
/// walking client would have arrived at.
fn standable(srv: &TestServer, eid: i32, feet: Vec3) -> bool {
    let (bx, by, bz) = (feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    !solid_at(srv, eid, bx, by, bz) && !solid_at(srv, eid, bx, by + 1, bz) && solid_at(srv, eid, bx, by - 1, bz)
}

/// Whether a player's two cells fit at `feet` at all (no ground requirement).
fn two_cells_free(srv: &TestServer, eid: i32, feet: Vec3) -> bool {
    let (bx, by, bz) = (feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    !solid_at(srv, eid, bx, by, bz) && !solid_at(srv, eid, bx, by + 1, bz)
}

/// Whether a player's two cells at `feet` are both air: no block at all, not
/// merely a non-solid one (a crop, grass, a torch). See `stand_in_first`.
fn two_cells_air(srv: &TestServer, eid: i32, feet: Vec3) -> bool {
    let (bx, by, bz) = (feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    level_block_state(srv, eid, BlockPos::new(bx, by, bz)).is_air()
        && level_block_state(srv, eid, BlockPos::new(bx, by + 1, bz)).is_air()
}

/// Every cell centre beside block `pos` a player could stand in, nearest eye
/// distance to the block first: the eight horizontal neighbours at the
/// player's own level, then the block's level and the one below it (a block at
/// head height is clicked from underneath it as often as from beside its own
/// level). `eye_offset` is `getEyePosition().y - position.y` from the server's
/// pose (`Entity.getEyePosition`, `Entity`), so a sneaking
/// client's lower eye is measured where it really is.
///
/// The cells are TWO out, not one: `Player.take`/`EntityPlayer` pickup
/// (`Player.aiStep` → `Entity.itemInteractionRange`, the box grown by 1.0)
/// grabs an item dropped at the block's centre from an adjacent cell, and the
/// tests that count `Block.popResource` drops would then read zero after the
/// 10-tick pickup delay. Two cells out (2.0 from the cell centre, 1.5 from the
/// face) stays far inside the 5.5 click envelope and outside the pickup box.
fn stand_cells_beside_block(eye_offset: f64, pos: BlockPos, from: Vec3) -> Vec<Vec3> {
    let box_ = Aabb::of_block(pos);
    let mut out = Vec::new();
    for (ox, oz) in [
        (0, 2),
        (0, -2),
        (2, 0),
        (-2, 0),
        (1, 2),
        (-1, 2),
        (1, -2),
        (-1, -2),
        (2, 1),
        (2, -1),
        (-2, 1),
        (-2, -1),
        (2, 2),
        (2, -2),
        (-2, 2),
        (-2, -2),
    ] {
        for y in [from.y, pos.y as f64 + 1.0, pos.y as f64 - 1.0] {
            out.push(Vec3::new(pos.x as f64 + ox as f64 + 0.5, y, pos.z as f64 + oz as f64 + 0.5));
        }
    }
    let eye = |v: &Vec3| Vec3::new(v.x, v.y + eye_offset, v.z);
    out.sort_by(|a, b| {
        let d = |v: &Vec3| box_.distance_to_sqr(eye(v));
        d(a).partial_cmp(&d(b)).unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// The cell next to entity box `bb` a player can stand in, nearest eye
/// distance to the box first: `1.6` of clearance outside each horizontal face
/// at the entity's own feet level, then at the player's current level. The gap
/// is a step back on purpose: shearing/brushing a mob drops its item at the
/// mob, and an adjacent player picks it up (`Player`'s 1.0 pickup inflation),
/// which the drop-counting tests would read as "nothing dropped".
fn stand_cells_beside_entity(eye_offset: f64, bb: Aabb, from: Vec3) -> Vec<Vec3> {
    let cx = (bb.min_x + bb.max_x) / 2.0;
    let cz = (bb.min_z + bb.max_z) / 2.0;
    let gap = 1.6;
    let sides = [
        (bb.min_x - gap, cz),
        (bb.max_x + gap, cz),
        (cx, bb.min_z - gap),
        (cx, bb.max_z + gap),
    ];
    let mut out = Vec::new();
    for (x, z) in sides {
        for y in [bb.min_y.floor(), from.y] {
            out.push(Vec3::new(x, y, z));
        }
    }
    let eye = |v: &Vec3| Vec3::new(v.x, v.y + eye_offset, v.z);
    out.sort_by(|a, b| {
        let d = |v: &Vec3| bb.distance_to_sqr(eye(v));
        d(a).partial_cmp(&d(b)).unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

impl FakeClient {
    /// Full connect: TCP → handshake → login → configuration → play; the
    /// caller's server ticks drive the state machine forward.
    pub fn connect(srv: &mut TestServer, name: &str) -> Self {
        Self::connect_with(srv, name, true)
    }

    /// `auto_player_loaded`: send `PlayerLoaded` on GameEvent 13 (vanilla
    /// client). `false` leaves the 60-tick `clientLoadedTimeoutTimer` running.
    pub fn connect_with(srv: &mut TestServer, name: &str, auto_player_loaded: bool) -> Self {
        Self::connect_opts(srv, name, auto_player_loaded, None, Some(DEFAULT_SKIN_PARTS), &[])
    }

    /// Connect with a `minecraft:brand` sent during configuration (the net
    /// runtime stores it for `NetEvent::Join.brand` — `ClientAdService`
    /// sniffing).
    pub fn connect_with_brand(srv: &mut TestServer, name: &str, brand: &str) -> Self {
        Self::connect_opts(srv, name, true, Some(brand), Some(DEFAULT_SKIN_PARTS), &[])
    }

    /// Connect sending `skin_parts` as the configuration `ClientInformation.modelCustomisation`:
    /// one bit per `PlayerModelPart` (cape 0x01 … hat 0x40), `0x7F` = every part shown.
    pub fn connect_with_skin_parts(srv: &mut TestServer, name: &str, skin_parts: u8) -> Self {
        Self::connect_opts(srv, name, true, None, Some(skin_parts), &[])
    }

    /// Connect **without** ever sending `ClientInformation`: the configuration phase
    /// completes with only the brand and `select_known_packs`. This is the order a
    /// Velocity front produces when its stored client-settings snapshot is still empty
    /// at backend login (the client's own configuration packet is swallowed by the
    /// proxy), and it pins `ClientInfo::default`'s proxy-safe fallback.
    pub fn connect_no_client_information(srv: &mut TestServer, name: &str) -> Self {
        Self::connect_opts(srv, name, true, None, None, &[])
    }

    /// Connect answering the server resource pack push (`ServerResourcePackConfigurationTask`)
    /// with `replies`, the `ServerboundResourcePackPacket` actions sent in order (`ACCEPTED`,
    /// `DOWNLOADED`, `SUCCESSFULLY_LOADED`, `DECLINED`, …). When the server kicks the client
    /// (a required pack declined), the returned client has `kicked` set and never joins.
    pub fn connect_with_resource_pack(srv: &mut TestServer, name: &str, replies: &[i32]) -> Self {
        Self::connect_opts(srv, name, true, None, Some(DEFAULT_SKIN_PARTS), replies)
    }

    /// Open the socket and send the handshake and hello, stopping before the
    /// login wait (`connect_opts` continues from here).
    fn open(srv: &mut TestServer, name: &str, auto_player_loaded: bool) -> Self {
        Self::open_with_protocol(srv, name, auto_player_loaded, mc_data::PROTOCOL_VERSION)
    }

    /// `open`, but declaring `protocol_version` in the handshake. A version
    /// other than ours must be refused at login
    /// (`ServerHandshakePacketListenerImpl.beginLogin`,
    /// `ServerHandshakePacketListenerImpl`).
    fn open_with_protocol(
        srv: &mut TestServer,
        name: &str,
        auto_player_loaded: bool,
        protocol_version: i32,
    ) -> Self {
        let rt = srv.rt();
        let socket = rt
            .block_on(TcpStream::connect(srv.addr()))
            .expect("connect to test server");
        let _ = socket.set_nodelay(true);
        let local = socket.local_addr().expect("client address");
        let (mut rd, mut wr) = socket.into_split();

        let (send_tx, mut send_rx) = tokio::sync::mpsc::unbounded_channel::<Bytes>();
        rt.spawn(async move {
            while let Some(f) = send_rx.recv().await {
                if wr.write_all(&f).await.is_err() {
                    break;
                }
            }
        });

        let threshold = Arc::new(AtomicI32::new(-1));
        let pending_threshold = Arc::new(AtomicI32::new(-1));
        let (inbox_tx, inbox_rx) = crossbeam_channel::unbounded::<Bytes>();
        let wire_in = Arc::new(AtomicU64::new(0));
        let eof = Arc::new(AtomicBool::new(false));
        {
            let pending_threshold = pending_threshold.clone();
            let wire = wire_in.clone();
            let eof_flag = eof.clone();
            rt.spawn(async move {
                let mut dec = FrameDecoder::new();
                let mut buf = BytesMut::with_capacity(8192);
                // The frame stream's protocol state, advanced exactly where
                // vanilla switches its codec pipeline: the server sends
                // `login_finished` and then starts configuring, and
                // `finish_configuration` ends that and starts play
                // (`ServerLoginPacketListenerImpl.finishLoginAndWaitForClient`,
                // `ServerConfigurationPacketListenerImpl.finishCurrentTask`).
                // Compression is installed by the LOGIN-state
                // `ClientboundLoginCompressionPacket` alone
                // (`ServerLoginPacketListenerImpl` →
                // `Connection.setupCompression`, `Connection`), so a
                // play-state frame must never be read as one: play reuses wire
                // id 3 for `award_stats`, whose first VarInt is a stat type.
                let mut phase = Phase::Login;
                'read: loop {
                    let n = match rd.read_buf(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    // Decode one frame at a time so a `login_compression`
                    // packet flips `dec.threshold` before its (compressed)
                    // successor is read from the same TCP segment.
                    loop {
                        let f = match dec.decode_one(&mut buf) {
                            Ok(Some(f)) => f,
                            Ok(None) => break,
                            Err(_) => break 'read,
                        };
                        let mut r = &f[..];
                        let id = VarInt::decode(&mut r).map(|v| v.0).unwrap_or(-1);
                        if phase == Phase::Login {
                            if id == login::SetupCompression::ID {
                                if let Ok(VarInt(t)) = VarInt::decode(&mut r) {
                                    // 26.4: compression is deferred until after `login_finished`
                                    // (inbound) and `login_acknowledged` (outbound).
                                    pending_threshold.store(t, Ordering::Relaxed);
                                }
                            } else if id == login::LoginFinished::ID {
                                let t = pending_threshold.load(Ordering::Relaxed);
                                if t >= 0 {
                                    dec.set_threshold(t as usize);
                                }
                                phase = Phase::Config;
                            }
                        } else if phase == Phase::Config && id == cfg::FinishConfiguration::ID {
                            phase = Phase::Play;
                        }
                        let _ = inbox_tx.send(f.freeze());
                    }
                    wire.fetch_add(n as u64, Ordering::Release);
                }
                eof_flag.store(true, Ordering::Release);
            });
        }

        let link = Arc::new(ClientLink {
            inbox: inbox_rx,
            send_tx: std::sync::Mutex::new(send_tx),
            threshold,
            pending_threshold,
            deferred: std::sync::Mutex::new(std::collections::VecDeque::new()),
            play: std::sync::atomic::AtomicBool::new(false),
            local,
            play_sent: AtomicU64::new(0),
            wire_in,
            eof,
            server: std::sync::Mutex::new(None),
        });
        let c = FakeClient {
            name: name.to_string(),
            eid: -1,
            pos: Vec3::default(),
            y_rot: 0.0,
            x_rot: 0.0,
            on_ground: true,
            health: 20.0,
            food: 20,
            saturation: 5.0,
            effects: HashMap::new(),
            effect_flags: HashMap::new(),
            entities: HashMap::new(),
            motions: HashMap::new(),
            players: HashMap::new(),
            uuid_eid: HashMap::new(),
            blocks: HashMap::new(),
            inv: Vec::new(),
            carried: mc_protocol::item::Slot::default(),
            inv_state_id: 0,
            selected_slot: 0,
            self_equipment_packets: 0,
            equipment_packets: Vec::new(),
            chunk_packets: 0,
            open_id: 0,
            open_type: -1,
            open_title: mc_protocol::Text::default(),
            mount_open: None,
            open_items: Vec::new(),
            open_state_id: 0,
            open_data: Vec::new(),
            chat: Vec::new(),
            entity_events: Vec::new(),
            stats: Vec::new(),
            commands: None,
            chat_index_errors: Vec::new(),
            next_chat_index: 0,
            kicked: None,
            kicked_text: None,
            resource_pack: None,
            joined: false,
            auto_player_loaded,
            use_item_seq: 0,
            link,
            journal: Vec::new(),
            phase: Phase::Login,
        };
        srv.register_client_link(&c.link);

        // handshake → login intent
        c.send(
            handshake::Intention::ID,
            &handshake::Intention {
                protocol_version,
                host_name: "127.0.0.1".into(),
                port: srv.port(),
                intention: handshake::Intention::INTENT_LOGIN,
            },
        );
        c.send(
            login::HelloRequest::ID,
            &login::HelloRequest {
                name: name.to_string(),
                profile_id: beichen_net::offline_uuid(name),
            },
        );

        c
    }

    fn connect_opts(
        srv: &mut TestServer,
        name: &str,
        auto_player_loaded: bool,
        brand: Option<&str>,
        client_information: Option<u8>,
        pack_replies: &[i32],
    ) -> Self {
        let mut c = Self::open(srv, name, auto_player_loaded);
        // Login phase — login_finished completes it.
        c.until(srv, "login_finished", crate::IO_WAIT_TICKS, |c| {
            c.journal
                .iter()
                .any(|e| e.id == login::LoginFinished::ID)
        });
        c.send(login::LoginAcknowledged::ID, &login::LoginAcknowledged);
        c.set_phase(Phase::Config);
        // Journal ids are state-scoped (login 0x3 = compression, config
        // 0x3 = finish_configuration, play 0x3 = award_stats): drop login
        // frames so phase-scoped waits can't match stale entries.
        c.journal.clear();


        // Configuration phase: answer client_information + select_known_packs
        // once the server's select_known_packs arrives (registries follow).
        // `client_information = None` models a client whose settings never reach the
        // backend — the Velocity proxy race `ClientInfo::default` documents.
        if let Some(skin_parts) = client_information {
            c.send(
            cfg::ServerboundClientInformation::ID,
            &cfg::ServerboundClientInformation {
                information: cfg::ClientInformation {
                    language: "en_us".into(),
                    view_distance: 8,
                    chat_visibility: 0,
                    chat_colors: true,
                    model_customisation: skin_parts,
                    main_hand: 1,
                    text_filtering_enabled: false,
                    allows_listing: true,
                    particle_status: 0,
                },
            },
            );
        }
        // `minecraft:brand` plugin message — `ServerboundCustomPayloadPacket`
        // in configuration; the net runtime keeps it for `NetEvent::Join`.
        if let Some(brand) = brand {
            let mut data = Vec::new();
            mc_protocol::write_utf8(&mut data, brand, 32767);
            c.send(
                cfg::ServerboundCustomPayload::ID,
                &cfg::ServerboundCustomPayload {
                    payload: cfg::CustomPayload {
                        channel: "minecraft:brand".parse().expect("brand channel"),
                        data,
                    },
                },
            );
        }
        c.until(srv, "select_known_packs", crate::IO_WAIT_TICKS, |c| {
            c.journal
                .iter()
                .any(|e| e.id == cfg::SelectKnownPacks::ID)
        });
        // Echo the offered packs back (negotiated → the server sends id-only
        // registry references, no inline data).
        if let Some(e) = c
            .journal
            .iter()
            .find(|e| e.id == cfg::SelectKnownPacks::ID)
        {
            let packs = cfg::SelectKnownPacks::decode(&mut &e.body[..])
                .expect("decode select_known_packs")
                .known_packs;
            c.send(
                cfg::ServerboundSelectKnownPacks::ID,
                &cfg::ServerboundSelectKnownPacks { known_packs: packs },
            );
        }
        // Resource pack: `ServerResourcePackConfigurationTask` pushes the server pack
        // once the registries are synced; answer it with `pack_replies`, in order.
        if !pack_replies.is_empty() {
            c.until(srv, "resource_pack_push", crate::IO_WAIT_TICKS, |c| {
                c.journal
                    .iter()
                    .any(|e| e.id == cfg::ResourcePackPush::ID)
            });
            let push = c
                .journal
                .iter()
                .find(|e| e.id == cfg::ResourcePackPush::ID)
                .map(|e| {
                    cfg::ResourcePackPush::decode(&mut &e.body[..])
                        .expect("decode resource_pack_push")
                });
            if let Some(push) = push {
                c.resource_pack = Some(push.clone());
                for &action in pack_replies {
                    c.send(
                        cfg::ServerboundResourcePack::ID,
                        &cfg::ServerboundResourcePack { id: push.id, action },
                    );
                }
            }
        }
        // finish_configuration → server places the player; `login` marks play.
        // (Registry data is the heaviest frame of the handshake.) The handshake
        // waits share one generous tick budget: under parallel load a tick's
        // socket ferry and chunk io take far more wall time than idle, and the
        // wall-clock `HANG_GUARD` is what bounds a genuinely stuck join.
        c.until(srv, "finish_configuration", crate::IO_WAIT_TICKS, |c| {
            c.journal
                .iter()
                .any(|e| e.id == cfg::FinishConfiguration::ID)
        });
        // A kicked client (a required pack declined) never finishes configuration.
        if c.kicked.is_some() {
            return c;
        }
        c.send(
            cfg::ServerboundFinishConfiguration::ID,
            &cfg::ServerboundFinishConfiguration,
        );
        c.set_phase(Phase::Play);
        // Same cross-state id-collision guard as the login boundary.
        c.journal.clear();


        // Wait for the play-state login packet (self entity id) — the
        // `NetEvent::Join` needs a tick to land.
        let login_pkt: wp::Login = c.expect(srv, crate::IO_WAIT_TICKS);
        c.eid = login_pkt.player_id;
        c.joined = true;
        // The server drops move packets until `player_loaded` lands
        // (GameEvent 13 → our auto-ack arrives after `login`); gate
        // `connect` on the flag so first move/attack packets take effect.
        // With `auto_player_loaded: false` only wait for the player record
        // so the 60-tick `hasClientLoaded` window stays open.
        let nm = name.to_string();
        if auto_player_loaded {
            c.until_server(srv, "player_loaded", crate::IO_WAIT_TICKS, move |s| {
                s.players.players
                    .values()
                    .find(|p| p.identity.name == nm)
                    .map(|p| p.client_loaded)
                    .unwrap_or(false)
            });
        } else {
            c.until_server(srv, "player_present", crate::IO_WAIT_TICKS, move |s| {
                s.players.players.values().any(|p| p.identity.name == nm)
            });
        }
        c.pump(srv);
        c
    }

    /// Attempt a login declaring `protocol_version` and return the disconnect
    /// reason. Panics if the server accepts the login instead — vanilla refuses
    /// any protocol that is not its own
    /// (`ServerHandshakePacketListenerImpl.beginLogin`).
    pub fn connect_refused_protocol(srv: &mut TestServer, name: &str, protocol_version: i32) -> String {
        let mut c = Self::open_with_protocol(srv, name, true, protocol_version);
        for _ in 0..3000 {
            if let Some(reason) = c.kicked.clone() {
                return reason;
            }
            c.step(srv, true);
        }
        panic!("{name}: login with protocol {protocol_version} was not refused");
    }

    /// Attempt a login the server refuses (ban, whitelist, IP ban) and return the
    /// disconnect reason. Panics if the login completes instead.
    pub fn connect_refused(srv: &mut TestServer, name: &str) -> String {
        let mut c = Self::open(srv, name, true);
        for _ in 0..3000 {
            if let Some(reason) = c.kicked.clone() {
                return reason;
            }
            c.step(srv, true);
        }
        panic!("{name}: login neither finished nor was refused");
    }

    /// Attempt a join the server refuses after the configuration phase (`join_player` refuses a player whose saved data cannot
    /// be read) and return the disconnect reason. Panics if the join completes instead.
    pub fn connect_refused_at_join(srv: &mut TestServer, name: &str) -> String {
        let mut c = Self::connect_without_finish(srv, name);
        c.until(srv, "finish_configuration", crate::IO_WAIT_TICKS, |c| {
            c.journal.iter().any(|e| e.id == cfg::FinishConfiguration::ID)
        });
        c.send(cfg::ServerboundFinishConfiguration::ID, &cfg::ServerboundFinishConfiguration);
        c.set_phase(Phase::Play);
        c.journal.clear();
        for _ in 0..3000 {
            if let Some(reason) = c.kicked.clone() {
                return reason;
            }
            c.step(srv, true);
        }
        panic!("{name}: join neither finished nor was refused");
    }

    /// Complete login and the configuration packet exchange up to (but *not*
    /// including) `finish_configuration`, leaving the connection parked in the
    /// configuration state the way a client that is still waiting on its
    /// render/first-chunk work is. Used to observe the configuration phase's
    /// keepalives (`ServerConfigurationPacketListenerImpl.tick`).
    ///
    /// The journal is left without the frames up to `update_tags`, so `seen_ids()` afterwards is
    /// the frames that arrived behind it and while the caller ticked — `cfg::ClientboundKeepAlive`
    /// is not one of the `Wire` types this client decodes into typed packets.
    pub fn connect_without_finish(srv: &mut TestServer, name: &str) -> Self {
        let mut c = Self::open(srv, name, true);
        c.until(srv, "login_finished", crate::IO_WAIT_TICKS, |c| {
            c.journal.iter().any(|e| e.id == login::LoginFinished::ID)
        });
        c.send(login::LoginAcknowledged::ID, &login::LoginAcknowledged);
        c.set_phase(Phase::Config);
        c.journal.clear();
        c.send(
            cfg::ServerboundClientInformation::ID,
            &cfg::ServerboundClientInformation {
                information: cfg::ClientInformation {
                    language: "en_us".into(),
                    view_distance: 8,
                    chat_visibility: 0,
                    chat_colors: true,
                    model_customisation: DEFAULT_SKIN_PARTS,
                    main_hand: 1,
                    text_filtering_enabled: false,
                    allows_listing: true,
                    particle_status: 0,
                },
            },
        );
        c.until(srv, "select_known_packs", crate::IO_WAIT_TICKS, |c| {
            c.journal.iter().any(|e| e.id == cfg::SelectKnownPacks::ID)
        });
        if let Some(e) = c.journal.iter().find(|e| e.id == cfg::SelectKnownPacks::ID) {
            let packs = cfg::SelectKnownPacks::decode(&mut &e.body[..])
                .expect("decode select_known_packs")
                .known_packs;
            c.send(
                cfg::ServerboundSelectKnownPacks::ID,
                &cfg::ServerboundSelectKnownPacks { known_packs: packs },
            );
        }
        // Registries + tags land; then the server parks on the spawn gate and
        // `finish_configuration` is withheld (`:the caller's window`).
        c.until(srv, "update_tags", crate::IO_WAIT_TICKS, |c| {
            c.journal.iter().any(|e| e.id == cfg::UpdateTags::ID)
        });
        // Drop the frames up to `update_tags` and keep what arrived behind it in the same batch:
        // a join whose spawn chunks are already loaded gets `finish_configuration` right after the
        // tags, and clearing the whole journal lost it (gate uhc1111a: `immediate_respawn`'s
        // second join waited 30000 ticks for a frame that had already come).
        if let Some(tags) = c.journal.iter().position(|e| e.id == cfg::UpdateTags::ID) {
            c.journal.drain(..=tags);
        }
        c
    }

    // ------------------------------------------------------------------
    // Plumbing
    // ------------------------------------------------------------------

    /// Change the protocol phase; the shared link learns whether KeepAlive ids mean play.
    fn set_phase(&mut self, phase: Phase) {
        if matches!(phase, Phase::Config) {
            let t = self.link.pending_threshold.load(Ordering::Relaxed);
            if t >= 0 {
                self.link.threshold.store(t, Ordering::Relaxed);
            }
        }
        self.link.play.store(matches!(phase, Phase::Play), Ordering::Relaxed);
        self.phase = phase;
    }

    /// Frame + queue one packet (`id` + `Encode` body) for the writer task.
    pub fn send<P: Encode + ?Sized>(&self, id: i32, pkt: &P) {
        self.link.send(id, pkt);
    }

    /// Quit like a real client: drop the writer half of the socket so the
    /// server sees EOF and runs its disconnect path (`ServerLevel
    /// .onTrackingEnd`, player-data save). Pump the server a few ticks after.
    pub fn quit(&mut self, srv: &mut TestServer) {
        // Closing the channel ends the writer task, which drops `wr` (and
        // with it the TCP write half). The reader then sees EOF.
        let (send_tx, _) = tokio::sync::mpsc::unbounded_channel::<Bytes>();
        let old = {
            let mut tx = self.link.send_tx.lock().expect("client send queue");
            std::mem::replace(&mut *tx, send_tx)
        };
        drop(old);
        for _ in 0..4 {
            srv.tick();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Drain inbound frames into the journal + apply the client-side view.
    /// Call between ticks (or via [`expect`]/[`until`] which pump for you).
    /// Frames a server-only tick already answered (KeepAlive) are journaled without a second
    /// answer; the rest keep their arrival order.
    pub fn pump(&mut self, srv: &mut TestServer) {
        loop {
            let next = self.link.deferred.lock().expect("client deferred queue").pop_front();
            let (frame, answered) = match next {
                Some(item) => item,
                None => match self.link.inbox.try_recv() {
                    Ok(frame) => (frame, false),
                    Err(_) => break,
                },
            };
            let mut r = &frame[..];
            let id = VarInt::decode(&mut r).map(|v| v.0).unwrap_or(-1);
            let body = frame.slice(frame.len() - r.len()..);
            if !answered {
                self.handle(id, &body, srv);
            }
            self.journal.push(Entry { id, body });
        }
    }

    /// One pump cycle + optional server tick — the unit every wait loop uses.
    fn step(&mut self, srv: &mut TestServer, do_tick: bool) {
        if do_tick {
            // The vanilla client ends each play tick with `ServerboundClientTickEndPacket`, which clears the server's
            // one-position-packet-per-tick guard (`ServerGamePacketListenerImpl.receivedPositionThisTick`,
            // `handleClientTickEnd`). The id is a play-state id, so only in play.
            if matches!(self.phase, Phase::Play) {
                self.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
            }
            srv.tick();
            // Every wait is a wall-clock wait for cross-thread work (rt socket
            // ferry, chunk-io): yield_now demonstrably starves peer threads on
            // this scheduler, so each tick-step costs 1 ms real time.
            std::thread::sleep(Duration::from_millis(1));
        }
        // Pump AFTER the tick: frames queued by this tick's writes land in
        // the same step instead of one tick later.
        self.pump(srv);
    }

    /// Raw ids of every frame seen so far (diagnostics for tests that assert
    /// on a packet the journal never decoded).
    pub fn seen_ids(&self) -> Vec<i32> {
        self.journal.iter().map(|e| e.id).collect()
    }

    /// Every journal entry of the current window (`wire id`, payload without
    /// the id) — the packet stream the server's frames produced, in order.
    pub fn packets(&self) -> Vec<(i32, Bytes)> {
        self.journal.iter().map(|e| (e.id, e.body.clone())).collect()
    }

    /// Forget the journal entries seen so far (isolate a scripted window).
    pub fn clear_journal(&mut self) {
        self.journal.clear();
    }

    /// Journal ids of the frames seen so far (timeout diagnostics).
    fn journal_ids(&self) -> String {
        self.journal
            .iter()
            .map(|e| format!("{id:#x}", id = e.id))
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Pump/tick until `f` on `self` holds — bounded by `max_ticks` game
    /// ticks. The [`crate::HANG_GUARD`] wall-clock guard is a fail-safe for
    /// a genuinely stuck step (chunk io + socket hops need real time, and
    /// under a parallel build a step costs 10-50x its idle time), never the
    /// bound that stops a healthy wait.
    pub fn until(
        &mut self,
        srv: &mut TestServer,
        label: &str,
        max_ticks: u32,
        f: impl Fn(&FakeClient) -> bool,
    ) {
        let deadline = Instant::now() + crate::HANG_GUARD;
        for spent in 0..=max_ticks {
            if f(self) {
                return;
            }
            // A kicked client stops waiting — the caller asserts `kicked`
            // (join-time kicks, e.g. the PL-Hide operator allow-list).
            if self.kicked.is_some() {
                return;
            }
            if spent == max_ticks {
                break;
            }
            self.step(srv, true);
            assert!(
                Instant::now() <= deadline,
                "{}: until({label}) hit the {}s hang guard — journal ids: {}",
                self.name,
                crate::HANG_GUARD.as_secs(),
                self.journal_ids(),
            );
        }
        panic!(
            "{}: until({label}) timed out after {max_ticks} ticks — kicked={:?} journal ids: {}",
            self.name,
            self.kicked,
            self.journal_ids(),
        );
    }

    /// Pump/tick until `f` on the SERVER holds — same bounds as [`Self::until`].
    pub fn until_server(
        &mut self,
        srv: &mut TestServer,
        label: &str,
        max_ticks: u32,
        f: impl Fn(&beichen_server::Server) -> bool,
    ) {
        let deadline = Instant::now() + crate::HANG_GUARD;
        for spent in 0..=max_ticks {
            if f(&srv.server) {
                return;
            }
            // Same as `until`: a kicked client stops waiting.
            if self.kicked.is_some() {
                return;
            }
            if spent == max_ticks {
                break;
            }
            self.step(srv, true);
            assert!(
                Instant::now() <= deadline,
                "{}: until_server({label}) hit the {}s hang guard",
                self.name,
                crate::HANG_GUARD.as_secs(),
            );
        }
        panic!(
            "{}: until_server({label}) timed out after {max_ticks} ticks",
            self.name
        );
    }

    /// [`Self::until_server`] with a caller-supplied on-failure diagnostic, so
    /// a red run explains itself instead of only reporting the tick budget.
    ///
    /// `diagnose` runs exactly once, only on the timeout path, and its output is
    /// appended to the panic message. It gets the whole `TestServer` so a test
    /// can reuse the harness helpers (`mob_census`) in its dump, and its cost
    /// never lands in the loop.
    pub fn until_server_diag(
        &mut self,
        srv: &mut TestServer,
        label: &str,
        max_ticks: u32,
        f: impl Fn(&beichen_server::Server) -> bool,
        diagnose: impl Fn(&TestServer) -> String,
    ) {
        let deadline = Instant::now() + crate::HANG_GUARD;
        for spent in 0..=max_ticks {
            if f(&srv.server) {
                return;
            }
            if self.kicked.is_some() {
                return;
            }
            if spent == max_ticks {
                break;
            }
            self.step(srv, true);
            assert!(
                Instant::now() <= deadline,
                "{}: until_server_diag({label}) hit the {}s hang guard",
                self.name,
                crate::HANG_GUARD.as_secs(),
            );
        }
        panic!(
            "{}: until_server_diag({label}) timed out after {max_ticks} ticks\n{}",
            self.name,
            diagnose(&*srv)
        );
    }

    /// Tick the server `n` times, pumping between ticks.
    pub fn sync(&mut self, srv: &mut TestServer, ticks: u32) {
        for _ in 0..ticks {
            self.step(srv, true);
        }
    }

    /// [`Self::sync`] followed by the delivery [`Self::barrier`]: on return the server has applied every packet this
    /// client sent before the call, and the journal holds every packet the server sent up to the last tick.
    ///
    /// Opt-in. The barrier ticks the server until its pongs arrive, so the tick total across this call depends on
    /// socket timing. Use it where the assertion is about delivery (an interaction, a negative "nothing happened"
    /// check), and not where a test counts ticks (cook times, cooldowns, despawn timers, RNG positions).
    pub fn sync_settled(&mut self, srv: &mut TestServer, ticks: u32) {
        self.sync(srv, ticks);
        self.barrier(srv);
    }

    /// Delivery barrier for client→server packets the server applies at
    /// dispatch (interacts, held-slot changes, clicks). Two ping rounds: the
    /// server answers a `ServerboundPingRequest` inside the dispatch that reads
    /// it, and the inbound queue is FIFO per connection, so the first pong
    /// proves this client's earlier packets were dispatched, in tick T. The
    /// second ping is dispatched in a later tick, so its pong follows every
    /// packet the server sent during T, including the tick-phase container and
    /// entity-tracker updates a dispatch causes. Wait on the client view for a
    /// condition only when it can depend on later ticks.
    pub fn barrier(&mut self, srv: &mut TestServer) {
        self.ping_round(srv);
        self.ping_round(srv);
    }

    /// One ping/pong round trip (see [`Self::barrier`]).
    fn ping_round(&mut self, srv: &mut TestServer) {
        static NEXT: AtomicI64 = AtomicI64::new(1);
        let time = NEXT.fetch_add(1, Ordering::Relaxed);
        self.send(sb::PingRequest::ID, &time);
        let want = time.to_be_bytes();
        self.until(srv, "ping barrier", 400, move |c| {
            c.journal
                .iter()
                .rev()
                .any(|e| e.id == extra::PongResponse::ID && e.body[..] == want[..])
        });
    }

    /// Wait for the next `P` (journal order) — ticking the server while
    /// waiting. Consumes the entry. Bounded by `within_ticks` game ticks;
    /// [`crate::HANG_GUARD`] only catches a stuck step.
    pub fn expect<P: Wire>(&mut self, srv: &mut TestServer, within_ticks: u32) -> P {
        let deadline = Instant::now() + crate::HANG_GUARD;
        let mut spent = 0u32;
        loop {
            if let Some(i) = self.journal.iter().position(|e| e.id == P::ID) {
                let e = self.journal[i].body.clone();
                self.journal.drain(..=i);
                return P::decode(&mut &e[..]).unwrap_or_else(|err| {
                    panic!("{}: decode {}: {err}", self.name, P::name())
                });
            }
            if let Some(reason) = self.kicked.clone() {
                panic!("{}: kicked while waiting for {}: {reason}", self.name, P::name());
            }
            if spent >= within_ticks {
                panic!(
                    "{}: expected {} within {} ticks — journal ids: {}",
                    self.name,
                    P::name(),
                    within_ticks,
                    self.journal_ids(),
                );
            }
            self.step(srv, true);
            spent += 1;
            assert!(
                Instant::now() <= deadline,
                "{}: expect {} hit the {}s hang guard",
                self.name,
                P::name(),
                crate::HANG_GUARD.as_secs(),
            );
        }
    }

    /// Latest journal entry of type `P` (non-destructive read).
    pub fn last<P: Wire>(&self) -> Option<P> {
        self.journal
            .iter()
            .rev()
            .find(|e| e.id == P::ID)
            .and_then(|e| P::decode(&mut &e.body[..]).ok())
    }

    /// All journal entries of type `P` so far (non-destructive).
    pub fn all<P: Wire>(&self) -> Vec<P> {
        self.journal
            .iter()
            .filter(|e| e.id == P::ID)
            .filter_map(|e| P::decode(&mut &e.body[..]).ok())
            .collect()
    }

    /// Replay one entity's wire lifetime with the vanilla metadata layout,
    /// not the final server-side type. `SynchedEntityData.assignValues`
    /// (`SynchedEntityData`)
    /// rejects a serializer belonging to a different entity class.
    /// Returns the number of decoded metadata packets; never swallows errors.
    pub fn assert_entity_metadata_layout(&self, eid: i32) -> usize {
        let mut entity_type = None;
        let mut packets = 0;
        for entry in &self.journal {
            if entry.id == wp::AddEntity::ID {
                let p = wp::AddEntity::decode(&mut &entry.body[..]).expect("decode AddEntity");
                if p.id == eid {
                    assert!(entity_type.is_none(), "AddEntity without first removing {eid}");
                    entity_type = Some(p.entity_type);
                }
            } else if entry.id == wp::RemoveEntities::ID {
                let p = wp::RemoveEntities::decode(&mut &entry.body[..]).expect("decode RemoveEntities");
                if p.entity_ids.contains(&eid) {
                    entity_type = None;
                }
            } else if entry.id == wp::SetEntityData::ID {
                let p = wp::SetEntityData::decode(&mut &entry.body[..]).expect("decode SetEntityData");
                if p.id != eid {
                    continue;
                }
                let type_id = entity_type.expect("metadata before AddEntity");
                assert!((0..mc_data::entity::EntityType::count() as i32).contains(&type_id));
                let name = mc_data::entity::EntityType(type_id as u16).name();
                let layout = mc_data::entity_data::layout(name).expect("vanilla metadata layout");
                for item in p.items {
                    let expected = layout.iter().find(|&&(index, _)| index == item.index);
                    assert_eq!(
                        expected.map(|&(_, serializer)| serializer),
                        Some(item.value.serializer_id()),
                        "{name} ({eid}) metadata index {}: {:?}", item.index, item.value,
                    );
                }
                packets += 1;
            }
        }
        packets
    }

    /// True once any `P` has been received.
    pub fn saw<P: Wire>(&self) -> bool {
        self.journal.iter().any(|e| e.id == P::ID)
    }

    // ------------------------------------------------------------------
    // Frame dispatch — client-side view + auto-acks
    // ------------------------------------------------------------------

    fn handle(&mut self, id: i32, body: &Bytes, _srv: &mut TestServer) {
        let r = &mut &body[..];
        match self.phase {
            Phase::Login => {
                if id == login::LoginDisconnect::ID {
                    if let Ok(d) = login::LoginDisconnect::decode(r) {
                        self.kicked = Some(d.reason_json);
                    }
                }
            }
            Phase::Config => {
                if id == cfg::Disconnect::ID {
                    if let Ok(d) = cfg::Disconnect::decode(r) {
                        self.kicked = Some(plain(&d.reason));
                        self.kicked_text = Some(d.reason);
                    }
                } else if id == cfg::ClientboundKeepAlive::ID {
                    if let Ok(k) = cfg::ClientboundKeepAlive::decode(r) {
                        self.send(
                            cfg::ServerboundKeepAlive::ID,
                            &cfg::ServerboundKeepAlive { id: k.id },
                        );
                    }
                }
            }
            Phase::Play => self.handle_play(id, body),
        }
    }

    fn handle_play(&mut self, id: i32, body: &Bytes) {
        let r = &mut &body[..];
        macro_rules! dec {
            ($t:ty) => {
                <$t>::decode(r)
            };
        }
        if id == wp::PlayerPosition::ID {
            if let Ok(p) = dec!(wp::PlayerPosition) {
                // Resolve relatives (`Relative.unpack`) onto current state.
                let m = p.relatives.0;
                let c = &p.change;
                let rel = |bit: i32, new: f64, cur: f64| if m & bit != 0 { cur + new } else { new };
                self.pos = Vec3 {
                    x: rel(wp::Relatives::X, c.pos.x, self.pos.x),
                    y: rel(wp::Relatives::Y, c.pos.y, self.pos.y),
                    z: rel(wp::Relatives::Z, c.pos.z, self.pos.z),
                };
                self.y_rot = if m & wp::Relatives::Y_ROT != 0 { self.y_rot + c.y_rot } else { c.y_rot };
                self.x_rot = if m & wp::Relatives::X_ROT != 0 { self.x_rot + c.x_rot } else { c.x_rot };
                self.send(
                    sb::AcceptTeleportation::ID,
                    &sb::AcceptTeleportation {
                        id: p.teleport_id,
                        x: self.pos.x,
                        y: self.pos.y,
                        z: self.pos.z,
                        y_rot: self.y_rot,
                        x_rot: self.x_rot,
                    },
                );
            }
        } else if id == wp::KeepAlive::ID {
            if let Ok(k) = dec!(wp::KeepAlive) {
                self.send(sb::KeepAlive::ID, &sb::KeepAlive { id: k.id });
            }
        } else if id == wp::Ping::ID {
            if let Ok(p) = dec!(wp::Ping) {
                self.send(sb::Pong::ID, &sb::Pong { id: p.id });
            }
        } else if id == wp::ChunkBatchFinished::ID {
            self.send(
                sb::ChunkBatchReceived::ID,
                &sb::ChunkBatchReceived { desired_chunks_per_tick: 80.0 },
            );
        } else if id == wp::LevelChunkWithLight::ID {
            // Chunk packets are not decoded into blocks (the client mirrors
            // block *updates*); count them so tests can assert delivery.
            self.chunk_packets += 1;
        } else if id == wp::GameEvent::ID {
            if let Ok(g) = dec!(wp::GameEvent) {
                // 13 = "wait for level chunks" → `playerLoaded` once the
                // client considers itself loaded (vanilla
                // `ClientPacketListener.handleGameEvent`).
                if g.event == 13 && self.auto_player_loaded {
                    self.send(sb::PlayerLoaded::ID, &sb::PlayerLoaded);
                }
            }
        } else if id == wp::SetHealth::ID {
            if let Ok(h) = dec!(wp::SetHealth) {
                self.health = h.health;
                self.food = h.food;
                self.saturation = h.saturation;
            }
        } else if id == wp::AddEntity::ID {
            if let Ok(a) = dec!(wp::AddEntity) {
                self.uuid_eid.insert(a.uuid, a.id);
                self.entities.insert(
                    a.id,
                    EntityState {
                        eid: a.id,
                        uuid: a.uuid,
                        entity_type: a.entity_type,
                        pos: Vec3 { x: a.x, y: a.y, z: a.z },
                        health_meta: None,
                        shared_flags: 0,
                        equipment: Vec::new(),
                    },
                );
            }
        } else if id == wp::EntityPositionSync::ID {
            if let Ok(p) = dec!(wp::EntityPositionSync) {
                // 26.3 sends a `PositionPath`; the client ends up at its end
                // position (`ClientboundEntityPositionSyncPacket.handle` →
                // `PositionPath.endPosition`).
                if let Some(e) = self.entities.get_mut(&p.id) {
                    e.pos = p.position.end_position();
                }
            }
        } else if id == wp::MoveEntityPos::ID {
            if let Ok(p) = dec!(wp::MoveEntityPos) {
                if let Some(e) = self.entities.get_mut(&p.entity_id) {
                    apply_vec_delta(&mut e.pos, &p.delta);
                }
            }
        } else if id == wp::MoveEntityPosRot::ID {
            if let Ok(p) = dec!(wp::MoveEntityPosRot) {
                if let Some(e) = self.entities.get_mut(&p.entity_id) {
                    apply_vec_delta(&mut e.pos, &p.delta);
                }
            }
        } else if id == wp::SetEntityMotion::ID {
            if let Ok(p) = dec!(wp::SetEntityMotion) {
                self.motions.insert(p.id, p.movement);
            }
        } else if id == wp::SetEntityData::ID {
            // Viewer-side HEALTH (metadata index 9) mirror — what the
            // renderer uses for the hurt/death (red) overlay. Vanilla
            // `ClientboundSetEntityDataPacket` carries the full pack on
            // pairing + diffs afterwards.
            if let Ok(p) = dec!(wp::SetEntityData) {
                if let Some(e) = self.entities.get_mut(&p.id) {
                    for it in &p.items {
                        if it.index == 9
                            && let mc_protocol::metadata::EntityDataValue::Float(h) = it.value
                        {
                            e.health_meta = Some(h);
                        }
                        if it.index == 0
                            && let mc_protocol::metadata::EntityDataValue::Byte(b) = it.value
                        {
                            e.shared_flags = b as u8;
                        }
                    }
                }
            }
        } else if id == wp::SetEquipment::ID {
            // Viewer-side equipment mirror. A packet addressed at SELF must
            // never arrive (vanilla `handleEquipmentChanges` only sends to
            // `sendToTrackingPlayers`, LivingEntity); record
            // the violation so the helmet-vanish regression fails loudly.
            if let Ok(p) = dec!(wp::SetEquipment) {
                if p.entity == self.eid {
                    self.self_equipment_packets += 1;
                } else {
                    let ords = p.slots.iter().map(|s| s.slot.to_ordinal()).collect();
                    self.equipment_packets.push((p.entity, ords));
                    if let Some(e) = self.entities.get_mut(&p.entity) {
                        // Per-slot upsert, as the vanilla client applies `ClientboundSetEquipmentPacket`
                        // (one `setItemSlot` per entry): a packet carries only the changed slots.
                        for s in &p.slots {
                            let ord = s.slot.to_ordinal();
                            match e.equipment.iter_mut().find(|(o, _)| *o == ord) {
                                Some(entry) => entry.1 = s.stack.clone(),
                                None => e.equipment.push((ord, s.stack.clone())),
                            }
                        }
                    }
                }
            }
        } else if id == wp::RemoveEntities::ID {
            if let Ok(p) = dec!(wp::RemoveEntities) {
                for eid in p.entity_ids {
                    self.entities.remove(&eid);
                }
            }
        } else if id == wp::PlayerInfoUpdate::ID {
            if let Ok(p) = dec!(wp::PlayerInfoUpdate) {
                for e in p.entries {
                    if let Some(prof) = e.profile {
                        self.players.insert(e.profile_id, prof.name);
                    }
                }
            }
        } else if id == wp::PlayerInfoRemove::ID {
            if let Ok(p) = dec!(wp::PlayerInfoRemove) {
                for u in p.profile_ids {
                    self.players.remove(&u);
                }
            }
        } else if id == up::PlayerChat::ID {
            if let Ok(chat) = dec!(up::PlayerChat) {
                if chat.global_index != self.next_chat_index {
                    self.chat_index_errors.push((self.next_chat_index, chat.global_index));
                }
                self.next_chat_index = chat.global_index.wrapping_add(1);
                let name = self
                    .players
                    .get(&chat.sender)
                    .cloned()
                    .unwrap_or_else(|| chat.sender.to_string());
                let text = chat
                    .unsigned_content
                    .as_ref()
                    .map(plain)
                    .unwrap_or_else(|| chat.body.content.clone());
                self.chat.push((name, text));
            }
        } else if id == up::SystemChat::ID {
            if let Ok(chat) = dec!(up::SystemChat) {
                self.chat.push(("*server*".into(), plain(&chat.content)));
            }
        } else if id == up::Commands::ID {
            if let Ok(tree) = dec!(up::Commands) {
                self.commands = Some(tree);
            }
        } else if id == wp::UpdateMobEffect::ID {
            if let Ok(e) = dec!(wp::UpdateMobEffect) {
                if e.entity_id == self.eid {
                    self.effects.insert(e.effect, (e.amplifier, e.duration_ticks));
                    self.effect_flags
                        .insert(e.effect, (e.ambient, e.visible, e.show_icon));
                }
            }
        } else if id == wp::RemoveMobEffect::ID {
            if let Ok(e) = dec!(wp::RemoveMobEffect) {
                if e.entity_id == self.eid {
                    self.effects.remove(&e.effect);
                    self.effect_flags.remove(&e.effect);
                }
            }
        } else if id == wp::BlockUpdate::ID {
            if let Ok(b) = dec!(wp::BlockUpdate) {
                self.blocks.insert(b.pos, b.state.0);
            }
        } else if id == wp::SectionBlocksUpdate::ID {
            if let Ok(s) = dec!(wp::SectionBlocksUpdate) {
                for ch in s.changes {
                    let pos = BlockPos::new(
                        (s.section_x << 4) | ((ch.packed_pos >> 8) & 15) as i32,
                        (s.section_y << 4) | (ch.packed_pos & 15) as i32,
                        (s.section_z << 4) | ((ch.packed_pos >> 4) & 15) as i32,
                    );
                    self.blocks.insert(pos, ch.state.0);
                }
            }
        } else if id == wp::ContainerSetContent::ID {
            if let Ok(c) = dec!(wp::ContainerSetContent) {
                if c.container_id == 0 {
                    self.inv = c.items;
                    self.carried = c.carried;
                    self.inv_state_id = c.state_id;
                } else {
                    self.open_id = c.container_id;
                    self.open_items = c.items;
                    self.carried = c.carried;
                    self.open_state_id = c.state_id;
                    for slot in 0..self.open_items.len() {
                        self.alias_open_slot(slot);
                    }
                }
            }
        } else if id == wp::ContainerSetSlot::ID {
            if let Ok(c) = dec!(wp::ContainerSetSlot) {
                if c.container_id == 0 && (c.slot as usize) < self.inv.len() {
                    self.inv[c.slot as usize] = c.stack;
                    self.inv_state_id = c.state_id;
                } else if c.container_id == self.open_id && (c.slot as usize) < self.open_items.len() {
                    self.open_items[c.slot as usize] = c.stack;
                    self.open_state_id = c.state_id;
                    self.alias_open_slot(c.slot as usize);
                }
            }
        } else if id == wp::SetPlayerInventory::ID {
            if let Ok(c) = dec!(wp::SetPlayerInventory) {
                // `Inventory` indexes its main list hotbar-first, unlike the
                // container-0 wire layout (36..44 hotbar, 9..35 main).
                let flat = match c.slot {
                    0..=8 => Some(36 + c.slot as usize),
                    9..=35 => Some(c.slot as usize),
                    36..=39 => Some(44 - c.slot as usize),
                    40 => Some(45),
                    _ => None,
                };
                if let Some(flat) = flat {
                    self.inv[flat] = c.contents;
                }
            }
        } else if id == wp::OpenScreen::ID {
            if let Ok(o) = dec!(wp::OpenScreen) {
                self.open_id = o.container_id;
                self.open_type = o.menu_type;
                self.open_title = o.title;
                self.open_items = Vec::new();
                self.open_state_id = 0;
                self.open_data = Vec::new();
            }
        } else if id == wp::MountScreenOpen::ID {
            if let Ok(m) = dec!(wp::MountScreenOpen) {
                self.open_id = m.container_id;
                self.mount_open = Some((m.container_id, m.inventory_columns, m.entity_id));
                self.open_items = Vec::new();
                self.open_state_id = 0;
                self.open_data = Vec::new();
            }
        } else if id == wp::ContainerSetData::ID {
            if let Ok(d) = dec!(wp::ContainerSetData) {
                if d.container_id == self.open_id && d.container_id != 0 {
                    let i = d.id as usize;
                    if self.open_data.len() <= i {
                        self.open_data.resize(i + 1, 0);
                    }
                    self.open_data[i] = d.value;
                }
            }
        } else if id == wp::ContainerClose::ID {
            if let Ok(cc) = dec!(wp::ContainerClose) {
                if cc.container_id == self.open_id {
                    self.open_id = 0;
                    self.open_items.clear();
                    self.open_data.clear();
                }
            }
        } else if id == wp::SetCursorItem::ID {
            if let Ok(c) = dec!(wp::SetCursorItem) {
                self.carried = c.contents;
            }
        } else if id == wp::SetHeldSlot::ID {
            if let Ok(c) = dec!(wp::SetHeldSlot) {
                self.selected_slot = c.slot;
            }
        } else if id == wp::Disconnect::ID {
            if let Ok(d) = dec!(wp::Disconnect) {
                self.kicked = Some(plain(&d.reason));
                self.kicked_text = Some(d.reason);
            }
        } else if id == up::AwardStats::ID {
            if let Ok(a) = dec!(up::AwardStats) {
                for (stat, value) in a.stats.iter() {
                    self.stats.push((stat.stat_type, stat.value, *value));
                }
            }
        } else if id == wp::EntityEvent::ID {
            if let Ok(e) = dec!(wp::EntityEvent) {
                self.entity_events.push((e.entity_id, e.event_id));
            }
        } else if id == wp::DamageEvent::ID {
            // Decode-less: the journal records the raw id
            // (`count_id(&srv, wp::DamageEvent::ID)`), which is all the mob
            // tests need (the packet only drives the client's red flash).
        } else if id == wp::HurtAnimation::ID {
            // See above — journal-only tracking.
        }
    }

    // ------------------------------------------------------------------
    // Queries (bot-API equivalents)
    // ------------------------------------------------------------------

    /// `bot.entities`-style lookup: does the tracked-entity table contain the
    /// player `name`?
    pub fn sees(&self, name: &str) -> Option<&EntityState> {
        let uuid = self
            .players
            .iter()
            .find(|(_, n)| n.as_str() == name)
            .map(|(u, _)| *u)?;
        let eid = self.uuid_eid.get(&uuid)?;
        self.entities.get(eid)
    }

    /// Block name as the client knows it (`bot.blockAt` on updated blocks).
    pub fn block_at(&self, pos: BlockPos) -> Option<&'static str> {
        self.blocks
            .get(&pos)
            .and_then(|id| mc_data::block::BlockState::from_id(*id))
            .map(|s| s.block().name())
    }

    /// Count of `item` in the mirrored inventory (container 0).
    pub fn inv_count(&self, item: &str) -> i32 {
        let want = item_id(item);
        self.inv
            .iter()
            .filter_map(|s| s.0.as_ref())
            .filter(|s| s.item.name() == want)
            .map(|s| s.count)
            .sum()
    }

    /// Flat slot index of `item` in the mirrored inventory.
    pub fn inv_slot(&self, item: &str) -> Option<usize> {
        let want = item_id(item);
        self.inv
            .iter()
            .position(|s| s.0.as_ref().is_some_and(|i| i.item.name() == want))
    }

    /// Container-0 flat that open-window slot `slot` stands for, when it is
    /// one of the player's own slots. Every vanilla menu with player slots
    /// appends `addStandardInventorySlots` (`AbstractContainerMenu`:
    /// `Inventory` 9..35 then hotbar 0..8, i.e. container-0 flats 9..44 in
    /// order) after its own slots, except `CrafterMenu`, whose result slot
    /// follows them (`CrafterMenu`).
    pub fn open_slot_flat(&self, slot: usize) -> Option<usize> {
        let len = self.open_items.len();
        if len < 36 {
            return None;
        }
        let crafter = mc_data::registry::protocol_id("minecraft:menu", "minecraft:crafter_3x3");
        let start = if crafter == Some(self.open_type) { 9 } else { len - 36 };
        (start..start + 36).contains(&slot).then(|| 9 + slot - start)
    }

    /// A vanilla client's window slots for the player's inventory ARE its
    /// `Inventory` (`Slot.set` writes `container.setItem`), so a window update
    /// is also an update of the inventory menu it shares them with: mirror it
    /// into `inv`. The inventory menu's state id is untouched, as on a real
    /// client.
    fn alias_open_slot(&mut self, slot: usize) {
        let Some(flat) = self.open_slot_flat(slot) else { return };
        if let (Some(src), Some(dst)) = (self.open_items.get(slot), self.inv.get_mut(flat)) {
            *dst = src.clone();
        }
    }

    /// Carried (cursor) stack item name, e.g. `Some("minecraft:gold_ingot")`.
    pub fn carried_name(&self) -> Option<&str> {
        self.carried.0.as_ref().map(|s| s.item.name())
    }
    /// Item name at an open-menu wire slot, e.g. `Some("minecraft:diamond_sword")`.
    pub fn open_slot_name(&self, slot: usize) -> Option<&str> {
        self.open_items
            .get(slot)
            .and_then(|s| s.0.as_ref())
            .map(|s| s.item.name())
    }

    /// `ItemStack` clone at an open-menu wire slot (enchant/damage patch
    /// assertions — `Slot.0` is the optional stack).
    pub fn open_stack(&self, slot: usize) -> mc_protocol::item::Slot {
        self.open_items.get(slot).cloned().unwrap_or_default()
    }

    /// First data slot of the open menu (anvil: repair cost in levels).
    pub fn open_cost(&self) -> i32 {
        self.open_data.first().copied().unwrap_or(0) as i32
    }

    // ------------------------------------------------------------------
    // Reach — vanilla's interaction envelope
    // ------------------------------------------------------------------

    /// `/tp` this client to `stand` and take the teleport's effect immediately,
    /// the way [`TestServer::tp`] does: no ticks, rotation untouched, and the
    /// client's `on_ground` mirror left as it was (`Entity.teleportTo` does not
    /// change it, so an airborne bot stays airborne — `mining_time` measures
    /// the away-from-ground penalty).
    fn stand_at(&mut self, srv: &mut TestServer, stand: Vec3) {
        srv.tp(&self.name, stand.x, stand.y, stand.z);
        self.pos = stand;
    }

    /// Move this client to the first cell of `cells` (nearest first) it can
    /// stand in, then require `ok` of its new vanilla reach state — the
    /// assertion catches a harness bug here instead of leaving a silent
    /// server-side refusal in the test's lap.
    fn stand_in_first(
        &mut self,
        srv: &mut TestServer,
        eid: i32,
        mut cells: Vec<Vec3>,
        ok: impl Fn(&Reach) -> bool,
        what: &str,
    ) {
        // Open air first: a cell that holds a plant or another scenario block
        // (a crop row spaced two apart puts every second column on one) is
        // inside that block's drop pickup, so the bot would take the next
        // break's drops. Standable and two-free stay as fallbacks.
        let stand = cells
            .iter()
            .position(|c| two_cells_air(srv, eid, *c) && standable(srv, eid, *c))
            .or_else(|| cells.iter().position(|c| standable(srv, eid, *c)))
            .or_else(|| cells.iter().position(|c| two_cells_free(srv, eid, *c)))
            .unwrap_or(0);
        let stand = cells.remove(stand);
        self.stand_at(srv, stand);
        if let Some(after) = interaction_range::reach(&srv.server, eid) {
            assert!(
                ok(&after),
                "harness: {} at {stand:?} cannot {what} (eye {:?}, block range {}, entity range {})",
                self.name,
                after.eye,
                after.block,
                after.entity
            );
        }
    }

    /// Bring this client within vanilla's block interaction reach of `pos`
    /// unless it already is, the way a real player has to be before a click
    /// lands. The gates it satisfies are the ones `gameplay::interaction_range`
    /// documents: `ServerGamePacketListenerImpl.handleUseItemOn`'s
    /// `isWithinBlockInteractionRange(pos, 1.0)` (with the
    /// `1.0000001` hit-location bound), `ServerPlayerGameMode
    /// .handleBlockBreakAction` for every dig action,
    /// `handlePickItemFromBlock` and the menu's `stillValid`
    /// (`AbstractContainerMenu`, the 4.0 buffer).
    ///
    /// The move is one `/tp` + its confirmation to the nearest cell the player
    /// can stand in beside the block (see [`stand_cells_beside_block`]), which
    /// costs no ticks and fires no move-driven trigger. Rotation is left alone
    /// — facing-dependent placement (`ChestBlock.getStateForPlacement`,
    /// `ChestBlock`) and the sneak pose keep their meaning. A test
    /// that asserts a distance refusal calls the `*_from_here` variant instead.
    fn ensure_block_reach(&mut self, srv: &mut TestServer, pos: BlockPos) {
        let Some(eid) = srv.server.find_player(&self.name) else { return };
        let Some(reach) = interaction_range::reach(&srv.server, eid) else { return };
        let buffer = interaction_range::BLOCK_INTERACTION_DISTANCE_VERIFICATION_BUFFER;
        if reach.within_block(pos, buffer) {
            return;
        }
        // `TestServer::tp` applies the move before the client pumps its position
        // packet. Read feet from the same server state as `reach.eye`, not `self.pos`.
        let from = srv.server.players.players[&eid].pos;
        let cells = stand_cells_beside_block(reach.eye.y - from.y, pos, from);
        let what = format!("click block {pos:?}");
        self.stand_in_first(srv, eid, cells, |r| r.within_block(pos, buffer), &what);
    }

    /// [`Self::ensure_block_reach`] for an entity: `handleInteract`'s
    /// `isWithinEntityInteractionRange(entity, 3.0)`,
    /// `handleSpectatorAction` and `handlePickItemFromEntity`
    /// plus `handleAttack`'s `AttackRange.isInRange`
    /// (`AttackRange`, `entity_interaction_range` + 0.3 + 3.0) —
    /// the entity envelope (3.0) is the tighter of the two, so satisfying it
    /// satisfies the attack gate as well.
    fn ensure_entity_reach(&mut self, srv: &mut TestServer, target: i32) {
        let Some(eid) = srv.server.find_player(&self.name) else { return };
        let Some(reach) = interaction_range::reach(&srv.server, eid) else { return };
        let Some(bb) = interaction_range::entity_box(&srv.server, target) else { return };
        let buffer = interaction_range::ENTITY_INTERACTION_DISTANCE_VERIFICATION_BUFFER;
        if reach.within_entity(bb, buffer) {
            return;
        }
        let from = srv.server.players.players[&eid].pos;
        let cells = stand_cells_beside_entity(reach.eye.y - from.y, bb, from);
        let what = format!("reach entity {target}");
        self.stand_in_first(srv, eid, cells, |r| r.within_entity(bb, buffer), &what);
    }

    // ------------------------------------------------------------------
    // Actions (packet-level; callers tick via `sync`)
    // ------------------------------------------------------------------

    /// `move` packets only change `on_ground`/pos claims — the server runs
    /// its own collision sim (`move_player` claims are validated).
    pub fn move_to(&mut self, srv: &mut TestServer, x: f64, y: f64, z: f64, on_ground: bool) {
        self.send(
            sb::MovePlayerPos::ID,
            &sb::MovePlayerPos { x, y, z, on_ground, horizontal_collision: false },
        );
        self.pos = Vec3 { x, y, z };
        self.on_ground = on_ground;
        self.sync(srv, 1);
    }

    /// Same but with rotation (`MovePlayerPosRot`).
    pub fn move_look_to(
        &mut self,
        srv: &mut TestServer,
        x: f64,
        y: f64,
        z: f64,
        y_rot: f32,
        x_rot: f32,
        on_ground: bool,
    ) {
        self.send(
            sb::MovePlayerPosRot::ID,
            &sb::MovePlayerPosRot {
                x,
                y,
                z,
                y_rot,
                x_rot,
                on_ground,
                horizontal_collision: false,
            },
        );
        self.pos = Vec3 { x, y, z };
        self.on_ground = on_ground;
        // `UseItem` carries the client rotation, so later `use_item` calls
        // must see this look (as `look_at` records it).
        self.y_rot = y_rot;
        self.x_rot = x_rot;
        self.sync(srv, 1);
    }

    /// `bot.lookAt(target)` — face the eye position at `p` (MovePlayerRot).
    pub fn look_at(&mut self, srv: &mut TestServer, target: Vec3) {
        let dx = target.x - self.pos.x;
        let dy = target.y - (self.pos.y + 1.62);
        let dz = target.z - self.pos.z;
        let yaw = (-dx.atan2(dz)).to_degrees() as f32;
        let pitch = (-(dy / (dx * dx + dz * dz).sqrt()).atan()).to_degrees() as f32;
        self.send(
            sb::MovePlayerRot::ID,
            &sb::MovePlayerRot { y_rot: yaw, x_rot: pitch, on_ground: self.on_ground, horizontal_collision: false },
        );
        self.y_rot = yaw;
        self.x_rot = pitch;
        self.sync(srv, 1);
    }

    /// Ground-status only (`move_player_status_only`).
    pub fn set_on_ground(&mut self, srv: &mut TestServer, on_ground: bool) {
        self.send(
            sb::MovePlayerStatusOnly::ID,
            &sb::MovePlayerStatusOnly { on_ground, horizontal_collision: false },
        );
        self.on_ground = on_ground;
        self.sync(srv, 1);
    }

    /// Dig a block the way a vanilla client does: `start_destroy_block`, then
    /// enough ticks for the server's destroy progress to finish
    /// (`ServerPlayerGameMode.tick` keeps the crack going and breaks it at
    /// 1.0), then `stop_destroy_block`. Both actions carry sequence numbers
    /// like a vanilla client, and this waits for the STOP's
    /// `BlockChangedAck`: the server flushes that ack after the tick's block
    /// updates, so on return the break (or the refusal's corrective block
    /// update) is already applied here.
    ///
    /// `start_` and `stop_` are separate so a test can hold the button down
    /// for a measured number of ticks (`dig_ticks`).
    pub fn dig(&mut self, srv: &mut TestServer, pos: BlockPos, face: u8) {
        self.dig_ticks(srv, pos, face, DIG_TICKS);
    }

    /// `dig` with an explicit hold duration in ticks. The hold ends early once
    /// the block is gone: its type changed, not "it is air", because a
    /// waterlogged block breaks into its water (`Level.removeBlock` writes
    /// `fluidState.createLegacyBlock()`). Waiting for air there held the button
    /// for all `ticks` while the source water carried the drop into the bot's
    /// pickup box (base_coral_fan_block failed ~1 run in 2, gate wa1116j). The
    /// type, not the state: an attack may change a block's state without
    /// breaking it (`RedStoneOreBlock.attack` lights the ore).
    pub fn dig_ticks(&mut self, srv: &mut TestServer, pos: BlockPos, face: u8, ticks: u32) {
        let level = srv.server.player_level(srv.eid(&self.name));
        let dug = srv.server.level(level).world.block_state(pos).block();
        self.start_dig(srv, pos, face);
        for _ in 0..ticks {
            let level = srv.server.player_level(srv.eid(&self.name));
            let now = srv.server.level(level).world.block_state(pos);
            if now.is_air() || now.block() != dug {
                break;
            }
            self.step(srv, true);
        }
        self.stop_dig(srv, pos, face);
    }

    /// `ServerboundPlayerActionPacket.START_DESTROY_BLOCK`, without waiting
    /// for its ack — a timing-sensitive caller counts the ticks itself and
    /// calls `pump` (an `await_ack` would burn a few of them). The raw packet
    /// primitive: it does NOT move the bot into reach, so a caller using it
    /// from outside `block_interaction_range` gets the server's refusal.
    pub fn send_start_dig(&mut self, pos: BlockPos, face: u8) {
        self.use_item_seq += 1;
        let start = self.use_item_seq;
        self.send(
            sb::PlayerAction::ID,
            &sb::PlayerAction { action: 0, pos, direction: face, sequence: start },
        );
    }

    /// `ServerboundPlayerActionPacket.START_DESTROY_BLOCK` (+ its ack).
    /// `ServerPlayerGameMode.handleBlockBreakAction` refuses a start outside
    /// `isWithinBlockInteractionRange(pos, 1.0)`, so this stands
    /// next to `pos` first; [`Self::start_dig_from_here`] is the raw send.
    pub fn start_dig(&mut self, srv: &mut TestServer, pos: BlockPos, face: u8) {
        self.ensure_block_reach(srv, pos);
        self.start_dig_from_here(srv, pos, face);
    }

    /// [`start_dig`](Self::start_dig) without moving the bot (a test that
    /// asserts the out-of-reach refusal).
    pub fn start_dig_from_here(&mut self, srv: &mut TestServer, pos: BlockPos, face: u8) {
        self.use_item_seq += 1;
        let start = self.use_item_seq;
        self.send(
            sb::PlayerAction::ID,
            &sb::PlayerAction { action: 0, pos, direction: face, sequence: start },
        );
        self.await_ack(srv, start);
    }

    /// `ServerboundPlayerActionPacket.STOP_DESTROY_BLOCK` (ordinal 3 in 26.3,
    /// `ServerboundPlayerActionPacket`) (+ its ack). Same gate as
    /// [`start_dig`](Self::start_dig) — the reach check runs before the action
    /// is looked at — so this stands next to `pos` first.
    pub fn stop_dig(&mut self, srv: &mut TestServer, pos: BlockPos, face: u8) {
        self.ensure_block_reach(srv, pos);
        self.stop_dig_from_here(srv, pos, face);
    }

    /// [`stop_dig`](Self::stop_dig) without moving the bot.
    pub fn stop_dig_from_here(&mut self, srv: &mut TestServer, pos: BlockPos, face: u8) {
        self.use_item_seq += 1;
        let stop = self.use_item_seq;
        self.send(
            sb::PlayerAction::ID,
            &sb::PlayerAction { action: 3, pos, direction: face, sequence: stop },
        );
        self.await_ack(srv, stop);
    }

    /// `ServerboundPlayerActionPacket.ABORT_DESTROY_BLOCK` (ordinal 2 in 26.3, `blocks.rs` `action`) (+ its ack), sent
    /// without moving the bot.
    pub fn abort_dig_from_here(&mut self, srv: &mut TestServer, pos: BlockPos, face: u8) {
        self.use_item_seq += 1;
        let abort = self.use_item_seq;
        self.send(
            sb::PlayerAction::ID,
            &sb::PlayerAction { action: 2, pos, direction: face, sequence: abort },
        );
        self.await_ack(srv, abort);
    }

    /// Place/use the held item on `pos`'s `face` (`use_item_on`) — the
    /// `useItemOn` path (blocks, hanging entities, spawn eggs). A bucket PASSes
    /// here (vanilla `Item.useOn`); its fill/empty comes from the `use_item` the
    /// client sends next (see `tests/buckets.rs`).
    ///
    /// A vanilla client can only click a block inside its interaction range
    /// (`handleUseItemOn`), so this stands next to `pos` first
    /// ([`Self::ensure_block_reach`]). A test that asserts the distance
    /// refusal sends with [`Self::place_from_here`] instead.
    pub fn place(&mut self, srv: &mut TestServer, pos: BlockPos, face: u8) {
        self.place_at(srv, pos, face, Vec3 { x: 0.5, y: 0.0, z: 0.5 });
    }

    /// [`place`](Self::place) with an explicit click position on the face: the
    /// block-relative `cursor` (0..1 per axis) goes into the `BlockHitResult`, so a
    /// slot-grid block (a chiseled bookshelf) reads the slot it was clicked on.
    pub fn place_at(&mut self, srv: &mut TestServer, pos: BlockPos, face: u8, cursor: Vec3) {
        self.place_hand_at(srv, pos, face, cursor, 0);
    }

    /// [`place_at`](Self::place_at) with an explicit interacting hand (0 main,
    /// 1 off): `ServerboundUseItemOnPacket` names the hand exactly like the
    /// `use_item` packet (`ServerGamePacketListenerImpl.handleUseItemOn`,
    /// ), so an off-hand click must reach the server as `hand: 1`.
    /// Walks into reach first, like [`place_at`](Self::place_at).
    pub fn place_hand_at(
        &mut self,
        srv: &mut TestServer,
        pos: BlockPos,
        face: u8,
        cursor: Vec3,
        hand: i32,
    ) {
        self.ensure_block_reach(srv, pos);
        self.place_hand_at_from_here(srv, pos, face, cursor, hand);
    }

    /// [`place`](Self::place) without moving the bot: the packet goes out from
    /// wherever the client stands, so a click outside the interaction range is
    /// refused by the server exactly as vanilla refuses it (`handleUseItemOn`,
    /// `ServerGamePacketListenerImpl`).
    pub fn place_from_here(&mut self, srv: &mut TestServer, pos: BlockPos, face: u8) {
        self.place_at_from_here(srv, pos, face, Vec3 { x: 0.5, y: 0.0, z: 0.5 });
    }

    /// [`place_at`](Self::place_at) without the standing-cell move (the raw
    /// `use_item_on` send, main hand).
    pub fn place_at_from_here(&mut self, srv: &mut TestServer, pos: BlockPos, face: u8, cursor: Vec3) {
        self.place_hand_at_from_here(srv, pos, face, cursor, 0);
    }

    /// [`place_hand_at`](Self::place_hand_at) without the standing-cell move.
    pub fn place_hand_at_from_here(
        &mut self,
        srv: &mut TestServer,
        pos: BlockPos,
        face: u8,
        cursor: Vec3,
        hand: i32,
    ) {
        self.use_item_seq += 1;
        let seq = self.use_item_seq;
        self.send(
            sb::UseItemOn::ID,
            &sb::UseItemOn {
                hand,
                block_hit: mc_protocol::BlockHitResult {
                    pos,
                    direction: face,
                    cursor,
                    inside: false,
                    world_border_hit: false,
                },
                sequence: seq,
            },
        );
        self.await_ack(srv, seq);
    }

    /// Right-click air (`use_item`) — eat/drink/block/throw. The send is
    /// sequenced like a vanilla client and this waits for the matching
    /// `BlockChangedAck` (the server echoes `sequence` before dispatching
    /// `handleUseItem`), so the effect is applied server-side when this
    /// returns — 1 tick was never enough for the
    /// writer → acceptor → inbound-queue hop on Windows (`command` had the
    /// same fix).
    pub fn use_item(&mut self, srv: &mut TestServer, hand: i32) {
        let seq = self.begin_use_item(hand);
        self.await_ack(srv, seq);
    }

    /// Send `ServerboundUseItemPacket` without waiting for its ACK; returns its sequence. The server handles the use in
    /// the next `srv.tick()` (`tick` first waits until this packet is queued on the server), which is the tick a test
    /// measures use-tick timers from. `use_item` waits on the ACK instead, and the ACK's tick varies under load.
    pub fn begin_use_item(&mut self, hand: i32) -> i32 {
        self.use_item_seq += 1;
        let seq = self.use_item_seq;
        self.send(
            sb::UseItem::ID,
            &sb::UseItem {
                hand,
                sequence: seq,
                y_rot: self.y_rot,
                x_rot: self.x_rot,
            },
        );
        seq
    }

    /// `ServerboundPlayerActionPacket` RELEASE_USE_ITEM (action 6 in 26.3) — the
    /// bow/trident release (`Item.releaseUsing`).
    pub fn release_use(&mut self, srv: &mut TestServer) {
        self.send(
            sb::PlayerAction::ID,
            &sb::PlayerAction { action: 6, pos: BlockPos::new(0, 0, 0), direction: 0, sequence: 0 },
        );
        self.sync(srv, 1);
    }

    /// `SWAP_ITEM_WITH_OFFHAND` (action 7, `ServerboundPlayerActionPacket`): swap the
    /// hands and stop an active use (`ServerGamePacketListenerImpl`).
    pub fn swap_offhand(&mut self, srv: &mut TestServer) {
        self.send(
            sb::PlayerAction::ID,
            // 26.4 inserted CANCEL_USE_ITEM at 7, shifting SWAP_ITEM_WITH_OFFHAND to 8.
            &sb::PlayerAction { action: 8, pos: BlockPos::new(0, 0, 0), direction: 0, sequence: 0 },
        );
        self.sync(srv, 1);
    }

    /// Pump until the server echoes `sequence` in a `BlockChangedAck` —
    /// the deterministic delivery barrier for every block-action packet
    /// (`handleUseItem`/`handleUseItemOn` ack before dispatching, so a
    /// matching ack proves the server applied it). `until` scans the
    /// journal without draining it, so packet asserts after this still
    /// see everything.
    fn await_ack(&mut self, srv: &mut TestServer, sequence: i32) {
        self.until(srv, "block changed ack", 400, |c| {
            c.journal.iter().rev().any(|e| {
                e.id == wp::BlockChangedAck::ID
                    && VarInt::decode(&mut &e.body[..])
                        .map(|a| a.0 == sequence)
                        .unwrap_or(false)
            })
        });
    }

    /// The last `BlockDestruction` stage the server sent for `pos`, or `None`
    /// when it never sent one. `-1` is the clear (`stage = -1`).
    pub fn destroy_stage(&self, pos: BlockPos) -> Option<i32> {
        self.journal.iter().rev().find_map(|e| {
            if e.id != wp::BlockDestruction::ID {
                return None;
            }
            let mut r = &e.body[..];
            let _breaker = VarInt::decode(&mut r).ok()?.0;
            let p = BlockPos::decode(&mut r).ok()?;
            if p != pos {
                return None;
            }
            r.first().map(|b| *b as i8 as i32)
        })
    }

    /// Right-click an entity (`ServerboundInteractPacket`) — the
    /// `Player.interactOn` → `Mob.mobInteract` path. `handleInteract` refuses
    /// an interaction outside `isWithinEntityInteractionRange(entity, 3.0)`
    /// (`ServerGamePacketListenerImpl`), so this stands next to the
    /// entity first ([`Self::ensure_entity_reach`]);
    /// [`Self::interact_entity_from_here`] is the raw send.
    pub fn interact_entity(&mut self, srv: &mut TestServer, entity_id: i32, hand: i32) {
        self.interact_entity_at(srv, entity_id, hand, Vec3 { x: 0.0, y: 0.0, z: 0.0 });
    }

    /// Right-click an entity at `location`, relative to its feet (`ServerboundInteractPacket.location`). An
    /// armour stand reads the clicked piece from its height (`ArmorStand.getClickedSlot`).
    pub fn interact_entity_at(&mut self, srv: &mut TestServer, entity_id: i32, hand: i32, location: Vec3) {
        self.ensure_entity_reach(srv, entity_id);
        self.interact_entity_at_from_here(srv, entity_id, hand, location);
    }

    /// [`interact_entity`](Self::interact_entity) without moving the bot, so
    /// an out-of-range interact is refused by the server as vanilla refuses it.
    pub fn interact_entity_from_here(&mut self, srv: &mut TestServer, entity_id: i32, hand: i32) {
        self.interact_entity_at_from_here(srv, entity_id, hand, Vec3 { x: 0.0, y: 0.0, z: 0.0 });
    }

    /// [`interact_entity_at`](Self::interact_entity_at) without the move (the
    /// raw `interact` send).
    pub fn interact_entity_at_from_here(&mut self, srv: &mut TestServer, entity_id: i32, hand: i32, location: Vec3) {
        self.send(
            sb::Interact::ID,
            &sb::Interact { entity_id, hand, location, using_secondary_action: false },
        );
        self.barrier(srv);
    }

    /// Select a merchant trade (`ServerboundSelectTradePacket` →
    /// `MerchantMenu.setSelectionHint` + `tryMoveItems`: the payment slots are
    /// auto-filled from the player inventory).
    pub fn select_trade(&mut self, srv: &mut TestServer, index: i32) {
        self.send(sb::SelectTrade::ID, &sb::SelectTrade { item: index });
        self.barrier(srv);
    }

    /// Middle-click a block (`ServerboundPickItemFromBlockPacket`, the creative
    /// pick). `ServerGamePacketListenerImpl.handlePickItemFromBlock` refuses a
    /// pick outside `isWithinBlockInteractionRange(pos, 1.0)`, so this
    /// stands within reach first ([`Self::ensure_block_reach`]);
    /// [`Self::pick_block_from_here`] is the raw send.
    pub fn pick_block(&mut self, srv: &mut TestServer, pos: BlockPos) {
        self.ensure_block_reach(srv, pos);
        self.pick_block_from_here(srv, pos);
    }

    /// [`pick_block`](Self::pick_block) without moving the bot (a test that
    /// asserts the out-of-reach refusal).
    pub fn pick_block_from_here(&mut self, srv: &mut TestServer, pos: BlockPos) {
        self.send(sb::PickItemFromBlock::ID, &sb::PickItemFromBlock { pos, include_data: false });
        self.barrier(srv);
    }

    /// Middle-click an entity (`ServerboundPickItemFromEntityPacket`).
    /// `handlePickItemFromEntity` refuses a pick outside
    /// `isWithinEntityInteractionRange(entity, 3.0)`, so this stands
    /// within reach first ([`Self::ensure_entity_reach`]);
    /// [`Self::pick_entity_from_here`] is the raw send.
    pub fn pick_entity(&mut self, srv: &mut TestServer, entity_id: i32) {
        self.ensure_entity_reach(srv, entity_id);
        self.pick_entity_from_here(srv, entity_id);
    }

    /// [`pick_entity`](Self::pick_entity) without moving the bot.
    pub fn pick_entity_from_here(&mut self, srv: &mut TestServer, entity_id: i32) {
        self.send(sb::PickItemFromEntity::ID, &sb::PickItemFromEntity { id: entity_id, include_data: false });
        self.barrier(srv);
    }

    /// Right-click an entity while sneaking (`using_secondary_action = true`)
    /// — vanilla `Interact.usingSecondaryAction` (`Player.isSecondaryUseActive`),
    /// used by chest-boat/chest-minecart inventory opens and tamed-equine
    /// inventory opens. Same reach gate as [`Self::interact_entity`].
    pub fn interact_entity_sneak(&mut self, srv: &mut TestServer, entity_id: i32, hand: i32) {
        self.ensure_entity_reach(srv, entity_id);
        self.interact_entity_sneak_from_here(srv, entity_id, hand);
    }

    /// [`interact_entity_sneak`](Self::interact_entity_sneak) without moving
    /// the bot (the raw secondary-action send).
    pub fn interact_entity_sneak_from_here(&mut self, srv: &mut TestServer, entity_id: i32, hand: i32) {
        self.send(
            sb::Interact::ID,
            &sb::Interact {
                entity_id,
                hand,
                location: Vec3 { x: 0.0, y: 0.0, z: 0.0 },
                using_secondary_action: true,
            },
        );
        self.barrier(srv);
    }

    /// Full `player_input` record (`Input` flags: forward/backward/left/right/
    /// jump/shift/sprint) — the ridden-mob steering + sneak-dismount source.
    pub fn input_move(
        &mut self,
        srv: &mut TestServer,
        forward: bool,
        backward: bool,
        left: bool,
        right: bool,
        jump: bool,
        shift: bool,
        sprint: bool,
    ) {
        self.send(
            sb::PlayerInput::ID,
            &sb::PlayerInput {
                forward,
                backward,
                left,
                right,
                jump,
                shift,
                sprint,
            },
        );
        self.sync(srv, 1);
    }

    /// `player_command` (`ServerboundPlayerCommandPacket`): actions
    /// 3 = START_RIDING_JUMP, 4 = STOP_RIDING_JUMP, 5 = OPEN_INVENTORY.
    pub fn player_command(&mut self, srv: &mut TestServer, action: i32, data: i32) {
        self.send(sb::PlayerCommand::ID, &sb::PlayerCommand { id: 0, action, data });
        self.barrier(srv);
    }

    /// Play-state `ClientInformation` (the options screen resending its settings block) with a
    /// chosen skin-part bitmask and `mainHand` (`0` left, `1` right). Other fields keep the
    /// connect defaults. The barrier lets the server apply the change before this returns.
    pub fn send_client_information(&mut self, srv: &mut TestServer, skin_parts: u8, main_hand: i32) {
        self.send(
            sb::ClientInformation::ID,
            &sb::ClientInformation {
                information: cfg::ClientInformation {
                    language: "en_us".into(),
                    view_distance: 8,
                    chat_visibility: 0,
                    chat_colors: true,
                    model_customisation: skin_parts,
                    main_hand,
                    text_filtering_enabled: false,
                    allows_listing: true,
                    particle_status: 0,
                },
            },
        );
        self.barrier(srv);
    }

    /// Play-state `ClientInformation` with every field the caller chooses (the options screen
    /// resending its whole settings block). The barrier lets the server apply it before return.
    pub fn send_client_options(&mut self, srv: &mut TestServer, information: cfg::ClientInformation) {
        self.send(sb::ClientInformation::ID, &sb::ClientInformation { information });
        self.barrier(srv);
    }

    /// Play-state `ServerboundCustomPayloadPacket`: a plugin message on `channel` carrying `data`
    /// (`minecraft:register` / `minecraft:unregister` for the plugin-channel registry).
    pub fn send_plugin_message(&mut self, srv: &mut TestServer, channel: &str, data: &[u8]) {
        /// `ServerboundCustomPayloadPacket`'s wire form: `Identifier channel | bytes to EOF`. The
        /// protocol crate decodes this packet only, so the frame is encoded here.
        struct PluginMessage<'a> {
            channel: &'a str,
            data: &'a [u8],
        }
        impl Encode for PluginMessage<'_> {
            fn encode(&self, out: &mut Vec<u8>) {
                let channel: mc_protocol::Identifier =
                    self.channel.parse().expect("plugin channel identifier");
                channel.encode(out);
                out.extend_from_slice(self.data);
            }
        }
        self.send(sb::CustomPayload::ID, &PluginMessage { channel, data });
        self.barrier(srv);
    }

    /// `PlayerAction` DROP_ITEM (5) / DROP_ALL_ITEMS (4) in 26.3 — the Q key and
    /// Ctrl+Q (`ServerboundPlayerActionPacket`).
    pub fn drop_item_action(&mut self, srv: &mut TestServer, all: bool) {
        let action = if all { 4 } else { 5 };
        self.send(
            sb::PlayerAction::ID,
            &sb::PlayerAction { action, pos: BlockPos::new(0, 0, 0), direction: 0, sequence: 0 },
        );
        self.barrier(srv);
    }

    /// `move_vehicle` (`ServerboundMoveVehiclePacket`) — the client claims an
    /// absolute vehicle position; the server validates it against its own
    /// anchors (`handleMoveVehicle`, `ServerGamePacketListenerImpl+`).
    pub fn move_vehicle(&mut self, srv: &mut TestServer, x: f64, y: f64, z: f64, y_rot: f32, x_rot: f32) {
        self.send(
            sb::MoveVehicle::ID,
            &sb::MoveVehicle {
                position: Vec3 { x, y, z },
                y_rot,
                x_rot,
                on_ground: self.on_ground,
            },
        );
        self.barrier(srv);
    }
    /// `set_carried_item` — select hotbar slot 0..9.
    pub fn set_held(&mut self, srv: &mut TestServer, slot: i16) {
        self.selected_slot = slot as i32;
        self.send(sb::SetCarriedItem::ID, &sb::SetCarriedItem { slot });
        self.sync(srv, 1);
    }

    /// Send one `container_click`. `changed_slots`/`carried_item` are the
    /// client's honest predictions (`AbstractContainerMenu.synchronizeCarried`
    /// semantics): the clicked slot's *predicted post-click* state +
    /// predicted carried. Wrong predictions just trigger a resync.
    fn click_raw(&mut self, slot: i16, button: i8, input: i32) {
        self.click_raw_in(0, slot, button, input);
    }

    /// `container_click` against an explicit container id — `0` for the
    /// player inventory, `self.open_id` for an open menu (anvil etc.).
    ///
    /// `honest` sends the prediction the real vanilla client computes
    /// (`AbstractContainerMenu.doClick`, which mutates its own mirror and then
    /// sends the changed slots): a PICKUP empties the clicked slot and fills the
    /// cursor; a place fills it and empties the cursor. With `!honest` the
    /// prediction is deliberately wrong (see `click_raw_in`), which forces the
    /// server to resend everything — that is why every pre-existing test passed
    /// while container 0 sent `SetCursorItem` on every sync.
    fn click_raw_in(&mut self, container_id: i32, slot: i16, button: i8, input: i32) {
        self.click_raw_in_mode(container_id, slot, button, input, false)
    }

    /// [`Self::click_raw_in`] with an explicit prediction mode.
    ///
    /// `honest` sends what the real vanilla client predicts
    /// (`AbstractContainerMenu.doClick` → `synchronizeCarried`): a PICKUP with
    /// an empty cursor empties the clicked slot and takes the whole stack onto
    /// the cursor; a PICKUP with a cursor merges/places as the slot allows. Any
    /// other combination keeps the deliberately-wrong prediction, which is what
    /// forces the server to resend and is what the older tests exercise.
    fn click_raw_in_mode(&mut self, container_id: i32, slot: i16, button: i8, input: i32, honest: bool) {
        let (state_id, mirror): (i32, &[mc_protocol::item::Slot]) = if container_id == self.open_id && container_id != 0 {
            (self.open_state_id, &self.open_items)
        } else {
            (self.inv_state_id, &self.inv)
        };
        let predicted = mirror.get(slot as usize).cloned().unwrap_or_default();
        let hashed = |s: &mc_protocol::item::Slot| -> mc_protocol::item::HashedStack {
            match &s.0 {
                None => mc_protocol::item::HashedStack::Empty,
                Some(st) => mc_protocol::item::HashedStack::Item(
                    mc_protocol::item::ActualHashedStack {
                        item: st.item.0 as i32,
                        count: st.count,
                        patch: Default::default(),
                    },
                ),
            }
        };
        // The vanilla client's prediction for a left-button PICKUP (`mode 0`):
        let predicted_pair = if honest && button == 0 && input == 0 {
            let clicked = predicted.0.clone();
            let carried = self.carried.0.clone();
            match (clicked, carried) {
                // Empty slot and something carried: the whole stack goes down.
                (None, Some(c)) => Some((
                    mc_protocol::item::Slot(Some(c)),
                    mc_protocol::item::Slot::default(),
                )),
                // Empty slot, empty cursor: nothing changes.
                (None, None) => Some((predicted.clone(), self.carried.clone())),
                // Occupied slot, empty cursor: take the whole stack.
                (Some(stack), None) => Some((
                    mc_protocol::item::Slot::default(),
                    mc_protocol::item::Slot(Some(stack)),
                )),
                // Same item: merge what fits, the rest stays on the cursor.
                (Some(stack), Some(c)) if stack.item == c.item => {
                    let max = beichen_menu::max_stack_size(&stack);
                    let room = (max - stack.count).max(0);
                    let moved = room.min(c.count);
                    let mut slot = stack.clone();
                    slot.count += moved;
                    let mut cur = c.clone();
                    cur.count -= moved;
                    Some((
                        mc_protocol::item::Slot(Some(slot)),
                        if cur.count > 0 { mc_protocol::item::Slot(Some(cur)) } else { mc_protocol::item::Slot::default() },
                    ))
                }
                // A place would need 3-D shape checks: fall back to the wrong
                // prediction so the server resends and the test stays honest.
                (Some(_), Some(_)) => None,
            }
        } else {
            None
        };
        let (changed_slots, carried_predict) = match &predicted_pair {
            Some((slot_after, cursor_after)) => (
                vec![(slot as i32, hashed(slot_after))],
                hashed(cursor_after),
            ),
            // The deliberate wrong prediction: claim the clicked slot keeps the
            // stack (when carrying nothing) and the cursor is unchanged.
            None => {
                let clicked_predict = if self.carried.0.is_some() {
                    mc_protocol::item::HashedStack::Empty
                } else {
                    hashed(&predicted)
                };
                (vec![(slot as i32, clicked_predict)], hashed(&self.carried))
            }
        };
        self.send(
            sb::ContainerClick::ID,
            &sb::ContainerClick {
                container_id,
                state_id,
                slot_num: slot,
                button_num: button,
                container_input: input,
                changed_slots,
                carried_item: carried_predict,
            },
        );
        // Keep the mirror honest so the NEXT click's stateId/prediction is right.
        if honest {
            if let Some((slot_after, cursor_after)) = predicted_pair.clone() {
                if slot >= 0 {
                    if container_id == self.open_id && container_id != 0 {
                        if let Some(s) = self.open_items.get_mut(slot as usize) { *s = slot_after; }
                    } else if let Some(s) = self.inv.get_mut(slot as usize) {
                        *s = slot_after;
                    }
                }
                self.carried = cursor_after;
            }
        }
    }

    /// A left click whose prediction is what the vanilla client would send.
    /// Use this when a test asserts the SERVER's diff behaviour: with a wrong
    /// prediction the server is obliged to resend everything, which hides
    /// whether it diffs at all.
    pub fn click_honest(&mut self, srv: &mut TestServer, slot: i16) {
        self.click_raw_in_mode(0, slot, 0, 0, true);
        self.barrier(srv);
    }
    /// Check the client model (wire packets plus explicit local predictions)
    /// against authority. Never populate the model from server state here.
    /// Call after every action/barrier, not just at the end of a scenario.
    pub fn assert_inventory_synced(&self, srv: &TestServer) {
        let p = srv.player(&self.name);
        assert_eq!(self.selected_slot, p.inventory.selected, "selected hotbar slot");
        if let Some(menu) = p.open_menu.as_ref() {
            assert_eq!(self.open_id, menu.id, "open container");
            assert_eq!(self.open_state_id, menu.state_id, "open state id");
            assert_eq!(self.open_items.len(), menu.slots.len(), "open slot count");
            for (wire, desc) in menu.slots.iter().enumerate() {
                let actual = match desc.backing {
                    beichen_menu::Backing::Inv(flat) => &p.inventory.slots[flat],
                    beichen_menu::Backing::Local(local) => &menu.locals[local],
                };
                assert_eq!(&self.open_items[wire], actual, "open wire slot {wire}");
            }
            assert_eq!(self.carried, menu.carried, "open cursor");
        } else {
            assert_eq!(self.inv_state_id, p.inventory.state_id, "inventory state id");
            assert_eq!(self.inv[0], p.craft_result, "craft result");
            for (i, actual) in p.craft_grid.iter().enumerate() {
                assert_eq!(&self.inv[i + 1], actual, "craft cell {i}");
            }
            for flat in 5..46 {
                assert_eq!(self.inv[flat], p.inventory.slots[flat], "inventory flat {flat}");
            }
            assert_eq!(self.carried, p.inventory.carried, "inventory cursor");
        }
    }

    /// Submit and apply an independent client prediction. Inputs are computed
    /// solely from this client's packet-built model by the scenario.
    pub fn click_predicted(
        &mut self, srv: &mut TestServer, slot: i16, button: i8, input: i32,
        changes: &[(usize, mc_protocol::item::Slot)], cursor: mc_protocol::item::Slot,
    ) {
        let container_id = self.open_id;
        let state_id = if container_id == 0 { self.inv_state_id } else { self.open_state_id };
        self.send(sb::ContainerClick::ID, &sb::ContainerClick {
            container_id, state_id, slot_num: slot, button_num: button, container_input: input,
            changed_slots: changes.iter().map(|(i, stack)| (*i as i32, hash_slot(stack))).collect(),
            carried_item: hash_slot(&cursor),
        });
        for (i, stack) in changes {
            if container_id == 0 {
                self.inv[*i] = stack.clone();
            } else {
                self.open_items[*i] = stack.clone();
                self.alias_open_slot(*i);
            }
        }
        self.carried = cursor;
        self.barrier(srv);
        self.assert_inventory_synced(srv);
    }


    /// A vanilla RIGHT-button drag over empty container-0 slots
    /// (`ContainerInput.QUICK_CRAFT`, `AbstractContainerMenu.doClick`,
    /// `AbstractContainerMenu`): the start packet (`slot -999`,
    /// mask type 1 = one item per slot), one visit per slot (header 1) and the
    /// end packet (header 2). Every packet carries the client's honest
    /// prediction; only the end packet changes anything, so its `changedSlots`
    /// hold each dragged slot's post-drag stack and the leftover cursor.
    /// Panics on a non-empty target: the prediction covers empty slots only.
    pub fn right_drag_honest(&mut self, srv: &mut TestServer, slots: &[i16]) {
        // `getQuickcraftMask(header, type)`: type 1 (right button) in bits 2-3.
        const QC_INPUT: i32 = 5;
        const RIGHT_ONE_PER_SLOT: i32 = 1 << 2;
        let state_id = self.inv_state_id;
        let carried_hash = hash_slot(&self.carried);
        let click = |slot: i16, button: i32, changed: Vec<(i32, mc_protocol::item::HashedStack)>, carried: mc_protocol::item::HashedStack| sb::ContainerClick {
            container_id: 0,
            state_id,
            slot_num: slot,
            button_num: button as i8,
            container_input: QC_INPUT,
            changed_slots: changed,
            carried_item: carried,
        };
        self.send(sb::ContainerClick::ID, &click(-999, RIGHT_ONE_PER_SLOT, Vec::new(), carried_hash.clone()));
        for &slot in slots {
            self.send(sb::ContainerClick::ID, &click(slot, RIGHT_ONE_PER_SLOT | 1, Vec::new(), carried_hash.clone()));
        }
        let mut changed = Vec::new();
        if let Some(src) = self.carried.0.clone() {
            let mut remaining = src.count;
            for &slot in slots {
                let i = slot as usize;
                assert!(self.inv[i].0.is_none(), "{}: drag helper predicts empty slots only", self.name);
                let mut placed = src.clone();
                placed.count = 1;
                remaining -= 1;
                self.inv[i] = mc_protocol::item::Slot(Some(placed));
                changed.push((slot as i32, hash_slot(&self.inv[i])));
            }
            let mut left = src;
            left.count = remaining;
            self.carried = if remaining > 0 { mc_protocol::item::Slot(Some(left)) } else { mc_protocol::item::Slot::default() };
        }
        let end = click(-999, RIGHT_ONE_PER_SLOT | 2, changed, hash_slot(&self.carried));
        self.send(sb::ContainerClick::ID, &end);
        self.barrier(srv);
    }

    /// `bot.clickWindow(slot, 0, 0)` — PICKUP.
    pub fn click(&mut self, srv: &mut TestServer, slot: i16) {
        self.click_raw(slot, 0, 0);
        self.barrier(srv);
    }

    /// SECONDARY PICKUP (`bot.clickWindow(slot, 1, 0)`).
    pub fn click_raw_right(&mut self, srv: &mut TestServer, slot: i16) {
        self.click_raw(slot, 1, 0);
        self.barrier(srv);
    }

    /// Returns true if a non-inventory container screen (`OpenScreen`) is currently open.
    pub fn has_open_menu(&self) -> bool {
        self.open_id != 0
    }

    /// PICKUP inside the open menu (`clickRaw` on `open_id` slots — anvil
    /// inputs are menu slots 0/1, the result is slot 2).
    pub fn click_open(&mut self, srv: &mut TestServer, slot: i16) {
        assert!(self.open_id != 0, "{}: no open menu to click", self.name);
        self.click_raw_in(self.open_id, slot, 0, 0);
        self.barrier(srv);
    }

    /// Shift-click inside the open menu (`QUICK_MOVE`).
    pub fn shift_click_open(&mut self, srv: &mut TestServer, slot: i16) {
        assert!(self.open_id != 0, "{}: no open menu to click", self.name);
        self.click_raw_in(self.open_id, slot, 0, 1);
        self.barrier(srv);
    }
    /// Middle-click clone inside the open menu (`ContainerInput.CLONE`, creative only).
    pub fn clone_open(&mut self, srv: &mut TestServer, slot: i16) {
        assert!(self.open_id != 0, "{}: no open menu to click", self.name);
        self.click_raw_in(self.open_id, slot, 2, 3);
        self.barrier(srv);
    }
    /// PICKUP-right-click inside the open menu (button 1 = place/take one).
    pub fn click_raw_open_single(&mut self, srv: &mut TestServer, slot: i16) {
        assert!(self.open_id != 0, "{}: no open menu to click", self.name);
        self.click_raw_in(self.open_id, slot, 1, 0);
        self.barrier(srv);
    }

    /// Right-click pickup inside the open menu (take half the stack).
    pub fn right_click_open(&mut self, srv: &mut TestServer, slot: i16) {
        self.click_raw_open_single(srv, slot);
    }

    /// `ServerboundRenameItemPacket` — set the anvil's rename field.
    pub fn rename(&mut self, srv: &mut TestServer, name: &str) {
        self.send(sb::RenameItem::ID, &sb::RenameItem { name: name.to_string() });
        self.sync(srv, 2);
    }

    /// Dialog button click (`ServerboundCustomClickActionPacket`) — the
    /// `minecraft:dynamic/custom` action's materialized payload: the action's
    /// `additions` plus every submitted dialog input
    /// (`CustomAll.createAction`), as network NBT.
    pub fn click_dialog(
        &mut self,
        srv: &mut TestServer,
        action_id: &str,
        inputs: &[(&str, mc_nbt::Tag)],
    ) {
        let mut payload = mc_nbt::Compound::new();
        for (key, value) in inputs {
            payload.insert(*key, value.clone());
        }
        let mut bytes = Vec::new();
        mc_nbt::binary::write_network(&mc_nbt::Tag::Compound(payload), &mut bytes)
            .expect("dialog payload NBT");
        self.send(
            sb::CustomClickAction::ID,
            &sb::CustomClickAction {
                id: action_id.parse().expect("action identifier"),
                payload: Some(bytes),
            },
        );
        self.sync(srv, 2);
    }

    /// The dialog NBT of the last `show_dialog` this client received
    /// (`ClientboundShowDialogPacket`, inline holder).
    pub fn last_dialog(&self) -> Option<mc_nbt::Compound> {
        match self.last::<up::ShowDialog>()? {
            up::ShowDialog::Inline(c) => Some(c),
            up::ShowDialog::Reference(_) => None,
        }
    }

    /// `ServerboundContainerClosePacket` — close the open menu. A real client's
    /// `LocalPlayer.closeContainer` sends the packet and then
    /// `clientSideCloseContainer` switches `containerMenu` back to the inventory
    /// menu, whose carried slot is its own (empty): the cursor clears on the
    /// client with no server packet. The server never sends one either
    /// (`doCloseContainer` → `inventoryMenu.transferState` copies slots, not
    /// `remoteCarried`), so the mirror must clear it here.
    pub fn close_menu(&mut self, srv: &mut TestServer) {
        assert!(self.open_id != 0, "{}: no open menu to close", self.name);
        let container_id = self.open_id;
        self.send(sb::ContainerClose::ID, &sb::ContainerClose { container_id });
        self.carried = mc_protocol::item::Slot::default();
        self.open_id = 0;
        self.open_items.clear();
        self.open_data.clear();
        self.barrier(srv);
    }

    /// `bot.moveSlotItem(src, dst)` — PICKUP src, PICKUP dst (place), then
    /// return the carried remainder to src if the dst was occupied.
    pub fn move_slot(&mut self, srv: &mut TestServer, src: i16, dst: i16) {
        self.click(srv, src);
        self.click(srv, dst);
        if self.carried.0.is_some() {
            self.click(srv, src);
        }
    }

    /// Shift-click (`QUICK_MOVE`, button 0) — the `moveSlotItem` fast path.
    pub fn shift_click(&mut self, srv: &mut TestServer, slot: i16) {
        self.click_raw(slot, 0, 1);
        self.sync(srv, 2);
    }

    /// Shift-click with packet counts during the sync — a click that vanilla
    /// handles with a small diff must not trigger a corrective full
    /// `ContainerSetContent`. Returns `(set_content, set_slot, cursor)` deltas.
    pub fn shift_click_counted(&mut self, srv: &mut TestServer, slot: i16) -> (usize, usize, usize) {
        let (c0, s0, k0) = (self.count_id(srv, wp::ContainerSetContent::ID), self.count_id(srv, wp::ContainerSetSlot::ID), self.count_id(srv, wp::SetCursorItem::ID));
        self.shift_click(srv, slot);
        let (c1, s1, k1) = (self.count_id(srv, wp::ContainerSetContent::ID), self.count_id(srv, wp::ContainerSetSlot::ID), self.count_id(srv, wp::SetCursorItem::ID));
        (c1 - c0, s1 - s0, k1 - k0)
    }
    /// Journal count of a wire id (non-destructive).
    pub fn count_id(&self, _srv: &TestServer, id: i32) -> usize {
        self.count(id)
    }

    /// Journal count of a wire id, without a server handle — usable inside
    /// [`Self::until`] closures (packet-arrival waits).
    pub fn count(&self, id: i32) -> usize {
        self.journal.iter().filter(|e| e.id == id).count()
    }

    /// Decoded `damage_event` packets in the journal, in arrival order.
    pub fn damage_events(&self) -> Vec<wp::DamageEvent> {
        self.journal
            .iter()
            .filter(|e| e.id == wp::DamageEvent::ID)
            .filter_map(|e| wp::DamageEvent::decode(&mut &e.body[..]).ok())
            .collect()
    }
    /// SWAP click (`input=2`): `button` 0..8 = hotbar index, 40 = offhand.
    pub fn swap_click(&mut self, srv: &mut TestServer, slot: i16, button: i8) {
        self.click_raw(slot, button, 2);
        self.sync(srv, 2);
    }
    /// SWAP click inside the open menu (`input=2`): `button` 0..8 = hotbar index, 40 = offhand.
    pub fn swap_click_open(&mut self, srv: &mut TestServer, slot: i16, button: i8) {
        assert!(self.open_id != 0, "{}: no open menu to click", self.name);
        self.click_raw_in(self.open_id, slot, button, 2);
        self.sync(srv, 2);
    }
    /// `bot.tossStack` — THROW click with button 1 (whole stack).
    pub fn toss_stack(&mut self, srv: &mut TestServer, slot: i16) {
        self.click_raw(slot, 1, 4);
        self.barrier(srv);
    }
    /// `inv_slot` that pumps/ticks until the item appears in the mirror (give
    /// packets need a round-trip through the rt workers), bounded in ticks.
    pub fn wait_inv_slot(&mut self, srv: &mut TestServer, item: &str) -> i16 {
        self.until(srv, "item in inventory mirror", 400, |c| c.inv_slot(item).is_some());
        self.inv_slot(item).expect("inventory mirror lists the item") as i16
    }

    /// `bot.equip(stack, 'hand')`: move `item` into hotbar slot 0 and
    /// select it (set_carried_item flat 36).
    pub fn hold(&mut self, srv: &mut TestServer, item: &str) -> i16 {
        let flat = self.wait_inv_slot(srv, item);
        if flat != 36 {
            // Not in the selected hotbar slot — SWAP it into slot 0
            // (flat 36). Vanilla `Inventory.getFreeSlot` fills the hotbar
            // first, so a fresh give usually lands at 36/37 already; the
            // swap is still needed whenever it isn't exactly 36.
            self.click_raw(flat, 0, 2);
        }
        self.set_held(srv, 0);
        // The swap and the held-slot change are dispatched in order, so the
        // barrier proves the server applied both; the mirror then follows from
        // the server's slot updates, which we wait for rather than assume.
        self.barrier(srv);
        let want = item_id(item);
        self.until(srv, "the hotbar slot 0 mirror lists the item", 400, |c| {
            c.inv.get(36).and_then(|s| s.0.as_ref()).is_some_and(|s| s.item.name() == want)
        });
        36
    }

    /// `bot.equip(stack, 'off-hand')`: SWAP slot↔offhand (flat 45,
    /// button 40).
    pub fn to_offhand(&mut self, srv: &mut TestServer, item: &str) {
        let flat = self.wait_inv_slot(srv, item);
        self.click_raw(flat, 40, 2);
        self.sync(srv, 2);
    }

    /// `bot.equip(stack, 'torso')`-style: PICKUP the item then PICKUP an
    /// armor flat (5..=8: head/chest/legs/feet).
    pub fn equip_armor(&mut self, srv: &mut TestServer, item: &str, flat_dst: i16) {
        let flat = self.wait_inv_slot(srv, item);
        self.click(srv, flat);
        self.click(srv, flat_dst);
        self.sync(srv, 2);
    }

    /// `bot.consume()`: use the held item and tick out the eat duration
    /// (`consume_seconds` 1.6 → 32 ticks, plus settle).
    pub fn consume(&mut self, srv: &mut TestServer) {
        self.use_item(srv, 0);
        self.sync(srv, 45);
    }

    /// `attack` + `swing` (mineflayer `bot.attack` sends the attack packet
    /// first, then the arm animation — `entities.js attack()`: `useEntity`
    /// before `swingArm` when `armAnimationBeforeUse` is false, matching the
    /// vanilla client which sends `ServerboundAttackPacket` before
    /// `player.swing()` emits `ServerboundSwingPacket`. Order matters:
    /// `ServerPlayer.swing` resets the attack-strength ticker).
    ///
    /// `handleAttack`'s range gate (`AttackRange.isInRange`,
    /// `AttackRange`) refuses a target outside the attacker's
    /// `entity_interaction_range` + 0.3 + 3.0, so this stands next to the
    /// target first; [`Self::attack_from_here`] is the raw send.
    pub fn attack(&mut self, srv: &mut TestServer, target_eid: i32) {
        self.ensure_entity_reach(srv, target_eid);
        self.attack_from_here(srv, target_eid);
    }

    /// [`attack`](Self::attack) without moving the bot, so a target outside
    /// the attack range stays untouched (the refusal the range gate makes).
    pub fn attack_from_here(&mut self, srv: &mut TestServer, target_eid: i32) {
        self.send(sb::Attack::ID, &sb::Attack { entity_id: target_eid });
        self.send(sb::Punch::ID, &sb::Punch);
        self.barrier(srv);
    }

    /// Sends `Attack` and `Punch` and returns at once: the hit is handled in the next tick the server runs (the packets
    /// arrive before the tick's entity updates), so a caller that ticks exactly once sees exactly that tick.
    pub fn attack_queued(&mut self, target_eid: i32) {
        self.send(sb::Attack::ID, &sb::Attack { entity_id: target_eid });
        self.send(sb::Punch::ID, &sb::Punch);
    }

    /// `client_command` PERFORM_RESPAWN — the vanilla death-screen click
    /// (`ServerboundClientCommandPacket.Action.PERFORM_RESPAWN`,
    /// `PlayerList.respawn`).
    pub fn respawn(&mut self, srv: &mut TestServer) {
        self.send(
            sb::ClientCommand::ID,
            &sb::ClientCommand { action: sb::ClientCommand::PERFORM_RESPAWN },
        );
        self.sync(srv, 2);
    }

    /// `client_command` REQUEST_STATS — the vanilla statistics screen's
    /// request (`ServerboundClientCommandPacket.Action.REQUEST_STATS`).
    pub fn request_stats(&mut self, srv: &mut TestServer) {
        self.send(
            sb::ClientCommand::ID,
            &sb::ClientCommand { action: sb::ClientCommand::REQUEST_STATS },
        );
        self.sync(srv, 2);
    }

    /// `client_command` REQUEST_GAMERULE_VALUES — the gamerule screen's request
    /// (`ServerboundClientCommandPacket.Action.REQUEST_GAMERULE_VALUES`,
    /// `ServerGamePacketListenerImpl`).
    pub fn request_gamerule_values(&mut self, srv: &mut TestServer) {
        self.send(
            sb::ClientCommand::ID,
            &sb::ClientCommand { action: sb::ClientCommand::REQUEST_GAMERULE_VALUES },
        );
        self.sync(srv, 2);
    }

    /// The last `award_stats` value for a `minecraft:custom_stat` entry id
    /// (the vanilla client's `StatsCounter` applies each frame in order).
    pub fn stat_value(&self, custom_stat_id: i32) -> Option<i32> {
        self.stats
            .iter()
            .rev()
            .find(|(ty, id, _)| *ty == 8 && *id == custom_stat_id)
            .map(|(_, _, v)| *v)
    }

    /// Any `ClientboundAwardStats` pair by full `(stat_type, entry id)` — the
    /// registry-typed categories too (`Stats.ITEM_USED` is `stat_type` 2 over
    /// `minecraft:item`, `Stats`), which [`Self::stat_value`] skips
    /// because it is the `minecraft:custom` (type 8) reader.
    pub fn stat_entry(&self, stat_type: i32, entry: i32) -> Option<i32> {
        self.stats
            .iter()
            .rev()
            .find(|(ty, id, _)| *ty == stat_type && *id == entry)
            .map(|(_, _, v)| *v)
    }

    /// `player_input` flags (sprint/shift state — crits check `sprinting`).
    pub fn input(&mut self, srv: &mut TestServer, sprint: bool, shift: bool) {
        self.send(
            sb::PlayerInput::ID,
            &sb::PlayerInput {
                forward: false,
                backward: false,
                left: false,
                right: false,
                jump: false,
                shift,
                sprint,
            },
        );
        self.sync(srv, 1);
    }

    /// Unsigned chat message (`chat` packet, no signature).
    pub fn chat_send(&mut self, srv: &mut TestServer, message: &str) {
        self.send(
            sb::Chat::ID,
            &sb::Chat {
                message: message.to_string(),
                time_stamp: mc_protocol::Instant(0),
                salt: 0,
                signature: None,
                last_seen_offset: 0,
                last_seen_acknowledged: Default::default(),
                last_seen_checksum: 0,
            },
        );
        self.sync(srv, 1);
    }

    /// In-chat `/command` (unsigned `chat_command`). The files the command
    /// wrote are on disk when it returns, as for [`TestServer::cmd`].
    pub fn command(&mut self, srv: &mut TestServer, command: &str) {
        self.send(
            sb::ChatCommand::ID,
            &sb::ChatCommand { command: command.to_string() },
        );
        // Net task + tick ingest need a few steps; 1 tick is not enough
        // for the writer → acceptor → inbound-queue hop on Windows.
        self.sync(srv, 10);
        beichen_world::fswriter::drain();
    }
}
