//! `GossipContainer` — the villager gossip/reputation store.
//!
//! Vanilla anchors:
//! - `GossipContainer` — entries are `(target uuid, gossip type)
//!   -> i32`; `add` merges with `mergeValuesForAddition`, then
//!   `makeSureValueIsntTooHighOrTooLow` clamps to the type's `max` and
//!   discards anything below `2`; `decay` subtracts
//!   `decayPerDay` per entry and drops sub-`2` leftovers;
//!   `transferFrom` picks `maxCount` weighted entries, subtracts
//!   `decayPerTransfer`, keeps those still `>= 2`, and merges duplicates by
//!   `Math.max`; `getReputation` sums `value * weight`
//!   over the matching types.
//! - `GossipType` — `(weight, max, decayPerDay, decayPerTransfer)`:
//!   `major_negative (-5, 100, 10, 10)`, `minor_negative (-1, 200, 20, 20)`,
//!   `minor_positive (1, 25, 1, 5)`, `major_positive (5, 20, 0, 20)`,
//!   `trading (1, 25, 2, 20)`.
//! - The persisted shape is the `Gossips` list of
//!   `{Target: [I;4], Type: string, Value: int}`
//!   (`GossipContainer.GossipEntry.CODEC`); the NBT glue lives in
//!   `living.rs` (read/write arms), this module is the plain data structure.
//!
//! Iteration order is `FxHashMap`-deterministic for the same insertion
//! sequence — the transfer selection builds its weight ranges in iteration
//! order, and the port prefers a reproducible draw over Java's hash order.

use rustc_hash::FxHashMap;
use uuid::Uuid;

/// `GossipType` (`GossipType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GossipType {
    MajorNegative,
    MinorNegative,
    MinorPositive,
    MajorPositive,
    Trading,
}

impl GossipType {
    /// `GossipType.values()` order.
    pub const ALL: [GossipType; 5] = [
        GossipType::MajorNegative,
        GossipType::MinorNegative,
        GossipType::MinorPositive,
        GossipType::MajorPositive,
        GossipType::Trading,
    ];

    /// `StringRepresentable.getSerializedName`.
    pub fn id(self) -> &'static str {
        match self {
            GossipType::MajorNegative => "major_negative",
            GossipType::MinorNegative => "minor_negative",
            GossipType::MinorPositive => "minor_positive",
            GossipType::MajorPositive => "major_positive",
            GossipType::Trading => "trading",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.id() == id)
    }

    /// `GossipType.weight`.
    pub fn weight(self) -> i32 {
        match self {
            GossipType::MajorNegative => -5,
            GossipType::MinorNegative => -1,
            GossipType::MinorPositive => 1,
            GossipType::MajorPositive => 5,
            GossipType::Trading => 1,
        }
    }

    /// `GossipType.max`.
    pub fn max(self) -> i32 {
        match self {
            GossipType::MajorNegative => 100,
            GossipType::MinorNegative => 200,
            GossipType::MinorPositive => 25,
            GossipType::MajorPositive => 20,
            GossipType::Trading => 25,
        }
    }

    /// `GossipType.decayPerDay` (`GossipType`): `MAJOR_NEGATIVE` and
    /// `MINOR_NEGATIVE` differ here (10 vs 20) exactly as they do for
    /// `decayPerTransfer`.
    pub fn decay_per_day(self) -> i32 {
        match self {
            GossipType::MajorNegative => 10,
            GossipType::MinorNegative => 20,
            GossipType::MinorPositive => 1,
            GossipType::MajorPositive => 0,
            GossipType::Trading => 2,
        }
    }

    /// `GossipType.decayPerTransfer`.
    pub fn decay_per_transfer(self) -> i32 {
        match self {
            GossipType::MajorNegative => 10,
            GossipType::MinorNegative => 20,
            GossipType::MinorPositive => 5,
            GossipType::MajorPositive => 20,
            GossipType::Trading => 20,
        }
    }
}

/// One `EntityGossips` — the per-target type map.
pub type EntityGossips = FxHashMap<GossipType, i32>;

/// `GossipContainer` (`GossipContainer`).
#[derive(Clone, Debug, Default)]
pub struct GossipContainer {
    gossips: FxHashMap<Uuid, EntityGossips>,
}

impl GossipContainer {
    pub fn new() -> Self {
        Self::default()
    }

