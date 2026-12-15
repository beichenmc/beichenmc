//! The locator bar's `ServerWaypointManager` (`waypoints
//! ServerWaypointManager`) and its `WaypointTransmitter` connections
//! (`WaypointTransmitter`), driven from the
//! port's tracking, movement, attribute and gamerule hooks.
//!
//! Vanilla keeps one `Connection` object per (receiver, transmitter) pair. The
//! object remembers what the client was last told (`lastPosition` for block and
//! chunk waypoints, `lastAngle` for azimuth ones), its `isBroken()` decides
//! whether the pair is re-made, and its `update()` sends an UPDATE only when the
//! remembered value changed. [`Connection`] keeps the same state, so the packets
//! are the packets vanilla sends, not a diff of two snapshots.
//!
//! Who evaluates what, as vanilla does it:
//! - `ServerLevel.onTrackingStart` (`ServerLevel`) adds a
//!   receiving player ([`tracking_start`]); `onTrackingEnd`
//!   removes it ([`tracking_end`]).
//! - `ServerChunkCache.move` (`ServerChunkCache`) re-evaluates the
//!   moved receiver's own row ([`moved`]). Nothing else runs when a transmitter
//!   moves: a stationary receiver catches up when it itself moves.
//! - `LivingEntity.onAttributeUpdated` (`LivingEntity`) tracks or
//!   untracks a transmitter when `waypoint_transmit_range` changes
//!   ([`transmit_changed`]); `ServerPlayer.onAttributeUpdated`
//!   (`ServerPlayer`) adds or removes a receiver when
//!   `waypoint_receive_range` changes ([`receive_changed`]).
//! - `MinecraftServer.onGameRuleChanged` (`MinecraftServer`)
//!   re-evaluates every player of a level, or breaks every connection
//!   ([`locator_changed`]).
//!
//! Every hook runs against a [`WaypointWorld`] and an [`Outbox`]: the server
//! supplies both, and so does the parity probe (`parity-probe waypoint`), so
//! the code the harness checks is the code the server runs.

use beichen_player::ConnExt;
use mc_rules::attributes;
use mc_protocol::packets::tracked_waypoint::{
    Operation, TrackedWaypoint, TrackedWaypointRef, WaypointIcon, WaypointKind,
};
use std::sync::LazyLock;
use uuid::Uuid;

use beichen_state::waypoints::{TransmitterSnap, WaypointManager, WaypointSource};
use beichen_state::level::LevelId;
use beichen_player::TrackingView;

/// `WaypointTransmitter.REALLY_FAR_DISTANCE` (`WaypointTransmitter`),
/// compared as a float (`isReallyFar`, : `distanceTo(receiver) > 332.0F`).
const REALLY_FAR: f32 = 332.0;

/// `EntityAzimuthConnection.update`'s threshold (`WaypointTransmitter`):
/// an angle change of at most this much is not sent.
const AZIMUTH_STEP: f32 = 0.008726646;

/// What the waypoint code reads from one entity: a player, or a transmitting
/// entity (`WaypointTransmitter`, `WaypointTransmitter`).
#[derive(Clone, Debug)]
pub struct Actor<'a> {
    pub uuid: Uuid,
    pub pos: (f64, f64, f64),
    /// `getAttributeValue(Attributes.WAYPOINT_TRANSMIT_RANGE)`, crouch and helmet
    /// modifiers included.
    pub transmit_range: f64,
    /// `getAttributeValue(Attributes.WAYPOINT_RECEIVE_RANGE)`; 0 for entities.
    pub receive_range: f64,
    /// `Entity.isSpectator()`.
    pub spectator: bool,
    /// `Entity.firstTick`: `makeWaypointConnectionWith` refuses such a source.
    pub first_tick: bool,
    /// `ServerPlayer.getChunkTrackingView()`; `None` for entities.
    pub view: Option<TrackingView>,
    /// `LivingEntity.locatorBarIcon`: the player's icon, kept across leave and rejoin.
    pub icon: &'a WaypointIcon,
    /// `Team.getColor()` mapped the way `Waypoint.Icon.cloneAndAssignStyle` maps it.
    pub team_rgb: Option<i32>,
}

/// The entity lookups the waypoint code needs. The server and the parity probe
/// implement it over their own state.
pub trait WaypointWorld {
    fn actor(&self, eid: i32) -> Option<Actor<'_>>;
    /// `ServerWaypointManager.isLocatorBarEnabledFor`.
    fn locator_bar(&self) -> bool;
    /// `Entity.hasIndirectPassenger(receiver)` for `source`.
    fn has_indirect_passenger(&self, source: i32, receiver: i32) -> bool;
    /// `Player#hideEntity`: `receiver` hid `source`, so no waypoint links them. Vanished players are hidden from
    /// viewers without `sv.see`, and their locator-bar waypoint must not show them. Default: nothing is hidden.
    fn hides(&self, _receiver: i32, _source: i32) -> bool {
        false
    }
}

/// Where one packet for one receiver goes.
pub type Outbox<'a> = dyn FnMut(i32, TrackedWaypoint) + 'a;

pub use beichen_state::waypoints::{Connection, Kind, ReceiverRows};

#[inline(always)]
fn block_of(p: (f64, f64, f64)) -> (i32, i32, i32) {
    (p.0.floor() as i32, p.1.floor() as i32, p.2.floor() as i32)
}

#[inline(always)]
fn chunk_of(b: (i32, i32, i32)) -> (i32, i32) {
    (b.0 >> 4, b.2 >> 4)
}

/// `BlockPos.distManhattan`.
#[inline(always)]
fn manhattan(a: (i32, i32, i32), b: (i32, i32, i32)) -> i32 {
    (a.0 - b.0).abs() + (a.1 - b.1).abs() + (a.2 - b.2).abs()
}

/// `ChunkPos.getChessboardDistance`.
#[inline(always)]
fn chessboard(a: (i32, i32), b: (i32, i32)) -> i32 {
    (a.0 - b.0).abs().max((a.1 - b.1).abs())
}

/// `Entity.distanceTo(Entity)` (`Entity`): the components are
/// floats and so is the square root.
#[inline(always)]
fn distance(a: (f64, f64, f64), b: (f64, f64, f64)) -> f32 {
    let xd = (a.0 - b.0) as f32;
    let yd = (a.1 - b.1) as f32;
    let zd = (a.2 - b.2) as f32;
    (xd * xd + yd * yd + zd * zd).sqrt()
}

/// `WaypointTransmitter.isChunkVisible`: `isInViewDistance`, which
/// does not include the neighbour ring (`ChunkTrackingView`).
#[inline(always)]
fn chunk_visible(receiver: &Actor, chunk: (i32, i32)) -> bool {
    receiver.view.is_some_and(|v| v.contains_inner(chunk.0, chunk.1))
}

struct ReceiverInfo<'a> {
    actor: Actor<'a>,
    hidden: Option<&'a rustc_hash::FxHashSet<i32>>,
}

struct SourceInfo {
    pos: (f64, f64, f64),
    block: (i32, i32, i32),
    chunk: (i32, i32),
    transmit_range: f64,
    spectator: bool,
    first_tick: bool,
    team_rgb: Option<i32>,
    has_passengers: bool,
    trust_row_icon: bool,
}

trait WaypointBackend {
    fn locator_bar(&self) -> bool;
    fn receiver_info(&self, eid: i32) -> Option<ReceiverInfo<'_>>;
    fn source_info(&self, eid: i32) -> Option<SourceInfo>;
    #[inline]
    fn source_info_at(&self, _source_idx: &mut u32, eid: i32) -> Option<SourceInfo> {
        self.source_info(eid)
    }
    fn hides(&self, receiver: i32, source: i32, recv_hidden: Option<&rustc_hash::FxHashSet<i32>>) -> bool;
    fn has_indirect_passenger(&self, source: i32, receiver: i32, has_passengers: bool) -> bool;
}

impl WaypointBackend for &dyn WaypointWorld {
    fn locator_bar(&self) -> bool {
        (*self).locator_bar()
    }

    fn receiver_info(&self, eid: i32) -> Option<ReceiverInfo<'_>> {
        (*self).actor(eid).map(|actor| ReceiverInfo { actor, hidden: None })
    }

    fn source_info(&self, eid: i32) -> Option<SourceInfo> {
        (*self).actor(eid).map(|a| {
            let block = block_of(a.pos);
            SourceInfo {
                pos: a.pos,
                block,
                chunk: chunk_of(block),
                transmit_range: a.transmit_range,
                spectator: a.spectator,
                first_tick: a.first_tick,
                team_rgb: a.team_rgb,
                has_passengers: true,
                trust_row_icon: false,
            }
        })
    }

    fn hides(&self, receiver: i32, source: i32, _recv_hidden: Option<&rustc_hash::FxHashSet<i32>>) -> bool {
        (*self).hides(receiver, source)
    }

    fn has_indirect_passenger(&self, source: i32, receiver: i32, _has_passengers: bool) -> bool {
        (*self).has_indirect_passenger(source, receiver)
    }
}

/// Bit-exact `d2.sqrt() > REALLY_FAR` without paying for `sqrt` outside the
/// 2-ULP rounding window around `332.0f32^2 = 110224.0f32`.
///
/// `(332.0 + 0.5 * ulp(332.0))^2 = 110224.01013... < 110224.015625`, so any
/// `d2 > 110224.015625` has `d2.sqrt() > 332.0` strictly, and any
/// `d2 <= 110224.0` has `d2.sqrt() <= 332.0`. `NaN` falls through to `sqrt`
/// and returns `false`.
#[inline(always)]
fn is_really_far_d2(d2: f32) -> bool {
    if d2 > 110_224.015_625 {
        true
    } else if d2 <= 110_224.0 {
        false
    } else {
        d2.sqrt() > REALLY_FAR
    }
}

#[inline(always)]
fn dist_sq(a: (f64, f64, f64), b: (f64, f64, f64)) -> f32 {
    let xd = (a.0 - b.0) as f32;
    let yd = (a.1 - b.1) as f32;
    let zd = (a.2 - b.2) as f32;
    xd * xd + yd * yd + zd * zd
}

#[inline(always)]
fn really_far_cached(d2_opt: &mut Option<f32>, dist_opt: Option<f32>, a: (f64, f64, f64), b: (f64, f64, f64)) -> bool {
    if let Some(d) = dist_opt {
        return d > REALLY_FAR;
    }
    let d2 = match *d2_opt {
        Some(d2) => d2,
        None => {
            let d2 = dist_sq(a, b);
            *d2_opt = Some(d2);
            d2
        }
    };
    is_really_far_d2(d2)
}

/// `WaypointTransmitter.isReallyFar`.
fn really_far(source: &Actor, receiver: &Actor) -> bool {
    distance(source.pos, receiver.pos) > REALLY_FAR
}

/// `WaypointTransmitter.doesSourceIgnoreReceiver`.
fn ignores(world: &dyn WaypointWorld, source_eid: i32, source: &Actor, receiver_eid: i32, receiver: &Actor) -> bool {
    if world.hides(receiver_eid, source_eid) {
        return true;
    }
    if receiver.spectator {
        return false;
    }
    if !source.spectator && !world.has_indirect_passenger(source_eid, receiver_eid) {
        let broadcast = source.transmit_range.min(receiver.receive_range);
        return distance(source.pos, receiver.pos) as f64 >= broadcast;
    }
    true
}

/// `WaypointTransmitter.doesSourceIgnoreReceiver`, returning `(ignored, d2, dist)`
/// so `Azimuth` and `make_kind` never recompute `(xd, yd, zd, d2)`.
#[inline(always)]
fn ignores_source<W: WaypointBackend>(
    world: &W,
    source_eid: i32,
    source: &SourceInfo,
    receiver_eid: i32,
    receiver: &Actor<'_>,
    recv_hidden: Option<&rustc_hash::FxHashSet<i32>>,
) -> (bool, Option<f32>, Option<f32>) {
    if world.hides(receiver_eid, source_eid, recv_hidden) {
        return (true, None, None);
    }
    if receiver.spectator {
        return (false, None, None);
    }
    if !source.spectator && !world.has_indirect_passenger(source_eid, receiver_eid, source.has_passengers) {
        let broadcast = source.transmit_range.min(receiver.receive_range);
        let d2 = dist_sq(source.pos, receiver.pos);
        if broadcast <= 0.0 && d2 >= 0.0 {
            return (true, Some(d2), None);
        }
        if d2 < 1.0e12 && broadcast >= 1.0e7 {
            return (false, Some(d2), None);
        }
        let d = d2.sqrt();
        return (d as f64 >= broadcast, Some(d2), Some(d));
    }
    (true, None, None)
}

/// `EntityAzimuthConnection`'s angle (`WaypointTransmitter`,
/// ): `receiver - source`, rotated clockwise (`Vec3.rotateClockwise90`,
/// `Vec3`), then `Mth.atan2(direction.z, direction.x)`.
#[inline(always)]
fn azimuth_pos(source_pos: (f64, f64, f64), receiver_pos: (f64, f64, f64)) -> f32 {
    let dx = receiver_pos.0 - source_pos.0;
    let dz = receiver_pos.2 - source_pos.2;
    mc_rules::mth::atan2(dx, -dz) as f32
}

/// `Waypoint.Icon.cloneAndAssignStyle` (`Waypoint`): the team colour
/// stands in when the icon has none.
fn assigned_icon(icon: &WaypointIcon, team: Option<i32>) -> WaypointIcon {
    WaypointIcon { style: icon.style.clone(), color: icon.color.or(team) }
}

