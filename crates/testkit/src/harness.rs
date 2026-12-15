//! `TestServer` — a real `beichen_server::Server` booted in-process on a
//! temp copy of `run/worlds/oracle-copy`, with a manual tick driver and a
//! loopback TCP acceptor for [`crate::FakeClient`] connections.
//!
//! Production code paths are untouched: the accept loop is
//! `beichen_net::serve` (the same loop `net::listen` runs, minus the bind),
//! and each `tick()` is `beichen_server::tick::tick_once` (the same body
//! `tick::run` runs, minus the 50 ms pacing).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use beichen_net::config::{Config, ResourcePackConfig};
use beichen_net::{NetEvent, NetShared};
use beichen_server::tick;
use beichen_server::Server;

use crate::{coord, item_id};
use crate::client::ClientLink;
use mc_data::math::{BlockPos, ChunkPos};

/// Source world the temp copy is staged from: `run/worlds/oracle-copy` at
/// the workspace root (the vanilla oracle's world — the same world
/// `xtask serve --profile vanilla` stages for bot runs).
fn source_world() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("run/worlds/oracle-copy")
}

/// The oracle world a boot stages from: `$BEICHEN_TEST_WORLD` when set
/// (explicit fixture for worktrees, which have no gitignored `run/`), else
/// this checkout's `run/worlds/oracle-copy`. There is no implicit fallback:
/// a suite booted on the default world needs that populated fixture and
/// [`copy_world`] fails its boot when it is missing. Suites that only need
/// an empty world request one explicitly (`with_profile_empty_world`).
fn resolve_source_world() -> PathBuf {
    if let Ok(dir) = std::env::var("BEICHEN_TEST_WORLD")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    source_world()
}

/// Base seed every in-process server boots with (`Config.rng_seed`) — one
/// place for testkit determinism: mob-AI jitter, loot rolls, damage
/// variance, the per-level `random`s and the Meetups round RNG all derive
/// from it, so a given test replays the same draws on every machine.
pub const TEST_RNG_SEED: u64 = 0x5EED_E55E_C7A1;

/// Wall-clock fail-safe on the socket-ferrying waits (`until`,
/// `until_server`, `expect`) — the tick budget is what actually bounds
/// them; this only exists so a wait that is genuinely wedged (its steps
/// blocked for minutes of real time) dies with a clear message instead of
/// grinding through its whole tick budget first. Deliberately far above any
/// healthy run: a whole-crate `cargo test -p beichen-testkit` under a
/// parallel release build makes every step ~10-50x slower than idle, and
/// the old 15 s budget expired mid-test because of exactly that. 120 s was
/// still too short: the boot join of `empty_bucket_scoops_a_bubble_column`
/// ran past it under host load (its 30000-tick `player_loaded` budget was
/// not yet spent), so the guard is 600 s.
pub const HANG_GUARD: Duration = Duration::from_secs(600);

/// The committed `profiles/` dir at the workspace root — `TestServer`
/// resolves `profiles_dir` against it (the server itself resolves relative
/// to its cwd, which is the repo root under `cargo xtask serve`).
pub fn repo_profiles_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join("profiles")
}

/// `fs::remove_dir_all` on drop. Declared as the LAST field of
/// [`TestServer`] so it drops after `server` (Rust drops fields in
/// declaration order) — the chunk-io region handles must be closed before
/// the directory is removed.
pub struct TempWorld(PathBuf);

impl TempWorld {
    pub fn path(&self) -> &Path {
        &self.0
    }

