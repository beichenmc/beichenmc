#!/usr/bin/env python3
"""Compare entity movement packets with vanilla's, tick by tick: `ServerEntity.sendChanges` for one entity over a
generated trajectory. The oracle is `VanillaEntitySyncOracle.java` (vanilla's own entity and ServerEntity on the headless
level); the probe is `parity-probe entity_sync`, which drives `beichen_player::entity::send_changes`.

Entities: zombie and skeleton (living, stepped interpolation), item (full-precision collisions), arrow (always position
and rotation), oak boat (trackDeltas). Trajectories: still, walk, fall, teleport-size jumps, spins, head turns,
knockback impulses, and a mixed kind that switches every few ticks. Each tick also toggles the riding state, the
syncPosition and needsSync flags, collision flags, an interpolation movement for living entities, and the
syncVelocity flag of a hurt (set on knockback hits, and at random).

Per case the oracle prints the `consts` line (update interval and trackDeltas, which must equal the Rust constants)
and one line per packet a tick broadcasts: the packet's wire body, byte for byte. Every case must match on every
tick.

    tools/parity/test_entity_sync_parity.py --count 300 --seed 7

Exit status is 1 when any case differs.
"""
import argparse
import json
import math
import random
import struct
from pathlib import Path

try:
    from . import oracle_harness as oracle
    from . import pin
except ImportError:
    import oracle_harness as oracle
    import pin

TYPES = ['minecraft:zombie', 'minecraft:zombie', 'minecraft:skeleton', 'minecraft:item', 'minecraft:arrow',
         'minecraft:oak_boat', 'minecraft:area_effect_cloud', 'minecraft:player']
LIVING = {'minecraft:zombie', 'minecraft:skeleton', 'minecraft:player'}
KINDS = ['still', 'walk', 'fall', 'teleport', 'spin', 'head', 'knockback']


def f32(value):
    """The float32 nearest `value`, as the double JSON carries it."""
    return struct.unpack('f', struct.pack('f', value))[0]


def wrap(degrees):
    """Yaw in [-180, 180): `Entity.setRot` stores `% 360`, so generated rotations already sit in that range."""
    return f32(((degrees + 180.0) % 360.0) - 180.0)


def trajectory(rng, entity, kinds, ticks):
    """One case's states: index 0 is the entity's initial state, 1.. are the ticks."""
    x, y, z = rng.uniform(-64, 64), rng.uniform(64, 90), rng.uniform(-64, 64)
    yaw, pitch = wrap(rng.uniform(-180, 180)), f32(rng.uniform(-90, 90))
    # Only living entities turn their head: `Entity.yHeadRot` stays 0 for the rest (the tracker takes 0 for them).
    head = wrap(rng.uniform(-180, 180)) if entity in LIVING else 0.0
    og = rng.random() < 0.7
    dx = dy = dz = 0.0
    heading = rng.uniform(0, 6.283185307179586)
    speed = rng.uniform(0.05, 0.2)
    riding = False
    # A player's gliding (elytra) and sneaking flags. Gliding starts on in some cases (`init.fly`); both toggle on
    # their own, so the tracker's `fall_flying` follows the flag tick by tick, as the server's does.
    gliding = entity == 'minecraft:player' and rng.random() < 0.3
    sneaking = False
    states = []
    kind = rng.choice(kinds)
    for t in range(ticks + 1):
        if t % 8 == 0:
            kind = rng.choice(kinds)
            heading = rng.uniform(0, 6.283185307179586)
            speed = rng.uniform(0.05, 0.2)
        was_on_ground = og
        sync = False
        hit = False
        if kind == 'walk':
            dx, dz, dy = speed * math.cos(heading), speed * math.sin(heading), 0.0
            og = True
        elif kind == 'fall':
            dy = max(dy - 0.08, -3.9) * 0.98
            dx = dz = 0.0
            og = False
            if y + dy < 60.0:
                y, dy, og = 60.0, 0.0, True
        elif kind == 'teleport' and rng.random() < 0.2:
            scale = rng.choice([0.3, 2.0, 9.0, 40.0])
            x += rng.uniform(-scale, scale)
            z += rng.uniform(-scale, scale)
            y += rng.uniform(-scale, scale) * 0.25
            sync = rng.random() < 0.7
            dx = dy = dz = 0.0
        elif kind == 'spin':
            yaw = wrap(yaw + rng.uniform(5, 60))
            pitch = f32(max(-90.0, min(90.0, pitch + rng.uniform(-10, 10))))
            dx = dy = dz = 0.0
        elif kind == 'head':
            if entity in LIVING:
                head = wrap(head + rng.uniform(-30, 30))
            dx = dy = dz = 0.0
        elif kind == 'knockback' and rng.random() < 0.15:
            dx = rng.choice([-1, 1]) * rng.uniform(0.4, 0.6)
            dy = 0.4
            dz = rng.choice([-1, 1]) * rng.uniform(0.4, 0.6)
            og = False
            hit = True
        else:
            dx *= 0.6
            dy = 0.0 if og else dy * 0.9
            dz *= 0.6
        x, y, z = x + dx, y + dy, z + dz
        state = {'x': x, 'y': y, 'z': z, 'yrot': yaw, 'xrot': pitch, 'yhead': head, 'og': og,
                 'dx': dx, 'dy': dy, 'dz': dz}
        if t == 0 and entity == 'minecraft:player':
            state['fly'] = gliding
        if t:
            if sync:
                state['sync'] = True
            if rng.random() < 0.03:
                state['needs_sync'] = True
            if rng.random() < 0.04:
                riding = not riding
            if riding:
                state['ride'] = True
            if entity == 'minecraft:item':
                if og and not was_on_ground:
                    state['vc'] = True
                elif rng.random() < 0.05:
                    state['hc'] = True
            if entity in LIVING and rng.random() < 0.7:
                state['mv'] = [dx, dy, dz]
            if entity == 'minecraft:player':
                if rng.random() < 0.05:
                    gliding = not gliding
                state['fly'] = gliding
                if rng.random() < 0.1:
                    sneaking = not sneaking
                state['sn'] = sneaking
            # `Entity.markHurt` (`syncVelocity`): a knockback hit flags the velocity tail of its pass, and 2% of ticks
            # carry the flag on their own (other hurts, whatever the update interval says).
            if hit and rng.random() < 0.85:
                state['sv'] = True
            elif rng.random() < 0.02:
                state['sv'] = True
        states.append(state)
    return states


