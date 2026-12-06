#!/usr/bin/env python3
"""Compare vanilla container clicks with beichen-menu's click engine, click by click.

Each case is one menu (the player inventory, crafting table, 9x3 and 9x6 chests, furnace, hopper,
dispenser, shulker box, brewing stand, enchanting table, anvil, grindstone, smithing table, stonecutter)
with random contents and a carried stack, then a random click sequence: PICKUP (left and right, outside the
window included), QUICK_MOVE (shift-click), SWAP (hotbar 0-8 and offhand 40), CLONE (creative), THROW (Q and
ctrl-Q), QUICK_CRAFT drags (modes 0, 1 and 2: split, one each, creative clone) and PICKUP_ALL (double-click,
both passes).

After every click the oracle prints every slot, the carried stack, the dropped stacks and the packets the
server sends (the synchronizer's slot, carried and data changes and the crafting grid's result packets).
The probe prints the same from beichen-menu's click engine, the server's post-click steps and its
`broadcast_open_menu` diff. Every case opens at state id 0, after its contents are set.

Usage: test_menu_click_parity.py [--count N] [--seed S] [--build DIR]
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

# Menu name -> its slot count: the menu's own slots, then the 36 player slots (`addStandardInventorySlots`).
MENUS = {'player': 46, 'crafting': 46, 'chest9x3': 63, 'chest9x6': 90, 'furnace': 39, 'hopper': 41,
         'dispenser': 45, 'shulker': 63, 'brewing': 41, 'enchant': 38, 'anvil': 39, 'grindstone': 39,
         'smithing': 40, 'stonecutter': 38}
# Item -> its default max stack size (the count the generator draws within).
ITEMS = {'minecraft:stick': 64, 'minecraft:stone': 64, 'minecraft:diamond_sword': 1, 'minecraft:iron_helmet': 1,
         'minecraft:golden_apple': 64, 'minecraft:ender_pearl': 16, 'minecraft:bucket': 16, 'minecraft:dirt': 64,
         'minecraft:book': 64, 'minecraft:lapis_lazuli': 64, 'minecraft:coal': 64, 'minecraft:iron_ingot': 64,
         'minecraft:paper': 64, 'minecraft:glass_bottle': 64, 'minecraft:blaze_powder': 64,
         'minecraft:nether_wart': 64, 'minecraft:redstone': 64, 'minecraft:shulker_box': 1,
         'minecraft:white_shulker_box': 1, 'minecraft:oak_planks': 64, 'minecraft:cobblestone': 64,
         'minecraft:stone_sword': 1, 'minecraft:elytra': 1, 'minecraft:iron_chestplate': 1,
         'minecraft:diamond_leggings': 1, 'minecraft:golden_helmet': 1, 'minecraft:enchanted_book': 1}
# Items with durability: a random damage value, sometimes.
DAMAGEABLE = {'minecraft:diamond_sword', 'minecraft:iron_helmet', 'minecraft:elytra', 'minecraft:iron_chestplate',
              'minecraft:diamond_leggings', 'minecraft:golden_helmet', 'minecraft:stone_sword'}
# Enchantments a stack may carry (curses included: binding is what the armour rules read).
ENCHANTS = ['minecraft:binding_curse', 'minecraft:protection', 'minecraft:sharpness', 'minecraft:unbreaking',
            'minecraft:mending', 'minecraft:vanishing_curse']

PICKUP, QUICK_MOVE, SWAP, CLONE, THROW, QUICK_CRAFT, PICKUP_ALL = range(7)


def stack(rng):
    """A stack spec in `VanillaEnchantOracle.build`'s form, or `None` for the empty slot."""
    name = rng.choice(list(ITEMS))
    most = ITEMS[name]
    spec = {'item': name, 'count': 1 if most == 1 or rng.random() < 0.3 else rng.randint(1, most)}
    if name in DAMAGEABLE and rng.random() < 0.4:
        spec['damage'] = rng.randint(1, 200)
    if rng.random() < 0.25:
        spec['enchants'] = {enchant: rng.randint(1, 3) for enchant in rng.sample(ENCHANTS, rng.randint(1, 2))}
    if rng.random() < 0.05:
        spec['name'] = 'Foo'
    return spec


def slot_pick(rng, size):
    """A clicked slot: usually a window slot, sometimes outside the window (-999)."""
    return -999 if rng.random() < 0.06 else rng.randrange(size)


def drag(rng, size):
    """A QUICK_CRAFT drag: the start, one add per slot, then the end. The header carries the drag type (0 left, 1 right, 2 middle)."""
    mode = rng.randrange(3)
    clicks = [[slot_pick(rng, size), mode << 2, QUICK_CRAFT]]
    for _ in range(rng.randint(1, 5)):
        clicks.append([rng.randrange(size), 1 | (mode << 2), QUICK_CRAFT])
    clicks.append([slot_pick(rng, size), 2 | (mode << 2), QUICK_CRAFT])
    return clicks


def case(rng):
    menu = rng.choice(list(MENUS))
    size = MENUS[menu]
    # Result slots are never set up: vanilla fills them from their inputs only, so a stack there is no reachable state.
    results = {'crafting': {0}, 'player': {0}, 'furnace': {2}, 'anvil': {2}, 'grindstone': {2}, 'smithing': {3},
               'stonecutter': {1}}
    open_slots = [slot for slot in range(size) if slot not in results.get(menu, set())]
    contents = [[slot, stack(rng)] for slot in rng.sample(open_slots, rng.randint(3, min(len(open_slots), 24)))]
    clicks = []
    target = rng.randint(6, 30)
    while len(clicks) < target:
        roll = rng.random()
        if roll < 0.30:
            clicks.append([slot_pick(rng, size), rng.randint(0, 1), PICKUP])
        elif roll < 0.45:
            clicks.append([slot_pick(rng, size), rng.randint(0, 1), QUICK_MOVE])
        elif roll < 0.58:
            clicks.append([rng.randrange(size), rng.choice([0, 1, 2, 3, 4, 5, 6, 7, 8, 40]), SWAP])
        elif roll < 0.63:
            clicks.append([rng.randrange(size), 0, CLONE])
        elif roll < 0.70:
            clicks.append([rng.randrange(size), rng.randint(0, 1), THROW])
        elif roll < 0.78:
            clicks.append([rng.randrange(size), rng.randint(0, 1), PICKUP_ALL])
        else:
            clicks.extend(drag(rng, size))
    carried = stack(rng) if rng.random() < 0.35 else None
    return {'menu': menu, 'creative': rng.random() < 0.25, 'contents': contents, 'carried': carried,
            'clicks': clicks}


def cases(count, seed):
    rng = random.Random(seed)
    return [case(rng) for _ in range(count)]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=400, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/menu-click-parity)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / 'menu-click-parity'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('menu-click-parity', 'VanillaMenuClickOracle', 'menu_click', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaMenuClickOracle / parity-probe menu_click (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    groups = {}
    for i, c in enumerate(generated):
        total, passed = groups.get(c['menu'], (0, 0))
        groups[c['menu']] = (total + 1, passed + (i not in differing))
    for name, (total, passed) in groups.items():
        print(f'  {name:<14} {passed}/{total}')
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} cases match (seed {args.seed}, {len(differing)} mismatched)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
