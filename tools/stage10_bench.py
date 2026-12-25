#!/usr/bin/env python3
"""Stage 10 independent 3-way benchmark harness for XBeichen (MC 26.4 / protocol 778).

Compares three servers sequentially on the same hardware with the same seed,
player count, view distance, and MC 26.4 (protocol 778) client workload:
  1. Vanilla Minecraft 26.4.1 (`server-26.4.1.jar` under JDK 25)
  2. Rust `beichenmc` v0.5.8 (`beichenmc-v0.5.8-linux-x86_64-v3`)
  3. Pure-Blood `xbeichen` (`blood build --release --export-rt xbeichen.main`)

Strict clean-room & honesty rules:
  - Stdlib-only Python (reuses `tools/stage2_e2e.py` wire codecs without modifying it).
  - Never fabricates numbers or hardcodes expected speedups; missing binaries,
    unsupported flags, or unavailable telemetry render as `N/A (<reason>)`.
  - All server working directories, `eula.txt` files, configs, and temporary worlds
    live exclusively inside `tempfile.TemporaryDirectory(prefix="xb-bench-")`.
  - Sequential isolated runs so CPU and RAM never contend across engines.

Use `--self-test` to verify all config generators, parsers, percentile math, and
Markdown report rendering offline with no server binaries required.
"""

from __future__ import annotations

import argparse
import datetime
import json
import math
import os
import platform
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from dataclasses import asdict, dataclass, field
from typing import Any, Callable, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage2_e2e as s2  # noqa: E402

REPO_ROOT = s2.REPO_ROOT

# ---------------------------------------------------------------------------
# Constants
# ---------------------------------------------------------------------------

DEFAULT_SEED = 424242
DEFAULT_PLAYERS = 4
DEFAULT_VIEW_DISTANCE = 2
DEFAULT_SIMULATION_DISTANCE = 2
DEFAULT_COMPRESSION = 256
DEFAULT_MAX_PLAYERS = 20
DEFAULT_BORDER_CROSSINGS = 4
DEFAULT_PROBES_PER_BORDER = 3
DEFAULT_RCON_PASSWORD = "xb_bench_rcon"
DEFAULT_VANILLA_HEAP_MB = 2048

READY_VANILLA_RE = re.compile(r'Done \(([0-9.]+)s\)!\s+For help, type "help"')
READY_BEICHEN_RE = re.compile(
    r"(?:Done \(([0-9.]+)s\)!|listening on\s+\S+:\d+|game listener listening|server listening)",
    re.IGNORECASE,
)

# MC 26.4 clientbound packet IDs used for tolerant chat & streaming accounting.
PLAY_CB_DISGUISED_CHAT = 34
PLAY_CB_PLAYER_CHAT = 67
PLAY_SB_CLIENT_TICK_END = 13

TICK_AVG_RE = re.compile(
    r"Average\s+(?:tick\s+time|time\s+per\s+tick):\s*([-+]?\d+(?:\.\d+)?)\s*ms",
    re.IGNORECASE,
)
TICK_PCTS_RE = re.compile(
    r"P50:\s*([-+]?\d+(?:\.\d+)?)\s*ms.*?P95:\s*([-+]?\d+(?:\.\d+)?)\s*ms.*?P99:\s*([-+]?\d+(?:\.\d+)?)\s*ms",
    re.IGNORECASE | re.DOTALL,
)
TPS_NUM_RE = re.compile(
    r"\bTPS(?:\s+from\s+last\s+[^:]+)?[:=\s]+([-+]?\d+(?:\.\d+)?)",
    re.IGNORECASE,
)
MSPT_NUM_RE = re.compile(
    r"(?:\b(?:MSPT|avg(?:\s+tick)?)[:=\s]+([-+]?\d+(?:\.\d+)?)\s*(?:ms)?|([-+]?\d+(?:\.\d+)?)\s*MSPT\b)",
    re.IGNORECASE,
)
MS_INLINE_RE = re.compile(r"([-+]?\d+(?:\.\d+)?)\s*ms\b", re.IGNORECASE)
PERF_500_MOBS_RE = re.compile(
    r"^perf_500_mobs\s+mspt=([-+]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][-+]?\d+)?)\s+mobs=(\d+)(?:\s+(.*))?$",
    re.IGNORECASE,
)
PROC_KB_RE = re.compile(r"^(VmRSS|VmHWM):\s*(\d+)\s*kB\s*$")
MEMINFO_TOTAL_RE = re.compile(r"^MemTotal:\s*(\d+)\s*kB\s*$")
XBEICHEN_BUILD_FALLBACK_FLAGS = ("--seed", "--generator")


# ---------------------------------------------------------------------------
# Data Models
# ---------------------------------------------------------------------------


@dataclass
class HardwareInfo:
    cpu_model: str = "N/A"
    cpu_cores: int = 0
    ram_total_gib: Optional[float] = None
    kernel: str = "N/A"
    os_name: str = "N/A"
    blood_version: str = "N/A"
    jdk_version: str = "N/A"
    rustc_version: str = "N/A"
    beichenmc_version: str = "N/A"


@dataclass
class PercentileStats:
    count: int
    min_ms: float
    p50_ms: float
    p95_ms: float
    p99_ms: float
    max_ms: float
    mean_ms: float


@dataclass
class EngineResult:
    engine_id: str
    display_name: str
    status: str  # "ok" | "skipped" | "error"
    reason: str = ""
    binary_path: str = ""
    binary_size_label: str = "Binary"
    binary_size_mib: Optional[float] = None
    protocol_version: Optional[int] = None
    version_name: str = ""
    boot_ms: Optional[float] = None
    idle_rss_mib: Optional[float] = None
    idle_hwm_mib: Optional[float] = None
    active_rss_mib: Optional[float] = None
    active_hwm_mib: Optional[float] = None
    players_connected: int = 0
    chunks_delivered_total: int = 0
    chunks_delivered_strict: int = 0
    chunks_delivered_per_player_avg: Optional[float] = None
    chunk_centers_seen: int = 0
    forgotten_chunks_seen: int = 0
    rtt_probe_method: str = "N/A"
    rtt_stats: Optional[PercentileStats] = None
    server_tps: Optional[float] = None
    server_mspt: Optional[float] = None
    server_mspt_p95: Optional[float] = None
    server_mspt_p99: Optional[float] = None
    server_tick_raw: str = ""
    notes: list[str] = field(default_factory=list)


@dataclass
class DevLoopResult:
    blood_check_ms: Optional[float] = None
    blood_check_note: str = "N/A"
    blood_test_combat_ms: Optional[float] = None
    blood_test_combat_note: str = "N/A"
    rust_check_ms: Optional[float] = None
    rust_check_note: str = "N/A"
    rust_test_ms: Optional[float] = None
    rust_test_note: str = "N/A"


@dataclass
class PluginOverheadResult:
    xb_plugins_test_ms: Optional[float] = None
    xb_plugins_test_note: str = "N/A"
    stage8_500_mobs_mspt: Optional[float] = None
    stage8_500_mobs_count: Optional[int] = None
    stage8_note: str = "N/A"
    xbeichen_build_ms: Optional[float] = None
    xbeichen_build_note: str = "N/A"


@dataclass
class BenchmarkReport:
    timestamp_utc: str
    seed: int
    players: int
    view_distance: int
    simulation_distance: int
    border_crossings: int
    probes_per_border: int
    hardware: HardwareInfo
    engines: list[EngineResult]
    dev_loop: DevLoopResult
    plugin_overhead: PluginOverheadResult


# ---------------------------------------------------------------------------
# Pure Helpers: Stats & Parsers
# ---------------------------------------------------------------------------


def compute_percentiles(samples_ms: list[float]) -> PercentileStats:
    """Compute nearest-rank p50/p95/p99, min, max, and mean in milliseconds."""
    if not samples_ms:
        raise ValueError("cannot compute percentiles over empty samples")
    ordered = sorted(samples_ms)
    n = len(ordered)

    def pick(pct: float) -> float:
        rank = max(1, min(n, int(math.ceil((pct / 100.0) * n))))
        return ordered[rank - 1]

    return PercentileStats(
        count=n,
        min_ms=ordered[0],
        p50_ms=pick(50.0),
        p95_ms=pick(95.0),
        p99_ms=pick(99.0),
        max_ms=ordered[-1],
        mean_ms=sum(ordered) / n,
    )


def parse_proc_status_memory_mib(text: str) -> tuple[Optional[float], Optional[float]]:
    """Parse VmRSS and VmHWM from Linux /proc/<pid>/status text into MiB."""
    rss_kb: Optional[int] = None
    hwm_kb: Optional[int] = None
    for line in text.splitlines():
        m = PROC_KB_RE.match(line.strip())
        if m is None:
            continue
        if m.group(1) == "VmRSS":
            rss_kb = int(m.group(2))
        elif m.group(1) == "VmHWM":
            hwm_kb = int(m.group(2))
    rss_mib = (rss_kb / 1024.0) if rss_kb is not None else None
    hwm_mib = (hwm_kb / 1024.0) if hwm_kb is not None else None
    return rss_mib, hwm_mib


