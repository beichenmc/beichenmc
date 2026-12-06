//! `parity-probe portal <resources> <cases.jsonl> <out.txt>` — the Rust side of the portal differential harness
//! (`tools/parity/test_portal_parity.py`, oracle `VanillaPortalOracle`).
//!
//! Each case builds two offline levels (overworld and nether) from its cells, with the portal POI records of
//! every portal block plus the case's explicit records, and the level's world border. The modes run the server's
//! portal path:
//!
//! - `find`: [`forcer::find_closest_portal_position`] from the approximate exit on one level;
//! - `create`: [`forcer::create_portal`] from the approximate exit, and the cells it wrote;
//! - `dest`: the `NetherPortalBlock.getPortalDestination` path — the approximate exit, the exit search, the exit
//!   rectangle (found or created), `exit::arrival` — and the cells the destination level changed;
//! - `wait`: [`exit::portal_transition_time`] for a player.
//!
//! Output is the oracle's: `found …`, `created …`, `near …`, `dest …` with IEEE bit patterns, `level …` and the
//! `set` lines of the changed cells, `wait …`, so the two outputs diff byte for byte.

use std::collections::BTreeMap;
use std::path::PathBuf;

use beichen_world::access::LevelAccess;
use beichen_world::border::WorldBorderState;
use beichen_world::dimension::DimensionSpec;
use beichen_world::poi::{poi_type, PoiManager};
use beichen_world::portal::exit;
use beichen_world::portal::forcer;
use beichen_world::portal::shape::{self, Axis, FoundRectangle};
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};

use super::{before_of, build_level, write_summary, Facts, ProbeLevel};

const OVERWORLD: &str = "minecraft:overworld";
const NETHER: &str = "minecraft:the_nether";
/// `Relative.union(Relative.DELTA, Relative.ROTATION)` as the oracle prints it (bits 3..=8: `Y_ROT`, `X_ROT`,
/// `DELTA_X`, `DELTA_Y`, `DELTA_Z`, `ROTATE_DELTA`). The server's `RELATIVE_DELTA | RELATIVE_ROTATION` is the same set
/// (its `portal_relative_masks_match_the_oracle_flags` test pins it).
const RELATIVES_DELTA_AND_ROTATION: u32 = 0b1_1111_1000;

/// One level of a case: the probe level, its POI store and its world border.
struct Side {
    level: ProbeLevel,
    poi: PoiManager,
    border: WorldBorderState,
    /// The level's cells before the case ran, for the `set` lines.
    before: BTreeMap<(i32, i32, i32), BlockState>,
}

impl Side {
    fn new(spec: &serde_json::Value, dimension: &str, case: &serde_json::Value, facts: &Facts) -> Result<Self, String> {
        let level_case = serde_json::json!({
            "seed": case["seed"],
            "time": 0,
            "dimension": dimension,
            "chunks": case["chunks"],
            "cells": spec["cells"],
        });
        let level = build_level(&level_case, facts)?;
        let before = before_of(&level_case, facts);
        let mut poi = PoiManager::new(&level.world_dir.join("portal-poi"), level.range);
        let portal = poi_type("minecraft:nether_portal").ok_or("no nether_portal POI type")?;
        // `PoiTypes.NETHER_PORTAL` records: one per portal block (`ServerLevel.onBlockStateChange`), plus the
        // case's explicit records, which may sit on air (an orphan record fails the block check of `find`).
        for cell in spec["cells"].as_array().into_iter().flatten() {
            let ids: Vec<i64> = cell.as_array().into_iter().flatten().filter_map(|v| v.as_i64()).collect();
            if let [x, y, z, _] = ids[..] {
                let pos = BlockPos::new(x as i32, y as i32, z as i32);
                if level.get_block(pos).block().name() == "minecraft:nether_portal" {
                    poi.add(pos, portal);
                }
            }
        }
        for p in spec["pois"].as_array().into_iter().flatten() {
            poi.add(pos_of(p), portal);
        }
        let mut border = WorldBorderState::default();
        if let Some(b) = spec["border"].as_array() {
            border.set_center(b[0].as_f64().unwrap_or(0.0), b[1].as_f64().unwrap_or(0.0));
            border.set_size(b[2].as_f64().unwrap_or(0.0));
        }
        Ok(Self { level, poi, border, before })
    }

