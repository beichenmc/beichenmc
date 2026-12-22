//! Complete Java 26.4 -> Bedrock Edition lookup tables for enchantments (all 42 vanilla),
//! potions (all Java 26.4 / Bedrock 1.26.66 variants), armor trims, actor events, banners,
//! map colors & decorations, vehicle seats, attributes, and player abilities.

use mc_protocol::packets::play_clientbound_world::AttributeModifier;

use crate::proto::packets::{AbilityLayer, TrimMaterial, TrimPattern};

/// Map a Java enchantment registry name (with or without `minecraft:` prefix) to its
/// Bedrock Edition numeric enchantment ID.
pub fn java_enchantment_name_to_bedrock_id(name: &str) -> Option<i16> {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    Some(match bare {
        "protection" => 0,
        "fire_protection" => 1,
        "feather_falling" => 2,
        "blast_protection" => 3,
        "projectile_protection" => 4,
        "thorns" => 5,
        "respiration" => 6,
        "depth_strider" => 7,
        "aqua_affinity" => 8,
        "sharpness" => 9,
        "smite" => 10,
        "bane_of_arthropods" => 11,
        "knockback" => 12,
        "fire_aspect" => 13,
        "looting" => 14,
        "efficiency" => 15,
        "silk_touch" => 16,
        "unbreaking" => 17,
        "fortune" => 18,
        "power" => 19,
        "punch" => 20,
        "flame" => 21,
        "infinity" => 22,
        "luck_of_the_sea" => 23,
        "lure" => 24,
        "frost_walker" => 25,
        "mending" => 26,
        "binding_curse" => 27,
        "vanishing_curse" => 28,
        "impaling" => 29,
        "riptide" => 30,
        "loyalty" => 31,
        "channeling" => 32,
        "multishot" => 33,
        "piercing" => 34,
        "quick_charge" => 35,
        "soul_speed" => 36,
        "swift_sneak" => 37,
        "wind_burst" => 38,
        "density" => 39,
        "breach" => 40,
        "lunge" => 41,
        "sweeping_edge" => 9, // Bedrock has no sweeping_edge; map safely to sharpness-equivalent glint
        _ => return None,
    })
}

/// Resolve a Java `minecraft:enchantment` registry ID to its Bedrock numeric enchantment ID.
/// The id is the synced-registry index item components carry (`mc_data::synced`
/// order, the same order the server sends in `RegistryData`); the static protocol
/// registry has no `minecraft:enchantment` table on 26.x, so resolving through it
/// silently fell back to passing the synced index through as a Bedrock id
/// (sharpness 33 -> multishot, silk_touch 34 -> piercing).
pub fn java_enchantment_id_to_bedrock_id(java_id: i32) -> i16 {
    if java_id >= 0
        && let Some(name) = mc_data::synced::ALL
            .iter()
            .find(|r| r.name == "minecraft:enchantment")
            .and_then(|r| r.entries.get(java_id as usize))
        && let Some(id) = java_enchantment_name_to_bedrock_id(name)
    {
        return id;
    }
    java_id as i16
}

/// Map a Java potion registry name (with or without `minecraft:` prefix) to its Bedrock
/// Edition item metadata / aux value (used for `potion`, `splash_potion`, `lingering_potion`,
/// and `tipped_arrow` where tipped arrow aux = potion_aux + 1).
pub fn java_potion_name_to_bedrock_aux(name: &str) -> Option<u32> {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    Some(match bare {
        "water" => 0,
        "mundane" => 1,
        "long_mundane" => 2,
        "thick" => 3,
        "awkward" => 4,
        "night_vision" => 5,
        "long_night_vision" => 6,
        "invisibility" => 7,
        "long_invisibility" => 8,
        "leaping" => 9,
        "long_leaping" => 10,
        "strong_leaping" => 11,
        "fire_resistance" => 12,
        "long_fire_resistance" => 13,
        "swiftness" => 14,
        "long_swiftness" => 15,
        "strong_swiftness" => 16,
        "slowness" => 17,
        "long_slowness" => 18,
        "water_breathing" => 19,
        "long_water_breathing" => 20,
        "healing" => 21,
        "strong_healing" => 22,
        "harming" => 23,
        "strong_harming" => 24,
        "poison" => 25,
        "long_poison" => 26,
        "strong_poison" => 27,
        "regeneration" => 28,
        "long_regeneration" => 29,
        "strong_regeneration" => 30,
        "strength" => 31,
        "long_strength" => 32,
        "strong_strength" => 33,
        "weakness" => 34,
        "long_weakness" => 35,
        "wither" => 36,
        "turtle_master" => 37,
        "long_turtle_master" => 38,
        "strong_turtle_master" => 39,
        "slow_falling" => 40,
        "long_slow_falling" => 41,
        "strong_slowness" => 42,
        "wind_charged" => 43,
        "weaving" => 44,
        "oozing" => 45,
        "infested" => 46,
        // Java-only or 26.4 potions without dedicated Bedrock 1.26.66 aux IDs (BDS CreativeContent ends at 46):
        // map to safe valid BDS aux values so they never collide with unrelated potions or out-of-range IDs.
        "luck" => 0,
        "freezing" => 17,
        "long_freezing" => 18,
        _ => return None,
    })
}

/// Resolve a Java `minecraft:potion` registry ID to its Bedrock item aux value.
pub fn java_potion_id_to_bedrock_aux(java_id: i32) -> u32 {
    if let Some(name) = mc_data::registry::entry_name("minecraft:potion", java_id)
        && let Some(aux) = java_potion_name_to_bedrock_aux(name)
    {
        return aux;
    }
    java_id.max(0) as u32
}

/// Return the bare Java attribute name (without `minecraft:` prefix) for a registry ID.
pub fn java_attribute_name(attr_id: i32) -> Option<&'static str> {
    let name = mc_data::registry::entry_name("minecraft:attribute", attr_id)?;
    Some(name.strip_prefix("minecraft:").unwrap_or(name))
}