def read_proc_memory_mib(pid: int) -> tuple[Optional[float], Optional[float]]:
    try:
        with open(f"/proc/{pid}/status", "r", encoding="utf-8") as fh:
            return parse_proc_status_memory_mib(fh.read())
    except OSError:
        return None, None


def file_size_mib(path: str) -> Optional[float]:
    try:
        return os.path.getsize(path) / (1024.0 * 1024.0)
    except OSError:
        return None


def parse_tick_query_output(text: str) -> dict[str, Optional[float]]:
    """Parse Vanilla `/tick query` or compatible MSPT/TPS output."""
    out: dict[str, Optional[float]] = {
        "tps": None,
        "mspt": None,
        "mspt_p50": None,
        "mspt_p95": None,
        "mspt_p99": None,
    }
    m_avg = TICK_AVG_RE.search(text)
    if m_avg:
        out["mspt"] = float(m_avg.group(1))
    m_pct = TICK_PCTS_RE.search(text)
    if m_pct:
        out["mspt_p50"] = float(m_pct.group(1))
        out["mspt_p95"] = float(m_pct.group(2))
        out["mspt_p99"] = float(m_pct.group(3))
    m_tps = TPS_NUM_RE.search(text)
    if m_tps:
        out["tps"] = float(m_tps.group(1))
    if out["mspt"] is None:
        m_mspt = MSPT_NUM_RE.search(text)
        if m_mspt:
            val = m_mspt.group(1) or m_mspt.group(2)
            if val is not None:
                out["mspt"] = float(val)
    if out["tps"] is None and out["mspt"] is not None and out["mspt"] >= 0.0:
        out["tps"] = min(20.0, 1000.0 / out["mspt"]) if out["mspt"] > 0.0 else 20.0
    if out["mspt"] is None:
        m_any = MS_INLINE_RE.search(text)
        if m_any and ("tick" in text.lower() or "mspt" in text.lower()):
            out["mspt"] = float(m_any.group(1))
    return out


def parse_stage8_perf_line(stdout: str) -> tuple[Optional[float], Optional[int]]:
    """Extract `(mspt, mobs)` from `xb_probe stage8` output if present."""
    for raw in stdout.splitlines():
        m = PERF_500_MOBS_RE.match(raw.strip())
        if m:
            mspt = float(m.group(1))
            mobs = int(m.group(2))
            if math.isfinite(mspt) and mspt >= 0.0:
                return mspt, mobs
    return None, None


def strip_mc_formatting(text: str) -> str:
    return re.sub(r"§[0-9a-fklmnorx]", "", text, flags=re.IGNORECASE)


# ---------------------------------------------------------------------------
# Config & CLI Generators (clean-room, zero moved keys in beichenmc TOML)
# ---------------------------------------------------------------------------


def _render_common_server_properties(
    *,
    port: int,
    rcon_port: int,
    rcon_password: str,
    seed: int,
    max_players: int,
    view_distance: int,
    simulation_distance: int,
    compression: int,
    level_type: str = "minecraft\\:normal",
) -> str:
    lines = [
        "# Generated by XBeichen stage10_bench.py (isolated temp dir)",
        "accepts-transfers=false",
        "allow-flight=true",
        "allow-nether=false",
        "difficulty=easy",
        "enable-command-block=false",
        "enable-query=false",
        "enable-rcon=true",
        "enable-status=true",
        "enforce-secure-chat=false",
        "enforce-whitelist=false",
        "gamemode=survival",
        "generate-structures=true",
        "generator-settings={}",
        "hardcore=false",
        "level-name=world",
        f"level-seed={seed}",
        f"level-type={level_type}",
        f"max-players={max_players}",
        "motd=Stage10 Benchmark Server",
        f"network-compression-threshold={compression}",
        "online-mode=false",
        "pause-when-empty-seconds=-1",
        "pvp=true",
        f"rcon.password={rcon_password}",
        f"rcon.port={rcon_port}",
        "require-resource-pack=false",
        "server-ip=127.0.0.1",
        f"server-port={port}",
        f"simulation-distance={simulation_distance}",
        "spawn-protection=0",
        "sync-chunk-writes=false",
        f"view-distance={view_distance}",
        "white-list=false",
    ]
    return "\n".join(lines) + "\n"


def render_vanilla_server_properties(
    *,
    port: int,
    rcon_port: int,
    rcon_password: str,
    seed: int,
    max_players: int = DEFAULT_MAX_PLAYERS,
    view_distance: int = DEFAULT_VIEW_DISTANCE,
    simulation_distance: int = DEFAULT_SIMULATION_DISTANCE,
    compression: int = DEFAULT_COMPRESSION,
) -> str:
    return _render_common_server_properties(
        port=port,
        rcon_port=rcon_port,
        rcon_password=rcon_password,
        seed=seed,
        max_players=max_players,
        view_distance=view_distance,
        simulation_distance=simulation_distance,
        compression=compression,
        level_type="minecraft\\:normal",
    )


def render_beichenmc_server_toml() -> str:
    """Emit BeichenMC-only `server.toml` keys (vanilla keys live in `server.properties`)."""
    return (
        'forwarding = "none"\n'
        "\n"
        "[update_check]\n"
        "enabled = false\n"
        "\n"
        "[telemetry]\n"
        "enabled = false\n"
        "\n"
        "[bedrock]\n"
        "enabled = false\n"
        "\n"
        "[native_plugins]\n"
        "enabled = false\n"
    )


def render_beichenmc_server_properties(
    *,
    port: int,
    rcon_port: int,
    rcon_password: str,
    seed: int,
    max_players: int = DEFAULT_MAX_PLAYERS,
    view_distance: int = DEFAULT_VIEW_DISTANCE,
    simulation_distance: int = DEFAULT_SIMULATION_DISTANCE,
    compression: int = DEFAULT_COMPRESSION,
) -> str:
    return _render_common_server_properties(
        port=port,
        rcon_port=rcon_port,
        rcon_password=rcon_password,
        seed=seed,
        max_players=max_players,
        view_distance=view_distance,
        simulation_distance=simulation_distance,
        compression=compression,
        level_type="minecraft:normal",
    )


def build_vanilla_cmd(java_bin: str, jar_path: str, heap_mb: int = DEFAULT_VANILLA_HEAP_MB) -> list[str]:
    return [
        java_bin,
        f"-Xms{heap_mb}M",
        f"-Xmx{heap_mb}M",
        "-jar",
        os.path.abspath(jar_path),
        "nogui",
    ]


def build_beichenmc_cmd(
    binary: str, server_toml_path: str, vanilla_data: Optional[str] = None
) -> list[str]:
    cmd = [os.path.abspath(binary), "--accept-eula"]
    if vanilla_data:
        cmd.extend(["--data-dir", os.path.abspath(vanilla_data)])
    cmd.append(os.path.abspath(server_toml_path))
    return cmd


def build_xbeichen_cmd(
    binary: str,
    work_dir: str,
    world_dir: str,
    *,
    port: int = 0,
    rcon_port: int = 0,
    rcon_password: str = DEFAULT_RCON_PASSWORD,
    view_distance: int = DEFAULT_VIEW_DISTANCE,
    compression: int = DEFAULT_COMPRESSION,
    max_players: int = DEFAULT_MAX_PLAYERS,
    vanilla_data: Optional[str] = None,
    seed: Optional[int] = None,
    generator: Optional[str] = None,
) -> list[str]:
    cmd = [
        os.path.abspath(binary),
        "--bind",
        "127.0.0.1",
        "--port",
        str(port),
        "--work-dir",
        work_dir,
        "--world-dir",
        world_dir,
        "--forwarding",
        "none",
        "--view-distance",
        str(view_distance),
        "--compression",
        str(compression),
        "--max-players",
        str(max_players),
        "--rcon-port",
        str(rcon_port),
        "--rcon-password",
        rcon_password,
        "--accept-eula",
    ]
    if vanilla_data:
        cmd.extend(["--vanilla-data", os.path.abspath(vanilla_data)])
    if seed is not None:
        cmd.extend(["--seed", str(seed)])
    if generator is not None:
        cmd.extend(["--generator", generator])
    return cmd


# ---------------------------------------------------------------------------
# Hardware & Toolchain Provenance
# ---------------------------------------------------------------------------


def _run_version_cmd(cmd: list[str]) -> str:
    try:
        res = subprocess.run(cmd, capture_output=True, text=True, timeout=5.0, check=False)
        out = (res.stdout or res.stderr).strip()
        return out.splitlines()[0].strip() if out else "N/A"
    except (OSError, subprocess.TimeoutExpired):
        return "N/A"


