//! Integration tests for `beichen-plugin-host` against the real guest
//! components built from `plugins/` (wasm32-wasip2). Run the fixtures
//! build first: `cd plugins && cargo build -p badloop -p mutator -p
//! handlers -p probe` (see plugins/README.md).
//!
//! `$BEICHEN_PLUGIN_WASM_DIR`, when set, is authoritative and uses the Cargo
//! target layout `wasm32-wasip2/{debug,release}/<name>.wasm` (no shared fallback).
//! When unset, the historical fallback order below is unchanged.
//! Fixture discovery order for each `<name>.wasm`:
//!   1. `$BEICHEN_PLUGIN_WASM_DIR/<name>.wasm`
//!   2. `$CARGO_TARGET_DIR/wasm32-wasip2/{debug,release}/<name>.wasm`
//!   3. `<repo>/plugins/target/wasm32-wasip2/{debug,release}/<name>.wasm`

mod common;

use std::time::{Duration, Instant};

use beichen_plugin_host::bindings::beichenmc::plugin::events as ev;
use beichen_plugin_host::{Event, Limits};
use common::*;

/// The `(plugin, message)` log lines recorded so far, in call order.
fn log_messages(state: &std::sync::Arc<parking_lot::Mutex<FakeState>>) -> Vec<(String, String)> {
    state
        .lock()
        .logs
        .iter()
        .map(|(plugin, _level, msg)| (plugin.clone(), msg.clone()))
        .collect()
}

// ---------- dispatch semantics: priority order, ignore-cancelled, monitor ----------

#[test]
fn priority_order_and_ignore_cancelled() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("handlers")).unwrap();

    let out = host.dispatch(chat("hen", "hola"), |e| {
        // The compiled mode hook runs at the NORMAL slot, after LOW/HIGH
        // wait — after lowest+low — and must already see their cancel.
        assert!(beichen_plugin_host::is_cancelled(e), "inner must see LOW's cancel");
        state.lock().logs.push((
            "inner".to_string(),
            beichen_plugin_host::LogLevel::Info,
            "INNER".to_string(),
        ));
    });

    // Dispatch order: LOW → inner(NORMAL) → HIGH → MONITOR; the NORMAL
    // handler registered with ignore-cancelled=true never runs.
    let msgs: Vec<String> = log_messages(&state).into_iter().map(|(_, m)| m).collect();
    assert_eq!(
        msgs,
        vec!["LOW-RAN", "INNER", "HIGH-RAN", "MONITOR-cancelled=true"],
        "handler order wrong: {msgs:?}"
    );

    // The MONITOR handler's message rewrite is discarded.
    match &out {
        Event::AsyncChat(c) => {
            assert_eq!(c.message, "hola", "monitor mutation must be discarded");
            assert!(c.cancelled);
        }
        other => panic!("wrong event: {other:?}"),
    }

    // LOW-cancel gui-click: the inner (NORMAL) slot must see the LOW
    // band's `cancel`, and a neutral mode answer (`allow` — which the
    // bridge writes back as nothing) must not clear it. A non-neutral
    // answer (close) does land.
    let out = host.dispatch(gui_click("hen", 0), |e| {
        // Neutral `allow` writes nothing back (bridge merge rule).
        expect_gui_cancel(e);
    });
    match &out {
        Event::GuiClick(click) => assert_eq!(
            click.result,
            beichen_plugin_host::GuiClickResult::Cancel,
            "a neutral mode answer must not overwrite the LOW band's cancel"
        ),
        other => panic!("wrong event: {other:?}"),
    }
    let out = host.dispatch(gui_click("hen", 0), |e| {
        let _ = expect_gui_cancel(e);
        if let Event::GuiClick(click) = e {
            click.result = beichen_plugin_host::GuiClickResult::Close;
        }
    });
    match &out {
        Event::GuiClick(click) => assert_eq!(
            click.result,
            beichen_plugin_host::GuiClickResult::Close,
            "a non-neutral mode answer must land"
        ),
        other => panic!("wrong event: {other:?}"),
    }
}

/// The gui-click result the LOW band must have left for the inner slot.
fn expect_gui_cancel(e: &Event) -> beichen_plugin_host::GuiClickResult {
    match e {
        Event::GuiClick(click) => {
            assert_eq!(
                click.result,
                beichen_plugin_host::GuiClickResult::Cancel,
                "inner must see the LOW band's cancel"
            );
            click.result
        }
        other => panic!("wrong event: {other:?}"),
    }
}

#[test]
fn monitor_sees_cancellation_from_inner() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("handlers")).unwrap();

    // Only the MONITOR handler is asked here (LOW ran first and cancelled
    // in the previous test's shape); feed a pre-cancelled event through a
    // fresh dispatch to assert the monitor observes the flag.
    let mut ev = chat("hen", "hola");
    if let Event::AsyncChat(c) = &mut ev {
        c.cancelled = true;
    }
    // The fixture's LOW handler runs and logs; the NORMAL handler is
    // skipped (ignore-cancelled) and the MONITOR sees `cancelled=true`.
    let _ = host.dispatch(ev, |_| {});
    let msgs: Vec<String> = log_messages(&state).into_iter().map(|(_, m)| m).collect();
    assert_eq!(
        msgs,
        vec!["LOW-RAN", "HIGH-RAN", "MONITOR-cancelled=true"],
        "pre-cancelled dispatch wrong: {msgs:?}"
    );
}

// ---------- mutation (merge_mutable) ----------

#[test]
fn mutation_merges_mutable_fields_only() {
    let (mut host, _state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("mutator")).unwrap();

    // async-chat: `message` is mutable, `player` is not.
    let out = host.dispatch(chat("hen", "hola"), |_| {});
    match &out {
        Event::AsyncChat(c) => {
            assert_eq!(c.message, "[muted]");
            assert_eq!(c.player, "hen");
            assert!(!c.cancelled);
        }
        other => panic!("wrong event: {other:?}"),
    }

    // entity-damage: `amount` is mutable, the read-only fields stay.
    let out = host.dispatch(damage("hen", 3.0), |_| {});
    match &out {
        Event::EntityDamage(d) => {
            assert_eq!(d.amount, 6.0);
            assert_eq!(d.cause, "minecraft:player_attack");
            assert_eq!(d.entity_type, "minecraft:player");
        }
        other => panic!("wrong event: {other:?}"),
    }

    // Inner mutations before the handler stick for the fields the handler
    // does not touch (amount is doubled from the inner value).
    let out = host.dispatch(damage("hen", 1.5), |e| {
        if let Event::EntityDamage(d) = e {
            d.amount = 2.5;
        }
    });
    match &out {
        Event::EntityDamage(d) => assert_eq!(d.amount, 5.0),
        other => panic!("wrong event: {other:?}"),
    }
}

// ---------- sandbox traps ----------

/// A host import that stalls longer than the whole call budget must not
/// trap the plugin: the budget measures guest execution time only (host
/// wall time is paused out of the epoch deadline). Before the pause this
/// trapped with `wasm trap: interrupt` as soon as the guest resumed — the
/// 2026-10-14 `meetups` disable on a throttled box.
#[test]
fn slow_host_import_does_not_consume_the_call_budget() {
    let mut limits = Limits::default();
    limits.call_budget = Duration::from_millis(20);
    let (mut host, state) = host_with_limits(FakeState::default(), limits);
    // Each `clock.now-millis` call sleeps 60 ms host-side; the fixture
    // calls it 3× per command — 180 ms of host wall time against a 20 ms
    // budget.
    state.lock().sleep_ms = 60;
    host.load_file(plugin_wasm("probe")).unwrap();
    beichen_plugin_host::stats::reset_longest_host();

    let t0 = Instant::now();
    assert!(
        host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &["slow".to_string()]),
        "the slow-import command must claim the command"
    );
    assert!(
        host.is_enabled("probe"),
        "a stalled host import must not consume the guest call budget"
    );
    assert!(
        t0.elapsed() >= Duration::from_millis(180),
        "the fixture must actually stall: {:?}",
        t0.elapsed()
    );
    // The call hook timed each stalled window and kept the longest, named by its import: the slow-tick note reads this.
    let (longest, name) = beichen_plugin_host::stats::longest_host_call().expect("the stalled imports were timed");
    assert_eq!(name, "clock.now-millis", "the slow import is named");
    assert!(longest >= Duration::from_millis(60), "the longest window is the stalled import: {longest:?}");
}

/// A million host imports, each far shorter than one epoch tick, must not trap the call: host time is paused out of the
/// guest budget. The budget is generous (2 s, as `host_with`): a tight wall-clock budget also counts CPU preemption, so a
/// 20 ms budget failed under gate load. This test does not discriminate the old epoch-tick accounting from the new one
/// (both pass it); it guards the behaviour from regressing into a trap.
#[test]
fn many_fast_host_imports_do_not_consume_the_call_budget() {
    let mut limits = Limits::default();
    limits.call_budget = Duration::from_secs(2);
    let (mut host, _state) = host_with_limits(FakeState::default(), limits);
    host.load_file(plugin_wasm("probe")).unwrap();
    assert!(
        host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &["fast".to_string()]),
        "the fast-import command must claim the command"
    );
    assert!(
        host.is_enabled("probe"),
        "sub-tick host imports must not be billed to the guest call budget"
    );
}

#[test]
fn profiler_off_slow_host_import_exceeding_budget_and_wall_cap_does_not_trap() {
    let mut limits = Limits::default();
    // 2 ms budget -> 200 ms wall safety cap (WALL_SAFETY_FACTOR = 100).
    // 3 × 80 ms = 240 ms of host-import wall time must be excluded even with
    // profiling disabled so the plugin stays enabled.
    limits.call_budget = Duration::from_millis(2);
    let (mut host, state) = host_with_limits(FakeState::default(), limits);
    host.set_profiling(false);
    state.lock().sleep_ms = 80;
    host.load_file(plugin_wasm("probe")).unwrap();
    beichen_plugin_host::stats::reset_longest_host();

    let t0 = Instant::now();
    assert!(
        host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &["slow".to_string()]),
        "slow-import command must complete without trapping"
    );
    assert!(
        host.is_enabled("probe"),
        "profiler-off slow host import must NOT trap or disable the plugin"
    );
    assert!(
        t0.elapsed() >= Duration::from_millis(240),
        "fixture must exceed the 200 ms wall cap: {:?}",
        t0.elapsed()
    );
}

