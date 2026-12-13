//! Tick fault path (`tick::run_loop`, `tick::run_bounded`): a panic inside a
//! tick section ends the loop with `Err(TickPanic)` and hands the `Server`
//! back for a bounded drain of committed work, and a wedged drain is abandoned at its
//! budget. The process-level exit (non-zero, watchdog halt) cannot be asserted
//! in-process; it is checked with `BEICHEN_DEBUG_TICK_FAULT`.

use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use beichen_server::features::SystemEntry;
use beichen_server::server::Server;
use beichen_server::tick::{self, Bounded, TickPanic};
use beichen_testkit::TestServer;

/// The tick probe in `tick.rs` (`PHASE`, `TICK_START_MS`) is process-global, and
/// `run_loop` reports the phase it read after the panic: two test threads ticking
/// their own servers would overwrite each other's phase (`tick.rs:282-299`,
/// ), so a targeted run could assert a foreign phase or a
/// cleared one. Every test in this binary takes this lock for its whole body.
static TICK_PROBE: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    // A failed assertion poisons the lock; the remaining tests are independent
    // runs and must still execute (the probe is re-published every tick).
    TICK_PROBE.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn forced_panic(server: &mut dyn beichen_server::hooks::HostOps) {
    panic!("forced tick panic at tick {}", server.core().tick_count);
}

#[test]
fn panic_in_tick_hook_ends_run_loop_with_error() {
    let _serial = serial();
    let mut h = TestServer::new().expect("boot vanilla");
    h.tick_n(3);
    h.server.core.systems.insert(
        0,
        SystemEntry {
            phase: tick::phase::EVENTS,
            id: beichen_server::features::SystemId::Custom(forced_panic),
        },
    );

    let err = tick::run_loop(&mut h.server).expect_err("a tick panic must end the loop");
    assert_eq!(
        err,
        TickPanic {
            tick: 4,
            phase: "events".to_string(),
            message: "forced tick panic at tick 4".into(),
        }
    );
    // The stop flag is raised so the watchdog thread winds down.
    assert!(h.server.core.stopping.load(Ordering::Relaxed));
    // The caller still owns the `Server`; production drains only committed work.
    assert_eq!(h.server.core.tick_count, 4);
}

#[test]
fn run_loop_returns_ok_on_clean_stop() {
    let _serial = serial();
    let mut h = TestServer::new().expect("boot vanilla");
    h.server.core.stopping.store(true, Ordering::Relaxed);
    assert_eq!(tick::run_loop(&mut h.server), Ok(()));
    assert_eq!(h.server.core.tick_count, 0);
}

#[test]
fn run_bounded_reports_done_panic_and_timeout() {
    let _serial = serial();
    assert_eq!(tick::run_bounded("bounded-done", Duration::from_secs(5), || {}), Bounded::Done);
    assert_eq!(
        tick::run_bounded("bounded-panic", Duration::from_secs(5), || panic!("boom")),
        Bounded::Panicked("boom".into())
    );
    let started = Instant::now();
    let wedged = tick::run_bounded("bounded-wedged", Duration::from_millis(100), || {
        std::thread::sleep(Duration::from_secs(60));
    });
    assert_eq!(wedged, Bounded::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(10), "budget was not honoured");
}

/// A mode that panics in `on_tick` (a real `Server::game.take()` site,
/// `Server::game_hook_tick`) and records its `on_shutdown`.
struct TickPanicMode;

/// Count explicit shutdown invocations by an embedding host.
static MODE_SHUTDOWNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl beichen_server::gameplay::GameMode for TickPanicMode {
    fn listens(&self) -> beichen_server::gameplay::EventMask {
        beichen_server::gameplay::EventMask::EMPTY.with(beichen_server::gameplay::EventKind::Tick)
    }

    fn on_tick(&mut self, _server: &mut Server) {
        panic!("forced mode tick panic");
    }

    fn on_shutdown(&mut self, _server: &mut Server) {
        MODE_SHUTDOWNS.fetch_add(1, Ordering::Relaxed);
    }
}

/// A panic inside a hook site that has the game taken out must leave the mode in
/// `Server::game`, so an embedding host's explicit `run_stop_hooks` still reaches
/// `game.on_shutdown`. Before the slot restored itself, `server.game` stayed
/// `None` and the mode's shutdown never ran.
#[test]
fn a_recoverable_tick_panic_keeps_the_game_for_on_shutdown() {
    let _serial = serial();
    let mut h = TestServer::new().expect("boot vanilla");
    h.tick_n(2);
    h.server.set_game(Box::new(TickPanicMode));
    MODE_SHUTDOWNS.store(0, Ordering::Relaxed);

    let err = tick::run_loop(&mut h.server).expect_err("the mode's tick panic must end the loop");
    assert_eq!(err.message, "forced mode tick panic");
    assert!(h.server.services.game.is_some(), "the taken game must be back in the slot after the panic");

    assert_eq!(MODE_SHUTDOWNS.load(Ordering::Relaxed), 0, "fault recovery must not run guest hooks");
    tick::save_on_stop(&mut h.server);
    assert_eq!(
        MODE_SHUTDOWNS.load(Ordering::Relaxed),
        1,
        "an explicit stop must run the mode's on_shutdown exactly once"
    );
}
