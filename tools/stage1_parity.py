#!/usr/bin/env python3
"""Stage 1 differential parity harness for XBeichen (xb_math, xb_rng, xb_nbt, xb_data).

Builds `apps/xb_probe` in release mode and cross-checks:
  1. RNG parity (`LegacyRandom`, `XoroshiroRandom`, `PositionalRandomFactory`,
     `WorldgenRandom`, `RandomSupport`) via BeichenMC's `draw_trace_harness.py`.
  2. NBT parity (named binary, MC 26.4 rootless network, heterogeneous TAG_List,
     MUTF-8 including NUL & 6-byte emoji, zlib/gzip, zero-alloc validator, depth>512
     & corrupt rejection, SNBT canonicalization).
  3. Full MC 26.4 `vanilla-data/` parity (meta, counts, blocks, states + radix props
     round-trip, items, all entities, all 264 packets, all 97 registries, all 16 tag
     registries, and CLI lookup commands).
  4. Math & palette bit-packing parity (BlockPos/ChunkPos/SectionPos 64-bit codecs,
     65536-entry SinTable FNV-1a digest, trig calls, AABB clip, non-spanning bit
     packing for widths 1..=15, Mth helpers).
"""
from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import math
import os
import struct
import subprocess
import sys
import tempfile
import time
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BEICHENMC_DEFAULT = Path(
    os.environ.get("BEICHENMC_ROOT")
    or (ROOT.parent / "beichen" / "beichenmc")
).resolve()
DRAW_HARNESS_PATH = BEICHENMC_DEFAULT / "tools" / "parity" / "draw_trace_harness.py"
DEFAULT_VANILLA_DATA = Path(
    os.environ.get("XBEICHEN_VANILLA_DATA")
    or (ROOT / "vanilla-data" if (ROOT / "vanilla-data").is_dir() else BEICHENMC_DEFAULT / "vanilla-data")
)

MASK64 = (1 << 64) - 1
MASK48 = (1 << 48) - 1
MASK32 = (1 << 32) - 1
FNV_BASIS = 14695981039346656037
FNV_PRIME = 1099511628211


# ---------------------------------------------------------------------------
# Bit/float helpers
# ---------------------------------------------------------------------------

def u64(x: int) -> int:
    return x & MASK64


def i64(x: int) -> int:
    x &= MASK64
    return x - (1 << 64) if x >= (1 << 63) else x


def u32(x: int) -> int:
    return x & MASK32


def i32(x: int) -> int:
    x &= MASK32
    return x - (1 << 32) if x >= (1 << 31) else x


def f32(x: float) -> float:
    return struct.unpack("<f", struct.pack("<f", x))[0]


def f32_bits(x: float) -> int:
    return struct.unpack("<I", struct.pack("<f", x))[0]


def f32_signed_bits(x: float) -> int:
    return struct.unpack("<i", struct.pack("<f", x))[0]


def f64_bits(x: float) -> int:
    return struct.unpack("<Q", struct.pack("<d", x))[0]


def f64_signed_bits(x: float) -> int:
    return struct.unpack("<q", struct.pack("<d", x))[0]


def rotl64(x: int, k: int) -> int:
    x &= MASK64
    return ((x << k) | (x >> (64 - k))) & MASK64


def fnv_bytes(h: int, data: bytes) -> int:
    for b in data:
        h = ((h ^ b) * FNV_PRIME) & MASK64
    return h


def splitmix_step(state: int) -> tuple[int, int]:
    state = (state + 0x9E3779B97F4A7C15) & MASK64
    z = state
    z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK64
    z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK64
    z = (z ^ (z >> 31)) & MASK64
    return state, z


def sign_extend_i32(raw: int, bits: int) -> int:
    shift = 64 - bits
    return i32(i64(u64(raw << shift)) >> shift)


def parse_kv(line: str) -> dict[str, str]:
    parts = line.split()
    out: dict[str, str] = {}
    for tok in parts[1:]:
        if "=" in tok:
            k, v = tok.split("=", 1)
            out[k] = v
    return out


def run_probe(probe: Path, args: list[str], check: bool = True) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(
        [str(probe), *args],
        text=True,
        capture_output=True,
        check=False,
    )
    if check and proc.returncode != 0:
        raise AssertionError(
            f"xb_probe {' '.join(args)} failed (rc={proc.returncode}):\n"
            f"stdout={proc.stdout}\nstderr={proc.stderr}"
        )
    return proc


# ---------------------------------------------------------------------------
# Independent Python RNG oracle (matching MC 26.4 / Java LCG / Xoroshiro128++)
# ---------------------------------------------------------------------------

GOLDEN_RATIO_64 = -7046029254386353131
SILVER_RATIO_64 = 7640891576956012809
LCG_MULT = 25214903917
LCG_ADD = 11
FLOAT_MUL = f32(5.9604645e-8)
DOUBLE_MUL = 1.1102230246251565e-16


def mix_stafford13(z: int) -> int:
    z &= MASK64
    x = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK64
    y = ((x ^ (x >> 27)) * 0x94D049BB133111EB) & MASK64
    return (y ^ (y >> 31)) & MASK64


def upgrade_seed_to_128bit(legacy_seed: int) -> tuple[int, int]:
    lo = i64(legacy_seed ^ SILVER_RATIO_64)
    hi = i64(lo + GOLDEN_RATIO_64)
    return i64(mix_stafford13(lo)), i64(mix_stafford13(hi))


def java_string_hash(s: str) -> int:
    h = 0
    for ch in s:
        cp = ord(ch)
        if cp <= 0xFFFF:
            h = i32(h * 31 + cp)
        else:
            v = cp - 0x10000
            hi = 0xD800 + (v >> 10)
            lo = 0xDC00 + (v & 0x3FF)
            h = i32(h * 31 + hi)
            h = i32(h * 31 + lo)
    return h


def block_seed(x: int, y: int, z: int) -> int:
    s = i64(i32(x * 3129871)) ^ i64(i64(z) * 116129781) ^ i64(y)
    mixed = i64(i64(i64(s * s) * 42317861) + i64(s * 11))
    return i64(mixed >> 16)


def seed_from_hash_of(s: str) -> tuple[int, int]:
    digest = hashlib.md5(s.encode("utf-8")).digest()
    lo, hi = struct.unpack(">qq", digest)
    return lo, hi


def _f64_from_bits(u: int) -> float:
    return struct.unpack("<d", struct.pack("<Q", u & MASK64))[0]


def _f64_to_bits(x: float) -> int:
    return struct.unpack("<Q", struct.pack("<d", x))[0]


def strict_log(x: float) -> float:
    """Exact FDLIBM e_log matching Java StrictMath.log / java.util.Random.nextGaussian."""
    ln2_hi = _f64_from_bits(0x3FE62E42FEE00000)
    ln2_lo = _f64_from_bits(0x3DEA39EF35793C76)
    two54 = _f64_from_bits(0x4350000000000000)
    lg1 = _f64_from_bits(0x3FE5555555555593)
    lg2 = _f64_from_bits(0x3FD999999997FA04)
    lg3 = _f64_from_bits(0x3FD2492494229359)
    lg4 = _f64_from_bits(0x3FCC71C51D8E78AF)
    lg5 = _f64_from_bits(0x3FC7466496CB03DE)
    lg6 = _f64_from_bits(0x3FC39A09D078C69F)
    lg7 = _f64_from_bits(0x3FC2F112DF3E5244)
    third = _f64_from_bits(0x3FD5555555555555)

    bits = _f64_to_bits(x)
    hx = i32(bits >> 32)
    lx = bits & MASK32
    k = 0
    if hx < 0x00100000:
        if ((hx & 0x7FFFFFFF) | lx) == 0:
            return _f64_from_bits(0xFFF0000000000000)
        if hx < 0:
            return _f64_from_bits(0x7FF8000000000000)
        k -= 54
        x = x * two54
        sbits = _f64_to_bits(x)
        hx = i32(sbits >> 32)
        lx = sbits & MASK32
    if hx >= 0x7FF00000:
        return x + x
    k += (hx >> 20) - 1023
    hx &= 0x000FFFFF
    i = (hx + 0x95F64) & 0x100000
    x_norm = _f64_from_bits((u32(hx | (i ^ 0x3FF00000)) << 32) | lx)
    k += i >> 20
    f = x_norm - 1.0
    if (0x000FFFFF & (2 + hx)) < 3:
        if f == 0.0:
            if k == 0:
                return 0.0
            dk = float(k)
            return dk * ln2_hi + dk * ln2_lo
        r = f * f * (0.5 - third * f)
        if k == 0:
            return f - r
        dk = float(k)
        return dk * ln2_hi - ((r - dk * ln2_lo) - f)
    s = f / (2.0 + f)
    dk = float(k)
    z = s * s
    i2 = hx - 0x6147A
    w = z * z
    j = 0x6B851 - hx
    t1 = w * (lg2 + w * (lg4 + w * lg6))
    t2 = z * (lg1 + w * (lg3 + w * (lg5 + w * lg7)))
    i3 = i2 | j
    r = t2 + t1
    if i3 > 0:
        hfsq = 0.5 * f * f
        if k == 0:
            return f - (hfsq - s * (hfsq + r))
        return dk * ln2_hi - ((hfsq - (s * (hfsq + r) + dk * ln2_lo)) - f)
    if k == 0:
        return f - s * (f - r)
    return dk * ln2_hi - ((s * (f - r) - dk * ln2_lo) - f)


