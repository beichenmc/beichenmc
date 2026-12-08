//! Fixed-size bit-packed storage.
//!
//! Port of `SimpleBitStorage` + `ZeroBitStorage`
//! (26.1.2). Vanilla avoids the integer divide in `cellIndex` with a per-width magic
//! multiply (`divideMul`/`divideShift`, SimpleBitStorage); the port uses one
//! reciprocal per storage (`cell_of`). Values never span longs: the cell index is
//! `index / (64 / bits)` and the bit offset is `(index - cell * (64 / bits)) * bits`.

const CELL_MUL_MAX_SIZE: usize = 1 << 26;

/// Packed `u64` storage for `size` values of `bits` bits each.
/// `bits == 0` models `ZeroBitStorage` (all reads are 0, writes are no-ops,
/// `raw()` is empty).
#[derive(Clone, Debug)]
pub struct BitStorage {
    data: Box<[u64]>,
    /// `ceil(2^32 / values_per_long)` for `cell_and_bit`; 0 for zero-bit storage.
    /// Since `bits >= 1` implies `values_per_long >= 2`, `cell_mul <= 2^31`.
    cell_mul: u32,
    mask: u32,
    size: u32,
    bits: u8,
    values_per_long: u8,
    /// `values_per_long * bits` (`<= 64`). Computes `(index % vpl) * bits` from
    /// the fractional low 32 bits of `index * cell_mul` in parallel with `data[cell]`.
    used_bits_per_long: u8,
}

impl BitStorage {
    /// New zero-initialized storage. `bits` in `0..=32` (a `u64` would hold at
    /// most one 33-bit value; vanilla clamps at 32 via `Validate`).
    pub fn new(bits: u8, size: usize) -> Self {
        assert!(bits <= 32, "bit width {bits} out of range");
        assert!(size <= CELL_MUL_MAX_SIZE, "storage size {size} exceeds the exact cell range");
        if bits == 0 {
            return Self {
                data: Box::new([]),
                cell_mul: 0,
                mask: 0,
                size: size as u32,
                bits: 0,
                values_per_long: 0,
                used_bits_per_long: 0,
            };
        }
        let values_per_long = 64 / bits as usize;
        let len = size.div_ceil(values_per_long);
        let cell_mul = (((1u64 << 32) + values_per_long as u64 - 1) / values_per_long as u64) as u32;
        Self {
            data: vec![0; len].into_boxed_slice(),
            cell_mul,
            mask: u32::MAX >> (32 - bits),
            size: size as u32,
            bits,
            values_per_long: values_per_long as u8,
            used_bits_per_long: (values_per_long * bits as usize) as u8,
        }
    }

    /// Compute `(cell, bit_offset)` without a hardware divide and with two
    /// multiplies: `cell = floor(index / d)` from the upper 32 bits of
    /// `index * cell_mul`, and `bit_offset = (index % d) * bits` from the low
    /// 32 fractional bits multiplied by `d * bits`. Exact for all `bits in 1..=32`
    /// and `index < CELL_MUL_MAX_SIZE`: writing `cell_mul * d = 2^32 + k` with
    /// `0 <= k < d`, `k * bits <= (d - 1) * bits < 64`, so `index * k * bits < 2^32`.
    #[inline(always)]
    fn cell_and_bit(&self, index: usize) -> (usize, u32) {
        let prod = (index as u64).wrapping_mul(self.cell_mul as u64);
        let cell = (prod >> 32) as usize;
        let bit = (((prod as u32 as u64).wrapping_mul(self.used_bits_per_long as u64)) >> 32) as u32;
        (cell, bit)
    }

    /// Adopt a pre-packed long array. Errors if the length doesn't match
    /// `ceil(size / values_per_long)` (mirrors
    /// `SimpleBitStorage.InitializationException`).
    pub fn with_data(bits: u8, size: usize, data: Vec<u64>) -> Result<Self, StorageError> {
        assert!(bits <= 32, "bit width {bits} out of range");
        let mut s = Self::new(bits, size);
        if data.len() != s.data.len() {
            return Err(StorageError::BadLength {
                got: data.len(),
                expected: s.data.len(),
            });
        }
        s.data = data.into_boxed_slice();
        Ok(s)
    }

