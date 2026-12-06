//! trapenable — test fixture whose `on-enable` registers a handler, a timer, a
//! vanilla recipe hide and a custom recipe, then traps. The load must roll
//! every registration back: the plugin never joins the host, so a later plugin
//! must not inherit its handlers or tasks (and no task may fire at a reused
//! plugin index), and the server must release its recipe claims.
//! Used by plugin-host and testkit tests; never deploy.

mod bindings;

use bindings::beichenmc::plugin::commands::CommandSender;
use bindings::beichenmc::plugin::events::{self, Event, EventKind};
use bindings::beichenmc::plugin::recipes;
use bindings::beichenmc::plugin::scheduler;
use bindings::beichenmc::plugin::types::Priority;
use bindings::Guest;

struct TrapEnable;

impl Guest for TrapEnable {
    fn on_enable() {
        events::register(EventKind::PlayerQuit, Priority::Normal, false);
        scheduler::run_task_timer(1, 1);
        // Process-wide recipe state claimed before the trap: a vanilla hide and
        // a custom recipe. The server must release both when the load fails.
        recipes::disable_vanilla("minecraft:stone_button");
        // `ItemStack` wire form: count 1, raw item id 1 (stone), empty patch.
        recipes::add_shaped(&recipes::ShapedRecipe {
            id: "trapenable:audit_custom".to_string(),
            pattern: vec!["S".to_string()],
            keys: vec![("S".to_string(), recipes::Ingredient::Item("minecraft:stone".to_string()))],
            output: vec![1, 1, 0, 0],
        });
        panic!("trapenable: on-enable trap after registering");
    }

    fn on_disable() {}

    fn on_event(_handler: u32, event: Event) -> Event {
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

bindings::export!(TrapEnable with_types_in bindings);
