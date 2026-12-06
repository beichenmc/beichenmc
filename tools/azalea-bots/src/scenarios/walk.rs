//! `walk` — the bot side of `tools/bench/run_v1.sh` `smoke:walk:50`.
//!
//! Same phases as `tools/bench/bench.js` `scenarioWalk`, but measured where the
//! comparison matters: the *client* process. `bench.js` samples the **server**
//! (`--pid`); this samples itself and reports bot-side RSS/CPU, which is the
//! number the Azalea-vs-mineflayer decision rests on.
//!
//! All bots come from ONE `join_many`: a swarm shares its `Worlds` (chunks,
//! entities, registries) between clients, so 50 bots cost one copy of the
//! world instead of 50. Joining them one by one instead cost 2.0 GB here vs
//! ~53 MB for the shared swarm — the same trap `Session::join_many` documents.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::result::Result as Res;
use crate::scenarios::Target;
use crate::session::Session;

pub fn rss_mb() -> f64 {
    let Ok(s) = std::fs::read_to_string("/proc/self/status") else {
        return 0.0;
    };
    for line in s.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: f64 = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.0);
            return kb / 1024.0;
        }
    }
    0.0
}

pub fn cpu_secs() -> f64 {
    let Ok(s) = std::fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    let f: Vec<&str> = s.split_whitespace().collect();
    if f.len() < 15 {
        return 0.0;
    }
    let utime: f64 = f[13].parse().unwrap_or(0.0);
    let stime: f64 = f[14].parse().unwrap_or(0.0);
    (utime + stime) / 100.0
}

pub async fn run(t: &Target, n: usize, seconds: u64, prefix: &str) -> eyre::Result<bool> {
    let mut res = Res::new("walk", &t.host, t.port);
    res.metric("bots", n as f64);
    res.metric("seconds", seconds as f64);
    res.metric_rounded("rss_start_mb", rss_mb(), 1);

    let names: Vec<String> = (0..n).map(|i| format!("{prefix}{i}")).collect();

    let t0 = Instant::now();
    let sessions = Session::join_many_opts(&names, &t.host, t.port, false).await?;
    let join_s = t0.elapsed().as_secs_f64();
    let got = sessions.len();
    res.metric_rounded("joined", got as f64, 0);
    res.metric_rounded("join_s", join_s, 1);
    res.metric_rounded("rss_after_join_mb", rss_mb(), 1);
    res.check("all_joined", got == n, got as f64, n as f64);

    let stop = Arc::new(AtomicBool::new(false));
    let phases = ["idle", "walk"];
    let mut metrics: Vec<(String, f64, f64, f64)> = Vec::new();

    // Phase 1 is idle (bots stand still), phase 2 walks them.
    let mut handles = Vec::with_capacity(sessions.len());
    for s in sessions {
        let stop = stop.clone();
        handles.push(tokio::task::spawn_local(async move {
            while !stop.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            s.set_walk(true);
            tokio::time::sleep(Duration::from_secs(10)).await;
            s.set_walk(false);
            tokio::time::sleep(Duration::from_secs(2)).await;
            s.shutdown().await;
        }));
    }

    for phase in phases {
        let c0 = cpu_secs();
        let w0 = Instant::now();
        let r0 = rss_mb();
        if phase == "walk" {
            stop.store(true, Ordering::Relaxed);
        }
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        let cpu = cpu_secs() - c0;
        let wall = w0.elapsed().as_secs_f64();
        metrics.push((
            phase.to_owned(),
            cpu / wall.max(f64::EPSILON) * 100.0,
            rss_mb(),
            rss_mb() - r0,
        ));
    }

    for (phase, pct, rss, delta) in &metrics {
        res.metric_rounded(&format!("{phase}_cpu_pct"), *pct, 1);
        res.metric_rounded(&format!("{phase}_rss_mb"), *rss, 1);
        res.metric_rounded(&format!("{phase}_rss_delta_mb"), *delta, 1);
    }
    res.metric_rounded("cpu_total_s", cpu_secs(), 1);
    res.metric_rounded("rss_final_mb", rss_mb(), 1);
    res.metric_rounded(
        "rss_per_bot_mb",
        if got > 0 { rss_mb() / got as f64 } else { 0.0 },
        2,
    );
    res.metric_rounded("round_trip_s", t0.elapsed().as_secs_f64(), 1);

    for h in handles {
        let _ = tokio::time::timeout(Duration::from_secs(20), h).await;
    }
    res.finish(&t.out_dir)
}
