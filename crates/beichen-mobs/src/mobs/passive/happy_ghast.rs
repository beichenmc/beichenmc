//! Happy ghast — `HappyGhast`
//! and `HappyGhastAi`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! Brain/goal split (`HappyGhast`):
//! - an adult runs goals: [`FloatGoal`] (off while still, `HappyGhastFloatGoal`,
//!   `HappyGhast`), `TemptGoal.ForNonPathfinders` with the
//!   `!isWearingBodyArmor() && !isBaby()` item split and
//!   `Ghast.RandomFloatAroundGoal(16)`, steered by the `GhastMoveControl`
//!   with `shouldBeStopped = isOnStillTimeout`;
//! - a baby runs the `HappyGhastAi` brain (`HappyGhastAi`):
//!   CORE (swim, panic, look/move sinks, temptation cooldown), IDLE (follow the
//!   tempting player, the player and the adult; fly-stroll) and PANIC, steered
//!   by a `FlyingMoveControl(180, true)` (`babyGhastSetup`).
//!
//! Vanilla swaps the two at the baby/adult boundary (`ageBoundaryReached`,
//! ). The port has no age-boundary hook, so [`pre_tick`] reconciles
//! the setup against `mob.age` every tick (the same setup, applied at most one
//! tick late).
//!
//! Still timeout: a rider standing on the body, or the
//! `still_timeout` countdown, holds it still ([`is_on_still_timeout`]); the
//! move control and the float goal read it through `PathMob::stays_still`.
//!
//! Riding: `getControllingPassenger` is a player when the body
//! wears a harness and is not on still timeout; `tickRidden` turns
//! the body towards the controller. `getRiddenInput` is the
//! client-simulated input (players are client-authoritative, as for the
//! strider), so the server path only applies the rotation and zeroes the
//! velocity like the other rod-steered mobs (`steer::travel_rodden`).
//!
//! Documented omissions:
//! - `setRequiresPrecisePosition` and the still-timeout position
//!   sync packet: no port seam for `ClientboundEntityPositionSync`.
//! - Leashes (`IS_LEASH_HOLDER`, `notifyLeashHolder`).
//! - `continuousHeal`'s `isInClouds()` arm: only precipitation is modelled.

use mc_ai::brain::{
    count_down_cooldown_ticks, look_at_target_sink, move_to_target_sink, set_walk_target_from_look_target,
    Activity, Brain, BehaviorControl, MemoryModuleType, MemoryStatus, RunOne,
};
use mc_ai::brain_animal::{animal_panic, baby_follow, follow_temptation, random_stroll_fly, swim, TemptingSensor};
use mc_ai::brain_sensing::{AdultSensorAnyType, HurtBySensor, NearestLivingEntitySensor, PlayerSensor};
use mc_ai::control::{FlyingMoveControl, GhastMoveControl};
use mc_ai::goals::{FloatGoal, RandomFloatAroundGoal, TemptGoal};
use mc_ai::PathMob;
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};

use beichen_player::entity::living::{MobData, MobVariant, SLOT_BODY};
use beichen_player::entity::store::EntData;
use beichen_gameplay_world::passengers;
use crate::mobs::interact;

/// `HappyGhast.MAX_PASSANGERS` (`HappyGhast`).
const MAX_PASSENGERS: usize = 4;
/// `HappyGhast.STILL_TIMEOUT_ON_LOAD_GRACE_PERIOD` (`HappyGhast`).
const STILL_TIMEOUT_ON_LOAD_GRACE_PERIOD: i32 = 60;
/// `HappyGhast.MAX_STILL_TIMEOUT` (`HappyGhast`).
const MAX_STILL_TIMEOUT: i32 = 10;
/// `HappyGhast.getHappyGhastRestrictionRadius` (`HappyGhast`).
const SMALL_RESTRICTION_RADIUS: i32 = 32;
const LARGE_RESTRICTION_RADIUS: i32 = 64;
/// `Attributes.TEMPT_RANGE` (`HappyGhast.createAttributes`).
const TEMPT_RANGE: f64 = 16.0;

/// `Animal.isFood` / `HappyGhast.isFood` (`HappyGhast`), also the
/// baby's `TemptingSensor.forAnimal` predicate.
fn is_food(item: Item) -> bool {
    mc_data::tags::contains("minecraft:item", "happy_ghast_food", item.0)
}