    /// A fresh empty world directory (no `level.dat`, no region data):
    /// `source = "generate"` profiles generate their terrain on demand.
    pub fn empty() -> anyhow::Result<Self> {
        let dir = std::env::temp_dir().join(format!(
            "beichen-testkit-empty-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempWorld {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Tick bound for the waits on chunk and entity io (`ensure_chunks`, `setup_platform`, `settle_entities`).
///
/// These waits end when a worker thread finishes a read or a worldgen batch, and each tick is paced to 1 ms of real
/// time. Under the parallel test load the tick count those waits needed ranged from ~30 to ~2000 on the same tree, and
/// the 2000-tick bound timed out on some runs (`advancements_triggers`, `chunk load`).
/// The bound is set far above the worst observed tail; a healthy wait still returns as soon as its condition
/// holds, so the bound only matters when io is genuinely stuck.
pub const IO_WAIT_TICKS: u32 = 60_000;

/// One slot for a test server that runs a wasm guest. Such a server costs about 600 MB (its own
/// compiled guest module, generator and lobby level), and a test binary runs one test per CPU:
/// `plugin_uhc_commands` reached 5.8 GB with ten of them in CI and was OOM-killed inside
/// gate `uhc1110a` (2026-11-10). At most `BEICHEN_TEST_GUEST_SERVERS` (default 3) tests hold one
/// per process; the others wait in `acquire`. A test that already holds one gets its next server
/// without waiting, so tests that run two servers side by side cannot deadlock each other.
struct GuestPermit;

static GUEST_SERVERS: (std::sync::Mutex<usize>, std::sync::Condvar) =
    (std::sync::Mutex::new(0), std::sync::Condvar::new());

thread_local! {
    /// Guest servers this test thread holds.
    static HELD_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl GuestPermit {
    fn limit() -> usize {
        std::env::var("BEICHEN_TEST_GUEST_SERVERS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|n| *n > 0)
            .unwrap_or(3)
    }

    fn acquire() -> Self {
        let (count, freed) = &GUEST_SERVERS;
        let limit = Self::limit();
        let nested = HELD_HERE.with(|h| h.get() > 0);
        // A test that panicked while holding the lock poisons it; the count is still right.
        let mut live = count.lock().unwrap_or_else(|e| e.into_inner());
        while !nested && *live >= limit {
            live = freed.wait(live).unwrap_or_else(|e| e.into_inner());
        }
        *live += 1;
        HELD_HERE.with(|h| h.set(h.get() + 1));
        GuestPermit
    }
}

impl Drop for GuestPermit {
    fn drop(&mut self) {
        let (count, freed) = &GUEST_SERVERS;
        // `try_with`: a server dropped during thread teardown must not panic.
        let _ = HELD_HERE.try_with(|h| h.set(h.get().saturating_sub(1)));
        *count.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        freed.notify_all();
    }
}

/// In-process server: own the `Server` on the caller's thread, tick on
/// demand, accept clients on `127.0.0.1:0` via a background tokio runtime.
pub struct TestServer {
    pub server: Server,
    addr: SocketAddr,
    shared: Arc<NetShared>,
    rt: Option<tokio::runtime::Runtime>,
    /// Held only for `Drop` (deletes the staged world dir). `None` when the
    /// caller supplied the world dir (`over_world`) and owns its lifetime —
    /// restart tests share one dir across servers.
    _dir: Option<TempWorld>,
    /// Held for the server's life when the profile stages a wasm guest (`GuestPermit`).
    _guest_permit: Option<GuestPermit>,
    /// The connected clients' links (`ClientLink`), so `tick` can answer their pending
    /// KeepAlives without pumping them. Weak: a dropped `FakeClient` falls out here.
    client_links: Vec<std::sync::Weak<crate::client::ClientLink>>,
}

impl TestServer {
    /// Boot a vanilla-profile server on a fresh world copy. The listener is
    /// up immediately; `join`ing a client drives ticks internally.
    pub fn new() -> anyhow::Result<Self> {
        Self::with_profile("vanilla")
    }

    /// Fleet-benchmark bootstrap: boot `vanilla` (`vanilla-generate` when
    /// `generate`) from caller-staged `root/{profiles,world,plugins}`, with
    /// admission raised for `players` (`1..=200`) loopback clients. Never
    /// boots in `root`: the world is a `copy_world` copy of `root/world`
    /// (or a fresh empty `TempWorld` when generating), deleted on drop,
    /// and guests are copied into its `plugins/` (staged empty when
    /// `wasm` is false).
    ///
    /// Only the two precompiled benchmark guests and their checksum manifest
    /// are staged; never compile plugins on the benchmark host.
    #[cfg(feature = "fleet-bench")]
    pub fn bench_fleet(
        root: &Path,
        players: usize,
        generate: bool,
        wasm: bool,
        backend_threshold: i32,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            (1..=200).contains(&players),
            "bench_fleet accepts 1..=200 players, got {players}"
        );
        let profile = if generate {
            "vanilla-generate"
        } else {
            "vanilla"
        };
        let profiles_dir = root.join("profiles");
        anyhow::ensure!(
            profiles_dir.join(format!("{profile}.toml")).is_file(),
            "bench_fleet root {} has no {profile}.toml profile",
            profiles_dir.display()
        );
        let dir = if generate {
            TempWorld::empty()?
        } else {
            copy_world(&root.join("world"))?
        };
        let plugins_dir = dir.path().join("plugins");
        std::fs::create_dir_all(&plugins_dir)?;
        if wasm {
            let src = root.join("plugins");
            for file in ["bench_move_legacy.cwasm", "bench_tick_batch.cwasm", "manifest.txt"] {
                std::fs::copy(src.join(file), plugins_dir.join(file))?;
            }
        }
        Self::boot_inner(
            profile,
            profiles_dir,
            dir.path().to_path_buf(),
            Some(dir),
            TEST_RNG_SEED,
            false,
            Some(plugins_dir),
            ResourcePackConfig::default(),
            backend_threshold,
            players,
        )
    }

    /// Boot with the named profile from the repo's `profiles/` dir.
    pub fn with_profile(profile: &str) -> anyhow::Result<Self> {
        Self::boot(profile, repo_profiles_dir())
    }

    /// Boot with a profile from an arbitrary directory (test fixtures).
    pub fn with_profile_dir(profile: &str, dir: impl Into<PathBuf>) -> anyhow::Result<Self> {
        Self::boot(profile, dir.into())
    }

    /// Boot `profile` **without** staging its `plugins = [...]` guests: for
    /// tests that read the profile itself (knobs, features, world spec) and
    /// must not depend on a built `plugins/target/wasm32-wasip2` artifact.
    /// Anything that exercises guest behaviour uses [`Self::with_profile`],
    /// which fails when the guest is not built — `xtask gate`'s `plugins`
    /// step builds them first.
    pub fn with_profile_no_plugins(profile: &str) -> anyhow::Result<Self> {
        Self::boot_seeded_no_plugins(profile, repo_profiles_dir(), TEST_RNG_SEED)
    }

    /// Boot with an explicit game-rng seed instead of [`TEST_RNG_SEED`] —
    /// determinism probes: the same `(profile, seed)` replays the same run,
    /// different seeds sample different scenarios.
    pub fn with_profile_seed(profile: &str, seed: u64) -> anyhow::Result<Self> {
        Self::boot_seeded(profile, repo_profiles_dir(), seed)
    }

    /// Boot `profile` with an explicit pre-staged `plugins_dir` (e.g. a
    /// simulation stack of compiled `.wasm` / `.cwasm` plugins + `*.toml`
    /// manifests) and explicit RNG seed.
    pub fn with_profile_plugins_dir(
        profile: &str,
        plugins_dir: impl Into<PathBuf>,
        seed: u64,
    ) -> anyhow::Result<Self> {
        let dir = stage_world()?;
        Self::boot_inner(
            profile,
            repo_profiles_dir(),
            dir.path().to_path_buf(),
            Some(dir),
            seed,
            false,
            Some(plugins_dir.into()),
            ResourcePackConfig::default(),
            256,
            0,
        )
    }

    /// Boot `profile` over a caller-owned world directory AND explicit
    /// `plugins_dir` (neither is deleted on drop, so reboot/persistence tests
    /// can cleanly stop Server #1 and boot Server #2 over the exact same files).
    pub fn with_profile_over_world_plugins(
        profile: &str,
        world: impl Into<PathBuf>,
        plugins_dir: impl Into<PathBuf>,
        seed: u64,
    ) -> anyhow::Result<Self> {
        Self::with_profile_dir_over_world_plugins(
            profile,
            repo_profiles_dir(),
            world,
            plugins_dir,
            seed,
        )
    }

    /// Like [`Self::with_profile_over_world_plugins`], resolving `profile` from
    /// an explicit directory (e.g. an external profile bundle).
    pub fn with_profile_dir_over_world_plugins(
        profile: &str,
        profile_dir: impl Into<PathBuf>,
        world: impl Into<PathBuf>,
        plugins_dir: impl Into<PathBuf>,
        seed: u64,
    ) -> anyhow::Result<Self> {
        Self::boot_inner(
            profile,
            profile_dir.into(),
            world.into(),
            None,
            seed,
            false,
            Some(plugins_dir.into()),
            ResourcePackConfig::default(),
            256,
            0,
        )
    }

    /// Cleanly stop this server using the production shutdown path:
    /// runs plugin `on_disable` / mode `on_shutdown`, saves players and worlds,
    /// closes every level's region I/O pool, and drains queued `fswriter` writes.
    pub fn clean_shutdown(mut self) {
        beichen_server::tick::save_on_stop(&mut self.server);
        for l in self.server.worlds.levels.drain(..) {
            l.world.io.shutdown();
        }
        beichen_world::fswriter::drain();
        // `Drop` then cancels the network runtime cleanly.
    }

    /// Perform a full zero-drop live hot restart in place using the production
    /// `StandbyBoot` -> `prepare_for_handoff_quiesce` -> `quiesce_for_handoff`
    /// -> LZ4/CRC32 `HandoffSnapshotV1` roundtrip -> `flush_worlds_for_handoff`
    /// -> `Server::from_standby` -> `adopt_hot_players` -> `serve_with_handoff`
    /// pipeline while keeping every connected [`crate::FakeClient`] TCP socket live.
    ///
    /// Returns the measured freeze window duration in milliseconds.
    pub fn hot_restart(&mut self, generation: u64) -> anyhow::Result<u64> {
        let cfg = self.server.core.config.clone();

        // Phase 1: World-independent Standby Boot (0 ms player freeze).
        let standby = beichen_server::hot_restart::StandbyBoot::prepare(
            cfg.clone(),
            beichen_server::boot_plugins::default_db_slot(),
            None,
        )?;

        // Phase 2: Freeze window starts — send action bar, close open menus, run plugin
        // stop hooks, quiesce accept loop & Play sockets without sending TCP FIN.
        let t0 = Instant::now();
        let freeze_unix_ms = beichen_server::hot_restart::unix_now_ms();
        beichen_server::hot_restart::prepare_for_handoff_quiesce(&mut self.server);

        let rt = self.rt.as_ref().expect("runtime live");
        let mut quiesced = rt.block_on(self.shared.quiesce_for_handoff(Duration::from_secs(5)));
        beichen_server::hot_restart::drain_inbound_into_quiesced(
            &mut self.server,
            &mut quiesced.conns,
        );

        let snapshot = beichen_server::hot_restart::capture_snapshot(
            &self.server,
            &quiesced.conns,
            generation,
            freeze_unix_ms,
        );
        // Exercise the exact production LZ4 + CRC32 snapshot codec round-trip.
        let encoded = beichen_hot_restart::encode_snapshot(&snapshot)?;
        let decoded = beichen_hot_restart::decode_snapshot(
            &encoded.bytes,
            encoded.crc32,
            mc_data::PROTOCOL_VERSION,
        )?;

        // Release ChunkIo worker pools exclusively BEFORE constructing the replacement
        // Server over the same world directory (Tier 2 skips synchronous .mca writes).
        beichen_server::hot_restart::flush_worlds_in_place(
            &mut self.server,
            decoded.tier2_world_overlay.is_some(),
        );

        // Phase 3: Build fresh NetShared + Server from StandbyBoot and adopt live sockets.
        let (inbound_tx, inbound_rx) = crossbeam_channel::unbounded::<NetEvent>();
        let new_shared = NetShared::new(inbound_tx).with_receiver(inbound_rx);
        new_shared.set_read_timeout(HANG_GUARD);
        new_shared.set_next_conn_id(decoded.core.next_conn_id);

        let streams: std::collections::HashMap<u64, std::net::TcpStream> = quiesced
            .conns
            .into_iter()
            .map(|c| (c.id, c.stream))
            .collect();
        let adopted_conns = beichen_server::hot_restart::build_adopted_conns(&decoded, streams);
        let (prepared_conns, conn_handles) = new_shared.prepare_adopted_conns(adopted_conns);

        let stopping = Arc::new(AtomicBool::new(false));
        let handoff_armed = Arc::new(AtomicBool::new(false));
        let mut new_server =
            Server::from_standby(standby, new_shared.clone(), stopping, handoff_armed)?;
        beichen_server::boot_plugins::install(&mut new_server);
        new_server.load_command_aliases();

        let elapsed_ms = t0.elapsed().as_millis() as u64;
        beichen_server::hot_restart::adopt_hot_players(
            &mut new_server,
            &decoded,
            conn_handles,
            elapsed_ms,
        )?;

        let std_listener = quiesced
            .game_listener
            .ok_or_else(|| anyhow::anyhow!("hot_restart did not capture live TcpListener"))?;
        std_listener.set_nonblocking(true)?;
        let shared_spawn = new_shared.clone();
        let cfg_spawn = Arc::new(cfg);
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(std_listener)?;
            tokio::spawn(async move {
                if let Err(e) = beichen_net::serve_with_handoff(
                    listener,
                    prepared_conns,
                    None,
                    cfg_spawn,
                    shared_spawn,
                )
                .await
                {
                    eprintln!("testkit adopted listener failed: {e:#}");
                }
            });
            anyhow::Ok(())
        })?;

        self.server = new_server;
        self.shared = new_shared;
        Ok(elapsed_ms)
    }

    /// Boot with `profile` over an **empty** world directory (no region
    /// data): `[world] source = "generate"` profiles generate their terrain
    /// on demand (the W9 acceptance path).
    pub fn with_profile_empty_world(
        profile: &str,
        dir: impl Into<PathBuf>,
    ) -> anyhow::Result<Self> {
        let world = TempWorld::empty()?;
        Self::boot_in(
            profile,
            dir.into(),
            world.path().to_path_buf(),
            Some(world),
            TEST_RNG_SEED,
            256,
            0,
        )
    }

    /// Boot `profile` over a fresh copy of the world at `source` (its
    /// `level.dat`, `arena_bank.json` when present, and overworld regions).
    /// The copy is deleted on drop; `source` is never written.
    pub fn with_profile_over_world_copy(
        profile: &str,
        source: impl AsRef<Path>,
    ) -> anyhow::Result<Self> {
        let dir = copy_world(source.as_ref())?;
        Self::boot_in(
            profile,
            repo_profiles_dir(),
            dir.path().to_path_buf(),
            Some(dir),
            TEST_RNG_SEED,
            256,
            0,
        )
    }

    fn boot(profile: &str, profiles_dir: PathBuf) -> anyhow::Result<Self> {
        Self::boot_seeded(profile, profiles_dir, TEST_RNG_SEED)
    }

    fn boot_seeded(profile: &str, profiles_dir: PathBuf, seed: u64) -> anyhow::Result<Self> {
        let dir = stage_world()?;
        Self::boot_in(
            profile,
            profiles_dir,
            dir.path().to_path_buf(),
            Some(dir),
            seed,
            256,
            0,
        )
    }

    fn boot_seeded_no_plugins(
        profile: &str,
        profiles_dir: PathBuf,
        seed: u64,
    ) -> anyhow::Result<Self> {
        let dir = stage_world()?;
        Self::boot_inner(
            profile,
            profiles_dir,
            dir.path().to_path_buf(),
            Some(dir),
            seed,
            false,
            None,
            ResourcePackConfig::default(),
            256,
            0,
        )
    }

    fn boot_in(
        profile: &str,
        profiles_dir: PathBuf,
        addr_path: PathBuf,
        dir: Option<TempWorld>,
        rng_seed: u64,
        compression_threshold: i32,
        bench_admission: usize,
    ) -> anyhow::Result<Self> {
        Self::boot_inner(
            profile,
            profiles_dir,
            addr_path,
            dir,
            rng_seed,
            true,
            None,
            ResourcePackConfig::default(),
            compression_threshold,
            bench_admission,
        )
    }

    /// Boot the named profile with a `server.properties` resource-pack config
    /// (`ServerResourcePackConfigurationTask` / the play-phase decline check read it at boot).
    pub fn with_profile_resource_pack(
        profile: &str,
        pack: ResourcePackConfig,
    ) -> anyhow::Result<Self> {
        let dir = stage_world()?;
        Self::boot_inner(
            profile,
            repo_profiles_dir(),
            dir.path().to_path_buf(),
            Some(dir),
            TEST_RNG_SEED,
            true,
            None,
            pack,
            256,
            0,
        )
    }

    fn boot_inner(
        profile: &str,
        profiles_dir: PathBuf,
        addr_path: PathBuf,
        dir: Option<TempWorld>,
        rng_seed: u64,
        stage_guests: bool,
        explicit_plugins_dir: Option<PathBuf>,
        resource_pack: ResourcePackConfig,
        compression_threshold: i32,
        bench_admission: usize,
    ) -> anyhow::Result<Self> {
        // A reboot over a world dir must see every write the previous session queued on the fs-writer
        // (a test that ended in plain `save-all` or a crash-style drop never drained it).
        beichen_world::fswriter::drain();
        let mut config = Config::default();
        config.bind = "127.0.0.1".into();
        config.port = 0;
        config.world_dir = addr_path.clone();
        config.profile = profile.into();
        config.profiles_dir = profiles_dir.clone();
        // `plugins = ["<name>", …]` in the profile: stage the guest plugins
        // the way `xtask serve` does for a slot, so `plugins::install`
        // loads the very same wasm the `meetups` profile serves (the
        // compiled Meetups mode no longer exists — A6 cutover).
        let guests = if stage_guests {
            profile_plugins(&profiles_dir.join(format!("{profile}.toml")))
        } else {
            Vec::new()
        };
        let guest_permit = (!guests.is_empty() || explicit_plugins_dir.is_some()).then(GuestPermit::acquire);
        if let Some(pdir) = explicit_plugins_dir {
            config.plugins_dir = Some(pdir);
        } else if !guests.is_empty() {
            let dest = addr_path.join("plugins");
            for name in &guests {
                stage_plugin(&dest, name, &addr_path)?;
            }
            config.plugins_dir = Some(dest);
        }
        config.difficulty = "normal".into();
        config.view_distance = 2;
        config.simulation_distance = 2;
        config.compression_threshold = compression_threshold;
        if bench_admission > 0 {
            // Benchmark boots only (`bench_vanilla` = 50, `bench_fleet` =
            // `players`): that many simultaneous loopback bots, direct or on
            // the proxy-to-backend leg. `Config::default().max_players` is 20
            // and the join gate (`server.rs`) kicks the join past the cap
            // with `multiplayer.disconnect.server_full`; the finite
            // connection and pre-play caps in `beichen_net::serve` must
            // likewise admit the whole fleet. The pre-play totals matter
            // while logins overlap play joins (a proxied bot's backend leg
            // is still pre-play while earlier bots are already in play), so
            // every finite cap is floored at the fleet size, not just
            // `max_players`. A 0 cap disables that bound in `serve`, so
            // only raise finite caps. Non-bench boots pass
            // `bench_admission = 0` and keep every default, whatever
            // features this crate is built with. The vanilla profile seed
            // carries no `max-players` / `network-compression-threshold`
            // key, so neither value is overwritten when `Server::new`
            // applies that seed, and the threshold above reaches both the
            // server and the listener config cloned from this one.
            config.max_players = config.max_players.max(bench_admission as i32);
            for cap in [
                &mut config.max_connections,
                &mut config.max_connections_per_ip,
                &mut config.max_pre_play_connections,
                &mut config.max_pre_play_per_ip,
            ] {
                if *cap != 0 && *cap < bench_admission {
                    *cap = bench_admission;
                }
            }
            // Same-IP login throttle (4 s default): loopback/proxied logins
            // are already exempt in `serve`, but disabling it here keeps 50
            // simultaneous local logins from depending on that exemption.
            config.connection_throttle_ms = 0;
        }
        // Spam limiters off for tests (`ServerGamePacketListenerImpl`
        // `TickThrottler(20, 20 * thresholdSeconds)`; `threshold <= 0` disables
        // the limiter — `detect_rate_spam`, `play.rs`): a non-op test client
        // sending command bursts without ticks would otherwise get
        // `disconnect.spam` and its wait loop would spin forever. The limiter
        // itself is covered by `tests/spam_limiter.rs`, which sets the
        // thresholds explicitly.
        config.chat_spam_threshold_seconds = 0;
        config.command_spam_threshold_seconds = 0;
        config.rcon.enabled = false;
        config.ops_file = addr_path.join("ops.toml");
        config.server_root = addr_path.clone();
        // Deterministic gameplay RNG: every in-process server boots from the
        // same seed so a test replays exactly (see `TEST_RNG_SEED`).
        config.rng_seed = Some(rng_seed);
        config.resource_pack = resource_pack;

        let (inbound_tx, inbound_rx) = crossbeam_channel::unbounded::<NetEvent>();
        let shared = NetShared::new(inbound_tx).with_receiver(inbound_rx);
        // Vanilla closes a connection after 30 s without a byte (`ReadTimeoutHandler(30)`, `ServerConnectionListener`),
        // which a real client never reaches: it ends every tick with `ServerboundClientTickEndPacket`. A fake client sends
        // only when its test pumps it, and the test thread also stalls inside synchronous work that never ticks (a `cmd`
        // that fills a nether pocket, a debug-build tick-until loop) for 30 s on a loaded host, so the server closed it
        // and the test failed with "no player X" (gate nextwave56, 2026-11-29). The harness therefore uses `HANG_GUARD`:
        // the stall bound every other wait here already has. The 30 s default stays in production and in beichen-net's
        // own read-timeout tests.
        shared.set_read_timeout(HANG_GUARD);
        let stopping = Arc::new(AtomicBool::new(false));
        // `settings_file = None`: tests read the profile's own
        // `beichenmc.yml` seed, never a live settings file.
        let server = Server::new(config.clone(), shared.clone(), stopping)?;

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let (listener, addr) = rt.block_on(async {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let a = l.local_addr()?;
            anyhow::Ok((l, a))
        })?;
        {
            let shared = shared.clone();
            rt.spawn(async move {
                if let Err(e) = beichen_net::serve(listener, Arc::new(config), shared).await {
                    eprintln!("testkit listener failed: {e:#}");
                }
            });
        }

        Ok(Self {
            server,
            addr,
            shared,
            rt: Some(rt),
            _dir: dir,
            _guest_permit: guest_permit,
            client_links: Vec::new(),
        })
    }

    /// Boot `profile` over a world directory the caller owns: nothing is
    /// staged and nothing is deleted on drop, so a restart test can boot a
    /// second server over the same files for a `[world] source = "generate"`
    /// profile (`over_world` pins the region-backed `vanilla` profile).
    pub fn with_profile_over_world(
        profile: &str,
        world: impl Into<PathBuf>,
    ) -> anyhow::Result<Self> {
        Self::boot_in(
            profile,
            repo_profiles_dir(),
            world.into(),
            None,
            TEST_RNG_SEED,
            256,
            0,
        )
    }

    /// Like [`Self::with_profile_over_world`], but resolve the profile from a fixture directory.
    pub fn with_profile_dir_over_world(
        profile: &str,
        dir: impl Into<PathBuf>,
        world: impl Into<PathBuf>,
    ) -> anyhow::Result<Self> {
        Self::boot_in(
            profile,
            dir.into(),
            world.into(),
            None,
            TEST_RNG_SEED,
            256,
            0,
        )
    }

    /// Boot over a world directory the caller owns: nothing is staged and
    /// nothing is deleted on drop, so a test can stop a server and boot
    /// another one over the same files (entity/chunk persistence checks).
    /// The dir must not exist or must already be a world (a missing
    /// `level.dat` falls back to the built-in defaults).
    pub fn over_world(path: impl Into<PathBuf>) -> anyhow::Result<Self> {
        Self::boot_in(
            "vanilla",
            repo_profiles_dir(),
            path.into(),
            None,
            TEST_RNG_SEED,
            256,
            0,
        )
    }

    /// The loopback port clients connect to.
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Push a synthetic `NetEvent` onto the tick thread's inbound queue
    /// (test scaffolding: a connection's lifecycle or packet, without a socket; it is drained by the next `tick()`).
    pub fn inject(&self, ev: NetEvent) {
        let is_cmd = matches!(ev, NetEvent::Command { .. });
        self.shared.inbound.send(ev).expect("tick thread gone");
        if is_cmd {
            self.shared.wake_command();
        }
    }

    /// Shared net state — tests can register synthetic connections
    /// (`NetEvent::Join` before a real socket) or read the conn table.
    pub fn shared(&self) -> &Arc<NetShared> {
        &self.shared
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Shared tokio runtime (connection tasks + client sockets).
    pub fn rt(&self) -> &tokio::runtime::Runtime {
        self.rt.as_ref().expect("runtime live")
    }

    /// Start a native in-process Bedrock UDP (RakNet + NetherNet) + signaling listener
    /// bound to `127.0.0.1:0` wired directly into this `TestServer`'s `NetShared` (no proxy hop).
    pub fn start_bedrock_listener(
        &self,
    ) -> anyhow::Result<beichen_server::net::bedrock_listener::RunningBedrockListener> {
        let mut cfg = self.server.core.config.clone();
        cfg.bedrock.enabled = true;
        cfg.bedrock.bind = "127.0.0.1:0".into();
        cfg.bedrock.transport = "both".into();
        cfg.bedrock.auth_type = "offline".into();
        cfg.bedrock.view_distance = 2;
        cfg.bedrock.motd_line1 = "BeichenMC Native Bedrock".into();
        self.rt()
            .block_on(self.shared.start_bedrock_listener(Arc::new(cfg)))
    }

    /// Run one tick (`tick::run`'s loop body without the pacing sleep), delivery-aware. Before it, every connected client
    /// answers its pending KeepAlives (`ClientLink::answer_keepalives`): a server-only loop must not look like an
    /// unresponsive client to the server's 15 s rule (`ServerCommonPacketListenerImpl.keepConnectionAlive`). Then the tick
    /// waits, without ticking, until every client packet sent so far is queued on the server, and after it until every
    /// frame the tick queued has been read off its client's socket. The socket ferry is wall-clock, so without these
    /// waits a test's view of a tick depended on the load on the host.
    pub fn tick(&mut self) {
        self.answer_client_keepalives();
        self.await_links(ClientLink::inbound_settled, "client packets queued on the server");
        tick::tick_once(&mut self.server);
        self.await_links(ClientLink::outbound_settled, "server frames read by their clients");
    }

    /// [`Self::tick`] with the `tick_once` body timed in isolation: the
    /// KeepAlive answers and the socket-settle waits run untimed, so the
    /// returned duration is exactly the tick body's wall time.
    pub fn tick_once_timed(&mut self) -> Duration {
        self.answer_client_keepalives();
        self.await_links(
            ClientLink::inbound_settled,
            "client packets queued on the server",
        );
        let started = Instant::now();
        tick::tick_once(&mut self.server);
        let elapsed = started.elapsed();
        self.await_links(
            ClientLink::outbound_settled,
            "server frames read by their clients",
        );
        elapsed
    }

    /// Wait (wall clock, no tick) until every registered client link satisfies `settled`. A link whose client has been
    /// dropped is skipped; one that never settles fails after `HANG_GUARD`, with the number still pending.
    fn await_links(&self, settled: fn(&ClientLink, &NetShared) -> bool, what: &str) {
        let deadline = Instant::now() + HANG_GUARD;
        loop {
            let pending = self
                .client_links
                .iter()
                .filter_map(|w| w.upgrade())
                .filter(|l| !settled(l, &self.shared))
                .count();
            if pending == 0 {
                return;
            }
            assert!(Instant::now() < deadline, "{pending} client link(s) never settled: {what}");
            std::thread::sleep(Duration::from_micros(100));
        }
    }

    /// Register a connected client's link for `tick`'s KeepAlive answers.
    pub(crate) fn register_client_link(&mut self, link: &Arc<crate::client::ClientLink>) {
        self.client_links.push(Arc::downgrade(link));
    }

    fn answer_client_keepalives(&mut self) {
        self.client_links.retain(|w| w.strong_count() > 0);
        for w in &self.client_links {
            if let Some(link) = w.upgrade() {
                link.answer_keepalives();
            }
        }
    }

    /// Run `n` ticks.
    pub fn tick_n(&mut self, n: u32) {
        for _ in 0..n {
            self.tick();
        }
    }

    /// Tick until the entity population is settled: no entity read in flight and the (pending count, entity count) pair
    /// unchanged for 50 consecutive ticks, then restart the spawn counter (`reset_game_rng`). A read that lands during a
    /// test (the client handshake and view loads run after `setup_platform`) adds entities, and every later spawn takes its
    /// stream index from the spawn counter (`entities::pin_entity_streams`), so the landing time shifted that spawn's
    /// draws: a fish spawned after the landing swam a different course (`Entity.random`, `Pufferfish`).
    /// Settling first and then restarting the counter gives the next spawn the same index on every run.
    pub fn settle_entities(&mut self) {
        let mut quiet = 0u32;
        let mut last = (usize::MAX, usize::MAX);
        for _ in 0..IO_WAIT_TICKS {
            self.tick();
            std::thread::sleep(Duration::from_millis(1));
            let lvl = self.server.overworld();
            let now = (lvl.world.entity_loads_pending(), lvl.entities.iter().count());
            if now.0 == 0 && now == last {
                quiet += 1;
                if quiet >= 50 {
                    self.server.reset_game_rng();
                    return;
                }
            } else {
                quiet = 0;
            }
            last = now;
        }
        panic!("the entity population never settled (last: {last:?})");
    }

    /// Tick until `f` holds, bounded by `max_ticks` game ticks.
    ///
    /// No wall-clock bound: every iteration is a local tick, paced to 1 ms of
    /// real time so chunk-io workers and the socket ferry can run in between,
    /// and a tick never blocks on a worker (the tick path posts to the io pool
    /// and polls). The tick count is the bound; a wall-clock deadline on top of
    /// it fires on a healthy-but-slow run (a whole-crate suite under a parallel
    /// release build is 10-50x slower than idle) and was the old flake.
    pub fn tick_until(
        &mut self,
        label: &str,
        max_ticks: u32,
        f: impl Fn(&Server) -> bool,
    ) {
        for _ in 0..max_ticks {
            if f(&self.server) {
                return;
            }
            self.tick();
            // Pace every tick to real time, as `FakeClient::step` does: a tick
            // budget that runs in microseconds gives the io pool and the socket
            // ferry no wall time at all, and under parallel load that alone made
            // the waits expire. Ticks stay the bound; the sleep only gives the
            // other threads their slice.
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            f(&self.server),
            "tick_until({label}) timed out after {max_ticks} ticks"
        );
    }

    /// Queue chunks in a radius around `pos` for load and tick until
    /// resident (missing region data synthesizes empty chunks — like the
    /// spawn-prepare path, loads always complete).
    ///
    /// The area is held for the duration of the wait: under worker
    /// starvation a chunk can arrive, age past the 200-tick unload grace
    /// and be evicted before the rest of the batch lands, which would make
    /// "all resident" unreachable. This mirrors the hold the server keeps
    /// for `SpawnPrepare` (framefix 2026-10-05).
    pub fn ensure_chunks(&mut self, at: BlockPos, radius: i32) {
        let c = ChunkPos::new(at.x >> 4, at.z >> 4);
        let mut hold = Vec::with_capacity(((2 * radius + 1) * (2 * radius + 1)) as usize);
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                let pos = ChunkPos::new(c.x + dx, c.z + dz);
                hold.push(pos);
                self.server.overworld_mut().world.request_load(pos);
            }
        }
        self.server.overworld_mut().world.set_spawn_hold(hold);
        self.tick_until("chunk load", IO_WAIT_TICKS, move |s| {
            (-radius..=radius)
                .flat_map(|dx| (-radius..=radius).map(move |dz| (dx, dz)))
                .all(|(dx, dz)| {
                    s.overworld()
                        .world
                        .chunks
                        .contains_key(&ChunkPos::new(c.x + dx, c.z + dz))
                })
        });
        self.server.overworld_mut().world.clear_spawn_hold();
    }

    /// Wait until the named player is present in the server's player list, bounded by [`IO_WAIT_TICKS`]
    /// game ticks.
    ///
    /// A join's placement is wall-clock-bound work: the socket ferry, the registry sync and the first chunk
    /// batch all run on other threads, so the tick count the placement needs scales with the host load, not
    /// with anything the game measures. `tick_until` returns as soon as the condition holds, so the generous
    /// io bound costs nothing when the host is fast. Setup paths that `/tp` a player or match it with a
    /// selector call this (or connect, which already waits) first: a bare-name `/tp` resolves the player
    /// through `Server::find_player`, and before the join lands that answers `argument.entity.notfound.player`.
    pub fn wait_player_present(&mut self, name: &str) {
        let nm = name.to_string();
        self.tick_until("the player is present", IO_WAIT_TICKS, move |s| {
            s.players.players.values().any(|p| p.identity.name == nm)
        });
    }

    /// Wait until the named player is `has_client_loaded()` — `ServerGamePacketListenerImpl.hasClientLoaded`
    /// (`ServerGamePacketListenerImpl`): the `PlayerLoaded` packet (or the 60-tick fallback)
    /// landed and the move gate is open — bounded by [`IO_WAIT_TICKS`] game ticks.
    ///
    /// The flag is set by work that crosses threads: the client's auto-ack waits for the first chunk batch's
    /// GameEvent 13, and chunk io plus the socket ferry pace both. A fixed small tick budget (the old 90)
    /// expires whenever several test binaries share the host, even though every tick is honest work. The io
    /// bound is the same one `ensure_chunks` uses and a healthy wait still ends the tick the flag lands.
    pub fn wait_client_loaded(&mut self, name: &str) {
        let nm = name.to_string();
        self.tick_until("the client is loaded", IO_WAIT_TICKS, move |s| {
            s.players.players.values().any(|p| p.identity.name == nm && p.has_client_loaded())
        });
    }

    /// Run a console command on the tick thread (op level 4). Returns the
    /// command's output text. The files the command wrote are on disk when it
    /// returns: plugin `storage.write-file` and the player/level saves land on
    /// the fs writer asynchronously, and a test reads them right after.
    pub fn cmd(&mut self, line: &str) -> String {
        let out = self.server.run_command(None, "testkit", line, 4);
        beichen_world::fswriter::drain();
        out
    }

    /// Queue a console command the way RCON does (`NetEvent::Command`) without running it: the next
    /// [`TestServer::gap`] runs it, as `MinecraftServer.waitUntilNextTick` runs a command that arrives in the wait.
    pub fn queue_console(&self, line: &str) {
        let (reply, _rx) = tokio::sync::oneshot::channel();
        self.inject(NetEvent::Command { source: "rcon".into(), line: line.into(), reply });
    }

    /// Run the wait between two ticks (`MinecraftServer.waitUntilNextTick`) for a moment: every queued console
    /// command runs now, before the next tick.
    pub fn gap(&mut self) {
        self.server.wait_until_next_tick(Instant::now() + Duration::from_millis(20));
    }

    /// Build the bot-suite test platform (bedrock + stone at y 199/200,
    /// air 201..=215, x/z in -15..=15) then set the suite gamerules
    /// (`tools/bots/lib/harness.js` `setupPlatform`).
    pub fn setup_platform(&mut self) {
        self.ensure_chunks(BlockPos::new(0, 200, 0), 1);
        // Pin the platform chunks (vanilla `/forceload`). An unviewed chunk unloads
        // after 200 ticks (`World::tick`), and a client handshake spends its ticks
        // waiting on socket and chunk io: under parallel load it can outlast that
        // grace before the player's view covers the platform, and then the setblocks
        // below silently miss. The pin keeps the platform resident for the whole test.
        self.cmd("forceload add -16 -16 16 16");
        // The platform chunks' entities are read asynchronously and take entity ids
        // (and so RNG draws) when they land: wait for the reads, so every test starts
        // from the same entity population whatever the io timing. `ensure_chunks`
        // queued the reads synchronously, so `Pending` is already visible here.
        for _ in 0..IO_WAIT_TICKS {
            if self.server.overworld().world.entity_loads_pending() == 0 {
                break;
            }
            self.tick();
            std::thread::sleep(Duration::from_millis(1));
        }
        // Every entity from here on keys its own `Entity.random` stream by a
        // spawn counter instead of its entity id (`entities::pin_entity_streams`),
        // so a goal-gated draw (`NearestAttackableTargetGoal.canUse`'s
        // `nextInt(10)` roll) no longer depends on how many entities the async
        // entity reads and the boot-time natural spawns happened to create.
        // `reset_game_rng` restarts the counter, so each measured window of a test
        // hands the same indices to the same spawns.
        beichen_server::gameplay::entities::pin_entity_streams();
        self.cmd("fill -15 199 -15 15 199 15 minecraft:bedrock");
        self.cmd("fill -15 200 -15 15 200 15 minecraft:stone");
        self.cmd("fill -15 201 -15 15 215 15 minecraft:air");
        self.cmd("difficulty normal");
        self.cmd("time set 6000");
        self.cmd("gamerule keep_inventory true");
        self.cmd("gamerule natural_health_regeneration false");
    }

    /// Arm the deterministic per-entity RNG keying for this server
    /// ([`beichen_server::gameplay::entities::pin_entity_streams`]):
    /// entities spawned from here on draw their `Entity.random` streams from
    /// a spawn counter instead of their entity id. Already armed by
    /// [`Self::setup_platform`]; a test that boots without the bot platform
    /// calls this itself before it spawns the entities it measures.
    pub fn pin_entity_streams(&mut self) {
        beichen_server::gameplay::entities::pin_entity_streams();
    }

    /// `/give` one item to a named player (syncs inventory). Fails on any
    /// unknown-item reply, case-insensitively: `give_impl` reports
    /// `unknown item minecraft:…` in lowercase, which the old capitalized
    /// `Unknown` prefix check let through silently.
    pub fn give(&mut self, name: &str, item: &str, count: i32) {
        let out = self.cmd(&format!("give {name} {} {count}", item_id(item)));
        let lower = out.to_ascii_lowercase();
        assert!(
            !lower.contains("unknown item")
                && !lower.starts_with("unknown")
                && !out.contains("error")
                && !out.contains("No player"),
            "give {item} failed: {out}"
        );
    }

    /// eids of every live non-player entity of `type_name` ("minecraft:zombie")
    /// in the overworld, ascending so callers index them deterministically.
    ///
    /// A test that asserts on "the zombies I just summoned" must filter the
    /// store by something MORE specific than the type: the world copy spawns
    /// its own passive/monster population naturally (bats in the caves under
    /// the platform, skeletons and zombies at y ≈ 24), and the count of those
    /// varies per boot. Prefer capturing the eid at summon time
    /// ([`Self::summon`]); use this only to count or locate a population a
    /// test controls.
    pub fn eids_of(&self, type_name: &str) -> Vec<i32> {
        let mut out: Vec<i32> = self
            .server
            .overworld()
            .entities
            .iter()
            .filter(|e| !e.removed && e.kind.type_name() == type_name)
            .map(|e| e.eid)
            .collect();
        out.sort_unstable();
        out
    }

    /// `/summon` with NBT and RETURN the new entity's eid.
    ///
    /// Same command, same eid diff and same coordinate rendering as
    /// [`Self::summon_eid`]; the second name is the one most call sites read
    /// better with. Both resolve a bare `type_name` through `item_id`, so
    /// `summon("zombie", …)` looks the entity up as `minecraft:zombie`: a
    /// raw-name diff used to miss the entity it had just summoned and panic.
    pub fn summon(&mut self, type_name: &str, x: f64, y: f64, z: f64, nbt: &str) -> i32 {
        self.summon_eid(type_name, x, y, z, nbt)
    }

    /// `/summon <type> <x> <y> <z> [nbt]` → the new entity's eid.
    ///
    /// The command's reply is vanilla's `commands.summon.success` ("Summoned
    /// new <name>", `SummonCommand`) and carries no id, so the eid is
    /// read back from the store: the newest entry of that type that was not
    /// there before the command.
    ///
    /// Each coordinate is written with a decimal point, so the requested `f64`
    /// IS the position the command uses: vanilla centres an absolute x/z token
    /// that has no decimal (`WorldCoordinate`), which is only what a
    /// raw integer token means. Ask for a half block (`1.5`) to get one.
    pub fn summon_eid(&mut self, type_name: &str, x: f64, y: f64, z: f64, nbt: &str) -> i32 {
        let want = item_id(type_name);
        let before: std::collections::HashSet<i32> =
            self.eids_of(&want).into_iter().collect();
        let (x, y, z) = (coord(x), coord(y), coord(z));
        let line = if nbt.is_empty() {
            format!("summon {want} {x} {y} {z}")
        } else {
            format!("summon {want} {x} {y} {z} {nbt}")
        };
        let out = self.cmd(&line);
        assert!(
            !out.contains("rror") && !out.contains("Unknown"),
            "summon failed: {out}"
        );
        self.eids_of(&want)
            .into_iter()
            .find(|eid| !before.contains(eid))
            .unwrap_or_else(|| panic!("{want} did not appear after `{line}`: {out}"))
    }

    /// `/summon <type> <x> <y> <z> {}` → the new entity's eid.
    ///
    /// The empty compound takes vanilla's NBT branch
    /// (`SummonCommand`: the `nbt` argument runs
    /// `createEntity(..., finalize = false)`), so `finalizeSpawn` never runs.
    /// The plain form (`/summon <type> <x> <y> <z>`, `finalize = true`)
    /// DOES, and any roll it makes can invalidate a test that
    /// asserts on the mob: a zombie is a baby ~5% of the time and a baby a
    /// chicken jockey 5% of those (`Zombie.finalizeSpawn`,
    /// `Zombie`) — a passenger never reports `onGround`, so
    /// "lands" never comes (gate wa1116i lost `honey_block` to one); a spider
    /// gets a skeleton rider 1% of the time (`Spider`); skeletons and
    /// illagers spawn with random equipment; slimes roll a size; horses and
    /// llamas roll attributes; sheep roll a colour. Use this helper wherever a
    /// test measures a mob's position, landing, health, damage, drops, pathing,
    /// size or variant, and the plain command only in a test of
    /// `finalizeSpawn` itself.
    pub fn summon_plain(&mut self, type_name: &str, x: f64, y: f64, z: f64) -> i32 {
        self.summon_eid(type_name, x, y, z, "{}")
    }

    /// `/summon <type> … {Tags:["<tag>"]}` → the new entity's eid, and the only
    /// entity carrying `tag`.
    ///
    /// The tag is the resolution key, not the type: a test that keeps a
    /// `find(|e| e.kind.type_name() == "minecraft:zombie")` around breaks the
    /// moment a second zombie exists (a stored chunk, a natural spawn — which
    /// `spawn_monsters` now really allows), and silently starts measuring the
    /// wrong entity instead of failing. `tag_eid` reads the tag back, so the
    /// lookup is exact however many others of the type are present.
    ///
    /// `nbt` may carry a `Tags` list already; if it does, it must contain
    /// `tag` (the caller is then responsible for it).
    pub fn summon_tagged(&mut self, type_name: &str, x: f64, y: f64, z: f64, tag: &str, nbt: &str) -> i32 {
        let nbt = if nbt.trim().is_empty() {
            format!("{{Tags:[\"{tag}\"]}}")
        } else if nbt.contains("Tags:") {
            nbt.to_string()
        } else {
            // `{...}` → `{Tags:[...],...}`.
            let body = nbt.trim().trim_start_matches('{').trim_end_matches('}');
            if body.trim().is_empty() {
                format!("{{Tags:[\"{tag}\"]}}")
            } else {
                format!("{{Tags:[\"{tag}\"]{body_with_comma}}}", body_with_comma = if body.starts_with(',') { body.to_string() } else { format!(",{body}") })
            }
        };
        let eid = self.summon_eid(type_name, x, y, z, &nbt);
        assert!(
            self.server.overworld().entities.iter().any(|e| e.eid == eid && e.tags.iter().any(|t| t == tag)),
            "the summoned {type_name} (eid {eid}) does not carry tag {tag:?}: {nbt}"
        );
        eid
    }

    /// The eid of the entity carrying scoreboard tag `tag`, or `None`.
    ///
    /// Exact by construction: tags are per-entity data, so a foreign entity of
    /// the same type can never be returned by mistake.
    pub fn tag_eid(&self, tag: &str) -> Option<i32> {
        self.server
            .overworld()
            .entities
            .iter()
            .find(|e| !e.removed && e.tags.iter().any(|t| t == tag))
            .map(|e| e.eid)
    }

    /// Teleport a named player server-side (`/tp` equivalent): the client
    /// must ack the resulting `player_position` — callers follow with
    /// `client.sync(srv)`.
    /// `/tp` a player to a position, leaving the server-side position
    /// authoritative on return.
    ///
    /// `/tp` on a player arms `awaiting_pos` and sends
    /// `ClientboundPlayerPositionPacket`; the position only becomes
    /// authoritative when `ServerboundAcceptTeleportationPacket` arrives
    /// (`ServerGamePacketListenerImpl.handleAcceptTeleportPacket`). Until then
    /// `updateAwaitingTeleport` drops every move claim, and — because it
    /// re-sends the teleport every 21 ticks — a test harness that cannot pump
    /// the client never converges.
    ///
    /// Leaving that ACK outstanding was a whole failure class: under VM load it
    /// landed several ticks into the test body and `p.pos` snapped back to the
    /// `tp` target, silently undoing whatever the test had set up since (a
    /// sleeping owner lifted off its bed, so `CatRelaxOnOwnerGoal` read air
    /// instead of the bed and never started).
    ///
    /// So `tp` applies the pending teleport immediately — exactly the state
    /// transition the ACK performs, through the same server seam
    /// (`Server::apply_pending_teleport_for_test`) — and consumes NO ticks.
    /// Tests that need a genuinely in-flight teleport use
    /// [`Self::tp_unsettled`].
    ///
    /// Coordinates are written with a decimal point, like [`Self::summon`]: the
    /// player lands on exactly the `f64` given, without vanilla's +0.5 block
    /// centring (`WorldCoordinate`).
    pub fn tp(&mut self, name: &str, x: f64, y: f64, z: f64) {
        self.tp_unsettled(name, x, y, z);
        self.settle_teleport(name);
    }

    /// `/tp` WITHOUT applying the pending teleport: the connection stays in
    /// `updateAwaitingTeleport`'s gated state until the client's ACK lands
    /// (or the 21-tick resend). Only for tests that exercise that gate.
    pub fn tp_unsettled(&mut self, name: &str, x: f64, y: f64, z: f64) {
        // `/tp` with a bare name resolves through `Server::find_player`, which answers "No player was
        // found" while the join is still crossing the socket ferry, the registry sync and the first chunk
        // batch — wall-clock-bound work whose tick count scales with the host load. A test that teleports a
        // joining player right after `connect` already holds the join's own waits, but a respawn or a
        // `connect_without_finish` path can still race the placement, so wait for the record on the io
        // budget before dispatching. A player that genuinely never joins still fails here, loudly and on
        // the same tick budget the other io waits use.
        if !self.server.players.players.values().any(|p| p.identity.name == name) {
            self.wait_player_present(name);
        }
        let (x, y, z) = (coord(x), coord(y), coord(z));
        let out = self.cmd(&format!("tp {name} {x} {y} {z}"));
        assert!(!out.contains("No entity") && !out.contains("found"), "tp failed: {out}");
    }

    /// Wait until the player's pending teleport has been ACKed, so the
    /// server-side position is the one `/tp` set.
    ///
    /// `/tp` on a player arms `awaiting_pos` and sends
    /// `ClientboundPlayerPositionPacket`; the position only becomes
    /// authoritative when `ServerboundAcceptTeleportationPacket` arrives
    /// (`ServerGamePacketListenerImpl.handleAcceptTeleportPacket`,
    /// `play.rs::accept_teleportation`). Meanwhile `updateAwaitingTeleport`
    /// ignores every move claim. A test that ends `tp` without this wait
    /// carries a LIVE pending teleport into its body: under load the ack lands
    /// some ticks later and `p.pos` snaps to the `tp` target then — silently
    /// undoing whatever the test moved the player to in between (a sleeper
    /// lifted out of its bed, a player teleported back out of an arena).
    ///
    /// The wait is bounded and needs no client: the fake client ACKs
    /// `ClientboundPlayerPositionPacket` on receipt (`client.rs`), so this
    /// only pumps ticks until the server has taken the ACK.
    pub fn settle_teleport(&mut self, name: &str) {
        let eid = self.eid(name);
        // Apply what the ACK would apply. No ticks are consumed, so a caller
        // that needs world state to advance between the move and the assertion
        // (`pet_shared_goals`' wolf, which must see its owner leave before
        // `FollowOwnerGoal`'s start delay elapses) keeps its whole budget.
        self.server.apply_pending_teleport_for_test(eid);
    }

    /// Entity id of a joined player by name (exact match).
    pub fn eid(&self, name: &str) -> i32 {
        self.server
            .find_player(name)
            .unwrap_or_else(|| panic!("no player {name}"))
    }

    /// Read a player's health server-side (the `data get entity Health`
    /// equivalent the bot baselines use).
    pub fn health(&self, name: &str) -> f32 {
        self.server
            .players.players
            .values()
            .find(|p| p.identity.name == name)
            .map(|p| p.health)
            .unwrap_or(f32::NAN)
    }

    /// On-failure diagnostic: every mob within `radius` blocks of `at`, one
    /// line each, plus the player's damage ring.
    ///
    /// Failing AI/damage tests used to report only a delta ("got 6.5"), which
    /// cannot distinguish a port bug from a second attacker. This census names
    /// the entities and the hits instead: call it from an assertion message
    /// (`assert!(cond, "…\n{}", srv.mob_census(at, 64.0))`) so a red run is
    /// self-explaining. Costs one store scan, so it belongs on the failure
    /// path, never in a loop.
    pub fn mob_census(&self, at: mc_data::math::Vec3, radius: f64) -> String {
        let mut rows: Vec<String> = self
            .server
            .overworld()
            .entities
            .iter()
            .filter(|e| {
                let (dx, dy, dz) = (e.pos.x - at.x, e.pos.y - at.y, e.pos.z - at.z);
                (dx * dx + dy * dy + dz * dz).sqrt() <= radius
            })
            .map(|e| {
                let kind = match &e.data {
                    beichen_player::entity::store::EntData::Mob(m) => {
                        format!("{} noai={}", m.type_name(), m.no_ai)
                    }
                    other => format!("{:?}", other.kind()),
                };
                let target = match &e.data {
                    beichen_player::entity::store::EntData::Mob(m) => m
                        .ai
                        .state
                        .target
                        .as_ref()
                        .map(|t| format!(" target={}", t.id))
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                format!(
                    "eid={} {kind} pos=({:.2},{:.2},{:.2}) d={:.1} removed={}{target}",
                    e.eid,
                    e.pos.x,
                    e.pos.y,
                    e.pos.z,
                    ((e.pos.x - at.x).powi(2) + (e.pos.y - at.y).powi(2) + (e.pos.z - at.z).powi(2)).sqrt(),
                    e.removed,
                )
            })
            .collect();
        rows.sort();
        let log: Vec<String> = self
            .server
            .player_damage_log()
            .iter()
            .map(|d| {
                format!(
                    "player={} {} dealt={:.2} after_shield={:.2} attacker={:?} direct={:?} at=({:.2},{:.2},{:.2})",
                    d.player, d.damage_type, d.dealt, d.after_shield, d.attacker, d.direct_type,
                    d.pos.x, d.pos.y, d.pos.z
                )
            })
            .collect();
        format!(
            "mob census within {radius} of ({:.2},{:.2},{:.2}): {} entity(ies)\n  {}\ndamage log ({}):\n  {}",
            at.x,
            at.y,
            at.z,
            rows.len(),
            if rows.is_empty() { "(none)".to_string() } else { rows.join("\n  ") },
            log.len(),
            if log.is_empty() { "(none)".to_string() } else { log.join("\n  ") },
        )
    }

    /// Food level of a named player.
    pub fn food(&self, name: &str) -> i32 {
        self.player(name).food
    }

    /// Absorption amount of a named player.
    pub fn absorption(&self, name: &str) -> f32 {
        self.player(name).absorption
    }

    /// Player record for `name` (panics if absent).
    pub fn player(&self, name: &str) -> &beichen_player::Player {
        self.server
            .players.players
            .values()
            .find(|p| p.identity.name == name)
            .unwrap_or_else(|| panic!("no player {name}"))
    }

    /// Mutable player record for `name` (test scaffolding: direct state
    /// edits the bots perform via RCON/kitchen-sink commands).
    pub fn player_mut(&mut self, name: &str) -> &mut beichen_player::Player {
        self.server
            .players.players
            .values_mut()
            .find(|p| p.identity.name == name)
            .unwrap_or_else(|| panic!("no player {name}"))
    }

    /// Registry block name at `pos` (server-authoritative, like
    /// `bot.blockAt` after the update lands).
    pub fn block_name(&self, pos: BlockPos) -> &'static str {
        self.server.overworld().world.block_state(pos).block().name()
    }

    /// Set food/saturation directly (`foodData` write — the bot suite
    /// drains hunger via the hunger effect + sprint-jumping; in-process we
    /// just set the levels).
    pub fn set_food(&mut self, name: &str, food: i32, saturation: f32) {
        let p = self.player_mut(name);
        p.food_data.food_level = food;
        p.food_data.saturation_level = saturation;
        p.food = food;
        p.saturation = saturation;
        p.sync_health();
    }

    /// Count of `item` across a player's 46 inventory slots.
    pub fn count_item(&self, name: &str, item: &str) -> i32 {
        self.player(name)
            .inventory
            .slots
            .iter()
            .filter_map(|s| s.0.as_ref())
            .filter(|s| s.item.name() == item_id(item))
            .map(|s| s.count)
            .sum()
    }

    /// Flat inventory slot index holding `item`, if any.
    pub fn find_slot(&self, name: &str, item: &str) -> Option<usize> {
        self.player(name)
            .inventory
            .slots
            .iter()
            .position(|s| {
                s.0.as_ref()
                    .is_some_and(|it| it.item.name() == item_id(item))
            })
    }

    /// Overwrite one flat inventory slot's stack with a bundle carrying
    /// `contents` — the `/item replace … components` equivalent for the
    /// `bundle_contents` component (the click path seeds it the same way).
    pub fn set_bundle_contents(&mut self, name: &str, flat: usize, contents: &[(&str, i32)]) {
        use mc_protocol::item::{DataComponent, ItemStackTemplate};
        let p = self.player_mut(name);
        let Some(stack) = p.inventory.slots[flat].0.as_mut() else { return };
        let items: Vec<ItemStackTemplate> = contents
            .iter()
            .map(|(item, count)| ItemStackTemplate {
                item: mc_data::item::Item::from_name(item).expect("item").0 as i32,
                count: *count,
                patch: Default::default(),
            })
            .collect();
        stack
            .patch
            .set_named("bundle_contents", DataComponent::ItemStackTemplates(items));
        p.inventory.dirty.insert(flat);
    }

    /// Registry name of a live entity's carried item (item entities only).
    pub fn item_entity_name(&self, eid: i32) -> Option<String> {
        let e = self.server.overworld().entities.iter().find(|e| e.eid == eid)?;
        match &e.data {
            beichen_player::entity::store::EntData::Item { stack, .. } => {
                Some(stack.item.name().to_string())
            }
            _ => None,
        }
    }

    /// Live item-entity positions (drops) server-side.
    pub fn item_entities(&self) -> Vec<(i32, mc_data::math::Vec3)> {
        self.server
            .overworld()
            .entities
            .iter()
            .filter(|e| e.kind == beichen_player::entity::store::EntityKind::Item)
            .map(|e| (e.eid, e.pos))
            .collect()
    }

    /// Live item-entity `(eid, velocity)` pairs (drops) server-side.
    pub fn item_entity_velocities(&self) -> Vec<(i32, mc_data::math::Vec3)> {
        self.server
            .overworld()
            .entities
            .iter()
            .filter(|e| e.kind == beichen_player::entity::store::EntityKind::Item)
            .map(|e| (e.eid, e.vel))
            .collect()
    }
}


/// Copy the default test world (`oracle-copy`) into a fresh temp dir.
fn stage_world() -> anyhow::Result<TempWorld> {
    copy_world(&resolve_source_world())
}

/// Public helper for reboot/persistence suites that own a [`TempWorld`] across
/// multiple sequential [`TestServer`] boots.
pub fn stage_world_copy() -> anyhow::Result<TempWorld> {
    stage_world()
}

/// Create an empty temporary world directory (no pre-existing region files),
/// suitable for void / schematic-bootstrapped profiles.
pub fn stage_empty_world() -> anyhow::Result<TempWorld> {
    TempWorld::empty()
}

/// The workspace root (the crate is `crates/testkit`).
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// `plugins = ["<name>", …]` from a profile file (top-level key) — the
/// guest plugins `xtask serve` stages into a slot's `plugins/` dir. Same
/// parser rules as `xtask/src/serve.rs` `profile_plugins`: top-level keys
/// only, multi-line arrays allowed.
fn profile_plugins(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let mut in_array = false;
    for line in text.lines() {
        let t = line.trim();
        if in_array {
            names.extend(quoted_strings(t));
            if t.contains(']') {
                in_array = false;
            }
            continue;
        }
        if t.starts_with('[') {
            break;
        }
        if let Some(rest) = t.strip_prefix("plugins") {
            if let Some(rest) = rest.trim_start().strip_prefix('=') {
                let rest = rest.trim();
                if let Some(q) = rest.strip_prefix('[') {
                    names.extend(quoted_strings(q));
                    if !q.contains(']') {
                        in_array = true;
                    }
                }
            }
        }
    }
    names
}

/// Every `"…"` literal in `s`.
fn quoted_strings(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(q) = rest.find('"') {
        rest = &rest[q + 1..];
        match rest.find('"') {
            Some(end) => {
                out.push(rest[..end].to_string());
                rest = &rest[end + 1..];
            }
            None => break,
        }
    }
    out
}

/// Component build root for tests. An explicit private target is authoritative:
/// never fall back to another worktree's shared guest if a component is missing.
/// `BEICHEN_PLUGIN_WASM_DIR` has Cargo's target layout, with `wasm32-wasip2`
/// beneath it and then `release`/`debug`.

pub fn plugin_wasm_dir(root: &Path) -> PathBuf {
    std::env::var_os("BEICHEN_PLUGIN_WASM_DIR")
        .map_or_else(|| root.join("crates/plugin-fixtures/target"), PathBuf::from)
        .join("wasm32-wasip2")
}

/// The test fixtures whose staged test manifest admits `127.0.0.1` for `egress`
/// (S13): the loopback sinks their testkit tests answer.
const TEST_LOOPBACK_SINK_PLUGINS: &[&str] = &["probe"];

/// One guest plugin into `<dest>/`: `<name>.wasm`, its manifest as
/// `<name>.toml` and `plugins/<name>/data/` as `<name>/` — the same layout
/// `xtask serve` writes into `run/t<k>/plugins/`. The wasm is the newer of
/// the `release` and `debug` builds: precheck builds debug guests and the gate
/// release ones into the same private dir, so a fixed order let an older build
/// of one profile shadow the fresh build of the other (precheck 2026-11-27 ran
/// a stale release `vanish.wasm` against a branch that changed the guest). An
/// unbuilt guest fails with the exact build command.
fn stage_plugin(dest: &Path, name: &str, world_dir: &Path) -> anyhow::Result<()> {
    let root = repo_root();
    let target = plugin_wasm_dir(&root);
    let wasm = ["release", "debug"]
        .into_iter()
        .map(|p| target.join(p).join(format!("{name}.wasm")))
        .filter(|p| p.is_file())
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, p)| p);
    let Some(wasm) = wasm else {
        // `BEICHEN_PLUGIN_WASM_DIR` is a Cargo target dir: the guests live under `<dir>/wasm32-wasip2/{release,debug}`.
        // Pointing it at `<dir>/wasm32-wasip2/release` (or unsetting it when `plugins/target` is empty) is what this names.
        anyhow::bail!(
            "missing plugin {name}: no {name}.wasm under {}/{{release,debug}}; build it first, (cd crates/plugin-fixtures && cargo build --release -p {name}), \
             or point BEICHEN_PLUGIN_WASM_DIR at the Cargo target dir (the parent of wasm32-wasip2)",
            target.display()
        );
    };
    std::fs::create_dir_all(dest)?;
    std::fs::copy(&wasm, dest.join(format!("{name}.wasm")))?;
    let manifest = root.join("crates/plugin-fixtures").join(name).join("plugin.toml");
    anyhow::ensure!(
        manifest.is_file(),
        "missing plugin manifest {}",
        manifest.display()
    );
    // The probe tests post to loopback sinks (`plugin_http_deliver`), which S13
    // refuses by default. Only the staged test copy of its manifest admits them.
    let mut text = std::fs::read_to_string(&manifest)?;
    if TEST_LOOPBACK_SINK_PLUGINS.contains(&name) {
        text.push_str("\n[egress]\nallow-hosts = [\"127.0.0.1\"]\n");
    }
    std::fs::write(dest.join(format!("{name}.toml")), text)?;
    let src_data = root.join("crates/plugin-fixtures").join(name).join("data");
    let dst_data = dest.join(name);
    std::fs::create_dir_all(&dst_data)?;
    if src_data.is_dir() {
        for entry in std::fs::read_dir(&src_data)? {
            let entry = entry?;
            let to = dst_data.join(entry.file_name());
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &to)?;
            } else {
                std::fs::copy(entry.path(), &to)?;
            }
        }
    }
    // The venue-bank manifest is world data (`xtask serve` `stage_plugin`):
    // the staged world's copy is the single source of truth for the guest's
    // `storage.read-config("arena_bank.json")`.
    let bank = world_dir.join("arena_bank.json");
    if bank.is_file() {
        std::fs::copy(&bank, dst_data.join("arena_bank.json"))?;
    }
    Ok(())
}

