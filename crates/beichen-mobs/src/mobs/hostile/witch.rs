//! Witch — `witch` (`Witch`).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`. This file
//! holds `register_goals` (`Witch.registerGoals`), the drink state machine
//! (`Witch.aiStep`'s potion-dispenser pass) and the thrown-potion attack
//! (`Witch.performRangedAttack`).
//!
//! Documented omissions:
//! - `Raider.registerGoals`'s patrol goal (`PatrollingMonster
//!   .LongDistancePatrolGoal`, `PatrollingMonster`) is not
//!   registered: `Witch` is a `Raider`, not a `PatrollingMonster`. The raid
//!   goals (`ObtainRaidLeaderBannerGoal`, `PathfindToRaidGoal`,
//!   `RaiderMoveThroughVillageGoal`, `RaiderCelebration`) are registered from
//!   `super.registerGoals()`; the `NearestHealableRaiderTargetGoal` half of
//!   `Witch.registerGoals` (`Witch`) is registered at target priority 2.
//! - `applyRaidBuffs`, `canBeLeader` (`Witch`) are raid hooks.
//! - The `SPEED_MODIFIER_DRINKING` (`-0.25` ADD_VALUE, `Witch`)
//!   transient modifier is not applied; the port's attribute modifier set is
//!   player-driven only.
//! - `handleEntityEvent(15)`'s particle burst is client-side.

use mc_ai::goals::{
    FloatGoal, HurtByTargetGoal, LookAtPlayerGoal, NearestAttackableWitchTargetGoal,
    NearestHealableRaiderTargetGoal, ObtainRaidLeaderBannerGoal, PathfindToRaidGoal,
    RaiderCelebration, RaiderMoveThroughVillageGoal, RandomLookAroundGoal, RangedAttackGoal,
    RangedKind, TargetKind, WaterAvoidingRandomStrollGoal, is_raider_type,
};
use mc_data::math::Vec3;
use mc_protocol::item::ItemStack;

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::{EntData, ThrowableKind};
use crate::entities::{self, broadcast_sound};
use beichen_gameplay_world::WorldOps as _;
use beichen_state::misc_state::SoundSource;

/// `Witch.registerGoals` (`Witch`); the `super.registerGoals()`
/// call is `Raider.registerGoals` (`Raider`) — the same raid goal
/// set the illager family registers.
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    // `Raider.registerGoals` (`Raider`).
    goals.add_goal(1, Box::new(ObtainRaidLeaderBannerGoal::new()));
    goals.add_goal(3, Box::new(PathfindToRaidGoal::new()));
    goals.add_goal(4, Box::new(RaiderMoveThroughVillageGoal::new(1.0499999523162842, 1)));
    goals.add_goal(5, Box::new(RaiderCelebration::new()));
    goals.add_goal(1, Box::new(FloatGoal::new()));
    // `new RangedAttackGoal(this, 1.0, 60, 10.0F)` + the stroll at priority 2.
    // `Witch.performRangedAttack` throws a potion (`Witch`).
    goals.add_goal(
        2,
        Box::new(RangedAttackGoal::new(RangedKind::Potion, 1.0, 60, 10.0)),
    );
    goals.add_goal(2, Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 0.001)));
    goals.add_goal(3, Box::new(LookAtPlayerGoal::new(8.0)));
    goals.add_goal(3, Box::new(RandomLookAroundGoal::new()));
    // `HurtByTargetGoal(this, Raider.class)` (`Witch`) — the
    // `Raider` ignore list (`Witch`).
    targets.add_goal(1, Box::new(HurtByTargetGoal::new(crate::mobs::illager::raider_type_ids())));
    // `this.healRaidersGoal` (`Witch`) at priority 2.
    targets.add_goal(2, Box::new(NearestHealableRaiderTargetGoal::new()));
    // `new NearestAttackableWitchTargetGoal<>(this, Player.class, 10, true,
    // false, null)` (`Witch`) at priority 3.
    targets.add_goal(
        3,
        Box::new(NearestAttackableWitchTargetGoal::new(
            TargetKind::Player,
            10,
            true,
            false,
        )),
    );
}

/// `Witch.isDrinkingPotion()` (`Witch`).
pub fn is_drinking(mob: &MobData) -> bool {
    matches!(mob.variant, MobVariant::Witch { using_item: true, .. })
}

