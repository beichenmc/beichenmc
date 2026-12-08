//! Per-section light storage — the port of `DataLayer`
//! (DataLayer).
//!
//! A `DataLayer` is a nibble-packed 16x16x16 light array with an optional
//! deferred `defaultValue`: while `data == null` every `get` answers the
//! default and no array is allocated. [`LightData`] is that same lazy layer
//! plus an `Absent` variant for "no layer exists for this section"
//! (vanilla `getDataLayerData` == null — neither mask bit on the wire).

use std::sync::Arc;

/// Nibble-packed 4096-entry layer as sent on the wire (`DataLayer.SIZE`).
pub const LAYER_BYTES: usize = 2048;

/// `DataLayer.getIndex` — section-local coordinate packing.
#[inline]
pub fn layer_index(x: usize, y: usize, z: usize) -> usize {
    y << 8 | z << 4 | x
}

/// One light layer of one section.
///
/// Vanilla wire states (`ClientboundLightUpdatePacketData`): a populated
/// layer (data mask + 2048 bytes), an explicitly empty layer (empty mask),
/// and no layer at all (neither bit — the client keeps what it had).
#[derive(Clone, Debug, Default)]
pub enum LightData {
    /// No layer (`DataLayerStorageMap` has no row).
    #[default]
    Absent,
    /// Layer exists, `data == null && defaultValue == 0` — `isEmpty()`.
    Empty,
    /// Layer exists, `data == null && defaultValue != 0` — homogeneous
    /// nonzero (in practice 15 from `new DataLayer(15)`/`fill(15)`).
    Filled(u8),
    /// Materialized nibble array (`data != null`): `data[i]` holds light of
    /// index `2i` (low nibble) and `2i+1` (high nibble). Per vanilla
    /// `isEmpty()` an all-zero `Data` is NOT empty — it rides the data mask.
    Data(Arc<[u8; LAYER_BYTES]>),
}

impl LightData {
    /// Collapse a materialized `Data` layer whose nibbles are all identical and
    /// non-zero (e.g. full sky light `0xFF`) into `Filled(v)`, freeing its
    /// 2 KiB heap buffer while keeping wire and Anvil encoding bit-identical.
    /// All-zero `Data` is preserved intact so vanilla's `DataLayer::isEmpty`
    /// semantics (`data != null => not empty`) remain unchanged.
    pub fn compact_uniform(&mut self) {
        if let LightData::Data(d) = self {
            let first = d[0];
            if first != 0 && (first & 0xF) == (first >> 4) && d.iter().all(|&b| b == first) {
                *self = LightData::Filled(first & 0xF);
            }
        }
    }

    /// `DataLayer.get(x, y, z)` on a present layer; `Absent` reads 0
    /// (callers check existence first, like vanilla `storingLightForSection`).
    #[inline(always)]
    pub fn get(&self, x: usize, y: usize, z: usize) -> u8 {
        self.get_index(layer_index(x, y, z))
    }

    /// `DataLayer.get(index)` (DataLayer).
    #[inline(always)]
    pub fn get_index(&self, index: usize) -> u8 {
        match self {
            LightData::Absent | LightData::Empty => 0,
            LightData::Filled(v) => *v,
            LightData::Data(d) => (d[index >> 1] >> ((index & 1) * 4)) & 0xF,
        }
    }

    /// `DataLayer.set(x, y, z, val)` (DataLayer): materializes the
    /// array (filled with the default) on first write — `getData()` semantics.
    #[inline]
    pub fn set(&mut self, x: usize, y: usize, z: usize, val: u8) {
        self.set_index(layer_index(x, y, z), val);
    }

    /// `DataLayer.set(index, val)`.
    pub fn set_index(&mut self, index: usize, val: u8) {
        let data = self.materialize();
        let pos = index >> 1;
        let shift = (index & 1) * 4;
        data[pos] = (data[pos] & !(0xF << shift)) | ((val & 0xF) << shift);
    }

    /// `getData()` — materialize the backing array (DataLayer).
    /// `Absent` materializes as all-zero, matching `new DataLayer()`.
    pub fn materialize(&mut self) -> &mut [u8; LAYER_BYTES] {
        if !matches!(self, LightData::Data(_)) {
            let fill = match self {
                LightData::Filled(v) => *v | (*v << 4),
                _ => 0,
            };
            let d: Arc<[u8; LAYER_BYTES]> = Arc::from(Box::new([fill; LAYER_BYTES]));
            *self = LightData::Data(d);
        }
        match self {
            LightData::Data(d) => Arc::make_mut(d),
            _ => unreachable!(),
        }
    }

    /// Layer exists at all (`getDataLayerData != null`).
    #[inline(always)]
    pub fn exists(&self) -> bool {
        !matches!(self, LightData::Absent)
    }

    /// `DataLayer.isEmpty()` — `data == null && defaultValue == 0`
    /// (DataLayer). Materialized all-zero arrays return false.
    #[inline]
    pub fn is_empty(&self) -> bool {
        matches!(self, LightData::Empty)
    }

    /// `DataLayer.isDefinitelyHomogenous()` — `data == null`
    /// (DataLayer); `Absent` counts (it has no data).
    #[inline]
    pub fn is_homogeneous(&self) -> bool {
        !matches!(self, LightData::Data(_))
    }

    /// `fill(value)` (DataLayer): reset to a homogeneous layer.
    /// `fill(0)` produces `Empty` (`defaultValue=0, data=null`); nonzero
    /// produces `Filled(v)`.
    #[inline]
    pub fn fill(&mut self, value: u8) {
        *self = if value == 0 { LightData::Empty } else { LightData::Filled(value & 0xF) };
    }

    /// `new DataLayer(defaultValue)` constructor equivalent.
    #[inline]
    pub fn homogeneous(default_value: u8) -> Self {
        if default_value == 0 { LightData::Empty } else { LightData::Filled(default_value & 0xF) }
    }

    /// `new DataLayer(byte[2048])` — NBT-loaded layer.
    #[inline]
    pub fn from_bytes(data: Box<[u8; LAYER_BYTES]>) -> Self {
        LightData::Data(Arc::from(data))
    }

    /// `DataLayer.copy()` — deep copy.
    #[inline]
    pub fn cloned(&self) -> Self {
        self.clone()
    }

    /// Materialized bytes WITHOUT changing the variant — for the wire/save
    /// paths that must not flip `Empty`/`Filled` to `Data`.
    pub fn write_bytes(&self, out: &mut Vec<u8>) {
        match self {
            LightData::Data(d) => out.extend_from_slice(&d[..]),
            LightData::Filled(v) => {
                let packed = v | (v << 4);
                out.resize(out.len() + LAYER_BYTES, packed);
            }
            // Absent/Empty shouldn't reach the wire data path; emit zeros.
            _ => out.resize(out.len() + LAYER_BYTES, 0),
        }
    }
}

/// Per-section pair of light layers — sky + block (`SectionData` row /
/// one section of `ClientboundLightUpdatePacketData`).
#[derive(Clone, Debug, Default)]
pub struct SectionLight {
    pub sky: LightData,
    pub block: LightData,
}

/// Pack two 4-bit light levels per byte: even index -> low nibble
/// (DataLayer nibble order, DataLayer).
pub fn pack_nibbles(mut f: impl FnMut(usize) -> u8) -> Box<[u8; LAYER_BYTES]> {
    let mut data = Box::new([0u8; LAYER_BYTES]);
    for (i, b) in data.iter_mut().enumerate() {
        let lo = f(2 * i) & 0xF;
        let hi = f(2 * i + 1) & 0xF;
        *b = hi << 4 | lo;
    }
    data
}
