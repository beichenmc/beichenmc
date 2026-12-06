//! Thin facade over `beichen_state::profile` preserving `&Server` / `&mut Server`
//! wrappers for tick instrumentation.

pub use beichen_state::profile::{PluginWindow, Profile};

use crate::server::Server;

#[inline]
pub fn time(s: &mut Server, ph: u8, f: impl FnOnce(&mut Server)) -> u64 {
    let t0 = std::time::Instant::now();
    let profiling = s.services.tick_profile.is_profiling();
    let c0 = if profiling { beichen_profiler::thread_cpu_ns() } else { 0 };
    f(s);
    let wall = t0.elapsed().as_nanos() as u64;
    let cpu = if s.services.tick_profile.is_profiling() {
        beichen_profiler::thread_cpu_ns().saturating_sub(c0)
    } else {
        0
    };
    s.services.tick_profile.record_sample(ph, wall, cpu);
    wall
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