def collect_hardware_info(
    java_bin: str,
    beichenmc_bin: Optional[str],
    rust_repo: Optional[str],
) -> HardwareInfo:
    info = HardwareInfo()
    info.cpu_cores = os.cpu_count() or 0
    info.kernel = platform.release()
    info.os_name = f"{platform.system()} {platform.machine()}"

    try:
        with open("/proc/cpuinfo", "r", encoding="utf-8") as fh:
            for line in fh:
                if line.startswith("model name"):
                    _, val = line.split(":", 1)
                    info.cpu_model = val.strip()
                    break
    except OSError:
        pass

    try:
        with open("/proc/meminfo", "r", encoding="utf-8") as fh:
            for line in fh:
                m = MEMINFO_TOTAL_RE.match(line.strip())
                if m:
                    info.ram_total_gib = int(m.group(1)) / (1024.0 * 1024.0)
                    break
    except OSError:
        pass

    info.blood_version = _run_version_cmd(["blood", "--version"])
    info.jdk_version = _run_version_cmd([java_bin, "-version"])
    if rust_repo and os.path.isdir(rust_repo):
        info.rustc_version = _run_version_cmd(["rustc", "--version"])
    if beichenmc_bin:
        info.beichenmc_version = os.path.basename(beichenmc_bin)
    return info


# ---------------------------------------------------------------------------
# Tolerant MC 26.4 Benchmark Client
# ---------------------------------------------------------------------------


def _parse_chunk_coords_prefix(payload: bytes) -> tuple[int, int]:
    if len(payload) < 8:
        raise ValueError("LevelChunkWithLight payload shorter than 8 bytes")
    cx, cz = struct.unpack_from(">ii", payload, 0)
    return cx, cz


class BenchMCClient(s2.MCClient):
    """MC 26.4 client tailored for cross-engine benchmark workloads.

    Reuses `stage2_e2e.MCClient` framing, compression, Login, Config, and Play codecs,
    while tolerating minor packet variations across Vanilla 26.4.1, `beichenmc`, and
    `xbeichen` (e.g., extra chat packets or non-strict chunk payload fallbacks, with
    every fallback explicitly counted rather than hidden).
    """

    def __init__(
        self,
        host: str,
        port: int,
        name: str,
        timeout: float = 10.0,
        protocol_version: int = s2.PROTOCOL_VERSION,
    ) -> None:
        super().__init__(host, port, name, timeout=timeout)
        self.protocol_version = protocol_version
        self.strict_chunks = 0
        self.raw_chunks = 0
        self.chunk_centers: list[tuple[int, int]] = []
        self.forgotten_chunks: set[tuple[int, int]] = set()
        self.chat_texts: list[str] = []
        self.last_pos: tuple[float, float, float] = (0.5, 64.0, 0.5)

    def send_handshake(self, protocol: int, next_state: int, host: str = "127.0.0.1") -> None:
        # Use detected server protocol on LOGIN intent so 26.4 (778) and 26.4.1 (779) both connect.
        effective = self.protocol_version if next_state == s2.INTENT_LOGIN else protocol
        super().send_handshake(effective, next_state, host=host)

    def send_client_information(self, view_distance: int = DEFAULT_VIEW_DISTANCE) -> None:
        w = s2.PacketWriter()
        w.write_str("en_us")
        w.write_i8(view_distance)
        w.write_varint(0)       # chat mode: enabled
        w.write_bool(True)      # chat colors
        w.write_u8(0x7F)        # all skin parts
        w.write_varint(1)       # main hand: right
        w.write_bool(False)     # text filtering
        w.write_bool(True)      # allow server listings
        w.write_varint(0)       # particle status: all
        self.send(s2.CONFIG_SB_CLIENT_INFORMATION, w.to_bytes())

    def send_client_tick_end(self) -> None:
        self.send(PLAY_SB_CLIENT_TICK_END, b"")

    def send_move_pos(self, x: float, y: float, z: float, on_ground: bool = True) -> None:
        w = s2.PacketWriter()
        w.write_f64_be(x)
        w.write_f64_be(y)
        w.write_f64_be(z)
        w.write_u8(1 if on_ground else 0)
        self.send(s2.PLAY_SB_MOVE_PLAYER_POS, w.to_bytes())
        # MC 26.4+/26.4.1 requires ClientTickEnd between consecutive position packets.
        self.send_client_tick_end()
        self.last_pos = (x, y, z)

    def send_accept_teleport_vanilla(self, teleport_id: int) -> None:
        w = s2.PacketWriter()
        w.write_varint(teleport_id)
        self.send(s2.PLAY_SB_ACCEPT_TELEPORTATION, w.to_bytes())

    def complete_configuration(
        self, echo_known_packs: bool = True, timeout: float = 20.0
    ) -> None:
        self.send_client_information()
        super().complete_configuration(echo_known_packs=echo_known_packs, timeout=timeout)

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        st = self.play
        if pkt_id == s2.PLAY_CB_DISCONNECT:
            r = s2.PacketReader(payload)
            tag = r.read_nbt_network_tag()
            reason = s2.text_component_plain(tag) or repr(tag)
            raise s2.E2EError(f"[{self.name}] PlayDisconnect: {reason}")
        if pkt_id == s2.PLAY_CB_KEEP_ALIVE:
            self.send(s2.PLAY_SB_KEEP_ALIVE, payload)
            st.keep_alives_answered += 1
            return
        if pkt_id == s2.PLAY_CB_CHUNK_BATCH_START:
            st.saw_chunk_batch_start = True
            return
        if pkt_id == s2.PLAY_CB_CHUNK_BATCH_FINISHED:
            r = s2.PacketReader(payload)
            st.chunk_batch_size = r.read_varint()
            st.saw_chunk_batch_finished = True
            self.send_chunk_batch_received(25.0)
            return
        if pkt_id == s2.PLAY_CB_LEVEL_CHUNK_WITH_LIGHT:
            try:
                parsed = s2.parse_level_chunk_with_light(
                    payload, expected_sections=s2.OVERWORLD_SECTIONS
                )
                self.strict_chunks += 1
                st.chunks[(parsed["x"], parsed["z"])] = parsed
            except Exception:
                cx, cz = _parse_chunk_coords_prefix(payload)
                self.raw_chunks += 1
                st.chunks[(cx, cz)] = {"x": cx, "z": cz, "strict": False}
            return
        if pkt_id == s2.PLAY_CB_SET_CHUNK_CACHE_CENTER:
            r = s2.PacketReader(payload)
            cx = r.read_varint()
            cz = r.read_varint()
            st.saw_chunk_center = True
            self.chunk_centers.append((cx, cz))
            return
        if pkt_id == s2.PLAY_CB_FORGET_LEVEL_CHUNK:
            r = s2.PacketReader(payload)
            packed = r.read_i64_be()
            u = packed & 0xFFFFFFFFFFFFFFFF
            cx = u & 0xFFFFFFFF
            if cx >= 0x80000000:
                cx -= 0x100000000
            cz = (u >> 32) & 0xFFFFFFFF
            if cz >= 0x80000000:
                cz -= 0x100000000
            self.forgotten_chunks.add((cx, cz))
            st.chunks.pop((cx, cz), None)
            return
        if pkt_id == s2.PLAY_CB_PLAYER_POSITION:
            pos = s2.parse_player_position(payload)
            st.player_position = pos
            self.last_pos = (pos["x"], pos["y"], pos["z"])
            self.send_accept_teleport(
                pos["teleport_id"], pos["x"], pos["y"], pos["z"], pos["y_rot"], pos["x_rot"]
            )
            self.send_player_loaded()
            return
        if pkt_id == s2.PLAY_CB_SYSTEM_CHAT:
            txt, overlay = s2.parse_system_chat(payload)
            st.system_chats.append((txt, overlay))
            self.chat_texts.append(strip_mc_formatting(txt))
            return
        if pkt_id in (PLAY_CB_PLAYER_CHAT, PLAY_CB_DISGUISED_CHAT):
            # Tolerate PlayerChat / DisguisedChat payloads without strict schema failure.
            try:
                decoded = payload.decode("utf-8", errors="ignore")
                self.chat_texts.append(strip_mc_formatting(decoded))
            except Exception:
                pass
            return
        if pkt_id == s2.PLAY_CB_LOGIN:
            try:
                info = s2.parse_login_play(payload)
                st.login_data = info
                st.player_id = info["player_id"]
            except Exception:
                # Minimal fallback: player_id is always leading i32_be.
                if len(payload) >= 4:
                    (pid,) = struct.unpack_from(">i", payload, 0)
                    st.player_id = pid
                    st.login_data = {"player_id": pid, "strict": False}
            return
        # Ignore benign background play packets so cross-engine benchmarks don't stall.

    def wait_play_joined(self, min_chunks: int, timeout: float = 30.0) -> None:
        self.pump_until(
            lambda: (
                self.play.login_data is not None
                and self.play.player_position is not None
                and len(self.play.chunks) >= min_chunks
            ),
            f"Play join with >= {min_chunks} chunks (got {len(self.play.chunks)})",
            timeout=timeout,
        )

    def pump_for(self, duration_s: float) -> None:
        deadline = time.monotonic() + duration_s
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                return
            self.sock.settimeout(rem)
            try:
                chunk = self.sock.recv(65536)
            except socket.timeout:
                return
            if not chunk:
                raise EOFError(f"[{self.name}] server closed TCP connection")
            self.buf.extend(chunk)
            while True:
                unframed = s2.try_unframe_packet(self.buf, self.compression_threshold)
                if unframed is None:
                    break
                pkt_id, payload, consumed = unframed
                del self.buf[:consumed]
                self.handle_play_packet(pkt_id, payload)

    def wait_chat_tag(self, tag: str, timeout: float = 5.0) -> float:
        def matched() -> bool:
            return any(tag in t for t in self.chat_texts)

        self.pump_until(matched, f"{self.name} receives chat tag {tag!r}", timeout=timeout)
        return time.monotonic()


