//! Async chunk I/O: a small pool of worker threads, each owning a private
//! `RegionFile` map. Requests are routed by *region key* (`chunk >> 5`) so
//! every `.mca` file has exactly one owner — this keeps read-after-write
//! coherent and avoids the aliasing hazard of two open `RegionFile`s on the
//! same file. (Role equivalent to `mc_world::ChunkStore`, but partitioned so
//! `&mut` access stays single-threaded per file.)
//!
//! Requests come from the tick thread over per-worker crossbeam channels;
//! responses come back through one shared channel. Saves carry a
//! pre-serialized NBT payload (the tick thread runs `mc_world::chunk_to_nbt`
//! so workers stay purely I/O).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crossbeam_channel::{Receiver, Sender};
use mc_data::math::ChunkPos;
use mc_world::chunk::HeightRange;
use mc_world::packet::PacketSnapshot;
use mc_world::{Chunk, ChunkDecodeError, ReadScratch, RegionCache, chunk_from_nbt_bytes};

/// One unit of work for a worker.
pub enum IoReq {
    /// Load a chunk; `chunk: None` = not stored (fresh terrain goes through
    /// the worldgen seam — until then we synthesize an empty chunk).
    Load(ChunkPos),
    /// Persist serialized chunk NBT (produced by `mc_world::chunk_to_nbt`).
    Save { pos: ChunkPos, nbt: Vec<u8> },
    /// Persist a chunk snapshot, encoding it here (`mc_world::chunk_to_nbt`
    /// + `mc_nbt::write_named` on this worker). Pregeneration and the unload
    /// sweep queue one save per chunk, and the encode measured ~1-3 ms each
    /// on the test host — on the tick thread it serialized pregeneration saves.
    SaveOwned { pos: ChunkPos, chunk: Box<Chunk> },
    /// Frame a chunk's packet snapshot off the tick thread: encode the
    /// `LevelChunkWithLight` body + zlib for `threshold` and send the
    /// finished bytes back. Pure CPU — the region map is untouched.
    Frame {
        pos: ChunkPos,
        generation: u64,
        snapshot: Box<PacketSnapshot>,
        threshold: Option<usize>,
        section_encoder: Option<Arc<mc_world::packet::SectionWireEncoder>>,
    },
    /// Frame a chunk's packet snapshot directly into Bedrock Version 9
    /// `PKT_LEVEL_CHUNK` (`0x3A`) body bytes off the tick thread. Pure CPU —
    /// zero work unless requested for a Bedrock viewer.
    FrameBedrock {
        pos: ChunkPos,
        generation: u64,
        dimension: i32,
        snapshot: Box<PacketSnapshot>,
        mapper: Arc<dyn mc_world::BedrockWorldMapper>,
        obfuscator: Option<Arc<mc_world::SectionBlockObfuscator>>,
    },
    /// Load one chunk's stored entities (`EntityStorage.loadEntities`): the
    /// region read *and* the NBT decode run here, so the tick thread only
    /// instantiates the decoded compounds.
    LoadEntities(ChunkPos),
    /// Persist one chunk's entities (`EntityStorage.storeEntities`). `tag` is
    /// the chunk's entity compound, handed over by the tick thread; the NBT
    /// encode runs on this worker (`IOWorker.storeAsync`). `None` is vanilla
    /// `IOWorker.STORE_EMPTY` (delete the entry).
    SaveEntities { pos: ChunkPos, tag: Option<mc_nbt::Compound> },
    /// fsync open region files (autosave + shutdown).
    Flush,
    /// Run the fence's job once this worker has reached it: every write queued to it before the fence has completed
    /// (see [`ChunkIo::after_writes`]).
    Fence(Arc<Fence>),
    /// Stop the worker after draining its queue.
    Stop,
}

/// Work results pushed back to the tick thread.
pub enum IoResp {
    Loaded { pos: ChunkPos, chunk: Option<Chunk>, error: Option<String> },
    Saved { pos: ChunkPos, error: Option<String> },
    /// Finished frame (`generation` = the chunk's cache generation at
    /// snapshot time; the tick thread installs it only when still current).
    Framed {
        pos: ChunkPos,
        generation: u64,
        threshold: Option<usize>,
        framed: bytes::Bytes,
    },
    /// Finished Bedrock `PKT_LEVEL_CHUNK` (`0x3A`) body bytes (`generation` =
    /// the chunk's cache generation at snapshot time).
    FramedBedrock {
        pos: ChunkPos,
        generation: u64,
        framed: bytes::Bytes,
    },
    /// Decoded entity payload (`None` = no stored entry — `ChunkEntities`
    /// empty). Arrives independently of the chunk read.
    EntitiesLoaded { pos: ChunkPos, entities: Option<Vec<mc_nbt::Compound>>, error: Option<String> },
    EntitiesSaved { pos: ChunkPos, error: Option<String> },
    Flushed,
}

/// A job that runs once every worker of the pool has reached its [`IoReq::Fence`]. A worker reaches it after the writes queued to
/// it before the fence, so the last worker to arrive knows every earlier write of the pool has completed. A fence that a `Stop`
/// drops never runs its job: shutdown writes `level.dat` itself, after its flush, instead.
pub struct Fence {
    waiting: AtomicUsize,
    job: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Fence {
    /// One worker has reached the fence; the last one runs the job, on its own thread.
    fn arrive(&self) {
        if self.waiting.fetch_sub(1, Ordering::AcqRel) == 1 {
            let job = self.job.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(job) = job {
                job();
            }
        }
    }
}

/// Pure-CPU chunk framing job dispatched to the dedicated framing pool
/// (isolated from disk-bound region `Load`/`Save` workers).
enum FrameJob {
    Java {
        pos: ChunkPos,
        generation: u64,
        snapshot: Box<PacketSnapshot>,
        threshold: Option<usize>,
        section_encoder: Option<Arc<mc_world::packet::SectionWireEncoder>>,
    },
    Bedrock {
        pos: ChunkPos,
        generation: u64,
        dimension: i32,
        snapshot: Box<PacketSnapshot>,
        mapper: Arc<dyn mc_world::BedrockWorldMapper>,
        obfuscator: Option<Arc<mc_world::SectionBlockObfuscator>>,
    },
}

/// Active worker channels + handles for [`ChunkIo`].
struct ChunkIoPool {
    reqs: Vec<Sender<IoReq>>,
    workers: Vec<std::thread::JoinHandle<()>>,
    /// High-priority lane for inner-ring (`r <= 2`) join/teleport/scatter chunk frames.
    frame_hi_tx: Option<Sender<FrameJob>>,
    /// Normal-priority lane for outer-ring chunk frames.
    frame_lo_tx: Option<Sender<FrameJob>>,
    frame_workers: Vec<std::thread::JoinHandle<()>>,
}

struct LazyIoSpec {
    world_dir: PathBuf,
    workers: usize,
    range: HeightRange,
}

/// The pool handle.
pub struct ChunkIo {
    pool: std::sync::OnceLock<ChunkIoPool>,
    lazy_spec: Option<LazyIoSpec>,
    resp_tx: Sender<IoResp>,
    resp: Receiver<IoResp>,
    /// Round-robin cursor for pure-CPU `Frame` / `FrameBedrock` jobs so framing
    /// spreads across all workers instead of serializing behind one region-keyed thread.
    #[allow(dead_code)]
    frame_rr: AtomicUsize,
    /// Count of queued `Save` / `SaveOwned` chunk writes not yet finished by workers.
    pending_saves: Arc<AtomicUsize>,
    /// Resolved chunk `region/` dir (same directory workers read and write).
    pub region_dir: PathBuf,
    /// Resolved `entities/` region dir (sibling of the chunk `region/` dir)
    /// — kept for logging/tests; workers own their own copy.
    pub entity_dir: PathBuf,
}

/// Cached per-region 1024-bit presence table built lazily from each region
/// file's 4 KiB Anvil offset header. Allows fresh-world `/pregen` probes and
/// generator-backed loads to skip `ChunkIo::Load` round-trips when a chunk is
/// provably absent from disk, while always failing closed on any unreadable or
/// partially written file and staying coherent with every queued save.
pub struct RegionPresenceIndex {
    region_dir: PathBuf,
    regions: rustc_hash::FxHashMap<(i32, i32), RegionSlots>,
}

enum RegionSlots {
    Empty,
    Slots([u64; 16]),
}

impl RegionPresenceIndex {
    pub fn new(region_dir: PathBuf) -> Self {
        Self { region_dir, regions: rustc_hash::FxHashMap::default() }
    }