/// `Witch.aiStep`'s drinking/dispenser pass (`Witch`) — run
/// before the body tick (vanilla's `aiStep` starts with it).
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let mut drink_sound = None;
    let mut action: Option<WitchAction> = None;
    {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        // `Witch.aiStep`'s heal-cooldown block (`Witch`), which
        // opens the method: `healRaidersGoal.decrementCooldown()`, then
        // `attackPlayersGoal.setCanAttack(cooldown <= 0)`. Both flags live on
        // the body mirror (`PathMob::witch_heal_cooldown` /
        // `witch_can_attack_players`) because `Witch.aiStep` runs before the
        // goal pass and the goal objects are inside the selectors.
        if mob.living.is_dead_or_dying() {
            // `!this.level().isClientSide() && this.isAlive()`.
            return;
        }
        mob.ai.state.witch_heal_cooldown -= 1;
        let cooldown = mob.ai.state.witch_heal_cooldown;
        mob.ai.state.witch_can_attack_players = cooldown <= 0;
        // `Witch.aiStep`'s dispenser-pass rolls are `this.random`
        // (`Witch`) — the witch's own `Entity.random` stream
        // (split borrow: `e.random` beside `e.data`).
        let rng = &mut e.random;
        let (using_item, using_time) = match &mob.variant {
            MobVariant::Witch { using_item, using_time, .. } => (*using_item, *using_time),
            _ => return,
        };
        if using_item {
            // `if (this.usingTime-- <= 0) { setUsingItem(false); … apply the
            //  potion contents; gameEvent(DRINK); }`.
            let new_time = using_time - 1;
            if new_time <= 0 {
                if let MobVariant::Witch { using_item, using_time, .. } = &mut mob.variant {
                    *using_item = false;
                    *using_time = 0;
                }
                // The mainhand potion's contents apply as instant effects
                // (`PotionContents.forEachEffect`); only the dispenser's
                // instant potions are reachable here.
                let stack = mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].clone();
                mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = empty_stack();
                action = Some(WitchAction::Drink(stack));
            } else if let MobVariant::Witch { using_time, .. } = &mut mob.variant {
                *using_time = new_time;
            }
        } else {
            // `PotionDispenser` selection (`Witch`).
            let in_water = mob.ai.state.in_water;
            let on_fire = e.remaining_fire_ticks > 0;
            let last_fire = mob.ai.state.is_on_fire;
            let health = mob.living.health;
            let max_health = mob.living.max_health();
            if rng.next_f32() < 0.15 && in_water && !has_effect(mob, "minecraft:water_breathing") {
                action = Some(WitchAction::DrinkPotion("minecraft:water_breathing"));
            } else if rng.next_f32() < 0.15
                && (on_fire || last_fire)
                && !has_effect(mob, "minecraft:fire_resistance")
            {
                action = Some(WitchAction::DrinkPotion("minecraft:fire_resistance"));
            } else if rng.next_f32() < 0.05 && health < max_health {
                action = Some(WitchAction::DrinkPotion("minecraft:healing"));
            } else if rng.next_f32() < 0.5
                && mob
                    .ai
                    .state
                    .target
                    .as_ref()
                    .map(|t| {
                        let dx = t.pos.x - mob.ai.state.pos.x;
                        let dy = t.pos.y - mob.ai.state.pos.y;
                        let dz = t.pos.z - mob.ai.state.pos.z;
                        dx * dx + dy * dy + dz * dz > 121.0
                    })
                    .unwrap_or(false)
                && !has_effect(mob, "minecraft:speed")
            {
                action = Some(WitchAction::DrinkPotion("minecraft:swiftness"));
            }
        }
    }
    match action {
        Some(WitchAction::Drink(stack)) => {
            apply_potion_contents(server, eid, &stack);
            // `this.gameEvent(GameEvent.DRINK)` (`Witch`) after the
            // potion's effects were applied — `Entity.gameEvent(event)` posts
            // at the entity position with the witch as source
            // (`Entity`).
            let (pos, level) = {
                let Some(e) = server.entity_of(eid) else { return };
                (e.feet_pos(), e.level)
            };
            use beichen_world::LevelAccess as _;
            server.level_ctx(level).game_event(
                beichen_world::game_event::GameEvent::DRINK,
                pos,
                beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
            );
        }
        Some(WitchAction::DrinkPotion(name)) => {
            let (pos, level) = {
                let Some(e) = server.entity_of(eid) else { return };
                (e.feet_pos(), e.level)
            };
            // `Witch` — `0.8F + this.random.nextFloat() * 0.4F`, the
            // witch's own `Entity.random` stream (next draw after the
            // selection rolls above).
            let pitch = 0.8
                + server
                    .entity_random(eid)
                    .map(|rng| rng.next_f32() * 0.4)
                    .unwrap_or(0.2);
            let stack = potion_stack("minecraft:potion", name);
            if let Some(e) = server.entity_of_mut(eid) {
                let EntData::Mob(mob) = &mut e.data else { return };
                mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = stack;
                if let MobVariant::Witch { using_item, using_time, .. } = &mut mob.variant {
                    *using_item = true;
                    // `getUseDuration` for `Items.POTION` = 32
                    // (`PotionItem.getUseDuration` → `Item.getUseDuration`).
                    *using_time = 32;
                }
            }
            let silent = server.entity_of(eid).map(|e| e.silent).unwrap_or(false);
            if !silent {
                drink_sound = Some((level, pos, pitch));
            }
        }
        None => {}
    }
    if let Some((level, pos, pitch)) = drink_sound {
        broadcast_sound(server, level, "minecraft:entity.witch.drink", pos, SoundSource::Hostile, 1.0, pitch);
    }
}

