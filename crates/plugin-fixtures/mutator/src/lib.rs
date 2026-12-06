//! mutator — test fixture exercising 0.3 returned-record mutations.
//! `on-event` rewrites async-chat messages to "[muted]" and doubles
//! entity-damage amounts through the returned record. Used by plugin-host
//! tests; never deploy.

mod bindings;

use bindings::beichenmc::plugin::commands::CommandSender;
use bindings::beichenmc::plugin::events::{self, Event, EventKind};
use bindings::beichenmc::plugin::types::Priority;
use bindings::Guest;

struct Mutator;

impl Guest for Mutator {
    fn on_enable() {
        events::register(EventKind::AsyncChat, Priority::Normal, false);
        events::register(EventKind::EntityDamage, Priority::Normal, false);
    }

    fn on_disable() {}

    fn on_event(_handler: u32, mut event: Event) -> Event {
        match &mut event {
            Event::AsyncChat(c) => c.message = "[muted]".to_string(),
            Event::EntityDamage(d) => d.amount *= 2.0,
            _ => {}
        }
        event
    }

    fn on_command(_sender: CommandSender, _label: String, _args: Vec<String>) -> bool {
        false
    }

    fn on_tab_complete(_sender: CommandSender, _label: String, _args: Vec<String>) -> Vec<String> {
        Vec::new()
    }

    fn on_task(_task: u32) {}
}

bindings::export!(Mutator with_types_in bindings);
