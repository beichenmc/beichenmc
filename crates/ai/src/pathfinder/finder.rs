//! `PathFinder` — `PathFinder`.

use mc_data::math::BlockPos;

use super::{BinaryHeap, FlyNodeEvaluator, Node, Path, PathType, Target, WalkNodeEvaluator};
use crate::world::{MobWorld, PathMob};

const FUDGING: f32 = 1.5;

/// The subset of a vanilla `NodeEvaluator` subclass that `PathFinder` drives.
/// Vanilla's `PathFinder` is generic over `NodeEvaluator`
/// (`PathFinder`), so `WalkNodeEvaluator` (ground),
/// `FlyNodeEvaluator` (flying) and `AmphibiousNodeEvaluator` all plug into
/// the same search.
pub trait NodeEval {
    /// The shared node cache/arena the search indexes.
    fn arena_mut(&mut self) -> &mut Vec<Node>;
    fn arena(&self) -> &[Node];
    fn prepare(&mut self, mob: &PathMob);
    fn done(&mut self);
    fn get_start(&mut self, world: &dyn MobWorld, mob: &PathMob) -> usize;
    fn get_target(&mut self, x: f64, y: f64, z: f64) -> Target;
    fn get_neighbors(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        neighbors: &mut [usize; 32],
        pos: usize,
    ) -> usize;
}

impl NodeEval for WalkNodeEvaluator {
    fn arena_mut(&mut self) -> &mut Vec<Node> {
        &mut self.base.arena
    }
    fn arena(&self) -> &[Node] {
        &self.base.arena
    }
    fn prepare(&mut self, mob: &PathMob) {
        WalkNodeEvaluator::prepare(self, mob);
    }
    fn done(&mut self) {
        WalkNodeEvaluator::done(self);
    }
    fn get_start(&mut self, world: &dyn MobWorld, mob: &PathMob) -> usize {
        WalkNodeEvaluator::get_start(self, world, mob)
    }
    fn get_target(&mut self, x: f64, y: f64, z: f64) -> Target {
        WalkNodeEvaluator::get_target(self, x, y, z)
    }
    fn get_neighbors(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        neighbors: &mut [usize; 32],
        pos: usize,
    ) -> usize {
        WalkNodeEvaluator::get_neighbors(self, world, mob, neighbors, pos)
    }
}

impl NodeEval for FlyNodeEvaluator {
    fn arena_mut(&mut self) -> &mut Vec<Node> {
        &mut self.walk.base.arena
    }
    fn arena(&self) -> &[Node] {
        &self.walk.base.arena
    }
    fn prepare(&mut self, mob: &PathMob) {
        FlyNodeEvaluator::prepare(self, mob);
    }
    fn done(&mut self) {
        FlyNodeEvaluator::done(self);
    }
    fn get_start(&mut self, world: &dyn MobWorld, mob: &PathMob) -> usize {
        FlyNodeEvaluator::get_start(self, world, mob)
    }
    fn get_target(&mut self, x: f64, y: f64, z: f64) -> Target {
        FlyNodeEvaluator::get_target(self, x, y, z)
    }
    fn get_neighbors(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        neighbors: &mut [usize; 32],
        pos: usize,
    ) -> usize {
        FlyNodeEvaluator::get_neighbors(self, world, mob, neighbors, pos)
    }
}

pub struct PathFinder {
    max_visited_nodes: i32,
    open_set: BinaryHeap,
}

impl PathFinder {
    pub fn new(max_visited_nodes: i32) -> Self {
        Self {
            max_visited_nodes,
            open_set: BinaryHeap::new(),
        }
    }

    pub fn set_max_visited_nodes(&mut self, n: i32) {
        self.max_visited_nodes = n;
    }