/// Recursive directory copy (the guest `data/` trees are small).
fn copy_dir(src: &Path, dst: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Copy `level.dat`, the root `arena_bank.json` when present, and every
/// overworld region file of `src` into a fresh temp dir. The returned
/// [`TempWorld`] owns the dir from its creation, so a failed copy still
/// cleans up.
fn copy_world(src: &Path) -> anyhow::Result<TempWorld> {
    anyhow::ensure!(
        src.join("level.dat").is_file(),
        "world not found at {} (run tools/vanilla-setup.md once)",
        src.display()
    );
    let world = TempWorld(std::env::temp_dir().join(format!(
        "beichen-testkit-{}-{}",
        std::process::id(),
        unique_suffix()
    )));
    let dir = world.path();
    let region_dst = dir.join("dimensions/minecraft/overworld/region");
    std::fs::create_dir_all(&region_dst)?;
    std::fs::copy(src.join("level.dat"), dir.join("level.dat"))?;
    let bank = src.join("arena_bank.json");
    if bank.is_file() {
        std::fs::copy(&bank, dir.join("arena_bank.json"))?;
    }
    let region_src = src.join("dimensions/minecraft/overworld/region");
    for e in std::fs::read_dir(&region_src)? {
        let e = e?;
        if e.file_name().to_string_lossy().ends_with(".mca") {
            std::fs::copy(e.path(), region_dst.join(e.file_name()))?;
        }
    }
    Ok(world)
}

fn unique_suffix() -> u64 {
    use std::sync::atomic::AtomicU64;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    t ^ (NEXT.fetch_add(1, Ordering::Relaxed) << 32)
}

impl Drop for TestServer {
    fn drop(&mut self) {
        // Land this session's queued file writes before the temp world (or a reboot over it) is used.
        beichen_world::fswriter::drain();
        self.shared.cancel.cancel();
        if let Some(rt) = self.rt.take() {
            rt.shutdown_timeout(Duration::from_millis(250));
        }
    }
}

#[cfg(test)]
mod plugin_artifact_tests {
    use super::*;

    /// Use subprocess environments: changing the current process environment
    /// would race every other in-process server test.
    #[test]
    fn private_guest_target_is_authoritative_and_unset_keeps_the_default() {
        let root = repo_root();
        match std::env::var("BEICHEN_TEST_ARTIFACT_CASE").as_deref() {
            Ok("default") => assert_eq!(
                plugin_wasm_dir(&root), root.join("crates/plugin-fixtures/target/wasm32-wasip2"),
            ),
            Ok("private") => {
                let private = PathBuf::from(std::env::var_os("BEICHEN_PLUGIN_WASM_DIR").unwrap());
                assert_eq!(plugin_wasm_dir(&root), private.join("wasm32-wasip2"));
                assert!(!private.exists());
                let error = stage_plugin(&private, "probe", &private).unwrap_err();
                assert!(error.to_string().contains("missing plugin probe"), "{error:#}");
                assert!(!private.exists(), "a missing explicit component never stages another branch");
            }
            _ => {
                let private = std::env::temp_dir().join(format!("missing-beichen-guests-{}", unique_suffix()));
                for case in ["default", "private"] {
                    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
                    command.args(["--exact",
                        "harness::plugin_artifact_tests::private_guest_target_is_authoritative_and_unset_keeps_the_default"])
                        .env("BEICHEN_TEST_ARTIFACT_CASE", case);
                    if case == "private" {
                        command.env("BEICHEN_PLUGIN_WASM_DIR", &private);
                    } else {
                        command.env_remove("BEICHEN_PLUGIN_WASM_DIR");
                    }
                    assert!(command.status().unwrap().success(), "{case} artifact resolution");
                }
            }
        }
    }
}
