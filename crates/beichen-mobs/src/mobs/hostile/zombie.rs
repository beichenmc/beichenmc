//! Zombie family — `zombie`, `husk`, `drowned`, `zombie_villager`,
//! `zombified_piglin` (`zombie* Java`).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`. This file
//! holds `register_goals` (vanilla `registerGoals` / `addBehaviourGoals`),
//! `on_melee_hit` (`doHurtTarget` overrides), the equipment/baby
//! `finalizeSpawn` additions and the zombified-piglin `customServerAiStep`
//! extras.
//!
//! Documented omissions (goals that do not exist in `mc-ai` yet, all of them
//! needing systems outside this slice):
//! - `SpearUseGoal` (`Zombie`, `ZombifiedPiglin`) — the
//!   26.1 spear weapon path; mobs can still spawn holding a spear.
//! - `MoveThroughVillageGoal` (`Zombie`) — needs village POIs.
//! - Drowned's `DrownedGoToWaterGoal` / `DrownedGoToBeachGoal` /
//!   `DrownedSwimUpGoal` (`Drowned`) — need swim navigation
//!   (`AmphibiousPathNavigation`); the ported drowned uses ground navigation
//!   with the `RangedAttackGoal` trident throw.
//! - `ResetUniversalAngerTargetGoal` (`ZombifiedPiglin`) — universal
//!   anger is read by `HurtByTargetGoal` only.
//! - Zombified-piglin `NearestAttackableTargetGoal(Player, isAngryAt)`
//!   (`ZombifiedPiglin`): the anger flag is server-side state
//!   (`MobVariant::ZombifiedPiglin`) and `mc-ai`'s target selector is a
//!   `fn(&EntityRef) -> bool` with no mob context. Provoked piglins fight via
//!   `HurtByTargetGoal` (300-tick unseen memory); the persistent-anger
//!   re-acquisition of a fled player is missing.
//! - `setCanBreakDoors(false)`'s `removeGoal` (`Zombie`) — only
//!   conversions call it, and conversions are not ported; the goal is added
//!   when the `finalizeSpawn` roll succeeds and never removed.

use mc_ai::goals::{
    BreakDoorGoal, HurtByTargetGoal, LookAtPlayerGoal, NearestAttackableTargetGoal, SpearUseGoal,
    RandomLookAroundGoal, RangedAttackGoal, RangedKind, RemoveBlockGoal, TargetKind, ValidDifficulties,
    WaterAvoidingRandomStrollGoal, ZombieAttackGoal,
};
use mc_ai::{AiAction, EntityRef, Flags, Goal, GoalCtx, Hand, RandomStrollGoal};
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::{EntData, PhysicsWorld};

/// `ZombifiedPiglin.SPEED_MODIFIER_ATTACKING` (`ZombifiedPiglin`): the
/// transient `minecraft:attacking` modifier, `ADD_VALUE` +0.05, while angry and not a
/// baby.
const SPEED_MODIFIER_ATTACKING_ID: &str = "minecraft:attacking";
const SPEED_MODIFIER_ATTACKING: f64 = 0.05;

/// 26.4 `ZombieVillager.DATA_CONVERTING_ID`: `Zombie` owns 16-19 (baby,
/// special type, drowned conversion, frostbite conversion), so the curing flag
/// is wire index 20 (`EntityStore::full_meta`'s zombie villager layout).
pub(crate) const ZOMBIE_VILLAGER_CONVERTING_INDEX: u8 = 20;

/// `EntityType` protocol id for `minecraft:<name>`.
fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// Vanilla `Turtle.BABY_ON_LAND_SELECTOR`: a baby turtle (`EntityRef.age < 0`).
fn baby_turtle_on_land(e: &EntityRef) -> bool {
    e.age < 0
}

/// `X.registerGoals()` + `X.addBehaviourGoals()` for the family
/// (`Zombie`; `Husk`/`ZombieVillager` inherit it,
/// `Drowned`, `ZombifiedPiglin`).
pub fn register_goals(name: &str, mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    match name {
        // `Zombie.registerGoals` (`Zombie`) + `addBehaviourGoals`
        // .
        "minecraft:zombie" | "minecraft:husk" | "minecraft:zombie_villager" => {
            // `Zombie.addBehaviourGoals` (`Zombie`): the spear charge
            // at 2, the melee attack at 3.
            goals.add_goal(2, Box::new(SpearUseGoal::new(1.0, 1.0, 10.0, 2.0)));
            goals.add_goal(3, Box::new(ZombieAttackGoal::new(1.0, false)));
            // `Zombie.ZombieAttackTurtleEggGoal` (`Zombie`).
            if let Some(egg) = mc_data::block::Block::from_name("minecraft:turtle_egg") {
                goals.add_goal(4, Box::new(RemoveBlockGoal::new(egg, 1.0, 3)));
            }
            goals.add_goal(
                7,
                Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 0.001)),
            );
            goals.add_goal(8, Box::new(LookAtPlayerGoal::new(8.0)));
            goals.add_goal(8, Box::new(RandomLookAroundGoal::new()));
            // `HurtByTargetGoal(this).setAlertOthers(ZombifiedPiglin.class)`.
            targets.add_goal(
                1,
                Box::new(
                    HurtByTargetGoal::new(Vec::new())
                        .set_alert_others(Some(type_id("minecraft:zombified_piglin"))),
                ),
            );
            targets.add_goal(
                2,
                Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)),
            );
            targets.add_goal(
                3,
                Box::new(
                    NearestAttackableTargetGoal::new(
                        TargetKind::TypeId(type_id("minecraft:villager")),
                        false,
                    )
                    .with_zombie_villager_lag_gate(),
                ),
            );
            targets.add_goal(
                3,
                Box::new(NearestAttackableTargetGoal::new(
                    TargetKind::TypeId(type_id("minecraft:iron_golem")),
                    true,
                )),
            );
            targets.add_goal(
                5,
                Box::new(
                    NearestAttackableTargetGoal::with_interval(
                        TargetKind::TypeId(type_id("minecraft:turtle")),
                        10,
                        true,
                        false,
                    )
                    .with_selector(baby_turtle_on_land),
                ),
            );
        }
        // `Drowned.addBehaviourGoals` (`Drowned`) — the subset
        // whose goals exist in `mc-ai` (see the module docs).
        "minecraft:drowned" => {
            goals.add_goal(2, Box::new(DrownedTridentAttackGoal::new(1.0, 40, 10.0)));
            goals.add_goal(2, Box::new(ZombieAttackGoal::new(1.0, false)));
            goals.add_goal(
                7,
                Box::new(RandomStrollGoal::new(
                    1.0,
                    RandomStrollGoal::DEFAULT_INTERVAL,
                    true,
                )),
            );
            goals.add_goal(8, Box::new(LookAtPlayerGoal::new(8.0)));
            goals.add_goal(8, Box::new(RandomLookAroundGoal::new()));
            // `HurtByTargetGoal(this, Drowned.class).setAlertOthers(ZombifiedPiglin.class)`.
            targets.add_goal(
                1,
                Box::new(
                    HurtByTargetGoal::new(vec![type_id("minecraft:drowned")])
                        .set_alert_others(Some(type_id("minecraft:zombified_piglin"))),
                ),
            );
            targets.add_goal(
                2,
                Box::new(
                    NearestAttackableTargetGoal::with_interval(TargetKind::Player, 10, true, false)
                        .with_selector(drowned_ok_target),
                ),
            );
            targets.add_goal(
                3,
                Box::new(
                    NearestAttackableTargetGoal::new(
                        TargetKind::TypeId(type_id("minecraft:villager")),
                        false,
                    )
                    .with_zombie_villager_lag_gate(),
                ),
            );
            targets.add_goal(
                3,
                Box::new(NearestAttackableTargetGoal::new(
                    TargetKind::TypeId(type_id("minecraft:iron_golem")),
                    true,
                )),
            );
            targets.add_goal(
                3,
                Box::new(NearestAttackableTargetGoal::with_interval(
                    TargetKind::TypeId(type_id("minecraft:axolotl")),
                    10,
                    true,
                    false,
                )),
            );
            targets.add_goal(
                5,
                Box::new(
                    NearestAttackableTargetGoal::with_interval(
                        TargetKind::TypeId(type_id("minecraft:turtle")),
                        10,
                        true,
                        false,
                    )
                    .with_selector(baby_turtle_on_land),
                ),
            );
        }
        // `ZombifiedPiglin.addBehaviourGoals` (`ZombifiedPiglin`)
        // plus the inherited `Zombie.registerGoals` extras.
        "minecraft:zombified_piglin" => {
            // `ZombifiedPiglin.addBehaviourGoals` (`ZombifiedPiglin`).
            goals.add_goal(1, Box::new(SpearUseGoal::new(1.0, 1.0, 10.0, 2.0)));
            goals.add_goal(2, Box::new(ZombieAttackGoal::new(1.0, false)));
            if let Some(egg) = mc_data::block::Block::from_name("minecraft:turtle_egg") {
                goals.add_goal(4, Box::new(RemoveBlockGoal::new(egg, 1.0, 3)));
            }
            goals.add_goal(
                7,
                Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 0.001)),
            );
            goals.add_goal(8, Box::new(LookAtPlayerGoal::new(8.0)));
            goals.add_goal(8, Box::new(RandomLookAroundGoal::new()));
            // `HurtByTargetGoal(this).setAlertOthers()` — every same-type mob.
            targets.add_goal(
                1,
                Box::new(HurtByTargetGoal::new(Vec::new()).set_alert_others(None)),
            );
            // `ZombifiedPiglin.registerGoals` (`ZombifiedPiglin`): `NearestAttackableTargetGoal(Player, isAngryAt)`.
            targets.add_goal(
                2,
                Box::new(
                    NearestAttackableTargetGoal::with_interval(TargetKind::Player, 10, true, false)
                        .with_neutral_anger(),
                ),
            );
        }
        _ => {}
    }
}

