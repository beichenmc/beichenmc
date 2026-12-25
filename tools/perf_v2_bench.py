#!/usr/bin/env python3
"""XBeichen Perf v2 unified benchmark harness (stdlib-only).

Reuses `tools/stage2_e2e.py` wire codecs without modifying it. Matches the
unified full-Vanilla benchmark methodology (`vd=6`, seed `424242`, `--generator vanilla`,
MC 26.4/26.4.1 protocol 778/779 with `PLAY_SB_CLIENT_TICK_END`).

Suites:
  - boot     : Cold boot time, boot CPU, binary size, idle RSS/HWM (--threads 1 and 4)
  - stream20 : 20-player VD=6 init ring (169/169) + 6 radial chunk borders/player @ 2.0 b/t
               (primary: strict new unique chunks within monotonic 4.000s cap; also
               reports legacy walk+trailing-pump counts for historical comparison)
  - idle20   : Fully initialized, streaming-settled 20-player idle RCON `tps`
               64-tick rolling mean/p99 (zero movement, zero in-window RCON probes),
               CPU and RSS/HWM
  - mobs500  : 500 live persistent invulnerable zombies in 25x25 stone arena @ y=150 (10s)
  - all      : Runs boot, stream20, idle20, and mobs500 sequentially

Full-Vanilla benchmark layout:
  Pass `--vanilla-preset` for the unified benchmark driver layout: world (0, 0) origin,
  `--tp-radius 400.0`, y=160, creative, `--init-timeout 60`, `max_players=32`,
  `spawn_mobs`/`do_mob_spawning=false`, `advance_time=false`, `time set 6000`
  before logins, probe every 10th step, `CLIENT_TICK_END` for every client per
  step, 6 borders @ 2.0 b/t, 1.0s trailing pump, and exact 4.000s primary cap.

Offline checks:
  python3 tools/perf_v2_bench.py --self-test
"""

from __future__ import annotations

import argparse
from collections import deque
import copy
import json
import math
import os
import re
import selectors
import shutil
import socket
import struct
import sys
import tempfile
import threading
import time
from typing import Any, Callable, Optional
import zlib

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage2_e2e as s2  # noqa: E402

DEFAULT_BIN = "/tmp/xb-perf-baseline"
DEFAULT_VANILLA_DATA = os.environ.get(
    "XB_VANILLA_DATA",
    os.path.join(s2.REPO_ROOT, "vanilla-data")
    if os.path.isdir(os.path.join(s2.REPO_ROOT, "vanilla-data"))
    else os.path.normpath(os.path.join(s2.REPO_ROOT, "..", "beichen", "beichenmc", "vanilla-data")),
)
DEFAULT_SEED = 424242
DEFAULT_GENERATOR = "vanilla"
DEFAULT_VD = 6
DEFAULT_PORT_BASE = 31000
DEFAULT_PORT_SPAN = 200
DEFAULT_RCON_PASSWORD = "xb_perf_v2_rcon"
HISTORICAL_VANILLA_CHUNKS_REF = 542
IDLE20_TARGET_MEAN_MS = 0.10
DEFAULT_STREAM_WINDOW_S = 4.0
DEFAULT_TRAILING_PUMP_S = 1.0
DEFAULT_IDLE_DURATION_S = 5.0
DEFAULT_IDLE_SETTLE_QUIET_S = 2.0
DEFAULT_IDLE_SETTLE_TIMEOUT_S = 30.0
MIN_IDLE_ROLLING_TICKS = 64
MAX_ERROR_SAMPLES = 10

PLAY_SB_CLIENT_TICK_END = 13
PLAY_CB_DISGUISED_CHAT = 34
PLAY_CB_PLAYER_CHAT = 67
PLAY_SB_PLAYER_ABILITIES = 39

XB_TPS_RE = re.compile(
    r"TPS:\s*([-+]?\d+(?:\.\d+)?)\s*\("
    r"tick=(\d+),\s*"
    r"mspt=([-+]?\d+(?:\.\d+)?)ms,\s*"
    r"mean=([-+]?\d+(?:\.\d+)?)ms,\s*"
    r"p50=([-+]?\d+(?:\.\d+)?)ms,\s*"
    r"p95=([-+]?\d+(?:\.\d+)?)ms,\s*"
    r"p99=([-+]?\d+(?:\.\d+)?)ms,\s*"
    r"n=(\d+)\)",
    re.IGNORECASE,
)
VANILLA_TICK_AVG_RE = re.compile(
    r"Average\s+(?:tick\s+time|time\s+per\s+tick):\s*([-+]?\d+(?:\.\d+)?)\s*ms",
    re.IGNORECASE,
)
VANILLA_TICK_PCTS_RE = re.compile(
    r"P50:\s*([-+]?\d+(?:\.\d+)?)\s*ms.*?P95:\s*([-+]?\d+(?:\.\d+)?)\s*ms.*?P99:\s*([-+]?\d+(?:\.\d+)?)\s*ms",
    re.IGNORECASE | re.DOTALL,
)
GAMETIME_RE = re.compile(r"(?:The time is\s+|gametime\D*)(\d+)", re.IGNORECASE)
COUNT_RE = re.compile(r"count[:=\s]+(\d+)", re.IGNORECASE)
PROC_MEM_RE = re.compile(r"^(VmRSS|VmHWM):\s*(\d+)\s*kB\s*$")
MC_FMT_RE = re.compile(r"\u00a7[0-9a-fk-or]", re.IGNORECASE)


# ---------------------------------------------------------------------------
# Telemetry & Parsing Helpers
# ---------------------------------------------------------------------------


def strip_mc_fmt(text: str) -> str:
    return MC_FMT_RE.sub("", text)


def compute_percentiles(samples: list[float]) -> dict[str, Optional[float]]:
    if not samples:
        return {"count": 0, "mean": None, "p50": None, "p95": None, "p99": None, "min": None, "max": None}
    s = sorted(samples)
    n = len(s)

    def pct(p: float) -> float:
        idx = (n - 1) * p
        lo = int(math.floor(idx))
        hi = min(n - 1, lo + 1)
        frac = idx - lo
        return s[lo] + (s[hi] - s[lo]) * frac

    return {
        "count": n,
        "mean": round(sum(s) / n, 3),
        "p50": round(pct(0.50), 3),
        "p95": round(pct(0.95), 3),
        "p99": round(pct(0.99), 3),
        "min": round(s[0], 3),
        "max": round(s[-1], 3),
    }


def parse_xbeichen_tps(text: str) -> dict[str, Optional[float]]:
    """Parse XBeichen `tps` output (or Vanilla `tick query` fallback)."""
    m = XB_TPS_RE.search(text)
    if m:
        return {
            "tps": float(m.group(1)),
            "tick": float(int(m.group(2))),
            "mspt_last": float(m.group(3)),
            "mean": float(m.group(4)),
            "p50": float(m.group(5)),
            "p95": float(m.group(6)),
            "p99": float(m.group(7)),
            "n": float(int(m.group(8))),
        }
    out: dict[str, Optional[float]] = {
        "tps": None,
        "tick": None,
        "mspt_last": None,
        "mean": None,
        "p50": None,
        "p95": None,
        "p99": None,
        "n": None,
    }
    m_avg = VANILLA_TICK_AVG_RE.search(text)
    if m_avg:
        out["mean"] = float(m_avg.group(1))
        out["tps"] = min(20.0, 1000.0 / out["mean"]) if out["mean"] > 0.0 else 20.0
    m_pct = VANILLA_TICK_PCTS_RE.search(text)
    if m_pct:
        out["p50"] = float(m_pct.group(1))
        out["p95"] = float(m_pct.group(2))
        out["p99"] = float(m_pct.group(3))
    return out


def parse_gametime(text: str) -> Optional[int]:
    m = GAMETIME_RE.search(text)
    if m:
        return int(m.group(1))
    m2 = re.search(r"(\d+)", text)
    return int(m2.group(1)) if m2 else None


def parse_entity_count(text: str) -> Optional[int]:
    m = COUNT_RE.search(text)
    if m:
        return int(m.group(1))
    if "test failed" in text.lower():
        return 0
    return None


def parse_proc_mem_status(text: str) -> tuple[Optional[float], Optional[float]]:
    rss_kb: Optional[int] = None
    hwm_kb: Optional[int] = None
    for line in text.splitlines():
        m = PROC_MEM_RE.match(line.strip())
        if m:
            if m.group(1) == "VmRSS":
                rss_kb = int(m.group(2))
            elif m.group(1) == "VmHWM":
                hwm_kb = int(m.group(2))
    return (
        rss_kb / 1024.0 if rss_kb is not None else None,
        hwm_kb / 1024.0 if hwm_kb is not None else None,
    )


def read_proc_mem_mib(pid: int) -> tuple[Optional[float], Optional[float]]:
    try:
        with open(f"/proc/{pid}/status", "r", encoding="utf-8") as fh:
            return parse_proc_mem_status(fh.read())
    except OSError:
        return None, None


def read_proc_cpu_s(pid: int) -> Optional[float]:
    try:
        with open(f"/proc/{pid}/stat", "r", encoding="utf-8") as fh:
            raw = fh.read()
        rparen = raw.rfind(")")
        if rparen < 0:
            return None
        fields = raw[rparen + 2 :].split()
        utime = int(fields[11])
        stime = int(fields[12])
        hz = os.sysconf(os.sysconf_names["SC_CLK_TCK"])
        return (utime + stime) / float(hz)
    except (OSError, IndexError, ValueError):
        return None


def file_size_mib(path: str) -> Optional[float]:
    try:
        return os.path.getsize(path) / (1024.0 * 1024.0)
    except OSError:
        return None


def expected_chunk_ring(view_distance: int) -> int:
    side = 2 * view_distance + 1
    return side * side


def _packed_long_count(bits: int, entry_count: int) -> int:
    values_per_long = 64 // bits
    return (entry_count + values_per_long - 1) // values_per_long


def _parse_paletted_container_strict(r: s2.PacketReader, is_block: bool) -> dict[str, Any]:
    """Strictly parse MC 26.4/26.4.1 (protocol 778/779) paletted container.

    Both block states and biomes encode 4,096 (16x16x16) entries with:
      - bits == 0      : SingleValue (VarInt value, no longs)
      - 1 <= bits <= 8 : Indirect (VarInt palette_len, VarInt entries, fixed longs)
      - 9 <= bits <= 32: Direct/Global (no palette, fixed longs)

    Unlike `stage2_e2e._parse_paletted_container` (which treated biome bits 4..8
    as Direct), this matches both XBeichen and BeichenMC 26.4/26.4.1 codecs.
    """
    kind = "blocks" if is_block else "biomes"
    bits = r.read_u8()
    if bits == 0:
        val = r.read_varint()
        if val < 0:
            raise s2.E2EError(f"{kind} single palette value negative: {val}")
        return {"mode": "single", "bits": 0, "value": val}
    if 1 <= bits <= 8:
        palette_len = r.read_varint()
        max_palette = 1 << bits
        if palette_len <= 0 or palette_len > max_palette:
            raise s2.E2EError(
                f"{kind} indirect palette_len {palette_len} out of range 1..={max_palette} for bits={bits}"
            )
        palette: list[int] = []
        for _ in range(palette_len):
            entry = r.read_varint()
            if entry < 0:
                raise s2.E2EError(f"{kind} indirect palette entry negative: {entry}")
            palette.append(entry)
        longs = _packed_long_count(bits, 4096)
        r.read_bytes(longs * 8)
        return {
            "mode": "indirect",
            "bits": bits,
            "palette_len": palette_len,
            "palette": palette,
            "longs": longs,
        }
    if 9 <= bits <= 32:
        longs = _packed_long_count(bits, 4096)
        r.read_bytes(longs * 8)
        return {"mode": "direct", "bits": bits, "longs": longs}
    raise s2.E2EError(f"{kind} invalid paletted container bits={bits}")


def parse_level_chunk_with_light_strict(
    payload: bytes,
    expected_sections: int = s2.OVERWORLD_SECTIONS,
) -> dict[str, Any]:
    """Strictly parse and validate MC 26.4/26.4.1 (protocol 778/779) LevelChunkWithLight."""
    r = s2.PacketReader(payload)
    chunk_x = r.read_i32_be()
    chunk_z = r.read_i32_be()

    hm_count = r.read_varint()
    if hm_count < 0 or hm_count > 16:
        raise s2.E2EError(f"chunk ({chunk_x},{chunk_z}): invalid heightmap count {hm_count}")
    heightmaps: list[tuple[int, int]] = []
    for _ in range(hm_count):
        hm_type = r.read_varint()
        long_count = r.read_varint()
        if long_count < 0 or long_count > 128:
            raise s2.E2EError(
                f"chunk ({chunk_x},{chunk_z}): invalid heightmap long_count {long_count}"
            )
        r.read_bytes(long_count * 8)
        heightmaps.append((hm_type, long_count))

    sections_byte_len = r.read_varint()
    if sections_byte_len < 0:
        raise s2.E2EError(f"chunk ({chunk_x},{chunk_z}): negative sections_byte_len")
    sec_bytes = r.read_bytes(sections_byte_len)
    sr = s2.PacketReader(sec_bytes)
    sections = []
    for _ in range(expected_sections):
        non_empty = sr.read_u16_be()
        fluid_count = sr.read_u16_be()
        if non_empty > 4096 or fluid_count > 4096:
            raise s2.E2EError(
                f"chunk ({chunk_x},{chunk_z}): invalid section counts non_empty={non_empty} fluid={fluid_count}"
            )
        blocks = _parse_paletted_container_strict(sr, is_block=True)
        biomes = _parse_paletted_container_strict(sr, is_block=False)
        sections.append((non_empty, fluid_count, blocks, biomes))
    if sr.remaining() != 0:
        raise s2.E2EError(
            f"chunk ({chunk_x},{chunk_z}): {sr.remaining()} trailing bytes in section buffer"
        )

    be_count = r.read_varint()
    if be_count < 0 or be_count > 65536:
        raise s2.E2EError(f"chunk ({chunk_x},{chunk_z}): invalid block entity count {be_count}")
    for _ in range(be_count):
        _packed_xz = r.read_u8()
        _y = r.read_i16_be()
        _be_type = r.read_varint()
        _nbt = r.read_nbt_network_tag()

    sky_mask = r.read_bitset()
    block_mask = r.read_bitset()
    empty_sky_mask = r.read_bitset()
    empty_block_mask = r.read_bitset()

    sky_mask_int = int.from_bytes(sky_mask, "little")
    block_mask_int = int.from_bytes(block_mask, "little")
    empty_sky_int = int.from_bytes(empty_sky_mask, "little")
    empty_block_int = int.from_bytes(empty_block_mask, "little")
    if (sky_mask_int & empty_sky_int) != 0:
        raise s2.E2EError(
            f"chunk ({chunk_x},{chunk_z}): overlapping sky_mask and empty_sky_mask"
        )
    if (block_mask_int & empty_block_int) != 0:
        raise s2.E2EError(
            f"chunk ({chunk_x},{chunk_z}): overlapping block_mask and empty_block_mask"
        )

    max_light_sections = expected_sections + 2
    sky_light_count = r.read_varint()
    if sky_light_count < 0 or sky_light_count > max_light_sections:
        raise s2.E2EError(
            f"chunk ({chunk_x},{chunk_z}): invalid sky_light_count {sky_light_count}"
        )
    if sky_mask_int.bit_count() != sky_light_count:
        raise s2.E2EError(
            f"chunk ({chunk_x},{chunk_z}): sky_mask popcount {sky_mask_int.bit_count()} != sky_light_count {sky_light_count}"
        )
    for _ in range(sky_light_count):
        arr = r.read_byte_array()
        if len(arr) != s2.LIGHT_LAYER_BYTES:
            raise s2.E2EError(
                f"chunk ({chunk_x},{chunk_z}): sky light array len {len(arr)} != {s2.LIGHT_LAYER_BYTES}"
            )

    block_light_count = r.read_varint()
    if block_light_count < 0 or block_light_count > max_light_sections:
        raise s2.E2EError(
            f"chunk ({chunk_x},{chunk_z}): invalid block_light_count {block_light_count}"
        )
    if block_mask_int.bit_count() != block_light_count:
        raise s2.E2EError(
            f"chunk ({chunk_x},{chunk_z}): block_mask popcount {block_mask_int.bit_count()} != block_light_count {block_light_count}"
        )
    for _ in range(block_light_count):
        arr = r.read_byte_array()
        if len(arr) != s2.LIGHT_LAYER_BYTES:
            raise s2.E2EError(
                f"chunk ({chunk_x},{chunk_z}): block light array len {len(arr)} != {s2.LIGHT_LAYER_BYTES}"
            )

    if r.remaining() != 0:
        raise s2.E2EError(
            f"chunk ({chunk_x},{chunk_z}): {r.remaining()} trailing bytes in LevelChunkWithLight"
        )

    return {
        "x": chunk_x,
        "z": chunk_z,
        "heightmaps": heightmaps,
        "section_count": len(sections),
        "sections_byte_len": sections_byte_len,
        "block_entity_count": be_count,
        "sky_mask": sky_mask,
        "block_mask": block_mask,
        "empty_sky_mask": empty_sky_mask,
        "empty_block_mask": empty_block_mask,
        "sky_light_count": sky_light_count,
        "block_light_count": block_light_count,
    }


def resolve_stream_profile(args: argparse.Namespace) -> dict[str, Any]:
    """Return resolved stream20/idle20 layout settings recorded verbatim in JSON."""
    players = args.players
    vp = bool(args.vanilla_preset)
    max_players = args.max_players if args.max_players is not None else (max(32, players) if vp else max(20, players + 8))
    return {
        "profile": "vanilla-preset" if vp else "default",
        "vanilla_preset": vp,
        "players": players,
        "vd": args.vd,
        "ring_target": expected_chunk_ring(args.vd),
        "seed": args.seed,
        "generator": args.generator,
        "threads": args.threads,
        "max_players": max_players,
        "tp_origin": args.tp_origin,
        "tp_radius": args.tp_radius,
        "tp_y": args.tp_y,
        "gamemode": "creative",
        "init_timeout": args.init_timeout,
        "borders": args.borders,
        "speed_bpt": args.speed,
        "probe_every_steps": args.probe_every_steps,
        "disable_mob_spawning": bool(args.disable_mob_spawning),
        "time_set": args.time_set,
        "tick_end_when_done": bool(args.tick_end_when_done),
        "stream_window_s": args.stream_window_s,
        "trailing_pump_s": args.trailing_pump_s,
        "idle_duration_s": args.idle_duration,
        "idle_settle_quiet_s": args.idle_settle_quiet_s,
        "idle_settle_timeout_s": args.idle_settle_timeout,
        "idle_tick_end": bool(args.idle_tick_end),
        "historical_chunks_ref": args.historical_chunks_ref,
        "taskset_server": args.taskset_server,
        "taskset_1c": args.taskset_1c,
        "extra_args": list(args.extra_arg or []),
        "cli_argv": list(getattr(args, "_cli_argv", [])),
    }


