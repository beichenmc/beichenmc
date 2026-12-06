use beichen_telemetry::*;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[test]
fn hdr_percentile_and_atomic_accuracy() {
    let h = AtomicHdrHistogram::new();
    for i in 1..=5_000u64 {
        h.record(i * 100); // 100 ns .. 500 us
    }
    let snap = h.snapshot();
    assert_eq!(snap.count, 5_000);
    assert_eq!(snap.min, 100);
    assert_eq!(snap.max, 500_000);
    assert!((snap.p50 - 250_000.0).abs() / 250_000.0 < 0.07);
    assert!((snap.p95 - 475_000.0).abs() / 475_000.0 < 0.07);
    assert!((snap.p99 - 495_000.0).abs() / 495_000.0 < 0.07);
    assert!((snap.p999 - 499_500.0).abs() / 499_500.0 < 0.07);

    let drained = h.snapshot_and_reset();
    assert_eq!(drained.count, 5_000);
    assert_eq!(h.snapshot().count, 0);
}

#[test]
fn plugin_spike_attribution_and_tick_phases() {
    let engine = TelemetryEngine::new("uhc-eu-01", "uhc_meetup");
    let id_uhc = engine.plugins().register("uhc");
    let id_we = engine.plugins().register("worldedit");
    let id_bingo = engine.plugins().register("bingo");

    // Idempotent registration returns same PluginId.
    assert_eq!(engine.plugins().register("uhc"), id_uhc);

    for t in 0..50u64 {
        let mut phases = [120_000u64; TickPhase::COUNT];
        phases[TickPhase::Plugins.index()] = if t == 37 { 18_500_000 } else { 400_000 };
        let active: u64 = phases[..7].iter().sum();
        engine.ticks().record_tick_phases(&phases, active);

        engine.plugins().record(id_uhc, 220_000, 12_000);
        engine.plugins().record(id_bingo, 90_000, 4_500);
        if t == 37 {
            // WorldEdit causes an 18ms spike on tick 37.
            engine.plugins().record(id_we, 18_000_000, 950_000);
        } else {
            engine.plugins().record(id_we, 20_000, 1_000);
        }
    }

    let snap = engine.snapshot(false);
    assert_eq!(snap.tick.tick_count, 50);
    let offenders = engine.plugins().top_offenders(2);
    assert_eq!(offenders.len(), 2);
    assert_eq!(offenders[0].name, "worldedit");
    assert_eq!(offenders[0].max_cpu_ns, 18_000_000);
    assert_eq!(offenders[0].max_fuel, 950_000);
    assert_eq!(offenders[1].name, "uhc");
}

#[cfg(target_os = "linux")]
#[test]
fn live_loopback_tcp_info_and_connection_quality() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let client = TcpStream::connect(addr).unwrap();
    let (mut server_stream, _) = listener.accept().unwrap();

    // Send a small payload back and forth so kernel TCP state updates RTT & cwnd.
    let mut cli = client;
    cli.write_all(b"ping").unwrap();
    let mut buf = [0u8; 4];
    server_stream.read_exact(&mut buf).unwrap();
    server_stream.write_all(b"pong").unwrap();
    cli.read_exact(&mut buf).unwrap();

    let sample = sample_tcp_info(server_stream.as_raw_fd()).expect("TCP_INFO must succeed on Linux TCP socket");
    assert_eq!(sample.state, 1, "expected TCP_ESTABLISHED (1), got {}", sample.state);
    assert!(sample.snd_cwnd > 0, "expected snd_cwnd > 0");

    let tracker = ConnectionQualityTracker::new();
    let player_id = Uuid::from_u128(0xDEAD_BEEF);
    tracker.upsert_player(player_id, "PlayerOne");
    let sampled = tracker.sample_fd(player_id, "PlayerOne", server_stream.as_raw_fd()).unwrap();
    assert_eq!(sampled.state, 1);

    tracker.record_pong_rtt(player_id, sampled.rtt_us + 2_500);
    tracker.record_queue_depths(player_id, 3, 1);
    tracker.record_packet_phase_offset(Some(player_id), -4_200_000);
    tracker.record_packet_phase_offset(Some(player_id), 1_800_000);

    let net_snap = tracker.snapshot(true);
    assert_eq!(net_snap.active_connections, 1);
    assert_eq!(net_snap.early_packets, 1);
    assert_eq!(net_snap.late_packets, 1);
    assert_eq!(net_snap.players[0].pong_vs_tcp_delta_us, Some(2_500));
    assert_eq!(net_snap.players[0].inbound_queue_depth, 3);
    assert_eq!(net_snap.players[0].outbound_queue_depth, 1);
}