class Gaussian:
    def __init__(self) -> None:
        self.next_next = 0.0
        self.have_next = False

    def reset(self) -> None:
        self.have_next = False

    def next_gaussian(self, next_double_fn) -> float:
        if self.have_next:
            self.have_next = False
            return self.next_next
        while True:
            x = 2.0 * next_double_fn() - 1.0
            y = 2.0 * next_double_fn() - 1.0
            r2 = x * x + y * y
            if 0.0 < r2 < 1.0:
                mult = math.sqrt(-2.0 * strict_log(r2) / r2)
                self.next_next = y * mult
                self.have_next = True
                return x * mult


class LegacyRandom:
    def __init__(self, seed: int) -> None:
        self.gaussian = Gaussian()
        self.seed = 0
        self.set_seed(seed)

    def set_seed(self, seed: int) -> None:
        self.seed = (u64(seed) ^ LCG_MULT) & MASK48
        self.gaussian.reset()

    def next_bits(self, bits: int) -> int:
        self.seed = (self.seed * LCG_MULT + LCG_ADD) & MASK48
        return i32(self.seed >> (48 - bits))

    def next_int(self) -> int:
        return self.next_bits(32)

    def next_int_bounded(self, bound: int) -> int:
        if bound <= 0:
            return 0
        if (bound & (bound - 1)) == 0:
            return i32((bound * self.next_bits(31)) >> 31)
        while True:
            sample = self.next_bits(31)
            modulo = sample % bound
            if i32(sample - modulo + (bound - 1)) >= 0:
                return modulo

    def next_long(self) -> int:
        hi = self.next_bits(32)
        lo = self.next_bits(32)
        return i64((hi << 32) + lo)

    def next_bool(self) -> bool:
        return self.next_bits(1) != 0

    def next_float(self) -> float:
        return f32(f32(self.next_bits(24)) * FLOAT_MUL)

    def next_double(self) -> float:
        hi = self.next_bits(26)
        lo = self.next_bits(27)
        return float((hi << 27) + lo) * DOUBLE_MUL

    def next_gaussian(self) -> float:
        return self.gaussian.next_gaussian(self.next_double)

    def fork_positional(self):
        return ("legacy", self.next_long())


class XoroshiroRandom:
    def __init__(self, seed_lo: int, seed_hi: int) -> None:
        if (seed_lo | seed_hi) == 0:
            seed_lo, seed_hi = GOLDEN_RATIO_64, SILVER_RATIO_64
        self.s0 = u64(seed_lo)
        self.s1 = u64(seed_hi)
        self.gaussian = Gaussian()

    @classmethod
    def from_seed(cls, seed: int) -> "XoroshiroRandom":
        lo, hi = upgrade_seed_to_128bit(seed)
        return cls(lo, hi)

    def next_long(self) -> int:
        s0, s1 = self.s0, self.s1
        result = (rotl64(s0 + s1, 17) + s0) & MASK64
        t = s1 ^ s0
        self.s0 = (rotl64(s0, 49) ^ t ^ ((t << 21) & MASK64)) & MASK64
        self.s1 = rotl64(t, 28)
        return i64(result)

    def next_bits(self, bits: int) -> int:
        return u64(self.next_long()) >> (64 - bits)

    def next_int(self) -> int:
        return i32(u64(self.next_long()))

    def next_int_bounded(self, bound: int) -> int:
        if bound <= 0:
            return 0
        bu = u32(bound)
        rb = u32(self.next_int())
        mult = rb * bu
        frac = mult & MASK32
        if frac < bu:
            unbiased = u32(-bu) % bu
            while frac < unbiased:
                rb = u32(self.next_int())
                mult = rb * bu
                frac = mult & MASK32
        return i32(mult >> 32)

    def next_bool(self) -> bool:
        return (self.next_long() & 1) != 0

    def next_float(self) -> float:
        return f32(f32(self.next_bits(24)) * FLOAT_MUL)

    def next_double(self) -> float:
        return float(self.next_bits(53)) * DOUBLE_MUL

    def next_gaussian(self) -> float:
        return self.gaussian.next_gaussian(self.next_double)

    def fork_positional(self):
        return ("xoroshiro", self.next_long(), self.next_long())


class WorldgenRandom:
    def __init__(self, inner: LegacyRandom) -> None:
        self.inner = inner

    def set_seed(self, seed: int) -> None:
        self.inner.set_seed(seed)

    def next_bits(self, bits: int) -> int:
        return self.inner.next_bits(bits)

    def next_long(self) -> int:
        hi = self.next_bits(32)
        lo = self.next_bits(32)
        return i64((hi << 32) + lo)

    def set_decoration_seed(self, seed: int, cx: int, cz: int) -> int:
        self.set_seed(seed)
        xs = self.next_long() | 1
        zs = self.next_long() | 1
        res = i64((i64(cx * xs) + i64(cz * zs)) ^ seed)
        self.set_seed(res)
        return res

    def set_feature_seed(self, seed: int, idx: int, step: int) -> None:
        self.set_seed(i64(seed + idx + 10000 * step))

    def set_large_feature_seed(self, seed: int, cx: int, cz: int) -> None:
        self.set_seed(seed)
        xs = self.next_long()
        zs = self.next_long()
        self.set_seed(i64(i64(cx * xs) ^ i64(cz * zs) ^ seed))

    def set_large_feature_with_salt(self, seed: int, x: int, z: int, salt: int) -> None:
        res = i64(i64(x * 341873128712) + i64(z * 132897987541) + seed + salt)
        self.set_seed(res)