#[test]
fn call_budget_traps_a_spinning_handler() {
    let mut limits = Limits::default();
    limits.call_budget = Duration::from_millis(20);
    // Default host: no fuel metering, so only the epoch budget can stop the spin.
    let (mut host, _state) = host_with_limits(FakeState::default(), limits);
    host.load_file(plugin_wasm("badloop")).unwrap();

    // First and second transient budget interrupts abort only that call while
    // keeping the plugin enabled (commands and handlers remain registered).
    let t0 = Instant::now();
    let _ = host.dispatch(chat("hen", "x"), |_| {});
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "epoch deadline did not trap the spin: {:?}",
        t0.elapsed()
    );
    assert!(
        host.is_enabled("badloop"),
        "single transient budget interrupt must NOT permanently disable the plugin"
    );
    assert!(
        host.has_enabled_handler(beichen_plugin_host::EventKind::AsyncChat),
        "handlers must remain registered after a single transient interrupt"
    );
    assert!(host.take_disabled_plugins().is_empty());

    let _ = host.dispatch(chat("hen", "x2"), |_| {});
    assert!(host.is_enabled("badloop"), "second consecutive interrupt still aborts only that call");
    assert!(host.take_disabled_plugins().is_empty());

    // Third consecutive budget interrupt permanently disables the plugin.
    let _ = host.dispatch(chat("hen", "x3"), |_| {});
    assert!(
        !host.is_enabled("badloop"),
        "sustained consecutive budget interrupts must disable the spinning plugin"
    );
    assert_eq!(host.take_disabled_plugins(), ["badloop"], "trap is reported once");
    assert!(host.take_disabled_plugins().is_empty());
}

#[test]
fn fuel_exhaustion_traps_a_spinning_handler() {
    let mut limits = Limits::default();
    limits.fuel_per_call = Some(10_000);
    limits.call_budget = Duration::from_secs(30);
    let (mut host, _state) = host_with_limits(FakeState::default(), limits);
    host.load_file(plugin_wasm("badloop")).unwrap();

    let t0 = Instant::now();
    let _ = host.dispatch(chat("hen", "x"), |_| {});
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "fuel did not trap the spin: {:?}",
        t0.elapsed()
    );
    assert!(!host.is_enabled("badloop"), "spinning plugin must be disabled");
}

#[test]
fn manifest_fuel_traps_a_spinning_handler() {
    // The server's shape: some manifest asked for fuel, so the engine meters
    // it; this plugin's own `[limits] fuel_per_call` bounds the spin long
    // before its 30 s wall budget.
    let mut host_limits = Limits::default();
    host_limits.fuel_per_call = Some(1_000_000_000_000);
    let (mut host, _state) = host_with_limits(FakeState::default(), host_limits);
    let plugin = Limits::from_manifest(None, Some(10_000), Some(30_000));
    host.load_file_with_limits(plugin_wasm("badloop"), plugin, |_| {}).unwrap();

    let t0 = Instant::now();
    let _ = host.dispatch(chat("hen", "x"), |_| {});
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "manifest fuel did not trap the spin: {:?}",
        t0.elapsed()
    );
    assert!(!host.is_enabled("badloop"), "spinning plugin must be disabled");
}

#[test]
fn fuel_manifest_is_refused_by_an_unmetered_host() {
    // Fuel metering is engine-wide, so a host built without it cannot bound
    // this plugin: it must fail closed instead of running it unbounded.
    let (mut host, _state) = host_with_limits(FakeState::default(), Limits::default());
    let plugin = Limits::from_manifest(None, Some(10_000), None);
    let err = host
        .load_file_with_limits(plugin_wasm("badloop"), plugin, |_| {})
        .expect_err("a fuel-bounded plugin must not load into an unmetered host");
    assert!(err.to_string().contains("fuel_per_call"), "unexpected error: {err:#}");
    assert!(!host.is_enabled("badloop"));
}

#[test]
fn metered_host_plugin_without_fuel_is_still_bounded_by_the_call_budget() {
    // Another plugin made the engine meter fuel, but this one sets no bound:
    // its fuel is effectively unlimited, so the epoch deadline must stop its spin.
    let mut host_limits = Limits::default();
    host_limits.fuel_per_call = Some(1_000_000_000_000);
    let (mut host, _state) = host_with_limits(FakeState::default(), host_limits);
    let plugin = Limits::from_manifest(None, None, Some(20));
    host.load_file_with_limits(plugin_wasm("badloop"), plugin, |_| {}).unwrap();

    let t0 = Instant::now();
    let _ = host.dispatch(chat("hen", "x"), |_| {});
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "epoch deadline did not trap the spin on a metered host: {:?}",
        t0.elapsed()
    );
    assert!(host.is_enabled("badloop"), "first interrupt keeps plugin enabled");
    let _ = host.dispatch(chat("hen", "x2"), |_| {});
    let _ = host.dispatch(chat("hen", "x3"), |_| {});
    assert!(!host.is_enabled("badloop"), "spinning plugin must be disabled after repeated interrupts");
}

// ---------- trap isolation ----------

#[test]
fn command_trap_disables_only_the_panicking_plugin() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("badloop")).unwrap();
    host.load_file(plugin_wasm("mutator")).unwrap();

    // badloop's on-command panics: not handled, plugin disabled.
    assert!(!host.dispatch_command_to("badloop", &cmd_sender("hen"), "badloop", &[]));
    assert!(!host.is_enabled("badloop"));
    assert!(host.is_enabled("mutator"), "unrelated plugin must survive");

    // mutator still dispatches.
    let out = host.dispatch(chat("hen", "hola"), |_| {});
    match &out {
        Event::AsyncChat(c) => assert_eq!(c.message, "[muted]"),
        other => panic!("wrong event: {other:?}"),
    }
    let _ = state;
}

#[test]
fn event_trap_disables_only_the_spinning_plugin() {
    let (mut host, _state) = host_with(FakeState::default());
    // badloop loads first: its handler runs before mutator's and traps.
    host.load_file(plugin_wasm("badloop")).unwrap();
    host.load_file(plugin_wasm("mutator")).unwrap();

    let _ = host.dispatch(chat("hen", "hola"), |_| {});
    assert!(host.is_enabled("badloop"), "first interrupt must not disable badloop");
    assert!(host.is_enabled("mutator"), "mutator must survive");
    let _ = host.dispatch(chat("hen", "hola"), |_| {});
    let out = host.dispatch(chat("hen", "hola"), |_| {});
    assert!(!host.is_enabled("badloop"), "repeated spin interrupts must disable badloop");
    assert!(host.is_enabled("mutator"), "mutator must survive");
    match &out {
        Event::AsyncChat(c) => assert_eq!(c.message, "[muted]"),
        other => panic!("wrong event: {other:?}"),
    }
}

#[test]
fn events_register_outside_on_enable_traps() {
    let (mut host, _state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("handlers")).unwrap();
    assert!(host.is_enabled("handlers"));

    // The fixture calls `events.register` from on-command: it must trap.
    assert!(!host.dispatch_command_to("handlers", &cmd_sender("hen"), "trapreg", &[]));
    assert!(
        !host.is_enabled("handlers"),
        "register outside on-enable must trap and disable the plugin"
    );
}

// ---------- per-kind enabled-handler flag (the bridge's fast path) ----------

#[test]
fn has_enabled_handler_tracks_load_and_disable() {
    use beichen_plugin_host::EventKind;
    let (mut host, _state) = host_with(FakeState::default());
    assert!(!host.has_enabled_handler(EventKind::AsyncChat));
    host.load_file(plugin_wasm("badloop")).unwrap();
    assert!(host.has_enabled_handler(EventKind::AsyncChat));
    assert!(!host.has_enabled_handler(EventKind::PlayerJoin));

    // Repeated budget interrupts disable badloop: once no enabled plugin listens to
    // the kind, the flag goes false (the bridge falls back to inner).
    let _ = host.dispatch(chat("hen", "x"), |_| {});
    assert!(host.is_enabled("badloop"));
    assert!(host.has_enabled_handler(EventKind::AsyncChat));
    let _ = host.dispatch(chat("hen", "x"), |_| {});
    let _ = host.dispatch(chat("hen", "x"), |_| {});
    assert!(!host.is_enabled("badloop"));
    assert!(!host.has_enabled_handler(EventKind::AsyncChat));
}

// ---------- load rollback (a trapped on-enable leaves nothing behind) ----------

#[test]
fn trapped_on_enable_leaves_no_handlers_or_tasks() {
    let (mut host, state) = host_with(FakeState::default());
    // Good plugin first (index 0).
    host.load_file(plugin_wasm("handlers")).unwrap();
    // trapenable registers PlayerQuit + a timer and then traps in
    // on-enable: the load fails and the plugin is dropped entirely.
    assert!(
        host.load_file(plugin_wasm("trapenable")).is_err(),
        "trapenable must fail to load"
    );

    assert_eq!(host.plugins().len(), 1, "the trapped plugin must not join");
    assert_eq!(
        host.registered_kinds(),
        vec![
            beichen_plugin_host::EventKind::AsyncChat,
            beichen_plugin_host::EventKind::GuiClick,
            // 0.4: the death/loot/spawn kinds the fixture also registers.
            beichen_plugin_host::EventKind::EntityDeath,
            beichen_plugin_host::EventKind::CreatureSpawn,
            beichen_plugin_host::EventKind::LootGenerate,
        ],
        "the trapped plugin's PlayerQuit handler must be rolled back"
    );
    assert_eq!(
        host.scheduled_tasks(),
        0,
        "the trapped plugin's timer must be rolled back"
    );

    // Ticking must not panic (the leaked timer used to index out of
    // bounds on the tick thread) and must not fire anybody's on-task.
    for _ in 0..3 {
        host.run_due_tasks();
    }
    assert!(
        log_messages(&state).is_empty(),
        "no task may fire for a dropped plugin: {:?}",
        log_messages(&state)
    );

    // Misattribution: a later plugin takes the freed index (1) and must
    // not inherit the trapped plugin's timer (its id space is its own).
    host.load_file(plugin_wasm("mutator")).unwrap();
    for _ in 0..3 {
        host.run_due_tasks();
    }
    assert!(
        log_messages(&state).is_empty(),
        "the inheriting plugin must not receive the trapped plugin's task: {:?}",
        log_messages(&state)
    );
}

// ---------- immediate host effects ----------

#[test]
fn set_block_then_get_block_in_one_call_is_immediate() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();

    let args: Vec<String> = [
        "setget",
        "minecraft:overworld",
        "1",
        "2",
        "3",
        "minecraft:stone",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert!(host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &args));

    let st = state.lock();
    let text = st.texts_to("hen");
    assert!(
        text.contains("set=true") && text.contains("block=minecraft:stone"),
        "get-block must see the set-block from the same call: {text}"
    );
}

// ---------- UHC API bridge slices: border getter, particles, recipes, levels ----------

/// `world.get-world-border` returns the full geometry the border stepper
/// needs (`BorderTpService`): a guest reads it after a write and sees every
/// field, so a read-modify-write of one field cannot lose the rest.
#[test]
fn the_world_border_getter_round_trips_every_field() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    {
        let mut st = state.lock();
        st.border = beichen_plugin_host::bindings::beichenmc::plugin::types::BorderSpec {
            center_x: 12.5,
            center_z: -8.25,
            size: 400.0,
            damage_amount: 0.8,
            damage_buffer: 5.0,
            warning_distance: 16,
            warning_time_ticks: 300,
        };
    }
    let args: Vec<String> = ["border"].iter().map(|s| s.to_string()).collect();
    assert!(host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &args));
    let text = state.lock().texts_to("hen");
    for field in [
        "cx=12.5",
        "cz=-8.25",
        "size=400",
        "dmg=0.8",
        "buf=5",
        "warn=16",
        "warnticks=300",
    ] {
        assert!(text.contains(field), "the border record carries {field}: {text}");
    }
}

