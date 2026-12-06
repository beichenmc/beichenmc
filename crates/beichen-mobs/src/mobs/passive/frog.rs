//! Frog — `Frog`, `FrogAi`
//! and `ShootTongue`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! The vanilla frog is brain-driven (`FrogAi.getActivities`,
//! `FrogAi`). The port keeps the three server-visible behaviours:
//!
//! - **Tongue** (`Activity.TONGUE` → `ShootTongue`, `ShootTongue`).
//!   When a `FROG_FOOD` entity (`#minecraft:frog_food`: small slimes and magma
//!   cubes, `Frog.canEat`, `Frog`) is within the 10-block
//!   detection distance (`FrogAttackablesSensor`), the frog walks at it,
//!   and once closer than `EATING_DISTANCE` (1.75) it plays the tongue sound,
//!   takes the `USING_TONGUE` pose, yanks the victim towards itself at 0.75,
//!   waits out the 6-tick catch animation and `doHurtTarget`s it
//!   (`ShootTongue.eatEntity`). The kill's damage source is the
//!   frog, so the `magma_cube` loot table's
//!   `source_entity: minecraft:frog` arm decides the froglight variant from
//!   the frog's `frog/variant` component (`entities/magma_cube.json`).
//! - **Lay spawn** (`Activity.LAY_SPAWN` → `TryLaySpawnOnFluidNearLand`,
//!   `TryLaySpawnOnFluidNearLand`). `Frog.spawnChildFromBreeding`
//!   sets `IS_PREGNANT` (`Frog`); on the next ground tick the
//!   frog places a `frogspawn` block on the first horizontal neighbour of the
//!   block below it whose fluid is `#supports_frogspawn` (water), plays
//!   `entity.frog.lay_spawn` and clears `IS_PREGNANT`. The block's hatch arm
//!   lives in `FrogspawnBlock` (owned by the `wt/surv16` slice).
//! - **Land near liquid** (`Activity.LAY_SPAWN`'s `TryFindLandNearLiquid(8, 1.0,
//!   FROG_TRIES_TO_FIND_LAND_NEAR)`, `FrogAi`): a pregnant frog out of water
//!   with no walk target walks to land beside water ([`super::liquid_search`]).
//! - **Long jump** (`Activity.LONG_JUMP` → `LongJumpToPreferredBlock` with
//!   `TIME_BETWEEN_LONG_JUMPS` 100..=140, height 2 and width 4,
//!   `FrogAi`), through the shared port in
//!   [`super::long_jump`]: the `#minecraft:frog_prefer_jump_to` chance roll on
//!   the mob's own stream, the preferred-block candidate filter with its
//!   insertion-order fallback, `FrogAi.isAcceptableLandingSpot` (fluid-free
//!   target/below/above plus the tagged/TRAPDOOR escape arms), the shuffled
//!   angle search and the `LongJumpMidJump` landing with `FROG_STEP`.
//!
//! The variant is selected from the biome at spawn (`Frog.finalizeSpawn` →
//! `VariantUtils.selectVariantToSpawn`, `Frog`):
//! `#minecraft:spawns_warm_variant_frogs` → warm, `..._cold_...` → cold, else
//! temperate.
//!
//! Documented omissions:
//! - `pickCandidate`'s `navigation.createPath(target, 0, 8)` refusal
//!   (`LongJumpToRandomPos`) is not probed on the frog path: the
//!   landing filter already rejects cells whose path type carries a malus.
//! - `Croak` (`Croak`) is a pose-only animation; the port keeps the
//!   timer but sends no pose (`CROAKING` has no server-side reader).
//! - `TryFindLand`/`TryFindLandNearLiquid` (`FrogAi`, the frog's water-avoidance walks)
//!   are the shared navigation's job; the frog's `AmphibiousPathNavigation`
//!   already handles water.
//! - `ShootTongue.addUnreachableTargetToMemory`'s
//!   `UNREACHABLE_TONGUE_TARGETS` list is not kept: the port re-checks the
//!   reach on each attempt instead of remembering failures for 100 ticks.
//!
//! Perf: the prey search is `server.players` (O(P), always empty for frogs)
//! plus a scan of the level's store entities bounded by the 10-block
//! detection distance — only while the tongue state is idle, i.e. once every
//! few ticks per frog.

