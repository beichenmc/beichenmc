//! Live feature placement — `ConfiguredFeature.place` on the running
//! `ServerLevel`, the exact call shape vanilla uses for bone meal and
//! growth: `TreeGrower.growTree`, `BonemealableFeaturePlacerBlock`,
//! `GrassBlock`, `MushroomBlock`, `NetherFungusBlock` and `NyliumBlock`
//! all pass the live level as their `WorldGenLevel`
//! (`ServerLevel implements WorldGenLevel`), so the writes run the plain
//! `Level.setBlock` pipeline with the vanilla update flags — not
//! `WorldGenRegion.setBlock` (the proto-chunk path,
//! `crates/worldgen/src/feature/region.rs`).
//!
//! Cost model: one placement tree per bone-meal use or growth event (the
//! `ConfiguredFeature.place` call at that moment); nothing in this module
//! runs per tick — random ticks only reach it through
//! `SaplingBlock.randomTick`'s 1/7 roll (`SaplingBlock`).
//!
//! Vanilla anchors (26.2 reference, `vanilla-reference`):
//! - `world/level/levelgen/feature/ConfiguredFeature` —
//!   `place(WorldGenLevel, ChunkGenerator, RandomSource, BlockPos)`.
//! - `world/level/levelgen/feature/Feature` — the
//!   `ensureCanWrite` guard.
//! - `world/level/block/grower/TreeGrower` — grower table + `growTree`.
//! - `world/level/block/{GrassBlock,MushroomBlock,NetherFungusBlock,
//!   NyliumBlock,AzaleaBlock,BonemealableFeaturePlacerBlock} Java` — the
//!   `performBonemeal` bodies wired in `gameplay::bonemeal`.

use std::sync::Arc;

use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, ChunkPos};
use mc_random::RandomSource;
use mc_worldgen::feature::blocks::{fluid_state_of, FluidState, HeightmapType};
use mc_worldgen::feature::config::ConfiguredFeature;
use mc_worldgen::feature::registry::FeatureRegistry;
use mc_worldgen::feature::{FeatureLevel, Rng, WorldgenContext};
use mc_worldgen::worldgen_data::WorldgenData;

use beichen_world::LevelAccess;
use crate::level_ctx::LevelCtx;

// ---------------------------------------------------------------------------
// `WorldGenLevel` over the live level
// ---------------------------------------------------------------------------

/// The live `WorldGenLevel` — `ServerLevel implements WorldGenLevel`, so
/// `ConfiguredFeature.place` on the live level is `Level.setBlock`
/// (`Level`) over the resident chunks of [`LevelCtx`]. The
/// proto-chunk-only member `add_entity` keeps its default; `block_entity_nbt_mut` serves
/// `ServerLevel.getBlockEntity` for the features that edit a placed block's entity in place
/// (`BeehiveDecorator` stores a grown bee tree's occupants, `BeehiveDecorator`).
pub struct LiveLevel<'a, L: LevelAccess> {
    ctx: &'a mut L,
    /// The block entity a feature is editing: written back to the chunk on the next edit of another cell and
    /// when the level is dropped.
    editing: Option<(BlockPos, mc_nbt::Compound)>,
}

impl<'a, L: LevelAccess> LiveLevel<'a, L> {
    pub fn new(ctx: &'a mut L) -> Self {
        LiveLevel { ctx, editing: None }
    }

    /// Write the staged block entity back (`LevelChunk.setBlockEntity`) and, for a beehive, reload its live
    /// store from the stored compound (`BeehiveBlockEntity.loadAdditional`).
    ///
    /// Skipped when the cell no longer holds the block entity type the edit was staged for (a later
    /// `set_block` replaced the block and `LevelCtx::set_block` already dropped its entity; writing the stale
    /// compound would resurrect a ghost). Every other write or BE read on this level flushes first (or reads the
    /// staged copy), so no stale clone ever overwrites a newer write.
    fn commit_editing(&mut self) {
        let Some((pos, tag)) = self.editing.take() else { return };
        let block = self.ctx.world().block_state(pos).block();
        if block.block_entity_type().is_none() || tag.get_str("id") != block.block_entity_type() {
            return;
        }
        let hive = matches!(block.name(), "minecraft:beehive" | "minecraft:bee_nest");
        let world = self.ctx.world_mut();
        world.set_block_entity(pos, tag);
        if hive {
            world.remove_beehive(pos);
            world.ensure_beehive(pos);
        }
    }
}

impl<L: LevelAccess> Drop for LiveLevel<'_, L> {
    /// The final flush of a staged edit. Not run while unwinding: a panicking feature must not write a
    /// half-built block entity into the world.
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.commit_editing();
        }
    }
}

/// The live `LevelChunk` tracks the four `keepAfterWorldgen` heightmaps
/// (`HeightmapKind`); the `_WG` twins share their predicate and are served
/// by the same map (a live `LevelChunk` would prime them on demand from
/// the same blocks).
fn live_heightmap(map: HeightmapType) -> mc_world::HeightmapKind {
    match map {
        HeightmapType::WorldSurface | HeightmapType::WorldSurfaceWg => {
            mc_world::HeightmapKind::WorldSurface
        }
        HeightmapType::OceanFloor | HeightmapType::OceanFloorWg => {
            mc_world::HeightmapKind::OceanFloor
        }
        HeightmapType::MotionBlocking => mc_world::HeightmapKind::MotionBlocking,
        HeightmapType::MotionBlockingNoLeaves => mc_world::HeightmapKind::MotionBlockingNoLeaves,
    }
}