#[test]
fn live_linux_kernel_sampling_and_noisy_neighbor_classifier() {
    let status = sample_proc_status();
    let rusage = sample_rusage();
    #[cfg(target_os = "linux")]
    {
        assert!(status.vm_rss_bytes > 0, "expected non-zero VmRSS on Linux");
        assert!(rusage.max_rss_bytes > 0, "expected non-zero ru_maxrss on Linux");
    }
    let _ = (status, rusage);

    let sampler = KernelSampler::new();
    // Do a tiny bit of CPU work so wall elapsed > 0.
    let mut acc = 0u64;
    for i in 0..50_000u64 {
        acc = acc.wrapping_add(i.wrapping_mul(3));
    }
    std::hint::black_box(acc);
    let snap = sampler.sample();
    assert!(snap.wall_elapsed_ns > 0);

    // Verify all 4 classifier outcomes on synthetic inputs.
    let clean_status = ProcStatusSample {
        vm_rss_bytes: 256 * 1024 * 1024,
        rss_anon_bytes: 200 * 1024 * 1024,
        rss_file_bytes: 56 * 1024 * 1024,
        vm_swap_bytes: 0,
    };
    let (v, _) = classify_noisy_neighbor(&clean_status, 0, 10_000_000, 100_000, 2, 50_000_000);
    assert_eq!(v, NoisyNeighborVerdict::Healthy);

    let (v, _) = classify_noisy_neighbor(&clean_status, 0, 46_000_000, 200_000, 5, 50_000_000);
    assert_eq!(v, NoisyNeighborVerdict::EngineOrPluginBound);

    let (v, _) = classify_noisy_neighbor(&clean_status, 0, 10_000_000, 22_000_000, 300, 50_000_000);
    assert_eq!(v, NoisyNeighborVerdict::HostCpuStealContention);

    let swapped_status = ProcStatusSample {
        vm_swap_bytes: 4096,
        ..clean_status
    };
    let (v, _) = classify_noisy_neighbor(&swapped_status, 0, 10_000_000, 100_000, 2, 50_000_000);
    assert_eq!(v, NoisyNeighborVerdict::MemorySwapPressure);

    // Exercise parsers directly.
    let ps = parse_proc_status("VmRSS:\t  12345 kB\nRssAnon:\t  10000 kB\nRssFile:\t   2345 kB\nVmSwap:\t      0 kB\n");
    assert_eq!(ps.vm_rss_bytes, 12_345 * 1024);
    assert_eq!(ps.rss_anon_bytes, 10_000 * 1024);
    assert_eq!(ps.rss_file_bytes, 2_345 * 1024);
    let ss = parse_schedstat("987654321 123456 42\n");
    assert_eq!(ss.run_cpu_ns, 987_654_321);
    assert_eq!(ss.runqueue_wait_ns, 123_456);
    assert_eq!(ss.timeslices, 42);
}

fn http_get(addr: std::net::SocketAddr, path: &str) -> (String, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    (head.to_string(), body.to_string())
}

