//! The menu cases of the enchant differential harness (`VanillaEnchantOracle`'s `table`, `anvil`
//! and `grindstone` ops): the enchanting table's offers (`EnchantmentMenu.slotsChanged` and the
//! private `getEnchantmentList`), the anvil (`AnvilMenu.setItemName` → `createResult`) and the
//! grindstone (`GrindstoneMenu.computeResult` and `getExperienceFromItem`). Each runs the production
//! functions of `beichen-menu` on the same inputs the oracle builds, and prints the same line.

use beichen_menu::enchant as menu;
use beichen_menu::{damage, empty_stack, enchantments_for_crafting, max_damage, patched, repair_cost};
use beichen_world::state::World;
use mc_data::block::state_from_name_and_props;
use mc_data::math::{BlockPos, ChunkPos};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack};
use mc_protocol::text::{Text, TextContent};
use mc_rules::enchant::Enchantments;
use mc_world::chunk::{Chunk, HeightRange};

/// The table position of the oracle's menu cases (`VanillaEnchantOracle.TABLE`).
const TABLE: BlockPos = BlockPos { x: 0, y: 64, z: 0 };

fn qualify(name: &str) -> String {
    if name.contains(':') { name.to_string() } else { format!("minecraft:{name}") }
}

/// `name:level,...` in list order by synced id, or `-` when empty.
fn instances(reg: &Enchantments, list: &[(i32, i32)]) -> String {
    if list.is_empty() {
        return "-".to_string();
    }
    list.iter()
        .map(|(id, level)| format!("{}:{}", qualify(reg.name_of(*id).unwrap_or("?")), level))
        .collect::<Vec<_>>()
        .join(",")
}

/// A stack from a menu case (`item`, `count`, `damage`, `repair_cost`, `name`, `enchants`), the
/// components the oracle's `build` sets: enchantments go under `stored_enchantments` for a book.
pub(crate) fn stack_from(spec: &serde_json::Value, reg: &Enchantments) -> Result<ItemStack, String> {
    let name = spec.get("item").and_then(|v| v.as_str()).ok_or("no item")?;
    let item = mc_data::item::Item::from_name(name).ok_or_else(|| format!("item {name}"))?;
    let count = spec.get("count").and_then(|v| v.as_i64()).unwrap_or(1) as i32;
    let mut patch = DataComponentPatch::default();
    let max = max_damage(&ItemStack { item, count, patch: DataComponentPatch::default() });
    if let Some(d) = spec.get("damage").and_then(|v| v.as_i64()) {
        // `ItemStack.setDamageValue` clamps to `[0, getMaxDamage()]`.
        patch.set_named("damage", DataComponent::Int((d as i32).clamp(0, max)));
    }
    if let Some(r) = spec.get("repair_cost").and_then(|v| v.as_i64()) {
        patch.set_named("repair_cost", DataComponent::Int(r as i32));
    }
    if let Some(n) = spec.get("name").and_then(|v| v.as_str()) {
        patch.set_named("custom_name", DataComponent::Component(Box::new(Text::literal(n))));
    }
    if let Some(obj) = spec.get("enchants").and_then(|v| v.as_object()) {
        let mut list = Vec::new();
        for (ench, level) in obj {
            let id = reg.id_of(ench).ok_or_else(|| format!("enchantment {ench}"))?;
            list.push((id, level.as_i64().unwrap_or(0) as i32));
        }
        let key = if name == "minecraft:enchanted_book" { "stored_enchantments" } else { "enchantments" };
        patch.set_named(key, DataComponent::Enchantments(list));
    }
    Ok(ItemStack { item, count, patch })
}

/// The stack at `key` of a case, or an empty stack when the case leaves it out.
fn optional_stack(case: &serde_json::Value, key: &str, reg: &Enchantments) -> Result<ItemStack, String> {
    match case.get(key) {
        Some(spec) => stack_from(spec, reg),
        None => Ok(empty_stack()),
    }
}

