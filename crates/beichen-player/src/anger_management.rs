//! `AngerManagement` + `AngerLevel` —
//! `AngerManagement` and
//! `AngerLevel` (26.2).
//!
//! One warden's suspect anger: per-entity anger values that decay one point
//! per `tick` (the warden calls it every 20 ticks —
//! `Warden.ANGERMANAGEMENT_TICK_DELAY`), suspects that unload park their
//! anger by UUID (`angerByUuid`) until they resolve again, and the sort
//! order that picks the warden's active suspect (`getTopSuspect`): angry
//! suspects first, then players, then the highest anger.

use mc_nbt::{Compound, List, Tag};
use uuid::Uuid;

/// `AngerLevel` (`AngerLevel`): the anger thresholds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AngerLevel {
    /// `CALM(0)`.
    Calm,
    /// `AGITATED(40)`.
    Agitated,
    /// `ANGRY(80)`.
    Angry,
}

impl AngerLevel {
    /// `getMinimumAnger`.
    pub fn minimum_anger(self) -> i32 {
        match self {
            AngerLevel::Calm => 0,
            AngerLevel::Agitated => 40,
            AngerLevel::Angry => 80,
        }
    }

    /// `byAnger` over `SORTED_LEVELS` (descending).
    pub fn by_anger(anger: i32) -> AngerLevel {
        if anger >= AngerLevel::Angry.minimum_anger() {
            AngerLevel::Angry
        } else if anger >= AngerLevel::Agitated.minimum_anger() {
            AngerLevel::Agitated
        } else {
            AngerLevel::Calm
        }
    }

    /// `isAngry`.
    pub fn is_angry(self) -> bool {
        self == AngerLevel::Angry
    }

    /// `getAmbientSound` — the registry name.
    pub fn ambient_sound(self) -> &'static str {
        match self {
            AngerLevel::Calm => "minecraft:entity.warden.ambient",
            AngerLevel::Agitated => "minecraft:entity.warden.agitated",
            AngerLevel::Angry => "minecraft:entity.warden.angry",
        }
    }

    /// `getListeningSound` — the registry name.
    pub fn listening_sound(self) -> &'static str {
        match self {
            AngerLevel::Calm => "minecraft:entity.warden.listening",
            AngerLevel::Agitated | AngerLevel::Angry => {
                "minecraft:entity.warden.listening_angry"
            }
        }
    }
}

/// `AngerManagement.MAX_ANGER` (`AngerManagement`).
pub const MAX_ANGER: i32 = 150;
/// `CONVERSION_DELAY` — the uuid→entity conversion cadence.
pub const CONVERSION_DELAY: i32 = 2;
/// `DEFAULT_ANGER_DECREASE` — one point per `tick`.
const DEFAULT_ANGER_DECREASE: i32 = 1;

/// One suspect (`suspects` + `angerBySuspect`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suspect {
    /// `Entity.getId` — the live entity handle half.
    pub eid: i32,
    /// `Entity.getUUID` (`SUSPECT_ANGER_PAIR`).
    pub uuid: Uuid,
    /// `angerBySuspect`'s value.
    pub anger: i32,
    /// `entity instanceof Player` — the sort's player preference.
    pub is_player: bool,
}

/// One suspect's live state for [`AngerManagement::tick`] — vanilla's
/// `validEntity.test(entity) && removalReason == null` pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuspectTick {
    /// Loaded and passing the filter: the anger decays.
    Valid,
    /// Loaded but failing the filter (or removed): the suspect is dropped
    /// and its anger does **not** move to the uuid map.
    Invalid,
    /// Not loaded (`CHANGED_DIMENSION`/`UNLOADED_*`): the
    /// suspect is dropped and `anger - 1` moves to the uuid map.
    Unloaded,
}

/// `AngerManagement` (`AngerManagement`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AngerManagement {
    /// `suspects` + `angerBySuspect`, kept in the sorter's order
    /// (the sort is stable across `sortAndUpdateHighestAnger` calls).
    pub suspects: Vec<Suspect>,
    /// `angerByUuid` — parked suspects (unloaded/offline).
    pub by_uuid: Vec<(Uuid, i32)>,
    /// `conversionDelay` — vanilla rolls 0..=2 from a thread-local
    /// RNG at construction; the port starts at 0 (the first conversion runs
    /// on the first `tick`).
    pub conversion_delay: i32,
    /// `highestAnger` — the anger of the top suspect
    /// (`sortAndUpdateHighestAnger`).
    pub highest_anger: i32,
}

