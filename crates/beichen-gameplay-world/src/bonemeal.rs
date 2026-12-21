//! OWNER: `BoneMealItem` (`BoneMealItem`) —
//! the `BonemealableBlock` dispatch behind `BoneMealItem.growCrop` and the
//! water-plant arm `BoneMealItem.growWaterPlant`.
//!
//! Vanilla anchors (26.3 reference):
//! - `BoneMealItem.useOn` (`BoneMealItem`), `growCrop`,
//!   `growWaterPlant`.
//! - `BonemealableBlock` (`BonemealableBlock`): the target/success
//!   /perform triple plus the neighbour-spread helpers. 26.3 threads a
//!   `BonemealSource` (`BonemealSource`, `INTERACTION` for the item,
//!   `MOB` from `Bee.performBonemeal`) through all three calls; no vanilla
//!   block branches on the value, so the port keeps one call shape and
//!   documents the item's `INTERACTION` source where it matters.
//!
//! The dispatch covers the `BonemealableBlock` classes whose blocks are
//! already ported; the remaining growables are listed at [`grow_crop`] and
//! left to their own batches: `GlowLichenBlock` (MultifaceSpreader — its
//! own coverage note already records the missing spread) and every
//! unported plant class (stems, vines, hanging moss, pitcher
//! and torchflower crops). `SweetBerryBushBlock` is
//! dispatched (26.2 `SweetBerryBushBlock`, L08).
//! The live-growth classes (saplings, azalea, grass, moss/pale moss,
//! mushrooms, nether fungus, nylium) run their `performBonemeal` bodies
//! through `gameplay::live_features` — vanilla places the same
//! `ConfiguredFeature`s on the live `ServerLevel`.

use crate::host::WorldOps as _;
use mc_data::math::{Aabb, BlockPos};
use mc_random::GameRng;

use beichen_world::access::LevelAccess;
use beichen_state::level::LevelId;

/// `BoneMealItem.growCrop` (`BoneMealItem`): a
/// `BonemealableBlock` target runs `isBonemealSuccess` and — on success —
/// `performBonemeal`; the meal is consumed either way. On success the
/// caller fires `levelEvent(1505)`.
pub fn grow_crop(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    let state = server.level(level).world.block_state(pos);
    if !is_valid_target(server, level, pos, state) {
        return false;
    }
    let mut rng = server.game_rng();
    if is_bonemeal_success(server, level, pos, state, &mut rng) {
        perform(server, level, pos, state, &mut rng);
    }
    true
}

/// `BonemealableBlock.isBonemealSuccess` per class — the ported classes of
/// the earlier batches all return true (their Java classes override with
/// `true`); the live-growth classes roll on `level.getRandom()`
/// (`Level.random`, the shared stream the feature placements then draw
/// from): sapling/azalea `nextFloat() < 0.45` (`SaplingBlock`,
/// `AzaleaBlock`), mushroom/fungus `nextFloat() < 0.4`
/// (`MushroomBlock`, `NetherFungusBlock`), and
/// grass/moss/nylium `true` (`GrassBlock`,
/// `BonemealableFeaturePlacerBlock`, `NyliumBlock`).
fn is_bonemeal_success(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    rng: &mut GameRng,
) -> bool {
    let _ = (pos, rng);
    match state.block().name() {
        n if beichen_world::blocks::misc::is_sapling(n) => {
            level_random(server, level).next_float() < 0.45
        }
        // `MangrovePropaguleBlock.isBonemealSuccess` (`MangrovePropaguleBlock
        //  Java`): a hanging propagule succeeds exactly while
        // `!isFullyGrown`, a standing one rolls `SaplingBlock
        // .isBonemealSuccess`'s 0.45 (`SaplingBlock`).
        "minecraft:mangrove_propagule" => {
            if beichen_world::blocks::misc::propagule_is_hanging(state) {
                !beichen_world::blocks::misc::propagule_is_fully_grown(state)
            } else {
                level_random(server, level).next_float() < 0.45
            }
        }
        "minecraft:azalea" | "minecraft:flowering_azalea" => {
            level_random(server, level).next_float() < 0.45
        }
        "minecraft:brown_mushroom" | "minecraft:red_mushroom" => {
            level_random(server, level).next_float() < 0.4
        }
        "minecraft:crimson_fungus" | "minecraft:warped_fungus" => {
            level_random(server, level).next_float() < 0.4
        }
        _ => true,
    }
}

/// `Level.getRandom()` — the level's `RandomSource` (`Level.random`).
fn level_random(server: &mut beichen_state::ServerState, level: LevelId) -> &mut mc_random::LegacyRandomSource {
    &mut server.level_mut(level).world_ticks.random
}

