#![no_main]

use libfuzzer_sys::fuzz_target;

// `mc_nbt::read_network` — the anonymous-tag network NBT form
// (`u8 type | body`) — and its quota-limited twin, on the server's decode stack
// size (`mc_nbt::DECODE_THREAD_STACK`).
fuzz_target!(|data: &[u8]| {
    mc_nbt::run_on_decode_stack_scoped(|| {
        let mut r = data;
        let _ = mc_nbt::read_network(&mut r);

        let mut r2 = data;
        let _ = mc_nbt::read_network_limited(&mut r2, &mut mc_nbt::Accounter::default_quota());
    });
});
