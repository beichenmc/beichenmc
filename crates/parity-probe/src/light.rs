//! `parity-probe light <resources> <cases.jsonl> <out.txt>` — the Rust side of
//! the light-engine differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaLightOracle.java`).
//!
//! A case is a dimension range (`min_y`/`height`/`sky`), a `chunk` grid of
//! section fills, then ops: `init` (vanilla's `initializeLight` + `lightChunk`
//! collapsed), `set`/`batch` (`LevelChunk.setBlockState`'s light hooks), `run`,
//! `check`, `unload` (`updateChunkStatus`), and `dump`/`cells` readers. The
//! probe prints the same rows as the oracle: `upd` light-update packet rows
//! (per-layer section fingerprints), `cells` getLightValue fingerprints, and
//! `dump` section dumps, so the outputs diff byte for byte.
//!
//! `ProbeWorld` plays the grid: `Chunk`s plus the oracle's `litHooks` flag
//! (`isOnOrAfter(INITIALIZE_LIGHT)` — set ops before `init` skip the hooks,
//! ProtoChunk). The `affected` set vanilla drains through
//! `onLightUpdate` → `ChunkHolder`'s per-chunk section filters is our
//! `take_dirty_light_sections`, folded into the same BitSets after every
//! `run_updates`.

use std::collections::{BTreeMap, BTreeSet};

use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::{Chunk, HeightRange};
use mc_world::light::engine::{sec_node, sec_x, sec_y, sec_z};
use mc_world::light::{LevelLightEngine, LightData, LightLayer, LightWorld, SkyLightSources, LAYER_BYTES};
use serde_json::Value;

use crate::Facts;

/// `ChunkPos.pack` (ChunkPos): `x` in the low word, `z` in the high
/// word. The oracle sorts its `upd` rows on this value, so the probe sorts on
/// the same key.
fn chunk_pack(x: i32, z: i32) -> i64 {
    (x as u32 as i64) | ((z as u32 as i64) << 32)
}

/// `ChunkPos.unpack` (ChunkPos).
fn chunk_unpack(pack: i64) -> (i32, i32) {
    (pack as i32, (pack >> 32) as i32)
}

/// The oracle's chunk grid + per-chunk light-section filters.
struct ProbeWorld {
    range: HeightRange,
    chunks: BTreeMap<i64, Chunk>,
    /// `litHooks` per chunk — `true` after that chunk's `init`.
    lit: BTreeSet<i64>,
    /// Accumulated `onLightUpdate` filters: chunk pack → [sky bits, block bits].
    filters: BTreeMap<i64, [BTreeSet<i32>; 2]>,
}

impl ProbeWorld {
    fn new(range: HeightRange) -> Self {
        Self {
            range,
            chunks: BTreeMap::new(),
            lit: BTreeSet::new(),
            filters: BTreeMap::new(),
        }
    }

    fn at(&self, pos: ChunkPos) -> Option<&Chunk> {
        self.chunks.get(&chunk_pack(pos.x, pos.z))
    }

    fn at_mut(&mut self, pos: ChunkPos) -> Option<&mut Chunk> {
        self.chunks.get_mut(&chunk_pack(pos.x, pos.z))
    }

    /// `LevelLightEngine.getMinLightSection` = `getMinSectionY - 1`.
    fn min_light_section(&self) -> i32 {
        self.range.min_light_section()
    }
}

impl LightWorld for ProbeWorld {
    fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> {
        self.at(pos)
    }

    fn chunk_mut(&mut self, pos: ChunkPos) -> Option<&mut Chunk> {
        self.at_mut(pos)
    }
}

/// `data.copy().getData()`: the 2048 wire bytes of a present layer.
fn data_bytes(data: &LightData) -> [u8; LAYER_BYTES] {
    let mut out = Vec::with_capacity(LAYER_BYTES);
    data.write_bytes(&mut out);
    let mut arr = [0u8; LAYER_BYTES];
    arr.copy_from_slice(&out);
    arr
}

