//! Reader and composed-lookup cache for `RFMP v1` compact registry mapping files.
//!
//! `RFMP v1` stores adjacent-protocol ID remapping tables as delta/constant run-length
//! encoded `i32` sequences, avoiding `i16` overflow for pre-1.13 `item_id * 16 + damage`
//! tables (e.g., music discs `2256..=2267` encoded as `36096..=36272`).
//!
//! Binary layout (all varints are unsigned LEB128):
//! ```text
//! "RFMP" u8 version (1)
//! varint n_registries, n_registries × (varint len, UTF-8 name)
//! varint n_protocols,  n_protocols  × varint protocol (ascending)
//! varint n_entries,    n_entries    × directory record:
//!     varint lo        index into `protocols`; step is `lo <-> lo + 1`
//!     u8 reg           registry index (`0..n_registries`)
//!     u8 dir           `0` = up (`lo -> lo + 1`), `1` = down (`lo + 1 -> lo`)
//!     varint src_len   source table length
//!     varint dst_len   destination registry length (exclusive upper bound)
//!     varint offset    byte offset from start of body
//!     varint length    encoded byte length of runs
//! body                 concatenated RLE records
//! ```
//!
//! Each RLE run starts with `head = varint`:
//! - `len = head >> 1` (number of source IDs in this run)
//! - `kind = head & 1`:
//!   - `0` (delta): followed by zigzag varint `delta`; maps each `s` in the run to `s + delta`
//!   - `1` (const): followed by varint `value`; maps every `s` in the run to `value`

use std::fmt;
use std::fs;
use std::mem::size_of;
use std::path::Path;
use std::sync::{Arc, RwLock};

use rustc_hash::FxHashMap;

/// Supported `RFMP` binary format version.
pub const RFMP_VERSION: u8 = 1;

/// Magic header bytes (`"RFMP"`).
pub const RFMP_MAGIC: [u8; 4] = *b"RFMP";

/// Hard upper bound on entries in a single decoded table to prevent corrupt-input OOM.
const MAX_TABLE_ENTRIES: usize = 1 << 22;

/// The 10 canonical registries stored in `RFMP v1` files, in wire index order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum RfmpRegistry {
    /// Chunk and block-update state IDs. Pre-1.13: `block_id * 16 + meta`.
    BlockState = 0,
    /// Block IDs (block actions, level events). Pre-1.13: numeric block ID.
    Block = 1,
    /// Item IDs. Pre-1.13: `item_id * 16 + damage` for damage `0..=15`.
    Item = 2,
    /// Entity type IDs (`1.14+`: all entities; pre-`1.14`: mob spawn types).
    EntityType = 3,
    /// Spawn Object type IDs (pre-`1.14` only).
    ObjectType = 4,
    Particle = 5,
    Sound = 6,
    Effect = 7,
    Enchantment = 8,
    Biome = 9,
}

impl RfmpRegistry {
    pub const COUNT: usize = 10;

    pub const ALL: [RfmpRegistry; Self::COUNT] = [
        Self::BlockState,
        Self::Block,
        Self::Item,
        Self::EntityType,
        Self::ObjectType,
        Self::Particle,
        Self::Sound,
        Self::Effect,
        Self::Enchantment,
        Self::Biome,
    ];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[inline]
    pub const fn name(self) -> &'static str {
        match self {
            Self::BlockState => "block_state",
            Self::Block => "block",
            Self::Item => "item",
            Self::EntityType => "entity_type",
            Self::ObjectType => "object_type",
            Self::Particle => "particle",
            Self::Sound => "sound",
            Self::Effect => "effect",
            Self::Enchantment => "enchantment",
            Self::Biome => "biome",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "block_state" => Some(Self::BlockState),
            "block" => Some(Self::Block),
            "item" => Some(Self::Item),
            "entity_type" => Some(Self::EntityType),
            "object_type" => Some(Self::ObjectType),
            "particle" => Some(Self::Particle),
            "sound" => Some(Self::Sound),
            "effect" => Some(Self::Effect),
            "enchantment" => Some(Self::Enchantment),
            "biome" => Some(Self::Biome),
            _ => None,
        }
    }
}

/// Errors produced when parsing, decoding, or composing `RFMP v1` tables.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RfmpError {
    #[error("I/O error reading RFMP mappings: {0}")]
    Io(String),
    #[error("invalid RFMP magic bytes (expected \"RFMP\")")]
    BadMagic,
    #[error("unsupported RFMP version {0} (expected {RFMP_VERSION})")]
    UnsupportedVersion(u8),
    #[error("unexpected end of RFMP input at byte offset {offset}")]
    Truncated { offset: usize },
    #[error("invalid varint encoding at byte offset {offset}")]
    InvalidVarint { offset: usize },
    #[error("invalid UTF-8 registry name at index {index}")]
    InvalidUtf8 { index: usize },
    #[error("protocols list is invalid: {reason}")]
    InvalidProtocols { reason: &'static str },
    #[error("directory entry {index} is invalid: {reason}")]
    InvalidDirectoryEntry { index: usize, reason: String },
    #[error("duplicate directory slot for lo={lo}, reg={reg}, down={down}")]
    DuplicateSlot { lo: usize, reg: usize, down: bool },
    #[error("RLE record for lo={lo}, reg={reg}, down={down} is invalid: {reason}")]
    InvalidRecord {
        lo: usize,
        reg: usize,
        down: bool,
        reason: String,
    },
    #[error("cannot compose IdMap: left dst_len ({left_dst_len}) != right src_len ({right_src_len})")]
    CompositionLengthMismatch {
        left_dst_len: usize,
        right_src_len: usize,
    },
    #[error("cannot compose IdMap: entry {src} maps to out-of-bounds target {target} (len={limit})")]
    CompositionOutOfBounds {
        src: usize,
        target: i32,
        limit: usize,
    },
}