impl AngerManagement {
    /// `new AngerManagement(filter, angerByUuid)`.
    pub fn new(by_uuid: Vec<(Uuid, i32)>) -> Self {
        Self {
            suspects: Vec::new(),
            by_uuid,
            conversion_delay: 0,
            highest_anger: 0,
        }
    }

    /// `tick`:
    /// * the uuid→entity conversion every `CONVERSION_DELAY` ticks
    ///   (`convertFromUuids`);
    /// * uuid anger decays one per tick and drops at ≤1;
    /// * suspect anger decays one per tick while valid, else the suspect is
    ///   dropped — an unloaded suspect parks `anger - 1` by uuid
    ///   ;
    /// * the sort + `highestAnger` refresh.
    pub fn tick(
        &mut self,
        mut find_by_uuid: impl FnMut(&Uuid) -> Option<i32>,
        mut suspect_state: impl FnMut(i32) -> SuspectTick,
    ) {
        self.conversion_delay -= 1;
        if self.conversion_delay <= 0 {
            self.convert_from_uuids(&mut find_by_uuid);
            self.conversion_delay = CONVERSION_DELAY;
        }
        // `angerByUuid` decay.
        self.by_uuid.retain_mut(|(_, anger)| {
            if *anger <= 1 {
                false
            } else {
                *anger -= DEFAULT_ANGER_DECREASE;
                true
            }
        });
        // Suspect decay + drop.
        let mut kept = Vec::with_capacity(self.suspects.len());
        for s in self.suspects.drain(..) {
            match suspect_state(s.eid) {
                SuspectTick::Valid if s.anger > 1 => kept.push(Suspect {
                    anger: s.anger - DEFAULT_ANGER_DECREASE,
                    ..s
                }),
                SuspectTick::Valid => {}
                SuspectTick::Invalid => {}
                SuspectTick::Unloaded => {
                    if s.anger > 1 {
                        self.by_uuid.push((s.uuid, s.anger - DEFAULT_ANGER_DECREASE));
                    }
                }
            }
        }
        self.suspects = kept;
        self.sort_and_update_highest_anger();
    }

    /// `convertFromUuids` — a parked suspect whose entity
    /// resolves again rejoins the live list.
    fn convert_from_uuids(&mut self, find_by_uuid: &mut impl FnMut(&Uuid) -> Option<i32>) {
        let mut moved = Vec::new();
        self.by_uuid.retain(|(uuid, anger)| match find_by_uuid(uuid) {
            Some(eid) => {
                moved.push((eid, *uuid, *anger));
                false
            }
            None => true,
        });
        for (eid, uuid, anger) in moved {
            self.suspects.push(Suspect {
                eid,
                uuid,
                anger,
                is_player: false,
            });
        }
    }

    /// `increaseAnger`. A new suspect merges its parked uuid
    /// anger **unclamped** (`currentAnger += serializedAnger`) —
    /// vanilla's exact quirk; a known suspect clamps at [`MAX_ANGER`].
    /// Returns the suspect's new anger.
    pub fn increase_anger(&mut self, suspect: &Suspect, increment: i32) -> i32 {
        let current = match self.suspects.iter_mut().find(|s| s.eid == suspect.eid) {
            Some(s) => {
                s.anger = (s.anger + increment).min(MAX_ANGER);
                s.is_player = suspect.is_player;
                s.anger
            }
            None => {
                let base = increment.min(MAX_ANGER).max(0);
                let parked = self
                    .by_uuid
                    .iter()
                    .position(|(u, _)| *u == suspect.uuid)
                    .map(|i| self.by_uuid.remove(i).1)
                    .unwrap_or(0);
                let anger = base + parked;
                self.suspects.push(Suspect {
                    eid: suspect.eid,
                    uuid: suspect.uuid,
                    anger,
                    is_player: suspect.is_player,
                });
                anger
            }
        };
        self.sort_and_update_highest_anger();
        current
    }

    /// `clearAnger`.
    pub fn clear_anger(&mut self, eid: i32) {
        self.suspects.retain(|s| s.eid != eid);
        self.sort_and_update_highest_anger();
    }

