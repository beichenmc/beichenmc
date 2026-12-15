//! `TreeFeature` + `TreeConfiguration` and the
//! shared tree machinery (`TrunkPlacer`, `FoliagePlacer`, `TreeDecorator`,
//! `RootPlacer` contexts, leaf-distance propagation, shape-edge updates).
//!
//! Identity notes: vanilla records root/trunk/foliage positions in
//! `HashSet<BlockPos>`s and later copies them into `ObjectArrayList`s that are
//! stable-sorted by `Y` (`TreeDecorator.Context`).
//! The ports keep insertion order and reproduce Java's `HashSet` bucket order
//! with `mc_data::javahash::hash_set_order` before sorting, so decorators walk
//! positions in the same order vanilla does.

pub mod decorators;
pub mod featuresize;
pub mod foliage;
pub mod roots;
pub mod trunk;

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::{is_block, is_in_tag};
use crate::feature::vegetation::is_acceptable_neighbour;
use crate::feature::states::BlockStateProvider;
use crate::feature::{Direction, FeatureLevel, FeaturePlaceContext, PosExt, Rng};
pub use decorators::{lowest_trunk_or_root, shuffled_copy, TreeDecorator, TreeDecoratorContext};
use featuresize::FeatureSize;
use foliage::FoliagePlacer;
use roots::RootPlacer;
use trunk::TrunkPlacer;

/// `TreeFeature.BLOCK_UPDATE_FLAGS` — every tree,
/// root, trunk, foliage and decoration write uses flags 19 (`1 | 2 | 16`).
pub const TREE_FLAGS: i32 = 19;
/// Root writes share `TreeFeature.place`'s rootSetter flags.
pub const ROOT_FLAGS: i32 = 19;

/// `TreeConfiguration`.
#[derive(Clone, Debug)]
pub struct TreeConfiguration {
    pub trunk_provider: BlockStateProvider,
    pub trunk_placer: TrunkPlacer,
    pub foliage_provider: BlockStateProvider,
    pub foliage_placer: FoliagePlacer,
    pub root_placer: Option<RootPlacer>,
    pub minimum_size: FeatureSize,
    pub decorators: Vec<TreeDecorator>,
    pub ignore_vines: bool,
    pub below_trunk_provider: BlockStateProvider,
}

impl TreeConfiguration {
    /// `TreeConfiguration.CODEC`;
    /// `below_trunk_provider` is required since 26.2 (
    /// dropped the `PLACE_BELOW_OVERWORLD_TRUNKS` codec default; the data
    /// generator uses `defaultPlaceBelowTreeTrunkProvider`).
    pub fn parse(v: &Value) -> TreeConfiguration {
        TreeConfiguration {
            trunk_provider: BlockStateProvider::parse(&v["trunk_provider"]),
            trunk_placer: TrunkPlacer::parse(&v["trunk_placer"]),
            foliage_provider: BlockStateProvider::parse(&v["foliage_provider"]),
            foliage_placer: FoliagePlacer::parse(&v["foliage_placer"]),
            root_placer: v.get("root_placer").map(RootPlacer::parse),
            minimum_size: FeatureSize::parse(&v["minimum_size"]),
            decorators: v["decorators"]
                .as_array()
                .map(|arr| arr.iter().map(TreeDecorator::parse).collect())
                .unwrap_or_default(),
            ignore_vines: v["ignore_vines"].as_bool().unwrap_or(false),
            below_trunk_provider: BlockStateProvider::parse(&v["below_trunk_provider"]),
        }
    }
}

/// `TreeFeature.isVine`.
pub fn is_vine(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    is_block(level.get_block_state(pos), "minecraft:vine")
}

/// `TreeFeature.isAirOrLeaves`.
pub fn is_air_or_leaves(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    let state = level.get_block_state(pos);
    state.is_air() || is_in_tag(state, "minecraft:leaves")
}

/// `TreeFeature.validTreePos`.
pub fn valid_tree_pos(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    let state = level.get_block_state(pos);
    state.is_air() || is_in_tag(state, "minecraft:replaceable_by_trees")
}

/// `TreeFeature.setBlockKnownShape`.
pub fn set_block_known_shape(level: &mut dyn FeatureLevel, pos: BlockPos, state: BlockState) {
    level.set_block(pos, state, TREE_FLAGS);
}

/// The `rootSetter`/`trunkSetter`/`foliageSetter`/`decorationSetter` state of
/// `TreeFeature.place`.
pub struct TreePlacement<'a> {
    pub level: &'a mut dyn FeatureLevel,
    pub random: &'a mut dyn Rng,
    pub config: &'a TreeConfiguration,
    pub roots: Vec<BlockPos>,
    pub trunks: Vec<BlockPos>,
    pub foliage: Vec<BlockPos>,
    pub decorations: Vec<BlockPos>,
}

