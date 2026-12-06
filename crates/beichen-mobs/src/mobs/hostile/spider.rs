//! Spider family — `spider`, `cave_spider`
//! (`spider* Java`).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`. This file
//! holds `register_goals` (vanilla `Spider.registerGoals`), the post-tick
//! climb flag (`Spider.tick`, `Spider`) and the cave spider's
//! poison bite (`CaveSpider.doHurtTarget`).
//!
//! Documented omissions:
//! - The goal-2 `AvoidEntityGoal<Armadillo>` (`Spider`) is not
//!   registered: no armadillo model exists, so the goal could never find a
//!   candidate (the remaining goals keep their vanilla priorities).
//! - The 1% skeleton-jockey roll in `finalizeSpawn` (`Spider`)
//!   needs `startRiding` + a jockey skeleton; not ported. The hard-mode
//!   effect roll lives in `spawning::finalize_spawn`.
//! - `Spider.makeStuckInBlock`'s cobweb exemption (`Spider`)
//!   needs the `makeStuckInBlock` hook, which the port does not model.

use mc_ai::goals::{
    FloatGoal, HurtByTargetGoal, LeapAtTargetGoal, LookAtPlayerGoal, MeleeAttackGoal,
    NearestAttackableTargetGoal, RandomLookAroundGoal, TargetKind, WaterAvoidingRandomStrollGoal,
};
use mc_ai::{Flags, Goal, GoalCtx};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;

/// `EntityType` protocol id for `minecraft:<name>`.
fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// `Spider.registerGoals` — `Spider` (`CaveSpider` inherits).
pub fn register_goals(name: &str, mob: &mut MobData) {
    let _ = name;
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    goals.add_goal(1, Box::new(FloatGoal::new()));
    // goal 2: `AvoidEntityGoal<Armadillo>` — omitted (see module docs).
    goals.add_goal(3, Box::new(LeapAtTargetGoal::new(0.4)));
    goals.add_goal(4, Box::new(SpiderAttackGoal::new(1.0)));
    goals.add_goal(
        5,
        Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(0.8, 0.001)),
    );
    goals.add_goal(6, Box::new(LookAtPlayerGoal::new(8.0)));
    goals.add_goal(6, Box::new(RandomLookAroundGoal::new()));
    targets.add_goal(1, Box::new(HurtByTargetGoal::new(Vec::new())));
    targets.add_goal(2, Box::new(SpiderTargetGoal::new(TargetKind::Player)));
    targets.add_goal(
        3,
        Box::new(SpiderTargetGoal::new(TargetKind::TypeId(type_id(
            "minecraft:iron_golem",
        )))),
    );
}

/// `Spider.SpiderAttackGoal` (`Spider`): a `MeleeAttackGoal(1.0,
/// true)` that refuses to start while riding and gives the target up when the
/// mob stands in light (`getLightLevelDependentMagicValue() >= 0.5F`).
struct SpiderAttackGoal {
    inner: MeleeAttackGoal,
}

impl SpiderAttackGoal {
    fn new(speed_modifier: f64) -> Self {
        Self {
            inner: MeleeAttackGoal::new(speed_modifier, true),
        }
    }
}

impl Goal for SpiderAttackGoal {
    /// `canUse()` → `!this.mob.isVehicle()` (`Spider`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !ctx.mob.is_passenger && self.inner.can_use(ctx)
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        // `Spider`.
        if ctx.mob.light_level_magic >= 0.5 && ctx.random.next_int(100) == 0 {
            ctx.set_target(None);
            return false;
        }
        self.inner.can_continue_to_use(ctx)
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.start(ctx);
    }
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
    }
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.tick(ctx);
    }
    fn requires_update_every_tick(&self) -> bool {
        self.inner.requires_update_every_tick()
    }
    fn flags(&self) -> Flags {
        self.inner.flags()
    }
}

/// `Spider.SpiderTargetGoal` (`Spider`): a
/// `NearestAttackableTargetGoal` that yields while the mob is lit.
struct SpiderTargetGoal {
    inner: NearestAttackableTargetGoal,
}

impl SpiderTargetGoal {
    fn new(kind: TargetKind) -> Self {
        Self {
            inner: NearestAttackableTargetGoal::new(kind, true),
        }
    }
}

impl Goal for SpiderTargetGoal {
    /// `canUse()` → `getLightLevelDependentMagicValue() < 0.5F` first
    /// (`Spider`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.light_level_magic >= 0.5 {
            return false;
        }
        self.inner.can_use(ctx)
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_continue_to_use(ctx)
    }
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.start(ctx);
    }
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
    }
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.tick(ctx);
    }
    fn flags(&self) -> Flags {
        self.inner.flags()
    }
}

/// `Spider.tick`'s tail (`Spider`): after `super.tick()`,
/// `setClimbing(this.horizontalCollision)` — the synched `DATA_FLAGS_ID` bit
/// 0. The port persists `horizontalCollision` on the mob body
/// (`MobData.horizontal_collision`), so this runs in `post_travel` (the
/// tick-order epilogue).
pub fn post_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let climbing = mob.horizontal_collision;
    let changed = match &mut mob.variant {
        MobVariant::Spider { climbing: c } | MobVariant::CaveSpider { climbing: c } => {
            if *c != climbing {
                *c = climbing;
                true
            } else {
                false
            }
        }
        _ => false,
    };
    if changed {
        // `SynchedEntityData.set(DATA_FLAGS_ID, …)`.
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            16,
            mc_protocol::metadata::EntityDataValue::Byte(if climbing { 1 } else { 0 }),
        ));
    }
}

/// `Spider.onClimbable()` (`Spider`) — the synched climb flag,
/// read by `LivingEntity.travel`/`aiStep`. `None` = not a spider (the caller
/// falls back to the `#climbable` block check).
pub fn on_climbable(mob: &MobData) -> Option<bool> {
    match &mob.variant {
        MobVariant::Spider { climbing } | MobVariant::CaveSpider { climbing } => Some(*climbing),
        _ => None,
    }
}

/// `CaveSpider.doHurtTarget` (`CaveSpider`): a successful bite
/// poisons for 7s (normal) / 15s (hard) at amplifier 0.
pub fn on_melee_hit_cave_spider(server: &mut beichen_state::ServerState, _eid: i32, target: i32) {
    let poison_time = match server.core().config.difficulty.as_str() {
        "normal" => 7,
        "hard" => 15,
        _ => 0,
    };
    if poison_time <= 0 {
        return;
    }
    let Some(poison) = mc_rules::effects::MobEffect::from_name("minecraft:poison") else {
        return;
    };
    let instance = mc_rules::effects::MobEffectInstance::new(poison, poison_time * 20);
    crate::mobs::apply_effect_to(server, target, instance);
}
