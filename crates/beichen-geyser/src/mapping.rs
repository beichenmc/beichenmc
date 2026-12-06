//! Deterministic Java 26.3 <-> Bedrock Edition block, item, entity, biome, and text mappings
//! built directly on top of `mc-data` static tables.
//!
//! Uses Bedrock's official FNV-1a 32-bit block-state runtime hashing (`block_network_ids_hashed = true`)
//! so every vanilla Java 26.3 block state resolves in O(1) array indexing without shipping a
//! multi-megabyte external blob!

use std::sync::LazyLock;

use mc_data::block::BlockState;
use mc_data::entity::EntityType;
use mc_data::item::Item;
use mc_nbt::Tag;
use mc_protocol::text::Text;

use crate::proto::nbt::bedrock_block_state_hash;
use crate::proto::packets::ItemRegistryEntry;

/// Player eye-height offset between Java (feet `y`) and Bedrock (`MovePlayer`/`StartGame` eye `y`).
pub const PLAYER_EYE_HEIGHT: f32 = 1.62;

/// Global cached mapping tables derived once from `mc-data`.
pub struct BedrockMappings {
    /// Indexed by Java `BlockState(u16)` -> Bedrock FNV-1a 32-bit runtime ID (`u32`).
    block_runtime_ids: Vec<u32>,
    /// Precomputed Bedrock air runtime ID.
    pub air_runtime_id: u32,
    /// Precomputed Bedrock stone runtime ID (fallback).
    pub stone_runtime_id: u32,
    /// `ItemRegistry` entries advertised to Bedrock clients during login.
    pub item_registry: Vec<ItemRegistryEntry>,
    /// Indexed by Java `Item(u16)` -> Bedrock network item ID (`i32`).
    java_item_to_bedrock: Vec<i32>,
    /// Indexed by Java `EntityType(u16)` -> Bedrock entity identifier string.
    java_entity_to_bedrock: Vec<&'static str>,
}

static GLOBAL_MAPPINGS: LazyLock<BedrockMappings> = LazyLock::new(BedrockMappings::build);

impl BedrockMappings {
    pub fn global() -> &'static Self {
        &GLOBAL_MAPPINGS
    }

    fn build() -> Self {
        let air_runtime_id = bedrock_block_state_hash("minecraft:air", &[]) as u32;
        let stone_runtime_id = bedrock_block_state_hash("minecraft:stone", &[]) as u32;

        // Build O(1) Java BlockState -> Bedrock FNV-1a runtime ID table.
        let total_states = mc_data::block::BlockState::count();
        let mut block_runtime_ids = vec![stone_runtime_id; total_states];
        for (id, slot) in block_runtime_ids.iter_mut().enumerate() {
            let bs = BlockState(id as u16);
            let java_name = bs.block().name();
            let bedrock_name = map_java_block_name(java_name);
            *slot = bedrock_block_state_hash(bedrock_name, &[]) as u32;
        }

        // Build Java Item -> Bedrock ItemRegistry entries.
        let total_items = Item::count();
        let mut item_registry = Vec::with_capacity(total_items);
        let mut java_item_to_bedrock = vec![0i32; total_items];
        for (id, slot) in java_item_to_bedrock.iter_mut().enumerate() {
            let item = Item(id as u16);
            let name = map_java_item_name(item.name());
            let runtime_id = if id == 0 { 0i16 } else { id as i16 };
            *slot = i32::from(runtime_id);
            if id > 0 {
                item_registry.push(ItemRegistryEntry {
                    name: name.to_string(),
                    runtime_id,
                    component_based: false,
                });
            }
        }

        // Build Java EntityType -> Bedrock entity identifier table.
        let total_entities = EntityType::count();
        let mut java_entity_to_bedrock = vec!["minecraft:pig"; total_entities];
        for (id, slot) in java_entity_to_bedrock.iter_mut().enumerate() {
            let et = EntityType(id as u16);
            *slot = map_java_entity_name(et.name());
        }

        Self {
            block_runtime_ids,
            air_runtime_id,
            stone_runtime_id,
            item_registry,
            java_item_to_bedrock,
            java_entity_to_bedrock,
        }
    }

    /// Translate a Java 26.3 global block-state ID into a Bedrock FNV-1a runtime ID.
    #[inline]
    pub fn java_block_state_to_bedrock(&self, java_state_id: i32) -> u32 {
        self.block_runtime_ids
            .get(java_state_id as usize)
            .copied()
            .unwrap_or(self.stone_runtime_id)
    }

    /// Translate a Java 26.3 item ID into a Bedrock network item ID.
    #[inline]
    pub fn java_item_to_bedrock(&self, java_item_id: i32) -> i32 {
        self.java_item_to_bedrock
            .get(java_item_id as usize)
            .copied()
            .unwrap_or(0)
    }

    /// Translate a Java 26.3 entity type ID into a Bedrock entity identifier.
    #[inline]
    pub fn java_entity_to_bedrock(&self, java_entity_type: i32) -> &'static str {
        self.java_entity_to_bedrock
            .get(java_entity_type as usize)
            .copied()
            .unwrap_or("minecraft:pig")
    }
}

