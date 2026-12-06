//! handlers — test fixture for the 0.3 handler table: dispatch priority
//! order, `ignore-cancelled` and monitor-discard semantics. Registers
//! four async-chat handlers during `on-enable`:
//!  - id 0 (LOW): logs "LOW-RAN", sets `cancelled = true`;
//!  - id 1 (NORMAL, ignore-cancelled): logs "NORMAL-RAN" — must not run
//!    once id 0 cancelled the event;
//!  - id 2 (HIGH): logs "HIGH-RAN";
//!  - id 3 (MONITOR): logs "MONITOR-cancelled=<b>" and rewrites the
//!    message — the rewrite must be discarded by the host.
//! Everything logs through `log.log` so the host fake can assert order.
//! Used by plugin-host tests; never deploy.

mod bindings;

use bindings::beichenmc::plugin::commands::CommandSender;
use bindings::beichenmc::plugin::events::{self, Event, EventKind, GuiClickResult};
use bindings::beichenmc::plugin::log::{self, Level};
use bindings::beichenmc::plugin::types::Priority;
use bindings::Guest;

fn note(line: &str) {
    log::log(Level::Info, line);
}

struct Handlers;

impl Guest for Handlers {
    fn on_enable() {
        events::register(EventKind::AsyncChat, Priority::Low, false);
        events::register(EventKind::AsyncChat, Priority::Normal, true);
        events::register(EventKind::AsyncChat, Priority::High, false);
        events::register(EventKind::AsyncChat, Priority::Monitor, false);
        // id 4 (LOW): cancels the gui click — must survive the compiled
        // mode's neutral `allow` at the NORMAL slot.
        events::register(EventKind::GuiClick, Priority::Low, false);
        // 0.4 kinds (ids 5/6/7): the death/loot/spawn bridge slices.
        events::register(EventKind::EntityDeath, Priority::Normal, false);
        events::register(EventKind::CreatureSpawn, Priority::Normal, false);
        events::register(EventKind::LootGenerate, Priority::Normal, false);
    }

    fn on_disable() {}

    fn on_event(handler: u32, mut event: Event) -> Event {
        match handler {
            0 => {
                note("LOW-RAN");
                if let Event::AsyncChat(c) = &mut event {
                    c.cancelled = true;
                }
            }
            1 => note("NORMAL-RAN"),
            2 => note("HIGH-RAN"),
            3 => {
                let cancelled = match &event {
                    Event::AsyncChat(c) => c.cancelled,
                    _ => false,
                };
                note(&format!("MONITOR-cancelled={cancelled}"));
                if let Event::AsyncChat(c) = &mut event {
                    c.message = "monitor-was-here".to_string();
                }
            }
            4 => {
                note("GUI-LOW-CANCEL");
                if let Event::GuiClick(click) = &mut event {
                    click.result = GuiClickResult::Cancel;
                }
            }
            // A death with experience is stripped of it (`setDroppedExp(0)`),
            // exercising the mutable field the client-side suppression reads.
            5 => {
                note("DEATH-RAN");
                if let Event::EntityDeath(e) = &mut event {
                    e.dropped_experience = 0;
                }
            }
            // Every natural spawn is refused.
            6 => {
                note("SPAWN-RAN");
                if let Event::CreatureSpawn(e) = &mut event {
                    e.cancelled = true;
                }
            }
            // The loot list is halved (the apple-rate/nerf shape).
            7 => {
                note("LOOT-RAN");
                if let Event::LootGenerate(e) = &mut event {
                    let keep = e.drops.len() / 2;
                    e.drops.truncate(keep);
                }
            }
            _ => {}
        }
        event
    }

    fn on_command(_sender: CommandSender, label: String, _args: Vec<String>) -> bool {
        if label.eq_ignore_ascii_case("trapreg") {
            // `events.register` outside `on-enable` must trap.
            events::register(EventKind::AsyncChat, Priority::Normal, false);
        }
        false
    }

    fn on_tab_complete(_sender: CommandSender, _label: String, _args: Vec<String>) -> Vec<String> {
        Vec::new()
    }

    fn on_task(task: u32) {
        // Task-attribution marker for the load-rollback test.
        note(&format!("TASK-{task}"));
    }
}

bindings::export!(Handlers with_types_in bindings);
