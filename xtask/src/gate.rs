//! `cargo xtask gate`: the merge gate (plan W0.5).
//!
//! Local run, in order. `check` and `plugins` stop the gate when they fail (nothing else can run
//! on a tree that does not build); every later step runs whatever happened before it, and the
//! gate reports every verdict:
//!   check    `cargo check --workspace --all-targets --message-format short`
//!   plugins  Debug workspace fixtures and release components for every profile plugin, built
//!            into this checkout's private `target/guests` (`xtask::guests`), never the shared
//!            `plugins/target`; `run_local` pins BEICHEN_PLUGIN_WASM_DIR there and
//!            BEICHEN_REQUIRE_PLUGIN_WASM=1 so tests and serve see exactly this tree's guests.
//!   test     `cargo test --workspace --no-fail-fast`, then a rerun of only the failed tests by
//!            exact name (FLAKY when they pass, FAIL when one fails twice); with `--nextest`:
//!            `cargo nextest run --workspace --no-fail-fast --retries 0` (process per test) and
//!            `cargo test --workspace --doc`, rerun with an exact `test(=…)` filterset
//!   suite    vanilla slot A + `tools/bots/suite.sh`                (rerun once, only the failed scenarios)
//!   meetups  meetups slot B + `tools/bots/meetups_e2e.js` (all checks) (rerun once)
//!   packet_diff  `tools/bots/packet_diff.js` over the `GATE_SCENARIOS` set (every
//!            playtest-bug scenario + the UHC core) against the gate's oracle and slot A,
//!            after `suite` in the same thread. The `GATE_BLOCKING_SCENARIOS` (the playtest
//!            rows) fail the gate when they diverge on the run and on one rerun of only the
//!            diverging blocking scenarios (FLAKY when the rerun matches); the rest are
//!            report-only unless `BEICHEN_PACKET_DIFF_BLOCKING=1`. The full catalogue is nightly.
//!   tap      the front's decode tap reports no decode errors (over both slots, after
//!            everything above, so it covers the packet_diff traffic too)
//!   perf     (on by default for `--remote` gates, `--no-perf` skips; local gates need `--perf`)
//!            release build, then the candidate against main's kept gate
//!            binary, ABBA walk-50 60 s runs on the same host and slot: summed tick-thread
//!            on-cpu within `tolerance_pct` of main's (one more BAAB round when over).
//!            `docs/plan/perf-baseline.txt` is the verdict only when there is nothing to pair.
//!
//! Builds run first and one at a time (`prebuild`: test binaries, the release server, the perf
//! build), because three cargo builds at once OOM-killed a build host gate (wave86, 2026-10-25).
//! Then `test`, `suite`+`packet_diff` and `meetups` RUN concurrently: they share no slot (`test`
//! uses none, `suite` and its packet row own slot A, `meetups` owns slot B). The gate waits for
//! the slowest of them instead of their sum, and each prints its own wall time.
//!
//! Change scope (`change_reach`): `check`, `plugins` and `test` always run. `suite`,
//! `packet_diff`, `meetups` and `tap` run only when the branch (diffed from its merge base with
//! `origin/main`) touches something they serve or drive: the server, guests, profiles,
//! `xtask/`, `tools/bots/`, `tools/decode-tap/`, or any path not known to be inert. Perf runs
//! only when the server binary or `tools/bench/` can differ; when it is skipped, main's kept
//! binary is reflinked under the candidate's sha so the next paired verdict has it. Inert:
//! `*.md`, `docs/`, `artifacts/`, `ledger/`, `deploy/`, `crates/testkit/`. A file that Rust source
//! embeds with `include_str!`/`include_bytes!` is never inert, wherever it lives.
//! `BEICHEN_GATE_FULL=1` runs everything.
//!
//! The perf verdict is RELATIVE: the candidate and main's kept binary run back to back on the
//! same host, so host load cancels instead of failing waves. The fixed number in
//! `docs/plan/perf-baseline.txt` is printed as a report-only drift line; it decides only when
//! there is no main binary to pair with, through one `/proc/stat` sample of the build set
//! (`BEICHEN_PERF_QUIET_PCT`, default 20 %): quiet takes a single fail-closed run, busy is
//! INCONCLUSIVE. Every run waits for `beichen-bench-run.scope`, re-checks it immediately before
//! the start, and a run that still loses it is retried inside the same budget and ends
//! INCONCLUSIVE, never FAIL.
//! Since 26.2 (protocol 776) the slots run behind the Velocity+Via front by
//! default (mineflayer speaks 26.1); `--no-front` connects the bots directly.
//!
//! Every protocol-shaped choice follows the ACTIVE vanilla tree (`<root>/.vanilla/version.json`),
//! never a literal release: the bot stack (`BEICHEN_BOT_PROTOCOL`, `version::native_bots`), the
//! front jars (`front::jars_for`) and the bench's Purpur baseline (`purpur_pin`). So
//! `cargo xtask version activate 26.3` moves the whole gate to protocol 777 with no edit here, and
//! an unlisted release id fails the gate at its first line instead of running a suite against the
//! wrong protocol. `tools/AGENT-HARNESS.md`, "Gate at 26.3", is the activation checklist.
//! Both slots are stopped afterwards, whatever happened above.
//!
//! Remote run (`--remote <ssh-host> <sha>`): the same gate on a provisioned
//! build host checkout at `<sha>`. `--lane 1` (default) uses /srv/beichen-gate, slots 7,8;
//! `--lane 2` uses /srv/beichen-gate2 with its own lock, slots 10,11, so batch N+1 can
//! gate while batch N still runs. Both lanes run inside the build CPU set
//! (tools/cpuset.sh, `systemd-run --scope -p AllowedCPUs=`); the perf step moves its
//! servers to the bench set. Output is streamed and the remote exit code is propagated.
//! On build host itself (marker `/etc/beichen-build-host`) `--remote buildhost <sha>` runs the same script in place, no ssh.

use std::collections::BTreeSet;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::{ORACLE_GAME_PORT, ORACLE_RCON_PORT, RCON_PASS, Res, Slot, serve, sys};

const LOCAL_SLOTS: (u8, u8) = (1, 2);
/// One gate checkout on the build host, with its own lock and its own slots. Slots 7 and 8 avoid the
/// build host staging ports 25600-25639 and 25700-25739; slots 10 and 11 are the second port block
/// (game 25800/25810, RCON 25900/25910), the only free slots once staging (0-3), the workers
/// (4, 5, 6, 9) and lane 1 (7, 8) hold the first ten.
struct Lane {
    /// Scope tag: the gate runs in `beichen-<tag>.scope`, its servers in `beichen-<tag>-t<k>*.scope`;
    /// `systemctl stop 'beichen-gate1*'` tears a lane down without pid or image-name kills.
    tag: &'static str,
    checkout: &'static str,
    lock: &'static str,
    slots: (u8, u8),
    /// `nice` for the whole gate: the speculative lane yields to lane 1 under contention.
    nice: u8,
}
const LANES: [Lane; 2] = [
    Lane { tag: "gate1", checkout: "/srv/beichen-gate/beichenmc", lock: "/srv/beichen-gate/.lock", slots: (7, 8), nice: 0 },
    Lane { tag: "gate2", checkout: "/srv/beichen-gate2/beichenmc", lock: "/srv/beichen-gate2/.lock", slots: (10, 11), nice: 5 },
];

/// A slot that belongs to one of the gate lanes: `cargo xtask serve` refuses it unless the gate
/// itself starts it (`--gate-lane`).
pub(crate) fn is_gate_slot(k: u8) -> bool {
    LANES.iter().any(|lane| lane.slots.0 == k || lane.slots.1 == k)
}
/// The gate overlaps the `test`, `suite` and `meetups` runs only on a host with at least this much
/// RAM (`MemTotal`). build host has 14 GiB with staging resident and runs them one after another; the
/// build VM (48 GiB) overlaps them.
const OVERLAP_MIN_MEM_GIB: f64 = 32.0;

/// `MemTotal` of `/proc/meminfo` in GiB; `None` when it cannot be read (then the runs do not overlap).
fn host_mem_gib() -> Option<f64> {
    meminfo_total_gib(&fs::read_to_string("/proc/meminfo").ok()?)
}

fn meminfo_total_gib(meminfo: &str) -> Option<f64> {
    let line = meminfo.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kib: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib / (1024.0 * 1024.0))
}
const LOCAL_BUILD_JOBS: &str = "4";
/// Per lane. The build CPU set has 10 threads and two lanes can run at once (14 GB RAM, staging resident).
const REMOTE_BUILD_JOBS: &str = "8";
/// Build CPU set of tools/cpuset.sh (physical cores 0-4); `BEICHEN_BUILD_CPUS` overrides,
/// `BEICHEN_CPUSET=off` runs the remote gate unpinned. A unit test keeps this equal to the script's default.
const BUILD_CPUS: &str = "0-9";
const REMOTE_TOOLCHAIN_BIN: &str = "/opt/beichen/jdk-25/bin";
/// Default relative rustup toolchain path on the build host (override via
/// `BEICHEN_REMOTE_PLUGIN_TOOLCHAIN_BIN`).
const DEFAULT_REMOTE_PLUGIN_TOOLCHAIN_REL: &str =
    ".rustup/toolchains/1.98.1-x86_64-unknown-linux-gnu/bin";
/// Marker placed on dedicated CI/build hosts so `--remote <self>` runs in place.
const BUILD_HOST_MARKER: &str = "/etc/beichen-build-host";
const SELF_HOST_NAMES: [&str; 3] = ["buildhost", "localhost", "127.0.0.1"];
/// Perf smoke: scenario, bots and seconds; the baseline file holds the number to beat.
const PERF_BASELINE_FILE: &str = "docs/plan/perf-baseline.txt";
/// The on-cpu reference of THIS host, overriding the file's `walk50_oncpu_ms_per_tick` for the single-run
/// verdict and its drift line. Other hosts with different CPU/KVM topologies write their own value into
/// /etc/environment; unset on the default build host, the file's number stands.
const PERF_REFERENCE_ENV: &str = "BEICHEN_PERF_REFERENCE_MS";
const PERF_SPEC: &str = "smoke:walk:50:60";
/// The profile `run_v1.sh` serves for the perf spec (`OURS_PROFILE` default): its `plugins = [...]`
/// are the guests kept beside each perf binary.
const PERF_PROFILE_FILE: &str = "meetups.toml";
const PERF_BOTS: u32 = 50;
/// The perf release build's own target dir (`target-perf`): the perf binary keeps a fixed path for
/// `run_v1.sh` and its build never shares a dir with the gate's other cargo builds.
const PERF_TARGET_DIR: &str = "target-perf";
/// Above this busy share on the CPUs outside the bench set the perf result is flagged as not quiet.
const PERF_NOISY_OTHER_BUSY_PCT: f64 = 10.0;
/// Quiet guard of the single-run path (no main binary to pair with): the build set's busy
/// share over a 10 s `/proc/stat` window must be at most this (`BEICHEN_PERF_QUIET_PCT` overrides)
/// for a fixed-number verdict. A controlled A/B on build host (2026-10-14) measured on-cpu = 4.49 +
/// 0.0174 ms per 1 % of other-CPU busy (r = 0.91): every perf FAIL of that night ran at 65-89 %
/// other-CPU load and every PASS at 2-15 %, so a contended sample is no single-run verdict; it is
/// INCONCLUSIVE.
const PERF_QUIET_PCT: f64 = 20.0;
/// Rounds of the paired verdict: an ABBA round over the limit earns one BAAB round, judged on the
/// sums of both (see `perf_paired`).
const PERF_PAIRED_MAX_ROUNDS: u32 = 2;
/// Total waiting budget of the scope waits and retries (`BEICHEN_PERF_QUIET_WAIT_S`), spent in
/// `PERF_QUIET_STEP_S` steps; the `PERF_QUIET_SAMPLE_S` windows measure, they do not wait. Ten
/// minutes: with workers building, a longer budget mostly delays the next wave, and a scope that
/// never frees makes the step INCONCLUSIVE while the next gate gives the verdict.
const PERF_QUIET_WAIT_S: u64 = 600;
/// `Failure::subject` of a `packet_diff` row whose divergences are all in report-only scenarios
/// (or that found no oracle): logged, not fatal.
const PACKET_DIFF_REPORT_ONLY: &str = "packet_diff-report-only";

/// The `packet_diff` scenarios a merge gate runs: every playtest-bug row plus the
/// UHC core. Measured at **2 min 40 s** for the set (see
/// `tools/bots/PACKET-DIFF.md` §"The gate set"), against ~11 min for the whole
/// 28-scenario catalogue, which stays nightly.
///
/// `sprint`/`swim`/`inventory`/`crafting` are the playtest's inventory, FOV and
/// menu rows; `sneak`/`blockbreak`/`place`/`eat`/`bucket` the interaction rows;
/// `daycycle`/`daycycle60` the day rate; `respawn`/`death` the loading-screen row;
/// `border`/`pvpdeath`/`fall`/`lava`/`enderpearl` the P3 and UHC rows; `regen`
/// and `sound` the UHC healing rule and the undecodable-sound row. Left out of
/// the gate (nightly only) are the ones whose cost is pure wall time:
/// `crowd` (multi-bot), `melee`/`bow`/`gapple`/`potion`/`xp`/`chest`/`furnace`
/// (P2 event scenarios with long settle windows).
const GATE_SCENARIOS: &[&str] = &[
    "sprint", "swim", "inventory", "crafting",
    "sneak", "blockbreak", "place", "eat", "bucket",
    "daycycle", "daycycle60",
    "respawn", "death",
    "border", "pvpdeath", "fall", "lava", "enderpearl",
    "regen", "sound", "trial-cycle",
    // Combat sweep (2026-11-23): the bow, shield, deflect, living-flags, reach and stuck-arrow rows
    // matched vanilla 26.3 live (oracle vs ours, `tools/bots/PACKET-DIFF.md`, P3).
    "deflect", "shield_arrow", "bow", "living-flags", "reach", "stuckarrow",
    // Wind charge (explosion position at the hit, throw sound) and trident loyalty (entity-sourced throw sound),
    // PASS live 2026-11-23 after the fixes in this branch.
    "wind-charge", "trident-loyalty",
    // Mace smash (level event 2013, smash sound, neighbour knockback): PASS 5/5 live against the
    // 26.3 oracle on 2026-11-23 after mobs/ambient routed through play_mob_sound (isSilent gate).
    "mace-smash",
    // RedstoneLiveScenarios (2026-11-23): plate, dispenser, TNT prime, tripwire and both hopper rows. Oracle vs oracle
    // PASS 5/5 for each, and oracle vs ours PASS 5/5 on this tree (the dispenser: see `tools/bots/PACKET-DIFF.md`).
    "redstone-pressure-plate", "redstone-dispenser", "redstone-tnt-prime", "redstone-tripwire",
    "redstone-hopper-chain", "redstone-hopper-lock",
    "elytra", "elytra-durability", "portal-light", "portal-frame-break",
    // UHC core loop (2026-11-23, `wt/pdiffuhc`): the golden apple (consume sound to the eater, no server item
    // particles, slot), the ender pearl (pearl entity, teleport, 5 damage, instant-throw inventory resend) and the
    // healing drink plus harming splash. `uhc-gapple` and `uhc-pearl` PASS 5/5 against the 26.3 oracle with clean
    // controls; `uhc-harm` stays report-only (its control is not clean, see `tools/bots/PACKET-DIFF.md`).
    "uhc-gapple", "uhc-pearl", "uhc-harm",
    // UHC Nether mobs (2026-11-23, `wt/pdiffnether`): blaze fireballs and rods, the ghast fireball and a deflected kill,
    // the wither skeleton's wither, piglins against unarmoured and golden-helmet bots and a chest, and the magma cube's
    // split. Report-only until two consecutive gate passes (`tools/bots/PACKET-DIFF.md`); not in GATE_BLOCKING_SCENARIOS.
    "uhc-blaze", "uhc-ghast", "uhc-wither-skeleton", "uhc-piglin", "uhc-magma-cube",
    // UHC PvP part 4 (2026-11-23, `wt/pdiffpvp`): a hook on a player, the shield and the axe disable, the crit and
    // sprint hit, the enchanted sword and bow, fire and lava at the feet, the web and the 30-block water landing.
    // `uhc-rod`, `uhc-shield-axe` and `uhc-fire` PASS 5/5 against the 26.3 oracle with clean controls; the rest are
    // report-only (see `tools/bots/PACKET-DIFF.md`).
    "uhc-rod", "uhc-shield-axe", "uhc-crit-sprint", "uhc-enchants", "uhc-fire", "uhc-web-mlg",
    // UHC mobs (2026-11-23, `wt/pdiffmobs`): creeper (approach, swell, blast, melee drop), skeleton (shots, movement),
    // spider (leap, climb), witch (splash, drink when hurt) and enderman (stare aggro, arrow teleport). Report-only:
    // not in `GATE_BLOCKING_SCENARIOS` until two consecutive gate passes (`tools/bots/PACKET-DIFF.md`).
    "uhc-creeper", "uhc-skeleton", "uhc-spider", "uhc-witch", "uhc-enderman",
    // UHC fight moves (2026-11-24, `wt/pdiffuhc8`): lava bucket at the feet, flint and steel under the subject, a golden apple
    // eaten under a hit, the water bucket clutch, a hit on a subject stuck in a cobweb, and the orbs of a melee kill. Report-only
    // until two consecutive gate passes (`tools/bots/PACKET-DIFF.md`); not in GATE_BLOCKING_SCENARIOS.
    "uhc-lava-bucket", "uhc-flint-steel", "uhc-gapple-hit", "uhc-bucket-clutch", "uhc-cobweb-escape", "uhc-xp-pickup",
];

/// `Failure::subject` of a perf attempt that could not measure (no kept binary to pair against, the
/// bench scope never freed): the step reports INCONCLUSIVE instead of FAIL.
const PERF_INCONCLUSIVE: &str = "perf:inconclusive";
/// One scope-wait step; every retry of a refused `run_v1.sh` charges one to the budget.
const PERF_QUIET_STEP_S: u64 = 30;
/// The single `/proc/stat` window the perf step samples before deciding between a single run and
/// the paired verdict.
const PERF_QUIET_SAMPLE_S: u64 = 10;
/// `1` in the env of every `tools/bench/run_v1.sh` the gate starts: run_v1 refuses to bench while a
/// `beichen-gate*` unit is active, and the gate's own lane scope is one of them.
const GATE_PERF_ENV: (&str, &str) = ("BEICHEN_GATE_PERF", "1");
/// Every gate keeps its perf binary as `<PERF_BINS_DIR>/beichenmc-<sha8>` (reflinked; the bench
/// checks the server's cmdline for `beichenmc`), newest `PERF_BINS_KEEP` kept plus main's own.
/// `perf_paired` runs main's kept binary and the candidate ABBA on the same host: contention
/// then loads both sides alike. On 2026-10-17 the same binary read 4.68 and 8.08 ms/tick on-cpu
/// in two runs 20 minutes apart, so a single run against a fixed number says little about the
/// commit.
const PERF_BINS_DIR: &str = "/srv/beichen-bench/bins";
const PERF_BINS_KEEP: usize = 12;
/// Where `tools/bench/run_v1.sh` keeps its Purpur jars (`PURPUR_HOME`, `/srv/beichen-bench/purpur`
/// on build host and secondary host).
const PURPUR_HOME: &str = "/srv/beichen-bench/purpur";

/// A Purpur build the bench can compare against for one vanilla release.
///
/// The bench (`tools/bench/run_v1.sh`) pins a jar, the API `md5` of that build and the jar's own
/// sha256, and refuses to run on any mismatch; the gate only *reports* which build the active
/// tree maps to (it runs `SERVERS=ours`), so a missing jar is a SKIP line, never a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PurpurPin {
    jar: &'static str,
    /// Build number in the jar name (`purpur-26.3-2655.jar`, the API's `builds.latest`).
    build: &'static str,
}

/// The Purpur build for a vanilla release, or `None` when Purpur has no build for it yet.
///
/// 26.3 exists: `https://api.purpurmc.org/v2/purpur/26.3` answers
/// `{"builds":{"latest":"2655","all":["2634"…"2655"]}}` (fetched 2026-10-30), and
/// `purpur-26.3-2655.jar` (58,127,500 bytes, sha256 1feff23a…c4e69e57, the API's md5
/// 5965f22706e5250ebc7175fd376f0df5) is at `PURPUR_HOME`. `run_v1.sh` carries the same pin in its
/// `26.3)` case; `a_tree_id_picks_its_purpur_baseline` keeps the two in step.
fn purpur_pin(tree: &str) -> Option<PurpurPin> {
    Some(match tree {
        "26.3" => PurpurPin { jar: "purpur-26.3-2655.jar", build: "2655" },
        "26.2" => PurpurPin { jar: "purpur-26.2-2618.jar", build: "2618" },
        "26.1.2" => PurpurPin { jar: "purpur-26.1.2-2592.jar", build: "2592" },
        _ => return None,
    })
}

/// The bench's Purpur baseline for `tree`, as the lines the perf step prints (each gets the
/// `gate: ` prefix). Three cases:
///
/// * a build exists and its jar is in `home`: the build is on disk (the bench's own config check
///   re-verifies sha256/md5 whenever it actually starts the Purpur side);
/// * a build exists but the jar is not there: `perf: purpur SKIP (<jar> not in <home>)`;
/// * Purpur has no build for the release: `perf: purpur SKIP (no <tree> build)`.
///
/// The gate benches `SERVERS=ours` only — the verdict is the paired ABBA against the previous
/// BeichenMC binary — so a SKIP here is informational and never fails a wave. It says what a
/// manual `SERVERS="ours purpur" bash tools/bench/run_v1.sh` would compare against, which is the
/// number `tools/bench/RESULTS.md` records.
fn purpur_lines(tree: &str, home: &Path, is_file: impl Fn(&Path) -> bool) -> Vec<String> {
    match purpur_pin(tree) {
        Some(pin) => {
            let path = home.join(pin.jar);
            if is_file(&path) {
                vec![format!(
                    "perf: purpur {} ({} build {}) on disk at {}: `SERVERS=\"ours purpur\"` compares against it",
                    pin.jar,
                    tree,
                    pin.build,
                    path.display()
                )]
            } else {
                vec![format!(
                    "perf: purpur SKIP ({} build {} exists, {} not in {}; fetch https://api.purpurmc.org/v2/purpur/{}/{}/download)",
                    tree,
                    pin.build,
                    pin.jar,
                    home.display(),
                    tree,
                    pin.build
                )]
            }
        }
        None => vec![format!(
            "perf: purpur SKIP (no {tree} build; https://api.purpurmc.org/v2/purpur lists no {tree})"
        )],
    }
}

/// The tap rewrites its report every 10 s and on exit. Waiting a little longer
/// than that guarantees the report covers the whole e2e run.
const TAP_FLUSH_WAIT: Duration = Duration::from_secs(11);

