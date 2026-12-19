//! Verified archive bases. BCAR always contains the materialized result, so even
//! a later generator change or the loss of a datapack cannot change playback.
use super::*;
use beichen_replay::{ReplayMarker, arena_bits_per_entry, pose_flags};
use beichen_world::chunkgen::GenerateSpec;
use mc_world::chunk::BlockEntities;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

// Leave room for the chunk table, gzip overhead and allocator rounding. BCAR
// readers separately limit the unpacked u16 section arrays to 256 MiB.
const WIRE_BYTES: usize = 60 << 20;
const EXPANDED_BYTES: usize = 224 << 20;
const ENTITY_LIMIT: usize = 4096;
const RESERVED_PHASE_CHUNKS: usize = 1024;
// Generation touches a halo of neighbours. Keep one private driver at a time,
// never spawn a generation pool or retain a cache for the whole visited map.
const VERIFY_CHUNKS_PER_WORLD: usize = 8;
const SPARSE_LIMIT: usize = 32;
type Key = (u8, i32, i32);

struct WorldBase {
    name: String,
    dimension_type: i32,
    tick: u32,
    spec: Option<GenerateSpec>,
    initial: (i64, i64, i64, f32, f32),
    weather: Option<(u8, u8, i64)>,
}

#[derive(Default)]
pub struct TerrainCapture {
    worlds: FxHashMap<u8, WorldBase>,
    block_entities: FxHashMap<Key, BlockEntities>,
    entity_count: usize,
    entity_gap: bool,
    pub phase: Option<(u8, ReplayRegion)>,
    pub cursor: i32,
}

impl TerrainCapture {
    pub fn bind(&mut self, dim: u8, level: &crate::Level, tick: u32) {
        self.worlds.entry(dim).or_insert_with(|| WorldBase {
            name: level.dimension_name.clone(),
            dimension_type: level.dimension_type,
            tick,
            spec: level.world.generator.as_ref().map(|g| g.replay_spec().clone()),
            initial: (level.world.level_dat.game_time, level.world.level_dat.time_of_day,
                level.world.level_dat.end_clock_ticks, level.world.rain_level, level.world.thunder_level),
            weather: None,
        });
    }

    pub(super) fn chunk_limit(&self, dim: u8) -> usize {
        if self.worlds.is_empty() || self.phase.is_some_and(|(slot, _)| slot == dim) {
            MAX_LIVE_CHUNKS
        } else {
            MAX_LIVE_CHUNKS - RESERVED_PHASE_CHUNKS
        }
    }

    pub(super) fn entities(&mut self, key: Key, entities: &BlockEntities) {
        if self.worlds.is_empty() || entities.is_empty() { return; }
        if entities.len() > ENTITY_LIMIT - self.entity_count {
            self.entity_gap = true;
            return;
        }
        self.entity_count += entities.len();
        self.block_entities.insert(key, entities.clone());
    }

    pub fn environment(&mut self, dim: u8, level: &crate::Level, tick: u32, rec: &mut MatchRecorder) {
        let Some(base) = self.worlds.get_mut(&dim) else { return };
        let world = &level.world;
        let rain = (world.rain_level * 255.0).round() as u8;
        let thunder = (world.thunder_level * 255.0).round() as u8;
        let time = world.level_dat.time_of_day;
        let state = (rain, thunder, time.saturating_sub(i64::from(tick)));
        if base.weather != Some(state) || tick % 1200 == 0 {
            rec.push_marker(tick, "v8.environment".into(), json!({
                "dim": dim, "time": time, "age": world.level_dat.game_time,
                "rain": rain, "thunder": thunder, "end_time": world.level_dat.end_clock_ticks
            }).to_string());
            base.weather = Some(state);
        }
    }
}

fn marker(rows: &mut Vec<ReplayMarker>, tick: u32, kind: &str, data: Value) {
    rows.push(ReplayMarker { tick, kind: kind.into(), label: data.to_string() });
}