    /// `PathFinder.findPath` — `PathFinder`.
    pub fn find_path<E: NodeEval>(
        &mut self,
        eval: &mut E,
        world: &dyn MobWorld,
        mob: &PathMob,
        targets: &[BlockPos],
        max_path_length: f32,
        reach_range: i32,
        max_visited_nodes_multiplier: f32,
    ) -> Option<Path> {
        // `PathFinder.findPath` clears the open set before the evaluator prepares (`PathFinder`).
        self.open_set.clear();
        eval.prepare(mob);
        let from = eval.get_start(world, mob);
        if targets.is_empty() {
            eval.done();
            return None;
        }
        let path = if targets.len() == 1 {
            let pos = targets[0];
            let mut t = eval.get_target(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5);
            t.origin = pos;
            let mut single = [t];
            self.find_path_inner(
                eval,
                world,
                mob,
                from,
                &mut single,
                max_path_length,
                reach_range,
                max_visited_nodes_multiplier,
            )
        } else {
            let mut target_map: Vec<Target> = targets
                .iter()
                .map(|pos| {
                    let mut t = eval.get_target(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5);
                    t.origin = *pos;
                    t
                })
                .collect();
            self.find_path_inner(
                eval,
                world,
                mob,
                from,
                &mut target_map,
                max_path_length,
                reach_range,
                max_visited_nodes_multiplier,
            )
        };
        eval.done();
        path
    }

    fn find_path_inner<E: NodeEval>(
        &mut self,
        eval: &mut E,
        world: &dyn MobWorld,
        mob: &PathMob,
        from: usize,
        targets: &mut [Target],
        max_path_length: f32,
        reach_range: i32,
        max_visited_nodes_multiplier: f32,
    ) -> Option<Path> {
        let h = self.best_h(eval, from, targets);
        {
            let arena = eval.arena_mut();
            arena[from].g = 0.0;
            arena[from].h = h;
            arena[from].f = arena[from].h;
            // Heap indices stale after prepare(); reset every arena node.
            for n in arena.iter_mut() {
                n.heap_idx = -1;
                n.closed = false;
            }
            self.open_set.insert(arena, from);
        }
        let mut count = 0;
        let mut reached: Vec<usize> = Vec::new();
        let max_visited = (self.max_visited_nodes as f32 * max_visited_nodes_multiplier) as i32;
        let mut neighbors = [0usize; 32];

        while !self.open_set.is_empty() {
            count += 1;
            if count >= max_visited {
                break;
            }
            let current = { let arena = eval.arena_mut(); self.open_set.pop(arena) };
            reached.clear();
            {
                let arena = eval.arena_mut();
                arena[current].closed = true;
                for (ti, t) in targets.iter_mut().enumerate() {
                    if arena[current].distance_manhattan(&t.node) <= reach_range as f32 {
                        t.reached = true;
                        reached.push(ti);
                    }
                }
            }
            if !reached.is_empty() {
                break;
            }

            if {
                let arena = eval.arena_mut();
                arena[current].distance_to(&arena[from])
            } >= max_path_length
            {
                continue;
            }
            let ncount = eval.get_neighbors(world, mob, &mut neighbors, current);
            for i in 0..ncount {
                let neighbor = neighbors[i];
                let distance = {
                    let arena = eval.arena_mut();
                    arena[current].distance_to(&arena[neighbor])
                };
                let (walked_distance, tentative, in_open, g_now) = {
                    let arena = eval.arena_mut();
                    let walked = arena[current].walked_distance + distance;
                    arena[neighbor].walked_distance = walked;
                    let tentative = arena[current].g + distance + arena[neighbor].cost_malus;
                    (walked, tentative, arena[neighbor].in_open_set(), arena[neighbor].g)
                };
                if walked_distance < max_path_length && (!in_open || tentative < g_now) {
                    let h = self.best_h(eval, neighbor, targets) * FUDGING;
                    let arena = eval.arena_mut();
                    arena[neighbor].set_came_from(Some(current));
                    arena[neighbor].g = tentative;
                    arena[neighbor].h = h;
                    if in_open {
                        let f = tentative + h;
                        self.open_set.change_cost(arena, neighbor, f);
                    } else {
                        arena[neighbor].f = tentative + h;
                        self.open_set.insert(arena, neighbor);
                    }
                }
            }
        }

        if !reached.is_empty() {
            let mut best: Option<Path> = None;
            for ti in reached {
                let t = &targets[ti];
                if let Some(bn) = t.best_node {
                    let p = reconstruct(eval.arena(), bn, t.origin, true);
                    if best.as_ref().map(|b| p.node_count() < b.node_count()).unwrap_or(true) {
                        best = Some(p);
                    }
                } else {
                    // Target was reached at `current` but updateBest may have a closer node.
                    // Reconstruct from the last closed node that hit the target: use came_from chain of any reached node matching the target.
                    // Vanilla uses target.getBestNode() which is updated every getBestH call.
                }
            }
            // If best_node is still None, reconstruct from `from` only — shouldn't happen after getBestH.
            if best.is_none() {
                for t in targets.iter() {
                    if t.reached {
                        if let Some(bn) = t.best_node {
                            return Some(reconstruct(eval.arena(), bn, t.origin, true));
                        }
                    }
                }
            }
            return best;
        }

        let mut best: Option<Path> = None;
        for t in targets.iter() {
            let Some(bn) = t.best_node else {
                continue;
            };
            let p = reconstruct(eval.arena(), bn, t.origin, false);
            let take = match &best {
                None => true,
                Some(b) => {
                    p.dist_to_target < b.dist_to_target
                        || (p.dist_to_target == b.dist_to_target && p.node_count() < b.node_count())
                }
            };
            if take {
                best = Some(p);
            }
        }
        best
    }

