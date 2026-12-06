//! `LongJumpToRandomPos` / `LongJumpToPreferredBlock` / `LongJumpMidJump` /
//! `LongJumpUtil` — the brain behaviours shared by the goat and the frog
//! (`GoatAi.initLongJumpActivity`, `GoatAi`;
//! `FrogAi.initJumpActivity`, `FrogAi`).
//!
//! Port notes (all lines from `vanilla-reference`):
//!
//! - **Candidate list order.** `start` builds `jumpCandidates` from
//!   `BlockPos.betweenClosedStream(min..max)` (`LongJumpToRandomPos`),
//!   whose iterator is `index % width` = x, then `(index / width) % height` = y,
//!   then `z` (`BlockPos`): **x fastest, then y, then z**, the
//!   mob's own cell filtered out. Each candidate's weight is
//!   `Mth.ceil(mobPos.distSqr(pos))`.
//! - **Candidate draw.** `getJumpCandidate` calls
//!   `WeightedRandom.getRandomItem(random, candidates, weight)`
//!   (`LongJumpToRandomPos`, `WeightedRandom`): one
//!   `nextInt(totalWeight)` on the **level random**, then the first candidate
//!   whose weight carries the index. The drawn candidate is removed from the
//!   list, so `pickCandidate`'s `while (!jumpCandidates.isEmpty())`
//!    consumes one candidate per call — one per tick — and each
//!   rejection re-draws from the shrunken list.
//! - **`LongJumpToPreferredBlock`** (`LongJumpToPreferredBlock`):
//!   `start` draws `body.getRandom().nextFloat() < preferredBlocksChance` from
//!   the **mob's own** random, and when that flag is set `getJumpCandidate`
//!   keeps drawing until it finds a candidate whose support block is in the
//!   preferred tag, parking the rest in `notPrefferedJumpCandidates` and
//!   falling back to their insertion order once the main list empties.
//! - **Landing test.** `isAcceptableLandingPosition` rejects only
//!   the mob's own x/z column, then runs the caller's predicate
//!   (`defaultAcceptableLandingSpot`, : support `isSolidRender` and
//!   `getPathfindingMalus(WalkNodeEvaluator.getPathTypeStatic(...)) == 0`);
//!   the frog's own predicate (`FrogAi`) first requires air
//!   fluid-free target/below/above and has its own two tagged/TRAPDOOR escape
//!   arms. Both run *after* the draw, so a rejected candidate still costs its
//!   draw.
//! - **Path refusal.** `pickCandidate` only commits when
//!   `navigation.createPath(targetPos, 0, 8)` returns null or a
//!   non-`canReach` path; reaching the cell by walking means no
//!   jump.
//! - **Angle choice.** `calculateOptimalJumpVector` shuffles
//!   `ALLOWED_ANGLES = [65, 70, 75, 80]` with `Collections.shuffle(list)`
//!   (Fisher-Yates over `nextInt(i + 1)` on the **level random**) and returns
//!   the first solvable vector. `LongJumpUtil.calculateJumpVectorForAngle`
//!   (`LongJumpUtil`) then additionally walks
//!   `Mth.ceil(r / v0r) * 2` trajectory samples and refuses the angle when any
//!   interpolated `LONG_JUMPING` box is not collision-free
//!   (`isClearTransition`, step `min(width, height) * 0.9`).
//! - **Launch.** `tick` waits `PREPARE_JUMP_DURATION` (40) ticks after the
//!   candidate was chosen, then `setYRot(yBodyRot)`, `setDiscardFriction(true)`,
//!   scales the stored vector by `(len + getJumpBoostPower()) / len`, sets
//!   `LONG_JUMP_MID_JUMP` and plays the jump sound.
//! - **Mid jump.** `LongJumpMidJump.start` sets `setDiscardFriction(true)` and
//!   `Pose.LONG_JUMPING`; `stop` runs only on the landing tick and applies
//!   `(0.1, 1.0, 0.1)`, the landing sound at volume 2, `setDiscardFriction(false)`,
//!   `Pose.STANDING`, erases the mid-jump memory and arms
//!   `LONG_JUMP_COOLDOWN_TICKS` with the full `timeBetweenLongJumps.sample`
//!   (`LongJumpMidJump`). The half-cooldown arms in
//!   `checkExtraStartConditions`/`canStillUse` (`LongJumpToRandomPos`)
//!   cover the aborted paths.
//!
//! The port keeps the behaviour state in [`LongJumpState`] (a plain value the
//! family modules store in their `MobVariant` arm) and drives it from one
//! `pre_tick` call per mob per tick, in vanilla's ordering: cooldown countdown
//! happens in CORE (before the activity), then the mid-jump behaviour, then
//! the jump search.