/// `Drowned.okTarget` (`Drowned`): `!level.isBrightOutside() ||
/// target.isInWater()`. The candidate snapshot carries neither flag, so the
/// port keeps the goal but drops the daylight gate (documented) — the drowned
/// hunts players the same way a zombie does.
fn drowned_ok_target(e: &EntityRef) -> bool {
    e.is_player
}

/// `Drowned.DrownedTridentAttackGoal` (`Drowned`): a
/// `RangedAttackGoal` that only runs while a trident is held and drives the
/// use-item animation around the throw.
struct DrownedTridentAttackGoal {
    inner: RangedAttackGoal,
}

impl DrownedTridentAttackGoal {
    fn new(speed_modifier: f64, attack_interval: i32, attack_radius: f32) -> Self {
        Self {
            inner: RangedAttackGoal::new(RangedKind::Trident, speed_modifier, attack_interval, attack_radius),
        }
    }

    fn holding_trident(ctx: &GoalCtx<'_>) -> bool {
        ctx.mob.main_hand == Item::from_name("minecraft:trident").unwrap_or(Item::AIR)
    }
}

impl Goal for DrownedTridentAttackGoal {
    /// `canUse` = `super.canUse() && getMainHandItem().is(Items.TRIDENT)`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        Self::holding_trident(ctx) && self.inner.can_use(ctx)
    }
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        Self::holding_trident(ctx) && self.inner.can_continue_to_use(ctx)
    }
    /// `start`: `setAggressive(true)` + `startUsingItem(MAIN_HAND)`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.start(ctx);
        ctx.set_aggressive(true);
        ctx.start_using_item(Hand::MainHand);
    }
    /// `stop`: `stopUsingItem()` + `setAggressive(false)`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
        ctx.stop_using_item();
        ctx.set_aggressive(false);
    }
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.tick(ctx);
    }
    fn requires_update_every_tick(&self) -> bool {
        true
    }
    fn flags(&self) -> Flags {
        self.inner.flags()
    }
}

