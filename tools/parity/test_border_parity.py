#!/usr/bin/env python3
"""Compare vanilla world borders with beichen's `WorldBorderState`, case by case.

Each case is one border history. The oracle is `VanillaBorderOracle.java`, which runs vanilla's own `WorldBorder`
(`applyInitialSettings`, the setters, `lerpSizeBetween`, `tick`) and reads it back; the probe is `parity-probe border`,
which replays the same case on `beichen_world::border`. A case is:

- `init`: a `WorldBorder.Settings` record: centre, damage per block, safe zone, warning blocks and time, size, and a
  lerp (`lerp_time` ticks towards `lerp_target`; 0 is static). Applied as `applyInitialSettings` (WorldBorder).
- `ops`: a centre move, a size set, a lerp `lerpSizeBetween(from, to, ticks)`, `tick` steps (which run mid-lerp, so the
  moving extent's `previousSize` shows), safe zone, damage, warning blocks and time, the absolute max size.
- `queries`: every `isWithinBounds` overload (BlockPos, ChunkPos, Vec3, AABB, doubles and the margin form),
  `clampToBounds` (BlockPos and doubles), `clampVec3ToBound`, `getDistanceToBorder`, `isInsideCloseToBorder`,
  `getCollisionShape` membership of a point, and the border damage of a player at a point (LivingEntity).

After every op the harness compares the walls (`getMinX/MaxX/MinZ/MaxZ` at partial tick 0), `getSize`,
`getLerpSpeed`, `getLerpTarget`, `getLerpTime` and `getStatus`, and the packets the op sends
(PlayerList): the centre, size, lerp, warning delay and warning distance packets with their fields.
Doubles are compared as their IEEE bits.

    tools/parity/test_border_parity.py --count 300 --seed 7

The report gives pass/total cases and the mismatch counts per line kind; exit status is 1 on any difference.
"""
import argparse
import json
import math
import random
import struct
from pathlib import Path

try:
    from . import oracle_harness as oracle
    from . import pin
except ImportError:
    import oracle_harness as oracle
    import pin

# WorldBorder.CLAMP_EPSILON (WorldBorder, :94) and the default absoluteMaxSize (WorldBorder).
EPS = 9.999999747378752E-6
ABS_MAX = 29999984
MAX_CENTER = 2.9999984E7
SIZES = [0.0, 1e-6, 0.5, 1.0, 2.0, 5.0, 16.0, 100.0, 1000.0, 29999984.0, 59999968.0, 3.0e7, 6.0e7]
PACKET_KINDS = ('center', 'size', 'lerp', 'warn_delay', 'warn_distance')


def hexd(value):
    """A double as the `0x…` hex string of its IEEE bits, the oracle's and the probe's input form."""
    return '0x%016x' % struct.unpack('>Q', struct.pack('>d', float(value)))[0]


def size(rng):
    if rng.random() < 0.4:
        return rng.choice(SIZES)
    return rng.uniform(0.0, 6e7)


def center(rng):
    roll = rng.random()
    if roll < 0.2:
        return 0.0
    if roll < 0.4:
        return float(rng.randint(-64, 64))
    if roll < 0.7:
        return float(rng.randint(-int(MAX_CENTER), int(MAX_CENTER)))
    return rng.uniform(-MAX_CENTER, MAX_CENTER)


def lerp_ticks(rng):
    roll = rng.random()
    if roll < 0.1:
        return 0
    if roll < 0.2:
        return rng.randint(1, 3)
    if roll < 0.35:
        return 40
    return rng.randint(1, 2000)


def op(rng, approx):
    """One random op; `approx` is the rough (centre, half size) so the queries stay near the walls."""
    kind = rng.choice(['tick', 'tick', 'tick', 'center', 'size', 'lerp', 'lerp', 'safe', 'damage',
                       'warn_blocks', 'warn_time', 'abs_max'])
    if kind == 'tick':
        return {'op': 'tick', 'n': rng.choice([1, 1, 2, 5, 17, rng.randint(1, 400)])}
    if kind == 'center':
        return {'op': 'center', 'x': hexd(center(rng)), 'z': hexd(center(rng))}
    if kind == 'size':
        return {'op': 'size', 'v': hexd(size(rng))}
    if kind == 'lerp':
        return {'op': 'lerp', 'from': hexd(size(rng)), 'to': hexd(size(rng)), 'ticks': lerp_ticks(rng)}
    if kind == 'safe':
        return {'op': 'safe', 'v': hexd(rng.choice([0.0, 5.0, rng.uniform(0.0, 50.0)]))}
    if kind == 'damage':
        return {'op': 'damage', 'v': hexd(rng.choice([0.0, 0.2, 1.0, rng.uniform(0.0, 3.0)]))}
    if kind == 'warn_blocks':
        return {'op': 'warn_blocks', 'v': rng.randint(0, 50)}
    if kind == 'warn_time':
        return {'op': 'warn_time', 'v': rng.randint(0, 1000)}
    return {'op': 'abs_max', 'v': rng.choice([ABS_MAX, 1000, 500000, rng.randint(1, ABS_MAX)])}


