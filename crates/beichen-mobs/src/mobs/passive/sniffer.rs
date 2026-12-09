//! Sniffer — `Sniffer` and
//! `SnifferAi`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! The vanilla brain (`SnifferAi`) runs its behaviours as activities
//! (DIG > SNIFF > IDLE). The port keeps the same memories and gates in a
//! per-entity state machine driven from [`pre_tick`]:
//!
//! - IDLE: `FeelingHappy` (40..=100 ticks) while `SNIFFER_HAPPY` is set;
//!   otherwise the `RunOne` pick, of which `Scenting` (40..=80) and `Sniffing`
//!   (40..=80) are modelled (`SnifferAi`).
//! - `Sniffing` finishing → [`calculate_dig_position`] (`Sniffer`)
//!   and the walk at 1.25 (`SnifferAi`) → `SEARCHING`.
//! - `SEARCHING` follows the navigation path; on arrival, if [`can_dig`] holds,
//!   `DIGGING` starts (`SnifferAi`).
//! - `DIGGING` (160..=180 ticks) drops the `sniffer_digging` gift table at the
//!   head block on tick 120 (`Sniffer`). When it runs to its
//!   timeout `SNIFF_COOLDOWN` (9600) is armed and `FinishedDigging` runs as
//!   `RISING` for 40 ticks (`SnifferAi`).
//! - `FinishedDigging.stop` stores the on-position in the explored memory and
//!   sets `SNIFFER_HAPPY` (`Sniffer.onDiggingComplete`, `Sniffer`).
//!
//! Transition sounds are those of `Sniffer.transitionTo` (`Sniffer`).
//!
//! - The `TEMPTING_PLAYER` memory (`FOOD_TEMPTATIONS`, `TemptingSensor.forAnimal`,
//!   `TemptingSensor`) is recomputed each tick by [`tempting_player`]:
//!   `isTempted` gates `canSniff`, `canDig`, `Scenting` and `Sniffing`, and
//!   `FollowTemptation` (priority 1, 1.25, stop at 3.5 blocks, 2.5 for a baby;
//!   `SnifferAi`) walks the sniffer to the holder while idle.
//!
//! Documented omissions:
//! - The `SetWalkTargetFromLookTarget`, `SetEntityLookTarget` and
//!   `RandomStroll` entries of `RunOne` (look targets are not tracked); their
//!   weight idles the sniffer.
//! - `isPanicking` gate: no panic memory is kept for the sniffer, so it reads
//!   as false.
//! - Digging particles and the ENTITY_ACTION game event are client-side
//!   effects of `emitDiggingParticles` (`Sniffer`) and are not
//!   sent.
//! - The physics box keeps the standing size (`Kinematics::default_half_extents`
//!   is keyed by entity type). `DIGGING_DIMENSIONS` reaches the AI body and
//!   the eye height through `MobData::dims` / `MobData::eye_height`.

use mc_ai::{LandRandomPos, MobWorld, PathMob, PathNavigation, RandomSource};
use mc_data::math::{BlockPos, Vec3};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::{EntData, NonPlayerEntity};
use crate::mobs::MobRng;
use beichen_state::misc_state::SoundSource;

/// `Sniffer.State` ids (`Sniffer`).
const STATE_IDLING: i32 = 0;
const STATE_FEELING_HAPPY: i32 = 1;
const STATE_SCENTING: i32 = 2;
const STATE_SNIFFING: i32 = 3;
const STATE_SEARCHING: i32 = 4;
const STATE_DIGGING: i32 = 5;
const STATE_RISING: i32 = 6;

