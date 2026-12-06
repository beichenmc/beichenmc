//! `parity-probe item <resources> <cases.jsonl> <out.txt>` — the Rust side of the item differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaItemOracle.java`, driver `tools/parity/test_item_parity.py`).
//!
//! Two ops, the same JSON the oracle reads:
//! - `tick`: `ItemEntity.tick` for N ticks on the server's item sequence: the water and lava currents before and after
//!   the move (`mc_physics::fluid::entity_current_push`), then [`mc_physics::step_item_lane`] (the server's item physics,
//!   with the vanilla lane `tickCount + getId()`), then the age step and the despawn of [`mc_rules::item_entity`]. Cells
//!   carry block state ids (stone, water, lava). Positions are printed as the feet (vanilla's `getY()`), the server keeps
//!   the box centre, so the probe converts once at each end.
//! - `merge`: `ItemEntity.tryToMerge` through [`mc_rules::item_entity::try_merge`], the rule the server's merge runs.
//!
//! Floats are printed as IEEE bits; the driver compares positions with a tolerance (see its docstring).

use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_physics::fluid::{entity_current_push, is_in_lava, item_lava_contact};
use mc_physics::{FnGetter, Kinematics, StepKind};
use mc_rules::item_entity::{self, Stack};
use serde_json::Value;

/// `EntityTypes.ITEM` half-extents (`0.25 / 2`): the box centre is the feet plus this.
const HALF: f64 = 0.125;

fn bits(value: f64) -> String {
    format!("{:016x}", value.to_bits())
}

fn triple(value: &Value, key: &str) -> Result<[f64; 3], String> {
    let arr = value[key].as_array().ok_or_else(|| format!("no array {key}"))?;
    let mut out = [0.0; 3];
    for (slot, v) in out.iter_mut().zip(arr) {
        *slot = v.as_f64().ok_or_else(|| format!("{key} not a number"))?;
    }
    Ok(out)
}

fn int(value: &Value, key: &str) -> Result<i32, String> {
    value[key].as_i64().map(|v| v as i32).ok_or_else(|| format!("no int {key}"))
}