/// `LivingEntity.makeWaypointConnectionWith` (`LivingEntity`).
fn make_connection(world: &dyn WaypointWorld, receiver_eid: i32, source: &WaypointSource) -> Option<Connection> {
    let receiver = world.actor(receiver_eid)?;
    let src = world.actor(source.eid)?;
    if src.first_tick || ignores(world, source.eid, &src, receiver_eid, &receiver) {
        return None;
    }
    let icon = assigned_icon(&source.icon, src.team_rgb);
    let block = block_of(src.pos);
    let chunk = chunk_of(block);
    let kind = if really_far(&src, &receiver) {
        Kind::Azimuth { last: azimuth_pos(src.pos, receiver.pos) }
    } else if !chunk_visible(&receiver, chunk) {
        Kind::Chunk { last: chunk }
    } else {
        Kind::Block { last: block }
    };
    Some(Connection { receiver: receiver_eid, source: source.eid, uuid: source.uuid, icon, kind })
}

#[inline]
fn make_kind(
    receiver: &Actor<'_>,
    src: &SourceInfo,
    d2_opt: &mut Option<f32>,
    dist_opt: Option<f32>,
) -> Kind {
    if really_far_cached(d2_opt, dist_opt, src.pos, receiver.pos) {
        Kind::Azimuth { last: azimuth_pos(src.pos, receiver.pos) }
    } else if !chunk_visible(receiver, src.chunk) {
        Kind::Chunk { last: src.chunk }
    } else {
        Kind::Block { last: src.block }
    }
}

fn try_make_conn<W: WaypointBackend>(
    world: &W,
    receiver_eid: i32,
    recv: &Actor<'_>,
    recv_hidden: Option<&rustc_hash::FxHashSet<i32>>,
    source: &WaypointSource,
    source_idx: usize,
) -> Option<Connection> {
    let mut idx = source_idx as u32;
    let src = world.source_info_at(&mut idx, source.eid)?;
    if src.first_tick {
        return None;
    }
    let (ignored, mut d2_opt, dist_opt) = ignores_source(world, source.eid, &src, receiver_eid, recv, recv_hidden);
    if ignored {
        return None;
    }
    let icon = assigned_icon(&source.icon, src.team_rgb);
    let kind = make_kind(recv, &src, &mut d2_opt, dist_opt);
    Some(Connection { receiver: receiver_eid, source: source.eid, uuid: source.uuid, icon, kind })
}

/// The packet of one connection state: `addWaypointAzimuth`/`…Position`/`…Chunk`
/// (or their `update…` forms) of `ClientboundTrackedWaypointPacket`.
fn packet(op: Operation, c: &Connection) -> TrackedWaypoint {
    match c.kind {
        Kind::Azimuth { last } => TrackedWaypoint::azimuth(op, c.uuid, c.icon.clone(), last),
        Kind::Block { last } => TrackedWaypoint::position(op, c.uuid, c.icon.clone(), last),
        Kind::Chunk { last } => TrackedWaypoint {
            operation: op,
            uuid: c.uuid,
            icon: c.icon.clone(),
            kind: WaypointKind::Chunk { x: last.0, z: last.1 },
        },
    }
}

/// Borrowed zero-allocation packet view of one connection state.
#[inline]
fn packet_ref(op: Operation, c: &Connection) -> TrackedWaypointRef<'_> {
    let kind = match c.kind {
        Kind::Azimuth { last } => WaypointKind::Azimuth { angle: last },
        Kind::Block { last } => WaypointKind::Position { x: last.0, y: last.1, z: last.2 },
        Kind::Chunk { last } => WaypointKind::Chunk { x: last.0, z: last.1 },
    };
    TrackedWaypointRef::new(op, c.uuid, &c.icon, kind)
}

/// Internal packet sink allowing the hot server path (`on_move`) to encode
/// directly onto a captured `&ConnHandle` via [`TrackedWaypointRef`] without
/// cloning `WaypointIcon::style` or hashing `receiver`, while keeping [`Outbox`]
/// intact for tests and `parity-probe`.
trait WaypointSink {
    fn send_conn(&mut self, receiver: i32, op: Operation, c: &Connection);
    fn send_remove(&mut self, receiver: i32, uuid: Uuid);
}

impl WaypointSink for Outbox<'_> {
    #[inline]
    fn send_conn(&mut self, receiver: i32, op: Operation, c: &Connection) {
        self(receiver, packet(op, c));
    }

    #[inline]
    fn send_remove(&mut self, receiver: i32, uuid: Uuid) {
        self(receiver, TrackedWaypoint::remove(uuid));
    }
}

struct DirectConnSink<'a> {
    receiver: i32,
    conn: &'a beichen_net::ConnHandle,
}

impl WaypointSink for DirectConnSink<'_> {
    #[inline]
    fn send_conn(&mut self, receiver: i32, op: Operation, c: &Connection) {
        debug_assert_eq!(receiver, self.receiver);
        let pkt = packet_ref(op, c);
        self.conn.send(TrackedWaypointRef::ID, &pkt);
    }

    #[inline]
    fn send_remove(&mut self, receiver: i32, uuid: Uuid) {
        debug_assert_eq!(receiver, self.receiver);
        let pkt = TrackedWaypointRef::remove(uuid);
        self.conn.send(TrackedWaypointRef::ID, &pkt);
    }
}

