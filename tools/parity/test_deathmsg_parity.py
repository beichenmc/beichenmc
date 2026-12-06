#!/usr/bin/env python3
"""Compare vanilla death messages with beichen's CombatTracker, case by case.

Each case is a combat history on one victim (a zombie-typed mob or a survival player): `hit` ops call
`CombatTracker.recordDamage` with a damage type, a causing and a direct entity (each a mob or a player, with an
optional custom name and a custom-named main-hand item, enchanted or not), the victim's fall distance and climbable
state at the hit; `tick` ops run LivingEntity.tick's `tickCount % 20` recheck; `death` ends the timeline with
`getDeathMessage()` and the recheck once dead, and an optional kill credit (a player, `getKillCredit`).

Compared per case: the combat enter and leave edges (the `ClientboundPlayerCombatEnter` and `…EndPacket` duration,
which vanilla emits from `onEnterCombat`/`onLeaveCombat`), and the death component, canonicalised: translation key,
every argument component (entity display names with their hover event, click event and insertion, item names
with their `ShowItem` hover and italics, the bug-tracker link of the intentional-game-design messages), recursively.

The oracle is `VanillaDeathMsgOracle.java`, the probe is `parity-probe deathmsg`. The damage types cover falls (with
and without a climbable or water fall location), melee by mobs and players with and without named or plain
weapons, arrows, tridents, fireballs, fire and lava with and without an attacker, drowning, the void, explosions,
magic, indirect magic, thorns, wither, starvation, cactus, sweet berry bushes, freezing, sonic booms, stalagmites,
falling anvils, lightning, `out_of_world` (the void) and `outside_border`.

Team cases: a case's `teams` (prefix, suffix, colour per team name) apply to the players that name a team. Team
membership is the scoreboard's, keyed by player name (`Player.getTeam` reads `getScoreboardName()`), so a same-named
entity with no team takes the name's team; the probe resolves it the same way (`team_by_name`).

Known gap, documented rather than hidden: a direct entity carries the uuid the case gives it, but the server's
damage source only knows the direct entity's type, so the server's direct-entity hover uses the nil uuid.

    tools/parity/test_deathmsg_parity.py --count 2000 --seed 7

The report gives pass/total per damage type and the total; exit status is 1 on any difference.
"""
import argparse
import json
import random
import uuid
from pathlib import Path

try:
    from . import oracle_harness as oracle
    from . import pin
except ImportError:
    import oracle_harness as oracle
    import pin

# Damage types the generator draws from. `kind` decides who can be the causing and direct entity.
ENVIRONMENTAL = [
    'minecraft:fall', 'minecraft:stalagmite', 'minecraft:falling_anvil', 'minecraft:drown', 'minecraft:starve',
    'minecraft:cactus', 'minecraft:sweet_berry_bush', 'minecraft:freeze', 'minecraft:in_fire', 'minecraft:on_fire',
    'minecraft:lava', 'minecraft:out_of_world', 'minecraft:outside_border',
    'minecraft:lightning_bolt', 'minecraft:wither', 'minecraft:generic', 'minecraft:generic_kill',
    'minecraft:bad_respawn_point',
]
MELEE = ['minecraft:mob_attack', 'minecraft:player_attack']
PROJECTILE = ['minecraft:arrow', 'minecraft:trident', 'minecraft:fireball', 'minecraft:unattributed_fireball']
BLAST = ['minecraft:explosion', 'minecraft:player_explosion']
ATTRIBUTED = ['minecraft:magic', 'minecraft:indirect_magic', 'minecraft:thorns', 'minecraft:sonic_boom',
              'minecraft:ender_pearl', 'minecraft:wither']
DAMAGE_TYPES = ENVIRONMENTAL + MELEE + PROJECTILE + BLAST + ATTRIBUTED

CLIMBS = [None, None, None, 'ladder', 'trapdoor', 'vines', 'weeping_vines', 'twisting_vines', 'scaffolding',
          'other_climbable', 'water']
FALLS = [0.0, 0.0, 1.5, 3.0, 5.5, 9.0, 22.0]
MOBS = ['minecraft:zombie', 'minecraft:skeleton', 'minecraft:creeper', 'minecraft:ghast', 'minecraft:spider',
        'minecraft:wither_skeleton', 'minecraft:enderman']
ITEMS = ['minecraft:iron_sword', 'minecraft:diamond_axe', 'minecraft:bow', 'minecraft:trident', 'minecraft:stick']
NAMES = ['Steve', 'Alex', 'Notch', 'Herobrine', 'Creeper_77', 'Jeb_']
CUSTOM_NAMES = ['Excalibur', 'Bob', 'Dragon Slayer', 'Little Stick']
TEAM_STYLES = [
    {'prefix': '[R] ', 'suffix': ' !', 'color': 'c'},
    {'prefix': '', 'suffix': '', 'color': None},
    {'prefix': '<B> ', 'suffix': '', 'color': '9'},
    {'prefix': '', 'suffix': ' (G)', 'color': 'a'},
]


