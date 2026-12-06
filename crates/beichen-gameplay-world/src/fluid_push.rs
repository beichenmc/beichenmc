//! Entity fluid pushing — `Entity.updateFluidInteraction` (`Entity`)
//! and `EntityFluidInteraction` (`EntityFluidInteraction`).
//!
//! Each tick the water and lava currents under a non-player entity's box push it
//! along the fluid flow (`FlowingFluid.getFlow`, see `beichen_world::fluid`), when
//! `isPushedByFluid()` holds:
//! - water: `applyCurrentTo(WATER, this, 0.014)` (`Entity`);
//! - lava: `0.007` in a fast-lava dimension (the nether, `EnvironmentAttributes.FAST_LAVA`),
//!   `0.0023333333333333335` otherwise (`Entity`).
//!
//! `isPushedByFluid` overrides (vanilla): `WaterAnimal`, `AgeableWaterCreature`, `Turtle`,
//! `Frog`, `Axolotl`, `AbstractNautilus` → false (`WaterAnimal`,
//! `AgeableWaterCreature`, `Turtle`, `Frog`,
//! `Axolotl`, `AbstractNautilus`); `AbstractArrow` → `!isInGround()`
//! (`AbstractArrow`); `Drowned` → `!isSwimming()` (`Drowned`), and
//! a drowned never sprints, so it is always pushed; `Player` is client-authoritative
//! and skipped here. Everything else (items, experience orbs, boats, other mobs)
//! keeps the default `true` (`Entity`).
//!
//! Documented omissions: the eye-in-fluid tracking (`eyesInside`) is not needed for
//! pushing; the loaded-chunk pre-check of `hasFluidAndLoaded` is not modelled.

use mc_physics::fluid::entity_current_push;
use mc_data::math::{Aabb, BlockPos};

use beichen_player::entity::store::EntData;


/// `Entity.isPushedByFluid` for a mob type (the overrides listed in the module docs).
pub fn mob_pushed_by_fluid(type_name: &str) -> bool {
    !matches!(
        type_name,
        "minecraft:squid"
            | "minecraft:glow_squid"
            | "minecraft:dolphin"
            | "minecraft:cod"
            | "minecraft:salmon"
            | "minecraft:tropical_fish"
            | "minecraft:pufferfish"
            | "minecraft:tadpole"
            | "minecraft:guardian"
            | "minecraft:elder_guardian"
            | "minecraft:turtle"
            | "minecraft:frog"
            | "minecraft:axolotl"
            | "minecraft:nautilus"
            | "minecraft:zombie_nautilus"
    )
}

/// `Entity.isPushedByFluid` for a store entity; `None` for a player (skipped).
fn store_pushed_by_fluid(data: &EntData) -> bool {
    match data {
        EntData::Mob(m) => mob_pushed_by_fluid(m.type_name()),
        EntData::Arrow { in_ground, .. } => !*in_ground,
        _ => true,
    }
}

/// Applies the fluid currents under `aabb` to the entity `eid` (its velocity), the water current then the lava current
/// (`Entity`, [`entity_current_push`]). The lava scale reads the level's `FAST_LAVA` attribute.
fn push(server: &mut beichen_state::ServerState, eid: i32, aabb: Aabb, pushed: bool) {
    if !pushed {
        return;
    }
    let Some(level) = server.entity_of(eid).map(|e| e.level) else { return };
    let fast_lava = server.level(level).spec.fast_lava;
    let world = &server.level(level).world;
    let get = mc_physics::FnGetter(|p: BlockPos| world.block_state(p));
    let Some(vel) = server.entity_of(eid).map(|e| e.vel) else { return };
    let pushed_vel = entity_current_push(vel, aabb, &get, fast_lava);
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel = pushed_vel;
    }
}

/// `Entity.updateFluidInteraction` for a projectile that ran its tick and is still flying: an arrow or trident is
/// pushed unless it is stuck (`tick_arrow` passes `pushed = false` for a stuck tick or a block hit), a throwable
/// always. Called after the projectile's facing, since `Projectile.updateRotation` reads the velocity before this
/// (`ThrowableProjectile`).
pub fn projectile(server: &mut beichen_state::ServerState, eid: i32, pushed: bool) {
    let Some((kind, pos)) = server.entity_of(eid).map(|e| (e.kind, e.pos)) else { return };
    let aabb = crate::vehicle::entity_aabb_of(kind, pos);
    push(server, eid, aabb, pushed);
}


/// `Entity.updateFluidInteraction` for a non-player store entity (item, experience
/// orb, arrow, …) over its entity box. Called ahead of the entity's move, as
/// `Entity.baseTick` runs before the tick's movement.
pub fn apply_store(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((kind, pos, pushed)) = server.entity_of(eid).and_then(|e| match &e.data {
        // Mobs are pushed from `living_base_tick` (`apply_mob`).
        EntData::Mob(_) => None,
        data => Some((e.kind, e.pos, store_pushed_by_fluid(data))),
    }) else {
        return;
    };
    if !pushed {
        return;
    }
    let aabb = crate::vehicle::entity_aabb_of(kind, pos);
    push(server, eid, aabb, true);
}

/// `Entity.updateFluidInteraction` for a mob over its bounding box (feet at
/// `pos.y - h / 2`, width `w`, height `h`, as the store keeps mob centers).
pub fn apply_mob(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((pos, dims, pushed)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => Some((e.pos, m.dims(), mob_pushed_by_fluid(m.type_name()))),
        _ => None,
    }) else {
        return;
    };
    let (w, h) = dims;
    let feet = pos.y - h as f64 / 2.0;
    let hw = w as f64 / 2.0;
    let aabb = Aabb {
        min_x: pos.x - hw,
        min_y: feet,
        min_z: pos.z - hw,
        max_x: pos.x + hw,
        max_y: feet + h as f64,
        max_z: pos.z + hw,
    };
    // `Entity.updateFluidInteraction` (`Entity`): a box that touches water resets the fall distance every
    // tick, whatever `isPushedByFluid` says. Without it a mob that fell into water kept the drop it made above the surface
    // and took it as fall damage on the bottom (`Entity.checkFallDamage`, `Entity`).
    let Some(level) = server.entity_of(eid).map(|e| e.level) else { return };
    if mc_physics::is_in_water(aabb, &beichen_player::entity::store::PhysicsWorld { world: &server.level(level).world }) {
        if let Some(e) = server.entity_of_mut(eid) {
            e.fall_distance = 0.0;
        }
    }
    push(server, eid, aabb, pushed);
}