impl TreePlacement<'_> {
    /// Trunk setter.
    pub fn set_trunk(&mut self, pos: BlockPos, state: BlockState) {
        self.trunks.push(pos);
        self.level.set_block(pos, state, TREE_FLAGS);
    }

    /// Foliage setter.
    pub fn set_foliage(&mut self, pos: BlockPos, state: BlockState) {
        self.foliage.push(pos);
        self.level.set_block(pos, state, TREE_FLAGS);
    }

    /// `FoliageSetter.isSet`.
    pub fn is_foliage_set(&self, pos: BlockPos) -> bool {
        self.foliage.contains(&pos)
    }

    /// The decoration setter.
    pub fn set_decoration(&mut self, pos: BlockPos, state: BlockState) {
        self.decorations.push(pos);
        self.level.set_block(pos, state, TREE_FLAGS);
    }

    pub fn get_block_state(&self, pos: BlockPos) -> BlockState {
        self.level.get_block_state(pos)
    }

    /// `config.trunkProvider.getState(level, random, pos)`.
    pub fn trunk_state(&mut self, pos: BlockPos) -> BlockState {
        let Self {
            level,
            random,
            config,
            ..
        } = self;
        config.trunk_provider.get_state(&**level, &mut **random, pos)
    }

    /// `config.belowTrunkProvider.getOptionalState(level, random, pos)`.
    pub fn below_trunk_state(&mut self, pos: BlockPos) -> Option<BlockState> {
        let Self {
            level,
            random,
            config,
            ..
        } = self;
        config
            .below_trunk_provider
            .get_optional_state(&**level, &mut **random, pos)
    }
}

/// `TreeFeature.place`.
pub fn place_tree(ctx: &mut FeaturePlaceContext, config: &TreeConfiguration) -> bool {
    let origin = ctx.origin;
    let mut placement = TreePlacement {
        level: ctx.level,
        random: ctx.random,
        config,
        roots: Vec::new(),
        trunks: Vec::new(),
        foliage: Vec::new(),
        decorations: Vec::new(),
    };
    let result = do_place(&mut placement, origin);
    if !(result && (!placement.trunks.is_empty() || !placement.foliage.is_empty())) {
        return false;
    }
    if !config.decorators.is_empty() {
        // `new TreeDecorator.Context(...)` copies the sets and stable-sorts by
        // Y.
        let fol_rng = placement.random.draw_count().unwrap_or(0);
        let mut context = TreeDecoratorContext {
            level: placement.level,
            random: placement.random,
            logs: sorted_by_y(&placement.trunks),
            leaves: sorted_by_y(&placement.foliage),
            roots: sorted_by_y(&placement.roots),
            decorations: Vec::new(),
            flags: TREE_FLAGS,
            worldgen: ctx.worldgen,
            registry: ctx.registry,
        };
        // `FeatureTrace.foliage(origin, rngCount(random), foliage, trunks)`
        // (`patch-sources.py:367`): the sets the decorators walk, dumped for
        // the oracle diff.
        crate::feature::trace::foliage(
            origin,
            fol_rng,
            &context.leaves,
            &context.logs,
        );
        for decorator in &config.decorators {
            decorator.place(&mut context);
        }
        placement.decorations = context.decorations;
    }
    // `BoundingBox.encapsulatingPositions(Iterables.concat(roots, trunks,
    // foliage, decorations))`.
    let mut all = Vec::with_capacity(
        placement.roots.len()
            + placement.trunks.len()
            + placement.foliage.len()
            + placement.decorations.len(),
    );
    all.extend_from_slice(&placement.roots);
    all.extend_from_slice(&placement.trunks);
    all.extend_from_slice(&placement.foliage);
    all.extend_from_slice(&placement.decorations);
    let Some(bounds) = BoundingBox::encapsulating(&all) else {
        return false;
    };
    // `updateLeaves`'s `logs` argument is the `trunks` **Set**, so the
    // `addAll` into the distance-0 bucket iterates it in Java `HashSet` order
    let trunk_order = mc_data::javahash::hash_set_order(&placement.trunks);
    let shape = update_leaves(
        placement.level,
        &bounds,
        &trunk_order,
        &placement.decorations,
        &placement.roots,
    );
    // `StructureTemplate.updateShapeAtEdge(level, 3, shape, minX, minY, minZ)`.
    update_shape_at_edge(placement.level, &shape, bounds.min.x, bounds.min.y, bounds.min.z);
    true
}

