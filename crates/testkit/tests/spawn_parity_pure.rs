//! The spawner's pure column and light rules, asserted with the values vanilla's code produces. The same functions are
//! compared against vanilla case by case by `tools/parity/test_spawn_parity.py` (`parity-probe spawn`).
//!
//! - `NaturalSpawner.getRandomPosWithin` (`NaturalSpawner`) draws Y in
//!   `[minY, chunk.getHeight(WORLD_SURFACE, x, z) + 1]`, where `ChunkAccess.getHeight` is the heightmap's
//!   first-available cell minus one (`ChunkAccess`). The highest draw is therefore the first-available
//!   cell itself.
//! - `Monster.isDarkEnoughToSpawn` (`Monster`) reads `getMaxLocalRawBrightness(pos, 10)` during a thunderstorm
//!   and `getMaxLocalRawBrightness(pos)` otherwise.

use beichen_server::gameplay::spawning::{dark_enough_to_spawn, random_pos_within};
use beichen_world::dimension::DimensionSpec;
use mc_data::math::ChunkPos;
use mc_random::LegacyRandomSource;
use mc_world::chunk::HeightRange;
use mc_world::heightmap::Heightmap;

/// A WORLD_SURFACE heightmap whose every column has first-available cell `y` (`Heightmap.setRawData`: 9-bit values
/// stored as `y - minY`, seven per long).
fn flat_surface(y: i32) -> Heightmap {
    let stored = (y + 64) as i64;
    let mut raw = vec![0i64; 37];
    for i in 0..256usize {
        raw[i / 7] |= stored << ((i % 7) * 9);
    }
    let mut map = Heightmap::new(HeightRange::OVERWORLD);
    assert!(map.set_raw(&raw));
    map
}

/// With every column's first-available cell at y 64 (so `getHeight` = 63) the random Y range is `[-64, 64]` and its top
/// is reached. A caller that passed the first-available value instead would draw up to 65.
#[test]
fn random_y_tops_out_at_the_first_available_cell() {
    let surface = flat_surface(64);
    let mut rng = LegacyRandomSource::new(7);
    let mut max_y = i32::MIN;
    for _ in 0..4000 {
        let p = random_pos_within(-64, ChunkPos::new(3, -2), &surface, &mut rng);
        assert!((48..=63).contains(&p.x), "x {} outside chunk 3", p.x);
        assert!((-32..=-17).contains(&p.z), "z {} outside chunk -2", p.z);
        assert!((-64..=64).contains(&p.y), "y {} outside [-64, 64]", p.y);
        max_y = max_y.max(p.y);
    }
    assert_eq!(max_y, 64, "the first-available cell is the highest draw");
}

/// A thunderstorm darkens with `getMaxLocalRawBrightness(pos, 10)` (`Monster`): a level whose light is 12 at
/// darkening 10 and 0 otherwise is dark only when it is not thundering. The overworld's light test is `0..=7`, so 12
/// is never dark.
#[test]
fn thunder_reads_the_ten_darkening_brightness() {
    let overworld = DimensionSpec::for_dimension("minecraft:overworld");
    let raw = |darkening: i32| if darkening == 10 { 12 } else { 0 };
    let mut rng = LegacyRandomSource::new(11);
    for _ in 0..200 {
        assert!(dark_enough_to_spawn(&overworld, 0, 0, false, 0, raw, &mut rng));
        assert!(!dark_enough_to_spawn(&overworld, 0, 0, true, 0, raw, &mut rng));
    }
}
