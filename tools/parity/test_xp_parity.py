#!/usr/bin/env python3
"""Compare vanilla experience values with beichen mc-rules, case by case.

Each case runs one XP function on both sides. The oracle is `VanillaXpOracle.java`, which runs vanilla's own code
on a headless level; the probe is `parity-probe xp`, which runs `mc_rules::experience` (the functions the server's
XP paths call) and `mc_rules::enchant::process_block_experience`:

- `points`: `Player.giveExperiencePoints` (Player) from a level, progress and total, for a signed
  amount. The result is the level, the progress's IEEE bits and the total.
- `levels`: `Player.giveExperienceLevels` (Player), signed, including a level that goes negative.
- `enchant_cost`: `Player.onEnchantmentPerformed` (Player), the enchanting-table cost.
- `needed`: `Player.getXpNeededForNextLevel` (Player), every level band.
- `orb_split`: the pieces of an award, `ExperienceOrb.getExperienceValue` (ExperienceOrb) in the
  `awardWithDirection` loop (ExperienceOrb), with the band edges of the thresholds.
- `block_xp`: `DropExperienceBlock.xpRange.sample(random)` then `processBlockExperience` (Block) with a
  diamond pickaxe, Silk Touch or not (`BlockBehaviour` silk gate: `block_experience` is set to 0, Enchantments).

Not covered by the oracle (audited in code, see the report of the slice): redstone ore (`RedStoneOreBlock`),
the sculk sensor, calibrated sensor and shrieker (`tryDropExperience(…, ConstantInt.of(5))` in a method body, not a
field), since their ranges are not readable by reflection. Mob, breeding, fishing, furnace and trade XP go through
entity code paths the harness does not build; they are checked by the testkit tests of their owners.

    tools/parity/test_xp_parity.py --count 400 --seed 7

The report gives pass/total per op group and the total; exit status is 1 on any difference. Floats are compared as
their IEEE bits.
"""
import argparse
import json
import random
import struct
from pathlib import Path

try:
    from . import oracle_harness as oracle
    from . import pin
except ImportError:
    import oracle_harness as oracle
    import pin

OPS = ['points', 'levels', 'enchant_cost', 'needed', 'orb_split', 'block_xp', 'mob', 'set_points', 'set_levels', 'repair']
INT_MAX = 2 ** 31 - 1
# Orb-value band edges (ExperienceOrb.getExperienceValue thresholds and their neighbours).
SPLIT_EDGES = [0, 1, 2, 3, 6, 7, 16, 17, 36, 37, 72, 73, 148, 149, 306, 307, 616, 617, 1236, 1237, 2476, 2477]
# DropExperienceBlock blocks whose xpRange the oracle reads by reflection (see the module docstring).
BLOCKS = [
    'minecraft:gold_ore', 'minecraft:deepslate_gold_ore', 'minecraft:iron_ore', 'minecraft:deepslate_iron_ore',
    'minecraft:coal_ore', 'minecraft:deepslate_coal_ore', 'minecraft:nether_gold_ore', 'minecraft:lapis_ore',
    'minecraft:deepslate_lapis_ore', 'minecraft:diamond_ore', 'minecraft:deepslate_diamond_ore',
    'minecraft:emerald_ore', 'minecraft:deepslate_emerald_ore', 'minecraft:nether_quartz_ore',
    'minecraft:copper_ore', 'minecraft:deepslate_copper_ore', 'minecraft:sculk', 'minecraft:sculk_catalyst',
]