    /// `PortalForcer.findClosestPortalPosition` on this level, with the vanilla radius of the destination.
    fn find(&mut self, approx: BlockPos, to_nether: bool) -> Option<BlockPos> {
        let radius = if to_nether {
            forcer::NETHER_PORTAL_RADIUS
        } else {
            forcer::OVERWORLD_PORTAL_RADIUS
        };
        // The probe level has no chunk IO. The oracle's `getChunk(.., EMPTY)` over a square the case did not build
        // yields empty chunks, so give every chunk of the square one; the readiness gate then settles at once.
        let range = self.level.range;
        let world = &mut self.level.world;
        let (cx, cz) = (approx.x >> 4, approx.z >> 4);
        let chunk_radius = radius.div_euclid(16);
        for dx in -chunk_radius..=chunk_radius {
            for dz in -chunk_radius..=chunk_radius {
                let cp = mc_data::math::ChunkPos::new(cx + dx, cz + dz);
                if world.chunk(cp).is_none() {
                    world.insert_offline_chunk(mc_world::Chunk::new(cp, range));
                }
            }
        }
        if !self.poi.ensure_loaded_and_valid(world, approx, radius) {
            return None;
        }
        forcer::find_closest_portal_position(&mut self.poi, &self.border, approx, radius, &|_| true, &|p| {
            world.block_state(p)
        })
    }

    /// `PortalForcer.createPortal` on this level (the vanilla spiral radius 16).
    fn create(&mut self, approx: BlockPos, axis: Axis, spec: DimensionSpec) -> Option<FoundRectangle> {
        let border = self.border.clone();
        forcer::create_portal(
            &mut self.level,
            approx,
            axis,
            spec.min_y,
            spec.max_placeable_y(),
            forcer::NETHER_PORTAL_RADIUS,
            &border,
        )
    }

    /// The `level` line and the `set` lines of the cells this level changed since the case began.
    fn changes(&mut self, facts: &Facts, out: &mut String) -> Result<(), String> {
        out.push_str(&format!("level {}\n", self.level.dimension_name));
        let before = std::mem::take(&mut self.before);
        let result = write_summary(&mut self.level, &before, facts, out);
        self.before = before;
        result
    }
}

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

fn pos_text(p: BlockPos) -> String {
    format!("{},{},{}", p.x, p.y, p.z)
}

/// `Entity.getRelativePortalPosition`'s `LivingEntity` forward reset (`LivingEntity`) for the entity
/// types the portal generator stands in a portal: zombies, pigs and cows are living, an `ItemEntity` is not.
fn resets_forward_offset(entity: &str) -> Result<bool, String> {
    match entity {
        "minecraft:zombie" | "minecraft:pig" | "minecraft:cow" => Ok(true),
        "minecraft:item" => Ok(false),
        other => Err(format!("unknown portal entity {other}")),
    }
}

