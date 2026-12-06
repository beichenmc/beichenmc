#!/usr/bin/env python3
"""Compare vanilla brewing with beichen-menu / beichen-world / mc-rules, case by case.

The brew ops run vanilla's brewing-stand block entity over the headless level (no client, no packets):
`brew` ticks `BrewingStandBlockEntity.serverTick` on a fresh stand with the slots given (three bottles, the
ingredient, the fuel) and snapshots the data slots (brew time, fuel, totals), the speed multiplier and the five
slots after each tick count, so the fuel charge (one fuel item = `uses` brews' worth of ticks), the 400-tick brew
(`ceil(400 / speed)`), the mix at completion, the ingredient's consumption and the stopped brew are all compared.
`place` is `Slot.mayPlace` of the brewing stand menu (bottle, ingredient and fuel slots, valid and invalid stacks).
`potion_effects` is `Potion.getEffects` for every potion of the registry, long and strong variants included.
The mixes come from the 26.3 `brewing` recipe table in the datapack, which the oracle loads through its RecipeManager.
The oracle is `VanillaBrewOracle.java`; the probe is `parity-probe brew`. Values must match exactly; floats are
compared as their IEEE bits.

    tools/parity/test_brew_parity.py --count 400 --seed 7

The report gives pass/total per op group and the total; exit status is 1 on any difference.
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

ROOT = Path(__file__).resolve().parents[2]
BREWING_TABLE = ROOT / 'crates' / 'beichen-menu' / 'assets' / 'brewing.json'
REGISTRIES = ROOT / 'crates' / 'data' / 'assets' / 'registries.json'

# Items that are neither a bottle, a fuel nor a reagent of any mix: every slot must refuse them (or, for the brew
# cases, hold them inert: a non-reagent ingredient never starts a brew).
INVALID = ['minecraft:stone', 'minecraft:diamond', 'minecraft:stick', 'minecraft:carrot', 'minecraft:bread',
           'minecraft:water_bucket', 'minecraft:iron_ingot', 'minecraft:book']
BOTTLES = ['minecraft:potion', 'minecraft:splash_potion', 'minecraft:lingering_potion', 'minecraft:glass_bottle']
TICKS = [1, 2, 3, 200, 399, 400, 401, 402, 800, 801, 802]


def load_tables():
    """The reagent items of the brewing table and the registry's potion ids, read from the checked-in data."""
    rows = json.loads(BREWING_TABLE.read_text(encoding='utf-8'))
    reagents = sorted({row['reagent']['item'] for row in rows})
    potions = sorted(json.loads(REGISTRIES.read_text(encoding='utf-8'))['minecraft:potion']['entries'])
    return reagents, potions


def container(rng, potions):
    """A bottle with a potion (or none), as a slot's stack; `None` leaves the slot empty."""
    roll = rng.random()
    if roll < 0.1:
        return None
    if roll < 0.2:
        return {'item': 'minecraft:glass_bottle'}
    spec = {'item': rng.choice(BOTTLES[:3])}
    if rng.random() < 0.85:
        spec['potion'] = rng.choice(potions)
    return spec


def fuel(rng):
    roll = rng.random()
    if roll < 0.7:
        return {'item': 'minecraft:blaze_powder', 'count': rng.randint(1, 3)}
    if roll < 0.85:
        return None
    return {'item': rng.choice(INVALID)}


def brew_case(rng, reagents, potions):
    slots = {}
    for slot in range(3):
        spec = container(rng, potions)
        if spec is not None:
            slots[str(slot)] = spec
    roll = rng.random()
    if roll < 0.85:
        slots['3'] = {'item': rng.choice(reagents)}
    elif roll < 0.95:
        slots['3'] = {'item': rng.choice(INVALID)}
    spec = fuel(rng)
    if spec is not None:
        slots['4'] = spec
    ticks = sorted(rng.sample(TICKS, rng.randint(3, 5)))
    out = {'op': 'brew', 'slots': slots, 'ticks': ticks}
    if rng.random() < 0.5:
        # A slot taken or replaced mid-brew: the ingredient swap and the bottle removal cancel a brew (`serverTick`).
        out['set'] = []
        for _ in range(rng.randint(1, 2)):
            slot = rng.randint(0, 4)
            stack = None if rng.random() < 0.4 else (container(rng, potions) if slot < 3 else {'item': rng.choice(reagents)})
            event = {'at': rng.randint(1, ticks[-1] - 1), 'slot': slot}
            if stack is not None:
                event['stack'] = stack
            out['set'].append(event)
    return out


def place_case(rng, reagents, potions):
    roll = rng.random()
    if roll < 0.35:
        stack = container(rng, potions) or {'item': 'minecraft:glass_bottle'}
    elif roll < 0.6:
        stack = {'item': rng.choice(reagents)}
    elif roll < 0.75:
        stack = fuel(rng) or {'item': 'minecraft:blaze_powder'}
    else:
        stack = {'item': rng.choice(INVALID + BOTTLES + reagents)}
    return {'op': 'place', 'slot': rng.randint(0, 4), 'stack': stack}


def cases(count, seed):
    """`count` brew and place cases, then every registry potion's effects (independent of the seed)."""
    rng = random.Random(seed)
    reagents, potions = load_tables()
    out = []
    for n in range(count):
        if n % 3 == 2:
            out.append(place_case(rng, reagents, potions))
        else:
            out.append(brew_case(rng, reagents, potions))
    out.extend({'op': 'potion_effects', 'potion': potion} for potion in potions)
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=400, help='brew and place cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/brew-parity)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / 'brew-parity'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('brew-parity', 'VanillaBrewOracle', 'brew', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaBrewOracle / parity-probe brew')
    if differing:
        print(oracle.explain(build, generated, left, right))
    groups = {}
    for i, c in enumerate(generated):
        total, passed = groups.get(c['op'], (0, 0))
        groups[c['op']] = (total + 1, passed + (i not in differing))
    for op, (total, passed) in groups.items():
        print(f'  {op:<18} {passed}/{total}')
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
