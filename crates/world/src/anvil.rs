//! Anvil region-file I/O (`storage
//! {RegionFile,RegionFileVersion,RegionBitmap}`) and the `ChunkStore`
//! facade the server uses.
//!
//! The store is dimension-scoped: `open` takes the level's
//! `HeightRange` so chunks parse/build at the dimension's section
//! count (the overworld's -64..320, the nether/end's 0..256).
//!
//! Region layout: 8 KiB header (1024 `i32` offsets: `sector << 8 |
//! sector_count`; then 1024 `i32` timestamps), then 4 KiB sectors. Chunk
//! payload: `i32` length (including the version byte), `u8` version/compression
//! id, then the compressed stream. Version ids (RegionFileVersion):
//! 1 gzip, 2 zlib (default), 3 none, 4 lz4-java block stream, 127 custom,
//! `id|128` → payload stored externally in `c.<x>.<z>.mcc` (the 5-byte stub
//! stays in the region file; `.mcc` holds only the raw compressed stream —
//! RegionFile).
//!
//! lz4 (`VERSION_LZ4`) is the `net.jpountz.lz4.LZ4BlockOutputStream` format:
//! per block `LZ4Block` magic (8B), `u8` token (`method | level` — methods
//! 0x10 raw, 0x20 lz4; level encodes `log2(block_size) - 10`), `i32` LE
//! compressed len, `i32` LE original len, `i32` LE xxhash32(original,
//! seed 0x9747b28c); stream ends with an all-zero-length block.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
#[cfg(not(target_arch = "wasm32"))]
use libdeflater::{CompressionLvl, Compressor};
use std::sync::atomic::{AtomicU8, Ordering};
use mc_data::math::ChunkPos;
use rustc_hash::FxHashMap;

use crate::chunk::Chunk;
use crate::nbt_conv::write_chunk_nbt_bytes;

const SECTOR_BYTES: usize = 4096;
const SECTOR_INTS: usize = 1024;
const HEADER_BYTES: usize = 2 * SECTOR_BYTES;
const CHUNK_HEADER_SIZE: usize = 5;
const EXTERNAL_STREAM_FLAG: u8 = 128;
const EXTERNAL_CHUNK_THRESHOLD: usize = 256; // sectors
const LZ4_MAGIC: &[u8; 8] = b"LZ4Block";
const LZ4_HEADER_LEN: usize = 8 + 13;
const LZ4_METHOD_RAW: u8 = 0x10;
const LZ4_METHOD_LZ4: u8 = 0x20;
const LZ4_BLOCK_SIZE_LOG2: u8 = 6; // token level bits: block size = 1 << (10 + level) = 64 KiB
const LZ4_BLOCK_SIZE: usize = 1 << (10 + LZ4_BLOCK_SIZE_LOG2);
const XXHASH_SEED: u32 = 0x9747b28c;

/// Compression the vanilla server writes (`RegionFileVersion.DEFAULT`).
pub const DEFAULT_VERSION: u8 = 2; // zlib

#[derive(Debug, thiserror::Error)]
pub enum AnvilError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("bad region file: {0}")]
    Corrupt(String),
    #[error("nbt error: {0}")]
    Nbt(String),
    #[error("chunk parse error: {0}")]
    Chunk(#[from] crate::nbt_conv::ChunkNbtError),
}

/// `RegionBitmap` — first-fit sector allocator over the file's sectors.
#[derive(Default)]
struct RegionBitmap {
    words: Vec<u64>,
}

impl RegionBitmap {
    fn get(&self, i: usize) -> bool {
        self.words
            .get(i / 64)
            .map(|w| w & (1 << (i % 64)) != 0)
            .unwrap_or(false)
    }

    fn set(&mut self, i: usize, v: bool) {
        if i / 64 >= self.words.len() {
            self.words.resize(i / 64 + 1, 0);
        }
        if v {
            self.words[i / 64] |= 1 << (i % 64);
        } else {
            self.words[i / 64] &= !(1 << (i % 64));
        }
    }

    /// `force(position, size)`.
    fn force(&mut self, start: usize, size: usize) {
        for i in start..start + size {
            self.set(i, true);
        }
    }

    /// `free(position, size)`.
    fn free(&mut self, start: usize, size: usize) {
        for i in start..start + size {
            self.set(i, false);
        }
    }

    /// `allocate(size)` — first contiguous run of `size` clear bits, as in
    /// `RegionBitmap.allocate` (`nextClearBit`/`nextSetBit` scan). Past the
    /// last used bit everything is free, so the scan is over after one
    /// extra probe when no gap fits.
    fn allocate(&mut self, size: usize) -> usize {
        // Highest SET bit; everything strictly after it reads clear.
        let top_set = self
            .words
            .iter()
            .rposition(|&w| w != 0)
            .map(|i| i * 64 + (64 - self.words[i].leading_zeros() as usize))
            .unwrap_or(0);
        let mut current = 0usize;
        loop {
            // nextClearBit(current)
            while current <= top_set && self.get(current) {
                current += 1;
            }
            let free_start = current;
            // nextSetBit(free_start); none follows past top_set.
            let mut free_end = free_start;
            while free_end <= top_set && !self.get(free_end) {
                free_end += 1;
            }
            // Past top_set the run extends unboundedly and always fits.
            if free_end > top_set || free_end - free_start >= size {
                self.force(free_start, size);
                return free_start;
            }
            current = free_end + 1;
        }
    }
}

/// One `.mca` region file (32x32 chunks).
pub struct RegionFile {
    file: File,
    #[allow(dead_code)]
    path: PathBuf,
    external_dir: PathBuf,
    offsets: [i32; SECTOR_INTS],
    timestamps: [i32; SECTOR_INTS],
    used: RegionBitmap,
    /// Compression written on save (always zlib — `RegionFileVersion.DEFAULT`;
    /// the deflate level is [`region_zlib_level`]).
    write_version: u8,
    /// Fixed value for the header timestamp table instead of wall-clock
    /// seconds (`beichen-pregen`'s deterministic export). The table is
    /// write-only in vanilla — `getTimestamp` (`RegionFile`)
    /// stamps it at every write/clear (`RegionFile`) and no
    /// reader consults it — so a fixed value is vanilla-tolerated. `None` is
    /// the live-server behaviour (wall clock, as vanilla).
    fixed_timestamp: Option<i32>,
}

std::thread_local! {
    /// Per-thread reusable buffer holding the 5-byte chunk header + compressed
    /// payload so `RegionFile` handles do not each pin 32 KiB in `RegionCache`.
    static REGION_WRITE_SCRATCH: std::cell::RefCell<Vec<u8>> =
        std::cell::RefCell::new(Vec::new());
    /// Per-thread reusable buffer for coalescing contiguous sector runs in
    /// [`RegionFile::write_compressed_batch`].
    static REGION_BATCH_SCRATCH: std::cell::RefCell<Vec<u8>> =
        std::cell::RefCell::new(Vec::new());
}

#[inline]
fn get_sector_number(offset: i32) -> usize {
    (offset >> 8) as usize & 0xFFFFFF
}

#[inline]
fn get_num_sectors(offset: i32) -> usize {
    (offset & 0xFF) as usize
}

#[inline]
fn size_to_sectors(size: usize) -> usize {
    size.div_ceil(SECTOR_BYTES)
}

fn epoch_seconds() -> i32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i32)
        .unwrap_or(0)
}

/// Fill `buf` from `r` until it is full or the file ends, and return the bytes
/// read. `Interrupted` is retried. Any other error propagates: a failed header
/// read must not look like an empty file, or the next save would overwrite the
/// header and orphan every chunk in the region.
fn read_available<R: Read>(r: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(got)
}

impl RegionFile {
    /// Write the header timestamp table deterministically (`Some(epoch
    /// seconds)`) instead of with the wall clock — see [`Self::fixed_timestamp`].
    pub fn set_fixed_timestamp(&mut self, epoch_seconds: Option<i32>) {
        self.fixed_timestamp = epoch_seconds;
    }

    /// Stamp one header slot (`timestamps.put(offsetIndex, getTimestamp())`,
    /// `RegionFile`).
    fn stamp(&mut self, idx: usize) {
        self.timestamps[idx] = self.fixed_timestamp.unwrap_or_else(epoch_seconds);
    }

    /// Open (creating if `create` and missing) a region file. Always
    /// read-write like vanilla's `RegionFile` ("rw"): callers cache the
    /// handle a load opened and later save through it.
    /// `external_dir` is where oversized `.mcc` chunks live (the region
    /// directory itself).
    pub fn open(path: &Path, external_dir: &Path, create: bool) -> Result<Self, AnvilError> {
        Self::open_retiring(path, external_dir, create, Self::retire_header_slot)
    }

