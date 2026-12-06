#!/usr/bin/env python3
"""Compare vanilla mining speed with beichen's destroy-progress formulas, case by case.

Each case mines one block with the held item (or the empty hand): the held item's enchantments (Efficiency, plus
an unrelated Unbreaking that must change nothing), an Aqua Affinity helmet, Haste / Conduit Power / Mining Fatigue
levels, and whether the eyes are in water and the feet on the ground. The oracle is `VanillaDigOracle.java`: a real
`ServerPlayer` whose attribute map, effects and inventory are set and whose enchant modifiers come from
`EnchantmentHelper.forEachModifier`, so its numbers are vanilla's `Player.getDestroySpeed` and
`BlockBehaviour.getDestroyProgress`. The probe is `parity-probe dig`, which runs the server's `dig_speed` and
`dig_progress` on the same inputs. Values must match exactly: floats as their IEEE bits, attribute values as f64 bits.

The first cases are fixed scenarios (Efficiency V with Haste II on stone, mining underwater with and without Aqua
Affinity, mining airborne, Mining Fatigue III); the rest are generated from the seed.

    tools/parity/test_dig_parity.py --count 3000 --seed 7

The report gives pass/total and the total; exit status is 1 on any difference.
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

# Blocks across the hardness and tool-tier spectrum: unbreakable, instant, tool-required, tag-driven (leaves,
# wool, logs), and the tiered ores that need a given pickaxe.
BLOCKS = [
    'minecraft:stone', 'minecraft:cobblestone', 'minecraft:deepslate', 'minecraft:obsidian', 'minecraft:crying_obsidian',
    'minecraft:dirt', 'minecraft:grass_block', 'minecraft:sand', 'minecraft:gravel', 'minecraft:clay', 'minecraft:glass',
    'minecraft:ice', 'minecraft:packed_ice', 'minecraft:snow_block', 'minecraft:cobweb', 'minecraft:oak_leaves',
    'minecraft:oak_log', 'minecraft:white_wool', 'minecraft:bookshelf', 'minecraft:pumpkin', 'minecraft:melon',
    'minecraft:sandstone', 'minecraft:end_stone', 'minecraft:netherrack', 'minecraft:coal_ore', 'minecraft:iron_ore',
    'minecraft:diamond_ore', 'minecraft:ancient_debris', 'minecraft:gold_block', 'minecraft:iron_block',
    'minecraft:netherite_block', 'minecraft:copper_block', 'minecraft:bedrock', 'minecraft:barrier',
]
# No tool, every pickaxe tier and the other mining tools, shears and a few non-tools that carry no tool rules.
TOOLS = [
    None, 'minecraft:wooden_pickaxe', 'minecraft:stone_pickaxe', 'minecraft:iron_pickaxe', 'minecraft:diamond_pickaxe',
    'minecraft:netherite_pickaxe', 'minecraft:golden_pickaxe', 'minecraft:iron_shovel', 'minecraft:diamond_axe',
    'minecraft:iron_hoe', 'minecraft:diamond_sword', 'minecraft:shears', 'minecraft:wooden_sword', 'minecraft:mace',
    'minecraft:trident', 'minecraft:stick',
]
HASTE = [None, None, 0, 1, 2, 3]
CONDUIT = [None, None, None, None, None, 0, 1]
FATIGUE = [None, None, None, None, 0, 1, 2, 3]


def named():
    """The scenarios the report names: efficiency V with haste II, underwater with and without Aqua, airborne, fatigue III."""
    pick = 'minecraft:diamond_pickaxe'
    ench = {'minecraft:efficiency': 5}
    return [
        {'block': 'minecraft:stone', 'tool': pick, 'enchants': ench, 'haste': 1},
        {'block': 'minecraft:stone', 'tool': pick, 'enchants': ench, 'haste': 1, 'ground': False},
        {'block': 'minecraft:stone', 'tool': pick, 'enchants': ench, 'water': True},
        {'block': 'minecraft:stone', 'tool': pick, 'enchants': ench, 'water': True, 'aqua': True},
        {'block': 'minecraft:stone', 'tool': pick, 'enchants': ench, 'water': True, 'aqua': True, 'ground': False},
        {'block': 'minecraft:stone', 'tool': None, 'fatigue': 2},
        {'block': 'minecraft:stone', 'tool': pick, 'enchants': ench, 'fatigue': 2, 'haste': 1},
        {'block': 'minecraft:obsidian', 'tool': 'minecraft:diamond_pickaxe', 'enchants': {'minecraft:efficiency': 5}, 'haste': 2, 'conduit': 1},
    ]


def case(rng):
    c = {'block': rng.choice(BLOCKS), 'tool': rng.choice(TOOLS)}
    if c['tool'] is not None:
        enchants = {}
        if rng.random() < 0.7:
            enchants['minecraft:efficiency'] = rng.randint(1, 5)
        if rng.random() < 0.2:
            enchants['minecraft:unbreaking'] = rng.randint(1, 3)
        if enchants:
            c['enchants'] = enchants
    if rng.random() < 0.25:
        c['aqua'] = True
    for key, levels in (('haste', HASTE), ('conduit', CONDUIT), ('fatigue', FATIGUE)):
        level = rng.choice(levels)
        if level is not None:
            c[key] = level
    c['water'] = rng.random() < 0.3
    c['ground'] = rng.random() < 0.7
    return c


def cases(count, seed):
    rng = random.Random(seed)
    generated = [case(rng) for _ in range(max(0, count - len(named())))]
    return named() + generated


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=3000, help='cases to generate (the named scenarios included)')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/dig-parity-<seed>)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'dig-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('dig-parity', 'VanillaDigOracle', 'dig', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaDigOracle / parity-probe dig (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