fn run_case(case: &serde_json::Value, facts: &Facts, out: &mut String) -> Result<(), String> {
    let mode = case["mode"].as_str().unwrap_or_default();
    let mut overworld = Side::new(&case["overworld"], OVERWORLD, case, facts)?;
    let mut nether = Side::new(&case["nether"], NETHER, case, facts)?;
    let approx = pos_of(&case["approx"]);
    match mode {
        "find" | "create" => {
            let to_nether = case["level"].as_str() == Some(NETHER);
            let side = if to_nether { &mut nether } else { &mut overworld };
            if mode == "find" {
                let found = side.find(approx, to_nether);
                out.push_str(&format!("found {}\n", found.map(pos_text).unwrap_or_else(|| "none".into())));
            } else {
                let axis = Axis::from_str(case["axis"].as_str().unwrap_or("x")).ok_or("axis")?;
                let spec = side.level.spec;
                match side.create(approx, axis, spec) {
                    Some(r) => out.push_str(&format!(
                        "created {} {} {}\n",
                        pos_text(r.min_corner),
                        r.axis1_size,
                        r.axis2_size
                    )),
                    None => out.push_str("created none\n"),
                }
                side.changes(facts, out)?;
            }
        }
        "dest" => {
            let from_nether = case["from"].as_str() == Some(NETHER);
            let (from, to) = if from_nether {
                (&mut nether, &mut overworld)
            } else {
                (&mut overworld, &mut nether)
            };
            let to_nether = !from_nether;
            let at = case["at"].as_array().ok_or("at")?;
            let traveller = Vec3::new(number(&at[0]), number(&at[1]), number(&at[2]));
            let dims = case["dims"].as_array().ok_or("dims")?;
            let dimensions = (number(&dims[0]) as f32, number(&dims[1]) as f32);
            let entry = pos_of(&case["entry"]);
            let from_spec = from.level.spec;
            let to_spec = to.level.spec;
            // `getPortalDestination` (`NetherPortalBlock`): the approximate exit, then the exit search.
            let approx = exit::approximate_exit(&to.border, from_spec, to_spec, traveller);
            let found = to.find(approx, to_nether);
            out.push_str(&format!(
                "near {} {}\n",
                pos_text(approx),
                found.map(pos_text).unwrap_or_else(|| "none".into())
            ));
            // The traveller's offset inside its source portal area (`getDimensionTransitionFromExit`), with the
            // forward reset of the entity's `getRelativePortalPosition` override.
            let resets = resets_forward_offset(case["entity"].as_str().unwrap_or_default())?;
            match Axis::of_portal(from.level.world.block_state(entry)) {
                Some(ax) => {
                    let state = from.level.world.block_state(entry);
                    let area = shape::get_largest_rectangle_around(entry, ax, 21, Axis::Y, 21, &|p| {
                        from.level.world.block_state(p) == state
                    });
                    let rel = shape::entity_relative_position(area, ax, (traveller.x, traveller.y, traveller.z), dimensions, resets);
                    out.push_str(&format!(
                        "entity {:016x} {:016x} {:08x}\n",
                        traveller.x.to_bits(),
                        traveller.z.to_bits(),
                        dimensions.0.to_bits()
                    ));
                    out.push_str(&format!(
                        "rel {} {} {} {} {:016x} {:016x} {:016x}\n",
                        ax.as_str(),
                        pos_text(area.min_corner),
                        area.axis1_size,
                        area.axis2_size,
                        rel.0.to_bits(),
                        rel.1.to_bits(),
                        rel.2.to_bits()
                    ));
                }
                None => out.push_str("rel none\n"),
            }
            let rect = match found {
                Some(p) => Some(exit::found_exit_rectangle(&to.level.world, p)),
                None => {
                    let source_axis = Axis::of_portal(from.level.world.block_state(entry)).unwrap_or(Axis::X);
                    to.create(approx, source_axis, to_spec)
                }
            };
            match rect {
                None => out.push_str("dest none\n"),
                Some(rect) => {
                    let (pos, output_rotation) =
                        exit::arrival(&from.level.world, entry, traveller, dimensions, &to.level.world, &to.border, rect, resets);
                    out.push_str(&format!(
                        "dest {} {:016x} {:016x} {:016x} {:08x} {:08x} {}\n",
                        to.level.dimension_name,
                        pos.x.to_bits(),
                        pos.y.to_bits(),
                        pos.z.to_bits(),
                        output_rotation.to_bits(),
                        0.0f32.to_bits(),
                        RELATIVES_DELTA_AND_ROTATION,
                    ));
                }
            }
            to.changes(facts, out)?;
        }
        "wait" => {
            // `getPortalTransitionTime` for a player under the default gamerules (the oracle's level rules).
            let rules = beichen_world::gamerules::defaults();
            let invulnerable = case["invulnerable"].as_bool().unwrap_or(false);
            let ticks = exit::portal_transition_time(&rules, true, invulnerable);
            out.push_str(&format!("wait {ticks}\n"));
        }
        other => return Err(format!("unknown mode {other}")),
    }
    Ok(())
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe portal <resources dir> <cases.jsonl> <out.txt>");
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
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}
