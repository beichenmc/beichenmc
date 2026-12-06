//! `bench-tick-batch` — batched `on-tick-batch` `PlayerMove` + `ClientTickEnd` benchmark guest.
//!
//! Identical border-check logic to `bench-move-legacy`, but exports
//! `beichenmc:tick-batch@0.1.0` so all moves and tick-ends in a server tick
//! cross the WASM boundary in a single call. Test/benchmark fixture only; never deploy.

mod bindings;

use std::sync::atomic::{AtomicU64, Ordering};

use bindings::beichenmc::plugin::commands::CommandSender;
use bindings::beichenmc::plugin::events::{self, Event, EventKind};
use bindings::beichenmc::plugin::log::{self, Level};
use bindings::beichenmc::plugin::types::Priority;
use bindings::tick_batch::{MoveBatchItem, MoveBatchVerdict, TickBatchGuest};
use bindings::Guest;

const BORDER_LIMIT: f64 = 2500.0;

static MOVES: AtomicU64 = AtomicU64::new(0);
static TICK_ENDS: AtomicU64 = AtomicU64::new(0);
static BATCHES: AtomicU64 = AtomicU64::new(0);

struct BenchTickBatch;

impl Guest for BenchTickBatch {
    fn on_enable() {
        events::register(EventKind::PlayerMove, Priority::Normal, false);
        events::register(EventKind::ClientTickEnd, Priority::Normal, false);
    }

    fn on_disable() {
        let m = MOVES.load(Ordering::Relaxed);
        let t = TICK_ENDS.load(Ordering::Relaxed);
        let b = BATCHES.load(Ordering::Relaxed);
        log::log(
            Level::Info,
            &format!("BENCH_STATS mode=tick-batch moves={m} tick_ends={t} batches={b}"),
        );
    }

    fn on_event(_handler: u32, event: Event) -> Event {
        event
    }

    fn on_command(_sender: CommandSender, _name: String, _args: Vec<String>) -> bool {
        false
    }

    fn on_tab_complete(_sender: CommandSender, _label: String, _args: Vec<String>) -> Vec<String> {
        Vec::new()
    }

    fn on_task(_task: u32) {}
}

impl TickBatchGuest for BenchTickBatch {
    fn on_tick_batch(moves: Vec<MoveBatchItem>, tick_ends: Vec<String>) -> Vec<MoveBatchVerdict> {
        BATCHES.fetch_add(1, Ordering::Relaxed);
        MOVES.fetch_add(moves.len() as u64, Ordering::Relaxed);
        TICK_ENDS.fetch_add(tick_ends.len() as u64, Ordering::Relaxed);
        let mut verdicts = Vec::new();
        for (idx, item) in moves.iter().enumerate() {
            if item.to.x.abs() > BORDER_LIMIT || item.to.z.abs() > BORDER_LIMIT {
                verdicts.push(MoveBatchVerdict {
                    index: idx as u32,
                    cancelled: true,
                });
            }
        }
        verdicts
    }
}

bindings::export!(BenchTickBatch with_types_in bindings);
bindings::tick_batch::export_tick_batch!(BenchTickBatch with_types_in bindings::tick_batch);
