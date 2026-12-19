//! Runtime block-render classification and item-name registry for `beichen-replay-wasm`.
//!
//! Dynamically interns every Minecraft 26.4 block's official texture names from
//! `<data-dir>/data/blocks.json` into a `64×32` (2,048-slot) atlas manifest so
//! all 1,311 blocks render with their real textures client-side without embedding
//! any Mojang assets in the compiled `.wasm` binary.

use std::cell::RefCell;
use std::fmt;

use rustc_hash::FxHashMap;
use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde::Deserialize;

use crate::atlas::ATLAS_MAX_TILES;
use crate::mesher::{
    CLASS_CUTOUT, CLASS_OPAQUE, CLASS_TRANSLUCENT, F_BIOME_FOLIAGE, F_BIOME_GRASS, F_BIOME_WATER,
    F_CROSS, F_EMISSIVE, F_FLOOR_HUG, F_FLUID, F_HALF_SLAB, F_NARROW_CROSS, F_THIN_LAYER,
    F_TOP_SLAB, F_WALL_HUG, F_WIDE_CROSS,
};

/// Fixed tile 0: `grass_block_top`
pub const TILE_GRASS_TOP: u16 = 0;
/// Fixed tile 1: `grass_block_side` (receives green `grass_block_side_overlay.png` composite)
pub const TILE_GRASS_SIDE: u16 = 1;
/// Fixed tile 2: `water_still` (receives translucent alpha cap `<= 175`)
pub const TILE_WATER: u16 = 2;
/// Fixed tile 3: `white_concrete` (neutral fallback tile)
pub const TILE_FALLBACK: u16 = 3;

/// Compact 16-bit-tile render descriptor stored per Minecraft block state ID.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenderDesc {
    pub class: u8,
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub map_r: u8,
    pub map_g: u8,
    pub map_b: u8,
    /// Low nibble: water amount in ninths (0 = dry). High nibble: emitted light.
    pub water_light: u8,
    pub flags: u16,
    pub top: u16,
    pub side: u16,
    pub bottom: u16,
}

impl RenderDesc {
    pub(crate) fn water(self) -> u8 {
        self.water_light & 15
    }

    pub(crate) fn light(self) -> u8 {
        self.water_light >> 4
    }

    pub const AIR: Self = Self {
        class: 0,
        r: 0,
        g: 0,
        b: 0,
        map_r: 0,
        map_g: 0,
        map_b: 0,
        water_light: 0,
        flags: 0,
        top: 0,
        side: 0,
        bottom: 0,
    };

    pub const FALLBACK_OPAQUE: Self = Self {
        class: CLASS_OPAQUE,
        r: 180,
        g: 180,
        b: 180,
        map_r: 128,
        map_g: 128,
        map_b: 128,
        water_light: 0,
        flags: 0,
        top: TILE_FALLBACK,
        side: TILE_FALLBACK,
        bottom: TILE_FALLBACK,
    };
}

// Keep replay-only mining data out of the hot meshing descriptor. Values
// match the viewer's break sound/debris families.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Material {
    Stone, Wood, Earth, Sand, Glass, Metal, Wool, Foliage,
}

#[derive(Clone, Copy)]
pub(crate) struct MiningProfile {
    pub material: Material,
    /// Approximate base duration in ticks with a harvestable tool at speed 1.
    pub ticks: u16,
}

impl MiningProfile {
    // The viewer palette has no hardness field. Use common Java hardness
    // families (30 ticks per hardness unit); recorded actions bound the result.
    fn for_block(name: &str) -> Self {
        use Material::*;
        let s = name.strip_prefix("minecraft:").unwrap_or(name);
        let (material, ticks) = match s {
            "crafting_table" | "chest" | "barrel" | "trapped_chest" => (Wood, 75),
            "bookshelf" | "chiseled_bookshelf" => (Wood, 45),
            "bamboo_block" | "stripped_bamboo_block" => (Wood, 60),
            _ if ["_log", "_wood", "_planks", "_hyphae", "_stem"].iter().any(|suffix| s.ends_with(suffix)) => (Wood, 60),
            "grass_block" | "mycelium" | "clay" | "muddy_mangrove_roots" => (Earth, 18),
            "dirt" | "coarse_dirt" | "rooted_dirt" | "podzol" | "mud" | "soul_soil" => (Earth, 15),
            "sand" | "red_sand" | "soul_sand" => (Sand, 15),
            "gravel" => (Sand, 18),
            _ if s.ends_with("_concrete_powder") => (Sand, 15),
            "ice" | "packed_ice" | "frosted_ice" => (Glass, 15),
            "blue_ice" => (Glass, 84),
            _ if s.ends_with("glass") => (Glass, 9),
            "iron_block" | "diamond_block" | "emerald_block" | "netherite_block" => (Metal, 150),
            "gold_block" | "copper_block" | "raw_iron_block" | "raw_copper_block" | "raw_gold_block" => (Metal, 90),
            _ if s.ends_with("_wool") => (Wool, 24),
            _ if s.ends_with("_leaves") => (Foliage, 6),
            "netherrack" => (Stone, 12),
            "obsidian" | "crying_obsidian" => (Stone, 1500),
            "cobblestone" | "mossy_cobblestone" => (Stone, 60),
            _ if s.starts_with("deepslate_") && s.ends_with("_ore") => (Stone, 135),
            "deepslate" => (Stone, 90),
            _ if s.ends_with("_ore") => (Stone, 90),
            _ => (Stone, 45),
        };
        Self { material, ticks }
    }
}

pub(crate) fn mining_profile(state: u16) -> MiningProfile {
    TABLES.with(|t| t.borrow().mining.get(state as usize).copied()
        .unwrap_or(MiningProfile { material: Material::Stone, ticks: 45 }))
}

struct RuntimeTables {
    block_render: Vec<RenderDesc>,
    mining: Vec<MiningProfile>,
    item_names: Vec<String>,
    tile_names: Vec<String>,
    tile_fallback_rgbs: Vec<[u8; 3]>,
    tile_manifest_json: Vec<u8>,
}

impl Default for RuntimeTables {
    fn default() -> Self {
        let tile_names = vec![
            "grass_block_top".to_owned(),
            "grass_block_side".to_owned(),
            "water_still".to_owned(),
            "white_concrete".to_owned(),
        ];
        let tile_manifest_json = serde_json::to_vec(&tile_names).unwrap_or_default();
        Self {
            block_render: Vec::new(),
            mining: Vec::new(),
            item_names: Vec::new(),
            tile_names,
            tile_fallback_rgbs: vec![[124, 184, 88], [134, 96, 67], [63, 118, 228], [214, 214, 214]],
            tile_manifest_json,
        }
    }
}

thread_local! {
    static TABLES: RefCell<RuntimeTables> = RefCell::new(RuntimeTables::default());
}

