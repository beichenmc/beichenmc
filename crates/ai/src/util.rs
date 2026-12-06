//! `util**`: random target position helpers.
//! RandomPos / DefaultRandomPos / LandRandomPos / AirAndWaterRandomPos / GoalUtils.

use mc_data::math::{BlockPos, Vec3};

use crate::mth;
use crate::pathfinder::{PathfindingContext, get_path_type_static};
use crate::random::RandomSource;
use crate::world::{MobWorld, PathMob};

/// `RandomPos` — `RandomPos`.
pub struct RandomPos;

impl RandomPos {
    /// `RandomPos.generateRandomDirection` — `RandomPos`.
    pub fn generate_random_direction(
        random: &mut dyn RandomSource,
        horizontal_dist: i32,
        vertical_dist: i32,
    ) -> BlockPos {
        let xt = random.next_int(2 * horizontal_dist + 1) - horizontal_dist;
        let yt = random.next_int(2 * vertical_dist + 1) - vertical_dist;
        let zt = random.next_int(2 * horizontal_dist + 1) - horizontal_dist;
        BlockPos::new(xt, yt, zt)
    }

    /// `RandomPos.generateRandomDirectionWithinRadians` — `RandomPos`.
    #[allow(clippy::too_many_arguments)]
    pub fn generate_random_direction_within_radians(
        random: &mut dyn RandomSource,
        min_horizontal_dist: f64,
        max_horizontal_dist: f64,
        vertical_dist: i32,
        flying_height: i32,
        x_dir: f64,
        z_dir: f64,
        max_xz_radians_from_dir: f64,
    ) -> Option<BlockPos> {
        let y_radians_center = mth::atan2(z_dir, x_dir) - 1.5707963705062866;
        let y_radians =
            y_radians_center + (2.0 * random.next_float() as f64 - 1.0) * max_xz_radians_from_dir;
        let dist = lerp(random.next_double().sqrt(), min_horizontal_dist, max_horizontal_dist)
            * core::f64::consts::SQRT_2;
        let xt = -dist * y_radians.sin();
        let zt = dist * y_radians.cos();
        if xt.abs() > max_horizontal_dist || zt.abs() > max_horizontal_dist {
            return None;
        }
        let yt = random.next_int(2 * vertical_dist + 1) - vertical_dist + flying_height;
        Some(BlockPos::new(
            mth::floor_f64(xt),
            yt,
            mth::floor_f64(zt),
        ))
    }

    /// `RandomPos.moveUpOutOfSolid` — `RandomPos`.
    pub fn move_up_out_of_solid(
        pos: BlockPos,
        max_y: i32,
        solidity_tester: impl Fn(BlockPos) -> bool,
    ) -> BlockPos {
        if !solidity_tester(pos) {
            return pos;
        }
        let mut on_ground = BlockPos::new(pos.x, pos.y + 1, pos.z);
        while on_ground.y <= max_y && solidity_tester(on_ground) {
            on_ground.y += 1;
        }
        on_ground
    }

    /// `RandomPos.moveUpToAboveSolid` — `RandomPos`.
    pub fn move_up_to_above_solid(
        pos: BlockPos,
        above_solid_amount: i32,
        max_y: i32,
        solidity_tester: impl Fn(BlockPos) -> bool,
    ) -> BlockPos {
        assert!(above_solid_amount >= 0, "aboveSolidAmount was {above_solid_amount}, expected >= 0");
        if !solidity_tester(pos) {
            return pos;
        }
        let mut mutable = BlockPos::new(pos.x, pos.y + 1, pos.z);
        while mutable.y <= max_y && solidity_tester(mutable) {
            mutable.y += 1;
        }
        let first_non_solid_y = mutable.y;
        while mutable.y <= max_y && mutable.y - first_non_solid_y < above_solid_amount {
            mutable.y += 1;
            if solidity_tester(mutable) {
                mutable.y -= 1;
                break;
            }
        }
        mutable
    }

    /// `RandomPos.generateRandomPos(PathfinderMob, Supplier)` — `RandomPos`
    /// (the position weight is `MobWorld::walk_target_value`).
    pub fn generate_random_pos(
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        mut pos_supplier: impl FnMut(&mut dyn RandomSource) -> Option<BlockPos>,
    ) -> Option<Vec3> {
        Self::generate_random_pos_with(random, |random| pos_supplier(random), |pos| {
            world.walk_target_value(pos) as f64
        })
    }

