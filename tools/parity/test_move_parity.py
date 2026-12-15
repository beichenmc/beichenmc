#!/usr/bin/env python3
"""Compare vanilla's player move acceptance with beichen's, packet by packet.

Each case is a small world (a stone floor with holes, walls, slabs, fences and ice), one survival, creative or
spectator player (or a gliding one), and a sequence of serverbound move packets with connection ticks between them.
Both sides run the case from the same state: vanilla `ServerGamePacketListenerImpl.handleMovePlayer` and `tickPlayer`
(`VanillaMoveOracle.java`), and beichen's move handler and connection tick through `parity-probe move`
(`crates/parity-probe/src/move_probe.rs`, `crates/server/src/probe_move.rs`). After every packet both print what the
packet caused and where the player stands: an accepted move (`ok`), a teleport (`tp id=… pos=… rot=… rel=…`, the
position the client must confirm), a disconnect (`kick …`), and the player's position, onGround and fall distance.

The packets are not all honest. Most follow a walk, sprint, jump or fall, with ice, slabs and fences in the way;
the rest are dishonest: a jump of 5 to 50 blocks in one packet (moved too quickly), a claim through a wall or the
floor (moved wrongly, or a collision), a hover, a second position packet in one tick, NaN and infinite coordinates
(the invalid-values kick), and coordinates past the 3e7 clamp. The generator does not model the client's physics: a
claim that vanilla accepts and beichen rejects, or the other way round, is a mismatch whatever the claim meant.

Scope of the oracle: no fluid (the fluid scan reads chunk sections the headless level does not have, so no case
puts a player in water or lava), no sleeping, no vehicles, no effects, no knockback impulses, no teleport from the
server side in the middle of a stream. Those are listed as not covered; a case never produces them.

    tools/parity/test_move_parity.py --count 300 --seed 7

The report gives pass/total per family and in total; exit status is 1 on any difference.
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

FLOOR_Y = 63
STAND_Y = 64.0
GRAVITY = 0.0784
JUMP = 0.42

GAMEMODE_SURVIVAL, GAMEMODE_CREATIVE, GAMEMODE_SPECTATOR = 0, 1, 3


def fmt(value):
    """A number as the oracles parse it: a decimal string, `NaN` and `Infinity` spelled as Java spells them."""
    if value != value:
        return 'NaN'
    if value == float('inf'):
        return 'Infinity'
    if value == float('-inf'):
        return '-Infinity'
    return repr(float(value))


def terrain(rng):
    """Cells of a random floor: stone with holes, scattered walls, slabs, fences and ice; (x, y, z) keyed."""
    cells = {}
    for x in range(-5, 6):
        for z in range(-5, 6):
            if rng.random() < 0.08:
                continue
            cells[(x, FLOOR_Y, z)] = {'block': 'minecraft:ice' if rng.random() < 0.1 else 'minecraft:stone'}
    for _ in range(rng.randint(2, 7)):
        x, z = rng.randint(-4, 4), rng.randint(-4, 4)
        height = rng.randint(1, 3)
        for y in range(STAND_Y_INT, STAND_Y_INT + height):
            cells[(x, y, z)] = {'block': 'minecraft:stone'}
    for _ in range(rng.randint(0, 3)):
        x, z = rng.randint(-4, 4), rng.randint(-4, 4)
        cells[(x, STAND_Y_INT, z)] = {'block': 'minecraft:oak_slab', 'props': {'type': 'bottom'}}
    for _ in range(rng.randint(0, 2)):
        x, z = rng.randint(-4, 4), rng.randint(-4, 4)
        cells[(x, STAND_Y_INT, z)] = {'block': 'minecraft:oak_fence'}
    if rng.random() < 0.3:
        cells[(rng.randint(-4, 4), STAND_Y_INT, rng.randint(-4, 4))] = {'block': 'minecraft:soul_sand'}
    return cells


STAND_Y_INT = int(STAND_Y)


def packet_of(kind, x, y, z, yaw, pitch, on, hc):
    if kind == 'pos':
        return {'kind': 'pos', 'x': fmt(x), 'y': fmt(y), 'z': fmt(z), 'on': on, 'hc': hc}
    if kind == 'posrot':
        return {'kind': 'posrot', 'x': fmt(x), 'y': fmt(y), 'z': fmt(z), 'yaw': fmt(yaw), 'pitch': fmt(pitch),
                'on': on, 'hc': hc}
    if kind == 'rot':
        return {'kind': 'rot', 'yaw': fmt(yaw), 'pitch': fmt(pitch), 'on': on, 'hc': hc}
    return {'kind': 'status', 'on': on, 'hc': hc}


def case_of(rng, family):
    cells = terrain(rng)
    gamemode = GAMEMODE_SURVIVAL
    roll = rng.random()
    if roll < 0.08:
        gamemode = GAMEMODE_CREATIVE
    elif roll < 0.14:
        gamemode = GAMEMODE_SPECTATOR
    elevated = family == 'fall' or rng.random() < 0.15
    gliding = gamemode == GAMEMODE_SURVIVAL and rng.random() < 0.12
    x0 = rng.uniform(-3.5, 3.5)
    z0 = rng.uniform(-3.5, 3.5)
    y0 = STAND_Y + (rng.choice([2.0, 4.0, 9.0]) if elevated else 0.0)
    if gliding:
        y0 = STAND_Y + rng.choice([6.0, 15.0])
    yaw = rng.uniform(-180.0, 180.0)
    pitch = rng.uniform(-60.0, 60.0)
    x, y, z = x0, y0, z0
    on = y0 == STAND_Y
    packets = []
    for _ in range(rng.randint(4, 14)):
        if rng.random() < 0.2:
            packets.append({'kind': 'tick'})
            continue
        mode = rng.choices(['walk', 'sprint', 'jump', 'fall', 'fast', 'through', 'hover', 'twice', 'nan', 'huge',
                            'rot', 'status'], [26, 10, 8, 8, 4, 4, 4, 4, 2, 2, 6, 4])[0]
        dx, dz = rng.uniform(-0.3, 0.3), rng.uniform(-0.3, 0.3)
        kind = rng.choice(['pos', 'posrot', 'pos', 'posrot'])
        hc = rng.random() < 0.05
        if mode == 'sprint':
            dx, dz = rng.uniform(-0.6, 0.6), rng.uniform(-0.6, 0.6)
        if mode == 'jump' and on:
            dy = JUMP
        elif mode == 'fall' or not on:
            dy = -rng.choice([GRAVITY, 0.1568, 0.5])
        else:
            dy = 0.0
        if mode == 'fast':
            dx = rng.choice([5.0, 12.0, 50.0]) * rng.choice([-1, 1])
        if mode == 'through':
            dx, dz = rng.uniform(-2.0, 2.0), rng.uniform(-2.0, 2.0)
            dy = rng.choice([0.0, -1.0, 1.5])
        if mode == 'hover':
            dy = 0.0
            on = False
        if mode == 'rot':
            kind = 'rot'
            dx = dz = dy = 0.0
        if mode == 'status':
            kind = 'status'
            dx = dz = dy = 0.0
        nx, ny, nz = x + dx, y + dy, z + dz
        if mode == 'nan':
            packets.append(packet_of('pos', float('nan'), ny, nz, yaw, pitch, on, hc))
            continue
        if mode == 'huge':
            nx = rng.choice([1e9, -3e7, 3.1e7])
            packets.append(packet_of('pos', nx, ny, nz, yaw, pitch, on, hc))
            x, z = nx, nz
            continue
        if mode == 'twice':
            packets.append(packet_of('pos', nx, ny, nz, yaw, pitch, on, hc))
            packets.append(packet_of('posrot', nx, ny, nz, yaw, pitch, on, hc))
            x, y, z = nx, ny, nz
            continue
        yaw = (yaw + rng.uniform(-30.0, 30.0)) % 360.0
        pitch = max(-89.0, min(89.0, pitch + rng.uniform(-10.0, 10.0)))
        if kind == 'status':
            packets.append(packet_of('status', 0, 0, 0, 0, 0, on, hc))
            continue
        if kind == 'rot':
            packets.append(packet_of('rot', 0, 0, 0, yaw, pitch, on, hc))
            continue
        packets.append(packet_of(kind, nx, ny, nz, yaw, pitch, on, hc))
        x, y, z = nx, ny, nz
        on = ny <= STAND_Y and rng.random() < 0.8 or (mode == 'walk' and rng.random() < 0.3)
    # The static world border (`WorldBorder` centre and diameter): the default is unbounded; the border family walls the
    # floor in at a few blocks, so the walks and claims meet the wall.
    border = {'cx': 0.0, 'cz': 0.0, 'size': 59999968.0}
    if family == 'border':
        border = {'cx': 0.0, 'cz': 0.0, 'size': rng.choice([6.0, 8.0, 10.0])}
    return {
        'family': family,
        'start': [fmt(x0), fmt(y0), fmt(z0)],
        'yaw': fmt(yaw),
        'pitch': fmt(pitch),
        'on_ground': y0 == STAND_Y,
        'gamemode': gamemode,
        'elytra': gliding,
        'allow_flight': rng.random() < 0.7,
        'border': border,
        'cells': [{'block': c['block'], 'props': c.get('props', {}), 'at': [x, y, z]} for (x, y, z), c in
                  sorted(cells.items())],
        'packets': packets,
    }


FAMILIES = [('walk', 6), ('fall', 2), ('dishonest', 2), ('border', 2)]


def cases(count, seed):
    """`count` cases, cycling the families with their weights."""
    rng = random.Random(seed)
    wheel = [family for family, weight in FAMILIES for _ in range(weight)]
    out = []
    for i in range(count):
        family = wheel[i % len(wheel)]
        out.append(case_of(rng, family))
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--count', type=int, default=300, help='cases to generate')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--paced', action='store_true',
                        help='insert client tick ends between position claims; also run the original burst corpus')
    parser.add_argument('--build', help='work directory (default: .local/parity/move-parity-<seed>)')
    args = parser.parse_args()
    generated = cases(args.count, args.seed)
    if args.paced:
        # Keep the original burst and NaN cases. Replay the same claims at
        # client cadence too, so early disconnects do not hide later physics.
        paced = []
        for case in generated:
            packets = []
            sent = False
            for packet in case['packets']:
                if packet['kind'] == 'tick':
                    sent = False
                elif packet['kind'] in ('pos', 'posrot'):
                    if sent:
                        packets.append({'kind': 'tick'})
                    sent = True
                packets.append(packet)
            paced.append({**case, 'packets': packets, 'family': 'paced-' + case['family']})
        generated.extend(paced)
    build = Path(args.build) if args.build else oracle.CACHE / f'move-parity-{args.seed}'
    build.mkdir(parents=True, exist_ok=True)
    cases_path = build / 'cases.jsonl'
    cases_path.write_text(''.join(json.dumps(c) + '\n' for c in generated), encoding='utf-8')
    release = pin.target()
    try:
        oracle.differential('move-parity', 'VanillaMoveOracle', 'move', build, cases_path)
    except AssertionError:
        pass
    oracle_text = (build / 'oracle.txt').read_text(encoding='utf-8', errors='replace')
    probe_text = (build / 'probe.txt').read_text(encoding='utf-8', errors='replace')
    left, right = oracle.split_cases(oracle_text), oracle.split_cases(probe_text)
    differing = {i for i, (a, b) in enumerate(zip(left, right)) if a != b}
    differing |= set(range(min(len(left), len(right)), len(generated)))
    print(f'{release}: VanillaMoveOracle / parity-probe move (seed {args.seed})')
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
