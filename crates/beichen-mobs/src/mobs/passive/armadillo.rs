//! Armadillo — `Armadillo`
//! and `ArmadilloAi`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! The vanilla armadillo is brain-driven (`ArmadilloAi.getActivities`,
//! `ArmadilloAi`: CORE, IDLE, PANIC). The port keeps the three
//! server-visible behaviours:
//!
//! - **Ball up** (`ArmadilloAi.initScaredActivity` → `ArmadilloBallUp`,
//!   `ArmadilloAi`). `Armadillo.actuallyHurt`
//!   (`Armadillo`) arms `DANGER_DETECTED_RECENTLY` for 80 ticks
//!   when the hit has an entity and `canStayRolledUp` holds; the PANIC activity
//!   then runs `ArmadilloBallUp`: `rollUp()` ( — `ROLLING` for the
//!   10-tick animation, then `SCARED` once `inStateTicks` exceeds it), the
//!   peek nibble every `50 + rand(100..=400)` ticks, and the unroll to
//!   `UNROLLING` once the danger memory falls under the 30-tick animation
//!   . While `isScared`, damage is halved
//!   (`Armadillo.hurtServer`, : `(damage - 1) / 2`).
//! - **Scute shedding** (`Armadillo.customServerAiStep`): every
//!   `pickNextScuteDropTime()` (5..=10 minutes) an alive armadillo
//!   drops the `gameplay/armadillo_shed` gift (one `armadillo_scute`), plays
//!   the scute-drop sound and re-arms the timer. `scuteTime` is saved
//!   (`scute_time`).
//! - **Brush** (`Armadillo.mobInteract`/`brushOffScute`): a brush
//!   on an adult armadillo drops the `brush/armadillo` table's scute and hurts
//!   the brush by 16 (wired in `mobs::misc::mob_interact`).
//!
//! `isScaredBy` (`Armadillo`) also rolls up for an undead, a
//! sprinting/riding player or the last attacker inside `inflate(7, 2, 7)`;
//! that sensor (`ARMADILLO_SCARE_DETECTED`) runs at the 80-tick
//! `SCARE_CHECK_INTERVAL` and is modelled here as the same box test.
//!
//! Documented omissions:
//! - The IDLE `RandomSitting`-style strolls and the tempt/baby-follow entries
//!   are the shared goal paths.
//! - The peek entity event (64) and the roll/unroll sounds' client animations
//!   are sent as events/sounds only; the client-side animation states are not
//!   modelled.
//! - The `#armadillo_spawnable_on` spawn gate is the shared spawn pass.
//!
//! Perf: the danger sensor runs once every 80 ticks per armadillo and reads
//! the activation-grid box; the scute timer is one integer decrement per tick.

use beichen_world::LevelAccess as _;
use mc_data::math::{BlockPos, Vec3};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use beichen_gameplay_world::WorldOps as _;
use beichen_state::misc_state::SoundSource;

/// `Armadillo.ArmadilloState` ids (`Armadillo`).
pub const STATE_IDLE: i32 = 0;
pub const STATE_ROLLING: i32 = 1;
pub const STATE_SCARED: i32 = 2;
pub const STATE_UNROLLING: i32 = 3;

/// `ArmadilloState` animation durations: ROLLING 10, SCARED 50,
/// UNROLLING 30.
pub const ROLLING_DURATION: i64 = 10;
pub const SCARED_DURATION: i64 = 50;
pub const UNROLLING_DURATION: i64 = 30;

/// `ArmadilloAi.ArmadilloBallUp.BALL_UP_STAY_IN_STATE`:
/// `5 * SECONDS_PER_MINUTE * 20`.
const BALL_UP_STAY_IN_STATE: i32 = 6000;
/// `DANGER_DETECTED_RECENTLY`'s 80-tick arm (`Armadillo`,
/// `ArmadilloAi`).
const DANGER_TICKS: i32 = 80;
/// `BALL_UP_STAY_IN_STATE`'s peek nibble:
/// `SCARED.animationDuration() + rand(100..=400)`.
const PEEK_MIN: i32 = 100;
const PEEK_MAX: i32 = 400;
/// `Armadillo.SCARE_CHECK_INTERVAL`.
pub const SCARE_CHECK_INTERVAL: i32 = 80;
/// `Armadillo.SCARE_DISTANCE_HORIZONTAL`/`VERTICAL`.
const SCARE_H: f64 = 7.0;
const SCARE_V: f64 = 2.0;
/// `Armadillo.pickNextScuteDropTime`:
/// `rand(20 * 60 * 5) + 20 * 60 * 5` = 6000..=12000.
pub const SCUTE_MIN_TICKS: i32 = 6000;
pub const SCUTE_MAX_TICKS: i32 = 12000;

