#![no_main]

use beichen_via::{chunks, commands, items, metadata, particles, text, ProtocolVersion};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() < 3 || data.len() > 32_768 {
        return;
    }
    let src_idx = usize::from(data[0]) % ProtocolVersion::COUNT;
    let mut dst_idx = usize::from(data[1]) % ProtocolVersion::COUNT;
    if dst_idx == src_idx {
        dst_idx = (dst_idx + 1) % ProtocolVersion::COUNT;
    }
    let src = ProtocolVersion::ALL[src_idx];
    let dst = ProtocolVersion::ALL[dst_idx];
    let op = data[2] % 11;
    let body = &data[3..];
    let mut r = body;
    let mut out = Vec::with_capacity(256);

    match op {
        0 => {
            let _ = chunks::translate_level_chunk_with_light(&mut r, &mut out, src, dst, 24, &[]);
        }
        1 => {
            let _ = chunks::translate_light_update(&mut r, &mut out, src, dst);
        }
        2 => {
            let _ = chunks::translate_section_blocks_update(&mut r, &mut out, src, dst);
        }
        3 => {
            let _ = items::translate_slot(&mut r, &mut out, src, dst);
        }
        4 => {
            let _ = items::translate_component_patch(&mut r, &mut out, src, dst);
        }
        5 => {
            let _ = items::translate_hashed_slot(&mut r, &mut out, src, dst);
        }
        6 => {
            let _ = items::translate_merchant_offers(&mut r, &mut out, src, dst);
        }
        7 => {
            let _ = metadata::translate_set_entity_data(
                &mut r,
                &mut out,
                src,
                dst,
                Some("minecraft:player"),
            );
        }
        8 => {
            let _ = commands::translate_commands(&mut r, &mut out, src, dst);
        }
        9 => {
            let _ = particles::translate_particle(&mut r, &mut out, src, dst);
        }
        _ => {
            let _ = text::copy_text_nbt(&mut r, &mut out, src, dst);
        }
    }
});
