#![no_main]

use libfuzzer_sys::fuzz_target;
use mc_data::pack::{PackSource, PackStack, MAX_ENTRIES, MAX_ENTRY_BYTES, MAX_TOTAL_BYTES};

fuzz_target!(|data: &[u8]| {
    let Ok(pack) = PackSource::from_zip_bytes("fuzz.zip", data.to_vec()) else {
        return;
    };
    if let PackSource::Zip { ref archive, .. } = pack {
        assert!(archive.entries().len() <= MAX_ENTRIES);
        for entry in archive.entries() {
            assert!(!entry.name.starts_with('/'));
            assert!(!entry.name.contains('\\'));
            assert!(!entry.name.split('/').any(|seg| seg == ".."));
        }
    }
    let stack = PackStack::from_sources(vec![pack]);
    let mut total = 0u64;
    if let Ok(collected) = stack.collect_latest("loot_table", "json", MAX_ENTRY_BYTES) {
        for bytes in collected.entries.values() {
            assert!(bytes.len() as u64 <= MAX_ENTRY_BYTES);
            total = total.saturating_add(bytes.len() as u64);
            assert!(total <= MAX_TOTAL_BYTES);
        }
    }
});
