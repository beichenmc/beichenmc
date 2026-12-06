//! pmwatch — test fixture. It listens for `plugin-message` but registers no incoming channel, so it must
//! receive nothing for a channel only `probe` registered. `/pmwatch` replies `pmwatch=count=<n> <last>`.
//! Never deploy.

mod bindings;

use std::cell::RefCell;

use bindings::beichenmc::plugin::commands::{CommandSender, SenderKind};
use bindings::beichenmc::plugin::events::{self, Event, EventKind};
use bindings::beichenmc::plugin::server;
use bindings::beichenmc::plugin::types::{ChatTarget, Priority};
use bindings::Guest;

thread_local! {
    /// `plugin-message` records this guest received: `(count, last record)`.
    static RECEIVED: RefCell<(u32, String)> = const { RefCell::new((0, String::new())) };
}

struct PmWatch;

fn reply(sender: &CommandSender, line: &str) {
    let target = if sender.kind == SenderKind::Console {
        ChatTarget::Console
    } else {
        ChatTarget::Player(sender.player.clone().unwrap_or_else(|| sender.name.clone()))
    };
    server::send_chat(&target, &beichen_plugin_fmt::legacy_to_json(line));
}

impl Guest for PmWatch {
    fn on_enable() {
        events::register(EventKind::PluginMessage, Priority::Normal, false);
    }

    fn on_disable() {}

    fn on_event(_handler: u32, event: Event) -> Event {
        if let Event::PluginMessage(e) = &event {
            RECEIVED.with(|c| {
                let mut c = c.borrow_mut();
                c.0 += 1;
                c.1 = format!("player={} channel={} len={}", e.player, e.channel, e.data.len());
            });
        }
        event
    }

    fn on_command(sender: CommandSender, label: String, _args: Vec<String>) -> bool {
        if !label.eq_ignore_ascii_case("pmwatch") {
            return false;
        }
        let (count, last) = RECEIVED.with(|c| c.borrow().clone());
        reply(&sender, &format!("pmwatch=count={count} {last}"));
        true
    }

    fn on_tab_complete(_sender: CommandSender, _label: String, _args: Vec<String>) -> Vec<String> {
        Vec::new()
    }

    fn on_task(_task: u32) {}
}

bindings::export!(PmWatch with_types_in bindings);