/// `ItemTags.HAPPY_GHAST_TEMPT_ITEMS` (the adult, unharnessed tempt set).
fn is_tempt_item(item: Item) -> bool {
    mc_data::tags::contains("minecraft:item", "happy_ghast_tempt_items", item.0)
}

/// The adult `TemptGoal` predicate (`HappyGhast.registerGoals`):
/// `!isWearingBodyArmor() && !isBaby() ? HAPPY_GHAST_TEMPT_ITEMS : HAPPY_GHAST_FOOD`.
fn adult_tempt_item(body: &PathMob, item: Item) -> bool {
    if !body.has_body_armour && !body.is_baby {
        is_tempt_item(item)
    } else {
        is_food(item)
    }
}

/// `GhastMoveControl.shouldBeStopped` = `HappyGhast::isOnStillTimeout`
/// (`HappyGhast`), read from the body snapshot.
fn stays_still(body: &PathMob) -> bool {
    body.stays_still
}

fn is_baby(mob: &MobData) -> bool {
    mob.age < 0
}

fn wearing_body_armour(mob: &MobData) -> bool {
    !mob.living.equipment[SLOT_BODY].is_empty()
}

/// `HappyGhast.isOnStillTimeout()` (`HappyGhast`).
pub fn is_on_still_timeout(mob: &MobData) -> bool {
    match mob.variant {
        MobVariant::HappyGhast { stays_still, still_timeout, .. } => stays_still || still_timeout > 0,
        _ => false,
    }
}

fn boxed(b: impl BehaviorControl + 'static) -> Box<dyn BehaviorControl> {
    Box::new(b)
}

/// `HappyGhast.registerGoals` (`HappyGhast`) and the constructor's
/// move-control choice. Runs when the mob is created; [`pre_tick`]
/// reconciles it against the age afterwards.
pub fn register_goals(mob: &mut MobData) {
    if is_baby(mob) {
        baby_setup(mob);
    } else {
        adult_setup(mob);
    }
}

/// `HappyGhast.babyGhastSetup` (`HappyGhast`): the flying move
/// control, the `BabyFlyingPathNavigation` (`createBabyNavigation`,
/// `HappyGhast`: floats, no doors, 48-block paths), no goals, the
/// `HappyGhastAi` brain.
fn baby_setup(mob: &mut MobData) {
    // `setServerStillTimeout(0)` (`HappyGhast`): the baby is not on a still timeout.
    if let MobVariant::HappyGhast { still_timeout, stays_still, .. } = &mut mob.variant {
        *still_timeout = 0;
        *stays_still = false;
    }
    let follow_range = mob.ai.state.follow_range;
    let mut nav = mc_ai::PathNavigation::flying(follow_range);
    nav.set_can_float(true);
    nav.set_can_open_doors(false);
    nav.required_path_length = 48.0;
    mob.ai.navigation = nav;
    mob.ai.controls.ghast_move_control = None;
    mob.ai.controls.flying_move_control = Some(FlyingMoveControl::new(180, true));
    mob.ai.goals = Default::default();
    mob.ai.brain = Some(make_brain());
}

/// `HappyGhast.adultGhastSetup` (`HappyGhast`): the ghast move
/// control steered by the still timeout, the three goals, no brain, and the
/// default `createNavigation` (ground).
fn adult_setup(mob: &mut MobData) {
    let follow_range = mob.ai.state.follow_range;
    mob.ai.navigation = mc_ai::PathNavigation::ground(follow_range);
    mob.ai.brain = None;
    mob.ai.controls.flying_move_control = None;
    mob.ai.controls.ghast_move_control = Some(GhastMoveControl::new(true, Some(stays_still)));
    mob.ai.goals = Default::default();
    mob.ai.goals.add_goal(3, Box::new(FloatGoal::unless_stays_still()));
    mob.ai.goals.add_goal(4, Box::new(TemptGoal::for_non_pathfinders(1.0, adult_tempt_item, false, 7.0)));
    mob.ai.goals.add_goal(5, Box::new(RandomFloatAroundGoal::new(16)));
}

