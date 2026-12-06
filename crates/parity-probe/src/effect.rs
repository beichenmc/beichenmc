//! `parity-probe effect <resources> <cases.jsonl> <out.txt>`: the Rust side of the effect differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaEffectOracle.java`, driver `tools/parity/test_effect_parity.py`).
//!
//! Each case builds a zombie (undead) or a survival player and runs the same ops as the oracle, printing the same
//! state after each one. The effect rules run through the caller loops the server uses: `tick_effects` (the
//! driver of `gameplay/health.rs` for players and `gameplay/mobs/mod.rs` for mobs, replicated here on the rules
//! types), `add_effect` with the absorption `onEffectStarted`, `damage::hurt` for effect damage, the consume
//! effects through `ConsumeTarget`, `drink_actions` and `splash_effect`. Health and absorption are clamped to the
//! attribute maxima the effects give, as `onAttributeUpdated` does.

use std::collections::BTreeMap;

use mc_data::entity::EntityType;
use mc_data::item::Item;
use mc_data::math::Aabb;
use mc_rules::attributes;
use mc_rules::consumables::{self, ConsumeTarget, PotionAction, PotionContents, SplashAction};
use mc_rules::damage::{self, DamageSource, Difficulty, HurtInput};
use mc_rules::effects::{
    self, AttributeOp, DamageType, EffectTickCtx, InstantOutcome, MobEffect, MobEffectInstance, TickAction,
    TickOutcome,
};
use mc_rules::enchant::{self as rules_enchant, NoRand};
use mc_rules::food::FoodData;
use serde_json::Value;

/// The entity the oracle builds: a zombie or a player, with the effect state the server keeps per entity.
pub(crate) struct Ent {
    pub(crate) player: bool,
    pub(crate) undead: bool,
    pub(crate) type_name: &'static str,
    pub(crate) health: f32,
    pub(crate) absorption: f32,
    pub(crate) food: FoodData,
    pub(crate) effects: BTreeMap<u16, MobEffectInstance>,
    pub(crate) tick_count: i32,
    pub(crate) damage_cooldown_time: i32,
    pub(crate) last_hurt: f32,
}

fn effect_id(name: &str) -> u16 {
    MobEffect::from_name(name).expect("effect name").id
}

fn base_attribute(name: &str) -> f64 {
    attributes::by_name(name).map_or(0.0, |def| def.default)
}

fn damage_name(source: DamageType) -> &'static str {
    match source {
        DamageType::Wither => "minecraft:wither",
        DamageType::IndirectMagic => "minecraft:indirect_magic",
        _ => "minecraft:magic",
    }
}

impl Ent {
    /// A fresh entity of `type_name` at `health`, clamped to its maximum (the splash harness builds its targets with this).
    pub(crate) fn of_type(type_name: &'static str, health: f32) -> Ent {
        let mut ent = Ent {
            player: type_name == "minecraft:player",
            undead: effects::is_inverted_heal_and_harm(EntityType::from_name(type_name).expect("entity type")),
            type_name,
            health: 0.0,
            absorption: 0.0,
            food: FoodData::default(),
            effects: BTreeMap::new(),
            tick_count: 0,
            damage_cooldown_time: 0,
            last_hurt: 0.0,
        };
        ent.health = health.clamp(0.0, ent.max_health());
        ent
    }
    fn new(case: &Value) -> Ent {
        let player = case.get("kind").and_then(Value::as_str) == Some("player");
        let mut ent = Ent {
            player,
            undead: !player,
            type_name: if player { "minecraft:player" } else { "minecraft:zombie" },
            health: 0.0,
            absorption: 0.0,
            food: FoodData::default(),
            effects: BTreeMap::new(),
            tick_count: 0,
            damage_cooldown_time: 0,
            last_hurt: 0.0,
        };
        ent.health = ent.max_health();
        if let Some(h) = case.get("health").and_then(Value::as_f64) {
            ent.health = (h as f32).clamp(0.0, ent.max_health());
        }
        if player {
            ent.food.food_level = case.get("food").and_then(Value::as_i64).unwrap_or(20) as i32;
            ent.food.saturation_level = case.get("saturation").and_then(Value::as_f64).unwrap_or(5.0) as f32;
            if let Some(x) = case.get("exhaustion").and_then(Value::as_f64) {
                ent.food.add_exhaustion(x as f32);
            }
        }
        ent
    }

