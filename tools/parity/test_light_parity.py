#!/usr/bin/env python3
"""Compare beichen's light engine with vanilla 26.3's, case by case.

Each case is one dimension (overworld / nether / end height range + sky flag), a
3x3 terrain grid generated from one recipe (flat ground, caves, overhangs, water,
leaves, lit shafts), and an op sequence: `init` (vanilla `initializeLight` +
`lightChunk` collapsed, sometimes as a stored-light chunk), `set`/`batch` edits
(`LevelChunk.setBlockState`'s light hooks), `check`, `run`, `unload` + reload
(`updateChunkStatus`), plus `dump`/`cells` readers. The oracle is
`VanillaLightOracle.java`: the real `LevelLightEngine`/`BlockLightEngine`/
`SkyLightEngine` over a headless chunk grid; the probe is `parity-probe light`
driving `mc_world::light::LevelLightEngine`. After every op both print the
light-update packet rows (`upd`: per-layer section fingerprints), a
`getLightValue` fingerprint of the touched columns (`cells`), and raw section
dumps (`dump`), so the outputs diff byte for byte.

    tools/parity/test_light_parity.py --count 200 --seed 7

The report gives match/total; exit status is 1 on any difference.
`LIGHT_PARITY_VERBOSE=1` makes both sides dump full 2048-byte layer hex instead
of fingerprints (huge output, for debugging one case).
"""
import argparse
import json
import random
from pathlib import Path

try:
    from . import oracle_harness as oracle
    from . import pin
except ImportError:
    import oracle_harness as oracle
    import pin

# Dimension shapes from dimension_type/*.json: (min_y, height, has_skylight).
DIMENSIONS = {
    'overworld': (-64, 384, True),
    'the_nether': (0, 256, False),
    'the_end': (0, 256, True),
}

GRASS, GROUND, MIN_Y = 60, 56, -64


def default_states(facts):
    """The block names the recipes use, resolved to release state ids."""
    names = [
        'minecraft:air', 'minecraft:stone', 'minecraft:dirt', 'minecraft:grass_block',
        'minecraft:water', 'minecraft:oak_log', 'minecraft:oak_leaves', 'minecraft:glass',
        'minecraft:torch', 'minecraft:glowstone', 'minecraft:lava', 'minecraft:netherrack',
        'minecraft:end_stone', 'minecraft:obsidian', 'minecraft:sand', 'minecraft:gravel',
        'minecraft:oak_planks', 'minecraft:snow', 'minecraft:ice', 'minecraft:magma_block',
        'minecraft:sea_lantern', 'minecraft:bedrock', 'minecraft:deepslate',
        'minecraft:tinted_glass', 'minecraft:glass_pane', 'minecraft:white_stained_glass',
        'minecraft:iron_bars',
    ]
    missing = [n for n in names if n not in facts['defaults']]
    if missing:
        raise SystemExit(f'facts.json lacks defaults for {missing}')
    return {n: facts['defaults'][n] for n in names}


def box(x0, y0, z0, x1, y1, z1, state):
    return [x0, y0, z0, x1, y1, z1, state]


def flat_fills(rng, st):
    fills = []
    fills.append(box(0, MIN_Y + 1, 0, 15, GROUND - 1, 15, st['minecraft:stone']))
    fills.append(box(0, GROUND, 0, 15, GROUND, 15, st['minecraft:dirt']))
    fills.append(box(0, GRASS, 0, 15, GRASS, 15, st['minecraft:grass_block']))
    fills.append(box(0, MIN_Y, 0, 15, MIN_Y, 15, st['minecraft:bedrock']))
    return fills


def cave_fills(rng, st):
    fills = flat_fills(rng, st)
    # A winding air cavity under the surface.
    cx, cy, cz = rng.randint(4, 10), rng.randint(-40, 20), rng.randint(4, 10)
    for _ in range(rng.randint(3, 6)):
        r = rng.randint(1, 3)
        fills.append(box(max(0, cx - r), max(MIN_Y + 1, cy - r), max(0, cz - r),
                         min(15, cx + r), min(GRASS - 1, cy + r), min(15, cz + r), st['minecraft:air']))
        cx = max(1, min(14, cx + rng.randint(-3, 3)))
        cy = max(MIN_Y + 2, min(GRASS - 2, cy + rng.randint(-4, 4)))
        cz = max(1, min(14, cz + rng.randint(-3, 3)))
    return fills


