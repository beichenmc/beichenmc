//! `mc-worldgen` — vanilla 26.1.2 worldgen core (W1 RNG/noise, W2 density, W3 NoiseChunk, W4 biomes, W5 surface).
//!
//! Ports:
//! - `synth*`
//! - `DensityFunctions`
//! - `RandomState`
//! - `NoiseChunk`
//! - `Aquifer`
//! - `NoiseBasedChunkGenerator`
//!   (`doCreateBiomes`, `doFill`, `buildSurface`)
//! - `Mth` (the worldgen subset)
//! - `CubicSpline`
//! - `Climate`
//! - `MultiNoiseBiomeSource`
//! - `OverworldBiomeBuilder`
//! - `TheEndBiomeSource`
//! - `BiomeManager`
//! - `Biome` (climate: `coldEnoughToSnow`,
//!   `shouldMeltFrozenOceanIcebergSlightly`)
//! - `SurfaceSystem`
//! - `SurfaceRules`
//! - `{ChunkAccess,LevelChunkSection,ProtoChunk,Strategy}`
//!   (biome palettes and surface block/heightmap writes)

/// Returns `true` on x86_64 CPUs with non-throttling AVX-512 (Zen 4/5: Ryzen 7000/9000,
/// EPYC Genoa/Turin; Intel Ice Lake / Sapphire Rapids+). Requiring `avx512vnni` alongside
/// `avx512f/vl/bw/dq` automatically excludes older Intel Skylake-X/Cascade Lake chips that
/// downclock heavily on 512-bit execution, routing them to AVX2 instead.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn has_fast_avx512() -> bool {
    #[cfg(all(
        target_feature = "avx512f",
        target_feature = "avx512vl",
        target_feature = "avx512bw",
        target_feature = "avx512dq",
        target_feature = "avx512vnni",
        target_feature = "avx512vbmi2",
    ))]
    {
        true
    }
    #[cfg(not(all(
        target_feature = "avx512f",
        target_feature = "avx512vl",
        target_feature = "avx512bw",
        target_feature = "avx512dq",
        target_feature = "avx512vnni",
        target_feature = "avx512vbmi2",
    )))]
    {
        std::arch::is_x86_feature_detected!("avx512f")
            && std::arch::is_x86_feature_detected!("avx512vl")
            && std::arch::is_x86_feature_detected!("avx512bw")
            && std::arch::is_x86_feature_detected!("avx512dq")
            && std::arch::is_x86_feature_detected!("avx512vnni")
            && std::arch::is_x86_feature_detected!("avx512vbmi2")
    }
}

pub mod aquifer;
pub mod blender;
pub mod old_chunks;
pub mod blending;
pub mod long_object_map;
pub mod carver;
pub mod biome_manager;
pub mod biome_source;
pub mod chunk;
pub mod climate;
pub mod density;
mod density_sampler;
pub mod feature;
pub mod chunkgen;
pub mod mob_spawns;
pub mod mth;
pub mod noise_chunk;
pub mod overworld_biome_builder;
pub mod random_state;
pub mod structure;
pub mod surface_rules;
pub mod surface_system;
pub mod synth;
/// The 26.3 noise stack (`synth/*` at 26.3).
pub mod synth263;
pub mod vanilla_assets;
pub mod worldgen_data;

pub use biome_manager::{obfuscate_seed, BiomeManager};
pub use biome_source::{
    biome_carver_ids, biome_climates, biome_id_for, biome_ids, biome_name,
    configured_carver_json, BiomeClimate, BiomeSource, MultiNoiseBiomeSource,
    TheEndBiomeSource,
};
pub use chunk::{fill_from_noise, generate_to_carvers, generate_to_surface, ProtoChunkSections};
pub use climate::{
    Parameter, ParameterList, ParameterPoint, Sampler, TargetPoint, quantize_coord, unquantize_coord,
};
pub use density::{DensityFunction, FunctionContext};
pub use mob_spawns::{
    biome_mob_spawns, mob_spawns_for_biome, total_weight, weighted_random, MobCategory,
    MobSpawnCost, MobSpawnSettings, SpawnerData, MOB_CATEGORY_COUNT,
};
pub use random_state::{
    RandomState, ROUTER_FIELDS, noise_ids, noise_settings_ids, ore_vein_fields, sample_points,
};
pub use synth::{
    BlendedNoise, ImprovedNoise, NormalNoise, NoiseParameters, PerlinNoise, PerlinSimplexNoise,
    SimplexNoise,
};
pub use vanilla_assets::{init, init_from_dir, is_initialized};
pub use worldgen_data::{WorldgenData, embedded_layer};
