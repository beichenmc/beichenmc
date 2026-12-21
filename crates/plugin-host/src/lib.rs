//! WASM plugin host for the BeichenMC server.
//!
//! Runs untrusted, presentation-shaped plugins (the "D" class in
//! `docs/plugin-compat.md`: CMHelp, MyCommand-style commands, chat filters,
//! GSit, …) as WebAssembly components targeting `beichenmc:plugin@0.8.0`
//! (`wit/`).
//!
//! Isolation model — a plugin can never stall or crash the tick thread:
//! - **Load**: Cranelift compilation of a `.wasm` never runs on the tick
//!   thread. Boot's `spawn_prewarm` thread compiles each guest into the
//!   `<plugins>/.compiled` artifact cache (keyed by the wasm's SHA-256 and
//!   the engine's `precompile_compatibility_hash`, each artifact's SHA-256
//!   recorded in `manifest.txt` beside it) while the server opens its levels;
//!   the load path checks the artifact against that manifest and pays a
//!   `deserialize` (milliseconds). A mismatch recompiles instead of loading.
//! - **Epoch interruption**: a dedicated thread bumps the engine epoch every
//!   [`Limits::epoch_tick`]; every guest call gets
//!   [`Limits::call_budget`] of guest execution before it is trapped (the
//!   epoch-deadline callback re-arms the deadline past host-import stalls).
//! - **Fuel** (opt-in, `[limits] fuel_per_call`): deterministic per-call
//!   instruction budget ([`Limits::fuel_per_call`]); the engine meters fuel
//!   only when a loaded plugin asks for it.
//! - **Memory**: each store is capped at [`Limits::memory_bytes`].
//! - **Traps**: any `Err` from instantiate/`on-enable`/`on-event`/
//!   `on-command`/`on-task` disables that plugin only.
//!
//! The host never calls into `crates/server`: the server supplies a `C`
//! implementing every generated interface [`PluginCtx`] bound and builds a
//! [`PluginHost`] on the tick thread. `events`/`scheduler` are implemented
//! by the host itself (handler registration and tasks are host bookkeeping).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::thread::JoinHandle;

/// The wall-clock safety cap, as a multiple of the CPU call budget (see `StoreData`). A wasm guest can only hang
/// by burning CPU (caught by the CPU budget); its blocking calls are host imports, which are excluded from both
/// clocks. So this cap guards nothing the CPU budget misses, and at 10× it trapped a healthy guest that used 34 ms
/// of CPU and waited ~1 s of wall time under saturation. 100× is still a hard backstop.
const WALL_SAFETY_FACTOR: u32 = 100;

/// Consecutive CPU-budget epoch interrupts required before permanently
/// disabling a plugin. A single transient interrupt aborts only that call
/// so commands and handlers survive rare main-thread spikes; fatal traps
/// (panics, out-of-fuel, unreachable, host errors) still disable immediately.
const MAX_CONSECUTIVE_BUDGET_INTERRUPTS: u32 = 3;

/// CPU time consumed by the calling thread (`CLOCK_THREAD_CPUTIME_ID`). A guest runs on the thread that
/// calls it, so this is the time the guest's own execution took, not the wall time it was on the CPU
/// or waiting for it. Returns zero if the clock is unavailable, which leaves only the wall safety cap.
fn thread_cpu_now() -> Duration {
    #[cfg(unix)]
    {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `ts` is a valid out-parameter; CLOCK_THREAD_CPUTIME_ID is supported on Linux/Unix.
        let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
        if rc != 0 {
            return Duration::ZERO;
        }
        Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
    }
    #[cfg(not(unix))]
    {
        Duration::ZERO
    }
}

static HEAP_TRIM_HOOK: Mutex<Option<fn()>> = Mutex::new(None);

/// Install (or clear with `None`) a process-wide allocator trim hook (e.g.,
/// `mi_collect(true)` under `mimalloc`) invoked by [`release_free_heap`].
/// When set, [`release_free_heap`] calls the hook instead of glibc `malloc_trim(0)`.
pub fn set_heap_trim_hook(hook: Option<fn()>) {
    *HEAP_TRIM_HOOK.lock() = hook;
}

/// Return the allocator's cached free memory to the OS.
///
/// Calls the registered [`set_heap_trim_hook`] if present (e.g. `mi_collect(true)`
/// when built with `mimalloc`); otherwise falls back to glibc `malloc_trim(0)` on
/// `linux-gnu` (a no-op on other platforms). Costs one pass over the arenas
/// (milliseconds), so never call it per tick.
pub fn release_free_heap() {
    if let Some(hook) = *HEAP_TRIM_HOOK.lock() {
        hook();
        return;
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `malloc_trim` only releases free memory; it has no preconditions.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Cranelift optimization preset for AOT `.cwasm` compilation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CompileOptLevel {
    /// Default (`OptLevel::Speed`): matches `v0.3.2` `compat_key`.
    #[default]
    Speed,
    /// Smaller `.cwasm` code size (`OptLevel::SpeedAndSize`).
    SpeedAndSize,
}

/// Options for constructing a Wasmtime [`Config`] shared across [`PluginHost`],
/// [`anticheat_host::AnticheatGuestHost`], and the standalone `beichen-plugin-compile`
/// CLI so precompiled `.cwasm` artifacts are 100% config-compatible at deserialize time.
#[derive(Debug, Clone, Default)]
pub struct EngineConfigOptions<'a> {
    /// Enable instruction fuel metering (engine-wide compile flag).
    pub fuel: bool,
    /// Target triple for AOT compilation (e.g., `"x86_64-unknown-linux-gnu"`).
    /// Only applied when the `compiler` feature is enabled.
    pub target: Option<&'a str>,
    /// Target CPU microarchitecture / Cranelift ISA preset (e.g., `"x86-64-v3"`,
    /// `"x86-64-v2"`, `"baseline"`, or `"native"`). When a non-`"native"` CPU is
    /// specified without an explicit `target`, the host triple is pinned explicitly so
    /// Cranelift does not infer extra build-host ISA extensions (e.g., AVX-512).
    /// Only applied when the `compiler` feature is enabled.
    pub target_cpu: Option<&'a str>,
    /// Opt in to `/tmp/perf-<pid>.map` when [`enable_perf_map`] has been called.
    /// Runtime-only; does not affect `.cwasm` serialization compatibility.
    pub allow_perf_map: bool,
    /// Cranelift optimization level (default `Speed`; only applied when `compiler` is enabled).
    pub opt_level: CompileOptLevel,
    /// Strip native unwind info (Linux) and guest address maps during AOT compilation
    /// to shrink `.cwasm` artifacts (default `false`, preserving `v0.3.2` `compat_key`).
    pub strip_unwind: bool,
}

impl<'a> EngineConfigOptions<'a> {
    /// Runtime configuration for [`PluginHost`].
    pub const fn runtime(fuel: bool) -> Self {
        Self {
            fuel,
            target: None,
            target_cpu: None,
            allow_perf_map: true,
            opt_level: CompileOptLevel::Speed,
            strip_unwind: false,
        }
    }

    /// Unified configuration for `beichenmc:anticheat@0.1.0` guests (unmetered, epoch-interrupted).
    pub const fn anticheat() -> Self {
        Self {
            fuel: false,
            target: None,
            target_cpu: None,
            allow_perf_map: false,
            opt_level: CompileOptLevel::Speed,
            strip_unwind: false,
        }
    }
}

#[cfg(feature = "compiler")]
fn host_target_triple() -> Option<&'static str> {
    #[cfg(all(target_arch = "x86_64", target_os = "linux", target_env = "gnu"))]
    {
        Some("x86_64-unknown-linux-gnu")
    }
    #[cfg(all(target_arch = "x86_64", target_os = "linux", target_env = "musl"))]
    {
        Some("x86_64-unknown-linux-musl")
    }
    #[cfg(all(target_arch = "aarch64", target_os = "linux", target_env = "gnu"))]
    {
        Some("aarch64-unknown-linux-gnu")
    }
    #[cfg(all(target_arch = "aarch64", target_os = "linux", target_env = "musl"))]
    {
        Some("aarch64-unknown-linux-musl")
    }
    #[cfg(all(target_arch = "x86_64", target_os = "windows", target_env = "gnu"))]
    {
        Some("x86_64-pc-windows-gnu")
    }
    #[cfg(all(target_arch = "x86_64", target_os = "windows", target_env = "msvc"))]
    {
        Some("x86_64-pc-windows-msvc")
    }
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    {
        Some("aarch64-apple-darwin")
    }
    #[cfg(all(target_arch = "x86_64", target_os = "macos"))]
    {
        Some("x86_64-apple-darwin")
    }
    #[cfg(not(any(
        all(target_arch = "x86_64", target_os = "linux", target_env = "gnu"),
        all(target_arch = "x86_64", target_os = "linux", target_env = "musl"),
        all(target_arch = "aarch64", target_os = "linux", target_env = "gnu"),
        all(target_arch = "aarch64", target_os = "linux", target_env = "musl"),
        all(target_arch = "x86_64", target_os = "windows", target_env = "gnu"),
        all(target_arch = "x86_64", target_os = "windows", target_env = "msvc"),
        all(target_arch = "aarch64", target_os = "macos"),
        all(target_arch = "x86_64", target_os = "macos"),
    )))]
    {
        None
    }
}

/// The one place Wasmtime engine flags are chosen — [`PluginHost`],
/// [`anticheat_host::AnticheatGuestHost`], boot-time precompile, and the
/// standalone `beichen-plugin-compile` CLI all build their [`Config`] here so
/// serialized `.cwasm` artifacts are 100% config-compatible.
pub fn build_engine_config(opts: &EngineConfigOptions<'_>) -> wasmtime::Result<Config> {
    let mut config = Config::new();
    config.wasm_component_model(true);
    config.consume_fuel(opts.fuel);
    config.epoch_interruption(true);
    // Zero-bounds-check + loop-invariant linear-memory base pointers on 64-bit
    // hosts: 4 GiB virtual reservation + 32 MiB guard region + signals-based
    // traps + immobile base pointers let Cranelift hoist the memory base out
    // of guest loops and eliminate per-load bounds checks without changing
    // `StoreLimitsBuilder` per-plugin RAM caps.
    #[cfg(target_pointer_width = "64")]
    {
        config.signals_based_traps(true);
        config.memory_reservation(1u64 << 32);
        config.memory_guard_size(32 * 1024 * 1024);
        config.memory_may_move(false);
        config.memory_init_cow(true);
    }
    // Runtime-only tweak: skip capturing guest WASM backtrace frames on traps
    // unless `BEICHEN_WASM_BACKTRACES` is set (zero `.cwasm` ABI impact).
    if std::env::var_os("BEICHEN_WASM_BACKTRACES").is_none() {
        config.wasm_backtrace_max_frames(None);
    }
    // Enable Cranelift cross-module & intra-module function inlining so
    // Component Model adapter calls inline away in `.cwasm` AOT output.
    // Set unconditionally (even when `compiler` is disabled) because Wasmtime
    // serializes `tunables.inlining` and checks it on `.cwasm` deserialization.
    // Keep Wasmtime's default `generate_address_map` and `native_unwind_info`
    // unless `opts.strip_unwind` is explicitly requested: Wasmtime's
    // `HashedEngineCompileEnv` (`precompile_compatibility_hash`) hashes both
    // fields, so flipping them unconditionally invalidates existing `.cwasm` caches.
    config.compiler_inlining(wasmtime::Inlining::Yes);
    if opts.strip_unwind {
        #[cfg(target_os = "linux")]
        config.native_unwind_info(false);
        config.generate_address_map(false);
    }
    #[cfg(feature = "compiler")]
    {
        config.cranelift_opt_level(match opts.opt_level {
            CompileOptLevel::Speed => wasmtime::OptLevel::Speed,
            CompileOptLevel::SpeedAndSize => wasmtime::OptLevel::SpeedAndSize,
        });
    }
    // Name compiled guest functions in /tmp/perf-<pid>.map so the
    // built-in sampling profiler can attribute their frames (Wasmtime 49
    // already keeps frame pointers in guest code unconditionally). Only
    // the server binary opts in (`enable_perf_map`): the map is 100+ MB
    // per process with the UHC guest, and every test process writing one
    // filled tmpfs /tmp during long test runs (2026-11-15).
    #[cfg(target_os = "linux")]
    if opts.allow_perf_map && PERF_MAP.load(Ordering::Relaxed) {
        config.profiler(wasmtime::ProfilingStrategy::PerfMap);
    }
    #[cfg(feature = "compiler")]
    {
        let explicit_cpu = opts
            .target_cpu
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("native"));
        if let Some(triple) = opts.target.map(str::trim).filter(|s| !s.is_empty()) {
            config.target(triple)?;
        } else if explicit_cpu.is_some() {
            // Pin the host triple explicitly so Cranelift skips native CPU
            // inference and enables only the requested target-cpu preset.
            if let Some(host_triple) = host_target_triple() {
                config.target(host_triple)?;
            }
        }
        if let Some(cpu) = explicit_cpu {
            const ALLOWED_TARGET_CPUS: &[&str] = &[
                "x86-64",
                "x86-64-v2",
                "x86-64-v3",
                "x86-64-v4",
                "haswell",
                "broadwell",
                "skylake",
                "icelake-client",
                "icelake-server",
                "znver1",
                "znver2",
                "znver3",
                "znver4",
                "znver5",
                "neoverse-n1",
                "neoverse-v1",
                "neoverse-n2",
                "apple-m1",
                "apple-m2",
                "apple-m3",
                "has_avx2",
                "has_bmi1",
                "has_bmi2",
                "has_fma",
                "has_lzcnt",
                "has_popcnt",
                "has_sse42",
            ];
            if !ALLOWED_TARGET_CPUS.contains(&cpu) {
                return Err(wasmtime::Error::msg(format!(
                    "unsupported target_cpu {cpu:?}; refusing arbitrary cranelift flag"
                )));
            }
            // SAFETY: `cpu` is validated against `ALLOWED_TARGET_CPUS` above.
            unsafe {
                config.cranelift_flag_enable(cpu);
            }
        }
    }
    #[cfg(not(feature = "compiler"))]
    let _ = (opts.target, opts.target_cpu);
    Ok(config)
}

/// Runtime-only [`Config`]: disables Cranelift on long-lived host engines even
/// when the `compiler` feature is compiled in, so Cranelift compiler tables stay
/// completely unallocated during normal `.cwasm` operation.
pub(crate) fn runtime_engine_config(opts: &EngineConfigOptions<'_>) -> wasmtime::Result<Config> {
    #[allow(unused_mut)]
    let mut cfg = build_engine_config(opts)?;
    #[cfg(feature = "compiler")]
    {
        cfg.enable_compiler(false);
    }
    Ok(cfg)
}

/// Throwaway compiler [`Config`]: disables Wasmtime's global `rayon` parallel
/// compilation pool so cold `.wasm` compiles never leave permanent idle worker
/// threads behind in the server process.
#[cfg(feature = "compiler")]
pub(crate) fn compiler_engine_config(opts: &EngineConfigOptions<'_>) -> wasmtime::Result<Config> {
    let mut cfg = build_engine_config(opts)?;
    cfg.parallel_compilation(false);
    Ok(cfg)
}

/// [`Engine::precompile_compatibility_hash`] as an artifact-name fragment:
/// artifacts from an engine whose compile env differs (fuel metering, flags,
/// a wasmtime upgrade) get different names and never reach `deserialize`.
#[cfg(feature = "compiler")]
fn compat_key(engine: &Engine) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    engine.precompile_compatibility_hash().hash(&mut h);
    h.finish() & 0xffff_ffff
}

/// Cached [`compat_key`] for the compiler engine matching `fuel`, computed via
/// a throwaway compiler [`Engine`] so long-lived runtime engines built with
/// `enable_compiler(false)` still resolve the exact same `.compiled/` artifact
/// names written by [`precompile_files`].
#[cfg(feature = "compiler")]
fn compat_key_for(fuel: bool) -> wasmtime::Result<u64> {
    static CACHE: [std::sync::OnceLock<u64>; 2] = [
        std::sync::OnceLock::new(),
        std::sync::OnceLock::new(),
    ];
    let slot = &CACHE[usize::from(fuel)];
    if let Some(&key) = slot.get() {
        return Ok(key);
    }
    let cfg = compiler_engine_config(&EngineConfigOptions::runtime(fuel))?;
    let engine = Engine::new(&cfg)?;
    let key = compat_key(&engine);
    drop(engine);
    release_free_heap();
    let _ = slot.set(key);
    Ok(key)
}

/// `<dir>/<stem>-<sha256(wasm)[], hex>-<compat, 8 hex>.cwasm`: the guest
/// contents and the engine's compile env both key the artifact name, so a
/// changed `.wasm` or an incompatible engine is a miss, not a wrong load.
#[cfg(feature = "compiler")]
fn artifact_path(dir: &Path, stem: &str, wasm: &[u8], compat: u64) -> PathBuf {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    let hash = sha2::Sha256::digest(wasm);
    let mut f = String::with_capacity(stem.len() + 40);
    f.push_str(stem);
    f.push('-');
    for b in &hash[..8] {
        let _ = write!(f, "{b:02x}");
    }
    let _ = write!(f, "-{compat:08x}.cwasm");
    dir.join(f)
}

/// Write `bytes` to `path` atomically (tmp + rename, same directory),
/// creating the parent directory. A writer that dies mid-write can only leave a
/// `.tmp`, never a torn artifact for the next boot to trip on.
pub fn write_artifact(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// The hash manifest beside `.cwasm` artifacts (`<dir>/manifest.txt`): one
/// `<sha256 hex>  <artifact file name>` line per artifact. `Component::deserialize_file`
/// trusts the native code bytes it maps, so every `.cwasm` MUST match its SHA-256 entry
/// in `manifest.txt` before deserialization.
pub const MANIFEST_FILE: &str = "manifest.txt";

/// Serialises the manifest's read-modify-write between the boot prewarm thread and the load path.
static MANIFEST_LOCK: Mutex<()> = Mutex::new(());

/// Lowercase hex-encoded SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    let mut s = String::with_capacity(64);
    for b in sha2::Sha256::digest(bytes) {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Streaming SHA-256 of an open file so verifying a cached `.cwasm` never loads
/// the whole compiled image into heap RAM before `Component::deserialize_file` mmaps it.
fn sha256_reader_hex<R: std::io::Read>(reader: &mut R) -> std::io::Result<String> {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    let mut hasher = sha2::Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let mut s = String::with_capacity(64);
    for b in hasher.finalize() {
        let _ = write!(s, "{b:02x}");
    }
    Ok(s)
}

/// Streaming SHA-256 of a file on disk, formatted as 64 lowercase hex digits.
pub fn sha256_file_hex(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    sha256_reader_hex(&mut file)
}

/// Open a regular (non-symlink) file read-only, enforcing `O_NOFOLLOW` on Unix.
fn open_regular_nofollow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing non-regular file",
        ));
    }
    Ok(file)
}

fn read_manifest_unlocked(dir: &Path) -> std::collections::BTreeMap<String, String> {
    let manifest_path = dir.join(MANIFEST_FILE);
    let text = match open_regular_nofollow(&manifest_path) {
        Ok(mut f) => {
            let mut s = String::new();
            std::io::Read::read_to_string(&mut f, &mut s).ok().map(|_| s)
        }
        Err(_) => None,
    };
    text.unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let line = line.trim_end_matches('\r');
            let (hash, name) = line.split_once("  ")?;
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            if name.is_empty()
                || name.contains('/')
                || name.contains('\\')
                || name == "."
                || name == ".."
            {
                return None;
            }
            Some((name.to_owned(), hash.to_ascii_lowercase()))
        })
        .collect()
}

/// Pre-parsed `<dir>/manifest.txt` lookup table so batch verification across
/// N plugins parses the manifest once instead of N times.
#[derive(Debug, Clone, Default)]
pub struct ManifestIndex {
    entries: std::collections::BTreeMap<String, String>,
}

impl ManifestIndex {
    /// Load `<dir>/manifest.txt` once under `MANIFEST_LOCK`.
    pub fn load(dir: &Path) -> Self {
        Self {
            entries: read_manifest(dir),
        }
    }

    /// Expected lowercase SHA-256 hex digest for `file_name`, if recorded.
    #[inline]
    pub fn get(&self, file_name: &str) -> Option<&str> {
        self.entries.get(file_name).map(String::as_str)
    }

    /// Number of valid manifest entries.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True if no valid entries were loaded.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Read `<dir>/manifest.txt` as `artifact file name -> lowercase SHA-256 hex`.
/// Missing, unreadable, or malformed lines are skipped so untrusted entries never verify.
pub fn read_manifest(dir: &Path) -> std::collections::BTreeMap<String, String> {
    let _guard = MANIFEST_LOCK.lock();
    read_manifest_unlocked(dir)
}

/// Record multiple `(artifact_path, sha256_hex)` entries into `<dir>/manifest.txt`
/// in a single atomic read-modify-write (pruning entries whose files no longer exist).
pub fn record_manifest_artifacts_batch(
    dir: &Path,
    entries: &[(&Path, &str)],
) -> std::io::Result<()> {
    let mut parsed = Vec::with_capacity(entries.len());
    for &(artifact, digest) in entries {
        let name = artifact
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| std::io::Error::other("artifact has no file name"))?
            .to_owned();
        parsed.push((name, digest.to_ascii_lowercase()));
    }
    let _guard = MANIFEST_LOCK.lock();
    let mut manifest = read_manifest_unlocked(dir);
    manifest.retain(|n, _| dir.join(n).is_file());
    for (name, digest) in parsed {
        manifest.insert(name, digest);
    }
    let mut text = String::with_capacity(manifest.len() * 96);
    for (n, hash) in &manifest {
        text.push_str(hash);
        text.push_str("  ");
        text.push_str(n);
        text.push('\n');
    }
    write_artifact(&dir.join(MANIFEST_FILE), text.as_bytes())
}

/// Record `artifact` (whose bytes are `bytes`) in `<dir>/manifest.txt` atomically.
/// Entries for files no longer present in `dir` are pruned. Returns the recorded SHA-256 hex.
pub fn record_manifest_artifact(
    dir: &Path,
    artifact: &Path,
    bytes: &[u8],
) -> std::io::Result<String> {
    let digest = sha256_hex(bytes);
    record_manifest_artifacts_batch(dir, &[(artifact, digest.as_str())])?;
    Ok(digest)
}

/// Failure reason when verifying a `.cwasm` artifact against `manifest.txt`.
#[derive(Debug)]
pub enum ArtifactVerifyError {
    NotFound,
    InvalidFileName,
    MissingFromManifest,
    HashMismatch { expected: String, actual: String },
    Io(std::io::Error),
}

impl std::fmt::Display for ArtifactVerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "artifact file does not exist"),
            Self::InvalidFileName => write!(f, "artifact has no valid UTF-8 file name"),
            Self::MissingFromManifest => {
                write!(f, "artifact has no matching entry in {MANIFEST_FILE}")
            }
            Self::HashMismatch { expected, actual } => write!(
                f,
                "SHA-256 mismatch against {MANIFEST_FILE} (expected {expected}, actual {actual})"
            ),
            Self::Io(err) => write!(f, "I/O error reading artifact: {err}"),
        }
    }
}

impl std::error::Error for ArtifactVerifyError {}

/// Open `artifact` once with `O_NOFOLLOW`, verify its SHA-256 against
/// `index` (or `<dir>/manifest.txt` when `index` is `None`) using a streaming
/// 64 KiB buffer (zero whole-file heap allocation), and return the verified
/// open file handle positioned at offset 0.
fn open_verified_manifest_artifact_with_index(
    dir: &Path,
    artifact: &Path,
    index: Option<&ManifestIndex>,
) -> Result<std::fs::File, ArtifactVerifyError> {
    use std::io::{Seek, SeekFrom};
    let mut file = match open_regular_nofollow(artifact) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ArtifactVerifyError::NotFound);
        }
        Err(e) => return Err(ArtifactVerifyError::Io(e)),
    };
    let Some(name) = artifact.file_name().and_then(|n| n.to_str()) else {
        return Err(ArtifactVerifyError::InvalidFileName);
    };
    let recorded = match index {
        Some(idx) => idx.get(name).map(str::to_owned),
        None => {
            let _guard = MANIFEST_LOCK.lock();
            read_manifest_unlocked(dir).remove(name)
        }
    };
    let Some(expected) = recorded else {
        return Err(ArtifactVerifyError::MissingFromManifest);
    };
    let actual = sha256_reader_hex(&mut file).map_err(ArtifactVerifyError::Io)?;
    if actual != expected {
        return Err(ArtifactVerifyError::HashMismatch { expected, actual });
    }
    file.seek(SeekFrom::Start(0))
        .map_err(ArtifactVerifyError::Io)?;
    Ok(file)
}

/// Open `artifact` once with `O_NOFOLLOW`, verify its SHA-256 against `<dir>/manifest.txt`,
/// and return the exact verified bytes so deserialization has zero open-close-open TOCTOU window.
#[cfg(not(target_os = "linux"))]
fn read_verified_manifest_artifact_with_index(
    dir: &Path,
    artifact: &Path,
    index: Option<&ManifestIndex>,
) -> Result<Vec<u8>, ArtifactVerifyError> {
    let mut file = open_verified_manifest_artifact_with_index(dir, artifact, index)?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut bytes).map_err(ArtifactVerifyError::Io)?;
    Ok(bytes)
}

/// Verify that `artifact` exists (non-symlink) and its SHA-256 matches `index`.
pub fn verify_manifest_artifact_with_index(
    dir: &Path,
    artifact: &Path,
    index: &ManifestIndex,
) -> Result<(), ArtifactVerifyError> {
    open_verified_manifest_artifact_with_index(dir, artifact, Some(index)).map(|_| ())
}

/// Verify that `artifact` exists (non-symlink) and its SHA-256 matches `<dir>/manifest.txt`.
pub fn verify_manifest_artifact(dir: &Path, artifact: &Path) -> Result<(), ArtifactVerifyError> {
    open_verified_manifest_artifact_with_index(dir, artifact, None).map(|_| ())
}

#[cfg(feature = "compiler")]
fn verified_artifact_with_index(
    dir: &Path,
    artifact: &Path,
    index: Option<&ManifestIndex>,
) -> bool {
    match open_verified_manifest_artifact_with_index(dir, artifact, index) {
        Ok(_) => true,
        Err(ArtifactVerifyError::NotFound) => false,
        Err(err) => {
            tracing::warn!(
                artifact = %artifact.display(),
                error = %err,
                "plugin cache artifact failed manifest verification; rejecting"
            );
            false
        }
    }
}

#[cfg(target_os = "linux")]
fn advise_component_random(component: &Component) {
    let range = component.image_range();
    let start = range.start as usize;
    let end = range.end as usize;
    if end <= start {
        return;
    }
    // SAFETY: `sysconf(_SC_PAGESIZE)` has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    if page == 0 || !page.is_power_of_two() {
        return;
    }
    let aligned_start = start & !(page - 1);
    let len = end.saturating_sub(aligned_start);
    if len > 0 {
        // SAFETY: `MADV_RANDOM` is an advisory hint on the live mapped code image.
        unsafe {
            let _ = libc::madvise(aligned_start as *mut libc::c_void, len, libc::MADV_RANDOM);
        }
    }
}

