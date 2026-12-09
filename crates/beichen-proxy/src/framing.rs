//! Framed Minecraft TCP connection with optional AES-128/CFB8 encryption,
//! zero-per-connection-state thread-local zlib decompression, packet rate limiting,
//! and Linux FD access for `TCP_INFO`.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use bytes::{Buf, Bytes, BytesMut};
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use mc_protocol::codec::{MAX_FRAME_LENGTH, MAX_UNCOMPRESSED_LENGTH};
use mc_protocol::{Decode, Encode, VarInt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::crypto::StreamCipher;

thread_local! {
    /// Reused per-worker-thread zlib inflater — never held across `.await`,
    /// eliminating ~310 KiB of per-socket `FrameDecoder` zlib state!
    static TL_INFLATER: RefCell<Decompress> = RefCell::new(Decompress::new(true));
    /// Reused per-worker-thread zlib deflater + scratch buffers `(level, comp, raw, dst)`.
    static TL_DEFLATER: RefCell<(i32, Compress, Vec<u8>, Vec<u8>)> = RefCell::new((
        -1,
        Compress::new(Compression::default(), true),
        Vec::with_capacity(4096),
        Vec::with_capacity(4096),
    ));
}

/// Sliding-window packet/byte limiter matching Velocity's `[packet-limiter]`.
#[derive(Debug, Clone)]
pub struct PacketLimiter {
    interval: Duration,
    max_packets: Option<u64>,
    max_wire_bytes: Option<u64>,
    max_decomp_bytes: Option<u64>,
    window_start: Instant,
    packets: u64,
    wire_bytes: u64,
    decomp_bytes: u64,
}

impl PacketLimiter {
    pub fn new(interval_secs: u64, pps: i64, bps: i64, dbps: i64) -> Self {
        let iv = interval_secs.max(1);
        Self {
            interval: Duration::from_secs(iv),
            max_packets: (pps > 0).then(|| (pps as u64).saturating_mul(iv)),
            max_wire_bytes: (bps > 0).then(|| (bps as u64).saturating_mul(iv)),
            max_decomp_bytes: (dbps > 0).then(|| (dbps as u64).saturating_mul(iv)),
            window_start: Instant::now(),
            packets: 0,
            wire_bytes: 0,
            decomp_bytes: 0,
        }
    }

    pub fn unlimited() -> Self {
        Self::new(7, -1, -1, -1)
    }

    #[inline]
    pub fn check(&mut self, wire_len: usize, decomp_len: usize) -> bool {
        let now = Instant::now();
        if now.duration_since(self.window_start) >= self.interval {
            self.window_start = now;
            self.packets = 0;
            self.wire_bytes = 0;
            self.decomp_bytes = 0;
        }
        self.packets += 1;
        self.wire_bytes += wire_len as u64;
        self.decomp_bytes += decomp_len as u64;
        if let Some(m) = self.max_packets
            && self.packets > m {
                return false;
            }
        if let Some(m) = self.max_wire_bytes
            && self.wire_bytes > m {
                return false;
            }
        if let Some(m) = self.max_decomp_bytes
            && self.decomp_bytes > m {
                return false;
            }
        true
    }
}

/// Decoded Minecraft packet: leading VarInt packet ID + raw payload slice.
#[derive(Debug, Clone)]
pub struct RawPacket {
    pub id: i32,
    pub body: Bytes,
}

/// Framed Minecraft stream over TCP with optional encryption + compression.
pub struct McConn {
    stream: TcpStream,
    read_buf: BytesMut,
    compression_threshold: Option<usize>,
    compression_level: i32,
    cipher: Option<StreamCipher>,
    limiter: PacketLimiter,
    read_timeout: Duration,
    write_scratch: Vec<u8>,
}

#[inline]
fn encode_varint_stack(v: i32, out: &mut [u8; 5]) -> usize {
    let mut u = v as u32;
    let mut i = 0;
    loop {
        if (u & !0x7F) == 0 {
            out[i] = u as u8;
            return i + 1;
        }
        out[i] = ((u & 0x7F) | 0x80) as u8;
        u >>= 7;
        i += 1;
    }
}

/// Encode one framed packet using the thread-local zlib deflater at the configured level
/// (`0..=9`, or `-1` for default level 6) with zero intermediate heap allocations.
fn encode_frame_with_level(
    id: i32,
    body: &[u8],
    threshold: Option<usize>,
    level: i32,
    out: &mut Vec<u8>,
) {
    let mut id_buf = [0u8; 5];
    let id_len = encode_varint_stack(id, &mut id_buf);
    let uncomp_len = id_len + body.len();

    let Some(thresh) = threshold else {
        VarInt(uncomp_len as i32).encode(out);
        out.extend_from_slice(&id_buf[..id_len]);
        out.extend_from_slice(body);
        return;
    };

    if uncomp_len < thresh {
        // Uncompressed frame (`dataLength = 0`)
        VarInt((1 + uncomp_len) as i32).encode(out);
        out.push(0);
        out.extend_from_slice(&id_buf[..id_len]);
        out.extend_from_slice(body);
        return;
    }

    TL_DEFLATER.with(|cell| {
        let mut guard = cell.borrow_mut();
        let eff_level = if (0..=9).contains(&level) { level } else { -1 };
        if guard.0 != eff_level {
            let c = if eff_level < 0 {
                Compression::default()
            } else {
                Compression::new(eff_level as u32)
            };
            guard.0 = eff_level;
            guard.1 = Compress::new(c, true);
        } else {
            guard.1.reset();
        }

        let (_, ref mut comp, ref mut raw, ref mut dst) = *guard;
        raw.clear();
        raw.reserve(uncomp_len);
        raw.extend_from_slice(&id_buf[..id_len]);
        raw.extend_from_slice(body);

        dst.clear();
        dst.resize(uncomp_len + 64, 0);
        let mut in_pos = 0usize;
        let mut out_pos = 0usize;
        loop {
            if out_pos == dst.len() {
                dst.resize(dst.len() * 2, 0);
            }
            let before_in = comp.total_in() as usize;
            let before_out = comp.total_out() as usize;
            let status = comp
                .compress(&raw[in_pos..], &mut dst[out_pos..], FlushCompress::Finish)
                .expect("zlib compress");
            in_pos += (comp.total_in() as usize) - before_in;
            out_pos += (comp.total_out() as usize) - before_out;
            if status == Status::StreamEnd {
                break;
            }
        }

        let mut dlen_buf = [0u8; 5];
        let dlen_len = encode_varint_stack(uncomp_len as i32, &mut dlen_buf);
        VarInt((dlen_len + out_pos) as i32).encode(out);
        out.extend_from_slice(&dlen_buf[..dlen_len]);
        out.extend_from_slice(&dst[..out_pos]);

        if raw.capacity() > 131_072 {
            *raw = Vec::with_capacity(4096);
        }
        if dst.capacity() > 131_072 {
            *dst = Vec::with_capacity(4096);
        }
    });
}

/// Try decoding a leading VarInt21 frame length prefix without consuming bytes on incomplete input.
#[inline]
fn try_read_frame_len(buf: &[u8]) -> Result<Option<(usize, usize)>> {
    let mut val = 0u32;
    for (i, &b) in buf.iter().take(3).enumerate() {
        val |= u32::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            let len = val as usize;
            if len == 0 {
                bail!("empty frame (frame length 0)");
            }
            if len > MAX_FRAME_LENGTH {
                bail!("frame length {len} exceeds MAX_FRAME_LENGTH");
            }
            return Ok(Some((i + 1, len)));
        }
    }
    if buf.len() >= 3 {
        bail!("frame length VarInt exceeds 3 bytes");
    }
    Ok(None)
}

