#!/usr/bin/env python3
"""Compare `Mob.checkDespawn` with vanilla, case by case, tick by tick.

derived from the single-oracle harnesses in this directory (test_spawn_parity.py)

Each case is a headless level with some players (spectators or not, at 3D positions) and some mobs of one or more
types, with each mob's persistence, bucket flag, `noActionTime` and random seed. Every tick, each mob still in the level
runs its check, and the output prints whether it was removed and its `noActionTime` afterwards. That covers:

- the peaceful purge (`Mob`) for types not allowed in peaceful;
- the instant despawn beyond the category's `despawnDistance` (`MobCategory`: 128, 64 for water ambient);
- the 1-in-800 roll after `noActionTime > 600`, beyond `noDespawnDistance` (32), with its draw order;
- `noActionTime` resets inside 32 blocks (`Mob`);
- `removeWhenFarAway` per type and the persistence arms (`isPersistenceRequired`, `requiresCustomPersistence`).

The oracle is `VanillaDespawnOracle.java`; the probe is `parity-probe despawn`. Outputs must match line for line.

    tools/parity/test_despawn_parity.py --count 400 --seed 7

The report gives pass/total; exit status is 1 on any difference.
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

# Mob types the oracle allocates (VanillaDespawnOracle.mobClass). Every type the probe can `/summon` that has a
# despawn-relevant override or `requiresCustomPersistence` arm is in the list.
MOBS = ['minecraft:zombie', 'minecraft:spider', 'minecraft:creeper', 'minecraft:cod',
        'minecraft:axolotl', 'minecraft:allay', 'minecraft:villager', 'minecraft:bat', 'minecraft:squid',
        'minecraft:warden', 'minecraft:horse', 'minecraft:zombie_horse', 'minecraft:copper_golem',
        'minecraft:iron_golem', 'minecraft:snow_golem', 'minecraft:hoglin',
        'minecraft:skeleton', 'minecraft:stray', 'minecraft:zombie_villager', 'minecraft:zombified_piglin',
        'minecraft:pillager', 'minecraft:vindicator', 'minecraft:evoker', 'minecraft:ravager', 'minecraft:witch',
        'minecraft:enderman', 'minecraft:piglin', 'minecraft:piglin_brute', 'minecraft:wither',
        'minecraft:shulker', 'minecraft:elder_guardian', 'minecraft:guardian', 'minecraft:sulfur_cube',
        'minecraft:salmon', 'minecraft:tropical_fish', 'minecraft:pufferfish',
        'minecraft:cat', 'minecraft:ocelot', 'minecraft:chicken', 'minecraft:wolf', 'minecraft:parrot',
        'minecraft:nautilus', 'minecraft:zombie_nautilus', 'minecraft:camel_husk']
# The only types with a bucket form (`Bucketable`): the bucket flag is set for these alone.
BUCKETABLE = ('minecraft:axolotl', 'minecraft:cod', 'minecraft:salmon', 'minecraft:tropical_fish',
              'minecraft:pufferfish')
# `Mob.pickUpItem`'s equipment path (`Mob`): `persistenceRequired = true` at `:546`.
EQUIPPERS = ('minecraft:zombie', 'minecraft:skeleton', 'minecraft:stray', 'minecraft:zombie_villager',
             'minecraft:zombified_piglin')
# `Raider` subclasses (`Raider`, `Witch`): `RaidId`/`Patrolling`/`PatrolLeader`.
RAIDERS = ('minecraft:pillager', 'minecraft:vindicator', 'minecraft:evoker', 'minecraft:ravager', 'minecraft:witch')
# `TamableAnimal.DATA_FLAGS_ID` bit 4 (`TamableAnimal`) — cat and wolf (ocelot is `Trusting` instead).
TAMABLE = ('minecraft:cat', 'minecraft:wolf')
# States every mob type can take (`checkDespawn`'s persistence arms, `Mob`).
COMMON_STATES = ['named', 'tagged', 'leashed', 'passenger']
STATES = {
    'minecraft:cat': COMMON_STATES + ['tame'],
    'minecraft:wolf': COMMON_STATES + ['tame'],
    'minecraft:ocelot': COMMON_STATES + ['trusting'],
    'minecraft:chicken': COMMON_STATES + ['jockey'],
    'minecraft:zombie_villager': COMMON_STATES + ['equipped', 'converting', 'xp'],
    'minecraft:enderman': COMMON_STATES + ['carried'],
    'minecraft:piglin': COMMON_STATES + ['gold', 'loved'],
    'minecraft:sulfur_cube': COMMON_STATES + ['body_item'],
}
for _kind in RAIDERS:
    STATES[_kind] = COMMON_STATES + ['in_raid', 'patrolling', 'patrol_leader']
for _kind in EQUIPPERS:
    STATES[_kind] = COMMON_STATES + ['equipped']
# `tickCount` gates `Cat.removeWhenFarAway`/`Ocelot.removeWhenFarAway` (`Cat`, `Ocelot`: 2400).
TICK_COUNTS = [0, 1, 2399, 2400, 2401, 4800]
# Distances from the player that sit on the rule boundaries (32 and 128 blocks, and their squares' neighbours).
DISTANCES = [0.0, 1.5, 16.0, 31.5, 32.0, 32.5, 40.0, 63.5, 64.0, 64.5, 100.0, 127.5, 128.0, 128.5, 140.0, 200.0]
HEIGHTS = [64.0, 64.0, 64.0, 96.0, 160.0]
NO_ACTION = [0, 1, 599, 600, 601, 1000]


def mob_case(rng):
    kind = rng.choice(MOBS)
    states = [s for s in STATES.get(kind, COMMON_STATES) if rng.random() < 0.12]
    mob = {'type': kind, 'x': rng.choice(DISTANCES) * rng.choice([1, -1]), 'y': rng.choice(HEIGHTS), 'z': 0.0,
           'persist': rng.random() < 0.15, 'bucket': kind in BUCKETABLE and rng.random() < 0.6,
           'no_action': rng.choice(NO_ACTION), 'seed': rng.getrandbits(31),
           'states': states, 'tick': rng.choice(TICK_COUNTS)}
    return mob


def case(rng):
    players = [{'x': rng.choice(DISTANCES), 'y': rng.choice(HEIGHTS), 'z': 0.0, 'spectator': rng.random() < 0.2}
               for _ in range(rng.randint(0, 3))]
    mobs = [mob_case(rng) for _ in range(rng.randint(1, 4))]
    return {'peaceful': rng.random() < 0.15, 'players': players, 'mobs': mobs, 'ticks': rng.randint(1, 4)}


def cases(count, seed):
    rng = random.Random(seed)
    return [case(rng) for _ in range(count)]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=400, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/despawn-parity-<seed>)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'despawn-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('despawn-parity', 'VanillaDespawnOracle', 'despawn', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaDespawnOracle / parity-probe despawn (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