// Treat the earliest old value as authoritative even when the first change
// shares the capture tick. Coalescing preserves precisely that value.
fn rewind(voxels: &mut [u16; SECTION_VOXELS], changes: &[&BlockDelta]) {
    for d in changes.iter().rev() {
        let index = ((d.y as usize & 15) << 8) | ((d.z as usize & 15) << 4) | (d.x as usize & 15);
        voxels[index] = d.old_state;
    }
}

struct Budget { wire: usize, expanded: usize }

impl Budget {
    fn admit(&mut self, section: &ArenaSection) -> bool {
        let palette = section.palette.len();
        let wire = 3 + palette * 2 + arena_bits_per_entry(palette) as usize * (SECTION_VOXELS / 8);
        let expanded = size_of::<ArenaSection>() + (palette + section.indices.len()) * 2;
        if wire > self.wire || expanded > self.expanded { return false; }
        self.wire -= wire;
        self.expanded -= expanded;
        true
    }
}

fn section_hash(voxels: &[u16]) -> String {
    let mut hash = Sha256::new();
    for &state in voxels { hash.update(state.to_le_bytes()); }
    hex_sha256(&hash.finalize().into())
}

// Corrections are relative to the *hashed* generated section, never the seed
// alone. Dense mismatches use only the immutable BCAR copy.
fn proof(sy: i8, generated: &[u16], actual: &[u16]) -> Value {
    let mut edits = Vec::new();
    for (i, (&a, &b)) in generated.iter().zip(actual).enumerate() {
        if a != b {
            if edits.len() == SPARSE_LIMIT { return json!({"sy":sy,"full":true}); }
            edits.push([i as u16, b]);
        }
    }
    let hash = section_hash(generated);
    if edits.is_empty() { json!({"sy":sy,"sha256":hash}) }
    else { json!({"sy":sy,"base":hash,"edits":edits,"sha256":section_hash(actual)}) }
}

fn verify(base: &WorldBase, dim: u8, chunks: &[ArenaChunk], visits: &FxHashMap<Key, FxHashSet<i8>>,
    rows: &mut Vec<ReplayMarker>) {
    let Some(spec) = &base.spec else { return };
    if spec.flat.is_some() || !mc_worldgen::is_initialized()
        || !matches!(spec.deco_order, DecoOrder::ClaimOrWait)
        || spec.level_height <= 0 || spec.level_height > 4096
    { return; }
    let mut candidates = chunks.iter().filter(|c| c.dim == dim && !c.sections.is_empty()
        && visits.contains_key(&(dim, c.cx, c.cz)))
        .take(VERIFY_CHUNKS_PER_WORLD).peekable();
    if candidates.peek().is_none() { return; }
    let cache = Arc::new(GenCache::new_with(spec.seed, false, spec.deco_order));
    let mut driver = GenDriver::new(cache, spec.preset, spec.data.clone(), spec.level_min_y, spec.level_height)
        .with_old_chunks(spec.old_chunks.clone());
    driver.set_shape_updater(Some(Arc::new(HostShapeUpdater::new(
        beichen_world::worldgen_shape::preset_dimension(spec.preset), spec.seed,
    ))));
    for chunk in candidates {
        let result = driver.generate_with(ChunkPos::new(chunk.cx, chunk.cz), |proto, _, _| {
            let mut sections = Vec::new();
            for section in &chunk.sections {
                let i = i32::from(section.sy) - (spec.level_min_y >> 4);
                if !(0..spec.level_height / 16).contains(&i) { continue; }
                sections.push(proof(section.sy, &proto.sections.section(i as usize)[..], &section.to_voxels()));
            }
            sections
        });
        let Ok((sections, _)) = result else { continue };
        // Split large custom height ranges below the v7 string ceiling.
        for group in sections.chunks(32) {
            marker(rows, base.tick, "v8.section", json!({
                "dim":dim,"cx":chunk.cx,"cz":chunk.cz,"sections":group
            }));
        }
    }
}

