//! Regenerates `fuzz/seeds/<target>/` — the committed seed corpora for the
//! fuzz targets. Run from the `fuzz/` dir:
//!
//! ```sh
//! cargo run --release --bin gen_seeds
//! ```
//!
//! Then `cargo +nightly fuzz run <target> seeds/<target>` (or let
//! `cargo xtask fuzz <target> <secs>` do it). Seeds come from real encoder
//! output and committed test fixtures (`crates/protocol/tests/fixtures/`),
//! plus a few hand-rolled edge inputs.

use std::fs;
use std::path::{Path, PathBuf};

use mc_data::item::Item;
use mc_nbt::{Compound, Tag};
use mc_protocol::item::DataComponentPatch;
use mc_protocol::packets::{configuration, handshake, login, status};
use mc_protocol::{Encode, ItemStack, Slot, VarInt};

fn main() {
    let root = PathBuf::from("seeds");
    gen_frame_decode(&root);
    gen_play_serverbound(&root);
    gen_pre_play_decode(&root);
    gen_velocity_forwarding(&root);
    gen_rcon_frame(&root);
    gen_item_component(&root);
    gen_snbt_parse(&root);
    gen_nbt_network(&root);
    println!("seeds written under {}", root.display());
}

fn put(dir: &Path, name: &str, bytes: &[u8]) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join(name), bytes).unwrap();
}

fn varint(v: i32, out: &mut Vec<u8>) {
    VarInt(v).encode(out);
}