    /// `getActiveAnger` — the target's own anger when given,
    /// else `highestAnger`.
    pub fn get_active_anger(&self, current_target: Option<i32>) -> i32 {
        match current_target {
            Some(t) => self
                .suspects
                .iter()
                .find(|s| s.eid == t)
                .map(|s| s.anger)
                .unwrap_or(0),
            None => self.highest_anger,
        }
    }

    /// `getActiveEntity` over `getTopSuspect` —
    /// the first sorted suspect passing the host's `canTargetEntity` filter.
    pub fn get_active_entity(&self, mut filter: impl FnMut(&Suspect) -> bool) -> Option<i32> {
        self.suspects
            .iter()
            .find(|s| filter(s))
            .map(|s| s.eid)
    }

    /// `sortAndUpdateHighestAnger` ( + the `Sorter`):
    /// angry suspects first, then players, then the higher anger; and
    /// `highestAnger` = the top anger among the suspects (the sorter's
    /// compare raises it to `max(anger1, anger2)`).
    fn sort_and_update_highest_anger(&mut self) {
        self.suspects.sort_by(|a, b| {
            let a_angry = AngerLevel::by_anger(a.anger).is_angry();
            let b_angry = AngerLevel::by_anger(b.anger).is_angry();
            a_angry
                .cmp(&b_angry)
                .reverse()
                .then(a.is_player.cmp(&b.is_player).reverse())
                .then(b.anger.cmp(&a.anger))
        });
        self.highest_anger = self.suspects.iter().map(|s| s.anger).max().unwrap_or(0);
    }

    /// `AngerManagement.codec`'s decode (`SUSPECT_ANGER_PAIR` list under
    /// `suspects`) — every pair starts parked by uuid
    /// (`convertFromUuids` resolves them).
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut by_uuid = Vec::new();
        if let Some(list) = tag.get_list("suspects") {
            for entry in list.iter() {
                let Some(entry) = entry.as_compound() else { continue };
                let Some(uuid) = entry.get("uuid").and_then(tag_uuid) else {
                    continue;
                };
                let anger = match entry.get("anger") {
                    Some(Tag::Int(i)) => *i,
                    _ => 0,
                };
                by_uuid.push((uuid, anger));
            }
        }
        Self::new(by_uuid)
    }

    /// `createUuidAngerPairs` — live suspects + parked suspects
    /// under `suspects` (`codec`'s `lenientOptionalFieldOf`).
    pub fn to_nbt(&self) -> Compound {
        let mut list = List::from_vec(Vec::new());
        for s in &self.suspects {
            list.push(Tag::Compound(suspect_pair(&s.uuid, s.anger)));
        }
        for (uuid, anger) in &self.by_uuid {
            list.push(Tag::Compound(suspect_pair(uuid, *anger)));
        }
        let mut tag = Compound::new();
        tag.put_list("suspects", list);
        tag
    }
}

fn suspect_pair(uuid: &Uuid, anger: i32) -> Compound {
    let mut c = Compound::new();
    c.insert("uuid", Tag::IntArray(uuid_to_int_array(uuid)));
    c.insert("anger", Tag::Int(anger));
    c
}

/// `UUIDUtil.uuidToIntArray`: msb high, msb low, lsb high, lsb low.
fn uuid_to_int_array(uuid: &Uuid) -> Vec<i32> {
    let bits = uuid.as_u128();
    let msb = (bits >> 64) as u64;
    let lsb = bits as u64;
    vec![(msb >> 32) as i32, msb as i32, (lsb >> 32) as i32, lsb as i32]
}

