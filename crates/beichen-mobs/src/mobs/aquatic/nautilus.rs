//! Nautilus family — `AbstractNautilus`, `Nautilus`,
//! `ZombieNautilus`, `NautilusAi`, `ZombieNautilusAi`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! Modelled:
//! - `AbstractNautilus.mobInteract`: a baby falls through to
//!   `Animal`; an untamed nautilus eats `#minecraft:nautilus_taming_items` (1/3
//!   `tryToTame` roll) and a tamed one eats `#minecraft:nautilus_food`
//!   while hurt (`feed`, +2 health); any other tamed non-food item is
//!   `itemStack.interactLivingEntity` (PASS here) and an empty hand rides
//!   (`doPlayerRide`); sneaking opens the saddle and armor menu
//!   (`open_custom_inventory`, `AbstractNautilus.openCustomInventoryScreen`).
//!   `isFood` is the taming set while untamed and the food set once
//!   tamed.
//! - `NautilusAi.getActivities` (`NautilusAi`): the core panic, the
//!   idle love/temptation/attack/stroll set, and the fight `ChargeAttack`
//!   (`ChargeAttackGoal`); `ZombieNautilusAi` drops the breeding pair and
//!   speeds temptation to 0.9 / charge to 0.5 (`ZombieNautilusAi`).
//! - `NautilusAi.findNearestValidAttackTarget`: in water, adult,
//!   untamed, not breeding; angered entities first, then a random hostile in
//!   `#minecraft:nautilus_hostiles` behind the 2400..3600-tick cooldown.
//! - `Nautilus.handleAirSupply` (`Nautilus`): out of water the air
//!   supply drains and `dryOut` damage lands every 20 ticks; `getMaxAirSupply`
//!   is 300.
//! - `CountDownCooldownTicks(ATTACK_TARGET_COOLDOWN)` (CORE,
//!   `NautilusAi`/`ZombieNautilusAi`): the Brain memory counts down
//!   one per brain tick and is erased at zero; the variant field is
//!   mirrored to/from the Brain memory by `living.rs`'s save arms.
//!
//! Documented omissions:
//! - `causeExtraKnockback` on the charge (`ChargeAttack`) is not in
//!   the port's mob damage path.
//! - The bucket-food remainder (`water_bucket`) is not modelled.
//! - The goal-runtime target finder does not yet gate on or re-sample
//!   `ATTACK_TARGET_COOLDOWN` (`NautilusAi.findNearestValidAttackTarget`);
//!   the cooldown itself ticks and persists (above).

use mc_ai::goals::{
    attack_target_conditions, BreedGoal, ChargeAttackGoal, HurtByTargetGoal, LookAtPlayerGoal,
    NearestAttackableTargetGoal, PanicGoal, RandomLookAroundGoal, RandomStrollGoal, TargetKind, TemptGoal,
};
use mc_data::math::Vec3;
use mc_data::item::Item;
use beichen_world::LevelAccess as _;

use beichen_player::entity::living::{MobData, MobVariant, SLOT_SADDLE};
use beichen_player::entity::store::EntData;
use beichen_gameplay_world::WorldOps as _;
use beichen_state::misc_state::SoundSource;

/// `AbstractNautilus.getMaxAirSupply` (`Nautilus`).
const MAX_AIR_SUPPLY: i32 = 300;

/// `NautilusAi.SPEED_MULTIPLIER_WHEN_TEMPTED` and the zombie 0.9
/// (`ZombieNautilusAi`).
fn tempted_speed(zombie: bool) -> f64 {
    if zombie { 0.9 } else { 1.3 }
}

/// `NautilusAi.SPEED_WHEN_ATTACKING` 0.6 / `ZombieNautilusAi` 0.5.
fn attack_speed(zombie: bool) -> f64 {
    if zombie { 0.5 } else { 0.6 }
}

/// `NautilusAi.getTemptations`: `ItemTags.NAUTILUS_FOOD`.
fn nautilus_food(item: Item) -> bool {
    mc_data::tags::item_contains("minecraft:nautilus_food", item.0)
}