    #[inline]
    fn slot_index(pos: ChunkPos) -> usize {
        (((pos.z & 31) as usize) << 5) | ((pos.x & 31) as usize)
    }

    /// Returns `true` only when `pos` is provably absent from disk and has not
    /// been queued for save during this session. Fails closed (`false`) on any
    /// I/O error or truncated header so damaged files still route through `ChunkIo`.
    pub fn is_definitely_absent(&mut self, pos: ChunkPos) -> bool {
        let rk = region_key(pos);
        if let Some(entry) = self.regions.get(&rk) {
            return match entry {
                RegionSlots::Empty => true,
                RegionSlots::Slots(bits) => {
                    let idx = Self::slot_index(pos);
                    (bits[idx >> 6] & (1u64 << (idx & 63))) == 0
                }
            };
        }
        let path = self.region_dir.join(format!("r.{}.{}.mca", rk.0, rk.1));
        let mut file = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.regions.insert(rk, RegionSlots::Empty);
                return true;
            }
            Err(_) => return false,
        };
        let mut header = [0u8; 4096];
        let mut got = 0usize;
        while got < header.len() {
            match std::io::Read::read(&mut file, &mut header[got..]) {
                Ok(0) => return false, // truncated or newly created empty file: fail closed
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        let mut bits = [0u64; 16];
        for i in 0..1024usize {
            let off = i * 4;
            let word = u32::from_be_bytes([
                header[off],
                header[off + 1],
                header[off + 2],
                header[off + 3],
            ]);
            if word != 0 {
                bits[i >> 6] |= 1u64 << (i & 63);
            }
        }
        let idx = Self::slot_index(pos);
        let absent = (bits[idx >> 6] & (1u64 << (idx & 63))) == 0;
        self.regions.insert(rk, RegionSlots::Slots(bits));
        absent
    }

    /// Record that `pos` has been queued for save so future probes/loads after
    /// eviction will read it from `ChunkIo` instead of treating it as absent.
    pub fn mark_present(&mut self, pos: ChunkPos) {
        let rk = region_key(pos);
        if !self.regions.contains_key(&rk) {
            // Load existing header if present; if unreadable, leave uncached (fails closed).
            let _ = self.is_definitely_absent(pos);
        }
        if let Some(entry) = self.regions.get_mut(&rk) {
            let idx = Self::slot_index(pos);
            match entry {
                RegionSlots::Empty => {
                    let mut bits = [0u64; 16];
                    bits[idx >> 6] |= 1u64 << (idx & 63);
                    *entry = RegionSlots::Slots(bits);
                }
                RegionSlots::Slots(bits) => {
                    bits[idx >> 6] |= 1u64 << (idx & 63);
                }
            }
        }
    }
}

/// Region directory resolution — mirrors `ChunkStore::open`'s candidates.
fn region_dir(world_dir: &Path) -> PathBuf {
    let candidates = [
        world_dir.join("region"),
        world_dir.join("dimensions").join("minecraft").join("overworld").join("region"),
        world_dir.to_path_buf(),
    ];
    candidates
        .iter()
        .find(|d| {
            d.is_dir()
                && std::fs::read_dir(d)
                    .map(|mut r| {
                        r.any(|e| {
                            e.map(|e| e.file_name().to_string_lossy().ends_with(".mca"))
                                .unwrap_or(false)
                        })
                    })
                    .unwrap_or(false)
        })
        .cloned()
        .unwrap_or_else(|| world_dir.join("region"))
}

/// Partition key: the region coordinate pair for a chunk.
fn region_key(pos: ChunkPos) -> (i32, i32) {
    (pos.x >> 5, pos.z >> 5)
}

fn worker_index(key: (i32, i32), n: usize) -> usize {
    let h = (key.0 as i64).wrapping_mul(31).wrapping_add(key.1 as i64);
    (h.unsigned_abs() % n as u64) as usize
}

impl ChunkIo {
    fn spawn_pool(
        dir: &Path,
        edir: &Path,
        workers: usize,
        range: HeightRange,
        resp_tx: &Sender<IoResp>,
        pending_saves: &Arc<AtomicUsize>,
    ) -> ChunkIoPool {
        std::fs::create_dir_all(dir).ok();
        std::fs::create_dir_all(edir).ok();
        let n = workers.clamp(1, 4);
        let mut reqs = Vec::with_capacity(n);
        let mut handles = Vec::with_capacity(n);
        for i in 0..n {
            let (tx, rx) = crossbeam_channel::unbounded::<IoReq>();
            reqs.push(tx);
            let tx_resp = resp_tx.clone();
            let dir = dir.to_path_buf();
            let edir = edir.to_path_buf();
            let pending = Arc::clone(pending_saves);
            handles.push(
                std::thread::Builder::new()
                    .name(format!("chunk-io-{i}"))
                    .stack_size(mc_nbt::DECODE_THREAD_STACK)
                    .spawn(move || {
                        beichen_profiler::register_current_thread(&format!("chunk-io-{i}"));
                        worker(dir, edir, range, rx, tx_resp, pending)
                    })
                    .expect("spawn chunk-io"),
            );
        }
        let (frame_hi_tx, frame_hi_rx) = crossbeam_channel::unbounded::<FrameJob>();
        let (frame_lo_tx, frame_lo_rx) = crossbeam_channel::unbounded::<FrameJob>();
        let frame_n = n.min(2);
        let mut frame_workers = Vec::with_capacity(frame_n);
        for i in 0..frame_n {
            let hi_rx = frame_hi_rx.clone();
            let lo_rx = frame_lo_rx.clone();
            let tx_resp = resp_tx.clone();
            frame_workers.push(
                std::thread::Builder::new()
                    .name(format!("chunk-frame-{i}"))
                    .spawn(move || {
                        beichen_profiler::register_current_thread(&format!("chunk-frame-{i}"));
                        frame_worker(hi_rx, lo_rx, tx_resp);
                    })
                    .expect("spawn chunk-frame"),
            );
        }
        ChunkIoPool {
            reqs,
            workers: handles,
            frame_hi_tx: Some(frame_hi_tx),
            frame_lo_tx: Some(frame_lo_tx),
            frame_workers,
        }
    }