    /// [`Self::open`] with the on-disk retirement of an invalid header slot
    /// injectable, so a test can fail it.
    fn open_retiring(
        path: &Path,
        external_dir: &Path,
        create: bool,
        mut retire: impl FnMut(&mut Self, usize) -> Result<(), AnvilError>,
    ) -> Result<Self, AnvilError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(create)
            .open(path)?;
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::io::AsRawFd;
            // Region files are accessed randomly by 4 KiB sector offsets: suppress
            // kernel sequential page-cache readahead (`FM8`).
            unsafe {
                libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_RANDOM);
            }
        }
        let mut rf = Self {
            file,
            path: path.to_path_buf(),
            external_dir: external_dir.to_path_buf(),
            offsets: [0; SECTOR_INTS],
            timestamps: [0; SECTOR_INTS],
            used: RegionBitmap::default(),
            write_version: DEFAULT_VERSION,
            fixed_timestamp: None,
        };
        rf.used.force(0, 2); // header occupies sectors 0-1
        let file_size = rf.file.metadata()?.len();
        let mut header = [0u8; HEADER_BYTES];
        rf.file.seek(SeekFrom::Start(0))?;
        let read = read_available(&mut rf.file, &mut header)?;
        if read > 0 && read < HEADER_BYTES {
            tracing::warn!("region file {} has truncated header: {read}", path.display());
        }
        for i in 0..SECTOR_INTS {
            rf.offsets[i] = i32::from_be_bytes(header[i * 4..i * 4 + 4].try_into().unwrap());
            rf.timestamps[i] =
                i32::from_be_bytes(header[SECTOR_BYTES + i * 4..SECTOR_BYTES + i * 4 + 4].try_into().unwrap());
        }
        // Vanilla validation (RegionFile).
        for i in 0..SECTOR_INTS {
            let offset = rf.offsets[i];
            if offset == 0 {
                continue;
            }
            let sector = get_sector_number(offset);
            let count = get_num_sectors(offset);
            if sector < 2 {
                tracing::warn!("{}: sector {sector} at index {i} overlaps header", path.display());
                rf.offsets[i] = 0;
            } else if count == 0 {
                tracing::warn!("{}: zero-size sector at index {i}", path.display());
                rf.offsets[i] = 0;
            } else if sector * SECTOR_BYTES > file_size as usize {
                tracing::warn!("{}: sector {sector} out of bounds at index {i}", path.display());
                rf.offsets[i] = 0;
            } else {
                rf.used.force(sector, count);
                continue;
            }
            // Vanilla's next write rewrites the complete header
            // (`RegionFile`), permanently retiring
            // every slot zeroed by the constructor. `patch_header_words`
            // writes only the chunk being saved, so retire the invalid word
            // now: an out-of-bounds slot could otherwise become valid when a
            // later allocation extends the file and alias that live chunk's
            // sectors. Best effort: vanilla's constructor never fails on a
            // bad slot (`RegionFile`), and failing the open would
            // make the caller regenerate every chunk of a readable region
            // over its valid data. The slot stays zeroed in memory.
            if let Err(e) = retire(&mut rf, i) {
                tracing::warn!("{}: could not retire invalid header slot {i}: {e}", path.display());
            }
        }
        Ok(rf)
    }

    /// Zero header word `idx` on disk (`pwrite`, cursor untouched).
    fn retire_header_slot(&mut self, idx: usize) -> Result<(), AnvilError> {
        self.write_at((idx * 4) as u64, &0i32.to_be_bytes())
    }

    fn external_chunk_path(external_dir: &Path, pos: ChunkPos) -> PathBuf {
        external_dir.join(format!("c.{}.{}.mcc", pos.x, pos.z))
    }

    #[inline]
    fn offset_index(pos: ChunkPos) -> usize {
        (pos.x & 31) as usize + (pos.z & 31) as usize * 32
    }

    /// `hasChunk` — offset slot occupied (no payload validation).
    pub fn has_chunk(&self, pos: ChunkPos) -> bool {
        self.offsets[Self::offset_index(pos)] != 0
    }
}


/// Per-worker scratch for [`RegionFile::read_chunk`]: the raw sector buffer,
/// the decompressed payload buffer and the zlib inflater are all reused
/// across chunks, so an ordinary load allocates nothing (the way vanilla's
/// `IOWorker` reuses its `RegionFile` handle; `RegionFileVersion.VERSION_DEFLATE`
/// is the default stream). One per `ChunkIo` worker / `ChunkStore`.
pub struct ReadScratch {
    /// Raw sector bytes read off disk (includes the 5-byte chunk header).
    sectors: Vec<u8>,
    /// Decompressed NBT payload of the last chunk read.
    payload: Vec<u8>,
    /// zlib inflater reused across chunks (`inflater.reset(true)`).
    zlib: flate2::Decompress,
}

impl ReadScratch {
    pub fn new() -> Self {
        ReadScratch {
            sectors: Vec::new(),
            payload: Vec::new(),
            zlib: flate2::Decompress::new(true),
        }
    }
}