# ---------------------------------------------------------------------------
# Engine Benchmark Helpers
# ---------------------------------------------------------------------------


def detect_server_protocol(
    host: str,
    port: int,
    fallback: int = s2.PROTOCOL_VERSION,
    timeout: float = 5.0,
    stdout_hint: str = "",
) -> tuple[int, str]:
    """Query MC Status Response to discover the server's exact protocol version and name."""
    candidates = [fallback, 779, 0] if fallback != 779 else [779, 778, 0]
    for try_proto in candidates:
        c: Optional[s2.MCClient] = None
        try:
            c = s2.MCClient(host, port, "BenchPing", timeout=timeout)
            c.send_handshake(try_proto, s2.INTENT_STATUS)
            c.send(s2.STATUS_SB_STATUS_REQUEST, b"")
            pkt_id, payload = c.recv_packet(timeout=timeout)
            if pkt_id != s2.STATUS_CB_STATUS_RESPONSE:
                continue
            status = json.loads(s2.PacketReader(payload).read_str())
            ver = status.get("version", {}) if isinstance(status, dict) else {}
            proto = ver.get("protocol")
            name = str(ver.get("name", ""))
            if isinstance(proto, int) and proto > 0:
                return proto, name
        except Exception:
            continue
        finally:
            if c is not None:
                c.close()
    if "26.4.1" in stdout_hint:
        return 779, "26.4.1"
    return fallback, ""


def _connect_rcon_retry(port: int, password: str, timeout: float = 10.0) -> s2.RconClient:
    deadline = time.monotonic() + timeout
    last_err: Optional[Exception] = None
    while time.monotonic() < deadline:
        try:
            rcon = s2.RconClient("127.0.0.1", port, timeout=min(3.0, max(0.5, deadline - time.monotonic())))
            req_id, resp_id = rcon.auth(password, timeout=3.0)
            if resp_id != req_id:
                rcon.close()
                raise s2.E2EError(f"RCON auth rejected (resp_id={resp_id}, expected {req_id})")
            return rcon
        except Exception as exc:
            last_err = exc
            time.sleep(0.05)
    raise RuntimeError(f"failed to connect RCON on port {port}: {last_err}")


def _wait_tcp_ready(port: int, mp: s2.ManagedProcess, timeout: float = 45.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if mp.proc.poll() is not None:
            raise RuntimeError(
                f"[{mp.label}] exited early with rc={mp.proc.returncode}\n"
                f"stdout:\n{mp.stdout_text()}\nstderr:\n{mp.stderr_text()}"
            )
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.25):
                return
        except OSError:
            time.sleep(0.05)
    raise RuntimeError(
        f"[{mp.label}] timed out waiting for TCP port {port}\n"
        f"stdout:\n{mp.stdout_text()}\nstderr:\n{mp.stderr_text()}"
    )


def _sample_tick_telemetry(
    engine_id: str, rcon: s2.RconClient
) -> tuple[Optional[float], Optional[float], Optional[float], Optional[float], str]:
    commands = ("tick query", "tps", "status") if engine_id == "vanilla" else ("tps", "tick query", "status")
    for cmd in commands:
        try:
            raw = strip_mc_formatting(rcon.exec(cmd, timeout=3.0)).strip()
        except Exception:
            continue
        if not raw or "unknown" in raw.lower():
            continue
        parsed = parse_tick_query_output(raw)
        if parsed["mspt"] is not None or parsed["tps"] is not None:
            return parsed["tps"], parsed["mspt"], parsed["mspt_p95"], parsed["mspt_p99"], raw.replace("\n", " | ")
    return None, None, None, None, ""


def _run_connected_workload(
    engine: EngineResult,
    mp: s2.ManagedProcess,
    game_port: int,
    rcon_port: int,
    rcon_password: str,
    *,
    players: int,
    view_distance: int,
    border_crossings: int,
    probes_per_border: int,
    probe_mode: str = "rcon-say",
) -> None:
    # Measure idle RSS right after server boot & readiness.
    idle_rss, idle_hwm = read_proc_memory_mib(mp.proc.pid)
    engine.idle_rss_mib = idle_rss
    engine.idle_hwm_mib = idle_hwm

    proto_ver, ver_name = detect_server_protocol(
        "127.0.0.1", game_port, timeout=5.0, stdout_hint=mp.stdout_text()
    )
    engine.protocol_version = proto_ver
    engine.version_name = ver_name

    rcon = _connect_rcon_retry(rcon_port, rcon_password, timeout=15.0)
    clients: list[BenchMCClient] = []
    try:
        min_initial_chunks = max(1, min(9, (2 * view_distance + 1) ** 2))
        for i in range(players):
            name = f"Bench{i}"
            c = BenchMCClient(
                "127.0.0.1", game_port, name, timeout=20.0, protocol_version=proto_ver
            )
            c.complete_login(forwarding_secret=None, timeout=15.0)
            c.complete_configuration(echo_known_packs=True, timeout=20.0)
            c.wait_play_joined(min_chunks=min_initial_chunks, timeout=30.0)
            clients.append(c)

        engine.players_connected = len(clients)
        primary = clients[0]

        # Probe method selection:
        # - `rcon-say`: identical RCON `say <tag>` -> client SystemChat path on all 3 engines
        # - `chat-echo`: unsigned PLAY_SB_CHAT -> SystemChat/PlayerChat echo
        # - `auto`: tries chat-echo only if explicitly viable; falls back to rcon-say safely
        probe_method = "rcon_say_system_chat"
        if probe_mode == "chat-echo":
            probe_method = "client_chat_echo"
            test_tag = "xb_probe_echo"
            primary.send_chat(test_tag)
            primary.wait_chat_tag(test_tag, timeout=3.0)
        elif probe_mode == "auto":
            test_tag = "xb_probe_echo"
            try:
                probe_c = BenchMCClient(
                    "127.0.0.1", game_port, "BenchProbe", timeout=10.0, protocol_version=proto_ver
                )
                try:
                    probe_c.complete_login(forwarding_secret=None, timeout=10.0)
                    probe_c.complete_configuration(echo_known_packs=True, timeout=10.0)
                    probe_c.wait_play_joined(min_chunks=min_initial_chunks, timeout=15.0)
                    probe_c.send_chat(test_tag)
                    probe_c.wait_chat_tag(test_tag, timeout=1.5)
                    probe_method = "client_chat_echo"
                finally:
                    probe_c.close()
            except Exception:
                probe_method = "rcon_say_system_chat"
        if probe_method == "rcon_say_system_chat":
            rcon_tag = "xb_probe_rcon"
            rcon.exec(f"say {rcon_tag}", timeout=3.0)
            primary.wait_chat_tag(rcon_tag, timeout=5.0)
        engine.rtt_probe_method = probe_method

        # Interleave movement across chunk borders with latency probes on primary client.
        latencies_ms: list[float] = []
        base_x, base_y, base_z = primary.last_pos
        start_cx = int(math.floor(base_x / 16.0))
        start_cz = int(math.floor(base_z / 16.0))

        for step in range(1, border_crossings + 1):
            # Step in 8-block substeps (under vanilla's 10-block/packet move check)
            # with ClientTickEnd between packets so borders stream reliably.
            mid_x = (start_cx + step - 0.5) * 16.0 + 0.5
            target_x = (start_cx + step) * 16.0 + 0.5
            expected_center = (start_cx + step, start_cz)
            primary.send_move_pos(mid_x, base_y, base_z, on_ground=True)
            primary.send_move_pos(target_x, base_y, base_z, on_ground=True)
            for p_idx in range(probes_per_border):
                tag = f"xbb-{engine.engine_id}-{step}-{p_idx}"
                t0 = time.monotonic()
                if probe_method == "client_chat_echo":
                    primary.send_chat(tag)
                else:
                    rcon.exec(f"say {tag}", timeout=5.0)
                t1 = primary.wait_chat_tag(tag, timeout=5.0)
                latencies_ms.append((t1 - t0) * 1000.0)

            # Give the server a bounded window to process the border crossing & stream chunks.
            try:
                primary.pump_until(
                    lambda ec=expected_center: ec in primary.chunk_centers,
                    f"chunk cache center {expected_center}",
                    timeout=0.5,
                )
            except TimeoutError:
                pass

            # Briefly pump secondary clients so keep-alives and chunk batches flow smoothly.
            for other in clients[1:]:
                other.pump_for(0.05)

        # Allow any in-flight border chunks to land before taking totals & RSS.
        for c in clients:
            c.pump_for(0.25)

        engine.rtt_stats = compute_percentiles(latencies_ms)
        total_chunks = sum(c.strict_chunks + c.raw_chunks for c in clients)
        strict_chunks = sum(c.strict_chunks for c in clients)
        engine.chunks_delivered_total = total_chunks
        engine.chunks_delivered_strict = strict_chunks
        engine.chunks_delivered_per_player_avg = total_chunks / len(clients)
        engine.chunk_centers_seen = len(primary.chunk_centers)
        engine.forgotten_chunks_seen = len(primary.forgotten_chunks)

        if strict_chunks < total_chunks:
            engine.notes.append(
                f"{total_chunks - strict_chunks}/{total_chunks} chunks used header-only fallback parser"
            )

        act_rss, act_hwm = read_proc_memory_mib(mp.proc.pid)
        engine.active_rss_mib = act_rss
        engine.active_hwm_mib = act_hwm

        tps, mspt, mspt_p95, mspt_p99, raw_tick = _sample_tick_telemetry(engine.engine_id, rcon)
        engine.server_tps = tps
        engine.server_mspt = mspt
        engine.server_mspt_p95 = mspt_p95
        engine.server_mspt_p99 = mspt_p99
        engine.server_tick_raw = raw_tick

        # Record start chunk info in notes for reproducibility.
        engine.notes.append(f"spawn_chunk=({start_cx},{start_cz})")

        for c in clients:
            c.close()
        clients.clear()
        try:
            rcon.exec("stop", timeout=5.0)
        except Exception:
            pass
    finally:
        for c in clients:
            c.close()
        rcon.close()