/// `TreeFeature.doPlace`.
fn do_place(p: &mut TreePlacement, origin: BlockPos) -> bool {
    let tree_height = p.config.trunk_placer.get_tree_height(p.random);
    let foliage_height =
        p.config
            .foliage_placer
            .foliage_height(p.random, tree_height, p.config);
    let trunk_height = tree_height - foliage_height;
    let leaf_radius = p.config.foliage_placer.foliage_radius(p.random, trunk_height);
    let trunk_origin = match &p.config.root_placer {
        Some(root_placer) => root_placer.get_trunk_origin(origin, p.random),
        None => origin,
    };
    let min_y = origin.y.min(trunk_origin.y);
    let max_y = origin.y.max(trunk_origin.y) + tree_height + 1;
    // `minY >= level.getMinY() + 1 && maxY <= level.getMaxY() + 1` with
    // `LevelHeightAccessor.getMaxY() = getMinY() + getHeight() - 1`
    // i.e. `maxY <= minY + height`.
    if min_y < p.level.min_y() + 1 || max_y > p.level.min_y() + p.level.height() {
        return false;
    }
    let min_clipped_height = p.config.minimum_size.min_clipped_height();
    let clipped_tree_height = get_max_free_tree_height(p, tree_height, trunk_origin);
    if clipped_tree_height < tree_height
        && !(min_clipped_height.is_some_and(|min| clipped_tree_height >= min))
    {
        return false;
    }
    if let Some(root_placer) = &p.config.root_placer {
        match root_placer.place_roots(p.level, p.random, origin, trunk_origin) {
            Some(roots) => p.roots.extend(roots),
            None => return false,
        }
    }
    let config = p.config;
    let attachments = config.trunk_placer.place_trunk(p, clipped_tree_height, trunk_origin);
    let foliage_placer = &config.foliage_placer;
    for attachment in &attachments {
        foliage_placer.create_foliage(
            p,
            clipped_tree_height,
            attachment,
            foliage_height,
            leaf_radius,
        );
    }
    true
}

/// `TreeFeature.getMaxFreeTreeHeight`.
fn get_max_free_tree_height(p: &mut TreePlacement, max_tree_height: i32, tree_pos: BlockPos) -> i32 {
    for y in 0..=max_tree_height + 1 {
        let r = p.config.minimum_size.get_size_at_height(max_tree_height, y);
        for x in -r..=r {
            for z in -r..=r {
                let pos = tree_pos.offset(x, y, z);
                if !p.config.trunk_placer.is_free(p.level, pos)
                    || (!p.config.ignore_vines && is_vine(p.level, pos))
                {
                    return y - 2;
                }
            }
        }
    }
    max_tree_height
}

/// An axis-aligned bounding box ( as used by
/// `BoundingBox.encapsulatingPositions`).
#[derive(Clone, Copy, Debug)]
pub struct BoundingBox {
    pub min: BlockPos,
    pub max: BlockPos,
}

impl BoundingBox {
    /// `BoundingBox.encapsulatingPositions`.
    pub fn encapsulating(positions: &[BlockPos]) -> Option<BoundingBox> {
        let first = positions.first()?;
        let mut min = *first;
        let mut max = *first;
        for pos in positions {
            min = BlockPos::new(min.x.min(pos.x), min.y.min(pos.y), min.z.min(pos.z));
            max = BlockPos::new(max.x.max(pos.x), max.y.max(pos.y), max.z.max(pos.z));
        }
        Some(BoundingBox { min, max })
    }

    /// `BoundingBox.isInside`.
    pub fn is_inside(&self, pos: BlockPos) -> bool {
        pos.x >= self.min.x
            && pos.x <= self.max.x
            && pos.y >= self.min.y
            && pos.y <= self.max.y
            && pos.z >= self.min.z
            && pos.z <= self.max.z
    }
}

/// `BitSetDiscreteVoxelShape` subset.
pub struct DiscreteShape {
    x_size: usize,
    y_size: usize,
    z_size: usize,
    bits: Vec<bool>,
}

impl DiscreteShape {
    pub fn new(x_size: usize, y_size: usize, z_size: usize) -> Self {
        Self {
            x_size,
            y_size,
            z_size,
            bits: vec![false; x_size * y_size * z_size],
        }
    }

    /// `DiscreteVoxelShape.fill(x, y, z)`.
    pub fn fill(&mut self, x: usize, y: usize, z: usize) {
        self.bits[(x * self.y_size + y) * self.z_size + z] = true;
    }

    /// `DiscreteVoxelShape.isFull(x, y, z)`.
    pub fn is_full(&self, x: usize, y: usize, z: usize) -> bool {
        self.bits[(x * self.y_size + y) * self.z_size + z]
    }

