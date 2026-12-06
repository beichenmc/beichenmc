#!/usr/bin/env python3
"""Compare vanilla pathfinding with beichen's `PathFinder`, case by case.

Each case is one mob of a kind (zombie, zombie with door breaking, skeleton, spider, creeper, villager, drowned) on a
random block grid: a flat stone floor at y=63 with features in the cells at y=64-65 (steps, slabs, fences, walls, doors
wooden and iron, open and closed, trapdoors, fence gates, water, lava, magma, fire, campfires, cactus, sweet berry bushes,
powder snow, honey, rails, leaves, ladders, cobwebs, chests, dripstone, holes). The mob starts at a random cell near the
origin, with random ground, water and lava flags, and walks to a random target with a random reach and visited-node
multiplier. The oracle is `VanillaPathOracle.java`: a real `PathFinder.findPath` (`PathFinder`) with the kind's
evaluator on a `PathNavigationRegion` over the headless level, and the real `getPathTypeStatic` / `getPathType` /
`getPathTypeOfMob` of each cell of a box around the mob. The probe is `parity-probe path`.

Compared per case, exactly: the mob's step height, follow range, fall distance and dimensions; `reached`, the target, the
distance to it, and the path's nodes in order with their `PathType` and cost malus; and the three path types of each cell.
Floats are compared as their IEEE bits.

    tools/parity/test_path_parity.py --count 200 --seed 7

The report gives pass/total and the mismatch kinds; exit status is 1 on any difference.
"""
import argparse
import json
import random
from collections import Counter
from pathlib import Path

try:
    from . import oracle_harness as oracle
    from . import pin
except ImportError:
    import oracle_harness as oracle
    import pin

# kind: (bb width, bb height, step height, follow range, fall distance, doors, float)
# The attribute values are the kinds' `createAttributes()`; the oracle prints the vanilla values in its `mob` line, so a
# wrong entry here fails every case of that kind.
KINDS = {
    'zombie': (0.6, 1.95, 0.6, 35.0, 3, False, False),
    'zombie_door': (0.6, 1.95, 0.6, 35.0, 3, True, False),
    'skeleton': (0.6, 1.99, 0.6, 16.0, 3, False, False),
    'spider': (1.4, 0.9, 0.6, 16.0, 3, False, False),
    'creeper': (0.6, 1.7, 0.6, 16.0, 3, False, False),
    'villager': (0.6, 1.95, 0.6, 16.0, 3, True, True),
    'drowned': (0.6, 1.95, 1.0, 35.0, 3, False, False),
    'guardian': (0.85, 0.85, 0.6, 16.0, 3, False, False),
    'dolphin': (0.9, 0.6, 0.6, 16.0, 3, False, False),
    'cod': (0.5, 0.3, 0.6, 16.0, 3, False, False),
    'bee': (0.55, 0.5, 0.6, 16.0, 3, False, False),
    'allay': (0.35, 0.6, 0.6, 16.0, 3, False, True),
    'parrot': (0.5, 0.9, 0.6, 16.0, 3, False, True),
}
# The navigation's evaluator (`VanillaPathOracle.evaluator`): `walk` for the ground kinds, `amph` for drowned
# (`AmphibiousNodeEvaluator`), `swim` for `WaterBoundPathNavigation` (`SwimNodeEvaluator`), `breach` for dolphin (breaching),
# `fly` for `FlyingPathNavigation` (`FlyNodeEvaluator`). Squid builds no swim or fly evaluator: it keeps the default ground
# navigation, so it is the walk kind and is not listed.
EVALUATORS = {
    'zombie': 'walk', 'zombie_door': 'walk', 'skeleton': 'walk', 'spider': 'walk', 'creeper': 'walk', 'villager': 'walk',
    'drowned': 'amph', 'guardian': 'swim', 'dolphin': 'breach', 'cod': 'swim', 'bee': 'fly', 'allay': 'fly', 'parrot': 'fly',
}
KIND_WEIGHTS = [4, 2, 2, 2, 2, 3, 3, 2, 2, 2, 2, 2, 2]

FLOOR_Y = 63
FEATURE_Y = 64


class States:
    """Release state ids by block name and properties, read from the oracle's `facts.json`."""

    def __init__(self, facts):
        self.by_name = {}
        self.defaults = facts.get('defaults', {})
        for sid, row in enumerate(facts['states']):
            codec = row[4] if len(row) > 4 else None
            if not codec or 'id' not in codec:
                continue
            self.by_name.setdefault(codec['id'], []).append((sid, codec.get('properties', {})))
        self.fallbacks = 0

    def id(self, name, **props):
        wanted = {key: str(value).lower() if isinstance(value, bool) else str(value) for key, value in props.items()}
        for sid, have in self.by_name.get(name, []):
            if all(have.get(key) == value for key, value in wanted.items()):
                return sid
        if wanted:
            self.fallbacks += 1
        if name in self.defaults:
            return self.defaults[name]
        return self.by_name[name][0][0]