def benchmark_vanilla(args: argparse.Namespace) -> EngineResult:
    res = EngineResult(
        engine_id="vanilla",
        display_name="Vanilla 26.4.1 (JVM)",
        status="skipped",
        binary_size_label="JAR (excl. JVM)",
    )
    if not args.vanilla_jar:
        res.reason = "missing --vanilla-jar"
        return res
    if not os.path.isfile(args.vanilla_jar):
        res.reason = f"jar not found: {args.vanilla_jar}"
        return res
    if not (shutil.which(args.java_bin) or os.path.isfile(args.java_bin)):
        res.reason = f"java binary not found: {args.java_bin}"
        return res

    res.binary_path = os.path.abspath(args.vanilla_jar)
    res.binary_size_mib = file_size_mib(res.binary_path)

    with tempfile.TemporaryDirectory(prefix="xb-bench-vanilla-") as tmp:
        game_port = s2.pick_free_loopback_port()
        rcon_port = s2.pick_free_loopback_port()
        with open(os.path.join(tmp, "eula.txt"), "w", encoding="utf-8") as fh:
            fh.write("eula=true\n")
        props = render_vanilla_server_properties(
            port=game_port,
            rcon_port=rcon_port,
            rcon_password=DEFAULT_RCON_PASSWORD,
            seed=args.seed,
            max_players=max(DEFAULT_MAX_PLAYERS, args.players),
            view_distance=args.view_distance,
            simulation_distance=args.simulation_distance,
            compression=DEFAULT_COMPRESSION,
        )
        with open(os.path.join(tmp, "server.properties"), "w", encoding="utf-8") as fh:
            fh.write(props)

        cmd = build_vanilla_cmd(args.java_bin, args.vanilla_jar, heap_mb=args.vanilla_heap_mb)
        t0 = time.monotonic()
        mp = s2.ManagedProcess(cmd, cwd=tmp, ready_regex=READY_VANILLA_RE, label="vanilla-26.4.1")
        try:
            mp.wait_ready(timeout=args.boot_timeout)
            res.boot_ms = (time.monotonic() - t0) * 1000.0
            res.notes.append(f"JVM heap -Xms{args.vanilla_heap_mb}M -Xmx{args.vanilla_heap_mb}M")
            _run_connected_workload(
                res,
                mp,
                game_port,
                rcon_port,
                DEFAULT_RCON_PASSWORD,
                players=args.players,
                view_distance=args.view_distance,
                border_crossings=args.border_crossings,
                probes_per_border=args.probes_per_border,
                probe_mode=args.probe_mode,
            )
            res.status = "ok"
        except Exception as exc:
            res.status = "error"
            res.reason = str(exc)
        finally:
            mp.stop(timeout=8.0)
    return res


def benchmark_beichenmc(args: argparse.Namespace) -> EngineResult:
    res = EngineResult(
        engine_id="beichenmc",
        display_name="Rust beichenmc v0.5.8",
        status="skipped",
        binary_size_label="ELF Binary",
    )
    if not args.beichenmc_bin:
        res.reason = "missing --beichenmc-bin"
        return res
    if not os.path.isfile(args.beichenmc_bin):
        res.reason = f"binary not found: {args.beichenmc_bin}"
        return res
    if not args.vanilla_data or not os.path.isdir(args.vanilla_data):
        res.reason = "missing --vanilla-data (required by beichenmc)"
        return res

    res.binary_path = os.path.abspath(args.beichenmc_bin)
    res.binary_size_mib = file_size_mib(res.binary_path)

    with tempfile.TemporaryDirectory(prefix="xb-bench-beichenmc-") as tmp:
        game_port = s2.pick_free_loopback_port()
        rcon_port = s2.pick_free_loopback_port()
        with open(os.path.join(tmp, "eula.txt"), "w", encoding="utf-8") as fh:
            fh.write("eula=true\n")
        toml_path = os.path.join(tmp, "server.toml")
        with open(toml_path, "w", encoding="utf-8") as fh:
            fh.write(render_beichenmc_server_toml())
        props = render_beichenmc_server_properties(
            port=game_port,
            rcon_port=rcon_port,
            rcon_password=DEFAULT_RCON_PASSWORD,
            seed=args.seed,
            max_players=max(DEFAULT_MAX_PLAYERS, args.players),
            view_distance=args.view_distance,
            simulation_distance=args.simulation_distance,
            compression=DEFAULT_COMPRESSION,
        )
        with open(os.path.join(tmp, "server.properties"), "w", encoding="utf-8") as fh:
            fh.write(props)

        cmd = build_beichenmc_cmd(args.beichenmc_bin, toml_path, vanilla_data=args.vanilla_data)
        env = os.environ.copy()
        env["BEICHEN_DISABLE_UPDATE_CHECK"] = "1"
        t0 = time.monotonic()
        mp = s2.ManagedProcess(cmd, cwd=tmp, env=env, ready_regex=READY_BEICHEN_RE, label="beichenmc")
        try:
            _wait_tcp_ready(game_port, mp, timeout=args.boot_timeout)
            res.boot_ms = (time.monotonic() - t0) * 1000.0
            _run_connected_workload(
                res,
                mp,
                game_port,
                rcon_port,
                DEFAULT_RCON_PASSWORD,
                players=args.players,
                view_distance=args.view_distance,
                border_crossings=args.border_crossings,
                probes_per_border=args.probes_per_border,
                probe_mode=args.probe_mode,
            )
            res.status = "ok"
        except Exception as exc:
            res.status = "error"
            res.reason = str(exc)
        finally:
            mp.stop(timeout=8.0)
    return res


def _build_xbeichen_release(output_path: str) -> float:
    t0 = time.monotonic()
    cmd = ["blood", "build", "--release", "--export-rt", "xbeichen.main", "-o", output_path]
    proc = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        raise RuntimeError(
            f"blood build xbeichen failed (rc={proc.returncode}):\n{proc.stdout}\n{proc.stderr}"
        )
    return (time.monotonic() - t0) * 1000.0


def _build_xb_probe_release(output_path: str) -> float:
    t0 = time.monotonic()
    cmd = ["blood", "build", "--release", "xb_probe.main", "-o", output_path]
    proc = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        raise RuntimeError(
            f"blood build xb_probe failed (rc={proc.returncode}):\n{proc.stdout}\n{proc.stderr}"
        )
    return (time.monotonic() - t0) * 1000.0