    /// `DiscreteVoxelShape.forAllFaces`.
    /// Calls `consumer(direction, x, y, z)` for every full cell's exposed face
    /// in the vanilla axis-cycle order.
    pub fn for_all_faces(&self, mut consumer: impl FnMut(Direction, i32, i32, i32)) {
        for cycle in 0..3 {
            // `AxisCycle.NONE`, `FORWARD`, `BACKWARD`.
            let (a_axis, b_axis, c_axis) = match cycle {
                0 => (0, 1, 2), // X, Y, Z
                1 => (2, 0, 1), // FORWARD: Z, X, Y
                _ => (1, 2, 0), // BACKWARD: Y, Z, X
            };
            let sizes = [self.x_size, self.y_size, self.z_size];
            let a_size = sizes[a_axis];
            let b_size = sizes[b_axis];
            let c_size = sizes[c_axis];
            let negative = axis_direction(c_axis, false);
            let positive = axis_direction(c_axis, true);
            for a in 0..a_size {
                for b in 0..b_size {
                    let mut last_full = false;
                    for c in 0..=c_size {
                        let full = c != c_size && self.is_full_cycle(cycle, a, b, c);
                        if full && !last_full {
                            let (x, y, z) = axis_coords(a_axis, b_axis, c_axis, a, b, c);
                            consumer(negative, x, y, z);
                        }
                        if !full && last_full {
                            let (x, y, z) = axis_coords(a_axis, b_axis, c_axis, a, b, c - 1);
                            consumer(positive, x, y, z);
                        }
                        last_full = full;
                    }
                }
            }
        }
    }

    /// `isFull` through the axis cycle (`DiscreteVoxelShape.isFull(AxisCycle, a, b, c)`).
    fn is_full_cycle(&self, cycle: usize, a: usize, b: usize, c: usize) -> bool {
        match cycle {
            0 => {
                if c >= self.z_size {
                    return false;
                }
                self.is_full(a, b, c)
            }
            1 => {
                if c >= self.y_size {
                    return false;
                }
                self.is_full(b, c, a)
            }
            _ => {
                if c >= self.x_size {
                    return false;
                }
                self.is_full(c, a, b)
            }
        }
    }
}

fn axis_coords(a_axis: usize, b_axis: usize, c_axis: usize, a: usize, b: usize, c: usize) -> (i32, i32, i32) {
    let mut out = [0i32; 3];
    out[a_axis] = a as i32;
    out[b_axis] = b as i32;
    out[c_axis] = c as i32;
    (out[0], out[1], out[2])
}

fn axis_direction(axis: usize, positive: bool) -> Direction {
    match (axis, positive) {
        (0, false) => Direction::West,
        (0, true) => Direction::East,
        (1, false) => Direction::Down,
        (1, true) => Direction::Up,
        (_, false) => Direction::North,
        (_, true) => Direction::South,
    }
}

#[derive(Clone, Copy)]
struct TreeBlockEntry {
    opt_dist: i8,
    own_dist: i8,
    flags: u8,
    leaf_group: u16,
}

impl TreeBlockEntry {
    const FLAG_LEAVES: u8 = 1;
    const FLAG_VINE: u8 = 2;

    #[inline(always)]
    fn is_leaves(self) -> bool {
        (self.flags & Self::FLAG_LEAVES) != 0
    }

    #[inline(always)]
    fn is_vine(self) -> bool {
        (self.flags & Self::FLAG_VINE) != 0
    }
}

struct TreeBlockTable {
    entries: Vec<TreeBlockEntry>,
    leaf_variants: Vec<[BlockState; 7]>,
}

static TREE_BLOCK_TABLE: std::sync::LazyLock<TreeBlockTable> = std::sync::LazyLock::new(|| {
    let leaves_bits = mc_data::tags::block_bitset("minecraft:leaves");
    let prevent_bits = mc_data::tags::block_bitset("minecraft:prevents_nearby_leaf_decay");
    let count = BlockState::count();
    let mut entries = Vec::with_capacity(count);
    let mut leaf_variants: Vec<[BlockState; 7]> = Vec::new();
    let dist_strs = ["1", "2", "3", "4", "5", "6", "7"];
    for id in 0..count {
        let state = BlockState(id as u16);
        let blk = state.block();
        let is_leaves = leaves_bits.is_some_and(|b| mc_data::tags::bitset_contains(b, blk.0));
        let is_vine = blk.name() == "minecraft:vine";
        let prevents = prevent_bits.is_some_and(|b| mc_data::tags::bitset_contains(b, blk.0));
        // Scaffolding's unrelated stability property also spells "distance".
        let own_dist = if is_leaves {
            state.property("distance").and_then(|d| d.parse::<i8>().ok()).unwrap_or(-1)
        } else {
            -1
        };
        let opt_dist = if prevents { 0 } else { own_dist };
        let leaf_group = if own_dist >= 1 {
            let group_idx = leaf_variants.len() as u16;
            let mut arr = [state; 7];
            for (i, d_str) in dist_strs.iter().enumerate() {
                if let Some(s) = state.with_property("distance", d_str) {
                    arr[i] = s;
                }
            }
            leaf_variants.push(arr);
            group_idx
        } else {
            u16::MAX
        };
        let mut flags = 0u8;
        if is_leaves {
            flags |= TreeBlockEntry::FLAG_LEAVES;
        }
        if is_vine {
            flags |= TreeBlockEntry::FLAG_VINE;
        }
        entries.push(TreeBlockEntry {
            opt_dist,
            own_dist,
            flags,
            leaf_group,
        });
    }
    TreeBlockTable {
        entries,
        leaf_variants,
    }
});