def feature(rng, states, cells, x, z):
    """Place one feature in column (x, z) above the stone floor; returns its name."""
    def put(y, name, **props):
        cells[(x, y, z)] = states.id(name, **props)

    kind = rng.choices(
        ['none', 'step', 'slab', 'top_slab', 'fence', 'wall', 'gate_open', 'gate_closed', 'door_wood_closed',
         'door_wood_open', 'door_iron_closed', 'trapdoor_closed', 'trapdoor_open', 'water', 'flowing_water',
         'lava', 'floor_lava', 'magma', 'cactus', 'berry', 'snow', 'rail', 'leaves', 'ladder', 'fire', 'campfire',
         'honey', 'cobweb', 'chest', 'iron_bars', 'dripstone', 'hole', 'wither_rose'],
        [30, 6, 3, 2, 4, 3, 1, 1, 3, 2, 2, 2, 1, 4, 2, 2, 1, 1, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 2, 1],
    )[0]
    if kind == 'step':
        put(FEATURE_Y, 'minecraft:stone')
    elif kind == 'slab':
        put(FEATURE_Y, 'minecraft:oak_slab', type='bottom', waterlogged='false')
    elif kind == 'top_slab':
        put(FEATURE_Y, 'minecraft:oak_slab', type='top', waterlogged='false')
    elif kind == 'fence':
        put(FEATURE_Y, 'minecraft:oak_fence', waterlogged='false')
    elif kind == 'wall':
        put(FEATURE_Y, 'minecraft:cobblestone_wall', waterlogged='false')
    elif kind in ('gate_open', 'gate_closed'):
        put(FEATURE_Y, 'minecraft:oak_fence_gate', facing='north', open='true' if kind == 'gate_open' else 'false',
            in_wall='false', powered='false')
    elif kind in ('door_wood_closed', 'door_wood_open', 'door_iron_closed'):
        name = 'minecraft:iron_door' if kind == 'door_iron_closed' else 'minecraft:oak_door'
        opened = 'true' if kind == 'door_wood_open' else 'false'
        for y, half in ((FEATURE_Y, 'lower'), (FEATURE_Y + 1, 'upper')):
            put(y, name, facing='north', half=half, hinge='left', open=opened, powered='false')
    elif kind in ('trapdoor_closed', 'trapdoor_open'):
        put(FEATURE_Y, 'minecraft:oak_trapdoor', facing='north', half='bottom',
            open='true' if kind == 'trapdoor_open' else 'false', powered='false', waterlogged='false')
    elif kind == 'water':
        put(FEATURE_Y, 'minecraft:water', level='0')
    elif kind == 'flowing_water':
        put(FEATURE_Y, 'minecraft:water', level='3')
    elif kind == 'lava':
        put(FEATURE_Y, 'minecraft:lava', level='0')
    elif kind == 'floor_lava':
        put(FLOOR_Y, 'minecraft:lava', level='0')
    elif kind == 'magma':
        put(FLOOR_Y, 'minecraft:magma_block')
    elif kind == 'cactus':
        put(FEATURE_Y, 'minecraft:cactus', age='0')
    elif kind == 'berry':
        put(FEATURE_Y, 'minecraft:sweet_berry_bush', age='0')
    elif kind == 'snow':
        put(FEATURE_Y, 'minecraft:powder_snow')
    elif kind == 'rail':
        put(FEATURE_Y, 'minecraft:rail', shape='north_south', waterlogged='false')
    elif kind == 'leaves':
        put(FEATURE_Y, 'minecraft:oak_leaves', distance='7', persistent='true', waterlogged='false')
        put(FEATURE_Y + 1, 'minecraft:oak_leaves', distance='7', persistent='true', waterlogged='false')
    elif kind == 'ladder':
        put(FEATURE_Y, 'minecraft:ladder', facing='north', waterlogged='false')
    elif kind == 'fire':
        put(FEATURE_Y, 'minecraft:fire', age='0')
    elif kind == 'campfire':
        put(FEATURE_Y, 'minecraft:campfire', facing='north', lit='true', signal_fire='false', waterlogged='false')
    elif kind == 'honey':
        put(FEATURE_Y, 'minecraft:honey_block')
    elif kind == 'cobweb':
        put(FEATURE_Y, 'minecraft:cobweb')
    elif kind == 'chest':
        put(FEATURE_Y, 'minecraft:chest', facing='north', type='single', waterlogged='false')
    elif kind == 'iron_bars':
        put(FEATURE_Y, 'minecraft:iron_bars', waterlogged='false')
    elif kind == 'dripstone':
        put(FEATURE_Y, 'minecraft:pointed_dripstone', thickness='tip', vertical_direction='up', waterlogged='false')
    elif kind == 'wither_rose':
        put(FEATURE_Y, 'minecraft:wither_rose')
    elif kind == 'hole':
        cells.pop((x, FLOOR_Y, z), None)
        put(FLOOR_Y - 2, 'minecraft:stone')
    return kind