    /// `GossipContainer(List<GossipEntry>)`.
    pub fn from_entries(
        entries: impl IntoIterator<Item = (Uuid, GossipType, i32)>,
    ) -> Self {
        let mut container = Self::new();
        for (target, ty, value) in entries {
            container
                .gossips
                .entry(target)
                .or_default()
                .insert(ty, value);
        }
        container
    }

    /// `decay()`.
    pub fn decay(&mut self) {
        self.gossips.retain(|_, entity| {
            entity.retain(|ty, value| {
                let new_value = *value - ty.decay_per_day();
                if new_value < 2 {
                    return false;
                }
                *value = new_value;
                true
            });
            !entity.is_empty()
        });
    }

    /// `getReputation(uuid, predicate)`.
    pub fn get_reputation(&self, entity: Uuid, types: impl Fn(GossipType) -> bool) -> i32 {
        self.gossips
            .get(&entity)
            .map(|e| {
                e.iter()
                    .filter(|(ty, _)| types(**ty))
                    .map(|(ty, value)| value * ty.weight())
                    .sum()
            })
            .unwrap_or(0)
    }

    /// `add(target, type, amount)`.
    pub fn add(&mut self, target: Uuid, ty: GossipType, amount: i32) {
        let entity = self.gossips.entry(target).or_default();
        let old = entity.get(&ty).copied().unwrap_or(0);
        // `mergeValuesForAddition`.
        let sum = old + amount;
        let merged = if sum > ty.max() { ty.max().max(old) } else { sum };
        entity.insert(ty, merged);
        // `makeSureValueIsntTooLowOrTooHigh`.
        let value = *entity.get(&ty).unwrap_or(&0);
        if value > ty.max() {
            entity.insert(ty, ty.max());
        }
        if value < 2 {
            entity.remove(&ty);
        }
        if entity.is_empty() {
            self.gossips.remove(&target);
        }
    }

    /// `remove(target, type, amount)` — `add` with the sign
    /// flipped.
    pub fn remove_amount(&mut self, target: Uuid, ty: GossipType, amount: i32) {
        self.add(target, ty, -amount);
    }

    /// `putAll(container)`.
    pub fn put_all(&mut self, other: &GossipContainer) {
        for (target, entries) in &other.gossips {
            let entity = self.gossips.entry(*target).or_default();
            for (ty, value) in entries {
                entity.insert(*ty, *value);
            }
        }
    }

    /// `copy()`.
    pub fn copy(&self) -> GossipContainer {
        let mut container = GossipContainer::new();
        container.put_all(self);
        container
    }

    pub fn is_empty(&self) -> bool {
        self.gossips.is_empty()
    }

    /// `unpack()` — flat `(target, type, value)` entries in
    /// iteration order.
    pub fn unpack(&self) -> Vec<(Uuid, GossipType, i32)> {
        self.gossips
            .iter()
            .flat_map(|(target, entries)| {
                entries.iter().map(|(ty, value)| (*target, *ty, *value))
            })
            .collect()
    }

    /// `selectGossipsForTransfer(random, maxCount)` — the
    /// weighted pick over `|value * weight|`.
    fn select_gossips_for_transfer(
        &self,
        random: &mut dyn mc_ai::RandomSource,
        max_count: i32,
    ) -> Vec<(Uuid, GossipType, i32)> {
        let entries = self.unpack();
        if entries.is_empty() {
            return Vec::new();
        }
        // `rangesEnd += |gossip.weightedValue()|; ranges[i] = rangesEnd - 1`.
        let mut ranges = Vec::with_capacity(entries.len());
        let mut ranges_end = 0i32;
        for (_, ty, value) in &entries {
            ranges_end += (value * ty.weight()).abs();
            ranges.push(ranges_end - 1);
        }
        let mut results: Vec<(Uuid, GossipType, i32)> = Vec::new();
        // `Math.abs` sum can never be zero for stored (>= 2) values.
        if ranges_end <= 0 {
            return results;
        }
        for _ in 0..max_count {
            let choice = random.next_int(ranges_end);
            // `Arrays.binarySearch(ranges, choice)`: the first range whose
            // end is >= choice (cumulative ends are strictly increasing, so
            // "found" and "insertion point" agree).
            let index = match ranges.binary_search(&choice) {
                Ok(i) => i,
                Err(i) => i,
            };
            let entry = entries[index.min(entries.len() - 1)];
            if !results.contains(&entry) {
                results.push(entry);
            }
        }
        results
    }

