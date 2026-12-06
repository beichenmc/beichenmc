//! `parity-probe explosion <resources> <cases.jsonl> <out.txt>` — the Rust side of the explosion differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaExplosionOracle.java`, driver `tools/parity/test_explosion_parity.py`).
//!
//! `blocks` cases run `ServerExplosion.calculateExplodedPositions` through `mc_rules::explosion` over the case's block
//! columns (a `ProbeLevel` with the same cells as the oracle's headless World) and print the blown positions in the
//! order vanilla's `HashSet` yields them, then the level random after the ray pass.
//!
//! `entities` cases run the entity side of `ServerExplosion.hurtEntities` for each entity the case places: the
//! exposure against the blocks (`getSeenPercent`), the damage (`getEntityDamageAmount`), the knockback vector and
//! whether an item or an experience orb is destroyed by the hit. The entity boxes and eye heights are the release's
//! `EntityType` dimensions, so a mismatch there is a probe table error and shows in the same diff.
//! `blast` cases drive the real server's explosion pipeline and compare its mutations and surviving entities.
//!
//! Floats are printed as IEEE bits, so the two outputs diff byte for byte.
use beichen_world::access::LevelAccess;
use beichen_server::entity::store::EntData;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use std::fmt::Write as _;

use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_physics::clip::{FluidMode, ShapeMode};
use mc_rules::explosion::{self, BlockHook, BlockInteraction, ExplosionDamageCalculator, BREEZE_WIND_CHARGE_CALCULATOR, DEFAULT_DAMAGE_CALCULATOR, WIND_CHARGE_CALCULATOR};
use serde_json::Value;

use crate::{build_level, Facts, ProbeLevel};

/// `Blocks.WATER.getExplosionResistance()` (`WaterFluid`), the anchor's water stand-in.
const WATER_RESISTANCE: f32 = 100.0;

/// `(width, height, eyeHeight)` of the entity kinds the generator places, from the release's entity table
/// (`EntityType.sized(...)` and `.eyeHeight(...)`; a zombie's eye is `1.74`, not `0.85 * height`).
fn dims(kind: &str) -> Result<(f32, f32, f32), String> {
    let name = match kind {
        "zombie" => "minecraft:zombie",
        "item" => "minecraft:item",
        "orb" => "minecraft:experience_orb",
        "tnt" => "minecraft:tnt",
        other => return Err(format!("entity {other}")),
    };
    let ty = mc_data::entity::EntityType::from_name(name).ok_or_else(|| format!("entity table {name}"))?;
    Ok((ty.width(), ty.height(), ty.record().eye_height))
}

/// `BlockGetter` over the probe's offline world for the exposure clip (no moving pistons in these cases).
struct WorldGetter<'a>(&'a beichen_world::World);

impl mc_physics::BlockGetter for WorldGetter<'_> {
    fn block_state(&self, pos: BlockPos) -> BlockState {
        self.0.block_state(pos)
    }

    fn moving_piston_shapes(&self, _pos: BlockPos) -> Option<Vec<Aabb>> {
        None
    }
}

fn vec_of(v: &Value) -> Vec3 {
    Vec3::new(
        v[0].as_f64().unwrap_or(0.0),
        v[1].as_f64().unwrap_or(0.0),
        v[2].as_f64().unwrap_or(0.0),
    )
}

/// The calculator the case names, as the oracle builds it (`VanillaExplosionOracle.calculator`).
fn calculator(name: &str, anchor: BlockPos, water: bool) -> Result<ExplosionDamageCalculator, String> {
    Ok(match name {
        "default" => DEFAULT_DAMAGE_CALCULATOR,
        "wind" => WIND_CHARGE_CALCULATOR,
        "breeze" => BREEZE_WIND_CHARGE_CALCULATOR,
        "portal" => ExplosionDamageCalculator { block_hook: BlockHook::UsedPortalTnt, ..DEFAULT_DAMAGE_CALCULATOR },
        "anchor" => ExplosionDamageCalculator {
            position_resistance: water.then_some((anchor, WATER_RESISTANCE)),
            ..DEFAULT_DAMAGE_CALCULATOR
        },
        "minecart" => ExplosionDamageCalculator { block_hook: BlockHook::PrimedMinecartTnt, ..DEFAULT_DAMAGE_CALCULATOR },
        "wither" => ExplosionDamageCalculator { block_hook: BlockHook::DangerousWitherSkull, ..DEFAULT_DAMAGE_CALCULATOR },
        other => return Err(format!("calculator {other}")),
    })
}

