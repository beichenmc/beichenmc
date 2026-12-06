//! Wandering trader goal set — `WanderingTrader.registerGoals`
//! (`WanderingTrader`)
//! plus the inner `WanderToPositionGoal`.
//!
//! The trader is a goal mob (not a brain mob): `AbstractVillager` keeps no
//! `BrainProvider`, so every behaviour comes from the goal selector below.
//!
//! `WanderToPositionGoal` is the one class of the set with no `mc-ai`
//! counterpart. It is a private inner class reading `WanderingTrader`'s
//! `wanderTarget`, which lives on [`MobVariant::WanderingTrader`]; the goal
//! therefore reads the target from the AI body and reports a cleared target
//! through [`AiAction::SetWanderTarget`].

use mc_ai::goals::{
    AvoidEntityGoal, FloatGoal, InteractGoal, LookAtPlayerGoal, LookAtTradingPlayerGoal,
    MoveTowardsRestrictionGoal, PanicGoal, TargetKind, TradeWithPlayerGoal, UseItemGoal,
    WaterAvoidingRandomStrollGoal,
};
use mc_ai::{AiAction, Flag, Flags, Goal, GoalCtx, HeldItem, PathMob};
use mc_data::item::Item;

use beichen_player::entity::living::{MobData, MobVariant};

/// `EntityType` protocol id for `minecraft:<name>`.
fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// `WanderingTrader.registerGoals` (`WanderingTrader`).
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    // `new FloatGoal(this)`.
    goals.add_goal(0, Box::new(FloatGoal::new()));
    // `PotionContents.createItemStack(Items.POTION, Potions.INVISIBILITY)`
    // gated on `level.isDarkOutside() && !isInvisible`, and
    // `new ItemStack(Items.MILK_BUCKET)` gated on `level.isBrightOutside() &&
    // isInvisible`.
    goals.add_goal(
        0,
        Box::new(UseItemGoal::new(
            HeldItem::Potion("minecraft:invisibility"),
            Some("minecraft:entity.wandering_trader.disappeared"),
            |mob: &PathMob| !mob.is_bright_outside && !mob.has_invisibility,
        )),
    );
    goals.add_goal(
        0,
        Box::new(UseItemGoal::new(
            HeldItem::Item(Item::from_name("minecraft:milk_bucket").expect("milk bucket")),
            Some("minecraft:entity.wandering_trader.reappeared"),
            |mob: &PathMob| mob.is_bright_outside && mob.has_invisibility,
        )),
    );
    // `new TradeWithPlayerGoal(this)`.
    goals.add_goal(1, Box::new(TradeWithPlayerGoal::new()));
    // The seven `AvoidEntityGoal`s: zombie 8, evoker 12,
    // vindicator 8, vex 8, pillager 15, illusioner 12, zoglin 10 — every one
    // at walk/sprint 0.5 (`WanderingTrader`).
    for (name, dist) in [
        ("minecraft:zombie", 8.0),
        ("minecraft:evoker", 12.0),
        ("minecraft:vindicator", 8.0),
        ("minecraft:vex", 8.0),
        ("minecraft:pillager", 15.0),
        ("minecraft:illusioner", 12.0),
        ("minecraft:zoglin", 10.0),
    ] {
        goals.add_goal(1, Box::new(AvoidEntityGoal::new(type_id(name), dist, 0.5, 0.5)));
    }
    // `new PanicGoal(this, 0.5)`.
    goals.add_goal(1, Box::new(PanicGoal::new(0.5)));
    // `new LookAtTradingPlayerGoal(this)`.
    goals.add_goal(1, Box::new(LookAtTradingPlayerGoal::new()));
    // `new WanderingTrader.WanderToPositionGoal(this, 2.0, 0.35)`.
    goals.add_goal(2, Box::new(WanderToPositionGoal::new(2.0, 0.35)));
    // `new MoveTowardsRestrictionGoal(this, 0.35)`.
    goals.add_goal(4, Box::new(MoveTowardsRestrictionGoal::new(0.35)));
    // `new WaterAvoidingRandomStrollGoal(this, 0.35)`.
    goals.add_goal(8, Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(0.35, 0.001)));
    // `new InteractGoal(this, Player.class, 3.0F, 1.0F)`.
    goals.add_goal(9, Box::new(InteractGoal::with_probability(TargetKind::Player, 3.0, 1.0)));
    // `new LookAtPlayerGoal(this, Mob.class, 8.0F)` — every living
    // entity in the port's snapshot.
    goals.add_goal(10, Box::new(LookAtPlayerGoal::with_probability(
        TargetKind::Any,
        8.0,
        LookAtPlayerGoal::DEFAULT_PROBABILITY,
        false,
    )));
}