/// Incrementally inflate a zlib frame in bounded 64 KiB steps so malformed frames claiming a huge
/// `expected_len` (up to `MAX_UNCOMPRESSED_LENGTH`) fail immediately without pre-allocating 8 MiB.
/// Rejects trailing bytes after `StreamEnd` and streams that expand past `expected_len`.
fn inflate_frame(compressed: &[u8], expected_len: usize) -> Result<Bytes> {
    const INFLATE_CHUNK_STEP: usize = 64 * 1024;
    if expected_len == 0 || expected_len > MAX_UNCOMPRESSED_LENGTH {
        bail!("declared uncompressed length {expected_len} exceeds cap");
    }
    if compressed.is_empty() {
        bail!("empty compressed payload for declared uncompressed length {expected_len}");
    }
    TL_INFLATER.with(|cell| {
        let mut inf = cell.borrow_mut();
        inf.reset(true);
        let mut out = Vec::with_capacity(expected_len.min(INFLATE_CHUNK_STEP));
        let mut in_pos = 0usize;
        loop {
            let prev_len = out.len();
            let target = (prev_len + INFLATE_CHUNK_STEP).min(expected_len);
            if target == prev_len {
                // Already filled `expected_len` bytes; probe 1 byte to confirm clean StreamEnd.
                let mut extra = [0u8; 1];
                let before_in = inf.total_in() as usize;
                let before_out = inf.total_out() as usize;
                let status = inf
                    .decompress(&compressed[in_pos..], &mut extra, FlushDecompress::Finish)
                    .map_err(|e| anyhow::anyhow!("zlib inflate error: {e}"))?;
                in_pos += (inf.total_in() as usize) - before_in;
                let produced_extra = (inf.total_out() as usize) - before_out;
                if produced_extra > 0 {
                    bail!("zlib stream exceeded declared uncompressed length {expected_len}");
                }
                if status != Status::StreamEnd {
                    bail!(
                        "zlib stream did not finish at declared uncompressed length {expected_len}"
                    );
                }
                break;
            }
            out.resize(target, 0);
            let before_in = inf.total_in() as usize;
            let before_out = inf.total_out() as usize;
            let flush = if target == expected_len {
                FlushDecompress::Finish
            } else {
                FlushDecompress::Sync
            };
            let status = inf
                .decompress(&compressed[in_pos..], &mut out[prev_len..target], flush)
                .map_err(|e| anyhow::anyhow!("zlib inflate error: {e}"))?;
            let consumed = (inf.total_in() as usize) - before_in;
            let produced = (inf.total_out() as usize) - before_out;
            in_pos += consumed;
            out.truncate(prev_len + produced);
            match status {
                Status::StreamEnd => break,
                Status::Ok => {
                    if consumed == 0 && produced == 0 {
                        bail!(
                            "truncated or stalled zlib stream (expected {expected_len}, got {})",
                            out.len()
                        );
                    }
                }
                Status::BufError => {
                    if out.len() >= expected_len {
                        continue;
                    }
                    if consumed == 0 && produced == 0 {
                        bail!(
                            "truncated zlib stream (expected {expected_len}, got {})",
                            out.len()
                        );
                    }
                }
            }
        }
        if out.len() != expected_len {
            bail!(
                "zlib inflate mismatch: expected={expected_len} got={}",
                out.len()
            );
        }
        if in_pos != compressed.len() {
            bail!(
                "trailing bytes after zlib stream: consumed={in_pos} total={}",
                compressed.len()
            );
        }
        Ok(Bytes::from(out))
    })
}

