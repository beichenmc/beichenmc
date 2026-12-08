#![no_main]

use beichen_bedrock::mapping::BedrockMappings;
use beichen_bedrock::proto::packets::{
    decode_container_close, decode_inventory_transaction, decode_item_stack_request,
    decode_mob_equipment_hotbar,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > 65_536 {
        return;
    }

    // 1. Direct beichen-bedrock inventory / ItemStackRequest decoders (all 20 action types).
    let _ = decode_item_stack_request(data);
    let _ = decode_inventory_transaction(data);
    let _ = decode_mob_equipment_hotbar(data);
    let _ = decode_container_close(data);

    // 2. BCBM v1 runtime mapping archive decoder resilience against untrusted blobs.
    let _ = BedrockMappings::decode_archive(data);
});