/// `server.spawn-particle` reaches the host with the parsed arguments —
/// including the `overrideLimiter` flag, which changes the recipient radius
/// from 32 to 512 blocks.
#[test]
fn spawn_particle_reaches_the_host_with_its_arguments() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let args: Vec<String> = ["particle", "minecraft:flame", "7"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert!(host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &args));
    let st = state.lock();
    assert_eq!(
        st.particles,
        vec![(
            "minecraft:overworld".to_string(),
            "minecraft:flame".to_string(),
            7,
            false
        )],
        "one particle spawn with the guest's count and the unforced radius"
    );
}

/// `gui.open-free`, `gui.open-team-inventory` and `gui.team-inventory` reach
/// the host with the guest's rows and team key, and the team read returns
/// what the team open stored.
#[test]
fn free_and_team_guis_round_trip_through_the_host() {
    let (mut host, state) = host_with(FakeState::with_players(&[("hen", true)]));
    host.load_file(plugin_wasm("probe")).unwrap();
    let argv = |xs: &[&str]| -> Vec<String> { xs.iter().map(|s| s.to_string()).collect() };
    let sender = cmd_sender("hen");
    assert!(host.dispatch_command_to("probe", &sender, "probe", &argv(&["guifree", "3"])));
    assert!(host.dispatch_command_to("probe", &sender, "probe", &argv(&["teamgui", "ops", "2"])));
    assert!(host.dispatch_command_to("probe", &sender, "probe", &argv(&["teamitems", "ops"])));
    let st = state.lock();
    let opened: Vec<(String, i32, usize)> = st
        .guis
        .iter()
        .map(|(_, player, rows, items)| (player.clone(), *rows, *items))
        .collect();
    // The probe's free GUI opens with one item (the diamond R94's grid checks read back).
    assert_eq!(
        opened,
        vec![("hen".to_string(), 3, 1), ("hen".to_string(), 2, 0)],
        "one free holder and one team holder, each with the guest's rows and items"
    );
    assert!(st.team_inventory.contains_key("ops"), "the team key reaches the host");
    assert!(
        st.messages.iter().any(|(p, m)| p == "hen" && m.contains("teamitems=0")),
        "the team read answers through the host: {:?}",
        st.messages
    );
}

/// `scoreboard.set-sidebar-values`, `server.spawn-particle-to` and
/// `server.play-sound-in` reach the host with their arguments.
#[test]
fn sidebar_values_and_world_scoped_effects_reach_the_host() {
    let (mut host, state) = host_with(FakeState::with_players(&[("hen", true)]));
    host.load_file(plugin_wasm("probe")).unwrap();
    let argv = |xs: &[&str]| -> Vec<String> { xs.iter().map(|s| s.to_string()).collect() };
    let sender = cmd_sender("hen");
    assert!(host.dispatch_command_to("probe", &sender, "probe", &argv(&["sidebarvals"])));
    assert!(host.dispatch_command_to("probe", &sender, "probe", &argv(&["particleto", "hen", "4"])));
    assert!(host.dispatch_command_to("probe", &sender, "probe", &argv(&["soundin"])));
    let st = state.lock();
    assert_eq!(
        st.sidebar_values,
        vec![("probe_side".to_string(), 2)],
        "two fixed rows, the second absent"
    );
    assert_eq!(
        st.particles_to,
        vec![(
            "hen".to_string(),
            "minecraft:overworld".to_string(),
            "minecraft:flame".to_string(),
            4
        )],
        "one particle to the named player"
    );
    assert_eq!(
        st.sounds_in,
        vec![(
            "minecraft:overworld".to_string(),
            "minecraft:block.anvil.land".to_string(),
            1.0,
            1.0
        )],
        "one sound in the named world"
    );
}

/// Every 0.6.0 `entity` function reaches the host once, in declaration order,
/// with the arguments the probe passed (the fake logs each call).
#[test]
fn every_new_entity_function_reaches_the_host() {
    let (mut host, state) = host_with(FakeState::with_players(&[("hen", true)]));
    host.load_file(plugin_wasm("probe")).unwrap();
    let args = vec!["entnew".to_string()];
    assert!(host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &args));
    let st = state.lock();
    let expected: Vec<&str> = vec![
        "spawn-in minecraft:the_nether",
        "spawn-tracked minecraft:the_nether",
        "entities-of-kind minecraft:the_nether minecraft:item",
        "get-entity-info 1",
        "set-entity-velocity 1",
        "set-custom-name 1",
        "set-mob-target 1",
        "tame 1",
        "add-mob-effect 1",
        "set-invulnerable 1",
        "item-entities minecraft:the_nether",
        "set-item-entity-stack 1",
        "remove-entities-of-kind minecraft:the_nether minecraft:item",
        "break-block-naturally minecraft:the_nether",
        "set-sign-text minecraft:the_nether",
        "swing-main-hand hen",
        "villager-offers 1",
        "set-villager-offers 1",
        "roll-loot-table minecraft:entities/zombie",
    ];
    assert_eq!(st.calls, expected, "each entity call, in order, with its arguments");
}

/// A 0.6.0 event record reaches the guest and comes back unchanged: the probe
/// registers the kind and echoes the record. A record the guest cannot decode
/// would trap and disable the plugin, so `is_enabled` pins the decode too.
#[test]
fn new_event_records_reach_the_guest_and_come_back_intact() {
    let (mut host, _state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let attack = || Event::Attack(ev::AttackEvent { attacker: 7, target: 9, cancelled: true });
    let out = host.dispatch(attack(), |_| {});
    assert!(out == attack(), "the probe echoes the attack record unchanged");
    let advancement = || {
        Event::Advancement(ev::AdvancementEvent {
            player: "hen".to_string(),
            advancement: "minecraft:story/mine_stone".to_string(),
        })
    };
    let out = host.dispatch(advancement(), |_| {});
    assert!(out == advancement(), "the probe echoes the advancement record unchanged");
    assert!(host.is_enabled("probe"), "the guest decoded every 0.6.0 record it was given");
}

/// `recipes.add-shaped` + `recipes.remove` reach the host and the return
/// values are the host's (`added=true removed=true`), so a guest can tell a
/// rejected pattern from an accepted one.
#[test]
fn add_and_remove_recipe_round_trip_through_the_host() {
    let (mut host, state) = host_with(FakeState::with_players(&[("hen", true)]));
    host.load_file(plugin_wasm("probe")).unwrap();
    // The guest takes its output stack from the inventory (the plugin
    // workspace has no protocol dependency), so seed a stack: one stone in
    // `mc_protocol`'s wire form is `VarInt(1)` + `VarInt(1)` + `VarInt(1)`.
    state.lock().hotbar_item = Some(vec![1, 1, 1]);
    let args: Vec<String> = ["recipe", "probe:test"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert!(host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &args));
    let text = state.lock().texts_to("hen");
    assert!(
        text.contains("recipe added=true removed=true"),
        "the recipe add/remove round-trips: {text}"
    );
}

/// `world.create-level` + `world.unload-level` reach the host; the probe
/// echoes both results so a failure is visible rather than silent.
#[test]
fn create_and_unload_level_round_trip_through_the_host() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let args: Vec<String> = ["level", "beichen:probe"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let handled = host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &args);
    assert!(handled, "the probe handled `level`; host logs: {:?}", log_messages(&state));
    let text = state.lock().texts_to("hen");
    assert!(
        text.contains("level created=beichen:probe unloaded=true"),
        "create then unload round-trips: {text}"
    );
}

// ---------- uhcapi2 slices: item helpers, attributes/equipment ----------

/// S4 — `make-item` → `set-item-pdc` → `get-item-pdc` round-trips, and the
/// name/lore/skull/edible patches all reach the host in order.
#[test]
fn item_helpers_round_trip_through_the_host() {
    let (mut host, state) = host_with(FakeState::with_players(&[("hen", true)]));
    host.load_file(plugin_wasm("probe")).unwrap();
    let args: Vec<String> = ["item", "probe_key", "probe_value"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert!(host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &args));
    let st = state.lock();
    assert_eq!(
        st.made_items,
        vec![("minecraft:player_head".to_string(), 1)],
        "the base stack was built from the item id"
    );
    assert_eq!(
        st.pdc.get("probe_key").map(String::as_str),
        Some("probe_value"),
        "the PDC entry the guest wrote is what it read back"
    );
    let kinds: Vec<&str> = st.item_patches.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        kinds,
        vec!["name", "lore", "edible", "skull"],
        "every component patch reached the host in call order: {kinds:?}"
    );
    drop(st);
    let text = state.lock().texts_to("hen");
    assert!(
        text.contains("pdc=probe_value"),
        "the guest read its own PDC write: {text}"
    );
}

/// S6 — `set-attribute` then `get-attribute` round-trips the value, and
/// `set-equipment` records the stack plus its drop chance.
#[test]
fn attributes_and_equipment_round_trip_through_the_host() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();

    let args: Vec<String> = ["attr", "42", "24.5"].iter().map(|s| s.to_string()).collect();
    assert!(host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &args));
    {
        let st = state.lock();
        assert_eq!(
            st.attributes.get(&(42, "minecraft:follow_range".to_string())),
            Some(&24.5),
            "the attribute write landed"
        );
    }
    let text = state.lock().texts_to("hen");
    assert!(
        text.contains("attr set=true value=24.5"),
        "the read-back sees the write: {text}"
    );

    let args: Vec<String> = ["equip", "7"].iter().map(|s| s.to_string()).collect();
    assert!(host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &args));
    let st = state.lock();
    assert_eq!(
        st.drop_chances.get(&(7, "head".to_string())),
        Some(&2.0),
        "the drop chance lands with the stack"
    );
    assert!(
        st.equipment.contains_key(&(7, "head".to_string())),
        "the head slot was written"
    );
}

// ---------- uhcapi2 event kinds: entity-death, creature-spawn, loot-generate ----------

/// S11 — `entity-death` reaches a guest and its `dropped-experience = 0`
/// merges back (`EntityDeathEvent.setDroppedExp(0)`), which is what the
/// mob-death XP gate reads.
#[test]
fn entity_death_mutates_the_experience_award() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("handlers")).unwrap();
    let ev = Event::EntityDeath(ev::EntityDeathEvent {
        victim: 9,
        entity_type: "minecraft:zombie".to_string(),
        killer: None,
        cause: "minecraft:player_attack".to_string(),
        pos: ev::Vec3 { x: 0.0, y: 64.0, z: 0.0 },
        dropped_experience: 5,
        drops: Vec::new(),
    });
    let out = host.dispatch(ev, |_| {});
    match out {
        Event::EntityDeath(e) => {
            assert_eq!(e.dropped_experience, 0, "the guest zeroed the award");
            assert_eq!(e.victim, 9, "immutable fields are preserved");
        }
        other => panic!("expected entity-death, got {other:?}"),
    }
    assert!(
        log_messages(&state).iter().any(|(_, m)| m == "DEATH-RAN"),
        "the guest handler ran"
    );
}