    /// Spawn `workers` worker threads immediately (clamped 1..=4).
    pub fn spawn(
        world_dir: PathBuf,
        workers: usize,
        range: HeightRange,
    ) -> Self {
        let dir = region_dir(&world_dir);
        let edir = crate::entityio::entity_dir(&dir);
        let (resp_tx, resp_rx) = crossbeam_channel::unbounded::<IoResp>();
        let pending_saves = Arc::new(AtomicUsize::new(0));
        let pool = std::sync::OnceLock::new();
        let _ = pool.set(Self::spawn_pool(&dir, &edir, workers, range, &resp_tx, &pending_saves));
        Self {
            pool,
            lazy_spec: None,
            resp_tx,
            resp: resp_rx,
            frame_rr: AtomicUsize::new(0),
            pending_saves,
            region_dir: dir,
            entity_dir: edir,
        }
    }

    /// Lazily spawn `workers` worker threads on first I/O or framing request.
    /// Idle secondary dimensions (Nether/End with 0 players) hold zero OS threads
    /// and zero per-thread allocator heaps until first touched.
    pub fn spawn_lazy(
        world_dir: PathBuf,
        workers: usize,
        range: HeightRange,
    ) -> Self {
        let dir = region_dir(&world_dir);
        let edir = crate::entityio::entity_dir(&dir);
        let (resp_tx, resp_rx) = crossbeam_channel::unbounded::<IoResp>();
        let pending_saves = Arc::new(AtomicUsize::new(0));
        Self {
            pool: std::sync::OnceLock::new(),
            lazy_spec: Some(LazyIoSpec { world_dir, workers, range }),
            resp_tx,
            resp: resp_rx,
            frame_rr: AtomicUsize::new(0),
            pending_saves,
            region_dir: dir,
            entity_dir: edir,
        }
    }

    /// Inert I/O handle with zero worker threads and no directory creation,
    /// used by unloaded/tombstoned levels so unloading a dynamic world leaks no OS threads.
    pub fn noop(world_dir: PathBuf) -> Self {
        let (resp_tx, resp_rx) = crossbeam_channel::unbounded::<IoResp>();
        let rdir = world_dir.join("region");
        let edir = world_dir.join("entities");
        Self {
            pool: std::sync::OnceLock::new(),
            lazy_spec: None,
            resp_tx,
            resp: resp_rx,
            frame_rr: AtomicUsize::new(0),
            pending_saves: Arc::new(AtomicUsize::new(0)),
            region_dir: rdir,
            entity_dir: edir,
        }
    }

    #[inline]
    fn ensure_pool(&self) -> Option<&ChunkIoPool> {
        if let Some(p) = self.pool.get() {
            return Some(p);
        }
        let spec = self.lazy_spec.as_ref()?;
        let _ = &spec.world_dir;
        Some(self.pool.get_or_init(|| {
            Self::spawn_pool(
                &self.region_dir,
                &self.entity_dir,
                spec.workers,
                spec.range,
                &self.resp_tx,
                &self.pending_saves,
            )
        }))
    }

    /// Queued chunk saves (`Save` / `SaveOwned`) not yet written by storage workers.
    pub fn pending_saves(&self) -> usize {
        self.pending_saves.load(Ordering::Relaxed)
    }

    fn dispatch(&self, pos: ChunkPos) -> Option<&Sender<IoReq>> {
        let pool = self.ensure_pool()?;
        if pool.reqs.is_empty() {
            return None;
        }
        Some(&pool.reqs[worker_index(region_key(pos), pool.reqs.len())])
    }

    /// Round-robin dispatch for pure-CPU chunk framing jobs (`Frame` / `FrameBedrock`)
    /// so spawn-region join storms utilize all workers instead of one region-keyed thread.
    #[allow(dead_code)]
    fn dispatch_frame(&self) -> Option<&Sender<IoReq>> {
        let pool = self.ensure_pool()?;
        if pool.reqs.is_empty() {
            return None;
        }
        let idx = self.frame_rr.fetch_add(1, Ordering::Relaxed) % pool.reqs.len();
        Some(&pool.reqs[idx])
    }

    /// Queue a chunk load.
    pub fn load(&self, pos: ChunkPos) {
        if let Some(tx) = self.dispatch(pos) {
            let _ = tx.send(IoReq::Load(pos));
        }
    }

