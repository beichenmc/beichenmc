//! Drain of block-originated entity spawn requests (`world/spawn` in
//! `beichen-world`) — the `EntitySlice` half: maps each queued request onto
//! `gameplay::entities::spawn_entity` + `EntData`. Queue types/helpers are
//! `beichen_world::spawn`, re-exported.

use mc_data::math::Vec3;

use crate::server::Server;

pub use beichen_world::spawn::{
    EntitySpawnRequest, request_falling_block, request_item_entity, request_primed_tnt,
};

/// Drain queued spawns from [`crate::effects::EffectQueue::spawns`] into
/// `gameplay::entities::spawn_entity`.
///
/// Positions mirror vanilla constructors: `FallingBlockEntity.fall` spawns
/// at `(x+0.5, y, z+0.5)`; `TntBlock.prime` spawns PrimedTnt at
/// `(x+0.5, y, z+0.5)` with zero velocity.
pub fn drain_spawn_requests(server: &mut Server) {
    if server.effects.spawns.is_empty() {
        return;
    }
    let spawns = std::mem::take(&mut server.effects.spawns);
    for effect in spawns {
        let lid = effect.level;
        match effect.kind {
            crate::effects::SpawnEntityKind::ItemDrop { pos, stack, scatter } => {
                if scatter {
                    crate::gameplay::entities::spawn_item_entity_ctx(
                        &mut server.level_ctx(lid),
                        pos,
                        stack,
                    );
                } else {
                    crate::gameplay::entities::spawn_item_at_location_ctx(
                        &mut server.level_ctx(lid),
                        pos,
                        stack,
                    );
                }
            }
            crate::effects::SpawnEntityKind::MobIntent { type_name, feet } => {
                crate::gameplay::mobs::summon_mob(server, lid, type_name, feet);
            }
            crate::effects::SpawnEntityKind::BlockRequest(req) => match req {
                EntitySpawnRequest::FallingBlock { pos, state, fall_damage_per_dist, max_damage, hurt_entities, cancel_drop } => {
                    // `FallingBlockEntity.fall` (`FallingBlockEntity`) builds the entity at its FEET (`pos.getY()`),
                    // and `EntityType.FALLING_BLOCK` is 0.98 tall (`EntityTypes`). The store keeps the centre.
                    let half = mc_physics::Kinematics::default_half_extents("minecraft:falling_block").y;
                    let center = Vec3 { x: pos.x as f64 + 0.5, y: pos.y as f64 + half, z: pos.z as f64 + 0.5 };
                    let vel = Vec3 { x: 0.0, y: 0.0, z: 0.0 };
                    crate::gameplay::entities::spawn_entity(
                        server,
                        lid,
                        crate::entity::store::EntData::FallingBlock {
                            state: state.0,
                            fall_damage_per_dist,
                            max_damage,
                            drop_item: true,
                            hurt_entities,
                            cancel_drop,
                            fall_distance: 0.0,
                            owner: None,
                        },
                        center,
                        vel,
                        0.0,
                        0.0,
                        None,
                    );
                }
                EntitySpawnRequest::PrimedTnt { pos, fuse, igniter, vel } => {
                    // `TntBlock.prime` → `new PrimedTnt(level, x+0.5, y, z+0.5, …)` (`TntBlock`) builds the TNT at its FEET.
                    let center = crate::gameplay::entities::tnt_store_center(Vec3 { x: pos.x as f64 + 0.5, y: pos.y as f64, z: pos.z as f64 + 0.5 });
                    // (store `EntData` carries fuse+owner only.)
                    crate::gameplay::entities::spawn_entity(
                        server,
                        lid,
                        crate::entity::store::EntData::Tnt { fuse, owner: igniter },
                        center,
                        vel,
                        0.0,
                        0.0,
                        igniter,
                    );
                }
                // `InfestedBlock.spawnInfestation` (`InfestedBlock`):
                // the silverfish at the broken block's bottom-center.
                EntitySpawnRequest::InfestedSilverfish { pos } => {
                    let _ = crate::gameplay::mobs::silverfish::spawn_infestation(server, lid, pos);
                }
                // Exact-position `ItemEntity` (`JukeboxBlockEntity
                // .popOutTheItem`'s record drop) — no `popResource` scatter.
                EntitySpawnRequest::ItemEntity { pos, vel, stack } => {
                    crate::gameplay::entities::spawn_item_entity_exact(server, lid, pos, vel, stack);
                }
                // `SnifferEggBlock.tick`'s hatch (`SnifferEggBlock`):
                // `EntityTypes.SNIFFER.create(level, BREEDING)` — no
                // `finalizeSpawn` — then `setBaby(true)` and `snapTo` at the
                // cell centre. `Sniffer.BABY_START_AGE` is `-48000`
                // (`Sniffer`), not the `AgeableMob` default.
                // `TurtleEggBlock.randomTick` (`TurtleEggBlock`):
                // one turtle per egg, age -24000, home = the egg cell,
                // `snapTo(x + 0.3 + i*0.2, y, z + 0.3, 0, 0)`.
                EntitySpawnRequest::TurtleHatch { pos, index } => {
                    let feet = mc_data::math::Vec3::new(
                        pos.x as f64 + 0.3 + index as f64 * 0.2,
                        pos.y as f64,
                        pos.z as f64 + 0.3,
                    );
                    if let Some(eid) = crate::gameplay::mobs::spawn_mob_with_reason(
                        server,
                        lid,
                        "minecraft:turtle",
                        feet,
                        "breeding",
                    ) {
                        if let Some(e) = server.entity_of_mut(eid) {
                            if let crate::entity::store::EntData::Mob(mob) = &mut e.data {
                                mob.age = -24000;
                                // `Turtle.setHomePos` (`Turtle`) — the
                                // port keeps the home cell only for the
                                // creaking variant, so the hatch point is
                                // recorded on the AI state instead.
                                mob.ai.state.home_pos = pos;
                            }
                        }
                    }
                }
                // `NetherPortalBlock.randomTick` (`NetherPortalBlock`): the player check
                // (`anyPlayerCloseEnoughForSpawning`), then `ZOMBIFIED_PIGLIN.spawn(level, pos,
                // STRUCTURE)` and `setPortalCooldown()` on the piglin and on its vehicle.
                EntitySpawnRequest::NetherPortalPiglin { pos } => {
                    let chunk = mc_data::math::ChunkPos::new(pos.x >> 4, pos.z >> 4);
                    if crate::gameplay::spawning::any_player_close_enough_for_spawning(server, lid, chunk) {
                        let feet = mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5);
                        if let Some(eid) = crate::gameplay::mobs::spawn_mob_with_reason(
                            server,
                            lid,
                            "minecraft:zombified_piglin",
                            feet,
                            "nether_portal",
                        ) {
                            let vehicle = server.entity_of(eid).and_then(|e| e.vehicle);
                            for id in std::iter::once(eid).chain(vehicle) {
                                if let Some(e) = server.entity_of_mut(id) {
                                    e.portal_cooldown = beichen_player::dimension_changing_delay(false);
                                }
                            }
                        }
                    }
                }
                // `FrogspawnBlock.spawnTadpoles` (`FrogspawnBlock`).
                EntitySpawnRequest::TadpoleHatch { pos, x_offset, z_offset, yaw } => {
                    let feet = mc_data::math::Vec3::new(
                        pos.x as f64 + x_offset,
                        pos.y as f64 - 0.5,
                        pos.z as f64 + z_offset,
                    );
                    if let Some(eid) = crate::gameplay::mobs::spawn_mob_with_reason(
                        server,
                        lid,
                        "minecraft:tadpole",
                        feet,
                        "breeding",
                    ) {
                        if let Some(e) = server.entity_of_mut(eid) {
                            e.y_rot = yaw as f32;
                            if let crate::entity::store::EntData::Mob(mob) = &mut e.data {
                                // `setPersistenceRequired()`.
                                mob.persistence_required = true;
                            }
                        }
                    }
                }
                EntitySpawnRequest::SnifferHatch { pos, yaw } => {
                    let feet = mc_data::math::Vec3::new(
                        pos.x as f64 + 0.5,
                        pos.y as f64,
                        pos.z as f64 + 0.5,
                    );
                    if let Some(eid) = crate::gameplay::mobs::spawn_mob_with_reason(
                        server,
                        lid,
                        "minecraft:sniffer",
                        feet,
                        "breeding",
                    ) {
                        if let Some(e) = server.entity_of_mut(eid) {
                            if let crate::entity::store::EntData::Mob(mob) = &mut e.data {
                                mob.age = -48000;
                            }
                            e.y_rot = yaw;
                        }
                    }
                }
                // `DriedGhastBlock.spawnGhastling` (`DriedGhastBlock`):
                // `EntityTypes.HAPPY_GHAST.create(level, BREEDING)`, then `setBaby(true)`
                // (the `AgeableMob` baby start age, `AgeableMob`) and
                // `snapTo` at the bottom centre with the block's yaw, all before
                // `addFreshEntity`: the mob is built, aged, then added.
                EntitySpawnRequest::GhastlingHatch { pos, yaw } => {
                    let feet = mc_data::math::Vec3::new(
                        pos.x as f64 + 0.5,
                        pos.y as f64,
                        pos.z as f64 + 0.5,
                    );
                    if let Some(mut mob) = crate::gameplay::mobs::create_mob(
                        server,
                        lid,
                        "minecraft:happy_ghast",
                        feet,
                        "breeding",
                    ) {
                        mob.age = -24000;
                        crate::gameplay::mobs::add_mob(server, lid, mob, feet, yaw, 0.0);
                    }
                }
            }
        }
    }
}
