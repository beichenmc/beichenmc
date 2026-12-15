#!/usr/bin/env python3
"""Compare vanilla's vehicle move acceptance with beichen's, packet by packet.

A case is the terrain of `test_move_parity.py` (a stone floor with holes, walls, slabs, fences and ice; with `--water`
families, source water in the air above the floor), one vehicle (boat, minecart, horse, llama, pig, strider, camel or
happy ghast) with one survival player riding it, and a sequence of serverbound vehicle move packets (`vmove`), connection
ticks, and dismount/remount. Both sides run the case from the same state: vanilla
`ServerGamePacketListenerImpl.handleMoveVehicle` and `tickPlayer` (`VanillaMoveOracle.java`, the `vehicle` case field),
and beichen's `handle_move_vehicle` and connection tick through `parity-probe move` (`crates/parity-probe/src/move_probe.rs`).

After every packet both print what the packet caused, where the rider stands, and where the vehicle stands: an accepted
move (`ok`), a correction (`vtp pos=… rot=…`, the position `ClientboundMoveVehiclePacket` tells the client), a disconnect
(`kick …`), the rider's position, and the vehicle's position, onGround, fall distance and deltaMovement.

The packets are not all honest: walks, sprints, falls and step-ups onto a slab or a stone block; claims of 5 to 50 blocks
in one packet (moved too quickly); claims through a wall or the floor (moved wrongly or a collision); hovers; a second
vehicle packet in one tick; packets before the first tick (`lastVehicle` unset); NaN and infinite coordinates (the
invalid-values kick); and dismounts and remounts between packets. The generator does not model the client's physics:
a claim that vanilla accepts and beichen rejects, or the other way round, is a mismatch whatever the claim meant.

The vehicle is ticked only in the drift family: a riderless boat or minecart the server moves on its own (40 `vtick`s, each
`ServerLevel.tickNonPassenger`'s `commonTick` then `tick`), position and deltaMovement compared every tick. In the other
families it is not ticked: its gravity and its own AI are world-tick work, and its
deltaMovement is the case's `vel`, which is what the moved-too-quickly check reads. Fluid is covered only as source water
in the air above the floor (the vehicle's `noBlocksAround` sees it); the fluid scan of the headless level is not used.

    tools/parity/test_vehicle_move_parity.py --count 300 --seed 7

The report gives pass/total per family and in total; exit status is 1 on any difference.
"""
import argparse
import json
import math
import random
from pathlib import Path

try:
    from . import oracle_harness as oracle
    from . import pin
    from .test_move_parity import STAND_Y, FLOOR_Y, GAMEMODE_SURVIVAL, fmt, terrain
except ImportError:
    import oracle_harness as oracle
    import pin
    from test_move_parity import STAND_Y, FLOOR_Y, GAMEMODE_SURVIVAL, fmt, terrain

STAND_Y_INT = int(STAND_Y)
# A pig is not generated: its variant is a data-driven registry the headless oracle level does not load, so vanilla's
# `Pig` constructor throws `Missing registry: minecraft:pig_sound_variant` (see the module doc).
VEHICLES = ['oak_boat', 'minecart', 'horse', 'llama', 'strider', 'camel', 'happy_ghast']
JUMP = 0.42
DRIFT_VEHICLES = ['oak_boat', 'minecart']


def vmove(x, y, z, yaw, pitch, on):
    return {'kind': 'vmove', 'x': fmt(x), 'y': fmt(y), 'z': fmt(z), 'yaw': fmt(yaw), 'pitch': fmt(pitch), 'on': on}


