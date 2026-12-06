//! Release microbenchmark for `beichen-via` bidirectional packet translation (1.21.4 <-> 26.3).
//!
//! Run: `cargo run --release -p beichen-via --example bench_via`

use std::hint::black_box;
use std::time::Instant;

use beichen_via::wire::{write_byte_array, write_nbt, write_str, write_varint};
use beichen_via::{
    Phase, PlayClientbound, PlayServerbound, ProtocolVersion, ViaMappings, ViaSession,
};
use mc_nbt::Tag;
use mc_protocol::Encode;

fn bench(name: &str, iters: usize, mut f: impl FnMut()) {
    // Warmup
    for _ in 0..(iters / 10).max(100) {
        f();
    }
    let t0 = Instant::now();
    for _ in 0..iters {
        f();
    }
    let dt = t0.elapsed();
    let ns_per_op = dt.as_nanos() as f64 / iters as f64;
    let ops_per_sec = iters as f64 / dt.as_secs_f64();
    println!(
        "{name:<48} {:>9.1} ns/pkt  ({:>10.0} pkts/s)",
        ns_per_op, ops_per_sec
    );
}

fn make_realistic_263_chunk() -> Vec<u8> {
    let mut b = Vec::with_capacity(4096);
    12i32.encode(&mut b); // chunk X
    (-7i32).encode(&mut b); // chunk Z
    // 2 heightmaps (WORLD_SURFACE=4, MOTION_BLOCKING=5)
    write_varint(&mut b, 2);
    for ty in [4, 5] {
        write_varint(&mut b, ty);
        write_varint(&mut b, 37);
        for i in 0..37 {
            (0x0123_4567_89ab_cdefu64.wrapping_add(i) as i64).encode(&mut b);
        }
    }
    // 24 sections: 8 air + 8 realistic indirect-paletted terrain + 8 air
    let mut sections = Vec::with_capacity(3200);
    for s in 0..24 {
        if (4..12).contains(&s) {
            4096i16.encode(&mut sections); // non_empty
            128i16.encode(&mut sections); // fluid_count (26.1+)
            // Indirect block palette: bpe=4, palette=[1(stone), 9(grass_block), 10(dirt), 86(water)]
            sections.push(4);
            write_varint(&mut sections, 4);
            write_varint(&mut sections, 1);
            write_varint(&mut sections, 9);
            write_varint(&mut sections, 10);
            write_varint(&mut sections, 86);
            // 4096 entries @ 4 bpe -> 16 per u64 -> 256 u64s
            for j in 0..256u64 {
                (0x0123_0123_0123_0123u64 ^ j).encode(&mut sections);
            }
            // Single-valued biome
            sections.push(0);
            write_varint(&mut sections, 1);
        } else {
            0i16.encode(&mut sections);
            0i16.encode(&mut sections);
            sections.push(0);
            write_varint(&mut sections, 0);
            sections.push(0);
            write_varint(&mut sections, 1);
        }
    }
    write_byte_array(&mut b, &sections);
    write_varint(&mut b, 0); // 0 block entities
    // Light masks (26.3 byte arrays)
    write_byte_array(&mut b, &[0xff, 0xff, 0x03]);
    write_byte_array(&mut b, &[0x00]);
    write_byte_array(&mut b, &[0x00]);
    write_byte_array(&mut b, &[0xff, 0xff, 0x03]);
    write_varint(&mut b, 0);
    write_varint(&mut b, 0);
    b
}

fn make_263_player_metadata() -> Vec<u8> {
    let mut b = Vec::with_capacity(64);
    write_varint(&mut b, 42); // entity_id
    // Index 0 (byte): shared flags
    b.push(0);
    write_varint(&mut b, 0);
    b.push(0x02);
    // Index 15 (humanoid_arm varint in 26.3 -> index 18 byte in 1.21.4)
    b.push(15);
    write_varint(&mut b, 34); // humanoid_arm in 26.3
    write_varint(&mut b, 1);
    // Index 16 (byte skin parts -> index 17 in 1.21.4)
    b.push(16);
    write_varint(&mut b, 0);
    b.push(0x7f);
    // Index 17 (float absorption -> index 15 in 1.21.4)
    b.push(17);
    write_varint(&mut b, 3);
    4.0f32.encode(&mut b);
    b.push(0xff);
    b
}

fn make_263_team_add() -> Vec<u8> {
    let mut b = Vec::with_capacity(128);
    write_str(&mut b, "uhc_red");
    0i8.encode(&mut b); // mode = ADD
    write_nbt(&mut b, &Tag::String("Red Team".into()));
    write_nbt(&mut b, &Tag::String("[RED] ".into()));
    write_nbt(&mut b, &Tag::String("".into()));
    write_varint(&mut b, 0); // nametag visibility
    write_varint(&mut b, 0); // collision rule
    true.encode(&mut b); // has color (26.2+)
    write_varint(&mut b, 12); // red
    1u8.encode(&mut b); // flags
    write_varint(&mut b, 2);
    write_str(&mut b, "PlayerOne");
    write_str(&mut b, "PlayerTwo");
    b
}

