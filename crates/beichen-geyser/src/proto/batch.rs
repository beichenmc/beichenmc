//! Bedrock `0xFE` Game-Packet Batch framing with Zlib (raw deflate), Snappy, or uncompressed payloads.
//!
//! Wire layout:
//! - Before `NetworkSettings` is negotiated (only for `RequestNetworkSettings` & `NetworkSettings`):
//!   `[0xFE][VarUInt32 len][VarUInt32 pkt_header][pkt_body]...` (no compression-id byte!)
//! - After `NetworkSettings` is negotiated:
//!   `[0xFE][compression_id: u8][compressed_or_raw_stream]`
//!   where `compression_id` is:
//!   - `0x00`: Raw Deflate (RFC 1951, no zlib header/trailer)
//!   - `0x01`: Raw Snappy block compression
//!   - `0xFF`: Uncompressed
//!
//! Inside the decompressed stream, each sub-packet is:
//!   `[VarUInt32 byte_len][VarUInt32 header_varint][body_bytes]`
//! where `header_varint` packs:
//!   - bits `0..10`  (`& 0x3FF`): packet ID
//!   - bits `10..12`: sender sub-client ID
//!   - bits `12..14`: target sub-client ID

use std::io::{Read, Write};

use anyhow::{bail, Result};
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;

use crate::config::CompressionAlgo;
use crate::proto::io::{BedrockReader, BedrockWriter};

pub const GAME_PACKET_ID: u8 = 0xFE;
const MAX_DECOMPRESSED_BATCH: usize = 16 * 1024 * 1024;
const MAX_SUBPACKETS_PER_BATCH: usize = 4096;

/// One decoded sub-packet from a Bedrock batch frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawBedrockPacket {
    pub id: u32,
    pub sender_sub_client: u8,
    pub target_sub_client: u8,
    pub body: Vec<u8>,
}

impl RawBedrockPacket {
    pub fn new(id: u32, body: Vec<u8>) -> Self {
        Self {
            id,
            sender_sub_client: 0,
            target_sub_client: 0,
            body,
        }
    }
}

/// Encode one or more Bedrock packets into a `0xFE` batch datagram.
///
/// If `compression_enabled` is `false` (pre-`NetworkSettings`), omits the compression-id byte.
pub fn encode_batch(
    packets: &[RawBedrockPacket],
    compression_enabled: bool,
    algo: CompressionAlgo,
    threshold: u16,
) -> Result<Vec<u8>> {
    let mut inner = BedrockWriter::with_capacity(256);
    for pkt in packets {
        let header = (pkt.id & 0x3FF)
            | (u32::from(pkt.sender_sub_client & 0x03) << 10)
            | (u32::from(pkt.target_sub_client & 0x03) << 12);
        let mut sub = BedrockWriter::with_capacity(5 + pkt.body.len());
        sub.write_var_u32(header);
        sub.write_raw(&pkt.body);
        inner.write_bytes(sub.as_slice());
    }
    let raw = inner.into_bytes();

    if !compression_enabled {
        let mut out = Vec::with_capacity(1 + raw.len());
        out.push(GAME_PACKET_ID);
        out.extend_from_slice(&raw);
        return Ok(out);
    }

    let chosen = if algo == CompressionAlgo::None || raw.len() < usize::from(threshold) {
        CompressionAlgo::None
    } else {
        algo
    };

    let mut out = Vec::with_capacity(2 + raw.len());
    out.push(GAME_PACKET_ID);
    out.push(chosen.batch_header_byte());

    match chosen {
        CompressionAlgo::None => out.extend_from_slice(&raw),
        CompressionAlgo::Zlib => {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(&raw)?;
            let compressed = enc.finish()?;
            out.extend_from_slice(&compressed);
        }
        CompressionAlgo::Snappy => {
            let mut enc = snap::raw::Encoder::new();
            let compressed = enc.compress_vec(&raw)?;
            out.extend_from_slice(&compressed);
        }
    }
    Ok(out)
}

/// Decode a `0xFE` Bedrock batch frame into its constituent sub-packets.
pub fn decode_batch(frame: &[u8], compression_enabled: bool) -> Result<Vec<RawBedrockPacket>> {
    if frame.is_empty() || frame[0] != GAME_PACKET_ID {
        bail!("not a Bedrock 0xFE batch packet");
    }
    let payload = &frame[1..];

    let decompressed: Vec<u8> = if !compression_enabled {
        if payload.len() > MAX_DECOMPRESSED_BATCH {
            bail!("uncompressed Bedrock batch exceeds limit");
        }
        payload.to_vec()
    } else {
        if payload.is_empty() {
            bail!("empty compressed Bedrock batch");
        }
        let algo = CompressionAlgo::from_batch_header(payload[0])
            .ok_or_else(|| anyhow::anyhow!("unknown Bedrock compression id 0x{:02X}", payload[0]))?;
        let body = &payload[1..];
        match algo {
            CompressionAlgo::None => {
                if body.len() > MAX_DECOMPRESSED_BATCH {
                    bail!("uncompressed Bedrock batch exceeds limit");
                }
                body.to_vec()
            }
            CompressionAlgo::Zlib => {
                let mut dec = DeflateDecoder::new(body);
                let mut buf = Vec::new();
                dec.by_ref()
                    .take((MAX_DECOMPRESSED_BATCH + 1) as u64)
                    .read_to_end(&mut buf)?;
                if buf.len() > MAX_DECOMPRESSED_BATCH {
                    bail!("decompressed Bedrock batch exceeds limit");
                }
                buf
            }
            CompressionAlgo::Snappy => {
                // Validate declared uncompressed length BEFORE allocating so a 5-byte
                // crafted Snappy header cannot trigger a multi-GiB allocation OOM.
                let declared = snap::raw::decompress_len(body)?;
                if declared > MAX_DECOMPRESSED_BATCH {
                    bail!(
                        "decompressed Snappy batch declared length {declared} exceeds limit {MAX_DECOMPRESSED_BATCH}"
                    );
                }
                let mut buf = vec![0u8; declared];
                let mut dec = snap::raw::Decoder::new();
                let actual = dec.decompress(body, &mut buf)?;
                buf.truncate(actual);
                buf
            }
        }
    };

    let mut r = BedrockReader::new(&decompressed);
    let mut out = Vec::new();
    while r.remaining() > 0 {
        if out.len() >= MAX_SUBPACKETS_PER_BATCH {
            bail!("too many sub-packets in Bedrock batch");
        }
        let sub_bytes = r.read_bytes(MAX_DECOMPRESSED_BATCH)?;
        let mut sr = BedrockReader::new(sub_bytes);
        let header = sr.read_var_u32()?;
        let id = header & 0x3FF;
        let sender_sub_client = ((header >> 10) & 0x03) as u8;
        let target_sub_client = ((header >> 12) & 0x03) as u8;
        out.push(RawBedrockPacket {
            id,
            sender_sub_client,
            target_sub_client,
            body: sr.rest().to_vec(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_snappy_declared_length_bomb_without_oom() {
        // Minimal 5-byte Snappy length bomb (~2 GiB declared)
        let bomb1 = [0xFE, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0x07];
        assert!(decode_batch(&bomb1, true).is_err());

        // Exact libFuzzer reproducer (2.95 GiB declared)
        let bomb2: [u8; 30] = [
            254, 1, 255, 255, 255, 255, 10, 0, 8, 0, 0, 0, 0, 4, 110, 97, 109, 101, 0, 45, 93, 110,
            9, 9, 101, 114, 9, 99, 9, 254,
        ];
        assert!(decode_batch(&bomb2, true).is_err());
    }
}