impl McConn {
    pub fn new(stream: TcpStream, read_timeout: Duration, limiter: PacketLimiter) -> Self {
        let _ = stream.set_nodelay(true);
        Self {
            stream,
            read_buf: BytesMut::with_capacity(4096),
            compression_threshold: None,
            compression_level: -1,
            cipher: None,
            limiter,
            read_timeout,
            write_scratch: Vec::with_capacity(2048),
        }
    }

    pub fn with_prefill(
        stream: TcpStream,
        prefill: BytesMut,
        read_timeout: Duration,
        limiter: PacketLimiter,
    ) -> Self {
        let mut c = Self::new(stream, read_timeout, limiter);
        c.read_buf = prefill;
        c
    }

    pub fn set_compression(&mut self, threshold: Option<usize>) {
        self.compression_threshold = threshold;
    }

    pub fn set_compression_level(&mut self, level: i32) {
        self.compression_level = level;
    }

    pub fn enable_encryption(&mut self, shared_secret: &[u8; 16]) {
        self.enable_encryption_cipher(StreamCipher::new(shared_secret));
    }

    /// Enable 26.4+ split-key / split-IV AES-128/CFB8 stream encryption.
    pub fn enable_encryption_cipher(&mut self, mut cipher: StreamCipher) {
        if !self.read_buf.is_empty() {
            cipher.decrypt(&mut self.read_buf);
        }
        self.cipher = Some(cipher);
    }