/// `Sniffing(40, 80)` / `Scenting(40, 80)` (`SnifferAi`).
const SNIFF_MIN: i32 = 40;
const SNIFF_MAX: i32 = 80;
/// `FeelingHappy(40, 100)` (`SnifferAi`).
const HAPPY_MIN: i32 = 40;
const HAPPY_MAX: i32 = 100;
/// `Digging(160, 180)` (`SnifferAi`).
const DIG_MIN: i32 = 160;
const DIG_MAX: i32 = 180;
/// `FinishedDigging(40)` (`SnifferAi`).
const RISING_TICKS: i32 = 40;
/// The `Searching` behaviour's timeout (`SnifferAi`: 600 ticks).
const SEARCH_TICKS: i32 = 600;
/// `DIGGING_DROP_SEED_OFFSET_TICKS` (`Sniffer`).
const DROP_SEED_OFFSET: i32 = 120;
/// `SNIFF_COOLDOWN` (`SnifferAi`).
const SNIFF_COOLDOWN_TICKS: i32 = 9600;
/// `SPEED_MULTIPLIER_WHEN_SNIFFING` (`SnifferAi`).
const SNIFFING_SPEED: f64 = 1.25;

/// `BlockTags.SNIFFER_DIGGABLE_BLOCK`.
const DIGGABLE_TAG: &str = "minecraft:sniffer_diggable_block";

/// Alias to the shared block-only [`crate::mobs::SimpleMobWorld`].
pub type BlockWorld<'a> = crate::mobs::SimpleMobWorld<'a>;

/// `Sniffer.registerGoals` (`Sniffer`) — the brain owns the activity
/// set; [`pre_tick`] drives the cycle.
pub fn register_goals(_mob: &mut MobData) {}

/// `Sniffer.getHeadBlock` (`Sniffer`): `position + forward * 2.25`
/// at `getY() + 0.2`, as a block. `feet` is the entity's `position()`.
fn head_block_at(feet: Vec3, x_rot: f32, y_rot: f32) -> BlockPos {
    let fwd = mc_ai::mth::direction_from_rotation(x_rot, y_rot);
    let hx = feet.x + fwd.x * 2.25;
    let hz = feet.z + fwd.z * 2.25;
    BlockPos::new(hx.floor() as i32, (feet.y + 0.2).floor() as i32, hz.floor() as i32)
}

/// `Sniffer.canDig(BlockPos)` (`Sniffer`): the cell is a
/// sniffer-diggable block, not an explored position, and reachable from the
/// sniffer with `createPath(position, 1)`.
fn can_dig_cell(
    view: &dyn MobWorld,
    body: &PathMob,
    nav: &mut PathNavigation,
    explored: &[BlockPos],
    pos: BlockPos,
) -> bool {
    if !view.block_state(pos).is_in_tag(DIGGABLE_TAG) {
        return false;
    }
    if explored.contains(&pos) {
        return false;
    }
    nav.create_path(view, body, pos, 1).is_some_and(|p| p.can_reach())
}

/// The sniffer's AI body with the live entity's position, box, rotation and
/// ground state, as `sync_mob_body` (`mobs/mod.rs`) writes them each tick. The
/// stored `ai.state` lags a tick behind, and `can_update_path` needs
/// `on_ground` to be current.
fn live_body(e: &NonPlayerEntity, mob: &MobData) -> PathMob {
    let mut body = mob.ai.state.as_ref().clone();
    let (w, h) = mob.dims();
    body.pos = e.feet_pos();
    body.bb_width = w;
    body.bb_height = h;
    body.on_ground = e.on_ground;
    body.y_rot = e.y_rot;
    body.x_rot = e.x_rot;
    body.y_body_rot = e.y_rot;
    body.eid = e.eid;
    body.tick_count = e.tick_count();
    body.is_baby = mob.age < 0;
    body.age = mob.age;
    body
}

/// `Sniffer.calculateDigPosition` (`Sniffer`): five attempts of
/// `LandRandomPos.getPos(this, 10 + 2 * idx, 3)`, each mapped to its block
/// (`containing`), gated by the world border, moved to the block below and
/// filtered by [`can_dig_cell`].
pub fn calculate_dig_position(server: &mut beichen_state::ServerState, eid: i32) -> Option<BlockPos> {
    let level = server.entity_level(eid);
    let border = server.level(level).border.clone();
    let game_time = server.level(level).world_ticks.game_time();
    let (world, e) = server.entity_and_world_mut(eid)?;
    let body = match &e.data {
        EntData::Mob(mob) => live_body(e, mob),
        _ => return None,
    };
    let NonPlayerEntity { data, random, .. } = e;
    let EntData::Mob(mob) = data else { return None };
    let MobData { ai, variant, .. } = &mut **mob;
    let MobVariant::Sniffer { explored, .. } = variant else { return None };
    let view = BlockWorld::new(world, game_time);
    let mut rng = MobRng(random);
    dig_position_in(&view, &body, &mut ai.navigation, &mut rng, explored, &border)
}

