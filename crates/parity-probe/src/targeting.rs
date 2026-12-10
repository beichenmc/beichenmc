//! `parity-probe targeting <resources> <cases.jsonl> <out.txt>` — the Rust side of the mob targeting harness
//! (`tools/parity/java/dev/beichen/parity/VanillaTargetingOracle.java`, driver `tools/parity/test_targeting_parity.py`).
//!
//! Each case runs `beichen-ai`'s `nearest_entity` (the search behind `NearestAttackableTargetGoal.findTarget`) over the
//! candidates the oracle builds, from the eye or the feet of the targeter, and prints the `TargetingConditions.test`
//! verdict and `getVisibilityPercent(level, targeter)` of every candidate as IEEE bits. The candidates' visibility comes
//! from the server's own helpers (`effects::visibility_percent`, `head_mob_visibility`, `armor_cover_percentage`), the
//! same ones the mob snapshot uses (`crates/server/src/gameplay/mobs/mod.rs`).

use beichen_server::gameplay::mobs::{armor_cover_percentage, head_mob_visibility};
use mc_ai::control::Controls;
use mc_ai::goal::GoalCtx;
use mc_ai::goals::nearest_entity;
use mc_ai::navigation::PathNavigation;
use mc_ai::random::SimpleRng;
use mc_ai::targeting::TargetingConditions;
use mc_ai::world::{EntityRef, GridWorld, PathMob};
use mc_data::item::Item;
use mc_data::math::Vec3;
use serde_json::Value;

fn entity_type(name: &str) -> Result<u16, String> {
    mc_data::registry::protocol_id("minecraft:entity_type", name)
        .map(|id| id as u16)
        .ok_or_else(|| format!("no entity type {name}"))
}

fn vec_of(value: &Value) -> Result<Vec3, String> {
    let a = value.as_array().ok_or("no position array")?;
    let at = |i: usize| a.get(i).and_then(Value::as_f64).ok_or_else(|| "no number in position".to_string());
    Ok(Vec3::new(at(0)?, at(1)?, at(2)?))
}

/// A standing mob of `type_name` at `pos`, sized by its registry record (`EntityType.dimensions`).
fn mob_at(type_name: &str, pos: Vec3, eid: i32) -> Result<PathMob, String> {
    let record = mc_data::entity::EntityType::from_name(type_name)
        .ok_or_else(|| format!("no entity record {type_name}"))?
        .record();
    let mut mob = PathMob::default();
    mob.pos = pos;
    mob.xo = pos.x;
    mob.zo = pos.z;
    mob.on_ground = true;
    mob.eid = eid;
    mob.type_id = entity_type(type_name)?;
    mob.bb_width = record.width;
    mob.bb_height = record.height;
    mob.head_item = Item::AIR;
    Ok(mob)
}

/// The `EntityRef` of a candidate mob: alive, visible to everyone, with the server's visibility fields.
fn candidate(id: i32, type_name: &str, pos: Vec3, case: &Value) -> Result<EntityRef, String> {
    let flag = |key: &str| case.get(key).and_then(Value::as_bool).unwrap_or(false);
    let invisible = flag("invisible");
    let discrete = flag("discrete");
    let head_name = case.get("head").and_then(Value::as_str);
    let head = match head_name {
        Some(name) => Item::from_name(name).ok_or_else(|| format!("no item {name}"))?,
        None => Item::AIR,
    };
    let armor: Vec<bool> = case
        .get("armor")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|v| v.as_bool().unwrap_or(false)).collect())
        .unwrap_or_else(|| vec![false; 4]);
    // The oracle equips the skull over the helmet slot, so a head item always counts as worn.
    let worn = [armor[0], armor[1], armor[2], armor[3] || head_name.is_some()];
    let record = mc_data::entity::EntityType::from_name(type_name)
        .ok_or_else(|| format!("no entity record {type_name}"))?
        .record();
    let eye_y = pos.y + record.eye_height as f64;
    let visibility = mc_rules::effects::visibility_percent(discrete, invisible, armor_cover_percentage(worn));
    // `Player.canBeSeenAsEnemy` (`Player`) is `!abilities.invulnerable && canBeSeenByAnyone()`: a creative
    // player is invulnerable, a spectator is never seen (`LivingEntity.canBeSeenByAnyone`).
    let is_player = type_name == "minecraft:player";
    let gamemode = case.get("gamemode").and_then(Value::as_i64).unwrap_or(0);
    let is_creative = is_player && gamemode == 1;
    let is_spectator = is_player && gamemode == 3;
    Ok(EntityRef {
        id,
        pos,
        eye_y,
        is_player,
        is_alive: true,
        can_be_seen_by_anyone: !is_spectator,
        can_be_seen_as_enemy: !is_spectator && !is_creative,
        invisible,
        visibility_percent: visibility,
        mob_visibility: head_mob_visibility(head),
        is_spectator,
        is_allied: false,
        cat_resting: false,
        llama_strength: None,
        type_id: entity_type(type_name)?,
        tame: None,
        // `type_name` is only read by the raider family gate, which the targeting conditions never use.
        type_name: "",
        health: 20.0,
        is_creative,
        discrete,
        has_last_hurt_mob: false,
        target_id: None,
        main_hand: Item::AIR,
        off_hand: Item::AIR,
        armor: [Item::AIR; 4],
        x_rot: 0.0,
        y_rot: 0.0,
        age: 0,
        is_baby: false,
        is_in_love: false,
        is_panicking: false,
        hoglin_can_be_hunted: false,
        item: None,
        can_attack: true,
        bb_width: record.width,
        bb_height: record.height,
        sheep_blue: false,
        item_has_pickup_delay: false,
        item_in_water: false,
    })
}