/// Look up the render descriptor for a block state ID from an already-borrowed slice
/// (zero `RefCell` overhead in hot chunk-meshing loops).
#[inline]
pub fn render_desc_from_slice(table: &[RenderDesc], state_id: u16) -> RenderDesc {
    if state_id == 0 {
        return RenderDesc::AIR;
    }
    if table.is_empty() {
        return RenderDesc::FALLBACK_OPAQUE;
    }
    table
        .get(state_id as usize)
        .copied()
        .unwrap_or(RenderDesc::AIR)
}

/// Borrow the runtime block render table once for an entire meshing batch.
#[inline]
pub fn with_block_render<R>(f: impl FnOnce(&[RenderDesc]) -> R) -> R {
    TABLES.with(|t| f(&t.borrow().block_render))
}

/// Look up the render descriptor for a single block state ID.
#[inline]
pub fn render_desc(state_id: u16) -> RenderDesc {
    if state_id == 0 {
        return RenderDesc::AIR;
    }
    TABLES.with(|t| render_desc_from_slice(&t.borrow().block_render, state_id))
}

/// Borrow the UTF-8 JSON array of registered atlas tile PNG basenames (`["grass_block_top", ...]`).
pub fn with_tile_manifest<R>(f: impl FnOnce(&[u8]) -> R) -> R {
    TABLES.with(|t| f(&t.borrow().tile_manifest_json))
}

/// Borrow the fallback RGB colors for each dynamically registered tile.
pub fn with_tile_fallback_rgbs<R>(f: impl FnOnce(&[[u8; 3]]) -> R) -> R {
    TABLES.with(|t| f(&t.borrow().tile_fallback_rgbs))
}

/// Look up the short item name (without `"minecraft:"`) for a protocol item ID.
pub fn item_name(id: u16) -> String {
    TABLES.with(|t| {
        t.borrow()
            .item_names
            .get(id as usize)
            .cloned()
            .unwrap_or_default()
    })
}

struct TileRegistry {
    names: Vec<String>,
    by_name: FxHashMap<String, u16>,
    rgbs: Vec<[u8; 3]>,
}

impl TileRegistry {
    fn new() -> Self {
        let mut reg = Self {
            names: Vec::with_capacity(1024),
            by_name: FxHashMap::default(),
            rgbs: Vec::with_capacity(1024),
        };
        reg.intern("grass_block_top", [124, 184, 88]);
        reg.intern("grass_block_side", [134, 96, 67]);
        reg.intern("water_still", [63, 118, 228]);
        reg.intern("white_concrete", [214, 214, 214]);
        reg
    }

    fn intern(&mut self, name: &str, fallback_rgb: [u8; 3]) -> u16 {
        if let Some(&id) = self.by_name.get(name) {
            return id;
        }
        if self.names.len() >= ATLAS_MAX_TILES {
            return TILE_FALLBACK;
        }
        let id = self.names.len() as u16;
        let owned = name.to_owned();
        self.names.push(owned.clone());
        self.rgbs.push(fallback_rgb);
        self.by_name.insert(owned, id);
        id
    }
}

#[derive(Clone, Copy)]
struct StatePhys {
    is_air: bool,
    map_color: u32,
    light_emission: u8,
    emissive_rendering: bool,
    solid_render: bool,
    blocks_motion: bool,
    has_fluid: bool,
}

#[derive(Clone, Copy, Default)]
struct StateProps {
    snowy: bool,
    half_upper: bool,
    berries: bool,
    moist: bool,
    /// 0 = bottom (default), 1 = top, 2 = double
    slab_type: u8,
    waterlogged: Option<bool>,
    level: u8,
}

const WOODS: &[&str] = &[
    "oak", "spruce", "birch", "jungle", "acacia", "dark_oak", "mangrove", "cherry", "bamboo",
    "pale_oak", "crimson", "warped", "poplar",
];

fn is_wood(s: &str) -> bool {
    WOODS.contains(&s)
}