/// `value`-line canonical form of a result stack (`item xN dD rR eENCH nNAME`), `-` when empty.
pub(crate) fn canon(stack: &ItemStack, reg: &Enchantments) -> String {
    if stack.is_empty() {
        return "-".to_string();
    }
    let mut enchants: Vec<String> = enchantments_for_crafting(stack)
        .into_iter()
        .map(|(id, level)| format!("{}:{}", qualify(reg.name_of(id).unwrap_or("?")), level))
        .collect();
    enchants.sort();
    let name = patched(stack, "custom_name").and_then(|d| match d {
        DataComponent::Component(t) => match &t.content {
            TextContent::Text(s) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    });
    format!(
        "{} x{} d{} r{} e{} n{}",
        stack.item.name(),
        stack.count,
        damage(stack),
        repair_cost(stack),
        if enchants.is_empty() { "-".to_string() } else { enchants.join(",") },
        name.unwrap_or_else(|| "-".to_string()),
    )
}

/// A scratch directory for one offline world, removed when the case is done.
struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `EnchantmentMenu.slotsChanged` over the case's bookshelf and blocker cells, then each button's offer list.
fn table(case: &serde_json::Value, reg: &Enchantments) -> Result<String, String> {
    let scratch = Scratch(std::env::temp_dir().join(format!("beichen-enchant-table-{}", std::process::id())));
    let mut world = World::open_at(scratch.0.clone(), false, None, 1, HeightRange::OVERWORLD, true)
        .map_err(|e| format!("offline world: {e}"))?;
    for x in -1..=1 {
        for z in -1..=1 {
            world.insert_offline_chunk(Chunk::new(ChunkPos::new(x, z), HeightRange::OVERWORLD));
        }
    }
    for cell in case.get("blocks").and_then(|v| v.as_array()).ok_or("no blocks")? {
        let cell = cell.as_array().ok_or("block cell")?;
        let at = BlockPos {
            x: TABLE.x + cell[0].as_i64().unwrap_or(0) as i32,
            y: TABLE.y + cell[1].as_i64().unwrap_or(0) as i32,
            z: TABLE.z + cell[2].as_i64().unwrap_or(0) as i32,
        };
        let name = cell[3].as_str().ok_or("block name")?;
        let state = state_from_name_and_props(name, &[]).ok_or_else(|| format!("block {name}"))?;
        if !world.set_block(at, state) {
            return Err(format!("set_block refused at {} {} {}", at.x, at.y, at.z));
        }
    }
    let item = stack_from(case, reg)?;
    let seed = case.get("seed").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let shelves = menu::bookshelves(&world, TABLE);
    let (costs, clues) = menu::enchantment_costs(reg, &item, shelves, seed);
    let lists: Vec<String> = (0..3)
        .map(|i| {
            if costs[i] > 0 {
                instances(reg, &menu::selected_enchantments(reg, &item, costs[i], seed, i as i32))
            } else {
                "-".to_string()
            }
        })
        .collect();
    Ok(format!(
        "value shelves={} costs={},{},{} clues={}:{},{}:{},{}:{} lists={}",
        shelves,
        costs[0],
        costs[1],
        costs[2],
        clues[0].0,
        clues[0].1,
        clues[1].0,
        clues[1].1,
        clues[2].0,
        clues[2].1,
        lists.join("|"),
    ))
}

/// `AnvilMenu.createResult` for the two inputs and the rename.
fn anvil(case: &serde_json::Value, reg: &Enchantments) -> Result<String, String> {
    let left = stack_from(case.get("left").ok_or("no left")?, reg)?;
    let right = optional_stack(case, "right", reg)?;
    let name = case.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let creative = case.get("creative").and_then(|v| v.as_bool()).unwrap_or(false);
    Ok(match menu::anvil_result(reg, &left, &right, name, creative) {
        None => "value cost=0 rcc=0 only=0 result=-".to_string(),
        Some(r) => format!(
            "value cost={} rcc={} only={} result={}",
            r.cost,
            r.repair_item_count_cost,
            r.only_renaming as i32,
            canon(&r.stack, reg),
        ),
    })
}

/// `GrindstoneMenu.computeResult` and the experience of both inputs.
fn grindstone(case: &serde_json::Value, reg: &Enchantments) -> Result<String, String> {
    let top = optional_stack(case, "top", reg)?;
    let bottom = optional_stack(case, "bottom", reg)?;
    let result = match menu::grindstone_result(&top, &bottom) {
        Some(stack) => canon(&stack, reg),
        None => "-".to_string(),
    };
    Ok(format!(
        "value result={} xp={},{}",
        result,
        menu::grindstone_xp(reg, &top),
        menu::grindstone_xp(reg, &bottom),
    ))
}

/// One menu case; `op` is `table`, `anvil` or `grindstone`.
pub fn run(op: &str, case: &serde_json::Value, reg: &Enchantments) -> Result<String, String> {
    match op {
        "table" => table(case, reg),
        "anvil" => anvil(case, reg),
        "grindstone" => grindstone(case, reg),
        other => Err(format!("op {other}")),
    }
}
