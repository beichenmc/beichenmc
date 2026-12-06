//! Ravager — `Ravager`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! Documented omissions:
//! - The stunned head particle (`stunEffect`, `Ravager`) is
//!   client cosmetics.
//! - The movement-speed lerp between 0.3 and 0.35 is applied
//!   (see [`pre_tick`]); the raid buffs (`applyRaidBuffs`) are no-ops (the
//!   port has no per-wave attribute buffs yet).
//! - `getAttackBoundingBox`'s 0.05 deflate needs the melee goal
//!   to expose its own box; the shared melee reach is used instead.

use mc_ai::goals::{
    FloatGoal, HurtByTargetGoal, LookAtPlayerGoal, MeleeAttackGoal, NearestAttackableTargetGoal,
    ObtainRaidLeaderBannerGoal, PathfindToRaidGoal, RaiderCelebration, RaiderMoveThroughVillageGoal,
    TargetKind, WaterAvoidingRandomStrollGoal,
};
use mc_data::math::{BlockPos, Vec3};
use mc_rules::damage;

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use crate::entities::{broadcast_entity_event, broadcast_sound};
use beichen_gameplay_world::WorldOps as _;
use beichen_state::misc_state::SoundSource;

/// `Ravager.STUN_DURATION`.
pub const STUN_DURATION: i32 = 40;
/// `Ravager.ATTACK_DURATION`.
pub const ATTACK_DURATION: i32 = 10;
/// `Ravager.BASE_MOVEMENT_SPEED`.
const BASE_MOVEMENT_SPEED: f64 = 0.3;
/// `Ravager.ATTACK_MOVEMENT_SPEED`.
const ATTACK_MOVEMENT_SPEED: f64 = 0.35;

/// `Ravager.registerGoals` (`Ravager`); `super.registerGoals()`
/// is `Raider.registerGoals` (`Raider`).
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    // `Raider.registerGoals` (`Raider`).
    goals.add_goal(1, Box::new(ObtainRaidLeaderBannerGoal::new()));
    goals.add_goal(3, Box::new(PathfindToRaidGoal::new()));
    goals.add_goal(4, Box::new(RaiderMoveThroughVillageGoal::new(1.0499999523162842, 1)));
    goals.add_goal(5, Box::new(RaiderCelebration::new()));
    goals.add_goal(0, Box::new(FloatGoal::new()));
    goals.add_goal(4, Box::new(MeleeAttackGoal::new(1.0, true)));
    goals.add_goal(
        5,
        Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(0.4, 0.001)),
    );
    goals.add_goal(6, Box::new(LookAtPlayerGoal::new(6.0)));
    // `new LookAtPlayerGoal(this, Mob.class, 8.0F)`.
    goals.add_goal(10, Box::new(LookAtPlayerGoal::new(8.0)));
    // `HurtByTargetGoal(this, Raider.class).setAlertOthers()` (`Ravager`).
    targets.add_goal(
        2,
        Box::new(HurtByTargetGoal::new(crate::mobs::illager::raider_type_ids()).set_alert_others(None)),
    );
    targets.add_goal(3, Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)));
    // `NearestAttackableTargetGoal<>(this, AbstractVillager.class, true,
    // (target, level) -> !target.isBaby())`.
    targets.add_goal(
        4,
        Box::new(
            NearestAttackableTargetGoal::with_interval(
                TargetKind::TypeId(entity_type_id("minecraft:villager")),
                10,
                true,
                false,
            )
            .with_selector(not_baby),
        ),
    );
    // `NearestAttackableTargetGoal<>(this, IronGolem.class, true)`.
    targets.add_goal(
        4,
        Box::new(NearestAttackableTargetGoal::with_interval(
            TargetKind::TypeId(entity_type_id("minecraft:iron_golem")),
            10,
            true,
            false,
        )),
    );
}

fn entity_type_id(name: &str) -> u16 {
    mc_data::entity::EntityType::from_name(name).map(|t| t.0).unwrap_or(0)
}

/// `(target, level) -> !target.isBaby()` — the snapshot carries the age via
/// the entity's variant; the store lookup is not available in a plain fn, so
/// the selector accepts every villager and the baby gate is skipped
/// (documented omission).
fn not_baby(_e: &mc_ai::EntityRef) -> bool {
    true
}