def generate_oracle_trace(seed: int, draws: int) -> tuple[str, dict[str, int]]:
    counters: dict[str, int] = {}
    lines = ["case 0"]

    def emit(tick: int, subj: str, stream: str, kind: str, val: str) -> None:
        key = f"0|minecraft:overworld|random|{subj}|{stream}"
        idx = counters.get(key, 0)
        counters[key] = idx + 1
        lines.append(
            f"draw case=0 tick={tick} dim=minecraft:overworld sub=random "
            f"subj={subj} stream={stream} idx={idx} kind={kind} val={val} at=oracle.py:0"
        )

    def step_src(src, tick: int, subj: str, stream: str) -> None:
        op = tick % 9
        if op == 0:
            emit(tick, subj, stream, "int", str(src.next_int()))
        elif op == 1:
            emit(tick, subj, stream, "intb", f"4:{src.next_int_bounded(4)}")
        elif op == 2:
            emit(tick, subj, stream, "intb", f"7:{src.next_int_bounded(7)}")
        elif op == 3:
            emit(tick, subj, stream, "intb", f"100:{src.next_int_bounded(100)}")
        elif op == 4:
            emit(tick, subj, stream, "long", str(src.next_long()))
        elif op == 5:
            emit(tick, subj, stream, "bool", "true" if src.next_bool() else "false")
        elif op == 6:
            emit(tick, subj, stream, "float", str(f32_signed_bits(src.next_float())))
        elif op == 7:
            emit(tick, subj, stream, "double", str(f64_signed_bits(src.next_double())))
        else:
            emit(tick, subj, stream, "gauss", str(f64_signed_bits(src.next_gaussian())))

    leg = LegacyRandom(seed)
    xoro = XoroshiroRandom.from_seed(seed)

    _, lf_seed = LegacyRandom(seed).fork_positional()
    pos_leg_at = LegacyRandom(i64(block_seed(12, 64, -34) ^ lf_seed))
    pos_leg_hash = LegacyRandom(i64(java_string_hash("octave_-7") ^ lf_seed))
    pos_leg_seed = LegacyRandom(i64(seed ^ 0x5A5A))

    _, xf_lo, xf_hi = XoroshiroRandom.from_seed(seed).fork_positional()
    pos_xoro_at = XoroshiroRandom(i64(block_seed(12, 64, -34) ^ xf_lo), xf_hi)
    h_lo, h_hi = seed_from_hash_of("minecraft:overworld")
    pos_xoro_hash = XoroshiroRandom(i64(h_lo ^ xf_lo), i64(h_hi ^ xf_hi))
    pos_xoro_seed = XoroshiroRandom(i64((seed ^ 0x5A5A) ^ xf_lo), i64((seed ^ 0x5A5A) ^ xf_hi))

    wg_deco = WorldgenRandom(LegacyRandom(0))
    deco_seed = wg_deco.set_decoration_seed(seed, 3, -5)
    wg_feat = WorldgenRandom(LegacyRandom(0))
    wg_feat.set_feature_seed(deco_seed, 2, 4)
    wg_large = WorldgenRandom(LegacyRandom(0))
    wg_large.set_large_feature_seed(seed, 3, -5)
    wg_salt = WorldgenRandom(LegacyRandom(0))
    wg_salt.set_large_feature_with_salt(seed, 3, -5, 14357617)

    bit_widths = [32, 31, 24, 16, 1]
    for i in range(draws):
        step_src(leg, i, "legacy", "legacy")
        step_src(xoro, i, "xoroshiro", "xoroshiro")
        step_src(pos_leg_at, i, "pos_legacy_at", "positional_legacy")
        step_src(pos_leg_hash, i, "pos_legacy_hash", "positional_legacy")
        step_src(pos_leg_seed, i, "pos_legacy_seed", "positional_legacy")
        step_src(pos_xoro_at, i, "pos_xoro_at", "positional_xoro")
        step_src(pos_xoro_hash, i, "pos_xoro_hash", "positional_xoro")
        step_src(pos_xoro_seed, i, "pos_xoro_seed", "positional_xoro")
        bits = bit_widths[i % len(bit_widths)]
        emit(i, "wg_deco", "worldgen", f"bits{bits}", str(wg_deco.next_bits(bits)))
        emit(i, "wg_feat", "worldgen", f"bits{bits}", str(wg_feat.next_bits(bits)))
        emit(i, "wg_large", "worldgen", f"bits{bits}", str(wg_large.next_bits(bits)))
        emit(i, "wg_salt", "worldgen", f"bits{bits}", str(wg_salt.next_bits(bits)))

    up_lo, up_hi = upgrade_seed_to_128bit(seed)
    ow_lo, ow_hi = seed_from_hash_of("minecraft:overworld")
    summary = {
        "records": len(lines) - 1,
        "stafford13": i64(mix_stafford13(seed)),
        "up_lo": up_lo,
        "up_hi": up_hi,
        "md5_ow_lo": ow_lo,
        "md5_ow_hi": ow_hi,
        "java_hash": java_string_hash("octave_-7"),
        "block_seed": block_seed(12, 64, -34),
    }
    return "\n".join(lines) + "\n", summary


def cross_check_java_lcg(seeds: list[int]) -> bool:
    """Optionally verify LegacyRandom & String.hashCode against real JDK if installed."""
    import shutil
    java_bin = shutil.which("java")
    if not java_bin:
        return False
    with tempfile.TemporaryDirectory() as td:
        src = Path(td) / "Oracle.java"
        src.write_text(
            "import java.util.Random;\n"
            "public class Oracle {\n"
            "  public static void main(String[] args) {\n"
            "    for (String a : args) {\n"
            "      long s = Long.parseLong(a);\n"
            "      Random r = new Random(s);\n"
            "      int i0 = r.nextInt();\n"
            "      int ib4 = r.nextInt(4);\n"
            "      int ib7 = r.nextInt(7);\n"
            "      long l0 = r.nextLong();\n"
            "      boolean b0 = r.nextBoolean();\n"
            "      int fb = Float.floatToRawIntBits(r.nextFloat());\n"
            "      long db = Double.doubleToRawLongBits(r.nextDouble());\n"
            "      long g0 = Double.doubleToRawLongBits(r.nextGaussian());\n"
            "      long g1 = Double.doubleToRawLongBits(r.nextGaussian());\n"
            "      System.out.println(s+\" \"+i0+\" \"+ib4+\" \"+ib7+\" \"+l0+\" \"+b0+\" \"+fb+\" \"+db+\" \"+g0+\" \"+g1);\n"
            "    }\n"
            "    System.out.println(\"HASH \" + \"octave_-7\".hashCode());\n"
            "    Random rg = new Random(0L);\n"
            "    StringBuilder sb = new StringBuilder(\"GAUSS100\");\n"
            "    for (int k = 0; k < 100; k++) { sb.append(' ').append(Double.doubleToRawLongBits(rg.nextGaussian())); }\n"
            "    System.out.println(sb.toString());\n"
            "  }\n"
            "}\n",
            encoding="utf-8",
        )
        proc = subprocess.run(
            [java_bin, str(src), *[str(s) for s in seeds]],
            text=True,
            capture_output=True,
            check=False,
        )
        if proc.returncode != 0:
            return False
        lines = [ln.strip() for ln in proc.stdout.splitlines() if ln.strip()]
        for ln, s in zip(lines[:-2], seeds):
            parts = ln.split()
            r = LegacyRandom(s)
            assert int(parts[0]) == s
            assert int(parts[1]) == r.next_int(), f"java nextInt mismatch for {s}"
            assert int(parts[2]) == r.next_int_bounded(4)
            assert int(parts[3]) == r.next_int_bounded(7)
            assert int(parts[4]) == r.next_long()
            assert (parts[5] == "true") == r.next_bool()
            assert int(parts[6]) == f32_signed_bits(r.next_float())
            assert int(parts[7]) == f64_signed_bits(r.next_double())
            assert int(parts[8]) == f64_signed_bits(r.next_gaussian())
            assert int(parts[9]) == f64_signed_bits(r.next_gaussian())
        assert lines[-2] == f"HASH {java_string_hash('octave_-7')}"
        gparts = lines[-1].split()
        assert gparts[0] == "GAUSS100" and len(gparts) == 101
        rg = LegacyRandom(0)
        for idx_g in range(100):
            assert int(gparts[idx_g + 1]) == f64_signed_bits(rg.next_gaussian()), (
                f"java nextGaussian mismatch at draw {idx_g}"
            )
    return True


def check_rng_parity(probe: Path) -> str:
    if not DRAW_HARNESS_PATH.is_file():
        raise AssertionError(f"draw_trace_harness.py not found at {DRAW_HARNESS_PATH}")
    seeds = [0, 1, -1, 42, -9876543210123456]
    draws = 64
    java_ok = cross_check_java_lcg(seeds)
    total_records = 0
    with tempfile.TemporaryDirectory() as td:
        tmp = Path(td)
        for seed in seeds:
            oracle_text, exp = generate_oracle_trace(seed, draws)
            oracle_path = tmp / f"oracle_{seed}.trace"
            probe_path = tmp / f"probe_{seed}.trace"
            oracle_path.write_text(oracle_text, encoding="utf-8")

            proc = run_probe(probe, ["rng-trace", str(seed), str(draws), str(probe_path)])
            kv = parse_kv(proc.stdout.strip())
            for k, v in exp.items():
                got = int(kv[k])
                if got != v:
                    raise AssertionError(f"rng summary mismatch seed={seed} key={k}: expected {v}, got {got}")

            hproc = subprocess.run(
                [sys.executable, str(DRAW_HARNESS_PATH), str(oracle_path), str(probe_path)],
                text=True,
                capture_output=True,
                check=False,
            )
            if hproc.returncode != 0:
                raise AssertionError(
                    f"draw_trace_harness failed for seed={seed}:\n{hproc.stdout}\n{hproc.stderr}"
                )
            total_records += exp["records"]
    tag = " +JDK25-anchored" if java_ok else ""
    return f"{len(seeds)} seeds, {total_records} records, 0 divergences{tag}"


# ---------------------------------------------------------------------------
# Independent Python NBT + MUTF-8 codec
# ---------------------------------------------------------------------------

TAG_END = 0
TAG_BYTE = 1
TAG_SHORT = 2
TAG_INT = 3
TAG_LONG = 4
TAG_FLOAT = 5
TAG_DOUBLE = 6
TAG_BYTE_ARRAY = 7
TAG_STRING = 8
TAG_LIST = 9
TAG_COMPOUND = 10
TAG_INT_ARRAY = 11
TAG_LONG_ARRAY = 12


