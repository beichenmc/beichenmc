//! `parity-probe combat <resources> <cases.jsonl> <out.txt>` — the Rust side of the combat differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaCombatOracle.java`, driver `tools/parity/test_combat_parity.py`).
//!
//! Each case is one of the ops the oracle runs on vanilla: `hurt` and `absorb` (the actuallyHurt armor, magic and
//! absorption steps through `damage::hurt`), `knockback` (`LivingEntity.getKnockback`), `strength` (the attack-strength
//! delay, scale and base-damage factor), `crit` (the `canCriticalAttack` gate), `attack` (`Player.attack`'s damage and
//! sweep numbers through `attack::player_attack`), `block` (`applyItemBlocking` for a shield), `difficulty`
//! (`Player.hurtServer` scaling), `fire` (`doPostAttackEffects` ignite), `impale` (`modifyDamage` of a trident),
//! `punch` (`AbstractArrow.doKnockback`) and `arrow` (`AbstractArrow.onHitEntity` damage). Floats are printed as IEEE
//! bits, so the two outputs diff byte for byte.

use mc_data::math::Vec3;
use mc_nbt::Tag;
use mc_rules::attack::{self, AttackerInput, VictimInput, WeaponInput};
use mc_rules::enchant::{self, AppliedEffect, EntityQuery, NoRand};
use mc_rules::attributes::EquipmentSlot;
use mc_rules::damage::{self, ArmorPiece, DamageSource, Difficulty, HurtInput};
use mc_rules::projectile;
use serde_json::{json, Value};

use crate::enchant::components;

/// The victim the oracle uses: a zombie (undead, so smite applies to it).
fn zombie() -> EntityQuery<'static> {
    EntityQuery { entity_type_name: Some("minecraft:zombie"), ..EntityQuery::default() }
}

/// The impaling targets the generator draws from (`IMPALE_TARGETS` in `test_combat_parity.py`).
const IMPALE_TARGETS: [&str; 10] = [
    "minecraft:zombie",
    "minecraft:drowned",
    "minecraft:squid",
    "minecraft:glow_squid",
    "minecraft:dolphin",
    "minecraft:guardian",
    "minecraft:elder_guardian",
    "minecraft:cow",
    "minecraft:cod",
    "minecraft:turtle",
];

fn f64_of(case: &Value, key: &str) -> Result<f64, String> {
    case.get(key).and_then(Value::as_f64).ok_or_else(|| format!("no number {key}"))
}

fn flag(case: &Value, key: &str) -> bool {
    case.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn source_for(case: &Value) -> Result<DamageSource<'static>, String> {
    let name = case.get("damage_type").and_then(Value::as_str).ok_or("no damage_type")?;
    let ty = damage::damage_type(name).ok_or_else(|| format!("damage type {name}"))?;
    Ok(DamageSource { ty, ..DamageSource::default() })
}

/// One component of an item's default components (`Items.SHIELD`, `Items.IRON_AXE`), as the item data carries them.
fn item_component(item: &str, key: &str) -> Result<Tag, String> {
    let record = mc_data::item::Item::from_name(item).ok_or_else(|| format!("item {item}"))?;
    let snbt = record.components_snbt().ok_or_else(|| format!("no components for {item}"))?;
    let tag = mc_nbt::snbt::parse(snbt).map_err(|error| format!("components of {item}: {error:?}"))?;
    tag.as_compound().and_then(|c| c.get(key)).cloned().ok_or_else(|| format!("{item} has no {key}"))
}

/// The worn armour of the case's `slots`, in vanilla's order (feet, legs, chest, head).
fn armor_components(case: &Value) -> Result<Vec<(EquipmentSlot, Option<mc_nbt::Compound>)>, String> {
    let slots = case.get("slots").and_then(Value::as_object);
    [EquipmentSlot::Feet, EquipmentSlot::Legs, EquipmentSlot::Chest, EquipmentSlot::Head]
        .into_iter()
        .map(|slot| {
            let name = match slot {
                EquipmentSlot::Feet => "feet",
                EquipmentSlot::Legs => "legs",
                EquipmentSlot::Chest => "chest",
                _ => "head",
            };
            let comp = slots.and_then(|s| s.get(name)).map(|enchants| components(Some(enchants)));
            Ok((slot, comp))
        })
        .collect()
}