/// The explosion header of a case: centre, radius, calculator.
fn explosion_of(case: &Value) -> Result<(Vec3, f32, ExplosionDamageCalculator), String> {
    let x = &case["explosion"];
    let center = vec_of(&x["center"]);
    let radius = x["radius"].as_f64().ok_or("no radius")? as f32;
    let anchor = {
        let a = vec_of(&x["anchor"]);
        BlockPos::new(a.x.floor() as i32, a.y.floor() as i32, a.z.floor() as i32)
    };
    let calc = calculator(x["calc"].as_str().unwrap_or(""), anchor, x["water"].as_bool().unwrap_or(false))?;
    Ok((center, radius, calc))
}

fn run_blocks(level: &mut ProbeLevel, case: &Value, out: &mut String) -> Result<(), String> {
    let (center, radius, calc) = explosion_of(case)?;
    let (min_y, max_y) = (level.min_y(), level.max_y());
    let world = &level.world;
    let rng = &mut level.ticks.random;
    let blocks = explosion::calculate_exploded_positions(
        center,
        radius,
        &calc,
        |p| world.block_state(p),
        |p| if world.block_state(p).physics().has_fluid { WATER_RESISTANCE } else { 0.0 },
        |p| p.y >= min_y && p.y < max_y,
        |_| true,
        rng,
    );
    let _ = write!(out, "blocks {}", blocks.len());
    for p in &blocks {
        let _ = write!(out, " {},{},{}", p.x, p.y, p.z);
    }
    out.push('\n');
    let _ = writeln!(out, "rng {}", level.ticks.random.next_long());
    Ok(())
}

fn run_entities(level: &ProbeLevel, case: &Value, out: &mut String) -> Result<(), String> {
    let (center, radius, calc) = explosion_of(case)?;
    let getter = WorldGetter(&level.world);
    for (index, e) in case["explosion"]["entities"].as_array().into_iter().flatten().enumerate() {
        let kind = e["kind"].as_str().unwrap_or("");
        // `ExperienceOrb` constructor: a box inside a block moves to the nearest free centre (`ExperienceOrb`).
        // `unstuckIfPossible` (`ExperienceOrb`) works on the box centre (feet + half the height) and writes the
        // free centre back as feet, so the server's `unstuck_orb_center` (centre in, centre out) runs between the two.
        let at = if kind == "orb" {
            let feet = vec_of(&e["pos"]);
            let centre = Vec3::new(feet.x, feet.y + 0.25, feet.z);
            let free = beichen_server::gameplay::entities::unstuck_orb_center(&level.world, centre);
            if free == centre { feet } else { Vec3::new(free.x, free.y - 0.25, free.z) }
        } else {
            vec_of(&e["pos"])
        };
        let (width, height, eye_height) = dims(kind)?;
        let half = width / 2.0;
        let bb = Aabb {
            min_x: at.x - half as f64,
            min_y: at.y,
            min_z: at.z - half as f64,
            max_x: at.x + half as f64,
            max_y: at.y + height as f64,
            max_z: at.z + half as f64,
        };
        let eye = Vec3::new(at.x, at.y + eye_height as f64, at.z);
        let (dx, dy, dz) = (at.x - center.x, at.y - center.y, at.z - center.z);
        let distance = (dx * dx + dy * dy + dz * dz).sqrt();
        let mut clip = |from: Vec3, to: Vec3| {
            mc_physics::clip::clip_blocks(from, to, &getter, ShapeMode::Collider, FluidMode::None).is_none()
        };
        let seen = explosion::get_seen_percent(center, &bb, &mut clip);
        let is_tnt = kind == "tnt";
        let is_living = kind == "zombie";
        let kb_resistance = if is_living { e["kb_resistance"].as_f64().unwrap_or(0.0) } else { 0.0 };
        let hit = explosion::hurt_entity(
            center,
            radius,
            &calc,
            distance,
            at,
            eye,
            is_tnt,
            false,
            is_living,
            kb_resistance,
            seen,
            false,
        );
        // The oracle prints the damage the calculator gives the entity whether or not `hurtEntities` reached it.
        let damage = calc.should_damage_entity().then(|| calc.entity_damage_amount(radius, distance, seen));
        let knockback = hit.map_or(Vec3::ZERO, |h| h.knockback);
        // `Entity.push` adds to the zero delta the oracle starts from.
        let knockback = Vec3::new(0.0 + knockback.x, 0.0 + knockback.y, 0.0 + knockback.z);
        // `ItemEntity` and `ExperienceOrb` start at 5 health and `(int)(health - damage)` discards them at 0 or below.
        let gone = matches!(kind, "item" | "orb")
            && hit.is_some()
            && damage.is_some_and(|d| ((5.0f32 - d) as i32) <= 0);
        let damage_text = damage.map_or_else(|| "-".to_string(), |d| format!("{:08x}", d.to_bits()));
        let _ = writeln!(
            out,
            "e {index} bb={:016x},{:016x},{:016x},{:016x},{:016x},{:016x} seen={:08x} dmg={} kb={:016x},{:016x},{:016x} gone={}",
            bb.min_x.to_bits(),
            bb.min_y.to_bits(),
            bb.min_z.to_bits(),
            bb.max_x.to_bits(),
            bb.max_y.to_bits(),
            bb.max_z.to_bits(),
            seen.to_bits(),
            damage_text,
            knockback.x.to_bits(),
            knockback.y.to_bits(),
            knockback.z.to_bits(),
            u8::from(gone),
        );
    }
    Ok(())
}

