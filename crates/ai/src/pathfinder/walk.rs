//! `WalkNodeEvaluator` — `WalkNodeEvaluator`.

use std::sync::LazyLock;

use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos};
use rustc_hash::FxHashMap;

use super::{NodeEvaluator, PathComputationType, PathType, PathTypeCache, PathfindingContext, Target, is_burning_block};
use crate::mth;
use crate::world::{self, MobWorld, PathMob};

/// Horizontal plane: NORTH, EAST, SOUTH, WEST.
/// `Direction.Plane.HORIZONTAL` — `Direction`.
const HORIZONTAL: [(i32, i32, i32, usize); 4] = [
    (0, 0, -1, 2), // NORTH, 2D=2
    (1, 0, 0, 3),  // EAST,  2D=3
    (0, 0, 1, 0),  // SOUTH, 2D=0
    (-1, 0, 0, 1), // WEST,  2D=1
];

pub struct WalkNodeEvaluator {
    pub base: NodeEvaluator,
    path_types_by_pos: FxHashMap<i64, PathType>,
    /// Per-search 4,096-entry direct-mapped `PathTypeCache` (wired into
    /// `PathfindingContext` so `check_neighbour_blocks` reuses neighbor lookups
    /// across adjacent A* nodes with O(1) generation-counter reset).
    state_cache: PathTypeCache,
    pub amphibious: bool,
    /// `FlyNodeEvaluator` mode: `getPathType` is `FlyNodeEvaluator.getPathType` (`fly.rs`), which vanilla's
    /// `getPathTypeOfMob` reaches through the virtual `getPathType` call.
    pub flying: bool,
    /// True when the prepared mob can stand on lava (`Strider.canStandOnFluid`).
    can_stand_on_fluid: bool,
}

impl WalkNodeEvaluator {
    pub fn new() -> Self {
        Self {
            base: NodeEvaluator::new(),
            path_types_by_pos: FxHashMap::default(),
            state_cache: PathTypeCache::new(),
            amphibious: false,
            flying: false,
            can_stand_on_fluid: false,
        }
    }

    pub fn prepare(&mut self, mob: &PathMob) {
        self.base.prepare(mob);
        self.can_stand_on_fluid = mob.can_stand_on_fluid;
        self.path_types_by_pos.clear();
        self.state_cache.clear();
    }

    pub fn done(&mut self) {
        self.can_stand_on_fluid = false;
        self.path_types_by_pos.clear();
        self.base.done();
    }

    pub fn get_target(&mut self, x: f64, y: f64, z: f64) -> Target {
        self.base.get_target_node_at(x, y, z)
    }

    /// `WalkNodeEvaluator.getStart` — `WalkNodeEvaluator`.
    pub fn get_start(&mut self, world: &dyn MobWorld, mob: &PathMob) -> usize {
        let mut start_y = mob.block_y();
        let feet = BlockPos::new(
            mth::floor_f64(mob.pos.x),
            start_y,
            mth::floor_f64(mob.pos.z),
        );
        let mut block_state = world.block_state(feet);
        if !mob.can_stand_on_fluid || !world::is_lava_fluid(block_state.physics().fluid_type)
            && !world::is_water_fluid(block_state.physics().fluid_type)
        {
            if self.base.can_float && mob.in_water {
                loop {
                    let name = block_state.block().name();
                    let is_water = name == "minecraft:water"
                        || world::is_water_fluid(block_state.physics().fluid_type)
                            && block_state.physics().fluid_source;
                    if !is_water {
                        start_y -= 1;
                        break;
                    }
                    start_y += 1;
                    block_state = world.block_state(BlockPos::new(
                        mth::floor_f64(mob.pos.x),
                        start_y,
                        mth::floor_f64(mob.pos.z),
                    ));
                }
            } else if mob.on_ground {
                start_y = mth::floor_f64(mob.pos.y + 0.5);
            } else {
                let mut y = mth::floor_f64(mob.pos.y + 1.0);
                while y > world.min_y() {
                    start_y = y;
                    y -= 1;
                    let below = world.block_state(BlockPos::new(
                        mth::floor_f64(mob.pos.x),
                        y,
                        mth::floor_f64(mob.pos.z),
                    ));
                    if !below.is_air() && !world::is_pathfindable(below, PathComputationType::Land) {
                        break;
                    }
                }
            }
        } else {
            while {
                let st = world.block_state(BlockPos::new(
                    mth::floor_f64(mob.pos.x),
                    start_y,
                    mth::floor_f64(mob.pos.z),
                ));
                mob.can_stand_on_fluid
                    && (world::is_water_fluid(st.physics().fluid_type)
                        || world::is_lava_fluid(st.physics().fluid_type))
            } {
                start_y += 1;
            }
            start_y -= 1;
        }

        let start_pos = mob.block_position();
        let try_pos = BlockPos::new(start_pos.x, start_y, start_pos.z);
        if !self.can_start_at(world, mob, try_pos) {
            let bb = mob.bounding_box();
            let corners = [
                BlockPos::new(mth::floor_f64(bb.min_x), start_y, mth::floor_f64(bb.min_z)),
                BlockPos::new(mth::floor_f64(bb.min_x), start_y, mth::floor_f64(bb.max_z)),
                BlockPos::new(mth::floor_f64(bb.max_x), start_y, mth::floor_f64(bb.min_z)),
                BlockPos::new(mth::floor_f64(bb.max_x), start_y, mth::floor_f64(bb.max_z)),
            ];
            for c in corners {
                if self.can_start_at(world, mob, c) {
                    return self.get_start_node(world, mob, c);
                }
            }
        }
        self.get_start_node(world, mob, BlockPos::new(start_pos.x, start_y, start_pos.z))
    }