/// `hurt` and `absorb`: the armor and magic steps, and for `absorb` the absorption hearts (`actuallyHurt`,
/// LivingEntity). `absorb` prints the damage dealt and the absorption left.
fn hurt_case(case: &Value) -> Result<String, String> {
    let source = source_for(case)?;
    let armor = armor_components(case)?;
    let pieces: Vec<ArmorPiece> = armor
        .iter()
        .map(|(slot, comp)| match comp {
            Some(c) => ArmorPiece {
                slot: *slot,
                components: Some(c),
                is_damageable: true,
                can_be_hurt: true,
                equippable_damage_on_hurt: true,
            },
            None => ArmorPiece::empty(*slot),
        })
        .collect();
    let resistance = case.get("resistance").and_then(Value::as_i64).map(|v| v as i32);
    let absorption = case.get("absorption").and_then(Value::as_f64).unwrap_or(0.0) as f32;
    let mut rng = NoRand;
    let mut input = HurtInput {
        damage: f64_of(case, "damage")? as f32,
        source,
        invulnerable: false,
        dead: false,
        fire_resistance: false,
        sleeping: false,
        damage_cooldown_time: 0,
        last_hurt: 0.0,
        armor: f64_of(case, "armor")? as f32,
        armor_toughness: f64_of(case, "armor_toughness")? as f32,
        absorption,
        resistance_amplifier: resistance,
        freeze_hurts_extra: false,
        helmet_present: armor.iter().any(|(s, c)| *s == EquipmentSlot::Head && c.is_some()),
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
        is_player: false,
        source_is_creative_player: false,
        enchantments: enchant::registry(),
        rand: &mut rng,
        armor_absorb_max: 20.0,
    };
    let out = damage::hurt(&mut input);
    if case.get("op").and_then(Value::as_str) == Some("absorb") {
        return Ok(format!("value dealt={:08x} left={:08x}", out.dealt.to_bits(), input.absorption.to_bits()));
    }
    Ok(format!("value {:08x}", out.dealt.to_bits()))
}

/// An attacker with the given attributes and movement flags; the fields the attack numbers do not read are zero.
struct Attacker {
    attack_damage: f64,
    attack_speed: f64,
    attack_knockback: f64,
    ticks: i32,
    sprint: bool,
    ground: bool,
    fall: f64,
    climb: bool,
    water: bool,
    blind: bool,
    passenger: bool,
    sweeping: f64,
    known: (f64, f64),
    movement_speed: f64,
}

impl Attacker {
    fn from_case(case: &Value) -> Result<Self, String> {
        Ok(Self {
            attack_damage: case.get("attack_damage").and_then(Value::as_f64).unwrap_or(1.0),
            attack_speed: case.get("attack_speed").and_then(Value::as_f64).unwrap_or(4.0),
            attack_knockback: case.get("attack_knockback").and_then(Value::as_f64).unwrap_or(0.0),
            ticks: case.get("ticks").and_then(Value::as_i64).unwrap_or(0) as i32,
            sprint: flag(case, "sprint"),
            ground: case.get("ground").and_then(Value::as_bool).unwrap_or(true),
            fall: case.get("fall").and_then(Value::as_f64).unwrap_or(0.0),
            climb: flag(case, "climb"),
            water: flag(case, "water"),
            blind: flag(case, "blind"),
            passenger: flag(case, "passenger"),
            sweeping: case.get("sweeping").and_then(Value::as_f64).unwrap_or(0.0),
            known: (
                case.get("known").and_then(|k| k.get(0)).and_then(Value::as_f64).unwrap_or(0.0),
                case.get("known").and_then(|k| k.get(1)).and_then(Value::as_f64).unwrap_or(0.0),
            ),
            movement_speed: case.get("movement_speed").and_then(Value::as_f64).unwrap_or(0.1),
        })
    }

