//! `SwimNodeEvaluator` — `SwimNodeEvaluator`.

use mc_data::math::BlockPos;
use rustc_hash::FxHashMap;

use super::{Node, NodeEval, NodeEvaluator, PathComputationType, PathType, Target};
use crate::mth;
use crate::world::{self, MobWorld, PathMob};

const DIRS: [(i32, i32, i32); 6] = [
    (0, -1, 0),
    (0, 1, 0),
    (0, 0, -1),
    (0, 0, 1),
    (-1, 0, 0),
    (1, 0, 0),
];
const HORIZONTAL: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];

pub struct SwimNodeEvaluator {
    pub base: NodeEvaluator,
    allow_breaching: bool,
    path_types: FxHashMap<i64, PathType>,
}

impl SwimNodeEvaluator {
    pub fn new(allow_breaching: bool) -> Self {
        Self {
            base: NodeEvaluator::new(),
            allow_breaching,
            path_types: FxHashMap::default(),
        }
    }

    pub fn set_allow_breaching(&mut self, allow_breaching: bool) {
        self.allow_breaching = allow_breaching;
    }

    pub fn prepare(&mut self, mob: &PathMob) {
        self.base.prepare(mob);
        self.path_types.clear();
    }

    pub fn done(&mut self) {
        self.path_types.clear();
        self.base.done();
    }

    /// `SwimNodeEvaluator.getStart` — `SwimNodeEvaluator`.
    pub fn get_start(&mut self, mob: &PathMob) -> usize {
        let bb = mob.bounding_box();
        self.base.get_node(
            mth::floor_f64(bb.min_x),
            mth::floor_f64(bb.min_y + 0.5),
            mth::floor_f64(bb.min_z),
        )
    }

    pub fn get_target(&mut self, x: f64, y: f64, z: f64) -> Target {
        self.base.get_target_node_at(x, y, z)
    }

    /// `SwimNodeEvaluator.getNeighbors` — `SwimNodeEvaluator`.
    pub fn get_neighbors(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        neighbors: &mut [usize; 32],
        pos: usize,
    ) -> usize {
        let px = self.base.arena[pos].x;
        let py = self.base.arena[pos].y;
        let pz = self.base.arena[pos].z;
        let mut count = 0;
        let mut nodes: [Option<usize>; 6] = [None; 6];
        for (i, &(dx, dy, dz)) in DIRS.iter().enumerate() {
            let node = self.find_accepted_node(world, mob, px + dx, py + dy, pz + dz);
            nodes[i] = node;
            if self.is_node_valid(node) {
                neighbors[count] = node.unwrap();
                count += 1;
            }
        }
        // Diagonals: HORIZONTAL + clockWise, y unchanged.
        // NORTH=2 in DIRS (0,0,-1) index 2, EAST index 5, SOUTH 3, WEST 4.
        let horiz_idx = [2, 5, 3, 4]; // N E S W
        for i in 0..4 {
            let a = horiz_idx[i];
            let b = horiz_idx[(i + 1) % 4]; // clockWise
            if has_malus(&self.base.arena, nodes[a]) && has_malus(&self.base.arena, nodes[b]) {
                let (dx, dz) = HORIZONTAL[i];
                let (dx2, dz2) = HORIZONTAL[(i + 1) % 4];
                let diag = self.find_accepted_node(world, mob, px + dx + dx2, py, pz + dz + dz2);
                if self.is_node_valid(diag) {
                    neighbors[count] = diag.unwrap();
                    count += 1;
                }
            }
        }
        count
    }

    fn is_node_valid(&self, node: Option<usize>) -> bool {
        node.map(|i| !self.base.arena[i].closed).unwrap_or(false)
    }