impl Default for ReadScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl RegionFile {
    /// Read a chunk's decompressed NBT payload into `scratch.payload`
    /// (or a borrow of `scratch.sectors` for the uncompressed form).
    /// `Ok(None)` = not present (mirrors `getChunkDataInputStream` → null).
    /// The returned bytes are overwritten by the next `read_chunk` on the
    /// same scratch — decode them before the next read.
    pub fn read_chunk<'a>(
        &mut self,
        pos: ChunkPos,
        scratch: &'a mut ReadScratch,
    ) -> Result<Option<&'a [u8]>, AnvilError> {
        Self::read_at_offset(
            &mut self.file,
            &self.external_dir,
            pos,
            self.offsets[Self::offset_index(pos)],
            scratch,
        )
    }

    /// Unlike `read_chunk`, this handle is not the writer. Fetch the
    /// slot immediately before reading its payload, not at region open.
    fn read_chunk_fresh<'a>(
        file: &mut File,
        external_dir: &Path,
        pos: ChunkPos,
        scratch: &'a mut ReadScratch,
    ) -> Result<Option<&'a [u8]>, AnvilError> {
        let mut offset = [0; 4];
        file.seek(SeekFrom::Start((Self::offset_index(pos) * 4) as u64))?;
        match file.read_exact(&mut offset) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        let offset = i32::from_be_bytes(offset);
        if get_sector_number(offset) < 2 || get_num_sectors(offset) == 0 {
            return Ok(None);
        }
        Self::read_at_offset(file, external_dir, pos, offset, scratch)
    }

    fn read_at_offset<'a>(
        file: &mut File,
        external_dir: &Path,
        pos: ChunkPos,
        offset: i32,
        scratch: &'a mut ReadScratch,
    ) -> Result<Option<&'a [u8]>, AnvilError> {
        if offset == 0 {
            return Ok(None);
        }
        let sector = get_sector_number(offset);
        let count = get_num_sectors(offset);
        // Vanilla allocates the full slice and `read`s it, treating a short
        // read as truncation (`remaining() < 5` / `< streamLength` → null).
        // `read_exact` would turn those into hard errors instead.
        scratch.sectors.clear();
        scratch.sectors.resize(count * SECTOR_BYTES, 0);
        file.seek(SeekFrom::Start((sector * SECTOR_BYTES) as u64))?;
        let mut got = 0usize;
        while got < scratch.sectors.len() {
            match file.read(&mut scratch.sectors[got..])? {
                0 => break,
                n => got += n,
            }
        }
        scratch.sectors.truncate(got);
        if scratch.sectors.len() < CHUNK_HEADER_SIZE {
            return Ok(None);
        }
        let length = i32::from_be_bytes(scratch.sectors[0..4].try_into().unwrap());
        let version = scratch.sectors[4];
        if length == 0 {
            tracing::warn!("chunk ({}, {}) allocated but empty", pos.x, pos.z);
            return Ok(None);
        }
        let stream_len = length as usize - 1;
        if version & EXTERNAL_STREAM_FLAG != 0 {
            // External `.mcc` — stream is the whole file; reuse the sector
            // buffer to hold it.
            let real_version = version & !EXTERNAL_STREAM_FLAG;
            let path = Self::external_chunk_path(external_dir, pos);
            scratch.sectors.clear();
            File::open(&path)?.read_to_end(&mut scratch.sectors)?;
            let ReadScratch { sectors, payload, zlib } = scratch;
            return decompress_into(sectors, real_version, payload, zlib).map(Some);
        }
        if stream_len > scratch.sectors.len() - CHUNK_HEADER_SIZE {
            tracing::warn!(
                "chunk ({}, {}) truncated: expected {stream_len} bytes",
                pos.x,
                pos.z
            );
            return Ok(None);
        }
        let ReadScratch { sectors, payload, zlib } = scratch;
        decompress_into(
            &sectors[CHUNK_HEADER_SIZE..CHUNK_HEADER_SIZE + stream_len],
            version,
            payload,
            zlib,
        )
        .map(Some)
    }

    /// Write a chunk payload (already-compressed bytes NOT expected — pass
    /// the raw serialized NBT; compression happens here, zlib by default
    /// like `RegionFileVersion.DEFAULT`).
    pub fn write_chunk(&mut self, pos: ChunkPos, nbt_payload: &[u8]) -> Result<(), AnvilError> {
        REGION_WRITE_SCRATCH.with(|cell| {
            let mut buf = cell.borrow_mut();
            compress_zlib_framed_into(nbt_payload, self.write_version, region_zlib_level(), &mut buf);
            self.write_bytes(pos, &buf)
        })
    }

    /// Write an already zlib-compressed chunk NBT payload (canonical region level)
    /// into the region file with identical framing and header updates as [`Self::write_chunk`].
    pub fn write_compressed_chunk(
        &mut self,
        pos: ChunkPos,
        compressed: &[u8],
    ) -> Result<(), AnvilError> {
        REGION_WRITE_SCRATCH.with(|cell| {
            let mut buf = cell.borrow_mut();
            buf.clear();
            buf.reserve(CHUNK_HEADER_SIZE + compressed.len());
            // length covers version byte + payload (ChunkBuffer.close).
            let stream_len = (compressed.len() + 1) as i32;
            buf.extend_from_slice(&stream_len.to_be_bytes());
            buf.push(self.write_version);
            buf.extend_from_slice(compressed);
            self.write_bytes(pos, &buf)
        })
    }

    /// Batch-write already zlib-compressed chunk payloads belonging to this
    /// region file: allocates all sectors, coalesces contiguous sector runs
    /// into single `write_all` syscalls, and flushes the full 8 KiB header in
    /// one positioned write instead of `2 * N` per-chunk header patches.
    pub fn write_compressed_batch(
        &mut self,
        chunks: &[(ChunkPos, &[u8])],
    ) -> Result<(), AnvilError> {
        if chunks.is_empty() {
            return Ok(());
        }
        if chunks.len() == 1 {
            return self.write_compressed_chunk(chunks[0].0, chunks[0].1);
        }
        struct Planned<'a> {
            new_sector: usize,
            sectors_needed: usize,
            old_sector: usize,
            old_count: usize,
            compressed: &'a [u8],
        }
        let mut planned: Vec<Planned<'_>> = Vec::with_capacity(chunks.len());
        let mut any_header_dirty = false;
        for &(pos, compressed) in chunks {
            let total_len = CHUNK_HEADER_SIZE + compressed.len();
            let sectors_needed = size_to_sectors(total_len);
            if sectors_needed >= EXTERNAL_CHUNK_THRESHOLD {
                self.write_compressed_chunk(pos, compressed)?;
                continue;
            }
            let idx = Self::offset_index(pos);
            let old_offset = self.offsets[idx];
            let old_sector = get_sector_number(old_offset);
            let old_count = get_num_sectors(old_offset);
            let new_sector = self.used.allocate(sectors_needed);
            self.offsets[idx] = ((new_sector << 8) | sectors_needed) as i32;
            self.stamp(idx);
            any_header_dirty = true;
            planned.push(Planned {
                new_sector,
                sectors_needed,
                old_sector,
                old_count,
                compressed,
            });
        }
        if planned.is_empty() {
            return Ok(());
        }
        // Coalesce contiguous runs of newly allocated sectors into single positioned
        // writes (`pwrite`) using a reusable TLS scratch buffer.
        planned.sort_unstable_by_key(|p| p.new_sector);
        let mut header_written = false;
        REGION_BATCH_SCRATCH.with(|cell| -> Result<(), AnvilError> {
            let mut run_buf = cell.borrow_mut();
            let mut i = 0usize;
            while i < planned.len() {
                let run_start = planned[i].new_sector;
                let mut run_end = run_start + planned[i].sectors_needed;
                let mut j = i + 1;
                while j < planned.len() && planned[j].new_sector == run_end {
                    run_end += planned[j].sectors_needed;
                    j += 1;
                }
                // Fresh region batch starting at sector 2 with a single contiguous run:
                // emit `[8 KiB header | sectors 2..run_end]` in one single `pwrite(0)`.
                let prepend_header =
                    any_header_dirty && !header_written && i == 0 && j == planned.len() && run_start == 2;
                let header_extra = if prepend_header { HEADER_BYTES } else { 0 };
                let total_bytes = header_extra + (run_end - run_start) * SECTOR_BYTES;
                run_buf.clear();
                run_buf.reserve(total_bytes);
                if prepend_header {
                    let mut header = [0u8; HEADER_BYTES];
                    for idx in 0..SECTOR_INTS {
                        header[idx * 4..idx * 4 + 4]
                            .copy_from_slice(&self.offsets[idx].to_be_bytes());
                        header[SECTOR_BYTES + idx * 4..SECTOR_BYTES + idx * 4 + 4]
                            .copy_from_slice(&self.timestamps[idx].to_be_bytes());
                    }
                    run_buf.extend_from_slice(&header);
                    header_written = true;
                }
                for p in &planned[i..j] {
                    let stream_len = (p.compressed.len() + 1) as i32;
                    run_buf.extend_from_slice(&stream_len.to_be_bytes());
                    run_buf.push(self.write_version);
                    run_buf.extend_from_slice(p.compressed);
                    let padded = p.sectors_needed * SECTOR_BYTES;
                    let written = CHUNK_HEADER_SIZE + p.compressed.len();
                    if written < padded {
                        let new_len = run_buf.len() + (padded - written);
                        run_buf.resize(new_len, 0);
                    }
                }
                let offset = if prepend_header {
                    0
                } else {
                    (run_start * SECTOR_BYTES) as u64
                };
                self.write_at(offset, &run_buf)?;
                i = j;
            }
            // Cap retained TLS capacity so giant offline batches do not pin multi-MiB forever.
            if run_buf.capacity() > 4 * 1024 * 1024 {
                run_buf.clear();
                run_buf.shrink_to(256 * 1024);
            }
            Ok(())
        })?;
        for p in &planned {
            if p.old_sector != 0 {
                self.used.free(p.old_sector, p.old_count);
            }
        }
        if any_header_dirty && !header_written {
            let mut header = [0u8; HEADER_BYTES];
            for idx in 0..SECTOR_INTS {
                header[idx * 4..idx * 4 + 4].copy_from_slice(&self.offsets[idx].to_be_bytes());
                header[SECTOR_BYTES + idx * 4..SECTOR_BYTES + idx * 4 + 4]
                    .copy_from_slice(&self.timestamps[idx].to_be_bytes());
            }
            self.write_at(0, &header)?;
        }
        Ok(())
    }

    /// `RegionFile.write` (RegionFile).
    fn write_bytes(&mut self, pos: ChunkPos, data: &[u8]) -> Result<(), AnvilError> {
        let idx = Self::offset_index(pos);
        let old_offset = self.offsets[idx];
        let old_sector = get_sector_number(old_offset);
        let old_count = get_num_sectors(old_offset);

        let mut sectors_needed = size_to_sectors(data.len());
        let new_sector;
        let mut external = false;
        if sectors_needed >= EXTERNAL_CHUNK_THRESHOLD {
            // Oversized → external .mcc + 1-sector stub
            // (RegionFile).
            let stub = [0u8, 0, 0, 1, self.write_version | EXTERNAL_STREAM_FLAG];
            sectors_needed = 1;
            new_sector = self.used.allocate(sectors_needed);
            self.write_external(pos, &data[CHUNK_HEADER_SIZE..])?;
            self.file
                .seek(SeekFrom::Start((new_sector * SECTOR_BYTES) as u64))?;
            self.file.write_all(&stub)?;
            external = true;
        } else {
            new_sector = self.used.allocate(sectors_needed);
            self.file
                .seek(SeekFrom::Start((new_sector * SECTOR_BYTES) as u64))?;
            self.file.write_all(data)?;
        }
        let _ = external;
        self.offsets[idx] = ((new_sector << 8) | sectors_needed) as i32;
        self.stamp(idx);
        self.patch_header_words(idx)?;
        if old_sector != 0 {
            self.used.free(old_sector, old_count);
        }
        Ok(())
    }

    /// `writeToExternalFile` — payload only (the 5-byte header is stripped);
    /// written via temp file + rename (RegionFile).
    fn write_external(&self, pos: ChunkPos, stream: &[u8]) -> Result<(), AnvilError> {
        let target = Self::external_chunk_path(&self.external_dir, pos);
        let tmp = self.external_dir.join(format!("tmp-{}.{}.mcc", pos.x, pos.z));
        {
            let mut f = File::create(&tmp)?;
            f.write_all(stream)?;
        }
        std::fs::rename(&tmp, &target)?;
        Ok(())
    }

    /// `writeAll` of just this chunk's two header words: the 4-byte offset
    /// slot at `idx * 4` and the 4-byte timestamp at `4096 + idx * 4`
    /// (`RegionFile.write` ends in `header.set(pos, offset)` +
    /// `setTimestamp`, `RegionFile` — two 4-byte writes, not
    /// an 8 KiB rewrite). The rest of the header is already on disk: `open`
    /// either read it into the tables or the file is fresh, where the
    /// untouched bytes read back as zeros just like a full write of the
    /// zeroed table would leave them. Positioned writes, so the data
    /// cursor is untouched; the bytes on disk stay identical to the old
    /// full-header rewrite.
    fn patch_header_words(&mut self, idx: usize) -> Result<(), AnvilError> {
        let offset = self.offsets[idx].to_be_bytes();
        let timestamp = self.timestamps[idx].to_be_bytes();
        self.write_at(idx as u64 * 4, &offset)?;
        self.write_at((SECTOR_BYTES + idx * 4) as u64, &timestamp)?;
        Ok(())
    }

    /// `pwrite` — write `data` at `pos` without moving the read/write
    /// cursor (vanilla's `FileChannel.write(ByteBuffer, long)`).
    fn write_at(&mut self, pos: u64, data: &[u8]) -> Result<(), AnvilError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            self.file.write_all_at(data, pos)?;
        }
        #[cfg(not(unix))]
        {
            self.file.seek(SeekFrom::Start(pos))?;
            self.file.write_all(data)?;
        }
        Ok(())
    }

    /// `close`'s tail padding, without the close (`RegionFile`):
    /// extend the file to a sector boundary.
    fn pad_to_sector(&mut self) -> Result<(), AnvilError> {
        let size = self.file.metadata()?.len() as usize;
        let padded = size_to_sectors(size) * SECTOR_BYTES;
        if size != padded {
            self.file.seek(SeekFrom::Start((padded - 1) as u64))?;
            self.file.write_all(&[0])?;
        }
        Ok(())
    }

    /// `RegionFile.flush` (`RegionFile` → `file.force(true)`):
    /// fsync the open handle without closing it — `RegionFileStorage.flush`
    /// syncs every cached region this way (`IOWorker.synchronize`), so the
    /// handle and its parsed header survive the flush. `sync_data` flushes
    /// the data plus the metadata a data read needs (the file length);
    /// padding to a sector boundary stays a `close` job, exactly like
    /// vanilla (`close`, `RegionFile`).
    pub fn sync(&mut self) -> Result<(), AnvilError> {
        self.file.sync_data()?;
        Ok(())
    }

    /// `clear` — drop the chunk slot and free its sectors.
    pub fn clear(&mut self, pos: ChunkPos) -> Result<(), AnvilError> {
        let idx = Self::offset_index(pos);
        let offset = self.offsets[idx];
        if offset != 0 {
            self.offsets[idx] = 0;
            self.stamp(idx);
            self.patch_header_words(idx)?;
            let _ = std::fs::remove_file(Self::external_chunk_path(&self.external_dir, pos));
            self.used.free(get_sector_number(offset), get_num_sectors(offset));
        }
        Ok(())
    }

    /// `close` — pad to a full sector + sync (RegionFile).
    pub fn close(mut self) -> Result<(), AnvilError> {
        self.pad_to_sector()?;
        self.file.sync_all()?;
        Ok(())
    }
}

