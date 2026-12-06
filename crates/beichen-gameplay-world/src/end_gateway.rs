//! `EndGatewayBlock` + `TheEndGatewayBlockEntity` host half
//! (`EndGatewayBlock`,
//! `TheEndGatewayBlockEntity`).
//!
//! The block entity state and the pure scans live in
//! `beichen_world::end_gateway`; this module owns the parts that need the live
//! level: the per-tick `portalTick` pass (age, cooldown countdown, the 2400-tick
//! pulse + block event 1), the `entityInside` cooldown gate, and the exit
//! resolution `getPortalPosition` performs — the first traveller
//! through an End gateway creates its exit portal
//! (`findOrCreateValidTeleportPos`) and the second gateway 10
//! blocks above it.

use beichen_world::LevelAccess as _;
use crate::host::WorldOps as _;
use beichen_world::end_gateway as gw;
use mc_worldgen::feature::PosExt as _;
use mc_data::math::{BlockPos, Vec3};

use beichen_state::level::LevelId;

fn is_end_gateway(name: &str) -> bool {
    name == "minecraft:end_gateway"
}

/// `EndGatewayBlock.getTicker` → `TheEndGatewayBlockEntity.portalTick`
///  for every registered gateway. `setChanged` sends nothing to
/// the client, and the `triggerCooldown` block event never
/// reaches it: `ServerLevel.doBlockEvent` broadcasts only when
/// `state.triggerEvent` answers true, and `EndGatewayBlock` does not override
/// `triggerEvent`, so `BlockBehaviour.triggerEvent` answers false.
pub fn tick(server: &mut beichen_state::ServerState) {
    for i in 0..server.worlds().levels.len() {
        // `ServerLevel.tick`'s `emptyTime < 300` gate, as the other BE hosts.
        if !server.worlds().levels[i].entities_tick() {
            continue;
        }
        if server.worlds().levels[i].world.end_gateways.is_empty() {
            continue;
        }
        let mut gateways = std::mem::take(&mut server.worlds_mut().levels[i].world.end_gateways);
        for (pos, gateway) in gateways.iter_mut() {
            if server.worlds().levels[i].world.should_tick_block_entity_at(*pos) {
                gw::portal_tick(gateway);
            }
        }
        server.worlds_mut().levels[i].world.end_gateways = gateways;
    }
}

/// `EndGatewayBlock.entityInside`: the gateway the player's box
/// overlaps decides whether the portal process may start. `None` when no
/// gateway overlaps or the gateway is cooling down.
///
/// The cooldown is consumed on *entry* (vanilla calls `triggerCooldown` right
/// after `setAsInsidePortal`), so a player who walks off before the transition
/// time still starts the 40-tick timer.
pub fn gateway_at(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<()> {
    if !is_end_gateway(server.level(level).world.block_state(pos).block().name()) {
        return None;
    }
    let gateway = server.level_mut(level).world.end_gateway_mut(pos)?;
    if !gw::try_enter_portal(gateway) {
        return None;
    }
    Some(())
}

/// `TheEndGatewayBlockEntity.getPortalPosition`: the target
/// position for a traveller entering the gateway at `entry`, creating the exit
/// when the End gateway has none yet. `None` means "not ready this tick"
/// (chunk request queued; vanilla would have blocked on the load).
pub fn portal_position(server: &mut beichen_state::ServerState, level: LevelId, entry: BlockPos) -> Option<Vec3> {
    // `if (this.exitPortal == null && currentLevel.dimension() == Level.END)`
    // .
    let in_end = {
        let d = &server.level(level).dimension;
        d.namespace == "minecraft" && d.path == "the_end"
    };
    let exit = server.level(level).world.end_gateway(entry).and_then(|g| g.exit_portal);
    let exit = match (exit, in_end) {
        (Some(exit), _) => exit,
        (None, false) => return None,
        (None, true) => create_exit(server, level, entry)?,
    };
    let exact = server
        .level(level)
        .world
        .end_gateway(entry)
        .map(|g| g.exact_teleport)
        .unwrap_or(false);
    if exact {
        return Some(at_bottom_center(exit));
    }
    // `findExitPosition(currentLevel, this.exitPortal)`: tallest
    // non-bedrock block within 5 of `exit + (0,2,0)`, then one above.
    let (min_y, max_y) = {
        let spec = server.level(level).spec;
        (spec.min_y, spec.max_y)
    };
    let target = {
        let mut ctx = server.level_ctx(level);
        gw::find_exit_position(&mut ctx, exit, min_y, max_y)
    };
    Some(at_bottom_center(target))
}

/// `Vec3.atBottomCenterOf(pos)`.
fn at_bottom_center(pos: BlockPos) -> Vec3 {
    Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5)
}