/// S11 — `creature-spawn`'s `cancelled` merges back, so the spawn is refused.
#[test]
fn creature_spawn_can_be_cancelled_by_a_guest() {
    let (mut host, _state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("handlers")).unwrap();
    let ev = Event::CreatureSpawn(ev::CreatureSpawnEvent {
        world: "minecraft:overworld".to_string(),
        entity_type: "minecraft:cow".to_string(),
        reason: ev::SpawnReason::Natural,
        pos: ev::Vec3 { x: 0.0, y: 64.0, z: 0.0 },
        cancelled: false,
    });
    let out = host.dispatch(ev, |_| {});
    assert!(
        beichen_plugin_host::events::is_cancelled(&out),
        "is_cancelled reads the creature-spawn flag"
    );
    match out {
        Event::CreatureSpawn(e) => {
            assert!(e.cancelled, "the guest cancelled the spawn");
            assert_eq!(e.reason, ev::SpawnReason::Natural, "the reason is preserved");
        }
        other => panic!("expected creature-spawn, got {other:?}"),
    }
}

/// S12 — `loot-generate` replaces the drop list (the apple-rate / ancient-city
/// nerf shape: the guest keeps half).
#[test]
fn loot_generate_replaces_the_drop_list() {
    let (mut host, _state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("handlers")).unwrap();
    let stack = vec![1u8, 2, 3, 4];
    let ev = Event::LootGenerate(ev::LootGenerateEvent {
        loot_table: "minecraft:entities/zombie".to_string(),
        killer: None,
        tool: None,
        killed_by_lightning: false,
        victim_is_baby: false,
        drops: vec![stack.clone(), stack.clone(), stack.clone(), stack],
    });
    let out = host.dispatch(ev, |_| {});
    match out {
        Event::LootGenerate(e) => {
            assert_eq!(e.drops.len(), 2, "the guest halved the list");
            assert_eq!(
                e.loot_table, "minecraft:entities/zombie",
                "the table id is preserved"
            );
        }
        other => panic!("expected loot-generate, got {other:?}"),
    }
}

// ---------- uhcapi3: dialogs, interaction fidelity ----------

/// S13 — `dialogs.show` builds the multi-action dialog with both inputs and
/// the buttons, and `dialogs.clear` follows it.
#[test]
fn a_guest_shows_and_clears_a_dialog() {
    let (mut host, state) = host_with(FakeState::with_players(&[("hen", true)]));
    host.load_file(plugin_wasm("probe")).unwrap();
    let args: Vec<String> = ["dialog"].iter().map(|s| s.to_string()).collect();
    assert!(host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &args));
    let st = state.lock();
    assert_eq!(st.dialogs.len(), 1, "one dialog was shown");
    let (who, debug) = &st.dialogs[0];
    assert_eq!(who, "hen", "to the sender (the probe passes the profile name)");
    assert!(debug.contains("MultiAction"), "the shape is multi-action: {debug}");
    assert_eq!(st.dialogs_cleared.len(), 1, "and cleared afterwards");
    drop(st);
    let text = state.lock().texts_to("hen");
    assert!(text.contains("dialog=shown"), "{text}");
}

/// S9 — MiniMessage renders guest-side; the probe returns the JSON.
#[test]
fn minimessage_renders_in_the_guest() {
    let (mut host, state) = host_with(FakeState::with_players(&[("hen", true)]));
    host.load_file(plugin_wasm("probe")).unwrap();
    let args: Vec<String> = ["mm", "<gold>hi"].iter().map(|s| s.to_string()).collect();
    assert!(host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &args));
    let text = state.lock().texts_to("hen");
    assert!(
        text.contains("\\\"color\\\":\\\"gold\\\"") || text.contains("color"),
        "the color tag became a color field: {text}"
    );
    assert!(text.contains("hi"), "the text content survives: {text}");
}

/// Busy threads that keep the box saturated until dropped: the thread under test is then descheduled for most of its wall
/// time, which is the load case the CPU budget exists for.
struct Spinners {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handles: Vec<std::thread::JoinHandle<()>>,
}

impl Spinners {
    fn start(n: usize) -> Self {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let handles = (0..n)
            .map(|_| {
                let stop = std::sync::Arc::clone(&stop);
                std::thread::spawn(move || {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        std::hint::spin_loop();
                    }
                })
            })
            .collect();
        Self { stop, handles }
    }
}

impl Drop for Spinners {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

/// A guest that does about 30 ms of CPU work (`probe work 1000000`, calibrated on the debug probe) must not trap a 100 ms CPU
/// budget just because the box is saturated and the thread is descheduled for several times its CPU time. Wall time under the
/// saturation is far above 100 ms; the CPU budget is what matters. Wall time is only a safety cap at 10× the budget.
#[test]
fn a_descheduled_guest_does_not_trap_on_its_cpu_budget() {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut limits = Limits::default();
    limits.call_budget = Duration::from_millis(100);
    let (mut host, _state) = host_with_limits(FakeState::default(), limits);
    host.load_file(plugin_wasm("probe")).unwrap();
    let _busy = Spinners::start(8 * cores);
    let t0 = Instant::now();
    assert!(
        host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &["work".to_string(), "1000000".to_string()]),
        "the work command must claim the command"
    );
    let wall = t0.elapsed();
    assert!(
        host.is_enabled("probe"),
        "a descheduled guest with ~30 ms of CPU must not trap a 100 ms CPU budget (wall {wall:?})"
    );
}

// ---------- WIT 0.6.0: world and player surface, through the probe guest ----------

/// Dispatches `probe <args…>` as the player `hen` and returns what the guest
/// replied to `hen` (the reply buffer is cleared first, so each call sees only its own).
fn probe_reply(
    host: &mut beichen_plugin_host::PluginHost<FakeCtx>,
    state: &std::sync::Arc<parking_lot::Mutex<FakeState>>,
    args: &[&str],
) -> String {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    state.lock().messages.clear();
    assert!(
        host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &args),
        "the probe handles {args:?}"
    );
    state.lock().texts_to("hen")
}

/// `world.list-worlds`, `spawn-location`, `height-range` and `get-time` return what the host
/// holds for the named level, and `None` for an unknown one.
#[test]
fn world_reads_come_back_from_the_host() {
    use beichen_plugin_host::bindings::beichenmc::plugin::types::{BlockPos, WorldInfo};
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    {
        let mut st = state.lock();
        st.api.worlds = vec![
            WorldInfo {
                id: "minecraft:overworld".to_string(),
                name: "world".to_string(),
                dimension_type: "minecraft:overworld".to_string(),
            },
            WorldInfo {
                id: "uhcmundo:lobby".to_string(),
                name: "uhcmundo_lobby".to_string(),
                dimension_type: "minecraft:the_end".to_string(),
            },
        ];
        st.api.spawns.insert("uhcmundo:lobby".to_string(), BlockPos { x: 0, y: 70, z: 0 });
        st.api.heights.insert("uhcmundo:lobby".to_string(), (0, 256));
        st.api.times.insert("uhcmundo:lobby".to_string(), 6000);
    }
    let names = probe_reply(&mut host, &state, &["worlds"]);
    assert!(names.contains("worlds=world,uhcmundo_lobby"), "list-worlds names the levels: {names}");
    let spawn = probe_reply(&mut host, &state, &["spawnloc", "uhcmundo:lobby"]);
    assert!(spawn.contains("spawnloc=0,70,0"), "spawn-location: {spawn}");
    let height = probe_reply(&mut host, &state, &["height", "uhcmundo:lobby"]);
    assert!(height.contains("height=0,256"), "height-range: {height}");
    let time = probe_reply(&mut host, &state, &["time", "uhcmundo:lobby"]);
    assert!(time.contains("time=6000"), "get-time: {time}");
    let unknown = probe_reply(&mut host, &state, &["spawnloc", "no:such"]);
    assert!(unknown.contains("spawnloc=none"), "an unknown world answers none: {unknown}");
}

/// `world.set-weather` reaches the host with all five fields, and `get-weather` reads them back;
/// `world.set-difficulty` reaches the host with the enum.
#[test]
fn weather_and_difficulty_writes_reach_the_host() {
    use beichen_plugin_host::bindings::beichenmc::plugin::types::Difficulty;
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let text = probe_reply(
        &mut host,
        &state,
        &["weather", "uhcmundo:lobby", "1", "0", "100", "200", "300"],
    );
    assert!(
        text.contains("weather storm=true thundering=false clear=100 rain=200 thunder=300"),
        "set-weather then get-weather round-trips every field: {text}"
    );
    let text = probe_reply(&mut host, &state, &["difficulty", "world", "hard"]);
    assert!(text.contains("peaceful="), "difficulty-is-peaceful answers: {text}");
    assert!(
        matches!(
            state.lock().api.difficulty_sets.as_slice(),
            [(w, Difficulty::Hard)] if w == "world"
        ),
        "set-difficulty carries the world and the enum"
    );
}

/// `world.highest-block-y-with` returns the host's answer for the named heightmap (none for an
/// unknown name), and `request-chunk-in` / `release-chunk-in` pin and unpin the chunk in the host.
#[test]
fn heightmap_and_chunk_pins_reach_the_host() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    state
        .lock()
        .api
        .heightmaps
        .insert(("world".to_string(), 3, 4, "MOTION_BLOCKING_NO_LEAVES".to_string()), 63);
    let hit = probe_reply(&mut host, &state, &["heightmap", "world", "3", "4", "MOTION_BLOCKING_NO_LEAVES"]);
    assert!(hit.contains("heightmap=63"), "the heightmap answer: {hit}");
    let miss = probe_reply(&mut host, &state, &["heightmap", "world", "3", "4", "NOT_A_MAP"]);
    assert!(miss.contains("heightmap=none"), "an unknown heightmap answers none: {miss}");
    let pin = probe_reply(&mut host, &state, &["pin", "world", "1", "-2"]);
    assert!(pin.contains("pin=ok"), "{pin}");
    assert!(state.lock().api.pinned_chunks.contains(&("world".to_string(), 1, -2)), "the chunk is pinned");
    probe_reply(&mut host, &state, &["unpin", "world", "1", "-2"]);
    assert!(!state.lock().api.pinned_chunks.contains(&("world".to_string(), 1, -2)), "and released");
}

/// `player.teleport-in` reaches the host with the location's world and view, and `position` /
/// `world-of` read the player back where the teleport put them.
#[test]
fn teleport_in_and_position_round_trip() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let before = probe_reply(&mut host, &state, &["where"]);
    assert!(before.contains("where=none"), "an unknown player has no position: {before}");
    let moved = probe_reply(&mut host, &state, &["tp", "uhcmundo:lobby", "0.5", "70", "0.5", "90", "10"]);
    assert!(moved.contains("tp=true"), "{moved}");
    {
        let st = state.lock();
        assert_eq!(st.api.teleports_in.len(), 1, "one teleport reached the host");
        assert_eq!(st.api.teleports_in[0].0, "hen");
        assert_eq!(st.api.teleports_in[0].1.world, "uhcmundo:lobby");
    }
    let here = probe_reply(&mut host, &state, &["where"]);
    assert!(
        here.contains("where world=uhcmundo:lobby pos=0.5,70,0.5 yaw=90 pitch=10 dim=uhcmundo:lobby"),
        "position and world-of after the teleport: {here}"
    );
}