/// `RegionFileStorage.regionCache` (`RegionFileStorage,
/// 62-71`): one LRU of open region handles per directory, capped at
/// [`Self::CAP`]. Opening beyond the cap closes the least-recently-used
/// handle (`removeLast` + `close`, which pads and fsyncs it,
/// `RegionFile`); `sync_all`/`close_all` keep the handles for
/// the next access instead of cycling them.
///
/// Owns the `dir` the handles live under so every owner of a private
/// region set (chunkio/entityio workers, `ChunkStore`, the pregen export)
/// shares the "one `RegionFile` per file, one writer at a time" rule.
use std::sync::atomic::AtomicUsize;

static DEFAULT_REGION_CACHE_CAP: AtomicUsize = AtomicUsize::new(RegionCache::CAP);

pub struct RegionCache {
    dir: PathBuf,
    files: FxHashMap<(i32, i32), RegionFile>,
    /// Oldest → newest access (eviction victim is `pop_front`), vanilla's
    /// `getAndMoveToFirst`/`removeLast` over its linked map.
    recency: VecDeque<(i32, i32)>,
    cap: usize,
}

impl RegionCache {
    /// `MAX_CACHE_SIZE` (`RegionFileStorage`).
    pub const CAP: usize = 256;

    /// Set the default cache capacity for newly created [`RegionCache`]
    /// instances (Paper `paper-global.misc.region-file-cache-size`).
    pub fn set_default_cap(cap: usize) {
        DEFAULT_REGION_CACHE_CAP.store(cap.max(1), Ordering::Relaxed);
    }

    /// Current default capacity used by [`RegionCache::new`].
    pub fn default_cap() -> usize {
        DEFAULT_REGION_CACHE_CAP.load(Ordering::Relaxed).max(1)
    }

    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::with_cap(dir, Self::default_cap())
    }

    pub fn with_cap(dir: impl Into<PathBuf>, cap: usize) -> Self {
        Self {
            dir: dir.into(),
            files: FxHashMap::default(),
            recency: VecDeque::new(),
            cap: cap.max(1),
        }
    }

    fn touch(&mut self, key: (i32, i32)) {
        if let Some(i) = self.recency.iter().position(|k| *k == key) {
            self.recency.remove(i);
        }
        self.recency.push_back(key);
    }

    /// `getRegionFile`: cached handle (`getAndMoveToFirst`), else open (or
    /// create) the file and insert it MRU, evicting the LRU handle at the
    /// cap (`cache` + `removeLast().close()`). `Ok(None)` = the file does
    /// not exist, `create` was not asked for, and no handle is cached.
    pub fn get_or_open(
        &mut self,
        key: (i32, i32),
        create: bool,
    ) -> Result<Option<&mut RegionFile>, AnvilError> {
        if self.files.contains_key(&key) {
            self.touch(key);
            return Ok(self.files.get_mut(&key));
        }
        let path = self.dir.join(format!("r.{}.{}.mca", key.0, key.1));
        if !create && !path.exists() {
            return Ok(None);
        }
        let rf = RegionFile::open(&path, &self.dir, create)?;
        self.files.insert(key, rf);
        self.recency.push_back(key);
        while self.files.len() > self.cap {
            let Some(victim) = self.recency.pop_front() else {
                break;
            };
            if let Some(rf) = self.files.remove(&victim)
                && let Err(e) = rf.close()
            {
                tracing::warn!("region cache evict {victim:?}: {e}");
            }
        }
        Ok(self.files.get_mut(&key))
    }

    /// `flush` (`RegionFileStorage`): `sync_data` every
    /// open handle — the files stay open, unpadded (close pads).
    pub fn sync_all(&mut self) -> Result<(), AnvilError> {
        for rf in self.files.values_mut() {
            rf.sync()?;
        }
        Ok(())
    }

    /// `close` (`RegionFileStorage`): pad + `sync_all` + drop
    /// every handle, emptying the cache. Errors are logged, as the old
    /// `close_all` drain did.
    pub fn close_all(&mut self) {
        for (_, rf) in self.files.drain() {
            if let Err(e) = rf.close() {
                tracing::warn!("region close failed: {e}");
            }
        }
        self.recency.clear();
    }

    /// Open handles right now (diagnostics/tests).
    pub fn len(&self) -> usize {
        self.files.len()
    }
}

/// Decompress one chunk payload into `out`, reusing `zlib`'s inflater state
/// for the default (`VERSION_DEFLATE`) form. Version 3 (uncompressed)
/// borrows `data` straight — no copy. `out` is returned by reference so
/// version 3 can alias `data` instead.
fn decompress_into<'a>(
    data: &'a [u8],
    version: u8,
    out: &'a mut Vec<u8>,
    zlib: &mut flate2::Decompress,
) -> Result<&'a [u8], AnvilError> {
    match version {
        1 => {
            out.clear();
            GzDecoder::new(data).read_to_end(out)?;
            Ok(out)
        }
        2 => {
            inflate_zlib(zlib, data, out)?;
            Ok(out)
        }
        3 => Ok(data),
        4 => {
            decompress_lz4_into(data, out)?;
            Ok(out)
        }
        127 => Err(AnvilError::Corrupt(
            "custom region compression is unsupported".into(),
        )),
        v => Err(AnvilError::Corrupt(format!("unknown compression id {v}"))),
    }
}

#[cfg(test)]
fn decompress(data: &[u8], version: u8) -> Result<Vec<u8>, AnvilError> {
    let mut out = Vec::new();
    let mut scratch_zlib = flate2::Decompress::new(true);
    Ok(decompress_into(data, version, &mut out, &mut scratch_zlib)?.to_vec())
}

/// `InflaterInputStream.read` over the whole input, mirroring
/// `flate2::zio::read`'s semantics on a single non-resizable buffer:
/// `InvalidInput` on a corrupt stream, `UnexpectedEof` when the stream is
/// incomplete, trailing bytes ignored once the stream ends. `zlib` is reset
/// and reused (same backend and level handling as `ZlibDecoder::new`).
fn inflate_zlib(
    zlib: &mut flate2::Decompress,
    data: &[u8],
    out: &mut Vec<u8>,
) -> Result<(), std::io::Error> {
    use flate2::{FlushDecompress, Status};
    zlib.reset(true);
    out.clear();
    out.reserve(data.len().saturating_mul(3).max(64 * 1024));
    let mut input = data;
    loop {
        if out.capacity() - out.len() < 64 * 1024 {
            out.reserve(128 * 1024);
        }
        let (before_in, before_out) = (zlib.total_in(), zlib.total_out());
        let status = zlib
            .decompress_vec(input, out, FlushDecompress::None)
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "corrupt deflate stream")
            })?;
        let consumed = (zlib.total_in() - before_in) as usize;
        let produced = (zlib.total_out() - before_out) as usize;
        input = &input[consumed..];
        match status {
            Status::Ok | Status::BufError => {
                if produced == 0 {
                    if consumed == 0 {
                        return Err(if input.is_empty() {
                            // `zio::read` at EOF: "incomplete deflate stream".
                            std::io::Error::new(
                                std::io::ErrorKind::UnexpectedEof,
                                "incomplete deflate stream",
                            )
                        } else {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "corrupt deflate stream",
                            )
                        });
                    }
                }
            }
            Status::StreamEnd => return Ok(()),
        }
    }
}

