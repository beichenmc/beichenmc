//! Runtime block-render classification and item-name registry for `beichen-replay-wasm`.
//!
//! Replaces the old compile-time `build.rs` generator so the compiled `.wasm`
//! artifact embeds zero Mojang tables and instead ingests `<data-dir>/data/blocks.json`
//! and `<data-dir>/data/items.json` at runtime via [`load_blocks_json`] / [`load_items_json`].

use std::cell::RefCell;
use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde::Deserialize;

use crate::mesher::{
    CLASS_CUTOUT, CLASS_OPAQUE, CLASS_TRANSLUCENT, F_BIOME_FOLIAGE, F_BIOME_GRASS, F_BIOME_WATER,
    F_CROSS, F_EMISSIVE, F_FLUID, F_HALF_SLAB, F_THIN_LAYER,
};

// Atlas tile indices (16x8 = 128 tiles in `src/atlas.rs`).
const T_GRASS_TOP: u8 = 0;
const T_GRASS_SIDE: u8 = 1;
const T_DIRT: u8 = 2;
const T_STONE: u8 = 3;
const T_COBBLE: u8 = 4;
const T_DEEPSLATE: u8 = 5;
const T_BEDROCK: u8 = 6;
const T_SAND: u8 = 7;
const T_RED_SAND: u8 = 8;
const T_GRAVEL: u8 = 9;
const T_SANDSTONE: u8 = 10;
const T_TERRACOTTA: u8 = 11;
const T_OAK_PLANKS: u8 = 12;
const T_SPRUCE_PLANKS: u8 = 13;
const T_BIRCH_PLANKS: u8 = 14;
const T_DARK_PLANKS: u8 = 15;
const T_OAK_LOG: u8 = 16;
const T_LOG_TOP: u8 = 17;
const T_BIRCH_LOG: u8 = 18;
const T_DARK_LOG: u8 = 19;
const T_LEAVES: u8 = 20;
const T_CHERRY_LEAVES: u8 = 21;
const T_WATER: u8 = 22;
const T_LAVA: u8 = 23;
const T_SNOW: u8 = 24;
const T_ICE: u8 = 25;
const T_OBSIDIAN: u8 = 26;
const T_COAL_ORE: u8 = 27;
const T_IRON_ORE: u8 = 28;
const T_GOLD_ORE: u8 = 29;
const T_DIAMOND_ORE: u8 = 30;
const T_GEM_ORE: u8 = 31;
const T_CRAFT_TOP: u8 = 32;
const T_CRAFT_SIDE: u8 = 33;
const T_FURNACE: u8 = 34;
const T_CHEST: u8 = 35;
const T_TNT_SIDE: u8 = 36;
const T_TNT_TOP: u8 = 37;
const T_COBWEB: u8 = 38;
const T_GLASS: u8 = 39;
const T_WOOL: u8 = 40;
const T_BRICKS: u8 = 41;
const T_NETHERRACK: u8 = 42;
const T_SOUL_SAND: u8 = 43;
const T_BASALT: u8 = 44;
const T_END_STONE: u8 = 45;
const T_GLOWSTONE: u8 = 46;
const T_PLANT: u8 = 47;
const T_FIRE: u8 = 48;
const T_SOLID_NOISE: u8 = 49;
const T_MOSS: u8 = 50;
const T_PODZOL_SIDE: u8 = 51;
const T_MYCELIUM_TOP: u8 = 52;
const T_SNOW_GRASS_SIDE: u8 = 53;
const T_NETHER_BRICK: u8 = 54;
const T_PRISMARINE: u8 = 55;
const T_BOOKSHELF: u8 = 56;
const T_ANVIL: u8 = 57;
const T_TUFF: u8 = 58;
const T_GRANITE: u8 = 59;
const T_DIORITE: u8 = 60;
const T_ANDESITE: u8 = 61;
const T_CALCITE: u8 = 62;
const T_DRIPSTONE: u8 = 63;
const T_AMETHYST: u8 = 64;
const T_COBBLED_DEEPSLATE: u8 = 65;
const T_DEEPSLATE_TOP: u8 = 66;
const T_REDSTONE_ORE: u8 = 67;
const T_LAPIS_ORE: u8 = 68;
const T_COPPER_ORE: u8 = 69;
const T_DS_COAL_ORE: u8 = 70;
const T_DS_IRON_ORE: u8 = 71;
const T_DS_GOLD_ORE: u8 = 72;
const T_DS_DIAMOND_ORE: u8 = 73;
const T_DS_EMERALD_ORE: u8 = 74;
const T_DS_REDSTONE_ORE: u8 = 75;
const T_DS_LAPIS_ORE: u8 = 76;
const T_DS_COPPER_ORE: u8 = 77;
const T_GLOW_LICHEN: u8 = 78;
const T_SCULK: u8 = 79;
const T_SCULK_VEIN: u8 = 80;
const T_MAGMA: u8 = 81;
const T_CRIMSON_NYLIUM: u8 = 82;
const T_CRIMSON_NYLIUM_SIDE: u8 = 83;
const T_WARPED_NYLIUM: u8 = 84;
const T_WARPED_NYLIUM_SIDE: u8 = 85;
const T_NETHER_GOLD_ORE: u8 = 86;
const T_NETHER_QUARTZ_ORE: u8 = 87;
const T_ANCIENT_DEBRIS_SIDE: u8 = 88;
const T_ANCIENT_DEBRIS_TOP: u8 = 89;
const T_BLACKSTONE: u8 = 90;
const T_BLACKSTONE_TOP: u8 = 91;
const T_GILDED_BLACKSTONE: u8 = 92;
const T_POLISHED_BLACKSTONE_BRICKS: u8 = 93;
const T_SOUL_SOIL: u8 = 94;
const T_BASALT_TOP: u8 = 95;
const T_NETHER_WART_BLOCK: u8 = 96;
const T_WARPED_WART_BLOCK: u8 = 97;
const T_CRIMSON_STEM: u8 = 98;
const T_CRIMSON_STEM_TOP: u8 = 99;
const T_WARPED_STEM: u8 = 100;
const T_WARPED_STEM_TOP: u8 = 101;
const T_SHROOMLIGHT: u8 = 102;
const T_CRYING_OBSIDIAN: u8 = 103;
const T_BONE_SIDE: u8 = 104;
const T_BONE_TOP: u8 = 105;
const T_CRIMSON_ROOTS: u8 = 106;
const T_WARPED_ROOTS: u8 = 107;
const T_CRIMSON_FUNGUS: u8 = 108;
const T_WARPED_FUNGUS: u8 = 109;
const T_WEEPING_VINES: u8 = 110;
const T_TWISTING_VINES: u8 = 111;
const T_SOUL_FIRE: u8 = 112;
const T_BROWN_MUSHROOM: u8 = 113;
const T_RED_MUSHROOM: u8 = 114;
const T_CRIMSON_PLANKS: u8 = 115;
const T_WARPED_PLANKS: u8 = 116;
const T_RED_NETHER_BRICK: u8 = 117;
const T_SPAWNER: u8 = 118;
const T_TRIAL_SPAWNER_SIDE: u8 = 119;
const T_TRIAL_SPAWNER_TOP: u8 = 120;
const T_LEAF_LITTER: u8 = 121;
const T_WILDFLOWERS: u8 = 122;
const T_PINK_PETALS: u8 = 123;
const T_PODZOL_TOP: u8 = 124;
const T_DIRT_PATH_TOP: u8 = 125;
const T_COARSE_DIRT: u8 = 126;
const T_LILY_PAD: u8 = 127;

