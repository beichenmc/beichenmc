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

use std::cell::RefCell;

use anyhow::{bail, Result};
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

use crate::config::CompressionAlgo;
use crate::crypto::BedrockCipher;
use crate::proto::io::BedrockReader;

pub const GAME_PACKET_ID: u8 = 0xFE;
const MAX_DECOMPRESSED_BATCH: usize = 16 * 1024 * 1024;
const MAX_SUBPACKETS_PER_BATCH: usize = 4096;
const TLS_SCRATCH_CAP_LIMIT: usize = 131_072;

struct BatchCodecTls {
    raw_deflate: Compress,
    raw_inflate: Decompress,
    snappy_enc: snap::raw::Encoder,
    snappy_dec: snap::raw::Decoder,
    inner_buf: Vec<u8>,
    comp_buf: Vec<u8>,
}

impl BatchCodecTls {
    fn new() -> Self {
        Self {
            raw_deflate: Compress::new(Compression::fast(), false),
            raw_inflate: Decompress::new(false),
            snappy_enc: snap::raw::Encoder::new(),
            snappy_dec: snap::raw::Decoder::new(),
            inner_buf: Vec::with_capacity(4096),
            comp_buf: Vec::with_capacity(4096),
        }
    }

    #[inline]
    fn trim_scratch(&mut self) {
        if self.inner_buf.capacity() > TLS_SCRATCH_CAP_LIMIT {
            self.inner_buf = Vec::with_capacity(4096);
        }
        if self.comp_buf.capacity() > TLS_SCRATCH_CAP_LIMIT {
            self.comp_buf = Vec::with_capacity(4096);
        }
    }
}

thread_local! {
    /// Reused per-worker-thread Bedrock batch compression contexts (raw deflate
    /// + Snappy + scratch buffers) — avoids allocating ~310 KiB of zlib state
    /// and fresh Snappy hash tables on every Bedrock `0xFE` batch.
    static BATCH_TLS: RefCell<BatchCodecTls> = RefCell::new(BatchCodecTls::new());
}

#[inline]
fn encode_var_u32_stack(mut v: u32, buf: &mut [u8; 5]) -> usize {
    let mut i = 0;
    loop {
        if (v & !0x7F) == 0 {
            buf[i] = v as u8;
            return i + 1;
        }
        buf[i] = ((v & 0x7F) | 0x80) as u8;
        v >>= 7;
        i += 1;
    }
}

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
    encode_batch_with_cipher(packets, compression_enabled, algo, threshold, None)
}