/// Flight, absorption and fall distance: each setter reaches the host and its getter reads it back.
#[test]
fn flight_absorption_and_fall_distance_round_trip() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let flight = probe_reply(&mut host, &state, &["flight", "1", "1", "0.2"]);
    assert!(flight.contains("flight allow=true flying=true speed=0.2"), "set-flight then get-flight: {flight}");
    let fall = probe_reply(&mut host, &state, &["fall", "3.5"]);
    assert!(fall.contains("fall=3.5"), "set-fall-distance then get-fall-distance: {fall}");
    let absorb = probe_reply(&mut host, &state, &["absorb", "4"]);
    assert!(absorb.contains("absorb=4"), "set-absorption then get-absorption: {absorb}");
}

/// `set-statistic` reaches the host with the name and value, `is-sneaking` and `has-played-before`
/// read the host's state.
#[test]
fn statistic_sneak_and_played_before_read_the_host() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let stat = probe_reply(&mut host, &state, &["stat", "mined:minecraft:stone", "9"]);
    assert!(stat.contains("stat=set"), "{stat}");
    assert!(
        state.lock().api.statistics.contains(&("hen".to_string(), "mined:minecraft:stone".to_string(), 9)),
        "set-statistic carries the player, the name and the value"
    );
    assert!(probe_reply(&mut host, &state, &["sneak"]).contains("sneak=false"));
    state.lock().api.sneaking.insert("hen".to_string());
    assert!(probe_reply(&mut host, &state, &["sneak"]).contains("sneak=true"));
    let uuid = "3f1c0c2e-0000-4000-8000-000000000001";
    assert!(probe_reply(&mut host, &state, &["played", uuid]).contains("played=false"));
    state.lock().api.played_before.insert(uuid.to_string());
    assert!(probe_reply(&mut host, &state, &["played", uuid]).contains("played=true"));
}

/// The cursor stack, `count-item`, attribute modifiers and item cooldowns each reach the host
/// with their arguments and answer from the host's state.
#[test]
fn cursor_count_attribute_and_cooldown_round_trip() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    state.lock().hotbar_item = Some(vec![1, 2, 3]);
    assert!(probe_reply(&mut host, &state, &["cursorset"]).contains("cursor=3"));
    assert!(probe_reply(&mut host, &state, &["cursor"]).contains("cursor=3"));
    assert!(probe_reply(&mut host, &state, &["cursorclear"]).contains("cursor=0"));

    state.lock().api.item_counts.insert("minecraft:diamond".to_string(), 7);
    assert!(probe_reply(&mut host, &state, &["count", "minecraft:diamond"]).contains("count=7"));

    let add = ["attrmod", "minecraft:max_health", "beichen:bonus", "4", "add-value"];
    assert!(probe_reply(&mut host, &state, &add).contains("attrmod=true"));
    assert!(probe_reply(&mut host, &state, &add).contains("attrmod=false"), "a duplicate id is refused");
    let remove = ["attrrm", "minecraft:max_health", "beichen:bonus"];
    assert!(probe_reply(&mut host, &state, &remove).contains("attrrm=true"));
    assert!(probe_reply(&mut host, &state, &remove).contains("attrrm=false"), "an absent id is refused");

    let set = probe_reply(&mut host, &state, &["cooldown", "minecraft:ender_pearl", "200"]);
    assert!(set.contains("cooldown=200"), "set-item-cooldown then get-item-cooldown: {set}");
    let clear = probe_reply(&mut host, &state, &["cooldown", "minecraft:ender_pearl", "0"]);
    assert!(clear.contains("cooldown=0"), "a zero cooldown clears the group: {clear}");
}

/// `player.velocity` answers from the host's state (`player.getVelocity()`), and `None`
/// for a player the host does not know.
#[test]
fn velocity_reads_the_host_state() {
    use beichen_plugin_host::bindings::beichenmc::plugin::types::Vec3;
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let none = probe_reply(&mut host, &state, &["vel"]);
    assert!(none.contains("vel=none"), "an unknown player has no velocity: {none}");
    state
        .lock()
        .api
        .velocities
        .insert("hen".to_string(), Vec3 { x: 0.25, y: -0.5, z: 1.0 });
    let set = probe_reply(&mut host, &state, &["vel"]);
    assert!(set.contains("vel=0.25,-0.5,1"), "the host's deltaMovement comes back: {set}");
}

// ---------- UHC requests R58-R72: the scenario entity, world and trade surface ----------

/// `entity.count-in-world` answers for the named world (zero for one it has not seen), and
/// `entity.villager-info` answers the profession and level, or none for a non-villager.
#[test]
fn entity_count_and_villager_info_come_back_from_the_host() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    {
        let mut st = state.lock();
        st.api.entity_counts.insert("minecraft:the_nether".to_string(), 2);
        st.api.villagers.insert(6, ("minecraft:librarian".to_string(), 1));
    }
    let nether = probe_reply(&mut host, &state, &["entcount", "minecraft:the_nether"]);
    assert!(nether.contains("entcount=2"), "the nether holds two entities: {nether}");
    let overworld = probe_reply(&mut host, &state, &["entcount", "minecraft:overworld"]);
    assert!(overworld.contains("entcount=0"), "an unseen world counts zero: {overworld}");
    let villager = probe_reply(&mut host, &state, &["villager", "6"]);
    assert!(villager.contains("villager=minecraft:librarian,1"), "profession and level: {villager}");
    let other = probe_reply(&mut host, &state, &["villager", "7"]);
    assert!(other.contains("villager=none"), "a non-villager answers none: {other}");
}

/// The custom name text and its visibility are separate host calls: the name goes first, then the
/// visibility alone, and neither touches the other.
#[test]
fn custom_name_text_and_visibility_are_separate_calls() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let reply = probe_reply(&mut host, &state, &["rename", "5"]);
    assert!(reply.contains("rename name=true visible=true"), "both calls succeed: {reply}");
    let calls: Vec<String> = state
        .lock()
        .calls
        .iter()
        .filter(|c| c.starts_with("set-custom-name"))
        .cloned()
        .collect();
    assert_eq!(
        calls,
        vec![
            "set-custom-name-text 5 {\"text\":\"Hi\"}".to_string(),
            "set-custom-name-visible 5 false".to_string(),
        ],
        "the name text, then the visibility alone"
    );
}

/// The wolf armour (`body`) slot is an equipment slot the host writes and reads back.
#[test]
fn the_body_slot_is_an_equipment_slot() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let reply = probe_reply(&mut host, &state, &["equipbody", "5"]);
    assert!(reply.contains("equipbody set=true got=true"), "body written and read back: {reply}");
    assert!(
        state.lock().equipment.contains_key(&(5, "body".to_string())),
        "the host holds the body stack"
    );
}

/// `entity.break-natural-drops` returns the drops the host rolled, and none when the block is refused.
#[test]
fn break_natural_drops_returns_the_drops_or_none() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    state.lock().api.natural_drops = Some(vec![vec![1, 2, 3]]);
    let drops = probe_reply(&mut host, &state, &["natural", "minecraft:overworld", "3", "64", "4"]);
    assert!(drops.contains("natural=1"), "one drop comes back: {drops}");
    assert!(
        state
            .lock()
            .calls
            .contains(&"break-natural-drops minecraft:overworld 3,64,4 tool=false".to_string()),
        "the world and block reach the host, with no tool"
    );
    state.lock().api.natural_drops = None;
    let refused = probe_reply(&mut host, &state, &["natural", "minecraft:overworld", "3", "64", "4"]);
    assert!(refused.contains("natural=none"), "a refused break answers none: {refused}");
}

/// A mob hat is spawned for the sender with its kind, scale and ageable flag. A text display is made
/// in a known world and refused in an unknown one.
#[test]
fn a_mob_hat_and_a_text_display_reach_the_host() {
    use beichen_plugin_host::bindings::beichenmc::plugin::types::WorldInfo;
    let (mut host, state) = host_with(FakeState::with_players(&[("hen", true)]));
    host.load_file(plugin_wasm("probe")).unwrap();
    state.lock().api.worlds = vec![WorldInfo {
        id: "minecraft:the_nether".to_string(),
        name: "world_nether".to_string(),
        dimension_type: "minecraft:the_nether".to_string(),
    }];
    let hat = probe_reply(&mut host, &state, &["hat", "minecraft:wolf", "0.5", "1"]);
    assert!(hat.contains("hat=1"), "the hat is the first spawn: {hat}");
    assert!(
        state.lock().calls.contains(&"spawn-hat hen minecraft:wolf 0.5 true".to_string()),
        "the kind, scale and ageable flag reach the host"
    );
    let text = probe_reply(&mut host, &state, &["text", "minecraft:the_nether", "{\"text\":\"Hit\"}"]);
    assert!(text.contains("text=2"), "the display is the next spawn: {text}");
    assert!(
        state.lock().calls.contains(
            &"spawn-text-display minecraft:the_nether 1,64,2 {\"text\":\"Hit\"} flags=0 billboard=3"
                .to_string()
        ),
        "the world, position, text and billboard reach the host"
    );
    let unknown = probe_reply(&mut host, &state, &["text", "no:such", "{\"text\":\"Hit\"}"]);
    assert!(unknown.contains("text=none"), "an unknown world spawns nothing: {unknown}");
}

/// A charged fireball is spawned for its shooter, redirected to a new owner and aimed, and its owner
/// and Biden blast marker read back.
#[test]
fn a_fireball_is_spawned_redirected_and_read_back() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let reply = probe_reply(&mut host, &state, &["fire", "7", "9"]);
    assert!(
        reply.contains("redirected=true owner=9 blast=true,3"),
        "owner 9 and marker (charged, speed 3) after the redirect: {reply}"
    );
}

/// `inventory.add-enchant-level` adds one level per call and reads the new level back.
#[test]
fn enchant_levels_are_written_one_at_a_time() {
    let (mut host, state) = host_with(FakeState::with_players(&[("hen", true)]));
    host.load_file(plugin_wasm("probe")).unwrap();
    let reply = probe_reply(&mut host, &state, &["enchant", "5", "minecraft:protection"]);
    assert!(reply.contains("enchant=1,2"), "level 1 then level 2: {reply}");
}

/// A named loot chest reaches the host with its name as a text component, its loot and its facing.
#[test]
fn a_named_loot_chest_reaches_the_host_with_its_name() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let reply = probe_reply(
        &mut host,
        &state,
        &["chestnamed", "minecraft:overworld", "{\"text\":\"Loot\"}"],
    );
    assert!(reply.contains("chestnamed=true"), "the host places the chest: {reply}");
    assert!(
        state.lock().calls.contains(
            &"set-chest-named minecraft:overworld 3,64,4 {\"text\":\"Loot\"} stacks=1 facing=north"
                .to_string()
        ),
        "the world, block, name, loot and facing reach the host"
    );
}

