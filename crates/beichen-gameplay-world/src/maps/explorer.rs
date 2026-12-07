//! `ExplorationMapFunction.run` (`ExplorationMapFunction`)
//! for a trader's trade or loot chest: `ServerLevel.findNearestMapStructure` from the loot origin,
//! `MapItem.create` at the structure, `MapItem.renderBiomePreviewMap` and
//! `MapItemSavedData.addTargetDecoration`.
//!
//! The biome preview reads loaded chunks first and falls back to the level's
//! `ChunkGenerator::uncached_noise_biome` for unloaded chunks (matching vanilla's
//! `Level.getUncachedNoiseBiome`), so distant treasure/explorer maps immediately show
//! water stripes and shoreline outlines even before the area is visited.

use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_loot::{ExplorationMap, ExplorerMaps};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack, MapDecorationEntry};

use super::decoration::{self, MapDecorationType};
use super::locate;
use super::render::{packed, same_dimension, Brightness, COLOR_BROWN, COLOR_ORANGE, NONE};
use beichen_state::level::LevelId;

/// Where an exploration map is being generated, controlling Paper's
/// `environment.treasure-maps.find-already-discovered` override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExplorerMapSource {
    LootTable,
    VillagerTrade,
}

/// The loot origin of one trader (`LootContextParams.ORIGIN`): the server, the trader's
/// level and position. Answers that trader's explorer-map modifiers.
pub struct TraderExplorer<'a> {
    pub server: &'a mut beichen_state::ServerState,
    pub level: LevelId,
    pub origin: [f64; 3],
    pub source: ExplorerMapSource,
}

impl ExplorerMaps for TraderExplorer<'_> {
    fn explorer_map(&mut self, spec: &ExplorationMap, item: Item) -> Option<ItemStack> {
        // `BlockPos.containing(lootPos)` (`ExplorationMapFunction`).
        let from = BlockPos {
            x: self.origin[0].floor() as i32,
            y: self.origin[1].floor() as i32,
            z: self.origin[2].floor() as i32,
        };
        let decoration: &'static MapDecorationType = decoration::by_name(&spec.decoration)?;
        let skip_existing = {
            let pw = &self.server.level_knobs(self.level).paper_world;
            match self.source {
                ExplorerMapSource::LootTable => {
                    match pw.treasure_maps_find_already_discovered_loot_tables {
                        Some(true) => false,
                        Some(false) => true,
                        None => spec.skip_existing,
                    }
                }
                ExplorerMapSource::VillagerTrade => {
                    if pw.treasure_maps_find_already_discovered_villager_trade {
                        false
                    } else {
                        spec.skip_existing
                    }
                }
            }
        };
        let located = {
            let level = &self.server.worlds().levels[self.level.0 as usize];
            let generator = level.world.generator.as_ref()?;
            locate::find_nearest_map_structure(
                generator,
                &|chunk, structure| level.world.structure_referenced(chunk, structure),
                from,
                &spec.destination,
                spec.search_radius,
                skip_existing,
            )?
        };
        // `StructureManager.addReference` for every start the search referenced (`ChunkGenerator`).
        let level = &mut self.server.worlds_mut().levels[self.level.0 as usize];
        for (structure, chunk) in &located.references {
            level.world.add_structure_reference(*chunk, structure);
        }
        let at = located.pos;
        // `MapItem.create(level, x, z, zoom, true, true)` (`ExplorationMapFunction`).
        let id = super::create(
            self.server,
            self.level,
            at.x as f64,
            at.z as f64,
            spec.zoom,
            true,
            true,
        );
        // `MapItem.renderBiomePreviewMap(level, map)`.
        render_biome_preview(self.server, self.level, id);
        // `MapItemSavedData.addTargetDecoration(map, pos, "+", type)`.
        // `MapItem.applyNewSavedData` writes `MAP_ID` on the stack it was handed
        // (`MapItem`); 26.3 no longer restricts this to `Items.MAP`
        // (`ExplorationMapFunction`), so the given item is kept.
        let mut patch = DataComponentPatch::default();
        patch.set(mc_data::components::MAP_ID, DataComponent::MapId(id));
        add_target_decoration(&mut patch, at, decoration);
        Some(ItemStack { item, count: 1, patch })
    }
}

/// `MapItemSavedData.addTargetDecoration` (`MapItemSavedData`, 26.3): only
/// `withDecoration("+", entry)` on the `map_decorations` component. 26.2 also wrote the
/// `map_color` component from the type's colour; 26.3 sets no map colour here.
fn add_target_decoration(patch: &mut DataComponentPatch, at: BlockPos, ty: &MapDecorationType) {
    let entry = MapDecorationEntry {
        type_id: decoration::registry_id(ty),
        x: at.x as f64,
        z: at.z as f64,
        rotation: 180.0,
    };
    let mut decorations = match patch.get(mc_data::components::MAP_DECORATIONS) {
        Some(DataComponent::MapDecorations(list)) => list.clone(),
        _ => Vec::new(),
    };
    match decorations.iter_mut().find(|(key, _)| key == "+") {
        Some(slot) => slot.1 = entry,
        None => decorations.push(("+".to_string(), entry)),
    }
    patch.set(mc_data::components::MAP_DECORATIONS, DataComponent::MapDecorations(decorations));
}

