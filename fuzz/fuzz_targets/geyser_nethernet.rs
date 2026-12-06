#![no_main]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::AtomicU32;
use std::sync::Arc;

use beichen_geyser::config::GeyserConfig;
use beichen_geyser::nethernet::framing::{
    parse_stun_binding_request, parse_stun_xor_mapped_address, segment_nethernet_message,
    NetherNetReassembler,
};
use beichen_geyser::nethernet::signaling::{SignalCommand, SignalingState};
use beichen_geyser::nethernet::webrtc::{ensure_crypto_provider, is_webrtc_udp, NetherNetMediaHub};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > 32_768 {
        return;
    }
    ensure_crypto_provider();

    // 1. RFC 7983 UDP demux + RFC 5389 STUN parsers.
    let _ = is_webrtc_udp(data);
    let _ = parse_stun_binding_request(data);
    let _ = parse_stun_xor_mapped_address(data);

    // 2. NetherNet ReliableDataChannel segment reassembler (single & multi-segment).
    let mut reasm = NetherNetReassembler::default();
    let _ = reasm.push(data);
    let mut cur = data;
    let mut segs = 0usize;
    while cur.len() >= 2 && segs < 32 {
        let len = usize::from(u16::from_le_bytes([cur[0], cur[1]]));
        cur = &cur[2..];
        if len == 0 || len > cur.len() {
            break;
        }
        let (seg, rest) = cur.split_at(len);
        cur = rest;
        let _ = reasm.push(seg);
        segs += 1;
    }
    if data.len() <= 2048 {
        let _ = segment_nethernet_message(data);
    }

    // 3. HTTP signaling command parser + SignalingState & str0m SDP/ICE ingestion.
    if let Ok(text) = std::str::from_utf8(data) {
        if let Ok(cmd) = SignalCommand::parse(text) {
            let _ = cmd.format();
            let cfg = Arc::new(GeyserConfig::default());
            let local_udp = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 19132);
            let hub = Arc::new(NetherNetMediaHub::new(local_udp, &[]));
            let state = SignalingState::new(
                cfg,
                12345,
                19132,
                Arc::new(AtomicU32::new(0)),
                Some(Arc::clone(&hub)),
            );
            let _ = state.handle_signal(cmd);
        }
    }

    // 4. Raw UDP packet fed into NetherNetMediaHub (str0m ICE/STUN/DTLS demux).
    let local_udp = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 19132);
    let remote = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9)), 49152);
    let hub = NetherNetMediaHub::new(local_udp, &[]);
    let (conn_tx, _conn_rx) = tokio::sync::mpsc::unbounded_channel();
    let _ = hub.on_udp_packet(data, remote, &conn_tx);
});