use mc_ai::{MobWorld, PathMob, RandomSource};
use mc_data::block::{Block, BlockState};
use mc_data::math::{Aabb, BlockPos, Vec3};


pub use beichen_player::entity::long_jump_state::{LongJumpState, PossibleJump};

/// `LongJumpToRandomPos.FIND_JUMP_TRIES`.
pub const FIND_JUMP_TRIES: i32 = 20;
/// `LongJumpToRandomPos.PREPARE_JUMP_DURATION`.
pub const PREPARE_JUMP_DURATION: i64 = 40;
/// `LongJumpToRandomPos.ALLOWED_ANGLES`.
const ALLOWED_ANGLES: [i32; 4] = [65, 70, 75, 80];
/// `LongJumpToRandomPos.MIN_PATHFIND_DISTANCE_TO_VALID_JUMP`: the
/// `createPath(target, 0, 8)` reach range.
pub const PATH_REACH_RANGE: i32 = 8;
/// `Entity.getGravity()` for a living mob: `LivingEntity` overrides it with
/// the `0.08` per-tick fall.
const GRAVITY: f64 = 0.08;

/// The per-type parameters (`GoatAi`, `FrogAi`).
#[derive(Clone, Copy, Debug)]
pub struct JumpConfig {
    /// `maxLongJumpHeight` / `maxLongJumpWidth`.
    pub max_height: i32,
    pub max_width: i32,
    /// `maxJumpVelocityMultiplier`.
    pub max_velocity_multiplier: f64,
    /// `preferredBlocksChance` (`LongJumpToPreferredBlock`); `None`
    /// for plain `LongJumpToRandomPos` (the goat).
    pub preferred_chance: Option<f32>,
    /// `preferredBlockTag` (`LongJumpToPreferredBlock`).
    pub preferred_tag: &'static str,
    /// `isFrog`: the frog's own landing predicate (`FrogAi`).
    pub frog_landing: bool,
}

/// `GoatAi.initLongJumpActivity`'s constructor arguments (`GoatAi`)
/// plus `LongJumpToRandomPos::defaultAcceptableLandingSpot`.
pub const GOAT_JUMP: JumpConfig = JumpConfig {
    max_height: 5,
    max_width: 5,
    max_velocity_multiplier: 3.5714288,
    preferred_chance: None,
    preferred_tag: "",
    frog_landing: false,
};

/// `FrogAi.initJumpActivity`'s `LongJumpToPreferredBlock` arguments
/// (`FrogAi`): `#minecraft:frog_prefer_jump_to`, chance `0.5`.
pub const FROG_JUMP: JumpConfig = JumpConfig {
    max_height: 2,
    max_width: 4,
    max_velocity_multiplier: 3.5714288,
    preferred_chance: Some(0.5),
    preferred_tag: "minecraft:frog_prefer_jump_to",
    frog_landing: true,
};

/// Alias to the shared block-only [`crate::mobs::SimpleMobWorld`].
pub type BlockView<'a> = crate::mobs::SimpleMobWorld<'a>;

/// `BlockPos.betweenClosed`'s iterator order (`BlockPos`): `x`
/// fastest, then `y`, then `z` — the order `LongJumpToRandomPos.start` builds
/// its candidate list in.
pub fn candidates_in_box(mob_pos: BlockPos, max_height: i32, max_width: i32) -> Vec<PossibleJump> {
    let pitch = 2 * max_width + 1;
    let vspan = 2 * max_height + 1;
    let mut out = Vec::with_capacity((pitch * pitch * vspan) as usize);
    for dz in -max_width..=max_width {
        for dy in -max_height..=max_height {
            for dx in -max_width..=max_width {
                let pos = BlockPos::new(mob_pos.x + dx, mob_pos.y + dy, mob_pos.z + dz);
                if pos == mob_pos {
                    continue;
                }
                // `Mth.ceil(mobPos.distSqr(pos))` — `BlockPos` has no
                // `distSqr` helper, so the vanilla formula is spelled out.
                let (dxm, dym, dzm) = (dx as f64, dy as f64, dz as f64);
                let d = dxm * dxm + dym * dym + dzm * dzm;
                out.push(PossibleJump { target: pos, weight: d.ceil() as i32 });
            }
        }
    }
    out
}

