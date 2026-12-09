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
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;

/// The wall-clock safety cap, as a multiple of the CPU call budget (see `StoreData`). A wasm guest can only hang
/// by burning CPU (caught by the CPU budget); its blocking calls are host imports, which are excluded from both
/// clocks. So this cap guards nothing the CPU budget misses, and at 10× it trapped a healthy guest that used 34 ms
/// of CPU and waited ~1 s of wall time under saturation. 100× is still a hard backstop.
const WALL_SAFETY_FACTOR: u32 = 100;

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
}

impl<'a> EngineConfigOptions<'a> {
    /// Runtime configuration for [`PluginHost`].
    pub const fn runtime(fuel: bool) -> Self {
        Self {
            fuel,
            target: None,
            target_cpu: None,
            allow_perf_map: true,
        }
    }

    /// Unified configuration for `beichenmc:anticheat@0.1.0` guests (unmetered, epoch-interrupted).
    pub const fn anticheat() -> Self {
        Self {
            fuel: false,
            target: None,
            target_cpu: None,
            allow_perf_map: false,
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
    // Enable Cranelift cross-module & intra-module function inlining so
    // Component Model adapter calls inline away in `.cwasm` AOT output.
    // Set unconditionally (even when `compiler` is disabled) because Wasmtime
    // serializes `tunables.inlining` and checks it on `.cwasm` deserialization.
    config.compiler_inlining(wasmtime::Inlining::Yes);
    #[cfg(feature = "compiler")]
    {
        config.cranelift_opt_level(wasmtime::OptLevel::Speed);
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

fn engine_config(fuel: bool) -> wasmtime::Result<Config> {
    build_engine_config(&EngineConfigOptions::runtime(fuel))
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

/// Read `<dir>/manifest.txt` as `artifact file name -> lowercase SHA-256 hex`.
/// Missing, unreadable, or malformed lines are skipped so untrusted entries never verify.
pub fn read_manifest(dir: &Path) -> std::collections::BTreeMap<String, String> {
    let _guard = MANIFEST_LOCK.lock();
    read_manifest_unlocked(dir)
}

/// Record `artifact` (whose bytes are `bytes`) in `<dir>/manifest.txt` atomically.
/// Entries for files no longer present in `dir` are pruned. Returns the recorded SHA-256 hex.
pub fn record_manifest_artifact(
    dir: &Path,
    artifact: &Path,
    bytes: &[u8],
) -> std::io::Result<String> {
    let name = artifact
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| std::io::Error::other("artifact has no file name"))?
        .to_owned();
    let digest = sha256_hex(bytes);
    let _guard = MANIFEST_LOCK.lock();
    let mut manifest = read_manifest_unlocked(dir);
    manifest.retain(|n, _| dir.join(n).is_file());
    manifest.insert(name, digest.clone());
    let mut text = String::new();
    for (n, hash) in &manifest {
        text.push_str(hash);
        text.push_str("  ");
        text.push_str(n);
        text.push('\n');
    }
    write_artifact(&dir.join(MANIFEST_FILE), text.as_bytes())?;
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

/// Open `artifact` once with `O_NOFOLLOW`, verify its SHA-256 against `<dir>/manifest.txt`,
/// and return the exact verified bytes so deserialization has zero open-close-open TOCTOU window.
fn read_verified_manifest_artifact(
    dir: &Path,
    artifact: &Path,
) -> Result<Vec<u8>, ArtifactVerifyError> {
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
    let recorded = {
        let _guard = MANIFEST_LOCK.lock();
        read_manifest_unlocked(dir).remove(name)
    };
    let Some(expected) = recorded else {
        return Err(ArtifactVerifyError::MissingFromManifest);
    };
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut bytes).map_err(ArtifactVerifyError::Io)?;
    let actual = sha256_hex(&bytes);
    if actual != expected {
        return Err(ArtifactVerifyError::HashMismatch { expected, actual });
    }
    Ok(bytes)
}

/// Verify that `artifact` exists (non-symlink) and its SHA-256 matches `<dir>/manifest.txt`.
pub fn verify_manifest_artifact(dir: &Path, artifact: &Path) -> Result<(), ArtifactVerifyError> {
    read_verified_manifest_artifact(dir, artifact).map(|_| ())
}

#[cfg(feature = "compiler")]
fn verified_artifact(dir: &Path, artifact: &Path) -> bool {
    match verify_manifest_artifact(dir, artifact) {
        Ok(()) => true,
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

/// Verify `cwasm_path` against `<parent>/manifest.txt` from a single `O_NOFOLLOW` handle
/// and deserialize directly from the verified bytes (eliminating open-close-open TOCTOU).
pub(crate) fn deserialize_verified_cwasm(
    engine: &Engine,
    cwasm_path: &Path,
    label: &str,
) -> wasmtime::Result<Component> {
    let dir = match cwasm_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let bytes = match read_verified_manifest_artifact(dir, cwasm_path) {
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
/// per-file errors never abort the batch. Ordering is sequential — wasmtime
/// already spreads one component's compile over the rayon pool.
#[cfg(feature = "compiler")]
pub fn precompile_files(
    dir: &Path,
    files: &[PathBuf],
    fuel: bool,
) -> Vec<(PathBuf, wasmtime::Result<bool>)> {
    let engine = match engine_config(fuel).and_then(|cfg| Engine::new(&cfg)) {
        Ok(e) => e,
        Err(e) => {
            return files
                .iter()
                .map(|f| {
                    (
                        f.clone(),
                        Err(wasmtime::Error::msg(format!("precompile engine: {e:#}"))),
                    )
                })
                .collect();
        }
    };
    let compat = compat_key(&engine);
    files
        .iter()
        .map(|file| {
            let name = file
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "plugin".into());
            let result = (|| -> wasmtime::Result<bool> {
                let bytes = std::fs::read(file)?;
                let artifact = artifact_path(dir, &name, &bytes, compat);
                if verified_artifact(dir, &artifact) {
                    return Ok(false);
                }
                let compiled = engine.precompile_component(&bytes)?;
                write_artifact(&artifact, &compiled)?;
                record_manifest_artifact(dir, &artifact, &compiled)?;
                gc_artifacts(dir, &name, &artifact);
                Ok(true)
            })();
            (file.clone(), result)
        })
        .collect()
}
use std::time::Duration;

use parking_lot::Mutex;

use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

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

use arena::beichenmc::arena::arena as arena_wit;
use bedrock::beichenmc::bedrock::host as bedrock_wit;
use bedrock::beichenmc::bedrock::types as bedrock_types_wit;
use gui_context::beichenmc::gui_context::gui_context as gui_context_wit;
use item_meta::beichenmc::item_meta::item_meta as item_meta_wit;
use runtime_tuning::beichenmc::runtime_tuning::runtime_tuning as runtime_tuning_wit;
use team_nametag::beichenmc::team_nametag::team_nametag as team_nametag_wit;
use udp::beichenmc::udp::udp as udp_wit;
use world_nbt::beichenmc::world_nbt::world_nbt as world_nbt_wit;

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
    + arena_wit::Host
    + bedrock_wit::Host
    + bedrock_types_wit::Host
    + item_meta_wit::Host
    + runtime_tuning_wit::Host
    + team_nametag_wit::Host
    + udp_wit::Host
    + world_nbt_wit::Host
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
        + arena_wit::Host
        + bedrock_wit::Host
        + bedrock_types_wit::Host
        + item_meta_wit::Host
        + runtime_tuning_wit::Host
        + team_nametag_wit::Host
        + udp_wit::Host
        + world_nbt_wit::Host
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
            epoch_tick: Duration::from_millis(1),
            call_budget: Duration::from_millis(25),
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

#[derive(Debug, Default)]
struct Scheduler {
    tasks: Vec<Task>,
    /// Per-plugin next task id.
    next_id: HashMap<usize, u32>,
    tick: u64,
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
    stdout_pipe: MemoryOutputPipe,
    stderr_pipe: MemoryOutputPipe,
    stdout_read: usize,
    stderr_read: usize,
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
    /// (or eagerly at `arm` when profiling or when `budget <= 2ms`); `call_start` snapshots the call's start;
    /// `host_wall` is the sum of the outermost host-import windows (`host_started` is the open one; `host_depth`
    /// tracks nested guest round-trips from host code); `budget` is the guest-only grant.
    call_cpu_start: Option<(Duration, Duration)>,
    call_start: std::time::Instant,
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
    /// `MemoryOutputPipe` is append-only and capped; we track a read offset.
    fn drain_stdio(&mut self) {
        for is_err in [false, true] {
            let (read, buf) = if is_err {
                (&mut self.stderr_read, self.stderr_pipe.contents())
            } else {
                (&mut self.stdout_read, self.stdout_pipe.contents())
            };
            if buf.len() <= *read {
                continue;
            }
            let chunk = String::from_utf8_lossy(&buf[*read..]);
            let chunk = chunk.trim_end().to_owned();
            *read = buf.len();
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
        Ok(id)
    }

    fn run_task_timer(&mut self, delay_ticks: u32, period_ticks: u32) -> wasmtime::Result<u32> {
        let mut sched = self.scheduler.lock();
        let id = sched.next_id.entry(self.plugin_idx).or_insert(0);
        let id = *id;
        *sched.next_id.get_mut(&self.plugin_idx).unwrap() = id + 1;
        let due = sched.tick + delay_ticks as u64;
        sched.tasks.push(Task {
            plugin: self.plugin_idx,
            id,
            due,
            period: Some(period_ticks.max(1)),
        });
        Ok(id)
    }

    fn cancel_task(&mut self, task: u32) -> wasmtime::Result<()> {
        let mut sched = self.scheduler.lock();
        sched
            .tasks
            .retain(|t| !(t.plugin == self.plugin_idx && t.id == task));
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
    name: String,
    file: PathBuf,
    enabled: bool,
    calls: u64,
    traps: u64,
    /// Per-plugin [`Limits`] (manifest `[limits]`); every guest call arms
    /// the store with these, not the host defaults.
    limits: Limits,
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
    /// Sorted by `(priority, plugin load order, registration order)`.
    handlers: Vec<Handler>,
    /// Enabled, unmuted handlers grouped by `(kind_index, band_index)` in dispatch order.
    active_handlers: Vec<Handler>,
    /// O(1) `[pre, mid, monitor]` slice ranges into `active_handlers`, indexed by `events::kind_index`.
    kind_bands: Vec<[std::ops::Range<usize>; 3]>,
    /// Bitmask (`1u128 << kind_index`) of kinds in `enabled_kinds` for O(1) `has_enabled_handler`.
    enabled_kind_mask: u128,
    /// Monotonic counter bumped whenever `enabled_kinds` changes (so `Plugins::publish_listen` skips no-ops).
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
        let cfg = engine_config(limits.fuel_per_call.is_some())?;
        let engine = Engine::new(&cfg)?;
        #[cfg(feature = "compiler")]
        let compat = compat_key(&engine);

        type S<C> = StoreData<C>;
        let mut linker = Linker::<StoreData<C>>::new(&engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker)?;
        // Host bookkeeping interfaces: registered against the store data
        // itself.
        wit::types::add_to_linker::<S<C>, HasSelf<S<C>>>(&mut linker, |d| d)?;
        wit::events::add_to_linker::<S<C>, HasSelf<S<C>>>(&mut linker, |d| d)?;
        wit::scheduler::add_to_linker::<S<C>, HasSelf<S<C>>>(&mut linker, |d| d)?;
        gui_context_wit::add_to_linker::<S<C>, HasSelf<S<C>>>(&mut linker, |d| d)?;
        // Server-facing interfaces: registered against the context.
        arena_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        bedrock_types_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        bedrock_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        item_meta_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        runtime_tuning_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        team_nametag_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        udp_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
        world_nbt_wit::add_to_linker::<S<C>, HasSelf<C>>(&mut linker, |d| &mut d.ctx)?;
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
        let ticker = {
            let engine = engine.clone();
            let stop = ticker_stop.clone();
            let tick = limits.epoch_tick;
            std::thread::Builder::new()
                .name("beichen-plugin-epoch".into())
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(tick);
                        engine.increment_epoch();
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
            handlers: Vec::new(),
            active_handlers: Vec::new(),
            kind_bands: vec![[0..0, 0..0, 0..0]; events::NUM_KINDS],
            enabled_kind_mask: 0,
            listen_version: 1,
            enabled_kinds: Arc::from(Vec::new()),
            muted: Vec::new(),
            muted_dirty,
            newly_disabled: Vec::new(),
            registry: Arc::new(Mutex::new(registry)),
            scheduler: Arc::new(Mutex::new(Scheduler::default())),
            ticker_stop,
            ticker: Some(ticker),
            cache_dir: None,
            vanilla_data_dir: None,
            #[cfg(feature = "compiler")]
            compat,
            cache_hits: 0,
            cache_misses: 0,
        })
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
            let Some(dir) = self.cache_dir.clone() else {
                return Component::from_file(&self.engine, file);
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
            let component = Component::new(&self.engine, &bytes)?;
            if let Ok(compiled) = component.serialize() {
                let stored = write_artifact(&artifact, &compiled)
                    .and_then(|()| record_manifest_artifact(&dir, &artifact, &compiled).map(|_| ()));
                if let Err(e) = stored {
                    tracing::warn!(
                        plugin = %name,
                        artifact = %artifact.display(),
                        "plugin cache write failed: {e}"
                    );
                } else {
                    gc_artifacts(&dir, name, &artifact);
                }
            }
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
                before_disable(&mut p.store.data_mut().ctx);
                Self::arm(&p.limits, &mut p.store, p.limits.call_budget);
                let res = p.bindings.call_on_disable(&mut p.store);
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

    fn load_component_into_slot(
        &mut self,
        plugin_idx: usize,
        file: &Path,
        name: String,
        component: Component,
        limits: Limits,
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

        let stdout_pipe = MemoryOutputPipe::new(limits.stdio_bytes);
        let stderr_pipe = MemoryOutputPipe::new(limits.stdio_bytes);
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

        let ctx = (self.factory)(&name);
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
            stdout_read: 0,
            stderr_read: 0,
            registry: Arc::clone(&self.registry),
            scheduler: Arc::clone(&self.scheduler),
            call_cpu_start: None,
            call_start: std::time::Instant::now(),
            budget: Duration::ZERO,
            host_wall: Duration::ZERO,
            host_depth: 0,
            host_started: None,
        };
        let mut store = Store::new(&self.engine, data);
        store.limiter(|d| &mut d.limits);
        // Guest-only call budget (`Limits::call_budget`). The guest's CPU is the thread's CPU clock, read here at each epoch tick
        // (`thread_cpu_now`), less the wall time of the host-import windows (`host_wall`, which stands in for their CPU, see
        // `StoreData`). A healthy guest that is descheduled is not charged for the time it waited. A stalled or slow import never counts
        // against the guest (`tests/host.rs` `slow_host_import_does_not_consume_the_call_budget`,
        // `many_fast_host_imports_do_not_consume_the_call_budget`). Wall time is kept as a `WALL_SAFETY_FACTOR` × budget safety cap, so a
        // hung guest still traps. Nested guest round-trips from host code (canonical-ABI `realloc`) re-enter wasm through the same
        // transitions, so only the host-side windows are paused.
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
                                d.host_wall += elapsed;
                                stats::record_host_window(elapsed);
                            }
                        }
                    }
                }
                Ok(())
            },
        );
        store.epoch_deadline_callback(move |mut store: wasmtime::StoreContextMut<'_, StoreData<C>>| {
            let d = store.data_mut();
            let guest_wall = d.call_start.elapsed().saturating_sub(d.host_wall);
            let cap = d.budget.saturating_mul(WALL_SAFETY_FACTOR);
            let guest_cpu = match d.call_cpu_start {
                Some((cpu_start, host_at_start)) => thread_cpu_now()
                    .saturating_sub(cpu_start)
                    .saturating_sub(d.host_wall.saturating_sub(host_at_start)),
                None => {
                    // Single thread: guest_cpu <= guest_wall. Latch thread CPU on the first
                    // epoch tick so spinning guests measure exact CPU from here while short calls
                    // avoid the CLOCK_THREAD_CPUTIME_ID syscall completely.
                    d.call_cpu_start = Some((thread_cpu_now(), d.host_wall));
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
        Self::arm(&limits, &mut store, limits.load_budget);

        let instance = match self.linker.instantiate(&mut store, &component) {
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
        let tick_batch = probe_tick_batch_extension(&mut store, &instance, &name);
        let block_physics = probe_block_physics_extension(&mut store, &instance, &name);
        store.data_mut().drain_stdio();

        // `on-enable` is the handler-registration window. Re-arm the load
        // budget: instantiation (the component's start function) and
        // `on-enable` each get their own guest-CPU window, so an
        // instantiation that burns budget does not strangle enable.
        Self::arm(&limits, &mut store, limits.load_budget);
        prepare(&mut store.data_mut().ctx);
        {
            let mut reg = self.registry.lock();
            reg.in_enable = true;
            reg.enabling = Some(plugin_idx);
        }
        let enable_res = bindings.call_on_enable(&mut store);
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
            "wasm plugin loaded"
        );
        let loaded = LoadedPlugin {
            store,
            bindings,
            tick_batch,
            block_physics,
            name,
            file: file.to_path_buf(),
            enabled: true,
            calls: 0,
            traps: 0,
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

    /// Recompute [`Self::enabled_kinds`] (and optionally the `(kind, band)`
    /// dispatch index) from the handler table and the plugins' enabled flags.
    /// `rebuild_index` is `false` on trap-disable inside an active dispatch
    /// loop so in-flight slice indices remain valid (`!enabled` skips trapped
    /// plugins inline).
    fn rebuild_enabled_kinds(&mut self, rebuild_index: bool) {
        let mut kinds: Vec<EventKind> = Vec::new();
        let mut mask: u128 = 0;
        let has_muted = !self.muted.is_empty();
        let mut counts = [[0usize; 3]; events::NUM_KINDS];

        for h in &self.handlers {
            if !self.plugins.get(h.plugin).and_then(Option::as_ref).is_some_and(|p| p.enabled) {
                continue;
            }
            if has_muted && self.muted.contains(&(h.plugin, h.kind)) {
                continue;
            }
            let ki = events::kind_index(h.kind);
            let bit = 1u128 << ki;
            if mask & bit == 0 {
                mask |= bit;
                kinds.push(h.kind);
            }
            if rebuild_index {
                counts[ki][events::band_index(h.priority)] += 1;
            }
        }

        if self.enabled_kinds.as_ref() != kinds.as_slice() {
            self.enabled_kinds = Arc::from(kinds);
            self.enabled_kind_mask = mask;
            self.listen_version = self.listen_version.wrapping_add(1);
        }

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

    /// Monotonic version bumped whenever `listened_kinds()` changes.
    #[inline]
    pub fn listen_version(&self) -> u64 {
        self.listen_version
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

    /// Re-read the guest's `set-listening` mutes from the registry and rebuild
    /// [`Self::enabled_kinds`]. Runs after each guest command and task, the
    /// two entry points that can toggle a scenario and so a listener.
    fn sync_listening(&mut self) {
        if !self.muted_dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        self.muted = self.registry.lock().muted.clone();
        self.rebuild_enabled_kinds(true);
    }

    /// Fuel + epoch deadline before a guest call. Static so callers holding
    /// `&mut self.plugins[i]` only borrow `self.limits` immutably. Also
    /// resets the guest-only budget accounting (see the `call_hook` and the
    /// epoch-deadline callback installed in `load_file_with_limits`): the call
    /// starts on the thread CPU clock (lazily on epoch tick unless profiling
    /// or `budget <= 2ms`) and the monotonic clock, and host-import windows are
    /// added to `host_wall`, so the guest's own time is
    /// `cpu_elapsed - host_wall` (budget) and `wall_elapsed - host_wall` (safety cap).
    fn arm(limits: &Limits, store: &mut Store<StoreData<C>>, budget: Duration) {
        // Unbounded (`u64::MAX`) for a plugin without its own bound on a
        // metered engine; a no-op error on an unmetered engine.
        let _ = store.set_fuel(limits.fuel_per_call.unwrap_or(u64::MAX));
        // The first deadline check is one epoch tick away; the callback re-arms it each tick.
        store.set_epoch_deadline(1);
        let d = store.data_mut();
        d.call_cpu_start = if stats::profiling() || budget <= Duration::from_millis(2) {
            Some((thread_cpu_now(), Duration::ZERO))
        } else {
            None
        };
        d.call_start = std::time::Instant::now();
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

    /// As `dispatch`, but project GUI metadata for each receiving guest.
    pub fn dispatch_with_gui(
        &mut self,
        mut event: Event,
        owner: Option<&GuiOwner>,
        inner: impl FnOnce(&mut Event),
    ) -> Event {
        let kind = kind_of(&event);
        let ki = events::kind_index(kind);
        self.dispatch_phase(kind, ki, 0, &mut event, owner, true);
        inner(&mut event);
        self.dispatch_phase(kind, ki, 1, &mut event, owner, true);
        self.dispatch_phase(kind, ki, 2, &mut event, owner, false);
        event
    }

    /// Run one priority band of the handler table for `kind`. `band` selects
    /// `[pre, mid, monitor]`; `merge` is false for `monitor` (returns discarded).
    fn dispatch_phase(
        &mut self,
        kind: EventKind,
        kind_idx: usize,
        band: usize,
        event: &mut Event,
        owner: Option<&GuiOwner>,
        merge: bool,
    ) {
        let range = self.kind_bands[kind_idx][band].clone();
        if range.is_empty() {
            return;
        }
        for hi in range {
            let h = self.active_handlers[hi];
            if !self.plugins.get(h.plugin).and_then(Option::as_ref).is_some_and(|p| p.enabled) {
                continue;
            }
            if !plugin_takes_channel(&self.registry, h.plugin, event) {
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
            Self::arm(&p.limits, &mut p.store, p.limits.call_budget);
            let res = p.bindings.call_on_event(&mut p.store, h.id, event);
            let wall = p.store.data().call_start.elapsed();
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
            if wall >= std::time::Duration::from_millis(100) {
                let d = p.store.data();
                tracing::warn!(
                    plugin = %d.plugin,
                    kind = ?h.kind,
                    wall_ms = wall.as_millis() as u64,
                    host_ms = d.host_wall.as_millis() as u64,
                    "slow on-event call (wall vs host-import time)"
                );
            }
            match res {
                Ok(returned) => {
                    p.calls += 1;
                    if stats::profiling() {
                        Self::record_entry(&p.name, format!("event:{kind:?}"), &mut p.store);
                    }
                    p.store.data_mut().drain_stdio();
                    if merge {
                        merge_mutable(event, returned);
                    }
                }
                Err(e) => {
                    let why = format!("on-event trapped: {e:#}");
                    self.disable(h.plugin, why);
                }
            }
        }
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

    /// Whether at least one enabled plugin exports `on-tick-batch`.
    #[inline]
    pub fn any_supports_tick_batch(&self) -> bool {
        self.plugins
            .iter()
            .flatten()
            .any(|p| p.enabled && p.tick_batch.is_some())
    }

    /// Whether any enabled, unmuted handler for `kind` belongs to a legacy plugin
    /// that does NOT export `on-tick-batch` (used by the bridge to decide whether
    /// synchronous per-packet `PlayerMove` / `ClientTickEnd` dispatch is still required).
    pub fn has_unbatched_handler(&self, kind: EventKind) -> bool {
        let ki = events::kind_index(kind);
        for band in &self.kind_bands[ki] {
            for hi in band.clone() {
                let h = self.active_handlers[hi];
                if let Some(p) = self.plugins.get(h.plugin).and_then(Option::as_ref)
                    && p.enabled
                    && p.tick_batch.is_none()
                {
                    return true;
                }
            }
        }
        false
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
        let Some(p) = self.plugins.get_mut(plugin_idx).and_then(Option::as_mut) else {
            return Vec::new();
        };
        if !p.enabled || p.tick_batch.is_none() {
            return Vec::new();
        }
        Self::arm(&p.limits, &mut p.store, p.limits.call_budget);
        let res = p
            .tick_batch
            .as_ref()
            .expect("checked is_some above")
            .beichenmc_tick_batch_tick_batch()
            .call_on_tick_batch(&mut p.store, moves, tick_ends);
        let wall = p.store.data().call_start.elapsed();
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
        let out = match res {
            Ok(verdicts) => {
                p.calls += 1;
                if stats::profiling() {
                    Self::record_entry(&p.name, "tick-batch".into(), &mut p.store);
                }
                p.store.data_mut().drain_stdio();
                merge_tick_batch_verdicts(moves.len(), verdicts)
            }
            Err(e) => {
                let why = format!("on-tick-batch trapped: {e:#}");
                self.disable(plugin_idx, why);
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
        let mut combined = Vec::new();
        for i in 0..self.plugins.len() {
            if !self.supports_tick_batch(i) {
                continue;
            }
            let verdicts = self.dispatch_tick_batch_to(i, moves, tick_ends);
            combined.extend(verdicts);
        }
        merge_tick_batch_verdicts(moves.len(), combined)
    }

    /// True when at least one enabled plugin exports `beichenmc:block-physics@0.1.0`.
    pub fn any_supports_block_physics(&self) -> bool {
        self.plugins
            .iter()
            .flatten()
            .any(|p| p.enabled && p.block_physics.is_some())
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
        let mut cancelled = false;
        for i in 0..self.plugins.len() {
            let Some(p) = self.plugins.get_mut(i).and_then(Option::as_mut) else {
                continue;
            };
            if !p.enabled || p.block_physics.is_none() {
                continue;
            }
            Self::arm(&p.limits, &mut p.store, p.limits.call_budget);
            let res = p
                .block_physics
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
                );
            match res {
                Ok(vetoed) => {
                    p.calls += 1;
                    if stats::profiling() {
                        Self::record_entry(&p.name, "block-physics:piston".into(), &mut p.store);
                    }
                    p.store.data_mut().drain_stdio();
                    if vetoed {
                        cancelled = true;
                        break;
                    }
                }
                Err(e) => {
                    let why = format!("on-block-piston trapped: {e:#}");
                    self.disable(i, why);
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
        let mut cancelled = false;
        for i in 0..self.plugins.len() {
            let Some(p) = self.plugins.get_mut(i).and_then(Option::as_mut) else {
                continue;
            };
            if !p.enabled || p.block_physics.is_none() {
                continue;
            }
            Self::arm(&p.limits, &mut p.store, p.limits.call_budget);
            let res = p
                .block_physics
                .as_ref()
                .expect("checked is_some above")
                .beichenmc_block_physics_block_physics()
                .call_on_block_from_to(&mut p.store, world, from, to, fluid);
            match res {
                Ok(vetoed) => {
                    p.calls += 1;
                    if stats::profiling() {
                        Self::record_entry(&p.name, "block-physics:from-to".into(), &mut p.store);
                    }
                    p.store.data_mut().drain_stdio();
                    if vetoed {
                        cancelled = true;
                        break;
                    }
                }
                Err(e) => {
                    let why = format!("on-block-from-to trapped: {e:#}");
                    self.disable(i, why);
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
        let mut cancelled = false;
        for i in 0..self.plugins.len() {
            let Some(p) = self.plugins.get_mut(i).and_then(Option::as_mut) else {
                continue;
            };
            if !p.enabled || p.block_physics.is_none() {
                continue;
            }
            Self::arm(&p.limits, &mut p.store, p.limits.call_budget);
            let res = p
                .block_physics
                .as_ref()
                .expect("checked is_some above")
                .beichenmc_block_physics_block_physics()
                .call_on_block_spread(&mut p.store, world, source, target, block);
            match res {
                Ok(vetoed) => {
                    p.calls += 1;
                    if stats::profiling() {
                        Self::record_entry(&p.name, "block-physics:spread".into(), &mut p.store);
                    }
                    p.store.data_mut().drain_stdio();
                    if vetoed {
                        cancelled = true;
                        break;
                    }
                }
                Err(e) => {
                    let why = format!("on-block-spread trapped: {e:#}");
                    self.disable(i, why);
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
        let Some(p) = self.plugins[i].as_mut() else {
            return false;
        };
        if !p.enabled {
            return false;
        }
        Self::arm(&p.limits, &mut p.store, p.limits.call_budget);
        let res = p
            .bindings
            .call_on_command(&mut p.store, sender, label, args);
        let out = match res {
            Ok(handled) => {
                p.calls += 1;
                if stats::profiling() {
                    Self::record_entry(&p.name, format!("command:{label}"), &mut p.store);
                }
                p.store.data_mut().drain_stdio();
                handled
            }
            Err(e) => {
                let why = format!("on-command trapped: {e:#}");
                self.disable(i, why);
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
        let Some(p) = self.plugins[i].as_mut() else {
            return Vec::new();
        };
        if !p.enabled {
            return Vec::new();
        }
        Self::arm(&p.limits, &mut p.store, p.limits.call_budget);
        let res = p
            .bindings
            .call_on_tab_complete(&mut p.store, sender, label, args);
        match res {
            Ok(completions) => {
                p.calls += 1;
                if stats::profiling() {
                    Self::record_entry(&p.name, "tab-complete".into(), &mut p.store);
                }
                p.store.data_mut().drain_stdio();
                completions
            }
            Err(e) => {
                let why = format!("on-tab-complete trapped: {e:#}");
                self.disable(i, why);
                Vec::new()
            }
        }
    }

    /// Advance the scheduler clock and take the tasks due now, in id order, as `(plugin, id)`. Timers reschedule and
    /// one-shot tasks leave the table here; no guest runs. [`Self::run_tasks`] calls them.
    pub fn take_due_tasks(&mut self) -> Vec<(usize, u32)> {
        let mut sched = self.scheduler.lock();
        sched.tick += 1;
        let tick = sched.tick;
        let mut due: Vec<(u32, usize)> = sched
            .tasks
            .iter()
            .filter(|t| t.due <= tick)
            .map(|t| (t.id, t.plugin))
            .collect();
        if due.is_empty() {
            return Vec::new();
        }
        due.sort_unstable();
        for t in sched.tasks.iter_mut() {
            if t.due <= tick {
                if let Some(period) = t.period {
                    t.due = tick + period as u64;
                }
            }
        }
        sched.tasks.retain(|t| t.period.is_some() || t.due > tick);
        due.into_iter().map(|(id, plugin)| (plugin, id)).collect()
    }

    /// Run the tasks [`Self::take_due_tasks`] returned (`on-task`), then re-sync the mirrored mutes. An empty list calls
    /// no guest, so the bridge runs it on every tick.
    pub fn run_tasks(&mut self, due: Vec<(usize, u32)>) {
        if due.is_empty() {
            return;
        }
        for (plugin, id) in due {
            // Defensive: a task tagged with an out-of-range plugin index
            // (a failed load whose rollback was bypassed) is skipped —
            let Some(p) = self.plugins.get_mut(plugin).and_then(Option::as_mut) else {
                continue;
            };
            if !p.enabled {
                continue;
            }
            Self::arm(&p.limits, &mut p.store, p.limits.call_budget);
            let res = p.bindings.call_on_task(&mut p.store, id);
            match res {
                Ok(()) => {
                    p.calls += 1;
                    if stats::profiling() {
                        Self::record_entry(&p.name, "task".into(), &mut p.store);
                    }
                    p.store.data_mut().drain_stdio();
                }
                Err(e) => {
                    let why = format!("on-task trapped: {e:#}");
                    self.disable(plugin, why);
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
        for i in 0..self.plugins.len() {
            let Some(p) = self.plugins[i].as_mut() else {
                continue;
            };
            if !p.enabled {
                continue;
            }
            Self::arm(&p.limits, &mut p.store, p.limits.call_budget);
            let res = p.bindings.call_on_disable(&mut p.store);
            p.store.data_mut().drain_stdio();
            if let Err(e) = res {
                let why = format!("on-disable trapped: {e:#}");
                self.disable(i, why);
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
        self.scheduler.lock().tasks.retain(|t| t.plugin != index);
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
    /// [`stats::profiling`] already passed.
    fn record_entry(plugin: &str, entry: String, store: &mut Store<StoreData<C>>) {
        let d = store.data();
        let host_wall = d.host_wall;
        let guest_cpu = match d.call_cpu_start {
            Some((cpu_start, host_at_start)) => thread_cpu_now()
                .saturating_sub(cpu_start)
                .saturating_sub(host_wall.saturating_sub(host_at_start)),
            None => Duration::ZERO,
        };
        let guest_wall = d.call_start.elapsed().saturating_sub(host_wall);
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
    }
}
