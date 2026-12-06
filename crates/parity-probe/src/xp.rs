//! `parity-probe xp <resources> <cases.jsonl> <out.txt>` — the Rust side of the experience differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaXpOracle.java`, `tools/parity/test_xp_parity.py`).
//!
//! Each input line is one case with the same `op` and fields the oracle reads. Our `mc_rules::experience`
//! functions (the ones the server's XP paths call: `ExperienceBar::give_points`, `give_levels`,
//! `experience_value`, `block_xp_range`, `xp_needed`) and `mc_rules::enchant::process_block_experience` run on those
//! inputs, and the probe prints `case N` and one result line per case in the oracle's format, so the two outputs
//! diff byte for byte. Floats are printed as their IEEE bits, both sides.

use mc_random::LegacyRandomSource;
use mc_rules::enchant::NoRand;
use mc_rules::experience::{self, BlockXp, ExperienceBar};

use crate::enchant;
use mc_protocol::item::ItemStack;

fn int(case: &serde_json::Value, key: &str) -> Result<i64, String> {
    case.get(key).and_then(|v| v.as_i64()).ok_or_else(|| format!("no {key}"))
}

/// The player's bar from a case: `level`, `progress_bits` (the float's IEEE bits), `total`.
fn bar_of(case: &serde_json::Value) -> Result<ExperienceBar, String> {
    Ok(ExperienceBar {
        level: int(case, "level")? as i32,
        progress: f32::from_bits(int(case, "progress_bits")? as u32),
        total: int(case, "total")? as i32,
    })
}

fn bar_line(bar: &ExperienceBar) -> String {
    format!("value {} {:08x} {}", bar.level, bar.progress.to_bits(), bar.total)
}

/// `ExperienceOrb.awardWithDirection` without the merge: the piece values of an award, in order.
fn orb_pieces(amount: i32) -> String {
    let mut out = String::from("value");
    let mut remaining = amount;
    while remaining > 0 {
        let piece = experience::experience_value(remaining);
        remaining -= piece;
        out.push_str(&format!(" {piece}"));
    }
    out
}

/// `DropExperienceBlock` draws: `xpRange.sample(random)` then `processBlockExperience` with a diamond pickaxe,
/// Silk Touch or not.
fn block_xp(case: &serde_json::Value) -> Result<String, String> {
    let name = case.get("block").and_then(|v| v.as_str()).ok_or("no block")?;
    let range = experience::block_xp_range(name).ok_or_else(|| format!("no xp range for {name}"))?;
    let silk = case.get("silk").and_then(|v| v.as_bool()).unwrap_or(false);
    let tool = if silk {
        enchant::components(Some(&serde_json::json!({"minecraft:silk_touch": 1})))
    } else {
        enchant::components(None)
    };
    let reg = mc_rules::enchant::registry();
    let mut rng = LegacyRandomSource::new(int(case, "seed")?);
    let mut out = String::from("value");
    for _ in 0..int(case, "draws")? {
        let sampled = match range {
            BlockXp::Constant(v) => v,
            BlockXp::Uniform(min, max) => rng.next_int_bound(max - min + 1) + min,
        };
        let amount = mc_rules::enchant::process_block_experience(reg, &tool, sampled, &mut NoRand);
        out.push_str(&format!(" {amount}"));
    }
    Ok(out)
}

/// `Mob.getBaseExperienceReward` and `LivingEntity.shouldDropExperience` for a real mob (`VanillaXpOracle.mob`): the
/// case's baby, jockey and slime-size state, its equipment with drop chances, `Entity.random` as a `LegacyRandomSource`
/// of `seed`, and the `nextInt` draws in vanilla's order.
fn mob_xp(case: &serde_json::Value) -> Result<String, String> {
    let name = case.get("type").and_then(|v| v.as_str()).ok_or("no type")?;
    let baby = case.get("baby").and_then(|v| v.as_bool()).unwrap_or(false);
    let jockey = case.get("jockey").and_then(|v| v.as_bool()).unwrap_or(false);
    let size = case.get("size").and_then(|v| v.as_i64()).map(|s| s as i32);
    let mut rng = LegacyRandomSource::new(int(case, "seed")?);
    let mut worn: Vec<(&str, ItemStack, f32)> = Vec::new();
    for entry in case.get("equip").and_then(|v| v.as_array()).map(Vec::as_slice).unwrap_or(&[]) {
        let slot = entry.get("slot").and_then(|v| v.as_str()).ok_or("no slot")?;
        let item = entry.get("item").and_then(|v| v.as_str()).ok_or("no item")?;
        let chance = f32::from_bits(int(entry, "chance")? as u32);
        worn.push((slot, crate::loot::stack(Some(&serde_json::json!({ "id": item })))?, chance));
    }
    let mut equipment = mc_loot::EntityEquipment::default();
    for (slot, stack, chance) in &worn {
        let item = Some(mc_loot::EquippedItem { stack, drop_chance: *chance });
        match *slot {
            "mainhand" => equipment.mainhand = item,
            "offhand" => equipment.offhand = item,
            "feet" => equipment.feet = item,
            "legs" => equipment.legs = item,
            "chest" => equipment.chest = item,
            "head" => equipment.head = item,
            "body" => equipment.body = item,
            "saddle" => equipment.saddle = item,
            other => return Err(format!("slot {other}")),
        }
    }
    let info = mc_loot::EntityInfo {
        type_name: Some(name),
        is_living: true,
        is_jockey: jockey,
        slime_size: size,
        flags: mc_loot::EntityFlagsState { is_baby: baby, ..Default::default() },
        equipment,
        ..Default::default()
    };
    let ctx = mc_loot::LootContext { this_entity: Some(&info), ..Default::default() };
    let drop = mc_loot::should_drop_experience(name, baby);
    let reward = mc_loot::base_experience_reward(name, &ctx, &mut |n| rng.next_int_bound(n));
    Ok(format!("value {} {reward}", drop as i32))
}

