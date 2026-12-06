//! `parity-probe durability <resources> <cases.jsonl> <out.txt>` — the Rust side of the durability differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaDurabilityOracle.java`, driver `tools/parity/test_durability_parity.py`).
//!
//! Each case reseeds the level RNG (`RandomSource.create(seed)`, the legacy LCG) and runs one wear path through the
//! pure rules of `mc_rules::durability`: `hurt` (`ItemStack.hurtAndBreak`), `armor` (the armour step of
//! `damage::hurt`, then `hurtAndBreak` per piece in vanilla's order), `mine` (`Item.mineBlock`) and `weapon`
//! (`ItemStack.postHurtEnemy`). Each output ends with `rng=` (the next `nextInt(1000000)`), which proves both sides drew
//! the same number of Unbreaking rolls.

use mc_data::block::Block;
use mc_data::item::Item;
use mc_nbt::Compound;
use mc_random::LegacyRandomSource;
use mc_rules::attributes::EquipmentSlot;
use mc_rules::damage::{self, ArmorPiece, DamageSource, Difficulty, HurtInput};
use mc_rules::durability::{self, Durability, Wearer};
use mc_rules::enchant::{self, NoRand};
use serde_json::Value;

use crate::enchant::components;

/// The stack a spec describes: its name, enchantments as the `minecraft:enchantments` compound, and its durability.
struct Spec {
    name: String,
    item: Item,
    comps: Compound,
    state: Durability,
    damageable: bool,
}

fn spec_of(spec: &Value) -> Result<Spec, String> {
    let name = spec.get("item").and_then(Value::as_str).ok_or("no item")?.to_string();
    let item = Item::from_name(&name).ok_or_else(|| format!("item {name}"))?;
    let stack = crate::loot::stack(Some(&serde_json::json!({
        "id": name,
        "ench": spec.get("enchants").cloned().unwrap_or(Value::Null),
    })))?;
    let max_damage = beichen_menu::max_damage(&stack);
    let damage = spec.get("damage").and_then(Value::as_i64).unwrap_or(0) as i32;
    let state = Durability { damage: 0, max_damage, count: 1 }.with_damage(damage);
    Ok(Spec { name, item, comps: components(spec.get("enchants")), state, damageable: max_damage > 0 })
}

fn wearer<'a>(spec: &'a Spec, creative: bool) -> Wearer<'a> {
    Wearer {
        item_id: spec.item.0 as u32,
        item_name: &spec.name,
        enchantments: &spec.comps,
        damageable: spec.damageable,
        infinite_materials: creative,
    }
}

/// `dmg=<d> count=<c>`, or `dmg=- count=0` once the stack is gone (vanilla reads no damage from an emptied stack).
fn state_text(state: Durability) -> String {
    if state.count <= 0 {
        return "dmg=- count=0".to_string();
    }
    format!("dmg={} count={}", state.damage, state.count)
}

/// `broke= event=` for a single stack. `stats` is 1 when the owner got an `ITEM_BROKEN` award (the
/// `hurtAndBreak(amount, owner, slot)` overload, which the mine and weapon paths use), else 0.
fn break_tail(name: &str, broke: bool, slot: EquipmentSlot, awards_stat: bool) -> String {
    if broke {
        format!("broke={name} event={} stats={}", durability::equipment_break_event(slot), u8::from(awards_stat))
    } else {
        "broke=- event=- stats=0".to_string()
    }
}