/// `MapItem.renderBiomePreviewMap` (`MapItem`): the water outline and shore of
/// the 128×128 area the map shows, from the biomes of `level` (falling back to
/// `ChunkGenerator::uncached_noise_biome` for unloaded chunks).
pub fn render_biome_preview(server: &mut beichen_state::ServerState, level: LevelId, map_id: i32) {
    let (scale, center_x, center_z, dimension) = match super::data(server, map_id) {
        Some(d) => (1i32 << d.scale, d.x_center, d.z_center, d.dimension.clone()),
        None => return,
    };
    // `level.dimension() == data.dimension` (`MapItem`).
    if !same_dimension(&dimension, &server.worlds().levels[level.0 as usize].dimension) {
        return;
    }
    // `isBiomeWatery[row * 128 + column] = biome.is(BiomeTags.WATER_ON_MAP_OUTLINES)`
    // (`MapItem`, 26.3), sampled at `biomeSampleY = level.getSeaLevel()` with
    // `pos = ((startX + column) * scale, biomeSampleY, (startZ + row) * scale)`.
    let sea_level = server.worlds().levels[level.0 as usize].spec.sea_level;
    let start_x = center_x / scale - 64;
    let start_z = center_z / scale - 64;
    let mut watery = vec![false; 128 * 128];
    if let Some(watery_biomes) =
        mc_data::tags::sorted("minecraft:worldgen/biome", "minecraft:water_on_map_outlines")
    {
        let world = &server.worlds().levels[level.0 as usize].world;
        let locator = world.generator.as_ref().map(|g| g.locator());
        let qy = sea_level >> 2;
        let mut last_unloaded: Option<(i32, i32, bool)> = None;
        for row in 0..128 {
            let wz = (start_z + row) * scale;
            let qz = wz >> 2;
            for column in 0..128 {
                let wx = (start_x + column) * scale;
                let pos = BlockPos { x: wx, y: sea_level, z: wz };
                let is_watery = if let Some(biome) = world.biome_at(pos) {
                    watery_biomes.binary_search(&biome).is_ok()
                } else if let Some(loc) = locator.as_ref() {
                    let qx = wx >> 2;
                    if let Some((lx, lz, lw)) = last_unloaded
                        && lx == qx
                        && lz == qz
                    {
                        lw
                    } else {
                        let biome = loc.uncached_noise_biome(qx, qy, qz);
                        let lw = watery_biomes.binary_search(&biome).is_ok();
                        last_unloaded = Some((qx, qz, lw));
                        lw
                    }
                } else {
                    false
                };
                watery[(row * 128 + column) as usize] = is_watery;
            }
        }
    }
    let watery_at = |x: i32, z: i32| watery[(z * 128 + x) as usize];
    let Some(data) = super::data_mut(server, map_id) else { return };
    for mx in 1..127 {
        for mz in 1..127 {
            // `waterCount`: the watery neighbours of `(mx, mz)` (`MapItem`).
            let mut water_count = 0;
            for dx in -1..2 {
                for dz in -1..2 {
                    if (dx != 0 || dz != 0) && watery_at(mx + dx, mz + dz) {
                        water_count += 1;
                    }
                }
            }
            let mut brightness = Brightness::Lowest;
            let mut new_color = NONE;
            if watery_at(mx, mz) {
                new_color = COLOR_ORANGE;
                if water_count > 7 && mz % 2 == 0 {
                    // `Mth.sin(mz + 0.0F) * 7.0F`, truncated like the Java `(int)` cast.
                    let wave = (mx + (mth_sin(mz as f32) * 7.0) as i32) / 8 % 5;
                    match wave {
                        0 | 4 => brightness = Brightness::Low,
                        1 | 3 => brightness = Brightness::Normal,
                        2 => brightness = Brightness::High,
                        _ => {}
                    }
                } else if water_count > 7 {
                    new_color = NONE;
                } else if water_count > 5 {
                    brightness = Brightness::Normal;
                } else if water_count > 3 {
                    brightness = Brightness::Low;
                } else if water_count > 1 {
                    brightness = Brightness::Low;
                }
            } else if water_count > 0 {
                new_color = COLOR_BROWN;
                brightness = if water_count > 3 { Brightness::Normal } else { Brightness::Lowest };
            }
            // `data.setColor(mx, mz, newColor.getPackedId(brightness))`.
            if new_color != NONE {
                data.set_color(mx, mz, packed(new_color, brightness));
            }
        }
    }
}

/// `Mth.sin(float)` (`Mth`): `SIN[(int)(value * 10430.378F) & 65535]`. The worldgen
/// port's table is read at the centre of the index's bucket, so the index is the Java one.
fn mth_sin(value: f32) -> f32 {
    let index = (value * 10430.378_f32) as i32 & 65535;
    mc_worldgen::mth::sin((index as f64 + 0.5) / 10430.378_350_470_453)
}