    pub fn get_start_node(&mut self, world: &dyn MobWorld, mob: &PathMob, pos: BlockPos) -> usize {
        let idx = self.base.get_node(pos.x, pos.y, pos.z);
        let ty = self.get_cached_path_type(world, mob, pos.x, pos.y, pos.z);
        self.base.arena[idx].path_type = ty;
        self.base.arena[idx].cost_malus = mob.pathfinding_malus(ty);
        idx
    }

    fn can_start_at(&mut self, world: &dyn MobWorld, mob: &PathMob, pos: BlockPos) -> bool {
        let ty = self.get_cached_path_type(world, mob, pos.x, pos.y, pos.z);
        ty != PathType::Open && mob.pathfinding_malus(ty) >= 0.0
    }

    /// `WalkNodeEvaluator.getNeighbors` — `WalkNodeEvaluator`.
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
        let current_cost = self.base.arena[pos].cost_malus;
        let mut p = 0;
        let mut jump_size = 0;
        let above = self.get_cached_path_type(world, mob, px, py + 1, pz);
        let current = self.get_cached_path_type(world, mob, px, py, pz);
        if mob.pathfinding_malus(above) >= 0.0 && current != PathType::StickyHoney {
            jump_size = mth::floor_f64(1.0f64.max(mob.max_up_step as f64));
        }
        let pos_height = self.floor_level(world, BlockPos::new(px, py, pz));
        let mut reusable = [None; 4];
        for &(dx, _dy, dz, d2) in &HORIZONTAL {
            let node = self.find_accepted_node(
                world,
                mob,
                px + dx,
                py,
                pz + dz,
                jump_size,
                pos_height,
                (dx, dz),
                current,
            );
            reusable[d2] = node;
            if self.is_neighbor_valid(node, current_cost) {
                neighbors[p] = node.unwrap();
                p += 1;
            }
        }
        for &(dx, _dy, dz, d2) in &HORIZONTAL {
            // clockWise of NORTH=EAST, EAST=SOUTH, SOUTH=WEST, WEST=NORTH
            let (cdx, cdz, cd2) = match (dx, dz) {
                (0, -1) => (1, 0, 3),  // NORTH → EAST
                (1, 0) => (0, 1, 0),   // EAST → SOUTH
                (0, 1) => (-1, 0, 1),  // SOUTH → WEST
                (-1, 0) => (0, -1, 2), // WEST → NORTH
                _ => unreachable!(),
            };
            if self.is_diagonal_valid_pair(pos, reusable[d2], reusable[cd2], mob) {
                let diag = self.find_accepted_node(
                    world,
                    mob,
                    px + dx + cdx,
                    py,
                    pz + dz + cdz,
                    jump_size,
                    pos_height,
                    (dx, dz),
                    current,
                );
                if self.is_diagonal_node_valid(diag) {
                    neighbors[p] = diag.unwrap();
                    p += 1;
                }
            }
            let _ = cd2;
        }
        p
    }

    fn is_neighbor_valid(&self, neighbor: Option<usize>, current_cost: f32) -> bool {
        let Some(idx) = neighbor else {
            return false;
        };
        let n = &self.base.arena[idx];
        !n.closed && (n.cost_malus >= 0.0 || current_cost < 0.0)
    }

    fn is_diagonal_valid_pair(
        &self,
        pos: usize,
        ew: Option<usize>,
        ns: Option<usize>,
        mob: &PathMob,
    ) -> bool {
        let (Some(ew), Some(ns)) = (ew, ns) else {
            return false;
        };
        let pos_y = self.base.arena[pos].y;
        let ew_n = &self.base.arena[ew];
        let ns_n = &self.base.arena[ns];
        if ns_n.y > pos_y || ew_n.y > pos_y {
            return false;
        }
        if ew_n.path_type == PathType::WalkableDoor || ns_n.path_type == PathType::WalkableDoor {
            return false;
        }
        if mob.bb_width > 1.0 && (ew_n.cost_malus > 0.0 || ns_n.cost_malus > 0.0) {
            return false;
        }
        let can_pass_posts =
            ns_n.path_type == PathType::Fence && ew_n.path_type == PathType::Fence && mob.bb_width < 0.5;
        (ns_n.y < pos_y || ns_n.cost_malus >= 0.0 || can_pass_posts)
            && (ew_n.y < pos_y || ew_n.cost_malus >= 0.0 || can_pass_posts)
    }

    fn is_diagonal_node_valid(&self, diagonal: Option<usize>) -> bool {
        let Some(idx) = diagonal else {
            return false;
        };
        let n = &self.base.arena[idx];
        if n.closed {
            return false;
        }
        if n.path_type == PathType::WalkableDoor {
            return false;
        }
        n.cost_malus >= 0.0
    }

    /// `WalkNodeEvaluator.getFloorLevel(BlockPos)` — `WalkNodeEvaluator`: for a mob that can float or is
    /// amphibious, water at `pos` reads as the surface (`pos.y + 0.5`); for a mob that stands on lava
    /// (`Strider.canStandOnFluid`), lava at `pos` reads as its half-block surface (`pos.y + 0.5`);
    /// otherwise the block below's top.
    pub fn floor_level(&self, world: &dyn MobWorld, pos: BlockPos) -> f64 {
        let state = world.block_state(pos);
        if (self.base.can_float || self.amphibious) && world::is_water_state(state) {
            pos.y as f64 + 0.5
        } else if self.can_stand_on_fluid && world::is_lava_fluid(state.physics().fluid_type) {
            pos.y as f64 + 0.5
        } else {
            get_floor_level(world, pos)
        }
    }

    fn mob_jump_height(mob: &PathMob) -> f64 {
        1.125f64.max(mob.max_up_step as f64)
    }

    /// `WalkNodeEvaluator.findAcceptedNode` — `WalkNodeEvaluator`.
    pub fn find_accepted_node(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        x: i32,
        y: i32,
        z: i32,
        jump_size: i32,
        node_height: f64,
        travel: (i32, i32),
        block_path_type_current: PathType,
    ) -> Option<usize> {
        let mut best = None;
        let max_y_target = self.floor_level(world, BlockPos::new(x, y, z));
        if max_y_target - node_height > Self::mob_jump_height(mob) {
            return None;
        }
        let path_type = self.get_cached_path_type(world, mob, x, y, z);
        let path_cost = mob.pathfinding_malus(path_type);
        if path_cost >= 0.0 {
            best = Some(self.get_node_and_update_cost(x, y, z, path_type, path_cost));
        }
        if does_block_have_partial_collision(block_path_type_current)
            && best.is_some()
            && self.base.arena[best.unwrap()].cost_malus >= 0.0
            && !self.can_reach_without_collision(world, mob, best.unwrap())
        {
            best = None;
        }
        if path_type == PathType::Walkable || (self.amphibious && path_type == PathType::Water) {
            return best;
        }
        if (best.is_none() || self.base.arena[best.unwrap()].cost_malus < 0.0)
            && jump_size > 0
            && (path_type != PathType::Fence || self.base.can_walk_over_fences)
            && path_type != PathType::UnpassableRail
            && path_type != PathType::Trapdoor
            && path_type != PathType::PowderSnow
        {
            best = self.try_jump_on(
                world,
                mob,
                x,
                y,
                z,
                jump_size,
                node_height,
                travel,
                block_path_type_current,
            );
        } else if !self.amphibious && path_type == PathType::Water && !self.base.can_float {
            best = self.try_find_first_non_water_below(world, mob, x, y, z, best);
        } else if path_type == PathType::Open {
            best = Some(self.try_find_first_ground_node_below(world, mob, x, y, z));
        } else if does_block_have_partial_collision(path_type) && best.is_none() {
            best = Some(self.get_closed_node(x, y, z, path_type));
        }
        best
    }

    fn try_jump_on(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        x: i32,
        y: i32,
        z: i32,
        jump_size: i32,
        node_height: f64,
        travel: (i32, i32),
        current: PathType,
    ) -> Option<usize> {
        let node_above = self.find_accepted_node(
            world,
            mob,
            x,
            y + 1,
            z,
            jump_size - 1,
            node_height,
            travel,
            current,
        )?;
        if mob.bb_width >= 1.0 {
            return Some(node_above);
        }
        let ty = self.base.arena[node_above].path_type;
        if ty != PathType::Open && ty != PathType::Walkable {
            return Some(node_above);
        }
        let center_x = x as f64 - travel.0 as f64 + 0.5;
        let center_z = z as f64 - travel.1 as f64 + 0.5;
        let half = mob.bb_width as f64 / 2.0;
        let floor_here = self.floor_level(
            world,
            BlockPos::new(mth::floor_f64(center_x), y + 1, mth::floor_f64(center_z)),
        ) + 0.001;
        let ny = self.base.arena[node_above].y;
        let nx = self.base.arena[node_above].x;
        let nz = self.base.arena[node_above].z;
        let floor_above = self.floor_level(world, BlockPos::new(nx, ny, nz));
        let grow = Aabb::new(
            center_x - half,
            floor_here,
            center_z - half,
            center_x + half,
            mob.bb_height as f64 + floor_above - 0.002,
            center_z + half,
        );
        if !world.no_collision(grow) {
            return None;
        }
        Some(node_above)
    }

    fn try_find_first_non_water_below(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        x: i32,
        mut y: i32,
        z: i32,
        mut best: Option<usize>,
    ) -> Option<usize> {
        y -= 1;
        while y > world.min_y() {
            let path_type = self.get_cached_path_type(world, mob, x, y, z);
            if path_type != PathType::Water {
                return best;
            }
            let cost = mob.pathfinding_malus(path_type);
            best = Some(self.get_node_and_update_cost(x, y, z, path_type, cost));
            y -= 1;
        }
        best
    }

    fn try_find_first_ground_node_below(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        x: i32,
        y: i32,
        z: i32,
    ) -> usize {
        for current_y in (world.min_y()..=y - 1).rev() {
            if y - current_y > mob.max_fall_distance {
                return self.get_blocked_node(x, current_y, z);
            }
            let path_type = self.get_cached_path_type(world, mob, x, current_y, z);
            let path_cost = mob.pathfinding_malus(path_type);
            if path_type != PathType::Open {
                if path_cost >= 0.0 {
                    return self.get_node_and_update_cost(x, current_y, z, path_type, path_cost);
                }
                return self.get_blocked_node(x, current_y, z);
            }
        }
        self.get_blocked_node(x, y, z)
    }

    fn can_reach_without_collision(&self, world: &dyn MobWorld, mob: &PathMob, pos_to: usize) -> bool {
        let mut bb = mob.bounding_box();
        let n = &self.base.arena[pos_to];
        let mut dx = n.x as f64 - mob.pos.x + (bb.max_x - bb.min_x) / 2.0;
        let mut dy = n.y as f64 - mob.pos.y + (bb.max_y - bb.min_y) / 2.0;
        let mut dz = n.z as f64 - mob.pos.z + (bb.max_z - bb.min_z) / 2.0;
        let size = ((bb.max_x - bb.min_x)
            + (bb.max_y - bb.min_y)
            + (bb.max_z - bb.min_z))
            / 3.0;
        let len = (dx * dx + dy * dy + dz * dz).sqrt();
        let steps = mth::ceil_f64(len / size.max(1e-6));
        if steps <= 0 {
            return true;
        }
        dx /= steps as f64;
        dy /= steps as f64;
        dz /= steps as f64;
        for _ in 1..=steps {
            bb = Aabb::new(
                bb.min_x + dx,
                bb.min_y + dy,
                bb.min_z + dz,
                bb.max_x + dx,
                bb.max_y + dy,
                bb.max_z + dz,
            );
            if !world.no_collision(bb) {
                return false;
            }
        }
        true
    }

    fn get_node_and_update_cost(
        &mut self,
        x: i32,
        y: i32,
        z: i32,
        path_type: PathType,
        cost: f32,
    ) -> usize {
        let idx = self.base.get_node(x, y, z);
        self.base.arena[idx].path_type = path_type;
        self.base.arena[idx].cost_malus = self.base.arena[idx].cost_malus.max(cost);
        idx
    }

    fn get_blocked_node(&mut self, x: i32, y: i32, z: i32) -> usize {
        let idx = self.base.get_node(x, y, z);
        self.base.arena[idx].path_type = PathType::Blocked;
        self.base.arena[idx].cost_malus = -1.0;
        idx
    }

    fn get_closed_node(&mut self, x: i32, y: i32, z: i32, path_type: PathType) -> usize {
        let idx = self.base.get_node(x, y, z);
        self.base.arena[idx].closed = true;
        self.base.arena[idx].path_type = path_type;
        self.base.arena[idx].cost_malus = path_type.malus();
        idx
    }

    pub fn get_cached_path_type(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        x: i32,
        y: i32,
        z: i32,
    ) -> PathType {
        let key = mth::block_pos_as_long(x, y, z);
        if let Some(&ty) = self.path_types_by_pos.get(&key) {
            return ty;
        }
        let ty = self.get_path_type_of_mob(world, mob, x, y, z);
        self.path_types_by_pos.insert(key, ty);
        ty
    }

    /// `WalkNodeEvaluator.getPathTypeOfMob` — `WalkNodeEvaluator`.
    pub fn get_path_type_of_mob(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        x: i32,
        y: i32,
        z: i32,
    ) -> PathType {
        let (mask, first, origin_raw) = self.get_path_type_within_mob_bb(world, mob, x, y, z);
        if mask == 0 {
            return PathType::Blocked;
        }
        if mask & (mask - 1) == 0 {
            return first;
        }
        if mask & (1u32 << PathType::Fence as u8) != 0 {
            return PathType::Fence;
        }
        if mask & (1u32 << PathType::UnpassableRail as u8) != 0 {
            return PathType::UnpassableRail;
        }
        let mut highest = PathType::Blocked;
        let mut highest_malus = mob.pathfinding_malus(highest);
        // EnumSet iterates PathType declaration order; `>=` keeps the later ordinal on ties.
        // `WalkNodeEvaluator.getPathTypeOfMob` — `WalkNodeEvaluator`.
        const ORDER: [PathType; 27] = [
            PathType::Blocked,
            PathType::Open,
            PathType::Walkable,
            PathType::WalkableDoor,
            PathType::Trapdoor,
            PathType::PowderSnow,
            PathType::OnTopOfPowderSnow,
            PathType::Fence,
            PathType::Lava,
            PathType::Water,
            PathType::WaterBorder,
            PathType::Rail,
            PathType::UnpassableRail,
            PathType::FireInNeighbor,
            PathType::Fire,
            PathType::DamagingInNeighbor,
            PathType::Damaging,
            PathType::DoorOpen,
            PathType::DoorWoodClosed,
            PathType::DoorIronClosed,
            PathType::Breach,
            PathType::Leaves,
            PathType::StickyHoney,
            PathType::Cocoa,
            PathType::DamageCautious,
            PathType::OnTopOfTrapdoor,
            PathType::BigMobsCloseToDanger,
        ];
        // `ORDER[i] as u8 == i as u8` holds for every variant, so iterating set bits in
        // `mask` visits the exact `EnumSet` declaration order without scanning absent bits.
        let mut bits = mask;
        while bits != 0 {
            let idx = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let path_type = ORDER[idx];
            let malus = mob.pathfinding_malus(path_type);
            if malus < 0.0 {
                return path_type;
            }
            if malus >= highest_malus {
                highest_malus = malus;
                highest = path_type;
            }
        }
        let current = origin_raw;
        let is_large = self.base.entity_width > 1;
        if is_large {
            let cheaper = mob.pathfinding_malus(current) < highest_malus;
            let cap = cheaper && mob.pathfinding_malus(PathType::BigMobsCloseToDanger) < highest_malus;
            if cap {
                PathType::BigMobsCloseToDanger
            } else {
                highest
            }
        } else if current == PathType::Open && highest != PathType::Open && highest_malus == 0.0 {
            PathType::Open
        } else {
            highest
        }
    }

    fn get_path_type_within_mob_bb(
        &mut self,
        world: &dyn MobWorld,
        mob: &PathMob,
        x: i32,
        y: i32,
        z: i32,
    ) -> (u32, PathType, PathType) {
        let mut mask = 0u32;
        let mut first = PathType::Blocked;
        let mut origin_raw = PathType::Blocked;
        let mob_pos = mob.block_position();
        let mut rail_checked = false;
        let mut rail_ok = false;
        for dx in 0..self.base.entity_width {
            for dy in 0..self.base.entity_height {
                for dz in 0..self.base.entity_depth {
                    let raw = self.get_path_type(world, dx + x, dy + y, dz + z);
                    if dx == 0 && dy == 0 && dz == 0 {
                        origin_raw = raw;
                    }
                    let mut block_type = raw;
                    let can_pass = self.base.can_pass_doors;
                    if block_type == PathType::DoorWoodClosed && self.base.can_open_doors && can_pass {
                        block_type = PathType::WalkableDoor;
                    }
                    if block_type == PathType::DoorOpen && !can_pass {
                        block_type = PathType::Blocked;
                    }
                    if block_type == PathType::Rail {
                        if !rail_checked {
                            rail_checked = true;
                            rail_ok = self.get_path_type(world, mob_pos.x, mob_pos.y, mob_pos.z) == PathType::Rail
                                || self.get_path_type(world, mob_pos.x, mob_pos.y - 1, mob_pos.z) == PathType::Rail;
                        }
                        if !rail_ok {
                            block_type = PathType::UnpassableRail;
                        }
                    }
                    let bit = 1u32 << (block_type as u8);
                    if mask == 0 {
                        first = block_type;
                    }
                    mask |= bit;
                }
            }
        }
        (mask, first, origin_raw)
    }

    pub fn get_path_type(&mut self, world: &dyn MobWorld, x: i32, y: i32, z: i32) -> PathType {
        let mut ctx = PathfindingContext {
            world,
            cache: Some(&mut self.state_cache),
            mob_position: self.base.mob_position,
        };
        if self.amphibious {
            return Self::amphibious_path_type(&mut ctx, x, y, z);
        }
        if self.flying {
            return super::fly::fly_path_type(&mut ctx, x, y, z);
        }
        get_path_type_static(&mut ctx, x, y, z)
    }

    /// `AmphibiousNodeEvaluator.getPathType` — `AmphibiousNodeEvaluator`: water with a blocked neighbour is
    /// `WATER_BORDER`, other water is `WATER`; anything else is the static path type.
    fn amphibious_path_type(ctx: &mut PathfindingContext<'_>, x: i32, y: i32, z: i32) -> PathType {
        if ctx.get_path_type_from_state(x, y, z) != PathType::Water {
            return get_path_type_static(ctx, x, y, z);
        }
        const DIRS: [(i32, i32, i32); 6] = [(0, -1, 0), (0, 1, 0), (0, 0, -1), (0, 0, 1), (-1, 0, 0), (1, 0, 0)];
        for (dx, dy, dz) in DIRS {
            if ctx.get_path_type_from_state(x + dx, y + dy, z + dz) == PathType::Blocked {
                return PathType::WaterBorder;
            }
        }
        PathType::Water
    }
}