# ---------------------------------------------------------------------------
# Port & Process Management
# ---------------------------------------------------------------------------


def pick_free_ports(count: int, port_base: int, span: int = DEFAULT_PORT_SPAN) -> list[int]:
    ports: list[int] = []
    socks: list[socket.socket] = []
    try:
        for p in range(port_base, port_base + span):
            s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                s.bind(("127.0.0.1", p))
                ports.append(p)
                socks.append(s)
                if len(ports) == count:
                    return ports
            except OSError:
                s.close()
        raise RuntimeError(f"Could not find {count} free ports in {port_base}..{port_base + span - 1}")
    finally:
        for s in socks:
            s.close()


def build_server_cmd(
    binary: str,
    work_dir: str,
    world_dir: str,
    *,
    port: int,
    rcon_port: int,
    rcon_password: str,
    vanilla_data: str,
    generator: str,
    seed: int,
    view_distance: int,
    threads: int,
    max_players: int,
    compression: int = 256,
    taskset_cpus: Optional[str] = None,
    extra_args: Optional[list[str]] = None,
) -> list[str]:
    cmd: list[str] = []
    if taskset_cpus:
        taskset_bin = shutil.which("taskset")
        if taskset_bin:
            cmd.extend([taskset_bin, "-c", taskset_cpus])
    cmd.extend(
        [
            binary,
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
            "--vanilla-data",
            vanilla_data,
            "--generator",
            generator,
            "--seed",
            str(seed),
            "--threads",
            str(threads),
            "--accept-eula",
        ]
    )
    if extra_args:
        cmd.extend(extra_args)
    return cmd


class ServerHandle:
    """Wraps ManagedProcess with precise cold-boot wall/CPU measurement."""

    def __init__(
        self,
        cmd: list[str],
        *,
        cwd: Optional[str] = None,
        ready_timeout: float = 60.0,
    ) -> None:
        self.cmd = cmd
        self.t_start = time.monotonic()
        self.mp = s2.ManagedProcess(cmd, cwd=cwd, ready_regex=s2.READY_RE, label="xbeichen")
        self.ready_match = self.mp.wait_ready(timeout=ready_timeout)
        self.boot_ms = (time.monotonic() - self.t_start) * 1000.0
        self.boot_cpu_s = read_proc_cpu_s(self.mp.proc.pid)
        self.idle_rss_mib, self.idle_hwm_mib = read_proc_mem_mib(self.mp.proc.pid)
        self.game_port = int(self.ready_match.group(1))
        self.rcon_port = int(self.ready_match.group(2))

    @property
    def pid(self) -> int:
        return self.mp.proc.pid

    def stop_clean(self, rcon: Optional[s2.RconClient], timeout: float = 10.0) -> None:
        if rcon is not None:
            try:
                rcon.exec("stop", timeout=5.0)
            except Exception:
                pass
            try:
                self.mp.wait_exit(timeout=timeout)
                return
            except Exception:
                pass
        self.mp.stop(timeout=5.0)


def connect_rcon_retry(port: int, password: str, timeout: float = 15.0) -> s2.RconClient:
    deadline = time.monotonic() + timeout
    last_err: Optional[Exception] = None
    while time.monotonic() < deadline:
        rc: Optional[s2.RconClient] = None
        try:
            rc = s2.RconClient("127.0.0.1", port, timeout=5.0)
            rc.auth(password, timeout=5.0)
            return rc
        except Exception as e:
            last_err = e
            if rc is not None:
                rc.close()
            time.sleep(0.05)
    raise RuntimeError(f"RCON connect failed on port {port}: {last_err}")


def detect_protocol(port: int, fallback: int = 779, timeout: float = 5.0) -> tuple[int, str]:
    for try_proto in (779, 778, fallback, 0):
        c: Optional[s2.MCClient] = None
        try:
            c = s2.MCClient("127.0.0.1", port, "PerfPing", timeout=timeout)
            c.send_handshake(try_proto, s2.INTENT_STATUS)
            c.send(s2.STATUS_SB_STATUS_REQUEST, b"")
            pkt_id, payload = c.recv_packet(timeout=timeout)
            if pkt_id != s2.STATUS_CB_STATUS_RESPONSE:
                continue
            status = json.loads(s2.PacketReader(payload).read_str())
            ver = status.get("version", {}) if isinstance(status, dict) else {}
            if isinstance(ver.get("protocol"), int):
                return int(ver["protocol"]), str(ver.get("name", ""))
        except Exception:
            continue
        finally:
            if c is not None:
                c.close()
    return fallback, ""


# ---------------------------------------------------------------------------
# Selector-Driven MC 26.4 Client Fleet
# ---------------------------------------------------------------------------


class PerfClient(s2.MCClient):
    """MC 26.4 client supporting non-blocking selector-driven pumping."""

    def __init__(
        self,
        host: str,
        port: int,
        name: str,
        *,
        protocol_version: int = 779,
        view_distance: int = DEFAULT_VD,
        timeout: float = 15.0,
    ) -> None:
        super().__init__(host, port, name, timeout=timeout)
        self.protocol_version = protocol_version
        self.view_distance = view_distance
        self.strict_chunks = 0
        self.raw_chunks = 0
        self.chunks_received_total = 0
        self.parse_errors = 0
        self.parse_error_samples: list[str] = []
        self.protocol_errors = 0
        self.protocol_error_samples: list[str] = []
        self.init_duplicates = 0
        self._loaded_strict_coords: set[tuple[int, int]] = set()
        self.chunk_centers: list[tuple[int, int]] = []
        self.forgotten_chunks: set[tuple[int, int]] = set()
        self.forget_events = 0
        self.chat_events: deque[tuple[float, str]] = deque(maxlen=256)
        self.last_pos: tuple[float, float, float] = (0.5, 64.0, 0.5)
        self.tp_count = 0
        self.disconnect_reason: Optional[str] = None
        self._send_lock = threading.Lock()
        self.last_center: Optional[tuple[int, int]] = None
        # Settle tracking (for idle20)
        self._settle_tracking = False
        self.settle_chunk_packets = 0
        self.settle_center_packets = 0
        self.settle_forget_packets = 0
        # Windowed audit tracking (monotonic 4.000s cap + full walk+trailing pump)
        self._win_4s_active = False
        self._win_full_active = False
        self._win_t0 = 0.0
        self._win_cap_deadline = 0.0
        self._win_init_strict_coords: set[tuple[int, int]] = set()
        self._win_strict_path_bounds: Optional[tuple[int, int, int, int]] = None
        self._reset_window_metrics()

    def _reset_window_metrics(self) -> None:
        self.win4s_chunks_total = 0
        self.win4s_strict_total = 0
        self.win4s_raw_total = 0
        self.win4s_parse_errors = 0
        self.win4s_centers_delta = 0
        self.win4s_forget_events = 0
        self.win4s_strict_unique: set[tuple[int, int]] = set()
        self.win4s_strict_new_unique: set[tuple[int, int]] = set()
        self.win4s_strict_dup_unforgotten = 0
        self.win4s_strict_resent_init = 0
        self.win4s_strict_resent_after_forget = 0
        self.win4s_strict_outside_vd_plus_1 = 0
        self.win4s_last_strict_elapsed_s: Optional[float] = None
        self.win4s_overrun_chunks_after_cap = 0
        self.win4s_overrun_strict_after_cap = 0
        self.win4s_overrun_first_elapsed_s: Optional[float] = None
        self._win4s_forgotten_coords: set[tuple[int, int]] = set()
        self.win_full_strict_unique: set[tuple[int, int]] = set()
        self.win_full_strict_new_unique: set[tuple[int, int]] = set()
        self.win_full_strict_dup_unforgotten = 0
        self.win_full_strict_resent_init = 0
        self.win_full_strict_resent_after_forget = 0
        self.win_full_strict_outside_vd_plus_1 = 0
        self._win_full_forgotten_coords: set[tuple[int, int]] = set()

    def strict_loaded_count(self) -> int:
        return len(self._loaded_strict_coords)

    def start_window(self, t_win0: float, t_cap_deadline: float, start_cx: int, start_cz: int) -> None:
        self._reset_window_metrics()
        self._win_init_strict_coords = set(self._loaded_strict_coords)
        self._win_strict_path_bounds = (start_cx, start_cx, start_cz, start_cz)
        self._win_t0 = t_win0
        self._win_cap_deadline = t_cap_deadline
        self._win_4s_active = True
        self._win_full_active = True

    def expand_path_bounds(self, cx: int, cz: int) -> None:
        b = self._win_strict_path_bounds
        if b is None:
            self._win_strict_path_bounds = (cx, cx, cz, cz)
            return
        self._win_strict_path_bounds = (min(b[0], cx), max(b[1], cx), min(b[2], cz), max(b[3], cz))

    def seal_4s_window(self) -> None:
        self._win_4s_active = False

    def end_full_window(self) -> None:
        self._win_full_active = False

    def set_settle_tracking(self, enabled: bool) -> None:
        self._settle_tracking = enabled
        self.reset_settle_counters()

    def reset_settle_counters(self) -> None:
        self.settle_chunk_packets = 0
        self.settle_center_packets = 0
        self.settle_forget_packets = 0

    def settle_activity_count(self) -> int:
        return self.settle_chunk_packets + self.settle_center_packets + self.settle_forget_packets

    def _is_within_vd_plus_1_of_path(self, cx: int, cz: int) -> bool:
        b = self._win_strict_path_bounds
        if b is None:
            return True
        pad = self.view_distance + 1
        return (b[0] - pad <= cx <= b[1] + pad) and (b[2] - pad <= cz <= b[3] + pad)

    def _record_window_strict_chunk(self, coord: tuple[int, int], now: float, *, in_4s: bool, in_full: bool) -> None:
        in_init = coord in self._win_init_strict_coords
        in_bounds = self._is_within_vd_plus_1_of_path(coord[0], coord[1])
        if in_4s:
            self.win4s_strict_total += 1
            self.win4s_last_strict_elapsed_s = now - self._win_t0
            if not in_bounds:
                self.win4s_strict_outside_vd_plus_1 += 1
            if coord not in self.win4s_strict_unique:
                self.win4s_strict_unique.add(coord)
                if not in_init:
                    self.win4s_strict_new_unique.add(coord)
                else:
                    self.win4s_strict_resent_init += 1
                    if coord in self._win4s_forgotten_coords:
                        self.win4s_strict_resent_after_forget += 1
                        self._win4s_forgotten_coords.discard(coord)
                    else:
                        self.win4s_strict_dup_unforgotten += 1
            else:
                if in_init:
                    self.win4s_strict_resent_init += 1
                if coord in self._win4s_forgotten_coords:
                    self.win4s_strict_resent_after_forget += 1
                    self._win4s_forgotten_coords.discard(coord)
                else:
                    self.win4s_strict_dup_unforgotten += 1
        if in_full:
            if not in_bounds:
                self.win_full_strict_outside_vd_plus_1 += 1
            if coord not in self.win_full_strict_unique:
                self.win_full_strict_unique.add(coord)
                if not in_init:
                    self.win_full_strict_new_unique.add(coord)
                else:
                    self.win_full_strict_resent_init += 1
                    if coord in self._win_full_forgotten_coords:
                        self.win_full_strict_resent_after_forget += 1
                        self._win_full_forgotten_coords.discard(coord)
                    else:
                        self.win_full_strict_dup_unforgotten += 1
            else:
                if in_init:
                    self.win_full_strict_resent_init += 1
                if coord in self._win_full_forgotten_coords:
                    self.win_full_strict_resent_after_forget += 1
                    self._win_full_forgotten_coords.discard(coord)
                else:
                    self.win_full_strict_dup_unforgotten += 1

    def _record_parse_error(self, msg: str) -> None:
        self.parse_errors += 1
        if len(self.parse_error_samples) < MAX_ERROR_SAMPLES:
            self.parse_error_samples.append(f"{self.name}: {msg}")

    def _record_protocol_error(self, msg: str) -> None:
        self.protocol_errors += 1
        if len(self.protocol_error_samples) < MAX_ERROR_SAMPLES:
            self.protocol_error_samples.append(f"{self.name}: {msg}")

    def send_handshake(self, protocol: int, next_state: int, host: str = "127.0.0.1") -> None:
        eff = self.protocol_version if next_state == s2.INTENT_LOGIN else protocol
        super().send_handshake(eff, next_state, host=host)

    def send_client_information(self, view_distance: Optional[int] = None) -> None:
        vd = self.view_distance if view_distance is None else view_distance
        w = s2.PacketWriter()
        w.write_str("en_us")
        w.write_i8(vd)
        w.write_varint(0)
        w.write_bool(True)
        w.write_u8(0x7F)
        w.write_varint(1)
        w.write_bool(False)
        w.write_bool(True)
        w.write_varint(0)
        self.send(s2.CONFIG_SB_CLIENT_INFORMATION, w.to_bytes())

    def complete_configuration(
        self, echo_known_packs: bool = True, timeout: float = 20.0
    ) -> None:
        self.send_client_information(self.view_distance)
        super().complete_configuration(echo_known_packs=echo_known_packs, timeout=timeout)

    def send(self, packet_id: int, payload: bytes = b"") -> None:
        frame = s2.frame_packet(packet_id, payload, self.compression_threshold)
        with self._send_lock:
            self.sock.sendall(frame)

    def send_client_tick_end(self) -> None:
        self.send(PLAY_SB_CLIENT_TICK_END, b"")

    def send_move_pos(self, x: float, y: float, z: float, on_ground: bool = False) -> None:
        w = s2.PacketWriter()
        w.write_f64_be(x)
        w.write_f64_be(y)
        w.write_f64_be(z)
        w.write_u8(1 if on_ground else 0)
        self.send(s2.PLAY_SB_MOVE_PLAYER_POS, w.to_bytes())
        self.send_client_tick_end()
        self.last_pos = (x, y, z)

    def send_flying_abilities(self, flying: bool = True) -> None:
        w = s2.PacketWriter()
        w.write_u8(0x02 if flying else 0x00)
        self.send(PLAY_SB_PLAYER_ABILITIES, w.to_bytes())

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        now = time.monotonic()
        st = self.play
        in_4s = self._win_4s_active and now <= self._win_cap_deadline
        after_4s_cap = (self._win_4s_active or self._win_full_active) and now > self._win_cap_deadline
        in_full = self._win_full_active

        if pkt_id == s2.PLAY_CB_DISCONNECT:
            r = s2.PacketReader(payload)
            tag = r.read_nbt_network_tag()
            self.disconnect_reason = s2.text_component_plain(tag) or repr(tag)
            return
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
            self.chunks_received_total += 1
            if self._settle_tracking:
                self.settle_chunk_packets += 1
            if in_4s:
                self.win4s_chunks_total += 1
            elif after_4s_cap:
                self.win4s_overrun_chunks_after_cap += 1
            try:
                parsed = parse_level_chunk_with_light_strict(
                    payload, expected_sections=s2.OVERWORLD_SECTIONS
                )
                coord = (parsed["x"], parsed["z"])
                self.strict_chunks += 1
                if not in_full and not self._win_4s_active and coord in self._loaded_strict_coords:
                    self.init_duplicates += 1
                self._loaded_strict_coords.add(coord)
                st.chunks[coord] = True
                if in_4s or in_full:
                    self._record_window_strict_chunk(coord, now, in_4s=in_4s, in_full=in_full)
                if after_4s_cap:
                    self.win4s_overrun_strict_after_cap += 1
                    if self.win4s_overrun_first_elapsed_s is None:
                        self.win4s_overrun_first_elapsed_s = now - self._win_t0
            except Exception as exc:
                if len(payload) >= 8:
                    cx, cz = struct.unpack_from(">ii", payload, 0)
                    coord = (cx, cz)
                    self._loaded_strict_coords.discard(coord)
                    st.chunks[coord] = False
                self.raw_chunks += 1
                if in_4s:
                    self.win4s_raw_total += 1
                    self.win4s_parse_errors += 1
                self._record_parse_error(str(exc))
            return
        if pkt_id == s2.PLAY_CB_SET_CHUNK_CACHE_CENTER:
            r = s2.PacketReader(payload)
            cx = r.read_varint()
            cz = r.read_varint()
            st.saw_chunk_center = True
            self.last_center = (cx, cz)
            self.chunk_centers.append((cx, cz))
            if self._settle_tracking:
                self.settle_center_packets += 1
            if in_4s:
                self.win4s_centers_delta += 1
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
            coord = (cx, cz)
            self.forget_events += 1
            self.forgotten_chunks.add(coord)
            self._loaded_strict_coords.discard(coord)
            st.chunks.pop(coord, None)
            if self._settle_tracking:
                self.settle_forget_packets += 1
            if in_4s:
                self.win4s_forget_events += 1
                self._win4s_forgotten_coords.add(coord)
            if in_full:
                self._win_full_forgotten_coords.add(coord)
            return
        if pkt_id == s2.PLAY_CB_PLAYER_POSITION:
            pos = s2.parse_player_position(payload)
            st.player_position = pos
            self.last_pos = (pos["x"], pos["y"], pos["z"])
            self.tp_count += 1
            self.send_accept_teleport(
                pos["teleport_id"], pos["x"], pos["y"], pos["z"], pos["y_rot"], pos["x_rot"]
            )
            self.send_player_loaded()
            return
        if pkt_id == s2.PLAY_CB_SYSTEM_CHAT:
            txt, _overlay = s2.parse_system_chat(payload)
            self.chat_events.append((now, strip_mc_fmt(txt)))
            return
        if pkt_id == PLAY_CB_PLAYER_CHAT:
            try:
                txt, _overlay = s2.parse_player_chat(payload)
            except Exception:
                txt = payload.decode("utf-8", errors="ignore")
            self.chat_events.append((now, strip_mc_fmt(txt)))
            return
        if pkt_id == PLAY_CB_DISGUISED_CHAT:
            try:
                txt, _overlay = s2.parse_disguised_chat(payload)
            except Exception:
                txt = payload.decode("utf-8", errors="ignore")
            self.chat_events.append((now, strip_mc_fmt(txt)))
            return
        if pkt_id == s2.PLAY_CB_LOGIN:
            try:
                info = s2.parse_login_play(payload)
                st.login_data = info
                st.player_id = info["player_id"]
            except Exception:
                if len(payload) >= 4:
                    (pid,) = struct.unpack_from(">i", payload, 0)
                    st.player_id = pid
                    st.login_data = {"player_id": pid, "strict": False}
            return

    def drain_nonblocking(self) -> None:
        while True:
            try:
                data = self.sock.recv(131072)
            except BlockingIOError:
                break
            except socket.timeout:
                break
            if not data:
                if self.disconnect_reason is None:
                    self.disconnect_reason = "EOF"
                break
            self.buf.extend(data)
            while True:
                try:
                    unframed = s2.try_unframe_packet(self.buf, self.compression_threshold)
                except (ValueError, EOFError, struct.error, zlib.error, s2.E2EError) as exc:
                    self._record_protocol_error(f"unframe: {exc}")
                    self.disconnect_reason = f"protocol error: {exc}"
                    return
                if unframed is None:
                    break
                pkt_id, payload, consumed = unframed
                del self.buf[:consumed]
                try:
                    self.handle_play_packet(pkt_id, payload)
                except (ValueError, EOFError, struct.error, zlib.error, s2.E2EError) as exc:
                    self._record_protocol_error(f"pkt_id={pkt_id}: {exc}")
                    self.disconnect_reason = f"protocol error (pkt_id={pkt_id}): {exc}"
                    return

    def find_chat_ts(self, tag: str, min_ts: Optional[float] = None) -> Optional[float]:
        for ts, txt in reversed(self.chat_events):
            if min_ts is not None and ts < min_ts:
                break
            if tag in txt:
                return ts
        return None


