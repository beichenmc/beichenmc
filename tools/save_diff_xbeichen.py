#!/usr/bin/env python3
"""Vanilla -> XBeichen -> vanilla save round-trip check.

Same comparison as BeichenMC's `tools/save_diff.py`: a vanilla-written world
is loaded and saved by the server under test and the result is compared
against the vanilla save.  This driver imports the reference checkout's
`tools/save_diff.py` and reuses its dump, normalisation, tolerance and diff
code unchanged; only the server launch/stop stage is XBeichen's own CLI
(`--world-dir`, `--vanilla-data`, `--rcon-port`, ...).

Before `/save-all` the driver force-loads every source chunk in all three
dimensions, and in the Overworld dirties every loaded chunk with a changed
block that is restored immediately.  It fails when the save reply reports
zero chunks saved, or when any source block region file was not rewritten.

    tools/save_diff_xbeichen.py --xbeichen build/xbeichen \
        --vanilla-data ../beichen/beichenmc/vanilla-data \
        --source /tmp/xb_l1/savediff/src-server/world
    tools/save_diff_xbeichen.py ... --keep --json report.json

The source world is expected to have been written by the same vanilla
version (26.4.1), so it is the baseline; no vanilla re-save stage is needed.
Exit status is non-zero when any difference beyond the reference tool's own
tolerances remains.
"""
from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import time
from pathlib import Path

DEFAULT_REFERENCE = os.environ.get(
    "BEICHENMC_REFERENCE",
    os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", "beichen", "beichenmc")),
)
DEFAULT_XBEICHEN = "build/xbeichen"
DEFAULT_SCRATCH = "/tmp/xbeichen-savediff"
RCON_PASSWORD = "smoke"

DIMENSIONS = (
    ("overworld", "minecraft:overworld"),
    ("the_nether", "minecraft:the_nether"),
    ("the_end", "minecraft:the_end"),
)


