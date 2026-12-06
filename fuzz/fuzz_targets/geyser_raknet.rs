#![no_main]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use beichen_geyser::raknet::codec::{decode_ack_or_nack, decode_frame_set, read_raknet_addr};
use beichen_geyser::raknet::session::RakNetPeer;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > 65_536 {
        return;
    }

    // 1. Stateless RakNet v11 wire codecs.
    let _ = decode_frame_set(data);
    let _ = decode_ack_or_nack(data);
    let mut pos = 0usize;
    let _ = read_raknet_addr(data, &mut pos);

    // 2. Stateful RakNetPeer datagram state machine (split-packet reassembly,
    //    reliable dedup, ACK/NACK handling, handshake progression).
    let peer_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7)), 51234);
    let mut peer = RakNetPeer::new(peer_addr, 1400);
    let _ = peer.on_datagram(data);

    // Feed multiple length-prefixed datagrams (`u16 LE len | bytes`) to exercise
    // multi-packet split reassembly and sequence state transitions.
    let mut cur = data;
    let mut steps = 0usize;
    while cur.len() >= 2 && steps < 32 {
        let len = usize::from(u16::from_le_bytes([cur[0], cur[1]]));
        cur = &cur[2..];
        if len == 0 || len > cur.len() {
            break;
        }
        let (pkt, rest) = cur.split_at(len);
        cur = rest;
        let _ = peer.on_datagram(pkt);
        steps += 1;
    }
});
