//! Tag tables for the Update Tags packet (`ClientboundUpdateTagsPacket`) and
//! gameplay tag membership checks (`state.is(tag)`).
//!
//! Source: vanilla `TagLoader` load of the vanilla pack inside `tools/extractor`
//! over exactly the registries `TagNetworkSerialization.serializeTagsToNetwork`
//! covers (static + synchronized registries with non-empty tags).
//!
//! Two forms per tag:
//! - network order (`all()`/`get()`): element order as bound by TagLoader —
//!   what vanilla puts on the wire.
//! - sorted (`*_sorted`/`*_contains`): for binary-search membership checks.

use std::sync::LazyLock;

use rustc_hash::FxHashMap;
use crate::blob::TAGS_SORTED as SORTED;

/// All registries that have tags, in extraction order. `LazyLock` — derefs to
/// `[TagRegistry]`, so `ALL.iter()` keeps working.
pub use crate::blob::TAGS_ALL as ALL;

/// One registry's tags for the Update Tags packet.
#[derive(Clone, Copy, Debug)]
pub struct TagRegistry {
    /// Registry key, e.g. "minecraft:block".
    pub name: &'static str,
    /// `(tag name, element ids in vanilla tag order)`.
    pub tags: &'static [(&'static str, &'static [i32])],
}

/// All tags of a registry (`name` = registry key). Network order.
#[inline]
pub fn registry(registry_name: &str) -> Option<&'static [(&'static str, &'static [i32])]> {
    let all: &[TagRegistry] = &ALL;
    all.binary_search_by(|r| r.name.cmp(registry_name))
        .ok()
        .map(|i| all[i].tags)
}

/// Ids in `registry_name/tag_name`, in vanilla tag order (for Update Tags).
/// Accepts names with or without the "minecraft:" prefix.
#[inline]
pub fn get(registry_name: &str, tag_name: &str) -> Option<&'static [i32]> {
    let tags = registry(registry_name)?;
    tags.iter().find(|(n, _)| tag_eq(n, tag_name)).map(|(_, ids)| *ids)
}

#[inline]
fn tag_eq(stored: &str, query: &str) -> bool {
    stored == query
        || (!query.contains(':') && stored.strip_prefix("minecraft:") == Some(query))
}

/// Sorted element ids for membership tests: `tags::sorted("minecraft:block", "mineable/axe")`.
/// Bare tag names are treated as "minecraft:<name>". Allocation-free.
///
/// One hash probe into `TAG_INDEX` (the binary-search form it replaced compared
/// dozens of strings per call; `sorted_by_search` in the tests is that oracle).
#[inline]
pub fn sorted(registry_name: &str, tag_name: &str) -> Option<&'static [u16]> {
    let reg = TAG_INDEX.registries.get(registry_name)?;
    if tag_name.contains(':') {
        reg.full.get(tag_name).copied()
    } else {
        reg.bare.get(tag_name).copied()
    }
}

/// `element_id ∈ registry_name/tag_name`.
#[inline]
pub fn contains(registry_name: &str, tag_name: &str, element_id: u16) -> bool {
    sorted(registry_name, tag_name).is_some_and(|ids| ids.binary_search(&element_id).is_ok())
}

/// Block-tag membership by block id (`state.is(tag)` is a block-level check).
/// One hash probe plus one bit read; hot loops hoist the probe with
/// [`block_bitset`].
#[inline]
pub fn block_contains(tag_name: &str, block_id: u16) -> bool {
    block_bitset(tag_name).is_some_and(|bits| bitset_contains(bits, block_id))
}

/// Dense bitsets of the `minecraft:block` tags, indexed by block id — built
/// once on first use (the tables are static extraction data; the registry
/// never mutates). A membership test against one of these is a single bit
/// read instead of the sorted table's binary search.
/// The bitsets live in `table` once each; `full` and `bare` are only indexes
/// into it (a bare key aliases the same `minecraft:`-namespaced tag's row, so
/// storing the rows under both key forms duplicated every bitset).
struct BlockBitsets {
    table: Vec<Box<[u64]>>,
    full: FxHashMap<&'static str, u32>,
    bare: FxHashMap<&'static str, u32>,
}

static BLOCK_BITSETS: LazyLock<BlockBitsets> = LazyLock::new(|| {
    let words = crate::block::Block::count().div_ceil(64);
    let mut idx = BlockBitsets { table: Vec::new(), full: FxHashMap::default(), bare: FxHashMap::default() };
    let Some(reg) = SORTED.iter().find(|r| r.name == "minecraft:block") else {
        return idx;
    };
    for &(name, ids) in reg.tags {
        let mut bits = vec![0u64; words].into_boxed_slice();
        for &id in ids {
            let id = id as usize;
            bits[id / 64] |= 1u64 << (id % 64);
        }
        let row = idx.table.len() as u32;
        idx.table.push(bits);
        if let Some(path) = name.strip_prefix("minecraft:") {
            idx.bare.entry(path).or_insert(row);
        }
        idx.full.entry(name).or_insert(row);
    }
    idx
});

/// The dense block-id bitset of a `minecraft:block` tag (`tag_name` like
/// "minecraft:leaves" or "leaves"), for hot loops that hoist the lookup:
/// [`bitset_contains`]`(bits, id)` iff block `id` is in the tag. The slice is
/// shared out of the static index and never mutated.
#[inline]
pub fn block_bitset(tag_name: &str) -> Option<&'static [u64]> {
    let row = if tag_name.contains(':') {
        BLOCK_BITSETS.full.get(tag_name)
    } else {
        BLOCK_BITSETS.bare.get(tag_name)
    }?;
    // `BLOCK_BITSETS` is a static `LazyLock` whose table never mutates after
    // initialization, so the row slice outlives the probe as `'static`.
    Some(&BLOCK_BITSETS.table[*row as usize][..])
}

