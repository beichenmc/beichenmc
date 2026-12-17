//! Framed Minecraft TCP connection with optional AES-128/CFB8 encryption,
//! zero-per-connection-state thread-local zlib decompression, packet rate limiting,
//! and Linux FD access for `TCP_INFO`.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::task::Poll;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use bytes::{Buf, BufMut, Bytes, BytesMut};
use flate2::{Decompress, FlushDecompress, Status};
use mc_protocol::codec::{MAX_FRAME_LENGTH, MAX_UNCOMPRESSED_LENGTH};
use mc_protocol::{Decode, VarInt};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::crypto::StreamCipher;

thread_local! {
    /// Reused per-worker-thread zlib inflater — never held across `.await`,
    /// eliminating ~310 KiB of per-socket `FrameDecoder` zlib state!
    static TL_INFLATER: RefCell<Decompress> = RefCell::new(Decompress::new(true));
    /// Reused per-worker-thread scratch buffers `(raw, dst)` for `libdeflater` compression.
    static TL_COMPRESS_SCRATCH: RefCell<(Vec<u8>, Vec<u8>)> = RefCell::new((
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
    checks_since_clock: u8,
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
            checks_since_clock: 0,
        }
    }

    pub fn unlimited() -> Self {
        Self::new(7, -1, -1, -1)
    }

    #[inline]
    fn maybe_reset_window(&mut self) {
        let now = Instant::now();
        self.checks_since_clock = 0;
        if now.duration_since(self.window_start) >= self.interval {
            self.window_start = now;
            self.packets = 0;
            self.wire_bytes = 0;
            self.decomp_bytes = 0;
        }
    }

    #[inline]
    pub fn check(&mut self, wire_len: usize, decomp_len: usize) -> bool {
        if self.max_packets.is_none() && self.max_wire_bytes.is_none() && self.max_decomp_bytes.is_none() {
            return true;
        }
        self.checks_since_clock = self.checks_since_clock.wrapping_add(1);
        if self.checks_since_clock >= 32 {
            self.maybe_reset_window();
        }
        let next_packets = self.packets + 1;
        let next_wire = self.wire_bytes + wire_len as u64;
        let next_decomp = self.decomp_bytes + decomp_len as u64;
        let would_exceed = self.max_packets.is_some_and(|m| next_packets > m)
            || self.max_wire_bytes.is_some_and(|m| next_wire > m)
            || self.max_decomp_bytes.is_some_and(|m| next_decomp > m);
        if would_exceed {
            self.maybe_reset_window();
            self.packets += 1;
            self.wire_bytes += wire_len as u64;
            self.decomp_bytes += decomp_len as u64;
            if let Some(m) = self.max_packets && self.packets > m {
                return false;
            }
            if let Some(m) = self.max_wire_bytes && self.wire_bytes > m {
                return false;
            }
            if let Some(m) = self.max_decomp_bytes && self.decomp_bytes > m {
                return false;
            }
            return true;
        }
        self.packets = next_packets;
        self.wire_bytes = next_wire;
        self.decomp_bytes = next_decomp;
        true
    }
}

/// Decoded Minecraft packet: leading VarInt packet ID + raw payload slice.
#[derive(Debug, Clone)]
pub struct RawPacket {
    pub id: i32,
    pub body: Bytes,
}

/// Wire-level frame decoded only far enough to inspect its leading VarInt packet ID.
///
/// On same-version passthrough with matching compression thresholds, non-intercepted
/// frames forward `wire_frame` verbatim without inflating or re-compressing the payload.
#[derive(Debug, Clone)]
pub struct RawWireFrame {
    /// Leading VarInt packet ID when uncompressed or peeked (`peek_id == true`).
    /// `None` on compressed frames read in non-passthrough mode so `into_raw_packet`
    /// inflates the payload only once instead of peeking first.
    pub id: Option<i32>,
    /// Complete wire frame (`VarInt frame_len | [VarInt data_len] | payload`).
    pub wire_frame: Bytes,
    /// Compressed payload and declared uncompressed length when still compressed.
    raw_compressed: Option<(Bytes, usize)>,
    /// Already-uncompressed packet body (after packet ID) when not compressed.
    uncompressed_body: Option<Bytes>,
}

