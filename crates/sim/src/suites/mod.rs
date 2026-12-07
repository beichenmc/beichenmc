//! Targeted bug-hunting simulation suites for `beichen-sim`:
//! - `reboot`: Save -> clean shutdown -> reboot & live `/plugin reload` survival + entity-duplication check
//! - `border`: Protection boundary grief-bypass probes (TNT, pistons, fluid, fire, grave overwrite, BlockLog rollback)
//! - `fuzz`: Adversarial command / path-traversal / corrupted-config fuzzer + 27/27 plugin coverage
//! - `scale`: 50-bot load test + per-plugin CPU hotspot profiler gate

pub mod border;
pub mod fuzz;
pub mod reboot;
pub mod scale;

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Result, bail};
use beichen_plugin_bridge::api::clock as virtual_clock;
use beichen_testkit::{FakeClient, TestServer};
use serde::Serialize;

use crate::engine::TickTiming;
use crate::oracles::{PluginHealthRow, Violation};

pub const SIM_START_EPOCH_MS: i64 = 1_767_225_600_000;
pub const TICK_MS: i64 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuiteKind {
    Chaos,
    Reboot,
    Border,
    Fuzz,
    Scale,
    AllSuites,
}

impl SuiteKind {
    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "chaos" => Ok(Self::Chaos),
            "reboot" => Ok(Self::Reboot),
            "border" => Ok(Self::Border),
            "fuzz" => Ok(Self::Fuzz),
            "scale" => Ok(Self::Scale),
            "all" | "all-suites" => Ok(Self::AllSuites),
            other => bail!(
                "unknown suite '{other}' (expected: chaos, reboot, border, fuzz, scale, all-suites)"
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SuiteConfig {
    pub seed: u64,
    pub profile: String,
    pub wasm_dir: Option<PathBuf>,
    pub manifests_root: Option<PathBuf>,
    pub scale_bots: usize,
    pub scale_ticks: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct PluginCpuRow {
    pub name: String,
    pub calls: u64,
    pub guest_cpu_ms: f64,
    pub guest_wall_ms: f64,
    pub host_ms: f64,
    pub total_ms: f64,
    pub us_per_tick: f64,
    pub top_entry: String,
    pub top_import: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SuiteReport {
    pub suite: String,
    pub passed: bool,
    pub plugins_loaded: Vec<String>,
    pub plugins_missing: Vec<String>,
    pub plugin_health: Vec<PluginHealthRow>,
    pub timing: TickTiming,
    pub checks_passed: Vec<String>,
    pub violations: Vec<Violation>,
    pub notes: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cpu_profile: Vec<PluginCpuRow>,
}

pub struct VirtualClockGuard;

impl VirtualClockGuard {
    pub fn start(epoch_ms: i64) -> Self {
        virtual_clock::set_virtual_millis(Some(epoch_ms));
        Self
    }
}

impl Drop for VirtualClockGuard {
    fn drop(&mut self) {
        virtual_clock::set_virtual_millis(None);
    }
}

pub struct SuiteClock {
    pub tick: u32,
    pub samples_ms: Vec<f64>,
}

impl SuiteClock {
    pub fn new(capacity: usize) -> Self {
        Self {
            tick: 0,
            samples_ms: Vec::with_capacity(capacity),
        }
    }

    pub fn step(&mut self, srv: &mut TestServer, n: u32) {
        for _ in 0..n {
            let t0 = Instant::now();
            virtual_clock::advance_virtual_millis(TICK_MS);
            srv.tick();
            self.samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            self.tick += 1;
        }
    }

    pub fn finish(&self, total_wall_ms: f64) -> TickTiming {
        let mut sorted = self.samples_ms.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let pct = |p: f64| -> f64 {
            if sorted.is_empty() {
                return 0.0;
            }
            let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
            sorted[idx.min(sorted.len() - 1)]
        };
        let total_tick_ms: f64 = sorted.iter().sum();
        let tps = if total_tick_ms > 0.0 {
            (sorted.len() as f64) / (total_tick_ms / 1000.0)
        } else {
            0.0
        };
        TickTiming {
            ticks_executed: sorted.len(),
            total_wall_ms,
            ticks_per_sec: tps,
            p50_ms: pct(0.50),
            p95_ms: pct(0.95),
            p99_ms: pct(0.99),
            max_ms: sorted.last().copied().unwrap_or(0.0),
        }
    }
}

/// Issue a player command and capture the chat lines received by that client over `wait_ticks`.
pub fn run_player_cmd_capture(
    srv: &mut TestServer,
    sc: &mut SuiteClock,
    client: &mut FakeClient,
    cmd: &str,
    wait_ticks: u32,
) -> String {
    client.pump(srv);
    let before = client.chat.len();
    client.command(srv, cmd);
    sc.step(srv, wait_ticks);
    client.pump(srv);
    crate::oracles::chat_since(client, before)
}