    /// The sum of the `ADD_VALUE` modifiers the active effects give `attribute` (`MobEffect`).
    fn modifier_sum(&self, attribute: &str) -> f64 {
        self.effects
            .values()
            .flat_map(|inst| inst.effect_data().modifiers_for(inst.amplifier))
            .filter(|(name, _, _, op)| *name == attribute && *op == AttributeOp::AddValue)
            .map(|(_, _, amount, _)| amount)
            .sum()
    }

    fn max_health(&self) -> f32 {
        // EnderMan.createAttributes raises the base maximum to 40 (Enderman); every other type here keeps 20.
        let base = if self.type_name == "minecraft:enderman" { 40.0 } else { base_attribute("minecraft:max_health") };
        (base + self.modifier_sum("minecraft:max_health")) as f32
    }

    fn max_absorption(&self) -> f32 {
        (base_attribute("minecraft:max_absorption") + self.modifier_sum("minecraft:max_absorption")) as f32
    }

    /// `onAttributeUpdated` (LivingEntity): health and absorption never exceed their maxima.
    fn clamp(&mut self) {
        let max = self.max_health();
        if self.health > max {
            self.health = max;
        }
        let max_absorption = self.max_absorption();
        if self.absorption > max_absorption {
            self.absorption = max_absorption;
        }
    }

    /// `LivingEntity.heal` (LivingEntity): `setHealth(health + heal)`, clamped to `[0, max]`.
    fn heal(&mut self, amount: f32) {
        if self.health > 0.0 {
            self.health = (self.health + amount).clamp(0.0, self.max_health());
        }
    }

    /// `LivingEntity.addEffect` (LivingEntity): `canBeAffected`, the merge, then `onEffectStarted`.
    pub(crate) fn add(&mut self, inst: MobEffectInstance) -> bool {
        let entity_type = self.type_name;
        let can = effects::can_be_affected(EntityType::from_name(entity_type).expect("entity type"), &inst);
        let started = inst.clone();
        let changed = effects::add_effect(&mut self.effects, inst, can);
        if can && started.effect_data().name == "minecraft:absorption" {
            self.absorption = effects::absorption_on_effect_started(self.absorption, started.amplifier);
        }
        self.clamp();
        changed
    }

    fn remove(&mut self, id: u16) -> bool {
        let had = self.effects.remove(&id).is_some();
        self.clamp();
        had
    }

    /// `LivingEntity.hurtServer` for the effect damage sources: the player's difficulty scaling and zero check
    /// (Player), then the invulnerability window and `actuallyHurt` through `damage::hurt`.
    pub(crate) fn hurt(&mut self, ty: &'static str, amount: f32) {
        if self.health <= 0.0 {
            return;
        }
        let source = DamageSource { ty: damage::damage_type(ty).expect("damage type"), ..DamageSource::default() };
        let mut amount = amount;
        if self.player {
            amount = damage::scale_player_damage(amount, &source, Difficulty::Normal);
            if amount == 0.0 {
                return;
            }
        }
        let fire_resistance = self.effects.contains_key(&effect_id("minecraft:fire_resistance"));
        let resistance_amplifier = self.effects.get(&effect_id("minecraft:resistance")).map(|i| i.amplifier);
        let mut rng = NoRand;
        let mut input = HurtInput {
            damage: amount,
            source,
            invulnerable: false,
            dead: false,
            fire_resistance,
            sleeping: false,
            damage_cooldown_time: self.damage_cooldown_time,
            last_hurt: self.last_hurt,
            armor: 0.0,
            armor_toughness: 0.0,
            absorption: self.absorption,
            resistance_amplifier,
            freeze_hurts_extra: false,
            helmet_present: false,
            is_using_item: false,
            block_elapsed_ticks: 0,
            blocks_attacks: None,
            armor_pieces: &[],
            self_inflicted: false,
            witch_resistant: false,
            attacker_weapon_components: None,
            victim_pos: (0.5, 64.0, 0.5),
            victim_attacker_dist_sq: f64::INFINITY,
            victim_yaw_deg: 0.0,
            difficulty: Difficulty::Normal,
            is_player: self.player,
            source_is_creative_player: false,
            enchantments: rules_enchant::registry(),
            rand: &mut rng,
            armor_absorb_max: 20.0,
        };
        let out = damage::hurt(&mut input);
        self.absorption = input.absorption;
        self.damage_cooldown_time = out.damage_cooldown_time_written;
        self.last_hurt = out.last_hurt_written;
        self.health = (self.health - out.dealt).clamp(0.0, self.max_health());
        self.clamp();
    }