/// `Zombie.hurtServer`'s reinforcement roll (`Zombie`): on HARD,
/// with a target and a monster-spawning level, `random.nextFloat() <
/// SPAWN_REINFORCEMENTS_CHANCE` summons ONE zombie of the same type up to 50
/// times at `x + nextInt(7..40) * nextInt(-1..1)` on each axis, accepting the
/// first spot that is a valid spawn for the type, more than 7 blocks from every
/// alive player, unobstructed and collision-free. The caller then pays
/// `-0.05` on its own chance (`REINFORCEMENT_CALLER_CHARGE_ID`) and the callee
/// gets the same `-0.05` back, so a chain of calls peters out.
///
/// The charges are the whole point of the port: a UHC night where zombies
/// reinforce without decay is a night that never ends.
pub fn on_hurt_reinforcements(server: &mut beichen_state::ServerState, eid: i32, attacker: Option<i32>) {
    // `level.getDifficulty() == Difficulty.HARD`.
    if server.core().config.difficulty != "hard" {
        return;
    }
    // The Rust mob-feature gate. `level.isSpawningMonsters()` is checked after
    // the reinforcement roll, as in `Zombie`.
    if !server.core().features.contains(beichen_state::features::Feature::Mobs) {
        return;
    }
    let (level, pos, type_name, chance, target) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let type_name = mob.type_name().to_string();
        if !matches!(
            type_name.as_str(),
            "minecraft:zombie" | "minecraft:husk" | "minecraft:drowned" | "minecraft:zombie_villager"
            | "minecraft:frostbite"
        ) {
            return;
        }
        // `this.getTarget()`, else `source.getEntity()` as a `LivingEntity`
        // (`Zombie`). Both paths end at an eid.
        let target = crate::mobs::valid_target_id(server, eid).or(attacker);
        (
            e.level,
            e.feet_pos(),
            type_name,
            mob.living.attributes.value_now("spawn_reinforcements"),
            target,
        )
    };
    let Some(target) = target else { return };
    // `this.random.nextFloat() < getAttributeValue(SPAWN_REINFORCEMENTS_CHANCE)`.
    let roll = server.entity_random(eid).map(|r| r.next_f32());
    let Some(roll) = roll else { return };
    if !((roll as f64) < chance) {
        return;
    }
    // `level.isSpawningMonsters()` (`Zombie`, 26.3) follows the roll;
    // `SPAWN_MOBS && SPAWN_MONSTERS` (`ServerLevel`).
    if !crate::spawning::is_spawning_monsters(server) {
        return;
    }

    let (x, y, z) = (pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
    for _ in 0..50 {
        // `Mth.nextInt(this.random, 7, 40) * Mth.nextInt(this.random, -1, 1)` per axis, x then y then z (`Zombie`):
        // each distance is drawn before its sign, from the zombie's own stream.
        let Some(r) = server.entity_random(eid) else { return };
        let xt = x + mth_next_int(r, 7, 40) * mth_next_int(r, -1, 1);
        let yt = y + mth_next_int(r, 7, 40) * mth_next_int(r, -1, 1);
        let zt = z + mth_next_int(r, 7, 40) * mth_next_int(r, -1, 1);
        // `reinforcement.setPos(xt, yt, zt)` is the block corner, not the block centre (`Zombie`).
        let spawn_pos = Vec3::new(xt as f64, yt as f64, zt as f64);
        // `SpawnPlacements.isSpawnPositionOk` and `checkSpawnRules`, then the obstruction and liquid checks (`Zombie`).
        if !crate::spawning::reinforcement_spot_ok(server, level, &type_name, spawn_pos) {
            continue;
        }
        // `!level.hasNearbyAlivePlayer(xt, yt, zt, 7.0)`.
        if has_nearby_alive_player(server, level, spawn_pos, 7.0) {
            continue;
        }
        let Some(reinforcement) = summon_reinforcement(server, level, &type_name, spawn_pos, target) else {
            continue;
        };
        // `attribute.addPermanentModifier(REINFORCEMENT_CALLER_CHARGE_ID, -0.05)` and the callee's
        // `ZOMBIE_REINFORCEMENT_CALLEE_CHARGE` (`Zombie`).
        charge_reinforcements(server, eid, CALLER_CHARGE_ID, -0.05);
        charge_reinforcements(server, reinforcement, CALLEE_CHARGE_ID, -0.05000000074505806);
        return;
    }
}

/// `Zombie.REINFORCEMENT_CALLER_CHARGE_ID` (`Zombie`) — the id the
/// CALLER's own chance is charged under.
const CALLER_CHARGE_ID: &str = "minecraft:reinforcement_caller_charge";
/// `Zombie.ZOMBIE_REINFORCEMENT_CALLEE_CHARGE`'s id (`Zombie`) —
/// the id the summoned zombie is charged under.
const CALLEE_CHARGE_ID: &str = "minecraft:reinforcement_callee_charge";

/// `AttributeInstance.addPermanentModifier` for the reinforcement charge:
/// vanilla removes the id first and then adds the reduced amount
/// (`Zombie`), so repeated summons decay the chance by 0.05 each
/// time instead of stacking unknown modifiers.
fn charge_reinforcements(
    server: &mut beichen_state::ServerState,
    eid: i32,
    id: &str,
    delta: f64,
) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let Some(inst) = mob
        .living
        .attributes
        .instances_mut()
        .iter_mut()
        .find(|i| i.def.name == "minecraft:spawn_reinforcements")
    else {
        return;
    };
    // `attribute.removeModifier(id)` then `addPermanentModifier(new)`
    // (`Zombie`): the modifier is replaced, never duplicated
    // (`add_permanent_modifier` refuses a live id).
    let existing = inst
        .permanent_modifiers()
        .find(|m| m.id == id)
        .map(|m| m.amount)
        .unwrap_or(0.0);
    inst.remove_modifier(id);
    inst.add_permanent_modifier(mc_rules::attributes::AttributeModifier {
        id: id.to_string(),
        amount: existing + delta,
        operation: mc_rules::attributes::ModifierOp::AddValue,
    });
}

/// `type.create(level, REINFORCEMENT)`, `setTarget`, `finalizeSpawn(level, difficulty, REINFORCEMENT, null)` and
/// `addFreshEntityWithPassengers` (`Zombie`). The `"reinforcement"` reason reaches the spawn seam and finalize:
/// a null group rolls the baby and equipment as vanilla does, and `Zombie.handleAttributes` gives the callee its own
/// reinforcement chance, which the `-0.05` callee charge then reduces.
fn summon_reinforcement(
    server: &mut beichen_state::ServerState,
    level: beichen_world::LevelId,
    type_name: &str,
    pos: Vec3,
    target: i32,
) -> Option<i32> {
    let eid = crate::mobs::spawn_mob_with_reason(server, level, type_name, pos, "reinforcement")?;
    crate::mobs::set_mob_target(server, eid, Some(target));
    let block = BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
    let difficulty = crate::spawning::difficulty_instance(server, level, block);
    crate::spawning::finalize_spawn_for_reason(server, eid, &difficulty, None, "reinforcement");
    Some(eid)
}

/// `Mth.nextInt(random, min, max)`: `min` when the bounds meet, else `nextInt(max - min + 1) + min`.
fn mth_next_int(random: &mut mc_random::GameRng, min: i32, max: i32) -> i32 {
    if min == max {
        min
    } else {
        random.next_int(max - min + 1) + min
    }
}

/// `Husk.doHurtTarget` (`Husk`): a successful *bare-handed* hit
/// adds Hunger for `140 * effectiveDifficulty` ticks.
pub fn on_melee_hit_husk(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let (bare_handed, level, pos) = {
        let Some(e) = server.entity_of(eid) else { return };
        let beichen_player::entity::store::EntData::Mob(mob) = &e.data else {
            return;
        };
        (
            mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].is_empty(),
            e.level,
            e.pos,
        )
    };
    if !bare_handed {
        return;
    }
    let block_pos = mc_data::math::BlockPos::new(
        pos.x.floor() as i32,
        pos.y.floor() as i32,
        pos.z.floor() as i32,
    );
    let effective = crate::spawning::difficulty_instance(server, level, block_pos)
        .effective()
        .floor() as i32;
    if effective <= 0 {
        return;
    }
    let Some(hunger) = mc_rules::effects::MobEffect::from_name("minecraft:hunger") else {
        return;
    };
    let instance = mc_rules::effects::MobEffectInstance::new(hunger, 140 * effective);
    crate::mobs::apply_effect_to(server, target, instance);
}

/// `ZombifiedPiglin.setTarget` (`ZombifiedPiglin`): gaining a
/// target arms the persistent anger timer.
pub fn on_set_target(
    mob: &mut MobData,
    id: Option<i32>,
    game_time: i64,
    rng: &mut impl mc_ai::RandomSource,
) {
    let Some(id) = id else { return };
    let MobVariant::ZombifiedPiglin {
        anger_end_time,
        anger_target,
        ..
    } = &mut mob.variant
    else {
        return;
    };
    if anger_target.is_none() {
        // `startPersistentAngerTimer` → `PERSISTENT_ANGER_TIME`
        // (`TimeUtil.rangeOfSeconds(20, 39)`, `ZombifiedPiglin`).
        *anger_end_time = game_time + 400 + rng.next_int(381) as i64;
    }
    *anger_target = Some(id);
}