def near(rng, base):
    """A value at or just beside a wall: the edges where a half-open or epsilon test differs."""
    return base + rng.choice([0.0, -1.0, 1.0, -0.5, 0.5, -EPS, EPS, -1e-9, 1e-9, -0.3, 0.3, -2.0, 2.0])


def queries(rng, cx, cz, half):
    walls = [cx - half, cx + half, cz - half, cz + half, -ABS_MAX, ABS_MAX]
    out = []
    for _ in range(26):
        kind = rng.choice(['bpos', 'cpos', 'vec', 'aabb', 'xz', 'xzm', 'clampb', 'clampd', 'clampv', 'dist', 'close',
                           'collide', 'dmg'])
        w = rng.choice(walls)
        x = near(rng, w) if rng.random() < 0.7 else rng.uniform(-6e7, 6e7)
        z = near(rng, rng.choice(walls)) if rng.random() < 0.7 else rng.uniform(-6e7, 6e7)
        if kind == 'bpos':
            out.append({'q': kind, 'x': math.floor(x), 'y': rng.randint(-64, 320), 'z': math.floor(z)})
        elif kind == 'cpos':
            out.append({'q': kind, 'x': math.floor(x) >> 4, 'z': math.floor(z) >> 4})
        elif kind == 'aabb':
            x2 = near(rng, rng.choice(walls))
            z2 = near(rng, rng.choice(walls))
            out.append({'q': kind, 'x0': hexd(min(x, x2)), 'z0': hexd(min(z, z2)), 'x1': hexd(max(x, x2)),
                        'z1': hexd(max(z, z2))})
        elif kind == 'xzm':
            out.append({'q': kind, 'x': hexd(x), 'z': hexd(z), 'm': hexd(rng.choice([0.0, 0.5, 1.0, 2.5, 30.0]))})
        elif kind in ('clampb', 'clampd', 'clampv'):
            y = rng.uniform(-64.0, 320.0)
            if kind == 'clampb':
                out.append({'q': kind, 'x': math.floor(x), 'y': math.floor(y), 'z': math.floor(z)})
            else:
                out.append({'q': kind, 'x': hexd(x), 'y': hexd(y), 'z': hexd(z)})
        elif kind == 'close':
            out.append({'q': kind, 'x': hexd(x), 'z': hexd(z), 'hw': hexd(rng.choice([0.3, 0.5, 1.0, 2.0, 4.0]))})
        elif kind == 'dmg':
            out.append({'q': kind, 'x': hexd(near(rng, rng.choice(walls)) + rng.uniform(-12.0, 12.0)),
                        'z': hexd(z)})
        elif kind == 'collide':
            out.append({'q': kind, 'x': hexd(x), 'z': hexd(z)})
        elif kind == 'vec':
            out.append({'q': kind, 'x': hexd(x), 'y': hexd(rng.uniform(-64.0, 320.0)), 'z': hexd(z)})
        elif kind == 'dist':
            out.append({'q': kind, 'x': hexd(x), 'z': hexd(z)})
        else:
            out.append({'q': 'xz', 'x': hexd(x), 'z': hexd(z)})
    return out


def case(rng):
    cx, cz, half = center(rng), center(rng), size(rng) / 2.0
    init = {
        'cx': hexd(cx), 'cz': hexd(cz),
        'dpb': hexd(rng.choice([0.0, 0.2, 1.0, rng.uniform(0.0, 3.0)])),
        'safe': hexd(rng.choice([0.0, 5.0, rng.uniform(0.0, 50.0)])),
        'wb': rng.randint(0, 50), 'wt': rng.randint(0, 1000),
        'size': hexd(half * 2.0), 'lerp_time': lerp_ticks(rng) if rng.random() < 0.6 else 0,
        'lerp_target': hexd(size(rng)),
    }
    ops = [op(rng, (cx, half)) for _ in range(rng.randint(0, 7))]
    return {'init': init, 'ops': ops, 'queries': queries(rng, cx, cz, half)}


def generate(count, seed):
    rng = random.Random(seed)
    return [case(rng) for _ in range(count)]


def line_kind(line):
    return line.split(' ', 1)[0] if line else ''


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=300, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/border-parity)')
    args = parser.parse_args()
    generated = generate(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / 'border-parity'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('border-parity', 'VanillaBorderOracle', 'border', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaBorderOracle / parity-probe border (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    kinds = {}
    for a, b in zip(left, right):
        for x, y in zip(a, b):
            if x != y:
                kinds[line_kind(x)] = kinds.get(line_kind(x), 0) + 1
    if kinds:
        print('mismatching lines by kind: ' + ', '.join(f'{k}={v}' for k, v in sorted(kinds.items())))
    passed = len(generated) - len(differing)
    print(f'{passed}/{len(generated)} compared cases match ({len(differing)} behaviour mismatches, '
          f'{sum(1 for c in left if c and c[0].startswith("error"))} oracle errors, '
          f'{sum(1 for c in right if c and c[0].startswith("error"))} probe errors)')
    return 1 if differing else 0


if __name__ == '__main__':
    raise SystemExit(main())