/// [`calculate_dig_position`] over an explicit block view, mob body, navigation,
/// random stream, explored memory and border. Pure in its inputs, so the
/// unit tests can drive it with a fixed stream.
pub fn dig_position_in(
    view: &dyn MobWorld,
    body: &PathMob,
    nav: &mut PathNavigation,
    rng: &mut dyn RandomSource,
    explored: &[BlockPos],
    border: &beichen_world::border::WorldBorderState,
) -> Option<BlockPos> {
    for idx in 0..5 {
        let Some(land) = LandRandomPos::get_pos(body, view, &mut *rng, 10 + 2 * idx, 3) else {
            continue;
        };
        let stand = BlockPos::new(land.x.floor() as i32, land.y.floor() as i32, land.z.floor() as i32);
        if !border.is_within(stand) {
            continue;
        }
        let below = BlockPos::new(stand.x, stand.y - 1, stand.z);
        if can_dig_cell(view, body, nav, explored, below) {
            return Some(below);
        }
    }
    None
}

/// `Sniffer.canDig(BlockPos)` for one explicit cell, as a test seam: the
/// tag, explored and reachability gates of [`calculate_dig_position`].
pub fn can_dig_at(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos) -> bool {
    let level = server.entity_level(eid);
    let game_time = server.level(level).world_ticks.game_time();
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return false };
    let body = match &e.data {
        EntData::Mob(mob) => live_body(e, mob),
        _ => return false,
    };
    let NonPlayerEntity { data, .. } = e;
    let EntData::Mob(mob) = data else { return false };
    let MobData { ai, variant, .. } = &mut **mob;
    let MobVariant::Sniffer { explored, .. } = variant else { return false };
    let view = BlockWorld::new(world, game_time);
    can_dig_cell(&view, &body, &mut ai.navigation, explored, pos)
}

/// `Sniffer.canDig()` (`Sniffer`): the gates on the mob, then
/// `canDig(getHeadBlock().below())`.
pub fn can_dig(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    // `Sniffer.canDig()` (`Sniffer`): `!isTempted()` first.
    if tempting_player(server, eid).is_some() {
        return false;
    }
    let level = server.entity_level(eid);
    let game_time = server.level(level).world_ticks.game_time();
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return false };
    let head = head_block_at(e.feet_pos(), e.x_rot, e.y_rot);
    let below = BlockPos::new(head.x, head.y - 1, head.z);
    let riding = e.vehicle.is_some();
    let body = match &e.data {
        EntData::Mob(mob) => live_body(e, mob),
        _ => return false,
    };
    if body.is_panicking || body.is_baby || body.in_water || !body.on_ground || riding {
        return false;
    }
    let NonPlayerEntity { data, .. } = e;
    let EntData::Mob(mob) = data else { return false };
    let MobData { ai, variant, .. } = &mut **mob;
    let MobVariant::Sniffer { explored, .. } = variant else { return false };
    let view = BlockWorld::new(world, game_time);
    can_dig_cell(&view, &body, &mut ai.navigation, explored, below)
}

/// `Attributes.TEMPT_RANGE` default (`Attributes`, 10.0); the sniffer does not override it.
const TEMPT_RANGE: f64 = 10.0;

