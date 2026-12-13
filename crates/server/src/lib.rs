//! `beichen-server` — the top-level crate: the 20 TPS tick thread owning
//! all game state (`Server`, gameplay, play routing, commands, mode glue),
//! over the `beichen-net`/`beichen-world`/`beichen-menu`/
//! `beichen-player`/`beichen-state` crates.

pub use beichen_net::config;
pub use beichen_net as net;
pub use beichen_menu as menu;
pub use beichen_player as player;
pub use beichen_player::entity as entity;

pub use beichen_state::console_fmt;
pub use beichen_state::entity_sync;
pub use beichen_state::features;
pub use beichen_state::fswriter;
pub use beichen_state::gui;
pub use beichen_state::hooks;
pub use beichen_state::permissions;
pub use beichen_state::schematic_baker;
pub use beichen_state::tick_stats;
pub use beichen_state::tier2;
pub use beichen_state::usercache;
pub use beichen_commands as command;

pub mod world;

pub mod anticheat_bridge;
pub mod bedrock_play;
pub mod boot;
pub mod boot_plugins;
pub mod bot;
pub mod gameplay;
pub mod chat;
mod combat_host;
mod command_host;
mod world_host;
pub mod console;
pub mod dimension;
pub mod domains;
pub mod effects;
pub mod hot_restart;
mod host_ops;
mod mob_host;
pub mod pd_slots;
pub mod player_view;
pub mod replay;
pub mod level;
pub mod level_ctx;
pub mod probe_move;
pub mod play;
pub mod movement_profile;
pub use crate::boot_plugins::plugins_facade as plugins;
pub mod profile;
pub mod profiler;
pub mod server;
pub mod scoreboard;
pub mod tick;
pub mod tickrate;
pub mod region_jobs;

pub use level::{CrossLevelOp, Level, LevelCtx};

pub use config::{Config, Forwarding, OpsFile};
pub use domains::{
    DbSlot, EffectBatch, EffectQueue, PlayerSet, RuntimeServices, ServerCore, StateSlot, WorldSet,
};
pub use player_view::{PlayerView, TickContext};
pub use server::Server;

/// Return the active global allocator's cached free pages to the OS.
pub fn trim_allocator() {
    #[cfg(all(target_os = "linux", feature = "mimalloc"))]
    {
        let _ = mimalloc::MiMalloc;
        // SAFETY: `mi_collect` is exported by `libmimalloc-sys` (`extended` feature).
        unsafe {
            libmimalloc_sys::mi_collect(true);
        }
    }
    #[cfg(all(target_os = "linux", target_env = "gnu", not(feature = "mimalloc")))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: `malloc_trim(0)` only returns unused glibc arena pages.
        unsafe {
            let _ = malloc_trim(0);
        }
    }
}

/// Incremental allocator collection for busy gameplay ticks: under `mimalloc`
/// performs a non-forced `mi_collect(false)` (avoiding synchronous full-heap
/// `madvise` TLB-shootdown stalls), while under glibc defers `malloc_trim(0)`
/// until a quiet post-eviction tick or explicit GC.
pub fn trim_allocator_soft() {
    #[cfg(all(target_os = "linux", feature = "mimalloc"))]
    {
        let _ = mimalloc::MiMalloc;
        // SAFETY: `mi_collect(false)` performs a non-forced pass on the calling thread's heap.
        unsafe {
            libmimalloc_sys::mi_collect(false);
        }
    }
}
