//! `ListBackedContainer` (`ListBackedContainer`,
//! 26.2) over a fixed item list, exercised through a test implementor (no
//! shelf block entity is ported yet):
//! - `setItemNoUpdate` clamps to `min(container cap, stack cap)`
//!   (`Container`, `ItemStack.limitSize`);
//! - `canPlaceItem` gates on `acceptsItemType` and the cap (`:canPlaceItem`);
//! - `removeItem` splits the stack and leaves the rest
//!   (`ContainerHelper.removeItem`, `ContainerHelper`, `ItemStack.split`);
//! - `removeItemNoUpdate` takes up to the container cap;
//! - `count`/`isEmpty` count and gate on non-empty slots.

use beichen_world::list_container::ListBackedContainer;
use mc_data::item::Item;
use mc_protocol::item::ItemStack;

/// Test implementor: a fixed list with a configurable cap and item gate.
struct Bin {
    items: Vec<ItemStack>,
    cap: i32,
    only: Option<&'static str>,
}

impl Bin {
    fn new(size: usize, cap: i32) -> Self {
        Self { items: vec![empty(); size], cap, only: None }
    }
}

impl ListBackedContainer for Bin {
    fn items(&self) -> &Vec<ItemStack> {
        &self.items
    }

    fn items_mut(&mut self) -> &mut Vec<ItemStack> {
        &mut self.items
    }

    fn max_stack_size(&self) -> i32 {
        self.cap
    }

    fn accepts_item_type(&self, stack: &ItemStack) -> bool {
        self.only.is_none_or(|name| stack.item.name() == name)
    }
}

fn empty() -> ItemStack {
    ItemStack { item: Item::AIR, count: 0, patch: Default::default() }
}

fn stack(name: &str, count: i32) -> ItemStack {
    ItemStack { item: Item::from_name(name).expect(name), count, patch: Default::default() }
}

#[test]
fn set_item_clamps_to_the_container_and_the_stack_cap() {
    // Stone stacks to 64 (`Item.getDefaultMaxStackSize`); a 99-cap container
    // keeps the stack cap, a 1-cap container (the chiseled shelf) wins.
    let mut wide = Bin::new(3, 99);
    wide.set_item(0, stack("minecraft:stone", 70));
    assert_eq!(wide.get_item(0).count, 64, "clamped to the stack cap");

    let mut narrow = Bin::new(3, 1);
    narrow.set_item(0, stack("minecraft:stone", 70));
    assert_eq!(narrow.get_item(0).count, 1, "clamped to the container cap");
    assert_eq!(narrow.get_item(0).item.name(), "minecraft:stone", "the stack itself is stored");
}

#[test]
fn can_place_respects_the_stack_cap_and_the_item_gate() {
    // Ender pearls stack to 16: a 64-cap container still fills to 16.
    let mut bin = Bin::new(2, 64);
    bin.set_item(0, stack("minecraft:ender_pearl", 15));
    assert!(bin.can_place_item(0, &stack("minecraft:ender_pearl", 1)), "15 < 16 accepts one more");
    bin.set_item(0, stack("minecraft:ender_pearl", 16));
    assert!(!bin.can_place_item(0, &stack("minecraft:ender_pearl", 1)), "a full stack refuses more");
    assert!(bin.can_place_item(1, &stack("minecraft:ender_pearl", 1)), "an empty slot accepts");

    // `acceptsItemType` false vetoes every slot.
    let mut gated = Bin::new(2, 64);
    gated.only = Some("minecraft:stone");
    assert!(gated.can_place_item(0, &stack("minecraft:stone", 1)), "the accepted type places");
    assert!(!gated.can_place_item(0, &stack("minecraft:ender_pearl", 1)), "the other type is refused");
}

#[test]
fn remove_item_splits_the_stack_and_leaves_the_rest() {
    let mut bin = Bin::new(2, 64);
    bin.set_item(0, stack("minecraft:stone", 5));
    let taken = bin.remove_item(0, 2);
    assert_eq!(taken.count, 2, "two come out");
    assert_eq!(bin.get_item(0).count, 3, "three stay in the slot");

    // A request larger than the stack takes what is there.
    let rest = bin.remove_item(0, 10);
    assert_eq!(rest.count, 3);
    assert!(bin.get_item(0).is_empty(), "the slot empties");

    // An empty slot yields the empty stack, and so does a non-positive amount.
    assert!(bin.remove_item(1, 4).is_empty(), "empty slot");
    bin.set_item(1, stack("minecraft:stone", 4));
    assert!(bin.remove_item(1, 0).is_empty(), "amount 0 takes nothing");
    assert_eq!(bin.get_item(1).count, 4, "and leaves the slot alone");
}

#[test]
fn remove_item_no_update_takes_up_to_the_container_cap() {
    let mut bin = Bin::new(1, 1);
    // Stored directly: the cap only binds on the set path.
    bin.items_mut()[0] = stack("minecraft:stone", 3);
    let taken = bin.remove_item_no_update(0);
    assert_eq!(taken.count, 1, "one out, the container cap");
    assert_eq!(bin.get_item(0).count, 2, "two stay");
}

#[test]
fn count_and_is_empty_track_the_non_empty_slots() {
    let mut bin = Bin::new(4, 64);
    assert!(bin.is_empty(), "a fresh list is empty");
    assert_eq!(bin.count(), 0);
    bin.set_item(1, stack("minecraft:stone", 1));
    bin.set_item(3, stack("minecraft:stone", 2));
    assert!(!bin.is_empty());
    assert_eq!(bin.count(), 2, "two non-empty slots");
    assert_eq!(bin.container_size(), 4, "the size is the list length");
    bin.clear_content();
    assert!(bin.is_empty(), "clearing empties the slots");
}