    /// Queue a chunk save (`nbt` = `mc_world::chunk_to_nbt` output serialized
    /// via `mc_nbt::write_named`).
    pub fn save(&self, pos: ChunkPos, nbt: Vec<u8>) {
        crate::savetrace::record(|| format!("queued chunk {} {}", pos.x, pos.z));
        if let Some(tx) = self.dispatch(pos) {
            self.pending_saves.fetch_add(1, Ordering::Relaxed);
            if tx.send(IoReq::Save { pos, nbt }).is_err() {
                self.pending_saves.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }

    /// Queue a chunk save whose NBT is encoded on the worker (see
    /// [`IoReq::SaveOwned`]). The chunk is cloned by the caller, so later
    /// edits never leak into the snapshot.
    pub fn save_owned(&self, pos: ChunkPos, chunk: Box<Chunk>) {
        crate::savetrace::record(|| format!("queued chunk {} {}", pos.x, pos.z));
        if let Some(tx) = self.dispatch(pos) {
            self.pending_saves.fetch_add(1, Ordering::Relaxed);
            if tx.send(IoReq::SaveOwned { pos, chunk }).is_err() {
                self.pending_saves.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }

    /// Queue an off-thread frame of a chunk's packet snapshot on the dedicated CPU framing pool.
    pub fn frame(
        &self,
        pos: ChunkPos,
        generation: u64,
        snapshot: Box<PacketSnapshot>,
        threshold: Option<usize>,
        section_encoder: Option<Arc<mc_world::packet::SectionWireEncoder>>,
    ) {
        self.frame_priority(pos, generation, snapshot, threshold, section_encoder, false);
    }

    /// Queue an off-thread Java chunk frame with explicit priority (`high_priority = true`
    /// for inner-ring `r <= 2` landing/join/teleport chunks so they preempt outer-ring frames).
    pub fn frame_priority(
        &self,
        pos: ChunkPos,
        generation: u64,
        snapshot: Box<PacketSnapshot>,
        threshold: Option<usize>,
        section_encoder: Option<Arc<mc_world::packet::SectionWireEncoder>>,
        high_priority: bool,
    ) {
        let Some(pool) = self.ensure_pool() else {
            return;
        };
        let tx = if high_priority {
            pool.frame_hi_tx.as_ref()
        } else {
            pool.frame_lo_tx.as_ref()
        };
        if let Some(tx) = tx {
            let _ = tx.send(FrameJob::Java {
                pos,
                generation,
                snapshot,
                threshold,
                section_encoder,
            });
        }
    }

    /// Queue an off-thread Bedrock Version 9 `PKT_LEVEL_CHUNK` (`0x3A`) encode of
    /// a chunk's packet snapshot on the dedicated CPU framing pool.
    pub fn frame_bedrock(
        &self,
        pos: ChunkPos,
        generation: u64,
        dimension: i32,
        snapshot: Box<PacketSnapshot>,
        mapper: Arc<dyn mc_world::BedrockWorldMapper>,
        obfuscator: Option<Arc<mc_world::SectionBlockObfuscator>>,
    ) {
        let Some(pool) = self.ensure_pool() else {
            return;
        };
        if let Some(tx) = pool.frame_lo_tx.as_ref() {
            let _ = tx.send(FrameJob::Bedrock {
                pos,
                generation,
                dimension,
                snapshot,
                mapper,
                obfuscator,
            });
        }
    }

    /// Queue an entity-chunk load (`EntityStorage.loadEntities`).
    pub fn load_entities(&self, pos: ChunkPos) {
        if let Some(tx) = self.dispatch(pos) {
            let _ = tx.send(IoReq::LoadEntities(pos));
        }
    }

    /// Queue an entity-chunk save; `tag: None` deletes the stored entry
    /// (vanilla `IOWorker.STORE_EMPTY`). The encode runs on the worker.
    pub fn save_entities(&self, pos: ChunkPos, tag: Option<mc_nbt::Compound>) {
        crate::savetrace::record(|| format!("queued entity {} {}", pos.x, pos.z));
        if let Some(tx) = self.dispatch(pos) {
            let _ = tx.send(IoReq::SaveEntities { pos, tag });
        }
    }

    /// Run `job` once every write queued to the pool so far has completed, without waiting for it: the caller carries on, and the
    /// last worker to reach the fence runs the job. Each worker's queue is FIFO, so the fence follows that worker's earlier writes.
    /// A worker that is gone counts as arrived. Used for `level.dat`, which must not reach the disk before the chunks it follows.
    pub fn after_writes(&self, job: impl FnOnce() + Send + 'static) {
        let Some(pool) = self.pool.get() else {
            job();
            return;
        };
        if pool.reqs.is_empty() {
            job();
            return;
        }
        let fence = Arc::new(Fence { waiting: AtomicUsize::new(pool.reqs.len()), job: Mutex::new(Some(Box::new(job))) });
        for r in &pool.reqs {
            if r.send(IoReq::Fence(fence.clone())).is_err() {
                fence.arrive();
            }
        }
    }

    /// fsync every worker's region files.
    pub fn flush(&self) {
        let Some(pool) = self.pool.get() else {
            return;
        };
        for r in &pool.reqs {
            let _ = r.send(IoReq::Flush);
        }
    }

    /// fsync every worker's region files and wait until each one has done so (`save-all flush`, shutdown). Responses that arrive
    /// meanwhile (loads, saves) are returned for the caller to keep; the `Flushed` acks are consumed here. A worker that does not
    /// answer keeps this waiting, with an error logged every 10 s, rather than returning with data unsynced.
    pub fn flush_and_wait(&self) -> Vec<IoResp> {
        let Some(pool) = self.pool.get() else {
            return Vec::new();
        };
        for r in &pool.reqs {
            let _ = r.send(IoReq::Flush);
        }
        let mut waiting = pool.reqs.len();
        let mut kept = Vec::new();
        while waiting > 0 {
            match self.resp.recv_timeout(std::time::Duration::from_secs(10)) {
                Ok(IoResp::Flushed) => waiting -= 1,
                Ok(other) => kept.push(other),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    tracing::error!("chunk flush still waiting for {waiting} writer(s) after 10 s");
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    tracing::error!("chunk writers gone before their flush ack");
                    break;
                }
            }
        }
        kept
    }

    /// Drain results; call once per tick.
    pub fn drain(&self) -> Vec<IoResp> {
        self.resp.try_iter().collect()
    }

    /// Stop all workers after flushing queued writes, then join.
    pub fn shutdown(mut self) {
        if let Some(pool) = self.pool.get_mut() {
            for r in &pool.reqs {
                let _ = r.send(IoReq::Stop);
            }
            for w in pool.workers.drain(..) {
                let _ = w.join();
            }
        }
    }
}

/// Dropping without `shutdown` still stops the workers (in-process test
/// servers own `Server` directly and drop it rather than calling
/// `world.io.shutdown()`).
impl Drop for ChunkIo {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.get_mut() {
            pool.frame_hi_tx.take();
            pool.frame_lo_tx.take();
            for r in &pool.reqs {
                let _ = r.send(IoReq::Stop);
            }
            for w in pool.frame_workers.drain(..) {
                let _ = w.join();
            }
            for w in pool.workers.drain(..) {
                let _ = w.join();
            }
        }
    }
}

/// Dedicated CPU-only chunk framing worker: drains `hi_rx` strictly before `lo_rx`
/// so inner-ring join/teleport chunks never stall behind outer-ring frames or disk saves.
fn frame_worker(hi_rx: Receiver<FrameJob>, lo_rx: Receiver<FrameJob>, resp: Sender<IoResp>) {
    loop {
        let job = match hi_rx.try_recv() {
            Ok(j) => j,
            Err(_) => match lo_rx.try_recv() {
                Ok(j) => j,
                Err(_) => {
                    let mut sel = crossbeam_channel::Select::new();
                    let hi_idx = sel.recv(&hi_rx);
                    let lo_idx = sel.recv(&lo_rx);
                    let oper = sel.select();
                    match oper.index() {
                        i if i == hi_idx => match oper.recv(&hi_rx) {
                            Ok(j) => j,
                            Err(_) => match lo_rx.recv() {
                                Ok(j) => j,
                                Err(_) => break,
                            },
                        },
                        i if i == lo_idx => match oper.recv(&lo_rx) {
                            Ok(j) => j,
                            Err(_) => match hi_rx.recv() {
                                Ok(j) => j,
                                Err(_) => break,
                            },
                        },
                        _ => break,
                    }
                }
            },
        };
        match job {
            FrameJob::Java { pos, generation, snapshot, threshold, section_encoder } => {
                let framed = mc_world::packet::frame_chunk_packet_with_encoder(
                    pos,
                    snapshot.parts(),
                    threshold,
                    section_encoder.as_deref(),
                );
                let _ = resp.send(IoResp::Framed { pos, generation, threshold, framed });
            }
            FrameJob::Bedrock { pos, generation, dimension, snapshot, mapper, obfuscator } => {
                let framed = mc_world::frame_bedrock_chunk_packet(
                    pos,
                    dimension,
                    snapshot.parts(),
                    mapper.as_ref(),
                    obfuscator.as_deref(),
                );
                let _ = resp.send(IoResp::FramedBedrock { pos, generation, framed });
            }
        }
    }
}


/// Two priorities inside one worker (vanilla `IOWorker`'s
/// `Priority.FOREGROUND` for reads/frames vs the `tellStorePending`
/// BACKGROUND writes, `IOWorker`): while writes are queued,
/// every newly received `Load`/`LoadEntities`/`Frame` is served before the
/// next write runs, so a player load waits for the one write in flight —
/// never the whole autosave/pregen backlog — and writes and `Flush`es
/// still execute in exact queue order (the region file's bytes depend on
/// the sector allocator seeing saves in that order).
///
/// Read-after-write coherence is `pendingWrites`
/// (`IOWorker`): a read queued behind a write for the *same*
/// chunk is answered from that write's own payload — it never goes to
/// disk, so it trivially sees the data its queue position guarantees.
/// `Stop` ends the worker after every request queued *before* it ran;
/// anything behind it is dropped (the old `return`-on-`Stop` did the
/// same).
fn worker(
    dir: PathBuf,
    edir: PathBuf,
    range: HeightRange,
    rx: Receiver<IoReq>,
    resp: Sender<IoResp>,
    pending_saves: Arc<AtomicUsize>,
) {
    let mut files = RegionCache::new(dir);
    // Entity region files are owned by the same worker as the chunk region
    // files of that region key (one `RegionFile` per file, per worker).
    let mut efiles = RegionCache::new(edir);
    // Reuse the same buffers and inflater for chunk and entity region reads.
    let mut scratch = ReadScratch::new();
    // Reusable named-NBT scratch for `SaveOwned` / `SaveEntities` encodes.
    let mut nbt_scratch: Vec<u8> = Vec::with_capacity(64 * 1024);
    // Reusable zlib compressor for batched `IoReq::Save` raw NBT payloads.
    let mut zlib_comp = flate2::Compress::new(
        flate2::Compression::new(mc_world::anvil::region_zlib_level()),
        true,
    );
    let mut zlib_level = mc_world::anvil::region_zlib_level();
    // Queued writes/flush/stop, in channel order — the BACKGROUND side.
    let mut writes: VecDeque<IoReq> = VecDeque::new();
    // One drain's reads, sorted so every queued `Frame` runs before the
    // loads ahead of it in the channel: a frame unblocks a send the client
    // is already waiting on, while a load only makes a chunk sendable a few
    // batches later (a frame behind ~200 region reads took 0.5-3 s and the
    // tick-thread fail-safe framed it inline instead — measured on a join).
    // Frames keep channel order between themselves, and so do loads: the
    // sort is stable and only reorders ACROSS the two classes.
    let mut reads: Vec<IoReq> = Vec::new();
    let mut needs_trim = false;
    'outer: loop {
        // Serve every pending read/frame before the next write.
        reads.clear();
        while let Ok(req) = rx.try_recv() {
            match req {
                IoReq::Load(_)
                | IoReq::LoadEntities(_)
                | IoReq::Frame { .. }
                | IoReq::FrameBedrock { .. } => reads.push(req),
                other => writes.push_back(other),
            }
        }
        if !reads.is_empty() {
            needs_trim = true;
            reads.sort_by_key(|req| !matches!(req, IoReq::Frame { .. } | IoReq::FrameBedrock { .. }));
            for req in reads.drain(..) {
                serve_read(req, &mut writes, &mut files, &mut efiles, &mut scratch, range, &resp);
            }
        }
        // Batch consecutive chunk saves (`Save` / `SaveOwned`) grouped by region
        // through `RegionFile::write_compressed_batch` so multi-chunk autosaves,
        // unloads, and `/pregen` flush headers once per region instead of 2×N.
        if writes.len() >= 2
            && matches!(writes.front(), Some(IoReq::Save { .. } | IoReq::SaveOwned { .. }))
            && matches!(writes.get(1), Some(IoReq::Save { .. } | IoReq::SaveOwned { .. }))
        {
            needs_trim = true;
            exec_save_batch(
                &mut writes,
                &mut files,
                &mut zlib_comp,
                &mut zlib_level,
                &resp,
                &pending_saves,
            );
            continue;
        }
        match writes.pop_front() {
            Some(req) => {
                needs_trim = true;
                if exec_write(req, &mut files, &mut efiles, &mut nbt_scratch, &resp, &pending_saves) {
                    break 'outer;
                }
            }
            None => {
                // One-shot allocator trim after 2 s idle, then block indefinitely
                // on kernel futex (zero periodic idle wakeups, zero spin-yield).
                let recv_res = if needs_trim {
                    match rx.recv_timeout(std::time::Duration::from_secs(2)) {
                        Ok(req) => Ok(req),
                        Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                            if nbt_scratch.capacity() > 256 * 1024 {
                                nbt_scratch = Vec::with_capacity(64 * 1024);
                            }
                            crate::trim_thread_allocator();
                            needs_trim = false;
                            continue 'outer;
                        }
                        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => Err(()),
                    }
                } else {
                    rx.recv().map_err(|_| ())
                };
                match recv_res {
                    Ok(req) => match req {
                        IoReq::Load(_)
                        | IoReq::LoadEntities(_)
                        | IoReq::Frame { .. }
                        | IoReq::FrameBedrock { .. } => {
                            needs_trim = true;
                            serve_read(req, &mut writes, &mut files, &mut efiles, &mut scratch, range, &resp);
                        }
                        other => writes.push_back(other),
                    },
                    Err(()) => break 'outer,
                }
            }
        }
    }
    efiles.close_all();
    files.close_all();
}

/// Maximum consecutive chunk saves coalesced into a single per-region
/// `write_compressed_batch` pass before yielding back to foreground reads/frames.
const SAVE_BATCH_MAX: usize = 32;

/// Drain up to [`SAVE_BATCH_MAX`] consecutive `Save` / `SaveOwned` requests from
/// `writes`, compress their NBT payloads, group by region key in first-seen
/// order, and persist each region with a single `write_compressed_batch` call.
fn exec_save_batch(
    writes: &mut VecDeque<IoReq>,
    files: &mut RegionCache,
    zlib_comp: &mut flate2::Compress,
    zlib_level: &mut u32,
    resp: &Sender<IoResp>,
    pending_saves: &AtomicUsize,
) {
    let mut encoded: Vec<(ChunkPos, Vec<u8>)> = Vec::with_capacity(SAVE_BATCH_MAX);
    while encoded.len() < SAVE_BATCH_MAX
        && matches!(writes.front(), Some(IoReq::Save { .. } | IoReq::SaveOwned { .. }))
    {
        match writes.pop_front().expect("checked front") {
            IoReq::SaveOwned { pos, chunk } => {
                match mc_world::ChunkStore::encode_chunk_compressed(&chunk) {
                    Ok(compressed) => encoded.push((pos, compressed)),
                    Err(e) => {
                        let _ = resp.send(IoResp::Saved { pos, error: Some(format!("encode: {e}")) });
                        let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
                    }
                }
            }
            IoReq::Save { pos, nbt } => {
                let want = mc_world::anvil::region_zlib_level();
                zlib_comp.reset();
                if want != *zlib_level {
                    if zlib_comp.set_level(flate2::Compression::new(want)).is_err() {
                        *zlib_comp = flate2::Compress::new(flate2::Compression::new(want), true);
                    }
                    *zlib_level = want;
                }
                let mut compressed = Vec::with_capacity((nbt.len() / 2).max(1024));
                loop {
                    let consumed = zlib_comp.total_in() as usize;
                    match zlib_comp.compress_vec(
                        &nbt[consumed..],
                        &mut compressed,
                        flate2::FlushCompress::Finish,
                    ) {
                        Ok(flate2::Status::StreamEnd) => break,
                        Ok(_) => compressed.reserve(compressed.capacity() / 2 + 1024),
                        Err(e) => {
                            let _ = resp.send(IoResp::Saved { pos, error: Some(format!("compress: {e}")) });
                            let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
                            compressed.clear();
                            break;
                        }
                    }
                }
                if !compressed.is_empty() {
                    encoded.push((pos, compressed));
                }
            }
            _ => unreachable!(),
        }
    }
    if encoded.is_empty() {
        return;
    }

    let mut region_order: Vec<(i32, i32)> = Vec::new();
    let mut by_region: rustc_hash::FxHashMap<(i32, i32), Vec<usize>> = rustc_hash::FxHashMap::default();
    for (idx, (pos, _)) in encoded.iter().enumerate() {
        let rk = region_key(*pos);
        by_region
            .entry(rk)
            .or_insert_with(|| {
                region_order.push(rk);
                Vec::new()
            })
            .push(idx);
    }

    for rk in region_order {
        let Some(indices) = by_region.remove(&rk) else {
            continue;
        };
        let batch_res: Result<(), String> = (|| {
            let rf = files
                .get_or_open(rk, true)
                .map_err(|e| format!("open {rk:?}: {e}"))?
                .ok_or_else(|| format!("cannot create region {rk:?}"))?;
            let pairs: Vec<(ChunkPos, &[u8])> = indices
                .iter()
                .map(|&i| (encoded[i].0, encoded[i].1.as_slice()))
                .collect();
            rf.write_compressed_batch(&pairs)
                .map_err(|e| format!("write batch {rk:?}: {e}"))
        })();
        match batch_res {
            Ok(()) => {
                for &i in &indices {
                    let pos = encoded[i].0;
                    crate::savetrace::record(|| format!("written chunk {} {}", pos.x, pos.z));
                    let _ = resp.send(IoResp::Saved { pos, error: None });
                    let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
                }
            }
            Err(err) => {
                for &i in &indices {
                    let pos = encoded[i].0;
                    let _ = resp.send(IoResp::Saved { pos, error: Some(err.clone()) });
                    let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
                }
            }
        }
    }
}

/// The FOREGROUND half of one request: a chunk/entity load or an
/// off-thread frame. `writes` is the not-yet-executed write backlog — the
/// only writes a read must see, since every earlier write already ran.
fn serve_read(
    req: IoReq,
    writes: &mut VecDeque<IoReq>,
    files: &mut RegionCache,
    efiles: &mut RegionCache,
    scratch: &mut ReadScratch,
    range: HeightRange,
    resp: &Sender<IoResp>,
) {
    match req {
        IoReq::Load(pos) => {
            // Newest pending write for this pos = what the FIFO answer
            // would have been.
            let dep = writes.iter_mut().rev().find(|w| {
                matches!(w,
                    IoReq::Save { pos: p, .. } | IoReq::SaveOwned { pos: p, .. }
                        if *p == pos)
            });
            let msg = match dep.and_then(save_payload) {
                Some(nbt) => loaded(pos, decode_chunk(nbt, range, pos)),
                None => loaded(pos, load_chunk(files, range, pos, scratch)),
            };
            let _ = resp.send(msg);
        }
        IoReq::LoadEntities(pos) => {
            // Region read + NBT decode both run here
            // (`EntityStorage.loadEntities` on the deserializer queue).
            let dep = writes.iter().rev().find(|w| {
                matches!(w, IoReq::SaveEntities { pos: p, .. } if *p == pos)
            });
            let result = match dep {
                // `pendingWrites` answer: the stored compound is the queued
                // tag itself (`STORE_EMPTY`/`None` = cleared, `emptyChunk`).
                Some(IoReq::SaveEntities { tag: Some(tag), .. }) => {
                    crate::entityio::parse_entities(tag, pos).map(Some)
                }
                Some(IoReq::SaveEntities { tag: None, .. }) => Ok(None),
                _ => crate::entityio::load_entity_chunk(efiles, pos, scratch),
            };
            let resp_msg = match result {
                Ok(entities) => IoResp::EntitiesLoaded { pos, entities, error: None },
                Err(e) => IoResp::EntitiesLoaded { pos, entities: None, error: Some(e) },
            };
            let _ = resp.send(resp_msg);
        }
        IoReq::Frame { pos, generation, snapshot, threshold, section_encoder } => {
            // Pure CPU: encode + zlib on this worker; the tick thread
            // only ever enqueues the finished bytes. Skipping the wait
            // for the file map keeps frames unaffected by I/O stalls.
            let framed = mc_world::packet::frame_chunk_packet_with_encoder(
                pos,
                snapshot.parts(),
                threshold,
                section_encoder.as_deref(),
            );
            let _ = resp.send(IoResp::Framed { pos, generation, threshold, framed });
        }
        IoReq::FrameBedrock { pos, generation, dimension, snapshot, mapper, obfuscator } => {
            let framed = mc_world::frame_bedrock_chunk_packet(
                pos,
                dimension,
                snapshot.parts(),
                mapper.as_ref(),
                obfuscator.as_deref(),
            );
            let _ = resp.send(IoResp::FramedBedrock { pos, generation, framed });
        }
        _ => unreachable!("only reads reach serve_read"),
    }
}

/// The BACKGROUND half: one write or `Flush`, in queue order. Returns
/// `true` on `Stop` (everything queued behind it is dropped).
fn exec_write(
    req: IoReq,
    files: &mut RegionCache,
    efiles: &mut RegionCache,
    nbt_scratch: &mut Vec<u8>,
    resp: &Sender<IoResp>,
    pending_saves: &AtomicUsize,
) -> bool {
    match req {
        IoReq::Save { pos, nbt } => {
            let _ = resp.send(save_chunk(files, pos, &nbt));
            let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
        }
        IoReq::SaveOwned { pos, chunk } => {
            // Stream directly into the worker's reusable NBT buffer without
            // allocating an intermediate Compound DOM tree.
            match mc_world::write_chunk_nbt_bytes(&chunk, nbt_scratch) {
                Ok(()) => {
                    let _ = resp.send(save_chunk(files, pos, nbt_scratch));
                }
                Err(e) => {
                    let _ = resp.send(IoResp::Saved { pos, error: Some(format!("encode: {e}")) });
                }
            }
            let _ = pending_saves.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1));
        }
        IoReq::SaveEntities { pos, tag } => {
            // The NBT encode runs here, off the tick thread.
            let has_tag = if let Some(tag) = tag {
                nbt_scratch.clear();
                let _ = mc_nbt::write_named("", &tag, nbt_scratch);
                true
            } else {
                false
            };
            let result = crate::entityio::save_entity_chunk(
                efiles,
                pos,
                has_tag.then_some(nbt_scratch.as_slice()),
                // Live saves stamp the wall clock, as vanilla.
                None,
            );
            if result.is_ok() {
                crate::savetrace::record(|| format!("written entity {} {}", pos.x, pos.z));
            }
            let _ = resp.send(IoResp::EntitiesSaved { pos, error: result.err() });
        }
        IoReq::Flush => {
            // `RegionFileStorage.flush` (`RegionFileStorage`):
            // `sync_data` every open region handle, keeping the files (and
            // their parsed headers) open for the next access — vanilla
            // closes only at the 256-entry LRU cap or on `close`, never on
            // `synchronize`.
            for files in [&mut *efiles, &mut *files] {
                if let Err(e) = files.sync_all() {
                    tracing::warn!("region flush failed: {e}");
                }
            }
            let _ = resp.send(IoResp::Flushed);
        }
        IoReq::Fence(fence) => fence.arrive(),
        IoReq::Stop => return true,
        IoReq::Load(_)
        | IoReq::LoadEntities(_)
        | IoReq::Frame { .. }
        | IoReq::FrameBedrock { .. } => {
            unreachable!("reads never enter the write backlog")
        }
    }
    false
}