/// `WeightedRandom.getRandomItem` (`WeightedRandom`): one
/// `nextInt(totalWeight)` then the first entry whose weight carries the index.
pub fn weighted_pick(random: &mut dyn RandomSource, items: &[PossibleJump]) -> Option<usize> {
    let total: i64 = items.iter().map(|c| c.weight as i64).sum();
    if total <= 0 || total > i32::MAX as i64 {
        return None;
    }
    let mut index = random.next_int(total as i32);
    for (i, item) in items.iter().enumerate() {
        index -= item.weight;
        if index < 0 {
            return Some(i);
        }
    }
    None
}

/// `LongJumpUtil.calculateJumpVectorForAngle` (`LongJumpUtil`) with
/// the trajectory collision check.
#[allow(clippy::too_many_arguments)]
pub fn jump_vector(
    world: &dyn MobWorld,
    mob_pos: Vec3,
    dims: (f32, f32),
    target: Vec3,
    max_velocity: f64,
    angle: i32,
    check_collision: bool,
) -> Option<Vec3> {
    let dx = target.x - mob_pos.x;
    let dz = target.z - mob_pos.z;
    let horizontal = (dx * dx + dz * dz).sqrt();
    if horizontal < 1.0e-9 {
        return None;
    }
    // `directionVectorPlane = new Vec3(dx, 0, dz).normalize().scale(0.5)`.
    let plane = Vec3::new(dx / horizontal * 0.5, 0.0, dz / horizontal * 0.5);
    let aim = Vec3::new(target.x - plane.x, target.y, target.z - plane.z);
    let dv = Vec3::new(aim.x - mob_pos.x, aim.y - mob_pos.y, aim.z - mob_pos.z);
    // `float angrad = angle * 3.1415927F / 180.0F;` — FLOAT arithmetic in
    // vanilla, so the sin/cos see the f32-rounded angle.
    let angrad = (angle as f32 * std::f32::consts::PI / 180.0) as f64;
    let xz_ang = dv.z.atan2(dv.x);
    let r2 = dv.x * dv.x + dv.z * dv.z;
    let r = r2.sqrt();
    let y = dv.y;
    let sin2ang = (2.0 * angrad).sin();
    let cos_sqr = angrad.cos().powi(2);
    let sin_ang = angrad.sin();
    let cos_ang = angrad.cos();
    let denom = r * sin2ang - 2.0 * y * cos_sqr;
    // `v0sqr = r2 * g / (...)`; a non-positive or non-finite result is refused
    // (`v0sqr < 0.0` in vanilla; NaN fails the same comparison).
    let v0sqr = r2 * GRAVITY / denom;
    if !(v0sqr >= 0.0) {
        return None;
    }
    let v0 = v0sqr.sqrt();
    if v0 > max_velocity {
        return None;
    }
    let v0r = v0 * cos_ang;
    let v0y = v0 * sin_ang;
    if check_collision {
        // `int samples = Mth.ceil(r / v0r) * 2;`.
        if v0r <= 0.0 {
            return None;
        }
        let samples = ((r / v0r).ceil() as i32) * 2;
        let mut ri = 0.0;
        let mut previous: Option<Vec3> = None;
        for _ in 0..samples.saturating_sub(1) {
            ri += r / samples as f64;
            let yi = sin_ang / cos_ang * ri
                - ri.powi(2) * GRAVITY / (2.0 * v0sqr * cos_ang.powi(2));
            let xi = ri * xz_ang.cos();
            let zi = ri * xz_ang.sin();
            let sample = Vec3::new(mob_pos.x + xi, mob_pos.y + yi, mob_pos.z + zi);
            if let Some(prev) = previous {
                if !is_clear_transition(world, dims, prev, sample) {
                    return None;
                }
            }
            previous = Some(sample);
        }
    }
    // `scope(0.949999988079071)`.
    Some(Vec3::new(
        v0r * xz_ang.cos() * 0.949999988079071,
        v0y * 0.949999988079071,
        v0r * xz_ang.sin() * 0.949999988079071,
    ))
}

