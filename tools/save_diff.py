#!/usr/bin/env python3
"""Vanilla -> us -> vanilla save round-trip check.

A world written by the vanilla server is loaded and saved by BeichenMC; the
result is compared against the vanilla original. Anything that differs beyond
the tolerated list below is a save bug: the client will read a different world
than the one the player left.

    tools/save_diff.py                  # vanilla -> us -> vanilla, report
    tools/save_diff.py --keep           # keep the two dumps and the copy
    tools/save_diff.py --json report.json
    tools/save_diff.py --source run/worlds/oracle-copy --slot 6
    tools/save_diff.py --smp-gate       # live gate: vanilla fixture -> beichen
                                        # 1000 ticks + interactions -> restart
                                        # -> vanilla (tools/save_diff/smp_gate.py)

Stages (each one is skippable so a run can be resumed):
  1. `--stage prep`   copy the source world to a scratch dir;
  2. `--stage vanilla` run the vanilla oracle on it (optional, off by default:
                      the source is normally already vanilla-written) and dump
                      it — the BASELINE;
  3. `--stage ours`   run `cargo xtask serve <slot> --world <name> --fresh` on
                      a copy, `/save-all`, stop, and dump it;
  4. `--stage diff`   compare the two dumps.

The dump half is `tools/save_diff/anvil_dump.py` (ported from Horizon, MIT; see
THIRD_PARTY_NOTICES.md).

Kept under five minutes for the nightly: the whole-world dump of a 23 MB world
takes ~3 s per side, and the server boot dominates.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
DUMP = HERE / "save_diff" / "anvil_dump.py"

# ---------------------------------------------------------------------------
# Tolerated differences. Everything here is a value that a save round trip is
# ALLOWED to change on its own; anything else is reported.
# ---------------------------------------------------------------------------
#
# Chunk keys our writer omits when they are empty / not needed. Vanilla writes
# `block_ticks: []`, `entities: []`, `PostProcessing: [[], [], …]` and the
# `blending_data` section bounds into every chunk it saves; the port writes a
# leaner chunk and derives the same state on load. An EMPTY value on one side
# and ABSENT on the other is therefore the same chunk — but a NON-empty value
# that we dropped, or an item we invented, is a real bug and is reported.
EMPTY_TOLERANT_KEYS = (
    "block_ticks", "fluid_ticks", "entities", "PostProcessing",
    "min_section", "max_section", "blending_data",
)

# Chunk `Status` values whose difference is a lifecycle marker, not content:
# vanilla saves a chunk mid-pipeline as `initialize_light`; we write it as
# `full` only after the light engine ran. The blocks are identical, which the
# rest of the comparison proves.
TOLERATED_STATUS = {"minecraft:initialize_light", "minecraft:full", "minecraft:light"}

# `isLightOn` is a 1.18-era cache hint; vanilla drops it on save, we keep it.
TOLERATED_LIGHT_HINT = "isLightOn"

# `server.properties` overrides that win over the world file on load. Both
# servers here were started from a config, so these values describe the CONFIG,
# not the save: the oracle's `difficulty=normal` beats the world's `easy`. A
# round trip cannot preserve them and should not try.
CONFIG_OVERRIDDEN = (
    "level.dat/Data/difficulty_settings/difficulty",
    "level.dat/Data/difficulty_settings/locked",
    # `PrimaryLevelData.writeLastPlayed` stamps `Util.getEpochMillis()` on every
    # save, so the value IS the save time.
    "level.dat/Data/LastPlayed",
)

# Counters that advance while the server runs. The DELTA is expected (and
# reported); the value is not comparable across a boot.
# Per-entity fields that advance with every tick the server runs (or depend on
# the exact tick a mob was saved on). The entity itself, its position, its
# inventory and its components are compared — these are the counters.
ENTITY_RUNTIME_FIELDS = (
    "/DeathTime",
    "/HurtTime",
    "/Fire",
    "/Air",
    "/PortalCooldown",
    "/Age",           # item/entity age in ticks
    "/InLove",
    "/TicksSinceLastTrade",
    "/Brain/memories",  # brain memory timestamps move every tick
    "/UUID",            # a regenerated id is not a content change
    "/Pos",             # a mob that moved one tick earlier stands elsewhere
    "/Motion",
    "/Rotation",
    "/fall_distance",
    "/FallDistance",
    "/XpP",
    "/XpSeed",
)

RUNNING_COUNTERS = (
    "/clear_weather_time",
    "/rain_time",
    "/thunder_time",
    "/total_ticks",
    "/data/tick",          # raids.dat
)

# Matched against the flattened path, not the value:
#  - the writer's own bookkeeping (DataVersion, region timestamps);
#  - wall-clock fields the server refreshes on save;
#  - session state the port regenerates (tick counters that restart at 0 are
#    NOT tolerated: a wrong counter is a real bug, see the report).
TOLERATED_PREFIXES = (
    "level.dat/Data/DataVersion",
    "level.dat/Data/Version",
    # Region-file header timestamps; the chunk content is what matters.
    "/__header__/",
)

# Values whose difference is expected for a structural reason, but which are
# still REPORTED (in their own bucket) because the size of the drift is itself
# information: a world clock that moved by 62 ticks tells you how long our
# server ran, and a wrong `Time` base would be a real bug.
EXPECTED_DRIFT = (
    "level.dat/Data/Time",
    "level.dat/Data/DayTime",
)

# Path fragments tolerated anywhere: float last-bit noise on a coordinate that
# the engine recomputes through a different (but equivalent) expression.
TOLERATED_ANYWHERE = (
    "/LastUpdate",
    "/last_played",
)

# Whole files whose presence is not a content divergence. `session.lock` is a
# byte the running server owns; `level.dat_old` is vanilla's own backup.
IGNORED_FILES = ("session.lock", "level.dat_old")


def log(msg):
    print(msg, flush=True)


def run(cmd, **kw):
    log("  $ " + " ".join(str(c) for c in cmd))
    return subprocess.run(cmd, **kw)


def dump_world(world: Path, out_jsonl: Path) -> int:
    """Dump a whole world through the ported anvil reader, one record per line.

    Streaming (not one JSON object) is deliberate: a rich world is ~11k
    chunks and its `sections` lists alone run to hundreds of megabytes of
    Python objects, so streaming keeps peak memory bounded.
    Line 1 is a header; every later line is `{"key": [rel, index], …}`, so
    two dumps merge-join in constant memory.
    """
    log(f"  dumping {world}")
    t0 = time.time()
    r = subprocess.run(
        [sys.executable, str(DUMP), "--world-jsonl", str(world), str(out_jsonl)],
        capture_output=True, text=True,
    )
    if r.returncode != 0:
        raise SystemExit(f"anvil_dump failed: {r.stderr.strip()[:2000]}")
    n = int((r.stdout.strip().split() or ["0"])[0])
    log(f"  {n} records in {time.time() - t0:.1f}s -> {out_jsonl.name}")
    return n


def _records(path: Path):
    """Yield `(key, record)` from one JSONL dump, skipping ignored files."""
    with path.open() as fh:
        header = json.loads(fh.readline())
        if "__dump__" not in header:
            raise SystemExit(f"{path}: not a world dump (no header)")
        for line in fh:
            rec = json.loads(line)
            rel, index = rec["key"]
            if os.path.basename(rel) in IGNORED_FILES:
                continue
            yield (rel, index), rec


def iter_join(a: Path, b: Path):
    """Merge-join two JSONL dumps: yield `(key, rec_a | None, rec_b | None)`."""
    ra, rb = _records(a), _records(b)
    ca = next(ra, None)
    cb = next(rb, None)
    while ca is not None or cb is not None:
        if cb is None or (ca is not None and ca[0] < cb[0]):
            yield ca[0], ca[1], None
            ca = next(ra, None)
        elif ca is None or cb[0] < ca[0]:
            yield cb[0], None, cb[1]
            cb = next(rb, None)
        else:
            yield ca[0], ca[1], cb[1]
            ca = next(ra, None)
            cb = next(rb, None)


def tolerated(path: str) -> bool:
    if any(path.startswith(p) for p in TOLERATED_PREFIXES):
        return True
    return path.endswith(TOLERATED_ANYWHERE)


def compare_records(report: dict, label: str, ea, eb, *, observe=None):
    """Compare one object's flattened values (`None` = absent on that side).

    `label` is `<file>[#cx,cz]` for the paths in the report.
    """
    ea = ea or {}
    eb = eb or {}
    for p in sorted(set(ea) | set(eb)):
        if ("/" not in p or label == "level.dat") and tolerated(f"{label}/{p}"):
            report["tolerated"] += 1
            continue
        va, vb = ea.get(p, "<absent>"), eb.get(p, "<absent>")
        if va != vb and _empty_or_omitted(p, va, vb):
            report["tolerated"] += 1
            continue
        if va != vb and any(f"{label}/{p}".startswith(x) for x in CONFIG_OVERRIDDEN):
            report["tolerated"] += 1
            continue
        if va != vb and ("/" + p in RUNNING_COUNTERS or
                         (p.startswith("data/") and "/" + p[5:] in RUNNING_COUNTERS)):
            report["expected_drift"].append({
                "file": label, "path": p, "vanilla": _short(va), "ours": _short(vb),
                "delta": (vb - va) if isinstance(va, int) and isinstance(vb, int) else None,
            })
            continue
        if va != vb and p == "Entities" and _entity_list_same(va, vb):
            report["tolerated"] += 1
            continue
        if (va != vb and label.replace("\\", "/").startswith(("playerdata/", "players/data/"))
                and "/" + p in ENTITY_RUNTIME_FIELDS):
            report["expected_drift"].append({
                "file": label, "path": p, "vanilla": _short(va), "ours": _short(vb),
                "delta": None,
            })
            continue
        if va != vb and any(f"{label}/{p}".startswith(x) for x in EXPECTED_DRIFT):
            # The world clock advanced by however long our server ran.
            report["expected_drift"].append({
                "file": label, "path": p, "vanilla": _short(va),
                "ours": _short(vb),
                "delta": (vb - va) if isinstance(va, int) and isinstance(vb, int) else None,
            })
            continue
        if va != vb:
            if observe is not None:
                observe(label, p, va, vb)
            report["entries"].append({
                "file": label, "path": p, "vanilla": _short(va), "ours": _short(vb),
            })


def new_report() -> dict:
    return {"files_only_in_vanilla": [], "files_only_in_ours": [],
            "entries": [], "tolerated": 0, "expected_drift": [], "objects": 0}


def _entity_key(e) -> tuple:
    """A stable identity for one saved entity: its type and its integer block
    position. A mob that moved a fraction of a block is the same mob."""
    if not isinstance(e, dict):
        return (str(e),)
    kind = e.get("id", "?")
    pos = e.get("Pos")
    if isinstance(pos, list) and len(pos) == 3:
        def num(v):
            if isinstance(v, list) and len(v) == 2:
                v = v[1]
            try:
                return round(float(v))
            except (TypeError, ValueError):
                return None
        return (kind, num(pos[0]), num(pos[1]), num(pos[2]))
    return (kind,)


def _strip_entity_runtime(e):
    """An entity with its per-tick fields removed, for content comparison."""
    if not isinstance(e, dict):
        return e
    out = {}
    for k, v in e.items():
        if any(k == f.lstrip("/") for f in ENTITY_RUNTIME_FIELDS):
            continue
        out[k] = v
    return out


def _entity_list_same(va, vb) -> bool:
    """Two `Entities` lists holding the same mobs, ignoring runtime fields."""
    if not (isinstance(va, list) and isinstance(vb, list)):
        return False
    ka = sorted(_entity_key(e) for e in va)
    kb = sorted(_entity_key(e) for e in vb)
    if ka != kb:
        return False
    sa = sorted(json.dumps(_strip_entity_runtime(e), sort_keys=True, default=str) for e in va)
    sb = sorted(json.dumps(_strip_entity_runtime(e), sort_keys=True, default=str) for e in vb)
    return sa == sb


def _emptyish(v) -> bool:
    """An empty NBT container, or one whose elements are all empty."""
    if v == "<absent>":
        return False
    if isinstance(v, list):
        return all(_emptyish(x) for x in v)
    if isinstance(v, dict):
        return not v
    return False


def _empty_or_omitted(path: str, va, vb) -> bool:
    """A value that one side omitted because it carries no information.

    One side absent and the other EMPTY is the same chunk. A non-empty value on
    either side is not tolerated — that is a real save bug.
    """
    leaf = path.rsplit("/", 1)[-1]
    if leaf in EMPTY_TOLERANT_KEYS:
        return (va == "<absent>" and _emptyish(vb)) or (vb == "<absent>" and _emptyish(va))
    if leaf in ("Status", "status"):
        return va in TOLERATED_STATUS and vb in TOLERATED_STATUS
    if leaf == TOLERATED_LIGHT_HINT:
        return va == "<absent>" or vb == "<absent>"
    return False


def _short(v, limit=120):
    s = json.dumps(v, default=str) if not isinstance(v, str) else v
    return s if len(s) <= limit else s[:limit] + "…"


def stage_prep(src: str, scratch: Path) -> tuple:
    """Copy the source world twice: the baseline and the one we will save."""
    log(f"[prep] source {src}")
    worlds = ROOT / "run" / "worlds"
    srcp = Path(src) if os.path.isabs(src) else ROOT / src
    if not srcp.is_dir():
        raise SystemExit(f"source world {srcp} missing")
    scratch.mkdir(parents=True, exist_ok=True)
    vanilla = scratch / "vanilla"
    ours_src = scratch / "ours-src"
    for dst in (vanilla, ours_src):
        if dst.exists():
            shutil.rmtree(dst)
        log(f"  copy -> {dst}")
        shutil.copytree(srcp, dst, symlinks=False)
    # `cargo xtask serve --world <name>` stages from run/worlds/<name>, so the
    # copy we hand to our server must live there.
    staged = worlds / "savediff-ours"
    if staged.exists():
        shutil.rmtree(staged)
    shutil.copytree(ours_src, staged, symlinks=False)
    log(f"  staged {staged.relative_to(ROOT)} for `cargo xtask serve --world savediff-ours`")
    return vanilla, staged


def stage_vanilla(staged: Path, port: int = 25580, wait_s: int = 300) -> Path:
    """Have the vanilla oracle LOAD AND SAVE the staged world, and return it.

    This is the baseline that makes the comparison meaningful: the source world
    may be written by an older version (the pregen worlds carry the pre-26.2
    `SpawnX/Y/Z` integers, which our server correctly migrates to the `spawn`
    compound). Comparing our save against THAT would report the migration as a
    bug. Vanilla 26.2 saving the same input first moves both sides onto the
    same format, so only real content differences remain.
    """
    log(f"[vanilla] oracle on {staged.name} (port {port})")
    # Swap the world in BEFORE the first boot. The oracle owns
    # `run/oracle-dedicated/<port>/world`, and that directory survives between
    # runs, so a first start on whatever world the previous run left there both
    # wastes a boot and — when the leftover is an older-format world (the pregen
    # worlds predate `world_gen_settings.dat`) — makes vanilla abort with
    # "Overworld settings missing" before the real world is ever copied in.
    _oracle_stop(port)
    oracle_world = ROOT / "run" / "oracle-dedicated" / str(port) / "world"
    if oracle_world.exists():
        shutil.rmtree(oracle_world)
    oracle_world.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(staged, oracle_world, symlinks=False)
    r = run([str(ROOT / "tools" / "oracle-dedicated.sh"), "start", "--port", str(port)],
            cwd=ROOT, capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit(f"oracle restart failed:\n{r.stdout[-2000:]}\n{r.stderr[-2000:]}")
    try:
        time.sleep(8)  # let the level finish loading before save-all
        log("  /save-all on the oracle")
        _rcon(port + 1, "save-all flush", password="oracle")
        time.sleep(5)
    finally:
        _oracle_stop(port)
    if not oracle_world.is_dir():
        raise SystemExit(f"oracle world {oracle_world} missing after the run")
    return oracle_world


def _oracle_stop(port: int):
    log(f"  oracle stop {port}")
    subprocess.run([str(ROOT / "tools" / "oracle-dedicated.sh"), "stop", "--port", str(port)],
                   cwd=ROOT, capture_output=True, text=True)


def stage_ours(staged: Path, slot: int, wait_s: int = 240) -> Path:
    """Boot our server on the staged copy, `/save-all`, stop, return the world."""
    log(f"[ours] serve slot {slot} on {staged.name}")
    port = 25600 + slot * 10
    rcon = 25700 + slot * 10
    r = run(["cargo", "xtask", "serve",
             str(slot), "--profile", "vanilla", "--world", staged.name,
             "--fresh", "--release"],
            cwd=ROOT, capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit(f"serve failed:\n{r.stdout[-3000:]}\n{r.stderr[-3000:]}")
    log("  " + (r.stdout.strip().splitlines() or ["(no output)"])[-1])

    # Wait for the port, then drive `/save-all` over RCON.
    deadline = time.time() + wait_s
    while time.time() < deadline:
        if _port_open(port):
            break
        time.sleep(1)
    else:
        _stop(slot)
        raise SystemExit(f"server never listened on {port}")
    time.sleep(3)  # let the level finish loading before save-all
    log("  /save-all over rcon")
    import socket
    try:
        _rcon(rcon, "save-all flush")
        time.sleep(4)
    finally:
        _stop(slot)
    # `serve` stages the world into `run/worlds/t<slot>` (`server.properties`'
    # `level-name`), not into the slot's own directory.
    world = ROOT / "run" / "worlds" / f"t{slot}"
    if not world.is_dir():
        raise SystemExit(f"our server's world dir {world} missing after the run")
    return world


def _port_open(port: int, host="127.0.0.1") -> bool:
    import socket
    s = socket.socket()
    s.settimeout(0.5)
    try:
        s.connect((host, port))
        return True
    finally:
        s.close()


def _rcon(port: int, cmd: str, password="smoke") -> str:
    """Minimal RCON client (no dependency): auth, then one command."""
    import socket
    import struct

    def pkt(rid, typ, body):
        payload = struct.pack("<ii", rid, typ) + body.encode() + b"\x00\x00"
        return struct.pack("<i", len(payload)) + payload

    s = socket.create_connection(("127.0.0.1", port), timeout=10)
    try:
        s.sendall(pkt(1, 3, password))
        s.recv(4096)
        s.sendall(pkt(2, 2, cmd))
        data = s.recv(65536)
        return data[12:].split(b"\x00")[0].decode("utf-8", "replace")
    finally:
        s.close()


def _stop(slot: int):
    log(f"  stop slot {slot}")
    subprocess.run(["cargo", "xtask", "stop", str(slot), "--kill"],
                   cwd=ROOT, capture_output=True, text=True)


def _label(rel: str, rec) -> str:
    if rec and rec.get("pos"):
        return f"{rel}#{rec['pos'][0]},{rec['pos'][1]}"
    return rel


def compare_worlds(vanilla_jsonl: Path, ours_jsonl: Path, out: Path, *, observe=None) -> dict:
    """Stream-join two world dumps and classify every difference."""
    report = new_report()
    for key, ra, rb in iter_join(vanilla_jsonl, ours_jsonl):
        rel = key[0]
        if ra is None or rb is None:
            rec = ra or rb
            label = _label(rel, rec)
            if ra is None:
                report["files_only_in_ours"].append(label)
            else:
                report["files_only_in_vanilla"].append(label)
            compare_records(report, label, (ra or {}).get("values"), (rb or {}).get("values"))
            report["objects"] += 1
            continue
        if ra.get("error") or rb.get("error"):
            report["entries"].append({
                "file": _label(rel, ra), "path": "__error__",
                "vanilla": _short(ra.get("error")), "ours": _short(rb.get("error")),
            })
            continue
        report["objects"] += 1
        compare_records(report, _label(rel, ra), ra["values"], rb["values"], observe=observe)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(report, indent=1))
    return report


def stage_diff(vanilla_jsonl: Path, ours_jsonl: Path, out: Path) -> int:
    log("[diff]")
    report = compare_worlds(vanilla_jsonl, ours_jsonl, out)
    real = len(report["entries"])
    log(f"  objects compared:      {report['objects']}")
    log(f"  objects only in vanilla: {len(report['files_only_in_vanilla'])}")
    log(f"  objects only in ours:    {len(report['files_only_in_ours'])}")
    log(f"  tolerated values:      {report['tolerated']}")
    for d in report["expected_drift"]:
        log(f"  expected drift:        {d['file']}:{d['path']} +{d['delta']} ticks "
            f"({d['vanilla']} -> {d['ours']}) — our server ran that long")
    log(f"  DIVERGENT values:      {real}")
    for e in report["entries"][:40]:
        log(f"    {e['file']}:{e['path']}")
        log(f"      vanilla: {e['vanilla']}")
        log(f"      ours:    {e['ours']}")
    if real > 40:
        log(f"    … {real - 40} more in {out}")
    return 1 if real else 0


def main() -> int:
    if "--smp-gate" in sys.argv:
        # Delegate to the live SMP round-trip gate (separate CLI, own args).
        import importlib.util
        rest = [a for a in sys.argv[1:] if a != "--smp-gate"]
        spec = importlib.util.spec_from_file_location(
            "beichen_smp_gate", HERE / "save_diff" / "smp_gate.py")
        gate = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(gate)
        return gate.main(rest)
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--source", default="run/worlds/oracle-copy",
                    help="vanilla-written world to round-trip (relative to the repo)")
    ap.add_argument("--slot", type=int, default=6, help="worker slot for our server")
    ap.add_argument("--scratch", default="/tmp/beichen-savediff")
    ap.add_argument("--json", default=None, help="report path")
    ap.add_argument("--keep", action="store_true", help="keep the world copies and dumps")
    ap.add_argument("--oracle-port", type=int, default=25580,
                    help="dedicated oracle game port for the vanilla baseline")
    ap.add_argument("--no-oracle-baseline", action="store_true",
                    help="compare against the raw source instead of a vanilla re-save "
                         "(only for a source already written by 26.2)")
    args = ap.parse_args()

    scratch = Path(args.scratch)
    report_path = Path(args.json) if args.json else scratch / "report.json"

    vanilla_world, staged = stage_prep(args.source, scratch)
    # The BASELINE is the oracle's own save of the same input, not the raw
    # source: vanilla migrates the format (datafixers), we must match THAT.
    if not args.no_oracle_baseline:
        vanilla_world = stage_vanilla(staged, args.oracle_port)
    # Key the dumps by SOURCE: a scratch dir shared between two source worlds
    # would otherwise diff one world's vanilla dump against another's ours dump
    # (that produced 10k phantom rows before this was keyed).
    tag = Path(args.source).name
    vanilla_jsonl = scratch / f"{tag}-vanilla.jsonl"
    ours_jsonl = scratch / f"{tag}-ours.jsonl"
    if not vanilla_jsonl.is_file():
        dump_world(vanilla_world, vanilla_jsonl)

    ours_world = stage_ours(staged, args.slot)
    dump_world(ours_world, ours_jsonl)

    rc = stage_diff(vanilla_jsonl, ours_jsonl, report_path)
    log(f"report: {report_path}")
    if not args.keep:
        # The copies are ~23 MB each; keep the dumps + report, drop the worlds.
        for d in (vanilla_world, staged):
            shutil.rmtree(d, ignore_errors=True)
    return rc


if __name__ == "__main__":
    sys.exit(main())