    /// Pack `values` into a reusable `Vec<u64>` buffer (`out` is cleared first).
    /// Produces the exact same packed longs as [`Self::from_values`].
    pub fn pack_values_into(bits: u8, values: &[u32], out: &mut Vec<u64>) {
        out.clear();
        if bits == 0 || values.is_empty() {
            return;
        }
        assert!(bits <= 32, "bit width {bits} out of range");
        let vpl = 64 / bits as usize;
        let mask = (u32::MAX >> (32 - bits)) as u64;
        let len = values.len().div_ceil(vpl);
        out.reserve(len);
        let mut i = 0usize;
        while i + vpl <= values.len() {
            let mut packed = 0u64;
            for j in (0..vpl).rev() {
                packed <<= bits;
                packed |= (values[i + j] as u64) & mask;
            }
            out.push(packed);
            i += vpl;
        }
        let rem = values.len() - i;
        if rem > 0 {
            let mut packed = 0u64;
            for j in (0..rem).rev() {
                packed <<= bits;
                packed |= (values[i + j] as u64) & mask;
            }
            out.push(packed);
        }
    }

    /// Pack `size` raw values (vanilla `SimpleBitStorage(int bits, int size,
    /// int[] values)`): values are packed low-index-first into each long.
    pub fn from_values(bits: u8, values: &[u32]) -> Self {
        let mut s = Self::new(bits, values.len());
        if bits == 0 {
            return s;
        }
        let vpl = s.values_per_long as usize;
        let mask = s.mask as u64;
        let mut out = 0usize;
        let mut i = 0usize;
        while i + vpl <= values.len() {
            let mut packed = 0u64;
            for j in (0..vpl).rev() {
                packed <<= bits;
                packed |= (values[i + j] as u64) & mask;
            }
            s.data[out] = packed;
            out += 1;
            i += vpl;
        }
        let rem = values.len() - i;
        if rem > 0 {
            let mut packed = 0u64;
            for j in (0..rem).rev() {
                packed <<= bits;
                packed |= (values[i + j] as u64) & mask;
            }
            s.data[out] = packed;
        }
        s
    }

    /// Number of longs the on-wire packed data occupies (`raw().len()`).
    #[inline(always)]
    pub fn raw_len(bits: u8, size: usize) -> usize {
        if bits == 0 {
            0
        } else {
            size.div_ceil(64 / bits as usize)
        }
    }

    #[inline(always)]
    pub fn bits(&self) -> u8 {
        self.bits
    }

    #[inline(always)]
    pub fn size(&self) -> usize {
        self.size as usize
    }

    #[inline(always)]
    pub fn raw(&self) -> &[u64] {
        &self.data
    }

    #[inline(always)]
    pub fn raw_mut(&mut self) -> &mut [u64] {
        &mut self.data
    }

    /// Read the stored value at `index` assuming `self.bits > 0` and
    /// `index < self.size()`.
    ///
    /// # Safety
    /// Caller must ensure `self.bits > 0` and `index < self.size()`.
    #[inline(always)]
    pub(crate) unsafe fn get_nonzero_unchecked(&self, index: usize) -> u32 {
        debug_assert!(self.bits > 0 && index < self.size as usize);
        if self.bits == 4 {
            // Fast path (~85% of block sections): 16 × 4-bit entries per u64, zero multiplies.
            let word = unsafe { *self.data.get_unchecked(index >> 4) };
            return ((word >> ((index & 15) << 2)) as u32) & 0xF;
        }
        if self.bits == 8 {
            // Fast path (dense surface sections): 8 × 8-bit entries per u64, zero multiplies.
            let word = unsafe { *self.data.get_unchecked(index >> 3) };
            return ((word >> ((index & 7) << 3)) as u32) & 0xFF;
        }
        let (cell, bit) = self.cell_and_bit(index);
        // SAFETY: `self.bits in 1..=32` and `index < self.size <= CELL_MUL_MAX_SIZE`,
        // so `cell = index / values_per_long < self.size.div_ceil(vpl) == self.data.len()`.
        let word = unsafe { *self.data.get_unchecked(cell) };
        ((word >> bit) as u32) & self.mask
    }

    #[inline(always)]
    pub fn get(&self, index: usize) -> u32 {
        if self.bits == 0 {
            debug_assert!(index < self.size as usize);
            return 0;
        }
        if index >= self.size as usize {
            index_out_of_bounds(index, self.size);
        }
        // SAFETY: `index < self.size` and `self.bits > 0` verified above.
        unsafe { self.get_nonzero_unchecked(index) }
    }

    #[inline(always)]
    pub fn set(&mut self, index: usize, value: u32) {
        if self.bits == 0 {
            debug_assert!(index < self.size as usize);
            return;
        }
        if index >= self.size as usize {
            index_out_of_bounds(index, self.size);
        }
        debug_assert!(value <= self.mask);
        let (cell, bit) = if self.bits == 4 {
            (index >> 4, ((index & 15) << 2) as u32)
        } else if self.bits == 8 {
            (index >> 3, ((index & 7) << 3) as u32)
        } else {
            self.cell_and_bit(index)
        };
        let mask = self.mask as u64;
        let v = (value as u64) & mask;
        // SAFETY: `self.bits > 0` and `index < self.size` => `cell < self.data.len()`.
        let slot = unsafe { self.data.get_unchecked_mut(cell) };
        *slot = (*slot & !(mask << bit)) | (v << bit);
    }