impl<L: LevelAccess> FeatureLevel for LiveLevel<'_, L> {
    fn live_tree_shape(
        &mut self,
        pos: BlockPos,
        state: BlockState,
        direction: mc_worldgen::feature::Direction,
        neighbor_pos: BlockPos,
        neighbor: BlockState,
    ) -> Option<BlockState> {
        Some(beichen_world::blocks::update_shape(
            self.ctx, pos, state, direction.data3d(), neighbor_pos, neighbor,
        ))
    }

    /// `ServerLevel.getBlockEntity(pos)` for an in-place edit: the cell's stored compound, or the
    /// `newBlockEntity` skeleton (`id`/`x`/`y`/`z`) for a placed block whose type owns one; `None` for a block
    /// without a block entity. The edit is written back by [`LiveLevel::commit_editing`].
    fn block_entity_nbt_mut(&mut self, pos: BlockPos) -> Option<&mut mc_nbt::Compound> {
        if self.editing.as_ref().is_some_and(|(at, _)| *at != pos) {
            self.commit_editing();
        }
        if self.editing.is_none() {
            let id = self.ctx.world().block_state(pos).block().block_entity_type()?;
            // Seeded from the live block entity (`live_block_entity` projects the runtime stores — an existing hive
            // or furnace — over the stored compound), not the last persisted snapshot.
            let tag = self.ctx.world().live_block_entity(pos).map(|be| be.into_owned()).unwrap_or_else(|| {
                let mut tag = mc_nbt::Compound::new();
                tag.insert("id", mc_nbt::Tag::String(id.to_string()));
                tag.insert("x", mc_nbt::Tag::Int(pos.x));
                tag.insert("y", mc_nbt::Tag::Int(pos.y));
                tag.insert("z", mc_nbt::Tag::Int(pos.z));
                tag
            });
            self.editing = Some((pos, tag));
        }
        self.editing.as_mut().map(|(_, tag)| tag)
    }

    /// `Level.getBlockState` — air outside the build height or off a
    /// resident chunk (the `World` read; the live level never serves a
    /// half-loaded chunk to a growth event).
    fn get_block_state(&self, pos: BlockPos) -> BlockState {
        self.ctx.get_block(pos)
    }

    /// `LevelReader.getFluidState` — the fluid of the cell's state.
    fn get_fluid_state(&self, pos: BlockPos) -> FluidState {
        fluid_state_of(self.get_block_state(pos))
    }

    /// `Level.setBlock` (`Level`) with the caller's update
    /// flags. Feature placement uses `Block.UPDATE_ALL` (3) through
    /// `Feature.setBlock` (`Feature`);
    /// `TreeGrower`'s sapling swaps use `Block.UPDATE_NONE` (260,
    /// `Block` — no client/neighbor updates, shape updates on)
    /// and `MushroomBlock.randomTick` flag 2 (`UPDATE_CLIENTS`).
    #[track_caller]
    fn set_block(&mut self, pos: BlockPos, state: BlockState, flags: i32) -> bool {
        self.commit_editing();
        if !self.ensure_can_write(pos) {
            return false;
        }
        self.ctx.set_block(pos, state, flags as u32).is_some()
    }

    /// `WorldGenLevel.ensureCanWrite` (`WorldGenLevel`): the
    /// live `ServerLevel` serves the default `true` — its bounds live in
    /// `Level.setBlock`'s `isInValidBounds` (`Level`):
    /// build height plus `ChunkPos.isValid` (±1,875,000 chunks,
    /// `ChunkPos`). The test is applied here so `Feature.place`'s
    /// guard (`Feature`) bails out on a far/out-of-height origin
    /// like `WorldGenRegion.ensureCanWrite` (`WorldGenRegion`)
    /// does for chunks outside the write zone — the growth callers treat
    /// `false` as a failed placement and restore the block (e.g.
    /// `TreeGrower`).
    fn ensure_can_write(&self, pos: BlockPos) -> bool {
        pos.y >= self.ctx.min_y()
            && pos.y < self.ctx.max_y()
            && (pos.x >> 4).abs() < 1_875_000
            && (pos.z >> 4).abs() < 1_875_000
    }

    /// `Level.getHeight` (`Level`):
    /// `chunk.getHeight(type, x & 15, z & 15) + 1` on a resident chunk
    /// (`ChunkAccess.getHeight` = `getFirstAvailable - 1`,
    /// `ChunkAccess`), `getMinY()` without one and
    /// `getSeaLevel() + 1` outside the horizontal bounds.
    fn get_height(&mut self, map: HeightmapType, x: i32, z: i32) -> i32 {
        self.get_height_readonly(map, x, z)
    }

    fn get_height_readonly(&self, map: HeightmapType, x: i32, z: i32) -> i32 {
        if x < -30_000_000 || z < -30_000_000 || x >= 30_000_000 || z >= 30_000_000 {
            return self.ctx.dimension_spec().sea_level + 1;
        }
        let Some(lc) = self.ctx.world().chunk(ChunkPos::new(x >> 4, z >> 4)) else {
            return self.ctx.min_y();
        };
        let kind = live_heightmap(map);
        let index = mc_world::HEIGHTMAP_KINDS
            .iter()
            .position(|k| *k == kind)
            .expect("tracked heightmap kind");
        lc.chunk.heightmaps[index].first_available((x & 15) as usize, (z & 15) as usize)
    }

    /// `LevelHeightAccessor.getMinY`.
    fn min_y(&self) -> i32 {
        self.ctx.min_y()
    }

    /// `LevelHeightAccessor.getHeight()` — `getMaxY() - getMinY() + 1` with
    /// the inclusive `getMaxY()` (`LevelHeightAccessor`); the
    /// `LevelAccess::max_y` ceiling is exclusive, so the span is the plain
    /// difference.
    fn height(&self) -> i32 {
        self.ctx.max_y() - self.ctx.min_y()
    }

    /// `Feature.markAboveForPostProcessing` (`Feature`) posts
    /// `ChunkAccess.markPosForPostProcessing` (`ChunkAccess`),
    /// drained by `LevelChunk.postProcessGeneration` only when the chunk
    /// becomes ticking (`ChunkMap.prepareTickingChunk`,
    /// `ChunkMap`). A mark made by a live growth event on an
    /// already-ticking chunk therefore never runs in vanilla either — the
    /// live adapter drops it.
    fn mark_pos_for_post_processing(&mut self, pos: BlockPos) {
        let _ = pos;
    }

    /// `Level.getBiome` — the chunk's quart-palette biome
    /// (`ChunkAccess.getNoiseBiome`, `ChunkAccess`); the
    /// `BiomeManager` 3×3×3 zoom is not ported (same documented divergence
    /// as `gameplay::spawning::biome_at`), which only matters within ~4
    /// blocks of a biome border.
    fn get_biome(&self, pos: BlockPos) -> u16 {
        biome_at(self.ctx, pos)
    }

    /// `LevelReader.getBlockEntity(pos)` — the compound the live level holds
    /// at `pos` (the gate `StructureTemplate.placeInWorld` reads,
    /// ).
    fn block_entity_nbt(&self, pos: BlockPos) -> Option<mc_nbt::Compound> {
        if let Some((at, staged)) = &self.editing {
            if *at == pos {
                return Some(staged.clone());
            }
        }
        self.ctx.world().live_block_entity(pos).map(|be| be.into_owned())
    }

    /// `newBlockEntity` for a placed block whose type owns one: the skeleton
    /// (`id`/`x`/`y`/`z`) vanilla's `BlockEntity.saveWithId` writes.
    fn new_block_entity_nbt(&self, pos: BlockPos) -> Option<mc_nbt::Compound> {
        let name = self.ctx.world().block_state(pos).block().name();
        block_entity_id(name).map(|id| {
            let mut tag = mc_nbt::Compound::new();
            tag.insert("id", mc_nbt::Tag::String(id.to_string()));
            tag.insert("x", mc_nbt::Tag::Int(pos.x));
            tag.insert("y", mc_nbt::Tag::Int(pos.y));
            tag.insert("z", mc_nbt::Tag::Int(pos.z));
            tag
        })
    }

    /// `BlockEntity.loadWithComponents(nbt)` (`StructureTemplate`)
    /// — the template's BE fields merged over the live one, keeping the cell's
    /// `id`/`x`/`y`/`z`.
    fn merge_block_entity_nbt(&mut self, pos: BlockPos, nbt: &mc_nbt::Compound) {
        self.commit_editing();
        let mut merged = self
            .ctx
            .world()
            .live_block_entity(pos)
            .map(|be| be.into_owned())
            .unwrap_or_else(mc_nbt::Compound::new);
        for (key, value) in nbt.iter() {
            merged.insert(key, value.clone());
        }
        self.ctx.world_mut().set_block_entity(pos, merged);
    }

    /// `RandomizableContainer.setLootTable(ResourceKey, seed)` — the chest a
    /// template places carries its pending table and seed
    /// (`StructurePiece.createChest`, `StructurePiece`).
    /// `StructureTemplate.placeInWorld` reaches this through
    /// `StructureFeatureLevel::set_loot_block_entity`
    /// (`feature/fossil.rs`), which used to drop the pair: `/place template`
    /// of an ancient-city or dungeon template then produced empty chests.
    fn set_loot_block_entity(&mut self, pos: BlockPos, loot_table: &str, seed: i64) {
        self.commit_editing();
        let world = self.ctx.world_mut();
        let mut tag = world.block_entity(pos).cloned().unwrap_or_else(|| {
            let mut tag = mc_nbt::Compound::new();
            let name = world.block_state(pos).block().name();
            if let Some(id) = block_entity_id(name) {
                tag.insert("id", mc_nbt::Tag::String(id.to_string()));
            }
            tag.insert("x", mc_nbt::Tag::Int(pos.x));
            tag.insert("y", mc_nbt::Tag::Int(pos.y));
            tag.insert("z", mc_nbt::Tag::Int(pos.z));
            tag
        });
        tag.insert("LootTable", mc_nbt::Tag::String(loot_table.to_string()));
        tag.insert("LootTableSeed", mc_nbt::Tag::Long(seed));
        world.set_block_entity(pos, tag);
    }
}

