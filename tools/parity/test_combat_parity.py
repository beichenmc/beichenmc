#!/usr/bin/env python3
"""Compare vanilla damage and melee numbers with beichen's combat rules, case by case.

Twelve ops, each run on both sides with the same inputs:

- `hurt`: the two steps `LivingEntity.actuallyHurt` runs on the damage (`getDamageAfterArmorAbsorb`, then
  `getDamageAfterMagicAbsorb`: the resistance effect, the `bypasses_*` damage tags, the 20-point protection cap of
  `CombatRules`). The Rust side is `mc_rules::damage::hurt`, the full pipeline with every early-out off.
- `absorb`: `hurt`'s armor and magic steps, then the absorption hearts (`actuallyHurt` lines 1964-1972), with the
  absorption set through the real `setAbsorptionAmount`. Output: the damage dealt and the absorption left.
- `knockback`: `LivingEntity.getKnockback` for a sword with a knockback enchantment.
- `strength`: `Player.getCurrentItemAttackStrengthDelay`, `getAttackStrengthScale(0.5)` and `baseDamageScaleFactor`
  for a generated `ATTACK_SPEED` (doubles, as weapon modifiers leave them: `4.0 + -2.4` is not exactly `1.6`).
- `crit`: the `Player.canCriticalAttack` gate.
- `attack`: the damage numbers of `Player.attack` (base damage, enchanted boost, scale, crit, sprint knockback) and
  the sweep gate and damage of `doSweepAttack` (`Player`), against a zombie, through
  `mc_rules::attack::player_attack`.
- `block`: `applyItemBlocking` for a shield: the blocking angle (the vanilla view-vector and normalize expressions),
  `BlocksAttacks.resolveBlockedDamage` with the shield's real `blocks_attacks` component (angle, reductions, the
  `bypassed_by` tag), the durability loss (`ItemDamageFunction.apply`) and the axe disable ticks.
- `difficulty`: `Player.hurtServer` difficulty scaling for a source that does or does not scale
  (`DamageSource.scalesWithDifficulty` on a player, a living mob or no causing entity).
- `fire`: `EnchantmentHelper.doPostAttackEffects` for a fire aspect sword: the victim's remaining fire ticks.
- `impale`: `EnchantmentHelper.modifyDamage` for impaling against a target type (the sensitive tag).
- `punch`: `AbstractArrow.doKnockback` for an arrow shot from a punch bow, with the target's knockback resistance.
- `arrow`: `AbstractArrow.onHitEntity` damage (the speed rounded to float first, the bow's power).

The oracle is `VanillaCombatOracle.java`, the probe is `parity-probe combat`. Values must match exactly: floats are
compared as their IEEE bits (doubles as 16 hex digits). Damage inputs are multiples of 1/8, which both sides parse
exactly. The arrow crit bonus is random: it is covered by a range test in the rules crate, not here.

    tools/parity/test_combat_parity.py --count 2000 --seed 7

The report gives pass/total per op and the total; exit status is 1 on any difference.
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

# Damage types that reach the armour and resistance steps without a helmet, fire, freeze or drowning branch of
# `hurt` (those branches are outside this harness; see the module docstring).
DAMAGE_TYPES = [
    'minecraft:generic', 'minecraft:magic', 'minecraft:mob_attack', 'minecraft:player_attack', 'minecraft:arrow',
    'minecraft:trident', 'minecraft:fall', 'minecraft:wither', 'minecraft:starve', 'minecraft:thorns',
    'minecraft:indirect_magic', 'minecraft:out_of_world', 'minecraft:cactus', 'minecraft:explosion',
    'minecraft:dragon_breath', 'minecraft:sonic_boom', 'minecraft:lava', 'minecraft:outside_border',
    'minecraft:in_fire', 'minecraft:freeze',
]
# Entity types for the impaling sweep: the sensitive tag's members and ones it does not cover.
IMPALE_TARGETS = [
    'minecraft:zombie', 'minecraft:drowned', 'minecraft:squid', 'minecraft:glow_squid', 'minecraft:dolphin',
    'minecraft:guardian', 'minecraft:elder_guardian', 'minecraft:cow', 'minecraft:cod', 'minecraft:turtle',
]
PROTECTIONS = ['minecraft:protection', 'minecraft:fire_protection', 'minecraft:blast_protection',
               'minecraft:projectile_protection']
SLOTS = ['feet', 'legs', 'chest', 'head']
# Attack speed as weapon modifiers leave it: 4.0 plus the item's modifier, which is not exact in binary.
SPEED_MODIFIERS = [-3.1, -2.8, -2.4, -2.0, -2.9, -3.0, -1.0, -3.2, -2.5]
ATTACK_DAMAGE = [1.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]
DIFFICULTIES = ['peaceful', 'easy', 'normal', 'hard']
CAUSERS = ['none', 'zombie', 'player']
# Shield yaw and the offset of the source from the view vector, in degrees: the 90 degree boundary is the case.
YAWS = [0.0, 45.0, -30.0, 90.0, 179.5, 270.0, 359.25, 12.5]
OFFSETS = [0.0, 30.0, 60.0, 89.0, 90.0, 91.0, 120.0, 150.0, 180.0]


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
            slots[slot] = enchants_for(rng, PROTECTIONS, 4)
    return slots


def damage_eighths(rng, high):
    return rng.randint(0, high * 8) / 8


def hurt_case(rng):
    case = {'op': 'hurt', 'damage_type': rng.choice(DAMAGE_TYPES), 'damage': damage_eighths(rng, 60),
            'armor': rng.choice([0, 1, 2, 5, 8, 10, 12, 15, 18, 20, 25, 30]) + rng.choice([0, 0, 0.5]),
            'armor_toughness': rng.choice([0, 2, 4, 8, 9, 12]) + rng.choice([0, 0, 0.5]), 'slots': armour(rng)}
    if rng.random() < 0.5:
        case['resistance'] = rng.randint(0, 4)
    return case


def absorb_case(rng):
    case = hurt_case(rng)
    case['op'] = 'absorb'
    # Golden apples give 4 or 8 absorption points per tier; the eighths cover fractional absorption too.
    case['absorption'] = rng.choice([0.0, 0.5, 4.0, 8.0, 16.0, 40.0]) if rng.random() < 0.7 else damage_eighths(rng, 20)
    return case


def knockback_case(rng):
    return {'op': 'knockback', 'damage_type': rng.choice(DAMAGE_TYPES), 'attack_knockback': rng.choice([0.0, 0.5, 1.0]),
            'weapon': {'minecraft:knockback': rng.randint(1, 2)} if rng.random() < 0.8 else {}}


def strength_case(rng):
    speed = 4.0 + rng.choice(SPEED_MODIFIERS) if rng.random() < 0.8 else round(rng.uniform(0.5, 4.5), 3)
    return {'op': 'strength', 'attack_speed': speed, 'ticks': rng.randint(0, 40)}


def movement(rng):
    return {'sprint': rng.random() < 0.3, 'ground': rng.random() < 0.7,
            'fall': rng.choice([0.0, 0.0, 0.5, 1.0, 2.25, 4.0]), 'climb': rng.random() < 0.05,
            'water': rng.random() < 0.05, 'blind': rng.random() < 0.05, 'passenger': rng.random() < 0.05}


def crit_case(rng):
    case = {'op': 'crit', 'attack_speed': 4.0, 'ticks': 0}
    case.update(movement(rng))
    return case


def attack_case(rng):
    weapon = enchants_for(rng, ['minecraft:sharpness', 'minecraft:smite', 'minecraft:bane_of_arthropods',
                                'minecraft:knockback', 'minecraft:fire_aspect'], 5)
    case = {'op': 'attack', 'attack_damage': rng.choice(ATTACK_DAMAGE), 'attack_speed': 4.0 + rng.choice(SPEED_MODIFIERS),
            'attack_knockback': rng.choice([0.0, 0.5]), 'ticks': rng.randint(0, 40), 'weapon': weapon,
            'sweeping': rng.choice([0.0, 0.0, 0.5, 0.75]),
            'movement_speed': rng.choice([0.1, 0.1, 0.13]),
            'known': [rng.choice([0.0, 0.0, 0.05, 0.1, 0.2, 0.3]), rng.choice([0.0, 0.0, 0.05, 0.1, 0.2])]}
    case.update(movement(rng))
    return case


def shield_source(rng):
    """A source position at `OFFSETS` degrees from the shield's view direction, or a coincident one (a zero vector)."""
    yaw = rng.choice(YAWS)
    if rng.random() < 0.05:
        return yaw, 0.5, 0.5
    off = rng.choice(OFFSETS)
    direction = math.radians(-yaw + off)
    return yaw, round(0.5 + 2.0 * math.sin(direction), 6), round(0.5 + 2.0 * math.cos(direction), 6)