/// The serialized named-NBT a queued chunk write carries — the byte source
/// a read-after-write answer needs (`IOWorker.PendingStore.data`,
/// `IOWorker`). `Save` owns its bytes already; `SaveOwned`
/// encodes here (once — the request is upgraded to `Save` so the eventual
/// write stores the same bytes without encoding twice). `None` = not
/// usable (encode failure): the caller falls back to the disk path and the
/// write reports its encode error when it runs.
fn save_payload(req: &mut IoReq) -> Option<&[u8]> {
    if let IoReq::SaveOwned { pos, chunk } = req {
        let mut nbt = Vec::with_capacity(64 * 1024);
        mc_world::write_chunk_nbt_bytes(chunk, &mut nbt).ok()?;
        *req = IoReq::Save { pos: *pos, nbt };
    }
    match req {
        IoReq::Save { nbt, .. } => Some(nbt),
        _ => None,
    }
}

/// Shared by the region read and the pending-write answer to `loadAsync`
/// (`IOWorker`).
fn decode_chunk(nbt: &[u8], range: HeightRange, pos: ChunkPos) -> Result<Option<Chunk>, String> {
    let mut chunk = chunk_from_nbt_bytes(nbt, range).map_err(|e| match e {
        ChunkDecodeError::Nbt(e) => format!("nbt {pos:?}: {e}"),
        ChunkDecodeError::Conv(e) => format!("conv {pos:?}: {e}"),
    })?;
    if let Some(c) = chunk.as_mut()
        && c.pos != pos
    {
        tracing::warn!("chunk {pos:?} misplaced (header {:?})", c.pos);
        c.pos = pos;
    }
    Ok(chunk)
}

