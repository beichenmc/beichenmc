#!/usr/bin/env python3
"""Live SMP save round-trip gate: vanilla -> BeichenMC -> vanilla.

Pipeline (all in isolated copies; no pre-existing world is modified):

  1. Build a kitchen-sink fixture on a fresh vanilla world with console
     commands (see smp_fixture.py), plus one short offline-bot session for
     player-only state (inventory, ender chest, recipes, stats,
     advancements, a held-and-filled map).  Vanilla is the pinned direct
     jar (.vanilla-26.4/server-26.4.jar) in a gate-owned work dir with
     loopback-only properties (server-ip=127.0.0.1, online-mode=false,
     enforce-secure-profile=false, white-list=false); bots are the real
     protocol-778 client (tools/bedrock-bots/java263_client.mjs via
     smp_player.js), never human/public endpoints.  Save, stop.    [V0]
  2. Boot BeichenMC on a copy, join the bot idle, freeze ticks, apply the
     interaction commands, step exactly N ticks (default 1000), unfreeze,
     `/save-all flush`, stop.                                          [B1]
  3. Restart BeichenMC on the B1 world, `/save-all flush`, stop.       [B2]
  4. Boot vanilla on a copy of B2, join the bot idle, tick-step, save. [V1]

After every hop the whole world is dumped with anvil_dump.py and checked:
every fixture assertion must hold (phase-aware for interacted values),
adjacent-hop diffs must be clean beyond the tolerated classes inherited
from save_diff.py, load warnings/errors in any server log fail the gate,
and corrupt/unknown-tag records in the dump fail the gate.  The tick count
of hop 2 is verified from the saved level.dat `Time` delta, not from
wall-clock or response text.

Usage (servers via tools/smp/lab.py; SMP_SERVER, BEICHEN_DATA_DIR and
SMP_EULA_FILE must be set — see lab.py):
    python tools/save_diff.py --smp-gate --scratch /tmp/smp-live-gate-01 --keep
    python tools/save_diff/smp_gate.py --ticks 1000
    python tools/save_diff/smp_gate.py --dry-run        # plan + prerequisites
    python tools/save_diff/smp_gate.py --source-world <fixture-world>

Exit codes: 0 = pass, 1 = gate failures (assertions/diffs/logs/interactions),
2 = infrastructure abort (prerequisite/boot/dump failure).
"""
import argparse
import hashlib
import importlib.util
import json
import os
import re
import secrets
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
import uuid as _uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent
TOOLS = HERE.parent
ROOT = TOOLS.parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(TOOLS))

import anvil_dump  # noqa: E402  (same directory)
import smp_fixture as fx  # noqa: E402
import smp_delta  # noqa: E402
from smp import lab as smp_lab  # noqa: E402  (tools/smp/lab.py: server lifecycle)