/// `Armadillo.registerGoals` (`Armadillo`) — the brain owns the activity
/// set; the look goals keep the body tracking.
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    goals.add_goal(5, Box::new(mc_ai::goals::LookAtPlayerGoal::new(8.0)));
    goals.add_goal(6, Box::new(mc_ai::goals::RandomLookAroundGoal::new()));
}

/// `Armadillo.isScared` — any state but IDLE.
pub fn is_scared(state: i32) -> bool {
    state != STATE_IDLE
}

/// `ArmadilloState.shouldHideInShell`.
pub fn should_hide_in_shell(state: i32, in_state_ticks: i64) -> bool {
    match state {
        STATE_ROLLING => in_state_ticks > 5,
        STATE_SCARED => true,
        STATE_UNROLLING => in_state_ticks < 26,
        _ => false,
    }
}

/// `ArmadilloState.isThreatened`: every state but IDLE.
pub fn is_threatened(state: i32) -> bool {
    state != STATE_IDLE
}

/// `Armadillo.pickNextScuteDropTime`.
fn pick_next_scute(server: &mut beichen_state::ServerState) -> i32 {
    let mut rng = server.game_rng();
    rng.next_int(SCUTE_MAX_TICKS - SCUTE_MIN_TICKS) + SCUTE_MIN_TICKS
}

/// `Armadillo.getState`/`switchToState`, with the
/// `onSyncedDataUpdated` counter reset and the metadata write.
pub fn switch_to_state(server: &mut beichen_state::ServerState, eid: i32, state: i32) {
    let changed = {
        let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) else {
            return;
        };
        match &mut mob.variant {
            MobVariant::Armadillo {
                state: s,
                in_state_ticks,
                ..
            } => {
                if *s == state {
                    return;
                }
                *s = state;
                *in_state_ticks = 0;
                true
            }
            _ => false,
        }
    };
    if changed {
        if let Some(e) = server.entity_of_mut(eid) {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                18,
                mc_protocol::metadata::EntityDataValue::ArmadilloState(state),
            ));
        }
    }
}

/// `Armadillo.rollUp`: `stopInPlace`, `resetLove`,
/// `ENTITY_ACTION`, the roll sound and `ROLLING`.
pub fn roll_up(server: &mut beichen_state::ServerState, eid: i32) {
    let scared = armadillo_state(server, eid).map(|s| is_scared(s.0)).unwrap_or(false);
    if scared {
        return;
    }
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        mob.ai.navigation.stop();
        mob.in_love = 0;
    }
    game_event_action(server, eid);
    make_sound(server, eid, "minecraft:entity.armadillo.roll");
    switch_to_state(server, eid, STATE_ROLLING);
}

/// `Armadillo.rollOut`: `ENTITY_ACTION`, the unroll-finish sound and IDLE.
pub fn roll_out(server: &mut beichen_state::ServerState, eid: i32) {
    let scared = armadillo_state(server, eid).map(|s| is_scared(s.0)).unwrap_or(false);
    if !scared {
        return;
    }
    game_event_action(server, eid);
    make_sound(server, eid, "minecraft:entity.armadillo.unroll_finish");
    switch_to_state(server, eid, STATE_IDLE);
}

/// `Entity.gameEvent(GameEvent.ENTITY_ACTION)` at the armadillo's position, with
/// itself as the source (`Armadillo`).
fn game_event_action(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((level, pos)) = server.entity_of(eid).map(|e| (e.level, e.pos)) else { return };
    server.level_ctx(level).game_event(
        beichen_world::game_event::GameEvent::ENTITY_ACTION,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
    );
}

/// `LivingEntity.makeSound` (`LivingEntity`): the sound volume and
/// the random voice pitch, on `SoundSource.NEUTRAL` (the armadillo does not
/// override `getSoundSource`).
fn make_sound(server: &mut beichen_state::ServerState, eid: i32, sound: &str) {
    let Some(pos) = server.entity_of(eid).map(|e| e.feet_pos()) else { return };
    let volume = crate::mobs::mob_sound_volume(server, eid);
    let pitch = crate::mobs::voice_pitch(server, eid);
    crate::entities::broadcast_sound(server, server.entity_level(eid), sound, pos, SoundSource::Neutral, volume, pitch);
}