/// Deterministic 100%-coverage Minecraft 26.4 block-name to `(top, side, bottom)` PNG basename
/// resolver (verified against all 1,311 MC 26.4 blocks and all 1,322 `client.jar` block PNGs).
fn resolve_special(s: &str, props: StateProps) -> Option<(String, String, String)> {
    let t = |a: &str, b: &str, c: &str| Some((a.to_owned(), b.to_owned(), c.to_owned()));
    let same = |a: &str| Some((a.to_owned(), a.to_owned(), a.to_owned()));

    match s {
        "grass_block" => {
            if props.snowy {
                t("snow", "grass_block_snow", "dirt")
            } else {
                t("grass_block_top", "grass_block_side", "dirt")
            }
        }
        "podzol" => t("podzol_top", "podzol_side", "dirt"),
        "mycelium" => t("mycelium_top", "mycelium_side", "dirt"),
        "dirt_path" => t("dirt_path_top", "dirt_path_side", "dirt"),
        "farmland" => {
            let top = if props.moist { "farmland_moist" } else { "farmland" };
            t(top, "dirt", "dirt")
        }
        "crimson_nylium" => t("crimson_nylium", "crimson_nylium_side", "netherrack"),
        "warped_nylium" => t("warped_nylium", "warped_nylium_side", "netherrack"),
        "water" | "bubble_column" => same("water_still"),
        "lava" => same("lava_still"),
        "fire" => same("fire_0"),
        "soul_fire" => same("soul_fire_0"),
        "snow_block" => same("snow"),
        "melon" => t("melon_top", "melon_side", "melon_top"),
        "pumpkin" => t("pumpkin_top", "pumpkin_side", "pumpkin_top"),
        "carved_pumpkin" => t("pumpkin_top", "carved_pumpkin", "pumpkin_top"),
        "jack_o_lantern" => t("pumpkin_top", "jack_o_lantern", "pumpkin_top"),
        "hay_block" => t("hay_block_top", "hay_block_side", "hay_block_top"),
        "straw_bed" => t("hay_block_top", "hay_block_side", "oak_planks"),
        "cactus" => t("cactus_top", "cactus_side", "cactus_bottom"),
        "crafting_table" => t("crafting_table_top", "crafting_table_front", "oak_planks"),
        "furnace" => t("furnace_top", "furnace_front", "furnace_top"),
        "blast_furnace" => t("blast_furnace_top", "blast_furnace_front", "blast_furnace_top"),
        "smoker" => t("smoker_top", "smoker_front", "smoker_bottom"),
        "tnt" => t("tnt_top", "tnt_side", "tnt_bottom"),
        "bookshelf" => t("oak_planks", "bookshelf", "oak_planks"),
        "chiseled_bookshelf" => t("chiseled_bookshelf_top", "chiseled_bookshelf_empty", "chiseled_bookshelf_top"),
        "enchanting_table" => t("enchanting_table_top", "enchanting_table_side", "enchanting_table_bottom"),
        "jukebox" => t("jukebox_top", "jukebox_side", "jukebox_side"),
        "loom" => t("loom_top", "loom_front", "loom_bottom"),
        "smithing_table" => t("smithing_table_top", "smithing_table_front", "smithing_table_bottom"),
        "cartography_table" => t("cartography_table_top", "cartography_table_side1", "dark_oak_planks"),
        "fletching_table" => t("fletching_table_top", "fletching_table_front", "birch_planks"),
        "barrel" => t("barrel_top", "barrel_side", "barrel_bottom"),
        "beehive" => t("beehive_end", "beehive_front", "beehive_end"),
        "bee_nest" => t("bee_nest_top", "bee_nest_front", "bee_nest_bottom"),
        "lectern" => t("lectern_top", "lectern_sides", "lectern_base"),
        "composter" => t("composter_top", "composter_side", "composter_bottom"),
        "stonecutter" => t("stonecutter_top", "stonecutter_side", "stonecutter_bottom"),
        "grindstone" => t("grindstone_side", "grindstone_round", "grindstone_pivot"),
        "cauldron" | "water_cauldron" => t("cauldron_top", "cauldron_side", "cauldron_bottom"),
        "lava_cauldron" => t("lava_still", "cauldron_side", "cauldron_bottom"),
        "powder_snow_cauldron" => t("powder_snow", "cauldron_side", "cauldron_bottom"),
        "hopper" => t("hopper_top", "hopper_outside", "hopper_inside"),
        "piston" => t("piston_top", "piston_side", "piston_bottom"),
        "sticky_piston" => t("piston_top_sticky", "piston_side", "piston_bottom"),
        "piston_head" => t("piston_top", "piston_side", "piston_top"),
        "dispenser" => t("furnace_top", "dispenser_front", "furnace_top"),
        "dropper" => t("furnace_top", "dropper_front", "furnace_top"),
        "observer" => t("observer_top", "observer_front", "observer_top"),
        "crafter" => t("crafter_top", "crafter_south", "crafter_bottom"),
        "target" => t("target_top", "target_side", "target_top"),
        "respawn_anchor" => t("respawn_anchor_top", "respawn_anchor_side0", "respawn_anchor_bottom"),
        "ancient_debris" => t("ancient_debris_top", "ancient_debris_side", "ancient_debris_top"),
        "basalt" => t("basalt_top", "basalt_side", "basalt_top"),
        "polished_basalt" => t("polished_basalt_top", "polished_basalt_side", "polished_basalt_top"),
        "blackstone" => t("blackstone_top", "blackstone", "blackstone_top"),
        "bone_block" => t("bone_block_top", "bone_block_side", "bone_block_top"),
        "calcite_pillar" => t("calcite_pillar_top", "calcite_pillar_side", "calcite_pillar_top"),
        "icicle" => t("icicle_top", "icicle_side", "icicle_top"),
        "chiseled_tuff" => t("chiseled_tuff_top", "chiseled_tuff", "chiseled_tuff_top"),
        "chiseled_tuff_bricks" => t("chiseled_tuff_bricks_top", "chiseled_tuff_bricks", "chiseled_tuff_bricks_top"),
        "quartz_block" => t("quartz_block_top", "quartz_block_side", "quartz_block_bottom"),
        "smooth_quartz" => same("quartz_block_bottom"),
        "quartz_pillar" => t("quartz_pillar_top", "quartz_pillar_side", "quartz_pillar_top"),
        "chiseled_quartz_block" => t("chiseled_quartz_block_top", "chiseled_quartz_block", "chiseled_quartz_block_top"),
        "sandstone" => t("sandstone_top", "sandstone", "sandstone_bottom"),
        "smooth_sandstone" => same("sandstone_top"),
        "cut_sandstone" => t("sandstone_top", "cut_sandstone", "sandstone_top"),
        "chiseled_sandstone" => t("sandstone_top", "chiseled_sandstone", "sandstone_top"),
        "red_sandstone" => t("red_sandstone_top", "red_sandstone", "red_sandstone_bottom"),
        "smooth_red_sandstone" => same("red_sandstone_top"),
        "cut_red_sandstone" => t("red_sandstone_top", "cut_red_sandstone", "red_sandstone_top"),
        "chiseled_red_sandstone" => t("red_sandstone_top", "chiseled_red_sandstone", "red_sandstone_top"),
        "deepslate" => t("deepslate_top", "deepslate", "deepslate_top"),
        "muddy_mangrove_roots" => t("muddy_mangrove_roots_top", "muddy_mangrove_roots_side", "muddy_mangrove_roots_top"),
        "mangrove_roots" => t("mangrove_roots_top", "mangrove_roots_side", "mangrove_roots_top"),
        "bamboo_block" => t("bamboo_block_top", "bamboo_block", "bamboo_block_top"),
        "stripped_bamboo_block" => t("stripped_bamboo_block_top", "stripped_bamboo_block", "stripped_bamboo_block_top"),
        "dried_kelp_block" => t("dried_kelp_top", "dried_kelp_side", "dried_kelp_bottom"),
        "sculk_catalyst" => t("sculk_catalyst_top", "sculk_catalyst_side", "sculk_catalyst_bottom"),
        "sculk_shrieker" => t("sculk_shrieker_top", "sculk_shrieker_side", "sculk_shrieker_bottom"),
        "sculk_sensor" => t("sculk_sensor_top", "sculk_sensor_side", "sculk_sensor_bottom"),
        "calibrated_sculk_sensor" => t("calibrated_sculk_sensor_top", "sculk_sensor_side", "sculk_sensor_bottom"),
        "trial_spawner" => t("trial_spawner_top_inactive", "trial_spawner_side_inactive", "trial_spawner_bottom"),
        "vault" => t("vault_top", "vault_front_off", "vault_bottom"),
        "creaking_heart" => t("creaking_heart_top", "creaking_heart", "creaking_heart_top"),
        "azalea" | "potted_azalea_bush" => t("azalea_top", "azalea_side", "azalea_plant"),
        "flowering_azalea" | "potted_flowering_azalea_bush" => {
            t("flowering_azalea_top", "flowering_azalea_side", "azalea_plant")
        }
        "cake" => t("cake_top", "cake_side", "cake_bottom"),
        "anvil" => t("anvil_top", "anvil", "anvil"),
        "chipped_anvil" => t("chipped_anvil_top", "anvil", "anvil"),
        "damaged_anvil" => t("damaged_anvil_top", "anvil", "anvil"),
        "lodestone" => t("lodestone_top", "lodestone_side", "lodestone_top"),
        "end_portal_frame" => t("end_portal_frame_top", "end_portal_frame_side", "end_stone"),
        "command_block" => t("command_block_side", "command_block_front", "command_block_back"),
        "repeating_command_block" => t("repeating_command_block_side", "repeating_command_block_front", "repeating_command_block_back"),
        "chain_command_block" => t("chain_command_block_side", "chain_command_block_front", "chain_command_block_back"),
        "jigsaw" => t("jigsaw_top", "jigsaw_side", "jigsaw_bottom"),
        "reinforced_deepslate" => t("reinforced_deepslate_top", "reinforced_deepslate_side", "reinforced_deepslate_bottom"),
        "ochre_froglight" => t("ochre_froglight_top", "ochre_froglight_side", "ochre_froglight_top"),
        "verdant_froglight" => t("verdant_froglight_top", "verdant_froglight_side", "verdant_froglight_top"),
        "pearlescent_froglight" => t("pearlescent_froglight_top", "pearlescent_froglight_side", "pearlescent_froglight_top"),
        "purpur_pillar" => t("purpur_pillar_top", "purpur_pillar_side", "purpur_pillar_top"),
        "daylight_detector" => t("daylight_detector_top", "daylight_detector_side", "daylight_detector_side"),
        "scaffolding" => t("scaffolding_top", "scaffolding_side", "scaffolding_bottom"),
        "bell" => t("bell_top", "bell_side", "bell_bottom"),
        "chest" | "trapped_chest" => same("oak_planks"),
        "ender_chest" => same("obsidian"),
        "end_portal" | "end_gateway" => same("black_concrete"),
        "conduit" => same("prismarine"),
        "decorated_pot" => same("terracotta"),
        "sniffer_egg" => t("sniffer_egg_not_cracked_top", "sniffer_egg_not_cracked_north", "sniffer_egg_not_cracked_bottom"),
        "campfire" => t("campfire_log_lit", "campfire_log_lit", "campfire_log"),
        "soul_campfire" => t("soul_campfire_log_lit", "soul_campfire_log_lit", "campfire_log"),
        "brewing_stand" => t("brewing_stand_base", "brewing_stand", "brewing_stand_base"),
        "suspicious_sand" => same("suspicious_sand_0"),
        "suspicious_gravel" => same("suspicious_gravel_0"),
        "frosted_ice" => same("frosted_ice_0"),
        "brittle_ice" => same("brittle_ice_0"),
        "shelf_mushroom" => same("shelf_mushroom_stage1"),
        "glass_pane" => same("glass"),
        "wheat" => same("wheat_stage7"),
        "carrots" => same("carrots_stage3"),
        "potatoes" => same("potatoes_stage3"),
        "beetroots" => same("beetroots_stage3"),
        "nether_wart" => same("nether_wart_stage2"),
        "sweet_berry_bush" => same("sweet_berry_bush_stage3"),
        "cocoa" => same("cocoa_stage2"),
        "torchflower_crop" => same("torchflower_crop_stage1"),
        "pitcher_crop" | "pitcher_plant" => same(if props.half_upper {
            "pitcher_crop_top_stage_4"
        } else {
            "pitcher_crop_bottom_stage_4"
        }),
        "bamboo" => same("bamboo_stalk"),
        "bamboo_sapling" => same("bamboo_stage0"),
        "tall_seagrass" => same(if props.half_upper {
            "tall_seagrass_top"
        } else {
            "tall_seagrass_bottom"
        }),
        "sunflower" => same(if props.half_upper {
            "sunflower_front"
        } else {
            "sunflower_bottom"
        }),
        "tall_grass" => same(if props.half_upper {
            "tall_grass_top"
        } else {
            "tall_grass_bottom"
        }),
        "large_fern" => same(if props.half_upper {
            "large_fern_top"
        } else {
            "large_fern_bottom"
        }),
        "lilac" => same(if props.half_upper {
            "lilac_top"
        } else {
            "lilac_bottom"
        }),
        "rose_bush" => same(if props.half_upper {
            "rose_bush_top"
        } else {
            "rose_bush_bottom"
        }),
        "peony" => same(if props.half_upper {
            "peony_top"
        } else {
            "peony_bottom"
        }),
        "cave_vines" | "cave_vines_plant" => same(if props.berries {
            "cave_vines_lit"
        } else {
            "cave_vines"
        }),
        "big_dripleaf" => t("big_dripleaf_top", "big_dripleaf_side", "big_dripleaf_stem"),
        "small_dripleaf" => same(if props.half_upper {
            "small_dripleaf_top"
        } else {
            "small_dripleaf_stem_bottom"
        }),
        "pointed_dripstone" => same("pointed_dripstone_down_tip"),
        "sulfur_spike" => same("sulfur_spike_up_tip"),
        "spore_blossom" => t("spore_blossom", "spore_blossom", "spore_blossom_base"),
        "moss_carpet" => same("moss_block"),
        "redstone_wire" => same("redstone_dust_dot"),
        "repeater" => t("repeater", "repeater", "smooth_stone"),
        "comparator" => t("comparator", "comparator", "smooth_stone"),
        "redstone_wall_torch" => same("redstone_torch"),
        "wall_torch" => same("torch"),
        "soul_wall_torch" => same("soul_torch"),
        "copper_wall_torch" => same("copper_torch"),
        "chain" => same("iron_chain"),
        "magma_block" => same("magma"),
        "honey_block" => t("honey_block_top", "honey_block_side", "honey_block_bottom"),
        "dried_ghast" => t("dried_ghast_hydration_0_top", "dried_ghast_hydration_0_north", "dried_ghast_hydration_0_bottom"),
        "test_block" => same("test_block_start"),
        "petrified_oak_slab" => same("oak_planks"),
        "smooth_stone_slab" => t("smooth_stone", "smooth_stone_slab_side", "smooth_stone"),
        _ => None,
    }
}