use beichen_world::LevelAccess as _;
use mc_ai::PathMob;
use mc_data::math::{BlockPos, Vec3};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use beichen_gameplay_world::WorldOps as _;
use beichen_state::misc_state::SoundSource;

/// `FrogAttackablesSensor.TARGET_DETECTION_DISTANCE`.
const TONGUE_DETECTION: f64 = 10.0;
/// `ShootTongue.EATING_DISTANCE` (`ShootTongue`).
const EATING_DISTANCE: f64 = 1.75;
/// `ShootTongue.EATING_MOVEMENT_FACTOR`: the victim is yanked at 0.75.
const EATING_MOVEMENT_FACTOR: f64 = 0.75;
/// `ShootTongue.CATCH_ANIMATION_DURATION`.
const CATCH_ANIMATION: i32 = 6;
/// `ShootTongue.TONGUE_ANIMATION_DURATION`.
const TONGUE_ANIMATION: i32 = 10;
/// `ShootTongue.TIME_OUT_DURATION`.
const TONGUE_TIMEOUT: i32 = 100;
/// `ShootTongue`'s walk-target refresh (`calculatePathCounter = 10`).
const PATH_REFRESH: i32 = 10;
/// `FrogAi.TIME_BETWEEN_LONG_JUMPS`.
pub const TIME_BETWEEN_LONG_JUMPS: (i32, i32) = (100, 140);
/// `FrogAi.MAX_LONG_JUMP_HEIGHT`/`MAX_LONG_JUMP_WIDTH`.
pub const MAX_LONG_JUMP_HEIGHT: i32 = 2;
pub const MAX_LONG_JUMP_WIDTH: i32 = 4;
/// `TryLaySpawnOnFluidNearLand`'s fluid tag.
const SUPPORTS_FROGSPAWN: &str = "minecraft:supports_frogspawn";
/// `#minecraft:frog_food` (`Frog.canEat`).
const FROG_FOOD: &str = "minecraft:frog_food";

/// `ShootTongue.State`.
const TONGUE_IDLE: i32 = 0;
const TONGUE_MOVE: i32 = 1;
const TONGUE_CATCH: i32 = 2;
const TONGUE_EAT: i32 = 3;
const TONGUE_DONE: i32 = 4;

/// `Frog.registerGoals` (`Frog`) — the brain owns the activity set; the
/// look goals keep the body tracking (the tongue target is the look override
/// in vanilla's `FrogLookControl`).
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    goals.add_goal(5, Box::new(mc_ai::goals::LookAtPlayerGoal::new(8.0)));
    goals.add_goal(6, Box::new(mc_ai::goals::RandomLookAroundGoal::new()));
}

/// `FrogVariant` ids (`FrogVariants`: temperate 0, warm 1, cold 2).
pub const VARIANT_TEMPERATE: i32 = 0;
pub const VARIANT_WARM: i32 = 1;
pub const VARIANT_COLD: i32 = 2;

/// `Frog.finalizeSpawn`'s `VariantUtils.selectVariantToSpawn` over the biome
/// tags (`Frog`): warm, cold, else temperate.
pub fn variant_for_biome(biome: &str) -> i32 {
    let id = mc_data::synced::biome_id(biome);
    if let Some(id) = id {
        if mc_data::tags::contains("minecraft:worldgen/biome", "minecraft:spawns_warm_variant_frogs", id) {
            return VARIANT_WARM;
        }
        if mc_data::tags::contains("minecraft:worldgen/biome", "minecraft:spawns_cold_variant_frogs", id) {
            return VARIANT_COLD;
        }
    }
    VARIANT_TEMPERATE
}