/// The `BlockEntity` id a placed container needs (`RandomizableContainer`
/// subclasses: `minecraft:chest`, `minecraft:barrel`,
/// `minecraft:shulker_box`, the trapped/copper chests).
fn block_entity_id(block: &str) -> Option<&'static str> {
    Some(match block {
        "minecraft:chest" | "minecraft:trapped_chest" => "minecraft:chest",
        "minecraft:barrel" => "minecraft:barrel",
        "minecraft:dispenser" => "minecraft:dispenser",
        "minecraft:dropper" => "minecraft:dropper",
        "minecraft:hopper" => "minecraft:hopper",
        "minecraft:crafter" => "minecraft:crafter",
        "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => "minecraft:furnace",
        _ if beichen_world::shulker::is_shulker_box(block) => "minecraft:shulker_box",
        _ => return None,
    })
}

/// The stored biome of a live block position (MC 26.4 16×16×16 biome storage).
fn biome_at(ctx: &impl LevelAccess, pos: BlockPos) -> u16 {
    ctx.world()
        .biome_at(pos)
        .unwrap_or_else(|| mc_data::synced::biome_id("minecraft:plains").expect("plains biome"))
}

/// `Level.random` as the feature `Rng`: the level's `RandomSource.create()`
/// (`LegacyRandomSource`, `RandomSource`) lives on `WorldTicks`;
/// it is copied out (`Copy`, the documented split-borrow) so the features
/// can draw while the level stays borrowed, then written back so one
/// stream spans every event exactly like the single `Level.random`
/// instance (bone-meal success rolls and growth draws share it).
fn with_level_random<L: LevelAccess, R>(
    ctx: &mut L,
    f: impl FnOnce(&mut L, &mut RandomSource) -> R,
) -> R {
    let mut random = RandomSource::Legacy(ctx.world_ticks_mut().random);
    let out = f(ctx, &mut random);
    if let RandomSource::Legacy(r) = random {
        ctx.world_ticks_mut().random = r;
    }
    out
}