impl Default for WalkNodeEvaluator {
    fn default() -> Self {
        Self::new()
    }
}

fn does_block_have_partial_collision(ty: PathType) -> bool {
    matches!(
        ty,
        PathType::Fence | PathType::DoorWoodClosed | PathType::DoorIronClosed
    )
}

/// `WalkNodeEvaluator.getFloorLevel` — `WalkNodeEvaluator`.
pub fn get_floor_level(world: &dyn MobWorld, pos: BlockPos) -> f64 {
    let target = BlockPos::new(pos.x, pos.y - 1, pos.z);
    world.block_state(target).with_collision_shape_at(target.x, target.z, |shape| {
        let max_y = shape.iter().map(|a| a.max_y).fold(0.0_f64, f64::max);
        if shape.is_empty() {
            target.y as f64
        } else {
            target.y as f64 + max_y
        }
    })
}

/// `WalkNodeEvaluator.getPathTypeStatic` — `WalkNodeEvaluator`.
pub fn get_path_type_static(ctx: &mut PathfindingContext<'_>, x: i32, y: i32, z: i32) -> PathType {
    let block_path_type = ctx.get_path_type_from_state(x, y, z);
    if block_path_type == PathType::Open && y >= ctx.world.min_y() + 1 {
        match ctx.get_path_type_from_state(x, y - 1, z) {
            PathType::Open | PathType::Water | PathType::Lava | PathType::Walkable => PathType::Open,
            PathType::Fire => PathType::Fire,
            PathType::Damaging => PathType::Damaging,
            PathType::StickyHoney => PathType::StickyHoney,
            PathType::PowderSnow => PathType::OnTopOfPowderSnow,
            PathType::DamageCautious => PathType::DamageCautious,
            PathType::Trapdoor => PathType::OnTopOfTrapdoor,
            _ => check_neighbour_blocks(ctx, x, y, z, PathType::Walkable),
        }
    } else {
        block_path_type
    }
}

