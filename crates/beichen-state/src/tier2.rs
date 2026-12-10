//! Tier 2 intra-tick fork-join parallelism (`rayon::ThreadPool` + persistent
//! [`WorkerScratchPool`]).
//!
//! Vanilla's tick thread stays the single owner of `Server` across phase
//! boundaries (Tier 1). Inside heavy read/compute phases (random ticks, natural
//! spawning, entity-sync framing, and Pass 3B mob AI/physics), the tick thread
//! forks read-only / disjoint-slice work across this bounded worker pool and
//! joins deterministically back onto the tick thread before applying mutations.
//!
//! Key invariants:
//! - **Physical-core default capped to `[2, 8]`:** avoids oversubscribing VPS
//!   nodes where Tokio I/O, chunk generation, and region I/O pools run
//!   alongside Tier 2. On Linux, parses `/sys/devices/system/cpu/cpu*/topology/core_id`
//!   (deduplicated per `(physical_package_id, core_id)`); falls back to
//!   `available_parallelism() / 2` on other platforms or restricted containers.
//! - **Persistent [`WorkerScratchPool`]:** workers check out a reusable
//!   [`WorkerScratch`] once per batch via [`ScratchGuard`] (zero per-entity
//!   locking, impossible to self-deadlock under rayon work-stealing). Buffers
//!   retain capacity across ticks via `.clear()` / `bump.reset()`, with a
//!   coarse high-water-mark shrink every 1,200 ticks (60 s) whenever
//!   `capacity > 4 * high_water_mark`.

use std::path::Path;
use std::sync::Arc;

use beichen_world::fork_join::ForkJoinPool;
use bytes::Bytes;
use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use parking_lot::Mutex;
use rustc_hash::FxHashSet;

use crate::effects::EffectBatch;

/// Lower bound for auto-detected Tier 2 worker threads (`1` = serial fallback on `<= 2` vCPU hosts).
pub const DEFAULT_MIN_THREADS: usize = 1;
/// Upper bound for auto-detected Tier 2 worker threads (prevents oversubscription
/// alongside Tokio I/O, chunkgen, and region I/O pools).
pub const DEFAULT_MAX_THREADS: usize = 8;
/// Hard ceiling for explicit `tier2-threads` / `BEICHEN_TIER2_THREADS` overrides.
pub const MAX_EXPLICIT_THREADS: usize = 64;
/// Cadence (in game ticks, 60 s at 20 TPS) for coarse scratch high-water-mark shrinking.
pub const SCRATCH_SHRINK_INTERVAL_TICKS: u64 = 1_200;

/// Per-worker reusable scratch buffers owned by [`WorkerScratchPool`].
///
/// Checked out once per worker batch via [`WorkerScratchPool::checkout`].
/// Dropping the [`ScratchGuard`] folds current buffer lengths into the
/// 1,200-tick high-water marks, clears all collections while retaining their
/// allocated capacities, and returns the scratch to the pool.
pub struct WorkerScratch {
    /// Mergeable deferred side-effect intents (Stage 3 Pass 3B parallel mob AI).
    pub effects: EffectBatch,
    /// Collected random-tick block/fluid hits for one contiguous chunk partition.
    pub random_hits: Vec<(BlockPos, BlockState)>,
    /// Wire-framing scratch buffer for parallel entity-sync packet encoding.
    pub frame_encode_buf: Vec<u8>,
    /// Temporary entity ID scratch (spatial queries, spawn/sync gathers).
    pub temp_eids: Vec<i32>,
    /// Per-tick bump arena for transient batch allocations.
    pub bump: bumpalo::Bump,

    // Coarse 1,200-tick (60 s) high-water marks.
    hwm_effects: usize,
    hwm_random_hits: usize,
    hwm_frame_encode_buf: usize,
    hwm_temp_eids: usize,
    hwm_bump_bytes: usize,
}