#[inline]
const fn pack(
    class: u8,
    top: u8,
    side: u8,
    bottom: u8,
    r: u8,
    g: u8,
    b: u8,
    flags: u8,
) -> u64 {
    (class as u64)
        | ((top as u64) << 8)
        | ((side as u64) << 16)
        | ((bottom as u64) << 24)
        | ((r as u64) << 32)
        | ((g as u64) << 40)
        | ((b as u64) << 48)
        | ((flags as u64) << 56)
}

#[derive(Default)]
struct RenderTables {
    block_render: Vec<u64>,
    item_names: Vec<String>,
}

thread_local! {
    static TABLES: RefCell<RenderTables> = RefCell::new(RenderTables::default());
}

const UNLOADED_FALLBACK: u64 = pack(
    CLASS_OPAQUE,
    T_SOLID_NOISE,
    T_SOLID_NOISE,
    T_SOLID_NOISE,
    180,
    180,
    180,
    0,
);

/// Look up the packed `u64` render descriptor for global block state `state`.
///
/// Before [`load_blocks_json`] is called, state `0` renders as air and any non-zero
/// state renders as a neutral opaque placeholder so unit tests without extracted
/// Mojang files on disk continue to mesh cleanly.
#[inline]
pub fn packed_desc(state: u16) -> u64 {
    TABLES.with(|t| {
        let t = t.borrow();
        if t.block_render.is_empty() {
            if state == 0 { 0 } else { UNLOADED_FALLBACK }
        } else {
            t.block_render.get(state as usize).copied().unwrap_or(0)
        }
    })
}

