//! Zero-allocation fixed-bucket logarithmic HDR latency histogram.
//!
//! Covers `0` ns up to `2^37 - 1` ns (~137 seconds) with 16 linear sub-buckets per power-of-two
//! octave (`<= 6.25%` relative bucket width across the entire dynamic range) using 528 fixed `u64`
//! / `AtomicU64` slots (~4.2 KiB per histogram).

use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};

/// Number of linear sub-buckets per power-of-two octave (`2^SUB_BITS = 16`).
const SUB_BITS: u32 = 4;
const SUB_BUCKETS: usize = 1 << SUB_BITS; // 16
/// Values `0..LINEAR_LIMIT` map 1:1 to buckets `0..16`.
const LINEAR_LIMIT: u64 = SUB_BUCKETS as u64; // 16
/// Number of logarithmic octaves above `LINEAR_LIMIT` (exponents 4..=36 -> up to ~137s).
const MAX_OCTAVE_SHIFT: usize = 33;
/// Total fixed buckets: `16 + 33 * 16 = 544`.
pub const BUCKET_COUNT: usize = SUB_BUCKETS + MAX_OCTAVE_SHIFT * SUB_BUCKETS;

/// Map a value in `0..` to its fixed bucket index in `0..BUCKET_COUNT`.
#[inline]
pub fn bucket_index(value: u64) -> usize {
    if value < LINEAR_LIMIT {
        return value as usize;
    }
    let msb = 63 - value.leading_zeros(); // >= 4
    let octave = (msb - SUB_BITS) as usize; // >= 0
    if octave >= MAX_OCTAVE_SHIFT {
        return BUCKET_COUNT - 1;
    }
    let sub = ((value >> (msb - SUB_BITS)) & ((SUB_BUCKETS as u64) - 1)) as usize;
    SUB_BUCKETS + octave * SUB_BUCKETS + sub
}

/// Inclusive lower and upper bounds of bucket `idx` (upper bound is clamped for the overflow bucket).
#[inline]
pub fn bucket_bounds(idx: usize) -> (u64, u64) {
    if idx >= BUCKET_COUNT {
        return (u64::MAX, u64::MAX);
    }
    if idx < SUB_BUCKETS {
        let v = idx as u64;
        return (v, v);
    }
    let rel = idx - SUB_BUCKETS;
    let octave = rel / SUB_BUCKETS;
    let sub = (rel % SUB_BUCKETS) as u64;
    let msb = octave as u32 + SUB_BITS;
    let base = 1u64 << msb;
    let step = 1u64 << (msb - SUB_BITS);
    let lo = base + sub * step;
    let hi = lo + step - 1;
    (lo, hi)
}

/// Representative midpoint of bucket `idx` (in the same unit as recorded values).
#[inline]
fn bucket_midpoint(idx: usize) -> f64 {
    let (lo, hi) = bucket_bounds(idx);
    0.5 * (lo as f64 + hi as f64)
}

/// Summary statistics extracted from a histogram or window snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct HistogramSnapshot {
    pub count: u64,
    pub sum: u64,
    pub min: u64,
    pub max: u64,
    pub mean: f64,
    pub p50: f64,
    pub p90: f64,
    pub p95: f64,
    pub p99: f64,
    pub p999: f64,
}

/// Non-atomic fixed-bucket HDR histogram for single-writer contexts.
#[derive(Clone, Debug)]
pub struct HdrHistogram {
    buckets: [u64; BUCKET_COUNT],
    count: u64,
    sum: u128,
    min: u64,
    max: u64,
}

impl Default for HdrHistogram {
    fn default() -> Self {
        Self::new()
    }
}

impl HdrHistogram {
    pub const fn new() -> Self {
        Self {
            buckets: [0; BUCKET_COUNT],
            count: 0,
            sum: 0,
            min: u64::MAX,
            max: 0,
        }
    }

    #[inline]
    pub fn record(&mut self, value: u64) {
        let idx = bucket_index(value);
        self.buckets[idx] += 1;
        self.count += 1;
        self.sum += value as u128;
        if value < self.min {
            self.min = value;
        }
        if value > self.max {
            self.max = value;
        }
    }