def overhang_fills(rng, st):
    fills = flat_fills(rng, st)
    # A ledge sticking out over air: a sky-shadow shape.
    y = GRASS + rng.randint(3, 8)
    x0 = rng.randint(0, 6)
    z0 = rng.randint(0, 10)
    fills.append(box(x0, y, z0, min(15, x0 + rng.randint(5, 9)), y, min(15, z0 + rng.randint(3, 5)),
                     st['minecraft:stone']))
    return fills


def water_fills(rng, st):
    fills = flat_fills(rng, st)
    # A pond dug into the ground with water at the bottom.
    x0, z0 = rng.randint(0, 8), rng.randint(0, 8)
    w = rng.randint(3, 6)
    fills.append(box(x0, GRASS - 2, z0, min(15, x0 + w), GRASS, min(15, z0 + w), st['minecraft:air']))
    fills.append(box(x0, GRASS - 2, z0, min(15, x0 + w), GRASS - 1, min(15, z0 + w), st['minecraft:water']))
    return fills


def leaves_fills(rng, st):
    fills = flat_fills(rng, st)
    # A few small trees: trunk + canopy (light filtering through leaves).
    for _ in range(rng.randint(1, 3)):
        x, z = rng.randint(2, 13), rng.randint(2, 13)
        h = rng.randint(4, 6)
        fills.append(box(x, GRASS + 1, z, x, GRASS + h, z, st['minecraft:oak_log']))
        fills.append(box(max(0, x - 2), GRASS + h - 1, max(0, z - 2),
                         min(15, x + 2), GRASS + h, min(15, z + 2), st['minecraft:oak_leaves']))
        fills.append(box(max(0, x - 1), GRASS + h + 1, max(0, z - 1),
                         min(15, x + 1), GRASS + h + 1, min(15, z + 1), st['minecraft:oak_leaves']))
    return fills


def glass_roof_fills(rng, st):
    fills = flat_fills(rng, st)
    # Translucent roof patches over the surface: glass, tinted glass, panes,
    # stained glass, bars and leaves (TransparentBlock, TintedGlassBlock,
    # CrossCollisionBlock, IronBarsBlock and LeavesBlock light overrides).
    kinds = ['minecraft:glass', 'minecraft:tinted_glass', 'minecraft:glass_pane',
             'minecraft:white_stained_glass', 'minecraft:iron_bars', 'minecraft:oak_leaves']
    y = GRASS + rng.randint(2, 5)
    for _ in range(rng.randint(2, 4)):
        x0, z0 = rng.randint(0, 10), rng.randint(0, 10)
        fills.append(box(x0, y, z0, min(15, x0 + rng.randint(2, 5)), y, min(15, z0 + rng.randint(2, 5)),
                         st[rng.choice(kinds)]))
    # A one-wide shaft of one translucent kind under the roof.
    x, z = rng.randint(2, 13), rng.randint(2, 13)
    fills.append(box(x, GRASS + 1, z, x, GRASS + 3, z, st[rng.choice(kinds)]))
    return fills


def shaft_fills(rng, st):
    fills = flat_fills(rng, st)
    # A vertical 1x1 shaft from the surface down, lit by emitters inside.
    x, z = rng.randint(2, 13), rng.randint(2, 13)
    bottom = rng.randint(MIN_Y + 8, 0)
    fills.append(box(x, bottom, z, x, GRASS, z, st['minecraft:air']))
    y = bottom
    while y < GRASS - 4:
        # Place the emitter against the wall, then re-clear the shaft cell.
        fills.append(box(max(0, x - 1), y, z, x, y, z, st['minecraft:glowstone']))
        fills.append(box(x, y, z, x, y, z, st['minecraft:air']))
        y += rng.randint(4, 10)
    fills.append(box(x, bottom - 1, z, x, bottom - 1, z, st['minecraft:glowstone']))
    return fills


def nether_fills(rng, st):
    fills = [box(0, 0, 0, 15, 2, 15, st['minecraft:bedrock']),
             box(0, 3, 0, 15, 30, 15, st['minecraft:netherrack']),
             box(0, 28, 0, 15, 30, 15, st['minecraft:lava']),
             box(0, 120, 0, 15, 126, 15, st['minecraft:netherrack']),
             box(0, 127, 0, 15, 127, 15, st['minecraft:bedrock'])]
    for _ in range(rng.randint(1, 4)):
        x, z = rng.randint(0, 13), rng.randint(0, 13)
        fills.append(box(x, rng.randint(6, 25), z, min(15, x + rng.randint(1, 2)), 30,
                         min(15, z + rng.randint(1, 2)), st['minecraft:air']))
    if rng.random() < 0.6:
        x, y, z = rng.randint(0, 15), rng.randint(31, 60), rng.randint(0, 15)
        fills.append(box(x, y, z, x, y, z, rng.choice([st['minecraft:glowstone'], st['minecraft:magma_block']])))
    return fills