#[inline(always)]
fn tree_block_entry(state: BlockState) -> TreeBlockEntry {
    TREE_BLOCK_TABLE.entries[state.0 as usize]
}

thread_local! {
    static TREE_LEAF_QUEUES: std::cell::RefCell<[JavaPosSet; 7]> = std::cell::RefCell::new(Default::default());
    static TREE_SCHEDULED: std::cell::RefCell<Vec<BlockPos>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `TreeFeature.updateLeaves`: propagate the leaf
/// `distance` property from the logs and fill the decay shape.
pub fn update_leaves(
    level: &mut dyn FeatureLevel,
    bounds: &BoundingBox,
    logs: &[BlockPos],
    decoration_set: &[BlockPos],
    root_positions: &[BlockPos],
) -> DiscreteShape {
    TREE_LEAF_QUEUES.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => update_leaves_with(level, bounds, logs, decoration_set, root_positions, &mut guard),
        Err(_) => {
            let mut to_check: [JavaPosSet; 7] = Default::default();
            update_leaves_with(level, bounds, logs, decoration_set, root_positions, &mut to_check)
        }
    })
}

fn update_leaves_with(
    level: &mut dyn FeatureLevel,
    bounds: &BoundingBox,
    logs: &[BlockPos],
    decoration_set: &[BlockPos],
    root_positions: &[BlockPos],
    to_check: &mut [JavaPosSet; 7],
) -> DiscreteShape {
    let x_span = (bounds.max.x - bounds.min.x + 1) as usize;
    let y_span = (bounds.max.y - bounds.min.y + 1) as usize;
    let z_span = (bounds.max.z - bounds.min.z + 1) as usize;
    let mut shape = DiscreteShape::new(x_span, y_span, z_span);
    for set in to_check.iter_mut() {
        set.reset_for_reuse();
    }
    let table = &*TREE_BLOCK_TABLE;
    for pos in decoration_set.iter().chain(root_positions.iter()) {
        if bounds.is_inside(*pos) {
            shape.fill(
                (pos.x - bounds.min.x) as usize,
                (pos.y - bounds.min.y) as usize,
                (pos.z - bounds.min.z) as usize,
            );
        }
    }
    let mut smallest_distance = 0usize;
    // `toCheck.get(0).addAll(logs)` — the logs set iterates in Java hash order
    // which the caller's list already carries.
    for pos in logs {
        to_check[0].add(*pos);
    }
    loop {
        while smallest_distance >= 7 || !to_check[smallest_distance].is_empty() {
            if smallest_distance >= 7 {
                return shape;
            }
            let pos = to_check[smallest_distance]
                .remove_first()
                .expect("bucket is non-empty");
            if bounds.is_inside(pos) {
                if smallest_distance != 0 {
                    // Two adjacent leaves can both be next to a log. The first
                    // queues its neighbor again at distance two before that
                    // neighbor's distance-one entry is popped. Never overwrite
                    // a finalized shortest path with that stale queue entry.
                    if shape.is_full(
                        (pos.x - bounds.min.x) as usize,
                        (pos.y - bounds.min.y) as usize,
                        (pos.z - bounds.min.z) as usize,
                    ) {
                        continue;
                    }
                    let state = level.get_block_state(pos);
                    // `setBlockKnownShape(level, pos, state.setValue(DISTANCE, smallestDistance))`
                    let entry = table.entries[state.0 as usize];
                    if entry.leaf_group != u16::MAX {
                        let new_state = table.leaf_variants[entry.leaf_group as usize][smallest_distance - 1];
                        level.set_block(pos, new_state, TREE_FLAGS);
                    }
                }
                shape.fill(
                    (pos.x - bounds.min.x) as usize,
                    (pos.y - bounds.min.y) as usize,
                    (pos.z - bounds.min.z) as usize,
                );
                for direction in Direction::VALUES {
                    let neighbor = pos.relative(direction);
                    if bounds.is_inside(neighbor) {
                        let (x_in_shape, y_in_shape, z_in_shape) = (
                            (neighbor.x - bounds.min.x) as usize,
                            (neighbor.y - bounds.min.y) as usize,
                            (neighbor.z - bounds.min.z) as usize,
                        );
                        if !shape.is_full(x_in_shape, y_in_shape, z_in_shape) {
                            let current_state = level.get_block_state(neighbor);
                            // `LeavesBlock.getOptionalDistanceAt`.
                            let distance = table.entries[current_state.0 as usize].opt_dist;
                            if distance >= 0 {
                                let new_distance = (distance as i32).min(smallest_distance as i32 + 1);
                                if new_distance < 7 {
                                    to_check[new_distance as usize].add(neighbor);
                                    smallest_distance = smallest_distance.min(new_distance as usize);
                                }
                            }
                        }
                    }
                }
            }
        }
        smallest_distance += 1;
    }
}