/// `isValidBonemealTarget` per block (name table — `blocks.json` carries no
/// Java class field, so the `instanceof BonemealableBlock` dispatch is keyed
/// on the block name).
fn is_valid_target(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, state: mc_data::block::BlockState) -> bool {
    let name = state.block().name();
    match name {
        // `SweetBerryBushBlock.isValidBonemealTarget`
        // (`SweetBerryBushBlock`, 26.2): `AGE < 3` only — the
        // 26.1.2 `above().isAir() && isInsideBuildHeight(above())` clause is
        // gone (the perform arm's `setBlock(..., 2)` tolerates a blocked top).
        "minecraft:sweet_berry_bush" => state
            .property("age")
            .and_then(|a| a.parse::<u32>().ok())
            .is_some_and(|age| age < 3),
        // `ShelfMushroomBlock.isValidBonemealTarget` (`ShelfMushroomBlock`):
        // `AGE < 1`.
        "minecraft:shelf_mushroom" => state
            .property("age")
            .and_then(|a| a.parse::<u32>().ok())
            .is_some_and(|age| age < 1),
        // `BushBlock.isValidBonemealTarget` (`BushBlock`) /
        // `FireflyBushBlock` (`FireflyBushBlock`).
        "minecraft:bush" | "minecraft:firefly_bush" | "minecraft:red_shrub" => {
            has_spreadable_neighbour(server, level, pos, state)
        }
        // `TallGrassBlock.isValidBonemealTarget` (`TallGrassBlock`).
        "minecraft:short_grass" | "minecraft:fern" => {
            let grown = grown_grass(name);
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            beichen_world::behavior::can_survive(&server.level_ctx(level), grown, pos)
                && server.level(level).world.block_state(above).is_air()
        }
        // `FlowerBedBlock` accepts bone meal even at capacity.
        "minecraft:pink_petals" | "minecraft:wildflowers" => true,
        // `ShortDryGrassBlock`/`TallFlowerBlock`/`SmallDripleafBlock`: always
        // valid (`ShortDryGrassBlock`, `TallFlowerBlock`,
        // `SmallDripleafBlock`).
        "minecraft:short_dry_grass"
        | "minecraft:sunflower"
        | "minecraft:lilac"
        | "minecraft:rose_bush"
        | "minecraft:peony"
        | "minecraft:small_dripleaf" => true,
        // `TallDryGrassBlock.isValidBonemealTarget` (`TallDryGrassBlock`).
        "minecraft:tall_dry_grass" => has_spreadable_neighbour(
            server,
            level,
            pos,
            mc_data::block::Block::from_name("minecraft:short_dry_grass")
                .map(|b| b.default_state())
                .unwrap_or(state),
        ),
        // `SeagrassBlock.isValidBonemealTarget` (`SeagrassBlock`).
        "minecraft:seagrass" => {
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            server.level(level).world.block_state(above).block().name() == "minecraft:water"
        }
        // `SeaPickleBlock.isValidBonemealTarget` (`SeaPickleBlock`).
        "minecraft:sea_pickle" => {
            state.property("waterlogged") == Some("true")
                && mc_data::tags::block_contains(
                    "minecraft:coral_blocks",
                    server
                        .level(level)
                        .world
                        .block_state(BlockPos::new(pos.x, pos.y - 1, pos.z))
                        .block()
                        .0,
                )
        }
        // `MangroveLeavesBlock`/`RootedDirtBlock` (`MangroveLeavesBlock`,
        // `RootedDirtBlock`).
        "minecraft:mangrove_leaves" => {
            server
                .level(level)
                .world
                .block_state(BlockPos::new(pos.x, pos.y - 1, pos.z))
                .is_air()
        }
        // `HangingMossBlock.isValidBonemealTarget` (`HangingMossBlock`).
        "minecraft:pale_hanging_moss" => beichen_world::blocks::hanging_moss::valid_bonemeal_target(&server.level_ctx(level), pos),
        "minecraft:rooted_dirt" => {
            let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
            server.level(level).world.block_state(below).is_air()
        }
        // `BigDripleafStemBlock.isValidBonemealTarget`
        // (`BigDripleafStemBlock`).
        "minecraft:big_dripleaf_stem" => stem_head(server, level, pos)
            .map(|head| dripleaf_can_grow_into(server, level, BlockPos::new(head.x, head.y + 1, head.z)))
            .unwrap_or(false),
        // `BigDripleafBlock.isValidBonemealTarget`
        // (`BigDripleafBlock`): `canGrowInto(level, pos.above())`.
        "minecraft:big_dripleaf" => {
            dripleaf_can_grow_into(server, level, BlockPos::new(pos.x, pos.y + 1, pos.z))
        }
        // `BambooSaplingBlock.isValidBonemealTarget`
        // (`BambooSaplingBlock`): air above and `pos.above()`
        // inside build height (`LevelHeightAccessor.isInsideBuildHeight`).
        "minecraft:bamboo_sapling" => {
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            server.level(level).world.block_state(above).is_air()
                && {
                    let ctx = server.level_ctx(level);
                    above.y >= ctx.min_y() && above.y < ctx.max_y()
                }
        }
        // `SaplingBlock.isValidBonemealTarget` (`SaplingBlock`):
        // `treeGrower.canGrow` (`TreeGrower`), then
        // `isInsideBuildHeight(pos.above(treeGrower.getMinimumHeight(...)))`
        //  — `OptionalInt.orElse(0)` when the grower has no primary
        // tree.
        n if beichen_world::blocks::misc::is_sapling(n) => {
            let height = {
                let mut ctx = server.level_ctx(level);
                if !crate::live_features::sapling_can_grow(&mut ctx, pos, state) {
                    return false;
                }
                crate::live_features::sapling_min_height(&mut ctx, state)
            };
            in_build_height(server, level, BlockPos::new(pos.x, pos.y + height, pos.z))
        }
        // `MangrovePropaguleBlock.isValidBonemealTarget`
        // (`MangrovePropaguleBlock`): `!isHanging ||
        // !isFullyGrown`.
        "minecraft:mangrove_propagule" => {
            !(beichen_world::blocks::misc::propagule_is_hanging(state)
                && beichen_world::blocks::misc::propagule_is_fully_grown(state))
        }
        // `PitcherCropBlock.isValidBonemealTarget`
        // (`PitcherCropBlock`) over `canGrow` on
        // the lower half.
        "minecraft:pitcher_crop" => {
            beichen_world::blocks::misc::pitcher_can_grow_bonemeal(
                &server.level_ctx(level),
                pos,
                state,
            )
        }
        // `AzaleaBlock.isValidBonemealTarget` (`AzaleaBlock`):
        // `TreeGrower.AZALEA` trunk height + 2 of headroom and no fluid
        // above.
        "minecraft:azalea" | "minecraft:flowering_azalea" => {
            let height =
                crate::live_features::azalea_min_height(&mut server.level_ctx(level));
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            in_build_height(server, level, BlockPos::new(pos.x, pos.y + height + 2, pos.z))
                && mc_worldgen::feature::blocks::fluid_state_of(
                    server.level(level).world.block_state(above),
                )
                .is_empty()
        }
        // `GrassBlock.isValidBonemealTarget` (`GrassBlock`):
        // air above and `pos.above()` inside build height.
        "minecraft:grass_block" => {
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            server.level(level).world.block_state(above).is_air()
                && in_build_height(server, level, above)
        }
        // `BonemealableFeaturePlacerBlock.isValidBonemealTarget`
        // (`BonemealableFeaturePlacerBlock`).
        "minecraft:moss_block" | "minecraft:pale_moss_block" => {
            server
                .level(level)
                .world
                .block_state(BlockPos::new(pos.x, pos.y + 1, pos.z))
                .is_air()
        }
        // `MushroomBlock.isValidBonemealTarget`
        // (`MushroomBlock`): `4 + foliageRadius()` headroom.
        "minecraft:brown_mushroom" | "minecraft:red_mushroom" => {
            let height = crate::live_features::mushroom_min_height(&mut server.level_ctx(level), state);
            height
                .map(|height| {
                    in_build_height(server, level, BlockPos::new(pos.x, pos.y + height, pos.z))
                })
                .unwrap_or(false)
        }
        // `NetherFungusBlock.isValidBonemealTarget`
        // (`NetherFungusBlock`): the `grows_on` block below
        // (`Blocks` bind the matching nylium) and
        // `pos.above()` inside build height.
        "minecraft:crimson_fungus" | "minecraft:warped_fungus" => {
            let required = if state.block().name() == "minecraft:crimson_fungus" {
                "minecraft:crimson_nylium"
            } else {
                "minecraft:warped_nylium"
            };
            let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            server.level(level).world.block_state(below).block().name() == required
                && in_build_height(server, level, above)
        }
        // `NyliumBlock.isValidBonemealTarget` (`NyliumBlock`).
        "minecraft:warped_nylium" | "minecraft:crimson_nylium" => {
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            server.level(level).world.block_state(above).is_air()
                && in_build_height(server, level, above)
        }
        // `CropBlock.isValidBonemealTarget` (`CropBlock`):
        // `!isMaxAge`.
        "minecraft:beetroots" | "minecraft:carrots" | "minecraft:wheat" | "minecraft:potatoes" | "minecraft:torchflower_crop" => beichen_world::blocks::misc::crop(name).is_some_and(|spec| {
            state.property("age").and_then(|a| a.parse::<u32>().ok()).unwrap_or(0) < spec.max_age
        }),
        // `StemBlock.isValidBonemealTarget` (`StemBlock`):
        // `AGE != 7`.
        "minecraft:pumpkin_stem" | "minecraft:melon_stem" => {
            state.property("age") != Some("7")
        }
        // `BambooStalkBlock.isValidBonemealTarget`
        // (`BambooStalkBlock`): stack under 16, top still
        // growing, empty growth cell in build height.
        "minecraft:bamboo" => beichen_world::blocks::misc::bamboo_stalk_bonemeal_target(
            &server.level_ctx(level),
            pos,
        ),
        // `CaveVinesBlock.isValidBonemealTarget`
        // (`CaveVinesBlock`) and the body override
        // (`CaveVinesPlantBlock`): `!BERRIES` only — the
        // `GrowingPlantHeadBlock` growth triple is fully overridden, so a
        // meal grows berries, never vine length.
        "minecraft:cave_vines" | "minecraft:cave_vines_plant" => {
            state.property("berries") == Some("false")
        }
        // `CocoaBlock.isValidBonemealTarget` (`CocoaBlock`):
        // `AGE < MAX_AGE` (2).
        "minecraft:cocoa" => {
            state.property("age").and_then(|a| a.parse::<u32>().ok()).unwrap_or(0) < 2
        }
        // `GrowingPlantHeadBlock.isValidBonemealTarget`
        // (`GrowingPlantHeadBlock`): a water block in the
        // growth cell above (`KelpBlock.canGrowInto`) inside build
        // height.
        "minecraft:kelp" => {
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            server.level(level).world.block_state(above).block().name() == "minecraft:water"
                && in_build_height(server, level, above)
        }
        // `GrowingPlantBodyBlock.isValidBonemealTarget`
        // (`GrowingPlantBodyBlock`): the same check above the
        // column head (`getHeadPos`,
        // `BlockUtil.getTopConnectedBlock`).
        "minecraft:kelp_plant" => {
            if let Some(head) = kelp_head(server, level, pos) {
                let above = BlockPos::new(head.x, head.y + 1, head.z);
                server.level(level).world.block_state(above).block().name() == "minecraft:water"
                    && in_build_height(server, level, above)
            } else {
                false
            }
        }
        // `GrowingPlantHeadBlock.isValidBonemealTarget`
        // (`GrowingPlantHeadBlock`) with the body delegate
        // (`GrowingPlantBodyBlock`) for the nether vines.
        "minecraft:twisting_vines"
        | "minecraft:weeping_vines"
        | "minecraft:twisting_vines_plant"
        | "minecraft:weeping_vines_plant" => {
            beichen_world::blocks::misc::nether_vines_bonemeal_target(&server.level_ctx(level), pos, state)
        }
        // `NetherrackBlock.isValidBonemealTarget`
        // (`NetherrackBlock`): skylight above
        // (`propagatesSkylightDown`) and a `#nylium` block in the closed
        // 3x3x3 around the cell.
        "minecraft:netherrack" => netherrack_bonemeal_target(server, level, pos),
        _ => false,
    }
}