/// `Frog.finalizeSpawn` (`Frog`) for the live entity: the variant
/// from the biome at its feet plus `FrogAi.initMemories`.
pub fn finalize_spawn(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let level = e.level;
    let pos = BlockPos::new(
        e.feet_pos().x.floor() as i32,
        e.feet_pos().y.floor() as i32,
        e.feet_pos().z.floor() as i32,
    );
    let biome = crate::spawning::biome_name_at(server, level, pos);
    let variant = variant_for_biome(biome);
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Frog { variant: v, long_jump_cooldown, .. } = &mut mob.variant {
            *v = variant;
            // `FrogAi.initMemories` (`FrogAi`): the first tick arms
            // a negative cooldown.
            if *long_jump_cooldown < 0 {
                *long_jump_cooldown = 0;
            }
        }
    }
    // `DATA_VARIANT_ID` (18).
    let holder = match variant {
        VARIANT_WARM => "minecraft:warm",
        VARIANT_COLD => "minecraft:cold",
        _ => "minecraft:temperate",
    };
    let id = mc_data::synced::entry_id("minecraft:frog_variant", holder).unwrap_or(0) as i32;
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            18,
            mc_protocol::metadata::EntityDataValue::VariantHolder { kind: 27, holder: id },
        ));
    }
}

/// The frog's live AI body.
fn live_body(e: &beichen_player::entity::store::NonPlayerEntity, mob: &MobData) -> PathMob {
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

/// `Frog.canEat(LivingEntity)` (`Frog`): `entity instanceof AbstractCubeMob cubeMob && cubeMob.getSize() != 1
/// ? false : entity.is(FROG_FOOD)`. A cube whose size is not 1 is refused, and every other target is tag-checked.
fn can_eat(type_name: &str, cube_size: Option<i32>) -> bool {
    if cube_size.is_some_and(|size| size != 1) {
        return false;
    }
    let id = match mc_data::registry::protocol_id("minecraft:entity_type", type_name) {
        Some(id) => id as u16,
        None => return false,
    };
    mc_data::tags::contains("minecraft:entity_type", FROG_FOOD, id)
}

#[cfg(test)]
mod can_eat_tests {
    use super::can_eat;

    #[test]
    fn a_size_one_cube_food_is_eaten_and_a_bigger_one_is_refused() {
        // `frog_food` holds the slime and the magma cube (`tags.json`, `minecraft:frog_food`).
        assert!(can_eat("minecraft:slime", Some(1)), "a size-1 slime is food (Frog)");
        assert!(!can_eat("minecraft:slime", Some(2)), "a size-2 slime is refused (Frog)");
        assert!(can_eat("minecraft:magma_cube", Some(1)));
        assert!(!can_eat("minecraft:magma_cube", Some(4)));
    }

    #[test]
    fn a_non_food_entity_is_refused_whatever_its_size() {
        assert!(!can_eat("minecraft:cow", None), "a cow is not in frog_food");
        assert!(!can_eat("minecraft:cow", Some(1)));
    }
}

fn floor_i(v: f64) -> i32 {
    v.floor() as i32
}

fn feet_of(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(Vec3::new(p.pos.x, p.pos.y, p.pos.z));
    }
    server.entity_of(eid).map(|e| e.feet_pos())
}

/// `FrogAttackablesSensor`'s nearest-attackable search: the closest edible
/// entity inside `TONGUE_DETECTION`.
fn nearest_prey(server: &beichen_state::ServerState, eid: i32, feet: Vec3) -> Option<i32> {
    let level = server.entity_level(eid);
    let mut best: Option<(f64, i32)> = None;
    for e in server.level(level).entities.iter() {
        if e.removed || e.eid == eid {
            continue;
        }
        let EntData::Mob(m) = &e.data else { continue };
        if m.living.dead {
            continue;
        }
        let size = match m.variant {
            MobVariant::Slime { size, .. } | MobVariant::MagmaCube { size, .. } => Some(size),
            _ => None,
        };
        if !can_eat(m.type_name(), size) {
            continue;
        }
        let d = dist_sqr(feet, e.feet_pos());
        if d <= TONGUE_DETECTION * TONGUE_DETECTION && best.map(|(bd, _)| d < bd).unwrap_or(true) {
            best = Some((d, e.eid));
        }
    }
    best.map(|(_, id)| id)
}