/// `WalkNodeEvaluator.checkNeighbourBlocks` — `WalkNodeEvaluator`.
pub fn check_neighbour_blocks(
    ctx: &mut PathfindingContext<'_>,
    x: i32,
    y: i32,
    z: i32,
    block_path_type: PathType,
) -> PathType {
    for dx in -1..=1 {
        for dy in -1..=1 {
            for dz in -1..=1 {
                if dx != 0 || dz != 0 {
                    let path_type = ctx.get_path_type_from_state(x + dx, y + dy, z + dz);
                    if path_type == PathType::Damaging {
                        return PathType::DamagingInNeighbor;
                    }
                    if path_type == PathType::Fire || path_type == PathType::Lava {
                        return PathType::FireInNeighbor;
                    }
                    if path_type == PathType::Water {
                        return PathType::WaterBorder;
                    }
                    if path_type == PathType::DamageCautious {
                        return PathType::DamageCautious;
                    }
                }
            }
        }
    }
    block_path_type
}

/// `WalkNodeEvaluator.getPathTypeFromState` — `WalkNodeEvaluator`.
pub fn get_path_type_from_state(world: &dyn MobWorld, pos: BlockPos) -> PathType {
    path_type_of_state(world.block_state(pos))
}

/// Precomputed flat `BlockState` -> `PathType` lookup table (~28 KiB, 1 byte/state).
/// Built once on first use, eliminating per-lookup `OnceLock` acquire loads.
#[inline]
fn path_type_of_state(block_state: BlockState) -> PathType {
    static CACHE: LazyLock<Box<[PathType]>> = LazyLock::new(|| {
        (0..BlockState::count())
            .map(|id| compute_path_type_of_state(BlockState(id as u16)))
            .collect()
    });
    CACHE[block_state.0 as usize]
}