/// The `GATE_SCENARIOS` that FAIL the gate when they diverge from the vanilla oracle (the rest
/// stay report-only): the playtest-bug rows of 2026-10-24/25 that PASSed in a merge-gate run
/// (wave86b, 2026-10-25) — inventory (row 5), sprint FOV (row 6), swim pose (row 7), the day
/// rate (row 8), the sound kick (row 9), respawn (row 3) — plus `sneak`. A bug the human already
/// found must not come back. Isolated passes are not enough: in October `crafting` diverged in a
/// gate after passing alone, and `place` passed alone but not after the suite had used the slot.
/// Promote a report-only scenario here once it PASSes in two
/// consecutive gate logs (`gate: packet_diff  PASS <name>`); `BEICHEN_PACKET_DIFF_BLOCKING=1`
/// makes every scenario blocking.
///
/// Promoted 2026-11-24 after at least three consecutive gate PASSes (nextwave11, nextwave13b,
/// nextwave14; most of them also in nextwave6 to nextwave9): `border`, `crafting`, `daycycle`,
/// `death`, `eat`, `enderpearl`, `fall`, `lava`, `place`, `pvpdeath`, `regen` (8/8 gates), `bow`,
/// `deflect`, `elytra`, `elytra-durability`, `living-flags`, `portal-frame-break`, `portal-light`,
/// `reach`, `shield_arrow`, `stuckarrow`, `trial-cycle`, `trident-loyalty`, `wind-charge` (5/5),
/// `blockbreak`, `mace-smash` (3/3). Still report-only after two gate PASSes (nextwave13b,
/// nextwave14): `bucket`, `uhc-gapple`, `uhc-pearl` and the `redstone-*` rows (the dispenser had
/// one extra spawn in 11 dedicated-oracle runs); after one: `uhc-harm` (DIFF in nextwave13b) and
/// the UHC PvP rows; `uhc-fire` diverged in nextwave14.
///
/// Promoted 2026-11-24 after four consecutive gate PASSes (nextwave14 to nextwave17): `uhc-gapple`,
/// `uhc-pearl`, the UHC PvP rows `uhc-rod`, `uhc-shield-axe`, `uhc-crit-sprint`, `uhc-enchants`,
/// `uhc-web-mlg`, and `redstone-pressure-plate`, `redstone-tnt-prime`, `redstone-tripwire`,
/// `redstone-hopper-chain`, `redstone-hopper-lock`. Kept report-only despite four PASSes:
/// `uhc-harm` (its oracle-vs-oracle control is not clean) and `redstone-dispenser` (the extra
/// spawn above); `bucket` diverged in nextwave16; the Nether and mob rows (`uhc-skeleton`,
/// `uhc-piglin`, `uhc-magma-cube` with three PASSes) wait for more.
///
/// Promoted 2026-11-24 after four consecutive gate PASSes (nextwave17 to nextwave20): `bucket`,
/// `uhc-fire`, `uhc-wither-skeleton`, and `uhc-skeleton`, `uhc-spider`, `uhc-witch`, which also ran
/// 5/5 ours-vs-oracle and 5/5 oracle-vs-oracle in a dedicated triage on int14. Kept report-only:
/// `uhc-magma-cube` and `uhc-piglin` (their stale-mob race is unfixed: the wait that fixed it for the other
/// mob rows made both worse), `uhc-harm` (control), `uhc-creeper` and `uhc-enderman`
/// (three gate PASSes), `redstone-dispenser`, `uhc-blaze`, `uhc-ghast`.
const GATE_BLOCKING_SCENARIOS: &[&str] = &[
    "sprint", "swim", "inventory", "daycycle60", "sound", "respawn", "sneak",
    "border", "crafting", "daycycle", "death", "eat", "enderpearl", "fall", "lava", "place", "pvpdeath", "regen",
    "bow", "deflect", "elytra", "elytra-durability", "living-flags", "portal-frame-break", "portal-light", "reach",
    "shield_arrow", "stuckarrow", "trial-cycle", "trident-loyalty", "wind-charge", "blockbreak", "mace-smash",
    "uhc-gapple", "uhc-pearl", "uhc-rod", "uhc-shield-axe", "uhc-crit-sprint", "uhc-enchants", "uhc-web-mlg",
    "redstone-pressure-plate", "redstone-tnt-prime", "redstone-tripwire", "redstone-hopper-chain",
    "redstone-hopper-lock", "bucket", "uhc-fire", "uhc-skeleton", "uhc-spider", "uhc-witch", "uhc-wither-skeleton",
];
const FLAKES_FILE: &str = "docs/plan/flakes.md";
/// Known failing tests owned by an open plan item; see `Gate::test`.
const QUARANTINE_FILE: &str = "docs/plan/quarantine.txt";
const FLAKES_HEADER: &str = "# Flaky gate steps\n\n\
Rows are appended by `cargo xtask gate` when a step fails and passes on its single rerun.\n\n\
| Test or step | Date (UTC) | Gate SHA | First failure |\n\
|---|---|---|---|\n";

#[derive(Debug)]
struct Opts {
    slots: (Slot, Slot),
    front: bool,
    remote: Option<(String, String)>,
    /// Gate lane (1 or 2); only meaningful with `--remote`.
    lane: usize,
    perf: bool,
    /// `cargo nextest run` instead of `cargo test` for the workspace tests (opt-in, see `Gate::test`).
    nextest: bool,
}

/// A failed attempt: the failing subject (test or bot name, if one is named)
/// and the human-readable reason.
#[derive(Debug)]
struct Failure {
    subject: Option<String>,
    reason: String,
}

impl From<String> for Failure {
    fn from(reason: String) -> Self {
        Failure { subject: None, reason }
    }
}

impl From<&str> for Failure {
    fn from(reason: &str) -> Self {
        Failure::from(reason.to_string())
    }
}

/// A failed test run: the reason, the non-quarantined failing test names, and the targets whose
/// binary died on a signal (both empty when nothing could be parsed: a build error).
#[derive(Debug)]
struct TestFailure {
    reason: String,
    failing: Vec<String>,
    /// Test targets whose binary died on a signal (`crashed_targets`): rerun whole, never by name.
    crashed: Vec<String>,
}

impl From<String> for TestFailure {
    fn from(reason: String) -> Self {
        TestFailure { reason, failing: Vec::new(), crashed: Vec::new() }
    }
}

type Attempt = Result<(), Failure>;

struct Captured {
    code: i32,
    out: String,
}

struct Gate {
    root: PathBuf,
    sha: String,
    jobs: String,
    front: bool,
    perf: bool,
    nextest: bool,
    a: Slot,
    b: Slot,
    /// Release id of the active vanilla tree (`.vanilla/version.json`); every protocol-shaped
    /// choice below comes from it.
    tree: String,
    /// Steps that could not measure (`PERF_INCONCLUSIVE`), named on the final `gate: PASS` line.
    inconclusive: Mutex<Vec<String>>,
}

pub fn gate(args: &[String]) -> Res<i32> {
    let opts = parse_opts(args)?;
    match &opts.remote {
        Some((host, sha)) => run_remote(&opts, host, sha),
        None => run_local(&opts),
    }
}

fn parse_opts(args: &[String]) -> Res<Opts> {
    let mut slots = None;
    let mut front = true;
    let mut remote = None;
    let mut lane = None;
    let mut perf = None;
    let mut nextest = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--slots" => slots = Some(parse_slot_pair(it.next().ok_or("--slots needs A,B")?)?),
            "--front" => front = true,
            "--no-front" => front = false,
            "--perf" => perf = Some(true),
            "--no-perf" => perf = Some(false),
            "--nextest" => nextest = true,
            "--lane" => {
                let v = it.next().ok_or("--lane needs 1 or 2")?;
                lane = Some(match v.as_str() {
                    "1" => 1,
                    "2" => 2,
                    _ => return Err(format!("--lane must be 1 or 2, got '{v}'")),
                });
            }
            "--remote" => {
                let host = it.next().ok_or("--remote needs <ssh-host> <sha>")?;
                let sha = it.next().ok_or("--remote needs <ssh-host> <sha>")?;
                if !valid_host(host) {
                    return Err(format!("bad ssh host '{host}'"));
                }
                if !valid_sha(sha) {
                    return Err(format!("sha must be 7-40 lowercase hex digits, got '{sha}'"));
                }
                remote = Some((host.clone(), sha.clone()));
            }
            other => return Err(format!("unknown gate argument '{other}'")),
        }
    }
    if lane.is_some() && remote.is_none() {
        return Err("--lane selects a remote gate checkout and needs --remote <ssh-host> <sha>".to_string());
    }
    let lane = lane.unwrap_or(1);
    let default_slots = if remote.is_some() { LANES[lane - 1].slots } else { LOCAL_SLOTS };
    let slots = match slots {
        Some(pair) => pair,
        None => (slot(default_slots.0)?, slot(default_slots.1)?),
    };
    // The perf smoke needs the bench machinery (tools/bench/run_v1.sh, build host): default on for the build host
    // gate (`--remote`) now that docs/plan/perf-baseline.txt holds a quiet gate-configuration number
    // (2026-10-12); a local gate still needs an explicit `--perf`.
    let perf = perf.unwrap_or(remote.is_some());
    Ok(Opts { slots, front, remote, lane, perf, nextest })
}

fn slot(k: u8) -> Res<Slot> {
    Slot::parse(&k.to_string())
}

fn parse_slot_pair(v: &str) -> Res<(Slot, Slot)> {
    let (a, b) = v
        .split_once(',')
        .ok_or_else(|| format!("--slots needs A,B, got '{v}'"))?;
    let (a, b) = (Slot::parse(a)?, Slot::parse(b)?);
    if a.k == b.k {
        return Err(format!("--slots needs two distinct slots, got '{v}'"));
    }
    Ok((a, b))
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'@'))
}

