#![no_main]

use beichen_via::{Phase, ProtocolVersion, ViaSession};
use libfuzzer_sys::fuzz_target;
use mc_protocol::{Decode, VarInt};

fuzz_target!(|data: &[u8]| {
    if data.len() < 3 || data.len() > 65_536 {
        return;
    }
    let client_idx = usize::from(data[0]) % ProtocolVersion::COUNT;
    let mut backend_idx = usize::from(data[1]) % ProtocolVersion::COUNT;
    if backend_idx == client_idx {
        backend_idx = (backend_idx + 1) % ProtocolVersion::COUNT;
    }
    let phase = match data[2] % 3 {
        0 => Phase::Login,
        1 => Phase::Configuration,
        _ => Phase::Play,
    };
    let rest = &data[3..];

    let client_ver = ProtocolVersion::ALL[client_idx];
    let backend_ver = ProtocolVersion::ALL[backend_idx];
    let mut session = ViaSession::new(client_ver, backend_ver);

    let mut r = rest;
    if let Ok(id) = VarInt::decode(&mut r) {
        let _ = session.translate_serverbound(phase, id.0, r);
    }

    if let Some((&pkt_id, body)) = rest.split_first() {
        let _ = session.translate_serverbound(phase, i32::from(pkt_id), body);
    }
});
