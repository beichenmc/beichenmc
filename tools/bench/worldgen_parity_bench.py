#!/usr/bin/env python3
"""Permanent saved-world differential parity & single-clock scaling benchmark harness
for BeichenMC worldgen (`beichen-pregen`).

Subcommands:
  snapshot --bin <pregen> --ref-dir <dir> [--threads 8] [--overwrite]
      Generate the 3-seed (5,328 region+entity chunk) immutable reference worlds.
      Refuses to overwrite an existing non-empty `--ref-dir` unless `--overwrite`.

  verify   --bin <pregen> --ref-dir <dir> [--threads 8] [--work-dir /tmp]
           [--single-1t] [--keep]
      Regenerate all 3 seeds (plus 1t vs Nt determinism across all 3 seeds by default,
      or seed 42 only with `--single-1t`), verify 100.000% byte-for-byte decompressed
      NBT payload equality across every `region/*.mca` and `entities/*.mca` chunk,
      and verify `beichen_worldgen.json` (profile, salted, public_seed).

  bench    --candidate <pregen> [--baseline <pregen>] [--threads 4,8,16]
           [--rounds 3] [--profiles vanilla,turbo] [--seed 20260930] [--radius 256]
           [--work-dir /tmp]
      Run counterbalanced (Latin-square rotated) single-clock (`time.perf_counter()`)
      rounds, log host load average per round, and report mean + median wall throughput
      and per-stage breakdown from the same timed invocations.

Safety: `verify` and `bench` ALWAYS allocate an exclusively owned temporary
subdirectory inside `--work-dir` via `tempfile.mkdtemp` and delete ONLY that
subdirectory on cleanup — pre-existing contents of `--work-dir` are never touched.
"""

import argparse
import gzip
import json
import os
import re
import shutil
import statistics
import struct
import subprocess
import sys
import tempfile
import time
import zlib
from pathlib import Path

PARITY_SEEDS = [
    ("20260930", 20260930, 256),
    ("neg", -123456789012345, 192),
    ("42", 42, 192),
]

STAGE_RE = re.compile(r"status\s+(\w+):\s+([0-9.]+)s")
CELL_RE = re.compile(
    r"cell 0:\s+(\d+) gen chunks in ([0-9.]+)s \(([0-9.]+) chunks/s\), light ([0-9.]+)s, save ([0-9.]+)s"
)
TOTAL_RE = re.compile(r"(\d+) distinct gen chunks.*in ([0-9.]+)s = ([0-9.]+) chunks/s")


def host_load_str() -> str:
    if hasattr(os, "getloadavg"):
        l1, l5, _ = os.getloadavg()
        return f"load={l1:.2f}/{l5:.2f}"
    return "load=n/a"


def make_owned_run_dir(work_root: Path, prefix: str) -> Path:
    work_root.mkdir(parents=True, exist_ok=True)
    return Path(tempfile.mkdtemp(prefix=prefix, dir=str(work_root)))


def read_mca_chunks(path: Path) -> dict[tuple[int, int], bytes]:
    data = path.read_bytes()
    out: dict[tuple[int, int], bytes] = {}
    if len(data) < 8192:
        return out
    for idx in range(1024):
        loc = struct.unpack(">I", data[idx * 4 : idx * 4 + 4])[0]
        if loc == 0:
            continue
        sec_off = (loc >> 8) * 4096
        length = struct.unpack(">I", data[sec_off : sec_off + 4])[0]
        comp = data[sec_off + 4]
        raw = data[sec_off + 5 : sec_off + 4 + length]
        if comp == 2:
            raw = zlib.decompress(raw)
        elif comp == 1:
            raw = gzip.decompress(raw)
        elif comp != 3:
            raise ValueError(f"unsupported compression {comp} in {path}")
        out[(idx & 31, idx >> 5)] = raw
    return out


def compare_worlds(ref_root: Path, new_root: Path, label: str) -> tuple[int, list[tuple[str, int, int]]]:
    total = 0
    diffs: list[tuple[str, int, int]] = []
    for sub in ("region", "entities"):
        rdir = ref_root / "dimensions/minecraft/overworld" / sub
        ndir = new_root / "dimensions/minecraft/overworld" / sub
        rfiles = sorted(f.name for f in rdir.glob("*.mca")) if rdir.is_dir() else []
        nfiles = sorted(f.name for f in ndir.glob("*.mca")) if ndir.is_dir() else []
        if rfiles != nfiles:
            raise AssertionError(f"{label}/{sub}: file list mismatch: ref={rfiles} vs new={nfiles}")
        for fname in rfiles:
            rc = read_mca_chunks(rdir / fname)
            nc = read_mca_chunks(ndir / fname)
            if set(rc.keys()) != set(nc.keys()):
                raise AssertionError(
                    f"{label}/{sub}/{fname}: chunk set mismatch: "
                    f"missing={set(rc) - set(nc)} extra={set(nc) - set(rc)}"
                )
            parts = fname.split(".")
            rx, rz = int(parts[1]), int(parts[2])
            for (lx, lz), rb in rc.items():
                total += 1
                if rb != nc[(lx, lz)]:
                    diffs.append((sub, rx * 32 + lx, rz * 32 + lz))
    return total, diffs