impl Default for WorkerScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkerScratch {
    /// Create an empty scratch instance (zero upfront heap allocations).
    pub fn new() -> Self {
        Self {
            effects: EffectBatch::default(),
            random_hits: Vec::new(),
            frame_encode_buf: Vec::new(),
            temp_eids: Vec::new(),
            bump: bumpalo::Bump::new(),
            hwm_effects: 0,
            hwm_random_hits: 0,
            hwm_frame_encode_buf: 0,
            hwm_temp_eids: 0,
            hwm_bump_bytes: 0,
        }
    }

    /// Record the current length of [`Self::random_hits`] into its 60 s high-water mark.
    #[inline]
    pub fn note_random_hits_len(&mut self) {
        self.hwm_random_hits = self.hwm_random_hits.max(self.random_hits.len());
    }

    /// Record the current length of [`Self::frame_encode_buf`] into its 60 s high-water mark.
    #[inline]
    pub fn note_frame_encode_len(&mut self) {
        self.hwm_frame_encode_buf = self.hwm_frame_encode_buf.max(self.frame_encode_buf.len());
    }

    /// Record the current length of [`Self::temp_eids`] into its 60 s high-water mark.
    #[inline]
    pub fn note_temp_eids_len(&mut self) {
        self.hwm_temp_eids = self.hwm_temp_eids.max(self.temp_eids.len());
    }

    /// Record the current total length of [`Self::effects`] into its 60 s high-water mark.
    #[inline]
    pub fn note_effects_len(&mut self) {
        self.hwm_effects = self.hwm_effects.max(self.effects.total_len());
    }

    /// Record the current allocated bytes of [`Self::bump`] into its 60 s high-water mark.
    #[inline]
    pub fn note_bump_bytes(&mut self) {
        self.hwm_bump_bytes = self.hwm_bump_bytes.max(self.bump.allocated_bytes());
    }

    /// Frame one wire packet `(id, body)` using [`Self::frame_encode_buf`] without
    /// touching thread-local storage or allocating an intermediate `Vec`.
    #[inline]
    pub fn encode_frame_bytes(
        &mut self,
        id: i32,
        body: &[u8],
        threshold: Option<usize>,
    ) -> Bytes {
        self.frame_encode_buf.clear();
        self.frame_encode_buf.reserve(body.len() + 16);
        mc_protocol::codec::encode_frame(id, body, threshold, &mut self.frame_encode_buf);
        self.note_frame_encode_len();
        Bytes::copy_from_slice(&self.frame_encode_buf)
    }

    /// Fold current lengths into high-water marks and clear every buffer while
    /// retaining allocated capacities for the next tick.
    pub fn reset(&mut self) {
        self.note_effects_len();
        self.note_random_hits_len();
        self.note_frame_encode_len();
        self.note_temp_eids_len();
        self.note_bump_bytes();

        self.effects.clear();
        self.random_hits.clear();
        self.frame_encode_buf.clear();
        self.temp_eids.clear();
        self.bump.reset();
    }

    /// Shrink any buffer whose `capacity > 4 * high_water_mark` and reset all
    /// high-water marks for the next 1,200-tick window. Returns `true` if at
    /// least one buffer was shrunk.
    pub fn maybe_shrink(&mut self) -> bool {
        let mut shrunk = false;

        if self.effects.shrink_if_oversized(self.hwm_effects) {
            shrunk = true;
        }
        if shrink_vec_if_oversized(&mut self.random_hits, self.hwm_random_hits) {
            shrunk = true;
        }
        if shrink_vec_if_oversized(&mut self.frame_encode_buf, self.hwm_frame_encode_buf) {
            shrunk = true;
        }
        if shrink_vec_if_oversized(&mut self.temp_eids, self.hwm_temp_eids) {
            shrunk = true;
        }
        let bump_cap = self.bump.allocated_bytes();
        if bump_cap > self.hwm_bump_bytes.saturating_mul(4) {
            self.bump = if self.hwm_bump_bytes == 0 {
                bumpalo::Bump::new()
            } else {
                bumpalo::Bump::with_capacity(self.hwm_bump_bytes.saturating_mul(2))
            };
            shrunk = true;
        }

        self.hwm_effects = 0;
        self.hwm_random_hits = 0;
        self.hwm_frame_encode_buf = 0;
        self.hwm_temp_eids = 0;
        self.hwm_bump_bytes = 0;
        shrunk
    }
}