/// `LevelHeightAccessor.isInsideBuildHeight`
/// (`LevelHeightAccessor`): `y` in `[getMinY(), getMaxY()]`
/// with the inclusive `getMaxY()`.
fn in_build_height(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    let ctx = &server.level(level).spec;
    pos.y >= ctx.min_y && pos.y < ctx.max_y
}

/// `performBonemeal` per block — see [`is_valid_target`] for the class list.
fn perform(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    rng: &mut GameRng,
) {
    let name = state.block().name();
    match name {
        // `SweetBerryBushBlock.performBonemeal`
        // (`SweetBerryBushBlock`): `AGE = min(3, AGE + 1)` with
        // flag 2 (no block updates).
        "minecraft:sweet_berry_bush" => {
            let age = state.property("age").and_then(|a| a.parse::<u32>().ok()).unwrap_or(0);
            let new_age = (age + 1).min(3);
            set_block(server, level, pos, beichen_world::blocks::set(state, "age", &new_age.to_string()), 2);
        }
        // `ShelfMushroomBlock.performBonemeal` (`ShelfMushroomBlock`):
        // `AGE + 1` with flag 2.
        "minecraft:shelf_mushroom" => {
            let age = state.property("age").and_then(|a| a.parse::<u32>().ok()).unwrap_or(0);
            set_block(server, level, pos, beichen_world::blocks::set(state, "age", &(age + 1).to_string()), 2);
        }
        // `BushBlock.performBonemeal` (`BushBlock`) and
        // `FireflyBushBlock` (`FireflyBushBlock`): one copy on a
        // random spreadable neighbour.
        "minecraft:bush" | "minecraft:firefly_bush" | "minecraft:red_shrub" => {
            if let Some(at) = find_spreadable_neighbour(server, level, pos, state, rng) {
                set_block(server, level, at, default_state(name), 3);
            }
        }
        // `TallGrassBlock.performBonemeal` (`TallGrassBlock`) →
        // `DoublePlantBlock.placeAt` (`DoublePlantBlock`).
        "minecraft:short_grass" | "minecraft:fern" => {
            let grown = grown_grass(name);
            place_double(server, level, pos, grown);
        }
        // `ShortDryGrassBlock.performBonemeal` (`ShortDryGrassBlock`).
        "minecraft:short_dry_grass" => {
            set_block(server, level, pos, default_state("minecraft:tall_dry_grass"), 3);
        }
        // `TallDryGrassBlock.performBonemeal` (`TallDryGrassBlock`).
        "minecraft:tall_dry_grass" => {
            let short = default_state("minecraft:short_dry_grass");
            if let Some(at) = find_spreadable_neighbour(server, level, pos, short, rng) {
                set_block(server, level, at, short, 3);
            }
        }
        // Flower beds gain one flower without rotating. A full bed drops a copy like a tall flower.
        "minecraft:pink_petals" | "minecraft:wildflowers"
        | "minecraft:sunflower" | "minecraft:lilac" | "minecraft:rose_bush" | "minecraft:peony" => {
            let next = match state.property("flower_amount") {
                Some("1") => Some("2"),
                Some("2") => Some("3"),
                Some("3") => Some("4"),
                _ => None,
            };
            if let Some(amount) = next {
                set_block(server, level, pos, beichen_world::blocks::set(state, "flower_amount", amount), 2);
                return;
            }
            // `Block.popResource` draws scatter even when block drops are disabled.
            use beichen_world::LevelAccess as _;
            let drops = beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::BLOCK_DROPS);
            if let Some(item) = state.block().record().item.and_then(mc_data::item::Item::from_name) {
                let stack = mc_protocol::item::ItemStack { item, count: 1, patch: Default::default() };
                let mut ctx = server.level_ctx(level);
                if drops {
                    ctx.spawn_item_entity_at(pos, stack);
                } else {
                    crate::entities::pop_resource_scatter(&mut ctx.world_ticks_mut().random);
                }
            }
        }
        // `SeagrassBlock.performBonemeal` (`SeagrassBlock`).
        "minecraft:seagrass" => {
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            let tall = default_state("minecraft:tall_seagrass");
            let lower = beichen_world::blocks::set(tall, "half", "lower");
            let upper = beichen_world::blocks::set(tall, "half", "upper");
            set_block(server, level, pos, lower, 2);
            set_block(server, level, above, upper, 2);
        }
        // `SeaPickleBlock.performBonemeal` (`SeaPickleBlock`):
        // a 1/6-per-cell colony roll over the odd `zSpan` sweep, then the
        // clicked colony is maxed at 4 pickles.
        "minecraft:sea_pickle" => {
            let mut z_span = 1;
            let mut z_offset = 0;
            let mut count = 0;
            for x in 0..5 {
                for z in 0..z_span {
                    let end_y = pos.y + 1;
                    for y in (end_y - 2)..end_y {
                        let at = BlockPos::new(pos.x - 2 + x, y, pos.z - z_offset + z);
                        if at == pos {
                            continue;
                        }
                        if rng.next_int(6) == 0
                            && server.level(level).world.block_state(at).block().name() == "minecraft:water"
                            && mc_data::tags::block_contains(
                                "minecraft:coral_blocks",
                                server
                                    .level(level)
                                    .world
                                    .block_state(BlockPos::new(at.x, at.y - 1, at.z))
                                    .block()
                                    .0,
                            )
                        {
                            let pickles = beichen_world::blocks::set(
                                default_state("minecraft:sea_pickle"),
                                "pickles",
                                &(rng.next_int(4) + 1).to_string(),
                            );
                            set_block(server, level, at, pickles, 3);
                        }
                    }
                }
                if count < 2 {
                    z_span += 2;
                    z_offset += 1;
                } else {
                    z_span -= 2;
                    z_offset -= 1;
                }
                count += 1;
            }
            set_block(server, level, pos, beichen_world::blocks::set(state, "pickles", "4"), 2);
        }
        // `MangroveLeavesBlock.performBonemeal` (`MangroveLeavesBlock`)
        // → `MangrovePropaguleBlock.createNewHangingPropagule(0)`
        // (`MangrovePropaguleBlock`).
        "minecraft:mangrove_leaves" => {
            let propagule = beichen_world::blocks::set(
                beichen_world::blocks::set(default_state("minecraft:mangrove_propagule"), "hanging", "true"),
                "age",
                "0",
            );
            set_block(server, level, BlockPos::new(pos.x, pos.y - 1, pos.z), propagule, 2);
        }
        // `HangingMossBlock.performBonemeal` (`HangingMossBlock`).
        "minecraft:pale_hanging_moss" => {
            beichen_world::blocks::hanging_moss::perform_bonemeal(&mut server.level_ctx(level), pos, state);
        }
        // `RootedDirtBlock.performBonemeal` (`RootedDirtBlock`).
        "minecraft:rooted_dirt" => {
            set_block(
                server,
                level,
                BlockPos::new(pos.x, pos.y - 1, pos.z),
                default_state("minecraft:hanging_roots"),
                3,
            );
        }
        // `SmallDripleafBlock.performBonemeal` (`SmallDripleafBlock`)
        // → `BigDripleafBlock.placeWithRandomHeight`
        // (`BigDripleafBlock`).
        "minecraft:small_dripleaf" => {
            if state.property("half") == Some("upper") {
                let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
                let st = server.level(level).world.block_state(below);
                perform(server, level, below, st, rng);
                return;
            }
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            // `level.setBlock(above, fluidState.createLegacyBlock(), 18)`.
            set_block(server, level, above, fluid_legacy(server, level, above), 18);
            let facing = state.property("facing").unwrap_or("north").to_string();
            dripleaf_place_random_height(server, level, pos, &facing, rng);
        }
        // `BigDripleafStemBlock.performBonemeal` (`BigDripleafStemBlock`).
        "minecraft:big_dripleaf_stem" => {
            let Some(head) = stem_head(server, level, pos) else { return };
            let facing = state.property("facing").unwrap_or("north").to_string();
            // `place(level, headPos, level.getFluidState(headPos), facing)`: the head cell's water source
            // (a waterlogged leaf included) is kept on the stem; `BigDripleafBlock.place` does the same for the new leaf.
            let mut stem = beichen_world::blocks::set(default_state("minecraft:big_dripleaf_stem"), "facing", &facing);
            if is_water_source(server, level, head) {
                stem = beichen_world::blocks::set(stem, "waterlogged", "true");
            }
            set_block(server, level, head, stem, 3);
            let top = BlockPos::new(head.x, head.y + 1, head.z);
            let mut dripleaf = beichen_world::blocks::set(default_state("minecraft:big_dripleaf"), "facing", &facing);
            if is_water_source(server, level, top) {
                dripleaf = beichen_world::blocks::set(dripleaf, "waterlogged", "true");
            }
            set_block(server, level, top, dripleaf, 3);
        }
        // `BigDripleafBlock.performBonemeal` (`BigDripleafBlock`):
        // the leaf becomes a stem (`BigDripleafStemBlock.place` keeps the
        // leaf's own fluid — `state.getFluidState()`) and a new leaf grows
        // one cell up with the above cell's fluid.
        "minecraft:big_dripleaf" => {
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            if !dripleaf_can_grow_into(server, level, above) {
                return;
            }
            let facing = state.property("facing").unwrap_or("north").to_string();
            let mut stem = beichen_world::blocks::set(
                default_state("minecraft:big_dripleaf_stem"),
                "facing",
                &facing,
            );
            if state.property("waterlogged") == Some("true") {
                stem = beichen_world::blocks::set(stem, "waterlogged", "true");
            }
            set_block(server, level, pos, stem, 3);
            let mut leaf =
                beichen_world::blocks::set(default_state("minecraft:big_dripleaf"), "facing", &facing);
            if is_water_source(server, level, above) {
                leaf = beichen_world::blocks::set(leaf, "waterlogged", "true");
            }
            set_block(server, level, above, leaf, 3);
        }
        // `BambooSaplingBlock.performBonemeal` (`BambooSaplingBlock`)
        // → `growBamboo`.
        "minecraft:bamboo_sapling" => {
            beichen_world::blocks::misc::grow_bamboo(&mut server.level_ctx(level), pos);
        }
        // `SaplingBlock.performBonemeal` (`SaplingBlock`) →
        // `advanceTree`: STAGE 0 → STAGE 1 (flags 260), else
        // `TreeGrower.growTree` through the live `FeatureLevel` bridge.
        n if beichen_world::blocks::misc::is_sapling(n) => {
            beichen_world::blocks::misc::sapling_advance(
                &mut server.level_ctx(level),
                pos,
                state,
            );
        }
        // `MangrovePropaguleBlock.performBonemeal`
        // (`MangrovePropaguleBlock`): hanging cycles `AGE`,
        // standing = `SaplingBlock.performBonemeal` (`SaplingBlock`
        // → `advanceTree`).
        "minecraft:mangrove_propagule" => {
            beichen_world::blocks::misc::propagule_bonemeal(
                &mut server.level_ctx(level),
                pos,
                state,
            );
        }
        // `PitcherCropBlock.performBonemeal` (`PitcherCropBlock`)
        // → `grow(lower, 1)`.
        "minecraft:pitcher_crop" => {
            beichen_world::blocks::misc::pitcher_bonemeal(
                &mut server.level_ctx(level),
                pos,
                state,
            );
        }
        // `AzaleaBlock.performBonemeal` (`AzaleaBlock`) →
        // `TreeGrower.AZALEA.growTree`.
        "minecraft:azalea" | "minecraft:flowering_azalea" => {
            crate::live_features::azalea_bonemeal(
                &mut server.level_ctx(level),
                pos,
                state,
            );
        }
        // `GrassBlock.performBonemeal` (`GrassBlock`) — the
        // 128-roll `grass_bonemeal` loop.
        "minecraft:grass_block" => {
            crate::live_features::grass_bonemeal(&mut server.level_ctx(level), pos);
        }
        // `BonemealableFeaturePlacerBlock.performBonemeal`
        // (`BonemealableFeaturePlacerBlock`): the block's
        // configured feature at `pos.above()`.
        "minecraft:moss_block" => {
            crate::live_features::place_configured_feature(
                &mut server.level_ctx(level),
                "minecraft:moss_patch_bonemeal",
                BlockPos::new(pos.x, pos.y + 1, pos.z),
            );
        }
        "minecraft:pale_moss_block" => {
            crate::live_features::place_configured_feature(
                &mut server.level_ctx(level),
                "minecraft:pale_moss_patch_bonemeal",
                BlockPos::new(pos.x, pos.y + 1, pos.z),
            );
        }
        // `MushroomBlock.performBonemeal` (`MushroomBlock`) →
        // `growMushroom`.
        "minecraft:brown_mushroom" | "minecraft:red_mushroom" => {
            crate::live_features::grow_mushroom(
                &mut server.level_ctx(level),
                pos,
                state,
            );
        }
        // `NetherFungusBlock.performBonemeal`
        // (`NetherFungusBlock`): the block's huge-fungus
        // configured feature at `pos`.
        "minecraft:crimson_fungus" => {
            crate::live_features::place_configured_feature(
                &mut server.level_ctx(level),
                "minecraft:crimson_fungus_planted",
                pos,
            );
        }
        "minecraft:warped_fungus" => {
            crate::live_features::place_configured_feature(
                &mut server.level_ctx(level),
                "minecraft:warped_fungus_planted",
                pos,
            );
        }
        // `NyliumBlock.performBonemeal` (`NyliumBlock`): the
        // `NYLIUM_BONEMEAL` overlay at `pos.above()`.
        "minecraft:warped_nylium" | "minecraft:crimson_nylium" => {
            crate::live_features::nylium_bonemeal(&mut server.level_ctx(level), pos);
        }
        // `CropBlock.performBonemeal` (`CropBlock`) →
        // `growCrops` with the `BeetrootBlock` age-increase
        // override (`BeetrootBlock`, `super / 3`); `CarrotBlock`
        // keeps `getBonemealAgeIncrease` (`CropBlock`,
        // `Mth.nextInt(random, 2, 5)`) and `TorchflowerCropBlock` the fixed
        // +1 (`TorchflowerCropBlock`).
        "minecraft:beetroots" | "minecraft:carrots" | "minecraft:wheat" | "minecraft:potatoes" | "minecraft:torchflower_crop" => {
            beichen_world::blocks::misc::crop_grow_crops(&mut server.level_ctx(level), pos, state);
        }
        // `StemBlock.performBonemeal` (`StemBlock`): the
        // `min(7, age + Mth.nextInt(2, 5))` step plus the `age == 7`
        // immediate `randomTick` fruit-planting roll.
        "minecraft:pumpkin_stem" | "minecraft:melon_stem" => {
            beichen_world::blocks::misc::stem_grow_crops(&mut server.level_ctx(level), pos, state);
        }
        // `BambooStalkBlock.performBonemeal` (`BambooStalkBlock`)
        // — 1 + nextInt(2) stack growths.
        "minecraft:bamboo" => {
            beichen_world::blocks::misc::bamboo_stalk_perform_bonemeal(&mut server.level_ctx(level), pos);
        }
        // `CaveVinesBlock.performBonemeal` (`CaveVinesBlock`)
        // and the body override (`CaveVinesPlantBlock`):
        // `setBlock(pos, state.setValue(BERRIES, true), 2)`.
        "minecraft:cave_vines" | "minecraft:cave_vines_plant" => {
            set_block(server, level, pos, beichen_world::blocks::set(state, "berries", "true"), 2);
        }
        // `GrowingPlantHeadBlock.performBonemeal`
        // (`GrowingPlantHeadBlock`) with
        // `KelpBlock.getBlocksToGrowWhenBonemealed` = 1.
        "minecraft:kelp" => kelp_perform_bonemeal(server, level, pos, state),
        // `GrowingPlantBodyBlock.performBonemeal`
        // (`GrowingPlantBodyBlock`): the head performs for the
        // column.
        "minecraft:kelp_plant" => {
            if let Some(head) = kelp_head(server, level, pos) {
                let head_state = server.level(level).world.block_state(head);
                kelp_perform_bonemeal(server, level, head, head_state);
            }
        }
        // `GrowingPlantHeadBlock.performBonemeal`
        // (`GrowingPlantHeadBlock`) with the body delegate
        // (`GrowingPlantBodyBlock`) for the nether vines — the
        // geometric `NetherVines.getBlocksToGrowWhenBonemealed`
        // (`NetherVines`).
        "minecraft:twisting_vines"
        | "minecraft:weeping_vines"
        | "minecraft:twisting_vines_plant"
        | "minecraft:weeping_vines_plant" => {
            beichen_world::blocks::misc::nether_vines_perform_bonemeal(
                &mut server.level_ctx(level),
                pos,
                state,
            );
        }
        // `NetherrackBlock.performBonemeal` (`NetherrackBlock`):
        // the cell becomes the nylium type found in the closed 3x3x3 — a
        // `random.nextBoolean()` pick when both are present (flag 3).
        "minecraft:netherrack" => netherrack_perform_bonemeal(server, level, pos),
        // `CocoaBlock.performBonemeal` (`CocoaBlock`):
        // `setBlock(pos, state.setValue(AGE, AGE + 1), 2)` — a plain +1
        // step, no `growCrops` increase.
        "minecraft:cocoa" => {
            let age = state.property("age").and_then(|a| a.parse::<u32>().ok()).unwrap_or(0);
            set_block(server, level, pos, beichen_world::blocks::set(state, "age", &(age + 1).to_string()), 2);
        }
        _ => {}
    }
}