/// Verify `cwasm_path` against `<parent>/manifest.txt` (or pre-parsed `index`)
/// from a single `O_NOFOLLOW` handle and deserialize with zero open-close-open TOCTOU.
///
/// On Linux, verifies with a streaming 64 KiB SHA-256 pass, drops those cold read
/// pages via `POSIX_FADV_DONTNEED`, and maps the exact verified open file descriptor
/// via `/proc/self/fd/{fd}` (`Component::deserialize_file`) + `MADV_RANDOM`, keeping
/// compiled code and CoW linear memory backing in `RssFile` rather than `RssAnon`.
pub(crate) fn deserialize_verified_cwasm_with_index(
    engine: &Engine,
    cwasm_path: &Path,
    label: &str,
    index: Option<&ManifestIndex>,
) -> wasmtime::Result<Component> {
    let dir = match cwasm_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let mut file = match open_verified_manifest_artifact_with_index(dir, cwasm_path, index) {
            Ok(f) => f,
            Err(err) => {
                return Err(wasmtime::Error::msg(format!(
                    "{label}: refusing to deserialize unverified artifact '{}' ({err}); rebuild with `beichen-plugin-compile`",
                    cwasm_path.display()
                )));
            }
        };
        let fd = file.as_raw_fd();
        // Evict cold `.cwasm` pages just read during streaming SHA-256 verification
        // BEFORE `Component::deserialize_file` mmaps the file, and disable sequential
        // readahead so only hot executed pages fault into RssFile.
        // SAFETY: `fd` is a valid open regular-file descriptor.
        unsafe {
            let _ = libc::posix_fadvise(fd, 0, 0, libc::POSIX_FADV_DONTNEED);
            let _ = libc::posix_fadvise(fd, 0, 0, libc::POSIX_FADV_RANDOM);
        }
        let fd_path = format!("/proc/self/fd/{fd}");
        if Path::new("/proc/self/fd").is_dir() {
            // SAFETY: `file` was opened with `O_NOFOLLOW`, verified as a regular file, and its
            // streaming SHA-256 matched `<dir>/manifest.txt`. Opening `/proc/self/fd/{fd}`
            // re-opens the exact verified inode (zero path TOCTOU) while `file` remains open.
            let component = unsafe { Component::deserialize_file(engine, &fd_path) }?;
            drop(file);
            advise_component_random(&component);
            return Ok(component);
        }
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut bytes)?;
        // SAFETY: `bytes` were read from the exact verified `O_NOFOLLOW` regular-file handle.
        let component = unsafe { Component::deserialize(engine, &bytes) }?;
        advise_component_random(&component);
        Ok(component)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let bytes = match read_verified_manifest_artifact_with_index(dir, cwasm_path, index) {
            Ok(b) => b,
            Err(err) => {
                return Err(wasmtime::Error::msg(format!(
                    "{label}: refusing to deserialize unverified artifact '{}' ({err}); rebuild with `beichen-plugin-compile`",
                    cwasm_path.display()
                )));
            }
        };
        // SAFETY: `bytes` were read from a single `O_NOFOLLOW` regular-file handle and their SHA-256
        // matched `<dir>/manifest.txt` in memory with zero TOCTOU window between verification and
        // deserialization. Wasmtime also verifies target, ISA flags, and engine tunables.
        unsafe { Component::deserialize(engine, &bytes) }
    }
}

pub(crate) fn deserialize_verified_cwasm(
    engine: &Engine,
    cwasm_path: &Path,
    label: &str,
) -> wasmtime::Result<Component> {
    deserialize_verified_cwasm_with_index(engine, cwasm_path, label, None)
}

/// Remove this stem's other cache entries — artifacts of older guest
/// contents or other engine builds, and stray tmp files — so one plugin
/// keeps one cache file. Best-effort; failures are ignored.
#[cfg(feature = "compiler")]
fn gc_artifacts(dir: &Path, stem: &str, keep: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let prefix = format!("{stem}-");
    for e in rd.flatten() {
        let p = e.path();
        let own = p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(&prefix));
        if own && p != *keep {
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// Boot-time precompile for the tick thread: on a dedicated thread while the
/// server opens its levels, compile every `file` into the artifact cache
/// `dir` with an engine configured exactly like a host's ([`build_engine_config`],
/// `fuel` mirroring the host's fuel-metering flag), so `load_file*` later
/// pays only a `deserialize`. Entries already cached and matching the manifest report `false`;
/// per-file errors never abort the batch. On a warm cache, zero Cranelift `Engine`
/// is constructed and `manifest.txt` is parsed only once.
#[cfg(feature = "compiler")]
pub fn precompile_files(
    dir: &Path,
    files: &[PathBuf],
    fuel: bool,
) -> Vec<(PathBuf, wasmtime::Result<bool>)> {
    let compat = match compat_key_for(fuel) {
        Ok(k) => k,
        Err(e) => {
            return files
                .iter()
                .map(|f| {
                    (
                        f.clone(),
                        Err(wasmtime::Error::msg(format!("precompile compat key: {e:#}"))),
                    )
                })
                .collect();
        }
    };
    let manifest_index = ManifestIndex::load(dir);
    let mut compile_engine: Option<Engine> = None;
    let mut manifest_updates: Vec<(PathBuf, String)> = Vec::new();

    let mut out: Vec<(PathBuf, wasmtime::Result<bool>)> = files
        .iter()
        .map(|file| {
            let name = file
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "plugin".into());
            let result = (|| -> wasmtime::Result<bool> {
                let bytes = std::fs::read(file)?;
                let artifact = artifact_path(dir, &name, &bytes, compat);
                if verified_artifact_with_index(dir, &artifact, Some(&manifest_index)) {
                    return Ok(false);
                }
                let engine = match compile_engine.as_ref() {
                    Some(e) => e,
                    None => {
                        let cfg = compiler_engine_config(&EngineConfigOptions::runtime(fuel))?;
                        let e = Engine::new(&cfg)?;
                        compile_engine.insert(e)
                    }
                };
                let compiled = engine.precompile_component(&bytes)?;
                write_artifact(&artifact, &compiled)?;
                let digest = sha256_hex(&compiled);
                gc_artifacts(dir, &name, &artifact);
                manifest_updates.push((artifact, digest));
                Ok(true)
            })();
            (file.clone(), result)
        })
        .collect();

    if !manifest_updates.is_empty() {
        let refs: Vec<(&Path, &str)> = manifest_updates
            .iter()
            .map(|(p, h)| (p.as_path(), h.as_str()))
            .collect();
        if let Err(err) = record_manifest_artifacts_batch(dir, &refs) {
            tracing::warn!(
                dir = %dir.display(),
                "failed to update plugin cache manifest: {err}"
            );
            for (_, res) in &mut out {
                if matches!(res, Ok(true)) {
                    *res = Err(wasmtime::Error::msg(format!(
                        "update plugin cache manifest: {err}"
                    )));
                }
            }
        }
    }

    if let Some(engine) = compile_engine {
        drop(engine);
        release_free_heap();
    }
    out
}

/// Shared runtime [`Engine`] plus pre-verified, parallel-deserialized [`Component`]s
/// produced on the background `plugin-prewarm` thread while server levels open.
///
/// Adopted directly by [`PluginHost::with_prewarmed_engine`] so warm boots do:
/// - zero second `.wasm` read / SHA-256
/// - zero second `.cwasm` SHA-256
/// - zero second `manifest.txt` read
/// - zero Cranelift `Engine` construction when all artifacts are cached
pub struct PrewarmedBundle {
    pub engine: Engine,
    pub fuel: bool,
    pub components: HashMap<PathBuf, Component>,
    pub cache_hits: u64,
    pub cache_misses: u64,
}

/// Pre-verify, compile any misses (when `compiler` is enabled), and parallel-deserialize
/// plugin components into a single shared runtime [`Engine`] (`enable_compiler(false)`).
pub fn prewarm_bundle(
    plugins_dir: &Path,
    cache_dir: &Path,
    files: &[PathBuf],
    fuel: bool,
) -> wasmtime::Result<PrewarmedBundle> {
    let rt_cfg = runtime_engine_config(&EngineConfigOptions::runtime(fuel))?;
    let engine = Engine::new(&rt_cfg)?;
    if files.is_empty() {
        return Ok(PrewarmedBundle {
            engine,
            fuel,
            components: HashMap::new(),
            cache_hits: 0,
            cache_misses: 0,
        });
    }

    let dir_index = ManifestIndex::load(plugins_dir);
    let cache_index = ManifestIndex::load(cache_dir);
    #[cfg(feature = "compiler")]
    let compat = compat_key_for(fuel)?;

    enum Candidate<'a> {
        Hit {
            file: PathBuf,
            name: String,
            cwasm: PathBuf,
            index: &'a ManifestIndex,
            #[cfg(feature = "compiler")]
            fallback_wasm: Option<(Vec<u8>, PathBuf)>,
        },
        #[cfg(feature = "compiler")]
        Miss {
            file: PathBuf,
            name: String,
            wasm: Vec<u8>,
            artifact: PathBuf,
        },
    }

    // Step 1: Resolve candidate `.cwasm` paths in parallel (including hashing raw `.wasm`
    // files once under `compiler` so we never read/hash `.wasm` a second time).
    let classified: Vec<Option<Candidate<'_>>> = std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(files.len());
        for file in files {
            let dir_idx = &dir_index;
            let cache_idx = &cache_index;
            handles.push(s.spawn(move || -> Option<Candidate<'_>> {
                let name = file
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "plugin".into());
                if file.extension().is_some_and(|x| x == "cwasm") {
                    return Some(Candidate::Hit {
                        file: file.clone(),
                        name,
                        cwasm: file.clone(),
                        index: dir_idx,
                        #[cfg(feature = "compiler")]
                        fallback_wasm: None,
                    });
                }
                let sibling_cwasm = file.with_extension("cwasm");
                if sibling_cwasm.is_file() {
                    return Some(Candidate::Hit {
                        file: file.clone(),
                        name,
                        cwasm: sibling_cwasm,
                        index: dir_idx,
                        #[cfg(feature = "compiler")]
                        fallback_wasm: None,
                    });
                }
                let precompiled = cache_dir.join(format!("{name}.cwasm"));
                if precompiled.is_file() {
                    return Some(Candidate::Hit {
                        file: file.clone(),
                        name,
                        cwasm: precompiled,
                        index: cache_idx,
                        #[cfg(feature = "compiler")]
                        fallback_wasm: None,
                    });
                }
                #[cfg(feature = "compiler")]
                {
                    let Ok(bytes) = std::fs::read(file) else {
                        return None;
                    };
                    let artifact = artifact_path(cache_dir, &name, &bytes, compat);
                    if artifact.is_file() {
                        Some(Candidate::Hit {
                            file: file.clone(),
                            name,
                            cwasm: artifact.clone(),
                            index: cache_idx,
                            fallback_wasm: Some((bytes, artifact)),
                        })
                    } else {
                        Some(Candidate::Miss {
                            file: file.clone(),
                            name,
                            wasm: bytes,
                            artifact,
                        })
                    }
                }
                #[cfg(not(feature = "compiler"))]
                {
                    None
                }
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().ok().flatten())
            .collect()
    });

    let mut hit_candidates = Vec::new();
    #[cfg(feature = "compiler")]
    let mut misses: Vec<(PathBuf, String, Vec<u8>, PathBuf)> = Vec::new();

    for item in classified.into_iter().flatten() {
        match item {
            Candidate::Hit {
                file,
                name,
                cwasm,
                index,
                #[cfg(feature = "compiler")]
                fallback_wasm,
            } => hit_candidates.push((
                file,
                name,
                cwasm,
                index,
                #[cfg(feature = "compiler")]
                fallback_wasm,
            )),
            #[cfg(feature = "compiler")]
            Candidate::Miss {
                file,
                name,
                wasm,
                artifact,
            } => misses.push((file, name, wasm, artifact)),
        }
    }

    // Step 2: Parallel SHA-256 verification + `Component::deserialize_file` for all hits.
    let mut components: HashMap<PathBuf, Component> = HashMap::with_capacity(files.len());
    let mut cache_hits = 0u64;
    #[cfg_attr(not(feature = "compiler"), allow(unused_mut))]
    let mut cache_misses = 0u64;

    let hit_results: Vec<_> = std::thread::scope(|s| {
        let eng = &engine;
        let mut handles = Vec::with_capacity(hit_candidates.len());
        for cand in hit_candidates {
            handles.push(s.spawn(move || {
                #[cfg(feature = "compiler")]
                let (file, name, cwasm, index, fallback_wasm) = cand;
                #[cfg(not(feature = "compiler"))]
                let (file, name, cwasm, index) = cand;
                let res = deserialize_verified_cwasm_with_index(eng, &cwasm, &name, Some(index));
                #[cfg(feature = "compiler")]
                {
                    (file, name, res, fallback_wasm)
                }
                #[cfg(not(feature = "compiler"))]
                {
                    (file, name, res)
                }
            }));
        }
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    for item in hit_results {
        #[cfg(feature = "compiler")]
        let (file, name, res, fallback_wasm) = item;
        #[cfg(not(feature = "compiler"))]
        let (file, name, res) = item;
        match res {
            Ok(component) => {
                components.insert(file, component);
                cache_hits += 1;
            }
            Err(err) => {
                tracing::warn!(
                    plugin = %name,
                    "prewarm artifact unusable ({err:#})"
                );
                #[cfg(feature = "compiler")]
                if let Some((wasm, artifact)) = fallback_wasm {
                    misses.push((file, name, wasm, artifact));
                }
            }
        }
    }

    // Step 3 (cold misses only, `compiler` feature): lazily construct ONE Cranelift
    // engine, compile misses, batch-update `manifest.txt`, drop engine + trim heap,
    // and deserialize newly written `.cwasm` files into `engine`.
    #[cfg(feature = "compiler")]
    if !misses.is_empty() {
        let compile_cfg = compiler_engine_config(&EngineConfigOptions::runtime(fuel))?;
        let compile_engine = Engine::new(&compile_cfg)?;
        let mut manifest_updates: Vec<(PathBuf, String)> = Vec::new();
        let mut compiled_files: Vec<(PathBuf, String, PathBuf, Option<Vec<u8>>)> = Vec::new();

        for (file, name, wasm, artifact) in misses {
            match compile_engine.precompile_component(&wasm) {
                Ok(compiled) => {
                    cache_misses += 1;
                    match write_artifact(&artifact, &compiled) {
                        Ok(()) => {
                            let digest = sha256_hex(&compiled);
                            gc_artifacts(cache_dir, &name, &artifact);
                            manifest_updates.push((artifact.clone(), digest));
                            compiled_files.push((file, name, artifact, None));
                        }
                        Err(err) => {
                            tracing::warn!(
                                plugin = %name,
                                artifact = %artifact.display(),
                                "prewarm cache write failed: {err}"
                            );
                            compiled_files.push((file, name, artifact, Some(compiled)));
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        plugin = %name,
                        "plugin precompile failed {}: {err:#}",
                        file.display()
                    );
                }
            }
        }
        drop(compile_engine);

        let manifest_ok = if !manifest_updates.is_empty() {
            let refs: Vec<(&Path, &str)> = manifest_updates
                .iter()
                .map(|(p, h)| (p.as_path(), h.as_str()))
                .collect();
            match record_manifest_artifacts_batch(cache_dir, &refs) {
                Ok(()) => true,
                Err(err) => {
                    tracing::warn!(
                        dir = %cache_dir.display(),
                        "prewarm manifest batch write failed: {err}"
                    );
                    false
                }
            }
        } else {
            true
        };

        let fresh_index = ManifestIndex::load(cache_dir);
        for (file, name, artifact, fallback_bytes) in compiled_files {
            let comp = if manifest_ok && fallback_bytes.is_none() {
                deserialize_verified_cwasm_with_index(&engine, &artifact, &name, Some(&fresh_index))
            } else if let Some(bytes) = fallback_bytes {
                // SAFETY: `bytes` were just produced by our matching compiler engine.
                unsafe { Component::deserialize(&engine, &bytes) }
            } else {
                continue;
            };
            match comp {
                Ok(c) => {
                    tracing::info!("plugin precompiled: {}", file.display());
                    components.insert(file, c);
                }
                Err(err) => {
                    tracing::warn!(
                        plugin = %name,
                        "prewarm deserialize after compile failed: {err:#}"
                    );
                }
            }
        }
        release_free_heap();
    }

    Ok(PrewarmedBundle {
        engine,
        fuel,
        components,
        cache_hits,
        cache_misses,
    })
}
use std::time::Duration;

use parking_lot::Mutex;

use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

/// RAII guard marking that a guest WASM call is actively executing on this host.
/// The epoch ticker thread skips `engine.increment_epoch()` while idle so zero
/// cross-core atomic writes happen between guest calls.
pub(crate) struct GuestGuard<'a>(&'a AtomicBool);

impl<'a> GuestGuard<'a> {
    #[inline]
    pub(crate) fn enter(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Release);
        Self(flag)
    }
}

impl Drop for GuestGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct CappedPipeInner {
    dirty: AtomicBool,
    total_written: AtomicUsize,
    cap: usize,
    buf: Mutex<Vec<u8>>,
}

/// Dirty-flagged bounded output pipe replacing `MemoryOutputPipe` for guest stdio.
///
/// Quiet guest calls check a single `AtomicBool` (0 locks, 0 allocations, 0 buffer
/// copies). Draining moves pending bytes out instead of cloning historical output.
#[derive(Clone)]
struct CappedOutputPipe(Arc<CappedPipeInner>);

impl CappedOutputPipe {
    fn new(cap: usize) -> Self {
        Self(Arc::new(CappedPipeInner {
            dirty: AtomicBool::new(false),
            total_written: AtomicUsize::new(0),
            cap,
            buf: Mutex::new(Vec::new()),
        }))
    }

    fn write_slice(&self, data: &[u8]) -> Result<usize, wasmtime_wasi::p2::StreamError> {
        let mut buf = self.0.buf.lock();
        let total = self.0.total_written.load(Ordering::Relaxed);
        let remaining = self.0.cap.saturating_sub(total);
        if data.len() > remaining {
            return Err(wasmtime_wasi::p2::StreamError::Trap(wasmtime::format_err!(
                "write beyond capacity of CappedOutputPipe"
            )));
        }
        if !data.is_empty() {
            buf.extend_from_slice(data);
            self.0
                .total_written
                .store(total + data.len(), Ordering::Relaxed);
            self.0.dirty.store(true, Ordering::Release);
        }
        Ok(data.len())
    }

    #[inline]
    fn take_if_dirty(&self) -> Option<Vec<u8>> {
        if !self.0.dirty.swap(false, Ordering::AcqRel) {
            return None;
        }
        let mut buf = self.0.buf.lock();
        if buf.is_empty() {
            return None;
        }
        Some(std::mem::take(&mut *buf))
    }
}

impl wasmtime_wasi::cli::IsTerminal for CappedOutputPipe {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl wasmtime_wasi::cli::StdoutStream for CappedOutputPipe {
    fn p2_stream(&self) -> Box<dyn wasmtime_wasi::p2::OutputStream> {
        Box::new(self.clone())
    }

    fn async_stream(&self) -> Box<dyn tokio::io::AsyncWrite + Send + Sync> {
        Box::new(self.clone())
    }
}

#[wasmtime_wasi::async_trait]
impl wasmtime_wasi::p2::Pollable for CappedOutputPipe {
    async fn ready(&mut self) {}
}

impl wasmtime_wasi::p2::OutputStream for CappedOutputPipe {
    fn write(&mut self, bytes: bytes::Bytes) -> wasmtime_wasi::p2::StreamResult<()> {
        self.write_slice(&bytes).map(|_| ())
    }

    fn flush(&mut self) -> wasmtime_wasi::p2::StreamResult<()> {
        Ok(())
    }

    fn check_write(&mut self) -> wasmtime_wasi::p2::StreamResult<usize> {
        let total = self.0.total_written.load(Ordering::Relaxed);
        if total < self.0.cap {
            Ok(self.0.cap - total)
        } else {
            Err(wasmtime_wasi::p2::StreamError::Closed)
        }
    }
}

impl tokio::io::AsyncWrite for CappedOutputPipe {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        data: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let mut buf = self.0.buf.lock();
        let total = self.0.total_written.load(Ordering::Relaxed);
        let amt = data.len().min(self.0.cap.saturating_sub(total));
        if amt > 0 {
            buf.extend_from_slice(&data[..amt]);
            self.0.total_written.store(total + amt, Ordering::Relaxed);
            self.0.dirty.store(true, Ordering::Release);
        }
        std::task::Poll::Ready(Ok(amt))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

pub mod anticheat_host;
pub mod events;

/// Per-plugin call statistics for the built-in profiler
/// (`PluginHost::set_profiling`/`take_stats`): guest entry calls and host
/// imports accumulate in [`stats::PluginStats`]; off costs one atomic load.
pub mod stats;

/// Generated bindings for `beichenmc:plugin@0.8.0` (`wit/`).
/// Host-side `Host` traits live under `bindings::beichenmc::plugin::*`;
/// WIT types (`Event`, `PlayerSnapshot`, …) under
/// `bindings::beichenmc::plugin::types`.
pub mod bindings {
    wasmtime::component::bindgen!({
        world: "plugin",
        path: "wit",
        additional_derives: [PartialEq],
        imports: {
            default: trappable,
        },
    });
}

/// Optional versioned imports, separate from the frozen plugin world.
pub mod gui_context {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-gui-context",
        imports: { default: trappable },
    });
}

/// Optional versioned CoW arena snapshot, schematic baking, and PvE host helpers.
pub mod arena {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-arena",
        imports: { default: trappable },
    });
}

/// Optional versioned scoreboard team nametag-visibility extension.
pub mod team_nametag {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-team-nametag",
        imports: { default: trappable },
    });
}

/// Optional versioned player skin-masking extension (presentation-only
/// `textures` suppression in player-info entries).
pub mod skin_mask {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-skin-mask",
        imports: { default: trappable },
    });
}

/// Optional versioned per-viewer skin-mask bypass extension (keeps
/// `beichenmc:skin-mask@0.1.0` frozen and backward-compatible).
pub mod skin_mask_bypass {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-skin-mask-bypass",
        imports: { default: trappable },
    });
}

/// Optional capability-gated off-tick UDP socket extension.
pub mod udp {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-udp",
        imports: { default: trappable },
    });
}

/// Optional capability-gated world NBT, biome painting, entity NBT, block tick,
/// block ack, and movement-bypass extension.
pub mod world_nbt {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-world-nbt",
        imports: { default: trappable },
    });
}

/// Optional host import (`beichenmc:biome-blocks@0.1.0`) for capability-gated
/// per-block (1x1x1) biome painting in MC 26.4+ without modifying the frozen
/// `beichenmc:world-nbt@0.1.0` WIT surface.
pub mod biome_blocks {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-biome-blocks",
        imports: { default: trappable },
    });
}

/// Optional capability-gated temporary regional fluid physics overrides.
pub mod fluid_regions {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-fluid-regions",
        imports: { default: trappable },
    });
}

/// Optional guest export (`beichenmc:tick-batch@0.1.0`) for batched high-frequency
/// `PlayerMove` + `ClientTickEnd` crossings (one WASM call per tick per opting-in
/// guest; zero breaking change for legacy guests that omit the export).
pub mod tick_batch {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-tick-batch",
        additional_derives: [PartialEq],
    });
}

/// Optional observer for player hits that actually changed health or absorption.
pub mod damage {
    wasmtime::component::bindgen!({
        world: "damage-extension",
        path: "wit-damage",
    });
}

pub use damage::exports::beichenmc::damage::damage::Receipt as DamageReceipt;

/// Optional synchronous gate for enchanting-table preview offers
/// (`beichenmc:enchant@0.1.0`). One call carries every button's offer
/// and returns one verdict per offer; guests that omit the export keep
/// vanilla previews at zero cost.
pub mod enchant {
    wasmtime::component::bindgen!({
        world: "enchant-extension",
        path: "wit-enchant",
    });
}

pub use enchant::exports::beichenmc::enchant::enchant::PreviewOffer as EnchantPreviewOffer;

/// Optional synchronous cooldown policy for spear lunge (`beichenmc:lunge@0.1.0`).
/// Called before post-piercing-attack effects fire when not already on cooldown;
/// guests that omit the export leave lunge without a cooldown at zero cost.
pub mod lunge {
    wasmtime::component::bindgen!({
        world: "lunge-extension",
        path: "wit-lunge",
    });
}

/// Optional guest export (`beichenmc:block-physics@0.1.0`) for synchronous
/// world-physics protection hooks (`on-block-piston`, `on-block-from-to`,
/// `on-block-spread`). Zero overhead and zero ABI breakage for legacy guests.
pub mod block_physics {
    wasmtime::component::bindgen!({
        world: "block-physics-extension",
        path: "wit-block-physics",
        additional_derives: [PartialEq],
    });
}

/// Optional, operator-owned prepared statements on a separate pool.
pub mod db_write {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-db-write",
        imports: { default: trappable },
    });
}

/// Optional guest export (`beichenmc:hot-restart@0.1.0`) for stateful
/// zero-drop hot restarts (`on-hot-save` / `on-hot-restore`). Unmodified
/// guests continue running the v1 `on-disable`/`on-enable` lifecycle.
pub mod hot_restart {
    wasmtime::component::bindgen!({
        world: "hot-restart-extension",
        path: "wit-hot-restart",
    });
}

/// Optional host import (`beichenmc:item-meta@0.1.0`) for reading item-stack
/// display metadata on the native host without loading `mc-data` inside guest WASM.
pub mod item_meta {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-item-meta",
        imports: { default: trappable },
    });
}

/// Optional host import (`beichenmc:bedrock@0.1.0`) exposing native Bedrock crossplay
/// session metadata (`is-bedrock`, `device-os`, `input-mode`, `xuid`, `get-player-info`)
/// without modifying the frozen `0.14.0` WIT surface.
pub mod bedrock {
    wasmtime::component::bindgen!({
        world: "bedrock-guest",
        path: "wit-bedrock",
        imports: { default: trappable },
    });
}

/// Optional host import (`beichenmc:runtime-tuning@0.1.0`) exposing live
/// view-distance / mob-cap tuning, container RAM limits, and zero-generation
/// world pregen coverage queries without modifying the frozen `0.14.0` WIT surface.
pub mod runtime_tuning {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-runtime-tuning",
        imports: { default: trappable },
    });
}

/// Optional host import (`beichenmc:fast-batch@0.1.0`) exposing batched,
/// lightweight player state, permission checks, inventory summaries, and
/// per-handler listening toggles without modifying the frozen `0.14.0` WIT surface.
pub mod fast_batch {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-fast-batch",
        imports: { default: trappable },
    });
}

/// Optional companion package (`beichenmc:bot@0.1.0`) for server-side virtual
/// PvP bots, kept separate from the frozen plugin WIT surface.
pub mod bot_ext {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "wit-bot",
        imports: { default: trappable },
    });
}