/// `TemptingSensor.doTick` (`TemptingSensor`) for `FOOD_TEMPTATIONS`
/// (`TemptingSensor.forAnimal`, `isFood` = `#minecraft:sniffer_food`): the nearest player
/// that is not a spectator, passes `TEMPT_TARGETING` (`forNonCombat().ignoreLineOfSight()`
/// within the body's `TEMPT_RANGE`), holds a sniffer food in either hand, and is not a
/// passenger of the sniffer. `None` is the erased `TEMPTING_PLAYER` memory.
pub fn tempting_player(server: &mut beichen_state::ServerState, eid: i32) -> Option<i32> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(_) = &e.data else { return None };
    let from = e.feet_pos();
    let passengers = e.passengers.clone();
    let level = server.entity_level(eid);
    let targeting = mc_ai::targeting::TargetingConditions::for_non_combat()
        .ignore_line_of_sight()
        .range(TEMPT_RANGE);
    let mut candidates: Vec<(f64, i32)> = Vec::new();
    for p in server.players().players.values() {
        if p.level != level
            || p.gamemode == beichen_player::GAMEMODE_SPECTATOR
            || passengers.contains(&p.eid)
        {
            continue;
        }
        if !targeting.test_pos(from, &crate::mobs::player_entity_ref(p), true) {
            continue;
        }
        let d2 = (p.pos.x - from.x).powi(2) + (p.pos.y - from.y).powi(2) + (p.pos.z - from.z).powi(2);
        candidates.push((d2, p.eid));
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    candidates
        .into_iter()
        .map(|(_, pid)| pid)
        .find(|&pid| {
            crate::mobs::interact::held_is_in_tag(server, pid, 0, SNIFFER_FOOD)
                || crate::mobs::interact::held_is_in_tag(server, pid, 1, SNIFFER_FOOD)
        })
}

/// `ItemTags.SNIFFER_FOOD` (`TemptingSensor.forAnimal` → `Sniffer.isFood`).
const SNIFFER_FOOD: &str = "minecraft:sniffer_food";

/// `Sniffer.canSniff()` (`Sniffer`): not tempted, panicking, in
/// water, in love, leashed or riding, and on the ground.
fn can_sniff(e: &NonPlayerEntity) -> bool {
    let EntData::Mob(mob) = &e.data else { return false };
    e.on_ground
        && !mob.ai.state.in_water
        && !mob.ai.state.is_panicking
        && mob.in_love == 0
        && mob.leash.is_none()
        && e.vehicle.is_none()
}

/// `Sniffer.storeExploredPosition` (`Sniffer`): newest first,
/// capped at 20.
fn store_explored(explored: &mut Vec<BlockPos>, pos: BlockPos) {
    explored.insert(0, pos);
    explored.truncate(20);
}

/// `Behavior.tryStart`'s duration draw (`Behavior`): the level
/// stream, `min + nextInt(max + 1 - min)`.
fn roll(server: &mut beichen_state::ServerState, min: i32, max: i32) -> i32 {
    let span = (max + 1 - min).max(1);
    min + server.game_rng().next_int(span)
}