fn dist_sqr(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

/// Point the navigation at `target`.
fn walk_to(server: &mut beichen_state::ServerState, eid: i32, body: &PathMob, target: Vec3, speed: f64) {
    let level = server.entity_level(eid);
    let game_time = server.level(level).world_ticks.game_time();
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
    let view = crate::mobs::long_jump::BlockView {
        world,
        game_time,
        rng: mc_ai::SimpleRng::new(game_time as u64),
    };
    let EntData::Mob(mob) = &mut e.data else { return };
    let path = mob
        .ai
        .navigation
        .create_path_xyz(&view, body, target.x, target.y, target.z, 0);
    mob.ai.navigation.move_to(&view, body, path, speed);
}

/// `ShootTongue.eatEntity`: the eat sound, then `doHurtTarget`
/// against the tongue target.
fn eat_entity(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let pos = feet_of(server, eid).unwrap_or_default();
    crate::entities::broadcast_sound(server, server.entity_level(eid), "minecraft:entity.frog.eat", pos, SoundSource::Neutral, 2.0, 1.0);
    let alive = server
        .entity_of(target)
        .map(|e| !e.removed)
        .unwrap_or(false);
    if !alive {
        return;
    }
    crate::mobs::do_hurt_target(server, eid, target);
}

/// `TryLaySpawnOnFluidNearLand`: place a `frogspawn` block on the
/// first horizontal neighbour of the block below the frog whose fluid or block
/// carries `#supports_frogspawn`, when the cell above it is air. Returns
/// whether a spawn was placed.
pub fn lay_spawn(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    if e.vehicle.is_some() {
        return false;
    }
    let (in_water, on_ground) = match &e.data {
        EntData::Mob(m) => (m.ai.state.in_water, e.on_ground),
        _ => return false,
    };
    if in_water || !on_ground {
        return false;
    }
    let level = e.level;
    let feet = e.feet_pos();
    let body = match &e.data {
        EntData::Mob(m) => live_body(e, m),
        _ => return false,
    };
    let _ = body;
    let below = BlockPos::new(
        floor_i(feet.x),
        floor_i(feet.y) - 1,
        floor_i(feet.z),
    );
    let world = &server.level(level).world;
    // `Direction.Plane.HORIZONTAL` order: NORTH, EAST, SOUTH, WEST (`Direction`).
    for (dx, dz) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
        let rel = BlockPos::new(below.x + dx, below.y, below.z + dz);
        let state = world.block_state(rel);
        // `level.getFluidState(relativePos).is(FluidTags.SUPPORTS_FROGSPAWN)`
        // — the tag holds only water (`tags.json`: `minecraft:fluid` →
        // `minecraft:supports_frogspawn` = [water]), and a water cell IS the
        // water fluid's source in this port's block model.
        let fluid_ok = state.block().name() == "minecraft:water";
        let block_ok = mc_data::tags::block_contains(SUPPORTS_FROGSPAWN, state.block().0);
        // `getCollisionShape(level, relativePos).getFaceShape(Direction.UP).isEmpty()`: no collision box reaches
        // the top face, so a full-top block is never a frogspawn support.
        let top_open = !state.collision_shape().iter().any(|b| b.max_y >= 1.0 - 1e-9);
        if !top_open || (!fluid_ok && !block_ok) {
            continue;
        }
        let spawn_pos = BlockPos::new(rel.x, rel.y + 1, rel.z);
        if !world.block_state(spawn_pos).is_air() {
            continue;
        }
        let Some(spawn_state) =
            mc_data::block::Block::from_name("minecraft:frogspawn").map(|b| b.default_state())
        else {
            return false;
        };
        server.level_mut(level).world.set_block(spawn_pos, spawn_state);
        // `level.gameEvent(GameEvent.BLOCK_PLACE, spawnPos, Context.of(body, newState))`
        // (`TryLaySpawnOnFluidNearLand`).
        let spawn_center = Vec3::new(spawn_pos.x as f64 + 0.5, spawn_pos.y as f64 + 0.5, spawn_pos.z as f64 + 0.5);
        server.level_ctx(level).game_event(
            beichen_world::game_event::GameEvent::BLOCK_PLACE,
            spawn_center,
            beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
        );
        // `level.playSound(null, body, FROG_LAY_SPAWN, SoundSource.BLOCKS, 1.0F, 1.0F)`
        // plays at the body, on the BLOCKS source (ordinal 4).
        crate::entities::broadcast_sound(server, level, "minecraft:entity.frog.lay_spawn", feet, SoundSource::Blocks, 1.0, 1.0);
        return true;
    }
    false
}