def case_of(rng, family):
    cells = terrain(rng)
    if family == 'water':
        # Source water in the air above the floor, on about half the cells of the middle of the floor.
        for x in range(-4, 5):
            for z in range(-4, 5):
                if rng.random() < 0.5 and (x, STAND_Y_INT, z) not in cells:
                    cells[(x, STAND_Y_INT, z)] = {'block': 'minecraft:water', 'props': {'level': '0'}}
    kind = rng.choice(VEHICLES)
    x0, z0 = rng.uniform(-3.5, 3.5), rng.uniform(-3.5, 3.5)
    y0 = STAND_Y
    yaw, pitch = rng.uniform(-180.0, 180.0), rng.uniform(-30.0, 30.0)
    vel = [rng.uniform(-0.2, 0.2), 0.0, rng.uniform(-0.2, 0.2)]
    if rng.random() < 0.2:
        vel = [rng.uniform(-0.6, 0.6), rng.uniform(-0.3, 0.1), rng.uniform(-0.6, 0.6)]
    x, y, z = x0, y0, z0
    on = True
    packets = []
    dismounted = False
    if rng.random() < 0.15:
        # A move before the first tick: `lastVehicle` is still unset, so the packet takes the not-controlled branch.
        packets.append(vmove(x, y, z, yaw, pitch, on))
    for _ in range(rng.randint(4, 14)):
        roll = rng.random()
        if roll < 0.2:
            packets.append({'kind': 'tick'})
            continue
        if roll < 0.23:
            if dismounted:
                packets.append({'kind': 'remount'})
                dismounted = False
            else:
                packets.append({'kind': 'dismount'})
                dismounted = True
            continue
        mode = rng.choices(['walk', 'sprint', 'jump', 'fall', 'fast', 'through', 'hover', 'step', 'nan', 'huge', 'twice',
                            'rot'], [26, 10, 6, 8, 4, 4, 4, 6, 2, 2, 4, 4])[0]
        dx, dz = rng.uniform(-0.3, 0.3), rng.uniform(-0.3, 0.3)
        dy = 0.0
        if mode == 'sprint':
            dx, dz = rng.uniform(-0.6, 0.6), rng.uniform(-0.6, 0.6)
        if mode == 'jump':
            dy = JUMP if on else -0.0784
        elif mode == 'fall' or not on:
            dy = -rng.choice([0.0784, 0.1568, 0.5])
        if mode == 'fast':
            dx = rng.choice([5.0, 12.0, 50.0]) * rng.choice([-1, 1])
        if mode == 'through':
            dx, dz = rng.uniform(-2.0, 2.0), rng.uniform(-2.0, 2.0)
            dy = rng.choice([0.0, -1.0, 1.5])
        if mode == 'hover':
            on = False
        if mode == 'step':
            dy = 1.0
        yaw = (yaw + rng.uniform(-30.0, 30.0)) % 360.0
        pitch = max(-89.0, min(89.0, pitch + rng.uniform(-10.0, 10.0)))
        nx, ny, nz = x + dx, y + dy, z + dz
        if mode == 'rot':
            packets.append(vmove(x, y, z, yaw, pitch, on))
            continue
        if mode == 'nan':
            packets.append(vmove(float('nan'), ny, nz, yaw, pitch, on))
            continue
        if mode == 'huge':
            nx = rng.choice([1e9, -3e7, 3.1e7])
            packets.append(vmove(nx, ny, nz, yaw, pitch, on))
            x, z = nx, nz
            continue
        if mode == 'twice':
            packets.append(vmove(nx, ny, nz, yaw, pitch, on))
            packets.append(vmove(nx, ny, nz, yaw, pitch, on))
            x, y, z = nx, ny, nz
            continue
        packets.append(vmove(nx, ny, nz, yaw, pitch, on))
        x, y, z = nx, ny, nz
        on = ny <= STAND_Y and rng.random() < 0.8 or (mode == 'walk' and rng.random() < 0.3)
    return {
        'family': family,
        'start': [fmt(x0), fmt(y0), fmt(z0)],
        'yaw': fmt(yaw),
        'pitch': fmt(pitch),
        'on_ground': True,
        'gamemode': GAMEMODE_SURVIVAL,
        'elytra': False,
        'allow_flight': rng.random() < 0.7,
        'border': {'cx': 0.0, 'cz': 0.0, 'size': 59999968.0},
        'vehicle': {
            'type': kind,
            'start': [fmt(x0), fmt(y0), fmt(z0)],
            'vel': [fmt(v) for v in vel],
            'yaw': fmt(rng.uniform(-180.0, 180.0)),
            'pitch': '0.0',
            'on_ground': True,
        },
        'cells': [{'block': c['block'], 'props': c.get('props', {}), 'at': [x, y, z]} for (x, y, z), c in
                  sorted(cells.items())],
        'packets': packets,
    }


