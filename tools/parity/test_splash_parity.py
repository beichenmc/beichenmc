#!/usr/bin/env python3
"""Compare vanilla splash and lingering potions with beichen's glue and rules, case by case.

Each case lands a ThrownSplashPotion or ThrownLingeringPotion at its hit location among living entities
(zombie, skeleton, blaze, strider, armor stand, player and, where its potion cannot hurt it, enderman), with
vanilla potions or custom effects, amplifiers and durations, hit block or hit entity, water potions on fire,
and lingering clouds over N ticks. Per affected entity the oracle and the probe compare: whether it is in the
effect box and affected, the distance factor, each effect's duration/amplifier/ambient/visible/icon, instant
health and damage, the mob's health and absorption after, and the cloud's radius, duration and victims per tick.

Not compared: block douse (AbstractThrownPotion, campfires and candles); the owner's stats and
advancements; an Enderman's RNG teleports (Enderman, repeatedlyTryToTeleport), so an Enderman is only
generated where no potion damage or water tag reaches it; the iteration order of vanilla's entity storage (both sides
walk the entities in case order).

The `bb=` faces and the `dist=` squared distance are accepted within a documented float tolerance. The server stores a
mob's or a cloud's centre (`store.rs`, `feet_to_center`) and rebuilds the feet box from it, so a box face can differ
from vanilla's exact feet box (`EntityDimensions.makeBoundingBox`, `EntityDimensions`) by one ULP at the
arena's y of about 64: a feet y below 64 whose centre rises above it loses the lowest bit. `BOX_TOLERANCE` is 2**-45,
two ULP at 64, the most that round trip can move a face. `dist=` cancels two such faces, so it gets an absolute bound:
each coordinate moves at most `BOX_TOLERANCE`, each gap inside the effect box is at most 4 blocks, and the squared
distance sums three axes, so it moves at most 3 * 2 * 4 * 2**-45, about 6.8e-13; `DIST_TOLERANCE` is 1e-12. No other
field is loosened: the cloud's `pos=` y carries the same centre round trip and is compared exactly.

derived from the splash differential of tools/parity/test_effect_parity.py (same driver shape).
"""
import argparse
import json
import random
import re
import struct
import sys
from pathlib import Path

try:
    from . import oracle_harness as oracle
    from . import pin
except ImportError:
    import oracle_harness as oracle
    import pin

BOX_TOLERANCE = 2.0 ** -45
DIST_TOLERANCE = 1e-12
# `ent i list aff inv sens dist bb(6)`: groups 7-12 are the box faces, group 6 the distance.
ENT_LINE = re.compile(r'ent (\d+) list=(\d) aff=(\d) inv=(\d) sens=(\d) dist=(\S+) bb=(\S+) (\S+) (\S+) (\S+) (\S+) (\S+)$')

POTIONS = ['minecraft:harming', 'minecraft:healing', 'minecraft:strong_harming', 'minecraft:strong_healing',
           'minecraft:poison', 'minecraft:long_poison', 'minecraft:regeneration', 'minecraft:swiftness',
           'minecraft:weakness', 'minecraft:fire_resistance', 'minecraft:slow_falling', 'minecraft:water']
# Potions whose contents carry an instant effect or the water tags (an Enderman never meets these).
ENDERMAN_EXCLUDED = {'minecraft:harming', 'minecraft:healing', 'minecraft:strong_harming', 'minecraft:strong_healing',
                     'minecraft:water'}
EFFECTS = ['minecraft:regeneration', 'minecraft:poison', 'minecraft:wither', 'minecraft:hunger',
           'minecraft:saturation', 'minecraft:absorption', 'minecraft:instant_health', 'minecraft:instant_damage',
           'minecraft:resistance', 'minecraft:health_boost', 'minecraft:fire_resistance', 'minecraft:speed',
           'minecraft:weakness', 'minecraft:slowness', 'minecraft:glowing']
INSTANT = {'minecraft:instant_health', 'minecraft:instant_damage'}
KINDS = ['zombie', 'skeleton', 'blaze', 'strider', 'armor_stand', 'player']
DIMS = {'zombie': (0.6, 1.95), 'skeleton': (0.6, 1.99), 'blaze': (0.6, 1.8), 'strider': (0.9, 1.7),
        'armor_stand': (0.5, 1.975), 'player': (0.6, 1.8), 'enderman': (0.6, 2.9)}
WATER_SENSITIVE = {'blaze', 'strider', 'enderman'}


def _close(x, y, tolerance):
    return abs(struct.unpack('>d', bytes.fromhex(x))[0] - struct.unpack('>d', bytes.fromhex(y))[0]) <= tolerance


