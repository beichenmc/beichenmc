//! `parity-probe recipe <resources> <cases.jsonl> <out.txt>` — the Rust side of the recipe differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaRecipeOracle.java`).
//!
//! Each case is one of the oracle's ops (`craft`, `cook`, `stonecut`, `smith`) on the same stack specs. The probe
//! runs the server's own lookups from `beichen-menu` (`find_crafting`, `remaining_items`, `find_cooking`,
//! `select_by_input`, `find_smithing`) and prints each result as `loot::canon_stack` (the `ParityData.canon`
//! form of `ItemStack.CODEC`), so the two outputs diff byte for byte.

use beichen_menu::cooking::{find_cooking, CookingKind};
use beichen_menu::empty_stack;
use beichen_menu::recipes::{find_crafting, find_smithing, positioned_input, remaining_items, SmithingInput};
use beichen_menu::stonecutting;
use mc_data::item::Item;
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack, PotionContents};
use serde_json::Value;
use std::path::PathBuf;

use mc_rules::enchant;
use crate::loot::canon_stack;

/// A stack from a recipe case: `item`, `count`, `damage`, `color` (dyed colour), `potion` and `enchants`
/// (name → level). Enchantments land in `stored_enchantments` on an enchanted book, as `ItemStack.enchant` does
/// (`VanillaEnchantOracle.build`). `null` is the empty slot.
fn stack(spec: &Value) -> Result<ItemStack, String> {
    if spec.is_null() {
        return Ok(empty_stack());
    }
    let name = spec.get("item").and_then(Value::as_str).ok_or("stack without item")?;
    let item = Item::from_name(name).ok_or_else(|| format!("item {name}"))?;
    let count = spec.get("count").and_then(Value::as_i64).unwrap_or(1) as i32;
    let mut out = ItemStack { item, count, patch: DataComponentPatch::default() };
    if let Some(enchants) = spec.get("enchants").and_then(Value::as_object) {
        let registry = enchant::registry();
        let mut names: Vec<(&String, &Value)> = enchants.iter().collect();
        names.sort_by(|a, b| a.0.cmp(b.0));
        let mut list = Vec::new();
        for (name, level) in names {
            let id = registry.id_of(name).ok_or_else(|| format!("enchantment {name}"))?;
            list.push((id, level.as_i64().unwrap_or(0) as i32));
        }
        let key = if name == "minecraft:enchanted_book" { "stored_enchantments" } else { "enchantments" };

        out.patch.set_named(key, DataComponent::Enchantments(list));
    }
    if let Some(damage) = spec.get("damage").and_then(Value::as_i64) {
        out.patch.set_named("damage", DataComponent::Int(damage as i32));
    }
    if let Some(color) = spec.get("color").and_then(Value::as_i64) {
        out.patch.set_named("dyed_color", DataComponent::DyedColor(color as i32));
    }
    if let Some(potion) = spec.get("potion").and_then(Value::as_str) {
        let id = mc_data::registry::protocol_id("minecraft:potion", potion).ok_or_else(|| format!("potion {potion}"))?;
        out.patch.set_named(
            "potion_contents",
            DataComponent::PotionContents(PotionContents { potion: Some(id), custom_color: None, custom_effects: Vec::new(), custom_name: None }),
        );
    }
    Ok(out)
}

fn craft(case: &Value) -> Result<String, String> {
    let width = case.get("w").and_then(Value::as_u64).ok_or("no w")? as usize;
    let height = case.get("h").and_then(Value::as_u64).ok_or("no h")? as usize;
    let slots = case.get("slots").and_then(Value::as_array).ok_or("no slots")?;
    if slots.len() != width * height {
        return Err(format!("{} slots for {width}x{height}", slots.len()));
    }
    let items = slots.iter().map(stack).collect::<Result<Vec<_>, _>>()?;
    let no_recipe = "value result - recipe - remainders -".to_string();
    let Some(input) = positioned_input(width, height, &items) else { return Ok(no_recipe) };
    let Some((id, result)) = find_crafting(&input, None) else { return Ok(no_recipe) };
    let remaining: Vec<String> = remaining_items(&id, &input)
        .iter()
        .map(|(index, stack)| format!("{index}={}", canon_stack(stack)))
        .collect();
    let remaining = if remaining.is_empty() { "-".to_string() } else { remaining.join(" ") };
    Ok(format!("value result {} recipe {id} remainders {remaining}", canon_stack(&result)))
}

fn cook(case: &Value) -> Result<String, String> {
    let kind = match case.get("kind").and_then(Value::as_str).ok_or("no kind")? {
        "smelting" => CookingKind::Smelting,
        "blasting" => CookingKind::Blasting,
        "smoking" => CookingKind::Smoking,
        "campfire" => CookingKind::Campfire,
        other => return Err(format!("cooking kind {other}")),
    };
    let input = stack(&case["item"])?;
    Ok(match find_cooking(kind, &input) {
        None => "value result - recipe - time 0 xp 00000000".to_string(),
        Some(recipe) => format!(
            "value result {} recipe {} time {} xp {:08x}",
            canon_stack(&recipe.result.create()),
            recipe.id,
            recipe.cooking_time,
            recipe.experience.to_bits()
        ),
    })
}

fn stonecut(case: &Value) -> Result<String, String> {
    let input = stack(&case["item"])?;
    Ok(match stonecutting::select_by_input(&input).first() {
        None => "value result - recipe -".to_string(),
        Some(recipe) => format!("value result {} recipe {}", canon_stack(&recipe.assemble()), recipe.id),
    })
}

fn smith(case: &Value) -> Result<String, String> {
    let template = stack(&case["template"])?;
    let base = stack(&case["base"])?;
    let addition = stack(&case["addition"])?;
    let input = SmithingInput { template: &template, base: &base, addition: &addition };
    Ok(match find_smithing(&input) {
        None => "value result - recipe -".to_string(),
        Some((recipe, result)) => format!("value result {} recipe {}", canon_stack(&result), recipe.id()),
    })
}

fn run_case(case: &Value) -> Result<String, String> {
    match case.get("op").and_then(Value::as_str).ok_or("no op")? {
        "craft" => craft(case),
        "cook" => cook(case),
        "stonecut" => stonecut(case),
        "smith" => smith(case),
        other => Err(format!("op {other}")),
    }
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe recipe <resources dir> <cases.jsonl> <out.txt>");
        std::process::exit(2);
    }
    let _resources = PathBuf::from(&args[2]);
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
        match serde_json::from_str::<Value>(line) {
            Ok(case) => match run_case(&case) {
                Ok(value) => out.push_str(&format!("{value}\n")),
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
