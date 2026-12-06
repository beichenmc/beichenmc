#![no_main]

use libfuzzer_sys::fuzz_target;

use mc_protocol::packets::play_serverbound::ServerboundPlay;
use mc_protocol::VarInt;
use mc_protocol::Decode;

// `ServerboundPlay::decode` for every protocol-777 play serverbound packet id
// (0..=68), on the server's decode stack size (`mc_nbt::DECODE_THREAD_STACK`).
fuzz_target!(|data: &[u8]| {
    mc_nbt::run_on_decode_stack_scoped(|| {
        if let Some(&id_byte) = data.first() {
            let id = i32::from(id_byte % 69);
            let _ = ServerboundPlay::decode(id, &data[1..]);
        }

        // Seed-format path: leading VarInt packet id + body, as the frame
        // decoder hands it to the dispatcher.
        let mut r = data;
        if let Ok(id) = VarInt::decode(&mut r) {
            let _ = ServerboundPlay::decode(id.0, r);
        }
    });
});