/// Encode one or more Bedrock packets into a `0xFE` batch datagram, applying AES-256-CTR
/// encryption + 8-byte SHA-256 checksum when `cipher` is `Some` (bypassed on NetherNet DTLS).
pub fn encode_batch_with_cipher(
    packets: &[RawBedrockPacket],
    compression_enabled: bool,
    algo: CompressionAlgo,
    threshold: u16,
    cipher: Option<&mut BedrockCipher>,
) -> Result<Vec<u8>> {
    BATCH_TLS.with(|cell| {
        let mut tls = cell.borrow_mut();
        tls.inner_buf.clear();
        for pkt in packets {
            let header = (pkt.id & 0x3FF)
                | (u32::from(pkt.sender_sub_client & 0x03) << 10)
                | (u32::from(pkt.target_sub_client & 0x03) << 12);
            let mut hdr_buf = [0u8; 5];
            let hdr_len = encode_var_u32_stack(header, &mut hdr_buf);
            let sub_len = hdr_len + pkt.body.len();
            let mut len_buf = [0u8; 5];
            let len_len = encode_var_u32_stack(sub_len as u32, &mut len_buf);
            tls.inner_buf.reserve(len_len + sub_len);
            tls.inner_buf.extend_from_slice(&len_buf[..len_len]);
            tls.inner_buf.extend_from_slice(&hdr_buf[..hdr_len]);
            tls.inner_buf.extend_from_slice(&pkt.body);
        }

        let result: Result<Vec<u8>> = if !compression_enabled {
            let out = match cipher {
                Some(c) => {
                    let wire = c.encrypt_payload(&tls.inner_buf);
                    let mut out = Vec::with_capacity(1 + wire.len());
                    out.push(GAME_PACKET_ID);
                    out.extend_from_slice(&wire);
                    out
                }
                None => {
                    let mut out = Vec::with_capacity(1 + tls.inner_buf.len());
                    out.push(GAME_PACKET_ID);
                    out.extend_from_slice(&tls.inner_buf);
                    out
                }
            };
            Ok(out)
        } else {
            let chosen = if algo == CompressionAlgo::None || tls.inner_buf.len() < usize::from(threshold) {
                CompressionAlgo::None
            } else {
                algo
            };
            match chosen {
                CompressionAlgo::None => match cipher {
                    Some(c) => {
                        let BatchCodecTls {
                            inner_buf,
                            comp_buf,
                            ..
                        } = &mut *tls;
                        comp_buf.clear();
                        comp_buf.reserve(1 + inner_buf.len());
                        comp_buf.push(chosen.batch_header_byte());
                        comp_buf.extend_from_slice(inner_buf);
                        let wire = c.encrypt_payload(comp_buf);
                        let mut out = Vec::with_capacity(1 + wire.len());
                        out.push(GAME_PACKET_ID);
                        out.extend_from_slice(&wire);
                        Ok(out)
                    }
                    None => {
                        let mut out = Vec::with_capacity(2 + tls.inner_buf.len());
                        out.push(GAME_PACKET_ID);
                        out.push(chosen.batch_header_byte());
                        out.extend_from_slice(&tls.inner_buf);
                        Ok(out)
                    }
                },
                CompressionAlgo::Zlib => {
                    let BatchCodecTls {
                        raw_deflate,
                        inner_buf,
                        comp_buf,
                        ..
                    } = &mut *tls;
                    raw_deflate.reset();
                    comp_buf.clear();
                    comp_buf.resize(1 + inner_buf.len() + 64, 0);
                    comp_buf[0] = chosen.batch_header_byte();
                    let mut in_pos = 0usize;
                    let mut out_pos = 1usize;
                    loop {
                        if out_pos == comp_buf.len() {
                            comp_buf.resize(comp_buf.len() * 2, 0);
                        }
                        let before_in = raw_deflate.total_in() as usize;
                        let before_out = raw_deflate.total_out() as usize;
                        let status = raw_deflate.compress(
                            &inner_buf[in_pos..],
                            &mut comp_buf[out_pos..],
                            FlushCompress::Finish,
                        )?;
                        in_pos += (raw_deflate.total_in() as usize) - before_in;
                        out_pos += (raw_deflate.total_out() as usize) - before_out;
                        if status == Status::StreamEnd {
                            break;
                        }
                    }
                    let payload = &comp_buf[..out_pos];
                    let out = match cipher {
                        Some(c) => {
                            let wire = c.encrypt_payload(payload);
                            let mut out = Vec::with_capacity(1 + wire.len());
                            out.push(GAME_PACKET_ID);
                            out.extend_from_slice(&wire);
                            out
                        }
                        None => {
                            let mut out = Vec::with_capacity(1 + payload.len());
                            out.push(GAME_PACKET_ID);
                            out.extend_from_slice(payload);
                            out
                        }
                    };
                    Ok(out)
                }
                CompressionAlgo::Snappy => {
                    let BatchCodecTls {
                        snappy_enc,
                        inner_buf,
                        comp_buf,
                        ..
                    } = &mut *tls;
                    let max_len = snap::raw::max_compress_len(inner_buf.len());
                    if comp_buf.len() < 1 + max_len {
                        comp_buf.resize(1 + max_len, 0);
                    }
                    comp_buf[0] = chosen.batch_header_byte();
                    let n = snappy_enc.compress(inner_buf, &mut comp_buf[1..1 + max_len])?;
                    let payload = &comp_buf[..1 + n];
                    let out = match cipher {
                        Some(c) => {
                            let wire = c.encrypt_payload(payload);
                            let mut out = Vec::with_capacity(1 + wire.len());
                            out.push(GAME_PACKET_ID);
                            out.extend_from_slice(&wire);
                            out
                        }
                        None => {
                            let mut out = Vec::with_capacity(1 + payload.len());
                            out.push(GAME_PACKET_ID);
                            out.extend_from_slice(payload);
                            out
                        }
                    };
                    Ok(out)
                }
            }
        };
        tls.trim_scratch();
        result
    })
}

/// Decode a `0xFE` Bedrock batch frame into its constituent sub-packets.
pub fn decode_batch(frame: &[u8], compression_enabled: bool) -> Result<Vec<RawBedrockPacket>> {
    decode_batch_with_cipher(frame, compression_enabled, None)
}