/// `ZombifiedPiglin.customServerAiStep` (`ZombifiedPiglin`):
/// the attacking speed modifier while angry, `updatePersistentAnger(level,
/// true)`, then `maybeAlertOthers`.
pub fn custom_server_ai_step(
    mob: &mut MobData,
    actions: &mut Vec<AiAction>,
    game_time: i64,
    rng: &mut impl mc_ai::RandomSource,
) {
    let MobVariant::ZombifiedPiglin {
        baby,
        anger_end_time,
        anger_target,
    } = &mut mob.variant
    else {
        return;
    };
    let target_id = mob.ai.state.target.as_ref().map(|t| t.id);
    let target_alive = mob
        .ai
        .state
        .target
        .as_ref()
        .map(|t| t.is_alive)
        .unwrap_or(false);
    // `updatePersistentAnger(level, true)`: a live target keeps the anger
    // timer topped up; a dead one stops the anger.
    if let Some(id) = target_id {
        if !target_alive {
            // `stopBeingAngry`'s `setTarget(null)` (`NeutralMob`), applied with this step's actions.
            actions.push(AiAction::ClearTarget);
            *anger_target = None;
            *anger_end_time = -1;
        } else {
            *anger_target = Some(id);
            *anger_end_time = game_time + 400 + rng.next_int(381) as i64;
        }
    } else if anger_target.is_some() && *anger_end_time <= game_time {
        *anger_target = None;
        *anger_end_time = -1;
    }
    let angry = *anger_end_time > game_time || target_id.is_some();
    // `ZombifiedPiglin.customServerAiStep` (`ZombifiedPiglin`): the
    // attacking modifier is added (transient, not a base write) while angry and not a
    // baby, and removed otherwise. The base stays the type's `0.23`
    // (`living.rs` zombified_piglin constructor), so the baby modifier survives.
    let speed = mob.living.attributes.ensure(&mc_rules::attributes::MOVEMENT_SPEED);
    if angry && !*baby {
        if !speed.has_modifier(SPEED_MODIFIER_ATTACKING_ID) {
            speed.add_transient_modifier(mc_rules::attributes::AttributeModifier {
                id: SPEED_MODIFIER_ATTACKING_ID.into(),
                amount: SPEED_MODIFIER_ATTACKING,
                operation: mc_rules::attributes::ModifierOp::AddValue,
            });
        }
    } else {
        speed.remove_modifier(SPEED_MODIFIER_ATTACKING_ID);
    }
    // `maybeAlertOthers`: only with a target, on the `rangeOfSeconds(4, 6)`
    // cadence (sampled at 20-tick granularity here), gated by
    // `getSensing().hasLineOfSight(target)` — the runtime just filled the
    // sensing cache for this tick.
    if let Some(id) = target_id {
        if mob.ai.state.tick_count % 100 == 0 {
            actions.push(AiAction::AlertOthers {
                target: id,
                radius: (mob.ai.state.follow_range, 10.0),
                ignore: None,
                recipients: mc_ai::AlertRecipients::Any,
            });
        }
    }
}

/// `Husk.finalizeSpawn`'s camel-husk pass (`Husk`): a camel husk at the husk's feet,
/// the husk riding it (`startRiding(camelHusk, true, true)`), and a parched rider on the camel
/// (`parched.startRiding(camelHusk, false, false)`). Each new mob is finalized with the spawn
/// reason; the husk's own iron spear is set by the caller.
pub fn spawn_camel_husk_rider(server: &mut beichen_state::ServerState, eid: i32, reason: &str) {
    let Some((level, feet, yaw)) = server.entity_of(eid).map(|e| (e.level, e.feet_pos(), e.y_rot)) else {
        return;
    };
    let Some(camel) = crate::mobs::spawn_mob_finalized(server, level, "minecraft:camel_husk", feet, yaw, reason)
    else {
        return;
    };
    beichen_gameplay_world::passengers::mount(server, eid, camel);
    let Some(parched) = crate::mobs::spawn_mob_finalized(server, level, "minecraft:parched", feet, yaw, reason)
    else {
        return;
    };
    beichen_gameplay_world::passengers::mount(server, parched, camel);
}

/// `Zombie.setCanBreakDoors` (`Zombie`): sets the
/// `canBreakDoors` field (saved as `CanBreakDoors`, `Zombie`)
/// and installs the `BreakDoorGoal` at priority 1 with
/// `Zombie.DOOR_BREAKING_PREDICATE` (hard difficulty only).
/// Only the add branch is wired (see the module docs).
pub fn set_can_break_doors(mob: &mut MobData, can: bool) {
    if let MobVariant::Zombie { can_break_doors, .. } = &mut mob.variant {
        *can_break_doors = can;
    }
    if can {
        mob.ai.goals.add_goal(
            1,
            Box::new(BreakDoorGoal::new(ValidDifficulties::HardOnly)),
        );
    }
}

// ---------------------------------------------------------------------------
// `Zombie.drowningTracker` — the 26.3 `ConversionTracker` (`ConversionTracker`)
// ---------------------------------------------------------------------------

/// `Zombie.drowningTracker`'s constructor arguments
/// (`Zombie`, 26.3):
/// `"InWaterTime"` builds up over 600 ticks before `"DrownedConversionTime"`
/// (300 ticks) runs out and the zombie converts.
pub const DROWNING_AFFLICTION_TICKS: i32 = 600;
pub const DROWNING_CONVERSION_TICKS: i32 = 300;

/// `Zombie.convertsInWater` (`Zombie`) with the two subclass
/// overrides: `Husk` keeps the default (`Husk`: true),
/// `Drowned`/`ZombieVillager`/`ZombifiedPiglin` return false
/// (`Drowned`, `ZombieVillager`,
/// `ZombifiedPiglin`).
pub fn converts_in_water(name: &str) -> bool {
    matches!(name, "minecraft:zombie" | "minecraft:husk" | "minecraft:frostbite")
}

/// `Zombie.convertsToWhenDrowning` (`Zombie`) and
/// `Husk.convertsToWhenDrowning` (`Husk`).
fn converts_to(name: &str) -> &'static str {
    if name == "minecraft:husk" || name == "minecraft:frostbite" {
        "minecraft:zombie"
    } else {
        "minecraft:drowned"
    }
}

/// `Zombie.getConversionSound` (`Zombie`: 1040) and
/// `Husk.getConversionSound` (`Husk`: 1041).
fn conversion_sound(name: &str) -> i32 {
    if name == "minecraft:husk" {
        1041
    } else {
        1040
    }
}