#[inline]
fn shrink_vec_if_oversized<T>(v: &mut Vec<T>, hwm: usize) -> bool {
    if v.capacity() > hwm.saturating_mul(4) {
        v.shrink_to(hwm.saturating_mul(2));
        true
    } else {
        false
    }
}

/// Pool of persistent [`WorkerScratch`] instances shared by [`Tier2Pool`].
///
/// Workers check out a [`ScratchGuard`] once per batch (`checkout`) and return
/// it automatically on drop — zero per-entity locking and deadlock-free under
/// arbitrary Rayon work-stealing.
pub struct WorkerScratchPool {
    max_slots: usize,
    slots: Mutex<Vec<WorkerScratch>>,
}

impl WorkerScratchPool {
    /// Pre-populate a pool with `slot_count.max(1)` scratch instances.
    pub fn new(slot_count: usize) -> Self {
        let max_slots = slot_count.max(1);
        let mut slots = Vec::with_capacity(max_slots);
        for _ in 0..max_slots {
            slots.push(WorkerScratch::new());
        }
        Self { max_slots, slots: Mutex::new(slots) }
    }

    /// Configured nominal worker slot count (`>= 1`).
    #[inline]
    pub fn slot_count(&self) -> usize {
        self.max_slots
    }

    /// Check out one reusable [`WorkerScratch`] for the duration of a worker batch.
    #[inline]
    pub fn checkout(self: &Arc<Self>) -> ScratchGuard {
        let scratch = self.slots.lock().pop().unwrap_or_default();
        ScratchGuard { pool: Arc::clone(self), scratch: Some(scratch) }
    }

    /// Run coarse high-water-mark shrinking every [`SCRATCH_SHRINK_INTERVAL_TICKS`]
    /// ticks (called once per tick on the tick thread outside parallel sections).
    #[inline]
    pub fn maybe_shrink_all(&self, tick_count: u64) -> bool {
        if tick_count == 0 || tick_count % SCRATCH_SHRINK_INTERVAL_TICKS != 0 {
            return false;
        }
        self.shrink_all_now()
    }

    /// Immediately shrink every oversized buffer across all parked scratch slots
    /// and reset their high-water marks.
    pub fn shrink_all_now(&self) -> bool {
        let mut slots = self.slots.lock();
        if slots.len() > self.max_slots {
            slots.truncate(self.max_slots);
        }
        let mut any = false;
        for ws in slots.iter_mut() {
            if ws.maybe_shrink() {
                any = true;
            }
        }
        any
    }
}

/// RAII checkout guard for a [`WorkerScratch`] owned by [`WorkerScratchPool`].
pub struct ScratchGuard {
    pool: Arc<WorkerScratchPool>,
    scratch: Option<WorkerScratch>,
}

impl std::ops::Deref for ScratchGuard {
    type Target = WorkerScratch;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.scratch.as_ref().expect("ScratchGuard accessed after drop")
    }
}

impl std::ops::DerefMut for ScratchGuard {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.scratch.as_mut().expect("ScratchGuard accessed after drop")
    }
}

impl beichen_world::ticks::RandomHitsScratch for ScratchGuard {
    #[inline]
    fn random_hits_mut(&mut self) -> &mut Vec<(BlockPos, BlockState)> {
        &mut self.random_hits
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        if let Some(mut ws) = self.scratch.take() {
            ws.reset();
            let mut slots = self.pool.slots.lock();
            if slots.len() < self.pool.max_slots.saturating_mul(2) {
                slots.push(ws);
            }
        }
    }
}

/// Map a detected effective core count into Tier 2's default thread count.
///
/// Containers or hosts with `<= 2` effective vCPUs default to `1` (serial) so
/// Tier 2 workers do not contend with Tokio I/O, region I/O, or chunkgen on
/// the same two vCPUs; larger hosts use `effective_cores.min(DEFAULT_MAX_THREADS)`.
#[inline]
pub fn clamp_default_threads(physical_cores: usize) -> usize {
    if physical_cores <= 2 {
        DEFAULT_MIN_THREADS
    } else {
        physical_cores.min(DEFAULT_MAX_THREADS)
    }
}