fn bits(value: f64) -> String {
    format!("{:016x}", value.to_bits())
}

fn case_line(case: &Value) -> Result<String, String> {
    // The oracle's targeter stands at (0.5, 64, 0.5) (`VanillaTargetingOracle.build`).
    let origin = Vec3::new(0.5, 64.0, 0.5);
    let targeter_name = case.get("targeter").and_then(Value::as_str).ok_or("no targeter")?;
    let targeter_mob = mob_at(targeter_name, origin, 1)?;
    let eye = case.get("origin").and_then(Value::as_str) == Some("eye");
    let search_from = if eye {
        Vec3::new(origin.x, targeter_mob.eye_y(), origin.z)
    } else {
        origin
    };
    let combat = case.get("combat").and_then(Value::as_bool).ok_or("no combat flag")?;
    let mut cond = if combat { TargetingConditions::for_combat() } else { TargetingConditions::for_non_combat() };
    cond = cond.range(case.get("range").and_then(Value::as_f64).ok_or("no range")?);
    if case.get("ignore_los").and_then(Value::as_bool).unwrap_or(false) {
        cond = cond.ignore_line_of_sight();
    }
    if case.get("ignore_invis").and_then(Value::as_bool).unwrap_or(false) {
        cond = cond.ignore_invisibility_testing();
    }

    let mut candidates = Vec::new();
    for (i, cand) in case.get("cands").and_then(Value::as_array).ok_or("no candidates")?.iter().enumerate() {
        let type_name = cand.get("type").and_then(Value::as_str).ok_or("no candidate type")?;
        let pos = vec_of(cand.get("at").ok_or("no candidate position")?)?;
        candidates.push(candidate(10 + i as i32, type_name, pos, cand)?);
    }

    let mut world = GridWorld::new();
    // The oracle's walls: stone cubes that block sight (`GridWorld::blocks_block_sight`).
    world.blocks_block_sight = true;
    for block in case.get("blocks").and_then(Value::as_array).into_iter().flatten() {
        let p = vec_of(block)?;
        world.set(p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32, "minecraft:stone");
    }
    let mut mob = targeter_mob;
    let mut nav = PathNavigation::ground(16.0);
    let mut controls = Controls::default();
    let mut actions = Vec::new();
    let mut rng = SimpleRng::new(1);
    let ctx = GoalCtx {
        mob: &mut mob,
        world: &world,
        nav: &mut nav,
        controls: &mut controls,
        actions: &mut actions,
        random: &mut rng,
        sensing: None,
    };
    let picked = nearest_entity(&ctx, &cond, search_from, candidates.clone(), |_| true);
    let pick = picked.map(|p| p.id - 10).unwrap_or(-1);

    // The verdict uses the targeter view the search itself builds per candidate (`targeter_for`): `canAttack` depends on
    // the target (`Mob.canAttack`, `Mob`; `LivingEntity.canAttack`, `LivingEntity`).
    let mut tests = Vec::new();
    let mut vis = Vec::new();
    for cand in &candidates {
        let targeter = mc_ai::goals::targeter_for(&ctx, cand);
        let verdict = cond.test(Some(&targeter), cand, false, ctx.has_line_of_sight(cand));
        tests.push(if verdict { "1" } else { "0" }.to_string());
        vis.push(bits(cand.visibility_percent_for(targeter.type_id)));
    }
    Ok(format!("value pick={pick} test={} vis={}", tests.join(","), vis.join(",")))
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe targeting <resources dir> <cases.jsonl> <out.txt>");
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
        out.push_str(&format!("case {index}\n"));
        match serde_json::from_str::<Value>(line) {
            Ok(case) => match case_line(&case) {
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