    /// `RandomPos.generateRandomPos(Supplier, ToDoubleFunction)` — `RandomPos`.
    pub fn generate_random_pos_with(
        random: &mut dyn RandomSource,
        mut pos_supplier: impl FnMut(&mut dyn RandomSource) -> Option<BlockPos>,
        position_weight: impl Fn(BlockPos) -> f64,
    ) -> Option<Vec3> {
        let mut best_weight = f64::NEG_INFINITY;
        let mut best_pos: Option<BlockPos> = None;
        for _ in 0..10 {
            if let Some(pos) = pos_supplier(random) {
                let value = position_weight(pos);
                if value > best_weight {
                    best_weight = value;
                    best_pos = Some(pos);
                }
            }
        }
        best_pos.map(|p| Vec3::new(p.x as f64 + 0.5, p.y as f64, p.z as f64 + 0.5))
    }

    /// `RandomPos.generateRandomPosTowardDirection` — `RandomPos`.
    pub fn generate_random_pos_toward_direction(
        mob: &PathMob,
        xz_dist: f64,
        random: &mut dyn RandomSource,
        direction: BlockPos,
    ) -> BlockPos {
        let mut xt = direction.x as f64;
        let mut zt = direction.z as f64;
        if mob.has_home() && xz_dist > 1.0 {
            let center = mob.home_pos;
            if mob.pos.x > center.x as f64 {
                xt -= random.next_double() * xz_dist / 2.0;
            } else {
                xt += random.next_double() * xz_dist / 2.0;
            }
            if mob.pos.z > center.z as f64 {
                zt -= random.next_double() * xz_dist / 2.0;
            } else {
                zt += random.next_double() * xz_dist / 2.0;
            }
        }
        BlockPos::new(
            mth::floor_f64(xt + mob.pos.x),
            mth::floor_f64(direction.y as f64 + mob.pos.y),
            mth::floor_f64(zt + mob.pos.z),
        )
    }
}

/// `CommonX: Mth.lerp(double, double, double)`.
#[inline]
fn lerp(delta: f64, start: f64, end: f64) -> f64 {
    start + delta * (end - start)
}

/// `DefaultRandomPos` — `DefaultRandomPos`.
pub struct DefaultRandomPos;

impl DefaultRandomPos {
    /// `DefaultRandomPos.getPos` — `DefaultRandomPos`.
    pub fn get_pos(
        mob: &PathMob,
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        horizontal_dist: i32,
        vertical_dist: i32,
    ) -> Option<Vec3> {
        let restrict = GoalUtils::mob_restricted(mob, horizontal_dist as f64);
        RandomPos::generate_random_pos(world, random, |random| {
            let direction = RandomPos::generate_random_direction(random, horizontal_dist, vertical_dist);
            Self::random_pos_toward_direction(mob, world, horizontal_dist, restrict, direction, random)
        })
    }

    /// `DefaultRandomPos.getPosTowards` — `DefaultRandomPos`.
    pub fn get_pos_towards(
        mob: &PathMob,
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        horizontal_dist: i32,
        vertical_dist: i32,
        towards_pos: Vec3,
        max_xz_radians_from_dir: f64,
    ) -> Option<Vec3> {
        let dir = subtract(towards_pos, mob.pos);
        let restrict = GoalUtils::mob_restricted(mob, horizontal_dist as f64);
        RandomPos::generate_random_pos(world, random, |random| {
            let direction = RandomPos::generate_random_direction_within_radians(
                random,
                0.0,
                horizontal_dist as f64,
                vertical_dist,
                0,
                dir.x,
                dir.z,
                max_xz_radians_from_dir,
            );
            direction.and_then(|d| {
                Self::random_pos_toward_direction(mob, world, horizontal_dist, restrict, d, random)
            })
        })
    }

