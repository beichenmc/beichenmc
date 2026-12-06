//! `FlyNodeEvaluator` — `FlyNodeEvaluator`.

use mc_data::math::BlockPos;
use rustc_hash::FxHashMap;

use super::{PathType, PathfindingContext, Target, WalkNodeEvaluator, check_neighbour_blocks};
use crate::random::{LegacyRandom, RandomSource};
use crate::mth;
use crate::world::{MobWorld, PathMob};

pub struct FlyNodeEvaluator {
    pub walk: WalkNodeEvaluator,
    path_type_cache: FxHashMap<i64, PathType>,
}

impl FlyNodeEvaluator {
    pub fn new() -> Self {
        let mut walk = WalkNodeEvaluator::new();
        walk.flying = true;
        Self {
            walk,
            path_type_cache: FxHashMap::default(),
        }
    }

    pub fn prepare(&mut self, mob: &PathMob) {
        self.walk.prepare(mob);
        self.path_type_cache.clear();
    }

    pub fn done(&mut self) {
        self.path_type_cache.clear();
        self.walk.done();
    }

    pub fn get_target(&mut self, x: f64, y: f64, z: f64) -> Target {
        self.walk.get_target(x, y, z)
    }

    /// `FlyNodeEvaluator.getStart` — `FlyNodeEvaluator`.
    pub fn get_start(&mut self, world: &dyn MobWorld, mob: &PathMob) -> usize {
        let start_y = if self.walk.base.can_float && mob.in_water {
            let mut y = mob.block_y();
            loop {
                let st = world.block_state(mc_data::math::BlockPos::new(
                    mth::floor_f64(mob.pos.x),
                    y,
                    mth::floor_f64(mob.pos.z),
                ));
                if st.block().name() != "minecraft:water" {
                    break;
                }
                y += 1;
            }
            y
        } else {
            mth::floor_f64(mob.pos.y + 0.5)
        };
        let start = mc_data::math::BlockPos::new(
            mth::floor_f64(mob.pos.x),
            start_y,
            mth::floor_f64(mob.pos.z),
        );
        if !self.can_start_at(world, mob, start.x, start.y, start.z) {
            let mut rng = mob.path_random.get();
            let candidate = self.find_start_candidate(world, mob, &mut rng);
            mob.path_random.set(rng);
            if let Some(pos) = candidate {
                return self.start_node(world, mob, pos.x, pos.y, pos.z);
            }
        }
        self.start_node(world, mob, start.x, start.y, start.z)
    }

    /// `FlyNodeEvaluator.canStartAt`: the cell's path type has no negative malus for this mob.
    fn can_start_at(&mut self, world: &dyn MobWorld, mob: &PathMob, x: i32, y: i32, z: i32) -> bool {
        let ty = self.cached_path_type(world, mob, x, y, z);
        mob.pathfinding_malus(ty) >= 0.0
    }

    /// `NodeEvaluator.getStartNode`: the node takes the cached path type and its malus.
    fn start_node(&mut self, world: &dyn MobWorld, mob: &PathMob, x: i32, y: i32, z: i32) -> usize {
        let idx = self.walk.base.get_node(x, y, z);
        let ty = self.cached_path_type(world, mob, x, y, z);
        self.walk.base.arena[idx].path_type = ty;
        self.walk.base.arena[idx].cost_malus = mob.pathfinding_malus(ty);
        idx
    }