fn valid_sha(sha: &str) -> bool {
    (7..=40).contains(&sha.len())
        && sha.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn run_remote(opts: &Opts, host: &str, sha: &str) -> Res<i32> {
    let front = if opts.front { " --front" } else { " --no-front" };
    let perf = if opts.perf { " --perf" } else { " --no-perf" };
    let perf = format!("{perf}{}", if opts.nextest { " --nextest" } else { "" });
    let (a, b) = opts.slots;
    let lane = &LANES[opts.lane - 1];
    let script = remote_script(lane, sha, (a.k, b.k), front, &perf, build_cpus_pin().as_deref());
    let local = host_is_local(host, Path::new(BUILD_HOST_MARKER).exists());
    let place = if local { "local (build host)" } else { host };
    println!("gate: remote {place} at {sha} (lane {}, slots {},{})", opts.lane, a.k, b.k);
    let status = if local {
        Command::new("bash").arg("-c").arg(&script).status().map_err(|e| format!("spawn bash: {e}"))?
    } else {
        Command::new("ssh").arg(host).arg(&script).status().map_err(|e| format!("spawn ssh: {e}"))?
    };
    Ok(status.code().unwrap_or(1))
}

/// `--remote <host>` runs in place when the host names this machine: `local`, or one of the build host aliases
/// on a machine carrying the build host marker. Anywhere else (WSL) it stays an ssh.
fn host_is_local(host: &str, marker_present: bool) -> bool {
    host == "local" || (marker_present && SELF_HOST_NAMES.contains(&host))
}

/// The build CPU list the remote gate is pinned to: `BEICHEN_BUILD_CPUS`, else `BUILD_CPUS`; `None` with
/// `BEICHEN_CPUSET=off`. Read here, not in `remote_script`, so that stays a pure function of its arguments
/// (a host whose /etc/environment sets the variables, like secondary host, must not change what its tests see).
fn build_cpus_pin() -> Option<String> {
    if env::var("BEICHEN_CPUSET").is_ok_and(|v| v == "off") {
        return None;
    }
    Some(env::var("BEICHEN_BUILD_CPUS").unwrap_or_else(|_| BUILD_CPUS.to_string()))
}

/// The command the build host runs for one lane: its lock, then the whole gate inside the build CPU
/// set `cpus` (tools/cpuset.sh uses the same scope; `None` runs it unpinned), then the checkout at `sha`.
fn remote_script(lane: &Lane, sha: &str, slots: (u8, u8), front: &str, perf: &str, cpus: Option<&str>) -> String {
    let pin = match cpus {
        None => String::new(),
        // `env` carries the marker that tells nested tools/cpuset.sh callers (cargo-slot.sh, run_v1.sh)
        // which set this process tree already runs in.
        Some(cpus) => format!(
            "systemd-run --scope --quiet --collect --unit=beichen-{tag} --slice=beichen-build.slice \
             --description='beichen gate lane' -p AllowedCPUs={cpus} \
             env BEICHEN_CPUSET_ACTIVE=build BEICHEN_CPUSET_CPUS={cpus} BEICHEN_SCOPE_TAG={tag} ",
            tag = lane.tag
        ),
    };
    let nice = if lane.nice > 0 { format!("nice -n {} ", lane.nice) } else { String::new() };
    // `\$PATH` survives the outer ssh shell and expands in the login shell.
    // `-f` + `clean docs/plan`: the gate's own flakes.md edits never block the next
    // checkout (FLAKY rows are printed as `gate: <step> FLAKY`; copy them into git).
    format!(
        "flock {} {pin}{nice}bash -lc \"cd {} && git fetch -q origin && \
         git checkout -q -f --detach {sha} && git clean -fdq docs/plan && \
         BEICHEN_PLUGIN_TOOLCHAIN_BIN=\\${{BEICHEN_REMOTE_PLUGIN_TOOLCHAIN_BIN:-\\$HOME/{DEFAULT_REMOTE_PLUGIN_TOOLCHAIN_REL}}} PATH={REMOTE_TOOLCHAIN_BIN}:\\$PATH CARGO_BUILD_JOBS={REMOTE_BUILD_JOBS} CARGO_INCREMENTAL=0 \
         cargo xtask gate --slots {},{}{front}{perf}\"",
        lane.lock, lane.checkout, slots.0, slots.1
    )
}

fn run_local(opts: &Opts) -> Res<i32> {
    let root = PathBuf::from(sys::output("git", ["rev-parse", "--show-toplevel"])?.trim());
    let sha = sys::output("git", ["rev-parse", "HEAD"])?.trim().to_string();
    // Everything the gate runs sees this checkout's own guests: the private
    // target in `xtask::guests`, never the shared `plugins/target`.
    crate::guests::pin(&root);
    // The active tree decides the bot stack, the front jars and the Purpur baseline. Reading it
    // (and validating both tables) BEFORE anything starts makes an unlisted release a gate-start
    // error instead of a half-run suite against the wrong protocol.
    let tree = crate::version::active_id_at(&root)
        .map_err(|e| format!("cannot read the active vanilla tree under {}: {e}", root.display()))?;
    let bots = crate::version::native_bots(&tree)?;
    let jars = crate::front::jars_for(&tree)?;
    let gate = Gate {
        root,
        sha,
        jobs: env::var("CARGO_BUILD_JOBS").unwrap_or_else(|_| LOCAL_BUILD_JOBS.to_string()),
        front: opts.front,
        perf: opts.perf,
        nextest: opts.nextest,
        a: opts.slots.0,
        b: opts.slots.1,
        tree,
        inconclusive: Mutex::new(Vec::new()),
    };
    println!("gate: sha {}", gate.sha);
    println!("gate: {}", gate.stack_line(bots, jars));
    let run = gate.run_steps();
    // Stop both slots whatever happened above.
    let stop = gate.stop_slots();
    if let Err(e) = &stop {
        eprintln!("gate: stop reason: {e}");
    }
    println!("gate: stop {}", if stop.is_ok() { "PASS" } else { "FAIL" });
    match (run, stop) {
        (Err(step), _) => {
            println!("gate: FAIL {step}");
            Ok(1)
        }
        (Ok(()), Err(_)) => {
            println!("gate: FAIL stop");
            Ok(1)
        }
        (Ok(()), Ok(())) => {
            println!("{}", summary_line(&gate.inconclusive.lock().expect("inconclusive steps")));
            Ok(0)
        }
    }
}

impl Gate {
    /// One line naming every protocol-shaped choice, so a gate log says which protocol it gated.
    fn stack_line(&self, bots: Option<&str>, jars: crate::front::JarSet) -> String {
        let purpur = match purpur_pin(&self.tree) {
            Some(p) => format!("purpur {}", p.jar),
            None => format!("no purpur {} build", self.tree),
        };
        match bots {
            Some(proto) => format!(
                "vanilla {} (bots: native {proto} via tools/bots/node{}; front: {} + {}; {purpur})",
                self.tree,
                proto.replace('.', ""),
                jars.velocity,
                jars.via.join(" + "),
            ),
            None => format!(
                "vanilla {} (bots: default 26.1 stack + the ore-diff 26.2 stack; front: {} + {}; {purpur})",
                self.tree,
                jars.velocity,
                jars.via.join(" + "),
            ),
        }
    }

    /// The environment every bot-speaking step gets: the native stack of the active tree, when it
    /// has one. Bots that speak the tree's own protocol need no Via translation; leaving the
    /// variable unset keeps the 26.1 default stack (which reaches a 26.2/26.3 backend through the
    /// front) and `suite.sh`'s own 26.2 diff stack.
    fn bot_env(&self) -> Res<Vec<(&'static str, &'static str)>> {
        Ok(match crate::version::native_bots(&self.tree)? {
            Some(proto) => vec![("BEICHEN_BOT_PROTOCOL", proto)],
            None => Vec::new(),
        })
    }

    /// Runs every step and reports every verdict. Only the build steps (`check`, `plugins`) stop the
    /// gate: nothing after them can run on a tree that does not build. A failing `test` no longer hides
    /// whether the bot suites, the tap and perf pass. Returns the failing step names, comma-joined.
    fn run_steps(&self) -> Result<(), String> {
        // A stale report from an earlier run must never satisfy step `tap`.
        for slot in [self.a, self.b] {
            let _ = fs::remove_file(self.tap_report(slot));
        }
        self.step("check", false, || self.check(), || {})?;
        self.step("plugins", false, || self.plugins(), || {})?;
        // Change scope: the server-facing steps run only when the branch can change what they
        // measure. `test` always runs (it is where test-only changes are proved).
        let reach = self.reach();
        println!("gate: scope {}", reach.why);
        let mut failed: Vec<String> = Vec::new();
        // (0) Every build runs ONE AT A TIME before the overlapped phase, which then only runs
        // binaries (each step's own cargo call is a no-op). Overlapping them OOM-killed wave86's
        // gate on build host (2026-10-25: the debug test build, the release server build `serve` runs
        // for suite/meetups, and the perf build together pushed the 14 GB host into a global OOM
        // with staging resident). A build that fails here is reported by the step that needs it.
        self.prebuild(&reach);
        // (a) `test`, `suite` and `meetups` RUN concurrently on a host with room for it: they are
        // isolated (the test run uses no server slot, `suite` owns slot A, `meetups` slot B), and
        // overlapped the gate waits for the slowest instead of the sum. See
        // `docs/plan/notes/test-method.md` §P4.2. On a host under `OVERLAP_MIN_MEM_GIB` (build host:
        // 14 GB with staging resident) they run one after another, as before 2026-10-24: the
        // parallel testkit run alone fills most of that memory.
        //
        // `test_step` keeps its own rerun/retry logic (it needs the failure list); the step
        // wrapper handles the two bot suites.
        let run_test = || {
            let started = Instant::now();
            let r = self.test_step().err();
            println!("gate: test wall {}s", started.elapsed().as_secs());
            r
        };
        let run_suite = || {
            if !reach.bots {
                println!("gate: suite SKIP (scope: the server, guests and bot tools are unchanged)");
                println!("gate: packet_diff SKIP (scope)");
                return (None, None);
            }
            // The rerun repeats only the scenarios the first run failed (`suite.sh --only`), as the
            // test step reruns only its failed tests: rerunning the whole suite let a second,
            // unrelated flake fail the step (nextwave19, 2026-11-24: a pearl teleport, then an oracle
            // timeout in `place_diff`). A failure that names no scenario reruns everything.
            let mut only: Vec<String> = Vec::new();
            let failed = self
                .step(
                    "suite",
                    true,
                    || {
                        let mut failed_names = Vec::new();
                        let r = self.suite_step(&only, &mut failed_names);
                        only = failed_names;
                        r
                    },
                    || stop_quietly(self.a),
                )
                .err();
            // The differential packet row rides along: it needs slot A and the oracle, which
            // `suite` just left warm, and nothing it shares with `test` or `meetups` (slot B). It
            // runs BEFORE `tap` reads the tap reports, so the tap covers it too.
            let packet = match self.packet_diff_step() {
                Ok(()) => None,
                Err(f) => {
                    eprintln!("gate: packet_diff reason: {}", f.reason);
                    // Report-only (`REPORT`/`SKIP`): logged, the verdict is not affected. Only a
                    // blocking row's subject is `None`.
                    if f.subject.as_deref() == Some(PACKET_DIFF_REPORT_ONLY) { None } else { Some("packet_diff".to_string()) }
                }
            };
            (failed, packet)
        };
        let run_meetups = || {
            if !reach.bots {
                println!("gate: meetups SKIP (scope: the server, guests and bot tools are unchanged)");
                return None;
            }
            self.step("meetups", true, || self.meetups_step(), || stop_quietly(self.b)).err()
        };
        let overlap = host_mem_gib().is_some_and(|g| g >= OVERLAP_MIN_MEM_GIB);
        let runs_started = Instant::now();
        let (test_failed, bot_failed, packet_failed) = if overlap {
            std::thread::scope(|scope| {
                let test = scope.spawn(run_test);
                let suite = scope.spawn(run_suite);
                let meetups = scope.spawn(run_meetups);
                let join = |h: std::thread::ScopedJoinHandle<'_, Option<String>>| {
                    h.join().unwrap_or_else(|_| Some("panicked".into()))
                };
                let (suite_failed, packet) = suite.join().unwrap_or((Some("panicked".into()), None));
                (join(test), [suite_failed, join(meetups)], packet)
            })
        } else {
            let test_failed = run_test();
            let (suite_failed, packet) = run_suite();
            (test_failed, [suite_failed, run_meetups()], packet)
        };
        failed.extend(test_failed);
        for f in bot_failed.into_iter().flatten() {
            failed.push(f);
        }
        println!(
            "gate: test, suite+packet_diff, meetups wall {}s ({})",
            runs_started.elapsed().as_secs(),
            if overlap { "concurrent" } else { "sequential: host under the overlap memory floor" },
        );
        // Differential packet row (see `packet_diff_step`): a divergence in a
        // `GATE_BLOCKING_SCENARIOS` scenario fails the gate, the others are logged only. See
        // `docs/plan/notes/test-method.md` §P1. It ran in the suite thread, after `suite` and on
        // slot A's warm server.
        if let Some(name) = packet_failed {
            failed.push(name);
        }
        if !self.front {
            println!("gate: tap SKIP (no --front)");
        } else if !reach.bots {
            println!("gate: tap SKIP (scope: no slot served traffic)");
        } else {
            failed.extend(self.step("tap", false, || self.tap(), || {}).err());
        }
        if !self.perf {
            println!("gate: perf SKIP (--no-perf, or a local gate without --perf)");
        } else if !reach.perf {
            println!("gate: perf SKIP (scope: the server binary is unchanged)");
            self.inherit_base_perf_bin();
        } else {
            failed.extend(self.step("perf", true, || self.perf_step(), || stop_quietly(self.a)).err());
        }
        if failed.is_empty() { Ok(()) } else { Err(failed.join(",")) }
    }

    /// Step `test`: one full run, then a rerun of only the tests that failed (not the whole workspace).
    /// A test that fails and then passes is flaky: logged to `FLAKES_FILE`, the step passes as FLAKY.
    /// A test that fails twice fails the step. Failures listed in `QUARANTINE_FILE` never fail it.
    /// A test binary that died on a signal printed no FAILED line for the tests it was running, so
    /// a rerun by name would skip them: that target is rerun whole, and it is flaky only if the
    /// whole rerun passes (gate `uhc1109j`, 2026-11-10: two SIGBUS binaries counted as nothing).
    fn test_step(&self) -> Result<(), String> {
        let first = match self.test(None) {
            Ok(()) => {
                println!("gate: test PASS");
                return Ok(());
            }
            Err(f) => f,
        };
        eprintln!("gate: test reason: {}", first.reason);
        let names = first.failing.clone();
        if names.is_empty() && first.crashed.is_empty() {
            // A build error, or a non-zero exit nothing explains: nothing to rerun.
            println!("gate: test FAIL");
            return Err("test".into());
        }
        if let Some(stem) = first.crashed.iter().find(|t| !t.starts_with("-p ")) {
            // cargo printed no `to rerun pass` line for this binary: it cannot be rerun alone.
            println!("gate: test binary {stem} crashed and cannot be rerun alone");
            println!("gate: test FAIL");
            return Err("test".into());
        }
        let mut twice = Vec::new();
        if !names.is_empty() {
            println!("gate: test rerunning only the {} failed test(s): {}", names.len(), names.join(", "));
            if let Err(f) = self.test(Some(names.as_slice())) {
                eprintln!("gate: test rerun reason: {}", f.reason);
                twice.extend(f.failing);
                twice.extend(f.crashed);
                if twice.is_empty() {
                    twice.push("the named rerun".to_string());
                }
            }
        }
        for target in &first.crashed {
            println!("gate: test rerunning the whole target that crashed on a signal: {target}");
            if !self.rerun_target(target) {
                twice.push(target.clone());
            }
        }
        if !twice.is_empty() {
            println!("gate: test failed twice: {}", twice.join(", "));
            println!("gate: test FAIL");
            return Err("test".into());
        }
        println!("gate: test FLAKY");
        let crashed = first.crashed.iter().map(|t| format!("{t} (crashed on a signal)"));
        for name in names.iter().cloned().chain(crashed) {
            if let Err(e) = self.log_flake(&name, &first.reason) {
                eprintln!("gate: could not record flake: {e}");
            }
        }
        Ok(())
    }

    /// `cargo test --no-fail-fast <target args>`: one whole test target, as cargo's `to rerun pass`
    /// line names it. True when it exits 0 and no test result failed.
    fn rerun_target(&self, target: &str) -> bool {
        let mut args: Vec<String> = ["test", "--no-fail-fast"].map(String::from).to_vec();
        args.extend(target.split_whitespace().map(String::from));
        match self.tee_env("cargo", &args, &self.root, &[]) {
            Ok(c) => c.code == 0 && !c.out.lines().any(|l| l.contains("test result: FAILED")),
            Err(e) => {
                eprintln!("gate: test rerun of {target}: {e}");
                false
            }
        }
    }

    /// Runs one step; a failing step with `rerun` is retried once after
    /// `cleanup`. A pass on the rerun is logged as flaky. An attempt that could
    /// not measure at all (subject `PERF_INCONCLUSIVE`: the host never became
    /// quiet) is neither retried nor a failure: the step prints INCONCLUSIVE
    /// and the gate's verdict rests on the other steps; the final `gate: PASS` line names them
    /// (`gate: PASS (INCONCLUSIVE: perf)`). A quiet gate later gives the perf verdict.
    fn step(
        &self,
        name: &str,
        rerun: bool,
        mut attempt: impl FnMut() -> Attempt,
        mut cleanup: impl FnMut(),
    ) -> Result<(), String> {
        let started = Instant::now();
        let wall = || println!("gate: {name} wall {}s", started.elapsed().as_secs());
        let inconclusive = |f: &Failure| {
            if f.subject.as_deref() == Some(PERF_INCONCLUSIVE) {
                println!("{}", verdict_line(name, &format!("INCONCLUSIVE ({})", f.reason)));
                wall();
                self.inconclusive.lock().expect("inconclusive steps").push(name.to_string());
                true
            } else {
                false
            }
        };
        let first = match attempt() {
            Ok(()) => {
                println!("{}", verdict_line(name, "PASS"));
                wall();
                return Ok(());
            }
            Err(f) => f,
        };
        if inconclusive(&first) {
            return Ok(());
        }
        eprintln!("gate: {name} reason: {}", first.reason);
        if rerun {
            cleanup();
            match attempt() {
                Ok(()) => {
                    println!("{}", verdict_line(name, "FLAKY"));
                    wall();
                    let subject = first.subject.as_deref().unwrap_or(name);
                    if let Err(e) = self.log_flake(subject, &first.reason) {
                        eprintln!("gate: could not record flake: {e}");
                    }
                    return Ok(());
                }
                Err(f) if inconclusive(&f) => return Ok(()),
                Err(f) => eprintln!("gate: {name} rerun reason: {}", f.reason),
            }
        }
        println!("{}", verdict_line(name, "FAIL"));
        wall();
        Err(name.to_string())
    }

    fn check(&self) -> Attempt {
        let cap = self.tee(
            "cargo",
            &["check", "--workspace", "--all-targets", "--message-format", "short"],
            &self.root,
        )?;
        if let Some(line) = cap.out.lines().find(|l| is_check_diagnostic(l)) {
            return Err(format!("diagnostic: {line}").into());
        }
        require_exit(cap.code, "cargo check")?;
        // `beichen-server --no-default-features` (no wasmtime plugin host): a windows-gnu-style
        // link target. It broke silently for a week (2026-11-16/17: ~102 errors) because nothing
        // checked it; a second `check` is minutes on a warm target/ and keeps it from rotting.
        let cap = self.tee(
            "cargo",
            &["check", "-p", "beichen-server", "--no-default-features", "--message-format", "short"],
            &self.root,
        )?;
        if let Some(line) = cap.out.lines().find(|l| is_check_diagnostic(l)) {
            return Err(format!("diagnostic: {line}").into());
        }
        require_exit(cap.code, "cargo check --no-default-features")
    }

    /// Default: `cargo test --workspace --no-fail-fast`. With `--nextest` (opt-in until the load-sensitive
    /// testkit tests are deterministic, see tools/AGENT-HARNESS.md): `cargo nextest run` (a process per test,
    /// no retries) plus `cargo test --doc`, which nextest does not run. Failing tests listed in
    /// `QUARANTINE_FILE` (known, owned by an open item) are reported but do not fail the step; any other
    /// failure does. `only` limits the run to those exact test names (the targeted rerun).
    fn test(&self, only: Option<&[String]>) -> Result<(), TestFailure> {
        let mut main_args: Vec<String> = if self.nextest {
            ["nextest", "run", "--workspace", "--no-fail-fast", "--retries", "0"].map(String::from).to_vec()
        } else {
            ["test", "--workspace", "--no-fail-fast"].map(String::from).to_vec()
        };
        if let Some(names) = only {
            if self.nextest {
                main_args.push("-E".into());
                main_args.push(nextest_exact_filter(names));
            } else {
                main_args.push("--".into());
                main_args.push("--exact".into());
                main_args.extend(names.iter().cloned());
            }
        }
        let what = if self.nextest { "cargo nextest" } else { "cargo test --workspace" };
        let main = self.tee("cargo", &main_args, &self.root).map_err(TestFailure::from)?;
        // nextest skips doc tests: run them on the full run, and on a rerun only when one is named.
        let doc_names: Vec<String> = only.map(|n| n.iter().filter(|t| t.contains(" - ")).cloned().collect()).unwrap_or_default();
        let doc = if self.nextest && (only.is_none() || !doc_names.is_empty()) {
            let mut args: Vec<String> = ["test", "--workspace", "--doc", "--no-fail-fast"].map(String::from).to_vec();
            if only.is_some() {
                args.push("--".into());
                args.push("--exact".into());
                args.extend(doc_names);
            }
            Some(self.tee("cargo", &args, &self.root).map_err(TestFailure::from)?)
        } else {
            None
        };
        let result_failed = |out: &str| out.lines().any(|l| l.contains("test result: FAILED"));
        let doc_code = doc.as_ref().map_or(0, |d| d.code);
        let doc_failed = doc.as_ref().is_some_and(|d| result_failed(&d.out));
        if main.code == 0 && doc_code == 0 && !doc_failed && (self.nextest || !result_failed(&main.out)) {
            return Ok(());
        }
        let mut failing = if self.nextest { nextest_failures(&main.out) } else { failing_tests(&main.out) };
        let unparsed_main_failure = main.code != 0 && failing.is_empty();
        if let Some(d) = &doc {
            failing.extend(failing_tests(&d.out));
        }
        // nextest names a test whose process died on a signal itself; `cargo test` names only the binary.
        let crashed = if self.nextest { Vec::new() } else { crashed_targets(&main.out) };
        let quarantine = std::fs::read_to_string(self.root.join(QUARANTINE_FILE)).unwrap_or_default();
        let quarantined = quarantine_names(&quarantine);
        let unknown: Vec<String> = failing.iter().filter(|t| !quarantined.contains(t.as_str())).cloned().collect();
        // A non-zero exit with no parsed failure (build error, crashed binary) is never quarantined.
        if !failing.is_empty() && unknown.is_empty() && crashed.is_empty() && !unparsed_main_failure {
            println!("gate: test quarantined failures ({QUARANTINE_FILE}): {}", failing.join(", "));
            return Ok(());
        }
        Err(TestFailure {
            reason: format!(
                "{what} exited {} (doc tests exited {doc_code}); failing: {}; crashed on a signal: {}",
                main.code,
                unknown.join(", "),
                crashed.join(", ")
            ),
            failing: unknown,
            crashed,
        })
    }

    /// Runs `tools/bench/run_v1.sh` with `envs` and holds the single `beichen-bench-run.scope`: the
    /// scope is checked again here, immediately before the start, because the host sample between the
    /// perf step's first check and this call still takes seconds — long enough for a worker's bench to
    /// take the scope (gate wave68, 2026-10-21: `Failed to start transient scope unit: Unit
    /// beichen-bench-run.scope was already loaded`, twice, and the perf step FAILed on it). Both waits
    /// and any retry share one budget (`budget_s`, with `already_s` spent); a collision the budget
    /// cannot outlast is INCONCLUSIVE, never FAIL: no measurement was taken.
    fn bench_run(&self, envs: &[(&str, &str)], what: &str, budget_s: u64, already_s: u64) -> Attempt {
        let mut waited_s = match wait_for_bench_scope(budget_s, already_s) {
            Ok(waited) => waited,
            Err(reason) => return Err(Failure { subject: Some(PERF_INCONCLUSIVE.into()), reason }),
        };
        loop {
            let run = self.tee_env("bash", &["tools/bench/run_v1.sh"], &self.root, envs)?;
            let outcome = run_outcome(run.code, &run.out);
            match scope_retry(&outcome, waited_s, budget_s) {
                ScopeRetry::Done => return require_exit(run.code, what),
                ScopeRetry::GiveUp => {
                    return Err(Failure {
                        subject: Some(PERF_INCONCLUSIVE.into()),
                        reason: format!(
                            "{} again after {waited_s} s of waiting (budget {budget_s} s) — no perf measurement possible",
                            never_started(&outcome)
                        ),
                    });
                }
                ScopeRetry::Retry(charged) => {
                    println!("gate: perf {}; retrying after a wait", never_started(&outcome));
                    waited_s = match wait_for_bench_scope(budget_s, charged) {
                        Ok(waited) => waited,
                        Err(reason) => return Err(Failure { subject: Some(PERF_INCONCLUSIVE.into()), reason }),
                    };
                }
            }
        }
    }

    /// The builds of the overlapped phase, one after another: the test binaries (`cargo test
    /// --workspace --no-run`, the artifacts `cargo test` and `cargo nextest` reuse), the release
    /// server `serve` starts for suite/meetups (`serve::build_server`'s exact command), and the
    /// perf build. Each later step's cargo call then finds them fresh. Failures are only logged:
    /// the step that needs the build re-runs it and reports the compiler error itself.
    fn prebuild(&self, reach: &Reach) {
        let started = Instant::now();
        let mut builds: Vec<(&str, Vec<&str>)> = vec![("test binaries", vec!["test", "--workspace", "--no-run"])];
        if reach.bots {
            builds.push(("release server", vec!["build", "-p", "beichen-server", "--release"]));
        }
        for (what, args) in builds {
            match self.tee("cargo", &args, &self.root) {
                Ok(c) if c.code == 0 => {}
                Ok(c) => eprintln!("gate: prebuild {what} exited {} (the step that needs it reports why)", c.code),
                Err(e) => eprintln!("gate: prebuild {what}: {e}"),
            }
        }
        if self.perf && reach.perf {
            if let Err(e) = self.perf_build() {
                eprintln!("gate: prebuild perf: {e} (step perf reports it)");
            }
        }
        println!("gate: prebuild wall {}s (one build at a time)", started.elapsed().as_secs());
    }

    /// The perf release build (`wasm-plugins` into `PERF_TARGET_DIR`), run by
    /// `prebuild` and re-checked by `perf_step` (a fast cargo no-op when fresh).
    fn perf_build(&self) -> Res<()> {
        let build = self.tee(
            "cargo",
            &[
                "build",
                "--release",
                "-p",
                "beichen-server",
                "--no-default-features",
                "--features",
                "wasm-plugins,wasm-jit",
                "--target-dir",
                PERF_TARGET_DIR,
            ],
            &self.root,
        )?;
        if build.code != 0 {
            return Err(format!("perf build (release, wasm-plugins) exited {}", build.code));
        }
        Ok(())
    }

    /// The Purpur comparison line: which build of the active tree is on disk, or why there is
    /// none. `run_v1.sh` runs `SERVERS=ours` here, so this never fails the step (see
    /// `report_purpur`).
    fn report_purpur(&self) {
        for line in purpur_lines(&self.tree, Path::new(PURPUR_HOME), |p| p.is_file()) {
            println!("gate: {line}");
        }
    }

    /// Perf smoke: our release build, ours-only walk-50 for 60 s on the bench CPU
    /// set through `tools/bench/run_v1.sh`.
    ///
    /// The verdict is RELATIVE whenever main's gate binary is kept (`PERF_BINS_DIR`): the
    /// candidate and main run ABBA on the same host, back to back, and the candidate's summed
    /// tick-thread on-cpu must stay within `tolerance_pct` of main's (`perf_paired`). Host
    /// load hits both sides alike, so a busy build host no longer fails a wave on noise (2026-10-25:
    /// the same binary read 5.88-8.96 ms/tick across quiet runs, against a fixed 5.58 limit). The
    /// fixed `PERF_BASELINE_FILE` number is printed next to it as a REPORT-ONLY drift reference.
    ///
    /// The fixed number is the verdict only when there is nothing fair to pair with (the candidate IS
    /// main, its binary was never kept, or its commit pins another vanilla release): a quiet
    /// sample takes a single fail-closed run, a busy one is INCONCLUSIVE. The result JSONs stay in
    /// `$BENCH_RESULTS_DIR`.
    fn perf_step(&self) -> Attempt {
        let baseline_text = fs::read_to_string(self.root.join(PERF_BASELINE_FILE))
            .map_err(|e| format!("read {PERF_BASELINE_FILE}: {e}"))?;
        let baseline = host_reference(parse_perf_baseline(&baseline_text)?, env::var(PERF_REFERENCE_ENV).ok().as_deref())?;
        // Slot A (and B) are done: their tap reports were read by `tap`; free the ports and the cores.
        self.stop_slots()?;
        // `wasm-plugins` must be explicit: the perf binary serves
        // `profiles/meetups.toml`, whose `plugins = ["meetups"]` is only
        // honoured when the plugin host is compiled in. `--no-default-features`
        // drops it (the default features exist to keep wasmtime out of linkers
        // that cannot take it), and the served guest then never loads —
        // `run_v1.sh`'s config check caught exactly that on gate wave66
        // (`profile meetups expects wasm plugins [meetups] but the server
        // loaded []`).
        // The release build itself already happened in the concurrent phase
        // (see `perf_build`); this is a no-op when the artifact is fresh, and
        // the re-check keeps a standalone `perf_step` call honest.
        self.perf_build()?;
        self.report_purpur();
        let results_dir = env::var("BENCH_RESULTS_DIR").unwrap_or_else(|_| "/srv/beichen-bench/results".to_string());
        let sha8 = self.sha.get(..8).unwrap_or(&self.sha);
        let prefix = format!("gate-{sha8}");
        let bin = format!("{PERF_TARGET_DIR}/release/beichenmc");
        let bins = PathBuf::from(env::var("BENCH_BINS_DIR").unwrap_or_else(|_| PERF_BINS_DIR.to_string()));
        let base8 = self.base_sha8();
        if let Err(e) = keep_perf_bin(&self.root, &self.root.join(&bin), &bins, sha8, base8.as_deref()) {
            eprintln!("gate: perf could not keep the binary for paired runs: {e}");
        }
        let quiet = perf_quiet()?;
        // run_v1.sh runs in the single `beichen-bench-run.scope`: while another bench holds it, the
        // smoke cannot start (it exited 1 and cost two gates their perf verdict, 2026-10-16). Wait it
        // out within the step's budget. `bench_run` re-checks it right before the start and charges
        // this wait to the same budget: a worker's bench that starts in that window took the scope
        // twice on gate wave68 (2026-10-21).
        let scope_waited = match wait_for_bench_scope(quiet.wait_s, 0) {
            Ok(waited) => waited,
            Err(reason) => return Err(Failure { subject: Some(PERF_INCONCLUSIVE.into()), reason }),
        };
        match base8.as_deref() {
            Some(b) if b != sha8 && bins.join(format!("beichenmc-{b}")).is_file() && guest_bundle(&bins, b).is_dir() => {
                match pairing_mismatch(&self.base_pins(b), &self.tree) {
                    None if !self.base_reads_server_properties(b) => println!(
                        "gate: perf pairing SKIP (main {b} predates the server.properties config cutover: \
                         serve stages a layout its binary cannot read)"
                    ),
                    None => return self.perf_paired(&bins, sha8, b, &results_dir, &baseline, quiet.wait_s, scope_waited),
                    Some(why) => println!("gate: perf pairing SKIP ({why})"),
                }
            }
            Some(b) if b == sha8 => {
                println!("gate: perf the candidate is main {b} itself; single run against {PERF_BASELINE_FILE}")
            }
            _ => println!(
                "gate: perf no kept main binary with its guests in {} to pair with; single run against {PERF_BASELINE_FILE}",
                bins.display()
            ),
        }
        let slot = self.a.k.to_string();
        let envs = [
            ("SERVERS", "ours"),
            ("SPECS", PERF_SPEC),
            ("REPS", "1"),
            ("LABEL_PREFIX", prefix.as_str()),
            ("OURS_SLOT", slot.as_str()),
            ("OURS_BIN", bin.as_str()),
            ("CAPTURE_OURS", "tps phases"),
            ("BENCH_RESULTS_DIR", results_dir.as_str()),
            GATE_PERF_ENV,
        ];
        // Single-run path: one sample of the build set decides whether a fixed-number verdict means
        // anything. Busy = INCONCLUSIVE (nothing to pair with); the next gate gives the verdict.
        let cpus = parse_cpu_set(&env::var("BEICHEN_BUILD_CPUS").unwrap_or_else(|_| BUILD_CPUS.to_string()))?;
        let pre_busy = build_busy_pct(&cpus, PERF_QUIET_SAMPLE_S)?;
        if pre_busy > quiet.threshold_pct {
            return Err(Failure {
                subject: Some(PERF_INCONCLUSIVE.into()),
                reason: format!("{}; no main binary to pair with", busy_reason(pre_busy, quiet.threshold_pct)),
            });
        }
        println!(
            "gate: perf host quiet (build set {pre_busy:.0}% busy, threshold {:.0}%) — single run",
            quiet.threshold_pct
        );
        self.bench_run(&envs, "tools/bench/run_v1.sh (perf smoke)", quiet.wait_s, scope_waited)?;
        let file = Path::new(&results_dir).join(format!("{prefix}-smoke-ours-1.json"));
        let text = fs::read_to_string(&file).map_err(|e| format!("read {}: {e}", file.display()))?;
        let mut result: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("parse {}: {e}", file.display()))?;
        let report = perf_verdict(&result, &baseline, PERF_BOTS, pre_busy, quiet.threshold_pct);
        for line in &report.lines {
            println!("gate: perf {line}");
        }
        // Contention record next to mean MSPT in the result JSON: the guard's pre-run sample and the
        // window's share (run_v1.sh's own host sample over the 60 s, reused rather than sampled twice).
        let during = result["host"]["other_busy_pct"].as_f64().or_else(|| result["host"]["all_busy_pct"].as_f64());
        result["summary"]["build_busy_pct"] = serde_json::json!(during);
        result["summary"]["build_busy_pct_pre"] = serde_json::json!(pre_busy);
        let out = serde_json::to_string_pretty(&result).map_err(|e| format!("serialize {}: {e}", file.display()))?;
        fs::write(&file, out).map_err(|e| format!("write {}: {e}", file.display()))?;
        println!("gate: perf result {}", file.display());
        match report.failure {
            None => Ok(()),
            Some(reason) if report.contended_over => Err(Failure {
                subject: Some(PERF_INCONCLUSIVE.into()),
                reason: format!("{reason}, on a contended window with no main binary to pair with"),
            }),
            Some(reason) => Err(Failure { subject: Some("perf".into()), reason }),
        }
    }

    /// `origin/main`'s short sha on the gate checkout, if the ref exists.
    fn base_sha8(&self) -> Option<String> {
        let base = git_stdout(&self.root, &["rev-parse", "--verify", "-q", "origin/main^{commit}"])?;
        base.trim().get(..8).map(str::to_string)
    }

    /// The vanilla releases `base8` pins (its `versions/<id>.toml` files).
    fn base_pins(&self, base8: &str) -> Vec<String> {
        git_stdout(&self.root, &["ls-tree", "--name-only", base8, "--", "versions/"])
            .map(|t| pinned_releases(&t))
            .unwrap_or_default()
    }

    /// Whether `base8` already has the `server.properties` config cutover (its config loader
    /// rejects moved keys with `moved_key_error`). Serve always stages the candidate's layout:
    /// `server.toml` without the vanilla keys plus `server.properties`, which a binary from
    /// before the cutover ignores (it bound 25565 and served the wrong knobs on wave base1114b).
    fn base_reads_server_properties(&self, base8: &str) -> bool {
        git_stdout(&self.root, &["grep", "-q", "moved_key_error", base8, "--", "crates/beichen-net/src/config.rs"])
            .is_some()
    }

    /// What the branch changed since `origin/main` (`git diff --name-only` from the merge
    /// base), classified by [`change_reach`]. Any doubt (no ref, no merge base, git failing,
    /// `BEICHEN_GATE_FULL=1`) runs every step.
    fn reach(&self) -> Reach {
        if env::var("BEICHEN_GATE_FULL").is_ok_and(|v| v == "1") {
            return Reach::full("BEICHEN_GATE_FULL=1: every step runs");
        }
        let Some(base) = git_stdout(&self.root, &["merge-base", "HEAD", "origin/main"]) else {
            return Reach::full("no merge base with origin/main: every step runs");
        };
        let range = format!("{}..HEAD", base.trim());
        let Some(names) = git_stdout(&self.root, &["diff", "--name-only", &range]) else {
            return Reach::full("git diff failed: every step runs");
        };
        let changed: Vec<&str> = names.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let Some(included) = included_at_head(&self.root) else {
            return Reach::full("git grep for include_str!/include_bytes! failed: every step runs");
        };
        change_reach(&changed, &included)
    }

    /// A gate whose server binary is unchanged since main skips perf, but the NEXT gate after
    /// this one merges still needs `beichenmc-<this sha8>` to pair against: the binary is byte for
    /// byte main's, so main's kept copy stands in for it.
    fn inherit_base_perf_bin(&self) {
        let bins = PathBuf::from(env::var("BENCH_BINS_DIR").unwrap_or_else(|_| PERF_BINS_DIR.to_string()));
        let sha8 = self.sha.get(..8).unwrap_or(&self.sha);
        let Some(base8) = self.base_sha8() else { return };
        let src = bins.join(format!("beichenmc-{base8}"));
        if base8 != sha8 && src.is_file() {
            let bundle = || -> Res<()> {
                reflink(&src, &bins.join(format!("beichenmc-{sha8}")))?;
                let (from, to) = (guest_bundle(&bins, base8.as_str()), guest_bundle(&bins, sha8));
                if from.is_dir() {
                    let _ = fs::remove_dir_all(&to);
                    sys::copy_dir(&from, &to)?;
                }
                Ok(())
            };
            match bundle() {
                Ok(()) => println!("gate: perf binary and guests of {sha8} = main {base8}'s (server unchanged)"),
                Err(e) => eprintln!("gate: perf could not inherit main's binary: {e}"),
            }
        }
    }

    /// The perf verdict: main's kept binary and the candidate, one 60 s walk-50 each on the
    /// same slot, ABBA. The candidate passes when its summed on-cpu is within `tolerance_pct` of
    /// main's. A round over the limit earns ONE more round in the mirrored order (BAAB, so a
    /// host that drifts during the step loads both sides alike), judged on the sums of both rounds:
    /// single 60 s runs of one binary spread by 1-3 ms/tick on a busy build host
    /// (`docs/plan/notes/perf-noise-verdict-2026-10-25.md`), and one unlucky A lands a FAIL alone.
    #[allow(clippy::too_many_arguments)]
    fn perf_paired(
        &self,
        bins: &Path,
        sha8: &str,
        base8: &str,
        results_dir: &str,
        baseline: &PerfBaseline,
        scope_budget_s: u64,
        mut already_s: u64,
    ) -> Attempt {
        // run_v1.sh wants OURS_BIN relative to the checkout; each side serves the guests built from
        // its own tree (`OURS_PLUGINS`, `serve --plugins-from`), so a plugin-ABI change between
        // main and the candidate cannot leave one side with no guest loaded.
        let pair_dir = format!("{PERF_TARGET_DIR}/pair");
        fs::create_dir_all(self.root.join(&pair_dir)).map_err(|e| format!("create {pair_dir}: {e}"))?;
        let mut rel = [String::new(), String::new()];
        let mut guests = [String::new(), String::new()];
        for (i, s8) in [base8, sha8].into_iter().enumerate() {
            rel[i] = format!("{pair_dir}/beichenmc-{s8}");
            reflink(&bins.join(format!("beichenmc-{s8}")), &self.root.join(&rel[i]))?;
            guests[i] = guest_bundle(bins, s8).display().to_string();
        }
        println!("gate: perf paired verdict against main {base8} (ABBA, same host, same slot)");
        let slot = self.a.k.to_string();
        let mut sum = [0.0f64; 2];
        let mut runs = [0u32; 2];
        for round in 0..PERF_PAIRED_MAX_ROUNDS {
            let order = if round % 2 == 0 { [0usize, 1, 1, 0] } else { [1usize, 0, 0, 1] };
            for (n, side) in order.into_iter().enumerate() {
                let which = if side == 0 { "main" } else { "candidate" };
                let prefix = format!("gate-{sha8}-pair{}-{which}", round * 4 + n as u32);
                let envs = [
                    ("SERVERS", "ours"),
                    ("SPECS", PERF_SPEC),
                    ("REPS", "1"),
                    ("LABEL_PREFIX", prefix.as_str()),
                    ("OURS_SLOT", slot.as_str()),
                    ("OURS_BIN", rel[side].as_str()),
                    ("OURS_PLUGINS", guests[side].as_str()),
                    ("CAPTURE_OURS", "tps phases"),
                    ("BENCH_RESULTS_DIR", results_dir),
                    GATE_PERF_ENV,
                ];
                self.bench_run(&envs, "tools/bench/run_v1.sh (paired perf)", scope_budget_s, already_s)?;
                already_s = 0;
                let file = Path::new(results_dir).join(format!("{prefix}-smoke-ours-1.json"));
                let text = fs::read_to_string(&file).map_err(|e| format!("read {}: {e}", file.display()))?;
                let result: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("parse {}: {e}", file.display()))?;
                let joined = result["summary"]["bots_joined"].as_u64().unwrap_or(0);
                if joined != u64::from(PERF_BOTS) {
                    return Err(Failure {
                        subject: Some("perf".into()),
                        reason: format!("{which} run {}: only {joined}/{PERF_BOTS} bots joined", file.display()),
                    });
                }
                let v = result["captured"]["text"]
                    .as_str()
                    .and_then(tick_thread_oncpu)
                    .ok_or_else(|| format!("{}: no on-cpu line", file.display()))?;
                let other = result["host"]["other_busy_pct"].as_f64().map_or("n/a".to_string(), |p| format!("{p:.0}%"));
                println!("gate: perf paired {which} on-cpu {v:.3} ms/tick (other cpus {other} busy)");
                sum[side] += v;
                runs[side] += 1;
            }
            match paired_next(sum[0], sum[1], round + 1, PERF_PAIRED_MAX_ROUNDS, baseline.tolerance_pct, base8) {
                PairedNext::Pass(line) => {
                    println!("gate: perf {line}");
                    println!("gate: perf {}", drift_line(sum[1] / f64::from(runs[1]), baseline));
                    return Ok(());
                }
                PairedNext::Fail(line) => {
                    println!("gate: perf {}", drift_line(sum[1] / f64::from(runs[1]), baseline));
                    return Err(Failure { subject: Some("perf".into()), reason: line });
                }
                PairedNext::AnotherRound(line) => println!("gate: perf {line}; one more round (BAAB) before a verdict"),
            }
        }
        unreachable!("paired_next ends the loop by its last round")
    }

    /// Builds debug workspace fixtures and release components for every plugin named by a
    /// profile — into this checkout's private `target/guests` (`guests::toolchain` puts
    /// CARGO_TARGET_DIR there and `run_local` pinned BEICHEN_PLUGIN_WASM_DIR to the same
    /// dir), so tests and serve can never pick up another worktree's stale wasm. An explicit
    /// toolchain builds wasm when the system rustc lacks its std.
    fn plugins(&self) -> Attempt {
        let dir = self.root.join("crates/plugin-fixtures");
        let (program, envs) = crate::guests::toolchain(&self.root);
        let envs: Vec<(&str, &str)> = envs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let cap = self.tee_env(&program, &["build", "--workspace"], &dir, &envs)?;
        if cap.code != 0 {
            return Err(Failure {
                subject: None,
                reason: format!("cargo build --workspace in crates/plugin-fixtures/ exited {}", cap.code),
            });
        }
        let mut names = BTreeSet::new();
        for entry in fs::read_dir(self.root.join("profiles")).map_err(|e| format!("read profiles: {e}"))? {
            let path = entry.map_err(|e| format!("read profile entry: {e}"))?.path();
            if path.extension().and_then(|s| s.to_str()) == Some("toml") {
                names.extend(serve::profile_plugins(&path));
            }
        }
        if !names.is_empty() {
            let mut args = vec!["build", "--release", "--target", "wasm32-wasip2"];
            for name in &names {
                args.extend(["-p", name.as_str()]);
            }
            let cap = self.tee_env(&program, &args, &dir, &envs)?;
            if cap.code != 0 {
                return Err(Failure {
                    subject: Some(names.into_iter().collect::<Vec<_>>().join("/")),
                    reason: format!("release profile plugin build exited {}", cap.code),
                });
            }
        }
        Ok(())
    }

    /// `only` empty runs the whole suite; `failed` receives the scenarios this run failed.
    fn suite_step(&self, only: &[String], failed: &mut Vec<String>) -> Attempt {
        self.serve_slot(self.a, "vanilla")?;
        self.suite(self.a, only, failed)
    }

    fn meetups_step(&self) -> Attempt {
        // `serve` stages `plugins/meetups/` from the profile's
        // `plugins = ["meetups"]`; the release wasm came from the `plugins`
        // step.
        self.serve_slot(self.b, "meetups")?;
        self.e2e(self.b)
    }

    /// `packet_diff` row: `tools/bots/packet_diff.js` runs the same 26.2-client
    /// steps against the gate's vanilla oracle and against slot A, then diffs
    /// the normalised clientbound streams. It answers the question the testkit
    /// cannot — "did we send what vanilla sends?" — and it hard-fails on any
    /// packet the real client cannot decode.
    ///
    /// Verdicts: `PASS` (every scenario matched), `FAIL` (a `GATE_BLOCKING_SCENARIOS` scenario
    /// diverged on the run and again on one rerun of only the diverging blocking scenarios, or the
    /// row could not run once the oracle was there), `FLAKY` (the rerun matched: logged to
    /// `FLAKES_FILE`, not fatal), `REPORT` (only report-only scenarios diverged: logged, not fatal),
    /// `SKIP` (no oracle on a host that is not build host, e.g. a VM pregate). On build host
    /// (`BUILD_HOST_MARKER`) a missing oracle is a FAIL: the merge gate must not pass without the
    /// blocking rows (`suite` skips its oracle diffs silently when the oracle is down). Start it
    /// with `systemctl start beichen-oracle` before a wave.
    /// `BEICHEN_PACKET_DIFF_BLOCKING=1` makes every scenario, and a missing oracle anywhere, fatal.
    fn packet_diff_step(&self) -> Attempt {
        let all_blocking = env::var("BEICHEN_PACKET_DIFF_BLOCKING").map(|v| v == "1").unwrap_or(false);
        let oracle_required = all_blocking || Path::new(BUILD_HOST_MARKER).exists();
        let fatal = |reason: String| Err(Failure { subject: None, reason });
        let report_only = |reason: String| Err(Failure { subject: Some(PACKET_DIFF_REPORT_ONLY.to_string()), reason });
        let row = match self.packet_diff_row(GATE_SCENARIOS, "packet-diff-gate.json") {
            Ok(row) => row,
            Err(PacketRowError::NoOracle(reason)) if !oracle_required => {
                println!("{}", verdict_line("packet_diff", "SKIP"));
                return report_only(reason);
            }
            Err(PacketRowError::NoOracle(reason)) => {
                println!("{}", verdict_line("packet_diff", "FAIL"));
                return fatal(format!("{reason} — `systemctl start beichen-oracle` before a merge wave"));
            }
            Err(PacketRowError::DidNotRun(reason)) => {
                println!("{}", verdict_line("packet_diff", "FAIL"));
                return fatal(reason);
            }
        };
        let blockers = packet_diff_blockers(&row.divergent, all_blocking);
        if row.divergent.is_empty() {
            println!("{}", verdict_line("packet_diff", "PASS"));
            Ok(())
        } else if blockers.is_empty() {
            println!("{}", verdict_line("packet_diff", "REPORT"));
            report_only(format!("{} (report-only scenarios: {})", row.summary, row.divergent.join(", ")))
        } else if blockers.contains(&UNKNOWN_SCENARIO) {
            println!("{}", verdict_line("packet_diff", "FAIL"));
            fatal(format!("{}; blocking scenario(s) diverged from vanilla: {}", row.summary, blockers.join(", ")))
        } else {
            // One rerun of only the diverging blocking scenarios, as `suite` reruns only its failed
            // scenarios. Two gates failed on wall-time windows that a loaded host closed early on one
            // side (nextwave26 `bucket`, nextwave27 `elytra-durability`); both rows then passed side by
            // side on the same binaries. A row that diverges again fails the gate.
            eprintln!("gate: packet_diff reason: {}; blocking scenario(s) diverged: {}", row.summary, blockers.join(", "));
            println!("gate: packet_diff rerunning only the diverging blocking scenario(s): {}", blockers.join(", "));
            match self.packet_diff_row(&blockers, "packet-diff-gate-rerun.json") {
                Ok(rerun) if packet_diff_blockers(&rerun.divergent, all_blocking).is_empty() => {
                    println!("{}", verdict_line("packet_diff", "FLAKY"));
                    let subject = format!("packet_diff {}", blockers.join(", "));
                    if let Err(e) = self.log_flake(&subject, &row.summary) {
                        eprintln!("gate: could not record flake: {e}");
                    }
                    Ok(())
                }
                Ok(rerun) => {
                    println!("{}", verdict_line("packet_diff", "FAIL"));
                    let twice = packet_diff_blockers(&rerun.divergent, all_blocking);
                    fatal(format!("{}; blocking scenario(s) diverged from vanilla twice: {}", row.summary, twice.join(", ")))
                }
                Err(PacketRowError::NoOracle(reason) | PacketRowError::DidNotRun(reason)) => {
                    println!("{}", verdict_line("packet_diff", "FAIL"));
                    fatal(format!(
                        "{}; blocking scenario(s) diverged from vanilla: {}; the rerun could not run: {reason}",
                        row.summary,
                        blockers.join(", "),
                    ))
                }
            }
        }
    }

    /// The row itself over `scenarios`, its `--json` report written to `tools/bots/results/<report>`:
    /// which scenarios diverged, or why it could not run at all.
    fn packet_diff_row(&self, scenarios: &[&str], report: &str) -> Result<PacketRow, PacketRowError> {
        // Same oracle plumbing `suite` uses: a gate without the oracle cannot
        // run a differential row at all.
        let oracle = format!("127.0.0.1:{ORACLE_GAME_PORT}:{ORACLE_RCON_PORT}:oracle");
        let pids = sys::listening_pids(ORACLE_GAME_PORT).map_err(|e| PacketRowError::DidNotRun(e.to_string()))?;
        if pids.is_empty() {
            return Err(PacketRowError::NoOracle(format!("no oracle on {ORACLE_GAME_PORT}; nothing to diff against")));
        }
        // Slot A must be up; `suite` normally left it running.
        let port = serve::ensure_listening(self.a, self.front).map_err(|e| PacketRowError::DidNotRun(e.to_string()))?;
        let ours = format!("127.0.0.1:{port}:{}:{RCON_PASS}", self.a.rcon_port());
        let report = self.root.join("tools/bots/results").join(report);
        let _ = fs::remove_file(&report);
        let report_s = report.display().to_string();
        let mut env: Vec<(&str, &str)> = vec![
            ("BEICHEN_ORACLE", oracle.as_str()),
            ("BEICHEN_OURS", ours.as_str()),
        ];
        // `packet_diff.js` defaults to the 26.2 stack; the rows must speak the tree's protocol or
        // the diff compares two different clients.
        env.extend(self.bot_env().map_err(PacketRowError::DidNotRun)?);
        let mut args = vec!["packet_diff.js".to_string()];
        // The gate's set, not "the three cheap scenarios": every playtest-bug
        // scenario plus every UHC core one (`GATE_SCENARIOS`, one edit). The full
        // catalogue (28 scenarios, ~11 min) is the nightly's job, not a merge
        // gate's.
        //
        // Why not the whole catalogue: one scenario is two server sessions (join,
        // platform, steps) and the catalogue's long tail is dominated by waits
        // the gate already pays for elsewhere (`daycycle60` alone is 60 s of wall
        // time, `respawn`/`death` wait on deaths). The set below is the bug rows
        // the playtest filed plus the UHC core, and it is what a merge can
        // regress. `tools/night.sh` runs the full catalogue.
        args.extend(scenarios.iter().map(|s| (*s).to_string()));
        args.extend([
            "--oracle".into(),
            oracle.clone(),
            "--ours".into(),
            ours.clone(),
            "--json".into(),
            report_s.clone(),
        ]);
        let cap = self
            .tee_env("node", &args, &self.bots_dir(), &env)
            .map_err(|e| PacketRowError::DidNotRun(e.to_string()))?;
        // Every scenario's verdict line, PASS included: promoting a scenario to
        // `GATE_BLOCKING_SCENARIOS` needs two consecutive PASS lines in gate logs.
        for line in cap.out.lines().filter(|l| {
            let t = l.trim_start();
            t.starts_with("PASS ") || t.starts_with("DIFF ") || t.starts_with("FAIL ") || l.contains("DECODE-ERROR")
        }) {
            println!("gate: packet_diff {line}");
        }
        let summary = cap
            .out
            .lines()
            .find(|l| l.trim_start().starts_with("packet-diff:"))
            .map(str::trim)
            .unwrap_or("packet-diff: no summary line")
            .to_string();
        println!("gate: packet_diff {summary}");
        // packet_diff.js: 0 = every scenario matched, 1 = divergence, 2 = it could not run.
        match cap.code {
            0 => Ok(PacketRow { divergent: Vec::new(), summary }),
            1 => {
                // A report that cannot be read names no scenario, so `?` stands for "unknown",
                // which blocks: the gate cannot prove the blocking scenarios passed.
                let divergent = fs::read_to_string(&report)
                    .ok()
                    .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                    .map(|v| divergent_scenarios(&v))
                    .filter(|d| !d.is_empty())
                    .unwrap_or_else(|| vec![UNKNOWN_SCENARIO.to_string()]);
                Ok(PacketRow { divergent, summary })
            }
            code => Err(PacketRowError::DidNotRun(format!("packet_diff.js exited {code}: {summary}"))),
        }
    }

    fn serve_slot(&self, slot: Slot, profile: &str) -> Res<()> {
        let mut args: Vec<String> = vec![
            slot.k.to_string(),
            "--profile".into(),
            profile.into(),
            "--fresh".into(),
            "--release".into(),
            "--gate-lane".into(),
        ];
        if self.front {
            args.push("--front".into());
        }
        match serve::serve(&args)? {
            0 => Ok(()),
            code => Err(format!("serve {} exited {code}", slot.k)),
        }
    }

    /// `tools/bots/suite.sh` against `slot`. The oracle-diff bots are skipped
    /// when no oracle listens on the oracle game port.
    fn suite(&self, slot: Slot, only: &[String], failed: &mut Vec<String>) -> Attempt {
        let port = serve::ensure_listening(slot, self.front)?;
        let mut args = vec![
            "suite.sh".to_string(),
            "127.0.0.1".into(),
            port.to_string(),
            slot.rcon_port().to_string(),
            RCON_PASS.into(),
        ];
        // The oracle this gate owns. Exported so the diff bots never fall back
        // to a hardcoded address (`BEICHEN_ORACLE`, `tools/bots/lib/harness.js`
        // `oracleEndpoint`), which is what let a worker's own fill/kill traffic
        // on the same world produce phantom diff failures.
        let oracle_env = format!("127.0.0.1:{ORACLE_GAME_PORT}:{ORACLE_RCON_PORT}:oracle");
        let mut env: Vec<(&str, &str)> = vec![("BEICHEN_ORACLE", oracle_env.as_str())];
        // The tree's own stack for both bot families: `suite.sh` reads it for the main bots
        // (which then speak the backend protocol natively) and for its oracle-diff bots, so at
        // 26.3 they speak 777 instead of 776.
        env.extend(self.bot_env()?);
        if sys::listening_pids(ORACLE_GAME_PORT)?.is_empty() {
            println!("gate: oracle-diff SKIP (no oracle on {ORACLE_GAME_PORT})");
            args.push("--skip-oracle-diff".into());
        } else {
            // The oracle-diff bots speak the backend's own protocol and bypass the front.
            args.extend(["--diff-port".to_string(), slot.game_port().to_string()]);
        }
        if !only.is_empty() {
            println!("gate: suite rerunning only: {}", only.join(", "));
            args.extend(["--only".to_string(), only.join(",")]);
        }
        let cap = self.tee_env("bash", &args, &self.bots_dir(), &env)?;
        let failures = suite_failures(&cap.out)
            .ok_or("suite.sh printed no `suite failures:` line")?;
        if failures != 0 || cap.code != 0 {
            *failed = suite_failed_names(&cap.out);
            let subject = cap
                .out
                .lines()
                .map(str::trim)
                .find(|l| l.starts_with("FAIL"))
                .map(str::to_string);
            return Err(Failure {
                subject,
                reason: format!("suite failures: {failures} (exit {})", cap.code),
            });
        }
        Ok(())
    }

    fn e2e(&self, slot: Slot) -> Attempt {
        let port = serve::ensure_listening(slot, self.front)?;
        let args = [
            "meetups_e2e.js".to_string(),
            "127.0.0.1".into(),
            port.to_string(),
            slot.rcon_port().to_string(),
            RCON_PASS.into(),
        ];
        // Same stack rule as `suite`: a 26.3 tree drives the guest with 26.3 bots.
        let env = self.bot_env()?;
        let cap = self.tee_env("node", &args, &self.bots_dir(), &env)?;
        if e2e_passed(&cap.out, cap.code) {
            return Ok(());
        }
        Err(Failure {
            subject: Some("meetups_e2e".into()),
            reason: format!("meetups_e2e exited {} without PASS N/N", cap.code),
        })
    }

    /// Step 5 (`--front` only): every tap report has zero decode errors.
    fn tap(&self) -> Attempt {
        std::thread::sleep(TAP_FLUSH_WAIT);
        for slot in [self.a, self.b] {
            let path = self.tap_report(slot);
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("read {}: {e}", path.display()))?;
            let report: serde_json::Value = serde_json::from_str(&text)
                .map_err(|e| format!("parse {}: {e}", path.display()))?;
            let errors = report["errors"]
                .as_u64()
                .ok_or_else(|| format!("{}: no numeric `errors`", path.display()))?;
            if errors > 0 {
                return Err(Failure {
                    subject: Some("tap".into()),
                    reason: format!("slot {} tap reported {errors} decode error(s)", slot.k),
                });
            }
        }
        Ok(())
    }

    fn stop_slots(&self) -> Res<()> {
        let errors: Vec<String> = [self.a, self.b]
            .into_iter()
            .filter_map(|slot| stop_slot(slot).err().map(|e| format!("slot {}: {e}", slot.k)))
            .collect();
        if errors.is_empty() { Ok(()) } else { Err(errors.join("; ")) }
    }

    fn tap_report(&self, slot: Slot) -> PathBuf {
        self.root.join(format!("run/t{}/front/tap-report.json", slot.k))
    }

    fn bots_dir(&self) -> PathBuf {
        self.root.join("tools").join("bots")
    }

    /// Runs `prog` in `dir`, streaming stdout and stderr to the terminal while
    /// capturing both for the caller to scan.
    fn tee<S: AsRef<str>>(&self, prog: &str, args: &[S], dir: &Path) -> Res<Captured> {
        self.tee_env(prog, args, dir, &[])
    }

    /// `tee` with extra environment variables for this child only.
    fn tee_env<S: AsRef<str>>(&self, prog: &str, args: &[S], dir: &Path, env: &[(&str, &str)]) -> Res<Captured> {
        let mut child = Command::new(prog)
            .args(args.iter().map(|a| a.as_ref()))
            .current_dir(dir)
            .envs(env.iter().copied())
            .env("CARGO_BUILD_JOBS", &self.jobs)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("spawn {prog}: {e}"))?;
        let stdout = child.stdout.take().ok_or("child stdout was not piped")?;
        let stderr = child.stderr.take().ok_or("child stderr was not piped")?;
        let (out, err) = std::thread::scope(|scope| {
            let err = scope.spawn(move || pump(stderr, true));
            let out = pump(stdout, false);
            (out, err.join().unwrap_or_default())
        });
        let status = child.wait().map_err(|e| format!("wait for {prog}: {e}"))?;
        Ok(Captured { code: status.code().unwrap_or(-1), out: out + &err })
    }

    fn log_flake(&self, subject: &str, reason: &str) -> Res<()> {
        let path = self.root.join(FLAKES_FILE);
        let date = sys::output("date", ["-u", "+%F"])?.trim().to_string();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("open {}: {e}", path.display()))?;
        let empty = file
            .metadata()
            .map_err(|e| format!("stat {}: {e}", path.display()))?
            .len()
            == 0;
        let mut text = String::new();
        if empty {
            text.push_str(FLAKES_HEADER);
        }
        text.push_str(&format!("| {} | {date} | {} | {} |\n", cell(subject), self.sha, cell(reason)));
        file.write_all(text.as_bytes())
            .map_err(|e| format!("write {}: {e}", path.display()))
    }
}