    /// `DefaultRandomPos.getPosAway` — `DefaultRandomPos`.
    pub fn get_pos_away(
        mob: &PathMob,
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        horizontal_dist: i32,
        vertical_dist: i32,
        avoid_pos: Vec3,
    ) -> Option<Vec3> {
        let dir_away = subtract(mob.pos, avoid_pos);
        let restrict = GoalUtils::mob_restricted(mob, horizontal_dist as f64);
        RandomPos::generate_random_pos(world, random, |random| {
            let direction = RandomPos::generate_random_direction_within_radians(
                random,
                0.0,
                horizontal_dist as f64,
                vertical_dist,
                0,
                dir_away.x,
                dir_away.z,
                1.5707963705062866,
            );
            direction.and_then(|d| {
                Self::random_pos_toward_direction(mob, world, horizontal_dist, restrict, d, random)
            })
        })
    }

    fn random_pos_toward_direction(
        mob: &PathMob,
        world: &dyn MobWorld,
        horizontal_dist: i32,
        restrict: bool,
        direction: BlockPos,
        random: &mut dyn RandomSource,
    ) -> Option<BlockPos> {
        let pos =
            RandomPos::generate_random_pos_toward_direction(mob, horizontal_dist as f64, random, direction);
        if !GoalUtils::is_outside_limits(world, pos)
            && !GoalUtils::is_restricted_block(restrict, mob, pos)
            && !GoalUtils::is_not_stable(world, mob, pos)
            && !GoalUtils::has_malus(world, mob, pos)
        {
            Some(pos)
        } else {
            None
        }
    }
}

/// `LandRandomPos` — `LandRandomPos`.
pub struct LandRandomPos;

impl LandRandomPos {
    /// `LandRandomPos.getPos` — `LandRandomPos`.
    pub fn get_pos(
        mob: &PathMob,
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        horizontal_dist: i32,
        vertical_dist: i32,
    ) -> Option<Vec3> {
        Self::get_pos_weighted(mob, world, random, horizontal_dist, vertical_dist, |pos| {
            world.walk_target_value(pos) as f64
        })
    }

    /// `LandRandomPos.getPos(mob, horizontalDist, verticalDist, positionWeight)` — `LandRandomPos`: the best
    /// of ten candidates by `position_weight` (`RandomPos.generateRandomPos`, `RandomPos`).
    pub fn get_pos_weighted(
        mob: &PathMob,
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        horizontal_dist: i32,
        vertical_dist: i32,
        position_weight: impl Fn(BlockPos) -> f64,
    ) -> Option<Vec3> {
        let restrict = GoalUtils::mob_restricted(mob, horizontal_dist as f64);
        RandomPos::generate_random_pos_with(
            random,
            |random| {
                let direction = RandomPos::generate_random_direction(random, horizontal_dist, vertical_dist);
                let pos = Self::random_pos_toward_direction(
                    mob,
                    world,
                    horizontal_dist as f64,
                    restrict,
                    direction,
                    random,
                )?;
                Self::move_pos_up_out_of_solid(world, mob, pos)
            },
            position_weight,
        )
    }

    /// `LandRandomPos.getPosTowards` — `LandRandomPos`.
    pub fn get_pos_towards(
        mob: &PathMob,
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        horizontal_dist: i32,
        vertical_dist: i32,
        towards_pos: Vec3,
    ) -> Option<Vec3> {
        let dir = subtract(towards_pos, mob.pos);
        let restrict = GoalUtils::mob_restricted(mob, horizontal_dist as f64);
        Self::get_pos_in_direction(
            mob,
            world,
            random,
            0.0,
            horizontal_dist as f64,
            vertical_dist,
            dir,
            restrict,
        )
    }

    /// `LandRandomPos.getPosAway` — `LandRandomPos`.
    pub fn get_pos_away(
        mob: &PathMob,
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        horizontal_dist: i32,
        vertical_dist: i32,
        avoid_pos: Vec3,
    ) -> Option<Vec3> {
        Self::get_pos_away_from(
            mob,
            world,
            random,
            0.0,
            horizontal_dist as f64,
            vertical_dist,
            avoid_pos,
        )
    }

