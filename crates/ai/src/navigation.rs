//! Path navigation wrappers.
//! Vanilla `navigation* Java`.

use std::cell::RefCell;

use mc_data::math::{BlockPos, Vec3};

use crate::control::Controls;
use crate::mth;
use crate::pathfinder::{
    AmphibiousNodeEvaluator, FlyNodeEvaluator, Path, PathFinder, PathType, SwimNodeEvaluator,
    WalkNodeEvaluator,
};
use crate::world::{EntityRef, MobWorld, PathMob};

struct PathScratch {
    walk: WalkNodeEvaluator,
    fly: FlyNodeEvaluator,
    amphibious: AmphibiousNodeEvaluator,
    swim: SwimNodeEvaluator,
    finder: PathFinder,
}

impl PathScratch {
    fn new() -> Self {
        Self {
            walk: WalkNodeEvaluator::new(),
            fly: FlyNodeEvaluator::new(),
            amphibious: AmphibiousNodeEvaluator::new(false),
            swim: SwimNodeEvaluator::new(false),
            finder: PathFinder::new(1),
        }
    }
}

thread_local! {
    static PATH_SCRATCH: RefCell<Option<Box<PathScratch>>> = const { RefCell::new(None) };
}

fn with_path_scratch<R>(f: impl FnOnce(&mut PathScratch) -> R) -> R {
    PATH_SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(mut slot) => {
            let s = slot.get_or_insert_with(|| Box::new(PathScratch::new()));
            f(s)
        }
        Err(_) => f(&mut PathScratch::new()),
    })
}