/// `FluidState.createLegacyBlock` (`Level.removeBlock`,
/// `Level`; `TreeGrower`): the water block when the
/// cell is water, else air.
fn fluid_legacy_block(ctx: &impl LevelAccess, pos: BlockPos) -> BlockState {
    if fluid_state_of(ctx.get_block(pos)).is_water() {
        mc_data::block::Block::from_name("minecraft:water")
            .map(|b| b.default_state())
            .unwrap_or(BlockState::AIR)
    } else {
        BlockState::AIR
    }
}

/// `LevelHeightAccessor.isInsideBuildHeight` (`LevelHeightAccessor`)
/// over the `LevelAccess` bounds (inclusive `getMaxY()` = exclusive `max_y`
/// minus one).
fn inside_build_height(ctx: &crate::level_ctx::LevelCtx<'_>, pos: BlockPos) -> bool {
    pos.y >= ctx.min_y() && pos.y < ctx.max_y()
}

// ---------------------------------------------------------------------------
// `TreeGrower` (`TreeGrower`)
// ---------------------------------------------------------------------------

/// `TreeGrower`'s tree tables (`TreeGrower`): the feature registry
/// ids behind `TreeFeatures.*`, keyed by the sapling block (`Blocks`
/// binds one grower per sapling). Each table is a `(feature id, weight)`
/// `WeightedList`; an empty slice is `WeightedList.of()`.
struct TreeGrower {
    block: &'static str,
    trees: &'static [(&'static str, i32)],
    mega_trees: &'static [(&'static str, i32)],
    flower_trees: &'static [(&'static str, i32)],
    /// `shortestTreeType` (`TreeGrower`).
    shortest_tree: Option<&'static str>,
}

/// `TreeGrower.OAK` (`TreeGrower`).
static OAK: TreeGrower = TreeGrower {
    block: "minecraft:oak_sapling",
    trees: &[("minecraft:oak", 9), ("minecraft:fancy_oak", 1)],
    mega_trees: &[],
    flower_trees: &[("minecraft:oak_bees_005", 9), ("minecraft:fancy_oak_bees_005", 1)],
    shortest_tree: Some("minecraft:oak"),
};

/// `TreeGrower.SPRUCE` (`TreeGrower`).
static SPRUCE: TreeGrower = TreeGrower {
    block: "minecraft:spruce_sapling",
    trees: &[("minecraft:spruce", 1)],
    mega_trees: &[("minecraft:mega_spruce", 1), ("minecraft:mega_pine", 1)],
    flower_trees: &[],
    shortest_tree: Some("minecraft:spruce"),
};

/// `TreeGrower.MANGROVE` (`TreeGrower`). The block is the
/// propagule (`MangrovePropaguleBlock`), which grows through this grower.
static MANGROVE: TreeGrower = TreeGrower {
    block: "minecraft:mangrove_propagule",
    trees: &[("minecraft:mangrove", 15), ("minecraft:tall_mangrove", 85)],
    mega_trees: &[],
    flower_trees: &[],
    shortest_tree: Some("minecraft:mangrove"),
};

/// `TreeGrower.AZALEA` (`TreeGrower`) — the `AzaleaBlock` grower.
static AZALEA: TreeGrower = TreeGrower {
    block: "minecraft:azalea",
    trees: &[("minecraft:azalea_tree", 1)],
    mega_trees: &[],
    flower_trees: &[],
    shortest_tree: Some("minecraft:azalea_tree"),
};

/// `TreeGrower.BIRCH` (`TreeGrower`).
static BIRCH: TreeGrower = TreeGrower {
    block: "minecraft:birch_sapling",
    trees: &[("minecraft:birch", 1)],
    mega_trees: &[],
    flower_trees: &[("minecraft:birch_bees_005", 1)],
    shortest_tree: Some("minecraft:birch"),
};

/// `TreeGrower.JUNGLE` (`TreeGrower`).
static JUNGLE: TreeGrower = TreeGrower {
    block: "minecraft:jungle_sapling",
    trees: &[("minecraft:jungle_tree_no_vine", 1)],
    mega_trees: &[("minecraft:mega_jungle_tree", 1)],
    flower_trees: &[],
    shortest_tree: Some("minecraft:jungle_tree_no_vine"),
};

/// `TreeGrower.ACACIA` (`TreeGrower`).
static ACACIA: TreeGrower = TreeGrower {
    block: "minecraft:acacia_sapling",
    trees: &[("minecraft:acacia", 1)],
    mega_trees: &[],
    flower_trees: &[],
    shortest_tree: Some("minecraft:acacia"),
};

/// `TreeGrower.CHERRY` (`TreeGrower`).
static CHERRY: TreeGrower = TreeGrower {
    block: "minecraft:cherry_sapling",
    trees: &[("minecraft:cherry", 1)],
    mega_trees: &[],
    flower_trees: &[("minecraft:cherry_bees_005", 1)],
    shortest_tree: Some("minecraft:cherry"),
};

/// `TreeGrower.DARK_OAK` (`TreeGrower`) — mega-only, no shortest tree.
static DARK_OAK: TreeGrower = TreeGrower {
    block: "minecraft:dark_oak_sapling",
    trees: &[],
    mega_trees: &[("minecraft:dark_oak", 1)],
    flower_trees: &[],
    shortest_tree: None,
};

