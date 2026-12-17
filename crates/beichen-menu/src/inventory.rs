//! Player container state — the 46-slot `Inventory` backing container id 0
//! (moved out of `beichen_player::Player`: menu code is its only owner
//! besides the `Player.inventory` field itself).

use mc_protocol::item::ItemStack;
use rustc_hash::FxHashMap;

use crate::RemoteSlot;

/// Compact 64-bit dirty bitmask for the 46 player inventory slots (`0..46`).
///
/// Replaces `HashSet<usize>` with zero heap allocation and O(1) insert/clear/
/// iterate (yields indices in ascending order). Slots `>= 64` are ignored
/// (player inventory has 46 slots).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotDirtyMask(u64);

impl SlotDirtyMask {
    #[inline]
    pub const fn new() -> Self {
        Self(0)
    }

    #[inline]
    pub fn insert(&mut self, slot: usize) -> bool {
        if slot >= 64 {
            return false;
        }
        let bit = 1u64 << slot;
        let newly = (self.0 & bit) == 0;
        self.0 |= bit;
        newly
    }

    #[inline]
    pub fn remove(&mut self, slot: &usize) -> bool {
        let s = *slot;
        if s >= 64 {
            return false;
        }
        let bit = 1u64 << s;
        let had = (self.0 & bit) != 0;
        self.0 &= !bit;
        had
    }

    #[inline]
    pub fn contains(&self, slot: &usize) -> bool {
        let s = *slot;
        s < 64 && (self.0 & (1u64 << s)) != 0
    }

    #[inline]
    pub fn clear(&mut self) {
        self.0 = 0;
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.0.count_ones() as usize
    }

    #[inline]
    pub fn bits(&self) -> u64 {
        self.0
    }

    #[inline]
    pub fn iter(&self) -> SlotDirtyMaskIter {
        SlotDirtyMaskIter(self.0)
    }
}

impl Extend<usize> for SlotDirtyMask {
    #[inline]
    fn extend<T: IntoIterator<Item = usize>>(&mut self, iter: T) {
        for slot in iter {
            self.insert(slot);
        }
    }
}

/// Ascending slot-index iterator over [`SlotDirtyMask`].
pub struct SlotDirtyMaskIter(u64);

impl Iterator for SlotDirtyMaskIter {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        if self.0 == 0 {
            return None;
        }
        let idx = self.0.trailing_zeros() as usize;
        self.0 &= self.0 - 1;
        Some(idx)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.0.count_ones() as usize;
        (n, Some(n))
    }
}

impl ExactSizeIterator for SlotDirtyMaskIter {}

impl IntoIterator for SlotDirtyMask {
    type Item = usize;
    type IntoIter = SlotDirtyMaskIter;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        SlotDirtyMaskIter(self.0)
    }
}

impl IntoIterator for &SlotDirtyMask {
    type Item = usize;
    type IntoIter = SlotDirtyMaskIter;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        SlotDirtyMaskIter(self.0)
    }
}

/// 41-slot survival inventory (`Inventory` main 36 + armor 4 + offhand 1,
/// in `ClientboundContainerSetContentPacket` player-inventory order:
/// crafting output 0, crafting grid 1..5, armor 5..9, main 9..45,
/// offhand 45).
pub struct Inventory {
    /// `items` — the 46 container slots for container id 0.
    pub slots: [mc_protocol::item::Slot; 46],
    /// Hotbar slot 0..9 (`Inventory.selected`).
    pub selected: i32,
    /// `containerId.stateId` counter, bumped on any change.
    pub state_id: i32,
    /// Carried (cursor) stack — the player-inventory menu's `carried`
    /// (`AbstractContainerMenu.carried` for container 0).
    pub carried: mc_protocol::item::Slot,
    /// Which slots changed since the last `sync_inventory`.
    pub dirty: SlotDirtyMask,
    /// `remoteSlots` for the inventory menu (`AbstractContainerMenu`):
    /// what the client last acknowledged per slot (stack or hash).
    pub remote_slots: Vec<RemoteSlot>,
    /// `remoteCarried` for the inventory menu.
    pub remote_carried: RemoteSlot,
    /// Drag session of the inventory menu (`quickcraftStatus`/`quickcraftType`/
    /// `quickcraftSlots`). Vanilla's `InventoryMenu` persists across packets,
    /// so a drag started in one click continues in the next.
    pub qc_status: i32,
    pub qc_type: i32,
    pub qc_slots: Vec<usize>,
    /// `BundleContents.selectedItem` per flat slot (plus [`BUNDLE_CARRIED`]
    /// for the cursor). Vanilla keeps the selected index on the server-side
    /// `BundleContents` object: `BundleContents` never serializes
    /// it and `Mutable.toImmutable` copies it, so a stack alone cannot carry
    /// it. Keyed by flat inventory slot; a cleared selection removes the entry.
    pub bundle_selected: FxHashMap<usize, i32>,
    /// Bridge for the inventory extraction gesture: a client right-clicking a
    /// bundle slot to extract the scrolled-to entry sends its deselect
    /// (`ServerboundSelectBundleItem` with `-1`) immediately before the
    /// extraction click, so wiping the selection at the deselect would make
    /// every extraction take the first entry. The deselect moves the index
    /// here instead; the one click that follows either consumes it (the
    /// extraction) or drops it — see `click::clicked`.
    pub bundle_pending: FxHashMap<usize, i32>,
}