    /// `FlyNodeEvaluator.iteratePathfindingStartNodeCandidatePositions` (`FlyNodeEvaluator`), taken lazily:
    /// `BlockPos.randomBetweenClosed` draws from the mob's random as the loop advances, so the draws stop at the first
    /// candidate that can start.
    fn find_start_candidate(&mut self, world: &dyn MobWorld, mob: &PathMob, rng: &mut LegacyRandom) -> Option<BlockPos> {
        let bb = mob.bounding_box();
        let (xs, ys, zs) = (bb.max_x - bb.min_x, bb.max_y - bb.min_y, bb.max_z - bb.min_z);
        if (xs + ys + zs) / 3.0 >= 1.0 {
            let y = mob.block_y();
            let corners = [(bb.min_x, bb.min_z), (bb.min_x, bb.max_z), (bb.max_x, bb.min_z), (bb.max_x, bb.max_z)];
            for (x, z) in corners {
                let (x, z) = (mth::floor_f64(x), mth::floor_f64(z));
                if self.can_start_at(world, mob, x, y, z) {
                    return Some(BlockPos::new(x, y, z));
                }
            }
            return None;
        }
        // `SMALL_MOB_INFLATED_START_NODE_BOUNDING_BOX` (1.1F) widens the box to at least 1.1 blocks per axis.
        let pad = |size: f64| (1.100000023841858 - size).max(0.0);
        let (xp, yp, zp) = (pad(xs), pad(ys), pad(zs));
        let min_x = mth::floor_f64(bb.min_x - xp);
        let min_y = mth::floor_f64(bb.min_y - yp);
        let min_z = mth::floor_f64(bb.min_z - zp);
        let width = mth::floor_f64(bb.max_x + xp) - min_x + 1;
        let height = mth::floor_f64(bb.max_y + yp) - min_y + 1;
        let depth = mth::floor_f64(bb.max_z + zp) - min_z + 1;
        for _ in 0..10 {
            let x = min_x + rng.next_int(width);
            let y = min_y + rng.next_int(height);
            let z = min_z + rng.next_int(depth);
            if self.can_start_at(world, mob, x, y, z) {
                return Some(BlockPos::new(x, y, z));
            }
        }
        None
    }

    /// `FlyNodeEvaluator.getNeighbors` — `FlyNodeEvaluator`: the six faces, the twelve edge diagonals and the eight
    /// corner diagonals, each checked with vanilla's dependencies. Nodes are found in vanilla's order.
    pub fn get_neighbors(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        neighbors: &mut [usize; 32],
        pos: usize,
    ) -> usize {
        let x = self.walk.base.arena[pos].x;
        let y = self.walk.base.arena[pos].y;
        let z = self.walk.base.arena[pos].z;
        let mut count = 0;
        let south = self.find_accepted(world, mob, x, y, z + 1);
        let west = self.find_accepted(world, mob, x - 1, y, z);
        let east = self.find_accepted(world, mob, x + 1, y, z);
        let north = self.find_accepted(world, mob, x, y, z - 1);
        let up = self.find_accepted(world, mob, x, y + 1, z);
        let down = self.find_accepted(world, mob, x, y - 1, z);
        for n in [south, west, east, north, up, down] {
            if self.is_open(n) {
                neighbors[count] = n.unwrap();
                count += 1;
            }
        }
        let south_up = self.find_accepted(world, mob, x, y + 1, z + 1);
        let west_up = self.find_accepted(world, mob, x - 1, y + 1, z);
        let east_up = self.find_accepted(world, mob, x + 1, y + 1, z);
        let north_up = self.find_accepted(world, mob, x, y + 1, z - 1);
        let south_down = self.find_accepted(world, mob, x, y - 1, z + 1);
        let west_down = self.find_accepted(world, mob, x - 1, y - 1, z);
        let east_down = self.find_accepted(world, mob, x + 1, y - 1, z);
        let north_down = self.find_accepted(world, mob, x, y - 1, z - 1);
        let north_east = self.find_accepted(world, mob, x + 1, y, z - 1);
        let south_east = self.find_accepted(world, mob, x + 1, y, z + 1);
        let north_west = self.find_accepted(world, mob, x - 1, y, z - 1);
        let south_west = self.find_accepted(world, mob, x - 1, y, z + 1);
        let edges = [
            (south_up, [south, up]),
            (west_up, [west, up]),
            (east_up, [east, up]),
            (north_up, [north, up]),
            (south_down, [south, down]),
            (west_down, [west, down]),
            (east_down, [east, down]),
            (north_down, [north, down]),
            (north_east, [north, east]),
            (south_east, [south, east]),
            (north_west, [north, west]),
            (south_west, [south, west]),
        ];
        for (node, deps) in edges {
            if self.is_open(node) && deps.iter().all(|&d| self.has_malus(d)) {
                neighbors[count] = node.unwrap();
                count += 1;
            }
        }
        let north_east_up = self.find_accepted(world, mob, x + 1, y + 1, z - 1);
        let south_east_up = self.find_accepted(world, mob, x + 1, y + 1, z + 1);
        let north_west_up = self.find_accepted(world, mob, x - 1, y + 1, z - 1);
        let south_west_up = self.find_accepted(world, mob, x - 1, y + 1, z + 1);
        let north_east_down = self.find_accepted(world, mob, x + 1, y - 1, z - 1);
        let south_east_down = self.find_accepted(world, mob, x + 1, y - 1, z + 1);
        let north_west_down = self.find_accepted(world, mob, x - 1, y - 1, z - 1);
        let south_west_down = self.find_accepted(world, mob, x - 1, y - 1, z + 1);
        let corners = [
            (north_east_up, [north_east, north, east, up, north_up, east_up]),
            (south_east_up, [south_east, south, east, up, south_up, east_up]),
            (north_west_up, [north_west, north, west, up, north_up, west_up]),
            (south_west_up, [south_west, south, west, up, south_up, west_up]),
            (north_east_down, [north_east, north, east, down, north_down, east_down]),
            (south_east_down, [south_east, south, east, down, south_down, east_down]),
            (north_west_down, [north_west, north, west, down, north_down, west_down]),
            (south_west_down, [south_west, south, west, down, south_down, west_down]),
        ];
        for (node, deps) in corners {
            if self.is_open(node) && deps.iter().all(|&d| self.has_malus(d)) {
                neighbors[count] = node.unwrap();
                count += 1;
            }
        }
        count
    }

