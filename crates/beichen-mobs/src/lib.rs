//! `beichen-mobs` — mob AI, pathfinding, entity activation range, mob combat
//! and death/loot, natural/patrol/phantom/cat/trader spawning, raids, End
//! dragon fight, spawners, beehives, creaking hearts, thunder/skeleton traps,
//! shoulder pets, villager merchants, and the outer entity tick loop.
//!
//! Sole gameplay crate depending on `mc-ai`. Deliberately carries **zero**
//! dependency on `beichen-server`, `beichen-commands`, `beichen-plugin-bridge`,
//! `wasmtime`, `beichen-plugin-host`, `mysql_async`, or `minreq`.

pub mod host;

pub mod beehive;
pub mod creaking_heart;
pub mod end_fight;
pub mod entities;
pub mod merchant;
pub mod mobs;
pub mod raids;
pub mod shoulder;
pub mod spawner;
pub mod spawning;
pub mod thunder;
pub mod wandering_trader;

pub use host::{MobOps, MobUpcalls, register_upcalls};
pub use mobs::SimpleMobWorld;

/// Pathfind and start moving a live mob `id` toward `target_pos` at `speed`.
///
/// Used by `HostOps::move_mob_to` so `beichen-server` requires zero direct
/// dependency on `mc-ai`.
pub fn navigate_mob_to(
    server: &mut beichen_state::ServerState,
    id: i32,
    target_pos: mc_data::math::Vec3,
    speed: f64,
) -> bool {
    let Some(level) = server.entity_of(id).map(|e| e.level) else {
        return false;
    };
    let game_time = server.level(level).world_ticks.game_time();
    let Some((world, e)) = server.entity_and_world_mut(id) else {
        return false;
    };
    let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data else {
        return false;
    };
    let mob_ai = &mut mob.ai;
    let body = mob_ai.state.as_mut();
    let view = SimpleMobWorld::new(world, game_time);
    let path = mob_ai
        .navigation
        .create_path_xyz(&view, body, target_pos.x, target_pos.y, target_pos.z, 0);
    path.is_some() && mob_ai.navigation.move_to(&view, body, path, speed)
}