impl RawWireFrame {
    /// Materialize the full decoded `(id, body)` packet, inflating lazily only when needed.
    pub fn into_raw_packet(self) -> Result<RawPacket> {
        if let Some(body) = self.uncompressed_body {
            let id = self.id.expect("uncompressed RawWireFrame always has packet id");
            return Ok(RawPacket { id, body });
        }
        let (compressed, expected_len) = self
            .raw_compressed
            .expect("RawWireFrame without body must carry compressed payload");
        let inflated = inflate_frame(&compressed, expected_len)?;
        let mut cur = inflated.as_ref();
        let id = VarInt::decode(&mut cur)?.0;
        let id_len = inflated.len() - cur.len();
        Ok(RawPacket {
            id,
            body: inflated.slice(id_len..),
        })
    }
}

/// Result of one full-duplex non-blocking I/O step on [`McConn::poll_io`].
#[derive(Debug)]
pub enum ConnIoEvent {
    /// A complete wire frame was read (or `None` on clean EOF).
    Frame(Option<RawWireFrame>),
    /// Outbound bytes made forward progress on the socket.
    Flushed,
}

/// Outbound backpressure water-mark for full-duplex proxy relaying (256 KiB).
const PROXY_WRITE_BACKPRESSURE_BYTES: usize = 256 * 1024;
/// Linux `TCP_NOTSENT_LOWAT` threshold (32 KiB) to prevent kernel send-buffer bloat
/// from delaying combat/hit-reg packets behind chunk bursts.
#[cfg(target_os = "linux")]
const TCP_NOTSENT_LOWAT_BYTES: libc::c_int = 32 * 1024;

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
    /// Queued, already-framed & encrypted bytes pending non-blocking flush to `stream`.
    write_buf: BytesMut,
    /// Persistent monotonic timestamp of last inbound read progress so `poll_io`
    /// read timeouts do not reset across `tokio::select!` wakes.
    last_read_at: Instant,
    /// Persistent monotonic timestamp of when `poll_write` first stalled on non-empty
    /// `write_buf`, cleared on write progress so `poll_io` write timeouts never reset.
    write_stalled_since: Option<Instant>,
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

/// Write a VarInt into any `BufMut` (`Vec<u8>` enqueue path and `BytesMut`
/// pre-cipher path alike) via the stack buffer, so both produce byte-identical
/// frames from one implementation without a dedicated sink trait.
#[inline]
fn put_varint<O: BufMut>(out: &mut O, value: i32) {
    let mut buf = [0u8; 5];
    let len = encode_varint_stack(value, &mut buf);
    out.put_slice(&buf[..len]);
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
    encode_frame_with_level_to(id, body, threshold, level, out);
}

fn encode_frame_with_level_to<O: BufMut>(
    id: i32,
    body: &[u8],
    threshold: Option<usize>,
    level: i32,
    out: &mut O,
) {
    let mut id_buf = [0u8; 5];
    let id_len = encode_varint_stack(id, &mut id_buf);
    let uncomp_len = id_len + body.len();

    let Some(thresh) = threshold else {
        put_varint(out, uncomp_len as i32);
        out.put_slice(&id_buf[..id_len]);
        out.put_slice(body);
        return;
    };

    if uncomp_len < thresh {
        // Uncompressed frame (`dataLength = 0`)
        put_varint(out, (1 + uncomp_len) as i32);
        out.put_u8(0);
        out.put_slice(&id_buf[..id_len]);
        out.put_slice(body);
        return;
    }

    TL_COMPRESS_SCRATCH.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (raw, dst) = &mut *guard;
        let eff_level: u32 = if (0..=9).contains(&level) { level as u32 } else { 6 };

        raw.clear();
        raw.reserve(uncomp_len);
        raw.extend_from_slice(&id_buf[..id_len]);
        raw.extend_from_slice(body);

        dst.clear();
        mc_protocol::codec::zlib_compress_level(raw, eff_level, dst);

        let mut dlen_buf = [0u8; 5];
        let dlen_len = encode_varint_stack(uncomp_len as i32, &mut dlen_buf);
        put_varint(out, (dlen_len + dst.len()) as i32);
        out.put_slice(&dlen_buf[..dlen_len]);
        out.put_slice(dst);

        if raw.capacity() > 131_072 {
            *raw = Vec::with_capacity(4096);
        }
        if dst.capacity() > 131_072 {
            *dst = Vec::with_capacity(4096);
        }
    });
}

