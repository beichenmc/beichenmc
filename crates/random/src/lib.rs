//! Vanilla 26.1.2 RNG ports.
//!
//! - `RandomSource` / `BitRandomSource` — `RandomSource`,
//!   `BitRandomSource`
//! - `LegacyRandomSource` — `LegacyRandomSource`
//! - `SingleThreadedRandomSource` — `SingleThreadedRandomSource`
//! - `Xoroshiro128PlusPlus` / `XoroshiroRandomSource` — the xoroshiro files
//! - `RandomSupport` — `RandomSupport` (mixStafford13, 128-bit seeds, MD5)
//! - `PositionalRandomFactory` — `PositionalRandomFactory`
//! - `WorldgenRandom` — `WorldgenRandom`
//! - `MarsagliaPolarGaussian` — `MarsagliaPolarGaussian`
//! - `GameRng` (`game`) — the seedable *gameplay* stream (not a vanilla
//!   port; the one place every non-port-exact random draw comes from).

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::panic::Location;
use std::sync::OnceLock;

pub mod game;

pub use game::GameRng;

/// Parity tracing for `parity-probe` (feature `draw-trace`): every public draw of `LegacyRandomSource` is one line of
/// `$BEICHEN_RNG_TRACE`, `<kind> <value> <file>:<line>` with the caller's location, and `case N` marks each harness case.
/// Without the variable nothing is written. The oracle's `PARITY_RNG_TRACE` writes the same kinds of line.
#[cfg(feature = "draw-trace")]
pub mod draw_trace {
    use std::fmt::Display;
    use std::fs::File;
    use std::io::Write;
    use std::panic::Location;
    use std::sync::{LazyLock, Mutex};

    static SINK: LazyLock<Option<Mutex<File>>> = LazyLock::new(|| {
        std::env::var_os("BEICHEN_RNG_TRACE")
            .map(|path| Mutex::new(File::create(path).expect("BEICHEN_RNG_TRACE is not writable")))
    });

    /// One draw, attributed to the caller of the `LegacyRandomSource` method that took it.
    #[track_caller]
    pub fn draw(kind: &str, value: impl Display) {
        if let Some(file) = SINK.as_ref() {
            let at = Location::caller();
            let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writeln!(file, "{kind} {value} {}:{}", at.file(), at.line());
        }
    }

    /// The `case N` marker, numbered as the harness numbers its cases.
    pub fn case(index: usize) {
        if let Some(file) = SINK.as_ref() {
            let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writeln!(file, "case {index}");
        }
    }
}

/// `BitRandomSource.FLOAT_MULTIPLIER` (`BitRandomSource`).
pub const FLOAT_MULTIPLIER: f32 = 5.9604645E-8;
/// `BitRandomSource.DOUBLE_MULTIPLIER` (`BitRandomSource`).
pub const DOUBLE_MULTIPLIER: f64 = 1.1102230246251565E-16;

const LCG_MULT: u64 = 25214903917;
const LCG_ADD: u64 = 11;
const LCG_MASK: u64 = (1 << 48) - 1;

/// `RandomSupport.GOLDEN_RATIO_64` (`RandomSupport`).
pub const GOLDEN_RATIO_64: i64 = -7046029254386353131;
/// `RandomSupport.SILVER_RATIO_64` (`RandomSupport`).
pub const SILVER_RATIO_64: i64 = 7640891576956012809;

/// Java `String.hashCode` over UTF-16 code units.
/// Used by `LegacyPositionalRandomFactory.fromHashOf` (`LegacyRandomSource`).
pub fn java_string_hash(s: &str) -> i32 {
    let mut h: i32 = 0;
    for c in s.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(c as i32);
    }
    h
}

/// `Mth.getSeed` (`Mth`).
/// `x * 3129871` is 32-bit Java int multiply; `z * 116129781L` is long.
pub fn block_seed(x: i32, y: i32, z: i32) -> i64 {
    let mut seed = (x.wrapping_mul(3129871) as i64)
        ^ (z as i64).wrapping_mul(116129781)
        ^ (y as i64);
    seed = seed
        .wrapping_mul(seed)
        .wrapping_mul(42317861)
        .wrapping_add(seed.wrapping_mul(11));
    seed >> 16
}

// ---------------------------------------------------------------------------
// RandomSupport
// ---------------------------------------------------------------------------

/// `RandomSupport.Seed128bit` (`RandomSupport`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seed128bit {
    pub seed_lo: i64,
    pub seed_hi: i64,
}

impl Seed128bit {
    pub fn new(seed_lo: i64, seed_hi: i64) -> Self {
        Self { seed_lo, seed_hi }
    }

