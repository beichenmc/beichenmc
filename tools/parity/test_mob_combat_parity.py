#!/usr/bin/env python3
"""Compare hostile-mob combat decisions with vanilla's goal classes, for the same RNG state.

`VanillaMobCombatOracle` drives the real vanilla goals on allocated mobs in the headless ServerLevel of
`VanillaBlockUpdateOracle`; `parity-probe mob_combat` drives `beichen-ai`'s goals through the same
`GoalSelector` loop. Each case seeds the mob's random stream identically on both sides and the trace of every tick
(decisions, counters, shots, a random draw) must match byte for byte.

Ops (per goal, the case count is split by weight):
- `bow`: skeleton `RangedBowAttackGoal` (`RangedBowAttackGoal` canUse, `:70` tick): attack interval by difficulty
  (`AbstractSkeleton.reassessWeaponGoal`, AbstractSkeleton), the see/attack/strafing counters,
  the strafing direction draws, the draw-up of the bow (`startUsingItem`) and the shot.
- `swell`: creeper `SwellGoal` (`SwellGoal`): swell direction against a zombie inside 7 blocks with line of
  sight, and outside 9-block trigger range.
- `leap`: `LeapAtTargetGoal.start` (`LeapAtTargetGoal`): the jump's horizontal push and y.
- `witch`: `Witch.performRangedAttack` (`Witch`) on the real class: the potion by target state (raider
  health, distance 8 for slowness, health 8 for poison, 3 blocks for weakness), the aim from the witch's feet
  (`Witch`), the spawn point (`ThrowableItemProjectile`) and the witch's stream after the pitch roll.
- `shot`: `AbstractSkeleton.performRangedAttack` (`AbstractSkeleton`) on the real class: the arrow's spawn
  point and velocity (`target.getY(1/3)`, `Entity`).
- `blaze`: `BlazeAttackGoal` (`Blaze`): the 60-tick charge, three small fireballs 6 ticks apart and the 100-tick
  rest, the melee inside 4 squared blocks (`:193-200`), the sight counter `lastSeen`, the volley's spread
  (`sqrt(sqrt(dist)) * 0.5`, `:236-238`) and the small fireball's spawn point and velocity (`:240-244`).
- `ghast`: `GhastShootFireballGoal` (`Ghast`): the countdown to 10 (warning) and 20 (the large fireball, 4 blocks
  along the view vector), the countdown without line of sight, and the `isCharging` flag (`:385`).
`wall` cases put a column of stone across the sight line, the blaze and the ghast's line-of-sight blocker.
- `enderman`: `Enderman.teleport()` (`Enderman`, the random destination) and `teleportTowards` (`:270-279`, the
  destination 16 blocks off the target), with the draws of both; the teleport itself is recorded, not moved.
- `stare`: `EndermanLookForPlayerGoal` (`Enderman`) in the enderman's target selector, ticked with
  `Mob.serverAiStep`'s cadence (`Mob`), for one to three players at random bearings (5 to 14 blocks out, so
  no teleport gate is reached). Each player stares within a few degrees of error or looks away, some crouch (eye 1.27),
  some wear a carved pumpkin (`LivingEntity`), one player may stand behind a stone column, and one may turn
  away mid-case. Per tick the trace has the target, `DATA_CREEPY`, `DATA_STARED_AT`, `isBeingStaredBy` for every player
  and the stare sound: the client plays it when `DATA_CREEPY` turns on while `DATA_STARED_AT` is set (`Enderman`), which is compared as those two values' transition.

Witch and skeleton spreads are zeroed by the oracle (`rangedAttackUncertainty` returns 0), because the projectile's own
random is unseeded in vanilla; the uncertainty formula itself is covered by the unit tests.

    tools/parity/test_mob_combat_parity.py --count 600 --seed 7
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

DIFFICULTIES = ['peaceful', 'easy', 'normal', 'hard']
MOB_Y = 64.0
MOB_XZ = 0.5


def bow_case(rng):
    """A skeleton and a zombie target at a random radius around the attack range (15 blocks)."""
    radius = rng.choice([rng.uniform(0.0, 22.0), rng.uniform(13.0, 17.0), 15.0, 15.0000001, 14.9999999])
    angle = rng.uniform(0.0, 2.0 * math.pi)
    return {
        'op': 'bow',
        'difficulty': rng.choice(DIFFICULTIES),
        'dx': radius * math.cos(angle),
        'dz': radius * math.sin(angle),
        'see': rng.choice([rng.randint(-62, 25), rng.randint(-2, 22), 0, 19, 20, -60, -59]),
        'attack_time': rng.choice([rng.randint(-3, 45), -1, 0]),
        'strafing_time': rng.choice([rng.randint(-1, 24), -1, 19, 20]),
        'clockwise': rng.random() < 0.5,
        'backwards': rng.random() < 0.5,
        'using': rng.random() < 0.3,
        'use_ticks': rng.randint(0, 24),
        'steps': rng.randint(40, 120),
        'seed': rng.randint(-2**62, 2**62),
    }


def swell_case(rng):
    """A creeper against a zombie: the 7-block stop and 3-block start distances are `SwellGoal`'s 49 and 9 squared."""
    radius = rng.choice([rng.uniform(0.0, 12.0), 3.0, 3.0000001, 7.0, 7.0000001, 2.9999999])
    angle = rng.uniform(0.0, 2.0 * math.pi)
    return {
        'op': 'swell',
        'dx': radius * math.cos(angle),
        'dz': radius * math.sin(angle),
        'swell_dir': rng.choice([-1, 0, 1]),
        'steps': rng.randint(10, 40),
        'seed': rng.randint(-2**62, 2**62),
    }