/// `LZ4BlockInputStream` decode — see module docs for the format.
fn decompress_lz4_into(data: &[u8], out: &mut Vec<u8>) -> Result<(), AnvilError> {
    out.clear();
    let mut p = 0usize;
    loop {
        if p >= data.len() {
            break; // EOF without stop block is tolerated at EOF boundary
        }
        if data.len() - p < LZ4_HEADER_LEN {
            return Err(AnvilError::Corrupt("lz4 block header truncated".into()));
        }
        if &data[p..p + 8] != LZ4_MAGIC {
            return Err(AnvilError::Corrupt("lz4 block magic mismatch".into()));
        }
        let token = data[p + 8];
        let method = token & 0xF0;
        let compressed_len = i32::from_le_bytes(data[p + 9..p + 13].try_into().unwrap());
        let original_len = i32::from_le_bytes(data[p + 13..p + 17].try_into().unwrap());
        let check = i32::from_le_bytes(data[p + 17..p + 21].try_into().unwrap());
        // Negative lengths, and lengths past the block size the token's level
        // names (`1 << (10 + level)`), are corrupt. They are rejected before any
        // cast or allocation; `LZ4BlockInputStream` bounds the same way.
        let (Ok(compressed_len), Ok(original_len)) =
            (usize::try_from(compressed_len), usize::try_from(original_len))
        else {
            return Err(AnvilError::Corrupt("lz4 negative block length".into()));
        };
        if original_len > 1usize << (10 + usize::from(token & 0x0F)) {
            return Err(AnvilError::Corrupt("lz4 block longer than its block size".into()));
        }
        p += LZ4_HEADER_LEN;
        if original_len == 0 && compressed_len == 0 {
            break; // stop block
        }
        if compressed_len > data.len() - p {
            return Err(AnvilError::Corrupt("lz4 block truncated".into()));
        }
        let block = &data[p..p + compressed_len];
        p += compressed_len;
        let decoded;
        let bytes = match method {
            LZ4_METHOD_RAW => {
                if compressed_len != original_len {
                    return Err(AnvilError::Corrupt("lz4 raw length mismatch".into()));
                }
                block
            }
            LZ4_METHOD_LZ4 => {
                decoded = lz4_flex::block::decompress(block, original_len)
                    .map_err(|e| AnvilError::Corrupt(format!("lz4 decompress: {e}")))?;
                if decoded.len() != original_len {
                    return Err(AnvilError::Corrupt("lz4 original length mismatch".into()));
                }
                decoded.as_slice()
            }
            _ => return Err(AnvilError::Corrupt("lz4 unknown method".into())),
        };
        // Raw blocks carry the same checksum as compressed ones.
        if xxhash_rust::xxh32::xxh32(bytes, XXHASH_SEED) as i32 != check {
            return Err(AnvilError::Corrupt("lz4 checksum mismatch".into()));
        }
        out.extend_from_slice(bytes);
    }
    Ok(())
}
/// `LZ4BlockOutputStream` encoder (used only if a caller explicitly requests
/// lz4 writes; `write_chunk` always uses zlib like vanilla default).
pub fn compress_lz4_stream(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for chunk in data.chunks(LZ4_BLOCK_SIZE) {
        let check = xxhash_rust::xxh32::xxh32(chunk, XXHASH_SEED) as i32;
        let compressed = lz4_flex::block::compress(chunk);
        let (method, payload) = if compressed.len() >= chunk.len() {
            (LZ4_METHOD_RAW, chunk.to_vec())
        } else {
            (LZ4_METHOD_LZ4, compressed)
        };
        out.extend_from_slice(LZ4_MAGIC);
        out.push(method | LZ4_BLOCK_SIZE_LOG2);
        out.extend_from_slice(&(payload.len() as i32).to_le_bytes());
        out.extend_from_slice(&(chunk.len() as i32).to_le_bytes());
        out.extend_from_slice(&check.to_le_bytes());
        out.extend_from_slice(&payload);
    }
    // Terminating empty block.
    out.extend_from_slice(LZ4_MAGIC);
    out.push(LZ4_METHOD_RAW | LZ4_BLOCK_SIZE_LOG2);
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out
}

/// Environment variable read once to pick the region-save zlib level (`0..=9`).
pub const REGION_ZLIB_LEVEL_ENV: &str = "BEICHEN_REGION_ZLIB_LEVEL";
/// Default region-save zlib level: level 3 cuts deflate CPU by ~45% over
/// level 6 with <2% disk overhead while remaining 100% standard zlib (all
/// vanilla and BeichenMC readers inflate any level 0..=9).
pub const DEFAULT_REGION_ZLIB_LEVEL: u32 = 3;
const REGION_LEVEL_UNSET: u8 = u8::MAX;
static REGION_ZLIB_LEVEL: AtomicU8 = AtomicU8::new(REGION_LEVEL_UNSET);

/// The zlib level region saves use. First call resolves
/// [`REGION_ZLIB_LEVEL_ENV`] (invalid values fall back to
/// [`DEFAULT_REGION_ZLIB_LEVEL`]); later calls are one relaxed atomic load.
#[inline]
pub fn region_zlib_level() -> u32 {
    let v = REGION_ZLIB_LEVEL.load(Ordering::Relaxed);
    if v != REGION_LEVEL_UNSET {
        return u32::from(v);
    }
    let l = std::env::var(REGION_ZLIB_LEVEL_ENV)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|l| *l <= 9)
        .unwrap_or(DEFAULT_REGION_ZLIB_LEVEL);
    REGION_ZLIB_LEVEL.store(l as u8, Ordering::Relaxed);
    l
}

/// Override the region-save zlib level (clamped to `9`). Applies to chunks
/// written after the call; already-written chunks are untouched.
pub fn set_region_zlib_level(level: u32) {
    REGION_ZLIB_LEVEL.store(level.min(9) as u8, Ordering::Relaxed);
}

/// Apply a profile-configured region-save zlib level unless the operator
/// explicitly set [`REGION_ZLIB_LEVEL_ENV`] in the process environment.
pub fn set_region_zlib_level_default(level: u32) {
    if std::env::var_os(REGION_ZLIB_LEVEL_ENV).is_some() {
        let _ = region_zlib_level();
        return;
    }
    set_region_zlib_level(level);
}

// Whole-buffer RFC 1950 zlib compressor (`libdeflater`) reused per thread:
// 2.2x-3.0x faster than streaming `zlib-rs` with identical standard `.mca` framing.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn libdeflate_level(want: u32) -> CompressionLvl {
    CompressionLvl::new(want.min(12) as i32).unwrap_or_default()
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static REGION_COMPRESSOR: std::cell::RefCell<(u32, Compressor)> = {
        let level = region_zlib_level();
        std::cell::RefCell::new((level, Compressor::new(libdeflate_level(level))))
    };
}

fn compress_zlib(data: &[u8]) -> Vec<u8> {
    compress_zlib_at(data, region_zlib_level())
}

#[cfg(not(target_arch = "wasm32"))]
fn compress_zlib_at(data: &[u8], want: u32) -> Vec<u8> {
    REGION_COMPRESSOR.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (applied, comp) = &mut *guard;
        if want != *applied {
            *comp = Compressor::new(libdeflate_level(want));
            *applied = want;
        }
        let max_len = comp.zlib_compress_bound(data.len());
        let mut out = vec![0u8; max_len];
        let written = comp
            .zlib_compress(data, &mut out)
            .expect("libdeflater zlib_compress_bound is always sufficient");
        out.truncate(written);
        out
    })
}

#[cfg(target_arch = "wasm32")]
fn compress_zlib_at(data: &[u8], want: u32) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(want.min(9)));
    enc.write_all(data).expect("zlib compress");
    enc.finish().expect("zlib finish")
}

/// Compress `data` directly into `out` prefixed with the 5-byte Anvil chunk header
/// (4-byte big-endian `compressed.len() + 1`, 1-byte `write_version`), reusing `out`'s
/// allocation with zero intermediate copies.
#[cfg(not(target_arch = "wasm32"))]
fn compress_zlib_framed_into(data: &[u8], write_version: u8, want: u32, out: &mut Vec<u8>) {
    REGION_COMPRESSOR.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (applied, comp) = &mut *guard;
        if want != *applied {
            *comp = Compressor::new(libdeflate_level(want));
            *applied = want;
        }
        let max_len = comp.zlib_compress_bound(data.len());
        out.clear();
        out.resize(CHUNK_HEADER_SIZE + max_len, 0);
        out[4] = write_version;
        let written = comp
            .zlib_compress(data, &mut out[CHUNK_HEADER_SIZE..])
            .expect("libdeflater zlib_compress_bound is always sufficient");
        out.truncate(CHUNK_HEADER_SIZE + written);
        let stream_len = (written + 1) as i32;
        out[0..4].copy_from_slice(&stream_len.to_be_bytes());
    });
}

#[cfg(target_arch = "wasm32")]
fn compress_zlib_framed_into(data: &[u8], write_version: u8, want: u32, out: &mut Vec<u8>) {
    let compressed = compress_zlib_at(data, want);
    out.clear();
    let stream_len = (compressed.len() + 1) as i32;
    out.extend_from_slice(&stream_len.to_be_bytes());
    out.push(write_version);
    out.extend_from_slice(&compressed);
}

/// `RegionFileStorage`-style facade: `open` on the world dir (or the
/// dimension dir / region dir itself), `load`/`save` by `ChunkPos`.
/// Blocking I/O — call from a worker pool, never the tick thread.
///
/// The store is bound to one dimension's `HeightRange`: chunks read
/// back from its regions are built at that range's section count, and
/// saves write the matching `yPos`/section list.
pub struct ChunkStore {
    region_dir: PathBuf,
    range: crate::chunk::HeightRange,
    files: RegionCache,
    /// Propagated to every region file this store writes through
    /// (`RegionFile::set_fixed_timestamp`).
    fixed_timestamp: Option<i32>,
    /// Read buffers + zlib inflater reused across `load` calls.
    scratch: ReadScratch,
}

impl ChunkStore {
    /// Resolve the region directory for a world/dimension directory:
    /// `<dir>/region` if present, else the 26.1 world dir itself
    /// (`<world>/dimensions/minecraft/overworld/region`), else `<dir>` when
    /// it directly contains `.mca` files. `range` is the level's
    /// `HeightRange` (from its `DimensionType`).
    pub fn open(world_dir: impl AsRef<Path>, range: crate::chunk::HeightRange) -> Result<Self, AnvilError> {
        Self::open_dimension(world_dir, range, "minecraft:overworld")
    }