/// Evaluate an attribute's effective value from `base` and its Java `AttributeModifier`s:
/// - `0` (`AddValue`): summed onto `base`
/// - `1` (`AddMultipliedBase`): summed as `x * amount` onto `x`
/// - `2` (`AddMultipliedTotal`): multiplicatively applied as `y *= 1.0 + amount`
pub fn compute_effective_attribute(base: f64, modifiers: &[AttributeModifier]) -> f64 {
    let mut x = base;
    for m in modifiers {
        if m.operation == 0 {
            x += m.amount;
        }
    }
    let mut y = x;
    for m in modifiers {
        if m.operation == 1 {
            y += x * m.amount;
        }
    }
    for m in modifiers {
        if m.operation == 2 {
            y *= 1.0 + m.amount;
        }
    }
    y
}

/// Map a Java `minecraft:attribute` registry ID to `(bedrock_name, min, max, default)`.
pub fn java_attribute_to_bedrock(attr_id: i32) -> Option<(&'static str, f32, f32, f32)> {
    let bare = java_attribute_name(attr_id)?;
    Some(match bare {
        "max_health" => ("minecraft:health", 0.0, 1024.0, 20.0),
        "max_absorption" => ("minecraft:absorption", 0.0, 16.0, 0.0),
        "movement_speed" => ("minecraft:movement", 0.0, 1024.0, 0.1),
        "attack_damage" => ("minecraft:attack_damage", 0.0, 2048.0, 1.0),
        "knockback_resistance" => ("minecraft:knockback_resistance", 0.0, 1.0, 0.0),
        "follow_range" => ("minecraft:follow_range", 0.0, 2048.0, 16.0),
        "luck" => ("minecraft:luck", -1024.0, 1024.0, 0.0),
        _ => return None,
    })
}

/// Map Java game type (`0=Survival, 1=Creative, 2=Adventure, 3=Spectator`) to Bedrock
/// `GameType` (`0=Survival, 1=Creative, 2=Adventure, 6=Spectator`).
#[inline]
pub fn java_gamemode_to_bedrock(java_gm: i32) -> i32 {
    match java_gm {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 6,
        _ => 0,
    }
}

/// Map Java `BossBarColor` (`0=Pink..5=Purple, 6=White`) to Bedrock `BossEventColour`
/// (`0=Pink..5=Purple, 7=White`; `6` is RebeccaPurple on Bedrock).
#[inline]
pub fn java_boss_color_to_bedrock(java_color: i32) -> u8 {
    match java_color {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 5,
        6 => 7,
        _ => 5,
    }
}

/// Build a Bedrock [`AbilityLayer`] from Java `PlayerAbilities` flags & speeds.
pub fn java_abilities_to_bedrock_layer(
    invulnerable: bool,
    flying: bool,
    can_fly: bool,
    instabuild: bool,
    flying_speed: f32,
    walking_speed: f32,
) -> AbilityLayer {
    // Bedrock Ability bit positions:
    // 0=Build, 1=Mine, 2=DoorsAndSwitches, 3=OpenContainers, 4=AttackPlayers, 5=AttackMobs,
    // 6=OperatorCommands, 7=Teleport, 8=Invulnerable, 9=Flying, 10=MayFly, 11=InstantBuild,
    // 12=Lightning, 13=FlySpeed, 14=WalkSpeed, 15=Muted, 16=WorldBuilder, 17=NoClip
    let mut values: u32 = (1 << 0)
        | (1 << 1)
        | (1 << 2)
        | (1 << 3)
        | (1 << 4)
        | (1 << 5)
        | (1 << 13)
        | (1 << 14);
    if invulnerable {
        values |= 1 << 8;
    }
    if flying {
        values |= 1 << 9;
    }
    if can_fly {
        values |= 1 << 10;
    }
    if instabuild {
        values |= 1 << 11;
    }
    AbilityLayer {
        layer_type: 1, // Base
        abilities_set: 0x000F_FFFF,
        ability_values: values,
        fly_speed: flying_speed,
        vertical_fly_speed: 1.0,
        walk_speed: walking_speed,
    }
}

// ============================================================================
// Vanilla Armor Trims (PS5-safe whitelist for TrimData 0x12E)
// ============================================================================

/// All 18 vanilla Minecraft armor trim patterns accepted by retail Bedrock clients.
pub const VANILLA_TRIM_PATTERNS: &[TrimPattern] = &[
    TrimPattern {
        item_name: "minecraft:bolt_armor_trim_smithing_template",
        pattern_id: "bolt",
    },
    TrimPattern {
        item_name: "minecraft:coast_armor_trim_smithing_template",
        pattern_id: "coast",
    },
    TrimPattern {
        item_name: "minecraft:dune_armor_trim_smithing_template",
        pattern_id: "dune",
    },
    TrimPattern {
        item_name: "minecraft:eye_armor_trim_smithing_template",
        pattern_id: "eye",
    },
    TrimPattern {
        item_name: "minecraft:flow_armor_trim_smithing_template",
        pattern_id: "flow",
    },
    TrimPattern {
        item_name: "minecraft:host_armor_trim_smithing_template",
        pattern_id: "host",
    },
    TrimPattern {
        item_name: "minecraft:raiser_armor_trim_smithing_template",
        pattern_id: "raiser",
    },
    TrimPattern {
        item_name: "minecraft:rib_armor_trim_smithing_template",
        pattern_id: "rib",
    },
    TrimPattern {
        item_name: "minecraft:sentry_armor_trim_smithing_template",
        pattern_id: "sentry",
    },
    TrimPattern {
        item_name: "minecraft:shaper_armor_trim_smithing_template",
        pattern_id: "shaper",
    },
    TrimPattern {
        item_name: "minecraft:silence_armor_trim_smithing_template",
        pattern_id: "silence",
    },
    TrimPattern {
        item_name: "minecraft:snout_armor_trim_smithing_template",
        pattern_id: "snout",
    },
    TrimPattern {
        item_name: "minecraft:spire_armor_trim_smithing_template",
        pattern_id: "spire",
    },
    TrimPattern {
        item_name: "minecraft:tide_armor_trim_smithing_template",
        pattern_id: "tide",
    },
    TrimPattern {
        item_name: "minecraft:vex_armor_trim_smithing_template",
        pattern_id: "vex",
    },
    TrimPattern {
        item_name: "minecraft:ward_armor_trim_smithing_template",
        pattern_id: "ward",
    },
    TrimPattern {
        item_name: "minecraft:wayfinder_armor_trim_smithing_template",
        pattern_id: "wayfinder",
    },
    TrimPattern {
        item_name: "minecraft:wild_armor_trim_smithing_template",
        pattern_id: "wild",
    },
];