def drift_case(rng):
    """A riderless vehicle the server moves on its own: a boat on source water or ice, or a minecart on a straight rail row
    along x through its block column. The packets are 40 `vtick`s, the server's own tick of the vehicle (no client packet)."""
    cells = terrain(rng)
    kind = rng.choice(DRIFT_VEHICLES)
    x0, z0 = rng.uniform(-3.5, 3.5), rng.uniform(-3.5, 3.5)
    if kind == 'oak_boat':
        # Source water in the air above the floor on about 60% of the middle cells: the boat's feet are in it.
        for x in range(-6, 7):
            for z in range(-6, 7):
                if rng.random() < 0.6 and (x, STAND_Y_INT, z) not in cells:
                    cells[(x, STAND_Y_INT, z)] = {'block': 'minecraft:water', 'props': {'level': '0'}}
        vel = [rng.uniform(-0.3, 0.3), 0.0, rng.uniform(-0.3, 0.3)]
    else:
        # The cart's feet are in block y=STAND_Y, so its rail row is the z of its block column.
        row = math.floor(z0)
        for x in range(-6, 7):
            cells[(x, STAND_Y_INT, row)] = {'block': 'minecraft:rail', 'props': {'shape': 'east_west'}}
        vel = [rng.uniform(-0.4, 0.4), 0.0, 0.0]
    return {
        'family': 'drift',
        'start': [fmt(x0), fmt(STAND_Y), fmt(z0)],
        'yaw': fmt(rng.uniform(-180.0, 180.0)),
        'pitch': '0.0',
        'on_ground': True,
        'gamemode': GAMEMODE_SURVIVAL,
        'elytra': False,
        'allow_flight': False,
        'border': {'cx': 0.0, 'cz': 0.0, 'size': 59999968.0},
        'vehicle': {
            'type': kind,
            'start': [fmt(x0), fmt(STAND_Y), fmt(z0)],
            'vel': [fmt(v) for v in vel],
            'yaw': fmt(rng.uniform(-180.0, 180.0)),
            'pitch': '0.0',
            'on_ground': True,
            'driverless': True,
        },
        'cells': [{'block': c['block'], 'props': c.get('props', {}), 'at': [x, y, z]} for (x, y, z), c in
                  sorted(cells.items())],
        'packets': [{'kind': 'vtick'} for _ in range(40)],
    }


def minecart_fall_case():
    """Deterministic regression: a riderless minecart placed off-rail at feet y=64.0 with no
    floor below, falling for 40 `vtick`s. The first falling tick crosses the binade at 64.0
    (feet 64.0 - 0.04), where a center-stored position (`feet + half`) cannot represent the
    result: the move must run on the feet value itself, fall distance included."""
    x0, z0 = -2.5, 0.5
    return {
        'family': 'drift',
        'start': [fmt(x0), fmt(STAND_Y), fmt(z0)],
        'yaw': '0.0',
        'pitch': '0.0',
        'on_ground': True,
        'gamemode': GAMEMODE_SURVIVAL,
        'elytra': False,
        'allow_flight': False,
        'border': {'cx': 0.0, 'cz': 0.0, 'size': 59999968.0},
        'vehicle': {
            'type': 'minecart',
            'start': [fmt(x0), fmt(STAND_Y), fmt(z0)],
            'vel': [fmt(0.2), '0.0', '0.0'],
            'yaw': '0.0',
            'pitch': '0.0',
            'on_ground': False,
            'driverless': True,
        },
        'cells': [],
        'packets': [{'kind': 'vtick'} for _ in range(40)],
    }


FAMILIES = [('walk', 5), ('dishonest', 3), ('water', 3), ('remount', 2), ('step', 2), ('drift', 2)]


def cases(count, seed):
    """`count` cases, cycling the families with their weights."""
    rng = random.Random(seed)
    wheel = [family for family, weight in FAMILIES for _ in range(weight)]
    out = []
    for i in range(count):
        family = wheel[i % len(wheel)]
        out.append(drift_case(rng) if family == 'drift' else case_of(rng, family))
    # Appended after the seeded cases so existing case indices (and seeds) are unchanged.
    out.append(minecart_fall_case())
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=300, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--build', help='work directory (default: .local/parity/vehicle-move-parity-<seed>)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    build = Path(args.build) if args.build else oracle.CACHE / f'vehicle-move-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('vehicle-move-parity', 'VanillaMoveOracle', 'move', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaMoveOracle (vehicle) / parity-probe move (seed {args.seed})')
    if differing:
        print(oracle.explain(build, generated, left, right))
    per_family = {}
    for i, case in enumerate(generated):
        total, bad = per_family.get(case['family'], (0, 0))
        per_family[case['family']] = (total + 1, bad + (i in differing))
    for name, (total, bad) in sorted(per_family.items()):
        print(f'  {name}: {total - bad}/{total}')
    total = len(generated)
    print(f'{release}: {total - len(differing)}/{total} compared cases match ({len(differing)} behaviour mismatches)')
    raise SystemExit(1 if differing else 0)


if __name__ == '__main__':
    main()