def leap_case(rng):
    """A zombie 2 to 4 blocks from its target (squared distance 4 to 16), on the ground."""
    distance = rng.choice([rng.uniform(2.0001, 3.9999), 2.0001, 3.9999])
    angle = rng.uniform(0.0, 2.0 * math.pi)
    mx, mz = rng.uniform(-30.0, 30.0), rng.uniform(-30.0, 30.0)
    return {
        'op': 'leap',
        'yd': 0.4,
        'mob': [MOB_XZ + mx, MOB_Y, MOB_XZ + mz],
        'target': [MOB_XZ + mx + distance * math.cos(angle), MOB_Y, MOB_XZ + mz + distance * math.sin(angle)],
        'movement': [rng.uniform(-0.5, 0.5), rng.uniform(-0.1, 0.1), rng.uniform(-0.5, 0.5)],
    }


def witch_case(rng):
    """A witch against a zombie or a vindicator (a raider), at radii across the 3-block weakness, 8-block slowness
    and 8-health poison thresholds. The target's movement and its effects are random."""
    radius = rng.choice([rng.uniform(0.0, 12.0), 2.0, 2.0000001, 3.0, 3.0000001, 8.0, 7.9999999, 8.0000001])
    angle = rng.uniform(0.0, 2.0 * math.pi)
    return {
        'op': 'witch',
        'dx': radius * math.cos(angle),
        'dz': radius * math.sin(angle),
        'raider': rng.random() < 0.25,
        'health': rng.choice([rng.uniform(0.0, 20.0), 4.0, 4.0000001, 8.0, 7.9999999]),
        'delta': [rng.uniform(-0.3, 0.3), rng.uniform(-0.1, 0.1), rng.uniform(-0.3, 0.3)],
        'slowness': rng.random() < 0.3,
        'poison': rng.random() < 0.3,
        'weakness': rng.random() < 0.3,
        'seed': rng.randint(-2**62, 2**62),
    }


def shot_case(rng):
    """A skeleton shooting at a zombie at a random radius, including the bow's 15-block range."""
    radius = rng.choice([rng.uniform(0.5, 22.0), 1.0, 15.0, 15.0000001])
    angle = rng.uniform(0.0, 2.0 * math.pi)
    return {
        'op': 'shot',
        'dx': radius * math.cos(angle),
        'dz': radius * math.sin(angle),
        'seed': rng.randint(-2**62, 2**62),
    }


def blaze_case(rng):
    """A blaze against a zombie at a random radius around its melee reach (4 squared) and its 48-block follow range.
    The attack timer and the sight counter start at random; `wall` cases block the sight line."""
    radius = rng.choice([rng.uniform(0.0, 52.0), 2.0, 2.0000001, 1.9999999, 48.0, 47.9999999, 48.0000001, 6.0])
    angle = rng.uniform(0.0, 2.0 * math.pi)
    return {
        'op': 'blaze',
        'dx': radius * math.cos(angle),
        'dz': radius * math.sin(angle),
        'attack_time': rng.choice([rng.randint(-3, 130), -1, 0]),
        'last_seen': rng.choice([rng.randint(0, 8), 4, 5]),
        'wall': radius >= 6.0 and rng.random() < 0.3,
        'steps': rng.randint(150, 420),
        'seed': rng.randint(-2**62, 2**62),
    }