/// Normalize Java 26.3 block registry names where Bedrock uses a different identifier.
pub fn map_java_block_name(java: &str) -> &str {
    match java {
        "minecraft:cave_air" | "minecraft:void_air" => "minecraft:air",
        "minecraft:snow_block" => "minecraft:snow",
        "minecraft:snow" => "minecraft:snow_layer",
        "minecraft:terracotta" => "minecraft:hardened_clay",
        "minecraft:nether_bricks" => "minecraft:nether_brick",
        "minecraft:bricks" => "minecraft:brick_block",
        "minecraft:cobweb" => "minecraft:web",
        "minecraft:note_block" => "minecraft:noteblock",
        "minecraft:spawner" => "minecraft:mob_spawner",
        "minecraft:end_stone_bricks" => "minecraft:end_bricks",
        "minecraft:magma_block" => "minecraft:magma",
        "minecraft:red_nether_bricks" => "minecraft:red_nether_brick",
        "minecraft:slime_block" => "minecraft:slime",
        "minecraft:jack_o_lantern" => "minecraft:lit_pumpkin",
        "minecraft:melon" => "minecraft:melon_block",
        "minecraft:lily_pad" => "minecraft:waterlily",
        "minecraft:sugar_cane" => "minecraft:reeds",
        "minecraft:dead_bush" => "minecraft:deadbush",
        "minecraft:tall_grass" => "minecraft:tallgrass",
        "minecraft:poppy" => "minecraft:red_flower",
        "minecraft:dandelion" => "minecraft:yellow_flower",
        other => other,
    }
}

/// Normalize Java 26.3 item names to Bedrock item identifiers.
pub fn map_java_item_name(java: &str) -> &str {
    match java {
        "minecraft:oak_boat" => "minecraft:oak_boat",
        "minecraft:totem_of_undying" => "minecraft:totem_of_undying",
        other => map_java_block_name(other),
    }
}

/// Normalize Java 26.3 entity type names to Bedrock actor identifiers.
pub fn map_java_entity_name(java: &str) -> &'static str {
    match java {
        "minecraft:experience_orb" => "minecraft:xp_orb",
        "minecraft:experience_bottle" => "minecraft:xp_bottle",
        "minecraft:eye_of_ender" => "minecraft:eye_of_ender_signal",
        "minecraft:firework_rocket" => "minecraft:fireworks_rocket",
        "minecraft:fishing_bobber" => "minecraft:fishing_hook",
        "minecraft:item_frame" => "minecraft:frame",
        "minecraft:glow_item_frame" => "minecraft:glow_frame",
        "minecraft:lightning_bolt" => "minecraft:lightning_bolt",
        "minecraft:potion" => "minecraft:splash_potion",
        "minecraft:spectral_arrow" => "minecraft:arrow",
        "minecraft:tnt" => "minecraft:tnt",
        "minecraft:end_crystal" => "minecraft:ender_crystal",
        "minecraft:snow_golem" => "minecraft:snow_golem",
        "minecraft:iron_golem" => "minecraft:iron_golem",
        "minecraft:zombified_piglin" => "minecraft:zombie_pigman",
        "minecraft:zombie" => "minecraft:zombie",
        "minecraft:skeleton" => "minecraft:skeleton",
        "minecraft:creeper" => "minecraft:creeper",
        "minecraft:spider" => "minecraft:spider",
        "minecraft:enderman" => "minecraft:enderman",
        "minecraft:cow" => "minecraft:cow",
        "minecraft:pig" => "minecraft:pig",
        "minecraft:sheep" => "minecraft:sheep",
        "minecraft:chicken" => "minecraft:chicken",
        "minecraft:horse" => "minecraft:horse",
        "minecraft:wolf" => "minecraft:wolf",
        "minecraft:villager" => "minecraft:villager_v2",
        "minecraft:arrow" => "minecraft:arrow",
        "minecraft:item" => "minecraft:item",
        "minecraft:player" => "minecraft:player",
        _ => "minecraft:pig",
    }
}

/// Map Java dimension identifier (`minecraft:overworld`, `minecraft:the_nether`, `minecraft:the_end`)
/// to Bedrock dimension ID (`0`, `1`, `2`).
pub fn java_dimension_to_bedrock(dim: &str) -> i32 {
    match dim {
        "minecraft:the_nether" => 1,
        "minecraft:the_end" => 2,
        _ => 0,
    }
}