fn stop_slot(slot: Slot) -> Res<()> {
    serve::stop(&[slot.k.to_string(), "--kill".to_string()]).map(|_| ())
}

fn stop_quietly(slot: Slot) {
    if let Err(e) = stop_slot(slot) {
        eprintln!("gate: stop slot {} failed: {e}", slot.k);
    }
}

fn require_exit(code: i32, what: &str) -> Attempt {
    if code == 0 { Ok(()) } else { Err(format!("{what} exited {code}").into()) }
}

/// Reads `prog`'s stdout and stderr line by line; echoes each line and
/// returns all of them.
fn pump<R: Read>(reader: R, to_stderr: bool) -> String {
    let mut reader = BufReader::new(reader);
    let mut all = String::new();
    let mut raw = Vec::new();
    loop {
        raw.clear();
        match reader.read_until(b'\n', &mut raw) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&raw);
        let text = text.trim_end_matches(&['\r', '\n'][..]);
        if to_stderr {
            eprintln!("{text}");
        } else {
            println!("{text}");
        }
        all.push_str(text);
        all.push('\n');
    }
    all
}

/// Same as `^(crates|xtask).*(warning|error)` on `--message-format short` output.
pub(crate) fn is_check_diagnostic(line: &str) -> bool {
    (line.starts_with("crates") || line.starts_with("xtask"))
        && (line.contains("warning") || line.contains("error"))
}

