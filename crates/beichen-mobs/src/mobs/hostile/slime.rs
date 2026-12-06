//! Slime family — `slime`, `magma_cube`
//! (`Slime`,
//! `MagmaCube`; 26.2 moved both into `monster/cubemob/` and hoisted
//! their shared body into `AbstractCubeMob`, ported in [`super::cubemob`]).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`. This file
//! holds `register_goals` (`AbstractCubeMob.registerGoals` +
//! `Slime.addBehaviourGoals` + `Slime.addTargetingGoals`); the shared
//! semantics — the custom move control
//! (`AbstractCubeMob.CubeMobMoveControl`), the landing/takeoff squash pass
//! (`AbstractCubeMob.tick`) and the split-on-death (`AbstractCubeMob.remove`)
//! — live in [`super::cubemob`] so `mobs/sulfur_cube.rs` reuses them. The
//! entry points below are the Slime/MagmaCube family calls into that shared
//! body.
//!
//! Documented omissions:
//! - The squash *animation* values (`squish`/`targetSquish`/`oSquish`) are
//!   client-side only (not synched); the server keeps the landing/takeoff
//!   bookkeeping for the squish sound and `wasOnGround` save flag.
//! - `Level.addParticle` bursts (`Slime.tick`'s landing particles,
//!   `Slime`) — the port has no server-side particle broadcast.
//! - `Slime.getMaxHeadXRot() = 0` and the passenger attachment points are
//!   client/model concerns.

use mc_ai::goals::{NearestAttackableTargetGoal, SlimeAttackGoal, TargetKind};

use beichen_player::entity::living::MobData;

/// `EntityType` protocol id for `minecraft:<name>`.
fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// `AbstractCubeMob.registerGoals` (`AbstractCubeMob`, 26.2) +
/// `Slime.addBehaviourGoals` (`Slime`) + `Slime.addTargetingGoals`
/// (`Slime`) — `MagmaCube` mirrors the same set
/// (`MagmaCube`). 26.2 moved the random-direction goal from
/// priority 3 (`Slime`, 26.1.2) to 4 (the shared body in
/// [`super::cubemob::register_base_goals`]).
pub fn register_goals(name: &str, mob: &mut MobData) {
    let _ = name;
    crate::mobs::cubemob::register_base_goals(mob);
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    goals.add_goal(2, Box::new(SlimeAttackGoal::new()));
    // `NearestAttackableTargetGoal<>(this, Player.class, 10, true, false,
    // (target, level) -> Math.abs(target.getY() - this.getY()) <= 4.0)`
    // (`Slime`).
    targets.add_goal(
        1,
        Box::new(
            NearestAttackableTargetGoal::with_interval(TargetKind::Player, 10, true, false)
                .with_mob_selector(|target, mob| (target.pos.y - mob.pos.y).abs() <= 4.0),
        ),
    );
    targets.add_goal(
        3,
        Box::new(NearestAttackableTargetGoal::new(
            TargetKind::TypeId(type_id("minecraft:iron_golem")),
            true,
        )),
    );
    crate::mobs::cubemob::sort_goals(mob);
}

/// `Slime.SlimeMoveControl.tick` (`Slime`; hoisted to
/// `AbstractCubeMob.CubeMobMoveControl.tick`, `AbstractCubeMob`).
pub fn move_control_step(server: &mut beichen_state::ServerState, eid: i32) {
    crate::mobs::cubemob::move_control_step(server, eid);
}

/// `Slime.tick`'s landing/takeoff pass (`Slime`; hoisted to
/// `AbstractCubeMob.tick`) — the sound half only (the squash values are
/// client-side).
pub fn post_tick(server: &mut beichen_state::ServerState, eid: i32) {
    crate::mobs::cubemob::post_tick(server, eid);
}

/// `Slime.remove`'s split (`Slime`; hoisted to
/// `AbstractCubeMob.remove`, `AbstractCubeMob`): a dead slime of
/// size > 1 splits into `2 + nextInt(3)` children of `size / 2`.
///
/// Called from the death-removal path in `living_base_tick` (the port's
/// `remove(KILLED)`), for the `isDeadOrDying()` half of the vanilla guard.
pub fn on_remove(server: &mut beichen_state::ServerState, eid: i32) {
    crate::mobs::cubemob::on_remove(server, eid);
}

/// `Slime.setSize(size, updateHealth = true)` (`Slime`; hoisted
/// to `AbstractCubeMob.setSize` + the subclass overrides) on a live store
/// mob: clamps, writes the synched size, applies the attributes and refills
/// health.
pub fn set_size(server: &mut beichen_state::ServerState, eid: i32, size: i32) {
    crate::mobs::cubemob::set_size(server, eid, size);
}

#[cfg(test)]
mod tests {
    use super::register_goals;
    use beichen_player::entity::living::MobData;

    /// `AbstractCubeMob.registerGoals` (`AbstractCubeMob`, 26.2)
    /// priorities: float 1, attack 2 (`Slime.addBehaviourGoals`),
    /// random-direction 4, keep-on-jumping 5. 26.1.2 had random-direction
    /// at 3 (`Slime`).
    #[test]
    fn cube_goals_match_262_priorities() {
        let mut mob = MobData::new("minecraft:slime").expect("slime constructs");
        register_goals("minecraft:slime", &mut mob);
        let got: Vec<i32> = mob.ai.goals.available.iter().map(|g| g.priority).collect();
        assert_eq!(got, vec![1, 2, 4, 5], "slime goal priorities");
        let mut magma = MobData::new("minecraft:magma_cube").expect("magma cube constructs");
        register_goals("minecraft:magma_cube", &mut magma);
        let got: Vec<i32> = magma.ai.goals.available.iter().map(|g| g.priority).collect();
        assert_eq!(got, vec![1, 2, 4, 5], "magma cube goal priorities");
    }
}