trait WaypointManagerExt {
    fn source_index(&self, eid: i32) -> Option<usize>;
    fn create_at(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, receiver: i32, index: usize);
    #[allow(clippy::too_many_arguments)]
    fn update_row_fast<W: WaypointBackend, S: WaypointSink + ?Sized>(
        world: &W,
        sources: &[WaypointSource],
        sink: &mut S,
        receiver: i32,
        recv: Option<&Actor<'_>>,
        recv_hidden: Option<&rustc_hash::FxHashSet<i32>>,
        rows: &mut ReceiverRows,
        at: usize,
    ) -> bool;
    fn track_source(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, source: WaypointSource);
    fn untrack_source(&mut self, out: &mut Outbox<'_>, eid: i32);
    fn add_player(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32);
    fn remove_player(&mut self, out: &mut Outbox<'_>, eid: i32);
    fn update_player(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32);
    fn update_player_impl<W: WaypointBackend, S: WaypointSink + ?Sized>(&mut self, world: &W, sink: &mut S, eid: i32);
    fn update_player_with_recv<W: WaypointBackend, S: WaypointSink + ?Sized>(
        &mut self,
        world: &W,
        sink: &mut S,
        eid: i32,
        recv_info: Option<ReceiverInfo<'_>>,
    );
    fn remake_connections(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32);
    fn break_all(&mut self, out: &mut Outbox<'_>);
}

impl WaypointManagerExt for WaypointManager {
    fn source_index(&self, eid: i32) -> Option<usize> {
        self.source_idx_of(eid)
    }

    /// `ServerWaypointManager.createConnection` for the source at
    /// `index`: a TRACK when a connection is made, and an UNTRACK when an old
    /// one is dropped and none is made.
    fn create_at(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, receiver: i32, index: usize) {
        if receiver == self.sources[index].eid || !world.locator_bar() {
            return;
        }
        let uuid = self.sources[index].uuid;
        match make_connection(world, receiver, &self.sources[index]) {
            Some(conn) => {
                out(receiver, packet(Operation::Track, &conn));
                self.rows.entry(receiver).or_default().upsert_with_idx(conn, index as u32);
            }
            None => {
                if let Some(rows) = self.rows.get_mut(&receiver) {
                    if let Some(at) = rows.position(uuid) {
                        rows.remove_at(at);
                        out(receiver, TrackedWaypoint::remove(uuid));
                    }
                }
            }
        }
    }

    /// `ServerWaypointManager.updateConnection` for row `at` of
    /// `receiver`. Returns whether the row is still there. The locator gate is
    /// the caller's (`update_player`), so it is not read per row.
    #[inline]
    fn update_row_fast<W: WaypointBackend, S: WaypointSink + ?Sized>(
        world: &W,
        sources: &[WaypointSource],
        sink: &mut S,
        receiver: i32,
        recv: Option<&Actor<'_>>,
        recv_hidden: Option<&rustc_hash::FxHashSet<i32>>,
        rows: &mut ReceiverRows,
        at: usize,
    ) -> bool {
        let (source, kind, mut src_idx) = {
            let Some(h) = rows.hot.get(at) else { return false };
            (h.source, h.kind, h.source_idx)
        };
        if let Some(recv) = recv {
            let src_opt = world.source_info_at(&mut src_idx, source);
            if rows.hot[at].source_idx != src_idx {
                rows.hot[at].source_idx = src_idx;
            }
            if let Some(src) = src_opt {
                let (ignored, mut d2_opt, dist_opt) = ignores_source(world, source, &src, receiver, recv, recv_hidden);
                if !ignored {
                    match kind {
                        Kind::Azimuth { last } => {
                            if really_far_cached(&mut d2_opt, dist_opt, src.pos, recv.pos)
                                && !chunk_visible(recv, src.chunk)
                            {
                                let current = azimuth_pos(src.pos, recv.pos);
                                if (current - last).abs() > AZIMUTH_STEP {
                                    rows.set_kind(at, Kind::Azimuth { last: current });
                                    sink.send_conn(receiver, Operation::Update, &rows.list[at]);
                                }
                                return true;
                            }
                        }
                        Kind::Block { last } => {
                            let diff = manhattan(last, src.block);
                            if diff <= 1 {
                                if diff > 0 {
                                    rows.set_kind(at, Kind::Block { last: src.block });
                                    sink.send_conn(receiver, Operation::Update, &rows.list[at]);
                                }
                                return true;
                            }
                        }
                        Kind::Chunk { last } => {
                            let diff = chessboard(last, src.chunk);
                            if diff <= 1 && !chunk_visible(recv, last) {
                                if diff > 0 {
                                    rows.set_kind(at, Kind::Chunk { last: src.chunk });
                                    sink.send_conn(receiver, Operation::Update, &rows.list[at]);
                                }
                                return true;
                            }
                        }
                    }
                }
                if !src.first_tick && !ignored {
                    if src.team_rgb.is_none() && (src.trust_row_icon || rows.list[at].icon.color.is_none()) {
                        let new_kind = make_kind(recv, &src, &mut d2_opt, dist_opt);
                        rows.set_kind(at, new_kind);
                        sink.send_conn(receiver, Operation::Track, &rows.list[at]);
                        return true;
                    }
                    let s_opt = sources
                        .get(src_idx as usize)
                        .filter(|s| s.eid == source)
                        .or_else(|| sources.iter().find(|s| s.eid == source));
                    if let Some(s) = s_opt {
                        rows.list[at].icon = assigned_icon(&s.icon, src.team_rgb);
                        let new_kind = make_kind(recv, &src, &mut d2_opt, dist_opt);
                        rows.set_kind(at, new_kind);
                        sink.send_conn(receiver, Operation::Track, &rows.list[at]);
                        return true;
                    }
                }
            }
        }
        let uuid = rows.list[at].uuid;
        rows.remove_at(at);
        sink.send_remove(receiver, uuid);
        false
    }

    /// `ServerWaypointManager.trackWaypoint` ( of the manager's own
    /// tracking): the transmitter joins the set, then every receiver gets a
    /// connection to it.
    fn track_source(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, source: WaypointSource) {
        let eid = source.eid;
        if self.source_by_eid.len() != self.sources.len() {
            self.rebuild_source_index();
        }
        let j = match self.source_by_eid.get(&eid).copied() {
            Some(j) => {
                self.sources[j] = source;
                j
            }
            None => {
                let j = self.sources.len();
                self.sources.push(source);
                self.source_by_eid.insert(eid, j);
                j
            }
        };
        self.snaps_valid = false;
        for r in 0..self.receivers.len() {
            let receiver = self.receivers[r];
            self.create_at(world, out, receiver, j);
        }
    }

    /// `ServerWaypointManager.untrackWaypoint`: every receiver's
    /// connection to the transmitter is disconnected, then the transmitter leaves
    /// the set.
    fn untrack_source(&mut self, out: &mut Outbox<'_>, eid: i32) {
        let Some(j) = self.source_index(eid) else { return };
        let uuid = self.sources[j].uuid;
        let j_u32 = j as u32;
        for (&receiver, rows) in self.rows.iter_mut() {
            if let Some(at) = rows.position(uuid) {
                rows.remove_at(at);
                out(receiver, TrackedWaypoint::remove(uuid));
            }
            for h in &mut rows.hot {
                if h.source_idx != u32::MAX && h.source_idx > j_u32 {
                    h.source_idx -= 1;
                }
            }
        }
        self.sources.remove(j);
        self.rebuild_source_index();
        self.snaps_valid = false;
    }

    /// `ServerWaypointManager.addPlayer`: the player becomes a
    /// receiver and gets a connection to every transmitter; a transmitting
    /// player is then tracked.
    fn add_player(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32) {
        if !self.receivers.contains(&eid) {
            self.receivers.push(eid);
        }
        for j in 0..self.sources.len() {
            self.create_at(world, out, eid, j);
        }
        let Some(actor) = world.actor(eid) else { return };
        if actor.transmit_range > 0.0 {
            self.track_source(world, out, WaypointSource { eid, uuid: actor.uuid, icon: actor.icon.clone() });
        }
    }

    /// `ServerWaypointManager.removePlayer`: the player's own rows
    /// are disconnected, then the player is untracked as a transmitter.
    fn remove_player(&mut self, out: &mut Outbox<'_>, eid: i32) {
        if let Some(rows) = self.rows.remove(&eid) {
            for c in rows.iter() {
                out(eid, TrackedWaypoint::remove(c.uuid));
            }
        }
        self.untrack_source(out, eid);
        self.receivers.retain(|r| *r != eid);
    }

    /// `ServerWaypointManager.updatePlayer`: every existing row of
    /// the receiver is updated or re-made, then every transmitter it has no row
    /// for is tried.
    fn update_player(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32) {
        self.update_player_impl(&world, out, eid);
    }

    fn update_player_impl<W: WaypointBackend, S: WaypointSink + ?Sized>(&mut self, world: &W, sink: &mut S, eid: i32) {
        if !world.locator_bar() {
            return;
        }
        let recv_info = world.receiver_info(eid);
        self.update_player_with_recv(world, sink, eid, recv_info);
    }

    fn update_player_with_recv<W: WaypointBackend, S: WaypointSink + ?Sized>(
        &mut self,
        world: &W,
        sink: &mut S,
        eid: i32,
        recv_info: Option<ReceiverInfo<'_>>,
    ) {
        if self.source_by_eid.len() != self.sources.len() {
            self.rebuild_source_index();
        }
        update_player_fields(
            &self.sources,
            &self.source_by_eid,
            &mut self.rows,
            world,
            sink,
            eid,
            recv_info,
        );
    }

    /// `ServerWaypointManager.remakeConnections`: every receiver's
    /// connection to one transmitter is re-made.
    fn remake_connections(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32) {
        let Some(j) = self.source_index(eid) else { return };
        for r in 0..self.receivers.len() {
            let receiver = self.receivers[r];
            self.create_at(world, out, receiver, j);
        }
    }

    /// `ServerWaypointManager.breakAllConnections`.
    fn break_all(&mut self, out: &mut Outbox<'_>) {
        for (receiver, rows) in std::mem::take(&mut self.rows) {
            for c in rows.iter() {
                out(receiver, TrackedWaypoint::remove(c.uuid));
            }
        }
    }
}

#[cold]
#[inline(never)]
fn check_hidden_cold<W: WaypointBackend>(
    world: &W,
    eid: i32,
    source: i32,
    recv_hidden: Option<&rustc_hash::FxHashSet<i32>>,
) -> bool {
    world.hides(eid, source, recv_hidden)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn update_row_cold<W: WaypointBackend, S: WaypointSink + ?Sized>(
    world: &W,
    sources: &[WaypointSource],
    sink: &mut S,
    receiver: i32,
    recv: &Actor<'_>,
    recv_hidden: Option<&rustc_hash::FxHashSet<i32>>,
    rows: &mut ReceiverRows,
    at: usize,
) -> bool {
    WaypointManager::update_row_fast(world, sources, sink, receiver, Some(recv), recv_hidden, rows, at)
}

#[cold]
#[inline(never)]
fn emit_kind_update<S: WaypointSink + ?Sized>(
    sink: &mut S,
    receiver: i32,
    rows: &mut ReceiverRows,
    at: usize,
    kind: Kind,
) {
    rows.set_kind(at, kind);
    sink.send_conn(receiver, Operation::Update, &rows.list[at]);
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn fill_missing_sources<W: WaypointBackend, S: WaypointSink + ?Sized>(
    sources: &[WaypointSource],
    rows: &mut ReceiverRows,
    world: &W,
    sink: &mut S,
    eid: i32,
    recv: &Actor<'_>,
    recv_hidden: Option<&rustc_hash::FxHashSet<i32>>,
) {
    for (idx, s) in sources.iter().enumerate() {
        if s.eid == eid || rows.contains(s.uuid) {
            continue;
        }
        if let Some(conn) = try_make_conn(world, eid, recv, recv_hidden, s, idx) {
            sink.send_conn(eid, Operation::Track, &conn);
            rows.upsert_with_idx(conn, idx as u32);
        }
    }
}

#[inline(always)]
fn view_contains_inner(view: Option<TrackingView>, chunk: (i32, i32)) -> bool {
    match view {
        Some(v) => v.contains_inner(chunk.0, chunk.1),
        None => false,
    }
}

/// Register-hoisted, zero-copy hot path for `on_move`: iterates `rows.hot`
/// (24 B/row) and reads `&snaps[h.source_idx]` directly in place (64 B/source)
/// with all broken/remake/non-player/emission branches outlined as `#[cold]`.
#[allow(clippy::too_many_arguments)]
fn update_player_cached<W: WaypointBackend, S: WaypointSink + ?Sized>(
    sources: &[WaypointSource],
    source_by_eid: &rustc_hash::FxHashMap<i32, usize>,
    snaps: &[TransmitterSnap],
    rows_map: &mut std::collections::BTreeMap<i32, ReceiverRows>,
    world: &W,
    sink: &mut S,
    eid: i32,
    recv_info: ReceiverInfo<'_>,
) {
    let recv = &recv_info.actor;
    let recv_hidden = recv_info.hidden;
    let recv_pos = recv.pos;
    let recv_range = recv.receive_range;
    let recv_spectator = recv.spectator;
    let recv_view = recv.view;
    let may_hide = recv_hidden.is_none_or(|h| !h.is_empty());

    if let Some(rows) = rows_map.get_mut(&eid) {
        if rows.hot.len() != rows.list.len() {
            rows.ensure_hot(source_by_eid);
        }
        let mut at = 0;
        while at < rows.hot.len() {
            let h = rows.hot[at];
            if let Some(s) = snaps.get(h.source_idx as usize) {
                if s.eid == h.source && s.is_player && s.present {
                    let hidden = may_hide && check_hidden_cold(world, eid, h.source, recv_hidden);
                    if !hidden {
                        let (ignored, d2) = if recv_spectator {
                            (false, -1.0_f32)
                        } else if !s.spectator {
                            let broadcast = s.transmit_range.min(recv_range);
                            let d2 = dist_sq(s.pos, recv_pos);
                            let ig = if broadcast <= 0.0 && d2 >= 0.0 {
                                true
                            } else if d2 < 1.0e12 && broadcast >= 1.0e7 {
                                false
                            } else {
                                (d2.sqrt() as f64) >= broadcast
                            };
                            (ig, d2)
                        } else {
                            (true, -1.0_f32)
                        };
                        if !ignored {
                            match h.kind {
                                Kind::Block { last } => {
                                    let diff = manhattan(last, s.block);
                                    if diff == 0 {
                                        at += 1;
                                        continue;
                                    }
                                    if diff == 1 {
                                        emit_kind_update(sink, eid, rows, at, Kind::Block { last: s.block });
                                        at += 1;
                                        continue;
                                    }
                                }
                                Kind::Chunk { last } => {
                                    let diff = chessboard(last, s.chunk);
                                    if diff <= 1 && !view_contains_inner(recv_view, last) {
                                        if diff > 0 {
                                            emit_kind_update(sink, eid, rows, at, Kind::Chunk { last: s.chunk });
                                        }
                                        at += 1;
                                        continue;
                                    }
                                }
                                Kind::Azimuth { last } => {
                                    let far = if d2 >= 0.0 {
                                        is_really_far_d2(d2)
                                    } else {
                                        is_really_far_d2(dist_sq(s.pos, recv_pos))
                                    };
                                    if far && !view_contains_inner(recv_view, s.chunk) {
                                        let current = azimuth_pos(s.pos, recv_pos);
                                        if (current - last).abs() > AZIMUTH_STEP {
                                            emit_kind_update(sink, eid, rows, at, Kind::Azimuth { last: current });
                                        }
                                        at += 1;
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if update_row_cold(world, sources, sink, eid, recv, recv_hidden, rows, at) {
                at += 1;
            }
        }
        let n_sources = sources.len();
        if n_sources == 0 {
            return;
        }
        let row_len = rows.hot.len();
        let has_self = if source_by_eid.len() == n_sources {
            source_by_eid.contains_key(&eid)
        } else {
            sources.iter().any(|s| s.eid == eid)
        };
        if row_len == n_sources || (row_len + 1 == n_sources && has_self) {
            return;
        }
        fill_missing_sources(sources, rows, world, sink, eid, recv, recv_hidden);
    } else {
        let n_sources = sources.len();
        if n_sources == 0 {
            return;
        }
        let mut new_rows: Option<ReceiverRows> = None;
        for (idx, s) in sources.iter().enumerate() {
            if s.eid == eid {
                continue;
            }
            if let Some(conn) = try_make_conn(world, eid, recv, recv_hidden, s, idx) {
                sink.send_conn(eid, Operation::Track, &conn);
                new_rows.get_or_insert_with(ReceiverRows::default).upsert_with_idx(conn, idx as u32);
            }
        }
        if let Some(rows) = new_rows {
            rows_map.insert(eid, rows);
        }
    }
}

/// Core receiver update over disjoint `WaypointManager` fields, allowing
/// `on_move` to borrow `manager.snaps` immutably inside `CachedServerWorld`
/// while mutating `manager.rows` in place with zero allocations.
fn update_player_fields<W: WaypointBackend, S: WaypointSink + ?Sized>(
    sources: &[WaypointSource],
    source_by_eid: &rustc_hash::FxHashMap<i32, usize>,
    rows_map: &mut std::collections::BTreeMap<i32, ReceiverRows>,
    world: &W,
    sink: &mut S,
    eid: i32,
    recv_info: Option<ReceiverInfo<'_>>,
) {
    let recv = recv_info.as_ref().map(|r| &r.actor);
    let recv_hidden = recv_info.as_ref().and_then(|r| r.hidden);
    if let Some(rows) = rows_map.get_mut(&eid) {
        rows.ensure_hot(source_by_eid);
        let mut at = 0;
        while at < rows.len() {
            if WaypointManager::update_row_fast(world, sources, sink, eid, recv, recv_hidden, rows, at) {
                at += 1;
            }
        }
        let n_sources = sources.len();
        if n_sources == 0 {
            return;
        }
        let Some(recv) = recv else { return };
        let row_len = rows.len();
        let has_self = if source_by_eid.len() == n_sources {
            source_by_eid.contains_key(&eid)
        } else {
            sources.iter().any(|s| s.eid == eid)
        };
        if row_len == n_sources || (row_len + 1 == n_sources && has_self) {
            return;
        }
        for (idx, s) in sources.iter().enumerate() {
            if s.eid == eid || rows.contains(s.uuid) {
                continue;
            }
            if let Some(conn) = try_make_conn(world, eid, recv, recv_hidden, s, idx) {
                sink.send_conn(eid, Operation::Track, &conn);
                rows.upsert_with_idx(conn, idx as u32);
            }
        }
    } else {
        let n_sources = sources.len();
        if n_sources == 0 {
            return;
        }
        let Some(recv) = recv else { return };
        let mut new_rows: Option<ReceiverRows> = None;
        for (idx, s) in sources.iter().enumerate() {
            if s.eid == eid {
                continue;
            }
            if let Some(conn) = try_make_conn(world, eid, recv, recv_hidden, s, idx) {
                sink.send_conn(eid, Operation::Track, &conn);
                new_rows.get_or_insert_with(ReceiverRows::default).upsert_with_idx(conn, idx as u32);
            }
        }
        if let Some(rows) = new_rows {
            rows_map.insert(eid, rows);
        }
    }
}

/// `ServerLevel.onTrackingStart` (`ServerLevel`): a player that
/// receives waypoints joins the level's receivers.
pub fn tracking_start(m: &mut WaypointManager, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32) {
    if world.actor(eid).is_some_and(|a| a.receive_range > 0.0) {
        m.add_player(world, out, eid);
    }
}

/// `ServerLevel.onTrackingEnd` (`ServerLevel`).
pub fn tracking_end(m: &mut WaypointManager, out: &mut Outbox<'_>, eid: i32) {
    m.remove_player(out, eid);
}

/// `ServerChunkCache.move` (`ServerChunkCache`): a moved receiver
/// re-evaluates its own row.
pub fn moved(m: &mut WaypointManager, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32) {
    if !world.locator_bar() {
        return;
    }
    if let Some(actor) = world.actor(eid) {
        if actor.receive_range > 0.0 {
            m.update_player_with_recv(&world, out, eid, Some(ReceiverInfo { actor, hidden: None }));
        }
    }
}

/// `LivingEntity.onAttributeUpdated` for `waypoint_transmit_range`
/// (`LivingEntity`): a positive range tracks the transmitter with
/// its current icon, zero untracks it.
pub fn transmit_changed(m: &mut WaypointManager, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32) {
    let Some(actor) = world.actor(eid) else { return };
    if actor.transmit_range > 0.0 {
        m.track_source(world, out, WaypointSource { eid, uuid: actor.uuid, icon: actor.icon.clone() });
    } else {
        m.untrack_source(out, eid);
    }
}

/// `ServerPlayer.onAttributeUpdated` for `waypoint_receive_range`
/// (`ServerPlayer`): a positive range adds the receiver, zero
/// removes it.
pub fn receive_changed(m: &mut WaypointManager, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32) {
    if world.actor(eid).is_some_and(|a| a.receive_range > 0.0) {
        m.add_player(world, out, eid);
    } else {
        m.remove_player(out, eid);
    }
}

/// `MinecraftServer.onGameRuleChanged` for `locator_bar` (`MinecraftServer`):
/// on, every player of the level is updated; off, every connection is broken.
pub fn locator_changed(m: &mut WaypointManager, world: &dyn WaypointWorld, out: &mut Outbox<'_>, players: &[i32], enabled: bool) {
    if enabled {
        for eid in players {
            m.update_player(world, out, *eid);
        }
    } else {
        m.break_all(out);
    }
}

/// `WaypointCommand.mutateIcon` (`WaypointCommand`): the transmitter
/// is untracked and tracked again with the edited icon, so every receiver gets
/// an UNTRACK and a TRACK.
pub fn modify_icon(m: &mut WaypointManager, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32, icon: WaypointIcon) {
    let Some(actor) = world.actor(eid) else { return };
    m.untrack_source(out, eid);
    m.track_source(world, out, WaypointSource { eid, uuid: actor.uuid, icon });
}

/// The server's view of its entities, read in place.
struct ServerWorld<'a> {
    server: &'a beichen_state::ServerState,
}

/// `LivingEntity.locatorBarIcon` of a non-player entity: `Waypoint.Icon.NULL`. Only
/// players are added as transmitters by their icon (`add_player`), so it is never read.
static NULL_ICON: LazyLock<WaypointIcon> = LazyLock::new(WaypointIcon::null);

fn actor_of(server: &beichen_state::ServerState, eid: i32) -> Option<Actor<'_>> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(Actor {
            uuid: p.identity.uuid,
            pos: (p.pos.x, p.pos.y, p.pos.z),
            transmit_range: p.attributes.value_of_now(&attributes::WAYPOINT_TRANSMIT_RANGE),
            receive_range: p.attributes.value_of_now(&attributes::WAYPOINT_RECEIVE_RANGE),
            spectator: p.gamemode == 3,
            first_tick: p.first_tick,
            view: Some(p.view),
            icon: &p.locator_icon,
            team_rgb: None,
        });
    }
    let e = server.entity_of(eid)?;
    Some(Actor {
        uuid: e.uuid,
        pos: (e.pos.x, e.pos.y, e.pos.z),
        // A transmitting entity is a waypoint only once it has been tracked
        // explicitly (`/waypoint modify`); it can receive nothing.
        transmit_range: 6.0E7,
        receive_range: 0.0,
        spectator: false,
        first_tick: e.first_tick,
        view: None,
        icon: &NULL_ICON,
        team_rgb: None,
    })
}

fn passengers_contain(server: &beichen_state::ServerState, source: i32, receiver: i32, depth: u32) -> bool {
    if depth > 64 {
        return false;
    }
    let Some(e) = server.entity_of(source) else { return false };
    e.passengers.iter().any(|&p| p == receiver || passengers_contain(server, p, receiver, depth + 1))
}

impl WaypointWorld for ServerWorld<'_> {
    fn actor(&self, eid: i32) -> Option<Actor<'_>> {
        actor_of(self.server, eid)
    }

    fn locator_bar(&self) -> bool {
        beichen_world::gamerules::get_bool(&self.server.core().gamerules, "locator_bar")
    }

    fn has_indirect_passenger(&self, source: i32, receiver: i32) -> bool {
        passengers_contain(self.server, source, receiver, 0)
    }

    fn hides(&self, receiver: i32, source: i32) -> bool {
        self.server.players().players.get(&receiver).is_some_and(|p| p.hides_entity(source))
    }
}

#[inline]
fn receiver_info_of(server: &beichen_state::ServerState, eid: i32) -> Option<ReceiverInfo<'_>> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(ReceiverInfo {
            actor: Actor {
                uuid: p.identity.uuid,
                pos: (p.pos.x, p.pos.y, p.pos.z),
                transmit_range: 0.0,
                receive_range: p.attributes.value_of_now(&attributes::WAYPOINT_RECEIVE_RANGE),
                spectator: p.gamemode == 3,
                first_tick: p.first_tick,
                view: Some(p.view),
                icon: &p.locator_icon,
                team_rgb: None,
            },
            hidden: Some(&p.hidden_entities),
        });
    }
    actor_of(server, eid).map(|actor| ReceiverInfo { actor, hidden: None })
}

impl WaypointBackend for ServerWorld<'_> {
    #[inline]
    fn locator_bar(&self) -> bool {
        beichen_world::gamerules::get_bool(&self.server.core().gamerules, "locator_bar")
    }

