//! Local RNG trait until `mc-random` lands (Phase 8 W1).
//!
//! Vanilla brains / sensors call `RandomSource.nextInt`. Documented to-be-unified
//! with `crates/random` once that crate exists on this branch.

/// Vanilla `net.minecraft.util.RandomSource` subset used by AI.
pub trait RandomSource {
    fn next_int(&mut self, bound: i32) -> i32;
    fn next_float(&mut self) -> f32;
    fn next_double(&mut self) -> f64 {
        self.next_float() as f64
    }
    /// `RandomSource.nextBoolean()` (`RandomSource`). Implementors
    /// backed by a real vanilla stream override this (the low bit of
    /// `nextLong`, `XoroshiroRandomSource.nextBoolean`); the fallback only
    /// serves test sources whose exact draw is not observable.
    fn next_bool(&mut self) -> bool {
        self.next_float() < 0.5
    }
}

/// SplitMix64-ish source for tests. Not a vanilla port.
pub struct SimpleRng {
    state: u64,
}

impl SimpleRng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed | 1 }
    }
}

impl RandomSource for SimpleRng {
    fn next_int(&mut self, bound: i32) -> i32 {
        if bound <= 0 {
            return 0;
        }
        self.state = self.state.wrapping_mul(0x9E3779B97F4A7C15).wrapping_add(1);
        ((self.state >> 33) as i32).rem_euclid(bound)
    }

    fn next_float(&mut self) -> f32 {
        self.state = self.state.wrapping_mul(0x9E3779B97F4A7C15).wrapping_add(1);
        ((self.state >> 40) as f32) / (1u32 << 24) as f32
    }
    fn next_bool(&mut self) -> bool {
        self.state = self.state.wrapping_mul(0x9E3779B97F4A7C15).wrapping_add(1);
        (self.state & 1) != 0
    }
}

/// `net.minecraft.world.level.levelgen.LegacyRandomSource`, the stream `RandomSource.create(seed)` builds
/// (`LegacyRandomSource`: a 48-bit linear congruential generator). `next_int` is `BitRandomSource.nextInt(bound)`
/// (`BitRandomSource`) and `next_float` is `BitRandomSource.nextFloat` (`BitRandomSource`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LegacyRandom {
    seed: u64,
}

impl LegacyRandom {
    const MODULUS_MASK: u64 = (1 << 48) - 1;
    const MULTIPLIER: u64 = 25_214_903_917;

    pub fn new(seed: i64) -> Self {
        Self {
            seed: ((seed as u64) ^ Self::MULTIPLIER) & Self::MODULUS_MASK,
        }
    }

    #[inline]
    pub(crate) fn from_raw(seed: u64) -> Self {
        Self { seed }
    }

    #[inline]
    pub(crate) fn raw(self) -> u64 {
        self.seed
    }

    fn next(&mut self, bits: u32) -> i32 {
        self.seed = self.seed.wrapping_mul(Self::MULTIPLIER).wrapping_add(11) & Self::MODULUS_MASK;
        (self.seed >> (48 - bits)) as i32
    }
}

/// `Sync` interior-mutable slot for [`LegacyRandom`], replacing `Cell<LegacyRandom>`
/// on [`crate::world::PathMob`] so mob state implements `Sync` for Tier 2 parallelism.
#[derive(Debug)]
pub struct AtomicLegacyRandom(std::sync::atomic::AtomicU64);

impl AtomicLegacyRandom {
    #[inline]
    pub fn new(rng: LegacyRandom) -> Self {
        Self(std::sync::atomic::AtomicU64::new(rng.raw()))
    }

    #[inline]
    pub fn get(&self) -> LegacyRandom {
        LegacyRandom::from_raw(self.0.load(std::sync::atomic::Ordering::Relaxed))
    }

    #[inline]
    pub fn set(&self, rng: LegacyRandom) {
        self.0.store(rng.raw(), std::sync::atomic::Ordering::Relaxed);
    }
}

impl Clone for AtomicLegacyRandom {
    fn clone(&self) -> Self {
        Self::new(self.get())
    }
}

impl RandomSource for LegacyRandom {
    fn next_int(&mut self, bound: i32) -> i32 {
        if bound <= 0 {
            return 0;
        }
        if bound & (bound - 1) == 0 {
            return ((bound as i64 * self.next(31) as i64) >> 31) as i32;
        }
        loop {
            let sample = self.next(31);
            let modulo = sample % bound;
            if sample.wrapping_sub(modulo).wrapping_add(bound - 1) >= 0 {
                return modulo;
            }
        }
    }

    fn next_float(&mut self) -> f32 {
        self.next(24) as f32 * 5.960_464_5E-8
    }
}
