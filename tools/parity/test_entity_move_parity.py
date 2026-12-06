#!/usr/bin/env python3
"""Compare vanilla `Entity.move` with `mc_physics::entity_move`, case by case.

Each case is one entity history: a zombie, a blaze (the player-sized living entity, 0.6 x 1.8), an item, an oak boat or
a firework rocket, given a position, a delta movement, `onGround` and a fall distance, placed next to a few blocks and
inside a `WorldBorder` (static, or mid-lerp after `elapsed` ticks). The oracle is `VanillaEntityMoveOracle.java`, which
runs `Entity.move(MoverType.SELF, delta)` on the VanillaBlockUpdateOracle level for every delta of the case, carrying the
entity's state from tick to tick. The probe is `parity-probe entity_move`, which replays the same case on
`mc_physics::entity_move`.

Cases mix the geometry a border and a wall make: velocities along, into, out of and across the wall, a step-up next to
it, blocks behind it, positions near and far from it, and falls onto the floor.

    tools/parity/test_entity_move_parity.py --count 300 --seed 7

Per tick the harness compares position, delta movement, the horizontal, vertical and below-collision flags, onGround and
the fall distance (doubles as IEEE bits), and the entity constants of the `params` line (gravity, air drag, step height
and box). The report gives pass/total cases and the mismatch counts per line kind; exit status is 1 on any difference.
"""
import argparse
import json
import math
import random
from pathlib import Path

try:
    from . import oracle_harness as oracle
    from . import pin
except ImportError:
    import oracle_harness as oracle
    import pin

ENTITIES = ['zombie', 'zombie', 'blaze', 'blaze', 'item', 'boat', 'firework']
# Stone, slabs, a fence, a wall, a fence gate: the supporting shapes `findSupportingBlock` and `getOnPos` read. Soul sand
# and honey set the speed factor of the block under the feet (`Entity.getBlockSpeedFactor`, Entity); water
# has no collision shape, so an entity over it falls through.
FLOOR_BLOCKS = [('minecraft:stone', None), ('minecraft:oak_slab', {'type': 'bottom'}), ('minecraft:oak_fence', None),
                ('minecraft:cobblestone_wall', None), ('minecraft:oak_fence_gate', {'open': 'false'}),
                ('minecraft:oak_planks', None), ('minecraft:soul_sand', None), ('minecraft:honey_block', None),
                ('minecraft:water', {'level': '0'})]
# `makeStuckInBlock` speed multipliers: cobweb, sweet berry bush, powder snow (their `entityInside` handlers).
STUCK = [None, None, None, [0.25, 0.05, 0.25], [0.8, 0.75, 0.8], [0.9, 1.5, 0.9]]
WALL_BLOCKS = [('minecraft:stone', None), ('minecraft:oak_slab', {'type': 'bottom'}), ('minecraft:stone_slab', {'type': 'top'}),
               ('minecraft:cobblestone_wall', None), ('minecraft:oak_fence', None), ('minecraft:oak_fence_gate', {'open': 'true'})]
SIZES = [0.0, 2.0, 10.0, 50.0, 1000.0, 29999984.0]
EPS = 1e-6


def coord(rng, near):
    return round(near + rng.uniform(-4.0, 4.0), 3) if rng.random() < 0.6 else round(rng.uniform(-40.0, 40.0), 3)


def block_list(rng, floor_y, border_x):
    """Floor blocks under the entity and a wall of blocks at the border, with a few behind it."""
    blocks = []
    for x in range(-3, 4):
        for z in range(-3, 4):
            if rng.random() < 0.7:
                name, props = rng.choice(FLOOR_BLOCKS)
                blocks.append([x, floor_y, z, name] + ([props] if props else []))
    for dz in range(-3, 4):
        if rng.random() < 0.6:
            name, props = rng.choice(WALL_BLOCKS)
            # A single column on the far side of the wall and a second one behind it.
            blocks.append([border_x, floor_y + 1, dz, name] + ([props] if props else []))
            if rng.random() < 0.3:
                blocks.append([border_x + 1, floor_y + 1, dz, name] + ([props] if props else []))
    return blocks


def border(rng, cx, cz, pos_x):
    """A border whose east/west walls sit near the entity most of the time, else far away or huge."""
    if rng.random() < 0.6:
        size = 2.0 * max(0.5, abs(pos_x - cx) + rng.uniform(-2.0, 2.0))
    else:
        size = rng.choice(SIZES) if rng.random() < 0.4 else rng.uniform(4.0, 80.0)
    if rng.random() < 0.4:
        return {'center_x': cx, 'center_z': cz,
                'lerp': {'from': size, 'to': size * rng.uniform(0.2, 1.5), 'duration': rng.randint(1, 400),
                         'elapsed': rng.choice([0, 1, 3, rng.randint(0, 120)])}}
    return {'center_x': cx, 'center_z': cz, 'size': size}


def deltas(rng, kind):
    """Per-tick deltas: mostly horizontal runs toward the wall, sometimes a step or a fall."""
    speed = rng.choice([0.05, 0.2, 0.3, 0.5, 1.0, 3.0]) if kind != 'firework' else rng.choice([0.5, 1.0, 2.5])
    angle = rng.uniform(0.0, 2.0 * math.pi)
    out = []
    for _ in range(rng.randint(1, 5)):
        roll = rng.random()
        dx, dz = speed * math.cos(angle), speed * math.sin(angle)
        if roll < 0.15:
            dy = rng.choice([-0.08, -0.5, -2.0, 0.42, 1.0])
        elif roll < 0.25:
            dy = 0.0
        else:
            dy = rng.uniform(-0.2, 0.2)
        out.append([dx, dy, dz])
        angle += rng.uniform(-0.8, 0.8)
    return out


def case(rng):
    kind = rng.choice(ENTITIES)
    floor_y = rng.randint(60, 64)
    border_x = rng.randint(-3, 3)
    cx = float(rng.randint(-2, 2))
    cz = float(rng.randint(-2, 2))
    pos = [coord(rng, border_x - 0.6), floor_y + 1.0 + rng.choice([0.0, 0.0, 0.5, 1.0]), coord(rng, cz)]
    if rng.random() < 0.3:
        pos[0] = border_x - 0.3 + rng.choice([0.0, 1.0, 2.0])
    c = {
        'entity': kind,
        'pos': pos,
        'vel': [rng.uniform(-1.0, 1.0), rng.uniform(-0.5, 0.5), rng.uniform(-1.0, 1.0)],
        'on_ground': rng.random() < 0.5,
        'fall': rng.choice([0.0, 0.0, rng.uniform(0.0, 6.0)]),
        'blocks': block_list(rng, floor_y, border_x),
        'deltas': deltas(rng, kind),
        'border': border(rng, cx, cz, pos[0]),
    }
    stuck = rng.choice(STUCK)
    if stuck is not None:
        c['stuck'] = stuck
    if rng.random() < 0.08:
        c['no_physics'] = True
    return c


def generate(count, seed):
    rng = random.Random(seed)
    return [case(rng) for _ in range(count)]


def line_kind(line):
    if line.startswith('params'):
        return 'params'
    return line.split(' ', 1)[0] if line else ''


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=300, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/entity-move-parity)')
    args = parser.parse_args()
    generated = generate(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / 'entity-move-parity'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('entity-move-parity', 'VanillaEntityMoveOracle', 'entity_move', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaEntityMoveOracle / parity-probe entity_move (seed {args.seed})')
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