    pub fn merge(&mut self, other: &Self) {
        if other.count == 0 {
            return;
        }
        for (dst, src) in self.buckets.iter_mut().zip(other.buckets.iter()) {
            *dst += *src;
        }
        self.count += other.count;
        self.sum += other.sum;
        if other.min < self.min {
            self.min = other.min;
        }
        if other.max > self.max {
            self.max = other.max;
        }
    }

    pub fn reset(&mut self) {
        self.buckets.fill(0);
        self.count = 0;
        self.sum = 0;
        self.min = u64::MAX;
        self.max = 0;
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    pub fn min(&self) -> u64 {
        if self.count == 0 { 0 } else { self.min }
    }

    pub fn max(&self) -> u64 {
        self.max
    }

    pub fn mean(&self) -> f64 {
        if self.count == 0 { 0.0 } else { self.sum as f64 / self.count as f64 }
    }

    /// Compute quantile `q` in `[0.0, 1.0]` (e.g. `0.99` for p99).
    pub fn quantile(&self, q: f64) -> f64 {
        compute_quantile(&self.buckets, self.count, self.min, self.max, q)
    }

    /// Percentile `p` in `[0.0, 100.0]` (e.g. `99.0` for p99).
    pub fn percentile(&self, p: f64) -> f64 {
        self.quantile((p / 100.0).clamp(0.0, 1.0))
    }

    pub fn snapshot(&self) -> HistogramSnapshot {
        build_snapshot(&self.buckets, self.count, self.sum, self.min, self.max)
    }

    pub fn snapshot_and_reset(&mut self) -> HistogramSnapshot {
        let snap = self.snapshot();
        self.reset();
        snap
    }
}

/// Lock-free atomic HDR histogram safe for concurrent tick-thread writes and scraper reads.
pub struct AtomicHdrHistogram {
    buckets: [AtomicU64; BUCKET_COUNT],
    sum: AtomicU64,
    min: AtomicU64,
    max: AtomicU64,
}

impl Default for AtomicHdrHistogram {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomicHdrHistogram {
    pub const fn new() -> Self {
        #[allow(clippy::declare_interior_mutable_const)]
        const ZERO: AtomicU64 = AtomicU64::new(0);
        Self {
            buckets: [ZERO; BUCKET_COUNT],
            sum: AtomicU64::new(0),
            min: AtomicU64::new(u64::MAX),
            max: AtomicU64::new(0),
        }
    }

    /// Record a single sample in nanoseconds (or microseconds). Lock-free, zero allocations.
    #[inline]
    pub fn record(&self, value: u64) {
        let idx = bucket_index(value);
        self.buckets[idx].fetch_add(1, Ordering::Relaxed);
        self.sum.fetch_add(value, Ordering::Relaxed);
        if value < self.min.load(Ordering::Relaxed) {
            self.min.fetch_min(value, Ordering::Relaxed);
        }
        if value > self.max.load(Ordering::Relaxed) {
            self.max.fetch_max(value, Ordering::Relaxed);
        }
    }

    pub fn count(&self) -> u64 {
        self.buckets.iter().map(|b| b.load(Ordering::Relaxed)).sum()
    }

    /// Read current histogram quantiles without resetting.
    pub fn snapshot(&self) -> HistogramSnapshot {
        let mut local = [0u64; BUCKET_COUNT];
        let mut total = 0u64;
        for (dst, src) in local.iter_mut().zip(self.buckets.iter()) {
            let v = src.load(Ordering::Relaxed);
            *dst = v;
            total += v;
        }
        let sum = self.sum.load(Ordering::Relaxed) as u128;
        let min = self.min.load(Ordering::Relaxed);
        let max = self.max.load(Ordering::Relaxed);
        build_snapshot(&local, total, sum, min, max)
    }

