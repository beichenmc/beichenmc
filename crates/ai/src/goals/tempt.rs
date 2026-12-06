//! `TemptGoal` — `TemptGoal`, and its `ForNonPathfinders` subclass
//! (`TemptGoal`).

use mc_data::item::Item;

use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::targeting::TargetingConditions;
use crate::world::{EntityRef, PathMob};

use super::nearest_player;

/// The `Predicate<ItemStack> items` of `TemptGoal`. Most goals test the stack
/// alone; a few (the happy ghast's `!isWearingBodyArmor() && !isBaby()` split,
/// `HappyGhast`) read the mob as well.
#[derive(Clone, Copy)]
pub enum TemptItems {
    /// Tests the held item only.
    Stack(fn(Item) -> bool),
    /// Tests the held item against the tempted mob's state.
    Mob(fn(&PathMob, Item) -> bool),
}

impl TemptItems {
    fn test(self, mob: &PathMob, item: Item) -> bool {
        match self {
            Self::Stack(f) => f(item),
            Self::Mob(f) => f(mob, item),
        }
    }
}

/// `TemptGoal` — `TemptGoal`.
pub struct TemptGoal {
    speed_modifier: f64,
    /// `Attributes.TEMPT_RANGE` value (vanilla default 10.0).
    tempt_range: f64,
    px: f64,
    py: f64,
    pz: f64,
    p_rot_x: f64,
    p_rot_y: f64,
    player: Option<EntityRef>,
    calm_down: i32,
    is_running: bool,
    items: TemptItems,
    can_scare: bool,
    stop_distance: f64,
    /// `true` for `TemptGoal.ForNonPathfinders`: the move control steers
    /// (`stopNavigation` → `setWait`, `navigateTowards` → a random point between
    /// the mob and the player's eyes) instead of the path navigation.
    non_pathfinder: bool,
}

impl TemptGoal {
    /// `TemptGoal.DEFAULT_STOP_DISTANCE` — `TemptGoal`.
    pub const DEFAULT_STOP_DISTANCE: f64 = 2.5;

    pub fn new(speed_modifier: f64, items: fn(Item) -> bool, can_scare: bool) -> Self {
        Self::with_stop_distance(speed_modifier, items, can_scare, Self::DEFAULT_STOP_DISTANCE)
    }

    pub fn with_stop_distance(
        speed_modifier: f64,
        items: fn(Item) -> bool,
        can_scare: bool,
        stop_distance: f64,
    ) -> Self {
        Self::build(speed_modifier, TemptItems::Stack(items), can_scare, stop_distance, false)
    }

    /// `new TemptGoal.ForNonPathfinders(mob, speed, items, canScare, stopDistance)`
    /// (`TemptGoal`) with a mob-aware item predicate.
    pub fn for_non_pathfinders(
        speed_modifier: f64,
        items: fn(&PathMob, Item) -> bool,
        can_scare: bool,
        stop_distance: f64,
    ) -> Self {
        Self::build(speed_modifier, TemptItems::Mob(items), can_scare, stop_distance, true)
    }

    fn build(
        speed_modifier: f64,
        items: TemptItems,
        can_scare: bool,
        stop_distance: f64,
        non_pathfinder: bool,
    ) -> Self {
        Self {
            speed_modifier,
            tempt_range: 10.0,
            px: 0.0,
            py: 0.0,
            pz: 0.0,
            p_rot_x: 0.0,
            p_rot_y: 0.0,
            player: None,
            calm_down: 0,
            is_running: false,
            items,
            can_scare,
            stop_distance,
            non_pathfinder,
        }
    }

    /// `Attributes.TEMPT_RANGE` override.
    pub fn set_tempt_range(&mut self, range: f64) {
        self.tempt_range = range;
    }

    /// `TemptGoal.shouldFollow` — `TemptGoal`: the item predicate is
    /// applied inline in [`Goal::can_use`] (the targeting selector is a plain
    /// `fn` pointer in this port and cannot capture the predicate).

    /// `TemptGoal.canScare` — `TemptGoal`.
    fn can_scare(&self) -> bool {
        self.can_scare
    }

