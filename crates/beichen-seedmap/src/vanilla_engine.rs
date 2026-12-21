//! BeichenBiomes uses the same unsalted seed and Overworld generator as the server.
//! The fast 2D layers show climate and estimated relief. The 3D view meshes actual
//! decorated blocks, not extrusions of the 2D relief map.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Instant;

use crate::SEA_LEVEL;
use crate::biome::{ALL_BIOMES, BiomeCategory, BiomeId, TOTAL_BIOME_COUNT};
use crate::render::{MapLayer, MapRenderConfig, RenderImage};
pub use crate::scene::{SceneStats, VoxelScene};
use crate::search::{
    BiomeCountEntry, FilterCondition, SearchProgress, SearchStats, SeedFilter, SeedMatch,
    SeedMetrics,
};
use crate::structures::{StructureKind, StructureMask, StructurePlacement};
use crate::voxel3d::{Render3DConfig, rasterize_chunk_meshes_3d};
use mc_worldgen::biome_source::{BiomeSource, MultiNoiseBiomeSource};
use mc_worldgen::climate::{Sampler, TargetPoint, find_spawn_position};
use mc_worldgen::random_state::RandomState;
use mc_worldgen::structure::check::can_create_structure;
use mc_worldgen::structure::column::NoiseChunkGenerator;
use mc_worldgen::structure::placement::StructurePlacement as McPlacement;
use mc_worldgen::structure::set::StructureState;
use mc_worldgen::worldgen_data::WorldgenData;
use mc_worldgen::{WorldgenConfig, WorldgenProfile};
use rayon::prelude::*;

// ---------------------------------------------------------------------------
// Runtime `vanilla-data` discovery & process-wide initialization (EULA-clean)
// ---------------------------------------------------------------------------

fn candidate_data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(env_dir) = std::env::var("BEICHEN_DATA_DIR") {
        let p = PathBuf::from(env_dir.trim());
        if !p.as_os_str().is_empty() {
            dirs.push(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.join("vanilla-data"));
            dirs.push(parent.join("../vanilla-data"));
            dirs.push(parent.join("../beichenmc/vanilla-data"));
            dirs.push(parent.join("../../beichenmc/vanilla-data"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("vanilla-data"));
        dirs.push(cwd.join("beichenmc/vanilla-data"));
        dirs.push(cwd.join("../vanilla-data"));
        dirs.push(cwd.join("../beichenmc/vanilla-data"));
        dirs.push(cwd.join("../../beichenmc/vanilla-data"));
    }
    #[cfg(target_os = "windows")]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        dirs.push(
            PathBuf::from(local)
                .join("BeichenBiomes")
                .join("vanilla-data"),
        );
    }
    #[cfg(not(target_os = "windows"))]
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/BeichenBiomes/vanilla-data"));
    }
    dirs
}

fn looks_like_vanilla_data(dir: &Path) -> bool {
    dir.join("worldgen").is_dir() && dir.join("data/blocks.json").is_file()
}

/// Locate and initialize runtime `vanilla-data/` (`mc-data` + `mc-worldgen`) once.
pub fn init_vanilla_data() -> Result<Arc<WorldgenData>, String> {
    static INIT_VANILLA: LazyLock<Result<Arc<WorldgenData>, String>> = LazyLock::new(|| {
        let found = candidate_data_dirs()
            .into_iter()
            .find(|d| looks_like_vanilla_data(d));
        let Some(dir) = found else {
            return Err(
                "vanilla-data directory not found. Set BEICHEN_DATA_DIR or extract vanilla-data \
                     via `beichen-vanilla-extract extract --accept-eula --out ./vanilla-data`."
                    .to_string(),
            );
        };
        mc_data::init(&dir).map_err(|e| format!("mc-data ({}): {e}", dir.display()))?;
        mc_worldgen::init_from_dir(&dir.join("worldgen"))
            .map_err(|e| format!("mc-worldgen ({}): {e}", dir.display()))?;
        Ok(Arc::new(WorldgenData::vanilla()))
    });
    INIT_VANILLA.clone()
}

/// O(1) mapping from `mc-data` synced biome ID (`u16`) -> BeichenBiomes [`BiomeId`].
#[inline]
pub fn mc_biome_to_seedmap(mc_id: u16) -> BiomeId {
    static LUT: LazyLock<Vec<Option<BiomeId>>> = LazyLock::new(|| {
        mc_data::synced::ALL
            .iter()
            .find(|r| r.name == "minecraft:worldgen/biome")
            .expect("synced biome registry")
            .entries
            .iter()
            .map(|name| BiomeId::from_name(name))
            .collect()
    });
    LUT[mc_id as usize].expect("unmapped Overworld biome")
}

// ---------------------------------------------------------------------------
// 2D Real Vanilla Map, Structure Oracle, Metrics & Cubiomes-Style Seed Finder
// ---------------------------------------------------------------------------

/// Reuse the Overworld preset per map worker. A standalone point (including
/// every map cell) uses a cold query so scheduling cannot change a tie.
fn with_overworld_biome_source<R>(f: impl FnOnce(&MultiNoiseBiomeSource) -> R) -> R {
    thread_local! {
        static SOURCE: MultiNoiseBiomeSource = match BiomeSource::from_preset("overworld") {
            BiomeSource::MultiNoise(source) => source,
            BiomeSource::TheEnd(_) => unreachable!("Overworld uses multi-noise"),
        };
    }
    SOURCE.with(f)
}

fn surface_id(source: &MultiNoiseBiomeSource, target: TargetPoint) -> u16 {
    source
        .parameters()
        .find_value_cold(TargetPoint { depth: 0, ..target })
}