enum WitchAction {
    /// `gameEvent(DRINK)` after the potion's effects were applied.
    Drink(ItemStack),
    /// Start drinking `name`.
    DrinkPotion(&'static str),
}

/// `ItemStack.EMPTY` for the store (`count 0`).
fn empty_stack() -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::AIR,
        count: 0,
        patch: Default::default(),
    }
}

fn has_effect(mob: &MobData, name: &str) -> bool {
    mob.living
        .effects
        .contains_key(&beichen_combat::health::effect_id(name))
}

/// `PotionContents.forEachEffect(this::addEffect, durationScale)`
/// (`Witch`) — the drink resolves through the shared potion
/// contents resolver; instant effects land through `apply_instant_mob`.
fn apply_potion_contents(server: &mut beichen_state::ServerState, eid: i32, stack: &ItemStack) {
    let ci = beichen_gameplay_world::items::consumables_parse(stack);
    let Some(contents) = &ci.potion_contents else {
        return;
    };
    for inst in mc_rules::consumables::potion_contents_effects(contents) {
        let Some(def) = mc_rules::effects::MobEffect::from_id(inst.effect) else {
            continue;
        };
        // `MobEffect.applyEffectTick` for instant effects resolves immediately
        // (`LivingEntity.addEffect` → `onEffectStarted`).
        if def.is_instantaneous() {
            let outcome = mc_rules::effects::apply_instantenous_effect(
                def,
                inst.amplifier,
                1.0,
                false,
                false,
            );
            crate::mobs::apply_instant_mob(server, eid, outcome, None);
        } else {
            crate::mobs::apply_effect_mob(server, eid, inst);
        }
    }
}

/// `PotionContents.createItemStack(Items.SPLASH_POTION, potion)` for the
/// wire/entity stack (`Witch`).
pub fn potion_stack(item: &str, potion: &str) -> ItemStack {
    let mut patch = mc_protocol::item::DataComponentPatch::default();
    if let Some(id) = mc_data::registry::protocol_id("minecraft:potion", potion) {
        patch.set(mc_data::components::POTION_CONTENTS,
            mc_protocol::item::DataComponent::PotionContents(
                mc_protocol::item::PotionContents {
                    potion: Some(id),
                    custom_color: None,
                    custom_effects: Vec::new(),
                    custom_name: None,
                },
            ),
        );
    }
    ItemStack {
        item: mc_data::item::Item::from_name(item).unwrap_or(mc_data::item::Item::AIR),
        count: 1,
        patch,
    }
}

/// `ThrowableItemProjectile(type, owner, level, stack)`'s spawn height: `owner.getEyeY() - 0.10000000149011612`
/// (`ThrowableItemProjectile`), at the owner's x/z.
const THROWN_SPAWN_EYE_OFFSET: f64 = 0.10000000149011612;

/// Half of a thrown potion's 0.25 box. The store keeps the physics centre, so the feet-convention spawn point is raised
/// by this before `spawn_entity_built` (the same convention as the arrow's `+ 0.25` in `mobs::shoot_arrow`).
const THROWN_HALF_HEIGHT: f64 = 0.125;

/// `Player` standing eye height (`Player.getEyeHeight`, `1.62F`).
const PLAYER_EYE_HEIGHT: f32 = 1.62;

