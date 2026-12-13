//! Per-level locator-bar waypoint data (`ServerWaypointManager`).

use std::collections::BTreeMap;

pub use mc_protocol::packets::tracked_waypoint::WaypointIcon;
use rustc_hash::FxHashMap;
use uuid::Uuid;

/// The remembered state of one `WaypointTransmitter.Connection`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Azimuth { last: f32 },
    Block { last: (i32, i32, i32) },
    Chunk { last: (i32, i32) },
}

/// One live connection: `(receiver, source)`, its icon and remembered state.
#[derive(Clone, Debug)]
pub struct Connection {
    pub receiver: i32,
    pub source: i32,
    pub uuid: Uuid,
    pub icon: WaypointIcon,
    pub kind: Kind,
}

/// Compact hot-path projection of one row in [`ReceiverRows`], kept 1:1 with
/// [`ReceiverRows::list`] so steady-state `on_move` streams 24 bytes per row
/// instead of 72 bytes (`Connection` with `Uuid` + `WaypointIcon`).
#[derive(Clone, Copy, Debug)]
pub struct RowHot {
    pub source: i32,
    /// Cached index into `WaypointManager::sources` / `snaps` (`u32::MAX` if unresolved).
    pub source_idx: u32,
    pub kind: Kind,
}

/// Compact hot-path snapshot of one transmitter (`WaypointSource`), stored
/// densely in `WaypointManager::snaps` (1 cache line per source) so `on_move`
/// reads transmitters sequentially out of L1 cache with zero `FxHashMap`
/// lookups, zero `AttributeMap` pointer chases, and zero per-receiver `floor()`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransmitterSnap {
    pub pos: (f64, f64, f64),
    pub transmit_range: f64,
    pub eid: i32,
    pub block: (i32, i32, i32),
    pub chunk: (i32, i32),
    pub spectator: bool,
    pub first_tick: bool,
    /// `true` for online `Player` transmitters; `false` for non-player
    /// entities (which always fall through to live `server.entity_of(eid)`
    /// so mob motion and passenger changes are never stale).
    pub is_player: bool,
    /// `true` when the player currently exists in `ServerState::players`.
    pub present: bool,
}

impl TransmitterSnap {
    #[inline]
    pub fn from_player_fields(
        eid: i32,
        pos: (f64, f64, f64),
        transmit_range: f64,
        spectator: bool,
        first_tick: bool,
    ) -> Self {
        let bx = pos.0.floor() as i32;
        let by = pos.1.floor() as i32;
        let bz = pos.2.floor() as i32;
        Self {
            pos,
            transmit_range,
            eid,
            block: (bx, by, bz),
            chunk: (bx >> 4, bz >> 4),
            spectator,
            first_tick,
            is_player: true,
            present: true,
        }
    }

    #[inline]
    pub fn non_player(eid: i32) -> Self {
        Self {
            pos: (0.0, 0.0, 0.0),
            transmit_range: 0.0,
            eid,
            block: (0, 0, 0),
            chunk: (0, 0),
            spectator: false,
            first_tick: false,
            is_player: false,
            present: false,
        }
    }

    #[inline]
    pub fn update_pos(&mut self, pos: (f64, f64, f64)) {
        let bx = pos.0.floor() as i32;
        let by = pos.1.floor() as i32;
        let bz = pos.2.floor() as i32;
        self.pos = pos;
        self.block = (bx, by, bz);
        self.chunk = (bx >> 4, bz >> 4);
    }
}

/// One receiver's rows (`ServerWaypointManager.connections.row(player)`).
#[derive(Default)]
pub struct ReceiverRows {
    pub list: Vec<Connection>,
    pub hot: Vec<RowHot>,
    pub at: FxHashMap<Uuid, usize>,
}

impl ReceiverRows {
    #[inline]
    pub fn iter(&self) -> std::slice::Iter<'_, Connection> {
        self.list.iter()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.list.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    #[inline]
    pub fn position(&self, uuid: Uuid) -> Option<usize> {
        self.at.get(&uuid).copied()
    }

    #[inline]
    pub fn contains(&self, uuid: Uuid) -> bool {
        self.at.contains_key(&uuid)
    }

