//! `parity-probe brew <resources> <cases.jsonl> <out.txt>` — the Rust side of the brew differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaBrewOracle.java`).
//!
//! `brew` ticks `beichen-world`'s brewing-stand block entity (`server_tick`, the stand's fuel and brew timer) over
//! the `beichen-menu` mix table on a fresh stand, and snapshots it at the case's tick counts; `place` asks the real
//! brewing stand menu's slot rules (`slot_may_place`); `potion_effects` reads `mc_rules::consumables::POTIONS`. Each
//! prints the oracle's `value …` line, so the two outputs diff byte for byte.

use beichen_menu::brewing::{brewing_menu, VANILLA};
use beichen_menu::{empty_stack, slot_may_place};
use beichen_world::access::LevelAccess;
use beichen_world::brewing::{server_tick, BrewingRecipes, BrewingStand};
use mc_data::block::state_from_name_and_props;
use mc_data::math::BlockPos;
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack};

use crate::ProbeLevel;

/// The brewing stand of the oracle's cases (`VanillaBrewOracle.STAND`).
const STAND: BlockPos = BlockPos { x: 0, y: 64, z: 0 };

/// The mix table and the crafting remainders, as the server's `VanillaRecipes` wires them.
struct ProbeRecipes;

impl BrewingRecipes for ProbeRecipes {
    fn is_ingredient(&self, ingredient: &ItemStack) -> bool {
        VANILLA.is_ingredient(ingredient)
    }
    fn has_mix(&self, source: &ItemStack, ingredient: &ItemStack) -> bool {
        VANILLA.has_mix(source, ingredient)
    }
    fn mix(&self, ingredient: &ItemStack, source: &ItemStack) -> ItemStack {
        VANILLA.mix(ingredient, source)
    }
    fn crafting_remainder(&self, stack: &ItemStack) -> Option<ItemStack> {
        beichen_menu::recipes::crafting_remainder(stack.item).map(|template| template.create())
    }
}

/// A stack from a brew case (`item`, `count`, and `potion` for a `potion_contents` with that potion).
fn stack_from(spec: &serde_json::Value) -> Result<ItemStack, String> {
    let name = spec.get("item").and_then(|v| v.as_str()).ok_or("no item")?;
    let item = mc_data::item::Item::from_name(name).ok_or_else(|| format!("item {name}"))?;
    let mut patch = DataComponentPatch::default();
    if let Some(potion) = spec.get("potion").and_then(|v| v.as_str()) {
        let id = mc_data::registry::protocol_id("minecraft:potion", potion).ok_or_else(|| format!("potion {potion}"))?;
        patch.set_named(
            "potion_contents",
            DataComponent::PotionContents(mc_protocol::item::PotionContents {
                potion: Some(id),
                custom_color: None,
                custom_effects: Vec::new(),
                custom_name: None,
            }),
        );
    }
    let count = spec.get("count").and_then(|v| v.as_i64()).unwrap_or(1) as i32;
    Ok(ItemStack { item, count, patch })
}

/// `item xN pPOTION`, `-` when empty; `p-` for a stack with no potion (the oracle's `canon`).
fn canon(stack: &ItemStack) -> String {
    if stack.is_empty() {
        return "-".to_string();
    }
    let potion = match stack.patch.get_named("potion_contents") {
        Some(DataComponent::PotionContents(pc)) => pc.potion.and_then(|id| mc_data::registry::entry_name("minecraft:potion", id)),
        _ => None,
    };
    format!("{} x{} p{}", stack.item.name(), stack.count, potion.unwrap_or("-"))
}

/// `BrewingStandBlockEntity.serverTick` on a fresh stand, snapshotted after each tick count.
fn brew(case: &serde_json::Value) -> Result<String, String> {
    let mut level = ProbeLevel::new(mc_world::chunk::HeightRange::OVERWORLD, 0, 0)?;
    let stand_state = state_from_name_and_props("minecraft:brewing_stand", &[]).ok_or("brewing_stand state")?;
    level.set_block(STAND, stand_state, 0);
    let mut stand = BrewingStand::empty();
    for (slot, spec) in case.get("slots").and_then(|v| v.as_object()).ok_or("no slots")? {
        let index: usize = slot.parse().map_err(|_| format!("slot {slot}"))?;
        stand.items[index] = stack_from(spec)?;
    }
    // `set` events replace a slot once `at` ticks are done, before the snapshot at `at` (the oracle's order).
    let mut events: std::collections::BTreeMap<i64, Vec<(usize, ItemStack)>> = std::collections::BTreeMap::new();
    if let Some(list) = case.get("set").and_then(|v| v.as_array()) {
        for event in list {
            let at = event.get("at").and_then(|v| v.as_i64()).ok_or("set at")?;
            let slot = event.get("slot").and_then(|v| v.as_u64()).ok_or("set slot")? as usize;
            let stack = match event.get("stack") {
                Some(spec) => stack_from(spec)?,
                None => empty_stack(),
            };
            events.entry(at).or_default().push((slot, stack));
        }
    }
    let ticks: Vec<i64> = case
        .get("ticks")
        .and_then(|v| v.as_array())
        .ok_or("no ticks")?
        .iter()
        .map(|t| t.as_i64().ok_or("tick count"))
        .collect::<Result<_, _>>()?;
    let last = ticks.iter().copied().max().unwrap_or(0);
    let mut snapshots = Vec::new();
    for k in 0..=last {
        if k > 0 {
            server_tick(&mut level, STAND, &mut stand, &ProbeRecipes);
        }
        for (slot, stack) in events.get(&k).into_iter().flatten() {
            stand.items[*slot] = stack.clone();
        }
        if !ticks.contains(&k) {
            continue;
        }
        let items: Vec<String> = stand.items.iter().map(canon).collect();
        snapshots.push(format!(
            "t={} brew={} fuel={} total={} total_fuel={} speed={} items={}",
            k,
            stand.brew_time,
            stand.fuel,
            stand.total_brew_time,
            stand.total_fuel,
            stand.speed_multiplier.to_bits(),
            items.join("|"),
        ));
    }
    Ok(format!("value {}", snapshots.join(" ; ")))
}

/// `Slot.mayPlace` of the brewing stand menu's slot `slot` for the stack.
fn place(case: &serde_json::Value) -> Result<String, String> {
    let slot = case.get("slot").and_then(|v| v.as_u64()).ok_or("no slot")? as usize;
    let stack = stack_from(case.get("stack").ok_or("no stack")?)?;
    let menu = brewing_menu(STAND, 0);
    Ok(format!("value {}", slot_may_place(&menu, slot, &stack) as i32))
}

/// `Potion.getEffects` of one potion of the `Potions` table: `id:duration:amplifier` per effect.
fn potion_effects(case: &serde_json::Value) -> Result<String, String> {
    let name = case.get("potion").and_then(|v| v.as_str()).ok_or("no potion")?;
    let potion = mc_rules::consumables::POTIONS
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| format!("potion {name}"))?;
    let effects: Vec<String> =
        potion.effects.iter().map(|(effect, duration, amplifier)| format!("{effect}:{duration}:{amplifier}")).collect();
    Ok(format!("value {}", if effects.is_empty() { "-".to_string() } else { effects.join(",") }))
}

fn run_case(case: &serde_json::Value) -> Result<String, String> {
    match case.get("op").and_then(|v| v.as_str()).ok_or("no op")? {
        "brew" => brew(case),
        "place" => place(case),
        "potion_effects" => potion_effects(case),
        other => Err(format!("op {other}")),
    }
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe brew <resources dir> <cases.jsonl> <out.txt>");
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
