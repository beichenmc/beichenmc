//! Boundary-cost benchmark for the 0.3 WASM plugin API (v2-plan A1).
//!
//! Build the guest fixture first (release: the numbers must not include
//! debug guest code):
//!   cd plugins && cargo build --release -p bench
//! Run:
//!   cargo test -p beichen-plugin-host --release --test boundary_bench -- --ignored --nocapture
//!
//! After 1 000 warm-up iterations of each workload, this measures:
//!   (a) `dispatch` with an `entity-damage` event, ns/call;
//!   (b) one `dispatch_command_to("bench", … "bench" ["1000"])` divided by
//!       1000, ns per host import (the `bench` guest calls
//!       `clock.now-millis` 1000 times per dispatch);
//!   (c) `dispatch` with an `async-chat` event carrying a 256-byte
//!       message, ns/call.
//! (a)/(c) sample 100 000 dispatches each; (b) samples 100 000 dispatches
//! (100 M host imports). Median and p90 are printed per workload. The
//! mock host (`common::FakeCtx`) is the same one `host.rs` uses.
//!
//! A1 decision rule: if (a) or (c) exceeds 20 µs, A3 must make the
//! `entity-damage` and `player-move` handler records ≤ 8 fields.

mod common;

use std::time::Instant;

use beichen_plugin_host::{is_cancelled, Event};
use common::*;

const WARMUP: usize = 1_000;
const EVENT_SAMPLES: usize = 100_000;
const CMD_SAMPLES: usize = 100_000;
/// Host imports per `bench` dispatch (one guest call per import).
const IMPORTS_PER_DISPATCH: f64 = 1_000.0;

/// Median and p90 (nearest-rank) of `samples`, in whatever unit they are.
fn median_p90(mut samples: Vec<u64>) -> (f64, f64) {
    assert!(!samples.is_empty());
    samples.sort_unstable();
    let n = samples.len();
    let median = if n % 2 == 1 {
        samples[n / 2] as f64
    } else {
        (samples[n / 2 - 1] as f64 + samples[n / 2] as f64) / 2.0
    };
    let p90 = samples[(n * 9) / 10].min(samples[n - 1]) as f64;
    (median, p90)
}

fn damage_event() -> Event {
    damage("hen", 3.0)
}

#[test]
#[ignore = "timing benchmark; run with --ignored --nocapture"]
fn boundary_costs() {
    let (mut host, _state) = host_with(FakeState::default());
    host.load_file(plugin_wasm("bench")).expect("load bench.wasm");
    assert!(host.is_enabled("bench"));

    let chat256 = || chat("hen", &"m".repeat(256)); // exactly 256 bytes
    let bench_args = vec!["1000".to_string()];
    let sender = cmd_sender("hen");

    // ---- (a) dispatch with an entity-damage event ----
    for _ in 0..WARMUP {
        host.dispatch(damage_event(), |_| {});
    }
    let mut a = Vec::with_capacity(EVENT_SAMPLES);
    for _ in 0..EVENT_SAMPLES {
        let ev = damage_event();
        let t0 = Instant::now();
        let d = host.dispatch(ev, |_| {});
        let dt = t0.elapsed().as_nanos() as u64;
        assert!(!is_cancelled(&d));
        a.push(dt);
    }

    // ---- (b) host import cost: bench <1000> = 1000x clock.now-millis ----
    for _ in 0..WARMUP {
        assert!(
            host.dispatch_command_to("bench", &sender, "bench", &bench_args),
            "bench fixture must handle `bench <n>` (fuel exhausted?)"
        );
    }
    let mut b = Vec::with_capacity(CMD_SAMPLES);
    for _ in 0..CMD_SAMPLES {
        let t0 = Instant::now();
        let handled = host.dispatch_command_to("bench", &sender, "bench", &bench_args);
        let dt = t0.elapsed().as_nanos() as u64;
        assert!(
            handled,
            "bench plugin stopped handling (trap disabled it mid-run)"
        );
        b.push(dt);
    }
    assert!(host.is_enabled("bench"), "bench fixture was disabled mid-run");

    // ---- (c) dispatch with an async-chat event carrying 256 bytes ----
    for _ in 0..WARMUP {
        host.dispatch(chat256(), |_| {});
    }
    let mut c = Vec::with_capacity(EVENT_SAMPLES);
    for _ in 0..EVENT_SAMPLES {
        let ev = chat256();
        let t0 = Instant::now();
        let d = host.dispatch(ev, |_| {});
        let dt = t0.elapsed().as_nanos() as u64;
        assert!(!is_cancelled(&d));
        c.push(dt);
    }

    let (a_med, a_p90) = median_p90(a);
    let (b_med, b_p90) = median_p90(b);
    let (c_med, c_p90) = median_p90(c);
    // One dispatch carries `IMPORTS_PER_DISPATCH` imports: divide the
    // per-dispatch cost down to a per-import cost.
    let b_med = b_med / IMPORTS_PER_DISPATCH;
    let b_p90 = b_p90 / IMPORTS_PER_DISPATCH;

    println!();
    println!("boundary costs (median / p90), {EVENT_SAMPLES} samples after {WARMUP} warm-up:");
    println!(
        "  (a) dispatch entity-damage:           median {:.1} ns/call ({:.3} µs), p90 {:.1} ns/call ({:.3} µs)",
        a_med, a_med / 1000.0, a_p90, a_p90 / 1000.0
    );
    println!(
        "  (b) host import (clock.now-millis):   median {:.1} ns/import, p90 {:.1} ns/import  ({CMD_SAMPLES} dispatches x {} imports)",
        b_med,
        b_p90,
        IMPORTS_PER_DISPATCH as u64
    );
    println!(
        "  (c) dispatch async-chat (256 B):      median {:.1} ns/call ({:.3} µs), p90 {:.1} ns/call ({:.3} µs)",
        c_med, c_med / 1000.0, c_p90, c_p90 / 1000.0
    );

    let over = a_med > 20_000.0 || c_med > 20_000.0;
    println!(
        "A1 decision rule (a or c > 20 µs): {} -> A3 {}",
        if over { "TRIGGERED" } else { "not triggered" },
        if over {
            "MUST make the entity-damage and player-move handler records <= 8 fields"
        } else {
            "needs no record-size change"
        }
    );
}

