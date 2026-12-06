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

/// One receiver's rows (`ServerWaypointManager.connections.row(player)`).
#[derive(Default)]
pub struct ReceiverRows {
    pub list: Vec<Connection>,
    pub at: FxHashMap<Uuid, usize>,
}

impl ReceiverRows {
    pub fn iter(&self) -> std::slice::Iter<'_, Connection> {
        self.list.iter()
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn position(&self, uuid: Uuid) -> Option<usize> {
        self.at.get(&uuid).copied()
    }

    pub fn contains(&self, uuid: Uuid) -> bool {
        self.at.contains_key(&uuid)
    }

    pub fn upsert(&mut self, conn: Connection) {
        match self.position(conn.uuid) {
            Some(at) => self.list[at] = conn,
            None => {
                self.at.insert(conn.uuid, self.list.len());
                self.list.push(conn);
            }
        }
    }

    pub fn remove_at(&mut self, at: usize) {
        let c = self.list.remove(at);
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
}

impl WaypointManager {
    pub fn sources(&self) -> &[WaypointSource] {
        &self.sources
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
