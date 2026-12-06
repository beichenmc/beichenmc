//! `parity-probe splash <resources> <cases.jsonl> <out.txt>`: the Rust side of the splash and lingering potion
//! harness (`tools/parity/java/dev/beichen/parity/VanillaSplashOracle.java`, driver `tools/parity/test_splash_parity.py`).
//!
//! The server's glue for a thrown potion (`gameplay/entities.rs`: `splash_potion_hit`,
//! `potion_affect_entities_around`, `tick_area_effect_cloud`) runs on the live `Server`, which this binary cannot
//! build. The probe replays that glue line for line on the same rules functions the server calls
//! (`consumables::splash_effect`, `cloud_tick`, `cloud_radius_on_use`, `cloud_apply`, `projectile_margin`) and on the
//! effect state of `effect.rs`. Geometry follows the server's conventions: a store position is the physics centre
//! (`beichen-player` `store.rs`, `feet_to_center`), a thrown potion's `pos` is `feet_pos()`, and `spawn_*` stores the
//! position it is given as the centre.
//!
//! Input per case: `potion` (splash|lingering), `potion_name`, `effects`, `scale`, `age`, `impact` (the hit location,
//! which is the projectile's position at `onHit`), `hit` (entity index or -1), `entities` (`kind`, `feet`, `hp`,
//! `fire`), `ticks`. Output mirrors the oracle line for line.

use mc_data::entity::EntityType;
use mc_data::math::{Aabb, Vec3};
use mc_rules::consumables::{self, CloudTick, PotionAction, PotionContents, SplashAction};
use mc_rules::effects::{self, InstantOutcome, MobEffectInstance};
use serde_json::Value;

use crate::effect::{self, Ent};

/// One entity of the case: its effect and health state, its vanilla type and where it stands.
struct Target {
    kind: &'static str,
    type_name: &'static str,
    feet: Vec3,
    fire: i32,
    ent: Ent,
}

fn type_name(kind: &str) -> Result<&'static str, String> {
    Ok(match kind {
        "player" => "minecraft:player",
        "zombie" => "minecraft:zombie",
        "skeleton" => "minecraft:skeleton",
        "blaze" => "minecraft:blaze",
        "enderman" => "minecraft:enderman",
        "strider" => "minecraft:strider",
        "armor_stand" => "minecraft:armor_stand",
        other => return Err(format!("kind {other}")),
    })
}

impl Target {
    fn is_player(&self) -> bool {
        self.kind == "player"
    }

    /// `LivingEntity.isSensitiveToWater` overrides (Blaze, Strider, Enderman).
    fn sensitive(&self) -> bool {
        matches!(self.kind, "blaze" | "strider" | "enderman")
    }

    /// `isAffectedByPotions`: ArmorStand is false, the rest `!isDeadOrDying`.
    fn affected(&self) -> bool {
        self.kind != "armor_stand" && self.ent.health > 0.0
    }

    fn inverted(&self) -> bool {
        effects::is_inverted_heal_and_harm(EntityType::from_name(self.type_name).expect("entity type"))
    }

    /// The box the glue tests: `player_hitbox` (health.rs:77) for a player, the centre box of `potion_mob_targets` (mobs/mod.rs)
    /// for a store mob (`feet + h/2` is the stored centre; it is folded back here).
    fn bounds(&self) -> Aabb {
        let et = EntityType::from_name(self.type_name).expect("entity type");
        let (w, h) = (et.width() as f64, et.height() as f64);
        if self.is_player() {
            let f = self.feet;
            // Entity.makeBoundingBox with the dimensions' float width and height (player 0.6F x 1.8F, half 0.3F).
            let (half, height) = (et.width() as f64 / 2.0, et.height() as f64);
            return Aabb::new(f.x - half, f.y, f.z - half, f.x + half, f.y + height, f.z + half);
        }
        let centre = Vec3::new(self.feet.x, self.feet.y + h / 2.0, self.feet.z);
        let feet_y = centre.y - h / 2.0;
        Aabb::new(centre.x - w / 2.0, feet_y, centre.z - w / 2.0, centre.x + w / 2.0, feet_y + h, centre.z + w / 2.0)
    }

    fn entity_type(&self) -> EntityType {
        EntityType::from_name(self.type_name).expect("entity type")
    }
}

/// `AreaEffectCloud` state the server keeps in `EntData::AreaCloud` (store position = the centre).
struct Cloud {
    store: Vec3,
    radius: f32,
    duration: i32,
    wait_time: i32,
    radius_on_use: f32,
    radius_per_tick: f32,
    victims: Vec<(usize, i32)>,
    effects: Vec<MobEffectInstance>,
    waiting: bool,
    gone: bool,
}

fn hex64(d: f64) -> String {
    format!("{:016x}", d.to_bits())
}