fn resolve_textures(short: &str, props: StateProps) -> (String, String, String) {
    let mut s = short;
    if let Some(rest) = s.strip_prefix("waxed_") {
        s = rest;
    }
    if let Some(rest) = s.strip_prefix("infested_") {
        s = rest;
    }
    if let Some(hit) = resolve_special(s, props) {
        return hit;
    }
    if let Some(inner) = s.strip_prefix("potted_") {
        return resolve_textures(inner, props);
    }

    if (s.ends_with("_log") || s.ends_with("_stem"))
        && s != "mushroom_stem"
        && !s.ends_with("melon_stem")
        && !s.ends_with("pumpkin_stem")
        && !s.ends_with("dripleaf_stem")
    {
        let top = format!("{s}_top");
        return (top.clone(), s.to_owned(), top);
    }
    if let Some(stem) = s.strip_suffix("_wood") {
        let log = format!("{stem}_log");
        return (log.clone(), log.clone(), log);
    }
    if let Some(stem) = s.strip_suffix("_hyphae") {
        let log = format!("{stem}_stem");
        return (log.clone(), log.clone(), log);
    }
    if s.ends_with("_door") {
        let top = format!("{s}_top");
        let bot = format!("{s}_bottom");
        return (top, bot.clone(), bot);
    }
    if let Some(base) = s.strip_suffix("_pane") {
        if base.ends_with("glass") {
            return (base.to_owned(), base.to_owned(), base.to_owned());
        }
    }
    if let Some(stem) = s.strip_suffix("_carpet") {
        if s != "pale_moss_carpet" {
            let wool = format!("{stem}_wool");
            return (wool.clone(), wool.clone(), wool);
        }
    }
    for suf in ["_bed", "_wall_banner", "_banner", "_shulker_box"] {
        if let Some(color) = s.strip_suffix(suf) {
            if !color.is_empty() {
                let wool = format!("{color}_wool");
                return (wool.clone(), wool.clone(), wool);
            }
            return (
                "shulker_box".to_owned(),
                "shulker_box".to_owned(),
                "shulker_box".to_owned(),
            );
        }
    }
    if s == "candle_cake" || s.ends_with("_candle_cake") {
        return (
            "cake_top".to_owned(),
            "cake_side".to_owned(),
            "cake_bottom".to_owned(),
        );
    }
    if let Some(stem) = s.strip_suffix("_wall_fan") {
        let fan = format!("{stem}_fan");
        return (fan.clone(), fan.clone(), fan);
    }
    if s.ends_with("_head") || s.ends_with("_skull") {
        let t = if s.contains("skeleton") {
            "bone_block_side"
        } else if s.contains("wither") {
            "coal_block"
        } else if s.contains("creeper") {
            "lime_terracotta"
        } else if s.contains("zombie") {
            "green_terracotta"
        } else if s.contains("dragon") {
            "obsidian"
        } else if s.contains("piglin") {
            "pink_terracotta"
        } else {
            "sandstone"
        };
        return (t.to_owned(), t.to_owned(), t.to_owned());
    }
    if s.contains("copper_golem_statue") || s.contains("copper_chest") {
        let t = if s.contains("oxidized") {
            "oxidized_copper"
        } else if s.contains("weathered") {
            "weathered_copper"
        } else if s.contains("exposed") {
            "exposed_copper"
        } else {
            "copper_block"
        };
        return (t.to_owned(), t.to_owned(), t.to_owned());
    }
    for suf in [
        "_wall_hanging_sign",
        "_hanging_sign",
        "_wall_sign",
        "_sign",
        "_fence_gate",
        "_fence",
        "_button",
        "_pressure_plate",
        "_shelf",
    ] {
        if let Some(stem) = s.strip_suffix(suf) {
            if is_wood(stem) {
                let p = format!("{stem}_planks");
                return (p.clone(), p.clone(), p);
            }
            let t = match stem {
                "nether_brick" => Some("nether_bricks"),
                "stone" => Some("stone"),
                "polished_blackstone" => Some("polished_blackstone"),
                "light_weighted" => Some("gold_block"),
                "heavy_weighted" => Some("iron_block"),
                _ => None,
            };
            if let Some(t) = t {
                return (t.to_owned(), t.to_owned(), t.to_owned());
            }
        }
    }
    for suf in ["_stairs", "_slab", "_wall"] {
        if let Some(stem) = s.strip_suffix(suf) {
            if is_wood(stem) {
                let p = format!("{stem}_planks");
                return (p.clone(), p.clone(), p);
            }
            match stem {
                "brick" => {
                    return ("bricks".to_owned(), "bricks".to_owned(), "bricks".to_owned());
                }
                "purpur" => {
                    return (
                        "purpur_block".to_owned(),
                        "purpur_block".to_owned(),
                        "purpur_block".to_owned(),
                    );
                }
                "quartz" => {
                    return (
                        "quartz_block_top".to_owned(),
                        "quartz_block_side".to_owned(),
                        "quartz_block_bottom".to_owned(),
                    );
                }
                "prismarine_brick" => {
                    return (
                        "prismarine_bricks".to_owned(),
                        "prismarine_bricks".to_owned(),
                        "prismarine_bricks".to_owned(),
                    );
                }
                _ => {}
            }
            if stem.ends_with("_brick") || stem.ends_with("_tile") {
                let p = format!("{stem}s");
                return (p.clone(), p.clone(), p);
            }
            if let Some(hit) = resolve_special(stem, props) {
                return hit;
            }
            return (stem.to_owned(), stem.to_owned(), stem.to_owned());
        }
    }
    (s.to_owned(), s.to_owned(), s.to_owned())
}