/// Parse a cgroup v2 `cpu.max` file (`"<quota_us> <period_us>"` or `"max <period_us>"`).
/// Returns the integer vCPU ceiling (`>= 1`) when a finite quota is configured,
/// or `None` when unlimited (`max`) or unparseable.
pub fn parse_cgroup_v2_cpu_max(content: &str) -> Option<usize> {
    let mut parts = content.split_whitespace();
    let quota_str = parts.next()?;
    if quota_str == "max" {
        return None;
    }
    let period_str = parts.next()?;
    let quota: u64 = quota_str.parse().ok()?;
    let period: u64 = period_str.parse().ok()?;
    if quota == 0 || period == 0 {
        return None;
    }
    Some(((quota / period) as usize).max(1))
}

/// Parse cgroup v1 `cpu.cfs_quota_us` and `cpu.cfs_period_us` strings.
/// Returns `None` when unlimited (`quota <= 0`) or unparseable.
pub fn parse_cgroup_v1_cpu_quota(quota_raw: &str, period_raw: &str) -> Option<usize> {
    let quota: i64 = quota_raw.trim().parse().ok()?;
    let period: i64 = period_raw.trim().parse().ok()?;
    if quota <= 0 || period <= 0 {
        return None;
    }
    Some(((quota / period) as usize).max(1))
}

#[cfg(target_os = "linux")]
fn detect_cgroup_cpu_quota() -> Option<usize> {
    let mut tightest: Option<usize> = None;
    let mut record = |limit: Option<usize>| {
        if let Some(v) = limit {
            tightest = Some(tightest.map_or(v, |cur| cur.min(v)));
        }
    };

    // 1) cgroup v2: walk from process's own cgroup up to `/sys/fs/cgroup/cpu.max`
    //    so quotas set on either the container leaf or a parent slice are respected.
    if let Ok(proc_cg) = std::fs::read_to_string("/proc/self/cgroup") {
        for line in proc_cg.lines() {
            if let Some(rel) = line.strip_prefix("0::") {
                let rel_trimmed = rel.trim().trim_start_matches('/');
                let root = Path::new("/sys/fs/cgroup");
                let mut cur = if rel_trimmed.is_empty() {
                    root.to_path_buf()
                } else {
                    root.join(rel_trimmed)
                };
                loop {
                    if let Ok(raw) = std::fs::read_to_string(cur.join("cpu.max")) {
                        record(parse_cgroup_v2_cpu_max(&raw));
                    }
                    if cur == root {
                        break;
                    }
                    if !cur.pop() || !cur.starts_with(root) {
                        break;
                    }
                }
            }
        }
    }
    if let Ok(raw) = std::fs::read_to_string("/sys/fs/cgroup/cpu.max") {
        record(parse_cgroup_v2_cpu_max(&raw));
    }

    // 2) cgroup v1 fallback: `/sys/fs/cgroup/cpu` and `/sys/fs/cgroup/cpu,cpuacct`.
    for dir in ["/sys/fs/cgroup/cpu", "/sys/fs/cgroup/cpu,cpuacct"] {
        let base = Path::new(dir);
        if let (Ok(q), Ok(p)) = (
            std::fs::read_to_string(base.join("cpu.cfs_quota_us")),
            std::fs::read_to_string(base.join("cpu.cfs_period_us")),
        ) {
            record(parse_cgroup_v1_cpu_quota(&q, &p));
        }
    }

    tightest
}