    #[inline]
    pub fn ensure_hot(&mut self, source_by_eid: &FxHashMap<i32, usize>) {
        if self.hot.len() == self.list.len() {
            return;
        }
        self.hot.clear();
        self.hot.reserve(self.list.len());
        for c in &self.list {
            let source_idx = source_by_eid.get(&c.source).map_or(u32::MAX, |&i| i as u32);
            self.hot.push(RowHot { source: c.source, source_idx, kind: c.kind });
        }
    }

    #[inline]
    pub fn set_kind(&mut self, at: usize, kind: Kind) {
        self.list[at].kind = kind;
        if let Some(h) = self.hot.get_mut(at) {
            h.kind = kind;
        }
    }

    pub fn upsert(&mut self, conn: Connection) {
        self.upsert_with_idx(conn, u32::MAX);
    }

    pub fn upsert_with_idx(&mut self, conn: Connection, source_idx: u32) {
        let hot = RowHot { source: conn.source, source_idx, kind: conn.kind };
        match self.position(conn.uuid) {
            Some(at) => {
                self.list[at] = conn;
                if let Some(h) = self.hot.get_mut(at) {
                    *h = hot;
                }
            }
            None => {
                let idx = self.list.len();
                self.at.insert(conn.uuid, idx);
                let sync_hot = self.hot.len() == idx;
                self.list.push(conn);
                if sync_hot {
                    self.hot.push(hot);
                }
            }
        }
    }

    pub fn remove_at(&mut self, at: usize) {
        let sync_hot = self.hot.len() == self.list.len();
        let c = self.list.remove(at);
        if sync_hot {
            self.hot.remove(at);
        }
        self.at.remove(&c.uuid);
        for (i, row) in self.list.iter().enumerate().skip(at) {
            self.at.insert(row.uuid, i);
        }
    }
}

/// `Waypoint.Icon` plus the transmitting entity.
#[derive(Clone, Debug)]
pub struct WaypointSource {
    pub eid: i32,
    pub uuid: Uuid,
    pub icon: WaypointIcon,
}

/// `WaypointManager` for one level.
#[derive(Default)]
pub struct WaypointManager {
    pub sources: Vec<WaypointSource>,
    pub receivers: Vec<i32>,
    pub rows: BTreeMap<i32, ReceiverRows>,
    /// O(1) `source.eid -> index in self.sources`.
    pub source_by_eid: FxHashMap<i32, usize>,
    /// Dense parallel transmitter snapshots aligned 1:1 with `self.sources`.
    pub snaps: Vec<TransmitterSnap>,
    /// Whether `self.snaps` is currently synchronized with `ServerState::players`.
    pub snaps_valid: bool,
}

impl WaypointManager {
    pub fn sources(&self) -> &[WaypointSource] {
        &self.sources
    }

    #[inline]
    pub fn invalidate_snaps(&mut self) {
        self.snaps_valid = false;
    }

    #[inline]
    pub fn rebuild_source_index(&mut self) {
        self.source_by_eid.clear();
        self.source_by_eid.reserve(self.sources.len());
        for (i, s) in self.sources.iter().enumerate() {
            self.source_by_eid.insert(s.eid, i);
        }
    }

    #[inline]
    pub fn source_idx_of(&self, eid: i32) -> Option<usize> {
        if self.source_by_eid.len() == self.sources.len() {
            self.source_by_eid.get(&eid).copied()
        } else {
            self.sources.iter().position(|s| s.eid == eid)
        }
    }

    #[inline]
    pub fn has_source(&self, eid: i32) -> bool {
        self.source_idx_of(eid).is_some()
    }

    pub fn connections(&self) -> impl Iterator<Item = &Connection> {
        self.rows.values().flat_map(|rows| rows.iter())
    }

    pub fn hash_order(&self) -> Vec<usize> {
        let mut order = Vec::with_capacity(self.sources.len());
        let mut by_hash: Vec<(i32, usize)> = self
            .sources
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let u = s.uuid.as_u128();
                let msb = (u >> 64) as u64;
                let lsb = u as u64;
                let h = (msb >> 32) as u32 ^ msb as u32 ^ (lsb >> 32) as u32 ^ lsb as u32;
                (h as i32, i)
            })
            .collect();
        by_hash.sort_by_key(|(h, i)| (*h, *i));
        order.extend(by_hash.into_iter().map(|(_, i)| i));
        order
    }
}