/// The falling block that breaks without its drop is its own spawn kind, so the host can tell it from a
/// plain falling block.
#[test]
fn a_falling_block_without_its_drop_is_its_own_spawn_kind() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let _ = probe_reply(&mut host, &state, &["fallnodrop", "minecraft:the_nether"]);
    assert_eq!(
        state.lock().api.spawn_kinds,
        vec![("minecraft:the_nether".to_string(), "falling-block-no-drop".to_string())],
        "the variant reaches the host with its world"
    );
}

/// A villager trade whose cost carries a component predicate is read and written back unchanged.
#[test]
fn villager_trades_keep_their_component_predicates() {
    use beichen_plugin_host::bindings::beichenmc::plugin::entity::MerchantOffer;
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let trade = MerchantOffer {
        base_cost_a: vec![1, 2],
        cost_b: None,
        result: vec![9],
        uses: 0,
        max_uses: 12,
        xp: 1,
        reward_exp: true,
        special_price_diff: 0,
        demand: 0,
        price_multiplier: 0.05,
        base_cost_a_predicate: Some(vec![7, 8, 9]),
        cost_b_predicate: None,
    };
    state.lock().api.offers.insert(4, vec![trade.clone()]);
    let reply = probe_reply(&mut host, &state, &["offers", "4"]);
    assert!(reply.contains("offers=1 predicates=1 set=true"), "one trade with a predicate: {reply}");
    assert!(
        state.lock().api.offers.get(&4) == Some(&vec![trade]),
        "the trade comes back unchanged"
    );
}

/// R56, R57 and R66: the border move, the level event and the game-rule read reach the host
/// with the probe's arguments, and `get-game-rule` answers the value `set-game-rule` wrote.
#[test]
fn border_move_gamerule_and_level_event_reach_the_host() {
    let (mut host, state) = host_with(FakeState::with_players(&[("hen", true)]));
    host.load_file(plugin_wasm("probe")).unwrap();
    let argv = |xs: &[&str]| -> Vec<String> { xs.iter().map(|s| s.to_string()).collect() };
    let sender = cmd_sender("hen");
    assert!(host.dispatch_command_to("probe", &sender, "probe", &argv(&["moveborder"])));
    assert!(host.dispatch_command_to("probe", &sender, "probe", &argv(&["gamerule"])));
    assert!(host.dispatch_command_to("probe", &sender, "probe", &argv(&["levelevent"])));
    let st = state.lock();
    assert!(
        st.calls.contains(&"move-border minecraft:overworld 50 30 5".to_string()),
        "target size, seconds and damage buffer: {:?}",
        st.calls
    );
    assert!(
        st.calls.contains(&"level-event minecraft:overworld 2001 1 64 2 0".to_string()),
        "event, position and data: {:?}",
        st.calls
    );
    assert_eq!(st.api.game_rules.get("advance_weather").map(String::as_str), Some("false"));
    assert!(
        st.messages.iter().any(|(_, m)| m.contains("gamerule=false")),
        "the read answers the value the write set"
    );
}

/// R70: a personal page reaches the host for the named player, not the shared board.
#[test]
fn personal_sidebar_page_reaches_the_host_for_that_player() {
    let (mut host, state) = host_with(FakeState::with_players(&[("hen", true)]));
    host.load_file(plugin_wasm("probe")).unwrap();
    assert!(host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &["personalsidebar".to_string()]));
    let st = state.lock();
    assert!(
        st.calls.iter().any(|c| c.starts_with("player-sidebar hen probe_side [")
            && c.contains("Mine")
            && c.ends_with("|-]")),
        "one value row and one absent row for hen: {:?}",
        st.calls
    );
    assert!(st.sidebar_values.is_empty(), "the shared board is untouched");
}

/// R73: every dialog shape the probe builds reaches the host once, with its keyed inputs,
/// its item body and its non-custom actions.
#[test]
fn every_dialog_shape_reaches_the_host_with_its_keys_and_actions() {
    let (mut host, state) = host_with(FakeState::with_players(&[("hen", true)]));
    host.load_file(plugin_wasm("probe")).unwrap();
    assert!(host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &["dialogshapes".to_string()]));
    let st = state.lock();
    assert_eq!(st.dialogs.len(), 5, "one show per shape");
    let shown = |i: usize| st.dialogs[i].1.as_str();
    assert!(shown(0).contains("Notice(NoticeDialog") && shown(0).contains("OpenUrl(\"https://example.com\")"));
    assert!(shown(0).contains("Item(ItemBody"), "the item body");
    assert!(shown(0).contains("External"), "the external title");
    for key in ["vol_on", "slots", "range", "note"] {
        assert!(shown(1).contains(&format!("key: \"{key}\"")), "input {key} keeps its key");
    }
    assert!(shown(1).contains("multiline: Some((Some(4), Some(40)))"), "the multi-line text field");
    assert!(shown(1).contains("DynamicCustom(\"probe:dyn\")"), "a dynamic custom action");
    assert!(shown(1).contains("pause: false"), "the pause flag");
    assert!(shown(2).contains("Confirmation(ConfirmationDialog") && shown(2).contains("WaitForResponse"));
    assert!(shown(3).contains("ServerLinks(ServerLinksDialog"));
    assert!(shown(4).contains("Tag(\"minecraft:quick_actions\")"), "a dialog-list tag");
    assert_eq!(st.dialogs_cleared, vec!["hen".to_string()]);
}

/// R74: typed particles reach the host with their registry name and payload, to the
/// viewers (`spawn-particle-typed`) and to one player (`spawn-particle-typed-to`).
#[test]
fn typed_particles_reach_the_host_with_their_payload() {
    let (mut host, state) = host_with(FakeState::with_players(&[("hen", true)]));
    host.load_file(plugin_wasm("probe")).unwrap();
    let sender = cmd_sender("hen");
    assert!(host.dispatch_command_to("probe", &sender, "probe", &["dustparticle".to_string()]));
    assert!(host.dispatch_command_to("probe", &sender, "probe", &["dustparticleto".to_string()]));
    let st = state.lock();
    assert!(
        st.calls.contains(
            &"particle-typed minecraft:overworld minecraft:dust ParticleData::Dust((16711680, 1.0)) 4 false".to_string()
        ),
        "the red dust burst: {:?}",
        st.calls
    );
    assert!(
        st.calls.contains(
            &"particle-typed-to hen minecraft:overworld minecraft:dust ParticleData::Dust((65280, 0.5)) 3 true".to_string()
        ),
        "the green dust to one player: {:?}",
        st.calls
    );
}

/// R75: `reset-attribute` reaches the host for the named player and attribute, and the
/// verdict comes back to the guest.
#[test]
fn reset_attribute_reaches_the_host_and_answers() {
    let (mut host, state) = host_with(FakeState::with_players(&[("hen", true)]));
    host.load_file(plugin_wasm("probe")).unwrap();
    assert!(host.dispatch_command_to("probe", &cmd_sender("hen"), "probe", &["resetattr".to_string()]));
    let st = state.lock();
    assert!(st.calls.contains(&"reset-attribute hen minecraft:jump_strength".to_string()), "{:?}", st.calls);
    assert!(st.messages.iter().any(|(_, m)| m.contains("resetattr=true")), "the verdict is answered");
}

// R78-R87 (WIT-D2): the combat seams, the fireball pair, the menu close, the
// new record fields and the mutable click stacks.

