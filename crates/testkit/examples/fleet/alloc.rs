//! Opt-in, light whole-process allocation accounting for the fleet bench.
//!
//! Included by the parent (`fleet.rs`) only under the `fleet-alloc` feature,
//! so uninstrumented builds never compile this module and keep the default
//! system allocator with zero accounting cost. When included, the
//! `#[global_allocator]` below wraps `std::alloc::System` and counts every
//! successful allocation.
//!
//! # What is counted
//!
//! - `alloc` / `alloc_zeroed`: 1 allocation, `layout.size()` bytes.
//! - `realloc`: 1 allocation (successful calls only), `new_size` bytes.
//! - `dealloc`: nothing.
//! - A failed allocation (null return) is not counted. A zero-sized
//!   allocation therefore counts as 1 allocation and 0 bytes.
//!
//! Bytes are *gross* bytes handed out in the window, not live bytes:
//! `dealloc` contributes 0, so a window can never underflow on blocks
//! allocated before it opened, and churn stays visible in the metric.
//! Counters wrap modulo 2^64.
//!
//! # Contention design
//!
//! There is no global hot atomic on the allocation path. Each thread
//! lazily claims a private, cacheline-padded slot (once per thread, via a
//! const-initialised TLS cell) and bumps its own two relaxed counters;
//! in steady state only that thread touches the slot's cacheline. Threads
//! beyond the direct slots, and allocation attempts whose TLS is already
//! destroyed, fall back to a small set of overflow shards chosen by claim
//! order, so counts are never lost. Slots are never recycled — a finished
//! thread's slot simply keeps its residue until the next [`take`] drains
//! it — which also keeps the claim path free of freeing/reuse races.
//!
//! Counting runs after the underlying allocation succeeds and performs no
//! allocation, locking, or panicking work: the TLS cell is const-initialised
//! (no lazy heap-backed registration), claim is one relaxed atomic increment
//! and arithmetic, and the TLS-miss fallback is a plain overflow shard. This
//! keeps the wrapper safe to call from allocator re-entry during runtime or
//! thread startup/teardown.
//!
//! # Window semantics
//!
//! [`reset`] zeroes every slot; [`take`] atomically drains every slot and
//! returns the sums since the previous `reset`/`take`. Both may be called
//! from any thread while allocation continues. An allocation racing a
//! drain may land in either adjacent window (and its count/bytes pair may
//! split across them): per-counter values are never lost or double-counted,
//! but a window boundary is not a barrier.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Cacheline-padded per-thread (or overflow-shard) counter pair.
#[repr(align(64))]
struct Slot {
    allocations: AtomicU64,
    bytes: AtomicU64,
    // Pad to a full cacheline so neighbouring slots never false-share.
    _pad: [u8; 48],
}

impl Slot {
    const fn new() -> Self {
        Self {
            allocations: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            _pad: [0; 48],
        }
    }

    #[inline(always)]
    fn add(&self, size: u64) {
        self.allocations.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(size, Ordering::Relaxed);
    }

    /// Atomically take the current value, leaving zero behind.
    fn drain(&self) -> (u64, u64) {
        (
            self.allocations.swap(0, Ordering::Relaxed),
            self.bytes.swap(0, Ordering::Relaxed),
        )
    }
}

/// Threads get a private slot until this many have claimed one.
const DIRECT_SLOTS: usize = 1024;
/// Fallback shards shared by threads past [`DIRECT_SLOTS`] (and by the
/// TLS-destroyed path during thread teardown).
const OVERFLOW_SHARDS: usize = 64;

static DIRECT: [Slot; DIRECT_SLOTS] = [const { Slot::new() }; DIRECT_SLOTS];
static OVERFLOW: [Slot; OVERFLOW_SHARDS] = [const { Slot::new() }; OVERFLOW_SHARDS];

/// Next per-thread claim index. Cold: touched once per thread, ever.
static NEXT_CLAIM: AtomicU32 = AtomicU32::new(0);

const UNCLAIMED: u32 = u32::MAX;

thread_local! {
    /// Claimed slot index for this thread: `< DIRECT_SLOTS` for a private
    /// slot, `DIRECT_SLOTS + shard` for an overflow shard, `UNCLAIMED`
    /// before the first counted allocation on this thread.
    static SLOT_INDEX: Cell<u32> = const { Cell::new(UNCLAIMED) };
}

/// Counting wrapper around the system allocator. See the module docs.
pub struct CountingAllocator;

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

#[inline]
fn claim_slot() -> u32 {
    let claim = NEXT_CLAIM.fetch_add(1, Ordering::Relaxed);
    if (claim as usize) < DIRECT_SLOTS {
        claim
    } else {
        // Successive overflow threads round-robin across shards.
        DIRECT_SLOTS as u32 + (claim % OVERFLOW_SHARDS as u32)
    }
}

#[inline(always)]
fn count(size: u64) {
    let resolved = SLOT_INDEX.try_with(|cell| {
        let index = cell.get();
        if index != UNCLAIMED {
            index
        } else {
            let claimed = claim_slot();
            cell.set(claimed);
            claimed
        }
    });
    match resolved {
        Ok(index) if (index as usize) < DIRECT_SLOTS => {
            if let Some(slot) = DIRECT.get(index as usize) {
                slot.add(size);
            }
        }
        Ok(index) => {
            let shard = ((index - DIRECT_SLOTS as u32) as usize) % OVERFLOW_SHARDS;
            if let Some(slot) = OVERFLOW.get(shard) {
                slot.add(size);
            }
        }
        // TLS already destroyed (thread teardown): count into shard 0
        // rather than dropping the allocation or panicking in allocator
        // context.
        Err(_) => OVERFLOW[0].add(size),
    }
}

/// Zero all counters, opening a new accounting window.
pub fn reset() {
    for slot in &DIRECT {
        slot.drain();
    }
    for slot in &OVERFLOW {
        slot.drain();
    }
}

/// Drain all counters, returning `(allocations, bytes)` accumulated since
/// the previous [`reset`] or `take` (see module docs for gross-bytes and
/// racing-window semantics). Counters are left at zero.
pub fn take() -> (u64, u64) {
    let mut allocations = 0u64;
    let mut bytes = 0u64;
    for slot in &DIRECT {
        let (a, b) = slot.drain();
        allocations = allocations.wrapping_add(a);
        bytes = bytes.wrapping_add(b);
    }
    for slot in &OVERFLOW {
        let (a, b) = slot.drain();
        allocations = allocations.wrapping_add(a);
        bytes = bytes.wrapping_add(b);
    }
    (allocations, bytes)
}

// Safety: every method delegates to `System` with the caller's pointer,
// layout and sizes unchanged, so the `GlobalAlloc` contracts (valid layout,
// live allocation matching `layout` on `dealloc`/`realloc`, alignment) are
// preserved exactly as the system allocator upholds them. Counting happens
// only on non-null success and touches nothing but atomics and a
// const-initialised TLS cell — no allocation, no locking, no panicking —
// so it cannot recurse into the allocator or fail in allocator context.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: `layout` is forwarded unchanged to `System`, which
        // upholds the allocator contract for it.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            count(layout.size() as u64);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as `alloc`.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            count(layout.size() as u64);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: pointer/layout forwarded unchanged; deallocation is not
        // counted (gross-bytes semantics, see module docs).
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: pointer/layout/new_size forwarded unchanged. On failure
        // `System` returns null and the original block stays valid; the
        // failed call is not counted.
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            count(new_size as u64);
        }
        new_ptr
    }
}