fn sample_surface(
    source: &MultiNoiseBiomeSource,
    sampler: &Sampler,
    probes: &[(i32, i32)],
    biomes: &mut [u16],
    targets: &mut [TargetPoint],
) {
    for (points, out) in probes.chunks(16).zip(targets.chunks_mut(16)) {
        sampler.sample_segment(16, points, out);
    }
    for (id, &target) in biomes.iter_mut().zip(targets.iter()) {
        *id = surface_id(source, target);
    }
}

fn pin_height(rs: &RandomState, x: i32, z: i32) -> i32 {
    let point = mc_worldgen::density::FunctionContext::new(x & !3, 0, z & !3);
    (rs.router_field("chunk_surface_level")
        .compute_volume_with(point, None)
        .floor() as i32)
        .max(SEA_LEVEL)
}

/// Instant single-column probe returned for hover tooltips & 3D camera grounding.
#[derive(Clone, Copy, Debug)]
pub struct VanillaColumnInfo {
    pub biome: BiomeId,
    pub surface_y: i32,
    pub continentalness: f32,
    pub temperature: f32,
    pub humidity: f32,
}

/// Screen coordinates are monotone. Keep the exact original block rounding,
/// but evaluate a repeated coordinate only once, including at negative X/Z.
struct MapAxis {
    quarts: Vec<i32>,
    pixel: Vec<usize>,
}

impl MapAxis {
    fn new(origin: f32, scale: f32, pixels: usize) -> Self {
        let mut quarts =
            Vec::with_capacity(pixels.min((pixels as f32 * scale * 0.25) as usize + 2));
        let mut pixel = Vec::with_capacity(pixels);
        for i in 0..pixels {
            let q = (origin + (i as f32 + 0.5) * scale).floor() as i32 >> 2;
            if quarts.last() != Some(&q) {
                quarts.push(q);
            }
            pixel.push(quarts.len() - 1);
        }
        Self { quarts, pixel }
    }
}

#[derive(Clone, Copy, Default)]
struct MapCell {
    rgb: [u8; 3],
    water: bool,
    height: f32,
}

impl MapCell {
    fn sample(
        layer: MapLayer,
        seed: i64,
        point: (i32, i32),
        source: &MultiNoiseBiomeSource,
        t: TargetPoint,
    ) -> Self {
        let mut cell = Self::default();
        cell.rgb = match layer {
            MapLayer::Continentalness => color_continentalness(t.continentalness as f32 / 10_000.0),
            MapLayer::Temperature => color_temperature(t.temperature as f32 / 10_000.0),
            MapLayer::Humidity => color_humidity(t.humidity as f32 / 10_000.0),
            MapLayer::Heightmap => color_heightmap(depth_to_surface_y(t.depth)),
            MapLayer::FlatBiomes | MapLayer::ShadedBiomes | MapLayer::SlimeChunks => {
                let biome = mc_biome_to_seedmap(surface_id(source, t));
                let base = biome.color_rgb();
                if layer == MapLayer::ShadedBiomes {
                    cell.height = depth_to_surface_y(t.depth);
                    cell.water = biome.is_water();
                }
                if layer != MapLayer::SlimeChunks {
                    base
                } else if is_vanilla_slime_chunk(seed, point.0 >> 2, point.1 >> 2) {
                    std::array::from_fn(|i| {
                        ((u16::from(base[i]) * 4 + [90, 240, 80][i] * 6) / 10) as u8
                    })
                } else {
                    base.map(|c| (u16::from(c) * 7 / 10) as u8)
                }
            }
        };
        cell
    }

    fn shaded(self, left: f32, north: f32, gain: f32) -> [u8; 3] {
        let h = self.height;
        let slope = ((h - left) + (h - north)) * gain;
        let elevation = if self.water {
            ((h - 62.0) * 0.008).clamp(-0.22, 0.06)
        } else {
            ((h - 66.0) * 0.0028).clamp(-0.08, 0.22)
        };
        let shade = (1.0 + slope + elevation).clamp(0.66, 1.34);
        self.rgb
            .map(|c| (f32::from(c) * shade).clamp(0.0, 255.0) as u8)
    }
}

/// Immutable Overworld identity plus lazily compiled map probes.
pub struct VanillaWorldHandle {
    /// Public/display world seed (before optional decoupled `config.seed_salt`).
    pub seed: i64,
    /// Active generation profile (`Vanilla` exact default vs `Turbo` experimental) + decoupled salt.
    pub config: WorldgenConfig,
    /// Effective generation seed (`config.effective_seed(seed)`). Equal to `seed` when unsalted.
    pub effective_seed: i64,
    pub data: Arc<WorldgenData>,
    pub settings_id: String,
    climate_sampler: OnceLock<Sampler>,
    probe_state: OnceLock<Mutex<(NoiseChunkGenerator, RandomState, Sampler)>>,
    structure_state: OnceLock<Arc<StructureState>>,
    cached_spawn: OnceLock<(i32, i32, i32)>,
}

impl VanillaWorldHandle {
    /// Open an unsalted Exact Vanilla 26.4 Overworld handle.
    pub fn new(seed: i64) -> Result<Arc<Self>, String> {
        Self::new_with_config(seed, WorldgenConfig::vanilla())
    }

    /// Open an Overworld handle with explicit profile (`Vanilla` or `Turbo`) and decoupled `seed_salt`.
    pub fn new_with_config(seed: i64, config: WorldgenConfig) -> Result<Arc<Self>, String> {
        let data = init_vanilla_data()?;
        let settings_id = data.settings_for_preset("overworld");
        let effective_seed = config.effective_seed(seed);
        Ok(Arc::new(Self {
            seed,
            config,
            effective_seed,
            data,
            settings_id,
            climate_sampler: OnceLock::new(),
            probe_state: OnceLock::new(),
            structure_state: OnceLock::new(),
            cached_spawn: OnceLock::new(),
        }))
    }

    /// Compile only the six climate fields for the map.
    pub fn climate_sampler(&self) -> &Sampler {
        self.climate_sampler.get_or_init(|| {
            RandomState::from_data_with_profile(
                &self.data,
                &self.settings_id,
                self.effective_seed,
                self.config.profile,
            )
            .climate_sampler()
        })
    }