    /// Atomically drain every bucket and counter to produce an exact window snapshot.
    pub fn snapshot_and_reset(&self) -> HistogramSnapshot {
        let mut local = [0u64; BUCKET_COUNT];
        let mut total = 0u64;
        for (dst, src) in local.iter_mut().zip(self.buckets.iter()) {
            let v = src.swap(0, Ordering::Relaxed);
            *dst = v;
            total += v;
        }
        let sum = self.sum.swap(0, Ordering::Relaxed) as u128;
        let min = self.min.swap(u64::MAX, Ordering::Relaxed);
        let max = self.max.swap(0, Ordering::Relaxed);
        build_snapshot(&local, total, sum, min, max)
    }
}

fn build_snapshot(buckets: &[u64; BUCKET_COUNT], count: u64, sum: u128, min: u64, max: u64) -> HistogramSnapshot {
    if count == 0 {
        return HistogramSnapshot::default();
    }
    let clamped_min = if min == u64::MAX { 0 } else { min };
    HistogramSnapshot {
        count,
        sum: sum.min(u64::MAX as u128) as u64,
        min: clamped_min,
        max,
        mean: sum as f64 / count as f64,
        p50: compute_quantile(buckets, count, clamped_min, max, 0.50),
        p90: compute_quantile(buckets, count, clamped_min, max, 0.90),
        p95: compute_quantile(buckets, count, clamped_min, max, 0.95),
        p99: compute_quantile(buckets, count, clamped_min, max, 0.99),
        p999: compute_quantile(buckets, count, clamped_min, max, 0.999),
    }
}

fn compute_quantile(buckets: &[u64; BUCKET_COUNT], count: u64, min: u64, max: u64, q: f64) -> f64 {
    if count == 0 {
        return 0.0;
    }
    let q = q.clamp(0.0, 1.0);
    if q == 0.0 {
        return min as f64;
    }
    let target = ((q * count as f64).ceil() as u64).max(1).min(count);
    let mut running = 0u64;
    for (idx, &c) in buckets.iter().enumerate() {
        if c == 0 {
            continue;
        }
        running += c;
        if running >= target {
            let mid = bucket_midpoint(idx);
            return mid.clamp(min as f64, max.max(min) as f64);
        }
    }
    max as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_mapping_monotonic_and_bounded() {
        let mut prev = 0usize;
        for v in [0, 1, 15, 16, 17, 31, 32, 100, 1_000, 50_000, 1_000_000, 50_000_000, 10_000_000_000] {
            let idx = bucket_index(v);
            assert!(idx >= prev);
            assert!(idx < BUCKET_COUNT);
            let (lo, hi) = bucket_bounds(idx);
            if idx < BUCKET_COUNT - 1 {
                assert!(v >= lo && v <= hi, "v={v} not in [{lo}, {hi}]");
            }
            prev = idx;
        }
    }

    #[test]
    fn percentiles_within_bucket_resolution() {
        let mut h = HdrHistogram::new();
        for i in 1..=10_000u64 {
            h.record(i * 1_000); // 1 us .. 10_000 us
        }
        let s = h.snapshot();
        assert_eq!(s.count, 10_000);
        assert_eq!(s.min, 1_000);
        assert_eq!(s.max, 10_000_000);
        // Bucket resolution is <= 6.25%, so assert within 7% of true uniform percentiles.
        assert!((s.p50 - 5_000_000.0).abs() / 5_000_000.0 < 0.07);
        assert!((s.p90 - 9_000_000.0).abs() / 9_000_000.0 < 0.07);
        assert!((s.p95 - 9_500_000.0).abs() / 9_500_000.0 < 0.07);
        assert!((s.p99 - 9_900_000.0).abs() / 9_900_000.0 < 0.07);
        assert!((s.p999 - 9_990_000.0).abs() / 9_990_000.0 < 0.07);
    }

    #[test]
    fn atomic_snapshot_and_reset_drains() {
        let h = AtomicHdrHistogram::new();
        h.record(500);
        h.record(1500);
        let s1 = h.snapshot_and_reset();
        assert_eq!(s1.count, 2);
        assert_eq!(s1.min, 500);
        assert_eq!(s1.max, 1500);
        let s2 = h.snapshot_and_reset();
        assert_eq!(s2.count, 0);
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn bucket_bounds_out_of_range_never_panics() {
        assert_eq!(bucket_bounds(BUCKET_COUNT), (u64::MAX, u64::MAX));
        assert_eq!(bucket_bounds(960), (u64::MAX, u64::MAX));
        assert_eq!(bucket_bounds(usize::MAX), (u64::MAX, u64::MAX));
        let (lo, hi) = bucket_bounds(BUCKET_COUNT - 1);
        assert!(lo <= hi && lo > 0);
    }
}