/// `ExperienceOrb.repairPlayerItems` (`VanillaXpOracle.repair`): the equipment in `EquipmentSlot.VALUES` order with each
/// stack's damage, the orb amount and the player's stream. Output: `value <XP left> <damage of each item>`.
fn repair_xp(case: &serde_json::Value) -> Result<String, String> {
    let amount = int(case, "amount")? as i32;
    let mut rng = LegacyRandomSource::new(int(case, "seed")?);
    let items = case.get("items").and_then(|v| v.as_array()).ok_or("no items")?;
    let mut mend = Vec::new();
    for entry in items {
        let name = entry.get("item").and_then(|v| v.as_str()).ok_or("no item")?;
        let stack = crate::loot::stack(Some(&serde_json::json!({ "id": name })))?;
        let enchants = entry.get("mending").and_then(|v| v.as_bool()).unwrap_or(false).then(|| serde_json::json!({ "minecraft:mending": 1 }));
        mend.push(mc_rules::enchant::MendItem {
            components: enchant::components(enchants.as_ref()),
            damage: int(entry, "damage")? as i32,
            max_damage: mc_loot::stack_max_damage(&stack).unwrap_or(0),
        });
    }
    let left = mc_rules::enchant::repair_player_items(mc_rules::enchant::registry(), &mut mend, amount, &mut rng);
    let mut out = format!("value {left}");
    for item in &mend {
        out.push_str(&format!(" {}", item.damage));
    }
    Ok(out)
}

/// `Player.setExperiencePoints` / `setExperienceLevels` through `ExperienceCommand`'s own `Type.set` lambdas
/// (`VanillaXpOracle.set`), against `ExperienceBar::set_points` / `set_levels`.
fn set_xp(case: &serde_json::Value, points: bool) -> Result<String, String> {
    let mut bar = bar_of(case)?;
    let amount = int(case, "amount")? as i32;
    if points {
        return Ok(if bar.set_points(amount) { bar_line(&bar) } else { "refused".to_string() });
    }
    bar.set_levels(amount);
    Ok(bar_line(&bar))
}

fn run_case(case: &serde_json::Value) -> Result<String, String> {
    let op = case.get("op").and_then(|v| v.as_str()).ok_or("no op")?;
    match op {
        "points" => {
            let mut bar = bar_of(case)?;
            bar.give_points(int(case, "amount")? as i32);
            Ok(bar_line(&bar))
        }
        "levels" => {
            let mut bar = bar_of(case)?;
            bar.give_levels(int(case, "amount")? as i32);
            Ok(bar_line(&bar))
        }
        // `Player.onEnchantmentPerformed` (`Player`): `experienceLevel -= cost`, reset when negative.
        "enchant_cost" => {
            let mut bar = bar_of(case)?;
            bar.give_levels(-(int(case, "cost")? as i32));
            Ok(bar_line(&bar))
        }
        "needed" => Ok(format!("value {}", experience::xp_needed(int(case, "level")? as i32))),
        "orb_split" => Ok(orb_pieces(int(case, "amount")? as i32)),
        "block_xp" => block_xp(case),
        "set_points" => set_xp(case, true),
        "set_levels" => set_xp(case, false),
        "repair" => repair_xp(case),
        "mob" => mob_xp(case),
        other => Err(format!("op {other}")),
    }
}

/// Entry point for `parity-probe xp <resources> <cases.jsonl> <out.txt>`.
pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe xp <resources dir> <cases.jsonl> <out.txt>");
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
