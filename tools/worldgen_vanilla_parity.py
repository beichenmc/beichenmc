#!/usr/bin/env python3
"""Vanilla 26.4.1 Anvil parity checker & counterbalanced throughput shootout harness
for XBeichen `xb_pregen` (Blood) vs BeichenMC `beichen-pregen` (Rust).

Stdlib-only Python 3. Always allocates owned temp dirs via `tempfile.mkdtemp`
and cleans them up on exit.

Usage:
  python3 tools/worldgen_vanilla_parity.py \
      --blood-bin /path/to/xb_pregen \
      [--rust-bin /path/to/beichen-pregen] \
      [--vanilla-data ../beichen/beichenmc/vanilla-data] \
      [--radius 96] [--bench-radius 192] [--threads 1,4,8] [--rounds 2] \
      [--skip-parity] [--skip-bench]
"""

from __future__ import annotations

import argparse
import collections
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
from typing import Any

_REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
DEFAULT_RUST_BIN = os.environ.get("BEICHEN_PREGEN_BIN") or shutil.which("beichen-pregen") or ""
DEFAULT_VANILLA_DATA = os.environ.get("XBEICHEN_VANILLA_DATA") or (
    os.path.join(_REPO_ROOT, "vanilla-data")
    if os.path.isdir(os.path.join(_REPO_ROOT, "vanilla-data"))
    else os.path.abspath(os.path.join(_REPO_ROOT, "..", "beichen", "beichenmc", "vanilla-data"))
)

PARITY_SEEDS = [20260930, -123456789012345, 42]

STAGE_RE = re.compile(r"status\s+(\w+):\s+([0-9.]+)s")
CELL_RE = re.compile(
    r"cell 0:\s+(\d+) gen chunks in ([0-9.]+)s \(([0-9.]+) chunks/s\), light ([0-9.]+)s, save ([0-9.]+)s"
)
TOTAL_RE = re.compile(r"(\d+) distinct gen chunks.*in ([0-9.]+)s = ([0-9.]+) chunks/s")

# ---------------------------------------------------------------------------
# Pure-Python NBT decoder (supports full MC 26.4.1 Anvil chunk payloads)
# ---------------------------------------------------------------------------

class _NbtReader:
    __slots__ = ("buf", "pos")

    def __init__(self, buf: bytes) -> None:
        self.buf = buf
        self.pos = 0

    def read_u8(self) -> int:
        v = self.buf[self.pos]
        self.pos += 1
        return v

    def read_i8(self) -> int:
        v = struct.unpack_from(">b", self.buf, self.pos)[0]
        self.pos += 1
        return v

    def read_i16(self) -> int:
        v = struct.unpack_from(">h", self.buf, self.pos)[0]
        self.pos += 2
        return v

    def read_u16(self) -> int:
        v = struct.unpack_from(">H", self.buf, self.pos)[0]
        self.pos += 2
        return v

    def read_i32(self) -> int:
        v = struct.unpack_from(">i", self.buf, self.pos)[0]
        self.pos += 4
        return v

    def read_i64(self) -> int:
        v = struct.unpack_from(">q", self.buf, self.pos)[0]
        self.pos += 8
        return v

    def read_f32(self) -> float:
        v = struct.unpack_from(">f", self.buf, self.pos)[0]
        self.pos += 4
        return v

    def read_f64(self) -> float:
        v = struct.unpack_from(">d", self.buf, self.pos)[0]
        self.pos += 8
        return v

    def read_str(self) -> str:
        n = self.read_u16()
        raw = self.buf[self.pos : self.pos + n]
        self.pos += n
        return raw.decode("utf-8", errors="replace")

    def read_payload(self, tag: int) -> Any:
        if tag == 1:
            return self.read_i8()
        if tag == 2:
            return self.read_i16()
        if tag == 3:
            return self.read_i32()
        if tag == 4:
            return self.read_i64()
        if tag == 5:
            return self.read_f32()
        if tag == 6:
            return self.read_f64()
        if tag == 7:
            n = self.read_i32()
            out = self.buf[self.pos : self.pos + n]
            self.pos += n
            return out
        if tag == 8:
            return self.read_str()
        if tag == 9:
            elem = self.read_u8()
            n = self.read_i32()
            if n <= 0:
                return []
            return [self.read_payload(elem) for _ in range(n)]
        if tag == 10:
            obj: dict[str, Any] = {}
            while True:
                t = self.read_u8()
                if t == 0:
                    return obj
                k = self.read_str()
                obj[k] = self.read_payload(t)
        if tag == 11:
            n = self.read_i32()
            arr = list(struct.unpack_from(f">{n}i", self.buf, self.pos))
            self.pos += n * 4
            return arr
        if tag == 12:
            n = self.read_i32()
            arr = list(struct.unpack_from(f">{n}q", self.buf, self.pos))
            self.pos += n * 8
            return arr
        raise ValueError(f"unknown NBT tag {tag} at offset {self.pos - 1}")


