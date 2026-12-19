use std::collections::BTreeMap;

use beichen_replay::{INV_SLOTS, InvDelta};

use super::{ENGINE, Engine};

// Tick, inventory slot, then (item ID, count, metadata ID) before and after.
type Record = [u32; 8];

#[derive(Default)]
pub(super) struct History {
    players: BTreeMap<u16, Vec<Record>>,
    len: u32,
}

fn build(deltas: &[InvDelta], slot: u16) -> Vec<Record> {
    let mut records = Vec::new();
    for d in deltas {
        if d.player_slot != slot || d.inv_slot as usize >= INV_SLOTS || d.old_item == d.new_item {
            continue;
        }
        let (old, new) = (d.old_item, d.new_item);
        records.push([
            d.tick,
            d.inv_slot as u32,
            old.item_id as u32,
            old.count as u32,
            old.meta_id as u32,
            new.item_id as u32,
            new.count as u32,
            new.meta_id as u32,
        ]);
    }
    // Stable: multiple mutations of one slot in one tick must retain their recorded order.
    records.sort_by_key(|r| (r[0], r[1]));
    records
}

impl Engine {
    fn select_history(&mut self, slot: u32) -> *const u32 {
        self.history.len = 0;
        let Some(rep) = &self.replay else {
            return std::ptr::null();
        };
        if slot as usize >= self.player_inv.len() || rep.inv_deltas.is_empty() {
            return std::ptr::null();
        }
        let slot = slot as u16;
        let records = self.history.players.entry(slot).or_insert_with(|| {
            if rep.header.roster.iter().any(|r| r.slot == slot) {
                build(&rep.inv_deltas, slot)
            } else {
                Vec::new()
            }
        });
        self.history.len = records.len() as u32;
        if records.is_empty() {
            std::ptr::null()
        } else {
            records.as_ptr().cast()
        }
    }
}

/// Returns eight u32 words per change, valid until the next successful replay load.
#[unsafe(no_mangle)]
pub extern "C" fn history_ptr(slot: u32) -> *const u32 {
    ENGINE.with(|e| e.borrow_mut().select_history(slot))
}

/// Record count for the last history_ptr call, not the number of words.
#[unsafe(no_mangle)]
pub extern "C" fn history_len() -> u32 {
    ENGINE.with(|e| e.borrow().history.len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use beichen_replay::ItemSlot;

    #[test]
    fn filters_unrelated_invalid_and_unchanged_slots() {
        let change = InvDelta {
            tick: 0,
            player_slot: 7,
            inv_slot: 40,
            old_item: ItemSlot::EMPTY,
            new_item: ItemSlot { item_id: 321, count: 1, meta_id: 9 },
        };
        let deltas = [
            InvDelta { player_slot: 8, ..change },
            InvDelta { inv_slot: 41, ..change },
            InvDelta { old_item: change.new_item, ..change },
            change,
        ];
        assert_eq!(build(&deltas, 7), [[0, 40, 0, 0, 0, 321, 1, 9]]);
        assert!(build(&deltas, 6).is_empty());
        assert!(build(&[], 7).is_empty());
    }

    #[test]
    fn preserves_same_tick_metadata_and_count_transitions() {
        let stack = ItemSlot { item_id: 42, count: 3, meta_id: 9 };
        let renamed = ItemSlot { meta_id: 2, ..stack };
        let reduced = ItemSlot { count: 2, ..renamed };
        let change = InvDelta {
            tick: 8,
            player_slot: 1,
            inv_slot: 3,
            old_item: stack,
            new_item: renamed,
        };
        let deltas = [
            change,
            InvDelta { old_item: renamed, new_item: reduced, ..change },
            InvDelta { inv_slot: 0, new_item: ItemSlot::EMPTY, ..change },
            InvDelta { tick: 1, old_item: ItemSlot::EMPTY, new_item: stack, ..change },
        ];
        assert_eq!(build(&deltas, 1), [
            [1, 3, 0, 0, 0, 42, 3, 9],
            [8, 0, 42, 3, 9, 0, 0, 0],
            [8, 3, 42, 3, 9, 42, 3, 2],
            [8, 3, 42, 3, 2, 42, 2, 2],
        ]);
    }
}
