//! Complete Java 26.3 -> Bedrock Edition lookup tables for enchantments (all 42 vanilla),
//! potions (all vanilla/long/strong variants), attributes, and player abilities.

use mc_protocol::packets::play_clientbound_world::AttributeModifier;

use crate::proto::packets::AbilityLayer;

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
pub fn java_enchantment_id_to_bedrock_id(java_id: i32) -> i16 {
    if let Some(name) = mc_data::registry::entry_name("minecraft:enchantment", java_id)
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
        "jump_strength" => ("minecraft:horse.jump_strength", 0.0, 2.0, 0.7),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_all_core_enchantments_potions_and_abilities() {
        assert_eq!(java_enchantment_name_to_bedrock_id("minecraft:sharpness"), Some(9));
        assert_eq!(java_enchantment_name_to_bedrock_id("minecraft:mending"), Some(26));
        assert_eq!(java_enchantment_name_to_bedrock_id("minecraft:wind_burst"), Some(38));
        assert_eq!(java_enchantment_name_to_bedrock_id("minecraft:breach"), Some(40));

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
}