fn hex_bytes(hex: &str) -> Vec<u8> {
    let hex = hex.trim();
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn gen_frame_decode(root: &Path) {
    let dir = root.join("frame_decode");

    // One uncompressed frame: VarInt len | body.
    let body = b"\x00\x02hi";
    let mut f = Vec::new();
    varint(body.len() as i32, &mut f);
    f.extend_from_slice(body);
    put(&dir, "uncompressed_frame", &f);

    // Compressed stream: a body over the 256 threshold so
    // `encode_frame(body, Some(256))` writes a real deflate blob.
    let big = vec![0x61u8; 600];
    let mut out = Vec::new();
    mc_protocol::encode_frame(0x2E, &big, Some(256), &mut out);
    put(&dir, "compressed_frame", &out);

    // Below-threshold compressed-mode frame: uncompressedLen VarInt 0 | body.
    let mut inner = Vec::new();
    varint(0, &mut inner);
    inner.extend_from_slice(body);
    let mut f2 = Vec::new();
    varint(inner.len() as i32, &mut f2);
    f2.extend_from_slice(&inner);
    put(&dir, "below_threshold_frame", &f2);

    // Two frames in one segment, second compressed.
    let mut two = f.clone();
    let mut big2 = Vec::new();
    mc_protocol::encode_frame(0x02, &big[..300], Some(256), &mut big2);
    two.extend_from_slice(&big2);
    put(&dir, "two_frames", &two);

    // A truncated frame and pure noise.
    put(&dir, "truncated", &f[..f.len() - 1]);
    put(&dir, "noise", b"\xff\xff\xff\xff\x7f");
}

fn gen_play_serverbound(root: &Path) {
    let dir = root.join("play_serverbound");

    // Captured c2s frames from the wire test fixtures (leading VarInt = id).
    for name in [
        "c2s-play-minecraft_spectator_action",
        "c2s-play-minecraft_debug_subscription_request",
    ] {
        let hex = fs::read_to_string(format!("../crates/protocol/tests/fixtures/v776/{name}.hex")).unwrap();
        for (i, line) in hex.lines().enumerate() {
            if !line.trim().is_empty() {
                let bytes = hex_bytes(line);
                put(&dir, &format!("{name}_{i}"), &bytes);
            }
        }
    }

    // VarInt id + empty/garbage body for a spread of ids.
    for id in [0i32, 0x0B, 0x20, 0x29, 0x40, 68] {
        let mut v = Vec::new();
        varint(id, &mut v);
        v.extend_from_slice(&[0; 8]);
        put(&dir, &format!("id_{id}_zeros"), &v);
        let mut v2 = Vec::new();
        varint(id, &mut v2);
        put(&dir, &format!("id_{id}_empty"), &v2);
    }
}

fn gen_item_component(root: &Path) {
    let dir = root.join("item_component");

    // Real encode: a slot with an empty patch round-trips through
    // `Slot::encode_untrusted` → `decode_untrusted`.
    let slot = Slot(Some(ItemStack {
        item: Item(1),
        count: 64,
        patch: DataComponentPatch::default(),
    }));
    let mut enc = Vec::new();
    slot.encode_untrusted(&mut enc);
    put(&dir, "slot_empty_patch", &enc);

    // Empty slot (count 0) and raw patch bytes.
    let mut empty = Vec::new();
    varint(0, &mut empty);
    put(&dir, "empty_slot", &empty);
    let mut patch = Vec::new();
    varint(0, &mut patch);
    varint(0, &mut patch);
    put(&dir, "empty_patch", &patch);

    // Patch claiming one added component of a made-up id with junk payload.
    let mut p2 = Vec::new();
    varint(1, &mut p2);
    varint(3, &mut p2); // component id
    p2.extend_from_slice(&[0x08, b'f', b'o', b'o', 0, 0, 0, 0]);
    varint(0, &mut p2);
    put(&dir, "patch_junk_component", &p2);
}

fn gen_snbt_parse(root: &Path) {
    let dir = root.join("snbt_parse");
    for (name, s) in [
        ("empty_compound", "{}"),
        ("flat", "{a:1b,b:[2s,3s],c:\"text\",d:4.5f,e:[I;1,2,3]}"),
        ("nested", "{x:{y:{z:{deep:[{k:1},{k:2}]}}},list:[0b,1b]}"),
        ("bare_value", "42l"),
        ("array", "[1,2,3,4,5]"),
        ("quoted_key", "{\"sp ace\":true,\"uni\\u00e9\":0.25}"),
        ("list_mixed", "{Inv:[{Slot:0b,id:\"minecraft:stone\",Count:64b}]}"),
    ] {
        put(&dir, name, s.as_bytes());
    }
}

fn gen_nbt_network(root: &Path) {
    let dir = root.join("nbt_network");

    let mut c = Compound::new();
    c.insert("name", Tag::String("seed".to_string()));
    c.insert("ints", Tag::IntArray(vec![1, 2, 3, -1]));
    let mut inner = Compound::new();
    inner.insert("v", Tag::Double(0.5));
    inner.insert("flag", Tag::Byte(1));
    c.insert("nested", Tag::Compound(inner));
    let mut out = Vec::new();
    mc_nbt::write_network(&Tag::Compound(c), &mut out).unwrap();
    put(&dir, "compound", &out);

    // End tag, deep-ish nesting and truncations.
    put(&dir, "end_tag", &[0]);
    put(&dir, "truncated", &out[..out.len() / 2]);
    put(&dir, "bad_type", &[0x63, 0x00]);
}

fn gen_pre_play_decode(root: &Path) {
    let dir = root.join("pre_play_decode");

    let mut hs = Vec::new();
    varint(handshake::Intention::ID, &mut hs);
    handshake::Intention {
        protocol_version: mc_data::PROTOCOL_VERSION,
        host_name: "play.example.com".into(),
        port: 25565,
        intention: handshake::Intention::INTENT_LOGIN,
    }
    .encode(&mut hs);
    put(&dir, "handshake_login", &hs);

    let mut ping = Vec::new();
    varint(status::PingRequest::ID, &mut ping);
    status::PingRequest { time: 1_234_567 }.encode(&mut ping);
    put(&dir, "status_ping", &ping);

    let mut hello = Vec::new();
    varint(login::HelloRequest::ID, &mut hello);
    login::HelloRequest { name: "Steve".into(), profile_id: uuid::Uuid::nil() }.encode(&mut hello);
    put(&dir, "login_hello", &hello);

    let mut cfg_ka = Vec::new();
    varint(configuration::ServerboundKeepAlive::ID, &mut cfg_ka);
    configuration::ServerboundKeepAlive { id: 42 }.encode(&mut cfg_ka);
    put(&dir, "config_keepalive", &cfg_ka);

    put(&dir, "empty", &[]);
    put(&dir, "noise", b"\xff\xff\xff\xff\x0f\x80");
}

fn gen_velocity_forwarding(root: &Path) {
    let dir = root.join("velocity_forwarding");

    let mut data = Vec::new();
    varint(4, &mut data);
    mc_protocol::write_utf8(&mut data, "203.0.113.7:4000", 255);
    data.extend_from_slice(uuid::Uuid::from_u128(7).as_bytes());
    mc_protocol::write_utf8(&mut data, "Valid_Name", 32767);
    varint(1, &mut data);
    mc_protocol::write_utf8(&mut data, "textures", 32767);
    mc_protocol::write_utf8(&mut data, "e30=", 32767);
    false.encode(&mut data);
    put(&dir, "valid_v4_payload", &data);
    put(&dir, "truncated", &data[..data.len() / 2]);
    put(&dir, "empty", &[]);
}

fn gen_rcon_frame(root: &Path) {
    let dir = root.join("rcon_frame");

    let payload = b"list";
    let len = (4 + 4 + payload.len() + 2) as i32;
    let mut frame = Vec::new();
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(&1i32.to_le_bytes());
    frame.extend_from_slice(&2i32.to_le_bytes());
    frame.extend_from_slice(payload);
    frame.extend_from_slice(&[0, 0]);
    put(&dir, "valid_command", &frame);
    put(&dir, "too_short_len", &9i32.to_le_bytes());
    put(&dir, "too_long_len", &99_999i32.to_le_bytes());
    put(&dir, "negative_len", &(-1i32).to_le_bytes());
}