def same_line(a, b):
    """Exact line equality, except the `ent` line's `dist=` and `bb=` doubles within their tolerances."""
    if a == b:
        return True
    ma, mb = ENT_LINE.fullmatch(a), ENT_LINE.fullmatch(b)
    if not (ma and mb):
        return False
    for group, (x, y) in enumerate(zip(ma.groups(), mb.groups()), 1):
        if x == y:
            continue
        if group == 6 and '-' not in (x, y) and _close(x, y, DIST_TOLERANCE):
            continue
        if 7 <= group <= 12 and _close(x, y, BOX_TOLERANCE):
            continue
        return False
    return True


def same_case(a, b):
    return len(a) == len(b) and all(same_line(x, y) for x, y in zip(a, b))


def effect(rng, name=None):
    name = name or rng.choice(EFFECTS)
    duration = 1 if name in INSTANT else rng.choice([1, 19, 20, 21, 60, 200, 600, 1200, 3600])
    if name not in INSTANT and rng.random() < 0.05:
        duration = -1
    return {'effect': name, 'duration': duration, 'amp': rng.choice([0, 0, 1, 2, 3]),
            'ambient': rng.random() < 0.2, 'visible': rng.random() < 0.85, 'icon': rng.random() < 0.9}


def random_case(rng):
    lingering = rng.random() < 0.4
    potion = None if rng.random() < 0.25 else rng.choice(POTIONS)
    effects = [effect(rng) for _ in range(rng.choice([0, 0, 1, 2]))]
    if potion is None and not effects:
        effects = [effect(rng)]
    scale = rng.choice([0.25, 1.0]) if lingering else rng.choice([1.0, 0.75, 0.5])
    ticks = 0
    if lingering:
        ticks = rng.choice([1, 2, 5, 6, 9, 10, 11, 20, 30, 45, 80, 120])
        if rng.random() < 0.1:
            ticks = rng.choice([300, 602, 620])
    kinds = list(KINDS)
    if not lingering and (potion not in ENDERMAN_EXCLUDED) and not any(e['effect'] in INSTANT for e in effects):
        kinds.append('enderman')
    count = rng.randint(1, 6)
    ax, ay, az = 0.5 + rng.uniform(-2.0, 2.0), 64.0 + rng.uniform(-1.0, 1.0), 0.5 + rng.uniform(-2.0, 2.0)
    entities = []
    for _ in range(count):
        kind = rng.choice(kinds)
        w, h = DIMS[kind]
        # Spread: some inside the impact box and effect box, some beyond the 16 squared-distance limit.
        dx, dz = rng.uniform(-6.0, 6.0), rng.uniform(-6.0, 6.0)
        dy = rng.uniform(-3.0, 3.0)
        entities.append({'kind': kind, 'feet': [round(ax + dx, 4), round(ay + dy, 4), round(az + dz, 4)],
                         'hp': rng.choice([round(rng.uniform(0.5, 20.0), 1), 20.0, 1.0, 6.0]),
                         'fire': rng.choice([0, 0, 0, 40, 200])})
    hit = -1
    if rng.random() < 0.5:
        hit = rng.randrange(count)
        e = entities[hit]
        w, h = DIMS[e['kind']]
        impact = [e['feet'][0] + rng.uniform(-w / 2, w / 2), e['feet'][1] + rng.uniform(0.0, h),
                  e['feet'][2] + rng.uniform(-w / 2, w / 2)]
    else:
        impact = [round(ax, 4), round(ay, 4), round(az, 4)]
    case = {'potion': 'lingering' if lingering else 'splash', 'potion_name': potion, 'effects': effects,
            'scale': scale, 'age': rng.choice([0, 1, 2, 5, 10, 25, 60]), 'impact': impact, 'hit': hit,
            'entities': entities, 'ticks': ticks}
    return case


def cases(count, seed):
    rng = random.Random(seed)
    return [random_case(rng) for _ in range(count)]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=300, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/splash-parity-<seed>)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'splash-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('splash-parity', 'VanillaSplashOracle', 'splash', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if not same_case(a, b)}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaSplashOracle / parity-probe splash (seed {args.seed})')
    if differing:
        # Tolerated lines are shown as equal, so the report lists only the behaviour mismatches.
        shown = [a if i not in differing else b for i, (a, b) in enumerate(zip(left, right))]
        print(oracle.explain(build, generated, left, shown))
    per_kind = {}
    for i, case in enumerate(generated):
        name = case['potion'] + ('-water' if case['potion_name'] == 'minecraft:water' else '')
        total, bad = per_kind.get(name, (0, 0))
        per_kind[name] = (total + 1, bad + (i in differing))
    for name, (total, bad) in sorted(per_kind.items()):
        print(f'  {name}: {total - bad}/{total}')
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
