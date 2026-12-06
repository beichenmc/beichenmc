//! `RestrictSunGoal`, `FleeSunGoal`, `AvoidEntityGoal`,
//! `MoveTowardsRestrictionGoal`.
//! `goal* Java`.

use mc_data::math::{BlockPos, Vec3};

use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::pathfinder::Path;
use crate::targeting::TargetingConditions;
use crate::util::{DefaultRandomPos, GoalUtils};
use crate::world::{EntityRef, PathMob};

use super::nearest_entity;

/// `MoveTowardsRestrictionGoal` — `MoveTowardsRestrictionGoal`.
pub struct MoveTowardsRestrictionGoal {
    speed_modifier: f64,
    wanted_x: f64,
    wanted_y: f64,
    wanted_z: f64,
}

impl MoveTowardsRestrictionGoal {
    pub fn new(speed_modifier: f64) -> Self {
        Self {
            speed_modifier,
            wanted_x: 0.0,
            wanted_y: 0.0,
            wanted_z: 0.0,
        }
    }
}

impl Goal for MoveTowardsRestrictionGoal {
    /// `MoveTowardsRestrictionGoal.canUse` — `MoveTowardsRestrictionGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.is_within_home() {
            return false;
        }
        let home = ctx.mob.home_pos;
        let pos = DefaultRandomPos::get_pos_towards(
            ctx.mob,
            ctx.world,
            ctx.random,
            16,
            7,
            Vec3::new(home.x as f64 + 0.5, home.y as f64, home.z as f64 + 0.5),
            1.5707963705062866,
        );
        let Some(pos) = pos else {
            return false;
        };
        self.wanted_x = pos.x;
        self.wanted_y = pos.y;
        self.wanted_z = pos.z;
        true
    }

    /// `MoveTowardsRestrictionGoal.canContinueToUse` — `MoveTowardsRestrictionGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !ctx.nav.is_done()
    }

    /// `MoveTowardsRestrictionGoal.start` — `MoveTowardsRestrictionGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.move_to_xyz(
            ctx.world,
            ctx.mob,
            self.wanted_x,
            self.wanted_y,
            self.wanted_z,
            self.speed_modifier,
        );
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `RestrictSunGoal` — `RestrictSunGoal`.
pub struct RestrictSunGoal;

impl RestrictSunGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Default for RestrictSunGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for RestrictSunGoal {
    /// `RestrictSunGoal.canUse` — `RestrictSunGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.is_bright_outside
            && ctx.mob.head_item == mc_data::item::Item::AIR
            && GoalUtils::has_ground_path_navigation(ctx.nav)
    }

    /// `RestrictSunGoal.start` — `RestrictSunGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if GoalUtils::has_ground_path_navigation(ctx.nav) {
            ctx.nav.set_avoid_sun(true);
        }
    }

    /// `RestrictSunGoal.stop` — `RestrictSunGoal`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        if GoalUtils::has_ground_path_navigation(ctx.nav) {
            ctx.nav.set_avoid_sun(false);
        }
    }
}

/// `FleeSunGoal` — `FleeSunGoal`.
pub struct FleeSunGoal {
    wanted_x: f64,
    wanted_y: f64,
    wanted_z: f64,
    speed_modifier: f64,
}

impl FleeSunGoal {
    pub fn new(speed_modifier: f64) -> Self {
        Self {
            wanted_x: 0.0,
            wanted_y: 0.0,
            wanted_z: 0.0,
            speed_modifier,
        }
    }

    /// `FleeSunGoal.getHidePos` — `FleeSunGoal`.
    fn get_hide_pos(ctx: &mut GoalCtx<'_>) -> Option<Vec3> {
        let pos = ctx.mob.block_position();
        for _ in 0..10 {
            let random_pos = BlockPos::new(
                pos.x + ctx.random.next_int(20) - 10,
                pos.y + ctx.random.next_int(6) - 3,
                pos.z + ctx.random.next_int(20) - 10,
            );
            if !ctx.world.can_see_sky(random_pos) && ctx.world.walk_target_value(random_pos) < 0.0 {
                return Some(Vec3::new(
                    random_pos.x as f64 + 0.5,
                    random_pos.y as f64,
                    random_pos.z as f64 + 0.5,
                ));
            }
        }
        None
    }

    /// `FleeSunGoal.setWantedPos` — `FleeSunGoal`.
    pub(super) fn set_wanted_pos(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(pos) = Self::get_hide_pos(ctx) else {
            return false;
        };
        self.wanted_x = pos.x;
        self.wanted_y = pos.y;
        self.wanted_z = pos.z;
        true
    }
}