/// `BoneMealItem.growWaterPlant` (`BoneMealItem`): 128 rolls in
/// the water cell (and its random-walk neighbourhood) planting seagrass or
/// — in `PRODUCES_CORALS_FROM_BONEMEAL` biomes — wall corals / any
/// `UNDERWATER_BONEMEALS` entry, and upgrading settled seagrass to tall.
/// Returns whether the meal was consumed.
pub fn grow_water_plant(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, clicked_face: Option<u8>) -> bool {
    let st = server.level(level).world.block_state(pos);
    if st.block().name() != "minecraft:water" || st.property("level") != Some("0") {
        return false;
    }
    let mut rng = server.game_rng();
    'rolls: for j in 0..128 {
        let mut test = pos;
        let mut to_grow = default_state("minecraft:seagrass");
        for _ in 0..j / 16 {
            test = BlockPos::new(
                test.x + rng.next_int(3) - 1,
                test.y + (rng.next_int(3) - 1) * rng.next_int(3) / 2,
                test.z + rng.next_int(3) - 1,
            );
            if collision_full(server, level, test) {
                continue 'rolls;
            }
        }
        // `BoneMealItem.growWaterPlant` (`BoneMealItem`): the biome is read at each roll's own `testPos`,
        // after the random walk — not once at the clicked cell.
        if biome_produces_corals(server, level, test) {
            if j == 0 && matches!(clicked_face, Some(f) if (2..=5).contains(&f)) {
                // `BlockTags.WALL_CORALS` random element with FACING = face.
                if let Some(mut wall) = random_tag_block("minecraft:wall_corals", &mut rng) {
                    wall = beichen_world::blocks::set(wall, "facing", beichen_world::blocks::dir::name(clicked_face.unwrap()));
                    to_grow = wall;
                }
            } else if rng.next_int(4) == 0 {
                if let Some(any) = random_tag_block("minecraft:underwater_bonemeals", &mut rng) {
                    to_grow = any;
                }
            }
        }
        // Wall corals rotate their FACING until they can survive (max 4).
        if mc_data::tags::block_contains("minecraft:wall_corals", to_grow.block().0) {
            for _ in 0..4 {
                if beichen_world::behavior::can_survive(&server.level_ctx(level), to_grow, test) {
                    break;
                }
                to_grow = beichen_world::blocks::set(
                    to_grow,
                    "facing",
                    beichen_world::blocks::dir::name(2 + rng.next_int(4) as u8),
                );
            }
        }
        if beichen_world::behavior::can_survive(&server.level_ctx(level), to_grow, test) {
            let test_state = server.level(level).world.block_state(test);
            if test_state.block().name() == "minecraft:water" && test_state.property("level") == Some("0") {
                set_block(server, level, test, to_grow, 3);
            } else if test_state.block().name() == "minecraft:seagrass"
                && rng.next_int(10) == 0
                && is_valid_target(server, level, test, test_state)
            {
                perform(server, level, test, test_state, &mut rng);
            }
        }
    }
    true
}