    #[inline]
    fn receiver_info(&self, eid: i32) -> Option<ReceiverInfo<'_>> {
        receiver_info_of(self.server, eid)
    }

    #[inline]
    fn source_info(&self, eid: i32) -> Option<SourceInfo> {
        if let Some(p) = self.server.players().players.get(&eid) {
            let pos = (p.pos.x, p.pos.y, p.pos.z);
            let block = block_of(pos);
            return Some(SourceInfo {
                pos,
                block,
                chunk: chunk_of(block),
                transmit_range: p.attributes.value_of_now(&attributes::WAYPOINT_TRANSMIT_RANGE),
                spectator: p.gamemode == 3,
                first_tick: p.first_tick,
                team_rgb: None,
                has_passengers: false,
                trust_row_icon: true,
            });
        }
        let e = self.server.entity_of(eid)?;
        let pos = (e.pos.x, e.pos.y, e.pos.z);
        let block = block_of(pos);
        Some(SourceInfo {
            pos,
            block,
            chunk: chunk_of(block),
            transmit_range: 6.0E7,
            spectator: false,
            first_tick: e.first_tick,
            team_rgb: None,
            has_passengers: !e.passengers.is_empty(),
            trust_row_icon: true,
        })
    }

    #[inline]
    fn hides(&self, receiver: i32, source: i32, recv_hidden: Option<&rustc_hash::FxHashSet<i32>>) -> bool {
        match recv_hidden {
            Some(hidden) => !hidden.is_empty() && hidden.contains(&source),
            None => self.server.players().players.get(&receiver).is_some_and(|p| p.hides_entity(source)),
        }
    }

    #[inline]
    fn has_indirect_passenger(&self, source: i32, receiver: i32, has_passengers: bool) -> bool {
        has_passengers && passengers_contain(self.server, source, receiver, 0)
    }
}

/// Hot-path `WaypointBackend` for `on_move`: serves player transmitters out of
/// the dense L1-resident `snaps` slice (zero `FxHashMap` probes, zero scattered
/// `Player`/`AttributeMap` cache misses, zero per-row `floor()`), while falling
/// through to live `ServerWorld::source_info` for non-player entity sources.
struct CachedServerWorld<'a> {
    server: &'a beichen_state::ServerState,
    snaps: &'a [TransmitterSnap],
    source_by_eid: &'a rustc_hash::FxHashMap<i32, usize>,
}

impl WaypointBackend for CachedServerWorld<'_> {
    #[inline]
    fn locator_bar(&self) -> bool {
        beichen_world::gamerules::get_bool(&self.server.core().gamerules, "locator_bar")
    }

    #[inline]
    fn receiver_info(&self, eid: i32) -> Option<ReceiverInfo<'_>> {
        receiver_info_of(self.server, eid)
    }

    #[inline]
    fn source_info(&self, eid: i32) -> Option<SourceInfo> {
        let mut idx = u32::MAX;
        self.source_info_at(&mut idx, eid)
    }

    #[inline(always)]
    fn source_info_at(&self, source_idx: &mut u32, eid: i32) -> Option<SourceInfo> {
        let idx = *source_idx as usize;
        let snap = match self.snaps.get(idx) {
            Some(s) if s.eid == eid => Some(s),
            _ => match self.source_by_eid.get(&eid) {
                Some(&new_idx) => {
                    *source_idx = new_idx as u32;
                    self.snaps.get(new_idx)
                }
                None => None,
            },
        };
        if let Some(s) = snap {
            if s.is_player {
                return s.present.then_some(SourceInfo {
                    pos: s.pos,
                    block: s.block,
                    chunk: s.chunk,
                    transmit_range: s.transmit_range,
                    spectator: s.spectator,
                    first_tick: s.first_tick,
                    team_rgb: None,
                    has_passengers: false,
                    trust_row_icon: true,
                });
            }
        }
        ServerWorld { server: self.server }.source_info(eid)
    }

    #[inline]
    fn hides(&self, receiver: i32, source: i32, recv_hidden: Option<&rustc_hash::FxHashSet<i32>>) -> bool {
        match recv_hidden {
            Some(hidden) => !hidden.is_empty() && hidden.contains(&source),
            None => self.server.players().players.get(&receiver).is_some_and(|p| p.hides_entity(source)),
        }
    }

    #[inline]
    fn has_indirect_passenger(&self, source: i32, receiver: i32, has_passengers: bool) -> bool {
        has_passengers && passengers_contain(self.server, source, receiver, 0)
    }
}

/// Ensure `manager.snaps` and `manager.source_by_eid` are synchronized with
/// `server.players.players`. Runs in O(sources) only when invalidated; steady-
/// state `on_move` calls pay a single `bool` check.
#[inline]
fn ensure_snaps(manager: &mut WaypointManager, server: &beichen_state::ServerState) {
    if manager.source_by_eid.len() != manager.sources.len() {
        manager.rebuild_source_index();
    }
    if !manager.snaps_valid || manager.snaps.len() != manager.sources.len() {
        let players = &server.players.players;
        manager.snaps.clear();
        manager.snaps.reserve(manager.sources.len());
        for s in &manager.sources {
            if let Some(p) = players.get(&s.eid) {
                manager.snaps.push(TransmitterSnap::from_player_fields(
                    s.eid,
                    (p.pos.x, p.pos.y, p.pos.z),
                    p.attributes.value_of_now(&attributes::WAYPOINT_TRANSMIT_RANGE),
                    p.gamemode == 3,
                    p.first_tick,
                ));
            } else {
                manager.snaps.push(TransmitterSnap::non_player(s.eid));
            }
        }
        manager.snaps_valid = true;
    }
    #[cfg(debug_assertions)]
    verify_snaps_against_live(manager, server);
}

#[cfg(debug_assertions)]
fn verify_snaps_against_live(manager: &WaypointManager, server: &beichen_state::ServerState) {
    debug_assert_eq!(manager.snaps.len(), manager.sources.len());
    debug_assert_eq!(manager.source_by_eid.len(), manager.sources.len());
    let players = &server.players.players;
    for (i, (s, snap)) in manager.sources.iter().zip(manager.snaps.iter()).enumerate() {
        debug_assert_eq!(snap.eid, s.eid);
        debug_assert_eq!(manager.source_by_eid.get(&s.eid), Some(&i));
        match players.get(&s.eid) {
            Some(p) => {
                let live = TransmitterSnap::from_player_fields(
                    s.eid,
                    (p.pos.x, p.pos.y, p.pos.z),
                    p.attributes.value_of_now(&attributes::WAYPOINT_TRANSMIT_RANGE),
                    p.gamemode == 3,
                    p.first_tick,
                );
                let eq = snap.is_player
                    && snap.present
                    && snap.pos.0.to_bits() == live.pos.0.to_bits()
                    && snap.pos.1.to_bits() == live.pos.1.to_bits()
                    && snap.pos.2.to_bits() == live.pos.2.to_bits()
                    && snap.transmit_range.to_bits() == live.transmit_range.to_bits()
                    && snap.block == live.block
                    && snap.chunk == live.chunk
                    && snap.spectator == live.spectator
                    && snap.first_tick == live.first_tick;
                debug_assert!(
                    eq,
                    "stale TransmitterSnap for player eid={}: cached={snap:?}, live={live:?}",
                    s.eid
                );
            }
            None => {
                debug_assert!(
                    !snap.is_player,
                    "TransmitterSnap still marked is_player for missing player eid={}",
                    s.eid
                );
            }
        }
    }
}

/// Runs one manager operation for `level` with the server as its world. The
/// manager is taken out of the level while it runs, so its packets and the
/// entity reads never alias.
fn with_manager(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    op: impl FnOnce(&mut WaypointManager, &dyn WaypointWorld, &mut Outbox<'_>),
) {
    let mut manager = std::mem::take(server.waypoints_mut(level));
    {
        let world = ServerWorld { server };
        let players = &server.players().players;
        let mut out = |receiver: i32, packet: TrackedWaypoint| {
            if let Some(p) = players.get(&receiver) {
                p.conn.send(TrackedWaypoint::ID, &packet);
            }
        };
        op(&mut manager, &world, &mut out);
    }
    *server.waypoints_mut(level) = manager;
}

/// `ServerLevel.onTrackingStart` for a joining player (`ServerPlayer` constructor
/// → `PlayerList.placeNewPlayer`). A joining player is a first-tick source until
/// its first tick (`Entity.firstTick`).
pub fn on_join(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.first_tick = true;
    }
    let level = server.player_level(eid);
    with_manager(server, level, |m, world, out| tracking_start(m, world, out, eid));
}

/// `Player#hideEntity` / `showEntity` changed `viewer`'s pairs: its waypoint rows are re-evaluated, so a newly
/// hidden subject's connection is untracked and a shown one is tracked again.
pub fn hide_changed(server: &mut beichen_state::ServerState, viewer: i32) {
    let level = server.player_level(viewer);
    with_manager(server, level, |m, world, out| m.update_player(world, out, viewer));
}

/// `ServerLevel.onTrackingEnd` for a leaving player.
pub fn on_leave(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    with_manager(server, level, |m, _world, out| tracking_end(m, out, eid));
}

/// `Entity.removeAfterChangingDimensions` (`Entity`): the old
/// level's tracking ends and the new level's tracking starts.
pub fn on_dimension_change(server: &mut beichen_state::ServerState, eid: i32, from: LevelId, to: LevelId) {
    on_leave(server, eid, from);
    with_manager(server, to, |m, world, out| tracking_start(m, world, out, eid));
}

