//! Sculk sensor host tick — `Level.tickBlockEntities` for the sensors
//! (`SculkSensorBlock.getTicker`, `SculkSensorBlock`:
//! `VibrationSystem.Ticker.tick` per ticking block entity). The block and
//! BE logic lives in `beichen_world::sculk_sensor`; this is the per-level
//! driver in the `BLOCK_ENTITIES` phase, gated like the other BE hosts on
//! `ServerLevel.tick`'s `emptyTime < 300` (`ServerLevel`).


use crate::host::WorldOps as _;
pub fn tick(server: &mut beichen_state::ServerState) {
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        server.mob_block_event(crate::host::MobBlockEvent::WardenSweepVibrations { level: id });
        // `VibrationSystem.Listener.handleGameEvent`'s sneak branch
        // (`VibrationSystem`) queues the sneaking player on the
        // level; fire `AVOID_VIBRATION` for each queued player now.
        for eid in server.level_mut(id).world.take_avoid_vibration_sources() {
            if server.players().players.contains_key(&eid) {
                crate::advancements::avoid_vibration(server, eid);
            }
        }
        // `SculkShriekerBlockEntity.tryRespond`'s host half
        // (`SculkShriekerBlockEntity`) — queued by the shriek
        // end and the `preRemoveSideEffects` removal hook
        // (`World::take_shrieker_responses`).
        for r in server.worlds_mut().levels[i].world.take_shrieker_responses() {
            server.mob_block_event(crate::host::MobBlockEvent::WardenShriekerResponse {
                level: id,
                response: r,
            });
        }
        if !server.worlds().levels[i].entities_tick()
            || (server.worlds().levels[i].world.sculk_sensors.is_empty()
                && server.worlds().levels[i].world.sculk_shriekers.is_empty()
                && server.worlds().levels[i].world.sculk_catalysts.is_empty())
        {
            continue;
        }
        // `Level.tickBlockEntities` skips dormant entries in place (`Level`); the world
        // tickers apply `should_tick_block_entity_at` without rebuilding or reordering their lists.
        beichen_world::sculk_sensor::tick_sensors(&mut server.level_ctx(id));
        beichen_world::sculk_shrieker::tick_shriekers(&mut server.level_ctx(id));
        beichen_world::sculk_catalyst::tick_catalysts(&mut server.level_ctx(id));
    }
}
