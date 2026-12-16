//! Thin facade over `beichen_state::profile` preserving `&Server` / `&mut Server`
//! wrappers for tick instrumentation.

pub use beichen_state::profile::{PluginWindow, Profile};

use crate::server::Server;

#[inline]
pub fn time(s: &mut Server, ph: u8, f: impl FnOnce(&mut Server)) -> u64 {
    time_from(s, ph, std::time::Instant::now(), f).0
}

/// [`time`] with a caller-supplied start boundary: this section's end read
/// is returned for reuse as the next section's start, so `n` back-to-back
/// sections cost `n + 1` clock reads instead of `2n` (each section's end
/// read and the next section's start read were two reads of the same
/// instant, microseconds apart). Returns the section wall (ns) and its
/// end boundary. The profiling checks keep [`time`]'s exact semantics:
/// thread CPU is snapshotted when profiling at entry and reported when
/// profiling at exit.
#[inline]
pub fn time_from(
    s: &mut Server,
    ph: u8,
    start: std::time::Instant,
    f: impl FnOnce(&mut Server),
) -> (u64, std::time::Instant) {
    let profiling = s.services.tick_profile.is_profiling();
    let c0 = if profiling { beichen_profiler::thread_cpu_ns() } else { 0 };
    f(s);
    let end = std::time::Instant::now();
    let wall = end.duration_since(start).as_nanos() as u64;
    let cpu = if profiling && s.services.tick_profile.is_profiling() {
        beichen_profiler::thread_cpu_ns().saturating_sub(c0)
    } else {
        0
    };
    s.services.tick_profile.record_sample(ph, wall, cpu);
    (wall, end)
}

#[inline]
pub fn section(s: &mut Server, label: &str) {
    beichen_state::profile::section_on(&mut s.services.tick_profile, label);
}

#[inline]
pub fn section_close(s: &mut Server) {
    beichen_state::profile::section_close_on(&mut s.services.tick_profile);
}

#[inline]
pub fn begin_tick(s: &mut Server) {
    beichen_state::profile::begin_tick_on(&s.0.core, &mut s.0.services);
}

#[inline]
pub fn finish_tick(s: &mut Server) {
    beichen_state::profile::finish_tick_on(&s.0.core, &s.0.worlds, &s.0.players, &mut s.0.services);
}

pub fn phases_report(s: &Server) -> String {
    beichen_state::profile::phases_report_on(&s.services.tick_profile, s.core.tick_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    fn test_server(tag: &str) -> (Server, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "beichen-profile-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = crate::config::Config::default();
        config.bind = "127.0.0.1".into();
        config.port = 0;
        config.world_dir = dir.clone();
        config.level_type = "minecraft:flat".into();
        config.online_mode = false;
        let (tx, rx) = crossbeam_channel::unbounded();
        let shared = beichen_net::NetShared::new(tx).with_receiver(rx);
        let stopping = Arc::new(AtomicBool::new(false));
        let server = Server::new(config, shared, stopping).expect("test server init");
        (server, dir)
    }

    /// Chained boundaries: the second section starts at the first section's
    /// end read, so the two walls sum to the whole span (nothing double-
    /// counted, nothing lost in a gap) and each covers its own sleep.
    #[test]
    fn chained_boundaries_attribute_each_section_once() {
        let (mut s, dir) = test_server("chained");
        let start = std::time::Instant::now();
        let (w1, mid) = time_from(&mut s, crate::tick::phase::EVENTS, start, |_| {
            std::thread::sleep(Duration::from_millis(2));
        });
        let (w2, end) = time_from(&mut s, crate::tick::phase::HEALTH, mid, |_| {
            std::thread::sleep(Duration::from_millis(2));
        });
        let span = end.duration_since(start).as_nanos() as u64;
        assert_eq!(w1.saturating_add(w2), span, "chained walls must sum to the span");
        assert!(w1 >= 200_000, "first section lost its sleep: {w1} ns");
        assert!(w2 >= 200_000, "second section lost its sleep: {w2} ns");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enabling_profiling_mid_section_does_not_record_bogus_cumulative_cpu() {
        let (mut s, dir) = test_server("mid-toggle");
        assert!(!s.services.tick_profile.is_profiling());
        let start = std::time::Instant::now();
        let _ = time_from(&mut s, crate::tick::phase::DEFERRED_COMMANDS, start, |srv| {
            srv.services.tick_profile.set_profiling(true);
        });
        finish_tick(&mut s);
        // Because profiling was off at entry (`c0 = 0`), the exit must not record
        // cumulative thread CPU since boot into `DEFERRED_COMMANDS`.
        assert_eq!(
            s.services.tick_profile.cpu_avg(crate::tick::phase::DEFERRED_COMMANDS),
            0.0,
            "mid-section profiling toggle must not attribute cumulative thread CPU"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Manual probe (not a CI gate): wall per clock read for the old
    /// pair-per-section pattern vs chained boundaries, on this host.
    /// Run: `cargo test -p beichen-server --lib clock_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn clock_probe_old_pair_vs_chained() {
        const N: u64 = 200_000;
        let t0 = std::time::Instant::now();
        let mut sink = 0u64;
        for _ in 0..N {
            let a = std::time::Instant::now();
            sink = sink.wrapping_add(a.elapsed().as_nanos() as u64);
        }
        let pair_ns = t0.elapsed().as_nanos() as u64 / N;
        let t1 = std::time::Instant::now();
        let mut boundary = std::time::Instant::now();
        for _ in 0..N {
            let now = std::time::Instant::now();
            sink = sink.wrapping_add(now.duration_since(boundary).as_nanos() as u64);
            boundary = now;
        }
        let chained_ns = t1.elapsed().as_nanos() as u64 / N;
        eprintln!(
            "clock probe: pair-per-section {pair_ns} ns/read-pair, chained {chained_ns} ns/read (sink {sink})"
        );
    }
}