impl Goal for FleeSunGoal {
    /// `FleeSunGoal.canUse` — `FleeSunGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.target().is_some() {
            return false;
        }
        if !ctx.mob.is_bright_outside {
            return false;
        }
        if !ctx.mob.is_on_fire {
            return false;
        }
        if !ctx.world.can_see_sky(ctx.mob.block_position()) {
            return false;
        }
        if ctx.mob.head_item != mc_data::item::Item::AIR {
            return false;
        }
        self.set_wanted_pos(ctx)
    }

    /// `FleeSunGoal.canContinueToUse` — `FleeSunGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !ctx.nav.is_done()
    }

    /// `FleeSunGoal.start` — `FleeSunGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.move_to_xyz(
            ctx.world,
            ctx.mob,
            self.wanted_x,
            self.wanted_y,
            self.wanted_z,
            self.speed_modifier,
        );
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `AvoidEntityGoal` — `AvoidEntityGoal`.
pub struct AvoidEntityGoal {
    walk_speed_modifier: f64,
    sprint_speed_modifier: f64,
    to_avoid: Option<EntityRef>,
    max_dist: f32,
    path: Option<Path>,
    /// `Class<T> avoidClass` as an entity type id.
    avoid_type: u16,
    /// `avoidPredicate` (`t -> true` unless a custom predicate is given). It sees the avoiding mob, so a fox's
    /// trusted list and defending state (`Fox`) can gate it.
    avoid_predicate: Option<fn(&EntityRef, &PathMob) -> bool>,
    /// `predicateOnAvoidEntity` (default `EntitySelector.NO_CREATIVE_OR_SPECTATOR`).
    predicate_on_avoid_entity: fn(&EntityRef) -> bool,
}

impl AvoidEntityGoal {
    /// `AvoidEntityGoal(mob, avoidClass, maxDist, walkSpeedModifier, sprintSpeedModifier)`.
    pub fn new(avoid_type: u16, max_dist: f32, walk_speed_modifier: f64, sprint_speed_modifier: f64) -> Self {
        Self {
            walk_speed_modifier,
            sprint_speed_modifier,
            to_avoid: None,
            max_dist,
            path: None,
            avoid_type,
            avoid_predicate: None,
            predicate_on_avoid_entity: no_creative_or_spectator,
        }
    }

    /// `AvoidEntityGoal(mob, avoidClass, avoidPredicate, maxDist, walk, sprint, predicateOnAvoidEntity)`.
    pub fn with_predicates(
        mut self,
        avoid_predicate: fn(&EntityRef, &PathMob) -> bool,
        predicate_on_avoid_entity: fn(&EntityRef) -> bool,
    ) -> Self {
        self.avoid_predicate = Some(avoid_predicate);
        self.predicate_on_avoid_entity = predicate_on_avoid_entity;
        self
    }

    /// `AvoidEntityGoal(mob, avoidClass, avoidPredicate, maxDist, walk, sprint)`: the six-argument constructor, whose
    /// `predicateOnAvoidEntity` is the default `NO_CREATIVE_OR_SPECTATOR`.
    pub fn with_avoid_predicate(mut self, avoid_predicate: fn(&EntityRef, &PathMob) -> bool) -> Self {
        self.avoid_predicate = Some(avoid_predicate);
        self
    }
}

/// `EntitySelector.NO_CREATIVE_OR_SPECTATOR` — `EntitySelector`.
pub fn no_creative_or_spectator(e: &EntityRef) -> bool {
    !(e.is_player && (e.is_creative || e.is_spectator))
}

impl Goal for AvoidEntityGoal {
    /// `AvoidEntityGoal.canUse` — `AvoidEntityGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let conditions = TargetingConditions::for_combat().range(self.max_dist as f64);
        let candidates = super::candidates_in_inflated_box(ctx, self.max_dist as f64, 3.0, self.max_dist as f64)
            .into_iter()
            .filter(|e| e.type_id == self.avoid_type);
        let avoid_type = self.avoid_type;
        let avoid_predicate = self.avoid_predicate;
        let predicate_on_avoid_entity = self.predicate_on_avoid_entity;
        let mob: &PathMob = ctx.mob;
        self.to_avoid = nearest_entity(ctx, &conditions, ctx.mob.pos, candidates, |e| {
            e.type_id == avoid_type
                && predicate_on_avoid_entity(e)
                && avoid_predicate.map(|p| p(e, mob)).unwrap_or(true)
        });
        let Some(to_avoid) = self.to_avoid.clone() else {
            return false;
        };

        let pos = DefaultRandomPos::get_pos_away(
            ctx.mob,
            ctx.world,
            ctx.random,
            16,
            7,
            to_avoid.pos,
        );
        let Some(pos) = pos else {
            return false;
        };
        let avoid_distance = to_avoid.distance_to_sqr(pos);
        if avoid_distance < ctx.mob.distance_to_sqr_ref(&to_avoid) {
            return false;
        }
        self.path = ctx.nav.create_path_xyz(ctx.world, ctx.mob, pos.x, pos.y, pos.z, 0);
        self.path.is_some()
    }

    /// `AvoidEntityGoal.canContinueToUse` — `AvoidEntityGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !ctx.nav.is_done()
    }

    /// `AvoidEntityGoal.start` — `AvoidEntityGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        let path = self.path.take();
        ctx.nav
            .move_to(ctx.world, ctx.mob, path, self.walk_speed_modifier);
    }

    /// `AvoidEntityGoal.stop` — `AvoidEntityGoal`.
    fn stop(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.to_avoid = None;
    }

    /// `AvoidEntityGoal.tick` — `AvoidEntityGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(to_avoid) = self.to_avoid.as_ref().map(|e| ctx.live(e)) else {
            return;
        };
        if ctx.mob.distance_to_sqr_ref(&to_avoid) < 49.0 {
            ctx.nav.set_speed_modifier(self.sprint_speed_modifier);
        } else {
            ctx.nav.set_speed_modifier(self.walk_speed_modifier);
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}