/// `Armadillo.canStayRolledUp`:
/// `!isPanicking && !isInLiquid && !isLeashed && !isPassenger && !isVehicle`.
fn can_stay_rolled_up(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    let EntData::Mob(mob) = &e.data else { return false };
    !mob.ai.state.is_panicking
        && !mob.ai.state.in_liquid
        && mob.leash.is_none()
        && e.vehicle.is_none()
        && e.passengers.is_empty()
}

/// `(state, in_state_ticks, scute_time, danger_ticks, peek_timer, ball_up_ticks)`.
fn armadillo_state(server: &beichen_state::ServerState, eid: i32) -> Option<(i32, i64, i32, i32, i32, i32)> {
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => match m.variant {
            MobVariant::Armadillo {
                state,
                in_state_ticks,
                scute_time,
                danger_ticks,
                peek_timer,
                ball_up_ticks,
            } => Some((state, in_state_ticks, scute_time, danger_ticks, peek_timer, ball_up_ticks)),
            _ => None,
        },
        _ => None,
    }
}

/// `Entity.isSprinting()` (`Entity`): the `SPRINTING` shared flag (bit 3), which the
/// server raises on the sprint command and drops on hunger/collision, unlike the raw
/// sprint-key input bit.
fn is_sprinting_flag(shared_flag_bits: u8) -> bool {
    (shared_flag_bits & beichen_player::shared_flags::SPRINTING) != 0
}

/// `Armadillo.isScaredBy` over the box `inflate(7, 2, 7)`:
/// undead, the last attacker, or a sprinting/riding non-spectator player.
fn scared_by(server: &beichen_state::ServerState, eid: i32, feet: Vec3) -> bool {
    let level = server.entity_level(eid);
    let last_attacker = server
        .entity_of(eid)
        .map(|e| match &e.data {
            EntData::Mob(m) => m.ai.state.last_hurt_by_mob.map(|r| r.id),
            _ => None,
        })
        .flatten();
    // Players first: the sprint / riding arms.
    for p in server.players().players.values() {
        if p.level != level || p.dead || p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
            continue;
        }
        let d = Vec3::new(p.pos.x - feet.x, p.pos.y - feet.y, p.pos.z - feet.z);
        if d.x.abs() > SCARE_H || d.z.abs() > SCARE_H || d.y.abs() > SCARE_V {
            continue;
        }
        // `Entity.isSprinting` is the synced shared flag, not the raw sprint key.
        if last_attacker == Some(p.eid) || is_sprinting_flag(p.shared_flag_bits) || p.vehicle.is_some() {
            return true;
        }
    }
    for e in server.level(level).entities.iter() {
        if e.removed || e.eid == eid {
            continue;
        }
        let EntData::Mob(m) = &e.data else { continue };
        if m.living.dead {
            continue;
        }
        let d = Vec3::new(
            e.feet_pos().x - feet.x,
            e.feet_pos().y - feet.y,
            e.feet_pos().z - feet.z,
        );
        if d.x.abs() > SCARE_H || d.z.abs() > SCARE_H || d.y.abs() > SCARE_V {
            continue;
        }
        if last_attacker == Some(e.eid) {
            return true;
        }
        if let Some(id) = mc_data::registry::protocol_id("minecraft:entity_type", m.type_name()) {
            if mc_data::tags::contains("minecraft:entity_type", "minecraft:undead", id as u16) {
                return true;
            }
        }
    }
    false
}

/// `Armadillo.dropFromGiftLootTable(ARMADILLO_SHED)` — one `armadillo_scute`
/// at the armadillo's position (`gameplay/armadillo_shed`).
fn drop_scute(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let level = e.level;
    let pos = e.feet_pos();
    let Some(item) = mc_data::item::Item::from_name("minecraft:armadillo_scute") else {
        return;
    };
    // `Armadillo.dropFromGiftLootTable(ARMADILLO_SHED, this::spawnAtLocation)` (`Armadillo`):
    // `spawnAtLocation` at the feet, no scatter.
    crate::entities::spawn_at_location_offset(
        server,
        eid,
        level,
        pos,
        0.0,
        mc_protocol::item::ItemStack {
            item,
            count: 1,
            patch: Default::default(),
        },
    );
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:entity.armadillo.scute_drop",
        pos,
        SoundSource::Neutral,
        1.0,
        1.0,
    );
}