def run_pregen(
    bin_path: str,
    seed: int,
    radius: int,
    threads: int,
    out_dir: Path,
    profile: str | None = None,
    salt: str | None = None,
    overwrite: bool = False,
) -> tuple[float, dict]:
    if out_dir.exists():
        if not overwrite:
            raise FileExistsError(
                f"refusing to overwrite existing output directory {out_dir} without overwrite=True"
            )
        shutil.rmtree(out_dir)
    cmd = [
        bin_path,
        "--seed", str(seed),
        "--cells", "1",
        "--pregen-radius", str(radius),
        "--threads", str(threads),
        "--out", str(out_dir),
    ]
    if profile is not None:
        cmd.extend(["--profile", profile])
    if salt is not None:
        cmd.extend(["--salt", salt])
    if overwrite and profile is not None:
        cmd.append("--overwrite")
    t0 = time.perf_counter()
    proc = subprocess.run(cmd, capture_output=True, text=True)
    wall_s = time.perf_counter() - t0
    if proc.returncode != 0:
        sys.stderr.write(proc.stdout)
        sys.stderr.write(proc.stderr)
        raise RuntimeError(f"command failed ({proc.returncode}): {' '.join(cmd)}")

    combined = proc.stdout + "\n" + proc.stderr
    stages = {m.group(1): float(m.group(2)) for m in STAGE_RE.finditer(combined)}
    info: dict = {"wall_s": wall_s, "stages": stages}
    if m := CELL_RE.search(combined):
        info["chunks"] = int(m.group(1))
        info["gen_s"] = float(m.group(2))
        info["light_s"] = float(m.group(4))
        info["save_s"] = float(m.group(5))
    if m := TOTAL_RE.search(combined):
        info["chunks"] = int(m.group(1))
        info["export_s"] = float(m.group(2))
    return wall_s, info


def cmd_snapshot(args: argparse.Namespace) -> None:
    ref_dir = Path(args.ref_dir)
    if ref_dir.exists() and any(ref_dir.iterdir()) and not args.overwrite:
        sys.stderr.write(
            f"error: reference directory {ref_dir} already exists and is non-empty; "
            f"pass --overwrite to replace existing snapshots\n"
        )
        sys.exit(2)
    ref_dir.mkdir(parents=True, exist_ok=True)
    for slug, seed, radius in PARITY_SEEDS:
        out = ref_dir / slug
        wall, info = run_pregen(
            args.bin,
            seed,
            radius,
            args.threads,
            out,
            profile="vanilla",
            overwrite=args.overwrite,
        )
        print(f"snapshot {slug} (seed={seed}, r={radius}): {info.get('chunks', '?')} chunks in {wall:.3f}s -> {out}")


def cmd_verify(args: argparse.Namespace) -> None:
    ref_dir = Path(args.ref_dir)
    run_dir = make_owned_run_dir(Path(args.work_dir), "beichen-wg-verify-")
    grand_total = 0
    all_ok = True
    try:
        for slug, seed, radius in PARITY_SEEDS:
            out = run_dir / f"{slug}-{args.threads}t"
            wall, _ = run_pregen(
                args.bin, seed, radius, args.threads, out, profile="vanilla", overwrite=True
            )
            total, diffs = compare_worlds(ref_dir / slug, out, f"{slug}-{args.threads}t")
            grand_total += total
            id_path = out / "beichen_worldgen.json"
            if not id_path.is_file():
                raise AssertionError(f"missing {id_path}")
            ident = json.loads(id_path.read_text())
            if (
                ident.get("profile") != "vanilla"
                or ident.get("salted") is not False
                or ident.get("public_seed") != seed
            ):
                raise AssertionError(f"unexpected identity in {id_path}: {ident}")
            status = "PASS" if not diffs else f"FAIL ({len(diffs)} diffs: {diffs[:5]})"
            print(f"verify {slug:<8} ({args.threads}t, {wall:.2f}s): {total} chunks -> {status}")
            if diffs:
                all_ok = False
        # Verify 1t vs Nt thread-count determinism across all 3 seeds (or seed 42 only with --single-1t).
        det_seeds = [PARITY_SEEDS[-1]] if args.single_1t else PARITY_SEEDS
        for slug, seed, radius in det_seeds:
            out_1t = run_dir / f"{slug}-1t"
            wall_1t, _ = run_pregen(args.bin, seed, radius, 1, out_1t, profile="vanilla", overwrite=True)
            t_det, d_det = compare_worlds(
                out_1t, run_dir / f"{slug}-{args.threads}t", f"1t-vs-{args.threads}t-{slug}"
            )
            print(
                f"verify 1t-vs-{args.threads}t ({slug:<8}, 1t={wall_1t:.2f}s): {t_det} chunks -> "
                f"{'PASS' if not d_det else f'FAIL ({len(d_det)})'}"
            )
            if d_det:
                all_ok = False
    finally:
        if not args.keep:
            shutil.rmtree(run_dir, ignore_errors=True)
        else:
            print(f"kept verification outputs in {run_dir}")
    if not all_ok:
        sys.exit(1)
    print(f"PARITY VERIFIED: {grand_total}/{grand_total} saved region+entity chunks byte-identical (0 diffs).")


