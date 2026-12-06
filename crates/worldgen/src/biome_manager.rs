//! `BiomeManager` zoom (`BiomeManager`).

use sha2::{Digest, Sha256};

use crate::biome_source::BiomeSource;
use crate::climate::Sampler;

/// `LinearCongruentialGenerator.next` (`LinearCongruentialGenerator`).
#[inline(always)]
fn lcg_next(rval: i64, c: i64) -> i64 {
    let mixed = rval.wrapping_mul(rval.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407));
    mixed.wrapping_add(c)
}


/// `BiomeManager.getBiome` zoom (`BiomeManager`), factored out so
/// callers can feed any `NoiseBiomeSource` (the chunk biome palette with the
/// generator's `BiomeSource` fallback for surface generation) without holding
/// a `BiomeManager`: returns the quart coordinates whose noise biome wins.
pub fn zoom_quart(biome_zoom_seed: i64, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
    zoom_quart_memo(&mut ZoomFiddleMemo::default(), biome_zoom_seed, x, y, z)
}

/// [`zoom_quart`] with the corner fiddles of the last parent cell kept in `memo`. A corner's fiddles depend on the
/// seed and the corner's lattice coordinates only, so the blocks of one 4×4×4 parent cell reuse the eight of them.
/// Each block still adds its distances in the original order, so the result is the same bits.
#[derive(Clone, Copy)]
struct CornerCacheEntry {
    seed: i64, x: i32, y: i32, z: i32, fiddles: [f64; 3], valid: bool,
}
impl CornerCacheEntry {
    const EMPTY: Self = Self { seed: 0, x: 0, y: 0, z: 0, fiddles: [0.0; 3], valid: false };
}

thread_local! {
    static CORNER_CACHE: std::cell::RefCell<Box<[CornerCacheEntry; 2048]>> =
        std::cell::RefCell::new(Box::new([CornerCacheEntry::EMPTY; 2048]));
}

#[inline(always)]
fn corner_fiddles_cached(cache: &mut [CornerCacheEntry; 2048], seed: i64, cx: i32, cy: i32, cz: i32) -> [f64; 3] {
    let slot = (((cx & 7) as usize) << 8) | (((cz & 7) as usize) << 5) | ((cy & 31) as usize);
    let e = &mut cache[slot];
    if e.valid && e.seed == seed && e.x == cx && e.y == cy && e.z == cz {
        return e.fiddles;
    }
    let fiddles = corner_fiddles(seed, cx, cy, cz);
    *e = CornerCacheEntry { seed, x: cx, y: cy, z: cz, fiddles, valid: true };
    fiddles
}