    pub fn set_read_timeout(&mut self, timeout: Duration) {
        self.read_timeout = timeout;
    }

    #[cfg(unix)]
    pub fn raw_fd(&self) -> i32 {
        use std::os::fd::AsRawFd;
        self.stream.as_raw_fd()
    }

    #[cfg(not(unix))]
    pub fn raw_fd(&self) -> i32 {
        -1
    }

    #[inline]
    fn try_decode_one(&mut self) -> Result<Option<Bytes>> {
        let Some((hdr_len, frame_len)) = try_read_frame_len(&self.read_buf)? else {
            return Ok(None);
        };
        let total = hdr_len + frame_len;
        if self.read_buf.len() < total {
            return Ok(None);
        }
        self.read_buf.advance(hdr_len);
        let raw_frame = self.read_buf.split_to(frame_len);
        // Reclaim oversized read_buf capacity after rare huge frames (e.g. recipe book / chunks)
        if self.read_buf.is_empty() && self.read_buf.capacity() > 65_536 {
            self.read_buf = BytesMut::with_capacity(8192);
        }

        let payload = if self.compression_threshold.is_some() {
            let mut cur = raw_frame.as_ref();
            let data_len = VarInt::decode(&mut cur)?.0;
            if data_len < 0 {
                bail!("negative compressed dataLength {data_len}");
            }
            if data_len == 0 {
                if cur.is_empty() {
                    bail!("empty uncompressed frame");
                }
                if !self.limiter.check(total, cur.len()) {
                    bail!("packet rate/byte limit exceeded");
                }
                let consumed = raw_frame.len() - cur.len();
                raw_frame.freeze().slice(consumed..)
            } else {
                let expected_len = data_len as usize;
                // Enforce decompressed byte rate limit BEFORE running zlib inflate.
                if !self.limiter.check(total, expected_len) {
                    bail!("packet rate/byte limit exceeded");
                }
                inflate_frame(cur, expected_len)?
            }
        } else {
            if !self.limiter.check(total, raw_frame.len()) {
                bail!("packet rate/byte limit exceeded");
            }
            raw_frame.freeze()
        };

        Ok(Some(payload))
    }

    /// Read one complete packet (`VarInt id | body`). Returns `Ok(None)` on clean EOF.
    pub async fn read_packet(&mut self) -> Result<Option<RawPacket>> {
        loop {
            if let Some(frame) = self.try_decode_one()? {
                let mut cur = frame.as_ref();
                let id = VarInt::decode(&mut cur)?.0;
                let id_len = frame.len() - cur.len();
                let body = frame.slice(id_len..);
                return Ok(Some(RawPacket { id, body }));
            }

            // Read directly into `self.read_buf` (zero intermediate stack-buffer copy)
            // and decrypt the newly received tail in-place.
            if self.read_buf.capacity() - self.read_buf.len() < 4096 {
                self.read_buf.reserve(8192);
            }
            let prev_len = self.read_buf.len();
            let n = tokio::time::timeout(self.read_timeout, self.stream.read_buf(&mut self.read_buf))
                .await
                .map_err(|_| anyhow::anyhow!("read timeout"))??;
            if n == 0 {
                return Ok(None);
            }
            if let Some(ref mut c) = self.cipher {
                c.decrypt(&mut self.read_buf[prev_len..]);
            }
        }
    }

    #[inline]
    fn trim_write_scratch(&mut self) {
        if self.write_scratch.capacity() > 65_536 {
            self.write_scratch = Vec::with_capacity(4096);
        }
    }