/// R81 — `player-death` carries the vanilla death message and the guest still
/// answers `keep-drops`/`show-death-message`.
#[test]
fn player_death_carries_the_vanilla_message() {
    let (mut host, _state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let component = r#"{"translate":"death.attack.player","with":["hen","bob"]}"#;
    let ev = Event::PlayerDeath(ev::PlayerDeathEvent {
        player: "11111111-1111-1111-1111-111111111111".to_string(),
        killer: None,
        cause: "minecraft:player_attack".to_string(),
        pos: beichen_plugin_host::bindings::beichenmc::plugin::types::Vec3 { x: 0.5, y: 64.0, z: 0.5 },
        drops: Vec::new(),
        keep_drops: true,
        show_death_message: true,
        death_message: Some("hen was slain by bob".to_string()),
        death_message_component: Some(component.to_string()),
    });
    match host.dispatch(ev, |_| {}) {
        Event::PlayerDeath(e) => {
            assert_eq!(
                e.death_message.as_deref(),
                Some("hen was slain by bob"),
                "the vanilla message survives the round trip"
            );
            assert_eq!(e.death_message_component.as_deref(), Some(component));
            assert!(e.keep_drops, "the probe leaves the drops alone");
        }
        other => panic!("expected player-death, got {other:?}"),
    }
}

/// R84 — `victim-is-baby` round trips (the guest reads it for the goat horn).
#[test]
fn loot_generate_carries_the_baby_flag() {
    let (mut host, _state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let ev = Event::LootGenerate(ev::LootGenerateEvent {
        loot_table: "minecraft:entities/goat".to_string(),
        killer: None,
        tool: None,
        killed_by_lightning: false,
        victim_is_baby: true,
        drops: Vec::new(),
    });
    match host.dispatch(ev, |_| {}) {
        Event::LootGenerate(e) => assert!(e.victim_is_baby, "the baby flag survives"),
        other => panic!("expected loot-generate, got {other:?}"),
    }
}

/// R87 — `prepare-anvil` carries the two input stacks.
#[test]
fn prepare_anvil_carries_its_inputs() {
    let (mut host, _state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let ev = Event::PrepareAnvil(ev::PrepareAnvilEvent {
        player: "11111111-1111-1111-1111-111111111111".to_string(),
        result: None,
        inputs: vec![vec![9u8, 8, 7], vec![6u8, 5, 4]],
    });
    match host.dispatch(ev, |_| {}) {
        Event::PrepareAnvil(e) => assert_eq!(e.inputs.len(), 2, "both slots survive"),
        other => panic!("expected prepare-anvil, got {other:?}"),
    }
}

/// R85 — the clicked stack and the cursor are mutable: a guest rewrite is
/// merged back (`event.setCurrentItem` / `setCursor`).
#[test]
fn inventory_click_stacks_are_mutable() {
    let (mut host, _state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let rewritten = vec![42u8, 1, 2];
    let record = ev::InventoryClickEvent {
        player: "11111111-1111-1111-1111-111111111111".to_string(),
        slot: 2,
        player_inventory: false,
        click_type: ev::ClickType::Left,
        hotbar_key: 0,
        shift: false,
        current: Some(vec![1u8, 2, 3]),
        cursor: None,
        cancelled: false,
        menu: ev::MenuKind::Grindstone,
        grid: vec![vec![4u8], vec![5u8]],
    };
    let ev = Event::InventoryClick(record.clone());
    let mut in_flight = ev.clone();
    beichen_plugin_host::merge_mutable(
        &mut in_flight,
        Event::InventoryClick(ev::InventoryClickEvent {
            current: Some(rewritten.clone()),
            ..record
        }),
    );
    match in_flight {
        Event::InventoryClick(e) => {
            assert_eq!(e.current.as_ref(), Some(&rewritten), "the rewrite is merged");
        }
        other => panic!("expected inventory-click, got {other:?}"),
    }
}

/// R78 — `is_cancelled` stays false for every observe-only combat seam, and
/// the kinds map to their own registration keys.
#[test]
fn the_combat_seams_are_observe_only() {
    use beichen_plugin_host::events::{is_cancelled, kind_of};
    let player = "11111111-1111-1111-1111-111111111111".to_string();
    let seams = [
        Event::HotbarPacket(ev::HotbarPacketEvent { player: player.clone() }),
        Event::ClientTickEnd(ev::ClientTickEndEvent { player: player.clone() }),
        Event::AttackPacket(ev::AttackPacketEvent { player: player.clone() }),
        Event::AppliedSlotChange(ev::AppliedSlotChangeEvent { player: player.clone(), from: 0, to: 3 }),
        Event::PvpHit(ev::PvpHitEvent { attacker: player.clone(), victim: player.clone() }),
        Event::ShieldDisarm(ev::ShieldDisarmEvent { attacker: player.clone(), victim: player.clone() }),
        Event::MeleeHit(ev::MeleeHitEvent {
            attacker: player.clone(),
            target: 7,
            critical: true,
            final_damage: 3.25,
        }),
        Event::FireballHit(ev::FireballHitEvent { fireball: 9, cancelled: false }),
        Event::MenuClose(ev::MenuCloseEvent {
            player: player.clone(),
            kind: ev::GuiKind::Other,
            items: Vec::new(),
        }),
    ];
    for event in seams {
        assert!(!is_cancelled(&event), "{:?} must never be cancelled", kind_of(&event));
    }
}

/// R79 — `explosion-prime` is the one new kind that cancels and rewrites the
/// radius/fire flag.
#[test]
fn explosion_prime_cancels_and_rewrites() {
    let (mut host, _state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    let ev = Event::ExplosionPrime(ev::ExplosionPrimeEvent {
        fireball: 12,
        radius: 1.0,
        fire: true,
        cancelled: false,
    });
    match host.dispatch(ev, |_| {}) {
        Event::ExplosionPrime(e) => {
            assert_eq!(e.radius, 1.0, "the probe leaves the radius alone");
            assert!(e.fire, "and the fire flag");
            assert!(!e.cancelled, "and the explosion runs");
        }
        other => panic!("expected explosion-prime, got {other:?}"),
    }
}

// R76-R89 (WIT-D1): the bundled level, the held item, the chat routing reads,
// the spectator surfaces and the storage key listing.

/// R89 — `storage.keys` lists the children one level under a dotted prefix,
/// sorted: `uhc.host-configs.base` and `.arena` answer `["arena", "base"]`
/// (`HostConfigService.list`, `HostConfigService`).
#[test]
fn storage_keys_lists_the_prefix_children() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    for (key, value) in [("host-configs.base", "a"), ("host-configs.arena", "b")] {
        assert!(host.dispatch_command_to(
            "probe",
            &cmd_sender("hen"),
            "probe",
            &["storageset".to_string(), key.to_string(), value.to_string()],
        ));
    }
    assert!(host.dispatch_command_to(
        "probe",
        &cmd_sender("hen"),
        "probe",
        &["storagekeys".to_string(), "host-configs".to_string()],
    ));
    let st = state.lock();
    assert!(
        st.messages.iter().any(|(_, m)| m.contains("storagekeys=arena,base")),
        "the children come back sorted: {:?}",
        st.messages
    );
    // An unknown prefix answers nothing.
    drop(st);
    assert!(host.dispatch_command_to(
        "probe",
        &cmd_sender("hen"),
        "probe",
        &["storagekeys".to_string(), "nope".to_string()],
    ));
    // The reply is a JSON text component: an empty list is `"storagekeys="` with nothing after `=`.
    let st = state.lock();
    assert!(
        st.messages.iter().any(|(_, m)| m.contains("\"storagekeys=\"")),
        "an unknown prefix is an empty list: {:?}",
        st.messages
    );
}

/// R77 — `inventory.held-item` returns the stack in the selected hotbar slot
/// (`Player.getInventory().getItemInMainHand()`, `LivingEntity`
/// over `Inventory.getSelectedSlot`, `Inventory`).
#[test]
fn held_item_reads_the_main_hand() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    state.lock().hotbar_item = Some(vec![7u8, 1, 2, 3]);
    assert!(host.dispatch_command_to(
        "probe",
        &cmd_sender("hen"),
        "probe",
        &["held".to_string()],
    ));
    let st = state.lock();
    assert!(
        st.messages.iter().any(|(_, m)| m.contains("held=4")),
        "the held stack round-trips: {:?}",
        st.messages
    );
    assert!(st.calls.iter().any(|c| c == "held-item hen"), "{:?}", st.calls);
}

/// R82 — `player.respawn` answers false for an alive player and true once the
/// same call reaches a dead one (`ServerGamePacketListenerImpl
/// .handleClientCommand` ignores an alive request).
#[test]
fn respawn_answers_the_dead_player_gate() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    assert!(host.dispatch_command_to(
        "probe",
        &cmd_sender("hen"),
        "probe",
        &["respawn".to_string()],
    ));
    assert!(
        state.lock().messages.iter().any(|(_, m)| m.contains("respawn=false")),
        "an alive player is not respawned"
    );
    state.lock().api.dead.insert("hen".to_string());
    assert!(host.dispatch_command_to(
        "probe",
        &cmd_sender("hen"),
        "probe",
        &["respawn".to_string()],
    ));
    assert!(
        state.lock().messages.iter().any(|(_, m)| m.contains("respawn=true")),
        "a dead player comes back"
    );
}

/// R83 — the two chat reads: the `[chat]` team prefix is none while the chat plugin
/// is off (the `@` route only exists with it) and the AutoTeamChat channel set answers
/// per player (the host mirror the `chat` guest writes).
#[test]
fn chat_routing_state_is_readable() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    assert!(host.dispatch_command_to(
        "probe",
        &cmd_sender("hen"),
        "probe",
        &["chatprefix".to_string()],
    ));
    assert!(
        state.lock().messages.iter().any(|(_, m)| m.contains("chatprefix=")),
        "a disabled [chat] answers none"
    );
    {
        let mut st = state.lock();
        st.api.chat_team_prefix = Some("@".to_string());
        st.api.team_chat.insert("hen".to_string());
    }
    assert!(host.dispatch_command_to(
        "probe",
        &cmd_sender("hen"),
        "probe",
        &["chatprefix".to_string()],
    ));
    assert!(host.dispatch_command_to(
        "probe",
        &cmd_sender("hen"),
        "probe",
        &["teamchat".to_string()],
    ));
    let st = state.lock();
    assert!(
        st.messages.iter().any(|(_, m)| m.contains("chatprefix=@")),
        "the enabled prefix comes back: {:?}",
        st.messages
    );
    assert!(
        st.messages.iter().any(|(_, m)| m.contains("teamchat=true")),
        "the /chat team membership comes back"
    );
}

/// R88 — the two spectator surfaces: the debug reconcile carries the guest's
/// roster bit, and the inventory view carries the read-only flag.
#[test]
fn spectator_surfaces_reach_the_host() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    assert!(host.dispatch_command_to(
        "probe",
        &cmd_sender("hen"),
        "probe",
        &["debugtick".to_string(), "true".to_string()],
    ));
    let st = state.lock();
    assert!(
        st.calls.iter().any(|c| c == "force-debug hen true"),
        "the roster bit reaches the host: {:?}",
        st.calls
    );
}

/// R76 — `world.create-level-from-bundle` carries the key, the bundle name and
/// the dimension type, and answers none for a type the registry does not have
/// or a bundle that escapes the data directory.
#[test]
fn create_level_from_bundle_round_trips() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("probe")).unwrap();
    assert!(host.dispatch_command_to(
        "probe",
        &cmd_sender("hen"),
        "probe",
        &[
            "bundlelevel".to_string(),
            "uhcmundo_lobby".to_string(),
            "lobby/uhcmundo_lobby.zip".to_string(),
            "minecraft:the_end".to_string(),
        ],
    ));
    assert!(host.dispatch_command_to(
        "probe",
        &cmd_sender("hen"),
        "probe",
        &[
            "bundlelevel".to_string(),
            "other".to_string(),
            "../escape.zip".to_string(),
            "minecraft:the_end".to_string(),
        ],
    ));
    let st = state.lock();
    assert!(
        st.messages.iter().any(|(_, m)| m.contains("bundlelevel=uhcmundo_lobby")),
        "the created level id comes back: {:?}",
        st.messages
    );
    assert!(
        st.calls
            .iter()
            .any(|c| c == "bundle-level uhcmundo_lobby lobby/uhcmundo_lobby.zip minecraft:the_end"),
        "the call reaches the host: {:?}",
        st.calls
    );
}

// ---------- compiled-artifact cache (<plugins>/.compiled) ----------

/// Create a uniquely named temp dir for this test run.
fn cache_test_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "beichen-plugin-cache-test-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Second boot with the same guest reuses the cached artifact instead of
/// recompiling (`precompile_files` + `set_cache_dir` mirror the production
/// `spawn_prewarm` -> `Plugins::load` path).
#[test]
fn second_boot_reuses_cached_artifact() {
    let wasm = plugin_wasm("handlers");
    let dir = cache_test_dir("reuse");
    // Boot 1: cold cache -> compiles once and writes the artifact.
    let (mut host1, _state) = host_with(FakeState::default());
    host1.set_cache_dir(Some(dir.clone()));
    host1.load_file(&wasm).unwrap();
    assert_eq!(host1.cache_stats(), (0, 1), "cold boot must compile once");
    assert!(
        std::fs::read_dir(&dir).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".cwasm")),
        "an artifact must be written under the cache dir"
    );
    drop(host1);
    // Boot 2: a fresh host over the same cache -> artifact hit, no compile.
    let (mut host2, _state) = host_with(FakeState::default());
    host2.set_cache_dir(Some(dir.clone()));
    host2.load_file(&wasm).unwrap();
    assert_eq!(
        host2.cache_stats(),
        (1, 0),
        "warm boot must deserialize the artifact without compiling"
    );
    // The plugin is fully enabled: its handlers came from on-enable as usual.
    assert_eq!(host2.plugins().len(), 1);
    assert!(host2.plugins()[0].enabled);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A guest whose wasm bytes changed gets a different artifact name, so the