/// The sniff cycle and the seed drop.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    // Read the snapshot. `Option` on the whole arm keeps the non-sniffer and
    // dead cases out of the state machine.
    let Some(e) = server.entity_of(eid) else { return };
    let EntData::Mob(mob) = &e.data else { return };
    if mob.living.dead {
        return;
    }
    // `TemptingSensor` runs before the brain (`Brain.tick` → sensors), so `isTempted` reads
    // this tick's `TEMPTING_PLAYER`.
    let tempting = tempting_player(server, eid);
    let Some(e) = server.entity_of(eid) else { return };
    let EntData::Mob(mob) = &e.data else { return };
    let MobVariant::Sniffer {
        state,
        state_timer,
        state_duration,
        drop_seed_at_tick,
        sniff_cooldown,
        happy,
        sniffing_target,
        ..
    } = mob.variant
    else {
        return;
    };
    let now = e.tick_count();
    let tempted = tempting.is_some();
    let can_sniff_now = can_sniff(e) && !tempted;
    let baby = mob.age < 0;
    let feet = e.feet_pos();

    let mut state = state;
    let mut timer = state_timer + 1;
    let mut dur = state_duration;
    let mut drop_at = drop_seed_at_tick;
    let mut cooldown = (sniff_cooldown - 1).max(0);
    let mut happy = happy;
    let mut target: Option<BlockPos> = sniffing_target;
    let mut sounds: Vec<&'static str> = Vec::new();
    let mut digging_event = false;
    let mut drop_now = false;
    let mut walk_to_cell: Option<BlockPos> = None;
    let mut stop_walk = false;
    let mut store: Option<BlockPos> = None;

    // The `Sniffer.tick` digging branch: the gift table drops on the exact
    // tick the countdown was armed for (`Sniffer`).
    if state == STATE_DIGGING && drop_at == now {
        drop_now = true;
    }

    match state {
        STATE_IDLING => {
            if happy && can_sniff_now {
                state = STATE_FEELING_HAPPY;
                timer = 0;
                dur = roll(server, HAPPY_MIN, HAPPY_MAX);
                sounds.push("minecraft:entity.sniffer.happy");
            } else if cooldown == 0 && can_sniff_now && !baby {
                // `RunOne` over the idle behaviours (weights 2/1/1/1/1/2). The
                // 1-weight Scenting and Sniffing entries are modelled; the
                // rest idle.
                let pick = server.game_rng().next_int(8);
                match pick {
                    2 => {
                        // `onScentingStart`: pitch 1.3 only for babies, and the
                        // idle pick is gated on `!baby`, so 1.0 here.
                        state = STATE_SCENTING;
                        timer = 0;
                        dur = roll(server, SNIFF_MIN, SNIFF_MAX);
                        sounds.push("minecraft:entity.sniffer.scenting");
                    }
                    3 => {
                        state = STATE_SNIFFING;
                        timer = 0;
                        dur = roll(server, SNIFF_MIN, SNIFF_MAX);
                        sounds.push("minecraft:entity.sniffer.sniffing");
                    }
                    _ => {}
                }
            }
        }
        STATE_FEELING_HAPPY => {
            if timer >= dur {
                state = STATE_IDLING;
                timer = 0;
                happy = false;
            }
        }
        STATE_SCENTING => {
            if timer >= dur || !can_sniff_now {
                state = STATE_IDLING;
                timer = 0;
            }
        }
        STATE_SNIFFING => {
            if !can_sniff_now {
                state = STATE_IDLING;
                timer = 0;
            } else if timer >= dur {
                // `Sniffing.stop` (finished): IDLING, then the dig cell and
                // `WALK_TARGET` (`SnifferAi`).
                state = STATE_IDLING;
                timer = 0;
                match calculate_dig_position(server, eid) {
                    Some(cell) => {
                        state = STATE_SEARCHING;
                        timer = 0;
                        dur = SEARCH_TICKS;
                        target = Some(cell);
                        walk_to_cell = Some(cell);
                    }
                    None => {}
                }
            }
        }
        STATE_SEARCHING => {
            let arrived = server
                .entity_of(eid)
                .map(|e| match &e.data {
                    EntData::Mob(m) => m.ai.navigation.is_done(),
                    _ => true,
                })
                .unwrap_or(true);
            if !can_sniff_now || timer >= dur || (arrived && timer > 1) {
                // `Searching.stop`: `SNIFFER_DIGGING` when `canDig() && canSniff()`.
                stop_walk = true;
                target = None;
                timer = 0;
                state = STATE_IDLING;
                if can_sniff_now && can_dig(server, eid) {
                    state = STATE_DIGGING;
                    dur = roll(server, DIG_MIN, DIG_MAX);
                    drop_at = now + DROP_SEED_OFFSET;
                    digging_event = true;
                }
            }
        }
        STATE_DIGGING => {
            if !can_sniff_now || !can_dig(server, eid) {
                // `Digging.canStillUse` fails: `resetSniffing`.
                state = STATE_IDLING;
                timer = 0;
                stop_walk = true;
                target = None;
            } else if timer >= dur {
                // `Digging.stop` (timed out): `SNIFF_COOLDOWN`; `FinishedDigging`
                // then runs as `RISING` (`transitionTo` plays digging_stop).
                cooldown = SNIFF_COOLDOWN_TICKS;
                state = STATE_RISING;
                timer = 0;
                dur = RISING_TICKS;
                sounds.push("minecraft:entity.sniffer.digging_stop");
            }
        }
        STATE_RISING => {
            if timer >= dur {
                // `FinishedDigging.stop` → `onDiggingComplete(true)`.
                state = STATE_IDLING;
                timer = 0;
                happy = true;
                store = Some(on_position(server, eid));
            }
        }
        _ => {
            state = STATE_IDLING;
            timer = 0;
        }
    }

    // `Sniffer.onDiggingStart` arms the drop countdown at `tickCount + 120`
    // (`Sniffer`); the state branch above set `drop_at` already.
    // `FollowTemptation.tick` (`FollowTemptation`): while tempted and idle, walk to the
    // holder until within the close-enough distance (`SnifferAi`), then stop.
    // `FollowTemptation.tick` (`FollowTemptation`): an entity walk target (the holder,
    // `EntityTracker`) at the sniffer's speed with a close-enough distance of 2 (`WalkTarget(..., 2)`).
    let mut walk_to_player: Option<Vec3> = None;
    if let (Some(pid), STATE_IDLING) = (tempting, state) {
        if let Some(player) = server.players().players.get(&pid) {
            let close = if baby { 2.5 } else { 3.5 };
            let d2 = (player.pos.x - feet.x).powi(2)
                + (player.pos.y - feet.y).powi(2)
                + (player.pos.z - feet.z).powi(2);
            if d2 < close * close {
                stop_walk = true;
            } else {
                walk_to_player = Some(player.pos);
            }
        }
    }
    // Walking: point the navigation at the dig cell on entering SEARCHING.
    if let Some(cell) = walk_to_cell {
        walk_to(server, eid, cell);
    } else if let Some(target) = walk_to_player {
        walk_to_entity(server, eid, target, FOLLOW_CLOSE_ENOUGH);
    }
    if stop_walk {
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                mob.ai.navigation.stop();
            }
        }
    }

    // Write the memories back; push the synched state on a change.
    let prev = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Sniffer { state, .. } => Some(state),
            _ => None,
        },
        _ => None,
    });
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Sniffer {
                state: s,
                state_timer,
                state_duration,
                drop_seed_at_tick,
                sniff_cooldown,
                happy: h,
                sniffing_target,
                explored,
            } = &mut mob.variant
            {
                *s = state;
                *state_timer = timer;
                *state_duration = dur;
                *drop_seed_at_tick = drop_at;
                *sniff_cooldown = cooldown;
                *h = happy;
                *sniffing_target = target;
                if let Some(p) = store {
                    store_explored(explored, p);
                }
            }
        }
    }
    if prev != Some(state) {
        // `Sniffer.onSyncedDataUpdated(DATA_STATE)` ends with
        // `this.refreshDimensions()` (`Sniffer`), and
        // `Entity.refreshDimensions` calls `reapplyPosition()` so the box
        // stays anchored at the same feet point (`Entity`).
        // This port stores `Entity.pos` as the box CENTER, so a height change
        // moves the feet unless the center is shifted by half the delta:
        // entering DIGGING shrinks the box from 1.75 to 1.35
        // (`Sniffer`), which lifts the feet by 0.2, clears
        // `onGround`, and makes `canDig()`/`canSniff()` fail on the very next
        // tick — the sniffer then reset the sniff cycle instead of digging.
        if let Some(e) = server.entity_of_mut(eid) {
            // The base box scaled by `getAgeScale()` (`LivingEntity`,
            // 0.5 for a baby sniffer), so the delta is right for both ages.
            let baby = match &e.data {
                EntData::Mob(m) => m.age < 0,
                _ => false,
            };
            let age_scale = if baby { 0.5 } else { 1.0 };
            let before = sniffer_dim_height(prev) * age_scale;
            let after = sniffer_dim_height(Some(state)) * age_scale;
            if before != after {
                e.pos.y += (after - before) as f64 / 2.0;
            }
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                18,
                mc_protocol::metadata::EntityDataValue::SnifferState(state),
            ));
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                19,
                mc_protocol::metadata::EntityDataValue::Int(drop_at),
            ));
        }
    }

    let pos = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
    if digging_event {
        crate::entities::broadcast_entity_event(server, eid, mc_data::entity_event::SNIFFER_DIGGING_SOUND);
    }
    for name in sounds {
        crate::entities::broadcast_sound(server, server.entity_level(eid), name, pos, SoundSource::Neutral, 1.0, 1.0);
    }
    if drop_now {
        drop_seeds(server, eid);
    }
}

