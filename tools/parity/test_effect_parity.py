#!/usr/bin/env python3
"""Compare vanilla mob-effect state with beichen's effect rules, case by case.

A case is a zombie (undead) or a survival player with a starting health, food and saturation, then a list of ops.
Each op prints the state after it (health, absorption, the attribute maxima, food, saturation, exhaustion and the
active effects with their hidden chain), so a difference names the op that caused it:

- `add`: LivingEntity.addEffect (canBeAffected, MobEffectInstance.update merging, onEffectStarted).
- `tick`: LivingEntity.tickEffects for `n` ticks, with a state line after each tick.
- `consume`: Consumable.onConsume (listeners and onConsumeEffects) of a real item: golden apples, honey, milk.
- `totem`: checkTotemDeathProtection (setHealth(1), then the totem's death effects).
- `drink`: PotionContents.applyToLivingEntity with a duration scale (potions, lingering clouds' 0.25).
- `splash`: ThrownSplashPotion's distance scale and application for one entity.

The oracle is `VanillaEffectOracle.java`, the probe is `parity-probe effect`. Lines must match exactly.

    tools/parity/test_effect_parity.py --count 2000 --seed 7

The report gives pass/total per kind and in total; exit status is 1 on any difference.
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

EFFECTS = ['minecraft:regeneration', 'minecraft:poison', 'minecraft:wither', 'minecraft:hunger',
           'minecraft:saturation', 'minecraft:absorption', 'minecraft:instant_health', 'minecraft:instant_damage',
           'minecraft:resistance', 'minecraft:health_boost', 'minecraft:fire_resistance', 'minecraft:speed']
INSTANT = {'minecraft:instant_health', 'minecraft:instant_damage', 'minecraft:saturation'}
CONSUMABLES = ['minecraft:golden_apple', 'minecraft:enchanted_golden_apple', 'minecraft:honey_bottle',
               'minecraft:milk_bucket']


def effect(rng, name=None):
    name = name or rng.choice(EFFECTS)
    if name in INSTANT:
        duration = rng.randint(1, 3)
    else:
        duration = rng.choice([rng.randint(1, 40), rng.randint(41, 260), 600, 1200])
    return {'effect': name, 'amp': rng.randint(0, 3), 'duration': duration, 'ambient': rng.random() < 0.2,
            'visible': rng.random() < 0.85, 'icon': rng.random() < 0.9}


def add_op(rng):
    return dict(op='add', **effect(rng))


def tick_op(rng):
    return {'op': 'tick', 'n': rng.randint(1, 60)}


def drink_op(rng):
    return {'op': 'drink', 'scale': rng.choice([1.0, 0.25, 0.5, 0.75]),
            'effects': [effect(rng) for _ in range(rng.randint(1, 3))]}


def splash_op(rng):
    dx = round(rng.uniform(0.0, 4.5), 3)
    dz = round(rng.uniform(-1.0, 1.0), 3)
    return {'op': 'splash', 'box': [0.25, 63.9, 0.25, 0.75, 64.4, 0.75],
            'entity': [0.5 + dx, 64.0, 0.5 + dz, 1.0 + dx, 65.8, 1.0 + dz],
            'margin': rng.choice([0.0, 0.1, 0.3]), 'duration_scale': rng.choice([1.0, 0.75]),
            'effects': [effect(rng) for _ in range(rng.randint(1, 2))]}


def random_case(rng):
    kind = rng.choice(['zombie', 'player'])
    case = {'kind': kind, 'ops': []}
    if rng.random() < 0.6:
        case['health'] = rng.choice([4.0, 7.5, 10.0, 13.0, 16.0, 19.0, 20.0])
    if kind == 'player':
        case.update(food=rng.randint(0, 20), saturation=round(rng.uniform(0.0, 6.0), 2),
                    exhaustion=round(rng.uniform(0.0, 3.9), 2))
    weights = [(add_op, 4), (tick_op, 4), (splash_op, 1)]
    if kind == 'player':
        weights += [(drink_op, 1)]
    ops = []
    for _ in range(rng.randint(1, 6)):
        pick = rng.choices([w for w, _ in weights], [x for _, x in weights])[0]
        ops.append(pick(rng))
        if kind == 'player' and rng.random() < 0.15:
            ops.append({'op': 'consume', 'item': rng.choice(CONSUMABLES)})
        if kind == 'player' and rng.random() < 0.05:
            ops.append({'op': 'totem'})
    case['ops'] = ops
    return case


def named_cases():
    """The cases the notes name: the golden apples, totem, drinks, splash distance and the merge/downgrade path."""
    cases = [
        {'kind': 'zombie', 'health': 10.0, 'ops': [
            {'op': 'add', 'effect': 'minecraft:regeneration', 'amp': 1, 'duration': 100, 'ambient': False,
             'visible': True, 'icon': True},
            {'op': 'add', 'effect': 'minecraft:absorption', 'amp': 0, 'duration': 2400, 'ambient': False,
             'visible': True, 'icon': True},
            {'op': 'tick', 'n': 120}]},
        {'kind': 'player', 'health': 3.0, 'food': 6, 'saturation': 0.0, 'exhaustion': 0.0, 'ops': [
            {'op': 'add', 'effect': 'minecraft:poison', 'amp': 1, 'duration': 40, 'ambient': False,
             'visible': True, 'icon': True},
            {'op': 'tick', 'n': 60}]},
        {'kind': 'zombie', 'health': 10.0, 'ops': [
            {'op': 'add', 'effect': 'minecraft:instant_health', 'amp': 1, 'duration': 1, 'ambient': False,
             'visible': True, 'icon': True},
            {'op': 'add', 'effect': 'minecraft:instant_damage', 'amp': 0, 'duration': 1, 'ambient': False,
             'visible': True, 'icon': True}]},
        {'kind': 'player', 'health': 15.0, 'food': 10, 'saturation': 1.0, 'exhaustion': 0.0, 'ops': [
            {'op': 'consume', 'item': 'minecraft:golden_apple'}, {'op': 'tick', 'n': 3}]},
        {'kind': 'player', 'health': 15.0, 'food': 10, 'saturation': 1.0, 'exhaustion': 0.0, 'ops': [
            {'op': 'consume', 'item': 'minecraft:enchanted_golden_apple'}, {'op': 'tick', 'n': 3}]},
        {'kind': 'player', 'health': 12.0, 'food': 10, 'saturation': 1.0, 'exhaustion': 0.0, 'ops': [
            {'op': 'add', 'effect': 'minecraft:poison', 'amp': 0, 'duration': 60, 'ambient': False,
             'visible': True, 'icon': True},
            {'op': 'consume', 'item': 'minecraft:honey_bottle'}, {'op': 'tick', 'n': 2},
            {'op': 'add', 'effect': 'minecraft:wither', 'amp': 1, 'duration': 200, 'ambient': False,
             'visible': True, 'icon': True},
            {'op': 'consume', 'item': 'minecraft:milk_bucket'}]},
        {'kind': 'player', 'health': 6.0, 'food': 20, 'saturation': 5.0, 'exhaustion': 0.0, 'ops': [
            {'op': 'add', 'effect': 'minecraft:regeneration', 'amp': 0, 'duration': 300, 'ambient': False,
             'visible': True, 'icon': True},
            {'op': 'add', 'effect': 'minecraft:absorption', 'amp': 1, 'duration': 300, 'ambient': False,
             'visible': True, 'icon': True},
            {'op': 'add', 'effect': 'minecraft:fire_resistance', 'amp': 0, 'duration': 800, 'ambient': False,
             'visible': True, 'icon': True},
            {'op': 'totem'}, {'op': 'tick', 'n': 2}]},
        {'kind': 'player', 'health': 14.0, 'food': 8, 'saturation': 2.0, 'exhaustion': 0.0, 'ops': [
            {'op': 'drink', 'scale': 1.0, 'effects': [
                {'effect': 'minecraft:instant_health', 'amp': 1, 'duration': 1, 'ambient': False,
                 'visible': True, 'icon': True},
                {'effect': 'minecraft:regeneration', 'amp': 0, 'duration': 900, 'ambient': False,
                 'visible': True, 'icon': True}]},
            {'op': 'drink', 'scale': 0.25, 'effects': [
                {'effect': 'minecraft:regeneration', 'amp': 1, 'duration': 1800, 'ambient': False,
                 'visible': True, 'icon': True}]},
            {'op': 'tick', 'n': 2}]},
        {'kind': 'zombie', 'health': 20.0, 'ops': [
            {'op': 'splash', 'box': [0.25, 63.9, 0.25, 0.75, 64.4, 0.75], 'entity': [0.5, 64.0, 0.5, 1.0, 65.8, 1.0],
             'margin': 0.0, 'duration_scale': 1.0, 'effects': [
                 {'effect': 'minecraft:instant_damage', 'amp': 1, 'duration': 1, 'ambient': False,
                  'visible': True, 'icon': True},
                 {'effect': 'minecraft:poison', 'amp': 0, 'duration': 900, 'ambient': False,
                  'visible': True, 'icon': True}]},
            {'op': 'splash', 'box': [0.25, 63.9, 0.25, 0.75, 64.4, 0.75], 'entity': [2.5, 64.0, 0.5, 3.0, 65.8, 1.0],
             'margin': 0.3, 'duration_scale': 0.75, 'effects': [
                 {'effect': 'minecraft:regeneration', 'amp': 1, 'duration': 1800, 'ambient': False,
                  'visible': True, 'icon': True},
                 {'effect': 'minecraft:instant_health', 'amp': 0, 'duration': 1, 'ambient': False,
                  'visible': True, 'icon': True}]}]},
        {'kind': 'zombie', 'health': 14.0, 'ops': [
            {'op': 'add', 'effect': 'minecraft:regeneration', 'amp': 1, 'duration': 50, 'ambient': False,
             'visible': True, 'icon': True},
            {'op': 'add', 'effect': 'minecraft:regeneration', 'amp': 0, 'duration': 300, 'ambient': False,
             'visible': True, 'icon': True},
            {'op': 'tick', 'n': 60},
            {'op': 'add', 'effect': 'minecraft:speed', 'amp': 2, 'duration': 40, 'ambient': True,
             'visible': False, 'icon': True},
            {'op': 'add', 'effect': 'minecraft:speed', 'amp': 0, 'duration': 200, 'ambient': False,
             'visible': True, 'icon': False},
            {'op': 'tick', 'n': 45}]},
    ]
    return cases


def cases(count, seed):
    """The named cases, then `count` random ones (every kind of op appears at any count above a few)."""
    rng = random.Random(seed)
    named = named_cases()
    return named + [random_case(rng) for _ in range(max(0, count - len(named)))]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=2000, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/effect-parity-<seed>)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'effect-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('effect-parity', 'VanillaEffectOracle', 'effect', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaEffectOracle / parity-probe effect (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    per_kind = {}
    for i, case in enumerate(generated):
        total, bad = per_kind.get(case['kind'], (0, 0))
        per_kind[case['kind']] = (total + 1, bad + (i in differing))
    for name, (total, bad) in sorted(per_kind.items()):
        print(f'  {name}: {total - bad}/{total}')
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