#[inline]
pub fn zoom_quart_memo(memo: &mut ZoomFiddleMemo, biome_zoom_seed: i64, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
    let abs_x = x.wrapping_sub(2);
    let abs_y = y.wrapping_sub(2);
    let abs_z = z.wrapping_sub(2);
    let parent_x = abs_x >> 2;
    let parent_y = abs_y >> 2;
    let parent_z = abs_z >> 2;
    let cell = (biome_zoom_seed, parent_x, parent_y, parent_z);
    if memo.cell != Some(cell) {
        let step_y = match memo.cell {
            Some((seed, px, py, pz)) if seed == biome_zoom_seed && px == parent_x && pz == parent_z => py - parent_y,
            _ => 0,
        };
        let (old_fx, old_fy, old_fz) = (memo.fx, memo.fy, memo.fz);
        CORNER_CACHE.with(|cell_cache| {
            let mut cache = cell_cache.borrow_mut();
            for i in 0..8 {
                let corner_y_bit = i & 2;
                let shared = match (step_y, corner_y_bit) {
                    (1, 2) => Some(i & !2),
                    (-1, 0) => Some(i | 2),
                    _ => None,
                };
                let [fx, fy, fz] = match shared {
                    Some(from) => [old_fx[from], old_fy[from], old_fz[from]],
                    None => corner_fiddles_cached(
                        &mut cache,
                        biome_zoom_seed,
                        parent_x + ((i >> 2) as i32),
                        parent_y + ((corner_y_bit >> 1) as i32),
                        parent_z + ((i & 1) as i32),
                    ),
                };
                memo.fx[i] = fx;
                memo.fy[i] = fy;
                memo.fz[i] = fz;
            }
        });
        memo.cell = Some(cell);
    }
    let fract_x = (abs_x & 3) as f64 * 0.25;
    let fract_y = (abs_y & 3) as f64 * 0.25;
    let fract_z = (abs_z & 3) as f64 * 0.25;
    let (fx0, fx1) = (fract_x, fract_x - 1.0);
    let (fy0, fy1) = (fract_y, fract_y - 1.0);
    let (fz0, fz1) = (fract_z, fract_z - 1.0);
    let dx = [fx0, fx0, fx0, fx0, fx1, fx1, fx1, fx1];
    let dy = [fy0, fy0, fy1, fy1, fy0, fy0, fy1, fy1];
    let dz = [fz0, fz1, fz0, fz1, fz0, fz1, fz0, fz1];
    let mut dists = [0.0f64; 8];
    for i in 0..8 {
        let tz = dz[i] + memo.fz[i];
        let ty = dy[i] + memo.fy[i];
        let tx = dx[i] + memo.fx[i];
        dists[i] = tz * tz + ty * ty + tx * tx;
    }
    let mut min_i = 0usize;
    let mut min_fiddled = dists[0];
    for i in 1..8 {
        if min_fiddled > dists[i] {
            min_i = i;
            min_fiddled = dists[i];
        }
    }
    (
        parent_x + ((min_i >> 2) as i32),
        parent_y + (((min_i >> 1) & 1) as i32),
        parent_z + ((min_i & 1) as i32),
    )
}

/// `BiomeManager` (`BiomeManager`).
pub struct BiomeManager<'a> {
    source: &'a BiomeSource,
    sampler: &'a Sampler,
    biome_zoom_seed: i64,
}

impl<'a> BiomeManager<'a> {
    pub fn new(source: &'a BiomeSource, sampler: &'a Sampler, biome_zoom_seed: i64) -> Self {
        Self {
            source,
            sampler,
            biome_zoom_seed,
        }
    }

    /// Overworld (and every dimension) zoom seed: `BiomeManager.obfuscateSeed(worldSeed)`
    /// (`MinecraftServer`, `BiomeManager`), sampling the
    /// generator's `BiomeSource` (ServerLevel's `getUncachedNoiseBiome`,
    /// `ServerLevel`).
    pub fn for_seed(source: &'a BiomeSource, sampler: &'a Sampler, world_seed: i64) -> Self {
        Self::new(source, sampler, obfuscate_seed(world_seed))
    }

    /// `BiomeManager.getBiome` (`BiomeManager`).
    pub fn get_biome(&self, x: i32, y: i32, z: i32) -> u16 {
        let (biome_x, biome_y, biome_z) = zoom_quart(self.biome_zoom_seed, x, y, z);
        self.source.get_noise_biome(biome_x, biome_y, biome_z, self.sampler)
    }

    /// The winning quart of the [`Self::get_biome`] zoom — the position
    /// `LevelReader.getNoiseBiome` then resolves in the chunk that owns it
    /// (`LevelReader`).
    pub fn zoom_quart(&self, x: i32, y: i32, z: i32) -> (i32, i32, i32) {
        zoom_quart(self.biome_zoom_seed, x, y, z)
    }

