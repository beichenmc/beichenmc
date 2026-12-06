#![no_main]

use beichen_proxy::config::PlHideConfig;
use beichen_proxy::plhide::{filter_commands_packet, is_command_blocked};
use beichen_proxy::status::{formatted_text_to_nbt, minimessage_to_component_json, split_host_port};
use beichen_via::ProtocolVersion;
use bytes::BytesMut;
use libfuzzer_sys::fuzz_target;
use mc_protocol::packets::{configuration, handshake, login, status};
use mc_protocol::{Decode, FrameDecoder, VarInt};

fuzz_target!(|data: &[u8]| {
    if data.len() > 65_536 {
        return;
    }

    // 1. FrameDecoder: uncompressed, compressed (threshold 256), and split-read delivery.
    {
        let mut dec = FrameDecoder::new();
        let mut buf = BytesMut::from(data);
        let _ = dec.decode(&mut buf);

        let mut dec_c = FrameDecoder::new();
        dec_c.set_threshold(256);
        let mut buf_c = BytesMut::from(data);
        let _ = dec_c.decode(&mut buf_c);

        if data.len() > 1 {
            let mut dec_s = FrameDecoder::new();
            dec_s.set_threshold(64);
            let mid = data.len() / 2;
            let mut chunk = BytesMut::from(&data[..mid]);
            let _ = dec_s.decode(&mut chunk);
            chunk.extend_from_slice(&data[mid..]);
            let _ = dec_s.decode(&mut chunk);
        }
    }

    // 2. Pre-play serverbound packet decoders (handshake, status, login, configuration).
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

    let mut r = data;
    if let Ok(id) = VarInt::decode(&mut r) {
        let _ = handshake::ServerboundHandshake::decode(id.0, r);
        let _ = status::ServerboundStatus::decode(id.0, r);
        let _ = login::ServerboundLogin::decode(id.0, r);
        let _ = configuration::ServerboundConfiguration::decode(id.0, r);
    }

    // 3. Status text / MiniMessage / host-port / PlHide command-graph filters.
    if let Ok(s) = std::str::from_utf8(data) {
        let _ = split_host_port(s);
        if s.len() <= 2048 {
            let _ = minimessage_to_component_json(s);
            let _ = formatted_text_to_nbt(s);
            let plhide = PlHideConfig::default();
            let _ = is_command_blocked(s, &plhide);
        }
    }

    if let Some((&ver_sel, rest)) = data.split_first() {
        let ver = ProtocolVersion::ALL[usize::from(ver_sel) % ProtocolVersion::COUNT];
        let plhide = PlHideConfig::default();
        let _ = filter_commands_packet(rest, ver, &plhide, false, false, &[]);
    }
});