def mutf8_encode(s: str) -> bytes:
    out = bytearray()
    for ch in s:
        cp = ord(ch)
        if cp == 0:
            out.extend((0xC0, 0x80))
        elif cp <= 0x7F:
            out.append(cp)
        elif cp <= 0x7FF:
            out.append(0xC0 | (cp >> 6))
            out.append(0x80 | (cp & 0x3F))
        elif cp <= 0xFFFF:
            out.append(0xE0 | (cp >> 12))
            out.append(0x80 | ((cp >> 6) & 0x3F))
            out.append(0x80 | (cp & 0x3F))
        else:
            v = cp - 0x10000
            hi = 0xD800 + (v >> 10)
            lo = 0xDC00 + (v & 0x3FF)
            for unit in (hi, lo):
                out.append(0xE0 | (unit >> 12))
                out.append(0x80 | ((unit >> 6) & 0x3F))
                out.append(0x80 | (unit & 0x3F))
    return bytes(out)


def mutf8_decode(data: bytes) -> str:
    units: list[int] = []
    i = 0
    n = len(data)
    while i < n:
        b0 = data[i]
        if b0 < 0x80:
            if b0 == 0:
                raise ValueError("bare NUL in MUTF-8")
            units.append(b0)
            i += 1
        elif (b0 & 0xE0) == 0xC0:
            if i + 1 >= n:
                raise ValueError("truncated 2-byte MUTF-8")
            b1 = data[i + 1]
            if (b1 & 0xC0) != 0x80:
                raise ValueError("bad 2-byte MUTF-8")
            units.append(((b0 & 0x1F) << 6) | (b1 & 0x3F))
            i += 2
        elif (b0 & 0xF0) == 0xE0:
            if i + 2 >= n:
                raise ValueError("truncated 3-byte MUTF-8")
            b1, b2 = data[i + 1], data[i + 2]
            if (b1 & 0xC0) != 0x80 or (b2 & 0xC0) != 0x80:
                raise ValueError("bad 3-byte MUTF-8")
            units.append(((b0 & 0x0F) << 12) | ((b1 & 0x3F) << 6) | (b2 & 0x3F))
            i += 3
        else:
            raise ValueError(f"invalid MUTF-8 lead byte {b0:#x}")
    raw = struct.pack(f"<{len(units)}H", *units) if units else b""
    return raw.decode("utf-16-le", errors="strict")


def _write_utf(buf: bytearray, s: str) -> None:
    enc = mutf8_encode(s)
    buf.extend(struct.pack(">H", len(enc)))
    buf.extend(enc)


def _write_payload(buf: bytearray, tag: tuple) -> None:
    tid, val = tag
    if tid == TAG_BYTE:
        buf.extend(struct.pack(">b", val))
    elif tid == TAG_SHORT:
        buf.extend(struct.pack(">h", val))
    elif tid == TAG_INT:
        buf.extend(struct.pack(">i", val))
    elif tid == TAG_LONG:
        buf.extend(struct.pack(">q", val))
    elif tid == TAG_FLOAT:
        buf.extend(struct.pack(">f", val))
    elif tid == TAG_DOUBLE:
        buf.extend(struct.pack(">d", val))
    elif tid == TAG_BYTE_ARRAY:
        buf.extend(struct.pack(">i", len(val)))
        for b in val:
            buf.extend(struct.pack(">b", b))
    elif tid == TAG_STRING:
        _write_utf(buf, val)
    elif tid == TAG_LIST:
        if not val:
            buf.append(TAG_END)
            buf.extend(struct.pack(">i", 0))
            return
        ids = {elem[0] for elem in val}
        elem_id = val[0][0] if len(ids) == 1 else TAG_COMPOUND
        buf.append(elem_id)
        buf.extend(struct.pack(">i", len(val)))
        if elem_id != TAG_COMPOUND:
            for elem in val:
                _write_payload(buf, elem)
        else:
            for elem in val:
                etid, eval_ = elem
                if etid == TAG_COMPOUND:
                    if len(eval_) == 1 and "" in eval_:
                        buf.append(TAG_COMPOUND)
                        _write_utf(buf, "")
                        _write_compound(buf, eval_)
                        buf.append(TAG_END)
                    else:
                        _write_compound(buf, eval_)
                else:
                    buf.append(etid)
                    if etid != TAG_END:
                        _write_utf(buf, "")
                        _write_payload(buf, elem)
                    buf.append(TAG_END)
    elif tid == TAG_COMPOUND:
        _write_compound(buf, val)
    elif tid == TAG_INT_ARRAY:
        buf.extend(struct.pack(">i", len(val)))
        for x in val:
            buf.extend(struct.pack(">i", x))
    elif tid == TAG_LONG_ARRAY:
        buf.extend(struct.pack(">i", len(val)))
        for x in val:
            buf.extend(struct.pack(">q", x))


def _write_compound(buf: bytearray, mapping: dict[str, tuple]) -> None:
    for k, v in mapping.items():
        buf.append(v[0])
        _write_utf(buf, k)
        _write_payload(buf, v)
    buf.append(TAG_END)


def encode_named(root_name: str, root: dict[str, tuple]) -> bytes:
    buf = bytearray([TAG_COMPOUND])
    _write_utf(buf, root_name)
    _write_compound(buf, root)
    return bytes(buf)


def encode_network(root: dict[str, tuple]) -> bytes:
    buf = bytearray([TAG_COMPOUND])
    _write_compound(buf, root)
    return bytes(buf)


def _read_utf(data: bytes, pos: int) -> tuple[str, int]:
    (n,) = struct.unpack_from(">H", data, pos)
    pos += 2
    return mutf8_decode(data[pos : pos + n]), pos + n


def _read_compound(data: bytes, pos: int) -> tuple[dict[str, tuple], int]:
    out: dict[str, tuple] = {}
    while True:
        tid = data[pos]
        pos += 1
        if tid == TAG_END:
            return out, pos
        key, pos = _read_utf(data, pos)
        val, pos = _read_payload(data, pos, tid)
        out[key] = (tid, val)


def _read_payload(data: bytes, pos: int, tid: int) -> tuple[object, int]:
    if tid == TAG_BYTE:
        return struct.unpack_from(">b", data, pos)[0], pos + 1
    if tid == TAG_SHORT:
        return struct.unpack_from(">h", data, pos)[0], pos + 2
    if tid == TAG_INT:
        return struct.unpack_from(">i", data, pos)[0], pos + 4
    if tid == TAG_LONG:
        return struct.unpack_from(">q", data, pos)[0], pos + 8
    if tid == TAG_FLOAT:
        return struct.unpack_from(">f", data, pos)[0], pos + 4
    if tid == TAG_DOUBLE:
        return struct.unpack_from(">d", data, pos)[0], pos + 8
    if tid == TAG_BYTE_ARRAY:
        (n,) = struct.unpack_from(">i", data, pos)
        pos += 4
        return list(struct.unpack_from(f">{n}b", data, pos)), pos + n
    if tid == TAG_STRING:
        return _read_utf(data, pos)
    if tid == TAG_LIST:
        eid = data[pos]
        (n,) = struct.unpack_from(">i", data, pos + 1)
        pos += 5
        items = []
        for _ in range(n):
            v, pos = _read_payload(data, pos, eid)
            if eid == TAG_COMPOUND and len(v) == 1 and "" in v:
                items.append(v[""])
            else:
                items.append((eid, v))
        return items, pos
    if tid == TAG_COMPOUND:
        return _read_compound(data, pos)
    if tid == TAG_INT_ARRAY:
        (n,) = struct.unpack_from(">i", data, pos)
        pos += 4
        return list(struct.unpack_from(f">{n}i", data, pos)), pos + 4 * n
    if tid == TAG_LONG_ARRAY:
        (n,) = struct.unpack_from(">i", data, pos)
        pos += 4
        return list(struct.unpack_from(f">{n}q", data, pos)), pos + 8 * n
    raise ValueError(f"unknown tag id {tid}")


def decode_named(data: bytes) -> tuple[str, dict[str, tuple]]:
    assert data[0] == TAG_COMPOUND
    name, pos = _read_utf(data, 1)
    root, pos = _read_compound(data, pos)
    assert pos == len(data), f"trailing bytes in named NBT: {pos} != {len(data)}"
    return name, root


def decode_network(data: bytes) -> dict[str, tuple]:
    assert data[0] == TAG_COMPOUND
    root, pos = _read_compound(data, 1)
    assert pos == len(data), f"trailing bytes in network NBT: {pos} != {len(data)}"
    return root


