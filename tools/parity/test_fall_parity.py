#!/usr/bin/env python3
"""Compare vanilla fall damage, landing and bounce with beichen's fall rules, case by case.

Five ops, each run on both sides with the same inputs:

- `hurt`: `LivingEntity.calculateFallDamage` for a fall distance, a landing damage modifier, `SAFE_FALL_DISTANCE` and
  `FALL_DAMAGE_MULTIPLIER` (Jump Boost and the boots' attribute values reach it as those numbers), then the fall
  damage sound (`getFallDamageSound`, big above 4) and, when it hurts, the armour and magic steps of `hurt` with the
  fall damage type: Feather Falling and Protection through the existing combat path. Rust: `fall::calculate_fall_damage`
  and the `combat` op `hurt`.
- `landing`: `Block.fallOn` of the block under the entity, for every landing override of 26.3 (hay, slime, powder
  snow, the stalagmite TIP, beds, shelf mushroom, turtle eggs) and the default. The oracle's entity records the
  `causeFallDamage` and `playSound` calls. Rust: `fall::landing_events`.
- `check`: `LivingEntity.checkFallDamage`: the accumulation (`Entity`, with the `(float)` cast of `ya`),
  the landing on the ground and the reset. Covers water, slow falling and sneaking. Rust: `accumulate_fall_distance`
  and `landing_events`.
- `restitute`: `Entity.restituteMovementAfterCollisions` on a living entity over slime, bed, honey, shelf mushroom and
  stone, with the bounciness attribute, slow falling, sneaking and the collision flags. Rust: `mc_physics`.
- `bounciness`: `Entity.getBlockBounciness` for living and non-living entities (the `0.8F` of non-living entities is a
  float product). Rust: `mc_physics::block_bounciness`.

The oracle is `VanillaFallOracle.java`, the probe is `parity-probe fall`. Values must match exactly: floats are compared
as their IEEE bits, doubles as 16 hex digits. Fall distances are multiples of 1/8 or short decimals, which both sides parse
exactly. Landings that take a random roll (farmland's trample) are generated only at distances where the roll is decided
(`nextFloat() < fall - 0.5` is always or never true), so the outcome does not depend on the random source.

    tools/parity/test_fall_parity.py --count 2000 --seed 7

The report gives pass/total per op and the total; exit status is 1 on any difference.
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

FALL_DISTANCES = [0.0, 0.5, 1.0, 1.5, 2.25, 2.5, 3.0, 3.25, 3.5, 3.875, 4.0, 4.75, 5.0, 6.5, 7.0, 8.0, 9.0, 12.5, 22.0,
                  30.125]
MODIFIERS = [1.0, 0.2, 0.0, 2.0, 0.5]
SAFE_FALL = [3.0, 3.0, 3.0, 4.0, 5.0, 6.0, 1.0, 2.0]
MULTIPLIERS = [1.0, 1.0, 0.5, 0.0, 1.5, 0.25]
SLOTS = ['feet', 'legs', 'chest', 'head']
FALL_ENCHANTS = ['minecraft:feather_falling', 'minecraft:protection', 'minecraft:blast_protection']
# Landing blocks: every override of 26.3 (`fallOn`) plus the default, with the stalagmite TIP and its neighbours.
LANDING_BLOCKS = [
    {'block': 'minecraft:stone'}, {'block': 'minecraft:hay_block'},
    {'block': 'minecraft:slime_block'}, {'block': 'minecraft:powder_snow'}, {'block': 'minecraft:red_bed'},
    {'block': 'minecraft:white_bed'}, {'block': 'minecraft:straw_bed'}, {'block': 'minecraft:shelf_mushroom'},
    {'block': 'minecraft:turtle_egg'}, {'block': 'minecraft:sand'},
    {'block': 'minecraft:magma_block'}, {'block': 'minecraft:cobweb'},
] + [{'block': 'minecraft:pointed_dripstone', 'props': {'vertical_direction': d, 'thickness': t}}
     for d in ['up', 'down'] for t in ['tip', 'tip_merge', 'frustum', 'middle', 'base']]
# Effect blocks of the bounce: slime (1.0), beds and shelf mushroom (0.75), honey and the rest (0.0).
BOUNCE_BLOCKS = ['minecraft:slime_block', 'minecraft:red_bed', 'minecraft:shelf_mushroom', 'minecraft:honey_block',
                 'minecraft:stone', 'minecraft:hay_block']


def enchants_for(rng, names, levels):
    picked = {}
    for name in names:
        if rng.random() < 0.5:
            picked[name] = rng.randint(1, levels)
    return picked


def armour(rng):
    slots = {}
    for slot in SLOTS:
        if rng.random() < 0.6:
            slots[slot] = enchants_for(rng, FALL_ENCHANTS, 4)
    return slots


def hurt_case(rng):
    case = {'op': 'hurt', 'fall': rng.choice(FALL_DISTANCES) + rng.choice([0.0, 0.0, 0.125, 0.375]),
            'modifier': rng.choice(MODIFIERS), 'safe_fall_distance': rng.choice(SAFE_FALL),
            'fall_damage_multiplier': rng.choice(MULTIPLIERS),
            'armor': rng.choice([0, 2, 8, 20]) + rng.choice([0, 0.5]),
            'armor_toughness': rng.choice([0, 2, 9]) + rng.choice([0, 0.5]), 'slots': armour(rng)}
    if rng.random() < 0.2:
        case['resistance'] = rng.randint(0, 4)
    return case


def landing_case(rng):
    case = dict(rng.choice(LANDING_BLOCKS))
    case.update({'op': 'landing', 'fall': rng.choice(FALL_DISTANCES), 'sneak': rng.random() < 0.3})
    return case


def check_case(rng):
    case = dict(rng.choice(LANDING_BLOCKS))
    case.update({'op': 'check', 'fall': rng.choice(FALL_DISTANCES), 'ya': rng.choice([-0.08, -0.0784, -0.5, -1.2, -0.4, 0.0, 0.1]),
                 'on_ground': rng.random() < 0.5, 'in_water': rng.random() < 0.15, 'sneak': rng.random() < 0.3})
    return case


def restitute_case(rng):
    cy = rng.choice([-0.08, -0.0784, -0.5, -1.0, -0.2, -3.92])
    cx, cz = rng.choice([0.0, 0.2, -0.3]), rng.choice([0.0, 0.1, -0.25])
    frac = rng.choice([1.0, 1.0, 0.5, 0.75])
    vertical = rng.random() < 0.8
    return {'op': 'restitute', 'block': rng.choice(BOUNCE_BLOCKS), 'current': [cx, cy, cz],
            'movement': [cx * frac, cy * frac, cz * frac], 'x': rng.random() < 0.3, 'z': rng.random() < 0.3,
            'vertical': vertical, 'below': vertical and rng.random() < 0.9, 'gravity': 0.08,
            'slow_falling': rng.random() < 0.3, 'sneak': rng.random() < 0.15,
            'bounciness': rng.choice([0.0, 0.0, 0.5, 0.9])}


def bounciness_case(rng):
    return {'op': 'bounciness', 'block': rng.choice(BOUNCE_BLOCKS), 'living': rng.random() < 0.5}


BUILDERS = [('hurt', hurt_case, 3), ('landing', landing_case, 4), ('check', check_case, 3),
            ('restitute', restitute_case, 2), ('bounciness', bounciness_case, 1)]

BASE = {'safe_fall_distance': 3.0, 'fall_damage_multiplier': 1.0, 'armor': 0.0, 'armor_toughness': 0.0,
        'gravity': 0.08, 'bounciness': 0.0, 'in_water': False, 'sneak': False, 'slow_falling': False}


def cases(count, seed):
    """`count` cases, cycling the ops with their weights; named edge cases lead."""
    rng = random.Random(seed)
    wheel = [build for _, build, weight in BUILDERS for _ in range(weight)]
    named = [
        # A stalagmite TIP doubles the damage and adds 2.5 blocks: 4 + 2.5 = 6.5, times 2.
        {'op': 'landing', 'block': 'minecraft:pointed_dripstone', 'props': {'vertical_direction': 'up', 'thickness': 'tip'},
         'fall': 4.0, 'sneak': False},
        # TIP_MERGE is not a landing spike (`thickness == TIP`).
        {'op': 'landing', 'block': 'minecraft:pointed_dripstone', 'props': {'vertical_direction': 'up', 'thickness': 'tip_merge'},
         'fall': 4.0, 'sneak': False},
        # Sneaking on a slime block: no causeFallDamage at all, so no sound and no damage.
        {'op': 'landing', 'block': 'minecraft:slime_block', 'fall': 9.0, 'sneak': True},
        # A non-living bounce factor is float arithmetic: 0.75F * 0.8F widened.
        {'op': 'bounciness', 'block': 'minecraft:red_bed', 'living': False},
        {'op': 'bounciness', 'block': 'minecraft:slime_block', 'living': False},
        # A fall of 4 blocks onto powder snow plays the small landing sound; 7 plays the big one.
        {'op': 'landing', 'block': 'minecraft:powder_snow', 'fall': 4.0, 'sneak': False},
        {'op': 'landing', 'block': 'minecraft:powder_snow', 'fall': 7.0, 'sneak': False},
        # Fall damage sound is big above 4 damage: 8 blocks with safe 3 gives 5.
        {'op': 'hurt', 'fall': 8.0, 'modifier': 1.0, 'safe_fall_distance': 3.0, 'fall_damage_multiplier': 1.0,
         'armor': 0.0, 'armor_toughness': 0.0, 'slots': {}},
        # Hay: 0.2 of the damage, against Feather Falling boots.
        {'op': 'hurt', 'fall': 22.0, 'modifier': 0.2, 'safe_fall_distance': 3.0, 'fall_damage_multiplier': 1.0,
         'armor': 0.0, 'armor_toughness': 0.0, 'slots': {'feet': {'minecraft:feather_falling': 4}}},
        # Bed: half the distance before causeFallDamage (Block.fallOn), so 9 blocks give 2.5 and no damage.
        {'op': 'landing', 'block': 'minecraft:red_bed', 'fall': 9.0, 'sneak': False},
        # Slow falling caps the gravity the bounce sees (LivingEntity.getEffectiveGravity).
        {'op': 'restitute', 'block': 'minecraft:slime_block', 'current': [0.0, -0.0784, 0.0],
         'movement': [0.0, -0.0784, 0.0], 'x': False, 'z': False, 'vertical': True, 'below': True,
         'gravity': 0.08, 'slow_falling': True, 'sneak': False, 'bounciness': 0.0},
        # Sneaking on a slime bounce: no restitution (isSuppressingBounce).
        {'op': 'restitute', 'block': 'minecraft:slime_block', 'current': [0.0, -0.5, 0.0],
         'movement': [0.0, -0.5, 0.0], 'x': False, 'z': False, 'vertical': True, 'below': True,
         'gravity': 0.08, 'slow_falling': False, 'sneak': True, 'bounciness': 0.0},
        # Water: no accumulation under water, and the landing still resets.
        {'op': 'check', 'block': 'minecraft:stone', 'fall': 5.0, 'ya': -0.4, 'on_ground': False, 'in_water': True,
         'sneak': False},
        {'op': 'check', 'block': 'minecraft:stone', 'fall': 0.0, 'ya': -0.0784, 'on_ground': True, 'in_water': False,
         'sneak': False},
    ]
    filled = [{**BASE, **case} for case in named]
    generated = [wheel[i % len(wheel)](rng) for i in range(max(0, count - len(named)))]
    return filled + [{**BASE, **case} for case in generated]


def op_of(case):
    return case['op']


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=2000, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/fall-parity-<seed>)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'fall-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('fall-parity', 'VanillaFallOracle', 'fall', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaFallOracle / parity-probe fall (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    per_op = {}
    for i, case in enumerate(generated):
        total, bad = per_op.get(op_of(case), (0, 0))
        per_op[op_of(case)] = (total + 1, bad + (i in differing))
    for name, (total, bad) in sorted(per_op.items()):
        print(f'  {name}: {total - bad}/{total}')
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