/// Dense `i32` ID remapping table from a source protocol registry to a destination registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdMap {
    map: Vec<i32>,
    dst_len: usize,
}

impl IdMap {
    /// Construct an `IdMap` after verifying every entry is in `0..dst_len`.
    pub fn new(map: Vec<i32>, dst_len: usize) -> Result<Self, RfmpError> {
        let limit = i32::try_from(dst_len).unwrap_or(i32::MAX);
        for (src, &target) in map.iter().enumerate() {
            if target < 0 || (target as usize) >= dst_len || target >= limit {
                return Err(RfmpError::CompositionOutOfBounds {
                    src,
                    target,
                    limit: dst_len,
                });
            }
        }
        Ok(Self { map, dst_len })
    }

    /// Build an identity map covering IDs `0..n`.
    pub fn identity(n: usize) -> Self {
        let map = (0..n).map(|i| i as i32).collect();
        Self { map, dst_len: n }
    }

    /// Look up the destination ID for `id`, returning `None` if `id` is out of range.
    #[inline]
    pub fn lookup(&self, id: i32) -> Option<i32> {
        if id < 0 {
            return None;
        }
        self.map.get(id as usize).copied()
    }

    /// Look up `id`, returning `fallback` if `id` is out of range.
    #[inline]
    pub fn resolve(&self, id: i32, fallback: i32) -> i32 {
        self.lookup(id).unwrap_or(fallback)
    }

    /// Underlying dense slice of destination IDs indexed by source ID.
    #[inline]
    pub fn as_slice(&self) -> &[i32] {
        &self.map
    }

    /// Number of source IDs covered by this map.
    #[inline]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Returns `true` if this map covers zero source IDs.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Size of the destination registry (exclusive upper bound on mapped values).
    #[inline]
    pub fn dst_len(&self) -> usize {
        self.dst_len
    }

    /// Heap byte footprint of the dense `i32` lookup vector.
    #[inline]
    pub fn memory_bytes(&self) -> usize {
        self.map.len() * size_of::<i32>()
    }

    /// Compose `self` followed by `next`, returning an error on mismatched lengths or bounds.
    pub fn try_then(&self, next: &IdMap) -> Result<IdMap, RfmpError> {
        if self.dst_len != next.map.len() {
            return Err(RfmpError::CompositionLengthMismatch {
                left_dst_len: self.dst_len,
                right_src_len: next.map.len(),
            });
        }
        let mut out = Vec::with_capacity(self.map.len());
        for (src, &mid) in self.map.iter().enumerate() {
            if mid < 0 {
                return Err(RfmpError::CompositionOutOfBounds {
                    src,
                    target: mid,
                    limit: next.map.len(),
                });
            }
            let Some(&dst) = next.map.get(mid as usize) else {
                return Err(RfmpError::CompositionOutOfBounds {
                    src,
                    target: mid,
                    limit: next.map.len(),
                });
            };
            out.push(dst);
        }
        Ok(IdMap {
            map: out,
            dst_len: next.dst_len,
        })
    }

    /// Compose `self` followed by `next`: `a.then(&b).lookup(x) == b.lookup(a.lookup(x)?)`.
    ///
    /// Panics if `self.dst_len() != next.len()` or if an intermediate ID is out of bounds.
    /// Prefer [`Self::try_then`] when composing unvalidated maps.
    pub fn then(&self, next: &IdMap) -> IdMap {
        self.try_then(next)
            .expect("IdMap::then requires matching dst_len and next.len()")
    }
}

#[derive(Debug, Clone, Copy)]
struct DirEntry {
    lo: usize,
    reg: usize,
    down: bool,
    src_len: usize,
    dst_len: usize,
    offset: usize,
    length: usize,
}

type CacheKey = (usize, i32, i32);

/// Parsed `RFMP v1` directory with lazy per-table decoding and a shared composed-`IdMap` cache.
pub struct RfmpMappings {
    bytes: Vec<u8>,
    body_start: usize,
    names: Vec<String>,
    protocols: Vec<i32>,
    proto_index: FxHashMap<i32, usize>,
    slots: Vec<Option<DirEntry>>,
    table_count: usize,
    cache: RwLock<FxHashMap<CacheKey, Arc<IdMap>>>,
}

impl fmt::Debug for RfmpMappings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cached = self.cache.read().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("RfmpMappings")
            .field("bytes_len", &self.bytes.len())
            .field("body_start", &self.body_start)
            .field("registries", &self.names.len())
            .field("protocols", &self.protocols.len())
            .field("table_count", &self.table_count)
            .field("cached_maps", &cached)
            .finish()
    }
}

impl RfmpMappings {
    /// Load and validate an `RFMP v1` file's header and directory from disk.
    ///
    /// Individual RLE records are decoded lazily on first lookup.
    pub fn load_from_path(path: &Path) -> Result<Self, RfmpError> {
        let bytes = fs::read(path).map_err(|e| RfmpError::Io(e.to_string()))?;
        Self::from_bytes(bytes)
    }

    /// Parse and validate an `RFMP v1` header and directory from owned bytes.
    ///
    /// Individual RLE records are decoded lazily on first lookup.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, RfmpError> {
        if bytes.len() < 5 {
            return Err(RfmpError::Truncated {
                offset: bytes.len(),
            });
        }
        if bytes[..4] != RFMP_MAGIC {
            return Err(RfmpError::BadMagic);
        }
        if bytes[4] != RFMP_VERSION {
            return Err(RfmpError::UnsupportedVersion(bytes[4]));
        }