def cmd_bench(args: argparse.Namespace) -> None:
    thread_list = [int(t) for t in args.threads.split(",") if t.strip()]
    profiles = [p.strip() for p in args.profiles.split(",") if p.strip()]
    run_dir = make_owned_run_dir(Path(args.work_dir), "beichen-wg-bench-")

    variants: list[tuple[str, str, str | None]] = []
    if args.baseline:
        variants.append(("baseline", args.baseline, None))
    for p in profiles:
        variants.append((f"candidate:{p}", args.candidate, p))

    k = len(variants)
    try:
        for threads in thread_list:
            samples: dict[str, list[dict]] = {name: [] for name, _, _ in variants}
            for r in range(args.rounds):
                # Counterbalance execution order across rounds (Latin-square rotation).
                shift = r % k if k > 0 else 0
                ordered = variants[shift:] + variants[:shift]
                load_pre = host_load_str()
                round_out: dict[str, str] = {}
                order_names = [name for name, _, _ in ordered]
                for name, bin_path, prof in ordered:
                    out = run_dir / f"bench-{name.replace(':', '_')}-{threads}t-r{r + 1}"
                    wall, info = run_pregen(
                        bin_path,
                        args.seed,
                        args.radius,
                        threads,
                        out,
                        profile=prof,
                        overwrite=True,
                    )
                    shutil.rmtree(out, ignore_errors=True)
                    samples[name].append(info)
                    ch = info.get("chunks", 2209)
                    round_out[name] = f"{name}={wall:.3f}s ({ch / wall:.1f} ch/s)"
                parts = [round_out[name] for name, _, _ in variants]
                print(
                    f"[{threads:2d}t R{r + 1} order={','.join(order_names)} {load_pre}] "
                    + " | ".join(parts),
                    flush=True,
                )
            print(
                f"=== {threads}t SUMMARY (mean/median over {args.rounds} counterbalanced rounds, "
                f"single perf_counter clock, {host_load_str()}) ==="
            )
            base_mean = statistics.mean(x["wall_s"] for x in samples[variants[0][0]])
            for name, _, _ in variants:
                rows = samples[name]
                walls = [x["wall_s"] for x in rows]
                mean_w = statistics.mean(walls)
                med_w = statistics.median(walls)
                ch = rows[0].get("chunks", 2209)
                gen_m = statistics.mean(x.get("gen_s", 0.0) for x in rows)
                light_m = statistics.mean(x.get("light_s", 0.0) for x in rows)
                save_m = statistics.mean(x.get("save_s", 0.0) for x in rows)
                stage_keys = ("noise", "surface", "biomes", "carvers", "structure_starts", "features")
                st_str = " ".join(
                    f"{key}={statistics.mean(x['stages'].get(key, 0.0) for x in rows):.2f}s"
                    for key in stage_keys
                )
                speedup = base_mean / mean_w if mean_w > 0 else 0.0
                print(
                    f"  {name:<18}: mean={mean_w:.3f}s ({ch / mean_w:5.1f} ch/s, {speedup:.2f}x) "
                    f"med={med_w:.3f}s ({ch / med_w:5.1f} ch/s) "
                    f"[gen={gen_m:.2f}s light={light_m:.2f}s save={save_m:.2f}s] | {st_str}",
                    flush=True,
                )
    finally:
        shutil.rmtree(run_dir, ignore_errors=True)


def main() -> None:
    ap = argparse.ArgumentParser(description="BeichenMC worldgen differential parity & scaling harness")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_snap = sub.add_parser("snapshot")
    p_snap.add_argument("--bin", required=True)
    p_snap.add_argument("--ref-dir", required=True)
    p_snap.add_argument("--threads", type=int, default=8)
    p_snap.add_argument("--overwrite", action="store_true", help="Allow replacing existing snapshots")
    p_snap.set_defaults(func=cmd_snapshot)

    p_ver = sub.add_parser("verify")
    p_ver.add_argument("--bin", required=True)
    p_ver.add_argument("--ref-dir", required=True)
    p_ver.add_argument("--threads", type=int, default=8)
    p_ver.add_argument("--work-dir", default=tempfile.gettempdir())
    p_ver.add_argument("--single-1t", action="store_true", help="Run 1t-vs-Nt determinism on seed 42 only")
    p_ver.add_argument("--keep", action="store_true")
    p_ver.set_defaults(func=cmd_verify)

    p_bench = sub.add_parser("bench")
    p_bench.add_argument("--candidate", required=True)
    p_bench.add_argument("--baseline")
    p_bench.add_argument("--threads", default="4,8,16")
    p_bench.add_argument("--rounds", type=int, default=3)
    p_bench.add_argument("--profiles", default="vanilla,turbo")
    p_bench.add_argument("--seed", type=int, default=20260930)
    p_bench.add_argument("--radius", type=int, default=256)
    p_bench.add_argument("--work-dir", default=tempfile.gettempdir())
    p_bench.set_defaults(func=cmd_bench)

    args = ap.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