/// Encode one packet as a complete PRE-cipher wire frame (`VarInt frame_len | [VarInt data_len] | payload`)
/// at the given compression threshold/level. Encoding writes directly into the returned
/// `BytesMut` and freezes it — no intermediate `Vec` pass. The frozen backing may have
/// spare capacity, so the S2C cache leader (which is the only retainer) copies it into an
/// exact-sized `Bytes` once, outside any lock, before caching.
/// Per-connection encryption is applied later by [`McConn::enqueue_raw_wire_frame`], never here.
pub(crate) fn encode_packet_pre_cipher(
    id: i32,
    body: &[u8],
    threshold: Option<usize>,
    level: i32,
) -> Bytes {
    // Bounded initial capacity: `BytesMut` growth is amortized, so a compressed chunk
    // never retains a body-sized backing allocation for a much smaller wire frame.
    let mut out = BytesMut::with_capacity(body.len().saturating_add(16).min(8192));
    encode_frame_with_level_to(id, body, threshold, level, &mut out);
    out.freeze()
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

/// Partially inflate only the first 1..=5 bytes of a compressed frame to extract its
/// leading VarInt packet ID without decompressing the entire payload.
fn peek_compressed_packet_id(compressed: &[u8]) -> Result<i32> {
    TL_INFLATER.with(|cell| {
        let mut inf = cell.borrow_mut();
        inf.reset(true);
        let mut prefix = [0u8; 5];
        let mut in_pos = 0usize;
        let mut out_pos = 0usize;
        while out_pos < prefix.len() {
            let before_in = inf.total_in() as usize;
            let before_out = inf.total_out() as usize;
            let status = inf
                .decompress(&compressed[in_pos..], &mut prefix[out_pos..], FlushDecompress::Sync)
                .map_err(|e| anyhow::anyhow!("zlib peek error: {e}"))?;
            let consumed = (inf.total_in() as usize) - before_in;
            let produced = (inf.total_out() as usize) - before_out;
            in_pos += consumed;
            out_pos += produced;
            if out_pos > 0 {
                let mut cur = &prefix[..out_pos];
                if let Ok(VarInt(id)) = VarInt::decode(&mut cur) {
                    return Ok(id);
                }
            }
            if status == Status::StreamEnd || (consumed == 0 && produced == 0) {
                break;
            }
        }
        let mut cur = &prefix[..out_pos];
        Ok(VarInt::decode(&mut cur)?.0)
    })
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

/// Write `buf` to `stream` without registering a Tokio timer unless `poll_write` returns `Poll::Pending`.
async fn write_all_lazy_timeout(stream: &mut TcpStream, mut buf: &[u8], timeout: Duration) -> Result<()> {
    let mut sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;
    while !buf.is_empty() {
        let n = std::future::poll_fn(|cx| match Pin::new(&mut *stream).poll_write(cx, buf) {
            Poll::Ready(res) => Poll::Ready(Ok(res)),
            Poll::Pending => {
                let s = sleep.get_or_insert_with(|| Box::pin(tokio::time::sleep(timeout)));
                match s.as_mut().poll(cx) {
                    Poll::Ready(()) => Poll::Ready(Err(())),
                    Poll::Pending => Poll::Pending,
                }
            }
        })
        .await
        .map_err(|()| anyhow::anyhow!("write timeout"))??;
        if n == 0 {
            bail!("zero-byte write");
        }
        buf = &buf[n..];
        if let Some(s) = sleep.as_mut() {
            s.as_mut().reset(tokio::time::Instant::now() + timeout);
        }
    }
    Ok(())
}

impl McConn {
    pub fn new(stream: TcpStream, read_timeout: Duration, limiter: PacketLimiter) -> Self {
        let _ = stream.set_nodelay(true);
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let lowat: libc::c_int = TCP_NOTSENT_LOWAT_BYTES;
            // SAFETY: valid owned TCP socket FD, `lowat` is a properly aligned `c_int`.
            unsafe {
                let _ = libc::setsockopt(
                    stream.as_raw_fd(),
                    libc::IPPROTO_TCP,
                    libc::TCP_NOTSENT_LOWAT,
                    (&raw const lowat).cast::<libc::c_void>(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
            }
        }
        Self {
            stream,
            read_buf: BytesMut::with_capacity(4096),
            compression_threshold: None,
            compression_level: -1,
            cipher: None,
            limiter,
            read_timeout,
            write_scratch: Vec::with_capacity(2048),
            write_buf: BytesMut::with_capacity(4096),
            last_read_at: Instant::now(),
            write_stalled_since: None,
        }
    }

    #[inline]
    pub fn compression_threshold(&self) -> Option<usize> {
        self.compression_threshold
    }

    #[inline]
    pub fn compression_level(&self) -> i32 {
        self.compression_level
    }

    #[inline]
    pub fn has_pending_writes(&self) -> bool {
        !self.write_buf.is_empty()
    }

    #[inline]
    pub fn write_backpressured(&self) -> bool {
        self.write_buf.len() >= PROXY_WRITE_BACKPRESSURE_BYTES
    }

    /// Queue an already-framed wire packet (including its leading VarInt frame length) for
    /// coalesced, non-blocking encrypted flush. Zero inflate/deflate on matching passthrough!
    #[inline]
    pub fn enqueue_raw_wire_frame(&mut self, wire_frame: &[u8]) {
        let start = self.write_buf.len();
        self.write_buf.extend_from_slice(wire_frame);
        if let Some(c) = &mut self.cipher {
            c.encrypt(&mut self.write_buf[start..]);
        }
    }

    /// Encode and queue one packet `(id, body)` into the coalesced outbound buffer.
    #[inline]
    pub fn enqueue_packet(&mut self, id: i32, body: &[u8]) {
        self.write_scratch.clear();
        encode_frame_with_level(
            id,
            body,
            self.compression_threshold,
            self.compression_level,
            &mut self.write_scratch,
        );
        if let Some(c) = &mut self.cipher {
            c.encrypt(&mut self.write_scratch);
        }
        self.write_buf.extend_from_slice(&self.write_scratch);
        self.trim_write_scratch();
    }

    /// Queue multiple packets into the coalesced outbound buffer.
    #[inline]
    pub fn enqueue_packets_batch(&mut self, packets: &[(i32, Vec<u8>)]) {
        if packets.is_empty() {
            return;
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
        if let Some(c) = &mut self.cipher {
            c.encrypt(&mut self.write_scratch);
        }
        self.write_buf.extend_from_slice(&self.write_scratch);
        self.trim_write_scratch();
    }

    /// Progress the queued outbound buffer with a single non-blocking `poll_write` step.
    /// Designed to be polled as its own `tokio::select!` arm so S2C chunk bursts never
    /// block C2S combat/hit-reg reads.
    pub async fn flush_pending_writes(&mut self) -> Result<()> {
        if self.write_buf.is_empty() {
            self.write_stalled_since = None;
            return Ok(());
        }
        let mut sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;
        let timeout = Duration::from_secs(30);
        let n = std::future::poll_fn(|cx| {
            match Pin::new(&mut self.stream).poll_write(cx, &self.write_buf) {
                Poll::Ready(res) => Poll::Ready(Ok(res)),
                Poll::Pending => {
                    let stalled_since = *self.write_stalled_since.get_or_insert_with(Instant::now);
                    let elapsed = stalled_since.elapsed();
                    if elapsed >= timeout {
                        return Poll::Ready(Err(()));
                    }
                    let rem = timeout - elapsed;
                    let s = sleep.get_or_insert_with(|| Box::pin(tokio::time::sleep(rem)));
                    match s.as_mut().poll(cx) {
                        Poll::Ready(()) => Poll::Ready(Err(())),
                        Poll::Pending => Poll::Pending,
                    }
                }
            }
        })
        .await
        .map_err(|()| anyhow::anyhow!("write timeout"))??;
        if n == 0 {
            bail!("zero-byte write");
        }
        self.write_stalled_since = None;
        self.write_buf.advance(n);
        if self.write_buf.is_empty() && self.write_buf.capacity() > 65_536 {
            self.write_buf = BytesMut::with_capacity(4096);
        }
        Ok(())
    }

    /// Drain any queued non-blocking writes completely before a synchronous write or server switch.
    pub async fn flush_all_pending(&mut self) -> Result<()> {
        if self.write_buf.is_empty() {
            self.write_stalled_since = None;
            return Ok(());
        }
        let res = write_all_lazy_timeout(&mut self.stream, &self.write_buf, Duration::from_secs(30)).await;
        self.write_buf.clear();
        self.write_stalled_since = None;
        if self.write_buf.capacity() > 65_536 {
            self.write_buf = BytesMut::with_capacity(4096);
        }
        res
    }

    /// Full-duplex I/O step: simultaneously progresses pending outbound writes (`write_buf`)
    /// and reads inbound wire frames (when `allow_read` is true) on the same socket without
    /// requiring split borrows or extra tasks.
    ///
    /// Read and write deadlines are anchored to persistent timestamps (`last_read_at` and
    /// `write_stalled_since`) so `tokio::select!` cancellation/re-entry never resets them.
    pub async fn poll_io(&mut self, allow_read: bool) -> Result<ConnIoEvent> {
        self.poll_io_mode(allow_read, true).await
    }

    /// Like [`Self::poll_io`], controlling whether compressed frames peek their leading VarInt
    /// packet ID up front (`peek_id = true`, needed for `raw_passthrough` interception checks) or
    /// defer ID extraction to `into_raw_packet()` (`peek_id = false`, avoiding double zlib inflate
    /// on translated / mismatched-compression sessions).
    pub async fn poll_io_mode(&mut self, allow_read: bool, peek_id: bool) -> Result<ConnIoEvent> {
        use tokio::io::AsyncRead;
        if allow_read {
            if let Some(frame) = self.try_read_raw_frame_mode(peek_id)? {
                return Ok(ConnIoEvent::Frame(Some(frame)));
            }
        }
        if self.write_buf.is_empty() {
            self.write_stalled_since = None;
        }
        let read_timeout = self.read_timeout;
        let write_timeout = Duration::from_secs(30);
        let mut read_sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;
        let mut write_sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;

        loop {
            if allow_read && self.read_buf.capacity() - self.read_buf.len() < 4096 {
                self.read_buf.reserve(8192);
            }
            let ev = std::future::poll_fn(|cx| {
                // Always poll both directions in one step. Returning immediately after a
                // successful write would starve C2S movement/combat frames for the whole
                // duration of an S2C chunk burst, so write progress only becomes `Flushed`
                // after the read side has had its chance to report input.
                let mut write_progress = false;
                if !self.write_buf.is_empty() {
                    match Pin::new(&mut self.stream).poll_write(cx, &self.write_buf) {
                        Poll::Ready(Ok(0)) => {
                            return Poll::Ready(Err(anyhow::anyhow!("zero-byte write")));
                        }
                        Poll::Ready(Ok(n)) => {
                            self.write_stalled_since = None;
                            self.write_buf.advance(n);
                            if self.write_buf.is_empty() && self.write_buf.capacity() > 65_536 {
                                self.write_buf = BytesMut::with_capacity(4096);
                            }
                            write_progress = true;
                        }
                        Poll::Ready(Err(e)) => return Poll::Ready(Err(e.into())),
                        Poll::Pending => {
                            let stalled_since = *self.write_stalled_since.get_or_insert_with(Instant::now);
                            let elapsed = stalled_since.elapsed();
                            if elapsed >= write_timeout {
                                return Poll::Ready(Err(anyhow::anyhow!("write timeout")));
                            }
                            let rem = write_timeout - elapsed;
                            let s = write_sleep.get_or_insert_with(|| Box::pin(tokio::time::sleep(rem)));
                            if let Poll::Ready(()) = s.as_mut().poll(cx) {
                                return Poll::Ready(Err(anyhow::anyhow!("write timeout")));
                            }
                        }
                    }
                }
                if allow_read {
                    let prev_len = self.read_buf.len();
                    let spare = self.read_buf.spare_capacity_mut();
                    let cap_len = spare.len().min(16_384);
                    let mut rbuf = tokio::io::ReadBuf::uninit(&mut spare[..cap_len]);
                    match Pin::new(&mut self.stream).poll_read(cx, &mut rbuf) {
                        Poll::Ready(Ok(())) => {
                            let n = rbuf.filled().len();
                            if n == 0 {
                                return Poll::Ready(Ok(None));
                            }
                            self.last_read_at = Instant::now();
                            // SAFETY: `poll_read` initialized `n` bytes in `spare`.
                            unsafe {
                                self.read_buf.set_len(prev_len + n);
                            }
                            if let Some(c) = &mut self.cipher {
                                c.decrypt(&mut self.read_buf[prev_len..]);
                            }
                            // Inbound progress wins over `Flushed`: deliver the C2S frame now
                            // even though this same poll also drained outbound bytes.
                            return Poll::Ready(Ok(Some(n)));
                        }
                        Poll::Ready(Err(e)) => return Poll::Ready(Err(e.into())),
                        Poll::Pending => {
                            let elapsed = self.last_read_at.elapsed();
                            if elapsed >= read_timeout {
                                return Poll::Ready(Err(anyhow::anyhow!("read timeout")));
                            }
                            let rem = read_timeout - elapsed;
                            let s = read_sleep.get_or_insert_with(|| Box::pin(tokio::time::sleep(rem)));
                            if let Poll::Ready(()) = s.as_mut().poll(cx) {
                                return Poll::Ready(Err(anyhow::anyhow!("read timeout")));
                            }
                        }
                    }
                }
                if write_progress {
                    return Poll::Ready(Ok(Some(0usize)));
                }
                Poll::Pending
            })
            .await?;

            match ev {
                None => return Ok(ConnIoEvent::Frame(None)),
                Some(0) => return Ok(ConnIoEvent::Flushed),
                Some(_) => {
                    if let Some(frame) = self.try_read_raw_frame_mode(peek_id)? {
                        return Ok(ConnIoEvent::Frame(Some(frame)));
                    }
                }
            }
        }
    }

    /// Non-blocking parse of one complete wire frame already buffered in `self.read_buf`
    /// without inflating compressed payloads (peeks only the leading VarInt packet ID).
    #[inline]
    pub fn try_read_raw_frame(&mut self) -> Result<Option<RawWireFrame>> {
        self.try_read_raw_frame_mode(true)
    }

    /// Non-blocking parse of one complete wire frame already buffered in `self.read_buf`.
    /// When `peek_id` is `false`, compressed frames skip the partial zlib header inflate and
    /// return `RawWireFrame { id: None, .. }` so `into_raw_packet()` inflates once.
    #[inline]
    pub fn try_read_raw_frame_mode(&mut self, peek_id: bool) -> Result<Option<RawWireFrame>> {
        let Some((hdr_len, frame_len)) = try_read_frame_len(&self.read_buf)? else {
            return Ok(None);
        };
        let total = hdr_len + frame_len;
        if self.read_buf.len() < total {
            return Ok(None);
        }
        let full_wire = self.read_buf.split_to(total).freeze();
        if self.read_buf.is_empty() && self.read_buf.capacity() > 65_536 {
            self.read_buf = BytesMut::with_capacity(8192);
        }
        let body_slice = full_wire.slice(hdr_len..);
        if self.compression_threshold.is_some() {
            let mut cur = body_slice.as_ref();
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
                let consumed = body_slice.len() - cur.len();
                let payload = body_slice.slice(consumed..);
                let mut id_cur = payload.as_ref();
                let id = VarInt::decode(&mut id_cur)?.0;
                let id_len = payload.len() - id_cur.len();
                Ok(Some(RawWireFrame {
                    id: Some(id),
                    wire_frame: full_wire,
                    raw_compressed: None,
                    uncompressed_body: Some(payload.slice(id_len..)),
                }))
            } else {
                let expected_len = data_len as usize;
                if expected_len > MAX_UNCOMPRESSED_LENGTH {
                    bail!("declared uncompressed length {expected_len} exceeds cap");
                }
                if !self.limiter.check(total, expected_len) {
                    bail!("packet rate/byte limit exceeded");
                }
                let consumed = body_slice.len() - cur.len();
                let compressed = body_slice.slice(consumed..);
                let id = if peek_id {
                    Some(peek_compressed_packet_id(&compressed)?)
                } else {
                    None
                };
                Ok(Some(RawWireFrame {
                    id,
                    wire_frame: full_wire,
                    raw_compressed: Some((compressed, expected_len)),
                    uncompressed_body: None,
                }))
            }
        } else {
            if !self.limiter.check(total, body_slice.len()) {
                bail!("packet rate/byte limit exceeded");
            }
            let mut id_cur = body_slice.as_ref();
            let id = VarInt::decode(&mut id_cur)?.0;
            let id_len = body_slice.len() - id_cur.len();
            Ok(Some(RawWireFrame {
                id: Some(id),
                wire_frame: full_wire,
                raw_compressed: None,
                uncompressed_body: Some(body_slice.slice(id_len..)),
            }))
        }
    }

    /// Read one complete wire frame, peeking only its packet ID when compressed.
    pub async fn read_raw_frame(&mut self) -> Result<Option<RawWireFrame>> {
        loop {
            if let Some(frame) = self.try_read_raw_frame()? {
                return Ok(Some(frame));
            }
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
            self.last_read_at = Instant::now();
            if let Some(c) = &mut self.cipher {
                c.decrypt(&mut self.read_buf[prev_len..]);
            }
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
        self.last_read_at = Instant::now();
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
            self.last_read_at = Instant::now();
            if let Some(c) = &mut self.cipher {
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
        self.enqueue_packet(id, body);
        self.flush_all_pending().await
    }

    /// Write multiple packets in one coalesced syscall batch.
    pub async fn write_packets_batch(&mut self, packets: &[(i32, Vec<u8>)]) -> Result<()> {
        if packets.is_empty() {
            return Ok(());
        }
        self.enqueue_packets_batch(packets);
        self.flush_all_pending().await
    }

    pub async fn shutdown(&mut self) {
        let _ = self.stream.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_cipher_frame_matches_encode_frame_with_level() {
        let body = vec![b'B'; 4096];
        for (threshold, level) in [(None, -1), (Some(64), 0), (Some(64), 9), (Some(8192), 6)] {
            let mut expected = Vec::new();
            encode_frame_with_level(11, &body, threshold, level, &mut expected);
            let wire = encode_packet_pre_cipher(11, &body, threshold, level);
            assert_eq!(
                wire.as_ref(),
                expected.as_slice(),
                "threshold={threshold:?} level={level}"
            );
        }
    }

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

    #[tokio::test]
    async fn poll_io_read_progress_wins_during_continuous_outbound_flush() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (accept_res, connect_res) =
            tokio::join!(listener.accept(), tokio::net::TcpStream::connect(addr));
        let (server_sock, _) = accept_res.unwrap();
        let mut client_sock = connect_res.unwrap();

        // Put a complete inbound frame in the socket and wait until the reactor has
        // observed it readable before moving the stream into `McConn`; otherwise this
        // test would race epoll delivery rather than exercising the polling order.
        let mut inbound = Vec::new();
        encode_frame_with_level(21, &[1, 2, 3, 4], None, -1, &mut inbound);
        client_sock.write_all(&inbound).await.unwrap();
        server_sock.readable().await.unwrap();

        let mut conn = McConn::new(
            server_sock,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );

        // Keep outbound bytes queued while the complete inbound frame is already
        // readable. A write-first implementation used to report `Flushed` here forever
        // under sustained S2C traffic, starving C2S movement until the burst ended.
        conn.enqueue_packet(9, &[0xAA; 8192]);

        match conn.poll_io(true).await.unwrap() {
            ConnIoEvent::Frame(Some(frame)) => {
                assert_eq!(frame.id, Some(21));
                let pkt = frame.into_raw_packet().unwrap();
                assert_eq!(pkt.id, 21);
                assert_eq!(pkt.body.as_ref(), &[1, 2, 3, 4]);
            }
            other => panic!("inbound frame must win over outbound flush progress: {other:?}"),
        }
    }

    #[tokio::test]
    async fn poll_io_read_timeout_persists_across_cancellation_and_limiter_errors_propagate() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (accept_res, connect_res) =
            tokio::join!(listener.accept(), tokio::net::TcpStream::connect(addr));
        let (server_sock, _) = accept_res.unwrap();
        let client_sock = connect_res.unwrap();

        // 1. Verify persistent `last_read_at` fires `read timeout` even when `poll_io` is
        // cancelled and re-entered faster than `read_timeout` (simulating 50ms select! wakes).
        let mut conn = McConn::new(
            server_sock,
            Duration::from_millis(120),
            PacketLimiter::unlimited(),
        );
        let mut timed_out = false;
        for _ in 0..10 {
            match tokio::time::timeout(Duration::from_millis(35), conn.poll_io(true)).await {
                Ok(Err(e)) if e.to_string().contains("read timeout") => {
                    timed_out = true;
                    break;
                }
                Ok(other) => panic!("unexpected poll_io result: {other:?}"),
                Err(_) => {
                    // Cancelled by select!-like wake; `last_read_at` must NOT reset.
                }
            }
        }
        assert!(timed_out, "persistent read timeout must fire despite repeated poll_io cancellations");
        drop(client_sock);

        // 2. Verify `try_read_raw_frame` returns `Err` when `PacketLimiter` is exceeded on burst frame 2.
        let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let (accept_res2, connect_res2) =
            tokio::join!(listener2.accept(), tokio::net::TcpStream::connect(addr2));
        let (s2, _) = accept_res2.unwrap();
        let _c2 = connect_res2.unwrap();
        let mut framed = BytesMut::new();
        let mut tmp = Vec::new();
        encode_frame_with_level(5, &[1, 2, 3], None, -1, &mut tmp);
        encode_frame_with_level(5, &[4, 5, 6], None, -1, &mut tmp);
        framed.extend_from_slice(&tmp);
        let mut limited_conn = McConn::with_prefill(
            s2,
            framed,
            Duration::from_secs(5),
            PacketLimiter::new(1, 1, -1, -1), // 1 packet/sec max
        );
        assert!(limited_conn.try_read_raw_frame().unwrap().is_some());
        assert!(
            limited_conn.try_read_raw_frame().is_err(),
            "second frame exceeding PacketLimiter must surface Err so burst loop disconnects"
        );

        // 3. Verify `try_read_raw_frame_mode(false)` skips peeking compressed packet IDs
        //    while `into_raw_packet()` inflates once and recovers exact `(id, body)`.
        let listener3 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr3 = listener3.local_addr().unwrap();
        let (accept_res3, connect_res3) =
            tokio::join!(listener3.accept(), tokio::net::TcpStream::connect(addr3));
        let (s3, _) = accept_res3.unwrap();
        let _c3 = connect_res3.unwrap();
        let body = vec![0x5Au8; 512];
        let mut wire = BytesMut::new();
        let mut tmp3 = Vec::new();
        encode_frame_with_level(77, &body, Some(64), 4, &mut tmp3);
        wire.extend_from_slice(&tmp3);
        let mut comp_conn = McConn::with_prefill(
            s3,
            wire,
            Duration::from_secs(5),
            PacketLimiter::unlimited(),
        );
        comp_conn.set_compression(Some(64));
        let frame = comp_conn
            .try_read_raw_frame_mode(false)
            .unwrap()
            .expect("compressed frame present");
        assert_eq!(frame.id, None, "non-passthrough mode must defer compressed ID peek");
        let pkt = frame.into_raw_packet().unwrap();
        assert_eq!(pkt.id, 77);
        assert_eq!(pkt.body.as_ref(), body.as_slice());
    }
}