/// `bitset` membership test for a block id ([`block_bitset`] rows).
#[inline]
pub fn bitset_contains(bitset: &[u64], id: u16) -> bool {
    bitset.get(id as usize / 64).is_some_and(|word| word & (1u64 << (id % 64)) != 0)
}

/// Item-tag membership by item id.
#[inline]
pub fn item_contains(tag_name: &str, item_id: u16) -> bool {
    contains("minecraft:item", tag_name, item_id)
}

/// Internal sorted-lookup row for `sorted()`.
#[derive(Clone)]
pub(crate) struct SortedTagRegistry {
    pub name: &'static str,
    /// `(tag name, sorted element ids)`.
    pub tags: &'static [(&'static str, &'static [u16])],
}

/// `sorted()`'s lookup tables, built once from `SORTED`: per registry, full
/// tag names and the `minecraft:`-namespace tags keyed by path.
struct TagIndex {
    registries: FxHashMap<&'static str, RegistryTags>,
}

#[derive(Default)]
struct RegistryTags {
    full: FxHashMap<&'static str, &'static [u16]>,
    bare: FxHashMap<&'static str, &'static [u16]>,
}

static TAG_INDEX: LazyLock<TagIndex> = LazyLock::new(|| {
    let mut registries = FxHashMap::default();
    for reg in SORTED.iter() {
        let mut idx = RegistryTags::default();
        for &(name, ids) in reg.tags {
            idx.full.entry(name).or_insert(ids);
            if let Some(path) = name.strip_prefix("minecraft:") {
                idx.bare.entry(path).or_insert(ids);
            }
        }
        registries.insert(reg.name, idx);
    }
    TagIndex { registries }
});

#[cfg(test)]
mod tests {
    use super::*;

    /// The binary-search `sorted` that `TAG_INDEX` replaced; the oracle for
    /// the equivalence test below.
    fn sorted_by_search(registry_name: &str, tag_name: &str) -> Option<&'static [u16]> {
        let all: &[SortedTagRegistry] = &SORTED;
        let reg = all
            .binary_search_by(|r| r.name.cmp(registry_name))
            .ok()
            .map(|i| &all[i])?;
        if tag_name.contains(':') {
            return reg
                .tags
                .binary_search_by(|(n, _)| n.cmp(&tag_name))
                .ok()
                .map(|i| reg.tags[i].1);
        }
        let lo = reg.tags.partition_point(|(n, _)| *n < "minecraft:");
        let hi = lo + reg.tags[lo..].partition_point(|(n, _)| n.starts_with("minecraft:"));
        reg.tags[lo..hi]
            .binary_search_by(|(n, _)| n["minecraft:".len()..].cmp(tag_name))
            .ok()
            .map(|i| reg.tags[lo + i].1)
    }

    #[test]
    fn index_agrees_with_binary_search_for_every_tag() {
        let mut probes: Vec<String> = ["", "minecraft:", "no_such_tag", "minecraft:no_such", "x:y", "#minecraft:walls"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        for reg in SORTED.iter() {
            // Tag names are unique and sorted: the binary-search oracle relies on it.
            assert!(reg.tags.windows(2).all(|w| w[0].0 < w[1].0), "{} tags not strictly sorted", reg.name);
            for &(name, ids) in reg.tags {
                assert_eq!(sorted(reg.name, name), Some(ids), "{} {name}", reg.name);
                assert_eq!(sorted(reg.name, name), sorted_by_search(reg.name, name), "{} {name}", reg.name);
                if let Some(path) = name.strip_prefix("minecraft:") {
                    assert_eq!(sorted(reg.name, path), sorted_by_search(reg.name, path), "{} {path}", reg.name);
                    probes.push(path.to_string());
                }
                probes.push(name.to_string());
            }
            for q in &probes {
                assert_eq!(sorted(reg.name, q), sorted_by_search(reg.name, q), "{} {q}", reg.name);
            }
        }
        assert_eq!(
            sorted("minecraft:no_such_registry", "walls"),
            sorted_by_search("minecraft:no_such_registry", "walls")
        );
    }
    /// The dense bitset answers exactly what the sorted-table binary search
    /// answers, for every block id and every block tag (plus unknown probes).
    #[test]
    fn block_bitset_agrees_with_sorted_membership() {
        let reg = SORTED.iter().find(|r| r.name == "minecraft:block").expect("block tags");
        let count = crate::block::Block::count() as u16;
        for &(name, ids) in reg.tags {
            let bits = block_bitset(name).unwrap_or_else(|| panic!("bitset for {name}"));
            for id in 0..count {
                assert_eq!(
                    bitset_contains(bits, id),
                    ids.binary_search(&id).is_ok(),
                    "{name} block {id}"
                );
            }
            if let Some(path) = name.strip_prefix("minecraft:") {
                // The bare key aliases the one shared row — same backing memory, not a copy.
                assert_eq!(block_bitset(path).map(<[u64]>::as_ptr), Some(bits.as_ptr()), "{path} bare alias");
            }
        }
        assert!(block_bitset("minecraft:no_such_tag").is_none());
        assert!(block_bitset("no_such_tag").is_none());
    }
}