/// The goal set of the `NautilusAi`/`ZombieNautilusAi` activities on the goal
/// runtime: panic (core), then love/temptation/attack/stroll (idle) plus the
/// fight `ChargeAttack`.
pub fn register_goals(mob: &mut MobData) {
    let zombie = matches!(mob.variant, MobVariant::ZombieNautilus { .. });
    let goals = &mut mob.ai.goals;
    // `initCoreActivity`'s `AnimalPanic(1.6F)` (`NautilusAi`).
    goals.add_goal(0, Box::new(PanicGoal::new(1.6)));
    if !zombie {
        // `initIdleActivity` 1: `AnimalMakeLove(NAUTILUS, 0.4F, 2)`.
        goals.add_goal(2, Box::new(BreedGoal::new(0.4)));
    }
    // `initIdleActivity` 2: `FollowTemptation` at the family speed, stop
    // distance 2.5 (baby) / 3.5 (`ZombieNautilusAi`).
    goals.add_goal(3, Box::new(TemptGoal::with_stop_distance(tempted_speed(zombie), nautilus_food, false, 3.5)));
    // `RandomStroll.swim(1.0F)` (`ZombieNautilusAi`).
    goals.add_goal(4, Box::new(RandomStrollGoal::new(1.0, RandomStrollGoal::DEFAULT_INTERVAL, true)));
    goals.add_goal(5, Box::new(LookAtPlayerGoal::new(8.0)));
    goals.add_goal(6, Box::new(RandomLookAroundGoal::new()));
    // `initIdleActivity` 3: `StartAttacking.create(NautilusAi::findNearestValidAttackTarget)`
    // : in water, adult; the closest `#minecraft:nautilus_hostiles`
    // (pufferfish). The fight activity's `ChargeAttack`.
    let targets = &mut mob.ai.targets;
    targets.add_goal(1, Box::new(HurtByTargetGoal::new(Vec::new())));
    targets.add_goal(
        2,
        Box::new(
            NearestAttackableTargetGoal::with_interval(TargetKind::Any, 10, true, false)
                .with_selector(|e| mc_data::tags::contains("minecraft:entity_type", "nautilus_hostiles", e.type_id))
                .with_mob_selector(|_target, mob| mob.age >= 0),
        ),
    );
    goals.add_goal(1, Box::new(ChargeAttackGoal::new(attack_speed(zombie), if zombie {
        "minecraft:entity.zombie_nautilus.dash"
    } else {
        "minecraft:entity.nautilus.dash"
    })));
}

/// `AbstractNautilus.isFood`: the taming set while untamed, the food
/// set once tamed.
fn is_food(tame: bool, item: Item) -> bool {
    if tame {
        mc_data::tags::item_contains("minecraft:nautilus_food", item.0)
    } else {
        mc_data::tags::item_contains("minecraft:nautilus_taming_items", item.0)
    }
}

/// `AbstractNautilus.openCustomInventoryScreen` (`AbstractNautilus`): a tame
/// nautilus opens its saddle and armor menu when it has no rider, or the player is its rider
/// (`!isVehicle() || hasPassenger(player)`). `Player.openNautilusInventory` then
/// (`ServerPlayer.openNautilusInventory`) sends the mount-screen packet, and the menu's slots
/// are the nautilus's `SADDLE` and `BODY` equipment. The nautilus has no storage: its
/// `getInventoryColumns` is 0 (`AbstractNautilus`), so nothing else persists.
pub fn open_custom_inventory(server: &mut beichen_state::ServerState, player_id: i32, eid: i32) {
    let tame = server.entity_of(eid).is_some_and(|e| {
        matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Nautilus { tame: true, .. }))
    });
    if !tame {
        return;
    }
    let Some(e) = server.entity_of(eid) else { return };
    let is_vehicle = !e.passengers.is_empty();
    if is_vehicle && !e.passengers.contains(&player_id) {
        return;
    }
    beichen_gameplay_world::vehicle::interact::open_mount_inventory_menu(server, player_id, eid);
}

