//! `parity-probe place <resources> <cases.jsonl> <out.txt>` — the Rust side of the block placement harness.
//!
//! Each case is one `BlockItem.useOn` on the [`ProbeLevel`] of `block_update`: the cells around the clicked block, the
//! hit (cell, face, location, inside), the placer (feet, look, sneak, creative) and the stack. The probe walks the
//! server's placement path in the server's order (`gameplay::blocks::place_block_item` and `place_block_tail`): the
//! planner the server calls (`place::plan_item_placement`), `placement_fits` over the placer's box (the server's
//! `is_unobstructed`), the `BlockItem.placeBlock` write with the server's placed-block flags, `setPlacedBy`, the
//! falling-block check, the placement game event, and the stack consumed by `consume(1)`.
//!
//! Output per case: `R OK|FAIL`, `I <count after the use>`, then the same cell changes, scheduled ticks, side-effect log
//! and RNG fingerprint as `block_update`, so the two outputs diff byte for byte.

use std::path::{Path, PathBuf};

use beichen_world::access::LevelAccess;
use beichen_world::blocks::place::{self, ItemClick, ItemPlan};
use beichen_world::game_event::{GameEvent, GameEventCtx};
use mc_data::block::Block;
use mc_data::item::Item;
use mc_data::math::{Aabb, BlockPos, Vec3};

use super::{before_of, build_level, write_summary, write_tail, Facts, ProbeLevel};

fn pos_of(value: &serde_json::Value) -> BlockPos {
    BlockPos::new(
        value[0].as_i64().unwrap_or(0) as i32,
        value[1].as_i64().unwrap_or(0) as i32,
        value[2].as_i64().unwrap_or(0) as i32,
    )
}

fn number(value: &serde_json::Value) -> f64 {
    value.as_f64().unwrap_or(0.0)
}

/// `BlockItem.place` after `getPlacementState` (`BlockItem`): `placeBlock` (a double-high item writes its
/// upper half first, `DoubleHighBlockItem`), `setPlacedBy` on the placed state (`BlockItem`), the
/// falling-block check and the `BLOCK_PLACE` game event of the server's tail.
fn place_block(level: &mut ProbeLevel, plan: &ItemPlan, standing: Block) {
    if place::is_double_high(standing) {
        place::double_high_pre_place(level, plan.pos);
    }
    level.set_block(plan.pos, plan.state, place::placed_block_flags());
    let placed = level.get_block(plan.pos);
    if placed.block() == plan.state.block() {
        place::set_placed_by(level, plan.pos, placed);
        place::block_entity_changed_on_place(level, plan.pos, placed);
    }
    beichen_world::blocks::try_fall(level, plan.pos, plan.state);
    let center = Vec3::new(plan.pos.x as f64 + 0.5, plan.pos.y as f64 + 0.5, plan.pos.z as f64 + 0.5);
    level.game_event(GameEvent::BLOCK_PLACE, center, GameEventCtx::of(None, Some(placed)));
}

fn run_case(case: &serde_json::Value, facts: &Facts, out: &mut String) -> Result<(), String> {
    let mut level = build_level(case, facts)?;
    let before = before_of(case, facts);
    let item_name = case["item"].as_str().unwrap_or_default();
    let item = Item::from_name(item_name).ok_or_else(|| format!("unknown item {item_name}"))?;
    let standing = place::block_for_item(item).ok_or_else(|| format!("not a block item {item_name}"))?;
    let sneak = case["sneak"].as_bool().unwrap_or(false);
    let creative = case["creative"].as_bool().unwrap_or(false);
    // The placer's gamemaster permission (`Player.canUseGameMasterBlocks`
    // also needs creative); cases predating the field model a placer
    // without it, as the oracle's allocated placer does.
    let op = case["op"].as_bool().unwrap_or(false);
    // The placer's box: `Player` is 0.6 wide, 1.8 tall, 1.5 while sneaking (`Player`, `Avatar` dimensions).
    let feet = &case["player"];
    let (x, y, z) = (number(&feet[0]), number(&feet[1]), number(&feet[2]));
    let height = if sneak { 1.5 } else { 1.8 };
    let placer = Aabb::new(x - 0.3, y, z - 0.3, x + 0.3, y + height, z + 0.3);
    let cursor = &case["cursor"];
    let click = ItemClick {
        clicked_pos: pos_of(&case["hit"]),
        face: case["face"].as_u64().unwrap_or(0) as u8,
        cursor: (number(&cursor[0]), number(&cursor[1]), number(&cursor[2])),
        inside: case["inside"].as_bool().unwrap_or(false),
        yaw: number(&case["yaw"]) as f32,
        x_rot: number(&case["pitch"]) as f32,
        sneak,
        item,
        standing,
        can_use_game_master_blocks: creative && op,
    };
    let count = case["count"].as_i64().unwrap_or(1) as i32;
    let plan = place::plan_item_placement(&mut level, &click)
        .filter(|plan| place::placement_fits(plan.state, plan.pos, &[placer]));
    match plan {
        Some(plan) => {
            out.push_str("R OK\n");
            // `ItemStack.consume(1, player)` shrinks the stack unless the player has infinite materials (`BlockItem`).
            let left = if creative { count } else { count - 1 };
            out.push_str(&format!("I {left}\n"));
            place_block(&mut level, &plan, standing);
        }
        None => {
            out.push_str("R FAIL\n");
            out.push_str(&format!("I {count}\n"));
        }
    }
    write_summary(&mut level, &before, facts, out)?;
    write_tail(&mut level, out, 0);
    Ok(())
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe place <resources dir> <cases.jsonl> <out.txt>");
        std::process::exit(2);
    }
    let resources = PathBuf::from(&args[2]);
    let facts = match Facts::load(&resources.join("facts.json")) {
        Ok(facts) => facts,
        Err(error) => {
            eprintln!("parity-probe: {error}");
            std::process::exit(2);
        }
    };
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
        match serde_json::from_str::<serde_json::Value>(line) {
            Ok(case) => {
                if let Err(error) = run_case(&case, &facts, &mut out) {
                    out.push_str(&format!("error {error}\n"));
                }
            }
            Err(error) => out.push_str(&format!("error json {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(Path::new(&args[4]), out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}