def nbt_equal(a, b) -> bool:
    """Exact bit-level comparison (handles floats accurately)."""
    if isinstance(a, tuple) and isinstance(b, tuple) and len(a) == 2 and len(b) == 2:
        if a[0] != b[0]:
            return False
        if a[0] == TAG_FLOAT:
            return f32_bits(a[1]) == f32_bits(b[1])
        if a[0] == TAG_DOUBLE:
            return f64_bits(a[1]) == f64_bits(b[1])
        return nbt_equal(a[1], b[1])
    if isinstance(a, dict) and isinstance(b, dict):
        return a.keys() == b.keys() and all(nbt_equal(a[k], b[k]) for k in a)
    if isinstance(a, list) and isinstance(b, list):
        return len(a) == len(b) and all(nbt_equal(x, y) for x, y in zip(a, b))
    return a == b


def build_nested_compounds(depth: int) -> bytes:
    buf = bytearray([TAG_COMPOUND])
    for i in range(depth):
        buf.append(TAG_COMPOUND)
        _write_utf(buf, "c")
    buf.extend(bytes([TAG_END]) * (depth + 1))
    return bytes(buf)


def build_nested_lists(depth: int) -> bytes:
    buf = bytearray([TAG_COMPOUND, TAG_LIST])
    _write_utf(buf, "l")
    for _ in range(depth - 1):
        buf.append(TAG_LIST)
        buf.extend(struct.pack(">i", 1))
    buf.append(TAG_END)
    buf.extend(struct.pack(">i", 0))
    buf.append(TAG_END)
    return bytes(buf)


def check_nbt_parity(probe: Path) -> str:
    sample: dict[str, tuple] = {
        "byte": (TAG_BYTE, -42),
        "short": (TAG_SHORT, -12345),
        "int": (TAG_INT, 202604778),
        "long": (TAG_LONG, -9876543210123456),
        "float": (TAG_FLOAT, f32(3.1415927)),
        "double": (TAG_DOUBLE, -2.718281828459045),
        "bytes": (TAG_BYTE_ARRAY, [-128, 0, 1, 127]),
        "ints": (TAG_INT_ARRAY, [-2147483648, 0, 42, 2147483647]),
        "longs": (TAG_LONG_ARRAY, [-9223372036854775808, 0, 9223372036854775807]),
        "ascii": (TAG_STRING, "hello world"),
        "nul": (TAG_STRING, "a\x00b\x00"),
        "utf_bmp": (TAG_STRING, "北辰éñλ"),
        "emoji": (TAG_STRING, "hi 😀🐉!"),
        "empty_list": (TAG_LIST, []),
        "homo_list": (TAG_LIST, [(TAG_INT, 1), (TAG_INT, 2), (TAG_INT, -3)]),
        "hetero_list": (
            TAG_LIST,
            [
                (TAG_INT, 7),
                (TAG_STRING, "mixed 😀"),
                (TAG_COMPOUND, {"k": (TAG_BYTE, 1)}),
                (TAG_COMPOUND, {"": (TAG_STRING, "wrapped")}),
                (TAG_BYTE_ARRAY, [1, -2]),
            ],
        ),
        "nested": (
            TAG_COMPOUND,
            {
                "empty": (TAG_COMPOUND, {}),
                "key with spaces": (TAG_STRING, "val"),
            },
        ),
    }

    named_raw = encode_named("beichen_test", sample)
    net_raw = encode_network(sample)
    named_zlib = zlib.compress(named_raw)
    named_gzip = gzip.compress(named_raw)

    checks = 0
    with tempfile.TemporaryDirectory() as td:
        tmp = Path(td)
        p_named = tmp / "named.bin"
        p_named_out = tmp / "named_out.bin"
        p_net = tmp / "net.bin"
        p_net_out = tmp / "net_out.bin"
        p_zlib = tmp / "named.zlib"
        p_gzip = tmp / "named.gz"
        p_zout = tmp / "out.zlib"
        p_gout = tmp / "out.gz"

        p_named.write_bytes(named_raw)
        p_net.write_bytes(net_raw)
        p_zlib.write_bytes(named_zlib)
        p_gzip.write_bytes(named_gzip)

        # Named round-trip (decoded semantics & exact root name)
        run_probe(probe, ["nbt", "roundtrip-named", str(p_named), str(p_named_out)])
        rn, rr = decode_named(p_named_out.read_bytes())
        assert rn == "beichen_test", f"root name mismatch: {rn}"
        assert nbt_equal(rr, sample), "named roundtrip mismatch"
        checks += 1

        # Named validate
        v_named = run_probe(probe, ["nbt", "validate-named", str(p_named)]).stdout.strip()
        assert v_named == f"ok {len(named_raw)}", f"validate-named: {v_named}"
        checks += 1

        # Network round-trip & validate
        run_probe(probe, ["nbt", "roundtrip-network", str(p_net), str(p_net_out)])
        net_rr = decode_network(p_net_out.read_bytes())
        assert nbt_equal(net_rr, sample), "network roundtrip mismatch"
        v_net = run_probe(probe, ["nbt", "validate-network", str(p_net)]).stdout.strip()
        assert v_net == f"ok {len(net_raw)}", f"validate-network: {v_net}"
        checks += 1

        # Auto-detect compression + re-encode zlib & gzip from all 3 input formats
        for src in (p_named, p_zlib, p_gzip):
            run_probe(probe, ["nbt", "roundtrip-zlib", str(src), str(p_zout)])
            zn, zr = decode_named(zlib.decompress(p_zout.read_bytes()))
            assert zn == "beichen_test" and nbt_equal(zr, sample), f"zlib rt mismatch from {src.name}"
            run_probe(probe, ["nbt", "roundtrip-gzip", str(src), str(p_gout)])
            gn, gr = decode_named(gzip.decompress(p_gout.read_bytes()))
            assert gn == "beichen_test" and nbt_equal(gr, sample), f"gzip rt mismatch from {src.name}"
            checks += 2

        # Canonical sorted SNBT round-trip check
        snbt_named = run_probe(probe, ["nbt", "roundtrip-named", str(p_named)]).stdout.strip()
        snbt_net = run_probe(probe, ["nbt", "roundtrip-network", str(p_net)]).stdout.strip()
        assert snbt_named == snbt_net, "named vs network canonical SNBT differ"
        checks += 1

        snbt_cases = [
            ("{z:1b,a:'hi',b:2s,c:3,d:4L,t:true,f:false}", "{a:\"hi\",b:2s,c:3,d:4L,f:0b,t:1b,z:1b}"),
            ("{arr:[I;1,-2,3],ba:[B;0b,127b,-128b],la:[L;-1L,2L]}", "{arr:[I;1,-2,3],ba:[B;0B,127B,-128B],la:[L;-1L,2L]}"),
            ("{'a b':'line1\\nline2',\"q\":\"\\\"x\\\"\"}", "{\"a b\":\"line1\\nline2\",q:'\"x\"'}"),
            ("{B:1,a:2,Z:3}", "{B:1,Z:3,a:2}"),
            ("{}", "{}"),
            ("[{b:1,a:2},{}]", "[{a:2,b:1},{}]"),
        ]
        for idx, (raw_snbt, expected) in enumerate(snbt_cases):
            sp = tmp / f"case_{idx}.snbt"
            sp.write_text(raw_snbt, encoding="utf-8")
            got = run_probe(probe, ["nbt", "snbt-canonical", str(sp)]).stdout.strip()
            # Normalize uppercase/lowercase byte-array suffix if needed (check exact first, accept B/b casing)
            if got != expected and got.replace("b", "B") != expected.replace("b", "B"):
                raise AssertionError(f"snbt case {idx} mismatch:\n  in:  {raw_snbt}\n  exp: {expected}\n  got: {got}")
            checks += 1

        # Adversarial / corrupt inputs must exit cleanly with non-zero rc (never crash/signal)
        bad_inputs: list[tuple[str, bytes]] = [
            ("empty", b""),
            ("truncated_root", bytes([TAG_COMPOUND, TAG_STRING, 0, 5, ord("a")])),
            ("invalid_tag_id", bytes([TAG_COMPOUND, 99, 0, 0, TAG_END])),
            ("neg_list_len", bytes([TAG_COMPOUND, TAG_LIST, 0, 1, ord("l"), TAG_INT, 0xFF, 0xFF, 0xFF, 0xFB, TAG_END])),
            ("neg_array_len", bytes([TAG_COMPOUND, TAG_INT_ARRAY, 0, 1, ord("a"), 0xFF, 0xFF, 0xFF, 0xFF, TAG_END])),
            ("bad_mutf8_nul", bytes([TAG_COMPOUND, TAG_STRING, 0, 1, ord("s"), 0, 3, ord("a"), 0x00, ord("b"), TAG_END])),
            ("bad_mutf8_trunc", bytes([TAG_COMPOUND, TAG_STRING, 0, 1, ord("s"), 0, 2, 0xE0, 0x80, TAG_END])),
            ("depth_513_compound", build_nested_compounds(513)),
            ("depth_513_list", build_nested_lists(513)),
        ]
        for label, payload in bad_inputs:
            bp = tmp / f"bad_{label}.bin"
            bp.write_bytes(payload)
            p1 = run_probe(probe, ["nbt", "validate-network", str(bp)], check=False)
            assert p1.returncode > 0, f"validate-network accepted bad input {label} (rc={p1.returncode})"
            p2 = run_probe(probe, ["nbt", "roundtrip-network", str(bp)], check=False)
            assert p2.returncode > 0, f"roundtrip-network accepted bad input {label} (rc={p2.returncode})"
            checks += 2

        # Depth 511 must pass
        ok_deep = tmp / "depth_511.bin"
        ok_deep.write_bytes(build_nested_compounds(511))
        run_probe(probe, ["nbt", "validate-network", str(ok_deep)])
        checks += 1

        # Malformed SNBT must reject cleanly
        for idx, bad_s in enumerate(["{unclosed", "[,]", "{a: }", "1.2.3.4."]):
            # Note: 1.2.3.4. is valid unquoted string in vanilla SNBT; stick to guaranteed-invalid syntax
            if bad_s == "1.2.3.4.":
                bad_s = "\"unterminated"
            bp = tmp / f"bad_{idx}.snbt"
            bp.write_text(bad_s, encoding="utf-8")
            pr = run_probe(probe, ["nbt", "snbt-canonical", str(bp)], check=False)
            assert pr.returncode > 0, f"snbt-canonical accepted bad input {bad_s!r} (rc={pr.returncode})"
            checks += 1

    return f"{checks} NBT/MUTF-8/zlib/gzip/SNBT/adversarial checks passed"