fn hex32(f: f32) -> String {
    format!("{:08x}", f.to_bits())
}

fn box_text(b: &Aabb) -> String {
    format!(
        "{} {} {} {} {} {}",
        hex64(b.min_x),
        hex64(b.min_y),
        hex64(b.min_z),
        hex64(b.max_x),
        hex64(b.max_y),
        hex64(b.max_z)
    )
}

fn inflate(b: &Aabb, dx: f64, dy: f64, dz: f64) -> Aabb {
    Aabb::new(b.min_x - dx, b.min_y - dy, b.min_z - dz, b.max_x + dx, b.max_y + dy, b.max_z + dz)
}

fn vec3(v: &Value) -> Result<Vec3, String> {
    let a = v.as_array().ok_or("vec")?;
    let g = |i: usize| a.get(i).and_then(Value::as_f64).ok_or("vec value");
    Ok(Vec3::new(g(0)?, g(1)?, g(2)?))
}

/// `PotionContents.is(PotionTags.*)` for a water tag (mobs/mod.rs `potion_in_tag`).
fn potion_in_tag(contents: &PotionContents, tag: &str) -> bool {
    if !contents.custom_effects.is_empty() {
        return false;
    }
    match contents.potion.as_deref().and_then(|p| mc_data::registry::protocol_id("minecraft:potion", p)) {
        Some(id) => mc_data::tags::contains("minecraft:potion", tag, id.clamp(0, u16::MAX as i32) as u16),
        None => false,
    }
}

/// `st i h abs fire fx`, the state line the oracle prints after each step.
fn state_lines(lines: &mut Vec<String>, targets: &[Target]) {
    for (i, t) in targets.iter().enumerate() {
        let mut fx = String::new();
        for inst in t.ent.effects.values() {
            fx.push_str(&effect::effect_text(inst));
            fx.push(';');
        }
        lines.push(format!(
            "st {i} h={} abs={} fire={} fx=[{fx}]",
            hex32(t.ent.health),
            hex32(t.ent.absorption),
            t.fire
        ));
    }
}

/// The instant outcome of a splash or cloud on one target. A thrown potion's indirect damage reaches an Enderman only
/// when its contents hurt water-sensitive entities (Enderman, `hurtWithCleanWater`), because the direct
/// entity is the potion. A lingering cloud is the direct entity itself (AreaEffectCloud), not a thrown potion,
/// so its instant damage always lands. `from_thrown_potion` is `None` for a cloud.
fn apply_instant(t: &mut Target, out: InstantOutcome, from_thrown_potion: Option<bool>) {
    if t.kind == "enderman" && matches!(out, InstantOutcome::DamageIndirect(_)) && from_thrown_potion == Some(false) {
        return;
    }
    t.ent.instant(out);
}

fn tick_cloud(c: &mut Cloud, targets: &mut [Target], tick_count: i32) {
    // AreaEffectCloud.serverTick (AreaEffectCloud) through the server glue (tick_area_effect_cloud).
    if c.duration != -1 && tick_count - c.wait_time >= c.duration {
        c.gone = true;
        return;
    }
    c.waiting = tick_count < c.wait_time;
    let (kind, new_radius) = consumables::cloud_tick(tick_count, c.wait_time, c.duration, c.radius, c.radius_per_tick);
    if kind == CloudTick::Dead {
        c.gone = true;
        return;
    }
    let immune = |victims: &[(usize, i32)], i: usize| victims.iter().any(|(v, until)| *v == i && tick_count < *until);
    // getEntitiesOfClass(LivingEntity, cloud box) (AreaEffectCloud): the box is the cloud's scalable(radius*2, 0.5)
    // at its position, with the stored centre folded back to the feet (`pos.y ± 0.25`).
    let mut candidates: Vec<(usize, Option<bool>, f64, f64)> = Vec::new();
    if kind == CloudTick::Apply {
        let r = new_radius as f64;
        let s = c.store;
        let cloud_box = Aabb::new(s.x - r, s.y - 0.25, s.z - r, s.x + r, s.y + 0.25, s.z + r);
        for (i, t) in targets.iter().enumerate() {
            if !t.affected() || immune(&c.victims, i) {
                continue;
            }
            let affected_by_any = c.effects.iter().any(|inst| effects::can_be_affected(t.entity_type(), inst));
            if !affected_by_any || !cloud_box.intersects(&t.bounds()) {
                continue;
            }
            if t.is_player() {
                candidates.push((i, None, t.feet.x, t.feet.z));
            } else {
                let b = t.bounds();
                candidates.push((i, Some(t.inverted()), (b.min_x + b.max_x) / 2.0, (b.min_z + b.max_z) / 2.0));
            }
        }
    }
    // The sweep (AreaEffectCloud): each candidate inside the live radius, then radiusOnUse for that victim.
    let mut hits: Vec<(usize, Option<bool>)> = Vec::new();
    let mut radius_now = new_radius;
    let mut ended = false;
    for (id, inverted, x, z) in candidates {
        let (dx, dz) = (x - c.store.x, z - c.store.z);
        if dx * dx + dz * dz > (radius_now * radius_now) as f64 {
            continue;
        }
        hits.push((id, inverted));
        match consumables::cloud_radius_on_use(radius_now, c.radius_on_use) {
            Some(r) => radius_now = r,
            None => {
                ended = true;
                break;
            }
        }
    }
    c.radius = radius_now;
    c.victims.retain(|(_, until)| tick_count < *until);
    for (id, _) in &hits {
        c.victims.push((*id, tick_count + consumables::cloud::REAPPLICATION_DELAY));
    }
    if ended {
        c.gone = true;
    }
    let contents = PotionContents { potion: None, custom_color: None, custom_effects: c.effects.clone(), custom_name: None };
    for (id, inverted) in hits {
        let t = &mut targets[id];
        for action in consumables::cloud_apply(&contents, 1.0, inverted.unwrap_or(false), true) {
            match action {
                PotionAction::Apply(inst) => {
                    t.ent.add(inst);
                }
                PotionAction::Instant(out) => apply_instant(t, out, None),
            }
        }
    }
}

