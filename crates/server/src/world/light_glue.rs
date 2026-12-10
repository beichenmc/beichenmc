//! Light-engine → client plumbing: turns `LevelLightEngine`'s dirty light
//! sections into `ClientboundLightUpdatePacket`s for chunk viewers.
//!
//! Vanilla anchor: `LightChunkGetter.onLightUpdate` →
//! `ClientboundLightUpdatePacket` per chunk with per-layer BitSet filters
//! (ClientboundLightUpdatePacketData — filtered sections read
//! `getDataLayerData`; a present-but-empty layer rides the *empty* mask, a
//! populated one the data mask + 2048 bytes, an absent one neither bit).

use rustc_hash::FxHashMap;

use bytes::Bytes;
use mc_data::math::ChunkPos;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::{BitSet, Encode};
use mc_world::light::engine::{sec_x, sec_y, sec_z};
use mc_world::light::{LightData, LightLayer};

use crate::player::conn::ConnExt;

use crate::server::Server;
use crate::world::World;

/// Per-tick tail: run any pending light work, then send one
/// `light_update` per affected chunk to players tracking it. Encoded once
/// per chunk and shared (`Bytes`) across viewers.
pub fn flush_light_updates(server: &mut Server) {
    // The `lighting` feature gates the client packets only — the engine
    // drain must run on every profile because `set_block` now queues
    // light work instead of settling it inline (deferred, vanilla-style).
    let send_packets = server.core.features.contains(crate::features::Feature::Lighting);
    for li in 0..server.worlds.levels.len() {
        let lid = server.worlds.levels[li].id;
        let dirty = server.worlds.levels[li].world.tick_light();
        if dirty.is_empty() || !send_packets {
            continue;
        }
        // indexes (the level's range + 2 border rows: 26 overworld, 18
        // nether/end).
        let mut per_chunk: FxHashMap<ChunkPos, (u64, u64)> = FxHashMap::default();
        for d in dirty {
            let cp = ChunkPos::new(sec_x(d.node), sec_z(d.node));
            let Some(idx) = server.worlds.levels[li]
                .world
                .chunk(cp)
                .and_then(|lc| lc.chunk.light_index(sec_y(d.node)))
            else {
                continue;
            };
            let e = per_chunk.entry(cp).or_default();
            match d.layer {
                LightLayer::Sky => e.0 |= 1 << idx,
                LightLayer::Block => e.1 |= 1 << idx,
            }
        }
        for (cp, (sky_filter, block_filter)) in per_chunk {
            // Skip encoding 2 KiB light arrays if no player in this level tracks `cp`.
            if !server
                .players
                .players
                .values()
                .any(|p| p.level == lid && p.is_chunk_tracked(cp))
            {
                continue;
            }
            let Some(data) = light_update_data(&server.worlds.levels[li].world, cp, sky_filter, block_filter) else {
                continue;
            };

            let mut body = Vec::with_capacity(64 + data.sky_updates.len() * 2048 + data.block_updates.len() * 2048);
            wp::LightUpdate { x: cp.x, z: cp.z, data }.encode(&mut body);
            let bytes = Bytes::from(body);
            for p in server.players.players.values() {
                if p.level == lid && p.is_chunk_tracked(cp) {
                    p.conn.send_shared(wp::LightUpdate::ID, bytes.clone());
                }
            }
        }
    }
}

/// `ClientboundLightUpdatePacketData` constructor with section filters
/// (ClientboundLightUpdatePacketData) — `None` filter means
/// "all sections" (used for full-chunk resends); here we always filter.
/// `pub` so testkit can wire-check the masks (`light_engine` tests).
pub fn light_update_data(
    world: &World,
    cp: ChunkPos,
    sky_filter: u64,
    block_filter: u64,
) -> Option<wp::LightUpdateData> {
    let lc = world.chunk(cp)?;
    let (mut sky_mask, mut block_mask, mut empty_sky, mut empty_block) = (0u64, 0u64, 0u64, 0u64);
    let mut sky_updates = Vec::new();
    let mut block_updates = Vec::new();
    for i in 0..lc.chunk.light.len() {
        let light = lc.chunk.light_for(i);
        // `prepareSectionData` (`ClientboundLightUpdatePacketData`)
        // reads `getLayerListener(SKY)`, which is the dummy listener
        // (`LayerLightEventListener.DummyLightLayerEventListener`) in a level
        // whose dimension type has no sky light (`ChunkMap`): `data`
        // is always null there, so neither sky mask bit is ever set and no
        // sky bytes go out. The `has_sky_light` gate reproduces that even if
        // a `chunk.light` sky slot holds stale rows (a world written by an
        // older build, or rows queued before the engine learned the flag).
        if world.has_sky_light() && sky_filter & (1 << i) != 0 {
            match &light.sky {
                LightData::Absent => {}
                LightData::Empty => empty_sky |= 1 << i,
                layer => {
                    sky_mask |= 1 << i;
                    sky_updates.push(layer_bytes(layer));
                }
            }
        }
        if block_filter & (1 << i) != 0 {
            match &light.block {
                LightData::Absent => {}
                LightData::Empty => empty_block |= 1 << i,
                layer => {
                    block_mask |= 1 << i;
                    block_updates.push(layer_bytes(layer));
                }
            }
        }
    }
    Some(wp::LightUpdateData {
        sky_y_mask: mask_bitset(sky_mask),
        block_y_mask: mask_bitset(block_mask),
        empty_sky_y_mask: mask_bitset(empty_sky),
        empty_block_y_mask: mask_bitset(empty_block),
        sky_updates,
        block_updates,
    })
}

/// Every level's light sections (≤ 26) fit one `u64`; `BitSet.toLongArray`
/// drops the word when it's zero (`writeBitSet` writes `long[]` verbatim —
/// empty array).
fn mask_bitset(mask: u64) -> BitSet {
    BitSet(if mask == 0 { Vec::new() } else { vec![mask] })
}

/// `data.copy().getData()` — the 2048-byte wire form of a present layer
/// (`Data` bytes verbatim, `Filled(v)` → repeated packed nibble pair).
fn layer_bytes(layer: &LightData) -> Vec<u8> {
    let mut v = Vec::with_capacity(mc_world::light::LAYER_BYTES);
    layer.write_bytes(&mut v);
    v
}