fn run_tick(case: &Value) -> Result<String, String> {
    let id = int(case, "id")?;
    let tick0 = int(case, "tick0")?;
    let feet = triple(case, "pos")?;
    let vel = triple(case, "vel")?;
    let on_ground = case["on_ground"].as_bool().ok_or("no on_ground")?;
    let ticks = int(case, "ticks")?;
    let mut age = int(case, "age")?;

    let mut states = std::collections::HashMap::new();
    for cell in case["cells"].as_array().ok_or("no cells")? {
        let c = cell.as_array().ok_or("cell")?;
        let at = |i: usize| c[i].as_i64().unwrap_or(0) as i32;
        let state = BlockState::from_id(at(3) as u16).ok_or("no such state id")?;
        states.insert((at(0), at(1), at(2)), state);
    }
    let getter = FnGetter(move |p: BlockPos| states.get(&(p.x, p.y, p.z)).copied().unwrap_or(BlockState::AIR));

    let mut kin = Kinematics {
        pos: Vec3::new(feet[0], feet[1] + HALF, feet[2]),
        vel: Vec3::new(vel[0], vel[1], vel[2]),
        step_height: 0.0,
        on_ground,
        half: Vec3::new(HALF, HALF, HALF),
        in_ground: false,
        tick_count: 0,
        gravity_override: None,
        water_inertia_override: None,
        acceleration_power: 0.0,
        no_physics: false,
        kind: StepKind::Item,
    };
    // `Entity.finalMovementsThisTick` of the item (`applyEffectsFromBlocksForLastMovements`), see `item_lava_contact`.
    let mut last_move: Option<(Vec3, Vec3, Option<Vec3>)> = None;
    // Overworld: the flat lava current (`Entity`) is the non-fast scale.
    let fast_lava = false;
    // A netherite ingot is fire immune (`ItemStack.canBeHurtBy`: damage_resistant `#minecraft:is_fire`); a stack starts
    // at 5 health (`ItemEntity`), and the fire and lava hurts take whole points (`(int)(health - damage)`).
    let fire_immune = case["item"].as_str() == Some("netherite");
    let mut health: i32 = 5;
    let mut fire: i32 = 0;
    let mut first_tick = true;
    let mut out = String::new();
    for i in 0..ticks {
        // `ItemEntity.tick` runs `Entity.commonTick` (tickCount++) before the lane test (`ItemEntity`).
        let lane = tick0 + i + 1 + id;
        // `Entity.baseTick` → `updateFluidInteraction` (`Entity`) pushes before the item's own physics.
        kin.vel = entity_current_push(kin.vel, kin.aabb(), &getter, fast_lava);
        // `Entity.baseTick` fire (`Entity`): a burning item outside lava takes the 1.0 on-fire hurt every
        // 20 ticks; `isInLava()` is false on the first tick (`!firstTick`, `Entity`).
        if fire > 0 {
            if fire_immune {
                fire = 0;
            } else {
                let in_lava_now = !first_tick && is_in_lava(kin.aabb(), &getter);
                if fire % 20 == 0 && !in_lava_now {
                    health -= 1;
                }
                fire -= 1;
            }
        }
        first_tick = false;
        let from = kin.pos;
        let mut requested = None;
        let step = mc_physics::step_item_lane_recording(&mut kin, &getter, lane, &mut requested);
        if !step.rest_skip {
            last_move = Some((from, kin.pos, requested));
        }
        // `ItemEntity`: the same currents once more, on the box after the move and the friction.
        kin.vel = entity_current_push(kin.vel, kin.aabb(), &getter, fast_lava);
        // `applyEffectsFromBlocks` (`Entity`): lava ignites for 15 s and hurts 4 (`LavaFluid`,
        // `Entity.lavaIgnite`, `Entity.lavaHurt`), both behind `fireImmune`.
        let lava = item_lava_contact(&getter, kin.aabb(), kin.pos, last_move);
        if !fire_immune && lava {
            fire = fire.max(300);
            health -= 4;
        }
        // `ItemEntity`: the age step, then the discard at `age >= 6000` (infinite ages never), or the
        // discard from a `hurtServer` that reached 0 health (`ItemEntity`).
        age = item_entity::age_step(age);
        let removed = health <= 0 || item_entity::despawns(age, item_entity::LIFETIME);
        out.push_str(&format!(
            "tick {i} {} {} {} {} {} {} {} {age} {}\n",
            bits(kin.pos.x),
            bits(kin.pos.y - HALF),
            bits(kin.pos.z),
            bits(kin.vel.x),
            bits(kin.vel.y),
            bits(kin.vel.z),
            kin.on_ground as i32,
            removed as i32,
        ));
        if removed {
            break;
        }
    }
    Ok(out.trim_end().to_string())
}

/// One `ItemEntity`'s merge view: the stack, its target flag and item kind (for `isSameItemSameComponents`).
struct Merging {
    stack: Stack,
    target: bool,
    item: &'static str,
}

fn merging(value: &Value) -> Result<Merging, String> {
    let item = match value["item"].as_str().ok_or("no item")? {
        "egg" => "minecraft:egg",
        _ => "minecraft:stone",
    };
    let max_stack = if item == "minecraft:egg" { 16 } else { 64 };
    Ok(Merging {
        stack: Stack {
            count: int(value, "count")?,
            max_stack,
            pickup_delay: int(value, "pickup")?,
            age: int(value, "age")?,
            alive: true,
        },
        target: int(value, "target")? != 0,
        item,
    })
}

fn run_merge(case: &Value) -> Result<String, String> {
    let mut a = merging(&case["a"])?;
    let mut b = merging(&case["b"])?;
    let same_target = a.target == b.target;
    let same_item = a.item == b.item;
    item_entity::try_merge(&mut a.stack, &mut b.stack, same_target, same_item);
    Ok(format!(
        "merge {} {} {} {} {} {} {} {}",
        a.stack.count,
        b.stack.count,
        a.stack.pickup_delay,
        b.stack.pickup_delay,
        a.stack.age,
        b.stack.age,
        (a.stack.count <= 0) as i32,
        (b.stack.count <= 0) as i32,
    ))
}

fn run_case(case: &Value) -> Result<String, String> {
    match case["op"].as_str() {
        Some("tick") => run_tick(case),
        Some("merge") => run_merge(case),
        Some("scan") => run_scan(case),
        Some("hurt") => run_hurt(case),
        other => Err(format!("op {other:?}")),
    }
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe item <resources dir> <cases.jsonl> <out.txt>");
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

/// The item of a case's `item` key for the hurt group (the stack names of the merge views, plus the fire- and
/// explosion-resistant ones).
fn item_name(value: &Value) -> Result<&'static str, String> {
    Ok(match value["item"].as_str().ok_or("no item")? {
        "egg" => "minecraft:egg",
        "netherite" => "minecraft:netherite_ingot",
        "nether_star" => "minecraft:nether_star",
        _ => "minecraft:stone",
    })
}