/// `UUIDUtil.CODEC`'s int-array decode (inverse of [`uuid_to_int_array`]).
fn tag_uuid(tag: &Tag) -> Option<Uuid> {
    let Tag::IntArray(v) = tag else { return None };
    if v.len() != 4 {
        return None;
    }
    let msb = ((v[0] as u32 as u64) << 32) | (v[1] as u32 as u64);
    let lsb = ((v[2] as u32 as u64) << 32) | (v[3] as u32 as u64);
    Some(Uuid::from_u128(((msb as u128) << 64) | lsb as u128))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uuid(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn suspect(eid: i32, u: Uuid, is_player: bool) -> Suspect {
        Suspect {
            eid,
            uuid: u,
            anger: 0,
            is_player,
        }
    }

    #[test]
    fn anger_levels_by_threshold() {
        assert_eq!(AngerLevel::by_anger(0), AngerLevel::Calm);
        assert_eq!(AngerLevel::by_anger(39), AngerLevel::Calm);
        assert_eq!(AngerLevel::by_anger(40), AngerLevel::Agitated);
        assert_eq!(AngerLevel::by_anger(79), AngerLevel::Agitated);
        assert_eq!(AngerLevel::by_anger(80), AngerLevel::Angry);
        assert!(AngerLevel::Angry.is_angry());
        assert!(!AngerLevel::Agitated.is_angry());
    }

    #[test]
    fn increase_clamps_and_merges_parked_anger() {
        let mut m = AngerManagement::default();
        // A known suspect clamps at MAX_ANGER.
        assert_eq!(m.increase_anger(&suspect(1, uuid(1), false), 100), 100);
        assert_eq!(m.increase_anger(&suspect(1, uuid(1), false), 100), MAX_ANGER);
        // A new suspect merges the parked uuid anger unclamped.
        m.by_uuid.push((uuid(2), 30));
        assert_eq!(m.increase_anger(&suspect(2, uuid(2), false), 50), 80);
        assert!(m.by_uuid.is_empty(), "the parked anger joined the suspect");
    }

    #[test]
    fn tick_decays_drops_and_parks() {
        let mut m = AngerManagement::default();
        m.increase_anger(&suspect(1, uuid(1), false), 100);
        m.increase_anger(&suspect(2, uuid(2), false), 50);
        m.increase_anger(&suspect(3, uuid(3), false), 50);
        // Tick 1: every suspect decays one.
        m.tick(|_| None, |_| SuspectTick::Valid);
        let anger = |m: &AngerManagement, eid: i32| {
            m.suspects.iter().find(|s| s.eid == eid).map(|s| s.anger)
        };
        assert_eq!(anger(&m, 1), Some(99));
        // The conversion delay is 2: tick 2 resolves nothing
        // new; suspect 2 unloads and parks `anger - 1`.
        m.tick(|_| None, |eid| {
            if eid == 2 {
                SuspectTick::Unloaded
            } else {
                SuspectTick::Valid
            }
        });
        assert_eq!(anger(&m, 2), None);
        assert_eq!(m.by_uuid, vec![(uuid(2), 48)]);
        // A parked suspect that resolves rejoins on the conversion tick.
        m.tick(|u| (*u == uuid(2)).then_some(2), |_| SuspectTick::Valid);
        assert_eq!(anger(&m, 2), Some(47));
        assert!(m.by_uuid.is_empty());
        // An invalid (loaded but filtered) suspect drops its anger.
        m.tick(|_| None, |eid| {
            if eid == 3 {
                SuspectTick::Invalid
            } else {
                SuspectTick::Valid
            }
        });
        assert_eq!(anger(&m, 3), None);
    }

    #[test]
    fn active_entity_prefers_angry_then_players_then_anger() {
        let mut m = AngerManagement::default();
        m.increase_anger(&suspect(1, uuid(1), false), 50);
        m.increase_anger(&suspect(2, uuid(2), true), 50);
        // Equal anger: the player sorts first.
        assert_eq!(m.get_active_entity(|_| true), Some(2));
        m.increase_anger(&suspect(3, uuid(3), false), 80);
        // Angry beats player.
        assert_eq!(m.get_active_entity(|_| true), Some(3));
        // `getTopSuspect` filters.
        assert_eq!(m.get_active_entity(|s| s.is_player), Some(2));
        assert_eq!(m.get_active_anger(None), 80);
        assert_eq!(m.get_active_anger(Some(1)), 50);
        m.clear_anger(3);
        assert_eq!(m.get_active_entity(|_| true), Some(2));
    }

    #[test]
    fn nbt_round_trip_parks_every_pair() {
        let mut m = AngerManagement::default();
        m.increase_anger(&suspect(1, uuid(1), false), 42);
        m.by_uuid.push((uuid(9), 7));
        let tag = m.to_nbt();
        let back = AngerManagement::from_nbt(&tag);
        // The codec shape is uuid/anger pairs (`SUSPECT_ANGER_PAIR`);
        // live suspects reload parked by uuid.
        assert_eq!(back.by_uuid.len(), 2);
        let mut pairs = back.by_uuid.clone();
        pairs.sort();
        assert_eq!(pairs, vec![(uuid(1), 42), (uuid(9), 7)]);
        assert_eq!(back.suspects.len(), 0);
    }
}