/// All 11 vanilla Minecraft armor trim materials with official Bedrock material formatting codes.
pub const VANILLA_TRIM_MATERIALS: &[TrimMaterial] = &[
    TrimMaterial {
        material_id: "amethyst",
        colour: "§u",
        item_name: "minecraft:amethyst_shard",
    },
    TrimMaterial {
        material_id: "copper",
        colour: "§n",
        item_name: "minecraft:copper_ingot",
    },
    TrimMaterial {
        material_id: "diamond",
        colour: "§s",
        item_name: "minecraft:diamond",
    },
    TrimMaterial {
        material_id: "emerald",
        colour: "§q",
        item_name: "minecraft:emerald",
    },
    TrimMaterial {
        material_id: "gold",
        colour: "§p",
        item_name: "minecraft:gold_ingot",
    },
    TrimMaterial {
        material_id: "iron",
        colour: "§i",
        item_name: "minecraft:iron_ingot",
    },
    TrimMaterial {
        material_id: "lapis",
        colour: "§t",
        item_name: "minecraft:lapis_lazuli",
    },
    TrimMaterial {
        material_id: "netherite",
        colour: "§j",
        item_name: "minecraft:netherite_ingot",
    },
    TrimMaterial {
        material_id: "quartz",
        colour: "§h",
        item_name: "minecraft:quartz",
    },
    TrimMaterial {
        material_id: "redstone",
        colour: "§m",
        item_name: "minecraft:redstone",
    },
    TrimMaterial {
        material_id: "resin",
        colour: "§v",
        item_name: "minecraft:resin_brick",
    },
];

/// Return `true` if `id` (with or without `minecraft:` prefix) is one of the 18 vanilla trim patterns.
#[inline]
pub fn is_vanilla_trim_pattern(id: &str) -> bool {
    let bare = id.strip_prefix("minecraft:").unwrap_or(id);
    VANILLA_TRIM_PATTERNS.iter().any(|p| p.pattern_id == bare)
}

/// Return `true` if `id` (with or without `minecraft:` prefix) is one of the 11 vanilla trim materials.
#[inline]
pub fn is_vanilla_trim_material(id: &str) -> bool {
    let bare = id.strip_prefix("minecraft:").unwrap_or(id);
    VANILLA_TRIM_MATERIALS.iter().any(|m| m.material_id == bare)
}

// ============================================================================
// Bedrock 2225 ActorEvent Constants (0x1B) & Java EntityEvent Mapping
// ============================================================================

/// Complete Bedrock `2225` `ActorEvent` (`0x1B`) ordinals verified 1:1 against `gophertunnel@v1.63.1`.
pub mod actor_event {
    pub const JUMP: u8 = 1;
    pub const HURT: u8 = 2;
    pub const DEATH: u8 = 3;
    pub const START_ATTACKING: u8 = 4;
    pub const STOP_ATTACKING: u8 = 5;
    pub const TAMING_FAILED: u8 = 6;
    pub const TAMING_SUCCEEDED: u8 = 7;
    pub const SHAKE_WETNESS: u8 = 8;
    pub const USE_ITEM: u8 = 9;
    pub const EAT_GRASS: u8 = 10;
    pub const FISHHOOK_BUBBLE: u8 = 11;
    pub const FISHHOOK_FISH_POSITION: u8 = 12;
    pub const FISHHOOK_HOOK_TIME: u8 = 13;
    pub const FISHHOOK_TEASE: u8 = 14;
    pub const SQUID_FLEEING: u8 = 15;
    pub const ZOMBIE_CONVERTING: u8 = 16;
    pub const PLAY_AMBIENT: u8 = 17;
    pub const SPAWN_ALIVE: u8 = 18;
    pub const START_OFFER_FLOWER: u8 = 19;
    pub const STOP_OFFER_FLOWER: u8 = 20;
    pub const LOVE_HEARTS: u8 = 21;
    pub const VILLAGER_ANGRY: u8 = 22;
    pub const VILLAGER_HAPPY: u8 = 23;
    pub const WITCH_HAT_MAGIC: u8 = 24;
    pub const FIREWORKS_EXPLODE: u8 = 25;
    pub const IN_LOVE_HEARTS: u8 = 26;
    pub const SILVERFISH_MERGE_ANIMATION: u8 = 27;
    pub const GUARDIAN_ATTACK_SOUND: u8 = 28;
    pub const DRINK_POTION: u8 = 29;
    pub const THROW_POTION: u8 = 30;
    pub const CART_WITH_PRIME_TNT: u8 = 31;
    pub const PRIME_CREEPER: u8 = 32;
    pub const AIR_SUPPLY: u8 = 33;
    pub const ADD_PLAYER_LEVELS: u8 = 34;
    pub const GUARDIAN_MINING_FATIGUE: u8 = 35;
    pub const AGENT_SWING_ARM: u8 = 36;
    pub const DRAGON_START_DEATH_ANIM: u8 = 37;
    pub const GROUND_DUST: u8 = 38;
    pub const SHAKE: u8 = 39;