def block_case(rng):
    yaw, sx, sz = shield_source(rng)
    return {'op': 'block', 'damage_type': rng.choice(DAMAGE_TYPES), 'damage': damage_eighths(rng, 20),
            'yaw': yaw, 'sx': sx, 'sz': sz, 'axe': rng.random() < 0.3}


def difficulty_case(rng):
    return {'op': 'difficulty', 'damage_type': rng.choice(DAMAGE_TYPES), 'damage': damage_eighths(rng, 30),
            'causer': rng.choice(CAUSERS), 'difficulty': rng.choice(DIFFICULTIES),
            'attack_speed': 4.0, 'ticks': 0}


def fire_case(rng):
    return {'op': 'fire', 'attack_speed': 4.0, 'ticks': 0,
            'weapon': enchants_for(rng, ['minecraft:fire_aspect', 'minecraft:sharpness'], 2)}


def impale_case(rng):
    return {'op': 'impale', 'target': rng.choice(IMPALE_TARGETS), 'base': damage_eighths(rng, 12),
            'weapon': enchants_for(rng, ['minecraft:impaling', 'minecraft:sharpness'], 5)}


def punch_case(rng):
    vel = [round(rng.uniform(-4, 4), 4) for _ in range(3)]
    if rng.random() < 0.1:
        vel[0] = vel[2] = 0.0
    return {'op': 'punch', 'vx': vel[0], 'vy': vel[1], 'vz': vel[2],
            'resistance': rng.choice([0.0, 0.25, 0.5, 0.9, 1.0]),
            'bow': {'minecraft:punch': rng.randint(1, 2)} if rng.random() < 0.9 else {}}