/// Parse unique physical `(package_id, core_id)` pairs from a Linux sysfs CPU
/// directory (`/sys/devices/system/cpu`). Returns `None` if no topology entries
/// are readable (e.g. non-Linux OS or restricted container).
pub fn parse_sysfs_physical_cores(cpu_root: &Path) -> Option<usize> {
    let entries = std::fs::read_dir(cpu_root).ok()?;
    let mut cores: FxHashSet<(u32, u32)> = FxHashSet::default();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(suffix) = name_str.strip_prefix("cpu") else {
            continue;
        };
        if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let topo = entry.path().join("topology");
        let Ok(core_raw) = std::fs::read_to_string(topo.join("core_id")) else {
            continue;
        };
        let Ok(core_id) = core_raw.trim().parse::<u32>() else {
            continue;
        };
        let pkg_id = std::fs::read_to_string(topo.join("physical_package_id"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        cores.insert((pkg_id, core_id));
    }
    (!cores.is_empty()).then_some(cores.len())
}

/// Detect effective CPU cores available to this process.
///
/// On Linux computes `min(sysfs_physical_cores, available_parallelism(), cgroup_cpu_quota)`
/// so containerized 1–2 vCPU VPS nodes on high-core hosts never oversubscribe;
/// falls back to `(available_parallelism() / 2).max(1)` on non-Linux hosts.
pub fn detect_physical_cores() -> usize {
    let avail = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(DEFAULT_MIN_THREADS);
    #[cfg(target_os = "linux")]
    {
        let mut effective = avail;
        if let Some(quota) = detect_cgroup_cpu_quota() {
            effective = effective.min(quota);
        }
        if let Some(phys) = parse_sysfs_physical_cores(Path::new("/sys/devices/system/cpu")) {
            effective = effective.min(phys);
        }
        return effective.max(1);
    }
    #[cfg(not(target_os = "linux"))]
    {
        (avail / 2).max(1)
    }
}

/// Default Tier 2 thread count for this host (`1` serial on `<= 2` effective vCPUs,
/// otherwise effective cores capped at `DEFAULT_MAX_THREADS`).
pub fn default_tier2_threads() -> usize {
    clamp_default_threads(detect_physical_cores())
}

/// Dedicated spin-then-futex fork-join pool + persistent scratch pool owned by
/// `RuntimeServices`.
pub struct Tier2Pool {
    enabled: bool,
    threads: usize,
    pool: Option<Arc<ForkJoinPool>>,
    scratch: Arc<WorkerScratchPool>,
}

impl Tier2Pool {
    /// Build a pool from `beichen.yml` `threading.*` settings plus env overrides
    /// (`BEICHEN_TIER2_ENABLED`, `BEICHEN_TIER2_THREADS`).
    pub fn from_settings(cfg: &beichen_paper::BeichenThreading) -> Self {
        let enabled = match std::env::var("BEICHEN_TIER2_ENABLED").ok().as_deref() {
            Some("0" | "false" | "no" | "off" | "FALSE" | "NO" | "OFF") => false,
            Some("1" | "true" | "yes" | "on" | "TRUE" | "YES" | "ON") => true,
            _ => cfg.tier2_enabled,
        };
        if !enabled {
            tracing::info!("tier2 parallel engine: disabled (serial fallback)");
            return Self::disabled();
        }

        let requested = std::env::var("BEICHEN_TIER2_THREADS")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(cfg.tier2_threads.max(0) as usize);

        let effective = if requested == 0 {
            default_tier2_threads()
        } else {
            requested.min(MAX_EXPLICIT_THREADS)
        };

        if effective <= 1 {
            tracing::info!("tier2 parallel engine: 1 thread requested (serial fallback)");
            return Self::disabled();
        }

        match ForkJoinPool::new(effective) {
            Ok(pool) => {
                tracing::info!(
                    threads = effective,
                    "tier2 parallel engine: initialized ({effective} participants, spin-then-futex)"
                );
                Self {
                    enabled: true,
                    threads: effective,
                    pool: Some(Arc::new(pool)),
                    scratch: Arc::new(WorkerScratchPool::new(effective)),
                }
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "tier2 parallel engine: failed to build thread pool, falling back to serial"
                );
                Self::disabled()
            }
        }
    }

    /// Serial-only sentinel pool (no worker threads spawned).
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            threads: 1,
            pool: None,
            scratch: Arc::new(WorkerScratchPool::new(1)),
        }
    }

    /// Build a pool with an explicit worker count (tests & benchmarks).
    /// `threads <= 1` returns [`Self::disabled`].
    pub fn with_threads(threads: usize) -> Self {
        let effective = threads.min(MAX_EXPLICIT_THREADS);
        if effective <= 1 {
            return Self::disabled();
        }
        let pool = ForkJoinPool::new(effective).expect("build tier2 test fork-join pool");
        Self {
            enabled: true,
            threads: effective,
            pool: Some(Arc::new(pool)),
            scratch: Arc::new(WorkerScratchPool::new(effective)),
        }
    }

    /// True when parallel execution is active (`threads >= 2`).
    #[inline]
    pub fn is_active(&self) -> bool {
        self.enabled && self.pool.is_some()
    }

    /// Configured worker count (`1` when disabled).
    #[inline]
    pub fn threads(&self) -> usize {
        self.threads
    }

    /// Borrow the underlying [`ForkJoinPool`] when active.
    #[inline]
    pub fn pool(&self) -> Option<&ForkJoinPool> {
        self.pool.as_deref()
    }

    /// Cheap ref-counted handle to the underlying [`ForkJoinPool`] so callers
    /// can simultaneously borrow `&mut Server` / `&mut Level` while dispatching work.
    #[inline]
    pub fn pool_arc(&self) -> Option<Arc<ForkJoinPool>> {
        self.pool.clone()
    }

    /// Park background worker threads on their futex at the end of a tick so
    /// idle CPU remains near zero between 50 ms tick boundaries.
    #[inline]
    pub fn park_until_next_tick(&self) {
        if let Some(pool) = self.pool.as_deref() {
            pool.park_until_next_tick();
        }
    }

    /// Borrow the persistent [`WorkerScratchPool`].
    #[inline]
    pub fn scratch(&self) -> &Arc<WorkerScratchPool> {
        &self.scratch
    }

    /// Cheap ref-counted handle to the persistent [`WorkerScratchPool`].
    #[inline]
    pub fn scratch_arc(&self) -> Arc<WorkerScratchPool> {
        Arc::clone(&self.scratch)
    }

    /// Run `f` inline (compatibility helper; prefer [`Self::pool`] / [`ForkJoinPool`] methods).
    #[inline]
    pub fn install<R: Send>(&self, f: impl FnOnce() -> R + Send) -> R {
        f()
    }

    /// Coarse high-water-mark shrink check — call once per tick on the tick thread.
    #[inline]
    pub fn maybe_shrink_scratch(&self, tick_count: u64) -> bool {
        self.scratch.maybe_shrink_all(tick_count)
    }
}