use arena::beichenmc::arena::arena as arena_wit;
use bedrock::beichenmc::bedrock::host as bedrock_wit;
use bedrock::beichenmc::bedrock::types as bedrock_types_wit;
use biome_blocks::beichenmc::biome_blocks::biome_blocks as biome_blocks_wit;
use bot_ext::beichenmc::bot::bot as bot_wit;
use db_write::beichenmc::db_write::db_write as db_write_wit;
use fast_batch::beichenmc::fast_batch::fast_host as fast_host_wit;
use gui_context::beichenmc::gui_context::gui_context as gui_context_wit;
use item_meta::beichenmc::item_meta::item_meta as item_meta_wit;
use runtime_tuning::beichenmc::runtime_tuning::runtime_tuning as runtime_tuning_wit;
use skin_mask::beichenmc::skin_mask::skin_mask as skin_mask_wit;
use skin_mask_bypass::beichenmc::skin_mask_bypass::skin_mask_bypass as skin_mask_bypass_wit;
use team_nametag::beichenmc::team_nametag::team_nametag as team_nametag_wit;
use udp::beichenmc::udp::udp as udp_wit;
use world_nbt::beichenmc::world_nbt::world_nbt as world_nbt_wit;
use fluid_regions::beichenmc::fluid_regions::fluid_regions as fluid_regions_wit;

pub use fast_host_wit::{ItemSummary, LightPlayerState};

/// Host-side lookup methods backing `beichenmc:fast-batch@0.1.0/fast-host`.
///
/// Default implementations return empty/false/0 so synthetic test contexts stay
/// concise while production `ServerCtx` provides direct zero-overhead implementations.
pub trait FastHostLookup {
    fn fast_online_player_states(&mut self) -> Vec<LightPlayerState> {
        Vec::new()
    }

    fn fast_has_permissions_batch(&mut self, _player: &str, nodes: &[String]) -> Vec<bool> {
        vec![false; nodes.len()]
    }

    fn fast_has_permissions_mask(&mut self, _player: &str, _nodes: &[String]) -> u64 {
        0
    }

    fn fast_get_item_summaries(&mut self, _player: &str) -> Vec<ItemSummary> {
        Vec::new()
    }
}

/// Identity captured from the exact open menu an event was raised for.
#[derive(Clone, Debug)]
pub struct GuiOwner {
    pub plugin: Arc<str>,
    pub instance: u64,
}

pub trait GuiInstanceLookup {
    fn current_gui_instance(&self, player: &str) -> Option<u64>;
}

use bindings::beichenmc::plugin as wit;

/// Whether engines created from now on write `/tmp/perf-<pid>.map`.
static PERF_MAP: AtomicBool = AtomicBool::new(false);

/// Opt this process into wasmtime's perf map (JIT function names for the
/// sampling profiler). Call before the first `PluginHost` is created.
pub fn enable_perf_map() {
    PERF_MAP.store(true, Ordering::Relaxed);
}
pub use wasmtime;
pub use wit::commands::{CommandSender, SenderKind};
pub use wit::events::{Event, EventKind, GuiClickResult};
pub use wit::log::Level as LogLevel;
pub use wit::types::{GuiItem, PlayerInfo, PlayerSnapshot, Priority};

pub use events::{Handler, is_cancelled, kind_of, merge_mutable, priority_rank, sort_handlers};
use events::incoming_channel_valid;
pub use stats::PluginStats;
pub use block_physics::exports::beichenmc::block_physics::block_physics::BlockPos as BlockPhysicsPos;
pub use tick_batch::exports::beichenmc::tick_batch::tick_batch::{
    MoveBatchItem, MoveBatchVerdict, Vec3 as TickBatchVec3,
};

const TICK_BATCH_EXPORT_IFACE: &str = "beichenmc:tick-batch/tick-batch@0.1.0";
const BLOCK_PHYSICS_EXPORT_IFACE: &str = "beichenmc:block-physics/block-physics@0.1.0";
const HOT_RESTART_EXPORT_IFACE: &str = "beichenmc:hot-restart/hot-restart@0.1.0";

/// Maximum serialized hot-restart state blob accepted per WASM plugin (4 MiB).
pub const MAX_PLUGIN_HOT_STATE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of per-plugin hot-restart state entries carried in one
/// handoff snapshot. Bounds the aggregate against a guest (or native mode)
/// returning an unbounded entry list.
pub const MAX_PLUGIN_HOT_STATES: usize = 256;

/// Maximum aggregate bytes of all per-plugin hot-restart state entries in
/// one handoff (64 MiB; the snapshot envelope itself is capped separately
/// by `beichen-hot-restart`).
pub const MAX_PLUGIN_HOT_STATES_TOTAL_BYTES: usize = 64 * 1024 * 1024;

/// Sanitize `(plugin_id, state)` hot-restart pairs before they enter (save
/// path) or are applied from (restore path) a handoff snapshot.
///
/// Deterministic and order-preserving: entries are scanned in input order
/// and dropped (with a warning) when the plugin id is empty, the blob
/// exceeds [`MAX_PLUGIN_HOT_STATE_BYTES`], the id already produced a kept
/// entry (first valid entry wins), [`MAX_PLUGIN_HOT_STATES`] entries were
/// already kept, or keeping the entry would exceed
/// [`MAX_PLUGIN_HOT_STATES_TOTAL_BYTES`] (a later smaller entry may still
/// fit). Empty blobs are valid state and are kept. The output is exactly
/// what `on-hot-restore` consumers receive, so a
/// save -> sanitize -> restore roundtrip is byte-identical for every kept
/// plugin and in the original save order.
pub fn sanitize_plugin_hot_states(states: Vec<(String, Vec<u8>)>) -> Vec<(String, Vec<u8>)> {
    let mut seen = std::collections::HashSet::new();
    let mut total = 0usize;
    let mut out = Vec::new();
    for (id, state) in states {
        if id.is_empty() {
            tracing::warn!("dropping hot-restart plugin state with empty plugin id");
            continue;
        }
        if state.len() > MAX_PLUGIN_HOT_STATE_BYTES {
            tracing::warn!(
                plugin = %id,
                bytes = state.len(),
                cap = MAX_PLUGIN_HOT_STATE_BYTES,
                "dropping oversized hot-restart plugin state"
            );
            continue;
        }
        if seen.contains(&id) {
            tracing::warn!(
                plugin = %id,
                "dropping duplicate hot-restart plugin state; first entry wins"
            );
            continue;
        }
        if out.len() >= MAX_PLUGIN_HOT_STATES {
            tracing::warn!(
                plugin = %id,
                cap = MAX_PLUGIN_HOT_STATES,
                "dropping hot-restart plugin state beyond entry cap"
            );
            continue;
        }
        match total.checked_add(state.len()) {
            Some(next) if next <= MAX_PLUGIN_HOT_STATES_TOTAL_BYTES => total = next,
            _ => {
                tracing::warn!(
                    plugin = %id,
                    bytes = state.len(),
                    cap = MAX_PLUGIN_HOT_STATES_TOTAL_BYTES,
                    "dropping hot-restart plugin state beyond aggregate cap"
                );
                continue;
            }
        }
        seen.insert(id.clone());
        out.push((id, state));
    }
    out
}

/// First valid hot-restart blob for `plugin_id` in `states`, using the same
/// per-entry rules as [`sanitize_plugin_hot_states`] (empty ids and
/// oversized blobs skipped, first valid entry per id wins) without cloning
/// payloads. Aggregate entry/total caps are enforced when the snapshot is
/// assembled (save path); this lookup is the restore-side selection.
pub fn plugin_hot_state_for<'a>(
    states: &'a [(String, Vec<u8>)],
    plugin_id: &str,
) -> Option<&'a [u8]> {
    if plugin_id.is_empty() {
        return None;
    }
    states
        .iter()
        .find(|(id, state)| {
            !id.is_empty() && id == plugin_id && state.len() <= MAX_PLUGIN_HOT_STATE_BYTES
        })
        .map(|(_, state)| state.as_slice())
}

/// Probe an already-instantiated plugin component for the optional
/// `beichenmc:hot-restart/hot-restart@0.1.0` export. Returns `None` silently
/// for guests that do not export the interface.
fn probe_hot_restart_extension<T>(
    mut store: impl wasmtime::AsContextMut<Data = T>,
    instance: &wasmtime::component::Instance,
    plugin: &str,
) -> Option<hot_restart::HotRestartExtension> {
    let has_export = instance
        .get_export_index(&mut store, None, HOT_RESTART_EXPORT_IFACE)
        .is_some();
    if !has_export {
        return None;
    }
    match hot_restart::HotRestartExtension::new(&mut store, instance) {
        Ok(ext) => Some(ext),
        Err(err) => {
            tracing::warn!(
                plugin = %plugin,
                iface = HOT_RESTART_EXPORT_IFACE,
                "plugin exports optional hot-restart interface with incompatible signature ({err:#}); ignoring"
            );
            None
        }
    }
}

/// Probe an already-instantiated plugin component for the optional
/// `beichenmc:block-physics/block-physics@0.1.0` export. Returns `None`
/// silently for unmodified guests that do not export the interface.
fn probe_block_physics_extension<T>(
    mut store: impl wasmtime::AsContextMut<Data = T>,
    instance: &wasmtime::component::Instance,
    plugin: &str,
) -> Option<block_physics::BlockPhysicsExtension> {
    let has_export = instance
        .get_export_index(&mut store, None, BLOCK_PHYSICS_EXPORT_IFACE)
        .is_some();
    if !has_export {
        return None;
    }
    match block_physics::BlockPhysicsExtension::new(&mut store, instance) {
        Ok(ext) => Some(ext),
        Err(err) => {
            tracing::warn!(
                plugin = %plugin,
                iface = BLOCK_PHYSICS_EXPORT_IFACE,
                "plugin exports optional block-physics interface with incompatible signature ({err:#}); ignoring"
            );
            None
        }
    }
}

/// Probe an already-instantiated plugin component for the optional
/// `beichenmc:tick-batch/tick-batch@0.1.0` export. Returns `None` silently for
/// unmodified legacy guests that do not export the interface; logs a warning if
/// the export name is present with an incompatible signature.
fn probe_tick_batch_extension<T>(
    mut store: impl wasmtime::AsContextMut<Data = T>,
    instance: &wasmtime::component::Instance,
    plugin: &str,
) -> Option<tick_batch::Extension> {
    let has_export = instance
        .get_export_index(&mut store, None, TICK_BATCH_EXPORT_IFACE)
        .is_some();
    if !has_export {
        return None;
    }
    match tick_batch::Extension::new(&mut store, instance) {
        Ok(ext) => Some(ext),
        Err(err) => {
            tracing::warn!(
                plugin = %plugin,
                iface = TICK_BATCH_EXPORT_IFACE,
                "plugin exports optional tick-batch interface with incompatible signature ({err:#}); falling back to per-event dispatch"
            );
            None
        }
    }
}

/// Merge move-batch verdicts across one or more opting-in guests.
///
/// - Out-of-bounds indices (`index as usize >= moves_len`) are ignored defensively.
/// - Cancellation follows OR semantics: if any guest returns `cancelled: true` for
///   an index, a subsequent `cancelled: false` cannot clear it.
/// - Returned entries are sorted by ascending `index` with no duplicates.
fn merge_tick_batch_verdicts(
    moves_len: usize,
    verdicts: impl IntoIterator<Item = MoveBatchVerdict>,
) -> Vec<MoveBatchVerdict> {
    if moves_len == 0 {
        return Vec::new();
    }
    let mut merged: Vec<Option<bool>> = vec![None; moves_len];
    let mut any = false;
    for v in verdicts {
        let idx = v.index as usize;
        if idx >= moves_len {
            continue;
        }
        any = true;
        merged[idx] = Some(merged[idx].unwrap_or(false) || v.cancelled);
    }
    if !any {
        return Vec::new();
    }
    merged
        .into_iter()
        .enumerate()
        .filter_map(|(i, decision)| {
            decision.map(|cancelled| MoveBatchVerdict {
                index: i as u32,
                cancelled,
            })
        })
        .collect()
}
/// Every host interface a server-side context must implement (all the
/// generated `Host` traits except `events`/`scheduler`, which the host
/// bookkeeping owns, and the marker-only `types`).
pub trait PluginCtx:
    Send
    + 'static
    + GuiInstanceLookup
    + FastHostLookup
    + arena_wit::Host
    + bedrock_wit::Host
    + bedrock_types_wit::Host
    + bot_wit::Host
    + item_meta_wit::Host
    + db_write_wit::Host
    + runtime_tuning_wit::Host
    + team_nametag_wit::Host
    + skin_mask_wit::Host
        + skin_mask_bypass_wit::Host
    + udp_wit::Host
    + world_nbt_wit::Host
    + biome_blocks_wit::Host
    + fluid_regions_wit::Host
    + wit::bossbar::Host
    + wit::clock::Host
    + wit::commands::Host
    + wit::dialogs::Host
    + wit::egress::Host
    + wit::db::Host
    + wit::perms::Host
    + wit::entity::Host
    + wit::extras::Host
    + wit::meetups::Host
    + wit::region_jobs::Host
    + wit::gui::Host
    + wit::inventory::Host
    + wit::log::Host
    + wit::player::Host
    + wit::recipes::Host
    + wit::scoreboard::Host
    + wit::server::Host
    + wit::spectator::Host
    + wit::storage::Host
    + wit::world::Host
{
}

impl<T> PluginCtx for T where
    T: Send
        + 'static
        + GuiInstanceLookup
        + FastHostLookup
        + arena_wit::Host
        + bedrock_wit::Host
        + bedrock_types_wit::Host
        + bot_wit::Host
        + item_meta_wit::Host
        + db_write_wit::Host
        + runtime_tuning_wit::Host
        + team_nametag_wit::Host
        + skin_mask_wit::Host
        + skin_mask_bypass_wit::Host
        + udp_wit::Host
        + world_nbt_wit::Host
        + biome_blocks_wit::Host
        + fluid_regions_wit::Host
        + wit::bossbar::Host
        + wit::clock::Host
        + wit::commands::Host
        + wit::dialogs::Host
        + wit::egress::Host
        + wit::db::Host
        + wit::perms::Host
        + wit::dialogs::Host
        + wit::entity::Host
        + wit::extras::Host
        + wit::meetups::Host
        + wit::region_jobs::Host
        + wit::gui::Host
        + wit::inventory::Host
        + wit::log::Host
        + wit::player::Host
        + wit::recipes::Host
        + wit::scoreboard::Host
        + wit::server::Host
        + wit::spectator::Host
        + wit::storage::Host
        + wit::world::Host
{
}

/// Sandboxing limits applied to every plugin store and guest call.
/// Per-plugin overrides come from the manifest `[limits]` table
/// (`memory_mib`, `fuel_per_call`, `call_budget_ms`); absent keys keep
/// these defaults ([`Limits::default`]).
#[derive(Debug, Clone)]
pub struct Limits {
    /// How often the ticker thread bumps the engine epoch.
    pub epoch_tick: Duration,
    /// CPU budget for `on-event`/`on-command`/`on-task` calls: the guest's own
    /// execution time, measured as the CPU time of the thread that runs it
    /// (`CLOCK_THREAD_CPUTIME_ID`). A guest that is descheduled — a busy box, a
    /// gate run — accrues no budget. Host-import time is paused out of it (a
    /// stalled host — mutexes, channel pushes, packet encoding — must never trap a
    /// healthy plugin). Wall time is a safety cap at `WALL_SAFETY_FACTOR` × this
    /// budget (minus host-import wall time), so a hung guest still traps. The
    /// deadline is enforced by the epoch-deadline callback, which re-checks the
    /// guest's remaining budget at each epoch tick.
    /// Guest compute is bounded by this CPU budget alone unless `fuel_per_call` is
    /// set (see there).
    pub call_budget: Duration,
    /// Optional aggregate tick pressure threshold for deferrable periodic jobs.
    /// No effect on per-tick timers, one-shots, event handlers or trap budgets.
    pub defer_periodic_after: Option<Duration>,
    /// Guest CPU budget for instantiation and for `on-enable` (each gets its
    /// own window — [`PluginHost::load_file_with_limits`] re-arms between
    /// them). Compilation is not guest work and is not covered by it: guests
    /// compile on the prewarm thread / into the artifact cache, not here.
    pub load_budget: Duration,
    /// Opt-in deterministic CPU bound: fuel granted before every guest call.
    /// `Some` turns on wasmtime fuel metering for the whole engine (every
    /// plugin's code is then instrumented, so it is opt-in: a host where no
    /// loaded plugin asks for it stays unmetered); `None` (the default) means
    /// no fuel bound and no instrumentation — `call_budget` is then the only
    /// bound on a spinning plugin. Manifest: `[limits] fuel_per_call`.
    pub fuel_per_call: Option<u64>,
    /// Per-plugin linear-memory + table cap.
    pub memory_bytes: usize,
    /// Capture buffer for guest stdout/stderr (drained into `log::Host::log`).
    pub stdio_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            epoch_tick: Duration::from_millis(5),
            call_budget: Duration::from_millis(25),
            defer_periodic_after: None,
            // Guest CPU, not wall time: instantiation's component start plus a
            // `on-enable` that fills tables and registers handlers can burn real
            // CPU on a cold boot, but never "waited" time (descheduling accrues
            // nothing — measured on `CLOCK_THREAD_CPUTIME_ID`). 30 s of guest CPU
            // still traps a guest that spins at load.
            load_budget: Duration::from_secs(30),
            fuel_per_call: None,
            memory_bytes: 16 * 1024 * 1024,
            stdio_bytes: 64 * 1024,
        }
    }
}

impl Limits {
    /// Manifest `[limits]`: `None` entries keep the `Limits::default()`
    /// value.
    pub fn from_manifest(
        memory_mib: Option<u32>,
        fuel_per_call: Option<u64>,
        call_budget_ms: Option<u64>,
    ) -> Self {
        let mut l = Self::default();
        if let Some(mib) = memory_mib {
            l.memory_bytes = mib as usize * 1024 * 1024;
        }
        // Manifest `fuel_per_call` is the opt-in: the host meters fuel when a
        // loaded plugin asks for it (`PluginHost::load_file_with_limits`).
        l.fuel_per_call = fuel_per_call;
        if let Some(ms) = call_budget_ms {
            l.call_budget = Duration::from_millis(ms);
        }
        l
    }
}

/// One registered handler's host-side record, keyed per plugin. `id`s are
/// allocated per plugin in `events.register` call order and returned to the
/// guest as the `on-event` `handler` parameter.
#[derive(Debug, Default)]
struct Registry {
    handlers: Vec<Handler>,
    /// Per-plugin `events.register` counter (next handler id).
    next_id: HashMap<usize, u32>,
    /// False outside `on-enable` (`events.register` traps elsewhere).
    in_enable: bool,
    /// The plugin currently running `on-enable`.
    enabling: Option<usize>,
    /// `(plugin, kind)` pairs the guest muted (`events.set-listening`): the
    /// kind's handler is skipped by dispatch and absent from `enabled_kinds`
    /// until the guest unmutes it.
    muted: Vec<(usize, EventKind)>,
    /// Set by `events.set-listening` when `muted` changes; cleared by `sync_listening`.
    muted_dirty: Arc<AtomicBool>,
    /// Plugins that registered each incoming plugin-message channel (`events.register-incoming-channel`), in
    /// registration order. A channel with no plugin has no entry; [`Registry::forget_channels`] drops a plugin.
    incoming: HashMap<String, Vec<usize>>,
}

impl Registry {
    /// Forget every incoming channel `plugin` registered (its load was rolled back or it was disabled).
    fn forget_channels(&mut self, plugin: usize) {
        self.incoming.retain(|_, plugins| {
            plugins.retain(|p| *p != plugin);
            !plugins.is_empty()
        });
    }
}

/// A `plugin-message` record reaches only the plugins that registered its channel; every other record,
/// and every other handler, passes.
fn plugin_takes_channel(registry: &Mutex<Registry>, plugin: usize, event: &Event) -> bool {
    match event {
        Event::PluginMessage(e) => registry.lock().incoming.get(&e.channel).is_some_and(|p| p.contains(&plugin)),
        _ => true,
    }
}

/// A scheduler task (`scheduler.run-task-later` / `run-task-timer`); ids
/// are per plugin and dispatch runs due tasks in id order.
#[derive(Debug)]
struct Task {
    plugin: usize,
    id: u32,
    /// Tick at which the task is due (checked after the mode's `on_tick`).
    due: u64,
    /// `Some(period)` for timers.
    period: Option<u32>,
}

#[derive(Debug)]
struct Scheduler {
    tasks: Vec<Task>,
    /// Per-plugin next task id.
    next_id: HashMap<usize, u32>,
    tick: u64,
    /// Earliest `due` tick across `tasks` (`u64::MAX` when empty) for O(1) idle skip.
    next_due_tick: u64,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self {
            tasks: Vec::new(),
            next_id: HashMap::new(),
            tick: 0,
            next_due_tick: u64::MAX,
        }
    }
}

impl Scheduler {
    #[inline]
    fn recompute_next_due(&mut self) {
        self.next_due_tick = self.tasks.iter().map(|t| t.due).min().unwrap_or(u64::MAX);
    }

    /// Advance `tick` by 1 and take all due tasks in `(id, plugin)` order as `(plugin, id)`.
    fn take_due(&mut self) -> Vec<(usize, u32)> {
        self.take_due_if_busy(|_| false)
    }

    fn take_due_if_busy(&mut self, busy: impl Fn(usize) -> bool) -> Vec<(usize, u32)> {
        self.tick += 1;
        let tick = self.tick;
        if tick < self.next_due_tick {
            return Vec::new();
        }
        let mut due: Vec<(usize, u32)> = Vec::new();
        let mut next_due = u64::MAX;
        let mut i = 0;
        while i < self.tasks.len() {
            if self.tasks[i].due <= tick {
                let t = &mut self.tasks[i];
                // Leave the original deadline intact. Overdue work always
                // runs next tick, even under sustained pressure, and then
                // resumes its original phase instead of drifting.
                if t.due == tick && t.period.is_some_and(|p| p > 1) && busy(t.plugin) {
                    next_due = next_due.min(t.due);
                    i += 1;
                    continue;
                }
                due.push((t.plugin, t.id));
                if let Some(period) = t.period {
                    t.due = (t.due + period as u64).max(tick + 1);
                    next_due = next_due.min(t.due);
                    i += 1;
                } else {
                    self.tasks.swap_remove(i);
                }
            } else {
                next_due = next_due.min(self.tasks[i].due);
                i += 1;
            }
        }
        self.next_due_tick = next_due;
        if due.len() > 1 {
            due.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        }
        due
    }
}

/// Per-plugin store data. `C` is the server's per-plugin host context
/// (`PluginCtx`); `plugin` is the name of the calling plugin (derived from
/// the `.wasm` file name), used as the storage/log namespace.
pub struct StoreData<C> {
    pub ctx: C,
    pub plugin: String,
    plugin_idx: usize,
    gui_event_instance: Option<u64>,
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    /// Guest stdout/stderr capture, drained to `log::Host::log` after calls.
    stdout_pipe: CappedOutputPipe,
    stderr_pipe: CappedOutputPipe,
    /// Shared handler registry (written by `events.register`).
    registry: Arc<Mutex<Registry>>,
    /// Shared scheduler (written by the `scheduler` imports).
    scheduler: Arc<Mutex<Scheduler>>,
    /// Guest-only call-budget accounting ([`Limits::call_budget`]). The guest's own time is the CPU time of the thread that runs it
    /// (`CLOCK_THREAD_CPUTIME_ID`), less the time its host-import windows took. A guest that is merely descheduled — by a busy box, a
    /// gate run — accrues no budget. Wall time is kept only as a much larger safety cap ([`WALL_SAFETY_FACTOR`] × `budget`, minus
    /// host-import wall time) so a hung guest still traps.
    ///
    /// The thread CPU clock is read at the call's start and at each epoch tick, not at every host import: on Linux it is a syscall, and
    /// reading it at each of a host-call-heavy guest's imports cost about 0.8 µs a call (a million `clock::now_millis` imports took
    /// 1.87 s, against 1.05 s without the reads). The host-import windows are measured on the monotonic clock, and their wall time
    /// stands in for their CPU time. That undercounts guest CPU only by a host import's blocked time, which is not CPU, and the wall
    /// safety cap bounds that undercount.
    ///
    /// `call_cpu_start` snapshots `(thread_cpu, host_wall_at_snapshot)` lazily on the first epoch tick
    /// (or eagerly at `arm` when profiling or when `budget <= 2ms`); `call_start` snapshots the call's start
    /// lazily on the first epoch tick (or eagerly when profiling or `budget <= 2ms`) so sub-5 ms calls pay
    /// zero `clock_gettime` syscalls; `last_epoch_check` tracks `(wall, cpu)` between consecutive epoch ticks;
    /// `host_wall` is the sum of the outermost host-import windows (`host_started` is the open one; `host_depth`
    /// tracks nested guest round-trips from host code); `budget` is the guest-only grant.
    call_cpu_start: Option<(Duration, Duration)>,
    call_start: Option<std::time::Instant>,
    last_epoch_check: Option<(std::time::Instant, Duration)>,
    budget: Duration,
    host_wall: Duration,
    host_depth: u32,
    host_started: Option<std::time::Instant>,
}

impl<C: Send + 'static> WasiView for StoreData<C> {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl<C: PluginCtx> StoreData<C> {
    /// Forward any bytes the guest printed since the last call to the log.
    /// Quiet calls pay only two atomic flag loads (zero locks, zero allocations).
    #[inline]
    fn drain_stdio(&mut self) {
        for is_err in [false, true] {
            let Some(bytes) = (if is_err {
                self.stderr_pipe.take_if_dirty()
            } else {
                self.stdout_pipe.take_if_dirty()
            }) else {
                continue;
            };
            let chunk = String::from_utf8_lossy(&bytes);
            let chunk = chunk.trim_end();
            if chunk.is_empty() {
                continue;
            }
            let level = if is_err {
                LogLevel::Error
            } else {
                LogLevel::Info
            };
            for line in chunk.lines() {
                let _ = wit::log::Host::log(&mut self.ctx, level, line.to_string());
            }
        }
    }
}

// ---- Host trait implementations (host bookkeeping: events/scheduler) ----

impl<C: Send + 'static> wit::types::Host for StoreData<C> {}

impl<C: PluginCtx> gui_context_wit::Host for StoreData<C> {
    fn current_instance(&mut self, player: String) -> wasmtime::Result<Option<u64>> {
        Ok(self.ctx.current_gui_instance(&player))
    }

    fn event_instance(&mut self) -> wasmtime::Result<Option<u64>> {
        Ok(self.gui_event_instance)
    }
}

impl<C: PluginCtx> fast_host_wit::Host for StoreData<C> {
    fn online_player_states(&mut self) -> wasmtime::Result<Vec<LightPlayerState>> {
        Ok(self.ctx.fast_online_player_states())
    }

    fn has_permissions_batch(
        &mut self,
        player: String,
        nodes: Vec<String>,
    ) -> wasmtime::Result<Vec<bool>> {
        Ok(self.ctx.fast_has_permissions_batch(&player, &nodes))
    }

    fn has_permissions_mask(
        &mut self,
        player: String,
        nodes: Vec<String>,
    ) -> wasmtime::Result<u64> {
        Ok(self.ctx.fast_has_permissions_mask(&player, &nodes))
    }