/// `TreeGrower.PALE_OAK` (`TreeGrower`) — mega-only, no shortest tree.
static PALE_OAK: TreeGrower = TreeGrower {
    block: "minecraft:pale_oak_sapling",
    trees: &[],
    mega_trees: &[("minecraft:pale_oak_bonemeal", 1)],
    flower_trees: &[],
    shortest_tree: None,
};

/// `TreeGrower.POPLAR` (`TreeGrower`).
static POPLAR: TreeGrower = TreeGrower {
    block: "minecraft:poplar_sapling",
    trees: &[
        ("minecraft:red_poplar", 1),
        ("minecraft:orange_poplar", 1),
        ("minecraft:yellow_poplar", 1),
    ],
    mega_trees: &[],
    flower_trees: &[],
    shortest_tree: Some("minecraft:red_poplar"),
};

/// The `GROWERS` map (`TreeGrower`) by sapling block name.
fn grower_for(block_name: &str) -> Option<&'static TreeGrower> {
    [
        &OAK, &SPRUCE, &MANGROVE, &AZALEA, &BIRCH, &JUNGLE, &ACACIA, &CHERRY, &DARK_OAK, &PALE_OAK,
        &POPLAR,
    ]
    .into_iter()
    .find(|g| g.block == block_name)
}

/// `WeightedList.getRandom` (`WeightedList`): an empty list
/// returns `None` with no draw; otherwise one `nextInt(totalWeight)` picks
/// the entry whose cumulative weight covers it (`Compact.get`,
/// `WeightedList`; `Flat.get` maps the same ranges,
/// ).
fn weighted_pick(
    random: &mut dyn Rng,
    table: &'static [(&'static str, i32)],
) -> Option<&'static str> {
    let total: i32 = table.iter().map(|&(_, w)| w).sum();
    if total == 0 {
        return None;
    }
    let mut selection = random.next_int_bound(total);
    for &(id, weight) in table {
        selection -= weight;
        if selection < 0 {
            return Some(id);
        }
    }
    None
}

impl TreeGrower {
    /// `getConfiguredMegaFeature` (`TreeGrower`).
    fn mega_feature(&self, random: &mut dyn Rng) -> Option<&'static str> {
        weighted_pick(random, self.mega_trees)
    }

    /// `getConfiguredFeature` (`TreeGrower`): the flower table
    /// when the sapling has flowers nearby and the grower has one.
    fn feature(&self, random: &mut dyn Rng, has_flowers: bool) -> Option<&'static str> {
        if has_flowers && !self.flower_trees.is_empty() {
            weighted_pick(random, self.flower_trees)
        } else {
            weighted_pick(random, self.trees)
        }
    }

    /// `getMinimumHeight` (`TreeGrower`): the shortest tree's
    /// `TreeFeature` trunk base height, `0` when there is none.
    fn minimum_height(&self, registry: &FeatureRegistry) -> i32 {
        let Some(key) = self.shortest_tree else {
            return 0;
        };
        match registry.configured_by_id(key) {
            Some(ConfiguredFeature::Tree(config)) => config.trunk_placer.base_height,
            _ => 0,
        }
    }
}

/// `TreeGrower.findTwoByTwoSaplingPos` (`TreeGrower`): the first
/// `(dx, dz)` in `{0, -1}²` order whose 2×2 footprint is all `state`'s block
/// (`isTwoByTwoSapling`, `TreeGrower`). The four cells' states
/// are captured for the restore.
fn find_two_by_two(
    state: BlockState,
    ctx: &impl LevelAccess,
    pos: BlockPos,
) -> Option<(i32, i32, [(BlockPos, BlockState); 4])> {
    let block = state.block();
    for dx in [0, -1] {
        for dz in [0, -1] {
            let cells = [(dx, dz), (dx + 1, dz), (dx, dz + 1), (dx + 1, dz + 1)].map(|(ox, oz)| {
                let p = offset(pos, ox, oz);
                (p, ctx.get_block(p))
            });
            if cells.iter().all(|(_, s)| s.block() == block) {
                return Some((dx, dz, cells));
            }
        }
    }
    None
}

/// `TreeGrower.hasFlowers` (`TreeGrower`): any
/// `BlockTags.FLOWERS` state in the 5×3×5 box around the sapling.
fn has_flowers(ctx: &impl LevelAccess, pos: BlockPos) -> bool {
    for y in -1..=1 {
        for z in -2..=2 {
            for x in -2..=2 {
                let state = ctx.get_block(BlockPos::new(pos.x + x, pos.y + y, pos.z + z));
                if state.block().is_in_tag("minecraft:flowers") {
                    return true;
                }
            }
        }
    }
    false
}

/// `SaplingBlock.advanceTree`'s `TreeGrower.growTree` arm
/// (`SaplingBlock`) — the `LevelAccess::grow_tree` host hook.
pub fn grow_tree(ctx: &mut LevelCtx<'_>, pos: BlockPos, state: BlockState) -> bool {
    let data = ctx.level().worldgen_data.clone();
    let worldgen = ctx.level().worldgen.clone();
    grow_tree_in(ctx, pos, state, &worldgen, data.feature_registry())
}

/// Run growth through the supplied level's own writes, drops, ticks and RNG.
pub fn grow_tree_in(
    ctx: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    worldgen: &WorldgenContext,
    registry: &FeatureRegistry,
) -> bool {
    let Some(grower) = grower_for(state.block().name()) else { return false };
    grow_tree_with(ctx, grower, pos, state, worldgen, registry)
}

/// `AzaleaBlock.performBonemeal` (`AzaleaBlock`):
/// `TreeGrower.AZALEA.growTree(level, generator, pos, state, random)`.
pub fn azalea_bonemeal(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, state: BlockState) -> bool {
    let data = ctx.level().worldgen_data.clone();
    let worldgen = ctx.level().worldgen.clone();
    grow_tree_with(ctx, &AZALEA, pos, state, &worldgen, data.feature_registry())
}