#[allow(clippy::too_many_arguments)]
fn run_walk_path(
    can_float: bool,
    can_open_doors: bool,
    can_walk_over_fences: bool,
    max_visited_nodes: i32,
    world: &dyn MobWorld,
    mob: &PathMob,
    dest: BlockPos,
    max_len: f32,
    reach_range: i32,
    max_visited_nodes_multiplier: f32,
) -> Option<Path> {
    with_path_scratch(|s| {
        s.walk.base.can_float = can_float;
        s.walk.base.can_open_doors = can_open_doors;
        s.walk.base.can_walk_over_fences = can_walk_over_fences;
        s.finder.set_max_visited_nodes(max_visited_nodes);
        s.finder.find_path(
            &mut s.walk,
            world,
            mob,
            &[dest],
            max_len,
            reach_range,
            max_visited_nodes_multiplier,
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn run_fly_path(
    can_float: bool,
    max_visited_nodes: i32,
    world: &dyn MobWorld,
    mob: &PathMob,
    dest: BlockPos,
    max_len: f32,
    reach_range: i32,
    max_visited_nodes_multiplier: f32,
) -> Option<Path> {
    with_path_scratch(|s| {
        s.fly.walk.base.can_float = can_float;
        s.finder.set_max_visited_nodes(max_visited_nodes);
        s.finder.find_path(
            &mut s.fly,
            world,
            mob,
            &[dest],
            max_len,
            reach_range,
            max_visited_nodes_multiplier,
        )
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_amphibious_path(
    prefers_shallow_swimming: bool,
    max_visited_nodes: i32,
    world: &dyn MobWorld,
    mob: &PathMob,
    targets: &[BlockPos],
    max_len: f32,
    reach_range: i32,
    max_visited_nodes_multiplier: f32,
) -> Option<Path> {
    with_path_scratch(|s| {
        s.amphibious.set_prefers_shallow_swimming(prefers_shallow_swimming);
        s.finder.set_max_visited_nodes(max_visited_nodes);
        s.finder.find_path(
            &mut s.amphibious,
            world,
            mob,
            targets,
            max_len,
            reach_range,
            max_visited_nodes_multiplier,
        )
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_swim_path(
    allow_breaching: bool,
    max_visited_nodes: i32,
    world: &dyn MobWorld,
    mob: &PathMob,
    dest: BlockPos,
    max_len: f32,
    reach_range: i32,
    max_visited_nodes_multiplier: f32,
) -> Option<Path> {
    with_path_scratch(|s| {
        s.swim.set_allow_breaching(allow_breaching);
        s.finder.set_max_visited_nodes(max_visited_nodes);
        s.finder.find_path(
            &mut s.swim,
            world,
            mob,
            &[dest],
            max_len,
            reach_range,
            max_visited_nodes_multiplier,
        )
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavKind {
    Ground,
    Flying,
    WaterBound,
    WallClimber,
    Amphibious,
}

/// `PathNavigation` shared state — `PathNavigation`.
pub struct PathNavigation {
    pub kind: NavKind,
    pub path: Option<Path>,
    pub speed_modifier: f64,
    /// `WallClimberNavigation.pathToPosition` (`WallClimberNavigation`): the block the last `createPath` or
    /// `moveTo(Entity)` aimed at; a wall climber with no path walks straight at it. Only set for `NavKind::WallClimber`.
    pub path_to_position: Option<BlockPos>,
    /// `tick` (the per-tick counter) — `PathNavigation`.
    pub tick: i32,
    pub max_visited_nodes_multiplier: f32,
    pub required_path_length: f32,
    pub reach_range: i32,
    pub target_pos: Option<BlockPos>,
    pub is_stuck: bool,
    pub can_float: bool,
    pub can_open_doors: bool,
    pub can_walk_over_fences: bool,
    pub avoid_sun: bool,
    pub allow_breaching: bool,
    /// `GroundPathNavigation.canPathToTargetsBelowSurface` (`GroundPathNavigation`, default false): when false a
    /// ground target is first moved to the surface (`findSurfacePosition`, `GroundPathNavigation`).
    pub can_path_to_targets_below_surface: bool,
    pub max_visited_nodes: i32,
    pub last_stuck_check: i32,
    pub last_stuck_check_pos: Vec3,
    pub timeout_cached_node: BlockPos,
    pub timeout_timer: i64,
    pub last_timeout_check: i64,
    pub timeout_limit: f64,
    pub max_distance_to_waypoint: f32,
    /// `hasDelayedRecomputation` — `PathNavigation`.
    pub has_delayed_recomputation: bool,
    pub time_last_recompute: i64,
}

impl PathNavigation {
    pub fn ground(follow_range: f64) -> Self {
        Self::new(NavKind::Ground, follow_range)
    }
    pub fn flying(follow_range: f64) -> Self {
        Self::new(NavKind::Flying, follow_range)
    }
    pub fn water_bound(follow_range: f64, allow_breaching: bool) -> Self {
        let mut n = Self::new(NavKind::WaterBound, follow_range);
        n.allow_breaching = allow_breaching;
        n
    }
    pub fn wall_climber(follow_range: f64) -> Self {
        Self::new(NavKind::WallClimber, follow_range)
    }
    pub fn amphibious(follow_range: f64) -> Self {
        Self::new(NavKind::Amphibious, follow_range)
    }

    fn new(kind: NavKind, follow_range: f64) -> Self {
        let max = mth::floor_f64(follow_range * 16.0);
        Self {
            kind,
            path: None,
            speed_modifier: 1.0,
            path_to_position: None,
            tick: 0,
            max_visited_nodes_multiplier: 1.0,
            required_path_length: 16.0,
            reach_range: 1,
            target_pos: None,
            is_stuck: false,
            can_float: false,
            can_open_doors: false,
            can_walk_over_fences: false,
            avoid_sun: false,
            allow_breaching: false,
            can_path_to_targets_below_surface: false,
            max_visited_nodes: max.max(1),
            last_stuck_check: 0,
            last_stuck_check_pos: Vec3::ZERO,
            timeout_cached_node: BlockPos::ZERO,
            timeout_timer: 0,
            last_timeout_check: 0,
            timeout_limit: 0.0,
            max_distance_to_waypoint: 0.5,
            has_delayed_recomputation: false,
            time_last_recompute: 0,
        }
    }

    pub fn is_done(&self) -> bool {
        self.path.as_ref().map(|p| p.is_done()).unwrap_or(true)
    }

    pub fn is_in_progress(&self) -> bool {
        !self.is_done()
    }

    pub fn stop(&mut self) {
        self.path = None;
    }

    /// `PathNavigation.setSpeedModifier` — `PathNavigation`.
    pub fn set_speed_modifier(&mut self, speed: f64) {
        self.speed_modifier = speed;
    }

    pub fn set_max_visited_nodes_multiplier(&mut self, m: f32) {
        self.max_visited_nodes_multiplier = m;
    }

    pub fn reset_max_visited_nodes_multiplier(&mut self) {
        self.max_visited_nodes_multiplier = 1.0;
    }

    /// `PathNavigation.resetStuckTimeout` — `PathNavigation`.
    pub fn reset_stuck_timeout(&mut self) {
        self.timeout_cached_node = BlockPos::ZERO;
        self.timeout_timer = 0;
        self.timeout_limit = 0.0;
        self.is_stuck = false;
    }

    fn timeout_path(&mut self) {
        self.reset_stuck_timeout();
        self.stop();
    }

    /// `PathNavigation.recomputePath` — `PathNavigation`.
    pub fn recompute_path(&mut self, world: &dyn MobWorld, mob: &PathMob) {
        if !world.update_pathfinding_on_block_update() {
            self.has_delayed_recomputation = false;
            return;
        }
        if world.game_time() - self.time_last_recompute <= 20 || !self.can_update_path(mob) {
            self.has_delayed_recomputation = true;
        } else if let Some(target) = self.target_pos {
            self.path = None;
            self.path = self.create_path(world, mob, target, self.reach_range);
            self.time_last_recompute = world.game_time();
            self.has_delayed_recomputation = false;
        }
    }

    /// `PathNavigation.createPath(BlockPos, int)` — `PathNavigation`.
    pub fn create_path(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        dest: BlockPos,
        reach_range: i32,
    ) -> Option<Path> {
        // `WallClimberNavigation.createPath` (`WallClimberNavigation`) remembers the destination.
        if self.kind == NavKind::WallClimber {
            self.path_to_position = Some(dest);
        }
        self.create_path_impl(world, mob, dest, reach_range, true)
    }

    /// `PathNavigation.createPath(Set<BlockPos>, int)` (`PathNavigation` → the
    /// protected): the multi-target search `AcquirePoi.findPathToPois` uses
    /// (`AcquirePoi`). Unlike the single-target `GroundPathNavigation.createPath(BlockPos,
    /// int)` (`GroundPathNavigation`), it does **not** surface-find — the target node is
    /// the exact block, so a job site sealed in stone is not reached. The port has no multi-target
    /// `createPath`; the AcquirePoi probe (`villager_can_reach` with `surface_find = false`) uses
    /// this variant one candidate at a time.
    pub fn create_path_no_surface(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        dest: BlockPos,
        reach_range: i32,
    ) -> Option<Path> {
        self.create_path_impl(world, mob, dest, reach_range, false)
    }

    fn create_path_impl(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        dest: BlockPos,
        reach_range: i32,
        surface_find: bool,
    ) -> Option<Path> {
        // `GroundPathNavigation.createPath(BlockPos, reach)` (`GroundPathNavigation`): a ground mob searches for
        // the surface above the requested cell unless `canPathToTargetsBelowSurface`. The entity overload goes through it too
        // (`GroundPathNavigation`).
        let dest = if surface_find && self.kind == NavKind::Ground && !self.can_path_to_targets_below_surface {
            find_surface_position(world, dest)
        } else {
            dest
        };
        if mob.pos.y < world.min_y() as f64 {
            return None;
        }
        if !self.can_update_path(mob) {
            return None;
        }
        if let Some(path) = &self.path {
            if !path.is_done() && self.target_pos == Some(dest) {
                return Some(path.clone());
            }
        }
        let max_len = self.max_path_length(mob) as f32;
        let path = match self.kind {
            NavKind::Ground | NavKind::WallClimber => run_walk_path(
                self.can_float,
                self.can_open_doors,
                self.can_walk_over_fences,
                self.max_visited_nodes,
                world,
                mob,
                dest,
                max_len,
                reach_range,
                self.max_visited_nodes_multiplier,
            ),
            NavKind::WaterBound => crate::pathfinder::find_swim_path(
                world,
                mob,
                dest,
                self.max_visited_nodes,
                max_len,
                reach_range,
                self.max_visited_nodes_multiplier,
                self.allow_breaching,
            ),
            // `FlyingPathNavigation.createPathFinder` (`FlyingPathNavigation`)
            // installs `FlyNodeEvaluator`; a flying mob's A* explores the six
            // axis neighbours plus the 12 diagonals through open cells
            // (`FlyNodeEvaluator.getNeighbors`, `FlyNodeEvaluator`),
            // not the walk evaluator's jump/drop set.
            NavKind::Flying => run_fly_path(
                self.can_float,
                self.max_visited_nodes,
                world,
                mob,
                dest,
                max_len,
                reach_range,
                self.max_visited_nodes_multiplier,
            ),
            // `AmphibiousPathNavigation.createPathFinder` (`AmphibiousPathNavigation`): `AmphibiousNodeEvaluator`.
            NavKind::Amphibious => crate::pathfinder::find_amphibious_path(
                world,
                mob,
                &[dest],
                max_len,
                reach_range,
                self.max_visited_nodes,
                self.max_visited_nodes_multiplier,
            ),
        };
        if let Some(p) = &path {
            self.target_pos = Some(p.target);
            self.reach_range = reach_range;
            self.reset_stuck_timeout();
        }
        path
    }

    /// `PathNavigation.createPath(double, double, double, int)` — `PathNavigation`.
    pub fn create_path_xyz(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        x: f64,
        y: f64,
        z: f64,
        reach_range: i32,
    ) -> Option<Path> {
        let pos = BlockPos::new(mth::floor_f64(x), mth::floor_f64(y), mth::floor_f64(z));
        self.create_path(world, mob, pos, reach_range)
    }

    /// `PathNavigation.createPath(Entity, int)` — `PathNavigation`.
    pub fn create_path_to_entity(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        target: &EntityRef,
        reach_range: i32,
    ) -> Option<Path> {
        self.create_path(world, mob, target.block_pos(), reach_range)
    }

    /// `PathNavigation.getMaxPathLength` — `PathNavigation`.
    pub fn max_path_length(&self, mob: &PathMob) -> f64 {
        mob.follow_range.max(self.required_path_length as f64)
    }

    /// `PathNavigation.moveTo(Path, double)` — `PathNavigation`.
    pub fn move_to(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        path: Option<Path>,
        speed: f64,
    ) -> bool {
        let Some(new_path) = path else {
            self.path = None;
            return false;
        };
        if !new_path.same_as(self.path.as_ref()) {
            self.path = Some(new_path);
        }
        if self.is_done() {
            return false;
        }
        self.trim_path(world, mob);
        if self.path.as_ref().map(|p| p.node_count()).unwrap_or(0) == 0 {
            return false;
        }
        self.speed_modifier = speed;
        let mob_pos = self.get_temp_mob_pos(world, mob);
        self.last_stuck_check = self.tick;
        self.last_stuck_check_pos = mob_pos;
        true
    }

    /// `PathNavigation.moveTo(double, double, double, double)` — `PathNavigation`.
    pub fn move_to_xyz(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        x: f64,
        y: f64,
        z: f64,
        speed: f64,
    ) -> bool {
        let path = self.create_path_xyz(world, mob, x, y, z, 1);
        self.move_to(world, mob, path, speed)
    }

    /// `PathNavigation.moveTo(x, y, z, accuracy, speed)` — `PathNavigation`: as
    /// [`move_to_xyz`], but the path may end `accuracy` blocks short of the target (the bee's
    /// `closeEnough`, `Bee`'s `pathfindDirectlyTowards`).
    pub fn move_to_xyz_within(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        x: f64,
        y: f64,
        z: f64,
        accuracy: i32,
        speed: f64,
    ) -> bool {
        let path = self.create_path_xyz(world, mob, x, y, z, accuracy);
        self.move_to(world, mob, path, speed)
    }

    /// `PathNavigation.moveTo(Entity, double)` — `PathNavigation`.
    pub fn move_to_entity(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        target: &EntityRef,
        speed: f64,
    ) -> bool {
        if self.kind == NavKind::WallClimber {
            // `WallClimberNavigation.moveTo(Entity, double)` (`WallClimberNavigation`): with no path, the
            // target block becomes the direct-walk destination and the call still succeeds.
            if let Some(path) = self.create_path_to_entity(world, mob, target, 0) {
                return self.move_to(world, mob, Some(path), speed);
            }
            self.path_to_position = Some(target.block_pos());
            self.speed_modifier = speed;
            return true;
        }
        self.move_to_entity_reach(world, mob, target, 1, speed)
    }

    /// `PathNavigation.moveTo(Entity target, int reachRange, double speed)` (`PathNavigation`).
    pub fn move_to_entity_reach(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        target: &EntityRef,
        reach_range: i32,
        speed: f64,
    ) -> bool {
        let path = self.create_path_to_entity(world, mob, target, reach_range);
        self.move_to(world, mob, path, speed)
    }

    /// `WallClimberNavigation.tick`'s idle branch (`WallClimberNavigation`): steer the move control at
    /// `pathToPosition` until the mob is within its own width of that block's centre, or it stands at the block's height
    /// and the block is within reach horizontally; then forget it.
    fn wall_climber_direct_tick(&mut self, mob: &mut PathMob, controls: &mut Controls) {
        let Some(target) = self.path_to_position else {
            return;
        };
        let width = mob.bb_width as f64;
        let target_center_close = |p: Vec3| {
            let dx = target.x as f64 + 0.5 - p.x;
            let dy = target.y as f64 + 0.5 - p.y;
            let dz = target.z as f64 + 0.5 - p.z;
            dx * dx + dy * dy + dz * dz < width * width
        };
        // `BlockPos.containing(target.x, mob.y, target.z).closerToCenterThan(mob.position(), width)`.
        let column_close = |p: Vec3| {
            let block = BlockPos::new(target.x, mth::floor_f64(p.y), target.z);
            let dx = block.x as f64 + 0.5 - p.x;
            let dy = block.y as f64 + 0.5 - p.y;
            let dz = block.z as f64 + 0.5 - p.z;
            dx * dx + dy * dy + dz * dz < width * width
        };
        if !target_center_close(mob.pos) && (!(mob.pos.y > target.y as f64) || !column_close(mob.pos)) {
            controls.move_control_mut().set_wanted_position(
                target.x as f64,
                target.y as f64,
                target.z as f64,
                self.speed_modifier,
            );
        } else {
            self.path_to_position = None;
        }
    }

    /// `PathNavigation.tick` — `PathNavigation`.
    pub fn tick(&mut self, world: &dyn MobWorld, mob: &mut PathMob, controls: &mut Controls) {
        // `WallClimberNavigation.tick` (`WallClimberNavigation`): with no path, the mob walks straight at the
        // remembered block; that is how a spider reaches a target across a wall no path can reach, and the wall's
        // horizontal collision then sets its climb flag.
        if self.kind == NavKind::WallClimber && self.is_done() {
            self.wall_climber_direct_tick(mob, controls);
            return;
        }
        self.tick += 1;
        if self.has_delayed_recomputation {
            self.recompute_path(world, mob);
        }

        if !self.is_done() {
            if self.can_update_path(mob) {
                self.follow_the_path(world, mob);
            } else if self.path.as_ref().map(|p| !p.is_done()).unwrap_or(false) {
                if self.kind == NavKind::Flying {
                    // `FlyingPathNavigation.tick` — `FlyingPathNavigation`.
                    let path = self.path.as_ref().unwrap();
                    let pos = path.next_entity_pos(mob);
                    if mob.block_position().x == mth::floor_f64(pos.x)
                        && mob.block_y() == mth::floor_f64(pos.y)
                        && mob.block_position().z == mth::floor_f64(pos.z)
                    {
                        self.path.as_mut().unwrap().advance();
                    }
                } else {
                    let mob_pos = self.get_temp_mob_pos(world, mob);
                    let path = self.path.as_ref().unwrap();
                    let pos = path.next_entity_pos(mob);
                    if mob_pos.y > pos.y
                        && !mob.on_ground
                        && mth::floor_f64(mob_pos.x) == mth::floor_f64(pos.x)
                        && mth::floor_f64(mob_pos.z) == mth::floor_f64(pos.z)
                    {
                        self.path.as_mut().unwrap().advance();
                    }
                }
            }

            if !self.is_done() {
                let target = self.path.as_ref().unwrap().next_entity_pos(mob);
                let ground_y = self.get_ground_y_for(world, mob, target);
                // `Mob.getMoveControl().setWantedPosition(...)`
                // (`PathNavigation.followThePath`) — polymorphic: the
                // ghast's control replaces the generic one.
                controls
                    .move_control_mut()
                    .set_wanted_position(target.x, ground_y, target.z, self.speed_modifier);
            }
        }
    }

    /// `PathNavigation.getGroundY` — `PathNavigation`, accounting for lava-standing mobs (`Strider`).
    fn get_ground_y_for(&self, world: &dyn MobWorld, mob: &PathMob, target: Vec3) -> f64 {
        if mob.can_stand_on_fluid {
            let block_pos = BlockPos::new(
                mth::floor_f64(target.x),
                mth::floor_f64(target.y),
                mth::floor_f64(target.z),
            );
            if crate::world::is_lava_fluid(world.block_state(block_pos).physics().fluid_type) {
                return block_pos.y as f64 + 0.5;
            }
        }
        self.get_ground_y(world, target)
    }

    /// `PathNavigation.getGroundY` — `PathNavigation`.
    pub fn get_ground_y(&self, world: &dyn MobWorld, target: Vec3) -> f64 {
        if matches!(self.kind, NavKind::WaterBound | NavKind::Amphibious) {
            return target.y;
        }
        let block_pos = BlockPos::new(
            mth::floor_f64(target.x),
            mth::floor_f64(target.y),
            mth::floor_f64(target.z),
        );
        let below = BlockPos::new(block_pos.x, block_pos.y - 1, block_pos.z);
        if world.block_state(below).is_air() {
            target.y
        } else {
            world.get_floor_level(block_pos)
        }
    }

    /// `PathNavigation.getMaxVerticalDistanceToWaypoint` — `PathNavigation`
    /// (1.0), overridden to 0.5 by
    /// `WaterBoundPathNavigation.getMaxVerticalDistanceToWaypoint` —
    /// `WaterBoundPathNavigation`.
    pub fn max_vertical_distance_to_waypoint(&self) -> f64 {
        match self.kind {
            NavKind::WaterBound => 0.5,
            _ => 1.0,
        }
    }

    /// `PathNavigation.followThePath` — `PathNavigation`.
    pub fn follow_the_path(&mut self, world: &dyn MobWorld, mob: &mut PathMob) {
        let mob_pos = self.get_temp_mob_pos(world, mob);
        self.max_distance_to_waypoint = if mob.bb_width > 0.75 {
            mob.bb_width / 2.0
        } else {
            0.75 - mob.bb_width / 2.0
        };
        let (node_pos, node_type) = {
            let path = self.path.as_ref().expect("follow_the_path with no path");
            (path.next_node_pos(), path.next_node().path_type)
        };
        let x_distance = (mob.pos.x - (node_pos.x as f64 + 0.5)).abs();
        let y_distance = (mob.pos.y - node_pos.y as f64).abs();
        let z_distance = (mob.pos.z - (node_pos.z as f64 + 0.5)).abs();
        // `PathNavigation`.
        let close_enough = x_distance < self.max_distance_to_waypoint as f64
            && z_distance < self.max_distance_to_waypoint as f64
            && y_distance < self.max_vertical_distance_to_waypoint();
        if close_enough
            || (Self::can_cut_corner(node_type)
                && self.should_target_next_node_in_direction(world, mob, mob_pos))
        {
            self.path.as_mut().unwrap().advance();
        }

        self.do_stuck_detection(world, mob, mob_pos);
    }

    /// `PathNavigation.shouldTargetNextNodeInDirection` — `PathNavigation`.
    fn should_target_next_node_in_direction(
        &self,
        world: &dyn MobWorld,
        mob: &PathMob,
        mob_position: Vec3,
    ) -> bool {
        let path = self.path.as_ref().expect("no path");
        if path.next_node_index() + 1 >= path.node_count() {
            return false;
        }

        let current_node = mth::at_bottom_center(
            path.node_pos(path.next_node_index()).x,
            path.node_pos(path.next_node_index()).y,
            path.node_pos(path.next_node_index()).z,
        );
        if !closer_than(mob_position, current_node, 2.0) {
            return false;
        }

        if self.can_move_directly(world, mob, mob_position, path.next_entity_pos(mob)) {
            return true;
        }

        let next_node_pos = path.node_pos(path.next_node_index() + 1);
        let next_node = mth::at_bottom_center(next_node_pos.x, next_node_pos.y, next_node_pos.z);
        let mob_to_current = sub(current_node, mob_position);
        let mob_to_next = sub(next_node, mob_position);
        let mob_to_current_sqr = length_sqr(mob_to_current);
        let mob_to_next_sqr = length_sqr(mob_to_next);
        let closer_to_next_than_current = mob_to_next_sqr < mob_to_current_sqr;
        let within_current_block = mob_to_current_sqr < 0.5;
        if !closer_to_next_than_current && !within_current_block {
            return false;
        }

        let mob_direction = normalize(mob_to_current);
        let path_direction = normalize(mob_to_next);
        dot(path_direction, mob_direction) < 0.0
    }

    /// `PathNavigation.doStuckDetection` — `PathNavigation`.
    pub fn do_stuck_detection(&mut self, world: &dyn MobWorld, mob: &PathMob, mob_pos: Vec3) {
        if self.tick - self.last_stuck_check > 100 {
            let effective_speed = if mob.speed >= 1.0 {
                mob.speed
            } else {
                mob.speed * mob.speed
            };
            let threshold_distance = effective_speed * 100.0 * 0.25;
            if dist_sqr(mob_pos, self.last_stuck_check_pos)
                < (threshold_distance * threshold_distance) as f64
            {
                self.is_stuck = true;
                self.stop();
            } else {
                self.is_stuck = false;
            }

            self.last_stuck_check = self.tick;
            self.last_stuck_check_pos = mob_pos;
        }

        if let Some(path) = self.path.as_ref() {
            if !path.is_done() {
                let pos = path.next_node_pos();
                let time = world.game_time();
                if pos == self.timeout_cached_node {
                    self.timeout_timer += time - self.last_timeout_check;
                } else {
                    self.timeout_cached_node = pos;
                    let dist_to_node = dist_sqr(
                        mob_pos,
                        mth::at_bottom_center(
                            self.timeout_cached_node.x,
                            self.timeout_cached_node.y,
                            self.timeout_cached_node.z,
                        ),
                    )
                    .sqrt();
                    self.timeout_limit = if mob.speed > 0.0 {
                        dist_to_node / mob.speed as f64 * 20.0
                    } else {
                        0.0
                    };
                }

                if self.timeout_limit > 0.0 && self.timeout_timer as f64 > self.timeout_limit * 3.0 {
                    self.timeout_path();
                }

                self.last_timeout_check = time;
            }
        }
    }

    /// `PathNavigation.trimPath` — `PathNavigation` (+
    /// `GroundPathNavigation.trimPath` — `GroundPathNavigation`).
    pub fn trim_path(&mut self, world: &dyn MobWorld, mob: &PathMob) {
        let Some(path) = self.path.as_mut() else {
            return;
        };
        for i in 0..path.node_count() {
            let node = path.get_node(i).clone();
            let next_node = if i + 1 < path.node_count() {
                Some(path.get_node(i + 1).clone())
            } else {
                None
            };
            let state = world.block_state(node.as_block_pos());
            if state.is_in_tag("minecraft:cauldrons") {
                let mut moved = node.clone();
                moved.y += 1;
                path.replace_node(i, moved);
                if let Some(next) = next_node {
                    if node.y >= next.y {
                        let mut moved_next = next.clone();
                        moved_next.y = node.y + 1;
                        path.replace_node(i + 1, moved_next);
                    }
                }
            }
        }

        if matches!(self.kind, NavKind::Ground | NavKind::WallClimber) && self.avoid_sun {
            let mob_pos = BlockPos::new(
                mth::floor_f64(mob.pos.x),
                mth::floor_f64(mob.pos.y + 0.5),
                mth::floor_f64(mob.pos.z),
            );
            if world.can_see_sky(mob_pos) {
                return;
            }
            for i in 0..path.node_count() {
                let node = path.get_node(i);
                if world.can_see_sky(node.as_block_pos()) {
                    path.truncate_nodes(i);
                    return;
                }
            }
        }
    }

    /// `PathNavigation.canCutCorner` — `PathNavigation`.
    pub fn can_cut_corner(path_type: PathType) -> bool {
        path_type != PathType::FireInNeighbor
            && path_type != PathType::DamagingInNeighbor
            && path_type != PathType::WalkableDoor
    }

    /// `PathNavigation.canMoveDirectly` — `PathNavigation`: `false`
    /// for ground navigation; `FlyingPathNavigation.canMoveDirectly`
    /// (`FlyingPathNavigation`) clips the segment.
    pub fn can_move_directly(
        &self,
        world: &dyn MobWorld,
        mob: &PathMob,
        start: Vec3,
        stop: Vec3,
    ) -> bool {
        if self.kind != NavKind::Flying {
            return false;
        }
        is_clear_for_movement_between(world, mob, start, stop)
    }

    /// `PathNavigation.isStableDestination(BlockPos)` — `PathNavigation`.
    pub fn is_stable_destination(&self, world: &dyn MobWorld, mob: &PathMob, pos: BlockPos) -> bool {
        // `FlyingPathNavigation` overrides this (`FlyingPathNavigation
        // ); the mob carries the kind, so the trait dispatch is the
        // mob's, exactly as vanilla's virtual call is the navigation's.
        let _ = self;
        world.is_stable_destination(mob, pos)
    }

    /// `PathNavigation.canUpdatePath` — subclass override.
    pub fn can_update_path(&self, mob: &PathMob) -> bool {
        match self.kind {
            // `GroundPathNavigation.canUpdatePath` — `GroundPathNavigation`.
            NavKind::Ground | NavKind::WallClimber => {
                mob.on_ground || mob.in_liquid || mob.is_passenger
            }
            // `FlyingPathNavigation.canUpdatePath` — `FlyingPathNavigation`.
            NavKind::Flying => (self.can_float && mob.in_liquid) || !mob.is_passenger,
            // `WaterBoundPathNavigation.canUpdatePath` — `WaterBoundPathNavigation`.
            NavKind::WaterBound => self.allow_breaching || mob.in_liquid,
            // `AmphibiousPathNavigation.canUpdatePath` — `AmphibiousPathNavigation`.
            NavKind::Amphibious => true,
        }
    }

    /// `PathNavigation.getTempMobPos` — subclass override.
    pub fn get_temp_mob_pos(&self, world: &dyn MobWorld, mob: &PathMob) -> Vec3 {
        match self.kind {
            // `GroundPathNavigation.getTempMobPos` — `GroundPathNavigation`.
            NavKind::Ground | NavKind::WallClimber => {
                Vec3::new(mob.pos.x, self.surface_y(world, mob), mob.pos.z)
            }
            // `WaterBoundPathNavigation.getTempMobPos` — `WaterBoundPathNavigation`
            // and `AmphibiousPathNavigation.getTempMobPos` — `AmphibiousPathNavigation`
            // (`Entity.getY(0.5)`).
            NavKind::WaterBound | NavKind::Amphibious => {
                Vec3::new(mob.pos.x, mob.pos.y + 0.5, mob.pos.z)
            }
            // `FlyingPathNavigation.getTempMobPos` — `FlyingPathNavigation`.
            NavKind::Flying => mob.pos,
        }
    }

    /// `GroundPathNavigation.getSurfaceY` — `GroundPathNavigation`.
    fn surface_y(&self, world: &dyn MobWorld, mob: &PathMob) -> f64 {
        if mob.in_water && self.can_float {
            let mut surface = mob.block_y();
            let mut state = world.block_state(BlockPos::new(
                mth::floor_f64(mob.pos.x),
                surface,
                mth::floor_f64(mob.pos.z),
            ));
            let mut steps = 0;
            while crate::world::is_water_block(state) {
                surface += 1;
                state = world.block_state(BlockPos::new(
                    mth::floor_f64(mob.pos.x),
                    surface,
                    mth::floor_f64(mob.pos.z),
                ));
                steps += 1;
                if steps > 16 {
                    return mob.block_y() as f64;
                }
            }
            surface as f64
        } else {
            mth::floor_f64(mob.pos.y + 0.5) as f64
        }
    }

    /// `PathNavigation.canNavigateGround` — `GroundPathNavigation`.
    pub fn can_navigate_ground(&self) -> bool {
        matches!(self.kind, NavKind::Ground | NavKind::WallClimber)
    }

    /// `PathNavigation.getNodeEvaluator().canFloat()` proxy.
    pub fn can_float(&self) -> bool {
        self.can_float
    }

    pub fn set_can_float(&mut self, can_float: bool) {
        self.can_float = can_float;
    }

    pub fn set_can_open_doors(&mut self, can_open_doors: bool) {
        self.can_open_doors = can_open_doors;
    }

    /// `GroundPathNavigation.setAvoidSun` — `GroundPathNavigation`.
    pub fn set_avoid_sun(&mut self, avoid_sun: bool) {
        self.avoid_sun = avoid_sun;
    }

    /// `PathNavigation.shouldRecomputePath` — `PathNavigation`.
    pub fn should_recompute_path(&self, mob: &PathMob, pos: BlockPos) -> bool {
        if self.has_delayed_recomputation {
            return false;
        }
        let Some(path) = self.path.as_ref() else {
            return false;
        };
        if path.is_done() || path.node_count() == 0 {
            return false;
        }
        let target = path.end_node().unwrap();
        let middle = Vec3::new(
            (target.x as f64 + mob.pos.x) / 2.0,
            (target.y as f64 + mob.pos.y) / 2.0,
            (target.z as f64 + mob.pos.z) / 2.0,
        );
        let d = dist_to_center(middle, pos);
        d < (path.node_count() - path.next_node_index()) as f64
    }
}

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x - b.x, a.y - b.y, a.z - b.z)
}

/// `PathNavigation.isClearForMovementBetween` — `PathNavigation`,
/// reduced to a collision-shape sweep of the segment (the fluid part of the
/// vanilla clip is not modelled; no flying mob uses it in this slice).
pub fn is_clear_for_movement_between(
    world: &dyn MobWorld,
    mob: &PathMob,
    start_pos: Vec3,
    stop_pos: Vec3,
) -> bool {
    let to = Vec3::new(
        stop_pos.x,
        stop_pos.y + mob.bb_height as f64 * 0.5,
        stop_pos.z,
    );
    let hw = mob.bb_width as f64 * 0.5;
    let min = Vec3::new(
        start_pos.x.min(to.x) - hw,
        start_pos.y.min(to.y),
        start_pos.z.min(to.z) - hw,
    );
    let max = Vec3::new(
        start_pos.x.max(to.x) + hw,
        start_pos.y.max(to.y),
        start_pos.z.max(to.z) + hw,
    );
    world.no_collision(mc_data::math::Aabb::new(min.x, min.y, min.z, max.x, max.y, max.z))
}

fn dist_sqr(a: Vec3, b: Vec3) -> f64 {
    length_sqr(sub(a, b))
}

fn length_sqr(v: Vec3) -> f64 {
    v.x * v.x + v.y * v.y + v.z * v.z
}

fn normalize(v: Vec3) -> Vec3 {
    let len = length_sqr(v).sqrt();
    if len < 1.0e-5 {
        Vec3::ZERO
    } else {
        Vec3::new(v.x / len, v.y / len, v.z / len)
    }
}

fn dot(a: Vec3, b: Vec3) -> f64 {
    a.x * b.x + a.y * b.y + a.z * b.z
}

fn closer_than(a: Vec3, b: Vec3, dist: f64) -> bool {
    length_sqr(sub(a, b)) < dist * dist
}

/// `Vec3i.closerToCenterThan(Vec3, double)` for a `BlockPos`.
fn dist_to_center(center: Vec3, pos: BlockPos) -> f64 {
    let dx = center.x - (pos.x as f64 + 0.5);
    let dy = center.y - pos.y as f64;
    let dz = center.z - (pos.z as f64 + 0.5);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

pub type GroundPathNavigation = PathNavigation;
pub type FlyingPathNavigation = PathNavigation;
pub type WaterBoundPathNavigation = PathNavigation;
pub type WallClimberNavigation = PathNavigation;
pub type AmphibiousPathNavigation = PathNavigation;

impl PathNavigation {
    pub fn as_ground(follow: f64) -> GroundPathNavigation {
        Self::ground(follow)
    }
}

// Keep evaluator types referenced so the variants stay compiled into the crate.
#[allow(dead_code)]
fn _touch_evaluators() {
    let _ = FlyNodeEvaluator::new();
    let _ = crate::pathfinder::AmphibiousNodeEvaluator::new(false);
    let _ = SwimNodeEvaluator::new(false);
}

/// `GroundPathNavigation.findSurfacePosition` (`GroundPathNavigation`), with `getChunkNow` taken as loaded
/// (`MobWorld` has no chunk-presence query; the chunk-null early return of `createPath(BlockPos)` is not modelled). An air
/// cell walks down to the first non-air cell and returns the cell above it; a solid cell walks up to the first cell that is
/// not solid; otherwise the cell itself. The walks stop at `min_y` and `max_y` (`LevelReader.getMinY/getMaxY`).
pub fn find_surface_position(world: &dyn MobWorld, pos: BlockPos) -> BlockPos {
    let min_y = world.min_y();
    let max_y = world.max_y();
    let mut pos = pos;
    if world.block_state(pos).is_air() {
        let mut y = pos.y - 1;
        while y >= min_y && world.block_state(BlockPos::new(pos.x, y, pos.z)).is_air() {
            y -= 1;
        }
        if y >= min_y {
            return BlockPos::new(pos.x, y + 1, pos.z);
        }
        let mut up = pos.y + 1;
        while up <= max_y && world.block_state(BlockPos::new(pos.x, up, pos.z)).is_air() {
            up += 1;
        }
        pos = BlockPos::new(pos.x, up, pos.z);
    }
    if !world.is_solid(pos) {
        return pos;
    }
    let mut up = pos.y + 1;
    while up <= max_y && world.is_solid(BlockPos::new(pos.x, up, pos.z)) {
        up += 1;
    }
    BlockPos::new(pos.x, up, pos.z)
}

#[cfg(test)]
mod partial_height_path_tests {
    //! A zombie's path to a cell with no collision (carpet, snow layer) reaches the cell itself. The search
    //! mirrors `PathFinder.findPath` (`PathFinder`): the target node is `getTarget` (block y,
    //! `NodeEvaluator.getTargetNodeAt`, `NodeEvaluator`), the search stops at
    //! `distanceManhattan(target) <= reachRange` with reachRange 0, and it falls back to the best node
    //! (`reached = false`) when the target is never popped. Bottom slabs and beds are not covered here: vanilla
    //! marks them `isPathfindable` false (`SlabBlock`, `AbstractBedBlock`), so their
    //! cells are entered through `tryJumpOn`, and the end-node behaviour needs a lockstep check against vanilla.
    use super::*;
    use crate::world::GridWorld;

    fn zombie_at(x: f64, z: f64) -> PathMob {
        let mut mob = PathMob::default();
        mob.pos = Vec3::new(x, 201.0, z);
        mob.xo = mob.pos.x;
        mob.zo = mob.pos.z;
        mob.on_ground = true;
        mob.eid = 7;
        mob.type_id = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:zombie")
            .expect("zombie") as u16;
        mob.follow_range = 16.0;
        mob.movement_speed = 0.23;
        mob.head_item = mc_data::item::Item::AIR;
        mob
    }

    /// Stone floor at y 200 over x -6..=8, z -4..=4; the zombie stands at y 201 west of the cell under test.
    fn floor() -> GridWorld {
        let mut world = GridWorld::new();
        world.stone_floor(-6, -4, 8, 4, 200);
        world
    }

    /// `(reaches the destination, the path's last node)` of a `reachRange` 0 path (`PathNavigation.createPath`).
    fn path_to(world: &GridWorld, dest: BlockPos) -> (bool, Option<(i32, i32, i32)>) {
        let mob = zombie_at(-3.5, 0.5);
        let mut nav = PathNavigation::new(NavKind::Ground, 16.0);
        match nav.create_path(world, &mob, dest, 0) {
            Some(p) => (p.can_reach(), p.end_node().map(|n| (n.x, n.y, n.z))),
            None => (false, None),
        }
    }

    #[test]
    fn a_plain_floor_cell_is_reached() {
        let world = floor();
        let (reached, end) = path_to(&world, BlockPos::new(3, 201, 0));
        assert!(reached, "control: a floor cell is reached, end {end:?}");
    }

    #[test]
    fn a_zombie_paths_onto_a_carpet() {
        let mut world = floor();
        world.set(3, 201, 0, "minecraft:white_carpet");
        let (reached, end) = path_to(&world, BlockPos::new(3, 201, 0));
        assert!(reached, "the path reaches the carpet cell, end {end:?}");
    }

    #[test]
    fn a_zombie_paths_onto_a_snow_layer() {
        let mut world = floor();
        world.set_props(3, 201, 0, "minecraft:snow", &[("layers", "1")]);
        let (reached, end) = path_to(&world, BlockPos::new(3, 201, 0));
        assert!(reached, "the path reaches the snow cell, end {end:?}");
    }

    /// `GroundPathNavigation.findSurfacePosition` (`GroundPathNavigation`): an air cell and a floor-level
    /// cell stay put, a solid cell moves up to the first non-solid cell above it, and an air cell above the floor walks
    /// down to the cell over the floor.
    #[test]
    fn find_surface_position_walks_to_the_surface() {
        let mut world = floor();
        assert_eq!(find_surface_position(&world, BlockPos::new(3, 201, 0)), BlockPos::new(3, 201, 0), "open floor cell");
        world.set_props(3, 201, 0, "minecraft:oak_slab", &[("type", "bottom")]);
        assert_eq!(find_surface_position(&world, BlockPos::new(3, 201, 0)), BlockPos::new(3, 202, 0), "solid slab walks up");
        assert_eq!(find_surface_position(&world, BlockPos::new(3, 205, 0)), BlockPos::new(3, 202, 0), "air above a slab walks down to its top");
    }

    /// `GroundPathNavigation.createPath(BlockPos)` surface-finds a solid target, while
    /// `PathNavigation.createPath(Set<BlockPos>, int)` — the overload `AcquirePoi.findPathToPois` uses
    /// (`AcquirePoi`, `PathNavigation`) — keeps the exact block. That difference
    /// decides whether a job site sealed in stone is reachable: the surface search climbs onto the
    /// stone and retargets the box's top (`GroundPathNavigation`), the exact target has no
    /// walkable node within the POI `validRange` of 1 at all, so the POI is not claimed.
    #[test]
    fn the_multi_target_overload_does_not_surface_find_a_sealed_target() {
        let mut world = floor();
        // A lectern (solid, not pathfindable) at (3, 201, 0), sealed by stone on all six sides.
        world.set(3, 201, 0, "minecraft:lectern");
        for (x, y, z) in [(2, 201, 0), (4, 201, 0), (3, 201, -1), (3, 201, 1), (3, 200, 0), (3, 202, 0)] {
            world.set(x, y, z, "minecraft:stone");
        }
        let mob = zombie_at(-3.5, 0.5);
        let mut nav = PathNavigation::new(NavKind::Ground, 16.0);
        let lectern = BlockPos::new(3, 201, 0);
        // The single-target overload moves the target off the sealed cell, onto the column's top.
        let surf = nav.create_path(&world, &mob, lectern, 1).expect("surface path");
        assert_eq!(
            surf.target,
            BlockPos::new(3, 203, 0),
            "`findSurfacePosition` retargets the sealed block to the first non-solid cell above it"
        );
        // The exact-block target keeps the lectern, and nothing within `validRange` 1 of it is
        // walkable (all six neighbours are stone), so the search never gets in range.
        let exact = nav.create_path_no_surface(&world, &mob, lectern, 1);
        assert!(
            exact.map(|p| p.target == lectern && !p.can_reach()).unwrap_or(true),
            "a lectern sealed on all six sides is not reached"
        );
    }

    /// The open lectern: the exact-block target is reached through the walkable cell beside it
    /// (`distanceManhattan(target) <= reachRange`, `PathFinder`), so the POI probe claims it.
    #[test]
    fn the_multi_target_overload_reaches_an_open_job_site() {
        let mut world = floor();
        world.set(3, 201, 0, "minecraft:lectern");
        let mob = zombie_at(-3.5, 0.5);
        let mut nav = PathNavigation::new(NavKind::Ground, 16.0);
        let lectern = BlockPos::new(3, 201, 0);
        let exact = nav
            .create_path_no_surface(&world, &mob, lectern, 1)
            .expect("path");
        assert_eq!(exact.target, lectern, "the target stays the POI block");
        assert!(exact.can_reach(), "the cell beside the open lectern is within reach 1");
    }

    /// The zombie's path to a bottom slab's cell ends on the slab top: `createPath(Entity)` goes through
    /// `GroundPathNavigation.createPath(BlockPos)`, whose surface search moves the target to (3, 202, 0) (the
    /// oracle's chase targets that cell, lockstep zombie_to_slab).
    #[test]
    fn a_zombie_paths_onto_a_bottom_slab_top() {
        let mut world = floor();
        world.set_props(3, 201, 0, "minecraft:oak_slab", &[("type", "bottom")]);
        let (reached, end) = path_to(&world, BlockPos::new(3, 201, 0));
        assert!(reached && end == Some((3, 202, 0)), "the path ends on the slab top, end {end:?}");
    }
}