/// Look up the short vanilla item registry name (`"diamond_sword"`, etc.).
#[inline]
pub fn item_name(id: u16) -> String {
    TABLES.with(|t| {
        t.borrow()
            .item_names
            .get(id as usize)
            .cloned()
            .unwrap_or_default()
    })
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

fn classify(name: &str, phys: StatePhys, snowy: bool) -> u64 {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);

    if phys.is_air
        || short == "barrier"
        || short == "light"
        || short == "structure_void"
        || short == "moving_piston"
    {
        return 0;
    }

    let mc = phys.map_color;
    let mr = ((mc >> 16) & 0xFF) as u8;
    let mg = ((mc >> 8) & 0xFF) as u8;
    let mb = (mc & 0xFF) as u8;
    let (fr, fg, fb) = if mc != 0 { (mr, mg, mb) } else { (180, 180, 180) };
    let emissive = if phys.light_emission >= 10 || phys.emissive_rendering {
        F_EMISSIVE
    } else {
        0
    };

    if short == "water" || short == "bubble_column" {
        return pack(
            CLASS_TRANSLUCENT,
            T_WATER,
            T_WATER,
            T_WATER,
            255,
            255,
            255,
            F_BIOME_WATER | F_FLUID,
        );
    }
    if short == "lava" {
        return pack(
            CLASS_OPAQUE,
            T_LAVA,
            T_LAVA,
            T_LAVA,
            255,
            255,
            255,
            F_EMISSIVE | F_FLUID,
        );
    }

    match short {
        "grass_block" => {
            if snowy {
                return pack(
                    CLASS_OPAQUE,
                    T_SNOW,
                    T_SNOW_GRASS_SIDE,
                    T_DIRT,
                    255,
                    255,
                    255,
                    0,
                );
            }
            return pack(
                CLASS_OPAQUE,
                T_GRASS_TOP,
                T_GRASS_SIDE,
                T_DIRT,
                255,
                255,
                255,
                F_BIOME_GRASS,
            );
        }
        "podzol" => return pack(CLASS_OPAQUE, T_PODZOL_TOP, T_PODZOL_SIDE, T_DIRT, 255, 255, 255, 0),
        "mycelium" => return pack(CLASS_OPAQUE, T_MYCELIUM_TOP, T_DIRT, T_DIRT, 255, 255, 255, 0),
        "coarse_dirt" => return pack(CLASS_OPAQUE, T_COARSE_DIRT, T_COARSE_DIRT, T_COARSE_DIRT, 255, 255, 255, 0),
        "dirt_path" => return pack(CLASS_OPAQUE, T_DIRT_PATH_TOP, T_DIRT, T_DIRT, 255, 255, 255, 0),
        "dirt" | "rooted_dirt" | "farmland" | "mud" => {
            let tint = match short {
                "mud" => (90, 84, 92),
                "farmland" => (142, 95, 58),
                _ => (255, 255, 255),
            };
            return pack(
                CLASS_OPAQUE,
                T_DIRT,
                T_DIRT,
                T_DIRT,
                tint.0,
                tint.1,
                tint.2,
                0,
            );
        }
        "moss_block" => return pack(CLASS_OPAQUE, T_MOSS, T_MOSS, T_MOSS, 255, 255, 255, 0),
        "moss_carpet" => return pack(CLASS_OPAQUE, T_MOSS, T_MOSS, T_MOSS, 255, 255, 255, F_THIN_LAYER),
        "pale_moss_carpet" => return pack(CLASS_OPAQUE, T_MOSS, T_MOSS, T_MOSS, 152, 158, 152, F_THIN_LAYER),
        "leaf_litter" => {
            return pack(
                CLASS_CUTOUT,
                T_LEAF_LITTER,
                T_LEAF_LITTER,
                T_LEAF_LITTER,
                182,
                132,
                84,
                F_THIN_LAYER,
            );
        }
        "wildflowers" => {
            return pack(
                CLASS_CUTOUT,
                T_WILDFLOWERS,
                T_WILDFLOWERS,
                T_WILDFLOWERS,
                255,
                255,
                255,
                F_THIN_LAYER,
            );
        }
        "pink_petals" => {
            return pack(
                CLASS_CUTOUT,
                T_PINK_PETALS,
                T_PINK_PETALS,
                T_PINK_PETALS,
                255,
                255,
                255,
                F_THIN_LAYER,
            );
        }
        "lily_pad" => {
            return pack(
                CLASS_CUTOUT,
                T_LILY_PAD,
                T_LILY_PAD,
                T_LILY_PAD,
                255,
                255,
                255,
                F_THIN_LAYER | F_BIOME_FOLIAGE,
            );
        }
        "structure_void" | "barrier" | "light" => return 0,
        "stone" | "smooth_stone" | "infested_stone" => {
            return pack(CLASS_OPAQUE, T_STONE, T_STONE, T_STONE, 255, 255, 255, 0);
        }
        "andesite" | "polished_andesite" => {
            return pack(CLASS_OPAQUE, T_ANDESITE, T_ANDESITE, T_ANDESITE, 255, 255, 255, 0);
        }
        "granite" | "polished_granite" => {
            return pack(CLASS_OPAQUE, T_GRANITE, T_GRANITE, T_GRANITE, 255, 255, 255, 0);
        }
        "diorite" | "polished_diorite" => {
            return pack(CLASS_OPAQUE, T_DIORITE, T_DIORITE, T_DIORITE, 255, 255, 255, 0);
        }
        "calcite" => {
            return pack(CLASS_OPAQUE, T_CALCITE, T_CALCITE, T_CALCITE, 255, 255, 255, 0);
        }
        "tuff" | "polished_tuff" | "tuff_bricks" => {
            return pack(CLASS_OPAQUE, T_TUFF, T_TUFF, T_TUFF, 255, 255, 255, 0);
        }
        "dripstone_block" => {
            return pack(CLASS_OPAQUE, T_DRIPSTONE, T_DRIPSTONE, T_DRIPSTONE, 255, 255, 255, 0);
        }
        "amethyst_block" | "budding_amethyst" => {
            return pack(CLASS_OPAQUE, T_AMETHYST, T_AMETHYST, T_AMETHYST, 255, 255, 255, 0);
        }
        "sculk" | "sculk_catalyst" | "sculk_sensor" | "sculk_shrieker" => {
            return pack(CLASS_OPAQUE, T_SCULK, T_SCULK, T_SCULK, 255, 255, 255, 0);
        }
        "glow_lichen" => {
            return pack(
                CLASS_CUTOUT,
                T_GLOW_LICHEN,
                T_GLOW_LICHEN,
                T_GLOW_LICHEN,
                255,
                255,
                255,
                F_THIN_LAYER | F_EMISSIVE,
            );
        }
        "sculk_vein" => {
            return pack(
                CLASS_CUTOUT,
                T_SCULK_VEIN,
                T_SCULK_VEIN,
                T_SCULK_VEIN,
                255,
                255,
                255,
                F_THIN_LAYER,
            );
        }
        "cobblestone" | "mossy_cobblestone" => {
            let (r, g, b) = if short == "mossy_cobblestone" {
                (176, 206, 165)
            } else {
                (255, 255, 255)
            };
            return pack(CLASS_OPAQUE, T_COBBLE, T_COBBLE, T_COBBLE, r, g, b, 0);
        }
        "cobbled_deepslate" => {
            return pack(
                CLASS_OPAQUE,
                T_COBBLED_DEEPSLATE,
                T_COBBLED_DEEPSLATE,
                T_COBBLED_DEEPSLATE,
                255,
                255,
                255,
                0,
            );
        }
        "deepslate" | "polished_deepslate" | "infested_deepslate" => {
            return pack(
                CLASS_OPAQUE,
                T_DEEPSLATE_TOP,
                T_DEEPSLATE,
                T_DEEPSLATE_TOP,
                255,
                255,
                255,
                0,
            );
        }
        "bedrock" => return pack(CLASS_OPAQUE, T_BEDROCK, T_BEDROCK, T_BEDROCK, 255, 255, 255, 0),
        "sand" => return pack(CLASS_OPAQUE, T_SAND, T_SAND, T_SAND, 255, 255, 255, 0),
        "red_sand" => return pack(CLASS_OPAQUE, T_RED_SAND, T_RED_SAND, T_RED_SAND, 255, 255, 255, 0),
        "gravel" => return pack(CLASS_OPAQUE, T_GRAVEL, T_GRAVEL, T_GRAVEL, 255, 255, 255, 0),
        "clay" => return pack(CLASS_OPAQUE, T_TERRACOTTA, T_TERRACOTTA, T_TERRACOTTA, 166, 174, 188, 0),
        "sandstone" | "cut_sandstone" | "chiseled_sandstone" | "smooth_sandstone" => {
            return pack(CLASS_OPAQUE, T_SANDSTONE, T_SANDSTONE, T_SANDSTONE, 255, 255, 255, 0);
        }
        "red_sandstone" | "cut_red_sandstone" | "smooth_red_sandstone" => {
            return pack(CLASS_OPAQUE, T_SANDSTONE, T_SANDSTONE, T_SANDSTONE, 214, 124, 68, 0);
        }
        "snow_block" | "powder_snow" => {
            return pack(CLASS_OPAQUE, T_SNOW, T_SNOW, T_SNOW, 255, 255, 255, 0);
        }
        "snow" => {
            return pack(CLASS_OPAQUE, T_SNOW, T_SNOW, T_SNOW, 255, 255, 255, F_THIN_LAYER);
        }
        "ice" => return pack(CLASS_TRANSLUCENT, T_ICE, T_ICE, T_ICE, 255, 255, 255, 0),
        "packed_ice" | "blue_ice" => {
            let b = if short == "blue_ice" {
                (150, 198, 255)
            } else {
                (186, 218, 252)
            };
            return pack(CLASS_OPAQUE, T_ICE, T_ICE, T_ICE, b.0, b.1, b.2, 0);
        }
        "obsidian" => {
            return pack(CLASS_OPAQUE, T_OBSIDIAN, T_OBSIDIAN, T_OBSIDIAN, 255, 255, 255, emissive);
        }
        "crying_obsidian" | "respawn_anchor" => {
            return pack(
                CLASS_OPAQUE,
                T_CRYING_OBSIDIAN,
                T_CRYING_OBSIDIAN,
                T_CRYING_OBSIDIAN,
                255,
                255,
                255,
                F_EMISSIVE,
            );
        }
        "coal_ore" => return pack(CLASS_OPAQUE, T_COAL_ORE, T_COAL_ORE, T_COAL_ORE, 255, 255, 255, 0),
        "deepslate_coal_ore" => {
            return pack(CLASS_OPAQUE, T_DS_COAL_ORE, T_DS_COAL_ORE, T_DS_COAL_ORE, 255, 255, 255, 0);
        }
        "iron_ore" => return pack(CLASS_OPAQUE, T_IRON_ORE, T_IRON_ORE, T_IRON_ORE, 255, 255, 255, 0),
        "deepslate_iron_ore" => {
            return pack(CLASS_OPAQUE, T_DS_IRON_ORE, T_DS_IRON_ORE, T_DS_IRON_ORE, 255, 255, 255, 0);
        }
        "gold_ore" => return pack(CLASS_OPAQUE, T_GOLD_ORE, T_GOLD_ORE, T_GOLD_ORE, 255, 255, 255, 0),
        "nether_gold_ore" => {
            return pack(
                CLASS_OPAQUE,
                T_NETHER_GOLD_ORE,
                T_NETHER_GOLD_ORE,
                T_NETHER_GOLD_ORE,
                255,
                255,
                255,
                0,
            );
        }
        "nether_quartz_ore" => {
            return pack(
                CLASS_OPAQUE,
                T_NETHER_QUARTZ_ORE,
                T_NETHER_QUARTZ_ORE,
                T_NETHER_QUARTZ_ORE,
                255,
                255,
                255,
                0,
            );
        }
        "ancient_debris" => {
            return pack(
                CLASS_OPAQUE,
                T_ANCIENT_DEBRIS_TOP,
                T_ANCIENT_DEBRIS_SIDE,
                T_ANCIENT_DEBRIS_TOP,
                255,
                255,
                255,
                0,
            );
        }
        "deepslate_gold_ore" => {
            return pack(CLASS_OPAQUE, T_DS_GOLD_ORE, T_DS_GOLD_ORE, T_DS_GOLD_ORE, 255, 255, 255, 0);
        }
        "diamond_ore" => return pack(CLASS_OPAQUE, T_DIAMOND_ORE, T_DIAMOND_ORE, T_DIAMOND_ORE, 255, 255, 255, 0),
        "deepslate_diamond_ore" => {
            return pack(
                CLASS_OPAQUE,
                T_DS_DIAMOND_ORE,
                T_DS_DIAMOND_ORE,
                T_DS_DIAMOND_ORE,
                255,
                255,
                255,
                0,
            );
        }
        "emerald_ore" => return pack(CLASS_OPAQUE, T_GEM_ORE, T_GEM_ORE, T_GEM_ORE, 255, 255, 255, 0),
        "deepslate_emerald_ore" => {
            return pack(
                CLASS_OPAQUE,
                T_DS_EMERALD_ORE,
                T_DS_EMERALD_ORE,
                T_DS_EMERALD_ORE,
                255,
                255,
                255,
                0,
            );
        }
        "redstone_ore" => return pack(CLASS_OPAQUE, T_REDSTONE_ORE, T_REDSTONE_ORE, T_REDSTONE_ORE, 255, 255, 255, 0),
        "deepslate_redstone_ore" => {
            return pack(
                CLASS_OPAQUE,
                T_DS_REDSTONE_ORE,
                T_DS_REDSTONE_ORE,
                T_DS_REDSTONE_ORE,
                255,
                255,
                255,
                0,
            );
        }
        "lapis_ore" => return pack(CLASS_OPAQUE, T_LAPIS_ORE, T_LAPIS_ORE, T_LAPIS_ORE, 255, 255, 255, 0),
        "deepslate_lapis_ore" => {
            return pack(
                CLASS_OPAQUE,
                T_DS_LAPIS_ORE,
                T_DS_LAPIS_ORE,
                T_DS_LAPIS_ORE,
                255,
                255,
                255,
                0,
            );
        }
        "copper_ore" => return pack(CLASS_OPAQUE, T_COPPER_ORE, T_COPPER_ORE, T_COPPER_ORE, 255, 255, 255, 0),
        "deepslate_copper_ore" => {
            return pack(
                CLASS_OPAQUE,
                T_DS_COPPER_ORE,
                T_DS_COPPER_ORE,
                T_DS_COPPER_ORE,
                255,
                255,
                255,
                0,
            );
        }
        "magma_block" => return pack(CLASS_OPAQUE, T_MAGMA, T_MAGMA, T_MAGMA, 255, 255, 255, F_EMISSIVE),
        "crafting_table" => {
            return pack(CLASS_OPAQUE, T_CRAFT_TOP, T_CRAFT_SIDE, T_OAK_PLANKS, 255, 255, 255, 0);
        }
        "furnace" | "blast_furnace" | "smoker" => {
            return pack(CLASS_OPAQUE, T_STONE, T_FURNACE, T_STONE, 255, 255, 255, emissive);
        }
        "chest" | "trapped_chest" | "ender_chest" | "barrel" => {
            let tint = if short == "ender_chest" {
                (90, 120, 120)
            } else {
                (255, 255, 255)
            };
            return pack(CLASS_OPAQUE, T_OAK_PLANKS, T_CHEST, T_OAK_PLANKS, tint.0, tint.1, tint.2, 0);
        }
        "tnt" => return pack(CLASS_OPAQUE, T_TNT_TOP, T_TNT_SIDE, T_TNT_TOP, 255, 255, 255, 0),
        "spawner" => {
            return pack(CLASS_CUTOUT, T_SPAWNER, T_SPAWNER, T_SPAWNER, 255, 255, 255, 0);
        }
        "trial_spawner" => {
            return pack(
                CLASS_CUTOUT,
                T_TRIAL_SPAWNER_TOP,
                T_TRIAL_SPAWNER_SIDE,
                T_TRIAL_SPAWNER_TOP,
                255,
                255,
                255,
                0,
            );
        }
        "cobweb" => return pack(CLASS_CUTOUT, T_COBWEB, T_COBWEB, T_COBWEB, 255, 255, 255, F_CROSS),
        "fire" => return pack(CLASS_CUTOUT, T_FIRE, T_FIRE, T_FIRE, 255, 255, 255, F_CROSS | F_EMISSIVE),
        "soul_fire" => {
            return pack(CLASS_CUTOUT, T_SOUL_FIRE, T_SOUL_FIRE, T_SOUL_FIRE, 255, 255, 255, F_CROSS | F_EMISSIVE);
        }
        "bookshelf" => return pack(CLASS_OPAQUE, T_OAK_PLANKS, T_BOOKSHELF, T_OAK_PLANKS, 255, 255, 255, 0),
        "anvil" | "chipped_anvil" | "damaged_anvil" | "enchanting_table" => {
            return pack(CLASS_OPAQUE, T_ANVIL, T_ANVIL, T_ANVIL, 255, 255, 255, 0);
        }
        "netherrack" => return pack(CLASS_OPAQUE, T_NETHERRACK, T_NETHERRACK, T_NETHERRACK, 255, 255, 255, 0),
        "crimson_nylium" => {
            return pack(CLASS_OPAQUE, T_CRIMSON_NYLIUM, T_CRIMSON_NYLIUM_SIDE, T_NETHERRACK, 255, 255, 255, 0);
        }
        "warped_nylium" => {
            return pack(CLASS_OPAQUE, T_WARPED_NYLIUM, T_WARPED_NYLIUM_SIDE, T_NETHERRACK, 255, 255, 255, 0);
        }
        "soul_sand" => return pack(CLASS_OPAQUE, T_SOUL_SAND, T_SOUL_SAND, T_SOUL_SAND, 255, 255, 255, 0),
        "soul_soil" => return pack(CLASS_OPAQUE, T_SOUL_SOIL, T_SOUL_SOIL, T_SOUL_SOIL, 255, 255, 255, 0),
        "basalt" | "polished_basalt" | "smooth_basalt" => {
            return pack(CLASS_OPAQUE, T_BASALT_TOP, T_BASALT, T_BASALT_TOP, 255, 255, 255, 0);
        }
        "blackstone" | "polished_blackstone" | "chiseled_polished_blackstone" => {
            return pack(CLASS_OPAQUE, T_BLACKSTONE_TOP, T_BLACKSTONE, T_BLACKSTONE_TOP, 255, 255, 255, 0);
        }
        "gilded_blackstone" => {
            return pack(
                CLASS_OPAQUE,
                T_GILDED_BLACKSTONE,
                T_GILDED_BLACKSTONE,
                T_GILDED_BLACKSTONE,
                255,
                255,
                255,
                0,
            );
        }
        "polished_blackstone_bricks" | "cracked_polished_blackstone_bricks" => {
            return pack(
                CLASS_OPAQUE,
                T_POLISHED_BLACKSTONE_BRICKS,
                T_POLISHED_BLACKSTONE_BRICKS,
                T_POLISHED_BLACKSTONE_BRICKS,
                255,
                255,
                255,
                0,
            );
        }
        "nether_bricks" | "cracked_nether_bricks" | "chiseled_nether_bricks" | "nether_brick_fence" => {
            return pack(CLASS_OPAQUE, T_NETHER_BRICK, T_NETHER_BRICK, T_NETHER_BRICK, 255, 255, 255, 0);
        }
        "red_nether_bricks" => {
            return pack(CLASS_OPAQUE, T_RED_NETHER_BRICK, T_RED_NETHER_BRICK, T_RED_NETHER_BRICK, 255, 255, 255, 0);
        }
        "nether_wart_block" => {
            return pack(CLASS_OPAQUE, T_NETHER_WART_BLOCK, T_NETHER_WART_BLOCK, T_NETHER_WART_BLOCK, 255, 255, 255, 0);
        }
        "warped_wart_block" => {
            return pack(CLASS_OPAQUE, T_WARPED_WART_BLOCK, T_WARPED_WART_BLOCK, T_WARPED_WART_BLOCK, 255, 255, 255, 0);
        }
        "crimson_stem" | "stripped_crimson_stem" | "crimson_hyphae" | "stripped_crimson_hyphae" => {
            let top = if short.contains("hyphae") {
                T_CRIMSON_STEM
            } else {
                T_CRIMSON_STEM_TOP
            };
            return pack(CLASS_OPAQUE, top, T_CRIMSON_STEM, top, 255, 255, 255, 0);
        }
        "warped_stem" | "stripped_warped_stem" | "warped_hyphae" | "stripped_warped_hyphae" => {
            let top = if short.contains("hyphae") {
                T_WARPED_STEM
            } else {
                T_WARPED_STEM_TOP
            };
            return pack(CLASS_OPAQUE, top, T_WARPED_STEM, top, 255, 255, 255, 0);
        }
        "crimson_planks" => {
            return pack(CLASS_OPAQUE, T_CRIMSON_PLANKS, T_CRIMSON_PLANKS, T_CRIMSON_PLANKS, 255, 255, 255, 0);
        }
        "warped_planks" => {
            return pack(CLASS_OPAQUE, T_WARPED_PLANKS, T_WARPED_PLANKS, T_WARPED_PLANKS, 255, 255, 255, 0);
        }
        "shroomlight" => {
            return pack(CLASS_OPAQUE, T_SHROOMLIGHT, T_SHROOMLIGHT, T_SHROOMLIGHT, 255, 255, 255, F_EMISSIVE);
        }
        "bone_block" => return pack(CLASS_OPAQUE, T_BONE_TOP, T_BONE_SIDE, T_BONE_TOP, 255, 255, 255, 0),
        "crimson_roots" => {
            return pack(CLASS_CUTOUT, T_CRIMSON_ROOTS, T_CRIMSON_ROOTS, T_CRIMSON_ROOTS, 255, 255, 255, F_CROSS);
        }
        "warped_roots" | "nether_sprouts" => {
            return pack(CLASS_CUTOUT, T_WARPED_ROOTS, T_WARPED_ROOTS, T_WARPED_ROOTS, 255, 255, 255, F_CROSS);
        }
        "crimson_fungus" => {
            return pack(CLASS_CUTOUT, T_CRIMSON_FUNGUS, T_CRIMSON_FUNGUS, T_CRIMSON_FUNGUS, 255, 255, 255, F_CROSS);
        }
        "warped_fungus" => {
            return pack(CLASS_CUTOUT, T_WARPED_FUNGUS, T_WARPED_FUNGUS, T_WARPED_FUNGUS, 255, 255, 255, F_CROSS);
        }
        "weeping_vines" | "weeping_vines_plant" => {
            return pack(CLASS_CUTOUT, T_WEEPING_VINES, T_WEEPING_VINES, T_WEEPING_VINES, 255, 255, 255, F_CROSS);
        }
        "twisting_vines" | "twisting_vines_plant" => {
            return pack(CLASS_CUTOUT, T_TWISTING_VINES, T_TWISTING_VINES, T_TWISTING_VINES, 255, 255, 255, F_CROSS);
        }
        "brown_mushroom" => {
            return pack(CLASS_CUTOUT, T_BROWN_MUSHROOM, T_BROWN_MUSHROOM, T_BROWN_MUSHROOM, 255, 255, 255, F_CROSS);
        }
        "red_mushroom" | "nether_wart" => {
            return pack(CLASS_CUTOUT, T_RED_MUSHROOM, T_RED_MUSHROOM, T_RED_MUSHROOM, 255, 255, 255, F_CROSS);
        }
        "end_stone" | "end_stone_bricks" => {
            return pack(CLASS_OPAQUE, T_END_STONE, T_END_STONE, T_END_STONE, 255, 255, 255, 0);
        }
        "glowstone" | "sea_lantern" | "jack_o_lantern" => {
            let tint = match short {
                "sea_lantern" => (205, 245, 240),
                _ => (255, 255, 255),
            };
            return pack(
                CLASS_OPAQUE,
                T_GLOWSTONE,
                T_GLOWSTONE,
                T_GLOWSTONE,
                tint.0,
                tint.1,
                tint.2,
                F_EMISSIVE,
            );
        }
        "prismarine" | "prismarine_bricks" | "dark_prismarine" => {
            return pack(CLASS_OPAQUE, T_PRISMARINE, T_PRISMARINE, T_PRISMARINE, 255, 255, 255, 0);
        }
        _ => {}
    }

    if short.ends_with("_leaves") {
        if short == "cherry_leaves" {
            return pack(CLASS_CUTOUT, T_CHERRY_LEAVES, T_CHERRY_LEAVES, T_CHERRY_LEAVES, 255, 255, 255, 0);
        }
        if short == "spruce_leaves" {
            return pack(CLASS_CUTOUT, T_LEAVES, T_LEAVES, T_LEAVES, 97, 153, 97, 0);
        }
        if short == "birch_leaves" {
            return pack(CLASS_CUTOUT, T_LEAVES, T_LEAVES, T_LEAVES, 128, 167, 85, 0);
        }
        if short == "azalea_leaves" || short == "flowering_azalea_leaves" {
            return pack(CLASS_CUTOUT, T_LEAVES, T_LEAVES, T_LEAVES, 114, 168, 72, 0);
        }
        return pack(CLASS_CUTOUT, T_LEAVES, T_LEAVES, T_LEAVES, 255, 255, 255, F_BIOME_FOLIAGE);
    }

    if short.ends_with("_log") || short.ends_with("_wood") || short.ends_with("_stem") {
        let side = if short.contains("birch") {
            T_BIRCH_LOG
        } else if short.contains("spruce") || short.contains("dark_oak") || short.contains("mangrove") {
            T_DARK_LOG
        } else {
            T_OAK_LOG
        };
        let top = if short.ends_with("_wood") { side } else { T_LOG_TOP };
        return pack(CLASS_OPAQUE, top, side, top, 255, 255, 255, 0);
    }

    if short.ends_with("_planks") {
        let tile = if short.starts_with("spruce") {
            T_SPRUCE_PLANKS
        } else if short.starts_with("birch") {
            T_BIRCH_PLANKS
        } else if short.starts_with("dark_oak") || short.starts_with("mangrove") {
            T_DARK_PLANKS
        } else {
            T_OAK_PLANKS
        };
        let tint = if short.starts_with("acacia") {
            (228, 150, 96)
        } else if short.starts_with("cherry") {
            (242, 186, 186)
        } else if short.starts_with("jungle") {
            (218, 164, 128)
        } else {
            (255, 255, 255)
        };
        return pack(CLASS_OPAQUE, tile, tile, tile, tint.0, tint.1, tint.2, 0);
    }

    if short.ends_with("glass") || short.ends_with("glass_pane") {
        return pack(CLASS_TRANSLUCENT, T_GLASS, T_GLASS, T_GLASS, fr, fg, fb, 0);
    }

    if short.ends_with("_wool") || short.ends_with("_carpet") {
        let extra = if short.ends_with("_carpet") { F_THIN_LAYER } else { 0 };
        return pack(CLASS_OPAQUE, T_WOOL, T_WOOL, T_WOOL, fr, fg, fb, extra);
    }

    if short.ends_with("terracotta") || short.ends_with("concrete") {
        return pack(CLASS_OPAQUE, T_TERRACOTTA, T_TERRACOTTA, T_TERRACOTTA, fr, fg, fb, 0);
    }

    if short.contains("brick") {
        return pack(CLASS_OPAQUE, T_BRICKS, T_BRICKS, T_BRICKS, fr, fg, fb, 0);
    }

    if short.ends_with("_slab") {
        return pack(
            CLASS_OPAQUE,
            T_SOLID_NOISE,
            T_SOLID_NOISE,
            T_SOLID_NOISE,
            fr,
            fg,
            fb,
            F_HALF_SLAB,
        );
    }

    if short == "short_grass"
        || short == "tall_grass"
        || short == "short_dry_grass"
        || short == "tall_dry_grass"
        || short == "fern"
        || short == "large_fern"
        || short == "bush"
        || short == "firefly_bush"
        || short == "sweet_berry_bush"
        || short == "rose_bush"
        || short == "lilac"
        || short == "peony"
        || short == "sunflower"
        || short == "pitcher_plant"
        || short == "azalea"
        || short == "flowering_azalea"
        || short == "sugar_cane"
        || short == "vine"
        || short == "cave_vines"
        || short == "cave_vines_plant"
        || short == "pale_hanging_moss"
        || short.ends_with("_sapling")
        || short.contains("flower")
        || short == "poppy"
        || short == "dandelion"
        || short == "golden_dandelion"
        || short == "wither_rose"
        || short == "blue_orchid"
        || short == "allium"
        || short == "azure_bluet"
        || short.ends_with("_tulip")
        || short == "oxeye_daisy"
        || short == "cornflower"
        || short == "lily_of_the_valley"
        || short == "dead_bush"
        || short == "wheat"
        || short == "carrots"
        || short == "potatoes"
        || short == "beetroots"
        || short.ends_with("torch")
    {
        let grass_tint = if short == "short_grass"
            || short == "tall_grass"
            || short.contains("fern")
            || short == "bush"
            || short == "firefly_bush"
            || short == "sweet_berry_bush"
            || short == "azalea"
            || short == "flowering_azalea"
            || short == "sugar_cane"
            || short == "vine"
            || short.starts_with("cave_vines")
        {
            F_BIOME_GRASS
        } else {
            0
        };
        let (tr, tg, tb) = if grass_tint != 0 {
            (255, 255, 255)
        } else if short.ends_with("torch") {
            (255, 210, 95)
        } else if short == "short_dry_grass" || short == "tall_dry_grass" {
            (196, 174, 108)
        } else if short == "rose_bush" || short == "poppy" {
            (214, 56, 56)
        } else if short == "lilac" || short == "peony" {
            (218, 152, 212)
        } else if short == "sunflower" || short == "dandelion" || short == "golden_dandelion" {
            (242, 214, 62)
        } else {
            (fr, fg, fb)
        };
        let tile = if short.ends_with("torch") { T_FIRE } else { T_PLANT };
        return pack(CLASS_CUTOUT, tile, tile, tile, tr, tg, tb, F_CROSS | grass_tint | emissive);
    }

    if phys.solid_render || phys.blocks_motion {
        pack(
            CLASS_OPAQUE,
            T_SOLID_NOISE,
            T_SOLID_NOISE,
            T_SOLID_NOISE,
            fr,
            fg,
            fb,
            emissive,
        )
    } else if phys.has_fluid {
        pack(
            CLASS_TRANSLUCENT,
            T_WATER,
            T_WATER,
            T_WATER,
            255,
            255,
            255,
            F_BIOME_WATER | F_FLUID,
        )
    } else {
        pack(
            CLASS_CUTOUT,
            T_SOLID_NOISE,
            T_SOLID_NOISE,
            T_SOLID_NOISE,
            fr,
            fg,
            fb,
            F_THIN_LAYER | emissive,
        )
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

#[derive(Deserialize)]
#[serde(untagged)]
enum RawPropVal {
    Idx(usize),
    Str(String),
}

struct ParsedState {
    first_prop: Option<RawPropVal>,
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
            fn visit_str<E: de::Error>(self, _v: &str) -> Result<Self::Value, E> {
                Ok(FluidCheck(false))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(FluidCheck(true))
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
                let mut first_prop = None;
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
                        let Some(props) = seq.next_element::<Vec<RawPropVal>>()? else {
                            break;
                        };
                        first_prop = props.into_iter().next();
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
                Ok(ParsedState { first_prop, phys })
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

/// Parse `<data-dir>/data/blocks.json` and build the runtime block render table.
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
    let mut table = vec![0u64; max_state];
    for b in &header.blocks {
        let snowy_true_idx = if b.name == "minecraft:grass_block" && b.property_keys.first().map(String::as_str) == Some("snowy") {
            b.property_values
                .first()
                .and_then(|vals| vals.iter().position(|v| v == "true"))
        } else {
            None
        };
        for sid in b.state_min..=b.state_max {
            let Some(st) = states.get(sid) else {
                continue;
            };
            let snowy = snowy_true_idx.is_some_and(|want| match &st.first_prop {
                Some(RawPropVal::Idx(i)) => *i == want,
                Some(RawPropVal::Str(s)) => s == "true",
                None => false,
            });
            table[sid] = classify(&b.name, st.phys, snowy);
        }
    }
    let count = table.len();
    TABLES.with(|t| {
        t.borrow_mut().block_render = table;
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
    fn loads_blocks_and_items_from_runtime_json() {
        let blocks = br#"{
            "state_fields": ["props", "light", "solid_render", "blocks_motion", "air", "map_color", "emissive", "fluid"],
            "blocks": [
                {"name": "minecraft:air", "state_min": 0, "state_max": 0},
                {"name": "minecraft:grass_block", "property_keys": ["snowy"], "property_values": [["true", "false"]], "state_min": 1, "state_max": 2},
                {"name": "minecraft:lava", "state_min": 3, "state_max": 3}
            ],
            "states": [
                [[], 0, false, false, true, 0, false, "minecraft:empty"],
                [[0], 0, true, true, false, 0, false, "minecraft:empty"],
                [[1], 0, true, true, false, 0, false, "minecraft:empty"],
                [[], 15, true, true, false, 0, true, ["minecraft:lava", 8, true, false, false, false]]
            ]
        }"#;
        let items = br#"{"items": [{"id": 0, "name": "minecraft:air"}, {"id": 42, "name": "minecraft:diamond_sword"}]}"#;
        assert_eq!(load_blocks_json(blocks).unwrap(), 4);
        assert_eq!(load_items_json(items).unwrap(), 43);
        assert_eq!(packed_desc(0), 0);
        // State 1 = snowy grass (top = T_SNOW, flags = 0); State 2 = lush grass (top = T_GRASS_TOP, flags = F_BIOME_GRASS)
        assert_eq!((packed_desc(1) >> 8) & 0xFF, T_SNOW as u64);
        assert_eq!((packed_desc(2) >> 8) & 0xFF, T_GRASS_TOP as u64);
        assert_eq!((packed_desc(2) >> 56) & 0xFF, F_BIOME_GRASS as u64);
        assert_eq!((packed_desc(3) >> 8) & 0xFF, T_LAVA as u64);
        assert_eq!(item_name(42), "diamond_sword");
    }
}