fn compute_path_type_of_state(block_state: BlockState) -> PathType {
    if block_state.is_air() {
        return PathType::Open;
    }
    if block_state.is_in_tag("minecraft:trapdoors")
        || block_state.block().name() == "minecraft:lily_pad"
        || block_state.block().name() == "minecraft:big_dripleaf"
    {
        return PathType::Trapdoor;
    }
    let name = block_state.block().name();
    if name == "minecraft:powder_snow" {
        return PathType::PowderSnow;
    }
    if name == "minecraft:cactus" || name == "minecraft:sweet_berry_bush" {
        return PathType::Damaging;
    }
    if name == "minecraft:honey_block" {
        return PathType::StickyHoney;
    }
    if name == "minecraft:cocoa" {
        return PathType::Cocoa;
    }
    if name == "minecraft:wither_rose" || block_state.is_in_tag("minecraft:speleothems") {
        // `WalkNodeEvaluator.getPathTypeFromState` — `WalkNodeEvaluator`:
        // every `#minecraft:speleothems` block (pointed dripstone, sulfur spike)
        // is DAMAGE_CAUTIOUS, not just pointed dripstone.
        return PathType::DamageCautious;
    }
    let phys = block_state.physics();
    if world::is_lava_fluid(phys.fluid_type) {
        return PathType::Lava;
    }
    if is_burning_block(block_state) {
        return PathType::Fire;
    }
    if is_door_block(name) {
        if block_state.property("open") == Some("true") {
            return PathType::DoorOpen;
        }
        return if can_open_by_hand(name) {
            PathType::DoorWoodClosed
        } else {
            PathType::DoorIronClosed
        };
    }
    if block_state.is_in_tag("minecraft:rails") || name.contains("rail") {
        return PathType::Rail;
    }
    if block_state.is_in_tag("minecraft:leaves") {
        return PathType::Leaves;
    }
    let fence_gate_closed =
        name.contains("fence_gate") && block_state.property("open") != Some("true");
    if block_state.is_in_tag("minecraft:fences")
        || block_state.is_in_tag("minecraft:walls")
        || fence_gate_closed
    {
        return PathType::Fence;
    }
    if !world::is_pathfindable(block_state, PathComputationType::Land) {
        PathType::Blocked
    } else if world::is_water_fluid(phys.fluid_type) {
        PathType::Water
    } else {
        PathType::Open
    }
}