def make_case(rng, states, index):
    cells = {}
    for x in range(-8, 9):
        for z in range(-8, 9):
            cells[(x, FLOOR_Y, z)] = states.id('minecraft:stone')
            if rng.random() < 0.55:
                feature(rng, states, cells, x, z)
    kind = rng.choices(list(KINDS), KIND_WEIGHTS)[0]
    width, height, step, follow, fall, doors, floats = KINDS[kind]
    sx, sz = rng.randint(-3, 3), rng.randint(-3, 3)
    onground = rng.random() < 0.8
    sy = float(FEATURE_Y) if onground else FEATURE_Y + rng.choice([0.5, 1.0])
    start = [sx + rng.uniform(0.2, 0.8), sy, sz + rng.uniform(0.2, 0.8)]
    here = cells.get((sx, FEATURE_Y, sz))
    in_water = here is not None and states.by_name and any(
        sid == here and codec.get('id') == 'minecraft:water' for sid, codec in _codec_ids(states, here))
    in_lava = here is not None and any(
        sid == here and codec.get('id') == 'minecraft:lava' for sid, codec in _codec_ids(states, here))
    target = [rng.randint(-7, 7), rng.randint(FLOOR_Y, FEATURE_Y + 1), rng.randint(-7, 7)]
    return {
        'kind': kind,
        'mobSeed': rng.getrandbits(40),
        'seed': 0,
        'cells': [[x, y, z, sid] for (x, y, z), sid in sorted(cells.items())],
        'start': start,
        'onGround': onground,
        'inWater': in_water,
        'inLava': in_lava,
        'passenger': False,
        'target': target,
        'reach': rng.choice([0, 0, 1, 2]),
        'multiplier': rng.choice([1.0, 1.0, 1.0, 0.5, 0.1]),
        'bbw': width,
        'bbh': height,
        'step': step,
        'follow': follow,
        'fall': fall,
        'evaluator': EVALUATORS[kind],
        'doors': doors,
        'float': floats,
        'fences': False,
        'index': index,
    }


_CODEC_CACHE = {}


def _codec_ids(states, sid):
    """(state id, codec) pairs whose id is `sid`: the block name of a state, for the water and lava checks."""
    if not _CODEC_CACHE:
        for name, rows in states.by_name.items():
            for state_id, _ in rows:
                _CODEC_CACHE[state_id] = {'id': name}
    name = _CODEC_CACHE.get(sid, {}).get('id')
    return [(sid, {'id': name})] if name else []


def split(text):
    return oracle.split_cases(text)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--count', type=int, default=200)
    parser.add_argument('--seed', type=int, default=7)
    parser.add_argument('--build', default=None)
    parser.add_argument('--show', type=int, default=3)
    args = parser.parse_args()

    release = pin.target()
    build = Path(args.build or (oracle.CACHE / 'path-parity' / f'seed-{args.seed}'))
    build.mkdir(parents=True, exist_ok=True)
    oracle.compile_oracle(release, ['VanillaPathOracle', 'ParityData'])
    root = oracle.fixtures(release)
    facts = json.loads((root / 'facts.json').read_text())
    states = States(facts)

    rng = random.Random(args.seed)
    cases = [make_case(rng, states, index) for index in range(args.count)]
    cases_path = build / 'cases.jsonl'
    cases_path.write_text('\n'.join(json.dumps(case) for case in cases) + '\n', encoding='utf-8')

    binary = oracle.build_probe()
    oracle.probe_run(binary, ['path', root, cases_path, build / 'probe.txt'], build, 'probe')
    oracle.java_run(release, 'VanillaPathOracle', [root, cases_path, build / 'oracle.txt'], build, 'oracle')

    left = split((build / 'oracle.txt').read_text(encoding='utf-8', errors='replace'))
    right = split((build / 'probe.txt').read_text(encoding='utf-8', errors='replace'))
    if len(left) != len(cases) or len(right) != len(cases):
        raise SystemExit(f'{len(left)} oracle cases, {len(right)} probe cases, {len(cases)} generated')

    passed = 0
    by_kind = Counter()
    shown = 0
    for case, a, b in zip(cases, left, right):
        if a == b:
            passed += 1
            by_kind[(case['kind'], 'pass')] += 1
            continue
        by_kind[(case['kind'], 'fail')] += 1
        if shown < args.show:
            shown += 1
            diff = next(((x, y) for x, y in zip(a, b) if x != y), None)
            if diff is None and len(a) != len(b):
                diff = (f'<{len(a)} lines>', f'<{len(b)} lines>')
            print(f"case {case['index']} kind={case['kind']} start={case['start']} target={case['target']} "
                  f"reach={case['reach']} mult={case['multiplier']}\n  oracle {diff[0]!r}\n  probe  {diff[1]!r}")
    print(f'{release}: seed {args.seed}: {passed}/{len(cases)} cases match '
          f'({len(cases) - passed} differ; {states.fallbacks} property lookups fell back to defaults)')
    for kind in KINDS:
        ok, bad = by_kind[(kind, 'pass')], by_kind[(kind, 'fail')]
        if ok or bad:
            print(f'  {kind:12s} {ok}/{ok + bad}')
    raise SystemExit(0 if passed == len(cases) else 1)


if __name__ == '__main__':
    main()