/// `HappyGhastAi.getActivities` (`HappyGhastAi`) with the sensor
/// list of `HappyGhast.BRAIN_PROVIDER` (`HappyGhast`).
fn make_brain() -> Brain {
    let mut brain = Brain::new();
    brain.add_sensor(Box::new(NearestLivingEntitySensor));
    brain.add_sensor(Box::new(HurtBySensor));
    brain.add_sensor(Box::new(TemptingSensor::new(TEMPT_RANGE, is_food)));
    brain.add_sensor(Box::new(AdultSensorAnyType));
    brain.add_sensor(Box::new(PlayerSensor));

    // `initCoreActivity` (`HappyGhastAi`): `ActivityData.create(CORE, 0, …)`.
    brain.add_activity_data(
        Activity::Core,
        0,
        vec![
            boxed(swim(0.8)),
            // `new AnimalPanic(2.0F, 0)`: the flying arm with a flight height of 0.
            boxed(animal_panic(2.0, Some(0))),
            boxed(look_at_target_sink(45, 90)),
            move_to_target_sink(150, 250),
            boxed(count_down_cooldown_ticks(MemoryModuleType::TemptationCooldownTicks)),
        ],
        Vec::new(),
        Vec::new(),
    );

    // `initIdleActivity` (`HappyGhastAi`).
    let stroll: Box<dyn BehaviorControl> = boxed(random_stroll_fly(1.0));
    let look_stroll: Box<dyn BehaviorControl> = boxed(set_walk_target_from_look_target(1.0, 3));
    brain.add_activity(
        Activity::Idle,
        vec![
            (1, boxed(follow_temptation(|_| 1.25, |_| 3.0, true))),
            (2, boxed(baby_follow(MemoryModuleType::NearestVisiblePlayer, 3, 16, |_| 1.1, true))),
            (3, boxed(baby_follow(MemoryModuleType::NearestVisibleAdult, 3, 16, |_| 1.1, true))),
            (4, boxed(RunOne::new(vec![(stroll, 1), (look_stroll, 1)]))),
        ],
        Vec::new(),
        Vec::new(),
    );

    // `initPanicActivity` (`HappyGhastAi`).
    brain.add_activity(
        Activity::Panic,
        Vec::new(),
        vec![(MemoryModuleType::IsPanicking, MemoryStatus::ValuePresent)],
        Vec::new(),
    );
    brain
}

/// `HappyGhastAi.updateActivity` (`HappyGhastAi`).
fn update_activity(brain: &mut Brain) {
    brain.set_active_activity_to_first_valid(&[Activity::Panic, Activity::Idle]);
}

/// The per-tick work `HappyGhast` does around `super.tick()` and
/// `customServerAiStep`: the baby/adult setup reconcile, the restriction home
/// (`checkRestriction`), the brain's activity update
/// and the still-timeout countdown (`tick`).
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((baby, has_brain, dead, tick_count, feet, width, height, still)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let MobVariant::HappyGhast { still_timeout, .. } = mob.variant else { return };
        let (w, h) = mob.dims();
        Some((
            is_baby(mob),
            mob.ai.brain.is_some(),
            mob.living.dead,
            e.tick_count(),
            Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z),
            w,
            h,
            still_timeout,
        ))
    }) else {
        return;
    };
    if dead {
        return;
    }

    // `ageBoundaryReached`, reconciled against the age.
    if baby != has_brain {
        // `babyGhastSetup`'s `setServerStillTimeout(0)` (`HappyGhast`) goes through the setter, which syncs the
        // STAYS_STILL flag to the clients (index 19), before the goals are rebuilt.
        if baby {
            set_server_still_timeout(server, eid, 0);
        }
        if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
            if baby {
                baby_setup(mob);
            } else {
                adult_setup(mob);
            }
        }
    }

    // `HappyGhast.tick`: the still-timeout countdown after the grace
    // period, then the scan for a player standing on the body.
    let mut timeout = still;
    if timeout > 0 && tick_count > STILL_TIMEOUT_ON_LOAD_GRACE_PERIOD {
        timeout -= 1;
    }
    if scan_player_above_ghast(server, eid, feet, width, height) {
        timeout = MAX_STILL_TIMEOUT;
    }
    if timeout != still {
        set_server_still_timeout(server, eid, timeout);
    }

    // `checkRestriction` runs before `super.customServerAiStep`.
    check_restriction(server, eid);

    // `customServerAiStep`: the brain's activity update for a baby
    // (the brain tick itself runs in `Mob.serverAiStep`).
    if baby {
        if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
            if let Some(brain) = &mut mob.ai.brain {
                update_activity(brain);
            }
        }
    }
}