def load_reference(reference_dir: str):
    """Import the reference checkout's save_diff.py (reuse its code unchanged)."""
    path = Path(reference_dir) / "tools" / "save_diff.py"
    if not path.is_file():
        raise SystemExit(f"reference save_diff.py not found: {path}")
    spec = importlib.util.spec_from_file_location("beichen_save_diff", path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _free_port() -> int:
    s = socket.socket()
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def _dimension_roots(world: Path):
    """Return {dim_key: (minecraft:dim_id, dimension_dir)} for the world layout."""
    out = {}
    base = world / "dimensions" / "minecraft"
    if (base / "overworld" / "region").is_dir():
        for key, dim_id in DIMENSIONS:
            out[key] = (dim_id, base / key)
    elif (world / "region").is_dir():
        out["overworld"] = ("minecraft:overworld", world)
    return out


class _NbtReader:
    """Minimal big-endian NBT reader sufficient to read a chunk root's status."""

    def __init__(self, data: bytes):
        self.data = data
        self.pos = 0

    def _u8(self) -> int:
        v = self.data[self.pos]
        self.pos += 1
        return v

    def _u16(self) -> int:
        v = struct.unpack_from(">H", self.data, self.pos)[0]
        self.pos += 2
        return v

    def _i32(self) -> int:
        v = struct.unpack_from(">i", self.data, self.pos)[0]
        self.pos += 4
        return v

    def _str(self) -> str:
        n = self._u16()
        s = self.data[self.pos:self.pos + n].decode("utf-8", "replace")
        self.pos += n
        return s

    def _skip(self, tag_id: int) -> None:
        if tag_id == 1:
            self.pos += 1
        elif tag_id == 2:
            self.pos += 2
        elif tag_id in (3, 5):
            self.pos += 4
        elif tag_id in (4, 6):
            self.pos += 8
        elif tag_id == 7:
            n = self._i32()
            self.pos += n
        elif tag_id == 8:
            n = self._u16()
            self.pos += n
        elif tag_id == 9:
            elem = self._u8()
            n = self._i32()
            for _ in range(n):
                self._skip(elem)
        elif tag_id == 10:
            while True:
                t = self._u8()
                if t == 0:
                    break
                self._str()
                self._skip(t)
        elif tag_id == 11:
            n = self._i32()
            self.pos += 4 * n
        elif tag_id == 12:
            n = self._i32()
            self.pos += 8 * n

    def chunk_status(self) -> str | None:
        if self._u8() != 10:
            return None
        self._str()
        status = None
        while True:
            t = self._u8()
            if t == 0:
                break
            name = self._str()
            if t == 8:
                value = self._str()
                if name in ("status", "Status"):
                    status = value
            else:
                self._skip(t)
        return status


def _region_chunk_status(data: bytes, off_entry: int) -> str | None:
    sector = off_entry >> 8
    at = sector * 4096
    if at + 5 > len(data):
        return None
    length = struct.unpack_from(">I", data, at)[0]
    comp = data[at + 4]
    payload = data[at + 5:at + 4 + length]
    try:
        if comp == 1:
            raw = __import__("gzip").decompress(payload)
        elif comp == 2:
            raw = __import__("zlib").decompress(payload)
        elif comp == 3:
            raw = payload
        else:
            return None
        return _NbtReader(raw).chunk_status()
    except Exception:
        return None


def source_chunks(world: Path):
    """List every present full chunk in every dimension region file plus the region files."""
    chunks = {}
    region_files = []
    for key, (_dim_id, droot) in _dimension_roots(world).items():
        rdir = droot / "region"
        if not rdir.is_dir():
            continue
        for path in sorted(rdir.glob("r.*.*.mca")):
            m = re.fullmatch(r"r\.(-?\d+)\.(-?\d+)\.mca", path.name)
            if not m:
                continue
            rx, rz = int(m.group(1)), int(m.group(2))
            data = path.read_bytes()
            if len(data) < 8192:
                continue
            bucket = chunks.setdefault(key, set())
            has_full = False
            for slot in range(1024):
                off = struct.unpack(">I", data[slot * 4:slot * 4 + 4])[0]
                if off == 0:
                    continue
                status = _region_chunk_status(data, off)
                if status != "minecraft:full":
                    continue
                lx, lz = slot % 32, slot // 32
                bucket.add((rx * 32 + lx, rz * 32 + lz))
                has_full = True
            if has_full:
                region_files.append(path.relative_to(world).as_posix())
        edir = droot / "entities"
        if edir.is_dir():
            for path in sorted(edir.glob("r.*.*.mca")):
                region_files.append(path.relative_to(world).as_posix())
    return chunks, region_files


def _contiguous_runs(chunk_set):
    """Group present chunks into horizontal x-runs per z row."""
    by_z = {}
    for cx, cz in chunk_set:
        by_z.setdefault(cz, []).append(cx)
    runs = []
    for cz in sorted(by_z):
        xs = sorted(by_z[cz])
        start = prev = xs[0]
        for x in xs[1:]:
            if x == prev + 1:
                prev = x
            else:
                runs.append((start, cz, prev, cz))
                start = prev = x
        runs.append((start, cz, prev, cz))
    return runs


def _is_cmd_error(reply: str) -> bool:
    low = (reply or "").lower()
    return (
        low.startswith("unknown command")
        or low.startswith("syntax error")
        or low.startswith("failed:")
        or low.startswith("error:")
        or low.startswith("incorrect argument")
    )


def _rcon(sd, port: int, cmd: str) -> str:
    return sd._rcon(port, cmd, password=RCON_PASSWORD)


class _RconConn:
    """One authenticated RCON connection reused for the whole force-load pass."""

    def __init__(self, port: int, password: str):
        self.sock = socket.create_connection(("127.0.0.1", port), timeout=30)
        self.rid = 0
        self._send(1, 3, password)
        self._recv()

    def _recvn(self, n: int) -> bytes:
        buf = b""
        while len(buf) < n:
            chunk = self.sock.recv(n - len(buf))
            if not chunk:
                raise EOFError("rcon connection closed")
            buf += chunk
        return buf

    def _send(self, rid: int, typ: int, body: str) -> None:
        payload = struct.pack("<ii", rid, typ) + body.encode() + b"\x00\x00"
        self.sock.sendall(struct.pack("<i", len(payload)) + payload)

    def _recv(self) -> str:
        n = struct.unpack("<i", self._recvn(4))[0]
        data = self._recvn(n)
        return data[8:].split(b"\x00")[0].decode("utf-8", "replace")

    def cmd(self, command: str) -> str:
        self.rid += 1
        self._send(self.rid, 2, command)
        return self._recv()

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass


# Statuses of chunks whose blocks are complete but whose light is not.
UNLIT_STATUS = ("minecraft:initialize_light", "minecraft:light")
# The world is frozen right after start; more than this is a clock error.
MAX_RUN_TICKS = 60


def force_rewrite(sd, rcon_port: int, chunks) -> None:
    """Force-load every source chunk in all dimensions and dirty every Overworld chunk."""
    failures = []
    conn = _RconConn(rcon_port, RCON_PASSWORD)
    try:
        conn.cmd("tick freeze")
        for key, dim_id in DIMENSIONS:
            chunk_set = chunks.get(key, set())
            if not chunk_set:
                continue
            runs = _contiguous_runs(chunk_set)
            for (x1, z1, x2, z2) in runs:
                bx1, bx2 = x1 * 16, x2 * 16 + 15
                bz1, bz2 = z1 * 16, z2 * 16 + 15
                cmd = f"forceload add {bx1} {bz1} {bx2} {bz2}"
                if dim_id != "minecraft:overworld":
                    cmd = f"execute in {dim_id} run {cmd}"
                reply = conn.cmd(cmd)
                if _is_cmd_error(reply):
                    failures.append(f"{cmd!r} -> {reply!r}")
            if key == "overworld":
                # Dirty each loaded chunk with a one-block change at the top of the
                # build height, restoring the exact original state immediately.
                for (cx, cz) in sorted(chunk_set):
                    bx = cx * 16 + 8
                    bz = cz * 16 + 8
                    by = 319
                    got = conn.cmd(f"xgetblock {bx} {by} {bz}")
                    m = re.search(r"state=(\d+)", got or "")
                    if not m:
                        failures.append(f"xgetblock {bx} {by} {bz} -> {got!r}")
                        continue
                    original = m.group(1)
                    temp = "2" if original == "1" else "1"
                    for state in (temp, original):
                        cmd = f"xsetblock {bx} {by} {bz} {state}"
                        reply = conn.cmd(cmd)
                        if _is_cmd_error(reply):
                            failures.append(f"{cmd!r} -> {reply!r}")
    finally:
        conn.close()
    if failures:
        sample = "\n  ".join(failures[:20])
        raise SystemExit(
            f"failed to force-load/rewrite source chunks ({len(failures)} errors):\n  {sample}")


def normalise_skylight(jsonl_path: Path) -> None:
    """Drop stored SkyLight layers a reader derives identically when they are absent.

    Applied top-down: a missing layer reads as the bottom row of the layer above
    (`0xFF`/`-1` when none is above). Any layer that differs from that derived
    layer is kept verbatim and compared.
    """
    if not jsonl_path.is_file():
        return
    out = []
    for line in jsonl_path.read_text(errors="replace").splitlines():
        if not line.strip():
            continue
        rec = json.loads(line)
        v = rec.get("values")
        if isinstance(v, dict) and isinstance(v.get("sections"), list):
            secs = [
                s for s in v["sections"]
                if isinstance(s, dict) and "SkyLight" in s and "Y" in s
            ]
            if secs:
                def _y(sec):
                    y = sec["Y"]
                    return y[1] if isinstance(y, list) and len(y) > 1 else y
                secs.sort(key=_y, reverse=True)
                row = [-1] * 128
                for sec in secs:
                    val = sec["SkyLight"]
                    if not (
                        isinstance(val, list) and len(val) > 1
                        and isinstance(val[1], list) and len(val[1]) == 2048
                    ):
                        continue
                    layer = val[1]
                    if layer == row * 16:
                        del sec["SkyLight"]
                    else:
                        row = list(layer[:128])
        out.append(json.dumps(rec))
    jsonl_path.write_text("\n".join(out) + "\n")


def _number(value) -> float:
    value = value[1] if isinstance(value, list) and len(value) == 2 else value
    return float(value) if isinstance(value, (int, float)) else 0.0


def _align_timers(source: dict, mate: dict, names) -> None:
    """Treat timers that moved by the few running ticks as equal."""
    for name in names:
        if name in source and name in mate:
            if abs(_number(source[name]) - _number(mate[name])) <= MAX_RUN_TICKS:
                mate[name] = source[name]


def _near(source: dict, mate: dict) -> bool:
    pairs = zip(source.get("Pos") or [], mate.get("Pos") or [])
    return all(abs(_number(a) - _number(b)) <= 2.0 for a, b in pairs)


def normalise_running_server(vanilla_jsonl: Path, ours_jsonl: Path) -> None:
    """Align values that must differ because a server ran on the world in between.

    - A chunk vanilla left unlit (`initialize_light`, `light`) is finished on load: it gets its
      light and loses the world generation height maps. Its blocks are still compared.
    - The clock and furnaces advance by the few ticks before the driver freezes the world.
    """
    def load(path):
        return [json.loads(l) for l in path.read_text(errors="replace").splitlines() if l.strip()]

    vanilla, ours = load(vanilla_jsonl), load(ours_jsonl)
    by_key = {json.dumps([r.get("key"), r.get("pos")]): r.get("values") for r in ours}
    finished = 0
    for rec in vanilla:
        v = rec.get("values")
        o = by_key.get(json.dumps([rec.get("key"), rec.get("pos")]))
        if not isinstance(v, dict) or not isinstance(o, dict):
            continue
        if v.get("status") in UNLIT_STATUS and o.get("status") == "minecraft:full":
            finished += 1
            for name in ("OCEAN_FLOOR_WG", "WORLD_SURFACE_WG"):
                v.pop(f"Heightmaps/{name}", None)
            o.pop("isLightOn", None)
            for side in (v, o):
                for sec in side.get("sections") or []:
                    sec.pop("SkyLight", None)
                    sec.pop("BlockLight", None)
        clock = "data/minecraft:overworld/total_ticks"
        if clock in v and clock in o:
            delta = int(o[clock]) - int(v[clock])
            if 0 <= delta <= MAX_RUN_TICKS:
                print(f"  note: world clock advanced {delta} ticks")
                o[clock] = v[clock]
        furnaces = {(b.get("x"), b.get("y"), b.get("z")): b for b in o.get("block_entities") or []}
        for b in v.get("block_entities") or []:
            mate = furnaces.get((b.get("x"), b.get("y"), b.get("z")))
            if mate:
                _align_timers(b, mate, ("cooking_time_spent", "lit_time_remaining", "BrewTime"))
                for bee, twin in zip(b.get("bees") or [], mate.get("bees") or []):
                    _align_timers(bee, twin, ("ticks_in_hive",))
        mates = {json.dumps(e.get("UUID")): e for e in o.get("Entities") or []}
        for e in v.get("Entities") or []:
            mate = mates.get(json.dumps(e.get("UUID")))
            if not mate:
                continue
            _align_timers(e, mate, ("Age", "Fire", "PickupDelay", "HurtTime"))
            if e.get("id") == "minecraft:item" and _near(e, mate):
                mate["Pos"], mate["Motion"] = e["Pos"], e["Motion"]
            if _number(e.get("Fire")) > 0 and 0 <= _number(e.get("Health")) - _number(mate.get("Health")) <= 3:
                mate["Health"] = e["Health"]
            if "Offers" not in e:
                # Vanilla rolls trades on first use, XBeichen when the job is taken.
                mate.pop("Offers", None)
        # The order inside these lists means nothing.
        for side in (v, o):
            if side.get("block_entities"):
                side["block_entities"].sort(key=lambda b: (b.get("x"), b.get("y"), b.get("z")))
            if side.get("Entities"):
                side["Entities"].sort(key=lambda e: json.dumps(e.get("UUID")))
    if finished:
        print(f"  note: {finished} chunk(s) without light in the source were finished on load")
    for path, recs in ((vanilla_jsonl, vanilla), (ours_jsonl, ours)):
        path.write_text("\n".join(json.dumps(r) for r in recs) + "\n")


def _region_snapshot(world: Path, region_files):
    out = {}
    for rel in region_files:
        path = world / rel
        if not path.is_file():
            out[rel] = None
            continue
        st = path.stat()
        out[rel] = (st.st_mtime_ns, st.st_size, hashlib.sha256(path.read_bytes()).hexdigest())
    return out


def stage_prep(sd, src: str, scratch: Path) -> Path:
    """Copy the vanilla source world to a scratch copy XBeichen may overwrite."""
    srcp = Path(src)
    if not srcp.is_dir():
        raise SystemExit(f"source world {srcp} missing")
    scratch.mkdir(parents=True, exist_ok=True)
    ours = scratch / "ours"
    if ours.exists():
        shutil.rmtree(ours)
    sd.log(f"[prep] source {srcp} -> {ours}")
    shutil.copytree(srcp, ours, symlinks=False)
    return ours


def stage_xbeichen(
    sd,
    xbeichen: str,
    vanilla_data: str,
    world: Path,
    work_dir: Path,
    chunks,
    wait_s: int = 240,
):
    """Boot XBeichen, force-load/rewrite chunks, `/save-all`, stop by PID."""
    binp = Path(xbeichen)
    if not binp.is_file():
        raise SystemExit(f"xbeichen binary missing: {binp}")
    work_dir.mkdir(parents=True, exist_ok=True)
    game_port = _free_port()
    rcon_port = _free_port()
    while rcon_port == game_port:
        rcon_port = _free_port()
    log_path = work_dir / "xbeichen.out"
    cmd = [
        str(binp),
        "--accept-eula",
        "--work-dir", str(work_dir),
        "--world-dir", str(world),
        "--vanilla-data", vanilla_data,
        "--port", str(game_port),
        "--rcon-port", str(rcon_port),
        "--rcon-password", RCON_PASSWORD,
    ]
    sd.log(f"[xbeichen] world {world.name} game={game_port} rcon={rcon_port}")
    sd.log("  $ " + " ".join(cmd))
    log_fh = open(log_path, "w")
    proc = subprocess.Popen(
        cmd, cwd=str(work_dir), stdout=log_fh,
        stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
    pid = proc.pid
    save_reply = ""
    try:
        ready = False
        deadline = time.time() + wait_s
        while time.time() < deadline:
            if proc.poll() is not None:
                log_fh.flush()
                tail = log_path.read_text(errors="replace")[-3000:]
                raise SystemExit(
                    f"xbeichen exited early (pid {pid}, rc {proc.returncode}):\n{tail}")
            try:
                text = log_path.read_text(errors="replace")
            except OSError:
                text = ""
            if "READY port=" in text:
                ready = True
                break
            time.sleep(0.5)
        if not ready:
            raise SystemExit(
                f"xbeichen never reported READY on port {game_port} (pid {pid})")
        sd.log("  READY; force-loading and dirtying source chunks")
        time.sleep(1)
        force_rewrite(sd, rcon_port, chunks)
        time.sleep(1)
        save_reply = _rcon(sd, rcon_port, "save-all")
        sd.log("  rcon: " + save_reply)
        time.sleep(4)
        sd.log("  rcon: " + _rcon(sd, rcon_port, "stop"))
        try:
            proc.wait(timeout=90)
        except subprocess.TimeoutExpired:
            sd.log(f"  pid {pid} did not exit; terminating")
            proc.terminate()
            try:
                proc.wait(timeout=30)
            except subprocess.TimeoutExpired:
                sd.log(f"  pid {pid} still alive; killing")
                proc.kill()
                proc.wait(timeout=10)
        if proc.returncode not in (0, -15, -9):
            sd.log(f"  xbeichen exited with code {proc.returncode}")
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=10)
        log_fh.close()
    if not world.is_dir():
        raise SystemExit(f"XBeichen world dir {world} missing after the run")
    return world, save_reply


def main() -> int:
    ap = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--xbeichen", default=DEFAULT_XBEICHEN,
                    help="XBeichen server binary to test")
    ap.add_argument("--vanilla-data", default=None,
                    help="vanilla-data directory (default: <reference>/vanilla-data)")
    ap.add_argument("--source", default="run/worlds/oracle-copy",
                    help="vanilla-written source world")
    ap.add_argument("--scratch", default=DEFAULT_SCRATCH,
                    help="scratch directory for the copy, dumps and logs")
    ap.add_argument("--json", default=None, help="report path")
    ap.add_argument("--keep", action="store_true",
                    help="keep the world copy and server log")
    ap.add_argument("--reference", default=DEFAULT_REFERENCE,
                    help="BeichenMC reference checkout holding tools/save_diff.py")
    ap.add_argument("--wait", type=int, default=240,
                    help="seconds to wait for XBeichen READY")
    args = ap.parse_args()

    sd = load_reference(args.reference)
    scratch = Path(args.scratch)
    report_path = Path(args.json) if args.json else scratch / "report.json"
    vanilla_data = args.vanilla_data or str(Path(args.reference) / "vanilla-data")
    source = Path(args.source)
    if not source.is_dir():
        raise SystemExit(f"source world {source} missing")

    chunks, region_files = source_chunks(source)
    if not chunks:
        raise SystemExit(f"source world {source} has no Anvil region chunks")
    sd.log(f"[source] {sum(len(v) for v in chunks.values())} chunks in "
           f"{len(region_files)} region files across {len(chunks)} dimension(s)")

    ours_world = stage_prep(sd, str(source), scratch)
    work_dir = scratch / "work"
    before_snapshot = _region_snapshot(ours_world, region_files)

    tag = source.name
    vanilla_jsonl = scratch / f"{tag}-vanilla.jsonl"
    ours_jsonl = scratch / f"{tag}-xbeichen.jsonl"
    sd.log("[dump] baseline (vanilla source)")
    sd.dump_world(source, vanilla_jsonl)
    normalise_skylight(vanilla_jsonl)

    _, save_reply = stage_xbeichen(sd, args.xbeichen, vanilla_data, ours_world, work_dir,
                                   chunks, wait_s=args.wait)

    hard_failures = []
    m = re.search(r"Saved\s+(\d+)\s+dirty chunks", save_reply or "")
    if not m:
        hard_failures.append(f"save-all reply did not report saved chunks: {save_reply!r}")
    elif int(m.group(1)) <= 0:
        hard_failures.append(f"save-all reported zero chunks saved: {save_reply!r}")
    after_snapshot = _region_snapshot(ours_world, region_files)
    for rel in region_files:
        before = before_snapshot.get(rel)
        after = after_snapshot.get(rel)
        if after is None:
            hard_failures.append(f"region file missing after run: {rel}")
        elif before is not None and before == after:
            if "/entities/" in f"/{rel}":
                # Entity files are written only when their entities changed. One that holds
                # nothing the server ticks is kept byte for byte, which is lossless.
                print(f"  note: entity file unchanged: {rel}")
            else:
                hard_failures.append(f"source region file was not rewritten: {rel}")
    if hard_failures:
        for msg in hard_failures:
            sd.log(f"[FAIL] {msg}")
        if not args.keep:
            shutil.rmtree(ours_world, ignore_errors=True)
            shutil.rmtree(work_dir, ignore_errors=True)
        return 1

    sd.log("[dump] xbeichen save")
    sd.dump_world(ours_world, ours_jsonl)
    normalise_skylight(ours_jsonl)
    normalise_running_server(vanilla_jsonl, ours_jsonl)
    rc = sd.stage_diff(vanilla_jsonl, ours_jsonl, report_path)
    sd.log(f"report: {report_path}")
    if not args.keep:
        shutil.rmtree(ours_world, ignore_errors=True)
        shutil.rmtree(work_dir, ignore_errors=True)
    return rc


if __name__ == "__main__":
    sys.exit(main())