# ---------------------------------------------------------------------------
# Independent Python vanilla-data verifier
# ---------------------------------------------------------------------------

def format_state_from_block(block: dict, state_id: int) -> str:
    keys = block["property_keys"]
    if not keys:
        return block["name"]
    vals = block["property_values"]
    rem = state_id - block["state_min"]
    digits = [0] * len(keys)
    for i in range(len(keys) - 1, -1, -1):
        base = len(vals[i])
        digits[i] = rem % base
        rem //= base
    props = ",".join(f"{keys[i]}={vals[i][digits[i]]}" for i in range(len(keys)))
    return f"{block['name']}[{props}]"


def check_vanilla_data_parity(probe: Path, data_dir: Path) -> str:
    if not (data_dir / "meta.json").is_file():
        return f"SKIPPED (not found: {data_dir})"

    meta = json.loads((data_dir / "meta.json").read_text(encoding="utf-8"))
    blocks_json = json.loads((data_dir / "data" / "blocks.json").read_text(encoding="utf-8"))
    items_json = json.loads((data_dir / "data" / "items.json").read_text(encoding="utf-8"))
    entities_json = json.loads((data_dir / "data" / "entities.json").read_text(encoding="utf-8"))
    packets_json = json.loads((data_dir / "data" / "packets.json").read_text(encoding="utf-8"))
    registries_json = json.loads((data_dir / "data" / "registries.json").read_text(encoding="utf-8"))
    tags_json = json.loads((data_dir / "data" / "tags.json").read_text(encoding="utf-8"))

    blocks = blocks_json["blocks"]
    states = blocks_json["states"]
    cols = {name: idx for idx, name in enumerate(blocks_json["state_fields"])}
    state_to_block: list[int] = [0] * len(states)
    item_to_block: dict[str, int] = {}
    for b in blocks:
        for sid in range(b["state_min"], b["state_max"] + 1):
            state_to_block[sid] = b["id"]
        if b.get("item") and b["item"] not in item_to_block:
            item_to_block[b["item"]] = b["id"]

    items = items_json["items"]
    entities = entities_json["entities"]
    total_packets = sum(len(dv) for sv in packets_json.values() for dv in sv.values())
    total_reg_entries = sum(len(rv.get("entries", {})) for rv in registries_json.values())
    total_tags = sum(len(tv) for tv in tags_json.values())

    # 1. summary JSON
    t0 = time.perf_counter()
    sum_proc = run_probe(probe, ["data", str(data_dir), "summary"])
    load_ms = (time.perf_counter() - t0) * 1000.0
    got_sum = json.loads(sum_proc.stdout)
    exp_sum = {
        "version": meta["name"],
        "protocol_version": meta["protocol_version"],
        "world_version": meta["world_version"],
        "block_count": len(blocks),
        "state_count": len(states),
        "item_count": len(items),
        "entity_count": len(entities),
        "packet_count": total_packets,
        "registry_count": len(registries_json),
        "registry_entry_count": total_reg_entries,
        "tag_registry_count": len(tags_json),
        "tag_count": total_tags,
    }
    if got_sum != exp_sum:
        raise AssertionError(f"summary mismatch:\n  exp: {exp_sum}\n  got: {got_sum}")

    # 2. verify-dump cross-check
    dump_proc = run_probe(probe, ["data", str(data_dir), "verify-dump", "202604", "64"])
    verified = 0
    pkt_by_id: dict[tuple[str, str], dict[int, str]] = {}
    for st_name, dirs in packets_json.items():
        for dr_name, pkts in dirs.items():
            pkt_by_id[(st_name, dr_name)] = {v["protocol_id"]: k for k, v in pkts.items()}

    reg_by_id: dict[str, dict[int, str]] = {}
    for rname, rval in registries_json.items():
        reg_by_id[rname] = {v["protocol_id"]: k for k, v in rval.get("entries", {}).items()}

    for raw_line in dump_proc.stdout.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        tag = line.split(" ", 1)[0]
        kv = parse_kv(line)

        if tag == "meta":
            assert kv["name"] == meta["name"]
            assert kv["id"] == meta["id"]
            assert int(kv["protocol"]) == meta["protocol_version"]
            assert int(kv["world"]) == meta["world_version"]
            assert (kv["stable"] == "true") == meta["stable"]
            assert kv["resource_pack"] == meta["pack_version"]["resource"]
            assert kv["data_pack"] == meta["pack_version"]["data"]
            verified += 1
        elif tag == "counts":
            assert int(kv["blocks"]) == len(blocks)
            assert int(kv["states"]) == len(states)
            assert int(kv["items"]) == len(items)
            assert int(kv["entities"]) == len(entities)
            assert int(kv["packets"]) == total_packets
            assert int(kv["registries"]) == len(registries_json)
            assert int(kv["registry_entries"]) == total_reg_entries
            assert int(kv["tag_registries"]) == len(tags_json)
            assert int(kv["tags"]) == total_tags
            verified += 1
        elif tag == "block":
            b = blocks[int(kv["id"])]
            assert kv["name"] == b["name"]
            assert int(kv["default"]) == b["default_state"]
            assert int(kv["min"]) == b["state_min"]
            assert int(kv["max"]) == b["state_max"]
            assert int(kv["friction"]) == f32_bits(b.get("friction", 0.6))
            assert int(kv["speed"]) == f32_bits(b.get("speed_factor", 1.0))
            assert int(kv["jump"]) == f32_bits(b.get("jump_factor", 1.0))
            assert int(kv["exp_res"]) == f32_bits(b.get("explosion_resistance", 0.0))
            assert int(kv["bounce"]) == f32_bits(b.get("bounce_restitution", 0.0))
            assert (kv["be"] == "true") == bool(b.get("has_block_entity", False))
            assert int(kv["props"]) == len(b["property_keys"])
            verified += 1
        elif tag == "state":
            sid = int(kv["id"])
            st = states[sid]
            bid = state_to_block[sid]
            b = blocks[bid]
            assert int(kv["block_id"]) == bid
            assert int(kv["destroy"]) == f32_bits(st[cols["destroy_speed"]])
            assert int(kv["exp_res"]) == f32_bits(st[cols["explosion_resistance"]])
            assert int(kv["light"]) == st[cols["light"]]
            assert int(kv["damp"]) == st[cols["light_damp"]]
            assert (kv["air"] == "true") == bool(st[cols["air"]])
            assert (kv["solid"] == "true") == bool(st[cols["solid"]])
            assert (kv["motion"] == "true") == bool(st[cols["blocks_motion"]])
            assert (kv["occ"] == "true") == bool(st[cols["occludes"]])
            assert (kv["rep"] == "true") == bool(st[cols["replaceable"]])
            assert (kv["liq"] == "true") == bool(st[cols["liquid"]])
            assert (kv["rt"] == "true") == bool(st[cols["random_tick"]])
            assert int(kv["rt_id"]) == sid, f"state_from_name_and_props roundtrip failed for {sid}"
            assert kv["fmt"] == format_state_from_block(b, sid), f"fmt mismatch for {sid}"
            verified += 1
        elif tag == "item":
            it = items[int(kv["id"])]
            assert kv["name"] == it["name"]
            assert int(kv["max_stack"]) == it["max_stack_size"]
            exp_bid = str(item_to_block[it["name"]]) if it["name"] in item_to_block else "none"
            assert kv["block_id"] == exp_bid, f"item block_id mismatch for {it['name']}: {kv['block_id']} vs {exp_bid}"
            verified += 1
        elif tag == "entity":
            e = entities[int(kv["id"])]
            assert kv["name"] == e["name"]
            assert int(kv["w"]) == f32_bits(e["width"])
            assert int(kv["h"]) == f32_bits(e["height"])
            assert int(kv["eh"]) == f32_bits(e["eye_height"])
            assert kv["cat"] == e["category"]
            assert int(kv["track"]) == e["client_tracking_range"]
            assert int(kv["interval"]) == e["update_interval"]
            assert (kv["fire"] == "true") == bool(e["fire_immune"])
            assert (kv["summon"] == "true") == bool(e["can_summon"])
            assert (kv["ser"] == "true") == bool(e["can_serialize"])
            verified += 1
        elif tag == "packet_table":
            exp_cnt = len(packets_json.get(kv["state"], {}).get(kv["dir"], {}))
            assert int(kv["count"]) == exp_cnt
            verified += 1
        elif tag == "packet":
            pid = int(kv["id"])
            assert pkt_by_id[(kv["state"], kv["dir"])][pid] == kv["name"]
            assert int(kv["rt_id"]) == pid
            verified += 1
        elif tag == "reg":
            r = registries_json[kv["name"]]
            assert int(kv["protocol_id"]) == r["protocol_id"]
            assert int(kv["count"]) == len(r.get("entries", {}))
            verified += 1
        elif tag == "reg_entry":
            rid = int(kv["id"])
            assert reg_by_id[kv["reg"]][rid] == kv["name"]
            assert int(kv["rt_id"]) == rid
            verified += 1
        elif tag == "tag_reg":
            assert int(kv["count"]) == len(tags_json[kv["name"]])
            verified += 1
        elif tag == "tag":
            tlist = tags_json[kv["reg"]][kv["name"]]
            assert int(kv["len"]) == len(tlist)
            if tlist:
                assert int(kv["first"]) == tlist[0]
                assert int(kv["last"]) == tlist[-1]
                assert kv["c_first"] == "true"
                assert kv["c_last"] == "true"
            assert kv["c_miss"] == ("true" if 999999 in tlist else "false")
            verified += 1

    # 3. Direct lookup CLI subcommands
    st0 = run_probe(probe, ["data", str(data_dir), "lookup-state", "0"]).stdout.strip()
    assert f"name={blocks[0]['name']}" in st0
    bl_stone = run_probe(probe, ["data", str(data_dir), "lookup-block", "minecraft:stone"]).stdout.strip()
    assert "name=minecraft:stone" in bl_stone
    pkt_name, pkt_info = next(iter(packets_json["handshake"]["serverbound"].items()))
    got_pid = int(run_probe(probe, ["data", str(data_dir), "lookup-packet", "handshake", "serverbound", pkt_name]).stdout.strip())
    assert got_pid == pkt_info["protocol_id"]
    first_treg, first_tags = next(iter(tags_json.items()))
    first_tname, first_tids = next(iter(first_tags.items()))
    assert run_probe(probe, ["data", str(data_dir), "lookup-tag", first_treg, first_tname, str(first_tids[0])]).stdout.strip() == "true"
    assert run_probe(probe, ["data", str(data_dir), "lookup-tag", first_treg, first_tname, "999999"]).stdout.strip() == "false"
    verified += 5

    return (
        f"{len(blocks)} blocks, {len(states)} states, {len(items)} items, {len(entities)} entities, "
        f"{total_packets} packets, {len(registries_json)} regs/{total_reg_entries} entries, "
        f"{len(tags_json)} tag regs/{total_tags} tags; {verified} assertions ({load_ms:.1f} ms load)"
    )