/// `TreeGrower.removeSapling` (`TreeGrower`): the cell's fluid
/// legacy block at flag 818, which queues the client update and skips the
/// neighbour update.
fn remove_sapling(ctx: &mut impl LevelAccess, pos: BlockPos) {
    let empty = fluid_legacy_block(ctx, pos);
    ctx.set_block(pos, empty, 818);
}

/// `TreeGrower.growTree` (`TreeGrower`): the 2×2 mega path
/// (`findTwoByTwoSaplingPos`, the four saplings removed with `removeSapling`
/// and restored with flag 260 on a declined placement), then the
/// single-sapling path (`removeSapling`, placement, and a flag-260 restore
/// on a declined placement).
fn grow_tree_with<L: LevelAccess>(
    ctx: &mut L,
    grower: &TreeGrower,
    pos: BlockPos,
    state: BlockState,
    worldgen: &WorldgenContext,
    registry: &FeatureRegistry,
) -> bool {
    // Restore only after committing the feature's draws. Restoring a sapling
    // can break unsupported neighbors, whose drops draw from the same stream.
    let place = |ctx: &mut L, feature: &ConfiguredFeature, origin, cells: &[(BlockPos, BlockState)]| {
        for &(p, _) in cells {
            remove_sapling(ctx, p);
        }
        let grew = with_level_random(ctx, |ctx, random| {
            feature.place_configured(&mut LiveLevel::new(ctx), worldgen, registry, random, origin)
        });
        if !grew {
            for &(p, saved) in cells {
                ctx.set_block(p, saved, 260);
            }
        }
        grew
    };
    let mega = with_level_random(ctx, |_, random| grower.mega_feature(random));
    if let Some(feature) = mega.and_then(|key| registry.configured_by_id(key))
        && let Some((dx, dz, cells)) = find_two_by_two(state, ctx, pos)
    {
        return place(ctx, feature, offset(pos, dx, dz), &cells);
    }
    let flowers = has_flowers(ctx, pos);
    let single = with_level_random(ctx, |_, random| grower.feature(random, flowers));
    let Some(feature) = single.and_then(|key| registry.configured_by_id(key)) else {
        return false;
    };
    place(ctx, feature, pos, &[(pos, state)])
}

fn offset(pos: BlockPos, dx: i32, dz: i32) -> BlockPos {
    BlockPos::new(pos.x + dx, pos.y, pos.z + dz)
}

/// `SaplingBlock.isValidBonemealTarget`'s `getMinimumHeight` input
/// (`SaplingBlock`): the grower's primary trunk base height.
pub fn sapling_min_height(ctx: &mut crate::level_ctx::LevelCtx<'_>, state: BlockState) -> i32 {
    let registry = ctx.level().worldgen_data.feature_registry();
    grower_for(state.block().name())
        .map(|g| g.minimum_height(registry))
        .unwrap_or(0)
}

/// `TreeGrower.canGrow` (`TreeGrower`), reached through
/// `SaplingBlock.isValidBonemealTarget` (`SaplingBlock`). Both
/// feature tables draw from the level random, the single table first, even
/// when only the mega result is used. A grower with a mega tree but no
/// single tree needs a 2×2 footprint; every other grower can grow.
pub fn sapling_can_grow(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, state: BlockState) -> bool {
    let Some(grower) = grower_for(state.block().name()) else {
        return true;
    };
    with_level_random(ctx, |ctx, random| {
        let has_flowers = has_flowers(ctx, pos);
        let feature = grower.feature(random, has_flowers);
        let mega = grower.mega_feature(random);
        match (feature, mega) {
            (None, Some(_)) => find_two_by_two(state, ctx, pos).is_some(),
            _ => true,
        }
    })
}

/// `AzaleaBlock.isValidBonemealTarget`'s `getMinimumHeight` input
/// (`AzaleaBlock`).
pub fn azalea_min_height(ctx: &mut crate::level_ctx::LevelCtx<'_>) -> i32 {
    AZALEA.minimum_height(ctx.level().worldgen_data.feature_registry())
}

// ---------------------------------------------------------------------------
// `MushroomBlock.growMushroom` (`MushroomBlock`)
// ---------------------------------------------------------------------------

/// `MushroomBlock.growMushroom` (`MushroomBlock`): the block's
/// huge-mushroom configured feature (`Blocks` bind
/// `huge_brown_mushroom`/`huge_red_mushroom`) after a `removeBlock(pos,
/// false)` swap; the mushroom state is restored (`setBlock(pos, state, 3)`)
/// when the feature declines.
pub fn grow_mushroom(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, state: BlockState) -> bool {
    let id = if state.block().name() == "minecraft:brown_mushroom" {
        "minecraft:huge_brown_mushroom"
    } else {
        "minecraft:huge_red_mushroom"
    };
    with_level_random(ctx, |ctx, random| {
        let data: Arc<WorldgenData> = ctx.level().worldgen_data.clone();
        let worldgen: WorldgenContext = ctx.level().worldgen.clone();
        let registry = data.feature_registry();
        let Some(feature) = registry.configured_by_id(id) else {
            return false;
        };
        let empty = fluid_legacy_block(ctx, pos);
        ctx.set_block(pos, empty, 3);
        let mut live = LiveLevel::new(ctx);
        if feature.place_configured(&mut live, &worldgen, registry, random, pos) {
            return true;
        }
        live.ctx.set_block(pos, state, 3);
        false
    })
}