    /// Encode and write one packet `(id, body)` using configured `compression_threshold` & `compression_level`.
    pub async fn write_packet(&mut self, id: i32, body: &[u8]) -> Result<()> {
        self.write_scratch.clear();
        encode_frame_with_level(
            id,
            body,
            self.compression_threshold,
            self.compression_level,
            &mut self.write_scratch,
        );
        if let Some(ref mut c) = self.cipher {
            c.encrypt(&mut self.write_scratch);
        }
        tokio::time::timeout(Duration::from_secs(30), self.stream.write_all(&self.write_scratch))
            .await
            .map_err(|_| anyhow::anyhow!("write timeout"))??;
        self.trim_write_scratch();
        Ok(())
    }

    /// Write multiple packets in one coalesced syscall batch.
    pub async fn write_packets_batch(&mut self, packets: &[(i32, Vec<u8>)]) -> Result<()> {
        if packets.is_empty() {
            return Ok(());
        }
        self.write_scratch.clear();
        for (id, body) in packets {
            encode_frame_with_level(
                *id,
                body,
                self.compression_threshold,
                self.compression_level,
                &mut self.write_scratch,
            );
        }
        if let Some(ref mut c) = self.cipher {
            c.encrypt(&mut self.write_scratch);
        }
        tokio::time::timeout(Duration::from_secs(30), self.stream.write_all(&self.write_scratch))
            .await
            .map_err(|_| anyhow::anyhow!("write timeout"))??;
        self.trim_write_scratch();
        Ok(())
    }

    pub async fn shutdown(&mut self) {
        let _ = self.stream.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compression_level_changes_encoded_size_and_roundtrips() {
        let body = vec![b'A'; 4096];
        let mut lvl0 = Vec::new();
        let mut lvl9 = Vec::new();
        encode_frame_with_level(7, &body, Some(64), 0, &mut lvl0);
        encode_frame_with_level(7, &body, Some(64), 9, &mut lvl9);
        assert!(lvl9.len() < lvl0.len(), "level 9 ({}) should compress smaller than level 0 ({})", lvl9.len(), lvl0.len());

        // Inflate lvl9 back and confirm exact match
        let mut cur = lvl9.as_slice();
        let _frame_len = VarInt::decode(&mut cur).unwrap().0;
        let data_len = VarInt::decode(&mut cur).unwrap().0 as usize;
        let inflated = inflate_frame(cur, data_len).unwrap();
        let mut ir = inflated.as_ref();
        assert_eq!(VarInt::decode(&mut ir).unwrap().0, 7);
        assert_eq!(ir, body.as_slice());
    }

    #[test]
    fn rejects_zero_length_frames_and_malformed_compressed_frames() {
        // Zero-length frame must be rejected explicitly
        assert!(try_read_frame_len(&[0x00]).is_err());
        // Overlong VarInt (> 3 bytes) must be rejected
        assert!(try_read_frame_len(&[0x80, 0x80, 0x80]).is_err());

        // Bogus 8 MiB declared uncompressed length with garbage fails immediately without OOM
        assert!(inflate_frame(&[0xFF, 0x00, 0x11, 0x22], MAX_UNCOMPRESSED_LENGTH).is_err());
        assert!(inflate_frame(&[], 64).is_err());
        assert!(inflate_frame(&[0x78, 0x9C], 0).is_err());

        // Valid multi-chunk (> 64 KiB) compressed payload roundtrips cleanly
        let big_body: Vec<u8> = (0..180_000usize).map(|i| ((i * 31) & 0xFF) as u8).collect();
        let mut encoded = Vec::new();
        encode_frame_with_level(42, &big_body, Some(64), 6, &mut encoded);
        let mut cur = encoded.as_slice();
        let _frame_len = VarInt::decode(&mut cur).unwrap().0;
        let data_len = VarInt::decode(&mut cur).unwrap().0 as usize;
        let inflated = inflate_frame(cur, data_len).unwrap();
        let mut ir = inflated.as_ref();
        assert_eq!(VarInt::decode(&mut ir).unwrap().0, 42);
        assert_eq!(ir, big_body.as_slice());

        // Trailing garbage bytes after valid zlib stream must be rejected
        let mut with_trailing = cur.to_vec();
        with_trailing.extend_from_slice(&[0xDE, 0xAD]);
        assert!(inflate_frame(&with_trailing, data_len).is_err());

        // Stream expanding past declared expected_len must be rejected
        assert!(inflate_frame(cur, data_len - 10).is_err());
    }
}