impl Default for Inventory {
    fn default() -> Self {
        Self {
            slots: std::array::from_fn(|_| mc_protocol::item::Slot::default()),
            selected: 0,
            state_id: 0,
            carried: mc_protocol::item::Slot::default(),
            dirty: SlotDirtyMask::new(),
            remote_slots: std::iter::repeat_with(RemoteSlot::placeholder).take(46).collect(),
            remote_carried: RemoteSlot::placeholder(),
            qc_status: 0,
            qc_type: 0,
            qc_slots: Vec::new(),
            bundle_selected: FxHashMap::default(),
            bundle_pending: FxHashMap::default(),
        }
    }
}

impl Inventory {
    /// Flat slot for a vanilla `Inventory.items` index (0..35 — hotbar 0..8
    /// then main rows 9..35; the flat layout stores them at 9..44 per
    /// `InventoryMenu`: main rows at flats 9..35, hotbar at flats 36..44 —
    /// `addStandardInventorySlots`: extended (indices 9..35) then hotbar
    /// (indices 0..8). Vanilla `Inventory`.
    #[inline]
    pub const fn items_slot(vanilla_index: usize) -> usize {
        debug_assert!(vanilla_index < 36);
        if vanilla_index < 9 {
            // Hotbar 0..8 → flats 36..44.
            36 + vanilla_index
        } else {
            // Main rows 9..35 → flats 9..35.
            vanilla_index
        }
    }

    /// Flat slot of the selected hotbar stack.
    #[inline]
    pub fn selected_flat(&self) -> usize {
        36 + self.selected as usize
    }

    /// `Inventory.hasRemainingSpaceForItem` (player/Inventory).
    pub(crate) fn has_remaining_space(slot_item: &ItemStack, new_item: &ItemStack) -> bool {
        !slot_item.is_empty()
            && crate::same_item_same_components(slot_item, new_item)
            && crate::is_stackable(slot_item)
            && slot_item.count < crate::max_stack_size(slot_item)
    }

    /// `Inventory.getSlotWithRemainingSpace` (Inventory):
    /// selected slot, then offhand, then `items` 0..36 in order (hotbar
    /// first). Returns flat indices.
    pub(crate) fn slot_with_remaining_space(&self, stack: &ItemStack) -> Option<usize> {
        let sel = self.selected_flat();
        if let Some(s) = &self.slots[sel].0
            && Self::has_remaining_space(s, stack)
        {
            return Some(sel);
        }
        if let Some(s) = &self.slots[45].0
            && Self::has_remaining_space(s, stack)
        {
            return Some(45);
        }
        for i in 0..36usize {
            let flat = Self::items_slot(i);
            if let Some(s) = &self.slots[flat].0
                && Self::has_remaining_space(s, stack)
            {
                return Some(flat);
            }
        }
        None
    }

    /// `Inventory.getFreeSlot` (Inventory): first empty `items`
    /// slot, hotbar (0..9 → flat 36..45) before main rows.
    pub(crate) fn free_slot(&self) -> Option<usize> {
        (0..36usize)
            .map(Self::items_slot)
            .find(|&i| self.slots[i].0.is_none())
    }

    /// `Inventory.addResource(slot, stack)` (Inventory): merge
    /// into `flat`, returns the unabsorbed count.
    pub(crate) fn add_resource(&mut self, flat: usize, stack: &ItemStack) -> i32 {
        let count = stack.count;
        if self.slots[flat].0.is_none() {
            let mut fresh = stack.clone();
            fresh.count = 0;
            self.slots[flat] = mc_protocol::item::Slot(Some(fresh));
            self.dirty.insert(flat);
        }
        let cur = self.slots[flat].0.as_mut().unwrap();
        let to_add = (crate::max_stack_size(cur) - cur.count).min(count);
        if to_add == 0 {
            return count;
        }
        cur.count += to_add;
        self.dirty.insert(flat);
        count - to_add
    }

