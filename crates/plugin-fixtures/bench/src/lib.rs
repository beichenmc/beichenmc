//! bench — boundary-cost fixture for `crates/plugin-host/tests/boundary_bench.rs`.
//! `on-event` returns the event unchanged for entity-damage and async-chat;
//! `bench <n>` calls the `clock.now-millis` import `n` times and returns
//! the accumulator folded into a local (kept observable via `black_box`
//! so the calls cannot be optimized away). Malformed/missing counts parse
//! as 0; the guest never panics. Test-only; never deploy.

mod bindings;

use bindings::beichenmc::plugin::clock;
use bindings::beichenmc::plugin::commands::CommandSender;
use bindings::beichenmc::plugin::events::{self, Event, EventKind};
use bindings::beichenmc::plugin::types::Priority;
use bindings::Guest;

struct Bench;

impl Guest for Bench {
    fn on_enable() {
        events::register(EventKind::EntityDamage, Priority::Normal, false);
        events::register(EventKind::AsyncChat, Priority::Normal, false);
    }

    fn on_disable() {}

    fn on_event(_handler: u32, event: Event) -> Event {
        event
    }

    fn on_command(_sender: CommandSender, name: String, args: Vec<String>) -> bool {
        if !name.eq_ignore_ascii_case("bench") {
            return false;
        }
        let n: u64 = args.first().and_then(|s| s.parse().ok()).unwrap_or(0);
        let mut acc = 0u64;
        for _ in 0..n {
            acc = std::hint::black_box(acc.wrapping_add(clock::now_millis() as u64));
        }
        true
    }

    fn on_tab_complete(_sender: CommandSender, _label: String, _args: Vec<String>) -> Vec<String> {
        Vec::new()
    }

    fn on_task(_task: u32) {}
}

bindings::export!(Bench with_types_in bindings);