    fn find_accepted_node(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        x: i32,
        y: i32,
        z: i32,
    ) -> Option<usize> {
        let path_type = self.cached_block_type(world, mob, x, y, z);
        if (self.allow_breaching && path_type == PathType::Breach) || path_type == PathType::Water {
            let path_cost = mob.pathfinding_malus(path_type);
            if path_cost >= 0.0 {
                let idx = self.base.get_node(x, y, z);
                self.base.arena[idx].path_type = path_type;
                self.base.arena[idx].cost_malus = self.base.arena[idx].cost_malus.max(path_cost);
                let st = world.block_state(BlockPos::new(x, y, z));
                if st.physics().fluid_type == 0 && !st.physics().waterlogged {
                    self.base.arena[idx].cost_malus += 8.0;
                }
                return Some(idx);
            }
        }
        None
    }

    fn cached_block_type(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        x: i32,
        y: i32,
        z: i32,
    ) -> PathType {
        let key = mth::block_pos_as_long(x, y, z);
        if let Some(&ty) = self.path_types.get(&key) {
            return ty;
        }
        let ty = self.path_type_of_mob(world, mob, x, y, z);
        self.path_types.insert(key, ty);
        ty
    }

    /// `SwimNodeEvaluator.getPathTypeOfMob` — `SwimNodeEvaluator`.
    pub fn path_type_of_mob(
        &mut self,
        world: &dyn MobWorld,
        _mob: &PathMob,
        x: i32,
        y: i32,
        z: i32,
    ) -> PathType {
        for xx in x..x + self.base.entity_width {
            for yy in y..y + self.base.entity_height {
                for zz in z..z + self.base.entity_depth {
                    let st = world.block_state(BlockPos::new(xx, yy, zz));
                    let below = world.block_state(BlockPos::new(xx, yy - 1, zz));
                    let fluid_empty = st.physics().fluid_type == 0 && !st.physics().waterlogged;
                    if fluid_empty
                        && world::is_pathfindable(below, PathComputationType::Water)
                        && st.is_air()
                    {
                        return PathType::Breach;
                    }
                    if !world::is_water_fluid(st.physics().fluid_type) && !st.physics().waterlogged {
                        return PathType::Blocked;
                    }
                }
            }
        }
        let st = world.block_state(BlockPos::new(x, y, z));
        if world::is_pathfindable(st, PathComputationType::Water) {
            PathType::Water
        } else {
            PathType::Blocked
        }
    }
}

fn has_malus(arena: &[super::Node], node: Option<usize>) -> bool {
    node.map(|i| arena[i].cost_malus >= 0.0).unwrap_or(false)
}

impl NodeEval for SwimNodeEvaluator {
    fn arena_mut(&mut self) -> &mut Vec<Node> {
        &mut self.base.arena
    }
    fn arena(&self) -> &[Node] {
        &self.base.arena
    }
    fn prepare(&mut self, mob: &PathMob) {
        SwimNodeEvaluator::prepare(self, mob);
    }
    fn done(&mut self) {
        SwimNodeEvaluator::done(self);
    }
    fn get_start(&mut self, _world: &dyn MobWorld, mob: &PathMob) -> usize {
        SwimNodeEvaluator::get_start(self, mob)
    }
    fn get_target(&mut self, x: f64, y: f64, z: f64) -> Target {
        SwimNodeEvaluator::get_target(self, x, y, z)
    }
    fn get_neighbors(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        neighbors: &mut [usize; 32],
        pos: usize,
    ) -> usize {
        SwimNodeEvaluator::get_neighbors(self, world, mob, neighbors, pos)
    }
}

/// Swim path helper backed by the thread-local pathfinder scratch.
pub fn find_swim_path(
    world: &dyn MobWorld,
    mob: &PathMob,
    dest: BlockPos,
    max_visited: i32,
    max_len: f32,
    reach: i32,
    multiplier: f32,
    allow_breaching: bool,
) -> Option<super::Path> {
    crate::navigation::run_swim_path(
        allow_breaching,
        max_visited.max(1),
        world,
        mob,
        dest,
        max_len,
        reach,
        multiplier,
    )
}