class FleetPump:
    """Drives N PerfClient sockets concurrently via a single selector."""

    def __init__(self) -> None:
        self.sel = selectors.DefaultSelector()
        self.clients: list[PerfClient] = []

    def add(self, client: PerfClient) -> None:
        client.sock.setblocking(False)
        self.sel.register(client.sock, selectors.EVENT_READ, client)
        self.clients.append(client)

    def pump_once(self, timeout: float = 0.005) -> None:
        events = self.sel.select(timeout=timeout)
        for key, _ in events:
            c: PerfClient = key.data
            try:
                c.drain_nonblocking()
            except OSError as e:
                c.disconnect_reason = f"OSError: {e}"
            if c.disconnect_reason is not None:
                try:
                    self.sel.unregister(c.sock)
                except Exception:
                    pass

    def pump_until(
        self,
        predicate: Callable[[], bool],
        timeout: float,
        *,
        on_tick: Optional[Callable[[], None]] = None,
    ) -> bool:
        deadline = time.monotonic() + timeout
        while True:
            if predicate():
                return True
            if on_tick is not None:
                on_tick()
            rem = deadline - time.monotonic()
            if rem <= 0.0:
                return predicate()
            self.pump_once(timeout=min(0.01, rem))

    def drain_all_now(self) -> None:
        for c in self.clients:
            if c.disconnect_reason is not None:
                continue
            try:
                c.drain_nonblocking()
            except OSError as e:
                c.disconnect_reason = f"OSError: {e}"
            if c.disconnect_reason is not None:
                try:
                    self.sel.unregister(c.sock)
                except Exception:
                    pass

    def pump_for(
        self,
        duration_s: float,
        *,
        on_deadline: Optional[Callable[[], None]] = None,
        deadline_at: Optional[float] = None,
    ) -> None:
        end_at = time.monotonic() + duration_s
        fired = False
        while True:
            now = time.monotonic()
            if on_deadline is not None and deadline_at is not None and not fired and now >= deadline_at:
                on_deadline()
                fired = True
            rem = end_at - now
            if rem <= 0.0:
                if on_deadline is not None and deadline_at is not None and not fired and now >= deadline_at:
                    on_deadline()
                return
            slice_s = min(0.01, rem)
            if on_deadline is not None and deadline_at is not None and not fired:
                to_dl = deadline_at - now
                if to_dl < slice_s:
                    slice_s = max(0.0, to_dl)
            if not self.sel.get_map():
                time.sleep(slice_s)
            else:
                self.pump_once(timeout=slice_s)

    def close(self) -> None:
        for c in self.clients:
            try:
                self.sel.unregister(c.sock)
            except Exception:
                pass
            c.close()
        self.sel.close()


# ---------------------------------------------------------------------------
# Benchmark Suites
# ---------------------------------------------------------------------------


def _sample_tps_and_rtt(
    rcon: s2.RconClient,
    primary: PerfClient,
    pump: FleetPump,
    tag: str,
    *,
    timeout: float = 5.0,
) -> tuple[Optional[float], Optional[dict[str, Optional[float]]]]:
    if primary.disconnect_reason is not None:
        tps_raw = rcon.exec("tps", timeout=timeout)
        return None, parse_xbeichen_tps(tps_raw)
    t0 = time.monotonic()
    rcon.exec(f"say {tag}", timeout=timeout)
    t_recv: Optional[float] = None
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline and primary.disconnect_reason is None:
        pump.pump_once(timeout=0.002)
        t_recv = primary.find_chat_ts(tag, min_ts=t0)
        if t_recv is not None:
            break
    rtt_ms = (t_recv - t0) * 1000.0 if t_recv is not None else None
    tps_raw = rcon.exec("tps", timeout=timeout)
    return rtt_ms, parse_xbeichen_tps(tps_raw)


def _send_gamerule_checked(rcon: s2.RconClient, candidates: list[str], value: str) -> str:
    last = ""
    for name in candidates:
        last = rcon.exec(f"gamerule {name} {value}", timeout=5.0)
        if "Incorrect" not in last and "Unknown" not in last:
            return f"{name}={value} ({last.strip()})"
    return f"FAILED({candidates}): {last.strip()}"


def run_suite_boot(args: argparse.Namespace, port_base: int) -> dict[str, Any]:
    bin_size = file_size_mib(args.bin)
    results: dict[str, Any] = {"binary": args.bin, "binary_size_mib": bin_size, "configs": []}
    for threads in (1, 4):
        trials: list[dict[str, Any]] = []
        cpus = args.taskset_1c if threads == 1 else args.taskset_server
        for t_idx in range(args.trials):
            p_game, p_rcon = pick_free_ports(2, port_base + (t_idx * 4) + (0 if threads == 1 else 20))
            with tempfile.TemporaryDirectory(prefix=f"xb-perf-boot-{threads}t-") as td:
                work_dir = os.path.join(td, "work")
                world_dir = os.path.join(td, "world")
                os.makedirs(work_dir, exist_ok=True)
                os.makedirs(world_dir, exist_ok=True)
                cmd = build_server_cmd(
                    args.bin,
                    work_dir,
                    world_dir,
                    port=p_game,
                    rcon_port=p_rcon,
                    rcon_password=DEFAULT_RCON_PASSWORD,
                    vanilla_data=args.vanilla_data,
                    generator=args.generator,
                    seed=args.seed,
                    view_distance=args.vd,
                    threads=threads,
                    max_players=20,
                    taskset_cpus=cpus,
                    extra_args=args.extra_arg,
                )
                srv = ServerHandle(cmd, ready_timeout=args.ready_timeout)
                rc: Optional[s2.RconClient] = None
                try:
                    rc = connect_rcon_retry(srv.rcon_port, DEFAULT_RCON_PASSWORD, timeout=15.0)
                    rss, hwm = read_proc_mem_mib(srv.pid)
                    trials.append(
                        {
                            "trial": t_idx + 1,
                            "boot_ms": round(srv.boot_ms, 2),
                            "boot_cpu_s": round(srv.boot_cpu_s, 3) if srv.boot_cpu_s is not None else None,
                            "idle_rss_mib": round(rss or srv.idle_rss_mib or 0.0, 2),
                            "idle_hwm_mib": round(hwm or srv.idle_hwm_mib or 0.0, 2),
                        }
                    )
                finally:
                    srv.stop_clean(rc)
                    if rc is not None:
                        rc.close()
        boots = [x["boot_ms"] for x in trials]
        results["configs"].append(
            {
                "threads": threads,
                "taskset": cpus,
                "trials": trials,
                "boot_ms_stats": compute_percentiles(boots),
                "idle_rss_mib_median": compute_percentiles([x["idle_rss_mib"] for x in trials])["p50"],
                "idle_hwm_mib_median": compute_percentiles([x["idle_hwm_mib"] for x in trials])["p50"],
                "boot_cpu_s_median": compute_percentiles(
                    [x["boot_cpu_s"] for x in trials if x["boot_cpu_s"] is not None]
                )["p50"],
            }
        )
    return results


def _setup_and_login_ring(
    args: argparse.Namespace,
    srv: ServerHandle,
    rcon: s2.RconClient,
    fleet: FleetPump,
    settings: dict[str, Any],
) -> dict[str, Any]:
    """Login all players, apply historical/normal pre-login rules, TP ring, wait strict prefill."""
    players = settings["players"]
    vd = settings["vd"]
    ring_target = settings["ring_target"]
    proto, ver_name = detect_protocol(srv.game_port)

    setup_commands: list[str] = []
    if settings["disable_mob_spawning"]:
        setup_commands.append(
            _send_gamerule_checked(rcon, ["spawn_mobs", "do_mob_spawning"], "false")
        )
    setup_commands.append(_send_gamerule_checked(rcon, ["advance_time"], "false"))
    if settings["time_set"] is not None and settings["time_set"] >= 0:
        ts_val = int(settings["time_set"])
        ts_resp = rcon.exec(f"time set {ts_val}", timeout=5.0)
        setup_commands.append(f"time set {ts_val} ({ts_resp.strip()})")

    t_join0 = time.monotonic()
    for i in range(players):
        name = f"Perf{i:02d}"
        c = PerfClient(
            "127.0.0.1",
            srv.game_port,
            name,
            protocol_version=proto,
            view_distance=vd,
            timeout=20.0,
        )
        c.complete_login(forwarding_secret=None, timeout=15.0)
        c.complete_configuration(echo_known_packs=True, timeout=20.0)
        fleet.add(c)
        spawned = fleet.pump_until(
            lambda cl=c: (
                (cl.play.login_data is not None and cl.play.player_position is not None)
                or cl.disconnect_reason is not None
            ),
            timeout=15.0,
        )
        if not spawned or c.disconnect_reason is not None:
            raise RuntimeError(
                f"Client {name} failed login/spawn: disconnect_reason={c.disconnect_reason}"
            )
    join_s = time.monotonic() - t_join0

    base_x = fleet.clients[0].last_pos[0]
    base_y = fleet.clients[0].last_pos[1]
    base_z = fleet.clients[0].last_pos[2]
    spawn_cx = int(math.floor(base_x / 16.0))
    spawn_cz = int(math.floor(base_z / 16.0))
    if settings["tp_origin"] == "world":
        origin_x = 0.0
        origin_z = 0.0
    else:
        origin_x = spawn_cx * 16.0 + 8.0
        origin_z = spawn_cz * 16.0 + 8.0

    tp_radius = float(settings["tp_radius"])
    tp_y = float(settings["tp_y"])
    tp_y_cmd = str(int(tp_y)) if tp_y == int(tp_y) else str(tp_y)

    bot_meta: list[dict[str, Any]] = []
    tp_before = [c.tp_count for c in fleet.clients]
    for i, c in enumerate(fleet.clients):
        theta = (2.0 * math.pi * i) / float(max(1, players))
        sx = round(origin_x + math.cos(theta) * tp_radius, 2)
        sz = round(origin_z + math.sin(theta) * tp_radius, 2)
        rcon.exec(f"gamemode creative {c.name}", timeout=5.0)
        rcon.exec(f"tp {c.name} {sx} {tp_y_cmd} {sz}", timeout=5.0)
        bot_meta.append(
            {
                "req_x": sx,
                "req_y": tp_y,
                "req_z": sz,
                "x": sx,
                "y": tp_y,
                "z": sz,
                "dx": math.cos(theta),
                "dz": math.sin(theta),
                "start_cx": int(math.floor(sx / 16.0)),
                "start_cz": int(math.floor(sz / 16.0)),
                "done": False,
            }
        )
        if (i + 1) % 4 == 0:
            fleet.pump_once(timeout=0.005)

    tp_wait_ok = fleet.pump_until(
        lambda: all(
            c.tp_count > tp_before[i] or c.disconnect_reason is not None
            for i, c in enumerate(fleet.clients)
        ),
        timeout=10.0,
    )
    tp_confirmed_count = sum(
        1 for i, c in enumerate(fleet.clients) if c.tp_count > tp_before[i] and c.disconnect_reason is None
    )
    tp_confirmed_all = bool(tp_wait_ok and tp_confirmed_count == players)
    tp_mismatches: list[str] = []
    for i, c in enumerate(fleet.clients):
        if c.disconnect_reason is None:
            try:
                c.send_flying_abilities(True)
            except OSError as exc:
                c.disconnect_reason = f"send OSError: {exc}"
                continue
            bot_meta[i]["x"], bot_meta[i]["y"], bot_meta[i]["z"] = c.last_pos
            bot_meta[i]["start_cx"] = int(math.floor(c.last_pos[0] / 16.0))
            bot_meta[i]["start_cz"] = int(math.floor(c.last_pos[2] / 16.0))
            if c.tp_count > tp_before[i]:
                dx = c.last_pos[0] - bot_meta[i]["req_x"]
                dy = abs(c.last_pos[1] - bot_meta[i]["req_y"])
                dz = c.last_pos[2] - bot_meta[i]["req_z"]
                if math.hypot(dx, dz) > 2.0 or dy > 2.0:
                    tp_mismatches.append(
                        f"{c.name}: req=({bot_meta[i]['req_x']},{bot_meta[i]['req_y']},{bot_meta[i]['req_z']}) "
                        f"got=({c.last_pos[0]:.2f},{c.last_pos[1]:.2f},{c.last_pos[2]:.2f})"
                    )

    t_wait0 = time.monotonic()
    fleet.pump_until(
        lambda: all(
            c.strict_loaded_count() >= ring_target or c.disconnect_reason is not None
            for c in fleet.clients
        ),
        timeout=settings["init_timeout"],
    )
    init_wait_s = time.monotonic() - t_wait0
    init_strict_counts = [c.strict_loaded_count() for c in fleet.clients]
    init_loaded_counts = [len(c.play.chunks) for c in fleet.clients]
    init_min = min(init_strict_counts) if init_strict_counts else 0
    init_max = max(init_strict_counts) if init_strict_counts else 0
    init_mean = sum(init_strict_counts) / float(len(init_strict_counts)) if init_strict_counts else 0.0
    init_full_n = sum(1 for n in init_strict_counts if n >= ring_target)
    init_raw_chunks = sum(c.raw_chunks for c in fleet.clients)
    init_parse_errors = sum(c.parse_errors for c in fleet.clients)
    init_duplicates = sum(c.init_duplicates for c in fleet.clients)
    init_protocol_errors = sum(c.protocol_errors for c in fleet.clients)
    disconnected = [c.name for c in fleet.clients if c.disconnect_reason is not None]
    disconnected_reasons = {
        c.name: c.disconnect_reason for c in fleet.clients if c.disconnect_reason is not None
    }
    init_all_full = (
        len(disconnected) == 0
        and init_full_n == players
        and init_parse_errors == 0
        and init_protocol_errors == 0
    )

    prefill_errors: list[str] = []
    if not tp_confirmed_all:
        prefill_errors.append(f"TP confirmation incomplete: {tp_confirmed_count}/{players}")
    if tp_mismatches:
        prefill_errors.append(f"TP position mismatches ({len(tp_mismatches)}): {tp_mismatches[:3]}")
    if disconnected:
        prefill_errors.append(f"Disconnected during init ({len(disconnected)}): {disconnected_reasons}")
    if init_full_n < players:
        deficits = [
            f"{c.name}={c.strict_loaded_count()}/{ring_target} (raw={c.raw_chunks}, disc={c.disconnect_reason})"
            for c in fleet.clients
            if c.strict_loaded_count() < ring_target
        ]
        prefill_errors.append(
            f"Incomplete strict init ring: {init_full_n}/{players} reached {ring_target} chunks in "
            f"{init_wait_s:.2f}s (min={init_min}, max={init_max}); deficits={deficits[:6]}"
        )
    if init_parse_errors > 0:
        samples = [s for c in fleet.clients for s in c.parse_error_samples][:MAX_ERROR_SAMPLES]
        prefill_errors.append(
            f"Strict chunk parse errors during init: {init_parse_errors}; samples={samples[:3]}"
        )
    if init_protocol_errors > 0:
        samples = [s for c in fleet.clients for s in c.protocol_error_samples][:MAX_ERROR_SAMPLES]
        prefill_errors.append(
            f"Protocol errors during init: {init_protocol_errors}; samples={samples[:3]}"
        )

    return {
        "protocol": proto,
        "version_name": ver_name,
        "setup_commands": setup_commands,
        "join_s": join_s,
        "spawn_base_pos": [round(base_x, 3), round(base_y, 3), round(base_z, 3)],
        "origin_x": origin_x,
        "origin_z": origin_z,
        "tp_confirmed_all": tp_confirmed_all,
        "tp_confirmed_count": tp_confirmed_count,
        "tp_mismatches": tp_mismatches,
        "bot_meta": bot_meta,
        "init_all_full": init_all_full,
        "init_full_players": init_full_n,
        "init_min": init_min,
        "init_max": init_max,
        "init_mean": init_mean,
        "init_counts": init_strict_counts,
        "init_loaded_counts": init_loaded_counts,
        "init_wait_s": init_wait_s,
        "init_raw_chunks": init_raw_chunks,
        "init_parse_errors": init_parse_errors,
        "init_duplicates": init_duplicates,
        "init_protocol_errors": init_protocol_errors,
        "disconnected": disconnected,
        "disconnected_reasons": disconnected_reasons,
        "prefill_errors": prefill_errors,
    }