def entity_uuid(rng):
    return str(uuid.UUID(int=rng.getrandbits(128), version=4))


def item(rng):
    if rng.random() < 0.4:
        return None
    return {'item': rng.choice(ITEMS), 'custom': rng.choice(CUSTOM_NAMES) if rng.random() < 0.6 else None,
            'enchanted': rng.random() < 0.3}


def entity(rng, player=None):
    """A mob (with an optional custom name and held item) or a player (with an optional held item)."""
    if player is None:
        player = rng.random() < 0.4
    if player:
        return {'kind': 'player', 'name': rng.choice(NAMES), 'uuid': entity_uuid(rng), 'held': item(rng),
                'team': rng.choice([None, None, 'red', 'blue'])}
    return {'kind': 'mob', 'type': rng.choice(MOBS), 'uuid': entity_uuid(rng),
            'custom': rng.choice(CUSTOM_NAMES) if rng.random() < 0.25 else None, 'held': item(rng)}


def plain_entity(rng, type_id):
    """A projectile or a shot entity: a mob-kind object of a fixed type with no name and no item."""
    return {'kind': 'mob', 'type': type_id, 'uuid': entity_uuid(rng), 'custom': None, 'held': None}


def hit_source(rng, damage_type):
    """The causing and direct entities for a damage type, the way its `DamageSources` builder pairs them."""
    if damage_type in MELEE:
        attacker = entity(rng)
        return attacker, dict(attacker)
    if damage_type in PROJECTILE:
        owner = None if damage_type == 'minecraft:unattributed_fireball' else (entity(rng) if rng.random() < 0.6 else None)
        projectile = plain_entity(rng, damage_type.replace('unattributed_', ''))
        return owner, projectile
    if damage_type in BLAST:
        cause = entity(rng) if rng.random() < 0.7 else None
        return cause, (dict(cause) if cause and rng.random() < 0.5 else None)
    if damage_type in ATTRIBUTED:
        cause = entity(rng) if rng.random() < 0.6 else None
        return cause, (dict(cause) if cause and rng.random() < 0.5 else None)
    return None, None


def hit_op(rng, t):
    damage_type = rng.choice(DAMAGE_TYPES)
    causing, direct = hit_source(rng, damage_type)
    return {'op': 'hit', 't': t, 'type': damage_type, 'damage': rng.randint(1, 96) / 8,
            'fall': rng.choice(FALLS), 'climb': rng.choice(CLIMBS), 'causing': causing, 'direct': direct}


def case(rng):
    """One timeline: 1-4 hits with tick ops between, a death after the last one."""
    victim = entity(rng, player=rng.random() < 0.4)
    victim['uuid'] = entity_uuid(rng)
    ops = []
    t = rng.randint(0, 40)
    for index in range(rng.randint(1, 4)):
        gap = rng.choice([1, 5, 19, 20, 40, 99, 100, 101, 150, 299, 300, 301, 420])
        for tick in range(t + 1, t + gap):
            if tick % 20 == 0 or rng.random() < 0.05:
                ops.append({'op': 'tick', 't': tick})
        t += gap
        ops.append(hit_op(rng, t))
    t += rng.randint(0, 40)
    if rng.random() < 0.5:
        ops.append({'op': 'tick', 't': t})
    credit = entity(rng, player=True) if rng.random() < 0.4 else None
    ops.append({'op': 'death', 't': t, 'kill_credit': credit})
    return {'victim': victim, 'ops': ops, 'teams': {'red': rng.choice(TEAM_STYLES), 'blue': rng.choice(TEAM_STYLES)}}


def cases(count, seed):
    """`count` cases; the first is a fixed fall death with a climbable location, so every run covers that path."""
    rng = random.Random(seed)
    fixed = {'victim': {'kind': 'player', 'name': 'Steve', 'uuid': '00000000-0000-0000-0000-000000000001', 'held': None},
             'ops': [{'op': 'hit', 't': 3, 'type': 'minecraft:fall', 'damage': 9.0, 'fall': 12.0, 'climb': 'ladder',
                      'causing': None, 'direct': None},
                     {'op': 'death', 't': 4, 'kill_credit': None}]}
    return [fixed] + [case(rng) for _ in range(max(0, count - 1))]


def damage_type_of(generated):
    """The damage type of the case's killing blow, the grouping of the report."""
    hits = [op for op in generated['ops'] if op['op'] == 'hit']
    return hits[-1]['type'] if hits else 'none'


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=2000, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/deathmsg-parity-<seed>)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'deathmsg-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('deathmsg-parity', 'VanillaDeathMsgOracle', 'deathmsg', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaDeathMsgOracle / parity-probe deathmsg (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    per_type = {}
    for i, generated_case in enumerate(generated):
        name = damage_type_of(generated_case)
        total, bad = per_type.get(name, (0, 0))
        per_type[name] = (total + 1, bad + (i in differing))
    for name, (total, bad) in sorted(per_type.items()):
        print(f'  {name}: {total - bad}/{total}')
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