fn is_door_block(name: &str) -> bool {
    name.ends_with("_door") && !name.ends_with("trapdoor")
}

fn can_open_by_hand(name: &str) -> bool {
    // `DoorBlock.type().canOpenByHand()` — iron / copper set types are false.
    !name.contains("iron_door") && !name.contains("copper_door")
}

#[cfg(test)]
mod pathfindable_parity {
    use super::*;
    use crate::world::is_pathfindable;
    use mc_data::block::Block;

    /// `state.isPathfindable(type)` against vanilla for the blocks a pathfinding mob meets most:
    /// the `false` overrides (a chest, an anvil, a stair, a cauldron…), the thin blocks that stay
    /// pathfindable (a fence gate, a door, a snow layer), and the fluid cases. Every expected value
    /// was generated from the 26.2 extractor's `isPathfindable` per state, so this pins the
    /// generated data and the lookup together — a hand edit to either shows up here.
    ///
    /// `ChestBlock` is the case that motivated the fix: a chest is solid but NOT a
    /// full block, so the old `!is_collision_shape_full_block` default called it walk-through. The
    /// pathfinder then walked into it instead of jumping on top, and `CatSitOnBlockGoal` could
    /// never reach a chest.
    #[test]
    fn the_generated_kinds_match_vanilla() {
        // (block, LAND, WATER) — default state of each block.
        let cases: &[(&str, bool, bool)] = &[
            ("minecraft:chest", false, false),
            ("minecraft:trapped_chest", false, false),
            ("minecraft:ender_chest", false, false),
            ("minecraft:barrel", false, false),
            ("minecraft:oak_fence", false, false),
            ("minecraft:oak_fence_gate", false, false),
            ("minecraft:oak_door", false, false),
            ("minecraft:iron_door", false, false),
            ("minecraft:oak_trapdoor", false, false),
            ("minecraft:iron_trapdoor", false, false),
            ("minecraft:iron_bars", false, false),
            ("minecraft:cobblestone_wall", false, false),
            ("minecraft:snow", true, false),
            ("minecraft:water", true, true),
            ("minecraft:lava", false, false),
            ("minecraft:oak_stairs", false, false),
            ("minecraft:anvil", false, false),
            ("minecraft:farmland", false, false),
            ("minecraft:dirt_path", false, false),
            ("minecraft:hopper", false, false),
            ("minecraft:stone", false, false),
            ("minecraft:air", true, false),
            ("minecraft:oak_leaves", false, false),
            ("minecraft:cauldron", false, false),
            ("minecraft:bell", false, false),
            ("minecraft:composter", false, false),
            ("minecraft:enchanting_table", false, false),
            ("minecraft:stonecutter", false, false),
            ("minecraft:lectern", false, false),
            ("minecraft:campfire", false, false),
        ];
        for &(name, land, water) in cases {
            let block = Block::from_name(name).unwrap_or_else(|| panic!("unknown block {name}"));
            let state = block.default_state();
            assert_eq!(
                is_pathfindable(state, PathComputationType::Land),
                land,
                "{name} LAND pathfindable"
            );
            assert_eq!(
                is_pathfindable(state, PathComputationType::Water),
                water,
                "{name} WATER pathfindable"
            );
        }
    }