    /// Returns the previous value.
    #[inline(always)]
    pub fn get_and_set(&mut self, index: usize, value: u32) -> u32 {
        if self.bits == 0 {
            debug_assert!(index < self.size as usize);
            return 0;
        }
        if index >= self.size as usize {
            index_out_of_bounds(index, self.size);
        }
        let (cell, bit) = if self.bits == 4 {
            (index >> 4, ((index & 15) << 2) as u32)
        } else if self.bits == 8 {
            (index >> 3, ((index & 7) << 3) as u32)
        } else {
            self.cell_and_bit(index)
        };
        let mask = self.mask as u64;
        let v = (value as u64) & mask;
        // SAFETY: `self.bits > 0` and `index < self.size` => `cell < self.data.len()`.
        let slot = unsafe { self.data.get_unchecked_mut(cell) };
        let prev = *slot;
        *slot = (prev & !(mask << bit)) | (v << bit);
        ((prev >> bit) as u32) & self.mask
    }

    /// Emit every stored index's raw palette id in order
    /// (`BitStorage.getAll`/`unpack`).
    #[inline]
    pub fn for_each_id(&self, mut f: impl FnMut(u32)) {
        let size = self.size as usize;
        if self.bits == 0 {
            for _ in 0..size {
                f(0);
            }
            return;
        }
        let vpl = self.values_per_long as usize;
        let mask = self.mask as u64;
        let mut count = 0usize;
        for &cell in &self.data {
            let mut cv = cell;
            for _ in 0..vpl {
                f((cv & mask) as u32);
                cv >>= self.bits;
                count += 1;
                if count >= size {
                    return;
                }
            }
        }
    }

    /// Unpack into `out` (vanilla `unpack(int[])`).
    pub fn unpack(&self, out: &mut [u32]) {
        let size = self.size as usize;
        debug_assert!(out.len() >= size);
        if self.bits == 0 {
            out[..size].fill(0);
            return;
        }
        let vpl = self.values_per_long as usize;
        let mask = self.mask as u64;
        let mut off = 0usize;
        let last = self.data.len().saturating_sub(1);
        for (i, &cell) in self.data.iter().enumerate() {
            let mut cv = cell;
            let n = if i == last { size - off } else { vpl };
            for j in 0..n {
                out[off + j] = (cv & mask) as u32;
                cv >>= self.bits;
            }
            off += n;
            if off >= size {
                break;
            }
        }
    }
}