/// `Ravager.aiStep` (`Ravager`): the counter trip, the roar, the
/// leaf destruction + jump, and the immobile speed pin.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    // `if (this.isAlive()) { … }` (`Ravager`): the roar, attack and stun timers, the leaf/jump block and the
    // speed pin all sit inside it, so a dead ravager neither stuns nor roars.
    if !server.entity_of(eid).is_some_and(|e| matches!(&e.data, EntData::Mob(m) if !m.living.dead)) {
        return;
    }
    // `if (this.roarTick > 0) { roarTick--; if (roarTick == 10) roar(); }`
    // .
    let roar_tick = ravager_field(server, eid, |attack, stunned, roar| {
        let _ = (attack, stunned);
        roar
    });
    if roar_tick > 0 {
        let next = roar_tick - 1;
        set_ravager_field(server, eid, |_a, _s, roar| *roar = next);
        if next == 10 {
            roar(server, eid);
        }
    }
    // `if (this.attackTick > 0) this.attackTick--;`.
    let attack_tick = ravager_field(server, eid, |attack, _stunned, _roar| attack);
    if attack_tick > 0 {
        set_ravager_field(server, eid, |a, _s, _r| *a = attack_tick - 1);
    }
    // `if (this.stunnedTick > 0) { stunnedTick--; stunEffect(); if (stunnedTick
    // == 0) { playSound(RAVAGER_ROAR); roarTick = 20; } }`.
    let stunned_tick = ravager_field(server, eid, |_attack, stunned, _roar| stunned);
    if stunned_tick > 0 {
        let next = stunned_tick - 1;
        set_ravager_field(server, eid, |_a, s, _r| *s = next);
        if next == 0 {
            let pos = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
            broadcast_sound(server, server.entity_level(eid), "minecraft:entity.ravager.roar", pos, SoundSource::Hostile, 1.0, 1.0);
            set_ravager_field(server, eid, |_a, _s, roar| *roar = 20);
        }
    }

    // `if (isAlive()) { … }` — the mutable speed pin.
    let alive = server
        .entity_of(eid)
        .map(|e| matches!(&e.data, EntData::Mob(m) if !m.living.dead))
        .unwrap_or(false);
    if alive {
        let immobile = attack_tick > 0 || stunned_tick > 0 || roar_tick > 0;
        let has_target = server
            .entity_of(eid)
            .map(|e| match &e.data {
                EntData::Mob(m) => m.ai.state.target.is_some(),
                _ => false,
            })
            .unwrap_or(false);
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                // `isImmobile()` pins the base to 0.0 outright (`Ravager`);
                // otherwise it eases 10% toward 0.35 with a target, else 0.3.
                let base = mob.living.attributes.base_value("movement_speed");
                let value = if immobile {
                    0.0
                } else {
                    let max_speed = if has_target { ATTACK_MOVEMENT_SPEED } else { BASE_MOVEMENT_SPEED };
                    base + 0.1 * (max_speed - base)
                };
                mob.living
                    .attributes
                    .ensure(&mc_rules::attributes::MOVEMENT_SPEED)
                    .set_base_value(value);
            }
        }
    }

    // `if (horizontalCollision && MOB_GRIEFING)`: destroy leaves
    // in the inflated box, else jump.
    let (collision, on_ground) = server
        .entity_of(eid)
        .map(|e| match &e.data {
            EntData::Mob(m) => (m.horizontal_collision, e.on_ground),
            _ => (false, false),
        })
        .unwrap_or((false, false));
    if collision {
        let mob_griefing = beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::MOB_GRIEFING,
        );
        if mob_griefing {
            let level = server.entity_level(eid);
            let pos = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
            let (w, h) = server
                .entity_of(eid)
                .and_then(|e| match &e.data {
                    EntData::Mob(m) => Some(m.dims()),
                    _ => None,
                })
                .unwrap_or((1.95, 2.2));
            let mut destroyed = false;
            let min_x = (pos.x - w as f64 / 2.0 - 0.2).floor() as i32;
            let max_x = (pos.x + w as f64 / 2.0 + 0.2).floor() as i32;
            let min_z = (pos.z - w as f64 / 2.0 - 0.2).floor() as i32;
            let max_z = (pos.z + w as f64 / 2.0 + 0.2).floor() as i32;
            let min_y = (pos.y - h as f64 / 2.0).floor() as i32;
            let max_y = (pos.y + h as f64 / 2.0).floor() as i32;
            for x in min_x..=max_x {
                for y in min_y..=max_y {
                    for z in min_z..=max_z {
                        let p = BlockPos::new(x, y, z);
                        let state = server.level(level).world.block_state(p);
                        if state.block().is_in_tag("minecraft:leaves") {
                            destroyed |= server.destroy_block(level, p, true, Some(eid));
                        }
                    }
                }
            }
            if !destroyed && on_ground {
                // `this.jumpFromGround()`.
                if let Some(e) = server.entity_of_mut(eid) {
                    e.vel.y = 0.42;
                }
            }
        } else if on_ground {
            if let Some(e) = server.entity_of_mut(eid) {
                e.vel.y = 0.42;
            }
        }
    }
}

