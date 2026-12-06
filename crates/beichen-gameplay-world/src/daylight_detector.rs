//! Daylight detector host tick — `Level.tickBlockEntities` for the detectors (`DaylightDetectorBlock.getTicker`,
//! `DaylightDetectorBlock`). The per-detector update lives in `beichen_world::daylight_detector`; this is
//! the per-level driver in the `BLOCK_ENTITIES` phase, gated like the other block-entity hosts on `ServerLevel.tick`'s
//! `emptyTime < 300` (`ServerLevel`).


use crate::host::WorldOps as _;
pub fn tick(server: &mut beichen_state::ServerState) {
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        if !server.worlds().levels[i].entities_tick() || server.worlds().levels[i].world.daylight_detectors.is_empty()
        {
            continue;
        }
        // `Level.tickBlockEntities` skips dormant entries in place (`Level`); the world
        // ticker applies `should_tick_block_entity_at` without rebuilding or reordering its list.
        beichen_world::daylight_detector::tick_detectors(&mut server.level_ctx(id));
    }
}