/// The item's box at its feet position: `EntityTypes.ITEM` is 0.25 wide and tall.
fn item_box(value: &Value) -> Result<Aabb, String> {
    let [x, y, z] = triple(value, "pos")?;
    Ok(Aabb::new(x - HALF, y, z - HALF, x + HALF, y + 2.0 * HALF, z + HALF))
}

/// `ItemEntity.tick`'s merge gate (ItemEntity) and `mergeWithNeighbours` on the subject (the
/// first item) and its neighbours in level order. The scan is the subject's box inflated by 0.5 in x and z
/// (`ItemEntity`). A neighbour is taken when its box meets the scan and it is mergable when the scan starts,
/// and again when its turn comes; the scan ends once the subject is emptied (`isRemoved`).
fn run_scan(case: &Value) -> Result<String, String> {
    let tick = int(case, "tick")?;
    let moved = case["moved"].as_bool().ok_or("no moved")?;
    let mut items = vec![merging(&case["subject"])?];
    let mut boxes = vec![item_box(&case["subject"])?];
    for other in case["others"].as_array().ok_or("no others")? {
        items.push(merging(other)?);
        boxes.push(item_box(other)?);
    }
    let mergable = |s: &Stack| item_entity::is_mergable(s, item_entity::LIFETIME);
    let gate = mergable(&items[0].stack) && item_entity::merge_due(tick, moved);
    if gate {
        let s = boxes[0];
        let scan = Aabb::new(s.min_x - 0.5, s.min_y, s.min_z - 0.5, s.max_x + 0.5, s.max_y, s.max_z + 0.5);
        let candidates: Vec<usize> = (1..items.len())
            .filter(|&j| scan.intersects(&boxes[j]) && mergable(&items[j].stack))
            .collect();
        for j in candidates {
            if !mergable(&items[j].stack) {
                continue;
            }
            let same_target = items[0].target == items[j].target;
            let same_item = items[0].item == items[j].item;
            let (head, tail) = items.split_at_mut(j);
            item_entity::try_merge(&mut head[0].stack, &mut tail[0].stack, same_target, same_item);
            if items[0].stack.count <= 0 {
                break;
            }
        }
    }
    let mut out = format!("scan {}", gate as i32);
    for item in &items {
        out.push_str(&format!(
            " {} {} {} {}",
            item.stack.count,
            item.stack.pickup_delay,
            item.stack.age,
            (item.stack.count <= 0) as i32
        ));
    }
    Ok(out)
}

/// `ItemEntity.hurtServer` (ItemEntity) on the server's rules, in its order: the invulnerable gate
/// (`isInvulnerableToBase`, `Entity`), then `ItemStack.canBeHurtBy` (`damage_resistant`), then
/// `(int)(health - damage)`, removed at 0 or less.
fn run_hurt(case: &Value) -> Result<String, String> {
    let item = mc_data::item::Item::from_name(item_name(case)?).ok_or("no such item")?;
    let source_name = match case["source"].as_str().ok_or("no source")? {
        "cactus" => "minecraft:cactus",
        "explosion" => "minecraft:explosion",
        "in_fire" => "minecraft:in_fire",
        "lava" => "minecraft:lava",
        "on_fire" => "minecraft:on_fire",
        "generic" => "minecraft:generic",
        other => return Err(format!("source {other}")),
    };
    let source = mc_rules::damage::DamageSource {
        ty: mc_rules::damage::damage_type(source_name).ok_or("no damage type")?,
        ..Default::default()
    };
    let mut health = int(case, "health")?;
    let damage = case["damage"].as_f64().ok_or("no damage")? as f32;
    let invulnerable = case["invulnerable"].as_bool().ok_or("no invulnerable")?;
    let accepted = if invulnerable && !source.ty.is("bypasses_invulnerability") {
        false
    } else if !source.item_can_be_hurt_by(item) {
        false
    } else {
        health = (health as f32 - damage) as i32;
        true
    };
    Ok(format!("hurt {} {} {}", accepted as i32, health, (accepted && health <= 0) as i32))
}