def benchmark_xbeichen(
    args: argparse.Namespace,
    xbeichen_bin: Optional[str],
) -> EngineResult:
    res = EngineResult(
        engine_id="xbeichen",
        display_name="Pure-Blood xbeichen",
        status="skipped",
        binary_size_label="ELF Binary",
    )
    if not xbeichen_bin or not os.path.isfile(xbeichen_bin):
        res.reason = "no xbeichen binary available (use --xbeichen-bin or omit --skip-build)"
        return res

    res.binary_path = os.path.abspath(xbeichen_bin)
    res.binary_size_mib = file_size_mib(res.binary_path)

    with tempfile.TemporaryDirectory(prefix="xb-bench-xbeichen-") as tmp:
        work_dir = os.path.join(tmp, "work")
        world_dir = os.path.join(tmp, "world")
        os.makedirs(work_dir, exist_ok=True)
        os.makedirs(world_dir, exist_ok=True)

        def _launch(pass_seed_gen: bool) -> tuple[s2.ManagedProcess, int, int, float]:
            cmd = build_xbeichen_cmd(
                xbeichen_bin,
                work_dir,
                world_dir,
                port=0,
                rcon_port=0,
                rcon_password=DEFAULT_RCON_PASSWORD,
                view_distance=args.view_distance,
                compression=DEFAULT_COMPRESSION,
                max_players=max(DEFAULT_MAX_PLAYERS, args.players),
                vanilla_data=args.vanilla_data,
                seed=args.seed if pass_seed_gen else None,
                generator="vanilla" if pass_seed_gen else None,
            )
            t0 = time.monotonic()
            mp = s2.ManagedProcess(cmd, cwd=tmp, ready_regex=s2.READY_RE, label="xbeichen")
            m = mp.wait_ready(timeout=args.boot_timeout)
            boot_ms = (time.monotonic() - t0) * 1000.0
            return mp, int(m.group(1)), int(m.group(2)), boot_ms

        mp: Optional[s2.ManagedProcess] = None
        try:
            try:
                mp, game_port, rcon_port, boot_ms = _launch(pass_seed_gen=True)
                res.notes.append("launched with --seed and --generator vanilla")
            except Exception as first_exc:
                err_txt = str(first_exc)
                if any(f in err_txt for f in XBEICHEN_BUILD_FALLBACK_FLAGS) or "unknown argument" in err_txt.lower():
                    mp, game_port, rcon_port, boot_ms = _launch(pass_seed_gen=False)
                    res.notes.append(
                        "binary does not accept --seed/--generator; ran default world generator"
                    )
                else:
                    raise

            res.boot_ms = boot_ms
            if not args.vanilla_data:
                res.notes.append("ran without --vanilla-data (minimal overworld fallback)")
            _run_connected_workload(
                res,
                mp,
                game_port,
                rcon_port,
                DEFAULT_RCON_PASSWORD,
                players=args.players,
                view_distance=args.view_distance,
                border_crossings=args.border_crossings,
                probes_per_border=args.probes_per_border,
                probe_mode=args.probe_mode,
            )
            res.status = "ok"
        except Exception as exc:
            res.status = "error"
            res.reason = str(exc)
        finally:
            if mp is not None:
                mp.stop(timeout=8.0)
    return res


# ---------------------------------------------------------------------------
# Developer Loop & Plugin / Stage 8 Overhead Benchmarks
# ---------------------------------------------------------------------------


def _time_command(cmd: list[str], cwd: str, timeout: float = 180.0) -> tuple[Optional[float], str]:
    t0 = time.monotonic()
    try:
        proc = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=timeout, check=False)
    except (OSError, subprocess.TimeoutExpired) as exc:
        return None, f"error: {exc}"
    dt_ms = (time.monotonic() - t0) * 1000.0
    if proc.returncode != 0:
        tail = (proc.stderr or proc.stdout).strip().splitlines()
        msg = tail[-1] if tail else f"exit code {proc.returncode}"
        return None, f"failed (rc={proc.returncode}): {msg}"
    return dt_ms, "ok (warm no-edit)"


def bench_dev_loop(args: argparse.Namespace) -> DevLoopResult:
    out = DevLoopResult()
    if args.skip_dev_loop:
        out.blood_check_note = "skipped (--skip-dev-loop)"
        out.blood_test_combat_note = "skipped (--skip-dev-loop)"
        out.rust_check_note = "skipped (--skip-dev-loop)"
        out.rust_test_note = "skipped (--skip-dev-loop)"
        return out

    out.blood_check_ms, out.blood_check_note = _time_command(["blood", "check"], REPO_ROOT, timeout=180.0)
    out.blood_test_combat_ms, out.blood_test_combat_note = _time_command(
        ["blood", "test", "pkg/xb_combat"], REPO_ROOT, timeout=180.0
    )

    if args.rust_repo and os.path.isdir(args.rust_repo):
        out.rust_check_ms, out.rust_check_note = _time_command(
            ["cargo", "check", "-p", "beichen-server", "--offline"], args.rust_repo, timeout=300.0
        )
        out.rust_test_ms, out.rust_test_note = _time_command(
            ["cargo", "test", "-p", "beichen-combat", "--lib", "--offline"], args.rust_repo, timeout=300.0
        )
    else:
        out.rust_check_note = "N/A (--rust-repo not provided)"
        out.rust_test_note = "N/A (--rust-repo not provided)"
    return out


def bench_plugin_and_stage8(
    args: argparse.Namespace,
    probe_bin: Optional[str],
    xbeichen_build_ms: Optional[float],
    xbeichen_build_note: str,
) -> PluginOverheadResult:
    out = PluginOverheadResult(
        xbeichen_build_ms=xbeichen_build_ms,
        xbeichen_build_note=xbeichen_build_note,
    )
    if args.skip_dev_loop:
        out.xb_plugins_test_note = "skipped (--skip-dev-loop)"
    else:
        out.xb_plugins_test_ms, out.xb_plugins_test_note = _time_command(
            ["blood", "test", "pkg/xb_plugins"], REPO_ROOT, timeout=180.0
        )

    if probe_bin and os.path.isfile(probe_bin):
        cmd = [probe_bin, "stage8"]
        if args.vanilla_data:
            cmd.extend(["--vanilla-data", os.path.abspath(args.vanilla_data)])
        try:
            proc = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, timeout=120.0, check=False)
            if proc.returncode == 0:
                mspt, mobs = parse_stage8_perf_line(proc.stdout)
                out.stage8_500_mobs_mspt = mspt
                out.stage8_500_mobs_count = mobs
                out.stage8_note = "ok" if mspt is not None else "stage8 ran, no perf_500_mobs line emitted"
            else:
                out.stage8_note = f"xb_probe stage8 exited rc={proc.returncode}"
        except (OSError, subprocess.TimeoutExpired) as exc:
            out.stage8_note = f"error running xb_probe stage8: {exc}"
    else:
        out.stage8_note = "N/A (xb_probe binary unavailable)"
    return out


# ---------------------------------------------------------------------------
# Markdown Report Renderer
# ---------------------------------------------------------------------------


def _fmt_num(val: Optional[float], digits: int = 2, suffix: str = "") -> str:
    if val is None or not math.isfinite(val):
        return "N/A"
    return f"{val:.{digits}f}{suffix}"