def decode_nbt_root(raw: bytes) -> dict[str, Any]:
    r = _NbtReader(raw)
    t = r.read_u8()
    if t != 10:
        raise ValueError(f"expected TAG_Compound root, got {t}")
    _name = r.read_str()
    return r.read_payload(10)


# ---------------------------------------------------------------------------
# Anvil .mca reader + packed heightmap / palette decoders
# ---------------------------------------------------------------------------

def read_mca_raw_chunks(mca_path: Path) -> dict[tuple[int, int], bytes]:
    data = mca_path.read_bytes()
    out: dict[tuple[int, int], bytes] = {}
    if len(data) < 8192:
        return out
    for idx in range(1024):
        loc = struct.unpack_from(">I", data, idx * 4)[0]
        if loc == 0:
            continue
        sec_off = (loc >> 8) * 4096
        length = struct.unpack_from(">I", data, sec_off)[0]
        comp = data[sec_off + 4]
        raw = data[sec_off + 5 : sec_off + 4 + length]
        if comp == 2:
            raw = zlib.decompress(raw)
        elif comp == 1:
            raw = gzip.decompress(raw)
        elif comp != 3:
            raise ValueError(f"unsupported compression {comp} in {mca_path}")
        out[(idx & 31, idx >> 5)] = raw
    return out


def read_world_raw_chunks(world_dir: Path, dim_rel: str = "dimensions/minecraft/overworld/region") -> dict[tuple[int, int], bytes]:
    rdir = world_dir / dim_rel
    if not rdir.is_dir():
        return {}
    out: dict[tuple[int, int], bytes] = {}
    for p in sorted(rdir.glob("r.*.*.mca")):
        parts = p.name.split(".")
        rx, rz = int(parts[1]), int(parts[2])
        for (lx, lz), payload in read_mca_raw_chunks(p).items():
            out[(rx * 32 + lx, rz * 32 + lz)] = payload
    return out


def unpack_packed_ints(longs: list[int], count: int, bits: int) -> list[int]:
    if not longs or bits <= 0:
        return [0] * count
    mask = (1 << bits) - 1
    per_long = 64 // bits
    out: list[int] = []
    for lv in longs:
        uv = lv & 0xFFFFFFFFFFFFFFFF
        for j in range(per_long):
            out.append((uv >> (j * bits)) & mask)
            if len(out) >= count:
                return out
    while len(out) < count:
        out.append(0)
    return out


def decode_heightmap(root: dict[str, Any], name: str, min_y: int = -64, height: int = 384) -> list[int] | None:
    hms = root.get("Heightmaps")
    if not isinstance(hms, dict):
        return None
    longs = hms.get(name)
    if not isinstance(longs, list) or not longs:
        return None
    bits = max(1, (height + 1).bit_length())
    vals = unpack_packed_ints(longs, 256, bits)
    return [min_y + v - 1 for v in vals]


def block_state_name(entry: Any) -> str:
    if isinstance(entry, str):
        return entry
    if isinstance(entry, dict):
        return str(entry.get("Name") or entry.get("id") or entry.get("") or "minecraft:air")
    return "minecraft:air"