    fn input(&self) -> AttackerInput {
        AttackerInput {
            attack_damage: self.attack_damage as f32,
            attack_speed: self.attack_speed,
            sweeping_damage_ratio: self.sweeping as f32,
            attack_knockback: self.attack_knockback as f32,
            attack_strength_ticks: self.ticks,
            sprinting: self.sprint,
            on_ground: self.ground,
            on_climbable: self.climb,
            in_water: self.water,
            blinded: self.blind,
            passenger: self.passenger,
            fall_distance: self.fall,
            fall_flying: false,
            auto_spin_attack: false,
            auto_spin_attack_dmg: 0.0,
            velocity: (0.0, 0.0, 0.0),
            yaw_deg: 0.0,
            // `Vec3.horizontalDistanceSqr` of the known movement (`x*x + z*z`).
            known_movement_sq: self.known.0 * self.known.0 + self.known.1 * self.known.1,
            movement_speed: self.movement_speed,
            active_item_slot: None,
            weapon_is_active: false,
        }
    }
}

fn strength_case(case: &Value) -> Result<String, String> {
    let a = Attacker::from_case(case)?;
    let speed = a.attack_speed;
    let delay = attack::attack_strength_delay(speed);
    let scale = attack::attack_strength_scale(a.ticks, speed);
    let factor = attack::base_damage_scale(attack::attack_strength_scale(a.ticks, speed));
    Ok(format!("value delay={:08x} scale={:08x} factor={:08x}", delay.to_bits(), scale.to_bits(), factor.to_bits()))
}

fn crit_case(case: &Value) -> Result<String, String> {
    let a = Attacker::from_case(case)?;
    Ok(format!("value {}", u8::from(attack::can_critical_attack(&a.input(), true))))
}

fn knockback_case(case: &Value) -> Result<String, String> {
    let a = Attacker::from_case(case)?;
    let weapon = components(case.get("weapon"));
    let source = source_for(case)?;
    let kb = attack::get_knockback(enchant::registry(), &a.input(), Some(&weapon), zombie(), source.query());
    Ok(format!("value {:08x}", kb.to_bits()))
}

fn attack_case(case: &Value) -> Result<String, String> {
    let a = Attacker::from_case(case)?;
    let weapon_comp = components(case.get("weapon"));
    let source = DamageSource { causing: None, ..source_for(&json!({"damage_type": "minecraft:player_attack"}))? };
    let weapon = WeaponInput {
        components: Some(&weapon_comp),
        weapon: None,
        item_name: Some("minecraft:diamond_sword"),
        item_id: mc_data::item::Item::from_name("minecraft:diamond_sword").map(|item| u32::from(item.0)),
        has_weapon_component: false,
    };
    let victim = VictimInput {
        query: zombie(),
        is_living: true,
        health: 20.0,
        velocity: (0.0, 0.0, 0.0),
        armor_value: 0.0,
        armor_toughness: 0.0,
        knockback_resistance: 0.0,
        absorption: 0.0,
        resistance_amplifier: None,
        dead: false,
        invulnerable: false,
        fire_resistance: false,
        sleeping: false,
        is_using_item: false,
        block_elapsed_ticks: 0,
        blocks_attacks: None,
        weapon_is_active: false,
        hurt_marked: false,
        position: (0.0, 0.0, 0.0),
        yaw_deg: 0.0,
        victim_attacker_dist_sq: f64::INFINITY,
    };
    let mut rng = NoRand;
    let r = attack::player_attack(&a.input(), &victim, &weapon, &source, enchant::registry(), &mut rng);
    Ok(format!(
        "value total={:08x} magic={:08x} scale={:08x} full={} crit={} kbattack={} kb={:08x} sweep={} sweep_dmg={:08x}",
        r.total_damage.to_bits(),
        r.magic_boost.to_bits(),
        r.attack_strength.to_bits(),
        u8::from(r.full_strength),
        u8::from(r.critical),
        u8::from(r.knockback_attack),
        r.knockback_amount.to_bits(),
        u8::from(r.sweep),
        r.sweep_damage.to_bits(),
    ))
}

