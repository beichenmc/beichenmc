#!/usr/bin/env python3
"""Compare mob targeting (who a hostile mob notices, and how far) with vanilla, for the same world.

`VanillaTargetingOracle` runs vanilla's `ServerEntityGetter.getNearestEntity` with a `TargetingConditions` over one
targeter and its candidates, in the headless ServerLevel of `VanillaBlockUpdateOracle`. `parity-probe targeting`
runs `beichen-ai`'s `nearest_entity` (the search behind `NearestAttackableTargetGoal.findTarget`) over the same
candidates, built through the server's own visibility helpers. Each case prints, per candidate, the
`TargetingConditions.test` verdict and `LivingEntity.getVisibilityPercent(level, targeter)` as IEEE bits, and the
pick. Every line must match byte for byte.

Covered: the targeter types zombie, skeleton, creeper, spider, enderman, piglin and witch; `forCombat` and
`forNonCombat`; range (with the visibility-scaled distance), `ignoreLineOfSight`, `ignoreInvisibilityTesting`; sneaking
(0.8); invisibility with 0-4 armour pieces (0.7 x cover, cover floored at 0.1); the mob heads (skeleton, zombie,
creeper, piglin: halving for their own types, `Items`); the search origin (eye or feet).

Also covered: player candidates in survival, creative and spectator (`Player.canBeSeenAsEnemy` reads the abilities'
invulnerable flag, a spectator is never seen, and `Mob.canAttack` refuses a creative player).

Also covered: walls. Half the cases put one stone cube at head height between the targeter and a candidate, so
`Mob.hasLineOfSight` (the sensing check of `TargetingConditions.test`) fails through the clip of the oracle's level.

Not covered: the goal-level timers (`reducedTickDelay`, unseen memory, the `HurtByTargetGoal` alert) and the follow range
modifiers (the range is an input here; the spawn and zombie-leader modifiers come from `Mob.finalizeSpawn` and
`Zombie.finalizeSpawn`); this harness does not exercise the modifiers themselves.

    tools/parity/test_targeting_parity.py --count 600 --seed 7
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

TYPES = [
    'minecraft:zombie', 'minecraft:skeleton', 'minecraft:creeper', 'minecraft:spider',
    'minecraft:enderman', 'minecraft:piglin', 'minecraft:witch',
]
TARGETERS = ['minecraft:zombie', 'minecraft:skeleton', 'minecraft:creeper', 'minecraft:spider',
             'minecraft:enderman', 'minecraft:piglin', 'minecraft:witch']
HEADS = [None, 'minecraft:skeleton_skull', 'minecraft:zombie_head', 'minecraft:creeper_head', 'minecraft:piglin_head']
RANGES = [-1.0, 2.5, 8.0, 16.0, 32.0, 64.0]
ORIGIN = [0.5, 64.0, 0.5]


def candidate(rng):
    """One candidate mob: a random type, distance from the targeter (around the range edges), dressed at random."""
    radius = rng.choice([rng.uniform(0.0, 20.0), 1.0, 2.0, 4.0, 8.0, 15.9999, 16.0001, 1.9999999])
    angle = rng.uniform(0.0, 2.0 * math.pi)
    dy = rng.choice([0.0, 0.0, 1.0, -1.0, 3.0])
    return {
        'type': rng.choice(TYPES + ['minecraft:player'] * 3),
        'at': [ORIGIN[0] + radius * math.cos(angle), ORIGIN[1] + dy, ORIGIN[2] + radius * math.sin(angle)],
        'invisible': rng.random() < 0.3,
        'discrete': rng.random() < 0.2,
        'armor': [rng.random() < 0.4 for _ in range(4)],
        'head': rng.choice(HEADS),
        'gamemode': rng.choice([0, 0, 0, 1, 2, 3]),
    }


def blocks_between(rng, cands):
    """Half the cases put one stone cube at head height on the line between the targeter and one candidate: a wall.

    The cube skips the columns the mobs stand in, so no mob starts inside a block.
    """
    if rng.random() < 0.5:
        return []
    target = rng.choice(cands)['at']
    x = math.floor((ORIGIN[0] + target[0]) / 2)
    z = math.floor((ORIGIN[2] + target[2]) / 2)
    columns = {(math.floor(c['at'][0]), math.floor(c['at'][2])) for c in cands}
    columns.add((math.floor(ORIGIN[0]), math.floor(ORIGIN[2])))
    if (x, z) in columns:
        return []
    return [[x, 65, z]]


def case(rng):
    cands = [candidate(rng) for _ in range(rng.randint(1, 4))]
    return {
        'targeter': rng.choice(TARGETERS),
        'origin': rng.choice(['eye', 'eye', 'feet']),
        'combat': rng.random() < 0.6,
        'range': rng.choice(RANGES),
        'ignore_los': rng.random() < 0.2,
        'ignore_invis': rng.random() < 0.2,
        'cands': cands,
        'blocks': blocks_between(rng, cands),
        'seed': rng.randint(-2**62, 2**62),
    }


def cases(count, seed):
    rng = random.Random(seed)
    return [case(rng) for _ in range(count)]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=600, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/targeting-parity-<seed>)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'targeting-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('targeting-parity', 'VanillaTargetingOracle', 'targeting', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaTargetingOracle / parity-probe targeting (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