def extract_chunk_stats(root: dict[str, Any]) -> dict[str, Any]:
    biomes_4x4x4: list[str] = []
    block_counts: collections.Counter[str] = collections.Counter()
    sections = root.get("sections") or []
    for sec in sections:
        if not isinstance(sec, dict):
            continue
        # Biomes (4x4x4 = 64 per section)
        b_cont = sec.get("biomes")
        if isinstance(b_cont, dict):
            b_pal = [str(x) for x in (b_cont.get("palette") or ["minecraft:plains"])]
            b_data = b_cont.get("data")
            if len(b_pal) == 1 or not b_data:
                biomes_4x4x4.extend([b_pal[0]] * 64)
            else:
                bits = max(1, (len(b_pal) - 1).bit_length())
                idxs = unpack_packed_ints(b_data, 64, bits)
                biomes_4x4x4.extend(b_pal[i] if i < len(b_pal) else b_pal[0] for i in idxs)
        # Block states (16x16x16 = 4096 per section)
        bs_cont = sec.get("block_states")
        if isinstance(bs_cont, dict):
            pal_raw = bs_cont.get("palette") or []
            pal = [block_state_name(e) for e in pal_raw]
            data = bs_cont.get("data")
            if not pal:
                continue
            if len(pal) == 1 or not data:
                block_counts[pal[0]] += 4096
            else:
                bits = max(4, (len(pal) - 1).bit_length())
                idxs = unpack_packed_ints(data, 4096, bits)
                for idx in idxs:
                    if idx < len(pal):
                        block_counts[pal[idx]] += 1

    struct_starts = root.get("structures", {}).get("starts", {}) if isinstance(root.get("structures"), dict) else {}
    return {
        "world_surface": decode_heightmap(root, "WORLD_SURFACE"),
        "motion_blocking": decode_heightmap(root, "MOTION_BLOCKING"),
        "biomes": biomes_4x4x4,
        "blocks": block_counts,
        "structures": sorted(struct_starts.keys()) if isinstance(struct_starts, dict) else [],
    }


# ---------------------------------------------------------------------------
# Subprocess runner
# ---------------------------------------------------------------------------

def binary_supports_flag(bin_path: str, flag: str, cache: dict[tuple[str, str], bool] = {}) -> bool:
    key = (bin_path, flag)
    if key in cache:
        return cache[key]
    proc = subprocess.run([bin_path, "--help"], capture_output=True, text=True)
    text = (proc.stdout or "") + "\n" + (proc.stderr or "")
    ok = flag in text
    cache[key] = ok
    return ok


def run_pregen(
    bin_path: str,
    seed: int,
    radius: int,
    threads: int,
    out_dir: Path,
    profile: str | None = None,
    vanilla_data: str | None = None,
) -> tuple[float, dict[str, Any]]:
    if out_dir.exists():
        shutil.rmtree(out_dir)
    cmd = [
        bin_path,
        "--seed", str(seed),
        "--cells", "1",
        "--pregen-radius", str(radius),
        "--threads", str(threads),
        "--out", str(out_dir),
    ]
    if profile is not None and binary_supports_flag(bin_path, "--profile"):
        cmd.extend(["--profile", profile])
    if vanilla_data is not None and binary_supports_flag(bin_path, "--vanilla-data"):
        cmd.extend(["--vanilla-data", vanilla_data])

    env = os.environ.copy()
    if vanilla_data is not None:
        env.setdefault("BEICHEN_DATA_DIR", vanilla_data)
    t0 = time.perf_counter()
    proc = subprocess.run(cmd, capture_output=True, text=True, env=env)
    wall_s = time.perf_counter() - t0
    if proc.returncode != 0:
        sys.stderr.write(proc.stdout)
        sys.stderr.write(proc.stderr)
        raise RuntimeError(f"command failed ({proc.returncode}): {' '.join(cmd)}")

    combined = proc.stdout + "\n" + proc.stderr
    stages = {m.group(1): float(m.group(2)) for m in STAGE_RE.finditer(combined)}
    info: dict[str, Any] = {"wall_s": wall_s, "stages": stages}
    if m := CELL_RE.search(combined):
        info["chunks"] = int(m.group(1))
        info["gen_s"] = float(m.group(2))
        info["light_s"] = float(m.group(4))
        info["save_s"] = float(m.group(5))
    if m := TOTAL_RE.search(combined):
        info["chunks"] = int(m.group(1))
        info["export_s"] = float(m.group(2))
    return wall_s, info