    /// `LivingEntity.baseTick`'s invulnerability countdown, then `tickEffects` (LivingEntity): every
    /// instance in registry-id order, its action, then its removal when it ends.
    fn tick(&mut self) {
        if self.damage_cooldown_time > 0 {
            self.damage_cooldown_time -= 1;
        }
        let ids: Vec<u16> = self.effects.keys().copied().collect();
        for id in ids {
            let Some(mut inst) = self.effects.get(&id).cloned() else { continue };
            let ctx = EffectTickCtx {
                entity_tick_count: self.tick_count,
                health: self.health,
                max_health: self.max_health(),
                absorption: self.absorption,
                inverted_heal_and_harm: self.undead,
                is_player: self.player,
                has_raid_omen_position: false,
                is_spectator: false,
            };
            let (outcome, _) = inst.tick_server(&ctx);
            match outcome {
                TickOutcome::Alive => self.store(id, inst),
                TickOutcome::Downgraded(action) => {
                    self.store(id, inst);
                    if let Some(a) = action {
                        self.act(a);
                    }
                }
                TickOutcome::Applied(action) => {
                    self.store(id, inst);
                    self.act(action);
                }
                TickOutcome::AppliedAndExpire(action) => {
                    self.effects.remove(&id);
                    self.act(action);
                }
                TickOutcome::Expire => {
                    self.effects.remove(&id);
                }
            }
            self.clamp();
        }
    }

    fn store(&mut self, id: u16, inst: MobEffectInstance) {
        if let Some(current) = self.effects.get_mut(&id) {
            *current = inst;
        }
    }

    fn act(&mut self, action: TickAction) {
        match action {
            TickAction::Heal(n) => self.heal(n),
            TickAction::Damage { source, amount } => self.hurt(damage_name(source), amount),
            TickAction::Exhaust(n) => {
                if self.player {
                    self.food.add_exhaustion(n);
                }
            }
            TickAction::Eat { nutrition } => {
                if self.player {
                    self.food.eat_modifier(nutrition, 1.0);
                }
            }
        }
    }

    /// `HealOrHarmMobEffect.applyInstantaneousEffect` outcomes and `SaturationMobEffect`'s base path.
    pub(crate) fn instant(&mut self, outcome: InstantOutcome) {
        match outcome {
            InstantOutcome::Heal(n) => self.heal(n as f32),
            InstantOutcome::Damage(n) => self.hurt("minecraft:magic", n as f32),
            InstantOutcome::DamageIndirect(n) => self.hurt("minecraft:indirect_magic", n as f32),
            InstantOutcome::Eat(n) => {
                if self.player {
                    self.food.eat_modifier(n, 1.0);
                }
            }
            _ => {}
        }
    }