fn make_263_move_entity_pos_rot() -> Vec<u8> {
    let mut b = Vec::with_capacity(32);
    write_varint(&mut b, 123);
    write_varint(&mut b, 1); // on_ground=true, steps=0
    // VecDelta: 3 i16s (or compact packed) — actually 26.3 MoveEntityPosRot uses i16 dx,dy,dz!
    120i16.encode(&mut b);
    0i16.encode(&mut b);
    (-64i16).encode(&mut b);
    42u8.encode(&mut b);
    10u8.encode(&mut b);
    b
}

fn make_263_block_update() -> Vec<u8> {
    let mut b = Vec::with_capacity(16);
    ((100i64 & 0x3FF_FFFF) << 38 | (200i64 & 0x3FF_FFFF) << 12 | 64i64).encode(&mut b);
    write_varint(&mut b, 9); // grass_block
    b
}

fn main() {
    let t_load = Instant::now();
    let maps = ViaMappings::global();
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
    println!(
        "ViaMappings::global() cold load: {:.2} ms (9 protocols: 769..=777)\n",
        load_ms
    );

    let mut via_back = ViaSession::new(ProtocolVersion::V1_21_4, ProtocolVersion::V26_3);
    via_back.play.current_sections = 24;
    via_back.play.entity_types.insert(42, "minecraft:player".to_owned());

    let chunk_263 = make_realistic_263_chunk();
    let chunk_id_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::LevelChunkWithLight).unwrap();
    let chunk_1214 = via_back
        .translate_clientbound(Phase::Play, chunk_id_263, &chunk_263)
        .unwrap()
        .pop()
        .unwrap()
        .1;
    let chunk_id_1214 = maps.play_s2c(ProtocolVersion::V1_21_4, PlayClientbound::LevelChunkWithLight).unwrap();

    let mut via_fwd = ViaSession::new(ProtocolVersion::V26_3, ProtocolVersion::V1_21_4);
    via_fwd.play.current_sections = 24;

    println!("Chunk payload size: 26.3={} B -> 1.21.4={} B\n", chunk_263.len(), chunk_1214.len());

    bench("LevelChunkWithLight (24-sec) 26.3 -> 1.21.4", 20_000, || {
        let out = via_back
            .translate_clientbound(Phase::Play, chunk_id_263, black_box(&chunk_263))
            .unwrap();
        black_box(out);
    });

    bench("LevelChunkWithLight (24-sec) 1.21.4 -> 26.3", 20_000, || {
        let out = via_fwd
            .translate_clientbound(Phase::Play, chunk_id_1214, black_box(&chunk_1214))
            .unwrap();
        black_box(out);
    });

    let meta_263 = make_263_player_metadata();
    let meta_id_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::SetEntityData).unwrap();
    bench("SetEntityData (Player/Avatar) 26.3 -> 1.21.4", 200_000, || {
        let out = via_back
            .translate_clientbound(Phase::Play, meta_id_263, black_box(&meta_263))
            .unwrap();
        black_box(out);
    });

    let team_263 = make_263_team_add();
    let team_id_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::SetPlayerTeam).unwrap();
    bench("SetPlayerTeam (ADD) 26.3 -> 1.21.4", 200_000, || {
        let out = via_back
            .translate_clientbound(Phase::Play, team_id_263, black_box(&team_263))
            .unwrap();
        black_box(out);
    });

    let move_263 = make_263_move_entity_pos_rot();
    let move_id_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::MoveEntityPosRot).unwrap();
    bench("MoveEntityPosRot 26.3 -> 1.21.4", 500_000, || {
        let out = via_back
            .translate_clientbound(Phase::Play, move_id_263, black_box(&move_263))
            .unwrap();
        black_box(out);
    });

    let blk_263 = make_263_block_update();
    let blk_id_263 = maps.play_s2c(ProtocolVersion::V26_3, PlayClientbound::BlockUpdate).unwrap();
    bench("BlockUpdate (state remap) 26.3 -> 1.21.4", 500_000, || {
        let out = via_back
            .translate_clientbound(Phase::Play, blk_id_263, black_box(&blk_263))
            .unwrap();
        black_box(out);
    });

    let act_id_1214 = maps.play_c2s(ProtocolVersion::V1_21_4, PlayServerbound::PlayerAction).unwrap();
    let mut act_body = Vec::new();
    write_varint(&mut act_body, 2); // STOP_DESTROY_BLOCK -> shifts to 3 in 26.3
    0i64.encode(&mut act_body);
    1u8.encode(&mut act_body);
    write_varint(&mut act_body, 7);
    bench("ServerboundPlayerAction 1.21.4 -> 26.3", 500_000, || {
        let out = via_back
            .translate_serverbound(Phase::Play, act_id_1214, black_box(&act_body))
            .unwrap();
        black_box(out);
    });
}