def _collect_client_errors(clients: list[PerfClient]) -> tuple[int, list[str], int, list[str], list[str], dict[str, str]]:
    parse_errors = sum(c.parse_errors for c in clients)
    parse_samples = [s for c in clients for s in c.parse_error_samples][:MAX_ERROR_SAMPLES]
    proto_errors = sum(c.protocol_errors for c in clients)
    proto_samples = [s for c in clients for s in c.protocol_error_samples][:MAX_ERROR_SAMPLES]
    disconnected = [c.name for c in clients if c.disconnect_reason is not None]
    disc_reasons = {c.name: c.disconnect_reason for c in clients if c.disconnect_reason is not None}
    return parse_errors, parse_samples, proto_errors, proto_samples, disconnected, disc_reasons


def run_suite_stream20(
    args: argparse.Namespace,
    port_base: int,
    *,
    on_window_start: Optional[Callable[[int], None]] = None,
    on_window_end: Optional[Callable[[int], None]] = None,
) -> dict[str, Any]:
    settings = resolve_stream_profile(args)
    players = settings["players"]
    vd = settings["vd"]
    ring_target = settings["ring_target"]
    borders = settings["borders"]
    speed = settings["speed_bpt"]
    tp_y = float(settings["tp_y"])
    probe_every = settings["probe_every_steps"]
    stream_window_s = float(settings["stream_window_s"])
    trailing_pump_s = float(settings["trailing_pump_s"])
    tick_end_when_done = bool(settings["tick_end_when_done"])
    hist_ref = settings["historical_chunks_ref"]

    p_game, p_rcon = pick_free_ports(2, port_base + 50)
    with tempfile.TemporaryDirectory(prefix="xb-perf-stream20-") as td:
        work_dir = os.path.join(td, "work")
        world_dir = os.path.join(td, "world")
        os.makedirs(work_dir, exist_ok=True)
        os.makedirs(world_dir, exist_ok=True)
        cmd = build_server_cmd(
            args.bin,
            work_dir,
            world_dir,
            port=p_game,
            rcon_port=p_rcon,
            rcon_password=DEFAULT_RCON_PASSWORD,
            vanilla_data=args.vanilla_data,
            generator=args.generator,
            seed=args.seed,
            view_distance=vd,
            threads=args.threads,
            max_players=settings["max_players"],
            taskset_cpus=args.taskset_server,
            extra_args=args.extra_arg,
        )
        srv = ServerHandle(cmd, ready_timeout=args.ready_timeout)
        rcon: Optional[s2.RconClient] = None
        fleet = FleetPump()
        try:
            rcon = connect_rcon_retry(srv.rcon_port, DEFAULT_RCON_PASSWORD, timeout=15.0)
            init = _setup_and_login_ring(args, srv, rcon, fleet, settings)
            bot_meta = init["bot_meta"]

            pre_chunks_before = sum(c.chunks_received_total for c in fleet.clients)
            fleet.drain_all_now()
            pre_window_drained_chunks = sum(c.chunks_received_total for c in fleet.clients) - pre_chunks_before

            # Recompute strict ring state after the non-blocking drain.
            init_strict_counts = [c.strict_loaded_count() for c in fleet.clients]
            init_full_n = sum(1 for n in init_strict_counts if n >= ring_target)
            init_raw_chunks_now = sum(c.raw_chunks for c in fleet.clients)
            parse_errors_now, parse_samples_now, proto_errors_now, proto_samples_now, disc_now, disc_reasons_now = (
                _collect_client_errors(fleet.clients)
            )
            init_all_full = (
                len(disc_now) == 0
                and init_full_n == players
                and parse_errors_now == 0
                and proto_errors_now == 0
            )
            prefill_errors = list(init["prefill_errors"])
            if not init_all_full and not prefill_errors:
                prefill_errors.append(
                    f"Prefill degraded after pre-window drain: full={init_full_n}/{players}, "
                    f"disc={len(disc_now)}, parse_errors={parse_errors_now}, proto_errors={proto_errors_now}"
                )

            if not init_all_full or not init["tp_confirmed_all"] or init["tp_mismatches"]:
                active_rss, active_hwm = read_proc_mem_mib(srv.pid)
                return {
                    "profile": settings["profile"],
                    "settings": settings,
                    "protocol": init["protocol"],
                    "version_name": init["version_name"],
                    "players": players,
                    "vd": vd,
                    "ring_target": ring_target,
                    "borders": borders,
                    "speed_bpt": speed,
                    "steps": 0,
                    "threads": args.threads,
                    "max_players": settings["max_players"],
                    "setup_commands": init["setup_commands"],
                    "spawn_base_pos": init["spawn_base_pos"],
                    "origin_x": init["origin_x"],
                    "origin_z": init["origin_z"],
                    "tp_confirmed_all": init["tp_confirmed_all"],
                    "tp_confirmed_count": init["tp_confirmed_count"],
                    "tp_mismatches": init["tp_mismatches"],
                    "boot_ms": round(srv.boot_ms, 2),
                    "join_s": round(init["join_s"], 3),
                    "init_all_full": init_all_full,
                    "init_full_players": init_full_n,
                    "init_min": min(init_strict_counts) if init_strict_counts else 0,
                    "init_max": max(init_strict_counts) if init_strict_counts else 0,
                    "init_mean": round(sum(init_strict_counts) / float(max(1, len(init_strict_counts))), 2),
                    "init_counts": init_strict_counts,
                    "init_wait_s": round(init["init_wait_s"], 3),
                    "init_raw_chunks": sum(c.raw_chunks for c in fleet.clients),
                    "init_duplicates": sum(c.init_duplicates for c in fleet.clients),
                    "init_parse_errors": parse_errors_now,
                    "pre_window_drained_chunks": pre_window_drained_chunks,
                    "skipped_walk_due_to_incomplete_prefill": True,
                    "chunks_total_all": sum(c.chunks_received_total for c in fleet.clients),
                    "chunks_window": 0,
                    "chunks_strict_all": sum(c.strict_chunks for c in fleet.clients),
                    "chunks_strict_window": 0,
                    "chunks_raw_all": sum(c.raw_chunks for c in fleet.clients),
                    "chunks_raw_window": 0,
                    "centers_delta": 0,
                    "forgotten_window": 0,
                    "window_cap_s": stream_window_s,
                    "window_4s_cutoff_enforced": True,
                    "chunks_strict_new_unique_4s": 0,
                    "chunks_strict_unique_4s": 0,
                    "chunks_strict_4s": 0,
                    "chunks_raw_4s": 0,
                    "chunks_total_4s": 0,
                    "centers_delta_4s": 0,
                    "forgotten_4s": 0,
                    "window_wall_s": 0.0,
                    "window_ticks": 0,
                    "sustained_tps": None,
                    "mspt_ring_final": {},
                    "rtt_ms_stats": compute_percentiles([]),
                    "rtt_ms_4s_stats": compute_percentiles([]),
                    "cpu_s": None,
                    "active_rss_mib": round(active_rss, 2) if active_rss is not None else None,
                    "active_hwm_mib": round(active_hwm, 2) if active_hwm is not None else None,
                    "parse_errors_total": parse_errors_now,
                    "parse_error_samples": parse_samples_now,
                    "protocol_errors_total": proto_errors_now,
                    "protocol_error_samples": proto_samples_now,
                    "disconnected": disc_now,
                    "disconnected_reasons": disc_reasons_now,
                    "tps_snapshots_count": 0,
                    "comparison": {"historical_ref_chunks": hist_ref},
                    "validation": {"valid": False, "errors": prefill_errors, "warnings": []},
                }

            start_positions = [(m["x"], m["y"], m["z"]) for m in bot_meta]
            centers_before = [len(c.chunk_centers) for c in fleet.clients]
            chunks_before = [c.chunks_received_total for c in fleet.clients]
            strict_before = [c.strict_chunks for c in fleet.clients]
            raw_before = [c.raw_chunks for c in fleet.clients]
            forget_before = [c.forget_events for c in fleet.clients]
            cpu0 = read_proc_cpu_s(srv.pid)
            tick0 = parse_gametime(rcon.exec("time query gametime", timeout=5.0))
            if on_window_start is not None:
                on_window_start(srv.pid)

            t_win0 = time.monotonic()
            t_cap = t_win0 + stream_window_s
            for i, c in enumerate(fleet.clients):
                c.start_window(t_win0, t_cap, bot_meta[i]["start_cx"], bot_meta[i]["start_cz"])

            sealed_4s = False
            window_4s_sealed_at_s: Optional[float] = None
            steps_at_4s: Optional[int] = None
            cpu_4s: Optional[float] = None
            rss_4s: Optional[float] = None
            hwm_4s: Optional[float] = None
            disconnected_at_4s: list[str] = []
            step = 0

            def seal_4s_if_due(*, force: bool = False) -> None:
                nonlocal sealed_4s, window_4s_sealed_at_s, steps_at_4s, cpu_4s, rss_4s, hwm_4s, disconnected_at_4s
                if sealed_4s:
                    return
                now = time.monotonic()
                if not force and now < t_cap:
                    return
                sealed_4s = True
                window_4s_sealed_at_s = now - t_win0
                steps_at_4s = step
                cpu_4s = read_proc_cpu_s(srv.pid)
                rss_4s, hwm_4s = read_proc_mem_mib(srv.pid)
                disconnected_at_4s = [c.name for c in fleet.clients if c.disconnect_reason is not None]
                for cl in fleet.clients:
                    cl.seal_4s_window()

            max_steps = max(borders * 16, 48)
            rtt_samples: list[float] = []
            rtt_samples_4s: list[float] = []
            rtt_probe_timeouts = 0
            tps_snapshots: list[dict[str, Optional[float]]] = []
            tps_snapshots_4s: list[dict[str, Optional[float]]] = []
            mspt_last_samples: list[float] = []
            primary = fleet.clients[0]

            next_tick_at = t_win0
            while borders > 0 and step < max_steps:
                active_any = False
                for i, c in enumerate(fleet.clients):
                    if c.disconnect_reason is not None:
                        continue
                    m = bot_meta[i]
                    if m["done"]:
                        if tick_end_when_done:
                            try:
                                c.send_client_tick_end()
                            except OSError as exc:
                                c.disconnect_reason = f"send OSError: {exc}"
                        continue
                    active_any = True
                    m["x"] += m["dx"] * speed
                    m["z"] += m["dz"] * speed
                    cx = int(math.floor(m["x"] / 16.0))
                    cz = int(math.floor(m["z"] / 16.0))
                    c.expand_path_bounds(cx, cz)
                    try:
                        c.send_move_pos(m["x"], tp_y, m["z"], on_ground=False)
                    except OSError as exc:
                        c.disconnect_reason = f"send OSError: {exc}"
                        continue
                    if max(abs(cx - m["start_cx"]), abs(cz - m["start_cz"])) >= borders:
                        m["done"] = True
                if not active_any:
                    break
                step += 1

                if step % probe_every == 0:
                    rtt_ms, tps_snap = _sample_tps_and_rtt(
                        rcon, primary, fleet, f"xb-s20-{step}"
                    )
                    probe_elapsed = time.monotonic() - t_win0
                    if rtt_ms is not None:
                        rtt_samples.append(rtt_ms)
                        if probe_elapsed <= stream_window_s:
                            rtt_samples_4s.append(rtt_ms)
                    else:
                        rtt_probe_timeouts += 1
                    if tps_snap is not None:
                        tps_snapshots.append(tps_snap)
                        if probe_elapsed <= stream_window_s:
                            tps_snapshots_4s.append(tps_snap)
                        if tps_snap["mspt_last"] is not None:
                            mspt_last_samples.append(tps_snap["mspt_last"])

                seal_4s_if_due()
                next_tick_at += 0.05
                rem = next_tick_at - time.monotonic()
                if rem > 0.0:
                    fleet.pump_for(
                        rem,
                        on_deadline=seal_4s_if_due,
                        deadline_at=t_cap if not sealed_4s else None,
                    )
                else:
                    fleet.pump_once(timeout=0.002)
                    seal_4s_if_due()

            if trailing_pump_s > 0.0:
                fleet.pump_for(
                    trailing_pump_s,
                    on_deadline=seal_4s_if_due,
                    deadline_at=t_cap if not sealed_4s else None,
                )
            final_rtt, final_tps = _sample_tps_and_rtt(rcon, primary, fleet, "xb-s20-final")
            final_elapsed = time.monotonic() - t_win0
            if final_rtt is not None:
                rtt_samples.append(final_rtt)
                if final_elapsed <= stream_window_s:
                    rtt_samples_4s.append(final_rtt)
            else:
                rtt_probe_timeouts += 1
            if final_tps is not None:
                tps_snapshots.append(final_tps)
                if final_elapsed <= stream_window_s:
                    tps_snapshots_4s.append(final_tps)

            seal_4s_if_due()
            t_win1 = time.monotonic()
            tick1 = parse_gametime(rcon.exec("time query gametime", timeout=5.0))
            cpu1 = read_proc_cpu_s(srv.pid)
            active_rss, active_hwm = read_proc_mem_mib(srv.pid)

            chunks_window = sum(c.chunks_received_total - chunks_before[i] for i, c in enumerate(fleet.clients))
            chunks_strict_window = sum(c.strict_chunks - strict_before[i] for i, c in enumerate(fleet.clients))
            chunks_raw_window = sum(c.raw_chunks - raw_before[i] for i, c in enumerate(fleet.clients))
            centers_delta = sum(len(c.chunk_centers) - centers_before[i] for i, c in enumerate(fleet.clients))
            forgotten_window = sum(c.forget_events - forget_before[i] for i, c in enumerate(fleet.clients))
            chunks_strict_unique_walk = sum(len(c.win_full_strict_unique) for c in fleet.clients)
            chunks_strict_new_unique_walk = sum(len(c.win_full_strict_new_unique) for c in fleet.clients)
            dup_unforgotten_walk = sum(c.win_full_strict_dup_unforgotten for c in fleet.clients)
            resent_init_walk = sum(c.win_full_strict_resent_init for c in fleet.clients)
            resent_after_forget_walk = sum(c.win_full_strict_resent_after_forget for c in fleet.clients)
            outside_vd_plus_1_walk = sum(c.win_full_strict_outside_vd_plus_1 for c in fleet.clients)
            for cl in fleet.clients:
                cl.end_full_window()

            # Snapshot strict 4s count as of walk+1s; if walk+1s finished early,
            # passively drain (no movement, no RCON calls) to complete the exact 4.000s window.
            chunks_strict_4s_at_walk_plus_1s = sum(c.win4s_strict_total for c in fleet.clients)
            tick_4s: Optional[int] = None
            if not sealed_4s:
                rem_4s = t_cap - time.monotonic()
                if rem_4s > 0.0:
                    fleet.pump_for(rem_4s)
                seal_4s_if_due(force=True)
                tick_4s = parse_gametime(rcon.exec("time query gametime", timeout=5.0))

            if on_window_end is not None:
                on_window_end(srv.pid)

            wall_s = t_win1 - t_win0
            dticks = (tick1 - tick0) if (tick0 is not None and tick1 is not None) else None
            dticks_4s = (tick_4s - tick0) if (tick0 is not None and tick_4s is not None) else None
            sustained_tps = (dticks / wall_s) if (dticks is not None and wall_s > 0.0) else None
            cpu_s = (cpu1 - cpu0) if (cpu0 is not None and cpu1 is not None) else None
            cpu_4s_s = (cpu_4s - cpu0) if (cpu0 is not None and cpu_4s is not None) else None
            cpu_4s_cores_avg = (cpu_4s_s / stream_window_s) if (cpu_4s_s is not None and stream_window_s > 0.0) else None

            chunks_total_4s = sum(c.win4s_chunks_total for c in fleet.clients)
            chunks_strict_4s = sum(c.win4s_strict_total for c in fleet.clients)
            chunks_raw_4s = sum(c.win4s_raw_total for c in fleet.clients)
            parse_errors_4s = sum(c.win4s_parse_errors for c in fleet.clients)
            centers_delta_4s = sum(c.win4s_centers_delta for c in fleet.clients)
            forgotten_4s = sum(c.win4s_forget_events for c in fleet.clients)
            chunks_strict_unique_4s = sum(len(c.win4s_strict_unique) for c in fleet.clients)
            chunks_strict_new_unique_4s = sum(len(c.win4s_strict_new_unique) for c in fleet.clients)
            dup_unforgotten_4s = sum(c.win4s_strict_dup_unforgotten for c in fleet.clients)
            resent_init_4s = sum(c.win4s_strict_resent_init for c in fleet.clients)
            resent_after_forget_4s = sum(c.win4s_strict_resent_after_forget for c in fleet.clients)
            outside_vd_plus_1_4s = sum(c.win4s_strict_outside_vd_plus_1 for c in fleet.clients)
            overrun_strict_after_4s = sum(c.win4s_overrun_strict_after_cap for c in fleet.clients)
            overrun_chunks_after_4s = sum(c.win4s_overrun_chunks_after_cap for c in fleet.clients)
            last_strict_candidates = [
                c.win4s_last_strict_elapsed_s for c in fleet.clients if c.win4s_last_strict_elapsed_s is not None
            ]
            last_strict_4s_elapsed_s = max(last_strict_candidates) if last_strict_candidates else None
            overrun_first_candidates = [
                c.win4s_overrun_first_elapsed_s for c in fleet.clients if c.win4s_overrun_first_elapsed_s is not None
            ]
            overrun_first_elapsed_s = min(overrun_first_candidates) if overrun_first_candidates else None
            chunks_strict_4s_after_walk_plus_1s = chunks_strict_4s - chunks_strict_4s_at_walk_plus_1s

            ring_last = tps_snapshots[-1] if tps_snapshots else {}
            ring_means = [s["mean"] for s in tps_snapshots if s.get("mean") is not None]
            ring_p50s = [s["p50"] for s in tps_snapshots if s.get("p50") is not None]
            ring_p95s = [s["p95"] for s in tps_snapshots if s.get("p95") is not None]
            ring_p99s = [s["p99"] for s in tps_snapshots if s.get("p99") is not None]
            ring_4s_means = [s["mean"] for s in tps_snapshots_4s if s.get("mean") is not None]
            ring_4s_p99s = [s["p99"] for s in tps_snapshots_4s if s.get("p99") is not None]

            parse_errors_total, parse_error_samples, proto_errors_total, proto_error_samples, disconnected, disc_reasons = (
                _collect_client_errors(fleet.clients)
            )
            all_bots_completed = all(
                bot_meta[i]["done"] for i, c in enumerate(fleet.clients) if c.disconnect_reason is None
            )

            val_errors: list[str] = []
            val_warnings: list[str] = []
            if disconnected:
                val_errors.append(f"Clients disconnected ({len(disconnected)}): {disc_reasons}")
            if parse_errors_total > 0:
                val_errors.append(
                    f"Strict chunk parse errors: {parse_errors_total}; samples={parse_error_samples[:3]}"
                )
            if proto_errors_total > 0:
                val_errors.append(
                    f"Protocol errors: {proto_errors_total}; samples={proto_error_samples[:3]}"
                )
            if not all_bots_completed:
                incomplete_bots = [
                    fleet.clients[i].name for i, m in enumerate(bot_meta) if not m["done"]
                ]
                val_errors.append(
                    f"Walk incomplete (max_steps={max_steps}): {len(incomplete_bots)} players did not reach {borders} borders ({incomplete_bots[:6]})"
                )
            if last_strict_4s_elapsed_s is not None and last_strict_4s_elapsed_s > stream_window_s + 1e-6:
                val_errors.append(
                    f"4s cutoff violated: last_strict_chunk_4s_elapsed_s={last_strict_4s_elapsed_s:.6f} > {stream_window_s:.6f}"
                )
            if dup_unforgotten_4s > 0:
                val_warnings.append(f"Duplicate unforgotten strict chunks in 4s window: {dup_unforgotten_4s}")
            if resent_init_4s > 0:
                val_warnings.append(f"Init-ring chunks re-sent in 4s window: {resent_init_4s}")
            if resent_after_forget_4s > 0:
                val_warnings.append(f"Chunks re-sent after forget in 4s window: {resent_after_forget_4s}")
            if outside_vd_plus_1_4s > 0:
                val_warnings.append(
                    f"Strict chunks outside vd+1 path bounding box in 4s window: {outside_vd_plus_1_4s}"
                )
            if rtt_probe_timeouts > 0:
                val_warnings.append(f"RTT probe timeouts: {rtt_probe_timeouts}")

            per_player = []
            for i, c in enumerate(fleet.clients):
                m = bot_meta[i]
                end_cx = int(math.floor(m["x"] / 16.0))
                end_cz = int(math.floor(m["z"] / 16.0))
                per_player.append(
                    {
                        "name": c.name,
                        "start_pos": [
                            round(start_positions[i][0], 2),
                            round(start_positions[i][1], 2),
                            round(start_positions[i][2], 2),
                        ],
                        "end_pos": [round(m["x"], 2), round(m["y"], 2), round(m["z"], 2)],
                        "start_chunk": [m["start_cx"], m["start_cz"]],
                        "end_chunk": [end_cx, end_cz],
                        "completed_borders": bool(m["done"]),
                        "init_strict": init_strict_counts[i],
                        "centers_delta": len(c.chunk_centers) - centers_before[i],
                        "centers_delta_4s": c.win4s_centers_delta,
                        "strict_4s": c.win4s_strict_total,
                        "unique_strict_4s": len(c.win4s_strict_unique),
                        "new_unique_strict_4s": len(c.win4s_strict_new_unique),
                        "dup_unforgotten_4s": c.win4s_strict_dup_unforgotten,
                        "resent_init_4s": c.win4s_strict_resent_init,
                        "strict_walk_plus_1s": c.strict_chunks - strict_before[i],
                        "unique_strict_walk_plus_1s": len(c.win_full_strict_unique),
                        "new_unique_strict_walk_plus_1s": len(c.win_full_strict_new_unique),
                        "forgotten_4s": c.win4s_forget_events,
                        "forgotten_walk_plus_1s": c.forget_events - forget_before[i],
                        "overrun_strict_after_4s": c.win4s_overrun_strict_after_cap,
                        "parse_errors": c.parse_errors,
                        "disconnected": c.disconnect_reason,
                    }
                )

            comparison = {
                "historical_ref_chunks": hist_ref,
                "historical_ref_note": (
                    "Historical full-Vanilla baseline (walk+1s, legacy counter)"
                    if hist_ref == HISTORICAL_VANILLA_CHUNKS_REF and settings["vanilla_preset"]
                    else None
                ),
                "strict_new_unique_4s_vs_ref": (
                    chunks_strict_new_unique_4s - hist_ref if hist_ref is not None else None
                ),
                "strict_4s_vs_ref": (
                    chunks_strict_4s - hist_ref if hist_ref is not None else None
                ),
                "strict_walk_plus_1s_vs_ref": (
                    chunks_strict_window - hist_ref if hist_ref is not None else None
                ),
                "strict_4s_minus_walk_plus_1s": chunks_strict_4s - chunks_strict_window,
                "strict_new_unique_4s_minus_walk_plus_1s": chunks_strict_new_unique_4s - chunks_strict_window,
                "strict_walk_plus_1s_overrun_after_4s": overrun_strict_after_4s,
                "strict_4s_after_walk_plus_1s": chunks_strict_4s_after_walk_plus_1s,
            }

            return {
                "profile": settings["profile"],
                "settings": settings,
                "protocol": init["protocol"],
                "version_name": init["version_name"],
                "players": players,
                "vd": vd,
                "ring_target": ring_target,
                "borders": borders,
                "speed_bpt": speed,
                "steps": step,
                "steps_at_4s": steps_at_4s,
                "all_bots_completed": all_bots_completed,
                "threads": args.threads,
                "max_players": settings["max_players"],
                "setup_commands": init["setup_commands"],
                "spawn_base_pos": init["spawn_base_pos"],
                "origin_x": init["origin_x"],
                "origin_z": init["origin_z"],
                "tp_confirmed_all": init["tp_confirmed_all"],
                "tp_confirmed_count": init["tp_confirmed_count"],
                "tp_mismatches": init["tp_mismatches"],
                "boot_ms": round(srv.boot_ms, 2),
                "join_s": round(init["join_s"], 3),
                "init_all_full": init_all_full,
                "init_full_players": init_full_n,
                "init_min": min(init_strict_counts) if init_strict_counts else 0,
                "init_max": max(init_strict_counts) if init_strict_counts else 0,
                "init_mean": round(sum(init_strict_counts) / float(max(1, len(init_strict_counts))), 2),
                "init_counts": init_strict_counts,
                "init_wait_s": round(init["init_wait_s"], 3),
                "init_raw_chunks": init_raw_chunks_now,
                "init_duplicates": sum(c.init_duplicates for c in fleet.clients),
                "init_parse_errors": parse_errors_now,
                "pre_window_drained_chunks": pre_window_drained_chunks,
                # Legacy full walk + trailing pump counters (preserved for comparison)
                "chunks_total_all": sum(c.chunks_received_total for c in fleet.clients),
                "chunks_window": chunks_window,
                "chunks_strict_all": sum(c.strict_chunks for c in fleet.clients),
                "chunks_strict_window": chunks_strict_window,
                "chunks_raw_all": sum(c.raw_chunks for c in fleet.clients),
                "chunks_raw_window": chunks_raw_window,
                "centers_delta": centers_delta,
                "forgotten_window": forgotten_window,
                "chunks_strict_unique_walk_plus_1s": chunks_strict_unique_walk,
                "chunks_strict_new_unique_walk_plus_1s": chunks_strict_new_unique_walk,
                "chunks_strict_dup_unforgotten_walk_plus_1s": dup_unforgotten_walk,
                "chunks_strict_resent_init_walk_plus_1s": resent_init_walk,
                "chunks_strict_resent_after_forget_walk_plus_1s": resent_after_forget_walk,
                "chunks_strict_outside_vd_plus_1_walk_plus_1s": outside_vd_plus_1_walk,
                # Primary monotonic 4.000s strict capped window
                "window_cap_s": stream_window_s,
                "window_4s_sealed_at_s": round(window_4s_sealed_at_s, 4) if window_4s_sealed_at_s is not None else None,
                "window_4s_cutoff_enforced": True,
                "window_4s_ticks": dticks_4s,
                "chunks_total_4s": chunks_total_4s,
                "chunks_strict_4s": chunks_strict_4s,
                "chunks_raw_4s": chunks_raw_4s,
                "parse_errors_4s": parse_errors_4s,
                "chunks_strict_unique_4s": chunks_strict_unique_4s,
                "chunks_strict_new_unique_4s": chunks_strict_new_unique_4s,
                "chunks_strict_dup_unforgotten_4s": dup_unforgotten_4s,
                "chunks_strict_resent_init_4s": resent_init_4s,
                "chunks_strict_resent_after_forget_4s": resent_after_forget_4s,
                "chunks_strict_outside_vd_plus_1_4s": outside_vd_plus_1_4s,
                "chunks_strict_4s_per_s": round(chunks_strict_4s / stream_window_s, 2) if stream_window_s > 0.0 else None,
                "chunks_strict_new_unique_4s_per_s": round(chunks_strict_new_unique_4s / stream_window_s, 2) if stream_window_s > 0.0 else None,
                "last_strict_chunk_4s_elapsed_s": round(last_strict_4s_elapsed_s, 6) if last_strict_4s_elapsed_s is not None else None,
                "chunks_strict_4s_after_walk_plus_1s": chunks_strict_4s_after_walk_plus_1s,
                "chunks_strict_overrun_after_4s": overrun_strict_after_4s,
                "chunks_total_overrun_after_4s": overrun_chunks_after_4s,
                "overrun_first_elapsed_s": round(overrun_first_elapsed_s, 6) if overrun_first_elapsed_s is not None else None,
                "centers_delta_4s": centers_delta_4s,
                "forgotten_4s": forgotten_4s,
                "rtt_ms_4s_stats": compute_percentiles(rtt_samples_4s),
                "tps_snapshots_4s_count": len(tps_snapshots_4s),
                "mspt_ring_4s_max_mean": max(ring_4s_means) if ring_4s_means else None,
                "mspt_ring_4s_max_p99": max(ring_4s_p99s) if ring_4s_p99s else None,
                "cpu_4s_s": round(cpu_4s_s, 3) if cpu_4s_s is not None else None,
                "cpu_4s_cores_avg": round(cpu_4s_cores_avg, 3) if cpu_4s_cores_avg is not None else None,
                "rss_4s_mib": round(rss_4s, 2) if rss_4s is not None else None,
                "hwm_4s_mib": round(hwm_4s, 2) if hwm_4s is not None else None,
                "disconnected_at_4s": disconnected_at_4s,
                # Legacy timing/TPS/RTT/CPU/RSS metrics
                "window_wall_s": round(wall_s, 3),
                "window_ticks": dticks,
                "sustained_tps": round(sustained_tps, 3) if sustained_tps is not None else None,
                "mspt_ring_final": ring_last,
                "mspt_ring_max_mean": max(ring_means) if ring_means else None,
                "mspt_ring_avg_mean": round(sum(ring_means) / len(ring_means), 3) if ring_means else None,
                "mspt_ring_max_p50": max(ring_p50s) if ring_p50s else None,
                "mspt_ring_max_p95": max(ring_p95s) if ring_p95s else None,
                "mspt_ring_max_p99": max(ring_p99s) if ring_p99s else None,
                "mspt_samples_stats": compute_percentiles(mspt_last_samples),
                "rtt_ms_stats": compute_percentiles(rtt_samples),
                "rtt_probe_timeouts": rtt_probe_timeouts,
                "rtt_probe_client_disconnected": primary.disconnect_reason is not None,
                "cpu_s": round(cpu_s, 3) if cpu_s is not None else None,
                "active_rss_mib": round(active_rss, 2) if active_rss is not None else None,
                "active_hwm_mib": round(active_hwm, 2) if active_hwm is not None else None,
                "parse_errors_total": parse_errors_total,
                "parse_error_samples": parse_error_samples,
                "protocol_errors_total": proto_errors_total,
                "protocol_error_samples": proto_error_samples,
                "disconnected": disconnected,
                "disconnected_reasons": disc_reasons,
                "tps_snapshots_count": len(tps_snapshots),
                "comparison": comparison,
                "per_player": per_player,
                "validation": {
                    "valid": len(val_errors) == 0,
                    "errors": val_errors,
                    "warnings": val_warnings,
                },
            }
        finally:
            fleet.close()
            srv.stop_clean(rcon)
            if rcon is not None:
                rcon.close()