    /// `BiomeManager.NoiseBiomeSource.getNoiseBiome(quartX, quartY, quartZ)`
    /// (`BiomeManager`) over the generator's `BiomeSource` — the
    /// uncached path `LevelReader.getUncachedNoiseBiome` takes for a quart
    /// column whose chunk is not loaded as BIOMES.
    pub fn get_noise_biome_at_quart(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> u16 {
        self.source.get_noise_biome(quart_x, quart_y, quart_z, self.sampler)
    }
}

/// `BiomeManager.obfuscateSeed` (`BiomeManager`):
/// Guava `Hashing.sha256().hashLong(seed).asLong()` — SHA-256 of the seed's
/// little-endian 8 bytes, then the first 8 digest bytes as a little-endian long
/// (https://guava.dev/releases/33.4.6-jre/api/docs/com/google/common/hash/HashCode.html).
pub fn obfuscate_seed(seed: i64) -> i64 {
    // `BiomeManager` keeps `biomeZoomSeed` from its constructor (`BiomeManager`). The port
    // reads it per lookup, so this memo stands in for that field: the hash is pure in `seed`, and the
    // spawn path looks up the biome of every candidate (`NaturalSpawner`), thousands of times a tick.
    // Un-memoized, the SHA-256 alone cost tens of seconds of a debug-build tick.
    static MEMO: std::sync::Mutex<Option<std::collections::HashMap<i64, i64>>> = std::sync::Mutex::new(None);
    let mut memo = MEMO.lock().expect("obfuscate_seed memo");
    let map = memo.get_or_insert_with(std::collections::HashMap::new);
    if let Some(&z) = map.get(&seed) {
        return z;
    }
    let hash = Sha256::digest(seed.to_le_bytes());
    let z = i64::from_le_bytes(hash[0..8].try_into().unwrap());
    map.insert(seed, z);
    z
}

/// The fiddle offsets of one lattice corner of the zoom: the hash half of `BiomeManager.getFiddledDistance`
/// (`BiomeManager`), which depends on the corner and the seed only.
#[inline]
fn corner_fiddles(seed: i64, x_random: i32, y_random: i32, z_random: i32) -> [f64; 3] {
    let mut rval = seed;
    rval = lcg_next(rval, x_random as i64);
    rval = lcg_next(rval, y_random as i64);
    rval = lcg_next(rval, z_random as i64);
    rval = lcg_next(rval, x_random as i64);
    rval = lcg_next(rval, y_random as i64);
    rval = lcg_next(rval, z_random as i64);
    let fiddle_x = get_fiddle(rval);
    rval = lcg_next(rval, seed);
    let fiddle_y = get_fiddle(rval);
    rval = lcg_next(rval, seed);
    let fiddle_z = get_fiddle(rval);
    [fiddle_x, fiddle_y, fiddle_z]
}


/// The corner fiddles of the last parent cell [`zoom_quart_memo`] used, keyed by (seed, parent cell).
#[derive(Clone, Copy, Default)]
pub struct ZoomFiddleMemo {
    cell: Option<(i64, i32, i32, i32)>,
    fx: [f64; 8],
    fy: [f64; 8],
    fz: [f64; 8],
}

/// `BiomeManager.getFiddle` (`BiomeManager`).
#[inline(always)]
fn get_fiddle(rval: i64) -> f64 {
    // `Math.floorMod(rval >> 24, 1024)` — 1024 is a power of two.
    let uniform = ((rval >> 24) & 1023) as f64 / 1024.0;
    (uniform - 0.5) * 0.9
}

#[cfg(test)]
mod zoom_memo_tests {
    use super::*;

    /// `zoom_quart_memo` returns the same quart as `zoom_quart` for every block, with one memo reused across parent
    /// cells in the order the surface rules visit them (hits within a cell, misses at its edges), for several seeds.
    #[test]
    fn zoom_memo_matches_zoom_quart() {
        for seed in [0i64, 20260930, -7_123_456_789] {
            let mut memo = ZoomFiddleMemo::default();
            for x in -40..40 {
                for y in -70..70 {
                    for z in [-33, -2, 0, 5, 77] {
                        assert_eq!(
                            zoom_quart_memo(&mut memo, seed, x, y, z),
                            zoom_quart(seed, x, y, z),
                            "seed {seed} block {x} {y} {z}"
                        );
                    }
                }
            }
            // The surface walks each column downwards, so the memo also reuses the cell above (`step_y == -1` above).
            let mut memo = ZoomFiddleMemo::default();
            for x in [-9, 3] {
                for y in (-70..70).rev() {
                    for z in -20..20 {
                        assert_eq!(
                            zoom_quart_memo(&mut memo, seed, x, y, z),
                            zoom_quart(seed, x, y, z),
                            "descending seed {seed} block {x} {y} {z}"
                        );
                    }
                }
            }
        }
    }
}