# Mob types whose getBaseExperienceReward and shouldDropExperience the oracle reads from real mobs (Mob subclasses).
MOB_TYPES = [
    'minecraft:zombie', 'minecraft:husk', 'minecraft:drowned', 'minecraft:zombie_villager', 'minecraft:zombified_piglin',
    'minecraft:skeleton', 'minecraft:stray', 'minecraft:bogged', 'minecraft:creeper', 'minecraft:spider',
    'minecraft:cave_spider', 'minecraft:enderman', 'minecraft:silverfish', 'minecraft:blaze', 'minecraft:breeze',
    'minecraft:creaking', 'minecraft:endermite', 'minecraft:evoker', 'minecraft:illusioner', 'minecraft:pillager',
    'minecraft:vindicator', 'minecraft:witch', 'minecraft:ravager', 'minecraft:giant', 'minecraft:guardian',
    'minecraft:elder_guardian', 'minecraft:phantom', 'minecraft:ghast', 'minecraft:shulker', 'minecraft:vex',
    'minecraft:warden', 'minecraft:wither', 'minecraft:zoglin', 'minecraft:hoglin', 'minecraft:piglin',
    'minecraft:piglin_brute', 'minecraft:sheep', 'minecraft:rabbit', 'minecraft:horse',
    'minecraft:llama', 'minecraft:camel', 'minecraft:armadillo', 'minecraft:tadpole', 'minecraft:sniffer',
    'minecraft:strider',
    'minecraft:bee', 'minecraft:dolphin', 'minecraft:squid', 'minecraft:glow_squid', 'minecraft:cod',
    'minecraft:pufferfish', 'minecraft:slime', 'minecraft:magma_cube', 'minecraft:sulfur_cube',
    'minecraft:happy_ghast', 'minecraft:nautilus', 'minecraft:camel_husk',
    'minecraft:skeleton_horse', 'minecraft:zombie_horse', 'minecraft:ender_dragon', 'minecraft:iron_golem',
    'minecraft:bat', 'minecraft:allay',
]
# Equipment the mob cases wear, by slot, and the drop chances they draw from (DropChances: <= 1.0 gains XP, > 1.0 is kept).
EQUIP_ITEMS = {
    'mainhand': 'minecraft:iron_sword', 'offhand': 'minecraft:shield', 'feet': 'minecraft:iron_boots',
    'legs': 'minecraft:iron_leggings', 'chest': 'minecraft:iron_chestplate', 'head': 'minecraft:iron_helmet',
    'body': 'minecraft:iron_chestplate', 'saddle': 'minecraft:saddle',
}
CHANCES = [0.085, 0.0, 0.5, 1.0, 1.5, 2.0]

def float_bits(value):
    """The IEEE bits of a float32, as the oracle reads them."""
    return struct.unpack('>i', struct.pack('>f', value))[0]


def progress(rng):
    """A bar fraction in [0, 1), with the edges that round differently (0, just below 1, exact halves)."""
    roll = rng.random()
    if roll < 0.1:
        return 0.0
    if roll < 0.2:
        return float(struct.unpack('>f', struct.pack('>i', float_bits(0.99999994)))[0])
    if roll < 0.3:
        return rng.choice([0.5, 0.25, 0.75])
    return struct.unpack('>f', struct.pack('>f', rng.random()))[0]


def total(rng):
    if rng.random() < 0.15:
        return rng.randint(INT_MAX - 60, INT_MAX)
    return rng.randint(0, 20000)


def bar(rng):
    level = rng.randint(0, 40)
    return {'level': level, 'progress_bits': float_bits(progress(rng)), 'total': total(rng)}


# Mob types that can be babies: zombie family and hoglin/piglin (Monster or AgeableMob), and the ageable animals. A baby
# flag on any other type would be a state no mob has, since LivingEntity.isBaby is false for it.
BABY_TYPES = {
    'minecraft:zombie', 'minecraft:husk', 'minecraft:drowned', 'minecraft:zombie_villager', 'minecraft:zombified_piglin',
    'minecraft:hoglin', 'minecraft:piglin', 'minecraft:piglin_brute', 'minecraft:chicken', 'minecraft:cow',
    'minecraft:mooshroom', 'minecraft:sheep', 'minecraft:pig', 'minecraft:rabbit', 'minecraft:wolf', 'minecraft:horse',
    'minecraft:llama', 'minecraft:camel', 'minecraft:camel_husk', 'minecraft:armadillo', 'minecraft:frog',
    'minecraft:sniffer', 'minecraft:strider', 'minecraft:bee', 'minecraft:dolphin', 'minecraft:squid',
    'minecraft:glow_squid', 'minecraft:villager', 'minecraft:sulfur_cube', 'minecraft:nautilus',
    'minecraft:zombie_nautilus', 'minecraft:skeleton_horse', 'minecraft:zombie_horse',
}


