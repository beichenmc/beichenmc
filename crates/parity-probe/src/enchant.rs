//! `parity-probe enchant <resources> <cases.jsonl> <out.txt>` — the Rust side of the enchant
//! differential harness (`tools/parity/java/dev/beichen/parity/VanillaEnchantOracle.java`).
//!
//! Each input line is one case with the same `op` and fields the oracle reads: the enchant maps of the
//! items and worn pieces, the victim type and the base damage. Our `mc_rules::enchant` functions run on
//! those inputs through their public API, and the probe prints `case N` and one result line per case in
//! the oracle's format (`value …` or `error …`), so the two outputs diff byte for byte. Floats are printed
//! as their IEEE bits, both sides.
//!
//! The value effects of the 26.3 enchantments in these ops are all linear (`add`) and their requirements
//! draw nothing, so the random source is `NoRand`: it panics if an effect ever samples, which would be a
//! data change the harness must not hide.

use mc_loot::LootRng;
use mc_nbt::{Compound, Tag};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack};
use mc_rules::attributes::EquipmentSlot;
use mc_rules::enchant::{self, DamageQuery, EntityQuery, NoRand};

/// The `minecraft:enchantments` component of one item (`{id: level}`), as `EnchantmentHelper` reads it.
pub(crate) fn components(enchants: Option<&serde_json::Value>) -> Compound {
    let mut map = Compound::new();
    if let Some(obj) = enchants.and_then(|v| v.as_object()) {
        let mut entries: Vec<(&String, &serde_json::Value)> = obj.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        for (name, level) in entries {
            map.insert(name.clone(), Tag::Int(level.as_i64().unwrap_or(0) as i32));
        }
    }
    let mut out = Compound::new();
    out.insert("minecraft:enchantments", Tag::Compound(map));
    out
}

fn slot(name: &str) -> Result<EquipmentSlot, String> {
    Ok(match name {
        "mainhand" => EquipmentSlot::Mainhand,
        "offhand" => EquipmentSlot::Offhand,
        "feet" => EquipmentSlot::Feet,
        "legs" => EquipmentSlot::Legs,
        "chest" => EquipmentSlot::Chest,
        "head" => EquipmentSlot::Head,
        other => return Err(format!("slot {other}")),
    })
}

/// The worn pieces of the case's `slots` object, as `(slot, components)` in name order.
fn pieces(case: &serde_json::Value) -> Result<Vec<(EquipmentSlot, Compound)>, String> {
    let Some(obj) = case.get("slots").and_then(|v| v.as_object()) else {
        return Ok(Vec::new());
    };
    let mut names: Vec<(&String, &serde_json::Value)> = obj.iter().collect();
    names.sort_by(|a, b| a.0.cmp(b.0));
    names.into_iter().map(|(name, enchants)| Ok((slot(name)?, components(Some(enchants))))).collect()
}

/// `Enchantment.damageContext` for the oracle's `DamageSource(generic)`: direct, no causing entity.
fn generic_damage() -> DamageQuery<'static> {
    DamageQuery {
        damage_type_id: mc_data::synced::entry_id("minecraft:damage_type", "minecraft:generic").map(u32::from),
        is_direct: Some(true),
        direct_entity: None,
        attacker: None,
        location: None,
    }
}

fn fisher() -> EntityQuery<'static> {
    EntityQuery { entity_type_name: Some("minecraft:item"), ..Default::default() }
}

fn zombie() -> EntityQuery<'static> {
    EntityQuery { entity_type_name: Some("minecraft:zombie"), ..Default::default() }
}

/// A plain item stack by registry name.
fn item_stack(name: &str) -> Result<ItemStack, String> {
    let item = mc_data::item::Item::from_name(name).ok_or_else(|| format!("item {name}"))?;
    Ok(ItemStack { item, count: 1, patch: DataComponentPatch::default() })
}