        let mut at = 5usize;
        let n_names = read_usize(&bytes, &mut at)?;
        if n_names == 0 || n_names > 256 {
            return Err(RfmpError::InvalidDirectoryEntry {
                index: 0,
                reason: format!("registry count {n_names} out of range 1..=256"),
            });
        }
        let mut names = Vec::with_capacity(n_names.min(bytes.len() - at));
        for index in 0..n_names {
            let len = read_usize(&bytes, &mut at)?;
            let end = at.checked_add(len).ok_or(RfmpError::Truncated { offset: at })?;
            let slice = bytes
                .get(at..end)
                .ok_or(RfmpError::Truncated { offset: at })?;
            let name = std::str::from_utf8(slice)
                .map_err(|_| RfmpError::InvalidUtf8 { index })?
                .to_owned();
            names.push(name);
            at = end;
        }

        let n_protocols = read_usize(&bytes, &mut at)?;
        if n_protocols < 2 {
            return Err(RfmpError::InvalidProtocols {
                reason: "expected at least 2 protocols",
            });
        }
        if n_protocols > bytes.len().saturating_sub(at) {
            return Err(RfmpError::Truncated { offset: at });
        }
        let mut protocols = Vec::with_capacity(n_protocols);
        let mut proto_index = FxHashMap::with_capacity_and_hasher(n_protocols, Default::default());
        for i in 0..n_protocols {
            let raw = read_varint(&bytes, &mut at)?;
            let p = i32::try_from(raw).map_err(|_| RfmpError::InvalidProtocols {
                reason: "protocol value exceeds i32::MAX",
            })?;
            if i > 0 && p <= protocols[i - 1] {
                return Err(RfmpError::InvalidProtocols {
                    reason: "protocols must be strictly ascending",
                });
            }
            protocols.push(p);
            proto_index.insert(p, i);
        }

        let n_entries = read_usize(&bytes, &mut at)?;
        let slot_count = (n_protocols - 1)
            .checked_mul(n_names)
            .and_then(|v| v.checked_mul(2))
            .ok_or(RfmpError::InvalidProtocols {
                reason: "directory slot count overflow",
            })?;
        if n_entries > slot_count {
            return Err(RfmpError::InvalidDirectoryEntry {
                index: n_entries,
                reason: format!("entry count {n_entries} exceeds maximum slots {slot_count}"),
            });
        }

        let mut slots = vec![None; slot_count];
        let mut raw_entries = Vec::with_capacity(n_entries.min(bytes.len().saturating_sub(at) / 7));
        for index in 0..n_entries {
            let lo = read_usize(&bytes, &mut at)?;
            let reg = *bytes
                .get(at)
                .ok_or(RfmpError::Truncated { offset: at })? as usize;
            let dir = *bytes
                .get(at + 1)
                .ok_or(RfmpError::Truncated { offset: at + 1 })?;
            at += 2;

            if lo + 1 >= n_protocols {
                return Err(RfmpError::InvalidDirectoryEntry {
                    index,
                    reason: format!("lo index {lo} out of range 0..{}", n_protocols - 1),
                });
            }
            if reg >= n_names {
                return Err(RfmpError::InvalidDirectoryEntry {
                    index,
                    reason: format!("registry index {reg} out of range 0..{n_names}"),
                });
            }
            let down = match dir {
                0 => false,
                1 => true,
                other => {
                    return Err(RfmpError::InvalidDirectoryEntry {
                        index,
                        reason: format!("direction byte {other} must be 0 or 1"),
                    });
                }
            };
            let src_len = read_usize(&bytes, &mut at)?;
            let dst_len = read_usize(&bytes, &mut at)?;
            if src_len > MAX_TABLE_ENTRIES || dst_len > MAX_TABLE_ENTRIES {
                return Err(RfmpError::InvalidDirectoryEntry {
                    index,
                    reason: format!(
                        "table dimensions src_len={src_len}, dst_len={dst_len} exceed safety cap {MAX_TABLE_ENTRIES}"
                    ),
                });
            }
            let offset = read_usize(&bytes, &mut at)?;
            let length = read_usize(&bytes, &mut at)?;

            let slot = slot_index(lo, reg, down, n_names);
            if slots[slot].is_some() {
                return Err(RfmpError::DuplicateSlot { lo, reg, down });
            }
            let entry = DirEntry {
                lo,
                reg,
                down,
                src_len,
                dst_len,
                offset,
                length,
            };
            slots[slot] = Some(entry);
            raw_entries.push((index, entry));
        }

        let body_start = at;
        let body_len = bytes.len() - body_start;
        for (index, entry) in raw_entries {
            let end = entry
                .offset
                .checked_add(entry.length)
                .ok_or_else(|| RfmpError::InvalidDirectoryEntry {
                    index,
                    reason: "record offset + length overflow".to_owned(),
                })?;
            if end > body_len {
                return Err(RfmpError::InvalidDirectoryEntry {
                    index,
                    reason: format!(
                        "record range {end} exceeds body length {body_len} (lo={}, reg={}, down={})",
                        entry.lo, entry.reg, entry.down
                    ),
                });
            }
        }