def ghast_case(rng):
    """A ghast against a zombie at a random radius around its 64-block range (4096 squared), at a random facing.
    `wall` cases block the sight line, so the charge counts down."""
    radius = rng.choice([rng.uniform(0.0, 80.0), 64.0, 63.9999999, 64.0000001, 6.0, 9.0])
    angle = rng.uniform(0.0, 2.0 * math.pi)
    return {
        'op': 'ghast',
        'dx': radius * math.cos(angle),
        'dz': radius * math.sin(angle),
        'yaw': rng.uniform(-180.0, 180.0),
        'pitch': rng.uniform(-90.0, 90.0),
        'wall': radius >= 6.0 and rng.random() < 0.4,
        'steps': rng.randint(60, 200),
        'seed': rng.randint(-2**62, 2**62),
    }


def enderman_case(rng):
    """An enderman's random teleport (`teleport`), or `teleportTowards` a zombie at a random radius around the 16 blocks it
    aims for."""
    radius = rng.choice([rng.uniform(0.0, 30.0), 16.0, 15.9999999, 16.0000001, 0.0])
    angle = rng.uniform(0.0, 2.0 * math.pi)
    return {
        'op': rng.choice(['teleport', 'towards']),
        'dx': radius * math.cos(angle),
        'dz': radius * math.sin(angle),
        'seed': rng.randint(-2**62, 2**62),
    }


def stare_case(rng):
    """An enderman with one to three players 5 to 14 blocks away at random bearings, each facing it with a few degrees of
    error or looking away, some crouched, some in a carved pumpkin, one behind a stone column, and events that clear the
    stare: a player may turn away, put a pumpkin on, go creative or die — during the aggro countdown (turn_tick 1-2) or
    once targeted — so `EndermanLookForPlayerGoal.stop` and `Enderman.setTarget(null)`'s `DATA_STARED_AT` clear run."""
    count = rng.choice([1, 1, 2, 3])
    wall = count == 1 and rng.random() < 0.25
    players = []
    for _ in range(count):
        bearing = rng.uniform(0.0, 2.0 * math.pi)
        dist = rng.uniform(5.0, 14.0)
        x = MOB_XZ + dist * math.cos(bearing)
        z = MOB_XZ + dist * math.sin(bearing)
        sneak = rng.random() < 0.3
        eye = MOB_Y + (1.27 if sneak else 1.62)
        gaze = MOB_Y + 2.55
        horizontal = math.hypot(MOB_XZ - x, MOB_XZ - z)
        yaw = math.degrees(math.atan2(x - MOB_XZ, MOB_XZ - z)) + rng.uniform(-8.0, 8.0)
        pitch = -math.degrees(math.atan2(gaze - eye, horizontal)) + rng.uniform(-4.0, 4.0)
        pumpkin = rng.random() < 0.15
        # One clear-path event at most per player: turning away, donning a pumpkin, going creative or dying, all of
        # which fail `isAngerInducing` (turn, pumpkin) or `canBeSeenAsEnemy`/`canBeSeenByAnyone` (creative, death).
        event = rng.random()
        turn_tick = rng.randint(1, 9) if event < 0.30 else -1
        pumpkin_tick = rng.randint(1, 9) if not pumpkin and 0.30 <= event < 0.40 else -1
        creative_tick = rng.randint(1, 9) if 0.40 <= event < 0.48 else -1
        die_tick = rng.randint(1, 9) if 0.48 <= event < 0.56 else -1
        players.append({
            'x': x, 'y': MOB_Y, 'z': z, 'yaw': yaw, 'pitch': pitch,
            'sneak': sneak, 'pumpkin': pumpkin,
            'turn_tick': turn_tick,
            'turn_yaw': yaw + 180.0,
            'pumpkin_tick': pumpkin_tick,
            'creative_tick': creative_tick,
            'die_tick': die_tick,
        })
    return {
        'op': 'stare',
        'seed': rng.randint(1, 2**31),
        'wall': wall,
        'ticks': rng.randint(10, 14),
        'players': players,
    }


BUILDERS = [(bow_case, 6), (swell_case, 2), (leap_case, 2), (witch_case, 2), (shot_case, 2), (blaze_case, 3), (ghast_case, 3), (enderman_case, 2), (stare_case, 4)]


def cases(count, seed):
    """`count` cases, cycling the goals with their weights so every goal is exercised at any count."""
    rng = random.Random(seed)
    wheel = [build for build, weight in BUILDERS for _ in range(weight)]
    return [wheel[i % len(wheel)](rng) for i in range(count)]


def op_of(case):
    return case['op']


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=600, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/mob-combat-parity-<seed>)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'mob-combat-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('mob-combat-parity', 'VanillaMobCombatOracle', 'mob_combat', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaMobCombatOracle / parity-probe mob_combat (seed {args.seed})')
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