    fn drink(&mut self, contents: &PotionContents, scale: f32) {
        for action in consumables::drink_actions(contents, scale, self.undead) {
            match action {
                PotionAction::Apply(inst) => {
                    self.add(inst);
                }
                PotionAction::Instant(outcome) => self.instant(outcome),
            }
        }
    }

    fn splash(&mut self, potion: &Aabb, target: &Aabb, margin: f64, contents: &PotionContents, scale: f32) {
        let Some((_, application)) =
            consumables::splash_effect(potion, target, margin, contents, scale, self.undead)
        else {
            return;
        };
        for action in application.actions {
            match action {
                SplashAction::Apply(inst) => {
                    self.add(inst);
                }
                SplashAction::Instant(outcome) => self.instant(outcome),
            }
        }
    }

    /// `Consumable.onConsume` for a real item: the food listener (`FoodProperties.onConsume`), then the consume
    /// effects in order.
    fn consume(&mut self, item: &str) -> Result<(), String> {
        let parsed = consumables::parse_item_components(
            Item::from_name(item).ok_or_else(|| format!("item {item}"))?,
        );
        if let Some(food) = parsed.food {
            self.food.eat(food.nutrition, food.saturation);
        }
        if let Some(consumable) = parsed.consumable {
            consumables::apply_consume_effects(&consumable.on_consume_effects, self);
        }
        Ok(())
    }

    /// `checkTotemDeathProtection`: `setHealth(1)`, then the totem's `DeathProtection.applyEffects`.
    fn totem(&mut self) -> Result<(), String> {
        self.health = 1.0;
        let item = Item::from_name("minecraft:totem_of_undying").ok_or("totem item")?;
        let snbt = item.components_snbt().ok_or("totem components")?;
        let Ok(mc_nbt::Tag::Compound(patch)) = mc_nbt::snbt::parse(snbt) else {
            return Err("totem components parse".into());
        };
        let protection = patch.get_compound("minecraft:death_protection").ok_or("totem death_protection")?;
        let effects = consumables::parse_death_protection(protection);
        consumables::apply_consume_effects(&effects, self);
        Ok(())
    }
}

impl ConsumeTarget for Ent {
    /// The oracle's random stream is not compared: every consume effect the harness uses has probability 1.
    fn next_float(&mut self) -> f32 {
        0.0
    }

    fn add_effect(&mut self, effect: MobEffectInstance) -> bool {
        self.add(effect)
    }

    fn remove_effect(&mut self, effect_id: u16) -> bool {
        self.remove(effect_id)
    }

    fn remove_all_effects(&mut self) -> bool {
        let had = !self.effects.is_empty();
        self.effects.clear();
        self.clamp();
        had
    }

    fn teleport_randomly(&mut self, _diameter: f32, _directional_particles: bool) -> bool {
        false
    }

    fn play_sound(&mut self, _sound: &str) -> bool {
        false
    }
}

pub(crate) fn detail(inst: &MobEffectInstance) -> String {
    format!(
        "{}:{}:{}:{}:{}",
        inst.amplifier,
        inst.duration,
        u8::from(inst.ambient),
        u8::from(inst.visible),
        u8::from(inst.show_icon)
    )
}

pub(crate) fn effect_text(inst: &MobEffectInstance) -> String {
    let name = inst.effect_data().name.strip_prefix("minecraft:").unwrap_or(inst.effect_data().name);
    let mut text = format!("{name}:{}", detail(inst));
    let mut current = inst;
    while let Some(hidden) = current.hidden.first() {
        text.push('^');
        text.push_str(&detail(hidden));
        current = hidden;
    }
    text
}

fn state(ent: &Ent) -> String {
    let mut line = format!(
        "state h={:08x} abs={:08x} maxhp={:08x} maxabs={:08x}",
        ent.health.to_bits(),
        ent.absorption.to_bits(),
        ent.max_health().to_bits(),
        ent.max_absorption().to_bits()
    );
    if ent.player {
        line.push_str(&format!(
            " food={} sat={:08x} exh={:08x}",
            ent.food.food_level,
            ent.food.saturation_level.to_bits(),
            ent.food.exhaustion_level.to_bits()
        ));
    }
    line.push_str(" fx=[");
    for inst in ent.effects.values() {
        line.push_str(&effect_text(inst));
        line.push(';');
    }
    line.push(']');
    line
}