    /// `LandRandomPos.getPosAway(PathfinderMob, double, double, int, Vec3)` — `LandRandomPos`.
    pub fn get_pos_away_from(
        mob: &PathMob,
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        min_horizontal_dist: f64,
        max_horizontal_dist: f64,
        vertical_dist: i32,
        avoid_pos: Vec3,
    ) -> Option<Vec3> {
        let mut dir_away = subtract(mob.pos, avoid_pos);
        if length(dir_away) == 0.0 {
            dir_away = Vec3::new(
                random.next_double() - 0.5,
                0.0,
                random.next_double() - 0.5,
            );
        }
        let restrict = GoalUtils::mob_restricted(mob, max_horizontal_dist);
        Self::get_pos_in_direction(
            mob,
            world,
            random,
            min_horizontal_dist,
            max_horizontal_dist,
            vertical_dist,
            dir_away,
            restrict,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn get_pos_in_direction(
        mob: &PathMob,
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        min_horizontal_dist: f64,
        max_horizontal_dist: f64,
        vertical_dist: i32,
        dir: Vec3,
        restrict: bool,
    ) -> Option<Vec3> {
        RandomPos::generate_random_pos(world, random, |random| {
            let direction = RandomPos::generate_random_direction_within_radians(
                random,
                min_horizontal_dist,
                max_horizontal_dist,
                vertical_dist,
                0,
                dir.x,
                dir.z,
                1.5707963705062866,
            )?;
            let pos =
                Self::random_pos_toward_direction(mob, world, max_horizontal_dist, restrict, direction, random)?;
            Self::move_pos_up_out_of_solid(world, mob, pos)
        })
    }

    /// `LandRandomPos.movePosUpOutOfSolid` — `LandRandomPos`.
    pub fn move_pos_up_out_of_solid(
        world: &dyn MobWorld,
        mob: &PathMob,
        pos: BlockPos,
    ) -> Option<BlockPos> {
        let pos = RandomPos::move_up_out_of_solid(pos, world.max_y(), |p| world.is_solid(p));
        if !world.is_water(pos) && !GoalUtils::has_malus(world, mob, pos) {
            Some(pos)
        } else {
            None
        }
    }

    /// `LandRandomPos.generateRandomPosTowardDirection` — `LandRandomPos`.
    pub fn random_pos_toward_direction(
        mob: &PathMob,
        world: &dyn MobWorld,
        horizontal_dist: f64,
        restrict: bool,
        direction: BlockPos,
        random: &mut dyn RandomSource,
    ) -> Option<BlockPos> {
        let pos = RandomPos::generate_random_pos_toward_direction(mob, horizontal_dist, random, direction);
        if !GoalUtils::is_outside_limits(world, pos)
            && !GoalUtils::is_restricted_block(restrict, mob, pos)
            && !GoalUtils::is_not_stable(world, mob, pos)
        {
            Some(pos)
        } else {
            None
        }
    }
}

/// `AirAndWaterRandomPos` — `AirAndWaterRandomPos`.
pub struct AirAndWaterRandomPos;

impl AirAndWaterRandomPos {
    /// `AirAndWaterRandomPos.getPos` — `AirAndWaterRandomPos`.
    #[allow(clippy::too_many_arguments)]
    pub fn get_pos(
        mob: &PathMob,
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        horizontal_dist: i32,
        vertical_dist: i32,
        flying_height: i32,
        x_dir: f64,
        z_dir: f64,
        max_xz_radians_difference: f64,
    ) -> Option<Vec3> {
        let restrict = GoalUtils::mob_restricted(mob, horizontal_dist as f64);
        RandomPos::generate_random_pos(world, random, |random| {
            Self::generate_random_pos(
                mob,
                world,
                random,
                horizontal_dist,
                vertical_dist,
                flying_height,
                x_dir,
                z_dir,
                max_xz_radians_difference,
                restrict,
            )
        })
    }

    /// `AirAndWaterRandomPos.generateRandomPos` — `AirAndWaterRandomPos`.
    #[allow(clippy::too_many_arguments)]
    pub fn generate_random_pos(
        mob: &PathMob,
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        horizontal_dist: i32,
        vertical_dist: i32,
        flying_height: i32,
        x_dir: f64,
        z_dir: f64,
        max_xz_radians_difference: f64,
        restrict: bool,
    ) -> Option<BlockPos> {
        let direction = RandomPos::generate_random_direction_within_radians(
            random,
            0.0,
            horizontal_dist as f64,
            vertical_dist,
            flying_height,
            x_dir,
            z_dir,
            max_xz_radians_difference,
        )?;
        let pos = RandomPos::generate_random_pos_toward_direction(
            mob,
            horizontal_dist as f64,
            random,
            direction,
        );
        if GoalUtils::is_outside_limits(world, pos) || GoalUtils::is_restricted_block(restrict, mob, pos) {
            return None;
        }
        let pos = RandomPos::move_up_out_of_solid(pos, world.max_y(), |p| world.is_solid(p));
        if GoalUtils::has_malus(world, mob, pos) {
            None
        } else {
            Some(pos)
        }
    }
}

/// `HoverRandomPos` — `HoverRandomPos`.
///
/// The flying counterpart of [`LandRandomPos`]: the candidate is walked UP
/// above solid ground by `hoverMinHeight..=hoverMaxHeight` blocks
/// (`moveUpToAboveSolid`, `RandomPos`), then refused when it sits in water
/// or carries a path malus. `WaterAvoidingRandomFlyingGoal` tries this first
/// and falls back to `AirAndWaterRandomPos` (`WaterAvoidingRandomFlyingGoal`).
pub struct HoverRandomPos;

impl HoverRandomPos {
    /// `HoverRandomPos.getPos` — `HoverRandomPos`.
    #[allow(clippy::too_many_arguments)]
    pub fn get_pos(
        mob: &PathMob,
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        horizontal_dist: i32,
        vertical_dist: i32,
        x_dir: f64,
        z_dir: f64,
        max_xz_radians_difference: f64,
        hover_max_height: i32,
        hover_min_height: i32,
    ) -> Option<Vec3> {
        let restrict = GoalUtils::mob_restricted(mob, horizontal_dist as f64);
        RandomPos::generate_random_pos(world, random, |random| {
            let direction = RandomPos::generate_random_direction_within_radians(
                random,
                0.0,
                horizontal_dist as f64,
                vertical_dist,
                0,
                x_dir,
                z_dir,
                max_xz_radians_difference,
            )?;
            let pos = LandRandomPos::random_pos_toward_direction(
                mob,
                world,
                horizontal_dist as f64,
                restrict,
                direction,
                random,
            )?;
            // `nextInt(hoverMaxHeight - hoverMinHeight + 1) + hoverMinHeight`.
            let up = random.next_int(hover_max_height - hover_min_height + 1) + hover_min_height;
            let pos = RandomPos::move_up_to_above_solid(pos, up, world.max_y(), |p| {
                GoalUtils::is_solid(world, p)
            });
            if GoalUtils::is_water(world, pos) || GoalUtils::has_malus(world, mob, pos) {
                None
            } else {
                Some(pos)
            }
        })
    }
}

/// `AirRandomPos` — `AirRandomPos`: an air position toward `towards_pos`, drawn by
/// `AirAndWaterRandomPos` inside the `RandomPos` retry loop, and refused when it is water.
pub struct AirRandomPos;

impl AirRandomPos {
    /// `AirRandomPos.getPosTowards(mob, horizontalDist, verticalDist, flyingHeight, towardsPos,
    /// maxXzRadiansFromDir)`.
    #[allow(clippy::too_many_arguments)]
    pub fn get_pos_towards(
        mob: &PathMob,
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        horizontal_dist: i32,
        vertical_dist: i32,
        flying_height: i32,
        towards_pos: Vec3,
        max_xz_radians_from_dir: f64,
    ) -> Option<Vec3> {
        let dir = subtract(towards_pos, mob.pos);
        let restrict = GoalUtils::mob_restricted(mob, horizontal_dist as f64);
        RandomPos::generate_random_pos(world, random, |random| {
            let pos = AirAndWaterRandomPos::generate_random_pos(
                mob,
                world,
                random,
                horizontal_dist,
                vertical_dist,
                flying_height,
                dir.x,
                dir.z,
                max_xz_radians_from_dir,
                restrict,
            )?;
            if GoalUtils::is_water(world, pos) {
                None
            } else {
                Some(pos)
            }
        })
    }
}

/// `GoalUtils` — `GoalUtils`.
pub struct GoalUtils;

impl GoalUtils {
    /// `GoalUtils.hasGroundPathNavigation(Mob)` — `GoalUtils`.
    pub fn has_ground_path_navigation(nav: &crate::navigation::PathNavigation) -> bool {
        nav.can_navigate_ground()
    }

    /// `GoalUtils.mobRestricted(PathfinderMob, double)` — `GoalUtils`.
    pub fn mob_restricted(mob: &PathMob, horizontal_dist: f64) -> bool {
        if !mob.has_home() {
            return false;
        }
        let d = block_pos_dist_to_center(mob.home_pos, mob.pos);
        d < mob.home_radius as f64 + horizontal_dist + 1.0
    }

    /// `GoalUtils.isOutsideLimits(BlockPos, PathfinderMob)` — `GoalUtils`.
    pub fn is_outside_limits(world: &dyn MobWorld, pos: BlockPos) -> bool {
        world.is_outside_build_height(pos.y)
    }

    /// `GoalUtils.isRestricted(boolean, PathfinderMob, BlockPos)` — `GoalUtils`.
    pub fn is_restricted_block(restrict: bool, mob: &PathMob, pos: BlockPos) -> bool {
        restrict && !mob.is_within_home_block(pos)
    }

    /// `GoalUtils.isRestricted(boolean, PathfinderMob, Vec3)` — `GoalUtils`.
    pub fn is_restricted_vec(restrict: bool, mob: &PathMob, pos: Vec3) -> bool {
        restrict && !mob.is_within_home_vec(pos)
    }

    /// `GoalUtils.isNotStable(PathNavigation, BlockPos)` — `GoalUtils`.
    pub fn is_not_stable(world: &dyn MobWorld, mob: &PathMob, pos: BlockPos) -> bool {
        !world.is_stable_destination(mob, pos)
    }

    /// `GoalUtils.isWater(PathfinderMob, BlockPos)` — `GoalUtils`.
    pub fn is_water(world: &dyn MobWorld, pos: BlockPos) -> bool {
        world.is_water(pos)
    }

    /// `GoalUtils.hasMalus(PathfinderMob, BlockPos)` — `GoalUtils`.
    pub fn has_malus(world: &dyn MobWorld, mob: &PathMob, pos: BlockPos) -> bool {
        let mut ctx = PathfindingContext::new(world, mob.block_position());
        let ty = get_path_type_static(&mut ctx, pos.x, pos.y, pos.z);
        mob.pathfinding_malus(ty) != 0.0
    }

    /// `GoalUtils.isSolid(PathfinderMob, BlockPos)` — `GoalUtils`.
    pub fn is_solid(world: &dyn MobWorld, pos: BlockPos) -> bool {
        world.is_solid(pos)
    }
}

fn subtract(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x - b.x, a.y - b.y, a.z - b.z)
}

fn length(v: Vec3) -> f64 {
    (v.x * v.x + v.y * v.y + v.z * v.z).sqrt()
}

/// `BlockPos.distToCenterSqr(Vec3)`-style distance from a block to a position.
fn block_pos_dist_to_center(pos: BlockPos, to: Vec3) -> f64 {
    let dx = pos.x as f64 + 0.5 - to.x;
    let dy = pos.y as f64 + 0.5 - to.y;
    let dz = pos.z as f64 + 0.5 - to.z;
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// `PrepareRamNearestTarget.calculateRammingStartPosition`
/// (`PrepareRamNearestTarget`) for a live world: the four-direction
/// walkable-cell scan, filtered to cells reachable by the path navigator and
/// ordered by the body's squared distance.
///
/// `is_walkable_block` is vanilla's `isWalkableBlock`:
/// `navigation.isStableDestination(pos) && getPathfindingMalus(
/// WalkNodeEvaluator.getPathTypeStatic(body, pos)) == 0`.
pub fn ram_start_position(
    world: &dyn MobWorld,
    mob: &PathMob,
    nav: &mut crate::navigation::PathNavigation,
    target: BlockPos,
    min_ram_distance: i32,
    max_ram_distance: i32,
) -> Option<BlockPos> {
    let mut ctx = PathfindingContext::new(world, mob.block_position());
    let mut is_walkable = |pos: BlockPos| {
        nav.is_stable_destination(world, mob, pos)
            && mob.pathfinding_malus(get_path_type_static(&mut ctx, pos.x, pos.y, pos.z)) == 0.0
    };
    if !is_walkable(target) {
        return None;
    }
    let mut candidates: Vec<BlockPos> = Vec::with_capacity(4);
    // `Direction.Plane.HORIZONTAL` in declaration order: NORTH, SOUTH, WEST, EAST.
    for (dx, dz) in [(0, -1), (0, 1), (-1, 0), (1, 0)] {
        let mut cursor = target;
        for _ in 0..max_ram_distance {
            let next = BlockPos::new(cursor.x + dx, cursor.y, cursor.z + dz);
            if !is_walkable(next) {
                break;
            }
            cursor = next;
        }
        let manhattan =
            (cursor.x - target.x).abs() + (cursor.y - target.y).abs() + (cursor.z - target.z).abs();
        if manhattan >= min_ram_distance {
            candidates.push(cursor);
        }
    }
    // `possibleRamPositions.stream().sorted(comparingDouble(body.blockPosition()::distSqr))`
    // then the first the navigator can reach.
    let from = mob.block_position();
    candidates.sort_by(|a, b| {
        let da = ((a.x - from.x) as f64).powi(2) + ((a.y - from.y) as f64).powi(2) + ((a.z - from.z) as f64).powi(2);
        let db = ((b.x - from.x) as f64).powi(2) + ((b.y - from.y) as f64).powi(2) + ((b.z - from.z) as f64).powi(2);
        da.total_cmp(&db)
    });
    candidates.into_iter().find(|pos| {
        nav.create_path(world, mob, *pos, 0)
            .is_some_and(|p| p.can_reach())
    })
}

#[cfg(test)]
mod ram_tests {
    use super::*;
    use crate::navigation::PathNavigation;
    use crate::world::GridWorld;

    /// A stone floor at y=63 with air above, one row per case.
    fn floor(world: &mut GridWorld, x0: i32, x1: i32, z0: i32, z1: i32) {
        for x in x0..=x1 {
            for z in z0..=z1 {
                world.set(x, 62, z, "minecraft:stone");
            }
        }
    }

    fn body_at(x: i32, y: i32, z: i32) -> PathMob {
        let mut mob = PathMob::default();
        mob.pos = Vec3::new(x as f64 + 0.5, y as f64, z as f64 + 0.5);
        mob.on_ground = true;
        mob
    }

    /// The four horizontal directions are scanned and each candidate is the
    /// FURTHEST walkable cell within `max_ram_distance`
    /// (`PrepareRamNearestTarget`), kept only when at least
    /// `min_ram_distance` away by Manhattan distance.
    #[test]
    fn the_scan_takes_the_furthest_walkable_cell_per_direction() {
        let mut world = GridWorld::new();
        floor(&mut world, -10, 10, -10, 10);
        let mut nav = PathNavigation::ground(16.0);
        let target = BlockPos::new(0, 63, 0);
        let start = ram_start_position(&world, &body_at(6, 63, 0), &mut nav, target, 4, 7)
            .expect("a ram start exists on an open floor");
        // The candidate is one of the four extremes at distance 7; the body is at
        // x=6, so the nearest extreme is x=-7 (distance 13) or x=+7 (distance 1):
        // the sorted order picks x=+7.
        assert_eq!(start, BlockPos::new(7, 63, 0), "nearest extreme to the body");
    }

    /// An obstacle shortens that direction's candidate (the loop stops before
    /// the blocked cell), and a direction that never reaches `min_ram_distance`
    /// is dropped.
    #[test]
    fn blocked_cells_shorten_or_drop_a_direction() {
        let mut world = GridWorld::new();
        floor(&mut world, -10, 10, -10, 10);
        // Block the floor 3 cells north of the target so that direction stops at 2.
        world.set(0, 62, -3, "minecraft:stone");
        world.set(0, 63, -3, "minecraft:stone");
        let mut nav = PathNavigation::ground(16.0);
        let target = BlockPos::new(0, 63, 0);
        let start = ram_start_position(&world, &body_at(0, 63, 5), &mut nav, target, 4, 7)
            .expect("the south side still offers distance 7");
        // The body sits at z=5, so the nearest valid extreme is z=+7.
        assert_eq!(start, BlockPos::new(0, 63, 7));
    }

    /// A target cell that is not walkable yields no ram at all
    /// (`PrepareRamNearestTarget`).
    #[test]
    fn an_unwalkable_target_yields_no_ram() {
        // No floor at all under the target: `isStableDestination` is false.
        let world = GridWorld::new();
        let mut nav = PathNavigation::ground(16.0);
        let target = BlockPos::new(0, 63, 0);
        assert_eq!(
            ram_start_position(&world, &body_at(3, 63, 0), &mut nav, target, 4, 7),
            None
        );
    }
}

/// `BlockPos.withinBoxByManhattanDistance(origin, reachX, reachY, reachZ)` (`BlockPos`),
/// the order `LevelReader.findBlocksInBoxByManhattanDistance` scans in: by depth
/// `|dx| + |dy| + |dz|` from the origin, then by `x`, then `y`, then the mirrored `z` pair.
pub struct ManhattanBox {
    origin: BlockPos,
    reach_x: i32,
    reach_y: i32,
    reach_z: i32,
    max_depth: i32,
    depth: i32,
    max_x: i32,
    max_y: i32,
    x: i32,
    y: i32,
    /// The `(dx, dy, dz)` whose mirrored `z` (`-dz`) is returned next (`zMirror`).
    pending_mirror: Option<(i32, i32, i32)>,
    done: bool,
}

impl ManhattanBox {
    pub fn new(origin: BlockPos, reach_x: i32, reach_y: i32, reach_z: i32) -> Self {
        Self {
            origin,
            reach_x,
            reach_y,
            reach_z,
            max_depth: reach_x + reach_y + reach_z,
            depth: 0,
            max_x: 0,
            max_y: 0,
            x: 0,
            y: 0,
            pending_mirror: None,
            done: false,
        }
    }

    fn at(&self, dx: i32, dy: i32, dz: i32) -> BlockPos {
        BlockPos::new(self.origin.x + dx, self.origin.y + dy, self.origin.z + dz)
    }
}

impl Iterator for ManhattanBox {
    type Item = BlockPos;

    /// `BlockPos.manhattanOrdered`'s `computeNext` (`BlockPos`).
    fn next(&mut self) -> Option<BlockPos> {
        if let Some((dx, dy, dz)) = self.pending_mirror.take() {
            return Some(BlockPos::new(self.origin.x + dx, self.origin.y + dy, self.origin.z - dz));
        }
        while !self.done {
            if self.y > self.max_y {
                self.x += 1;
                if self.x > self.max_x {
                    self.depth += 1;
                    if self.depth > self.max_depth {
                        self.done = true;
                        return None;
                    }
                    self.max_x = self.reach_x.min(self.depth);
                    self.x = -self.max_x;
                }
                self.max_y = self.reach_y.min(self.depth - self.x.abs());
                self.y = -self.max_y;
            }
            let (dx, dy) = (self.x, self.y);
            let dz = self.depth - dx.abs() - dy.abs();
            let found = (dz <= self.reach_z).then(|| {
                if dz != 0 {
                    self.pending_mirror = Some((dx, dy, dz));
                }
                self.at(dx, dy, dz)
            });
            // The `for` update `this.y++` runs after the body, found or not.
            self.y += 1;
            if found.is_some() {
                return found;
            }
        }
        None
    }
}

#[cfg(test)]
mod manhattan_box_tests {
    use super::*;

    /// `BlockPos.withinBoxByManhattanDistance` scans the whole box by depth, then `x`, then `y`,
    /// then the mirrored `z` pair (`BlockPos`): the origin, then the six depth-one
    /// cells in that order, then depth two and on.
    #[test]
    fn a_reach_one_box_scans_the_origin_then_each_depth_one_cell_in_order() {
        let origin = BlockPos::new(10, 20, 30);
        let got: Vec<(i32, i32, i32)> = ManhattanBox::new(origin, 1, 1, 1)
            .map(|p| (p.x - origin.x, p.y - origin.y, p.z - origin.z))
            .collect();
        assert_eq!(
            &got[..7],
            &[(0, 0, 0), (-1, 0, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1), (0, 1, 0), (1, 0, 0)]
        );
        assert_eq!(got.len(), 27, "the reach-1 box is the 3x3x3 cube");
    }

    /// The box holds every cell within the reach on each axis, each visited once, nearest first.
    #[test]
    fn a_reach_two_box_visits_every_cell_once_nearest_first() {
        let origin = BlockPos::new(0, 0, 0);
        let cells: Vec<(i32, i32, i32)> = ManhattanBox::new(origin, 2, 2, 2).map(|p| (p.x, p.y, p.z)).collect();
        assert_eq!(cells.len(), 125);
        let mut sorted = cells.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 125);
        assert!(cells.windows(2).all(|w| {
            let depth = |c: &(i32, i32, i32)| c.0.abs() + c.1.abs() + c.2.abs();
            depth(&w[0]) <= depth(&w[1])
        }));
    }
}