#[test]
#[ignore = "timing benchmark; run with --ignored --nocapture"]
fn tick_batch_vs_legacy() {
    use beichen_plugin_host::bindings::beichenmc::plugin::{events, types};
    use beichen_plugin_host::{MoveBatchItem, TickBatchVec3};

    const PLAYERS: usize = 80;
    const TICK_WARMUP: usize = 500;
    const TICK_SAMPLES: usize = 5_000;

    let uuids: Vec<String> = (0..PLAYERS)
        .map(|i| format!("00000000-0000-4000-8000-{i:012x}"))
        .collect();

    // ---- (1) Legacy: 80x PlayerMove + 80x ClientTickEnd = 160 WASM crossings/tick ----
    let (mut legacy_host, _) = host_with(FakeState::default());
    legacy_host
        .load_file(plugin_wasm("bench_move_legacy"))
        .expect("load bench_move_legacy.wasm");
    assert!(legacy_host.is_enabled("bench_move_legacy"));
    assert!(!legacy_host.any_supports_tick_batch());

    let run_legacy_tick = |host: &mut beichen_plugin_host::PluginHost<FakeCtx>| {
        for (i, pid) in uuids.iter().enumerate() {
            let ev = Event::PlayerMove(events::PlayerMoveEvent {
                player: pid.clone(),
                to: types::Vec3 {
                    x: (i as f64) * 3.0,
                    y: 64.0,
                    z: (i as f64) * 2.0,
                },
                cancelled: false,
            });
            let d = host.dispatch(ev, |_| {});
            assert!(!is_cancelled(&d));
            let te = Event::ClientTickEnd(events::ClientTickEndEvent {
                player: pid.clone(),
            });
            host.dispatch(te, |_| {});
        }
    };

    for _ in 0..TICK_WARMUP {
        run_legacy_tick(&mut legacy_host);
    }
    let mut legacy_ns = Vec::with_capacity(TICK_SAMPLES);
    for _ in 0..TICK_SAMPLES {
        let t0 = Instant::now();
        run_legacy_tick(&mut legacy_host);
        legacy_ns.push(t0.elapsed().as_nanos() as u64);
    }

    // ---- (2) Batched: 1x on-tick-batch(80 moves, 80 tick_ends) = 1 WASM crossing/tick ----
    let (mut batch_host, _) = host_with(FakeState::default());
    batch_host
        .load_file(plugin_wasm("bench_tick_batch"))
        .expect("load bench_tick_batch.wasm");
    assert!(batch_host.is_enabled("bench_tick_batch"));
    assert!(batch_host.any_supports_tick_batch());

    let moves: Vec<MoveBatchItem> = uuids
        .iter()
        .enumerate()
        .map(|(i, pid)| MoveBatchItem {
            player: pid.clone(),
            from: TickBatchVec3 {
                x: (i as f64) * 3.0 - 0.2,
                y: 64.0,
                z: (i as f64) * 2.0,
            },
            to: TickBatchVec3 {
                x: (i as f64) * 3.0,
                y: 64.0,
                z: (i as f64) * 2.0,
            },
        })
        .collect();

    for _ in 0..TICK_WARMUP {
        let v = batch_host.dispatch_tick_batch(&moves, &uuids);
        assert!(v.is_empty());
    }
    let mut batch_ns = Vec::with_capacity(TICK_SAMPLES);
    for _ in 0..TICK_SAMPLES {
        let t0 = Instant::now();
        let v = batch_host.dispatch_tick_batch(&moves, &uuids);
        let dt = t0.elapsed().as_nanos() as u64;
        assert!(v.is_empty());
        batch_ns.push(dt);
    }

    let (leg_med, leg_p90) = median_p90(legacy_ns);
    let (bat_med, bat_p90) = median_p90(batch_ns);
    let speedup = leg_med / bat_med;

    println!();
    println!(
        "tick-batch vs legacy ({PLAYERS} players x [PlayerMove + ClientTickEnd], {TICK_SAMPLES} ticks after {TICK_WARMUP} warm-up):"
    );
    println!(
        "  legacy per-event (160 crossings/tick): median {:8.1} µs/tick, p90 {:8.1} µs/tick ({:.1} ns/event)",
        leg_med / 1000.0,
        leg_p90 / 1000.0,
        leg_med / (PLAYERS as f64 * 2.0)
    );
    println!(
        "  on-tick-batch    (  1 crossing/tick):  median {:8.1} µs/tick, p90 {:8.1} µs/tick ({:.1} ns/event)",
        bat_med / 1000.0,
        bat_p90 / 1000.0,
        bat_med / (PLAYERS as f64 * 2.0)
    );
    println!(
        "  speedup: {:.2}x faster ({:.1}% reduction in WASM boundary cost)",
        speedup,
        (1.0 - bat_med / leg_med) * 100.0
    );
}
