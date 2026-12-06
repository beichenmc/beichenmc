//! badloop — deliberately misbehaving plugin used by plugin-host tests.
//! `on-event` spins forever (epoch/fuel trap), `on-command` panics (trap).

mod bindings;

use bindings::beichenmc::plugin::commands::CommandSender;
use bindings::beichenmc::plugin::events::{self, Event, EventKind};
use bindings::beichenmc::plugin::types::Priority;
use bindings::Guest;

struct BadLoop;

impl Guest for BadLoop {
    fn on_enable() {
        events::register(EventKind::AsyncChat, Priority::Normal, false);
    }

    fn on_disable() {}

    fn on_event(_handler: u32, _event: Event) -> Event {
        let mut acc = 0u64;
        loop {
            // `black_box` keeps the loop observable to the optimizer so it
            // is not trivially removed.
            acc = std::hint::black_box(acc.wrapping_add(1));
        }
    }

    fn on_command(_sender: CommandSender, _label: String, _args: Vec<String>) -> bool {
        panic!("badloop: deliberate panic for trap-isolation tests");
    }

    fn on_tab_complete(_sender: CommandSender, _label: String, _args: Vec<String>) -> Vec<String> {
        Vec::new()
    }

    fn on_task(_task: u32) {}
}

bindings::export!(BadLoop with_types_in bindings);
