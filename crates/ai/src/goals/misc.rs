//! `FloatGoal`, `BreedGoal`, `FollowParentGoal`.
//! `goal* Java`.

use mc_data::math::Vec3;

use crate::action::AiAction;
use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::targeting::TargetingConditions;
use crate::world::EntityRef;

use super::{candidates_in_bounding_box, nearest_entity};
use crate::goal::reduced_tick_delay;

/// `Panda.PandaSneezeGoal` (`Panda`): a baby panda that can act sneezes, and a weak one
/// does so more often. `start` sets the `SNEEZE` flag (`Panda.sneeze(true)`); the goal never continues,
/// so the sneeze itself is the counter in the panda's own tick.
pub struct PandaSneezeGoal;

impl PandaSneezeGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for PandaSneezeGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(panda) = ctx.mob.species.panda else { return false };
        if !(ctx.mob.is_baby && panda.can_perform_action) {
            return false;
        }
        // `this.panda.isWeak() && nextInt(reducedTickDelay(500)) == 1 ? true : nextInt(reducedTickDelay(6000)) == 1`.
        if panda.weak && ctx.random.next_int(reduced_tick_delay(500)) == 1 {
            return true;
        }
        ctx.random.next_int(reduced_tick_delay(6000)) == 1
    }

    fn can_continue_to_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
        false
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::PandaSneeze(true));
    }
}

/// `FloatGoal` — `FloatGoal`.
pub struct FloatGoal {
    /// `HappyGhast.HappyGhastFloatGoal.canUse` (`HappyGhast`):
    /// `!isOnStillTimeout() && super.canUse()`. Off for every other mob.
    skip_when_stays_still: bool,
}

impl FloatGoal {
    pub fn new() -> Self {
        Self { skip_when_stays_still: false }
    }

    /// `HappyGhast.HappyGhastFloatGoal`: the float goal is off while the body
    /// stays still (`PathMob::stays_still`, `HappyGhast.isOnStillTimeout`).
    pub fn unless_stays_still() -> Self {
        Self { skip_when_stays_still: true }
    }
}