    /// `Seed128bit.xor(long, long)` (`RandomSupport`).
    pub fn xor(self, lo: i64, hi: i64) -> Self {
        Self {
            seed_lo: self.seed_lo ^ lo,
            seed_hi: self.seed_hi ^ hi,
        }
    }

    /// `Seed128bit.mixed` (`RandomSupport`).
    pub fn mixed(self) -> Self {
        Self {
            seed_lo: mix_stafford13(self.seed_lo),
            seed_hi: mix_stafford13(self.seed_hi),
        }
    }
}

/// `RandomSupport.mixStafford13` (`RandomSupport`).
pub fn mix_stafford13(mut z: i64) -> i64 {
    z = (z ^ ((z as u64) >> 30) as i64).wrapping_mul(-4658895280553007687);
    z = (z ^ ((z as u64) >> 27) as i64).wrapping_mul(-7723592293110705685);
    z ^ ((z as u64) >> 31) as i64
}

/// `RandomSupport.upgradeSeedTo128bitUnmixed` (`RandomSupport`).
pub fn upgrade_seed_to_128bit_unmixed(legacy_seed: i64) -> Seed128bit {
    let low = legacy_seed ^ SILVER_RATIO_64;
    let high = low.wrapping_add(GOLDEN_RATIO_64);
    Seed128bit::new(low, high)
}

/// `RandomSupport.upgradeSeedTo128bit` (`RandomSupport`).
pub fn upgrade_seed_to_128bit(legacy_seed: i64) -> Seed128bit {
    upgrade_seed_to_128bit_unmixed(legacy_seed).mixed()
}

/// `RandomSupport.seedFromHashOf` (`RandomSupport`).
/// Guava `Hashing.md5().hashString(input, UTF_8)` then `Longs.fromBytes` (BE).
pub fn seed_from_hash_of(input: &str) -> Seed128bit {
    let hash = md5(input.as_bytes());
    let hash_lo = i64::from_be_bytes(hash[0..8].try_into().unwrap());
    let hash_hi = i64::from_be_bytes(hash[8..16].try_into().unwrap());
    Seed128bit::new(hash_lo, hash_hi)
}

/// `RandomSequences.createSequence` (`RandomSequences`) and `RandomSequence.createSequence`
/// (`RandomSequence`): the seed is the world seed (when `include_world_seed`, else 0) XOR `salt`, upgraded
/// to 128 bits, XORed with the hash of `key` (when `include_sequence_id`).
pub fn named_sequence(key: &str, world_seed: i64, salt: i32, include_world_seed: bool, include_sequence_id: bool) -> XoroshiroRandomSource {
    let seed = (if include_world_seed { world_seed } else { 0 }) ^ i64::from(salt);
    let mut seed128 = upgrade_seed_to_128bit_unmixed(seed);
    if include_sequence_id {
        let key_seed = seed_from_hash_of(key);
        seed128 = seed128.xor(key_seed.seed_lo, key_seed.seed_hi);
    }
    XoroshiroRandomSource::from_seed128(seed128.mixed())
}