/// `LongJumpUtil.isClearTransition`.
fn is_clear_transition(
    world: &dyn MobWorld,
    dims: (f32, f32),
    from: Vec3,
    to: Vec3,
) -> bool {
    let dir = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z);
    let len = (dir.x * dir.x + dir.y * dir.y + dir.z * dir.z).sqrt();
    let min_dim = (dims.0 as f64).min(dims.1 as f64);
    if min_dim <= 0.0 {
        return false;
    }
    let checks = (len / min_dim).ceil() as i32;
    let norm = if len > 0.0 {
        Vec3::new(dir.x / len, dir.y / len, dir.z / len)
    } else {
        Vec3::ZERO
    };
    let mut point = from;
    for i in 0..checks {
        if i == checks - 1 {
            point = to;
        } else {
            point = Vec3::new(
                point.x + norm.x * min_dim * 0.8999999761581421,
                point.y + norm.y * min_dim * 0.8999999761581421,
                point.z + norm.z * min_dim * 0.8999999761581421,
            );
        }
        // `entityDimensions.makeBoundingBox(point)`.
        let half = dims.0 as f64 / 2.0;
        let aabb = Aabb {
            min_x: point.x - half,
            min_y: point.y,
            min_z: point.z - half,
            max_x: point.x + half,
            max_y: point.y + dims.1 as f64,
            max_z: point.z + half,
        };
        if !world.no_collision(aabb) {
            return false;
        }
    }
    true
}

/// `LongJumpToRandomPos.calculateOptimalJumpVector`: shuffle the
/// four allowed angles and take the first solvable one.
pub fn optimal_jump_vector(
    world: &dyn MobWorld,
    random: &mut dyn RandomSource,
    mob_pos: Vec3,
    dims: (f32, f32),
    target: Vec3,
    max_velocity: f64,
) -> Option<Vec3> {
    let mut angles = ALLOWED_ANGLES;
    // `Collections.shuffle(list)` (`Collections`): for `i` from
    // `size` down to 2, swap `i - 1` with `nextInt(i)`.
    for i in (2..=angles.len()).rev() {
        let j = random.next_int(i as i32) as usize;
        angles.swap(i - 1, j);
    }
    for angle in angles {
        if let Some(v) = jump_vector(world, mob_pos, dims, target, max_velocity, angle, true) {
            return Some(v);
        }
    }
    None
}

/// `LongJumpToRandomPos.start`.
pub fn start(state: &mut LongJumpState, mob_pos: Vec3, mob_block: BlockPos, cfg: &JumpConfig, random: &mut dyn RandomSource) {
    state.chosen = None;
    state.tries = FIND_JUMP_TRIES;
    state.initial_position = Some(mob_pos);
    state.candidates = candidates_in_box(mob_block, cfg.max_height, cfg.max_width);
    state.not_preferred.clear();
    // `LongJumpToPreferredBlock.start`: the mob's own stream.
    state.want_preferred = match cfg.preferred_chance {
        Some(chance) => random.next_float() < chance,
        None => false,
    };
}

/// `LongJumpToRandomPos.getJumpCandidate` and its
/// `LongJumpToPreferredBlock` override.
fn get_jump_candidate(
    state: &mut LongJumpState,
    cfg: &JumpConfig,
    random: &mut dyn RandomSource,
    world: &dyn MobWorld,
) -> Option<PossibleJump> {
    if !state.want_preferred {
        let idx = weighted_pick(random, &state.candidates)?;
        return Some(state.candidates.remove(idx));
    }
    while !state.candidates.is_empty() {
        let Some(idx) = weighted_pick(random, &state.candidates) else {
            return None;
        };
        let candidate = state.candidates.remove(idx);
        let below = BlockPos::new(candidate.target.x, candidate.target.y - 1, candidate.target.z);
        if block_in_tag(world.block_state(below).block(), cfg.preferred_tag) {
            return Some(candidate);
        }
        state.not_preferred.push(candidate);
    }
    if state.not_preferred.is_empty() {
        None
    } else {
        Some(state.not_preferred.remove(0))
    }
}