    pub const FEED: u8 = 57;
    pub const BABY_EAT: u8 = 60;
    pub const INSTANT_DEATH: u8 = 61;
    pub const NOTIFY_TRADE: u8 = 62;
    pub const LEASH_DESTROYED: u8 = 63;
    pub const CARAVAN_UPDATED: u8 = 64;
    pub const TALISMAN_ACTIVATE: u8 = 65;
    pub const UPDATE_STRUCTURE_FEATURE: u8 = 66;
    pub const PLAYER_SPAWNED_MOB: u8 = 67;
    pub const PUKE: u8 = 68;
    pub const UPDATE_STACK_SIZE: u8 = 69;
    pub const START_SWIMMING: u8 = 70;
    pub const BALLOON_POP: u8 = 71;
    pub const TREASURE_HUNT: u8 = 72;
    pub const SUMMON_AGENT: u8 = 73;
    pub const FINISHED_CHARGING_ITEM: u8 = 74;
    pub const LANDED_ON_GROUND: u8 = 75;
    pub const ACTOR_GROW_UP: u8 = 76;
    pub const VIBRATION_DETECTED: u8 = 77;
    pub const DRINK_MILK: u8 = 78;
    pub const WETNESS_STOP: u8 = 79;
    pub const KINETIC_DAMAGE_DEALT: u8 = 80;
    pub const HURT_WITHOUT_RECEIVING_DAMAGE: u8 = 81;
}

/// Map a Java `EntityEvent` status byte to its equivalent Bedrock `ActorEvent` byte, if any.
#[inline]
pub fn java_entity_event_to_bedrock_actor_event(event_id: u8) -> Option<u8> {
    Some(match event_id {
        1 => actor_event::JUMP,
        2 => actor_event::KINETIC_DAMAGE_DEALT,
        3 => actor_event::DEATH,
        4 => actor_event::START_ATTACKING,
        5 => actor_event::STOP_ATTACKING,
        6 | 40 => actor_event::TAMING_FAILED,
        7 | 41 => actor_event::TAMING_SUCCEEDED,
        8 => actor_event::SHAKE_WETNESS,
        9 => actor_event::USE_ITEM,
        10 => actor_event::EAT_GRASS,
        11 => actor_event::START_OFFER_FLOWER,
        12 => actor_event::LOVE_HEARTS,
        13 => actor_event::VILLAGER_ANGRY,
        14 => actor_event::VILLAGER_HAPPY,
        15 => actor_event::WITCH_HAT_MAGIC,
        16 => actor_event::ZOMBIE_CONVERTING,
        17 => actor_event::FIREWORKS_EXPLODE,
        18 => actor_event::IN_LOVE_HEARTS,
        19 => actor_event::SQUID_FLEEING,
        20 => actor_event::SILVERFISH_MERGE_ANIMATION,
        21 => actor_event::GUARDIAN_ATTACK_SOUND,
        34 => actor_event::STOP_OFFER_FLOWER,
        35 => actor_event::TALISMAN_ACTIVATE,
        38 => actor_event::TREASURE_HUNT,
        45 => actor_event::FEED,
        56 => actor_event::WETNESS_STOP,
        60 => actor_event::INSTANT_DEATH,
        66 => actor_event::SHAKE,
        70 => actor_event::CART_WITH_PRIME_TNT,
        _ => return None,
    })
}

// ============================================================================
// Banner & Shield Helpers
// ============================================================================

/// Convert a Java dye color ordinal (`0=White..15=Black`) to Bedrock's inverted banner/shield
/// color ordinal (`15=White..0=Black`).
#[inline]
pub fn java_dye_to_bedrock_banner_color(java_color: i32) -> i32 {
    (15 - java_color).clamp(0, 15)
}

/// Map a Java `minecraft:banner_pattern` registry name (with or without `minecraft:` prefix)
/// to its Bedrock short pattern code.
pub fn java_banner_pattern_to_bedrock_code(name: &str) -> Option<&'static str> {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    Some(match bare {
        "base" => "b",
        "stripe_bottom" => "bs",
        "stripe_top" => "ts",
        "stripe_left" => "ls",
        "stripe_right" => "rs",
        "stripe_center" => "cs",
        "stripe_middle" => "ms",
        "stripe_downright" => "drs",
        "stripe_downleft" => "dls",
        "small_stripes" => "ss",
        "cross" => "cr",
        "straight_cross" => "sc",
        "diagonal_left" => "ld",
        "diagonal_up_right" => "rud",
        "diagonal_up_left" => "lud",
        "diagonal_right" => "rd",
        "half_vertical" => "vh",
        "half_vertical_right" => "vhr",
        "half_horizontal" => "hh",
        "half_horizontal_bottom" => "hhb",
        "square_bottom_left" => "bl",
        "square_bottom_right" => "br",
        "square_top_left" => "tl",
        "square_top_right" => "tr",
        "triangle_bottom" => "bt",
        "triangle_top" => "tt",
        "triangles_bottom" => "bts",
        "triangles_top" => "tts",
        "circle" => "mc",
        "rhombus" => "mr",
        "border" => "bo",
        "curly_border" => "cbo",
        "bricks" => "bri",
        "gradient" => "gra",
        "gradient_up" => "gru",
        "creeper" => "cre",
        "skull" => "sku",
        "flower" => "flo",
        "mojang" => "moj",
        "globe" => "glb",
        "piglin" => "pig",
        "flow" => "flw",
        "guster" => "gus",
        _ => return None,
    })
}

// ============================================================================
// Map Color Palette & Map Decoration Mapping
// ============================================================================