    fn get_item_summaries(&mut self, player: String) -> wasmtime::Result<Vec<ItemSummary>> {
        Ok(self.ctx.fast_get_item_summaries(&player))
    }

    fn set_handler_listening(&mut self, handler: u32, listening: bool) -> wasmtime::Result<()> {
        let mut reg = self.registry.lock();
        let mut changed = false;
        for h in &mut reg.handlers {
            if h.plugin == self.plugin_idx && h.id == handler && h.listening != listening {
                h.listening = listening;
                changed = true;
            }
        }
        if changed {
            reg.muted_dirty.store(true, Ordering::Release);
        }
        Ok(())
    }
}

impl<C: Send + 'static> wit::events::Host for StoreData<C> {
    fn register(
        &mut self,
        kind: EventKind,
        priority: Priority,
        ignore_cancelled: bool,
    ) -> wasmtime::Result<u32> {
        let mut reg = self.registry.lock();
        if !(reg.in_enable && reg.enabling == Some(self.plugin_idx)) {
            return Err(wasmtime::Error::msg(format!(
                "{}: events.register outside on-enable traps",
                self.plugin
            )));
        }
        let id = reg.next_id.entry(self.plugin_idx).or_insert(0);
        let id = *id;
        *reg.next_id.get_mut(&self.plugin_idx).unwrap() = id + 1;
        reg.handlers.push(Handler {
            plugin: self.plugin_idx,
            kind,
            priority,
            ignore_cancelled,
            id,
            listening: true,
        });
        Ok(id)
    }

    fn set_listening(&mut self, kind: EventKind, listening: bool) -> wasmtime::Result<()> {
        let mut reg = self.registry.lock();
        let key = (self.plugin_idx, kind);
        let was_muted = reg.muted.contains(&key);
        if was_muted == listening {
            if listening {
                reg.muted.retain(|m| *m != key);
            } else {
                reg.muted.push(key);
            }
            reg.muted_dirty.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn register_incoming_channel(&mut self, channel: String) -> wasmtime::Result<bool> {
        if !incoming_channel_valid(&channel) {
            return Ok(false);
        }
        let mut reg = self.registry.lock();
        let plugins = reg.incoming.entry(channel).or_default();
        if !plugins.contains(&self.plugin_idx) {
            plugins.push(self.plugin_idx);
        }
        Ok(true)
    }

    fn unregister_incoming_channel(&mut self, channel: String) -> wasmtime::Result<()> {
        let mut reg = self.registry.lock();
        if let Some(plugins) = reg.incoming.get_mut(&channel) {
            plugins.retain(|p| *p != self.plugin_idx);
            if plugins.is_empty() {
                reg.incoming.remove(&channel);
            }
        }
        Ok(())
    }
}

impl<C: Send + 'static> wit::scheduler::Host for StoreData<C> {
    fn run_task_later(&mut self, delay_ticks: u32) -> wasmtime::Result<u32> {
        let mut sched = self.scheduler.lock();
        let id = sched.next_id.entry(self.plugin_idx).or_insert(0);
        let id = *id;
        *sched.next_id.get_mut(&self.plugin_idx).unwrap() = id + 1;
        let due = sched.tick + delay_ticks as u64;
        sched.tasks.push(Task {
            plugin: self.plugin_idx,
            id,
            due,
            period: None,
        });
        sched.next_due_tick = sched.next_due_tick.min(due);
        Ok(id)
    }

    fn run_task_timer(&mut self, delay_ticks: u32, period_ticks: u32) -> wasmtime::Result<u32> {
        let mut sched = self.scheduler.lock();
        let id = sched.next_id.entry(self.plugin_idx).or_insert(0);
        let id = *id;
        *sched.next_id.get_mut(&self.plugin_idx).unwrap() = id + 1;
        let period = period_ticks.max(1);
        // C2: stagger periodic timers across plugins when `period >= 10 && delay == period`
        // so multi-plugin fleets spread across ticks instead of colliding on `% 20 == 0` / `% 100 == 0`.
        // `plugin_idx == 0` adds 0, preserving exact tick timing for single-plugin tests.
        let stagger = if period >= 10 && delay_ticks == period {
            (self.plugin_idx as u64) % (period as u64)
        } else {
            0
        };
        let due = sched.tick + u64::from(delay_ticks.max(1)) + stagger;
        sched.tasks.push(Task {
            plugin: self.plugin_idx,
            id,
            due,
            period: Some(period),
        });
        sched.next_due_tick = sched.next_due_tick.min(due);
        Ok(id)
    }

    fn cancel_task(&mut self, task: u32) -> wasmtime::Result<()> {
        let mut sched = self.scheduler.lock();
        let before = sched.tasks.len();
        sched
            .tasks
            .retain(|t| !(t.plugin == self.plugin_idx && t.id == task));
        if sched.tasks.len() != before {
            sched.recompute_next_due();
        }
        Ok(())
    }
}

/// Load report for one `.wasm` file in `load_dir`.
#[derive(Debug)]
pub struct LoadOutcome {
    pub file: PathBuf,
    /// `Ok(plugin_name)` or `Err(load error)`. A failed load never aborts
    /// the rest of the directory.
    pub result: wasmtime::Result<String>,
}

/// Public per-plugin status snapshot (`PluginHost::plugins`).
#[derive(Debug, Clone)]
pub struct PluginInfo {
    pub name: String,
    pub file: PathBuf,
    /// `false` once a trap has disabled the plugin.
    pub enabled: bool,
    /// Successful guest calls so far.
    pub calls: u64,
    /// Traps/errors observed so far.
    pub traps: u64,
}

/// A loaded plugin instance: own store, own bindings, own limits.
struct LoadedPlugin<C: 'static> {
    store: Store<StoreData<C>>,
    bindings: bindings::Plugin,
    /// Optional `beichenmc:tick-batch@0.1.0` guest export (`None` for legacy guests).
    tick_batch: Option<tick_batch::Extension>,
    /// Optional `beichenmc:block-physics@0.1.0` guest export (`None` for legacy guests).
    block_physics: Option<block_physics::BlockPhysicsExtension>,
    damage: Option<damage::DamageExtension>,
    /// Optional `beichenmc:enchant@0.1.0` guest export (`None` for legacy guests).
    enchant: Option<enchant::EnchantExtension>,
    /// Optional `beichenmc:lunge@0.1.0` guest export (`None` for legacy guests).
    lunge: Option<lunge::LungeExtension>,
    /// Compiled component handle (cheap Arc clone) kept so a transient
    /// CPU-budget interrupt can replace the poisoned Wasmtime component
    /// instance in place while preserving the host context `C`.
    component: Component,
    /// Whether `store.call_hook(...)` has been installed (always true so host
    /// import wall time is excluded from guest CPU budgets in production too).
    call_hook_installed: bool,
    /// Optional `beichenmc:hot-restart@0.1.0` guest export (`None` for legacy guests).
    hot_restart: Option<hot_restart::HotRestartExtension>,
    name: String,
    file: PathBuf,
    /// Monotonic load generation assigned on each install/reload so replacing a plugin
    /// in the same slot with the same handler IDs still invalidates portal trust.
    load_gen: u64,
    enabled: bool,
    calls: u64,
    traps: u64,
    /// Consecutive CPU-budget epoch interrupts since the last completed call.
    consecutive_interrupts: u32,
    /// Per-plugin [`Limits`] (manifest `[limits]`); every guest call arms
    /// the store with these, not the host defaults.
    limits: Limits,
}

/// Pre-linked component (`Component` + `InstancePre`) produced in parallel via
/// [`PluginHost::prepare_components_parallel`] and consumed by
/// [`PluginHost::load_prepared_with_limits`].
pub struct PreparedComponent<C: 'static> {
    component: Component,
    pre: wasmtime::component::InstancePre<StoreData<C>>,
}

/// The plugin host. Owns one wasmtime [`Engine`], the epoch ticker thread,
/// and every loaded plugin. Calls plugins synchronously — the intent is
/// that it lives on the tick thread. The `C` factory builds one host
/// context per plugin (per-plugin state keyed by plugin name lives there).
pub struct PluginHost<C: 'static> {
    engine: Engine,
    linker: Linker<StoreData<C>>,
    limits: Limits,
    factory: Box<dyn FnMut(&str) -> C + Send>,
    /// Loaded plugin slots (`None` = unloaded tombstone, reused on next load so
    /// handler/scheduler `plugin_idx` values never shift).
    plugins: Vec<Option<LoadedPlugin<C>>>,
    /// Slots whose component instance was poisoned by a transient CPU-budget
    /// interrupt during a dispatch loop and must be freshly re-instantiated
    /// immediately once the loop exits (avoiding shifting `active_handlers`).
    pending_reinstantiations: Vec<usize>,
    /// Sorted by `(priority, plugin load order, registration order)`.
    handlers: Vec<Handler>,
    /// Enabled, unmuted handlers grouped by `(kind_index, band_index)` in dispatch order.
    active_handlers: Vec<Handler>,
    /// O(1) `[pre, mid, monitor]` slice ranges into `active_handlers`, indexed by `events::kind_index`.
    kind_bands: Vec<[std::ops::Range<usize>; 3]>,
    /// Bitmask (`1u128 << kind_index`) of kinds in `enabled_kinds` for O(1) `has_enabled_handler`.
    enabled_kind_mask: u128,
    /// Bitmask (`1u128 << kind_index`) of kinds handled by at least one enabled, unmuted
    /// plugin that does NOT export `beichenmc:tick-batch@0.1.0` (O(1) `has_unbatched_handler`).
    unbatched_kind_mask: u128,
    /// Cached `any_supports_tick_batch` flag (updated in `rebuild_enabled_kinds`).
    has_tick_batch: bool,
    /// Cached `any_supports_block_physics` flag (updated in `rebuild_enabled_kinds`).
    has_block_physics: bool,
    /// Cached `any_supports_damage_receipts` flag (updated in `rebuild_enabled_kinds`).
    has_damage_receipts: bool,
    /// Cached `any_supports_enchant_offers` flag (updated in `rebuild_enabled_kinds`).
    has_enchant_offers: bool,
    /// Cached `any_supports_lunge_cooldown` flag (updated in `rebuild_enabled_kinds`).
    has_lunge_cooldown: bool,
    /// Monotonic generation assigned to each loaded plugin instance.
    next_load_gen: u64,
    /// Enabled, unmuted `PlayerPortal` handlers as `(plugin_idx, load_gen, handler_id)`.
    portal_handlers: Vec<(usize, u64, u32)>,
    /// Monotonic counter bumped whenever the enabled `PlayerPortal` handler set changes.
    portal_handler_version: u64,
    /// Monotonic counter bumped whenever `enabled_kinds` or listener capabilities change
    /// (so `Plugins::publish_listen` skips no-ops).
    listen_version: u64,
    /// The [`EventKind`]s with at least one handler on an *enabled* plugin
    /// (rebuilt by [`Self::refresh_handlers`] and [`Self::disable`]) — the
    /// bridge's fast path skips record building when nobody listens.
    enabled_kinds: Arc<[EventKind]>,
    /// `(plugin, kind)` pairs whose handlers the guest muted with
    /// `events.set-listening`; mirrored from [`Registry::muted`].
    muted: Vec<(usize, EventKind)>,
    /// Shared flag from [`Registry::muted_dirty`] so `sync_listening` skips locking when clean.
    muted_dirty: Arc<AtomicBool>,
    /// Guest names disabled by a trap since the last
    /// [`take_disabled_plugins`](Self::take_disabled_plugins): the server
    /// restores the global state those guests owned.
    newly_disabled: Vec<String>,
    registry: Arc<Mutex<Registry>>,
    scheduler: Arc<Mutex<Scheduler>>,
    ticker_stop: Arc<AtomicBool>,
    /// True while a guest WASM call is actively executing; gates `increment_epoch`.
    in_guest: Arc<AtomicBool>,
    ticker: Option<JoinHandle<()>>,
    /// Compiled-artifact cache (`<plugins>/.compiled` on the server): when
    /// set, `component_for` deserializes a warm artifact instead of
    /// compiling. Boot's `spawn_prewarm` fills it on a dedicated thread.
    cache_dir: Option<PathBuf>,
    /// Extracted `./vanilla-data/` root (mounted strictly read-only at
    /// `/vanilla-data` inside WASI guests so plugins depending on `mc-data`
    /// load runtime tables with zero Mojang assets baked into `.wasm` files).
    vanilla_data_dir: Option<PathBuf>,
    /// [`compat_key`] of this host's engine, cached at construction.
    #[cfg(feature = "compiler")]
    compat: u64,
    /// Artifact cache hits so far (diagnostics/tests: a warm boot compiles
    /// nothing).
    cache_hits: u64,
    /// Cache misses that compiled so far.
    cache_misses: u64,
}

/// Guest wall of a finished call minus its host-import windows: the
/// caller's already-measured raw wall when it has one (the slow-call
/// sites read `elapsed()` for their warning, so re-reading it in
/// `record_entry` was a second clock read of the same window), else a
/// fresh read off `call_start`. Saturates at zero when the host windows
/// cover the whole wall.
fn guest_wall_from(
    measured_wall: Option<Duration>,
    call_start: Option<std::time::Instant>,
    host_wall: Duration,
) -> Duration {
    measured_wall
        .or_else(|| call_start.map(|t0| t0.elapsed()))
        .map_or(Duration::ZERO, |w| w.saturating_sub(host_wall))
}

impl<C: PluginCtx> PluginHost<C> {
    /// Create a host whose per-plugin contexts come from `factory`, with
    /// default [`Limits`].
    pub fn new(factory: impl FnMut(&str) -> C + Send + 'static) -> wasmtime::Result<Self> {
        Self::with_limits(factory, Limits::default())
    }

    /// Create a host with custom limits. Starts the epoch ticker thread
    /// immediately. `limits.fuel_per_call` decides whether the engine
    /// meters fuel at all (engine-wide: every plugin loaded into this host
    /// is instrumented then); plugins loaded into a host without it may
    /// not ask for fuel.
    pub fn with_limits(
        factory: impl FnMut(&str) -> C + Send + 'static,
        limits: Limits,
    ) -> wasmtime::Result<Self> {
        let metered = limits.fuel_per_call.is_some();
        let cfg = runtime_engine_config(&EngineConfigOptions::runtime(metered))?;
        let engine = Engine::new(&cfg)?;
        Self::with_prewarmed_engine(factory, limits, engine, 0, 0)
    }