/// The target facts `Witch.performRangedAttack` reads (`Witch`).
pub struct ThrowTarget {
    /// `target.getX()/getY()/getZ()` (the feet) and `target.getDeltaMovement()`.
    pub pos: Vec3,
    pub delta: Vec3,
    /// `target.getEyeY()`.
    pub eye_y: f64,
    /// `target.getHealth()`.
    pub health: f32,
    /// `target instanceof Raider`.
    pub is_raider: bool,
    /// `target.hasEffect(SLOWNESS | POISON | WEAKNESS)`.
    pub has_slowness: bool,
    pub has_poison: bool,
    pub has_weakness: bool,
}

/// `Witch.performRangedAttack` before the projectile is built: the potion choice (`Witch`) and the aim
/// (`Witch`).
pub struct ThrowPlan {
    pub potion: &'static str,
    /// `this.setTarget(null)` (`Witch`): the target was a `Raider`.
    pub clears_target: bool,
    /// Projectile construction point, feet convention: `(this.getX(), this.getEyeY() - 0.1, this.getZ())`.
    pub spawn: Vec3,
    pub xd: f64,
    pub yd: f64,
    pub zd: f64,
    pub dist: f64,
    /// `dist <= 2.0 ? 0.45F : 0.75F` (`Witch`).
    pub pow: f32,
}

/// `Witch.performRangedAttack` (`Witch`) without the world writes. `witch_feet` is the witch's
/// `getX()/getY()/getZ()`, `witch_eye_y` its `getEyeY()`. `weakness_roll` is the witch's `nextFloat()`, called only
/// when the weakness branch is reached (`Witch`, short-circuit order kept).
pub fn plan_throw(
    witch_feet: Vec3,
    witch_eye_y: f64,
    target: &ThrowTarget,
    weakness_roll: impl FnOnce() -> f32,
) -> ThrowPlan {
    let xd = target.pos.x + target.delta.x - witch_feet.x;
    // `double yd = target.getEyeY() - 1.100000023841858 - this.getY()` (`Witch`): the witch's FEET.
    let yd = target.eye_y - 1.100000023841858 - witch_feet.y;
    let zd = target.pos.z + target.delta.z - witch_feet.z;
    let dist = (xd * xd + zd * zd).sqrt();
    // `Holder<Potion> potion = Potions.HARMING` and the branch order of `Witch`.
    let potion = if target.is_raider {
        if target.health <= 4.0 {
            "minecraft:healing"
        } else {
            "minecraft:regeneration"
        }
    } else if dist >= 8.0 && !target.has_slowness {
        "minecraft:slowness"
    } else if target.health >= 8.0 && !target.has_poison {
        "minecraft:poison"
    } else if dist <= 3.0 && !target.has_weakness && weakness_roll() < 0.25 {
        "minecraft:weakness"
    } else {
        "minecraft:harming"
    };
    ThrowPlan {
        potion,
        clears_target: target.is_raider,
        spawn: Vec3::new(
            witch_feet.x,
            witch_eye_y - THROWN_SPAWN_EYE_OFFSET,
            witch_feet.z,
        ),
        xd,
        yd,
        zd,
        dist,
        pow: if dist <= 2.0 { 0.45 } else { 0.75 },
    }
}

