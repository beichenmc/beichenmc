#![no_main]

use libfuzzer_sys::fuzz_target;

use mc_protocol::packets::{configuration, handshake, login, status};
use mc_protocol::{Decode, VarInt};

// Fuzzes every pre-play serverbound packet decoder exposed before authentication
// or play state: handshake, status, login, and configuration. Runs on the
// server's decode stack size (`mc_nbt::DECODE_THREAD_STACK`).
fuzz_target!(|data: &[u8]| {
    mc_nbt::run_on_decode_stack_scoped(|| {
        // Mode 1: first byte selects (state, packet id) directly so the fuzzer
        // reaches every pre-play decoder even from short mutations.
        if let Some((&sel, rest)) = data.split_first() {
            let state = sel & 0x03;
            let id = i32::from((sel >> 2) & 0x0f);
            match state {
                0 => {
                    let _ = handshake::ServerboundHandshake::decode(id, rest);
                }
                1 => {
                    let _ = status::ServerboundStatus::decode(id, rest);
                }
                2 => {
                    let _ = login::ServerboundLogin::decode(id, rest);
                }
                _ => {
                    let _ = configuration::ServerboundConfiguration::decode(id, rest);
                }
            }
        }

        // Mode 2: raw wire frame body (`VarInt packet_id | payload`) across all
        // four pre-play states.
        let mut r = data;
        if let Ok(id) = VarInt::decode(&mut r) {
            let _ = handshake::ServerboundHandshake::decode(id.0, r);
            let _ = status::ServerboundStatus::decode(id.0, r);
            let _ = login::ServerboundLogin::decode(id.0, r);
            let _ = configuration::ServerboundConfiguration::decode(id.0, r);
        }

        // Mode 3: direct online-mode encryption handshake packets (Hello & KeyResponse).
        let mut kr = data;
        let _ = login::KeyResponse::decode(&mut kr);
        let mut hr = data;
        let _ = login::Hello::decode(&mut hr);
    });
});