def render_markdown_report(report: BenchmarkReport) -> str:
    hw = report.hardware
    ram_str = f"{hw.ram_total_gib:.2f} GiB" if hw.ram_total_gib is not None else "N/A"

    lines: list[str] = [
        "# XBeichen Stage 10 — 3-Way Benchmark Report",
        "",
        f"**Generated (UTC):** `{report.timestamp_utc}`  ",
        f"**Workload:** seed=`{report.seed}`, players=`{report.players}`, "
        f"view_distance=`{report.view_distance}`, simulation_distance=`{report.simulation_distance}`, "
        f"border_crossings=`{report.border_crossings}`, probes_per_border=`{report.probes_per_border}`",
        "",
        "## Provenance (Hardware & Toolchain)",
        "",
        "| Field | Value |",
        "|---|---|",
        f"| CPU | `{hw.cpu_model}` ({hw.cpu_cores} logical cores) |",
        f"| RAM | {ram_str} |",
        f"| OS / Kernel | `{hw.os_name}` / `{hw.kernel}` |",
        f"| Blood | `{hw.blood_version}` |",
        f"| JDK | `{hw.jdk_version}` |",
        f"| rustc | `{hw.rustc_version}` |",
        f"| beichenmc binary | `{hw.beichenmc_version}` |",
        "",
        "## 1. Startup, Memory Footprint & Artifact Size",
        "",
        "| Engine | Status | Artifact Size | Cold Boot (ms) | Idle RSS (MiB) | Idle Peak RSS (MiB) | Active RSS (MiB) | Active Peak RSS (MiB) |",
        "|---|---|---:|---:|---:|---:|---:|---:|",
    ]
    for e in report.engines:
        status_cell = e.status if e.status == "ok" else f"{e.status} ({e.reason})"
        size_cell = (
            f"{e.binary_size_mib:.2f} MiB ({e.binary_size_label})"
            if e.binary_size_mib is not None
            else "N/A"
        )
        lines.append(
            f"| {e.display_name} | {status_cell} | {size_cell} | "
            f"{_fmt_num(e.boot_ms, 1)} | {_fmt_num(e.idle_rss_mib, 1)} | {_fmt_num(e.idle_hwm_mib, 1)} | "
            f"{_fmt_num(e.active_rss_mib, 1)} | {_fmt_num(e.active_hwm_mib, 1)} |"
        )

    lines.extend(
        [
            "",
            "## 2. Chunk Streaming & Player Interaction Tail Latency",
            "",
            "| Engine | Players | Chunks Delivered (Total / Avg) | Strict Parse | Centers / Forgotten | Probe Method | RTT p50 (ms) | RTT p95 (ms) | RTT p99 (ms) | Server TPS | Server MSPT |",
            "|---|---:|---:|---:|---:|---|---:|---:|---:|---:|---:|",
        ]
    )
    for e in report.engines:
        if e.status != "ok":
            lines.append(
                f"| {e.display_name} | N/A | N/A | N/A | N/A | N/A | N/A | N/A | N/A | N/A | N/A |"
            )
            continue
        p50 = e.rtt_stats.p50_ms if e.rtt_stats else None
        p95 = e.rtt_stats.p95_ms if e.rtt_stats else None
        p99 = e.rtt_stats.p99_ms if e.rtt_stats else None
        avg_chunks = _fmt_num(e.chunks_delivered_per_player_avg, 1)
        lines.append(
            f"| {e.display_name} | {e.players_connected} | "
            f"{e.chunks_delivered_total} / {avg_chunks} | "
            f"{e.chunks_delivered_strict}/{e.chunks_delivered_total} | "
            f"{e.chunk_centers_seen} / {e.forgotten_chunks_seen} | "
            f"`{e.rtt_probe_method}` | "
            f"{_fmt_num(p50, 2)} | {_fmt_num(p95, 2)} | {_fmt_num(p99, 2)} | "
            f"{_fmt_num(e.server_tps, 2)} | {_fmt_num(e.server_mspt, 2)} |"
        )

    dl = report.dev_loop
    po = report.plugin_overhead
    lines.extend(
        [
            "",
            "## 3. Developer Loop Time (Warm Check & Package Test)",
            "",
            "| Command | Wall Time (ms) | Status / Note |",
            "|---|---:|---|",
            f"| `blood check` | {_fmt_num(dl.blood_check_ms, 1)} | {dl.blood_check_note} |",
            f"| `blood test pkg/xb_combat` | {_fmt_num(dl.blood_test_combat_ms, 1)} | {dl.blood_test_combat_note} |",
            f"| `cargo check -p beichen-server --offline` | {_fmt_num(dl.rust_check_ms, 1)} | {dl.rust_check_note} |",
            f"| `cargo test -p beichen-combat --lib --offline` | {_fmt_num(dl.rust_test_ms, 1)} | {dl.rust_test_note} |",
            "",
            "## 4. Plugin Host & Stage 8 500-Mob Probe",
            "",
            "| Metric | Value | Note |",
            "|---|---:|---|",
            f"| `xbeichen` release build (`--export-rt`) | {_fmt_num(po.xbeichen_build_ms, 1, ' ms')} | {po.xbeichen_build_note} |",
            f"| `blood test pkg/xb_plugins` | {_fmt_num(po.xb_plugins_test_ms, 1, ' ms')} | {po.xb_plugins_test_note} |",
            f"| `xb_probe stage8` 500-mob MSPT | {_fmt_num(po.stage8_500_mobs_mspt, 3, ' ms')} "
            f"(mobs={po.stage8_500_mobs_count if po.stage8_500_mobs_count is not None else 'N/A'}) | {po.stage8_note} |",
            "",
            "## Methodology & Subsystem Differences",
            "",
            "- All servers ran **sequentially** in isolated temporary directories (`tempfile.TemporaryDirectory`) with `online-mode=false` / `forwarding=\"none\"`.",
            "- RSS metrics are sampled externally from Linux `/proc/<pid>/status` (`VmRSS` resident, `VmHWM` peak resident).",
            "- Vanilla artifact size reports `server-26.4.1.jar` **excluding** the JDK 25 runtime; `beichenmc` and `xbeichen` report standalone native ELF binary sizes.",
            "- Interaction RTT probes use client chat echo where supported; otherwise they fall back to RCON `say <tag>` -> client `SystemChat`, explicitly recorded in the `Probe Method` column.",
            "- Developer loop timings reflect warm, no-edit command invocations on the local filesystem cache.",
        ]
    )

    notes_lines: list[str] = []
    for e in report.engines:
        if e.notes or e.server_tick_raw or e.protocol_version is not None:
            detail_parts: list[str] = []
            if e.protocol_version is not None:
                v_label = f" (`{e.version_name}`)" if e.version_name else ""
                detail_parts.append(f"protocol=`{e.protocol_version}`{v_label}")
            detail_parts.extend(e.notes)
            if e.server_tick_raw:
                detail_parts.append(f"tick_raw=`{e.server_tick_raw[:160]}`")
            notes_lines.append(f"- **{e.display_name}:** " + "; ".join(detail_parts))
    if notes_lines:
        lines.extend(["", "### Per-Engine Notes", "", *notes_lines])

    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------------
# CLI & Orchestration
# ---------------------------------------------------------------------------


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        description="Stage 10 independent 3-way benchmark harness (Vanilla 26.4.1 vs beichenmc vs xbeichen)."
    )
    p.add_argument("--self-test", action="store_true", help="Run offline unit self-tests and exit.")
    p.add_argument("--vanilla-jar", default=None, help="Path to Vanilla server-26.4.1.jar.")
    p.add_argument("--java-bin", default="java", help="Path to Java binary (default: java).")
    p.add_argument("--beichenmc-bin", default=None, help="Path to Rust beichenmc binary.")
    p.add_argument("--xbeichen-bin", default=None, help="Path to Pure-Blood xbeichen binary.")
    p.add_argument("--probe-bin", default=None, help="Optional path to xb_probe binary.")
    p.add_argument("--vanilla-data", default=None, help="Path to extracted vanilla-data directory.")
    p.add_argument("--rust-repo", default=None, help="Optional path to beichenmc Rust repo for dev-loop timing.")
    p.add_argument("--seed", type=int, default=DEFAULT_SEED, help=f"World seed (default: {DEFAULT_SEED}).")
    p.add_argument("--players", type=int, default=DEFAULT_PLAYERS, help=f"Connected MC 26.4 clients (default: {DEFAULT_PLAYERS}).")
    p.add_argument("--view-distance", type=int, default=DEFAULT_VIEW_DISTANCE, help=f"View distance (default: {DEFAULT_VIEW_DISTANCE}).")
    p.add_argument("--simulation-distance", type=int, default=DEFAULT_SIMULATION_DISTANCE, help=f"Simulation distance (default: {DEFAULT_SIMULATION_DISTANCE}).")
    p.add_argument("--border-crossings", type=int, default=DEFAULT_BORDER_CROSSINGS, help=f"Chunk borders crossed by primary client (default: {DEFAULT_BORDER_CROSSINGS}).")
    p.add_argument("--probes-per-border", type=int, default=DEFAULT_PROBES_PER_BORDER, help=f"Interaction RTT probes per border (default: {DEFAULT_PROBES_PER_BORDER}).")
    p.add_argument("--probe-mode", choices=("rcon-say", "chat-echo", "auto"), default="rcon-say", help="Interaction RTT probe path (default: rcon-say for uniform cross-engine comparison).")
    p.add_argument("--vanilla-heap-mb", type=int, default=DEFAULT_VANILLA_HEAP_MB, help=f"Vanilla JVM -Xms/-Xmx in MiB (default: {DEFAULT_VANILLA_HEAP_MB}).")
    p.add_argument("--boot-timeout", type=float, default=60.0, help="Server boot timeout in seconds.")
    p.add_argument("--skip-build", action="store_true", help="Do not auto-build xbeichen or xb_probe.")
    p.add_argument("--skip-dev-loop", action="store_true", help="Skip blood/cargo dev-loop & plugin test timings.")
    p.add_argument("--out", default=None, help="Output Markdown report path.")
    p.add_argument("--json-out", default=None, help="Optional machine-readable JSON output path.")
    return p.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        run_self_test()
        return 0
    if args.players < 1:
        print("error: --players must be >= 1", file=sys.stderr)
        return 2

    hw = collect_hardware_info(args.java_bin, args.beichenmc_bin, args.rust_repo)

    with tempfile.TemporaryDirectory(prefix="xb-bench-build-") as build_tmp:
        xbeichen_bin = args.xbeichen_bin
        xbeichen_build_ms: Optional[float] = None
        xbeichen_build_note = "N/A"
        if xbeichen_bin:
            xbeichen_build_note = "pre-built (--xbeichen-bin)"
        elif not args.skip_build:
            target = os.path.join(build_tmp, "xbeichen")
            try:
                xbeichen_build_ms = _build_xbeichen_release(target)
                xbeichen_bin = target
                xbeichen_build_note = "ok (auto-built into temp dir)"
            except Exception as exc:
                xbeichen_build_note = f"build failed: {exc}"
        else:
            xbeichen_build_note = "skipped (--skip-build)"

        probe_bin = args.probe_bin
        if not probe_bin and not args.skip_build:
            target_probe = os.path.join(build_tmp, "xb_probe")
            try:
                _build_xb_probe_release(target_probe)
                probe_bin = target_probe
            except Exception:
                probe_bin = None

        engines = [
            benchmark_vanilla(args),
            benchmark_beichenmc(args),
            benchmark_xbeichen(args, xbeichen_bin),
        ]
        dev_loop = bench_dev_loop(args)
        plugin_overhead = bench_plugin_and_stage8(args, probe_bin, xbeichen_build_ms, xbeichen_build_note)

    report = BenchmarkReport(
        timestamp_utc=datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        seed=args.seed,
        players=args.players,
        view_distance=args.view_distance,
        simulation_distance=args.simulation_distance,
        border_crossings=args.border_crossings,
        probes_per_border=args.probes_per_border,
        hardware=hw,
        engines=engines,
        dev_loop=dev_loop,
        plugin_overhead=plugin_overhead,
    )

    md = render_markdown_report(report)
    if args.out:
        os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
        with open(args.out, "w", encoding="utf-8") as fh:
            fh.write(md)
    else:
        print(md)

    if args.json_out:
        os.makedirs(os.path.dirname(os.path.abspath(args.json_out)), exist_ok=True)
        with open(args.json_out, "w", encoding="utf-8") as fh:
            json.dump(asdict(report), fh, indent=2)
            fh.write("\n")

    return 0