def mob_case(rng):
    mob_type = rng.choice(MOB_TYPES)
    out = {'type': mob_type, 'baby': mob_type in BABY_TYPES and rng.random() < 0.35, 'seed': rng.randint(-(2 ** 63), 2 ** 63 - 1)}
    if mob_type in ('minecraft:slime', 'minecraft:magma_cube'):
        out['size'] = rng.randint(1, 6)
    if mob_type == 'minecraft:chicken':
        out['jockey'] = rng.random() < 0.5
    out['equip'] = [
        {'slot': slot, 'item': item, 'chance': float_bits(rng.choice(CHANCES))}
        for slot, item in EQUIP_ITEMS.items() if rng.random() < 0.35
    ]
    return out


# Equipment the repair cases wear, in EquipmentSlot.VALUES order, with damageable items (ItemStack.isDamaged).
REPAIR_SLOTS = {
    'mainhand': 'minecraft:iron_sword', 'offhand': 'minecraft:shield', 'feet': 'minecraft:iron_boots',
    'legs': 'minecraft:iron_leggings', 'chest': 'minecraft:iron_chestplate', 'head': 'minecraft:diamond_helmet',
}


def repair_case(rng):
    worn = []
    for slot, item in REPAIR_SLOTS.items():
        if rng.random() < 0.7:
            worn.append({'slot': slot, 'item': item, 'damage': rng.choice([0, 1, 7, 40, 150]), 'mending': rng.random() < 0.6})
    return {'amount': rng.choice([1, 2, 3, 5, 9, 13, 17, 25, 37, 73, 149, 307]),
            'seed': rng.randint(-(2 ** 63), 2 ** 63 - 1), 'items': worn}


def case(rng, n):
    op = OPS[n % len(OPS)]
    if op == 'points':
        out = bar(rng)
        out['amount'] = rng.choice([rng.randint(-40, 40), rng.randint(-600, 600), rng.randint(-3000, 3000)])
    elif op == 'levels':
        out = bar(rng)
        out['amount'] = rng.choice([rng.randint(-40, 40), rng.randint(-45, 45)])
    elif op == 'enchant_cost':
        out = bar(rng)
        out['cost'] = rng.randint(1, 30)
    elif op == 'needed':
        out = {'level': rng.randint(0, 70)}
    elif op == 'orb_split':
        out = {'amount': rng.choice(SPLIT_EDGES) if rng.random() < 0.4 else rng.randint(0, 5000)}
    elif op == 'mob':
        out = mob_case(rng)
    elif op in ('set_points', 'set_levels'):
        out = bar(rng)
        out['amount'] = rng.randint(0, 130) if op == 'set_points' else rng.randint(0, 45)
    elif op == 'repair':
        out = repair_case(rng)
    else:
        out = {'block': rng.choice(BLOCKS), 'silk': rng.random() < 0.4,
               'seed': rng.randint(-(2 ** 63), 2 ** 63 - 1), 'draws': rng.randint(1, 8)}
    out['op'] = op
    return out


def cases(count, seed):
    rng = random.Random(seed)
    return [case(rng, n) for n in range(count)]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=400, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/xp-parity)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / 'xp-parity'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('xp-parity', 'VanillaXpOracle', 'xp', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaXpOracle / parity-probe xp (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    groups = {}
    for i, c in enumerate(generated):
        total_, passed = groups.get(c['op'], (0, 0))
        groups[c['op']] = (total_ + 1, passed + (i not in differing))
    for op in OPS:
        if op in groups:
            total_, passed = groups[op]
            print(f'  {op:<14} {passed}/{total_}')
    total_ = len(generated)
    print(f'{release}: {total_ - len(differing)}/{total_} compared cases match ({len(differing)} behaviour mismatches)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
