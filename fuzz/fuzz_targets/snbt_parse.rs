#![no_main]

use libfuzzer_sys::fuzz_target;

// `mc_nbt::snbt::parse` and `parse_compound` (command arguments), on the
// server's decode stack size (`mc_nbt::DECODE_THREAD_STACK`): SNBT recursion
// depth must stop where production decode threads do.
fuzz_target!(|data: &[u8]| {
    mc_nbt::run_on_decode_stack_scoped(|| {
        if let Ok(s) = std::str::from_utf8(data) {
            let _ = mc_nbt::snbt::parse(s);
            let _ = mc_nbt::snbt::parse_compound(s);
        }
    });
});