# ---------------------------------------------------------------------------
# Determinism + Vanilla Parity Comparison
# ---------------------------------------------------------------------------

def compare_determinism_1t_nt(
    blood_bin: str,
    vanilla_data: str,
    radius: int,
    threads: int,
    work_dir: Path,
) -> bool:
    print(f"\n=== 1t vs {threads}t Determinism (Blood xb_pregen, radius={radius}) ===")
    all_ok = True
    for seed in PARITY_SEEDS:
        d1 = work_dir / f"det-{seed}-1t"
        dn = work_dir / f"det-{seed}-{threads}t"
        w1, i1 = run_pregen(blood_bin, seed, radius, 1, d1, profile="vanilla", vanilla_data=vanilla_data)
        wn, in_ = run_pregen(blood_bin, seed, radius, threads, dn, profile="vanilla", vanilla_data=vanilla_data)
        c1 = read_world_raw_chunks(d1)
        cn = read_world_raw_chunks(dn)
        if set(c1.keys()) != set(cn.keys()):
            print(f"  seed={seed}: FAIL chunk set mismatch ({len(c1)} vs {len(cn)})")
            all_ok = False
        else:
            diffs = [k for k in c1 if c1[k] != cn[k]]
            status = "PASS (100% byte-identical)" if not diffs else f"FAIL ({len(diffs)}/{len(c1)} differ)"
            print(f"  seed={seed:<16} chunks={len(c1):<4} 1t={w1:.3f}s {threads}t={wn:.3f}s -> {status}")
            if diffs:
                all_ok = False
        shutil.rmtree(d1, ignore_errors=True)
        shutil.rmtree(dn, ignore_errors=True)
    return all_ok


def compare_blood_vs_rust_parity(
    blood_bin: str,
    rust_bin: str,
    vanilla_data: str,
    radius: int,
    threads: int,
    work_dir: Path,
) -> None:
    print(f"\n=== Vanilla 26.4.1 Parity: Blood vs Rust (radius={radius}, {threads}t) ===")
    for seed in PARITY_SEEDS:
        db = work_dir / f"par-blood-{seed}"
        dr = work_dir / f"par-rust-{seed}"
        wb, ib = run_pregen(blood_bin, seed, radius, threads, db, profile="vanilla", vanilla_data=vanilla_data)
        wr, ir = run_pregen(rust_bin, seed, radius, threads, dr, profile=None, vanilla_data=vanilla_data)

        cb = read_world_raw_chunks(db)
        cr = read_world_raw_chunks(dr)
        common = sorted(set(cb.keys()) & set(cr.keys()))

        ws_abs = 0
        ws_exact = 0
        ws_cnt = 0
        mb_abs = 0
        mb_exact = 0
        mb_cnt = 0
        biome_exact = 0
        biome_cnt = 0
        biome_mismatches: collections.Counter[tuple[str, str]] = collections.Counter()
        blood_blocks: collections.Counter[str] = collections.Counter()
        rust_blocks: collections.Counter[str] = collections.Counter()
        blood_structs: collections.Counter[str] = collections.Counter()
        rust_structs: collections.Counter[str] = collections.Counter()

        for key in common:
            sb = extract_chunk_stats(decode_nbt_root(cb[key]))
            sr = extract_chunk_stats(decode_nbt_root(cr[key]))
            if sb["world_surface"] and sr["world_surface"]:
                for a, b in zip(sb["world_surface"], sr["world_surface"]):
                    ws_cnt += 1
                    d = abs(a - b)
                    ws_abs += d
                    if d == 0:
                        ws_exact += 1
            if sb["motion_blocking"] and sr["motion_blocking"]:
                for a, b in zip(sb["motion_blocking"], sr["motion_blocking"]):
                    mb_cnt += 1
                    d = abs(a - b)
                    mb_abs += d
                    if d == 0:
                        mb_exact += 1
            for ba, br in zip(sb["biomes"], sr["biomes"]):
                biome_cnt += 1
                if ba == br:
                    biome_exact += 1
                else:
                    biome_mismatches[(ba, br)] += 1
            blood_blocks.update(sb["blocks"])
            rust_blocks.update(sr["blocks"])
            for s in sb["structures"]:
                blood_structs[s] += 1
            for s in sr["structures"]:
                rust_structs[s] += 1

        ws_mae = ws_abs / ws_cnt if ws_cnt else 0.0
        ws_pct = (100.0 * ws_exact / ws_cnt) if ws_cnt else 0.0
        mb_mae = mb_abs / mb_cnt if mb_cnt else 0.0
        mb_pct = (100.0 * mb_exact / mb_cnt) if mb_cnt else 0.0
        bi_pct = (100.0 * biome_exact / biome_cnt) if biome_cnt else 0.0

        print(f"\n  Seed {seed} ({len(common)} common chunks; Blood {wb:.2f}s vs Rust {wr:.2f}s):")
        print(f"    WORLD_SURFACE   : MAE={ws_mae:.2f} blocks, exact={ws_pct:.1f}%")
        print(f"    MOTION_BLOCKING : MAE={mb_mae:.2f} blocks, exact={mb_pct:.1f}%")
        print(f"    4x4x4 Biomes    : exact={bi_pct:.1f}% ({biome_exact}/{biome_cnt})")
        if biome_mismatches:
            top = ", ".join(f"{a}->{b}:{n}" for (a, b), n in biome_mismatches.most_common(5))
            print(f"    Top biome diffs : {top}")

        key_blocks = [
            "minecraft:stone", "minecraft:deepslate", "minecraft:water", "minecraft:lava",
            "minecraft:grass_block", "minecraft:dirt", "minecraft:sand", "minecraft:coal_ore",
            "minecraft:iron_ore", "minecraft:copper_ore", "minecraft:diamond_ore",
            "minecraft:oak_log", "minecraft:oak_leaves",
        ]
        b_diffs = []
        for k in key_blocks:
            vb, vr = blood_blocks.get(k, 0), rust_blocks.get(k, 0)
            if vb or vr:
                b_diffs.append(f"{k.split(':')[1]}={vb}/{vr}")
        if b_diffs:
            print(f"    Blocks (B/R)    : " + ", ".join(b_diffs[:8]))
            if len(b_diffs) > 8:
                print(f"                      " + ", ".join(b_diffs[8:]))
        print(f"    Structures (B/R): blood={dict(blood_structs)} rust={dict(rust_structs)}")

        shutil.rmtree(db, ignore_errors=True)
        shutil.rmtree(dr, ignore_errors=True)


