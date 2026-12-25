#!/usr/bin/env python3
"""Frozen-tick lockstep parity runner: BeichenMC (Rust) vs XBeichen (Blood).

Boots both MC 26.4.1 (protocol 779) servers on ephemeral loopback ports in
temporary flat worlds with RCON enabled, connects a minimal protocol-779
spectator keep-alive client to each, then runs BeichenMC's official frozen-tick
scenarios from `beichenmc/tools/lockstep/scenarios/*.json`:

  mob_fall_noai, sand, falling_anvil, mob_in_water, mob_on_ice,
  item_in_water, item_on_ice, arrow, ender_pearl

For each scenario both servers are frozen (`tick freeze`), the setup commands
run, and every tick both are stepped with `tick step 1` + `time query gametime`
confirmation. The tagged entity's Pos/Motion fields are read with
`data get entity @e[tag=<tag>,limit=1] <field>` and compared numerically (the
two servers print doubles with different whitespace). The first divergence
stops the scenario and is recorded in the JSON report.

Usage:
  python3 tools/lockstep_xbeichen.py --beichenmc /path/to/beichenmc \\
      --xbeichen /path/to/xbeichen [--scenarios sand,arrow] [--ticks 20] \\
      [--json-out report.json]
  python3 tools/lockstep_xbeichen.py --self-test
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import shutil
import sys
import tempfile
import time
from dataclasses import dataclass
from typing import Any, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import wire_parity_diff as wpd  # noqa: E402

E2EError = wpd.E2EError

PROTOCOL_779 = 779
DEFAULT_RCON_PASSWORD = "xb_lockstep"
_JAVA_HOME = os.environ.get("JAVA_HOME")
_JAVA_HOME_BIN = os.path.join(_JAVA_HOME, "bin", "java") if _JAVA_HOME else ""
DEFAULT_JAVA_BIN = _JAVA_HOME_BIN if (_JAVA_HOME_BIN and os.path.isfile(_JAVA_HOME_BIN)) else "java"
READY_VANILLA_RE = re.compile(r"Done \([^)]+\)! For help")
DEFAULT_SEED = 424242
MAX_REFERENCE_ATTEMPTS = 3
KEEPALIVE_NAME = "LsKeepSmp"

DEFAULT_SCENARIOS = [
    "mob_fall_noai",
    "sand",
    "falling_anvil",
    "mob_in_water",
    "mob_on_ice",
    "item_in_water",
    "item_on_ice",
    "arrow",
    "ender_pearl",
]

DATA_PREFIX = " has the following entity data: "
STEP_TIMEOUT_S = 5.0
STEP_POLL_S = 0.01
DEFAULT_TOLERANCE = 1e-6
_NUM_SUFFIXES = "bBsSlLfFdD"


# ---------------------------------------------------------------------------
# Scenario loading & value parsing (offline-testable)
# ---------------------------------------------------------------------------


def default_scenario_dir() -> str:
    env = os.environ.get("BEICHENMC_LOCKSTEP_SCENARIO_DIR")
    if env and os.path.isdir(env):
        return os.path.abspath(env)
    here = os.path.dirname(os.path.abspath(__file__))
    candidates = [
        os.path.abspath(
            os.path.join(here, "..", "..", "beichen", "beichenmc", "tools", "lockstep", "scenarios")
        ),
    ]
    for candidate in candidates:
        if os.path.isdir(candidate):
            return candidate
    return candidates[0]


def list_scenarios(scenario_dir: str) -> list[str]:
    return sorted(f[:-5] for f in os.listdir(scenario_dir) if f.endswith(".json"))


def parse_scenario_names(raw: str, scenario_dir: Optional[str] = None) -> list[str]:
    text = (raw or "").strip()
    if text.lower() == "all" and scenario_dir is not None:
        return list_scenarios(scenario_dir)
    if not text or text.lower() == "all":
        return list(DEFAULT_SCENARIOS)
    names = [part.strip() for part in text.split(",") if part.strip()]
    if not names:
        raise ValueError("--scenarios needs at least one scenario name")
    for name in names:
        if not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]*", name):
            raise ValueError(f"invalid scenario name: {name!r}")
    return names


def load_scenario(name: str, scenario_dir: str) -> dict[str, Any]:
    top = os.path.join(scenario_dir, f"{name}.json")
    path = top if os.path.isfile(top) else os.path.join(scenario_dir, "known_gaps", f"{name}.json")
    if not os.path.isfile(path):
        raise E2EError(f"no scenario {name} ({path})")
    try:
        with open(path, "r", encoding="utf-8") as fh:
            scn = json.load(fh)
    except Exception as exc:
        raise E2EError(f"failed to read {path}: {exc}") from exc
    if not isinstance(scn, dict):
        raise E2EError(f"{name}.json must be a JSON object")
    setup = scn.get("setup")
    tag = scn.get("tag")
    ticks = scn.get("ticks")
    fields = scn.get("fields")
    if not isinstance(setup, list) or not all(isinstance(c, str) and c.strip() for c in setup):
        raise E2EError(f"{name}.json needs setup[] of non-empty command strings")
    if not isinstance(tag, str) or not tag:
        raise E2EError(f"{name}.json needs a non-empty tag")
    if not isinstance(ticks, int) or isinstance(ticks, bool) or ticks < 1:
        raise E2EError(f"{name}.json needs ticks >= 1")
    if not isinstance(fields, list) or not all(isinstance(f, str) and f.strip() for f in fields):
        raise E2EError(f"{name}.json needs fields[] of non-empty strings")

    def commands_ok(value: Any) -> bool:
        return isinstance(value, list) and all(isinstance(c, str) and c.strip() for c in value)

    def tick_ok(value: Any) -> bool:
        return isinstance(value, int) and not isinstance(value, bool) and 1 <= value <= ticks

    actions = scn.get("actions") or []
    checks = scn.get("checks") or []
    cleanup = scn.get("cleanup") or []
    if not all(tick_ok(a.get("tick")) and a.get("commands") and commands_ok(a["commands"])
               for a in actions):
        raise E2EError(f"{name}.json has an invalid action")
    if not all(tick_ok(c.get("tick")) and commands_ok([c.get("command"), c.get("expect")])
               and not re.search(c["expect"], "", re.IGNORECASE) for c in checks):
        raise E2EError(f"{name}.json has an invalid check")
    if not commands_ok(cleanup):
        raise E2EError(f"{name}.json has an invalid cleanup")
    if not fields and not any(c["tick"] == ticks for c in checks):
        raise E2EError(f"{name}.json has neither fields[] nor a check at its final tick")
    return {
        "name": name,
        "path": path,
        "actions": actions,
        "checks": checks,
        "cleanup": cleanup,
        "setup": setup,
        "tag": tag,
        "ticks": ticks,
        "fields": fields,
    }


def effective_ticks(scn: dict[str, Any], max_ticks: Optional[int]) -> int:
    if max_ticks is None:
        return int(scn["ticks"])
    return min(int(scn["ticks"]), max_ticks)


def split_data_reply(text: str) -> tuple[Optional[str], str]:
    stripped = text.strip()
    at = stripped.find(DATA_PREFIX)
    if at < 0:
        return None, stripped
    return stripped[:at], stripped[at + len(DATA_PREFIX) :].strip()


def _split_top_level_snbt(text: str) -> list[str]:
    parts: list[str] = []
    start = 0
    depth = 0
    quote: Optional[str] = None
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if quote is not None:
            if ch == "\\":
                i += 2
                continue
            if ch == quote:
                quote = None
        elif ch in ("'", '"'):
            quote = ch
        elif ch in "[{":
            depth += 1
        elif ch in "]}":
            depth -= 1
        elif ch == "," and depth == 0:
            parts.append(text[start:i].strip())
            start = i + 1
        i += 1
    tail = text[start:].strip()
    if tail:
        parts.append(tail)
    return parts


def _parse_number(token: str) -> Optional[float]:
    t = token.strip()
    if not t:
        return None
    if len(t) >= 2 and t[-1] in _NUM_SUFFIXES:
        try:
            return float(t[:-1])
        except ValueError:
            pass
    try:
        return float(t)
    except ValueError:
        return None


def parse_numeric_snbt(text: str) -> Optional[list[float]]:
    """Parse a scalar or `[...]` numeric SNBT value into floats.

    Returns None when the text is not a numeric SNBT value (e.g. a compound or
    an error message), so callers can fall back to text comparison.
    """
    s = text.strip()
    if not s:
        return None
    if s.startswith("[") and s.endswith("]"):
        inner = s[1:-1].strip()
        if not inner:
            return []
        values: list[float] = []
        for part in _split_top_level_snbt(inner):
            num = _parse_number(part)
            if num is None:
                return None
            values.append(num)
        return values
    num = _parse_number(s)
    return [num] if num is not None else None


def compare_values(
    beichenmc_value: str,
    xbeichen_value: str,
    tolerance: float = DEFAULT_TOLERANCE,
) -> tuple[bool, dict[str, Any]]:
    a = parse_numeric_snbt(beichenmc_value)
    b = parse_numeric_snbt(xbeichen_value)
    if a is not None and b is not None:
        if len(a) != len(b):
            return False, {"kind": "numeric", "reason": "length", "a": a, "b": b}
        max_diff = 0.0
        for x, y in zip(a, b):
            if math.isnan(x) or math.isnan(y):
                if not (math.isnan(x) and math.isnan(y)):
                    return False, {"kind": "numeric", "reason": "nan", "a": a, "b": b}
                continue
            if math.isinf(x) or math.isinf(y):
                if x != y:
                    return False, {"kind": "numeric", "reason": "inf", "a": a, "b": b}
                continue
            diff = abs(x - y)
            max_diff = max(max_diff, diff)
            if diff > tolerance * max(1.0, abs(x), abs(y)):
                return False, {
                    "kind": "numeric",
                    "reason": "tolerance",
                    "a": a,
                    "b": b,
                    "max_diff": max_diff,
                }
        return True, {"kind": "numeric", "a": a, "b": b, "max_diff": max_diff}
    return beichenmc_value.strip() == xbeichen_value.strip(), {"kind": "text"}


def rejected(text: str) -> bool:
    """True when an RCON reply means the command was refused/failed."""
    if not text:
        return True
    low = wpd.strip_mc_formatting(text).strip().lower()
    if re.search(r"unknown|incomplete|incorrect|no such|error", low):
        return True
    if low.startswith("failed"):
        return True
    if re.search(
        r"<--\[here\]|not loaded|invalid (?:argument|block|entity)|unable to summon|failed to summon",
        low,
    ):
        return True
    return False


def both_entity_missing(beichenmc_text: str, xbeichen_text: str) -> bool:
    """True when both servers report the tagged entity is gone."""
    return (
        "No entity was found" in beichenmc_text
        and "No entity was found" in xbeichen_text
    )


# ---------------------------------------------------------------------------
# Server endpoints & keep-alive client
# ---------------------------------------------------------------------------


@dataclass
class Endpoint:
    label: str
    protocol: int
    port: int
    rcon_port: int
    mp: wpd.ManagedProcess
    work_dir: str
    rcon: wpd.RconClient
    bot: Optional[wpd.WireParityClient] = None
    survival_lab: bool = False

    def cmd(self, command: str, timeout: float = 5.0) -> str:
        try:
            return self.rcon.exec(command, timeout=timeout).strip()
        except Exception:
            try:
                self.rcon.close()
            except Exception:
                pass
            self.rcon = wpd.connect_rcon_retry(
                self.rcon_port, DEFAULT_RCON_PASSWORD, timeout=10.0
            )
            return self.rcon.exec(command, timeout=timeout).strip()

    def pump(self) -> None:
        if self.bot is not None:
            self.bot.drain_pending()

    def close(self) -> None:
        if self.bot is not None:
            try:
                self.bot.close()
            except Exception:
                pass
            self.bot = None
        if self.rcon is not None:
            try:
                self.rcon.close()
            except Exception:
                pass
        try:
            self.mp.stop()
        except Exception:
            pass
        shutil.rmtree(self.work_dir, ignore_errors=True)


SMP_SEED = 1


def scenario_server_properties(text: str, smp: bool = False) -> str:
    """Server settings the scenarios assume: nether on, 5-chunk distances (fills reach x=75).

    Action/check scenarios additionally expect the SMP lab's generated world: some look for
    natural structures (an ocean monument, a nether fortress) at fixed coordinates.
    """
    lab = (("level-type=minecraft:flat", "level-type=minecraft:normal"),
           ("difficulty=easy", "difficulty=hard")) if smp else ()
    for old, new in lab + (
        ("allow-nether=false", "allow-nether=true"),
        ("view-distance=2", "view-distance=5"),
        ("simulation-distance=2", "simulation-distance=5"),
    ):
        if old not in text:
            raise E2EError(f"server.properties template lost {old!r}")
        text = text.replace(old, new)
    return text


def launch_beichenmc(binary: str, vanilla_data: str, seed: int, smp: bool = False, port_cursor: Optional[list[int]] = None) -> Endpoint:
    if not os.path.isfile(binary):
        raise E2EError(f"beichenmc binary not found: {binary}")
    work_dir = tempfile.mkdtemp(prefix="xb_lockstep_bm_")
    port = pick_port(port_cursor)
    rcon_port = pick_port(port_cursor)
    mp: Optional[wpd.ManagedProcess] = None
    try:
        with open(os.path.join(work_dir, "eula.txt"), "w", encoding="utf-8") as fh:
            fh.write("eula=true\n")
        toml_path = os.path.join(work_dir, "server.toml")
        with open(toml_path, "w", encoding="utf-8") as fh:
            if smp:
                fh.write(f'profile = "survival"\nrng_seed = {SMP_SEED}\n')
            fh.write(wpd.render_beichenmc_server_toml())
        if smp:
            profile = os.path.join(default_scenario_dir(), "..", "..", "..", "profiles", "vanilla.yml")
            shutil.copyfile(profile, os.path.join(work_dir, "beichenmc.yml"))
        with open(os.path.join(work_dir, "server.properties"), "w", encoding="utf-8") as fh:
            properties = wpd.render_server_properties(
                port=port,
                rcon_port=rcon_port,
                rcon_password=DEFAULT_RCON_PASSWORD,
                seed=SMP_SEED if smp else seed,
            )
            fh.write(scenario_server_properties(properties, smp))
        cmd = [
            os.path.abspath(binary),
            "--accept-eula",
            "--data-dir",
            os.path.abspath(vanilla_data),
            toml_path,
        ]
        env = os.environ.copy()
        env["BEICHEN_DISABLE_UPDATE_CHECK"] = "1"
        mp = wpd.ManagedProcess(
            cmd,
            cwd=work_dir,
            env=env,
            ready_regex=wpd.READY_BEICHEN_RE,
            label="beichenmc",
        )
        wpd.wait_tcp_ready(port, mp, timeout=60.0)
        rcon = wpd.connect_rcon_retry(rcon_port, DEFAULT_RCON_PASSWORD, timeout=15.0)
    except Exception:
        if mp is not None:
            try:
                mp.stop()
            except Exception:
                pass
        shutil.rmtree(work_dir, ignore_errors=True)
        raise
    return Endpoint("beichenmc", PROTOCOL_779, port, rcon_port, mp, work_dir, rcon, survival_lab=smp)



def pick_port(port_cursor: Optional[list[int]] = None) -> int:
    if port_cursor is None:
        return wpd.pick_free_loopback_port()
    port = port_cursor[0]
    port_cursor[0] += 1
    return port


def launch_vanilla(
    jar_path: str,
    seed: int,
    smp: bool = False,
    java_bin: str = DEFAULT_JAVA_BIN,
    port_cursor: Optional[list[int]] = None,
) -> Endpoint:
    if not os.path.isfile(jar_path):
        raise E2EError(f"vanilla jar not found: {jar_path}")
    work_dir = tempfile.mkdtemp(prefix="xb_lockstep_vn_")
    port = pick_port(port_cursor)
    rcon_port = pick_port(port_cursor)
    mp: Optional[wpd.ManagedProcess] = None
    try:
        with open(os.path.join(work_dir, "eula.txt"), "w", encoding="utf-8") as fh:
            fh.write("eula=true\n")
        with open(os.path.join(work_dir, "server.properties"), "w", encoding="utf-8") as fh:
            properties = wpd.render_server_properties(
                port=port,
                rcon_port=rcon_port,
                rcon_password=DEFAULT_RCON_PASSWORD,
                seed=SMP_SEED if smp else seed,
            )
            fh.write(scenario_server_properties(properties, smp))
        cmd = [java_bin, "-Xmx2G", "-jar", os.path.abspath(jar_path), "nogui"]
        mp = wpd.ManagedProcess(cmd, cwd=work_dir, ready_regex=READY_VANILLA_RE, label="vanilla")
        mp.wait_ready(timeout=180.0)
        wpd.wait_tcp_ready(port, mp, timeout=30.0)
        rcon = wpd.connect_rcon_retry(rcon_port, DEFAULT_RCON_PASSWORD, timeout=20.0)
    except Exception:
        if mp is not None:
            try:
                mp.stop()
            except Exception:
                pass
        shutil.rmtree(work_dir, ignore_errors=True)
        raise
    return Endpoint("vanilla", PROTOCOL_779, port, rcon_port, mp, work_dir, rcon, survival_lab=smp)


def launch_xbeichen(binary: str, vanilla_data: str, smp: bool = False, seed: int = DEFAULT_SEED, port_cursor: Optional[list[int]] = None) -> Endpoint:
    if not os.path.isfile(binary):
        raise E2EError(f"xbeichen binary not found: {binary}")
    work_dir = tempfile.mkdtemp(prefix="xb_lockstep_xb_")
    mp: Optional[wpd.ManagedProcess] = None
    cmd = [
        os.path.abspath(binary),
        "--bind",
        "127.0.0.1",
        "--port",
        str(pick_port(port_cursor) if port_cursor is not None else 0),
        "--work-dir",
        work_dir,
        "--forwarding",
        "none",
        "--view-distance",
        "5",
        "--compression",
        "256",
        "--max-players",
        "20",
        "--rcon-port",
        str(pick_port(port_cursor) if port_cursor is not None else 0),
        "--rcon-password",
        DEFAULT_RCON_PASSWORD,
        "--vanilla-data",
        os.path.abspath(vanilla_data),
        "--accept-eula",
    ]
    if smp:
        cmd += ["--generator", "vanilla", "--seed", str(SMP_SEED)]
    else:
        # Nether and End terrain, and named loot sequences, depend on the seed.
        cmd += ["--seed", str(seed)]
    try:
        mp = wpd.ManagedProcess(cmd, cwd=work_dir, ready_regex=wpd.READY_XB_RE, label="xbeichen")
        m = mp.wait_ready(timeout=30.0)
        port = int(m.group(1))
        rcon_port = int(m.group(2))
        rcon = wpd.connect_rcon_retry(rcon_port, DEFAULT_RCON_PASSWORD, timeout=15.0)
    except Exception:
        if mp is not None:
            try:
                mp.stop()
            except Exception:
                pass
        shutil.rmtree(work_dir, ignore_errors=True)
        raise
    return Endpoint("xbeichen", PROTOCOL_779, port, rcon_port, mp, work_dir, rcon, survival_lab=smp)


def join_client(ep: Endpoint) -> wpd.WireParityClient:
    bot = wpd.WireParityClient(
        "127.0.0.1",
        ep.port,
        KEEPALIVE_NAME,
        protocol=PROTOCOL_779,
        timeout=10.0,
    )
    bot.connect_and_join(timeout=15.0)
    return bot


def connect_keepalive(ep: Endpoint) -> None:
    bot = join_client(ep)
    ep.bot = bot
    ep.cmd(f"gamemode spectator {KEEPALIVE_NAME}")
    ep.cmd(f"tp {KEEPALIVE_NAME} 0.5 230 0.5")
    bot.pump_for(0.3)


# ---------------------------------------------------------------------------
# Lockstep driver
# ---------------------------------------------------------------------------


def game_time(ep: Endpoint) -> int:
    text = wpd.strip_mc_formatting(ep.cmd("time query gametime"))
    m = re.search(r"The game time is (-?\d+) tick", text)
    if m is None:
        m = re.search(r"(-?\d+)", text)
    if m is None:
        raise E2EError(f"{ep.label}: unexpected 'time query gametime' reply: {text!r}")
    return int(m.group(1))


def wait_for_chunks(
    ep: Endpoint,
    x1: int,
    z1: int,
    x2: int,
    z2: int,
    timeout: float = 60.0,
    prefix: str = "",
) -> None:
    deadline = time.monotonic() + timeout
    test = f"{prefix[:-4]}if loaded" if prefix else "execute if loaded"
    for cx in range(min(x1, x2) >> 4, (max(x1, x2) >> 4) + 1):
        for cz in range(min(z1, z2) >> 4, (max(z1, z2) >> 4) + 1):
            probe = f"{test} {cx * 16} 64 {cz * 16}"
            while True:
                ep.pump()
                text = wpd.strip_mc_formatting(ep.cmd(probe)).strip()
                low = text.lower()
                if text.startswith("Test passed"):
                    break
                if "unknown" in low or "error" in low or "invalid" in low:
                    raise E2EError(f"{ep.label}: {probe}: {text}")
                if time.monotonic() >= deadline:
                    raise E2EError(
                        f"{ep.label}: timed out waiting for chunks at {probe}: {text!r}"
                    )
                time.sleep(0.05)


_FORCELOAD_RE = re.compile(
    r"^((?:execute in [\w:]+ run )?)forceload add (-?\d+) (-?\d+)(?: (-?\d+) (-?\d+))?$"
)
_POS_RE = re.compile(r"\[([-\d.eE+]+)d?,\s*([-\d.eE+]+)d?,\s*([-\d.eE+]+)d?\]", re.IGNORECASE)
_BLOCK_ACTION_RE = re.compile(r"^@(use_top|place_end_crystal) (-?\d+) (-?\d+) (-?\d+)$")
END_PREFIX = "execute in minecraft:the_end"


def wait_until(ep: Endpoint, probe: Any, what: str, timeout: float = 10.0) -> None:
    deadline = time.monotonic() + timeout
    while not probe():
        if time.monotonic() >= deadline:
            raise E2EError(f"{ep.label}: timed out waiting for {what}")
        ep.pump()
        time.sleep(0.02)


def aim_at_top(bot: wpd.WireParityClient, x: int, y: int, z: int) -> None:
    px, py, pz = bot.last_pos
    dx, dy, dz = x + 0.5 - px, y + 1 - py - 1.62, z + 0.5 - pz
    yaw = math.degrees(math.atan2(-dx, dz))
    pitch = -math.degrees(math.atan2(dy, math.hypot(dx, dz)))
    bot.send_move_rot(yaw, pitch)


def bot_at(ep: Endpoint, pos: tuple[float, float, float]) -> bool:
    return ep.bot is not None and math.dist(ep.bot.last_pos, pos) <= 0.01


def use_main_hand(ep: Endpoint, target: Optional[tuple[int, int, int]] = None) -> str:
    """One use click, fenced by its sequence ack. Never retried: a retry could double-use."""
    bot = ep.bot
    if bot is None:
        raise E2EError(f"{ep.label}: item use requires a connected client")
    m = _POS_RE.search(ep.cmd(f"data get entity {KEEPALIVE_NAME} Pos"))
    if m is None:
        raise E2EError(f"{ep.label}: missing bot position")
    pos = (float(m[1]), float(m[2]), float(m[3]))
    wait_until(ep, lambda: bot_at(ep, pos), "the bot's teleport", 5.0)
    if target is None:
        bot.send_use_item()
        seq = bot._seq
    else:
        aim_at_top(bot, *target)
        seq = bot.send_use_item_on(*target)
    wait_until(ep, lambda: any(a >= seq for a in bot.play.block_changed_acks), f"use ack {seq}", 5.0)
    return "acknowledged"


def place_crystal(ep: Endpoint, x: int, y: int, z: int) -> str:
    bot = ep.bot
    if bot is None:
        raise E2EError(f"{ep.label}: crystal placement requires a connected client")
    probe = (
        f"{END_PREFIX} positioned {x + 0.5} {y + 1} {z + 0.5} "
        "if entity @e[type=minecraft:end_crystal,distance=..0.2]"
    )
    prior = ep.cmd(probe)
    if not prior.startswith("Test failed"):
        return f"error: occupied or invalid crystal site: {prior}"
    for kind in ("item", "experience_orb", "falling_block"):
        ep.cmd(f"{END_PREFIX} run kill @e[type=minecraft:{kind},x={x},y={y + 1},z={z},dx=0,dy=1,dz=0]")
    held = ep.cmd(f"execute if items entity {KEEPALIVE_NAME} weapon.mainhand minecraft:end_crystal")
    if not held.startswith("Test passed"):
        return f"error: end crystal not equipped: {held}"
    stand = (x + 0.5 + math.copysign(1, x) * (x != 0), float(y + 1),
             z + 0.5 + math.copysign(1, z) * (z != 0))
    reply = ep.cmd(
        f"{END_PREFIX} run tp {KEEPALIVE_NAME} {stand[0]} {stand[1]} {stand[2]} "
        f"facing {x + 0.5} {y + 1} {z + 0.5}"
    )
    if "teleported" not in reply.lower():
        return f"error: positioning bot: {reply}"
    wait_until(ep, lambda: bot_at(ep, stand), "the crystal teleport")
    # Clicks are dropped until the teleport is acknowledged; a move that lands proves it was.
    raised = (stand[0], stand[1] + 0.5, stand[2])
    bot.send_move_pos(*raised, on_ground=False)

    def landed() -> bool:
        m = _POS_RE.search(ep.cmd(f"{END_PREFIX} run data get entity {KEEPALIVE_NAME} Pos"))
        return m is not None and math.dist((float(m[1]), float(m[2]), float(m[3])), raised) < 0.02

    wait_until(ep, landed, "the bot's move after teleport")
    aim_at_top(bot, x, y, z)
    bot.send_use_item_on(x, y, z)
    wait_until(ep, lambda: ep.cmd(probe) == "Test passed. Count: 1", "the placed crystal")
    return "Test passed. Count: 1"


def run_action(ep: Endpoint, command: str) -> str:
    if not command.startswith("@"):
        return ep.cmd(command)
    m = _BLOCK_ACTION_RE.match(command)
    if m is not None:
        target = (int(m[2]), int(m[3]), int(m[4]))
        return use_main_hand(ep, target) if m[1] == "use_top" else place_crystal(ep, *target)
    if command == "@use_item":
        return use_main_hand(ep)
    if command in ("@logout", "@relog"):
        if ep.bot is None:
            raise E2EError(f"{ep.label}: {command} requires a connected client")
        ep.bot.close()
        ep.bot = None
        wait_until(ep, lambda: KEEPALIVE_NAME not in ep.cmd("list"), "the logout")
        if command == "@logout":
            return "logged out"
    elif command != "@rejoin":
        raise E2EError(f"unknown scenario action {command!r}")
    if ep.bot is not None:
        raise E2EError(f"{ep.label}: rejoin requires a logged-out client")
    ep.bot = join_client(ep)
    return "rejoined"


def canonical_data(reply: str) -> str:
    """`data get` reply with compound keys sorted; list order, types and strings are kept."""
    at = reply.find(" data: ")
    if at < 0:
        return reply
    text = reply[at + len(" data: "):]
    pos = 0

    def parse(close: str) -> str:
        nonlocal pos
        parts: list[str] = []
        item = ""
        while pos < len(text):
            ch = text[pos]
            pos += 1
            if ch == close:
                if item:
                    parts.append(item)
                if close == "}":
                    parts.sort()
                return ",".join(parts) + close
            if ch in "]}":
                raise ValueError(f"unbalanced SNBT in {text}")
            if ch in "\"'":
                start = pos - 1
                while pos < len(text) and text[pos] != ch:
                    pos += 2 if text[pos] == "\\" else 1
                if pos >= len(text):
                    raise ValueError(f"unterminated SNBT string in {text}")
                pos += 1
                item += text[start:pos]
            elif ch in "[{":
                item += ch + parse("]" if ch == "[" else "}")
            elif ch == ",":
                parts.append(item)
                item = ""
            elif not ch.isspace():
                item += ch
        if close:
            raise ValueError(f"truncated SNBT in {text}")
        return item

    return parse("")


def observation_matches(command: str, expect: str, reference: str, ours: str) -> bool:
    """Compare one check. Raises when the reference itself misses the expectation."""
    if rejected_reference(reference) or not re.search(expect, reference, re.IGNORECASE):
        raise E2EError(f"invalid reference: {command} => {reference!r}, expected /{expect}/i")
    if ours == reference:
        return True
    if "data get " not in command:
        return False
    try:
        return canonical_data(ours) == canonical_data(reference)
    except ValueError:
        return False


def rejected_reference(text: str) -> bool:
    # "Test failed" is a legitimate check result, not a refused command.
    return not text.startswith("Test failed") and rejected(text)


def run_checkpoints(
    endpoints: list[Endpoint], scn: dict[str, Any], ticks: int, result: dict[str, Any]
) -> None:
    schedule = {ticks}
    schedule.update(a["tick"] - 1 for a in scn["actions"] if a["tick"] <= ticks)
    schedule.update(c["tick"] for c in scn["checks"] if c["tick"] <= ticks)

    def record(tick: int, command: str, replies: list[str], equal: bool) -> bool:
        row = {"tick": tick, "field": command, "beichenmc": replies[0], "xbeichen": replies[1],
               "equal": equal}
        result["trace"].append(row)
        if not equal:
            result["divergence"] = row
            result["status"] = "diverged"
        return equal

    for tick in sorted(schedule):
        if tick > result["ticksCompared"]:
            step_endpoints(endpoints, tick - result["ticksCompared"])
            result["ticksCompared"] = tick
        for ep in endpoints:
            # The bot has no codec for some item components (e.g. banner_patterns): its limit,
            # not a malformed packet.
            errors = [] if ep.bot is None else [
                e for e in ep.bot.decode_errors if "unsupported data component" not in str(e)
            ]
            if errors:
                raise E2EError(f"{ep.label}: bot decode error: {errors[0]}")
        for check in scn["checks"]:
            if check["tick"] == tick:
                replies = [wpd.strip_mc_formatting(ep.cmd(check["command"])).strip() for ep in endpoints]
                equal = observation_matches(check["command"], check["expect"], *replies)
                if not record(tick, check["command"], replies, equal):
                    return
        if tick == ticks:
            continue
        for action in scn["actions"]:
            if action["tick"] != tick + 1:
                continue
            for command in action["commands"]:
                replies = [run_action(ep, command) for ep in endpoints]
                if rejected(replies[0]):
                    raise E2EError(f"invalid reference action: {command}: {replies[0]}")
                if not record(tick + 1, command, replies, not rejected(replies[1])):
                    return
    if not result["trace"]:
        raise E2EError("no observations in requested interval")
    result["status"] = "identical"


def prepare_checkpoint_endpoint(
    ep: Endpoint,
    scn: dict[str, Any],
    rate: int,
    keepalive_eps: Optional[list[Endpoint]] = None,
) -> list[str]:
    """Load every forced chunk while running, then freeze and apply setup. Returns the replies."""
    def _pump_others() -> None:
        if keepalive_eps:
            for other in keepalive_eps:
                other.pump()

    ep.cmd("tick unfreeze")
    _pump_others()
    if ep.bot is not None:
        wait_for_chunks(ep, -15, -15, 15, 15)
    _pump_others()
    tickets: dict[str, str] = {}
    for command in scn["setup"]:
        m = _FORCELOAD_RE.match(command)
        if m is None:
            continue
        tickets[command] = ep.cmd(command)
        _pump_others()
        if rejected(tickets[command]):
            return [tickets.get(c, "not run") for c in scn["setup"]]
        x1, z1 = int(m[2]), int(m[3])
        x2, z2 = (int(m[4]), int(m[5])) if m[4] is not None else (x1, z1)
        wait_for_chunks(ep, x1, z1, x2, z2, prefix=m[1])
        _pump_others()
    reply = ep.cmd("tick freeze")
    if not re.search(r"game is frozen", wpd.strip_mc_formatting(reply), re.IGNORECASE):
        raise E2EError(f"{ep.label}: tick freeze: {reply}")
    reply = ep.cmd(f"tick rate {rate}")
    if rejected(reply):
        raise E2EError(f"{ep.label}: tick rate {rate}: {reply}")
    out: list[str] = []
    for c in scn["setup"]:
        out.append(tickets[c] if c in tickets else ep.cmd(c))
        _pump_others()
    return out


def prepare_endpoint(ep: Endpoint, scn: dict[str, Any]) -> None:
    ep.cmd("tick unfreeze")
    if ep.bot is not None:
        wait_for_chunks(ep, -15, -15, 15, 15)
    reply = ep.cmd("tick freeze")
    if not re.search(r"game is frozen", wpd.strip_mc_formatting(reply), re.IGNORECASE):
        raise E2EError(f"{ep.label}: tick freeze: {reply}")
    for command in scn["setup"]:
        result = ep.cmd(command)
        if rejected(result):
            raise E2EError(f"{ep.label}: setup {command!r}: {result}")


def step_endpoints(
    endpoints: list[Endpoint],
    count: int = 1,
    timeout: float = STEP_TIMEOUT_S,
) -> None:
    before = [game_time(ep) for ep in endpoints]
    for ep in endpoints:
        reply = wpd.strip_mc_formatting(ep.cmd(f"tick step {count}"))
        if not re.search(rf"stepping\s+{count}\s+tick", reply, re.IGNORECASE):
            raise E2EError(f"{ep.label}: tick step {count}: {reply}")
    pending = list(range(len(endpoints)))
    deadline = time.monotonic() + timeout + count * 0.15
    while pending:
        for ep in endpoints:
            ep.pump()
        still: list[int] = []
        for idx in pending:
            ep = endpoints[idx]
            delta = game_time(ep) - before[idx]
            if delta == count:
                continue
            if delta > count or delta < 0 or time.monotonic() > deadline:
                raise E2EError(
                    f"{ep.label}: advanced {delta} ticks, expected {count}"
                )
            still.append(idx)
        pending = still
        if pending:
            if time.monotonic() > deadline:
                ep = endpoints[pending[0]]
                raise E2EError(
                    f"{ep.label}: timed out waiting for tick step {count}"
                )
            time.sleep(STEP_POLL_S)


def read_field(ep: Endpoint, tag: str, field: str) -> tuple[str, Optional[str], str]:
    text = ep.cmd(f"data get entity @e[tag={tag},limit=1] {field}")
    name, value = split_data_reply(text)
    return text, name, value


def reset_endpoint(ep: Endpoint, tag: str) -> None:
    try:
        ep.cmd("tick unfreeze")
    except Exception:
        pass
    try:
        ep.cmd(f"kill @e[tag={tag}]")
    except Exception:
        pass


def run_scenario(
    name: str,
    beichenmc_ep: Endpoint,
    xbeichen_ep: Endpoint,
    scn: dict[str, Any],
    max_ticks: Optional[int] = None,
    tolerance: float = DEFAULT_TOLERANCE,
    smp_rate: int = 20,
) -> dict[str, Any]:
    ticks = effective_ticks(scn, max_ticks)
    tag = scn["tag"]
    fields = list(scn["fields"])
    result: dict[str, Any] = {
        "scenario": name,
        "ticks": ticks,
        "ticksConfigured": int(scn["ticks"]),
        "tag": tag,
        "fields": fields,
        "frozenTicks": True,
        "ticksCompared": 0,
        "divergence": None,
        "error": None,
        "referenceEngine": beichenmc_ep.label,
        "status": "error",
        "trace": [],
    }
    endpoints = [beichenmc_ep, xbeichen_ep]
    try:
        if not fields:
            setup = [prepare_checkpoint_endpoint(ep, scn, smp_rate, endpoints) for ep in endpoints]
            result["setupReplies"] = {"beichenmc": setup[0], "xbeichen": setup[1]}
            for command, reference, ours in zip(scn["setup"], *setup):
                if rejected(reference):
                    raise E2EError(f"invalid reference setup: {command}: {reference}")
                if rejected(ours):
                    result["divergence"] = {
                        "tick": 0, "field": command, "beichenmc": reference, "xbeichen": ours,
                    }
                    result["status"] = "diverged"
                    return result
            run_checkpoints(endpoints, scn, ticks, result)
            return result
        prepare_endpoint(beichenmc_ep, scn)
        prepare_endpoint(xbeichen_ep, scn)
        for ep in endpoints:
            text, data_name, _ = read_field(ep, tag, fields[0])
            if data_name is None or "No entity was found" in text:
                raise E2EError(
                    f"{ep.label}: setup did not create entity tagged {tag}: {text}"
                )
        for tick in range(1, ticks + 1):
            step_endpoints(endpoints, 1)
            for field in fields:
                bm_text, bm_name, bm_value = read_field(beichenmc_ep, tag, field)
                xb_text, xb_name, xb_value = read_field(xbeichen_ep, tag, field)
                if both_entity_missing(bm_text, xb_text):
                    result["trace"].append(
                        {
                            "tick": tick,
                            "field": field,
                            "beichenmc": bm_text,
                            "xbeichen": xb_text,
                            "equal": True,
                        }
                    )
                    result["ticksCompared"] = tick
                    result["status"] = "identical"
                    return result
                if bm_name is None or xb_name is None:
                    equal = False
                    detail: dict[str, Any] = {"kind": "missing_data_prefix"}
                else:
                    equal, detail = compare_values(bm_value, xb_value, tolerance)
                row: dict[str, Any] = {
                    "tick": tick,
                    "field": field,
                    "beichenmc": bm_text,
                    "xbeichen": xb_text,
                    "equal": equal,
                }
                if not equal:
                    row["detail"] = detail
                result["trace"].append(row)
                if not equal:
                    result["divergence"] = {
                        "tick": tick,
                        "field": field,
                        "beichenmc": bm_text,
                        "xbeichen": xb_text,
                        "detail": detail,
                    }
                    result["status"] = "diverged"
                    return result
            result["ticksCompared"] = tick
        result["status"] = "identical"
    except Exception as exc:
        result["error"] = f"{type(exc).__name__}: {exc}"
        result["status"] = "error"
    return result


def report_result(result: dict[str, Any]) -> None:
    status = result["status"]
    if status == "identical":
        print(
            f"SAME    {result['scenario']} {result['ticksCompared']}/{result['ticks']} ticks, "
            f"fields {','.join(result['fields'])}"
        )
    elif status == "diverged":
        d = result["divergence"]
        print(f"DIVERGE {result['scenario']} tick={d['tick']} {d['field']}")
        print(f"  {result.get('referenceEngine', 'reference')}: {d['beichenmc']}")
        print(f"  xbeichen:  {d['xbeichen']}")
    else:
        print(f"ERROR   {result['scenario']}: {result['error']}")


def write_report(
    path: str,
    results: list[dict[str, Any]],
    summary: dict[str, int],
    error: Optional[str] = None,
) -> None:
    report: dict[str, Any] = {
        "protocol": PROTOCOL_779,
        "summary": summary,
        "scenarios": results,
    }
    if error:
        report["error"] = error
    parent = os.path.dirname(os.path.abspath(path))
    if parent:
        os.makedirs(parent, exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(report, fh, indent=2)
        fh.write("\n")


# ---------------------------------------------------------------------------
# Offline self-test
# ---------------------------------------------------------------------------


def run_self_test() -> None:
    args = parse_args(["--self-test"])
    assert args.self_test is True
    assert args.scenarios == ""
    assert args.ticks is None
    assert args.json_out is None
    v_args = parse_args(["--vanilla-jar", "server.jar", "--xbeichen", "xb", "--port-base", "32400"])
    assert v_args.vanilla_jar == "server.jar" and v_args.port_base == 32400
    cur = [32410]
    assert pick_port(cur) == 32410 and pick_port(cur) == 32411

    assert parse_scenario_names("") == DEFAULT_SCENARIOS
    assert parse_scenario_names("all") == DEFAULT_SCENARIOS
    assert parse_scenario_names("sand, arrow") == ["sand", "arrow"]
    for bad in ("sand/../arrow", "../arrow", "a/b"):
        try:
            parse_scenario_names(bad)
            raise E2EError(f"parse_scenario_names should reject {bad!r}")
        except ValueError:
            pass

    name, value = split_data_reply(
        "Arrow has the following entity data: [0.5d, 221.0d, 0.5d]"
    )
    assert name == "Arrow" and value == "[0.5d, 221.0d, 0.5d]"
    missing_name, missing_value = split_data_reply("No entity was found")
    assert missing_name is None and missing_value == "No entity was found"

    assert parse_numeric_snbt("[0.5d, 221.0d, 0.5d]") == [0.5, 221.0, 0.5]
    assert parse_numeric_snbt("[0.5d,221.0d,0.5d]") == [0.5, 221.0, 0.5]
    assert parse_numeric_snbt("[1.0E-5d, -0.0d, 0.001d]") == [1e-5, -0.0, 0.001]
    assert parse_numeric_snbt("[0.0f, 1.5d, 2b]") == [0.0, 1.5, 2.0]
    assert parse_numeric_snbt("18.0d") == [18.0]
    assert parse_numeric_snbt("{a:1}") is None
    assert parse_numeric_snbt("No entity was found") is None

    ok, _ = compare_values("[0.5d, 221.0d, 0.5d]", "[0.5d,221.0d,0.5d]")
    assert ok
    ok, _ = compare_values("[0.5d, 221.0d, 0.5d]", "[0.5d, 221.000001d, 0.5d]")
    assert ok
    ok, _ = compare_values("[0.5d, 221.0d, 0.5d]", "[0.5d, 221.1d, 0.5d]")
    assert not ok
    ok, _ = compare_values("[1, 2]", "[1, 2, 3]")
    assert not ok
    ok, _ = compare_values("Test passed", "Test passed")
    assert ok
    ok, _ = compare_values("Test passed", "Test failed")
    assert not ok

    assert rejected("")
    assert rejected("Unknown command: foo")
    assert rejected("Failed: the game is not frozen")
    assert rejected("Invalid block state")
    assert not rejected("The game is frozen")
    assert not rejected("No entity was found")
    assert not rejected("No blocks were filled")
    assert not rejected("Successfully filled 4096 block(s)")

    assert both_entity_missing("No entity was found", "No entity was found")
    assert not both_entity_missing(
        "No entity was found", "Arrow has the following entity data: [0.5d, 2.0d, 0.5d]"
    )
    assert not both_entity_missing(
        "Arrow has the following entity data: [0.5d, 2.0d, 0.5d]", "No entity was found"
    )
    assert not both_entity_missing("No entity was found", "Test failed")

    with tempfile.TemporaryDirectory(prefix="xb_lockstep_selftest_") as td:
        scn_obj = {
            "setup": [
                "fill 0 0 0 0 0 0 minecraft:air",
                'summon minecraft:arrow 0.5 2 0.5 {Tags:["ls"]}',
            ],
            "tag": "ls",
            "ticks": 40,
            "fields": ["Pos", "Motion"],
        }
        with open(os.path.join(td, "tiny.json"), "w", encoding="utf-8") as fh:
            json.dump(scn_obj, fh)
        scn = load_scenario("tiny", td)
        assert scn["ticks"] == 40
        assert effective_ticks(scn, None) == 40
        assert effective_ticks(scn, 7) == 7
        assert effective_ticks(scn, 100) == 40
        with open(os.path.join(td, "bad.json"), "w", encoding="utf-8") as fh:
            json.dump({"setup": [], "tag": "ls", "ticks": 0, "fields": []}, fh)
        try:
            load_scenario("bad", td)
            raise E2EError("load_scenario should reject an invalid scenario")
        except E2EError:
            pass

    print(
        "PASS lockstep_xbeichen --self-test: scenario loading, data-get parsing, "
        "numeric comparison, reply rejection"
    )


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------


def positive_int(raw: str) -> int:
    try:
        value = int(raw)
    except ValueError as exc:
        raise argparse.ArgumentTypeError(f"expected a positive integer, got {raw!r}") from exc
    if value < 1:
        raise argparse.ArgumentTypeError(f"expected a positive integer, got {raw!r}")
    return value


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description="BeichenMC vs XBeichen frozen-tick lockstep runner (MC 26.4.1 / protocol 779)"
    )
    ap.add_argument("--beichenmc", metavar="BIN", default=None, help="BeichenMC server binary (Rust)")
    ap.add_argument("--vanilla-jar", metavar="JAR", default=None, help="Vanilla 26.4.1 server jar reference")
    ap.add_argument("--java-bin", default=DEFAULT_JAVA_BIN, help="Java binary for --vanilla-jar")
    ap.add_argument("--port-base", type=int, default=None, help="optional starting TCP port (e.g. 32400)")
    ap.add_argument("--xbeichen", metavar="BIN", default=None, help="XBeichen server binary (Blood)")
    ap.add_argument(
        "--scenarios",
        default="",
        help="comma-separated scenario names, or 'all' for every top-level scenario "
        "(default: official 9 physics scenarios)",
    )
    ap.add_argument(
        "--smp-rate",
        type=positive_int,
        default=100,
        help="tick rate while stepping action/check scenarios; ticks stay frozen-stepped (default 100)",
    )
    ap.add_argument(
        "--ticks",
        type=positive_int,
        default=None,
        help="maximum ticks to run per scenario",
    )
    ap.add_argument("--json-out", default=None, help="write JSON report to this path")
    ap.add_argument("--self-test", action="store_true", help="run offline self-tests (no servers)")
    ap.add_argument("--scenario-dir", default=None, help="override scenario directory")
    ap.add_argument(
        "--vanilla-data",
        default=wpd.DEFAULT_VANILLA_DATA,
        help="vanilla-data directory for BeichenMC/XBeichen",
    )
    ap.add_argument("--seed", type=int, default=DEFAULT_SEED, help="BeichenMC flat world seed")
    return ap.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        run_self_test()
        return 0

    if (not args.beichenmc and not args.vanilla_jar) or not args.xbeichen:
        print("error: (--beichenmc or --vanilla-jar) and --xbeichen are required (or --self-test)", file=sys.stderr)
        return 2
    if args.beichenmc and args.vanilla_jar:
        print("error: specify only one of --beichenmc or --vanilla-jar", file=sys.stderr)
        return 2
    ref_flag = "--vanilla-jar" if args.vanilla_jar else "--beichenmc"
    ref_path = args.vanilla_jar or args.beichenmc
    for flag, path in ((ref_flag, ref_path), ("--xbeichen", args.xbeichen)):
        if not os.path.isfile(path):
            print(f"error: {flag} not found: {path}", file=sys.stderr)
            return 2
    port_cursor = [args.port_base] if args.port_base is not None else None
    if not os.path.isdir(args.vanilla_data):
        print(f"error: vanilla-data directory not found: {args.vanilla_data}", file=sys.stderr)
        return 2

    scenario_dir = args.scenario_dir or default_scenario_dir()
    try:
        names = parse_scenario_names(args.scenarios, scenario_dir)
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    scenarios: list[tuple[str, dict[str, Any]]] = []
    for name in names:
        try:
            scenarios.append((name, load_scenario(name, scenario_dir)))
        except Exception as exc:
            print(f"error: {exc}", file=sys.stderr)
            return 2

    results: list[dict[str, Any]] = []
    beichenmc_ep: Optional[Endpoint] = None
    xbeichen_ep: Optional[Endpoint] = None
    launch_error: Optional[str] = None
    try:
        for name, scn in scenarios:
            # Action/check scenarios change gamerules, dimensions and player state, so each
            # starts from a fresh pair. A crashed pair is also replaced, not reused.
            smp = not scn["fields"]
            stale = any(
                ep is None or ep.survival_lab or ep.mp.proc.poll() is not None
                for ep in (beichenmc_ep, xbeichen_ep)
            )
            for attempt in range(1, MAX_REFERENCE_ATTEMPTS + 1):
                if smp or stale:
                    for ep in (beichenmc_ep, xbeichen_ep):
                        if ep is not None:
                            ep.close()
                    beichenmc_ep = xbeichen_ep = None
                    if args.vanilla_jar:
                        beichenmc_ep = launch_vanilla(args.vanilla_jar, args.seed, smp, args.java_bin, port_cursor)
                    else:
                        beichenmc_ep = launch_beichenmc(args.beichenmc, args.vanilla_data, args.seed, smp, port_cursor)
                    xbeichen_ep = launch_xbeichen(args.xbeichen, args.vanilla_data, smp, args.seed, port_cursor)
                    connect_keepalive(beichenmc_ep)
                    connect_keepalive(xbeichen_ep)
                result = run_scenario(
                    name, beichenmc_ep, xbeichen_ep, scn, args.ticks, smp_rate=args.smp_rate
                )
                # The reference itself misses some checks now and then (mob randomness). Such a
                # run says nothing about XBeichen, so it is repeated; divergences never are.
                reason = str(result.get("error") or "")
                if not (smp and result["status"] == "error" and "invalid reference" in reason):
                    break
                print(f"note: {name}: attempt {attempt}: {reason}")
            result["attempts"] = attempt
            results.append(result)
            report_result(result)
            sys.stdout.flush()
            reset_endpoint(beichenmc_ep, scn["tag"])
            reset_endpoint(xbeichen_ep, scn["tag"])
    except Exception as exc:
        launch_error = f"{type(exc).__name__}: {exc}"
        print(f"lockstep: {launch_error}", file=sys.stderr)
    finally:
        for ep in (beichenmc_ep, xbeichen_ep):
            if ep is not None:
                ep.close()

    summary = {
        "identical": sum(1 for r in results if r["status"] == "identical"),
        "diverged": sum(1 for r in results if r["status"] == "diverged"),
        "errored": sum(1 for r in results if r["status"] == "error"),
        "total": len(results),
    }
    if args.json_out:
        write_report(args.json_out, results, summary, error=launch_error)
        print(f"JSON report written to {args.json_out}")
    print(
        f"lockstep: {summary['identical']} identical, {summary['diverged']} diverged, "
        f"{summary['errored']} errored"
    )
    if launch_error is not None:
        return 2
    if summary["errored"]:
        return 2
    if summary["diverged"]:
        return 1
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except E2EError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        raise SystemExit(1)