fn block_in_tag(block: Block, tag: &str) -> bool {
    !tag.is_empty() && mc_data::tags::block_contains(tag, block.0)
}

/// `LongJumpToRandomPos.PREPARE_JUMP_DURATION`'s body and the search
/// (`tick`, and `pickCandidate`).
///
/// Returns `Launch` on the tick the jump fires, so the family module can write
/// the velocity, the pose, the sound and the cooldown.
pub enum JumpTick {
    Idle,
    /// `LongJumpToRandomPos.tick`'s launch arm: the vector to apply (already
    /// scaled by `1 + jumpBoost/len`), with the mob's `yBodyRot` semantics
    /// applied by the caller.
    Launch(Vec3),
}

/// One tick of the jump behaviour. `random` is the **level** random
/// (`level.getRandom()`), `mob_random` the mob's own stream (the preferred
/// chance). `jump_boost` is `LivingEntity.getJumpBoostPower()`.
#[allow(clippy::too_many_arguments)]
pub fn tick(
    state: &mut LongJumpState,
    cfg: &JumpConfig,
    world: &dyn MobWorld,
    body: &PathMob,
    random: &mut dyn RandomSource,
    timestamp: i64,
    max_velocity: f64,
    dims: (f32, f32),
    jump_boost: f64,
    mut can_jump_candidate: impl FnMut(BlockPos) -> bool,
) -> JumpTick {
    if let Some(chosen) = state.chosen {
        if timestamp - state.prepare_start >= PREPARE_JUMP_DURATION {
            let len = (chosen.x * chosen.x + chosen.y * chosen.y + chosen.z * chosen.z).sqrt();
            let scale = if len > 0.0 { (len + jump_boost) / len } else { 1.0 };
            let v = Vec3::new(chosen.x * scale, chosen.y * scale, chosen.z * scale);
            state.chosen = None;
            state.mid_jump = true;
            state.candidates.clear();
            return JumpTick::Launch(v);
        }
        return JumpTick::Idle;
    }
    state.tries -= 1;
    pick_candidate(state, cfg, world, body, random, timestamp, max_velocity, dims, &mut can_jump_candidate);
    JumpTick::Idle
}

/// `LongJumpToRandomPos.pickCandidate`: consume candidates until
/// one lands on an acceptable, jumpable cell.
#[allow(clippy::too_many_arguments)]
fn pick_candidate(
    state: &mut LongJumpState,
    cfg: &JumpConfig,
    world: &dyn MobWorld,
    body: &PathMob,
    random: &mut dyn RandomSource,
    timestamp: i64,
    max_velocity: f64,
    dims: (f32, f32),
    can_jump_candidate: &mut impl FnMut(BlockPos) -> bool,
) {
    while !state.candidates.is_empty() || !state.not_preferred.is_empty() {
        let Some(candidate) = get_jump_candidate(state, cfg, random, world) else {
            return;
        };
        let target = candidate.target;
        // `isAcceptableLandingPosition`: not the mob's own column.
        let mob_block = body.block_position();
        if mob_block.x == target.x && mob_block.z == target.z {
            continue;
        }
        if !acceptable_landing_spot(world, body, target, cfg) {
            continue;
        }
        // Vanilla order (`LongJumpToRandomPos`): the landing
        // predicate, then `calculateOptimalJumpVector`, and only when a vector
        // exists the `createPath(target, 0, 8)` refusal.
        let center = Vec3::new(target.x as f64 + 0.5, target.y as f64, target.z as f64 + 0.5);
        let vec_opt = optimal_jump_vector(world, random, body.pos, dims, center, max_velocity);
        let Some(vector) = vec_opt else {
            continue;
        };
        // `can_jump_candidate` is the caller's `createPath(target, 0, 8)` test:
        // `true` = a reaching path exists, so the jump is refused.
        if can_jump_candidate(target) {
            continue;
        }
        state.chosen = Some(vector);
        state.prepare_start = timestamp;
        return;
    }
}