        Ok(Self {
            bytes,
            body_start,
            names,
            protocols,
            proto_index,
            slots,
            table_count: n_entries,
            cache: RwLock::new(FxHashMap::default()),
        })
    }

    /// Protocols listed in the file, strictly ascending.
    #[inline]
    pub fn protocols(&self) -> &[i32] {
        &self.protocols
    }

    /// Registry names listed in the file, in index order.
    #[inline]
    pub fn registry_names(&self) -> &[String] {
        &self.names
    }

    /// Total number of `(lo, reg, dir)` records in the directory.
    #[inline]
    pub fn table_count(&self) -> usize {
        self.table_count
    }

    /// Byte offset where the concatenated RLE body begins.
    #[inline]
    pub fn body_start(&self) -> usize {
        self.body_start
    }

    /// Number of currently cached `Arc<IdMap>` entries.
    pub fn cache_len(&self) -> usize {
        self.cache.read().map(|g| g.len()).unwrap_or(0)
    }

    /// Drop all cached `Arc<IdMap>` entries.
    pub fn clear_cache(&self) {
        if let Ok(mut g) = self.cache.write() {
            g.clear();
        }
    }

    /// Resolve the index of a registry by name (`"block_state"`, `"item"`, ...).
    #[inline]
    pub fn registry_index_by_name(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n == name)
    }

    /// Returns `true` if the adjacent `(from, to)` step has a table for `reg`.
    pub fn has_table(&self, from: i32, to: i32, reg: RfmpRegistry) -> bool {
        self.entry_for_pair(from, to, reg.index()).is_some()
    }

    /// Return the sequence of protocols from `from` to `to` (inclusive), ascending or descending.
    pub fn chain(&self, from: i32, to: i32) -> Option<Vec<i32>> {
        let &a = self.proto_index.get(&from)?;
        let &b = self.proto_index.get(&to)?;
        if a <= b {
            Some(self.protocols[a..=b].to_vec())
        } else {
            Some(self.protocols[b..=a].iter().rev().copied().collect())
        }
    }

    /// Lazily decode a single adjacent-step table without inserting it into the cache.
    pub fn decode_table(
        &self,
        from: i32,
        to: i32,
        reg: RfmpRegistry,
    ) -> Result<Option<IdMap>, RfmpError> {
        self.decode_table_idx(from, to, reg.index())
    }

    /// Lazily decode a single adjacent-step table by raw registry index without caching.
    pub fn decode_table_idx(
        &self,
        from: i32,
        to: i32,
        reg_idx: usize,
    ) -> Result<Option<IdMap>, RfmpError> {
        let Some(entry) = self.entry_for_pair(from, to, reg_idx) else {
            return Ok(None);
        };
        decode_record(&self.bytes, self.body_start, entry).map(Some)
    }

    /// Decode an adjacent-step table and cache it under `(reg, from, to)`.
    pub fn table(
        &self,
        from: i32,
        to: i32,
        reg: RfmpRegistry,
    ) -> Result<Option<Arc<IdMap>>, RfmpError> {
        let key = (reg.index(), from, to);
        if let Ok(guard) = self.cache.read() {
            if let Some(hit) = guard.get(&key) {
                return Ok(Some(Arc::clone(hit)));
            }
        }
        let Some(decoded) = self.decode_table(from, to, reg)? else {
            return Ok(None);
        };
        let arc = Arc::new(decoded);
        if let Ok(mut guard) = self.cache.write() {
            let entry = guard.entry(key).or_insert_with(|| Arc::clone(&arc));
            return Ok(Some(Arc::clone(entry)));
        }
        Ok(Some(arc))
    }

    /// Compose a full `IdMap` from `from` to `to` (any hop distance) without caching.
    ///
    /// Returns `Ok(None)` when `from == to`, when either protocol is unknown, or when any
    /// intermediate step lacks a table for `reg`.
    pub fn compose_uncached(
        &self,
        from: i32,
        to: i32,
        reg: RfmpRegistry,
    ) -> Result<Option<IdMap>, RfmpError> {
        self.compose_uncached_idx(from, to, reg.index())
    }

    /// Compose a full `IdMap` by raw registry index without caching.
    pub fn compose_uncached_idx(
        &self,
        from: i32,
        to: i32,
        reg_idx: usize,
    ) -> Result<Option<IdMap>, RfmpError> {
        let Some(&a) = self.proto_index.get(&from) else {
            return Ok(None);
        };
        let Some(&b) = self.proto_index.get(&to) else {
            return Ok(None);
        };
        if a == b || reg_idx >= self.names.len() {
            return Ok(None);
        }

        let mut iter_pairs = step_pairs(a, b);
        let (first_lo, first_down) = iter_pairs.next().expect("a != b guarantees >= 1 step");
        let Some(first_entry) = self.slots[slot_index(first_lo, reg_idx, first_down, self.names.len())] else {
            return Ok(None);
        };
        let mut acc = decode_record(&self.bytes, self.body_start, first_entry)?;

        for (lo, down) in iter_pairs {
            let Some(entry) = self.slots[slot_index(lo, reg_idx, down, self.names.len())] else {
                return Ok(None);
            };
            let next = decode_record(&self.bytes, self.body_start, entry)?;
            acc = acc.try_then(&next)?;
        }
        Ok(Some(acc))
    }

    /// Return a cached composed `IdMap` keyed by `(reg, from, to)`.
    ///
    /// Returns `Ok(None)` when `from == to`, either protocol is unknown, or any step lacks `reg`.
    pub fn compose(
        &self,
        from: i32,
        to: i32,
        reg: RfmpRegistry,
    ) -> Result<Option<Arc<IdMap>>, RfmpError> {
        self.compose_idx(from, to, reg.index())
    }

    /// Return a cached composed `IdMap` by raw registry index keyed by `(reg_idx, from, to)`.
    pub fn compose_idx(
        &self,
        from: i32,
        to: i32,
        reg_idx: usize,
    ) -> Result<Option<Arc<IdMap>>, RfmpError> {
        let key = (reg_idx, from, to);
        if let Ok(guard) = self.cache.read() {
            if let Some(hit) = guard.get(&key) {
                return Ok(Some(Arc::clone(hit)));
            }
        }
        let Some(composed) = self.compose_uncached_idx(from, to, reg_idx)? else {
            return Ok(None);
        };
        let arc = Arc::new(composed);
        if let Ok(mut guard) = self.cache.write() {
            let entry = guard.entry(key).or_insert_with(|| Arc::clone(&arc));
            return Ok(Some(Arc::clone(entry)));
        }
        Ok(Some(arc))
    }

    /// Walk adjacent cached hop tables one step at a time to map `id` from `from` to `to`.
    ///
    /// Provided as an independent reference check and benchmark baseline against [`Self::compose`].
    pub fn hop_lookup(
        &self,
        from: i32,
        to: i32,
        reg: RfmpRegistry,
        id: i32,
    ) -> Result<Option<i32>, RfmpError> {
        let Some(chain) = self.chain(from, to) else {
            return Ok(None);
        };
        if chain.len() < 2 {
            return Ok(None);
        }
        let mut cur = id;
        for w in chain.windows(2) {
            let Some(step) = self.table(w[0], w[1], reg)? else {
                return Ok(None);
            };
            let Some(next) = step.lookup(cur) else {
                return Ok(None);
            };
            cur = next;
        }
        Ok(Some(cur))
    }

    #[inline]
    fn entry_for_pair(&self, from: i32, to: i32, reg_idx: usize) -> Option<DirEntry> {
        if reg_idx >= self.names.len() {
            return None;
        }
        let &a = self.proto_index.get(&from)?;
        let &b = self.proto_index.get(&to)?;
        let (lo, down) = if a < b && b - a == 1 {
            (a, false)
        } else if b < a && a - b == 1 {
            (b, true)
        } else {
            return None;
        };
        self.slots[slot_index(lo, reg_idx, down, self.names.len())]
    }
}