/// `HappyGhast.setServerStillTimeout` for the state write and the
/// synced `STAYS_STILL` flag (`syncStayStillFlag`). The position
/// sync packet on the 0→positive edge is a documented omission.
fn set_server_still_timeout(server: &mut beichen_state::ServerState, eid: i32, timeout: i32) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let stays = timeout > 0;
    let mut changed = false;
    if let EntData::Mob(mob) = &mut e.data {
        if let MobVariant::HappyGhast { still_timeout, stays_still, .. } = &mut mob.variant {
            *still_timeout = timeout;
            if *stays_still != stays {
                *stays_still = stays;
                changed = true;
            }
        }
    }
    if changed {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            19,
            mc_protocol::metadata::EntityDataValue::Boolean(stays),
        ));
    }
}

/// `HappyGhast.scanPlayerAboveGhast` (`HappyGhast`):
/// only players in this level can stand in the strip just above the body.
fn scan_player_above_ghast(server: &beichen_state::ServerState, eid: i32, feet: Vec3, width: f32, height: f32) -> bool {
    let level = server.entity_level(eid);
    let half = width as f64 / 2.0;
    let max_y = feet.y + height as f64;
    let (min_x, max_x) = (feet.x - half - 1.0, feet.x + half + 1.0);
    let (min_z, max_z) = (feet.z - half - 1.0, feet.z + half + 1.0);
    let (lo_y, hi_y) = (max_y - 9.999999747378752E-6, max_y + height as f64 / 2.0);
    for p in server.players().players.values() {
        if p.level != level || p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
            continue;
        }
        let root = root_vehicle(server, p.eid);
        if root == eid || is_happy_ghast(server, root) {
            continue;
        }
        let root_pos = if root == p.eid {
            p.pos
        } else {
            match server.entity_of(root) {
                Some(e) => e.feet_pos(),
                None => continue,
            }
        };
        if root_pos.x >= min_x
            && root_pos.x <= max_x
            && root_pos.y >= lo_y
            && root_pos.y <= hi_y
            && root_pos.z >= min_z
            && root_pos.z <= max_z
        {
            return true;
        }
    }
    false
}

fn root_vehicle(server: &beichen_state::ServerState, eid: i32) -> i32 {
    let mut cur = eid;
    while let Some(v) = passengers::vehicle_of(server, cur) {
        cur = v;
    }
    cur
}

fn is_happy_ghast(server: &beichen_state::ServerState, eid: i32) -> bool {
    matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::HappyGhast { .. })
    )
}

/// `HappyGhast.checkRestriction`: the home follows the body with
/// radius 64 (32 for a baby or a harnessed body) and a 16-block slack. Skipped
/// while leashed or carrying riders (`!isLeashed() && !isVehicle()`).
fn check_restriction(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let (_, h) = match &e.data {
        EntData::Mob(mob) => mob.dims(),
        _ => return,
    };
    let block = BlockPos::new(
        e.pos.x.floor() as i32,
        (e.pos.y - h as f64 / 2.0).floor() as i32,
        e.pos.z.floor() as i32,
    );
    let riding = !e.passengers.is_empty();
    let EntData::Mob(mob) = &mut e.data else { return };
    if riding || mob.leash.is_some() {
        return;
    }
    let radius = if !is_baby(mob) && !wearing_body_armour(mob) {
        LARGE_RESTRICTION_RADIUS
    } else {
        SMALL_RESTRICTION_RADIUS
    };
    let st = &mut mob.ai.state;
    let within = st.has_home() && {
        let dx = (st.home_pos.x - block.x) as f64;
        let dy = (st.home_pos.y - block.y) as f64;
        let dz = (st.home_pos.z - block.z) as f64;
        dx * dx + dy * dy + dz * dz < ((radius + 16) as f64).powi(2)
    };
    if !st.has_home() || !within || radius != st.home_radius {
        st.home_pos = block;
        st.home_radius = radius;
    }
}

/// `HappyGhast.travel` (`HappyGhast`): `speed = (float) FLYING_SPEED * 5.0F / 3.0F`, then `travelFlying`.
pub fn travel_flying(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(flying) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => Some(m.living.attributes.value_now("flying_speed") as f32),
        _ => None,
    }) else {
        return;
    };
    let speed = flying * 5.0_f32 / 3.0_f32;
    crate::mobs::ghast::travel_flying_at(server, eid, f64::from(speed));
}

/// The player steering the body (`HappyGhast.getControllingPassenger`,
/// ): harnessed, not on still timeout, first passenger a player.
pub fn controlling_player(server: &beichen_state::ServerState, eid: i32) -> Option<i32> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    if !wearing_body_armour(mob) || is_on_still_timeout(mob) {
        return None;
    }
    let first = e.passengers.first().copied()?;
    server.players().players.get(&first).map(|p| p.eid)
}