/// `applyItemBlocking` for a shield (LivingEntity) with the shield's real `blocks_attacks` component:
/// the blocking angle, `resolveBlockedDamage` after the `bypassed_by` gate, the durability loss and, for an axe, the
/// disable ticks. The victim is at (0.5, 0.5) and the source at (`sx`, `sz`), as the oracle places them.
fn block_case(case: &Value) -> Result<String, String> {
    let shield = damage::parse_blocks_attacks(&item_component("minecraft:shield", "minecraft:blocks_attacks")?)
        .ok_or("shield blocks_attacks")?;
    let (sx, sz) = (f64_of(case, "sx")?, f64_of(case, "sz")?);
    let yaw = f64_of(case, "yaw")? as f32;
    let damage_dealt = f64_of(case, "damage")? as f32;
    let source = DamageSource { source_position: Some((sx, 64.0, sz)), ..source_for(case)? };
    let angle = damage::blocking_angle(0.5, 0.5, yaw, sx, sz);
    let gate = damage::is_blocking(true, i32::MAX, Some(&shield), &source);
    let blocked = if damage_dealt > 0.0 && gate {
        damage::resolve_blocked_damage(&shield, &source, damage_dealt, angle)
    } else {
        0.0
    };
    let durability = if damage_dealt > 0.0 && gate { shield.item_damage.apply(blocked) } else { 0 };
    let ticks = if flag(case, "axe") && blocked > 0.0 {
        let weapon = damage::parse_weapon(&item_component("minecraft:iron_axe", "minecraft:weapon")?)
            .ok_or("axe weapon component")?;
        let seconds = damage::seconds_to_disable_blocking(Some(weapon), true);
        if seconds > 0.0 { damage::disable_blocking_ticks(&shield, seconds) } else { 0 }
    } else {
        0
    };
    // The angle is compared as a float: Java's Math.acos (fdlibm) and libm differ in the last double bit, and the
    // reduction gate compares against a float limit, so the float carries the decision.
    let angle_text = if angle.is_nan() { "nan".to_string() } else { format!("{:08x}", (angle as f32).to_bits()) };
    Ok(format!("value blocked={:08x} angle={angle_text} dur={durability} ticks={ticks}", blocked.to_bits()))
}

/// `Player.hurtServer` difficulty scaling (Player) for a source that scales or not.
fn difficulty_case(case: &Value) -> Result<String, String> {
    let mut source = source_for(case)?;
    source.causing_is_living_non_player = case.get("causer").and_then(Value::as_str) == Some("zombie");
    let difficulty = match case.get("difficulty").and_then(Value::as_str).ok_or("no difficulty")? {
        "peaceful" => Difficulty::Peaceful,
        "easy" => Difficulty::Easy,
        "normal" => Difficulty::Normal,
        "hard" => Difficulty::Hard,
        other => return Err(format!("difficulty {other}")),
    };
    let scaled = damage::scale_player_damage(f64_of(case, "damage")? as f32, &source, difficulty);
    Ok(format!("value {:08x} scales={}", scaled.to_bits(), u8::from(source.scales_with_difficulty())))
}

