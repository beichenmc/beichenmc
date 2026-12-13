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
use mc_protocol::BitSet;
use mc_world::light::engine::{sec_x, sec_y, sec_z};
use mc_world::light::{LightData, LightLayer, SectionLight};

use crate::player::conn::ConnExt;

use crate::server::Server;
use crate::world::World;

#[cfg(feature = "fleet-profile")]
mod light_stats {
    use std::sync::atomic::{AtomicU64, Ordering};

    static DIRTY_SECTIONS: AtomicU64 = AtomicU64::new(0);
    static DIRTY_CHUNKS: AtomicU64 = AtomicU64::new(0);
    static CHUNKS_WITH_VIEWERS: AtomicU64 = AtomicU64::new(0);
    static PACKETS_SENT: AtomicU64 = AtomicU64::new(0);

    #[inline]
    pub fn record_dirty(sections: u64, chunks: u64) {
        DIRTY_SECTIONS.fetch_add(sections, Ordering::Relaxed);
        DIRTY_CHUNKS.fetch_add(chunks, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_sent(viewers: u64) {
        CHUNKS_WITH_VIEWERS.fetch_add(1, Ordering::Relaxed);
        PACKETS_SENT.fetch_add(viewers, Ordering::Relaxed);
    }

    pub fn take() -> [u64; 4] {
        [
            DIRTY_SECTIONS.swap(0, Ordering::Relaxed),
            DIRTY_CHUNKS.swap(0, Ordering::Relaxed),
            CHUNKS_WITH_VIEWERS.swap(0, Ordering::Relaxed),
            PACKETS_SENT.swap(0, Ordering::Relaxed),
        ]
    }
}

/// Drain opt-in `fleet-profile` light flush counters:
/// `[dirty_sections, dirty_chunks, chunks_with_viewers, packets_sent]`.
#[cfg(feature = "fleet-profile")]
pub fn take_light_stats() -> [u64; 4] {
    light_stats::take()
}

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
        #[cfg(feature = "fleet-profile")]
        let dirty_section_count = dirty.len() as u64;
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
        #[cfg(feature = "fleet-profile")]
        light_stats::record_dirty(dirty_section_count, per_chunk.len() as u64);
        for (cp, (sky_filter, block_filter)) in per_chunk {
            // Resume the same iterator after the first hit. Nothing is built
            // for untracked chunks, and we need no viewer or recipient lists.
            let mut recipients = server.players.players.values()
                .filter(|p| p.level == lid && p.is_chunk_tracked(cp));
            let Some(first) = recipients.next() else { continue };
            let world = &server.worlds.levels[li].world;
            let Some(lc) = world.chunk(cp) else { continue };
            let mut body = Vec::new();
            let sky = if world.has_sky_light() { sky_filter } else { 0 };
            mc_world::packet::encode_light_update(&mut body, cp, &lc.chunk.light, sky, block_filter);
            let bytes = Bytes::from(body);
            #[cfg(feature = "fleet-profile")]
            let mut sent_viewers = 0u64;
            for p in std::iter::once(first).chain(recipients) {
                p.conn.send_shared(wp::LightUpdate::ID, bytes.clone());
                #[cfg(feature = "fleet-profile")]
                {
                    sent_viewers += 1;
                }
            }
            #[cfg(feature = "fleet-profile")]
            light_stats::record_sent(sent_viewers);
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
    Some(owned_light_data(&lc.chunk.light, world.has_sky_light(), sky_filter, block_filter))
}

fn owned_light_data(
    sections: &[SectionLight],
    has_sky_light: bool,
    sky_filter: u64,
    block_filter: u64,
) -> wp::LightUpdateData {
    let (mut sky_mask, mut block_mask, mut empty_sky, mut empty_block) = (0u64, 0u64, 0u64, 0u64);
    let mut sky_updates = Vec::new();
    let mut block_updates = Vec::new();
    for (i, light) in sections.iter().enumerate() {
        // `prepareSectionData` (`ClientboundLightUpdatePacketData`)
        // reads `getLayerListener(SKY)`, which is the dummy listener
        // (`LayerLightEventListener.DummyLightLayerEventListener`) in a level
        // whose dimension type has no sky light (`ChunkMap`): `data`
        // is always null there, so neither sky mask bit is ever set and no
        // sky bytes go out. The `has_sky_light` gate reproduces that even if
        // a `chunk.light` sky slot holds stale rows (a world written by an
        // older build, or rows queued before the engine learned the flag).
        if has_sky_light && sky_filter & (1 << i) != 0 {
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
    wp::LightUpdateData {
        sky_y_mask: mask_bitset(sky_mask),
        block_y_mask: mask_bitset(block_mask),
        empty_sky_y_mask: mask_bitset(empty_sky),
        empty_block_y_mask: mask_bitset(empty_block),
        sky_updates,
        block_updates,
    }
}

/// Every level's light sections (≤ 26) fit one `u64`.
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

#[cfg(test)]
mod tests {
    use super::*;
    use mc_protocol::Encode;

    fn data_layer(seed: u8) -> LightData {
        LightData::from_bytes(Box::new(core::array::from_fn(|i| seed.wrapping_add(i as u8))))
    }

    /// The owned protocol encoder is the wire oracle, including BitSet trimming.
    fn reference_encode(
        cp: ChunkPos,
        has_sky_light: bool,
        sections: &[SectionLight],
        sky_filter: u64,
        block_filter: u64,
    ) -> Vec<u8> {
        let data = owned_light_data(sections, has_sky_light, sky_filter, block_filter);
        let mut body = Vec::new();
        wp::LightUpdate { x: cp.x, z: cp.z, data }.encode(&mut body);
        body
    }

    fn direct_encode(
        cp: ChunkPos,
        has_sky_light: bool,
        sections: &[SectionLight],
        sky_filter: u64,
        block_filter: u64,
    ) -> Vec<u8> {
        let mut body = Vec::new();
        let sky = if has_sky_light { sky_filter } else { 0 };
        mc_world::packet::encode_light_update(&mut body, cp, sections, sky, block_filter);
        body
    }

    #[test]
    fn direct_encoding_matches_owned_path_byte_for_byte() {
        // Every layer state, interleaved across sections so sky/block
        // ordering and the empty-vs-present mask split are exercised.
        let mut mixed = vec![SectionLight::default(); 10];
        mixed[0].sky = data_layer(0x11);
        mixed[0].block = LightData::Empty;
        mixed[1].sky = LightData::Empty;
        mixed[1].block = LightData::Filled(3);
        mixed[2].block = LightData::DataZero;
        mixed[3].sky = LightData::Filled(15);
        mixed[8].sky = LightData::DataZero;
        mixed[8].block = LightData::Filled(9);
        mixed[9].sky = data_layer(0x77);
        mixed[9].block = data_layer(0x42);
        let cp = ChunkPos::new(-3, 17);
        let filters: [(bool, u64, u64); 5] = [
            (true, u64::MAX, u64::MAX),
            // Filters drop present and empty layers alike (sky 0/8 kept,
            // the absent 2 and the unfiltered 1/3/9 ride neither mask).
            (true, (1 << 0) | (1 << 2) | (1 << 8), (1 << 1) | (1 << 2) | (1 << 9)),
            // No-sky world: no sky mask bit, empty bit, or bytes at all.
            (false, u64::MAX, u64::MAX),
            (true, 0, 0),
            (false, u64::MAX, 0),
        ];
        for (has_sky, sky_filter, block_filter) in filters {
            assert_eq!(
                direct_encode(cp, has_sky, &mixed, sky_filter, block_filter),
                reference_encode(cp, has_sky, &mixed, sky_filter, block_filter),
                "has_sky={has_sky} sky_filter={sky_filter:#x} block_filter={block_filter:#x}",
            );
        }

        // Mask-byte trimming at the edges: bit 7 (1 byte), bit 8 (2
        // bytes) and bit 25 (4 bytes) in the same packet.
        let mut tall = vec![SectionLight::default(); 26];
        tall[25].sky = LightData::Filled(15);
        tall[25].block = LightData::Empty;
        tall[9].sky = LightData::Empty;
        tall[9].block = data_layer(0x5a);
        tall[7].block = LightData::Filled(1);
        tall[8].sky = data_layer(0x33);
        for (sky_filter, block_filter) in [(u64::MAX, u64::MAX), (1 << 25, 1 << 9)] {
            assert_eq!(
                direct_encode(cp, true, &tall, sky_filter, block_filter),
                reference_encode(cp, true, &tall, sky_filter, block_filter),
                "sky_filter={sky_filter:#x} block_filter={block_filter:#x}",
            );
        }

        // All-absent sections: four zero-length masks, zero counts.
        let absent = vec![SectionLight::default(); 3];
        for has_sky in [true, false] {
            assert_eq!(
                direct_encode(cp, has_sky, &absent, u64::MAX, u64::MAX),
                reference_encode(cp, has_sky, &absent, u64::MAX, u64::MAX),
            );
        }

        // Negative VarInt chunk coords, zero filters, and stale Filled(15) sky rows in no-sky dimension.
        let neg_cp = ChunkPos::new(-1000, -1);
        let mut stale_sky = vec![SectionLight::default(); 18];
        stale_sky[0].sky = LightData::Filled(15);
        stale_sky[17].sky = LightData::Filled(15);
        stale_sky[5].block = LightData::DataZero;
        for (has_sky, sky_f, blk_f) in [
            (false, u64::MAX, u64::MAX),
            (false, u64::MAX, 0),
            (true, 0, 0),
        ] {
            assert_eq!(
                direct_encode(neg_cp, has_sky, &stale_sky, sky_f, blk_f),
                reference_encode(neg_cp, has_sky, &stale_sky, sky_f, blk_f),
                "neg_cp has_sky={has_sky} sky_f={sky_f:#x} blk_f={blk_f:#x}",
            );
        }
    }
}