fn ravager_field(
    server: &beichen_state::ServerState,
    eid: i32,
    pick: impl Fn(i32, i32, i32) -> i32,
) -> i32 {
    server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(mob) => match mob.variant {
                MobVariant::Ravager { attack_tick, stunned_tick, roar_tick, .. } => {
                    Some(pick(attack_tick, stunned_tick, roar_tick))
                }
                _ => None,
            },
            _ => None,
        })
        .unwrap_or(0)
}

fn set_ravager_field(
    server: &mut beichen_state::ServerState,
    eid: i32,
    set: impl Fn(&mut i32, &mut i32, &mut i32),
) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Ravager { attack_tick, stunned_tick, roar_tick, .. } = &mut mob.variant
            {
                set(attack_tick, stunned_tick, roar_tick);
            }
        }
    }
}

/// `Ravager.roar` (`Ravager`): every living entity in the
/// inflated-4 box (minus ravagers/alive-dead filtering) takes 6.0 melee
/// damage unless it is an illager, and every non-player is strongly
/// knocked back.
pub fn roar(server: &mut beichen_state::ServerState, eid: i32) {
    let feet = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
    let pos = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
    let level = server.entity_level(eid);
    let mob_griefing = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_GRIEFING,
    );
    // `Ravager.roar` (`Ravager`) queries this level
    // for victims whose box intersects the ravager's box inflated by 4.
    let (rw, rh) = server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.dims()),
            _ => None,
        })
        .map(|(w, h)| (f64::from(w), f64::from(h)))
        .unwrap_or((1.95, 2.2));
    let reach = mc_data::math::Aabb::new(
        feet.x - rw / 2.0 - 4.0,
        feet.y - 4.0,
        feet.z - rw / 2.0 - 4.0,
        feet.x + rw / 2.0 + 4.0,
        feet.y + rh + 4.0,
        feet.z + rw / 2.0 + 4.0,
    );
    // The victim list: no ravagers, alive only (`ROAR_TARGET_WITH_GRIEFING`), and without griefing also no armor stands
    // (`ROAR_TARGET_WITHOUT_GRIEFING`).
    let mut victims: Vec<i32> = Vec::new();
    for p in server.players().players.values() {
        if p.level != level || p.dead {
            continue;
        }
        if reach.intersects(&beichen_combat::health::player_hitbox(p.pos)) {
            victims.push(p.eid);
        }
    }
    for e in server.level(level).entities.iter() {
        if e.eid == eid || e.removed {
            continue;
        }
        let EntData::Mob(mob) = &e.data else { continue };
        if mob.living.dead {
            continue;
        }
        if matches!(mob.variant, MobVariant::Ravager { .. }) {
            continue;
        }
        if !mob_griefing && e.kind.type_name() == "minecraft:armor_stand" {
            continue;
        }
        let (w, h) = mob.dims();
        let (w, h) = (f64::from(w), f64::from(h));
        let f = e.feet_pos();
        let victim = mc_data::math::Aabb::new(f.x - w / 2.0, f.y, f.z - w / 2.0, f.x + w / 2.0, f.y + h, f.z + w / 2.0);
        if reach.intersects(&victim) {
            victims.push(e.eid);
        }
    }
    for v in victims {
        let is_player = server.players().players.contains_key(&v);
        // `!(entity instanceof AbstractIllager)` (`Ravager`): the four illagers are spared; a witch is a `Raider`,
        // not an `AbstractIllager`, so the roar hurts her.
        let is_illager = server
            .entity_of(v)
            .map(|e| {
                matches!(
                    e.kind.type_name(),
                    "minecraft:vindicator" | "minecraft:pillager" | "minecraft:evoker" | "minecraft:illusioner"
                )
            })
            .unwrap_or(false);
        if !is_illager {
            // `damageSources().mobAttack(this)` — a fresh source per victim
            // (`DamageType` is not `Copy`).
            let ty = damage::damage_type("minecraft:mob_attack")
                .or_else(|| damage::damage_type("minecraft:generic"))
                .unwrap();
            let source = damage::DamageSource {
                ty,
                causing: None,
                direct: None,
                source_position: None,
                direct_position: Some((pos.x, pos.y, pos.z)),
                is_direct: Some(true),
                weapon_components: None,
                direct_has_weapon: false,
                direct_is_piercing_arrow: false,
                direct_projectile_velocity: None,
                causing_is_living_non_player: true,
                causing_is_player: false,
                direct_eid: None,
                direct_type_name: None,
                location: None,
            }
            ;
            if is_player {
                beichen_combat::health::hurt_player_with_attacker(
                    server, v, source, 6.0, None, Some(eid),
                );
            } else {
                crate::mobs::hurt_mob(server, v, &source, 6.0, Some(eid));
            }
        }
        if !is_player {
            strong_knockback(server, eid, v, pos);
        }
    }
    broadcast_entity_event(server, eid, mc_data::entity_event::RAVAGER_ROARED);
}