/// Vanilla Java map base RGB palette (base IDs `0..=61`). Base `0` is transparent.
const MAP_BASE_COLORS: [[u8; 3]; 62] = [
    [0, 0, 0],       // 0: NONE
    [127, 178, 56],  // 1: GRASS
    [247, 233, 163], // 2: SAND
    [199, 199, 199], // 3: WOOL
    [255, 0, 0],     // 4: FIRE
    [160, 160, 255], // 5: ICE
    [167, 167, 167], // 6: METAL
    [0, 124, 0],     // 7: PLANT
    [255, 255, 255], // 8: SNOW
    [164, 168, 184], // 9: CLAY
    [151, 109, 77],  // 10: DIRT
    [112, 112, 112], // 11: STONE
    [64, 64, 255],   // 12: WATER
    [143, 119, 72],  // 13: WOOD
    [255, 252, 245], // 14: QUARTZ
    [216, 127, 51],  // 15: COLOR_ORANGE
    [178, 76, 216],  // 16: COLOR_MAGENTA
    [102, 153, 216], // 17: COLOR_LIGHT_BLUE
    [229, 229, 51],  // 18: COLOR_YELLOW
    [127, 204, 25],  // 19: COLOR_LIGHT_GREEN
    [242, 127, 165], // 20: COLOR_PINK
    [76, 76, 76],    // 21: COLOR_GRAY
    [153, 153, 153], // 22: COLOR_LIGHT_GRAY
    [76, 127, 153],  // 23: COLOR_CYAN
    [127, 63, 178],  // 24: COLOR_PURPLE
    [51, 76, 178],   // 25: COLOR_BLUE
    [102, 76, 51],   // 26: COLOR_BROWN
    [102, 127, 51],  // 27: COLOR_GREEN
    [153, 51, 51],   // 28: COLOR_RED
    [25, 25, 25],    // 29: COLOR_BLACK
    [250, 238, 77],  // 30: GOLD
    [92, 219, 213],  // 31: DIAMOND
    [74, 128, 255],  // 32: LAPIS
    [0, 217, 58],    // 33: EMERALD
    [129, 86, 49],   // 34: PODZOL
    [112, 2, 0],     // 35: NETHER
    [209, 177, 161], // 36: TERRACOTTA_WHITE
    [159, 82, 36],   // 37: TERRACOTTA_ORANGE
    [149, 87, 108],  // 38: TERRACOTTA_MAGENTA
    [112, 108, 138], // 39: TERRACOTTA_LIGHT_BLUE
    [186, 133, 36],  // 40: TERRACOTTA_YELLOW
    [103, 117, 53],  // 41: TERRACOTTA_LIGHT_GREEN
    [160, 77, 78],   // 42: TERRACOTTA_PINK
    [57, 41, 35],    // 43: TERRACOTTA_GRAY
    [135, 107, 98],  // 44: TERRACOTTA_LIGHT_GRAY
    [87, 92, 92],    // 45: TERRACOTTA_CYAN
    [122, 73, 88],   // 46: TERRACOTTA_PURPLE
    [76, 62, 92],    // 47: TERRACOTTA_BLUE
    [76, 50, 35],    // 48: TERRACOTTA_BROWN
    [76, 82, 42],    // 49: TERRACOTTA_GREEN
    [142, 60, 46],   // 50: TERRACOTTA_RED
    [37, 22, 16],    // 51: TERRACOTTA_BLACK
    [189, 48, 49],   // 52: CRIMSON_NYLIUM
    [148, 63, 97],   // 53: CRIMSON_STEM
    [92, 25, 29],    // 54: CRIMSON_HYPHAE
    [22, 126, 134],  // 55: WARPED_NYLIUM
    [58, 142, 140],  // 56: WARPED_STEM
    [86, 44, 62],    // 57: WARPED_HYPHAE
    [20, 180, 133],  // 58: WARPED_WART_BLOCK
    [100, 100, 100], // 59: DEEPSLATE
    [216, 175, 147], // 60: RAW_IRON
    [127, 167, 150], // 61: GLOW_LICHEN
];

/// Decode a packed Java map pixel byte (`(base_id << 2) | shade`) into `[r, g, b, a]`.
///
/// Base ID `0` (or out-of-range IDs `> 61`) yield transparent `[0, 0, 0, 0]`.
/// Shade multipliers match vanilla (`0 => 180/255`, `1 => 220/255`, `2 => 255/255`, `3 => 135/255`).
#[inline]
pub fn java_map_color_to_rgba(color_byte: u8) -> [u8; 4] {
    let base = usize::from(color_byte >> 2);
    if base == 0 || base >= MAP_BASE_COLORS.len() {
        return [0, 0, 0, 0];
    }
    let mult: u32 = match color_byte & 3 {
        0 => 180,
        1 => 220,
        2 => 255,
        _ => 135,
    };
    let [r, g, b] = MAP_BASE_COLORS[base];
    [
        ((u32::from(r) * mult) / 255) as u8,
        ((u32::from(g) * mult) / 255) as u8,
        ((u32::from(b) * mult) / 255) as u8,
        255,
    ]
}

/// Resolve a Java `minecraft:map_decoration_type` registry ID into its Bedrock `2225`
/// `MapDecorationType*` byte (verified against `gophertunnel@v1.63.1`).
pub fn java_map_decoration_to_bedrock(type_id: i32) -> u8 {
    let Some(name) = mc_data::registry::entry_name("minecraft:map_decoration_type", type_id) else {
        return 0;
    };
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    match bare {
        "player" => 0,            // MapDecorationTypeMarkerWhite
        "frame" => 1,             // MapDecorationTypeMarkerGreen
        "red_marker" => 2,        // MapDecorationTypeMarkerRed
        "blue_marker" => 3,       // MapDecorationTypeMarkerBlue
        "target_x" | "red_x" => 4, // MapDecorationTypeCrossWhite
        "target_point" => 5,      // MapDecorationTypeTriangleRed
        "player_off_map" => 6,    // MapDecorationTypeSquareWhite
        "player_off_limits" => 13, // MapDecorationTypeSmallSquareWhite
        "mansion" => 14,          // MapDecorationTypeMansion
        "monument" => 15,         // MapDecorationTypeMonument
        "village_desert" => 17,   // MapDecorationTypeVillageDesert
        "village_plains" => 18,   // MapDecorationTypeVillagePlains
        "village_savanna" => 19,  // MapDecorationTypeVillageSavanna
        "village_snowy" => 20,    // MapDecorationTypeVillageSnowy
        "village_taiga" => 21,    // MapDecorationTypeVillageTaiga
        "jungle_temple" => 22,    // MapDecorationTypeJungleTemple
        "swamp_hut" => 23,        // MapDecorationTypeWitchHut
        "trial_chambers" => 24,   // MapDecorationTypeTrialChambers
        "abandoned_camp" => 25,   // MapDecorationTypeAbandonedCamp
        "ancient_city" => 26,     // MapDecorationTypeBuriedAncientCity
        "mineshaft" => 27,        // MapDecorationTypeBuriedMineshaft
        "desert_pyramid" => 28,   // MapDecorationTypeDesertPyramid
        "ocean_ruin_warm" => 29,  // MapDecorationTypeWarmOceanRuins
        b if b.starts_with("banner_") => 7, // MapDecorationTypeMarkerSign (tinted via colour)
        _ => 0,
    }
}

