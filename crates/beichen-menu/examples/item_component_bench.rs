//! OPT-09 microbench for the `beichen-menu` ItemStack helpers every inventory / merge / damage path calls
//! (`max_stack_size`, `damage`, `is_damageable`, `repair_cost`, `enchantments_for_crafting`, `is_enchantable`),
//! with time and heap allocations per call. Uses only API present before and after the change, so the same file
//! runs on the baseline tree for the A/B: `cargo run --release -p beichen-menu --example item_component_bench`

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use mc_data::item::Item;
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack};

struct Counting;
static ALLOCS: AtomicU64 = AtomicU64::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

fn run(label: &str, n: u64, mut f: impl FnMut() -> u64) {
    let mut best = f64::MAX;
    let mut allocs = 0;
    for _ in 0..7 {
        let a0 = ALLOCS.load(Ordering::Relaxed);
        let t = Instant::now();
        let mut acc = 0u64;
        for _ in 0..n {
            acc = acc.wrapping_add(f());
        }
        black_box(acc);
        best = best.min(t.elapsed().as_secs_f64() * 1e9 / n as f64);
        allocs = ALLOCS.load(Ordering::Relaxed) - a0;
    }
    println!("  {label:44} {best:8.2} ns/op   {:5.2} allocs/op", allocs as f64 / n as f64);
}

fn stack(name: &str, patch: DataComponentPatch) -> ItemStack {
    ItemStack { item: Item::from_name(name).expect("item"), count: 1, patch }
}

fn main() {
    beichen_menu::prewarm();
    let n = 2_000_000;
    let mut damaged = DataComponentPatch::default();
    damaged.set_named("damage", DataComponent::Int(12));
    let cases = [
        ("stone, empty patch", stack("minecraft:stone", DataComponentPatch::default())),
        ("diamond_sword, empty patch", stack("minecraft:diamond_sword", DataComponentPatch::default())),
        ("diamond_sword, damage patched", stack("minecraft:diamond_sword", damaged.clone())),
        ("iron_chestplate, damage patched", stack("minecraft:iron_chestplate", damaged)),
    ];
    for (label, s) in &cases {
        println!("{label}");
        let s = black_box(s);
        run("max_stack_size", n, || beichen_menu::max_stack_size(black_box(s)) as u64);
        run("damage", n, || beichen_menu::damage(black_box(s)) as u64);
        run("max_damage", n, || beichen_menu::max_damage(black_box(s)) as u64);
        run("is_damageable", n, || beichen_menu::is_damageable(black_box(s)) as u64);
        run("repair_cost", n, || beichen_menu::repair_cost(black_box(s)) as u64);
        run("is_enchantable", n, || beichen_menu::is_enchantable(black_box(s)) as u64);
        run("enchantments_for_crafting", n, || beichen_menu::enchantments_for_crafting(black_box(s)).len() as u64);
        run("is_stackable", n, || beichen_menu::is_stackable(black_box(s)) as u64);
    }
}
