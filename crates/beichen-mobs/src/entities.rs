//! Slim entity-tick & mob-dispatch shell in `beichen-server`.
//!
//! All non-mob entity simulation, lifecycle, item/XP/arrow/throwable/TNT/falling/
//! firework/cloud logic lives in [`beichen_gameplay_world::entity_core`] and is
//! re-exported here for 100% caller compatibility. This file holds only the
//! mob-coupled outer `tick()` loop, the 6 mob/End dispatch arms of `tick_entity`,
//! and the `add_loaded_entity` / `add_loaded_tree` wrappers binding
//! `mobs::mob_goals` — ready to move into `beichen-mobs` in Step 2.6.

pub use beichen_gameplay_world::entity_core::*;

use mc_data::math::ChunkPos;

use beichen_player::entity::EntityTracker;
use beichen_player::entity::store::EntData;
use beichen_state::level::LevelId;
use beichen_combat::CombatOps as _;
use crate::host::MobOps as _;

/// Load an entity tree from saved NBT with mob goal registration bound to
/// [`crate::mobs::mob_goals`].
#[allow(clippy::too_many_arguments)]
pub fn add_loaded_tree(
    store: &mut beichen_player::entity::store::EntityStore,
    tracker: &mut EntityTracker,
    eids: &mut (impl Iterator<Item = i32> + ?Sized),
    level: LevelId,
    loaded: beichen_player::entity::nbt::LoadedEntity,
    team: Option<String>,
    riders: Vec<beichen_player::entity::nbt::RiderLoad>,
    knobs: &beichen_paper::Knobs,
    rng_base: u64,
    team_joins: &mut Vec<(String, String)>,
    is_player_uuid: &dyn Fn(uuid::Uuid) -> bool,
) -> Option<i32> {
    beichen_gameplay_world::entity_core::add_loaded_tree_with_goals(
        store,
        tracker,
        eids,
        level,
        loaded,
        team,
        riders,
        knobs,
        rng_base,
        team_joins,
        is_player_uuid,
        crate::mobs::mob_goals,
    )
}

/// Insert one deserialized entity into `store` + `tracker` with mob goal
/// registration bound to [`crate::mobs::mob_goals`].
pub fn add_loaded_entity(
    store: &mut beichen_player::entity::store::EntityStore,
    tracker: &mut EntityTracker,
    eid: i32,
    level: LevelId,
    loaded: beichen_player::entity::nbt::LoadedEntity,
    knobs: &beichen_paper::Knobs,
    rng_base: u64,
) -> Option<i32> {
    beichen_gameplay_world::entity_core::add_loaded_entity_with_goals(
        store,
        tracker,
        eid,
        level,
        loaded,
        knobs,
        rng_base,
        crate::mobs::mob_goals,
    )
}