/// `gate: <step> <VERDICT>`: the one shape the tools grep —
/// `^gate: [a-z_]+ (PASS|FAIL|FLAKY|INCONCLUSIVE|SKIP)( |$)` in tools/wave.sh, `^gate: perf
/// (PASS|FAIL|INCONCLUSIVE|FLAKY)` in tools/perf-quiet-watch.sh and `^gate: (PASS|FAIL)` in both.
/// The wall time is its OWN `gate: <step> wall Ns` line: as a `(5s)` suffix it silently stopped
/// every one of those greps from matching, which is why this is a function with a test.
fn verdict_line(step: &str, verdict: &str) -> String {
    format!("gate: {step} {verdict}")
}

/// The gate's final line: `gate: PASS` when every step measured, else `gate: PASS (INCONCLUSIVE: perf)`
/// with the names of the steps that could not measure. That still passes: `^gate: PASS( |$)` accepts it,
/// and the names say what the next gate must measure. A failing gate never prints this line.
fn summary_line(inconclusive: &[String]) -> String {
    if inconclusive.is_empty() {
        "gate: PASS".to_string()
    } else {
        format!("gate: PASS (INCONCLUSIVE: {})", inconclusive.join(", "))
    }
}

/// Reads the `N` from the last `suite failures: N` line.
fn suite_failures(out: &str) -> Option<u32> {
    out.lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("suite failures:"))
        .and_then(|n| n.trim().parse().ok())
}

/// The scenarios a `suite.sh` run failed, in `suite.sh --only` form (`-` as `_`): every
/// top-level `FAIL <name> …` line. The indented check lines under a scenario are not
/// scenarios. A name `suite.sh` does not know makes the rerun exit 2, which fails the step.
fn suite_failed_names(out: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in out.lines() {
        let Some(rest) = line.strip_prefix("FAIL ") else { continue };
        let Some(name) = rest.split_whitespace().next() else { continue };
        let name = name.trim_end_matches(':').replace('-', "_");
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// True when the run exited 0 and printed `PASS <scenario> <N>/<N>` with N > 0
/// (every check of the scenario passed).
fn e2e_passed(out: &str, code: i32) -> bool {
    let all_passed = |t: &str| {
        t.split_once('/')
            .and_then(|(a, b)| Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)))
            .is_some_and(|(a, b)| a == b && b > 0)
    };
    code == 0
        && out
            .lines()
            .any(|l| l.starts_with("PASS ") && l.split_whitespace().any(all_passed))
}

/// Statuses of a nextest result line that count as a failed test (`FAIL [ 0.1s] <binary> <test>`):
/// FAIL, LEAK-FAIL, TIMEOUT, EXECFAIL and every signal (SIGABRT, SIGSEGV, ...). PASS, LEAK, SLOW, SKIP are not.
fn is_nextest_failure_status(status: &str) -> bool {
    matches!(status, "FAIL" | "LEAK-FAIL" | "TIMEOUT" | "EXECFAIL") || status.starts_with("SIG")
}

/// A nextest filterset matching exactly these test names, the documented translation of
/// `cargo test -- --exact a b` (nexte.st/docs/selecting): `test(=a) + test(=b)`.
fn nextest_exact_filter(names: &[String]) -> String {
    names.iter().map(|n| format!("test(={n})")).collect::<Vec<_>>().join(" + ")
}

/// Names of every failed test in `cargo nextest run` output, first occurrence order. A failure shows up
/// when it happens and again in the final summary, so names are deduplicated. The test name is the last
/// token of the line (after the `[ time ]`, an optional `( n/N)` counter and the `<crate>::<bin>` id), and
/// is the libtest name the quarantine file uses.
fn nextest_failures(out: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in out.lines() {
        let mut tokens = line.split_whitespace();
        let Some(status) = tokens.next() else { continue };
        if !is_nextest_failure_status(status) || !line.contains('[') {
            continue;
        }
        if let Some(name) = tokens.next_back() {
            if !names.iter().any(|n| n == name) {
                names.push(name.to_string());
            }
        }
    }
    names
}

/// The perf step's knobs: the build set's busy-share ceiling (above it the sample takes the paired
/// ABBA path instead of a single run) and the budget its bench-scope waits and retries share.
#[derive(Debug, PartialEq)]
struct PerfQuiet {
    /// `BEICHEN_PERF_QUIET_PCT` (default `PERF_QUIET_PCT`): at or below it the host is quiet.
    threshold_pct: f64,
    /// `BEICHEN_PERF_QUIET_WAIT_S` (default `PERF_QUIET_WAIT_S`): seconds of scope waiting in total.
    wait_s: u64,
}

/// The env knobs of the quiet guard. Unparsable values fail closed like every gate input.
fn perf_quiet() -> Res<PerfQuiet> {
    let pct = env::var("BEICHEN_PERF_QUIET_PCT").ok();
    let wait = env::var("BEICHEN_PERF_QUIET_WAIT_S").ok();
    parse_perf_quiet(pct.as_deref(), wait.as_deref())
}

/// Pure half of `perf_quiet`: defaults for `None`, hard errors for garbage or out-of-range values.
fn parse_perf_quiet(pct: Option<&str>, wait: Option<&str>) -> Res<PerfQuiet> {
    let threshold_pct = match pct {
        Some(v) => {
            let n: f64 = v.trim().parse().map_err(|_| format!("BEICHEN_PERF_QUIET_PCT: '{v}' is not a number"))?;
            if !(0.0..=100.0).contains(&n) {
                return Err(format!("BEICHEN_PERF_QUIET_PCT: {n} is outside 0..100"));
            }
            n
        }
        None => PERF_QUIET_PCT,
    };
    let wait_s = match wait {
        Some(v) => v
            .trim()
            .parse()
            .map_err(|_| format!("BEICHEN_PERF_QUIET_WAIT_S: '{v}' is not a whole number of seconds"))?,
        None => PERF_QUIET_WAIT_S,
    };
    Ok(PerfQuiet { threshold_pct, wait_s })
}

/// Why a busy sample gets no single-run verdict: `host busy (NN% busy, threshold MM%) — a
/// single run cannot tell the server from the host`. The gate carries it into the log and into the
/// paired ABBA verdict's reason, so a reader sees which sample sent it there.
fn busy_reason(busy_pct: f64, threshold_pct: f64) -> String {
    format!(
        "host busy ({busy_pct:.0}% busy, threshold {threshold_pct:.0}%) — a single run cannot tell the server from the host"
    )
}

/// One `cpuN` line of `/proc/stat`: jiffy counters since boot. `busy` excludes idle and iowait, the
/// definition of tools/bench/hostload.js `readStat` (the bench's own load measurement).
#[derive(Debug, PartialEq)]
struct CpuTimes {
    cpu: u32,
    busy: u64,
    total: u64,
}

/// Per-CPU jiffy totals from `/proc/stat` text: every `cpuN` line, in file order. The aggregate
/// `cpu ` line, malformed lines and lines without the idle/iowait columns are ignored, and the sum
/// stops at 8 fields (user nice system idle iowait irq softirq steal) because the kernel's
/// guest/guest_nice are already counted in user/nice (hostload.js sums the same 8).
fn parse_proc_stat(text: &str) -> Vec<CpuTimes> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(name) = fields.next() else { continue };
        let Some(cpu) = name.strip_prefix("cpu").filter(|s| !s.is_empty()).and_then(|s| s.parse().ok()) else {
            continue;
        };
        let Ok(f) = fields.take(8).map(str::parse::<u64>).collect::<Result<Vec<_>, _>>() else {
            continue;
        };
        if f.len() < 5 {
            continue;
        }
        let total: u64 = f.iter().sum();
        out.push(CpuTimes { cpu, busy: total - f[3] - f[4], total });
    }
    out
}

/// Busy share of `cpus` over the window between two `parse_proc_stat` snapshots. CPUs missing from
/// either snapshot are skipped; a window without one jiffy tick has no busy share (`None`).
fn busy_pct_between(before: &[CpuTimes], after: &[CpuTimes], cpus: &[u32]) -> Option<f64> {
    let (mut busy, mut total) = (0u64, 0u64);
    for &cpu in cpus {
        let (Some(a), Some(b)) = (
            before.iter().find(|t| t.cpu == cpu),
            after.iter().find(|t| t.cpu == cpu),
        ) else {
            continue;
        };
        busy += b.busy.saturating_sub(a.busy);
        total += b.total.saturating_sub(a.total);
    }
    (total > 0).then(|| 100.0 * busy as f64 / total as f64)
}

/// `BEICHEN_BUILD_CPUS` / `BUILD_CPUS` syntax (systemd `AllowedCPUs`): `0-9`, `0-3,8,10-11`.
/// Sorted and deduplicated so one CPU can never count twice in the busy share.
fn parse_cpu_set(spec: &str) -> Res<Vec<u32>> {
    let mut cpus = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        let (lo, hi) = match part.split_once('-') {
            Some((lo, hi)) => (lo.trim(), hi.trim()),
            None => (part, part),
        };
        let bad = || format!("cpu set '{spec}': '{part}' is not a CPU or a range of CPUs");
        let lo: u32 = lo.parse().map_err(|_| bad())?;
        let hi: u32 = hi.parse().map_err(|_| bad())?;
        if lo > hi {
            return Err(format!("cpu set '{spec}': '{part}' runs downwards"));
        }
        cpus.extend(lo..=hi);
    }
    cpus.sort_unstable();
    cpus.dedup();
    Ok(cpus)
}

/// The build set's busy share over `secs`, sampled from `/proc/stat` (which reports every CPU of the
/// host, whatever cpuset this gate runs in).
fn build_busy_pct(cpus: &[u32], secs: u64) -> Res<f64> {
    let read = || fs::read_to_string("/proc/stat").map_err(|e| format!("read /proc/stat: {e}"));
    let before = parse_proc_stat(&read()?);
    std::thread::sleep(Duration::from_secs(secs));
    let after = parse_proc_stat(&read()?);
    busy_pct_between(&before, &after, cpus).ok_or_else(|| format!("no /proc/stat jiffies for the build set over {secs} s"))
}

/// The unit tools/bench/run_v1.sh runs in; only one bench can hold it.
const BENCH_SCOPE_UNIT: &str = "beichen-bench-run.scope";

/// Whether another bench holds `BENCH_SCOPE_UNIT` right now. A missing `systemctl` (WSL, other
/// hosts) reports free, exactly like the wait below.
fn bench_scope_active() -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", BENCH_SCOPE_UNIT])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Waits in `PERF_QUIET_STEP_S` steps while `BENCH_SCOPE_UNIT` is active (another bench is running),
/// for at most `budget_s` seconds all told; then fails closed. `already_s` is what earlier calls of
/// this gate already charged to the same budget (the perf step checks once before its quiet guard and
/// once more in `bench_run`, right before the start). Returns the budget spent so far, so calls chain.
fn wait_for_bench_scope(budget_s: u64, already_s: u64) -> Res<u64> {
    let mut waited_s = already_s;
    loop {
        if !bench_scope_active() {
            return Ok(waited_s);
        }
        if waited_s >= budget_s {
            return Err(format!("{BENCH_SCOPE_UNIT} stayed busy for {waited_s} s — another bench holds it"));
        }
        println!("gate: perf waiting for {BENCH_SCOPE_UNIT} (another bench is running, {waited_s} s so far)");
        std::thread::sleep(Duration::from_secs(PERF_QUIET_STEP_S));
        waited_s += PERF_QUIET_STEP_S;
    }
}

/// The `systemd-run` line `tools/cpuset.sh` prints when another bench owns `BENCH_SCOPE_UNIT`: the
/// scope is a singleton, so a bench that starts in the window between the gate's check and its own
/// start makes the gate's `systemd-run` die before the smoke runs at all. The test
/// `scope_busy_mark_names_the_unit_run_v1_takes` keeps the literal name tied to `BENCH_SCOPE_UNIT`.
const SCOPE_BUSY_MARK: &str = "Unit beichen-bench-run.scope was already loaded";

/// `tools/bench/run_v1.sh`'s exit status for "a `beichen-gate*` unit is active, refused before
/// anything started".
const RUN_V1_REFUSED: i32 = 3;

/// What a finished `run_v1.sh` attempt was, for the perf step's retry logic. Pure.
#[derive(Debug, PartialEq)]
enum RunOutcome {
    /// The run finished and wrote its result.
    Ran,
    /// It never started: another bench owns `BENCH_SCOPE_UNIT`.
    ScopeCollision,
    /// It never started: a `beichen-gate*` unit was seen active by run_v1's own guard.
    GateRefused,
    /// It ran and failed (or never started for some other reason): a verdict stands.
    Failed,
}

/// Classifies one attempt from its exit code and output. Pure, so no test has to bench anything.
fn run_outcome(code: i32, run_out: &str) -> RunOutcome {
    if code == 0 {
        RunOutcome::Ran
    } else if scope_collision(run_out) {
        RunOutcome::ScopeCollision
    } else if code == RUN_V1_REFUSED {
        RunOutcome::GateRefused
    } else {
        RunOutcome::Failed
    }
}

/// Whether a `tools/bench/run_v1.sh` run never started because it lost `BENCH_SCOPE_UNIT`. Pure.
fn scope_collision(run_out: &str) -> bool {
    run_out.contains(SCOPE_BUSY_MARK)
}

/// The gate-log phrase for an attempt that never started. Pure; `Ran`/`Failed` have no phrase
/// because they are never retried.
fn never_started(outcome: &RunOutcome) -> String {
    match outcome {
        RunOutcome::ScopeCollision => format!("{BENCH_SCOPE_UNIT} was taken by another bench"),
        RunOutcome::GateRefused => "run_v1 refused to bench while a beichen-gate* unit was active".to_string(),
        RunOutcome::Ran | RunOutcome::Failed => String::new(),
    }
}

/// What to do with a finished `run_v1.sh` attempt: an attempt that never started is not a
/// measurement and not a verdict, so it is waited out and retried inside the scope budget, and a
/// budget that runs out is INCONCLUSIVE rather than FAIL (wave68, 2026-10-21: this cost two gates
/// their perf verdict).
#[derive(Debug, PartialEq)]
enum ScopeRetry {
    /// The run ran: its own exit code stands (0 = measured, else FAIL).
    Done,
    /// Never started; retry after a wait, with this many budget seconds spent.
    Retry(u64),
    /// Never started and the budget is spent: no measurement is possible in this gate.
    GiveUp,
}

/// The decision on one finished attempt; pure, so no test has to wait. Every retry charges one
/// `PERF_QUIET_STEP_S` step to the budget, so repeated refusals always end in `GiveUp` instead of a
/// livelock (a bench can be free at the check and taken again at the start).
fn scope_retry(outcome: &RunOutcome, waited_s: u64, budget_s: u64) -> ScopeRetry {
    if matches!(outcome, RunOutcome::Ran | RunOutcome::Failed) {
        return ScopeRetry::Done;
    }
    let charged = waited_s.saturating_add(PERF_QUIET_STEP_S);
    if charged > budget_s {
        ScopeRetry::GiveUp
    } else {
        ScopeRetry::Retry(charged)
    }
}

/// The contention record for the gate log: the build set's busy share before the run (the perf
/// step's 10 s sample) and during the 60 s window (run_v1.sh's own host sample — hostload.js over
/// the scenario window, reused here rather than measured twice; on build host the set outside the
/// bench CPUs is exactly the build set).
fn perf_busy_line(pre_busy: f64, during_busy: Option<f64>, quiet_pct: f64) -> String {
    format!(
        "build set busy: {pre_busy:.2} before the run (10 s gate sample, quiet at <= {quiet_pct:.0}%), \
         {} during the 60 s window (run_v1 host sample)",
        during_busy.map_or("n/a".to_string(), |v| format!("{v:.2}"))
    )
}

/// The perf baseline: mean MSPT of the 50-bot walk and the allowed overshoot.
#[derive(Debug, PartialEq)]
struct PerfBaseline {
    mean_mspt: f64,
    tolerance_pct: f64,
    /// `walk50_oncpu_ms_per_tick`: the tick thread's own CPU time per tick. When set it is the
    /// verdict, and wall MSPT is reported only: wall time also counts waiting for a CPU, which the
    /// 50 bots on the same bench CPUs cause even on a quiet host (2026-10-17: wall 7.96 over the
    /// 7.82 limit with the build set 3.7 % busy, while on-cpu was 4.79, below the 4.95 of a pass).
    oncpu_ms: Option<f64>,
}

/// `docs/plan/perf-baseline.txt`: `key = value` lines, `#` starts a comment. Keys: `walk50_mean_mspt`
/// (ms, > 0) and `tolerance_pct` (>= 0).
fn parse_perf_baseline(text: &str) -> Res<PerfBaseline> {
    let (mut mean, mut tol, mut oncpu) = (None, None, None);
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let (key, value) = line.split_once('=').ok_or_else(|| format!("{PERF_BASELINE_FILE}: bad line '{line}'"))?;
        let value: f64 = value.trim().parse().map_err(|_| format!("{PERF_BASELINE_FILE}: bad number in '{line}'"))?;
        match key.trim() {
            "walk50_mean_mspt" => mean = Some(value),
            "tolerance_pct" => tol = Some(value),
            "walk50_oncpu_ms_per_tick" => oncpu = Some(value),
            other => return Err(format!("{PERF_BASELINE_FILE}: unknown key '{other}'")),
        }
    }
    let mean_mspt = mean.ok_or_else(|| format!("{PERF_BASELINE_FILE}: no walk50_mean_mspt"))?;
    let tolerance_pct = tol.ok_or_else(|| format!("{PERF_BASELINE_FILE}: no tolerance_pct"))?;
    if !(mean_mspt > 0.0) || !(tolerance_pct >= 0.0) || oncpu.is_some_and(|v| !(v > 0.0)) {
        return Err(format!("{PERF_BASELINE_FILE}: walk50_mean_mspt and walk50_oncpu_ms_per_tick must be > 0 and tolerance_pct >= 0"));
    }
    Ok(PerfBaseline { mean_mspt, tolerance_pct, oncpu_ms: oncpu })
}

/// The baseline with this host's on-cpu reference from `PERF_REFERENCE_ENV` (see there) substituted for the
/// file's `walk50_oncpu_ms_per_tick`. Unset keeps the file's number; garbage or a non-positive value fails the
/// step closed, like every other gate input.
fn host_reference(mut baseline: PerfBaseline, env_value: Option<&str>) -> Res<PerfBaseline> {
    let Some(raw) = env_value else { return Ok(baseline) };
    let ms: f64 = raw.trim().parse().map_err(|_| format!("{PERF_REFERENCE_ENV}: '{raw}' is not a number"))?;
    if !(ms > 0.0) {
        return Err(format!("{PERF_REFERENCE_ENV}: {ms} must be > 0 ms/tick"));
    }
    baseline.oncpu_ms = Some(ms);
    Ok(baseline)
}

struct PerfReport {
    /// Log lines (printed as `gate: perf <line>`): numbers, host load, the `/tps phases` table.
    lines: Vec<String>,
    /// Why the step fails, if it does.
    failure: Option<String>,
    /// The failure is the on-cpu limit on a run whose window was contended (`PERF_NOISY_OTHER_BUSY_PCT`):
    /// the gate pairs the candidate with main (`perf_paired`) instead of failing on it.
    contended_over: bool,
}