/// Decode a `0xFE` Bedrock batch frame, decrypting AES-256-CTR + verifying the 8-byte checksum
/// when `cipher` is `Some` (bypassed on NetherNet DTLS).
pub fn decode_batch_with_cipher(
    frame: &[u8],
    compression_enabled: bool,
    cipher: Option<&mut BedrockCipher>,
) -> Result<Vec<RawBedrockPacket>> {
    if frame.is_empty() || frame[0] != GAME_PACKET_ID {
        bail!("not a Bedrock 0xFE batch packet");
    }
    let decrypted_owned: Vec<u8>;
    let payload: &[u8] = match cipher {
        Some(c) => {
            decrypted_owned = c.decrypt_payload(&frame[1..])?;
            &decrypted_owned
        }
        None => &frame[1..],
    };

    let parse_subpackets = |decompressed: &[u8]| -> Result<Vec<RawBedrockPacket>> {
        let mut r = BedrockReader::new(decompressed);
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
    };

    if !compression_enabled {
        if payload.len() > MAX_DECOMPRESSED_BATCH {
            bail!("uncompressed Bedrock batch exceeds limit");
        }
        return parse_subpackets(payload);
    }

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
            parse_subpackets(body)
        }
        CompressionAlgo::Zlib => BATCH_TLS.with(|cell| {
            let mut tls = cell.borrow_mut();
            let BatchCodecTls {
                raw_inflate,
                comp_buf,
                ..
            } = &mut *tls;
            raw_inflate.reset(false);
            comp_buf.clear();
            let initial_cap = body.len().saturating_mul(4).clamp(256, 64 * 1024);
            comp_buf.resize(initial_cap, 0);
            let mut in_pos = 0usize;
            let mut out_pos = 0usize;
            let res = loop {
                if out_pos == comp_buf.len() {
                    if comp_buf.len() >= MAX_DECOMPRESSED_BATCH + 1 {
                        break Err(anyhow::anyhow!("decompressed Bedrock batch exceeds limit"));
                    }
                    let next_len = (comp_buf.len() * 2).min(MAX_DECOMPRESSED_BATCH + 1);
                    comp_buf.resize(next_len, 0);
                }
                let before_in = raw_inflate.total_in() as usize;
                let before_out = raw_inflate.total_out() as usize;
                let status = match raw_inflate.decompress(
                    &body[in_pos..],
                    &mut comp_buf[out_pos..],
                    FlushDecompress::Finish,
                ) {
                    Ok(s) => s,
                    Err(e) => break Err(anyhow::anyhow!("Bedrock deflate decode error: {e}")),
                };
                let consumed = (raw_inflate.total_in() as usize) - before_in;
                let produced = (raw_inflate.total_out() as usize) - before_out;
                in_pos += consumed;
                out_pos += produced;
                if out_pos > MAX_DECOMPRESSED_BATCH {
                    break Err(anyhow::anyhow!("decompressed Bedrock batch exceeds limit"));
                }
                if status == Status::StreamEnd {
                    break parse_subpackets(&comp_buf[..out_pos]);
                }
                if consumed == 0 && produced == 0 {
                    break Err(anyhow::anyhow!("truncated Bedrock deflate stream"));
                }
            };
            tls.trim_scratch();
            res
        }),
        CompressionAlgo::Snappy => {
            // Validate declared uncompressed length BEFORE allocating so a 5-byte
            // crafted Snappy header cannot trigger a multi-GiB allocation OOM.
            let declared = snap::raw::decompress_len(body)?;
            if declared > MAX_DECOMPRESSED_BATCH {
                bail!(
                    "decompressed Snappy batch declared length {declared} exceeds limit {MAX_DECOMPRESSED_BATCH}"
                );
            }
            BATCH_TLS.with(|cell| {
                let mut tls = cell.borrow_mut();
                let BatchCodecTls {
                    snappy_dec,
                    comp_buf,
                    ..
                } = &mut *tls;
                if comp_buf.len() < declared {
                    comp_buf.resize(declared, 0);
                }
                let res = snappy_dec
                    .decompress(body, &mut comp_buf[..declared])
                    .map_err(anyhow::Error::from)
                    .and_then(|actual| parse_subpackets(&comp_buf[..actual]));
                tls.trim_scratch();
                res
            })
        }
    }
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