/// `LeavesBlock.getOptionalDistanceAt`.
#[inline(always)]
fn optional_distance_at(state: BlockState) -> Option<i32> {
    let d = tree_block_entry(state).opt_dist;
    if d >= 0 { Some(d as i32) } else { None }
}

/// `StructureTemplate.updateShapeAtEdge`.
pub fn update_shape_at_edge(
    level: &mut dyn FeatureLevel,
    shape: &DiscreteShape,
    start_x: i32,
    start_y: i32,
    start_z: i32,
) {
    TREE_SCHEDULED.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => update_shape_at_edge_with(level, shape, start_x, start_y, start_z, &mut guard),
        Err(_) => {
            let mut scheduled = Vec::new();
            update_shape_at_edge_with(level, shape, start_x, start_y, start_z, &mut scheduled);
        }
    });
}

fn update_shape_at_edge_with(
    level: &mut dyn FeatureLevel,
    shape: &DiscreteShape,
    start_x: i32,
    start_y: i32,
    start_z: i32,
    scheduled: &mut Vec<BlockPos>,
) {
    scheduled.clear();
    let mut random = crate::feature::FeatureRng::new(mc_random::WorldgenRandom::new(
        mc_random::RandomSource::create(0),
    ));
    // Vanilla calls `level.setBlock` inside the face loop,
    // so every later face reads the blocks already changed by earlier faces.
    shape.for_all_faces(|direction, x, y, z| {
        let pos = BlockPos::new(start_x + x, start_y + y, start_z + z);
        let neighbor_pos = pos.relative(direction);
        let state = level.get_block_state(pos);
        let neighbor_state = level.get_block_state(neighbor_pos);
        let new_state = if state.is_air() {
            state
        } else {
            let s = update_shape(
                level,
                pos,
                state,
                direction,
                neighbor_pos,
                neighbor_state,
                &mut random,
                scheduled,
            );
            if s != state {
                level.set_block(pos, s, 3 & -2);
            }
            s
        };
        if !neighbor_state.is_air() {
            let new_neighbor_state = update_shape(
                level,
                neighbor_pos,
                neighbor_state,
                direction.opposite(),
                pos,
                new_state,
                &mut random,
                scheduled,
            );
            if new_neighbor_state != neighbor_state {
                level.set_block(neighbor_pos, new_neighbor_state, 3 & -2);
            }
        }
    });
    for pos in scheduled.drain(..) {
        level.schedule_leaf_tick(pos);
    }
}

/// `BlockState.updateShape` (`BlockBehaviour.BlockStateBase.updateShape`).
///
/// The default `Block.updateShape` returns the state unchanged; only the
/// blocks tree decorations place can react, and of those only vines have a
/// state-changing `updateShape` (`LeavesBlock` returns the state and merely
/// schedules a tick). `minecraft:vine`'s
/// `VineBlock.updateShape` is ported below.
#[allow(clippy::too_many_arguments)]
fn update_shape(
    level: &mut dyn FeatureLevel,
    pos: BlockPos,
    state: BlockState,
    direction: Direction,
    neighbor_pos: BlockPos,
    neighbor_state: BlockState,
    random: &mut dyn Rng,
    scheduled: &mut Vec<BlockPos>,
) -> BlockState {
    let _ = random;
    if let Some(updated) = level.live_tree_shape(pos, state, direction, neighbor_pos, neighbor_state) {
        return updated;
    }
    let entry = tree_block_entry(state);
    if entry.is_vine() {
        return vine_update_shape(level, pos, state, direction);
    }
    // `LeavesBlock.updateShape`: `i = getDistanceAt(
    // neighbour) + 1`; a tick is scheduled when `i!= 1` or the leaf's own
    // `distance!= i`. The state is returned unchanged.
    if entry.is_leaves() {
        let i = optional_distance_at(neighbor_state).unwrap_or(7) + 1;
        let own = if entry.own_dist >= 0 { Some(entry.own_dist as i32) } else { None };
        if i != 1 || own != Some(i) {
            scheduled.push(pos);
        }
        return state;
    }
    if let Some(updater) = level.shape_updater() {
        let mut adapter = crate::feature::fossil::StructureFeatureLevel::new(&mut *level, 0);
        return updater.update_shape(&mut adapter, pos, state, direction, neighbor_pos, neighbor_state);
    }
    state
}