/// RFC 1321 MD5. Matches Guava `Hashing.md5()` over raw bytes.
fn md5(data: &[u8]) -> [u8; 16] {
    fn f(x: u32, y: u32, z: u32) -> u32 {
        (x & y) | (!x & z)
    }
    fn g(x: u32, y: u32, z: u32) -> u32 {
        (x & z) | (y & !z)
    }
    fn h(x: u32, y: u32, z: u32) -> u32 {
        x ^ y ^ z
    }
    fn md5_i(x: u32, y: u32, z: u32) -> u32 {
        y ^ (x | !z)
    }

    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let mut a = a0;
        let mut b = b0;
        let mut c = c0;
        let mut d = d0;
        for i in 0..64 {
            let (fval, gidx) = if i < 16 {
                (f(b, c, d), i)
            } else if i < 32 {
                (g(b, c, d), (5 * i + 1) % 16)
            } else if i < 48 {
                (h(b, c, d), (3 * i + 5) % 16)
            } else {
                (md5_i(b, c, d), (7 * i) % 16)
            };
            let fval = fval
                .wrapping_add(a)
                .wrapping_add(K[i])
                .wrapping_add(m[gidx]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(fval.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

// ---------------------------------------------------------------------------
// Marsaglia polar gaussian (Math.log / Math.sqrt via libm-equivalent std)
// ---------------------------------------------------------------------------

/// `MarsagliaPolarGaussian` (`MarsagliaPolarGaussian`).
/// `Math.log` / `Math.sqrt` are IEEE operations; `f64::{ln,sqrt}` match HotSpot
/// for the values this sampler produces on this toolchain.
#[derive(Clone, Copy, Debug)]
struct Gaussian {
    next_next: f64,
    have_next: bool,
}

impl Gaussian {
    fn new() -> Self {
        Self {
            next_next: 0.0,
            have_next: false,
        }
    }

    fn reset(&mut self) {
        self.have_next = false;
    }
}

fn gaussian_step(have_next: &mut bool, next_next: &mut f64, x: f64, y: f64) -> Option<f64> {
    if *have_next {
        *have_next = false;
        return Some(*next_next);
    }
    let radius_squared = x * x + y * y;
    if radius_squared >= 1.0 || radius_squared == 0.0 {
        return None;
    }
    let multiplier = (-2.0 * radius_squared.ln() / radius_squared).sqrt();
    *next_next = y * multiplier;
    *have_next = true;
    Some(x * multiplier)
}

// ---------------------------------------------------------------------------
// RandomSource enum
// ---------------------------------------------------------------------------

/// Vanilla `RandomSource` (`RandomSource`).
#[derive(Clone, Copy, Debug)]
pub enum RandomSource {
    Legacy(LegacyRandomSource),
    SingleThreaded(SingleThreadedRandomSource),
    Xoroshiro(XoroshiroRandomSource),
}

impl RandomSource {
    /// `RandomSource.create(long)` → `LegacyRandomSource` (`RandomSource`).
    pub fn create(seed: i64) -> Self {
        Self::Legacy(LegacyRandomSource::new(seed))
    }

    pub fn xoroshiro(seed: i64) -> Self {
        Self::Xoroshiro(XoroshiroRandomSource::new(seed))
    }

    pub fn fork(&mut self) -> Self {
        match self {
            Self::Legacy(r) => r.fork(),
            Self::SingleThreaded(r) => r.fork(),
            Self::Xoroshiro(r) => r.fork(),
        }
    }

    pub fn fork_positional(&mut self) -> PositionalRandomFactory {
        match self {
            Self::Legacy(r) => r.fork_positional(),
            Self::SingleThreaded(r) => r.fork_positional(),
            Self::Xoroshiro(r) => r.fork_positional(),
        }
    }

    pub fn set_seed(&mut self, seed: i64) {
        match self {
            Self::Legacy(r) => r.set_seed(seed),
            Self::SingleThreaded(r) => r.set_seed(seed),
            Self::Xoroshiro(r) => r.set_seed(seed),
        }
    }

    pub fn next_int(&mut self) -> i32 {
        match self {
            Self::Legacy(r) => r.next_int(),
            Self::SingleThreaded(r) => r.next_int(),
            Self::Xoroshiro(r) => r.next_int(),
        }
    }

    /// `RandomSource.nextInt(bound)` / `BitRandomSource.nextInt`.
    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        match self {
            Self::Legacy(r) => r.next_int_bound(bound),
            Self::SingleThreaded(r) => r.next_int_bound(bound),
            Self::Xoroshiro(r) => r.next_int_bound(bound),
        }
    }

    pub fn next_long(&mut self) -> i64 {
        match self {
            Self::Legacy(r) => r.next_long(),
            Self::SingleThreaded(r) => r.next_long(),
            Self::Xoroshiro(r) => r.next_long(),
        }
    }

    pub fn next_boolean(&mut self) -> bool {
        match self {
            Self::Legacy(r) => r.next_boolean(),
            Self::SingleThreaded(r) => r.next_boolean(),
            Self::Xoroshiro(r) => r.next_boolean(),
        }
    }

    pub fn next_float(&mut self) -> f32 {
        match self {
            Self::Legacy(r) => r.next_float(),
            Self::SingleThreaded(r) => r.next_float(),
            Self::Xoroshiro(r) => r.next_float(),
        }
    }

    pub fn next_double(&mut self) -> f64 {
        match self {
            Self::Legacy(r) => r.next_double(),
            Self::SingleThreaded(r) => r.next_double(),
            Self::Xoroshiro(r) => r.next_double(),
        }
    }

    pub fn next_gaussian(&mut self) -> f64 {
        match self {
            Self::Legacy(r) => r.next_gaussian(),
            Self::SingleThreaded(r) => r.next_gaussian(),
            Self::Xoroshiro(r) => r.next_gaussian(),
        }
    }

    pub fn consume_count(&mut self, rounds: i32) {
        match self {
            Self::Legacy(r) => r.consume_count(rounds),
            Self::SingleThreaded(r) => r.consume_count(rounds),
            Self::Xoroshiro(r) => r.consume_count(rounds),
        }
    }

    /// `BitRandomSource.next(bits)` for LCG sources; xoroshiro uses the
    /// `WorldgenRandom` fallback `(int)(nextLong() >>> 64-bits)`.
    pub fn next_bits(&mut self, bits: u32) -> i32 {
        match self {
            Self::Legacy(r) => r.next(bits),
            Self::SingleThreaded(r) => r.next(bits),
            Self::Xoroshiro(r) => (r.next_long() as u64 >> (64 - bits)) as i32,
        }
    }

    pub fn is_legacy(&self) -> bool {
        matches!(self, Self::Legacy(_) | Self::SingleThreaded(_))
    }
}

// ---------------------------------------------------------------------------
// Legacy / single-threaded LCG
// ---------------------------------------------------------------------------

fn lcg_next(seed: &mut u64, bits: u32) -> i32 {
    *seed = seed.wrapping_mul(LCG_MULT).wrapping_add(LCG_ADD) & LCG_MASK;
    (*seed >> (48 - bits)) as i32
}

fn bit_next_int_bound(next: &mut impl FnMut(u32) -> i32, bound: i32) -> i32 {
    // `BitRandomSource.nextInt` (`BitRandomSource`).
    if bound <= 0 {
        panic!("Bound must be positive");
    }
    if bound & (bound - 1) == 0 {
        return ((bound as i64).wrapping_mul(next(31) as i64) >> 31) as i32;
    }
    loop {
        let sample = next(31);
        let modulo = sample % bound;
        if sample.wrapping_sub(modulo).wrapping_add(bound - 1) >= 0 {
            return modulo;
        }
    }
}

fn bit_next_long(next: &mut impl FnMut(u32) -> i32) -> i64 {
    // `BitRandomSource.nextLong` (`BitRandomSource`): signed add.
    let upper = next(32) as i64;
    let lower = next(32) as i64;
    (upper << 32).wrapping_add(lower)
}

fn bit_next_double(next: &mut impl FnMut(u32) -> i32) -> f64 {
    let upper = next(26) as i64;
    let lower = next(27) as i64;
    let combined = (upper << 27).wrapping_add(lower);
    combined as f64 * DOUBLE_MULTIPLIER
}

/// `LegacyRandomSource` (`LegacyRandomSource`). `Copy` so callers can
/// split-borrow the seed (vanilla `Level.random` is a single instance on the
/// level, and world tick code copies it off the host to avoid double borrows).
#[derive(Clone, Copy, Debug)]
pub struct LegacyRandomSource {
    seed: u64,
    gaussian: Gaussian,
}

impl LegacyRandomSource {
    /// `LegacyRandomSource(long)` (`LegacyRandomSource`).
    pub fn new(seed: i64) -> Self {
        let mut r = Self {
            seed: 0,
            gaussian: Gaussian::new(),
        };
        r.set_seed(seed);
        r
    }

    pub fn set_seed(&mut self, seed: i64) {
        self.seed = (seed as u64 ^ LCG_MULT) & LCG_MASK;
        self.gaussian.reset();
    }

    /// `BitRandomSource.next(bits)` (`LegacyRandomSource`).
    pub fn next(&mut self, bits: u32) -> i32 {
        lcg_next(&mut self.seed, bits)
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_int(&mut self) -> i32 {
        let value = self.next(32);
        #[cfg(feature = "draw-trace")]
        draw_trace::draw("int", value);
        value
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        let value = bit_next_int_bound(&mut |b| self.next(b), bound);
        #[cfg(feature = "draw-trace")]
        draw_trace::draw("intb", format_args!("{bound}:{value}"));
        value
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_long(&mut self) -> i64 {
        let value = bit_next_long(&mut |b| self.next(b));
        #[cfg(feature = "draw-trace")]
        draw_trace::draw("long", value);
        value
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_boolean(&mut self) -> bool {
        let value = self.next(1) != 0;
        #[cfg(feature = "draw-trace")]
        draw_trace::draw("bool", value);
        value
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_float(&mut self) -> f32 {
        let value = self.next(24) as f32 * FLOAT_MULTIPLIER;
        #[cfg(feature = "draw-trace")]
        draw_trace::draw("float", value.to_bits() as i32);
        value
    }

    #[cfg_attr(feature = "draw-trace", track_caller)]
    pub fn next_double(&mut self) -> f64 {
        let value = bit_next_double(&mut |b| self.next(b));
        #[cfg(feature = "draw-trace")]
        draw_trace::draw("double", value.to_bits() as i64);
        value
    }

    pub fn next_gaussian(&mut self) -> f64 {
        if self.gaussian.have_next {
            self.gaussian.have_next = false;
            return self.gaussian.next_next;
        }
        loop {
            let x = 2.0 * self.next_double() - 1.0;
            let y = 2.0 * self.next_double() - 1.0;
            if let Some(v) = gaussian_step(
                &mut self.gaussian.have_next,
                &mut self.gaussian.next_next,
                x,
                y,
            ) {
                return v;
            }
        }
    }

    pub fn consume_count(&mut self, rounds: i32) {
        for _ in 0..rounds {
            self.next_int();
        }
    }

    pub fn fork(&mut self) -> RandomSource {
        RandomSource::Legacy(LegacyRandomSource::new(self.next_long()))
    }

    pub fn fork_positional(&mut self) -> PositionalRandomFactory {
        PositionalRandomFactory::legacy(self.next_long())
    }
}

/// `SingleThreadedRandomSource` (`SingleThreadedRandomSource`).
#[derive(Clone, Copy, Debug)]
pub struct SingleThreadedRandomSource {
    inner: LegacyRandomSource,
}

impl SingleThreadedRandomSource {
    pub fn new(seed: i64) -> Self {
        Self {
            inner: LegacyRandomSource::new(seed),
        }
    }

    pub fn set_seed(&mut self, seed: i64) {
        self.inner.set_seed(seed);
    }
    pub fn next(&mut self, bits: u32) -> i32 {
        self.inner.next(bits)
    }
    pub fn next_int(&mut self) -> i32 {
        self.inner.next_int()
    }
    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        self.inner.next_int_bound(bound)
    }
    pub fn next_long(&mut self) -> i64 {
        self.inner.next_long()
    }
    pub fn next_boolean(&mut self) -> bool {
        self.inner.next_boolean()
    }
    pub fn next_float(&mut self) -> f32 {
        self.inner.next_float()
    }
    pub fn next_double(&mut self) -> f64 {
        self.inner.next_double()
    }
    pub fn next_gaussian(&mut self) -> f64 {
        self.inner.next_gaussian()
    }
    pub fn consume_count(&mut self, rounds: i32) {
        self.inner.consume_count(rounds);
    }
    pub fn fork(&mut self) -> RandomSource {
        RandomSource::SingleThreaded(SingleThreadedRandomSource::new(self.next_long()))
    }
    pub fn fork_positional(&mut self) -> PositionalRandomFactory {
        // `SingleThreadedRandomSource.forkPositional` returns Legacy factory
        // (`SingleThreadedRandomSource`).
        PositionalRandomFactory::legacy(self.next_long())
    }
}

// ---------------------------------------------------------------------------
// Xoroshiro
// ---------------------------------------------------------------------------

/// `Xoroshiro128PlusPlus` (`Xoroshiro128PlusPlus`).
#[derive(Clone, Copy, Debug)]
pub struct Xoroshiro128PlusPlus {
    seed_lo: i64,
    seed_hi: i64,
}

impl Xoroshiro128PlusPlus {
    /// The two state words, low then high — `Xoroshiro128PlusPlus.CODEC`
    /// writes `LongStream.of(seedLo, seedHi)` (`Xoroshiro128PlusPlus`).
    pub fn seed_words(&self) -> (i64, i64) {
        (self.seed_lo, self.seed_hi)
    }

    pub fn from_seed128(seed: Seed128bit) -> Self {
        Self::new(seed.seed_lo, seed.seed_hi)
    }

    pub fn new(mut seed_lo: i64, mut seed_hi: i64) -> Self {
        if (seed_lo | seed_hi) == 0 {
            seed_lo = GOLDEN_RATIO_64;
            seed_hi = SILVER_RATIO_64;
        }
        Self { seed_lo, seed_hi }
    }

    /// `Xoroshiro128PlusPlus.nextLong` (`Xoroshiro128PlusPlus`).
    pub fn next_long(&mut self) -> i64 {
        let s0 = self.seed_lo as u64;
        let mut s1 = self.seed_hi as u64;
        let result = s0.wrapping_add(s1).rotate_left(17).wrapping_add(s0);
        s1 ^= s0;
        self.seed_lo = (s0.rotate_left(49) ^ s1 ^ (s1 << 21)) as i64;
        self.seed_hi = s1.rotate_left(28) as i64;
        result as i64
    }
}

/// `XoroshiroRandomSource` (`XoroshiroRandomSource`).
#[derive(Clone, Copy, Debug)]
pub struct XoroshiroRandomSource {
    rng: Xoroshiro128PlusPlus,
    gaussian: Gaussian,
}

impl XoroshiroRandomSource {
    pub fn new(seed: i64) -> Self {
        Self::from_seed128(upgrade_seed_to_128bit(seed))
    }

    pub fn from_seed128(seed: Seed128bit) -> Self {
        Self {
            rng: Xoroshiro128PlusPlus::from_seed128(seed),
            gaussian: Gaussian::new(),
        }
    }

    /// The generator's two state words (`Xoroshiro128PlusPlus.CODEC`).
    pub fn seed_words(&self) -> (i64, i64) {
        self.rng.seed_words()
    }

    pub fn from_lo_hi(seed_lo: i64, seed_hi: i64) -> Self {
        Self {
            rng: Xoroshiro128PlusPlus::new(seed_lo, seed_hi),
            gaussian: Gaussian::new(),
        }
    }

    pub fn set_seed(&mut self, seed: i64) {
        self.rng = Xoroshiro128PlusPlus::from_seed128(upgrade_seed_to_128bit(seed));
        self.gaussian.reset();
    }

    pub fn next_int(&mut self) -> i32 {
        self.rng.next_long() as i32
    }

    /// Lemire-method `nextInt(bound)` (`XoroshiroRandomSource`).
    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        if bound <= 0 {
            panic!("Bound must be positive");
        }
        let bound_u = bound as u32 as u64;
        let mut random_bits = self.next_int() as u32 as u64;
        let mut multiplied = random_bits.wrapping_mul(bound_u);
        let mut fractional = multiplied & 0xFFFF_FFFF;
        if fractional < bound_u {
            let remainder = (!bound as u32).wrapping_add(1) % bound as u32;
            let unbiased = remainder as u64;
            while fractional < unbiased {
                random_bits = self.next_int() as u32 as u64;
                multiplied = random_bits.wrapping_mul(bound_u);
                fractional = multiplied & 0xFFFF_FFFF;
            }
        }
        (multiplied >> 32) as i32
    }

    pub fn next_long(&mut self) -> i64 {
        self.rng.next_long()
    }

    pub fn next_boolean(&mut self) -> bool {
        (self.rng.next_long() & 1) != 0
    }

    fn next_bits(&mut self, bits: u32) -> u64 {
        (self.rng.next_long() as u64) >> (64 - bits)
    }

    pub fn next_float(&mut self) -> f32 {
        self.next_bits(24) as f32 * FLOAT_MULTIPLIER
    }

    pub fn next_double(&mut self) -> f64 {
        self.next_bits(53) as f64 * DOUBLE_MULTIPLIER
    }

    pub fn next_gaussian(&mut self) -> f64 {
        if self.gaussian.have_next {
            self.gaussian.have_next = false;
            return self.gaussian.next_next;
        }
        loop {
            let x = 2.0 * self.next_double() - 1.0;
            let y = 2.0 * self.next_double() - 1.0;
            if let Some(v) = gaussian_step(
                &mut self.gaussian.have_next,
                &mut self.gaussian.next_next,
                x,
                y,
            ) {
                return v;
            }
        }
    }

    pub fn consume_count(&mut self, rounds: i32) {
        for _ in 0..rounds {
            self.rng.next_long();
        }
    }

    pub fn fork(&mut self) -> RandomSource {
        RandomSource::Xoroshiro(XoroshiroRandomSource::from_lo_hi(
            self.rng.next_long(),
            self.rng.next_long(),
        ))
    }

    pub fn fork_positional(&mut self) -> PositionalRandomFactory {
        PositionalRandomFactory::xoroshiro(self.rng.next_long(), self.rng.next_long())
    }
}

// ---------------------------------------------------------------------------
// PositionalRandomFactory
// ---------------------------------------------------------------------------

/// `PositionalRandomFactory` (`PositionalRandomFactory`).
#[derive(Clone, Copy, Debug)]
pub enum PositionalRandomFactory {
    Legacy { seed: i64 },
    Xoroshiro { seed_lo: i64, seed_hi: i64 },
}

impl PositionalRandomFactory {
    pub fn legacy(seed: i64) -> Self {
        Self::Legacy { seed }
    }

    pub fn xoroshiro(seed_lo: i64, seed_hi: i64) -> Self {
        Self::Xoroshiro { seed_lo, seed_hi }
    }

    /// `at(x, y, z)` (`LegacyRandomSource`, `XoroshiroRandomSource`).
    pub fn at(&self, x: i32, y: i32, z: i32) -> RandomSource {
        let positional = block_seed(x, y, z);
        match *self {
            Self::Legacy { seed } => {
                RandomSource::Legacy(LegacyRandomSource::new(positional ^ seed))
            }
            Self::Xoroshiro { seed_lo, seed_hi } => RandomSource::Xoroshiro(
                XoroshiroRandomSource::from_lo_hi(positional ^ seed_lo, seed_hi),
            ),
        }
    }

    /// `fromHashOf(String)` (`LegacyRandomSource`, `XoroshiroRandomSource`).
    pub fn from_hash_of(&self, name: &str) -> RandomSource {
        match *self {
            Self::Legacy { seed } => {
                let positional = java_string_hash(name) as i64;
                RandomSource::Legacy(LegacyRandomSource::new(positional ^ seed))
            }
            Self::Xoroshiro { seed_lo, seed_hi } => {
                let hashed = seed_from_hash_of(name);
                RandomSource::Xoroshiro(XoroshiroRandomSource::from_seed128(
                    hashed.xor(seed_lo, seed_hi),
                ))
            }
        }
    }

    /// `fromHashOf(Identifier)` — `name.toString()` is `namespace:path`.
    pub fn from_hash_of_id(&self, identifier: &str) -> RandomSource {
        self.from_hash_of(identifier)
    }

    pub fn from_seed(&self, seed: i64) -> RandomSource {
        match *self {
            Self::Legacy { .. } => RandomSource::Legacy(LegacyRandomSource::new(seed)),
            Self::Xoroshiro { seed_lo, seed_hi } => RandomSource::Xoroshiro(
                XoroshiroRandomSource::from_lo_hi(seed ^ seed_lo, seed ^ seed_hi),
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// WorldgenRandom
// ---------------------------------------------------------------------------

/// `WorldgenRandom.Algorithm` (`WorldgenRandom`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldgenAlgorithm {
    Legacy,
    Xoroshiro,
}

impl WorldgenAlgorithm {
    pub fn new_instance(self, seed: i64) -> RandomSource {
        match self {
            Self::Legacy => RandomSource::create(seed),
            Self::Xoroshiro => RandomSource::xoroshiro(seed),
        }
    }
}

/// `WorldgenRandom` (`WorldgenRandom`).
#[derive(Clone, Copy, Debug)]
pub struct WorldgenRandom {
    inner: RandomSource,
    pub count: i32,
}

// ---------------------------------------------------------------------------
// Draw hook (feature-trace `D` lines)
// ---------------------------------------------------------------------------
//
// The deep feature trace (`crates/worldgen/src/feature/trace.rs`) needs one
// hook per raw `WorldgenRandom.next(bits)` draw, exactly like the Java probe
// patches `WorldgenRandom`.  Installing the hook is a one-way
// switch (trace mode never turns off), so a relaxed atomic load is the only
// cost on the normal path; `MC_RANDOM_SITE` carries the feature call site
// (`#[track_caller]` on the worldgen `FeatureRng` methods) so the trace can
// print `at=` without walking the stack on every draw.

/// `fn(bits, value, count)` — set by `worldgen::feature::trace`, read in [`WorldgenRandom::next`].
static MC_RANDOM_DRAW_HOOK: OnceLock<fn(u32, i32, i32)> = OnceLock::new();

// The worldgen call site of the next draw, if a `#[track_caller]` caller set it.
thread_local! {
    static MC_RANDOM_SITE: Cell<Option<(&'static str, u32)>> = const { Cell::new(None) };
}

/// Install the `WorldgenRandom.next` draw hook. First call wins.
pub fn set_draw_hook(hook: fn(u32, i32, i32)) {
    let _ = MC_RANDOM_DRAW_HOOK.set(hook);
}

/// Record the `#[track_caller]` site of the current draw (`file:line`).
pub fn note_site(site: &'static Location<'static>) {
    MC_RANDOM_SITE.with(|cell| cell.set(Some((site.file(), site.line()))));
}

/// The site recorded by [`note_site`] since the last draw, if any.
pub fn site() -> Option<(&'static str, u32)> {
    MC_RANDOM_SITE.with(|cell| cell.get())
}

#[inline]
fn draw_hook() -> Option<fn(u32, i32, i32)> {
    MC_RANDOM_DRAW_HOOK.get().copied()
}

impl WorldgenRandom {
    pub fn new(inner: RandomSource) -> Self {
        Self { inner, count: 0 }
    }

    /// The wrapped source (`WorldgenRandom.randomSource`). Every `next*` call
    /// delegates to it, so handing it out keeps callers on the same stream —
    /// used by `FossilFeature.place`, which must pass the live source to
    /// `StructurePlaceSettings` (`FossilFeature`) exactly like
    /// vanilla's `WorldgenRandom` (a `RandomSource` subclass) does.
    pub fn inner(&self) -> &RandomSource {
        &self.inner
    }

    /// Mutable view of the wrapped source; see [`Self::inner`].
    pub fn inner_mut(&mut self) -> &mut RandomSource {
        &mut self.inner
    }

    /// The wrapped `LegacyRandomSource` when the source is legacy-backed
    /// (`WorldgenRandom` on `LegacyRandomSource`). Worldgen spawn code
    /// (`NaturalSpawner.spawnMobsForChunkGeneration`) takes the concrete
    /// legacy source; the seed state is the same object `setDecorationSeed`
    /// seeded (`WorldgenRandom.setDecorationSeed` delegates its `setSeed`).
    pub fn legacy_mut(&mut self) -> Option<&mut LegacyRandomSource> {
        match &mut self.inner {
            RandomSource::Legacy(r) => Some(r),
            _ => None,
        }
    }

    /// `WorldgenRandom.next(bits)` (`WorldgenRandom`).
    pub fn next(&mut self, bits: u32) -> i32 {
        self.count += 1;
        let value = if self.inner.is_legacy() {
            self.inner.next_bits(bits)
        } else {
            (self.inner.next_long() as u64 >> (64 - bits)) as i32
        };
        if let Some(hook) = draw_hook() {
            hook(bits, value, self.count);
        }
        value
    }

    pub fn next_int(&mut self) -> i32 {
        self.next(32)
    }

    pub fn next_int_bound(&mut self, bound: i32) -> i32 {
        bit_next_int_bound(&mut |b| self.next(b), bound)
    }

    pub fn next_long(&mut self) -> i64 {
        bit_next_long(&mut |b| self.next(b))
    }

    /// `BitRandomSource.nextBoolean` (`next(1) != 0`), the method a piece
    /// reaches on the `WorldgenRandom` it is handed (`WorldgenRandom extends
    /// LegacyRandomSource`): the top bit of one counted draw, not the
    /// Xoroshiro `nextBoolean` low bit.
    pub fn next_boolean(&mut self) -> bool {
        self.next(1) != 0
    }

    pub fn next_double(&mut self) -> f64 {
        bit_next_double(&mut |b| self.next(b))
    }

    pub fn next_float(&mut self) -> f32 {
        self.next(24) as f32 * FLOAT_MULTIPLIER
    }

    pub fn set_seed(&mut self, seed: i64) {
        self.inner.set_seed(seed);
    }

    pub fn fork(&mut self) -> RandomSource {
        self.inner.fork()
    }

    pub fn fork_positional(&mut self) -> PositionalRandomFactory {
        self.inner.fork_positional()
    }

    pub fn consume_count(&mut self, rounds: i32) {
        for _ in 0..rounds {
            self.next_int();
        }
    }

    /// `setDecorationSeed` (`WorldgenRandom`).
    pub fn set_decoration_seed(&mut self, seed: i64, chunk_x: i32, chunk_z: i32) -> i64 {
        self.set_seed(seed);
        let x_scale = self.next_long() | 1;
        let z_scale = self.next_long() | 1;
        let result = (chunk_x as i64)
            .wrapping_mul(x_scale)
            .wrapping_add((chunk_z as i64).wrapping_mul(z_scale))
            ^ seed;
        self.set_seed(result);
        result
    }

    /// `setFeatureSeed` (`WorldgenRandom`).
    pub fn set_feature_seed(&mut self, seed: i64, index: i32, step: i32) {
        let result = seed
            .wrapping_add(index as i64)
            .wrapping_add(10000i64.wrapping_mul(step as i64));
        self.set_seed(result);
    }

    /// `setLargeFeatureSeed` (`WorldgenRandom`).
    pub fn set_large_feature_seed(&mut self, seed: i64, chunk_x: i32, chunk_z: i32) {
        self.set_seed(seed);
        let x_scale = self.next_long();
        let z_scale = self.next_long();
        let result = (chunk_x as i64).wrapping_mul(x_scale)
            ^ (chunk_z as i64).wrapping_mul(z_scale)
            ^ seed;
        self.set_seed(result);
    }

    /// `setLargeFeatureWithSalt` (`WorldgenRandom`).
    pub fn set_large_feature_with_salt(&mut self, seed: i64, x: i32, z: i32, blend: i32) {
        let result = (x as i64)
            .wrapping_mul(341873128712)
            .wrapping_add((z as i64).wrapping_mul(132897987541))
            .wrapping_add(seed)
            .wrapping_add(blend as i64);
        self.set_seed(result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_abc() {
        let h = md5(b"abc");
        assert_eq!(
            h,
            [
                0x90, 0x01, 0x50, 0x98, 0x3c, 0xd2, 0x4f, 0xb0, 0xd6, 0x96, 0x3f, 0x7d, 0x28, 0xe1,
                0x7f, 0x72
            ]
        );
    }

    #[test]
    fn java_hash_octave() {
        assert_eq!(java_string_hash("octave_-7"), {
            let mut h = 0i32;
            for c in "octave_-7".encode_utf16() {
                h = h.wrapping_mul(31).wrapping_add(c as i32);
            }
            h
        });
    }

    #[test]
    fn lcg_set_seed_roundtrip() {
        let mut r = LegacyRandomSource::new(1);
        let a = r.next_int();
        r.set_seed(1);
        assert_eq!(a, r.next_int());
    }
}