    /// `transferFrom(source, random, maxCount)` (`GossipContainer`,
    /// 26.3). Returns the number of gossips the draw selected
    /// (`newGossips.size()`), before the decay floor; `Villager.gossip`
    /// reprices on `> 0` (`Villager`).
    pub fn transfer_from(
        &mut self,
        source: &GossipContainer,
        random: &mut dyn mc_ai::RandomSource,
        max_count: i32,
    ) -> i32 {
        let selected = source.select_gossips_for_transfer(random, max_count);
        let count = selected.len() as i32;
        for (target, ty, value) in selected {
            let decayed = value - ty.decay_per_transfer();
            if decayed >= 2 {
                let entity = self.gossips.entry(target).or_default();
                // `mergeValuesForTransfer` = `Math.max`.
                let merged = entity.get(&ty).copied().map_or(decayed, |old| old.max(decayed));
                entity.insert(ty, merged);
            }
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws the first range every time and counts the draws
    /// (`selectGossipsForTransfer` draws `maxCount` times).
    struct FirstRange {
        draws: u32,
    }

    impl mc_ai::RandomSource for FirstRange {
        fn next_int(&mut self, bound: i32) -> i32 {
            assert!(bound > 0, "transfer draws over the positive range total");
            self.draws += 1;
            0
        }

        fn next_float(&mut self) -> f32 {
            0.0
        }
    }

    fn value(c: &GossipContainer, target: Uuid, ty: GossipType) -> Option<i32> {
        c.unpack()
            .into_iter()
            .find(|(t, g, _)| *t == target && *g == ty)
            .map(|(_, _, v)| v)
    }

    fn uuid(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    /// `add` → `mergeValuesForAddition` (`GossipContainer`): a
    /// sum over `type.max` keeps `max(type.max, oldValue)`.
    #[test]
    fn add_clamps_to_the_type_max_and_keeps_the_old_value_on_overflow() {
        let u = uuid(1);
        let mut c = GossipContainer::new();
        c.add(u, GossipType::MajorPositive, 15);
        c.add(u, GossipType::MajorPositive, 10);
        assert_eq!(value(&c, u, GossipType::MajorPositive), Some(20), "25 > max 20 → max(20, 15)");
        c.add(u, GossipType::Trading, 20);
        c.add(u, GossipType::Trading, 20);
        assert_eq!(value(&c, u, GossipType::Trading), Some(25), "40 > max 25 → max(25, 20)");
        c.add(u, GossipType::MajorNegative, 60);
        c.add(u, GossipType::MajorNegative, 60);
        assert_eq!(value(&c, u, GossipType::MajorNegative), Some(100), "120 > max 100 → max(100, 60)");
    }

    /// `makeSureValueIsntTooLowOrTooHigh`: a value under 2 is
    /// removed, and an entity left empty leaves the map.
    #[test]
    fn add_below_two_discards_the_entry_and_its_empty_entity() {
        let u = uuid(2);
        let mut c = GossipContainer::new();
        c.add(u, GossipType::Trading, 1);
        assert!(c.is_empty(), "a value of 1 is discarded and the entity goes with it");
        c.add(u, GossipType::Trading, 3);
        c.remove_amount(u, GossipType::Trading, 2);
        assert_eq!(value(&c, u, GossipType::Trading), None, "3 - 2 = 1 is under 2 → discarded");
    }

    /// `decay` (`GossipContainer`): each type drops by its
    /// `decayPerDay`; values under 2 are removed; empty entities leave.
    #[test]
    fn decay_subtracts_the_daily_amount_and_drops_values_under_two() {
        let (a, b) = (uuid(3), uuid(4));
        let mut c = GossipContainer::from_entries([
            (a, GossipType::Trading, 3),
            (b, GossipType::MinorPositive, 25),
            (b, GossipType::MajorPositive, 20),
        ]);
        c.decay();
        assert_eq!(value(&c, a, GossipType::Trading), None, "3 - 2 = 1 is dropped");
        assert!(c.unpack().iter().all(|(t, _, _)| *t != a), "the emptied entity leaves the map");
        assert_eq!(value(&c, b, GossipType::MinorPositive), Some(24), "decayPerDay 1");
        assert_eq!(value(&c, b, GossipType::MajorPositive), Some(20), "major positive does not decay");
    }

    /// `GossipType` decay values (`GossipType`): `MAJOR_NEGATIVE` is
    /// `(weight -5, max 100, decayPerDay 10, decayPerTransfer 10)` and
    /// `MINOR_NEGATIVE` is `(weight -1, max 200, decayPerDay 20,
    /// decayPerTransfer 20)` — the two negatives do not share a daily rate.
    #[test]
    fn the_negative_gossip_types_decay_by_their_own_daily_amounts() {
        assert_eq!(GossipType::MajorNegative.decay_per_day(), 10);
        assert_eq!(GossipType::MinorNegative.decay_per_day(), 20);
        let u = uuid(10);
        let mut c = GossipContainer::from_entries([
            (u, GossipType::MajorNegative, 100),
            (u, GossipType::MinorNegative, 100),
        ]);
        c.decay();
        assert_eq!(value(&c, u, GossipType::MajorNegative), Some(90), "100 - decayPerDay 10");
        assert_eq!(value(&c, u, GossipType::MinorNegative), Some(80), "100 - decayPerDay 20");
    }

    /// `getReputation`: `value * weight` summed over the types.
    #[test]
    fn reputation_weights_each_type_by_its_weight() {
        let u = uuid(5);
        let c = GossipContainer::from_entries([
            (u, GossipType::MajorNegative, 10),
            (u, GossipType::MinorPositive, 3),
            (u, GossipType::Trading, 4),
        ]);
        assert_eq!(c.get_reputation(u, |_| true), -50 + 3 + 4);
        assert_eq!(c.get_reputation(u, |t| t != GossipType::MajorNegative), 3 + 4);
        assert_eq!(c.get_reputation(uuid(6), |_| true), 0, "no entity → 0");
    }

    /// `transferFrom`: the picked entry loses its
    /// `decayPerTransfer` and merges into the target by `Math.max`; the
    /// selection draws `maxCount` times (here all draws pick the one entry,
    /// so the duplicates collapse).
    #[test]
    fn transfer_takes_the_decayed_value_and_merges_by_max() {
        let u = uuid(7);
        let source = GossipContainer::from_entries([(u, GossipType::Trading, 25)]);
        let mut rng = FirstRange { draws: 0 };
        let mut dest = GossipContainer::from_entries([(u, GossipType::Trading, 9)]);
        dest.transfer_from(&source, &mut rng, 10);
        assert_eq!(rng.draws, 10, "maxCount draws over the weighted ranges");
        assert_eq!(value(&dest, u, GossipType::Trading), Some(9), "max(9, 25 - 20 = 5)");
        assert_eq!(value(&source, u, GossipType::Trading), Some(25), "the source is untouched");

        let mut fresh = GossipContainer::new();
        fresh.transfer_from(&source, &mut FirstRange { draws: 0 }, 1);
        assert_eq!(value(&fresh, u, GossipType::Trading), Some(5), "a fresh target takes 25 - 20");
    }

    /// `transferFrom` keeps a decayed value only while it is at least 2.
    #[test]
    fn transfer_discards_a_value_that_decays_under_two() {
        let u = uuid(8);
        let source = GossipContainer::from_entries([(u, GossipType::Trading, 21)]);
        let mut dest = GossipContainer::new();
        dest.transfer_from(&source, &mut FirstRange { draws: 0 }, 3);
        assert!(dest.is_empty(), "21 - 20 = 1 < 2 is not transferred");
    }

    /// `putAll` copies each type's value over, without the
    /// `add` clamp (the NBT load path, `Villager.readAdditionalSaveData`).
    #[test]
    fn put_all_overwrites_each_type_without_clamping() {
        let u = uuid(9);
        let mut dest = GossipContainer::from_entries([(u, GossipType::MinorPositive, 5)]);
        let source = GossipContainer::from_entries([(u, GossipType::MinorPositive, 30)]);
        dest.put_all(&source);
        assert_eq!(value(&dest, u, GossipType::MinorPositive), Some(30));
        assert_eq!(value(&dest.copy(), u, GossipType::MinorPositive), Some(30), "copy keeps it");
    }
}