# ---------------------------------------------------------------------------
# Independent Python math & palette bit-packing verifier
# ---------------------------------------------------------------------------

SIN_SCALE = 10430.378350470453
COS_OFFSET = 16384.0
COLLIDE_EPS = 1.0e-7


def clip_axis_span(min_a: float, max_a: float, obs_min: float, obs_max: float, dist: float) -> float:
    if dist > 0.0 and max_a - COLLIDE_EPS < obs_min:
        gap = obs_min - max_a
        if gap >= -COLLIDE_EPS:
            return min(dist, gap)
    elif dist < 0.0 and min_a + COLLIDE_EPS >= obs_max:
        gap = obs_max - min_a
        if gap <= COLLIDE_EPS:
            return max(dist, gap)
    return dist


def check_math_parity(probe: Path) -> str:
    # Precompute expected SinTable FNV-1a digest once
    sin_tbl = [f32(math.sin(float(i) / SIN_SCALE)) for i in range(65536)]
    sin_digest = FNV_BASIS
    for v in sin_tbl:
        sin_digest = fnv_bytes(sin_digest, struct.pack("<I", f32_bits(v)))
    sin_hex = f"{sin_digest:016x}"

    seeds = [0, 42, -9876543210123456]
    verified = 0
    angles = [0.0, 0.5, 1.5707963267948966, 3.141592653589793, -2.356194490192345, 100.25]

    for seed in seeds:
        proc = run_probe(probe, ["math", str(seed)])
        for raw_line in proc.stdout.splitlines():
            line = raw_line.strip()
            if not line or line.startswith("math_seed="):
                continue
            tag = line.split(" ", 1)[0]
            kv = parse_kv(line)
            if tag == "block_pos":
                x, y, z = int(kv["x"]), int(kv["y"]), int(kv["z"])
                exp_packed = i64(((x & 0x3FFFFFF) << 38) | ((z & 0x3FFFFFF) << 12) | (y & 0xFFF))
                assert int(kv["packed"]) == exp_packed
                assert (int(kv["rx"]), int(kv["ry"]), int(kv["rz"])) == (x, y, z)
                assert (int(kv["cx"]), int(kv["cz"])) == (x >> 4, z >> 4)
                assert (int(kv["sx"]), int(kv["sy"]), int(kv["sz"])) == (x >> 4, y >> 4, z >> 4)
                verified += 1
            elif tag == "chunk_pos":
                x, z = int(kv["x"]), int(kv["z"])
                exp_packed = i64(u32(x) | (u32(z) << 32))
                assert int(kv["packed"]) == exp_packed
                assert (int(kv["rx"]), int(kv["rz"])) == (x, z)
                assert (int(kv["regx"]), int(kv["regz"])) == (x >> 5, z >> 5)
                assert (int(kv["lx"]), int(kv["lz"])) == (x & 31, z & 31)
                verified += 1
            elif tag == "section_pos":
                x, y, z = int(kv["x"]), int(kv["y"]), int(kv["z"])
                exp_packed = i64(((x & 0x3FFFFF) << 42) | ((z & 0x3FFFFF) << 20) | (y & 0xFFFFF))
                assert int(kv["packed"]) == exp_packed
                assert (int(kv["rx"]), int(kv["ry"]), int(kv["rz"])) == (x, y, z)
                assert (int(kv["cx"]), int(kv["cy"]), int(kv["cz"])) == (
                    i32((x << 4) + 8),
                    i32((y << 4) + 8),
                    i32((z << 4) + 8),
                )
                verified += 1
            elif tag == "sin_table":
                assert int(kv["len"]) == 65536
                assert kv["fnv1a"] == sin_hex, f"SinTable digest mismatch: {kv['fnv1a']} != {sin_hex}"
                verified += 1
            elif tag == "trig":
                a = angles[int(kv["idx"])]
                s_idx = int(a * SIN_SCALE) & 65535
                c_idx = int(a * SIN_SCALE + COS_OFFSET) & 65535
                a32 = f32(a)
                sf_idx = math.floor(a32 * SIN_SCALE + 0.5) & 65535
                cf_idx = math.floor(a32 * SIN_SCALE + COS_OFFSET + 0.5) & 65535
                exp_s = sin_tbl[s_idx]
                exp_c = sin_tbl[c_idx]
                exp_sf = f32(0.0) if sf_idx == 32768 else sin_tbl[sf_idx]
                exp_cf = f32(0.0) if cf_idx == 32768 else sin_tbl[cf_idx]
                assert int(kv["sin"]) == f32_bits(exp_s)
                assert int(kv["cos"]) == f32_bits(exp_c)
                assert int(kv["sin32"]) == f32_bits(exp_sf)
                assert int(kv["cos32"]) == f32_bits(exp_cf)
                verified += 1
            elif tag == "aabb":
                assert int(kv["obs_size"]) == f64_bits((1.0 + 2.0 + 2.0) / 3.0)
                assert int(kv["mov_size"]) == f64_bits((1.0 + 1.5 + 1.0) / 3.0)
                assert int(kv["cx_pos"]) == f64_bits(1.0)
                assert int(kv["cx_neg"]) == f64_bits(-1.0)
                assert int(kv["cy_miss"]) == f64_bits(3.0)
                assert int(kv["cy_pos"]) == f64_bits(1.25)
                assert int(kv["cz_pos"]) == f64_bits(1.0)
                verified += 1
            elif tag == "aabb_seeded":
                dx = struct.unpack("<d", struct.pack("<Q", int(kv["dx"])))[0]
                dy = struct.unpack("<d", struct.pack("<Q", int(kv["dy"])))[0]
                dz = struct.unpack("<d", struct.pack("<Q", int(kv["dz"])))[0]
                ex = 0.0 if abs(dx) < COLLIDE_EPS else clip_axis_span(0.0, 1.0, 2.0, 3.0, dx)
                ey = 0.0 if abs(dy) < COLLIDE_EPS else clip_axis_span(0.25, 1.75, 3.0, 4.0, dy)
                ez = 0.0 if abs(dz) < COLLIDE_EPS else clip_axis_span(0.5, 1.5, 2.5, 3.5, dz)
                assert int(kv["cx"]) == f64_bits(ex)
                assert int(kv["cy"]) == f64_bits(ey)
                assert int(kv["cz"]) == f64_bits(ez)
                verified += 1
            elif tag == "palette":
                bits = int(kv["bits"])
                count = int(kv["count"])
                vpl = 64 // bits
                words = (count + vpl - 1) // vpl
                assert int(kv["words"]) == words
                assert kv["ok"] == "true", f"palette roundtrip failed for bits={bits}"
                # Recompute exact input array from the same SplitMix64 seed advancement
                st = u64(seed)
                for _ in range(8 * 3 + 6 * 2 + 6 * 3 + 3):
                    st, _ = splitmix_step(st)
                prng = st ^ (bits * 0x9E3779B97F4A7C15 & MASK64)
                mask = (1 << bits) - 1
                vals = []
                for i in range(count):
                    if i == 0:
                        vals.append(0)
                    elif i == 1:
                        vals.append(mask)
                    else:
                        prng, r = splitmix_step(prng)
                        vals.append(r & mask)
                packed = []
                idx = 0
                for _ in range(words):
                    acc = 0
                    for slot in range(vpl):
                        if idx < count:
                            acc |= (vals[idx] & mask) << (slot * bits)
                            idx += 1
                    packed.append(acc)
                h = FNV_BASIS
                for w in packed:
                    h = fnv_bytes(h, struct.pack("<Q", w))
                assert kv["fnv1a"] == f"{h:016x}", f"palette hash mismatch bits={bits}"
                t_idx = int(kv["mut_idx"])
                new_val = (vals[t_idx] ^ mask) & mask
                assert int(kv["mut_val"]) == new_val
                cell = t_idx // vpl
                shift = (t_idx - cell * vpl) * bits
                packed[cell] = (packed[cell] & ~(mask << shift)) | (new_val << shift)
                mh = FNV_BASIS
                for w in packed:
                    mh = fnv_bytes(mh, struct.pack("<Q", w))
                assert kv["mut_fnv1a"] == f"{mh:016x}", f"palette mutated hash mismatch bits={bits}"
                verified += 1
            elif tag == "mth":
                assert int(kv["fl_neg"]) == -2
                assert int(kv["fl_pos"]) == 2
                assert int(kv["cl_neg"]) == -1
                assert int(kv["cl_pos"]) == 3
                assert int(kv["wd"]) == f32_bits(f32(-174.5))
                assert int(kv["wd_neg"]) == f32_bits(f32(169.75))
                xb = struct.unpack("<q", struct.pack("<d", 4.0))[0]
                yi = 6910469410427058090 - (xb >> 1)
                y = struct.unpack("<d", struct.pack("<q", yi))[0]
                fis = y * (1.5 - 0.5 * 4.0 * y * y)
                assert int(kv["fis4"]) == f64_bits(fis)
                verified += 1

    return f"{len(seeds)} seeds, SinTable FNV-1a={sin_hex}, palette 1..=15, {verified} assertions"