/// `WanderingTrader.WanderToPositionGoal` — `WanderingTrader`.
///
/// `stop` writes `setWanderTarget(null)` and the goal walks to
/// the stored target, taking 10-block steps while further than 10 away
/// .
pub struct WanderToPositionGoal {
    stop_distance: f64,
    speed_modifier: f64,
}

impl WanderToPositionGoal {
    /// `new WanderToPositionGoal(trader, stopDistance, speedModifier)`.
    pub fn new(stop_distance: f64, speed_modifier: f64) -> Self {
        Self {
            stop_distance,
            speed_modifier,
        }
    }

    /// `this.trader.getWanderTarget()` — the variant field, mirrored onto the
    /// AI body by the server (the goal has no entity access).
    fn target(ctx: &GoalCtx<'_>) -> Option<mc_data::math::BlockPos> {
        ctx.mob.wander_target
    }

    /// `isTooFarAway(pos, distance)`:
    /// `!pos.closerToCenterThan(this.trader.position(), distance)`
    /// (`Vec3i` +).
    fn is_too_far_away(pos: mc_data::math::BlockPos, at: mc_data::math::Vec3, distance: f64) -> bool {
        let dx = pos.x as f64 + 0.5 - at.x;
        let dy = pos.y as f64 + 0.5 - at.y;
        let dz = pos.z as f64 + 0.5 - at.z;
        dx * dx + dy * dy + dz * dz >= distance * distance
    }
}

impl Goal for WanderToPositionGoal {
    /// `WanderToPositionGoal.canUse` — `WanderingTrader`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(pos) = Self::target(ctx) else {
            return false;
        };
        Self::is_too_far_away(pos, ctx.mob.pos, self.stop_distance)
    }

    /// `WanderToPositionGoal.stop` — `WanderingTrader`:
    /// `trader.setWanderTarget(null); navigation.stop();`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.mob.wander_target = None;
        ctx.actions.push(AiAction::SetWanderTarget(None));
        ctx.nav.stop();
    }

    /// `WanderToPositionGoal.tick` — `WanderingTrader`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(pos) = Self::target(ctx) else {
            return;
        };
        if !ctx.nav.is_done() {
            return;
        }
        if Self::is_too_far_away(pos, ctx.mob.pos, 10.0) {
            // `dir = new Vec3(target - pos).normalize();
            //  targetPos = dir.scale(10.0).add(pos)`.
            let dx = pos.x as f64 - ctx.mob.pos.x;
            let dy = pos.y as f64 - ctx.mob.pos.y;
            let dz = pos.z as f64 - ctx.mob.pos.z;
            let len = (dx * dx + dy * dy + dz * dz).sqrt();
            if len > 1.0e-7 {
                let target = mc_data::math::Vec3::new(
                    dx / len * 10.0 + ctx.mob.pos.x,
                    dy / len * 10.0 + ctx.mob.pos.y,
                    dz / len * 10.0 + ctx.mob.pos.z,
                );
                ctx.nav.move_to_xyz(
                    ctx.world,
                    ctx.mob,
                    target.x,
                    target.y,
                    target.z,
                    self.speed_modifier,
                );
            }
        } else {
            ctx.nav.move_to_xyz(
                ctx.world,
                ctx.mob,
                pos.x as f64,
                pos.y as f64,
                pos.z as f64,
                self.speed_modifier,
            );
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `WanderingTrader.setWanderTarget` / `getWanderTarget`
/// (`WanderingTrader`) — the variant field is the authority and
/// the AI body mirrors it, so the deferred write only touches the variant.
pub fn set_wander_target(mob: &mut MobData, target: Option<mc_data::math::BlockPos>) {
    if let MobVariant::WanderingTrader { wander_target, .. } = &mut mob.variant {
        *wander_target = target;
    }
}
