//! `bench-move-legacy` — legacy per-event `PlayerMove` + `ClientTickEnd` benchmark guest.
//!
//! Identical border-check logic to `bench-tick-batch`, but does NOT export
//! `beichenmc:tick-batch@0.1.0`, so every move and tick-end crosses the WASM
//! boundary individually. Test/benchmark fixture only; never deploy.

mod bindings;

use std::sync::atomic::{AtomicU64, Ordering};

use bindings::beichenmc::plugin::commands::CommandSender;
use bindings::beichenmc::plugin::events::{self, Event, EventKind};
use bindings::beichenmc::plugin::log::{self, Level};
use bindings::beichenmc::plugin::types::Priority;
use bindings::Guest;

const BORDER_LIMIT: f64 = 2500.0;

static MOVES: AtomicU64 = AtomicU64::new(0);
static TICK_ENDS: AtomicU64 = AtomicU64::new(0);

struct BenchMoveLegacy;

impl Guest for BenchMoveLegacy {
    fn on_enable() {
        events::register(EventKind::PlayerMove, Priority::Normal, false);
        events::register(EventKind::ClientTickEnd, Priority::Normal, false);
    }

    fn on_disable() {
        let m = MOVES.load(Ordering::Relaxed);
        let t = TICK_ENDS.load(Ordering::Relaxed);
        log::log(
            Level::Info,
            &format!("BENCH_STATS mode=legacy moves={m} tick_ends={t} batches=0"),
        );
    }

    fn on_event(_handler: u32, event: Event) -> Event {
        match event {
            Event::PlayerMove(mut ev) => {
                MOVES.fetch_add(1, Ordering::Relaxed);
                if ev.to.x.abs() > BORDER_LIMIT || ev.to.z.abs() > BORDER_LIMIT {
                    ev.cancelled = true;
                }
                Event::PlayerMove(ev)
            }
            Event::ClientTickEnd(ev) => {
                TICK_ENDS.fetch_add(1, Ordering::Relaxed);
                Event::ClientTickEnd(ev)
            }
            other => other,
        }
    }

    fn on_command(_sender: CommandSender, _name: String, _args: Vec<String>) -> bool {
        false
    }

    fn on_tab_complete(_sender: CommandSender, _label: String, _args: Vec<String>) -> Vec<String> {
        Vec::new()
    }

    fn on_task(_task: u32) {}
}

bindings::export!(BenchMoveLegacy with_types_in bindings);