/// `LongJumpToRandomPos.defaultAcceptableLandingSpot` and
/// `FrogAi.isAcceptableLandingSpot` (`FrogAi`).
pub fn acceptable_landing_spot(world: &dyn MobWorld, body: &PathMob, target: BlockPos, cfg: &JumpConfig) -> bool {
    let below = BlockPos::new(target.x, target.y - 1, target.z);
    if cfg.frog_landing {
        let above = BlockPos::new(target.x, target.y + 1, target.z);
        let fluid_free = |p: BlockPos| fluid_state_nonempty(world.block_state(p)) == false;
        if !(fluid_free(target) && fluid_free(below) && fluid_free(above)) {
            return false;
        }
        let bs = world.block_state(target);
        let bs_below = world.block_state(below);
        let prefer = |s: BlockState| block_in_tag(s.block(), cfg.preferred_tag);
        if !prefer(bs) && !prefer(bs_below) {
            let path_type = mc_ai::pathfinder::get_path_type_from_state(world, target);
            let path_type_below = mc_ai::pathfinder::get_path_type_from_state(world, below);
            let trapdoor = mc_ai::pathfinder::PathType::Trapdoor;
            if path_type != trapdoor && (!bs.is_air() || path_type_below != trapdoor) {
                return default_acceptable_landing_spot(world, body, target);
            }
        }
        return true;
    }
    default_acceptable_landing_spot(world, body, target)
}

/// `defaultAcceptableLandingSpot`.
fn default_acceptable_landing_spot(world: &dyn MobWorld, body: &PathMob, target: BlockPos) -> bool {
    let below = BlockPos::new(target.x, target.y - 1, target.z);
    if !world.block_state(below).physics().solid_render {
        return false;
    }
    let ty = mc_ai::pathfinder::get_path_type_from_state(world, target);
    body.pathfinding_malus(ty) == 0.0
}

/// `FluidState.isEmpty()` for the plain block model: a cell carries a fluid
/// when its physics says so and the amount is non-zero.
fn fluid_state_nonempty(state: BlockState) -> bool {
    let phys = state.physics();
    phys.has_fluid && phys.fluid_amount > 0
}

/// `LongJumpMidJump.start` — the discard-friction half the family
/// modules apply at launch.
pub fn mid_jump_start(state: &mut LongJumpState) {
    state.mid_jump = true;
}

/// `LongJumpMidJump.stop`: the landing damping vector, the pose, the
/// mid-jump memory erase and the full cooldown sample. Returns the damping
/// multiplier the caller applies to `(vx, vz)`.
pub fn mid_jump_stop(
    state: &mut LongJumpState,
    random: &mut dyn RandomSource,
    time_between: (i32, i32),
) -> f64 {
    state.mid_jump = false;
    // `this.timeBetweenLongJumps.sample(level.getRandom())` → `UniformInt`
    // inclusive.
    state.cooldown = sample_uniform(random, time_between);
    0.10000000149011612
}

/// `UniformInt.sample` (`UniformInt`): `min + nextInt(max - min + 1)`.
pub fn sample_uniform(random: &mut dyn RandomSource, range: (i32, i32)) -> i32 {
    let (lo, hi) = range;
    lo + random.next_int(hi - lo + 1)
}

/// `checkExtraStartConditions`: the mob must be on the ground,
/// out of water and lava and not standing on a honey block; when it fails the
/// behaviour re-arms half the cooldown.
pub fn check_extra_start_conditions(
    state: &mut LongJumpState,
    world: &dyn MobWorld,
    body: &PathMob,
    random: &mut dyn RandomSource,
    time_between: (i32, i32),
) -> bool {
    let honey = world.block_state(body.block_position()).block().name() == "minecraft:honey_block";
    let can_start = body.on_ground && !body.in_water && !body.in_liquid && !honey;
    if !can_start {
        state.cooldown = sample_uniform(random, time_between) / 2;
    }
    can_start
}

/// `canStillUse`: the position must not have moved, the tries
/// must remain and either a jump is chosen or candidates are left; otherwise
/// half the cooldown is re-armed and the look target dropped.
pub fn can_still_use(
    state: &mut LongJumpState,
    body: &PathMob,
    random: &mut dyn RandomSource,
    time_between: (i32, i32),
) -> bool {
    let valid = state
        .initial_position
        .map(|p| p.x == body.pos.x && p.y == body.pos.y && p.z == body.pos.z)
        .unwrap_or(false)
        && state.tries > 0
        && !body.in_water
        && (state.chosen.is_some() || !state.candidates.is_empty());
    if !valid && !state.mid_jump {
        state.cooldown = sample_uniform(random, time_between) / 2;
    }
    valid
}

