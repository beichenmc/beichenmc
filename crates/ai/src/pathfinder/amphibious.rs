//! `AmphibiousNodeEvaluator` — `AmphibiousNodeEvaluator`.
//!
//! A `WalkNodeEvaluator` in amphibious mode (`WalkNodeEvaluator::amphibious`): water is entered vertically, the
//! water/walkable/border maluses are raised for the search (`prepare`), and water beside a blocked cell is
//! `WATER_BORDER` (`getPathType`, applied by the walk evaluator's path-type reads).

use mc_data::math::BlockPos;

use super::{Node, NodeEval, Path, PathType, Target, WalkNodeEvaluator};
use crate::mth;
use crate::world::{MobWorld, PathMob};

pub struct AmphibiousNodeEvaluator {
    pub walk: WalkNodeEvaluator,
    prefers_shallow_swimming: bool,
}

impl AmphibiousNodeEvaluator {
    pub fn new(prefers_shallow_swimming: bool) -> Self {
        let mut walk = WalkNodeEvaluator::new();
        walk.amphibious = true;
        Self { walk, prefers_shallow_swimming }
    }

    pub fn set_prefers_shallow_swimming(&mut self, prefers_shallow_swimming: bool) {
        self.prefers_shallow_swimming = prefers_shallow_swimming;
    }

    /// The malus overrides `AmphibiousNodeEvaluator.prepare` sets on the mob (`AmphibiousNodeEvaluator`):
    /// water costs nothing, walkable costs 6 and water border 4. The search reads them off the mob it is given, so
    /// the caller passes a copy (vanilla restores the old values in `done`, `AmphibiousNodeEvaluator`).
    pub fn prepare_malus(mob: &mut PathMob) {
        mob.set_pathfinding_malus(PathType::Water, 0.0);
        mob.set_pathfinding_malus(PathType::Walkable, 6.0);
        mob.set_pathfinding_malus(PathType::WaterBorder, 4.0);
    }

    /// `AmphibiousNodeEvaluator.getNeighbors` — `AmphibiousNodeEvaluator`.
    pub fn get_neighbors(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        neighbors: &mut [usize; 32],
        pos: usize,
    ) -> usize {
        let mut n = self.walk.get_neighbors(world, mob, neighbors, pos);
        let px = self.walk.base.arena[pos].x;
        let py = self.walk.base.arena[pos].y;
        let pz = self.walk.base.arena[pos].z;
        let above = self.walk.get_cached_path_type(world, mob, px, py + 1, pz);
        let current = self.walk.get_cached_path_type(world, mob, px, py, pz);
        let jump_size = if mob.pathfinding_malus(above) >= 0.0 && current != PathType::StickyHoney {
            mth::floor_f64(1.0f64.max(mob.max_up_step as f64))
        } else {
            0
        };
        let pos_height = self.walk.floor_level(world, BlockPos::new(px, py, pz));
        let up = self.walk.find_accepted_node(
            world,
            mob,
            px,
            py + 1,
            pz,
            (jump_size - 1).max(0),
            pos_height,
            (0, 0),
            current,
        );
        let down = self.walk.find_accepted_node(
            world,
            mob,
            px,
            py - 1,
            pz,
            jump_size,
            pos_height,
            (0, 0),
            current,
        );
        if self.vertical_ok(up, pos) {
            neighbors[n] = up.unwrap();
            n += 1;
        }
        if self.vertical_ok(down, pos) && current != PathType::Trapdoor {
            neighbors[n] = down.unwrap();
            n += 1;
        }
        if self.prefers_shallow_swimming {
            for i in 0..n {
                let ni = neighbors[i];
                if self.walk.base.arena[ni].path_type == PathType::Water
                    && self.walk.base.arena[ni].y < world.sea_level() - 10
                {
                    self.walk.base.arena[ni].cost_malus += 1.0;
                }
            }
        }
        n
    }

    fn vertical_ok(&self, node: Option<usize>, pos: usize) -> bool {
        let Some(idx) = node else {
            return false;
        };
        let current_cost = self.walk.base.arena[pos].cost_malus;
        let n = &self.walk.base.arena[idx];
        !n.closed && (n.cost_malus >= 0.0 || current_cost < 0.0) && n.path_type == PathType::Water
    }
}

impl NodeEval for AmphibiousNodeEvaluator {
    fn arena_mut(&mut self) -> &mut Vec<Node> {
        &mut self.walk.base.arena
    }
    fn arena(&self) -> &[Node] {
        &self.walk.base.arena
    }
    fn prepare(&mut self, mob: &PathMob) {
        self.walk.prepare(mob);
    }
    fn done(&mut self) {
        self.walk.done();
    }
    /// `AmphibiousNodeEvaluator.getStart` — `AmphibiousNodeEvaluator`: in water, the start is the box's minimum
    /// corner; otherwise the walk evaluator's start.
    fn get_start(&mut self, world: &dyn MobWorld, mob: &PathMob) -> usize {
        if mob.in_water {
            let bb = mob.bounding_box();
            self.walk.get_start_node(
                world,
                mob,
                BlockPos::new(
                    mth::floor_f64(bb.min_x),
                    mth::floor_f64(bb.min_y + 0.5),
                    mth::floor_f64(bb.min_z),
                ),
            )
        } else {
            self.walk.get_start(world, mob)
        }
    }
    /// `AmphibiousNodeEvaluator.getTarget` — `AmphibiousNodeEvaluator`.
    fn get_target(&mut self, x: f64, y: f64, z: f64) -> Target {
        self.walk.base.get_target_node_at(x, y + 0.5, z)
    }
    fn get_neighbors(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        neighbors: &mut [usize; 32],
        pos: usize,
    ) -> usize {
        AmphibiousNodeEvaluator::get_neighbors(self, world, mob, neighbors, pos)
    }
}

/// The `AmphibiousPathNavigation` search: `PathFinder.findPath` over an [`AmphibiousNodeEvaluator`]
/// reused from thread-local `PATH_SCRATCH` (eliminating per-call 52 KiB `PathTypeCache` zeroing).
pub fn find_amphibious_path(
    world: &dyn MobWorld,
    mob: &PathMob,
    targets: &[BlockPos],
    max_path_length: f32,
    reach_range: i32,
    max_visited_nodes: i32,
    multiplier: f32,
) -> Option<Path> {
    let mut body = mob.clone();
    AmphibiousNodeEvaluator::prepare_malus(&mut body);
    crate::navigation::run_amphibious_path(
        false,
        max_visited_nodes,
        world,
        &body,
        targets,
        max_path_length,
        reach_range,
        multiplier,
    )
}