/// `ConversionTracker.tick` (`ConversionTracker`, 26.3) with the
/// zombie's arguments, run from `Zombie.tick` (`Zombie`) after
/// `super.tick()`. Every guard is vanilla's: a server level, alive, and not
/// `NoAI`. `isAfflicted` is `isEyeInFluid(FluidTags.WATER)`; when the eye
/// leaves the water the affliction counter resets to `-1` and the converting
/// flag clears (26.2 reset only `inWaterTime`, and only on the zombie arm).
pub fn drowning_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let (name, eye_in_water, alive, no_ai, in_powder_snow) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let name = mob.type_name();
        if !converts_in_water(name) {
            return;
        }
        let (w, h) = mob.dims();
        let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
        let eye = Vec3::new(feet.x, feet.y + mob.eye_height() as f64, feet.z);
        let world = &server.level(e.level).world;
        let aabb = mc_data::math::Aabb::new(
            feet.x - w as f64 / 2.0,
            feet.y,
            feet.z - w as f64 / 2.0,
            feet.x + w as f64 / 2.0,
            feet.y + h as f64,
            feet.z + w as f64 / 2.0,
        );
        let eye_in_water = mc_physics::eye_in_fluid(
            aabb,
            eye,
            &PhysicsWorld { world },
            Some(mc_physics::FluidKind::Water),
        );
        (
            name,
            eye_in_water,
            !mob.living.is_dead_or_dying(),
            mob.no_ai,
            e.is_in_powder_snow,
        )
    };
    if !alive || no_ai {
        return;
    }
    let converting = is_under_water_converting(server, eid);
    if !eye_in_water && in_powder_snow && matches!(name, "minecraft:zombie" | "minecraft:husk") {
        // Submerged in powder snow: the frostbite freezing tracker
        // owns the shared affliction/conversion counters this tick;
        // resetting them here would starve the conversion.
        return;
    }
    if !eye_in_water {
        // `else { this.afflictionTime = -1; this.setConverting(false); }`
        // (`ConversionTracker`).
        if let Some(e) = server.entity_of_mut(eid)
            && let EntData::Mob(mob) = &mut e.data
        {
            mob.affliction_time = -1;
            mob.converting = false;
            mob.conversion_time = -1;
            if let MobVariant::Zombie { conversion, .. } = &mut mob.variant {
                *conversion = -1;
            }
        }
        if converting {
            set_under_water_converting(server, eid, false);
        }
        return;
    }
    if converting {
        // `this.conversionTime--; if (this.conversionTime < 0)
        // this.doConversion(serverLevel)` (`ConversionTracker`).
        let left = {
            let Some(e) = server.entity_of_mut(eid) else { return };
            let EntData::Mob(mob) = &mut e.data else { return };
            mob.conversion_time -= 1;
            if let MobVariant::Zombie { conversion, .. } = &mut mob.variant {
                *conversion = mob.conversion_time;
            }
            mob.conversion_time
        };
        if left < 0 {
            finish_drowning_conversion(server, eid, name);
        }
        return;
    }
    // `this.afflictionTime++; if (>= totalAfflictionTime)
    // this.startConversion(totalConversionTime)`.
    let started = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        mob.affliction_time = mob.affliction_time.saturating_add(1).max(0);
        if mob.affliction_time >= DROWNING_AFFLICTION_TICKS {
            mob.converting = true;
            mob.conversion_time = DROWNING_CONVERSION_TICKS;
            if let MobVariant::Zombie { conversion, .. } = &mut mob.variant {
                *conversion = DROWNING_CONVERSION_TICKS;
            }
            true
        } else {
            false
        }
    };
    if started {
        set_under_water_converting(server, eid, true);
    }
}

/// `Zombie.isUnderWaterConverting` (`Zombie`, 26.3):
/// `drowningTracker.isConverting()`, which is the synched
/// `DATA_DROWNED_CONVERSION_ID` boolean (metadata 18) — the variant's
/// `conversion >= 0` in the port (`MobVariant::Zombie`).
fn is_under_water_converting(server: &beichen_state::ServerState, eid: i32) -> bool {
    server
        .entity_of(eid)
        .map(|e| match &e.data {
            EntData::Mob(mob) => mob.converting,
            _ => false,
        })
        .unwrap_or(false)
}

/// `ConversionTracker.setConverting(false)` — push the metadata write.
fn set_under_water_converting(server: &mut beichen_state::ServerState, eid: i32, converting: bool) {
    use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(EntityDataItem::new(18, EntityDataValue::Boolean(converting)));
    }
}

/// `ConversionTracker.doConversion` (`ConversionTracker`, 26.3):
/// `mob.convertTo(convertsToWhenDrowning(), ConversionParams.single(this, true,
/// true), converted -> …)`, then the post-conversion step
/// (`Zombie.handleAttributes` with the conversion spawn reason, which never
/// heals), then the `levelEvent` conversion sound when the converted mob is not
/// silent.
fn finish_drowning_conversion(server: &mut beichen_state::ServerState, eid: i32, name: &'static str) {
    let target = converts_to(name);
    let sound = conversion_sound(name);
    let pos = server.entity_of(eid).map(|e| e.pos);
    let level = server.entity_level(eid);
    crate::mobs::convert_mob(server, eid, target, true, true, 0);
    handle_attributes_conversion(server, eid);
    let silent = server.entity_of(eid).map(|e| e.silent).unwrap_or(true);
    if !silent
        && let Some(pos) = pos
    {
        if name == "minecraft:frostbite" {
            // The frostbite-to-zombie conversion sound (26.4), by name.
            crate::entities::broadcast_sound(
                server,
                level,
                "minecraft:entity.frostbite.converted_to_zombie",
                pos,
                beichen_state::misc_state::SoundSource::Hostile,
                1.6,
                1.0,
            );
            return;
        }
        let block = BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
        server.broadcast_level_event_at(level, sound, block, 0);
    }
}