#[inline]
fn slot_index(lo: usize, reg: usize, down: bool, width: usize) -> usize {
    (lo * width + reg) * 2 + usize::from(down)
}

fn step_pairs(a: usize, b: usize) -> impl Iterator<Item = (usize, bool)> {
    let down = a > b;
    let count = a.abs_diff(b);
    (0..count).map(move |i| {
        if down {
            (a - 1 - i, true)
        } else {
            (a + i, false)
        }
    })
}

fn read_varint(bytes: &[u8], at: &mut usize) -> Result<u64, RfmpError> {
    let start = *at;
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        let b = *bytes.get(*at).ok_or(RfmpError::Truncated { offset: *at })?;
        *at += 1;
        let payload = u64::from(b & 0x7f);
        if shift == 63 && payload > 1 {
            return Err(RfmpError::InvalidVarint { offset: start });
        }
        val |= payload << shift;
        if b < 0x80 {
            return Ok(val);
        }
        shift += 7;
        if shift > 63 {
            return Err(RfmpError::InvalidVarint { offset: start });
        }
    }
}

fn read_usize(bytes: &[u8], at: &mut usize) -> Result<usize, RfmpError> {
    let start = *at;
    let v = read_varint(bytes, at)?;
    usize::try_from(v).map_err(|_| RfmpError::InvalidVarint { offset: start })
}

fn zigzag_decode(v: u64) -> i64 {
    if (v & 1) == 1 {
        -((v >> 1) as i64) - 1
    } else {
        (v >> 1) as i64
    }
}

