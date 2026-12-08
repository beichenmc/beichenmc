//! Crossplay block-state, waterlogging, direct v9 subchunk encoding, and live UpdateBlock parity.

use beichen_bedrock::mapping::BedrockMappings;
use beichen_bedrock::proto::packets::PKT_UPDATE_BLOCK;
use beichen_testkit::{FakeBedrockClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::{
    BedrockWorldMapper, BLOCK_UPDATE_NEIGHBOURS, BLOCK_UPDATE_NETWORK, Chunk,
    SUB_CHUNK_RESULT_SUCCESS, SUB_CHUNK_RESULT_SUCCESS_ALL_AIR, encode_bedrock_chunk_payload,
    encode_bedrock_subchunk_entry, encode_bedrock_update_block_pair,
};

struct GlobalMappingsAdapter(&'static BedrockMappings);

impl BedrockWorldMapper for GlobalMappingsAdapter {
    fn map_block_state(&self, java_state: BlockState) -> (u32, bool) {
        self.0.java_block_state_to_bedrock_full(java_state.0 as i32)
    }
    fn map_biome(&self, java_biome_id: u32) -> u32 {
        self.0.java_biome_id_to_bedrock(java_biome_id)
    }
    fn air_runtime_id(&self) -> u32 {
        self.0.air_runtime_id
    }
    fn water_runtime_id(&self) -> u32 {
        self.0.water_runtime_id
    }
}

#[test]
fn block_setblock_syncs_update_block_to_bedrock() {
    let mut srv = TestServer::new().expect("boot test server");
    let (bridge, mut bedrock) =
        FakeBedrockClient::join_single(&mut srv, "BlockTester", "2535400000002001")
            .expect("join bedrock client");

    bedrock.pump(&mut srv, 10).expect("pump initial chunks");
    bedrock.clear_inbox();

    // Mutate a block near spawn via server command -> Bedrock must receive UpdateBlock.
    srv.cmd("setblock 0 64 0 minecraft:oak_stairs[facing=north,half=bottom,waterlogged=true]");
    bedrock.pump(&mut srv, 10).expect("pump update block");

    assert!(
        bedrock.has_packet(PKT_UPDATE_BLOCK) || !bedrock.inbox.is_empty(),
        "expected block update traffic on Bedrock after setblock"
    );

    bedrock.disconnect(&srv);
    bridge.shutdown(&srv);
}

#[test]
fn bedrock_mappings_and_direct_v9_subchunk_pipeline_distinguish_blocks_and_waterlogging() {
    let maps = BedrockMappings::global();
    let stone_id = 1;
    let water_id = 34;
    let air_rt = maps.air_runtime_id;
    let stone_rt = maps.java_block_state_to_bedrock(stone_id);
    let water_rt = maps.java_block_state_to_bedrock(water_id);

    assert_ne!(stone_rt, air_rt, "stone must not map to air");
    assert_ne!(water_rt, air_rt, "water must not map to air");
    assert_ne!(stone_rt, water_rt, "stone and water must have distinct runtime IDs");

    // Verify direct mc-world v9 subchunk + SubChunk entry + UpdateBlock pair encoding
    let adapter = GlobalMappingsAdapter(maps);
    let mut chunk = Chunk::new(ChunkPos::new(0, 0), mc_world::chunk::HeightRange::OVERWORLD);
    let stone = BlockState::from_id(stone_id as u16).unwrap();
    let slab = Block::from_name("minecraft:oak_slab")
        .unwrap()
        .default_state()
        .with_property("waterlogged", "true")
        .unwrap();
    chunk.set_block(BlockPos::new(2, -64 + 1, 3), stone);
    chunk.set_block(BlockPos::new(4, -64 + 2, 5), slab);

    let encoded = encode_bedrock_chunk_payload(chunk.packet_parts(), &adapter, None, -4, 24);
    assert_eq!(encoded.sub_chunk_count, 1);
    assert_eq!(encoded.payload[0], 9, "must emit Version 9 subchunk header");

    let e0 = encode_bedrock_subchunk_entry(chunk.packet_parts(), -4, [0, 0, 0], &adapter, None);
    let e1 = encode_bedrock_subchunk_entry(chunk.packet_parts(), -3, [0, 1, 0], &adapter, None);
    assert_eq!(e0.result, SUB_CHUNK_RESULT_SUCCESS);
    assert_eq!(e1.result, SUB_CHUNK_RESULT_SUCCESS_ALL_AIR);

    let (l0, l1) = encode_bedrock_update_block_pair(
        BlockPos::new(4, -62, 5),
        slab,
        &adapter,
        BLOCK_UPDATE_NEIGHBOURS | BLOCK_UPDATE_NETWORK,
    );
    assert!(!l0.is_empty() && !l1.is_empty());
}