/// `Zombie.handleAttributes(specialMultiplier, CONVERSION)` (`Zombie`), the post-conversion step of the
/// drowning tracker (`Zombie`). Every draw comes from the converted zombie's own stream, in vanilla's
/// order: the reinforcement chance (`randomizeReinforcementsChance`), the knockback bonus, the follow-range
/// bonus, then the 5% x special leader roll with its two bonuses. A leader is not healed on CONVERSION,
/// but breaks doors. The spawn path of the same method is in `spawning::finalize_spawn_for_reason`.
fn handle_attributes_conversion(server: &mut beichen_state::ServerState, eid: i32) {
    use mc_rules::attributes as attr;
    use mc_rules::attributes::{AttributeModifier, ModifierOp};
    let Some((level, pos)) = server.entity_of(eid).map(|e| (e.level, e.pos)) else { return };
    let block = BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
    let special = crate::spawning::difficulty_instance(server, level, block).special_multiplier();
    let Some((reinforcements, knockback_res, follow_bonus, leader)) = server.entity_random(eid).map(|er| {
        let reinforcements = er.next_f64() * 0.10000000149011612;
        let knockback_res = er.next_f64() * 0.05000000074505806;
        let follow_bonus = er.next_f64() * 1.5 * special as f64;
        let leader = (er.next_f32() < special * 0.05).then(|| (er.next_f64() * 0.25 + 0.5, er.next_f64() * 3.0 + 1.0));
        (reinforcements, knockback_res, follow_bonus, leader)
    }) else {
        return;
    };
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let modifier = |id: &str, amount: f64, operation: ModifierOp| AttributeModifier {
        id: id.to_string(),
        amount,
        operation,
    };
    mob.living.attributes.ensure(&attr::SPAWN_REINFORCEMENTS_CHANCE).set_base_value(reinforcements);
    mob.living.attributes.ensure(&attr::KNOCKBACK_RESISTANCE).add_or_replace_permanent_modifier(modifier(
        "minecraft:random_spawn_bonus",
        knockback_res,
        ModifierOp::AddValue,
    ));
    if follow_bonus > 1.0 {
        mob.living.attributes.ensure(&attr::FOLLOW_RANGE).add_or_replace_permanent_modifier(modifier(
            "minecraft:zombie_random_spawn_bonus",
            follow_bonus,
            ModifierOp::AddMultipliedTotal,
        ));
        mob.ai.state.follow_range = mob.living.attributes.value_now("follow_range");
    }
    if let Some((chance_bonus, health_bonus)) = leader {
        mob.living.attributes.ensure(&attr::SPAWN_REINFORCEMENTS_CHANCE).add_or_replace_permanent_modifier(modifier(
            "minecraft:leader_zombie_bonus",
            chance_bonus,
            ModifierOp::AddValue,
        ));
        mob.living.attributes.ensure(&attr::MAX_HEALTH).add_or_replace_permanent_modifier(modifier(
            "minecraft:leader_zombie_bonus",
            health_bonus,
            ModifierOp::AddMultipliedTotal,
        ));
        set_can_break_doors(mob, true);
    }
}

// ---------------------------------------------------------------------------
// `ZombieVillager` curing (`ZombieVillager`)
// ---------------------------------------------------------------------------

/// Vanilla `VILLAGER_CONVERSION_WAIT_MIN` (`ZombieVillager`).
const CONVERSION_WAIT_MIN: i32 = 3600;
/// Vanilla `VILLAGER_CONVERSION_WAIT_MAX`.
const CONVERSION_WAIT_MAX: i32 = 6000;
/// `MAX_SPECIAL_BLOCKS_COUNT` / `SPECIAL_BLOCK_RADIUS`.
const MAX_SPECIAL_BLOCKS: i32 = 14;
const SPECIAL_BLOCK_RADIUS: i32 = 4;

/// `ZombieVillager.mobInteract` (`ZombieVillager`): a golden
/// apple on a weakened zombie villager starts the cure and consumes the item
/// (`SUCCESS_SERVER`); without the weakness the interaction is `CONSUME`;
/// otherwise the vanilla `super.mobInteract` (no arm → `Pass`).
pub fn mob_interact(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    entity_id: i32,
    hand: u8,
) -> crate::mobs::interact::InteractionResult {
    let stack = crate::mobs::interact::held_stack(server, player_id, hand);
    if stack.item.name() != "minecraft:golden_apple" {
        return crate::mobs::interact::InteractionResult::Pass;
    }
    let weak = server
        .entity_of(entity_id)
        .map(|e| match &e.data {
            EntData::Mob(mob) => mob
                .living
                .effects
                .contains_key(&beichen_combat::health::effect_id("minecraft:weakness")),
            _ => false,
        })
        .unwrap_or(false);
    if !weak {
        return crate::mobs::interact::InteractionResult::Consume;
    }
    crate::mobs::interact::use_player_item(server, player_id, hand);
    // `startConverting(player.getUUID(), random.nextInt(2401) + 3600)`
    // (`ZombieVillager`) — `this.random` of the zombie villager,
    // its own `Entity.random` stream.
    let duration = CONVERSION_WAIT_MIN
        + server
            .entity_random(entity_id)
            .map(|rng| rng.next_int(CONVERSION_WAIT_MAX - CONVERSION_WAIT_MIN + 1))
            .unwrap_or(0);
    let starter = server.players().players.get(&player_id).map(|p| p.identity.uuid);
    if let Some(e) = server.entity_of_mut(entity_id) {
        // `DATA_CONVERTING_ID` derives from `conversion_time != -1`; read the
        // value the client holds before the write so it is queued on change.
        let converting_before = e.meta_value_at(ZOMBIE_VILLAGER_CONVERTING_INDEX);
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::ZombieVillager {
                conversion_time,
                conversion_starter,
                ..
            } = &mut mob.variant
            {
                *conversion_time = duration;
                *conversion_starter = starter;
            }
        }
        // `startConverting` → `getEntityData().set(DATA_CONVERTING_ID, true)`:
        // without it the client never shows the shaking curing state.
        e.push_meta_if_changed(ZOMBIE_VILLAGER_CONVERTING_INDEX, converting_before);
    }
    // `this.removeEffect(MobEffects.WEAKNESS)` (`ZombieVillager`):
    // a MOB effect, so the player-only `health::remove_effect` never reached
    // it — the zombie villager kept the weakness it had just consumed.
    crate::mobs::remove_effect_mob(
        server,
        entity_id,
        beichen_combat::health::effect_id("minecraft:weakness"),
    );
    // `addEffect(new MobEffectInstance(MobEffects.STRENGTH, time,
    // min(difficulty.getId() - 1, 0)))` — the amplifier clamps to 0
    // for every difficulty.
    if let Some(strength) = mc_rules::effects::MobEffect::from_name("minecraft:strength") {
        let inst = mc_rules::effects::MobEffectInstance::new(strength, duration);
        crate::mobs::apply_effect_mob(server, entity_id, inst);
    }
    crate::entities::broadcast_entity_event(server, entity_id, mc_data::entity_event::ZOMBIE_CONVERTING);
    crate::mobs::interact::InteractionResult::SuccessServer
}

/// `ZombieVillager.tick` (`ZombieVillager`) — the per-tick
/// conversion countdown, run from the zombie family's `post_travel` hook.
pub fn conversion_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let (time, starter, level) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let MobVariant::ZombieVillager {
            conversion_time,
            conversion_starter,
            ..
        } = &mob.variant
        else {
            return;
        };
        if *conversion_time < 0 || mob.living.dead {
            return;
        }
        (*conversion_time, *conversion_starter, e.level)
    };
    let progress = conversion_progress(server, eid);
    let time = time - progress;
    if time > 0 {
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                if let MobVariant::ZombieVillager { conversion_time, .. } = &mut mob.variant {
                    *conversion_time = time;
                }
            }
        }
        return;
    }
    finish_conversion(server, eid, level, starter);
}