def end_fills(rng, st):
    fills = [box(0, 55, 0, 15, 70, 15, st['minecraft:end_stone'])]
    for _ in range(rng.randint(1, 3)):
        x, z = rng.randint(2, 13), rng.randint(2, 13)
        h = rng.randint(4, 20)
        fills.append(box(x, 71, z, x, 71 + h, z, st['minecraft:obsidian']))
    return fills


RECIPES = {
    'overworld': [
        ('flat', flat_fills, 1),
        ('caves', cave_fills, 3),
        ('overhang', overhang_fills, 3),
        ('water', water_fills, 2),
        ('leaves', leaves_fills, 3),
        ('glass_roof', glass_roof_fills, 3),
        ('shaft', shaft_fills, 2),
        ('empty', lambda rng, st: [], 1),
    ],
    'the_nether': [('nether', nether_fills, 1)],
    'the_end': [('end', end_fills, 1)],
}

# Blocks `set` writes pick from: emitters, occluders, translucent, fluids, air.
SET_BLOCKS = [
    'minecraft:stone', 'minecraft:dirt', 'minecraft:glass', 'minecraft:oak_leaves',
    'minecraft:tinted_glass', 'minecraft:glass_pane', 'minecraft:white_stained_glass',
    'minecraft:iron_bars',
    'minecraft:water', 'minecraft:ice', 'minecraft:torch', 'minecraft:glowstone',
    'minecraft:sea_lantern', 'minecraft:magma_block', 'minecraft:lava', 'minecraft:snow',
    'minecraft:oak_planks', 'minecraft:air', 'minecraft:air', 'minecraft:air',
    'minecraft:air', 'minecraft:air', 'minecraft:air',
]


def random_light_row(rng, n_bytes=2048):
    """A stored NBT layer: mostly zero with a few lit cells."""
    data = bytearray(n_bytes)
    for _ in range(rng.randint(0, 40)):
        i = rng.randrange(n_bytes)
        data[i] = rng.randint(0, 0xFF)
    return data.hex()


def stored_light(rng, min_sec, sec_count, sky):
    """`light` rows for a stored chunk: a couple of content sections."""
    rows = {}
    for _ in range(rng.randint(1, 3)):
        sy = rng.randint(min_sec, min_sec + sec_count - 1)
        rows[str(sy)] = [
            random_light_row(rng) if sky and rng.random() < 0.8 else '-',
            random_light_row(rng) if rng.random() < 0.8 else '-',
        ]
    return rows