/// `AbstractNautilus.mobInteract`.
pub fn mob_interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let Some((tame, baby)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => match &mob.variant {
            MobVariant::Nautilus { tame, .. } => Some((*tame, mob.variant.is_baby() || mob.age < 0)),
            MobVariant::ZombieNautilus { .. } => Some((false, mob.variant.is_baby() || mob.age < 0)),
            _ => None,
        },
        _ => None,
    }) else {
        return false;
    };
    // `if (this.isBaby()) return super.mobInteract(...)` — the vanilla `Animal`
    // path feeds a child; the port has no child feeding for this family.
    if baby {
        return false;
    }
    let sneak = server.players().players.get(&player_id).map(|p| p.input_shift).unwrap_or(false);
    // `isTame() && player.isSecondaryUseActive()` → `openCustomInventoryScreen`, then SUCCESS
    // (`AbstractNautilus`).
    if tame && sneak {
        open_custom_inventory(server, player_id, eid);
        return true;
    }
    let stack = crate::mobs::player_hand_stack(server, player_id, hand as i32)
        .unwrap_or_else(beichen_player::entity::living::empty_stack);
    let food = !stack.is_empty() && is_food(tame, stack.item);
    if !stack.is_empty() {
        // `!isTame() && isFood(itemStack)`: the item is used up and the 1-in-3 taming roll runs, for both
        // families (the zombie nautilus shares the method).
        if !tame && food {
            crate::mobs::interact::consume_food_item(server, player_id, hand);
            let success = server
                .entity_random(eid)
                .map(|rng| rng.next_int(3) == 0)
                .unwrap_or(false);
            if success {
                let owner = server.players().players.get(&player_id).map(|p| p.identity.uuid);
                if let Some(e) = server.entity_of_mut(eid) {
                    if let EntData::Mob(mob) = &mut e.data {
                        if let MobVariant::Nautilus { tame, owner: o, .. } = &mut mob.variant {
                            *tame = true;
                            *o = owner;
                        }
                    }
                }
                crate::entities::broadcast_entity_event(server, eid, mc_data::entity_event::TAMING_SUCCEEDED);
            } else {
                crate::entities::broadcast_entity_event(server, eid, mc_data::entity_event::TAMING_FAILED);
            }
            return true;
        }
        // `isFood(itemStack) && getHealth() < getMaxHealth()` feeds; a full nautilus does not eat.
        let (health, max) = match server.entity_of_mut(eid).map(|e| &mut e.data) {
            Some(EntData::Mob(m)) => (m.living.health, m.living.max_health()),
            _ => (0.0, 0.0),
        };
        if food && health < max {
            crate::mobs::heal_mob(server, eid, 2.0);
            crate::mobs::interact::consume_food_item(server, player_id, hand);
            return true;
        }
        // `itemStack.interactLivingEntity` (a saddle/nautilus armour item) is not modelled for this family; vanilla falls
        // through to the ride check below.
    }
    // `isTame() && !isSecondaryUseActive() && !isFood(itemStack)` rides; otherwise `super.mobInteract`.
    if tame && !food {
        return beichen_gameplay_world::passengers::mount(server, player_id, eid);
    }
    false
}

/// `Nautilus.handleAirSupply` (`Nautilus`) over
/// `AbstractNautilus.getMaxAirSupply`: in water the supply refills
/// to 300; out of water it drains one per tick and every 20 drained ticks the
/// nautilus takes 2 `dry_out` damage.
pub fn air_supply_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((in_water, dead)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => Some((mob.ai.state.in_water, mob.living.dead)),
        _ => None,
    }) else {
        return;
    };
    if dead {
        return;
    }
    let mut hurt = false;
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if in_water {
                mob.living.air_supply = MAX_AIR_SUPPLY;
            } else {
                mob.living.air_supply -= 1;
                if mob.living.air_supply <= -20 {
                    mob.living.air_supply = 0;
                    hurt = true;
                }
            }
        }
    }
    if hurt {
        let src = beichen_combat::health::mk_simple_source("minecraft:dry_out");
        crate::mobs::hurt_mob(server, eid, &src, 2.0, None);
    }
}