/// `LongJumpToPreferredBlock` with `FrogAi.isAcceptableLandingSpot`, through
/// the shared behaviour module (the same port the goat uses): the candidate
/// list from `BlockPos.betweenClosed`, one `WeightedRandom` draw per call, the
/// `#minecraft:frog_prefer_jump_to` filter, the four-angle vector search and
/// the trajectory collision check.
fn pick_long_jump(
    state: &mut crate::mobs::long_jump::LongJumpState,
    view: &crate::mobs::long_jump::BlockView<'_>,
    body: &PathMob,
    random: &mut dyn mc_ai::RandomSource,
    game_time: i64,
    max_velocity: f64,
) -> Option<Vec3> {
    let cfg = crate::mobs::long_jump::FROG_JUMP;
    // `LongJumpToRandomPos.start` runs on the behaviour's first
    // tick; the port re-seeds when nothing is pending.
    if state.initial_position.is_none() {
        crate::mobs::long_jump::start(state, body.pos, body.block_position(), &cfg, random);
    }
    // `Frog` keeps the standing box for `Pose.LONG_JUMPING` (`Frog`
    // only drives the animation states), so the trajectory check uses it.
    let dims = (body.bb_width, body.bb_height);
    // `pickCandidate`'s `navigation.createPath(target, 0, 8)` refusal needs the
    // mutable navigation the frog's `pre_tick` also uses; the frog's landing
    // filter already rejects unreachable cells through the path-type malus, so
    // the probe runs on the next tick's search (documented in the module docs).
    let mut no_reach = |_target: BlockPos| false;
    match crate::mobs::long_jump::tick(
        state,
        &cfg,
        view,
        body,
        random,
        game_time,
        max_velocity,
        dims,
        0.0,
        &mut no_reach,
    ) {
        crate::mobs::long_jump::JumpTick::Launch(v) => Some(v),
        crate::mobs::long_jump::JumpTick::Idle => None,
    }
}

/// The variant write-back shared by the machine's exits.
fn write_frog_state(
    server: &mut beichen_state::ServerState,
    eid: i32,
    long_jump_cooldown: i32,
    tongue_state: i32,
    tongue_ticks: i32,
    pregnant: bool,
) {
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Frog {
            long_jump_cooldown: lj,
            tongue_state: ts,
            tongue_ticks: tt,
            pregnant: p,
            ..
        } = &mut mob.variant
        {
            *lj = long_jump_cooldown;
            *ts = tongue_state;
            *tt = tongue_ticks;
            *p = pregnant;
        }
    }
}