    /// `TemptGoal.stopNavigation` — `TemptGoal`; the
    /// `ForNonPathfinders` override is `getMoveControl().setWait()`
    /// (`TemptGoal`).
    fn stop_navigation(&self, ctx: &mut GoalCtx<'_>) {
        if self.non_pathfinder {
            ctx.controls.move_control_mut().set_wait();
        } else {
            ctx.nav.stop();
        }
    }

    /// `TemptGoal.navigateTowards` — `TemptGoal`. The
    /// `ForNonPathfinders` override (`TemptGoal`) aims at a random
    /// fraction of the eye-to-mob vector and sets the wanted position.
    fn navigate_towards(&self, ctx: &mut GoalCtx<'_>, player: &EntityRef) {
        if self.non_pathfinder {
            let f = ctx.random.next_double();
            let (mx, my, mz) = (ctx.mob.pos.x, ctx.mob.pos.y, ctx.mob.pos.z);
            let tx = (player.pos.x - mx) * f + mx;
            let ty = (player.eye_y - my) * f + my;
            let tz = (player.pos.z - mz) * f + mz;
            ctx.controls.move_control_mut().set_wanted_position(tx, ty, tz, self.speed_modifier);
        } else {
            ctx.nav.move_to_entity(ctx.world, ctx.mob, player, self.speed_modifier);
        }
    }

    fn targeting_conditions(&self, ctx: &GoalCtx<'_>) -> TargetingConditions {
        // `TEMPT_TARGETING.copy().selector(..)` — the item predicate is applied
        // by `should_follow`, which cannot live in the `fn`-pointer selector.
        let _ = ctx;
        TargetingConditions::for_non_combat().ignore_line_of_sight().range(self.tempt_range)
    }

    pub fn is_running(&self) -> bool {
        self.is_running
    }
}

impl Goal for TemptGoal {
    /// `TemptGoal.canUse` — `TemptGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if self.calm_down > 0 {
            self.calm_down -= 1;
            return false;
        }
        let conditions = self.targeting_conditions(ctx);
        let items = self.items;
        let mob: &PathMob = &*ctx.mob;
        self.player = nearest_player(ctx, &conditions, mob.pos, |p| {
            items.test(mob, p.main_hand) || items.test(mob, p.off_hand)
        });
        self.player.is_some()
    }

    /// `TemptGoal.canContinueToUse` — `TemptGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(player) = self.player.as_ref().map(|p| ctx.live(p)) else {
            return false;
        };
        if self.can_scare() {
            if ctx.mob.distance_to_sqr_ref(&player) < 36.0 {
                if player.distance_to_sqr(mc_data::math::Vec3::new(self.px, self.py, self.pz))
                    > 0.010000000000000002
                {
                    return false;
                }
                if (player.x_rot as f64 - self.p_rot_x).abs() > 5.0
                    || (player.y_rot as f64 - self.p_rot_y).abs() > 5.0
                {
                    return false;
                }
            } else {
                self.px = player.pos.x;
                self.py = player.pos.y;
                self.pz = player.pos.z;
            }

            self.p_rot_x = player.x_rot as f64;
            self.p_rot_y = player.y_rot as f64;
        }

        self.can_use(ctx)
    }

    /// `TemptGoal.start` — `TemptGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(player) = self.player.as_ref().map(|p| ctx.live(p)) else {
            return;
        };
        self.px = player.pos.x;
        self.py = player.pos.y;
        self.pz = player.pos.z;
        self.is_running = true;
    }

    /// `TemptGoal.stop` — `TemptGoal`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.player = None;
        self.stop_navigation(ctx);
        self.calm_down = crate::goal::reduced_tick_delay(100);
        self.is_running = false;
    }

    /// `TemptGoal.tick` — `TemptGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(player) = self.player.as_ref().map(|p| ctx.live(p)) else {
            return;
        };
        ctx.controls.look_control.set_look_at_target(
            &player,
            ctx.mob.max_head_y_rot + 20.0,
            ctx.mob.max_head_x_rot,
        );
        if ctx.mob.distance_to_sqr_ref(&player) < self.stop_distance * self.stop_distance {
            self.stop_navigation(ctx);
        } else {
            self.navigate_towards(ctx, &player);
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}