    /// Create a host adopting an already-constructed runtime [`Engine`] (e.g.
    /// from [`prewarm_bundle`]) so pre-deserialized [`Component`]s link and
    /// instantiate without a second Engine or second `.cwasm` verification pass.
    pub fn with_prewarmed_engine(
        factory: impl FnMut(&str) -> C + Send + 'static,
        limits: Limits,
        engine: Engine,
        cache_hits: u64,
        cache_misses: u64,
    ) -> wasmtime::Result<Self> {
        let metered = limits.fuel_per_call.is_some();
        #[cfg(feature = "compiler")]
        let compat = compat_key_for(metered)?;
        #[cfg(not(feature = "compiler"))]
        let _ = metered;

        type S<C> = StoreData<C>;
        let mut linker = Linker::<StoreData<C>>::new(&engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker)?;
        // Host bookkeeping interfaces: registered against the store data
        // itself.
        wit::types::add_to_linker::<S<C>, HasSelf<S<C>>>(&mut linker, |d| d)?;
        wit::events::add_to_linker::<S<C>, HasSelf<S<C>>>(&mut linker, |d| d)?;
        wit::scheduler::add_to_linker::<S<C>, HasSelf<S<C>>>(&mut linker, |d| d)?;
        gui_context_wit::add_to_linker::<S<C>, HasSelf<S<C>>>(&mut linker, |d| d)?;
        fast_host_wit::add_to_linker::<S<C>, HasSelf<S<C>>>(&mut linker, |d| d)?;
        // Server-facing interfaces: registered against the context.
        arena_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        bedrock_types_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        bedrock_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        bot_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        item_meta_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        db_write_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        runtime_tuning_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        team_nametag_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        skin_mask_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        skin_mask_bypass_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        udp_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        world_nbt_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        biome_blocks_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        fluid_regions_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::server::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::commands::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::spectator::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::player::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::inventory::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::world::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::entity::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::scoreboard::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::bossbar::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::gui::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::storage::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::dialogs::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::recipes::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::log::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::clock::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::egress::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::db::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::perms::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::extras::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::meetups::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        wit::region_jobs::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;

        let ticker_stop = Arc::new(AtomicBool::new(false));
        let in_guest = Arc::new(AtomicBool::new(false));
        let ticker = {
            let engine = engine.clone();
            let stop = ticker_stop.clone();
            let active = in_guest.clone();
            let tick = limits.epoch_tick;
            std::thread::Builder::new()
                .name("beichen-plugin-epoch".into())
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(tick);
                        if active.load(Ordering::Acquire) {
                            engine.increment_epoch();
                        }
                    }
                })
                .map_err(|e| wasmtime::Error::msg(format!("spawn epoch ticker: {e}")))?
        };

        let muted_dirty = Arc::new(AtomicBool::new(false));
        let mut registry = Registry::default();
        registry.muted_dirty = Arc::clone(&muted_dirty);

        Ok(Self {
            engine,
            linker,
            limits,
            factory: Box::new(factory),
            plugins: Vec::new(),
            pending_reinstantiations: Vec::new(),
            handlers: Vec::new(),
            active_handlers: Vec::new(),
            kind_bands: vec![[0..0, 0..0, 0..0]; events::NUM_KINDS],
            enabled_kind_mask: 0,
            unbatched_kind_mask: 0,
            has_tick_batch: false,
            has_block_physics: false,
            has_damage_receipts: false,
            has_enchant_offers: false,
            has_lunge_cooldown: false,
            next_load_gen: 1,
            portal_handlers: Vec::new(),
            portal_handler_version: 1,
            listen_version: 1,
            enabled_kinds: Arc::from(Vec::new()),
            muted: Vec::new(),
            muted_dirty,
            newly_disabled: Vec::new(),
            registry: Arc::new(Mutex::new(registry)),
            scheduler: Arc::new(Mutex::new(Scheduler::default())),
            ticker_stop,
            in_guest,
            ticker: Some(ticker),
            cache_dir: None,
            vanilla_data_dir: None,
            #[cfg(feature = "compiler")]
            compat,
            cache_hits,
            cache_misses,
        })
    }

    /// Pre-link a batch of prewarmed components in parallel (`linker.instantiate_pre`)
    /// so sequential `on-enable` calls skip redundant component typechecking/linking.
    pub fn prepare_components_parallel(
        &self,
        components: HashMap<PathBuf, Component>,
    ) -> HashMap<PathBuf, wasmtime::Result<PreparedComponent<C>>> {
        if components.is_empty() {
            return HashMap::new();
        }
        std::thread::scope(|s| {
            let linker = &self.linker;
            let mut handles = Vec::with_capacity(components.len());
            for (path, component) in components {
                handles.push(s.spawn(move || {
                    let res = linker
                        .instantiate_pre(&component)
                        .map(|pre| PreparedComponent { component, pre });
                    (path, res)
                }));
            }
            let mut out = HashMap::with_capacity(handles.len());
            for h in handles {
                if let Ok((path, res)) = h.join() {
                    out.insert(path, res);
                }
            }
            out
        })
    }

    /// Load a plugin from a [`PreparedComponent`] produced by [`Self::prepare_components_parallel`],
    /// skipping file I/O, SHA-256 verification, deserialization, and linking.
    pub fn load_prepared_with_limits(
        &mut self,
        file: impl AsRef<Path>,
        prepared: PreparedComponent<C>,
        limits: Limits,
        prepare: impl FnOnce(&mut C),
    ) -> wasmtime::Result<()> {
        let file = file.as_ref();
        let name = file
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "plugin".into());
        if self.slot_of(&name).is_some() {
            return Err(wasmtime::Error::msg(format!(
                "{name}: plugin is already loaded (use reload)"
            )));
        }
        if limits.fuel_per_call.is_some() && self.limits.fuel_per_call.is_none() {
            return Err(wasmtime::Error::msg(format!(
                "{name}: manifest sets fuel_per_call but this host was built without fuel metering"
            )));
        }
        let slot_idx = self
            .plugins
            .iter()
            .position(Option::is_none)
            .unwrap_or(self.plugins.len());
        self.load_component_into_slot_inner(
            slot_idx,
            file,
            name,
            prepared.component,
            Some(prepared.pre),
            limits,
            prepare,
        )
    }

    /// Compiled-artifact cache directory (`<plugins>/.compiled` in
    /// production — set by `Plugins::load`). When set, every `load_file*`
    /// deserializes a verified `.cwasm` artifact instead of compiling; under
    /// the `compiler` feature a miss compiles once and writes the artifact
    /// back.
    pub fn set_cache_dir(&mut self, dir: Option<PathBuf>) {
        self.cache_dir = dir;
    }

    /// Runtime vanilla-data directory mounted strictly read-only into WASI
    /// guests at `/vanilla-data` (`BEICHEN_DATA_DIR=/vanilla-data`).
    pub fn set_vanilla_data_dir(&mut self, dir: Option<PathBuf>) {
        self.vanilla_data_dir = dir;
    }

    /// `(artifact loads, compiles)` since the host was built — a boot whose
    /// guests were already compiled loads all hits and no misses.
    pub fn cache_stats(&self) -> (u64, u64) {
        (self.cache_hits, self.cache_misses)
    }

    /// The `Component` for `file`:
    /// - Direct `.cwasm` paths verify SHA-256 against `<parent>/manifest.txt` and deserialize via mmap.
    /// - Raw `.wasm` paths first check for a verified sibling `<stem>.cwasm` (or `<cache_dir>/<stem>.cwasm`).
    /// - Under `#[cfg(feature = "compiler")]`, falls back to the content-hashed `.compiled` cache or JIT compile.
    /// - Under `#[cfg(not(feature = "compiler"))]`, returns an actionable error pointing at `beichen-plugin-compile`.
    fn component_for(&mut self, file: &Path, name: &str) -> wasmtime::Result<Component> {
        if file.extension().is_some_and(|x| x == "cwasm") {
            let component = deserialize_verified_cwasm(&self.engine, file, name)?;
            self.cache_hits += 1;
            return Ok(component);
        }

        // Check for a precompiled `<stem>.cwasm` sibling next to `file` (production AOT layout).
        let sibling_cwasm = file.with_extension("cwasm");
        if sibling_cwasm.is_file() {
            match deserialize_verified_cwasm(&self.engine, &sibling_cwasm, name) {
                Ok(component) => {
                    self.cache_hits += 1;
                    return Ok(component);
                }
                Err(e) => {
                    #[cfg(not(feature = "compiler"))]
                    return Err(e);
                    #[cfg(feature = "compiler")]
                    tracing::warn!(
                        plugin = %name,
                        artifact = %sibling_cwasm.display(),
                        "precompiled sibling artifact unusable ({e:#}); falling back to compiler"
                    );
                }
            }
        }

        // Check `<cache_dir>/<stem>.cwasm` if `beichen-plugin-compile` targeted the cache dir.
        if let Some(dir) = self.cache_dir.as_ref() {
            let precompiled = dir.join(format!("{name}.cwasm"));
            if precompiled.is_file() {
                match deserialize_verified_cwasm(&self.engine, &precompiled, name) {
                    Ok(component) => {
                        self.cache_hits += 1;
                        return Ok(component);
                    }
                    Err(e) => {
                        #[cfg(not(feature = "compiler"))]
                        return Err(e);
                        #[cfg(feature = "compiler")]
                        tracing::warn!(
                            plugin = %name,
                            artifact = %precompiled.display(),
                            "precompiled cache artifact unusable ({e:#}); falling back to compiler"
                        );
                    }
                }
            }
        }

        #[cfg(feature = "compiler")]
        {
            let metered = self.limits.fuel_per_call.is_some();
            let Some(dir) = self.cache_dir.clone() else {
                let bytes = std::fs::read(file)?;
                let compile_cfg = compiler_engine_config(&EngineConfigOptions::runtime(metered))?;
                let compile_engine = Engine::new(&compile_cfg)?;
                let compiled = compile_engine.precompile_component(&bytes)?;
                drop(compile_engine);
                // SAFETY: `compiled` was just produced by a matching Wasmtime compiler engine.
                let component = unsafe { Component::deserialize(&self.engine, &compiled) }?;
                drop(compiled);
                release_free_heap();
                return Ok(component);
            };
            let bytes = std::fs::read(file)?;
            let artifact = artifact_path(&dir, name, &bytes, self.compat);
            if artifact.is_file() {
                match deserialize_verified_cwasm(&self.engine, &artifact, name) {
                    Ok(component) => {
                        self.cache_hits += 1;
                        return Ok(component);
                    }
                    Err(e) => {
                        tracing::warn!(
                            plugin = %name,
                            artifact = %artifact.display(),
                            "plugin cache artifact unusable ({e:#}); recompiling"
                        );
                    }
                }
            }
            self.cache_misses += 1;
            let compile_cfg = compiler_engine_config(&EngineConfigOptions::runtime(metered))?;
            let compile_engine = Engine::new(&compile_cfg)?;
            let compiled = compile_engine.precompile_component(&bytes)?;
            drop(compile_engine);
            let stored = write_artifact(&artifact, &compiled)
                .and_then(|()| record_manifest_artifact(&dir, &artifact, &compiled).map(|_| ()));
            let component = match stored {
                Ok(()) => {
                    gc_artifacts(&dir, name, &artifact);
                    // Prefer deserializing from the verified `.cwasm` file so Linux gets
                    // file-backed `RssFile` + `memory_init_cow` even on a cold boot.
                    match deserialize_verified_cwasm(&self.engine, &artifact, name) {
                        Ok(c) => c,
                        Err(_) => {
                            // SAFETY: `compiled` was just produced by a matching compiler engine.
                            unsafe { Component::deserialize(&self.engine, &compiled) }?
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        plugin = %name,
                        artifact = %artifact.display(),
                        "plugin cache write failed: {e}"
                    );
                    // SAFETY: `compiled` was just produced by a matching compiler engine.
                    unsafe { Component::deserialize(&self.engine, &compiled) }?
                }
            };
            drop(compiled);
            release_free_heap();
            Ok(component)
        }

        #[cfg(not(feature = "compiler"))]
        {
            Err(wasmtime::Error::msg(format!(
                "{name}: cannot load raw WebAssembly file '{}' because this binary was built without Cranelift JIT (`compiler` feature disabled) and no verified `{name}.cwasm` matching `{MANIFEST_FILE}` was found; precompile with `beichen-plugin-compile --out-dir <plugins-dir> {}`",
                file.display(),
                file.display(),
            )))
        }
    }

    /// Load every plugin component in `dir` (`*.cwasm` preferred over `*.wasm`
    /// when both exist for the same stem; non-recursive, sorted by file stem).
    /// Individual failures are reported per file and never abort the batch.
    pub fn load_dir(&mut self, dir: impl AsRef<Path>) -> Vec<LoadOutcome> {
        let files = match collect_plugin_files(dir.as_ref()) {
            Ok(files) => files,
            Err(e) => {
                tracing::warn!(dir = %dir.as_ref().display(), "plugin dir unreadable: {e}");
                return Vec::new();
            }
        };
        files
            .into_iter()
            .map(|file| LoadOutcome {
                result: self.load_file(&file).map(|()| {
                    file.file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default()
                }),
                file,
            })
            .collect()
    }

    /// Load one plugin component from `file` with the host's default
    /// [`Limits`].
    pub fn load_file(&mut self, file: impl AsRef<Path>) -> wasmtime::Result<()> {
        let limits = self.limits.clone();
        self.load_file_with_limits(file, limits, |_| {})
    }

    /// Pre-validate fuel compatibility and deserialize/compile the component for
    /// `file` before mutating any live plugin state.
    fn prevalidate_file(&mut self, file: &Path, name: &str, limits: &Limits) -> wasmtime::Result<Component> {
        // A fuel bound needs a metered engine: the instrumentation is
        // compiled at engine level, so it cannot be granted per plugin later.
        // Fail closed rather than run the plugin with no CPU bound.
        if limits.fuel_per_call.is_some() && self.limits.fuel_per_call.is_none() {
            return Err(wasmtime::Error::msg(format!(
                "{name}: manifest sets fuel_per_call but this host was built without fuel metering"
            )));
        }
        self.component_for(file, name)
            .map_err(|e| wasmtime::Error::msg(format!("{name}: not a valid component ({e:#})")))
    }

    /// Load one plugin component from `file` with per-plugin limits (from
    /// the manifest `[limits]` table). The plugin name is the file stem.
    /// Runs instantiation + `on-enable` under `load_budget`; on any error
    /// the plugin is dropped entirely (not merely disabled).
    ///
    /// `prepare` runs on the fresh context immediately before `on-enable`
    /// — the server uses it to install the guest-call window pointer for
    /// that one synchronous call (nothing long-lived captures it).
    pub fn load_file_with_limits(
        &mut self,
        file: impl AsRef<Path>,
        limits: Limits,
        prepare: impl FnOnce(&mut C),
    ) -> wasmtime::Result<()> {
        let file = file.as_ref();
        let name = file
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "plugin".into());
        if self.slot_of(&name).is_some() {
            return Err(wasmtime::Error::msg(format!(
                "{name}: plugin is already loaded (use reload)"
            )));
        }
        let component = self.prevalidate_file(file, &name, &limits)?;
        let slot_idx = self
            .plugins
            .iter()
            .position(Option::is_none)
            .unwrap_or(self.plugins.len());
        self.load_component_into_slot(slot_idx, file, name, component, limits, prepare)
    }

    /// Hot-reload an already-loaded plugin `name` from `file`.
    ///
    /// Pre-validates `file` (SHA-256 manifest + Wasmtime deserialization + fuel
    /// compatibility) **before** disabling or dropping the running instance, so a
    /// bad artifact leaves the live plugin untouched.
    pub fn reload_file_with_limits(
        &mut self,
        name: &str,
        file: impl AsRef<Path>,
        limits: Limits,
        before_disable: impl FnOnce(&mut C),
        on_cleanup: impl FnOnce(&mut C),
        prepare: impl FnOnce(&mut C),
    ) -> wasmtime::Result<()> {
        let file = file.as_ref();
        let Some(slot_idx) = self.slot_of(name) else {
            return Err(wasmtime::Error::msg(format!("{name}: plugin is not loaded")));
        };
        let canonical_name = self.plugins[slot_idx]
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| name.to_string());
        // Pre-validate before tearing down the live instance.
        let component = self.prevalidate_file(file, &canonical_name, &limits)?;
        // Cleanly disable and drop the old Store (releases linear memory + UDP sockets).
        self.unload_slot(slot_idx, before_disable, on_cleanup);
        self.load_component_into_slot(slot_idx, file, canonical_name, component, limits, prepare)
    }

    /// Unload a loaded plugin by `name`, invoking `on-disable`, dropping its
    /// Wasmtime `Store` (freeing linear memory), and purging all registered
    /// handlers, channels, mutes, and scheduled tasks.
    pub fn unload_with(
        &mut self,
        name: &str,
        before_disable: impl FnOnce(&mut C),
        on_cleanup: impl FnOnce(&mut C),
    ) -> wasmtime::Result<()> {
        let Some(slot_idx) = self.slot_of(name) else {
            return Err(wasmtime::Error::msg(format!("{name}: plugin is not loaded")));
        };
        self.unload_slot(slot_idx, before_disable, on_cleanup);
        Ok(())
    }

    /// Unload a loaded plugin by `name` with no extra host callbacks.
    pub fn unload(&mut self, name: &str) -> wasmtime::Result<()> {
        self.unload_with(name, |_| {}, |_| {})
    }

    /// Whether a plugin matching `name` (case-insensitive) is currently loaded.
    pub fn is_loaded(&self, name: &str) -> bool {
        self.slot_of(name).is_some()
    }

    /// Canonical loaded plugin name matching `name` (case-insensitive), if loaded.
    pub fn canonical_name(&self, name: &str) -> Option<String> {
        let idx = self.slot_of(name)?;
        self.plugins[idx].as_ref().map(|p| p.name.clone())
    }

    fn slot_of(&self, name: &str) -> Option<usize> {
        self.plugins
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|p| p.name.eq_ignore_ascii_case(name)))
    }

    fn unload_slot(
        &mut self,
        slot_idx: usize,
        before_disable: impl FnOnce(&mut C),
        on_cleanup: impl FnOnce(&mut C),
    ) {
        if let Some(mut p) = self.plugins[slot_idx].take() {
            let name = p.name.clone();
            if p.enabled {
                let metered = self.limits.fuel_per_call.is_some();
                before_disable(&mut p.store.data_mut().ctx);
                Self::arm(&p.limits, metered, &mut p.store, p.limits.call_budget);
                let res = {
                    let _guest = GuestGuard::enter(&self.in_guest);
                    p.bindings.call_on_disable(&mut p.store)
                };
                p.store.data_mut().drain_stdio();
                if let Err(e) = res {
                    tracing::warn!(plugin = %name, "wasm plugin on-disable trapped during unload: {e:#}");
                }
            }
            on_cleanup(&mut p.store.data_mut().ctx);
            drop(p);
            tracing::info!(plugin = %name, "wasm plugin unloaded");
        }
        self.rollback_registrations(slot_idx);
        self.refresh_handlers();
    }

    /// Install the host-window accounting `call_hook` on `store`.
    ///
    /// Always attached so EVERY host import's wall time is subtracted from
    /// `guest_cpu` and `guest_wall` even when `/profiler` is off; profiler
    /// stats recording stays gated on `stats::profiling()` (plus >= 20 ms
    /// stall windows for slow-tick attribution).
    fn install_call_hook(store: &mut Store<StoreData<C>>) {
        store.call_hook(
            move |mut store: wasmtime::StoreContextMut<'_, StoreData<C>>,
                  hook: wasmtime::CallHook| {
                if hook.entering_host() {
                    let d = store.data_mut();
                    if d.host_depth == 0 {
                        d.host_started = Some(std::time::Instant::now());
                    }
                    d.host_depth += 1;
                } else if hook.exiting_host() {
                    let d = store.data_mut();
                    if d.host_depth > 0 {
                        d.host_depth -= 1;
                        if d.host_depth == 0 {
                            if let Some(t) = d.host_started.take() {
                                let elapsed = t.elapsed();
                                d.host_wall = d.host_wall.saturating_add(elapsed);
                                if stats::profiling() || elapsed >= Duration::from_millis(20) {
                                    stats::record_host_window(elapsed);
                                }
                            }
                        }
                    }
                }
                Ok(())
            },
        );
    }

    fn load_component_into_slot(
        &mut self,
        plugin_idx: usize,
        file: &Path,
        name: String,
        component: Component,
        limits: Limits,
        prepare: impl FnOnce(&mut C),
    ) -> wasmtime::Result<()> {
        self.load_component_into_slot_inner(plugin_idx, file, name, component, None, limits, prepare)
    }

    #[allow(clippy::too_many_arguments)]
    fn load_component_into_slot_inner(
        &mut self,
        plugin_idx: usize,
        file: &Path,
        name: String,
        component: Component,
        pre: Option<wasmtime::component::InstancePre<StoreData<C>>>,
        limits: Limits,
        prepare: impl FnOnce(&mut C),
    ) -> wasmtime::Result<()> {
        self.load_component_into_slot_with_ctx(
            plugin_idx,
            file,
            name,
            component,
            pre,
            limits,
            None,
            0,
            0,
            0,
            prepare,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn load_component_into_slot_with_ctx(
        &mut self,
        plugin_idx: usize,
        file: &Path,
        name: String,
        component: Component,
        pre: Option<wasmtime::component::InstancePre<StoreData<C>>>,
        limits: Limits,
        existing_ctx: Option<C>,
        prev_calls: u64,
        prev_traps: u64,
        consecutive_interrupts: u32,
        prepare: impl FnOnce(&mut C),
    ) -> wasmtime::Result<()> {
        // Publish this component's compiled image so the sampling profiler
        // can attribute a sampled JIT PC to *this* plugin (the perf map is
        // engine-global and names functions, not plugins). Linux-only in the
        // profiler crate; the call is a no-op everywhere else.
        let range = component.image_range();
        beichen_profiler::register_code_range(
            range.start as usize,
            range.end as usize,
            &format!("plugin:{name}"),
        );

        let stdout_pipe = CappedOutputPipe::new(limits.stdio_bytes);
        let stderr_pipe = CappedOutputPipe::new(limits.stdio_bytes);
        let mut wasi_builder = WasiCtx::builder();
        wasi_builder
            .stdout(stdout_pipe.clone())
            .stderr(stderr_pipe.clone());
        if let Some(dir) = self.vanilla_data_dir.as_ref() {
            let ro = wasmtime_wasi::FsPerms::ReadOnly;
            if dir.join("data/blocks.json").is_file() {
                if wasi_builder.preopened_dir(dir, "/vanilla-data", ro).is_ok() {
                    wasi_builder.env("BEICHEN_DATA_DIR", "/vanilla-data");
                }
            } else if dir.join("crates/data/assets/blocks.json").is_file() {
                let mut mounted = false;
                for (host_rel, guest_path) in [
                    ("crates/data/assets", "/vanilla-data/data"),
                    ("crates/loot/assets", "/vanilla-data/loot"),
                    ("crates/beichen-menu/assets", "/vanilla-data/menu"),
                    ("crates/beichen-world/assets", "/vanilla-data/world"),
                    ("crates/advancements/assets", "/vanilla-data/advancements"),
                    ("crates/beichen-player/assets", "/vanilla-data/player"),
                ] {
                    let host_sub = dir.join(host_rel);
                    if host_sub.is_dir()
                        && wasi_builder.preopened_dir(&host_sub, guest_path, ro).is_ok()
                    {
                        mounted = true;
                    }
                }
                if mounted {
                    wasi_builder.env("BEICHEN_DATA_DIR", "/vanilla-data/data");
                }
            }
        }
        let wasi = wasi_builder.build();

        let store_limits = StoreLimitsBuilder::new()
            .memory_size(limits.memory_bytes)
            .table_elements(20_000)
            .instances(4)
            .tables(4)
            .memories(2)
            .build();

        let ctx = match existing_ctx {
            Some(c) => c,
            None => (self.factory)(&name),
        };
        let data = StoreData {
            ctx,
            plugin: name.clone(),
            plugin_idx,
            gui_event_instance: None,
            wasi,
            table: ResourceTable::new(),
            limits: store_limits,
            stdout_pipe,
            stderr_pipe,
            registry: Arc::clone(&self.registry),
            scheduler: Arc::clone(&self.scheduler),
            call_cpu_start: None,
            call_start: None,
            last_epoch_check: None,
            budget: Duration::ZERO,
            host_wall: Duration::ZERO,
            host_depth: 0,
            host_started: None,
        };
        let mut store = Store::new(&self.engine, data);
        store.limiter(|d| &mut d.limits);
        // Always attach `store.call_hook` so ALL host imports are excluded from
        // guest CPU/wall call budgets in production (even when `/profiler` is off).
        Self::install_call_hook(&mut store);
        let call_hook_installed = true;
        store.epoch_deadline_callback(move |mut store: wasmtime::StoreContextMut<'_, StoreData<C>>| {
            let d = store.data_mut();
            let now = std::time::Instant::now();
            let cpu_now = thread_cpu_now();
            // Drain (without adding) `PENDING_HOST_WALL`: `call_hook` is always
            // installed on every store and already measures all outermost host
            // import windows, so adding it here would double-count exempt imports.
            let _ = stats::take_pending_host_wall();
            d.last_epoch_check = Some((now, cpu_now));
            let guest_wall = match d.call_start {
                Some(t0) => now.saturating_duration_since(t0).saturating_sub(d.host_wall),
                None => {
                    d.call_start = Some(now);
                    Duration::ZERO
                }
            };
            let cap = d.budget.saturating_mul(WALL_SAFETY_FACTOR);
            let guest_cpu = match d.call_cpu_start {
                Some((cpu_start, host_at_start)) => cpu_now
                    .saturating_sub(cpu_start)
                    .saturating_sub(d.host_wall.saturating_sub(host_at_start)),
                None => {
                    // Single thread: guest_cpu <= guest_wall. Latch thread CPU on the first
                    // epoch tick so spinning guests measure exact CPU from here while short calls
                    // avoid the CLOCK_THREAD_CPUTIME_ID syscall completely.
                    d.call_cpu_start = Some((cpu_now, d.host_wall));
                    Duration::ZERO
                }
            };
            if guest_cpu >= d.budget || guest_wall >= cap {
                tracing::warn!(
                    plugin = %d.plugin,
                    guest_cpu_ms = guest_cpu.as_millis() as u64,
                    guest_wall_ms = guest_wall.as_millis() as u64,
                    host_wall_ms = d.host_wall.as_millis() as u64,
                    budget_ms = d.budget.as_millis() as u64,
                    wall_cap_hit = guest_wall >= cap,
                    "guest call budget spent: trapping (guest CPU time; wall time is a safety cap)"
                );
                Ok(wasmtime::UpdateDeadline::Interrupt)
            } else {
                // Check again at the next epoch tick: the guest's remaining time is re-read there.
                Ok(wasmtime::UpdateDeadline::Continue(1))
            }
        });
        let metered = self.limits.fuel_per_call.is_some();
        Self::arm(&limits, metered, &mut store, limits.load_budget);

        let component_handle = component.clone();
        let instance = match {
            let _guest = GuestGuard::enter(&self.in_guest);
            match pre {
                Some(pre) => pre.instantiate(&mut store),
                None => self.linker.instantiate(&mut store, &component),
            }
        } {
            Ok(inst) => inst,
            Err(e) => {
                self.rollback_registrations(plugin_idx);
                return Err(wasmtime::Error::msg(format!(
                    "{name}: instantiate failed: {e:#}"
                )));
            }
        };
        let bindings = match bindings::Plugin::new(&mut store, &instance) {
            Ok(b) => b,
            Err(e) => {
                self.rollback_registrations(plugin_idx);
                return Err(wasmtime::Error::msg(format!(
                    "{name}: instantiate failed: {e:#}"
                )));
            }
        };
        // Never silently load a guest relying on committed damage with a broken
        // receipt signature; legacy components have no such export.
        const DAMAGE_IFACE: &str = "beichenmc:damage/damage@0.1.0";
        let damage = if instance.get_export_index(&mut store, None, DAMAGE_IFACE).is_some() {
            Some(damage::DamageExtension::new(&mut store, &instance)?)
        } else {
            None
        };
        const ENCHANT_IFACE: &str = "beichenmc:enchant/enchant@0.1.0";
        let enchant = if instance
            .get_export_index(&mut store, None, ENCHANT_IFACE)
            .is_some()
        {
            Some(enchant::EnchantExtension::new(&mut store, &instance)?)
        } else {
            None
        };
        const LUNGE_IFACE: &str = "beichenmc:lunge/lunge@0.1.0";
        let lunge = if instance
            .get_export_index(&mut store, None, LUNGE_IFACE)
            .is_some()
        {
            Some(lunge::LungeExtension::new(&mut store, &instance)?)
        } else {
            None
        };
        let tick_batch = probe_tick_batch_extension(&mut store, &instance, &name);
        let block_physics = probe_block_physics_extension(&mut store, &instance, &name);
        let hot_restart = probe_hot_restart_extension(&mut store, &instance, &name);
        store.data_mut().drain_stdio();

        // `on-enable` is the handler-registration window. Re-arm the load
        // budget: instantiation (the component's start function) and
        // `on-enable` each get their own guest-CPU window, so an
        // instantiation that burns budget does not strangle enable.
        Self::arm(&limits, metered, &mut store, limits.load_budget);
        prepare(&mut store.data_mut().ctx);
        {
            let mut reg = self.registry.lock();
            reg.in_enable = true;
            reg.enabling = Some(plugin_idx);
        }
        let enable_res = {
            let _guest = GuestGuard::enter(&self.in_guest);
            bindings.call_on_enable(&mut store)
        };
        {
            let mut reg = self.registry.lock();
            reg.in_enable = false;
            reg.enabling = None;
        }
        if let Err(e) = enable_res {
            // The plugin never joins `self.plugins` — drop every handler
            // and task its `on-enable` registered, or the next plugin to
            // load would inherit them under this (reused) index.
            self.rollback_registrations(plugin_idx);
            return Err(wasmtime::Error::msg(format!(
                "{name}: on-enable trapped: {e:#}"
            )));
        }
        store.data_mut().drain_stdio();

        tracing::info!(
            plugin = %name,
            file = %file.display(),
            tick_batch = tick_batch.is_some(),
            block_physics = block_physics.is_some(),
            enchant = enchant.is_some(),
            lunge = lunge.is_some(),
            hot_restart = hot_restart.is_some(),
            "wasm plugin loaded"
        );
        let load_gen = self.next_load_gen;
        self.next_load_gen = self.next_load_gen.wrapping_add(1);
        let loaded = LoadedPlugin {
            store,
            bindings,
            tick_batch,
            block_physics,
            damage,
            enchant,
            lunge,
            component: component_handle,
            call_hook_installed,
            hot_restart,
            name,
            file: file.to_path_buf(),
            load_gen,
            enabled: true,
            calls: prev_calls,
            traps: prev_traps,
            consecutive_interrupts,
            limits,
        };
        if plugin_idx < self.plugins.len() {
            self.plugins[plugin_idx] = Some(loaded);
        } else {
            self.plugins.push(Some(loaded));
        }
        // After installing into the slot: the new plugin's own handlers must count.
        self.refresh_handlers();
        Ok(())
    }

    /// Re-sort the handler table by `(priority, plugin load order,
    /// registration order)` after a registration batch.
    fn refresh_handlers(&mut self) {
        {
            let reg = self.registry.lock();
            self.handlers = reg.handlers.clone();
            self.muted = reg.muted.clone();
            self.muted_dirty.store(false, Ordering::Release);
        }
        sort_handlers(&mut self.handlers);
        self.rebuild_enabled_kinds(true);
    }

    /// Toggle a single registered handler's listening flag on `plugin`.
    pub fn set_handler_listening(&mut self, plugin: &str, handler_id: u32, listening: bool) {
        let Some(plugin_idx) = self.slot_of(plugin) else {
            return;
        };
        let mut changed = false;
        {
            let mut reg = self.registry.lock();
            for h in &mut reg.handlers {
                if h.plugin == plugin_idx && h.id == handler_id && h.listening != listening {
                    h.listening = listening;
                    changed = true;
                }
            }
        }
        if changed {
            for h in &mut self.handlers {
                if h.plugin == plugin_idx && h.id == handler_id {
                    h.listening = listening;
                }
            }
            self.rebuild_enabled_kinds(true);
        }
    }

    /// Recompute [`Self::enabled_kinds`] (and optionally the `(kind, band)`
    /// dispatch index), plus cached `has_tick_batch`, `has_block_physics`, and
    /// `unbatched_kind_mask` from the handler table and the plugins' enabled flags.
    /// `rebuild_index` is `false` on trap-disable inside an active dispatch
    /// loop so in-flight slice indices remain valid (`!enabled` skips trapped
    /// plugins inline).
    fn rebuild_enabled_kinds(&mut self, rebuild_index: bool) {
        let has_muted = !self.muted.is_empty();
        let mut snap = ListenSnapshot {
            enabled_kinds: &mut self.enabled_kinds,
            enabled_kind_mask: &mut self.enabled_kind_mask,
            unbatched_kind_mask: &mut self.unbatched_kind_mask,
            has_tick_batch: &mut self.has_tick_batch,
            has_block_physics: &mut self.has_block_physics,
            has_damage_receipts: &mut self.has_damage_receipts,
            has_enchant_offers: &mut self.has_enchant_offers,
            has_lunge_cooldown: &mut self.has_lunge_cooldown,
            portal_handlers: &mut self.portal_handlers,
            portal_handler_version: &mut self.portal_handler_version,
            listen_version: &mut self.listen_version,
        };
        let counts = recompute_listen_snapshot(
            &mut snap,
            &self.handlers,
            &self.muted,
            self.plugins.len(),
            |idx| {
                self.plugins.get(idx).and_then(Option::as_ref).map(|p| {
                    PluginListenMeta {
                        enabled: p.enabled,
                        load_gen: p.load_gen,
                        has_tick_batch: p.tick_batch.is_some(),
                        has_block_physics: p.block_physics.is_some(),
                        has_damage_receipts: p.damage.is_some(),
                        has_enchant_offers: p.enchant.is_some(),
                        has_lunge_cooldown: p.lunge.is_some(),
                    }
                })
            },
            rebuild_index,
        );

        if rebuild_index {
            let mut offset = 0usize;
            let mut write_pos = [[0usize; 3]; events::NUM_KINDS];
            if self.kind_bands.len() != events::NUM_KINDS {
                self.kind_bands.resize(events::NUM_KINDS, [0..0, 0..0, 0..0]);
            }
            for ki in 0..events::NUM_KINDS {
                for bi in 0..3 {
                    let c = counts[ki][bi];
                    self.kind_bands[ki][bi] = offset..offset + c;
                    write_pos[ki][bi] = offset;
                    offset += c;
                }
            }
            self.active_handlers.clear();
            if offset > 0 {
                let dummy = self.handlers[0];
                self.active_handlers.resize(offset, dummy);
                for &h in &self.handlers {
                    if !h.listening {
                        continue;
                    }
                    if !self.plugins.get(h.plugin).and_then(Option::as_ref).is_some_and(|p| p.enabled) {
                        continue;
                    }
                    if has_muted && self.muted.contains(&(h.plugin, h.kind)) {
                        continue;
                    }
                    let ki = events::kind_index(h.kind);
                    let bi = events::band_index(h.priority);
                    let pos = write_pos[ki][bi];
                    self.active_handlers[pos] = h;
                    write_pos[ki][bi] = pos + 1;
                }
            }
        }
    }

    /// Whether any enabled plugin registered a handler for `kind`.
    #[inline]
    pub fn has_enabled_handler(&self, kind: EventKind) -> bool {
        (self.enabled_kind_mask & (1u128 << events::kind_index(kind))) != 0
    }

    /// Monotonic version bumped whenever `listened_kinds()` or listener capabilities change.
    #[inline]
    pub fn listen_version(&self) -> u64 {
        self.listen_version
    }

    /// Monotonic version bumped whenever the set of enabled `PlayerPortal` handlers changes.
    #[inline]
    pub fn portal_handler_version(&self) -> u64 {
        self.portal_handler_version
    }

    /// The kinds an enabled, unmuted handler listens to, as of the last sync (`refresh_handlers`, `run_tasks`). This is
    /// the set dispatch reaches; the bridge derives the server's listen mask from it, so a kind whose handlers are all
    /// muted costs no per-tick work.
    pub fn listened_kinds(&self) -> &[EventKind] {
        &self.enabled_kinds
    }

    /// [`Self::listened_kinds`] as a shared handle: a guest call window keeps the set it opened under without copying it.
    pub fn listened_kinds_shared(&self) -> Arc<[EventKind]> {
        Arc::clone(&self.enabled_kinds)
    }

    /// Whether any enabled plugin registered `channel` (`events.register-incoming-channel`). The bridge asks
    /// this before it builds a `plugin-message` record, so a payload nobody registered costs one lookup.
    pub fn channel_listened(&self, channel: &str) -> bool {
        self.registry.lock().incoming.contains_key(channel)
    }

    /// Re-read the guest's `set-listening` / `fast-host.set-handler-listening`
    /// mutes from the registry and rebuild [`Self::enabled_kinds`].
    #[inline]
    fn sync_listening(&mut self) {
        if !self.muted_dirty.load(Ordering::Acquire) {
            return;
        }
        if !self.muted_dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        {
            let reg = self.registry.lock();
            self.muted = reg.muted.clone();
            for h in &mut self.handlers {
                if let Some(src) = reg
                    .handlers
                    .iter()
                    .find(|r| r.plugin == h.plugin && r.id == h.id)
                {
                    h.listening = src.listening;
                }
            }
        }
        self.rebuild_enabled_kinds(true);
    }

    /// Fuel + epoch deadline before a guest call. Static so callers holding
    /// `&mut self.plugins[i]` only borrow `self.limits` immutably.
    ///
    /// C1: when `!stats::profiling()` and `budget > 2ms`, both `call_cpu_start`
    /// and `call_start` stay `None` and latch lazily inside `epoch_deadline_callback`
    /// on the first epoch tick, so normal sub-5 ms calls pay zero `clock_gettime` syscalls.
    fn arm(limits: &Limits, metered: bool, store: &mut Store<StoreData<C>>, budget: Duration) {
        if metered {
            // Unbounded (`u64::MAX`) for a plugin without its own bound on a metered engine.
            let _ = store.set_fuel(limits.fuel_per_call.unwrap_or(u64::MAX));
        }
        // Adaptive initial deadline: short healthy guest calls finish well before
        // 2 epoch ticks (5–10 ms at the default 5 ms tick), avoiding spurious
        // epoch callbacks and `CLOCK_THREAD_CPUTIME_ID` syscalls while spinning
        // guests still enter the callback promptly and trap on CPU budget.
        let initial_deadline = if budget >= Duration::from_millis(10)
            && limits.epoch_tick <= Duration::from_millis(5)
        {
            2
        } else {
            1
        };
        store.set_epoch_deadline(initial_deadline);
        stats::clear_host_name();
        stats::clear_pending_host_wall();
        // Latch both wall and thread CPU baselines eagerly before entering the
        // guest call so guest CPU attribution never misses work before the
        // first epoch tick (and host-import windows subtract cleanly from zero).
        let d = store.data_mut();
        d.call_cpu_start = Some((thread_cpu_now(), Duration::ZERO));
        d.call_start = Some(std::time::Instant::now());
        d.last_epoch_check = None;
        d.budget = budget;
        d.host_wall = Duration::ZERO;
        d.host_depth = 0;
        d.host_started = None;
    }

    /// Dispatch semantics (`docs/plugin-api.md` § "Dispatch semantics"):
    /// 1. `lowest` + `low` handlers;
    /// 2. `inner`: the compiled mode's hook, applied at the NORMAL slot —
    ///    whatever it writes to the record (including `cancelled`) sticks;
    /// 3. `normal`, `high`, `highest` handlers;
    /// 4. `monitor` handlers, whose returned records are discarded.
    ///
    /// Handlers registered with `ignore-cancelled` are skipped while the
    /// in-flight event is cancelled. A non-monitor handler's returned
    /// record is merged back with [`merge_mutable`]. Returns the final
    /// event.
    pub fn dispatch(&mut self, event: Event, inner: impl FnOnce(&mut Event)) -> Event {
        self.dispatch_with_gui(event, None, inner)
    }

    /// Hybrid `tick-batch` dispatch: deliver `event` synchronously ONLY to
    /// legacy plugins that do NOT export `beichenmc:tick-batch@0.1.0`, while
    /// opting-in `tick-batch` plugins receive `PlayerMove` / `ClientTickEnd`
    /// once per tick via [`Self::dispatch_tick_batch`].
    pub fn dispatch_unbatched_only(
        &mut self,
        mut event: Event,
        inner: impl FnOnce(&mut Event),
    ) -> Event {
        let kind = kind_of(&event);
        let ki = events::kind_index(kind);
        self.dispatch_phase(kind, ki, 0, &mut event, None, true, true);
        inner(&mut event);
        self.dispatch_phase(kind, ki, 1, &mut event, None, true, true);
        self.dispatch_phase(kind, ki, 2, &mut event, None, false, true);
        self.sync_listening();
        event
    }

    /// As `dispatch`, but project GUI metadata for each receiving guest.
    pub fn dispatch_with_gui(
        &mut self,
        mut event: Event,
        owner: Option<&GuiOwner>,
        inner: impl FnOnce(&mut Event),
    ) -> Event {
        let kind = kind_of(&event);
        let ki = events::kind_index(kind);
        self.dispatch_phase(kind, ki, 0, &mut event, owner, true, false);
        inner(&mut event);
        self.dispatch_phase(kind, ki, 1, &mut event, owner, true, false);
        self.dispatch_phase(kind, ki, 2, &mut event, owner, false, false);
        self.sync_listening();
        event
    }

    /// Run one priority band of the handler table for `kind`. `band` selects
    /// `[pre, mid, monitor]`; `merge` is false for `monitor` (returns discarded);
    /// `unbatched_only` skips plugins exporting `beichenmc:tick-batch@0.1.0`.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_phase(
        &mut self,
        kind: EventKind,
        kind_idx: usize,
        band: usize,
        event: &mut Event,
        owner: Option<&GuiOwner>,
        merge: bool,
        unbatched_only: bool,
    ) {
        let range = self.kind_bands[kind_idx][band].clone();
        if range.is_empty() {
            return;
        }
        let metered = self.limits.fuel_per_call.is_some();
        for hi in range {
            let h = self.active_handlers[hi];
            if !h.listening {
                continue;
            }
            let Some(p_ref) = self.plugins.get(h.plugin).and_then(Option::as_ref) else {
                continue;
            };
            if !p_ref.enabled {
                continue;
            }
            if unbatched_only && p_ref.tick_batch.is_some() {
                continue;
            }
            if kind == EventKind::PluginMessage && !plugin_takes_channel(&self.registry, h.plugin, event) {
                continue;
            }
            if h.ignore_cancelled && is_cancelled(event) {
                continue;
            }
            let Some(p) = self.plugins[h.plugin].as_mut() else {
                continue;
            };
            let instance = owner.filter(|owner| owner.plugin.as_ref() == p.name.as_str()).map(|owner| owner.instance);
            // An applied event is the owner's authoritative free-grid snapshot;
            // a foreign guest must not receive it (even as an empty grid).
            if instance.is_none() && kind == EventKind::GuiClickApplied {
                continue;
            }
            let hidden = if owner.is_some() && instance.is_none() {
                match event {
                    Event::GuiClick(e) => Some((
                        std::mem::replace(&mut e.kind, wit::events::GuiKind::Other),
                        std::mem::take(&mut e.items),
                    )),
                    Event::MenuClose(e) => Some((
                        std::mem::replace(&mut e.kind, wit::events::GuiKind::Other),
                        std::mem::take(&mut e.items),
                    )),
                    _ => None,
                }
            } else {
                None
            };
            if instance.is_some() {
                p.store.data_mut().gui_event_instance = instance;
            }
            Self::arm(&p.limits, metered, &mut p.store, p.limits.call_budget);
            let res = {
                let _guest = GuestGuard::enter(&self.in_guest);
                p.bindings.call_on_event(&mut p.store, h.id, event)
            };
            if instance.is_some() {
                p.store.data_mut().gui_event_instance = None;
            }
            if let Some((kind, items)) = hidden {
                match event {
                    Event::GuiClick(e) => {
                        e.kind = kind;
                        e.items = items;
                    }
                    Event::MenuClose(e) => {
                        e.kind = kind;
                        e.items = items;
                    }
                    _ => unreachable!(),
                }
            }
            // Drain without double-counting (`call_hook` measures all host imports).
            let _ = stats::take_pending_host_wall();
            let measured_wall = p.store.data().call_start.map(|t0| t0.elapsed());
            if let Some(wall) = measured_wall {
                if wall >= std::time::Duration::from_millis(100) {
                    let d = p.store.data();
                    if let Event::DialogResponse(dr) = event {
                        tracing::warn!(
                            plugin = %d.plugin,
                            kind = ?h.kind,
                            action_id = %dr.action_id,
                            wall_ms = wall.as_millis() as u64,
                            host_ms = d.host_wall.as_millis() as u64,
                            "slow on-event call (wall vs host-import time)"
                        );
                    } else {
                        tracing::warn!(
                            plugin = %d.plugin,
                            kind = ?h.kind,
                            wall_ms = wall.as_millis() as u64,
                            host_ms = d.host_wall.as_millis() as u64,
                            "slow on-event call (wall vs host-import time)"
                        );
                    }
                }
            }
            match res {
                Ok(returned) => {
                    p.calls += 1;
                    p.consecutive_interrupts = 0;
                    if stats::profiling() {
                        Self::record_entry(&p.name, format!("event:{kind:?}"), &mut p.store, measured_wall);
                    }
                    p.store.data_mut().drain_stdio();
                    if merge {
                        merge_mutable(event, returned);
                    }
                }
                Err(e) => {
                    self.handle_call_error_deferred(h.plugin, "on-event", e);
                }
            }
        }
        self.flush_pending_reinstantiations();
    }

    /// Whether plugin `plugin_idx` is loaded, enabled, and exports the optional
    /// `beichenmc:tick-batch@0.1.0` (`on-tick-batch`) interface.
    #[inline]
    pub fn supports_tick_batch(&self, plugin_idx: usize) -> bool {
        self.plugins
            .get(plugin_idx)
            .and_then(Option::as_ref)
            .is_some_and(|p| p.enabled && p.tick_batch.is_some())
    }

    /// Number of currently loaded plugins (excluding unloaded tombstone slots).
    #[inline]
    pub fn plugin_count(&self) -> usize {
        self.plugins.iter().filter(|p| p.is_some()).count()
    }

    /// Whether at least one enabled plugin exports `on-tick-batch` (O(1) cached).
    #[inline]
    pub fn any_supports_tick_batch(&self) -> bool {
        self.has_tick_batch
    }

    /// Whether any enabled, unmuted handler for `kind` belongs to a legacy plugin
    /// that does NOT export `on-tick-batch` (O(1) cached bitmask).
    #[inline]
    pub fn has_unbatched_handler(&self, kind: EventKind) -> bool {
        (self.unbatched_kind_mask & (1u128 << events::kind_index(kind))) != 0
    }

    /// Dispatch one tick's buffered `PlayerMove` items and `ClientTickEnd` player UUIDs
    /// to a single plugin exporting `beichenmc:tick-batch@0.1.0`.
    ///
    /// Runs inside the plugin's fuel/epoch/call-hook sandbox (`Limits::call_budget`).
    /// Traps disable only that plugin and return an empty verdict list. Out-of-bounds
    /// indices returned by the guest are dropped defensively.
    pub fn dispatch_tick_batch_to(
        &mut self,
        plugin_idx: usize,
        moves: &[MoveBatchItem],
        tick_ends: &[String],
    ) -> Vec<MoveBatchVerdict> {
        if moves.is_empty() && tick_ends.is_empty() {
            return Vec::new();
        }
        let metered = self.limits.fuel_per_call.is_some();
        let Some(p) = self.plugins.get_mut(plugin_idx).and_then(Option::as_mut) else {
            return Vec::new();
        };
        if !p.enabled || p.tick_batch.is_none() {
            return Vec::new();
        }
        Self::arm(&p.limits, metered, &mut p.store, p.limits.call_budget);
        let res = {
            let _guest = GuestGuard::enter(&self.in_guest);
            p.tick_batch
                .as_ref()
                .expect("checked is_some above")
                .beichenmc_tick_batch_tick_batch()
                .call_on_tick_batch(&mut p.store, moves, tick_ends)
        };
        let measured_wall = p.store.data().call_start.map(|t0| t0.elapsed());
        if let Some(wall) = measured_wall {
            if wall >= Duration::from_millis(100) {
                let d = p.store.data();
                tracing::warn!(
                    plugin = %d.plugin,
                    moves = moves.len(),
                    tick_ends = tick_ends.len(),
                    wall_ms = wall.as_millis() as u64,
                    host_ms = d.host_wall.as_millis() as u64,
                    "slow on-tick-batch call (wall vs host-import time)"
                );
            }
        }
        let out = match res {
            Ok(verdicts) => {
                p.calls += 1;
                p.consecutive_interrupts = 0;
                if stats::profiling() {
                    Self::record_entry(&p.name, "tick-batch".into(), &mut p.store, measured_wall);
                }
                p.store.data_mut().drain_stdio();
                merge_tick_batch_verdicts(moves.len(), verdicts)
            }
            Err(e) => {
                self.handle_call_error(plugin_idx, "on-tick-batch", e);
                Vec::new()
            }
        };
        self.sync_listening();
        out
    }

    /// Dispatch one tick's buffered `PlayerMove` items and `ClientTickEnd` player UUIDs
    /// to every enabled plugin exporting `beichenmc:tick-batch@0.1.0` (1 WASM boundary
    /// crossing per opting-in guest). Verdicts across multiple opting-in guests are
    /// merged with OR cancellation semantics (any guest cancelling an index wins).
    pub fn dispatch_tick_batch(
        &mut self,
        moves: &[MoveBatchItem],
        tick_ends: &[String],
    ) -> Vec<MoveBatchVerdict> {
        if moves.is_empty() && tick_ends.is_empty() {
            return Vec::new();
        }
        // Single-plugin fast path: `dispatch_tick_batch_to` already bounds-checks,
        // deduplicates, and sorts verdicts, so avoid a redundant `combined` Vec and
        // second merge pass when only one opting-in guest is loaded.
        let mut first: Option<Vec<MoveBatchVerdict>> = None;
        let mut multi = false;
        for i in 0..self.plugins.len() {
            if !self.supports_tick_batch(i) {
                continue;
            }
            let verdicts = self.dispatch_tick_batch_to(i, moves, tick_ends);
            match &mut first {
                None => first = Some(verdicts),
                Some(combined) => {
                    if !verdicts.is_empty() {
                        combined.extend(verdicts);
                        multi = true;
                    }
                }
            }
        }
        match first {
            None => Vec::new(),
            Some(verdicts) if !multi => verdicts,
            Some(combined) => merge_tick_batch_verdicts(moves.len(), combined),
        }
    }

    /// Consulted on listener-mask rebuild, never on a per-hit scan of all loaded guests (O(1) cached).
    #[inline]
    pub fn any_supports_damage_receipts(&self) -> bool {
        self.has_damage_receipts
    }

    /// Consulted on listener-mask rebuild, never on a per-preview scan of all loaded guests (O(1) cached).
    #[inline]
    pub fn any_supports_enchant_offers(&self) -> bool {
        self.has_enchant_offers
    }

    /// O(1) cached check for whether any enabled guest exports `beichenmc:lunge@0.1.0`.
    #[inline]
    pub fn any_supports_lunge_cooldown(&self) -> bool {
        self.has_lunge_cooldown
    }

    /// Synchronous lunge cooldown query: calls every enabled exporting guest and
    /// returns the maximum non-negative cooldown tick count (0 = no cooldown).
    pub fn dispatch_lunge_cooldown(&mut self, player: &str, level: i32) -> i32 {
        if !self.has_lunge_cooldown {
            return 0;
        }
        let metered = self.limits.fuel_per_call.is_some();
        let mut max_ticks = 0i32;
        for i in 0..self.plugins.len() {
            let Some(p) = self.plugins[i].as_mut().filter(|p| p.enabled) else {
                continue;
            };
            let Some(ext) = &p.lunge else { continue };
            Self::arm(&p.limits, metered, &mut p.store, p.limits.call_budget);
            let result = {
                let _guest = GuestGuard::enter(&self.in_guest);
                ext.beichenmc_lunge_lunge()
                    .call_lunge_cooldown_ticks(&mut p.store, player, level)
            };
            match result {
                Ok(ticks) => {
                    p.calls += 1;
                    p.consecutive_interrupts = 0;
                    if stats::profiling() {
                        Self::record_entry(&p.name, "lunge:cooldown".into(), &mut p.store, None);
                    }
                    p.store.data_mut().drain_stdio();
                    if ticks > max_ticks {
                        max_ticks = ticks;
                    }
                }
                Err(e) => self.handle_call_error(i, "lunge-cooldown-ticks", e),
            }
        }
        max_ticks
    }

    /// Synchronous enchanting-preview gate: one guest call per exporting
    /// plugin carrying every offer, verdicts AND-folded per slot (any
    /// `false` vetoes that slot; a short or errored reply contributes no
    /// vetoes). With no exporting guest the caller never reaches here —
    /// and if it does, every offer is allowed (vanilla).
    pub fn dispatch_enchant_offers(&mut self, offers: &[EnchantPreviewOffer]) -> Vec<bool> {
        let mut verdicts = vec![true; offers.len()];
        if offers.is_empty() || !self.has_enchant_offers {
            return verdicts;
        }
        let metered = self.limits.fuel_per_call.is_some();
        for i in 0..self.plugins.len() {
            let Some(p) = self.plugins[i].as_mut().filter(|p| p.enabled) else {
                continue;
            };
            let Some(ext) = &p.enchant else { continue };
            Self::arm(&p.limits, metered, &mut p.store, p.limits.call_budget);
            let result = {
                let _guest = GuestGuard::enter(&self.in_guest);
                ext.beichenmc_enchant_enchant()
                    .call_enchant_offers_allowed(&mut p.store, offers)
            };
            match result {
                Ok(replies) => {
                    p.calls += 1;
                    p.consecutive_interrupts = 0;
                    if stats::profiling() {
                        Self::record_entry(&p.name, "enchant:offers".into(), &mut p.store, None);
                    }
                    p.store.data_mut().drain_stdio();
                    for (slot, verdict) in verdicts.iter_mut().zip(replies.iter()) {
                        if !*verdict {
                            *slot = false;
                        }
                    }
                }
                Err(e) => self.handle_call_error(i, "enchant-offers-allowed", e),
            }
        }
        verdicts
    }

    pub fn dispatch_damage_committed(&mut self, hit: &DamageReceipt) {
        let metered = self.limits.fuel_per_call.is_some();
        for i in 0..self.plugins.len() {
            let Some(p) = self.plugins[i].as_mut().filter(|p| p.enabled) else {
                continue;
            };
            let Some(ext) = &p.damage else { continue };
            Self::arm(&p.limits, metered, &mut p.store, p.limits.call_budget);
            let result = {
                let _guest = GuestGuard::enter(&self.in_guest);
                ext.beichenmc_damage_damage().call_on_committed(&mut p.store, hit)
            };
            match result {
                Ok(()) => {
                    p.calls += 1;
                    p.consecutive_interrupts = 0;
                    if stats::profiling() {
                        Self::record_entry(&p.name, "damage:committed".into(), &mut p.store, None);
                    }
                    p.store.data_mut().drain_stdio();
                }
                Err(e) => self.handle_call_error(i, "on-committed", e),
            }
        }
    }

    /// Invoke `beichenmc:hot-restart@0.1.0` `on-hot-save()` on every enabled
    /// plugin that exports it. Traps, errors, or oversized blobs (> 4 MiB) are
    /// logged and skipped safely so the hot restart continues cleanly.
    pub fn save_hot_restart_states(&mut self) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        for p in self.plugins.iter_mut().flatten() {
            if !p.enabled {
                continue;
            }
            let Some(ref ext) = p.hot_restart else {
                continue;
            };
            Self::arm(&p.limits, self.limits.fuel_per_call.is_some(), &mut p.store, p.limits.load_budget);
            match ext
                .beichenmc_hot_restart_hot_restart()
                .call_on_hot_save(&mut p.store)
            {
                Ok(Ok(bytes)) => {
                    p.store.data_mut().drain_stdio();
                    if bytes.len() > MAX_PLUGIN_HOT_STATE_BYTES {
                        tracing::warn!(
                            plugin = %p.name,
                            bytes = bytes.len(),
                            cap = MAX_PLUGIN_HOT_STATE_BYTES,
                            "plugin on-hot-save state exceeds size cap; dropping state"
                        );
                    } else {
                        out.push((p.name.clone(), bytes));
                    }
                }
                Ok(Err(msg)) => {
                    p.store.data_mut().drain_stdio();
                    tracing::warn!(
                        plugin = %p.name,
                        error = %msg,
                        "plugin on-hot-save returned error; continuing without saved state"
                    );
                }
                Err(e) => {
                    p.store.data_mut().drain_stdio();
                    tracing::warn!(
                        plugin = %p.name,
                        error = %format!("{e:#}"),
                        "plugin on-hot-save trapped; continuing without saved state"
                    );
                }
            }
        }
        // Bound the aggregate (entry count / total bytes / duplicate ids)
        // on top of the per-blob cap enforced above, in plugin load order.
        sanitize_plugin_hot_states(out)
    }

    /// Invoke `beichenmc:hot-restart@0.1.0` `on-hot-restore(state)` on every
    /// enabled plugin whose name matches an entry in `states`. Dispatch
    /// follows plugin load order (not snapshot order); per plugin the first
    /// valid entry wins and oversized blobs are skipped (see
    /// [`plugin_hot_state_for`]). Plugins without a matching entry are not
    /// called, so legacy guests keep their fresh `on-enable` state.
    pub fn restore_hot_restart_states(&mut self, states: &[(String, Vec<u8>)]) {
        if states.is_empty() {
            return;
        }
        for p in self.plugins.iter_mut().flatten() {
            if !p.enabled {
                continue;
            }
            let Some(ref ext) = p.hot_restart else {
                continue;
            };
            let Some(state) = plugin_hot_state_for(states, &p.name) else {
                continue;
            };
            Self::arm(&p.limits, self.limits.fuel_per_call.is_some(), &mut p.store, p.limits.load_budget);
            match ext
                .beichenmc_hot_restart_hot_restart()
                .call_on_hot_restore(&mut p.store, state)
            {
                Ok(Ok(())) => {
                    p.store.data_mut().drain_stdio();
                    tracing::info!(
                        plugin = %p.name,
                        bytes = state.len(),
                        "restored WASM plugin hot-restart state"
                    );
                }
                Ok(Err(msg)) => {
                    p.store.data_mut().drain_stdio();
                    tracing::warn!(
                        plugin = %p.name,
                        error = %msg,
                        "plugin on-hot-restore returned error"
                    );
                }
                Err(e) => {
                    p.store.data_mut().drain_stdio();
                    tracing::warn!(
                        plugin = %p.name,
                        error = %format!("{e:#}"),
                        "plugin on-hot-restore trapped"
                    );
                }
            }
        }
    }

    /// True when at least one enabled plugin exports `beichenmc:block-physics@0.1.0` (O(1) cached).
    #[inline]
    pub fn any_supports_block_physics(&self) -> bool {
        self.has_block_physics
    }

    /// Dispatch a piston push/retract check to every enabled plugin exporting
    /// `beichenmc:block-physics@0.1.0`. Returns `true` if any plugin cancels it.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_block_piston(
        &mut self,
        world: &str,
        piston: BlockPhysicsPos,
        direction: u8,
        extending: bool,
        moved_from: &[BlockPhysicsPos],
        moved_to: &[BlockPhysicsPos],
        destroyed: &[BlockPhysicsPos],
    ) -> bool {
        let metered = self.limits.fuel_per_call.is_some();
        let mut cancelled = false;
        for i in 0..self.plugins.len() {
            let Some(p) = self.plugins.get_mut(i).and_then(Option::as_mut) else {
                continue;
            };
            if !p.enabled || p.block_physics.is_none() {
                continue;
            }
            Self::arm(&p.limits, metered, &mut p.store, p.limits.call_budget);
            let res = {
                let _guest = GuestGuard::enter(&self.in_guest);
                p.block_physics
                    .as_ref()
                    .expect("checked is_some above")
                    .beichenmc_block_physics_block_physics()
                    .call_on_block_piston(
                        &mut p.store,
                        world,
                        piston,
                        direction,
                        extending,
                        moved_from,
                        moved_to,
                        destroyed,
                    )
            };
            match res {
                Ok(vetoed) => {
                    p.calls += 1;
                    p.consecutive_interrupts = 0;
                    if stats::profiling() {
                        Self::record_entry(&p.name, "block-physics:piston".into(), &mut p.store, None);
                    }
                    p.store.data_mut().drain_stdio();
                    if vetoed {
                        cancelled = true;
                        break;
                    }
                }
                Err(e) => {
                    self.handle_call_error(i, "on-block-piston", e);
                }
            }
        }
        cancelled
    }

    /// Dispatch a fluid-flow check (`water` / `lava`) to every enabled plugin
    /// exporting `beichenmc:block-physics@0.1.0`. Returns `true` if any plugin cancels it.
    pub fn dispatch_block_from_to(
        &mut self,
        world: &str,
        from: BlockPhysicsPos,
        to: BlockPhysicsPos,
        fluid: &str,
    ) -> bool {
        let metered = self.limits.fuel_per_call.is_some();
        let mut cancelled = false;
        for i in 0..self.plugins.len() {
            let Some(p) = self.plugins.get_mut(i).and_then(Option::as_mut) else {
                continue;
            };
            if !p.enabled || p.block_physics.is_none() {
                continue;
            }
            Self::arm(&p.limits, metered, &mut p.store, p.limits.call_budget);
            let res = {
                let _guest = GuestGuard::enter(&self.in_guest);
                p.block_physics
                    .as_ref()
                    .expect("checked is_some above")
                    .beichenmc_block_physics_block_physics()
                    .call_on_block_from_to(&mut p.store, world, from, to, fluid)
            };
            match res {
                Ok(vetoed) => {
                    p.calls += 1;
                    p.consecutive_interrupts = 0;
                    if stats::profiling() {
                        Self::record_entry(&p.name, "block-physics:from-to".into(), &mut p.store, None);
                    }
                    p.store.data_mut().drain_stdio();
                    if vetoed {
                        cancelled = true;
                        break;
                    }
                }
                Err(e) => {
                    self.handle_call_error(i, "on-block-from-to", e);
                }
            }
        }
        cancelled
    }

    /// Dispatch a fire-spread / burnout / lava-ignition check to every enabled plugin
    /// exporting `beichenmc:block-physics@0.1.0`. Returns `true` if any plugin cancels it.
    pub fn dispatch_block_spread(
        &mut self,
        world: &str,
        source: BlockPhysicsPos,
        target: BlockPhysicsPos,
        block: &str,
    ) -> bool {
        let metered = self.limits.fuel_per_call.is_some();
        let mut cancelled = false;
        for i in 0..self.plugins.len() {
            let Some(p) = self.plugins.get_mut(i).and_then(Option::as_mut) else {
                continue;
            };
            if !p.enabled || p.block_physics.is_none() {
                continue;
            }
            Self::arm(&p.limits, metered, &mut p.store, p.limits.call_budget);
            let res = {
                let _guest = GuestGuard::enter(&self.in_guest);
                p.block_physics
                    .as_ref()
                    .expect("checked is_some above")
                    .beichenmc_block_physics_block_physics()
                    .call_on_block_spread(&mut p.store, world, source, target, block)
            };
            match res {
                Ok(vetoed) => {
                    p.calls += 1;
                    p.consecutive_interrupts = 0;
                    if stats::profiling() {
                        Self::record_entry(&p.name, "block-physics:spread".into(), &mut p.store, None);
                    }
                    p.store.data_mut().drain_stdio();
                    if vetoed {
                        cancelled = true;
                        break;
                    }
                }
                Err(e) => {
                    self.handle_call_error(i, "on-block-spread", e);
                }
            }
        }
        cancelled
    }

    /// Offer `label` to one plugin's `on-command` (the bridge calls the
    /// plugin whose manifest declares the command root first). Returns
    /// `true` when the plugin claimed the command; a trap disables the
    /// plugin and counts as not-handled.
    pub fn dispatch_command_to(
        &mut self,
        plugin: &str,
        sender: &CommandSender,
        label: &str,
        args: &[String],
    ) -> bool {
        let Some(i) = self.slot_of(plugin) else {
            return false;
        };
        let metered = self.limits.fuel_per_call.is_some();
        let Some(p) = self.plugins[i].as_mut() else {
            return false;
        };
        if !p.enabled {
            return false;
        }
        Self::arm(&p.limits, metered, &mut p.store, p.limits.call_budget);
        let res = {
            let _guest = GuestGuard::enter(&self.in_guest);
            p.bindings
                .call_on_command(&mut p.store, sender, label, args)
        };
        let out = match res {
            Ok(handled) => {
                p.calls += 1;
                p.consecutive_interrupts = 0;
                if stats::profiling() {
                    Self::record_entry(&p.name, format!("command:{label}"), &mut p.store, None);
                }
                p.store.data_mut().drain_stdio();
                handled
            }
            Err(e) => {
                self.handle_call_error(i, "on-command", e);
                false
            }
        };
        self.sync_listening();
        out
    }

    /// One plugin's `on-tab-complete` answer for `label` (empty when the
    /// plugin is absent/disabled or traps).
    pub fn tab_complete_to(
        &mut self,
        plugin: &str,
        sender: &CommandSender,
        label: &str,
        args: &[String],
    ) -> Vec<String> {
        let Some(i) = self.slot_of(plugin) else {
            return Vec::new();
        };
        let metered = self.limits.fuel_per_call.is_some();
        let Some(p) = self.plugins[i].as_mut() else {
            return Vec::new();
        };
        if !p.enabled {
            return Vec::new();
        }
        Self::arm(&p.limits, metered, &mut p.store, p.limits.call_budget);
        let res = {
            let _guest = GuestGuard::enter(&self.in_guest);
            p.bindings
                .call_on_tab_complete(&mut p.store, sender, label, args)
        };
        match res {
            Ok(completions) => {
                p.calls += 1;
                p.consecutive_interrupts = 0;
                if stats::profiling() {
                    Self::record_entry(&p.name, "tab-complete".into(), &mut p.store, None);
                }
                p.store.data_mut().drain_stdio();
                completions
            }
            Err(e) => {
                self.handle_call_error(i, "on-tab-complete", e);
                Vec::new()
            }
        }
    }

    /// Advance the scheduler clock and take the tasks due now, in id order, as `(plugin, id)`. Timers reschedule and
    /// one-shot tasks leave the table here; no guest runs. [`Self::run_tasks`] calls them.
    pub fn take_due_tasks(&mut self) -> Vec<(usize, u32)> {
        self.scheduler.lock().take_due()
    }

    /// Admit upkeep using the aggregate guest wall time already spent in the
    /// tick. Guests must explicitly opt in; the normal scheduler stays exact.
    pub fn take_due_after(&mut self, elapsed: Duration) -> Vec<(usize, u32)> {
        self.scheduler.lock().take_due_if_busy(|index| {
            self.plugins.get(index).and_then(Option::as_ref)
                .and_then(|p| p.limits.defer_periodic_after)
                .is_some_and(|budget| elapsed >= budget)
        })
    }

    /// Run the tasks [`Self::take_due_tasks`] returned (`on-task`), then re-sync the mirrored mutes. An empty list calls
    /// no guest, so the bridge runs it on every tick.
    pub fn run_tasks(&mut self, due: Vec<(usize, u32)>) {
        if due.is_empty() {
            return;
        }
        let metered = self.limits.fuel_per_call.is_some();
        for (plugin, id) in due {
            // Defensive: a task tagged with an out-of-range plugin index
            // (a failed load whose rollback was bypassed) is skipped —
            let Some(p) = self.plugins.get_mut(plugin).and_then(Option::as_mut) else {
                continue;
            };
            if !p.enabled {
                continue;
            }
            Self::arm(&p.limits, metered, &mut p.store, p.limits.call_budget);
            let res = {
                let _guest = GuestGuard::enter(&self.in_guest);
                p.bindings.call_on_task(&mut p.store, id)
            };
            match res {
                Ok(()) => {
                    p.calls += 1;
                    p.consecutive_interrupts = 0;
                    if stats::profiling() {
                        Self::record_entry(&p.name, "task".into(), &mut p.store, None);
                    }
                    p.store.data_mut().drain_stdio();
                }
                Err(e) => {
                    self.handle_call_error(plugin, "on-task", e);
                }
            }
        }
        self.sync_listening();
    }

    /// [`Self::take_due_tasks`] then [`Self::run_tasks`]: one whole tick of the scheduler.
    pub fn run_due_tasks(&mut self) {
        let due = self.take_due_tasks();
        self.run_tasks(due);
    }

    /// Call `on-disable` on every enabled plugin (flush mode-owned state),
    /// e.g. at server shutdown. Trapping plugins are disabled here too.
    pub fn shutdown(&mut self) {
        let metered = self.limits.fuel_per_call.is_some();
        for i in 0..self.plugins.len() {
            let Some(p) = self.plugins[i].as_mut() else {
                continue;
            };
            if !p.enabled {
                continue;
            }
            Self::arm(&p.limits, metered, &mut p.store, p.limits.call_budget);
            let res = {
                let _guest = GuestGuard::enter(&self.in_guest);
                p.bindings.call_on_disable(&mut p.store)
            };
            p.store.data_mut().drain_stdio();
            if let Err(e) = res {
                let why = format!("on-disable trapped: {e:#}");
                self.disable(i, why);
            }
        }
    }

    /// Whether `err` is an epoch CPU/wall budget interrupt (transient) rather
    /// than a fatal guest trap (panic, unreachable, out-of-fuel, host error).
    fn is_budget_interrupt(err: &wasmtime::Error) -> bool {
        if err.downcast_ref::<wasmtime::Trap>() == Some(&wasmtime::Trap::Interrupt) {
            return true;
        }
        err.chain()
            .any(|cause| cause.downcast_ref::<wasmtime::Trap>() == Some(&wasmtime::Trap::Interrupt))
    }

    /// Handle a guest call error inside a dispatch loop where `active_handlers`
    /// must not shift until the loop ends.
    fn handle_call_error_deferred(&mut self, index: usize, entry: &str, err: wasmtime::Error) {
        if Self::is_budget_interrupt(&err) {
            let (plugin, streak) = {
                let Some(p) = self.plugins[index].as_mut() else {
                    return;
                };
                p.traps += 1;
                p.consecutive_interrupts = p.consecutive_interrupts.saturating_add(1);
                p.store.data_mut().drain_stdio();
                (p.name.clone(), p.consecutive_interrupts)
            };
            if streak < MAX_CONSECUTIVE_BUDGET_INTERRUPTS {
                tracing::warn!(
                    plugin = %plugin,
                    entry,
                    consecutive_interrupts = streak,
                    max_consecutive_interrupts = MAX_CONSECUTIVE_BUDGET_INTERRUPTS,
                    err = %err,
                    "wasm guest call aborted by CPU budget interrupt (re-instantiating plugin to clear component poison)"
                );
                if !self.pending_reinstantiations.contains(&index) {
                    self.pending_reinstantiations.push(index);
                }
                return;
            }
            let why = format!(
                "{entry} trapped ({streak} consecutive budget interrupts): {err:#}"
            );
            self.disable(index, why);
        } else {
            let why = format!("{entry} trapped: {err:#}");
            self.disable(index, why);
        }
    }

    /// Handle a guest call error outside a borrowed handler loop: immediately
    /// re-instantiates on transient budget interrupts (< max consecutive).
    fn handle_call_error(&mut self, index: usize, entry: &str, err: wasmtime::Error) {
        self.handle_call_error_deferred(index, entry, err);
        self.flush_pending_reinstantiations();
    }

    /// Replace any component instance poisoned by a transient CPU-budget
    /// interrupt with a fresh instance from its cached `Component`, preserving
    /// the existing host context `C` (capabilities, permissions, server ptr),
    /// counters, and consecutive interrupt streak.
    fn flush_pending_reinstantiations(&mut self) {
        if self.pending_reinstantiations.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_reinstantiations);
        for index in pending {
            let Some(old) = self.plugins.get_mut(index).and_then(Option::take) else {
                continue;
            };
            if !old.enabled {
                self.plugins[index] = Some(old);
                continue;
            }
            let name = old.name;
            let file = old.file;
            let component = old.component;
            let limits = old.limits;
            let prev_calls = old.calls;
            let prev_traps = old.traps;
            let streak = old.consecutive_interrupts;
            let existing_ctx = old.store.into_data().ctx;
            self.rollback_registrations(index);
            if let Err(e) = self.load_component_into_slot_with_ctx(
                index,
                &file,
                name.clone(),
                component,
                None,
                limits,
                Some(existing_ctx),
                prev_calls,
                prev_traps,
                streak,
                |_| {},
            ) {
                tracing::warn!(
                    plugin = %name,
                    err = %e,
                    "failed to re-instantiate plugin after transient budget interrupt; disabling"
                );
                self.newly_disabled.push(name);
            }
        }
    }

    /// Disable a plugin after a trap; it is skipped by all future
    /// dispatches. The store is kept so the plugin can still be listed.
    fn disable(&mut self, index: usize, why: String) {
        let Some(p) = self.plugins[index].as_mut() else {
            return;
        };
        p.enabled = false;
        p.traps += 1;
        let plugin = p.name.clone();
        p.store.data_mut().drain_stdio();
        tracing::warn!(plugin = %plugin, "wasm plugin disabled: {why}");
        let _ = wit::log::Host::log(
            &mut p.store.data_mut().ctx,
            LogLevel::Error,
            format!("plugin disabled: {why}"),
        );
        self.newly_disabled.push(plugin);
        // Its tasks and handlers can never fire again.
        {
            let mut sched = self.scheduler.lock();
            sched.tasks.retain(|t| t.plugin != index);
            sched.recompute_next_due();
        }
        self.registry.lock().forget_channels(index);
        self.rebuild_enabled_kinds(false);
    }

    /// Status snapshot of every loaded plugin, in load order.
    pub fn plugins(&self) -> Vec<PluginInfo> {
        self.plugins
            .iter()
            .flatten()
            .map(|p| PluginInfo {
                name: p.name.clone(),
                file: p.file.clone(),
                enabled: p.enabled,
                calls: p.calls,
                traps: p.traps,
            })
            .collect()
    }
    /// Whether `name` is loaded and still enabled.
    pub fn is_enabled(&self, name: &str) -> bool {
        self.plugins.iter().flatten().any(|p| p.name == name && p.enabled)
    }

    /// Guest names a trap disabled since the previous call. The server drains
    /// this after each guest window to restore the global state those guests
    /// owned (vanilla recipe hides, custom recipes).
    pub fn take_disabled_plugins(&mut self) -> Vec<String> {
        std::mem::take(&mut self.newly_disabled)
    }

    /// Turn per-plugin profiler accounting on or off (the built-in
    /// `/profiler` session). On costs one atomic load per guest call or
    /// host import; while on, each call's times accumulate under its entry
    /// and each `stats::Stats::import` site under the import name.
    pub fn set_profiling(&mut self, on: bool) {
        stats::set_profiling(on);
        if on {
            for p in self.plugins.iter_mut().flatten() {
                if !p.call_hook_installed {
                    Self::install_call_hook(&mut p.store);
                    p.call_hook_installed = true;
                }
            }
        }
    }

    /// Drain the accumulated per-plugin stats — called when a profiler
    /// session ends so the report holds exactly that session's counts.
    pub fn take_stats(&mut self) -> Vec<(String, PluginStats)> {
        stats::take()
    }

    /// Clone the accumulated stats without draining — mid-session
    /// snapshots (`open`, `data.json`) must not lose counts.
    pub fn peek_stats(&self) -> Vec<(String, PluginStats)> {
        stats::snapshot()
    }

    /// Record one finished guest entry call under `entry` — the elapsed
    /// guest CPU (thread CPU minus the host-import windows), guest wall
    /// (call wall minus those windows) and host wall. Only called when
    /// [`stats::profiling`] already passed. `measured_wall` carries the
    /// caller's slow-call read when it already took one (see
    /// [`guest_wall_from`]); `None` at sites that did not.
    fn record_entry(
        plugin: &str,
        entry: String,
        store: &mut Store<StoreData<C>>,
        measured_wall: Option<Duration>,
    ) {
        // Drain without double-counting (`call_hook` measures all host imports).
        let _ = stats::take_pending_host_wall();
        let d = store.data();
        let host_wall = d.host_wall;
        let guest_cpu = match d.call_cpu_start {
            Some((cpu_start, host_at_start)) => thread_cpu_now()
                .saturating_sub(cpu_start)
                .saturating_sub(host_wall.saturating_sub(host_at_start)),
            None => Duration::ZERO,
        };
        let guest_wall = guest_wall_from(measured_wall, d.call_start, host_wall);
        stats::record_call(plugin, entry, guest_cpu, guest_wall, host_wall);
    }

    /// Any plugin still enabled — dispatch and snapshot refreshes are
    /// no-ops when none survive (skips per-tick allocation).
    pub fn any_enabled(&self) -> bool {
        self.plugins.iter().flatten().any(|p| p.enabled)
    }


    /// Run `f` over every loaded plugin's host context (load order). The
    /// bridge uses this to install/clear its per-call server pointer on
    /// each [`PluginCtx`] before/after a synchronous guest call.
    pub fn for_each_ctx(&mut self, mut f: impl FnMut(&mut C)) {
        for p in self.plugins.iter_mut().flatten() {
            f(&mut p.store.data_mut().ctx);
        }
    }

    /// Drop every handler, task, mute, and id counter a failed load or unload
    /// left behind for `plugin_idx`. A slot whose `on-enable` traps or that is
    /// unloaded can be reused by a subsequent load: without the rollback the
    /// leftovers either fire under the next plugin's id or index out of bounds.
    fn rollback_registrations(&self, plugin_idx: usize) {
        {
            let mut reg = self.registry.lock();
            reg.handlers.retain(|h| h.plugin != plugin_idx);
            reg.muted.retain(|(p, _)| *p != plugin_idx);
            reg.forget_channels(plugin_idx);
            reg.next_id.remove(&plugin_idx);
            reg.in_enable = false;
            reg.enabling = None;
        }
        let mut sched = self.scheduler.lock();
        sched.tasks.retain(|t| t.plugin != plugin_idx);
        sched.next_id.remove(&plugin_idx);
        sched.recompute_next_due();
    }

    /// Scheduler tasks currently scheduled (all plugins) — diagnostics
    /// and load-rollback tests.
    pub fn scheduled_tasks(&self) -> usize {
        self.scheduler.lock().tasks.len()
    }

    /// The event kinds with at least one registered handler (the bridge's
    /// `listens()` union).
    pub fn registered_kinds(&self) -> Vec<EventKind> {
        let mut kinds: Vec<EventKind> = Vec::new();
        for h in &self.handlers {
            if !kinds.contains(&h.kind) {
                kinds.push(h.kind);
            }
        }
        kinds
    }
}

