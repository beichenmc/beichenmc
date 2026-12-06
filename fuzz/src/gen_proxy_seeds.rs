//! Regenerates `fuzz/seeds/<target>/` — committed seed corpora for all
//! BeichenProxy libFuzzer targets.
//!
//! Run from `fuzz/`:
//! ```sh
//! cargo run --release --bin gen_seeds
//! ```

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use beichen_auth::hash::{format_authme_sha256, hash_pbkdf2_sha256};
use beichen_auth::totp::base32_encode;
use beichen_geyser::auth::build_test_login_packet;
use beichen_geyser::config::CompressionAlgo;
use beichen_geyser::nethernet::framing::{
    encode_stun_binding_response, segment_nethernet_message, STUN_BINDING_REQUEST,
    STUN_MAGIC_COOKIE,
};
use beichen_geyser::nethernet::signaling::SignalCommand;
use beichen_geyser::proto::batch::encode_batch;
use uuid::Uuid;
use beichen_geyser::proto::io::BedrockWriter;
use beichen_geyser::proto::nbt::write_network_nbt_compound;
use beichen_geyser::proto::packets::{
    encode_command_request, encode_request_network_settings,
};
use beichen_geyser::raknet::codec::{
    encode_ack_or_nack, encode_frame_set, Frame, FrameSet, Reliability, ID_ACK,
};
use beichen_via::ProtocolVersion;
use mc_nbt::{Compound, Tag};
use mc_protocol::{encode_frame, Encode, VarInt};

fn main() {
    let root = PathBuf::from("seeds");
    gen_haproxy(&root);
    gen_java_frame_preplay(&root);
    gen_via_targets(&root);
    gen_auth_parsers(&root);
    gen_geyser_raknet(&root);
    gen_geyser_nethernet(&root);
    gen_geyser_bedrock_batch(&root);
    gen_geyser_bedrock_packets(&root);
    println!("seeds written under {}", root.display());
}

fn put(dir: &Path, name: &str, bytes: &[u8]) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join(name), bytes).unwrap();
}

fn gen_haproxy(root: &Path) {
    let dir = root.join("haproxy_header");
    put(&dir, "v1_tcp4", b"PROXY TCP4 198.51.100.42 10.0.0.1 54321 25565\r\n\x10\x00");
    put(&dir, "v1_tcp6", b"PROXY TCP6 2001:db8::1 ::1 54321 25565\r\n");
    put(&dir, "v1_unknown", b"PROXY UNKNOWN\r\n");

    let mut v2_ipv4 = Vec::new();
    v2_ipv4.extend_from_slice(b"\r\n\r\n\0\r\nQUIT\n");
    v2_ipv4.push(0x21); // v2 PROXY
    v2_ipv4.push(0x11); // AF_INET STREAM
    v2_ipv4.extend_from_slice(&12u16.to_be_bytes());
    v2_ipv4.extend_from_slice(&[203, 0, 113, 5, 10, 0, 0, 1]);
    v2_ipv4.extend_from_slice(&44444u16.to_be_bytes());
    v2_ipv4.extend_from_slice(&25565u16.to_be_bytes());
    put(&dir, "v2_ipv4", &v2_ipv4);

    let mut v2_local = Vec::new();
    v2_local.extend_from_slice(b"\r\n\r\n\0\r\nQUIT\n");
    v2_local.push(0x20);
    v2_local.push(0x00);
    v2_local.extend_from_slice(&0u16.to_be_bytes());
    put(&dir, "v2_local", &v2_local);

    put(&dir, "invalid_garbage", b"GET / HTTP/1.1\r\n\r\n");
}

fn gen_java_frame_preplay(root: &Path) {
    let dir = root.join("java_frame_preplay");
    let mut uncompressed = Vec::new();
    encode_frame(0x00, &[0x89, 0x06, 0x09, b'l', b'o', b'c', b'a', b'l', b'h', b'o', b's', b't', 0x63, 0xDD, 0x02], None, &mut uncompressed);
    put(&dir, "handshake_uncompressed", &uncompressed);

    let mut compressed = Vec::new();
    let big = vec![b'A'; 400];
    encode_frame(0x02, &big, Some(256), &mut compressed);
    put(&dir, "compressed_frame", &compressed);

    put(&dir, "minimessage", b"<gradient:#ff0000:#00ff00><bold>Beichen</bold></gradient> &aHello");
    put(&dir, "host_port", b"[2001:db8::1]:25565");
}