/// The oracle's `layerPrint`: "-" absent, "e" `isEmpty()`, else FNV-1a-64 of
/// the wire bytes (full hex under `LIGHT_PARITY_VERBOSE`).
fn layer_print(data: Option<&LightData>, verbose: bool) -> String {
    let Some(data) = data else { return "-".to_string() };
    if data.is_empty() {
        return "e".to_string();
    }
    let bytes = data_bytes(data);
    if verbose {
        return bytes.iter().map(|b| format!("{b:02x}")).collect();
    }
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn hash_cell(h: &mut u64, v: i32) {
    *h ^= (v & 0xFF) as u64;
    *h = h.wrapping_mul(0x100000001b3);
}

/// Drain `take_dirty_light_sections` into the filters — `swapSectionMap`'s
/// per-run `onLightUpdate` calls (LayerLightSectionStorage).
fn run_and_drain(engine: &mut LevelLightEngine, world: &mut ProbeWorld) {
    engine.run_updates(world);
    let (min, count) = (
        world.min_light_section(),
        world.range.light_sections() as i32,
    );
    for dirty in engine.take_dirty_light_sections() {
        let pack = chunk_pack(sec_x(dirty.node), sec_z(dirty.node));
        let y = sec_y(dirty.node);
        if y < min || y >= min + count {
            continue;
        }
        // `Grid.onLightUpdate`: only lit, loaded chunks record a packet row.
        if !world.lit.contains(&pack) || !world.chunks.contains_key(&pack) {
            continue;
        }
        let f = world.filters.entry(pack).or_default();
        f[match dirty.layer {
            LightLayer::Sky => 0,
            LightLayer::Block => 1,
        }]
        .insert(y - min);
    }
}

/// `dumpAfterOp`: the `upd` packet rows for chunks with non-empty filters,
/// then `cells` and `dump` readers.
fn dump_after_op(engine: &LevelLightEngine, world: &mut ProbeWorld, op: &Value, verbose: bool, out: &mut String) {
    for (pack, f) in std::mem::take(&mut world.filters) {
        if f[0].is_empty() && f[1].is_empty() {
            continue;
        }
        let (cx, cz) = chunk_unpack(pack);
        let min = world.min_light_section();
        let row = |engine: &LevelLightEngine, world: &ProbeWorld, layer: LightLayer, bits: &BTreeSet<i32>| -> String {
            bits.iter()
                .map(|i| {
                    format!(
                        "{i}:{}",
                        layer_print(
                            engine.data_layer_data(world, layer, sec_node(cx, min + i, cz)),
                            verbose
                        )
                    )
                })
                .collect::<Vec<_>>()
                .join(";")
        };
        out.push_str(&format!(
            "upd {cx},{cz} s={} b={}\n",
            row(engine, world, LightLayer::Sky, &f[0]),
            row(engine, world, LightLayer::Block, &f[1])
        ));
    }

    // `cells`: FNV over `getLightValue` (block then sky) for every cell of
    // every light section of each listed chunk column.
    if let Some(cells) = op.get("cells").and_then(Value::as_array) {
        let mut h: u64 = 0xcbf29ce484222325;
        for e in cells {
            let a = e.as_array().unwrap();
            let (cx, cz) = (a[0].as_i64().unwrap() as i32, a[1].as_i64().unwrap() as i32);
            let min_s = world.min_light_section();
            let max_s = min_s + world.range.light_sections() as i32;
            for sy in min_s..max_s {
                let base = sy << 4;
                for i in 0..4096 {
                    let pos = BlockPos {
                        x: (cx << 4) + (i & 15),
                        y: base + ((i >> 8) & 15),
                        z: (cz << 4) + ((i >> 4) & 15),
                    };
                    hash_cell(&mut h, engine.block_light_at(world, pos));
                    hash_cell(&mut h, engine.sky_light_at(world, pos));
                }
            }
        }
        out.push_str(&format!("cells {h:016x}\n"));
    }

    if let Some(dump) = op.get("dump").and_then(Value::as_array) {
        for e in dump {
            let a = e.as_array().unwrap();
            let (sx, sy, sz) = (
                a[0].as_i64().unwrap() as i32,
                a[1].as_i64().unwrap() as i32,
                a[2].as_i64().unwrap() as i32,
            );
            let node = sec_node(sx, sy, sz);
            out.push_str(&format!(
                "dump s {sx},{sy},{sz} {}\n",
                layer_print(engine.data_layer_data(world, LightLayer::Sky, node), verbose)
            ));
            out.push_str(&format!(
                "dump b {sx},{sy},{sz} {}\n",
                layer_print(engine.data_layer_data(world, LightLayer::Block, node), verbose)
            ));
        }
    }
}

/// `chunk` — a fresh `ChunkAccess` whose sections are written directly
/// (generation-time writes; no light hooks, no `litHooks`).
fn apply_chunk(world: &mut ProbeWorld, op: &Value, facts: &Facts) -> Result<(), String> {
    let cp = ChunkPos {
        x: op["x"].as_i64().unwrap() as i32,
        z: op["z"].as_i64().unwrap() as i32,
    };
    let mut chunk = Chunk::new(cp, world.range);
    if let Some(fills) = op.get("fill").and_then(Value::as_array) {
        for e in fills {
            let f = e.as_array().unwrap();
            let v = |i: usize| f[i].as_i64().unwrap() as i32;
            let release = v(6) as u32;
            let state = facts
                .our_state(release)
                .ok_or_else(|| format!("missing {release}"))?;
            for y in v(1)..=v(4) {
                let Some(i) = chunk.section_index(y) else { continue };
                for x in v(0)..=v(3) {
                    for z in v(2)..=v(5) {
                        if state.is_air() && chunk.sections[i].is_none() {
                            continue; // writing air creates nothing either side
                        }
                        chunk
                            .ensure_section_mut(i)
                            .set_block(x as usize & 15, y as usize & 15, z as usize & 15, state);
                    }
                }
            }
        }
    }
    let pack = chunk_pack(cp.x, cp.z);
    world.chunks.insert(pack, chunk);
    world.lit.remove(&pack); // a replacement ProbeChunk starts unlit
    Ok(())
}

/// `init` — `ChunkAccess.initializeLightSources`, `SerializableChunkData`'s
/// light rows (retain + queueSectionData), `initializeLight` PRE/POST and
/// `lightChunk` collapsed for the synchronous probe (oracle `applyInit`,
/// ThreadedLevelLightEngine).
fn apply_init(engine: &mut LevelLightEngine, world: &mut ProbeWorld, op: &Value) -> Result<(), String> {
    let cp = ChunkPos {
        x: op["x"].as_i64().unwrap() as i32,
        z: op["z"].as_i64().unwrap() as i32,
    };
    let pack = chunk_pack(cp.x, cp.z);
    let lighted = op.get("lighted").and_then(Value::as_bool).unwrap_or(false);

    // `initializeLightSources` (ChunkAccess) = fillFrom.
    {
        let c = world.chunks.get(&pack).ok_or("init: no chunk")?;
        let sources = SkyLightSources::fill_from_new(c);
        world.chunks.get_mut(&pack).unwrap().sky_sources = sources;
    }

    // `SerializableChunkData.read` light rows (SerializableChunkData).
    if let Some(rows) = op.get("light").and_then(Value::as_object) {
        engine.retain_data(cp, true);
        for (key, pair) in rows {
            let sy: i32 = key.parse().map_err(|_| "init: bad light row".to_string())?;
            let arr = pair.as_array().unwrap();
            let sky = arr[0].as_str().unwrap_or("-");
            let block = arr[1].as_str().unwrap_or("-");
            if block != "-" {
                engine.queue_section_data(LightLayer::Block, sec_node(cp.x, sy, cp.z), Some(hex_layer(block)?));
            }
            if sky != "-" {
                engine.queue_section_data(LightLayer::Sky, sec_node(cp.x, sy, cp.z), Some(hex_layer(sky)?));
            }
        }
    }

    // initializeLight PRE_UPDATE (ThreadedLevelLightEngine):
    // updateSectionStatus for every non-all-air content section.
    {
        // Collect first: `update_section_status` borrows the world mutably.
        let c = world.chunks.get(&pack).unwrap();
        let marks: Vec<i32> = c
            .sections
            .iter()
            .enumerate()
            .filter(|(_, s)| s.as_ref().is_some_and(|s| !s.has_only_air()))
            .map(|(i, _)| c.range.min_section() + i as i32)
            .collect();
        for sy in marks {
            engine.update_section_status(world, BlockPos { x: cp.x << 4, y: sy << 4, z: cp.z << 4 }, false);
        }
    }
    run_and_drain(engine, world);
    // POST_UPDATE: setLightEnabled + retainData(false).
    engine.set_light_enabled(world, cp, lighted);
    engine.retain_data(cp, false);
    // lightChunk PRE: propagateLightSources when not stored-lit.
    if !lighted {
        engine.propagate_light_sources(world, cp);
    }
    run_and_drain(engine, world);
    world.lit.insert(pack);
    Ok(())
}

/// `LevelChunk.setBlockState`'s light half (LevelChunk).
/// Prints `set-skip` for the no-op paths the oracle prints.
fn apply_set(engine: &mut LevelLightEngine, world: &mut ProbeWorld, op: &Value, facts: &Facts, out: &mut String) -> Result<(), String> {
    let pos = BlockPos {
        x: op["x"].as_i64().unwrap() as i32,
        y: op["y"].as_i64().unwrap() as i32,
        z: op["z"].as_i64().unwrap() as i32,
    };
    let release = op["state"].as_i64().unwrap() as u32;
    let state = facts
        .our_state(release)
        .ok_or_else(|| format!("missing {release}"))?;
    let cp = ChunkPos { x: pos.x >> 4, z: pos.z >> 4 };
    let pack = chunk_pack(cp.x, cp.z);
    let Some(chunk) = world.chunks.get_mut(&pack) else {
        out.push_str("set-skip\n");
        return Ok(());
    };
    let Some(i) = chunk.section_index(pos.y) else {
        out.push_str("set-skip\n");
        return Ok(());
    };
    let was_empty = chunk.sections[i].as_ref().map_or(true, |s| s.has_only_air());
    if was_empty && state.is_air() {
        out.push_str("set-skip\n");
        return Ok(());
    }
    let Some(old) = chunk.set_block(pos, state) else {
        out.push_str("set-skip\n");
        return Ok(());
    };
    let is_empty = chunk.sections[i].as_ref().map_or(true, |s| s.has_only_air());
    if world.lit.contains(&pack) {
        if was_empty != is_empty {
            engine.update_section_status(world, pos, is_empty);
        }
        // `hasDifferentLightProperties` + skyLightSources.update + checkBlock
        // are all inside `on_block_change` (engine.rs on_block_change).
        engine.on_block_change(world, pos, old, state);
    }
    Ok(())
}

/// `updateChunkStatus` (ThreadedLevelLightEngine) +
/// removing the grid row, like `applyUnload`.
fn apply_unload(engine: &mut LevelLightEngine, world: &mut ProbeWorld, op: &Value) {
    let cp = ChunkPos {
        x: op["x"].as_i64().unwrap() as i32,
        z: op["z"].as_i64().unwrap() as i32,
    };
    engine.unload_chunk(world, cp);
    run_and_drain(engine, world);
    let pack = chunk_pack(cp.x, cp.z);
    world.chunks.remove(&pack);
    world.filters.remove(&pack);
    world.lit.remove(&pack);
}

/// `new DataLayer(byte[2048])` from the oracle's hex row.
fn hex_layer(hex: &str) -> Result<LightData, String> {
    if hex.len() != 2 * LAYER_BYTES {
        return Err(format!("light row: {hex} chars, want {}", 2 * LAYER_BYTES));
    }
    let mut data = Box::new([0u8; LAYER_BYTES]);
    for (i, b) in data.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map_err(|_| "light row: bad hex".to_string())?;
    }
    Ok(LightData::from_bytes(data))
}