def cases(count, seed):
    rng = random.Random(seed)
    out = []
    for _ in range(count):
        entity = rng.choice(TYPES)
        kind_set = list(KINDS) if rng.random() < 0.8 else [rng.choice(KINDS)]
        # One case in ten stands still for over 1200 ticks: `teleportDelay` counts the sent passes and passes 400
        # for an interval-3 entity (ServerEntity), so the forced position sync fires.
        long_run = rng.random() < 0.1
        kind_set = ['still'] if long_run else kind_set
        states = trajectory(rng, entity, kind_set, rng.randint(1250, 1500) if long_run else rng.randint(24, 120))
        if entity in LIVING and entity != 'minecraft:player' and rng.random() < 0.3:
            states[0]['fly'] = True
        if entity == 'minecraft:player' and states[0].get('fly') is None:
            states[0]['fly'] = False
        out.append({'type': entity, 'kinds': kind_set, 'init': states[0], 'ticks': states[1:]})
    return out


def compare(generated, left, right):
    """Indexes of the cases whose oracle and probe output differ."""
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    return differing


def first_difference(a, b):
    for i, (x, y) in enumerate(zip(a, b)):
        if x != y:
            return f'line {i}: oracle {x!r} / probe {y!r}'
    if len(a) != len(b):
        return f'length {len(a)} / {len(b)}'
    return 'equal'


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=300, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/entity-sync-<seed>)')
    parser.add_argument('--show', type=int, default=2, help='mismatching cases to describe per type')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'entity-sync-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    try:
        oracle.differential('entity-sync', 'VanillaEntitySyncOracle', 'entity_sync', build, cases_path)
    except AssertionError:
        pass
    left = oracle.split_cases((build / 'oracle.txt').read_text(encoding='utf-8', errors='replace'))
    right = oracle.split_cases((build / 'probe.txt').read_text(encoding='utf-8', errors='replace'))
    differing = compare(generated, left, right)
    release = pin.target()
    print(f'{release}: VanillaEntitySyncOracle / parity-probe entity_sync (seed {args.seed})')
    shown = {}
    for i in sorted(differing):
        name = generated[i]['type']
        if shown.get(name, 0) >= args.show:
            continue
        shown[name] = shown.get(name, 0) + 1
        a = left[i] if i < len(left) else []
        b = right[i] if i < len(right) else []
        print(f'  case {i} {name} kinds={generated[i]["kinds"]}: {first_difference(a, b)}')
    per_type = {}
    for i, case in enumerate(generated):
        total, bad = per_type.get(case['type'], (0, 0))
        per_type[case['type']] = (total + 1, bad + (i in differing))
    for name, (total, bad) in sorted(per_type.items()):
        print(f'  {name}: {total - bad}/{total}')
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} entity cases match (seed {args.seed}; '
          f'{len(differing)} trajectories differ)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