fn slot_of(name: &str) -> Result<EquipmentSlot, String> {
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

fn hurt_case(case: &Value, rng: &mut LegacyRandomSource) -> Result<String, String> {
    let spec = spec_of(case)?;
    let slot = slot_of(case.get("slot").and_then(Value::as_str).unwrap_or("mainhand"))?;
    let owner = case.get("owner").and_then(Value::as_str).unwrap_or("none");
    let amount = case.get("amount").and_then(Value::as_i64).ok_or("no amount")? as i32;
    let reg = enchant::registry();
    let out = durability::hurt_and_break(reg, spec.state, wearer(&spec, owner == "creative"), amount, rng);
    // The consumer overload of `hurtAndBreak` never awards ITEM_BROKEN.
    let fields = break_tail(&spec.name, out.broke, slot, false);
    Ok(format!("value {} {fields} rng={}", state_text(out.stack), rng.next_int_bound(1000000)))
}

fn mine_case(case: &Value, rng: &mut LegacyRandomSource) -> Result<String, String> {
    let spec = spec_of(case)?;
    let creative = case.get("creative").and_then(Value::as_bool).unwrap_or(false);
    let block = case.get("block").and_then(Value::as_str).ok_or("no block")?;
    let destroy_speed = Block::from_name(block)
        .ok_or_else(|| format!("block {block}"))?
        .default_state()
        .physics()
        .destroy_speed;
    let stack = crate::loot::stack(Some(&serde_json::json!({
        "id": spec.name,
        "ench": case.get("enchants").cloned().unwrap_or(Value::Null),
    })))?;
    let per_block = mc_loot::tool_damage_per_block(&stack);
    let amount = durability::mine_block_damage(per_block, destroy_speed);
    let out = durability::hurt_and_break(enchant::registry(), spec.state, wearer(&spec, creative), amount, rng);
    let fields = break_tail(&spec.name, out.broke, EquipmentSlot::Mainhand, true);
    Ok(format!("value {} {fields} rng={}", state_text(out.stack), rng.next_int_bound(1000000)))
}

fn weapon_case(case: &Value, rng: &mut LegacyRandomSource) -> Result<String, String> {
    let spec = spec_of(case)?;
    let creative = case.get("creative").and_then(Value::as_bool).unwrap_or(false);
    let per_attack = weapon_per_attack(spec.item)?;
    let out = durability::hurt_and_break(enchant::registry(), spec.state, wearer(&spec, creative), per_attack, rng);
    let fields = break_tail(&spec.name, out.broke, EquipmentSlot::Mainhand, true);
    Ok(format!("value {} {fields} rng={}", state_text(out.stack), rng.next_int_bound(1000000)))
}

/// `Weapon.itemDamagePerAttack` of the item's `minecraft:weapon` component, 0 when it has none.
fn weapon_per_attack(item: Item) -> Result<i32, String> {
    let Some(snbt) = item.components_snbt() else { return Ok(0) };
    let tag = mc_nbt::snbt::parse(snbt).map_err(|error| format!("components: {error:?}"))?;
    let Some(weapon) = tag.as_compound().and_then(|c| c.get("minecraft:weapon")) else { return Ok(0) };
    Ok(damage::parse_weapon(weapon).map(|w| w.item_damage_per_attack).unwrap_or(0))
}

/// `LivingEntity.getDamageAfterArmorAbsorb` on a player (`hurtArmor` → `doHurtEquipment`): the armour step of
/// `damage::hurt` decides which pieces take durability, then each piece is `hurtAndBreak` in vanilla's order.
fn armor_case(case: &Value, rng: &mut LegacyRandomSource) -> Result<String, String> {
    let creative = case.get("creative").and_then(Value::as_bool).unwrap_or(false);
    let type_name = case.get("damage_type").and_then(Value::as_str).ok_or("no damage_type")?;
    let ty = damage::damage_type(type_name).ok_or_else(|| format!("damage type {type_name}"))?;
    let slots = case.get("slots").and_then(Value::as_object).ok_or("no slots")?;
    // Vanilla's order: FEET, LEGS, CHEST, HEAD.
    const ORDER: [(&str, EquipmentSlot); 4] = [
        ("feet", EquipmentSlot::Feet),
        ("legs", EquipmentSlot::Legs),
        ("chest", EquipmentSlot::Chest),
        ("head", EquipmentSlot::Head),
    ];
    let mut specs: Vec<(&str, EquipmentSlot, Option<Spec>)> = Vec::new();
    for (name, slot) in ORDER {
        let spec = match slots.get(name) {
            Some(s) => Some(spec_of(s)?),
            None => None,
        };
        specs.push((name, slot, spec));
    }
    let pieces: Vec<ArmorPiece> = specs
        .iter()
        .map(|(_, slot, spec)| match spec {
            Some(s) => ArmorPiece {
                slot: *slot,
                components: Some(&s.comps),
                is_damageable: s.damageable,
                can_be_hurt: true,
                equippable_damage_on_hurt: true,
            },
            None => ArmorPiece::empty(*slot),
        })
        .collect();
    let mut no_rand = NoRand;
    let mut input = HurtInput {
        damage: case.get("damage").and_then(Value::as_f64).ok_or("no damage")? as f32,
        source: DamageSource { ty, ..DamageSource::default() },
        invulnerable: false,
        dead: false,
        fire_resistance: false,
        sleeping: false,
        damage_cooldown_time: 0,
        last_hurt: 0.0,
        armor: 0.0,
        armor_toughness: 0.0,
        absorption: 0.0,
        resistance_amplifier: None,
        freeze_hurts_extra: false,
        helmet_present: specs.iter().any(|(_, s, spec)| *s == EquipmentSlot::Head && spec.is_some()),
        is_using_item: false,
        block_elapsed_ticks: 0,
        blocks_attacks: None,
        armor_pieces: &pieces,
        self_inflicted: false,
        witch_resistant: false,
        attacker_weapon_components: None,
        victim_pos: (0.0, 0.0, 0.0),
        victim_attacker_dist_sq: f64::INFINITY,
        victim_yaw_deg: 0.0,
        difficulty: Difficulty::Normal,
        is_player: true,
        source_is_creative_player: false,
        enchantments: enchant::registry(),
        rand: &mut no_rand,
        armor_absorb_max: 20.0,
    };
    let result = damage::hurt(&mut input);
    // Each piece's hit, in the order the armour step emitted them.
    let mut states: Vec<Option<Durability>> = specs.iter().map(|(_, _, spec)| spec.as_ref().map(|s| s.state)).collect();
    let mut broken: Vec<EquipmentSlot> = Vec::new();
    for (slot, amount) in result.armor_damage[..result.armor_damage_len].iter() {
        let index = specs.iter().position(|(_, s, _)| s == slot).ok_or("armour slot")?;
        let (Some(current), Some(spec)) = (states[index], specs[index].2.as_ref()) else { continue };
        let out = durability::hurt_and_break(enchant::registry(), current, wearer(spec, creative), *amount, rng);
        states[index] = Some(out.stack);
        if out.broke {
            broken.push(*slot);
        }
    }
    let mut text = String::from("value");
    for ((name, _, _), state) in specs.iter().zip(&states) {
        if let Some(s) = state {
            if s.count <= 0 {
                text.push_str(&format!(" {name}=-/0"));
            } else {
                text.push_str(&format!(" {name}={}/{}", s.damage, s.count));
            }
        }
    }
    for slot in &broken {
        text.push_str(&format!(" break:{}={}", slot_name(*slot), durability::equipment_break_event(*slot)));
    }
    // Each broken piece is an ITEM_BROKEN award to the player (`onEquippedItemBroken`).
    Ok(format!("{text} stats={} rng={}", broken.len(), rng.next_int_bound(1000000)))
}

fn slot_name(slot: EquipmentSlot) -> &'static str {
    match slot {
        EquipmentSlot::Feet => "feet",
        EquipmentSlot::Legs => "legs",
        EquipmentSlot::Chest => "chest",
        EquipmentSlot::Head => "head",
        _ => "other",
    }
}