fn write_positions(name: &str, blocks: &[BlockPos], out: &mut String) {
    let _ = write!(out, "{name} {}", blocks.len());
    for p in blocks {
        let _ = write!(out, " {},{},{}", p.x, p.y, p.z);
    }
    out.push('\n');
}

struct BlastStage {
    srv: TestServer,
    level: LevelId,
}

impl BlastStage {
    fn boot() -> Result<Self, String> {
        let profiles = concat!(env!("CARGO_MANIFEST_DIR"), "/../../profiles");
        let mut srv = TestServer::with_profile_empty_world("vanilla", profiles)
            .map_err(|e| format!("blast server: {e:#}"))?;
        let level = srv.server.level_by_dimension("minecraft:the_nether").ok_or("no Nether")?;
        let world = &mut srv.server.level_mut(level).world;
        let height = mc_world::chunk::HeightRange::for_dimension("minecraft:the_nether");
        for x in -2..=2 {
            for z in -2..=2 {
                let chunk = mc_data::math::ChunkPos::new(x, z);
                world.insert_offline_chunk(mc_world::Chunk::new(chunk, height));
            }
        }
        srv.server.core.profile.world.seed = 0;
        Ok(Self { srv, level })
    }

    fn summon(&mut self, name: &str, at: Vec3, nbt: &str) -> Result<i32, String> {
        let reply = self.srv.cmd(&format!(
            "execute in minecraft:the_nether run summon minecraft:{name} {} {} {} {nbt}",
            at.x, at.y, at.z,
        ));
        let type_name = format!("minecraft:{name}");
        self.srv.server.level(self.level).entities.eids().into_iter().max()
            .filter(|&eid| self.srv.server.entity_of(eid).is_some_and(|e| e.kind.type_name() == type_name))
            .ok_or_else(|| format!("summon {name}: {reply}"))
    }
}

