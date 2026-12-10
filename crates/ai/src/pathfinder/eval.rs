//! `NodeEvaluator`, `PathfindingContext`, `PathTypeCache`.
//! Vanilla `{NodeEvaluator,PathfindingContext,PathTypeCache}`.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use rustc_hash::FxHashMap;

use super::{Node, PathType, Target};
use crate::mth;
use crate::world::{MobWorld, PathMob};

/// Shared node-cache / flags. Vanilla `NodeEvaluator`.
pub struct NodeEvaluator {
    pub nodes: FxHashMap<i32, usize>,
    pub arena: Vec<Node>,
    pub entity_width: i32,
    pub entity_height: i32,
    pub entity_depth: i32,
    pub can_pass_doors: bool,
    pub can_open_doors: bool,
    pub can_float: bool,
    pub can_walk_over_fences: bool,
    pub mob_position: BlockPos,
}

impl NodeEvaluator {
    pub fn new() -> Self {
        Self {
            nodes: FxHashMap::default(),
            arena: Vec::new(),
            entity_width: 1,
            entity_height: 2,
            entity_depth: 1,
            can_pass_doors: true,
            can_open_doors: false,
            can_float: false,
            can_walk_over_fences: false,
            mob_position: BlockPos::ZERO,
        }
    }

    /// `NodeEvaluator.prepare` — `NodeEvaluator`.
    pub fn prepare(&mut self, mob: &PathMob) {
        self.nodes.clear();
        self.arena.clear();
        self.mob_position = mob.block_position();
        self.entity_width = mth::floor_f32(mob.bb_width + 1.0);
        self.entity_height = mth::floor_f32(mob.bb_height + 1.0);
        self.entity_depth = mth::floor_f32(mob.bb_width + 1.0);
    }

    pub fn done(&mut self) {
        self.nodes.clear();
        self.arena.clear();
    }

    /// `NodeEvaluator.getNode` — `NodeEvaluator`.
    pub fn get_node(&mut self, x: i32, y: i32, z: i32) -> usize {
        let key = Node::create_hash(x, y, z);
        if let Some(&idx) = self.nodes.get(&key) {
            return idx;
        }
        let idx = self.arena.len();
        self.arena.push(Node::new(x, y, z));
        self.nodes.insert(key, idx);
        idx
    }

    pub fn get_target_node_at(&mut self, x: f64, y: f64, z: f64) -> Target {
        let nx = mth::floor_f64(x);
        let ny = mth::floor_f64(y);
        let nz = mth::floor_f64(z);
        let idx = self.get_node(nx, ny, nz);
        let node = self.arena[idx].clone();
        Target::from_node(node, BlockPos::new(nx, ny, nz))
    }
}

impl Default for NodeEvaluator {
    fn default() -> Self {
        Self::new()
    }
}

/// `PathfindingContext`.
pub struct PathfindingContext<'a> {
    pub world: &'a dyn MobWorld,
    pub cache: Option<&'a mut PathTypeCache>,
    pub mob_position: BlockPos,
}

impl<'a> PathfindingContext<'a> {
    pub fn new(world: &'a dyn MobWorld, mob_position: BlockPos) -> Self {
        Self {
            world,
            cache: None,
            mob_position,
        }
    }

    /// `PathfindingContext.getPathTypeFromState` — `PathfindingContext`.
    pub fn get_path_type_from_state(&mut self, x: i32, y: i32, z: i32) -> PathType {
        let pos = BlockPos::new(x, y, z);
        if let Some(cache) = self.cache.as_mut() {
            cache.get_or_compute(self.world, pos)
        } else {
            super::get_path_type_from_state(self.world, pos)
        }
    }

    pub fn block_state(&self, pos: BlockPos) -> BlockState {
        self.world.block_state(pos)
    }
}

/// `PathTypeCache` with O(1) generation-counter `clear()` so reusing the cache
/// across A* searches never zeroes 4,096 slots.
pub struct PathTypeCache {
    positions: [i64; 4096],
    path_types: [PathType; 4096],
    stamps: [u32; 4096],
    epoch: u32,
}

impl PathTypeCache {
    pub fn new() -> Self {
        Self {
            positions: [0; 4096],
            path_types: [PathType::Blocked; 4096],
            stamps: [0; 4096],
            epoch: 1,
        }
    }

    /// O(1) logical clear between searches (only zeroes `stamps` on u32 wraparound).
    #[inline]
    pub fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamps.fill(0);
            self.epoch = 1;
        }
    }

    /// `PathTypeCache.getOrCompute` — `PathTypeCache`.
    #[inline]
    pub fn get_or_compute(&mut self, world: &dyn MobWorld, pos: BlockPos) -> PathType {
        let key = mth::block_pos_as_long(pos.x, pos.y, pos.z);
        let index = mth::path_type_cache_index(key);
        if self.stamps[index] == self.epoch && self.positions[index] == key {
            return self.path_types[index];
        }
        let path_type = super::get_path_type_from_state(world, pos);
        self.positions[index] = key;
        self.path_types[index] = path_type;
        self.stamps[index] = self.epoch;
        path_type
    }

    /// `PathTypeCache.invalidate` — `PathTypeCache`.
    pub fn invalidate(&mut self, pos: BlockPos) {
        let key = mth::block_pos_as_long(pos.x, pos.y, pos.z);
        let index = mth::path_type_cache_index(key);
        if self.stamps[index] == self.epoch && self.positions[index] == key {
            self.stamps[index] = 0;
        }
    }
}

impl Default for PathTypeCache {
    fn default() -> Self {
        Self::new()
    }
}

/// `NodeEvaluator.isBurningBlock` — `NodeEvaluator`.
pub fn is_burning_block(state: BlockState) -> bool {
    if state.is_in_tag("minecraft:fire") {
        return true;
    }
    let name = state.block().name();
    if name == "minecraft:lava" || name == "minecraft:magma_block" || name == "minecraft:lava_cauldron"
    {
        return true;
    }
    if name.contains("campfire") {
        return state.property("lit") == Some("true");
    }
    false
}