    /// `Inventory.add` (Inventory) + `placeItemBackInInventory`
    /// slot order: fill the partial stack with remaining space (selected →
    /// offhand → items order), repeat; then the first free `items` slot;
    /// damaged/unstackable items go straight to a free slot.
    ///
    /// Returns the leftover stack (`Some`) when the inventory could not
    /// absorb everything, `None` when fully stored.
    pub fn add(&mut self, mut stack: ItemStack) -> Option<ItemStack> {
        if stack.is_empty() {
            return None;
        }
        if crate::is_damaged(&stack) || !crate::is_stackable(&stack) {
            match self.free_slot() {
                Some(flat) => {
                    self.slots[flat] = mc_protocol::item::Slot(Some(stack));
                    self.dirty.insert(flat);
                    return None;
                }
                None => return Some(stack),
            }
        }
        // Vanilla loops: getSlotWithRemainingSpace → addResource → repeat
        // while progress; then getFreeSlot when none remains.
        let mut last = stack.count;
        loop {
            let flat = self
                .slot_with_remaining_space(&stack)
                .or_else(|| self.free_slot());
            let Some(flat) = flat else { break };
            stack.count = self.add_resource(flat, &stack);
            if stack.is_empty() || stack.count >= last {
                break;
            }
            last = stack.count;
        }
        if stack.is_empty() { None } else { Some(stack) }
    }

    /// `Inventory.placeItemBackInInventory`
    /// (`Inventory`): return a
    /// cursor/grid stack, reporting each insertion for its explicit inventory
    /// packet. This does NOT force menu remotes: vanilla still diffs the menu.
    pub fn place_back(
        &mut self, mut stack: ItemStack,
        mut updated: impl FnMut(usize, &mc_protocol::item::Slot),
    ) -> Option<ItemStack> {
        while !stack.is_empty() {
            let Some(flat) = self.slot_with_remaining_space(&stack).or_else(|| self.free_slot()) else {
                return Some(stack);
            };
            let room = crate::max_stack_size(&stack) - self.slots[flat].0.as_ref().map_or(0, |s| s.count);
            let mut placed = stack.clone();
            placed.count = room.min(stack.count);
            stack.count -= placed.count;
            let left = self.add_resource(flat, &placed);
            debug_assert_eq!(left, 0);
            updated(flat, &self.slots[flat]);
        }
        None
    }

    /// `ContainerHelper.removeItem` (Inventory.removeItem): take up to
    /// `count` from flat slot, returning the taken stack.
    pub fn remove(&mut self, flat_slot: usize, count: i32) -> Option<ItemStack> {
        let slot = self.slots.get_mut(flat_slot)?;
        let cur = slot.0.as_mut()?;
        let taken = cur.count.min(count);
        let mut out = cur.clone();
        out.count = taken;
        cur.count -= taken;
        if cur.count <= 0 {
            slot.0 = None;
        }
        self.dirty.insert(flat_slot);
        Some(out)
    }

    /// Give an item into the hotbar or main inventory (`give` command path);
    /// returns false when the stack didn't fit at all.
    pub fn give(&mut self, stack: ItemStack) -> bool {
        self.add(stack).is_none()
    }

    /// Main-hand stack for `Swing`/attack (`Inventory.getSelectedItem`).
    pub fn main_hand(&self) -> &mc_protocol::item::Slot {
        &self.slots[36 + self.selected as usize]
    }

    /// Currently selected hotbar stack — same as `main_hand`.
    pub fn selected_item(&self) -> &mc_protocol::item::Slot {
        self.main_hand()
    }

    /// Armor slots in head→feet order (flat 5..9, `InventoryMenu`
    /// `SLOT_IDS` = HEAD, CHEST, LEGS, FEET).
    pub fn armor(&self, i: usize) -> &mc_protocol::item::Slot {
        &self.slots[5 + i]
    }

    /// Armor slot mutable, head→feet order (marks the flat slot dirty).
    pub fn armor_mut(&mut self, i: usize) -> &mut mc_protocol::item::Slot {
        self.dirty.insert(5 + i);
        &mut self.slots[5 + i]
    }

    /// Offhand stack (flat 45, vanilla `Inventory` items index 40).
    pub fn offhand(&self) -> &mc_protocol::item::Slot {
        &self.slots[45]
    }

    /// Offhand stack mutable (marks the flat slot dirty).
    pub fn offhand_mut(&mut self) -> &mut mc_protocol::item::Slot {
        self.dirty.insert(45);
        &mut self.slots[45]
    }
}