// ============================================================================
// Vehicle & Happy Ghast Seat Metadata Keys & Offsets (verified entity_metadata.go)
// ============================================================================

pub const DATA_KEY_WIDTH: u32 = 53;
pub const DATA_KEY_HEIGHT: u32 = 54;
pub const DATA_KEY_SEAT_OFFSET: u32 = 56;
pub const DATA_KEY_SEAT_LOCK_PASSENGER_ROTATION: u32 = 57;
pub const DATA_KEY_SEAT_LOCK_PASSENGER_ROTATION_DEGREES: u32 = 58;
pub const DATA_KEY_SEAT_ROTATION_OFFSET: u32 = 59;
pub const DATA_KEY_SEAT_ROTATION_OFFSET_DEGREES: u32 = 60;
pub const DATA_KEY_ALWAYS_SHOW_NAMETAG: u32 = 81;

/// Bedrock passenger seat geometry and rotation-lock settings written to rider `SetActorData`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BedrockSeatConfig {
    pub offset: [f32; 3],
    pub lock_rotation: bool,
    pub lock_rotation_degrees: f32,
    pub rotation_offset: bool,
    pub rotation_offset_degrees: f32,
}

impl BedrockSeatConfig {
    const fn unlocked(offset: [f32; 3]) -> Self {
        Self {
            offset,
            lock_rotation: false,
            lock_rotation_degrees: 0.0,
            rotation_offset: false,
            rotation_offset_degrees: 0.0,
        }
    }
}