/// `BonemealableBlock.hasSpreadableNeighbourPos` (`BonemealableBlock`)
/// over the fixed horizontal order.
fn has_spreadable_neighbour(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    to_place: mc_data::block::BlockState,
) -> bool {
    for &d in &[2u8, 3, 4, 5] {
        let at = step(pos, d);
        if server.level(level).world.block_state(at).is_air()
            && beichen_world::behavior::can_survive(&server.level_ctx(level), to_place, at)
        {
            return true;
        }
    }
    false
}

/// `BonemealableBlock.findSpreadableNeighbourPos` (`BonemealableBlock`)
/// — `Direction.Plane.HORIZONTAL.shuffledCopy(random)` is modelled as a
/// random start offset walking the 4 horizontal neighbours.
fn find_spreadable_neighbour(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    to_place: mc_data::block::BlockState,
    rng: &mut GameRng,
) -> Option<BlockPos> {
    let start = rng.next_int(4) as usize;
    for i in 0..4 {
        let d = [2u8, 3, 4, 5][(start + i) % 4];
        let at = step(pos, d);
        if server.level(level).world.block_state(at).is_air()
            && beichen_world::behavior::can_survive(&server.level_ctx(level), to_place, at)
        {
            return Some(at);
        }
    }
    None
}

/// `DoublePlantBlock.placeAt` (`DoublePlantBlock`): lower + upper
/// halves with `copyWaterloggedFrom`, update flags 2 — the
/// world-sim body lives in `beichen_world::blocks::misc`.
fn place_double(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, grown: mc_data::block::BlockState) {
    beichen_world::blocks::misc::double_plant_place_at(&mut server.level_ctx(level), pos, grown);
}

