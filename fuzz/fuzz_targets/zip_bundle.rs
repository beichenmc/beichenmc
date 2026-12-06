#![no_main]

use libfuzzer_sys::fuzz_target;

use std::path::Component;

use beichen_server::plugins::api::bundle::{
    MAX_ENTRIES, MAX_ENTRY_BYTES, MAX_TOTAL_BYTES, plan_unpack,
};

// The input is a whole bundle archive, the `zip` argument of `unpack_bundle`
// (`world.create-level-from-bundle`, the lobby bundle). `plan_unpack` is the
// in-memory half of that unpack: the same reader (end-of-central-directory,
// stored/deflate entries, CRC-32, caps) and the same name walk (`DIM1/` strip,
// root-metadata skip, zip-slip guard), but no disk writes, so an iteration is
// pure computation. Every planned file must stay inside the destination and
// inside the caps. A refusal is an `Err` and is expected; a panic is a finding.
// Symlink entries (unix `S_IFLNK`) are not special in the plan: they come out as
// plain files, which the disk unpack writes the same way (see the unit test
// `symlink_entry_unpacks_as_a_plain_file`).
fuzz_target!(|data: &[u8]| {
    let Ok(files) = plan_unpack(data) else {
        return;
    };
    assert!(files.len() <= MAX_ENTRIES, "{} files", files.len());
    let mut total = 0u64;
    for (rel, len) in &files {
        let len = *len as u64;
        assert!(len <= MAX_ENTRY_BYTES, "{rel:?} holds {len} bytes");
        total += len;
        assert!(total <= MAX_TOTAL_BYTES, "{total} bytes unpacked");
        assert!(rel.is_relative() && !rel.as_os_str().is_empty(), "{rel:?}");
        assert!(
            rel.components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
            "{rel:?} escapes the destination"
        );
        assert!(!rel.to_string_lossy().contains('\\'), "{rel:?}");
    }
});