/// `VineBlock.updateShape`: a `DOWN` update is
/// `super.updateShape` (`MultifaceBlock.updateShape`),
/// which keeps the state while it has a face (no `DOWN` face exists); any other
/// direction recomputes the faces, and a vine left without a face is air.
fn vine_update_shape(
    level: &dyn FeatureLevel,
    pos: BlockPos,
    state: BlockState,
    direction: Direction,
) -> BlockState {
    if direction == Direction::Down {
        return if vine_has_faces(state) {
            state
        } else {
            crate::feature::blocks::block("minecraft:air")
        };
    }
    let updated = vine_updated_state(level, pos, state);
    if vine_has_faces(updated) {
        updated
    } else {
        crate::feature::blocks::block("minecraft:air")
    }
}

/// `VineBlock.getUpdatedState`: `up` stays only with
/// an acceptable neighbour above; a horizontal face stays when the side supports
/// it or the vine above carries the same face (`canSupportAtFace`).
fn vine_updated_state(level: &dyn FeatureLevel, pos: BlockPos, mut state: BlockState) -> BlockState {
    let above_pos = pos.above(1);
    if state.property("up") == Some("true") {
        let attached = is_acceptable_neighbour(level, above_pos, Direction::Down);
        state = crate::feature::blocks::set_prop(state, "up", if attached { "true" } else { "false" });
    }
    for direction in Direction::PLANE_HORIZONTAL {
        let name = direction.name();
        if state.property(name) == Some("true") {
            let above = level.get_block_state(above_pos);
            let can_support = is_acceptable_neighbour(level, pos.relative(direction), direction)
                || (is_block(above, "minecraft:vine") && above.property(name) == Some("true"));
            state = crate::feature::blocks::set_prop(state, name, if can_support { "true" } else { "false" });
        }
    }
    state
}

/// `VineBlock.countFaces > 0` over `PROPERTY_BY_DIRECTION`.
fn vine_has_faces(state: BlockState) -> bool {
    ["up", "north", "east", "south", "west"]
        .iter()
        .any(|&name| state.property(name) == Some("true"))
}

/// Java `HashMap.hash`: `h = key.hashCode(); h ^= (h >>> 16)` masked by the
/// table size. `Vec3i.hashCode` = `(y + z * 31) * 31 + x`.
fn bucket_of(pos: BlockPos, capacity: usize) -> usize {
    let hash = (pos.y.wrapping_add(pos.z.wrapping_mul(31))).wrapping_mul(31).wrapping_add(pos.x);
    let spread = hash ^ ((hash as u32) >> 16) as i32;
    (spread as usize) & (capacity - 1)
}

/// Java `HashSet<BlockPos>` emulation for `TreeFeature.updateLeaves`'s
/// `toCheck` buckets: the buckets are
/// `Sets.newHashSet()`, so iteration follows `HashMap` table order — bucket
/// index (after `HashMap.hash`) then insertion order inside the chain — and
/// the table doubles whenever `size > capacity * 3/4` (`HashMap.resize`,
/// which re-appends each old chain to its new bucket preserving order).
/// Treeification (`chain >= 8` with `capacity >= 64`) is not modelled; tree
/// leaf sets stay far below it.
///
/// The visit order decides which bucket a leaf is assigned its `distance`
/// from, so this must match Java exactly for the leaf distances to match.
pub struct JavaPosSet {
    capacity: usize,
    threshold: usize,
    buckets: Vec<Vec<BlockPos>>,
    len: usize,
}

impl Default for JavaPosSet {
    fn default() -> Self {
        Self::new()
    }
}