// ---------------------------------------------------------------------------
// Compile-time `Sync` proofs for every shared Tier 2 read-only domain type
// ---------------------------------------------------------------------------

const _: () = {
    fn assert_sync<T: Sync>() {}
    fn assert_send<T: Send>() {}

    let _ = assert_sync::<beichen_world::state::World>;
    let _ = assert_sync::<beichen_player::entity::store::EntityStore>;
    let _ = assert_sync::<beichen_player::entity::store::NonPlayerEntity>;
    let _ = assert_sync::<crate::level::Level>;
    let _ = assert_sync::<beichen_player::Player>;
    let _ = assert_sync::<crate::scoreboard::Scoreboard>;
    let _ = assert_sync::<beichen_player::entity::TrackedEntity>;
    let _ = assert_sync::<crate::entity_sync::EntitySyncIndex>;
    let _ = assert_sync::<WorkerScratchPool>;
    let _ = assert_sync::<Tier2Pool>;
    let _ = assert_send::<WorkerScratch>;
    let _ = assert_send::<ScratchGuard>;
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_pool_is_inactive_and_runs_inline() {
        let p = Tier2Pool::disabled();
        assert!(!p.is_active());
        assert_eq!(p.threads(), 1);
        assert!(p.pool().is_none());
        assert!(p.pool_arc().is_none());
        assert_eq!(p.install(|| 42), 42);
    }

    #[test]
    fn with_threads_one_or_zero_disables_pool() {
        assert!(!Tier2Pool::with_threads(0).is_active());
        assert!(!Tier2Pool::with_threads(1).is_active());
    }

    #[test]
    fn active_pool_executes_parallel_work() {
        let p = Tier2Pool::with_threads(2);
        assert!(p.is_active());
        assert_eq!(p.threads(), 2);
        assert_eq!(p.scratch().slot_count(), 2);
        let parts: Vec<u64> = p
            .pool()
            .expect("active pool")
            .map_indexed(1000, |i| (i as u64) + 1);
        let sum: u64 = parts.into_iter().sum();
        assert_eq!(sum, 500_500);
    }

    #[test]
    fn physical_core_default_is_clamped_and_serial_on_small_hosts() {
        assert_eq!(clamp_default_threads(0), 1);
        assert_eq!(clamp_default_threads(1), 1);
        assert_eq!(clamp_default_threads(2), 1);
        assert_eq!(clamp_default_threads(3), 3);
        assert_eq!(clamp_default_threads(4), 4);
        assert_eq!(clamp_default_threads(8), 8);
        assert_eq!(clamp_default_threads(16), 8);
        assert_eq!(clamp_default_threads(128), 8);

        let host_default = default_tier2_threads();
        assert!(
            (DEFAULT_MIN_THREADS..=DEFAULT_MAX_THREADS).contains(&host_default),
            "default_tier2_threads={host_default} outside [{DEFAULT_MIN_THREADS}, {DEFAULT_MAX_THREADS}]"
        );
    }

    #[test]
    fn cgroup_cpu_quota_parsers_handle_v1_and_v2() {
        assert_eq!(parse_cgroup_v2_cpu_max("200000 100000\n"), Some(2));
        assert_eq!(parse_cgroup_v2_cpu_max("50000 100000"), Some(1));
        assert_eq!(parse_cgroup_v2_cpu_max("450000 100000"), Some(4));
        assert_eq!(parse_cgroup_v2_cpu_max("max 100000\n"), None);
        assert_eq!(parse_cgroup_v2_cpu_max("bad"), None);

        assert_eq!(parse_cgroup_v1_cpu_quota("200000\n", "100000\n"), Some(2));
        assert_eq!(parse_cgroup_v1_cpu_quota("50000", "100000"), Some(1));
        assert_eq!(parse_cgroup_v1_cpu_quota("-1\n", "100000\n"), None);
        assert_eq!(parse_cgroup_v1_cpu_quota("200000", "0"), None);

        // 2-vCPU cgroup quota must resolve to serial (1 thread).
        assert_eq!(clamp_default_threads(parse_cgroup_v2_cpu_max("200000 100000").unwrap()), 1);
        // 4-vCPU cgroup quota stays parallel at 4 threads.
        assert_eq!(clamp_default_threads(parse_cgroup_v2_cpu_max("400000 100000").unwrap()), 4);
    }

    #[test]
    fn parse_sysfs_physical_cores_dedups_smt_and_counts_sockets() {
        let tmp = std::env::temp_dir().join(format!(
            "beichen_tier2_sysfs_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        // Simulate 2 sockets x 2 physical cores x 2 SMT threads = 8 logical CPUs -> 4 physical cores.
        let entries = [
            ("cpu0", 0, 0),
            ("cpu1", 0, 0), // SMT sibling
            ("cpu2", 0, 1),
            ("cpu3", 0, 1), // SMT sibling
            ("cpu4", 1, 0), // socket 1, core 0
            ("cpu5", 1, 0),
            ("cpu6", 1, 1),
            ("cpu7", 1, 1),
        ];
        for (cpu, pkg, core) in entries {
            let topo = tmp.join(cpu).join("topology");
            std::fs::create_dir_all(&topo).expect("create mock sysfs");
            std::fs::write(topo.join("physical_package_id"), format!("{pkg}\n")).unwrap();
            std::fs::write(topo.join("core_id"), format!("{core}\n")).unwrap();
        }
        // Non-CPU entries should be ignored cleanly.
        std::fs::create_dir_all(tmp.join("cpufreq")).unwrap();
        std::fs::create_dir_all(tmp.join("cpu_not_a_number")).unwrap();

        assert_eq!(parse_sysfs_physical_cores(&tmp), Some(4));
        assert_eq!(clamp_default_threads(parse_sysfs_physical_cores(&tmp).unwrap()), 4);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn worker_scratch_pool_reuses_capacity_across_checkouts() {
        let pool = Arc::new(WorkerScratchPool::new(1));
        let cap_after_first = {
            let mut ws = pool.checkout();
            for i in 0..256 {
                ws.random_hits.push((BlockPos::new(i, 64, 0), BlockState::AIR));
                ws.temp_eids.push(i);
            }
            ws.frame_encode_buf.extend_from_slice(&[0u8; 512]);
            let _ = ws.bump.alloc_slice_fill_copy(1024, 7u8);
            (
                ws.random_hits.capacity(),
                ws.temp_eids.capacity(),
                ws.frame_encode_buf.capacity(),
            )
        };

        // Second checkout gets cleared buffers with retained capacity.
        let ws = pool.checkout();
        assert!(ws.random_hits.is_empty());
        assert!(ws.temp_eids.is_empty());
        assert!(ws.frame_encode_buf.is_empty());
        assert!(ws.random_hits.capacity() >= cap_after_first.0);
        assert!(ws.temp_eids.capacity() >= cap_after_first.1);
        assert!(ws.frame_encode_buf.capacity() >= cap_after_first.2);
    }

    #[test]
    fn worker_scratch_pool_shrinks_oversized_buffers_every_1200_ticks() {
        let pool = Arc::new(WorkerScratchPool::new(1));

        // Spike: push 4,096 items so capacity >= 4,096.
        {
            let mut ws = pool.checkout();
            ws.random_hits.reserve(4096);
            ws.random_hits.push((BlockPos::new(0, 64, 0), BlockState::AIR));
            ws.temp_eids.reserve(4096);
            ws.temp_eids.push(1);
            ws.frame_encode_buf.reserve(4096);
            ws.frame_encode_buf.push(1);
            let _ = ws.bump.alloc_slice_fill_copy(8192, 1u8);
        }

        // Non-multiple tick does NOT shrink.
        assert!(!pool.maybe_shrink_all(0));
        assert!(!pool.maybe_shrink_all(600));
        assert!(!pool.maybe_shrink_all(1199));

        // At tick 1,200: capacity (4096) > 4 * hwm (1) -> shrinks!
        assert!(pool.maybe_shrink_all(SCRATCH_SHRINK_INTERVAL_TICKS));

        {
            let ws = pool.checkout();
            assert!(
                ws.random_hits.capacity() < 4096,
                "random_hits should shrink, cap={}",
                ws.random_hits.capacity()
            );
            assert!(
                ws.temp_eids.capacity() < 4096,
                "temp_eids should shrink, cap={}",
                ws.temp_eids.capacity()
            );
            assert!(
                ws.frame_encode_buf.capacity() < 4096,
                "frame_encode_buf should shrink, cap={}",
                ws.frame_encode_buf.capacity()
            );
        }

        // Next 1,200-tick window with steady small usage (hwm=16, cap <= 64) does NOT shrink.
        {
            let mut ws = pool.checkout();
            ws.random_hits.clear();
            ws.random_hits.shrink_to_fit();
            ws.temp_eids.shrink_to_fit();
            ws.frame_encode_buf.shrink_to_fit();
            ws.bump = bumpalo::Bump::new();
            for i in 0..16 {
                ws.random_hits.push((BlockPos::new(i, 64, 0), BlockState::AIR));
            }
        }
        assert!(!pool.maybe_shrink_all(2 * SCRATCH_SHRINK_INTERVAL_TICKS));
    }

    #[test]
    fn worker_scratch_encode_frame_matches_codec() {
        let pool = Arc::new(WorkerScratchPool::new(1));
        let mut ws = pool.checkout();
        let payload = b"hello tier2 entity sync framing";
        for threshold in [None, Some(256), Some(8)] {
            let mut expected = Vec::new();
            mc_protocol::codec::encode_frame(0x2E, payload, threshold, &mut expected);
            let got = ws.encode_frame_bytes(0x2E, payload, threshold);
            assert_eq!(got.as_ref(), expected.as_slice());
        }
    }
}