    fn best_h<E: NodeEval>(&self, eval: &mut E, from: usize, targets: &mut [Target]) -> f32 {
        let mut best = f32::MAX;
        for t in targets.iter_mut() {
            let h = {
                let arena = eval.arena_mut();
                arena[from].distance_to(&t.node)
            };
            t.update_best(h, from);
            if h < best {
                best = h;
            }
        }
        best
    }
}

/// `PathFinder.reconstructPath` — `PathFinder`.
fn reconstruct(arena: &[Node], closest: usize, target: BlockPos, reached: bool) -> Path {
    let mut nodes = Vec::new();
    let mut node = closest;
    nodes.push(arena[node].clone());
    while let Some(prev) = arena[node].came_from() {
        node = prev;
        nodes.push(arena[node].clone());
    }
    nodes.reverse();
    Path::new(nodes, target, reached)
}

/// Convenience: ground walk path on a synthetic world.
pub fn find_walk_path(
    world: &dyn MobWorld,
    mob: &PathMob,
    dest: BlockPos,
    max_visited_nodes: i32,
    max_path_length: f32,
    reach_range: i32,
    multiplier: f32,
) -> Option<Path> {
    let mut eval = WalkNodeEvaluator::new();
    let mut finder = PathFinder::new(max_visited_nodes);
    finder.find_path(
        &mut eval,
        world,
        mob,
        &[dest],
        max_path_length,
        reach_range,
        multiplier,
    )
}

/// Like `find_walk_path` but lets the caller configure the evaluator (doors, float, …).
pub fn find_walk_path_with(
    eval: &mut WalkNodeEvaluator,
    world: &dyn MobWorld,
    mob: &PathMob,
    dest: BlockPos,
    max_visited_nodes: i32,
    max_path_length: f32,
    reach_range: i32,
    multiplier: f32,
) -> Option<Path> {
    let mut finder = PathFinder::new(max_visited_nodes);
    finder.find_path(
        eval,
        world,
        mob,
        &[dest],
        max_path_length,
        reach_range,
        multiplier,
    )
}

// Silence unused PathType import if only used in comments.
#[allow(dead_code)]
fn _ty(_: PathType) {}