    /// [`Self::open`] for an explicit dimension (`minecraft:the_nether` /
    /// `minecraft:the_end`); the world dir layout is
    /// `<world>/dimensions/<ns>/<path>/region` (`WorldDimensions`).
    pub fn open_dimension(
        world_dir: impl AsRef<Path>,
        range: crate::chunk::HeightRange,
        dimension: &str,
    ) -> Result<Self, AnvilError> {
        let dir = world_dir.as_ref();
        let (ns, path) = dimension
            .split_once(':')
            .map(|(n, p)| (n, p))
            .unwrap_or(("minecraft", dimension));
        let candidates = [
            dir.join("region"),
            dir.join("dimensions").join(ns).join(path).join("region"),
            dir.to_path_buf(),
        ];
        let region_dir = candidates
            .iter()
            .find(|d| d.is_dir() && std::fs::read_dir(d).map(|mut r| {
                r.any(|e| e.map(|e| e.file_name().to_string_lossy().ends_with(".mca")).unwrap_or(false))
            }).unwrap_or(false))
            .cloned()
            .unwrap_or_else(|| dir.join("region"));
        Ok(Self {
            files: RegionCache::new(region_dir.clone()),
            region_dir,
            range,
            fixed_timestamp: None,
            scratch: ReadScratch::new(),
        })
    }

    /// Write the region header timestamp tables deterministically
    /// (`Some(epoch seconds)`; `None` = wall clock, as vanilla) — see
    /// [`RegionFile::set_fixed_timestamp`]. Call before the first save.
    pub fn set_fixed_timestamp(&mut self, epoch_seconds: Option<i32>) {
        self.fixed_timestamp = epoch_seconds;
    }

    pub fn region_dir(&self) -> &Path {
        &self.region_dir
    }

    /// `load` — `Ok(None)` when the chunk isn't stored. Reads into the
    /// store's scratch (sector buffer, payload buffer, shared zlib inflater)
    /// and decodes through [`crate::chunk_from_nbt_bytes`]'s streaming reader.
    pub fn load(&mut self, pos: ChunkPos) -> Result<Option<Chunk>, AnvilError> {
        let key = (pos.x >> 5, pos.z >> 5);
        let Some(rf) = self.files.get_or_open(key, false)? else {
            return Ok(None);
        };
        let Some(bytes) = rf.read_chunk(pos, &mut self.scratch)? else {
            return Ok(None);
        };
        let chunk = crate::nbt_conv::chunk_from_nbt_bytes(bytes, self.range)
            .map_err(|e| match e {
                crate::nbt_conv::ChunkDecodeError::Nbt(e) => AnvilError::Nbt(format!("{e}")),
                crate::nbt_conv::ChunkDecodeError::Conv(e) => AnvilError::Chunk(e),
            })?;
        match chunk {
            Some(mut c) => {
                if c.pos != pos {
                    tracing::warn!(
                        "chunk file at {}, {} is misplaced; header says {}, {}",
                        pos.x, pos.z, c.pos.x, c.pos.z
                    );
                    c.pos = pos;
                }
                Ok(Some(c))
            }
            None => Ok(None),
        }
    }

    /// Build an old-chunk bitmap in Anvil slot order (Z * 32 + X).
    ///
    /// The scan opens one handle and reads every slot's current offset
    /// from disk. Do not use the store's cached writer headers: a concurrent
    /// rewrite can move a chunk and reuse its old sectors during the scan.
    pub fn scan_blending(&self, rx: i32, rz: i32) -> [bool; SECTOR_INTS] {
        let mut bits = [false; SECTOR_INTS];
        let path = self.region_dir.join(format!("r.{rx}.{rz}.mca"));
        let Ok(mut file) = OpenOptions::new().read(true).write(true).open(path) else {
            return bits;
        };
        let mut scratch = ReadScratch::new();
        for (i, bit) in bits.iter_mut().enumerate() {
            let pos = ChunkPos::new(rx * 32 + (i % 32) as i32, rz * 32 + (i / 32) as i32);
            if let Ok(Some(bytes)) = RegionFile::read_chunk_fresh(&mut file, &self.region_dir, pos, &mut scratch) {
                *bit = crate::nbt_conv::chunk_bytes_have_blending(bytes, self.range);
            }
        }
        bits
    }

    /// `save` — serialize NBT + zlib + sector write; clears the dirty flag.
    /// Serialize `chunk` to NBT and zlib-compress it at the canonical region level.
    /// Pure over `&Chunk`, so callers can encode chunks in parallel and write them in
    /// deterministic order via [`Self::save_compressed`].
    pub fn encode_chunk_compressed(chunk: &Chunk) -> Result<Vec<u8>, AnvilError> {
        thread_local! {
            static ENCODE_NBT_SCRATCH: std::cell::RefCell<Vec<u8>> =
                std::cell::RefCell::new(Vec::with_capacity(64 * 1024));
        }
        ENCODE_NBT_SCRATCH.with(|cell| {
            let mut payload = cell.borrow_mut();
            write_chunk_nbt_bytes(chunk, &mut payload)
                .map_err(|e| AnvilError::Nbt(format!("{e}")))?;
            Ok(compress_zlib(&payload))
        })
    }

    /// Persist an already-compressed chunk payload produced by [`Self::encode_chunk_compressed`].
    pub fn save_compressed(
        &mut self,
        pos: ChunkPos,
        compressed: &[u8],
    ) -> Result<(), AnvilError> {
        let key = (pos.x >> 5, pos.z >> 5);
        let rf = self.files.get_or_open(key, true)?.expect("create=true always yields a file");
        rf.set_fixed_timestamp(self.fixed_timestamp);
        rf.write_compressed_chunk(pos, compressed)
    }

    /// Persist a batch of already-compressed chunk payloads grouped by region
    /// file in deterministic first-seen region order, preserving input chunk
    /// order within each region so `.mca` sector layout stays bit-identical.
    pub fn save_compressed_batch(
        &mut self,
        chunks: &[(ChunkPos, &[u8])],
    ) -> Result<(), AnvilError> {
        if chunks.is_empty() {
            return Ok(());
        }
        let mut order: Vec<(i32, i32)> = Vec::new();
        let mut by_region: FxHashMap<(i32, i32), Vec<(ChunkPos, &[u8])>> = FxHashMap::default();
        for &(pos, bytes) in chunks {
            let key = (pos.x >> 5, pos.z >> 5);
            by_region
                .entry(key)
                .or_insert_with(|| {
                    order.push(key);
                    Vec::new()
                })
                .push((pos, bytes));
        }
        for key in order {
            if let Some(group) = by_region.remove(&key) {
                let rf = self
                    .files
                    .get_or_open(key, true)?
                    .expect("create=true always yields a file");
                rf.set_fixed_timestamp(self.fixed_timestamp);
                rf.write_compressed_batch(&group)?;
            }
        }
        Ok(())
    }

    pub fn save(&mut self, chunk: &mut Chunk) -> Result<(), AnvilError> {
        let compressed = Self::encode_chunk_compressed(chunk)?;
        self.save_compressed(chunk.pos, &compressed)?;
        chunk.set_dirty(false);
        Ok(())
    }

