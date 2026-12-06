//! `parity-probe dig <resources> <cases.jsonl> <out.txt>` — the Rust side of the mining-speed differential
//! harness (`tools/parity/java/dev/beichen/parity/VanillaDigOracle.java`).
//!
//! Each input line is one case: the block, the held item (or the empty hand) and the enchantments on it, an
//! Aqua Affinity helmet, the Haste / Conduit Power / Mining Fatigue amplifiers, and the eye-in-water and on-ground
//! flags. The probe builds the player's attribute values the way the server does: the player's base values
//! (`AttributeMap::player`) plus the enchantment attribute modifiers `mc_rules` collects for each equipment slot.
//! It then runs the server's own `dig_speed` / `dig_progress` on them and prints the destroy speed, the destroy
//! progress, `hasCorrectToolForDrops` and the three attribute values, floats as IEEE bits, so the outputs diff
//! byte for byte.

use beichen_server::gameplay::blocks::{dig_progress, dig_speed, DigInputs};
use mc_data::block::Block;
use mc_data::item::Item;
use mc_protocol::item::{DataComponentPatch, ItemStack};
use mc_rules::attributes::{self, AttributeMap, AttributeModifier, EquipmentSlot};
use mc_rules::enchant;
use serde_json::{json, Value};

use crate::enchant::components;

/// A held item with no components of its own: its tool rules are the item's defaults.
fn held(name: &str) -> Result<ItemStack, String> {
    let item = Item::from_name(name).ok_or_else(|| format!("item {name}"))?;
    Ok(ItemStack { item, count: 1, patch: DataComponentPatch::default() })
}

/// `EnchantmentHelper.forEachModifier(stack, slot, …)` (`EnchantmentHelper`), each modifier added to
/// the player's attribute as a transient modifier.
fn apply_enchant_modifiers(map: &mut AttributeMap, enchants: Option<&Value>, slot: EquipmentSlot) -> Result<(), String> {
    let comps = components(enchants);
    let mut mods = Vec::new();
    attributes::collect_enchant_attribute_modifiers(enchant::registry(), &comps, slot, &mut mods);
    for m in mods {
        let def = attributes::by_name(&m.attribute).ok_or_else(|| format!("attribute {}", m.attribute))?;
        map.ensure(def).add_or_update_transient_modifier(AttributeModifier {
            id: m.id,
            amount: m.amount,
            operation: m.operation,
        });
    }
    Ok(())
}

fn run_case(case: &Value) -> Result<String, String> {
    let block_name = case.get("block").and_then(Value::as_str).ok_or("no block")?;
    let state = Block::from_name(block_name).ok_or_else(|| format!("block {block_name}"))?.default_state();
    let tool_name = case.get("tool").and_then(Value::as_str);
    let tool = match tool_name {
        Some(name) => held(name)?,
        None => mc_loot::EMPTY_STACK,
    };
    let flag = |key: &str, default: bool| case.get(key).and_then(Value::as_bool).unwrap_or(default);
    let amp = |key: &str| case.get(key).and_then(Value::as_i64).map(|v| v as i32);

    let mut map = AttributeMap::player();
    // Enchantments belong to the held item: the empty hand carries none.
    if tool_name.is_some() {
        apply_enchant_modifiers(&mut map, case.get("enchants"), EquipmentSlot::Mainhand)?;
    }
    if flag("aqua", false) {
        apply_enchant_modifiers(&mut map, Some(&json!({"minecraft:aqua_affinity": 1})), EquipmentSlot::Head)?;
    }

    let d = DigInputs {
        tool: &tool,
        mining_efficiency: map.value_now("minecraft:mining_efficiency"),
        block_break_speed: map.value_now("minecraft:block_break_speed"),
        submerged_mining_speed: map.value_now("minecraft:submerged_mining_speed"),
        haste: amp("haste"),
        conduit_power: amp("conduit"),
        mining_fatigue: amp("fatigue"),
        eye_in_water: flag("water", false),
        on_ground: flag("ground", true),
    };
    let correct = mc_loot::has_correct_tool_for_drops(state, Some(&tool));
    Ok(format!(
        "value hardness={:08x} correct={} speed={:08x} progress={:08x} eff={:016x} bbs={:016x} sub={:016x}",
        state.physics().destroy_speed.to_bits(),
        u8::from(correct),
        dig_speed(&d, state).to_bits(),
        dig_progress(&d, state).to_bits(),
        d.mining_efficiency.to_bits(),
        d.block_break_speed.to_bits(),
        d.submerged_mining_speed.to_bits(),
    ))
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe dig <resources dir> <cases.jsonl> <out.txt>");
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
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        out.push_str(&format!("case {index}\n"));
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
