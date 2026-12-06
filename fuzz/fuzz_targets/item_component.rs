#![no_main]

use libfuzzer_sys::fuzz_target;

use mc_protocol::{DataComponentPatch, Decode, Slot};

// `Slot::decode_untrusted` — the container-click wire slot with its
// `DataComponentPatch` — plus the patch codec on its own, on the server's
// decode stack size (`mc_nbt::DECODE_THREAD_STACK`).
fuzz_target!(|data: &[u8]| {
    mc_nbt::run_on_decode_stack_scoped(|| {
        let mut r = data;
        let _ = Slot::decode_untrusted(&mut r);

        let mut r2 = data;
        let _ = DataComponentPatch::decode(&mut r2);
    });
});
