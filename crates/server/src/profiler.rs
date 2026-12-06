//! Thin facade over `beichen_state::profiler` preserving `&Server` / `&mut Server`
//! command & tick entry points.

pub use beichen_state::profiler::{Profiling, ViewerMsg, spawn_viewer};

use std::time::Duration;

use beichen_profiler::ThreadFilter;

use crate::server::Server;

pub fn start(
    s: &mut Server,
    interval_ms: u32,
    threads: ThreadFilter,
    only_ticks_over_ms: Option<u32>,
    timeout: Option<Duration>,
    comment: String,
) -> Result<String, String> {
    beichen_state::profiler::start_on(
        &s.0.core,
        &mut s.0.services,
        interval_ms,
        threads,
        only_ticks_over_ms,
        timeout,
        comment,
    )
}

pub fn stop(s: &mut Server) -> Result<String, String> {
    beichen_state::profiler::stop_on(&s.0.core, &s.0.worlds, &s.0.players, &mut s.0.services)
}

pub fn open(s: &mut Server) -> Result<String, String> {
    beichen_state::profiler::open_on(&s.0.core, &s.0.worlds, &s.0.players, &mut s.0.services)
}

pub fn report(s: &mut Server) -> Result<String, String> {
    beichen_state::profiler::report_on(&s.0.core, &s.0.worlds, &s.0.players, &mut s.0.services)
}

pub fn cancel(s: &mut Server) -> Result<String, String> {
    beichen_state::profiler::cancel_on(&mut s.0.services)
}

pub fn info(s: &Server) -> String {
    beichen_state::profiler::info_on(&s.0.services)
}

pub fn spikes(s: &Server) -> String {
    beichen_state::profiler::spikes_on(&s.0.services)
}

pub fn tick_nudge(s: &mut Server) -> Option<String> {
    beichen_state::profiler::tick_nudge_on(&s.0.core, &s.0.worlds, &s.0.players, &mut s.0.services)
}

pub fn drain_viewer(s: &mut Server) {
    beichen_state::profiler::drain_viewer_on(&s.0.core, &s.0.worlds, &s.0.players, &mut s.0.services);
}