# ---------------------------------------------------------------------------
# Counterbalanced Throughput Shootout
# ---------------------------------------------------------------------------

def host_load_str() -> str:
    if hasattr(os, "getloadavg"):
        l1, l5, _ = os.getloadavg()
        return f"load={l1:.2f}/{l5:.2f}"
    return "load=n/a"


def run_bench_shootout(
    blood_bin: str,
    rust_bin: str | None,
    vanilla_data: str,
    seed: int,
    radius: int,
    thread_list: list[int],
    rounds: int,
    work_dir: Path,
) -> None:
    variants: list[tuple[str, str, str | None, str | None]] = []
    if rust_bin and Path(rust_bin).is_file():
        variants.append(("rust:vanilla", rust_bin, None, None))
    variants.append(("blood:vanilla", blood_bin, "vanilla", vanilla_data))
    variants.append(("blood:turbo", blood_bin, "turbo", vanilla_data))

    k = len(variants)
    stage_keys = ("structure_starts", "structure_references", "biomes", "noise", "surface", "carvers", "features")
    print(f"\n=== Counterbalanced Shootout (seed={seed}, radius={radius}, rounds={rounds}) ===")
    for threads in thread_list:
        samples: dict[str, list[dict[str, Any]]] = {v[0]: [] for v in variants}
        for r in range(rounds):
            shift = r % k
            ordered = variants[shift:] + variants[:shift]
            load_s = host_load_str()
            row_parts: list[str] = []
            for name, bin_path, prof, vdata in ordered:
                out = work_dir / f"bench-{name.replace(':', '_')}-{threads}t-r{r + 1}"
                wall, info = run_pregen(bin_path, seed, radius, threads, out, profile=prof, vanilla_data=vdata or vanilla_data)
                shutil.rmtree(out, ignore_errors=True)
                samples[name].append(info)
                ch = info.get("chunks", 0)
                row_parts.append(f"{name}={wall:.3f}s ({ch / wall:.1f} ch/s)")
            print(f"  [{threads:2d}t R{r + 1} {load_s}] " + " | ".join(row_parts), flush=True)

        print(f"  --- {threads}t SUMMARY ---")
        base_mean = statistics.mean(x["wall_s"] for x in samples[variants[0][0]])
        for name, _, _, _ in variants:
            rows = samples[name]
            walls = [x["wall_s"] for x in rows]
            mean_w = statistics.mean(walls)
            med_w = statistics.median(walls)
            ch = rows[0].get("chunks", 0)
            ratio = base_mean / mean_w if mean_w > 0 else 0.0
            gen_m = statistics.mean(x.get("gen_s", 0.0) for x in rows)
            light_m = statistics.mean(x.get("light_s", 0.0) for x in rows)
            save_m = statistics.mean(x.get("save_s", 0.0) for x in rows)
            st_str = " ".join(
                f"{sk}={statistics.mean(x['stages'].get(sk, 0.0) for x in rows):.2f}s"
                for sk in stage_keys
            )
            print(
                f"    {name:<14}: mean={mean_w:.3f}s ({ch / mean_w:6.1f} ch/s, {ratio:.2f}x) "
                f"med={med_w:.3f}s [gen={gen_m:.2f}s light={light_m:.2f}s save={save_m:.2f}s] | {st_str}",
                flush=True,
            )