/// Map Java biome registry name to Bedrock legacy integer biome ID.
pub fn java_biome_to_bedrock(name: &str) -> u32 {
    match name {
        "minecraft:ocean" => 0,
        "minecraft:plains" => 1,
        "minecraft:desert" => 2,
        "minecraft:windswept_hills" => 3,
        "minecraft:forest" => 4,
        "minecraft:taiga" => 5,
        "minecraft:swamp" => 6,
        "minecraft:river" => 7,
        "minecraft:nether_wastes" => 8,
        "minecraft:the_end" => 9,
        "minecraft:snowy_plains" => 12,
        "minecraft:beach" => 16,
        "minecraft:jungle" => 21,
        "minecraft:birch_forest" => 27,
        "minecraft:dark_forest" => 29,
        "minecraft:savanna" => 35,
        "minecraft:badlands" => 37,
        "minecraft:meadow" => 177,
        _ => 1, // Plains fallback
    }
}

/// Convert a Java 26.3 `mc_protocol::text::Text` (or raw NBT `Tag`) into Bedrock legacy `§` text!
pub fn java_text_to_bedrock_legacy(text: &Text) -> String {
    let tag = text.to_nbt();
    let mut out = String::new();
    render_nbt_text(&tag, &mut out, 0);
    out
}

fn render_nbt_text(tag: &Tag, out: &mut String, depth: usize) {
    if depth > 32 {
        return;
    }
    match tag {
        Tag::String(s) => out.push_str(s),
        Tag::List(items) => {
            for item in &items.0 {
                render_nbt_text(item, out, depth + 1);
            }
        }
        Tag::Compound(c) => {
            if let Some(Tag::String(col)) = c.get("color")
                && let Some(code) = color_name_to_legacy(col)
            {
                out.push('§');
                out.push(code);
            }
            if matches!(c.get("bold"), Some(Tag::Byte(1))) {
                out.push_str("§l");
            }
            if matches!(c.get("italic"), Some(Tag::Byte(1))) {
                out.push_str("§o");
            }
            if matches!(c.get("underlined"), Some(Tag::Byte(1))) {
                out.push_str("§n");
            }
            if matches!(c.get("strikethrough"), Some(Tag::Byte(1))) {
                out.push_str("§m");
            }
            if matches!(c.get("obfuscated"), Some(Tag::Byte(1))) {
                out.push_str("§k");
            }
            if let Some(Tag::String(t)) = c.get("text") {
                out.push_str(t);
            } else if let Some(Tag::String(key)) = c.get("translate") {
                if let Some(Tag::String(fb)) = c.get("fallback") {
                    out.push_str(fb);
                } else {
                    out.push_str(key);
                }
            }
            if let Some(extra) = c.get("extra") {
                render_nbt_text(extra, out, depth + 1);
            }
        }
        _ => {}
    }
}

fn color_name_to_legacy(color: &str) -> Option<char> {
    match color {
        "black" => Some('0'),
        "dark_blue" => Some('1'),
        "dark_green" => Some('2'),
        "dark_aqua" => Some('3'),
        "dark_red" => Some('4'),
        "dark_purple" => Some('5'),
        "gold" => Some('6'),
        "gray" => Some('7'),
        "dark_gray" => Some('8'),
        "blue" => Some('9'),
        "green" => Some('a'),
        "aqua" => Some('b'),
        "red" => Some('c'),
        "light_purple" => Some('d'),
        "yellow" => Some('e'),
        "white" => Some('f'),
        hex if hex.starts_with('#') && hex.len() == 7 => nearest_legacy_hex(&hex[1..]),
        _ => None,
    }
}

fn nearest_legacy_hex(hex: &str) -> Option<char> {
    let r = u8::from_str_radix(&hex[0..2], 16).ok()? as i32;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()? as i32;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()? as i32;
    const PALETTE: [(char, i32, i32, i32); 16] = [
        ('0', 0, 0, 0),
        ('1', 0, 0, 170),
        ('2', 0, 170, 0),
        ('3', 0, 170, 170),
        ('4', 170, 0, 0),
        ('5', 170, 0, 170),
        ('6', 255, 170, 0),
        ('7', 170, 170, 170),
        ('8', 85, 85, 85),
        ('9', 85, 85, 255),
        ('a', 85, 255, 85),
        ('b', 85, 255, 255),
        ('c', 255, 85, 85),
        ('d', 255, 85, 255),
        ('e', 255, 255, 85),
        ('f', 255, 255, 255),
    ];
    PALETTE
        .iter()
        .min_by_key(|&&(_, pr, pg, pb)| (r - pr).pow(2) + (g - pg).pow(2) + (b - pb).pow(2))
        .map(|&(c, _, _, _)| c)
}