/// `HappyGhast.tickRidden` rotation half: the body turns towards
/// the controller by `0.08` of the wrapped yaw difference, its pitch is half the
/// controller's, and the body/head yaw follow. Velocity is zeroed for the
/// client-authoritative controller (the motion arrives via
/// `ServerboundMoveVehicle`). Returns `true` when a controlling player exists,
/// so the caller skips the flying step.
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
    e.y_rot += diff * 0.08;
    e.x_rot = ctl_x * 0.5;
    if !pending_impulse {
        e.vel = Vec3::ZERO;
    }
    true
}

/// `HappyGhast.mobInteract`: a harnessed adult mounts the player
/// who is not sneaking.
pub fn mob_interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    // Sneaking skips the whole item/ride flow? No: vanilla equips/feeds first
    // (`Mob.interact` → `HappyGhast.mobInteract` → `Animal.mobInteract`).
    let held = interact::held_stack(server, player_id, hand);
    if !held.is_empty() {
        let state = server.entity_of(eid).and_then(|e| match &e.data {
            EntData::Mob(mob) => Some((is_baby(mob), wearing_body_armour(mob), mob.living.dead || mob.living.health <= 0.0)),
            _ => None,
        });
        if let Some((baby, harnessed, dead)) = state {
            // Adult + empty body slot + `equippable` BODY item (a harness):
            // `Equippable.equipOnTarget` consumes exactly one item.
            if !baby
                && !harnessed
                && !dead
                && beichen_menu::equippable_slot_of(&held) == Some(mc_protocol::item::EquipmentSlot::Body)
                && beichen_menu::equippable_allows_entity(&held, "minecraft:happy_ghast")
            {
                let sound = beichen_menu::equippable_equip_sound(&held)
                    .unwrap_or_else(|| "minecraft:entity.happy_ghast.equip".to_string());
                if let Some(m) = interact::mob_mut(server, eid) {
                    interact::equip_slot_one(m, SLOT_BODY, held);
                }
                crate::mobs::broadcast_mob_equipment(server, eid);
                interact::use_player_item(server, player_id, hand);
                interact::play_mob_sound_default(server, eid, &sound);
                return true;
            }
            // A ghastling fed `#happy_ghast_food` (snowball) ages up.
            if baby && is_food(held.item) {
                if interact::feed_animal(server, player_id, eid, hand, Some("minecraft:entity.generic.eat")).is_some() {
                    return true;
                }
            }
        }
    }
    let Some((harnessed, riders)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => Some((wearing_body_armour(mob) && !is_baby(mob), e.passengers.len())),
        _ => None,
    }) else {
        return false;
    };
    if !harnessed || riders >= MAX_PASSENGERS {
        return false;
    }
    // `Player.isSecondaryUseActive()` — sneaking skips the ride.
    if server.players().players.get(&player_id).map(|p| p.input_shift).unwrap_or(false) {
        return false;
    }
    passengers::mount(server, player_id, eid)
}

/// `HappyGhast.addPassenger` (`HappyGhast`): once the rider is
/// seated, the still timeout is cleared unless a player still stands on the
/// body, and otherwise clamped to `MAX_STILL_TIMEOUT`. The goggles sound is
/// played by the passenger code (`passengers::mount`).
pub fn on_passenger_added(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((feet, width, height, timeout)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => match mob.variant {
            MobVariant::HappyGhast { still_timeout, .. } => {
                let (w, h) = mob.dims();
                Some((Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z), w, h, still_timeout))
            }
            _ => None,
        },
        _ => None,
    }) else {
        return;
    };
    if !scan_player_above_ghast(server, eid, feet, width, height) {
        set_server_still_timeout(server, eid, 0);
    } else if timeout > MAX_STILL_TIMEOUT {
        set_server_still_timeout(server, eid, MAX_STILL_TIMEOUT);
    }
}

/// `HappyGhast.removePassenger` (`HappyGhast`): a 10-tick still
/// timeout, and the last rider leaving clears the home. The goggles sound is
/// played by the passenger code (`passengers::dismount_from`).
pub fn on_passenger_removed(server: &mut beichen_state::ServerState, eid: i32) {
    set_server_still_timeout(server, eid, MAX_STILL_TIMEOUT);
    let empty = server.entity_of(eid).is_some_and(|e| e.passengers.is_empty());
    if empty {
        if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
            mob.ai.state.home_radius = -1;
        }
    }
}