/// `AbstractNautilus.isSaddled` — the SADDLE equipment slot.
pub fn is_saddled(server: &beichen_state::ServerState, eid: i32) -> bool {
    server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(mob) => Some(!mob.living.equipment[SLOT_SADDLE].is_empty()),
            _ => None,
        })
        .unwrap_or(false)
}

/// `AbstractNautilus.DASH_COOLDOWN_TICKS` (`AbstractNautilus`).
const DASH_COOLDOWN_TICKS: i32 = 40;
/// The `dashCooldown < 35` cut-off of `AbstractNautilus.tick`.
const DASH_ENDS_BELOW_COOLDOWN: i32 = 35;

/// The nautilus-family mount (`AbstractNautilus` / `ZombieNautilus`).
pub fn is_nautilus_family(server: &beichen_state::ServerState, eid: i32) -> bool {
    matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Nautilus { .. } | MobVariant::ZombieNautilus { .. })
    )
}

/// `AbstractNautilus.getControllingPassenger`: saddled, and the
/// first passenger is a player.
pub fn controlling_player(server: &beichen_state::ServerState, eid: i32) -> Option<i32> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    if mob.living.equipment[SLOT_SADDLE].is_empty() {
        return None;
    }
    let first = e.passengers.first().copied()?;
    server.players().players.get(&first).map(|p| p.eid)
}

/// `AbstractNautilus.tickRidden` rotation half: the body turns
/// towards the controller by `0.5` of the wrapped yaw difference and pitches at
/// half the controller's. The jump execution (`executeRidersJump`) runs only
/// on the controlling client (`isLocalInstanceAuthoritative`), and the motion
/// arrives via `ServerboundMoveVehicle`, so the server zeroes the velocity like
/// the other rod-steered mobs (`steer::travel_rodden`). Returns `true` when a
/// controlling player exists.
pub fn travel_rodden(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let Some(player) = controlling_player(server, eid) else {
        return false;
    };
    let (ctl_y, ctl_x) = server
        .players().players
        .get(&player)
        .map(|p| (p.y_rot, p.x_rot))
        .unwrap_or((0.0, 0.0));
    let pending_impulse = server
        .players()
        .tracker
        .tracked
        .get(&eid)
        .is_some_and(|t| t.needs_sync);
    let Some(e) = server.entity_of_mut(eid) else { return true };
    let diff = mc_ai::mth::wrap_degrees(ctl_y - e.y_rot);
    e.y_rot += diff * 0.5;
    e.x_rot = ctl_x * 0.5;
    if !pending_impulse {
        e.vel = Vec3::ZERO;
    }
    true
}

/// `AbstractNautilus.setDashing`. The synched write runs
/// `onSyncedDataUpdated(DASH)` on the server as well (`SynchedEntityData.set`,
/// ), which arms the 40-tick cooldown (the `firstTick` guard
/// is never true for a mounted nautilus). The metadata is pushed on change.
fn set_dashing(server: &mut beichen_state::ServerState, eid: i32, dashing: bool) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let dash = match &mut mob.variant {
        MobVariant::Nautilus { dash, .. } | MobVariant::ZombieNautilus { dash, .. } => dash,
        _ => return,
    };
    if dash.dashing == dashing {
        return;
    }
    dash.dashing = dashing;
    if dash.cooldown == 0 {
        dash.cooldown = DASH_COOLDOWN_TICKS;
    }
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        20,
        mc_protocol::metadata::EntityDataValue::Boolean(dashing),
    ));
}

