#!/usr/bin/env python3
"""Compare the natural spawner's pure pieces with vanilla, case by case.

derived from the single-oracle harnesses in this directory (test_dig_parity.py)

Five modes, one case per line, each run on the same inputs and the same RNG seed on both sides:

- `cap`: `LocalMobCapCalculator` (`LocalMobCapCalculator`) with `ChunkMap.getPlayersCloseForSpawning`
  (`ChunkMap`): players within the 128-block euclidean radius of a chunk centre, spectators out, and
  the per-player per-category counts behind `canSpawn`.
- `pos`: `NaturalSpawner.getRandomPosWithin` (`NaturalSpawner`) over a chunk whose WORLD_SURFACE heights
  are primed in the oracle's real `Heightmap`, drawing x, z and Y from `Level.random`.
- `global`: `SpawnState.canSpawnForCategoryGlobal` (`NaturalSpawner`): count below
  `getMaxInstancesPerChunk * spawnableChunks / 289`.
- `dark`: `Monster.isDarkEnoughToSpawn` (`Monster`) for the sky/block light, thunder and dimension.
- `structure` (`--structures N`): `NaturalSpawner.isInNetherFortressBounds` (`NaturalSpawner`) and
  `ChunkGenerator.getMobsAt` (`ChunkGenerator`) over the real starts of a chunk of the probe's own
  worldgen (`parity-probe spawn-geometry` dumps their live piece boxes). A case's position is inside a piece, in its
  start's box but outside every piece, or outside the box; the oracle reports which start's override list answers,
  the weighted pick and the RNG state after it, and `structureHasPieceAt` for each start.

The oracle is `VanillaSpawnOracle.java`; the probe is `parity-probe spawn`. Outputs must match line for line.

    tools/parity/test_spawn_parity.py --count 3000 --seed 7
    tools/parity/test_spawn_parity.py --count 0 --structures 300 --seed 7

The report gives pass/total; exit status is 1 on any difference.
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

CATEGORIES = ['monster', 'creature', 'ambient', 'axolotls', 'underground_water_creature', 'water_creature',
              'water_ambient', 'misc']
DIMENSIONS = ['overworld', 'overworld', 'nether', 'end']
# The first-available Y range of a WORLD_SURFACE heightmap in the overworld (min Y -64, 384 high); the stored value
# is `firstAvailable - minY`, which must fit the 9-bit heightmap storage.
FIRST_MIN, FIRST_MAX = -64, 300
# The overworld and nether chunks scanned for starts with spawn overrides, and how many chunks each dimension yields.
GEOMETRY_DIMS = ['overworld', 'nether']
GEOMETRY_RADIUS, GEOMETRY_CHUNKS = 48, 24


def cap_case(rng):
    players = [{'x': rng.uniform(-400, 400), 'z': rng.uniform(-400, 400), 'spectator': rng.random() < 0.15}
               for _ in range(rng.randint(0, 6))]
    chunks = [(rng.randint(-30, 30), rng.randint(-30, 30)) for _ in range(4)]
    ops = []
    for _ in range(rng.randint(1, 14)):
        cx, cz = rng.choice(chunks) if rng.random() < 0.6 else (rng.randint(-30, 30), rng.randint(-30, 30))
        ops.append([rng.choice(['add', 'add', 'can', 'can']), cx, cz, rng.choice(CATEGORIES)])
    return {'mode': 'cap', 'players': players, 'ops': ops}


def pos_case(rng):
    base = rng.randint(FIRST_MIN, FIRST_MAX)
    first = [min(FIRST_MAX, max(FIRST_MIN, base + rng.randint(-12, 12))) for _ in range(256)]
    return {'mode': 'pos', 'seed': rng.getrandbits(48), 'chunk': [rng.randint(-40, 40), rng.randint(-40, 40)],
            'first': first, 'draws': rng.randint(1, 8)}


def global_case(rng):
    return {'mode': 'global', 'category': rng.choice(CATEGORIES), 'spawnable': rng.randint(0, 80),
            'count': rng.randint(0, 90)}


def dark_case(rng):
    return {'mode': 'dark', 'seed': rng.getrandbits(48), 'dim': rng.choice(DIMENSIONS),
            'sky': rng.randint(0, 15), 'block': rng.randint(0, 15), 'thunder': rng.random() < 0.3}


def cases(count, seed):
    rng = random.Random(seed)
    makers = [cap_case, pos_case, global_case, dark_case]
    return [makers[i % 4](rng) for i in range(count)]


def clip(box, column):
    """`box` ([x0, y0, z0, x1, y1, z1], inclusive as vanilla's `BoundingBox`) inside a chunk column, or None."""
    x0, y0, z0, x1, y1, z1 = box
    x0, z0 = max(x0, column[0]), max(z0, column[1])
    x1, z1 = min(x1, column[2]), min(z1, column[3])
    return None if x0 > x1 or y0 > y1 or z0 > z1 else [x0, y0, z0, x1, y1, z1]


def expand(box, n):
    return [box[0] - n, box[1] - n, box[2] - n, box[3] + n, box[4] + n, box[5] + n]


def hull(boxes):
    return [min(b[0] for b in boxes), min(b[1] for b in boxes), min(b[2] for b in boxes),
            max(b[3] for b in boxes), max(b[4] for b in boxes), max(b[5] for b in boxes)]


def inside(p, box):
    return box[0] <= p[0] <= box[3] and box[1] <= p[1] <= box[4] and box[2] <= p[2] <= box[5]


def random_point(rng, box):
    return [rng.randint(box[0], box[3]), rng.randint(box[1], box[4]), rng.randint(box[2], box[5])]


def structure_case(rng, seed, chunk):
    """One `structure` case in one chunk of the geometry dump, or None when the chunk cannot answer it cleanly.

    Two starts of one structure in a chunk are skipped (the oracle keeps one start per structure id), and so is a
    category two starts both override (vanilla's first-match order between them is a hash-map order)."""
    starts = chunk['starts']
    ids = [start['id'] for start in starts]
    if not starts or len(set(ids)) != len(ids):
        return None
    cx, cz = chunk['chunk']
    column = [cx * 16, cz * 16, cx * 16 + 15, cz * 16 + 15]
    # Most cases ask a category some start overrides (the fallback is the biome's list, which the probe and oracle
    # agree on by label only); the rest ask any category.
    overridden = [name for name in CATEGORIES if any(name in start['categories'] for start in starts)]
    category = rng.choice(overridden) if overridden and rng.random() < 0.7 else rng.choice(CATEGORIES)
    if sum(category in start['categories'] for start in starts) > 1:
        return None
    target = rng.choice(starts)
    pieces = [box for start in starts for box in start['pieces']]
    if not pieces:
        return None
    outline = hull(target['pieces'])
    kind = rng.random()
    if kind < 0.4:
        # Inside one piece of any start of the chunk.
        box = clip(rng.choice(pieces), column)
        def accept(p):
            return True
    elif kind < 0.8:
        # Inside the target's box, outside every piece.
        box = clip(outline, column)
        def accept(p):
            return not any(inside(p, b) for b in pieces)
    else:
        # Outside the target's box (a margin around it, so the nearby pieces are the ones tested).
        box = clip(expand(outline, 4), column)
        def accept(p):
            return not inside(p, outline)
    if box is None:
        return None
    for _ in range(40):
        pos = random_point(rng, box)
        if accept(pos):
            break
    else:
        return None
    return {'mode': 'structure', 'seed': seed, 'dim': chunk['dim'], 'chunk': [cx, cz], 'pos': pos,
            'category': category, 'floor': rng.choice(['nether_bricks', 'stone']), 'rng': rng.getrandbits(48),
            'starts': [{'id': start['id'], 'start': start['start'], 'pieces': start['pieces']} for start in starts]}


def structure_cases(count, seed, build, binary):
    """`count` structure cases over the real starts the probe generates for `seed` (`spawn-geometry`)."""
    requests = build / 'geometry-requests.jsonl'
    requests.write_text(''.join(json.dumps({'seed': seed, 'dim': dim, 'radius': GEOMETRY_RADIUS,
                                            'chunks': GEOMETRY_CHUNKS}) + '\n' for dim in GEOMETRY_DIMS),
                        encoding='utf-8')
    geometry = build / 'geometry.jsonl'
    oracle.probe_run(binary, ['spawn-geometry', requests, geometry], build, 'geometry')
    lines = geometry.read_text(encoding='utf-8').splitlines()
    for line in lines:
        if line.startswith('error'):
            raise SystemExit(f'spawn-geometry failed: {line}')
    chunks = [json.loads(line) for line in lines if line]
    if not chunks:
        raise SystemExit(f'spawn-geometry found no chunk with a spawn override for seed {seed}')
    rng = random.Random(seed * 7919 + 1)
    out = []
    for _ in range(count * 50):
        if len(out) == count:
            break
        case = structure_case(rng, seed, rng.choice(chunks))
        if case is not None:
            out.append(case)
    if len(out) < count:
        raise SystemExit(f'only {len(out)} of {count} structure cases could be built for seed {seed}')
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=3000, help='cases to generate (all three modes)')
    parser.add_argument('--structures', type=int, default=0,
                        help='structure cases over the real generated starts of the seed (default: none)')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/spawn-parity-<seed>)')
    args = parser.parse_args()
    build = Path(args.build) if args.build else oracle.CACHE / f'spawn-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    generated = cases(args.count, args.seed)
    if args.structures:
        generated += structure_cases(args.structures, args.seed, build, oracle.build_probe())
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('spawn-parity', 'VanillaSpawnOracle', 'spawn', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaSpawnOracle / parity-probe spawn (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