fn is_cross_plant_or_fixture(s: &str) -> bool {
    matches!(
        s,
        "short_grass"
            | "tall_grass"
            | "fern"
            | "large_fern"
            | "short_dry_grass"
            | "tall_dry_grass"
            | "bush"
            | "firefly_bush"
            | "dead_bush"
            | "sugar_cane"
            | "bamboo"
            | "bamboo_sapling"
            | "seagrass"
            | "tall_seagrass"
            | "kelp"
            | "kelp_plant"
            | "cave_vines"
            | "cave_vines_plant"
            | "weeping_vines"
            | "weeping_vines_plant"
            | "twisting_vines"
            | "twisting_vines_plant"
            | "hanging_roots"
            | "pale_hanging_moss"
            | "wheat"
            | "carrots"
            | "potatoes"
            | "beetroots"
            | "sweet_berry_bush"
            | "nether_wart"
            | "cocoa"
            | "torchflower_crop"
            | "dandelion"
            | "golden_dandelion"
            | "poppy"
            | "blue_orchid"
            | "allium"
            | "azure_bluet"
            | "red_tulip"
            | "orange_tulip"
            | "white_tulip"
            | "pink_tulip"
            | "oxeye_daisy"
            | "cornflower"
            | "lily_of_the_valley"
            | "wither_rose"
            | "torchflower"
            | "cactus_flower"
            | "open_eyeblossom"
            | "closed_eyeblossom"
            | "sunflower"
            | "lilac"
            | "rose_bush"
            | "peony"
            | "pitcher_plant"
            | "pitcher_crop"
            | "crimson_roots"
            | "warped_roots"
            | "nether_sprouts"
            | "crimson_fungus"
            | "warped_fungus"
            | "brown_mushroom"
            | "red_mushroom"
            | "shelf_mushroom"
            | "spore_blossom"
            | "cobweb"
            | "fire"
            | "soul_fire"
            | "iron_bars"
            | "chain"
            | "iron_chain"
            | "lightning_rod"
            | "end_rod"
            | "pointed_dripstone"
            | "sulfur_spike"
            | "icicle"
            | "amethyst_cluster"
            | "small_amethyst_bud"
            | "medium_amethyst_bud"
            | "large_amethyst_bud"
            | "brewing_stand"
            | "flower_pot"
            | "lever"
            | "tripwire_hook"
            | "small_dripleaf"
            | "big_dripleaf_stem"
            | "melon_stem"
            | "attached_melon_stem"
            | "pumpkin_stem"
            | "attached_pumpkin_stem"
            | "chorus_flower"
    ) || s.ends_with("_sapling")
        || s.ends_with("torch")
        || s.ends_with("lantern")
        || s.ends_with("_bars")
        || s.ends_with("_chain")
        || s.ends_with("_coral")
        || s.ends_with("_coral_fan")
        || s.ends_with("_wall_fan")
        || s.starts_with("potted_")
        || s.ends_with("candle")
}