/// Judges one bench result JSON (tools/bench/bench.js) against the baseline: the run must have joined all
/// `bots` bots, sampled MSPT, read `/proc` without errors, and its mean MSPT must be within the tolerance.
/// `pre_busy` is the quiet guard's 10 s sample before the run; the during-window share is run_v1.sh's own
/// host sample, reused here. Both go into the report so later readers can judge contention.
fn perf_verdict(
    result: &serde_json::Value,
    baseline: &PerfBaseline,
    bots: u32,
    pre_busy: f64,
    quiet_pct: f64,
) -> PerfReport {
    let num = |v: &serde_json::Value| v.as_f64();
    let summary = &result["summary"];
    let mean = num(&summary["mspt"]["mean"]);
    let n = summary["mspt"]["n"].as_u64().unwrap_or(0);
    let limit = baseline.mean_mspt * (1.0 + baseline.tolerance_pct / 100.0);
    let fmt = |v: Option<f64>| v.map_or("n/a".to_string(), |x| format!("{x:.2}"));
    let mut lines = vec![format!(
        "MSPT mean {} p95 {} worst5s max {} over {n} samples; baseline {:.2} + {}% = limit {limit:.2}",
        fmt(mean),
        fmt(num(&summary["mspt"]["p95"])),
        fmt(num(&summary["worst5s_ms"]["max"])),
        baseline.mean_mspt,
        baseline.tolerance_pct
    )];
    let host = &result["host"];
    lines.push(format!(
        "host: cpuset {} allowed {} | bench cpus {}% busy, other cpus {}% busy | pre-boot quiet {} | load1 {}",
        host["cpuset_active"].as_str().unwrap_or("none"),
        host["allowed_cpus"].as_str().unwrap_or("?"),
        fmt(num(&host["bench_busy_pct"])),
        fmt(num(&host["other_busy_pct"])),
        host["pre_check"]["quiet"].as_bool().map_or("n/a".to_string(), |q| q.to_string()),
        fmt(num(&host["load1"])),
    ));
    lines.push(perf_busy_line(
        pre_busy,
        num(&host["other_busy_pct"]).or_else(|| num(&host["all_busy_pct"])),
        quiet_pct,
    ));
    let noisy = num(&host["other_busy_pct"]).is_some_and(|p| p > PERF_NOISY_OTHER_BUSY_PCT);
    if noisy {
        lines.push(format!(
            "WARN: other CPUs were >{PERF_NOISY_OTHER_BUSY_PCT}% busy during the run (shared L3/memory bandwidth); \
             the number is pessimistic, a rerun on a quieter host is meaningful"
        ));
    }
    match result["captured"]["text"].as_str() {
        Some(table) => {
            lines.push("phases (`tps phases`):".to_string());
            lines.extend(table.lines().map(str::to_string));
        }
        None => lines.push("phases: not captured".to_string()),
    }
    let joined = summary["bots_joined"].as_u64().unwrap_or(0);
    let mut oncpu_over = false;
    let failure = if joined != u64::from(bots) {
        Some(format!("only {joined}/{bots} bots joined"))
    } else if n == 0 || mean.is_none() {
        Some("no MSPT samples".to_string())
    } else if summary["sample_errors"].as_u64().unwrap_or(0) > 0 {
        Some("the server pid was not readable for the whole run (sample_errors > 0)".to_string())
    } else if let Some(base) = baseline.oncpu_ms {
        // On-CPU verdict: wall MSPT is reported above, but waiting for a CPU is not the server's cost.
        let oncpu_limit = base * (1.0 + baseline.tolerance_pct / 100.0);
        match result["captured"]["text"].as_str().and_then(tick_thread_oncpu) {
            None => Some("no `tick thread since boot … on-cpu` line in the captured `tps phases`".to_string()),
            Some(v) if v > oncpu_limit => {
                oncpu_over = true;
                Some(format!(
                    "tick-thread on-cpu {v:.3} ms/tick exceeds the baseline {base:.2} by more than {}% (limit {oncpu_limit:.2})",
                    baseline.tolerance_pct
                ))
            }
            Some(v) => {
                lines.push(format!(
                    "verdict on-cpu {v:.3} ms/tick <= limit {oncpu_limit:.2} (baseline {base:.2} + {}%){}",
                    baseline.tolerance_pct,
                    if mean.is_some_and(|m| m > limit) { "; wall MSPT over its limit is CPU waiting, not server cost" } else { "" }
                ));
                None
            }
        }
    } else if mean.is_some_and(|m| m > limit) {
        Some(format!(
            "mean MSPT {} exceeds the baseline {:.2} by more than {}% (limit {limit:.2})",
            fmt(mean),
            baseline.mean_mspt,
            baseline.tolerance_pct
        ))
    } else {
        None
    };
    PerfReport { lines, failure, contended_over: oncpu_over && noisy }
}

/// One `packet_diff` gate row: the scenarios that diverged (empty = all matched) and the
/// script's summary line.
struct PacketRow {
    divergent: Vec<String>,
    summary: String,
}

enum PacketRowError {
    /// Nothing listens on the oracle port: a host without the vanilla oracle (a VM pregate).
    NoOracle(String),
    /// The oracle was there but the row did not run (slot A down, the bot crashing).
    DidNotRun(String),
}

/// Stands for "diverged, but the report does not say which": it blocks.
const UNKNOWN_SCENARIO: &str = "?";

