#!/usr/bin/env python3
"""End-to-end Blood 0.0.28 PGO + LTO build pipeline for XBeichen.

Steps:
  1. Build an instrumented release binary with `--pgo generate=<prof_dir>`.
  2. Run a deterministic representative workload (boot + stream20 + mobs500)
     using `tools/perf_v2_bench.py`, shutting down cleanly via RCON `stop`
     so LLVM flushes `.profraw` files.
  3. Merge `.profraw` files into `merged.profdata` via `llvm-profdata`.
  4. Rebuild the final optimized binary with `--pgo use=<merged.profdata>`.

Example:
  python3 tools/build_pgo.py --out /tmp/xb_pgo/xbeichen_pgo --lto full --opt 3
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import re
import shutil
import subprocess
import sys
import time
from typing import Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(SCRIPT_DIR)
DEFAULT_VANILLA_DATA = os.environ.get("XBEICHEN_VANILLA_DATA") or (
    os.path.join(REPO_ROOT, "vanilla-data")
    if os.path.isdir(os.path.join(REPO_ROOT, "vanilla-data"))
    else os.path.abspath(os.path.join(REPO_ROOT, "..", "beichen", "beichenmc", "vanilla-data"))
)
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)


def find_llvm_profdata(explicit: Optional[str] = None) -> str:
    if explicit:
        found = shutil.which(explicit) or (explicit if os.path.isfile(explicit) else None)
        if not found:
            raise RuntimeError(f"Requested llvm-profdata not found: {explicit}")
        return found

    cc = os.environ.get("BLOOD_CC", "")
    m = re.search(r"(\d+)$", cc)
    candidates: list[str] = []
    if m:
        candidates.append(f"llvm-profdata-{m.group(1)}")
    candidates.extend(
        [
            "llvm-profdata",
            "llvm-profdata-19",
            "llvm-profdata-20",
            "llvm-profdata-21",
            "llvm-profdata-18",
        ]
    )
    for name in candidates:
        found = shutil.which(name)
        if found:
            return found
    raise RuntimeError(f"Could not locate llvm-profdata (tried: {', '.join(candidates)})")


def run_step(cmd: list[str], *, cwd: str, env: Optional[dict[str, str]] = None, label: str) -> float:
    print(f"[pgo] {label}: {' '.join(cmd)}", flush=True)
    t0 = time.monotonic()
    res = subprocess.run(cmd, cwd=cwd, env=env, check=False)
    elapsed = time.monotonic() - t0
    if res.returncode != 0:
        raise RuntimeError(f"{label} failed with exit code {res.returncode} ({elapsed:.1f}s)")
    print(f"[pgo] {label}: ok ({elapsed:.1f}s)", flush=True)
    return elapsed


def file_size_mib(path: str) -> float:
    return os.path.getsize(path) / (1024.0 * 1024.0)


def collect_profraws(prof_dir: str) -> list[str]:
    files = sorted(glob.glob(os.path.join(prof_dir, "**", "*.profraw"), recursive=True))
    return [f for f in files if os.path.isfile(f) and os.path.getsize(f) > 0]


def run_training_workload(
    inst_bin: str,
    prof_dir: str,
    *,
    vanilla_data: str,
    seed: int,
    vd: int,
    threads: int,
    port_base: int,
    mobs_duration: float,
    stream_players: int,
    stream_borders: int,
) -> dict[str, object]:
    import perf_v2_bench as bench

    # Wrap instrumented binary so LLVM writes unique .profraw per process/exit.
    wrapper_path = os.path.join(prof_dir, "run_inst.sh")
    pattern = os.path.join(prof_dir, "xb_%m_%p.profraw")
    with open(wrapper_path, "w", encoding="utf-8") as fh:
        fh.write("#!/usr/bin/env bash\n")
        fh.write(f'export LLVM_PROFILE_FILE="{pattern}"\n')
        fh.write(f'exec "{os.path.abspath(inst_bin)}" "$@"\n')
    os.chmod(wrapper_path, 0o755)

    t0 = time.monotonic()
    results: dict[str, object] = {}

    boot_args = bench.parse_args(
        [
            "--bin",
            wrapper_path,
            "--suite",
            "boot",
            "--vanilla-data",
            vanilla_data,
            "--seed",
            str(seed),
            "--vd",
            str(vd),
            "--threads",
            str(threads),
            "--trials",
            "1",
            "--port-base",
            str(port_base),
        ]
    )
    print("[pgo] train: boot (4c, 1 trial)", flush=True)
    results["boot"] = bench.run_suite_boot(boot_args, port_base)

    s20_args = bench.parse_args(
        [
            "--bin",
            wrapper_path,
            "--suite",
            "stream20",
            "--vanilla-data",
            vanilla_data,
            "--seed",
            str(seed),
            "--vd",
            str(vd),
            "--threads",
            str(threads),
            "--players",
            str(stream_players),
            "--borders",
            str(stream_borders),
            "--port-base",
            str(port_base + 20),
        ]
    )
    print(f"[pgo] train: stream20 (p={stream_players}, vd={vd}, borders={stream_borders})", flush=True)
    results["stream20"] = bench.run_suite_stream20(s20_args, port_base + 20)

    m500_args = bench.parse_args(
        [
            "--bin",
            wrapper_path,
            "--suite",
            "mobs500",
            "--vanilla-data",
            vanilla_data,
            "--seed",
            str(seed),
            "--vd",
            str(vd),
            "--threads",
            str(threads),
            "--mobs-duration",
            str(mobs_duration),
            "--port-base",
            str(port_base + 40),
        ]
    )
    print(f"[pgo] train: mobs500 (n=500, duration={mobs_duration}s)", flush=True)
    results["mobs500"] = bench.run_suite_mobs500(m500_args, port_base + 40)

    results["train_wall_s"] = round(time.monotonic() - t0, 2)
    return results


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="Build XBeichen with Blood 0.0.28 PGO + LTO")
    ap.add_argument("--entry", default="xbeichen.main")
    ap.add_argument("--out", default="/tmp/xb_pgo_build/xbeichen_pgo")
    ap.add_argument("--work-dir", default="/tmp/xb_pgo_work")
    ap.add_argument("--opt", default="3", choices=["0", "1", "2", "3", "s", "z"])
    ap.add_argument("--lto", default="full", choices=["off", "thin", "full"])
    ap.add_argument("--no-export-rt", action="store_true", help="Omit --export-rt (disables Tier-B .so plugin loading)")
    ap.add_argument("--vanilla-data", default=DEFAULT_VANILLA_DATA)
    ap.add_argument("--seed", type=int, default=424242)
    ap.add_argument("--vd", type=int, default=6)
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--port-base", type=int, default=31600)
    ap.add_argument("--stream-players", type=int, default=20)
    ap.add_argument("--stream-borders", type=int, default=6)
    ap.add_argument("--mobs-duration", type=float, default=5.0)
    ap.add_argument("--llvm-profdata", default=None)
    ap.add_argument("--profdata-out", default=None, help="Override path for merged.profdata")
    ap.add_argument("--skip-train", action="store_true", help="Reuse existing merged.profdata")
    ap.add_argument("--keep-work", action="store_true", help="Keep instrumented binary and .profraw dir")
    ap.add_argument("--report-json", default=None)
    ap.add_argument("--self-test", action="store_true")
    return ap.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        lp = find_llvm_profdata(args.llvm_profdata)
        print(f"self-test ok: llvm-profdata={lp}")
        return 0

    os.environ.setdefault("BLOOD_JOBS", "4")
    os.environ.setdefault("BLOOD_CACHE_MAX_GB", "40")
    profdata_tool = find_llvm_profdata(args.llvm_profdata)
    work_dir = os.path.abspath(args.work_dir)
    prof_dir = os.path.join(work_dir, "profraw")
    inst_bin = os.path.join(work_dir, "xbeichen_pgo_inst")
    merged_profdata = os.path.abspath(args.profdata_out or os.path.join(work_dir, "merged.profdata"))
    out_bin = os.path.abspath(args.out)

    os.makedirs(work_dir, exist_ok=True)
    os.makedirs(os.path.dirname(out_bin), exist_ok=True)
    os.makedirs(os.path.dirname(merged_profdata), exist_ok=True)

    report: dict[str, object] = {
        "entry": args.entry,
        "out": out_bin,
        "opt": args.opt,
        "lto": args.lto,
        "llvm_profdata": profdata_tool,
        "merged_profdata": merged_profdata,
    }

    try:
        if not args.skip_train:
            if os.path.isdir(prof_dir):
                shutil.rmtree(prof_dir)
            os.makedirs(prof_dir, exist_ok=True)

            gen_cmd = [
                "blood",
                "build",
                args.entry,
                "-o",
                inst_bin,
                "--release",
                "--opt",
                args.opt,
                "--lto",
                args.lto,
                "--pgo",
                f"generate={prof_dir}",
            ]
            if not args.no_export_rt:
                gen_cmd.append("--export-rt")
            gen_s = run_step(
                gen_cmd,
                cwd=REPO_ROOT,
                label="build instrumented",
            )
            report["build_inst_s"] = round(gen_s, 2)
            report["inst_size_mib"] = round(file_size_mib(inst_bin), 2)

            train_res = run_training_workload(
                inst_bin,
                prof_dir,
                vanilla_data=args.vanilla_data,
                seed=args.seed,
                vd=args.vd,
                threads=args.threads,
                port_base=args.port_base,
                mobs_duration=args.mobs_duration,
                stream_players=args.stream_players,
                stream_borders=args.stream_borders,
            )
            report["train"] = train_res

            profraws = collect_profraws(prof_dir)
            if not profraws:
                raise RuntimeError(f"No non-empty .profraw files produced under {prof_dir}")
            total_raw_bytes = sum(os.path.getsize(p) for p in profraws)
            report["profraw_count"] = len(profraws)
            report["profraw_mib"] = round(total_raw_bytes / (1024.0 * 1024.0), 2)
            print(
                f"[pgo] collected {len(profraws)} .profraw file(s) ({report['profraw_mib']} MiB)",
                flush=True,
            )

            merge_s = run_step(
                [profdata_tool, "merge", "-sparse", "-o", merged_profdata] + profraws,
                cwd=REPO_ROOT,
                label="merge profdata",
            )
            report["merge_s"] = round(merge_s, 2)

        if not os.path.isfile(merged_profdata) or os.path.getsize(merged_profdata) == 0:
            raise RuntimeError(f"Merged profdata missing or empty: {merged_profdata}")
        report["profdata_mib"] = round(file_size_mib(merged_profdata), 2)

        use_cmd = [
            "blood",
            "build",
            args.entry,
            "-o",
            out_bin,
            "--release",
            "--opt",
            args.opt,
            "--lto",
            args.lto,
            "--pgo",
            f"use={merged_profdata}",
        ]
        if not args.no_export_rt:
            use_cmd.append("--export-rt")
        use_s = run_step(
            use_cmd,
            cwd=REPO_ROOT,
            label="build pgo-use",
        )
        report["build_use_s"] = round(use_s, 2)
        report["out_size_mib"] = round(file_size_mib(out_bin), 2)

        if args.report_json:
            os.makedirs(os.path.dirname(os.path.abspath(args.report_json)), exist_ok=True)
            with open(args.report_json, "w", encoding="utf-8") as fh:
                json.dump(report, fh, indent=2)

        print(
            f"[pgo] done: {out_bin} ({report['out_size_mib']} MiB, profdata={report['profdata_mib']} MiB)",
            flush=True,
        )
        return 0
    finally:
        if not args.keep_work and not args.skip_train:
            if os.path.isfile(inst_bin):
                os.remove(inst_bin)
            if os.path.isdir(prof_dir):
                shutil.rmtree(prof_dir)


if __name__ == "__main__":
    raise SystemExit(main())