impl Default for FloatGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for FloatGoal {
    /// `FloatGoal.canUse` — `FloatGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if self.skip_when_stays_still && ctx.mob.stays_still {
            return false;
        }
        // Constructor side effect `mob.getNavigation().setCanFloat(true)`
        // (`FloatGoal`) is applied lazily: goals have no mob at
        // construction time in this port.
        ctx.nav.set_can_float(true);
        // `this.mob.isInFluidDeeperThan(this.mob.getFluidJumpThreshold(),
        // this.fluid) || this.mob.isInLava()` (`FloatGoal`, 26.3).
        // The default tag is `#minecraft:entity_floatable`
        // (`FloatGoal`), which holds `#minecraft:water` only
        // (`data/minecraft/tags/fluid/entity_floatable.json`), so the port's
        // water-only `in_water` mirror is the same predicate.
        (ctx.mob.in_water && ctx.mob.fluid_height > ctx.mob.fluid_jump_threshold) || ctx.mob.in_lava
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `FloatGoal.tick` — `FloatGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if ctx.random.next_float() < 0.8 {
            ctx.controls.jump_control.jump();
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Jump])
    }
}

/// `BreedGoal` — `BreedGoal`.
///
/// The goal targets and follows a partner (`isInLove`, `isPanicking`,
/// `getAge` come from [`crate::world::PathMob`]); spawning the child is
/// server work (`Animal.spawnChildFromBreeding`) and reaches the server as
/// [`AiAction::Breed`].
pub struct BreedGoal {
    /// `Class<? extends Animal> partnerClass` as a type id.
    partner_type: Option<u16>,
    /// The same class widened to a family — the equine registrations pass
    /// `AbstractHorse.class` (`AbstractHorse`), which accepts horse,
    /// donkey, mule, skeleton horse, zombie horse, llama and camel, and lets
    /// each type's own `canMate` reject the illegal pairs.
    partner_family: Option<Vec<u16>>,
    partner: Option<EntityRef>,
    love_time: i32,
    speed_modifier: f64,
}

impl BreedGoal {
    /// The partner `canUse` picked (`BreedGoal.partner`), for a subclass's `start`: `Fox.FoxBreedGoal.start` reads it
    /// (`Fox`).
    pub fn partner_id(&self) -> Option<i32> {
        self.partner.as_ref().map(|p| p.id)
    }

    /// `BreedGoal.PARTNER_TARGETING` — `BreedGoal`.
    fn partner_targeting() -> TargetingConditions {
        TargetingConditions::for_non_combat()
            .range(8.0)
            .ignore_line_of_sight()
    }

    /// `new BreedGoal(animal, speedModifier)` — partner class = the mob's own type.
    pub fn new(speed_modifier: f64) -> Self {
        Self {
            partner_type: None,
            partner_family: None,
            partner: None,
            love_time: 0,
            speed_modifier,
        }
    }

    /// `new BreedGoal(animal, speedModifier, clazz)`.
    pub fn for_type(partner_type: u16, speed_modifier: f64) -> Self {
        Self {
            partner_type: Some(partner_type),
            partner_family: None,
            partner: None,
            love_time: 0,
            speed_modifier,
        }
    }

    /// `new BreedGoal(horse, 1.0, AbstractHorse.class)` (`AbstractHorse`):
    /// the partner class is the whole equine family, so cross-type pairs (a
    /// horse and a donkey) pair up and each type's `canMate` rules on them.
    pub fn for_family(partner_types: Vec<u16>, speed_modifier: f64) -> Self {
        Self {
            partner_type: None,
            partner_family: Some(partner_types),
            partner: None,
            love_time: 0,
            speed_modifier,
        }
    }

    /// `BreedGoal.getFreePartner` — `BreedGoal`. Candidates must pass
    /// `Animal.canMate` (`Animal`): not itself, same class (type
    /// id here), both in love; `BreedGoal` additionally rejects a
    /// panicking partner.
    fn get_free_partner(&mut self, ctx: &mut GoalCtx<'_>) -> Option<EntityRef> {
        // `BreedGoal`'s `partnerClass` (`BreedGoal`): with no class
        // the animal's own type, which is what `Animal.canMate`'s
        // `partner.getClass() != this.getClass()` means for everything except
        // the equine family. `AbstractHorse.registerGoals` passes
        // `AbstractHorse.class` (`AbstractHorse`), so a horse and a
        // donkey can find each other — the per-type `canMate` then decides
        // whether the pair is legal. `partner_family` carries that wider class
        // as a set of accepted type ids.
        let self_id = ctx.mob.eid;
        let partner_type = self.partner_type.unwrap_or(ctx.mob.type_id);
        let family = self.partner_family.clone();
        let conditions = Self::partner_targeting();
        let candidates = candidates_in_bounding_box(ctx, 8.0)
            .into_iter()
            .filter(|e| {
                let type_ok = match &family {
                    Some(set) => set.contains(&e.type_id),
                    None => e.type_id == partner_type,
                };
                e.id != self_id && type_ok && !e.is_panicking && e.is_in_love
            });
        nearest_entity(ctx, &conditions, ctx.mob.pos, candidates, |_| true)
    }

    /// `BreedGoal.breed` — `BreedGoal`. Server-side (child spawn):
    /// `Animal.spawnChildFromBreeding` arrives as [`AiAction::Breed`].
    fn breed(&self, ctx: &mut GoalCtx<'_>, partner: &EntityRef) {
        ctx.actions.push(AiAction::Breed { partner: partner.id });
    }
}

impl Goal for BreedGoal {
    /// `BreedGoal.canUse` — `BreedGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if !ctx.mob.is_in_love {
            return false;
        }
        self.partner = self.get_free_partner(ctx);
        self.partner.is_some()
    }

    /// `BreedGoal.canContinueToUse` — `BreedGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(partner) = self.partner.as_ref().map(|p| ctx.live(p)) else {
            return false;
        };
        partner.is_alive && partner.is_in_love && self.love_time < 60 && !partner.is_panicking
    }

    /// `BreedGoal.stop` — `BreedGoal`.
    fn stop(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.partner = None;
        self.love_time = 0;
    }

    /// `BreedGoal.tick` — `BreedGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(partner) = self.partner.as_ref().map(|p| ctx.live(p)) else {
            return;
        };
        ctx.controls
            .look_control
            .set_look_at_target(&partner, 10.0, ctx.mob.max_head_x_rot);
        ctx.nav
            .move_to_entity(ctx.world, ctx.mob, &partner, self.speed_modifier);
        self.love_time += 1;
        if self.love_time >= self.adjusted_tick_delay(60)
            && ctx.mob.distance_to_sqr_ref(&partner) < 9.0
        {
            self.breed(ctx, &partner);
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}