/// `mc_random::LegacyRandomSource` behind the loot RNG surface — the oracle seeds
/// `RandomSource.create(seed)`, so this is the same LCG stream.
struct ProbeRng(mc_random::LegacyRandomSource);

impl LootRng for ProbeRng {
    fn next_f32(&mut self) -> f32 {
        self.0.next_float()
    }
    fn next_i32(&mut self, bound: i32) -> i32 {
        if bound <= 0 { 0 } else { self.0.next_int_bound(bound) }
    }
    fn next_bool(&mut self) -> bool {
        self.0.next_boolean()
    }
}

/// The case's `options` in stream order: absent = `None` (the whole registry), `"#tag"` = the
/// tag's bound order from the shared tag table, an array = the names as given.
fn option_list(case: &serde_json::Value) -> Result<Option<Vec<String>>, String> {
    let Some(options) = case.get("options") else { return Ok(None) };
    if options.is_null() {
        return Ok(None);
    }
    if let Some(reference) = options.as_str() {
        let tag = reference.strip_prefix('#').ok_or_else(|| format!("options {reference}"))?;
        let short = tag.strip_prefix("minecraft:").unwrap_or(tag);
        let ids = mc_data::tags::get("minecraft:enchantment", short)
            .ok_or_else(|| format!("tag {reference}"))?;
        let reg = enchant::registry();
        return Ok(Some(
            ids.iter().filter_map(|id| reg.name_of(*id)).map(str::to_owned).collect(),
        ));
    }
    let list = options.as_array().ok_or("options array")?;
    Ok(Some(list.iter().filter_map(|v| v.as_str()).map(str::to_owned).collect()))
}

fn qualify(name: &str) -> String {
    if name.contains(':') { name.to_string() } else { format!("minecraft:{name}") }
}

/// `name:level,...` in list order, or `-` when empty (the oracle prints the same).
fn instances(list: &[(String, i32)]) -> String {
    if list.is_empty() {
        return "-".to_string();
    }
    list.iter().map(|(n, l)| format!("{}:{}", qualify(n), l)).collect::<Vec<_>>().join(",")
}