    /// Machine-readable generator ID (`"minecraft:normal"` or `"beichen:turbo_experimental"`).
    pub fn generator_id(&self) -> &'static str {
        self.config.profile.generator_id()
    }

    /// Human-readable badge label distinguishing Exact Vanilla from Experimental Turbo and salt state.
    pub fn generator_label(&self) -> &'static str {
        match (self.config.profile, self.config.is_salted()) {
            (WorldgenProfile::Vanilla, false) => "Vanilla 26.4 · Exact",
            (WorldgenProfile::Vanilla, true) => "Vanilla 26.4 · Exact (Salted)",
            (WorldgenProfile::Turbo, false) => "Turbo · Experimental",
            (WorldgenProfile::Turbo, true) => "Turbo · Experimental (Salted)",
        }
    }

    fn make_worker_state(&self) -> (NoiseChunkGenerator, RandomState, Sampler) {
        let generator = NoiseChunkGenerator::from_data(&self.data, "overworld");
        let rs = RandomState::from_data_with_profile(
            &self.data,
            &self.settings_id,
            self.effective_seed,
            self.config.profile,
        );
        let sampler = Sampler::from_router(rs.router());
        (generator, rs, sampler)
    }

    fn probe(&self) -> &Mutex<(NoiseChunkGenerator, RandomState, Sampler)> {
        self.probe_state
            .get_or_init(|| Mutex::new(self.make_worker_state()))
    }

    /// Compute the stronghold rings once per seed, not once per map layer,
    /// export, or new streaming window. The ring scan needs its own cold cursor.
    pub(crate) fn structure_state(&self) -> &Arc<StructureState> {
        self.structure_state.get_or_init(|| {
            let source = BiomeSource::from_data(&self.data, "overworld");
            let registry = self.data.structure_registry();
            let mut st = StructureState::create_for_normal_with(
                Some(&self.data),
                &registry.sets,
                &|id| registry.structure_biomes(id),
                &source,
                self.effective_seed,
            );
            st.ensure_structures_generated(&source, self.climate_sampler());
            Arc::new(st)
        })
    }

    /// Sample a climate column and the corresponding estimated spline height.
    pub fn sample_column(&self, bx: i32, bz: i32) -> VanillaColumnInfo {
        let sampler = self.climate_sampler();
        let qx = bx >> 2;
        let qz = bz >> 2;
        let tp = sampler.sample(qx, 16, qz);
        let surface_y = depth_to_surface_y(tp.depth).round() as i32;
        let mc_b = with_overworld_biome_source(|bs| surface_id(bs, tp));
        VanillaColumnInfo {
            biome: mc_biome_to_seedmap(mc_b),
            surface_y,
            continentalness: tp.continentalness as f32 / 10_000.0,
            temperature: tp.temperature as f32 / 10_000.0,
            humidity: tp.humidity as f32 / 10_000.0,
        }
    }

    /// Overworld noise biome at a physical block position, not the 2D
    /// depth-zero projection. A quart covers four blocks on each axis.
    pub fn biome_at(&self, x: i32, y: i32, z: i32) -> BiomeId {
        let target = self
            .climate_sampler()
            .sample(x >> 2, y.clamp(-64, 319) >> 2, z >> 2);
        with_overworld_biome_source(|bs| {
            mc_biome_to_seedmap(bs.parameters().find_value_cold(target))
        })
    }

    /// Real Mojang `Climate.SpawnFinder` spawn point (`(x, surface_y, z)`).
    pub fn find_spawn_point(&self) -> (i32, i32, i32) {
        *self.cached_spawn.get_or_init(|| {
            let sampler = self.climate_sampler();
            let rs = RandomState::from_data_with_profile(
                &self.data,
                &self.settings_id,
                self.effective_seed,
                self.config.profile,
            );
            let (sx, sz) = find_spawn_position(&rs.spawn_target(), sampler);
            let tp = sampler.sample(sx >> 2, 16, sz >> 2);
            let sy = (depth_to_surface_y(tp.depth).round() as i32).max(SEA_LEVEL);
            (sx, sy, sz)
        })
    }

    /// Map pins from structure-set placement and `can_create_structure`.
    /// Pin Y is the preliminary surface, not a generated structure piece's height.
    pub fn structures_in_rect(
        &self,
        min_x: i32,
        min_z: i32,
        max_x: i32,
        max_z: i32,
        mask: StructureMask,
    ) -> Vec<StructurePlacement> {
        if mask.0 == 0 || min_x > max_x || min_z > max_z {
            return Vec::new();
        }
        let min_cx = min_x.div_euclid(16);
        let max_cx = max_x.div_euclid(16);
        let min_cz = min_z.div_euclid(16);
        let max_cz = max_z.div_euclid(16);

        let mut guard = self.probe().lock().unwrap();
        let (generator, rs, sampler) = &mut *guard;
        let registry = self.data.structure_registry();
        let mut out = Vec::new();

        for set in &registry.sets {
            let Some(kind) = structure_set_to_kind(&set.id) else {
                continue;
            };
            if !mask.contains(kind) {
                continue;
            }
            match &set.placement {
                McPlacement::RandomSpread(rs_place) => {
                    let sp = rs_place.spacing.max(1);
                    let gx0 = min_cx.div_euclid(sp);
                    let gx1 = max_cx.div_euclid(sp);
                    let gz0 = min_cz.div_euclid(sp);
                    let gz1 = max_cz.div_euclid(sp);
                    for gz in gz0..=gz1 {
                        for gx in gx0..=gx1 {
                            let cpos = rs_place.potential_chunk_in_grid(self.effective_seed, gx, gz);
                            if cpos.x < min_cx
                                || cpos.x > max_cx
                                || cpos.z < min_cz
                                || cpos.z > max_cz
                            {
                                continue;
                            }
                            if !set.placement.apply_additional_chunk_restrictions(
                                cpos.x,
                                cpos.z,
                                self.effective_seed,
                            ) {
                                continue;
                            }
                            // Verify at least one structure entry in this set passes real biome/terrain checks!
                            let mut valid = false;
                            for entry in &set.structures {
                                if can_create_structure(
                                    registry,
                                    generator,
                                    rs,
                                    sampler,
                                    self.effective_seed,
                                    cpos,
                                    &entry.structure,
                                ) {
                                    valid = true;
                                    break;
                                }
                            }
                            if valid {
                                let lp = set.placement.get_locate_pos(cpos);
                                let qx = lp.x >> 2;
                                let qz = lp.z >> 2;
                                let mc_b =
                                    generator.biome_source.get_noise_biome(qx, 16, qz, sampler);
                                let sy = pin_height(rs, lp.x, lp.z);
                                let inst = (self.effective_seed as u64)
                                    ^ ((cpos.x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
                                    ^ ((cpos.z as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9));
                                out.push(StructurePlacement {
                                    kind,
                                    x: lp.x,
                                    y: sy,
                                    z: lp.z,
                                    chunk_x: cpos.x,
                                    chunk_z: cpos.z,
                                    biome: mc_biome_to_seedmap(mc_b),
                                    instance_seed: inst,
                                });
                            }
                        }
                    }
                }
                McPlacement::ConcentricRings(_) => {
                    if kind == StructureKind::Stronghold {
                        let st = self.structure_state();
                        if let Some(positions) = st.ring_positions.get(&set.id) {
                            for &cpos in positions {
                                if cpos.x >= min_cx
                                    && cpos.x <= max_cx
                                    && cpos.z >= min_cz
                                    && cpos.z <= max_cz
                                {
                                    let lp = set.placement.get_locate_pos(cpos);
                                    let mc_b = generator.biome_source.get_noise_biome(
                                        lp.x >> 2,
                                        16,
                                        lp.z >> 2,
                                        sampler,
                                    );
                                    let sy = pin_height(rs, lp.x, lp.z);
                                    let inst = (self.effective_seed as u64)
                                        ^ ((cpos.x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
                                        ^ ((cpos.z as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9));
                                    out.push(StructurePlacement {
                                        kind,
                                        x: lp.x,
                                        y: sy,
                                        z: lp.z,
                                        chunk_x: cpos.x,
                                        chunk_z: cpos.z,
                                        biome: mc_biome_to_seedmap(mc_b),
                                        instance_seed: inst,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        out
    }

    /// Project climate onto the surface-biome plane. The 2D relief layer is
    /// an estimate from depth, not a readback of the generated heightmap.
    pub fn render_map(&self, cfg: &MapRenderConfig) -> RenderImage {
        let w = cfg.width.max(1);
        let h = cfg.height.max(1);
        let bpp = cfg.blocks_per_pixel.max(0.05);
        let origin_x = cfg.center_x - (w as f32 * 0.5) * bpp;
        let origin_z = cfg.center_z - (h as f32 * 0.5) * bpp;

        let xs = MapAxis::new(origin_x, bpp, w);
        let zs = MapAxis::new(origin_z, bpp, h);
        let stride = xs.quarts.len();
        let sampler = self.climate_sampler();
        let mut grid = vec![MapCell::default(); stride * zs.quarts.len()];
        grid.par_chunks_mut(stride)
            .zip(&zs.quarts)
            .for_each(|(row, &qz)| {
                let mut points = [(0, 0); 16];
                let mut values = [TargetPoint::target(0., 0., 0., 0., 0., 0.); 16];
                with_overworld_biome_source(|source| {
                    for (qx, cells) in xs.quarts.chunks(16).zip(row.chunks_mut(16)) {
                        for (probe, &x) in points.iter_mut().zip(qx) {
                            *probe = (x, qz);
                        }
                        sampler.sample_segment(16, &points[..qx.len()], &mut values[..qx.len()]);
                        for (i, cell) in cells.iter_mut().enumerate() {
                            *cell = MapCell::sample(
                                cfg.layer,
                                self.effective_seed,
                                points[i],
                                source,
                                values[i],
                            );
                        }
                    }
                });
            });

        // Gradients are between adjacent pixels, not adjacent quarts. Only
        // the first pixel of a repeated run sees a change in that direction.
        let gain = (0.042 / bpp.sqrt().clamp(0.75, 2.5)).clamp(0.015, 0.048);
        let mut rgba = vec![255; w * h * 4];
        rgba.par_chunks_mut(w * 4)
            .enumerate()
            .for_each(|(py, row)| {
                let here = zs.pixel[py] * stride;
                let north = zs.pixel[py.saturating_sub(1)] * stride;
                let mut left = grid[here].height;
                for (pixel, &x) in row.chunks_exact_mut(4).zip(&xs.pixel) {
                    let cell = grid[here + x];
                    let rgb = if cfg.layer == MapLayer::ShadedBiomes {
                        cell.shaded(left, grid[north + x].height, gain)
                    } else {
                        cell.rgb
                    };
                    pixel[..3].copy_from_slice(&rgb);
                    left = cell.height;
                }
            });
        let mut img = RenderImage {
            width: w,
            height: h,
            rgba,
        };
        draw_2d_overlays(self, &mut img, cfg, origin_x, origin_z, bpp);
        img
    }

    /// Full Cubiomes-style metrics evaluation within `[-radius..=+radius]`.
    pub fn evaluate_metrics(&self, radius: i32, step: i32) -> SeedMetrics {
        let step = step.max(16);
        let side = ((2 * radius) / step + 1).max(1) as usize;
        let total = side * side;
        let mut probes = Vec::with_capacity(total);
        for iz in 0..side {
            let bz = -radius + iz as i32 * step;
            let qz = bz >> 2;
            for ix in 0..side {
                let bx = -radius + ix as i32 * step;
                probes.push((bx >> 2, qz));
            }
        }
        let sampler = self.climate_sampler();
        let zero_tp = mc_worldgen::climate::TargetPoint {
            temperature: 0,
            humidity: 0,
            continentalness: 0,
            erosion: 0,
            depth: 0,
            weirdness: 0,
        };
        let mut mc_biomes = vec![0u16; total];
        let mut targets = vec![zero_tp; total];
        let mut origin_mc = [0u16; 1];
        let mut origin_t = [zero_tp; 1];
        with_overworld_biome_source(|biome_source| {
            sample_surface(biome_source, sampler, &probes, &mut mc_biomes, &mut targets);
            sample_surface(
                biome_source,
                sampler,
                &[(0, 0)],
                &mut origin_mc,
                &mut origin_t,
            );
        });

        let mut counts = [0u32; TOTAL_BIOME_COUNT];
        let mut ocean_n = 0u32;
        let mut river_n = 0u32;
        let mut open_n = 0u32;
        let mut forest_n = 0u32;
        let mut mountain_n = 0u32;
        let mut snowy_n = 0u32;
        let mut land_n = 0u32;
        let mut land_y_sum = 0.0f64;
        let mut max_y = SEA_LEVEL as f32;

        for idx in 0..total {
            let b = mc_biome_to_seedmap(mc_biomes[idx]);
            counts[b.index()] += 1;
            match b.category() {
                BiomeCategory::Ocean => ocean_n += 1,
                BiomeCategory::River => river_n += 1,
                BiomeCategory::Plains
                | BiomeCategory::Desert
                | BiomeCategory::Savanna
                | BiomeCategory::Badlands
                | BiomeCategory::Beach => open_n += 1,
                BiomeCategory::Forest
                | BiomeCategory::Taiga
                | BiomeCategory::Jungle
                | BiomeCategory::Swamp => forest_n += 1,
                BiomeCategory::Mountain => mountain_n += 1,
                BiomeCategory::Snowy => snowy_n += 1,
                _ => {}
            }
            if !b.is_water() {
                let y = depth_to_surface_y(targets[idx].depth);
                land_y_sum += y as f64;
                land_n += 1;
                if y > max_y {
                    max_y = y;
                }
            }
        }

        let inv = 100.0 / (total.max(1) as f32);
        let ocean_pct = ocean_n as f32 * inv;
        let river_pct = river_n as f32 * inv;
        let open_land_pct = open_n as f32 * inv;
        let forest_pct = forest_n as f32 * inv;
        let mountain_pct = mountain_n as f32 * inv;
        let snowy_pct = snowy_n as f32 * inv;
        let distinct_land_biomes = ALL_BIOMES
            .iter()
            .filter(|b| !b.is_water() && counts[b.index()] > 0)
            .count();
        let mean_land_y = if land_n > 0 {
            (land_y_sum / land_n as f64) as f32
        } else {
            SEA_LEVEL as f32
        };

        let mut top_biomes: Vec<BiomeCountEntry> = ALL_BIOMES
            .iter()
            .filter_map(|&b| {
                let s = counts[b.index()];
                if s > 0 {
                    Some(BiomeCountEntry {
                        biome: b,
                        name: b.display_name().to_string(),
                        percent: s as f32 * inv,
                        samples: s,
                    })
                } else {
                    None
                }
            })
            .collect();
        top_biomes.sort_by(|a, b| b.samples.cmp(&a.samples));

        let origin_biome = mc_biome_to_seedmap(origin_mc[0]);
        let spawn_point = self.find_spawn_point();
        let structures = self.structures_in_rect(
            -radius,
            -radius,
            radius,
            radius,
            StructureMask::ALL.without(StructureKind::Stronghold),
        );

        let mut score = 60.0f32;
        score -= (ocean_pct - 12.0).max(0.0) * 1.1;
        score += (distinct_land_biomes.min(18) as f32) * 1.6;
        score += (open_land_pct * 0.28).min(18.0);
        if origin_biome.is_playable_land() {
            score += 10.0;
        } else {
            score -= 18.0;
        }
        let near_villages = structures
            .iter()
            .filter(|s| s.kind == StructureKind::Village && s.x.abs().max(s.z.abs()) <= 500)
            .count();
        score += (near_villages.min(3) as f32) * 4.5;
        let quality_score = score.clamp(0.0, 100.0);

        SeedMetrics {
            seed: self.seed,
            radius,
            origin_biome,
            spawn_point,
            ocean_pct,
            river_pct,
            open_land_pct,
            forest_pct,
            mountain_pct,
            snowy_pct,
            distinct_land_biomes,
            mean_land_y,
            max_surface_y: max_y,
            quality_score,
            top_biomes,
            structures,
        }
    }
}

/// Parallel seed search over the Overworld climate and structure data (unsalted exact Vanilla).
pub fn search_vanilla_seeds_with_progress(
    start_seed: i64,
    filter: &SeedFilter,
    target_matches: usize,
    max_candidates: u64,
    threads: usize,
    progress: Arc<SearchProgress>,
) -> Result<SearchStats, String> {
    search_vanilla_seeds_with_config(
        start_seed,
        filter,
        target_matches,
        max_candidates,
        threads,
        progress,
        WorldgenConfig::vanilla(),
    )
}

/// Parallel seed search honoring explicit `WorldgenConfig` (`Vanilla` or `Turbo` + decoupled salt).
pub fn search_vanilla_seeds_with_config(
    start_seed: i64,
    filter: &SeedFilter,
    target_matches: usize,
    max_candidates: u64,
    threads: usize,
    progress: Arc<SearchProgress>,
    config: WorldgenConfig,
) -> Result<SearchStats, String> {
    let data = init_vanilla_data()?;
    let settings_id = data.settings_for_preset("overworld");
    let started = Instant::now();
    let target = target_matches.max(1);
    let max_cand = max_candidates.max(1);
    let n_threads = if threads == 0 {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
    } else {
        threads.max(1)
    };

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(n_threads)
        .build()
        .map_err(|e| format!("build search pool: {e}"))?;

    let matches = Mutex::new(Vec::<SeedMatch>::new());
    let next_offset = std::sync::atomic::AtomicU64::new(0);
    let batch_size = 16u64;

    pool.install(|| {
        (0..n_threads).into_par_iter().for_each(|_| {
            loop {
                if progress.cancel.load(Ordering::Relaxed)
                    || progress.matched.load(Ordering::Relaxed) >= target as u64
                {
                    break;
                }
                let base = next_offset.fetch_add(batch_size, Ordering::Relaxed);
                if base >= max_cand {
                    break;
                }
                let end = (base + batch_size).min(max_cand);
                for off in base..end {
                    if progress.cancel.load(Ordering::Relaxed)
                        || progress.matched.load(Ordering::Relaxed) >= target as u64
                    {
                        break;
                    }
                    let cand_seed = start_seed.wrapping_add(off as i64);
                    progress.evaluated.fetch_add(1, Ordering::Relaxed);
                    if quick_check_vanilla_seed(&data, &settings_id, cand_seed, config, filter) {
                        if let Ok(handle) = VanillaWorldHandle::new_with_config(cand_seed, config) {
                            // Fast pre-check required structures BEFORE running full evaluate_metrics
                            // (which scans all 12 structure families across the whole arena!).
                            let mut struct_ok = true;
                            for cond in &filter.conditions {
                                if let FilterCondition::RequireStructure {
                                    structure,
                                    max_radius,
                                    min_count,
                                } = cond
                                {
                                    let r = (*max_radius).max(0);
                                    let found_s = handle.structures_in_rect(
                                        -r,
                                        -r,
                                        r,
                                        r,
                                        StructureMask::NONE.with(*structure),
                                    );
                                    if found_s.len() < *min_count {
                                        struct_ok = false;
                                        break;
                                    }
                                }
                            }
                            if !struct_ok {
                                continue;
                            }
                            let metrics =
                                handle.evaluate_metrics(filter.radius, filter.sample_step);
                            if verify_full_conditions(&metrics, filter) {
                                let prev = progress.matched.fetch_add(1, Ordering::Relaxed);
                                if prev < target as u64 {
                                    matches.lock().unwrap().push(SeedMatch {
                                        seed: cand_seed,
                                        score: metrics.quality_score,
                                        metrics,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        });
    });

    let mut found = matches.into_inner().unwrap();
    found.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    let evaluated = progress.evaluated.load(Ordering::Relaxed);
    Ok(SearchStats {
        evaluated,
        matched: found.len(),
        elapsed_ms,
        seeds_per_sec: evaluated as f64 / (elapsed_ms / 1000.0).max(1e-6),
        matches: found,
    })
}

/// Fast hierarchical early-exit filter on a single candidate seed (tests center biome
/// before evaluating coarse biome grid or structure placement).
fn quick_check_vanilla_seed(
    data: &Arc<WorldgenData>,
    settings_id: &str,
    seed: i64,
    config: WorldgenConfig,
    filter: &SeedFilter,
) -> bool {
    // Reject only on the requested centre samples, never on a coarse coverage
    // estimate. Coverage thresholds are checked on the actual metrics grid.
    let eff_seed = config.effective_seed(seed);
    let sampler = OnceLock::new();
    with_overworld_biome_source(|source| {
        filter.conditions.iter().all(|cond| {
            let (biomes, categories, radius, allow) = match cond {
                FilterCondition::CenterBiomeAllow { biomes, radius } if !biomes.is_empty() => {
                    (biomes, &[][..], radius, true)
                }
                FilterCondition::CenterBiomeDeny {
                    biomes,
                    categories,
                    radius,
                } => (biomes, categories.as_slice(), radius, false),
                _ => return true,
            };
            let sampler = sampler.get_or_init(|| {
                RandomState::from_data_with_profile(data, settings_id, eff_seed, config.profile)
                    .climate_sampler()
            });
            center_probe_points(*radius).into_iter().all(|(qx, qz)| {
                let tp = sampler.sample(qx, 16, qz);
                let biome = mc_biome_to_seedmap(surface_id(source, tp));
                (biomes.contains(&biome) || categories.contains(&biome.category())) == allow
            })
        })
    })
}

fn center_probe_points(radius: i32) -> Vec<(i32, i32)> {
    if radius <= 16 {
        vec![(0, 0)]
    } else {
        let q = radius >> 2;
        vec![(0, 0), (q, 0), (-q, 0), (0, q), (0, -q)]
    }
}

fn verify_full_conditions(metrics: &SeedMetrics, filter: &SeedFilter) -> bool {
    let mut biome_pct = [0.0f32; TOTAL_BIOME_COUNT];
    for e in &metrics.top_biomes {
        biome_pct[e.biome.index()] = e.percent;
    }
    for cond in &filter.conditions {
        match cond {
            FilterCondition::CenterBiomeAllow { biomes, .. } => {
                if !biomes.is_empty() && !biomes.contains(&metrics.origin_biome) {
                    return false;
                }
            }
            FilterCondition::CenterBiomeDeny {
                biomes, categories, ..
            } => {
                if biomes.contains(&metrics.origin_biome)
                    || categories.contains(&metrics.origin_biome.category())
                {
                    return false;
                }
            }
            FilterCondition::BiomeCoverage {
                biomes,
                categories,
                min_pct,
                max_pct,
            } => {
                let mut pct = 0.0f32;
                for &b in &ALL_BIOMES {
                    if biomes.contains(&b) || categories.contains(&b.category()) {
                        pct += biome_pct[b.index()];
                    }
                }
                if let Some(lo) = min_pct {
                    if pct < *lo {
                        return false;
                    }
                }
                if let Some(hi) = max_pct {
                    if pct > *hi {
                        return false;
                    }
                }
            }
            FilterCondition::RequireStructure {
                structure,
                max_radius,
                min_count,
            } => {
                let r = *max_radius;
                let count = metrics
                    .structures
                    .iter()
                    .filter(|s| s.kind == *structure && s.x.abs() <= r && s.z.abs() <= r)
                    .count();
                if count < *min_count {
                    return false;
                }
            }
            FilterCondition::MinBiomeDiversity { min_distinct } => {
                if metrics.distinct_land_biomes < *min_distinct {
                    return false;
                }
            }
            FilterCondition::ElevationBounds {
                min_mean_y,
                max_mean_y,
            } => {
                if let Some(lo) = min_mean_y {
                    if metrics.mean_land_y < *lo {
                        return false;
                    }
                }
                if let Some(hi) = max_mean_y {
                    if metrics.mean_land_y > *hi {
                        return false;
                    }
                }
            }
        }
    }
    true
}

fn structure_set_to_kind(set_id: &str) -> Option<StructureKind> {
    let s = set_id.strip_prefix("minecraft:").unwrap_or(set_id);
    match s {
        "villages" => Some(StructureKind::Village),
        "ruined_portals" => Some(StructureKind::RuinedPortal),
        "desert_pyramids" => Some(StructureKind::DesertPyramid),
        "jungle_temples" => Some(StructureKind::JungleTemple),
        "swamp_huts" => Some(StructureKind::SwampHut),
        "igloos" => Some(StructureKind::Igloo),
        "pillager_outposts" => Some(StructureKind::PillagerOutpost),
        "ocean_monuments" => Some(StructureKind::OceanMonument),
        "shipwrecks" => Some(StructureKind::Shipwreck),
        "buried_treasures" => Some(StructureKind::BuriedTreasure),
        "woodland_mansions" => Some(StructureKind::WoodlandMansion),
        "ancient_cities" => Some(StructureKind::AncientCity),
        "trial_chambers" => Some(StructureKind::TrialChambers),
        "strongholds" => Some(StructureKind::Stronghold),
        _ => None,
    }
}

#[inline]
fn is_vanilla_slime_chunk(seed: i64, cx: i32, cz: i32) -> bool {
    let s = seed
        .wrapping_add((cx.wrapping_mul(cx).wrapping_mul(0x4c1906)) as i64)
        .wrapping_add((cx.wrapping_mul(0x5ac0db)) as i64)
        .wrapping_add((cz.wrapping_mul(cz) as i64).wrapping_mul(0x4307a7))
        .wrapping_add((cz.wrapping_mul(0x5f24f)) as i64)
        ^ 0x3ad8025f;
    mc_random::LegacyRandomSource::new(s).next_int_bound(10) == 0
}

fn color_heightmap(y: f32) -> [u8; 3] {
    if y < 62.0 {
        let t = ((y + 20.0) / 82.0).clamp(0.0, 1.0);
        [
            (10.0 + t * 25.0) as u8,
            (30.0 + t * 85.0) as u8,
            (95.0 + t * 115.0) as u8,
        ]
    } else if y < 92.0 {
        let t = ((y - 62.0) / 30.0).clamp(0.0, 1.0);
        [
            (45.0 + t * 125.0) as u8,
            (145.0 + t * 40.0) as u8,
            (60.0 - t * 20.0) as u8,
        ]
    } else if y < 145.0 {
        let t = ((y - 92.0) / 53.0).clamp(0.0, 1.0);
        [
            (170.0 - t * 30.0) as u8,
            (135.0 - t * 35.0) as u8,
            (70.0 + t * 45.0) as u8,
        ]
    } else {
        let t = ((y - 145.0) / 70.0).clamp(0.0, 1.0);
        let c = (165.0 + t * 88.0) as u8;
        [c, c, (c as u16 + 4).min(255) as u8]
    }
}

fn color_continentalness(c: f32) -> [u8; 3] {
    let t = ((c + 1.0) * 0.5).clamp(0.0, 1.0);
    if c < -0.19 {
        [
            (12.0 + t * 45.0) as u8,
            (40.0 + t * 90.0) as u8,
            (110.0 + t * 110.0) as u8,
        ]
    } else {
        [
            (55.0 + t * 165.0) as u8,
            (140.0 + t * 55.0) as u8,
            (60.0 + t * 35.0) as u8,
        ]
    }
}

fn color_temperature(t: f32) -> [u8; 3] {
    let u = ((t + 1.0) * 0.5).clamp(0.0, 1.0);
    [
        (30.0 + u * 220.0) as u8,
        (110.0 + (1.0 - (u - 0.5).abs() * 2.0) * 110.0) as u8,
        (235.0 - u * 205.0) as u8,
    ]
}

fn color_humidity(h: f32) -> [u8; 3] {
    let u = ((h + 1.0) * 0.5).clamp(0.0, 1.0);
    [
        (215.0 - u * 185.0) as u8,
        (185.0 - u * 55.0) as u8,
        (105.0 + u * 105.0) as u8,
    ]
}

fn draw_2d_overlays(
    handle: &VanillaWorldHandle,
    img: &mut RenderImage,
    cfg: &MapRenderConfig,
    origin_x: f32,
    origin_z: f32,
    bpp: f32,
) {
    let w = img.width as i32;
    let h = img.height as i32;

    if cfg.show_grid {
        let step = if bpp < 1.5 {
            16.0
        } else if bpp < 6.0 {
            128.0
        } else {
            512.0
        };
        let gx0 = (origin_x / step).floor() * step;
        let gx1 = origin_x + w as f32 * bpp;
        let mut x = gx0;
        while x <= gx1 {
            let px = ((x - origin_x) / bpp) as i32;
            if px >= 0 && px < w {
                for py in 0..h {
                    let o = ((py * w + px) * 4) as usize;
                    img.rgba[o] = ((img.rgba[o] as u16 * 8 + 255 * 2) / 10) as u8;
                    img.rgba[o + 1] = ((img.rgba[o + 1] as u16 * 8 + 255 * 2) / 10) as u8;
                    img.rgba[o + 2] = ((img.rgba[o + 2] as u16 * 8 + 255 * 2) / 10) as u8;
                }
            }
            x += step;
        }
        let gz0 = (origin_z / step).floor() * step;
        let gz1 = origin_z + h as f32 * bpp;
        let mut z = gz0;
        while z <= gz1 {
            let py = ((z - origin_z) / bpp) as i32;
            if py >= 0 && py < h {
                for px in 0..w {
                    let o = ((py * w + px) * 4) as usize;
                    img.rgba[o] = ((img.rgba[o] as u16 * 8 + 255 * 2) / 10) as u8;
                    img.rgba[o + 1] = ((img.rgba[o + 1] as u16 * 8 + 255 * 2) / 10) as u8;
                    img.rgba[o + 2] = ((img.rgba[o + 2] as u16 * 8 + 255 * 2) / 10) as u8;
                }
            }
            z += step;
        }
    }

    let mut put = |x: i32, y: i32, rgb: [u8; 3]| {
        if x >= 0 && x < w && y >= 0 && y < h {
            let o = ((y * w + x) * 4) as usize;
            img.rgba[o] = rgb[0];
            img.rgba[o + 1] = rgb[1];
            img.rgba[o + 2] = rgb[2];
            img.rgba[o + 3] = 255;
        }
    };

    if let Some(br) = cfg.border_radius {
        if br > 0 {
            let x0 = ((-br as f32 - origin_x) / bpp) as i32;
            let x1 = ((br as f32 - origin_x) / bpp) as i32;
            let y0 = ((-br as f32 - origin_z) / bpp) as i32;
            let y1 = ((br as f32 - origin_z) / bpp) as i32;
            let red = [235, 68, 68];
            for x in x0.max(0)..=x1.min(w - 1) {
                put(x, y0, red);
                put(x, y0 + 1, red);
                put(x, y1, red);
                put(x, y1 - 1, red);
            }
            for y in y0.max(0)..=y1.min(h - 1) {
                put(x0, y, red);
                put(x0 + 1, y, red);
                put(x1, y, red);
                put(x1 - 1, y, red);
            }
        }
    }

    if cfg.show_origin {
        let ox = ((0.0 - origin_x) / bpp) as i32;
        let oy = ((0.0 - origin_z) / bpp) as i32;
        for d in -6..=6 {
            put(ox + d, oy, [255, 255, 255]);
            put(ox, oy + d, [255, 255, 255]);
        }
    }

    if cfg.draw_structures.0 != 0 {
        let min_x = origin_x.floor() as i32 - 32;
        let max_x = (origin_x + w as f32 * bpp).ceil() as i32 + 32;
        let min_z = origin_z.floor() as i32 - 32;
        let max_z = (origin_z + h as f32 * bpp).ceil() as i32 + 32;
        for st in handle.structures_in_rect(min_x, min_z, max_x, max_z, cfg.draw_structures) {
            let px = ((st.x as f32 - origin_x) / bpp) as i32;
            let py = ((st.z as f32 - origin_z) / bpp) as i32;
            let col = st.kind.color_rgb();
            for dy in -4..=4 {
                for dx in -4..=4 {
                    if dx * dx + dy * dy <= 16 {
                        let c = if dx * dx + dy * dy >= 9 {
                            [18, 20, 24]
                        } else {
                            col
                        };
                        put(px + dx, py + dy, c);
                    }
                }
            }
        }
    }
}

/// Estimate relief from depth at Y=64; not a heightmap of the generated blocks.
#[inline(always)]
fn depth_to_surface_y(depth_q10000: i64) -> f32 {
    (64.0 + (depth_q10000 as f32 * (128.0 / 10_000.0))).clamp(-40.0, 256.0)
}

/// Headless perspective view of the same decorated terrain used by the desktop viewer.
pub fn render_3d_vanilla_perspective(
    handle: &VanillaWorldHandle,
    cfg: &Render3DConfig,
    threads: usize,
) -> Result<RenderImage, String> {
    let fy = cfg.focus_y.unwrap_or_else(|| {
        let surf = handle
            .sample_column(cfg.focus_x.floor() as i32, cfg.focus_z.floor() as i32)
            .surface_y
            .max(SEA_LEVEL) as f32
            + 4.0;
        if cfg.voxel.y_cut < 320 {
            surf.min((cfg.voxel.y_cut as f32 - 6.0).max(-60.0))
        } else {
            surf
        }
    });
    let yaw = cfg.yaw_deg.to_radians();
    let pitch = cfg.pitch_deg.clamp(-85.0, 85.0).to_radians();
    let horiz = cfg.distance * pitch.cos();
    let eye = [
        cfg.focus_x + horiz * yaw.cos(),
        fy - cfg.distance * pitch.sin(),
        cfg.focus_z + horiz * yaw.sin(),
    ];
    let target = [cfg.focus_x, fy, cfg.focus_z];

    let r = cfg.chunk_radius.clamp(2, 16);
    let ccx = (cfg.focus_x.floor() as i32) >> 4;
    let ccz = (cfg.focus_z.floor() as i32) >> 4;
    let mut scene = VoxelScene::new(handle, threads)?;
    let positions = VoxelScene::disk(ccx, ccz, r);
    let mut meshes = Vec::with_capacity(positions.len());
    scene.render(&positions, cfg.voxel, || false, |mesh| meshes.push(mesh))?;
    Ok(rasterize_chunk_meshes_3d(&meshes, eye, target, cfg))
}
