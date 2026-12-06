#!/usr/bin/env python3
"""Compare the custom spawners and the zombie reinforcement and leader rolls with vanilla, on the same level and seed.

derived from the single-oracle harnesses in this directory (test_spawn_parity.py)

Four families, one case per line, cycled in this order:

- `phantom`: `PhantomSpawner.tick` (`PhantomSpawner`): the 60-119 s cadence (`:27-33`), the sky gate
  (`:34`), the spectator skip, the sky and sea-level test, `isHarderThan(nextFloat * 3)`, the `time_since_rest` roll
  (`nextInt(value) >= 72000`), the 20-34 block offset, `isValidEmptySpawnBlock`, and the group size.
- `patrol`: `PatrolSpawner.tick` (`PatrolSpawner`): the 12000-13199 tick cadence, `isBrightOutside`, the
  1-in-5 roll, the player pick and spectator skip, the village gate, the 24-47 block offset with its signs, the chunk
  window, `CAN_PILLAGER_PATROL_SPAWN`, the group size from the effective difficulty, the heightmap Y, the leader and
  follower placement, and the block-light gate of `checkPatrollingMonsterSpawnRules` (`PatrollingMonster`).
- `reinforce`: `Zombie.hurtServer` (`Zombie`) on HARD and NORMAL: the caller's chance roll, the 50 spot
  tries with their `nextInt(7, 40) * nextInt(-1, 1)` draws, the dark roll of `checkSpawnRules`, the 7-block player
  check, the summon with its target and finalize, and the `-0.05` charges on both zombies. Compared: spawned or not, the
  spot (block and exact position), the target, the caller's chance and modifiers, the callee charge, and the random
  streams of the caller and of the level after the hit.
- `leader`: `Zombie.finalizeSpawn` → `handleAttributes` (`Zombie`): the reinforcement chance, knockback and
  follow-range modifiers, the leader roll (`difficultyModifier * 0.05F`) with its reinforcement and health bonuses, the
  full heal and the door breaking. Compared: every modifier, base and value of the four attributes, the health, and the
  zombie's own random stream.

The zombie streams are `PortRandom` in `VanillaZombieCases.java`, a copy of the port's SplitMix64 `GameRng`. The
reinforcement's own stream is created inside `hurtServer`, so its stochastic attributes are not compared.

The oracle is `VanillaSpawnerOracle.java` (real `tick`, `hurtServer` and `finalizeSpawn` on the VanillaBlockUpdateOracle
world); the probe is `parity-probe spawner`, which runs the server's `PhantomSpawner::walk` and `PatrolSpawner::walk`
over an in-memory `CustomSpawnerLevel`, and the server's `zombie::on_hurt_reinforcements` and `spawning::finalize_spawn`
on a booted test server for the zombie families. Outputs must match line for line.

    tools/parity/test_spawner_parity.py --count 300 --seed 7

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

DIFFICULTIES = ['peaceful', 'easy', 'normal', 'hard']
# `time_since_rest` values around the 72000 threshold, the clamp floor and the zero reset.
TIME_SINCE_REST = [0, 1, 5, 600, 71999, 72000, 72001, 90000, 150000, 1000000]
# The reinforcement oracle's world (`VanillaSpawnerOracle.setup` with `VanillaZombieCases.reinforce`): sky light 15 at
# y >= 201, the stone floor at y 162..200 inside |x|, |z| <= 47, and the TestServer's world time 18000 (sky darkening 11).
REINFORCE_SKY_DARKEN = 11
REINFORCE_PLATFORM_Y = 201
REINFORCE_BOX = 47


def players(rng, count, low_y, high_y):
    out = []
    for _ in range(count):
        out.append({'x': rng.randint(-40, 40), 'y': rng.randint(low_y, high_y), 'z': rng.randint(-40, 40),
                    'spectator': rng.random() < 0.15, 'time_since_rest': rng.choice(TIME_SINCE_REST)})
    return out


def solids(rng, count, low_y, high_y):
    return [[rng.randint(-60, 60), rng.randint(low_y, high_y), rng.randint(-60, 60)] for _ in range(count)]


def phantom_case(rng):
    sky = 15 if rng.random() < 0.6 else rng.randint(0, 15)
    return {'mode': 'phantom', 'ticks': rng.randint(1, 3), 'seed': rng.getrandbits(48),
            'sky': sky, 'block': rng.randint(0, 15), 'sky_darken': rng.randint(0, 11),
            'difficulty': rng.choice(DIFFICULTIES), 'village': False, 'chunks_loaded': True,
            'solid': solids(rng, rng.randint(0, 60), 40, 100),
            'players': players(rng, rng.randint(1, 4), 40, 100)}


def patrol_case(rng):
    return {'mode': 'patrol', 'ticks': rng.randint(1, 2), 'seed': rng.getrandbits(48),
            'sky': rng.randint(0, 15), 'block': rng.randint(0, 15), 'sky_darken': rng.randint(0, 8),
            'difficulty': rng.choice(DIFFICULTIES), 'village': rng.random() < 0.2,
            'chunks_loaded': rng.random() < 0.9,
            'solid': solids(rng, rng.randint(0, 120), 55, 80),
            'players': players(rng, rng.randint(1, 3), 55, 80)}


def reinforce_case(rng):
    cx, cz = rng.randint(-7, 7), rng.randint(-7, 7)
    cy = rng.choice([202, 202, 203, 205])
    # Platform rectangles on the stone floor's top (y 201): a spot try at y 202 needs a solid block below it, and the
    # rectangles make most cases find one (single cells left almost every case without a spawn).
    rects = []
    for _ in range(rng.randint(1, 3)):
        x1, z1 = rng.randint(-REINFORCE_BOX, 40), rng.randint(-REINFORCE_BOX, 40)
        rects.append([x1, z1, min(REINFORCE_BOX, x1 + rng.randint(4, 40)), min(REINFORCE_BOX, z1 + rng.randint(4, 40))])
    if rng.random() < 0.5:
        px, pz = cx + rng.randint(-12, 12), cz + rng.randint(-12, 12)
    else:
        px, pz = rng.randint(-40, 40), rng.randint(-40, 40)
    return {'mode': 'reinforce', 'ticks': 1, 'seed': rng.getrandbits(48), 'caller_seed': rng.getrandbits(48),
            'chance': rng.choice([0.0, 0.5, 1.0, rng.random()]),
            'caller': [cx + 0.5, float(cy), cz + 0.5],
            'sky': 15, 'block': 0, 'sky_darken': REINFORCE_SKY_DARKEN,
            'difficulty': 'hard' if rng.random() < 0.85 else 'normal', 'village': False, 'chunks_loaded': True,
            'solid': [], 'rects': rects,
            'players': [{'x': px, 'y': rng.randint(202, 215), 'z': pz, 'spectator': rng.random() < 0.15,
                         'time_since_rest': 0}]}


def leader_case(rng):
    return {'mode': 'leader', 'ticks': 1, 'seed': rng.getrandbits(48), 'caller_seed': rng.getrandbits(48),
            'caller': [rng.randint(-30, 30) + 0.5, 202.0, rng.randint(-30, 30) + 0.5],
            'sky': 15, 'block': 0, 'sky_darken': REINFORCE_SKY_DARKEN,
            'difficulty': rng.choice(['easy', 'normal', 'hard']), 'village': False, 'chunks_loaded': True,
            'solid': [], 'players': [{'x': 0, 'y': 202, 'z': 0, 'spectator': False, 'time_since_rest': 0}]}


def cases(count, seed):
    rng = random.Random(seed)
    makers = [phantom_case, patrol_case, reinforce_case, leader_case]
    return [makers[i % len(makers)](rng) for i in range(count)]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=300, help='cases to generate (all families)')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/spawner-parity-<seed>)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'spawner-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('spawner-parity', 'VanillaSpawnerOracle', 'spawner', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaSpawnerOracle / parity-probe spawner (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches)')
    for family in ('phantom', 'patrol', 'reinforce', 'leader'):
        idx = [i for i, c in enumerate(generated) if c['mode'] == family]
        bad = [i for i in idx if i in differing]
        print(f'  {family}: {len(idx) - len(bad)}/{len(idx)}')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