def main() -> None:
    ap = argparse.ArgumentParser(description="XBeichen vs BeichenMC Vanilla 26.4.1 parity & throughput harness")
    ap.add_argument("--blood-bin", required=True, help="Path to built xb_pregen binary")
    ap.add_argument("--rust-bin", default=DEFAULT_RUST_BIN, help="Path to Rust beichen-pregen binary")
    ap.add_argument("--vanilla-data", default=DEFAULT_VANILLA_DATA, help="Path to extracted vanilla-data dir")
    ap.add_argument("--radius", type=int, default=64, help="Parity check play radius in blocks (default 64)")
    ap.add_argument("--bench-radius", type=int, default=192, help="Shootout play radius in blocks (default 192)")
    ap.add_argument("--bench-seed", type=int, default=20260930)
    ap.add_argument("--threads", default="1,4,8", help="Comma-separated thread counts for shootout")
    ap.add_argument("--parity-threads", type=int, default=4)
    ap.add_argument("--rounds", type=int, default=2)
    ap.add_argument("--skip-determinism", action="store_true")
    ap.add_argument("--skip-parity", action="store_true")
    ap.add_argument("--skip-bench", action="store_true")
    ap.add_argument("--work-dir", default=tempfile.gettempdir())
    args = ap.parse_args()

    work_dir = Path(tempfile.mkdtemp(prefix="xb-wg-parity-", dir=args.work_dir))
    ok = True
    try:
        if not args.skip_parity:
            if not args.skip_determinism:
                ok = compare_determinism_1t_nt(
                    args.blood_bin, args.vanilla_data, args.radius, args.parity_threads, work_dir
                )
            if args.rust_bin and Path(args.rust_bin).is_file():
                compare_blood_vs_rust_parity(
                    args.blood_bin, args.rust_bin, args.vanilla_data, args.radius, args.parity_threads, work_dir
                )
            elif args.rust_bin:
                print(f"note: Rust binary not found at {args.rust_bin}; skipping Blood-vs-Rust parity diff")
            else:
                print("note: --rust-bin not set and beichen-pregen not in PATH; skipping Blood-vs-Rust parity diff")
        if not args.skip_bench:
            tlist = [int(t) for t in args.threads.split(",") if t.strip()]
            run_bench_shootout(
                args.blood_bin,
                args.rust_bin,
                args.vanilla_data,
                args.bench_seed,
                args.bench_radius,
                tlist,
                args.rounds,
                work_dir,
            )
    finally:
        shutil.rmtree(work_dir, ignore_errors=True)
    if not ok:
        sys.exit(1)


if __name__ == "__main__":
    main()