    /// The regression itself: before the fix a chest was classified `Open`, so `find_accepted_node`
    /// walked through it instead of taking the jump-on branch. `ChestBlock`.
    #[test]
    fn a_chest_is_blocked_not_walkable_through() {
        let chest = Block::from_name("minecraft:chest").unwrap().default_state();
        assert!(!is_pathfindable(chest, PathComputationType::Land), "a chest blocks LAND pathing");
        assert_ne!(
            path_type_of_state(chest),
            PathType::Open,
            "a chest is not an OPEN path cell (it used to be, so the path node landed inside it)"
        );
        assert_eq!(path_type_of_state(chest), PathType::Blocked, "`ChestBlock.isPathfindable` is false");
    }

    /// The answer is per state, not per block: an open fence gate and an open trapdoor part the
    /// way, a closed one does not (`FenceGateBlock.isPathfindable` / `TrapDoorBlock.isPathfindable`
    /// read the `open` property, both landing in the extractor columns).
    #[test]
    fn open_and_closed_states_differ() {
        use mc_data::block::BlockState;
        let gate = Block::from_name("minecraft:oak_fence_gate").unwrap();
        let closed = gate.default_state();
        let open = (gate.record().state_min..=gate.record().state_max)
            .map(BlockState)
            .find(|s| s.property("open").as_deref() == Some("true"))
            .expect("an open fence gate state");
        assert!(!is_pathfindable(closed, PathComputationType::Land), "a closed gate blocks");
        assert!(is_pathfindable(open, PathComputationType::Land), "an open gate parts the way");
    }

