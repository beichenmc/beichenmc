//! nestcause — test fixture: `/nestcause hurt <player> <amount>` damages a player through the
//! `player.damage` hostcall, so the damage is a side effect of a guest call. A second guest
//! listening to `entity-damage` (the `probe` fixture) must still see it. Never deploy.

mod bindings;

use bindings::beichenmc::plugin::commands::CommandSender;
use bindings::beichenmc::plugin::events::Event;
use bindings::beichenmc::plugin::player;
use bindings::Guest;

struct NestCause;

impl Guest for NestCause {
    fn on_enable() {}

    fn on_disable() {}

    fn on_event(_handler: u32, event: Event) -> Event {
        event
    }

    fn on_command(_sender: CommandSender, label: String, args: Vec<String>) -> bool {
        if !label.eq_ignore_ascii_case("nestcause") {
            return false;
        }
        match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["hurt", target, amount] => match amount.parse::<f32>() {
                Ok(amount) => {
                    player::damage(target, amount);
                    true
                }
                Err(_) => false,
            },
            _ => false,
        }
    }

    fn on_tab_complete(_sender: CommandSender, _label: String, _args: Vec<String>) -> Vec<String> {
        Vec::new()
    }

    fn on_task(_task: u32) {}
}

bindings::export!(NestCause with_types_in bindings);
