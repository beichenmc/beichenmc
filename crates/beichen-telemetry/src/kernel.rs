//! Linux process & OS kernel sampler: `/proc/self/status`, `/proc/self/schedstat`, and
//! `getrusage(RUSAGE_SELF)` with noisy-neighbor CPU-steal verdict classification.
//!
//! `unsafe` is strictly isolated to [`sample_rusage`] on Unix.

use serde::Serialize;
use std::sync::Mutex;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ProcStatusSample {
    pub vm_rss_bytes: u64,
    pub rss_anon_bytes: u64,
    pub rss_file_bytes: u64,
    pub vm_swap_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SchedStatSample {
    pub run_cpu_ns: u64,
    pub runqueue_wait_ns: u64,
    pub timeslices: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RusageSample {
    pub user_cpu_us: u64,
    pub sys_cpu_us: u64,
    pub voluntary_ctxt_switches: u64,
    pub involuntary_ctxt_switches: u64,
    pub minor_faults: u64,
    pub major_faults: u64,
    pub max_rss_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoisyNeighborVerdict {
    #[default]
    Healthy,
    /// High CPU consumption by the engine/plugins with low kernel run-queue wait.
    EngineOrPluginBound,
    /// High run-queue wait or involuntary context switches indicating host VPS CPU contention.
    HostCpuStealContention,
    /// Non-zero swap or major page faults causing disk-backed stalls.
    MemorySwapPressure,
}

impl NoisyNeighborVerdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::EngineOrPluginBound => "engine_or_plugin_bound",
            Self::HostCpuStealContention => "host_cpu_steal_contention",
            Self::MemorySwapPressure => "memory_swap_pressure",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct KernelSample {
    pub status: ProcStatusSample,
    pub schedstat: SchedStatSample,
    pub rusage: RusageSample,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct KernelSnapshot {
    pub current: KernelSample,
    pub wall_elapsed_ns: u64,
    pub delta_user_cpu_us: u64,
    pub delta_sys_cpu_us: u64,
    pub delta_run_cpu_ns: u64,
    pub delta_runqueue_wait_ns: u64,
    pub delta_voluntary_ctxt_switches: u64,
    pub delta_involuntary_ctxt_switches: u64,
    pub delta_minor_faults: u64,
    pub delta_major_faults: u64,
    pub runqueue_wait_ratio: f64,
    pub verdict: NoisyNeighborVerdict,
    pub verdict_reason: String,
}

/// Parse `/proc/self/status` memory counters (`VmRSS`, `RssAnon`, `RssFile`, `VmSwap`).
pub fn parse_proc_status(text: &str) -> ProcStatusSample {
    let mut out = ProcStatusSample::default();
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else { continue };
        let kb = rest
            .split_whitespace()
            .next()
            .and_then(|num| num.parse::<u64>().ok())
            .unwrap_or(0);
        let bytes = kb.saturating_mul(1024);
        match key.trim() {
            "VmRSS" => out.vm_rss_bytes = bytes,
            "RssAnon" => out.rss_anon_bytes = bytes,
            "RssFile" => out.rss_file_bytes = bytes,
            "VmSwap" => out.vm_swap_bytes = bytes,
            _ => {}
        }
    }
    out
}

/// Parse `/proc/self/schedstat` (`<run_cpu_ns> <runqueue_wait_ns> <timeslices>`).
pub fn parse_schedstat(text: &str) -> SchedStatSample {
    let mut parts = text.split_whitespace();
    let run_cpu_ns = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let runqueue_wait_ns = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let timeslices = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    SchedStatSample {
        run_cpu_ns,
        runqueue_wait_ns,
        timeslices,
    }
}

pub fn sample_proc_status() -> ProcStatusSample {
    std::fs::read_to_string("/proc/self/status")
        .map(|s| parse_proc_status(&s))
        .unwrap_or_default()
}

pub fn sample_schedstat() -> SchedStatSample {
    std::fs::read_to_string("/proc/self/schedstat")
        .map(|s| parse_schedstat(&s))
        .unwrap_or_default()
}

#[cfg(unix)]
#[allow(unsafe_code)]
pub fn sample_rusage() -> RusageSample {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut ru) };
    if rc != 0 {
        return RusageSample::default();
    }
    let tv_to_us = |tv: libc::timeval| -> u64 {
        (tv.tv_sec.max(0) as u64)
            .saturating_mul(1_000_000)
            .saturating_add(tv.tv_usec.max(0) as u64)
    };
    #[cfg(target_os = "linux")]
    let max_rss_bytes = (ru.ru_maxrss.max(0) as u64).saturating_mul(1024);
    #[cfg(not(target_os = "linux"))]
    let max_rss_bytes = ru.ru_maxrss.max(0) as u64;

    RusageSample {
        user_cpu_us: tv_to_us(ru.ru_utime),
        sys_cpu_us: tv_to_us(ru.ru_stime),
        voluntary_ctxt_switches: ru.ru_nvcsw.max(0) as u64,
        involuntary_ctxt_switches: ru.ru_nivcsw.max(0) as u64,
        minor_faults: ru.ru_minflt.max(0) as u64,
        major_faults: ru.ru_majflt.max(0) as u64,
        max_rss_bytes,
    }
}

#[cfg(not(unix))]
pub fn sample_rusage() -> RusageSample {
    RusageSample::default()
}

pub fn sample_kernel_now() -> KernelSample {
    KernelSample {
        status: sample_proc_status(),
        schedstat: sample_schedstat(),
        rusage: sample_rusage(),
    }
}

/// Pure classifier separating engine/plugin CPU spikes from host VPS noisy-neighbor contention.
pub fn classify_noisy_neighbor(
    status: &ProcStatusSample,
    delta_major_faults: u64,
    delta_run_cpu_ns: u64,
    delta_runqueue_wait_ns: u64,
    delta_involuntary_ctxt: u64,
    wall_elapsed_ns: u64,
) -> (NoisyNeighborVerdict, String) {
    if status.vm_swap_bytes > 0 || delta_major_faults > 0 {
        return (
            NoisyNeighborVerdict::MemorySwapPressure,
            format!(
                "swap={}B, major_faults_delta={}",
                status.vm_swap_bytes, delta_major_faults
            ),
        );
    }
    let wait_ratio = if wall_elapsed_ns > 0 {
        delta_runqueue_wait_ns as f64 / wall_elapsed_ns as f64
    } else {
        0.0
    };
    let wait_vs_run = if delta_run_cpu_ns > 0 {
        delta_runqueue_wait_ns as f64 / delta_run_cpu_ns as f64
    } else {
        0.0
    };
    // Significant kernel run-queue wait or heavy preemptive involuntary switches -> VPS CPU steal.
    if delta_runqueue_wait_ns > 5_000_000 && (wait_ratio > 0.15 || wait_vs_run > 0.50)
        || (delta_involuntary_ctxt > 250 && wait_vs_run > 0.25)
    {
        return (
            NoisyNeighborVerdict::HostCpuStealContention,
            format!(
                "runq_wait={:.2}ms (wait/wall={:.1}%, wait/cpu={:.1}%), nivcsw={delta_involuntary_ctxt}",
                delta_runqueue_wait_ns as f64 / 1_000_000.0,
                wait_ratio * 100.0,
                wait_vs_run * 100.0,
            ),
        );
    }
    if wall_elapsed_ns > 0 && (delta_run_cpu_ns as f64 / wall_elapsed_ns as f64) > 0.85 {
        return (
            NoisyNeighborVerdict::EngineOrPluginBound,
            format!(
                "high process CPU utilization ({:.1}%) with low run-queue wait ({:.2}ms)",
                (delta_run_cpu_ns as f64 / wall_elapsed_ns as f64) * 100.0,
                delta_runqueue_wait_ns as f64 / 1_000_000.0,
            ),
        );
    }
    (
        NoisyNeighborVerdict::Healthy,
        format!(
            "runq_wait={:.2}ms, nivcsw={delta_involuntary_ctxt}",
            delta_runqueue_wait_ns as f64 / 1_000_000.0
        ),
    )
}

struct SamplerState {
    prev: KernelSample,
    prev_at: Instant,
    last_snapshot: KernelSnapshot,
}

/// Stateful sampler computing per-interval deltas and noisy-neighbor diagnostics.
pub struct KernelSampler {
    state: Mutex<SamplerState>,
}

impl Default for KernelSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl KernelSampler {
    pub fn new() -> Self {
        let initial = sample_kernel_now();
        Self {
            state: Mutex::new(SamplerState {
                last_snapshot: KernelSnapshot {
                    current: initial.clone(),
                    verdict: NoisyNeighborVerdict::Healthy,
                    verdict_reason: "initial baseline".into(),
                    ..Default::default()
                },
                prev: initial,
                prev_at: Instant::now(),
            }),
        }
    }

    /// Take a fresh Linux kernel sample, compute deltas since the previous sample, and classify.
    pub fn sample(&self) -> KernelSnapshot {
        let now = Instant::now();
        let cur = sample_kernel_now();
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let wall_elapsed_ns = now.duration_since(guard.prev_at).as_nanos() as u64;

        let delta_user_cpu_us = cur.rusage.user_cpu_us.saturating_sub(guard.prev.rusage.user_cpu_us);
        let delta_sys_cpu_us = cur.rusage.sys_cpu_us.saturating_sub(guard.prev.rusage.sys_cpu_us);
        let delta_run_cpu_ns = cur.schedstat.run_cpu_ns.saturating_sub(guard.prev.schedstat.run_cpu_ns);
        let delta_runqueue_wait_ns = cur
            .schedstat
            .runqueue_wait_ns
            .saturating_sub(guard.prev.schedstat.runqueue_wait_ns);
        let delta_voluntary_ctxt_switches = cur
            .rusage
            .voluntary_ctxt_switches
            .saturating_sub(guard.prev.rusage.voluntary_ctxt_switches);
        let delta_involuntary_ctxt_switches = cur
            .rusage
            .involuntary_ctxt_switches
            .saturating_sub(guard.prev.rusage.involuntary_ctxt_switches);
        let delta_minor_faults = cur.rusage.minor_faults.saturating_sub(guard.prev.rusage.minor_faults);
        let delta_major_faults = cur.rusage.major_faults.saturating_sub(guard.prev.rusage.major_faults);

        let runqueue_wait_ratio = if wall_elapsed_ns > 0 {
            delta_runqueue_wait_ns as f64 / wall_elapsed_ns as f64
        } else {
            0.0
        };
        let (verdict, verdict_reason) = classify_noisy_neighbor(
            &cur.status,
            delta_major_faults,
            delta_run_cpu_ns,
            delta_runqueue_wait_ns,
            delta_involuntary_ctxt_switches,
            wall_elapsed_ns,
        );

        let snap = KernelSnapshot {
            current: cur.clone(),
            wall_elapsed_ns,
            delta_user_cpu_us,
            delta_sys_cpu_us,
            delta_run_cpu_ns,
            delta_runqueue_wait_ns,
            delta_voluntary_ctxt_switches,
            delta_involuntary_ctxt_switches,
            delta_minor_faults,
            delta_major_faults,
            runqueue_wait_ratio,
            verdict,
            verdict_reason,
        };
        guard.prev = cur;
        guard.prev_at = now;
        guard.last_snapshot = snap.clone();
        snap
    }

    pub fn last(&self) -> KernelSnapshot {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).last_snapshot.clone()
    }
}