fn loaded(pos: ChunkPos, result: Result<Option<Chunk>, String>) -> IoResp {
    match result {
        Ok(chunk) => IoResp::Loaded { pos, chunk, error: None },
        Err(e) => IoResp::Loaded { pos, chunk: None, error: Some(e) },
    }
}

fn format_anvil_read_err(prefix: &str, err: mc_world::AnvilError) -> String {
    match &err {
        mc_world::AnvilError::Io(io) if io.raw_os_error().is_some() => {
            format!("io-transient: {prefix}: {err}")
        }
        _ => format!("{prefix}: {err}"),
    }
}

fn load_chunk(
    files: &mut RegionCache,
    range: HeightRange,
    pos: ChunkPos,
    scratch: &mut ReadScratch,
) -> Result<Option<Chunk>, String> {
    let key = region_key(pos);
    let Some(rf) = files
        .get_or_open(key, false)
        .map_err(|e| format_anvil_read_err(&format!("open {key:?}"), e))?
    else {
        return Ok(None);
    };
    let Some(bytes) = rf
        .read_chunk(pos, scratch)
        .map_err(|e| format_anvil_read_err(&format!("read {pos:?}"), e))?
    else {
        return Ok(None);
    };
    decode_chunk(bytes, range, pos)
}

fn save_chunk(
    files: &mut RegionCache,
    pos: ChunkPos,
    nbt: &[u8],
) -> IoResp {
    let key = region_key(pos);
    let result = (|| -> Result<(), String> {
        let rf = files
            .get_or_open(key, true)
            .map_err(|e| format!("open {key:?}: {e}"))?
            .ok_or_else(|| format!("cannot create region {key:?}"))?;
        rf.write_chunk(pos, nbt).map_err(|e| format!("write {pos:?}: {e}"))
    })();
    match result {
        Ok(()) => {
            crate::savetrace::record(|| format!("written chunk {} {}", pos.x, pos.z));
            IoResp::Saved { pos, error: None }
        }
        Err(e) => IoResp::Saved { pos, error: Some(e) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::BlockState;
    use mc_data::math::BlockPos;
    use mc_nbt::{Compound, Tag};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "beichen-chunkio-{}-{tag}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(dir.join("entities")).unwrap();
        dir
    }

    /// Serialized named-NBT for a chunk with one stone block.
    fn chunk_nbt(pos: ChunkPos, y: i32) -> (Chunk, Vec<u8>) {
        let mut chunk = Chunk::new(pos, HeightRange::OVERWORLD);
        chunk.set_block(
            BlockPos { x: pos.x * 16 + 3, y, z: pos.z * 16 + 3 },
            BlockState::from_id(1).unwrap(),
        );
        let tag = mc_world::chunk_to_nbt(&chunk);
        let mut buf = Vec::new();
        mc_nbt::write_named("", &tag, &mut buf).unwrap();
        (chunk, buf)
    }

    fn block_at(chunk: &Chunk, pos: ChunkPos, y: i32) -> BlockState {
        chunk.get_block(BlockPos { x: pos.x * 16 + 3, y, z: pos.z * 16 + 3 })
    }

    struct Sink {
        tx: Sender<IoResp>,
        rx: Receiver<IoResp>,
    }
    impl Sink {
        fn new() -> Self {
            let (tx, rx) = crossbeam_channel::unbounded();
            Self { tx, rx }
        }
        fn take(&self) -> Vec<IoResp> {
            self.rx.try_iter().collect()
        }
    }

    /// The worker loop scripted with `reqs` already queued: reads/frames
    /// are served in queue order while writes land in the backlog, which
    /// drains afterward — exactly what `worker` does for the same input.
    fn run_script(
        reqs: Vec<IoReq>,
        files: &mut RegionCache,
        efiles: &mut RegionCache,
        resp: &Sender<IoResp>,
    ) {
        let mut scratch = ReadScratch::new();
        let mut writes: VecDeque<IoReq> = VecDeque::new();
        for req in reqs {
            match req {
                IoReq::Load(_) | IoReq::LoadEntities(_) | IoReq::Frame { .. } => {
                    serve_read(req, &mut writes, files, efiles, &mut scratch, HeightRange::OVERWORLD, resp);
                }
                other => writes.push_back(other),
            }
        }
        let pending = AtomicUsize::new(0);
        while let Some(req) = writes.pop_front() {
            exec_write(req, files, efiles, &mut Vec::new(), resp, &pending);
        }
    }

    /// A `Load` sitting behind queued saves for the same chunk must be
    /// answered with the *saved* data and before the saves run
    /// (`IOWorker.loadAsync` reads `pendingWrites`).
    #[test]
    fn load_ahead_of_queued_save_sees_pending_bytes() {
        let dir = temp_dir("dep-load");
        let mut files = RegionCache::new(&dir);
        let mut efiles = RegionCache::new(dir.join("entities"));
        let pos = ChunkPos::new(1, 1);
        // One stored version already on disk (the stale answer a naive
        // priority queue would return if it skipped the save).
        let (_, old_nbt) = chunk_nbt(pos, 60);
        {
            let batch = vec![IoReq::Save { pos, nbt: old_nbt }, IoReq::Flush];
            let sink = Sink::new();
            run_script(batch, &mut files, &mut efiles, &sink.tx);
            sink.take();
        }
        let (_, new_nbt) = chunk_nbt(pos, 120);
        let other = ChunkPos::new(2, 2);
        let (_, other_nbt) = chunk_nbt(other, 61);
        let batch = vec![
            IoReq::Save { pos: other, nbt: other_nbt }, // unrelated write ahead
            IoReq::Save { pos, nbt: new_nbt },          // the queued rewrite
            IoReq::Load(pos),
        ];
        let sink = Sink::new();
        run_script(batch, &mut files, &mut efiles, &sink.tx);
        let resps = sink.take();
        // Priority proof: the load's response is emitted before either save.
        assert!(matches!(resps[0], IoResp::Loaded { pos: p, .. } if p == pos));
        let IoResp::Loaded { chunk: Some(chunk), error: None, .. } = &resps[0] else {
            panic!("expected a successful load, got {:?}", resps.len());
        };
        assert_eq!(block_at(chunk, pos, 120), BlockState::from_id(1).unwrap());
        assert_eq!(
            block_at(chunk, pos, 60),
            BlockState::AIR,
            "the load must see the queued rewrite, not the stored bytes"
        );
        assert!(matches!(resps[1], IoResp::Saved { pos: p, .. } if p == other));
        assert!(matches!(resps[2], IoResp::Saved { pos: p, .. } if p == pos));
        // And the pending save still landed on disk in queue order.
        let mut files2 = RegionCache::new(&dir);
        let Some(on_disk) =
            load_chunk(&mut files2, HeightRange::OVERWORLD, pos, &mut ReadScratch::new()).unwrap()
        else {
            panic!("saved chunk must be on disk")
        };
        assert_eq!(block_at(&on_disk, pos, 120), BlockState::from_id(1).unwrap());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Same coherence for a `SaveOwned` snapshot: the load decodes the
    /// snapshot's NBT and the write upgrades to the same bytes once.
    #[test]
    fn load_ahead_of_queued_save_owned_sees_snapshot() {
        let dir = temp_dir("dep-owned");
        let mut files = RegionCache::new(&dir);
        let mut efiles = RegionCache::new(dir.join("entities"));
        let pos = ChunkPos::new(4, 4);
        let (chunk, _) = chunk_nbt(pos, 150);
        let batch = vec![
            IoReq::SaveOwned { pos, chunk: Box::new(chunk) },
            IoReq::Load(pos),
        ];
        let sink = Sink::new();
        run_script(batch, &mut files, &mut efiles, &sink.tx);
        let resps = sink.take();
        assert!(matches!(resps[0], IoResp::Loaded { pos: p, .. } if p == pos));
        let IoResp::Loaded { chunk: Some(chunk), .. } = &resps[0] else {
            panic!("expected a successful load")
        };
        assert_eq!(block_at(chunk, pos, 150), BlockState::from_id(1).unwrap());
        assert!(matches!(resps[1], IoResp::Saved { pos: p, error: None } if p == pos));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A load with no queued write for its position still reads disk.
    #[test]
    fn load_without_pending_write_reads_disk() {
        let dir = temp_dir("dep-none");
        let mut files = RegionCache::new(&dir);
        let mut efiles = RegionCache::new(dir.join("entities"));
        let pos = ChunkPos::new(5, 5);
        let (_, nbt) = chunk_nbt(pos, 70);
        let batch = vec![IoReq::Save { pos, nbt }];
        let sink = Sink::new();
        run_script(batch, &mut files, &mut efiles, &sink.tx);
        sink.take();
        let batch = vec![IoReq::Load(pos)];
        run_script(batch, &mut files, &mut efiles, &sink.tx);
        let resps = sink.take();
        let IoResp::Loaded { chunk: Some(chunk), .. } = &resps[0] else {
            panic!("expected a successful load")
        };
        assert_eq!(block_at(chunk, pos, 70), BlockState::from_id(1).unwrap());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `LoadEntities` sees a queued `SaveEntities` tag the same way, and a
    /// queued `STORE_EMPTY` (`None`) reads back as no stored entities.
    #[test]
    fn entity_load_ahead_of_queued_save_sees_pending_tag() {
        let dir = temp_dir("dep-entity");
        let mut files = RegionCache::new(&dir);
        let mut efiles = RegionCache::new(dir.join("entities"));
        let pos = ChunkPos::new(6, 6);
        let mut compound = Compound::new();
        compound.put_str("id", "minecraft:chicken");
        let tag = crate::entityio::chunk_entities_nbt(pos, vec![compound]);
        let batch = vec![
            IoReq::SaveEntities { pos, tag: Some(tag) },
            IoReq::LoadEntities(pos),
        ];
        let sink = Sink::new();
        run_script(batch, &mut files, &mut efiles, &sink.tx);
        let resps = sink.take();
        let IoResp::EntitiesLoaded { entities: Some(entities), error: None, .. } = &resps[0] else {
            panic!("expected stored entities")
        };
        assert_eq!(entities.len(), 1);
        assert_eq!(entities[0].get("id"), Some(&Tag::String("minecraft:chicken".into())));
        assert!(matches!(resps[1], IoResp::EntitiesSaved { pos: p, .. } if p == pos));
        // STORE_EMPTY queued in front of the load → empty chunk.
        let batch = vec![
            IoReq::SaveEntities { pos, tag: None },
            IoReq::LoadEntities(pos),
        ];
        run_script(batch, &mut files, &mut efiles, &sink.tx);
        let resps = sink.take();
        assert!(matches!(
            resps[0],
            IoResp::EntitiesLoaded { entities: None, error: None, .. }
        ));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `Flush` must not close handles (and must not drop the data): a
    /// flush in the middle of the batch keeps the cache populated, and a
    /// subsequent write+load still works on the open handle.
    #[test]
    fn region_presence_index_tracks_absent_present_and_corrupt() {
        let dir = temp_dir("presence");
        let region_dir = dir.join("region");
        std::fs::create_dir_all(&region_dir).unwrap();
        let mut idx = RegionPresenceIndex::new(region_dir.clone());

        let p0 = ChunkPos::new(0, 0);
        let p1 = ChunkPos::new(5, 7);
        assert!(idx.is_definitely_absent(p0));
        assert!(idx.is_definitely_absent(p1));
        idx.mark_present(p0);
        assert!(!idx.is_definitely_absent(p0));
        assert!(idx.is_definitely_absent(p1));

        // Write a real region file with one chunk and open a fresh index.
        let (chunk, nbt) = chunk_nbt(ChunkPos::new(33, 2), 64);
        let mut rf = mc_world::RegionFile::open(
            &region_dir.join("r.1.0.mca"),
            &region_dir,
            true,
        )
        .unwrap();
        rf.write_chunk(chunk.pos, &nbt).unwrap();
        drop(rf);
        let mut idx2 = RegionPresenceIndex::new(region_dir.clone());
        assert!(!idx2.is_definitely_absent(ChunkPos::new(33, 2)));
        assert!(idx2.is_definitely_absent(ChunkPos::new(34, 2)));

        // Truncated/corrupt header must fail closed (never report definitely absent).
        std::fs::write(region_dir.join("r.-1.-1.mca"), [0u8; 512]).unwrap();
        assert!(!idx2.is_definitely_absent(ChunkPos::new(-1, -1)));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn flush_keeps_handles_and_data() {
        let dir = temp_dir("flush-open");
        let mut files = RegionCache::new(&dir);
        let mut efiles = RegionCache::new(dir.join("entities"));
        let pos = ChunkPos::new(7, 7);
        let (_, nbt) = chunk_nbt(pos, 80);
        let (_, nbt2) = chunk_nbt(ChunkPos::new(8, 8), 90);
        let batch = vec![
            IoReq::Save { pos, nbt },
            IoReq::Flush,
            IoReq::Save { pos: ChunkPos::new(8, 8), nbt: nbt2 },
            IoReq::Flush,
        ];
        let sink = Sink::new();
        run_script(batch, &mut files, &mut efiles, &sink.tx);
        let resps = sink.take();
        assert!(matches!(resps[0], IoResp::Saved { .. }));
        assert!(matches!(resps[1], IoResp::Flushed));
        assert!(matches!(resps[2], IoResp::Saved { .. }));
        assert!(matches!(resps[3], IoResp::Flushed));
        // The handle stayed open across both flushes (LRU still holds it)
        // and the data is on disk: a fresh store reads both chunks.
        assert_eq!(files.len(), 1, "one region handle still cached");
        let mut verify = RegionCache::new(&dir);
        let mut scratch = ReadScratch::new();
        for (p, y) in [(pos, 80), (ChunkPos::new(8, 8), 90)] {
            let Some(chunk) = load_chunk(&mut verify, HeightRange::OVERWORLD, p, &mut scratch).unwrap()
            else {
                panic!("chunk {p:?} missing")
            };
            assert_eq!(block_at(&chunk, p, y), BlockState::from_id(1).unwrap());
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