    fn has_malus(&self, n: Option<usize>) -> bool {
        n.map(|i| self.walk.base.arena[i].cost_malus >= 0.0).unwrap_or(false)
    }
    fn is_open(&self, n: Option<usize>) -> bool {
        n.map(|i| !self.walk.base.arena[i].closed).unwrap_or(false)
    }

    fn find_accepted(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        x: i32,
        y: i32,
        z: i32,
    ) -> Option<usize> {
        let path_type = self.cached_path_type(world, mob, x, y, z);
        let path_cost = mob.pathfinding_malus(path_type);
        if path_cost >= 0.0 {
            let idx = self.walk.base.get_node(x, y, z);
            self.walk.base.arena[idx].path_type = path_type;
            self.walk.base.arena[idx].cost_malus = self.walk.base.arena[idx].cost_malus.max(path_cost);
            if path_type == PathType::Walkable {
                self.walk.base.arena[idx].cost_malus += 1.0;
            }
            Some(idx)
        } else {
            None
        }
    }

    fn cached_path_type(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        x: i32,
        y: i32,
        z: i32,
    ) -> PathType {
        let key = mth::block_pos_as_long(x, y, z);
        if let Some(&ty) = self.path_type_cache.get(&key) {
            return ty;
        }
        let ty = self.walk.get_path_type_of_mob(world, mob, x, y, z);
        self.path_type_cache.insert(key, ty);
        ty
    }

    /// `FlyNodeEvaluator.getPathType` — `FlyNodeEvaluator`. The walk evaluator in flying mode computes it, so the
    /// `getPathTypeOfMob` of the walk evaluator reaches it the way vanilla's virtual call does.
    pub fn get_path_type(&mut self, world: &dyn MobWorld, x: i32, y: i32, z: i32) -> PathType {
        self.walk.get_path_type(world, x, y, z)
    }
}

impl Default for FlyNodeEvaluator {
    fn default() -> Self {
        Self::new()
    }
}

/// `FlyNodeEvaluator.getPathType` body — `FlyNodeEvaluator`.
pub(super) fn fly_path_type(ctx: &mut PathfindingContext<'_>, x: i32, y: i32, z: i32) -> PathType {
    let mut block_path_type = ctx.get_path_type_from_state(x, y, z);
    if block_path_type == PathType::Open && y >= ctx.world.min_y() + 1 {
        let below_pos = BlockPos::new(x, y - 1, z);
        let below = ctx.get_path_type_from_state(x, y - 1, z);
        block_path_type = match below {
            PathType::Fire | PathType::Lava => PathType::Fire,
            PathType::Damaging => PathType::Damaging,
            PathType::Cocoa => PathType::Cocoa,
            // `FlyNodeEvaluator`: a fence under the mob's own block does not count.
            PathType::Fence if below_pos != ctx.mob_position => PathType::Fence,
            PathType::Fence => PathType::Open,
            PathType::Walkable | PathType::Open | PathType::Water => PathType::Open,
            _ => PathType::Walkable,
        };
    }
    if block_path_type == PathType::Walkable || block_path_type == PathType::Open {
        block_path_type = check_neighbour_blocks(ctx, x, y, z, block_path_type);
    }
    block_path_type
}