impl<C: 'static> Drop for PluginHost<C> {
    fn drop(&mut self) {
        self.ticker_stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.ticker.take() {
            let _ = t.join();
        }
    }
}

/// Discover plugin component files in `dir`, preferring `<stem>.cwasm` over
/// `<stem>.wasm` when both exist for the same stem, sorted by stem.
fn collect_plugin_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut by_stem: std::collections::BTreeMap<String, PathBuf> = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if ext != "cwasm" && ext != "wasm" {
            continue;
        }
        let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
            continue;
        };
        match by_stem.get(&stem) {
            Some(existing)
                if existing.extension().and_then(|e| e.to_str()) == Some("cwasm")
                    && ext == "wasm" =>
            {
                // Prefer precompiled `.cwasm` over raw `.wasm`.
            }
            _ => {
                by_stem.insert(stem, path);
            }
        }
    }
    Ok(by_stem.into_values().collect())
}

#[derive(Clone, Copy)]
struct PluginListenMeta {
    enabled: bool,
    load_gen: u64,
    has_tick_batch: bool,
    has_block_physics: bool,
    has_damage_receipts: bool,
    has_enchant_offers: bool,
    has_lunge_cooldown: bool,
}

struct ListenSnapshot<'a> {
    enabled_kinds: &'a mut Arc<[EventKind]>,
    enabled_kind_mask: &'a mut u128,
    unbatched_kind_mask: &'a mut u128,
    has_tick_batch: &'a mut bool,
    has_block_physics: &'a mut bool,
    has_damage_receipts: &'a mut bool,
    has_enchant_offers: &'a mut bool,
    has_lunge_cooldown: &'a mut bool,
    portal_handlers: &'a mut Vec<(usize, u64, u32)>,
    portal_handler_version: &'a mut u64,
    listen_version: &'a mut u64,
}