fn run_case(case: &Value) -> Result<String, String> {
    let seed = case.get("seed").and_then(Value::as_i64).unwrap_or(0);
    let mut rng = LegacyRandomSource::new(seed);
    match case.get("op").and_then(Value::as_str).ok_or("no op")? {
        "hurt" => hurt_case(case, &mut rng),
        "armor" => armor_case(case, &mut rng),
        "mine" => mine_case(case, &mut rng),
        "weapon" => weapon_case(case, &mut rng),
        "thorns" => thorns_case(case, &mut rng),
        other => Err(format!("op {other}")),
    }
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe durability <resources dir> <cases.jsonl> <out.txt>");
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

/// `thorns`: `EnchantmentHelper.doPostAttackEffects` for a player hit by another player who wears armour. The victim's
/// armour walk (`mc_rules::enchant::victim_post_attack_effects`) draws the chance and Unbreaking rolls from the level
/// RNG and the `DamageEntity` amount from the attacker's own RNG (seeded `seed + 1`, as the oracle's attacker random).
/// Output: each present piece's state, the hits as `<float bits>:<message id>`, the broken pieces' break events, the
/// `ITEM_BROKEN` awards, and the next level-RNG draw.
fn thorns_case(case: &Value, rng: &mut LegacyRandomSource) -> Result<String, String> {
    use mc_rules::enchant::{DamageQuery, EntityQuery, PostAttackStep, VictimPiece};
    const ORDER: [(&str, EquipmentSlot); 4] = [
        ("feet", EquipmentSlot::Feet),
        ("legs", EquipmentSlot::Legs),
        ("chest", EquipmentSlot::Chest),
        ("head", EquipmentSlot::Head),
    ];
    let creative = case.get("creative").and_then(Value::as_bool).unwrap_or(false);
    let seed = case.get("seed").and_then(Value::as_i64).unwrap_or(0);
    let slots = case.get("slots").and_then(Value::as_object).ok_or("no slots")?;
    let mut specs: Vec<(&str, EquipmentSlot, Spec)> = Vec::new();
    for (name, slot) in ORDER {
        if let Some(s) = slots.get(name) {
            specs.push((name, slot, spec_of(s)?));
        }
    }
    let mut pieces: Vec<VictimPiece<'_>> = specs
        .iter()
        .map(|(_, slot, s)| VictimPiece {
            slot: *slot,
            components: &s.comps,
            item_id: s.item.0 as u32,
            item_name: &s.name,
            damageable: s.damageable,
            stack: s.state,
        })
        .collect();
    let victim = EntityQuery { entity_type_name: Some("minecraft:player"), is_player: true, ..Default::default() };
    let mut attacker_rng = LegacyRandomSource::new(seed.wrapping_add(1));
    let steps = enchant::victim_post_attack_effects(
        enchant::registry(),
        &mut pieces,
        creative,
        victim,
        DamageQuery::default(),
        rng,
        &mut attacker_rng,
    );
    let mut hits = Vec::new();
    let mut broken = 0;
    for step in steps {
        match step {
            PostAttackStep::Damage { amount, damage_type, .. } => {
                hits.push(format!("{}:{}", amount.to_bits() as i32, damage_type.trim_start_matches("minecraft:")));
            }
            PostAttackStep::Wear { outcome, .. } => {
                if outcome.broke {
                    broken += 1;
                }
            }
            PostAttackStep::Other(_) => return Err("thorns walk produced a non-thorns effect".to_string()),
        }
    }
    let mut text = String::from("value");
    for ((name, _, _), piece) in specs.iter().zip(&pieces) {
        if piece.stack.count <= 0 {
            text.push_str(&format!(" {name}=-/0"));
        } else {
            text.push_str(&format!(" {name}={}/{}", piece.stack.damage, piece.stack.count));
        }
    }
    text.push_str(&format!(" hits=[{}]", hits.join(",")));
    for ((name, slot, _), piece) in specs.iter().zip(&pieces) {
        if piece.stack.count <= 0 {
            text.push_str(&format!(" break:{name}={}", durability::equipment_break_event(*slot)));
        }
    }
    Ok(format!("{text} stats={broken} rng={}", rng.next_int_bound(1000000)))
}