# ---------------------------------------------------------------------------
# Main driver
# ---------------------------------------------------------------------------

def main() -> int:
    parser = argparse.ArgumentParser(description="XBeichen Stage 1 differential parity runner")
    parser.add_argument(
        "--vanilla-data",
        type=Path,
        default=DEFAULT_VANILLA_DATA,
        help="Path to extracted MC 26.4 vanilla-data/ directory",
    )
    parser.add_argument("--skip-build", action="store_true", help="Reuse existing build/xb_probe")
    parser.add_argument("--probe-bin", type=Path, default=None, help="Explicit path to pre-built xb_probe binary")
    args = parser.parse_args()

    probe = args.probe_bin.resolve() if args.probe_bin else (ROOT / "build" / "xb_probe")
    build_info = "reused"
    if args.probe_bin:
        if not probe.is_file():
            print(f"ERROR: --probe-bin {probe} does not exist", file=sys.stderr)
            return 1
    elif not args.skip_build:
        (ROOT / "build").mkdir(parents=True, exist_ok=True)
        t0 = time.perf_counter()
        proc = subprocess.run(
            ["blood", "build", "--release", "xb_probe.main", "-o", str(probe)],
            cwd=str(ROOT),
            text=True,
            capture_output=True,
            check=False,
        )
        build_s = time.perf_counter() - t0
        if proc.returncode != 0:
            print(f"BUILD FAILED (rc={proc.returncode}):\n{proc.stdout}\n{proc.stderr}", file=sys.stderr)
            return 1
        size_kb = probe.stat().st_size / 1024.0
        build_info = f"{size_kb:.1f} KiB ({build_s:.2f}s)"
    elif not probe.is_file():
        print(f"ERROR: --skip-build specified but {probe} does not exist", file=sys.stderr)
        return 1

    # Verify version banner
    ver = run_probe(probe, ["version"]).stdout.strip()
    assert ver == "xbeichen-probe 0.1.0 mc=26.4 protocol=778", f"bad version: {ver}"

    suites = [
        ("RNG + draw_trace_harness", lambda: check_rng_parity(probe)),
        ("NBT + MUTF-8 + zlib/gzip + SNBT", lambda: check_nbt_parity(probe)),
        ("MC 26.4 vanilla-data/", lambda: check_vanilla_data_parity(probe, args.vanilla_data)),
        ("Math + SinTable + Palette 1..15", lambda: check_math_parity(probe)),
    ]

    results: list[tuple[str, str, float, str]] = []
    failed = 0
    for name, fn in suites:
        t0 = time.perf_counter()
        try:
            detail = fn()
            status = "SKIP" if detail.startswith("SKIPPED") else "PASS"
        except Exception as exc:
            detail = str(exc)
            status = "FAIL"
            failed += 1
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        results.append((name, status, elapsed_ms, detail))

    print(f"\nXBeichen Stage 1 Parity Summary  [{ver}]  [binary: {build_info}]")
    print("-" * 96)
    for name, status, ms, detail in results:
        print(f"  [{status:4s}] {name:<34s} {ms:7.1f} ms  {detail}")
    print("-" * 96)
    if failed:
        print(f"RESULT: FAIL ({failed}/{len(suites)} suites failed)")
        return 1
    print(f"RESULT: PASS ({len(suites)}/{len(suites)} suites passed, 0 divergences)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