/// The level random for a mob's level (`Level.getRandom`) behind the
/// `mc_ai::RandomSource` adapter.
///
/// `Level.random` is a `LegacyRandomSource` (`Level`), which has no
/// `mc_ai::RandomSource` impl, so this borrows it as a [`LegacyRng`].
pub fn level_random<'a>(
    server: &'a mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
) -> LegacyRng<'a> {
    LegacyRng(&mut server.level_mut(level).world_ticks.random)
}

/// `mc_ai::RandomSource` over a `LegacyRandomSource` (`LegacyRandomSource`'s
/// `nextInt`/`nextFloat`/`nextDouble`, `LegacyRandomSource`).
pub struct LegacyRng<'a>(pub &'a mut mc_random::LegacyRandomSource);

impl mc_ai::RandomSource for LegacyRng<'_> {
    fn next_int(&mut self, bound: i32) -> i32 {
        self.0.next_int_bound(bound)
    }
    fn next_float(&mut self) -> f32 {
        self.0.next_float()
    }
    fn next_double(&mut self) -> f64 {
        self.0.next_double()
    }
}

/// The mob's own stream (`Entity.getRandom`) — the goat/frog path uses the
/// level stream for the search, so this exists for completeness of the
/// vanilla mapping (`LongJumpToPreferredBlock.start`).
pub fn mob_random<'a>(server: &'a mut beichen_state::ServerState, eid: i32) -> Option<&'a mut mc_random::GameRng> {
    server.entity_random(eid)
}

#[cfg(test)]
mod probe_tests {
    use super::*;
    /// The arc for a typical goat jump on flat ground must be solvable: this
    /// pins the solver's arithmetic against a hand-computed case, so a sign or
    /// unit slip shows up here rather than in a live test.
    #[test]
    fn a_four_block_flat_jump_at_65_degrees_is_solvable() {
        let world = mc_physics::EmptyGetter;
        // `jump_vector` needs a `MobWorld` for the collision check only; the
        // no-collision arm takes a `&dyn MobWorld`, so the arithmetic is
        // pinned through the public helper with an empty world.
        let from = Vec3::new(0.5, 64.0, 0.5);
        let to = Vec3::new(4.5, 64.0, 0.5);
        let v = jump_vector(&EmptyMobWorld, from, (0.9, 1.3), to, 3.5714288, 65, false);
        assert!(v.is_some(), "a 4-block same-height jump must solve");
        let v = v.unwrap();
        // `calculateJumpVectorForAngle` pulls the horizontal aim point back by
        // `directionVectorPlane` (`LongJumpUtil`):
        // `plane = normalize(to - from).scale(0.5)`, so the solver's `r` is the
        // remaining horizontal distance `4 - 0.5 = 3.5`, not the raw offset.
        let r = 3.5_f64;
        let ang = (65.0_f32 * std::f32::consts::PI / 180.0) as f64;
        let v0 = (r * GRAVITY / (2.0 * ang).sin()).sqrt();
        let expected_x = v0 * ang.cos() * 0.949999988079071;
        assert!(
            (v.x - expected_x).abs() < 1e-6,
            "horizontal launch {} vs {}",
            v.x,
            expected_x
        );
        assert!((v.y - v0 * ang.sin() * 0.949999988079071).abs() < 1e-6);
        let _ = world;
    }

    /// A throwaway `MobWorld` over nothing: the no-collision arm still takes a
    /// `&dyn MobWorld`, and `BlockView` needs a real `World`, so the arithmetic
    /// cases use this instead.
    struct EmptyMobWorld;
    impl mc_physics::BlockGetter for EmptyMobWorld {
        fn block_state(&self, _pos: BlockPos) -> mc_data::block::BlockState {
            mc_data::block::BlockState::AIR
        }
    }
    impl MobWorld for EmptyMobWorld {
        fn random(&mut self) -> &mut dyn RandomSource {
            unimplemented!("no draws")
        }
        fn min_y(&self) -> i32 {
            -64
        }
        fn max_y(&self) -> i32 {
            320
        }
        fn game_time(&self) -> i64 {
            0
        }
    }
}