fn run_blast(stage: &mut BlastStage, case: &Value, facts: &Facts, out: &mut String) -> Result<(), String> {
    let level = stage.level;
    let x = &case["explosion"];
    let (mut center, radius, calc) = explosion_of(case)?;
    let source = match x["source_kind"].as_str() {
        Some("fireball") => Some(stage.summon("fireball", center, "{}")?),
        Some("tnt") => {
            let eid = stage.summon("tnt", center, "{}")?;
            center.y += f64::from(dims("tnt")?.1) * 0.0625;
            Some(eid)
        }
        Some("creeper") => Some(stage.summon("creeper", center, "{}")?),
        Some("charged_creeper") => Some(stage.summon("creeper", center, "{powered:1b}")?),
        Some("bed") => None,
        _ => return Err("blast source".into()),
    };
    let stone = mc_data::item::Item::from_name("minecraft:stone").ok_or("no stone item")?;
    let mut targets = Vec::new();
    for e in x["entities"].as_array().ok_or("no targets")? {
        let at = vec_of(&e["pos"]);
        let eid = match e["kind"].as_str() {
            Some("tnt") => stage.summon("tnt", at, "{Motion:[0d,0d,0d]}")?,
            Some("item") => entities::spawn_item_entity_exact(
                &mut stage.srv.server, level, at, Vec3::ZERO,
                mc_protocol::item::ItemStack { item: stone, count: 1, patch: Default::default() },
            ).ok_or("no item target")?,
            _ => return Err("blast target".into()),
        };
        targets.push(eid);
    }

    let server = &mut stage.srv.server;
    let before = crate::before_of(case, facts);
    let world = &mut server.level_mut(level).world;
    for (&(x, y, z), &state) in &before {
        world.set_block(BlockPos::new(x, y, z), state);
    }
    let mut random = mc_random::LegacyRandomSource::new(case["seed"].as_i64().ok_or("no seed")?);
    server.put_level_random(level, random);
    server.core.random_sequences = Default::default();

    // The public ray/shuffle helpers expose order without adding instrumentation to the live server.
    // These item and TNT targets have no on-hit draw from level.random between those two stages.
    let blast_level = server.level(level);
    let mut blocks = explosion::calculate_exploded_positions(
        center, radius, &calc, |p| blast_level.world.block_state(p), |_| 0.0,
        |p| p.y >= blast_level.spec.min_y && p.y < blast_level.spec.max_y, |_| true, &mut random,
    );
    write_positions("blocks", &blocks, out);
    explosion::shuffle(&mut blocks, &mut random);
    write_positions("interact", &blocks, out);

    let interaction = match x["interaction"].as_str() {
        Some("destroy") => BlockInteraction::Destroy,
        Some("decay") => BlockInteraction::DestroyWithDecay,
        _ => return Err("blast interaction".into()),
    };
    match x["source_kind"].as_str() {
        Some("creeper" | "charged_creeper") => {
            beichen_server::gameplay::mobs::creeper::explode_creeper(server, source.ok_or("no creeper")?);
        }
        _ => {
            let damage = if source.is_none() { "minecraft:bad_respawn_point" } else { "minecraft:explosion" };
            let fire = x["fire"].as_bool().ok_or("no fire flag")?;
            entities::explode_at_owned(server, level, center, radius, damage, interaction, source, None, fire);
        }
    }
    // Also inspect real writes outside the ray list: a stray ignition or destruction must not be invisible.
    let on_ray: std::collections::HashSet<_> = blocks.iter().copied().collect();
    let extra: std::collections::BTreeSet<_> = std::mem::take(&mut server.level_mut(level).block_updates)
        .into_iter()
        .filter(|p| !on_ray.contains(p))
        .map(|p| (p.x, p.y, p.z))
        .collect();
    let world = &server.level(level).world;
    let outside = extra.into_iter().map(|(x, y, z)| BlockPos::new(x, y, z));
    blocks.extend(outside);
    for &p in &blocks {
        let state = world.block_state(p);
        if before.get(&(p.x, p.y, p.z)).is_some_and(|&old| old != state) {
            let _ = writeln!(out, "destroy {},{},{}", p.x, p.y, p.z);
        }
        if matches!(state.block().name(), "minecraft:fire" | "minecraft:soul_fire") {
            let _ = writeln!(out, "fire {},{},{} {}", p.x, p.y, p.z, facts.release_id(state).ok_or("unknown fire state")?);
        }
    }
    let mut eids = server.level(level).entities.eids();
    eids.sort_unstable();
    for &eid in &eids {
        if eid <= *targets.last().ok_or("no blast targets")? { continue }
        if let Some(e) = server.entity_of(eid)
            && let EntData::Item { stack, .. } = &e.data
        {
            let p = e.feet_pos();
            let _ = writeln!(out, "drop {},{},{} {} {}", p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32, stack.item.name(), stack.count);
        }
    }
    for (i, eid) in targets.into_iter().enumerate() {
        let e = server.entity_of(eid).ok_or("missing blast target")?;
        let kb = if e.removed { Vec3::ZERO } else { e.vel };
        let _ = writeln!(out, "target {i} gone={} kb={:016x},{:016x},{:016x}", u8::from(e.removed), kb.x.to_bits(), kb.y.to_bits(), kb.z.to_bits());
    }
    let _ = writeln!(out, "rng {}", server.take_level_random(level).next_long());

    for eid in eids { entities::remove_entity(server, eid); }
    let world = &mut server.level_mut(level).world;
    for p in blocks { world.set_block(p, BlockState::AIR); }
    for &(x, y, z) in before.keys() { world.set_block(BlockPos::new(x, y, z), BlockState::AIR); }
    Ok(())
}

fn run_case(case: &Value, facts: &Facts, stage: &mut Option<BlastStage>, out: &mut String) -> Result<(), String> {
    if case["mode"] == "blast" {
        if stage.is_none() {
            *stage = Some(BlastStage::boot()?);
        }
        return run_blast(stage.as_mut().unwrap(), case, facts, out);
    }
    let mut level = build_level(case, facts)?;
    match case["mode"].as_str() {
        Some("blocks") => run_blocks(&mut level, case, out),
        Some("entities") => run_entities(&level, case, out),
        other => Err(format!("mode {other:?}")),
    }
}

pub fn main(args: &[String]) {
    let resources = std::path::PathBuf::from(&args[2]);
    let facts = match Facts::load(&resources.join("facts.json")) {
        Ok(facts) => facts,
        Err(error) => {
            eprintln!("facts: {error}");
            std::process::exit(2);
        }
    };
    let text = match std::fs::read_to_string(&args[3]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("cases: {error}");
            std::process::exit(2);
        }
    };
    let mut out = String::new();
    let mut stage = None;
    for (index, line) in text.lines().enumerate() {
        let _ = writeln!(out, "case {index}");
        let result = match serde_json::from_str::<Value>(line) {
            Ok(case) => run_case(&case, &facts, &mut stage, &mut out),
            Err(error) => Err(format!("json {error}")),
        };
        if let Err(error) = result {
            let _ = writeln!(out, "error {error}");
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("out: {error}");
        std::process::exit(2);
    }
}