def run_suite_idle20(args: argparse.Namespace, port_base: int) -> dict[str, Any]:
    """Measure settled 20-player idle RCON `tps` 64-tick rolling mean/p99, CPU, and RSS/HWM."""
    settings = resolve_stream_profile(args)
    players = settings["players"]
    vd = settings["vd"]
    ring_target = settings["ring_target"]
    idle_duration_s = float(settings["idle_duration_s"])
    settle_quiet_s = float(settings["idle_settle_quiet_s"])
    settle_timeout_s = float(settings["idle_settle_timeout_s"])
    idle_tick_end = bool(settings["idle_tick_end"])
    idle_max_wait_s = max(idle_duration_s + 15.0, 25.0)

    p_game, p_rcon = pick_free_ports(2, port_base + 150)
    with tempfile.TemporaryDirectory(prefix="xb-perf-idle20-") as td:
        work_dir = os.path.join(td, "work")
        world_dir = os.path.join(td, "world")
        os.makedirs(work_dir, exist_ok=True)
        os.makedirs(world_dir, exist_ok=True)
        cmd = build_server_cmd(
            args.bin,
            work_dir,
            world_dir,
            port=p_game,
            rcon_port=p_rcon,
            rcon_password=DEFAULT_RCON_PASSWORD,
            vanilla_data=args.vanilla_data,
            generator=args.generator,
            seed=args.seed,
            view_distance=vd,
            threads=args.threads,
            max_players=settings["max_players"],
            taskset_cpus=args.taskset_server,
            extra_args=args.extra_arg,
        )
        srv = ServerHandle(cmd, ready_timeout=args.ready_timeout)
        rcon: Optional[s2.RconClient] = None
        fleet = FleetPump()
        try:
            rcon = connect_rcon_retry(srv.rcon_port, DEFAULT_RCON_PASSWORD, timeout=15.0)
            init = _setup_and_login_ring(args, srv, rcon, fleet, settings)

            if not init["init_all_full"] or not init["tp_confirmed_all"] or init["tp_mismatches"]:
                rss, hwm = read_proc_mem_mib(srv.pid)
                return {
                    "profile": settings["profile"],
                    "settings": settings,
                    "protocol": init["protocol"],
                    "version_name": init["version_name"],
                    "players": players,
                    "vd": vd,
                    "ring_target": ring_target,
                    "threads": args.threads,
                    "max_players": settings["max_players"],
                    "setup_commands": init["setup_commands"],
                    "origin_x": init["origin_x"],
                    "origin_z": init["origin_z"],
                    "boot_ms": round(srv.boot_ms, 2),
                    "join_s": round(init["join_s"], 3),
                    "init_all_full": init["init_all_full"],
                    "init_full_players": init["init_full_players"],
                    "init_min": init["init_min"],
                    "init_max": init["init_max"],
                    "init_counts": init["init_counts"],
                    "init_wait_s": round(init["init_wait_s"], 3),
                    "settle_complete": False,
                    "skipped_idle_due_to_incomplete_prefill": True,
                    "target_mean_ms": IDLE20_TARGET_MEAN_MS,
                    "meets_target_mean": False,
                    "mspt_64_mean_ms": None,
                    "mspt_64_p50_ms": None,
                    "mspt_64_p95_ms": None,
                    "mspt_64_p99_ms": None,
                    "active_rss_mib": round(rss, 2) if rss is not None else None,
                    "active_hwm_mib": round(hwm, 2) if hwm is not None else None,
                    "disconnected": init["disconnected"],
                    "disconnected_reasons": init["disconnected_reasons"],
                    "validation": {
                        "valid": False,
                        "errors": list(init["prefill_errors"]),
                        "warnings": [],
                    },
                }

            # Phase 1: Wait until pending chunk/center/forget streaming has fully settled (zero movement).
            for c in fleet.clients:
                c.set_settle_tracking(True)
            settle_chunks_drained = 0
            settle_centers_drained = 0
            settle_forgotten_drained = 0
            settle_start = time.monotonic()
            last_activity = settle_start
            settle_deadline = settle_start + settle_timeout_s
            next_tick_at = settle_start
            settle_complete = False
            while True:
                now = time.monotonic()
                if idle_tick_end and now >= next_tick_at:
                    for c in fleet.clients:
                        if c.disconnect_reason is None:
                            try:
                                c.send_client_tick_end()
                            except OSError as exc:
                                c.disconnect_reason = f"send OSError: {exc}"
                    next_tick_at += 0.05
                    if next_tick_at < now:
                        next_tick_at = now + 0.05
                fleet.pump_once(timeout=0.01)
                step_activity = False
                for c in fleet.clients:
                    if c.settle_activity_count() > 0:
                        step_activity = True
                        settle_chunks_drained += c.settle_chunk_packets
                        settle_centers_drained += c.settle_center_packets
                        settle_forgotten_drained += c.settle_forget_packets
                        c.reset_settle_counters()
                now = time.monotonic()
                if step_activity:
                    last_activity = now
                if any(c.disconnect_reason is not None for c in fleet.clients):
                    break
                if now - last_activity >= settle_quiet_s:
                    settle_complete = True
                    break
                if now >= settle_deadline:
                    break
            settle_wait_s = time.monotonic() - settle_start
            for c in fleet.clients:
                c.set_settle_tracking(False)

            parse_errors_s, parse_samples_s, proto_errors_s, proto_samples_s, disc_s, disc_reasons_s = (
                _collect_client_errors(fleet.clients)
            )
            if not settle_complete or disc_s or parse_errors_s > 0 or proto_errors_s > 0:
                errs: list[str] = []
                if not settle_complete:
                    errs.append(
                        f"Pending streaming did not settle within {settle_timeout_s:.1f}s "
                        f"(required quiet={settle_quiet_s:.1f}s, drained chunks={settle_chunks_drained}, "
                        f"centers={settle_centers_drained}, forgotten={settle_forgotten_drained})"
                    )
                if disc_s:
                    errs.append(f"Disconnected during idle settle ({len(disc_s)}): {disc_reasons_s}")
                if parse_errors_s > 0:
                    errs.append(f"Strict chunk parse errors during settle: {parse_errors_s}; samples={parse_samples_s[:3]}")
                if proto_errors_s > 0:
                    errs.append(f"Protocol errors during settle: {proto_errors_s}; samples={proto_samples_s[:3]}")
                rss, hwm = read_proc_mem_mib(srv.pid)
                return {
                    "profile": settings["profile"],
                    "settings": settings,
                    "protocol": init["protocol"],
                    "version_name": init["version_name"],
                    "players": players,
                    "vd": vd,
                    "ring_target": ring_target,
                    "threads": args.threads,
                    "max_players": settings["max_players"],
                    "setup_commands": init["setup_commands"],
                    "origin_x": init["origin_x"],
                    "origin_z": init["origin_z"],
                    "boot_ms": round(srv.boot_ms, 2),
                    "join_s": round(init["join_s"], 3),
                    "init_all_full": init["init_all_full"],
                    "init_full_players": init["init_full_players"],
                    "init_min": init["init_min"],
                    "init_max": init["init_max"],
                    "init_counts": init["init_counts"],
                    "init_wait_s": round(init["init_wait_s"], 3),
                    "settle_complete": False,
                    "settle_wait_s": round(settle_wait_s, 3),
                    "settle_quiet_s": settle_quiet_s,
                    "settle_chunks_drained": settle_chunks_drained,
                    "settle_centers_drained": settle_centers_drained,
                    "settle_forgotten_drained": settle_forgotten_drained,
                    "target_mean_ms": IDLE20_TARGET_MEAN_MS,
                    "meets_target_mean": False,
                    "mspt_64_mean_ms": None,
                    "mspt_64_p50_ms": None,
                    "mspt_64_p95_ms": None,
                    "mspt_64_p99_ms": None,
                    "active_rss_mib": round(rss, 2) if rss is not None else None,
                    "active_hwm_mib": round(hwm, 2) if hwm is not None else None,
                    "disconnected": disc_s,
                    "disconnected_reasons": disc_reasons_s,
                    "validation": {"valid": False, "errors": errs, "warnings": []},
                }

            # Phase 2: Pure settled idle window (zero movement, zero in-window RCON probes)
            # long enough to completely flush the 64-tick rolling ring.
            idle_start_tps_raw = rcon.exec("tps", timeout=5.0)
            idle_start_tps = parse_xbeichen_tps(idle_start_tps_raw)
            tick0 = parse_gametime(rcon.exec("time query gametime", timeout=5.0))
            cpu0 = read_proc_cpu_s(srv.pid)
            rss0, hwm0 = read_proc_mem_mib(srv.pid)
            chunks_before = [c.chunks_received_total for c in fleet.clients]
            strict_before = [c.strict_chunks for c in fleet.clients]
            centers_before = [len(c.chunk_centers) for c in fleet.clients]
            forget_before = [c.forget_events for c in fleet.clients]
            parse_before = sum(c.parse_errors for c in fleet.clients)

            t0 = time.monotonic()
            target_end = t0 + idle_duration_s
            hard_end = t0 + idle_max_wait_s
            next_tick_at = t0

            def _pump_idle_until(end_ts: float) -> None:
                nonlocal next_tick_at
                while True:
                    now_ts = time.monotonic()
                    if now_ts >= end_ts:
                        return
                    if idle_tick_end and now_ts >= next_tick_at:
                        for cl in fleet.clients:
                            if cl.disconnect_reason is None:
                                try:
                                    cl.send_client_tick_end()
                                except OSError as exc:
                                    cl.disconnect_reason = f"send OSError: {exc}"
                        next_tick_at += 0.05
                        if next_tick_at < now_ts:
                            next_tick_at = now_ts + 0.05
                    rem = end_ts - time.monotonic()
                    if rem <= 0.0:
                        return
                    fleet.pump_once(timeout=min(0.01, rem))

            _pump_idle_until(target_end)
            final_tps_raw = rcon.exec("tps", timeout=5.0)
            final_tps = parse_xbeichen_tps(final_tps_raw)
            tick1 = parse_gametime(rcon.exec("time query gametime", timeout=5.0))
            while (
                tick0 is not None
                and tick1 is not None
                and (tick1 - tick0) < MIN_IDLE_ROLLING_TICKS
                and time.monotonic() < hard_end
            ):
                missing = MIN_IDLE_ROLLING_TICKS - (tick1 - tick0)
                extra_wait = min(hard_end - time.monotonic(), max(0.25, missing * 0.055 + 0.1))
                _pump_idle_until(time.monotonic() + extra_wait)
                final_tps_raw = rcon.exec("tps", timeout=5.0)
                final_tps = parse_xbeichen_tps(final_tps_raw)
                tick1 = parse_gametime(rcon.exec("time query gametime", timeout=5.0))

            t1 = time.monotonic()
            cpu1 = read_proc_cpu_s(srv.pid)
            rss1, hwm1 = read_proc_mem_mib(srv.pid)

            wall_s = t1 - t0
            dticks = (tick1 - tick0) if (tick0 is not None and tick1 is not None) else None
            sustained_tps = (dticks / wall_s) if (dticks is not None and wall_s > 0.0) else None
            cpu_s = (cpu1 - cpu0) if (cpu0 is not None and cpu1 is not None) else None
            cpu_cores_avg = (cpu_s / wall_s) if (cpu_s is not None and wall_s > 0.0) else None
            cpu_pct_one_core = (100.0 * cpu_s / wall_s) if (cpu_s is not None and wall_s > 0.0) else None
            rss_delta_mib = (rss1 - rss0) if (rss0 is not None and rss1 is not None) else None

            idle_chunks_received = sum(c.chunks_received_total - chunks_before[i] for i, c in enumerate(fleet.clients))
            idle_strict_received = sum(c.strict_chunks - strict_before[i] for i, c in enumerate(fleet.clients))
            idle_centers_delta = sum(len(c.chunk_centers) - centers_before[i] for i, c in enumerate(fleet.clients))
            idle_forgotten_delta = sum(c.forget_events - forget_before[i] for i, c in enumerate(fleet.clients))
            parse_errors_total, parse_error_samples, proto_errors_total, proto_error_samples, disconnected, disc_reasons = (
                _collect_client_errors(fleet.clients)
            )
            idle_parse_errors = parse_errors_total - parse_before
            ring_n = final_tps.get("n")
            ring_flushed_64 = (
                dticks is not None
                and dticks >= MIN_IDLE_ROLLING_TICKS
                and (ring_n is None or ring_n >= MIN_IDLE_ROLLING_TICKS)
            )

            val_errors: list[str] = []
            val_warnings: list[str] = []
            if disconnected:
                val_errors.append(f"Disconnected during idle20 ({len(disconnected)}): {disc_reasons}")
            if not ring_flushed_64:
                val_errors.append(
                    f"64-tick rolling ring not flushed: dticks={dticks}, tps_n={ring_n} (need >= {MIN_IDLE_ROLLING_TICKS})"
                )
            if idle_chunks_received > 0:
                val_errors.append(
                    f"Unexpected chunk packets during settled idle20: {idle_chunks_received}"
                )
            if idle_centers_delta > 0:
                val_errors.append(
                    f"Unexpected chunk center changes during settled idle20: {idle_centers_delta}"
                )
            if idle_parse_errors > 0 or proto_errors_total > 0:
                val_errors.append(
                    f"Errors during idle20: parse={idle_parse_errors}, proto={proto_errors_total}"
                )
            if idle_forgotten_delta > 0:
                val_warnings.append(
                    f"Forget chunk events during settled idle20: {idle_forgotten_delta}"
                )

            mean_ms = final_tps.get("mean")
            meets_target_mean = (
                len(val_errors) == 0 and mean_ms is not None and mean_ms <= IDLE20_TARGET_MEAN_MS
            )

            return {
                "profile": settings["profile"],
                "settings": settings,
                "protocol": init["protocol"],
                "version_name": init["version_name"],
                "players": players,
                "vd": vd,
                "ring_target": ring_target,
                "threads": args.threads,
                "max_players": settings["max_players"],
                "setup_commands": init["setup_commands"],
                "origin_x": init["origin_x"],
                "origin_z": init["origin_z"],
                "tp_confirmed_all": init["tp_confirmed_all"],
                "boot_ms": round(srv.boot_ms, 2),
                "join_s": round(init["join_s"], 3),
                "init_all_full": init["init_all_full"],
                "init_full_players": init["init_full_players"],
                "init_min": init["init_min"],
                "init_max": init["init_max"],
                "init_counts": init["init_counts"],
                "init_wait_s": round(init["init_wait_s"], 3),
                "settle_complete": settle_complete,
                "settle_wait_s": round(settle_wait_s, 3),
                "settle_quiet_s": settle_quiet_s,
                "settle_chunks_drained": settle_chunks_drained,
                "settle_centers_drained": settle_centers_drained,
                "settle_forgotten_drained": settle_forgotten_drained,
                "idle_tick_end": idle_tick_end,
                "idle_in_window_rcon_probes": 0,
                "window_wall_s": round(wall_s, 3),
                "window_ticks": dticks,
                "ring_flushed_64_ticks": ring_flushed_64,
                "sustained_tps": round(sustained_tps, 3) if sustained_tps is not None else None,
                "idle_start_tps": idle_start_tps,
                "idle_start_tps_raw": idle_start_tps_raw.strip(),
                "mspt_ring_final": final_tps,
                "tps_raw": final_tps_raw.strip(),
                "mspt_64_mean_ms": mean_ms,
                "mspt_64_p50_ms": final_tps.get("p50"),
                "mspt_64_p95_ms": final_tps.get("p95"),
                "mspt_64_p99_ms": final_tps.get("p99"),
                "mspt_64_n": ring_n,
                "target_mean_ms": IDLE20_TARGET_MEAN_MS,
                "meets_target_mean": meets_target_mean,
                "idle_chunks_received": idle_chunks_received,
                "idle_strict_received": idle_strict_received,
                "idle_centers_delta": idle_centers_delta,
                "idle_forgotten_delta": idle_forgotten_delta,
                "cpu_s": round(cpu_s, 3) if cpu_s is not None else None,
                "cpu_cores_avg": round(cpu_cores_avg, 3) if cpu_cores_avg is not None else None,
                "cpu_pct_one_core": round(cpu_pct_one_core, 2) if cpu_pct_one_core is not None else None,
                "rss_start_mib": round(rss0, 2) if rss0 is not None else None,
                "rss_end_mib": round(rss1, 2) if rss1 is not None else None,
                "rss_delta_mib": round(rss_delta_mib, 2) if rss_delta_mib is not None else None,
                "active_rss_mib": round(rss1, 2) if rss1 is not None else None,
                "active_hwm_mib": round(hwm1, 2) if hwm1 is not None else (round(hwm0, 2) if hwm0 is not None else None),
                "parse_errors_total": parse_errors_total,
                "parse_error_samples": parse_error_samples,
                "protocol_errors_total": proto_errors_total,
                "protocol_error_samples": proto_error_samples,
                "disconnected": disconnected,
                "disconnected_reasons": disc_reasons,
                "validation": {
                    "valid": len(val_errors) == 0,
                    "errors": val_errors,
                    "warnings": val_warnings,
                },
            }
        finally:
            fleet.close()
            srv.stop_clean(rcon)
            if rcon is not None:
                rcon.close()


