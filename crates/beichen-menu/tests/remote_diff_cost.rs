//! Cost of the per-tick "nothing changed" remote diff (`broadcast_inventory` /
//! `broadcast_open_menu` compare every live slot against its `RemoteSlot`).
//! Run in release for the real number:
//!   cargo test --release -p beichen-menu --test remote_diff_cost -- --nocapture
//! Two fixtures: `realistic` (a normal survival inventory) and `worst` (all 46 slots
//! hold component-bearing stacks, the case the 50-player budget is set against).
use beichen_menu::{Inventory, RemoteSlot};
use mc_data::item::Item;
use mc_protocol::item::{DataComponent, ItemStack, Slot};
use mc_protocol::Text;

fn stack(name: &str, count: i32) -> Slot {
    Slot(Some(ItemStack { item: Item::from_name(name).unwrap(), count, patch: Default::default() }))
}

fn named(name: &str) -> Slot {
    let mut s = stack(name, 1);
    s.0.as_mut().unwrap().patch.custom_name(Text::literal("component-bearing book"));
    s
}

/// Fill the inventory the way the client sees it after login (`remote` forced to the live
/// content, as `sync_inventory` leaves it).
fn synced(inv: &mut Inventory, fill: impl Fn(usize) -> Slot) {
    for flat in 0..46 {
        inv.slots[flat] = fill(flat);
        match inv.slots[flat].0.as_ref() {
            Some(s) => inv.remote_slots[flat].force(s),
            None => inv.remote_slots[flat].force_empty(),
        }
    }
}

fn bench(label: &str, fill: impl Fn(usize) -> Slot) {
    const PLAYERS: usize = 50;
    const TICKS: usize = 2000;
    let mut inventories: Vec<Inventory> = (0..PLAYERS).map(|_| Inventory::default()).collect();
    for inv in &mut inventories {
        synced(inv, &fill);
    }
    // One warm-up tick so caches and branch predictors are primed.
    for inv in &mut inventories {
        for (remote, slot) in inv.remote_slots.iter_mut().zip(inv.slots.iter()) {
            assert!(std::hint::black_box(remote.matches_stack(std::hint::black_box(slot))));
        }
    }
    let start = std::time::Instant::now();
    for _ in 0..TICKS {
        for inv in &mut inventories {
            let mut same = 0usize;
            for (remote, slot) in inv.remote_slots.iter_mut().zip(inv.slots.iter()) {
                same += std::hint::black_box(remote.matches_stack(std::hint::black_box(slot))) as usize;
            }
            assert_eq!(same, 46);
        }
    }
    let per_tick_us = start.elapsed().as_secs_f64() * 1e6 / TICKS as f64;
    eprintln!("remote_diff {label}: {PLAYERS} players x 46 slots, nothing changed: {per_tick_us:.2} us/tick");
}

#[test]
fn remote_diff_cost_realistic_inventory() {
    bench("realistic", |flat| match flat {
        0..=4 => Slot::default(),
        5..=8 => stack("diamond_helmet", 1),
        9..=35 if flat % 3 == 0 => stack("cobblestone", 64),
        9..=35 if flat % 5 == 0 => stack("golden_apple", 4),
        36..=44 if flat == 36 => stack("diamond_sword", 1),
        36..=44 if flat == 37 => stack("oak_planks", 32),
        45 => stack("shield", 1),
        _ => Slot::default(),
    });
}

#[test]
fn remote_diff_cost_worst_case_all_components() {
    bench("worst", |_| named("enchanted_book"));
}

#[test]
fn remote_diff_cost_is_stable_after_a_real_change_and_resync() {
    let mut inv = Inventory::default();
    synced(&mut inv, |_| Slot::default());
    inv.slots[10] = stack("stone", 3);
    assert!(!inv.remote_slots[10].matches_stack(&inv.slots[10]));
    inv.remote_slots[10].force(inv.slots[10].0.as_ref().unwrap());
    assert!(inv.remote_slots[10].matches_stack(&inv.slots[10]));
    let _ = DataComponent::Int(0);
    let _: RemoteSlot = RemoteSlot::Unknown;
}