/// `ServerChunkCache.move` for a moved player.
pub fn on_move(server: &mut beichen_state::ServerState, eid: i32) {
    if !beichen_world::gamerules::get_bool(&server.core().gamerules, "locator_bar") {
        return;
    }
    let Some(p) = server.players.players.get(&eid) else { return };
    let receive_range = p.attributes.value_of_now(&attributes::WAYPOINT_RECEIVE_RANGE);
    if receive_range <= 0.0 {
        return;
    }
    let level = p.level;
    {
        let m = &server.worlds.levels[level.0 as usize].waypoints;
        if m.sources.is_empty() && m.rows.get(&eid).is_none_or(|r| r.len() == 0) {
            return;
        }
    }
    let mut manager = std::mem::take(&mut server.worlds.levels[level.0 as usize].waypoints);
    {
        // O(1) self-heal for the moving player itself using the `&Player` we
        // already hold (zero extra `players` HashMap lookup): guarantees that
        // any player moved via a direct field write cannot stay stale in `snaps`.
        if manager.snaps_valid && manager.snaps.len() == manager.sources.len() {
            if let Some(&idx) = manager.source_by_eid.get(&eid) {
                if let Some(slot) = manager.snaps.get_mut(idx) {
                    if slot.eid == eid && slot.is_player {
                        *slot = TransmitterSnap::from_player_fields(
                            eid,
                            (p.pos.x, p.pos.y, p.pos.z),
                            p.attributes.value_of_now(&attributes::WAYPOINT_TRANSMIT_RANGE),
                            p.gamemode == 3,
                            p.first_tick,
                        );
                    }
                }
            }
        }
        ensure_snaps(&mut manager, server);
        let recv_info = ReceiverInfo {
            actor: Actor {
                uuid: p.identity.uuid,
                pos: (p.pos.x, p.pos.y, p.pos.z),
                transmit_range: 0.0,
                receive_range,
                spectator: p.gamemode == 3,
                first_tick: p.first_tick,
                view: Some(p.view),
                icon: &p.locator_icon,
                team_rgb: None,
            },
            hidden: Some(&p.hidden_entities),
        };
        let mut sink = DirectConnSink { receiver: eid, conn: &p.conn };
        let world = CachedServerWorld {
            server,
            snaps: &manager.snaps,
            source_by_eid: &manager.source_by_eid,
        };
        update_player_cached(
            &manager.sources,
            &manager.source_by_eid,
            &manager.snaps,
            &mut manager.rows,
            &world,
            &mut sink,
            eid,
            recv_info,
        );
    }
    server.worlds.levels[level.0 as usize].waypoints = manager;
}

/// The crouch modifier id (`ServerPlayer.WAYPOINT_TRANSMIT_RANGE_CROUCH_MODIFIER`, `ServerPlayer`).
const CROUCH_MODIFIER: &str = "minecraft:waypoint_transmit_range_crouch";

/// `ServerPlayer.updatePlayerAttributes`'s crouch half (`ServerPlayer`): a crouching player's transmit
/// range is multiplied by 0 through `ADD_MULTIPLIED_TOTAL -1`.
fn crouch_modifier() -> attributes::AttributeModifier {
    attributes::AttributeModifier {
        id: CROUCH_MODIFIER.to_string(),
        amount: -1.0,
        operation: attributes::ModifierOp::AddMultipliedTotal,
    }
}

/// The per-tick waypoint half of a player, run from `Server::player_tick` before the attribute sync:
/// - the crouch modifier follows the sneak state (`ServerPlayer.updatePlayerAttributes`, `ServerPlayer`);
/// - every attribute changed since the last tick reaches its hook (`LivingEntity.refreshDirtyAttributes`,
///   `LivingEntity`): the receive range first (`ServerPlayer.onAttributeUpdated` handles it before its
///   `super` call, `ServerPlayer`), then the transmit range (`LivingEntity`). A helmet's
///   hide modifier arrives the same way, through the item modifiers;
/// - a team join or leave re-makes the player's connections as transmitter
///   (`ServerScoreboard.updatePlayerWaypoint`, `ServerScoreboard`).
pub fn tick_player(server: &mut beichen_state::ServerState, eid: i32) {
    const TRANSMIT_BIT: u64 = 1u64 << attributes::WAYPOINT_TRANSMIT_RANGE.index;
    let (receive, transmit, remake) = {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        if !p.attributes.is_all_materialized(TRANSMIT_BIT) {
            p.attributes.materialize_of(&attributes::WAYPOINT_TRANSMIT_RANGE);
        }
        let has_crouch = p
            .attributes
            .get_of(&attributes::WAYPOINT_TRANSMIT_RANGE)
            .and_then(|inst| inst.get_modifier(CROUCH_MODIFIER))
            .is_some_and(|m| m.amount == -1.0 && m.operation == attributes::ModifierOp::AddMultipliedTotal);
        if p.is_crouching() {
            if !has_crouch {
                p.attributes
                    .ensure(&attributes::WAYPOINT_TRANSMIT_RANGE)
                    .add_or_update_transient_modifier(crouch_modifier());
            }
        } else if p
            .attributes
            .get_of(&attributes::WAYPOINT_TRANSMIT_RANGE)
            .and_then(|inst| inst.get_modifier(CROUCH_MODIFIER))
            .is_some()
        {
            p.attributes
                .ensure(&attributes::WAYPOINT_TRANSMIT_RANGE)
                .remove_modifier(CROUCH_MODIFIER);
        }
        let dirty = p.attributes.take_pending_update();
        (
            dirty.contains(&attributes::WAYPOINT_RECEIVE_RANGE.name),
            dirty.contains(&attributes::WAYPOINT_TRANSMIT_RANGE.name),
            std::mem::take(&mut p.waypoint_remake),
        )
    };
    if !receive && !transmit && !remake {
        return;
    }
    let level = server.player_level(eid);
    with_manager(server, level, |m, world, out| {
        // Transmit before receive: the order `take_pending_update` returns them in (registry order), and
        // the order the waypoint parity harness pins (vanilla's hash-set iteration order is not stable).
        if transmit {
            transmit_changed(m, world, out, eid);
        }
        if receive {
            receive_changed(m, world, out, eid);
        }
        if remake {
            m.remake_connections(world, out, eid);
        }
    });
}


/// `MinecraftServer.onGameRuleChanged` for `locator_bar` on: every player of
/// `level` is re-evaluated.
pub fn refresh_level(server: &mut beichen_state::ServerState, level: LevelId) {
    let players: Vec<i32> = server.players().players.iter().filter(|(_, p)| p.level == level).map(|(eid, _)| *eid).collect();
    with_manager(server, level, |m, world, out| locator_changed(m, world, out, &players, true));
}

/// The off branch of `MinecraftServer.onGameRuleChanged` (`breakAllConnections`).
pub fn break_connections(server: &mut beichen_state::ServerState, level: LevelId) {
    with_manager(server, level, |m, world, out| locator_changed(m, world, out, &[], false));
}

/// `WaypointCommand.mutateIcon` on the server: a player's `locatorBarIcon` is
/// stored on the player (it survives leave and rejoin), then the transmitter is
/// re-tracked with it in its level.
pub fn set_icon(server: &mut beichen_state::ServerState, eid: i32, icon: WaypointIcon) {
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.locator_icon = icon.clone();
    }
    let level = server.entity_level(eid);
    with_manager(server, level, |m, world, out| modify_icon(m, world, out, eid, icon));
}