    /// Flush OS buffers for all open region files (`RegionFileStorage.
    /// flush`: `sync_data`, handles stay open, no padding — `close` pads).
    pub fn flush(&mut self) -> Result<(), AnvilError> {
        self.files.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reused_zlib_streams_match_fresh_encoders() {
        let varied: Vec<u8> = (0..200_000u32).map(|i| (i.wrapping_mul(8191) % 251) as u8).collect();
        // Alternating sizes/content checks that reset retains no dictionary,
        // input, checksum or finish state from the preceding chunk.
        for data in [varied.as_slice(), &[], &[0; 4096], &varied[..31], varied.as_slice()] {
            let mut fresh = Compressor::new(libdeflate_level(DEFAULT_REGION_ZLIB_LEVEL));
            let mut expected = vec![0u8; fresh.zlib_compress_bound(data.len())];
            let n = fresh.zlib_compress(data, &mut expected).unwrap();
            expected.truncate(n);
            let actual = compress_zlib_at(data, DEFAULT_REGION_ZLIB_LEVEL);
            assert_eq!(actual, expected);
            assert_eq!(decompress(&actual, DEFAULT_VERSION).unwrap(), data);
        }
    }

    /// The default region level is level 3, and a re-levelled thread-local
    /// encoder matches a fresh one at every level while every level inflates
    /// back to the input via standard RFC 1950 zlib (`flate2`/`zlib-rs`).
    #[test]
    fn region_level_default_is_canonical_and_levels_roundtrip() {
        assert_eq!(DEFAULT_REGION_ZLIB_LEVEL, 3);
        let varied: Vec<u8> = (0..120_000u32).map(|i| (i.wrapping_mul(8191) % 251) as u8 ^ (i >> 9) as u8).collect();
        let mut len = std::collections::HashMap::new();
        for level in [6u32, 1, 2, 9, 1, 0, 6] {
            let mut fresh = Compressor::new(libdeflate_level(level));
            let mut expected = vec![0u8; fresh.zlib_compress_bound(varied.len())];
            let n = fresh.zlib_compress(&varied, &mut expected).unwrap();
            expected.truncate(n);
            let actual = compress_zlib_at(&varied, level);
            assert_eq!(actual, expected, "level {level}");
            assert_eq!(decompress(&actual, DEFAULT_VERSION).unwrap(), varied, "level {level}");
            len.insert(level, actual.len());
        }
        assert!(len[&1] >= len[&6]);
        assert!(len[&0] > len[&6]);
    }

    #[test]
    fn lz4_roundtrip() {
        let data: Vec<u8> = (0..200_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let compressed = compress_lz4_stream(&data);
        let mut back = Vec::new();
        decompress_lz4_into(&compressed, &mut back).unwrap();
        assert_eq!(back, data);
    }

    #[test]
    fn lz4_raw_block_rejects_bad_checksum() {
        let mut stream = compress_lz4_stream(&[42]);
        assert_eq!(stream[8] & 0xF0, LZ4_METHOD_RAW);
        stream[17] ^= 1;
        assert!(matches!(
            decompress_lz4_into(&stream, &mut Vec::new()),
            Err(AnvilError::Corrupt(msg)) if msg == "lz4 checksum mismatch"
        ));
    }

    #[test]
    fn bitmap_allocates_first_fit() {
        let mut b = RegionBitmap::default();
        b.force(0, 2);
        assert_eq!(b.allocate(2), 2);
        assert_eq!(b.allocate(1), 4);
        b.free(2, 1);
        assert_eq!(b.allocate(1), 2);
    }

    /// An out-of-bounds header slot must stay retired after a later write
    /// extends the region past its old sector. Vanilla rewrites the whole
    /// header on the first write (`RegionFile`); this port patches
    /// only the written slot, so leaving the invalid word on disk would let it
    /// become a valid alias of the newly written chunk's sectors.
    #[test]
    fn invalid_header_slot_cannot_alias_a_later_write() {
        let dir = std::env::temp_dir().join(format!("mc_world_invalid_header_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.0.0.mca");
        let existing = ChunkPos::new(0, 0);
        let live = ChunkPos::new(1, 0);
        let invalid = ChunkPos::new(2, 0);

        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(existing, b"existing").unwrap();
        rf.close().unwrap();

        // The file currently ends at sector 3. Slot `invalid` claims sector 4,
        // which is out of bounds until another chunk extends the file.
        let invalid_idx = RegionFile::offset_index(invalid);
        let bad_offset = ((4usize << 8) | 1) as i32;
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start((invalid_idx * 4) as u64)).unwrap();
        file.write_all(&bad_offset.to_be_bytes()).unwrap();
        drop(file);

        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        assert_eq!(rf.offsets[invalid_idx], 0, "open rejects the bad slot");

        // Incompressible payload: exactly two sectors, allocated at sectors
        // 3-4. The stale on-disk word for `invalid` would now alias sector 4.
        let mut x = 0x9E37_79B9u32;
        let payload: Vec<u8> = (0..5000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        assert_eq!(size_to_sectors(CHUNK_HEADER_SIZE + compress_zlib(&payload).len()), 2);
        rf.write_chunk(live, &payload).unwrap();

        let bytes = std::fs::read(&path).unwrap();
        let retired = i32::from_be_bytes(bytes[invalid_idx * 4..invalid_idx * 4 + 4].try_into().unwrap());
        assert_eq!(retired, 0, "a later write must not leave an invalid slot claiming live sectors");
        drop(rf);

        let mut fresh = RegionFile::open(&path, &dir, false).unwrap();
        assert!(!fresh.has_chunk(invalid), "the retired slot must not reappear after growth");
        let mut scratch = ReadScratch::new();
        assert_eq!(fresh.read_chunk(live, &mut scratch).unwrap(), Some(payload.as_slice()));
        fresh.write_chunk(invalid, b"now valid").unwrap();
        assert_eq!(fresh.read_chunk(live, &mut scratch).unwrap(), Some(payload.as_slice()));
        fresh.close().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The on-disk retirement of an invalid slot is best effort: vanilla's
    /// constructor never fails on a bad header slot (`RegionFile`),
    /// and a failed open makes the caller regenerate chunks the region still
    /// holds. A failing write must leave the region open, its valid chunks
    /// readable and the bad slot zeroed in memory.
    #[test]
    fn failed_slot_retirement_does_not_fail_the_open() {
        let dir = std::env::temp_dir().join(format!("mc_world_retire_fail_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.0.0.mca");
        let valid = ChunkPos::new(0, 0);
        let invalid = ChunkPos::new(2, 0);

        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.write_chunk(valid, b"still readable").unwrap();
        rf.close().unwrap();
        let invalid_idx = RegionFile::offset_index(invalid);
        let bad_offset = ((9usize << 8) | 1) as i32;
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start((invalid_idx * 4) as u64)).unwrap();
        file.write_all(&bad_offset.to_be_bytes()).unwrap();
        drop(file);

        let mut attempts = 0;
        let mut rf = RegionFile::open_retiring(&path, &dir, false, |_, _| {
            attempts += 1;
            Err(AnvilError::Io(std::io::Error::from_raw_os_error(28)))
        })
        .expect("a failed retirement write must not fail the open");
        assert_eq!(attempts, 1, "the bad slot was offered for retirement");
        assert!(!rf.has_chunk(invalid), "the bad slot stays zeroed in memory");
        let mut scratch = ReadScratch::new();
        assert_eq!(rf.read_chunk(valid, &mut scratch).unwrap(), Some(&b"still readable"[..]));
        drop(rf);
        let bytes = std::fs::read(&path).unwrap();
        let on_disk = i32::from_be_bytes(bytes[invalid_idx * 4..invalid_idx * 4 + 4].try_into().unwrap());
        assert_eq!(on_disk, bad_offset, "the injected failure left the word untouched");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn region_scan_reader_sees_rewrites_on_its_open_handle() {
        let dir = std::env::temp_dir().join(format!("mc_world_scan_rewrite_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.0.0.mca");
        let mut writer = RegionFile::open(&path, &dir, true).unwrap();
        let a = ChunkPos::new(0, 0);
        let b = ChunkPos::new(1, 0);
        writer.write_chunk(a, b"old a").unwrap();
        let initial_sector = writer.offsets[RegionFile::offset_index(a)];
        let mut reader = File::open(&path).unwrap();
        let mut scratch = ReadScratch::new();
        assert_eq!(RegionFile::read_chunk_fresh(&mut reader, &dir, a, &mut scratch).unwrap(), Some(b"old a".as_slice()));
        writer.write_chunk(a, b"rewritten a").unwrap();
        writer.write_chunk(b, b"new b").unwrap();
        assert_eq!(writer.offsets[RegionFile::offset_index(b)], initial_sector);
        assert_eq!(RegionFile::read_chunk_fresh(&mut reader, &dir, a, &mut scratch).unwrap(), Some(b"rewritten a".as_slice()));
        assert_eq!(RegionFile::read_chunk_fresh(&mut reader, &dir, b, &mut scratch).unwrap(), Some(b"new b".as_slice()));
        drop((writer, reader));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Region write → read → NBT → Chunk round-trip on a scratch file.
    #[test]
    fn region_write_read_roundtrip() {
        use mc_data::block::BlockState;
        use mc_data::math::BlockPos;
        let dir = std::env::temp_dir().join(format!("mc_world_test_region_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.0.0.mca");
        let _ = std::fs::remove_file(&path);
        let pos = ChunkPos { x: 3, z: -2 };
        let mut chunk = Chunk::new(pos, crate::chunk::HeightRange::OVERWORLD);
        let stone = BlockState::from_id(1).unwrap();
        chunk.set_block(BlockPos { x: 3, y: 60, z: -34 }, stone);
        chunk.set_block(BlockPos { x: 3, y: 61, z: -34 }, stone);
        let tag = crate::nbt_conv::chunk_to_nbt(&chunk);
        let mut payload = Vec::new();
        mc_nbt::write_named("", &tag, &mut payload).unwrap();
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        assert!(!rf.has_chunk(pos));
        rf.write_chunk(pos, &payload).unwrap();
        assert!(rf.has_chunk(pos));
        let mut scratch = ReadScratch::new();
        let back = rf.read_chunk(pos, &mut scratch).unwrap().expect("chunk present");
        let (_name, tag) = mc_nbt::read_named(back).unwrap();
        let chunk2 = crate::nbt_conv::chunk_from_nbt(&tag, crate::chunk::HeightRange::OVERWORLD)
            .unwrap()
            .expect("chunk parses");
        assert_eq!(chunk2.pos, pos);
        assert_eq!(chunk2.get_block(BlockPos { x: 3, y: 60, z: -34 }), stone);
        assert_eq!(chunk2.get_block(BlockPos { x: 3, y: 61, z: -34 }), stone);
        assert_eq!(chunk2.get_block(BlockPos { x: 4, y: 60, z: -34 }), BlockState::AIR);
        // Heightmaps survived (WORLD_SURFACE top is y=62 at that column).
        assert_eq!(chunk2.surface_first_available(3, 14), 62);
        rf.clear(pos).unwrap();
        assert!(!rf.has_chunk(pos));
        let _ = std::fs::remove_file(&path);
    }

    /// A region first opened for a load (`create = false`) must accept saves.
    #[test]
    fn region_opened_for_load_accepts_writes() {
        let dir = std::env::temp_dir().join(format!("mc_world_test_region_reopen_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.0.0.mca");
        let _ = std::fs::remove_file(&path);
        let pos = ChunkPos { x: 1, z: 1 };
        RegionFile::open(&path, &dir, true).unwrap();
        let mut rf = RegionFile::open(&path, &dir, false).unwrap();
        rf.write_chunk(pos, &[10, 0, 0, 0]).unwrap();
        assert!(rf.has_chunk(pos));
        drop(rf);
        let _ = std::fs::remove_file(&path);
    }

    /// The `beichen-pregen` determinism gate (v2-plan Verification 5: "pregen
    /// is byte-identical twice", `--seed 20260930 --cells 12` into `det-a` and
    /// `det-b`). The wall clock is the one nondeterministic input in a region
    /// file: every save stamps its header slot with `getTimestamp()`
    /// (`RegionFile`). `set_fixed_timestamp` is what removes it,
    /// so the same chunks written twice through it must produce identical
    /// bytes, and the timestamp `None` default must NOT (proving the test can
    /// fail).
    #[test]
    fn fixed_timestamp_makes_writes_byte_identical() {
        let dir = std::env::temp_dir().join(format!(
            "mc_world_test_region_determinism_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // One chunk per region, at a position that makes the region key
        // exercise a mixed sign (`ChunkPos{x:3, z:-2}` is region `r.0.-1`).
        let chunks = [ChunkPos { x: 0, z: 0 }, ChunkPos { x: 3, z: -2 }, ChunkPos { x: 31, z: 31 }];
        let write = |name: &str, stamp: Option<i32>| -> Vec<(String, Vec<u8>)> {
            let sub = dir.join(name);
            // `ChunkStore::open` falls back to `<dir>/region` when no candidate
            // holds `.mca` files, so the directory has to exist for the save.
            std::fs::create_dir_all(sub.join("region")).unwrap();
            let mut store = ChunkStore::open(&sub, crate::chunk::HeightRange::OVERWORLD).unwrap();
            store.set_fixed_timestamp(stamp);
            for pos in chunks {
                let mut chunk = Chunk::new(pos, crate::chunk::HeightRange::OVERWORLD);
                let stone = mc_data::block::BlockState::from_id(1).unwrap();
                chunk.set_block(mc_data::math::BlockPos { x: pos.x * 16, y: 60, z: pos.z * 16 }, stone);
                store.save(&mut chunk).unwrap();
            }
            store.flush().unwrap();
            drop(store);
            let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(sub.join("region"))
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().is_some_and(|x| x == "mca"))
                .map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    (name, std::fs::read(e.path()).unwrap())
                })
                .collect();
            out.sort();
            out
        };

        let a = write("a", Some(0));
        let b = write("b", Some(0));
        assert_eq!(a.len(), 2, "three chunks over two regions");
        assert_eq!(
            a, b,
            "two runs with the same fixed timestamp must write identical region bytes"
        );

        // Negative control: the timestamp table is the only field that moves,
        // so a wall-clock run has to differ from the zero-stamped one (the
        // current epoch is never 0) and must differ in the first 8 KiB only —
        // the offset table plus the timestamp table, `RegionFile`.
        let c = write("c", None);
        for (name, bytes_a) in &a {
            let bytes_c = &c.iter().find(|(n, _)| n == name).expect("same region set").1;
            assert_ne!(
                bytes_c, bytes_a,
                "{name}: a wall-clock stamp must differ from the fixed one"
            );
            assert_eq!(
                bytes_a.len(),
                bytes_c.len(),
                "{name}: same chunks, so the same file size"
            );
            assert_eq!(
                &bytes_a[0..4096],
                &bytes_c[0..4096],
                "{name}: the chunk offset table never carries a timestamp"
            );
            assert_ne!(
                &bytes_a[4096..8192],
                &bytes_c[4096..8192],
                "{name}: the timestamp table is exactly what differs"
            );
            assert_eq!(
                &bytes_a[8192..],
                &bytes_c[8192..],
                "{name}: the chunk data sectors are unchanged"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Byte parity for the header patch: after a mixed sequence of saves
    /// and a clear, every byte of the on-disk 8 KiB header must equal the
    /// table serialization the old full-rewrite wrote, and the data
    /// sectors must round-trip (also through a fresh `RegionFile`, which
    /// re-parses only the header — proving the patched words are complete).
    #[test]
    fn patched_header_words_match_full_table() {
        let dir = std::env::temp_dir().join(format!("mc_world_header_patch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("r.0.0.mca");
        let a = ChunkPos::new(0, 0);
        let b = ChunkPos::new(5, 9);
        let c = ChunkPos::new(31, 31);
        let big = vec![0xABu8; 3 * SECTOR_BYTES]; // forces a sector move on rewrite
        let mut rf = RegionFile::open(&path, &dir, true).unwrap();
        rf.set_fixed_timestamp(Some(0x5EED));
        rf.write_chunk(a, b"chunk-a-v1").unwrap();
        rf.write_chunk(b, b"chunk-b").unwrap();
        rf.write_chunk(a, &big).unwrap(); // grows: a moves to fresh sectors
        rf.write_chunk(c, b"chunk-c").unwrap();
        rf.clear(b).unwrap();

        // Read the file as bytes and serialize the in-memory tables exactly
        // the way the old `write_header` did — they must be identical.
        let on_disk = std::fs::read(&path).unwrap();
        let mut expected_header = [0u8; HEADER_BYTES];
        for i in 0..SECTOR_INTS {
            expected_header[i * 4..i * 4 + 4].copy_from_slice(&rf.offsets[i].to_be_bytes());
            expected_header[SECTOR_BYTES + i * 4..SECTOR_BYTES + i * 4 + 4]
                .copy_from_slice(&rf.timestamps[i].to_be_bytes());
        }
        assert_eq!(
            &on_disk[..HEADER_BYTES],
            &expected_header[..],
            "patched header bytes must equal the full-table serialization"
        );
        // A fresh handle re-parses the header — every round-trip still works.
        drop(rf);
        let mut fresh = RegionFile::open(&path, &dir, false).unwrap();
        let mut scratch = ReadScratch::new();
        assert_eq!(fresh.read_chunk(a, &mut scratch).unwrap(), Some(big.as_slice()));
        assert_eq!(fresh.read_chunk(c, &mut scratch).unwrap(), Some(b"chunk-c".as_slice()));
        assert_eq!(fresh.read_chunk(b, &mut scratch).unwrap(), None, "cleared chunk");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `RegionFileStorage`'s LRU: opening past `CAP` closes the oldest
    /// handle, keeps the rest open, and an evicted region still reads and
    /// writes correctly on its next (re-opened) access.
    #[test]
    fn region_cache_evicts_lru_and_reopens() {
        let dir = std::env::temp_dir().join(format!("mc_world_region_lru_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cache = RegionCache::new(&dir);
        let pos_of = |x: i32, z: i32| ChunkPos::new(x * 32, z * 32);
        // CAP + 2 regions, each with one chunk; the first two handles
        // ((0,0) and (0,1)) are the eviction victims — recency is pure
        // insertion order here, no touches.
        for z in 0..RegionCache::CAP as i32 + 2 {
            let rf = cache.get_or_open((0, z), true).unwrap().unwrap();
            rf.write_chunk(pos_of(0, z), format!("chunk-{z}").as_bytes()).unwrap();
        }
        assert_eq!(cache.len(), RegionCache::CAP);
        assert!(!cache.files.contains_key(&(0, 0)), "oldest handle evicted");
        assert!(!cache.files.contains_key(&(0, 1)), "second oldest evicted");
        assert!(cache.files.contains_key(&(0, RegionCache::CAP as i32 + 1)));
        // The evicted regions' data is intact on disk and their handles
        // reopen on demand.
        let mut scratch = ReadScratch::new();
        for z in 0..2 {
            let rf = cache.get_or_open((0, z), false).unwrap().expect("reopen");
            assert_eq!(
                rf.read_chunk(pos_of(0, z), &mut scratch).unwrap(),
                Some(format!("chunk-{z}").as_bytes())
            );
        }
        // sync keeps everything open; close_all drains the map.
        cache.sync_all().unwrap();
        assert_eq!(cache.len(), RegionCache::CAP);
        cache.close_all();
        assert_eq!(cache.len(), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A header read retries `Interrupted` and short reads, and an I/O error
    /// propagates: the old `unwrap_or(0)` read it as an empty file and zeroed
    /// every offset, so the next save overwrote the region header.
    #[test]
    fn header_read_retries_short_reads_and_propagates_errors() {
        struct Dribble {
            data: Vec<u8>,
            pos: usize,
            interrupt: bool,
        }
        impl Read for Dribble {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if std::mem::take(&mut self.interrupt) {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                let n = buf.len().min(3).min(self.data.len() - self.pos);
                buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            }
        }
        struct Eio;
        impl Read for Eio {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from_raw_os_error(5))
            }
        }
        let data: Vec<u8> = (0..HEADER_BYTES).map(|i| (i % 251) as u8).collect();
        let mut buf = [0u8; HEADER_BYTES];
        let mut full = Dribble { data: data.clone(), pos: 0, interrupt: true };
        assert_eq!(read_available(&mut full, &mut buf).unwrap(), HEADER_BYTES);
        assert_eq!(buf[..], data[..]);
        let mut short = Dribble { data: data[..100].to_vec(), pos: 0, interrupt: false };
        assert_eq!(read_available(&mut short, &mut buf).unwrap(), 100, "a genuinely short file reads short");
        assert!(read_available(&mut Eio, &mut buf).is_err(), "EIO is an error, not an empty file");
    }

    /// A block header with a negative length, or a length past its block
    /// size, is rejected before anything is allocated (an `i32::MAX` length
    /// used to become a ~4 GB decode attempt).
    #[test]
    fn lz4_rejects_negative_and_oversized_block_lengths() {
        let block = |token: u8, compressed: i32, original: i32| {
            let mut v = LZ4_MAGIC.to_vec();
            v.push(token);
            v.extend_from_slice(&compressed.to_le_bytes());
            v.extend_from_slice(&original.to_le_bytes());
            v.extend_from_slice(&0i32.to_le_bytes());
            v.extend_from_slice(&[0u8; 4]);
            v
        };
        // Level 6 names a 64 KiB block.
        let raw = LZ4_METHOD_RAW | 6;
        for stream in [
            block(raw, -1, -1),
            block(raw, 4, -4),
            block(raw, 4, i32::MAX),
            block(raw, 4, (1 << 16) + 1),
        ] {
            assert!(
                matches!(decompress_lz4_into(&stream, &mut Vec::new()), Err(AnvilError::Corrupt(_))),
                "rejected: {stream:?}"
            );
        }
    }
}