/// `AbstractNautilus.getDashSound` / `getDashReadySound` (`Nautilus`,
/// `ZombieNautilus`): the on-land variant unless the body is in water.
fn dash_sound(server: &beichen_state::ServerState, eid: i32, ready: bool) -> &'static str {
    let Some(e) = server.entity_of(eid) else { return "" };
    let EntData::Mob(mob) = &e.data else { return "" };
    let zombie = matches!(mob.variant, MobVariant::ZombieNautilus { .. });
    let water = mob.ai.state.in_water;
    match (zombie, water, ready) {
        (false, true, false) => "minecraft:entity.nautilus.dash",
        (false, false, false) => "minecraft:entity.nautilus.dash_land",
        (false, true, true) => "minecraft:entity.nautilus.dash_ready",
        (false, false, true) => "minecraft:entity.nautilus.dash_ready_land",
        (true, true, false) => "minecraft:entity.zombie_nautilus.dash",
        (true, false, false) => "minecraft:entity.zombie_nautilus.dash_land",
        (true, true, true) => "minecraft:entity.zombie_nautilus.dash_ready",
        (true, false, true) => "minecraft:entity.zombie_nautilus.dash_ready_land",
    }
}

/// `AbstractNautilus.handleStartJump`: the dash sound, the
/// `ENTITY_ACTION` game event, and `setDashing(true)`. Dispatched from the
/// `START_RIDING_JUMP` packet for a saddled nautilus (`PlayerRideableJumping.canJump`).
pub fn handle_start_jump(server: &mut beichen_state::ServerState, eid: i32) {
    let sound = dash_sound(server, eid, false);
    let Some((level, pos)) = server.entity_of(eid).map(|e| (e.level, e.pos)) else { return };
    let volume = crate::mobs::mob_sound_volume(server, eid);
    let pitch = crate::mobs::voice_pitch(server, eid);
    crate::entities::broadcast_sound(server, level, sound, pos, SoundSource::Neutral, volume, pitch);
    server.level_ctx(level).game_event(
        beichen_world::game_event::GameEvent::ENTITY_ACTION,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
    );
    set_dashing(server, eid, true);
}

/// `CountDownCooldownTicks(ATTACK_TARGET_COOLDOWN)` (CORE,
/// `NautilusAi`/`ZombieNautilusAi`): decrement the held cooldown by
/// one per entity tick and erase it when it reaches zero. The brain
/// does not tick without AI or after death, so neither does this.
fn attack_target_cooldown_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    if mob.no_ai || mob.living.dead {
        return;
    }
    let cooldown = match &mut mob.variant {
        MobVariant::Nautilus { attack_target_cooldown, .. }
        | MobVariant::ZombieNautilus { attack_target_cooldown, .. } => attack_target_cooldown,
        _ => return,
    };
    *cooldown = cooldown.map(|v| v - 1).filter(|v| *v > 0);
}

/// `AbstractNautilus.tick`'s dash block: a dash ends once the
/// cooldown drops below 35, and the cooldown counts down with the ready sound
/// at zero. The family tick hook also runs the CORE
/// `ATTACK_TARGET_COOLDOWN` countdown (`attack_target_cooldown_tick`).
pub fn dash_tick(server: &mut beichen_state::ServerState, eid: i32) {
    attack_target_cooldown_tick(server, eid);
    let (dashing, cooldown) = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => match &m.variant {
            MobVariant::Nautilus { dash, .. } | MobVariant::ZombieNautilus { dash, .. } => {
                (dash.dashing, dash.cooldown)
            }
            _ => return,
        },
        _ => return,
    };
    if dashing && cooldown < DASH_ENDS_BELOW_COOLDOWN {
        set_dashing(server, eid, false);
    }
    let (cooldown_now, was_counting) = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let dash = match &mut mob.variant {
            MobVariant::Nautilus { dash, .. } | MobVariant::ZombieNautilus { dash, .. } => dash,
            _ => return,
        };
        let was = dash.cooldown;
        if was > 0 {
            dash.cooldown -= 1;
        }
        (dash.cooldown, was > 0)
    };
    // `if (dashCooldown > 0) { dashCooldown--; if (dashCooldown == 0) makeSound(ready) }`.
    if was_counting && cooldown_now == 0 {
        let ready = dash_sound(server, eid, true);
        crate::mobs::interact::play_mob_sound_default(server, eid, ready);
    }
}

/// `NautilusAi.ATTACK_TARGET_CONDITIONS`, exposed for tests of the
/// family's targeting.
pub fn target_conditions() -> mc_ai::targeting::TargetingConditions {
    attack_target_conditions()
}