/// `MushroomBlock.isValidBonemealTarget` (`MushroomBlock`):
/// `4 + config.foliageRadius()` headroom when the block's feature is an
/// `AbstractHugeMushroomFeature` (`isInsideBuildHeight(pos.above(min))`),
/// `None` (never a target) when it is not.
pub fn mushroom_min_height(ctx: &mut crate::level_ctx::LevelCtx<'_>, state: BlockState) -> Option<i32> {
    let id = if state.block().name() == "minecraft:brown_mushroom" {
        "minecraft:huge_brown_mushroom"
    } else {
        "minecraft:huge_red_mushroom"
    };
    let registry = ctx.level().worldgen_data.feature_registry();
    match registry.configured_by_id(id) {
        Some(ConfiguredFeature::HugeRedMushroom(config))
        | Some(ConfiguredFeature::HugeBrownMushroom(config)) => Some(4 + config.foliage_radius),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// `BonemealableFeaturePlacerBlock` / `NetherFungusBlock` / `NyliumBlock`
// ---------------------------------------------------------------------------

/// `BonemealableFeaturePlacerBlock.performBonemeal`
/// (`BonemealableFeaturePlacerBlock`) and
/// `NetherFungusBlock.performBonemeal` (`NetherFungusBlock`):
/// the block's configured feature at `pos` — moss/pale moss place at
/// `pos.above()` at the call site, the nether fungus at `pos`
/// (`Blocks` bind `moss_patch_bonemeal` /
/// `pale_moss_patch_bonemeal`; `Blocks` bind
/// `crimson_fungus_planted` / `warped_fungus_planted`).
/// `StructureTemplate.placeInWorld` into the live level (`PlaceCommand.placeTemplate`,
/// PlaceCommand). The caller has checked the template's chunks are loaded.
pub fn place_template(
    ctx: &mut crate::level_ctx::LevelCtx<'_>,
    template: &mc_worldgen::structure::template::StructureTemplate,
    pos: BlockPos,
    settings: &mut mc_worldgen::structure::template::StructurePlaceSettings,
    random: &mut RandomSource,
    flags: i32,
) -> bool {
    let mut live = LiveLevel::new(ctx);
    mc_worldgen::feature::fossil::place_template_in_level(template, &mut live, pos, settings, random, flags)
}

/// `JigsawPlacement.generateJigsaw` into the live level (`PlaceCommand.placeJigsaw`,
/// PlaceCommand), through the locator driver.
pub fn place_jigsaw(
    ctx: &mut crate::level_ctx::LevelCtx<'_>,
    locator: &beichen_world::chunkgen::LocatorHandle,
    pool: &str,
    target: &str,
    max_depth: i32,
    pos: BlockPos,
) -> bool {
    let seed = ctx.level().worldgen.seed;
    let mut live = LiveLevel::new(ctx);
    locator.with(|d| d.place_jigsaw(&mut live, seed, pool, target, max_depth, pos))
}

/// The chunk range of structure `id`'s valid start at `pos` (`PlaceCommand.placeStructure`).
pub fn structure_chunk_range(
    locator: &beichen_world::chunkgen::LocatorHandle,
    seed: i64,
    id: &str,
    pos: BlockPos,
) -> Option<(ChunkPos, ChunkPos)> {
    locator.with(|d| d.structure_chunk_range(seed, id, pos))
}

/// Generate a structure start once so `/place structure` can check loaded chunks
/// and place without recomputing jigsaw generation twice (`MH-066`).
pub fn generate_structure_start(
    locator: &beichen_world::chunkgen::LocatorHandle,
    seed: i64,
    id: &str,
    pos: BlockPos,
) -> Option<mc_worldgen::structure::StructureStart> {
    locator.with(|d| d.generate_structure_start(seed, id, pos))
}

/// Place a pre-generated structure start into the live level (`MH-066`).
pub fn place_structure_start(
    ctx: &mut crate::level_ctx::LevelCtx<'_>,
    locator: &beichen_world::chunkgen::LocatorHandle,
    start: &mc_worldgen::structure::StructureStart,
) {
    let seed = ctx.level().worldgen.seed;
    let mut live = LiveLevel::new(ctx);
    locator.with(|d| d.place_structure_start(&mut live, seed, start));
}

/// `StructureStart.placeInChunk` for every chunk of structure `id`'s start into the live level.
pub fn place_structure(
    ctx: &mut crate::level_ctx::LevelCtx<'_>,
    locator: &beichen_world::chunkgen::LocatorHandle,
    id: &str,
    pos: BlockPos,
) -> bool {
    let seed = ctx.level().worldgen.seed;
    let mut live = LiveLevel::new(ctx);
    locator.with(|d| d.place_structure(&mut live, seed, id, pos))
}

pub fn place_configured_feature(ctx: &mut crate::level_ctx::LevelCtx<'_>, id: &str, pos: BlockPos) -> bool {
    with_level_random(ctx, |ctx, random| place_configured_id(ctx, id, pos, random))
}

/// `ConfiguredFeature.place` for a feature built from an inline document (`ResourceOrIdArgument.FeatureArgument`,
/// `PlaceCommand`): the placement of [`place_configured_feature`], with the feature the document
/// describes instead of a registry lookup.
pub fn place_inline_feature(ctx: &mut crate::level_ctx::LevelCtx<'_>, feature: &ConfiguredFeature, pos: BlockPos) -> bool {
    with_level_random(ctx, |ctx, random| {
        let data: Arc<WorldgenData> = ctx.level().worldgen_data.clone();
        let worldgen: WorldgenContext = ctx.level().worldgen.clone();
        let registry = data.feature_registry();
        let mut live = LiveLevel::new(ctx);
        feature.place_configured(&mut live, &worldgen, registry, random, pos)
    })
}

fn place_configured_id(
    ctx: &mut crate::level_ctx::LevelCtx<'_>,
    id: &str,
    pos: BlockPos,
    random: &mut RandomSource,
) -> bool {
    let data: Arc<WorldgenData> = ctx.level().worldgen_data.clone();
    let worldgen: WorldgenContext = ctx.level().worldgen.clone();
    let registry = data.feature_registry();
    let Some(feature) = registry.configured_by_id(id) else {
        // `Holder.Reference` lookups throw for an unknown key in vanilla
        // (`Registry.getOrThrow`); the port reports it and places nothing.
        tracing::warn!("place_configured_feature: no configured feature {id} in the feature registry");
        return false;
    };
    let mut live = LiveLevel::new(ctx);
    feature.place_configured(&mut live, &worldgen, registry, random, pos)
}

/// `NyliumBlock.performBonemeal` (`NyliumBlock`): one
/// `NYLIUM_BONEMEAL` overlay at `pos.above()` through `NyliumBlock.place`
/// . The overlay picks the crimson or warped vegetation from the
/// nylium below (`NetherFeatures`).
pub fn nylium_bonemeal(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos) {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    with_level_random(ctx, |ctx, random| place_inside(ctx, "minecraft:nylium_bonemeal", above, random));
}

/// `NyliumBlock.place` (`NyliumBlock`): `isInsideBuildHeight`
/// then the feature.
fn place_inside(ctx: &mut crate::level_ctx::LevelCtx<'_>, id: &str, pos: BlockPos, random: &mut RandomSource) {
    if inside_build_height(ctx, pos) {
        place_configured_id(ctx, id, pos, random);
    }
}

// ---------------------------------------------------------------------------
// `GrassBlock.performBonemeal` (`GrassBlock`)
// ---------------------------------------------------------------------------

/// `GrassBlock.performBonemeal` (`GrassBlock`): 128 rolls from
/// `pos.above()`, each walking `j / 16` random steps
/// (`nextInt(3)-1, (nextInt(3)-1) * nextInt(3) / 2, nextInt(3)-1` per
/// step — four draws) and aborting the roll on a non-`grass_block` cell
/// below or a full-collision cell. Then: a `short_grass` cell
/// grows to `tall_grass` on a 1/10 roll (`TallGrassBlock.isValidBonemealTarget`
/// / `performBonemeal`, `TallGrassBlock` →
/// `DoublePlantBlock.placeAt`), and an air cell gets the biome's
/// `getBoneMealFeatures` pick on 1/8 (`Util.getRandom`,
/// `GrassBlock`) or the `grass_bonemeal` placed feature
/// (`VegetationPlacements.GRASS_BONEMEAL`, `GrassBlock`)
/// otherwise — a 1/8 roll with an empty bone-meal list places nothing
/// (the `else if` does not fall through).
pub fn grass_bonemeal(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos) {
    let grass_block = mc_data::block::Block::from_name("minecraft:grass_block");
    let short_grass = mc_data::block::Block::from_name("minecraft:short_grass");
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    with_level_random(ctx, |ctx, random| {
        let data: Arc<WorldgenData> = ctx.level().worldgen_data.clone();
        let worldgen: WorldgenContext = ctx.level().worldgen.clone();
        let registry = data.feature_registry();
        let grass_feature = registry.placed_by_id("minecraft:grass_bonemeal");
        'rolls: for j in 0..128 {
            let mut test = above;
            for _ in 0..j / 16 {
                test = BlockPos::new(
                    test.x + random.next_int_bound(3) - 1,
                    test.y + (random.next_int_bound(3) - 1) * random.next_int_bound(3) / 2,
                    test.z + random.next_int_bound(3) - 1,
                );
                let below = BlockPos::new(test.x, test.y - 1, test.z);
                if Some(ctx.get_block(below).block()) != grass_block || collision_full(ctx, test) {
                    continue 'rolls;
                }
            }
            let test_state = ctx.get_block(test);
            // `TallGrassBlock.performBonemeal` (`TallGrassBlock`)
            // → `DoublePlantBlock.placeAt` (`DoublePlantBlock`).
            // `GrassBlock` (26.3): `random.nextFloat() < 0.1F`.
            if Some(test_state.block()) == short_grass && random.next_float() < 0.1 {
                let grown = default_state("minecraft:tall_grass");
                let over = BlockPos::new(test.x, test.y + 1, test.z);
                if beichen_world::behavior::can_survive(ctx, grown, test)
                    && ctx.get_block(over).is_air()
                {
                    beichen_world::blocks::misc::double_plant_place_at(ctx, test, grown);
                }
            }
            if test_state.is_air() && inside_build_height(ctx, test) {
                // `GrassBlock` (26.3): `random.nextFloat() < 0.125F`.
                if random.next_float() < 0.125 {
                    // `BiomeGenerationSettings.getBoneMealFeatures`
                    // (`BiomeGenerationSettings`) +
                    // `Util.getRandom` (`GrassBlock`).
                    let features = registry.bone_meal_features(biome_at(ctx, test));
                    if !features.is_empty() {
                        let pick = features[random.next_int_bound(features.len() as i32) as usize];
                        let mut live = LiveLevel::new(ctx);
                        pick.place_configured(&mut live, &worldgen, registry, random, test);
                    }
                } else {
                    let mut live = LiveLevel::new(ctx);
                    grass_feature
                        .expect("grass_bonemeal placed feature")
                        .place(&mut live, &worldgen, registry, random, test);
                }
            }
        }
    });
}

/// `BlockState.isCollisionShapeFullBlock` (`GrassBlock`) — the
/// `UNIT`-single-shape test of the block physics.
fn collision_full(ctx: &crate::level_ctx::LevelCtx<'_>, pos: BlockPos) -> bool {
    let shape = ctx.get_block(pos).collision_shape();
    shape.len() == 1 && shape[0] == Aabb::UNIT
}

fn default_state(name: &str) -> BlockState {
    mc_data::block::Block::from_name(name)
        .map(|b| b.default_state())
        .unwrap_or(BlockState::AIR)
}
