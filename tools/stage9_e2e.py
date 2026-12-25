#!/usr/bin/env python3
"""Stage 9 end-to-end verification suite for XBeichen (MC 26.4 / protocol 778).

Stdlib-only, event-driven verification reusing stage2_e2e and stage4_e2e helpers
without modifying them.

Suites:
  1. Build `xb_probe` & `xbeichen` and run `xb_probe worldgen --seed 424242` twice
     to verify the 6-case dimension matrix and bit-exact seed determinism
  2. CLI `--worldgen` profile checks (reject `turbo`/`legacy`, accept `vanilla`/`flat`)
     plus live `--generator vanilla --seed 424242` exploration (6 chunk borders) with
     interleaved chat RTT probes (p99 < 100ms), `s9_chunk_info` non-flat Vanilla 26.4.1
     terrain & 2-world determinism checks, block edit (`setblock`), `save-all`, cold
     restart & persistence check (`s9_block` with fallback to `s6_get`)
  3. Optional live `beichenmc-proxy` -> `xbeichen --generator vanilla --seed 424242`
     crossing 2 chunk borders with chat RTT verification and clean disconnect (--proxy-bin)

Use --self-test to verify all parsers, CLI builders, and offline client checks
without requiring compiled server or probe binaries.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from typing import Any, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage2_e2e as s2  # noqa: E402
import stage4_e2e as s4  # noqa: E402

E2EError = s2.E2EError
REPO_ROOT = s2.REPO_ROOT

# ---------------------------------------------------------------------------
# Stage 9 Constants & Contract Patterns
# ---------------------------------------------------------------------------

DEFAULT_SEED = 424242
DEFAULT_GENERATOR = "vanilla"
DEFAULT_RCON_PASSWORD = s4.DEFAULT_RCON_PASSWORD
DEFAULT_PROXY_SECRET = "proxy-s9-vel-secret-264"
DEFAULT_VIEW_DISTANCE = 2

MIN_INITIAL_CHUNKS = 9
EXPLORATION_BORDER_COUNT = 6
PROXY_BORDER_COUNT = 2
EXPLORATION_LATENCY_P99_BUDGET_MS = 100.0
PROXY_LATENCY_P99_BUDGET_MS = 250.0

REQUIRED_WORLDGEN_CASES: tuple[str, ...] = (
    "noise_improved_perlin_blended",
    "overworld_chunk_determinism",
    "nether_ceiling_lava",
    "end_islands_pillars",
    "biomes_and_structures",
    "bounded_gen_throughput",
)

EDIT_POS: tuple[int, int, int] = (0, 80, 0)
EDIT_BLOCK = "minecraft:obsidian"

WORLDGEN_CASE_RE = re.compile(
    r"^worldgen_case\s+name=(\S+)\s+pass=(true|false)(?:\s+(.*))?$"
)
WORLDGEN_FINGERPRINT_RE = re.compile(
    r"^worldgen_fingerprint\s+dim=(\S+)\s+seed=(-?\d+)\s+hash=([0-9a-fA-F]+)(?:\s+.*)?$"
)
WORLDGEN_SUMMARY_RE = re.compile(
    r"^worldgen_summary\s+passed=(\d+)\s+total=(\d+)(?:\s+.*)?$"
)

BLOCK_FMT_RE = re.compile(
    r"Block\s*\(\s*(-?\d+)\s*,\s*(-?\d+)\s*,\s*(-?\d+)\s*\)\s*=\s*state=(\d+)\s+(\S+)"
)
SETBLOCK_FMT_RE = re.compile(
    r"Set\s*\(\s*(-?\d+)\s*,\s*(-?\d+)\s*,\s*(-?\d+)\s*\)\s*->\s*state=(\d+)(?:\s+(\S+))?"
)
KV_RE = re.compile(r"([a-zA-Z_][a-zA-Z0-9_]*)=([^\s]+)")
HEX_RE = re.compile(r"^[0-9a-fA-F]+$")
BLOCK_ID_RE = re.compile(r"^[a-z0-9_.-]+:[a-z0-9_./-]+$")
UNKNOWN_CMD_RE = re.compile(r"^\s*Unknown\s+command\b", re.IGNORECASE)
RCON_ERROR_RE = re.compile(r"^\s*(?:Error|Usage|Invalid|Unknown\s+command)\b", re.IGNORECASE)


# ---------------------------------------------------------------------------
# Parsed Result Types
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class WorldgenCase:
    name: str
    passed: bool
    detail: str = ""


@dataclass(frozen=True)
class WorldgenProbeResult:
    cases: dict[str, WorldgenCase]
    fingerprints: dict[tuple[str, int], str]
    overworld_hash: str
    passed: int
    total: int


@dataclass(frozen=True)
class ChunkInfo:
    cx: Optional[int]
    cz: Optional[int]
    surface_y: int
    biome: str
    fingerprint: str
    non_flat: Optional[bool]
    raw: str


@dataclass(frozen=True)
class BlockQueryResult:
    x: Optional[int]
    y: Optional[int]
    z: Optional[int]
    block: str
    state_id: Optional[int]
    raw: str


# ---------------------------------------------------------------------------
# CLI Builders
# ---------------------------------------------------------------------------


def build_probe_worldgen_cmd(
    probe_bin: str,
    seed: int = DEFAULT_SEED,
    vanilla_data: Optional[str] = None,
) -> list[str]:
    """Build argv for `xb_probe worldgen --seed <seed> [--vanilla-data <dir>]`."""
    cmd = [probe_bin, "worldgen", "--seed", str(seed)]
    if vanilla_data:
        cmd.extend(["--vanilla-data", vanilla_data])
    return cmd


def build_xbeichen_s9_cmd(
    binary: str,
    work_dir: str,
    world_dir: str,
    generator: str = DEFAULT_GENERATOR,
    seed: int = DEFAULT_SEED,
    port: int = 0,
    rcon_port: Optional[int] = None,
    rcon_password: Optional[str] = None,
    forwarding: str = "none",
    velocity_secret: Optional[str] = None,
    vanilla_data: Optional[str] = None,
    view_distance: int = DEFAULT_VIEW_DISTANCE,
    compression: int = 256,
    max_players: int = 20,
    accept_eula: bool = True,
) -> list[str]:
    """Build argv for `xbeichen` with Stage 9 `--generator` and `--seed` flags.

    Uses the existing `--world-dir` flag from `apps/xbeichen/main.blood` (same as stage4_e2e).
    """
    cmd = s4.build_xbeichen_s4_cmd(
        binary=binary,
        work_dir=work_dir,
        world_dir=world_dir,
        port=port,
        rcon_port=rcon_port,
        rcon_password=rcon_password,
        forwarding=forwarding,
        velocity_secret=velocity_secret,
        vanilla_data=vanilla_data,
        view_distance=view_distance,
        compression=compression,
        max_players=max_players,
        accept_eula=accept_eula,
    )
    cmd.extend(["--generator", generator, "--seed", str(seed)])
    return cmd


def start_xbeichen_s9(
    binary: str,
    work_dir: str,
    world_dir: str,
    ready_timeout: float = 60.0,
    **kwargs: Any,
) -> tuple[s2.ManagedProcess, int, int, str]:
    """Spawn `xbeichen` with Stage 9 worldgen flags and wait for event-driven READY line."""
    cmd = build_xbeichen_s9_cmd(binary, work_dir, world_dir, **kwargs)
    mp = s2.ManagedProcess(cmd, ready_regex=s2.READY_RE, label="xbeichen")
    m = mp.wait_ready(timeout=ready_timeout)
    return mp, int(m.group(1)), int(m.group(2)), m.group(4)


def verify_worldgen_cli_profiles(server_bin: str, vanilla_data: Optional[str]) -> None:
    """Verify `--worldgen` rejects `turbo`/`legacy` and accepts `vanilla`/`flat`."""
    for bad in ("turbo", "legacy"):
        cmd = [server_bin, "--worldgen", bad, "--accept-eula", "--max-ticks", "0"]
        res = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=False, timeout=15.0)
        if res.returncode == 0:
            raise E2EError(f"expected --worldgen {bad} to fail, but rc=0")
        combined = (res.stdout + "\n" + res.stderr).lower()
        if "vanilla|flat" not in combined:
            raise E2EError(
                f"expected --worldgen {bad} error to mention vanilla|flat, got:\n{combined}"
            )

    with tempfile.TemporaryDirectory(prefix="xb_s9_cli_") as tmp:
        for good in ("vanilla", "flat"):
            work_dir = os.path.join(tmp, f"work_{good}")
            os.makedirs(work_dir, exist_ok=True)
            cmd = [
                server_bin,
                "--work-dir",
                work_dir,
                "--port",
                "0",
                "--worldgen",
                good,
                "--view-distance",
                "1",
                "--accept-eula",
                "--max-ticks",
                "0",
            ]
            if vanilla_data and good == "vanilla":
                cmd.extend(["--vanilla-data", vanilla_data])
            res = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=False, timeout=60.0)
            if res.returncode != 0:
                raise E2EError(
                    f"expected --worldgen {good} to succeed (rc=0), got rc={res.returncode}:\n"
                    f"stdout:\n{res.stdout}\nstderr:\n{res.stderr}"
                )
    print("PASS [Suite 2a] CLI --worldgen rejects turbo/legacy and accepts vanilla/flat")


# ---------------------------------------------------------------------------
# Output & RCON Parsers
# ---------------------------------------------------------------------------


def parse_worldgen_probe_output(
    stdout: str,
    expected_seed: int = DEFAULT_SEED,
    required_cases: tuple[str, ...] = REQUIRED_WORLDGEN_CASES,
) -> WorldgenProbeResult:
    """Parse and strictly validate `xb_probe worldgen --seed <seed>` output."""
    cases: dict[str, WorldgenCase] = {}
    fingerprints: dict[tuple[str, int], str] = {}
    summary: Optional[tuple[int, int]] = None

    for raw_line in stdout.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        m_case = WORLDGEN_CASE_RE.match(line)
        if m_case is not None:
            name = m_case.group(1)
            passed = m_case.group(2) == "true"
            detail = (m_case.group(3) or "").strip()
            cases[name] = WorldgenCase(name=name, passed=passed, detail=detail)
            continue

        m_fp = WORLDGEN_FINGERPRINT_RE.match(line)
        if m_fp is not None:
            dim = m_fp.group(1)
            fp_seed = int(m_fp.group(2))
            fp_hash = m_fp.group(3).lower()
            fingerprints[(dim, fp_seed)] = fp_hash
            continue

        m_sum = WORLDGEN_SUMMARY_RE.match(line)
        if m_sum is not None:
            summary = (int(m_sum.group(1)), int(m_sum.group(2)))
            continue

    if summary is None:
        raise E2EError(f"xb_probe worldgen missing worldgen_summary line:\n{stdout}")
    passed_count, total_count = summary
    if passed_count < len(required_cases):
        raise E2EError(
            f"xb_probe worldgen passed={passed_count} < required {len(required_cases)} "
            f"(total={total_count})"
        )
    if passed_count != total_count:
        failed_names = sorted(name for name, c in cases.items() if not c.passed)
        raise E2EError(
            f"xb_probe worldgen summary mismatch: passed={passed_count} != total={total_count} "
            f"(failed={failed_names})"
        )

    missing_cases = [name for name in required_cases if name not in cases]
    if missing_cases:
        raise E2EError(
            f"xb_probe worldgen missing required case(s): {missing_cases}; "
            f"saw={sorted(cases.keys())}"
        )

    failed_required = [name for name in required_cases if not cases[name].passed]
    if failed_required:
        details = {name: cases[name].detail for name in failed_required}
        raise E2EError(f"xb_probe worldgen required case(s) failed: {details}")

    fp_key = ("overworld", expected_seed)
    if fp_key not in fingerprints:
        raise E2EError(
            f"xb_probe worldgen missing worldgen_fingerprint dim=overworld seed={expected_seed}; "
            f"saw={sorted(fingerprints.keys())}"
        )
    overworld_hash = fingerprints[fp_key]
    if not overworld_hash or HEX_RE.match(overworld_hash) is None:
        raise E2EError(f"xb_probe worldgen invalid hex fingerprint: {overworld_hash!r}")

    return WorldgenProbeResult(
        cases=cases,
        fingerprints=fingerprints,
        overworld_hash=overworld_hash,
        passed=passed_count,
        total=total_count,
    )


def verify_worldgen_determinism(
    run1: WorldgenProbeResult,
    run2: WorldgenProbeResult,
    seed: int = DEFAULT_SEED,
) -> None:
    """Assert two `xb_probe worldgen` runs for the same seed match bit-for-bit."""
    if run1.overworld_hash != run2.overworld_hash:
        raise E2EError(
            f"worldgen fingerprint mismatch across runs for seed={seed}: "
            f"run1={run1.overworld_hash} != run2={run2.overworld_hash}"
        )
    if run1.fingerprints != run2.fingerprints:
        raise E2EError(
            f"worldgen dimension fingerprints diverged across runs for seed={seed}: "
            f"run1={run1.fingerprints} != run2={run2.fingerprints}"
        )
    if run1.total != run2.total or run1.passed != run2.passed:
        raise E2EError(
            f"worldgen summary diverged across runs: "
            f"run1=({run1.passed}/{run1.total}) != run2=({run2.passed}/{run2.total})"
        )


def parse_s9_chunk_info(text: str) -> ChunkInfo:
    """Parse RCON `s9_chunk_info <cx> <cz>` key=value reply."""
    stripped = text.strip()
    if not stripped or RCON_ERROR_RE.match(stripped) is not None:
        raise E2EError(f"s9_chunk_info failed: {text!r}")

    kv = dict(KV_RE.findall(stripped))
    for req in ("surface_y", "biome", "fingerprint"):
        if req not in kv:
            raise E2EError(f"s9_chunk_info missing required field {req!r}: {text!r}")

    try:
        surface_y = int(kv["surface_y"])
    except ValueError as exc:
        raise E2EError(f"s9_chunk_info invalid surface_y={kv['surface_y']!r}: {text!r}") from exc
    if not (-64 <= surface_y <= 320):
        raise E2EError(f"s9_chunk_info surface_y={surface_y} out of overworld bounds [-64, 320]")

    biome = kv["biome"]
    if not biome:
        raise E2EError(f"s9_chunk_info empty biome: {text!r}")

    fingerprint = kv["fingerprint"].lower()
    if not fingerprint or HEX_RE.match(fingerprint) is None:
        raise E2EError(f"s9_chunk_info invalid hex fingerprint={kv['fingerprint']!r}: {text!r}")

    cx: Optional[int] = None
    cz: Optional[int] = None
    if "cx" in kv:
        try:
            cx = int(kv["cx"])
        except ValueError as exc:
            raise E2EError(f"s9_chunk_info invalid cx={kv['cx']!r}") from exc
    if "cz" in kv:
        try:
            cz = int(kv["cz"])
        except ValueError as exc:
            raise E2EError(f"s9_chunk_info invalid cz={kv['cz']!r}") from exc

    non_flat: Optional[bool] = None
    if "non_flat" in kv:
        val = kv["non_flat"].lower()
        if val not in ("true", "false"):
            raise E2EError(f"s9_chunk_info invalid non_flat={kv['non_flat']!r}")
        non_flat = val == "true"
        if not non_flat:
            raise E2EError(f"s9_chunk_info reported flat terrain (non_flat=false): {text!r}")

    return ChunkInfo(
        cx=cx,
        cz=cz,
        surface_y=surface_y,
        biome=biome,
        fingerprint=fingerprint,
        non_flat=non_flat,
        raw=stripped,
    )


def parse_setblock_output(text: str) -> str:
    """Validate RCON `setblock <x> <y> <z> <block>` output."""
    stripped = text.strip()
    if not stripped or RCON_ERROR_RE.match(stripped) is not None:
        raise E2EError(f"setblock failed: {text!r}")
    m = SETBLOCK_FMT_RE.search(stripped)
    if m is not None:
        return m.group(5) or f"state={m.group(4)}"
    if stripped.lower().startswith(("changed", "set ", "placed ")):
        return stripped
    raise E2EError(f"unexpected setblock output: {text!r}")


def parse_block_query_output(text: str) -> BlockQueryResult:
    """Parse RCON `s9_block <x> <y> <z>` or `s6_get <x> <y> <z>` output."""
    stripped = text.strip()
    if not stripped or RCON_ERROR_RE.match(stripped) is not None:
        raise E2EError(f"block query failed: {text!r}")

    m = BLOCK_FMT_RE.search(stripped)
    if m is not None:
        return BlockQueryResult(
            x=int(m.group(1)),
            y=int(m.group(2)),
            z=int(m.group(3)),
            block=m.group(5),
            state_id=int(m.group(4)),
            raw=stripped,
        )

    kv = dict(KV_RE.findall(stripped))
    if "block" in kv:
        def opt_int(key: str) -> Optional[int]:
            if key not in kv:
                return None
            try:
                return int(kv[key])
            except ValueError as exc:
                raise E2EError(f"block query invalid {key}={kv[key]!r}: {text!r}") from exc

        return BlockQueryResult(
            x=opt_int("x"),
            y=opt_int("y"),
            z=opt_int("z"),
            block=kv["block"],
            state_id=opt_int("state") if "state" in kv else opt_int("state_id"),
            raw=stripped,
        )

    if BLOCK_ID_RE.match(stripped) is not None:
        return BlockQueryResult(x=None, y=None, z=None, block=stripped, state_id=None, raw=stripped)

    raise E2EError(f"unexpected block query output: {text!r}")


def normalize_block_id(name: str) -> str:
    return name if ":" in name else f"minecraft:{name}"


def query_block_rcon(rcon: s2.RconClient, x: int, y: int, z: int) -> BlockQueryResult:
    """Query block via `s9_block <x> <y> <z>`, falling back to `s6_get <x> <y> <z>`."""
    out = rcon.exec(f"s9_block {x} {y} {z}")
    if UNKNOWN_CMD_RE.match(out) is not None:
        out = rcon.exec(f"s6_get {x} {y} {z}")
    return parse_block_query_output(out)


# ---------------------------------------------------------------------------
# Client Join & Exploration Helpers
# ---------------------------------------------------------------------------


def wait_terrain_join(
    client: s4.Stage4MCClient,
    min_chunks: int = MIN_INITIAL_CHUNKS,
    timeout: float = 15.0,
) -> None:
    """Pump client until Play join completes and at least `min_chunks` terrain chunks arrive."""
    def ready() -> bool:
        st = client.play
        return (
            st.login_data is not None
            and st.saw_difficulty
            and st.saw_abilities
            and st.saw_held_slot
            and st.saw_spawn_pos
            and st.saw_chunk_center
            and st.saw_game_event_13
            and st.saw_chunk_batch_start
            and st.saw_chunk_batch_finished
            and len(st.chunks) >= min_chunks
            and st.player_position is not None
        )

    client.pump_until(
        ready,
        f"{client.name} Play join with >= {min_chunks} generated terrain chunks",
        timeout=timeout,
    )
    if len(client.play.chunks) < min_chunks:
        raise E2EError(
            f"[{client.name}] expected >= {min_chunks} LevelChunkWithLight packets, "
            f"got {len(client.play.chunks)}"
        )


def walk_borders_and_probe_chat(
    client: s4.Stage4MCClient,
    border_count: int,
    move_y: float,
    pings_per_border: int,
    tag_prefix: str,
) -> tuple[list[float], int]:
    """Walk across `border_count` +X chunk borders while interleaving chat RTT probes.

    Returns `(latencies_ms, new_chunks_streamed)`.
    """
    initial_received = len(client.play.received_chunks_set)
    latencies_ms: list[float] = []

    for cx in range(1, border_count + 1):
        wx = cx * 16.0 + 0.5
        client.send_move_pos(wx, move_y, 0.5, on_ground=True)

        for ping_i in range(pings_per_border):
            tag = f"{tag_prefix}-{cx}-{ping_i}"
            t0 = time.monotonic()
            client.send_chat(tag)
            t1 = s4.wait_chat_exact_tag(client, tag, timeout=5.0)
            latencies_ms.append((t1 - t0) * 1000.0)

        prev_received = len(client.play.received_chunks_set)
        expected_center = (cx, 0)
        client.pump_until(
            lambda c=expected_center, prev=prev_received: (
                c in client.play.chunk_centers
                and len(client.play.received_chunks_set) > initial_received
                and (
                    (c[0] + 1, 0) in client.play.received_chunks_set
                    or (c[0] + DEFAULT_VIEW_DISTANCE, 0) in client.play.received_chunks_set
                    or len(client.play.received_chunks_set) > prev
                )
            ),
            f"{client.name} chunk streaming settle at border center {expected_center}",
            timeout=15.0,
        )

    new_chunks = len(client.play.received_chunks_set) - initial_received
    if new_chunks <= 0:
        raise E2EError(
            f"[{client.name}] expected new generated chunks while walking {border_count} borders, "
            f"got delta={new_chunks} (total={len(client.play.received_chunks_set)})"
        )
    return latencies_ms, new_chunks


# ---------------------------------------------------------------------------
# Artifact Resolution / Build
# ---------------------------------------------------------------------------


def resolve_binaries(
    build_dir: str,
    skip_build: bool,
    xbeichen_bin: Optional[str],
    probe_bin: Optional[str],
) -> tuple[str, str]:
    """Resolve or build `xbeichen` and `xb_probe` binaries."""
    os.makedirs(build_dir, exist_ok=True)
    server_path = os.path.abspath(xbeichen_bin) if xbeichen_bin else os.path.join(build_dir, "xbeichen")
    probe_path = os.path.abspath(probe_bin) if probe_bin else os.path.join(build_dir, "xb_probe")

    if not probe_bin:
        if skip_build:
            if not os.path.isfile(probe_path):
                raise E2EError(f"--skip-build requested but missing xb_probe: {probe_path}")
        else:
            s4.build_xb_probe(probe_path)
    elif not os.path.isfile(probe_path):
        raise E2EError(f"--probe-bin not found: {probe_path}")

    if not xbeichen_bin:
        if skip_build:
            if not os.path.isfile(server_path):
                raise E2EError(f"--skip-build requested but missing xbeichen: {server_path}")
        else:
            s2.build_xbeichen(server_path)
    elif not os.path.isfile(server_path):
        raise E2EError(f"--xbeichen-bin not found: {server_path}")

    return server_path, probe_path


# ---------------------------------------------------------------------------
# Suite 1 — Build & `xb_probe worldgen` Determinism & Dimension Matrix
# ---------------------------------------------------------------------------


def suite_1_worldgen_probe_determinism(
    probe_bin: str,
    seed: int,
    vanilla_data: Optional[str],
) -> WorldgenProbeResult:
    cmd = build_probe_worldgen_cmd(probe_bin, seed=seed, vanilla_data=vanilla_data)
    runs: list[WorldgenProbeResult] = []
    for attempt in (1, 2):
        res = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=False)
        if res.returncode != 0:
            raise E2EError(
                f"xb_probe worldgen run {attempt} failed (rc={res.returncode}):\n"
                f"stdout:\n{res.stdout}\nstderr:\n{res.stderr}"
            )
        runs.append(parse_worldgen_probe_output(res.stdout, expected_seed=seed))

    verify_worldgen_determinism(runs[0], runs[1], seed=seed)
    print(
        f"PASS [Suite 1] xb_probe worldgen matrix ({runs[0].passed}/{runs[0].total} cases) "
        f"& 2-run bit-exact determinism (seed={seed}, overworld_hash={runs[0].overworld_hash})"
    )
    return runs[0]


# ---------------------------------------------------------------------------
# Suite 2 — Live `--generator vanilla` Exploration Latency & Anvil Persistence
# ---------------------------------------------------------------------------


def suite_2_exploration_and_persistence(
    server_bin: str,
    seed: int,
    vanilla_data: Optional[str],
    probe_result: Optional[WorldgenProbeResult] = None,
) -> None:
    with tempfile.TemporaryDirectory(prefix="xb_s9_world_") as tmp:
        work_dir = os.path.join(tmp, "work")
        world_dir = os.path.join(tmp, "world")
        os.makedirs(work_dir, exist_ok=True)
        os.makedirs(world_dir, exist_ok=True)

        # ---- Phase A: join, inspect terrain, walk 6 borders w/ RTT probes, edit & save ----
        mp, port, rcon_port, _ = start_xbeichen_s9(
            server_bin,
            work_dir,
            world_dir,
            generator=DEFAULT_GENERATOR,
            seed=seed,
            port=0,
            rcon_port=0,
            rcon_password=DEFAULT_RCON_PASSWORD,
            forwarding="none",
            vanilla_data=vanilla_data,
            view_distance=DEFAULT_VIEW_DISTANCE,
            compression=256,
            accept_eula=True,
        )
        explorer: Optional[s4.Stage4MCClient] = None
        rcon: Optional[s2.RconClient] = None
        try:
            explorer = s4.Stage4MCClient("127.0.0.1", port, "Explorer", timeout=10.0)
            explorer.complete_login(forwarding_secret=None, timeout=10.0)
            explorer.complete_configuration(echo_known_packs=True, timeout=15.0)
            wait_terrain_join(explorer, min_chunks=MIN_INITIAL_CHUNKS, timeout=20.0)
            initial_chunks = len(explorer.play.chunks)

            rcon = s4.connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)
            info_origin = parse_s9_chunk_info(rcon.exec("s9_chunk_info 0 0"))
            cave_biomes = {
                "minecraft:lush_caves",
                "minecraft:dripstone_caves",
                "minecraft:deep_dark",
            }
            if info_origin.biome in cave_biomes:
                raise E2EError(
                    f"origin surface (0,0) unexpectedly resolved to cave biome: {info_origin.biome!r}"
                )
            # When --vanilla-data is provided, the live server runs exact Vanilla 26.4.1
            # VanillaWorldGenerator whereas xb_probe runs pure WorldGenerator.new without
            # loading vanilla-data noise JSONs. Compare against xb_probe only in fallback mode.
            if (
                vanilla_data is None
                and probe_result is not None
                and info_origin.fingerprint != probe_result.overworld_hash
            ):
                raise E2EError(
                    f"origin fingerprint mismatch between server and xb_probe: "
                    f"server={info_origin.fingerprint} != probe={probe_result.overworld_hash}"
                )

            spawn_pos = explorer.play.player_position
            move_y = float(spawn_pos["y"]) if spawn_pos is not None else float(info_origin.surface_y + 1)

            latencies_ms, new_chunks = walk_borders_and_probe_chat(
                explorer,
                border_count=EXPLORATION_BORDER_COUNT,
                move_y=move_y,
                pings_per_border=3,
                tag_prefix="s9ping",
            )
            p50, p95, p99 = s4.compute_percentiles(latencies_ms)
            print(
                f"  [latency] vanilla exploration chat RTT (n={len(latencies_ms)}): "
                f"p50={p50:.1f}ms p95={p95:.1f}ms p99={p99:.1f}ms "
                f"(budget<{EXPLORATION_LATENCY_P99_BUDGET_MS:.0f}ms)"
            )
            if p99 >= EXPLORATION_LATENCY_P99_BUDGET_MS:
                raise E2EError(
                    f"exploration chat interaction p99 latency {p99:.1f}ms exceeded budget "
                    f"{EXPLORATION_LATENCY_P99_BUDGET_MS:.0f}ms"
                )

            # Edit a block, save-all, and stop cleanly
            ex, ey, ez = EDIT_POS
            parse_setblock_output(rcon.exec(f"setblock {ex} {ey} {ez} {EDIT_BLOCK}"))
            saved_dirty = s4.parse_save_all_output(rcon.exec("save-all"))
            if saved_dirty <= 0:
                raise E2EError(f"expected save-all to flush > 0 dirty chunks, got {saved_dirty}")

            explorer.close()
            explorer = None
            s4.wait_for_clean_stop(mp, rcon)
            rcon = None
        finally:
            if rcon is not None:
                rcon.close()
            if explorer is not None:
                explorer.close()
            mp.stop()

        # ---- Phase B: cold restart against same --world-dir --generator vanilla --seed ----
        mp2, port2, rcon_port2, _ = start_xbeichen_s9(
            server_bin,
            work_dir,
            world_dir,
            generator=DEFAULT_GENERATOR,
            seed=seed,
            port=0,
            rcon_port=0,
            rcon_password=DEFAULT_RCON_PASSWORD,
            forwarding="none",
            vanilla_data=vanilla_data,
            view_distance=DEFAULT_VIEW_DISTANCE,
            compression=256,
            accept_eula=True,
        )
        explorer2: Optional[s4.Stage4MCClient] = None
        rcon2: Optional[s2.RconClient] = None
        try:
            explorer2 = s4.Stage4MCClient("127.0.0.1", port2, "Explorer", timeout=10.0)
            explorer2.complete_login(forwarding_secret=None, timeout=10.0)
            explorer2.complete_configuration(echo_known_packs=True, timeout=15.0)
            wait_terrain_join(explorer2, min_chunks=MIN_INITIAL_CHUNKS, timeout=20.0)

            rcon2 = s4.connect_rcon(rcon_port2, DEFAULT_RCON_PASSWORD)
            got = query_block_rcon(rcon2, *EDIT_POS)
            if normalize_block_id(got.block) != normalize_block_id(EDIT_BLOCK):
                raise E2EError(
                    f"cold-restart persistence mismatch at {EDIT_POS}: "
                    f"got {got.block!r} (raw={got.raw!r}), expected {EDIT_BLOCK!r}"
                )

            explorer2.close()
            explorer2 = None
            s4.wait_for_clean_stop(mp2, rcon2)
            rcon2 = None
        finally:
            if rcon2 is not None:
                rcon2.close()
            if explorer2 is not None:
                explorer2.close()
            mp2.stop()

        # ---- Phase C: second fresh empty world dir confirms Vanilla 26.4.1 generation determinism ----
        work_dir_det = os.path.join(tmp, "work_det")
        world_dir_det = os.path.join(tmp, "world_det")
        os.makedirs(work_dir_det, exist_ok=True)
        os.makedirs(world_dir_det, exist_ok=True)
        mp3, _port3, rcon_port3, _ = start_xbeichen_s9(
            server_bin,
            work_dir_det,
            world_dir_det,
            generator=DEFAULT_GENERATOR,
            seed=seed,
            port=0,
            rcon_port=0,
            rcon_password=DEFAULT_RCON_PASSWORD,
            forwarding="none",
            vanilla_data=vanilla_data,
            view_distance=DEFAULT_VIEW_DISTANCE,
            compression=256,
            accept_eula=True,
        )
        rcon3: Optional[s2.RconClient] = None
        try:
            rcon3 = s4.connect_rcon(rcon_port3, DEFAULT_RCON_PASSWORD)
            info_origin_det = parse_s9_chunk_info(rcon3.exec("s9_chunk_info 0 0"))
            if (
                info_origin_det.fingerprint != info_origin.fingerprint
                or info_origin_det.surface_y != info_origin.surface_y
                or info_origin_det.biome != info_origin.biome
            ):
                raise E2EError(
                    f"fresh-world Vanilla 26.4.1 determinism mismatch at (0,0): "
                    f"run1=(y={info_origin.surface_y}, biome={info_origin.biome}, fp={info_origin.fingerprint}) != "
                    f"run2=(y={info_origin_det.surface_y}, biome={info_origin_det.biome}, fp={info_origin_det.fingerprint})"
                )
            s4.wait_for_clean_stop(mp3, rcon3)
            rcon3 = None
        finally:
            if rcon3 is not None:
                rcon3.close()
            mp3.stop()

    print(
        f"PASS [Suite 2] Live vanilla worldgen exploration, determinism & persistence "
        f"(seed={seed}, init_chunks={initial_chunks}, new_chunks={new_chunks}, "
        f"origin_y={info_origin.surface_y}, biome={info_origin.biome}, "
        f"fp={info_origin.fingerprint}, p50={p50:.1f}ms p99={p99:.1f}ms, "
        f"saved={saved_dirty}, persisted={got.block})"
    )


# ---------------------------------------------------------------------------
# Suite 3 — Optional Live `beichenmc-proxy` -> `xbeichen --generator vanilla`
# ---------------------------------------------------------------------------


def suite_3_proxy_vanilla_worldgen(
    server_bin: str,
    proxy_bin: str,
    seed: int,
    vanilla_data: Optional[str],
) -> None:
    if not os.path.isfile(proxy_bin):
        raise E2EError(f"proxy binary not found: {proxy_bin}")
    proxy_port = s2.pick_free_loopback_port()

    with tempfile.TemporaryDirectory(prefix="xb_s9_proxy_") as tmp:
        be_work = os.path.join(tmp, "backend")
        be_world = os.path.join(tmp, "world")
        px_dir = os.path.join(tmp, "proxy")
        os.makedirs(be_work, exist_ok=True)
        os.makedirs(be_world, exist_ok=True)
        os.makedirs(px_dir, exist_ok=True)

        be_mp, be_port, rcon_port, _ = start_xbeichen_s9(
            server_bin,
            be_work,
            be_world,
            generator=DEFAULT_GENERATOR,
            seed=seed,
            port=0,
            rcon_port=0,
            rcon_password=DEFAULT_RCON_PASSWORD,
            forwarding="modern",
            velocity_secret=DEFAULT_PROXY_SECRET,
            vanilla_data=vanilla_data,
            view_distance=DEFAULT_VIEW_DISTANCE,
            compression=256,
            accept_eula=True,
        )
        px_mp: Optional[s2.ManagedProcess] = None
        client: Optional[s4.Stage4MCClient] = None
        rcon: Optional[s2.RconClient] = None
        try:
            secret_file = os.path.join(px_dir, "forwarding.secret")
            with open(secret_file, "w", encoding="utf-8") as fh:
                fh.write(DEFAULT_PROXY_SECRET)
            os.chmod(secret_file, 0o600)

            cfg_file = os.path.join(px_dir, "velocity.toml")
            with open(cfg_file, "w", encoding="utf-8") as fh:
                fh.write(s2.build_proxy_toml(proxy_port, be_port, secret_file))

            px_cmd = [proxy_bin, "--config", cfg_file, "--accept-eula"]
            if vanilla_data:
                px_cmd.extend(["--data-dir", vanilla_data])
            env = os.environ.copy()
            env["BEICHEN_DISABLE_UPDATE_CHECK"] = "1"
            px_mp = s2.ManagedProcess(
                px_cmd,
                cwd=px_dir,
                env=env,
                ready_regex=s2.PROXY_READY_RE,
                label="beichenmc-proxy",
            )
            px_mp.wait_ready(timeout=20.0)

            client = s4.Stage4MCClient("127.0.0.1", proxy_port, "ProxyExplorer", timeout=10.0)
            client.complete_login(forwarding_secret=None, timeout=10.0)
            client.complete_configuration(echo_known_packs=True, timeout=15.0)
            wait_terrain_join(client, min_chunks=MIN_INITIAL_CHUNKS, timeout=20.0)
            init_chunks = len(client.play.chunks)

            spawn_pos = client.play.player_position
            move_y = float(spawn_pos["y"]) if spawn_pos is not None else 80.0

            latencies_ms, new_chunks = walk_borders_and_probe_chat(
                client,
                border_count=PROXY_BORDER_COUNT,
                move_y=move_y,
                pings_per_border=2,
                tag_prefix="s9proxy",
            )
            p50, _p95, p99 = s4.compute_percentiles(latencies_ms)
            if p99 >= PROXY_LATENCY_P99_BUDGET_MS:
                raise E2EError(
                    f"proxy chat RTT p99 latency {p99:.1f}ms exceeded budget "
                    f"{PROXY_LATENCY_P99_BUDGET_MS:.0f}ms"
                )

            # Clean client disconnect followed by clean backend stop
            client.close()
            client = None

            rcon = s4.connect_rcon(rcon_port, DEFAULT_RCON_PASSWORD)
            s4.wait_for_clean_stop(be_mp, rcon)
            rcon = None
            px_mp.stop()
            px_mp = None
        finally:
            if rcon is not None:
                rcon.close()
            if client is not None:
                client.close()
            if px_mp is not None:
                px_mp.stop()
            be_mp.stop()

    print(
        f"PASS [Suite 3] Live beichenmc-proxy -> xbeichen vanilla worldgen "
        f"(seed={seed}, init_chunks={init_chunks}, new_chunks={new_chunks}, "
        f"chat p50={p50:.1f}ms p99={p99:.1f}ms)"
    )


# ---------------------------------------------------------------------------
# Offline Self-Test (zero server / probe binary required)
# ---------------------------------------------------------------------------


def _sample_worldgen_stdout(seed: int = DEFAULT_SEED, fp_hash: str = "a1b2c3d4e5f60718") -> str:
    lines = [f"worldgen_case name={name} pass=true ms=1.2" for name in REQUIRED_WORLDGEN_CASES]
    lines.append(f"worldgen_fingerprint dim=overworld seed={seed} hash={fp_hash}")
    lines.append(f"worldgen_summary passed={len(REQUIRED_WORLDGEN_CASES)} total={len(REQUIRED_WORLDGEN_CASES)}")
    return "\n".join(lines) + "\n"


def _expect_e2e_error(label: str, fn: Any) -> None:
    try:
        fn()
    except E2EError:
        return
    raise E2EError(f"self-test expected E2EError for: {label}")


def run_self_test() -> None:
    # 1. CLI argument parsing
    parsed = parse_args(
        [
            "--skip-build",
            "--vanilla-data",
            "/vd",
            "--proxy-bin",
            "/px",
            "--xbeichen-bin",
            "/xb",
            "--probe-bin",
            "/pb",
            "--seed",
            "999",
            "--build-dir",
            "/bd",
            "--keep-tmp",
        ]
    )
    assert parsed.skip_build is True
    assert parsed.vanilla_data == "/vd"
    assert parsed.proxy_bin == "/px"
    assert parsed.xbeichen_bin == "/xb"
    assert parsed.probe_bin == "/pb"
    assert parsed.seed == 999
    assert parsed.build_dir == "/bd"
    assert parsed.keep_tmp is True
    assert parsed.self_test is False

    # 2. CLI command builders
    probe_cmd = build_probe_worldgen_cmd("/pb", seed=424242, vanilla_data="/vd")
    assert probe_cmd == ["/pb", "worldgen", "--seed", "424242", "--vanilla-data", "/vd"]
    probe_cmd_no_vd = build_probe_worldgen_cmd("/pb", seed=424242, vanilla_data=None)
    assert probe_cmd_no_vd == ["/pb", "worldgen", "--seed", "424242"]

    srv_cmd = build_xbeichen_s9_cmd(
        "/xb",
        "/tmp/work",
        "/tmp/world",
        generator="vanilla",
        seed=424242,
        rcon_port=0,
        rcon_password="xbtest",
        vanilla_data="/vd",
    )
    assert "--world-dir" in srv_cmd and "/tmp/world" in srv_cmd
    assert "--generator" in srv_cmd and "vanilla" in srv_cmd
    assert "--seed" in srv_cmd and "424242" in srv_cmd
    assert "--vanilla-data" in srv_cmd and "/vd" in srv_cmd
    assert "--rcon-password" in srv_cmd and "xbtest" in srv_cmd
    assert "--accept-eula" in srv_cmd

    # 3. `xb_probe worldgen` parser + determinism comparator
    out_a = _sample_worldgen_stdout(424242, "deadbeefcafebabe")
    out_b = _sample_worldgen_stdout(424242, "DEADBEEFCAFEBABE")
    out_diff = _sample_worldgen_stdout(424242, "0123456789abcdef")

    res_a = parse_worldgen_probe_output(out_a, expected_seed=424242)
    res_b = parse_worldgen_probe_output(out_b, expected_seed=424242)
    res_diff = parse_worldgen_probe_output(out_diff, expected_seed=424242)
    assert res_a.passed == 6 and res_a.total == 6
    assert res_a.overworld_hash == "deadbeefcafebabe"
    verify_worldgen_determinism(res_a, res_b, seed=424242)
    _expect_e2e_error(
        "mismatched worldgen fingerprint",
        lambda: verify_worldgen_determinism(res_a, res_diff, seed=424242),
    )

    # Negative worldgen output cases
    _expect_e2e_error(
        "missing summary",
        lambda: parse_worldgen_probe_output(
            "worldgen_case name=noise_improved_perlin_blended pass=true\n"
        ),
    )
    _expect_e2e_error(
        "passed < 6",
        lambda: parse_worldgen_probe_output(
            out_a.replace("passed=6 total=6", "passed=5 total=5")
        ),
    )
    _expect_e2e_error(
        "passed != total",
        lambda: parse_worldgen_probe_output(
            out_a.replace("passed=6 total=6", "passed=5 total=6")
        ),
    )
    _expect_e2e_error(
        "required case false",
        lambda: parse_worldgen_probe_output(
            out_a.replace("name=nether_ceiling_lava pass=true", "name=nether_ceiling_lava pass=false")
        ),
    )
    _expect_e2e_error(
        "missing required case name",
        lambda: parse_worldgen_probe_output(
            out_a.replace("name=end_islands_pillars", "name=other_case")
        ),
    )
    _expect_e2e_error(
        "missing fingerprint",
        lambda: parse_worldgen_probe_output(
            "\n".join(ln for ln in out_a.splitlines() if not ln.startswith("worldgen_fingerprint"))
        ),
    )
    _expect_e2e_error(
        "non-hex fingerprint",
        lambda: parse_worldgen_probe_output(
            out_a.replace("hash=deadbeefcafebabe", "hash=not-hex!!")
        ),
    )

    # 4. RCON `s9_chunk_info` parser
    ci = parse_s9_chunk_info(
        "s9_chunk_info cx=0 cz=0 surface_y=72 biome=minecraft:plains fingerprint=0a1b2c3d non_flat=true"
    )
    assert ci.cx == 0 and ci.cz == 0 and ci.surface_y == 72
    assert ci.biome == "minecraft:plains" and ci.fingerprint == "0a1b2c3d" and ci.non_flat is True
    ci_min = parse_s9_chunk_info("surface_y=64 biome=minecraft:forest fingerprint=ffff")
    assert ci_min.surface_y == 64 and ci_min.non_flat is None
    _expect_e2e_error(
        "s9_chunk_info missing biome",
        lambda: parse_s9_chunk_info("surface_y=64 fingerprint=ffff"),
    )
    _expect_e2e_error(
        "s9_chunk_info flat flag",
        lambda: parse_s9_chunk_info("surface_y=64 biome=minecraft:plains fingerprint=abcd non_flat=false"),
    )
    _expect_e2e_error(
        "s9_chunk_info bad y",
        lambda: parse_s9_chunk_info("surface_y=999 biome=minecraft:plains fingerprint=abcd"),
    )

    # 5. RCON `setblock` & `s9_block`/`s6_get` parsers
    assert parse_setblock_output("Set (0,80,0) -> state=1655 minecraft:obsidian") == "minecraft:obsidian"
    assert parse_setblock_output("Set (0,80,0) -> state=1655") == "state=1655"
    assert "Changed" in parse_setblock_output("Changed the block at 0, 80, 0")
    _expect_e2e_error("setblock error", lambda: parse_setblock_output("Error: unknown block"))

    bq1 = parse_block_query_output("Block (0,80,0) = state=1655 minecraft:obsidian")
    assert bq1.x == 0 and bq1.y == 80 and bq1.z == 0 and bq1.block == "minecraft:obsidian" and bq1.state_id == 1655
    bq2 = parse_block_query_output("s9_block x=0 y=80 z=0 block=minecraft:obsidian state=1655")
    assert bq2.block == "minecraft:obsidian" and bq2.state_id == 1655
    bq3 = parse_block_query_output("minecraft:obsidian")
    assert bq3.block == "minecraft:obsidian"
    assert normalize_block_id("obsidian") == "minecraft:obsidian"
    _expect_e2e_error("block query unknown", lambda: parse_block_query_output("Unknown command: s9_block"))

    # 6. In-memory check of wait_terrain_join accepting >= 9 chunks
    client = s4.Stage4MCClient.__new__(s4.Stage4MCClient)
    client.name = "SelfTest"
    client.play = s4.Stage4PlayState()
    client.play.login_data = {"player_id": 1}
    client.play.saw_difficulty = True
    client.play.saw_abilities = True
    client.play.saw_held_slot = True
    client.play.saw_spawn_pos = True
    client.play.saw_chunk_center = True
    client.play.saw_game_event_13 = True
    client.play.saw_chunk_batch_start = True
    client.play.saw_chunk_batch_finished = True
    client.play.player_position = {"x": 0.5, "y": 73.0, "z": 0.5}
    for cx in (-1, 0, 1):
        for cz in (-1, 0, 1):
            client.handle_play_packet(s4.PLAY_CB_LEVEL_CHUNK_WITH_LIGHT, s2._encode_chunk_fixture(cx, cz))
    wait_terrain_join(client, min_chunks=MIN_INITIAL_CHUNKS, timeout=1.0)
    assert len(client.play.chunks) == 9

    print(
        "PASS --self-test: CLI builders, worldgen_case/fingerprint/summary & determinism, "
        "s9_chunk_info, setblock, s9_block/s6_get parsers, and wait_terrain_join"
    )


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description="XBeichen Stage 9 Vanilla Worldgen, Determinism, Exploration Latency & Persistence E2E suite"
    )
    ap.add_argument("--self-test", action="store_true", help="run offline parser & CLI builder self-tests")
    ap.add_argument(
        "--skip-build",
        action="store_true",
        help="reuse pre-built xb_probe & xbeichen in --build-dir (or repo build/)",
    )
    ap.add_argument("--vanilla-data", default=None, help="optional path to vanilla-data/")
    ap.add_argument("--proxy-bin", default=None, help="optional path to beichenmc-proxy binary")
    ap.add_argument("--xbeichen-bin", default=None, help="optional path to pre-built xbeichen binary")
    ap.add_argument("--probe-bin", default=None, help="optional path to pre-built xb_probe binary")
    ap.add_argument("--seed", type=int, default=DEFAULT_SEED, help=f"worldgen seed (default: {DEFAULT_SEED})")
    ap.add_argument("--build-dir", default=None, help="directory for built xb_probe and xbeichen binaries")
    ap.add_argument("--keep-tmp", action="store_true", help="keep temp build directory")
    return ap.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        run_self_test()
        return 0

    vanilla_data = args.vanilla_data
    if vanilla_data is None and os.path.isdir(s2.DEFAULT_VANILLA_DATA):
        vanilla_data = s2.DEFAULT_VANILLA_DATA

    tmp_obj: Optional[tempfile.TemporaryDirectory[str]] = None
    try:
        if args.build_dir:
            build_dir = os.path.abspath(args.build_dir)
        elif args.skip_build:
            build_dir = os.path.join(REPO_ROOT, "build")
        elif args.keep_tmp:
            build_dir = tempfile.mkdtemp(prefix="xb_s9_build_")
            print(f"[tmp] keeping build artifacts in {build_dir}")
        else:
            tmp_obj = tempfile.TemporaryDirectory(prefix="xb_s9_build_")
            build_dir = tmp_obj.name

        server_bin, probe_bin = resolve_binaries(
            build_dir=build_dir,
            skip_build=args.skip_build,
            xbeichen_bin=args.xbeichen_bin,
            probe_bin=args.probe_bin,
        )
        probe_res = suite_1_worldgen_probe_determinism(probe_bin, seed=args.seed, vanilla_data=vanilla_data)
        verify_worldgen_cli_profiles(server_bin, vanilla_data=vanilla_data)
        suite_2_exploration_and_persistence(
            server_bin,
            seed=args.seed,
            vanilla_data=vanilla_data,
            probe_result=probe_res,
        )
        if args.proxy_bin:
            suite_3_proxy_vanilla_worldgen(server_bin, args.proxy_bin, seed=args.seed, vanilla_data=vanilla_data)
        else:
            print("SKIP [Suite 3] --proxy-bin not provided")
    finally:
        if tmp_obj is not None:
            tmp_obj.cleanup()
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except E2EError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        raise SystemExit(1)