/// `BigDripleafBlock.placeWithRandomHeight` (`BigDripleafBlock`):
/// 2-5 stems up while the cells are free, the head on top.
fn dripleaf_place_random_height(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    bottom: BlockPos,
    facing: &str,
    rng: &mut GameRng,
) {
    let desired = rng.next_int(4) + 2;
    let mut height = 0;
    let mut at = bottom;
    while height < desired && dripleaf_can_grow_into(server, level, at) {
        height += 1;
        at = BlockPos::new(at.x, at.y + 1, at.z);
    }
    let leaf_y = bottom.y + height - 1;
    let mut at = bottom;
    while at.y < leaf_y {
        // `BigDripleafStemBlock.place` (`BigDripleafStemBlock.place` — the
        // stem state with FACING + WATERLOGGED from the cell fluid).
        let mut stem = beichen_world::blocks::set(default_state("minecraft:big_dripleaf_stem"), "facing", facing);
        if is_water_source(server, level, at) {
            stem = beichen_world::blocks::set(stem, "waterlogged", "true");
        }
        set_block(server, level, at, stem, 3);
        at = BlockPos::new(at.x, at.y + 1, at.z);
    }
    // `BigDripleafBlock.place` (`BigDripleafBlock`).
    let mut head = beichen_world::blocks::set(default_state("minecraft:big_dripleaf"), "facing", facing);
    if is_water_source(server, level, at) {
        head = beichen_world::blocks::set(head, "waterlogged", "true");
    }
    set_block(server, level, at, head, 3);
}

