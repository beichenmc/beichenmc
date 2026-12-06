#![no_main]

use beichen_geyser::proto::batch::decode_batch;
use beichen_geyser::proto::io::BedrockReader;
use beichen_geyser::proto::nbt::read_network_nbt_compound;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > 65_536 {
        return;
    }

    // 1. Bedrock 0xFE batch framing (both pre-compression and compressed Zlib/Snappy/None).
    let _ = decode_batch(data, false);
    let _ = decode_batch(data, true);

    // 2. Bedrock Network LE-VarInt NBT decoder (recursion/allocation bounds).
    let mut r = BedrockReader::new(data);
    let _ = read_network_nbt_compound(&mut r);

    // 3. Raw BedrockReader primitive codecs (VarUInt32, ZigZag VarInt32/64, strings, Vec3f).
    let mut pr = BedrockReader::new(data);
    let _ = pr.read_var_u32();
    let _ = pr.read_var_i32();
    let _ = pr.read_var_i64();
    let _ = pr.read_string(4096);
    let _ = pr.read_vec3f();
});