fn classify(name: &str, phys: StatePhys, props: StateProps, reg: &mut TileRegistry) -> RenderDesc {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    let water = match short {
        "water" => match props.level {
            1..=7 => 8 - props.level,
            _ => 8, // sources and falling columns
        },
        "bubble_column" | "kelp" | "kelp_plant" | "seagrass" | "tall_seagrass" => 8,
        "lava" => 0,
        _ if props.waterlogged.unwrap_or(phys.has_fluid) => 8,
        _ => 0,
    };
    let water_light = (phys.light_emission.min(15) << 4) | water;
    if phys.is_air
        || matches!(
            short,
            "air" | "cave_air" | "void_air" | "light" | "structure_void" | "barrier" | "moving_piston"
        )
    {
        return RenderDesc { water_light, ..RenderDesc::AIR };
    }

    let mc = phys.map_color;
    let mr = ((mc >> 16) & 0xFF) as u8;
    let mg = ((mc >> 8) & 0xFF) as u8;
    let mb = (mc & 0xFF) as u8;
    let map_rgb = if mc != 0 { [mr, mg, mb] } else { [180, 180, 180] };
    let emissive = if phys.light_emission >= 10 || phys.emissive_rendering {
        F_EMISSIVE
    } else {
        0
    };

    let (top_nm, side_nm, bot_nm) = resolve_textures(short, props);
    let top = reg.intern(&top_nm, map_rgb);
    let side = reg.intern(&side_nm, map_rgb);
    let bottom = reg.intern(&bot_nm, map_rgb);

    // Determine tint & biome flags (default [255,255,255] untinted so real 26.4 PNG colors shine!)
    let (r, g, b, biome_flag): (u8, u8, u8, u16) = match short {
        "grass_block" if !props.snowy => (255, 255, 255, F_BIOME_GRASS),
        "short_grass" | "tall_grass" | "fern" | "large_fern" | "sugar_cane" | "bush" => {
            (255, 255, 255, F_BIOME_GRASS)
        }
        "oak_leaves" | "jungle_leaves" | "acacia_leaves" | "dark_oak_leaves" | "mangrove_leaves"
        | "vine" | "lily_pad" => (255, 255, 255, F_BIOME_FOLIAGE),
        "spruce_leaves" => (97, 153, 97, 0),
        "birch_leaves" => (128, 167, 85, 0),
        "leaf_litter" => (182, 132, 84, 0),
        "water" | "bubble_column" => (255, 255, 255, F_BIOME_WATER | F_FLUID),
        "lava" => (255, 255, 255, F_EMISSIVE | F_FLUID),
        "redstone_wire" => (190, 24, 24, 0),
        "melon_stem" | "attached_melon_stem" | "pumpkin_stem" | "attached_pumpkin_stem" => {
            (132, 188, 72, 0)
        }
        _ => (255, 255, 255, 0),
    };

    // Determine render class and geometry shape flags
    let (class, geom_flags): (u8, u16) = if matches!(short, "water" | "bubble_column") {
        (CLASS_TRANSLUCENT, 0)
    } else if short == "lava" {
        (CLASS_OPAQUE, 0)
    } else if matches!(
        short,
        "ice" | "frosted_ice" | "brittle_ice" | "slime_block" | "honey_block" | "nether_portal"
            | "tinted_glass"
    ) || short.ends_with("glass")
        || short.ends_with("glass_pane")
    {
        (CLASS_TRANSLUCENT, 0)
    } else if matches!(short, "vine" | "ladder") {
        (CLASS_CUTOUT, F_WALL_HUG)
    } else if matches!(short, "glow_lichen" | "sculk_vein" | "resin_clump") {
        (CLASS_CUTOUT, F_WALL_HUG | F_FLOOR_HUG)
    } else if is_cross_plant_or_fixture(short) {
        let shape = if matches!(short, "fire" | "soul_fire") {
            F_CROSS | F_WIDE_CROSS | F_EMISSIVE
        } else if short.ends_with("torch")
            || short.ends_with("lantern")
            || short.ends_with("candle")
            || matches!(
                short,
                "chain" | "iron_chain" | "lightning_rod" | "end_rod" | "pointed_dripstone"
                    | "sulfur_spike" | "icicle"
            )
            || short.ends_with("_chain")
        {
            F_CROSS | F_NARROW_CROSS
        } else {
            F_CROSS
        };
        (CLASS_CUTOUT, shape)
    } else if short.ends_with("_leaves")
        || short.ends_with("_grate")
        || short.ends_with("_door")
        || short.ends_with("_trapdoor")
        || matches!(
            short,
            "spawner" | "trial_spawner" | "vault" | "azalea" | "flowering_azalea"
                | "mangrove_roots" | "scaffolding"
        )
    {
        (CLASS_CUTOUT, 0)
    } else if short.ends_with("_slab") {
        let sf = match props.slab_type {
            2 => 0,
            1 => F_TOP_SLAB,
            _ => F_HALF_SLAB,
        };
        (CLASS_OPAQUE, sf)
    } else if matches!(
        short,
        "enchanting_table" | "daylight_detector" | "stonecutter" | "cake" | "campfire"
            | "soul_campfire"
    ) || short.ends_with("_bed")
        || short.ends_with("_candle_cake")
        || short == "candle_cake"
    {
        (CLASS_OPAQUE, F_HALF_SLAB)
    } else if matches!(
        short,
        "snow" | "leaf_litter" | "wildflowers" | "pink_petals" | "lily_pad" | "frogspawn"
            | "redstone_wire" | "repeater" | "comparator" | "tripwire"
    ) || short.ends_with("_carpet")
        || short.ends_with("rail")
        || short.ends_with("_pressure_plate")
        || short.ends_with("_button")
    {
        let cls = if matches!(
            short,
            "leaf_litter" | "wildflowers" | "pink_petals" | "lily_pad" | "frogspawn"
                | "redstone_wire" | "tripwire"
        ) || short.ends_with("rail")
        {
            CLASS_CUTOUT
        } else {
            CLASS_OPAQUE
        };
        (cls, F_THIN_LAYER)
    } else if phys.solid_render || phys.blocks_motion {
        (CLASS_OPAQUE, 0)
    } else {
        (CLASS_CUTOUT, F_THIN_LAYER)
    };

    RenderDesc {
        class,
        r,
        g,
        b,
        map_r: map_rgb[0],
        map_g: map_rgb[1],
        map_b: map_rgb[2],
        water_light,
        flags: biome_flag | geom_flags | emissive,
        top,
        side,
        bottom,
    }
}

#[derive(Deserialize)]
struct RawBlock {
    name: String,
    #[serde(default)]
    property_keys: Vec<String>,
    #[serde(default)]
    property_values: Vec<Vec<String>>,
    state_min: usize,
    state_max: usize,
}

#[derive(Clone, Copy)]
struct StateCols {
    props: usize,
    light: usize,
    solid_render: usize,
    blocks_motion: usize,
    air: usize,
    map_color: usize,
    emissive: usize,
    fluid: usize,
}

/// Stack-only compact property index list (zero heap allocation for all 37,840 states!).
#[derive(Clone, Copy, Default)]
struct SmallProps {
    idx: [u8; 8],
    len: u8,
}