#[cold]
#[inline(never)]
fn index_out_of_bounds(index: usize, size: u32) -> ! {
    panic!("bit-storage index {index} out of bounds (size {size})")
}

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("invalid bit-storage length: got {got} longs, expected {expected}")]
    BadLength { got: usize, expected: usize },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(bits: u8, size: usize) {
        let mut st = BitStorage::new(bits, size);
        let mut rng = 0x9E3779B97F4A7C15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let max = if bits == 64 { u32::MAX } else { ((1u64 << bits) - 1) as u32 };
        let vals: Vec<u32> = (0..size).map(|_| (next() as u64 & max as u64) as u32).collect();
        for (i, &v) in vals.iter().enumerate() {
            st.set(i, v);
        }
        for (i, &v) in vals.iter().enumerate() {
            assert_eq!(st.get(i), v & max, "bits={bits} index={i}");
        }
        // get_and_set returns old.
        let old = st.get(0);
        assert_eq!(st.get_and_set(0, 1 & max), old);
        assert_eq!(st.get(0), 1 & max);
        // raw -> with_data -> unpack round-trips.
        let st2 = BitStorage::with_data(bits, size, st.raw().to_vec()).unwrap();
        let mut unpacked = vec![0u32; size];
        st2.unpack(&mut unpacked);
        for (i, &v) in vals.iter().enumerate() {
            let exp = if i == 0 { 1 & max } else { v & max };
            assert_eq!(unpacked[i], exp, "unpack bits={bits} index={i}");
        }
        // from_values equivalence.
        if bits > 0 {
            let st3 = BitStorage::from_values(bits, &unpacked);
            assert_eq!(st3.raw(), st2.raw(), "from_values bits={bits}");
        }
    }

    #[test]
    fn packing_roundtrip_all_widths() {
        for bits in [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 15, 16] {
            roundtrip(bits, 4096);
            roundtrip(bits, 64);
            roundtrip(bits, 256);
        }
    }

    #[test]
    fn entries_never_span_longs() {
        // 15 bits: 4 values per long, 4096 entries -> 1024 longs.
        let st = BitStorage::new(15, 4096);
        assert_eq!(st.raw().len(), 1024);
        // 9-bit heightmap storage: 256 entries -> 37 longs (ceil(2304/64)).
        let st = BitStorage::new(9, 256);
        assert_eq!(st.raw().len(), 37);
        assert_eq!(BitStorage::raw_len(0, 4096), 0);
    }

    /// Oracle: the pre-reciprocal read (`index / values_per_long`, plain divide).
    fn division_get(data: &[u64], bits: u8, index: usize) -> u32 {
        let vpl = 64 / bits as usize;
        let cell = index / vpl;
        let shift = (index - cell * vpl) * bits as usize;
        ((data[cell] >> shift) & ((1u64 << bits) - 1)) as u32
    }

    #[test]
    fn cell_reciprocal_is_exact_below_limit() {
        // `ceil(2^32 / d)` multiply == floor division for every packing width
        // (d = 64 / bits, so d in 2..=64) and every index a storage can hold.
        let limit = CELL_MUL_MAX_SIZE;
        let mut rng = 0x2545F4914F6CDD1Du64;
        for d in 2usize..=64 {
            let m = ((1u64 << 32) + d as u64 - 1) / d as u64;
            let check = |n: usize| assert_eq!(((n as u64 * m) >> 32) as usize, n / d, "d={d} n={n}");
            for n in 0..4096 {
                check(n);
            }
            for n in limit - 4096..limit {
                check(n);
            }
            for _ in 0..20_000 {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                check(rng as usize % limit);
            }
        }
    }

    #[test]
    fn matches_division_oracle_random_widths_and_sizes() {
        let mut rng = 0x9E3779B97F4A7C15u64;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        for case in 0..300 {
            let bits = 1 + (next() % 32) as u8;
            let size = match case % 3 {
                0 => 1 + next() as usize % 80,
                1 => 4096,
                _ => 1 + next() as usize % 5000,
            };
            let max = ((1u64 << bits) - 1) as u32;
            let mut model: Vec<u32> = (0..size).map(|_| (next() as u32) & max).collect();
            let mut st = BitStorage::from_values(bits, &model);
            for i in 0..size {
                assert_eq!(st.get(i), model[i], "from_values bits={bits} size={size} i={i}");
            }
            for _ in 0..2 * size {
                let i = next() as usize % size;
                let v = (next() as u32) & max;
                if next() & 1 == 0 {
                    assert_eq!(st.get_and_set(i, v), model[i], "bits={bits} size={size} i={i}");
                } else {
                    st.set(i, v);
                }
                model[i] = v;
                assert_eq!(st.get(i), v, "bits={bits} size={size} i={i}");
            }
            for i in 0..size {
                assert_eq!(st.get(i), model[i], "bits={bits} size={size} i={i}");
                assert_eq!(st.get(i), division_get(st.raw(), bits, i), "bits={bits} size={size} i={i}");
            }
            let mut out = vec![0u32; size];
            st.unpack(&mut out);
            assert_eq!(out, model, "unpack bits={bits} size={size}");
            let mut all = Vec::with_capacity(size);
            st.for_each_id(|id| all.push(id));
            assert_eq!(all, model, "for_each_id bits={bits} size={size}");
        }
    }

    #[test]
    fn exhaustive_all_widths_1_to_15_and_every_index() {
        let mut rng = 0xD1B5_4A32_D192_ED03u64;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        for (size, widths) in [(4096usize, 1u8..=15), (64usize, 1u8..=15)] {
            for bits in widths {
                let max = ((1u64 << bits) - 1) as u32;
                let vals: Vec<u32> = (0..size).map(|_| (next() as u32) & max).collect();
                let mut st = BitStorage::new(bits, size);
                for (i, &v) in vals.iter().enumerate() {
                    st.set(i, v);
                }
                for i in 0..size {
                    let got = st.get(i);
                    let oracle = division_get(st.raw(), bits, i);
                    assert_eq!(got, vals[i], "set/get bits={bits} size={size} i={i}");
                    assert_eq!(got, oracle, "oracle bits={bits} size={size} i={i}");
                }
                let mut st_bulk = BitStorage::from_values(bits, &vals);
                assert_eq!(st_bulk.raw(), st.raw(), "from_values bits={bits} size={size}");
                for i in 0..size {
                    let new_v = ((i as u32).wrapping_mul(7) ^ 0x5555) & max;
                    assert_eq!(st_bulk.get_and_set(i, new_v), vals[i]);
                    assert_eq!(st_bulk.get(i), new_v);
                    assert_eq!(st_bulk.get(i), division_get(st_bulk.raw(), bits, i));
                }
            }
        }
    }
}