/// The box height the sniffer state selects (`Sniffer.getDefaultDimensions`,
/// `Sniffer`: DIGGING is `DIGGING_DIMENSIONS`, 1.35).
fn sniffer_dim_height(state: Option<i32>) -> f32 {
    if state == Some(STATE_DIGGING) { 1.35 } else { 1.75 }
}

/// `Sniffer.onDiggingComplete` stores the block the sniffer stands on.
fn on_position(server: &beichen_state::ServerState, eid: i32) -> BlockPos {
    let feet = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
    BlockPos::new(feet.x.floor() as i32, (feet.y - 1.0e-5).floor() as i32, feet.z.floor() as i32)
}

/// `WALK_TARGET` at 1.25: point the navigation at `cell`. The navigation tick
/// in `mob_ai_step` then steers the body along the path.
fn walk_to(server: &mut beichen_state::ServerState, eid: i32, cell: BlockPos) {
    let level = server.entity_level(eid);
    let game_time = server.level(level).world_ticks.game_time();
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
    let body = match &e.data {
        EntData::Mob(mob) => live_body(e, mob),
        _ => return,
    };
    let NonPlayerEntity { data, .. } = e;
    let EntData::Mob(mob) = data else { return };
    let view = BlockWorld::new(world, game_time);
    let MobData { ai, .. } = &mut **mob;
    let path = ai.navigation.create_path(&view, &body, cell, 0);
    ai.navigation.move_to(&view, &body, path, SNIFFING_SPEED);
}