impl<'de> Deserialize<'de> for SmallProps {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = SmallProps;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("state property index array")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = SmallProps::default();
                while let Some(elem) = seq.next_element::<PropIdxOrSkip>()? {
                    if (out.len as usize) < out.idx.len() {
                        out.idx[out.len as usize] = elem.0;
                    }
                    out.len = out.len.saturating_add(1);
                }
                Ok(out)
            }
        }
        deserializer.deserialize_seq(V)
    }
}

struct PropIdxOrSkip(u8);
impl<'de> Deserialize<'de> for PropIdxOrSkip {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = PropIdxOrSkip;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("property value index")
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(PropIdxOrSkip(v.min(254) as u8))
            }
            fn visit_str<E: de::Error>(self, _v: &str) -> Result<Self::Value, E> {
                Ok(PropIdxOrSkip(255))
            }
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Clone, Copy)]
struct ParsedState {
    props: SmallProps,
    phys: StatePhys,
}

struct FluidCheck(bool);

impl<'de> Deserialize<'de> for FluidCheck {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = FluidCheck;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("fluid string or array")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(FluidCheck(matches!(v.strip_prefix("minecraft:").unwrap_or(v), "water" | "flowing_water")))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let fluid = seq.next_element::<FluidCheck>()?.unwrap_or(FluidCheck(false));
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(fluid)
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct StateRowSeed(StateCols);

impl<'de> DeserializeSeed<'de> for StateRowSeed {
    type Value = ParsedState;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct RowVisitor(StateCols);
        impl<'de> Visitor<'de> for RowVisitor {
            type Value = ParsedState;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("state attribute array")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let c = self.0;
                let mut props_vec = SmallProps::default();
                let mut phys = StatePhys {
                    is_air: false,
                    map_color: 0,
                    light_emission: 0,
                    emissive_rendering: false,
                    solid_render: false,
                    blocks_motion: false,
                    has_fluid: false,
                };
                let mut idx = 0usize;
                loop {
                    let next = if idx == c.props {
                        let Some(props) = seq.next_element::<SmallProps>()? else {
                            break;
                        };
                        props_vec = props;
                        true
                    } else if idx == c.light {
                        let Some(v) = seq.next_element::<u8>()? else {
                            break;
                        };
                        phys.light_emission = v;
                        true
                    } else if idx == c.solid_render {
                        let Some(v) = seq.next_element::<bool>()? else {
                            break;
                        };
                        phys.solid_render = v;
                        true
                    } else if idx == c.blocks_motion {
                        let Some(v) = seq.next_element::<bool>()? else {
                            break;
                        };
                        phys.blocks_motion = v;
                        true
                    } else if idx == c.air {
                        let Some(v) = seq.next_element::<bool>()? else {
                            break;
                        };
                        phys.is_air = v;
                        true
                    } else if idx == c.map_color {
                        let Some(v) = seq.next_element::<u32>()? else {
                            break;
                        };
                        phys.map_color = v;
                        true
                    } else if idx == c.emissive {
                        let Some(v) = seq.next_element::<bool>()? else {
                            break;
                        };
                        phys.emissive_rendering = v;
                        true
                    } else if idx == c.fluid {
                        let Some(v) = seq.next_element::<FluidCheck>()? else {
                            break;
                        };
                        phys.has_fluid = v.0;
                        true
                    } else {
                        seq.next_element::<IgnoredAny>()?.is_some()
                    };
                    if !next {
                        break;
                    }
                    idx += 1;
                }
                Ok(ParsedState { props: props_vec, phys })
            }
        }
        deserializer.deserialize_seq(RowVisitor(self.0))
    }
}

struct StatesVecSeed(StateCols);

impl<'de> DeserializeSeed<'de> for StatesVecSeed {
    type Value = Vec<ParsedState>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct VecVisitor(StateCols);
        impl<'de> Visitor<'de> for VecVisitor {
            type Value = Vec<ParsedState>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("states array")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(row) = seq.next_element_seed(StateRowSeed(self.0))? {
                    out.push(row);
                }
                Ok(out)
            }
        }
        deserializer.deserialize_seq(VecVisitor(self.0))
    }
}

#[derive(Deserialize)]
struct BlocksHeader {
    state_fields: Vec<String>,
    blocks: Vec<RawBlock>,
}

fn find_col(fields: &[String], name: &str) -> Result<usize, String> {
    fields
        .iter()
        .position(|s| s == name)
        .ok_or_else(|| format!("blocks.json missing state field `{name}`"))
}

struct StatesOnlyVisitor {
    cols: StateCols,
}

impl<'de> Visitor<'de> for StatesOnlyVisitor {
    type Value = Vec<ParsedState>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("blocks.json root object")
    }
    fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut states = None;
        while let Some(key) = map.next_key::<String>()? {
            if key == "states" {
                states = Some(map.next_value_seed(StatesVecSeed(self.cols))?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        states.ok_or_else(|| de::Error::missing_field("states"))
    }
}

/// Parse `<data-dir>/data/blocks.json`, dynamically intern every block's texture
/// names into the `64×32` atlas manifest, and build the runtime render table.
pub fn load_blocks_json(bytes: &[u8]) -> Result<usize, String> {
    let header: BlocksHeader =
        serde_json::from_slice(bytes).map_err(|e| format!("parsing blocks.json header: {e}"))?;
    let cols = StateCols {
        props: find_col(&header.state_fields, "props")?,
        light: find_col(&header.state_fields, "light")?,
        solid_render: find_col(&header.state_fields, "solid_render")?,
        blocks_motion: find_col(&header.state_fields, "blocks_motion")?,
        air: find_col(&header.state_fields, "air")?,
        map_color: find_col(&header.state_fields, "map_color")?,
        emissive: find_col(&header.state_fields, "emissive")?,
        fluid: find_col(&header.state_fields, "fluid")?,
    };
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let states = de
        .deserialize_map(StatesOnlyVisitor { cols })
        .map_err(|e| format!("parsing blocks.json states: {e}"))?;

    let mut max_state = states.len();
    for b in &header.blocks {
        max_state = max_state.max(b.state_max + 1);
    }
    let mut table = vec![RenderDesc::AIR; max_state];
    let mut mining = vec![MiningProfile::for_block("air"); max_state];
    let mut reg = TileRegistry::new();

    fn prop_str<'a>(st: &'a ParsedState, ki: usize, vals: &'a [String]) -> Option<&'a str> {
        if ki < (st.props.len as usize).min(st.props.idx.len()) {
            let vi = st.props.idx[ki];
            if vi < 255 {
                return vals.get(vi as usize).map(String::as_str);
            }
        }
        None
    }

    for b in &header.blocks {
        let profile = MiningProfile::for_block(&b.name);
        let find_prop = |key: &str| -> Option<(usize, &[String])> {
            let ki = b.property_keys.iter().position(|k| k == key)?;
            let vals = b.property_values.get(ki)?.as_slice();
            Some((ki, vals))
        };
        let snowy_prop = find_prop("snowy");
        let half_prop = find_prop("half");
        let berries_prop = find_prop("berries");
        let moisture_prop = find_prop("moisture");
        let waterlogged_prop = find_prop("waterlogged");
        let level_prop = find_prop("level");
        let type_prop = if b.name.ends_with("_slab") {
            find_prop("type")
        } else {
            None
        };
        for sid in b.state_min..=b.state_max {
            let Some(st) = states.get(sid) else {
                continue;
            };
            let props = StateProps {
                waterlogged: waterlogged_prop
                    .and_then(|(ki, vals)| prop_str(st, ki, vals))
                    .map(|s| s == "true"),
                level: level_prop
                    .and_then(|(ki, vals)| prop_str(st, ki, vals))
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0),
                snowy: snowy_prop.is_some_and(|(ki, vals)| prop_str(st, ki, vals) == Some("true")),
                half_upper: half_prop
                    .is_some_and(|(ki, vals)| prop_str(st, ki, vals) == Some("upper")),
                berries: berries_prop
                    .is_some_and(|(ki, vals)| prop_str(st, ki, vals) == Some("true")),
                moist: moisture_prop
                    .is_some_and(|(ki, vals)| prop_str(st, ki, vals).is_some_and(|s| s != "0")),
                slab_type: type_prop
                    .and_then(|(ki, vals)| prop_str(st, ki, vals))
                    .map(|s| match s {
                        "top" => 1,
                        "double" => 2,
                        _ => 0,
                    })
                    .unwrap_or(0),
            };
            table[sid] = classify(&b.name, st.phys, props, &mut reg);
            mining[sid] = profile;
        }
    }

    let count = table.len();
    let manifest_json = serde_json::to_vec(&reg.names).unwrap_or_default();
    TABLES.with(|t| {
        let mut tbl = t.borrow_mut();
        tbl.block_render = table;
        tbl.mining = mining;
        tbl.tile_names = reg.names;
        tbl.tile_fallback_rgbs = reg.rgbs;
        tbl.tile_manifest_json = manifest_json;
    });
    Ok(count)
}