def arrow_case(rng):
    case = {'op': 'arrow', 'vx': round(rng.uniform(-4, 4), 4), 'vy': round(rng.uniform(-4, 4), 4),
            'vz': round(rng.uniform(-4, 4), 4), 'base': rng.choice([2.0, 2.0, 3.0, 4.0, 9.0, 6.5, 0.1])}
    if rng.random() < 0.4:
        case['bow'] = {'minecraft:power': rng.randint(1, 5)}
    return case


BUILDERS = [('hurt', hurt_case, 4), ('absorb', absorb_case, 2), ('knockback', knockback_case, 2),
            ('strength', strength_case, 2), ('crit', crit_case, 1), ('attack', attack_case, 3),
            ('block', block_case, 3), ('difficulty', difficulty_case, 2), ('fire', fire_case, 1),
            ('impale', impale_case, 1), ('punch', punch_case, 1), ('arrow', arrow_case, 2)]


def cases(count, seed):
    """`count` cases, cycling the ops with their weights so every op is exercised at any count."""
    rng = random.Random(seed)
    wheel = [build for _, build, weight in BUILDERS for _ in range(weight)]
    named = [{'op': 'strength', 'attack_speed': 1.5, 'ticks': 38},
             {'op': 'arrow', 'vx': 3.0000000001, 'vy': 0.0, 'vz': 0.0, 'base': 2.0},
             # A source exactly on the victim: Vec3.normalize gives ZERO, so the angle is acos(0) = 90 degrees.
             {'op': 'block', 'damage_type': 'minecraft:player_attack', 'damage': 6.0, 'yaw': 0.0,
              'sx': 0.5, 'sz': 0.5, 'axe': False},
             {'op': 'punch', 'vx': 0.0, 'vy': -2.0, 'vz': 0.0, 'resistance': 0.0, 'bow': {'minecraft:punch': 1}}]
    return named + [wheel[i % len(wheel)](rng) for i in range(max(0, count - len(named)))]


def op_of(case):
    return case['op']


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=2000, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/combat-parity-<seed>)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'combat-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('combat-parity', 'VanillaCombatOracle', 'combat', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaCombatOracle / parity-probe combat (seed {args.seed})')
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
