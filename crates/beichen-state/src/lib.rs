//! `beichen-state` — pure server state domains, deferred effect queues,
//! read-only simulation views, level/scoreboard/replay/anticheat/profiler state,
//! and cycle-breaking traits (`GameHooks`, `HostOps`, `AnticheatGuestSink`,
//! `ReplayUploader`).
//!
//! Deliberately carries **zero** dependency on `wasmtime`, `beichen-plugin-host`,
//! `mysql_async`, `minreq`/`rustls`, or `mc-ai`.

use std::sync::OnceLock;

pub mod advancements;
pub mod anticheat;
pub mod block_state_parse;
pub mod boss_bar;
pub mod bundle;
pub mod command_storage;
pub mod console_fmt;
pub mod custom_bossbars;
pub mod domains;
pub mod effects;
pub mod entity_sync;
pub mod entity_util;
pub mod features;
pub mod fswriter;
pub mod functions;
pub mod gui;
pub mod hooks;
pub mod item_modifier_library;
pub mod level;
pub mod maps;
pub mod misc_state;
pub mod pd_slots;
pub mod permissions;
pub mod player_view;
pub mod predicate_library;
pub mod pregen;
pub mod profile;
pub mod profiler;
pub mod region_jobs;
pub mod replay;
pub mod schematic_baker;
pub mod scoreboard;
pub mod stopwatches;
pub mod tick_phase;
pub mod tick_stats;
pub mod tickrate;
pub mod tier2;
pub mod update_check;
pub mod usercache;
pub mod waypoints;
pub mod world_names;
pub mod world_state;

pub use domains::{
    DbSlot, EffectBatch, EffectQueue, PlayerSet, RuntimeServices, ServerCore, ServerState,
    StateSlot, WorldSet, register_host_ops_caster,
};
pub use hooks::{GameHooks, GameSlot, HostOps, NoopHooks, PluginAdminOp, PluginProfileStats};
pub use level::{CrossLevelOp, CrossLevelRider, Level, LevelId};
pub use player_view::{PlayerView, TickContext};
pub use tier2::{ScratchGuard, Tier2Pool, WorkerScratch, WorkerScratchPool};

static TRIM_ALLOCATOR_FN: OnceLock<fn()> = OnceLock::new();

/// Register the binary's allocator-trim callback (called once at server boot).
pub fn register_trim_allocator(f: fn()) {
    let _ = TRIM_ALLOCATOR_FN.set(f);
}

/// Invoke the registered allocator-trim callback, if any.
pub fn trim_allocator() {
    if let Some(f) = TRIM_ALLOCATOR_FN.get() {
        f();
    }
}