fn recompute_listen_snapshot(
    snap: &mut ListenSnapshot<'_>,
    handlers: &[Handler],
    muted: &[(usize, EventKind)],
    plugin_slots: usize,
    meta_of: impl Fn(usize) -> Option<PluginListenMeta>,
    rebuild_index: bool,
) -> [[usize; 3]; events::NUM_KINDS] {
    let mut kinds: Vec<EventKind> = Vec::new();
    let mut portal_handlers: Vec<(usize, u64, u32)> = Vec::new();
    let mut mask: u128 = 0;
    let mut unbatched_mask: u128 = 0;
    let has_muted = !muted.is_empty();
    let mut counts = [[0usize; 3]; events::NUM_KINDS];

    let prev_block_physics = *snap.has_block_physics;
    let prev_damage_receipts = *snap.has_damage_receipts;
    let prev_enchant_offers = *snap.has_enchant_offers;
    let prev_lunge_cooldown = *snap.has_lunge_cooldown;
    let mut any_tick_batch = false;
    let mut any_block_physics = false;
    let mut any_damage_receipts = false;
    let mut any_enchant_offers = false;
    let mut any_lunge_cooldown = false;
    for idx in 0..plugin_slots {
        if let Some(p) = meta_of(idx)
            && p.enabled
        {
            any_tick_batch |= p.has_tick_batch;
            any_block_physics |= p.has_block_physics;
            any_damage_receipts |= p.has_damage_receipts;
            any_enchant_offers |= p.has_enchant_offers;
            any_lunge_cooldown |= p.has_lunge_cooldown;
        }
    }
    *snap.has_tick_batch = any_tick_batch;
    *snap.has_block_physics = any_block_physics;
    *snap.has_damage_receipts = any_damage_receipts;
    *snap.has_enchant_offers = any_enchant_offers;
    *snap.has_lunge_cooldown = any_lunge_cooldown;

    for h in handlers {
        if !h.listening {
            continue;
        }
        let Some(p) = meta_of(h.plugin) else {
            continue;
        };
        if !p.enabled {
            continue;
        }
        if has_muted && muted.contains(&(h.plugin, h.kind)) {
            continue;
        }
        if h.kind == EventKind::PlayerPortal {
            portal_handlers.push((h.plugin, p.load_gen, h.id));
        }
        let ki = events::kind_index(h.kind);
        let bit = 1u128 << ki;
        if mask & bit == 0 {
            mask |= bit;
            kinds.push(h.kind);
        }
        if !p.has_tick_batch {
            unbatched_mask |= bit;
        }
        if rebuild_index {
            counts[ki][events::band_index(h.priority)] += 1;
        }
    }

    *snap.unbatched_kind_mask = unbatched_mask;
    let kinds_changed = snap.enabled_kinds.as_ref() != kinds.as_slice();
    if kinds_changed {
        *snap.enabled_kinds = Arc::from(kinds);
        *snap.enabled_kind_mask = mask;
    }
    let portal_changed = *snap.portal_handlers != portal_handlers;
    if portal_changed {
        *snap.portal_handlers = portal_handlers;
        *snap.portal_handler_version = snap.portal_handler_version.wrapping_add(1);
    }
    if kinds_changed
        || portal_changed
        || *snap.has_damage_receipts != prev_damage_receipts
        || *snap.has_enchant_offers != prev_enchant_offers
        || *snap.has_lunge_cooldown != prev_lunge_cooldown
        || *snap.has_block_physics != prev_block_physics
    {
        *snap.listen_version = snap.listen_version.wrapping_add(1);
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "beichen-plugin-host-unit-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn manifest_verify_accepts_valid_and_rejects_tampered_and_missing() {
        let dir = temp_dir("manifest-verify");
        let artifact = dir.join("sample.cwasm");
        let payload = b"compiled-cwasm-payload-v1";
        write_artifact(&artifact, payload).unwrap();
        let digest = record_manifest_artifact(&dir, &artifact, payload).unwrap();
        assert_eq!(digest.len(), 64);

        assert!(verify_manifest_artifact(&dir, &artifact).is_ok());

        // Tamper a single byte -> must fail with HashMismatch.
        let mut tampered = payload.to_vec();
        tampered[0] ^= 0xff;
        write_artifact(&artifact, &tampered).unwrap();
        match verify_manifest_artifact(&dir, &artifact) {
            Err(ArtifactVerifyError::HashMismatch { expected, actual }) => {
                assert_eq!(expected, digest);
                assert_ne!(actual, expected);
            }
            other => panic!("expected HashMismatch, got {other:?}"),
        }

        // Remove manifest -> must fail with MissingFromManifest.
        std::fs::remove_file(dir.join(MANIFEST_FILE)).unwrap();
        assert!(matches!(
            verify_manifest_artifact(&dir, &artifact),
            Err(ArtifactVerifyError::MissingFromManifest)
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_rejects_path_traversal_and_malformed_lines() {
        let dir = temp_dir("manifest-sanitize");
        let valid_hash = "a".repeat(64);
        let manifest_text = format!(
            "{valid_hash}  good.cwasm\r\n\
             {valid_hash}  ../escape.cwasm\n\
             {valid_hash}  sub/nested.cwasm\n\
             {valid_hash}  sub\\win.cwasm\n\
             notahash  bad.cwasm\n\
             malformed-line\n"
        );
        std::fs::write(dir.join(MANIFEST_FILE), manifest_text).unwrap();
        let parsed = read_manifest(&dir);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed.get("good.cwasm").map(String::as_str), Some(valid_hash.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_plugin_files_prefers_cwasm_over_wasm_for_same_stem() {
        let dir = temp_dir("collect-prefer");
        std::fs::write(dir.join("alpha.wasm"), b"raw").unwrap();
        std::fs::write(dir.join("alpha.cwasm"), b"aot").unwrap();
        std::fs::write(dir.join("beta.wasm"), b"raw").unwrap();
        std::fs::write(dir.join("gamma.cwasm"), b"aot").unwrap();
        std::fs::write(dir.join("manifest.txt"), b"").unwrap();
        std::fs::write(dir.join("alpha.toml"), b"").unwrap();

        let files = collect_plugin_files(&dir).unwrap();
        let names: Vec<String> = files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["alpha.cwasm", "beta.wasm", "gamma.cwasm"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guest_wall_from_prefers_the_measured_read() {
        let stale_start = std::time::Instant::now() - Duration::from_secs(60);
        // A measured wall wins over a fresh read off a stale start, minus
        // the host-import windows inside it.
        assert_eq!(
            guest_wall_from(
                Some(Duration::from_millis(10)),
                Some(stale_start),
                Duration::from_millis(3),
            ),
            Duration::from_millis(7)
        );
        // Host windows covering the whole wall saturate instead of wrapping.
        assert_eq!(
            guest_wall_from(Some(Duration::from_millis(2)), None, Duration::from_millis(9)),
            Duration::ZERO
        );
        assert_eq!(guest_wall_from(None, None, Duration::from_millis(9)), Duration::ZERO);
        // Unmeasured: falls back to the start stamp.
        let w = guest_wall_from(None, Some(std::time::Instant::now()), Duration::ZERO);
        assert!(w < Duration::from_secs(1), "{w:?}");
    }

    #[test]
    fn heap_trim_hook_is_called_when_registered() {
        use std::sync::atomic::AtomicUsize;
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn count_trim() {
            CALLS.fetch_add(1, Ordering::SeqCst);
        }
        CALLS.store(0, Ordering::SeqCst);
        set_heap_trim_hook(Some(count_trim));
        release_free_heap();
        set_heap_trim_hook(None);
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    }

    #[cfg(feature = "compiler")]
    #[test]
    fn compiler_aot_cwasm_roundtrip_and_tamper_rejection() {
        // Minimal valid WebAssembly Component Model binary (magic + version 13 + layer 1).
        const EMPTY_COMPONENT: &[u8] = b"\0asm\x0d\x00\x01\x00";

        let dir = temp_dir("aot-roundtrip");
        let cfg = build_engine_config(&EngineConfigOptions::runtime(false)).unwrap();
        let engine = Engine::new(&cfg).unwrap();
        let compiled = engine.precompile_component(EMPTY_COMPONENT).unwrap();

        let cwasm = dir.join("empty.cwasm");
        write_artifact(&cwasm, &compiled).unwrap();
        record_manifest_artifact(&dir, &cwasm, &compiled).unwrap();

        // Verified `.cwasm` deserializes cleanly.
        let component = deserialize_verified_cwasm(&engine, &cwasm, "empty")
            .expect("verified .cwasm must deserialize");
        drop(component);

        // Tamper one byte -> refused before reaching `deserialize_file`.
        let mut tampered = compiled;
        tampered[0] ^= 0x01;
        write_artifact(&cwasm, &tampered).unwrap();
        let err = deserialize_verified_cwasm(&engine, &cwasm, "empty")
            .expect_err("tampered .cwasm must be rejected");
        assert!(
            err.to_string().contains("SHA-256 mismatch"),
            "unexpected error: {err:#}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(all(feature = "compiler", target_arch = "x86_64"))]
    #[test]
    fn engine_config_supports_x86_64_v3_target_cpu() {
        const EMPTY_COMPONENT: &[u8] = b"\0asm\x0d\x00\x01\x00";
        let cfg = build_engine_config(&EngineConfigOptions {
            fuel: false,
            target: None,
            target_cpu: Some("x86-64-v3"),
            allow_perf_map: false,
            ..Default::default()
        })
        .expect("x86-64-v3 engine config");
        let engine = Engine::new(&cfg).expect("x86-64-v3 engine");
        let compiled = engine
            .precompile_component(EMPTY_COMPONENT)
            .expect("precompile empty component for x86-64-v3");
        assert!(!compiled.is_empty());
    }

    #[cfg(not(feature = "compiler"))]
    #[test]
    fn runtime_only_refuses_unverified_cwasm_and_mentions_compiler_cli() {
        let dir = temp_dir("runtime-only-reject");
        let cwasm = dir.join("demo.cwasm");
        std::fs::write(&cwasm, b"not-a-valid-cwasm").unwrap();
        let cfg = build_engine_config(&EngineConfigOptions::runtime(false)).unwrap();
        let engine = Engine::new(&cfg).unwrap();
        let err = deserialize_verified_cwasm(&engine, &cwasm, "demo")
            .expect_err("unverified .cwasm must be refused");
        let msg = format!("{err:#}");
        assert!(msg.contains("beichen-plugin-compile"), "error should guide operator: {msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tick_batch_verdict_merge_enforces_bounds_and_or_cancellation() {
        // Empty moves -> always empty even if guest returns bogus indices.
        assert!(merge_tick_batch_verdicts(
            0,
            [MoveBatchVerdict {
                index: 0,
                cancelled: true,
            }]
        )
        .is_empty());

        // Multi-guest merge: OR cancellation wins, out-of-bounds dropped, sorted by index.
        let merged = merge_tick_batch_verdicts(
            4,
            [
                MoveBatchVerdict {
                    index: 3,
                    cancelled: false,
                },
                MoveBatchVerdict {
                    index: 1,
                    cancelled: true,
                },
                MoveBatchVerdict {
                    index: 1,
                    cancelled: false,
                },
                MoveBatchVerdict {
                    index: 99,
                    cancelled: true,
                },
                MoveBatchVerdict {
                    index: 0,
                    cancelled: false,
                },
                MoveBatchVerdict {
                    index: 0,
                    cancelled: true,
                },
            ],
        );
        assert_eq!(
            merged,
            vec![
                MoveBatchVerdict {
                    index: 0,
                    cancelled: true,
                },
                MoveBatchVerdict {
                    index: 1,
                    cancelled: true,
                },
                MoveBatchVerdict {
                    index: 3,
                    cancelled: false,
                },
            ]
        );
    }

    #[cfg(feature = "compiler")]
    #[test]
    fn legacy_component_without_tick_batch_export_probes_none() {
        const EMPTY_COMPONENT: &[u8] = b"\0asm\x0d\x00\x01\x00";
        let cfg = build_engine_config(&EngineConfigOptions::runtime(false)).unwrap();
        let engine = Engine::new(&cfg).unwrap();
        let component = Component::new(&engine, EMPTY_COMPONENT).unwrap();
        let linker = Linker::new(&engine);
        let mut store = Store::new(&engine, ());
        let instance = linker.instantiate(&mut store, &component).unwrap();
        assert!(
            probe_tick_batch_extension(&mut store, &instance, "legacy").is_none(),
            "component without beichenmc:tick-batch export must cleanly probe None"
        );
        assert!(
            probe_hot_restart_extension(&mut store, &instance, "legacy").is_none(),
            "component without beichenmc:hot-restart export must cleanly probe None"
        );
    }

    #[test]
    fn hot_restart_sanitize_roundtrips_in_order_and_bounds_each_edge() {
        // Save -> sanitize -> restore-selection roundtrip: kept entries are
        // byte-identical and in save order; empty blobs are valid state.
        let saved: Vec<(String, Vec<u8>)> = vec![
            ("alpha".into(), b"a-state".to_vec()),
            ("beta".into(), Vec::new()),
            ("gamma".into(), vec![7u8; MAX_PLUGIN_HOT_STATE_BYTES]),
        ];
        let clean = sanitize_plugin_hot_states(saved.clone());
        assert_eq!(clean, saved, "valid save output must survive sanitization unchanged");
        for (id, state) in &clean {
            assert_eq!(
                plugin_hot_state_for(&clean, id).map(|b| b.to_vec()),
                Some(state.clone()),
                "restore lookup for {id} must return the exact saved bytes"
            );
        }
        assert_eq!(plugin_hot_state_for(&clean, "missing"), None);
        assert_eq!(plugin_hot_state_for(&clean, ""), None);

        // Empty id and an oversized blob are dropped; a valid entry after
        // an oversized entry for the same id is NOT shadowed by it.
        let messy: Vec<(String, Vec<u8>)> = vec![
            (String::new(), b"nobody".to_vec()),
            ("alpha".into(), vec![0u8; MAX_PLUGIN_HOT_STATE_BYTES + 1]),
            ("alpha".into(), b"real-alpha".to_vec()),
        ];
        assert_eq!(
            sanitize_plugin_hot_states(messy.clone()),
            vec![("alpha".to_string(), b"real-alpha".to_vec())]
        );
        assert_eq!(
            plugin_hot_state_for(&messy, "alpha"),
            Some(&b"real-alpha"[..]),
            "oversized first entry must not shadow the valid second entry"
        );
    }

    #[test]
    fn hot_restart_first_valid_entry_wins_and_aggregate_caps_apply() {
        // Duplicate ids: first valid entry wins on both paths.
        let dup: Vec<(String, Vec<u8>)> = vec![
            ("alpha".into(), b"first".to_vec()),
            ("alpha".into(), b"second".to_vec()),
            ("beta".into(), b"beta".to_vec()),
        ];
        assert_eq!(
            sanitize_plugin_hot_states(dup.clone()),
            vec![
                ("alpha".to_string(), b"first".to_vec()),
                ("beta".to_string(), b"beta".to_vec()),
            ]
        );
        assert_eq!(plugin_hot_state_for(&dup, "alpha"), Some(&b"first"[..]));

        // Entry-count cap: only the first MAX_PLUGIN_HOT_STATES survive, in order.
        let many: Vec<(String, Vec<u8>)> = (0..MAX_PLUGIN_HOT_STATES + 3)
            .map(|i| (format!("p{i}"), vec![i as u8]))
            .collect();
        let clean = sanitize_plugin_hot_states(many);
        assert_eq!(clean.len(), MAX_PLUGIN_HOT_STATES);
        assert_eq!(clean.first().unwrap().0, "p0");
        assert_eq!(clean.last().unwrap().0, format!("p{}", MAX_PLUGIN_HOT_STATES - 1));

        // Aggregate cap: entries that fit exactly stay; the entry that would
        // cross the total is dropped, a later small entry still fits.
        let chunk = MAX_PLUGIN_HOT_STATE_BYTES; // 4 MiB; 16 of them == 64 MiB cap
        let mut agg: Vec<(String, Vec<u8>)> = (0..MAX_PLUGIN_HOT_STATES_TOTAL_BYTES / chunk)
            .map(|i| (format!("big{i}"), vec![1u8; chunk]))
            .collect();
        agg.push(("overflow".into(), vec![2u8; chunk]));
        agg.push(("small".into(), vec![3u8; 8]));
        // The exact-fit prefix already consumes the whole aggregate, so the
        // small tail is dropped too; shrink one entry to leave headroom and
        // confirm the small tail (not the oversized-for-remaining chunk) fits.
        agg[0].1 = vec![1u8; chunk - 8];
        agg.push(("tail".into(), vec![4u8; 8]));
        let clean = sanitize_plugin_hot_states(agg);
        let mut expected_ids: Vec<String> = (0..MAX_PLUGIN_HOT_STATES_TOTAL_BYTES / chunk)
            .map(|i| format!("big{i}"))
            .collect();
        expected_ids.push("small".to_string());
        assert_eq!(
            clean.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
            expected_ids,
            "exact-fit entries and the fitting small tail are kept in order; the crossing chunk is dropped"
        );
    }

    #[test]
    fn capped_output_pipe_dirty_fast_path_and_cap_enforcement() {
        use wasmtime_wasi::p2::{OutputStream, StreamError};

        let mut pipe = CappedOutputPipe::new(10);
        // Quiet fast-path returns None without locking.
        assert!(pipe.take_if_dirty().is_none());
        assert_eq!(pipe.check_write().unwrap(), 10);

        pipe.write(bytes::Bytes::from_static(b"hello")).unwrap();
        assert_eq!(pipe.take_if_dirty().as_deref(), Some(&b"hello"[..]));
        // Subsequent drain is quiet again and does not retain/re-clone old bytes.
        assert!(pipe.take_if_dirty().is_none());
        assert_eq!(pipe.check_write().unwrap(), 5);

        pipe.write(bytes::Bytes::from_static(b"12345")).unwrap();
        assert_eq!(pipe.take_if_dirty().as_deref(), Some(&b"12345"[..]));
        assert!(matches!(pipe.check_write(), Err(StreamError::Closed)));
        assert!(matches!(
            pipe.write(bytes::Bytes::from_static(b"!")),
            Err(StreamError::Trap(_))
        ));
    }

    #[test]
    fn scheduler_next_due_tick_fast_skip_ordering_and_reschedule() {
        let mut sched = Scheduler::default();
        assert_eq!(sched.next_due_tick, u64::MAX);
        // Empty fast-skip.
        assert!(sched.take_due().is_empty());
        assert_eq!(sched.tick, 1);

        // Schedule tasks at ticks 3 (one-shot id 2), 3 (timer id 1 period 2), and 5 (one-shot id 0).
        sched.tasks.push(Task { plugin: 1, id: 2, due: 3, period: None });
        sched.tasks.push(Task { plugin: 0, id: 1, due: 3, period: Some(2) });
        sched.tasks.push(Task { plugin: 2, id: 0, due: 5, period: None });
        sched.recompute_next_due();
        assert_eq!(sched.next_due_tick, 3);

        // Tick 2: fast skip (< next_due_tick).
        assert!(sched.take_due().is_empty());
        assert_eq!(sched.tick, 2);

        // Tick 3: both tasks fire in (id, plugin) order -> (0, 1) then (1, 2).
        // Timer reschedules to tick 5; one-shot leaves.
        assert_eq!(sched.take_due(), vec![(0, 1), (1, 2)]);
        assert_eq!(sched.next_due_tick, 5);
        assert_eq!(sched.tasks.len(), 2);

        // Tick 4: fast skip.
        assert!(sched.take_due().is_empty());

        // Tick 5: id 0 (plugin 2) before id 1 (plugin 0); timer reschedules to tick 7.
        assert_eq!(sched.take_due(), vec![(2, 0), (0, 1)]);
        assert_eq!(sched.next_due_tick, 7);
        assert_eq!(sched.tasks.len(), 1);
    }

    #[test]
    fn busy_tick_delays_only_opted_in_upkeep_once_and_keeps_cadence() {
        let mut s = Scheduler::default();
        for (plugin, id, period) in [(0, 0, Some(3)), (0, 1, None), (0, 2, Some(1)), (1, 0, Some(3))] {
            s.tasks.push(Task { plugin, id, due: 1, period });
        }
        s.recompute_next_due();
        let busy = |plugin| plugin == 0;
        assert_eq!(s.take_due_if_busy(busy), vec![(1, 0), (0, 1), (0, 2)]);
        assert_eq!(s.take_due_if_busy(busy), vec![(0, 0), (0, 2)]);
        assert_eq!(s.take_due(), vec![(0, 2)]);
        assert_eq!(s.take_due(), vec![(0, 0), (1, 0), (0, 2)]);
    }

    #[test]
    fn guest_guard_toggles_in_guest_flag() {
        let flag = AtomicBool::new(false);
        {
            let _guard = GuestGuard::enter(&flag);
            assert!(flag.load(Ordering::Acquire));
        }
        assert!(!flag.load(Ordering::Acquire));
    }

    #[cfg(feature = "compiler")]
    #[test]
    fn runtime_engine_without_compiler_deserializes_cwasm_and_matches_compat_key() {
        const EMPTY_COMPONENT: &[u8] = b"\0asm\x0d\x00\x01\x00";
        let dir = temp_dir("runtime-no-compiler");

        // Precompile with compiler_engine_config (parallel_compilation=false).
        let compile_cfg = compiler_engine_config(&EngineConfigOptions::runtime(false)).unwrap();
        let compile_engine = Engine::new(&compile_cfg).unwrap();
        assert_eq!(
            compat_key(&compile_engine),
            compat_key_for(false).unwrap(),
            "runtime compat_key_for must match precompile_files compiler engine"
        );
        let compiled = compile_engine.precompile_component(EMPTY_COMPONENT).unwrap();
        drop(compile_engine);

        let cwasm = dir.join("empty.cwasm");
        write_artifact(&cwasm, &compiled).unwrap();
        record_manifest_artifact(&dir, &cwasm, &compiled).unwrap();

        // Runtime engine has enable_compiler(false) and must deserialize cleanly.
        let rt_cfg = runtime_engine_config(&EngineConfigOptions::runtime(false)).unwrap();
        let rt_engine = Engine::new(&rt_cfg).unwrap();
        let component = deserialize_verified_cwasm(&rt_engine, &cwasm, "empty")
            .expect("runtime engine with compiler disabled must load verified .cwasm");
        drop(component);

        // Also verify exact compat_key parity with default address-map / unwind-info
        // settings so existing `.compiled/*.cwasm` caches hit without recompiling.
        let mut legacy_cfg = build_engine_config(&EngineConfigOptions::runtime(false)).unwrap();
        legacy_cfg.generate_address_map(true);
        legacy_cfg.native_unwind_info(true);
        let legacy_engine = Engine::new(&legacy_cfg).unwrap();
        assert_eq!(
            compat_key(&legacy_engine),
            compat_key_for(false).unwrap(),
            "compat_key_for must stay identical to default address-map/unwind-info .cwasm caches"
        );
        let legacy_compiled = legacy_engine.precompile_component(EMPTY_COMPONENT).unwrap();
        let legacy_cwasm = dir.join("legacy.cwasm");
        write_artifact(&legacy_cwasm, &legacy_compiled).unwrap();
        record_manifest_artifact(&dir, &legacy_cwasm, &legacy_compiled).unwrap();
        let legacy_comp = deserialize_verified_cwasm(&rt_engine, &legacy_cwasm, "legacy")
            .expect("runtime engine must load existing .cwasm cleanly");
        drop(legacy_comp);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "compiler")]
    #[test]
    fn runtime_engine_deserializes_speed_and_size_and_checks_strip_unwind() {
        const EMPTY_COMPONENT: &[u8] = b"\0asm\x0d\x00\x01\x00";
        let dir = temp_dir("opt-level-strip-unwind");

        let rt_cfg = runtime_engine_config(&EngineConfigOptions::runtime(false)).unwrap();
        let rt_engine = Engine::new(&rt_cfg).unwrap();

        // 1. `--opt-level speed-and-size` MUST deserialize cleanly on the default runtime Engine.
        let size_cfg = compiler_engine_config(&EngineConfigOptions {
            opt_level: CompileOptLevel::SpeedAndSize,
            ..EngineConfigOptions::runtime(false)
        })
        .unwrap();
        let size_engine = Engine::new(&size_cfg).unwrap();
        let size_compiled = size_engine.precompile_component(EMPTY_COMPONENT).unwrap();
        drop(size_engine);
        let size_cwasm = dir.join("size.cwasm");
        write_artifact(&size_cwasm, &size_compiled).unwrap();
        record_manifest_artifact(&dir, &size_cwasm, &size_compiled).unwrap();
        let size_comp = deserialize_verified_cwasm(&rt_engine, &size_cwasm, "size")
            .expect("runtime engine must deserialize SpeedAndSize .cwasm cleanly");
        drop(size_comp);

        // 2. `--strip-unwind` test against default runtime Engine AND matching runtime Engine.
        let strip_opts = EngineConfigOptions {
            strip_unwind: true,
            ..EngineConfigOptions::runtime(false)
        };
        let strip_cfg = compiler_engine_config(&strip_opts).unwrap();
        let strip_engine = Engine::new(&strip_cfg).unwrap();
        let strip_compiled = strip_engine.precompile_component(EMPTY_COMPONENT).unwrap();
        drop(strip_engine);
        let strip_cwasm = dir.join("strip.cwasm");
        write_artifact(&strip_cwasm, &strip_compiled).unwrap();
        record_manifest_artifact(&dir, &strip_cwasm, &strip_compiled).unwrap();
        let strip_res = deserialize_verified_cwasm(&rt_engine, &strip_cwasm, "strip");
        assert!(
            strip_res.is_ok(),
            "runtime engine must deserialize --strip-unwind .cwasm cleanly: {:?}",
            strip_res.err()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scheduler_timer_stagger_spreads_periodic_plugins_and_preserves_plugin_zero() {
        let mut sched = Scheduler::default();
        // Simulate 4 plugins registering a `delay = 20, period = 20` timer at tick 0.
        for plugin_idx in 0..4usize {
            let period = 20u32;
            let delay_ticks = 20u32;
            let stagger = if period >= 10 && delay_ticks == period {
                (plugin_idx as u64) % (period as u64)
            } else {
                0
            };
            let due = sched.tick + delay_ticks as u64 + stagger;
            sched.tasks.push(Task {
                plugin: plugin_idx,
                id: 0,
                due,
                period: Some(period),
            });
            sched.next_due_tick = sched.next_due_tick.min(due);
        }
        // Ticks 1..19: nothing due.
        for _ in 1..20 {
            assert!(sched.take_due().is_empty());
        }
        // Ticks 20, 21, 22, 23: each plugin fires on its own staggered tick, starting with plugin 0 at exact tick 20.
        assert_eq!(sched.take_due(), vec![(0, 0)]);
        assert_eq!(sched.take_due(), vec![(1, 0)]);
        assert_eq!(sched.take_due(), vec![(2, 0)]);
        assert_eq!(sched.take_due(), vec![(3, 0)]);
    }

    #[test]
    fn manifest_index_and_batch_record_work() {
        let dir = temp_dir("manifest-batch");
        let a = dir.join("a.cwasm");
        let b = dir.join("b.cwasm");
        write_artifact(&a, b"payload-a").unwrap();
        write_artifact(&b, b"payload-b").unwrap();
        let ha = sha256_hex(b"payload-a");
        let hb = sha256_hex(b"payload-b");
        record_manifest_artifacts_batch(&dir, &[(&a, ha.as_str()), (&b, hb.as_str())]).unwrap();

        let idx = ManifestIndex::load(&dir);
        assert_eq!(idx.len(), 2);
        assert_eq!(idx.get("a.cwasm"), Some(ha.as_str()));
        assert_eq!(idx.get("b.cwasm"), Some(hb.as_str()));
        assert!(verify_manifest_artifact_with_index(&dir, &a, &idx).is_ok());
        assert!(verify_manifest_artifact_with_index(&dir, &b, &idx).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "compiler")]
    #[test]
    fn prewarm_bundle_warms_and_reuses_cached_components() {
        const EMPTY_COMPONENT: &[u8] = b"\0asm\x0d\x00\x01\x00";
        let dir = temp_dir("prewarm-bundle");
        let cache = dir.join(".compiled");
        let p1 = dir.join("one.wasm");
        let p2 = dir.join("two.wasm");
        std::fs::write(&p1, EMPTY_COMPONENT).unwrap();
        std::fs::write(&p2, EMPTY_COMPONENT).unwrap();

        // Cold prewarm compiles both and returns both deserialized components.
        let cold = prewarm_bundle(&dir, &cache, &[p1.clone(), p2.clone()], false).unwrap();
        assert_eq!(cold.cache_hits, 0);
        assert_eq!(cold.cache_misses, 2);
        assert_eq!(cold.components.len(), 2);
        drop(cold);

        // Warm prewarm hits cache for both (zero compiles, parallel deserialize).
        let warm = prewarm_bundle(&dir, &cache, &[p1.clone(), p2.clone()], false).unwrap();
        assert_eq!(warm.cache_hits, 2);
        assert_eq!(warm.cache_misses, 0);
        assert_eq!(warm.components.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "compiler")]
    #[test]
    fn bot_wit_extension_links_optionally_and_preserves_compat_key() {
        const EMPTY_COMPONENT: &[u8] = b"\0asm\x0d\x00\x01\x00";
        struct BotStub;
        impl bot_wit::Host for BotStub {
            fn spawn(
                &mut self,
                _: bot_wit::BotProfile,
                _: String,
                _: bot_wit::Vec3,
                _: f32,
                _: f32,
            ) -> wasmtime::Result<Option<String>> {
                Ok(None)
            }
            fn despawn(&mut self, _: String) -> wasmtime::Result<bool> { Ok(false) }
            fn is_bot(&mut self, _: String) -> wasmtime::Result<bool> { Ok(false) }
            fn set_input(&mut self, _: String, _: bot_wit::BotInput) -> wasmtime::Result<bool> { Ok(false) }
            fn attack(&mut self, _: String, _: i32) -> wasmtime::Result<bool> { Ok(false) }
            fn use_item(&mut self, _: String, _: u8) -> wasmtime::Result<bool> { Ok(false) }
            fn release_use_item(&mut self, _: String) -> wasmtime::Result<bool> { Ok(false) }
            fn use_item_on(
                &mut self,
                _: String,
                _: bot_wit::BlockPos,
                _: u8,
                _: bot_wit::Vec3,
                _: u8,
            ) -> wasmtime::Result<bool> {
                Ok(false)
            }
            fn select_slot(&mut self, _: String, _: u8) -> wasmtime::Result<bool> { Ok(false) }
            fn swap_offhand(&mut self, _: String) -> wasmtime::Result<bool> { Ok(false) }
            fn swap_slots(&mut self, _: String, _: u8, _: u8) -> wasmtime::Result<bool> { Ok(false) }
            fn get_combat_state(&mut self, _: String) -> wasmtime::Result<Option<bot_wit::CombatState>> {
                Ok(None)
            }
            fn nearby_entities(
                &mut self,
                _: String,
                _: bot_wit::Vec3,
                _: f64,
            ) -> wasmtime::Result<Vec<bot_wit::NearbyEntity>> {
                Ok(Vec::new())
            }
            fn raycast(
                &mut self,
                _: String,
                _: bot_wit::Vec3,
                _: bot_wit::Vec3,
                _: f64,
            ) -> wasmtime::Result<Option<bot_wit::RaycastHit>> {
                Ok(None)
            }
            fn pathfind(
                &mut self,
                _: String,
                _: bot_wit::BlockPos,
                _: bot_wit::BlockPos,
                _: u32,
            ) -> wasmtime::Result<Vec<bot_wit::BlockPos>> {
                Ok(Vec::new())
            }
            fn estimate_explosion_damage(
                &mut self,
                _: String,
                _: bot_wit::Vec3,
                _: f32,
                _: String,
            ) -> wasmtime::Result<f32> {
                Ok(0.0)
            }
            fn set_slot_potion(&mut self, _: String, _: u8, _: String) -> wasmtime::Result<bool> {
                Ok(false)
            }
            fn has_effect(&mut self, _: String, _: String) -> wasmtime::Result<bool> {
                Ok(false)
            }
        }

        let cfg = compiler_engine_config(&EngineConfigOptions::runtime(false)).unwrap();
        let engine = Engine::new(&cfg).unwrap();
        let key_before = compat_key(&engine);
        let component = Component::new(&engine, EMPTY_COMPONENT).unwrap();
        let mut linker = Linker::<BotStub>::new(&engine);
        bot_wit::add_to_linker::<BotStub, HasSelf<BotStub>>(&mut linker, |s| s)
            .expect("register optional beichenmc:bot@0.1.0 in linker");
        let mut store = Store::new(&engine, BotStub);
        // Existing components that do not import `beichenmc:bot@0.1.0` still instantiate cleanly.
        let _instance = linker.instantiate(&mut store, &component).unwrap();
        assert_eq!(compat_key(&engine), key_before);
    }

    #[test]
    fn portal_handler_and_damage_receipt_version_tracking() {
        struct State {
            enabled_kinds: Arc<[EventKind]>,
            enabled_kind_mask: u128,
            unbatched_kind_mask: u128,
            has_tick_batch: bool,
            has_block_physics: bool,
            has_damage_receipts: bool,
            has_enchant_offers: bool,
            has_lunge_cooldown: bool,
            portal_handlers: Vec<(usize, u64, u32)>,
            portal_handler_version: u64,
            listen_version: u64,
        }
        impl State {
            fn recompute(
                &mut self,
                handlers: &[Handler],
                muted: &[(usize, EventKind)],
                metas: &[Option<PluginListenMeta>],
            ) {
                let mut snap = ListenSnapshot {
                    enabled_kinds: &mut self.enabled_kinds,
                    enabled_kind_mask: &mut self.enabled_kind_mask,
                    unbatched_kind_mask: &mut self.unbatched_kind_mask,
                    has_tick_batch: &mut self.has_tick_batch,
                    has_block_physics: &mut self.has_block_physics,
                    has_damage_receipts: &mut self.has_damage_receipts,
                    has_enchant_offers: &mut self.has_enchant_offers,
                    has_lunge_cooldown: &mut self.has_lunge_cooldown,
                    portal_handlers: &mut self.portal_handlers,
                    portal_handler_version: &mut self.portal_handler_version,
                    listen_version: &mut self.listen_version,
                };
                recompute_listen_snapshot(
                    &mut snap,
                    handlers,
                    muted,
                    metas.len(),
                    |i| metas.get(i).copied().flatten(),
                    false,
                );
            }
        }

        let mut st = State {
            enabled_kinds: Arc::from(Vec::new()),
            enabled_kind_mask: 0,
            unbatched_kind_mask: 0,
            has_tick_batch: false,
            has_block_physics: false,
            has_damage_receipts: false,
            has_enchant_offers: false,
            has_lunge_cooldown: false,
            portal_handlers: Vec::new(),
            portal_handler_version: 1,
            listen_version: 1,
        };

        let h_p0 = Handler {
            plugin: 0,
            kind: EventKind::PlayerPortal,
            priority: Priority::Normal,
            ignore_cancelled: false,
            id: 0,
            listening: true,
        };
        let mut metas = vec![
            Some(PluginListenMeta {
                enabled: true,
                load_gen: 1,
                has_tick_batch: false,
                has_block_physics: false,
                has_damage_receipts: false,
                has_enchant_offers: false,
                has_lunge_cooldown: false,
            }),
            None,
        ];

        // 1. First PlayerPortal plugin enabled: bumps both portal_handler_version and listen_version.
        st.recompute(&[h_p0], &[], &metas);
        assert_eq!(st.enabled_kinds.as_ref(), &[EventKind::PlayerPortal]);
        assert_eq!(st.portal_handler_version, 2);
        assert_eq!(st.listen_version, 2);

        // No-op recompute must NOT bump versions.
        st.recompute(&[h_p0], &[], &metas);
        assert_eq!(st.portal_handler_version, 2);
        assert_eq!(st.listen_version, 2);

        // 2. Adding a SECOND PlayerPortal plugin while EventKind::PlayerPortal stays enabled
        //    MUST bump both portal_handler_version and listen_version!
        let h_p1 = Handler {
            plugin: 1,
            kind: EventKind::PlayerPortal,
            priority: Priority::Normal,
            ignore_cancelled: false,
            id: 0,
            listening: true,
        };
        metas[1] = Some(PluginListenMeta {
            enabled: true,
            load_gen: 2,
            has_tick_batch: false,
            has_block_physics: false,
            has_damage_receipts: false,
            has_enchant_offers: false,
            has_lunge_cooldown: false,
        });
        st.recompute(&[h_p0, h_p1], &[], &metas);
        assert_eq!(st.enabled_kinds.as_ref(), &[EventKind::PlayerPortal]);
        assert_eq!(st.portal_handler_version, 3, "second PlayerPortal plugin must bump portal version");
        assert_eq!(st.listen_version, 3, "second PlayerPortal plugin must bump listen version");

        // 3. Dynamically muting plugin 1's PlayerPortal handler while plugin 0 still listens
        //    MUST bump both versions even though EventKind::PlayerPortal stays in enabled_kinds.
        st.recompute(&[h_p0, h_p1], &[(1, EventKind::PlayerPortal)], &metas);
        assert_eq!(st.enabled_kinds.as_ref(), &[EventKind::PlayerPortal]);
        assert_eq!(st.portal_handler_version, 4);
        assert_eq!(st.listen_version, 4);

        // 4. Reloading plugin 0 in-place (same slot 0, same handler id 0, incremented load_gen)
        //    MUST bump both versions.
        metas[0].as_mut().unwrap().load_gen = 3;
        st.recompute(&[h_p0, h_p1], &[(1, EventKind::PlayerPortal)], &metas);
        assert_eq!(st.portal_handler_version, 5, "in-place reload must bump portal version");
        assert_eq!(st.listen_version, 5, "in-place reload must bump listen version");

        // 5. Enabling damage_receipts without changing enabled_kinds MUST bump listen_version
        //    (so DamageCommitted is published immediately) without bumping portal_handler_version.
        metas[0].as_mut().unwrap().has_damage_receipts = true;
        st.recompute(&[h_p0, h_p1], &[(1, EventKind::PlayerPortal)], &metas);
        assert!(st.has_damage_receipts);
        assert_eq!(st.portal_handler_version, 5);
        assert_eq!(st.listen_version, 6, "damage_receipts change must bump listen_version");

        // 6. Disabling block_physics / damage_receipts plugin bumps listen_version.
        metas[0].as_mut().unwrap().has_damage_receipts = false;
        metas[0].as_mut().unwrap().has_block_physics = true;
        st.recompute(&[h_p0, h_p1], &[(1, EventKind::PlayerPortal)], &metas);
        assert!(!st.has_damage_receipts && st.has_block_physics);
        assert_eq!(st.listen_version, 7);

        // 7. Enabling enchant_offers without changing enabled_kinds MUST bump
        //    listen_version (so EnchantOffers is published immediately).
        metas[0].as_mut().unwrap().has_enchant_offers = true;
        st.recompute(&[h_p0, h_p1], &[(1, EventKind::PlayerPortal)], &metas);
        assert!(st.has_enchant_offers);
        assert_eq!(st.portal_handler_version, 5);
        assert_eq!(
            st.listen_version, 8,
            "enchant_offers change must bump listen_version"
        );

        // 8. Enabling lunge_cooldown without changing enabled_kinds MUST bump
        //    listen_version without bumping portal_handler_version.
        metas[0].as_mut().unwrap().has_lunge_cooldown = true;
        st.recompute(&[h_p0, h_p1], &[(1, EventKind::PlayerPortal)], &metas);
        assert!(st.has_lunge_cooldown);
        assert_eq!(st.portal_handler_version, 5);
        assert_eq!(
            st.listen_version, 9,
            "lunge_cooldown change must bump listen_version"
        );
    }
}