/// The per-tick frog machine: the tongue, the spawn laying and the long jump.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let EntData::Mob(mob) = &e.data else { return };
    if mob.living.dead {
        return;
    }
    let MobVariant::Frog {
        mut long_jump_cooldown,
        mut tongue_state,
        mut tongue_ticks,
        mut tongue_target,
        mut pregnant,
        ..
    } = mob.variant
    else {
        return;
    };
    let level = e.level;
    let on_ground = e.on_ground;
    let in_water = mob.ai.state.in_water;
    let in_lava = mob.ai.state.in_lava;
    let panicking = mob.ai.state.is_panicking;
    let feet = e.feet_pos();
    let body = live_body(e, mob);
    let here = body.block_position();

    // `CountDownCooldownTicks(LONG_JUMP_COOLDOWN_TICKS)` (`FrogAi`).
    if long_jump_cooldown < 0 {
        let (lo, hi) = TIME_BETWEEN_LONG_JUMPS;
        long_jump_cooldown = {
            let mut rng = server.game_rng();
            lo + rng.next_int(hi - lo + 1)
        };
    }
    long_jump_cooldown = (long_jump_cooldown - 1).max(0);

    // --- TONGUE (`Activity.TONGUE`, `FrogAi`) -----------------
    // `ShootTongue` (`ShootTongue`) under `Brain.tick`: a behaviour is
    // started (`tryStart`) before the running ones tick (`Brain`), so
    // the start tick is also the first `ShootTongue.tick`. A stop (`doStop`) runs
    // on the tick after `DONE`, once `canStillUse` is false.
    if tongue_state == TONGUE_IDLE && !panicking && !pregnant {
        // `StartAttacking` + `ShootTongue.checkExtraStartConditions`
        // (`ShootTongue`): a reachable edible target.
        if let Some(target) = nearest_prey(server, eid, feet) {
            let tp = feet_of(server, target).unwrap_or(feet);
            tongue_state = TONGUE_MOVE;
            tongue_ticks = 0;
            tongue_target = Some(target);
            // `BehaviorUtils.lookAtEntity` + `WALK_TARGET` at 2.0.
            walk_to(server, eid, &body, tp, 2.0);
            if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
                if let MobVariant::Frog { tongue_target: tt, .. } = &mut mob.variant {
                    *tt = Some(target);
                }
            }
            // `setTongueTarget` (`Frog`).
            if let Some(e) = server.entity_of_mut(eid) {
                e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                    19,
                    mc_protocol::metadata::EntityDataValue::OptionalUnsignedInt(Some(target as u32)),
                ));
            }
        }
    }
    match tongue_state {
        TONGUE_MOVE => {
            // `ShootTongue.tick`'s MOVE_TO_TARGET (`ShootTongue`). A
            // vanished target ends the behaviour without an early return, so the
            // state write-back below still runs.
            let tp = tongue_target.and_then(|t| feet_of(server, t));
            let Some(tp) = tp else {
                tongue_state = TONGUE_IDLE;
                tongue_ticks = 0;
                if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
                    if let MobVariant::Frog { tongue_target: tt, .. } = &mut mob.variant {
                        *tt = None;
                    }
                }
                write_frog_state(server, eid, long_jump_cooldown, tongue_state, tongue_ticks, pregnant);
                return;
            };
            let target = tongue_target.unwrap_or(-1);
            let d = dist_sqr(feet, tp).sqrt();
            if d < EATING_DISTANCE {
                // The catch arm: the tongue sound, the USING_TONGUE pose and
                // the 0.75 pull towards the frog.
                crate::entities::broadcast_sound(
                    server,
                    level,
                    "minecraft:entity.frog.tongue",
                    feet,
                    SoundSource::Neutral,
                    2.0,
                    1.0,
                );
                crate::entities::set_pose(server, eid, beichen_player::pose::USING_TONGUE);
                // `target.setDeltaMovement(target.position().vectorTo(
                // body.position()).normalize().scale(0.75))`.
                let dx = feet.x - tp.x;
                let dy = feet.y - tp.y;
                let dz = feet.z - tp.z;
                let len = (dx * dx + dy * dy + dz * dz).sqrt();
                if len > 1.0e-6 {
                    let v = Vec3::new(
                        dx / len * EATING_MOVEMENT_FACTOR,
                        dy / len * EATING_MOVEMENT_FACTOR,
                        dz / len * EATING_MOVEMENT_FACTOR,
                    );
                    if let Some(e) = server.entity_of_mut(target) {
                        e.vel = v;
                    }
                }
                tongue_state = TONGUE_CATCH;
                tongue_ticks = 0;
            } else {
                // `calculatePathCounter` starts at 10 in `start` and drops by one each
                // MOVE tick; at 0 the walk target is refreshed and the counter returns
                // to 10. Ticks since start: refreshes at 10, 21, 32, …
                if tongue_ticks >= PATH_REFRESH && (tongue_ticks - PATH_REFRESH) % (PATH_REFRESH + 1) == 0 {
                    walk_to(server, eid, &body, tp, 2.0);
                }
                tongue_ticks += 1;
                if tongue_ticks >= TONGUE_TIMEOUT {
                    tongue_state = TONGUE_IDLE;
                    tongue_ticks = 0;
                    crate::entities::set_pose(server, eid, beichen_player::pose::STANDING);
                }
            }
        }
        TONGUE_CATCH => {
            // `CATCH_ANIMATION` (`ShootTongue`): `eatAnimationTimer++ >= 6`
            // compares the old value, so the eat lands on the seventh catch tick.
            let old = tongue_ticks;
            tongue_ticks += 1;
            if old >= CATCH_ANIMATION {
                // The timer carries into `EAT_ANIMATION`.
                tongue_state = TONGUE_EAT;
                if let Some(target) = tongue_target {
                    eat_entity(server, eid, target);
                }
            }
        }
        TONGUE_EAT => {
            // `EAT_ANIMATION` (`ShootTongue`): done once the timer reaches 10.
            if tongue_ticks >= TONGUE_ANIMATION {
                tongue_state = TONGUE_DONE;
            } else {
                tongue_ticks += 1;
            }
        }
        TONGUE_DONE => {
            // `canStillUse` is false → `doStop` → `ShootTongue.stop`:
            // the target, the pose and the synched tongue target are cleared.
            tongue_state = TONGUE_IDLE;
            tongue_ticks = 0;
            crate::entities::set_pose(server, eid, beichen_player::pose::STANDING);
            if let Some(e) = server.entity_of_mut(eid) {
                e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                    19,
                    mc_protocol::metadata::EntityDataValue::OptionalUnsignedInt(None),
                ));
            }
            if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
                if let MobVariant::Frog { tongue_target: tt, .. } = &mut mob.variant {
                    *tt = None;
                }
            }
        }
        _ => {
            tongue_state = TONGUE_IDLE;
            tongue_ticks = 0;
        }
    }

    // --- LAY_SPAWN (`Activity.LAY_SPAWN`, `FrogAi`) ------------
    if pregnant && tongue_state == TONGUE_IDLE {
        // `TryFindLandNearLiquid(8, 1.0, FROG_TRIES_TO_FIND_LAND_NEAR)` (`FrogAi`, priority 2):
        // with no walk target, walk to land beside water.
        if server.entity_of(eid).is_some_and(|e| match &e.data {
            EntData::Mob(m) => m.ai.navigation.is_done(),
            _ => false,
        }) {
            let game_time = server.level(level).world_ticks.game_time();
            let mut next_ok = match server.entity_of(eid).map(|e| &e.data) {
                Some(EntData::Mob(m)) => match &m.variant {
                    MobVariant::Frog { try_find_land_next_ok, .. } => *try_find_land_next_ok,
                    _ => 0,
                },
                _ => 0,
            };
            let world = &server.level(level).world;
            let found = crate::mobs::liquid_search::try_find_land_near_liquid(
                world,
                here,
                8,
                &mut next_ok,
                game_time,
            );
            if let Some(pos) = found {
                walk_to(server, eid, &body, crate::mobs::liquid_search::block_target(pos), 1.0);
            }
            if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
                if let MobVariant::Frog { try_find_land_next_ok, .. } = &mut mob.variant {
                    *try_find_land_next_ok = next_ok;
                }
            }
        }
        // `TryLaySpawnOnFluidNearLand` (`TryLaySpawnOnFluidNearLand`) needs
        // `present(WALK_TARGET)`: the frog lays only while it has a walk target.
        let has_walk_target = server.entity_of(eid).is_some_and(|e| match &e.data {
            EntData::Mob(m) => !m.ai.navigation.is_done(),
            _ => false,
        });
        if has_walk_target && lay_spawn(server, eid) {
            pregnant = false;
        }
    }

    // --- LONG_JUMP (`Activity.LONG_JUMP`, `FrogAi`) ------------
    // `LongJumpMidJump` (priority 0) runs before `LongJumpToPreferredBlock`
    // (priority 1); `LONG_JUMP_COOLDOWN_TICKS` is a CORE
    // `CountDownCooldownTicks` memory (`FrogAi`).
    {
        let time_between = TIME_BETWEEN_LONG_JUMPS;
        let mut jump_state = match server.entity_of(eid).map(|e| &e.data) {
            Some(EntData::Mob(m)) => match &m.variant {
                MobVariant::Frog { long_jump, .. } => long_jump.clone(),
                _ => return,
            },
            _ => return,
        };
        jump_state.tick_cooldown();
        let game_time = server.level(level).world_ticks.game_time();
        if jump_state.mid_jump && on_ground {
            // `LongJumpMidJump.stop`: damping, the landing sound at
            // volume 2 (`FROG_STEP`, `FrogAi`), the standing pose and
            // the full cooldown sample.
            let mult = {
                let mut random = crate::mobs::long_jump::level_random(server, level);
                crate::mobs::long_jump::mid_jump_stop(&mut jump_state, &mut random, time_between)
            };
            if let Some(e) = server.entity_of_mut(eid) {
                e.vel = Vec3::new(e.vel.x * mult, e.vel.y, e.vel.z * mult);
            }
            crate::entities::set_pose(server, eid, beichen_player::pose::STANDING);
            let pos = feet_of(server, eid).unwrap_or(feet);
            crate::entities::broadcast_sound(
                server,
                level,
                "minecraft:entity.frog.step",
                pos,
                SoundSource::Neutral,
                2.0,
                1.0,
            );
        } else if tongue_state == TONGUE_IDLE
            && !pregnant
            && !jump_state.cooling_down()
            && on_ground
            && !in_water
            && !in_lava
            && server
                .level(level)
                .world
                .block_state(here)
                .block()
                .name()
                != "minecraft:honey_block"
        {
            let jump_strength = match server.entity_of(eid).map(|e| &e.data) {
                Some(EntData::Mob(m)) => {
                    let v = m.living.attributes.value_now("jump_strength");
                    if v > 0.0 { v } else { 0.42 }
                }
                _ => 0.42,
            };
            let max_v = jump_strength * crate::mobs::long_jump::FROG_JUMP.max_velocity_multiplier;
            let launched = {
                let lvl = &mut server.worlds_mut().levels[level.0 as usize];
                let view = crate::mobs::long_jump::BlockView {
                    world: &lvl.world,
                    game_time,
                    rng: mc_ai::SimpleRng::new(game_time as u64),
                };
                let mut random = crate::mobs::long_jump::LegacyRng(&mut lvl.world_ticks.random);
                pick_long_jump(&mut jump_state, &view, &body, &mut random, game_time, max_v)
            };
            if let Some(v) = launched {
                if let Some(e) = server.entity_of_mut(eid) {
                    e.vel = v;
                    e.y_rot = body.y_rot;
                }
                crate::entities::set_pose(server, eid, beichen_player::pose::LONG_JUMPING);
                crate::entities::broadcast_sound(
                    server,
                    level,
                    "minecraft:entity.frog.long_jump",
                    feet,
                    SoundSource::Neutral,
                    1.0,
                    1.0,
                );
            }
        }
        long_jump_cooldown = jump_state.cooldown;
        if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
            if let MobVariant::Frog { long_jump, .. } = &mut mob.variant {
                *long_jump = jump_state;
            }
        }
    }

    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Frog {
            long_jump_cooldown: lj,
            tongue_state: ts,
            tongue_ticks: tt,
            pregnant: p,
            ..
        } = &mut mob.variant
        {
            *lj = long_jump_cooldown;
            *ts = tongue_state;
            *tt = tongue_ticks;
            *p = pregnant;
        }
    }
}


/// `Frog.spawnChildFromBreeding` (`Frog`): the parents' usual
/// breeding flow, then `IS_PREGNANT` set on this frog so `LAY_SPAWN` runs.
pub fn on_bred(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Frog { pregnant, .. } = &mut mob.variant {
            *pregnant = true;
        }
    }
}

/// The `frog/variant` component the loot table reads
/// (`entities/magma_cube.json`'s `source_entity.components`): the registry name
/// of the variant.
pub fn variant_component(variant: i32) -> &'static str {
    match variant {
        VARIANT_WARM => "minecraft:warm",
        VARIANT_COLD => "minecraft:cold",
        _ => "minecraft:temperate",
    }
}