/// `ZombieVillager.getConversionProgress` (`ZombieVillager`).
fn conversion_progress(server: &mut beichen_state::ServerState, eid: i32) -> i32 {
    let mut amount = 1;
    // `ZombieVillager.convertsIn` (`ZombieVillager`) — both
    // rolls are `this.random`, the zombie villager's own `Entity.random`
    // stream.
    let speed_roll = server.entity_random(eid).map(|rng| rng.next_f32());
    if speed_roll.is_some_and(|r| r < 0.01) {
        let Some(feet) = server.entity_of(eid).map(|e| e.feet_pos()) else {
            return amount;
        };
        let level = server.entity_level(eid);
        let base = BlockPos::new(
            feet.x.floor() as i32,
            feet.y.floor() as i32,
            feet.z.floor() as i32,
        );
        let mut special = 0;
        'outer: for dx in -SPECIAL_BLOCK_RADIUS..SPECIAL_BLOCK_RADIUS {
            for dy in -SPECIAL_BLOCK_RADIUS..SPECIAL_BLOCK_RADIUS {
                for dz in -SPECIAL_BLOCK_RADIUS..SPECIAL_BLOCK_RADIUS {
                    if special >= MAX_SPECIAL_BLOCKS {
                        break 'outer;
                    }
                    let state = server.level(level).world.block_state(BlockPos::new(
                        base.x + dx,
                        base.y + dy,
                        base.z + dz,
                    ));
                    // `state.is(BlockTags.SPEEDS_UP_ZOMBIE_VILLAGER_CURING)`
                    // (`ZombieVillager`, 26.3): the tag replaced the
                    // `IRON_BARS || BedBlock` check and holds `minecraft:iron_bars`
                    // plus `#minecraft:beds`
                    // (`data/minecraft/tags/block/speeds_up_zombie_villager_curing.json`).
                    if state.is_in_tag("minecraft:speeds_up_zombie_villager_curing") {
                        // `ZombieVillager` — `this.random.nextFloat()
                        // < 0.3F` per special block, same stream as above.
                        let boost = server.entity_random(eid).map(|rng| rng.next_f32());
                        if boost.is_some_and(|r| r < 0.3) {
                            amount += 1;
                        }
                        special += 1;
                    }
                }
            }
        }
    }
    amount
}

/// `ZombieVillager.finishConversion`
/// (`ZombieVillager`):
/// `convertTo(VILLAGER)` carrying the villager data, gossips, offers and XP,
/// the `dropPreservedEquipment` transfer into the villager's `SimpleContainer`
/// (`Mob`), the `ZOMBIE_VILLAGER_CURED` reputation
/// event, NAUSEA 200 and the `1027` level event (cure sound).
fn finish_conversion(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: beichen_state::level::LevelId,
    starter: Option<uuid::Uuid>,
) {
    let (gossips, offers, xp, kind, profession, vlevel, pos, equipment, drop_chances) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let MobVariant::ZombieVillager {
            gossips,
            offers,
            xp,
            kind,
            profession,
            level: vlevel,
            ..
        } = &mob.variant
        else {
            return;
        };
        (
            gossips.copy(),
            offers.copy(),
            *xp,
            kind.clone(),
            profession.clone(),
            *vlevel,
            e.pos,
            mob.living.equipment.clone(),
            mob.living.drop_chances,
        )
    };
    // The zombie's view before the swap (`CURED_ZOMBIE_VILLAGER`'s `zombie` predicate).
    let zombie_info = crate::mobs::mob_entity_info(server, eid);
    // `convertTo(EntityType.VILLAGER, ConversionParams.single(this, false,
    // false))`.
    let Some(mut converted) = MobData::new("minecraft:villager") else { return };
    if let MobVariant::Villager {
        gossips: live_gossips,
        offers: live_offers,
        offers_init: live_offers_init,
        xp: live_xp,
        kind: live_kind,
        profession: live_profession,
        level: live_level,
        finalized,
        ..
    } = &mut converted.variant
    {
        live_gossips.put_all(&gossips);
        // `ZombieVillager.finishConversion` transfers only a
        // non-null `tradeOffers` — otherwise the converted villager keeps
        // its lazy `updateTrades` init (`AbstractVillager`).
        *live_offers_init = !offers.is_empty();
        *live_offers = offers;
        *live_xp = xp;
        *live_kind = kind;
        *live_profession = profession;
        *live_level = vlevel;
        *finalized = true;
    }
    // `dropPreservedEquipment(level, stack -> !PREVENT_ARMOR_CHANGE)`
    // (`ZombieVillager`, `Mob`): iterate
    // `EquipmentSlot.VALUES` in order — a stack the predicate keeps out of
    // the drop (an enchantment carrying `prevent_armor_change`, the port's
    // `prevented_by_binding`) lands in the cured villager's `SimpleContainer`
    // at `slot.getIndex() + 300`; a stack that passes the drop test is
    // `spawnAtLocation`ed when `dropChances.isPreserved(slot)` (chance >
    // 1.0, `DropChances`) and simply vanishes otherwise (the
    // discarded zombie villager's slot clears with it). `slot.getIndex()`
    // is the index INSIDE the slot group (`EquipmentSlot`), so
    // MAINHAND/FEET/BODY/SADDLE all write inventory slot 300 and the later
    // stack overwrites the earlier one.
    const GROUP_INDEX: [usize; 8] = [0, 1, 0, 1, 2, 3, 0, 0];
    let mut to_drop: Vec<mc_protocol::item::ItemStack> = Vec::new();
    if let MobVariant::Villager { inventory, .. } = &mut converted.variant {
        for (i, stack) in equipment.iter().enumerate() {
            if stack.is_empty() {
                continue;
            }
            if beichen_menu::prevented_by_binding(stack) {
                use beichen_world::list_container::ListBackedContainer as _;
                inventory.set_item(GROUP_INDEX[i], stack.clone());
            } else if drop_chances[i] > 1.0 {
                to_drop.push(stack.clone());
            }
        }
    }
    // `Mob` constructor → `registerGoals` (the villager brain).
    crate::mobs::register_goals(server, &mut converted);
    if !crate::mobs::replace_mob_body(server, eid, converted) {
        return;
    }
    // `this.spawnAtLocation(level, itemStack)` (`Mob`) — the
    // preserved stacks land as item entities at the cured villager's feet.
    for stack in to_drop {
        crate::entities::spawn_at_location(server, eid, stack);
    }
    // `ZombieVillager.finishConversion` (`ZombieVillager`): only when `level.getPlayerByUUID(
    // conversionStarter)` finds an online `ServerPlayer` of this level does the curing player get
    // `CURED_ZOMBIE_VILLAGER` (the zombie as it was and the villager it became) and `level.onReputationEvent(
    // ZOMBIE_VILLAGER_CURED, player, villager)` → `Villager.onReputationEventFrom` (`Villager`):
    // MAJOR_POSITIVE 20 + MINOR_POSITIVE 25. An offline starter earns neither.
    if let Some(uuid) = starter
        && let Some(pid) = server
            .players().players
            .iter()
            .find(|(_, p)| p.identity.uuid == uuid && p.level == level)
            .map(|(eid, _)| *eid)
    {
        if let Some(zombie_info) = zombie_info.as_ref() {
            beichen_gameplay_world::advancements::cured_zombie_villager(server, pid, eid, zombie_info);
        }
        if let Some(e) = server.entity_of_mut(eid)
            && let EntData::Mob(mob) = &mut e.data
            && let MobVariant::Villager { gossips, .. } = &mut mob.variant
        {
            gossips.add(uuid, beichen_player::entity::gossip::GossipType::MajorPositive, 20);
            gossips.add(uuid, beichen_player::entity::gossip::GossipType::MinorPositive, 25);
        }
    }
    // `villager.addEffect(new MobEffectInstance(MobEffects.NAUSEA, 200, 0))`
    // .
    if let Some(nausea) = mc_rules::effects::MobEffect::from_name("minecraft:nausea") {
        let inst = mc_rules::effects::MobEffectInstance::new(nausea, 200);
        crate::mobs::apply_effect_mob(server, eid, inst);
    }
    // `level.levelEvent(null, 1027, blockPosition, 0)`.
    let event_pos = BlockPos::new(
        pos.x.floor() as i32,
        pos.y.floor() as i32,
        pos.z.floor() as i32,
    );
    server.broadcast_level_event_at(level, 1027, event_pos, 0);
}