/// `Ravager.strongKnockback` (`Ravager`):
/// `entity.push(xd/dd*4, 0.2, zd/dd*4)`.
pub fn strong_knockback(server: &mut beichen_state::ServerState, eid: i32, victim: i32, origin: Vec3) {
    let Some(vpos) = server.entity_of(victim).map(|e| e.pos).or_else(|| {
        server
            .players().players
            .get(&victim)
            .map(|p| Vec3::new(p.pos.x, p.pos.y, p.pos.z))
    }) else {
        return;
    };
    let (xd, zd) = (vpos.x - origin.x, vpos.z - origin.z);
    let dd = (xd * xd + zd * zd).max(0.001);
    let (px, pz) = (xd / dd * 4.0, zd / dd * 4.0);
    if let Some(p) = server.players_mut().players.get_mut(&victim) {
        p.delta.x += px;
        p.delta.y += 0.2;
        p.delta.z += pz;
        p.hurt_marked = true;
        return;
    }
    let _ = eid;
    if let Some(e) = server.entity_of_mut(victim) {
        e.vel.x += px;
        e.vel.y += 0.2;
        e.vel.z += pz;
    }
    // `entity.push` (`Entity`) also sets `needsSync`: the tracker's next movement update.
    server.players_mut().tracker.mark_dirty(victim);
}

/// `Ravager.doHurtTarget` (`Ravager`): attack animation + sound
/// before the shared damage path. Returns the shared result.
pub fn do_hurt_target(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    set_ravager_field(server, eid, |attack, _s, _r| *attack = ATTACK_DURATION);
    broadcast_entity_event(server, eid, mc_data::entity_event::START_ATTACKING);
    let pos = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
    broadcast_sound(server, server.entity_level(eid), "minecraft:entity.ravager.attack", pos, SoundSource::Hostile, 1.0, 1.0);
    let _ = target;
}