/// Resolve Bedrock seat offset & rotation-lock parameters for a Java vehicle entity name,
/// passenger `seat_index` (0-based), and total `passenger_count`.
pub fn vehicle_seat_config(
    vehicle_java_name: &str,
    seat_index: usize,
    passenger_count: usize,
) -> BedrockSeatConfig {
    let bare = vehicle_java_name
        .strip_prefix("minecraft:")
        .unwrap_or(vehicle_java_name);
    if bare == "happy_ghast" {
        let offset = match seat_index {
            0 => [0.0, 3.8, 1.7],
            1 => [-1.7, 3.8, 0.0],
            2 => [0.0, 3.8, -1.7],
            _ => [1.7, 3.8, 0.0],
        };
        return BedrockSeatConfig::unlocked(offset);
    }
    if bare == "boat"
        || bare == "chest_boat"
        || bare.ends_with("_boat")
        || bare.ends_with("_raft")
    {
        let offset = if passenger_count <= 1 {
            [0.0, -0.2, 0.0]
        } else if seat_index == 0 {
            [0.2, -0.2, 0.0]
        } else {
            [-0.6, -0.2, 0.0]
        };
        return BedrockSeatConfig {
            offset,
            lock_rotation: true,
            lock_rotation_degrees: 90.0,
            rotation_offset: false,
            rotation_offset_degrees: 0.0,
        };
    }
    match bare {
        "horse" | "skeleton_horse" | "zombie_horse" => {
            BedrockSeatConfig::unlocked([0.0, 1.1, -0.2])
        }
        "donkey" | "mule" => BedrockSeatConfig::unlocked([0.0, 0.925, -0.2]),
        "llama" | "trader_llama" => BedrockSeatConfig::unlocked([0.0, 1.1, -0.2]),
        "camel" | "camel_husk" => {
            let z = if seat_index == 0 { 0.5 } else { -0.5 };
            BedrockSeatConfig::unlocked([0.0, 1.905, z])
        }
        "nautilus" | "zombie_nautilus" => BedrockSeatConfig::unlocked([0.0, 0.9, 0.0]),
        "pig" => BedrockSeatConfig::unlocked([0.0, 0.63, 0.0]),
        "strider" => BedrockSeatConfig::unlocked([0.0, 1.35, 0.0]),
        "minecart" => BedrockSeatConfig::unlocked([0.0, -0.2, 0.0]),
        _ => BedrockSeatConfig::unlocked([0.0, 0.5, 0.0]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_all_core_enchantments_potions_and_abilities() {
        assert_eq!(java_enchantment_name_to_bedrock_id("minecraft:sharpness"), Some(9));
        assert_eq!(java_enchantment_name_to_bedrock_id("minecraft:mending"), Some(26));
        assert_eq!(java_enchantment_name_to_bedrock_id("minecraft:wind_burst"), Some(38));
        assert_eq!(java_enchantment_name_to_bedrock_id("minecraft:breach"), Some(40));

        // Synced ids (the item-component space) resolve through the same table;
        // sharpness/silk_touch would otherwise pass their alphabetical synced
        // indices (33/34) through as Bedrock multishot/piercing.
        for (name, bedrock) in [("minecraft:sharpness", 9), ("minecraft:silk_touch", 16), ("minecraft:fortune", 18)] {
            let Some(synced) = mc_data::synced::entry_id("minecraft:enchantment", name) else {
                continue;
            };
            assert_eq!(java_enchantment_id_to_bedrock_id(i32::from(synced)), bedrock, "{name}");
        }

        assert_eq!(java_potion_name_to_bedrock_aux("minecraft:strong_healing"), Some(22));
        assert_eq!(java_potion_name_to_bedrock_aux("minecraft:long_fire_resistance"), Some(13));
        assert_eq!(java_potion_name_to_bedrock_aux("minecraft:strong_strength"), Some(33));
        assert_eq!(java_potion_name_to_bedrock_aux("minecraft:wind_charged"), Some(43));

        let layer = java_abilities_to_bedrock_layer(true, true, true, true, 0.05, 0.1);
        assert_ne!(layer.ability_values & (1 << 8), 0); // Invulnerable
        assert_ne!(layer.ability_values & (1 << 9), 0); // Flying
        assert_ne!(layer.ability_values & (1 << 10), 0); // MayFly
        assert_ne!(layer.ability_values & (1 << 11), 0); // InstantBuild

        assert_eq!(java_gamemode_to_bedrock(0), 0);
        assert_eq!(java_gamemode_to_bedrock(1), 1);
        assert_eq!(java_gamemode_to_bedrock(2), 2);
        assert_eq!(java_gamemode_to_bedrock(3), 6);

        assert_eq!(java_boss_color_to_bedrock(6), 7);
        assert_eq!(java_boss_color_to_bedrock(2), 2);

        let mods = vec![
            AttributeModifier {
                id: mc_protocol::Identifier::new("minecraft", "health_boost"),
                amount: 4.0,
                operation: 0,
            },
            AttributeModifier {
                id: mc_protocol::Identifier::new("minecraft", "bonus"),
                amount: 0.5,
                operation: 1,
            },
            AttributeModifier {
                id: mc_protocol::Identifier::new("minecraft", "total"),
                amount: 0.1,
                operation: 2,
            },
        ];
        // (20 + 4) = 24; 24 + 24*0.5 = 36; 36 * 1.1 = 39.6
        let eff = compute_effective_attribute(20.0, &mods);
        assert!((eff - 39.6).abs() < 1e-6);
    }

    #[test]
    fn every_java_264_potion_maps_to_valid_bedrock_aux() {
        let reg = mc_data::registry::registry_table("minecraft:potion")
            .expect("minecraft:potion registry must exist");
        assert!(reg.entries_by_id.len() >= 48);
        for &name in reg.entries_by_id {
            let aux = java_potion_name_to_bedrock_aux(name)
                .unwrap_or_else(|| panic!("missing Bedrock potion aux for {name}"));
            assert!(
                aux <= 46,
                "potion {name} mapped to out-of-range BDS 1.26.66 aux {aux}"
            );
        }
        assert_eq!(java_potion_name_to_bedrock_aux("minecraft:luck"), Some(0));
        assert_eq!(java_potion_name_to_bedrock_aux("minecraft:freezing"), Some(17));
        assert_eq!(
            java_potion_name_to_bedrock_aux("minecraft:long_freezing"),
            Some(18)
        );
    }

    #[test]
    fn vanilla_trim_tables_match_synced_registries() {
        assert_eq!(VANILLA_TRIM_PATTERNS.len(), 18);
        assert_eq!(VANILLA_TRIM_MATERIALS.len(), 11);
        for reg in mc_data::synced::ALL.iter() {
            if reg.name == "minecraft:trim_pattern" {
                for &entry in reg.entries {
                    assert!(
                        is_vanilla_trim_pattern(entry),
                        "missing vanilla trim pattern {entry}"
                    );
                }
            } else if reg.name == "minecraft:trim_material" {
                for &entry in reg.entries {
                    assert!(
                        is_vanilla_trim_material(entry),
                        "missing vanilla trim material {entry}"
                    );
                }
            }
        }
        assert!(is_vanilla_trim_pattern("wayfinder"));
        assert!(is_vanilla_trim_pattern("minecraft:bolt"));
        assert!(!is_vanilla_trim_pattern("custom:fake_pattern"));
        assert!(is_vanilla_trim_material("resin"));
        assert!(is_vanilla_trim_material("minecraft:netherite"));
        assert!(!is_vanilla_trim_material("custom:unobtanium"));
    }

    #[test]
    fn actor_event_ordinals_and_java_event_mapping() {
        assert_eq!(actor_event::JUMP, 1);
        assert_eq!(actor_event::HURT, 2);
        assert_eq!(actor_event::DEATH, 3);
        assert_eq!(actor_event::LOVE_HEARTS, 21);
        assert_eq!(actor_event::FIREWORKS_EXPLODE, 25);
        assert_eq!(actor_event::PRIME_CREEPER, 32);
        assert_eq!(actor_event::GROUND_DUST, 38);
        assert_eq!(actor_event::SHAKE, 39);
        assert_eq!(actor_event::FEED, 57);
        assert_eq!(actor_event::BABY_EAT, 60);
        assert_eq!(actor_event::TALISMAN_ACTIVATE, 65);
        assert_eq!(actor_event::FINISHED_CHARGING_ITEM, 74);
        assert_eq!(actor_event::ACTOR_GROW_UP, 76);
        assert_eq!(actor_event::DRINK_MILK, 78);
        assert_eq!(actor_event::WETNESS_STOP, 79);
        assert_eq!(actor_event::KINETIC_DAMAGE_DEALT, 80);
        assert_eq!(actor_event::HURT_WITHOUT_RECEIVING_DAMAGE, 81);

        assert_eq!(
            java_entity_event_to_bedrock_actor_event(mc_data::entity_event::DEATH),
            Some(actor_event::DEATH)
        );
        assert_eq!(
            java_entity_event_to_bedrock_actor_event(mc_data::entity_event::PROTECTED_FROM_DEATH),
            Some(actor_event::TALISMAN_ACTIVATE)
        );
        assert_eq!(
            java_entity_event_to_bedrock_actor_event(mc_data::entity_event::KINETIC_HIT),
            Some(actor_event::KINETIC_DAMAGE_DEALT)
        );
        assert_eq!(
            java_entity_event_to_bedrock_actor_event(mc_data::entity_event::CANCEL_SHAKE_WETNESS),
            Some(actor_event::WETNESS_STOP)
        );
        assert_eq!(java_entity_event_to_bedrock_actor_event(255), None);
    }

    #[test]
    fn banner_colors_and_all_vanilla_patterns_map() {
        assert_eq!(java_dye_to_bedrock_banner_color(0), 15);
        assert_eq!(java_dye_to_bedrock_banner_color(15), 0);
        assert_eq!(java_dye_to_bedrock_banner_color(-5), 15);
        assert_eq!(java_dye_to_bedrock_banner_color(99), 0);

        for reg in mc_data::synced::ALL.iter() {
            if reg.name == "minecraft:banner_pattern" {
                assert_eq!(reg.entries.len(), 43);
                for &entry in reg.entries {
                    assert!(
                        java_banner_pattern_to_bedrock_code(entry).is_some(),
                        "missing Bedrock banner pattern code for {entry}"
                    );
                }
            }
        }
        assert_eq!(java_banner_pattern_to_bedrock_code("minecraft:flow"), Some("flw"));
        assert_eq!(java_banner_pattern_to_bedrock_code("guster"), Some("gus"));
        assert_eq!(java_banner_pattern_to_bedrock_code("minecraft:globe"), Some("glb"));
        assert_eq!(java_banner_pattern_to_bedrock_code("minecraft:piglin"), Some("pig"));
    }

    #[test]
    fn map_colors_and_264_decorations_map_cleanly() {
        // Transparent base 0
        assert_eq!(java_map_color_to_rgba(0), [0, 0, 0, 0]);
        assert_eq!(java_map_color_to_rgba(3), [0, 0, 0, 0]);
        // Base 1 (Grass [127, 178, 56]) at shade 2 (255/255) -> exact base RGB + alpha 255
        assert_eq!(java_map_color_to_rgba((1 << 2) | 2), [127, 178, 56, 255]);
        // Base 8 (Snow [255, 255, 255]) at each shade multiplier
        assert_eq!(java_map_color_to_rgba((8 << 2) | 0), [180, 180, 180, 255]);
        assert_eq!(java_map_color_to_rgba((8 << 2) | 1), [220, 220, 220, 255]);
        assert_eq!(java_map_color_to_rgba((8 << 2) | 2), [255, 255, 255, 255]);
        assert_eq!(java_map_color_to_rgba((8 << 2) | 3), [135, 135, 135, 255]);
        // Base 61 (Glow Lichen)
        assert_eq!(java_map_color_to_rgba((61 << 2) | 2), [127, 167, 150, 255]);
        // Out of range base 62 -> transparent
        assert_eq!(java_map_color_to_rgba((62 << 2) | 2), [0, 0, 0, 0]);

        let deco_id = |name: &str| {
            mc_data::registry::protocol_id("minecraft:map_decoration_type", name)
                .unwrap_or_else(|| panic!("missing decoration {name}"))
        };
        assert_eq!(java_map_decoration_to_bedrock(deco_id("minecraft:player")), 0);
        assert_eq!(java_map_decoration_to_bedrock(deco_id("minecraft:mansion")), 14);
        assert_eq!(java_map_decoration_to_bedrock(deco_id("minecraft:monument")), 15);
        assert_eq!(java_map_decoration_to_bedrock(deco_id("minecraft:trial_chambers")), 24);
        assert_eq!(java_map_decoration_to_bedrock(deco_id("minecraft:abandoned_camp")), 25);
        assert_eq!(java_map_decoration_to_bedrock(deco_id("minecraft:ancient_city")), 26);
        assert_eq!(java_map_decoration_to_bedrock(deco_id("minecraft:mineshaft")), 27);
        assert_eq!(java_map_decoration_to_bedrock(deco_id("minecraft:desert_pyramid")), 28);
        assert_eq!(java_map_decoration_to_bedrock(deco_id("minecraft:ocean_ruin_warm")), 29);
        assert_eq!(java_map_decoration_to_bedrock(deco_id("minecraft:banner_red")), 7);
    }

    #[test]
    fn vehicle_and_happy_ghast_seat_configs() {
        assert_eq!(DATA_KEY_WIDTH, 53);
        assert_eq!(DATA_KEY_HEIGHT, 54);
        assert_eq!(DATA_KEY_SEAT_OFFSET, 56);
        assert_eq!(DATA_KEY_SEAT_LOCK_PASSENGER_ROTATION, 57);
        assert_eq!(DATA_KEY_SEAT_LOCK_PASSENGER_ROTATION_DEGREES, 58);
        assert_eq!(DATA_KEY_SEAT_ROTATION_OFFSET, 59);
        assert_eq!(DATA_KEY_SEAT_ROTATION_OFFSET_DEGREES, 60);
        assert_eq!(DATA_KEY_ALWAYS_SHOW_NAMETAG, 81);

        let ghast0 = vehicle_seat_config("minecraft:happy_ghast", 0, 4);
        let ghast1 = vehicle_seat_config("happy_ghast", 1, 4);
        let ghast2 = vehicle_seat_config("happy_ghast", 2, 4);
        let ghast3 = vehicle_seat_config("happy_ghast", 3, 4);
        assert_eq!(ghast0.offset, [0.0, 3.8, 1.7]);
        assert_eq!(ghast1.offset, [-1.7, 3.8, 0.0]);
        assert_eq!(ghast2.offset, [0.0, 3.8, -1.7]);
        assert_eq!(ghast3.offset, [1.7, 3.8, 0.0]);
        assert!(!ghast0.lock_rotation);

        let boat_solo = vehicle_seat_config("minecraft:oak_boat", 0, 1);
        assert_eq!(boat_solo.offset, [0.0, -0.2, 0.0]);
        assert!(boat_solo.lock_rotation);
        assert_eq!(boat_solo.lock_rotation_degrees, 90.0);

        let boat_p0 = vehicle_seat_config("minecraft:bamboo_raft", 0, 2);
        let boat_p1 = vehicle_seat_config("minecraft:oak_chest_boat", 1, 2);
        assert_eq!(boat_p0.offset, [0.2, -0.2, 0.0]);
        assert_eq!(boat_p1.offset, [-0.6, -0.2, 0.0]);

        assert_eq!(vehicle_seat_config("minecraft:horse", 0, 1).offset, [0.0, 1.1, -0.2]);
        assert_eq!(vehicle_seat_config("minecraft:camel", 0, 2).offset, [0.0, 1.905, 0.5]);
        assert_eq!(vehicle_seat_config("minecraft:camel", 1, 2).offset, [0.0, 1.905, -0.5]);
        assert_eq!(vehicle_seat_config("minecraft:nautilus", 0, 1).offset, [0.0, 0.9, 0.0]);
        assert_eq!(vehicle_seat_config("minecraft:minecart", 0, 1).offset, [0.0, -0.2, 0.0]);
    }

    #[test]
    fn player_jump_strength_is_not_mapped_to_horse_jump_strength() {
        let id = mc_data::registry::protocol_id("minecraft:attribute", "minecraft:jump_strength")
            .expect("minecraft:jump_strength attribute id");
        assert_eq!(java_attribute_to_bedrock(id), None);
    }
}