def case(rng, st, dim, named=None):
    min_y, height, sky = DIMENSIONS[dim]
    min_sec = min_y >> 4
    sec_count = height // 16
    recipes = RECIPES[dim]
    names, weights = [r[0] for r in recipes], [r[2] for r in recipes]
    gen = dict((r[0], r[1]) for r in recipes)[named if named is not None else rng.choices(names, weights)[0]]

    chunk_positions = [(x, z) for x in range(-1, 2) for z in range(-1, 2)]
    ops = []
    for (x, z) in chunk_positions:
        fill = []
        for box_row in gen(rng, st):
            b = list(box_row)
            b[4] = min(b[4], min_y + height - 1)
            if b[1] <= b[4] and b[4] >= min_y:
                fill.append(b)
        ops.append({'op': 'chunk', 'x': x, 'z': z, 'fill': fill})
    ops.append({'op': 'dump', 'dump': [[0, min_sec, 0], [0, min_sec + 1, 0]]})

    # init every chunk (mostly unlit; a stored-light chunk sometimes).
    stored = rng.random() < 0.35
    stored_at = rng.randint(0, len(chunk_positions) - 1)
    for i, (x, z) in enumerate(chunk_positions):
        op = {'op': 'init', 'x': x, 'z': z}
        if stored and i == stored_at:
            op['lighted'] = True
            op['light'] = stored_light(rng, min_sec, sec_count, sky)
        ops.append(op)
    ops.append({'op': 'dump',
                'dump': [[0, (GRASS - 1) >> 4, 0], [0, GRASS >> 4, 0], [-1, GRASS >> 4, -1]],
                'cells': [[0, 0], [1, 0]]})

    # mutations
    alive = list(chunk_positions)
    for _ in range(rng.randint(6, 22)):
        kind = rng.choices(['set', 'batch', 'check', 'run', 'dump', 'cells', 'unload'],
                           [7, 3, 2, 1, 1, 1, 1])[0]
        if kind == 'set':
            cx, cz = rng.choice(alive) if rng.random() < 0.9 else (rng.randint(-2, 2), rng.randint(-2, 2))
            ops.append({'op': 'set',
                        'x': cx * 16 + rng.randint(0, 15),
                        'y': rng.randint(min_y, min_y + height - 1),
                        'z': cz * 16 + rng.randint(0, 15),
                        'state': st[rng.choice(SET_BLOCKS)]})
        elif kind == 'batch':
            sets = []
            for _ in range(rng.randint(2, 6)):
                cx, cz = rng.choice(alive)
                # Cluster edits around a point to stress cross-section edges.
                if rng.random() < 0.5:
                    bx = cx * 16 + rng.randint(0, 15)
                    by = rng.randint(min_y, min_y + height - 1)
                    bz = cz * 16 + rng.randint(0, 15)
                    for _ in range(rng.randint(1, 4)):
                        sets.append({'x': bx + rng.randint(-2, 2), 'y': by + rng.randint(-2, 2),
                                     'z': bz + rng.randint(-2, 2), 'state': st[rng.choice(SET_BLOCKS)]})
                else:
                    sets.append({'x': cx * 16 + rng.randint(0, 15), 'y': rng.randint(min_y, min_y + height - 1),
                                 'z': cz * 16 + rng.randint(0, 15), 'state': st[rng.choice(SET_BLOCKS)]})
            ops.append({'op': 'batch', 'sets': sets})
        elif kind == 'check':
            cx, cz = rng.choice(alive)
            ops.append({'op': 'check', 'x': cx * 16 + rng.randint(0, 15),
                        'y': rng.randint(min_y, min_y + height - 1), 'z': cz * 16 + rng.randint(0, 15)})
        elif kind == 'run':
            ops.append({'op': 'run'})
        elif kind == 'dump':
            cx, cz = rng.choice(chunk_positions)
            secs = [[cx, rng.randint(min_sec - 1, min_sec + sec_count), cz] for _ in range(rng.randint(1, 3))]
            ops.append({'op': 'dump', 'dump': secs})
        elif kind == 'cells':
            ops.append({'op': 'run', 'cells': [list(p) for p in
                                               (rng.choice(chunk_positions) for _ in range(rng.randint(1, 3)))]})
        elif kind == 'unload':
            if len(alive) <= 1:
                continue
            x, z = rng.choice([p for p in alive if p != (0, 0)] or [alive[-1]])
            alive.remove((x, z))
            ops.append({'op': 'unload', 'x': x, 'z': z})
            # sometimes reload it
            if rng.random() < 0.7:
                fill = []
                for b in gen(rng, st):
                    b = list(b)
                    b[4] = min(b[4], min_y + height - 1)
                    if b[1] <= b[4] and b[4] >= min_y:
                        fill.append(b)
                ops.append({'op': 'chunk', 'x': x, 'z': z, 'fill': fill})
                ops.append({'op': 'init', 'x': x, 'z': z})
                alive.append((x, z))
    ops.append({'op': 'run'})
    ops.append({'op': 'dump', 'dump': [[0, GRASS >> 4, 0], [0, (GRASS + 1) >> 4, 0]],
                'cells': [[0, 0], [1, 1], [-1, 0]]})
    return {'min_y': min_y, 'height': height, 'sky': sky, 'ops': ops}


def cases(count, seed, st):
    rng = random.Random(seed)
    out = []
    dims = list(DIMENSIONS)
    # A few named cases first: every overworld recipe + both other dims.
    for name, gen, _ in RECIPES['overworld']:
        out.append(case(rng, st, 'overworld', named=name))
    out.append(case(rng, st, 'the_nether'))
    out.append(case(rng, st, 'the_end'))
    while len(out) < count:
        out.append(case(rng, st, rng.choices(dims, [6, 2, 1])[0]))
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=200, help='cases to generate')
    parser.add_argument('--seed', type=int, default=7)
    parser.add_argument('--build', help='work directory (default: .local/parity/light-parity-<seed>)')
    parser.add_argument('--cases-only', action='store_true', help='just write cases.jsonl, no differential')
    args = parser.parse_args()
    oracle.fixtures()
    facts = json.loads((oracle.resources() / 'facts.json').read_text(encoding='utf-8'))
    st = default_states(facts)
    generated = cases(args.count, args.seed, st)
    build = Path(args.build) if args.build else oracle.CACHE / f'light-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    if args.cases_only:
        print(f'{cases_path}: {len(generated)} cases')
        return
    release = pin.target()
    try:
        oracle.differential('light-parity', 'VanillaLightOracle', 'light', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaLightOracle / parity-probe light (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