/// `entityTickList` — drain `spawn_requests`, tick every non-player entity
/// (spawn order = insertion order), discard the dead.
pub fn tick(server: &mut beichen_state::ServerState) {
    #[cfg(feature = "fleet-profile")]
    crate::mobs::parallel::reset_last_entity_profile();
    #[cfg(feature = "fleet-profile")]
    let (pre_t0, pre_c0) = (
        std::time::Instant::now(),
        beichen_world::fork_join::thread_cpu_ns(),
    );
    // LevelCtx moves players during piston ticks without access to the mob index.
    server.mob_ai_players_changed();
    crate::mobs::villagers::drain_job_site_notifications(server);
    server.core_mut().tnt_this_tick = 0;
    beichen_state::tick_phase::set_work(beichen_state::tick_phase::work::SPAWN_DRAIN, 0);
    server.drain_spawn_requests();
    for li in 0..server.worlds().levels.len() {
        let lid = server.worlds().levels[li].id;
        #[cfg(feature = "fleet-profile")]
        let mut pre_recorded = (0u64, 0u64);
        if server.worlds().levels[li].entities_tick() && !server.worlds().levels[li].entities.is_empty()
        {
            let tick_count = server.core().tick_count;
            let (_, worlds, players, _) = server.state_split_mut();
            // O(E) Morton/Z-order 64×64 spatial tile compaction runs identically
            // before BOTH serial and Tier 2 parallel branches when `len >= 64`
            // so both paths observe 100% identical entity order and L1/L2 locality.
            worlds.levels[li].entities.compact_spatial_tiles(tick_count);
            worlds.levels[li].entities.rebuild_player_grid(
                players
                    .players
                    .values()
                    .filter(|p| p.level == lid && p.gamemode != beichen_player::GAMEMODE_SPECTATOR)
                    .map(|p| (p.pos.x, p.pos.y, p.pos.z)),
            );
            worlds.levels[li].entities.rebuild_item_grid();
            crate::mobs::activate_entities(server, lid);

            let ent_count = server.worlds().levels[li].entities.len();
            if ent_count >= crate::mobs::parallel::PARALLEL_ENTITY_THRESHOLD
                && server.core().features.contains(beichen_state::features::Feature::Mobs)
            {
                // Build the per-level mob snapshot at the exact same tick point
                // for BOTH serial and Tier 2 parallel paths so serial vs parallel
                // parity is 100% bit-exact from slot 0 onward.
                crate::mobs::ensure_mob_snapshot(server, lid);
            }

            let use_parallel = server.tier2().is_active()
                && ent_count >= crate::mobs::parallel::PARALLEL_ENTITY_THRESHOLD
                && server.core().tickrate.runs_normally();
            #[cfg(feature = "fleet-profile")]
            if li == 0 {
                pre_recorded = (
                    pre_t0.elapsed().as_nanos() as u64,
                    beichen_world::fork_join::thread_cpu_ns().saturating_sub(pre_c0),
                );
            }
            if use_parallel {
                crate::mobs::parallel::tick_level_entities_parallel(server, li, lid);
            } else {
                let eids: Vec<i32> = server.worlds().levels[li].entities.eids();
                for eid in eids {
                    let Some(ent) = server.level(lid).entities.get(eid) else {
                        continue;
                    };
                    if ent.removed {
                        continue;
                    }
                    let ecp =
                        ChunkPos::new(ent.pos.x.floor() as i32 >> 4, ent.pos.z.floor() as i32 >> 4);
                    if !server.level(lid).world.is_ticking(ecp)
                        || !server.level(lid).world.is_entity_ticking(ecp)
                    {
                        continue;
                    }
                    beichen_state::tick_phase::set_work(beichen_state::tick_phase::work::ENTITY_TICK, eid as u64);
                    if !server.core().tickrate.runs_normally() {
                        let player_passengers = server
                            .level(lid)
                            .entities
                            .get(eid)
                            .map(|e| {
                                e.passengers
                                    .iter()
                                    .filter(|r| server.players().players.contains_key(r))
                                    .count()
                            })
                            .unwrap_or(0);
                        if server.core().tickrate.is_entity_frozen(player_passengers) {
                            continue;
                        }
                    }
                    tick_entity(server, eid, lid);
                }
            }
        }
        #[cfg(feature = "fleet-profile")]
        let (dead_t0, dead_c0) = (
            std::time::Instant::now(),
            beichen_world::fork_join::thread_cpu_ns(),
        );
        server.flush_entity_effects();
        let dead: Vec<i32> = server
            .level(lid)
            .entities
            .iter()
            .filter(|e| e.removed)
            .map(|e| e.eid)
            .collect();
        beichen_state::tick_phase::set_work(beichen_state::tick_phase::work::DEAD_SWEEP, dead.len() as u64);
        for eid in dead {
            remove_entity(server, eid);
        }
        #[cfg(feature = "fleet-profile")]
        crate::mobs::parallel::record_entity_outer_profile(
            pre_recorded.0,
            pre_recorded.1,
            dead_t0.elapsed().as_nanos() as u64,
            beichen_world::fork_join::thread_cpu_ns().saturating_sub(dead_c0),
        );
    }
    // Bell resonation ends queued from the scheduled-tick phase fire
    // here, after every level's entities ticked (vanilla applies the
    // glow from the bell block entity, which ticks after entities).
    crate::mobs::villagers::drain_pending_bell_glows(server);
    beichen_state::tick_phase::clear_work();
}

/// `Entity.tick` — dispatches mob & End/mob-projectile arms to `gameplay::mobs`,
/// and every other entity kind to [`tick_non_mob_entity`].
pub fn tick_entity(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    #[derive(Clone, Copy)]
    enum MobKind {
        Mob,
        Dragon,
        Crystal,
        Fireball,
        EvokerFangs,
        ShulkerBullet,
    }
    let mob_kind = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(_)) => Some(MobKind::Mob),
        Some(EntData::Dragon(_)) => Some(MobKind::Dragon),
        Some(EntData::Crystal(_)) => Some(MobKind::Crystal),
        Some(
            EntData::DragonFireball { .. }
            | EntData::SmallFireball { .. }
            | EntData::LargeFireball { .. }
            | EntData::WitherSkull { .. },
        ) => Some(MobKind::Fireball),
        Some(EntData::EvokerFangs { .. }) => Some(MobKind::EvokerFangs),
        Some(EntData::ShulkerBullet { .. }) => Some(MobKind::ShulkerBullet),
        _ => None,
    };
    let Some(kind) = mob_kind else {
        beichen_gameplay_world::entity_core::tick_non_mob_entity(server, eid, level);
        return;
    };
    if let Some(e) = server.entity_of_mut(eid) {
        if e.invulnerable_time > 0 {
            e.invulnerable_time -= 1;
        }
    }
    match kind {
        MobKind::Mob => {
            crate::mobs::tick_mob(server, eid, level);
            mark_chunk_crossing(server, eid);
            return;
        }
        MobKind::Dragon => {
            crate::mobs::dragon::tick_dragon(server, eid);
            mark_chunk_crossing(server, eid);
        }
        MobKind::Crystal => {
            crate::mobs::crystal::tick_crystal(server, eid);
            mark_chunk_crossing(server, eid);
        }
        MobKind::Fireball => {
            crate::mobs::fireball::tick_hurting_projectile(server, eid);
            mark_chunk_crossing(server, eid);
        }
        MobKind::EvokerFangs => {
            crate::mobs::illager::tick_fangs(server, eid);
            mark_chunk_crossing(server, eid);
        }
        MobKind::ShulkerBullet => {
            crate::mobs::shulker::tick_bullet(server, eid);
            mark_chunk_crossing(server, eid);
        }
    }
    sync_on_fire_flag(server, eid);
}