impl JavaPosSet {
    pub fn new() -> Self {
        Self {
            capacity: 16,
            threshold: 12,
            buckets: (0..16).map(|_| Vec::new()).collect(),
            len: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn reset_for_reuse(&mut self) {
        self.capacity = 16;
        self.threshold = 12;
        self.len = 0;
        for b in &mut self.buckets {
            b.clear();
        }
    }

    pub fn add(&mut self, pos: BlockPos) -> bool {
        let bucket = bucket_of(pos, self.capacity);
        if self.buckets[bucket].contains(&pos) {
            return false;
        }
        self.buckets[bucket].push(pos);
        self.len += 1;
        if self.len > self.threshold {
            self.resize();
        }
        true
    }

    /// `iterator().next()` + `iterator().remove()`: the first element in table
    /// order (lowest non-empty bucket, its first chain entry).
    pub fn remove_first(&mut self) -> Option<BlockPos> {
        for bucket in 0..self.capacity {
            if !self.buckets[bucket].is_empty() {
                self.len -= 1;
                return Some(self.buckets[bucket].remove(0));
            }
        }
        None
    }

    fn resize(&mut self) {
        let new_capacity = self.capacity * 2;
        let mut buckets: Vec<Vec<BlockPos>> = (0..new_capacity).map(|_| Vec::new()).collect();
        for chain in std::mem::take(&mut self.buckets) {
            for pos in chain {
                let bucket = bucket_of(pos, new_capacity);
                buckets[bucket].push(pos);
            }
        }
        self.capacity = new_capacity;
        self.threshold = new_capacity - new_capacity / 4;
        self.buckets = buckets;
    }
}

/// `TreeDecorator.Context`'s `logs`/`leaves`/`roots` lists: Java `HashSet`
/// iteration order, then a stable sort by `Y`.
pub fn sorted_by_y(insertion_order: &[BlockPos]) -> Vec<BlockPos> {
    // `TreeDecorator.Context` copies the `HashSet`s into lists (Java set
    // iteration order, `mc_data::javahash`) and then stable-sorts by Y.
    let mut ordered = mc_data::javahash::hash_set_order(insertion_order);
    ordered.sort_by_key(|pos| pos.y);
    ordered
}

#[cfg(test)]
mod vine_shape_tests {
    use super::*;
    use crate::feature::{FluidState, HeightmapType};
    use std::collections::HashMap;

    /// Block states by cell; every cell not written is air.
    #[derive(Default)]
    struct Cells(HashMap<(i32, i32, i32), BlockState>);

    impl FeatureLevel for Cells {
        fn get_block_state(&self, pos: BlockPos) -> BlockState {
            self.0
                .get(&(pos.x, pos.y, pos.z))
                .copied()
                .unwrap_or_else(|| crate::feature::blocks::block("minecraft:air"))
        }
        fn get_fluid_state(&self, _pos: BlockPos) -> FluidState {
            unreachable!("vine updates read no fluid state")
        }
        fn set_block(&mut self, pos: BlockPos, state: BlockState, _flags: i32) -> bool {
            self.0.insert((pos.x, pos.y, pos.z), state);
            true
        }
        fn ensure_can_write(&self, _pos: BlockPos) -> bool {
            true
        }
        fn get_height(&mut self, _map: HeightmapType, _x: i32, _z: i32) -> i32 {
            unreachable!("vine updates read no heightmap")
        }
        fn min_y(&self) -> i32 {
            -64
        }
        fn height(&self) -> i32 {
            384
        }
        fn mark_pos_for_post_processing(&mut self, _pos: BlockPos) {}
        fn get_biome(&self, _pos: BlockPos) -> u16 {
            unreachable!("vine updates read no biome")
        }
    }

    fn stone() -> BlockState {
        crate::feature::blocks::block("minecraft:stone")
    }

    #[test]
    fn adjacent_leaves_keep_the_shortest_path_to_parallel_logs() {
        let mut level = Cells::default();
        let logs = [BlockPos::new(0, 64, 0), BlockPos::new(1, 64, 0)];
        let leaf = crate::feature::blocks::block("minecraft:mangrove_leaves");
        for x in 0..=1 {
            level.0.insert((x, 64, 0), crate::feature::blocks::block("minecraft:mangrove_log"));
            level.0.insert((x, 65, 0), leaf);
            level.0.insert((x, 66, 0), leaf);
        }
        let bounds = BoundingBox { min: logs[0], max: BlockPos::new(1, 66, 0) };
        update_leaves(&mut level, &bounds, &logs, &[], &[]);
        for x in 0..=1 {
            assert_eq!(level.0[&(x, 65, 0)].property("distance"), Some("1"));
            assert_eq!(level.0[&(x, 66, 0)].property("distance"), Some("2"));
        }
    }

    fn vine(faces: &[&str]) -> BlockState {
        faces.iter().fold(crate::feature::blocks::block("minecraft:vine"), |state, face| {
            crate::feature::blocks::set_prop(state, face, "true")
        })
    }

    /// `VineBlock.updateShape` with a `DOWN` neighbour keeps
    /// a vine whose north face is still supported, although the cell below is air.
    #[test]
    fn down_update_keeps_a_supported_vine_over_air() {
        let pos = BlockPos::new(0, 64, 0);
        let mut level = Cells::default();
        level.0.insert((0, 64, -1), stone());
        let state = vine(&["north"]);
        level.0.insert((0, 64, 0), state);
        assert_eq!(vine_update_shape(&level, pos, state, Direction::Down), state);
    }

    /// A side update recomputes the faces: an east face with no support and no vine
    /// above is dropped, and the vine is air once no face is left.
    #[test]
    fn side_update_drops_the_unsupported_face_and_then_the_vine() {
        let pos = BlockPos::new(0, 64, 0);
        let mut level = Cells::default();
        let state = vine(&["east"]);
        level.0.insert((0, 64, 0), state);
        assert!(vine_update_shape(&level, pos, state, Direction::North).is_air());
    }

    /// A side update keeps the supported face and drops the unsupported one.
    #[test]
    fn side_update_keeps_the_supported_face() {
        let pos = BlockPos::new(0, 64, 0);
        let mut level = Cells::default();
        // The east face is supported by the stone east of the vine, whose west face is full.
        level.0.insert((1, 64, 0), stone());
        let state = vine(&["east", "north"]);
        level.0.insert((0, 64, 0), state);
        assert_eq!(vine_update_shape(&level, pos, state, Direction::North), vine(&["east"]));
    }
}