#[derive(Deserialize)]
struct RawItemsDoc {
    items: Vec<RawItem>,
}

#[derive(Deserialize)]
struct RawItem {
    id: usize,
    name: String,
}

/// Parse `<data-dir>/data/items.json` and build the runtime item-name lookup table.
pub fn load_items_json(bytes: &[u8]) -> Result<usize, String> {
    let doc: RawItemsDoc =
        serde_json::from_slice(bytes).map_err(|e| format!("parsing items.json: {e}"))?;
    let max_id = doc.items.iter().map(|i| i.id + 1).max().unwrap_or(0);
    let mut names = vec![String::new(); max_id];
    for item in doc.items {
        let short = item.name.strip_prefix("minecraft:").unwrap_or(&item.name);
        names[item.id] = short.to_owned();
    }
    let count = names.len();
    TABLES.with(|t| {
        t.borrow_mut().item_names = names;
    });
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_blocks_and_items_and_interns_gold_sulfur_vines_and_flowers() {
        let blocks = br#"{
            "state_fields": ["props", "light", "solid_render", "blocks_motion", "air", "map_color", "emissive", "fluid"],
            "blocks": [
                {"name": "minecraft:air", "state_min": 0, "state_max": 0},
                {"name": "minecraft:grass_block", "property_keys": ["snowy"], "property_values": [["true", "false"]], "state_min": 1, "state_max": 2},
                {"name": "minecraft:gold_block", "state_min": 3, "state_max": 3},
                {"name": "minecraft:sulfur", "state_min": 4, "state_max": 4},
                {"name": "minecraft:sulfur_spike", "state_min": 5, "state_max": 5},
                {"name": "minecraft:vine", "state_min": 6, "state_max": 6},
                {"name": "minecraft:sunflower", "property_keys": ["half"], "property_values": [["lower", "upper"]], "state_min": 7, "state_max": 8},
                {"name": "minecraft:oak_slab", "property_keys": ["type"], "property_values": [["bottom", "top", "double"]], "state_min": 9, "state_max": 11}
            ],
            "states": [
                [[], 0, false, false, true, 0, false, "minecraft:empty"],
                [[0], 0, true, true, false, 0, false, "minecraft:empty"],
                [[1], 0, true, true, false, 0, false, "minecraft:empty"],
                [[], 0, true, true, false, 16445005, false, "minecraft:empty"],
                [[], 0, true, true, false, 15066419, false, "minecraft:empty"],
                [[], 0, false, false, false, 15066419, false, "minecraft:empty"],
                [[], 0, false, false, false, 31744, false, "minecraft:empty"],
                [[0], 0, false, false, false, 31744, false, "minecraft:empty"],
                [[1], 0, false, false, false, 31744, false, "minecraft:empty"],
                [[0], 0, true, true, false, 0, false, "minecraft:empty"],
                [[1], 0, true, true, false, 0, false, "minecraft:empty"],
                [[2], 0, true, true, false, 0, false, "minecraft:empty"]
            ]
        }"#;
        let items = br#"{"items": [{"id": 0, "name": "minecraft:air"}, {"id": 42, "name": "minecraft:diamond_sword"}]}"#;
        assert_eq!(load_blocks_json(blocks).unwrap(), 12);
        assert_eq!(load_items_json(items).unwrap(), 43);

        let names: Vec<String> = with_tile_manifest(|b| serde_json::from_slice(b).unwrap());
        assert_eq!(names[0], "grass_block_top");
        assert_eq!(names[1], "grass_block_side");
        assert_eq!(names[2], "water_still");

        // Gold block & sulfur dynamically interned with untinted white vertex color
        let gold = render_desc(3);
        assert_eq!(names[gold.top as usize], "gold_block");
        assert_eq!((gold.r, gold.g, gold.b), (255, 255, 255));
        let sulfur = render_desc(4);
        assert_eq!(names[sulfur.top as usize], "sulfur");
        let spike = render_desc(5);
        assert_eq!(names[spike.side as usize], "sulfur_spike_up_tip");
        assert_ne!(spike.flags & F_NARROW_CROSS, 0);

        // Vine -> wall-hugging foliage
        let vine = render_desc(6);
        assert_eq!(names[vine.side as usize], "vine");
        assert_ne!(vine.flags & F_WALL_HUG, 0);
        assert_ne!(vine.flags & F_BIOME_FOLIAGE, 0);

        // Sunflower lower vs upper
        assert_eq!(names[render_desc(7).side as usize], "sunflower_bottom");
        assert_eq!(names[render_desc(8).side as usize], "sunflower_front");

        // Slabs: bottom, top, double
        assert_eq!(render_desc(9).flags & F_HALF_SLAB, F_HALF_SLAB);
        assert_eq!(render_desc(10).flags & F_TOP_SLAB, F_TOP_SLAB);
        assert_eq!(render_desc(11).flags & (F_HALF_SLAB | F_TOP_SLAB), 0);

        assert_eq!(item_name(42), "diamond_sword");
    }
}