/// The per-tick armadillo machine: the danger sensor, the ball-up state
/// machine and the scute timer.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((mut state, mut in_state_ticks, mut scute_time, mut danger_ticks, mut peek_timer, mut ball_up)) =
        armadillo_state(server, eid)
    else {
        return;
    };
    let (alive, feet, tick, on_ground, panicking) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        if mob.living.dead {
            return;
        }
        (
            mob.living.health > 0.0,
            e.feet_pos(),
            e.tick_count(),
            e.on_ground,
            mob.ai.state.is_panicking,
        )
    };

    // `Armadillo.tick`'s `inStateTicks++`.
    in_state_ticks += 1;

    // `ARMADILLO_SCARE_DETECTED`'s 80-tick scan (`ArmadilloAi:` sensor +
    // ).
    if tick % SCARE_CHECK_INTERVAL == 0 && can_stay_rolled_up(server, eid) {
        if scared_by(server, eid, feet) {
            danger_ticks = DANGER_TICKS;
        }
    }
    danger_ticks = (danger_ticks - 1).max(0);

    // `ArmadilloAi.updateActivity`: PANIC while the danger memory
    // is present, else IDLE.
    let danger_present = danger_ticks > 0;
    // The ArmadilloBallUp behaviour runs only while the danger is present and the armadillo is not panicking (the PANIC
    // activity, `ArmadilloAi`). Otherwise it is stopped, and its countdown is cleared.
    if !(danger_present && !panicking) {
        ball_up = 0;
    }
    if danger_present && !panicking {
        // `Behavior.tryStart` (`Behavior`) runs `ArmadilloBallUp.start` (`rollUp`) when the behaviour is
        // not running. Its duration is `BALL_UP_STAY_IN_STATE` (`ArmadilloAi`, a `Behavior` with
        // min = max). At the timeout (`Behavior.timedOut`), `stop` (`ArmadilloAi`) rolls out unless the
        // armadillo can stay rolled up; the next tick starts the behaviour again.
        if ball_up == 0 {
            ball_up = BALL_UP_STAY_IN_STATE;
            if !is_scared(state) {
                roll_up(server, eid);
                if let Some((s, t, _, _, _, _)) = armadillo_state(server, eid) {
                    state = s;
                    in_state_ticks = t;
                }
            }
        } else {
            ball_up -= 1;
            if ball_up == 0 && is_scared(state) && !can_stay_rolled_up(server, eid) {
                roll_out(server, eid);
                state = STATE_IDLE;
                in_state_ticks = 0;
            }
        }
        // `ArmadilloBallUp.tick`.
        if is_scared(state) {
            // `shouldSwitchToScaredState`: ROLLING past its animation.
            if state == STATE_ROLLING && in_state_ticks > ROLLING_DURATION {
                switch_to_state(server, eid, STATE_SCARED);
                state = STATE_SCARED;
                in_state_ticks = 0;
                if on_ground {
                    crate::entities::broadcast_sound(
                        server,
                        server.entity_level(eid),
                        "minecraft:entity.armadillo.land",
                        feet,
                        SoundSource::Neutral,
                        1.0,
                        1.0,
                    );
                }
            } else if state == STATE_SCARED {
                // The peek nibble — event 64.
                if peek_timer > 0 {
                    peek_timer -= 1;
                }
                if peek_timer == 0 && on_ground {
                    crate::entities::broadcast_entity_event(server, eid, 64);
                    let mut rng = server.game_rng();
                    peek_timer =
                        SCARED_DURATION as i32 + PEEK_MIN + rng.next_int(PEEK_MAX - PEEK_MIN + 1);
                }
                // `if (dangerTickCounter < UNROLLING.animationDuration())` (`ArmadilloAi`): the unroll starts
                // with its sound while the danger is still present.
                if i64::from(danger_ticks) < UNROLLING_DURATION {
                    make_sound(server, eid, "minecraft:entity.armadillo.unroll_start");
                    switch_to_state(server, eid, STATE_UNROLLING);
                    state = STATE_UNROLLING;
                    in_state_ticks = 0;
                }
            } else if state == STATE_UNROLLING && i64::from(danger_ticks) > UNROLLING_DURATION {
                // `else if (state == UNROLLING && dangerTickCounter > UNROLLING.animationDuration())`: the
                // danger came back, so the unroll gives way to SCARED.
                switch_to_state(server, eid, STATE_SCARED);
                state = STATE_SCARED;
                in_state_ticks = 0;
            }
        }
    } else if !danger_present && is_scared(state) {
        // The unroll ladder: SCARED → UNROLLING when the danger
        // memory falls under the animation, then UNROLLING → SCARED if it
        // comes back (handled above once `danger_present` is true again).
        if state == STATE_SCARED {
            roll_out(server, eid);
            state = STATE_IDLE;
            in_state_ticks = 0;
        } else if state == STATE_ROLLING && in_state_ticks > ROLLING_DURATION {
            roll_out(server, eid);
            state = STATE_IDLE;
            in_state_ticks = 0;
        } else if state == STATE_UNROLLING && in_state_ticks >= UNROLLING_DURATION {
            roll_out(server, eid);
            state = STATE_IDLE;
            in_state_ticks = 0;
        }
    }

    // `Armadillo.customServerAiStep`'s scute timer: `this.isAlive() && --this.scuteTime <= 0
    // && this.shouldDropLoot(level)`. `LivingEntity.shouldDropLoot` is `!isBaby() && MOB_DROPS`
    // (`LivingEntity`), and the next drop time is only picked inside the branch, so a baby or a
    // MOB_DROPS-off armadillo stays at an expired timer and drops the tick the gate opens. The port holds the
    // expired timer at 0 (a negative value is its "not picked yet" sentinel).
    if alive {
        if scute_time < 0 {
            // First tick: `pickNextScuteDropTime` (`Armadillo.<init>`,
            // ).
            scute_time = pick_next_scute(server);
        } else {
            scute_time -= 1;
            if scute_time <= 0 {
                let baby = server
                    .entity_of(eid)
                    .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if crate::mobs::mob_is_baby(m)));
                let mob_drops = beichen_world::gamerules::get_bool(
                    &server.core().gamerules,
                    beichen_world::gamerules::rules::MOB_DROPS,
                );
                if !baby && mob_drops {
                    drop_scute(server, eid);
                    scute_time = pick_next_scute(server);
                } else {
                    scute_time = 0;
                }
            }
        }
    }

    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Armadillo {
            state: s,
            in_state_ticks: t,
            scute_time: st,
            danger_ticks: dg,
            peek_timer: pt,
            ball_up_ticks: bu,
        } = &mut mob.variant
        {
            *s = state;
            *t = in_state_ticks;
            *st = scute_time;
            *dg = danger_ticks;
            *pt = peek_timer;
            *bu = ball_up;
        }
    }
}