#[test]
fn prometheus_json_and_live_http_scrape_endpoint() {
    let engine = Arc::new(TelemetryEngine::new("uhc-prod-01", "uhc"));
    let p_uhc = engine.plugins().register("uhc");
    engine.ticks().record_tick_phases(&[100_000; TickPhase::COUNT], 700_000);
    engine.plugins().record(p_uhc, 85_000, 4_200);
    engine.network().record_packet_phase_offset(None, 250_000);

    let prom = engine.render_prometheus();
    assert!(prom.contains("# TYPE beichen_tps gauge"));
    assert!(prom.contains("beichen_tick_total 1"));
    assert!(prom.contains("beichen_tick_phase_duration_ns{phase=\"plugins\",quantile=\"0.99\"}"));
    assert!(prom.contains("beichen_plugin_cpu_ns_total{plugin=\"uhc\"} 85000"));
    assert!(prom.contains("beichen_plugin_fuel_total{plugin=\"uhc\"} 4200"));
    assert!(prom.contains("beichen_kernel_noisy_neighbor_verdict{verdict=\"healthy\"}"));

    let json_text = engine.snapshot_json(true);
    let parsed: serde_json::Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(parsed["server_id"], "uhc-prod-01");
    assert_eq!(parsed["tick"]["tick_count"], 1);
    assert_eq!(parsed["plugins"][0]["name"], "uhc");

    let srv = MetricsHttpServer::bind_loopback(0, engine.clone()).unwrap();
    let addr = srv.local_addr();

    let (head_m, body_m) = http_get(addr, "/metrics");
    assert!(head_m.starts_with("HTTP/1.1 200 OK"));
    assert!(head_m.contains("text/plain; version=0.0.4"));
    assert!(body_m.contains("beichen_tps"));

    let (head_j, body_j) = http_get(addr, "/telemetry.json");
    assert!(head_j.starts_with("HTTP/1.1 200 OK"));
    assert!(head_j.contains("application/json"));
    let v: serde_json::Value = serde_json::from_str(&body_j).unwrap();
    assert_eq!(v["gamemode"], "uhc");

    let (head_h, body_h) = http_get(addr, "/healthz");
    assert!(head_h.starts_with("HTTP/1.1 200 OK"));
    assert_eq!(body_h, "ok\n");

    let (head_404, _) = http_get(addr, "/does-not-exist");
    assert!(head_404.starts_with("HTTP/1.1 404 Not Found"));

    srv.shutdown();
}

#[test]
fn bench_tick_phase_and_plugin_recording_under_200ns() {
    let engine = TelemetryEngine::new("bench-01", "uhc");
    let id_uhc = engine.plugins().register("uhc");
    let phases = [110_000u64, 240_000, 180_000, 60_000, 95_000, 150_000, 45_000, 120_000];
    let active_ns: u64 = phases[..7].iter().sum();

    // Warm up caches & min/max branches so steady-state mirrors a live server tick.
    for _ in 0..1_000 {
        engine.ticks().record_tick_phases(&phases, active_ns);
        engine.plugins().record(id_uhc, 95_000, 5_000);
    }

    const ITERS: u64 = 200_000;
    let start = Instant::now();
    for i in 0..ITERS {
        let p = std::hint::black_box(phases);
        let a = std::hint::black_box(active_ns + (i & 63));
        engine.ticks().record_tick_phases(&p, a);
        engine.plugins().record(id_uhc, std::hint::black_box(95_000 + (i & 31)), 5_000);
    }
    let elapsed_ns = start.elapsed().as_nanos() as f64;
    let ns_per_tick = elapsed_ns / (ITERS as f64);

    // Also measure per-phase + plugin cost separately for clarity.
    let p_start = Instant::now();
    for i in 0..ITERS {
        engine.ticks().record_phase(TickPhase::Plugins, std::hint::black_box(95_000 + (i & 31)));
        engine.plugins().record(id_uhc, std::hint::black_box(95_000 + (i & 31)), 5_000);
    }
    let ns_single_phase_plus_plugin = p_start.elapsed().as_nanos() as f64 / (ITERS as f64);

    println!(
        "\n=== Telemetry Recording Microbenchmark ({ITERS} ticks) ===\n\
         All 8 phases + total + plugin : {ns_per_tick:.1} ns/tick\n\
         Single phase + plugin         : {ns_single_phase_plus_plugin:.1} ns/tick"
    );

    #[cfg(not(debug_assertions))]
    assert!(
        ns_per_tick < 200.0,
        "tick-phase + plugin recording overhead {ns_per_tick:.1} ns/tick exceeded 200 ns budget"
    );
}