# ---------------------------------------------------------------------------
# Offline Self-Test
# ---------------------------------------------------------------------------


def run_self_test() -> None:
    # 1. CLI parsing
    ns = parse_args([
        "--vanilla-jar", "/tmp/server.jar",
        "--java-bin", "/tmp/java",
        "--beichenmc-bin", "/tmp/beichenmc",
        "--xbeichen-bin", "/tmp/xbeichen",
        "--vanilla-data", "/tmp/vd",
        "--seed", "999",
        "--players", "2",
        "--out", "/tmp/report.md",
        "--json-out", "/tmp/report.json",
    ])
    assert ns.seed == 999 and ns.players == 2
    assert ns.vanilla_jar == "/tmp/server.jar"
    assert ns.json_out == "/tmp/report.json"

    # 2. Percentiles math
    stats = compute_percentiles([10.0, 2.0, 8.0, 4.0, 6.0, 1.0, 9.0, 3.0, 7.0, 5.0])
    assert stats.count == 10
    assert stats.min_ms == 1.0 and stats.max_ms == 10.0
    assert stats.p50_ms == 5.0 and stats.p95_ms == 10.0 and stats.p99_ms == 10.0
    assert abs(stats.mean_ms - 5.5) < 1e-9

    # 3. /proc/<pid>/status parser
    proc_txt = "Name:\tjava\nVmPeak:\t4000000 kB\nVmHWM:\t1048576 kB\nVmRSS:\t524288 kB\n"
    rss, hwm = parse_proc_status_memory_mib(proc_txt)
    assert rss == 512.0 and hwm == 1024.0

    # 4. Tick / TPS / MSPT parsers (including real Vanilla 26.4.1 and beichenmc v0.5.8 formats)
    v_txt = "The game is running normallyTarget tick rate: 20.0 per second.\nAverage time per tick: 8.0ms (Target: 50.0ms)Percentiles: P50: 0.0ms P95: 18.5ms P99: 70.9ms. Sample: 100"
    vp = parse_tick_query_output(v_txt)
    assert vp["mspt"] == 8.0 and vp["mspt_p95"] == 18.5 and vp["mspt_p99"] == 70.9
    assert vp["tps"] == 20.0

    b_txt = "TPS from last 1m, 5s, 1s: 20.0 (7.2 MSPT) worst 5s/1m: 21.5/21.5ms\njournal restore pending 0"
    bp = parse_tick_query_output(b_txt)
    assert bp["tps"] == 20.0 and bp["mspt"] == 7.2

    x_txt = "TPS=20.0 avg=0.85ms"
    xp = parse_tick_query_output(x_txt)
    assert xp["tps"] == 20.0 and xp["mspt"] == 0.85

    # 5. Stage 8 perf line parser
    s8_out = "stage8_case name=perf_500_mobs_tick pass=true\nperf_500_mobs mspt=6.125 mobs=500\nstage8_summary passed=6 total=6\n"
    mspt, mobs = parse_stage8_perf_line(s8_out)
    assert mspt == 6.125 and mobs == 500

    # 6. Config generators (ensure NO moved vanilla keys appear in beichenmc server.toml)
    v_props = render_vanilla_server_properties(
        port=25565, rcon_port=25575, rcon_password="pw", seed=424242
    )
    assert "online-mode=false" in v_props and "level-seed=424242" in v_props
    assert "enable-rcon=true" in v_props and "rcon.port=25575" in v_props

    b_toml = render_beichenmc_server_toml()
    assert 'forwarding = "none"' in b_toml
    assert "[update_check]" in b_toml and "enabled = false" in b_toml
    for forbidden_moved_key in ("online_mode", "view_distance", "simulation_distance", "level_seed", "max_players", "compression_threshold"):
        assert forbidden_moved_key not in b_toml, f"moved key {forbidden_moved_key} leaked into server.toml"

    b_props = render_beichenmc_server_properties(
        port=25565, rcon_port=25575, rcon_password="pw", seed=424242
    )
    assert "online-mode=false" in b_props and "level-type=minecraft:normal" in b_props

    xb_cmd = build_xbeichen_cmd(
        "/tmp/xbeichen", "/tmp/work", "/tmp/world",
        port=0, rcon_port=0, rcon_password="pw", vanilla_data="/tmp/vd",
        seed=424242, generator="vanilla",
    )
    assert "--forwarding" in xb_cmd and "none" in xb_cmd
    assert "--seed" in xb_cmd and "424242" in xb_cmd
    assert "--generator" in xb_cmd and "vanilla" in xb_cmd

    # 7. Markdown renderer (including N/A rows & ok rows)
    rpt = BenchmarkReport(
        timestamp_utc="2026-12-23T00:00:00Z",
        seed=424242,
        players=4,
        view_distance=2,
        simulation_distance=2,
        border_crossings=4,
        probes_per_border=3,
        hardware=HardwareInfo(cpu_model="Test CPU", cpu_cores=8, ram_total_gib=16.0, kernel="6.6", os_name="Linux x86_64"),
        engines=[
            EngineResult(
                engine_id="vanilla",
                display_name="Vanilla 26.4.1 (JVM)",
                status="ok",
                binary_size_label="JAR (excl. JVM)",
                binary_size_mib=50.0,
                boot_ms=1234.5,
                idle_rss_mib=600.0,
                idle_hwm_mib=650.0,
                active_rss_mib=700.0,
                active_hwm_mib=750.0,
                players_connected=4,
                chunks_delivered_total=100,
                chunks_delivered_strict=100,
                chunks_delivered_per_player_avg=25.0,
                chunk_centers_seen=4,
                forgotten_chunks_seen=12,
                rtt_probe_method="rcon_say_system_chat",
                rtt_stats=stats,
                server_tps=20.0,
                server_mspt=1.4,
            ),
            EngineResult(
                engine_id="beichenmc",
                display_name="Rust beichenmc v0.5.8",
                status="skipped",
                reason="missing --beichenmc-bin",
            ),
        ],
        dev_loop=DevLoopResult(blood_check_ms=123.4, blood_check_note="ok (warm no-edit)"),
        plugin_overhead=PluginOverheadResult(stage8_500_mobs_mspt=6.125, stage8_500_mobs_count=500, stage8_note="ok"),
    )
    md = render_markdown_report(rpt)
    assert "# XBeichen Stage 10 — 3-Way Benchmark Report" in md
    assert "Vanilla 26.4.1 (JVM)" in md and "1234.5" in md
    assert "skipped (missing --beichenmc-bin)" in md
    assert "6.125 ms" in md
    assert "JAR (excl. JVM)" in md
    print("PASS: stage10_bench.py self-test")


if __name__ == "__main__":
    raise SystemExit(main())
