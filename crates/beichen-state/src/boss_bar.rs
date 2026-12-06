//! `ServerBossEvent` (`ServerBossEvent`) — reusable packet-side boss bar.

use beichen_player::conn::ConnExt;
use beichen_player::Player;
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::text::Text;
use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::domains::PlayerSet;

/// Minimal lookup abstraction so `BossBar` methods work directly on
/// `&PlayerSet`, `&FxHashMap<i32, Player>`, or `&Server` without coupling
/// `beichen-state` to `Server`.
pub trait PlayerLookup {
    fn lookup_player(&self, eid: i32) -> Option<&Player>;
}

impl PlayerLookup for FxHashMap<i32, Player> {
    #[inline]
    fn lookup_player(&self, eid: i32) -> Option<&Player> {
        self.get(&eid)
    }
}

impl PlayerLookup for PlayerSet {
    #[inline]
    fn lookup_player(&self, eid: i32) -> Option<&Player> {
        self.players.get(&eid)
    }
}

/// One tracked player set + bar state.
pub struct BossBar {
    pub id: Uuid,
    pub name: Text,
    pub progress: f32,
    pub visible: bool,
    pub color: up::BossBarColor,
    pub overlay: up::BossBarOverlay,
    pub properties: up::BossBarProperties,
    /// Player eids currently subscribed (`ServerBossEvent.players`).
    pub players: Vec<i32>,
}

impl BossBar {
    pub fn new(
        name: Text,
        color: up::BossBarColor,
        overlay: up::BossBarOverlay,
        properties: up::BossBarProperties,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            name,
            progress: 1.0,
            visible: true,
            color,
            overlay,
            properties,
            players: Vec::new(),
        }
    }

    /// `Mth.createInsecureUUID(random)` — the wither's / raid's bar id.
    pub fn insecure_uuid(random_most: i64, random_least: i64) -> Uuid {
        let most = (random_most & -61441i64) | 16384i64;
        let least = (random_least & 4611686018427387903i64) | -9223372036854775808i64;
        Uuid::from_u64_pair(most as u64, least as u64)
    }

    fn send(players: &impl PlayerLookup, eid: i32, pkt: &up::BossEvent) {
        if let Some(p) = players.lookup_player(eid) {
            p.conn.send(up::BossEvent::ID, pkt);
        }
    }

    /// `ServerBossEvent.broadcast` — only while visible.
    pub fn broadcast(&self, players: &impl PlayerLookup, pkt: impl Fn(Uuid) -> up::BossEvent) {
        if !self.visible {
            return;
        }
        for eid in &self.players {
            Self::send(players, *eid, &pkt(self.id));
        }
    }

    /// `ServerBossEvent.addPlayer`.
    pub fn add_player(&mut self, players: &impl PlayerLookup, eid: i32) {
        if self.players.contains(&eid) {
            return;
        }
        self.players.push(eid);
        if self.visible {
            let pkt = up::BossEvent::add(
                self.id,
                self.name.clone(),
                self.progress,
                self.color,
                self.overlay,
                self.properties,
            );
            Self::send(players, eid, &pkt);
        }
    }

    /// `ServerBossEvent.removePlayer`.
    pub fn remove_player(&mut self, players: &impl PlayerLookup, eid: i32) {
        if let Some(i) = self.players.iter().position(|p| *p == eid) {
            self.players.remove(i);
            if self.visible {
                Self::send(players, eid, &up::BossEvent::remove(self.id));
            }
        }
    }

    /// `ServerBossEvent.setVisible`.
    pub fn set_visible(&mut self, players: &impl PlayerLookup, visible: bool) {
        if visible == self.visible {
            return;
        }
        self.visible = visible;
        for eid in self.players.clone() {
            let pkt = if visible {
                up::BossEvent::add(
                    self.id,
                    self.name.clone(),
                    self.progress,
                    self.color,
                    self.overlay,
                    self.properties,
                )
            } else {
                up::BossEvent::remove(self.id)
            };
            Self::send(players, eid, &pkt);
        }
    }

    /// `ServerBossEvent.setProgress`.
    pub fn set_progress(&mut self, players: &impl PlayerLookup, progress: f32) {
        if progress != self.progress {
            self.progress = progress;
            self.broadcast(players, |id| up::BossEvent::update_progress(id, progress));
        }
    }

    /// `ServerBossEvent.setName`.
    pub fn set_name(&mut self, players: &impl PlayerLookup, name: Text) {
        if name != self.name {
            self.name = name;
            self.broadcast(players, |id| up::BossEvent::update_name(id, self.name.clone()));
        }
    }

    /// `ServerBossEvent` per-tick viewer sync. Returns true when viewer set changed.
    pub fn sync_viewers(&mut self, players: &impl PlayerLookup, seen: &[i32]) -> bool {
        let mut changed = false;
        let stale: Vec<i32> = self.players.iter().copied().filter(|e| !seen.contains(e)).collect();
        for eid in stale {
            self.remove_player(players, eid);
            changed = true;
        }
        for eid in seen {
            if !self.players.contains(eid) {
                self.add_player(players, *eid);
                changed = true;
            }
        }
        changed
    }

    /// Drop the bar from every viewer.
    pub fn remove_all(&mut self, players: &impl PlayerLookup) {
        for eid in self.players.clone() {
            Self::send(players, eid, &up::BossEvent::remove(self.id));
        }
        self.players.clear();
        self.visible = false;
    }
}