/// The scenario names whose entry in a `packet_diff.js --json` report is not `ok`.
fn divergent_scenarios(report: &serde_json::Value) -> Vec<String> {
    report["scenarios"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter(|e| e["ok"].as_bool() != Some(true))
                .map(|e| e["scenario"].as_str().unwrap_or(UNKNOWN_SCENARIO).to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// The divergent scenarios that fail the gate: the `GATE_BLOCKING_SCENARIOS` ones, an
/// unidentified divergence, or all of them when `all_blocking`.
fn packet_diff_blockers(divergent: &[String], all_blocking: bool) -> Vec<&str> {
    divergent
        .iter()
        .map(String::as_str)
        .filter(|s| all_blocking || *s == UNKNOWN_SCENARIO || GATE_BLOCKING_SCENARIOS.contains(s))
        .collect()
}

/// `git -C <root> <args>` stdout, or `None` when git fails or exits non-zero.
fn git_stdout(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Release ids a commit pins: the `versions/<id>.toml` names in `git ls-tree --name-only` output.
fn pinned_releases(ls_tree: &str) -> Vec<String> {
    ls_tree
        .lines()
        .filter_map(|line| line.trim().strip_prefix("versions/")?.strip_suffix(".toml"))
        .map(str::to_string)
        .collect()
}

/// Why main's kept binary cannot pair with the candidate on release `tree`, or `None` when its
/// commit pins that release. The reason names the newest release the commit pins.
fn pairing_mismatch(pins: &[String], tree: &str) -> Option<String> {
    if pins.iter().any(|p| p == tree) {
        return None;
    }
    let built = pins
        .iter()
        .max_by_key(|p| p.split('.').map(|n| n.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>())
        .map_or("unknown", String::as_str);
    Some(format!("main built for {built}, active {tree}"))
}

/// Which server-facing steps a branch can affect. `bots`: `suite`, `packet_diff`, `meetups` and
/// `tap` (they serve the binary and its guests to bots). `perf`: the perf step.
#[derive(Debug)]
struct Reach {
    bots: bool,
    perf: bool,
    /// One log line: what decided it.
    why: String,
}

impl Reach {
    fn full(why: &str) -> Reach {
        Reach { bots: true, perf: true, why: why.to_string() }
    }
}

/// What one changed path can affect.
#[derive(Debug, PartialEq)]
enum PathReach {
    /// Nothing a server-facing step measures: docs, test-only code (the `test` step covers it),
    /// ledger tables (unit tests read them), staging deploy scripts.
    Inert,
    /// The bot harness (`tools/bots/`) and the decode tap (`tools/decode-tap/`): the bot steps run.
    BotTools,
    /// `tools/bench/`: what the perf step runs.
    Bench,
    /// The gate itself (`xtask/`), the server, its guests, profiles, worlds, the lockfile, shared
    /// scripts such as `tools/cpuset.sh`, and any path not named above: everything runs.
    Everything,
}

/// Repo-relative paths that the candidate's Rust source embeds at build time: every
/// `include_str!`/`include_bytes!`/`include!` with a literal path, read from `HEAD`. `None` when git
/// fails or a hit does not parse, so the caller runs every step.
fn included_at_head(root: &Path) -> Option<BTreeSet<String>> {
    let hits = git_stdout(root, &["grep", "-noE", r#"include(_str|_bytes)?!\("[^"]*"\)"#, "HEAD", "--", "*.rs"])?;
    included_set(&hits)
}

/// The embedded paths of `git grep -noE` output. A literal path that climbs out of the repository
/// names no repo file, so it cannot make a changed path reachable: it is skipped (this file's own
/// unit tests carry such fixtures, and failing on them made every gate run every step). A hit that
/// does not parse at all fails closed.
fn included_set(hits: &str) -> Option<BTreeSet<String>> {
    let mut set = BTreeSet::new();
    for hit in hits.lines() {
        match included_target(hit) {
            Some(path) => {
                set.insert(path);
            }
            None if hit.splitn(4, ':').nth(3).is_some_and(|call| call.contains('"')) => {}
            None => return None,
        }
    }
    Some(set)
}

/// The file named by one `git grep -noE` hit (`HEAD:<file>:<line>:<macro call>`), with `.` and `..`
/// resolved against the including file's directory. `None` when the hit does not parse or climbs out
/// of the repository.
fn included_target(hit: &str) -> Option<String> {
    let mut parts = hit.splitn(4, ':');
    let (_rev, file, _line, call) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let rel = call.split('"').nth(1)?;
    let mut segs: Vec<&str> = file.rsplit_once('/').map_or_else(Vec::new, |(dir, _)| dir.split('/').collect());
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segs.pop()?;
            }
            name => segs.push(name),
        }
    }
    Some(segs.join("/"))
}

/// What one changed path can affect. A path that Rust source embeds at build time is never inert,
/// wherever it lives: the server binary changes with it (`coverage/entities.toml`).
fn path_reach(path: &str, included: &BTreeSet<String>) -> PathReach {
    const INERT_DIRS: [&str; 4] = ["docs/", "artifacts/", "deploy/", "crates/testkit/"];
    // Plugin libraries and acceptance tests deliberately retain plugins/'s full reach,
    // unlike crates/testkit/: a game change must exercise the staged guest and bot gates.
    if included.contains(path) {
        PathReach::Everything
    } else if path.ends_with(".md") || INERT_DIRS.iter().any(|d| path.starts_with(d)) {
        PathReach::Inert
    } else if path.starts_with("tools/bench/") {
        PathReach::Bench
    } else if path.starts_with("tools/bots/") || path.starts_with("tools/decode-tap/") {
        PathReach::BotTools
    } else {
        PathReach::Everything
    }
}

/// Folds the changed paths into the steps they reach; the log line names the first path that
/// switched each class on, so a skipped step can be traced to the change list.
fn change_reach(changed: &[&str], included: &BTreeSet<String>) -> Reach {
    let (mut bots, mut perf): (Option<&str>, Option<&str>) = (None, None);
    for &path in changed {
        match path_reach(path, included) {
            PathReach::Inert => {}
            PathReach::BotTools => {
                bots.get_or_insert(path);
            }
            PathReach::Bench => {
                perf.get_or_insert(path);
            }
            PathReach::Everything => {
                bots.get_or_insert(path);
                perf.get_or_insert(path);
            }
        }
    }
    let why = format!(
        "{} changed path(s); bot steps {}; perf {}",
        changed.len(),
        bots.map_or("SKIP (nothing they serve changed)".to_string(), |p| format!("run ({p})")),
        perf.map_or("SKIP (server binary unchanged)".to_string(), |p| format!("run ({p})")),
    );
    Reach { bots: bots.is_some(), perf: perf.is_some(), why }
}

/// Paired ABBA verdict: the candidate's summed on-cpu over main's must stay within `tol_pct`.
fn paired_verdict(base_sum: f64, cand_sum: f64, tol_pct: f64, base8: &str) -> Result<String, String> {
    let ratio = cand_sum / base_sum;
    let limit = 1.0 + tol_pct / 100.0;
    let line = format!("paired on-cpu candidate/main {base8} = {ratio:.3} (limit {limit:.3}, ABBA)");
    if base_sum > 0.0 && ratio <= limit { Ok(format!("{line}: PASS")) } else { Err(line) }
}

#[derive(Debug)]
enum PairedNext {
    Pass(String),
    Fail(String),
    /// Over the limit with rounds left: measure again before judging.
    AnotherRound(String),
}

/// What the paired perf step does after `rounds_done` rounds with these cumulative sums: a ratio
/// within the limit passes at once; one over it gets another round while `max_rounds` allows,
/// and fails on the last. A zero main sum is no measurement and never earns a retry.
fn paired_next(base_sum: f64, cand_sum: f64, rounds_done: u32, max_rounds: u32, tol_pct: f64, base8: &str) -> PairedNext {
    match paired_verdict(base_sum, cand_sum, tol_pct, base8) {
        Ok(line) => PairedNext::Pass(line),
        Err(line) if base_sum > 0.0 && rounds_done < max_rounds => PairedNext::AnotherRound(line),
        Err(line) => PairedNext::Fail(line),
    }
}

/// REPORT-ONLY: the candidate's mean on-cpu against the fixed reference in `PERF_BASELINE_FILE`, so
/// a slow creep that every paired step lets through (each within tolerance of the last) stays
/// visible in the gate log.
fn drift_line(cand_mean: f64, baseline: &PerfBaseline) -> String {
    match baseline.oncpu_ms {
        Some(base) => format!(
            "drift (report-only): candidate on-cpu mean {cand_mean:.3} ms/tick vs fixed reference {base:.2} ({:+.1}%)",
            (cand_mean / base - 1.0) * 100.0
        ),
        None => format!("drift (report-only): candidate on-cpu mean {cand_mean:.3} ms/tick; no fixed on-cpu reference"),
    }
}

/// Keeps the gate's perf binary as `<bins>/beichenmc-<sha8>` (a reflink on btrfs) together with
/// the guest bundle it serves, `<bins>/beichenmc-<sha8>.plugins/` ([`keep_guest_bundle`]), and
/// prunes all but the newest `PERF_BINS_KEEP` binaries (with their bundles), never main's
/// own (`protect`): the paired verdict of every later gate needs it, and a busy day of worker
/// pregates used to push it out.
fn keep_perf_bin(root: &Path, bin: &Path, bins: &Path, sha8: &str, protect: Option<&str>) -> Res<()> {
    fs::create_dir_all(bins).map_err(|e| format!("create {}: {e}", bins.display()))?;
    reflink(bin, &bins.join(format!("beichenmc-{sha8}")))?;
    keep_guest_bundle(root, &guest_bundle(bins, sha8))?;
    let protected = protect.map(|p| format!("beichenmc-{p}"));
    let mut kept: Vec<(std::time::SystemTime, PathBuf)> = fs::read_dir(bins)
        .map_err(|e| format!("read {}: {e}", bins.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("beichenmc-") && protected.as_deref() != Some(name.as_str())
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    kept.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old) in kept.into_iter().skip(PERF_BINS_KEEP) {
        let _ = fs::remove_file(&old);
        let _ = fs::remove_dir_all(old.with_extension("plugins"));
    }
    Ok(())
}

/// `<bins>/beichenmc-<sha8>.plugins`: the guests that binary is measured with.
fn guest_bundle(bins: &Path, sha8: &str) -> PathBuf {
    bins.join(format!("beichenmc-{sha8}.plugins"))
}

/// Snapshots the perf profile's guests from this checkout into `dst` in `serve --plugins-from`
/// layout: `<name>.wasm` (the release build), `<name>.toml` (its `plugin.toml`) and `<name>/`
/// (its `data/`). A later paired run serves this binary with exactly these guests: a guest built
/// by a newer tree may speak a plugin ABI the old binary cannot load (wave86c, 2026-10-25:
/// main's 0.3.0 host loaded none of a 0.4.0 guest and the bench refused the run).
fn keep_guest_bundle(root: &Path, dst: &Path) -> Res<()> {
    let _ = fs::remove_dir_all(dst);
    fs::create_dir_all(dst).map_err(|e| format!("create {}: {e}", dst.display()))?;
    for name in serve::profile_plugins(&root.join("profiles").join(PERF_PROFILE_FILE)) {
        let plugin = root.join("plugins").join(&name);
        let wasm = serve::plugin_wasm_dir(root).join("release").join(format!("{name}.wasm"));
        reflink(&wasm, &dst.join(format!("{name}.wasm")))?;
        fs::copy(plugin.join("plugin.toml"), dst.join(format!("{name}.toml")))
            .map_err(|e| format!("copy {}/plugin.toml: {e}", plugin.display()))?;
        if plugin.join("data").is_dir() {
            sys::copy_dir(&plugin.join("data"), &dst.join(&name))?;
        }
    }
    Ok(())
}

fn reflink(src: &Path, dst: &Path) -> Res<()> {
    let st = Command::new("cp")
        .args(["--reflink=auto", "-f"])
        .arg(src)
        .arg(dst)
        .status()
        .map_err(|e| format!("spawn cp: {e}"))?;
    if st.success() { Ok(()) } else { Err(format!("cp {} {} failed", src.display(), dst.display())) }
}

/// The on-cpu ms/tick of `tick thread since boot over N ticks: wall X ms/tick, on-cpu Y ms/tick, …`.
fn tick_thread_oncpu(text: &str) -> Option<f64> {
    let line = text.lines().rev().find(|l| l.contains("tick thread since boot"))?;
    let rest = line.split("on-cpu ").nth(1)?;
    rest.split_whitespace().next()?.parse().ok()
}

/// Names of every `test <name> ... FAILED` line, in output order.
fn failing_tests(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| {
            let t = l.trim();
            t.strip_prefix("test ")?.strip_suffix(" ... FAILED").map(str::to_string)
        })
        .collect()
}

/// Test targets whose binary died on a signal. `cargo test` reports one as
/// ``process didn't exit successfully: `<deps>/<stem>-<hash>` (signal: 7, SIGBUS: …)`` and, apart
/// from it (stdout and stderr interleave), ``error: test failed, to rerun pass `-p <pkg> --test <stem>` ``.
/// Each entry is that rerun argument list, matched by the binary's stem, or the bare stem when no
/// rerun line names it. In output order, once each.
fn crashed_targets(out: &str) -> Vec<String> {
    let reruns: Vec<&str> = out
        .lines()
        .filter_map(|l| l.trim().strip_prefix("error: test failed, to rerun pass `")?.strip_suffix('`'))
        .collect();
    let mut crashed: Vec<String> = Vec::new();
    for line in out.lines() {
        let Some(rest) = line.trim().strip_prefix("process didn't exit successfully: `") else { continue };
        let Some((path, status)) = rest.split_once("` (") else { continue };
        if !status.starts_with("signal: ") {
            continue;
        }
        let file = path.rsplit('/').next().unwrap_or(path);
        let stem = file.rsplit_once('-').map_or(file, |(stem, _hash)| stem);
        let target = reruns
            .iter()
            .find(|args| rerun_stem(args) == stem)
            .map_or_else(|| stem.to_string(), |args| (*args).to_string());
        if !crashed.contains(&target) {
            crashed.push(target);
        }
    }
    crashed
}

/// The binary stem a `to rerun pass` argument list builds (cargo writes `-` as `_`): the name after
/// `--test` or `--bin`, else the `-p` package (a `--lib` target).
fn rerun_stem(args: &str) -> String {
    let words: Vec<&str> = args.split_whitespace().collect();
    let after = |flag: &str| words.iter().position(|w| *w == flag).and_then(|i| words.get(i + 1)).copied();
    after("--test").or_else(|| after("--bin")).or_else(|| after("-p")).unwrap_or("").replace('-', "_")
}

/// Test names in the quarantine file: one per line, `#` starts a comment.
fn quarantine_names(text: &str) -> std::collections::HashSet<&str> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Makes a value safe for one Markdown table cell.
fn cell(s: &str) -> String {
    let flat: String = s
        .chars()
        .map(|c| match c {
            '|' => '/',
            '\n' | '\r' => ' ',
            c => c,
        })
        .collect();
    flat.chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "9c8e42f0a1b2c3d4e5f60718293a4b5c6d7e8f90";

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn remote_runs_in_place_only_on_build_host_itself() {
        assert!(host_is_local("local", false), "`local` always runs in place");
        assert!(host_is_local("buildhost", true), "the build-host marker makes the alias this machine");
        assert!(host_is_local("127.0.0.1", true));
        assert!(!host_is_local("buildhost", false), "remote host keeps ssh");
        assert!(!host_is_local("remote-box", true), "another host stays ssh even with marker");
    }

    #[test]
    fn local_defaults_to_slots_1_and_2() {
        let o = parse_opts(&[]).unwrap();
        assert_eq!((o.slots.0.k, o.slots.1.k), (1, 2));
        assert!(o.front);
        assert!(o.remote.is_none());
    }

    #[test]
    fn remote_defaults_to_lane_1_slots_7_and_8_without_perf() {
        let o = parse_opts(&args(&["--remote", "buildhost", SHA])).unwrap();
        assert_eq!((o.slots.0.k, o.slots.1.k), (7, 8));
        assert_eq!(o.lane, 1);
        assert!(o.perf, "a remote gate runs the perf smoke by default");
        assert_eq!(o.remote, Some(("buildhost".to_string(), SHA.to_string())));
    }

    #[test]
    fn lane_2_gets_its_own_slots_checkout_and_lock() {
        // `--lane` may also follow `--remote <host> <sha>`.
        let after = parse_opts(&args(&["--remote", "buildhost", SHA, "--lane", "2"])).unwrap();
        assert_eq!(after.lane, 2);
        let o = parse_opts(&args(&["--lane", "2", "--remote", "buildhost", SHA])).unwrap();
        assert_eq!((o.slots.0.k, o.slots.1.k), (10, 11));
        assert_eq!(o.lane, 2);
        assert_ne!(LANES[0].lock, LANES[1].lock);
        assert_ne!(LANES[0].checkout, LANES[1].checkout);
        let used: Vec<u8> = LANES.iter().flat_map(|l| [l.slots.0, l.slots.1]).collect();
        for (i, k) in used.iter().enumerate() {
            assert!(!used[i + 1..].contains(k), "slot {k} used by both lanes");
            assert!(slot(*k).is_ok());
        }
    }

    #[test]
    fn lane_needs_remote_and_a_valid_number() {
        assert!(parse_opts(&args(&["--lane", "2"])).is_err());
        assert!(parse_opts(&args(&["--lane", "3", "--remote", "buildhost", SHA])).is_err());
        assert!(parse_opts(&args(&["--lane"])).is_err());
    }

    #[test]
    fn nextest_is_opt_in() {
        assert!(!parse_opts(&[]).unwrap().nextest);
        assert!(parse_opts(&args(&["--nextest"])).unwrap().nextest);
    }

    #[test]
    fn perf_is_on_for_remote_gates_and_opt_in_locally() {
        assert!(!parse_opts(&[]).unwrap().perf);
        assert!(parse_opts(&args(&["--remote", "buildhost", SHA])).unwrap().perf);
        assert!(parse_opts(&args(&["--perf", "--remote", "buildhost", SHA])).unwrap().perf);
        assert!(!parse_opts(&args(&["--no-perf", "--remote", "buildhost", SHA])).unwrap().perf);
    }

    #[test]
    fn remote_script_pins_the_whole_gate_to_the_build_cpu_set_under_its_lock() {
        let s = remote_script(&LANES[1], SHA, (10, 11), " --front", " --perf", Some(BUILD_CPUS));
        assert!(s.starts_with("flock /srv/beichen-gate2/.lock systemd-run --scope "), "{s}");
        assert!(s.contains("-p AllowedCPUs=0-9"), "{s}");
        assert!(s.contains("--unit=beichen-gate2 "), "{s}");
        assert!(s.contains("env BEICHEN_CPUSET_ACTIVE=build BEICHEN_CPUSET_CPUS=0-9 BEICHEN_SCOPE_TAG=gate2 nice -n 5 bash -lc"), "{s}");
        assert!(s.contains("cd /srv/beichen-gate2/beichenmc && git fetch"), "{s}");
        assert!(s.contains(&format!("git checkout -q -f --detach {SHA}")), "{s}");
        assert!(s.ends_with("cargo xtask gate --slots 10,11 --front --perf\""), "{s}");
        let one = remote_script(&LANES[0], SHA, (7, 8), " --no-front", " --no-perf", Some("0-5"));
        assert!(one.contains("flock /srv/beichen-gate/.lock systemd-run"), "{one}");
        assert!(one.contains("-p AllowedCPUs=0-5 env BEICHEN_CPUSET_ACTIVE=build BEICHEN_CPUSET_CPUS=0-5 "), "{one}");
        assert!(!one.contains("nice -n"), "{one}");
        let unpinned = remote_script(&LANES[0], SHA, (7, 8), " --no-front", " --no-perf", None);
        assert!(unpinned.starts_with("flock /srv/beichen-gate/.lock bash -lc \"cd /srv/beichen-gate/beichenmc && "), "{unpinned}");
    }

    #[test]
    fn explicit_slots_and_no_front_are_kept() {
        let o = parse_opts(&args(&["--slots", "7,8", "--no-front"])).unwrap();
        assert_eq!((o.slots.0.k, o.slots.1.k), (7, 8));
        assert!(!o.front);
    }

    #[test]
    fn slots_7_and_8_are_valid_non_oracle_slots() {
        for k in [7u8, 8] {
            let s = slot(k).unwrap();
            assert!(!s.collides_oracle());
        }
        assert_eq!(slot(7).unwrap().game_port(), 25670);
        assert_eq!(slot(8).unwrap().rcon_port(), 25780);
    }

    #[test]
    fn rejects_equal_or_malformed_slot_pairs() {
        assert!(parse_opts(&args(&["--slots", "3,3"])).is_err());
        assert!(parse_opts(&args(&["--slots", "3"])).is_err());
        assert!(parse_opts(&args(&["--slots", "2,x"])).is_err());
    }

    #[test]
    fn rejects_bad_remote_arguments_and_unknown_flags() {
        assert!(parse_opts(&args(&["--remote", "buildhost", "HEAD;rm"])).is_err());
        assert!(parse_opts(&args(&["--remote", "-oProxyCommand=x", SHA])).is_err());
        assert!(parse_opts(&args(&["--remote", "buildhost"])).is_err());
        assert!(parse_opts(&args(&["--bogus"])).is_err());
    }

    #[test]
    fn check_diagnostics_match_the_plan_pattern() {
        assert!(is_check_diagnostic("crates/server/src/main.rs:82:5: warning: unused"));
        assert!(is_check_diagnostic("xtask/src/gate.rs:3:1: error[E0432]: bad"));
        assert!(!is_check_diagnostic("error: could not compile `beichen-server`"));
        assert!(!is_check_diagnostic("    Checking beichen-world v0.1.0"));
        assert!(!is_check_diagnostic("crates/x: nothing to see"));
    }

    #[test]
    fn suite_failures_reads_the_summary_line() {
        assert_eq!(suite_failures("PASS combat\nsuite failures: 0\n"), Some(0));
        assert_eq!(suite_failures("FAIL fall\nsuite failures: 2"), Some(2));
        assert_eq!(suite_failures("no summary here"), None);
    }

    #[test]
    fn suite_failed_names_are_the_top_level_fail_lines() {
        let out = "PASS smoke-join\nFAIL projectiles 8/9 -> results/p.json\n    FAIL  pearl_teleports  actual=0\n\
                   PASS fall 4/4\nFAIL portal_diff (no summary: timeout)\nFAIL place_diff 19/20 scenarios identical\n\
                   \u{20}    FAIL torch: oracle: Error\nFAIL smoke-join\nFAIL oracle-diff bots: no 26.3 bot stack\n\
                   suite failures: 5\n";
        assert_eq!(
            suite_failed_names(out),
            vec!["projectiles", "portal_diff", "place_diff", "smoke_join", "oracle_diff"]
        );
        assert!(suite_failed_names("PASS combat\nsuite failures: 0\n").is_empty());
    }

    #[test]
    fn e2e_requires_exit_zero_and_every_check() {
        assert!(e2e_passed("PASS meetups 30/30 -> run/x.json\n", 0));
        assert!(!e2e_passed("PASS meetups 30/30 -> run/x.json\n", 1));
        assert!(!e2e_passed("FAIL meetups 29/30 -> run/x.json\n", 1));
        assert!(!e2e_passed("PASS meetups 0/0 -> run/x.json\n", 0));
        assert!(!e2e_passed("no summary", 0));
    }

    /// main's kept binary pairs with the candidate only when its commit pins the candidate's
    /// active release; a commit's pins are its `versions/<id>.toml` names.
    #[test]
    fn perf_pairs_only_with_a_binary_built_for_the_active_release() {
        let pins_262 = pinned_releases("versions/26.1.2.toml\nversions/26.2.toml\nxtask/src/gate.rs\n");
        assert_eq!(pins_262, ["26.1.2", "26.2"]);
        assert_eq!(pairing_mismatch(&pins_262, "26.2"), None);
        assert_eq!(pairing_mismatch(&pins_262, "26.3").as_deref(), Some("main built for 26.2, active 26.3"));
        assert_eq!(pairing_mismatch(&[], "26.3").as_deref(), Some("main built for unknown, active 26.3"));
        let pins_numeric = pinned_releases("versions/26.9.toml\nversions/26.10.toml\n");
        assert_eq!(pairing_mismatch(&pins_numeric, "26.8").as_deref(), Some("main built for 26.10, active 26.8"));
    }

    #[test]
    fn quarantine_ignores_comments_and_blanks() {
        let q = quarantine_names("# owner W1.2\nfoo_test  # why\n\n  bar_test\n");
        assert!(q.contains("foo_test") && q.contains("bar_test"));
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn failing_tests_reads_libtest_failed_lines() {
        let out = "test foo::bar ... ok\ntest baz::qux ... FAILED\n";
        assert_eq!(failing_tests(out), vec!["baz::qux".to_string()]);
        assert!(failing_tests("test result: FAILED. 1 passed").is_empty());
    }

    #[test]
    fn crashed_targets_reads_signal_exits_from_interleaved_cargo_output() {
        // Gate uhc1109j's test step (2026-11-10): stdout and stderr interleave, a plain test failure
        // exits 101 (not a crash), and a lib target's rerun line names only the package.
        let out = "error: test failed, to rerun pass `-p beichen-testkit --test plugin_uhc_commands`\n\
                   \n\
                   Caused by:\n\
                   \x20 process didn't exit successfully: `/srv/g/target/debug/deps/plugin_uhc_commands-aedcf1d59f36752d` (signal: 7, SIGBUS: access to undefined memory)\n\
                   error: test failed, to rerun pass `-p beichen-testkit --test plugin_uhc_events`\n\
                   \n\
                   Caused by:\n\
                   running 2 tests\n\
                   \x20 process didn't exit successfully: `/srv/g/target/debug/deps/plugin_uhc_events-3367e94b1ab30009` (signal: 7, SIGBUS: access to undefined memory)\n\
                   error: test failed, to rerun pass `-p beichen-testkit --test spawn_egg_offspring`\n\
                   Caused by:\n\
                   \x20 process didn't exit successfully: `/srv/g/target/debug/deps/spawn_egg_offspring-0a1b2c3d4e5f6071` (exit status: 101)\n\
                   error: test failed, to rerun pass `-p beichen-server --lib`\n\
                   Caused by:\n\
                   \x20 process didn't exit successfully: `/srv/g/target/debug/deps/beichen_server-1122334455667788` (signal: 6, SIGABRT: process abort signal)\n\
                   \x20 process didn't exit successfully: `/srv/g/target/debug/deps/mystery-99aa88bb77cc66dd` (signal: 11, SIGSEGV: invalid memory reference)\n\
                   \x20 process didn't exit successfully: `/srv/g/target/debug/deps/plugin_uhc_events-3367e94b1ab30009` (signal: 7, SIGBUS: access to undefined memory)\n";
        assert_eq!(
            crashed_targets(out),
            vec![
                "-p beichen-testkit --test plugin_uhc_commands".to_string(),
                "-p beichen-testkit --test plugin_uhc_events".to_string(),
                "-p beichen-server --lib".to_string(),
                "mystery".to_string(),
            ]
        );
        assert!(crashed_targets("test result: FAILED. 1 passed\nerror: 1 target failed:\n").is_empty());
    }

    #[test]
    fn nextest_failures_reads_fail_lines_once_each() {
        let out = "        PASS [   0.004s] ( 1/3) mc-nbt::bin/mc-nbt roundtrip\n\
                   \x20       FAIL [   0.120s] ( 2/3) beichen-server tests::villagers::golem\n\
                   \x20    SIGABRT [   0.010s] ( 3/3) mc-world chunk::crash\n\
                   \x20  TIMEOUT [  60.001s] ( 3/3) mc-world chunk::slow\n\
                   ------------\n\
                   Summary [  1.2s] 3 tests run: 1 passed, 2 failed\n\
                   \x20       FAIL [   0.120s] ( 2/3) beichen-server tests::villagers::golem\n\
                   FAIL not a result line\n";
        assert_eq!(
            nextest_failures(out),
            vec!["tests::villagers::golem".to_string(), "chunk::crash".to_string(), "chunk::slow".to_string()]
        );
        assert!(nextest_failures("        PASS [ 0.1s] a b\n        SLOW [ 9s] a c\n").is_empty());
    }

    #[test]
    fn perf_baseline_parses_comments_and_rejects_nonsense() {
        let b = parse_perf_baseline("# why\nwalk50_mean_mspt = 4.5  # quiet run\ntolerance_pct=15\n").unwrap();
        assert_eq!(b, PerfBaseline { mean_mspt: 4.5, tolerance_pct: 15.0, oncpu_ms: None });
        assert!(parse_perf_baseline("tolerance_pct = 15\n").is_err());
        assert!(parse_perf_baseline("walk50_mean_mspt = 0\ntolerance_pct = 15\n").is_err());
        assert!(parse_perf_baseline("walk50_mean_mspt = x\ntolerance_pct = 15\n").is_err());
        assert!(parse_perf_baseline("walk50_mean_mspt = 4\ntolerance_pct = 15\nbogus = 1\n").is_err());
    }

    #[test]
    fn host_reference_substitutes_only_the_oncpu_number_and_fails_closed() {
        let text = "walk50_mean_mspt = 6.8\nwalk50_oncpu_ms_per_tick = 6.08\ntolerance_pct = 15\n";
        let file = parse_perf_baseline(text).unwrap();
        assert_eq!(host_reference(parse_perf_baseline(text).unwrap(), None).unwrap(), file);
        let host = host_reference(parse_perf_baseline(text).unwrap(), Some(" 5.9 ")).unwrap();
        assert_eq!(host, PerfBaseline { mean_mspt: 6.8, tolerance_pct: 15.0, oncpu_ms: Some(5.9) });
        // Unset on a host with no on-cpu number in the file: the reference is the env value alone.
        let no_oncpu = parse_perf_baseline("walk50_mean_mspt = 6.8\ntolerance_pct = 15\n").unwrap();
        assert_eq!(host_reference(no_oncpu, Some("5.5")).unwrap().oncpu_ms, Some(5.5));
        assert!(host_reference(parse_perf_baseline(text).unwrap(), Some("fast")).is_err());
        assert!(host_reference(parse_perf_baseline(text).unwrap(), Some("0")).is_err());
        assert!(host_reference(parse_perf_baseline(text).unwrap(), Some("-1")).is_err());
    }

    fn perf_result(mean: f64, joined: u64, n: u64, other_busy: f64) -> serde_json::Value {
        serde_json::json!({
            "summary": { "bots_joined": joined, "sample_errors": 0,
                "mspt": { "mean": mean, "p95": mean + 1.0, "n": n }, "worst5s_ms": { "max": 12.5 } },
            "host": { "cpuset_active": "bench", "allowed_cpus": "10-15", "bench_busy_pct": 40.0,
                "other_busy_pct": other_busy, "load1": 1.5, "pre_check": { "quiet": true } },
            "captured": { "text": "tick phases at tick 100\nENTITIES 1.0 ms" },
        })
    }

    #[test]
    fn perf_passes_up_to_the_tolerance_and_fails_above_it() {
        let base = PerfBaseline { mean_mspt: 4.0, tolerance_pct: 15.0, oncpu_ms: None };
        let ok = perf_verdict(&perf_result(4.6, 50, 13, 2.0), &base, 50, 2.0, 20.0);
        assert!(ok.failure.is_none(), "{:?}", ok.failure);
        assert!(ok.lines.iter().any(|l| l.contains("limit 4.60")), "{:?}", ok.lines);
        assert!(ok.lines.iter().any(|l| l == "ENTITIES 1.0 ms"), "the phases table is logged");
        assert!(
            ok.lines.iter().any(|l| l.starts_with("build set busy: 2.00 before the run") && l.contains("2.00 during the 60 s window")),
            "the contention record is logged: {:?}",
            ok.lines
        );
        let bad = perf_verdict(&perf_result(4.61, 50, 13, 2.0), &base, 50, 2.0, 20.0);
        assert!(bad.failure.as_deref().is_some_and(|f| f.contains("exceeds the baseline 4.00")), "{:?}", bad.failure);
    }

    #[test]
    fn perf_judges_on_cpu_when_the_baseline_has_it() {
        let base = PerfBaseline { mean_mspt: 4.0, tolerance_pct: 15.0, oncpu_ms: Some(4.0) };
        let with_oncpu = |wall: f64, oncpu: f64| {
            let mut r = perf_result(wall, 50, 13, 2.0);
            r["captured"]["text"] = serde_json::json!(format!(
                "tick phases at tick 100\ntick thread since boot over 1800 ticks: wall {wall:.3} ms/tick, on-cpu {oncpu:.3} ms/tick, waiting-for-cpu 2.0 ms/tick"
            ));
            r
        };
        // Wall over its limit only because of CPU waiting: on-cpu decides, and it passes.
        let waiting = perf_verdict(&with_oncpu(6.0, 4.5), &base, 50, 2.0, 20.0);
        assert!(waiting.failure.is_none(), "{:?}", waiting.failure);
        assert!(waiting.lines.iter().any(|l| l.contains("CPU waiting")), "{:?}", waiting.lines);
        // The server's own cost over the limit fails, whatever the wall time.
        let costly = perf_verdict(&with_oncpu(4.1, 4.61), &base, 50, 2.0, 20.0);
        assert!(costly.failure.as_deref().is_some_and(|f| f.contains("on-cpu 4.610")), "{:?}", costly.failure);
        // Quiet window: the over-limit number is the verdict, no paired run.
        assert!(!costly.contended_over);
        // Contended window: the same overage goes to the paired run against main.
        let mut contended = with_oncpu(4.1, 4.61);
        contended["host"]["other_busy_pct"] = serde_json::json!(74.0);
        assert!(perf_verdict(&contended, &base, 50, 2.0, 20.0).contended_over);
        // A contended run under the limit simply passes.
        let mut fine = with_oncpu(4.1, 4.5);
        fine["host"]["other_busy_pct"] = serde_json::json!(74.0);
        let fine = perf_verdict(&fine, &base, 50, 2.0, 20.0);
        assert!(fine.failure.is_none() && !fine.contended_over);
        // No on-cpu line in the capture: no verdict can be given, so the step fails.
        let missing = perf_verdict(&perf_result(4.1, 50, 13, 2.0), &base, 50, 2.0, 20.0);
        assert!(missing.failure.is_some_and(|f| f.contains("tick thread since boot")));
    }

    #[test]
    fn paired_verdict_passes_up_to_the_tolerance_over_main() {
        assert!(paired_verdict(10.0, 11.5, 15.0, "abcd1234").is_ok());
        assert!(paired_verdict(10.0, 11.6, 15.0, "abcd1234").is_err_and(|l| l.contains("1.160")));
        // A faster candidate passes; a zero base sum never does.
        assert!(paired_verdict(10.0, 8.0, 15.0, "abcd1234").is_ok());
        assert!(paired_verdict(0.0, 0.0, 15.0, "abcd1234").is_err());
    }

    /// One unlucky round must not fail a wave on its own, and a real regression must not pass by
    /// retrying forever: over the limit with rounds left measures again, the last round decides.
    #[test]
    fn paired_rounds_retry_once_then_judge_the_cumulative_sums() {
        assert!(matches!(paired_next(10.0, 11.0, 1, 2, 15.0, "abcd1234"), PairedNext::Pass(_)));
        assert!(matches!(paired_next(10.0, 12.0, 1, 2, 15.0, "abcd1234"), PairedNext::AnotherRound(_)));
        // Round 2 on the sums of both rounds: a noisy first round (12/10) diluted by a clean
        // second (10.5/10) passes; a consistent regression fails.
        assert!(matches!(paired_next(20.0, 22.5, 2, 2, 15.0, "abcd1234"), PairedNext::Pass(_)));
        assert!(matches!(paired_next(20.0, 24.0, 2, 2, 15.0, "abcd1234"), PairedNext::Fail(l) if l.contains("1.200")));
        // No main measurement is a failure at once, not a reason to retry.
        assert!(matches!(paired_next(0.0, 5.0, 1, 2, 15.0, "abcd1234"), PairedNext::Fail(_)));
    }

    /// Skipping a server-facing step is only safe when nothing it serves changed: a missed path
    /// here would merge an unmeasured server. Unknown paths must run everything.
    #[test]
    fn change_scope_skips_server_steps_only_for_changes_they_cannot_see() {
        let none = BTreeSet::new();
        let r = |paths: &[&str]| {
            let reach = change_reach(paths, &none);
            (reach.bots, reach.perf)
        };
        // Test-only and docs-only branches: the server binary and its guests are main's.
        assert_eq!(r(&["crates/testkit/tests/anvil.rs", "crates/testkit/src/client.rs"]), (false, false));
        assert_eq!(r(&["docs/plan/v2-plan.md", "crates/server/README.md", "deploy/staging/README.md"]), (false, false));
        assert_eq!(r(&[]), (false, false));
        // Harness halves reach only what they drive.
        assert_eq!(r(&["tools/bots/packet_diff.js"]), (true, false));
        assert_eq!(r(&["tools/bench/run_v1.sh"]), (false, true));
        // The server, its guests, profiles, the gate itself, shared scripts and unknown paths: all.
        for path in [
            "crates/server/src/gameplay/inventory.rs",
            "plugins/meetups/src/lib.rs",
            "profiles/meetups.toml",
            "coverage/ports.toml",
            "Cargo.lock",
            "xtask/src/gate.rs",
            "tools/cpuset.sh",
            "run/worlds/uhcmundo12/level.dat",
            "something-new/file",
        ] {
            assert_eq!(r(&["docs/x.md", path]), (true, true), "{path}");
        }
        // One server path among inert ones still runs everything, and the log names it.
        let mixed = change_reach(&["crates/testkit/tests/a.rs", "crates/server/src/server.rs"], &none);
        assert!(mixed.bots && mixed.perf && mixed.why.contains("crates/server/src/server.rs"), "{}", mixed.why);
    }

    /// `entity.rs` embeds `coverage/entities.toml` at build time, so the server binary changes with
    /// that file: an edit there must run the server-facing steps, never skip them as inert coverage.
    #[test]
    fn change_scope_coverage_entities_toml_runs_everything() {
        const ENTITY_RS: &str = include_str!("../../crates/beichen-plugin-bridge/src/api/entity.rs");
        let call = ENTITY_RS
            .lines()
            .filter(|l| l.contains("coverage/entities.toml"))
            .find_map(|l| l.find("include_str!").map(|at| &l[at..]))
            .expect("entity.rs embeds coverage/entities.toml with include_str!");
        let target = included_target(&format!("HEAD:crates/beichen-plugin-bridge/src/api/entity.rs:1:{call}"))
            .expect("the embed line parses");
        assert_eq!(target, "coverage/entities.toml");
        let included = BTreeSet::from([target]);
        assert_eq!(path_reach("coverage/entities.toml", &included), PathReach::Everything);
        let reach = change_reach(&["coverage/entities.toml"], &included);
        assert!(reach.bots && reach.perf, "{}", reach.why);
        // Without the embed in HEAD's set, a coverage table is still not inert.
        assert_eq!(path_reach("coverage/ports.toml", &BTreeSet::new()), PathReach::Everything);
    }

    /// Hits from `git grep -noE` resolve to repo-relative paths: `..` climbs from the including
    /// file's directory, and a hit with no literal path or one that climbs out of the repo is rejected.
    #[test]
    fn included_target_resolves_relative_to_the_including_file() {
        let hit = |file: &str, call: &str| format!("HEAD:{file}:1:{call}");
        let cooking = hit("crates/beichen-menu/src/cooking.rs", r#"include_str!("../assets/cooking.json")"#);
        assert_eq!(included_target(&cooking).as_deref(), Some("crates/beichen-menu/assets/cooking.json"));
        let defaults = hit("crates/beichen-menu/src/defaults.rs", r#"include_str!("enchant_tags.json")"#);
        assert_eq!(included_target(&defaults).as_deref(), Some("crates/beichen-menu/src/enchant_tags.json"));
        let entity =
            hit("crates/beichen-plugin-bridge/src/api/entity.rs", r#"include_str!("../../../../coverage/entities.toml")"#);
        assert_eq!(included_target(&entity).as_deref(), Some("coverage/entities.toml"));
        assert_eq!(included_target(&hit("a.rs", r#"include!("../../../x.rs")"#)), None);
        assert_eq!(included_target(&hit("xtask/src/gate.rs", "include_str!(name)")), None);
        assert_eq!(included_target("garbage"), None);
    }

    /// The scan of HEAD survives this file's own out-of-repo fixtures (they are string literals
    /// `git grep` finds here) and still collects real embeds; an unparseable line fails closed.
    #[test]
    fn included_set_skips_out_of_repo_fixtures_and_fails_closed_on_garbage() {
        let hits = concat!(
            "HEAD:crates/beichen-menu/src/cooking.rs:3:include_str!(\"../assets/cooking.json\")\n",
            "HEAD:xtask/src/gate.rs:2819:include_str!(\"../../../../../coverage/entities.toml\")\n",
            "HEAD:xtask/src/gate.rs:2821:include!(\"../../../x.rs\")\n",
        );
        let set = included_set(hits).expect("out-of-repo fixtures must not fail the scan");
        assert_eq!(set.into_iter().collect::<Vec<_>>(), vec!["crates/beichen-menu/assets/cooking.json".to_string()]);
        assert_eq!(included_set("garbage\n"), None);
    }

    /// Low-memory host must never overlap the runs (it OOMed), the 48 GiB VM should, and an unreadable
    /// meminfo must fall back to sequential.
    #[test]
    fn runs_overlap_only_above_the_memory_floor() {
        let low_mem = "MemTotal:       15214932 kB\nMemFree:          912345 kB\n";
        let vm = "MemFree: 1 kB\nMemTotal:       49330000 kB\n";
        assert!(meminfo_total_gib(low_mem).is_some_and(|g| g < OVERLAP_MIN_MEM_GIB));
        assert!(meminfo_total_gib(vm).is_some_and(|g| g >= OVERLAP_MIN_MEM_GIB));
        assert_eq!(meminfo_total_gib("MemTotal: lots\n"), None);
        assert_eq!(meminfo_total_gib(""), None);
    }

    /// A playtest scenario that diverges must fail the merge; a still-being-cleared scenario must
    /// not; a report the gate cannot read must not pass silently.
    #[test]
    fn packet_diff_blocks_on_playtest_scenarios_and_on_unreadable_reports() {
        let report = serde_json::json!({ "scenarios": [
            { "scenario": "inventory", "ok": true },
            { "scenario": "uhc-magma-cube", "ok": false },
            { "scenario": "swim", "ok": false },
            { "scenario": "uhc-harm" },
        ]});
        let divergent = divergent_scenarios(&report);
        assert_eq!(divergent, ["uhc-magma-cube", "swim", "uhc-harm"], "an entry without `ok: true` diverged");
        assert_eq!(packet_diff_blockers(&divergent, false), ["swim"]);
        assert_eq!(packet_diff_blockers(&divergent, true), ["uhc-magma-cube", "swim", "uhc-harm"]);
        let report_only = ["uhc-magma-cube".to_string(), "redstone-dispenser".to_string()];
        assert!(packet_diff_blockers(&report_only, false).is_empty());
        assert_eq!(packet_diff_blockers(&[UNKNOWN_SCENARIO.to_string()], false), [UNKNOWN_SCENARIO]);
        assert!(divergent_scenarios(&serde_json::json!({ "no": "scenarios" })).is_empty());
    }

    #[test]
    fn perf_fails_on_missing_bots_missing_samples_and_flags_a_noisy_host() {
        let base = PerfBaseline { mean_mspt: 4.0, tolerance_pct: 15.0, oncpu_ms: None };
        assert!(perf_verdict(&perf_result(1.0, 49, 13, 2.0), &base, 50, 2.0, 20.0).failure.is_some_and(|f| f.contains("49/50")));
        assert!(perf_verdict(&perf_result(1.0, 50, 0, 2.0), &base, 50, 2.0, 20.0).failure.is_some_and(|f| f.contains("no MSPT")));
        let noisy = perf_verdict(&perf_result(1.0, 50, 13, 55.0), &base, 50, 2.0, 20.0);
        assert!(noisy.failure.is_none());
        assert!(noisy.lines.iter().any(|l| l.starts_with("WARN")), "{:?}", noisy.lines);
    }

    #[test]
    fn proc_stat_parses_per_cpu_jiffies_and_skips_the_rest() {
        let snap = parse_proc_stat(
            "cpu  1000 0 1000 8000 1000 0 0 0 0 0\n\
             cpu0 100 0 100 800 100 0 0 0 0 0\n\
             cpu1 10 5 5 960 5 0 0 5 100 10\n\
             cpu2 broken line\n\
             cpu3 1 2 3 4\n\
             intr 12345 0 1\n\
             ctxt 999\n",
        );
        // cpu0: total 1100, idle+iowait 900, busy 200. cpu1: total 990 (guest columns not counted
        // twice), busy 25. The aggregate line, malformed lines and short lines are ignored.
        assert_eq!(
            snap,
            vec![
                CpuTimes { cpu: 0, busy: 200, total: 1100 },
                CpuTimes { cpu: 1, busy: 25, total: 990 },
            ]
        );
    }

    #[test]
    fn proc_stat_delta_computes_the_busy_share() {
        let before = parse_proc_stat("cpu0 100 0 100 800 100 0 0 0 0 0\ncpu1 0 0 0 1000 0 0 0 0 0 0\n");
        let after = parse_proc_stat("cpu0 105 0 105 885 105 0 0 0 0 0\ncpu1 0 0 0 1100 0 0 0 0 0 0\n");
        // cpu0: busy 200 -> 210 (delta 10) over total 1100 -> 1200 (delta 100) = 10 %.
        assert_eq!(busy_pct_between(&before, &after, &[0]), Some(10.0));
        // cpu1 ticks only idle jiffies, which dilutes the combined share to 5 %.
        assert_eq!(busy_pct_between(&before, &after, &[0, 1]), Some(5.0));
        assert_eq!(busy_pct_between(&before, &after, &[9]), None, "a CPU outside both snapshots contributes nothing");
        assert_eq!(busy_pct_between(&before, &before, &[0]), None, "no jiffy tick in the window: no busy share");
    }

    #[test]
    fn cpu_set_parsing_handles_ranges_lists_and_rejects_nonsense() {
        assert_eq!(parse_cpu_set("0-9").unwrap(), (0..=9).collect::<Vec<u32>>());
        assert_eq!(parse_cpu_set(" 3,1-2 ,3 ").unwrap(), vec![1, 2, 3], "sorted and deduplicated");
        assert_eq!(parse_cpu_set("7").unwrap(), vec![7]);
        for bad in ["", "x", "9-2", "1-2-3", "1,,2", "1-"] {
            assert!(parse_cpu_set(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn quiet_env_parsing_defaults_and_fails_closed_on_garbage() {
        let d = parse_perf_quiet(None, None).unwrap();
        assert_eq!(d, PerfQuiet { threshold_pct: PERF_QUIET_PCT, wait_s: PERF_QUIET_WAIT_S });
        assert_eq!(parse_perf_quiet(Some("12.5"), Some("60")).unwrap(), PerfQuiet { threshold_pct: 12.5, wait_s: 60 });
        assert!(parse_perf_quiet(Some("x"), None).is_err());
        assert!(parse_perf_quiet(Some("120"), None).is_err(), "over 100 % is nonsense");
        assert!(parse_perf_quiet(Some("nan"), None).is_err());
        assert!(parse_perf_quiet(None, Some("-1")).is_err());
        assert!(parse_perf_quiet(None, Some("1.5")).is_err(), "whole seconds only");
    }

    #[test]
    fn the_busy_message_pins_the_gate_log_wording() {
        assert_eq!(
            busy_reason(87.4, 20.0),
            "host busy (87% busy, threshold 20%) — a single run cannot tell the server from the host"
        );
    }

    #[test]
    fn perf_busy_line_records_before_and_during_the_window() {
        let l = perf_busy_line(12.25, Some(41.0), 20.0);
        assert_eq!(
            l,
            "build set busy: 12.25 before the run (10 s gate sample, quiet at <= 20%), 41.00 during the 60 s window (run_v1 host sample)"
        );
        assert!(perf_busy_line(0.0, None, 20.0).contains("n/a during the 60 s window"), "no run sample stays readable");
    }

    /// The tools grep the gate log: `tools/wave.sh` prints progress with
    /// `^gate: [a-z_]+ (PASS|FAIL|FLAKY|INCONCLUSIVE|SKIP)( |$)` and decides a pregate PASS with
    /// `^gate: PASS( |$)`, `tools/perf-quiet-watch.sh` watches `^gate: perf (PASS|FAIL|INCONCLUSIVE|FLAKY)`
    /// and both end on `^gate: (PASS|FAIL)`. A `(5s)` wall suffix broke all of them silently, so
    /// the verdict line keeps this exact shape and the wall goes on its own line. Any new verdict
    /// word must be added to those regexes in the same change (that is why `REPORT` is here).
    #[test]
    fn the_verdict_line_keeps_the_shape_the_tools_grep() {
        let steps = ["check", "plugins", "test", "suite", "meetups", "tap", "packet_diff", "perf", "stop"];
        let verdicts = ["PASS", "FAIL", "FLAKY"];
        fn shape(s: &str) -> &str {
            let rest = s.strip_prefix("gate: ").unwrap_or_else(|| panic!("no gate prefix: {s}"));
            let (step, verdict) = rest.split_once(' ').unwrap_or_else(|| panic!("no verdict: {s}"));
            assert!(
                step.chars().all(|c| c.is_ascii_lowercase() || c == '_') && !step.is_empty(),
                "step name must be lowercase ascii or '_': {step}"
            );
            verdict
        }
        for step in steps {
            for verdict in verdicts {
                assert_eq!(shape(&verdict_line(step, verdict)), verdict);
            }
            assert!(shape(&verdict_line(step, "INCONCLUSIVE (host busy)")).starts_with("INCONCLUSIVE"));
            assert!(shape(&verdict_line(step, "SKIP (no --front)")).starts_with("SKIP"));
            assert_eq!(shape(&verdict_line(step, "REPORT")), "REPORT");
        }
        // The concurrent-scope steps print their wall on their own line, never appended to a verdict.
        assert_eq!(verdict_line("test", "PASS"), "gate: test PASS");
        assert!(!verdict_line("test", "PASS").contains('('), "a bare verdict carries no suffix");
    }

    /// The final line keeps the shape the tools grep: `gate: PASS` alone when every step measured,
    /// and the names after it otherwise, which `^gate: PASS( |$)` still accepts.
    #[test]
    fn summary_line_names_every_inconclusive_step_and_keeps_the_pass_shape() {
        assert_eq!(summary_line(&[]), "gate: PASS");
        let two = ["perf".to_string(), "suite".to_string()];
        assert_eq!(summary_line(&two[..1]), "gate: PASS (INCONCLUSIVE: perf)");
        assert_eq!(summary_line(&two), "gate: PASS (INCONCLUSIVE: perf, suite)");
        for line in [summary_line(&[]), summary_line(&two)] {
            let rest = line.strip_prefix("gate: PASS").expect("PASS prefix");
            assert!(rest.is_empty() || rest.starts_with(' '), "{line} would not match ^gate: PASS( |$)");
        }
    }

    #[test]
    fn flake_cells_cannot_break_the_table() {
        assert_eq!(cell("a|b\nc"), "a/b c");
        assert_eq!(cell(&"x".repeat(300)).chars().count(), 200);
    }

    #[test]
    fn scope_collision_recognises_the_systemd_run_refusal() {
        // The exact line build host's systemd-run printed on gate wave68 (log lines 9620-9640).
        let wave68 = "Failed to start transient scope unit: Unit beichen-bench-run.scope was already loaded or has a fragment file.\n";
        assert!(scope_collision(wave68));
        assert!(scope_collision("run_v1: ours binary …\nFailed to start transient scope unit: Unit beichen-bench-run.scope was already loaded\n"));
        for other in [
            "",
            "run_v1: ours not built (target/release/beichenmc)",
            "[run_v1 2026-10-21T23:04:00Z] bench set 10-15 = 6 SMT threads of 16",
            "Unit beichen-bench-run.scope not found",
            "Failed to start transient scope unit: Unit something-else.scope was already loaded",
        ] {
            assert!(!scope_collision(other), "{other:?} is not a bench-scope collision");
        }
    }

    #[test]
    fn scope_busy_mark_names_the_unit_run_v1_takes() {
        assert!(SCOPE_BUSY_MARK.contains(BENCH_SCOPE_UNIT), "{SCOPE_BUSY_MARK} must name {BENCH_SCOPE_UNIT}");
    }

    #[test]
    fn run_outcome_separates_a_measurement_from_a_refusal() {
        let collision = "Failed to start transient scope unit: Unit beichen-bench-run.scope was already loaded or has a fragment file.\n";
        assert_eq!(run_outcome(0, ""), RunOutcome::Ran, "a finished run is a measurement, whatever it printed");
        assert_eq!(run_outcome(1, collision), RunOutcome::ScopeCollision);
        assert_eq!(
            run_outcome(RUN_V1_REFUSED, "run_v1: refusing to bench while a gate is running: beichen-gate1.service\n"),
            RunOutcome::GateRefused
        );
        // A parked Purpur JVM still exits 1 and IS a verdict: never retried as "never started".
        assert_eq!(run_outcome(1, "run_v1: v1-smoke-ours-1: joined 42/50 bots"), RunOutcome::Failed);
        assert_eq!(run_outcome(4, "CONFIG MISMATCH"), RunOutcome::Failed);
        // exit 3 without the guard's line is somebody else's code 3: still a failure.
        assert_eq!(run_outcome(RUN_V1_REFUSED, "run_v1: unknown argument '--bogus'"), RunOutcome::GateRefused);
    }

    #[test]
    fn never_started_phrases_name_the_cause() {
        assert!(never_started(&RunOutcome::ScopeCollision).contains(BENCH_SCOPE_UNIT));
        assert!(never_started(&RunOutcome::GateRefused).contains("beichen-gate*"));
        assert_eq!(never_started(&RunOutcome::Failed), "");
        assert_eq!(never_started(&RunOutcome::Ran), "");
    }

    #[test]
    fn run_v1_exit_3_is_the_gate_refusal() {
        assert_eq!(RUN_V1_REFUSED, 3);
    }

    #[test]
    fn scope_retry_waits_then_gives_up_inside_the_budget() {
        let budget = 90;
        for done in [RunOutcome::Ran, RunOutcome::Failed] {
            assert_eq!(scope_retry(&done, 0, budget), ScopeRetry::Done, "{done:?} stands on its own code");
            assert_eq!(scope_retry(&done, 90, budget), ScopeRetry::Done, "{done:?} is never retried");
        }
        assert_eq!(scope_retry(&RunOutcome::ScopeCollision, 0, budget), ScopeRetry::Retry(PERF_QUIET_STEP_S));
        assert_eq!(scope_retry(&RunOutcome::GateRefused, 0, budget), ScopeRetry::Retry(PERF_QUIET_STEP_S));
        // The first check already spent part of the budget: the retry continues from there.
        assert_eq!(scope_retry(&RunOutcome::ScopeCollision, 60, budget), ScopeRetry::Retry(60 + PERF_QUIET_STEP_S));
        assert_eq!(scope_retry(&RunOutcome::ScopeCollision, 90, budget), ScopeRetry::GiveUp, "budget spent: fail closed");
        assert_eq!(scope_retry(&RunOutcome::ScopeCollision, 0, 0), ScopeRetry::GiveUp, "a zero budget never retries");
        assert_eq!(
            scope_retry(&RunOutcome::ScopeCollision, 0, PERF_QUIET_STEP_S - 1),
            ScopeRetry::GiveUp,
            "a partial step does not fit"
        );
    }

    #[test]
    fn repeated_scope_collisions_end_in_give_up_not_a_livelock() {
        // Every refusal charges one step, so a bench that keeps winning the start cannot loop forever.
        let budget = PERF_QUIET_STEP_S * 2;
        for stuck in [RunOutcome::ScopeCollision, RunOutcome::GateRefused] {
            let mut waited = 0;
            let mut retries = 0;
            loop {
                match scope_retry(&stuck, waited, budget) {
                    ScopeRetry::Retry(charged) => {
                        assert!(charged > waited, "each retry must charge the budget");
                        waited = charged;
                        retries += 1;
                        assert!(retries <= 3, "unbounded retries: {retries} after {waited} s");
                    }
                    ScopeRetry::GiveUp => break,
                    ScopeRetry::Done => panic!("a refusal is never Done"),
                }
            }
            assert_eq!(retries, 2, "a {budget} s budget allows two {PERF_QUIET_STEP_S} s retries");
        }
    }

    /// The version-to-stack selection: one active-tree id decides the bot protocol, the front jars
    /// and the Purpur baseline, and every table agrees on which releases it knows. This is the
    /// test that has to change (with a proof run) if a new release is added.
    #[test]
    fn a_tree_id_picks_its_bot_stack_front_jars_and_purpur_baseline() {
        for tree in ["26.1.2", "26.2", "26.3"] {
            // Every pinned release resolves in all three tables; an unlisted one fails closed.
            let bots = crate::version::native_bots(tree).expect("bot stack table");
            let jars = crate::front::jars_for(tree).expect("front jar table");
            let purpur = purpur_pin(tree).unwrap_or_else(|| panic!("{tree} has no purpur baseline"));
            assert!(jars.velocity.starts_with("velocity-"), "{tree}: {}", jars.velocity);
            assert_eq!(jars.via.len(), 2, "{tree}: ViaVersion + ViaBackwards");
            assert!(purpur.jar.contains(&format!("-{}-", tree)), "{tree}: {}", purpur.jar);
            assert!(purpur.jar.contains(purpur.build), "{tree}: build {} not in {}", purpur.build, purpur.jar);
            // 26.1.2/26.2 keep the 26.1 default bots (the front translates); every newer release
            // needs a native stack, and its directory is named after the protocol.
            match tree {
                "26.3" => assert_eq!(bots, Some("26.3")),
                _ => assert_eq!(bots, None),
            }
        }
        // 26.3's three answers, spelled out: 777 bots, its own proxy pin (Via 5.12.2, `front.rs`
        // JARS_26_3), Purpur build 2655.
        assert_eq!(crate::version::native_bots("26.3").unwrap(), Some("26.3"));
        assert_eq!(crate::front::jars_for("26.3").unwrap(), crate::front::JARS_26_3);
        let pin = purpur_pin("26.3").unwrap();
        assert_eq!((pin.jar, pin.build), ("purpur-26.3-2655.jar", "2655"));
        // An unlisted release fails closed everywhere: a gate must never run a whole suite against
        // the wrong protocol.
        assert!(crate::version::native_bots("26.4").unwrap_err().contains("no bot stack for vanilla 26.4"));
        assert!(crate::front::jars_for("26.4").unwrap_err().contains("no front jars for vanilla 26.4"));
        assert_eq!(purpur_pin("26.4"), None);
        // `tools/bots/node263` is where the 26.3 stack lives, and `suite.sh` derives the same name
        // from the protocol it read out of the active tree.
        let suite = include_str!("../../tools/bots/suite.sh");
        assert!(suite.contains("diff_stack=node${proto//./}"), "suite.sh derives node<preset> from the protocol");
        assert!(suite.contains(".vanilla/version.json"), "suite.sh reads the ACTIVE tree's id");
    }

    /// The Purpur line: on disk, missing jar, or a release Purpur has no build for. None of the
    /// three may fail the perf step (`run_v1.sh` runs `SERVERS=ours`), and the SKIP wording is what
    /// the activation checklist in `tools/AGENT-HARNESS.md` tells the orchestrator to look for.
    #[test]
    fn the_purpur_line_reports_the_build_skips_without_failing_and_never_panics() {
        let home = Path::new("/srv/beichen-bench/purpur");
        let present = purpur_lines("26.3", home, |_| true);
        assert_eq!(present.len(), 1);
        assert!(present[0].starts_with("perf: purpur purpur-26.3-2655.jar (26.3 build 2655)"), "{}", present[0]);

        let missing = purpur_lines("26.3", home, |_| false);
        assert_eq!(missing.len(), 1);
        assert!(missing[0].starts_with("perf: purpur SKIP (26.3 build 2655 exists"), "{}", missing[0]);
        assert!(missing[0].contains("/v2/purpur/26.3/2655/download"), "{}", missing[0]);

        let none = purpur_lines("26.4", home, |_| true);
        assert_eq!(none.len(), 1);
        assert!(none[0].starts_with("perf: purpur SKIP (no 26.4 build"), "{}", none[0]);

        // The line shape must not look like a step verdict: `tools/wave.sh` greps
        // `^gate: [a-z_]+ (PASS|FAIL|…)`, and nothing here may match it. The gate prints each line
        // as `gate: <line>`, whose first token is `perf:` (a colon is not in `[a-z_]+`), so a
        // `perf: purpur SKIP …` line can never be read as the verdict of a step.
        for line in present.iter().chain(&missing).chain(&none) {
            let full = format!("gate: {line}");
            let mut words = full.split_whitespace();
            let (gate, name, third) = (words.next().unwrap_or(""), words.next().unwrap_or(""), words.next().unwrap_or(""));
            let looks_like_verdict = gate == "gate:"
                && !name.is_empty()
                && name.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                && matches!(third, "PASS" | "FAIL" | "FLAKY" | "INCONCLUSIVE" | "SKIP" | "REPORT");
            assert!(!looks_like_verdict, "{full} would be read as the verdict of a step named '{name}'");
        }
    }

    #[test]
    fn the_gate_purpur_table_has_valid_pins() {
        for tree in ["26.1.2", "26.2", "26.3"] {
            let pin = purpur_pin(tree).unwrap();
            assert!(pin.jar.contains(tree), "{tree}: {}", pin.jar);
            assert!(pin.jar.contains(pin.build), "{tree}: {}", pin.jar);
        }
    }

    /// `tools/oracle-start.sh` must stay version-agnostic: after `version activate 26.3` the only
    /// change is that `.vanilla/version.json` says 26.3 and `.vanilla/server-26.3.jar` is the tree's
    /// jar, so a literal release name or a literal jar in the script would boot the wrong server on
    /// 25590 and silently gate the bots against a 26.2 oracle. The world of the new tree is fresh
    /// (`.vanilla-26.3/oracle/` holds only `eula.txt` + `server.properties`), which is what the
    /// differential rows expect: first boot generates 26.3 worldgen.
    #[test]
    fn the_oracle_script_boots_whatever_the_active_tree_holds() {
        let sh = include_str!("../../tools/oracle-start.sh");
        assert!(sh.contains(".vanilla/version.json"), "the oracle reads the ACTIVE tree's id");
        assert!(sh.contains(r#"jar="$vanilla/server-$ver.jar""#), "the jar name follows the id");
        assert!(sh.contains(r#"cd "$vanilla/oracle""#), "the JVM runs in the active tree's oracle dir");
        for literal in ["26.2", "26.3", "server-26", "purpur"] {
            assert!(!sh.contains(literal), "oracle-start.sh must not name '{literal}'");
        }
        // `activate_in` swaps whole trees, so the tree it swaps in must carry the jar the script
        // execs: `.vanilla-26.3/server-26.3.jar` next to `version.json` (checked on disk here).
        if let Ok(tree_str) = std::env::var("BEICHEN_VANILLA_TREE_26_3") {
            let tree = Path::new(&tree_str);
            if tree.is_dir() {
                let id = crate::version::tree_id(tree).expect("26.3 version.json");
                assert_eq!(id, "26.3");
                assert!(tree.join(format!("server-{id}.jar")).is_file(), "the staged tree ships its jar at the root");
                assert!(tree.join("oracle/server.properties").is_file(), "and the oracle properties activate swaps in");
            }
        }
    }

    /// The gate's own reading of one tree id: what it prints, and the env it hands the bots.
    #[test]
    fn the_gate_reads_one_tree_id_into_a_stack_line_and_bot_env() {
        let gate = |tree: &str| Gate {
            root: PathBuf::from("/repo"),
            sha: SHA.to_string(),
            jobs: "4".into(),
            front: true,
            perf: false,
            nextest: false,
            a: Slot { k: 1 },
            b: Slot { k: 2 },
            tree: tree.to_string(),
            inconclusive: Mutex::new(Vec::new()),
        };
        let at263 = gate("26.3");
        let bots = crate::version::native_bots("26.3").unwrap();
        let line = at263.stack_line(bots, crate::front::jars_for("26.3").unwrap());
        assert!(line.starts_with("vanilla 26.3 (bots: native 26.3 via tools/bots/node263;"), "{line}");
        assert!(line.contains("velocity-4.2.0-30.jar + ViaVersion-5.12.2.jar + ViaBackwards-5.12.2.jar"), "{line}");
        assert!(line.ends_with("purpur purpur-26.3-2655.jar)"), "{line}");
        assert_eq!(at263.bot_env().unwrap(), vec![("BEICHEN_BOT_PROTOCOL", "26.3")]);

        let at262 = gate("26.2");
        let line = at262.stack_line(crate::version::native_bots("26.2").unwrap(), crate::front::jars_for("26.2").unwrap());
        assert!(line.starts_with("vanilla 26.2 (bots: default 26.1 stack"), "{line}");
        assert!(line.ends_with("purpur purpur-26.2-2618.jar)"), "{line}");
        assert!(at262.bot_env().unwrap().is_empty(), "26.2 keeps the 26.1 default bots");
        // An unlisted tree fails closed here too, not only in the tables.
        let at264 = gate("26.4");
        assert!(at264.bot_env().is_err());
        let line = at264.stack_line(None, crate::front::jars_for("26.2").unwrap());
        assert!(line.ends_with("no purpur 26.4 build)"), "{line}");
    }

    #[test]
    fn the_gate_marks_its_own_bench_runs_so_run_v1_does_not_refuse_them() {
        assert_eq!(GATE_PERF_ENV, ("BEICHEN_GATE_PERF", "1"));
    }
}