fn run_case(case: &Value, facts: &Facts, out: &mut String) -> Result<(), String> {
    let min_y = case["min_y"].as_i64().unwrap() as i32;
    let height = case["height"].as_i64().unwrap() as usize;
    let sky = case["sky"].as_bool().unwrap();
    let range = HeightRange { min_y, height };
    let mut world = ProbeWorld::new(range);
    let mut engine = LevelLightEngine::new(true, sky);
    let verbose = std::env::var_os("LIGHT_PARITY_VERBOSE").is_some();

    for op in case["ops"].as_array().unwrap() {
        match op["op"].as_str().unwrap_or("") {
            "chunk" => apply_chunk(&mut world, op, facts)?,
            "init" => apply_init(&mut engine, &mut world, op)?,
            "set" => {
                apply_set(&mut engine, &mut world, op, facts, out)?;
                run_and_drain(&mut engine, &mut world);
            }
            "batch" => {
                for s in op["sets"].as_array().unwrap() {
                    apply_set(&mut engine, &mut world, s, facts, out)?;
                }
                run_and_drain(&mut engine, &mut world);
            }
            "unload" => apply_unload(&mut engine, &mut world, op),
            "run" => run_and_drain(&mut engine, &mut world),
            "check" => {
                let pos = BlockPos {
                    x: op["x"].as_i64().unwrap() as i32,
                    y: op["y"].as_i64().unwrap() as i32,
                    z: op["z"].as_i64().unwrap() as i32,
                };
                engine.check_block(pos);
                run_and_drain(&mut engine, &mut world);
            }
            "dump" => {}
            other => return Err(format!("op {other}")),
        }
        dump_after_op(&engine, &mut world, op, verbose, out);
    }
    Ok(())
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe light <resources dir> <cases.jsonl> <out.txt>");
        std::process::exit(2);
    }
    let facts = match Facts::load(&std::path::PathBuf::from(&args[2]).join("facts.json")) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("parity-probe: {e}");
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
        match serde_json::from_str::<Value>(line) {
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