fn run_case(case: &serde_json::Value) -> Result<String, String> {
    let reg = enchant::registry();
    let op = case.get("op").and_then(|v| v.as_str()).ok_or("no op")?;
    let int = |key: &str| case.get(key).and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let float = |key: &str| case.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
    Ok(match op {
        "fishing_luck" => {
            let rod = components(case.get("rod"));
            format!("value {}", enchant::get_fishing_luck_bonus(reg, &rod, fisher(), &mut NoRand))
        }
        "fishing_time" => {
            let rod = components(case.get("rod"));
            format!("value {}", enchant::get_fishing_time_reduction(reg, &rod, fisher(), &mut NoRand).to_bits() as i32)
        }
        "trident_return" => {
            let weapon = components(case.get("weapon"));
            format!("value {}", enchant::get_trident_return_acceleration(reg, &weapon, fisher(), &mut NoRand))
        }
        "mending" => {
            let weapon = components(case.get("weapon"));
            format!("value {}", enchant::modify_durability_repair_from_xp(reg, &weapon, int("durability"), &mut NoRand))
        }
        "compatible" => {
            let existing: Vec<&str> = case
                .get("existing")
                .and_then(|v| v.as_array())
                .map(|list| list.iter().filter_map(|v| v.as_str()).collect())
                .unwrap_or_default();
            let target = case.get("target").and_then(|v| v.as_str()).ok_or("no target")?;
            format!("value {}", enchant::is_enchantment_compatible(reg, &existing, target))
        }
        "level" => {
            let worn = pieces(case)?;
            let refs: Vec<(EquipmentSlot, &Compound)> = worn.iter().map(|(s, c)| (*s, c)).collect();
            let name = case.get("enchantment").and_then(|v| v.as_str()).ok_or("no enchantment")?;
            format!("value {}", enchant::get_enchantment_level(reg, &refs, name))
        }
        "damage_protection" => {
            let worn = pieces(case)?;
            let refs: Vec<(EquipmentSlot, &Compound)> = worn.iter().map(|(s, c)| (*s, c)).collect();
            let protection = enchant::get_damage_protection(reg, &refs, zombie(), generic_damage(), &mut NoRand);
            format!("value {}", protection.to_bits() as i32)
        }
        "modify_damage" => {
            let weapon = components(case.get("weapon"));
            let damage = enchant::modify_damage(reg, &weapon, zombie(), generic_damage(), float("base"), &mut NoRand);
            format!("value {}", damage.to_bits() as i32)
        }
        "applicable" => {
            let item = mc_data::item::Item::from_name(
                case.get("item").and_then(|v| v.as_str()).ok_or("no item")?,
            )
            .ok_or("item")?;
            let name = case.get("enchantment").and_then(|v| v.as_str()).ok_or("no enchantment")?;
            let def = reg.get(name).ok_or_else(|| format!("enchantment {name}"))?;
            format!(
                "value {} {}",
                def.is_supported_item(item) as i32,
                def.is_primary_item(item) as i32
            )
        }
        "available" => {
            let stack = item_stack(case.get("item").and_then(|v| v.as_str()).ok_or("no item")?)?;
            let options = option_list(case)?;
            let list = mc_loot::debug_available_enchantments(&stack, int("cost"), options.as_deref());
            format!("value {}", instances(&list))
        }
        "select" => {
            let stack = item_stack(case.get("item").and_then(|v| v.as_str()).ok_or("no item")?)?;
            let options = option_list(case)?;
            let seed = case.get("seed").and_then(|v| v.as_i64()).unwrap_or(0);
            let mut rng = ProbeRng(mc_random::LegacyRandomSource::new(seed));
            let (picked, _) =
                mc_loot::debug_enchant_with_levels(&stack, int("cost"), options.as_deref(), &mut rng);
            format!("value {}", instances(&picked))
        }
        "randomly" => {
            let stack = item_stack(case.get("item").and_then(|v| v.as_str()).ok_or("no item")?)?;
            let options = option_list(case)?;
            let seed = case.get("seed").and_then(|v| v.as_i64()).unwrap_or(0);
            let only_compatible = case
                .get("only_compatible")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let mut rng = ProbeRng(mc_random::LegacyRandomSource::new(seed));
            match mc_loot::debug_enchant_randomly(&stack, options.as_deref(), only_compatible, &mut rng) {
                None => "value -".to_string(),
                Some(out) => {
                    let key = if out.item.name() == "minecraft:enchanted_book" {
                        "stored_enchantments"
                    } else {
                        "enchantments"
                    };
                    let list: Vec<(String, i32)> = match out.patch.get_named(key) {
                        Some(DataComponent::Enchantments(l)) => l
                            .iter()
                            .filter_map(|(id, level)| {
                                reg.name_of(*id).map(|n| (n.to_string(), *level))
                            })
                            .collect(),
                        _ => Vec::new(),
                    };
                    format!("value {}", instances(&list))
                }
            }
        }
        "table" | "anvil" | "grindstone" => return crate::enchant_menus::run(op, case, reg),
        other => return Err(format!("op {other}")),
    })
}

/// Entry point for `parity-probe enchant <resources> <cases.jsonl> <out.txt>`.
pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe enchant <resources dir> <cases.jsonl> <out.txt>");
        std::process::exit(2);
    }
    let text = match std::fs::read_to_string(&args[3]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("parity-probe: {}: {error}", args[3]);
            std::process::exit(2);
        }
    };
    let mut out = String::new();
    let mut index = 0;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        out.push_str(&format!("case {index}\n"));
        index += 1;
        match serde_json::from_str::<serde_json::Value>(line) {
            Ok(case) => match run_case(&case) {
                Ok(result) => out.push_str(&format!("{result}\n")),
                Err(error) => out.push_str(&format!("error {error}\n")),
            },
            Err(error) => out.push_str(&format!("error json {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}