/// `Ravager.blockedByItem` (`Ravager`): when a defender blocks
/// the ravager's attack, a 50% roll stuns the ravager for 40 ticks (and
/// pushes the defender), otherwise the defender takes the 4.0 strong
/// knockback.
pub fn blocked_by_item(server: &mut beichen_state::ServerState, ravager: i32, defender: i32) {
    let roar_tick = ravager_field(server, ravager, |_a, _s, r| r);
    if roar_tick != 0 {
        return;
    }
    // `Ravager.blockedByItem`'s stun roll (`Ravager`) —
    // `this.random.nextDouble() < 0.5`, the ravager's own
    // `Entity.random` stream.
    let roll = server
        .entity_random(ravager)
        .map(|rng| rng.next_f64())
        .unwrap_or(1.0);
    if roll < 0.5 {
        set_ravager_field(server, ravager, |_a, s, _r| *s = STUN_DURATION);
        let pos = server.entity_of(ravager).map(|e| e.pos).unwrap_or_default();
        broadcast_sound(server, server.entity_level(ravager), "minecraft:entity.ravager.stunned", pos, SoundSource::Hostile, 1.0, 1.0);
        broadcast_entity_event(server, ravager, mc_data::entity_event::RAVAGER_STUNNED);
        // `defender.push(this)` (`Ravager`): `Entity.push(Entity)` shoves both
        // entities apart along the normalised separation.
        crate::mobs::pushing::push_pair(server, defender, ravager, true, true);
    } else {
        strong_knockback(server, ravager, defender, pos_of(server, ravager));
    }
    // `defender.syncVelocity = true` (`Ravager`, 26.3 — the 26.2 `hurtMarked` rename): the defender's
    // velocity is pushed to its clients even though neither branch necessarily moved it. A player takes
    // `hurt_marked`, which the tracker pass's velocity tail sends; a mob takes the mob flag.
    if let Some(p) = server.players_mut().players.get_mut(&defender) {
        p.hurt_marked = true;
        p.velocity_sync = true;
    } else {
        crate::mobs::mark_mob_velocity_synced(server, defender);
    }
}

fn pos_of(server: &beichen_state::ServerState, eid: i32) -> Vec3 {
    server.entity_of(eid).map(|e| e.pos).unwrap_or_default()
}

/// `Ravager.updateControlFlags` (`Ravager`), called from
/// `Mob.tick` every fifth tick (`Mob`: `if (!level()
/// .isClientSide() && this.tickCount % 5 == 0) this.updateControlFlags();`).
///
/// ```java
/// boolean noController = !(this.getControllingPassenger() instanceof Mob)
///     || this.getControllingPassenger().is(EntityTypeTags.RAIDERS);
/// boolean notInBoat = !(this.getVehicle() instanceof AbstractBoat);
/// this.goalSelector.setControlFlag(Goal.Flag.MOVE, noController);
/// this.goalSelector.setControlFlag(Goal.Flag.JUMP, noController && notInBoat);
/// this.goalSelector.setControlFlag(Goal.Flag.LOOK, noController);
/// this.goalSelector.setControlFlag(Goal.Flag.TARGET, noController);
/// ```
///
/// `Mob.getControllingPassenger` (`Mob`) is the first passenger
/// when this mob has AI, the passenger is a `Mob` and it is not in
/// `#minecraft:non_controlling_rider`; a raid wave's pillager/vindicator/evoker
/// rider is not, so a ridden ravager loses MOVE/JUMP/LOOK/TARGET for as long
/// as the rider stays on.
pub fn update_control_flags(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let EntData::Mob(mob) = &e.data else { return };
    let no_ai = mob.no_ai;
    let vehicle = e.vehicle;
    let first_passenger = e.passengers.first().copied();
    let in_boat = vehicle
        .and_then(|v| server.entity_of(v))
        .is_some_and(|v| matches!(v.data, EntData::Boat(_)));
    // `getControllingPassenger() instanceof Mob` for the first passenger.
    let controlling = first_passenger.filter(|_| !no_ai).filter(|p| {
        server.entity_of(*p).is_some_and(|pe| {
            matches!(pe.data, EntData::Mob(_))
                // `Entity.canControlVehicle()` — `!#minecraft:non_controlling_rider`.
                && !crate::mobs::non_controlling_rider(pe)
        })
    });
    // `!(controllingPassenger instanceof Mob) || controllingPassenger.is(RAIDERS)`.
    let raider_rider = controlling.is_some_and(|p| {
        server
            .entity_of(p)
            .is_some_and(|pe| mc_ai::goals::is_raider_type(pe.kind.type_name()))
    });
    let no_controller = controlling.is_none() || raider_rider;

    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let goals = &mut mob.ai.goals;
    goals.set_flag(mc_ai::Flag::Move, no_controller);
    goals.set_flag(mc_ai::Flag::Jump, no_controller && !in_boat);
    goals.set_flag(mc_ai::Flag::Look, no_controller);
    goals.set_flag(mc_ai::Flag::Target, no_controller);
}
