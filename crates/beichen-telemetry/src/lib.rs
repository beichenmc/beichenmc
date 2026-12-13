#![deny(unsafe_code)]
//! Unified Rust + WASM + Linux kernel performance and `TCP_INFO` connection-quality telemetry.

pub mod engine;
pub mod export;
pub mod histogram;
pub mod kernel;
pub mod net;
pub mod tick;

pub use engine::{
    HotRestartTelemetry, HotRestartTelemetrySnapshot, TelemetryEngine, TelemetrySnapshot,
};
pub use export::{MetricsHttpServer, render_prometheus};
pub use histogram::{AtomicHdrHistogram, BUCKET_COUNT, HdrHistogram, HistogramSnapshot};
pub use kernel::{
    KernelSample, KernelSampler, KernelSnapshot, NoisyNeighborVerdict, ProcStatusSample, RusageSample,
    SchedStatSample, classify_noisy_neighbor, parse_proc_status, parse_schedstat, sample_kernel_now,
    sample_proc_status, sample_rusage, sample_schedstat,
};
pub use net::{
    ConnectionQualitySnapshot, ConnectionQualityTracker, PlayerConnectionSnapshot, TcpInfoSample, sample_tcp_info,
};
pub use tick::{
    DEFAULT_TICK_BUDGET_NS, PhaseSnapshot, PluginCostSnapshot, PluginCostTracker, PluginId, TickPhase, TickTelemetry,
    TickTelemetrySnapshot,
};
