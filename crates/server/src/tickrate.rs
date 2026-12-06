//! Thin facade over `beichen_state::tickrate` preserving `&mut Server` wrappers.

pub use beichen_state::tickrate::{
    MILLIS_PER_SECOND, MIN_TICKRATE, NANOS_PER_MILLI, NANOS_PER_SECOND, TickRateManager,
    frozen_skips, send_to_joining_player,
};

use crate::server::Server;

pub fn sprint_this_tick(server: &mut Server) -> bool {
    let (core, worlds, players, _, _) = server.split_mut();
    beichen_state::tickrate::sprint_this_tick(core, worlds, players)
}

pub fn broadcast_state(server: &Server, m: &TickRateManager) {
    beichen_state::tickrate::broadcast_state(&server.players, m);
}

pub fn broadcast_step(server: &Server, m: &TickRateManager) {
    beichen_state::tickrate::broadcast_step(&server.players, m);
}

pub fn on_tick_rate_changed(server: &mut Server) {
    let (core, worlds, _, _, _) = server.split_mut();
    beichen_state::tickrate::on_tick_rate_changed(core, worlds);
}