def _load_save_diff():
    spec = importlib.util.spec_from_file_location("beichen_save_diff", TOOLS / "save_diff.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


sd = _load_save_diff()

FAIL_MARKERS = (
    "unknown command", "invalid syntax", "failed", "could not", "cannot",
    "can't", "no entity was found", "no player was found", "not found",
    "expected", "malformed", "invalid argument", "syntax error",
    "an error occurred", "<--[here]", "incorrect argument", "invalid command",
    "unknown scoreboard objective", "that position is not loaded", "too many blocks",
)

LOG_FAIL_PATTERNS = [
    re.compile(r"\bERROR\b"),
    re.compile(r"\bFATAL\b"),
    re.compile(r"panic", re.I),
    re.compile(r"[Ff]ailed to (load|save|read|parse)"),
    re.compile(r"[Cc]ould not (load|save|read|parse)"),
    re.compile(r"[Cc]aused by:"),
    re.compile(r"Exception", ),
    re.compile(r"crash report", re.I),
    re.compile(r"corrupt(ed|ion)?\b", re.I),
]
LOG_WARN_FAIL_PATTERNS = [
    re.compile(r"(?:\bWARN(?:ING)?\b|\[Warning\]).*(?:failed|could not|invalid|missing|"
               r"corrupt|unknown|ignoring|skipping|overwrit|downgrad|reset|serialization errors|"
               r"discarded|quarantin)", re.I),
]

UNPROVEN_STATIC = [
    "test_block (experimental) is attempted on vanilla; if vanilla refuses "
    "it, it is reported as skipped, not silently passed",
    "dragon flight during stepped ticks can destroy end blocks away from "
    "the asserted interact position; only listed end state is asserted",
    "the protocol-778 bot client has no inventory decode; player inventory "
    "correctness is asserted on saved playerdata at every hop, not over "
    "the wire, and held-map filling is arranged server-side (item replace)",
    "The fixture checks the home POI and its ticket count, not every POI type.",
    "lab.py writes difficulty=hard server.properties for both servers; "
    "the fixture's difficulty command is overridden at every boot "
    "(assertions do not rely on difficulty)",
    "beichen world root is located by level.dat under the lab workdir "
    "(expected workdir/world); a different layout is warned about and "
    "assertions then decide",
]


def log(msg):
    print(msg, flush=True)


# ---------------------------------------------------------------------------
# RCON (robust framing; save_diff._rcon reads one packet with a short timeout,
# which is not enough for `tick step 1000`).
# ---------------------------------------------------------------------------

class Rcon:
    """Blocking RCON framed by request id with exact reads only.

    No timed peeking and no partial reads: every command reads whole
    packets (read_exact on the length prefix, never a bare recv) until
    the response is provably complete (short final chunk, or the mirror
    packet id-1 after a multi-packet reply — probed on vanilla 26.4).
    A slow command therefore waits exactly as long as the server takes —
    the socket timeout is the caller's bound, never a polling interval.
    """

    def __init__(self, port, password, timeout=30):
        self.sock = socket.create_connection(("127.0.0.1", port), timeout=timeout)
        self.sock.settimeout(timeout)
        self._next_id = 100
        rid = self._alloc()
        self._send(rid, 3, password)
        pid, _typ, _body = self._read_until(rid, expect_type=2)
        if pid == -1:
            raise PermissionError("rcon auth rejected")

    def _alloc(self):
        self._next_id += 1
        return self._next_id

    def _send(self, rid, typ, body):
        payload = struct.pack("<ii", rid, typ) + body.encode() + b"\x00\x00"
        self.sock.sendall(struct.pack("<i", len(payload)) + payload)

    def _read_exact(self, n):
        buf = b""
        while len(buf) < n:
            chunk = self.sock.recv(n - len(buf))
            if not chunk:
                raise ConnectionError("rcon closed mid-packet")
            buf += chunk
        return buf

    def _read_packet(self):
        (length,) = struct.unpack("<i", self._read_exact(4))
        data = self._read_exact(length)
        rid, typ = struct.unpack_from("<ii", data, 0)
        body = data[8:].split(b"\x00")[0].decode("utf-8", "replace")
        return rid, typ, body

    def _read_until(self, rid, expect_type):
        # Probed against vanilla 26.4: a short reply is ONE packet with our
        # id and no terminator follows it; a reply over the 4096 chunk size
        # arrives as same-id packets ending with the mirror packet (id-1).
        # So: exact-read same-id packets until a short final chunk or the
        # mirror arrives.  Never waits on a timer to decide "done".
        parts = []
        while True:
            pid, typ, body = self._read_packet()
            if pid == rid - 1:
                break  # mirror terminator ends a multi-packet response
            if pid == -1:
                raise PermissionError("rcon auth rejected")
            if pid != rid or typ != expect_type:
                continue  # stray packet from an earlier exchange
            if expect_type == 2:
                return pid, typ, body  # auth reply is a single packet
            parts.append(body)
            if len(body) < 4096:
                break  # short final chunk: response complete
        return rid, expect_type, "".join(parts)

    def cmd(self, command, timeout=120):
        self.sock.settimeout(timeout)
        rid = self._alloc()
        self._send(rid, 2, command)
        return self._read_until(rid, expect_type=0)[2]

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


def _response_failed(resp: str) -> bool:
    low = resp.lower()
    return any(m in low for m in FAIL_MARKERS)


def _open_port(port):
    s = socket.socket()
    s.settimeout(0.5)
    try:
        s.connect(("127.0.0.1", port))
        return True
    except OSError:
        return False
    finally:
        s.close()


def _port_free(port):
    s = socket.socket()
    try:
        s.bind(("127.0.0.1", port))
        return True
    except OSError:
        return False
    finally:
        s.close()


def _parse_ints(text):
    return [int(m) for m in re.findall(r"-?\d+", text or "")]


# ---------------------------------------------------------------------------
# Gate
# ---------------------------------------------------------------------------

class Gate:
    def __init__(self, args):
        self.args = args
        self.nonce = _uuid.uuid4().hex[:8]
        self.scratch = Path(args.scratch) if args.scratch else \
            ROOT / "run" / f"smp-gate-{self.nonce}"
        self.report = {
            "gate": "smp-save-roundtrip",
            "nonce": self.nonce,
            "ticks_requested": args.ticks,
            "phases": {},
            "assertions": [],
            "diffs": {},
            "log_scans": [],
            "interactions": [],
            "fixture": {"controlled": getattr(args, "controlled", False)},
            "tick_evidence": {},
            "failures": [],
            "warnings": [],
            "unproven": list(UNPROVEN_STATIC),
        }
        self.failed = False
        self.aborted = False
        # Both servers run through tools/smp/lab.py's server() CM in
        # gate-owned workdirs under scratch (ephemeral loopback ports,
        # direct world/ inside each workdir).  No xtask slots, no shared
        # oracle directory, no duplicated process config.
        if getattr(args, "eula_file", None):
            os.environ["SMP_EULA_FILE"] = str(Path(args.eula_file))
        self.rcon_pw = secrets.token_hex(16)  # never written to the report
        self.lab_vanilla_dir = self.scratch / "lab-vanilla"
        self.lab_beichen_dir = self.scratch / "lab-beichen"
        self._vanilla_ctx = None
        self._beichen_ctx = None
        self.vanilla_game = None
        self.vanilla_control = None
        self.beichen_game = None
        self.beichen_control = None
        self.vanilla_version = "26.4"
        self.map_ids = []
        self.optional_placed = None
        self.entity_index = {}
        self.previous_progress = None
        self.level_times = {}

    # -- bookkeeping -------------------------------------------------------
    def fail(self, phase, kind, detail):
        self.failed = True
        self.report["failures"].append(
            {"phase": phase, "kind": kind, "detail": str(detail)[:2000]})
        log(f"  FAIL[{phase}/{kind}] {detail}")

    def warn(self, phase, detail):
        self.report["warnings"].append({"phase": phase, "detail": str(detail)[:500]})
        log(f"  WARN[{phase}] {detail}")

    def abort(self, phase, detail):
        self.aborted = True
        self.fail(phase, "infra", detail)

    # -- prerequisites -----------------------------------------------------
    def preflight(self):
        """Fail closed before any server starts (lab.py owns the rest)."""
        ok = True
        checks = []
        smp_server = os.environ.get("SMP_SERVER")
        checks.append(("SMP_SERVER (built beichenmc)",
                       bool(smp_server) and Path(smp_server).is_file(),
                       str(smp_server or "unset; point it at a built release binary")))
        data_dir = Path(os.environ.get("BEICHEN_DATA_DIR") or ROOT / "vanilla-data")
        meta = data_dir / "meta.json"
        data_ok = False
        data_detail = str(meta)
        if meta.is_file():
            try:
                data_ok = json.loads(meta.read_text())["id"] == "26.4"
            except Exception as exc:
                data_detail = f"{meta}: {exc}"
        checks.append(("BEICHEN_DATA_DIR is 26.4 runtime", data_ok, data_detail))
        eula = os.environ.get("SMP_EULA_FILE")
        eula_ok = bool(eula) and Path(eula).is_file() and \
            "eula=true" in Path(eula).read_text(errors="replace").splitlines()
        checks.append(("accepted eula file (SMP_EULA_FILE)", eula_ok,
                       str(eula or "unset; set SMP_EULA_FILE to an accepted eula.txt")))
        checks.append(("java (lab vanilla launch)", shutil.which("java") is not None,
                       str(shutil.which("java") or "not on PATH")))
        checks.append(("node", shutil.which("node") is not None,
                       str(shutil.which("node") or "not on PATH")))
        jar = ROOT / ".vanilla-26.4" / "server-26.4.jar"
        checks.append(("pinned vanilla jar", jar.is_file(), str(jar)))
        bot_client = TOOLS / "bedrock-bots" / "java263_client.mjs"
        if not self.args.skip_bot_hops:
            checks.append(("protocol-778 bot client", bot_client.is_file(),
                           str(bot_client)))
        for name, passed, detail in checks:
            self.report["phases"].setdefault("preflight", []).append(
                {"check": name, "ok": bool(passed), "detail": detail})
            log(f"  preflight {name}: {'ok' if passed else 'MISSING'} ({detail})")
            if not passed:
                ok = False
        if not ok:
            self.abort("preflight", "prerequisites missing (see report.phases.preflight)")
        return ok

    # -- servers via tools/smp/lab.py ---------------------------------------
    def _lab_enter(self, phase, vanilla, workdir):
        outdir = self.scratch / "logs" / phase
        outdir.mkdir(parents=True, exist_ok=True)
        workdir.mkdir(parents=True, exist_ok=True)
        # Private loopback fixture boots only: allow-flight keeps the
        # stationary fixture bot from vanilla's floating kick.
        trace = (outdir / "removals.jsonl").resolve()
        ctx = smp_lab.server(outdir, self.rcon_pw, vanilla=vanilla, workdir=workdir,
                             allow_flight=vanilla, extra_env=None if vanilla else {
                                 "BEICHEN_SMP_REMOVAL_TRACE": str(trace),
                                 "BEICHEN_SMP_REMOVAL_TRACE_UUIDS": "",
                             })
        try:
            game, control = ctx.__enter__()
        except Exception as exc:
            self.abort(phase, f"lab {'vanilla' if vanilla else 'beichen'} start failed: "
                       f"{exc} (log in {outdir})")
            return None
        return ctx, game, control

    def _lab_exit(self, phase, ctx):
        if ctx is None:
            return
        try:
            ctx.__exit__(None, None, None)
        except Exception as exc:
            self.fail(phase, "crash", f"server exited badly on stop: {exc}")

    def vanilla_start(self, phase):
        r = self._lab_enter(phase, True, self.lab_vanilla_dir)
        if r is None:
            return False
        self._vanilla_ctx, self.vanilla_game, self.vanilla_control = r
        return True

    def vanilla_stop(self, phase="vanilla"):
        ctx, self._vanilla_ctx = self._vanilla_ctx, None
        self._lab_exit(phase, ctx)
        self.vanilla_game = self.vanilla_control = None

    def beichen_start(self, phase):
        r = self._lab_enter(phase, False, self.lab_beichen_dir)
        if r is None:
            return False
        self._beichen_ctx, self.beichen_game, self.beichen_control = r
        return True

    def beichen_stop(self, phase="beichen"):
        ctx, self._beichen_ctx = self._beichen_ctx, None
        self._lab_exit(phase, ctx)
        self.beichen_game = self.beichen_control = None

    def vanilla_rcon_cmds(self, phase, cmds):
        """Vanilla console commands; a failure marker OR an empty response
        fails the phase (an expectation never matches an empty response,
        and `say`-style probes are never used)."""
        try:
            rc = Rcon(self.vanilla_control, self.rcon_pw, timeout=30)
        except OSError as exc:
            self.abort(phase, f"vanilla RCON connect failed: {exc}")
            return False
        ok = True
        try:
            for cmd in cmds:
                resp = rc.cmd(cmd, timeout=180)
                if _response_failed(resp) or not resp.strip():
                    self.fail(phase, "command", f"{cmd!r} -> {resp.strip()[:200]!r}")
                    ok = False
                else:
                    log(f"    ok: {cmd[:90]}")
        except (OSError, ConnectionError, TimeoutError) as exc:
            self.abort(phase, f"vanilla RCON died: {exc}")
            ok = False
        finally:
            rc.close()
        return ok

    def vanilla_snapshot(self, phase, dest: Path):
        ok = self.vanilla_rcon_cmds(phase, ["save-all flush"])
        self.vanilla_stop(phase)
        self.snapshot_log(phase, self.scratch / "logs" / phase / "vanilla.log")
        self.scan_log(phase, self.scratch / "logs" / f"{phase}.log")
        world = self.lab_vanilla_dir / "world"
        if not world.is_dir():
            self.abort(phase, f"vanilla world {world} missing after save")
            return False
        if dest.exists():
            shutil.rmtree(dest)
        shutil.copytree(world, dest, symlinks=False,
                        ignore=shutil.ignore_patterns("session.lock"))
        return ok

    def vanilla_load_world(self, phase, world: Path):
        self.vanilla_stop(phase)
        dest = self.lab_vanilla_dir / "world"
        if dest.exists():
            shutil.rmtree(dest)
        shutil.copytree(world, dest, symlinks=False,
                        ignore=shutil.ignore_patterns("session.lock"))

    _BEICHEN_EMPTY_OK = ("tick ", "save-all", "save-on", "save-off")

    def beichen_rcon(self, phase, cmds, timeout=30):
        """Returns [(cmd, response)].  Empty responses fail except for the
        tick/save commands above."""
        out = []
        try:
            rc = Rcon(self.beichen_control, self.rcon_pw, timeout=30)
        except OSError as exc:
            self.abort(phase, f"beichen RCON connect failed: {exc}")
            return out
        try:
            for cmd in cmds:
                resp = rc.cmd(cmd, timeout=timeout)
                out.append((cmd, resp))
                if _response_failed(resp):
                    self.fail(phase, "command", f"{cmd!r} -> {resp.strip()[:200]!r}")
                elif not resp.strip() and not cmd.startswith(self._BEICHEN_EMPTY_OK):
                    self.fail(phase, "command",
                              f"{cmd!r} -> empty response (expected a reply)")
        except (OSError, ConnectionError, TimeoutError) as exc:
            self.abort(phase, f"beichen RCON died: {exc}")
        finally:
            rc.close()
        return out

    def find_level_dir(self, workdir: Path, phase):
        cand = workdir / "world"
        if (cand / "level.dat").is_file():
            return cand
        hits = sorted(workdir.rglob("level.dat"), key=lambda p: len(p.parts))
        if hits:
            self.warn(phase, f"world root is {hits[0].parent}, not workdir/world")
            return hits[0].parent
        self.abort(phase, f"no level.dat under {workdir}")
        return None

    def beichen_snapshot(self, phase, dest: Path):
        self.beichen_stop(phase)
        self.snapshot_log(phase, self.scratch / "logs" / phase / "beichen.log")
        self.scan_log(phase, self.scratch / "logs" / f"{phase}.log")
        world = self.find_level_dir(self.lab_beichen_dir, phase)
        if world is None:
            return False
        if dest.exists():
            shutil.rmtree(dest)
        shutil.copytree(world, dest, symlinks=False,
                        ignore=shutil.ignore_patterns("session.lock"))
        return True

    def run_bot_blocking(self, phase, game_port, stay_seconds, extra=()):
        """One idle bot session; returns its JSON report or None."""
        if self.args.skip_bot_hops:
            self.warn(phase, "bot hop skipped (--skip-bot-hops)")
            return None
        out_json = self.scratch / f"bot-{phase}.json"
        cmd = [shutil.which("node"), str(HERE / "smp_player.js"),
               "--host", "127.0.0.1", "--port", str(game_port),
               "--name", fx.BOT_NAME,
               "--stay-seconds", str(stay_seconds),
               "--timeout", str(stay_seconds + 120),
               "--out", str(out_json), *extra]
        log(f"  $ {' '.join(cmd)}")
        try:
            r = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True,
                               timeout=stay_seconds + 180)
        except subprocess.TimeoutExpired:
            self.fail(phase, "bot", "bot helper timed out")
            return None
        report = None
        if out_json.is_file():
            try:
                report = json.loads(out_json.read_text())
            except Exception:
                report = None
        if report is None:
            self.fail(phase, "bot",
                      f"bot helper produced no report (rc={r.returncode}): "
                      f"{(r.stdout + r.stderr)[-800:]}")
            return None
        self.report["phases"].setdefault(f"bot-{phase}", []).append(report)
        return report

    def check_bot_session(self, phase, report):
        """The 778 client proves spawn+position+clean disconnect; inventory
        correctness is asserted on the saved playerdata at this hop."""
        if report is None or self.args.skip_bot_hops:
            return
        if not report.get("spawned") or not report.get("gotPosition"):
            self.fail(phase, "bot",
                      f"bot did not reach Play with a position: {report.get('errors')}")
            return
        errs = report.get("errors") or []
        if errs:
            self.fail(phase, "bot", f"bot session errors: {errs[:3]}")

    # -- logs ------------------------------------------------------------------
    def snapshot_log(self, phase, src: Path):
        dest_dir = self.scratch / "logs"
        dest_dir.mkdir(parents=True, exist_ok=True)
        if src.is_file():
            shutil.copyfile(src, dest_dir / f"{phase}.log")
        else:
            self.warn(phase, f"log {src} missing; cannot scan it")

    def scan_log(self, phase, path: Path):
        entry = {"phase": phase, "file": str(path), "failures": []}
        self.report["log_scans"].append(entry)
        if not path.is_file():
            entry["failures"].append("log missing at scan time")
            self.fail(phase, "log", f"log missing at scan time: {path}")
            return
        allow = [re.compile(p) for p in self.args.allow_log]
        try:
            lines = path.read_text(errors="replace").splitlines()
        except OSError as exc:
            entry["failures"].append(f"log unreadable: {exc}")
            self.fail(phase, "log", f"log unreadable: {exc}")
            return
        for line in lines:
            if any(p.search(line) for p in allow):
                continue
            for pat in LOG_FAIL_PATTERNS:
                if pat.search(line):
                    entry["failures"].append(line.strip()[:300])
                    break
            else:
                for pat in LOG_WARN_FAIL_PATTERNS:
                    if pat.search(line):
                        entry["failures"].append("WARN: " + line.strip()[:300])
                        break
        for f in entry["failures"][:50]:
            self.fail(phase, "log", f)

    # -- dumps + assertions -----------------------------------------------------
    def dump_phase(self, phase, world: Path):
        out = self.scratch / f"{phase}.jsonl"
        log(f"[dump {phase}] {world}")
        sd.dump_world(world, out)
        errors = 0
        index = self.entity_index[phase] = {}
        with out.open() as fh:
            fh.readline()
            for line in fh:
                rec = json.loads(line)
                if rec.get("error"):
                    errors += 1
                    self.fail(phase, "corrupt",
                              f"{rec.get('file')}#{rec.get('pos')}: {rec['error']}")
                elif self._entity_region(rec["file"]):
                    self.index_entities(phase, index, rec)
        self.report["phases"].setdefault(phase, []).append(
            {"dump": str(out), "corrupt_records": errors})
        return out

    def check_phase(self, phase, world: Path, interacted: bool):
        view = fx.WorldView(world, anvil_dump)
        if phase == "v0":
            # Fixture construction and real player movement can trigger the sensor.
            sensor = view.be_at("minecraft:overworld", fx.BE_POS["sculk_sensor"])
            self.sensor_frequency = (sensor or {}).get("last_vibration_frequency")
            home = view.poi_at((158, 65, 105))
            self.home_tickets = home[0].get("free_tickets") if home else None
            if self.home_tickets not in (0, 1):
                self.fail(phase, "fixture", "home must have a valid initial free_tickets count")
        self.level_times[phase] = self.level_time(world)
        ctx = {"phase": phase, "interacted": interacted, "map_ids": self.map_ids,
               "sensor_frequency": self.sensor_frequency, "home_tickets": self.home_tickets,
               "previous_progress": self.previous_progress, "joined": not self.args.skip_bot_hops}
        for cid, desc, fn in fx.build_assertions():
            try:
                err = fn(view, ctx)
            except Exception as exc:  # a broken assertion is a failure, loudly
                err = f"assertion raised {exc!r}"
            ok = err is None
            self.report["assertions"].append(
                {"phase": phase, "id": cid, "desc": desc, "ok": ok,
                 "detail": err or ""})
            if not ok:
                self.fail(phase, "assert", f"{cid}: {err}")
        if "progress" in ctx:
            self.previous_progress = ctx["progress"]
            self.report.setdefault("progress", {})[phase] = {
                "advancements": len(self.previous_progress["advancements"]),
                "criteria": sum(len(a["criteria"]) for a in self.previous_progress["advancements"].values()),
                "custom_stats": self.previous_progress["stats"].get("minecraft:custom", {}),
            }
        if phase == "v0" and self.optional_placed:
            be = view.be_at("minecraft:overworld", (176, 65, 108))
            ok = be is not None and be.get("id") == "minecraft:test_block"
            self.report["assertions"].append(
                {"phase": phase, "id": "be.test_block", "ok": ok,
                 "desc": "optional test_block persists",
                 "detail": "" if ok else "test_block missing after vanilla accepted it"})
            if not ok:
                self.fail(phase, "assert", "be.test_block: missing")
        return view

    # -- tick stepping -------------------------------------------------------------
    def steps_on_beichen(self, phase):
        """Freeze, interact, step `--ticks`, unfreeze, save. Returns gametime samples."""
        samples = []
        self.beichen_rcon(phase, ["tick freeze"])
        q = self.beichen_rcon(phase, ["time query gametime"])
        start = _parse_ints(q[0][1])[-1] if q and _parse_ints(q[0][1]) else None
        interactions = []
        for evidence, cmd in fx.INTERACTION_COMMANDS:
            resp = self.beichen_rcon(phase, [cmd])
            text = resp[0][1] if resp else ""
            entry = {"evidence": evidence, "cmd": cmd,
                     "response": text.strip()[:300],
                     "ok": not _response_failed(text)}
            interactions.append(entry)
            self.report["interactions"].append(entry)
        self.beichen_rcon(phase, [f"tick step {self.args.ticks}"], timeout=900)
        deadline = time.monotonic() + 180 + self.args.ticks * 0.1
        while time.monotonic() < deadline and start is not None:
            q = self.beichen_rcon(phase, ["time query gametime"])
            vals = _parse_ints(q[0][1]) if q else []
            if vals:
                samples.append(vals[-1])
                if vals[-1] >= start + self.args.ticks:
                    break
            time.sleep(0.5)
        if start is None or not samples or samples[-1] != start + self.args.ticks:
            self.fail(phase, "ticks", f"expected {self.args.ticks} ticks, start={start}, final={samples[-1:]}")
        self.beichen_rcon(phase, ["tick unfreeze"])
        self.report["tick_evidence"][phase] = {
            "start_gametime": start, "samples": samples,
            "requested": self.args.ticks}
        self.beichen_rcon(phase, ["save-all flush"], timeout=180)
        return samples

    def steps_on_vanilla(self, phase, ticks=200):
        self.vanilla_rcon_cmds(phase, ["tick freeze"])
        rc = Rcon(self.vanilla_control, self.rcon_pw, timeout=30)
        try:
            start = _parse_ints(rc.cmd("time query gametime"))[-1]
            self.vanilla_rcon_cmds(phase, [f"tick step {ticks}"])
            deadline = time.monotonic() + 180
            while time.monotonic() < deadline:
                now = _parse_ints(rc.cmd("time query gametime"))[-1]
                if now >= start + ticks:
                    break
                time.sleep(0.5)
            if now - start != ticks:
                self.fail(phase, "ticks", f"advanced {now - start}, expected {ticks}")
        finally:
            rc.close()
        self.vanilla_rcon_cmds(phase, ["tick unfreeze", "save-all flush"])

    # -- diffs ----------------------------------------------------------------------
    def load_records_by_label(self, jsonl: Path, labels):
        want = set(labels)
        out = {}
        if not want:
            return out
        for key, rec in sd._records(jsonl):
            lab = sd._label(key[0], rec)
            if lab in want:
                out[lab] = rec
        return out

    @staticmethod
    def _raised_columns(label, before, after):
        # Do not infer a column edit just because the command succeeded. Check
        # its actual cell on both sides, including the chunk-spanning gold fill.
        dimension = label.split("/")[2]
        cx, cz = map(int, label.rsplit("#", 1)[1].split(","))
        edits = fx.placed_columns(dimension, cx, cz)
        if not edits:
            return {}
        sections = []
        for rec in (before, after):
            rows = rec["values"]["sections"]
            by_y = {s["Y"][1]: s for s in rows}
            if len(by_y) != len(rows):
                return {}
            sections.append(by_y)
        heights = {}
        for sy in {y // 16 for y, _ in edits.values()}:
            a, b = (s[sy]["block_states"] for s in sections)
            for i, (old, new) in enumerate(zip(smp_delta._blocks(a), smp_delta._blocks(b))):
                col = i & 255
                y = sy * 16 + (i >> 8)
                if col not in edits or edits[col][0] != y:
                    continue
                if old not in ("minecraft:air", {"": "minecraft:air"}):
                    return {}
                target = edits[col][1]
                if new not in (target, {"": target}) and not (
                        isinstance(new, dict) and new.get("id") == target):
                    return {}
                heights[col] = y + 1 + (64 if dimension == "overworld" else 0)
        return heights if len(heights) == len(edits) else {}

    def diff_hops(self, tag, a_jsonl, b_jsonl, kind, interacted):
        out = self.scratch / f"diff-{tag}.json"
        left, right = tag.split("_")
        t0, t1 = self.level_times.get(left), self.level_times.get(right)
        elapsed = t1 - t0 if t0 is not None and t1 is not None else None
        if elapsed is not None and elapsed < 0:
            self.fail(tag, "ticks", f"game clock rewound: {t0} -> {t1}")
        verified = {}
        terrain = {}

        def observe(label, key, a, b):
            # Use full typed values during the streaming join. The raw diff
            # remains an independent artifact, including every drift below.
            reason = smp_delta.equivalent(label, key, a, b, elapsed)
            if reason:
                verified[label, key] = reason
            if key == "sections" and isinstance(a, list) and isinstance(b, list):
                try:
                    cx, cz = map(int, label.rsplit("#", 1)[1].split(","))
                    terrain[label] = smp_delta.section_changes(a, b, cx, cz)
                    if (label.startswith(("dimensions/minecraft/overworld/region/",
                                          "dimensions/minecraft/the_end/region/"))
                            and set(terrain[label]["changed"]) == {"SkyLight"}
                            and smp_delta.same_sparse_sky(a, b)):
                        verified[label, key] = "identical effective skylight"
                except (KeyError, ValueError, IndexError, TypeError) as exc:
                    self.fail(tag, "corrupt", f"{label}: malformed section: {exc}")

        report = sd.compare_worlds(a_jsonl, b_jsonl, out, observe=observe)
        # Reclassification requires a complete, successful B1 fixture.
        checks = [a["ok"] for a in self.report["assertions"] if a["phase"] == "b1"]
        interact_ok = interacted and bool(checks) and all(checks)
        summary = {
            "objects": report["objects"],
            "tolerated": report["tolerated"],
            "expected_drift": len(report["expected_drift"]),
            "reclassified_interactions": [],
            "reclassified_entities": 0,
            "reclassified_boot_files": [],
            "entries": 0,
        }
        summary["elapsed_ticks"] = elapsed
        summary["section_changes"] = terrain
        summary["verified_drift"] = {}
        # The raw diff still records movement by chunk. Match entities globally
        # even when save_diff would tolerate a changed UUID in the same chunk.
        self.compare_entities(tag, self.entity_index.pop(left), self.entity_index[right],
                              interact_ok, summary)
        entries = []
        for e in report["entries"]:
            reason = verified.get((e["file"], e["path"]))
            if reason:
                summary["verified_drift"].setdefault(reason, []).append(e["file"] + ":" + e["path"])
                continue
            if self._entity_region(e["file"]) and e["path"] in ("Entities", "Position", "DataVersion"):
                continue  # UUID, location metadata and duplicates checked in index_entities.
            entries.append(e)
        # 1. A fixture edit cannot explain a missing terrain chunk.
        for key in ("files_only_in_vanilla", "files_only_in_ours"):
            # A moving mob can create or empty an entity-region slot. Any
            # extra chunk metadata is still compared in `entries` above.
            report[key] = [lab for lab in report[key] if not self._entity_region(lab)]
        only_labels = report["files_only_in_vanilla"] + report["files_only_in_ours"]
        if only_labels:
            recs_a = self.load_records_by_label(a_jsonl, only_labels)
            recs_b = self.load_records_by_label(b_jsonl, only_labels)
            keep_a, keep_b = [], []
            for lab in report["files_only_in_vanilla"]:
                rec = recs_a.get(lab) or {}
                if self._all_empty(rec.get("values") or {}):
                    summary["reclassified_boot_files"].append(lab)
                else:
                    keep_a.append(lab)
            for lab in report["files_only_in_ours"]:
                rec = recs_b.get(lab) or {}
                if self._all_empty(rec.get("values") or {}):
                    summary["reclassified_boot_files"].append(lab)
                else:
                    keep_b.append(lab)
            # compare_worlds already expanded object-only into entries;
            # drop the entries belonging to reclassified labels.
            reclassified = set(summary["reclassified_boot_files"])
            entries = [e for e in entries if e["file"] not in reclassified]
            for lab in keep_a:
                self.fail(tag, "diff", f"object only in vanilla: {lab}")
            for lab in keep_b:
                self.fail(tag, "diff", f"object only in ours: {lab}")
            report.pop("files_only_in_vanilla", None)
            report.pop("files_only_in_ours", None)
        # 2. Interaction-pattern entries (V0->B1 only, and only if earned).
        if kind == "v0_b1" and interact_ok:
            maps = {"Heightmaps/" + name for name in
                    ("MOTION_BLOCKING", "MOTION_BLOCKING_NO_LEAVES", "OCEAN_FLOOR", "WORLD_SURFACE")}
            candidates = {e["file"] for e in entries if e["path"] in maps
                          and e["file"] in terrain and e["file"].startswith(
                              ("dimensions/minecraft/overworld/region/", "dimensions/minecraft/the_end/region/"))}
            labels = candidates | {e["file"] for e in entries if e["path"] in ("data/PlayerScores", "block_entities")}
            before = self.load_records_by_label(a_jsonl, labels)
            after = self.load_records_by_label(b_jsonl, labels)
            columns = {}
            for lab in candidates & before.keys() & after.keys():
                try:
                    columns[lab] = self._raised_columns(lab, before[lab], after[lab])
                except (KeyError, ValueError, TypeError, IndexError) as exc:
                    self.fail(tag, "corrupt", f"{lab}: cannot verify placement: {exc}")
            rest = []
            for e in entries:
                lab = e["file"]
                key = e["path"]
                if key in maps and columns.get(lab) and smp_delta.raised_heightmap(
                        before[lab]["values"].get(key), after[lab]["values"].get(key), columns[lab]):
                    summary["reclassified_interactions"].append(e)
                elif self._interaction_entry(e, before.get(lab), after.get(lab)):
                    summary["reclassified_interactions"].append(e)
                else:
                    rest.append(e)
            entries = rest
        summary["entries"] = len(entries)
        for e in entries[:50]:
            self.fail(tag, "diff", f"{e['file']}:{e['path']} "
                      f"vanilla={e['vanilla']} ours={e['ours']}")
        if len(entries) > 50:
            self.fail(tag, "diff", f"... and {len(entries) - 50} more divergent values (see {out})")
        self.report["diffs"][tag] = summary
        log(f"[diff {tag}] objects={summary['objects']} entries={summary['entries']} "
            f"interaction_reclassified={len(summary['reclassified_interactions'])} "
            f"entity_reclassified={summary['reclassified_entities']} "
            f"boot_files={len(summary['reclassified_boot_files'])}")
        return summary

    @staticmethod
    def _all_empty(values):
        def empty(v):
            if v is None:
                return True
            if isinstance(v, list):
                return all(empty(x) for x in v)
            if isinstance(v, dict):
                return all(empty(x) for x in v.values())
            if isinstance(v, str):
                return v == ""
            return False
        return all(empty(v) for v in values.values())

    def _interaction_entry(self, e, before, after):
        path = e["path"]
        lab = e["file"].replace("\\", "/")
        if lab == "data/minecraft/world_clocks.dat" and path == "data/minecraft:overworld/total_ticks":
            # /time set day moves forward to the next day boundary + 1000.
            if e["vanilla"].isdigit() and e["ours"].isdigit():
                a, b = int(e["vanilla"]), int(e["ours"])
                return b % 24000 == 1000 and a <= b <= a + 24000
        if lab == "data/minecraft/game_rules.dat" and path == "data/minecraft:advance_time":
            return (e["vanilla"], e["ours"]) == ("1", "0")
        if lab.endswith("/overworld/data/minecraft/world_border.dat") and path in ("data/size", "data/lerp_target"):
            return (e["vanilla"] in (str(fx.BORDER_FIXTURE), str(float(fx.BORDER_FIXTURE))) and
                    e["ours"] in (str(fx.BORDER_INTERACTED), str(float(fx.BORDER_INTERACTED))))
        if not before or not after:
            return False
        if lab == "data/minecraft/scoreboard.dat" and path == "data/PlayerScores":
            return self._marker_only(before, after)
        if path != "block_entities" or "/overworld/region/" not in lab:
            return False

        def ordered(rec, original):
            rows = []
            for be in rec["values"].get("block_entities", []):
                pos = (be.get("x"), be.get("y"), be.get("z"))
                if be.get("id") == "minecraft:chest":
                    if not original and pos == fx.CLONE_POS:
                        continue  # clone content independently checked by interact.clone_chest
                    if pos == fx.BE_POS["chest"]:
                        count = fx.CHEST_COUNT_FIXTURE if original else fx.CHEST_COUNT_INTERACTED
                        items = [{**item, "count": 0} if item.get("Slot") == ["b", 0]
                                  and item.get("id") == "minecraft:diamond" and item.get("count") == count
                                  else item for item in be.get("Items", [])]
                        be = {**be, "Items": items}
                rows.append(json.dumps(be, sort_keys=True))
            return sorted(rows)

        return ordered(before, True) == ordered(after, False)

    @staticmethod
    def _marker_only(before, after):
        """Compare every score and component except the commanded marker value."""
        def scores(rec, expected):
            rows = rec["values"].get("data/PlayerScores", [])
            if not isinstance(rows, list) or not all(isinstance(row, dict) for row in rows):
                return None
            marker = [row for row in rows if row.get("Name") == "#smp_marker"
                      and row.get("Objective") == "smp_obj"]
            if len(marker) != 1 or marker[0].get("Score") != expected:
                return None
            return sorted(json.dumps({**r, "Score": 0} if r is marker[0] else r, sort_keys=True)
                          for r in rows)

        a = scores(before, fx.SCORE_FIXTURE)
        return a is not None and a == scores(after, fx.SCORE_INTERACTED)

    @staticmethod
    def _entity_region(label):
        path = label.replace("\\", "/").split("#", 1)[0]
        return path.endswith(".mca") and Path(path).parent.name == "entities"

    def index_entities(self, phase, index, rec):
        label = sd._label(rec["file"], rec)
        values = rec["values"]
        if values.get("Position") != ["I", rec["pos"]]:
            self.fail(phase, "diff-entities", f"{label}: wrong entity chunk Position")
        entities = values.get("Entities")
        if not isinstance(entities, list):
            self.fail(phase, "diff-entities", f"{label}: invalid Entities list")
            return
        for ent in fx.entity_tree(entities):
            uid = ent.get("UUID") if isinstance(ent, dict) else None
            if not (isinstance(uid, list) and len(uid) == 2 and uid[0] == "I"
                    and isinstance(uid[1], list) and len(uid[1]) == 4
                    and all(isinstance(n, int) for n in uid[1])):
                self.fail(phase, "diff-entities", f"{label}: invalid entity UUID")
                continue
            key = tuple(uid[1])
            if key in index:
                self.fail(phase, "diff-entities", f"{label}: duplicate UUID {key} also in {index[key][0]}")
                continue
            # Compare a mount's seat order by UUID. The occupants' own
            # payloads are compared separately, even across a dismount.
            if "Passengers" in ent:
                riders = ent["Passengers"]
                if not isinstance(riders, list):
                    self.fail(phase, "diff-entities", f"{label}: invalid Passengers on {key}")
                else:
                    ent = {**ent, "Passengers": [r.get("UUID") for r in riders if isinstance(r, dict)]}
            index[key] = (label, ent)

    def removal_evidence(self, phase, missing):
        path = self.scratch / "logs" / phase / "removals.jsonl"
        events = {}
        if not missing or not path.is_file():
            return events
        wanted = {str(_uuid.UUID(bytes=b"".join(n.to_bytes(4, "big", signed=True) for n in uid)))
                  for uid in missing}
        with path.open(encoding="utf-8") as lines:
            for line in lines:
                row = json.loads(line)
                if row["event"] == "truncated":
                    self.fail(phase, "trace", "removal trace truncated")
                elif row["uuid"] in wanted:
                    events.setdefault(row["uuid"], []).append(row)
        return events

    def verify_vanilla_loads(self, world, removals):
        """Cold-boot a clean copy only on a flagged Vanilla disappearance.

        Evidence only: even a positive UUID read cannot excuse an unexplained
        later exit. An unloaded entity is not automatically a missing record.
        """
        if not removals:
            return
        phase = "v1-cold"
        with tempfile.TemporaryDirectory(dir=self.scratch) as root:
            work = Path(root)
            shutil.copytree(world, work / "world", ignore=shutil.ignore_patterns("session.lock"))
            started = self._lab_enter(phase, True, work)
            if started is None:
                return
            ctx, _, control = started
            try:
                rc = Rcon(control, self.rcon_pw)
                try:
                    frozen = rc.cmd("tick freeze")
                    if "frozen" not in frozen.lower():
                        self.fail(phase, "trace", f"could not freeze Vanilla: {frozen[:100]}")
                        return
                    for uid, record in removals.items():
                        # Require a positive read of the UUID itself. Names,
                        # custom text and command diagnostics are not evidence.
                        expected = _uuid.UUID(uid).bytes
                        raw = rc.cmd(f"data get entity {uid} UUID").strip()
                        match = re.search(r"data: \[I; (-?\d+), (-?\d+), (-?\d+), (-?\d+)\]$", raw)
                        found = bool(match and tuple(map(int, match.groups())) == struct.unpack(">4i", expected))
                        record["vanilla_cold_load"] = "confirmed" if found else "not observed"
                finally:
                    rc.close()
            except (OSError, ConnectionError, TimeoutError) as exc:
                self.fail(phase, "trace", f"could not query Vanilla UUIDs: {exc}")
            finally:
                self._lab_exit(phase, ctx)
                self.scan_log(phase, self.scratch / "logs" / phase / "vanilla.log")

    def compare_entities(self, tag, before, after, interact, summary):
        """Track the same UUID across region boundaries, without stripping nested item data."""
        events = self.removal_evidence(tag.split("_")[1], before.keys() - after.keys())
        summary["removals"] = {}
        for uid in sorted(before.keys() | after.keys()):
            old_label, old = before.get(uid, (None, {}))
            new_label, new = after.get(uid, (None, {}))
            tags = (old or new).get("Tags", [])
            if not old or not new:
                if interact and ((not new and tags == ["smp_sacrifice"] and old.get("id") == "minecraft:chicken")
                                 or (not old and tags == ["smp_interact_cow"] and new.get("id") == "minecraft:cow")):
                    continue
                change = "removed" if not new else "added"
                if not new:
                    # An unload is not proof of death. Even confirmed deaths
                    # stay in the strict diff, with evidence for investigation.
                    key = str(_uuid.UUID(bytes=b"".join(n.to_bytes(4, "big", signed=True) for n in uid)))
                    rows = events.get(key, [])
                    causes = [e["cause"] for e in rows if e["stage"] == "removed"]
                    summary["removals"][key] = {"id": old.get("id"), "events": rows}
                    change += f" {old['id']} ({', '.join(causes) if causes else 'no observed exit'})"
                else:
                    change += f" {new['id']}"
                self.fail(tag, "diff-entities", f"{old_label or new_label}: {change} UUID {uid} {tags}")
                continue
            a, b = sd._strip_entity_runtime(old), sd._strip_entity_runtime(new)
            if (interact and "smp_cow" in tags and fx.text_of(a.get("CustomName")) == fx.COW_NAME_FIXTURE
                    and fx.text_of(b.get("CustomName")) == fx.COW_NAME_INTERACTED):
                a.pop("CustomName")
                b.pop("CustomName")
            changed = []
            for key in sorted(a.keys() | b.keys()):
                if key in a and key in b and a[key] == b[key]:
                    continue
                reason = smp_delta.entity_drift(key, old, new, summary["elapsed_ticks"])
                if reason:
                    summary["verified_drift"].setdefault(reason, []).append(uid)
                else:
                    changed.append(key)
            if Path(old_label).parent != Path(new_label).parent:
                changed.append("dimension")
            if changed:
                self.fail(tag, "diff-entities",
                          f"{old_label} -> {new_label}: {old.get('id')} UUID {uid} {tags}: {', '.join(changed)}")
            elif old_label != new_label:
                summary["reclassified_entities"] += 1

    # -- level time -------------------------------------------------------------
    def level_time(self, world: Path):
        try:
            plain = anvil_dump.plain(anvil_dump.read_dat(world / "level.dat"), True)
            val = (plain.get("Data") or {}).get("Time")
            return val if isinstance(val, int) else None
        except Exception as exc:
            self.fail("level_time", "corrupt", f"level.dat unreadable in {world}: {exc}")
            return None

    # -- fixture build ----------------------------------------------------------------
    def build_fixture(self):
        v0 = self.scratch / "v0-world"
        phase = "fixture-a"
        self.lab_vanilla_dir.mkdir(parents=True, exist_ok=True)
        # Fresh world: the jar generates one when world/ is absent.
        world_dir = self.lab_vanilla_dir / "world"
        if world_dir.exists():
            shutil.rmtree(world_dir)
        if not self.vanilla_start(phase):
            return None
        cmds = fx.platform_commands() + fx.block_entity_commands() + \
            fx.other_dimension_commands() + fx.entity_commands() + \
            fx.world_state_commands()
        self.optional_placed = None
        test_cmd = ("setblock 176 65 108 minecraft:test_block" +
                    (fx.OPTIONAL_BE_SPECS[0][2] or ""))
        # Place tickets first and wait for actual residency before writes.
        tickets = [cmd for cmd in cmds if "forceload add" in cmd]
        cmds = [cmd for cmd in cmds if "forceload add" not in cmd]
        if self.args.controlled:
            # Isolate random terrain growth and new spawns from serialization.
            # Do not change the default live run or its strict comparators.
            rules = ["gamerule random_tick_speed 0", "gamerule spawn_mobs false",
                     "gamerule spawn_wandering_traders false"]
            if not self.vanilla_rcon_cmds(phase, rules):
                self.abort(phase, "could not establish controlled fixture rules")
                return None
        if not self.vanilla_rcon_cmds(phase, tickets):
            self.abort(phase, "could not load fixture area")
            return None
        rc = Rcon(self.vanilla_control, self.rcon_pw, timeout=30)
        try:
            for dimension, x, z in (("overworld", 100, 100), ("overworld", 183, 183),
                                    ("overworld", 300, 300), ("the_nether", 48, 48),
                                    ("the_end", 108, 108), ("the_end", 143, 143)):
                deadline = time.monotonic() + 60
                while not rc.cmd(f"execute in minecraft:{dimension} if loaded {x} 65 {z}").startswith("Test passed"):
                    if time.monotonic() >= deadline:
                        self.abort(phase, f"fixture chunk not loaded: {dimension} {x} {z}")
                        return None
                    time.sleep(0.25)
        finally:
            rc.close()
        if not self.vanilla_rcon_cmds(phase, cmds):
            self.vanilla_stop()
            self.abort(phase, "fixture command failed on vanilla (see failures)")
            return None
        # Optional experimental block: attempt last, record, never fatal here;
        # presence is asserted later if vanilla accepted it.
        try:
            rc = Rcon(self.vanilla_control, self.rcon_pw, timeout=30)
            resp = rc.cmd(test_cmd)
            rc.close()
            self.optional_placed = not _response_failed(resp)
            self.report["fixture"]["optional_test_block"] = {
                "placed": self.optional_placed, "response": resp.strip()[:200]}
            if not self.optional_placed:
                self.warn(phase, f"test_block refused by vanilla: {resp.strip()[:120]}")
        except (OSError, ConnectionError) as exc:
            self.report["fixture"]["optional_test_block"] = {
                "placed": False, "response": f"rcon error {exc}"}
        if not self.args.skip_bot_hops:
            self._fixture_bot()
            if self.aborted:
                return None
        else:
            self.warn(phase, "fixture bot skipped; player/map assertions will fail closed")
            self.vanilla_rcon_cmds(phase, fx.PLAYER_COMMANDS[:1] + fx.PLAYER_COMMANDS[1:2])
        if not self.vanilla_snapshot(phase, v0):
            if self.aborted:
                return None
        # Phase B needs the map ids the bot created.
        self.map_ids = self._scan_map_ids(v0)
        self.report["fixture"]["map_ids_phase_a"] = self.map_ids
        if not self.map_ids:
            self.fail(phase, "fixture", "no data/minecraft/maps/<id>.dat produced by the fixture bot")
            self.abort(phase, "map fixture failed; cannot build phase B")
            return None
        phase_b = "fixture-b"
        self.vanilla_load_world(phase_b, v0)
        if not self.vanilla_start(phase_b):
            return None
        cmds_b = fx.phase_b_commands(min(self.map_ids))
        if not self.vanilla_rcon_cmds(phase_b, cmds_b):
            self.vanilla_stop()
            self.abort(phase_b, "phase-B commands failed on vanilla")
            return None
        if not self.vanilla_snapshot(phase_b, v0):
            return None
        self.map_ids = self._scan_map_ids(v0) or self.map_ids
        self.report["fixture"]["be_types_covered"] = sorted(
            fx.EXPECTED_BE_IDS & set(fx.BE_ID_BY_KEY.values()))
        self.report["fixture"]["be_types_missing"] = sorted(
            fx.EXPECTED_BE_IDS - set(self.report["fixture"]["be_types_covered"]))
        if self.report["fixture"]["be_types_missing"]:
            self.fail("fixture", "coverage",
                      f"fixture definition misses BE types: "
                      f"{self.report['fixture']['be_types_missing']}")
        return v0

    def _bot_session(self, phase, label, stay, extra, after_join=None, poll_s=1.0):
        """Wait for this client's first position, not a prior login with the same name."""
        out_json = self.scratch / f"bot-fixture-{label}.json"
        ready = self.scratch / f"bot-{self.report['nonce']}-{label}.ready"
        cmd = [shutil.which("node"), str(HERE / "smp_player.js"),
               "--host", "127.0.0.1", "--port", str(self.vanilla_game),
               "--name", fx.BOT_NAME, "--stay-seconds", str(stay),
               "--timeout", str(stay + 120), "--out", str(out_json),
               "--ready-file", str(ready), *extra]
        log(f"  $ {' '.join(cmd)}")
        proc = subprocess.Popen(cmd, cwd=ROOT, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, text=True)
        try:
            deadline = time.time() + 90
            joined = False
            while time.time() < deadline and not joined and proc.poll() is None:
                if not ready.exists():
                    time.sleep(poll_s)
                    continue
                try:
                    rc = Rcon(self.vanilla_control, self.rcon_pw, timeout=10)
                    resp = rc.cmd("list", timeout=15)
                    rc.close()
                    joined = fx.BOT_NAME in resp
                except (OSError, ConnectionError, TimeoutError):
                    pass
                if not joined:
                    time.sleep(poll_s)
            if not joined:
                self.fail(phase, "bot", f"[{label}] never appeared in RCON list")
            elif after_join is not None:
                after_join()
            outs, _ = proc.communicate(timeout=stay + 120)
        except subprocess.TimeoutExpired:
            proc.kill()
            self.abort(phase, f"fixture bot [{label}] timed out")
            return None
        report = None
        if out_json.is_file():
            try:
                report = json.loads(out_json.read_text())
            except Exception:
                report = None
        self.report["phases"].setdefault(f"bot-fixture-{label}", []).append(
            report or {"error": "no report", "stdout": (outs or "")[-500:]})
        if report is None:
            self.abort(phase, f"fixture bot [{label}] produced no report")
            return None
        if not report.get("spawned") or not report.get("gotPosition"):
            self.fail(phase, "bot",
                      f"[{label}] never reached Play: {report.get('errors')}")
            self.abort(phase, f"fixture bot [{label}] failed")
            return None
        if report.get("errors"):
            self.fail(phase, "bot", f"[{label}] errors: {report['errors'][:3]}")
        return report

    def _fixture_bot(self):
        """Three short sessions (probed: long cross-dimension stays get
        the 778 client float-kicked by vanilla; short entries do not):
        overworld for all player state + map fill + dig, then brief
        nether and end entries — entering the end is what spawns the
        dragon fight on an otherwise command-only server."""
        phase = "fixture-bot"

        def _ow_setup():
            self.vanilla_rcon_cmds(phase, fx.PLAYER_COMMANDS)
            # Let the survival dig land (adapter digs at +6s), then switch
            # to creative for the stationary map-hold: vanilla 26.4 answers
            # `gamemode` over RCON with an empty reply, so success is
            # verified by reading playerGameType back, never assumed.
            time.sleep(8)
            try:
                rc = Rcon(self.vanilla_control, self.rcon_pw, timeout=10)
                resp = rc.cmd("gamemode creative SmpFixture", timeout=30)
                rc.close()
                if _response_failed(resp):
                    self.fail(phase, "command", f"gamemode creative -> {resp[:200]!r}")
            except (OSError, ConnectionError, TimeoutError) as exc:
                self.fail(phase, "command", f"gamemode creative died: {exc}")
                return
            try:
                rc = Rcon(self.vanilla_control, self.rcon_pw, timeout=10)
                resp = rc.cmd("data get entity SmpFixture playerGameType", timeout=30)
                rc.close()
                vals = _parse_ints(resp)
                if not resp.strip() or not vals or vals[-1] != 1:
                    self.fail(phase, "command",
                              f"playerGameType not creative after gamemode: {resp[:200]!r}")
            except (OSError, ConnectionError, TimeoutError) as exc:
                self.fail(phase, "command", f"playerGameType read died: {exc}")

        report = self._bot_session(
            phase, "ow", stay=14, extra=["--dig", "--use-map", "--dig-delay-seconds", "6"],
            after_join=_ow_setup)
        if report is None:
            return
        dig = report.get("dig") or ""
        if dig.startswith("dig failed") or dig.startswith("no diggable"):
            self.warn(phase, f"fixture bot dig problem: {dig} (stats assertion will decide)")
        for label, tp in (
                ("nether", "execute in minecraft:the_nether run tp SmpFixture 60 65 50"),
                ("end", "execute in minecraft:the_end run tp SmpFixture 0 90 0")):
            def _enter(_tp=tp):
                self.vanilla_rcon_cmds(phase, [_tp])
                time.sleep(1)
            if self._bot_session(phase, label, stay=12, extra=[],
                                 after_join=_enter, poll_s=0.25) is None:
                return

    _scan_map_ids = staticmethod(fx.map_ids)

    def source_fixture(self, src: Path):
        v0 = self.scratch / "v0-world"
        if v0.exists():
            shutil.rmtree(v0)
        shutil.copytree(src, v0, symlinks=False,
                        ignore=shutil.ignore_patterns("session.lock"))
        self.map_ids = self._scan_map_ids(v0)
        self.report["fixture"]["source_world"] = str(src)
        return v0

    # -- main pipeline ------------------------------------------------------------------
    def run(self):
        # Cleanup owns every world below scratch. Never reuse an operator's
        # directory or nest generated copies inside the source world.
        if self.args.source_world:
            source = (ROOT / self.args.source_world).resolve()
            if self.scratch.resolve().is_relative_to(source):
                raise SystemExit("scratch must be outside the source world")
        try:
            self.scratch.mkdir(parents=True)
        except FileExistsError:
            raise SystemExit("scratch already exists; choose a fresh path") from None
        (self.scratch / "logs").mkdir()
        self.report["scratch"] = str(self.scratch)
        self.report["vanilla_version"] = self.vanilla_version
        self.report["bot_protocol"] = 778
        self.report["lab_env"] = {
            "SMP_SERVER": os.environ.get("SMP_SERVER"),
            "BEICHEN_DATA_DIR": os.environ.get("BEICHEN_DATA_DIR"),
        }
        if self.args.dry_run:
            return self.dry_run()
        if not self.preflight():
            return self.finish(2)
        try:
            return self.pipeline()
        finally:
            self.cleanup()

    def dry_run(self):
        self.report["mode"] = "dry-run"
        cmds = fx.platform_commands() + fx.block_entity_commands() + \
            fx.other_dimension_commands() + fx.entity_commands() + \
            fx.world_state_commands()
        plan = {
            "fixture_commands_phase_a": len(cmds),
            "fixture_commands_phase_b": len(fx.phase_b_commands(1)),
            "player_commands": len(fx.PLAYER_COMMANDS),
            "interactions": [e for e, _c in fx.INTERACTION_COMMANDS],
            "assertions_per_hop": len(fx.build_assertions()),
            "be_types": sorted(fx.EXPECTED_BE_IDS),
            "be_types_missing_from_fixture": sorted(
                fx.EXPECTED_BE_IDS - {fx.BE_ID_BY_KEY[k]
                                      for k in list(fx.BE_POS) + list(fx.SPECIAL_BE_POS)}),
            "entities": [t for t, _c, _e in fx.ENTITY_SPECS],
            "ports": "ephemeral loopback ports allocated by lab.py at enter",
            "prereq_smp_server": os.environ.get("SMP_SERVER"),
            "prereq_eula_file": os.environ.get("SMP_EULA_FILE"),
            "prereq_node": shutil.which("node"),
            "prereq_java": shutil.which("java"),
            "bot_protocol": 778,
            "bot_client": str(TOOLS / "bedrock-bots" / "java263_client.mjs"),
        }
        self.report["dry_run_plan"] = plan
        log("[dry-run] " + json.dumps(plan, indent=1, default=str)[:3000])
        return self.finish(0)

    def pipeline(self):
        # ---- fixture ------------------------------------------------------
        if self.args.source_world:
            src = Path(self.args.source_world)
            if not src.is_absolute():
                src = ROOT / src
            if not src.is_dir():
                self.abort("fixture", f"source world {src} missing")
                return self.finish(2)
            v0 = self.source_fixture(src)
        else:
            v0 = self.build_fixture()
            if self.aborted or v0 is None:
                return self.finish(2)
        self.check_phase("v0", v0, interacted=False)
        t_v0 = self.level_times["v0"]
        if t_v0 is None:
            return self.finish(2)
        v0_jsonl = self.dump_phase("v0", v0)
        if self._corrupt_in(v0_jsonl):
            return self.finish(2)

        # Stage the fixture as the lab beichen workdir's direct world/.
        bw = self.lab_beichen_dir / "world"
        bw.parent.mkdir(parents=True, exist_ok=True)
        if bw.exists():
            shutil.rmtree(bw)
        shutil.copytree(v0, bw, symlinks=False,
                        ignore=shutil.ignore_patterns("session.lock"))

        # ---- Beichen hop 1: interactions + N ticks -------------------------
        if not self.beichen_start("b1"):
            return self.finish(2)
        bot1 = self.run_bot_blocking("b1", self.beichen_game, stay_seconds=5)
        self.check_bot_session("b1", bot1)
        self.steps_on_beichen("b1")
        b1 = self.scratch / "b1-world"
        if not self.beichen_snapshot("b1", b1):
            return self.finish(2)
        self.check_phase("b1", b1, interacted=True)
        b1_jsonl = self.dump_phase("b1", b1)
        t_b1 = self.level_times["b1"]
        if t_b1 is not None and t_v0 is not None:
            delta = t_b1 - t_v0
            self.report["tick_evidence"]["v0_b1_level_time_delta"] = {
                "v0": t_v0, "b1": t_b1, "delta": delta, "requested": self.args.ticks}
            log(f"  level Time delta v0->b1: {delta} (requested {self.args.ticks})")
            if delta < self.args.ticks:
                self.fail("b1", "ticks",
                          f"level Time advanced only {delta} < {self.args.ticks} "
                          "requested ticks")
            elif delta > self.args.ticks + 20000:
                self.fail("b1", "ticks",
                          f"level Time advanced {delta}, suspiciously more than "
                          f"{self.args.ticks}+boot slack")

        # ---- Beichen hop 2: restart ----------------------------------------
        if not self.beichen_start("b2"):
            return self.finish(2)
        bot2 = self.run_bot_blocking("b2", self.beichen_game, stay_seconds=5)
        self.check_bot_session("b2", bot2)
        self.beichen_rcon("b2", ["save-all flush"], timeout=180)
        b2 = self.scratch / "b2-world"
        if not self.beichen_snapshot("b2", b2):
            return self.finish(2)
        self.check_phase("b2", b2, interacted=True)
        b2_jsonl = self.dump_phase("b2", b2)

        # ---- Vanilla final hop ----------------------------------------------
        self.lab_vanilla_dir.mkdir(parents=True, exist_ok=True)
        self.vanilla_load_world("v1", b2)
        if not self.vanilla_start("v1"):
            return self.finish(2)
        botv = self.run_bot_blocking("v1", self.vanilla_game, stay_seconds=5)
        self.check_bot_session("v1", botv)
        self.steps_on_vanilla("v1", ticks=200)
        v1 = self.scratch / "v1-world"
        if not self.vanilla_snapshot("v1", v1):
            return self.finish(2)
        self.check_phase("v1", v1, interacted=True)
        v1_jsonl = self.dump_phase("v1", v1)
        t_b2, t_v1 = self.level_times["b2"], self.level_times["v1"]
        if t_b2 is not None and t_v1 is not None:
            self.report["tick_evidence"]["b2_v1_level_time_delta"] = t_v1 - t_b2
            if t_v1 - t_b2 < 150:
                self.fail("v1", "ticks",
                          f"vanilla hop advanced level Time only {t_v1 - t_b2} ticks")

        # ---- diffs ------------------------------------------------------------
        self.diff_hops("v0_b1", v0_jsonl, b1_jsonl, "v0_b1", interacted=True)
        self.diff_hops("b1_b2", b1_jsonl, b2_jsonl, "b1_b2", interacted=False)
        self.diff_hops("b2_v1", b2_jsonl, v1_jsonl, "b2_v1", interacted=False)
        self.verify_vanilla_loads(b2, self.report["diffs"]["b2_v1"]["removals"])
        return self.finish(1 if self.failed else 0)

    def _corrupt_in(self, jsonl):
        for e in self.report["phases"].get(jsonl.stem, []):
            if e.get("corrupt_records"):
                return True
        return False

    def cleanup(self):
        try:
            self.beichen_stop()
        except Exception:
            pass
        try:
            self.vanilla_stop()
        except Exception:
            pass
        if not self.args.keep:
            for d in (self.lab_vanilla_dir, self.lab_beichen_dir):
                if d.exists():
                    shutil.rmtree(d, ignore_errors=True)
        if not self.args.keep:
            for name in ("v0-world", "b1-world", "b2-world", "v1-world"):
                d = self.scratch / name
                if d.exists():
                    shutil.rmtree(d, ignore_errors=True)

    def finish(self, code):
        self.report["result"] = {0: "PASS", 1: "FAIL", 2: "ABORT"}[code]
        self.report["failure_count"] = len(self.report["failures"])
        # Every fixture assertion is re-checked at the final tick (V1 dump).
        final = [a for a in self.report["assertions"] if a["phase"] == "v1"]
        self.report["final_tick_assertions"] = {
            "count": len(final), "passed": sum(1 for a in final if a["ok"]),
            "ids": [a["id"] for a in final]}
        out = Path(self.args.json) if self.args.json else self.scratch / "report.json"
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(self.report, indent=1, default=str))
        log(f"[smp-gate] {self.report['result']} failures={len(self.report['failures'])} "
            f"report={out}")
        return code


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--eula-file", default=None,
                    help="accepted eula.txt (default $SMP_EULA_FILE)")
    ap.add_argument("--ticks", type=int, default=1000)
    ap.add_argument("--scratch", default=None,
                    help="new scratch directory (must not exist; default run/smp-gate-<nonce>)")
    ap.add_argument("--json", default=None, help="report path (default <scratch>/report.json)")
    ap.add_argument("--keep", action="store_true",
                    help="keep world copies and lab workdirs")
    ap.add_argument("--source-world", default=None,
                    help="prebuilt vanilla fixture world to round-trip instead of building one")
    ap.add_argument("--controlled", action="store_true",
                    help="diagnostic fresh fixture without natural spawning, wandering traders or random block ticks")
    ap.add_argument("--skip-bot-hops", action="store_true",
                    help="do not join bots (player/map fixture state then fails closed "
                         "unless --source-world already carries it)")
    ap.add_argument("--allow-log", action="append", default=[],
                    help="regex for log lines to whitelist (repeatable)")
    ap.add_argument("--dry-run", action="store_true",
                    help="print the plan and prerequisites; start no server")
    args = ap.parse_args(argv)
    if args.controlled and args.source_world:
        ap.error("--controlled requires a fresh fixture, not --source-world")
    if args.ticks < 1:
        ap.error("--ticks must be >= 1")
    gate = Gate(args)
    return gate.run()


if __name__ == "__main__":
    sys.exit(main())