/// `FollowParentGoal` — `FollowParentGoal`.
pub struct FollowParentGoal {
    parent: Option<EntityRef>,
    speed_modifier: f64,
    time_to_recalc_path: i32,
}

impl FollowParentGoal {
    /// `FollowParentGoal.HORIZONTAL_SCAN_RANGE` / `VERTICAL_SCAN_RANGE` /
    /// `DONT_FOLLOW_IF_CLOSER_THAN`.
    pub const HORIZONTAL_SCAN_RANGE: i32 = 8;
    pub const VERTICAL_SCAN_RANGE: i32 = 4;
    pub const DONT_FOLLOW_IF_CLOSER_THAN: i32 = 3;

    pub fn new(speed_modifier: f64) -> Self {
        Self {
            parent: None,
            speed_modifier,
            time_to_recalc_path: 0,
        }
    }
}

impl Goal for FollowParentGoal {
    /// `FollowParentGoal.canUse` — `FollowParentGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.age >= 0 {
            return false;
        }
        let candidates = ctx.world.entities_in_box(
            Vec3::new(
                ctx.mob.pos.x,
                ctx.mob.pos.y + ctx.mob.bb_height as f64 * 0.5,
                ctx.mob.pos.z,
            ),
            ctx.mob.bb_width as f64 * 0.5 + 8.0,
            ctx.mob.bb_height as f64 * 0.5 + 4.0,
            ctx.mob.bb_width as f64 * 0.5 + 8.0,
        );
        let mut closest: Option<EntityRef> = None;
        let mut closest_dist_sqr = f64::MAX;
        for parent in candidates {
            if parent.type_id != ctx.mob.type_id {
                continue;
            }
            // `FollowParentGoal.canUse` — only adults (`getAge() >= 0`) are parents.
            if parent.age < 0 {
                continue;
            }
            let dist_sqr = ctx.mob.distance_to_sqr_ref(&parent);
            if dist_sqr <= closest_dist_sqr {
                closest_dist_sqr = dist_sqr;
                closest = Some(parent);
            }
        }

        let Some(closest) = closest else {
            return false;
        };
        if closest_dist_sqr < 9.0 {
            return false;
        }
        self.parent = Some(closest);
        true
    }

    /// `FollowParentGoal.canContinueToUse` — `FollowParentGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.age >= 0 {
            return false;
        }
        let Some(parent) = self.parent.as_ref().map(|p| ctx.live(p)) else {
            return false;
        };
        if !parent.is_alive {
            return false;
        }
        let dist_sqr = ctx.mob.distance_to_sqr_ref(&parent);
        !(dist_sqr < 9.0) && !(dist_sqr > 256.0)
    }

    /// `FollowParentGoal.start` — `FollowParentGoal`.
    fn start(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.time_to_recalc_path = 0;
    }

    /// `FollowParentGoal.stop` — `FollowParentGoal`.
    fn stop(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.parent = None;
    }

    /// `FollowParentGoal.tick` — `FollowParentGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.time_to_recalc_path -= 1;
        if self.time_to_recalc_path <= 0 {
            self.time_to_recalc_path = self.adjusted_tick_delay(10);
            if let Some(parent) = self.parent.as_ref().map(|p| ctx.live(p)) {
                ctx.nav
                    .move_to_entity(ctx.world, ctx.mob, &parent, self.speed_modifier);
            }
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[])
    }
}