fn gen_via_targets(root: &Path) {
    let cb_dir = root.join("via_clientbound");
    let sb_dir = root.join("via_serverbound");
    let deep_dir = root.join("via_chunks_items_meta");

    // 777 (idx 8) <-> 769 (idx 0) across phases 0, 1, 2
    for (phase_i, name) in [(0u8, "login"), (1u8, "config"), (2u8, "play")] {
        let mut s = vec![8u8, 0u8, phase_i];
        VarInt(0).encode(&mut s);
        s.extend_from_slice(&[0u8; 16]);
        put(&cb_dir, &format!("777_to_769_{name}"), &s);

        let mut s2 = vec![0u8, 8u8, phase_i];
        VarInt(0).encode(&mut s2);
        s2.extend_from_slice(&[0u8; 16]);
        put(&sb_dir, &format!("769_to_777_{name}"), &s2);
    }

    for op in 0u8..11 {
        let mut s = vec![8u8, 0u8, op];
        VarInt(1).encode(&mut s);
        s.extend_from_slice(&[0, 1, 2, 3, 4, 5, 6, 7, 0xff]);
        put(&deep_dir, &format!("op_{op}_777_to_769"), &s);

        let mut s2 = vec![0u8, (ProtocolVersion::COUNT - 1) as u8, op];
        VarInt(1).encode(&mut s2);
        s2.extend_from_slice(&[0x0a, 0x00, 0x00]);
        put(&deep_dir, &format!("op_{op}_769_to_777"), &s2);
    }
}

fn gen_auth_parsers(root: &Path) {
    let dir = root.join("auth_parsers");
    let sha = format_authme_sha256("secret123", "abcdef0123456789");
    put(&dir, "authme_sha256", format!("secret123\0{sha}").as_bytes());
    let pbkdf2 = hash_pbkdf2_sha256("secret123", 16);
    put(&dir, "pbkdf2_low_rounds", format!("secret123\0{pbkdf2}").as_bytes());
    let b32 = base32_encode(b"12345678901234567890");
    put(&dir, "totp_secret", format!("{b32}\0123456").as_bytes());
    put(&dir, "cidr_and_uuid", b"192.0.2.0/24\0550e8400-e29b-41d4-a716-446655440000");
}

fn gen_geyser_raknet(root: &Path) {
    let dir = root.join("geyser_raknet");
    let fs = FrameSet {
        sequence_number: 1,
        frames: vec![Frame {
            reliability: Reliability::ReliableOrdered,
            reliable_index: Some(0),
            sequenced_index: None,
            ordered_index: Some(0),
            order_channel: 0,
            split: None,
            payload: vec![0xFE, 0xFF, 0x01, 0x01],
        }],
    };
    put(&dir, "frameset_reliable_ordered", &encode_frame_set(&fs));
    put(&dir, "ack_range", &encode_ack_or_nack(ID_ACK, vec![0, 1, 2, 5, 10]));
}

fn gen_geyser_nethernet(root: &Path) {
    let dir = root.join("geyser_nethernet");
    let cmd = SignalCommand::ConnectRequest {
        connection_id: 42,
        sdp_offer: "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n".into(),
    };
    put(&dir, "signal_connect_request", cmd.format().as_bytes());

    let mut stun_req = Vec::new();
    stun_req.extend_from_slice(&STUN_BINDING_REQUEST.to_be_bytes());
    stun_req.extend_from_slice(&0u16.to_be_bytes());
    stun_req.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    stun_req.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    put(&dir, "stun_binding_req", &stun_req);

    let mapped = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1)), 19132);
    put(&dir, "stun_binding_resp", &encode_stun_binding_response(&[7u8; 12], mapped, None));

    let segs = segment_nethernet_message(b"\xfe\xffhello bedrock");
    put(&dir, "nethernet_seg0", &segs[0]);
}

fn gen_geyser_bedrock_batch(root: &Path) {
    let dir = root.join("geyser_bedrock_batch");
    let pkt = encode_request_network_settings(944);
    put(&dir, "batch_uncompressed", &encode_batch(&[pkt.clone()], false, CompressionAlgo::None, 0).unwrap());
    put(&dir, "batch_zlib", &encode_batch(&[pkt.clone()], true, CompressionAlgo::Zlib, 0).unwrap());
    put(&dir, "batch_snappy", &encode_batch(&[pkt], true, CompressionAlgo::Snappy, 0).unwrap());

    let mut w = BedrockWriter::with_capacity(64);
    let mut c = Compound::new();
    c.insert("name".to_string(), Tag::String("minecraft:stone".to_string()));
    c.insert("val".to_string(), Tag::Int(42));
    write_network_nbt_compound(&mut w, "", &c);
    put(&dir, "network_nbt", w.as_slice());

    // Snappy declared-length bomb probe (small frame declaring huge uncompressed len)
    put(&dir, "snappy_huge_len_probe", &[0xFE, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0x07]);
}

fn gen_geyser_bedrock_packets(root: &Path) {
    let dir = root.join("geyser_bedrock_packets");
    let rns = encode_request_network_settings(944);
    let mut s0 = vec![0u8];
    s0.extend_from_slice(&rns.body);
    put(&dir, "request_network_settings", &s0);

    let login = build_test_login_packet(944, "Steve", "2535412345678901", Uuid::nil());
    let mut s1 = vec![1u8];
    s1.extend_from_slice(&login.body);
    put(&dir, "login_jwt", &s1);

    let cmd = encode_command_request("/help");
    let mut s5 = vec![5u8];
    s5.extend_from_slice(&cmd.body);
    put(&dir, "command_request", &s5);
}
