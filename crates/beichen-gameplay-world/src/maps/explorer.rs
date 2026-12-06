//! `ExplorationMapFunction.run` (`ExplorationMapFunction`)
//! for a trader's trade: `ServerLevel.findNearestMapStructure` from the trader (the loot origin),
//! `MapItem.create` at the structure, `MapItem.renderBiomePreviewMap` and
//! `MapItemSavedData.addTargetDecoration`.
//!
//! Deviation: the biome preview reads loaded chunks only. An unloaded chunk reads as plains
//! (`spawning::biome_at`), so a preview over unloaded terrain has no water outline.

use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_loot::{ExplorationMap, ExplorerMaps};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack, MapDecorationEntry};

use super::decoration::{self, MapDecorationType};
use super::locate;
use super::render::{packed, same_dimension, Brightness, COLOR_BROWN, COLOR_ORANGE, NONE};
use beichen_state::level::LevelId;

/// The loot origin of one trader (`LootContextParams.ORIGIN`): the server, the trader's
/// level and position. Answers that trader's explorer-map modifiers.
pub struct TraderExplorer<'a> {
    pub server: &'a mut beichen_state::ServerState,
    pub level: LevelId,
    pub origin: [f64; 3],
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
        let located = {
            let level = &self.server.worlds().levels[self.level.0 as usize];
            let generator = level.world.generator.as_ref()?;
            locate::find_nearest_map_structure(
                generator,
                &|chunk, structure| level.world.structure_referenced(chunk, structure),
                from,
                &spec.destination,
                spec.search_radius,
                spec.skip_existing,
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
/// the 128×128 area the map shows, from the biomes of `level`.
fn render_biome_preview(server: &mut beichen_state::ServerState, level: LevelId, map_id: i32) {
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
    for row in 0..128 {
        for column in 0..128 {
            let pos = BlockPos {
                x: (start_x + column) * scale,
                y: sea_level,
                z: (start_z + row) * scale,
            };
            watery[(row * 128 + column) as usize] =
                server.biome_is(level, pos, "minecraft:water_on_map_outlines");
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