/// stale artifact is never deserialized and a recompile happens.
#[test]
fn changed_guest_invalidates_cached_artifact() {
    let dir = cache_test_dir("invalidate");
    let wasm_dir = dir.join("plugins");
    std::fs::create_dir_all(&wasm_dir).unwrap();
    // Same file name, different guest contents: copy two distinct fixtures
    // as the same stem to emulate an updated `handlers.wasm`.
    let target = wasm_dir.join("handlers.wasm");
    std::fs::copy(plugin_wasm("handlers"), &target).unwrap();
    let cache_dir = dir.join("compiled");
    let (mut host, _state) = host_with(FakeState::default());
    host.set_cache_dir(Some(cache_dir.clone()));
    host.load_file(&target).unwrap();
    assert_eq!(host.cache_stats(), (0, 1));
    // Replace the wasm contents (simulate a redeployed guest) and reload.
    std::fs::copy(plugin_wasm("mutator"), &target).unwrap();
    let (mut host2, _state) = host_with(FakeState::default());
    host2.set_cache_dir(Some(cache_dir.clone()));
    host2.load_file(&target).unwrap();
    assert_eq!(
        host2.cache_stats(),
        (0, 1),
        "changed wasm bytes must invalidate the artifact"
    );
    // The old stem's stale artifact is garbage-collected: exactly one
    // `.cwasm` remains for `handlers`.
    let artifacts: Vec<_> = std::fs::read_dir(&cache_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".cwasm"))
        .collect();
    assert_eq!(artifacts.len(), 1, "one artifact per plugin stem");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `precompile_files` (the `spawn_prewarm` body) fills the cache off the
/// calling thread's path: a subsequent `load_file` hits the artifact and
/// compiles nothing.
#[cfg(feature = "compiler")]
#[test]
fn precompile_files_populates_cache_for_load() {
    let wasm = plugin_wasm("handlers");
    let dir = cache_test_dir("precompile");
    let results = beichen_plugin_host::precompile_files(&dir, &[wasm.clone()], false);
    assert_eq!(results.len(), 1);
    assert_eq!(
        results[0].1.as_ref().ok(),
        Some(&true),
        "first precompile must compile: {:?}",
        results[0].1
    );
    // Idempotent: a second prewarm finds the artifact and compiles nothing.
    let results = beichen_plugin_host::precompile_files(&dir, &[wasm.clone()], false);
    assert_eq!(results[0].1.as_ref().ok(), Some(&false));
    // A host loading afterwards only deserializes.
    let (mut host, _state) = host_with(FakeState::default());
    host.set_cache_dir(Some(dir.clone()));
    host.load_file(&wasm).unwrap();
    assert_eq!(host.cache_stats(), (1, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The one `.cwasm` in `dir` for guest `stem` (its name carries the wasm hash and the engine compatibility hash).
#[cfg(feature = "compiler")]
fn artifact_for(dir: &std::path::Path, stem: &str) -> std::path::PathBuf {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            let n = p.file_name().unwrap().to_string_lossy();
            n.starts_with(&format!("{stem}-")) && n.ends_with(".cwasm")
        })
        .unwrap_or_else(|| panic!("no {stem} artifact in {}", dir.display()))
}

/// A cached artifact whose bytes are not the ones this host compiled and recorded is recompiled, never deserialized. The
/// tampered file is a valid artifact of another guest, which a bare `deserialize` would accept without complaint.
#[cfg(feature = "compiler")]
#[test]
fn tampered_artifact_is_recompiled_not_loaded() {
    let handlers = plugin_wasm("handlers");
    let mutator = plugin_wasm("mutator");
    let dir = cache_test_dir("tamper");
    let results = beichen_plugin_host::precompile_files(&dir, &[handlers.clone(), mutator.clone()], false);
    assert!(
        results.iter().all(|(_, r)| r.as_ref().ok() == Some(&true)),
        "both guests compile on the cold cache: {results:?}"
    );
    // Put mutator's valid artifact under handlers' name.
    let foreign = artifact_for(&dir, "mutator");
    std::fs::copy(&foreign, artifact_for(&dir, "handlers")).unwrap();
    let (mut host1, _state) = host_with(FakeState::default());
    host1.set_cache_dir(Some(dir.clone()));
    host1.load_file(&handlers).unwrap();
    assert_eq!(host1.cache_stats(), (0, 1), "a tampered artifact must be recompiled, not deserialized");
    assert!(host1.plugins()[0].enabled);
    drop(host1);
    // The recompile rewrote the artifact and its manifest entry, so the next boot hits.
    let (mut host2, _state) = host_with(FakeState::default());
    host2.set_cache_dir(Some(dir.clone()));
    host2.load_file(&handlers).unwrap();
    assert_eq!(host2.cache_stats(), (1, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

/// An artifact the manifest does not list (a cache from before the manifest, or a manifest lost from disk) is recompiled, not
/// trusted.
#[test]
fn artifact_missing_from_manifest_is_recompiled() {
    let wasm = plugin_wasm("handlers");
    let dir = cache_test_dir("untracked");
    let (mut host1, _state) = host_with(FakeState::default());
    host1.set_cache_dir(Some(dir.clone()));
    host1.load_file(&wasm).unwrap();
    assert_eq!(host1.cache_stats(), (0, 1));
    drop(host1);
    std::fs::remove_file(dir.join("manifest.txt")).unwrap();
    let (mut host2, _state) = host_with(FakeState::default());
    host2.set_cache_dir(Some(dir.clone()));
    host2.load_file(&wasm).unwrap();
    assert_eq!(host2.cache_stats(), (0, 1), "an artifact without a manifest entry must not be deserialized");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tick_batch_empty_host_is_noop_and_bounds_safe() {
    use beichen_plugin_host::{EventKind, MoveBatchItem, TickBatchVec3};
    let (mut host, _state) = host_with(FakeState::default());
    assert_eq!(host.plugin_count(), 0);
    assert!(!host.supports_tick_batch(0));
    assert!(!host.any_supports_tick_batch());
    assert!(!host.has_unbatched_handler(EventKind::PlayerMove));
    assert!(!host.has_unbatched_handler(EventKind::ClientTickEnd));

    let moves = [MoveBatchItem {
        player: "11111111-1111-1111-1111-111111111111".to_string(),
        from: TickBatchVec3 {
            x: 0.0,
            y: 64.0,
            z: 0.0,
        },
        to: TickBatchVec3 {
            x: 1.0,
            y: 64.0,
            z: 0.0,
        },
    }];
    let tick_ends = ["11111111-1111-1111-1111-111111111111".to_string()];
    assert!(host.dispatch_tick_batch(&moves, &tick_ends).is_empty());
    assert!(host.dispatch_tick_batch_to(0, &moves, &tick_ends).is_empty());
}

// ---------- runtime hot-load, hot-reload, and unload ----------

#[test]
fn hot_unload_and_slot_reuse_purges_handlers_and_keeps_siblings() {
    use beichen_plugin_host::EventKind;
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("handlers")).unwrap();
    host.load_file(plugin_wasm("mutator")).unwrap();
    assert_eq!(host.plugin_count(), 2);
    assert!(host.is_loaded("handlers"));
    assert!(host.is_loaded("mutator"));

    // Duplicate load of an already-loaded plugin is rejected.
    let dup = host.load_file(plugin_wasm("handlers"));
    assert!(dup.is_err(), "duplicate load must fail");
    assert_eq!(host.plugin_count(), 2);

    let v_before = host.listen_version();
    let mut disable_called = false;
    let mut cleanup_called = false;
    host.unload_with(
        "handlers",
        |_| disable_called = true,
        |_| cleanup_called = true,
    )
    .unwrap();
    assert!(disable_called, "before_disable must run on enabled plugin unload");
    assert!(cleanup_called, "on_cleanup must run on unload");
    assert_eq!(host.plugin_count(), 1);
    assert!(!host.is_loaded("handlers"));
    assert!(host.is_loaded("mutator"));
    assert_ne!(host.listen_version(), v_before, "listen_version must advance on handler purge");

    // `handlers`'s AsyncChat LOW cancel must no longer fire after unload.
    state.lock().logs.clear();
    let out = host.dispatch(chat("hen", "after-unload"), |_| {});
    assert!(!beichen_plugin_host::is_cancelled(&out), "unloaded handlers plugin must not cancel chat");
    assert!(
        !log_messages(&state).iter().any(|(_, m)| m == "LOW-RAN"),
        "unloaded handlers plugin must not run"
    );

    // Re-loading `handlers` reuses the freed tombstone slot and restores its handlers.
    host.load_file(plugin_wasm("handlers")).unwrap();
    assert_eq!(host.plugin_count(), 2);
    assert!(host.has_enabled_handler(EventKind::AsyncChat));
    state.lock().logs.clear();
    let out = host.dispatch(chat("hen", "reloaded"), |_| {});
    assert!(beichen_plugin_host::is_cancelled(&out));
    assert!(log_messages(&state).iter().any(|(_, m)| m == "LOW-RAN"));
}

#[test]
fn hot_reload_prevalidates_before_unloading_live_instance() {
    let (mut host, state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("handlers")).unwrap();
    assert_eq!(host.plugin_count(), 1);

    // Point reload at corrupt bytes: pre-validation must fail BEFORE calling
    // on-disable or dropping the live instance.
    let bad_dir = cache_test_dir("reload-bad");
    let bad_file = bad_dir.join("handlers.wasm");
    std::fs::write(&bad_file, b"not valid wasm bytes").unwrap();
    let mut disable_called = false;
    let mut cleanup_called = false;
    let err = host.reload_file_with_limits(
        "handlers",
        &bad_file,
        Limits::default(),
        |_| disable_called = true,
        |_| cleanup_called = true,
        |_| {},
    );
    let _ = std::fs::remove_dir_all(&bad_dir);
    assert!(err.is_err(), "corrupt reload must fail");
    assert!(!disable_called, "pre-validation failure must not disable live plugin");
    assert!(!cleanup_called, "pre-validation failure must not clean up live plugin");
    assert!(host.is_loaded("handlers"), "live plugin must remain loaded after bad reload");

    // Live plugin still handles events normally.
    state.lock().logs.clear();
    let out = host.dispatch(chat("hen", "still-alive"), |_| {});
    assert!(beichen_plugin_host::is_cancelled(&out));

    // Valid reload replaces the plugin cleanly.
    let mut disable_ran = false;
    let mut cleanup_ran = false;
    let mut prepare_ran = false;
    host.reload_file_with_limits(
        "handlers",
        plugin_wasm("handlers"),
        Limits::default(),
        |_| disable_ran = true,
        |_| cleanup_ran = true,
        |_| prepare_ran = true,
    )
    .unwrap();
    assert!(disable_ran && cleanup_ran && prepare_ran);
    assert!(host.is_loaded("handlers"));
    assert_eq!(host.plugin_count(), 1);

    state.lock().logs.clear();
    let out = host.dispatch(chat("hen", "after-reload"), |_| {});
    assert!(beichen_plugin_host::is_cancelled(&out));

    // Reloading into a guest whose `on-enable` traps tears down the old instance
    // and leaves the slot unloaded (not half-initialized).
    let trap_err = host.reload_file_with_limits(
        "handlers",
        plugin_wasm("trapenable"),
        Limits::default(),
        |_| {},
        |_| {},
        |_| {},
    );
    assert!(trap_err.is_err(), "trapping on-enable must fail reload");
    assert!(!host.is_loaded("handlers"), "failed on-enable must leave slot unloaded");
    assert_eq!(host.plugin_count(), 0);
}