    /// Every state, not a sample: the runtime lookup must equal the extractor column for all 32366
    /// states. This is what makes the data the source of truth rather than the case list above.
    #[test]
    fn every_state_matches_its_generated_column() {
        use mc_data::block::BlockState;
        let mut seen_land = 0u32;
        let mut seen_water = 0u32;
        for id in 0..BlockState::count() {
            let state = BlockState(id as u16);
            let p = state.physics();
            // The lookup reads exactly the packed bits; assert the bits themselves round-trip, so a
            // packing regression cannot hide behind the accessor.
            assert_eq!(
                is_pathfindable(state, PathComputationType::Land),
                p.pathfindable_land,
                "state {id} LAND"
            );
            assert_eq!(
                is_pathfindable(state, PathComputationType::Water),
                p.pathfindable_water,
                "state {id} WATER"
            );
            if p.pathfindable_land {
                seen_land += 1;
            }
            if p.pathfindable_water {
                seen_water += 1;
            }
        }
        // Sanity: both columns carry real information (a packing bug that zeroed them would pass
        // the equality check above but fail here).
        assert!(seen_land > 1000, "LAND pathfindable states: {seen_land}");
        assert!(seen_water > 100, "WATER pathfindable states: {seen_water}");
        assert!(seen_land < BlockState::count() as u32, "not every state is pathfindable");
    }

    /// A thin block that is still walk-through stays `Open`: the fix must not turn every solid block
    /// into a wall.
    #[test]
    fn a_low_snow_layer_stays_walkable() {
        let snow = Block::from_name("minecraft:snow").unwrap().default_state();
        assert!(is_pathfindable(snow, PathComputationType::Land), "a 1-layer snow is pathfindable");
        assert_eq!(path_type_of_state(snow), PathType::Open);
    }
}

#[cfg(test)]
mod path_type_cache {
    use super::*;

    /// The memo must equal the uncached evaluation for every block state, cold and warm.
    #[test]
    fn cached_path_type_matches_the_direct_evaluation_for_every_state() {
        for pass in 0..2 {
            for id in 0..BlockState::count() {
                let state = BlockState(id as u16);
                assert_eq!(
                    path_type_of_state(state),
                    compute_path_type_of_state(state),
                    "state {id} (pass {pass})"
                );
            }
        }
    }

    #[test]
    fn representative_states_keep_their_types() {
        let state = |name: &str| mc_data::block::Block::from_name(name).unwrap().default_state();
        assert_eq!(path_type_of_state(state("minecraft:air")), PathType::Open);
        assert_eq!(path_type_of_state(state("minecraft:rail")), PathType::Rail);
        assert_eq!(path_type_of_state(state("minecraft:oak_leaves")), PathType::Leaves);
        assert_eq!(path_type_of_state(state("minecraft:oak_fence")), PathType::Fence);
        assert_eq!(path_type_of_state(state("minecraft:cactus")), PathType::Damaging);
        assert_eq!(path_type_of_state(state("minecraft:lava")), PathType::Lava);
    }
}