pub(crate) fn instance(op: &Value) -> Result<MobEffectInstance, String> {
    let name = op.get("effect").and_then(Value::as_str).ok_or("no effect")?;
    let effect = MobEffect::from_name(name).ok_or_else(|| format!("effect {name}"))?;
    let int = |key: &str| op.get(key).and_then(Value::as_i64).ok_or_else(|| format!("no {key}"));
    let flag = |key: &str| op.get(key).and_then(Value::as_bool).ok_or_else(|| format!("no {key}"));
    Ok(MobEffectInstance::with_details(
        effect,
        int("duration")? as i32,
        int("amp")? as i32,
        flag("ambient")?,
        flag("visible")?,
        flag("icon")?,
    ))
}

fn aabb(values: &Value) -> Result<Aabb, String> {
    let v: Vec<f64> = values
        .as_array()
        .ok_or("box")?
        .iter()
        .map(|x| x.as_f64().ok_or("box value"))
        .collect::<Result<_, _>>()?;
    Ok(Aabb::new(v[0], v[1], v[2], v[3], v[4], v[5]))
}

fn run_case(case: &Value) -> Result<Vec<String>, String> {
    let mut ent = Ent::new(case);
    let mut lines = Vec::new();
    let mut tick_index = 0;
    let ops = case.get("ops").and_then(Value::as_array).ok_or("no ops")?;
    for (index, op) in ops.iter().enumerate() {
        let name = op.get("op").and_then(Value::as_str).ok_or("no op name")?;
        lines.push(format!("op {index} {name}"));
        match name {
            "add" => {
                ent.add(instance(op)?);
                lines.push(state(&ent));
            }
            "tick" => {
                let n = op.get("n").and_then(Value::as_i64).ok_or("no n")?;
                for _ in 0..n {
                    ent.tick_count = tick_index;
                    tick_index += 1;
                    ent.tick();
                    lines.push(state(&ent));
                }
            }
            "consume" => {
                ent.consume(op.get("item").and_then(Value::as_str).ok_or("no item")?)?;
                lines.push(state(&ent));
            }
            "totem" => {
                ent.totem()?;
                lines.push(state(&ent));
            }
            "drink" => {
                let scale = op.get("scale").and_then(Value::as_f64).ok_or("no scale")? as f32;
                let custom_effects = op
                    .get("effects")
                    .and_then(Value::as_array)
                    .ok_or("no effects")?
                    .iter()
                    .map(instance)
                    .collect::<Result<Vec<_>, _>>()?;
                let contents = PotionContents { custom_effects, ..PotionContents::default() };
                ent.drink(&contents, scale);
                lines.push(state(&ent));
            }
            "splash" => {
                let margin = op.get("margin").and_then(Value::as_f64).ok_or("no margin")?;
                let scale = op.get("duration_scale").and_then(Value::as_f64).ok_or("no duration_scale")? as f32;
                let custom_effects = op
                    .get("effects")
                    .and_then(Value::as_array)
                    .ok_or("no effects")?
                    .iter()
                    .map(instance)
                    .collect::<Result<Vec<_>, _>>()?;
                let contents = PotionContents { custom_effects, ..PotionContents::default() };
                let potion = aabb(op.get("box").ok_or("no box")?)?;
                let target = aabb(op.get("entity").ok_or("no entity")?)?;
                ent.splash(&potion, &target, margin, &contents, scale);
                lines.push(state(&ent));
            }
            other => return Err(format!("op {other}")),
        }
    }
    Ok(lines)
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe effect <resources dir> <cases.jsonl> <out.txt>");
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
                Ok(lines) => {
                    out.push_str(&lines.join("\n"));
                    out.push('\n');
                }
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
