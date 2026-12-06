#!/usr/bin/env python3
"""Compare item wear (durability) with vanilla 26.3, case by case, for the same RNG state.

Four ops, each run on both sides with the same inputs and a fresh RNG per case (`RandomSource.create(seed)` on the
level, the legacy LCG the Unbreaking rolls draw from):

- `hurt`: `ItemStack.hurtAndBreak` for one stack: Unbreaking (`EnchantmentHelper.processDurabilityChange`), the owner
  gate (no player, a survival player, or a creative player whose `hasInfiniteMaterials` makes it a no-op), clamping to
  the maximum, the break (the stack goes to count 0), the broken item and the break event of the slot.
  Rust: `mc_rules::durability::hurt_and_break`.
- `armor`: `getDamageAfterArmorAbsorb` of a player wearing up to four diamond armour pieces (`hurtArmor` →
  `doHurtEquipment`): which pieces take `max(1, damage / 4)`, the `bypasses_armor` gate, the creative gate, and the
  break of each piece in FEET, LEGS, CHEST, HEAD order. Rust: the armour step of `damage::hurt`, then
  `hurt_and_break` per piece.
- `mine`: `Item.mineBlock` for a tool breaking a block: `damage_per_block` from the tool component, no damage on a
  block of destroy speed 0 (torch, short grass) and damage on bedrock (destroy speed -1). Rust:
  `durability::mine_block_damage` plus `hurt_and_break`.
- `weapon`: `ItemStack.postHurtEnemy`: the `minecraft:weapon` component's `item_damage_per_attack` (sword 1, mace and
  trident by their component, none for a bow). Rust: `weapon_per_attack` plus `hurt_and_break`.
- `thorns`: `EnchantmentHelper.doPostAttackEffects` on a player wearing armour, hit by a player. Thorns' chance roll
  (`0.15 × level`), the `damage_entity` amount (1-5, `thorns.json`) drawn from the attacker's random, and the
  `change_item_damage` of 2 on the victim's own piece with the victim as owner. Rust: `mc_rules::enchant::victim_post_attack_effects`.

The oracle is `VanillaDurabilityOracle.java`, the probe is `parity-probe durability`. Every output line ends with
`rng=` (the next `nextInt(1000000)` of the level RNG), so a case also fails when the two sides drew a different number
of rolls. Values are integers and names, so the outputs diff byte for byte.

    tools/parity/test_durability_parity.py --count 2000 --seed 7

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

# Maximum durability per item (`minecraft:max_damage` in 26.3).
MAX_DAMAGE = {
    'minecraft:diamond_sword': 1561, 'minecraft:diamond_pickaxe': 1561, 'minecraft:iron_axe': 250,
    'minecraft:shears': 238, 'minecraft:bow': 384, 'minecraft:flint_and_steel': 64, 'minecraft:elytra': 432,
    'minecraft:shield': 336, 'minecraft:trident': 250, 'minecraft:mace': 131, 'minecraft:fishing_rod': 64,
    'minecraft:diamond_chestplate': 528, 'minecraft:diamond_helmet': 363, 'minecraft:diamond_boots': 429,
    'minecraft:diamond_leggings': 495,
}
HURT_ITEMS = list(MAX_DAMAGE)
ARMOR_ITEMS = {
    'feet': 'minecraft:diamond_boots', 'legs': 'minecraft:diamond_leggings',
    'chest': 'minecraft:diamond_chestplate', 'head': 'minecraft:diamond_helmet',
}
# Damage types with and without `bypasses_armor` (magic, starve and indirect_magic bypass it in 26.3).
ARMOR_DAMAGE_TYPES = [
    'minecraft:mob_attack', 'minecraft:player_attack', 'minecraft:arrow', 'minecraft:fall', 'minecraft:generic',
    'minecraft:explosion', 'minecraft:magic', 'minecraft:starve', 'minecraft:indirect_magic', 'minecraft:thorns',
]
MINE_CASES = [
    ('minecraft:diamond_pickaxe', 'minecraft:stone'), ('minecraft:diamond_pickaxe', 'minecraft:glass'),
    ('minecraft:diamond_pickaxe', 'minecraft:torch'), ('minecraft:diamond_pickaxe', 'minecraft:bedrock'),
    ('minecraft:diamond_sword', 'minecraft:oak_leaves'), ('minecraft:diamond_sword', 'minecraft:short_grass'),
    ('minecraft:diamond_sword', 'minecraft:cobweb'), ('minecraft:iron_axe', 'minecraft:grass_block'),
    ('minecraft:shears', 'minecraft:oak_leaves'), ('minecraft:shears', 'minecraft:stone'),
    ('minecraft:bow', 'minecraft:stone'), ('minecraft:elytra', 'minecraft:stone'),
]
WEAPON_ITEMS = ['minecraft:diamond_sword', 'minecraft:iron_axe', 'minecraft:mace', 'minecraft:trident',
                'minecraft:bow', 'minecraft:shield', 'minecraft:shears', 'minecraft:diamond_pickaxe']
SLOTS = ['mainhand', 'offhand', 'head', 'chest', 'legs', 'feet']


def enchants_for(rng, levels=3):
    """`minecraft:unbreaking` at a random level, or none."""
    return {'minecraft:unbreaking': rng.randint(1, levels)} if rng.random() < 0.7 else {}


def worn_damage(rng, item):
    """Durability near the maximum half the time, so breaks happen."""
    top = MAX_DAMAGE[item]
    if rng.random() < 0.5:
        return top - rng.randint(1, 6)
    return rng.randint(0, top - 1)


def hurt_case(rng):
    item = rng.choice(HURT_ITEMS)
    return {'op': 'hurt', 'item': item, 'enchants': enchants_for(rng), 'damage': worn_damage(rng, item),
            'amount': rng.choice([1, 1, 2, 3, 5, 9, 2000]),
            'owner': rng.choice(['none', 'player', 'player', 'creative']),
            'slot': rng.choice(SLOTS), 'seed': rng.randint(0, 2**31 - 1)}


def armor_case(rng):
    slots = {}
    for name, item in ARMOR_ITEMS.items():
        if rng.random() < 0.8:
            slots[name] = {'item': item, 'enchants': enchants_for(rng), 'damage': worn_damage(rng, item)}
    if not slots:
        slots['chest'] = {'item': ARMOR_ITEMS['chest'], 'enchants': {}, 'damage': 0}
    return {'op': 'armor', 'damage_type': rng.choice(ARMOR_DAMAGE_TYPES),
            'damage': rng.randint(0, 160) / 8, 'creative': rng.random() < 0.15,
            'slots': slots, 'seed': rng.randint(0, 2**31 - 1)}


def mine_case(rng):
    item, block = rng.choice(MINE_CASES)
    return {'op': 'mine', 'item': item, 'enchants': enchants_for(rng), 'damage': worn_damage(rng, item),
            'block': block, 'creative': rng.random() < 0.15, 'seed': rng.randint(0, 2**31 - 1)}


def weapon_case(rng):
    item = rng.choice(WEAPON_ITEMS)
    damage = worn_damage(rng, item) if item in MAX_DAMAGE else 0
    return {'op': 'weapon', 'item': item, 'enchants': enchants_for(rng), 'damage': damage,
            'creative': rng.random() < 0.15, 'seed': rng.randint(0, 2**31 - 1)}


def thorns_case(rng):
    """Armour pieces, some with thorns at a random level: `EnchantmentHelper.doPostAttackEffects` of a player hit by a player."""
    slots = {}
    for name, item in ARMOR_ITEMS.items():
        if rng.random() < 0.8:
            enchants = enchants_for(rng)
            if rng.random() < 0.8:
                enchants['minecraft:thorns'] = rng.randint(1, 3)
            slots[name] = {'item': item, 'enchants': enchants, 'damage': worn_damage(rng, item)}
    if not slots:
        slots['chest'] = {'item': ARMOR_ITEMS['chest'], 'enchants': {'minecraft:thorns': 1}, 'damage': 0}
    return {'op': 'thorns', 'creative': rng.random() < 0.15, 'slots': slots, 'seed': rng.randint(0, 2**31 - 1)}


BUILDERS = [('hurt', hurt_case, 4), ('armor', armor_case, 3), ('mine', mine_case, 2), ('weapon', weapon_case, 2),
            ('thorns', thorns_case, 3)]


def cases(count, seed):
    """`count` cases, cycling the ops with their weights so every op is exercised at any count."""
    rng = random.Random(seed)
    wheel = [build for _, build, weight in BUILDERS for _ in range(weight)]
    return [wheel[i % len(wheel)](rng) for i in range(count)]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=2000, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/durability-parity-<seed>)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'durability-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('durability-parity', 'VanillaDurabilityOracle', 'durability', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaDurabilityOracle / parity-probe durability (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    per_op = {}
    for i, case in enumerate(generated):
        total, bad = per_op.get(case['op'], (0, 0))
        per_op[case['op']] = (total + 1, bad + (i in differing))
    for name, (total, bad) in sorted(per_op.items()):
        print(f'  {name}: {total - bad}/{total}')
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