/// `Witch.performRangedAttack` (`Witch`): potion selection by
/// target distance/health/effects, `Projectile.spawnProjectileUsingShoot`
/// with `pow = dist <= 2.0 ? 0.45 : 0.75`, uncertainty
/// `this.rangedAttackUncertainty(serverLevel)` (`Witch`: 8.0),
/// then the throw sound.
pub fn throw_potion(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    // `if (this.isDrinkingPotion()) return;` (`Witch`).
    let (feet, eye_y, drinking, level) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        // `getEyeY()` = `getY() + getEyeHeight()`: the type's `eyeHeight(...)` (`EntityTypes`, witch 1.62).
        let feet = e.feet_pos();
        (feet, feet.y + mob.eye_height() as f64, is_drinking(mob), e.level)
    };
    if drinking {
        return;
    }
    // The target may be a PLAYER (outside the entity store) or a store mob. `Witch.performRangedAttack` reads
    // `getX/getY/getZ`, `getDeltaMovement`, `getEyeY`, `getHealth` and `instanceof Raider`, which a `ServerPlayer`
    // answers too; a witch targeting a player throws at it (the UHC case).
    let Some(t) = target_view(server, target) else {
        return;
    };
    let Some(rng) = server.entity_random(eid) else {
        return;
    };
    let plan = plan_throw(feet, eye_y, &t, || rng.next_f32());
    if plan.clears_target {
        crate::mobs::set_mob_target(server, eid, None);
    }
    let stack = potion_stack("minecraft:splash_potion", plan.potion);
    // `Projectile.spawnProjectileUsingShoot(..., this.rangedAttackUncertainty(serverLevel))` makes the witch the
    // projectile's owner (the splash's `getOwner()` and hurt attribution); the spread draws come from the projectile's
    // own stream (`Projectile.getMovementToShoot`, `Projectile`), which `spawn_entity_built` supplies.
    let uncertainty = crate::mobs::ranged_attack_uncertainty(server, "minecraft:witch");
    let center = Vec3::new(
        plan.spawn.x,
        plan.spawn.y + THROWN_HALF_HEIGHT,
        plan.spawn.z,
    );
    entities::spawn_entity_built(server, level, Some(eid), center, |rng| {
        let vel = super_shoot_direction(
            plan.xd,
            plan.yd + plan.dist * 0.2,
            plan.zd,
            plan.pow,
            uncertainty,
            rng,
        );
        let (yaw, pitch) = super_velocity_rotations(vel);
        (
            EntData::Throwable {
                kind: ThrowableKind::ThrownPotion,
                owner: Some(eid),
                life: 0,
                stack,
                accel: 0.0,
            },
            vel,
            yaw,
            pitch,
        )
    });
    let silent = server.entity_of(eid).map(|e| e.silent).unwrap_or(false);
    if !silent {
        // `Witch`: `0.8F + this.random.nextFloat() * 0.4F`, the witch's own stream, at the feet.
        let pitch = 0.8
            + server
                .entity_random(eid)
                .map(|rng| rng.next_f32() * 0.4)
                .unwrap_or(0.2);
        broadcast_sound(server, level, "minecraft:entity.witch.throw", feet, SoundSource::Hostile, 1.0, pitch);
    }
}

/// The target facts for either a player or a store mob (`Witch.performRangedAttack`, `Witch`).
fn target_view(server: &beichen_state::ServerState, target: i32) -> Option<ThrowTarget> {
    if let Some(p) = server.players().players.get(&target) {
        if p.dead {
            return None;
        }
        return Some(ThrowTarget {
            pos: p.pos,
            delta: p.delta,
            eye_y: p.pos.y + PLAYER_EYE_HEIGHT as f64,
            health: p.health,
            is_raider: false,
            has_slowness: target_has_effect(server, target, "minecraft:slowness"),
            has_poison: target_has_effect(server, target, "minecraft:poison"),
            has_weakness: target_has_effect(server, target, "minecraft:weakness"),
        });
    }
    let e = server.entity_of(target)?;
    let EntData::Mob(mob) = &e.data else {
        return None;
    };
    let feet = e.feet_pos();
    Some(ThrowTarget {
        pos: feet,
        delta: e.vel,
        eye_y: feet.y + mob.eye_height() as f64,
        health: mob.living.health,
        is_raider: is_raider_type(mob.type_name()),
        has_slowness: target_has_effect(server, target, "minecraft:slowness"),
        has_poison: target_has_effect(server, target, "minecraft:poison"),
        has_weakness: target_has_effect(server, target, "minecraft:weakness"),
    })
}

fn target_has_effect(server: &beichen_state::ServerState, target: i32, name: &str) -> bool {
    if let Some(p) = server.players().players.get(&target) {
        return p
            .effects
            .contains_key(&beichen_combat::health::effect_id(name));
    }
    server
        .entity_of(target)
        .map(|e| match &e.data {
            EntData::Mob(m) => m
                .living
                .effects
                .contains_key(&beichen_combat::health::effect_id(name)),
            _ => false,
        })
        .unwrap_or(false)
}

/// The parent module's private helpers (`mobs::shoot_direction` /
/// `velocity_rotations`), reachable from this child module.
fn super_shoot_direction(
    xd: f64,
    yd: f64,
    zd: f64,
    pow: f32,
    uncertainty: f32,
    rng: &mut impl rand::Rng,
) -> Vec3 {
    crate::mobs::shoot_direction(xd, yd, zd, pow, uncertainty, rng)
}

fn super_velocity_rotations(vel: Vec3) -> (f32, f32) {
    crate::mobs::velocity_rotations(vel)
}
