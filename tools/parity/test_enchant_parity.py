#!/usr/bin/env python3
"""Compare vanilla enchantment behaviour with beichen mc-rules/mc-loot/beichen-menu, case by case.

Each case runs one EnchantmentHelper entry point on both sides: the fishing luck and time of a rod
(`getFishingLuckBonus`, `getFishingTimeReduction`), the trident return acceleration (`getTridentReturnToOwnerAcceleration`),
mending (`modifyDurabilityToRepairFromXp`), the compatibility of an enchantment with a set (`isEnchantmentCompatible`),
the best level over the worn pieces (`getEnchantmentLevel`), the damage protection of worn armour
(`getDamageProtection`) and the weapon's damage value (`modifyDamage`, against a zombie, so smite applies).

The selection ops cover the enchanting-source rules end to end: `applicable` compares
`Enchantment.canEnchant`/`isPrimaryItem` for one item/enchantment pair, `available` compares
`getAvailableEnchantmentResults` over an `options` source (absent = the whole registry, `#tag`, or a
direct list), `select` compares `selectEnchantment` from a seeded `RandomSource.create`, and
`randomly` compares `EnchantRandomlyFunction`'s compatibility filter + `Util.getRandomSafe` +
`Mth.nextInt` level. Those are the exact functions the table, the loot functions, the trades and the
spawn-equipment providers call, so a source that enchants an item it does not support shows up here.

The menu ops run vanilla's own menus over the headless level (no client, no packets):
`table` is `EnchantmentMenu.slotsChanged` (bookshelves counted by `isValidBookShelf`, the three costs,
the clue enchantment and level of each button, and each button's offer list from the private
`getEnchantmentList`, book removal included); `anvil` is `AnvilMenu.setItemName` → `createResult` (repair
with material, same-item durability merge, enchanted-book and incompatible merges, rename cost, the
prior-work penalty, the 40-level "Too Expensive" cap, creative); `grindstone` is `GrindstoneMenu.computeResult`
with `getExperienceFromItem` per input. The oracle is `VanillaEnchantOracle.java`; the probe is
`parity-probe enchant`. Values must match exactly; floats are compared as their IEEE bits.

    tools/parity/test_enchant_parity.py --count 400 --seed 7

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

ENCHANTS = [
    'sharpness', 'smite', 'bane_of_arthropods', 'protection', 'fire_protection', 'blast_protection',
    'projectile_protection', 'feather_falling', 'mending', 'infinity', 'unbreaking', 'looting', 'fortune',
    'silk_touch', 'depth_strider', 'frost_walker', 'luck_of_the_sea', 'lure', 'loyalty', 'impaling', 'power',
]
FISHING = {'luck_of_the_sea': 'fishing_luck', 'lure': 'fishing_time'}
ARMOUR = ['head', 'chest', 'legs', 'feet']
SLOTS = ARMOUR + ['mainhand', 'offhand']

# The 26.3 items and enchantments the selection ops draw from: every one is a real registry entry
# of the pinned release (the `book`/`enchanted_book` pair and the new spear family included, since
# `#minecraft:enchantable/lunge` is exactly the tag the reported bastion sword got wrong).
ITEMS = [
    'minecraft:diamond_sword', 'minecraft:wooden_spear', 'minecraft:diamond_spear',
    'minecraft:golden_boots', 'minecraft:diamond_helmet', 'minecraft:bow', 'minecraft:crossbow',
    'minecraft:trident', 'minecraft:diamond_pickaxe', 'minecraft:iron_axe', 'minecraft:mace',
    'minecraft:fishing_rod', 'minecraft:shield', 'minecraft:elytra', 'minecraft:book',
    'minecraft:enchanted_book', 'minecraft:carrot', 'minecraft:diamond_chestplate',
    'minecraft:netherite_leggings', 'minecraft:turtle_helmet',
]
SELECTION_ENCHANTS = [
    'minecraft:sharpness', 'minecraft:smite', 'minecraft:lunge', 'minecraft:protection',
    'minecraft:soul_speed', 'minecraft:swift_sneak', 'minecraft:efficiency', 'minecraft:loyalty',
    'minecraft:impaling', 'minecraft:riptide', 'minecraft:mending', 'minecraft:wind_burst',
    'minecraft:breach', 'minecraft:fortune', 'minecraft:depth_strider', 'minecraft:fire_aspect',
]
TAGS = ['#minecraft:in_enchanting_table', '#minecraft:on_random_loot', '#minecraft:non_treasure',
        '#minecraft:on_traded_equipment', '#minecraft:on_mob_spawn_equipment']

# Menu ops. Each (item, repair material) pair is one anvil input; a material of None means the item has
# no repair ingredient the generator knows, so the anvil's repair branch is not reached with it.
ANVIL_ITEMS = [
    ('minecraft:diamond_sword', 'minecraft:diamond'), ('minecraft:iron_pickaxe', 'minecraft:iron_ingot'),
    ('minecraft:golden_boots', 'minecraft:gold_ingot'), ('minecraft:diamond_helmet', 'minecraft:diamond'),
    ('minecraft:elytra', 'minecraft:phantom_membrane'), ('minecraft:shield', 'minecraft:oak_planks'),
    ('minecraft:bow', 'minecraft:string'), ('minecraft:fishing_rod', 'minecraft:string'),
    ('minecraft:trident', 'minecraft:prismarine_shard'), ('minecraft:netherite_leggings', 'minecraft:netherite_ingot'),
    ('minecraft:stick', None), ('minecraft:carrot', None), ('minecraft:book', None),
    ('minecraft:enchanted_book', None),
]
DAMAGEABLE = {'minecraft:diamond_sword', 'minecraft:iron_pickaxe', 'minecraft:golden_boots',
              'minecraft:diamond_helmet', 'minecraft:elytra', 'minecraft:shield', 'minecraft:bow',
              'minecraft:fishing_rod', 'minecraft:trident', 'minecraft:netherite_leggings'}
ANVIL_ENCHANTS = [
    'minecraft:sharpness', 'minecraft:smite', 'minecraft:bane_of_arthropods', 'minecraft:protection',
    'minecraft:fire_protection', 'minecraft:unbreaking', 'minecraft:mending', 'minecraft:efficiency',
    'minecraft:looting', 'minecraft:fortune', 'minecraft:silk_touch', 'minecraft:power', 'minecraft:infinity',
    'minecraft:loyalty', 'minecraft:impaling', 'minecraft:riptide', 'minecraft:lunge', 'minecraft:breach',
    'minecraft:depth_strider', 'minecraft:feather_falling', 'minecraft:thorns', 'minecraft:knockback',
    'minecraft:sweeping_edge', 'minecraft:fire_aspect', 'minecraft:frost_walker', 'minecraft:soul_speed',
    'minecraft:swift_sneak', 'minecraft:wind_burst', 'minecraft:density', 'minecraft:quick_charge',
    'minecraft:multishot', 'minecraft:piercing', 'minecraft:channeling', 'minecraft:flame', 'minecraft:punch',
    'minecraft:aqua_affinity', 'minecraft:respiration', 'minecraft:luck_of_the_sea', 'minecraft:lure',
    'minecraft:vanishing_curse', 'minecraft:binding_curse',
]
# Renames stay within the 50-character cap (an over-long name is refused before `createResult`).
NAMES = ['', '', 'Excalibur', 'Pick', 'Foo bar', '   ', 'Gift of the Ender King']
GRIND_ITEMS = ['minecraft:diamond_sword', 'minecraft:iron_pickaxe', 'minecraft:golden_boots',
               'minecraft:diamond_helmet', 'minecraft:elytra', 'minecraft:bow', 'minecraft:stick',
               'minecraft:carrot', 'minecraft:enchanted_book', 'minecraft:book', 'minecraft:shield']
GRIND_ENCHANTS = ANVIL_ENCHANTS[:22] + ['minecraft:vanishing_curse', 'minecraft:binding_curse']
EN_US = json.loads((Path(__file__).resolve().parents[2] / 'crates' / 'data' / 'assets' / 'en_us.json').read_text(encoding='utf-8'))
TABLE_BLOCKERS = ['minecraft:stone', 'minecraft:glass', 'minecraft:short_grass', 'minecraft:tinted_glass',
                  'minecraft:iron_bars', 'minecraft:torch']
MENU_OPS = ['table', 'anvil', 'grindstone']


def enchant_map(rng, names, count):
    picked = rng.sample(names, rng.randint(1, count))
    return {'minecraft:' + name: rng.randint(1, 5) for name in picked}


def source(rng):
    """An `options` HolderSet: absent, a tag reference, or a direct list — the three JSON forms."""
    roll = rng.random()
    if roll < 0.45:
        return None
    if roll < 0.85:
        return rng.choice(TAGS)
    return rng.sample(SELECTION_ENCHANTS, rng.randint(1, 4))

STACKABLE = {'minecraft:stick', 'minecraft:carrot', 'minecraft:book', 'minecraft:diamond', 'minecraft:iron_ingot',
              'minecraft:gold_ingot', 'minecraft:oak_planks', 'minecraft:string', 'minecraft:prismarine_shard',
              'minecraft:netherite_ingot', 'minecraft:phantom_membrane'}


def anvil_stack(rng, name, max_enchants=3):
    """One anvil input: the item, plus the damage, count, repair cost, name and enchantments it may carry.

    A count above one only for a stackable item (a slot clamps a non-stackable stack to one, as the game
    does). The second input carries at most `max_enchants` enchantments: vanilla checks each new one against
    the ones already on the result, so two conflicting new enchantments on the same side depend on the
    `ItemEnchantments` iteration order, which is hash-based in vanilla and not something a harness can pin.
    """
    spec = {'item': name}
    if name in STACKABLE and rng.random() < 0.25:
        spec['count'] = rng.randint(2, 3)
    if name in DAMAGEABLE and rng.random() < 0.5:
        spec['damage'] = rng.randint(1, 200)
    if rng.random() < 0.3:
        spec['repair_cost'] = rng.choice([0, 1, 3, 7, 15, 31])
    if rng.random() < 0.25:
        spec['name'] = rng.choice(NAMES[2:])
    if name == 'minecraft:enchanted_book' or (name != 'minecraft:book' and rng.random() < 0.5):
        spec['enchants'] = {e: rng.randint(1, 5) for e in rng.sample(ANVIL_ENCHANTS, rng.randint(1, max_enchants))}
    return spec


def item_title(item):
    """`Item.getHoverName` of an unnamed item: its `item.minecraft.*` template in the en_us table."""
    return EN_US['item.' + item.replace(':', '.', 1)]


def anvil_case(rng):
    name, material = rng.choice(ANVIL_ITEMS)
    left = anvil_stack(rng, name)
    roll = rng.random()
    # Renaming to the item's own translated name is a no-op rename (`AnvilMenu.createResult` compares the new name
    # with `getHoverName`), so a share of the names are exactly that.
    new_name = item_title(name) if rng.random() < 0.3 else rng.choice(NAMES)
    out = {'op': 'anvil', 'left': left, 'name': new_name, 'creative': rng.random() < 0.15}
    if roll < 0.15:
        pass
    elif roll < 0.35:
        if material is not None:
            out['right'] = {'item': material, 'count': rng.randint(1, 3)}
    elif roll < 0.6:
        out['right'] = anvil_stack(rng, name, max_enchants=1)
    elif roll < 0.85:
        out['right'] = {'item': 'minecraft:enchanted_book',
                        'enchants': {e: rng.randint(1, 5) for e in rng.sample(ANVIL_ENCHANTS, 1)}}
    else:
        other, _ = rng.choice(ANVIL_ITEMS)
        out['right'] = anvil_stack(rng, other, max_enchants=1)
    return out


def grindstone_stack(rng, name):
    spec = {'item': name}
    if name in DAMAGEABLE and rng.random() < 0.5:
        spec['damage'] = rng.randint(1, 300)
    if rng.random() < 0.3 and name in ('minecraft:stick', 'minecraft:carrot'):
        spec['count'] = 2
    if name == 'minecraft:enchanted_book' or (name != 'minecraft:book' and rng.random() < 0.6):
        spec['enchants'] = {e: rng.randint(1, 5) for e in rng.sample(GRIND_ENCHANTS, rng.randint(1, 4))}
    return spec


def grindstone_case(rng):
    top = grindstone_stack(rng, rng.choice(GRIND_ITEMS)) if rng.random() < 0.9 else None
    if top is not None and rng.random() < 0.5:
        bottom = grindstone_stack(rng, top['item'])
    elif rng.random() < 0.5:
        bottom = grindstone_stack(rng, rng.choice(GRIND_ITEMS))
    else:
        bottom = None
    out = {'op': 'grindstone'}
    if top is not None:
        out['top'] = top
    if bottom is not None:
        out['bottom'] = bottom
    return out


def table_case(rng):
    """A table with a random set of bookshelf offsets, each mid cell either air or a blocker, plus an item and seed."""
    cells = {}
    for x in range(-2, 3):
        for y in (0, 1):
            for z in range(-2, 3):
                if abs(x) != 2 and abs(z) != 2:
                    continue
                if rng.random() < 0.6:
                    cells[(x, y, z)] = 'minecraft:bookshelf'
                if rng.random() < 0.35:
                    cells[(int(x / 2), y, int(z / 2))] = rng.choice(TABLE_BLOCKERS)
    blocks = [[x, y, z, name] for (x, y, z), name in sorted(cells.items())]
    return {'op': 'table', 'item': rng.choice(ITEMS), 'seed': rng.randint(-(2 ** 31), 2 ** 31 - 1),
            'blocks': blocks}


def case(rng, n):
    """One case, cycling through the ops so every one is covered at any count of 16 or more."""
    op = n % (13 + len(MENU_OPS))
    if op == 0:
        return {'op': 'fishing_luck', 'rod': enchant_map(rng, ['luck_of_the_sea'], 1)}
    if op == 1:
        return {'op': 'fishing_time', 'rod': enchant_map(rng, ['lure'], 1)}
    if op == 2:
        return {'op': 'trident_return', 'weapon': enchant_map(rng, ['loyalty'], 1)}
    if op == 3:
        durability = rng.choice([0, 1, 7, 100, 1000])
        return {'op': 'mending', 'weapon': enchant_map(rng, ['mending', 'unbreaking'], 2),
                'durability': durability}
    if op == 4:
        pool = rng.sample(ENCHANTS, rng.randint(0, 3))
        target = rng.choice(ENCHANTS)
        return {'op': 'compatible', 'existing': ['minecraft:' + name for name in pool],
                'target': 'minecraft:' + target}
    if op == 5:
        worn = {slot: enchant_map(rng, ENCHANTS, 2) for slot in rng.sample(SLOTS, rng.randint(1, 4))}
        return {'op': 'level', 'slots': worn, 'enchantment': 'minecraft:' + rng.choice(ENCHANTS)}
    if op == 6:
        worn = {slot: enchant_map(rng, ['protection', 'fire_protection', 'blast_protection',
                                        'projectile_protection', 'feather_falling'], 2)
                for slot in rng.sample(ARMOUR, rng.randint(1, 4))}
        return {'op': 'damage_protection', 'slots': worn}
    if op == 7:
        return {'op': 'modify_damage', 'weapon': enchant_map(rng, ['sharpness', 'smite', 'bane_of_arthropods',
                                                                  'power', 'impaling'], 2),
                'base': rng.choice([0.5, 1.0, 4.5, 7.0])}
    if op == 8:
        return {'op': 'mending', 'weapon': {}, 'durability': rng.randint(0, 500)}
    if op == 9:
        return {'op': 'applicable', 'item': rng.choice(ITEMS),
                'enchantment': rng.choice(SELECTION_ENCHANTS)}
    if op == 10:
        out = {'op': 'available', 'item': rng.choice(ITEMS), 'cost': rng.randint(1, 60)}
        options = source(rng)
        if options is not None:
            out['options'] = options
        return out
    if op == 11:
        out = {'op': 'select', 'item': rng.choice(ITEMS), 'cost': rng.randint(1, 60),
               'seed': rng.randint(-(2 ** 31), 2 ** 31 - 1)}
        options = source(rng)
        if options is not None:
            out['options'] = options
        return out
    if op == 12:
        out = {'op': 'randomly', 'item': rng.choice(ITEMS), 'only_compatible': rng.random() < 0.6,
               'seed': rng.randint(-(2 ** 31), 2 ** 31 - 1)}
        options = source(rng)
        if options is not None:
            out['options'] = options
        return out
    if op == 13:
        return table_case(rng)
    if op == 14:
        return anvil_case(rng)
    return grindstone_case(rng)


def cases(count, seed):
    rng = random.Random(seed)
    return [case(rng, n) for n in range(count)]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=400, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/enchant-parity)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / 'enchant-parity'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('enchant-parity', 'VanillaEnchantOracle', 'enchant', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaEnchantOracle / parity-probe enchant')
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