/// `EnchantmentHelper.doPostAttackEffects` for a fire aspect sword on a direct hit (`post_attack`, `ignite`): the
/// victim's fire ticks are `Mth.floor(seconds * 20)` (`Entity.igniteForSeconds`, Entity).
fn fire_case(case: &Value) -> Result<String, String> {
    let weapon = components(case.get("weapon"));
    let source = DamageSource { is_direct: Some(true), ..source_for(&json!({"damage_type": "minecraft:player_attack"}))? };
    let outcomes =
        enchant::post_attack_effects(enchant::registry(), Some(&weapon), zombie(), source.query(), &mut NoRand);
    let mut ticks = 0;
    for outcome in outcomes {
        if let AppliedEffect::Ignite { duration_seconds } = outcome.effect {
            ticks = ticks.max((duration_seconds * 20.0).floor() as i32);
        }
    }
    Ok(format!("value ticks={ticks}"))
}

/// `EnchantmentHelper.modifyDamage` of a trident against a target type (the impaling `sensitive_to_impaling` gate).
fn impale_case(case: &Value) -> Result<String, String> {
    let wanted = case.get("target").and_then(Value::as_str).ok_or("no target")?;
    let name = IMPALE_TARGETS.iter().copied().find(|n| *n == wanted).ok_or_else(|| format!("target {wanted}"))?;
    let comps = components(case.get("weapon"));
    let source = source_for(&json!({"damage_type": "minecraft:trident"}))?;
    let victim = EntityQuery { entity_type_name: Some(name), ..EntityQuery::default() };
    let dmg = enchant::modify_damage(
        enchant::registry(),
        &comps,
        victim,
        source.query(),
        f64_of(case, "base")? as f32,
        &mut NoRand,
    );
    Ok(format!("value {:08x}", dmg.to_bits()))
}

/// `AbstractArrow.doKnockback` (AbstractArrow): the punch level of the bow through `modifyKnockback`,
/// then the horizontal push; `none` when vanilla pushes nothing.
fn punch_case(case: &Value) -> Result<String, String> {
    let bow = components(case.get("bow"));
    let source = source_for(&json!({"damage_type": "minecraft:arrow"}))?;
    let punch = enchant::modify_knockback(enchant::registry(), &bow, zombie(), source.query(), 0.0);
    let delta = Vec3::new(f64_of(case, "vx")?, f64_of(case, "vy")?, f64_of(case, "vz")?);
    match projectile::arrow_knockback(delta, punch, f64_of(case, "resistance")?) {
        Some(push) => Ok(format!("value {:016x} {:016x}", push.x.to_bits(), push.z.to_bits())),
        None => Ok("value none".to_string()),
    }
}

/// `AbstractArrow.onHitEntity` damage (AbstractArrow): the arrow's speed, and the base damage after the
/// firing bow's enchantments (`modifyDamage`).
fn arrow_case(case: &Value) -> Result<String, String> {
    let (vx, vy, vz) = (f64_of(case, "vx")?, f64_of(case, "vy")?, f64_of(case, "vz")?);
    // `Vec3.length()`: `Math.sqrt(x*x + y*y + z*z)`.
    let speed = (vx * vx + vy * vy + vz * vz).sqrt();
    let mut base = f64_of(case, "base")?;
    if let Some(bow) = case.get("bow") {
        let comps = components(Some(bow));
        let source = source_for(&json!({"damage_type": "minecraft:arrow"}))?;
        base = enchant::modify_damage(enchant::registry(), &comps, zombie(), source.query(), base as f32, &mut NoRand) as f64;
    }
    Ok(format!("value {}", projectile::arrow_damage(speed, base)))
}

pub(crate) fn run_case(case: &Value) -> Result<String, String> {
    match case.get("op").and_then(Value::as_str).ok_or("no op")? {
        "hurt" | "absorb" => hurt_case(case),
        "knockback" => knockback_case(case),
        "strength" => strength_case(case),
        "crit" => crit_case(case),
        "attack" => attack_case(case),
        "block" => block_case(case),
        "difficulty" => difficulty_case(case),
        "fire" => fire_case(case),
        "impale" => impale_case(case),
        "punch" => punch_case(case),
        "arrow" => arrow_case(case),
        other => Err(format!("op {other}")),
    }
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe combat <resources dir> <cases.jsonl> <out.txt>");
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