def run_suite_mobs500(args: argparse.Namespace, port_base: int) -> dict[str, Any]:
    vd = args.vd
    mob_count = args.mobs_count
    obs_count = args.observers
    duration_s = args.mobs_duration
    p_game, p_rcon = pick_free_ports(2, port_base + 100)
    with tempfile.TemporaryDirectory(prefix="xb-perf-mobs500-") as td:
        work_dir = os.path.join(td, "work")
        world_dir = os.path.join(td, "world")
        os.makedirs(work_dir, exist_ok=True)
        os.makedirs(world_dir, exist_ok=True)
        cmd = build_server_cmd(
            args.bin,
            work_dir,
            world_dir,
            port=p_game,
            rcon_port=p_rcon,
            rcon_password=DEFAULT_RCON_PASSWORD,
            vanilla_data=args.vanilla_data,
            generator=args.generator,
            seed=args.seed,
            view_distance=vd,
            threads=args.threads,
            max_players=max(20, obs_count + 8),
            taskset_cpus=args.taskset_server,
            extra_args=args.extra_arg,
        )
        srv = ServerHandle(cmd, ready_timeout=args.ready_timeout)
        rcon: Optional[s2.RconClient] = None
        fleet = FleetPump()
        try:
            proto, ver_name = detect_protocol(srv.game_port)
            rcon = connect_rcon_retry(srv.rcon_port, DEFAULT_RCON_PASSWORD, timeout=15.0)

            gr_notes = [
                _send_gamerule_checked(rcon, ["max_entity_cramming"], "0"),
                _send_gamerule_checked(rcon, ["spawn_mobs", "do_mob_spawning"], "false"),
                _send_gamerule_checked(rcon, ["advance_time"], "false"),
            ]
            rcon.exec("time set 18000", timeout=5.0)
            rcon.exec("difficulty normal", timeout=5.0)

            rcon.exec("fill -12 150 -12 12 150 12 minecraft:stone", timeout=10.0)
            rcon.exec("fill -12 151 -12 12 153 -12 minecraft:stone", timeout=10.0)
            rcon.exec("fill -12 151 12 12 153 12 minecraft:stone", timeout=10.0)
            rcon.exec("fill -12 151 -12 -12 153 12 minecraft:stone", timeout=10.0)
            rcon.exec("fill 12 151 -12 12 153 12 minecraft:stone", timeout=10.0)
            rcon.exec("fill -11 151 -11 11 154 11 minecraft:air", timeout=10.0)

            for i in range(obs_count):
                name = f"Obs{i:02d}"
                c = PerfClient(
                    "127.0.0.1",
                    srv.game_port,
                    name,
                    protocol_version=proto,
                    view_distance=vd,
                    timeout=20.0,
                )
                c.complete_login(forwarding_secret=None, timeout=15.0)
                c.complete_configuration(echo_known_packs=True, timeout=20.0)
                fleet.add(c)
                fleet.pump_until(
                    lambda cl=c: cl.play.login_data is not None and cl.play.player_position is not None,
                    timeout=15.0,
                )

            corners = [(-10, 156, -10), (10, 156, -10), (-10, 156, 10), (10, 156, 10)]
            for i, c in enumerate(fleet.clients):
                cx, cy, cz = corners[i % len(corners)]
                rcon.exec(f"gamemode creative {c.name}", timeout=5.0)
                rcon.exec(f"tp {c.name} {cx} {cy} {cz}", timeout=5.0)
            fleet.pump_for(0.5)
            for c in fleet.clients:
                c.send_flying_abilities(True)

            for i in range(mob_count):
                gx = (i % 21) - 10
                gz = ((i // 21) % 21) - 10
                rcon.exec(
                    f"summon minecraft:zombie {gx}.5 151 {gz}.5 "
                    "{PersistenceRequired:1b,Invulnerable:1b}",
                    timeout=5.0,
                )
                if (i + 1) % 25 == 0:
                    fleet.pump_once(timeout=0.002)

            fleet.pump_for(0.5)
            census_start_raw = rcon.exec("execute if entity @e[type=minecraft:zombie]", timeout=5.0)
            census_start = parse_entity_count(census_start_raw)

            cpu0 = read_proc_cpu_s(srv.pid)
            tick0 = parse_gametime(rcon.exec("time query gametime", timeout=5.0))
            t0 = time.monotonic()

            rtt_samples: list[float] = []
            tps_snapshots: list[dict[str, Optional[float]]] = []
            primary = fleet.clients[0]
            probe_idx = 0
            next_probe = t0 + 1.0
            deadline = t0 + duration_s
            while time.monotonic() < deadline:
                for c in fleet.clients:
                    if c.disconnect_reason is None:
                        c.send_client_tick_end()
                now = time.monotonic()
                if now >= next_probe:
                    probe_idx += 1
                    rtt_ms, tps_snap = _sample_tps_and_rtt(
                        rcon, primary, fleet, f"xb-m500-{probe_idx}"
                    )
                    if rtt_ms is not None:
                        rtt_samples.append(rtt_ms)
                    if tps_snap is not None:
                        tps_snapshots.append(tps_snap)
                    next_probe += 1.0
                rem = min(0.05, max(0.001, deadline - time.monotonic()))
                fleet.pump_for(rem)

            t1 = time.monotonic()
            tick1 = parse_gametime(rcon.exec("time query gametime", timeout=5.0))
            cpu1 = read_proc_cpu_s(srv.pid)
            final_tps_raw = rcon.exec("tps", timeout=5.0)
            final_tps = parse_xbeichen_tps(final_tps_raw)
            census_end_raw = rcon.exec("execute if entity @e[type=minecraft:zombie]", timeout=5.0)
            census_end = parse_entity_count(census_end_raw)
            active_rss, active_hwm = read_proc_mem_mib(srv.pid)

            wall_s = t1 - t0
            dticks = (tick1 - tick0) if (tick0 is not None and tick1 is not None) else None
            sustained_tps = (dticks / wall_s) if (dticks is not None and wall_s > 0.0) else None
            cpu_s = (cpu1 - cpu0) if (cpu0 is not None and cpu1 is not None) else None
            cpu_cores = (cpu_s / wall_s) if (cpu_s is not None and wall_s > 0.0) else None

            all_snaps = tps_snapshots + [final_tps]
            ring_means = [s["mean"] for s in all_snaps if s.get("mean") is not None]
            ring_p50s = [s["p50"] for s in all_snaps if s.get("p50") is not None]
            ring_p95s = [s["p95"] for s in all_snaps if s.get("p95") is not None]
            ring_p99s = [s["p99"] for s in all_snaps if s.get("p99") is not None]

            return {
                "protocol": proto,
                "version_name": ver_name,
                "mobs_requested": mob_count,
                "observers": obs_count,
                "gamerules": gr_notes,
                "census_start": census_start,
                "census_end": census_end,
                "census_start_raw": census_start_raw.strip(),
                "window_wall_s": round(wall_s, 3),
                "window_ticks": dticks,
                "sustained_tps": round(sustained_tps, 3) if sustained_tps is not None else None,
                "mspt_ring_final": final_tps,
                "mspt_ring_avg_mean": round(sum(ring_means) / len(ring_means), 3) if ring_means else None,
                "mspt_ring_max_p50": max(ring_p50s) if ring_p50s else None,
                "mspt_ring_max_p95": max(ring_p95s) if ring_p95s else None,
                "mspt_ring_max_p99": max(ring_p99s) if ring_p99s else None,
                "cpu_s": round(cpu_s, 3) if cpu_s is not None else None,
                "cpu_cores_avg": round(cpu_cores, 3) if cpu_cores is not None else None,
                "rtt_ms_stats": compute_percentiles(rtt_samples),
                "active_rss_mib": round(active_rss, 2) if active_rss is not None else None,
                "active_hwm_mib": round(active_hwm, 2) if active_hwm is not None else None,
            }
        finally:
            fleet.close()
            srv.stop_clean(rcon)
            if rcon is not None:
                rcon.close()


# ---------------------------------------------------------------------------
# CLI & Self-Test
# ---------------------------------------------------------------------------


def _fmt(v: Optional[float]) -> str:
    return f"{v:.2f}" if v is not None else "N/A"


def _delta_pair(before: Optional[float], after: Optional[float]) -> dict[str, Optional[float]]:
    if before is None or after is None:
        return {"before": before, "after": after, "delta": None, "pct": None}
    delta = round(after - before, 4)
    pct = round((after - before) / before * 100.0, 2) if before != 0 else None
    return {"before": before, "after": after, "delta": delta, "pct": pct}


def compute_compare_deltas(before: dict[str, Any], after: dict[str, Any]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    b_size = before.get("binary_size_mib")
    if b_size is None:
        b_size = (before.get("boot") or {}).get("binary_size_mib")
    a_size = after.get("binary_size_mib")
    if a_size is None:
        a_size = (after.get("boot") or {}).get("binary_size_mib")
    if b_size is not None or a_size is not None:
        out["binary"] = {
            "size_mib": _delta_pair(
                round(b_size, 3) if b_size is not None else None,
                round(a_size, 3) if a_size is not None else None,
            ),
        }
    if "stream20" in before and "stream20" in after:
        sb = before["stream20"]
        sa = after["stream20"]
        sbr = sb.get("mspt_ring_final") or {}
        sar = sa.get("mspt_ring_final") or {}
        out["stream20"] = {
            "chunks_strict_new_unique_4s": _delta_pair(
                sb.get("chunks_strict_new_unique_4s"), sa.get("chunks_strict_new_unique_4s")
            ),
            "chunks_strict_4s": _delta_pair(sb.get("chunks_strict_4s"), sa.get("chunks_strict_4s")),
            "chunks_strict_window": _delta_pair(
                sb.get("chunks_strict_window"), sa.get("chunks_strict_window")
            ),
            "mspt_mean_ms": _delta_pair(sbr.get("mean"), sar.get("mean")),
            "mspt_p50_ms": _delta_pair(sbr.get("p50"), sar.get("p50")),
            "mspt_p99_ms": _delta_pair(sbr.get("p99"), sar.get("p99")),
            "rtt_ms_4s_p99": _delta_pair(
                (sb.get("rtt_ms_4s_stats") or {}).get("p99"),
                (sa.get("rtt_ms_4s_stats") or {}).get("p99"),
            ),
            "rtt_ms_p99": _delta_pair(
                (sb.get("rtt_ms_stats") or {}).get("p99"),
                (sa.get("rtt_ms_stats") or {}).get("p99"),
            ),
            "cpu_4s_s": _delta_pair(sb.get("cpu_4s_s"), sa.get("cpu_4s_s")),
            "active_rss_mib": _delta_pair(sb.get("active_rss_mib"), sa.get("active_rss_mib")),
            "hwm_4s_mib": _delta_pair(sb.get("hwm_4s_mib"), sa.get("hwm_4s_mib")),
            "active_hwm_mib": _delta_pair(sb.get("active_hwm_mib"), sa.get("active_hwm_mib")),
        }
    if "idle20" in before and "idle20" in after:
        ib = before["idle20"]
        ia = after["idle20"]
        out["idle20"] = {
            "mspt_64_mean_ms": _delta_pair(ib.get("mspt_64_mean_ms"), ia.get("mspt_64_mean_ms")),
            "mspt_64_p50_ms": _delta_pair(ib.get("mspt_64_p50_ms"), ia.get("mspt_64_p50_ms")),
            "mspt_64_p99_ms": _delta_pair(ib.get("mspt_64_p99_ms"), ia.get("mspt_64_p99_ms")),
            "cpu_s": _delta_pair(ib.get("cpu_s"), ia.get("cpu_s")),
            "active_rss_mib": _delta_pair(ib.get("active_rss_mib"), ia.get("active_rss_mib")),
            "active_hwm_mib": _delta_pair(ib.get("active_hwm_mib"), ia.get("active_hwm_mib")),
        }
    if "boot" in before and "boot" in after:
        boot_d: dict[str, Any] = {}
        b_cfgs = {c["threads"]: c for c in before["boot"].get("configs", [])}
        a_cfgs = {c["threads"]: c for c in after["boot"].get("configs", [])}
        for th in sorted(set(b_cfgs) & set(a_cfgs)):
            boot_d[f"{th}c"] = {
                "boot_ms_p50": _delta_pair(
                    b_cfgs[th]["boot_ms_stats"].get("p50"),
                    a_cfgs[th]["boot_ms_stats"].get("p50"),
                ),
                "idle_rss_mib_median": _delta_pair(
                    b_cfgs[th].get("idle_rss_mib_median"),
                    a_cfgs[th].get("idle_rss_mib_median"),
                ),
            }
        if boot_d:
            out["boot"] = boot_d
    if "mobs500" in before and "mobs500" in after:
        mb = before["mobs500"]
        ma = after["mobs500"]
        mbr = mb.get("mspt_ring_final") or {}
        mar = ma.get("mspt_ring_final") or {}
        out["mobs500"] = {
            "mspt_ring_final_mean": _delta_pair(mbr.get("mean"), mar.get("mean")),
            "mspt_ring_final_p50": _delta_pair(mbr.get("p50"), mar.get("p50")),
            "mspt_ring_final_p99": _delta_pair(mbr.get("p99"), mar.get("p99")),
            "cpu_s": _delta_pair(mb.get("cpu_s"), ma.get("cpu_s")),
            "active_rss_mib": _delta_pair(mb.get("active_rss_mib"), ma.get("active_rss_mib")),
            "active_hwm_mib": _delta_pair(mb.get("active_hwm_mib"), ma.get("active_hwm_mib")),
        }
    return out


def collect_validation_errors(report: dict[str, Any]) -> list[str]:
    errors: list[str] = []
    if report.get("mode") == "compare":
        for label in ("before", "after"):
            sub = report.get(label)
            if isinstance(sub, dict):
                for err in collect_validation_errors(sub):
                    errors.append(f"[{label}] {err}")
        return errors
    for suite in ("stream20", "idle20"):
        sec = report.get(suite)
        if isinstance(sec, dict):
            val = sec.get("validation") or {}
            for err in val.get("errors", []):
                errors.append(f"[{suite}] {err}")
    return errors


def print_summary(report: dict[str, Any]) -> None:
    if report.get("mode") == "compare":
        print_summary(report["before"])
        print_summary(report["after"])
        before_lbl = str(report.get("before_label") or report.get("before", {}).get("label") or "baseline")
        after_lbl = str(report.get("after_label") or report.get("after", {}).get("label") or "pgo")
        print(f"\n=== XBeichen Perf v2 Comparison ({after_lbl} vs {before_lbl}) ===")
        rows: list[tuple[str, str, str, str]] = []
        deltas = report.get("delta") or {}
        for suite, metrics in deltas.items():
            for k, row in metrics.items():
                if isinstance(row, dict) and "delta" in row:
                    b_s = _fmt(row.get("before")) if isinstance(row.get("before"), (int, float)) else "N/A"
                    a_s = _fmt(row.get("after")) if isinstance(row.get("after"), (int, float)) else "N/A"
                    if row.get("delta") is None:
                        d_s = "N/A"
                    elif row.get("pct") is not None:
                        d_s = f"{row['delta']:+.2f} ({row['pct']:+.1f}%)"
                    else:
                        d_s = f"{row['delta']:+.2f}"
                    rows.append((f"{suite}.{k}", b_s, a_s, d_s))
                elif isinstance(row, dict):
                    for sk, srow in row.items():
                        b_s = _fmt(srow.get("before")) if isinstance(srow.get("before"), (int, float)) else "N/A"
                        a_s = _fmt(srow.get("after")) if isinstance(srow.get("after"), (int, float)) else "N/A"
                        if srow.get("delta") is None:
                            d_s = "N/A"
                        elif srow.get("pct") is not None:
                            d_s = f"{srow['delta']:+.2f} ({srow['pct']:+.1f}%)"
                        else:
                            d_s = f"{srow['delta']:+.2f}"
                        rows.append((f"{suite}.{k}.{sk}", b_s, a_s, d_s))
        if rows:
            w_m = max(len("Metric"), max(len(r[0]) for r in rows))
            w_b = max(len(before_lbl), max(len(r[1]) for r in rows))
            w_a = max(len(after_lbl), max(len(r[2]) for r in rows))
            w_d = max(len("Delta (%)"), max(len(r[3]) for r in rows))
            print(f"  {'Metric':<{w_m}}  {before_lbl:>{w_b}}  {after_lbl:>{w_a}}  {'Delta (%)':>{w_d}}")
            print(f"  {'-' * w_m}  {'-' * w_b}  {'-' * w_a}  {'-' * w_d}")
            for m_s, b_s, a_s, d_s in rows:
                print(f"  {m_s:<{w_m}}  {b_s:>{w_b}}  {a_s:>{w_a}}  {d_s:>{w_d}}")
        return

    lbl = report.get("label")
    hdr = f"{lbl} ({report.get('bin')})" if lbl else str(report.get("bin"))
    print(f"\n=== XBeichen Perf v2 Summary: {hdr} ===")
    if "boot" in report:
        b = report["boot"]
        print(f"Binary size: {b.get('binary_size_mib'):.2f} MiB" if b.get("binary_size_mib") is not None else "Binary size: N/A")
        for cfg in b.get("configs", []):
            st = cfg["boot_ms_stats"]
            print(
                f"  [boot {cfg['threads']}c] median={st['p50']:.1f}ms "
                f"(min={st['min']:.1f}, max={st['max']:.1f}) "
                f"cpu={cfg['boot_cpu_s_median']}s "
                f"idle_rss={cfg['idle_rss_mib_median']}MiB hwm={cfg['idle_hwm_mib_median']}MiB"
            )
    if "stream20" in report:
        s = report["stream20"]
        rf = s.get("mspt_ring_final") or {}
        rt = s.get("rtt_ms_stats") or {}
        rt4 = s.get("rtt_ms_4s_stats") or {}
        cmp_d = s.get("comparison") or {}
        val = s.get("validation") or {}
        ref_txt = ""
        if cmp_d.get("historical_ref_chunks") is not None:
            ref_txt = (
                f" vs_ref({cmp_d['historical_ref_chunks']})={cmp_d.get('strict_new_unique_4s_vs_ref')}"
            )
        print(
            f"  [stream20 {s.get('profile', 'default')} p={s['players']} vd={s['vd']} origin=({s.get('origin_x')},{s.get('origin_z')})] "
            f"init={s['init_min']}/{s['init_max']}/{s['ring_target']} (full={s['init_full_players']}/{s['players']}, wait={s['init_wait_s']}s) "
            f"4s_strict_new_uniq={s.get('chunks_strict_new_unique_4s')} "
            f"4s_strict_wire={s.get('chunks_strict_4s')} "
            f"dup={s.get('chunks_strict_dup_unforgotten_4s', 0)} resent_init={s.get('chunks_strict_resent_init_4s', 0)} "
            f"overrun={s.get('chunks_strict_overrun_after_4s', 0)} "
            f"walk+1s={s['chunks_strict_window']}/{s['chunks_window']}{ref_txt} "
            f"centers_d={s['centers_delta']} forgot={s['forgotten_window']} "
            f"TPS={s['sustained_tps']} ({s['window_ticks']}t/{s['window_wall_s']}s) "
            f"MSPT(final)={rf.get('mean')}/{rf.get('p50')}/{rf.get('p95')}/{rf.get('p99')}ms "
            f"RTT4s(p99)={_fmt(rt4.get('p99'))}ms "
            f"RTT(p50/p95/p99)={_fmt(rt.get('p50'))}/{_fmt(rt.get('p95'))}/{_fmt(rt.get('p99'))}ms "
            f"cpu4s={s.get('cpu_4s_s')}s cpu={s['cpu_s']}s rss={s['active_rss_mib']}MiB hwm={s['active_hwm_mib']}MiB "
            f"disc={len(s.get('disconnected', []))} valid={val.get('valid')}"
        )
        for err in val.get("errors", []):
            print(f"    ERROR: {err}")
        for warn in val.get("warnings", []):
            print(f"    WARN: {warn}")
    if "idle20" in report:
        i2 = report["idle20"]
        val = i2.get("validation") or {}
        print(
            f"  [idle20 {i2.get('profile', 'default')} p={i2['players']} vd={i2['vd']}] "
            f"init={i2['init_min']}/{i2['init_max']}/{i2['ring_target']} "
            f"settled={i2.get('settle_complete')} ({i2.get('settle_wait_s')}s) "
            f"ticks={i2.get('window_ticks')} flushed64={i2.get('ring_flushed_64_ticks')} "
            f"MSPT64(mean/p50/p95/p99)={_fmt(i2.get('mspt_64_mean_ms'))}/{_fmt(i2.get('mspt_64_p50_ms'))}/"
            f"{_fmt(i2.get('mspt_64_p95_ms'))}/{_fmt(i2.get('mspt_64_p99_ms'))}ms "
            f"(target<={_fmt(i2.get('target_mean_ms'))}ms, ok={i2.get('meets_target_mean')}) "
            f"cpu={i2.get('cpu_s')}s ({i2.get('cpu_pct_one_core')}%) "
            f"rss={i2.get('active_rss_mib')}MiB hwm={i2.get('active_hwm_mib')}MiB "
            f"chunks={i2.get('idle_chunks_received', 0)} disc={len(i2.get('disconnected', []))} valid={val.get('valid')}"
        )
        for err in val.get("errors", []):
            print(f"    ERROR: {err}")
        for warn in val.get("warnings", []):
            print(f"    WARN: {warn}")
    if "mobs500" in report:
        m = report["mobs500"]
        rf = m.get("mspt_ring_final") or {}
        rt = m.get("rtt_ms_stats") or {}
        print(
            f"  [mobs500 n={m['mobs_requested']}] census={m['census_start']}->{m['census_end']} "
            f"TPS={m['sustained_tps']} ({m['window_ticks']}t/{m['window_wall_s']}s) "
            f"MSPT(final)={rf.get('mean')}/{rf.get('p50')}/{rf.get('p95')}/{rf.get('p99')}ms "
            f"MSPT(avg_mean)={m.get('mspt_ring_avg_mean')}ms "
            f"cpu={m['cpu_s']}s ({m['cpu_cores_avg']}c) "
            f"RTT(p50/p95/p99)={_fmt(rt.get('p50'))}/{_fmt(rt.get('p95'))}/{_fmt(rt.get('p99'))}ms "
            f"rss={m['active_rss_mib']}MiB hwm={m['active_hwm_mib']}MiB"
        )


def _encode_chunk_fixture_custom(
    cx: int,
    cz: int,
    *,
    biome_bits: int = 0,
    biome_palette_len: int = 1,
    sections: int = s2.OVERWORLD_SECTIONS,
) -> bytes:
    w = s2.PacketWriter()
    w.write_i32_be(cx)
    w.write_i32_be(cz)
    w.write_varint(2)
    for hm_type in (1, 4):
        w.write_varint(hm_type)
        w.write_varint(37)
        w.write_bytes(b"\x00" * (37 * 8))

    sec = s2.PacketWriter()
    for si in range(sections):
        sec.write_u16_be(4096 if si == 0 else 0)
        sec.write_u16_be(0)
        sec.write_u8(0)
        sec.write_varint(1 if si == 0 else 0)
        if si == 0 and biome_bits > 0:
            sec.write_u8(biome_bits)
            if 1 <= biome_bits <= 8:
                sec.write_varint(biome_palette_len)
                for p in range(biome_palette_len):
                    sec.write_varint(p)
            longs = _packed_long_count(biome_bits, 4096)
            sec.write_bytes(b"\x00" * (longs * 8))
        else:
            sec.write_u8(0)
            sec.write_varint(0)
    sec_bytes = sec.to_bytes()
    w.write_varint(len(sec_bytes))
    w.write_bytes(sec_bytes)
    w.write_varint(0)

    light_sections = sections + 2
    mask = (1 << light_sections) - 1
    mask_bytes = mask.to_bytes((light_sections + 7) // 8, "little")
    for bm in (mask_bytes, b"", b"", mask_bytes):
        w.write_varint(len(bm))
        w.write_bytes(bm)
    w.write_varint(light_sections)
    for _ in range(light_sections):
        w.write_varint(s2.LIGHT_LAYER_BYTES)
        w.write_bytes(b"\xFF" * s2.LIGHT_LAYER_BYTES)
    w.write_varint(0)
    return w.to_bytes()


def run_self_test() -> None:
    xb = parse_xbeichen_tps(
        "TPS: 19.95 (tick=240, mspt=12.4ms, mean=14.2ms, p50=13.0ms, p95=21.5ms, p99=28.9ms, n=64)"
    )
    assert xb["tps"] == 19.95
    assert xb["tick"] == 240.0
    assert xb["mspt_last"] == 12.4
    assert xb["mean"] == 14.2
    assert xb["p50"] == 13.0
    assert xb["p95"] == 21.5
    assert xb["p99"] == 28.9
    assert xb["n"] == 64.0

    van = parse_xbeichen_tps(
        "The game is running normally\nAverage time per tick: 8.5ms\nP50: 7.1ms P95: 12.3ms P99: 15.6ms"
    )
    assert van["mean"] == 8.5 and van["p99"] == 15.6

    assert parse_gametime("The time is 12345") == 12345
    assert parse_entity_count("Test passed. Count: 500") == 500
    assert parse_entity_count("Test passed, count: 42") == 42
    assert parse_entity_count("Test failed. Count: 0") == 0

    rss, hwm = parse_proc_mem_status("Name:\txbeichen\nVmHWM:\t131072 kB\nVmRSS:\t102400 kB\n")
    assert rss == 100.0 and hwm == 128.0

    st = compute_percentiles([10.0, 20.0, 30.0, 40.0, 50.0])
    assert st["mean"] == 30.0 and st["p50"] == 30.0 and st["min"] == 10.0 and st["max"] == 50.0
    assert expected_chunk_ring(6) == 169
    assert expected_chunk_ring(2) == 25

    # Strict 778/779 chunk parser: 4-bit & 8-bit indirect biomes + 9-bit direct biomes
    for b_bits, b_plen in ((0, 1), (4, 10), (8, 65), (9, 0)):
        pkt = _encode_chunk_fixture_custom(-3, 5, biome_bits=b_bits, biome_palette_len=b_plen)
        parsed = parse_level_chunk_with_light_strict(pkt, expected_sections=s2.OVERWORLD_SECTIONS)
        assert parsed["x"] == -3 and parsed["z"] == 5 and parsed["section_count"] == 24
        assert parsed["sky_light_count"] == 26 and parsed["block_light_count"] == 0

    # Strict chunk parser rejects trailing bytes, invalid palette_len, and overlapping light masks
    bad_trailing = _encode_chunk_fixture_custom(0, 0) + b"\x00"
    try:
        parse_level_chunk_with_light_strict(bad_trailing, expected_sections=s2.OVERWORLD_SECTIONS)
        raise AssertionError("expected trailing bytes error")
    except s2.E2EError:
        pass

    bad_plen = _encode_chunk_fixture_custom(0, 0, biome_bits=4, biome_palette_len=17)
    try:
        parse_level_chunk_with_light_strict(bad_plen, expected_sections=s2.OVERWORLD_SECTIONS)
        raise AssertionError("expected palette_len out-of-range error")
    except s2.E2EError:
        pass

    # Preset resolution: default vs --vanilla-preset vs explicit override
    a_def = parse_args([])
    s_def = resolve_stream_profile(a_def)
    assert s_def["profile"] == "default"
    assert s_def["tp_origin"] == "spawn" and s_def["tp_radius"] == 8.0
    assert s_def["init_timeout"] == 25.0 and s_def["max_players"] == 28
    assert s_def["probe_every_steps"] == 4 and not s_def["disable_mob_spawning"]
    assert s_def["time_set"] is None and not s_def["tick_end_when_done"]
    assert s_def["historical_chunks_ref"] is None

    a_vp = parse_args(["--vanilla-preset"])
    s_vp = resolve_stream_profile(a_vp)
    assert s_vp["profile"] == "vanilla-preset"
    assert s_vp["tp_origin"] == "world" and s_vp["tp_radius"] == 400.0
    assert s_vp["tp_y"] == 160.0 and s_vp["init_timeout"] == 60.0
    assert s_vp["max_players"] == 32 and s_vp["probe_every_steps"] == 10
    assert s_vp["disable_mob_spawning"] and s_vp["time_set"] == 6000
    assert s_vp["tick_end_when_done"] and s_vp["historical_chunks_ref"] == 542

    a_ovr = parse_args(["--vanilla-preset", "--tp-radius", "123.5", "--probe-every-steps", "5", "--no-disable-mob-spawning"])
    s_ovr = resolve_stream_profile(a_ovr)
    assert s_ovr["tp_radius"] == 123.5 and s_ovr["probe_every_steps"] == 5
    assert not s_ovr["disable_mob_spawning"] and s_ovr["tp_origin"] == "world"

    # PerfClient 4.000s monotonic cap + duplicate + overrun audit offline test
    c = PerfClient.__new__(PerfClient)
    c.name = "Test00"
    c.view_distance = 6
    c.play = s2.PlayState()
    c.strict_chunks = 0
    c.raw_chunks = 0
    c.chunks_received_total = 0
    c.parse_errors = 0
    c.parse_error_samples = []
    c.protocol_errors = 0
    c.protocol_error_samples = []
    c.init_duplicates = 0
    c._loaded_strict_coords = set()
    c.chunk_centers = []
    c.forgotten_chunks = set()
    c.forget_events = 0
    c.chat_events = deque(maxlen=16)
    c.last_pos = (0.0, 160.0, 0.0)
    c.tp_count = 0
    c.disconnect_reason = None
    c._send_lock = threading.Lock()
    c.last_center = None
    c._settle_tracking = False
    c.settle_chunk_packets = 0
    c.settle_center_packets = 0
    c.settle_forget_packets = 0
    c._win_4s_active = False
    c._win_full_active = False
    c._win_t0 = 0.0
    c._win_cap_deadline = 0.0
    c._win_init_strict_coords = set()
    c._win_strict_path_bounds = None
    c._reset_window_metrics()

    c.handle_play_packet(s2.PLAY_CB_LEVEL_CHUNK_WITH_LIGHT, _encode_chunk_fixture_custom(0, 0))
    assert c.strict_loaded_count() == 1
    now_t = time.monotonic()
    c.start_window(now_t, now_t + 10.0, 0, 0)
    c.handle_play_packet(s2.PLAY_CB_LEVEL_CHUNK_WITH_LIGHT, _encode_chunk_fixture_custom(0, 0))  # resent init
    c.handle_play_packet(s2.PLAY_CB_LEVEL_CHUNK_WITH_LIGHT, _encode_chunk_fixture_custom(1, 0))  # new unique
    c.handle_play_packet(s2.PLAY_CB_LEVEL_CHUNK_WITH_LIGHT, _encode_chunk_fixture_custom(1, 0))  # dup unforgotten
    c.handle_play_packet(s2.PLAY_CB_LEVEL_CHUNK_WITH_LIGHT, _encode_chunk_fixture_custom(20, 20))  # outside vd+1
    assert c.win4s_strict_total == 4
    assert len(c.win4s_strict_unique) == 3
    assert len(c.win4s_strict_new_unique) == 2
    assert c.win4s_strict_resent_init == 1
    assert c.win4s_strict_dup_unforgotten == 2
    assert c.win4s_strict_outside_vd_plus_1 == 1
    c._win_cap_deadline = now_t - 1.0  # simulate deadline expired
    c.handle_play_packet(s2.PLAY_CB_LEVEL_CHUNK_WITH_LIGHT, _encode_chunk_fixture_custom(2, 0))
    assert c.win4s_strict_total == 4
    assert c.win4s_overrun_strict_after_cap == 1
    assert len(c.win_full_strict_new_unique) == 3

    deltas = compute_compare_deltas(
        {
            "binary_size_mib": 10.0,
            "stream20": {
                "chunks_strict_new_unique_4s": 500,
                "chunks_strict_4s": 500,
                "chunks_strict_window": 542,
                "mspt_ring_final": {"mean": 20.0, "p50": 18.0, "p99": 40.0},
                "rtt_ms_4s_stats": {"p99": 12.0},
                "active_rss_mib": 300.0,
                "active_hwm_mib": 350.0,
            },
            "mobs500": {
                "mspt_ring_final": {"mean": 30.0, "p50": 28.0, "p99": 50.0},
                "active_rss_mib": 400.0,
                "active_hwm_mib": 450.0,
            },
        },
        {
            "binary_size_mib": 10.5,
            "stream20": {
                "chunks_strict_new_unique_4s": 1400,
                "chunks_strict_4s": 1400,
                "chunks_strict_window": 1400,
                "mspt_ring_final": {"mean": 15.0, "p50": 14.0, "p99": 30.0},
                "rtt_ms_4s_stats": {"p99": 9.0},
                "active_rss_mib": 290.0,
                "active_hwm_mib": 340.0,
            },
            "mobs500": {
                "mspt_ring_final": {"mean": 24.0, "p50": 22.0, "p99": 40.0},
                "active_rss_mib": 390.0,
                "active_hwm_mib": 440.0,
            },
        },
    )
    assert deltas["binary"]["size_mib"]["delta"] == 0.5
    assert deltas["stream20"]["chunks_strict_new_unique_4s"]["delta"] == 900
    assert deltas["stream20"]["mspt_p50_ms"]["pct"] == -22.22
    assert deltas["mobs500"]["mspt_ring_final_p50"]["delta"] == -6.0
    lbl_args = parse_args(["--label", "no-pgo", "--compare-label", "pgo-full"])
    assert lbl_args.label == "no-pgo" and lbl_args.compare_label == "pgo-full"
    assert collect_validation_errors({"stream20": {"validation": {"valid": False, "errors": ["boom"]}}}) == [
        "[stream20] boom"
    ]

    cmd = build_server_cmd(
        "/tmp/xb",
        "/tmp/w",
        "/tmp/wl",
        port=31001,
        rcon_port=31002,
        rcon_password="pw",
        vanilla_data="/vd",
        generator="vanilla",
        seed=424242,
        view_distance=6,
        threads=4,
        max_players=28,
    )
    assert "--generator" in cmd and "vanilla" in cmd and "--threads" in cmd and "4" in cmd
    assert "--export-rt" not in cmd

    ps = pick_free_ports(2, 31180, 19)
    assert len(ps) == 2 and ps[0] != ps[1]
    print("self-test OK")


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    ap = argparse.ArgumentParser(description="XBeichen Perf v2 benchmark harness")
    ap.add_argument("--bin", default=DEFAULT_BIN, help="Path to xbeichen binary")
    ap.add_argument("--label", default="baseline", help="Display label for --bin in summaries and comparisons (default: baseline)")
    ap.add_argument("--compare-bin", default=None, help="Optional second binary for before/after comparison using the same CLI")
    ap.add_argument("--compare-label", default="pgo", help="Display label for --compare-bin in summaries and comparisons (default: pgo)")
    ap.add_argument("--suite", default="all", choices=["boot", "stream20", "idle20", "mobs500", "all"])
    ap.add_argument(
        "--vanilla-preset",
        action="store_true",
        help="Use full-Vanilla benchmark preset (world (0,0) origin, tp_radius=400, init_timeout=60, max_players=32, probe every 10th step, mob spawning off, advance_time off, time set 6000, tick_end for all clients)",
    )
    ap.add_argument("--vanilla-data", default=DEFAULT_VANILLA_DATA)
    ap.add_argument("--seed", type=int, default=DEFAULT_SEED)
    ap.add_argument("--generator", default=DEFAULT_GENERATOR)
    ap.add_argument("--vd", type=int, default=DEFAULT_VD)
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--trials", type=int, default=3, help="Trials for boot suite")
    ap.add_argument("--players", type=int, default=20)
    ap.add_argument("--max-players", type=int, default=None, help="Server --max-players (default: max(20, players+8); --vanilla-preset: max(32, players))")
    ap.add_argument("--borders", type=int, default=6)
    ap.add_argument("--speed", type=float, default=2.0, help="Blocks per tick")
    ap.add_argument("--tp-origin", choices=["spawn", "world"], default=None, help="TP ring center (default: spawn; --vanilla-preset: world (0,0))")
    ap.add_argument("--tp-radius", type=float, default=None, help="Initial radial /tp offset from center in blocks (default: 8.0; --vanilla-preset: 400.0)")
    ap.add_argument("--tp-y", type=float, default=None, help="Initial /tp and flight Y coordinate (default: 160.0)")
    ap.add_argument("--init-timeout", type=float, default=None, help="Seconds to wait for full strict init ring (default: 25.0; --vanilla-preset: 60.0)")
    ap.add_argument("--probe-every-steps", type=int, default=None, help="Sample RCON say+tps every N walk steps (default: 4; --vanilla-preset: 10)")
    ap.add_argument("--disable-mob-spawning", action=argparse.BooleanOptionalAction, default=None, help="Disable spawn_mobs/do_mob_spawning before logins (default: false; --vanilla-preset: true)")
    ap.add_argument("--time-set", type=int, default=None, help="Run `time set <N>` before logins when >= 0 (default: disabled; --vanilla-preset: 6000)")
    ap.add_argument("--tick-end-when-done", action=argparse.BooleanOptionalAction, default=None, help="Send CLIENT_TICK_END for finished bots each step (default: false; --vanilla-preset: true)")
    ap.add_argument("--stream-window-s", type=float, default=DEFAULT_STREAM_WINDOW_S, help="Exact monotonic wall-time cap for strict stream20 primary chunk count (default: 4.0)")
    ap.add_argument("--trailing-pump-s", type=float, default=DEFAULT_TRAILING_PUMP_S, help="Trailing pump seconds after walk for legacy walk+trailing comparison (default: 1.0)")
    ap.add_argument("--idle-duration", type=float, default=DEFAULT_IDLE_DURATION_S, help="Minimum settled idle20 window seconds; always waits >= 64 ticks (default: 5.0)")
    ap.add_argument("--idle-settle-quiet-s", type=float, default=DEFAULT_IDLE_SETTLE_QUIET_S, help="Continuous zero-chunk/center/forget quiet seconds before idle20 timing (default: 2.0)")
    ap.add_argument("--idle-settle-timeout", type=float, default=DEFAULT_IDLE_SETTLE_TIMEOUT_S, help="Max seconds to wait for pending streaming to settle in idle20 (default: 30.0)")
    ap.add_argument("--idle-tick-end", action=argparse.BooleanOptionalAction, default=True, help="Send CLIENT_TICK_END every 50ms per client during idle20 with zero movement (default: true)")
    ap.add_argument("--historical-chunks-ref", type=int, default=None, help="Optional reference chunk count for comparison (default in --vanilla-preset 20p vd=6 6b 2b/t seed 424242: 542)")
    ap.add_argument("--mobs-count", type=int, default=500)
    ap.add_argument("--mobs-duration", type=float, default=10.0)
    ap.add_argument("--observers", type=int, default=4)
    ap.add_argument("--port-base", type=int, default=DEFAULT_PORT_BASE)
    ap.add_argument("--ready-timeout", type=float, default=60.0)
    ap.add_argument("--taskset-server", default=None, help="CPU list for 4c server, e.g. 0-3")
    ap.add_argument("--taskset-1c", default=None, help="CPU list for 1c boot, e.g. 0")
    ap.add_argument("--extra-arg", action="append", default=[], help="Extra flag passed to server")
    ap.add_argument("--json-out", default=None)
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args(raw_argv)

    vp = bool(args.vanilla_preset)
    if args.tp_origin is None:
        args.tp_origin = "world" if vp else "spawn"
    if args.tp_radius is None:
        args.tp_radius = 400.0 if vp else 8.0
    if args.tp_y is None:
        args.tp_y = 160.0
    if args.init_timeout is None:
        args.init_timeout = 60.0 if vp else 25.0
    if args.probe_every_steps is None:
        args.probe_every_steps = 10 if vp else 4
    if args.disable_mob_spawning is None:
        args.disable_mob_spawning = vp
    if args.time_set is None:
        args.time_set = 6000 if vp else None
    if args.tick_end_when_done is None:
        args.tick_end_when_done = vp
    if (
        args.historical_chunks_ref is None
        and vp
        and args.players == 20
        and args.vd == 6
        and args.borders == 6
        and args.speed == 2.0
        and args.seed == DEFAULT_SEED
    ):
        args.historical_chunks_ref = HISTORICAL_VANILLA_CHUNKS_REF

    if args.players <= 0:
        ap.error("--players must be >= 1")
    if args.max_players is not None and args.max_players < args.players:
        ap.error("--max-players must be >= --players")
    if args.vd < 1:
        ap.error("--vd must be >= 1")
    if args.borders < 0:
        ap.error("--borders must be >= 0")
    if args.speed <= 0:
        ap.error("--speed must be > 0")
    if args.probe_every_steps <= 0:
        ap.error("--probe-every-steps must be >= 1")
    if args.stream_window_s <= 0:
        ap.error("--stream-window-s must be > 0")
    if args.trailing_pump_s < 0:
        ap.error("--trailing-pump-s must be >= 0")
    if args.idle_duration < 0:
        ap.error("--idle-duration must be >= 0")
    if args.idle_settle_quiet_s < 0:
        ap.error("--idle-settle-quiet-s must be >= 0")
    if args.idle_settle_timeout <= 0:
        ap.error("--idle-settle-timeout must be > 0")

    args._cli_argv = raw_argv
    return args


def _run_selected_suites(args: argparse.Namespace) -> dict[str, Any]:
    report: dict[str, Any] = {
        "bin": args.bin,
        "label": getattr(args, "label", "baseline"),
        "binary_size_mib": file_size_mib(args.bin),
        "profile": "vanilla-preset" if args.vanilla_preset else "default",
        "seed": args.seed,
        "generator": args.generator,
        "vd": args.vd,
        "threads": args.threads,
        "taskset_server": args.taskset_server,
        "settings": resolve_stream_profile(args),
        "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    }
    if args.suite in ("boot", "all"):
        report["boot"] = run_suite_boot(args, args.port_base)
    if args.suite in ("stream20", "all"):
        report["stream20"] = run_suite_stream20(args, args.port_base)
    if args.suite in ("idle20", "all"):
        report["idle20"] = run_suite_idle20(args, args.port_base)
    if args.suite in ("mobs500", "all"):
        report["mobs500"] = run_suite_mobs500(args, args.port_base)
    return report


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        run_self_test()
        return 0
    if not os.path.isfile(args.bin):
        print(f"ERROR: binary not found: {args.bin}", file=sys.stderr)
        return 2
    if args.compare_bin is not None and not os.path.isfile(args.compare_bin):
        print(f"ERROR: compare binary not found: {args.compare_bin}", file=sys.stderr)
        return 2

    if args.compare_bin is not None:
        before_args = copy.copy(args)
        after_args = copy.copy(args)
        after_args.bin = args.compare_bin
        after_args.label = args.compare_label
        before_report = _run_selected_suites(before_args)
        after_report = _run_selected_suites(after_args)
        report: dict[str, Any] = {
            "mode": "compare",
            "before_label": args.label,
            "after_label": args.compare_label,
            "before_bin": args.bin,
            "after_bin": args.compare_bin,
            "settings": resolve_stream_profile(args),
            "timestamp_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "before": before_report,
            "after": after_report,
            "delta": compute_compare_deltas(before_report, after_report),
        }
    else:
        report = _run_selected_suites(args)

    print_summary(report)
    if args.json_out:
        os.makedirs(os.path.dirname(os.path.abspath(args.json_out)), exist_ok=True)
        with open(args.json_out, "w", encoding="utf-8") as fh:
            json.dump(report, fh, indent=2)

    val_errors = collect_validation_errors(report)
    if val_errors:
        print("VALIDATION FAILED:", file=sys.stderr)
        for err in val_errors:
            print(f"  - {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