fn world_info(dim: u8, base: &WorldBase, data_version: u32) -> Value {
    let config = base.spec.as_ref().map(|s| json!({
        "preset":s.preset,"min_y":s.level_min_y,"height":s.level_height,
        "flat":s.flat.is_some(),"packs":s.data.as_ref().is_some_and(|d| !d.is_vanilla()),
        "blend":s.old_chunks.is_some(),"ordered":!matches!(s.deco_order, DecoOrder::ClaimOrWait),
        "seed_hash":hex_sha256(&Sha256::digest(s.seed.to_le_bytes()).into())
    }));
    let build = env!("CARGO_PKG_VERSION");
    let fingerprint = Sha256::digest(format!("{build}:{data_version}:{}:{}", base.dimension_type, json!(config)));
    json!({"dim":dim,"world":base.name,"type":base.dimension_type,"start":base.tick,
        "age":base.initial.0,"time":base.initial.1,"end_time":base.initial.2,
        "rain":base.initial.3,"thunder":base.initial.4,
        "generator":config,"build":build,"fingerprint":hex_sha256(&fingerprint.into())})
}

pub fn build_verified(mc_data_version: u32, capture: &LiveWorldCapture, replay: &mut ReplayFile) -> ArenaSnapshot {
    // Never let a consumer fill missing archive sections with a different build's seed.
    replay.header.seeds = [0; 3];
    let mut rows = Vec::new();
    let mut visits: FxHashMap<Key, FxHashSet<i8>> = FxHashMap::default();
    let mut planes = FxHashMap::default();
    for p in &replay.poses {
        let dim = pose_flags::dim_of(p.flags);
        let key = (dim, (p.x.floor() as i32) >> 4, (p.z.floor() as i32) >> 4);
        if capture.chunks.contains_key(&key) {
            visits.entry(key).or_default().insert(((p.y.floor() as i32) >> 4) as i8);
        }
        if let Some(from) = planes.insert(p.slot, dim) && from != dim && rows.len() < 8192 {
            marker(&mut rows, p.tick, "v8.transition", json!({"slot":p.slot,"from":from,"dim":dim}));
        }
    }
    let mut changes: FxHashMap<(Key, i8), Vec<&BlockDelta>> = FxHashMap::default();
    for d in &replay.deltas {
        let key = (d.dim, d.x >> 4, d.z >> 4);
        if let Some(chunk) = capture.chunks.get(&key) && let Ok(sy) = i8::try_from(d.y >> 4) {
            visits.entry(key).or_default().insert(sy);
            if d.tick <= chunk.captured_at_tick { changes.entry((key, sy)).or_default().push(d); }
        }
    }
    let terrain = &capture.terrain;
    let mut keys: Vec<_> = capture.chunks.keys().copied().collect();
    keys.sort_unstable();
    let mut chunks = Vec::with_capacity(keys.len());
    let mut work = Vec::new();
    let mut omitted = 0usize;
    let mut biome_bytes = 2 << 20;
    let mut biome_gap = false;
    for (n, &key) in keys.iter().enumerate() {
        let ch = &capture.chunks[&key];
        let mut biomes = [0; 16];
        let surface = ch.sections.iter().rposition(|s| s.as_ref().is_some_and(|sec| !sec.has_only_air()));
        if let Some(sec) = surface.and_then(|i| ch.sections[i].as_ref())
            .or_else(|| ch.sections.iter().flatten().next()) {
            for (i, biome) in biomes.iter_mut().enumerate() {
                *biome = sec.biomes.get((i % 4) * 4, 0, (i / 4) * 4);
            }
        }
        chunks.push(ArenaChunk { dim:key.0, cx:key.1, cz:key.2, biomes_4x4:biomes, sections:Vec::new() });
        // BCAR has a single surface grid. Preserve different underground quart
        // grids at visited heights, including empty cave sections.
        if let Some(heights) = visits.get(&key) {
            for (i, sec) in ch.sections.iter().enumerate() {
                let Ok(sy) = i8::try_from((ch.min_y >> 4) + i as i32) else { continue };
                let Some(sec) = sec.as_ref().filter(|_| heights.contains(&sy)) else { continue };
                if biome_bytes < 512 { biome_gap = true; break; }
                let grid: [u16; 64] = std::array::from_fn(|j| {
                    sec.biomes.get((j & 3) * 4, (j >> 4) * 4, ((j >> 2) & 3) * 4)
                });
                if grid.chunks_exact(16).all(|layer| layer == biomes) { continue; }
                let label = json!({"dim":key.0,"cx":key.1,"cz":key.2,"sy":sy,"yzx":&grid[..]}).to_string();
                biome_bytes -= label.len();
                rows.push(ReplayMarker { tick: ch.captured_at_tick, kind:"v8.biomes".into(), label });
            }
        }
        if let Some(entities) = terrain.block_entities.get(&key) {
            // Deliberately omit payloads (chest inventories, commands, sign text, etc.).
            for (pos, tag) in entities.as_slice() {
                if let Some(id) = tag.get_str("id").filter(|s| s.len() <= 128) {
                    marker(&mut rows, ch.captured_at_tick, "v8.block_entity", json!({
                        "dim":ch.dim,"x":pos.x,"y":pos.y,"z":pos.z,"id":id
                    }));
                }
            }
        }
        let in_phase = terrain.phase.is_some_and(|(slot, r)| slot == ch.dim
            && (r.min_x >> 4..=r.max_x >> 4).contains(&ch.cx)
            && (r.min_z >> 4..=r.max_z >> 4).contains(&ch.cz));
        for (i, section) in ch.sections.iter().enumerate() {
            let Ok(sy) = i8::try_from((ch.min_y >> 4) + i as i32) else { omitted += 1; continue };
            if section.as_ref().is_none_or(|s| s.has_only_air()) && !changes.contains_key(&(key, sy)) { continue; }
            let priority = if visits.get(&key).is_some_and(|s| s.contains(&sy)) { 0 }
                else if in_phase || surface == Some(i) { 1 }
                else if visits.get(&key).is_some_and(|s| s.contains(&sy.saturating_add(1)) || s.contains(&sy.saturating_sub(1))) { 2 }
                else { 3 };
            work.push((priority, n, sy, i));
        }
    }
    work.sort_unstable();
    let mut budget = Budget { wire: WIRE_BYTES, expanded: EXPANDED_BYTES };
    let mut voxels = [0; SECTION_VOXELS];
    for (_, n, sy, i) in work {
        let key = keys[n];
        let sec = capture.chunks[&key].sections[i].as_deref();
        let pre = changes.get(&(key, sy));
        let uniform = sec.and_then(|s| s.states.single_value());
        let section = if let Some(raw) = uniform && pre.is_none() {
            Some(ArenaSection { sy, palette: vec![raw], indices: Vec::new() })
        } else {
            // Reserve room for uniform sections even when there is no space
            // left for another expanded index array.
            if pre.is_none() && (budget.expanded < SECTION_VOXELS * 2 || budget.wire < SECTION_VOXELS / 8) {
                omitted += 1;
                continue;
            }
            if let Some(raw) = uniform {
                voxels.fill(raw);
            } else if let Some(sec) = sec {
                for (j, v) in voxels.iter_mut().enumerate() { *v = sec.get_block_index(j).0; }
            } else {
                voxels.fill(0);
            }
            if let Some(pre) = pre { rewind(&mut voxels, pre); }
            ArenaSection::from_voxels(sy, &voxels)
        };
        if let Some(section) = section {
            if budget.admit(&section) { chunks[n].sections.push(section); }
            else { omitted += 1; }
        }
    }
    for chunk in &mut chunks { chunk.sections.sort_unstable_by_key(|s| s.sy); }
    let mut worlds = Vec::new();
    for dim in 0..=dimension::LOBBY {
        if let Some(base) = terrain.worlds.get(&dim) {
            worlds.push(world_info(dim, base, mc_data_version));
            verify(base, dim, &chunks, &visits, &mut rows);
        }
    }
    marker(&mut rows, 0, "v8.terrain", json!({"worlds":worlds,"base":"bcar",
        "omitted_sections":omitted,"chunk_limit":capture.overflowed,"entity_limit":terrain.entity_gap,
        "biome_limit":biome_gap}));
    if omitted != 0 || capture.overflowed || terrain.entity_gap {
        tracing::warn!(omitted, chunk_limit=capture.overflowed, entity_limit=terrain.entity_gap, "replay terrain budget reached");
    }
    let available = 1_048_576usize.saturating_sub(replay.markers.len());
    replay.markers.extend(rows.into_iter().rev().take(available).rev());
    replay.markers.sort_by_key(|m| m.tick);
    ArenaSnapshot {
        mc_data_version, origin_x:0, origin_z:0,
        min_cx:keys.iter().map(|k| k.1).min().unwrap_or(0), max_cx:keys.iter().map(|k| k.1).max().unwrap_or(0),
        min_cz:keys.iter().map(|k| k.2).min().unwrap_or(0), max_cz:keys.iter().map(|k| k.2).max().unwrap_or(0), chunks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewind_negative_boundary_and_repeated_changes_into_air() {
        let first = BlockDelta { tick:1, dim:3, x:-16, y:-1, z:-17, old_state:17, new_state:7 };
        let second = BlockDelta { tick:2, old_state:7, new_state:0, ..first };
        let mut voxels = [0; SECTION_VOXELS];
        rewind(&mut voxels, &[&first, &second]);
        assert_eq!(voxels[0xff0], 17);
        assert_eq!(voxels[0xff1], 0);
    }

    #[test]
    fn sparse_edits_have_a_verifiable_base_and_dense_edits_fall_back() {
        let base = [1; SECTION_VOXELS];
        let mut actual = base;
        actual[4095] = 0;
        let p = proof(-1, &base, &actual);
        assert_eq!(p["base"], proof(-1, &base, &base)["sha256"]);
        assert_eq!(p["edits"], json!([[4095,0]]));
        assert_ne!(p["sha256"], p["base"]);
        actual[..SPARSE_LIMIT].fill(3);
        assert_eq!(proof(-1, &base, &actual)["full"], true);
    }

    #[test]
    fn unavailable_generator_rewinds_two_worlds_at_identical_coordinates() {
        let region = ReplayRegion { min_x:-16, max_x:15, min_z:-16, max_z:15, min_y:-16, max_y:-1 };
        let mut recorder = MatchRecorder::new_normalized(0, 1, "terrain".into(), "test".into(),
            0, region, 0, 0, "{}".into());
        recorder.set_seeds([7, 8, 9]);
        let mut capture = LiveWorldCapture::default();
        let mut deltas = Vec::new();
        for dim in [dimension::OVERWORLD, dimension::LOBBY] {
            capture.chunks.insert((dim, -1, 0), CapturedLiveChunk {
                dim, cx:-1, cz:0, min_y:-16, captured_at_tick:9, sections:vec![None],
            });
            deltas.push(BlockDelta { tick:9, dim, x:-1, y:-16, z:0, old_state:11 + u16::from(dim), new_state:0 });
        }
        // A later placement must not be baked into the world baseline.
        deltas.push(BlockDelta { tick:12, dim:3, x:-2, y:-16, z:0, old_state:0, new_state:1 });
        let mut replay = recorder.finalize(deltas, 20, false);
        let arena = build_verified(1, &capture, &mut replay);
        let decoded = ArenaSnapshot::decode_raw(&arena.encode_raw()).unwrap();
        assert_eq!(decoded.chunks[0].sections[0].to_voxels()[15], 11);
        assert_eq!(decoded.chunks[1].dim, dimension::LOBBY);
        assert_eq!(decoded.chunks[1].sections[0].to_voxels()[15], 14);
        assert_eq!(decoded.chunks[1].sections[0].to_voxels()[14], 0);
        assert_eq!(replay.header.seeds, [0; 3]);
    }
    #[test]
    fn tiny_wire_section_cannot_exhaust_expanded_budget() {
        let mut budget = Budget { wire: 1024, expanded: 1024 };
        let mut voxels = [1; SECTION_VOXELS];
        voxels[0] = 2;
        assert!(!budget.admit(&ArenaSection::from_voxels(0, &voxels).unwrap()));
        assert!(budget.admit(&ArenaSection::from_voxels(0, &[1; SECTION_VOXELS]).unwrap()));
    }
}