/// `BigDripleafBlock.canPlaceAt`/`canGrowInto`/`canReplace`
/// (`BigDripleafBlock`): `level.isInsideBuildHeight(pos)` and air / water / small_dripleaf. Without the
/// height test a plant at the ceiling would grow a stem whose head `write_block` drops.
fn dripleaf_can_grow_into(server: &mut beichen_state::ServerState, level: LevelId, at: BlockPos) -> bool {
    if !in_build_height(server, level, at) {
        return false;
    }
    let st = server.level(level).world.block_state(at);
    st.is_air()
        || st.block().name() == "minecraft:water"
        || st.block().name() == "minecraft:small_dripleaf"
}

/// `BlockUtil.getTopConnectedBlock(level, pos, stem, UP, BIG_DRIPLEAF)`
/// (`BigDripleafStemBlock`) — the big-dripleaf head above the
/// connected stem column.
fn stem_head(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<BlockPos> {
    let mut at = pos;
    loop {
        at = BlockPos::new(at.x, at.y + 1, at.z);
        let name = server.level(level).world.block_state(at).block().name();
        if name == "minecraft:big_dripleaf_stem" {
            continue;
        }
        return (name == "minecraft:big_dripleaf").then_some(at);
    }
}

/// `GrowingPlantBodyBlock.getHeadPos` (`GrowingPlantBodyBlock`) —
/// `BlockUtil.getTopConnectedBlock(level, pos, KELP_PLANT, UP, KELP)`
/// (`BlockUtil`): the kelp head above the connected
/// `kelp_plant` column.
fn kelp_head(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<BlockPos> {
    let mut at = pos;
    loop {
        at = BlockPos::new(at.x, at.y + 1, at.z);
        let name = server.level(level).world.block_state(at).block().name();
        if name == "minecraft:kelp_plant" {
            continue;
        }
        return (name == "minecraft:kelp").then_some(at);
    }
}

/// `GrowingPlantHeadBlock.performBonemeal`
/// (`GrowingPlantHeadBlock`) with
/// `KelpBlock.getBlocksToGrowWhenBonemealed` = 1: one new head cell
/// (`state.setValue(AGE, min(AGE + 1, 25))`) replaces the water above, in
/// build height, and the shape pass turns the cell below into
/// `kelp_plant`.
fn kelp_perform_bonemeal(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    state: mc_data::block::BlockState,
) {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if server.level(level).world.block_state(above).block().name() == "minecraft:water"
        && in_build_height(server, level, above)
    {
        let age = state.property("age").and_then(|a| a.parse::<i32>().ok()).unwrap_or(0);
        let grown = beichen_world::blocks::set(state, "age", &(age + 1).min(25).to_string());
        set_block(server, level, above, grown, 3);
    }
}

/// `NetherrackBlock.isValidBonemealTarget` (`NetherrackBlock`):
/// skylight above (`propagatesSkylightDown`) and a `#nylium` block in the
/// closed 3x3x3 around the cell.
fn netherrack_bonemeal_target(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if !server.level(level).world.block_state(above).physics().propagates_skylight_down {
        return false;
    }
    for x in -1..=1 {
        for y in -1..=1 {
            for z in -1..=1 {
                let p = BlockPos::new(pos.x + x, pos.y + y, pos.z + z);
                let st = server.level(level).world.block_state(p);
                if mc_data::tags::block_contains("minecraft:nylium", st.block().0) {
                    return true;
                }
            }
        }
    }
    false
}

/// `NetherrackBlock.performBonemeal` (`NetherrackBlock`): the
/// cell becomes the nylium type found in the closed 3x3x3 — a
/// `random.nextBoolean()` pick when both are present (flag 3).
fn netherrack_perform_bonemeal(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let (mut red, mut blue) = (false, false);
    for x in -1..=1 {
        for y in -1..=1 {
            for z in -1..=1 {
                let p = BlockPos::new(pos.x + x, pos.y + y, pos.z + z);
                match server.level(level).world.block_state(p).block().name() {
                    "minecraft:warped_nylium" => blue = true,
                    "minecraft:crimson_nylium" => red = true,
                    _ => {}
                }
            }
        }
    }
    let chosen = match (red, blue) {
        (true, true) => {
            let mut rng = server.game_rng();
            Some(if rng.next_int(2) == 0 { "minecraft:warped_nylium" } else { "minecraft:crimson_nylium" })
        }
        (false, true) => Some("minecraft:warped_nylium"),
        (true, false) => Some("minecraft:crimson_nylium"),
        (false, false) => None,
    };
    if let Some(name) = chosen {
        set_block(server, level, pos, default_state(name), 3);
    }
}

/// `TallGrassBlock.getGrownBlock` (`TallGrassBlock`): fern grows
/// into `large_fern`, grass into `tall_grass`.
fn grown_grass(name: &str) -> mc_data::block::BlockState {
    default_state(if name == "minecraft:fern" { "minecraft:large_fern" } else { "minecraft:tall_grass" })
}

fn default_state(name: &str) -> mc_data::block::BlockState {
    mc_data::block::Block::from_name(name).map(|b| b.default_state()).unwrap_or(mc_data::block::BlockState::AIR)
}

fn step(pos: BlockPos, d: u8) -> BlockPos {
    let (dx, dz) = match d {
        2 => (0, -1), // north
        3 => (0, 1),  // south
        4 => (-1, 0), // west
        _ => (1, 0),  // east
    };
    BlockPos::new(pos.x + dx, pos.y, pos.z + dz)
}

fn set_block(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, state: mc_data::block::BlockState, flags: u32) {
    let flags = match flags {
        2 => beichen_world::update::flags::UPDATE_CLIENTS,
        18 => beichen_world::update::flags::UPDATE_CLIENTS | beichen_world::update::flags::UPDATE_IMMEDIATE,
        _ => beichen_world::update::flags::UPDATE_ALL,
    };
    server.set_block(level, pos, state, flags);
}

/// `FluidState.createLegacyBlock` — the water source block when the cell is
/// water, else air (`SmallDripleafBlock`).
fn fluid_legacy(server: &beichen_state::ServerState, level: LevelId, at: BlockPos) -> mc_data::block::BlockState {
    if is_water_source(server, level, at) {
        default_state("minecraft:water")
    } else {
        mc_data::block::BlockState::AIR
    }
}

/// `FluidState.isSourceOfType(Fluids.WATER)` of the cell (`BigDripleafBlock.place`, `BigDripleafStemBlock.place`):
/// a water source block or any waterlogged block, not flowing water.
fn is_water_source(server: &beichen_state::ServerState, level: LevelId, at: BlockPos) -> bool {
    let phys = server.level(level).world.block_state(at).physics();
    phys.has_fluid && phys.fluid_source && phys.fluid_type == beichen_world::fluid::FluidKind::WATER.id()
}

/// `BlockState.isCollisionShapeFullBlock` (`BoneMealItem`).
fn collision_full(server: &beichen_state::ServerState, level: LevelId, at: BlockPos) -> bool {
    let shape = server.level(level).world.block_state(at).collision_shape();
    shape.len() == 1 && shape[0] == Aabb::UNIT
}

/// `BuiltInRegistries.BLOCK.getRandomElementOf(tag, random)`
/// (`BoneMealItem`).
fn random_tag_block(tag: &str, rng: &mut GameRng) -> Option<mc_data::block::BlockState> {
    let ids = mc_data::tags::get("minecraft:block", tag)?;
    if ids.is_empty() {
        return None;
    }
    let id = ids[rng.next_int(ids.len() as i32) as usize] as u16;
    let block = mc_data::block::Block(id);
    Some(block.default_state())
}

/// `BiomeTags.PRODUCES_CORALS_FROM_BONEMEAL` (`BoneMealItem`).
fn biome_produces_corals(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    server.biome_is( level, pos, "minecraft:produces_corals_from_bonemeal")
}