/// `Zombie.killedEntity` (`Zombie`), inherited by husk, drowned,
/// zombified piglin and zombie villager (no subclass overrides it). A villager
/// victim is converted on HARD; on NORMAL a 50% coin from the killer's own
/// `Entity.random` can skip it. Returns `perished`: `false` after
/// a conversion, which makes `LivingEntity.die` skip the victim's death loot
/// (`LivingEntity`) and, with it, the XP.
pub fn killed_entity(
    server: &mut beichen_state::ServerState,
    killer: i32,
    victim: i32,
    victim_type: &str,
) -> bool {
    if victim_type != "minecraft:villager" {
        return true;
    }
    let hard = server.core().config.difficulty == "hard";
    if !hard && server.core().config.difficulty != "normal" {
        return true;
    }
    if !hard && server.entity_random(killer).is_some_and(|r| r.next_boolean()) {
        return true;
    }
    !convert_villager_to_zombie_villager(server, killer, victim)
}

/// `Zombie.convertVillagerToZombieVillager`
/// (`Zombie`):
/// `Villager.convertTo(ZOMBIE_VILLAGER, ConversionParams.single(villager, true,
/// true))`. The body is replaced in place (the port's conversion pattern, see
/// `finish_conversion`), keeping the equipment, gossips, offers, XP,
/// `VillagerData` and the `VillagerDataFinalized` flag the conversion copies
/// (`zombie.setVillagerDataFinalized(villager.getVillagerDataFinalized())`,
/// `Zombie`); the zombie's `finalizeSpawn` with
/// `ZombieGroupData(false, true)` runs on it; level event 1026 plays at the zombie.
fn convert_villager_to_zombie_villager(server: &mut beichen_state::ServerState, zombie: i32, villager: i32) -> bool {
    // `MH-105`: close any open merchant screen immediately before the entity converts in place.
    crate::merchant::stop_trading(server, villager);
    // The villager's bed / job site / meeting point go back to the POI
    // manager: the converted body has no villager brain to hold them, and
    // leaving them claimed would lock those beds/workstations forever.
    crate::mobs::villagers::release_all_pois(server, villager);
    // `villager.getOffers().copy()`: `getOffers` builds the level's offers
    // first when none are set (`AbstractVillager`).
    crate::merchant::ensure_offers(server, villager);
    let seed = {
        let Some(e) = server.entity_of(villager) else { return false };
        let EntData::Mob(mob) = &e.data else { return false };
        let MobVariant::Villager { gossips, offers, xp, kind, profession, level, finalized, .. } = &mob.variant
        else {
            return false;
        };
        (
            gossips.copy(),
            offers.copy(),
            *xp,
            kind.clone(),
            profession.clone(),
            *level,
            *finalized,
            e.pos,
            e.level,
        )
    };
    let (gossips, offers, xp, kind, profession, vlevel, finalized, pos, level) = seed;
    // `convertTo(ZOMBIE_VILLAGER, ConversionParams.single(villager, true, true), ..)` (`Zombie`): the
    // shared `ConversionType.SINGLE` / `convertCommon` carry (equipment with drop chances, `canPickUpLoot`, effects,
    // absorption, baby flag, fall distance, ...) runs in `convert_mob_then`; the callback is
    // `Zombie`.
    crate::mobs::convert_mob_then(server, villager, "minecraft:zombie_villager", true, true, 0, move |server, eid| {
        if let Some(e) = server.entity_of_mut(eid)
            && let EntData::Mob(mob) = &mut e.data
            && let MobVariant::ZombieVillager {
                gossips: g,
                offers: o,
                xp: x,
                kind: k,
                profession: p,
                level: l,
                finalized: f,
                ..
            } = &mut mob.variant
        {
            *g = gossips;
            *o = offers;
            *x = xp;
            *k = kind;
            *p = profession;
            *l = vlevel;
            // `Zombie`: the flag travels with the villager data.
            *f = finalized;
        }
        // `Zombie.finalizeSpawn(level, difficulty, CONVERSION, new
        // Zombie.ZombieGroupData(false, true))` (`Zombie`).
        let block = BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
        let difficulty = crate::spawning::difficulty_instance(server, level, block);
        // Unsynced: `convert_mob_then` resends everything `finish` changed.
        crate::spawning::finalize_spawn_unsynced(
            server,
            eid,
            &difficulty,
            Some(crate::spawning::GroupData {
                zombie_baby: false,
                zombie_can_spawn_jockey: true,
                ageable_group_size: 0,
                llama_variant: None,
                spider_effect: None,
                tropical_variant: None,
                axolotl_variants: None,
            }),
            "conversion",
        );
    });
    if !server.entity_of(villager).is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:zombie_villager")) {
        return false;
    }
    // `level.levelEvent(null, 1026, this.blockPosition(), 0)` at
    // the zombie. The port has no silent flag, so the event always plays.
    if let Some((zlevel, zpos)) = server.entity_of(zombie).map(|z| (z.level, z.pos)) {
        let zblock = BlockPos::new(zpos.x.floor() as i32, zpos.y.floor() as i32, zpos.z.floor() as i32);
        server.broadcast_level_event_at(zlevel, 1026, zblock, 0);
    }
    true
}

/// `Level.hasNearbyAlivePlayer(x, y, z, distance)` (`ServerLevel`):
/// any non-spectator, alive player within `distance` of the point.
pub fn has_nearby_alive_player(
    server: &beichen_state::ServerState,
    level: beichen_world::LevelId,
    pos: Vec3,
    distance: f64,
) -> bool {
    let d2 = distance * distance;
    server.players().players.values().any(|p| {
        p.level == level
            && !p.dead
            && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
            && (p.pos.x - pos.x).powi(2) + (p.pos.y - pos.y).powi(2) + (p.pos.z - pos.z).powi(2)
                < d2
    })
}