/// `WalkTarget(EntityTracker(holder), 1.25, 2)` (`FollowTemptation`): the path to the
/// holder's position, ending once within `reach` blocks.
fn walk_to_entity(server: &mut beichen_state::ServerState, eid: i32, target: Vec3, reach: i32) {
    let level = server.entity_level(eid);
    let game_time = server.level(level).world_ticks.game_time();
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
    let body = match &e.data {
        EntData::Mob(mob) => live_body(e, mob),
        _ => return,
    };
    let NonPlayerEntity { data, .. } = e;
    let EntData::Mob(mob) = data else { return };
    let view = BlockWorld::new(world, game_time);
    let MobData { ai, .. } = &mut **mob;
    let path = ai.navigation.create_path_xyz(&view, &body, target.x, target.y, target.z, reach);
    ai.navigation.move_to(&view, &body, path, SNIFFING_SPEED);
}

/// `FollowTemptation`'s close-enough distance for the walk target (`FollowTemptation`).
const FOLLOW_CLOSE_ENOUGH: i32 = 2;

/// `Sniffer.dropSeed` (`Sniffer`): the `sniffer_digging` gift
/// table at the head block with the default pick-up delay, and the
/// `SNIFFER_DROP_SEED` sound.
fn drop_seeds(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(head) = server.entity_of(eid).map(|e| head_block_at(e.feet_pos(), e.x_rot, e.y_rot)) else {
        return;
    };
    let level = server.entity_level(eid);
    let tables = server.core().loot_tables.clone();
    let enchantments = server.core().enchantments.clone();
    let sequence = tables.named_random_sequence("minecraft:gameplay/sniffer_digging");
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(level).world.level_dat.time_of_day;
    let mut stream = server.take_loot_stream(level, sequence.as_deref());
    let info = crate::mobs::mob_entity_info(server, eid);
    let ctx = mc_loot::LootContext {
        item_modifiers: Some(&server.core().item_modifiers),
        predicates: Some(&server.core().predicates),
        this_entity: info.as_ref(),
        origin: server.entity_of(eid).map(|e| {
            let p = e.feet_pos();
            [p.x, p.y, p.z]
        }),
        raining: Some(raining),
        thundering: Some(thundering),
        day_time: Some(day_time),
        ..Default::default()
    };
    let drops = tables.named_table_drops_with_enchantments(
        "minecraft:gameplay/sniffer_digging",
        &ctx,
        &enchantments,
        &mut stream.rng(),
    );
    server.put_loot_stream(level, stream);
    // `Sniffer.dropSeed` (`Sniffer`): `new ItemEntity(level, head.getX(), head.getY(),
    // head.getZ(), stack)` at the head BLOCK's coordinates (a bare constructor), then
    // `setDefaultPickUpDelay()` (10). No scatter.
    let at = Vec3::new(head.x as f64, head.y as f64, head.z as f64);
    for stack in drops {
        crate::entities::spawn_item_ctor(server, level, at, 10, stack);
    }
    let pos = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
    crate::entities::broadcast_sound(server, level, "minecraft:entity.sniffer.drop_seed", pos, SoundSource::Neutral, 1.0, 1.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_points_south_at_zero_yaw() {
        let f = mc_ai::mth::direction_from_rotation(0.0, 0.0);
        assert!((f.z - 1.0).abs() < 1e-6 && f.x.abs() < 1e-6 && f.y.abs() < 1e-6, "{f:?}");
    }

    #[test]
    fn explored_memory_keeps_twenty_newest_first() {
        let mut v = Vec::new();
        for i in 0..25 {
            store_explored(&mut v, BlockPos::new(i, 0, 0));
        }
        assert_eq!(v.len(), 20);
        assert_eq!(v[0], BlockPos::new(24, 0, 0));
        assert_eq!(v[19], BlockPos::new(5, 0, 0));
    }
}

#[cfg(test)]
mod dig_position_tests {
    use super::*;
    use mc_ai::{GridWorld, SimpleRng};
    use mc_physics::BlockGetter;

    /// A dirt floor at y=200 (air above), as the test platform's diggable
    /// layer: every standing cell within reach has a diggable block below.
    fn dirt_floor() -> GridWorld {
        let mut w = GridWorld::new();
        for x in -25..=25 {
            for z in -25..=25 {
                w.set(x, 200, z, "minecraft:dirt");
            }
        }
        w
    }

    /// A standing sniffer at the centre of the floor.
    fn body() -> PathMob {
        let mut b = PathMob::default();
        b.pos = Vec3::new(0.5, 201.0, 0.5);
        b.bb_width = 1.9;
        b.bb_height = 1.75;
        b.on_ground = true;
        b.eid = 1;
        b.follow_range = 16.0;
        b.movement_speed = 0.1;
        b
    }

    fn pick(seed: u64) -> Option<BlockPos> {
        let world = dirt_floor();
        let mut nav = PathNavigation::ground(16.0);
        let mut rng = SimpleRng::new(seed);
        dig_position_in(
            &world,
            &body(),
            &mut nav,
            &mut rng,
            &[],
            &beichen_world::border::WorldBorderState::default(),
        )
    }

    /// The same random stream picks the same cell (a pure function of its
    /// inputs); the picked cell is diggable and on the floor.
    #[test]
    fn fixed_stream_picks_a_pinned_diggable_cell() {
        let first = pick(7).expect("a diggable cell on the dirt floor");
        assert_eq!(pick(7), Some(first), "the same stream picks the same cell");
        assert_eq!(first.y, 200, "the dig cell is the floor block");
        assert!(dirt_floor().block_state(first).is_in_tag(DIGGABLE_TAG), "the cell is diggable");
        assert_eq!(first, PINNED_CELL_SEED_7, "the pinned cell for stream 7");
    }

    /// `explored` removes the picked cell from the candidates.
    #[test]
    fn explored_cell_is_skipped_for_the_same_stream() {
        let first = pick(7).expect("first cell");
        let world = dirt_floor();
        let mut nav = PathNavigation::ground(16.0);
        let mut rng = SimpleRng::new(7);
        let next = dig_position_in(
            &world,
            &body(),
            &mut nav,
            &mut rng,
            &[first],
            &beichen_world::border::WorldBorderState::default(),
        );
        assert_ne!(next, Some(first), "an explored cell is never picked");
    }

    /// Pinned by running the stream-7 search once (regression pin, not a
    /// vanilla value: entity RNG is not seeded from the world seed).
    const PINNED_CELL_SEED_7: BlockPos = BlockPos::new(-8, 200, -9);
}
