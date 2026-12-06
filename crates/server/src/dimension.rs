//! Dimension transition & portal facade (`beichen_gameplay_world::dimension`).
//!
//! Re-exports the dimension/portal types and functions from
//! `beichen-gameplay-world` and preserves the `impl Server` forwarding methods
//! so all callers in `beichen-server`, `beichen-testkit`, and `parity-probe`
//! stay source-compatible.

pub use beichen_gameplay_world::dimension::*;

use beichen_player::PortalKind;
use mc_data::math::{BlockPos, ChunkPos, Vec3};

use crate::level::LevelId;
use crate::server::Server;

impl Server {
    pub fn change_level(
        &mut self,
        eid: i32,
        to: LevelId,
        pos: Vec3,
        y_rot: f32,
        x_rot: f32,
    ) {
        beichen_gameplay_world::dimension::change_level(self, eid, to, pos, y_rot, x_rot);
    }

    pub fn change_level_with(
        &mut self,
        eid: i32,
        to: LevelId,
        pos: Vec3,
        y_rot: f32,
        x_rot: f32,
        relatives: i32,
    ) {
        beichen_gameplay_world::dimension::change_level_with(
            self, eid, to, pos, y_rot, x_rot, relatives,
        );
    }

    pub(crate) fn send_level_info(
        &mut self,
        eid: i32,
        level: LevelId,
        yaw: f32,
        pitch: f32,
    ) {
        beichen_gameplay_world::dimension::send_level_info(self, eid, level, yaw, pitch);
    }

    pub(crate) fn detach_player_from_level(&mut self, eid: i32) {
        beichen_gameplay_world::dimension::detach_player_from_level(self, eid);
    }

    pub(crate) fn attach_player_to_level(&mut self, eid: i32, to: LevelId, center: ChunkPos) {
        beichen_gameplay_world::dimension::attach_player_to_level(self, eid, to, center);
    }

    pub(crate) fn portal_tick(&mut self, eid: i32) {
        beichen_gameplay_world::dimension::portal::portal_tick(self, eid);
    }

    #[allow(dead_code)]
    pub(crate) fn entity_portal_tick(&mut self, eid: i32, cells: &[(PortalKind, BlockPos)]) {
        beichen_gameplay_world::dimension::portal::entity_portal_tick(self, eid, cells);
    }

    pub fn is_allowed_to_enter_portal(&self, to: LevelId) -> bool {
        beichen_gameplay_world::dimension::portal::is_allowed_to_enter_portal(self, to)
    }

    pub fn can_use_portal(&self, eid: i32) -> bool {
        beichen_gameplay_world::dimension::portal::can_use_portal(self, eid)
    }

    #[allow(dead_code)]
    pub(crate) fn prefetch_nether_destination(
        &mut self,
        actor: &beichen_gameplay_world::dimension::portal::PortalActor,
    ) {
        beichen_gameplay_world::dimension::portal::prefetch_nether_destination(self, actor);
    }
}