/// `TheEndGatewayBlockEntity.findOrCreateValidTeleportPos`: the
/// 1024-block ring walk, the `findValidSpawnInChunk` scan, the `end_island`
/// fallback at y 75, then `findTallestBlock(…, 16, true)`.
fn create_exit(server: &mut beichen_state::ServerState, level: LevelId, entry: BlockPos) -> Option<BlockPos> {
    let tentative = {
        let mut ctx = server.level_ctx(level);
        gw::find_exit_portal_xz_pos_tentative(&mut ctx, entry)?
    };
    let chunk = mc_data::math::ChunkPos::new(
        (tentative.x / 16.0).floor() as i32,
        (tentative.z / 16.0).floor() as i32,
    );
    // `getChunk(level, pos)` is synchronous in vanilla; the residency gate
    // requests and retries (the async-IO convention).
    if server.level(level).world.chunk(chunk).is_none() {
        server.level_mut(level).world.request_load(chunk);
        return None;
    }
    let spec = server.level(level).spec;
    let spawn = {
        let mut ctx = server.level_ctx(level);
        gw::find_valid_spawn_in_chunk(&mut ctx, chunk)
    };
    let base = match spawn {
        Some(pos) => pos,
        None => {
            // `BlockPos.containing(x + 0.5, 75.0, z + 0.5)` + the
            // `end_island` configured feature at that origin
            // .
            let island = BlockPos::new(
                (tentative.x + 0.5).floor() as i32,
                75,
                (tentative.z + 0.5).floor() as i32,
            );
            crate::end_structures::place_end_island_live(
                server.level_mut(level),
                island,
            );
            island
        }
    };
    let exit = {
        let mut ctx = server.level_ctx(level);
        gw::find_tallest_block(&mut ctx, base, 16, true, spec.min_y, spec.max_y)
    };
    let gateway_pos = exit.above(10);
    // `spawnGatewayPortal(currentLevel, exitPortalPos,
    // EndGatewayConfiguration.knownExit(portalEntryPos, false))`
    //  — the second gateway, 10 blocks above.
    crate::end_structures::place_gateway_delayed(server.level_mut(level), gateway_pos);
    // `this.setExitPosition(exitPortalPos, this.exactTeleport)`.
    if let Some(gateway) = server.level_mut(level).world.end_gateway_mut(entry) {
        let exact = gateway.exact_teleport;
        gateway.set_exit_position(gateway_pos, exact);
    }
    // `EndGatewayFeature` seeds the *new* gateway's exit back at the entry
    // (`knownExit(portalEntryPos, false)`) so a round trip returns here.
    if let Some(created) = server.level_mut(level).world.end_gateway_mut(gateway_pos) {
        created.set_exit_position(entry, false);
    }
    Some(gateway_pos)
}

/// `EnderDragonFight.spawnNewGateway` bookkeeping helper: whether a gateway
/// block already occupies `pos` (the port's stand-in for
/// `level.getBlockEntity(pos) instanceof TheEndGatewayBlockEntity`).
pub fn is_gateway_at(ctx: &crate::level_ctx::LevelCtx<'_>, pos: BlockPos) -> bool {
    is_end_gateway(ctx.world().block_state(pos).block().name())
}
