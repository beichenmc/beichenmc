//! Server-wide map facade over `beichen_state::maps` plus live rendering,
//! carried-map sync, explorer maps, and structure locate helpers.

pub mod carried;
pub mod explorer;
pub mod locate;
pub mod render;

pub use beichen_state::maps::{
    MapBanner, MapDecoration, MapFrame, MapItemSavedData, MapStore, ServerMaps, data, decoration,
};

use beichen_state::level::LevelId;

pub fn create(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    origin_x: f64,
    origin_z: f64,
    scale: u8,
    tracking_position: bool,
    unlimited_tracking: bool,
) -> i32 {
    let dimension = server.level(level).dimension.to_string();
    let (core, worlds, _, _) = server.state_split_mut();
    let dir = &worlds.levels[0].world.dir;
    core.maps.create_fresh(
        dir,
        origin_x,
        origin_z,
        scale,
        tracking_position,
        unlimited_tracking,
        &dimension,
    )
}

pub fn data(server: &mut beichen_state::ServerState, id: i32) -> Option<&MapItemSavedData> {
    explorer::drain_completed(server);
    let (core, worlds, _, _) = server.state_split_mut();
    let dir = &worlds.levels[0].world.dir;
    core.maps.data(dir, id)
}

pub fn data_mut(server: &mut beichen_state::ServerState, id: i32) -> Option<&mut MapItemSavedData> {
    explorer::drain_completed(server);
    let (core, worlds, _, _) = server.state_split_mut();
    let dir = &worlds.levels[0].world.dir;
    core.maps.data_mut(dir, id)
}

pub fn set_new(server: &mut beichen_state::ServerState, data: MapItemSavedData) -> i32 {
    let (core, worlds, _, _) = server.state_split_mut();
    let dir = &worlds.levels[0].world.dir;
    core.maps.set_new(dir, data)
}

pub fn save_dirty(server: &mut beichen_state::ServerState) {
    explorer::drain_completed(server);
    server.core_mut().maps.save_dirty();
}