fn run_case(case: &Value) -> Result<Vec<String>, String> {
    let lingering = case.get("potion").and_then(Value::as_str) == Some("lingering");
    let potion = case.get("potion_name").and_then(Value::as_str).map(str::to_owned);
    let custom_effects = case
        .get("effects")
        .and_then(Value::as_array)
        .ok_or("no effects")?
        .iter()
        .map(effect::instance)
        .collect::<Result<Vec<_>, _>>()?;
    let contents = PotionContents { potion, custom_color: None, custom_effects, custom_name: None };
    let scale = case.get("scale").and_then(Value::as_f64).ok_or("no scale")? as f32;
    let age = case.get("age").and_then(Value::as_i64).ok_or("no age")? as i32;
    let impact = vec3(case.get("impact").ok_or("no impact")?)?;
    let hit = case.get("hit").and_then(Value::as_i64).ok_or("no hit")?;
    let mut targets = Vec::new();
    for e in case.get("entities").and_then(Value::as_array).ok_or("no entities")? {
        let kind = e.get("kind").and_then(Value::as_str).ok_or("no kind")?;
        let name = type_name(kind)?;
        let hp = e.get("hp").and_then(Value::as_f64).ok_or("no hp")? as f32;
        targets.push(Target {
            kind: match kind {
                "player" => "player",
                "zombie" => "zombie",
                "skeleton" => "skeleton",
                "blaze" => "blaze",
                "enderman" => "enderman",
                "strider" => "strider",
                _ => "armor_stand",
            },
            type_name: name,
            feet: vec3(e.get("feet").ok_or("no feet")?)?,
            fire: e.get("fire").and_then(Value::as_i64).ok_or("no fire")? as i32,
            ent: Ent::of_type(name, hp),
        });
    }

    // The thrown potion's `pos` is the server's feet_pos, taken as the impact (ThrowableProjectile.tick sets the
    // position to the hit location before onHit).
    let pos = impact;
    // The projectile's box at its position, moved onto the hit location (AbstractThrownPotion.onHitAsPotion): the
    // shared helper the server calls.
    let potion_box = consumables::splash_impact_box(pos);
    let effect_box = inflate(&potion_box, 4.0, 2.0, 4.0);
    let margin = consumables::projectile_margin(age) as f64;

    let mut lines = vec![format!("potion {}", box_text(&potion_box)), format!("effect {}", box_text(&effect_box))];
    for (i, t) in targets.iter().enumerate() {
        let in_box = effect_box.intersects(&t.bounds());
        let aff = t.affected();
        let dist = if in_box && aff {
            hex64(consumables::distance_to_sqr(&potion_box, &inflate(&t.bounds(), margin, margin, margin)))
        } else {
            "-".to_owned()
        };
        lines.push(format!(
            "ent {i} list={} aff={} inv={} sens={} dist={dist} bb={}",
            u8::from(in_box),
            u8::from(aff),
            u8::from(t.inverted()),
            u8::from(t.sensitive()),
            box_text(&t.bounds())
        ));
    }

    // AbstractThrownPotion.onHit (AbstractThrownPotion): the water tags first (affectEntitiesAround).
    let hurts = potion_in_tag(&contents, "hurts_water_sensitive_entities");
    let extinguishes = potion_in_tag(&contents, "extinguishes_entities");
    if hurts || extinguishes {
        let aabb = inflate(&potion_box, 4.0, 2.0, 4.0);
        for i in 0..targets.len() {
            let bb = targets[i].bounds();
            if !aabb.intersects(&bb) {
                continue;
            }
            let (dx, dy, dz) = (targets[i].feet.x - pos.x, targets[i].feet.y - pos.y, targets[i].feet.z - pos.z);
            let dist_sq = dx * dx + dy * dy + dz * dz;
            let sensitive = targets[i].sensitive();
            let on_fire = targets[i].on_fire();
            let alive = targets[i].ent.health > 0.0;
            if (hurts || extinguishes) && (sensitive || on_fire) && dist_sq < 16.0 {
                if hurts && sensitive {
                    targets[i].ent.hurt("minecraft:indirect_magic", 1.0);
                }
                if extinguishes && on_fire && alive {
                    targets[i].fire = 0;
                }
            }
        }
    }

    let mut cloud = None;
    if !consumables::potion_contents_effects(&contents).is_empty() {
        if lingering {
            // ThrownLingeringPotion.onHitAsPotion (ThrownLingeringPotion): the cloud is at the entity's feet
            // for a direct hit (`entity.getX/Y/Z`) and at the projectile's position otherwise. The store keeps the centre.
            let cloud_feet = match usize::try_from(hit).ok().and_then(|i| targets.get(i)) {
                Some(t) => t.feet,
                None => pos,
            };
            let cloud_pos = consumables::cloud_spawn_centre(cloud_feet);
            let params = consumables::lingering_cloud_params();
            let effects_scaled: Vec<MobEffectInstance> = consumables::potion_contents_effects(&contents)
                .iter()
                .map(|i| i.with_scaled_duration(scale))
                .collect();
            cloud = Some(Cloud {
                store: cloud_pos,
                radius: params.radius,
                duration: params.duration,
                wait_time: params.wait_time,
                radius_on_use: params.radius_on_use,
                radius_per_tick: params.radius_per_tick,
                victims: Vec::new(),
                effects: effects_scaled,
                waiting: false,
                gone: false,
            });
        } else {
            // ThrownSplashPotion.onHitAsPotion (ThrownSplashPotion) through the server's victim lists.
            let effect_box_now = effect_box.clone();
            let candidates: Vec<usize> = (0..targets.len())
                .filter(|&i| targets[i].affected() && effect_box_now.intersects(&targets[i].bounds()))
                .collect();
            for i in candidates {
                let vbox = targets[i].bounds();
                let inverted = targets[i].inverted();
                let Some((_scale, application)) =
                    consumables::splash_effect(&potion_box, &vbox, margin, &contents, scale, inverted)
                else {
                    continue;
                };
                for action in application.actions {
                    match action {
                        SplashAction::Apply(inst) => {
                            targets[i].ent.add(inst);
                        }
                        SplashAction::Instant(out) => apply_instant(&mut targets[i], out, Some(hurts)),
                    }
                }
            }
        }
    }
    state_lines(&mut lines, &targets);

    if let Some(mut c) = cloud {
        // The cloud as spawned: its feet are the stored centre less half its 0.5 height.
        lines.push(format!(
            "cloud pos={} {} {} r={} dur={} wait={} rpt={} ruse={}",
            hex64(c.store.x),
            hex64(c.store.y - 0.25),
            hex64(c.store.z),
            hex32(c.radius),
            c.duration,
            c.wait_time,
            hex32(c.radius_per_tick),
            hex32(c.radius_on_use)
        ));
        let ticks = case.get("ticks").and_then(Value::as_i64).ok_or("no ticks")?;
        for t in 1..=ticks as i32 {
            if !c.gone {
                tick_cloud(&mut c, &mut targets, t);
            }
            let mut victims: Vec<String> = c
                .victims
                .iter()
                .filter(|(_, until)| *until > t)
                .map(|(i, until)| format!("{i}:{until}"))
                .collect();
            victims.sort();
            lines.push(format!(
                "tick {t} gone={} r={} dur={} waiting={} victims=[{}]",
                u8::from(c.gone),
                hex32(c.radius),
                c.duration,
                u8::from(c.waiting),
                victims.join(",")
            ));
            state_lines(&mut lines, &targets);
            if c.gone {
                break;
            }
        }
    } else if lingering {
        // `ThrownLingeringPotion.onHitAsPotion` never runs without effects (`AbstractThrownPotion`), so the
        // oracle prints `cloud none` and stops the case (`VanillaSplashOracle`).
        lines.push("cloud none".to_string());
    }
    Ok(lines)
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe splash <resources dir> <cases.jsonl> <out.txt>");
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

impl Target {
    /// `Entity.isOnFire()` (Entity): a fire-immune type is never on fire, whatever its fire ticks.
    fn on_fire(&self) -> bool {
        let fire_immune = matches!(self.kind, "blaze" | "strider");
        !fire_immune && self.fire > 0
    }
}