#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::math::ChunkPos;
    use mc_protocol::packets::tracked_waypoint::{STYLE_BOWTIE, STYLE_DEFAULT};
    use std::collections::{HashMap, HashSet};

    #[allow(dead_code)]
    mod baseline_ref {
        use mc_protocol::packets::tracked_waypoint::{Operation, TrackedWaypoint, WaypointIcon, WaypointKind};
        use rustc_hash::FxHashMap;
        use std::collections::BTreeMap;
        use uuid::Uuid;

        use super::super::{Actor, Connection, Kind, Outbox, WaypointWorld, AZIMUTH_STEP, REALLY_FAR};
        use beichen_state::waypoints::WaypointSource;

        #[derive(Default)]
        pub struct BaseWaypointManager {
            pub sources: Vec<WaypointSource>,
            pub receivers: Vec<i32>,
            pub rows: BTreeMap<i32, BaseReceiverRows>,
        }

        /// One receiver's rows: `ServerBaseWaypointManager.connections.row(player)`
        /// (`Table<ServerPlayer, WaypointTransmitter, Connection>`). The rows
        /// keep creation order, which the packet order follows; `at` finds a
        /// transmitter's row by uuid without scanning the list.
        #[derive(Default)]
        pub struct BaseReceiverRows {
            list: Vec<Connection>,
            at: FxHashMap<Uuid, usize>,
        }

        impl BaseReceiverRows {
            pub fn iter(&self) -> std::slice::Iter<'_, Connection> {
                self.list.iter()
            }

            pub(super) fn len(&self) -> usize {
                self.list.len()
            }

            fn position(&self, uuid: Uuid) -> Option<usize> {
                self.at.get(&uuid).copied()
            }

            fn contains(&self, uuid: Uuid) -> bool {
                self.at.contains_key(&uuid)
            }

            /// Replaces the row of the same transmitter, or appends a new one.
            fn upsert(&mut self, conn: Connection) {
                match self.position(conn.uuid) {
                    Some(at) => self.list[at] = conn,
                    None => {
                        self.at.insert(conn.uuid, self.list.len());
                        self.list.push(conn);
                    }
                }
            }

            /// Drops the row at `at`; the rows after it keep their order.
            fn remove_at(&mut self, at: usize) {
                let c = self.list.remove(at);
                self.at.remove(&c.uuid);
                for (i, row) in self.list.iter().enumerate().skip(at) {
                    self.at.insert(row.uuid, i);
                }
            }
        }

        fn block_of(p: (f64, f64, f64)) -> (i32, i32, i32) {
            (p.0.floor() as i32, p.1.floor() as i32, p.2.floor() as i32)
        }

        fn chunk_of(b: (i32, i32, i32)) -> (i32, i32) {
            (b.0 >> 4, b.2 >> 4)
        }

        /// `BlockPos.distManhattan`.
        fn manhattan(a: (i32, i32, i32), b: (i32, i32, i32)) -> i32 {
            (a.0 - b.0).abs() + (a.1 - b.1).abs() + (a.2 - b.2).abs()
        }

        /// `ChunkPos.getChessboardDistance`.
        fn chessboard(a: (i32, i32), b: (i32, i32)) -> i32 {
            (a.0 - b.0).abs().max((a.1 - b.1).abs())
        }

        /// `Entity.distanceTo(Entity)` (`Entity`): the components are
        /// floats and so is the square root.
        fn distance(a: (f64, f64, f64), b: (f64, f64, f64)) -> f32 {
            let xd = (a.0 - b.0) as f32;
            let yd = (a.1 - b.1) as f32;
            let zd = (a.2 - b.2) as f32;
            (xd * xd + yd * yd + zd * zd).sqrt()
        }

        /// `WaypointTransmitter.isChunkVisible`: `isInViewDistance`, which
        /// does not include the neighbour ring (`ChunkTrackingView`).
        fn chunk_visible(receiver: &Actor, chunk: (i32, i32)) -> bool {
            receiver.view.is_some_and(|v| v.contains_inner(chunk.0, chunk.1))
        }

        /// `WaypointTransmitter.isReallyFar`.
        fn really_far(source: &Actor, receiver: &Actor) -> bool {
            distance(source.pos, receiver.pos) > REALLY_FAR
        }

        /// `WaypointTransmitter.doesSourceIgnoreReceiver`.
        fn ignores(world: &dyn WaypointWorld, source_eid: i32, source: &Actor, receiver_eid: i32, receiver: &Actor) -> bool {
            if world.hides(receiver_eid, source_eid) {
                return true;
            }
            if receiver.spectator {
                return false;
            }
            if !source.spectator && !world.has_indirect_passenger(source_eid, receiver_eid) {
                let broadcast = source.transmit_range.min(receiver.receive_range);
                return distance(source.pos, receiver.pos) as f64 >= broadcast;
            }
            true
        }

        /// `EntityAzimuthConnection`'s angle (`WaypointTransmitter`,
        /// ): `receiver - source`, rotated clockwise (`Vec3.rotateClockwise90`,
        /// `Vec3`), then `Mth.atan2(direction.z, direction.x)`.
        fn azimuth(source: &Actor, receiver: &Actor) -> f32 {
            let dx = receiver.pos.0 - source.pos.0;
            let dz = receiver.pos.2 - source.pos.2;
            mc_rules::mth::atan2(dx, -dz) as f32
        }

        /// `Waypoint.Icon.cloneAndAssignStyle` (`Waypoint`): the team colour
        /// stands in when the icon has none.
        fn assigned_icon(icon: &WaypointIcon, team: Option<i32>) -> WaypointIcon {
            WaypointIcon { style: icon.style.clone(), color: icon.color.or(team) }
        }

        /// `LivingEntity.makeWaypointConnectionWith` (`LivingEntity`).
        fn make_connection(world: &dyn WaypointWorld, receiver_eid: i32, source: &WaypointSource) -> Option<Connection> {
            let receiver = world.actor(receiver_eid)?;
            let src = world.actor(source.eid)?;
            if src.first_tick || ignores(world, source.eid, &src, receiver_eid, &receiver) {
                return None;
            }
            let icon = assigned_icon(&source.icon, src.team_rgb);
            let chunk = chunk_of(block_of(src.pos));
            let kind = if really_far(&src, &receiver) {
                Kind::Azimuth { last: azimuth(&src, &receiver) }
            } else if !chunk_visible(&receiver, chunk) {
                Kind::Chunk { last: chunk }
            } else {
                Kind::Block { last: block_of(src.pos) }
            };
            Some(Connection { receiver: receiver_eid, source: source.eid, uuid: source.uuid, icon, kind })
        }

        /// `WaypointTransmitter.Connection.isBroken` for each kind (
        /// and the `ChunkConnection.isBroken` override).
        /// The caller passes the current state of both ends, read once per row.
        fn is_broken(world: &dyn WaypointWorld, c: &Connection, receiver: &Actor<'_>, src: &Actor<'_>) -> bool {
            let ignored = ignores(world, c.source, src, c.receiver, receiver);
            match c.kind {
                Kind::Azimuth { .. } => {
                    ignored || chunk_visible(receiver, chunk_of(block_of(src.pos))) || !really_far(src, receiver)
                }
                Kind::Block { last } => manhattan(last, block_of(src.pos)) > 1 || ignored,
                Kind::Chunk { last } => {
                    if chessboard(last, chunk_of(block_of(src.pos))) > 1 || ignored {
                        true
                    } else {
                        chunk_visible(receiver, last)
                    }
                }
            }
        }

        /// `Connection.update()` (`WaypointTransmitter`,
        ///  of the chunk connection): the state to send, or `None` when the
        /// remembered value did not move past the kind's threshold.
        fn next_kind(c: &Connection, receiver: &Actor<'_>, src: &Actor<'_>) -> Option<Kind> {
            match c.kind {
                Kind::Azimuth { last } => {
                    let current = azimuth(src, receiver);
                    ((current - last).abs() > AZIMUTH_STEP).then_some(Kind::Azimuth { last: current })
                }
                Kind::Block { last } => {
                    let current = block_of(src.pos);
                    (manhattan(current, last) > 0).then_some(Kind::Block { last: current })
                }
                Kind::Chunk { last } => {
                    let current = chunk_of(block_of(src.pos));
                    (chessboard(current, last) > 0).then_some(Kind::Chunk { last: current })
                }
            }
        }

        /// The packet of one connection state: `addWaypointAzimuth`/`…Position`/`…Chunk`
        /// (or their `update…` forms) of `ClientboundTrackedWaypointPacket`.
        fn packet(op: Operation, c: &Connection) -> TrackedWaypoint {
            match c.kind {
                Kind::Azimuth { last } => TrackedWaypoint::azimuth(op, c.uuid, c.icon.clone(), last),
                Kind::Block { last } => TrackedWaypoint::position(op, c.uuid, c.icon.clone(), last),
                Kind::Chunk { last } => TrackedWaypoint {
                    operation: op,
                    uuid: c.uuid,
                    icon: c.icon.clone(),
                    kind: WaypointKind::Chunk { x: last.0, z: last.1 },
                },
            }
        }

        impl BaseWaypointManager {
            fn source_index(&self, eid: i32) -> Option<usize> {
                self.sources.iter().position(|s| s.eid == eid)
            }

            /// `ServerBaseWaypointManager.createConnection` for the source at
            /// `index`: a TRACK when a connection is made, and an UNTRACK when an old
            /// one is dropped and none is made.
            fn create_at(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, receiver: i32, index: usize) {
                if receiver == self.sources[index].eid || !world.locator_bar() {
                    return;
                }
                let uuid = self.sources[index].uuid;
                match make_connection(world, receiver, &self.sources[index]) {
                    Some(conn) => {
                        out(receiver, packet(Operation::Track, &conn));
                        self.rows.entry(receiver).or_default().upsert(conn);
                    }
                    None => {
                        if let Some(rows) = self.rows.get_mut(&receiver) {
                            if let Some(at) = rows.position(uuid) {
                                rows.remove_at(at);
                                out(receiver, TrackedWaypoint::remove(uuid));
                            }
                        }
                    }
                }
            }

            /// `ServerBaseWaypointManager.updateConnection` for row `at` of
            /// `receiver`. Returns whether the row is still there. The locator gate is
            /// the caller's (`update_player`), so it is not read per row.
            fn update_row(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, receiver: i32, recv: Option<&Actor<'_>>, at: usize) -> bool {
                let Some(rows) = self.rows.get_mut(&receiver) else { return false };
                let Some(source) = rows.list.get(at).map(|c| c.source) else { return false };
                let uuid = rows.list[at].uuid;
                if let (Some(recv), Some(src)) = (recv, world.actor(source)) {
                    let c = &rows.list[at];
                    if !is_broken(world, c, recv, &src) {
                        if let Some(kind) = next_kind(c, recv, &src) {
                            rows.list[at].kind = kind;
                            out(receiver, packet(Operation::Update, &rows.list[at]));
                        }
                        return true;
                    }
                }
                let made = self
                    .sources
                    .iter()
                    .position(|s| s.eid == source)
                    .and_then(|j| make_connection(world, receiver, &self.sources[j]));
                match made {
                    Some(conn) => {
                        out(receiver, packet(Operation::Track, &conn));
                        rows.upsert(conn);
                        true
                    }
                    None => {
                        rows.remove_at(at);
                        out(receiver, TrackedWaypoint::remove(uuid));
                        false
                    }
                }
            }

            /// `ServerBaseWaypointManager.trackWaypoint` ( of the manager's own
            /// tracking): the transmitter joins the set, then every receiver gets a
            /// connection to it.
            pub fn track_source(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, source: WaypointSource) {
                let eid = source.eid;
                match self.source_index(eid) {
                    Some(j) => self.sources[j] = source,
                    None => self.sources.push(source),
                }
                let Some(j) = self.source_index(eid) else { return };
                for r in 0..self.receivers.len() {
                    let receiver = self.receivers[r];
                    self.create_at(world, out, receiver, j);
                }
            }

            /// `ServerBaseWaypointManager.untrackWaypoint`: every receiver's
            /// connection to the transmitter is disconnected, then the transmitter leaves
            /// the set.
            pub fn untrack_source(&mut self, out: &mut Outbox<'_>, eid: i32) {
                let Some(j) = self.source_index(eid) else { return };
                let uuid = self.sources[j].uuid;
                for (&receiver, rows) in self.rows.iter_mut() {
                    if let Some(at) = rows.position(uuid) {
                        rows.remove_at(at);
                        out(receiver, TrackedWaypoint::remove(uuid));
                    }
                }
                self.sources.remove(j);
            }

            /// `ServerBaseWaypointManager.addPlayer`: the player becomes a
            /// receiver and gets a connection to every transmitter; a transmitting
            /// player is then tracked.
            pub fn add_player(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32) {
                if !self.receivers.contains(&eid) {
                    self.receivers.push(eid);
                }
                for j in 0..self.sources.len() {
                    self.create_at(world, out, eid, j);
                }
                let Some(actor) = world.actor(eid) else { return };
                if actor.transmit_range > 0.0 {
                    self.track_source(world, out, WaypointSource { eid, uuid: actor.uuid, icon: actor.icon.clone() });
                }
            }

            /// `ServerBaseWaypointManager.removePlayer`: the player's own rows
            /// are disconnected, then the player is untracked as a transmitter.
            pub fn remove_player(&mut self, out: &mut Outbox<'_>, eid: i32) {
                if let Some(rows) = self.rows.remove(&eid) {
                    for c in rows.iter() {
                        out(eid, TrackedWaypoint::remove(c.uuid));
                    }
                }
                self.untrack_source(out, eid);
                self.receivers.retain(|r| *r != eid);
            }

            /// `ServerBaseWaypointManager.updatePlayer`: every existing row of
            /// the receiver is updated or re-made, then every transmitter it has no row
            /// for is tried.
            pub fn update_player(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32) {
                if !world.locator_bar() {
                    return;
                }
                // The receiver's state does not change while its rows are updated (`out` only writes to connections), so
                // one read serves every row: each `actor` read is two name-keyed attribute scans.
                let recv = world.actor(eid);
                let mut at = 0;
                while self.rows.get(&eid).is_some_and(|rows| at < rows.len()) {
                    if self.update_row(world, out, eid, recv.as_ref(), at) {
                        at += 1;
                    }
                }
                for j in 0..self.sources.len() {
                    let uuid = self.sources[j].uuid;
                    if !self.rows.get(&eid).is_some_and(|rows| rows.contains(uuid)) {
                        self.create_at(world, out, eid, j);
                    }
                }
            }

            /// `ServerBaseWaypointManager.remakeConnections`: every receiver's
            /// connection to one transmitter is re-made.
            pub fn remake_connections(&mut self, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32) {
                let Some(j) = self.source_index(eid) else { return };
                for r in 0..self.receivers.len() {
                    let receiver = self.receivers[r];
                    self.create_at(world, out, receiver, j);
                }
            }

            /// `ServerBaseWaypointManager.breakAllConnections`.
            pub fn break_all(&mut self, out: &mut Outbox<'_>) {
                for (receiver, rows) in std::mem::take(&mut self.rows) {
                    for c in rows.iter() {
                        out(receiver, TrackedWaypoint::remove(c.uuid));
                    }
                }
            }
        }

        /// `ServerLevel.onTrackingStart` (`ServerLevel`): a player that
        /// receives waypoints joins the level's receivers.
        pub fn tracking_start(m: &mut BaseWaypointManager, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32) {
            if world.actor(eid).is_some_and(|a| a.receive_range > 0.0) {
                m.add_player(world, out, eid);
            }
        }

        /// `ServerLevel.onTrackingEnd` (`ServerLevel`).
        pub fn tracking_end(m: &mut BaseWaypointManager, out: &mut Outbox<'_>, eid: i32) {
            m.remove_player(out, eid);
        }

        /// `ServerChunkCache.move` (`ServerChunkCache`): a moved receiver
        /// re-evaluates its own row.
        pub fn moved(m: &mut BaseWaypointManager, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32) {
            if world.actor(eid).is_some_and(|a| a.receive_range > 0.0) {
                m.update_player(world, out, eid);
            }
        }

        /// `LivingEntity.onAttributeUpdated` for `waypoint_transmit_range`
        /// (`LivingEntity`): a positive range tracks the transmitter with
        /// its current icon, zero untracks it.
        pub fn transmit_changed(m: &mut BaseWaypointManager, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32) {
            let Some(actor) = world.actor(eid) else { return };
            if actor.transmit_range > 0.0 {
                m.track_source(world, out, WaypointSource { eid, uuid: actor.uuid, icon: actor.icon.clone() });
            } else {
                m.untrack_source(out, eid);
            }
        }

        /// `ServerPlayer.onAttributeUpdated` for `waypoint_receive_range`
        /// (`ServerPlayer`): a positive range adds the receiver, zero
        /// removes it.
        pub fn receive_changed(m: &mut BaseWaypointManager, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32) {
            if world.actor(eid).is_some_and(|a| a.receive_range > 0.0) {
                m.add_player(world, out, eid);
            } else {
                m.remove_player(out, eid);
            }
        }

        /// `MinecraftServer.onGameRuleChanged` for `locator_bar` (`MinecraftServer`):
        /// on, every player of the level is updated; off, every connection is broken.
        pub fn locator_changed(m: &mut BaseWaypointManager, world: &dyn WaypointWorld, out: &mut Outbox<'_>, players: &[i32], enabled: bool) {
            if enabled {
                for eid in players {
                    m.update_player(world, out, *eid);
                }
            } else {
                m.break_all(out);
            }
        }

        /// `WaypointCommand.mutateIcon` (`WaypointCommand`): the transmitter
        /// is untracked and tracked again with the edited icon, so every receiver gets
        /// an UNTRACK and a TRACK.
        pub fn modify_icon(m: &mut BaseWaypointManager, world: &dyn WaypointWorld, out: &mut Outbox<'_>, eid: i32, icon: WaypointIcon) {
            let Some(actor) = world.actor(eid) else { return };
            m.untrack_source(out, eid);
            m.track_source(world, out, WaypointSource { eid, uuid: actor.uuid, icon });
        }

    }

    #[derive(Clone)]
    struct SimActor {
        uuid: Uuid,
        pos: (f64, f64, f64),
        transmit_range: f64,
        receive_range: f64,
        spectator: bool,
        first_tick: bool,
        view: Option<TrackingView>,
        icon: WaypointIcon,
        team_rgb: Option<i32>,
    }

    #[derive(Default)]
    struct SimWorld {
        actors: HashMap<i32, SimActor>,
        locator: bool,
        hidden: HashSet<(i32, i32)>,
        passengers: HashSet<(i32, i32)>,
    }

    impl WaypointWorld for SimWorld {
        fn actor(&self, eid: i32) -> Option<Actor<'_>> {
            let a = self.actors.get(&eid)?;
            Some(Actor {
                uuid: a.uuid,
                pos: a.pos,
                transmit_range: a.transmit_range,
                receive_range: a.receive_range,
                spectator: a.spectator,
                first_tick: a.first_tick,
                view: a.view,
                icon: &a.icon,
                team_rgb: a.team_rgb,
            })
        }

        fn locator_bar(&self) -> bool {
            self.locator
        }

        fn has_indirect_passenger(&self, source: i32, receiver: i32) -> bool {
            self.passengers.contains(&(source, receiver))
        }

        fn hides(&self, receiver: i32, source: i32) -> bool {
            self.hidden.contains(&(receiver, source))
        }
    }

    #[derive(Debug, PartialEq)]
    struct PacketRecord {
        receiver: i32,
        op: u8,
        uuid: Uuid,
        icon: WaypointIcon,
        kind: KindTag,
    }

    #[derive(Debug, PartialEq)]
    enum KindTag {
        Empty,
        Position(i32, i32, i32),
        Chunk(i32, i32),
        Azimuth(u32),
    }

    fn record_of(receiver: i32, p: TrackedWaypoint) -> PacketRecord {
        let op = match p.operation {
            Operation::Track => 0,
            Operation::Untrack => 1,
            Operation::Update => 2,
        };
        let kind = match p.kind {
            WaypointKind::Empty => KindTag::Empty,
            WaypointKind::Position { x, y, z } => KindTag::Position(x, y, z),
            WaypointKind::Chunk { x, z } => KindTag::Chunk(x, z),
            WaypointKind::Azimuth { angle } => KindTag::Azimuth(angle.to_bits()),
        };
        PacketRecord { receiver, op, uuid: p.uuid, icon: p.icon, kind }
    }

    struct Lcg(u64);
    impl Lcg {
        fn next_u32(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 32) as u32
        }
        fn f64(&mut self) -> f64 {
            (self.next_u32() as f64) / (u32::MAX as f64 + 1.0)
        }
    }

    fn sync_rows_snapshot(opt: &WaypointManager, base: &baseline_ref::BaseWaypointManager) {
        assert_eq!(opt.sources.len(), base.sources.len(), "source len mismatch");
        assert_eq!(opt.receivers, base.receivers, "receivers mismatch");
        assert_eq!(opt.rows.len(), base.rows.len(), "row receiver count mismatch");
        for (eid, opt_rows) in &opt.rows {
            let base_rows = base.rows.get(eid).expect("missing receiver row in baseline");
            assert_eq!(opt_rows.len(), base_rows.len(), "row len mismatch for receiver {eid}");
            for (oc, bc) in opt_rows.iter().zip(base_rows.iter()) {
                assert_eq!(oc.receiver, bc.receiver);
                assert_eq!(oc.source, bc.source);
                assert_eq!(oc.uuid, bc.uuid);
                assert_eq!(oc.icon, bc.icon);
                assert_eq!(oc.kind, bc.kind);
            }
        }
    }

    #[test]
    fn hundred_player_multi_tick_packet_parity() {
        let mut world = SimWorld { locator: true, ..Default::default() };
        let mut opt = WaypointManager::default();
        let mut base = baseline_ref::BaseWaypointManager::default();
        let mut rng = Lcg(0xBEEF_CAFE_2026_1129);

        let mut opt_pkts: Vec<PacketRecord> = Vec::new();
        let mut base_pkts: Vec<PacketRecord> = Vec::new();

        macro_rules! check_step {
            ($step_name:expr, $call_opt:expr, $call_base:expr) => {{
                opt_pkts.clear();
                base_pkts.clear();
                {
                    let mut out_o = |r, p| opt_pkts.push(record_of(r, p));
                    $call_opt(&mut opt, &world, &mut out_o);
                }
                {
                    let mut out_b = |r, p| base_pkts.push(record_of(r, p));
                    $call_base(&mut base, &world, &mut out_b);
                }
                assert_eq!(opt_pkts, base_pkts, "packet parity mismatch at {}", $step_name);
                sync_rows_snapshot(&opt, &base);
            }};
        }

        // 100 players scattered across [-450, 450] x [-200, 200] (Block, Chunk, and Azimuth distances)
        let mut eids = Vec::with_capacity(100);
        for i in 1..=100_i32 {
            let x = -450.0 + rng.f64() * 900.0;
            let z = -200.0 + rng.f64() * 400.0;
            let cx = (x.floor() as i32) >> 4;
            let cz = (z.floor() as i32) >> 4;
            let actor = SimActor {
                uuid: Uuid::from_u128(0x1000_0000 + i as u128),
                pos: (x, 64.0 + (i % 10) as f64, z),
                transmit_range: 6.0e7,
                receive_range: 6.0e7,
                spectator: i % 25 == 0,
                first_tick: true,
                view: Some(TrackingView { center: ChunkPos::new(cx, cz), view_distance: 4 }),
                icon: WaypointIcon {
                    style: if i % 7 == 0 { STYLE_BOWTIE.into() } else { STYLE_DEFAULT.into() },
                    color: if i % 11 == 0 { Some(0xFF5555) } else { None },
                },
                team_rgb: if i % 13 == 0 { Some(0x55FF55) } else { None },
            };
            world.actors.insert(i, actor);
            eids.push(i);
            check_step!(format!("join_{i}"), |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                tracking_start(m, w, o, i);
            }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                baseline_ref::tracking_start(m, w, o, i);
            });
        }

        // Non-player entity (eid 9001) with passenger eid 2
        world.actors.insert(9001, SimActor {
            uuid: Uuid::from_u128(9001),
            pos: (10.5, 65.0, 10.5),
            transmit_range: 6.0e7,
            receive_range: 0.0,
            spectator: false,
            first_tick: false,
            view: None,
            icon: WaypointIcon::null(),
            team_rgb: None,
        });
        world.passengers.insert((9001, 2));
        check_step!("track_entity_9001", |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
            m.track_source(w, o, WaypointSource { eid: 9001, uuid: Uuid::from_u128(9001), icon: WaypointIcon::null() });
        }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
            m.track_source(w, o, WaypointSource { eid: 9001, uuid: Uuid::from_u128(9001), icon: WaypointIcon::null() });
        });

        // Clear first_tick on tick 1
        for &id in &eids {
            world.actors.get_mut(&id).unwrap().first_tick = false;
        }

        // Run 40 deterministic ticks exercising every branch
        for tick in 0..40_u32 {
            // Toggle locator_bar off on tick 15 and back on at tick 18
            if tick == 15 {
                world.locator = false;
                check_step!("locator_off", |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    locator_changed(m, w, o, &eids, false);
                }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    baseline_ref::locator_changed(m, w, o, &eids, false);
                });
            } else if tick == 18 {
                world.locator = true;
                check_step!("locator_on", |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    locator_changed(m, w, o, &eids, true);
                }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    baseline_ref::locator_changed(m, w, o, &eids, true);
                });
            }

            // Modify icon on tick 22 (with team_rgb change)
            if tick == 22 {
                let new_icon = WaypointIcon { style: STYLE_BOWTIE.into(), color: None };
                world.actors.get_mut(&15).unwrap().team_rgb = Some(0xAA00AA);
                check_step!("modify_icon_15", |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    modify_icon(m, w, o, 15, new_icon.clone());
                }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    baseline_ref::modify_icon(m, w, o, 15, new_icon.clone());
                });
            }

            // Mutate crouch, hideEntity, spectator, passengers, and positions per tick
            for &id in &eids {
                let a = world.actors.get_mut(&id).unwrap();
                // Crouch subset (changes every 5 ticks)
                if id % 10 == 0 {
                    let prev = a.transmit_range;
                    a.transmit_range = if (tick / 5 + id as u32) % 2 == 0 { 0.0 } else { 6.0e7 };
                    if (prev > 0.0) != (a.transmit_range > 0.0) {
                        check_step!(format!("transmit_t{tick}_p{id}"), |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                            transmit_changed(m, w, o, id);
                        }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                            baseline_ref::transmit_changed(m, w, o, id);
                        });
                    }
                }
                // Spectator toggle on player 25
                if id == 25 && tick % 7 == 0 {
                    let a = world.actors.get_mut(&id).unwrap();
                    a.spectator = !a.spectator;
                }
                // hideEntity toggles
                if id <= 5 && tick % 4 == 0 {
                    let target = ((id + tick as i32) % 20) + 1;
                    if !world.hidden.insert((id, target)) {
                        world.hidden.remove(&(id, target));
                    }
                }
                // Move player: mix of sub-block (<0.5), >1 block (~2.5), >1 chunk (~24), and >332 jump
                let step = match (tick as i32 + id) % 12 {
                    0 => 0.35,
                    1..=4 => 1.4,
                    5..=7 => 22.0,
                    8 => 360.0,
                    _ => 0.8,
                };
                let ang = rng.f64() * std::f64::consts::TAU;
                let a = world.actors.get_mut(&id).unwrap();
                a.pos.0 = (a.pos.0 + ang.cos() * step).clamp(-600.0, 600.0);
                a.pos.2 = (a.pos.2 + ang.sin() * step).clamp(-600.0, 600.0);
                let cx = (a.pos.0.floor() as i32) >> 4;
                let cz = (a.pos.2.floor() as i32) >> 4;
                a.view = Some(TrackingView { center: ChunkPos::new(cx, cz), view_distance: 4 });

                check_step!(format!("moved_t{tick}_p{id}"), |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    moved(m, w, o, id);
                }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    baseline_ref::moved(m, w, o, id);
                });
            }
        }

        // Remove 10 players and verify parity
        for id in 91..=100_i32 {
            check_step!(format!("leave_{id}"), |m: &mut WaypointManager, _w: &SimWorld, o: &mut Outbox<'_>| {
                tracking_end(m, o, id);
            }, |m: &mut baseline_ref::BaseWaypointManager, _w: &SimWorld, o: &mut Outbox<'_>| {
                baseline_ref::tracking_end(m, o, id);
            });
        }
    }

    #[test]
    fn crouch_modifier_steady_state_no_dirty_and_server_backend_parity() {
        let mut map = mc_rules::attributes::AttributeMap::player();
        {
            let inst = map.ensure(&attributes::WAYPOINT_TRANSMIT_RANGE);
            inst.add_or_update_transient_modifier(crouch_modifier());
        }
        let dirty1 = map.take_pending_update();
        assert!(dirty1.contains(&attributes::WAYPOINT_TRANSMIT_RANGE.name));

        {
            let inst = map.ensure(&attributes::WAYPOINT_TRANSMIT_RANGE);
            let already = inst
                .get_modifier(CROUCH_MODIFIER)
                .is_some_and(|m| m.amount == -1.0 && m.operation == attributes::ModifierOp::AddMultipliedTotal);
            assert!(already);
            if !already {
                inst.add_or_update_transient_modifier(crouch_modifier());
            }
        }
        assert!(map.take_pending_update().is_empty());
        assert_eq!(map.value_of_now(&attributes::WAYPOINT_TRANSMIT_RANGE), 0.0);

        {
            let inst = map.ensure(&attributes::WAYPOINT_TRANSMIT_RANGE);
            inst.remove_modifier(CROUCH_MODIFIER);
        }
        let dirty2 = map.take_pending_update();
        assert!(dirty2.contains(&attributes::WAYPOINT_TRANSMIT_RANGE.name));
        assert_eq!(map.value_of_now(&attributes::WAYPOINT_TRANSMIT_RANGE), 6.0e7);
    }

    #[test]
    fn is_really_far_d2_matches_sqrt_across_boundary_and_specials() {
        let center = (REALLY_FAR * REALLY_FAR).to_bits();
        for delta in -200_i32..=200_i32 {
            let bits = center.wrapping_add_signed(delta);
            let d2 = f32::from_bits(bits);
            assert_eq!(
                is_really_far_d2(d2),
                d2.sqrt() > REALLY_FAR,
                "mismatch at d2={d2} (bits={bits:#010x})"
            );
        }
        for d2 in [
            0.0_f32,
            -0.0_f32,
            -1.0_f32,
            1.0_f32,
            110_223.0_f32,
            110_224.0_f32,
            110_225.0_f32,
            f32::MIN_POSITIVE,
            f32::MAX,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ] {
            assert_eq!(
                is_really_far_d2(d2),
                d2.sqrt() > REALLY_FAR,
                "mismatch at special d2={d2}"
            );
        }
    }

    /// Snapshot-backed `WaypointBackend` over `SimWorld` that exercises the exact
    /// dense `TransmitterSnap` + `RowHot` + `TrackedWaypointRef` wire-encoding
    /// path against `baseline_ref` across 200 players and every mutation edge case.
    struct SnapSimBackend<'a> {
        world: &'a SimWorld,
        snaps: &'a [TransmitterSnap],
        source_by_eid: &'a rustc_hash::FxHashMap<i32, usize>,
    }

    impl WaypointBackend for SnapSimBackend<'_> {
        fn locator_bar(&self) -> bool {
            self.world.locator
        }

        fn receiver_info(&self, eid: i32) -> Option<ReceiverInfo<'_>> {
            self.world.actor(eid).map(|actor| ReceiverInfo { actor, hidden: None })
        }

        fn source_info(&self, eid: i32) -> Option<SourceInfo> {
            let mut idx = u32::MAX;
            self.source_info_at(&mut idx, eid)
        }

        fn source_info_at(&self, source_idx: &mut u32, eid: i32) -> Option<SourceInfo> {
            let idx = *source_idx as usize;
            let snap = match self.snaps.get(idx) {
                Some(s) if s.eid == eid => Some(s),
                _ => match self.source_by_eid.get(&eid) {
                    Some(&new_idx) => {
                        *source_idx = new_idx as u32;
                        self.snaps.get(new_idx)
                    }
                    None => None,
                },
            };
            if let Some(s) = snap {
                if s.is_player {
                    let team_rgb = self.world.actors.get(&eid).and_then(|a| a.team_rgb);
                    return s.present.then_some(SourceInfo {
                        pos: s.pos,
                        block: s.block,
                        chunk: s.chunk,
                        transmit_range: s.transmit_range,
                        spectator: s.spectator,
                        first_tick: s.first_tick,
                        team_rgb,
                        has_passengers: false,
                        trust_row_icon: false,
                    });
                }
            }
            let a = self.world.actor(eid)?;
            let block = block_of(a.pos);
            Some(SourceInfo {
                pos: a.pos,
                block,
                chunk: chunk_of(block),
                transmit_range: a.transmit_range,
                spectator: a.spectator,
                first_tick: a.first_tick,
                team_rgb: a.team_rgb,
                has_passengers: true,
                trust_row_icon: false,
            })
        }

        fn hides(&self, receiver: i32, source: i32, _recv_hidden: Option<&rustc_hash::FxHashSet<i32>>) -> bool {
            self.world.hides(receiver, source)
        }

        fn has_indirect_passenger(&self, source: i32, receiver: i32, has_passengers: bool) -> bool {
            has_passengers && self.world.has_indirect_passenger(source, receiver)
        }
    }

    struct WireCaptureSink<'a> {
        bytes: &'a mut Vec<(i32, Vec<u8>)>,
    }

    impl WaypointSink for WireCaptureSink<'_> {
        fn send_conn(&mut self, receiver: i32, op: Operation, c: &Connection) {
            use mc_protocol::Encode;
            let mut buf = Vec::new();
            packet_ref(op, c).encode(&mut buf);
            self.bytes.push((receiver, buf));
        }

        fn send_remove(&mut self, receiver: i32, uuid: Uuid) {
            use mc_protocol::Encode;
            let mut buf = Vec::new();
            TrackedWaypointRef::remove(uuid).encode(&mut buf);
            self.bytes.push((receiver, buf));
        }
    }

    fn rebuild_sim_snaps(m: &mut WaypointManager, world: &SimWorld) {
        if m.source_by_eid.len() != m.sources.len() {
            m.rebuild_source_index();
        }
        m.snaps.clear();
        for s in &m.sources {
            if s.eid < 9000 {
                if let Some(a) = world.actors.get(&s.eid) {
                    m.snaps.push(TransmitterSnap::from_player_fields(
                        s.eid,
                        a.pos,
                        a.transmit_range,
                        a.spectator,
                        a.first_tick,
                    ));
                } else {
                    m.snaps.push(TransmitterSnap::non_player(s.eid));
                }
            } else {
                m.snaps.push(TransmitterSnap::non_player(s.eid));
            }
        }
        m.snaps_valid = true;
    }

    fn sync_sim_snap(m: &mut WaypointManager, world: &SimWorld, eid: i32) {
        if !m.snaps_valid {
            return;
        }
        if let Some(&idx) = m.source_by_eid.get(&eid) {
            if let Some(a) = world.actors.get(&eid) {
                if eid < 9000 {
                    m.snaps[idx] = TransmitterSnap::from_player_fields(
                        eid,
                        a.pos,
                        a.transmit_range,
                        a.spectator,
                        a.first_tick,
                    );
                }
            } else {
                m.snaps_valid = false;
            }
        }
    }

    #[test]
    fn two_hundred_player_multi_tick_packet_parity_and_mutations() {
        use mc_protocol::Encode;

        let mut world = SimWorld { locator: true, ..Default::default() };
        let mut opt = WaypointManager::default();
        let mut base = baseline_ref::BaseWaypointManager::default();
        let mut rng = Lcg(0xDEAD_BEEF_2026_1213);

        let mut opt_wire: Vec<(i32, Vec<u8>)> = Vec::new();
        let mut base_wire: Vec<(i32, Vec<u8>)> = Vec::new();

        macro_rules! check_wire_step {
            ($step_name:expr, $call_opt:expr, $call_base:expr) => {{
                opt_wire.clear();
                base_wire.clear();
                {
                    let mut out_o = |r: i32, p: TrackedWaypoint| {
                        let mut buf = Vec::new();
                        p.encode(&mut buf);
                        opt_wire.push((r, buf));
                    };
                    $call_opt(&mut opt, &world, &mut out_o);
                }
                {
                    let mut out_b = |r: i32, p: TrackedWaypoint| {
                        let mut buf = Vec::new();
                        p.encode(&mut buf);
                        base_wire.push((r, buf));
                    };
                    $call_base(&mut base, &world, &mut out_b);
                }
                assert_eq!(opt_wire, base_wire, "wire byte parity mismatch at {}", $step_name);
                sync_rows_snapshot(&opt, &base);
            }};
        }

        let check_cached_move = |step_name: &str,
                                 opt: &mut WaypointManager,
                                 base: &mut baseline_ref::BaseWaypointManager,
                                 world: &SimWorld,
                                 eid: i32| {
            let mut opt_bytes: Vec<(i32, Vec<u8>)> = Vec::new();
            let mut base_bytes: Vec<(i32, Vec<u8>)> = Vec::new();
            if world.locator {
                if let Some(actor) = world.actor(eid) {
                    if actor.receive_range > 0.0 {
                        if !opt.snaps_valid || opt.snaps.len() != opt.sources.len() {
                            rebuild_sim_snaps(opt, world);
                        }
                        let mut sink = WireCaptureSink { bytes: &mut opt_bytes };
                        let backend = SnapSimBackend {
                            world,
                            snaps: &opt.snaps,
                            source_by_eid: &opt.source_by_eid,
                        };
                        update_player_cached(
                            &opt.sources,
                            &opt.source_by_eid,
                            &opt.snaps,
                            &mut opt.rows,
                            &backend,
                            &mut sink,
                            eid,
                            ReceiverInfo { actor, hidden: None },
                        );
                    }
                }
            }
            {
                let mut out_b = |r: i32, p: TrackedWaypoint| {
                    let mut buf = Vec::new();
                    p.encode(&mut buf);
                    base_bytes.push((r, buf));
                };
                baseline_ref::moved(base, world, &mut out_b, eid);
            }
            assert_eq!(opt_bytes, base_bytes, "cached move wire parity mismatch at {step_name}");
            sync_rows_snapshot(opt, base);
            for rows in opt.rows.values() {
                assert_eq!(rows.hot.len(), rows.list.len(), "RowHot desync at {step_name}");
                for (h, c) in rows.hot.iter().zip(rows.list.iter()) {
                    assert_eq!(h.source, c.source);
                    assert_eq!(h.kind, c.kind);
                }
            }
        };

        // 200 players scattered across Block, Chunk, and Azimuth ranges
        let mut eids = Vec::with_capacity(200);
        for i in 1..=200_i32 {
            let x = -500.0 + rng.f64() * 1000.0;
            let z = -300.0 + rng.f64() * 600.0;
            let cx = (x.floor() as i32) >> 4;
            let cz = (z.floor() as i32) >> 4;
            let actor = SimActor {
                uuid: Uuid::from_u128(0x2000_0000 + i as u128),
                pos: (x, 64.0 + (i % 12) as f64, z),
                transmit_range: 6.0e7,
                receive_range: 6.0e7,
                spectator: i % 30 == 0,
                first_tick: true,
                view: Some(TrackingView { center: ChunkPos::new(cx, cz), view_distance: 4 }),
                icon: WaypointIcon {
                    style: if i % 9 == 0 { STYLE_BOWTIE.into() } else { STYLE_DEFAULT.into() },
                    color: if i % 13 == 0 { Some(0x33AAFF) } else { None },
                },
                team_rgb: if i % 17 == 0 { Some(0xFFAA33) } else { None },
            };
            world.actors.insert(i, actor);
            eids.push(i);
            check_wire_step!(format!("join_{i}"), |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                tracking_start(m, w, o, i);
            }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                baseline_ref::tracking_start(m, w, o, i);
            });
        }

        // Non-player entity transmitter with passenger mount/dismount
        world.actors.insert(9001, SimActor {
            uuid: Uuid::from_u128(9001),
            pos: (25.25, 70.0, -15.75),
            transmit_range: 6.0e7,
            receive_range: 0.0,
            spectator: false,
            first_tick: false,
            view: None,
            icon: WaypointIcon::null(),
            team_rgb: None,
        });
        world.passengers.insert((9001, 2));
        check_wire_step!("track_entity_9001", |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
            m.track_source(w, o, WaypointSource { eid: 9001, uuid: Uuid::from_u128(9001), icon: WaypointIcon::null() });
        }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
            m.track_source(w, o, WaypointSource { eid: 9001, uuid: Uuid::from_u128(9001), icon: WaypointIcon::null() });
        });

        // Clear first_tick on tick 1
        for &id in &eids {
            world.actors.get_mut(&id).unwrap().first_tick = false;
            sync_sim_snap(&mut opt, &world, id);
        }

        // 20 deterministic ticks exercising every mutation edge case
        for tick in 0..20_u32 {
            // locator_bar toggle off/on
            if tick == 7 {
                world.locator = false;
                check_wire_step!("locator_off", |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    locator_changed(m, w, o, &eids, false);
                }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    baseline_ref::locator_changed(m, w, o, &eids, false);
                });
            } else if tick == 9 {
                world.locator = true;
                check_wire_step!("locator_on", |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    locator_changed(m, w, o, &eids, true);
                }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    baseline_ref::locator_changed(m, w, o, &eids, true);
                });
            }

            // /waypoint modify icon + color change
            if tick == 5 || tick == 13 {
                let target = if tick == 5 { 12 } else { 42 };
                let new_icon = WaypointIcon {
                    style: if tick == 5 { STYLE_BOWTIE.into() } else { STYLE_DEFAULT.into() },
                    color: if tick == 5 { Some(0x00FF88) } else { None },
                };
                world.actors.get_mut(&target).unwrap().icon = new_icon.clone();
                world.actors.get_mut(&target).unwrap().team_rgb = if tick == 5 { Some(0xAA00AA) } else { None };
                check_wire_step!(format!("modify_icon_{target}_t{tick}"), |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    modify_icon(m, w, o, target, new_icon.clone());
                }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    baseline_ref::modify_icon(m, w, o, target, new_icon.clone());
                });
            }

            // Non-player entity moves & mounts/dismounts passengers without touching snaps_valid
            {
                let e = world.actors.get_mut(&9001).unwrap();
                e.pos.0 += 3.25;
                e.pos.2 -= 2.5;
                if tick % 3 == 0 {
                    if !world.passengers.remove(&(9001, 2)) {
                        world.passengers.insert((9001, 2));
                    }
                    if !world.passengers.insert((9001, 3)) {
                        world.passengers.remove(&(9001, 3));
                    }
                }
            }

            // Dimension change (leave + rejoin) on player 50 at tick 11
            if tick == 11 {
                check_wire_step!("dim_leave_50", |m: &mut WaypointManager, _w: &SimWorld, o: &mut Outbox<'_>| {
                    tracking_end(m, o, 50);
                }, |m: &mut baseline_ref::BaseWaypointManager, _w: &SimWorld, o: &mut Outbox<'_>| {
                    baseline_ref::tracking_end(m, o, 50);
                });
                world.actors.get_mut(&50).unwrap().pos = (-320.0, 80.0, 210.0);
                check_wire_step!("dim_rejoin_50", |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    tracking_start(m, w, o, 50);
                }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    baseline_ref::tracking_start(m, w, o, 50);
                });
            }

            // /attribute transmit_range & receive_range mutations (finite ranges, 0, and 6e7)
            if tick == 6 || tick == 12 {
                let p_attr = world.actors.get_mut(&7).unwrap();
                p_attr.transmit_range = if tick == 6 { 120.0 } else { 6.0e7 };
                sync_sim_snap(&mut opt, &world, 7);

                let p_recv = world.actors.get_mut(&8).unwrap();
                p_recv.receive_range = if tick == 6 { 0.0 } else { 150.0 };
                check_wire_step!(format!("receive_attr_t{tick}"), |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    receive_changed(m, w, o, 8);
                }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                    baseline_ref::receive_changed(m, w, o, 8);
                });
            }

            for &id in &eids {
                // Crouch / helmet hide toggles (transmit_range 0 <-> 6e7)
                if id % 15 == 0 {
                    let (prev, next_range) = {
                        let a = world.actors.get_mut(&id).unwrap();
                        let prev = a.transmit_range;
                        a.transmit_range = if (tick / 3 + id as u32) % 2 == 0 { 0.0 } else { 6.0e7 };
                        (prev, a.transmit_range)
                    };
                    sync_sim_snap(&mut opt, &world, id);
                    if (prev > 0.0) != (next_range > 0.0) {
                        check_wire_step!(format!("transmit_t{tick}_p{id}"), |m: &mut WaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                            transmit_changed(m, w, o, id);
                        }, |m: &mut baseline_ref::BaseWaypointManager, w: &SimWorld, o: &mut Outbox<'_>| {
                            baseline_ref::transmit_changed(m, w, o, id);
                        });
                    }
                }
                // Gamemode to/from spectator without transmit_changed
                if (id == 30 || id == 60) && tick % 4 == 0 {
                    let a = world.actors.get_mut(&id).unwrap();
                    a.spectator = !a.spectator;
                    sync_sim_snap(&mut opt, &world, id);
                }
                // hideEntity / showEntity toggles
                if id <= 6 && tick % 3 == 0 {
                    let target = ((id * 7 + tick as i32) % 30) + 1;
                    if !world.hidden.insert((id, target)) {
                        world.hidden.remove(&(id, target));
                    }
                }
                // Sub-block, >1 block, >1 chunk, and >332 teleport moves
                let step = match (tick as i32 + id) % 10 {
                    0 => 0.25,
                    1..=3 => 1.6,
                    4..=6 => 20.0,
                    7 => 380.0,
                    _ => 0.7,
                };
                let ang = rng.f64() * std::f64::consts::TAU;
                let a = world.actors.get_mut(&id).unwrap();
                a.pos.0 = (a.pos.0 + ang.cos() * step).clamp(-650.0, 650.0);
                a.pos.2 = (a.pos.2 + ang.sin() * step).clamp(-650.0, 650.0);
                let cx = (a.pos.0.floor() as i32) >> 4;
                let cz = (a.pos.2.floor() as i32) >> 4;
                a.view = Some(TrackingView { center: ChunkPos::new(cx, cz), view_distance: 4 });
                sync_sim_snap(&mut opt, &world, id);

                check_cached_move(&format!("moved_t{tick}_p{id}"), &mut opt, &mut base, &world, id);
            }
        }

        // Remove 20 players (including mid-slice removals to test RowHot source_idx shifting)
        for id in (10..=200_i32).step_by(10) {
            check_wire_step!(format!("leave_{id}"), |m: &mut WaypointManager, _w: &SimWorld, o: &mut Outbox<'_>| {
                tracking_end(m, o, id);
            }, |m: &mut baseline_ref::BaseWaypointManager, _w: &SimWorld, o: &mut Outbox<'_>| {
                baseline_ref::tracking_end(m, o, id);
            });
            world.actors.remove(&id);
        }
        // Move surviving players after mid-slice removals to verify shifted source_idx parity
        for id in [1_i32, 2, 3, 15, 99, 199] {
            let a = world.actors.get_mut(&id).unwrap();
            a.pos.0 += 2.5;
            sync_sim_snap(&mut opt, &world, id);
            check_cached_move(&format!("post_leave_move_{id}"), &mut opt, &mut base, &world, id);
        }
    }
}