fn decode_record(bytes: &[u8], body_start: usize, entry: DirEntry) -> Result<IdMap, RfmpError> {
    let start_off = body_start
        .checked_add(entry.offset)
        .ok_or_else(|| RfmpError::InvalidRecord {
            lo: entry.lo,
            reg: entry.reg,
            down: entry.down,
            reason: "record offset overflow".to_owned(),
        })?;
    let end_off = start_off
        .checked_add(entry.length)
        .ok_or_else(|| RfmpError::InvalidRecord {
            lo: entry.lo,
            reg: entry.reg,
            down: entry.down,
            reason: "record end overflow".to_owned(),
        })?;
    let record = bytes
        .get(start_off..end_off)
        .ok_or_else(|| RfmpError::InvalidRecord {
            lo: entry.lo,
            reg: entry.reg,
            down: entry.down,
            reason: "record slice out of bounds".to_owned(),
        })?;

    let mut map = vec![0i32; entry.src_len];
    let mut pos = 0usize;
    let mut at = 0usize;
    while at < record.len() {
        let head = read_varint(record, &mut at)?;
        let run_len_u64 = head >> 1;
        let run_len = usize::try_from(run_len_u64).map_err(|_| RfmpError::InvalidRecord {
            lo: entry.lo,
            reg: entry.reg,
            down: entry.down,
            reason: "run length exceeds usize".to_owned(),
        })?;
        if run_len == 0 {
            return Err(RfmpError::InvalidRecord {
                lo: entry.lo,
                reg: entry.reg,
                down: entry.down,
                reason: "zero-length RLE run".to_owned(),
            });
        }
        let stop = pos.checked_add(run_len).ok_or_else(|| RfmpError::InvalidRecord {
            lo: entry.lo,
            reg: entry.reg,
            down: entry.down,
            reason: "run length overflows src_len".to_owned(),
        })?;
        if stop > entry.src_len {
            return Err(RfmpError::InvalidRecord {
                lo: entry.lo,
                reg: entry.reg,
                down: entry.down,
                reason: format!("run ends at {stop} past src_len {}", entry.src_len),
            });
        }
        let raw_val = read_varint(record, &mut at)?;
        if (head & 1) == 0 {
            let delta = zigzag_decode(raw_val);
            for (i, slot) in map[pos..stop].iter_mut().enumerate() {
                let src_id = (pos + i) as i64;
                let dst_i64 = src_id.checked_add(delta).ok_or_else(|| RfmpError::InvalidRecord {
                    lo: entry.lo,
                    reg: entry.reg,
                    down: entry.down,
                    reason: format!("delta {delta} overflows i64 at src={src_id}"),
                })?;
                if dst_i64 < 0 || dst_i64 >= entry.dst_len as i64 || dst_i64 > i32::MAX as i64 {
                    return Err(RfmpError::InvalidRecord {
                        lo: entry.lo,
                        reg: entry.reg,
                        down: entry.down,
                        reason: format!(
                            "delta target {dst_i64} out of range 0..{} at src={src_id}",
                            entry.dst_len
                        ),
                    });
                }
                *slot = dst_i64 as i32;
            }
        } else {
            if raw_val >= entry.dst_len as u64 || raw_val > i32::MAX as u64 {
                return Err(RfmpError::InvalidRecord {
                    lo: entry.lo,
                    reg: entry.reg,
                    down: entry.down,
                    reason: format!(
                        "const target {raw_val} out of range 0..{} at src={pos}",
                        entry.dst_len
                    ),
                });
            }
            map[pos..stop].fill(raw_val as i32);
        }
        pos = stop;
    }

    if pos != entry.src_len {
        return Err(RfmpError::InvalidRecord {
            lo: entry.lo,
            reg: entry.reg,
            down: entry.down,
            reason: format!("decoded {pos} entries, expected src_len {}", entry.src_len),
        });
    }

    Ok(IdMap {
        map,
        dst_len: entry.dst_len,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;
    use std::path::PathBuf;
    use std::time::Instant;

    const DEFAULT_REFRACT_MAPPINGS: &str = "/home/hen/.gemini/antigravity/brain/c428e385-c4d0-4f65-a03f-9f78e9fc7270/scratch/refract/engine/mappings/mappings.bin";

    fn require_rfmp_path() -> Option<PathBuf> {
        if let Ok(p) = std::env::var("BEICHEN_RFMP_MAPPINGS") {
            let pb = PathBuf::from(p);
            if pb.exists() {
                return Some(pb);
            }
        }
        let default = PathBuf::from(DEFAULT_REFRACT_MAPPINGS);
        if default.exists() {
            return Some(default);
        }
        eprintln!("skipping RFMP data test: set BEICHEN_RFMP_MAPPINGS to a valid mappings.bin");
        None
    }

    fn put_varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push(((v & 0x7f) as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    fn zigzag_encode(v: i64) -> u64 {
        if v < 0 {
            ((-(v + 1)) as u64) * 2 + 1
        } else {
            (v as u64) * 2
        }
    }

    fn build_synthetic_rfmp(entries: &[(usize, u8, u8, usize, usize, Vec<u8>)]) -> Vec<u8> {
        let mut body = Vec::new();
        let mut dir = Vec::new();
        put_varint(&mut dir, entries.len() as u64);
        for (lo, reg, down, src_len, dst_len, runs) in entries {
            let offset = body.len();
            body.extend_from_slice(runs);
            put_varint(&mut dir, *lo as u64);
            dir.push(*reg);
            dir.push(*down);
            put_varint(&mut dir, *src_len as u64);
            put_varint(&mut dir, *dst_len as u64);
            put_varint(&mut dir, offset as u64);
            put_varint(&mut dir, runs.len() as u64);
        }

        let mut out = Vec::new();
        out.extend_from_slice(&RFMP_MAGIC);
        out.push(RFMP_VERSION);
        put_varint(&mut out, 1);
        put_varint(&mut out, 4);
        out.extend_from_slice(b"item");
        put_varint(&mut out, 2);
        put_varint(&mut out, 47);
        put_varint(&mut out, 779);
        out.extend_from_slice(&dir);
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn corrupt_and_truncated_buffers_return_err_without_panic() {
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("empty", vec![]),
            ("short_header", b"RFMP".to_vec()),
            ("bad_magic", b"NOPE\x01\x00".to_vec()),
            ("bad_version", b"RFMP\x02\x00".to_vec()),
            ("truncated_varint", b"RFMP\x01\x80\x80".to_vec()),
            (
                "overflow_varint",
                b"RFMP\x01\x80\x80\x80\x80\x80\x80\x80\x80\x80\x02".to_vec(),
            ),
            ("zero_registries", b"RFMP\x01\x00".to_vec()),
            (
                "bad_utf8_name",
                vec![b'R', b'F', b'M', b'P', 1, 1, 2, 0xff, 0xfe],
            ),
            (
                "non_ascending_protocols",
                vec![
                    b'R', b'F', b'M', b'P', 1, 1, 1, b'a', 2, 100, 100, 0,
                ],
            ),
            (
                "single_protocol",
                vec![b'R', b'F', b'M', b'P', 1, 1, 1, b'a', 1, 47, 0],
            ),
        ];
        for (name, bytes) in cases {
            assert!(
                RfmpMappings::from_bytes(bytes).is_err(),
                "expected Err for corrupt case `{name}`"
            );
        }

        // Valid header with bad RLE record: zero-length run
        let mut zero_run = Vec::new();
        put_varint(&mut zero_run, 0); // len=0, kind=0
        put_varint(&mut zero_run, 0);
        let bytes = build_synthetic_rfmp(&[(0, 0, 0, 4, 4, zero_run)]);
        let maps = RfmpMappings::from_bytes(bytes).unwrap();
        assert!(maps.decode_table_idx(47, 779, 0).is_err());

        // Valid header with out-of-bounds const target
        let mut bad_const = Vec::new();
        put_varint(&mut bad_const, (4 << 1) | 1);
        put_varint(&mut bad_const, 99);
        let bytes = build_synthetic_rfmp(&[(0, 0, 0, 4, 4, bad_const)]);
        let maps = RfmpMappings::from_bytes(bytes).unwrap();
        assert!(maps.decode_table_idx(47, 779, 0).is_err());

        // Valid header with short run sum (3 < src_len 4)
        let mut short_run = Vec::new();
        put_varint(&mut short_run, 3 << 1);
        put_varint(&mut short_run, zigzag_encode(0));
        let bytes = build_synthetic_rfmp(&[(0, 0, 0, 4, 4, short_run)]);
        let maps = RfmpMappings::from_bytes(bytes).unwrap();
        assert!(maps.decode_table_idx(47, 779, 0).is_err());

        // Valid header with truncated record body
        let mut trunc = build_synthetic_rfmp(&[(0, 0, 0, 4, 4, vec![4 << 1, 0])]);
        trunc.pop();
        assert!(RfmpMappings::from_bytes(trunc).is_err());

        // Valid header with duplicate slot
        let mut ok_run = Vec::new();
        put_varint(&mut ok_run, 4 << 1);
        put_varint(&mut ok_run, zigzag_encode(0));
        let dup = build_synthetic_rfmp(&[
            (0, 0, 0, 4, 4, ok_run.clone()),
            (0, 0, 0, 4, 4, ok_run),
        ]);
        assert!(RfmpMappings::from_bytes(dup).is_err());

        // Valid header with delta exceeding i16::MAX (36288) — must succeed cleanly!
        let mut wide_run = Vec::new();
        put_varint(&mut wide_run, 2 << 1);
        put_varint(&mut wide_run, zigzag_encode(40_000));
        let wide = build_synthetic_rfmp(&[(0, 0, 0, 2, 40_002, wide_run)]);
        let maps = RfmpMappings::from_bytes(wide).unwrap();
        let t = maps.decode_table_idx(47, 779, 0).unwrap().unwrap();
        assert_eq!(t.lookup(0), Some(40_000));
        assert_eq!(t.lookup(1), Some(40_001));
        assert_eq!(t.lookup(2), None);
        assert_eq!(t.resolve(2, -1), -1);
    }

    #[test]
    fn real_rfmp_parses_all_tables_and_verifies_music_discs_and_composition() {
        let Some(path) = require_rfmp_path() else {
            return;
        };
        let raw_bytes = fs::read(&path).expect("read mappings.bin");
        let t0 = Instant::now();
        let maps = RfmpMappings::from_bytes(raw_bytes).expect("parse RFMP v1");
        let parse_us = t0.elapsed().as_secs_f64() * 1e6;

        assert_eq!(maps.protocols().len(), 52);
        assert_eq!(maps.protocols()[0], 47);
        assert_eq!(*maps.protocols().last().unwrap(), 779);
        assert_eq!(maps.registry_names().len(), 10);
        for reg in RfmpRegistry::ALL {
            assert_eq!(maps.registry_names()[reg.index()], reg.name());
        }
        assert_eq!(maps.table_count(), 870);

        // Verify all 870 directory entries decode cleanly with zero errors.
        let mut decoded_count = 0usize;
        let protos = maps.protocols();
        for w in protos.windows(2) {
            for &reg in &RfmpRegistry::ALL {
                if let Some(up) = maps.decode_table(w[0], w[1], reg).unwrap() {
                    decoded_count += 1;
                    assert!(!up.is_empty());
                }
                if let Some(down) = maps.decode_table(w[1], w[0], reg).unwrap() {
                    decoded_count += 1;
                    assert!(!down.is_empty());
                }
            }
        }
        assert_eq!(decoded_count, 870);

        // Single-table lazy decode timing (`779 -> 778` block_state).
        let t_single = Instant::now();
        let single_bs = maps
            .decode_table(779, 778, RfmpRegistry::BlockState)
            .unwrap()
            .expect("779->778 block_state");
        let single_us = t_single.elapsed().as_secs_f64() * 1e6;

        // Pre-1.13 `item_id * 16 + damage` music discs (`2256..=2267`, `36096..=36272`)
        // must decode and compose to 763 and 779 without i16 overflow.
        let items_47_393 = maps.compose(47, 393, RfmpRegistry::Item).unwrap().unwrap();
        let items_47_763 = maps.compose(47, 763, RfmpRegistry::Item).unwrap().unwrap();
        let items_47_779 = maps.compose(47, 779, RfmpRegistry::Item).unwrap().unwrap();
        assert!(items_47_779.len() > 2267 * 16);
        let mut disc_targets_763 = Vec::new();
        let mut disc_targets_779 = Vec::new();
        for disc_id in 2256..=2267 {
            let enc = disc_id * 16;
            assert!(enc > i16::MAX as i32, "encoded disc id must exceed i16::MAX");
            let d393 = items_47_393.lookup(enc).expect("disc in 47->393");
            let d763 = items_47_763.lookup(enc).expect("disc in 47->763");
            let d779 = items_47_779.lookup(enc).expect("disc in 47->779");
            assert!(d393 > 0 && d763 > 0 && d779 > 0);
            disc_targets_763.push(d763);
            disc_targets_779.push(d779);
        }
        disc_targets_763.sort_unstable();
        disc_targets_763.dedup();
        disc_targets_779.sort_unstable();
        disc_targets_779.dedup();
        assert_eq!(
            disc_targets_763.len(),
            12,
            "all 12 pre-1.13 music discs must map to 12 distinct 763 item IDs"
        );
        assert_eq!(
            disc_targets_779.len(),
            12,
            "all 12 pre-1.13 music discs must map to 12 distinct 779 item IDs"
        );

        // Verify reverse direction `763 -> 47` and `779 -> 47` map all 12 discs back > i16::MAX.
        let items_763_47 = maps.compose(763, 47, RfmpRegistry::Item).unwrap().unwrap();
        let items_779_47 = maps.compose(779, 47, RfmpRegistry::Item).unwrap().unwrap();
        for disc_id in 2256..=2267 {
            let enc = disc_id * 16;
            let fwd_763 = items_47_763.lookup(enc).unwrap();
            let fwd_779 = items_47_779.lookup(enc).unwrap();
            assert_eq!(items_763_47.lookup(fwd_763), Some(enc));
            assert_eq!(items_779_47.lookup(fwd_779), Some(enc));
        }

        // Verify composed `47 -> 779` and `779 -> 47` match hop-by-hop across every ID.
        // Note: `sound` has missing tables in several intermediate versions (46/102 tables),
        // so we verify `sound` over a contiguous present span AND verify `compose == None`
        // across the full `47 <-> 779` gap!
        for reg in [
            RfmpRegistry::BlockState,
            RfmpRegistry::Item,
            RfmpRegistry::EntityType,
            RfmpRegistry::Biome,
        ] {
            for (src, dst) in [(47, 779), (779, 47)] {
                let composed = maps
                    .compose(src, dst, reg)
                    .unwrap()
                    .unwrap_or_else(|| panic!("expected composed map for {reg:?} {src}->{dst}"));
                let chain = maps.chain(src, dst).unwrap();
                let hops: Vec<IdMap> = chain
                    .windows(2)
                    .map(|w| maps.decode_table(w[0], w[1], reg).unwrap().unwrap())
                    .collect();
                for id in 0..composed.len() as i32 {
                    let mut cur = id;
                    for h in &hops {
                        cur = h.lookup(cur).unwrap();
                    }
                    assert_eq!(
                        composed.lookup(id),
                        Some(cur),
                        "mismatch for {reg:?} {src}->{dst} id={id}"
                    );
                }
            }
        }

        // Sound: full `47 <-> 779` lacks intermediate tables; verify every contiguous present span!
        assert!(maps.compose(47, 779, RfmpRegistry::Sound).unwrap().is_none());
        assert!(maps.compose(779, 47, RfmpRegistry::Sound).unwrap().is_none());
        let mut sound_spans_checked = 0usize;
        for w in protos.windows(2) {
            if maps.has_table(w[0], w[1], RfmpRegistry::Sound) {
                for (src, dst) in [(w[0], w[1]), (w[1], w[0])] {
                    let composed = maps.compose(src, dst, RfmpRegistry::Sound).unwrap().unwrap();
                    for id in 0..composed.len() as i32 {
                        assert_eq!(
                            composed.lookup(id),
                            maps.hop_lookup(src, dst, RfmpRegistry::Sound, id).unwrap()
                        );
                    }
                    sound_spans_checked += 1;
                }
            }
        }
        assert!(sound_spans_checked >= 46);
        // Check a multi-hop sound span if present (e.g. find longest contiguous sound run).
        let mut best_span = (0usize, 0usize);
        let mut cur_start = 0usize;
        for i in 0..protos.len() - 1 {
            if maps.has_table(protos[i], protos[i + 1], RfmpRegistry::Sound) {
                if i + 1 - cur_start > best_span.1 - best_span.0 {
                    best_span = (cur_start, i + 1);
                }
            } else {
                cur_start = i + 1;
            }
        }
        assert!(best_span.1 > best_span.0);
        if best_span.1 - best_span.0 >= 2 {
            let (s_proto, e_proto) = (protos[best_span.0], protos[best_span.1]);
            for (src, dst) in [(s_proto, e_proto), (e_proto, s_proto)] {
                let composed = maps.compose(src, dst, RfmpRegistry::Sound).unwrap().unwrap();
                for id in 0..composed.len() as i32 {
                    assert_eq!(
                        composed.lookup(id),
                        maps.hop_lookup(src, dst, RfmpRegistry::Sound, id).unwrap()
                    );
                }
            }
        }

        // Cache hit returns the exact same Arc pointer.
        let bs_779_47_a = maps
            .compose(779, 47, RfmpRegistry::BlockState)
            .unwrap()
            .unwrap();
        let bs_779_47_b = maps
            .compose(779, 47, RfmpRegistry::BlockState)
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&bs_779_47_a, &bs_779_47_b));

        // Same-protocol compose returns None.
        assert!(maps.compose(763, 763, RfmpRegistry::Item).unwrap().is_none());

        // Benchmark: composed O(1) lookup vs cached hop-by-hop walk on `779 -> 47` BlockState.
        let n_ids = bs_779_47_a.len() as i32;
        let chain = maps.chain(779, 47).unwrap();
        let hop_arcs: Vec<Arc<IdMap>> = chain
            .windows(2)
            .map(|w| maps.table(w[0], w[1], RfmpRegistry::BlockState).unwrap().unwrap())
            .collect();
        let reps = 8usize;

        let t_comp = Instant::now();
        let mut comp_sum = 0i64;
        for _ in 0..reps {
            for id in 0..n_ids {
                comp_sum += bs_779_47_a.lookup(black_box(id)).unwrap_or(0) as i64;
            }
        }
        let comp_ns = t_comp.elapsed().as_nanos() as f64 / (reps as f64 * n_ids as f64);

        let t_hop = Instant::now();
        let mut hop_sum = 0i64;
        for _ in 0..reps {
            for id in 0..n_ids {
                let mut cur = black_box(id);
                for h in &hop_arcs {
                    cur = h.lookup(cur).unwrap_or(0);
                }
                hop_sum += cur as i64;
            }
        }
        let hop_ns = t_hop.elapsed().as_nanos() as f64 / (reps as f64 * n_ids as f64);
        assert_eq!(comp_sum, hop_sum);

        let total_lookups = reps * n_ids as usize;
        eprintln!(
            "RFMP BENCH: cold_parse={parse_us:.1}us single_decode_779_778_bs={single_us:.1}us ({} entries) \
             bs_779_47={} bytes ({} entries) item_779_47={} bytes ({} entries) \
             sound_best_span={}..{} ({} hops) \
             composed={comp_ns:.2}ns/lookup hop_by_hop={hop_ns:.2}ns/lookup speedup={:.1}x lookups={total_lookups}",
            single_bs.len(),
            bs_779_47_a.memory_bytes(),
            bs_779_47_a.len(),
            items_779_47.memory_bytes(),
            items_779_47.len(),
            protos[best_span.0],
            protos[best_span.1],
            best_span.1 - best_span.0,
            hop_ns / comp_ns.max(1e-9),
        );
    }
}