/// `Armadillo.hurtServer`: while scared the damage becomes
/// `(damage - 1) / 2`. Returns the effective amount.
pub fn scared_damage(state: i32, damage: f32) -> f32 {
    if is_scared(state) {
        (damage - 1.0) / 2.0
    } else {
        damage
    }
}

/// `Armadillo.actuallyHurt`'s danger arm: a hit with an entity
/// when `canStayRolledUp` holds arms `DANGER_DETECTED_RECENTLY` for 80 ticks
/// and rolls up; a `PANIC_ENVIRONMENTAL_CAUSES` source rolls out.
pub fn on_actually_hurt(server: &mut beichen_state::ServerState, eid: i32, from_entity: bool, panics_environment: bool) {
    let Some((state, _, _, _, _, _)) = armadillo_state(server, eid) else {
        return;
    };
    let dead = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.is_dead_or_dying() || m.no_ai,
        _ => true,
    };
    if dead {
        return;
    }
    if from_entity {
        if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
            if let MobVariant::Armadillo { danger_ticks, .. } = &mut mob.variant {
                *danger_ticks = DANGER_TICKS;
            }
        }
        if can_stay_rolled_up(server, eid) && !is_scared(state) {
            roll_up(server, eid);
        }
    } else if panics_environment {
        roll_out(server, eid);
    }
}

/// The block position of an armadillo (test/`/summon` seam parity).
pub fn block_pos(server: &beichen_state::ServerState, eid: i32) -> Option<BlockPos> {
    server.entity_of(eid).map(|e| {
        let feet = e.feet_pos();
        BlockPos::new(
            feet.x.floor() as i32,
            feet.y.floor() as i32,
            feet.z.floor() as i32,
        )
    })
}

#[cfg(test)]
mod sprint_flag_tests {
    use super::is_sprinting_flag;

    #[test]
    fn scare_reads_the_sprinting_shared_flag() {
        assert!(is_sprinting_flag(beichen_player::shared_flags::SPRINTING));
        assert!(!is_sprinting_flag(beichen_player::shared_flags::SHIFT));
        assert!(!is_sprinting_flag(0));
    }
}
